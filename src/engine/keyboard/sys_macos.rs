//! macOS keyboard & media-key injection via CoreGraphics (`CGEventPost`).
//!
//! Key codes are Windows virtual-key codes (see `profile.rs`) so profiles stay portable; they
//! are translated to macOS Carbon `kVK_*` virtual key codes (or IOKit `NX_KEYTYPE_*` media
//! keys) at injection time.

#![allow(non_camel_case_types, non_upper_case_globals)]

use std::ffi::{c_char, c_void};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};

use tracing::debug;

use crate::engine::profile::{MOD_ALT, MOD_CTRL, MOD_SHIFT, MOD_WIN};

type CGEventRef = *mut c_void;
type CGEventSourceRef = *const c_void;
type CGKeyCode = u16;
type CGEventFlags = u64;
type CGEventTapLocation = u32;

const kCGHIDEventTap: CGEventTapLocation = 0;

const kCGEventFlagMaskShift: CGEventFlags = 0x0002_0000;
const kCGEventFlagMaskControl: CGEventFlags = 0x0004_0000;
const kCGEventFlagMaskAlternate: CGEventFlags = 0x0008_0000;
const kCGEventFlagMaskCommand: CGEventFlags = 0x0010_0000;

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(cf: *const c_void);
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGEventCreateKeyboardEvent(
        source: CGEventSourceRef,
        virtual_key: CGKeyCode,
        key_down: bool,
    ) -> CGEventRef;
    fn CGEventSetFlags(event: CGEventRef, flags: CGEventFlags);
    fn CGEventPost(tap: CGEventTapLocation, event: CGEventRef);
}

#[link(name = "AppKit", kind = "framework")]
unsafe extern "C" {}

#[link(name = "objc")]
unsafe extern "C" {
    fn objc_getClass(name: *const c_char) -> *mut c_void;
    fn sel_registerName(name: *const c_char) -> *mut c_void;
    fn objc_msgSend();
    fn objc_autoreleasePoolPush() -> *mut c_void;
    fn objc_autoreleasePoolPop(pool: *mut c_void);
}

