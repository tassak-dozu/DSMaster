//! Page-switch transitions for the controller stage at the top of the main canvas.
//!
//! Most controller pages show the flat 2D controller ("flat" stage); the Motion page shows the
//! live software-rendered 3D model instead ("orbit" stage). Switching pages runs a short,
//! timer-free transition: the view records when the page changed and, while a transition is
//! in flight, asks GPUI for another animation frame on every render. Each frame then derives
//! every animated value from the elapsed time with the pure functions below, so nothing ever
//! blocks the UI and an interrupted transition simply restarts from the current page.
//!
//! - Flat ↔ flat: the drawing smoothly resizes (e.g. the big Quick settings stage shrinking to
//!   the compact one) instead of jumping.
//! - Flat → orbit: the 3D model appears face-on, at the same size and place as the 2D drawing,
//!   while the drawing fades out; the model then rotates into the live orientation and the
//!   readout panel slides in beside it.
//! - Orbit → flat: the reverse — the panel folds away, the model eases back to face-on and the
//!   2D drawing fades in over it.
//! - Page content below the stage fades in and rises a few pixels on every switch.

use crate::engine::imu::Quat;

/// Height of the full-size flat stage (Quick settings).
pub const FLAT_STAGE_H: f32 = 288.0;
/// Height of the compact flat stage (other controller pages).
pub const FLAT_STAGE_COMPACT_H: f32 = 164.0;
/// Gap between the flat stage drawing and its caption row.
pub const FLAT_CAPTION_GAP: f32 = 8.0;
/// Fixed height of the flat stage caption row (keeps the stage height predictable).
pub const FLAT_CAPTION_H: f32 = 22.0;
/// Height of the 3D (orbit) stage on the Motion page.
pub const ORBIT_H: f32 = 232.0;
/// Readout panel to the right of the 3D model, and the gap before it.
pub const ORBIT_PANEL_W: f32 = 304.0;
pub const ORBIT_PANEL_GAP: f32 = 24.0;

/// Vertical centre of the controller body as a fraction of the flat stage height
/// (body path y-centre on the 430×228 logical canvas, see `controller_view`).
const FLAT_BODY_CY: f32 = 0.54;
/// Vertical centre of the face-on 3D model as a fraction of the viewport height
/// (measured by `raster::tests::face_on_model_size_matches_the_flat_stage`).
pub const ORBIT_BODY_CY: f32 = 0.458;
/// Flat stage height whose drawing is the same size as the face-on 3D model at scale 1,
/// as a fraction of the orbit viewport height (same test as above).
pub const ORBIT_MATCH_RATIO: f32 = 0.66;
const ORBIT_MATCH_FLAT_H: f32 = ORBIT_H * ORBIT_MATCH_RATIO;

/// Page content fade/rise.
const PAGE_FADE_MS: f32 = 220.0;
const PAGE_RISE_PX: f32 = 10.0;
/// Flat ↔ flat resize and plain fade-ins.
const RESIZE_MS: f32 = 300.0;
/// Flat → orbit cross-fade/morph.
const ENTER_MS: f32 = 340.0;
/// Readout panel slide-in, starting with the morph.
const REVEAL_DELAY_MS: f32 = 90.0;
const REVEAL_MS: f32 = 300.0;
/// Face-on → live rotation once the model has taken over from the drawing.
const POSE_DELAY_MS: f32 = 140.0;
const POSE_MS: f32 = 520.0;
/// Orbit → flat (rotate back to face-on, then hand over to the drawing).
const LEAVE_MS: f32 = 400.0;
/// Scale a stage starts from when it fades in without a counterpart to morph from.
const APPEAR_SCALE: f32 = 0.94;

#[inline]
pub fn clamp01(t: f32) -> f32 {
    if t.is_nan() { 0.0 } else { t.clamp(0.0, 1.0) }
}

#[inline]
pub fn lerp(a: f32, b: f32, t: f32) -> f32 {
    // Exact at both ends (unlike `a + (b - a) * t`).
    a * (1.0 - t) + b * t
}

