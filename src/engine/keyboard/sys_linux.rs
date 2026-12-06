//! Linux keyboard injection through a process-wide uinput virtual keyboard.
//!
//! Key codes are Windows virtual-key codes (see `profile.rs`) so profiles stay portable; they
//! are translated to evdev `KEY_*` codes here at injection time. The virtual keyboard is
//! created lazily on the first injected key and shared by every controller session.

use std::sync::atomic::{AtomicBool, Ordering};

use tracing::debug;

use crate::engine::profile::{MOD_ALT, MOD_CTRL, MOD_SHIFT, MOD_WIN};
use crate::engine::uinput::{DeviceSpec, LazyDevice, RawEvent};

/// evdev key codes (`linux/input-event-codes.h`) used by the VK table.
mod key {
    pub const ESC: u16 = 1;
    pub const N1: u16 = 2; // KEY_1..KEY_9 are 2..=10
    pub const N0: u16 = 11;
    pub const MINUS: u16 = 12;
    pub const EQUAL: u16 = 13;
    pub const BACKSPACE: u16 = 14;
    pub const TAB: u16 = 15;
    pub const Q: u16 = 16;
    pub const W: u16 = 17;
    pub const E: u16 = 18;
    pub const R: u16 = 19;
    pub const T: u16 = 20;
    pub const Y: u16 = 21;
    pub const U: u16 = 22;
    pub const I: u16 = 23;
    pub const O: u16 = 24;
    pub const P: u16 = 25;
    pub const LEFTBRACE: u16 = 26;
    pub const RIGHTBRACE: u16 = 27;
    pub const ENTER: u16 = 28;
    pub const LEFTCTRL: u16 = 29;
    pub const A: u16 = 30;
    pub const S: u16 = 31;
    pub const D: u16 = 32;
    pub const F: u16 = 33;
    pub const G: u16 = 34;
    pub const H: u16 = 35;
    pub const J: u16 = 36;
    pub const K: u16 = 37;
    pub const L: u16 = 38;
    pub const SEMICOLON: u16 = 39;
    pub const APOSTROPHE: u16 = 40;
    pub const GRAVE: u16 = 41;
    pub const LEFTSHIFT: u16 = 42;
    pub const BACKSLASH: u16 = 43;
    pub const Z: u16 = 44;
    pub const X: u16 = 45;
    pub const C: u16 = 46;
    pub const V: u16 = 47;
    pub const B: u16 = 48;
    pub const N: u16 = 49;
    pub const M: u16 = 50;
    pub const COMMA: u16 = 51;
    pub const DOT: u16 = 52;
    pub const SLASH: u16 = 53;
    pub const RIGHTSHIFT: u16 = 54;
    pub const KPASTERISK: u16 = 55;
    pub const LEFTALT: u16 = 56;
    pub const SPACE: u16 = 57;
    pub const CAPSLOCK: u16 = 58;
    pub const F1: u16 = 59; // KEY_F1..KEY_F10 are 59..=68
    pub const NUMLOCK: u16 = 69;
    pub const SCROLLLOCK: u16 = 70;
    pub const KP7: u16 = 71;
    pub const KP8: u16 = 72;
    pub const KP9: u16 = 73;
    pub const KPMINUS: u16 = 74;
    pub const KP4: u16 = 75;
    pub const KP5: u16 = 76;
    pub const KP6: u16 = 77;
    pub const KPPLUS: u16 = 78;
    pub const KP1: u16 = 79;
    pub const KP2: u16 = 80;
    pub const KP3: u16 = 81;
    pub const KP0: u16 = 82;
    pub const KPDOT: u16 = 83;
    pub const KEY_102ND: u16 = 86;
    pub const F11: u16 = 87;
    pub const F12: u16 = 88;
    pub const HENKAN: u16 = 92;
    pub const MUHENKAN: u16 = 94;
    pub const RIGHTCTRL: u16 = 97;
    pub const KPSLASH: u16 = 98;
    pub const SYSRQ: u16 = 99;
    pub const RIGHTALT: u16 = 100;
    pub const HOME: u16 = 102;
    pub const UP: u16 = 103;
    pub const PAGEUP: u16 = 104;
    pub const LEFT: u16 = 105;
    pub const RIGHT: u16 = 106;
    pub const END: u16 = 107;
    pub const DOWN: u16 = 108;
    pub const PAGEDOWN: u16 = 109;
    pub const INSERT: u16 = 110;
    pub const DELETE: u16 = 111;
    pub const MUTE: u16 = 113;
    pub const VOLUMEDOWN: u16 = 114;
    pub const VOLUMEUP: u16 = 115;
    pub const PAUSE: u16 = 119;
    pub const KPCOMMA: u16 = 121;
    pub const HANGEUL: u16 = 122;
    pub const HANJA: u16 = 123;
    pub const LEFTMETA: u16 = 125;
    pub const RIGHTMETA: u16 = 126;
    pub const COMPOSE: u16 = 127;
    pub const STOP: u16 = 128;
    pub const HELP: u16 = 138;
    pub const CALC: u16 = 140;
    pub const SLEEP: u16 = 142;
    pub const FILE: u16 = 144;
    pub const MAIL: u16 = 155;
    pub const BOOKMARKS: u16 = 156;
    pub const BACK: u16 = 158;
    pub const FORWARD: u16 = 159;
    pub const NEXTSONG: u16 = 163;
    pub const PLAYPAUSE: u16 = 164;
    pub const PREVIOUSSONG: u16 = 165;
    pub const STOPCD: u16 = 166;
    pub const CONFIG: u16 = 171;
    pub const HOMEPAGE: u16 = 172;
    pub const REFRESH: u16 = 173;
    pub const F13: u16 = 183; // KEY_F13..KEY_F24 are 183..=194
    pub const PRINT: u16 = 210;
    pub const SEARCH: u16 = 217;
    pub const SELECT: u16 = 0x161;
    pub const CLEAR: u16 = 0x163;
}

