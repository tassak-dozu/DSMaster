//! macOS mouse injection via CoreGraphics (`CGEventPost`).
//!
//! Tracks held button states so motion while dragging emits `LeftMouseDragged` /
//! `RightMouseDragged` (required by macOS apps), sets raw `kCGMouseEventDeltaX/Y` fields for
//! 3D games / Gyro Aim / Flick Stick, and converts 1/120-notch wheel deltas to pixel scrolls.

#![allow(non_camel_case_types, non_upper_case_globals)]

use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};

use parking_lot::Mutex;

use super::MouseEvent;

type CGEventRef = *mut c_void;
type CGEventSourceRef = *const c_void;
type CGDirectDisplayID = u32;
type CGEventType = u32;
type CGMouseButton = u32;
type CGEventTapLocation = u32;
type CGScrollEventUnit = u32;
type CGEventField = u32;

const kCGHIDEventTap: CGEventTapLocation = 0;
const kCGScrollEventUnitPixel: CGScrollEventUnit = 0;

const kCGEventLeftMouseDown: CGEventType = 1;
const kCGEventLeftMouseUp: CGEventType = 2;
const kCGEventRightMouseDown: CGEventType = 3;
const kCGEventRightMouseUp: CGEventType = 4;
const kCGEventMouseMoved: CGEventType = 5;
const kCGEventLeftMouseDragged: CGEventType = 6;
const kCGEventRightMouseDragged: CGEventType = 7;

const kCGMouseButtonLeft: CGMouseButton = 0;
const kCGMouseButtonRight: CGMouseButton = 1;

