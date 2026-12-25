//! Interactive Auto Deadzone calibration wizard.
//!
//! Guides the user through a resting baseline check, directional pushes (Up, Right, Down, Left),
//! and a full-circle sweep, verifying after every release whether any stick drift persists once
//! the thumbstick settles. Results are previewed live using the engine's `process_stick` math and
//! applied only when the user confirms.

use std::f32::consts::{FRAC_PI_4, PI, TAU};
use std::time::{Duration, Instant};

use gpui::{
    Context, Div, FontWeight, MouseButton, PathBuilder, SharedString, Window, canvas, div, point,
    prelude::*, px, relative,
};

use super::icons::{check_icon, close_x_icon, stick_icon};
use super::theme::{
    ACCENT, ACCENT_FG, ACCENT_SOLID, ACCENT_SOLID_HOVER, BORDER, BORDER_STRONG, SUCCESS, SURFACE,
    SURFACE_ALT, TEXT, TEXT_MUTED, TEXT_SECONDARY, WARN, WARN_BORDER, WARN_SURFACE, WELL_BG, color,
    color_alpha, overlay_shadow,
};
use super::widgets::{segmented_button, status_info_pill, subtle_button};
use super::{ActivePage, DsMasterView, MAX_STICK_DZ, NOTICE_ERROR_TTL, NOTICE_TTL};
use crate::engine::processing::process_stick;
use crate::engine::profile::{DeadzoneShape, StickTuning};

const MIN_RECOMMENDED_DZ: f32 = 0.02;
const MOVE_AXIS_THRESHOLD: f32 = 0.55;
const CIRCLE_SWEEP_RADIUS: f32 = 0.50;
const RELEASE_RADIUS: f32 = 0.50;
const SETTLE_FALLBACK_RADIUS: f32 = 0.55;
const BUMP_RADIUS: f32 = 0.60;
const SETTLE_DELTA_RAW: i32 = 3;
const SETTLE_DURATION: Duration = Duration::from_millis(400);
const SETTLE_DURATION_SECOND_STICK: Duration = Duration::from_millis(450);
const SETTLE_FALLBACK_DURATION: Duration = Duration::from_millis(1600);
const MEASURE_DURATION_BASELINE: Duration = Duration::from_millis(1400);
const MEASURE_DURATION_POST_MOVE: Duration = Duration::from_millis(900);
const CIRCLE_REQUIRED_OCTANTS: u32 = 7;
const SMOOTH_WINDOW: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoDeadzoneTarget {
    Both,
    Left,
    Right,
}

impl AutoDeadzoneTarget {
    pub const ALL: [Self; 3] = [Self::Both, Self::Left, Self::Right];

