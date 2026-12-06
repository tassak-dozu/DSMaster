//! Virtual DualShock 4 (USB, v2 `054C:09CC`) on Linux via `/dev/uhid`.
//!
//! The kernel binds `hid-playstation` (DS4 support) to the device and creates the usual
//! gamepad / motion-sensor / touchpad evdev nodes plus a hidraw node for SDL's HIDAPI driver.
//! Probe-time feature requests (calibration `0x02`, pairing / MAC `0x12`, firmware info
//! `0xA3`, legacy `hid-sony` MAC `0x81`) are answered with plausible clean-room data; output
//! report `0x05` is decoded into rumble + lightbar [`FeedbackState`].

use std::sync::Arc;
use std::sync::atomic::{AtomicU16, Ordering};
use std::time::Instant;

use parking_lot::Mutex;
use tracing::{debug, warn};

use super::VigemClient;
use crate::emu::dualsense::uhid::{
    BUS_USB, ERR_EIO, UHID_FEATURE_REPORT, UHID_OUTPUT_REPORT, UhidDevice, UhidHandler, UhidSpec,
};
use crate::emu::dualsense::{MacReservation, PROBE_LED_SETTLE, VIRTUAL_PHYS};
use crate::emu::mapping::map_to_ds4_ex;
use crate::emu::{EmuError, FeedbackState, VirtualController};
use crate::engine::processing::ProcessedInput;
use crate::protocol::constants::SONY_VID;

const DS4_V2_PID: u32 = 0x09CC;
const DS4_HID_NAME: &str = "Sony Interactive Entertainment Wireless Controller";
const DS4_VERSION: u32 = 0x0100;

const DS4_INPUT_REPORT_USB: u8 = 0x01;
pub(crate) const DS4_INPUT_REPORT_USB_SIZE: usize = 64;
const DS4_OUTPUT_REPORT_USB: u8 = 0x05;
#[cfg(test)]
const DS4_OUTPUT_REPORT_USB_SIZE: usize = 32;
const DS4_FEATURE_REPORT_CALIBRATION: u8 = 0x02;
const DS4_FEATURE_REPORT_CALIBRATION_SIZE: usize = 37;
const DS4_FEATURE_REPORT_PAIRING_INFO: u8 = 0x12;
const DS4_FEATURE_REPORT_PAIRING_INFO_SIZE: usize = 16;
const DS4_FEATURE_REPORT_MAC_LEGACY: u8 = 0x81;
const DS4_FEATURE_REPORT_MAC_LEGACY_SIZE: usize = 7;
const DS4_FEATURE_REPORT_FIRMWARE_INFO: u8 = 0xA3;
const DS4_FEATURE_REPORT_FIRMWARE_INFO_SIZE: usize = 49;

const DS4_OUTPUT_VALID_FLAG0_MOTOR: u8 = 0x01;
const DS4_OUTPUT_VALID_FLAG0_LED: u8 = 0x02;