/// Normalised progress of `t` through the window `[a, b]` (0 before, 1 after).
#[inline]
pub fn span(t: f32, a: f32, b: f32) -> f32 {
    if b <= a {
        return if t >= b { 1.0 } else { 0.0 };
    }
    clamp01((t - a) / (b - a))
}

#[inline]
pub fn ease_out_cubic(t: f32) -> f32 {
    let u = 1.0 - clamp01(t);
    1.0 - u * u * u
}

#[inline]
pub fn ease_in_out_cubic(t: f32) -> f32 {
    let t = clamp01(t);
    if t < 0.5 {
        4.0 * t * t * t
    } else {
        let u = -2.0 * t + 2.0;
        1.0 - u * u * u * 0.5
    }
}

/// Shortest-path spherical interpolation between unit quaternions.
pub fn slerp(a: Quat, b: Quat, t: f32) -> Quat {
    let t = clamp01(t);
    let mut b = b;
    let mut d = a.w * b.w + a.x * b.x + a.y * b.y + a.z * b.z;
    if d < 0.0 {
        b = Quat {
            w: -b.w,
            x: -b.x,
            y: -b.y,
            z: -b.z,
        };
        d = -d;
    }
    let (ka, kb) = if d > 0.9995 {
        // Nearly parallel: normalised lerp is accurate and avoids dividing by ~0.
        (1.0 - t, t)
    } else {
        let theta = d.clamp(-1.0, 1.0).acos();
        let s = theta.sin();
        (((1.0 - t) * theta).sin() / s, (t * theta).sin() / s)
    };
    Quat {
        w: a.w * ka + b.w * kb,
        x: a.x * ka + b.x * kb,
        y: a.y * ka + b.y * kb,
        z: a.z * ka + b.z * kb,
    }
    .normalized()
}

/// Which stage a page shows.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum StageKind {
    None,
    /// 2D drawing of the given stage height (without the caption row).
    Flat(f32),
    /// Live 3D model.
    Orbit,
}

impl StageKind {
    /// Total height the stage occupies when settled.
    pub fn slot_h(self) -> f32 {
        match self {
            Self::None => 0.0,
            Self::Flat(h) => flat_slot_h(h),
            Self::Orbit => ORBIT_H,
        }
    }
}

#[inline]
fn flat_slot_h(stage_h: f32) -> f32 {
    stage_h + FLAT_CAPTION_GAP + FLAT_CAPTION_H
}

/// Flat stage layer: drawing height, offset within the slot and opacity.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FlatLayer {
    pub stage_h: f32,
    pub top: f32,
    /// Horizontal offset; follows the 3D model while the readout panel pushes it left.
    pub dx: f32,
    pub opacity: f32,
}

/// Orbit stage layer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OrbitLayer {
    pub opacity: f32,
    /// Paint scale of the model about the viewport centre.
    pub model_scale: f32,
    /// Vertical paint offset of the model in pixels.
    pub model_dy: f32,
    /// 0 = face-on (matching the 2D drawing), 1 = live orientation.
    pub pose_blend: f32,
    /// 0 = readout panel folded away, 1 = fully shown.
    pub reveal: f32,
}

impl OrbitLayer {
    pub const SETTLED: Self = Self {
        opacity: 1.0,
        model_scale: 1.0,
        model_dy: 0.0,
        pose_blend: 1.0,
        reveal: 1.0,
    };
}

/// Everything the stage slot needs for one frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StageFrame {
    /// Animated slot height (the page content below follows it smoothly).
    pub slot_h: f32,
    pub flat: Option<FlatLayer>,
    pub orbit: Option<OrbitLayer>,
    /// Whether the orbit layer paints above the flat one (the incoming layer is on top).
    pub orbit_on_top: bool,
}

/// How far the 3D model sits left of the slot centre while the panel is `reveal`ed: the model
/// and the panel's (growing) slot are centred as a group, so the model moves by half of it.
#[inline]
pub fn panel_shift(reveal: f32) -> f32 {
    -(ORBIT_PANEL_W + ORBIT_PANEL_GAP) * clamp01(reveal) * 0.5
}

