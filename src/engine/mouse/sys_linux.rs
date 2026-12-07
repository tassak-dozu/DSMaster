//! Linux mouse injection through a process-wide uinput relative mouse.
//!
//! The device is created lazily on the first event and shared by every controller session.
//! Note that libinput treats it like any physical mouse, so the desktop's pointer
//! acceleration profile applies to the injected motion.

use parking_lot::Mutex;

use super::MouseEvent;
use crate::engine::uinput::{DeviceSpec, LazyDevice, RawEvent};

const REL_X: u16 = 0x00;
const REL_Y: u16 = 0x01;
const REL_WHEEL: u16 = 0x08;
const REL_WHEEL_HI_RES: u16 = 0x0B;
const BTN_LEFT: u16 = 0x110;
const BTN_RIGHT: u16 = 0x111;
const BTN_MIDDLE: u16 = 0x112;

/// One wheel notch in hi-res units (Windows `WHEEL_DELTA`; evdev hi-res wheel resolution).
const WHEEL_DELTA: i32 = 120;

fn mouse_keys() -> Vec<u16> {
    vec![BTN_LEFT, BTN_RIGHT, BTN_MIDDLE]
}

static MOUSE: LazyDevice = LazyDevice::new(DeviceSpec {
    name: "DSMaster Virtual Mouse",
    product: 0x0002,
    keys: mouse_keys,
    rels: &[REL_X, REL_Y, REL_WHEEL, REL_WHEEL_HI_RES],
});

/// Sub-notch wheel remainder shared by all sessions (they drive the same virtual mouse).
static WHEEL_REMAINDER: Mutex<i32> = Mutex::new(0);

/// Builds the evdev frame for `ev`. Both Windows `mouseData` and evdev wheel axes use
/// positive = scroll up (away from the user), so the wheel value passes through unchanged:
/// `REL_WHEEL_HI_RES` gets the raw 1/120-notch delta and `REL_WHEEL` the whole notches
/// accumulated in `wheel_rem`, mirroring what the kernel's HID driver emits for hi-res wheels.
fn append_mouse_frame(out: &mut Vec<RawEvent>, ev: &MouseEvent, wheel_rem: &mut i32) {
    let start = out.len();
    if ev.dx != 0 {
        out.push(RawEvent::rel(REL_X, ev.dx));
    }
    if ev.dy != 0 {
        out.push(RawEvent::rel(REL_Y, ev.dy));
    }
    if ev.wheel != 0 {
        out.push(RawEvent::rel(REL_WHEEL_HI_RES, ev.wheel));
        *wheel_rem = wheel_rem.saturating_add(ev.wheel);
        let notches = *wheel_rem / WHEEL_DELTA;
        if notches != 0 {
            *wheel_rem -= notches * WHEEL_DELTA;
            out.push(RawEvent::rel(REL_WHEEL, notches));
        }
    }
    // Same order as `SendInput` processes the flags: down before up.
    if ev.left_down {
        out.push(RawEvent::key(BTN_LEFT, true));
    }
    if ev.left_up {
        out.push(RawEvent::key(BTN_LEFT, false));
    }
    if ev.right_down {
        out.push(RawEvent::key(BTN_RIGHT, true));
    }
    if ev.right_up {
        out.push(RawEvent::key(BTN_RIGHT, false));
    }
    if out.len() != start {
        out.push(RawEvent::syn());
    }
}

/// Sends several reports (each closed by its own SYN_REPORT) in one write, so no other input
/// can interleave with them.
pub(super) fn send_mouse_batch(events: &[MouseEvent]) {
    let mut wheel_rem = WHEEL_REMAINDER.lock();
    let mut frames = Vec::with_capacity(events.len() * 8);
    for event in events {
        append_mouse_frame(&mut frames, event, &mut wheel_rem);
    }
    // Keep wheel accounting and submission in the same order across controller sessions.
    MOUSE.emit(&frames);
}

pub(super) fn send_mouse(ev: &MouseEvent) {
    send_mouse_batch(std::slice::from_ref(ev));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::uinput::{EV_KEY, EV_REL, proc_input_device};

    fn mouse_events(event: &MouseEvent, wheel_rem: &mut i32) -> Vec<RawEvent> {
        let mut frame = Vec::new();
        append_mouse_frame(&mut frame, event, wheel_rem);
        frame
    }

    #[test]
    fn motion_and_buttons_form_one_frame() {
        let mut rem = 0;
        let ev = MouseEvent {
            dx: 3,
            dy: -2,
            left_down: true,
            ..Default::default()
        };
        let out = mouse_events(&ev, &mut rem);
        assert_eq!(
            out,
            vec![
                RawEvent::rel(REL_X, 3),
                RawEvent::rel(REL_Y, -2),
                RawEvent::key(BTN_LEFT, true),
                RawEvent::syn(),
            ]
        );
        let mut batch = out.clone();
        append_mouse_frame(&mut batch, &MouseEvent::default(), &mut rem);
        assert_eq!(batch, out);
        append_mouse_frame(&mut batch, &ev, &mut rem);
        assert_eq!(&batch[out.len()..], out.as_slice());
    }

    #[test]
    fn right_click_pair() {
        let mut rem = 0;
        let out = mouse_events(
            &MouseEvent {
                right_down: true,
                right_up: true,
                ..Default::default()
            },
            &mut rem,
        );
        let keys: Vec<_> = out
            .iter()
            .filter(|e| e.kind == EV_KEY)
            .map(|e| (e.code, e.value))
            .collect();
        assert_eq!(keys, vec![(BTN_RIGHT, 1), (BTN_RIGHT, 0)]);
    }

    fn wheel_of(out: &[RawEvent]) -> (i32, i32) {
        let get = |code| {
            out.iter()
                .filter(|e| e.kind == EV_REL && e.code == code)
                .map(|e| e.value)
                .sum()
        };
        (get(REL_WHEEL_HI_RES), get(REL_WHEEL))
    }

    #[test]
    fn hi_res_wheel_accumulates_whole_notches() {
        let mut rem = 0;
        let mut scroll = |wheel: i32| {
            let ev = MouseEvent {
                wheel,
                ..Default::default()
            };
            wheel_of(&mouse_events(&ev, &mut rem))
        };
        // Positive = scroll up on both Windows and evdev.
        assert_eq!(scroll(60), (60, 0));
        assert_eq!(scroll(70), (70, 1));
        assert_eq!(scroll(250), (250, 2));
        // Reversing direction consumes the remainder (20) before emitting down notches.
        assert_eq!(scroll(-150), (-150, -1));
        assert_eq!(scroll(10), (10, 0));
        assert_eq!(scroll(-120), (-120, -1));
        assert_eq!(rem, 0);
    }

    /// Creates (without moving the pointer) the virtual mouse and checks the kernel lists it.
    #[test]
    #[ignore = "creates a real uinput device"]
    fn uinput_mouse_device_is_created() {
        assert!(MOUSE.ensure_created(), "/dev/uinput not accessible");
        let block = proc_input_device("DSMaster Virtual Mouse")
            .expect("device listed in /proc/bus/input/devices");
        assert!(block.contains("EV=7"), "{block}");
        // REL_X | REL_Y | REL_WHEEL | REL_WHEEL_HI_RES
        assert!(block.contains("REL=903"), "{block}");
        assert!(block.contains("mouse"), "{block}");
    }
}
