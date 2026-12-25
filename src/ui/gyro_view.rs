//! The 3D DualSense model: the Motion page's live, movable stage with its attitude readouts
//! beside it, and the face-on controller of every other page's flat stage.
//!
//! Orientation comes from the engine's per-report IMU fusion (`engine::imu`), published in
//! the telemetry snapshot. The controller is software-rendered on the CPU (GPUI has no 3D
//! API) into an RGBA frame that is painted as a GPUI image. A frame is only rendered while
//! the stage is painted (page visible, window not hidden) and when the pose actually moved,
//! on a background thread so rendering never blocks the UI. Page-switch animation values
//! (opacity, scale, face-on ↔ live pose blend, panel reveal) come from `stage_transition`.

mod mesh;
mod model;
pub(crate) mod raster;
mod texture;

use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use parking_lot::{Condvar, Mutex};

use gpui::{
    Bounds, Corners, Div, FontWeight, Pixels, RenderImage, SharedString, Window, canvas, div,
    point, prelude::*, px, size,
};

use self::raster::{Pose, Renderer, face_on_orientation};
use super::controller_view::{ControllerPreviewState, resolve_lightbar_preview};
use super::stage_transition::{
    FLAT_BODY_CY, ORBIT_BODY_CY, ORBIT_H, ORBIT_MATCH_RATIO, ORBIT_PANEL_GAP as PANEL_GAP,
    ORBIT_PANEL_W as PANEL_W, OrbitLayer, slerp,
};
use super::theme::{BORDER, TEXT, TEXT_MUTED, TEXT_SECONDARY, WELL_BG, color};
use super::widgets::subtle_button;
use crate::engine::TelemetrySnapshot;
use crate::engine::imu::{Quat, request_recenter};

/// Widest useful viewport for the model (framed by height, so wider only adds empty pixels).
const VIEW_MAX_ASPECT: f32 = 1.6;
/// Narrowest the viewport shrinks to on small windows before the row stops shrinking.
const VIEW_MIN_W: f32 = 240.0;
/// How far the panel slides in from while revealing.
const PANEL_SLIDE_PX: f32 = 24.0;
/// Opacity of the model while no controller is connected (placeholder).
const PLACEHOLDER_OPACITY: f32 = 0.55;
/// Re-render at most this often (the page itself animates at the display refresh rate).
const MIN_FRAME_INTERVAL: Duration = Duration::from_millis(14);
/// Poses closer than this (quaternion dot) count as unchanged: ~0.1° of rotation.
const SAME_POSE_DOT: f32 = 0.999_999_6;
/// Upper bound on supersampled pixels per frame to keep CPU cost bounded on large windows.
const MAX_RENDER_PIXELS: u32 = 2_400_000;
/// Lightbar colour shown when nothing overrides it (matches the 2D controller stage).
const DEFAULT_LIGHTBAR: [u8; 3] = [0, 112, 255];

fn same_pose(a: &Pose, b: &Pose) -> bool {
    let (qa, qb) = (a.orientation, b.orientation);
    let d = (qa.w * qb.w + qa.x * qb.x + qa.y * qb.y + qa.z * qb.z).abs();
    d >= SAME_POSE_DOT
        && *a
            == Pose {
                orientation: qa,
                ..*b
            }
}

/// Rasterization runs on a dedicated thread so a slow frame (debug builds, large windows)
/// can never stall the UI: `paint_model` only posts the newest pose (latest wins) and paints
/// whichever frame finished last.
struct RenderJob {
    pose: Pose,
    w: u32,
    h: u32,
    ss: u32,
    generation: u64,
}

#[derive(Default)]
struct RenderShared {
    job: Mutex<Option<RenderJob>>,
    job_ready: Condvar,
    /// Newest finished frame with the generation of the job it was rendered for.
    done: Mutex<Option<(u64, Arc<RenderImage>)>>,
    /// Mirrors `done.is_some()` (updated while holding `done`) for lock-free UI polling.
    ready: AtomicBool,
    stop: AtomicBool,
}

