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
    fn CGGetActiveDisplayList(
        max_displays: u32,
        active_displays: *mut CGDirectDisplayID,
        display_count: *mut u32,
    ) -> i32;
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

fn active_display_bounds() -> Vec<CGRect> {
    let mut ids = [0 as CGDirectDisplayID; 16];
    let mut count: u32 = 0;
    let rc = unsafe { CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut count) };
    if rc == 0 && count > 0 {
        let n = (count as usize).min(ids.len());
        let mut rects = Vec::with_capacity(n);
        for &id in &ids[..n] {
            let r = unsafe { CGDisplayBounds(id) };
            if r.size.width > 0.0 && r.size.height > 0.0 {
                rects.push(r);
            }
        }
        if !rects.is_empty() {
            return rects;
        }
    }
    let main = unsafe { CGDisplayBounds(CGMainDisplayID()) };
    if main.size.width > 0.0 && main.size.height > 0.0 {
        vec![main]
    } else {
        Vec::new()
    }
}

/// Clamps `pt` to the closest point inside any active display so the cursor can traverse
/// multi-monitor arrangements without escaping off-screen.
fn clamp_to_displays(pt: CGPoint, displays: &[CGRect]) -> CGPoint {
    if displays.is_empty() {
        return pt;
    }
    let mut best = pt;
    let mut best_dist_sq = f64::INFINITY;
    for r in displays {
        if r.size.width <= 0.0 || r.size.height <= 0.0 {
            continue;
        }
        let max_x = (r.origin.x + r.size.width - 1.0).max(r.origin.x);
        let max_y = (r.origin.y + r.size.height - 1.0).max(r.origin.y);
        let cx = pt.x.clamp(r.origin.x, max_x);
        let cy = pt.y.clamp(r.origin.y, max_y);
        let dx = pt.x - cx;
        let dy = pt.y - cy;
        let dist_sq = dx * dx + dy * dy;
        if dist_sq == 0.0 {
            return pt;
        }
        if dist_sq < best_dist_sq {
            best_dist_sq = dist_sq;
            best = CGPoint { x: cx, y: cy };
        }
    }
    best
}

pub(super) fn send_mouse_batch(events: &[MouseEvent]) {
    if events.is_empty() {
        return;
    }
    let mut pos = current_cursor_pos();
    let displays = active_display_bounds();
    let mut wheel_rem = WHEEL_REMAINDER.lock();

    for ev in events {
        if ev.dx != 0 || ev.dy != 0 {
            let next = CGPoint {
                x: pos.x + f64::from(ev.dx),
                y: pos.y + f64::from(ev.dy),
            };
            pos = clamp_to_displays(next, &displays);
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

    #[test]
    fn clamp_to_displays_allows_moving_across_monitors() {
        let displays = [
            CGRect {
                origin: CGPoint { x: 0.0, y: 0.0 },
                size: CGSize {
                    width: 1920.0,
                    height: 1080.0,
                },
            },
            CGRect {
                origin: CGPoint { x: 1920.0, y: 0.0 },
                size: CGSize {
                    width: 2560.0,
                    height: 1440.0,
                },
            },
        ];
        let on_second = clamp_to_displays(CGPoint { x: 2500.0, y: 1200.0 }, &displays);
        assert_eq!((on_second.x, on_second.y), (2500.0, 1200.0));

        let off_right = clamp_to_displays(CGPoint { x: 5000.0, y: 500.0 }, &displays);
        assert_eq!((off_right.x, off_right.y), (4479.0, 500.0));
    }
}
