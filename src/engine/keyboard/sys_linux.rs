//! Linux keyboard injection. STUB — to be replaced by a uinput virtual keyboard.
//!
//! Key codes are Windows virtual-key codes (see `profile.rs`); this backend maps them to
//! evdev `KEY_*` codes.

pub(super) fn send_combo_down(_vk: u16, _modifiers: u8) {}

pub(super) fn send_combo_up(_vk: u16, _modifiers: u8) {}

pub fn send_combo_tap(_vk: u16, _modifiers: u8) {}

/// Hotkey recording on Linux is driven by GPUI key events in the UI; there is no global
/// key-state polling, so this always reports "nothing pressed".
pub fn poll_recorded_hotkey() -> Option<Result<(u16, u8), ()>> {
    None
}
