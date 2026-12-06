//! Virtual DualSense on Linux via `/dev/uhid`.
//!
//! Creates a USB-identified (`BUS_USB 054C:0CE6`) UHID device carrying DSMaster's clean-room
//! DualSense HID report descriptor. The kernel binds `hid-playstation` to it exactly as for a
//! cabled controller, so SDL / Steam Input (hidraw) and evdev games see a native DualSense,
//! including adaptive-trigger and lightbar output reports which are fed back to the physical
//! controller. When a Bluetooth audio bridge is configured, the target also exposes the
//! DualSense speaker (4-channel: front = speaker, rear = haptics) and microphone as
//! PipeWire/PulseAudio endpoints, mirroring the Windows composite UAC device.
//!
//! Keeps the Windows module's public names (`UsbipDualSenseTarget`, `VirtualDualSenseConfig`,
//! `is_usbip_win2_installed`) so the engine and UI stay backend-agnostic.

pub(crate) mod uhid;

use std::collections::HashSet;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use tracing::{debug, trace, warn};

use self::uhid::{
    BUS_USB, ERR_EIO, UHID_FEATURE_REPORT, UHID_INPUT_REPORT, UHID_OUTPUT_REPORT, UhidDevice,
    UhidHandler, UhidSpec,
};
use crate::emu::audio_device::{PulseEndpoints, PulseEndpointsConfig, SharedAudioBridge};
use crate::emu::mapping::merge_parsed_output;
use crate::emu::vigem::sys;
use crate::hid::enumerate::{register_virtual_serial, unregister_virtual_serial};
use crate::protocol::constants::{
    DS_FEATURE_REPORT_CALIBRATION, DS_INPUT_REPORT_USB, DS_INPUT_REPORT_USB_SIZE,
    DS_OUTPUT_REPORT_USB, DS_OUTPUT_REPORT_USB_MIN_SIZE, DUALSENSE_PID, FEATURE_REPORT_FIRMWARE_ID,
    FEATURE_REPORT_PAIRING_ID, SONY_VID, VIRTUAL_SERIAL_PREFIX,
};
use crate::protocol::descriptors::HID_REPORT_DESCRIPTOR;
use crate::protocol::features::{
    build_calibration_feature_05, build_firmware_feature_20, build_pairing_feature_09,
};
use crate::protocol::output::{ParsedOutputReport, parse_usb_output_report};

/// `phys` of every DSMaster UHID device (lets enumeration / cloaking skip them).
pub(crate) const VIRTUAL_PHYS: &str = "dsmaster-virtual";

/// HID name the kernel reports for a USB DualSense.
const DUALSENSE_HID_NAME: &str = "Sony Interactive Entertainment DualSense Wireless Controller";
/// `bcdDevice` of a USB DualSense.
const DUALSENSE_VERSION: u32 = 0x0100;

/// Lightbar / player-LED output reports arriving within this window after the driver started
/// the device are `hid-playstation`'s own probe-time defaults (blue lightbar, player number),
/// not game feedback, and are not forwarded to the physical controller.
pub(crate) const PROBE_LED_SETTLE: Duration = Duration::from_millis(500);

#[derive(Debug, Clone)]
pub struct VirtualDualSenseConfig {
    /// Optional raw 41-byte `0x05` IMU calibration cloned from the physical DualSense.
    pub raw_calibration_05: Option<[u8; 41]>,
    /// Virtual Bluetooth MAC address (MSB-first) returned in Feature Report `0x09`.
    pub virtual_mac: [u8; 6],
    /// Device serial / unique id (must carry `VIRTUAL_SERIAL_PREFIX` for self-exclusion).
    pub serial_tag: String,
    /// Optional shared Bluetooth audio bridge, exposed as PipeWire/PulseAudio endpoints.
    pub audio_bridge: Option<Arc<SharedAudioBridge>>,
}

impl Default for VirtualDualSenseConfig {
    fn default() -> Self {
        Self {
            raw_calibration_05: None,
            virtual_mac: [0x02, 0x44, 0x53, 0x4D, 0x00, 0x01],
            serial_tag: format!("{VIRTUAL_SERIAL_PREFIX}-01"),
            audio_bridge: None,
        }
    }
}

/// Returns `true` when a virtual DualSense can be created (`/dev/uhid` writable).
pub fn is_usbip_win2_installed() -> bool {
    sys::is_device_writable(uhid::UHID_PATH)
}

// ---- Process-wide virtual MAC reservations ----
//
// `hid-playstation` refuses to bind a second controller with an already-registered MAC
// (`-EEXIST`), so concurrently alive virtual controllers must never share one.

fn mac_registry() -> &'static Mutex<HashSet<[u8; 6]>> {
    static REG: OnceLock<Mutex<HashSet<[u8; 6]>>> = OnceLock::new();
    REG.get_or_init(|| Mutex::new(HashSet::new()))
}