/// Clean-room USB HID 1.11 report descriptor matching the DualShock 4 USB wire layout:
/// - Input `0x01`: 63 payload bytes (sticks, hat + 14 buttons + 6-bit counter, triggers,
///   54 vendor bytes carrying IMU / battery / touchpad)
/// - Output `0x05`: 31 payload bytes (rumble, lightbar, flash)
/// - Feature `0x02` (36 B), `0x12` (15 B), `0x81` (6 B), `0xA3` (48 B)
#[rustfmt::skip]
pub(crate) const DS4_HID_REPORT_DESCRIPTOR: &[u8] = &[
    0x05, 0x01,       // Usage Page (Generic Desktop)
    0x09, 0x05,       // Usage (Game Pad)
    0xA1, 0x01,       // Collection (Application)
    0x85, 0x01,       //   Report ID (1)
    0x09, 0x30,       //   Usage (X)
    0x09, 0x31,       //   Usage (Y)
    0x09, 0x32,       //   Usage (Z)
    0x09, 0x35,       //   Usage (Rz)
    0x15, 0x00,       //   Logical Minimum (0)
    0x26, 0xFF, 0x00, //   Logical Maximum (255)
    0x75, 0x08,       //   Report Size (8)
    0x95, 0x04,       //   Report Count (4)
    0x81, 0x02,       //   Input (Data, Var, Abs)
    0x09, 0x39,       //   Usage (Hat Switch)
    0x15, 0x00,       //   Logical Minimum (0)
    0x25, 0x07,       //   Logical Maximum (7)
    0x35, 0x00,       //   Physical Minimum (0)
    0x46, 0x3B, 0x01, //   Physical Maximum (315)
    0x65, 0x14,       //   Unit (English Rotation: Degrees)
    0x75, 0x04,       //   Report Size (4)
    0x95, 0x01,       //   Report Count (1)
    0x81, 0x42,       //   Input (Data, Var, Abs, Null State)
    0x65, 0x00,       //   Unit (None)
    0x45, 0x00,       //   Physical Maximum (0)
    0x05, 0x09,       //   Usage Page (Button)
    0x19, 0x01,       //   Usage Minimum (1)
    0x29, 0x0E,       //   Usage Maximum (14)
    0x15, 0x00,       //   Logical Minimum (0)
    0x25, 0x01,       //   Logical Maximum (1)
    0x75, 0x01,       //   Report Size (1)
    0x95, 0x0E,       //   Report Count (14)
    0x81, 0x02,       //   Input (Data, Var, Abs)
    0x06, 0x00, 0xFF, //   Usage Page (Vendor Defined 0xFF00)
    0x09, 0x20,       //   Usage (0x20): report counter
    0x75, 0x06,       //   Report Size (6)
    0x95, 0x01,       //   Report Count (1)
    0x25, 0x3F,       //   Logical Maximum (63)
    0x81, 0x02,       //   Input (Data, Var, Abs)
    0x05, 0x01,       //   Usage Page (Generic Desktop)
    0x09, 0x33,       //   Usage (Rx): L2
    0x09, 0x34,       //   Usage (Ry): R2
    0x15, 0x00,       //   Logical Minimum (0)
    0x26, 0xFF, 0x00, //   Logical Maximum (255)
    0x75, 0x08,       //   Report Size (8)
    0x95, 0x02,       //   Report Count (2)
    0x81, 0x02,       //   Input (Data, Var, Abs)
    0x06, 0x00, 0xFF, //   Usage Page (Vendor Defined 0xFF00)
    0x09, 0x21,       //   Usage (0x21): timestamp, IMU, battery, touchpad
    0x95, 0x36,       //   Report Count (54)
    0x81, 0x02,       //   Input (Data, Var, Abs)
    0x85, 0x05,       //   Report ID (5)
    0x09, 0x22,       //   Usage (0x22)
    0x95, 0x1F,       //   Report Count (31)
    0x91, 0x02,       //   Output (Data, Var, Abs)
    0x85, 0x02,       //   Report ID (2): IMU calibration
    0x09, 0x24,       //   Usage (0x24)
    0x95, 0x24,       //   Report Count (36)
    0xB1, 0x02,       //   Feature (Data, Var, Abs)
    0x85, 0x12,       //   Report ID (0x12): pairing info
    0x09, 0x25,       //   Usage (0x25)
    0x95, 0x0F,       //   Report Count (15)
    0xB1, 0x02,       //   Feature (Data, Var, Abs)
    0x85, 0x81,       //   Report ID (0x81): MAC address
    0x09, 0x26,       //   Usage (0x26)
    0x95, 0x06,       //   Report Count (6)
    0xB1, 0x02,       //   Feature (Data, Var, Abs)
    0x85, 0xA3,       //   Report ID (0xA3): firmware / hardware info
    0x09, 0x27,       //   Usage (0x27)
    0x95, 0x30,       //   Report Count (48)
    0xB1, 0x02,       //   Feature (Data, Var, Abs)
    0xC0,             // End Collection
];

#[inline]
fn put_le16(buf: &mut [u8], off: usize, v: i16) {
    buf[off..off + 2].copy_from_slice(&v.to_le_bytes());
}