/// Carbon `Events.h` virtual key codes (ANSI layout).
mod kv {
    pub const A: u16 = 0x00;
    pub const S: u16 = 0x01;
    pub const D: u16 = 0x02;
    pub const F: u16 = 0x03;
    pub const H: u16 = 0x04;
    pub const G: u16 = 0x05;
    pub const Z: u16 = 0x06;
    pub const X: u16 = 0x07;
    pub const C: u16 = 0x08;
    pub const V: u16 = 0x09;
    pub const B: u16 = 0x0B;
    pub const Q: u16 = 0x0C;
    pub const W: u16 = 0x0D;
    pub const E: u16 = 0x0E;
    pub const R: u16 = 0x0F;
    pub const Y: u16 = 0x10;
    pub const T: u16 = 0x11;
    pub const N1: u16 = 0x12;
    pub const N2: u16 = 0x13;
    pub const N3: u16 = 0x14;
    pub const N4: u16 = 0x15;
    pub const N6: u16 = 0x16;
    pub const N5: u16 = 0x17;
    pub const EQUAL: u16 = 0x18;
    pub const N9: u16 = 0x19;
    pub const N7: u16 = 0x1A;
    pub const MINUS: u16 = 0x1B;
    pub const N8: u16 = 0x1C;
    pub const N0: u16 = 0x1D;
    pub const RIGHTBRACKET: u16 = 0x1E;
    pub const O: u16 = 0x1F;
    pub const U: u16 = 0x20;
    pub const LEFTBRACKET: u16 = 0x21;
    pub const I: u16 = 0x22;
    pub const P: u16 = 0x23;
    pub const RETURN: u16 = 0x24;
    pub const L: u16 = 0x25;
    pub const J: u16 = 0x26;
    pub const QUOTE: u16 = 0x27;
    pub const K: u16 = 0x28;
    pub const SEMICOLON: u16 = 0x29;
    pub const BACKSLASH: u16 = 0x2A;
    pub const COMMA: u16 = 0x2B;
    pub const SLASH: u16 = 0x2C;
    pub const N: u16 = 0x2D;
    pub const M: u16 = 0x2E;
    pub const PERIOD: u16 = 0x2F;
    pub const TAB: u16 = 0x30;
    pub const SPACE: u16 = 0x31;
    pub const GRAVE: u16 = 0x32;
    pub const DELETE: u16 = 0x33; // Backspace
    pub const ESCAPE: u16 = 0x35;
    pub const RIGHTCOMMAND: u16 = 0x36;
    pub const COMMAND: u16 = 0x37;
    pub const SHIFT: u16 = 0x38;
    pub const CAPSLOCK: u16 = 0x39;
    pub const OPTION: u16 = 0x3A;
    pub const CONTROL: u16 = 0x3B;
    pub const RIGHTSHIFT: u16 = 0x3C;
    pub const RIGHTOPTION: u16 = 0x3D;
    pub const RIGHTCONTROL: u16 = 0x3E;
    pub const F17: u16 = 0x40;
    pub const KP_DECIMAL: u16 = 0x41;
    pub const KP_MULTIPLY: u16 = 0x43;
    pub const KP_PLUS: u16 = 0x45;
    pub const KP_CLEAR: u16 = 0x47;
    pub const VOLUMEUP: u16 = 0x48;
    pub const VOLUMEDOWN: u16 = 0x49;
    pub const MUTE: u16 = 0x4A;
    pub const KP_DIVIDE: u16 = 0x4B;
    pub const KP_MINUS: u16 = 0x4E;
    pub const F18: u16 = 0x4F;
    pub const F19: u16 = 0x50;
    pub const KP_0: u16 = 0x52;
    pub const KP_1: u16 = 0x53;
    pub const KP_2: u16 = 0x54;
    pub const KP_3: u16 = 0x55;
    pub const KP_4: u16 = 0x56;
    pub const KP_5: u16 = 0x57;
    pub const KP_6: u16 = 0x58;
    pub const KP_7: u16 = 0x59;
    pub const F20: u16 = 0x5A;
    pub const KP_8: u16 = 0x5B;
    pub const KP_9: u16 = 0x5C;
    pub const F5: u16 = 0x60;
    pub const F6: u16 = 0x61;
    pub const F7: u16 = 0x62;
    pub const F3: u16 = 0x63;
    pub const F8: u16 = 0x64;
    pub const F9: u16 = 0x65;
    pub const F11: u16 = 0x67;
    pub const F13: u16 = 0x69;
    pub const F16: u16 = 0x6A;
    pub const F14: u16 = 0x6B;
    pub const F10: u16 = 0x6D;
    pub const F12: u16 = 0x6F;
    pub const F15: u16 = 0x71;
    pub const HELP: u16 = 0x72;
    pub const HOME: u16 = 0x73;
    pub const PAGEUP: u16 = 0x74;
    pub const FORWARDDELETE: u16 = 0x75;
    pub const F4: u16 = 0x76;
    pub const END: u16 = 0x77;
    pub const F2: u16 = 0x78;
    pub const PAGEDOWN: u16 = 0x79;
    pub const F1: u16 = 0x7A;
    pub const LEFTARROW: u16 = 0x7B;
    pub const RIGHTARROW: u16 = 0x7C;
    pub const DOWNARROW: u16 = 0x7D;
    pub const UPARROW: u16 = 0x7E;
}

/// IOKit `NX_KEYTYPE_*` values for macOS media keys.
fn vk_to_nx_media_key(vk: u16) -> Option<i32> {
    match vk {
        0xAF => Some(0),  // NX_KEYTYPE_SOUND_UP
        0xAE => Some(1),  // NX_KEYTYPE_SOUND_DOWN
        0xAD => Some(7),  // NX_KEYTYPE_MUTE
        0xB3 => Some(16), // NX_KEYTYPE_PLAY
        0xB0 => Some(17), // NX_KEYTYPE_NEXT
        0xB1 => Some(18), // NX_KEYTYPE_PREVIOUS
        _ => None,
    }
}

