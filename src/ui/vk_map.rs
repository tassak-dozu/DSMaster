//! GPUI keystroke → Windows virtual-key mapping for in-window hotkey recording.
//!
//! Profiles store key bindings as Windows virtual-key codes plus `MOD_*` flags on every
//! platform so they stay portable. Windows records hotkeys by polling the global key state
//! (`GetAsyncKeyState`); on Linux there is no portable global key-state query, so recording
//! is driven by GPUI key-down events while the DSMaster window is focused, and this module
//! translates GPUI's key names into the same VK codes the Windows recorder produces.
//!
//! Key names follow GPUI's Linux (xkb) conventions: lowercase letters and digits, symbolic
//! punctuation (`";"`, `"["`, …), named keys (`"enter"`, `"pageup"`, `"f5"`, …), keypad
//! operators (`"add"`, `"subtract"`, …), and lowercase keysym names for everything else
//! (`"print"`, `"scroll_lock"`, `"xf86audioraisevolume"`, …).
//!
//! Known limitations (inherent to GPUI's key-name model, not to DSMaster):
//! * Keypad digits arrive with the same names as the top-row digits, so `Num1` records as `1`.
//!   The keypad operators (`Num+`, `Num-`, `Num*`, `Num/`, `Num.`) are distinguishable.
//! * Shifted punctuation is reported as the shifted symbol (`!`, `?`, …) with Shift stripped;
//!   it is mapped back to the base key + Shift assuming a US layout, which matches the
//!   positional VK codes the engine injects.

use gpui::{Keystroke, Modifiers};

use crate::engine::profile::{MOD_ALT, MOD_CTRL, MOD_SHIFT, MOD_WIN};