/// Translates a Windows virtual-key code to an evdev key code (US layout for OEM keys).
///
/// Generic modifier VKs (`VK_SHIFT`/`VK_CONTROL`/`VK_MENU`) map to the left-hand key, as
/// `SendInput` does on Windows.
pub(crate) fn vk_to_evdev(vk: u16) -> Option<u16> {
    use key::*;
    let code = match vk {
        0x08 => BACKSPACE,
        0x09 => TAB,
        0x0C => CLEAR,
        0x0D => ENTER,
        0x10 | 0xA0 => LEFTSHIFT,
        0x11 | 0xA2 => LEFTCTRL,
        0x12 | 0xA4 => LEFTALT,
        0x13 => PAUSE,
        0x14 => CAPSLOCK,
        0x15 => HANGEUL, // VK_KANA / VK_HANGUL
        0x19 => HANJA,   // VK_HANJA / VK_KANJI
        0x1B => ESC,
        0x1C => HENKAN,   // VK_CONVERT
        0x1D => MUHENKAN, // VK_NONCONVERT
        0x20 => SPACE,
        0x21 => PAGEUP,
        0x22 => PAGEDOWN,
        0x23 => END,
        0x24 => HOME,
        0x25 => LEFT,
        0x26 => UP,
        0x27 => RIGHT,
        0x28 => DOWN,
        0x29 => SELECT,
        0x2A => PRINT,
        0x2C => SYSRQ, // VK_SNAPSHOT (Print Screen)
        0x2D => INSERT,
        0x2E => DELETE,
        0x2F => HELP,
        0x30 => N0,
        0x31..=0x39 => N1 + (vk - 0x31),
        0x41..=0x5A => {
            const LETTERS: [u16; 26] = [
                A, B, C, D, E, F, G, H, I, J, K, L, M, N, O, P, Q, R, S, T, U, V, W, X, Y, Z,
            ];
            LETTERS[usize::from(vk - 0x41)]
        }
        0x5B => LEFTMETA,
        0x5C => RIGHTMETA,
        0x5D => COMPOSE, // VK_APPS (context menu key)
        0x5F => SLEEP,
        0x60 => KP0,
        0x61 => KP1,
        0x62 => KP2,
        0x63 => KP3,
        0x64 => KP4,
        0x65 => KP5,
        0x66 => KP6,
        0x67 => KP7,
        0x68 => KP8,
        0x69 => KP9,
        0x6A => KPASTERISK,
        0x6B => KPPLUS,
        0x6C => KPCOMMA, // VK_SEPARATOR
        0x6D => KPMINUS,
        0x6E => KPDOT,
        0x6F => KPSLASH,
        0x70..=0x79 => F1 + (vk - 0x70),
        0x7A => F11,
        0x7B => F12,
        0x7C..=0x87 => F13 + (vk - 0x7C),
        0x90 => NUMLOCK,
        0x91 => SCROLLLOCK,
        0xA1 => RIGHTSHIFT,
        0xA3 => RIGHTCTRL,
        0xA5 => RIGHTALT,
        0xA6 => BACK,
        0xA7 => FORWARD,
        0xA8 => REFRESH,
        0xA9 => STOP,
        0xAA => SEARCH,
        0xAB => BOOKMARKS,
        0xAC => HOMEPAGE,
        0xAD => MUTE,
        0xAE => VOLUMEDOWN,
        0xAF => VOLUMEUP,
        0xB0 => NEXTSONG,
        0xB1 => PREVIOUSSONG,
        0xB2 => STOPCD,
        0xB3 => PLAYPAUSE,
        0xB4 => MAIL,
        0xB5 => CONFIG, // VK_LAUNCH_MEDIA_SELECT (HID AL Consumer Control Configuration)
        0xB6 => FILE,   // VK_LAUNCH_APP1 (HID AL Local Machine Browser)
        0xB7 => CALC,   // VK_LAUNCH_APP2 (HID AL Calculator)
        0xBA => SEMICOLON,
        0xBB => EQUAL,
        0xBC => COMMA,
        0xBD => MINUS,
        0xBE => DOT,
        0xBF => SLASH,
        0xC0 => GRAVE,
        0xDB => LEFTBRACE,
        0xDC => BACKSLASH,
        0xDD => RIGHTBRACE,
        0xDE => APOSTROPHE,
        0xE2 => KEY_102ND, // VK_OEM_102 (ISO `<>` key)
        _ => return None,
    };
    Some(code)
}