    pub fn label(self) -> &'static str {
        match self {
            Self::Both => "Both sticks",
            Self::Left => "Left stick",
            Self::Right => "Right stick",
        }
    }

    pub fn sticks(self) -> &'static [StickSide] {
        match self {
            Self::Both => &[StickSide::Left, StickSide::Right],
            Self::Left => &[StickSide::Left],
            Self::Right => &[StickSide::Right],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StickSide {
    Left,
    Right,
}

impl StickSide {
    pub fn label(self) -> &'static str {
        match self {
            Self::Left => "Left thumbstick",
            Self::Right => "Right thumbstick",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::Left => "Left",
            Self::Right => "Right",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SafetyMargin {
    Tight,
    #[default]
    Balanced,
    Safe,
}

impl SafetyMargin {
    pub const ALL: [Self; 3] = [Self::Tight, Self::Balanced, Self::Safe];

    pub fn buffer(self) -> f32 {
        match self {
            Self::Tight => 0.01,
            Self::Balanced => 0.02,
            Self::Safe => 0.04,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Tight => "Tight (+1%)",
            Self::Balanced => "Balanced (+2%)",
            Self::Safe => "Safe (+4%)",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriftProbe {
    RestBaseline,
    PushUp,
    PushRight,
    PushDown,
    PushLeft,
    FullCircle,
}

impl DriftProbe {
    pub const ALL: [Self; 6] = [
        Self::RestBaseline,
        Self::PushUp,
        Self::PushRight,
        Self::PushDown,
        Self::PushLeft,
        Self::FullCircle,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::RestBaseline => "Rest",
            Self::PushUp => "Up",
            Self::PushRight => "Right",
            Self::PushDown => "Down",
            Self::PushLeft => "Left",
            Self::FullCircle => "Circle",
        }
    }

    pub fn move_prompt(self) -> (&'static str, &'static str) {
        match self {
            Self::RestBaseline => (
                "Hands off the stick",
                "Keep the thumbstick untouched while we measure its resting center.",
            ),
            Self::PushUp => (
                "Push all the way up",
                "Hold toward the top edge, then let go completely so it snaps back.",
            ),
            Self::PushRight => (
                "Push all the way right",
                "Hold toward the right edge, then let go completely so it snaps back.",
            ),
            Self::PushDown => (
                "Push all the way down",
                "Hold toward the bottom edge, then let go completely so it snaps back.",
            ),
            Self::PushLeft => (
                "Push all the way left",
                "Hold toward the left edge, then let go completely so it snaps back.",
            ),
            Self::FullCircle => (
                "Roll in a full circle",
                "Sweep the stick around the outer rim, then release it completely.",
            ),
        }
    }

    pub fn measure_duration(self) -> Duration {
        match self {
            Self::RestBaseline => MEASURE_DURATION_BASELINE,
            _ => MEASURE_DURATION_POST_MOVE,
        }
    }
}

#[derive(Debug, Clone)]
pub enum ProbeStage {
    AwaitMove {
        circle_mask: u8,
    },
    AwaitRelease {
        entered_at: Instant,
        settled_since: Option<Instant>,
        prev_raw: [u8; 2],
        bumped: bool,
        settle_duration: Duration,
    },
    MeasurePersistence {
        started_at: Instant,
        samples: Vec<[u8; 2]>,
        bumped: bool,
    },
}

#[derive(Debug, Clone)]
pub struct StickCalibrationResult {
    pub side: StickSide,
    pub baseline_radial: f32,
    pub baseline_axial: f32,
    pub post_move_peak_radial: f32,
    pub post_move_peak_axial: f32,
    pub worst_probe: DriftProbe,
    pub rest_points: Vec<[u8; 2]>,
    pub severe_drift: bool,
}

impl StickCalibrationResult {
    pub fn peak_radial(&self) -> f32 {
        self.baseline_radial.max(self.post_move_peak_radial)
    }

    pub fn peak_axial(&self) -> f32 {
        self.baseline_axial.max(self.post_move_peak_axial)
    }
}

#[derive(Debug, Clone)]
pub enum AutoDeadzonePhase {
    Intro,
    Testing {
        stick_idx: usize,
        probe_idx: usize,
        stage: ProbeStage,
        current_rest_points: Vec<[u8; 2]>,
        baseline_radial: f32,
        baseline_axial: f32,
        post_move_peak_radial: f32,
        post_move_peak_axial: f32,
        worst_probe: DriftProbe,
        worst_probe_mag: f32,
    },
    Review,
}

#[derive(Debug, Clone)]
pub struct AutoDeadzoneState {
    pub target: AutoDeadzoneTarget,
    pub margin: SafetyMargin,
    pub phase: AutoDeadzonePhase,
    pub results: Vec<StickCalibrationResult>,
}

#[inline]
fn normalize_stick(raw: [u8; 2]) -> (f32, f32, f32, f32) {
    let nx = (raw[0] as f32 - 128.0) / 127.5;
    let ny = (raw[1] as f32 - 128.0) / 127.5;
    let radial = nx.hypot(ny);
    let axial = nx.abs().max(ny.abs());
    (nx, ny, radial, axial)
}

#[inline]
fn octant_for(nx: f32, ny: f32) -> u8 {
    let angle = ny.atan2(nx); // -PI..=PI
    let shifted = (angle + PI + FRAC_PI_4 * 0.5).rem_euclid(TAU);
    ((shifted / FRAC_PI_4).floor() as u8) & 7
}

#[inline]
fn probe_move_reached(probe: DriftProbe, nx: f32, ny: f32, radial: f32, circle_mask: u8) -> (bool, u8) {
    match probe {
        DriftProbe::RestBaseline => (true, circle_mask),
        DriftProbe::PushUp => (ny <= -MOVE_AXIS_THRESHOLD, circle_mask),
        DriftProbe::PushRight => (nx >= MOVE_AXIS_THRESHOLD, circle_mask),
        DriftProbe::PushDown => (ny >= MOVE_AXIS_THRESHOLD, circle_mask),
        DriftProbe::PushLeft => (nx <= -MOVE_AXIS_THRESHOLD, circle_mask),
        DriftProbe::FullCircle => {
            let mut mask = circle_mask;
            if radial >= CIRCLE_SWEEP_RADIUS {
                mask |= 1 << octant_for(nx, ny);
            }
            (mask.count_ones() >= CIRCLE_REQUIRED_OCTANTS, mask)
        }
    }
}

/// Computes the smoothed peak `(radial, axial, representative_raw_point)` over a resting window.
/// Uses a 3-sample moving average when at least 3 samples exist to filter single-frame USB noise
/// while retaining sustained drift and chatter.
fn smoothed_peak_drift(samples: &[[u8; 2]]) -> (f32, f32, [u8; 2]) {
    if samples.is_empty() {
        return (0.0, 0.0, [128, 128]);
    }
    let mut peak_radial = 0.0_f32;
    let mut peak_axial = 0.0_f32;
    let mut peak_point = samples[0];

    if samples.len() < SMOOTH_WINDOW {
        for &pt in samples {
            let (_, _, r, a) = normalize_stick(pt);
            if r > peak_radial {
                peak_radial = r;
                peak_point = pt;
            }
            if a > peak_axial {
                peak_axial = a;
            }
        }
        return (peak_radial, peak_axial, peak_point);
    }

    for win in samples.windows(SMOOTH_WINDOW) {
        let sx = (win[0][0] as f32 + win[1][0] as f32 + win[2][0] as f32) / 3.0;
        let sy = (win[0][1] as f32 + win[1][1] as f32 + win[2][1] as f32) / 3.0;
        let nx = (sx - 128.0) / 127.5;
        let ny = (sy - 128.0) / 127.5;
        let r = nx.hypot(ny);
        let a = nx.abs().max(ny.abs());
        if r > peak_radial {
            peak_radial = r;
            peak_point = [
                sx.round().clamp(0.0, 255.0) as u8,
                sy.round().clamp(0.0, 255.0) as u8,
            ];
        }
        if a > peak_axial {
            peak_axial = a;
        }
    }
    (peak_radial, peak_axial, peak_point)
}

pub fn recommended_deadzone(
    peak_radial: f32,
    peak_axial: f32,
    shape: DeadzoneShape,
    margin: SafetyMargin,
) -> f32 {
    let base = match shape {
        DeadzoneShape::Axial => peak_axial,
        DeadzoneShape::Radial | DeadzoneShape::Passthrough => peak_radial,
    };
    let with_margin = base + margin.buffer();
    let rounded_pct = (with_margin * 100.0).ceil() / 100.0;
    rounded_pct.clamp(MIN_RECOMMENDED_DZ, MAX_STICK_DZ)
}

impl AutoDeadzoneState {
    pub fn new(target: AutoDeadzoneTarget) -> Self {
        Self {
            target,
            margin: SafetyMargin::default(),
            phase: AutoDeadzonePhase::Intro,
            results: Vec::new(),
        }
    }

    pub fn start_testing(&mut self, initial_raw: [u8; 2], now: Instant) {
        self.results.clear();
        self.phase = AutoDeadzonePhase::Testing {
            stick_idx: 0,
            probe_idx: 0,
            stage: ProbeStage::AwaitRelease {
                entered_at: now,
                settled_since: None,
                prev_raw: initial_raw,
                bumped: false,
                settle_duration: SETTLE_DURATION,
            },
            current_rest_points: Vec::new(),
            baseline_radial: 0.0,
            baseline_axial: 0.0,
            post_move_peak_radial: 0.0,
            post_move_peak_axial: 0.0,
            worst_probe: DriftProbe::RestBaseline,
            worst_probe_mag: 0.0,
        };
    }

    pub fn current_stick_side(&self) -> Option<StickSide> {
        match &self.phase {
            AutoDeadzonePhase::Testing { stick_idx, .. } => {
                self.target.sticks().get(*stick_idx).copied()
            }
            _ => None,
        }
    }

    pub fn restart(&mut self) {
        self.results.clear();
        self.phase = AutoDeadzonePhase::Intro;
    }

    /// Advances the calibration state machine with one raw stick sample `[x, y]`.
    pub fn tick(&mut self, raw: [u8; 2], now: Instant) {
        let sticks = self.target.sticks();
        let (nx, ny, radial, _axial) = normalize_stick(raw);

        let finish_probe = {
            let AutoDeadzonePhase::Testing {
                stick_idx,
                probe_idx,
                stage,
                current_rest_points,
                baseline_radial,
                baseline_axial,
                post_move_peak_radial,
                post_move_peak_axial,
                worst_probe,
                worst_probe_mag,
            } = &mut self.phase
            else {
                return;
            };

            let probe = DriftProbe::ALL[*probe_idx];
            let mut finished_sample: Option<(f32, f32, [u8; 2])> = None;

            match stage {
                ProbeStage::AwaitMove { circle_mask } => {
                    let (reached, next_mask) =
                        probe_move_reached(probe, nx, ny, radial, *circle_mask);
                    *circle_mask = next_mask;
                    if reached {
                        *stage = ProbeStage::AwaitRelease {
                            entered_at: now,
                            settled_since: None,
                            prev_raw: raw,
                            bumped: false,
                            settle_duration: SETTLE_DURATION,
                        };
                    }
                }
                ProbeStage::AwaitRelease {
                    entered_at,
                    settled_since,
                    prev_raw,
                    bumped: _,
                    settle_duration,
                } => {
                    let dx = (raw[0] as i32 - prev_raw[0] as i32).abs();
                    let dy = (raw[1] as i32 - prev_raw[1] as i32).abs();
                    *prev_raw = raw;

                    let steady = radial < RELEASE_RADIUS
                        && dx <= SETTLE_DELTA_RAW
                        && dy <= SETTLE_DELTA_RAW;
                    let timed_fallback = radial < SETTLE_FALLBACK_RADIUS
                        && now.saturating_duration_since(*entered_at) >= SETTLE_FALLBACK_DURATION;

                    if steady {
                        let start = settled_since.get_or_insert(now);
                        if now.saturating_duration_since(*start) >= *settle_duration {
                            *stage = ProbeStage::MeasurePersistence {
                                started_at: now,
                                samples: vec![raw],
                                bumped: false,
                            };
                        }
                    } else if timed_fallback {
                        *stage = ProbeStage::MeasurePersistence {
                            started_at: now,
                            samples: vec![raw],
                            bumped: false,
                        };
                    } else {
                        *settled_since = None;
                    }
                }
                ProbeStage::MeasurePersistence {
                    started_at,
                    samples,
                    bumped: _,
                } => {
                    if radial >= BUMP_RADIUS {
                        *stage = ProbeStage::AwaitRelease {
                            entered_at: now,
                            settled_since: None,
                            prev_raw: raw,
                            bumped: true,
                            settle_duration: SETTLE_DURATION,
                        };
                    } else {
                        samples.push(raw);
                        if now.saturating_duration_since(*started_at) >= probe.measure_duration() {
                            finished_sample = Some(smoothed_peak_drift(samples));
                        }
                    }
                }
            }

            if let Some((peak_r, peak_a, peak_pt)) = finished_sample {
                current_rest_points.push(peak_pt);
                if probe == DriftProbe::RestBaseline {
                    *baseline_radial = (*baseline_radial).max(peak_r);
                    *baseline_axial = (*baseline_axial).max(peak_a);
                } else {
                    *post_move_peak_radial = (*post_move_peak_radial).max(peak_r);
                    *post_move_peak_axial = (*post_move_peak_axial).max(peak_a);
                }
                if peak_r > *worst_probe_mag || (*worst_probe_mag == 0.0 && peak_r > 0.0) {
                    *worst_probe_mag = peak_r;
                    *worst_probe = probe;
                }
                Some((*stick_idx, *probe_idx))
            } else {
                None
            }
        };

        if let Some((stick_idx, probe_idx)) = finish_probe {
            self.advance_from(sticks, stick_idx, probe_idx, raw, now);
        }
    }

    /// Skips the current probe step cleanly without recording bogus drift data.
    pub fn skip_current_step(&mut self, current_raw: [u8; 2], now: Instant) {
        let sticks = self.target.sticks();
        let (stick_idx, probe_idx) = match &self.phase {
            AutoDeadzonePhase::Testing {
                stick_idx,
                probe_idx,
                ..
            } => (*stick_idx, *probe_idx),
            _ => return,
        };
        self.advance_from(sticks, stick_idx, probe_idx, current_raw, now);
    }

    fn advance_from(
        &mut self,
        sticks: &[StickSide],
        stick_idx: usize,
        probe_idx: usize,
        raw: [u8; 2],
        now: Instant,
    ) {
        let next_probe = probe_idx + 1;
        if next_probe < DriftProbe::ALL.len() {
            if let AutoDeadzonePhase::Testing {
                probe_idx: cur_probe,
                stage,
                ..
            } = &mut self.phase
            {
                *cur_probe = next_probe;
                *stage = ProbeStage::AwaitMove { circle_mask: 0 };
            }
            return;
        }

        // Current stick finished all probes — finalize result.
        let result = if let AutoDeadzonePhase::Testing {
            current_rest_points,
            baseline_radial,
            baseline_axial,
            post_move_peak_radial,
            post_move_peak_axial,
            worst_probe,
            ..
        } = &mut self.phase
        {
            let side = sticks[stick_idx];
            let peak_overall = (*baseline_radial).max(*post_move_peak_radial);
            StickCalibrationResult {
                side,
                baseline_radial: *baseline_radial,
                baseline_axial: *baseline_axial,
                post_move_peak_radial: *post_move_peak_radial,
                post_move_peak_axial: *post_move_peak_axial,
                worst_probe: *worst_probe,
                rest_points: std::mem::take(current_rest_points),
                severe_drift: peak_overall > MAX_STICK_DZ,
            }
        } else {
            return;
        };
        self.results.push(result);

        let next_stick = stick_idx + 1;
        if next_stick < sticks.len() {
            self.phase = AutoDeadzonePhase::Testing {
                stick_idx: next_stick,
                probe_idx: 0,
                stage: ProbeStage::AwaitRelease {
                    entered_at: now,
                    settled_since: None,
                    prev_raw: raw,
                    bumped: false,
                    settle_duration: SETTLE_DURATION_SECOND_STICK,
                },
                current_rest_points: Vec::new(),
                baseline_radial: 0.0,
                baseline_axial: 0.0,
                post_move_peak_radial: 0.0,
                post_move_peak_axial: 0.0,
                worst_probe: DriftProbe::RestBaseline,
                worst_probe_mag: 0.0,
            };
        } else {
            self.phase = AutoDeadzonePhase::Review;
        }
    }
}

fn add_circle(b: &mut PathBuilder, cx: f32, cy: f32, r: f32) {
    let k = 0.552_284_7 * r;
    b.move_to(point(px(cx), px(cy - r)));
    b.cubic_bezier_to(
        point(px(cx + r), px(cy)),
        point(px(cx + k), px(cy - r)),
        point(px(cx + r), px(cy - k)),
    );
    b.cubic_bezier_to(
        point(px(cx), px(cy + r)),
        point(px(cx + r), px(cy + k)),
        point(px(cx + k), px(cy + r)),
    );
    b.cubic_bezier_to(
        point(px(cx - r), px(cy)),
        point(px(cx - k), px(cy + r)),
        point(px(cx - r), px(cy + k)),
    );
    b.cubic_bezier_to(
        point(px(cx), px(cy - r)),
        point(px(cx - r), px(cy - k)),
        point(px(cx - k), px(cy - r)),
    );
    b.close();
}

fn add_arc(b: &mut PathBuilder, cx: f32, cy: f32, r: f32, start_rad: f32, end_rad: f32) {
    let steps = 16;
    for i in 0..=steps {
        let t = i as f32 / steps as f32;
        let a = start_rad + (end_rad - start_rad) * t;
        let p = point(px(cx + a.cos() * r), px(cy + a.sin() * r));
        if i == 0 {
            b.move_to(p);
        } else {
            b.line_to(p);
        }
    }
}

fn primary_cobalt_button(id: impl Into<SharedString>, label: impl Into<SharedString>) -> gpui::Stateful<Div> {
    div()
        .id(id.into())
        .h(px(32.0))
        .px_4()
        .rounded(px(8.0))
        .bg(color(ACCENT_SOLID))
        .border_1()
        .border_color(color(ACCENT_SOLID))
        .flex()
        .items_center()
        .justify_center()
        .gap_2()
        .text_size(px(13.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(color(ACCENT_FG))
        .whitespace_nowrap()
        .flex_shrink_0()
        .cursor_pointer()
        .hover(|s| {
            s.bg(color(ACCENT_SOLID_HOVER))
                .border_color(color(ACCENT_SOLID_HOVER))
        })
        .child(label.into())
}

fn stick_radar_point(raw: [u8; 2], cx: f32, cy: f32, max_r: f32) -> (f32, f32) {
    let nx = (raw[0] as f32 - 128.0) / 127.5;
    let ny = (raw[1] as f32 - 128.0) / 127.5;
    let mag = nx.hypot(ny);
    let (ux, uy) = if mag > 1.0 {
        (nx / mag, ny / mag)
    } else {
        (nx, ny)
    };
    (cx + ux * max_r, cy + uy * max_r)
}

fn calibration_radar(
    raw: [u8; 2],
    probe: DriftProbe,
    stage: &ProbeStage,
    measured_peak_radial: f32,
    rest_points: Vec<[u8; 2]>,
) -> Div {
    const FIELD: f32 = 168.0;
    let is_await_move = matches!(stage, ProbeStage::AwaitMove { .. });
    let circle_mask = match stage {
        ProbeStage::AwaitMove { circle_mask } => *circle_mask,
        _ => 0xFF,
    };

    div().size(px(FIELD)).flex_shrink_0().child(
        canvas(
            |_, _, _| {},
            move |bounds, _, window: &mut Window, _| {
                let bw = f32::from(bounds.size.width).max(1.0);
                let bh = f32::from(bounds.size.height).max(1.0);
                let cx = f32::from(bounds.origin.x) + bw * 0.5;
                let cy = f32::from(bounds.origin.y) + bh * 0.5;
                let outer_r = bw.min(bh) * 0.5 - 3.0;
                let dot_track_r = outer_r - 8.0;

                // Recessed circular well
                let mut well = PathBuilder::fill();
                add_circle(&mut well, cx, cy, outer_r);
                if let Ok(p) = well.build() {
                    window.paint_path(p, color(WELL_BG));
                }

                // 50% ring
                let mut mid = PathBuilder::stroke(px(1.0));
                add_circle(&mut mid, cx, cy, outer_r * 0.5);
                if let Ok(p) = mid.build() {
                    window.paint_path(p, color_alpha(BORDER_STRONG, 0x55));
                }

                // Crosshairs
                let mut cross = PathBuilder::stroke(px(1.0));
                cross.move_to(point(px(cx), px(cy - outer_r + 10.0)));
                cross.line_to(point(px(cx), px(cy + outer_r - 10.0)));
                cross.move_to(point(px(cx - outer_r + 10.0), px(cy)));
                cross.line_to(point(px(cx + outer_r - 10.0), px(cy)));
                if let Ok(p) = cross.build() {
                    window.paint_path(p, color_alpha(BORDER_STRONG, 0x70));
                }

                // Base outer rim
                let mut rim = PathBuilder::stroke(px(1.2));
                add_circle(&mut rim, cx, cy, outer_r);
                if let Ok(p) = rim.build() {
                    window.paint_path(p, color(BORDER_STRONG));
                }

                // Measured persistent drift ring
                if measured_peak_radial > 0.005 {
                    let dr = (measured_peak_radial.min(1.0) * outer_r).max(4.0);
                    let mut fill = PathBuilder::fill();
                    add_circle(&mut fill, cx, cy, dr);
                    if let Ok(p) = fill.build() {
                        window.paint_path(p, color_alpha(ACCENT, 0x1E));
                    }
                    let mut stroke = PathBuilder::stroke(px(1.2));
                    add_circle(&mut stroke, cx, cy, dr);
                    if let Ok(p) = stroke.build() {
                        window.paint_path(p, color(ACCENT));
                    }
                }

                // Directional cue or 8-octant sweep ring
                match probe {
                    DriftProbe::RestBaseline => {}
                    DriftProbe::PushUp
                    | DriftProbe::PushRight
                    | DriftProbe::PushDown
                    | DriftProbe::PushLeft => {
                        let base_angle = match probe {
                            DriftProbe::PushUp => -PI * 0.5,
                            DriftProbe::PushRight => 0.0,
                            DriftProbe::PushDown => PI * 0.5,
                            DriftProbe::PushLeft => PI,
                            _ => 0.0,
                        };
                        let cue_color = if is_await_move { ACCENT } else { SUCCESS };
                        let mut arc = PathBuilder::stroke(px(3.2));
                        add_arc(&mut arc, cx, cy, outer_r - 1.5, base_angle - 0.52, base_angle + 0.52);
                        if let Ok(p) = arc.build() {
                            window.paint_path(p, color(cue_color));
                        }
                        // Small inward/rim arrow chevron
                        let tip_r = outer_r - 11.0;
                        let tx = cx + base_angle.cos() * tip_r;
                        let ty = cy + base_angle.sin() * tip_r;
                        let perp_x = -base_angle.sin();
                        let perp_y = base_angle.cos();
                        let back_r = tip_r - 7.0;
                        let mut arrow = PathBuilder::stroke(px(2.0));
                        arrow.move_to(point(
                            px(cx + base_angle.cos() * back_r + perp_x * 5.5),
                            px(cy + base_angle.sin() * back_r + perp_y * 5.5),
                        ));
                        arrow.line_to(point(px(tx), px(ty)));
                        arrow.line_to(point(
                            px(cx + base_angle.cos() * back_r - perp_x * 5.5),
                            px(cy + base_angle.sin() * back_r - perp_y * 5.5),
                        ));
                        if let Ok(p) = arrow.build() {
                            window.paint_path(p, color(cue_color));
                        }
                    }
                    DriftProbe::FullCircle => {
                        let gap = 0.09_f32;
                        for oct in 0u8..8 {
                            let hit = (circle_mask & (1 << oct)) != 0;
                            let start = -PI - FRAC_PI_4 * 0.5 + oct as f32 * FRAC_PI_4 + gap;
                            let end = start + FRAC_PI_4 - gap * 2.0;
                            let mut seg = PathBuilder::stroke(px(3.2));
                            add_arc(&mut seg, cx, cy, outer_r - 1.5, start, end);
                            if let Ok(p) = seg.build() {
                                window.paint_path(
                                    p,
                                    if hit {
                                        color(SUCCESS)
                                    } else {
                                        color_alpha(ACCENT, 0x45)
                                    },
                                );
                            }
                        }
                    }
                }

                // Recorded resting peak points from earlier probes
                for pt in &rest_points {
                    let (px_x, px_y) = stick_radar_point(*pt, cx, cy, dot_track_r);
                    let mut dot = PathBuilder::fill();
                    add_circle(&mut dot, px_x, px_y, 2.5);
                    if let Ok(p) = dot.build() {
                        window.paint_path(p, color_alpha(ACCENT, 0xB0));
                    }
                }

                // Live hollow raw stick dot
                let (rx, ry) = stick_radar_point(raw, cx, cy, dot_track_r);
                let mut dot_bg = PathBuilder::fill();
                add_circle(&mut dot_bg, rx, ry, 5.5);
                if let Ok(p) = dot_bg.build() {
                    window.paint_path(p, color(WELL_BG));
                }
                let mut dot_ring = PathBuilder::stroke(px(2.0));
                add_circle(&mut dot_ring, rx, ry, 5.5);
                if let Ok(p) = dot_ring.build() {
                    window.paint_path(p, color(TEXT_SECONDARY));
                }
            },
        )
        .size_full(),
    )
}

fn review_radar(raw: [u8; 2], proposed: StickTuning, rest_points: Vec<[u8; 2]>) -> Div {
    const FIELD: f32 = 128.0;
    let out = process_stick(raw[0], raw[1], &proposed);

    div().size(px(FIELD)).flex_shrink_0().child(
        canvas(
            |_, _, _| {},
            move |bounds, _, window: &mut Window, _| {
                let bw = f32::from(bounds.size.width).max(1.0);
                let bh = f32::from(bounds.size.height).max(1.0);
                let cx = f32::from(bounds.origin.x) + bw * 0.5;
                let cy = f32::from(bounds.origin.y) + bh * 0.5;
                let outer_r = bw.min(bh) * 0.5 - 2.0;
                let dot_track_r = outer_r - 7.0;

                // Recessed well
                let mut well = PathBuilder::fill();
                add_circle(&mut well, cx, cy, outer_r);
                if let Ok(p) = well.build() {
                    window.paint_path(p, color(WELL_BG));
                }

                // 50% ring & crosshairs
                let mut mid = PathBuilder::stroke(px(1.0));
                add_circle(&mut mid, cx, cy, outer_r * 0.5);
                if let Ok(p) = mid.build() {
                    window.paint_path(p, color_alpha(BORDER_STRONG, 0x55));
                }
                let mut cross = PathBuilder::stroke(px(1.0));
                cross.move_to(point(px(cx), px(cy - outer_r + 8.0)));
                cross.line_to(point(px(cx), px(cy + outer_r - 8.0)));
                cross.move_to(point(px(cx - outer_r + 8.0), px(cy)));
                cross.line_to(point(px(cx + outer_r - 8.0), px(cy)));
                if let Ok(p) = cross.build() {
                    window.paint_path(p, color_alpha(BORDER_STRONG, 0x70));
                }

                // Proposed deadzone ring / axial bands
                let dz = proposed.deadzone.clamp(0.0, 0.49);
                if proposed.shape == DeadzoneShape::Axial {
                    let half = (outer_r * dz).max(3.0);
                    let mut band = PathBuilder::fill();
                    band.move_to(point(px(cx - half), px(cy - outer_r)));
                    band.line_to(point(px(cx + half), px(cy - outer_r)));
                    band.line_to(point(px(cx + half), px(cy + outer_r)));
                    band.line_to(point(px(cx - half), px(cy + outer_r)));
                    band.close();
                    band.move_to(point(px(cx - outer_r), px(cy - half)));
                    band.line_to(point(px(cx + outer_r), px(cy - half)));
                    band.line_to(point(px(cx + outer_r), px(cy + half)));
                    band.line_to(point(px(cx - outer_r), px(cy + half)));
                    band.close();
                    if let Ok(p) = band.build() {
                        window.paint_path(p, color_alpha(ACCENT, 0x1A));
                    }
                    let mut lines = PathBuilder::stroke(px(1.0));
                    lines.move_to(point(px(cx - half), px(cy - outer_r)));
                    lines.line_to(point(px(cx - half), px(cy + outer_r)));
                    lines.move_to(point(px(cx + half), px(cy - outer_r)));
                    lines.line_to(point(px(cx + half), px(cy + outer_r)));
                    lines.move_to(point(px(cx - outer_r), px(cy - half)));
                    lines.line_to(point(px(cx + outer_r), px(cy - half)));
                    lines.move_to(point(px(cx - outer_r), px(cy + half)));
                    lines.line_to(point(px(cx + outer_r), px(cy + half)));
                    if let Ok(p) = lines.build() {
                        window.paint_path(p, color_alpha(ACCENT, 0x80));
                    }
                } else {
                    let dr = (outer_r * dz).max(3.0);
                    let mut fill = PathBuilder::fill();
                    add_circle(&mut fill, cx, cy, dr);
                    if let Ok(p) = fill.build() {
                        window.paint_path(p, color_alpha(ACCENT, 0x1E));
                    }
                    let mut stroke = PathBuilder::stroke(px(1.2));
                    add_circle(&mut stroke, cx, cy, dr);
                    if let Ok(p) = stroke.build() {
                        window.paint_path(p, color(ACCENT));
                    }
                }

                // Outer rim
                let mut rim = PathBuilder::stroke(px(1.0));
                add_circle(&mut rim, cx, cy, outer_r);
                if let Ok(p) = rim.build() {
                    window.paint_path(p, color(BORDER_STRONG));
                }

                // Recorded drift dots
                for pt in &rest_points {
                    let (px_x, px_y) = stick_radar_point(*pt, cx, cy, dot_track_r);
                    let mut dot = PathBuilder::fill();
                    add_circle(&mut dot, px_x, px_y, 2.2);
                    if let Ok(p) = dot.build() {
                        window.paint_path(p, color_alpha(WARN, 0xCC));
                    }
                }

                // Live hollow raw dot
                let (rx, ry) = stick_radar_point(raw, cx, cy, dot_track_r);
                let mut rbg = PathBuilder::fill();
                add_circle(&mut rbg, rx, ry, 5.0);
                if let Ok(p) = rbg.build() {
                    window.paint_path(p, color(WELL_BG));
                }
                let mut rring = PathBuilder::stroke(px(1.8));
                add_circle(&mut rring, rx, ry, 5.0);
                if let Ok(p) = rring.build() {
                    window.paint_path(p, color(TEXT_SECONDARY));
                }

                // Simulated output dot
                let (ox, oy) = stick_radar_point(out, cx, cy, dot_track_r);
                let mut odot = PathBuilder::fill();
                add_circle(&mut odot, ox, oy, 4.5);
                if let Ok(p) = odot.build() {
                    window.paint_path(p, color(ACCENT));
                }
            },
        )
        .size_full(),
    )
}

fn intro_mini_well(label: &'static str, raw: [u8; 2]) -> Div {
    let (_, _, radial, _) = normalize_stick(raw);
    let pct = (radial.min(1.0) * 100.0).round() as u32;
    div()
        .flex_1()
        .p_3()
        .rounded(px(10.0))
        .bg(color(WELL_BG))
        .border_1()
        .border_color(color(BORDER))
        .flex()
        .items_center()
        .justify_between()
        .gap_3()
        .child(
            div()
                .flex()
                .flex_col()
                .gap_0p5()
                .child(
                    div()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(color(TEXT))
                        .child(label),
                )
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(color(TEXT_MUTED))
                        .child(format!("Raw x{} · y{}", raw[0], raw[1])),
                ),
        )
        .child(
            div()
                .px_2p5()
                .py_1()
                .rounded(px(6.0))
                .bg(color(SURFACE))
                .border_1()
                .border_color(color(BORDER_STRONG))
                .text_size(px(13.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(color(if pct > 5 { WARN } else { TEXT_SECONDARY }))
                .child(format!("{pct}%")),
        )
}

impl DsMasterView {
    pub(super) fn start_auto_deadzone(
        &mut self,
        target: AutoDeadzoneTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.selected_snapshot().filter(|s| s.active).is_none() {
            self.set_status_notice("Connect a controller first", Some(NOTICE_ERROR_TTL));
            cx.notify();
            return;
        }
        self.open_trigger_dropdown = None;
        self.open_turbo_dropdown = false;
        self.auto_deadzone = Some(AutoDeadzoneState::new(target));
        window.focus(&self.focus_handle);
        cx.notify();
    }

    pub(super) fn poll_auto_deadzone(&mut self, cx: &mut Context<Self>) -> bool {
        if self.auto_deadzone.is_none() {
            return false;
        }
        if self.page != ActivePage::Sticks {
            self.auto_deadzone = None;
            return true;
        }
        let Some(snap) = self.selected_snapshot().copied().filter(|s| s.active) else {
            self.auto_deadzone = None;
            self.set_status_notice("Controller disconnected", Some(NOTICE_ERROR_TTL));
            return true;
        };

        let Some(state) = self.auto_deadzone.as_mut() else {
            return false;
        };
        if let Some(side) = state.current_stick_side() {
            let raw = match side {
                StickSide::Left => snap.raw_left_stick,
                StickSide::Right => snap.raw_right_stick,
            };
            state.tick(raw, Instant::now());
            let _ = cx;
            return true;
        }
        false
    }

    pub(super) fn apply_auto_deadzone(&mut self, cx: &mut Context<Self>) {
        let Some(state) = self.auto_deadzone.take() else {
            return;
        };
        if state.results.is_empty() {
            cx.notify();
            return;
        }
        let mut parts = Vec::new();
        {
            let s = self.config.settings_mut_for(self.edit_mac());
            for res in &state.results {
                let tuning = match res.side {
                    StickSide::Left => &mut s.left_stick,
                    StickSide::Right => &mut s.right_stick,
                };
                let rec = recommended_deadzone(
                    res.peak_radial(),
                    res.peak_axial(),
                    tuning.shape,
                    state.margin,
                );
                tuning.deadzone = rec;
                if tuning.shape == DeadzoneShape::Passthrough {
                    tuning.shape = DeadzoneShape::Radial;
                }
                parts.push(format!("{} {}%", res.side.short_label(), (rec * 100.0).round() as u32));
            }
        }
        self.commit_config(cx);
        self.set_status_notice(
            format!("Auto deadzone applied · {}", parts.join(", ")),
            Some(NOTICE_TTL),
        );
    }

    pub(super) fn render_auto_deadzone_modal(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Stateful<Div>> {
        let state = self.auto_deadzone.as_ref()?;
        let snap = self.selected_snapshot().copied().unwrap_or_default();
        let profile = self.config.settings_for(self.edit_mac());

        let is_dual_review = matches!(state.phase, AutoDeadzonePhase::Review)
            && state.results.len() > 1;
        let card_w = if is_dual_review { 680.0 } else { 520.0 };

        let subtitle = match &state.phase {
            AutoDeadzonePhase::Intro => state.target.label().to_owned(),
            AutoDeadzonePhase::Testing { stick_idx, .. } => {
                let sticks = state.target.sticks();
                let side = sticks[*stick_idx];
                if sticks.len() > 1 {
                    format!("Stick {} of {} · {}", stick_idx + 1, sticks.len(), side.label())
                } else {
                    side.label().to_owned()
                }
            }
            AutoDeadzonePhase::Review => "Review & apply".to_owned(),
        };

        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .pb_3()
            .border_b_1()
            .border_color(color(BORDER))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2p5()
                    .child(stick_icon(18.0, ACCENT))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .text_size(px(16.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(color(TEXT))
                                    .child("Auto deadzone"),
                            )
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(color(TEXT_MUTED))
                                    .child(subtitle),
                            ),
                    ),
            )
            .child(
                div()
                    .id("auto-dz-close")
                    .size(px(28.0))
                    .rounded(px(6.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .hover(|s| s.bg(color(SURFACE_ALT)))
                    .child(close_x_icon(14.0, TEXT_MUTED))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.auto_deadzone = None;
                        this.set_status_notice("Auto deadzone cancelled", Some(NOTICE_TTL));
                        cx.notify();
                    })),
            );

        let body = match &state.phase {
            AutoDeadzonePhase::Intro => {
                let mut target_tray = div()
                    .p_1()
                    .rounded(px(8.0))
                    .bg(color(WELL_BG))
                    .border_1()
                    .border_color(color(BORDER))
                    .flex()
                    .items_center()
                    .gap_1();
                for target in AutoDeadzoneTarget::ALL {
                    target_tray = target_tray.child(
                        segmented_button(
                            SharedString::from(format!("auto-dz-tgt-{}", target.label())),
                            target.label(),
                            state.target == target,
                        )
                        .flex_1()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(st) = this.auto_deadzone.as_mut() {
                                st.target = target;
                            }
                            cx.notify();
                        })),
                    );
                }

                let mut wells = div().flex().gap_3();
                for &side in state.target.sticks() {
                    let raw = match side {
                        StickSide::Left => snap.raw_left_stick,
                        StickSide::Right => snap.raw_right_stick,
                    };
                    wells = wells.child(intro_mini_well(side.label(), raw));
                }

                let footer = div()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap_2()
                    .pt_2()
                    .child(subtle_button("auto-dz-cancel", "Cancel").on_click(cx.listener(
                        |this, _, _, cx| {
                            this.auto_deadzone = None;
                            cx.notify();
                        },
                    )))
                    .child(primary_cobalt_button("auto-dz-start", "Start test").on_click(
                        cx.listener(|this, _, _, cx| {
                            let snap = this.selected_snapshot().copied().unwrap_or_default();
                            if let Some(st) = this.auto_deadzone.as_mut() {
                                let raw = match st.target.sticks()[0] {
                                    StickSide::Left => snap.raw_left_stick,
                                    StickSide::Right => snap.raw_right_stick,
                                };
                                st.start_testing(raw, Instant::now());
                            }
                            cx.notify();
                        }),
                    ));

                div()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .child(
                        div()
                            .text_size(px(13.0))
                            .text_color(color(TEXT_SECONDARY))
                            .child(
                                "DSMaster will test your stick at rest, then after pushing in every \
                                 direction and rolling a full circle, to detect any drift that \
                                 persists when you let go.",
                            ),
                    )
                    .child(target_tray)
                    .child(wells)
                    .child(status_info_pill(
                        "Take your thumb off the stick when asked to release so spring snapback \
                         isn't counted as drift.",
                    ))
                    .child(footer)
            }
            AutoDeadzonePhase::Testing {
                stick_idx,
                probe_idx,
                stage,
                current_rest_points,
                baseline_radial,
                post_move_peak_radial,
                ..
            } => {
                let side = state.target.sticks()[*stick_idx];
                let raw = match side {
                    StickSide::Left => snap.raw_left_stick,
                    StickSide::Right => snap.raw_right_stick,
                };
                let (_, _, cur_radial, _) = normalize_stick(raw);
                let cur_pct = (cur_radial.min(1.0) * 100.0).round() as u32;
                let measured_peak = (*baseline_radial).max(*post_move_peak_radial);
                let peak_pct = (measured_peak.min(1.0) * 100.0).round() as u32;
                let probe = DriftProbe::ALL[*probe_idx];

                // Step strip
                let mut strip = div()
                    .p_1()
                    .rounded(px(8.0))
                    .bg(color(WELL_BG))
                    .border_1()
                    .border_color(color(BORDER))
                    .flex()
                    .items_center()
                    .gap_1();
                for (i, p) in DriftProbe::ALL.iter().enumerate() {
                    let done = i < *probe_idx;
                    let active = i == *probe_idx;
                    strip = strip.child(
                        div()
                            .flex_1()
                            .h(px(26.0))
                            .px_1p5()
                            .rounded(px(6.0))
                            .bg(color(if active { SURFACE_ALT } else { WELL_BG }))
                            .border_1()
                            .border_color(color(if active { ACCENT } else { WELL_BG }))
                            .flex()
                            .items_center()
                            .justify_center()
                            .gap_1()
                            .text_size(px(12.0))
                            .font_weight(if active {
                                FontWeight::MEDIUM
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(color(if active {
                                TEXT
                            } else if done {
                                TEXT_SECONDARY
                            } else {
                                TEXT_MUTED
                            }))
                            .when(done, |d| d.child(check_icon(11.0, SUCCESS)))
                            .child(p.label()),
                    );
                }

                let now = Instant::now();
                let (prompt_title, prompt_desc, progress_frac, bumped) = match stage {
                    ProbeStage::AwaitMove { .. } => {
                        let (t, d) = probe.move_prompt();
                        (t, d, None, false)
                    }
                    ProbeStage::AwaitRelease {
                        settled_since,
                        bumped,
                        settle_duration,
                        ..
                    } => {
                        let frac = settled_since.map(|s| {
                            (now.saturating_duration_since(s).as_secs_f32()
                                / settle_duration.as_secs_f32())
                            .clamp(0.0, 1.0)
                        });
                        let (t, d) = if probe == DriftProbe::RestBaseline {
                            (
                                "Hands off the stick",
                                "Let the stick settle at rest before sampling begins.",
                            )
                        } else {
                            (
                                "Let go completely",
                                "Release the stick and keep your hands off while it settles.",
                            )
                        };
                        (t, d, frac, *bumped)
                    }
                    ProbeStage::MeasurePersistence {
                        started_at,
                        bumped,
                        ..
                    } => {
                        let frac = (now.saturating_duration_since(*started_at).as_secs_f32()
                            / probe.measure_duration().as_secs_f32())
                        .clamp(0.0, 1.0);
                        (
                            "Checking for persistent drift…",
                            "Hold still and don't touch the thumbstick.",
                            Some(frac),
                            *bumped,
                        )
                    }
                };

                let progress_bar = progress_frac.map(|frac| {
                    div()
                        .w_full()
                        .h(px(6.0))
                        .rounded_full()
                        .bg(color(WELL_BG))
                        .border_1()
                        .border_color(color(BORDER))
                        .overflow_hidden()
                        .child(
                            div()
                                .h_full()
                                .w(relative(frac))
                                .rounded_full()
                                .bg(color(if matches!(stage, ProbeStage::MeasurePersistence { .. }) {
                                    ACCENT
                                } else {
                                    SUCCESS
                                })),
                        )
                });

                let readouts = div()
                    .w_full()
                    .flex()
                    .gap_3()
                    .child(
                        div()
                            .flex_1()
                            .px_3()
                            .py_2()
                            .rounded(px(8.0))
                            .bg(color(WELL_BG))
                            .border_1()
                            .border_color(color(BORDER))
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(color(TEXT_MUTED))
                                    .child("Current deflection"),
                            )
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(color(TEXT))
                                    .child(format!("{cur_pct}%")),
                            ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .px_3()
                            .py_2()
                            .rounded(px(8.0))
                            .bg(color(WELL_BG))
                            .border_1()
                            .border_color(color(BORDER))
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(color(TEXT_MUTED))
                                    .child("Persistent peak"),
                            )
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(color(ACCENT))
                                    .child(format!("{peak_pct}%")),
                            ),
                    );

                let footer = div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .pt_2()
                    .child(subtle_button("auto-dz-cancel", "Cancel").on_click(cx.listener(
                        |this, _, _, cx| {
                            this.auto_deadzone = None;
                            this.set_status_notice("Auto deadzone cancelled", Some(NOTICE_TTL));
                            cx.notify();
                        },
                    )))
                    .child(subtle_button("auto-dz-skip", "Skip step").on_click(cx.listener(
                        |this, _, _, cx| {
                            let snap = this.selected_snapshot().copied().unwrap_or_default();
                            if let Some(st) = this.auto_deadzone.as_mut() {
                                let raw = match st.current_stick_side() {
                                    Some(StickSide::Right) => snap.raw_right_stick,
                                    _ => snap.raw_left_stick,
                                };
                                st.skip_current_step(raw, Instant::now());
                            }
                            cx.notify();
                        },
                    )));

                div()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .child(strip)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap_3()
                            .py_1()
                            .child(calibration_radar(
                                raw,
                                probe,
                                stage,
                                measured_peak,
                                current_rest_points.clone(),
                            ))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .items_center()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_size(px(16.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(color(TEXT))
                                            .child(prompt_title),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(13.0))
                                            .text_color(color(TEXT_SECONDARY))
                                            .child(prompt_desc),
                                    ),
                            ),
                    )
                    .children(progress_bar)
                    .when(bumped, |d| {
                        d.child(
                            div()
                                .px_3()
                                .py_2()
                                .rounded(px(8.0))
                                .bg(color(WARN_SURFACE))
                                .border_1()
                                .border_color(color(WARN_BORDER))
                                .text_size(px(13.0))
                                .text_color(color(WARN))
                                .child("Movement detected — keep hands off the stick"),
                        )
                    })
                    .child(readouts)
                    .child(footer)
            }
            AutoDeadzonePhase::Review => {
                let mut margin_tray = div()
                    .p_1()
                    .rounded(px(8.0))
                    .bg(color(WELL_BG))
                    .border_1()
                    .border_color(color(BORDER))
                    .flex()
                    .items_center()
                    .gap_1();
                for margin in SafetyMargin::ALL {
                    margin_tray = margin_tray.child(
                        segmented_button(
                            SharedString::from(format!("auto-dz-m-{}", margin.label())),
                            margin.label(),
                            state.margin == margin,
                        )
                        .flex_1()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(st) = this.auto_deadzone.as_mut() {
                                st.margin = margin;
                            }
                            cx.notify();
                        })),
                    );
                }

                let mut cards = div().flex().gap_3();
                for res in &state.results {
                    let current_tuning = match res.side {
                        StickSide::Left => profile.left_stick,
                        StickSide::Right => profile.right_stick,
                    };
                    let raw = match res.side {
                        StickSide::Left => snap.raw_left_stick,
                        StickSide::Right => snap.raw_right_stick,
                    };
                    let old_pct = (current_tuning.deadzone * 100.0).round() as u32;
                    let rec = recommended_deadzone(
                        res.peak_radial(),
                        res.peak_axial(),
                        current_tuning.shape,
                        state.margin,
                    );
                    let new_pct = (rec * 100.0).round() as u32;
                    let rest_pct = (res.baseline_radial * 100.0).round() as u32;
                    let post_pct = (res.post_move_peak_radial * 100.0).round() as u32;
                    let was_passthrough = current_tuning.shape == DeadzoneShape::Passthrough;

                    let mut proposed = current_tuning;
                    proposed.deadzone = rec;
                    if was_passthrough {
                        proposed.shape = DeadzoneShape::Radial;
                    }

                    let post_label = if res.post_move_peak_radial > 0.001
                        && res.worst_probe != DriftProbe::RestBaseline
                    {
                        format!("{post_pct}% ({})", res.worst_probe.label())
                    } else {
                        format!("{post_pct}%")
                    };

                    cards = cards.child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .p_4()
                            .rounded(px(10.0))
                            .bg(color(WELL_BG))
                            .border_1()
                            .border_color(color(BORDER))
                            .flex()
                            .flex_col()
                            .gap_3()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_size(px(14.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(color(TEXT))
                                            .child(res.side.label()),
                                    )
                                    .child(
                                        div()
                                            .px_2()
                                            .py_0p5()
                                            .rounded(px(6.0))
                                            .bg(color(SURFACE_ALT))
                                            .border_1()
                                            .border_color(color(BORDER_STRONG))
                                            .text_size(px(12.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(color(ACCENT))
                                            .child(format!("{old_pct}% → {new_pct}%")),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .items_center()
                                    .gap_1p5()
                                    .child(review_radar(raw, proposed, res.rest_points.clone()))
                                    .child(
                                        div()
                                            .text_size(px(12.0))
                                            .text_color(color(TEXT_MUTED))
                                            .child("Move & release to verify zero drift"),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_1p5()
                                    .pt_2()
                                    .border_t_1()
                                    .border_color(color(BORDER))
                                    .child(review_metric_row("At rest", format!("{rest_pct}%"), TEXT_SECONDARY))
                                    .child(review_metric_row("After movement", post_label, TEXT_SECONDARY))
                                    .child(review_metric_row("Recommended", format!("{new_pct}%"), ACCENT)),
                            )
                            .when(res.severe_drift, |d| {
                                d.child(
                                    div()
                                        .px_2p5()
                                        .py_1p5()
                                        .rounded(px(6.0))
                                        .bg(color(WARN_SURFACE))
                                        .border_1()
                                        .border_color(color(WARN_BORDER))
                                        .text_size(px(12.0))
                                        .text_color(color(WARN))
                                        .child(
                                            "Severe drift (>35%) detected. Clamped to the 35% max \
                                             — consider hardware cleaning or calibration.",
                                        ),
                                )
                            })
                            .when(was_passthrough, |d| {
                                d.child(status_info_pill(
                                    "Shape will switch from Passthrough to Radial so the deadzone \
                                     takes effect.",
                                ))
                            }),
                    );
                }

                let apply_label = if state.results.len() > 1 {
                    "Apply deadzones"
                } else {
                    "Apply deadzone"
                };

                let footer = div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .pt_2()
                    .child(subtle_button("auto-dz-cancel", "Cancel").on_click(cx.listener(
                        |this, _, _, cx| {
                            this.auto_deadzone = None;
                            cx.notify();
                        },
                    )))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(subtle_button("auto-dz-retest", "Retest").on_click(cx.listener(
                                |this, _, _, cx| {
                                    if let Some(st) = this.auto_deadzone.as_mut() {
                                        st.restart();
                                    }
                                    cx.notify();
                                },
                            )))
                            .child(primary_cobalt_button("auto-dz-apply", apply_label).on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.apply_auto_deadzone(cx);
                                }),
                            )),
                    );

                div()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1p5()
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(color(TEXT_MUTED))
                                    .child("Safety margin"),
                            )
                            .child(margin_tray),
                    )
                    .child(cards)
                    .child(footer)
            }
        };

        let modal_card = div()
            .id("auto-dz-card")
            .occlude()
            .w(px(card_w))
            .max_w(relative(0.92))
            .p_5()
            .rounded(px(12.0))
            .bg(color(SURFACE))
            .border_1()
            .border_color(color(BORDER_STRONG))
            .shadow(overlay_shadow())
            .flex()
            .flex_col()
            .gap_4()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(header)
            .child(body);

        Some(
            div()
                .id("auto-dz-backdrop")
                .absolute()
                .inset_0()
                .bg(color_alpha(0x000000, 0x99))
                .flex()
                .items_center()
                .justify_center()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.auto_deadzone = None;
                        cx.notify();
                    }),
                )
                .child(modal_card),
        )
    }
}

