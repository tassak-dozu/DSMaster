//! GPUI keystroke → Windows virtual-key mapping for in-window hotkey recording (Linux).
//!
//! Profiles store bindings as Windows VK codes plus `MOD_*` flags on every platform. Windows
//! records hotkeys by polling the global key state; Linux has no portable equivalent, so
//! recording uses GPUI key-down events in the DSMaster window and this module maps GPUI's
//! (xkb-style, lowercase) key names to the VK codes the Windows recorder would produce.
//!
//! Limitations of GPUI's key names: keypad digits arrive as top-row digits (`Num1` records
//! as `1`; keypad operators are distinct), and shifted punctuation arrives as the shifted
//! symbol with Shift stripped, so it is mapped back to base key + Shift on a US layout.

use gpui::{Keystroke, Modifiers};

use crate::engine::profile::{MOD_ALT, MOD_CTRL, MOD_SHIFT, MOD_WIN};

/// Converts GPUI modifier state into DSMaster `MOD_*` flags.
///
/// `platform` is the Super/Windows key on Linux and Windows; `function` has no VK
/// equivalent and is ignored.
pub fn modifier_flags(m: &Modifiers) -> u8 {
    let mut flags = 0u8;
    if m.control {
        flags |= MOD_CTRL;
    }
    if m.shift {
        flags |= MOD_SHIFT;
    }
    if m.alt {
        flags |= MOD_ALT;
    }
    if m.platform {
        flags |= MOD_WIN;
    }
    flags
}

/// Maps a GPUI key name to a Windows virtual-key code plus any modifier flags implied by the
/// name itself (US-layout shifted punctuation such as `"!"` → `1` + Shift).
///
/// Returns `None` for modifier keys, `escape` (handled as "cancel" by the caller), and keys
/// with no stable VK equivalent; recording simply keeps waiting for another key in that case.
pub fn key_name_to_vk(key: &str) -> Option<(u16, u8)> {
    let lower;
    let key = if key.bytes().any(|b| b.is_ascii_uppercase()) {
        lower = key.to_ascii_lowercase();
        lower.as_str()
    } else {
        key
    };

    // Single printable ASCII characters.
    let mut chars = key.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        return char_to_vk(c);
    }

    // Function keys F1..F24.
    if let Some(n) = key.strip_prefix('f').and_then(|n| n.parse::<u16>().ok()) {
        return (1..=24).contains(&n).then(|| (0x70 + n - 1, 0));
    }

    let vk = match key {
        "enter" | "return" => 0x0D,
        "tab" => 0x09,
        "space" => 0x20,
        "backspace" => 0x08,
        "delete" => 0x2E,
        "insert" => 0x2D,
        "home" => 0x24,
        "end" => 0x23,
        "pageup" => 0x21,
        "pagedown" => 0x22,
        "left" => 0x25,
        "up" => 0x26,
        "right" => 0x27,
        "down" => 0x28,
        "print" | "sys_req" | "printscreen" => 0x2C,
        "pause" | "break" => 0x13,
        "scroll_lock" => 0x91,
        "num_lock" => 0x90,
        "caps_lock" | "capslock" => 0x14,
        "help" => 0x2F,
        "select" => 0x29,
        "execute" => 0x2B,
        // Keypad operators; KP_Begin (keypad 5 without NumLock) is VK_CLEAR.
        "add" => 0x6B,
        "subtract" => 0x6D,
        "multiply" => 0x6A,
        "divide" => 0x6F,
        "decimal" => 0x6E,
        "separator" => 0x6C,
        "equal" => 0xBB,
        "begin" | "clear" => 0x0C,
        // Media / browser / launcher keys (XF86 keysyms, lowercased).
        "xf86audioraisevolume" => 0xAF,
        "xf86audiolowervolume" => 0xAE,
        "xf86audiomute" => 0xAD,
        "xf86audionext" => 0xB0,
        "xf86audioprev" => 0xB1,
        "xf86audiostop" => 0xB2,
        "xf86audioplay" | "xf86audiopause" => 0xB3,
        "back" | "xf86back" => 0xA6,
        "forward" | "xf86forward" => 0xA7,
        "xf86reload" | "xf86refresh" => 0xA8,
        "xf86stop" => 0xA9,
        "xf86search" => 0xAA,
        "xf86favorites" => 0xAB,
        "xf86homepage" => 0xAC,
        "xf86mail" => 0xB4,
        "xf86audiomedia" | "xf86tools" => 0xB5,
        "xf86mycomputer" | "xf86explorer" | "xf86launch0" => 0xB6,
        "xf86calculator" | "xf86launch1" => 0xB7,
        // Modifiers, Escape (cancel), Menu/Apps (skipped by the Windows recorder too) and
        // anything else (dead keys, IME keys, ...) are not recordable.
        _ => return None,
    };
    Some((vk, 0))
}

