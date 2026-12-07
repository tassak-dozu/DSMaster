//! Native show/hide of the main window by raw `HWND` (for hide-to-tray).

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    IsIconic, IsWindowVisible, SW_HIDE, SW_SHOW, SetForegroundWindow, ShowWindow,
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