/// Feature `0x02` (USB layout): zero gyro biases, +/-10800 gyro references at 540 deg/s
/// (same scale as DSMaster's virtual DualSense) and exact 1:1 +/-8192 accelerometer ranges.
pub(crate) fn build_ds4_calibration_02() -> [u8; DS4_FEATURE_REPORT_CALIBRATION_SIZE] {
    let mut out = [0u8; DS4_FEATURE_REPORT_CALIBRATION_SIZE];
    out[0] = DS4_FEATURE_REPORT_CALIBRATION;
    // USB order: pitch+/pitch-, yaw+/yaw-, roll+/roll- at 7..19.
    for (plus, minus) in [(7, 9), (11, 13), (15, 17)] {
        put_le16(&mut out, plus, 10_800);
        put_le16(&mut out, minus, -10_800);
    }
    put_le16(&mut out, 19, 540);
    put_le16(&mut out, 21, 540);
    for (plus, minus) in [(23, 25), (27, 29), (31, 33)] {
        put_le16(&mut out, plus, 8192);
        put_le16(&mut out, minus, -8192);
    }
    out
}

/// Feature `0x12`: device MAC (little-endian) at `1..7`, Bluetooth class of device, host MAC.
pub(crate) fn build_ds4_pairing_12(mac: [u8; 6]) -> [u8; DS4_FEATURE_REPORT_PAIRING_INFO_SIZE] {
    let mut out = [0u8; DS4_FEATURE_REPORT_PAIRING_INFO_SIZE];
    out[0] = DS4_FEATURE_REPORT_PAIRING_INFO;
    for i in 0..6 {
        out[1 + i] = mac[5 - i];
    }
    out[7..10].copy_from_slice(&[0x08, 0x25, 0x00]);
    out
}

/// Feature `0x81` (legacy `hid-sony` USB MAC query): device MAC little-endian at `1..7`.
pub(crate) fn build_ds4_mac_81(mac: [u8; 6]) -> [u8; DS4_FEATURE_REPORT_MAC_LEGACY_SIZE] {
    let mut out = [0u8; DS4_FEATURE_REPORT_MAC_LEGACY_SIZE];
    out[0] = DS4_FEATURE_REPORT_MAC_LEGACY;
    for i in 0..6 {
        out[1 + i] = mac[5 - i];
    }
    out
}

/// Feature `0xA3`: ASCII build date/time, `hw_version` (LE16 @35), `fw_version` (LE16 @41).
pub(crate) fn build_ds4_firmware_a3() -> [u8; DS4_FEATURE_REPORT_FIRMWARE_INFO_SIZE] {
    let mut out = [0u8; DS4_FEATURE_REPORT_FIRMWARE_INFO_SIZE];
    out[0] = DS4_FEATURE_REPORT_FIRMWARE_INFO;
    out[1..12].copy_from_slice(b"Jan 01 2026");
    out[17..25].copy_from_slice(b"00:00:00");
    out[35..37].copy_from_slice(&0x0100u16.to_le_bytes());
    out[41..43].copy_from_slice(&0x0800u16.to_le_bytes());
    out
}

/// Builds the 64-byte USB input report `0x01` from the 63-byte ViGEm-layout DS4 report
/// produced by [`map_to_ds4_ex`] (identical field order, minus the report ID).
#[inline]
pub(crate) fn build_ds4_usb_input(ex: &[u8; 63]) -> [u8; DS4_INPUT_REPORT_USB_SIZE] {
    let mut out = [0u8; DS4_INPUT_REPORT_USB_SIZE];
    out[0] = DS4_INPUT_REPORT_USB;
    out[1..].copy_from_slice(ex);
    out
}

/// Rumble / lightbar state accumulated from output report `0x05`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Ds4OutputUpdate {
    /// `(large, small)` when the motor flag is set.
    pub(crate) rumble: Option<(u8, u8)>,
    pub(crate) lightbar_rgb: Option<[u8; 3]>,
}

