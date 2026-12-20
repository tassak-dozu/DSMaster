//! System tray icon, desktop notifications and single-instance guard.
//!
//! The tray state model is shared; the OS integration lives in `windows.rs`
//! (Shell_NotifyIcon + named mutex) and `linux.rs` (StatusNotifierItem over D-Bus).

#[cfg_attr(windows, path = "windows.rs")]
#[cfg_attr(target_os = "linux", path = "linux.rs")]
#[cfg_attr(target_os = "macos", path = "macos.rs")]
mod platform;
pub use self::platform::*;

use crate::emu::EmulationMode;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrayAction {
    ShowWindow,
    /// Linux tray menu / middle-click (Windows: left-click shows, right-click opens the flyout).
    #[cfg_attr(windows, allow(dead_code))]
    ToggleVisibility,
    SetEmulation(EmulationMode),
    /// Assign (or unpin with `None`) a profile for a controller (shared TrayFlyout).
    SetControllerProfile {
        mac: [u8; 6],
        profile: Option<String>,
    },
    /// Disconnect a Bluetooth controller (shared TrayFlyout).
    DisconnectBluetooth([u8; 6]),
    Quit,
    /// Open the tray flyout anchored at this screen point (physical pixels on Windows/X11,
    /// logical screen coords on Wayland).
    OpenFlyout {
        x: i32,
        y: i32,
    },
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
        let batt_seg = self
            .battery_percent
            .map(|pct| {
                if self.battery_charging {
                    format!(" · {pct}% Charging")
                } else {
                    format!(" · {pct}%")
                }
            })
            .unwrap_or_default();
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

/// Renders the horizontal battery tray glyph shared by every platform tray backend.
///
/// Returns `(width, height, pixels)` where `pixels` is top-down, straight (non-premultiplied)
/// RGBA8. Both dimensions are clamped to `16..=64`.
///
/// - `battery_percent = None` renders a muted outline (disconnected / idle).
/// - `battery_percent = Some(pct)` fills proportionally with green (>40%), amber (21–40%),
///   or red (<=20%), and overlays a white lightning bolt when `charging` is true.
pub(crate) fn render_battery_icon_rgba(
    width: usize,
    height: usize,
    battery_percent: Option<u8>,
    charging: bool,
) -> (usize, usize, Vec<u8>) {
    let w = width.clamp(16, 64);
    let h = height.clamp(16, 64);
    let mut buf = vec![0u8; w * h * 4];

    let set_px = |buf: &mut [u8], x: usize, y: usize, r: u8, g: u8, b: u8, a: u8| {
        if x >= w || y >= h {
            return;
        }
        let off = (y * w + x) * 4;
        buf[off] = r;
        buf[off + 1] = g;
        buf[off + 2] = b;
        buf[off + 3] = a;
    };

    // Scale coordinates cleanly from a 16x16 logical grid
    let sx = |v: f32| ((v / 16.0) * (w as f32)).round() as usize;
    let sy = |v: f32| ((v / 16.0) * (h as f32)).round() as usize;

    let x0 = sx(1.0);
    let x1 = sx(13.0).min(w - 2);
    let y0 = sy(4.0);
    let y1 = sy(12.0).min(h - 1);
    let border = (w / 16).max(1);

    let (or, og, ob, oa) = if battery_percent.is_some() {
        (235u8, 240u8, 248u8, 255u8)
    } else {
        (140u8, 148u8, 162u8, 210u8)
    };

    // Battery body outline (slightly rounded outer corners)
    for y in y0..=y1 {
        for x in x0..=x1 {
            let is_corner = (x == x0 || x == x1) && (y == y0 || y == y1);
            if is_corner {
                continue;
            }
            let on_edge = x < x0 + border || x + border > x1 || y < y0 + border || y + border > y1;
            if on_edge {
                set_px(&mut buf, x, y, or, og, ob, oa);
            } else {
                // Dark translucent interior for contrast on both light and dark panels
                set_px(&mut buf, x, y, 20, 24, 30, 190);
            }
        }
    }

    // Positive battery terminal nub on the right
    let nub_x0 = (x1 + 1).min(w - 1);
    let nub_x1 = (x1 + border.max(1) + 1).min(w - 1);
    let nub_y0 = sy(6.0);
    let nub_y1 = sy(10.0).min(h - 1);
    for y in nub_y0..=nub_y1 {
        for x in nub_x0..=nub_x1 {
            set_px(&mut buf, x, y, or, og, ob, oa);
        }
    }

    // Fill level
    if let Some(pct) = battery_percent {
        let clamped = pct.min(100);
        let pad = border + (w / 16).max(1);
        let fx0 = x0 + pad;
        let fx1 = x1.saturating_sub(pad);
        let fy0 = y0 + pad;
        let fy1 = y1.saturating_sub(pad);
        if fx1 >= fx0 && fy1 >= fy0 {
            let max_w = fx1 - fx0 + 1;
            let fill_w = if clamped == 0 {
                0
            } else {
                (((max_w as f32) * (clamped as f32) / 100.0).round() as usize).clamp(1, max_w)
            };
            let (fr, fg, fb) = if charging {
                (52, 211, 153) // Emerald green
            } else if clamped > 40 {
                (74, 222, 128) // Crisp green
            } else if clamped > 20 {
                (251, 191, 36) // Warm amber
            } else {
                (248, 113, 113) // Alert red
            };
            for y in fy0..=fy1 {
                for x in fx0..(fx0 + fill_w) {
                    set_px(&mut buf, x, y, fr, fg, fb, 255);
                }
            }
        }
    }

    // Charging lightning bolt overlay in center of the battery
    if charging {
        let cx = (x0 + x1) as f32 * 0.5;
        let cy = (y0 + y1) as f32 * 0.5;
        let scale = (h as f32) / 16.0;
        let bolt_pts: [(f32, f32); 7] = [
            (0.8, -3.5),
            (-1.8, 0.2),
            (0.2, 0.2),
            (-0.8, 3.5),
            (1.8, -0.2),
            (-0.2, -0.2),
            (0.0, 0.0),
        ];
        for &(bx, by) in &bolt_pts {
            let px_x = (cx + bx * scale).round() as isize;
            let px_y = (cy + by * scale).round() as isize;
            for dy in 0..border.max(1) as isize {
                for dx in 0..border.max(1) as isize {
                    let tx = px_x + dx;
                    let ty = px_y + dy;
                    if tx >= 0 && ty >= 0 {
                        set_px(&mut buf, tx as usize, ty as usize, 255, 255, 255, 255);
                    }
                }
            }
        }
    }

    (w, h, buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn battery_icon_rgba_is_clamped_and_drawn() {
        let (w, h, px) = render_battery_icon_rgba(8, 200, Some(75), true);
        assert_eq!((w, h), (16, 64));
        assert_eq!(px.len(), 16 * 64 * 4);

        let (w, h, px) = render_battery_icon_rgba(32, 32, None, false);
        assert_eq!((w, h), (32, 32));
        let opaque = px.chunks_exact(4).filter(|p| p[3] > 0).count();
        assert!(opaque > 100);
        // Top-left corner stays transparent.
        assert_eq!(px[3], 0);
    }
}
