//! Native show/hide of the main window by raw `HWND` (for hide-to-tray).

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    IsIconic, IsWindowVisible, SW_HIDE, SW_SHOW, SetForegroundWindow, ShowWindow,
};

#[inline]
fn hwnd(raw: isize) -> Option<HWND> {
    (raw != 0).then(|| HWND(raw as *mut core::ffi::c_void))
}

pub fn is_minimized_or_hidden(raw: isize) -> bool {
    let Some(hwnd) = hwnd(raw) else {
        return false;
    };
    unsafe { !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() }
}

pub fn hide(raw: isize) {
    if let Some(hwnd) = hwnd(raw) {
        unsafe {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
    }
}

pub fn show(raw: isize) {
    if let Some(hwnd) = hwnd(raw) {
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
        }
    }
}