/// Decodes a USB DS4 output report (`0x05`); `None` for other report IDs / short reports.
pub(crate) fn parse_ds4_output(data: &[u8]) -> Option<Ds4OutputUpdate> {
    if data.len() < 9 || data[0] != DS4_OUTPUT_REPORT_USB {
        return None;
    }
    let flag0 = data[1];
    Some(Ds4OutputUpdate {
        // data[4] = motor_right (weak / small), data[5] = motor_left (strong / large).
        rumble: (flag0 & DS4_OUTPUT_VALID_FLAG0_MOTOR != 0).then_some((data[5], data[4])),
        lightbar_rgb: (flag0 & DS4_OUTPUT_VALID_FLAG0_LED != 0)
            .then_some([data[6], data[7], data[8]]),
    })
}

type Ds4Mailbox = Arc<Mutex<Option<FeedbackState>>>;

struct Ds4Responder {
    calibration: [u8; DS4_FEATURE_REPORT_CALIBRATION_SIZE],
    pairing: [u8; DS4_FEATURE_REPORT_PAIRING_INFO_SIZE],
    mac_81: [u8; DS4_FEATURE_REPORT_MAC_LEGACY_SIZE],
    firmware: [u8; DS4_FEATURE_REPORT_FIRMWARE_INFO_SIZE],
    feedback: Ds4Mailbox,
    started_at: Option<Instant>,
}

impl Ds4Responder {
    fn handle_output(&mut self, data: &[u8]) {
        let Some(mut update) = parse_ds4_output(data) else {
            return;
        };
        if self
            .started_at
            .is_some_and(|t| t.elapsed() < PROBE_LED_SETTLE)
        {
            // hid-playstation's probe-time default lightbar, not game feedback.
            update.lightbar_rgb = None;
        }
        if update.rumble.is_none() && update.lightbar_rgb.is_none() {
            return;
        }
        let mut mailbox = self.feedback.lock();
        let fb = mailbox.get_or_insert_with(FeedbackState::default);
        if update.rumble.is_some() {
            fb.rumble = update.rumble;
        }
        if update.lightbar_rgb.is_some() {
            fb.lightbar_rgb = update.lightbar_rgb;
        }
    }
}

impl UhidHandler for Ds4Responder {
    fn get_report(&mut self, rnum: u8, rtype: u8) -> Result<Vec<u8>, u16> {
        if rtype != UHID_FEATURE_REPORT {
            return Err(ERR_EIO);
        }
        match rnum {
            DS4_FEATURE_REPORT_CALIBRATION => Ok(self.calibration.to_vec()),
            DS4_FEATURE_REPORT_PAIRING_INFO => Ok(self.pairing.to_vec()),
            DS4_FEATURE_REPORT_MAC_LEGACY => Ok(self.mac_81.to_vec()),
            DS4_FEATURE_REPORT_FIRMWARE_INFO => Ok(self.firmware.to_vec()),
            _ => {
                debug!(rnum, "virtual DualShock 4: unsupported feature report");
                Err(ERR_EIO)
            }
        }
    }

    fn set_report(&mut self, rnum: u8, rtype: u8, data: &[u8]) -> u16 {
        if rtype == UHID_OUTPUT_REPORT && rnum == DS4_OUTPUT_REPORT_USB {
            self.handle_output(data);
        }
        0
    }

    fn output(&mut self, _rtype: u8, data: &[u8]) {
        self.handle_output(data);
    }

    fn started(&mut self) {
        self.started_at = Some(Instant::now());
    }
}

/// Picks a locally administered, per-process-unique DS4 MAC (`02:44:53:34:xx:xx`, "DS4").
fn next_ds4_mac() -> [u8; 6] {
    static COUNTER: AtomicU16 = AtomicU16::new(0);
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let tag = (std::process::id() as u16)
        .wrapping_mul(31)
        .wrapping_add(seq);
    let [hi, lo] = tag.to_be_bytes();
    [0x02, 0x44, 0x53, 0x34, hi, lo]
}