/// Model paint offset that puts the model's body centre at `body_cy` (slot pixels).
#[inline]
fn orbit_dy_for(body_cy: f32, scale: f32) -> f32 {
    // Scaling about the viewport centre moves the body centre by this much; written relative
    // to the settled centre so scale 1 at the settled centre is exactly 0.
    let scale_shift = (ORBIT_BODY_CY - 0.5) * ORBIT_H * (scale - 1.0);
    (body_cy - ORBIT_BODY_CY * ORBIT_H) - scale_shift
}

fn settled_frame(kind: StageKind) -> StageFrame {
    StageFrame {
        slot_h: kind.slot_h(),
        flat: match kind {
            StageKind::Flat(h) => Some(FlatLayer {
                stage_h: h,
                top: 0.0,
                dx: 0.0,
                opacity: 1.0,
            }),
            _ => None,
        },
        orbit: (kind == StageKind::Orbit).then_some(OrbitLayer::SETTLED),
        orbit_on_top: kind == StageKind::Orbit,
    }
}

/// Stage state `elapsed_ms` after switching from a page showing `from` to one showing `to`.
/// `from == to` (or no transition) yields the settled stage for `to`.
pub fn stage_frame(from: StageKind, to: StageKind, elapsed_ms: f32) -> StageFrame {
    let t = elapsed_ms.max(0.0);
    if from == to || t >= transition_ms(from, to) {
        return settled_frame(to);
    }
    match (from, to) {
        (_, StageKind::None) => StageFrame {
            slot_h: 0.0,
            flat: None,
            orbit: None,
            orbit_on_top: false,
        },
        (StageKind::Flat(h0), StageKind::Flat(h1)) => {
            let e = ease_in_out_cubic(t / RESIZE_MS);
            let h = lerp(h0, h1, e);
            StageFrame {
                slot_h: flat_slot_h(h),
                flat: Some(FlatLayer {
                    stage_h: h,
                    top: 0.0,
                    dx: 0.0,
                    opacity: 1.0,
                }),
                orbit: None,
                orbit_on_top: false,
            }
        }
        (StageKind::None, StageKind::Flat(h1)) => {
            // Appearing from a page without a stage.
            let e = ease_out_cubic(t / RESIZE_MS);
            let h = h1 * lerp(APPEAR_SCALE, 1.0, e);
            StageFrame {
                slot_h: flat_slot_h(h1),
                flat: Some(FlatLayer {
                    stage_h: h,
                    top: FLAT_BODY_CY * (h1 - h),
                    dx: 0.0,
                    opacity: e,
                }),
                orbit: None,
                orbit_on_top: false,
            }
        }
        (StageKind::Orbit, StageKind::Flat(h1)) => {
            let p = t / LEAVE_MS;
            // Rotate back to face-on and fold the panel first, then morph into the drawing.
            let pose_blend = 1.0 - ease_in_out_cubic(span(p, 0.0, 0.45));
            let reveal = 1.0 - ease_in_out_cubic(span(p, 0.0, 0.45));
            let e = ease_in_out_cubic(span(p, 0.25, 1.0));
            let v = lerp(ORBIT_MATCH_FLAT_H, h1, e);
            let cy = lerp(ORBIT_BODY_CY * ORBIT_H, FLAT_BODY_CY * h1, e);
            let scale = v / ORBIT_MATCH_FLAT_H;
            StageFrame {
                slot_h: lerp(ORBIT_H, flat_slot_h(h1), e),
                flat: Some(FlatLayer {
                    stage_h: v,
                    top: cy - FLAT_BODY_CY * v,
                    dx: panel_shift(reveal),
                    opacity: ease_out_cubic(span(p, 0.3, 0.75)),
                }),
                orbit: (p < 1.0).then_some(OrbitLayer {
                    opacity: 1.0 - ease_in_out_cubic(span(p, 0.45, 0.9)),
                    model_scale: scale,
                    model_dy: orbit_dy_for(cy, scale),
                    pose_blend,
                    reveal,
                }),
                orbit_on_top: false,
            }
        }
        (StageKind::Flat(h0), StageKind::Orbit) => {
            let p = t / ENTER_MS;
            let e = ease_in_out_cubic(p);
            let v = lerp(h0, ORBIT_MATCH_FLAT_H, e);
            let cy = lerp(FLAT_BODY_CY * h0, ORBIT_BODY_CY * ORBIT_H, e);
            let scale = v / ORBIT_MATCH_FLAT_H;
            let reveal = ease_out_cubic(span(t, REVEAL_DELAY_MS, REVEAL_DELAY_MS + REVEAL_MS));
            StageFrame {
                slot_h: lerp(flat_slot_h(h0), ORBIT_H, e),
                flat: (p < 1.0).then_some(FlatLayer {
                    stage_h: v,
                    top: cy - FLAT_BODY_CY * v,
                    dx: panel_shift(reveal),
                    opacity: 1.0 - ease_in_out_cubic(span(p, 0.15, 0.7)),
                }),
                orbit: Some(OrbitLayer {
                    opacity: ease_out_cubic(span(p, 0.0, 0.5)),
                    model_scale: scale,
                    model_dy: orbit_dy_for(cy, scale),
                    pose_blend: ease_in_out_cubic(span(t, POSE_DELAY_MS, POSE_DELAY_MS + POSE_MS)),
                    reveal,
                }),
                orbit_on_top: true,
            }
        }
        (StageKind::Orbit, StageKind::Orbit) => settled_frame(to),
        (StageKind::None, StageKind::Orbit) => {
            let e = ease_out_cubic(t / ENTER_MS);
            StageFrame {
                slot_h: ORBIT_H,
                flat: None,
                orbit: Some(OrbitLayer {
                    opacity: e,
                    model_scale: lerp(APPEAR_SCALE, 1.0, e),
                    model_dy: 0.0,
                    pose_blend: ease_in_out_cubic(span(t, POSE_DELAY_MS, POSE_DELAY_MS + POSE_MS)),
                    reveal: ease_out_cubic(span(t, REVEAL_DELAY_MS, REVEAL_DELAY_MS + REVEAL_MS)),
                }),
                orbit_on_top: true,
            }
        }
    }
}

