//! Virtual Xbox 360 / DualShock 4 backend stub for macOS.
//!
//! macOS requires an Apple-entitled DriverKit HID extension (`com.apple.developer.hid.virtual.device`)
//! to create virtual USB/HID gamepads. DualSense and DualSense Edge controllers are supported
//! natively on macOS in Passthrough mode.

pub mod ds4;
#[allow(dead_code)]
#[path = "../vigem/ioctl.rs"]
pub mod ioctl;
pub mod x360;

use crate::emu::EmuError;

#[derive(Clone, Debug)]
pub struct VigemClient;

pub fn is_vigem_installed() -> bool {
    false
}

impl VigemClient {
    pub fn connect() -> Result<Self, EmuError> {
        Err(EmuError::DriverNotFound)
    }
}