/// Virtual DualShock 4. Field order matters: the UHID device is destroyed (on drop) before its
/// MAC reservation is released.
pub struct DualShock4Target {
    device: Option<UhidDevice>,
    feedback: Ds4Mailbox,
    _mac: MacReservation,
    touch_counter: u8,
}

impl DualShock4Target {
    pub fn new(_client: &VigemClient) -> Result<Self, EmuError> {
        let mac = MacReservation::reserve(next_ds4_mac());
        let uniq = mac.kernel_uniq();
        let feedback: Ds4Mailbox = Arc::new(Mutex::new(None));
        let responder = Ds4Responder {
            calibration: build_ds4_calibration_02(),
            pairing: build_ds4_pairing_12(mac.mac()),
            mac_81: build_ds4_mac_81(mac.mac()),
            firmware: build_ds4_firmware_a3(),
            feedback: Arc::clone(&feedback),
            started_at: None,
        };
        let spec = UhidSpec {
            name: DS4_HID_NAME,
            phys: VIRTUAL_PHYS,
            uniq: &uniq,
            bus: BUS_USB,
            vendor: SONY_VID as u32,
            product: DS4_V2_PID,
            version: DS4_VERSION,
            country: 0,
            report_descriptor: DS4_HID_REPORT_DESCRIPTOR,
        };
        let device = UhidDevice::create(&spec, responder, "uhid-ds4").map_err(|e| {
            warn!(
                error = %e,
                "cannot create the virtual DualShock 4 via {} (load the `uhid` module and \
                 install DSMaster's udev rules)",
                super::UHID_PATH
            );
            EmuError::Os(
                "create UHID DualShock 4",
                e.raw_os_error().unwrap_or(0) as u32,
            )
        })?;
        debug!(mac = %uniq, "created virtual DualShock 4 via UHID");
        Ok(Self {
            device: Some(device),
            feedback,
            _mac: mac,
            touch_counter: 0,
        })
    }
}

impl VirtualController for DualShock4Target {
    #[inline]
    fn submit(&mut self, input: &ProcessedInput) -> Result<(), EmuError> {
        self.touch_counter = self.touch_counter.wrapping_add(1);
        let report = build_ds4_usb_input(&map_to_ds4_ex(input, self.touch_counter));
        let Some(device) = self.device.as_mut() else {
            return Ok(());
        };
        match device.send_input(&report) {
            Ok(()) => Ok(()),
            // EINVAL until the HID driver has started the device: not an error.
            Err(e) if e.raw_os_error() == Some(libc::EINVAL) => Ok(()),
            Err(e) => Err(EmuError::Os(
                "write /dev/uhid (DualShock 4)",
                e.raw_os_error().unwrap_or(0) as u32,
            )),
        }
    }

