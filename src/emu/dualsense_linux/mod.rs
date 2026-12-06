//! Virtual DualSense on Linux. STUB — to be implemented on top of `/dev/uhid`.
//!
//! Keeps the Windows module's public names (`UsbipDualSenseTarget`, `VirtualDualSenseConfig`,
//! `is_usbip_win2_installed`) so the engine and UI stay backend-agnostic.

use std::sync::Arc;

use crate::emu::audio_device::SharedAudioBridge;
use crate::protocol::constants::{DS_INPUT_REPORT_USB_SIZE, VIRTUAL_SERIAL_PREFIX};
use crate::protocol::output::ParsedOutputReport;

#[derive(Debug, Clone)]
pub struct VirtualDualSenseConfig {
    /// Optional raw 41-byte `0x05` IMU calibration cloned from the physical DualSense.
    pub raw_calibration_05: Option<[u8; 41]>,
    /// Virtual Bluetooth MAC address (MSB-first) returned in Feature Report `0x09`.
    pub virtual_mac: [u8; 6],
    /// Device serial / unique id (must carry `VIRTUAL_SERIAL_PREFIX` for self-exclusion).
    pub serial_tag: String,
    /// Optional shared Bluetooth audio bridge.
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

/// Returns `true` when a virtual DualSense can be created (UHID available).
pub fn is_usbip_win2_installed() -> bool {
    false
}

pub struct UsbipDualSenseTarget {
    _private: (),
}

impl UsbipDualSenseTarget {
    pub fn spawn(_config: VirtualDualSenseConfig) -> Result<Self, String> {
        Err("virtual DualSense is not implemented on Linux yet".to_owned())
    }

    #[inline]
    pub fn submit_report(&mut self, _report: &[u8; DS_INPUT_REPORT_USB_SIZE]) {}

    #[inline]
    pub fn poll_feedback(&mut self) -> Option<ParsedOutputReport> {
        None
    }
}