/// Translates a Windows virtual-key code to a macOS Carbon `kVK_*` virtual key code.
pub(crate) fn vk_to_macos_keycode(vk: u16) -> Option<u16> {
    use kv::*;
    let code = match vk {
        0x08 => DELETE,
        0x09 => TAB,
        0x0C => KP_CLEAR,
        0x0D => RETURN,
        0x10 | 0xA0 => SHIFT,
        0x11 | 0xA2 => CONTROL,
        0x12 | 0xA4 => OPTION,
        0x14 => CAPSLOCK,
        0x1B => ESCAPE,
        0x20 => SPACE,
        0x21 => PAGEUP,
        0x22 => PAGEDOWN,
        0x23 => END,
        0x24 => HOME,
        0x25 => LEFTARROW,
        0x26 => UPARROW,
        0x27 => RIGHTARROW,
        0x28 => DOWNARROW,
        0x2D | 0x2F => HELP,
        0x2E => FORWARDDELETE,
        0x30 => N0,
        0x31 => N1,
        0x32 => N2,
        0x33 => N3,
        0x34 => N4,
        0x35 => N5,
        0x36 => N6,
        0x37 => N7,
        0x38 => N8,
        0x39 => N9,
        0x41..=0x5A => {
            const LETTERS: [u16; 26] = [
                A, B, C, D, E, F, G, H, I, J, K, L, M, N, O, P, Q, R, S, T, U, V, W, X, Y, Z,
            ];
            LETTERS[usize::from(vk - 0x41)]
        }
        0x5B => COMMAND,
        0x5C => RIGHTCOMMAND,
        0x60 => KP_0,
        0x61 => KP_1,
        0x62 => KP_2,
        0x63 => KP_3,
        0x64 => KP_4,
        0x65 => KP_5,
        0x66 => KP_6,
        0x67 => KP_7,
        0x68 => KP_8,
        0x69 => KP_9,
        0x6A => KP_MULTIPLY,
        0x6B => KP_PLUS,
        0x6D => KP_MINUS,
        0x6E => KP_DECIMAL,
        0x6F => KP_DIVIDE,
        0x70 => F1,
        0x71 => F2,
        0x72 => F3,
        0x73 => F4,
        0x74 => F5,
        0x75 => F6,
        0x76 => F7,
        0x77 => F8,
        0x78 => F9,
        0x79 => F10,
        0x7A => F11,
        0x7B => F12,
        0x7C => F13,
        0x7D => F14,
        0x7E => F15,
        0x7F => F16,
        0x80 => F17,
        0x81 => F18,
        0x82 => F19,
        0x83 => F20,
        0xA1 => RIGHTSHIFT,
        0xA3 => RIGHTCONTROL,
        0xA5 => RIGHTOPTION,
        0xAD => MUTE,
        0xAE => VOLUMEDOWN,
        0xAF => VOLUMEUP,
        0xBA => SEMICOLON,
        0xBB => EQUAL,
        0xBC => COMMA,
        0xBD => MINUS,
        0xBE => PERIOD,
        0xBF => SLASH,
        0xC0 => GRAVE,
        0xDB => LEFTBRACKET,
        0xDC => BACKSLASH,
        0xDD => RIGHTBRACKET,
        0xDE => QUOTE,
        _ => return None,
    };
    Some(code)
}

const MODIFIER_KEYS: [(u8, u16, CGEventFlags); 4] = [
    (MOD_CTRL, kv::CONTROL, kCGEventFlagMaskControl),
    (MOD_SHIFT, kv::SHIFT, kCGEventFlagMaskShift),
    (MOD_ALT, kv::OPTION, kCGEventFlagMaskAlternate),
    (MOD_WIN, kv::COMMAND, kCGEventFlagMaskCommand),
];

fn modifiers_to_flags(modifiers: u8) -> CGEventFlags {
    let mut flags = 0u64;
    for &(bit, _, mask) in &MODIFIER_KEYS {
        if (modifiers & bit) != 0 {
            flags |= mask;
        }
    }
    flags
}

fn post_key(code: CGKeyCode, down: bool, flags: CGEventFlags) {
    let ev = unsafe { CGEventCreateKeyboardEvent(ptr::null(), code, down) };
    if ev.is_null() {
        return;
    }
    if flags != 0 {
        unsafe { CGEventSetFlags(ev, flags) };
    }
    unsafe {
        CGEventPost(kCGHIDEventTap, ev);
        CFRelease(ev.cast_const());
    }
}