struct ViewportState {
    shared: Arc<RenderShared>,
    /// Frame currently uploaded/painted (evicted from the sprite atlas when replaced).
    image: Option<Arc<RenderImage>>,
    /// Generation of `image` and of the newest job handed to the worker.
    image_generation: u64,
    posted_generation: u64,
    /// Whether the previous paint posted a new job (the pose is changing every frame).
    posted_last_paint: bool,
    /// Pose and size most recently handed to the worker.
    requested: Option<(Pose, u32, u32)>,
}

impl ViewportState {
    fn spawn() -> Option<Self> {
        let shared = Arc::new(RenderShared::default());
        let worker = Arc::clone(&shared);
        std::thread::Builder::new()
            .name("ds-gyro-render".to_owned())
            .spawn(move || render_loop(&worker))
            .ok()?;
        Some(Self {
            shared,
            image: None,
            image_generation: 0,
            posted_generation: 0,
            posted_last_paint: false,
            requested: None,
        })
    }
}

impl Drop for ViewportState {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        self.shared.job_ready.notify_all();
    }
}

fn render_loop(shared: &RenderShared) {
    let mut renderer = Renderer::new();
    let mut perf = crate::perf::GyroRenderPerf::new();
    let mut last_render: Option<Instant> = None;
    loop {
        let mut job = {
            let mut slot = shared.job.lock();
            loop {
                if shared.stop.load(Ordering::Acquire) {
                    return;
                }
                if let Some(job) = slot.take() {
                    break job;
                }
                shared.job_ready.wait(&mut slot);
            }
        };
        if let Some(wait) = last_render.and_then(|t| MIN_FRAME_INTERVAL.checked_sub(t.elapsed())) {
            std::thread::sleep(wait);
            // A newer pose may have arrived meanwhile; render that one instead.
            if let Some(newer) = shared.job.lock().take() {
                job = newer;
            }
        }
        render_into(shared, &mut renderer, &mut perf, job);
        last_render = Some(Instant::now());
    }
}

fn render_into(
    shared: &RenderShared,
    renderer: &mut Renderer,
    perf: &mut crate::perf::GyroRenderPerf,
    job: RenderJob,
) {
    let start = perf.mark();
    // GPUI sprites are BGRA; render_bgra fuses the channel order into downsampling.
    let bgra = renderer.render_bgra(&job.pose, job.w, job.h, job.ss);
    let after_raster = perf.mark();
    if let Some(buf) = image::RgbaImage::from_raw(job.w, job.h, bgra) {
        // An unconsumed older frame was never painted, so it can simply be dropped.
        let frame = Arc::new(RenderImage::new(vec![image::Frame::new(buf)]));
        let mut done = shared.done.lock();
        *done = Some((job.generation, frame));
        shared.ready.store(true, Ordering::Release);
    }
    perf.record_frame(start, after_raster, job.w, job.h, job.ss);
}

/// Supersampling factor for a `w × h` device-pixel frame: 3× on low-DPI screens, 2× on
/// HiDPI, reduced until the supersampled frame fits the pixel budget.
fn supersample_for(w: u32, h: u32, scale_factor: f32) -> u32 {
    let mut ss: u32 = if scale_factor < 1.5 { 3 } else { 2 };
    while ss > 1 && (w as u64 * h as u64) * (ss * ss) as u64 > MAX_RENDER_PIXELS as u64 {
        ss -= 1;
    }
    ss
}

