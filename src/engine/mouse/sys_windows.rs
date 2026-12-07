//! Windows mouse injection via `SendInput`.

use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_MOUSE, MOUSE_EVENT_FLAGS, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
    MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_WHEEL, MOUSEINPUT,
    SendInput,
};

use super::MouseEvent;

pub(super) fn send_mouse(ev: &MouseEvent) {
    send_mouse_batch(std::slice::from_ref(ev));
}

/// Sends several reports in a single `SendInput` call (atomic with respect to other input).
pub(super) fn send_mouse_batch(events: &[MouseEvent]) {
    let inputs: Vec<INPUT> = events.iter().filter_map(to_input).collect();
    if inputs.is_empty() {
        return;
    }
    unsafe {
        let _ = SendInput(&inputs, size_of::<INPUT>() as i32);
    }
}

fn to_input(ev: &MouseEvent) -> Option<INPUT> {
    let mut flags = MOUSE_EVENT_FLAGS(0);
    if ev.dx != 0 || ev.dy != 0 {
        flags |= MOUSEEVENTF_MOVE;
    }
    if ev.wheel != 0 {
        flags |= MOUSEEVENTF_WHEEL;
    }
    if ev.left_down {
        flags |= MOUSEEVENTF_LEFTDOWN;
    }
    if ev.left_up {
        flags |= MOUSEEVENTF_LEFTUP;
    }
    if ev.right_down {
        flags |= MOUSEEVENTF_RIGHTDOWN;
    }
    if ev.right_up {
        flags |= MOUSEEVENTF_RIGHTUP;
    }
    if flags.0 == 0 {
        return None;
    }
    Some(INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: ev.dx,
                dy: ev.dy,
                mouseData: ev.wheel as u32,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    })
}
