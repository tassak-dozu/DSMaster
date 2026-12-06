//! Linux virtual Xbox 360 / DualShock 4 backends.
//!
//! * Xbox 360: a `/dev/uinput` evdev gamepad that mirrors the kernel `xpad` driver's device
//!   (name, IDs, key/axis set, axis polarity and memless `FF_RUMBLE`), so SDL / Steam / Proton
//!   map it exactly like a wired Xbox 360 pad.
//! * DualShock 4: a `/dev/uhid` HID device (USB DS4 v2, `054C:09CC`) bound by the kernel's
//!   `hid-playstation` driver and exposed through hidraw for SDL's HIDAPI driver.
//!
//! Keeps the Windows module's public names (`VigemClient`, `is_vigem_installed`, `x360`,
//! `ds4`) so the engine and UI are backend-agnostic. The report structs in `ioctl.rs` are
//! shared with the ViGEm backend because `emu::mapping` produces them.

// Only the report structs are used on Linux; the ViGEm IOCTL codes are Windows-only.
pub mod ds4;
#[allow(dead_code)]
#[path = "../vigem/ioctl.rs"]
pub mod ioctl;
#[cfg(test)]
mod live_tests;
pub(crate) mod sys;
pub mod x360;

use std::sync::atomic::{AtomicBool, Ordering};

use tracing::{info, warn};

use crate::emu::EmuError;

pub(crate) const UINPUT_PATH: &str = "/dev/uinput";
pub(crate) use crate::emu::dualsense::uhid::UHID_PATH;

/// Handle to the Linux virtual-gamepad facilities (uinput for Xbox 360, UHID for DualShock 4).
///
/// Holds no open file descriptors itself: every target opens its own `/dev/uinput` or
/// `/dev/uhid` handle, whose lifetime is the lifetime of the virtual device.
#[derive(Clone, Debug)]
pub struct VigemClient {
    _private: (),
}

/// Returns `true` when virtual Xbox 360 controllers can be created (`/dev/uinput` writable).
pub fn is_vigem_installed() -> bool {
    sys::is_device_writable(UINPUT_PATH)
}

impl VigemClient {
    /// Verifies `/dev/uinput` is accessible. `/dev/uhid` (needed only for DualShock 4) is
    /// checked again when a DS4 target is created, so its absence never blocks Xbox 360 mode.
    pub fn connect() -> Result<Self, EmuError> {
        static LOGGED: AtomicBool = AtomicBool::new(false);
        if let Err(e) = sys::open_rw_nonblock(UINPUT_PATH) {
            if !LOGGED.swap(true, Ordering::Relaxed) {
                warn!(
                    error = %e,
                    "{UINPUT_PATH} is not writable: virtual Xbox 360 / DualShock 4 controllers are \
                     unavailable (load the `uinput` module and install DSMaster's udev rules)"
                );
            }
            return Err(EmuError::DriverNotFound);
        }
        if !sys::is_device_writable(UHID_PATH) && !LOGGED.swap(true, Ordering::Relaxed) {
            info!(
                "{UHID_PATH} is not writable: DualShock 4 / DualSense emulation will be unavailable \
                 (load the `uhid` module and install DSMaster's udev rules)"
            );
        }
        Ok(Self { _private: () })
    }
}