/// Paints the model into `bounds`, scaled by `scale` about the centre and shifted down by
/// `dy` (transition morph). The frame is always rendered at the unscaled size in device
/// pixels, so a running transition never makes the worker re-render for size changes.
fn paint_model(
    slot: usize,
    bounds: Bounds<Pixels>,
    pose: Pose,
    scale: f32,
    dy: f32,
    window: &mut Window,
) {
    let dpr = window.scale_factor().max(0.5);
    let w = (f32::from(bounds.size.width) * dpr).round() as u32;
    let h = (f32::from(bounds.size.height) * dpr).round() as u32;
    if w < 8 || h < 8 {
        return;
    }
    let ss = supersample_for(w, h, dpr);
    VIEWPORTS.with(|cells| {
        let mut slot = cells[slot].borrow_mut();
        if slot.is_none() {
            *slot = ViewportState::spawn();
        }
        let Some(state) = slot.as_mut() else {
            return;
        };
        let finished = {
            let mut done = state.shared.done.lock();
            state.shared.ready.store(false, Ordering::Release);
            done.take()
        };
        if let Some((generation, next)) = finished {
            state.image_generation = generation;
            if let Some(old) = state.image.replace(next) {
                let _ = window.drop_image(old);
            }
        }
        let unchanged = state
            .requested
            .is_some_and(|(p, rw, rh)| rw == w && rh == h && same_pose(&p, &pose));
        if unchanged {
            crate::perf::record_gyro_pose_skipped();
        } else {
            state.posted_generation += 1;
            state.requested = Some((pose, w, h));
            *state.shared.job.lock() = Some(RenderJob {
                pose,
                w,
                h,
                ss,
                generation: state.posted_generation,
            });
            state.shared.job_ready.notify_one();
        }
        // Keep repainting until the newest pose is on screen even when nothing else animates
        // (no controller connected, window inactive) — but not while the pose changes on every
        // paint, so an unfocused window does not keep rendering a moving controller (the view
        // animates continuously itself when it should).
        let pending = state.image_generation < state.posted_generation;
        let streaming = !unchanged && state.posted_last_paint;
        state.posted_last_paint = !unchanged;
        if pending && !streaming {
            window.request_animation_frame();
        }
        if let Some(image) = state.image.clone() {
            let scale = if scale.is_finite() {
                scale.clamp(0.25, 4.0)
            } else {
                1.0
            };
            let (bw, bh) = (bounds.size.width * scale, bounds.size.height * scale);
            let origin = point(
                bounds.origin.x + (bounds.size.width - bw) * 0.5,
                bounds.origin.y + (bounds.size.height - bh) * 0.5 + px(dy),
            );
            let painted = Bounds::new(origin, size(bw, bh));
            let _ = window.paint_image(painted, Corners::all(px(0.0)), image, 0, false);
        }
    });
}

/// Render slots: the Motion stage and the flat stage paint at the same time while one morphs
/// into the other.
const ORBIT_SLOT: usize = 0;
const FLAT_SLOT: usize = 1;

thread_local! {
    // Each slot's render thread and last frame survive page switches (the orbit slot's last
    // frame is the face-on pose, which is where the next visit starts).
    static VIEWPORTS: [RefCell<Option<ViewportState>>; 2] =
        const { [RefCell::new(None), RefCell::new(None)] };
}

/// Returns `true` if either 3D render worker has a finished frame waiting to be painted.
/// Wait-free; called from the UI thread's watch loop.
pub fn has_ready_frame() -> bool {
    VIEWPORTS.with(|cells| {
        cells.iter().any(|cell| {
            cell.borrow()
                .as_ref()
                .is_some_and(|s| s.shared.ready.load(Ordering::Acquire))
        })
    })
}

/// Drops both viewports: their render threads, the model and frame buffers (~45 MB each once
/// drawn). Used when the window hides to the tray; they rebuild on the next paint.
pub fn release() {
    VIEWPORTS.with(|cells| {
        for cell in cells {
            cell.borrow_mut().take();
        }
    });
}

fn pose_from(snap: &TelemetrySnapshot, raw_sticks: bool) -> Pose {
    let lightbar = match snap.active_lightbar_rgb.unwrap_or(DEFAULT_LIGHTBAR) {
        [0, 0, 0] => None,
        [r, g, bl] => Some([r as f32 / 255.0, g as f32 / 255.0, bl as f32 / 255.0]),
    };
    Pose {
        ds4: snap.is_ds4(),
        touch: snap.touch,
        orientation: Quat::from_array(snap.orientation).normalized(),
        left_stick: if raw_sticks {
            snap.raw_left_stick
        } else {
            snap.left_stick
        },
        right_stick: if raw_sticks {
            snap.raw_right_stick
        } else {
            snap.right_stick
        },
        l2: snap.l2_analog,
        r2: snap.r2_analog,
        buttons: snap.buttons,
        dpad: snap.dpad,
        lightbar,
        ..Pose::default()
    }
}