/// A reserved virtual MAC address, released on [`Drop`].
pub(crate) struct MacReservation {
    mac: [u8; 6],
}

impl MacReservation {
    /// Reserves `preferred`, or the next free address obtained by incrementing its low 16 bits.
    pub(crate) fn reserve(preferred: [u8; 6]) -> Self {
        let mut reg = mac_registry().lock();
        let mut mac = preferred;
        let base = u16::from_be_bytes([preferred[4], preferred[5]]);
        for step in 0..=u16::MAX {
            let tag = base.wrapping_add(step).max(1);
            mac[4..6].copy_from_slice(&tag.to_be_bytes());
            if !reg.contains(&mac) {
                break;
            }
        }
        reg.insert(mac);
        Self { mac }
    }

    #[inline]
    pub(crate) fn mac(&self) -> [u8; 6] {
        self.mac
    }

    /// MAC formatted like the kernel's `%pMR` (what `hid-playstation` writes to `uniq`).
    pub(crate) fn kernel_uniq(&self) -> String {
        let m = self.mac;
        format!(
            "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
            m[0], m[1], m[2], m[3], m[4], m[5]
        )
    }
}

impl Drop for MacReservation {
    fn drop(&mut self) {
        mac_registry().lock().remove(&self.mac);
    }
}

// ---- UHID request handling ----

/// Shared feedback mailbox between the UHID servicing thread and the session.
type FeedbackMailbox = Arc<Mutex<Option<ParsedOutputReport>>>;

/// Answers `hid-playstation` / hidraw requests for the virtual DualSense.
pub(crate) struct DualSenseResponder {
    calibration: [u8; 41],
    pairing: [u8; 20],
    firmware: [u8; 64],
    feedback: FeedbackMailbox,
    started_at: Option<Instant>,
}

impl DualSenseResponder {
    pub(crate) fn new(
        config: &VirtualDualSenseConfig,
        mac: [u8; 6],
        feedback: FeedbackMailbox,
    ) -> Self {
        Self {
            calibration: build_calibration_feature_05(config.raw_calibration_05.as_ref()),
            pairing: build_pairing_feature_09(mac),
            firmware: build_firmware_feature_20(),
            feedback,
            started_at: None,
        }
    }

    fn handle_output_report(&mut self, data: &[u8], now: Instant) {
        let parsed = match data.first() {
            Some(&DS_OUTPUT_REPORT_USB) => parse_usb_output_report(data),
            _ => return,
        };
        let mut fb = match parsed {
            Ok(fb) => fb,
            Err(e) => {
                trace!(err = %e, len = data.len(), "ignored malformed DualSense output report");
                return;
            }
        };
        if self
            .started_at
            .is_some_and(|t| now.duration_since(t) < PROBE_LED_SETTLE)
        {
            fb.lightbar_rgb = None;
            fb.player_leds = None;
        }
        merge_parsed_output(&mut self.feedback.lock(), fb);
    }
}

impl UhidHandler for DualSenseResponder {
    fn get_report(&mut self, rnum: u8, rtype: u8) -> Result<Vec<u8>, u16> {
        match (rtype, rnum) {
            (UHID_FEATURE_REPORT, DS_FEATURE_REPORT_CALIBRATION) => Ok(self.calibration.to_vec()),
            (UHID_FEATURE_REPORT, FEATURE_REPORT_PAIRING_ID) => Ok(self.pairing.to_vec()),
            (UHID_FEATURE_REPORT, FEATURE_REPORT_FIRMWARE_ID) => Ok(self.firmware.to_vec()),
            (UHID_INPUT_REPORT, DS_INPUT_REPORT_USB) => {
                let mut neutral = [0u8; DS_INPUT_REPORT_USB_SIZE];
                neutral[0] = DS_INPUT_REPORT_USB;
                neutral[1..5].fill(0x80);
                neutral[8] = 0x08; // D-pad released
                Ok(neutral.to_vec())
            }
            _ => {
                debug!(rnum, rtype, "virtual DualSense: unsupported GET_REPORT");
                Err(ERR_EIO)
            }
        }
    }

    fn set_report(&mut self, rnum: u8, rtype: u8, data: &[u8]) -> u16 {
        if rtype == UHID_OUTPUT_REPORT && rnum == DS_OUTPUT_REPORT_USB {
            if data.first() == Some(&DS_OUTPUT_REPORT_USB) {
                self.handle_output_report(data, Instant::now());
            } else if data.len() >= DS_OUTPUT_REPORT_USB_MIN_SIZE - 1 {
                let mut prefixed = Vec::with_capacity(data.len() + 1);
                prefixed.push(DS_OUTPUT_REPORT_USB);
                prefixed.extend_from_slice(data);
                self.handle_output_report(&prefixed, Instant::now());
            }
        }
        0
    }