/// US-layout punctuation keys: `(unshifted, shifted, VK)`.
const OEM_KEYS: [(char, char, u16); 11] = [
    (';', ':', 0xBA),
    ('=', '+', 0xBB),
    (',', '<', 0xBC),
    ('-', '_', 0xBD),
    ('.', '>', 0xBE),
    ('/', '?', 0xBF),
    ('`', '~', 0xC0),
    ('[', '{', 0xDB),
    ('\\', '|', 0xDC),
    (']', '}', 0xDD),
    ('\'', '"', 0xDE),
];
/// Shifted digit row on a US layout, from `0` to `9`.
const SHIFTED_DIGITS: &str = ")!@#$%^&*(";

/// Maps a single (lowercase) character key; GPUI strips Shift from shifted symbols, so it is
/// added back here.
fn char_to_vk(c: char) -> Option<(u16, u8)> {
    match c {
        'a'..='z' | '0'..='9' => return Some((c.to_ascii_uppercase() as u16, 0)),
        ' ' => return Some((0x20, 0)),
        _ => {}
    }
    if let Some(i) = SHIFTED_DIGITS.find(c) {
        return Some((u16::from(b'0') + i as u16, MOD_SHIFT));
    }
    for &(base, shifted, vk) in &OEM_KEYS {
        if c == base {
            return Some((vk, 0));
        }
        if c == shifted {
            return Some((vk, MOD_SHIFT));
        }
    }
    None
}

