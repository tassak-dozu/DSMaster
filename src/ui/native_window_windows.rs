//! Native window helpers by raw `HWND`: show/hide of the main window (hide-to-tray) and
//! placement of the tray flyout.

use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Dwm::{
    DWMWA_BORDER_COLOR, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{
    HWND_TOPMOST, IsIconic, IsWindowVisible, SW_HIDE, SW_SHOW, SWP_NOSIZE, SetForegroundWindow,
    SetWindowPos, ShowWindow,
};

#[inline]
fn hwnd(raw: isize) -> Option<HWND> {
    (raw != 0).then(|| HWND(raw as *mut core::ffi::c_void))
}

/// The Windows notification area is always present.
pub fn tray_host_available() -> bool {
    true
}

pub fn is_minimized_or_hidden(raw: isize) -> bool {
    let Some(hwnd) = hwnd(raw) else {
        return false;
    };
    unsafe { !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() }
}

/// Hides the window. Returns `false` when there is no native window handle.
pub fn hide(raw: isize) -> bool {
    let Some(hwnd) = hwnd(raw) else {
        return false;
    };
    unsafe {
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
    true
}

/// Shows and focuses the window. Returns `false` when there is no native window handle.
pub fn show(raw: isize) -> bool {
    let Some(hwnd) = hwnd(raw) else {
        return false;
    };
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
    }
    true
}

/// Gap between the flyout and the taskbar / screen edge, in logical pixels.
const FLYOUT_GAP: f32 = 12.0;

/// Shows the tray flyout (`w × h` logical pixels) above the taskbar next to `anchor`, the
/// tray icon's screen point in physical pixels, on the monitor that holds it; rounded
/// Windows 11 corners and a hairline border colour `border_rgb`. Returns `false` without a
/// native window handle.
pub fn place_flyout(raw: isize, anchor: (i32, i32), w: f32, h: f32, border_rgb: u32) -> bool {
    let Some(hwnd) = hwnd(raw) else {
        return false;
    };
    let pt = POINT {
        x: anchor.0,
        y: anchor.1,
    };
    unsafe {
        let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(mon, &mut info).as_bool() {
            return false;
        }
        let (mut dx, mut dy) = (96u32, 96u32);
        let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        let scale = dx as f32 / 96.0;
        let (pw, ph, gap) = (
            (w * scale).round() as i32,
            (h * scale).round() as i32,
            (FLYOUT_GAP * scale).round() as i32,
        );
        let (x, y) = flyout_origin(info.rcWork, pt, pw, ph, gap);
        // Move onto the target monitor first so a DPI change resizes the window before the
        // final size is applied.
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, 0, 0, SWP_NOSIZE);
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, pw, ph, Default::default());
        let corner = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&raw const corner).cast(),
            std::mem::size_of_val(&corner) as u32,
        );
        // COLORREF is 0x00BBGGRR.
        let colorref = ((border_rgb & 0xFF) << 16) | (border_rgb & 0xFF00) | (border_rgb >> 16);
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_BORDER_COLOR, (&raw const colorref).cast(), 4);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
    }
    true
}

/// Top-left of a `w × h` flyout in the work area `work`: horizontally centred on the anchor,
/// against whichever horizontal edge the anchor (the taskbar) is closer to, kept `gap` inside.
fn flyout_origin(work: RECT, anchor: POINT, w: i32, h: i32, gap: i32) -> (i32, i32) {
    let clamp = |v: i32, lo: i32, hi: i32| v.min(hi).max(lo);
    let x = clamp(anchor.x - w / 2, work.left + gap, work.right - w - gap);
    let y = if anchor.y > (work.top + work.bottom) / 2 {
        work.bottom - h - gap
    } else {
        work.top + gap
    };
    (x, y)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flyout_sits_above_a_bottom_taskbar_inside_the_work_area() {
        let work = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1032,
        };
        // Tray icon near the bottom-right corner.
        let (x, y) = flyout_origin(work, POINT { x: 1880, y: 1060 }, 360, 480, 12);
        assert_eq!((x, y), (1920 - 360 - 12, 1032 - 480 - 12));
        // Top taskbar: hangs below it.
        let work = RECT {
            left: 0,
            top: 48,
            right: 1920,
            bottom: 1080,
        };
        assert_eq!(
            flyout_origin(work, POINT { x: 900, y: 20 }, 360, 480, 12),
            (720, 60)
        );
    }
}