fn post_media_key(nx_key: i32, down: bool) {
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct NSPoint {
        x: f64,
        y: f64,
    }
    unsafe {
        let pool = objc_autoreleasePoolPush();
        let ns_event_cls = objc_getClass(c"NSEvent".as_ptr());
        if !ns_event_cls.is_null() {
            let sel = sel_registerName(
                c"otherEventWithType:location:modifierFlags:timestamp:windowNumber:context:subtype:data1:data2:"
                    .as_ptr(),
            );
            let msg: unsafe extern "C" fn(
                *mut c_void,
                *mut c_void,
                u64,     // NSSystemDefined = 14
                NSPoint, // location
                u64,     // modifierFlags
                f64,     // timestamp
                isize,   // windowNumber
                *mut c_void,
                i16,     // subtype = 8 (NX_SUBTYPE_AUX_CONTROL_BUTTONS)
                isize,   // data1
                isize,   // data2
            ) -> *mut c_void = std::mem::transmute(objc_msgSend as *const ());

            let state = if down { 0x0A00isize } else { 0x0B00isize };
            let data1 = ((nx_key as isize) << 16) | state;
            let ns_ev = msg(
                ns_event_cls,
                sel,
                14,
                NSPoint { x: 0.0, y: 0.0 },
                state as u64,
                0.0,
                0,
                ptr::null_mut(),
                8,
                data1,
                -1,
            );
            if !ns_ev.is_null() {
                let sel_cg = sel_registerName(c"CGEvent".as_ptr());
                let msg_cg: unsafe extern "C" fn(*mut c_void, *mut c_void) -> CGEventRef =
                    std::mem::transmute(objc_msgSend as *const ());
                let cg = msg_cg(ns_ev, sel_cg);
                if !cg.is_null() {
                    CGEventPost(kCGHIDEventTap, cg);
                }
            }
        }
        objc_autoreleasePoolPop(pool);
    }
}

#[derive(Clone, Copy)]
enum Phase {
    Down,
    Up,
    Tap,
}

fn send_modifiers(modifiers: u8, down: bool) {
    if modifiers == 0 {
        return;
    }
    let flags = if down { modifiers_to_flags(modifiers) } else { 0 };
    if down {
        for &(bit, code, _) in &MODIFIER_KEYS {
            if (modifiers & bit) != 0 {
                post_key(code, true, flags);
            }
        }
    } else {
        for &(bit, code, _) in MODIFIER_KEYS.iter().rev() {
            if (modifiers & bit) != 0 {
                post_key(code, false, 0);
            }
        }
    }
}

fn send(vk: u16, modifiers: u8, phase: Phase) {
    if modifiers == 0
        && let Some(nx_key) = vk_to_nx_media_key(vk)
    {
        match phase {
            Phase::Down => post_media_key(nx_key, true),
            Phase::Up => post_media_key(nx_key, false),
            Phase::Tap => {
                post_media_key(nx_key, true);
                post_media_key(nx_key, false);
            }
        }
        return;
    }

    let Some(code) = vk_to_macos_keycode(vk) else {
        static LOGGED: AtomicBool = AtomicBool::new(false);
        if !LOGGED.swap(true, Ordering::Relaxed) {
            debug!(
                vk = format_args!("0x{vk:02X}"),
                "No macOS virtual key mapping; ignored"
            );
        }
        return;
    };

    let flags = modifiers_to_flags(modifiers);
    match phase {
        Phase::Down => {
            send_modifiers(modifiers, true);
            post_key(code, true, flags);
        }
        Phase::Up => {
            post_key(code, false, flags);
            send_modifiers(modifiers, false);
        }
        Phase::Tap => {
            send_modifiers(modifiers, true);
            post_key(code, true, flags);
            post_key(code, false, flags);
            send_modifiers(modifiers, false);
        }
    }
}

pub(super) fn send_combo_down(vk: u16, modifiers: u8) {
    send(vk, modifiers, Phase::Down);
}

pub(super) fn send_combo_up(vk: u16, modifiers: u8) {
    send(vk, modifiers, Phase::Up);
}

pub fn send_combo_tap(vk: u16, modifiers: u8) {
    send(vk, modifiers, Phase::Tap);
}

/// Hotkey recording on macOS is driven by GPUI key events in the UI.
pub fn poll_recorded_hotkey() -> Option<Result<(u16, u8), ()>> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_letters_digits_function_keys_and_media() {
        for vk in 0x41..=0x5A {
            assert!(vk_to_macos_keycode(vk).is_some(), "missing letter 0x{vk:02X}");
        }
        for vk in 0x30..=0x39 {
            assert!(vk_to_macos_keycode(vk).is_some(), "missing digit 0x{vk:02X}");
        }
        for vk in 0x70..=0x7B {
            assert!(vk_to_macos_keycode(vk).is_some(), "missing F-key 0x{vk:02X}");
        }
        assert!(vk_to_nx_media_key(0xB3).is_some());
        assert!(vk_to_nx_media_key(0xAD).is_some());
    }

    #[test]
    fn modifier_flags_combine_correctly() {
        assert_eq!(
            modifiers_to_flags(MOD_CTRL | MOD_WIN),
            kCGEventFlagMaskControl | kCGEventFlagMaskCommand
        );
    }
}
