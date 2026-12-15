pub mod audio_bridge;
// Virtual system audio endpoints: USB/IP UAC device on Windows, PipeWire/PulseAudio on Linux.
#[cfg_attr(target_os = "linux", path = "audio_device_linux.rs")]
#[cfg_attr(target_os = "macos", path = "audio_device_macos.rs")]
pub mod audio_device;
// Virtual DualSense: USB/IP (`usbip-win2`) on Windows, UHID on Linux.
#[cfg_attr(target_os = "linux", path = "dualsense_linux/mod.rs")]
#[cfg_attr(target_os = "macos", path = "dualsense_macos/mod.rs")]
pub mod dualsense;
pub mod mapping;
// Virtual Xbox 360 / DualShock 4: ViGEmBus on Windows, uinput/UHID on Linux.
#[cfg_attr(target_os = "linux", path = "vigem_linux/mod.rs")]
#[cfg_attr(target_os = "macos", path = "vigem_macos/mod.rs")]
pub mod vigem;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use self::dualsense::{UsbipDualSenseTarget, VirtualDualSenseConfig};
use self::vigem::VigemClient;
use crate::engine::processing::ProcessedInput;
use crate::protocol::constants::DS_INPUT_REPORT_USB_SIZE;
use crate::protocol::{ParsedOutputReport, encode_usb_input_report};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum EmulationMode {
    None,
    #[default]
    Xbox360,
    DualShock4,
    DualSense,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FeedbackState {
    /// Rumble motor intensities as `(large_motor, small_motor)`.
    pub rumble: Option<(u8, u8)>,
    pub lightbar_rgb: Option<[u8; 3]>,
    pub player_leds: Option<u8>,
    pub left_trigger_raw: Option<[u8; 11]>,
    pub right_trigger_raw: Option<[u8; 11]>,
}

impl From<ParsedOutputReport> for FeedbackState {
    #[inline]
    fn from(r: ParsedOutputReport) -> Self {
        Self {
            rumble: r.rumble,
            lightbar_rgb: r.lightbar_rgb,
            player_leds: r.player_leds,
            left_trigger_raw: r.left_trigger_raw,
            right_trigger_raw: r.right_trigger_raw,
        }
    }
}

#[derive(Debug, Error)]
pub enum EmuError {
    #[cfg_attr(windows, error("ViGEmBus driver not found; install Nefarius ViGEmBus"))]
    #[cfg_attr(
        target_os = "linux",
        error("virtual controllers are unavailable; set up permissions in Settings > System permissions")
    )]
    #[cfg_attr(
        target_os = "macos",
        error("virtual controller emulation is unavailable on macOS; use Passthrough mode")
    )]
    DriverNotFound,
    #[error("ViGEmBus version mismatch or rejected")]
    #[cfg_attr(not(windows), allow(dead_code))]
    IncompatibleVersion,
    #[error("no free ViGEmBus target serial slot")]
    #[cfg_attr(not(windows), allow(dead_code))]
    NoFreeSlot,
    #[error("virtual DualSense backend error: {0}")]
    VirtualDualSense(String),
    #[error("Win32 API {0} failed with code 0x{1:08X}")]
    #[cfg_attr(not(windows), allow(dead_code))]
    Win32(&'static str, u32),
    #[error("OS error in {0}: code {1}")]
    Os(&'static str, u32),
}

pub trait VirtualController: Send {
    fn submit(&mut self, input: &ProcessedInput) -> Result<(), EmuError>;
    fn poll_feedback(&mut self) -> Option<FeedbackState>;
}

/// Transport-agnostic container of available virtual controller backends shared across sessions.
#[derive(Clone, Default)]
pub struct EmuBackends {
    pub vigem: Option<VigemClient>,
}

impl EmuBackends {
    /// Spawns a Virtual DualSense target via the configured USB/IP (`usbip-win2`) backend.
    pub fn spawn_dualsense(
        &self,
        config: VirtualDualSenseConfig,
    ) -> Result<Box<dyn VirtualController>, EmuError> {
        let target = UsbipDualSenseTarget::spawn(config).map_err(EmuError::VirtualDualSense)?;
        Ok(Box::new(target))
    }
}

impl VirtualController for UsbipDualSenseTarget {
    #[inline]
    fn submit(&mut self, input: &ProcessedInput) -> Result<(), EmuError> {
        let mut report = [0u8; DS_INPUT_REPORT_USB_SIZE];
        let raw = input.to_raw_input_state();
        encode_usb_input_report(&raw, &mut report);
        self.submit_report(&report);
        Ok(())
    }

    #[inline]
    fn poll_feedback(&mut self) -> Option<FeedbackState> {
        UsbipDualSenseTarget::poll_feedback(self).map(FeedbackState::from)
    }
}