const VK_BACK: u16 = 0x08;
const VK_TAB: u16 = 0x09;
const VK_CLEAR: u16 = 0x0C;
const VK_RETURN: u16 = 0x0D;
const VK_PAUSE: u16 = 0x13;
const VK_CAPITAL: u16 = 0x14;
const VK_SPACE: u16 = 0x20;
const VK_PRIOR: u16 = 0x21;
const VK_NEXT: u16 = 0x22;
const VK_END: u16 = 0x23;
const VK_HOME: u16 = 0x24;
const VK_LEFT: u16 = 0x25;
const VK_UP: u16 = 0x26;
const VK_RIGHT: u16 = 0x27;
const VK_DOWN: u16 = 0x28;
const VK_SELECT: u16 = 0x29;
const VK_EXECUTE: u16 = 0x2B;
const VK_SNAPSHOT: u16 = 0x2C;
const VK_INSERT: u16 = 0x2D;
const VK_DELETE: u16 = 0x2E;
const VK_HELP: u16 = 0x2F;
const VK_MULTIPLY: u16 = 0x6A;
const VK_ADD: u16 = 0x6B;
const VK_SEPARATOR: u16 = 0x6C;
const VK_SUBTRACT: u16 = 0x6D;
const VK_DECIMAL: u16 = 0x6E;
const VK_DIVIDE: u16 = 0x6F;
const VK_F1: u16 = 0x70;
const VK_NUMLOCK: u16 = 0x90;
const VK_SCROLL: u16 = 0x91;
const VK_BROWSER_BACK: u16 = 0xA6;
const VK_BROWSER_FORWARD: u16 = 0xA7;
const VK_BROWSER_REFRESH: u16 = 0xA8;
const VK_BROWSER_STOP: u16 = 0xA9;
const VK_BROWSER_SEARCH: u16 = 0xAA;
const VK_BROWSER_FAVORITES: u16 = 0xAB;
const VK_BROWSER_HOME: u16 = 0xAC;
const VK_VOLUME_MUTE: u16 = 0xAD;
const VK_VOLUME_DOWN: u16 = 0xAE;
const VK_VOLUME_UP: u16 = 0xAF;
const VK_MEDIA_NEXT_TRACK: u16 = 0xB0;
const VK_MEDIA_PREV_TRACK: u16 = 0xB1;
const VK_MEDIA_STOP: u16 = 0xB2;
const VK_MEDIA_PLAY_PAUSE: u16 = 0xB3;
const VK_LAUNCH_MAIL: u16 = 0xB4;
const VK_LAUNCH_MEDIA_SELECT: u16 = 0xB5;
const VK_LAUNCH_APP1: u16 = 0xB6;
const VK_LAUNCH_APP2: u16 = 0xB7;
const VK_OEM_1: u16 = 0xBA; // ;:
const VK_OEM_PLUS: u16 = 0xBB; // =+
const VK_OEM_COMMA: u16 = 0xBC; // ,<
const VK_OEM_MINUS: u16 = 0xBD; // -_
const VK_OEM_PERIOD: u16 = 0xBE; // .>
const VK_OEM_2: u16 = 0xBF; // /?
const VK_OEM_3: u16 = 0xC0; // `~
const VK_OEM_4: u16 = 0xDB; // [{
const VK_OEM_5: u16 = 0xDC; // \|
const VK_OEM_6: u16 = 0xDD; // ]}
const VK_OEM_7: u16 = 0xDE; // '"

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
        return (1..=24).contains(&n).then_some((VK_F1 + n - 1, 0));
    }

    let vk = match key {
        "enter" | "return" => VK_RETURN,
        "tab" => VK_TAB,
        "space" => VK_SPACE,
        "backspace" => VK_BACK,
        "delete" => VK_DELETE,
        "insert" => VK_INSERT,
        "home" => VK_HOME,
        "end" => VK_END,
        "pageup" => VK_PRIOR,
        "pagedown" => VK_NEXT,
        "left" => VK_LEFT,
        "up" => VK_UP,
        "right" => VK_RIGHT,
        "down" => VK_DOWN,
        "print" | "sys_req" | "printscreen" => VK_SNAPSHOT,
        "pause" | "break" => VK_PAUSE,
        "scroll_lock" => VK_SCROLL,
        "num_lock" => VK_NUMLOCK,
        "caps_lock" | "capslock" => VK_CAPITAL,
        "help" => VK_HELP,
        "select" => VK_SELECT,
        "execute" => VK_EXECUTE,
        // Keypad: operators keep their own VK codes; KP_Begin (keypad 5 without NumLock) is
        // VK_CLEAR on Windows.
        "add" => VK_ADD,
        "subtract" => VK_SUBTRACT,
        "multiply" => VK_MULTIPLY,
        "divide" => VK_DIVIDE,
        "decimal" => VK_DECIMAL,
        "separator" => VK_SEPARATOR,
        "equal" => VK_OEM_PLUS,
        "begin" | "clear" => VK_CLEAR,
        // Media / browser / launcher keys (XF86 keysyms, lowercased).
        "xf86audioraisevolume" => VK_VOLUME_UP,
        "xf86audiolowervolume" => VK_VOLUME_DOWN,
        "xf86audiomute" => VK_VOLUME_MUTE,
        "xf86audionext" => VK_MEDIA_NEXT_TRACK,
        "xf86audioprev" => VK_MEDIA_PREV_TRACK,
        "xf86audiostop" => VK_MEDIA_STOP,
        "xf86audioplay" | "xf86audiopause" => VK_MEDIA_PLAY_PAUSE,
        "back" | "xf86back" => VK_BROWSER_BACK,
        "forward" | "xf86forward" => VK_BROWSER_FORWARD,
        "xf86reload" | "xf86refresh" => VK_BROWSER_REFRESH,
        "xf86stop" => VK_BROWSER_STOP,
        "xf86search" => VK_BROWSER_SEARCH,
        "xf86favorites" => VK_BROWSER_FAVORITES,
        "xf86homepage" => VK_BROWSER_HOME,
        "xf86mail" => VK_LAUNCH_MAIL,
        "xf86audiomedia" | "xf86tools" => VK_LAUNCH_MEDIA_SELECT,
        "xf86mycomputer" | "xf86explorer" | "xf86launch0" => VK_LAUNCH_APP1,
        "xf86calculator" | "xf86launch1" => VK_LAUNCH_APP2,
        // Modifiers, Escape (cancel), Menu/Apps (skipped by the Windows recorder too) and
        // anything else (dead keys, IME keys, ...) are not recordable.
        _ => return None,
    };
    Some((vk, 0))
}