/// Modifier flags in press order (Ctrl, Shift, Alt, Win), matching the Windows backend.
const MODIFIER_KEYS: [(u8, u16); 4] = [
    (MOD_CTRL, key::LEFTCTRL),
    (MOD_SHIFT, key::LEFTSHIFT),
    (MOD_ALT, key::LEFTALT),
    (MOD_WIN, key::LEFTMETA),
];

/// Every evdev key the virtual keyboard may emit (registered at device creation).
fn all_keys() -> Vec<u16> {
    let mut keys: Vec<u16> = (0u16..=0xFF).filter_map(vk_to_evdev).collect();
    keys.extend(MODIFIER_KEYS.iter().map(|&(_, k)| k));
    keys.sort_unstable();
    keys.dedup();
    keys
}

static KEYBOARD: LazyDevice = LazyDevice::new(DeviceSpec {
    name: "DSMaster Virtual Keyboard",
    product: 0x0001,
    keys: all_keys,
    rels: &[],
});

/// Appends one key transition followed by a `SYN_REPORT`.
#[inline]
fn push_key(out: &mut Vec<RawEvent>, code: u16, down: bool) {
    out.push(RawEvent::key(code, down));
    out.push(RawEvent::syn());
}

fn push_modifiers(out: &mut Vec<RawEvent>, modifiers: u8, down: bool) {
    let mut push = |&(bit, code): &(u8, u16)| {
        if (modifiers & bit) != 0 {
            push_key(out, code, down);
        }
    };
    if down {
        MODIFIER_KEYS.iter().for_each(&mut push);
    } else {
        MODIFIER_KEYS.iter().rev().for_each(&mut push);
    }
}

#[derive(Clone, Copy)]
enum Phase {
    Down,
    Up,
    Tap,
}

fn combo_events(code: u16, modifiers: u8, phase: Phase) -> Vec<RawEvent> {
    let mut out = Vec::with_capacity(20);
    match phase {
        Phase::Down => {
            push_modifiers(&mut out, modifiers, true);
            push_key(&mut out, code, true);
        }
        Phase::Up => {
            push_key(&mut out, code, false);
            push_modifiers(&mut out, modifiers, false);
        }
        Phase::Tap => {
            push_modifiers(&mut out, modifiers, true);
            push_key(&mut out, code, true);
            push_key(&mut out, code, false);
            push_modifiers(&mut out, modifiers, false);
        }
    }
    out
}