/// The flat stage's controller: the model face-on with live inputs and the page's zone
/// glowing. `drawing` is the stage's 430×228 drawing rect; the model is framed exactly like
/// the face-on Motion stage scaled to it, so page transitions line up.
pub fn paint_flat_model(
    drawing: Bounds<Pixels>,
    state: &ControllerPreviewState,
    window: &mut Window,
) {
    let flat_h = f32::from(drawing.size.height);
    let vh = flat_h / ORBIT_MATCH_RATIO;
    // The camera frames by height at any aspect ≥ ~1.04, so this is just enough width.
    let vw = vh * 1.1;
    let cx = f32::from(drawing.origin.x) + f32::from(drawing.size.width) * 0.5;
    let top = f32::from(drawing.origin.y) + FLAT_BODY_CY * flat_h - ORBIT_BODY_CY * vh;
    let view = Bounds::new(point(px(cx - vw * 0.5), px(top)), size(px(vw), px(vh)));
    let live = if state.connected {
        Pose {
            lightbar: resolve_lightbar_preview(state).map(|(c, _)| c.map(|v| v as f32 / 255.0)),
            ..pose_from(&state.snap, state.show_raw_sticks)
        }
    } else {
        Pose {
            lightbar: None,
            ..Pose::default()
        }
    };
    let pose = Pose {
        orientation: face_on_orientation(),
        zone: state.highlight,
        ..live
    };
    paint_model(FLAT_SLOT, view, pose, 1.0, 0.0, window);
}

/// Attitude readout tile, styled like the other recessed stat tiles (label over value).
fn readout_tile(label: &'static str, value: SharedString) -> Div {
    div()
        .flex_1()
        .min_w(px(0.0))
        .flex()
        .flex_col()
        .gap_0p5()
        .px_3()
        .py_2()
        .rounded(px(8.0))
        .bg(color(WELL_BG))
        .border_1()
        .border_color(color(BORDER))
        .child(
            div()
                .text_xs()
                .text_color(color(TEXT_MUTED))
                .whitespace_nowrap()
                .child(label),
        )
        .child(
            div()
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .text_color(color(TEXT))
                .whitespace_nowrap()
                .child(value),
        )
}

/// Degrees for display, without a flickering "-0°".
fn display_deg(rad: f32) -> f32 {
    let d = rad.to_degrees();
    if d.abs() < 0.5 { 0.0 } else { d }
}

fn readout_panel(snap: &TelemetrySnapshot, connected: bool) -> Div {
    let session_id = snap.session_id;
    let mut recenter = subtle_button("gyro3d-recenter", "Recenter");
    if connected {
        recenter = recenter.on_click(move |_, _, _| request_recenter(session_id));
    } else {
        recenter = recenter.opacity(0.45).cursor_default();
    }

    let (yaw, pitch, roll) = if connected {
        Quat::from_array(snap.orientation).normalized().to_ypr()
    } else {
        (0.0, 0.0, 0.0)
    };
    let g = snap.gyro_dps;
    let rate = (g[0] * g[0] + g[1] * g[1] + g[2] * g[2]).sqrt();
    let a = snap.accel_g;
    let gravity = (a[0] * a[0] + a[1] * a[1] + a[2] * a[2]).sqrt();
    let fmt = |s: String| SharedString::from(if connected { s } else { "—".to_owned() });

    div()
        .w(px(PANEL_W))
        .flex_shrink_0()
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_3()
                .mb_0p5()
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(color(TEXT))
                        .whitespace_nowrap()
                        .child("Live orientation"),
                )
                .child(recenter),
        )
        .child(
            div()
                .flex()
                .gap_2()
                .child(readout_tile("Pitch", fmt(format!("{:+.0}°", display_deg(pitch)))))
                .child(readout_tile("Yaw", fmt(format!("{:+.0}°", display_deg(yaw)))))
                .child(readout_tile("Roll", fmt(format!("{:+.0}°", display_deg(roll))))),
        )
        .child(
            div()
                .flex()
                .gap_2()
                .child(readout_tile("Rotation rate", fmt(format!("{rate:.0} °/s"))))
                .child(readout_tile("Gravity", fmt(format!("{gravity:.2} g")))),
        )
        .child(
            div()
                .text_xs()
                .text_color(color(TEXT_SECONDARY))
                .child("Recenter zeroes yaw and re-levels. Rest the controller briefly to re-learn gyro drift."),
        )
}

