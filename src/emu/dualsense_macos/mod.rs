//! Virtual DualSense target (unavailable on macOS without a signed DriverKit extension).

use std::sync::Arc;

use crate::emu::audio_device::SharedAudioBridge;
use crate::protocol::constants::{DS_INPUT_REPORT_USB_SIZE, VIRTUAL_SERIAL_PREFIX};
use crate::protocol::output::ParsedOutputReport;

#[derive(Debug, Clone)]
pub struct VirtualDualSenseConfig {
    pub raw_calibration_05: Option<[u8; 41]>,
    pub virtual_mac: [u8; 6],
    pub serial_tag: String,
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

pub fn is_usbip_win2_installed() -> bool {
    false
}

pub struct UsbipDualSenseTarget;

impl UsbipDualSenseTarget {
    pub fn spawn(_config: VirtualDualSenseConfig) -> Result<Self, String> {
        Err(
            "Virtual DualSense emulation is unavailable on macOS (requires an Apple DriverKit \
             extension). Use Passthrough mode instead."
                .to_owned(),
        )
    }

    #[inline]
    pub fn submit_report(&mut self, _report: &[u8; DS_INPUT_REPORT_USB_SIZE]) {}

    #[inline]
    pub fn poll_feedback(&mut self) -> Option<ParsedOutputReport> {
        None
    }
}
