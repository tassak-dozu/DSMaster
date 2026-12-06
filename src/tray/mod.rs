//! System tray icon, desktop notifications and single-instance guard.
//!
//! The tray state model is shared; the OS integration lives in `windows.rs`
//! (Shell_NotifyIcon + named mutex) and `linux.rs` (StatusNotifierItem over D-Bus).

#[cfg_attr(windows, path = "windows.rs")]
#[cfg_attr(target_os = "linux", path = "linux.rs")]
mod platform;
pub use self::platform::*;

use crate::emu::EmulationMode;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    ShowWindow,
    ToggleVisibility,
    SetEmulation(EmulationMode),
    ToggleCloak,
    Quit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayState {
    pub window_visible: bool,
    pub emulation: EmulationMode,
    pub cloak_enabled: bool,
    pub hidhide_available: bool,
    pub connected_count: usize,
    pub battery_percent: Option<u8>,
    pub battery_charging: bool,
    pub separate_battery_icon: bool,
}

impl TrayState {
    pub fn tooltip(&self) -> String {
        let mode = match self.emulation {
            EmulationMode::None => "Passthrough",
            EmulationMode::Xbox360 => "Xbox 360",
            EmulationMode::DualShock4 => "DualShock 4",
            EmulationMode::DualSense => "DualSense",
        };
        let batt_seg = self.battery_percent.map(|pct| {
            if self.battery_charging {
                format!(" · {pct}% Charging")
            } else {
                format!(" · {pct}%")
            }
        }).unwrap_or_default();
        let raw = if self.connected_count == 0 {
            format!("DSMaster - {mode} (Idle)")
        } else if self.connected_count == 1 {
            format!("DSMaster - {mode}{batt_seg}")
        } else {
            format!(
                "DSMaster - {mode}{batt_seg} ({} connected)",
                self.connected_count
            )
        };
        let mut out = String::new();
        let mut utf16_len = 0usize;
        for ch in raw.chars() {
            let need = ch.len_utf16();
            if utf16_len + need > 127 {
                break;
            }
            out.push(ch);
            utf16_len += need;
        }
        out
    }
}