fn review_metric_row(label: &'static str, value: String, value_color: u32) -> Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .child(
            div()
                .text_size(px(12.0))
                .text_color(color(TEXT_MUTED))
                .child(label),
        )
        .child(
            div()
                .text_size(px(13.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(color(value_color))
                .child(value),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn advance(state: &mut AutoDeadzoneState, raw: [u8; 2], t: &mut Instant, dt_ms: u64, steps: u32) {
        for _ in 0..steps {
            *t += Duration::from_millis(dt_ms);
            state.tick(raw, *t);
        }
    }

    fn complete_probe_with_move(
        state: &mut AutoDeadzoneState,
        move_raw: [u8; 2],
        rest_raw: [u8; 2],
        t: &mut Instant,
    ) {
        // Push to trigger AwaitRelease
        *t += Duration::from_millis(20);
        state.tick(move_raw, *t);
        // Settle (400ms) + measure (900ms)
        advance(state, rest_raw, t, 50, 30);
    }

    #[test]
    fn healthy_centered_stick_recommends_minimum_buffer() {
        let mut t = Instant::now();
        let mut st = AutoDeadzoneState::new(AutoDeadzoneTarget::Left);
        st.start_testing([128, 128], t);

        // Baseline settle (400ms) + measure (1400ms)
        advance(&mut st, [128, 128], &mut t, 50, 40);
        // Directional probes
        complete_probe_with_move(&mut st, [128, 10], [128, 128], &mut t); // Up
        complete_probe_with_move(&mut st, [245, 128], [128, 128], &mut t); // Right
        complete_probe_with_move(&mut st, [128, 245], [128, 128], &mut t); // Down
        complete_probe_with_move(&mut st, [10, 128], [128, 128], &mut t); // Left
        // Full circle sweep (8 octants)
        for i in 0..8 {
            let a = (i as f32) * FRAC_PI_4;
            let rx = (128.0 + a.cos() * 110.0) as u8;
            let ry = (128.0 + a.sin() * 110.0) as u8;
            t += Duration::from_millis(20);
            st.tick([rx, ry], t);
        }
        advance(&mut st, [128, 128], &mut t, 50, 30);

        assert!(matches!(st.phase, AutoDeadzonePhase::Review));
        assert_eq!(st.results.len(), 1);
        let res = &st.results[0];
        assert!(!res.severe_drift);
        assert!(res.peak_radial() < 0.01);
        let rec = recommended_deadzone(
            res.peak_radial(),
            res.peak_axial(),
            DeadzoneShape::Radial,
            SafetyMargin::Balanced,
        );
        assert!((rec - 0.02).abs() < 1e-4, "expected 2%, got {rec}");
    }

    #[test]
    fn baseline_resting_drift_is_detected() {
        let mut t = Instant::now();
        let mut st = AutoDeadzoneState::new(AutoDeadzoneTarget::Right);
        // ~10% X drift (141 - 128 = 13 -> 13/127.5 ≈ 0.102)
        let drift = [141, 128];
        st.start_testing(drift, t);
        advance(&mut st, drift, &mut t, 50, 40);
        for mv in [[128, 10], [245, 128], [128, 245], [10, 128]] {
            complete_probe_with_move(&mut st, mv, drift, &mut t);
        }
        for i in 0..8 {
            let a = (i as f32) * FRAC_PI_4;
            t += Duration::from_millis(20);
            st.tick([(128.0 + a.cos() * 110.0) as u8, (128.0 + a.sin() * 110.0) as u8], t);
        }
        advance(&mut st, drift, &mut t, 50, 30);

        let res = &st.results[0];
        assert!(res.baseline_radial > 0.09 && res.baseline_radial < 0.12);
        let rec = recommended_deadzone(
            res.peak_radial(),
            res.peak_axial(),
            DeadzoneShape::Radial,
            SafetyMargin::Balanced,
        );
        assert!(rec >= 0.12 && rec <= 0.14, "expected ~13%, got {rec}");
    }

    #[test]
    fn post_movement_persistent_drift_is_captured_with_worst_probe() {
        let mut t = Instant::now();
        let mut st = AutoDeadzoneState::new(AutoDeadzoneTarget::Left);
        st.start_testing([128, 128], t);
        advance(&mut st, [128, 128], &mut t, 50, 40);
        complete_probe_with_move(&mut st, [128, 10], [128, 128], &mut t); // Up
        complete_probe_with_move(&mut st, [245, 128], [128, 128], &mut t); // Right
        complete_probe_with_move(&mut st, [128, 245], [128, 128], &mut t); // Down
        // After pushing Left, stick stays stuck at ~11.8% left (113)
        complete_probe_with_move(&mut st, [10, 128], [113, 128], &mut t); // Left
        // Circle settles cleanly
        for i in 0..8 {
            let a = (i as f32) * FRAC_PI_4;
            t += Duration::from_millis(20);
            st.tick([(128.0 + a.cos() * 110.0) as u8, (128.0 + a.sin() * 110.0) as u8], t);
        }
        advance(&mut st, [128, 128], &mut t, 50, 30);

        let res = &st.results[0];
        assert_eq!(res.worst_probe, DriftProbe::PushLeft);
        assert!(res.baseline_radial < 0.01);
        assert!(res.post_move_peak_radial > 0.10);
    }

    #[test]
    fn snapback_overshoot_before_settle_is_ignored() {
        let mut t = Instant::now();
        let mut st = AutoDeadzoneState::new(AutoDeadzoneTarget::Left);
        st.start_testing([128, 128], t);
        advance(&mut st, [128, 128], &mut t, 50, 40);

        // Push up, then brief snapback bounce right after release before settling at center
        t += Duration::from_millis(20);
        st.tick([128, 10], t);
        for bounce in [[128, 165], [128, 112], [128, 148], [128, 120], [128, 134]] {
            t += Duration::from_millis(30);
            st.tick(bounce, t);
        }
        // Now settle cleanly at center
        advance(&mut st, [128, 128], &mut t, 50, 30);

        let AutoDeadzonePhase::Testing {
            post_move_peak_radial,
            probe_idx,
            ..
        } = &st.phase
        else {
            panic!("expected Testing phase");
        };
        assert_eq!(*probe_idx, 2); // moved on to PushRight
        assert!(*post_move_peak_radial < 0.01, "snapback inflated drift: {post_move_peak_radial}");
    }

    #[test]
    fn accidental_bump_during_measure_restarts_settle_with_flag() {
        let mut t = Instant::now();
        let mut st = AutoDeadzoneState::new(AutoDeadzoneTarget::Left);
        st.start_testing([128, 128], t);
        // Complete settle into MeasurePersistence
        advance(&mut st, [128, 128], &mut t, 50, 10);
        assert!(matches!(
            st.phase,
            AutoDeadzonePhase::Testing {
                stage: ProbeStage::MeasurePersistence { .. },
                ..
            }
        ));

        // Bump past BUMP_RADIUS
        t += Duration::from_millis(50);
        st.tick([240, 128], t);
        match &st.phase {
            AutoDeadzonePhase::Testing {
                stage: ProbeStage::AwaitRelease { bumped, .. },
                ..
            } => assert!(*bumped),
            other => panic!("expected AwaitRelease with bumped=true, got {other:?}"),
        }
    }

    #[test]
    fn full_circle_completes_with_seven_octants() {
        let mut t = Instant::now();
        let mut st = AutoDeadzoneState::new(AutoDeadzoneTarget::Left);
        st.start_testing([128, 128], t);
        // Skip Rest, Up, Right, Down, Left -> land on FullCircle (idx 5)
        for _ in 0..5 {
            st.skip_current_step([128, 128], t);
        }
        // Hit 7 of 8 octants
        for i in 0..7 {
            let a = (i as f32) * FRAC_PI_4;
            t += Duration::from_millis(20);
            st.tick([(128.0 + a.cos() * 110.0) as u8, (128.0 + a.sin() * 110.0) as u8], t);
        }
        assert!(matches!(
            st.phase,
            AutoDeadzonePhase::Testing {
                probe_idx: 5,
                stage: ProbeStage::AwaitRelease { .. },
                ..
            }
        ));
    }

    #[test]
    fn severe_drift_clamps_to_max_and_flags_warning() {
        let mut t = Instant::now();
        let mut st = AutoDeadzoneState::new(AutoDeadzoneTarget::Left);
        let severe = [190, 128]; // ~48.6% drift
        st.start_testing(severe, t);
        advance(&mut st, severe, &mut t, 50, 40);
        for _ in 0..5 {
            st.skip_current_step(severe, t);
        }
        let res = &st.results[0];
        assert!(res.severe_drift);
        let rec = recommended_deadzone(
            res.peak_radial(),
            res.peak_axial(),
            DeadzoneShape::Radial,
            SafetyMargin::Balanced,
        );
        assert!((rec - MAX_STICK_DZ).abs() < 1e-4);
    }

    #[test]
    fn shape_and_margin_recommendations() {
        // Diagonal drift: radial = sqrt(0.06^2 + 0.08^2) = 0.10, axial = 0.08
        let radial_tight = recommended_deadzone(0.10, 0.08, DeadzoneShape::Radial, SafetyMargin::Tight);
        let radial_bal = recommended_deadzone(0.10, 0.08, DeadzoneShape::Radial, SafetyMargin::Balanced);
        let radial_safe = recommended_deadzone(0.10, 0.08, DeadzoneShape::Radial, SafetyMargin::Safe);
        let axial_bal = recommended_deadzone(0.10, 0.08, DeadzoneShape::Axial, SafetyMargin::Balanced);
        let pass_bal = recommended_deadzone(0.10, 0.08, DeadzoneShape::Passthrough, SafetyMargin::Balanced);

        assert!((radial_tight - 0.11).abs() < 1e-4);
        assert!((radial_bal - 0.12).abs() < 1e-4);
        assert!((radial_safe - 0.14).abs() < 1e-4);
        assert!((axial_bal - 0.10).abs() < 1e-4);
        assert!((pass_bal - 0.12).abs() < 1e-4);
    }

    #[test]
    fn both_sticks_sequence_advances_left_then_right_then_review() {
        let t = Instant::now();
        let mut st = AutoDeadzoneState::new(AutoDeadzoneTarget::Both);
        st.start_testing([128, 128], t);
        assert_eq!(st.current_stick_side(), Some(StickSide::Left));

        for _ in 0..6 {
            st.skip_current_step([128, 128], t);
        }
        assert_eq!(st.results.len(), 1);
        assert_eq!(st.results[0].side, StickSide::Left);
        assert_eq!(st.current_stick_side(), Some(StickSide::Right));

        for _ in 0..6 {
            st.skip_current_step([128, 128], t);
        }
        assert_eq!(st.results.len(), 2);
        assert_eq!(st.results[1].side, StickSide::Right);
        assert!(matches!(st.phase, AutoDeadzonePhase::Review));
    }
}