    fn output(&mut self, _rtype: u8, data: &[u8]) {
        self.handle_output_report(data, Instant::now());
    }

    fn started(&mut self) {
        self.started_at = Some(Instant::now());
    }
}

/// Active Virtual DualSense (UHID). Destroys the device, stops its audio endpoints and
/// unregisters its self-exclusion tags on [`Drop`].
pub struct UsbipDualSenseTarget {
    audio: Option<PulseEndpoints>,
    device: Option<UhidDevice>,
    feedback: FeedbackMailbox,
    serial_tag: String,
    mac: MacReservation,
    input_errors: u32,
}

impl UsbipDualSenseTarget {
    /// Creates the virtual DualSense. Returns quickly: driver binding and audio endpoint
    /// creation complete asynchronously.
    pub fn spawn(config: VirtualDualSenseConfig) -> Result<Self, String> {
        if !is_usbip_win2_installed() {
            return Err(format!(
                "{} is not accessible; load the `uhid` module and install DSMaster's udev rules \
                 to enable Virtual DualSense",
                uhid::UHID_PATH
            ));
        }

        let mac = MacReservation::reserve(config.virtual_mac);
        if mac.mac() != config.virtual_mac {
            debug!(requested = ?config.virtual_mac, chosen = ?mac.mac(), "virtual MAC in use; picked another");
        }
        let serial_tag = config.serial_tag.clone();
        // `hid-playstation` replaces `uniq` with the MAC, so register both identifiers BEFORE
        // creating the device: hot-plug enumeration and cloaking must never pick it up.
        register_virtual_serial(&serial_tag);
        register_virtual_serial(&mac.kernel_uniq());

        let feedback: FeedbackMailbox = Arc::new(Mutex::new(None));
        let responder = DualSenseResponder::new(&config, mac.mac(), Arc::clone(&feedback));
        let spec = UhidSpec {
            name: DUALSENSE_HID_NAME,
            phys: VIRTUAL_PHYS,
            uniq: &serial_tag,
            bus: BUS_USB,
            vendor: SONY_VID as u32,
            product: DUALSENSE_PID as u32,
            version: DUALSENSE_VERSION,
            country: 0,
            report_descriptor: HID_REPORT_DESCRIPTOR,
        };
        let device = match UhidDevice::create(&spec, responder, "uhid-dualsense") {
            Ok(d) => d,
            Err(e) => {
                unregister_virtual_serial(&serial_tag);
                unregister_virtual_serial(&mac.kernel_uniq());
                return Err(format!("failed to create UHID DualSense: {e}"));
            }
        };

        let audio = config.audio_bridge.as_ref().and_then(|br| {
            PulseEndpoints::spawn(Arc::clone(br), PulseEndpointsConfig::DUALSENSE_COMPOSITE)
                .map_err(|e| warn!(error = %e, "Virtual DualSense audio endpoints unavailable"))
                .ok()
        });

        debug!(serial = %serial_tag, mac = %mac.kernel_uniq(), audio = audio.is_some(), "spawned virtual DualSense target (UHID)");
        Ok(Self {
            audio,
            device: Some(device),
            feedback,
            serial_tag,
            mac,
            input_errors: 0,
        })
    }

    /// Submits a 64-byte USB DualSense Input Report (`0x01`) to the virtual device.
    #[inline]
    pub fn submit_report(&mut self, report: &[u8; DS_INPUT_REPORT_USB_SIZE]) {
        let Some(device) = self.device.as_mut() else {
            return;
        };
        match device.send_input(report) {
            Ok(()) => self.input_errors = 0,
            Err(e) => {
                // EINVAL until the driver has started the device; only log persistent failures.
                self.input_errors = self.input_errors.saturating_add(1);
                if self.input_errors == 500 {
                    warn!(error = %e, "virtual DualSense keeps rejecting input reports");
                }
            }
        }
    }

    /// Polls and drains coalesced host feedback (`0x02` Output Report: rumble, lightbar,
    /// player LEDs, and raw 11-byte adaptive trigger payloads).
    #[inline]
    pub fn poll_feedback(&mut self) -> Option<ParsedOutputReport> {
        self.feedback.lock().take()
    }

    /// Returns the virtual serial tag exposed by this target.
    #[allow(dead_code)]
    pub fn serial_tag(&self) -> &str {
        &self.serial_tag
    }

    /// Returns `true` if this target exposes PipeWire/PulseAudio endpoints.
    #[allow(dead_code)]
    pub fn has_audio(&self) -> bool {
        self.audio.is_some()
    }
}

impl Drop for UsbipDualSenseTarget {
    fn drop(&mut self) {
        // Tear down audio and the HID device before dropping the self-exclusion tags.
        self.audio = None;
        self.device = None;
        unregister_virtual_serial(&self.serial_tag);
        unregister_virtual_serial(&self.mac.kernel_uniq());
    }
}

#[cfg(test)]
mod tests;