    #[inline]
    fn poll_feedback(&mut self) -> Option<FeedbackState> {
        self.feedback.lock().take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::input::TouchPoint;
    use crate::protocol::{BatteryStatus, DPad, DualSenseButtons};

    /// Total bits of every main item (Input/Output/Feature) per (kind, report id).
    fn report_bits(desc: &[u8]) -> Vec<(u8, u8, u32)> {
        let (mut size, mut count, mut id) = (0u32, 0u32, 0u8);
        let mut out: Vec<(u8, u8, u32)> = Vec::new();
        let mut i = 0;
        while i < desc.len() {
            let prefix = desc[i];
            let len = match prefix & 0x03 {
                3 => 4,
                n => n as usize,
            };
            let mut val = 0u32;
            for k in 0..len {
                val |= (desc[i + 1 + k] as u32) << (8 * k);
            }
            match prefix & 0xFC {
                0x74 => size = val,
                0x94 => count = val,
                0x84 => id = val as u8,
                tag @ (0x80 | 0x90 | 0xB0) => {
                    match out.iter_mut().find(|e| e.0 == tag && e.1 == id) {
                        Some(e) => e.2 += size * count,
                        None => out.push((tag, id, size * count)),
                    }
                }
                _ => {}
            }
            i += 1 + len;
        }
        out
    }

    #[test]
    fn descriptor_report_sizes_match_wire_layout() {
        let bits = report_bits(DS4_HID_REPORT_DESCRIPTOR);
        let find = |tag: u8, id: u8| bits.iter().find(|e| e.0 == tag && e.1 == id).unwrap().2;
        assert_eq!(find(0x80, 0x01) / 8 + 1, DS4_INPUT_REPORT_USB_SIZE as u32);
        assert_eq!(find(0x90, 0x05) / 8 + 1, DS4_OUTPUT_REPORT_USB_SIZE as u32);
        assert_eq!(
            find(0xB0, DS4_FEATURE_REPORT_CALIBRATION) / 8 + 1,
            DS4_FEATURE_REPORT_CALIBRATION_SIZE as u32
        );
        assert_eq!(
            find(0xB0, DS4_FEATURE_REPORT_PAIRING_INFO) / 8 + 1,
            DS4_FEATURE_REPORT_PAIRING_INFO_SIZE as u32
        );
        assert_eq!(
            find(0xB0, DS4_FEATURE_REPORT_MAC_LEGACY) / 8 + 1,
            DS4_FEATURE_REPORT_MAC_LEGACY_SIZE as u32
        );
        assert_eq!(
            find(0xB0, DS4_FEATURE_REPORT_FIRMWARE_INFO) / 8 + 1,
            DS4_FEATURE_REPORT_FIRMWARE_INFO_SIZE as u32
        );
        // Every Input bit of report 0x01 is byte-aligned (4 + 4 + 14 + 6 = 24 bits block).
        assert_eq!(find(0x80, 0x01) % 8, 0);
    }

    #[test]
    fn feature_reports_have_expected_layout() {
        let cal = build_ds4_calibration_02();
        assert_eq!(cal[0], 0x02);
        let le = |b: &[u8], o: usize| i16::from_le_bytes([b[o], b[o + 1]]);
        assert_eq!(le(&cal, 1), 0); // pitch bias
        assert_eq!(le(&cal, 7), 10_800);
        assert_eq!(le(&cal, 9), -10_800);
        assert_eq!(le(&cal, 19) + le(&cal, 21), 1080);
        assert_eq!(le(&cal, 23) - le(&cal, 25), 16_384);

        let mac = [0x02, 0x44, 0x53, 0x34, 0x12, 0x34];
        let pairing = build_ds4_pairing_12(mac);
        assert_eq!(pairing[0], 0x12);
        assert_eq!(&pairing[1..7], &[0x34, 0x12, 0x34, 0x53, 0x44, 0x02]);
        assert_eq!(&build_ds4_mac_81(mac)[1..7], &pairing[1..7]);

        let fw = build_ds4_firmware_a3();
        assert_eq!(fw[0], 0xA3);
        assert_eq!(u16::from_le_bytes([fw[35], fw[36]]), 0x0100);
        assert_eq!(u16::from_le_bytes([fw[41], fw[42]]), 0x0800);
    }

    #[test]
    fn output_report_decoding() {
        let mut rep = [0u8; DS4_OUTPUT_REPORT_USB_SIZE];
        rep[0] = 0x05;
        rep[1] = 0x07;
        rep[4] = 0x11; // small
        rep[5] = 0xEE; // large
        rep[6..9].copy_from_slice(&[1, 2, 3]);
        assert_eq!(
            parse_ds4_output(&rep),
            Some(Ds4OutputUpdate {
                rumble: Some((0xEE, 0x11)),
                lightbar_rgb: Some([1, 2, 3]),
            })
        );
        rep[1] = DS4_OUTPUT_VALID_FLAG0_LED;
        assert_eq!(parse_ds4_output(&rep).unwrap().rumble, None);
        rep[0] = 0x11;
        assert_eq!(parse_ds4_output(&rep), None);
        assert_eq!(parse_ds4_output(&[0x05, 0x01]), None);
    }

    #[test]
    fn responder_merges_feedback_and_suppresses_probe_lightbar() {
        let feedback: Ds4Mailbox = Arc::new(Mutex::new(None));
        let mut r = Ds4Responder {
            calibration: build_ds4_calibration_02(),
            pairing: build_ds4_pairing_12([0; 6]),
            mac_81: build_ds4_mac_81([0; 6]),
            firmware: build_ds4_firmware_a3(),
            feedback: Arc::clone(&feedback),
            started_at: None,
        };
        assert_eq!(r.get_report(0x02, UHID_FEATURE_REPORT).unwrap().len(), 37);
        assert_eq!(r.get_report(0xA3, UHID_FEATURE_REPORT).unwrap().len(), 49);
        assert_eq!(r.get_report(0x12, UHID_FEATURE_REPORT).unwrap().len(), 16);
        assert_eq!(r.get_report(0x99, UHID_FEATURE_REPORT), Err(ERR_EIO));

        r.started();
        let mut rep = [0u8; 32];
        rep[0] = 0x05;
        rep[1] = 0x03;
        rep[5] = 0x80;
        rep[6..9].copy_from_slice(&[0, 0, 0x40]);
        r.output(UHID_OUTPUT_REPORT, &rep);
        let fb = feedback.lock().take().unwrap();
        assert_eq!(fb.rumble, Some((0x80, 0)));
        assert_eq!(fb.lightbar_rgb, None, "probe-time lightbar is suppressed");

        r.started_at = Some(Instant::now() - PROBE_LED_SETTLE);
        rep[1] = DS4_OUTPUT_VALID_FLAG0_LED;
        assert_eq!(r.set_report(0x05, UHID_OUTPUT_REPORT, &rep), 0);
        rep[1] = DS4_OUTPUT_VALID_FLAG0_MOTOR;
        rep[4] = 0x22;
        r.output(UHID_OUTPUT_REPORT, &rep);
        let fb = feedback.lock().take().unwrap();
        assert_eq!(fb.lightbar_rgb, Some([0, 0, 0x40]));
        assert_eq!(fb.rumble, Some((0x80, 0x22)));
        assert!(feedback.lock().is_none());
    }

    #[test]
    fn usb_input_report_matches_hid_playstation_layout() {
        let input = ProcessedInput {
            raw_left_x: 0,
            raw_left_y: 0,
            raw_right_x: 0,
            raw_right_y: 0,
            left_x: 10,
            left_y: 20,
            right_x: 30,
            right_y: 40,
            l2_analog: 50,
            r2_analog: 60,
            seq_number: 0,
            dpad: DPad::East,
            buttons: DualSenseButtons::CROSS | DualSenseButtons::PS_HOME,
            gyro: [1, 2, 3],
            accel: [4, 5, 6],
            calibrated_gyro: [0; 3],
            sensor_timestamp: 0x1234,
            touch: [TouchPoint::default(); 2],
            battery_percent: 100,
            battery_status: BatteryStatus::Full,
            headphone_connected: false,
            mic_connected: false,
            mic_muted_hw: false,
        };
        let rep = build_ds4_usb_input(&map_to_ds4_ex(&input, 9));
        assert_eq!(rep.len(), 64);
        assert_eq!(rep[0], 0x01);
        assert_eq!(&rep[1..5], &[10, 20, 30, 40]); // x, y, rx, ry
        assert_eq!(rep[5] & 0x0F, DPad::East as u8); // hat
        assert_ne!(rep[5] & 0x20, 0); // cross
        assert_eq!(rep[7] & 0x01, 0x01); // PS
        assert_eq!((rep[8], rep[9]), (50, 60)); // z, rz (triggers)
        assert_eq!(u16::from_le_bytes([rep[10], rep[11]]), 0x1234); // sensor timestamp
        assert_eq!(i16::from_le_bytes([rep[13], rep[14]]), 1); // gyro[0]
        assert_eq!(i16::from_le_bytes([rep[19], rep[20]]), 4); // accel[0]
        assert_eq!(rep[30], 0x10 | 10); // status[0]: cable + battery
        assert_eq!(rep[33], 1); // num_touch_reports
        assert_eq!(rep[34], 9); // touch report timestamp / counter
        assert_eq!(rep[35], 0x80); // touch point 0 inactive
    }
}