/// Interprets a key-down keystroke while hotkey recording is active, with the same contract
/// as the Windows `poll_recorded_hotkey`:
///
/// - `Some(Err(()))` for Escape (cancel recording, regardless of modifiers),
/// - `Some(Ok((vk, modifiers)))` for any recordable non-modifier key,
/// - `None` when the key cannot be recorded (keep waiting).
pub fn recorded_hotkey_from_keystroke(keystroke: &Keystroke) -> Option<Result<(u16, u8), ()>> {
    if keystroke.key.eq_ignore_ascii_case("escape") {
        return Some(Err(()));
    }
    let (vk, implied) = key_name_to_vk(&keystroke.key)?;
    Some(Ok((vk, modifier_flags(&keystroke.modifiers) | implied)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::profile::{format_key_combo, vk_label};

    fn ks(key: &str, control: bool, alt: bool, shift: bool, platform: bool) -> Keystroke {
        Keystroke {
            modifiers: Modifiers {
                control,
                alt,
                shift,
                platform,
                function: false,
            },
            key: key.to_owned(),
            key_char: None,
        }
    }

    #[test]
    fn letters_digits_and_function_keys() {
        for (i, c) in ('a'..='z').enumerate() {
            assert_eq!(key_name_to_vk(&c.to_string()), Some((0x41 + i as u16, 0)));
        }
        for (i, c) in ('0'..='9').enumerate() {
            assert_eq!(key_name_to_vk(&c.to_string()), Some((0x30 + i as u16, 0)));
        }
        assert_eq!(key_name_to_vk("Q"), Some((0x51, 0)));
        assert_eq!(key_name_to_vk("f1"), Some((0x70, 0)));
        assert_eq!(key_name_to_vk("F7"), Some((0x76, 0)));
        assert_eq!(key_name_to_vk("f24"), Some((0x87, 0)));
        assert_eq!(key_name_to_vk("f0"), None);
        assert_eq!(key_name_to_vk("f25"), None);
        assert_eq!(key_name_to_vk("f65535"), None);
        assert_eq!(key_name_to_vk("forward"), Some((0xA7, 0)));
    }

    #[test]
    fn punctuation_matches_profile_labels_and_adds_shift() {
        for (base, shifted) in [
            ('1', '!'),
            ('2', '@'),
            ('3', '#'),
            ('4', '$'),
            ('5', '%'),
            ('6', '^'),
            ('7', '&'),
            ('8', '*'),
            ('9', '('),
            ('0', ')'),
            (';', ':'),
            ('=', '+'),
            (',', '<'),
            ('-', '_'),
            ('.', '>'),
            ('/', '?'),
            ('`', '~'),
            ('[', '{'),
            ('\\', '|'),
            (']', '}'),
            ('\'', '"'),
        ] {
            let (vk, flags) = key_name_to_vk(&base.to_string()).unwrap();
            assert_eq!(flags, 0, "{base}");
            assert_eq!(vk_label(vk), base.to_string());
            assert_eq!(
                key_name_to_vk(&shifted.to_string()),
                Some((vk, MOD_SHIFT)),
                "{shifted}"
            );
        }
    }

    #[test]
    fn named_keypad_and_media_keys() {
        for (name, vk) in [
            ("enter", 0x0D),
            ("tab", 0x09),
            ("space", 0x20),
            ("backspace", 0x08),
            ("delete", 0x2E),
            ("insert", 0x2D),
            ("home", 0x24),
            ("end", 0x23),
            ("pageup", 0x21),
            ("pagedown", 0x22),
            ("left", 0x25),
            ("up", 0x26),
            ("right", 0x27),
            ("down", 0x28),
            ("print", 0x2C),
            ("sys_req", 0x2C),
            ("pause", 0x13),
            ("scroll_lock", 0x91),
            ("num_lock", 0x90),
            ("caps_lock", 0x14),
            ("add", 0x6B),
            ("subtract", 0x6D),
            ("multiply", 0x6A),
            ("divide", 0x6F),
            ("decimal", 0x6E),
            ("begin", 0x0C),
            ("xf86audioraisevolume", 0xAF),
            ("xf86audiolowervolume", 0xAE),
            ("xf86audiomute", 0xAD),
            ("xf86audionext", 0xB0),
            ("xf86audioprev", 0xB1),
            ("xf86audioplay", 0xB3),
            ("XF86AudioStop", 0xB2),
        ] {
            assert_eq!(key_name_to_vk(name), Some((vk, 0)), "{name}");
        }
        assert_eq!(vk_label(0x6B), "Num+");
        assert_eq!(vk_label(0xAF), "Vol +");
    }

    #[test]
    fn unrecordable_keys_return_none() {
        for name in [
            "escape",
            "shift",
            "control",
            "alt",
            "super",
            "shift_l",
            "menu",
            "dead_grave",
            "",
            "unknown_key",
            "é",
        ] {
            assert_eq!(key_name_to_vk(name), None, "{name:?}");
        }
    }

    #[test]
    fn keystrokes_record_like_the_windows_recorder() {
        let record = |k: Keystroke| recorded_hotkey_from_keystroke(&k);
        let label = |k: Keystroke| match record(k) {
            Some(Ok((vk, mods))) => format_key_combo(vk, mods),
            other => panic!("not recordable: {other:?}"),
        };
        assert_eq!(
            record(ks("escape", false, false, false, false)),
            Some(Err(()))
        );
        assert_eq!(
            record(ks("escape", true, false, true, false)),
            Some(Err(()))
        );
        assert_eq!(record(ks("menu", false, false, false, false)), None);
        assert_eq!(
            record(ks("d", true, true, true, true)),
            Some(Ok((0x44, MOD_CTRL | MOD_ALT | MOD_SHIFT | MOD_WIN)))
        );
        assert_eq!(label(ks("d", false, false, false, true)), "Win+D");
        assert_eq!(label(ks("m", true, false, true, false)), "Ctrl+Shift+M");
        assert_eq!(label(ks("space", false, true, false, false)), "Alt+Space");
        assert_eq!(label(ks("pageup", false, false, false, false)), "PgUp");
        // Ctrl+Shift+1 arrives from GPUI as "!" with Shift stripped.
        assert_eq!(label(ks("!", true, false, false, false)), "Ctrl+Shift+1");
        assert_eq!(label(ks("?", false, false, false, false)), "Shift+/");
    }
}
