//! Native show/hide of the main `NSWindow` on macOS (for hide-to-tray).
//!
//! `raw` is the `NSView` pointer from `RawWindowHandle::AppKit`; `-[NSView window]` resolves
//! the enclosing `NSWindow`.

use std::ffi::{c_char, c_void};
use std::ptr;

#[link(name = "AppKit", kind = "framework")]
unsafe extern "C" {}

#[link(name = "objc")]
unsafe extern "C" {
    fn objc_getClass(name: *const c_char) -> *mut c_void;
    fn sel_registerName(name: *const c_char) -> *mut c_void;
    fn objc_msgSend();
}

unsafe fn ns_window_from_raw(raw: isize) -> *mut c_void {
    if raw == 0 {
        return ptr::null_mut();
    }
    let ns_view = raw as *mut c_void;
    let msg: unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void =
        unsafe { std::mem::transmute(objc_msgSend as *const ()) };
    unsafe { msg(ns_view, sel_registerName(c"window".as_ptr())) }
}

pub fn place_flyout(_raw: isize, _anchor: (i32, i32), _w: f32, _h: f32, _border_rgb: u32) -> bool {
    false
}

pub fn tray_host_available() -> bool {
    crate::tray::tray_host_available()
}

pub fn is_minimized_or_hidden(raw: isize) -> bool {
    unsafe {
        let win = ns_window_from_raw(raw);
        if win.is_null() {
            return false;
        }
        let msg_bool: unsafe extern "C" fn(*mut c_void, *mut c_void) -> i8 =
            std::mem::transmute(objc_msgSend as *const ());
        let visible = msg_bool(win, sel_registerName(c"isVisible".as_ptr())) != 0;
        let mini = msg_bool(win, sel_registerName(c"isMiniaturized".as_ptr())) != 0;
        !visible || mini
    }
}

pub fn hide(raw: isize) -> bool {
    unsafe {
        let win = ns_window_from_raw(raw);
        if win.is_null() {
            return false;
        }
        let msg: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) =
            std::mem::transmute(objc_msgSend as *const ());
        msg(win, sel_registerName(c"orderOut:".as_ptr()), ptr::null_mut());
        true
    }
}

pub fn show(raw: isize) -> bool {
    unsafe {
        let win = ns_window_from_raw(raw);
        if win.is_null() {
            return false;
        }
        let msg_bool: unsafe extern "C" fn(*mut c_void, *mut c_void) -> i8 =
            std::mem::transmute(objc_msgSend as *const ());
        let msg_arg: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) =
            std::mem::transmute(objc_msgSend as *const ());
        if msg_bool(win, sel_registerName(c"isMiniaturized".as_ptr())) != 0 {
            msg_arg(
                win,
                sel_registerName(c"deminiaturize:".as_ptr()),
                ptr::null_mut(),
            );
        }
        msg_arg(
            win,
            sel_registerName(c"makeKeyAndOrderFront:".as_ptr()),
            ptr::null_mut(),
        );
        let app_cls = objc_getClass(c"NSApplication".as_ptr());
        if !app_cls.is_null() {
            let msg_id: unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void =
                std::mem::transmute(objc_msgSend as *const ());
            let app = msg_id(app_cls, sel_registerName(c"sharedApplication".as_ptr()));
            if !app.is_null() {
                let msg_act: unsafe extern "C" fn(*mut c_void, *mut c_void, i8) =
                    std::mem::transmute(objc_msgSend as *const ());
                msg_act(
                    app,
                    sel_registerName(c"activateIgnoringOtherApps:".as_ptr()),
                    1,
                );
            }
        }
        true
    }
}
