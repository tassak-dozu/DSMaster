//! Linux virtual Xbox 360 / DualShock 4 backends. STUB.
//!
//! Keeps the Windows module's public names (`VigemClient`, `is_vigem_installed`, `x360`,
//! `ds4`) so the engine and UI are backend-agnostic. The report structs in `ioctl.rs` are
//! shared with the ViGEm backend because `emu::mapping` produces them.

#[path = "../vigem/ioctl.rs"]
pub mod ioctl;
pub mod ds4;
pub mod x360;

use crate::emu::EmuError;

/// Handle to the Linux virtual-gamepad facilities (uinput / UHID).
#[derive(Clone)]
pub struct VigemClient {
    _private: (),
}

/// Returns `true` when virtual Xbox 360 / DualShock 4 controllers can be created.
pub fn is_vigem_installed() -> bool {
    false
}

impl VigemClient {
    pub fn connect() -> Result<Self, EmuError> {
        Err(EmuError::DriverNotFound)
    }
}
