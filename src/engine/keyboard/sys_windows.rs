//! Windows keyboard injection via `SendInput` and hotkey recording via `GetAsyncKeyState`.

use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, MAPVK_VK_TO_VSC, MapVirtualKeyW, SendInput,
    VIRTUAL_KEY,
};

use crate::engine::profile::{MOD_ALT, MOD_CTRL, MOD_SHIFT, MOD_WIN};

const VK_CONTROL: u16 = 0x11;
const VK_SHIFT: u16 = 0x10;
const VK_MENU: u16 = 0x12; // Alt
const VK_LWIN: u16 = 0x5B;
const VK_ESCAPE: u16 = 0x1B;

fn is_extended_vk(vk: u16) -> bool {
    matches!(
        vk,
        0x21..=0x28 // PgUp..Down
            | 0x2C..=0x2E // PrintScr, Ins, Del
            | 0x5B..=0x5D // LWin, RWin, Apps
            | 0x6F // Numpad /
            | 0x90 // NumLock
            | 0xA3 | 0xA5 // RCtrl, RAlt
            | 0xAD..=0xB3 // Volume & Media keys
    )
}

fn make_key_input(vk: u16, key_up: bool) -> INPUT {
    let scan = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) } as u16;
    let mut flags = KEYBD_EVENT_FLAGS(0);
    if is_extended_vk(vk) {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    if key_up {
        flags |= KEYEVENTF_KEYUP;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(vk),
                wScan: scan,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn push_modifiers(out: &mut Vec<INPUT>, modifiers: u8, key_up: bool) {
    let list = [
        (MOD_CTRL, VK_CONTROL),
        (MOD_SHIFT, VK_SHIFT),
        (MOD_ALT, VK_MENU),
        (MOD_WIN, VK_LWIN),
    ];
    if key_up {
        for &(bit, vk) in list.iter().rev() {
            if (modifiers & bit) != 0 {
                out.push(make_key_input(vk, true));
            }
        }
    } else {
        for &(bit, vk) in &list {
            if (modifiers & bit) != 0 {
                out.push(make_key_input(vk, false));
            }
        }
    }
}

pub(super) fn send_combo_down(vk: u16, modifiers: u8) {
    let mut inputs = Vec::with_capacity(5);
    push_modifiers(&mut inputs, modifiers, false);
    inputs.push(make_key_input(vk, false));
    unsafe {
        let _ = SendInput(&inputs, size_of::<INPUT>() as i32);
    }
}

pub(super) fn send_combo_up(vk: u16, modifiers: u8) {
    let mut inputs = Vec::with_capacity(5);
    inputs.push(make_key_input(vk, true));
    push_modifiers(&mut inputs, modifiers, true);
    unsafe {
        let _ = SendInput(&inputs, size_of::<INPUT>() as i32);
    }
}

pub fn send_combo_tap(vk: u16, modifiers: u8) {
    let mut inputs = Vec::with_capacity(10);
    push_modifiers(&mut inputs, modifiers, false);
    inputs.push(make_key_input(vk, false));
    inputs.push(make_key_input(vk, true));
    push_modifiers(&mut inputs, modifiers, true);
    unsafe {
        let _ = SendInput(&inputs, size_of::<INPUT>() as i32);
    }
}

/// Polls Windows keyboard state for live hotkey recording in the UI.
///
/// Returns:
/// - `Some(Err(()))` if `Escape` was pressed (cancel recording),
/// - `Some(Ok((vk, modifiers)))` when any non-modifier key is currently down,
/// - `None` when no recordable key is pressed.
pub fn poll_recorded_hotkey() -> Option<Result<(u16, u8), ()>> {
    let is_down = |vk: i32| unsafe { (GetAsyncKeyState(vk) as u16 & 0x8000) != 0 };

    if is_down(VK_ESCAPE as i32) {
        return Some(Err(()));
    }

    let mut mods = 0u8;
    if is_down(0x11) || is_down(0xA2) || is_down(0xA3) {
        mods |= MOD_CTRL;
    }
    if is_down(0x10) || is_down(0xA0) || is_down(0xA1) {
        mods |= MOD_SHIFT;
    }
    if is_down(0x12) || is_down(0xA4) || is_down(0xA5) {
        mods |= MOD_ALT;
    }
    if is_down(0x5B) || is_down(0x5C) {
        mods |= MOD_WIN;
    }

    // Scan standard keyboard, function (F1-F24), numpad, media, and OEM virtual keys.
    for vk in 0x08u16..=0xDFu16 {
        let is_modifier_or_mouse = matches!(
            vk,
            0x10..=0x12 // Shift, Ctrl, Alt
                | 0x1B // Esc (handled above)
                | 0x5B..=0x5D // Win, Apps
                | 0xA0..=0xA5 // L/R Shift, Ctrl, Alt
        );
        if is_modifier_or_mouse {
            continue;
        }
        if is_down(vk as i32) {
            return Some(Ok((vk, mods)));
        }
    }

    None
}