fn send(vk: u16, modifiers: u8, phase: Phase) {
    let Some(code) = vk_to_evdev(vk) else {
        static LOGGED: AtomicBool = AtomicBool::new(false);
        if !LOGGED.swap(true, Ordering::Relaxed) {
            debug!(
                vk = format_args!("0x{vk:02X}"),
                "No evdev mapping for virtual key; ignored"
            );
        }
        return;
    };
    KEYBOARD.emit(&combo_events(code, modifiers, phase));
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

/// Hotkey recording on Linux is driven by GPUI key events in the UI; there is no global
/// key-state polling, so this always reports "nothing pressed".
pub fn poll_recorded_hotkey() -> Option<Result<(u16, u8), ()>> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::profile::{MediaKey, vk_label};
    use crate::engine::uinput::{EV_KEY, EV_SYN};

    /// VKs the Windows hotkey recorder can produce (0x08..=0xDF minus modifiers/Esc/Win/Apps)
    /// that have no physical key on a standard PC keyboard, and therefore no evdev mapping.
    const UNMAPPABLE: &[u16] = &[
        0x0A, 0x0B, 0x0E, 0x0F, // reserved / undefined
        0x16, 0x17, 0x18, 0x1A, // IME on/junja/final/off
        0x1E, 0x1F, // VK_ACCEPT, VK_MODECHANGE
        0x2B, // VK_EXECUTE
        0x3A, 0x3B, 0x3C, 0x3D, 0x3E, 0x3F, 0x40, // undefined
        0x5E, // reserved
        0x88, 0x89, 0x8A, 0x8B, 0x8C, 0x8D, 0x8E, 0x8F, // navigation view/menu/up/down…
        0x92, 0x93, 0x94, 0x95, 0x96, // OEM-specific (Fujitsu/NEC)
        0x97, 0x98, 0x99, 0x9A, 0x9B, 0x9C, 0x9D, 0x9E, 0x9F, // unassigned
        0xB8, 0xB9, // reserved
        0xC1, 0xC2, // reserved
        0xC3, 0xC4, 0xC5, 0xC6, 0xC7, 0xC8, 0xC9, 0xCA, 0xCB, 0xCC, 0xCD, 0xCE, 0xCF, 0xD0, 0xD1,
        0xD2, 0xD3, 0xD4, 0xD5, 0xD6, 0xD7, 0xD8, 0xD9, 0xDA, // gamepad VKs
        0xDF, // VK_OEM_8 (no key on the US layout)
    ];

    #[test]
    fn spot_check_vk_table() {
        assert_eq!(vk_to_evdev(0x41), Some(key::A));
        assert_eq!(vk_to_evdev(0x4D), Some(key::M));
        assert_eq!(vk_to_evdev(0x5A), Some(key::Z));
        assert_eq!(vk_to_evdev(0x30), Some(key::N0));
        assert_eq!(vk_to_evdev(0x31), Some(key::N1));
        assert_eq!(vk_to_evdev(0x39), Some(10)); // KEY_9
        assert_eq!(vk_to_evdev(0x70), Some(key::F1));
        assert_eq!(vk_to_evdev(0x79), Some(68)); // KEY_F10
        assert_eq!(vk_to_evdev(0x7A), Some(key::F11));
        assert_eq!(vk_to_evdev(0x7B), Some(key::F12));
        assert_eq!(vk_to_evdev(0x7C), Some(key::F13));
        assert_eq!(vk_to_evdev(0x87), Some(194)); // KEY_F24
        assert_eq!(vk_to_evdev(0x5B), Some(key::LEFTMETA));
        assert_eq!(vk_to_evdev(0x5C), Some(key::RIGHTMETA));
        assert_eq!(vk_to_evdev(0x6E), Some(key::KPDOT));
        assert_eq!(vk_to_evdev(0x6F), Some(key::KPSLASH));
        assert_eq!(vk_to_evdev(0x2C), Some(key::SYSRQ));
        assert_eq!(vk_to_evdev(0x13), Some(key::PAUSE));
        assert_eq!(vk_to_evdev(0xC0), Some(key::GRAVE));
        assert_eq!(vk_to_evdev(0xDE), Some(key::APOSTROPHE));
        assert_eq!(vk_to_evdev(0x00), None);
        assert_eq!(vk_to_evdev(0xFF), None);
    }

    #[test]
    fn media_keys_map_to_evdev_media_codes() {
        let expect = |m: MediaKey| match m {
            MediaKey::VolumeMute => key::MUTE,
            MediaKey::VolumeDown => key::VOLUMEDOWN,
            MediaKey::VolumeUp => key::VOLUMEUP,
            MediaKey::NextTrack => key::NEXTSONG,
            MediaKey::PrevTrack => key::PREVIOUSSONG,
            MediaKey::PlayPause => key::PLAYPAUSE,
        };
        for m in MediaKey::ALL {
            assert_eq!(vk_to_evdev(m.vk()), Some(expect(m)), "{m:?}");
        }
        assert_eq!(vk_to_evdev(0xB2), Some(key::STOPCD));
    }

    #[test]
    fn every_labelled_vk_is_mapped() {
        // Every VK with a dedicated label in the UI (`vk_label`) must be injectable.
        for vk in 0u16..=0xFF {
            if !vk_label(vk).starts_with("VK 0x") {
                assert!(
                    vk_to_evdev(vk).is_some(),
                    "VK 0x{vk:02X} ({}) unmapped",
                    vk_label(vk)
                );
            }
        }
    }

    #[test]
    fn every_recordable_vk_is_mapped_unless_keyless() {
        // Mirrors the Windows hotkey recorder scan range and exclusions.
        for vk in 0x08u16..=0xDF {
            let excluded = matches!(vk, 0x10..=0x12 | 0x1B | 0x5B..=0x5D | 0xA0..=0xA5);
            if excluded || UNMAPPABLE.contains(&vk) {
                continue;
            }
            assert!(vk_to_evdev(vk).is_some(), "VK 0x{vk:02X} unmapped");
        }
    }

    #[test]
    fn table_is_injective_except_generic_modifiers() {
        let mut seen = std::collections::HashMap::new();
        for vk in 0u16..=0xFF {
            let Some(code) = vk_to_evdev(vk) else {
                continue;
            };
            assert!(
                code > 0 && code <= 0x2FF,
                "VK 0x{vk:02X} -> {code} out of range"
            );
            if let Some(prev) = seen.insert(code, vk) {
                let generic_pair = matches!((prev, vk), (0x10, 0xA0) | (0x11, 0xA2) | (0x12, 0xA4));
                assert!(
                    generic_pair,
                    "VK 0x{prev:02X} and 0x{vk:02X} both map to {code}"
                );
            }
        }
    }

    #[test]
    fn registered_keys_cover_table_and_modifiers() {
        let keys = all_keys();
        for vk in 0u16..=0xFF {
            if let Some(code) = vk_to_evdev(vk) {
                assert!(keys.contains(&code));
            }
        }
        for (_, code) in MODIFIER_KEYS {
            assert!(keys.contains(&code));
        }
    }

    fn keys_only(events: &[RawEvent]) -> Vec<(u16, i32)> {
        events
            .iter()
            .filter(|e| e.kind == EV_KEY)
            .map(|e| (e.code, e.value))
            .collect()
    }

    fn assert_syn_after_every_key(events: &[RawEvent]) {
        assert_eq!(events.len() % 2, 0);
        for pair in events.chunks_exact(2) {
            assert_eq!(pair[0].kind, EV_KEY);
            assert_eq!(pair[1], RawEvent::syn());
            assert_eq!(pair[1].kind, EV_SYN);
        }
    }

    #[test]
    fn tap_orders_modifiers_like_windows() {
        let ev = combo_events(key::M, MOD_CTRL | MOD_SHIFT | MOD_ALT | MOD_WIN, Phase::Tap);
        assert_syn_after_every_key(&ev);
        assert_eq!(
            keys_only(&ev),
            vec![
                (key::LEFTCTRL, 1),
                (key::LEFTSHIFT, 1),
                (key::LEFTALT, 1),
                (key::LEFTMETA, 1),
                (key::M, 1),
                (key::M, 0),
                (key::LEFTMETA, 0),
                (key::LEFTALT, 0),
                (key::LEFTSHIFT, 0),
                (key::LEFTCTRL, 0),
            ]
        );
    }

    #[test]
    fn down_and_up_split_the_combo() {
        let down = combo_events(key::A, MOD_SHIFT, Phase::Down);
        assert_syn_after_every_key(&down);
        assert_eq!(keys_only(&down), vec![(key::LEFTSHIFT, 1), (key::A, 1)]);
        let up = combo_events(key::A, MOD_SHIFT, Phase::Up);
        assert_syn_after_every_key(&up);
        assert_eq!(keys_only(&up), vec![(key::A, 0), (key::LEFTSHIFT, 0)]);
        let plain = combo_events(key::SPACE, 0, Phase::Tap);
        assert_eq!(keys_only(&plain), vec![(key::SPACE, 1), (key::SPACE, 0)]);
    }

    /// Creates (without injecting any key) the virtual keyboard and checks the kernel lists it.
    /// Run with `cargo test -- --ignored uinput` on a machine with `/dev/uinput` access.
    #[test]
    #[ignore = "creates a real uinput device"]
    fn uinput_keyboard_device_is_created() {
        assert!(KEYBOARD.ensure_created(), "/dev/uinput not accessible");
        let block = crate::engine::uinput::proc_input_device("DSMaster Virtual Keyboard")
            .expect("device listed in /proc/bus/input/devices");
        assert!(block.contains("Bus=0006"), "{block}");
        assert!(block.contains("EV=3"), "{block}");
    }
}