fn char_to_vk(c: char) -> Option<(u16, u8)> {
    let unshifted = |vk: u16| Some((vk, 0));
    let shifted = |vk: u16| Some((vk, MOD_SHIFT));
    match c {
        'a'..='z' => unshifted(c.to_ascii_uppercase() as u16),
        'A'..='Z' => unshifted(c as u16),
        '0'..='9' => unshifted(c as u16),
        ';' => unshifted(VK_OEM_1),
        '=' => unshifted(VK_OEM_PLUS),
        ',' => unshifted(VK_OEM_COMMA),
        '-' => unshifted(VK_OEM_MINUS),
        '.' => unshifted(VK_OEM_PERIOD),
        '/' => unshifted(VK_OEM_2),
        '`' => unshifted(VK_OEM_3),
        '[' => unshifted(VK_OEM_4),
        '\\' => unshifted(VK_OEM_5),
        ']' => unshifted(VK_OEM_6),
        '\'' => unshifted(VK_OEM_7),
        ' ' => unshifted(VK_SPACE),
        // US-layout shifted symbols: GPUI strips Shift for these, so add it back.
        '!' => shifted(b'1' as u16),
        '@' => shifted(b'2' as u16),
        '#' => shifted(b'3' as u16),
        '$' => shifted(b'4' as u16),
        '%' => shifted(b'5' as u16),
        '^' => shifted(b'6' as u16),
        '&' => shifted(b'7' as u16),
        '*' => shifted(b'8' as u16),
        '(' => shifted(b'9' as u16),
        ')' => shifted(b'0' as u16),
        ':' => shifted(VK_OEM_1),
        '+' => shifted(VK_OEM_PLUS),
        '<' => shifted(VK_OEM_COMMA),
        '_' => shifted(VK_OEM_MINUS),
        '>' => shifted(VK_OEM_PERIOD),
        '?' => shifted(VK_OEM_2),
        '~' => shifted(VK_OEM_3),
        '{' => shifted(VK_OEM_4),
        '|' => shifted(VK_OEM_5),
        '}' => shifted(VK_OEM_6),
        '"' => shifted(VK_OEM_7),
        _ => None,
    }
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

    fn plain(key: &str) -> Keystroke {
        ks(key, false, false, false, false)
    }

    #[test]
    fn letters_and_digits_map_to_ascii_vks() {
        for (i, c) in ('a'..='z').enumerate() {
            assert_eq!(key_name_to_vk(&c.to_string()), Some((0x41 + i as u16, 0)));
        }
        for (i, c) in ('0'..='9').enumerate() {
            assert_eq!(key_name_to_vk(&c.to_string()), Some((0x30 + i as u16, 0)));
        }
        // Uppercase input (defensive) maps to the same VK.
        assert_eq!(key_name_to_vk("Q"), Some((0x51, 0)));
    }

    #[test]
    fn function_keys_cover_f1_to_f24_only() {
        assert_eq!(key_name_to_vk("f1"), Some((0x70, 0)));
        assert_eq!(key_name_to_vk("f5"), Some((0x74, 0)));
        assert_eq!(key_name_to_vk("f12"), Some((0x7B, 0)));
        assert_eq!(key_name_to_vk("f13"), Some((0x7C, 0)));
        assert_eq!(key_name_to_vk("f24"), Some((0x87, 0)));
        assert_eq!(key_name_to_vk("F7"), Some((0x76, 0)));
        assert_eq!(key_name_to_vk("f0"), None);
        assert_eq!(key_name_to_vk("f25"), None);
        assert_eq!(key_name_to_vk("forward"), Some((VK_BROWSER_FORWARD, 0)));
    }

    #[test]
    fn named_navigation_and_editing_keys() {
        let cases = [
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
        ];
        for (name, vk) in cases {
            assert_eq!(key_name_to_vk(name), Some((vk, 0)), "{name}");
        }
    }

    #[test]
    fn unshifted_punctuation_maps_to_oem_keys() {
        let cases = [
            (";", 0xBA),
            ("=", 0xBB),
            (",", 0xBC),
            ("-", 0xBD),
            (".", 0xBE),
            ("/", 0xBF),
            ("`", 0xC0),
            ("[", 0xDB),
            ("\\", 0xDC),
            ("]", 0xDD),
            ("'", 0xDE),
        ];
        for (name, vk) in cases {
            assert_eq!(key_name_to_vk(name), Some((vk, 0)), "{name}");
            // Labels round-trip through the profile formatter.
            assert_eq!(vk_label(vk), name);
        }
    }

    #[test]
    fn shifted_symbols_add_shift_to_base_key() {
        let cases = [
            ("!", b'1' as u16),
            ("@", b'2' as u16),
            ("#", b'3' as u16),
            ("$", b'4' as u16),
            ("%", b'5' as u16),
            ("^", b'6' as u16),
            ("&", b'7' as u16),
            ("*", b'8' as u16),
            ("(", b'9' as u16),
            (")", b'0' as u16),
            (":", 0xBA),
            ("+", 0xBB),
            ("<", 0xBC),
            ("_", 0xBD),
            (">", 0xBE),
            ("?", 0xBF),
            ("~", 0xC0),
            ("{", 0xDB),
            ("|", 0xDC),
            ("}", 0xDD),
            ("\"", 0xDE),
        ];
        for (name, vk) in cases {
            assert_eq!(key_name_to_vk(name), Some((vk, MOD_SHIFT)), "{name}");
        }
    }

    #[test]
    fn keypad_operators_and_media_keys() {
        assert_eq!(key_name_to_vk("add"), Some((0x6B, 0)));
        assert_eq!(key_name_to_vk("subtract"), Some((0x6D, 0)));
        assert_eq!(key_name_to_vk("multiply"), Some((0x6A, 0)));
        assert_eq!(key_name_to_vk("divide"), Some((0x6F, 0)));
        assert_eq!(key_name_to_vk("decimal"), Some((0x6E, 0)));
        assert_eq!(key_name_to_vk("begin"), Some((0x0C, 0)));
        assert_eq!(key_name_to_vk("xf86audioraisevolume"), Some((0xAF, 0)));
        assert_eq!(key_name_to_vk("xf86audiolowervolume"), Some((0xAE, 0)));
        assert_eq!(key_name_to_vk("xf86audiomute"), Some((0xAD, 0)));
        assert_eq!(key_name_to_vk("xf86audioplay"), Some((0xB3, 0)));
        assert_eq!(key_name_to_vk("xf86audionext"), Some((0xB0, 0)));
        assert_eq!(key_name_to_vk("xf86audioprev"), Some((0xB1, 0)));
        assert_eq!(key_name_to_vk("XF86AudioStop"), Some((0xB2, 0)));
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
            "platform",
            "super",
            "shift_l",
            "control_r",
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
    fn modifier_flags_match_profile_bits() {
        let m = |control, alt, shift, platform| Modifiers {
            control,
            alt,
            shift,
            platform,
            function: true,
        };
        assert_eq!(modifier_flags(&m(false, false, false, false)), 0);
        assert_eq!(modifier_flags(&m(true, false, false, false)), MOD_CTRL);
        assert_eq!(modifier_flags(&m(false, true, false, false)), MOD_ALT);
        assert_eq!(modifier_flags(&m(false, false, true, false)), MOD_SHIFT);
        assert_eq!(modifier_flags(&m(false, false, false, true)), MOD_WIN);
        assert_eq!(
            modifier_flags(&m(true, true, true, true)),
            MOD_CTRL | MOD_ALT | MOD_SHIFT | MOD_WIN
        );
    }

    #[test]
    fn keystrokes_produce_recorder_results() {
        assert_eq!(
            recorded_hotkey_from_keystroke(&plain("escape")),
            Some(Err(()))
        );
        assert_eq!(
            recorded_hotkey_from_keystroke(&ks("escape", true, false, true, false)),
            Some(Err(()))
        );
        assert_eq!(
            recorded_hotkey_from_keystroke(&plain("f5")),
            Some(Ok((0x74, 0)))
        );
        assert_eq!(
            recorded_hotkey_from_keystroke(&ks("m", true, false, true, false)),
            Some(Ok((0x4D, MOD_CTRL | MOD_SHIFT)))
        );
        assert_eq!(
            recorded_hotkey_from_keystroke(&ks("f10", false, true, false, false)),
            Some(Ok((0x79, MOD_ALT)))
        );
        assert_eq!(
            recorded_hotkey_from_keystroke(&ks("d", false, false, false, true)),
            Some(Ok((0x44, MOD_WIN)))
        );
        // Ctrl+Shift+1 arrives from GPUI as "!" with Shift stripped.
        assert_eq!(
            recorded_hotkey_from_keystroke(&ks("!", true, false, false, false)),
            Some(Ok((0x31, MOD_CTRL | MOD_SHIFT)))
        );
        assert_eq!(recorded_hotkey_from_keystroke(&plain("menu")), None);
    }

    #[test]
    fn recorded_combos_format_like_windows_recordings() {
        let label = |k: &Keystroke| {
            let Some(Ok((vk, mods))) = recorded_hotkey_from_keystroke(k) else {
                panic!("not recordable: {k:?}");
            };
            format_key_combo(vk, mods)
        };
        assert_eq!(label(&ks("m", true, false, true, false)), "Ctrl+Shift+M");
        assert_eq!(label(&ks("pageup", false, false, false, false)), "PgUp");
        assert_eq!(label(&ks("space", false, true, false, false)), "Alt+Space");
        assert_eq!(label(&ks("?", false, false, false, false)), "Shift+/");
        assert_eq!(label(&ks("f13", false, false, false, false)), "F13");
    }
}