/// The Motion page's controller stage: the live 3D model with its readouts to the right.
/// `anim` carries the page-transition state (settled: [`OrbitLayer::SETTLED`]).
pub fn orbit_stage(
    snap: &TelemetrySnapshot,
    connected: bool,
    raw_sticks: bool,
    anim: OrbitLayer,
) -> Div {
    let connected = connected && snap.active && snap.session_id != 0;
    let face_on = face_on_orientation();
    let pose = if connected {
        let live = pose_from(snap, raw_sticks);
        Pose {
            orientation: slerp(face_on, live.orientation, anim.pose_blend),
            ..live
        }
    } else {
        // Placeholder, like the flat stage: a resting face-on controller with no lightbar.
        Pose {
            orientation: face_on,
            lightbar: None,
            ..Pose::default()
        }
    };
    let (scale, dy) = (anim.model_scale, anim.model_dy);

    let mut viewport = div()
        .relative()
        .flex_1()
        .min_w(px(VIEW_MIN_W))
        .max_w(px(ORBIT_H * VIEW_MAX_ASPECT))
        .h_full()
        .child(
            div()
                .size_full()
                .when(!connected, |d| d.opacity(PLACEHOLDER_OPACITY))
                .child(
                    canvas(
                        |_, _, _| {},
                        move |bounds, _, window, _| {
                            paint_model(ORBIT_SLOT, bounds, pose, scale, dy, window)
                        },
                    )
                    .size_full(),
                ),
        );
    if !connected {
        viewport = viewport.child(
            div()
                .absolute()
                .left_0()
                .right_0()
                .bottom(px(6.0))
                .flex()
                .justify_center()
                .child(
                    div()
                        .text_size(px(13.0))
                        .text_color(color(TEXT_MUTED))
                        .whitespace_nowrap()
                        .child("Connect a controller over USB or Bluetooth"),
                ),
        );
    }

    let mut stage = div()
        .w_full()
        .h(px(ORBIT_H))
        .flex()
        .justify_center()
        .opacity(anim.opacity)
        .child(viewport);
    let reveal = anim.reveal.clamp(0.0, 1.0);
    if reveal > 0.001 {
        // The panel's slot widens from nothing, so the centred group slides the model from the
        // centre (where the 2D drawing was) to the left while the panel slides in.
        stage = stage.child(
            div()
                .flex_shrink_0()
                .h_full()
                .w(px((PANEL_W + PANEL_GAP) * reveal))
                .overflow_hidden()
                .flex()
                .items_center()
                .child(
                    div()
                        .flex_shrink_0()
                        .relative()
                        .left(px(PANEL_GAP + PANEL_SLIDE_PX * (1.0 - reveal)))
                        .opacity(reveal)
                        .child(readout_panel(snap, connected)),
                ),
        );
    }
    stage
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supersampling_respects_the_pixel_budget() {
        // Low-DPI 3x, HiDPI 2x for the stage's usual size.
        assert_eq!(supersample_for(371, 232, 1.0), 3);
        assert_eq!(supersample_for(742, 464, 2.0), 2);
        // Large or very dense frames drop supersampling instead of blowing the budget.
        for (w, h, dpr) in [(1113, 696, 3.0), (1484, 928, 4.0), (2000, 1400, 1.0)] {
            let ss = supersample_for(w, h, dpr);
            assert!(ss >= 1);
            assert!(
                ss == 1 || w * h * ss * ss <= MAX_RENDER_PIXELS,
                "{w}x{h}@{dpr}: {ss}"
            );
        }
    }

    #[test]
    fn degrees_display_without_negative_zero() {
        assert_eq!(display_deg(-0.004), 0.0);
        assert_eq!(display_deg(std::f32::consts::FRAC_PI_2).round(), 90.0);
    }
}
