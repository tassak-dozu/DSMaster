//! Linux virtual Xbox 360 / DualShock 4 backends.
//!
//! * Xbox 360: a `/dev/uinput` evdev gamepad that mirrors the kernel `xpad` driver's device
//!   (name, IDs, key/axis set, axis polarity and memless `FF_RUMBLE`), so SDL / Steam / Proton
//!   map it exactly like a wired Xbox 360 pad.
//! * DualShock 4: a `/dev/uhid` HID device (USB DS4 v2, `054C:09CC`) bound by the kernel's
//!   `hid-playstation` driver and exposed through hidraw for SDL's HIDAPI driver.
//!
//! Keeps the Windows module's public names (`VigemClient`, `is_vigem_installed`, `x360`,
//! `ds4`) so the engine and UI are backend-agnostic.

pub mod ds4;
// Only the report structs (produced by `emu::mapping`) are used on Linux.
#[allow(dead_code)]
#[path = "../vigem/ioctl.rs"]
pub mod ioctl;
#[cfg(test)]
mod live_tests;
pub(crate) mod sys;
pub mod x360;

use crate::emu::EmuError;

pub(crate) const UINPUT_PATH: &str = "/dev/uinput";

/// The Linux targets open their own kernel devices when selected.
#[derive(Clone, Debug)]
pub struct VigemClient;

/// Returns `true` when virtual Xbox 360 controllers can be created (`/dev/uinput` writable).
pub fn is_vigem_installed() -> bool {
    sys::is_device_writable(UINPUT_PATH)
}

impl VigemClient {
    /// Keep the shared engine API. Checking permissions at target creation also lets a
    /// newly attached controller use permissions granted since DSMaster started.
    pub fn connect() -> Result<Self, EmuError> {
        Ok(Self)
    }
}