/// How long a transition between these stages runs, in milliseconds.
pub fn transition_ms(from: StageKind, to: StageKind) -> f32 {
    let stage = match (from, to) {
        (_, StageKind::None) => 0.0,
        (StageKind::Orbit, StageKind::Orbit) => 0.0,
        (_, StageKind::Orbit) => (POSE_DELAY_MS + POSE_MS).max(REVEAL_DELAY_MS + REVEAL_MS),
        (StageKind::Orbit, StageKind::Flat(_)) => LEAVE_MS,
        (_, StageKind::Flat(_)) => RESIZE_MS,
    };
    stage.max(PAGE_FADE_MS)
}

/// Page content `(opacity, downward offset px)` `elapsed_ms` after a page switch.
pub fn page_content_frame(elapsed_ms: f32) -> (f32, f32) {
    let e = ease_out_cubic(elapsed_ms.max(0.0) / PAGE_FADE_MS);
    (e, PAGE_RISE_PX * (1.0 - e))
}

#[cfg(test)]
mod tests {
    use super::*;

    const EPS: f32 = 1e-4;

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-3
    }

    #[test]
    fn easings_hit_endpoints_and_stay_monotonic() {
        for f in [ease_out_cubic, ease_in_out_cubic] {
            assert!(f(0.0).abs() < EPS);
            assert!((f(1.0) - 1.0).abs() < EPS);
            assert!(f(-3.0).abs() < EPS && (f(7.0) - 1.0).abs() < EPS, "clamped");
            assert!(f(f32::NAN).abs() < EPS);
            let mut prev = 0.0;
            for i in 1..=100 {
                let v = f(i as f32 / 100.0);
                assert!(v + EPS >= prev, "monotonic");
                prev = v;
            }
        }
        assert!(close(ease_in_out_cubic(0.5), 0.5));
        assert!(ease_out_cubic(0.25) > 0.25 && ease_in_out_cubic(0.25) < 0.25);
    }

    #[test]
    fn span_normalises_and_clamps() {
        assert_eq!(span(5.0, 10.0, 20.0), 0.0);
        assert_eq!(span(15.0, 10.0, 20.0), 0.5);
        assert_eq!(span(25.0, 10.0, 20.0), 1.0);
        assert_eq!(span(1.0, 1.0, 1.0), 1.0);
        assert_eq!(lerp(2.0, 6.0, 0.25), 3.0);
    }

    #[test]
    fn slerp_interpolates_along_the_short_arc() {
        let a = Quat::IDENTITY;
        let b = Quat::from_axis_angle([0.0, 1.0, 0.0], 90f32.to_radians());
        assert_eq!(slerp(a, b, 0.0), a);
        let end = slerp(a, b, 1.0);
        assert!((end.w - b.w).abs() < EPS && (end.y - b.y).abs() < EPS);
        let mid = slerp(a, b, 0.5).to_ypr().0.to_degrees();
        assert!((mid - 45.0).abs() < 0.05, "mid yaw {mid}");
        // The same rotation with a flipped sign still takes the short way.
        let neg = Quat {
            w: -b.w,
            x: -b.x,
            y: -b.y,
            z: -b.z,
        };
        let mid_neg = slerp(a, neg, 0.5).to_ypr().0.to_degrees();
        assert!((mid_neg - 45.0).abs() < 0.05, "mid yaw {mid_neg}");
        // Nearly identical rotations do not blow up.
        let tiny = Quat::from_axis_angle([1.0, 0.0, 0.0], 1e-4);
        let q = slerp(a, tiny, 0.5);
        assert!(q.w.is_finite() && (q.w - 1.0).abs() < EPS);
    }

    #[test]
    fn settled_stages_match_their_steady_layout() {
        let compact = StageKind::Flat(FLAT_STAGE_COMPACT_H);
        for (from, to) in [
            (compact, StageKind::Orbit),
            (StageKind::None, StageKind::Orbit),
            (StageKind::Orbit, compact),
            (StageKind::Flat(FLAT_STAGE_H), compact),
            (StageKind::None, compact),
        ] {
            let total = transition_ms(from, to);
            let settled = stage_frame(to, to, 0.0);
            assert_eq!(stage_frame(from, to, total), settled);
            // The last animated frame is already (nearly) the settled one: no snap at the end.
            let last = stage_frame(from, to, total - 0.5);
            assert!(close(last.slot_h, settled.slot_h), "{from:?}->{to:?} slot");
            if let (Some(a), Some(b)) = (last.flat, settled.flat) {
                assert!(
                    close(a.stage_h, b.stage_h) && close(a.top, b.top),
                    "{from:?}->{to:?}"
                );
                assert!((a.opacity - b.opacity).abs() < 0.01, "{from:?}->{to:?}");
            }
            if let (Some(a), Some(b)) = (last.orbit, settled.orbit) {
                for (x, y) in [
                    (a.opacity, b.opacity),
                    (a.model_scale, b.model_scale),
                    (a.model_dy, b.model_dy),
                    (a.pose_blend, b.pose_blend),
                    (a.reveal, b.reveal),
                ] {
                    assert!((x - y).abs() < 0.01, "{from:?}->{to:?}: {a:?}");
                }
            }
        }
        assert_eq!(
            stage_frame(StageKind::Orbit, StageKind::Orbit, 0.0).orbit,
            Some(OrbitLayer::SETTLED)
        );
        let none = stage_frame(StageKind::Orbit, StageKind::None, 0.0);
        assert_eq!((none.slot_h, none.flat, none.orbit), (0.0, None, None));
    }

    #[test]
    fn flat_to_orbit_starts_exactly_where_the_drawing_is() {
        for h0 in [FLAT_STAGE_COMPACT_H, FLAT_STAGE_H] {
            let f = stage_frame(StageKind::Flat(h0), StageKind::Orbit, 0.0);
            let flat = f.flat.unwrap();
            let orbit = f.orbit.unwrap();
            assert!(close(f.slot_h, flat_slot_h(h0)));
            assert!(close(flat.stage_h, h0) && close(flat.top, 0.0) && close(flat.opacity, 1.0));
            // The (still invisible) model sits face-on, sized and centred over the drawing.
            assert!(close(orbit.opacity, 0.0) && close(orbit.pose_blend, 0.0));
            assert!(close(orbit.reveal, 0.0));
            assert!(close(orbit.model_scale, h0 / ORBIT_MATCH_FLAT_H));
            let model_cy = ORBIT_H * 0.5
                + (ORBIT_BODY_CY - 0.5) * ORBIT_H * orbit.model_scale
                + orbit.model_dy;
            assert!(close(model_cy, FLAT_BODY_CY * h0), "body centres line up");
        }
    }

    #[test]
    fn morph_keeps_model_and_drawing_together_and_avoids_a_dip() {
        let from = StageKind::Flat(FLAT_STAGE_COMPACT_H);
        let total = transition_ms(from, StageKind::Orbit);
        let mut t = 0.0;
        while t <= total {
            let f = stage_frame(from, StageKind::Orbit, t);
            let o = f.orbit.unwrap();
            if let Some(flat) = f.flat {
                // Same body size and centre for both layers at every frame.
                assert!(close(o.model_scale * ORBIT_MATCH_FLAT_H, flat.stage_h));
                let model_cy =
                    ORBIT_H * 0.5 + (ORBIT_BODY_CY - 0.5) * ORBIT_H * o.model_scale + o.model_dy;
                assert!(close(model_cy, flat.top + FLAT_BODY_CY * flat.stage_h));
                assert!(
                    close(flat.dx, panel_shift(o.reveal)),
                    "follows the model sideways"
                );
                // Never a frame where both are mostly transparent.
                assert!(o.opacity.max(flat.opacity) > 0.8, "t={t}");
            }
            // Rotation starts once the model is visible face-on.
            if o.opacity < 0.5 {
                assert!(o.pose_blend < 0.05, "t={t}");
            }
            t += 5.0;
        }
    }

    #[test]
    fn leaving_orbit_returns_face_on_before_the_drawing_takes_over() {
        let to = StageKind::Flat(FLAT_STAGE_COMPACT_H);
        let start = stage_frame(StageKind::Orbit, to, 0.0);
        assert_eq!(start.orbit, Some(OrbitLayer::SETTLED));
        assert!(close(start.flat.unwrap().opacity, 0.0));
        assert!(close(start.slot_h, ORBIT_H));
        let total = transition_ms(StageKind::Orbit, to);
        let mut t = 0.0;
        while t <= total {
            let f = stage_frame(StageKind::Orbit, to, t);
            let flat = f.flat.unwrap();
            if let Some(o) = f.orbit {
                if flat.opacity > 0.5 {
                    assert!(
                        o.pose_blend < 0.05,
                        "face-on by the time the 2D shows, t={t}"
                    );
                }
                assert!(o.opacity.max(flat.opacity) > 0.8, "t={t}");
            }
            t += 5.0;
        }
    }

    #[test]
    fn flat_resize_is_smooth_and_page_content_fades_in() {
        let (a, b) = (
            StageKind::Flat(FLAT_STAGE_H),
            StageKind::Flat(FLAT_STAGE_COMPACT_H),
        );
        let mid = stage_frame(a, b, transition_ms(a, b) * 0.5).flat.unwrap();
        assert!(mid.stage_h < FLAT_STAGE_H && mid.stage_h > FLAT_STAGE_COMPACT_H);
        let (o0, dy0) = page_content_frame(0.0);
        let (o1, dy1) = page_content_frame(PAGE_FADE_MS);
        assert!(o0 < EPS && close(dy0, PAGE_RISE_PX));
        assert!(close(o1, 1.0) && dy1.abs() < EPS);
        assert!(transition_ms(a, StageKind::None) >= PAGE_FADE_MS);
        assert!(transition_ms(a, StageKind::Orbit) <= 700.0, "stays snappy");
    }
}