const kCGMouseEventDeltaX: CGEventField = 4;
const kCGMouseEventDeltaY: CGEventField = 5;

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
struct CGPoint {
    x: f64,
    y: f64,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
struct CGSize {
    width: f64,
    height: f64,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
struct CGRect {
    origin: CGPoint,
    size: CGSize,
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(cf: *const c_void);
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGEventCreate(source: CGEventSourceRef) -> CGEventRef;
    fn CGEventGetLocation(event: CGEventRef) -> CGPoint;
    fn CGEventCreateMouseEvent(
        source: CGEventSourceRef,
        mouse_type: CGEventType,
        mouse_cursor_position: CGPoint,
        mouse_button: CGMouseButton,
    ) -> CGEventRef;
    fn CGEventCreateScrollWheelEvent(
        source: CGEventSourceRef,
        units: CGScrollEventUnit,
        wheel_count: u32,
        wheel1: i32,
        ...
    ) -> CGEventRef;
    fn CGEventSetIntegerValueField(event: CGEventRef, field: CGEventField, value: i64);
    fn CGEventPost(tap: CGEventTapLocation, event: CGEventRef);
    fn CGMainDisplayID() -> CGDirectDisplayID;
    fn CGDisplayBounds(display: CGDirectDisplayID) -> CGRect;
}

static LEFT_HELD: AtomicBool = AtomicBool::new(false);
static RIGHT_HELD: AtomicBool = AtomicBool::new(false);
static WHEEL_REMAINDER: Mutex<i32> = Mutex::new(0);

/// 120 hi-res units = 1 notch ≈ 36 pixels of smooth macOS scroll.
const WHEEL_UNITS_PER_NOTCH: i32 = 120;
const PIXELS_PER_NOTCH: i32 = 36;

#[inline]
fn motion_event_type(left_held: bool, right_held: bool) -> (CGEventType, CGMouseButton) {
    if left_held {
        (kCGEventLeftMouseDragged, kCGMouseButtonLeft)
    } else if right_held {
        (kCGEventRightMouseDragged, kCGMouseButtonRight)
    } else {
        (kCGEventMouseMoved, kCGMouseButtonLeft)
    }
}

/// Converts hi-res 1/120-notch wheel units into integer scroll pixels, carrying sub-pixel
/// remainder across ticks.
fn accumulate_wheel_pixels(wheel: i32, rem: &mut i32) -> i32 {
    let scaled = wheel.saturating_mul(PIXELS_PER_NOTCH).saturating_add(*rem);
    let px = scaled / WHEEL_UNITS_PER_NOTCH;
    *rem = scaled - px * WHEEL_UNITS_PER_NOTCH;
    px
}

fn current_cursor_pos() -> CGPoint {
    let ev = unsafe { CGEventCreate(ptr::null()) };
    if ev.is_null() {
        return CGPoint::default();
    }
    let pos = unsafe { CGEventGetLocation(ev) };
    unsafe { CFRelease(ev.cast_const()) };
    pos
}

fn post_mouse_event(
    ev_type: CGEventType,
    pos: CGPoint,
    button: CGMouseButton,
    dx: i32,
    dy: i32,
) {
    let cg = unsafe { CGEventCreateMouseEvent(ptr::null(), ev_type, pos, button) };
    if cg.is_null() {
        return;
    }
    if dx != 0 {
        unsafe { CGEventSetIntegerValueField(cg, kCGMouseEventDeltaX, i64::from(dx)) };
    }
    if dy != 0 {
        unsafe { CGEventSetIntegerValueField(cg, kCGMouseEventDeltaY, i64::from(dy)) };
    }
    unsafe {
        CGEventPost(kCGHIDEventTap, cg);
        CFRelease(cg.cast_const());
    }
}

fn post_scroll(pixels: i32) {
    if pixels == 0 {
        return;
    }
    let cg = unsafe {
        CGEventCreateScrollWheelEvent(ptr::null(), kCGScrollEventUnitPixel, 1, pixels)
    };
    if cg.is_null() {
        return;
    }
    unsafe {
        CGEventPost(kCGHIDEventTap, cg);
        CFRelease(cg.cast_const());
    }
}

pub(super) fn send_mouse_batch(events: &[MouseEvent]) {
    if events.is_empty() {
        return;
    }
    let mut pos = current_cursor_pos();
    let bounds = unsafe { CGDisplayBounds(CGMainDisplayID()) };
    let max_x = (bounds.origin.x + bounds.size.width - 1.0).max(bounds.origin.x);
    let max_y = (bounds.origin.y + bounds.size.height - 1.0).max(bounds.origin.y);
    let mut wheel_rem = WHEEL_REMAINDER.lock();

    for ev in events {
        if ev.dx != 0 || ev.dy != 0 {
            if bounds.size.width > 0.0 && bounds.size.height > 0.0 {
                pos.x = (pos.x + f64::from(ev.dx)).clamp(bounds.origin.x, max_x);
                pos.y = (pos.y + f64::from(ev.dy)).clamp(bounds.origin.y, max_y);
            } else {
                pos.x += f64::from(ev.dx);
                pos.y += f64::from(ev.dy);
            }
            let (ev_type, btn) = motion_event_type(
                LEFT_HELD.load(Ordering::Relaxed),
                RIGHT_HELD.load(Ordering::Relaxed),
            );
            post_mouse_event(ev_type, pos, btn, ev.dx, ev.dy);
        }
        if ev.wheel != 0 {
            let px = accumulate_wheel_pixels(ev.wheel, &mut wheel_rem);
            post_scroll(px);
        }
        if ev.left_down {
            LEFT_HELD.store(true, Ordering::Relaxed);
            post_mouse_event(kCGEventLeftMouseDown, pos, kCGMouseButtonLeft, 0, 0);
        }
        if ev.left_up {
            LEFT_HELD.store(false, Ordering::Relaxed);
            post_mouse_event(kCGEventLeftMouseUp, pos, kCGMouseButtonLeft, 0, 0);
        }
        if ev.right_down {
            RIGHT_HELD.store(true, Ordering::Relaxed);
            post_mouse_event(kCGEventRightMouseDown, pos, kCGMouseButtonRight, 0, 0);
        }
        if ev.right_up {
            RIGHT_HELD.store(false, Ordering::Relaxed);
            post_mouse_event(kCGEventRightMouseUp, pos, kCGMouseButtonRight, 0, 0);
        }
    }
}

pub(super) fn send_mouse(ev: &MouseEvent) {
    send_mouse_batch(std::slice::from_ref(ev));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn motion_type_reflects_held_buttons() {
        assert_eq!(
            motion_event_type(false, false),
            (kCGEventMouseMoved, kCGMouseButtonLeft)
        );
        assert_eq!(
            motion_event_type(true, false),
            (kCGEventLeftMouseDragged, kCGMouseButtonLeft)
        );
        assert_eq!(
            motion_event_type(false, true),
            (kCGEventRightMouseDragged, kCGMouseButtonRight)
        );
    }

    #[test]
    fn wheel_accumulation_converts_notches_to_pixels() {
        let mut rem = 0;
        assert_eq!(accumulate_wheel_pixels(120, &mut rem), PIXELS_PER_NOTCH);
        assert_eq!(rem, 0);
        assert_eq!(accumulate_wheel_pixels(-120, &mut rem), -PIXELS_PER_NOTCH);
        assert_eq!(rem, 0);
    }
}
