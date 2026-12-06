//! DualSense IMU orientation fusion.
//!
//! Runs on the controller session thread once per input report (250–1000 Hz) using the
//! controller's own sensor timestamp for `dt`, so the integration sees every gyro sample
//! instead of the ~30–60 Hz the UI polls at. The result is published in
//! [`TelemetrySnapshot::orientation`](super::telemetry::TelemetrySnapshot) for the UI.
//!
//! # Frames
//!
//! The DualSense IMU reports in a right-handed frame (the same convention SDL uses for game
//! controller sensors, and the one `processing::compute_gyro_delta` relies on):
//!
//! * `+X` — toward the right grip
//! * `+Y` — up, out of the face (touchpad / buttons side)
//! * `+Z` — toward the player (out of the back, where the grips point)
//!
//! Gyro `[0]` is pitch about X (positive = nose/lightbar end rotates up), `[1]` is yaw about
//! Y (positive = turns left, counter-clockwise seen from above) and `[2]` is roll about Z
//! (positive = right grip rises). The accelerometer measures specific force, so a controller
//! lying face-up at rest reads about `(0, +1, 0)` g.
//!
//! The world frame has the same axes as the body frame when the controller lies flat with
//! its triggers pointing away from the player, so `Quat::IDENTITY` is "flat, facing forward".
//! Quaternions here rotate body vectors into the world frame.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use crate::protocol::ImuCalibration;
use crate::protocol::constants::{DS_ACC_RES_PER_G, DS_GYRO_RES_PER_DEG_S};

/// World "up" (and the accelerometer reading of a level controller at rest).
pub const WORLD_UP: [f32; 3] = [0.0, 1.0, 0.0];

/// Normal Mahony proportional gain (rad/s per unit gravity error): pitch/roll settle in ~1 s.
const KP_NORMAL: f32 = 1.2;
/// Gain used right after start / recenter so the attitude snaps to gravity quickly.
const KP_SETTLE: f32 = 8.0;
const SETTLE_SECS: f32 = 0.6;
/// Accelerometer readings further than this from 1 g are not trusted for leveling.
const ACCEL_TRUST_WINDOW_G: f32 = 0.3;

/// Stationary detection thresholds for the gyro-bias tracker.
const STILL_GYRO_DPS: f32 = 4.0;
const STILL_ACCEL_DEV_G: f32 = 0.05;
const STILL_ACCEL_JITTER_G: f32 = 0.02;
const STILL_MIN_SECS: f32 = 0.6;
const BIAS_TAU_SECS: f32 = 1.5;
const BIAS_LIMIT_DPS: f32 = 6.0;

/// Longest gap integrated in one step; longer stalls (BT dropouts) are clamped.
const MAX_DT_SECS: f32 = 0.1;
/// DualSense sensor timestamp ticks per second (0.33 µs units, like hid-playstation).
const SENSOR_TICKS_PER_SEC: f32 = 3_000_000.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Quat {
    pub w: f32,
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

impl Default for Quat {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Quat {
    pub const IDENTITY: Self = Self {
        w: 1.0,
        x: 0.0,
        y: 0.0,
        z: 0.0,
    };

    #[inline]
    pub const fn from_array(a: [f32; 4]) -> Self {
        Self {
            w: a[0],
            x: a[1],
            y: a[2],
            z: a[3],
        }
    }

    #[inline]
    pub const fn to_array(self) -> [f32; 4] {
        [self.w, self.x, self.y, self.z]
    }

    pub fn from_axis_angle(axis: [f32; 3], angle_rad: f32) -> Self {
        let n = norm(axis);
        if n < 1e-12 {
            return Self::IDENTITY;
        }
        let (s, c) = (angle_rad * 0.5).sin_cos();
        let k = s / n;
        Self {
            w: c,
            x: axis[0] * k,
            y: axis[1] * k,
            z: axis[2] * k,
        }
    }

    /// Rotation by the rotation vector `r` (axis × angle, radians).
    pub fn from_rotation_vector(r: [f32; 3]) -> Self {
        let angle = norm(r);
        if angle < 1e-9 {
            return Self {
                w: 1.0,
                x: r[0] * 0.5,
                y: r[1] * 0.5,
                z: r[2] * 0.5,
            }
            .normalized();
        }
        Self::from_axis_angle(r, angle)
    }

    /// `yaw` about world Y, then `pitch` about the (yawed) X, then `roll` about the body Z
    /// (intrinsic Y-X-Z). Angles in radians, signs follow the right-hand rule like the gyro.
    pub fn from_ypr(yaw: f32, pitch: f32, roll: f32) -> Self {
        Self::from_axis_angle([0.0, 1.0, 0.0], yaw)
            .mul(Self::from_axis_angle([1.0, 0.0, 0.0], pitch))
            .mul(Self::from_axis_angle([0.0, 0.0, 1.0], roll))
    }

    /// Inverse of [`Quat::from_ypr`]: `(yaw, pitch, roll)` in radians.
    pub fn to_ypr(self) -> (f32, f32, f32) {
        let m = self.to_matrix();
        let pitch = (-m[1][2]).clamp(-1.0, 1.0).asin();
        let yaw = m[0][2].atan2(m[2][2]);
        let roll = m[1][0].atan2(m[1][1]);
        (yaw, pitch, roll)
    }

    #[inline]
    pub fn mul(self, o: Self) -> Self {
        Self {
            w: self.w * o.w - self.x * o.x - self.y * o.y - self.z * o.z,
            x: self.w * o.x + self.x * o.w + self.y * o.z - self.z * o.y,
            y: self.w * o.y - self.x * o.z + self.y * o.w + self.z * o.x,
            z: self.w * o.z + self.x * o.y - self.y * o.x + self.z * o.w,
        }
    }

    #[inline]
    pub fn conj(self) -> Self {
        Self {
            w: self.w,
            x: -self.x,
            y: -self.y,
            z: -self.z,
        }
    }

    #[inline]
    pub fn normalized(self) -> Self {
        let n = (self.w * self.w + self.x * self.x + self.y * self.y + self.z * self.z).sqrt();
        if !(n > 1e-12) || !n.is_finite() {
            return Self::IDENTITY;
        }
        Self {
            w: self.w / n,
            x: self.x / n,
            y: self.y / n,
            z: self.z / n,
        }
    }

    /// Rotates `v` by this quaternion (body → world for orientation quaternions).
    #[inline]
    pub fn rotate(self, v: [f32; 3]) -> [f32; 3] {
        // v' = v + 2w(q×v) + 2 q×(q×v)
        let q = [self.x, self.y, self.z];
        let t = scale(cross(q, v), 2.0);
        add(add(v, scale(t, self.w)), cross(q, t))
    }

    /// Row-major rotation matrix `R` with `world = R · body`.
    pub fn to_matrix(self) -> [[f32; 3]; 3] {
        let Self { w, x, y, z } = self;
        [
            [
                1.0 - 2.0 * (y * y + z * z),
                2.0 * (x * y - w * z),
                2.0 * (x * z + w * y),
            ],
            [
                2.0 * (x * y + w * z),
                1.0 - 2.0 * (x * x + z * z),
                2.0 * (y * z - w * x),
            ],
            [
                2.0 * (x * z - w * y),
                2.0 * (y * z + w * x),
                1.0 - 2.0 * (x * x + y * y),
            ],
        ]
    }
}

#[inline]
fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

#[inline]
fn add(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

#[inline]
fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

#[inline]
fn scale(a: [f32; 3], k: f32) -> [f32; 3] {
    [a[0] * k, a[1] * k, a[2] * k]
}

#[inline]
fn norm(a: [f32; 3]) -> f32 {
    (a[0] * a[0] + a[1] * a[1] + a[2] * a[2]).sqrt()
}

/// Calibrated gyro (sensor units) → deg/s.
#[inline]
pub fn gyro_dps(calibrated_gyro: [i32; 3]) -> [f32; 3] {
    let k = 1.0 / DS_GYRO_RES_PER_DEG_S as f32;
    [
        calibrated_gyro[0] as f32 * k,
        calibrated_gyro[1] as f32 * k,
        calibrated_gyro[2] as f32 * k,
    ]
}

/// Raw accelerometer → calibrated g using the controller's factory calibration.
#[inline]
pub fn accel_g(cal: &ImuCalibration, raw_accel: [i16; 3]) -> [f32; 3] {
    let k = 1.0 / DS_ACC_RES_PER_G as f32;
    [
        cal.accel[0].apply(raw_accel[0]) as f32 * k,
        cal.accel[1].apply(raw_accel[1]) as f32 * k,
        cal.accel[2].apply(raw_accel[2]) as f32 * k,
    ]
}

/// Pitch and roll (radians, yaw = 0) of a controller at rest whose accelerometer reads `a`.
/// Returns `None` when the reading is too far from 1 g to be a gravity measurement.
pub fn level_from_accel(a: [f32; 3]) -> Option<(f32, f32)> {
    let n = norm(a);
    if !(0.5..=1.5).contains(&n) {
        return None;
    }
    let a = scale(a, 1.0 / n);
    // For R = Ry·Rx(pitch)·Rz(roll), world-up in body = (cosP·sinR, cosP·cosR, −sinP).
    let pitch = (-a[2]).clamp(-1.0, 1.0).asin();
    let roll = a[0].atan2(a[1]);
    Some((pitch, roll))
}

/// Turns consecutive sensor timestamps into integration steps (seconds).
#[derive(Debug, Default, Clone, Copy)]
pub struct ImuClock {
    last_ts: Option<u32>,
    last_wall: Option<Instant>,
}

impl ImuClock {
    /// Seconds since the previous report. Prefers the controller's sensor clock (immune to
    /// OS/USB delivery jitter); falls back to wall time if the timestamp is stuck or jumps.
    pub fn step(&mut self, sensor_ts: u32, now: Instant) -> f32 {
        let wall_dt = self
            .last_wall
            .map(|t| now.saturating_duration_since(t).as_secs_f32());
        let ts_dt = self
            .last_ts
            .map(|t| sensor_ts.wrapping_sub(t) as f32 / SENSOR_TICKS_PER_SEC);
        self.last_ts = Some(sensor_ts);
        self.last_wall = Some(now);
        match (ts_dt, wall_dt) {
            (Some(dt), _) if dt > 0.0 && dt <= MAX_DT_SECS => dt,
            (_, Some(dt)) => dt.min(MAX_DT_SECS),
            _ => 0.0,
        }
    }
}

/// Mahony complementary filter with gravity leveling and stationary gyro-bias tracking.
///
/// Gravity keeps pitch/roll anchored; yaw has no absolute reference and is only as good as
/// the gyro bias estimate, which is refined whenever the controller rests still.
#[derive(Debug, Clone, Copy)]
pub struct OrientationFilter {
    q: Quat,
    bias_dps: [f32; 3],
    accel_lp: [f32; 3],
    still_secs: f32,
    settle_secs: f32,
    initialized: bool,
}

impl Default for OrientationFilter {
    fn default() -> Self {
        Self::new()
    }
}

impl OrientationFilter {
    pub const fn new() -> Self {
        Self {
            q: Quat::IDENTITY,
            bias_dps: [0.0; 3],
            accel_lp: WORLD_UP,
            still_secs: 0.0,
            settle_secs: 0.0,
            initialized: false,
        }
    }

    #[inline]
    pub fn quat(&self) -> Quat {
        self.q
    }

    #[cfg(test)]
    pub fn bias_dps(&self) -> [f32; 3] {
        self.bias_dps
    }

    /// Zeroes yaw and re-levels pitch/roll from the current gravity reading.
    pub fn recenter(&mut self, accel_g: [f32; 3]) {
        let (_, mut pitch, mut roll) = self.q.to_ypr();
        if let Some((p, r)) = level_from_accel(accel_g) {
            pitch = p;
            roll = r;
        }
        self.q = Quat::from_ypr(0.0, pitch, roll);
        self.settle_secs = SETTLE_SECS;
        self.initialized = true;
    }

    /// Integrates one IMU sample. `gyro_dps` / `accel_g` are calibrated body-frame readings.
    pub fn update(&mut self, gyro_dps: [f32; 3], accel_g: [f32; 3], dt: f32) {
        if !dt.is_finite() || dt <= 0.0 {
            return;
        }
        let dt = dt.min(MAX_DT_SECS);
        if !self.initialized {
            self.recenter(accel_g);
            self.accel_lp = accel_g;
        }

        let a_norm = norm(accel_g);
        let accel_dev = (a_norm - 1.0).abs();

        // Stationary gyro-bias tracking: while resting, the gyro only measures its own bias.
        let jitter = norm(sub(accel_g, self.accel_lp));
        let lp_k = 1.0 - (-dt / 0.1).exp();
        self.accel_lp = add(self.accel_lp, scale(sub(accel_g, self.accel_lp), lp_k));
        let unbiased = sub(gyro_dps, self.bias_dps);
        let still = unbiased.iter().all(|w| w.abs() < STILL_GYRO_DPS)
            && accel_dev < STILL_ACCEL_DEV_G
            && jitter < STILL_ACCEL_JITTER_G;
        if still {
            self.still_secs += dt;
            if self.still_secs >= STILL_MIN_SECS {
                let k = (dt / BIAS_TAU_SECS).min(1.0);
                for i in 0..3 {
                    self.bias_dps[i] = (self.bias_dps[i] + (gyro_dps[i] - self.bias_dps[i]) * k)
                        .clamp(-BIAS_LIMIT_DPS, BIAS_LIMIT_DPS);
                }
            }
        } else {
            self.still_secs = 0.0;
        }

        let mut omega = scale(sub(gyro_dps, self.bias_dps), std::f32::consts::PI / 180.0);

        if accel_dev < ACCEL_TRUST_WINDOW_G {
            let trust = 1.0 - accel_dev / ACCEL_TRUST_WINDOW_G;
            let measured_up = scale(accel_g, 1.0 / a_norm);
            let estimated_up = self.q.conj().rotate(WORLD_UP);
            let err = cross(measured_up, estimated_up);
            let kp = if self.settle_secs > 0.0 {
                KP_SETTLE
            } else {
                KP_NORMAL
            };
            omega = add(omega, scale(err, kp * trust));
        }
        self.settle_secs = (self.settle_secs - dt).max(0.0);

        self.q = self
            .q
            .mul(Quat::from_rotation_vector(scale(omega, dt)))
            .normalized();
    }
}

/// Packed `(generation << 48) | session_id` of the latest UI recenter request.
static RECENTER_REQUEST: AtomicU64 = AtomicU64::new(0);
const SESSION_MASK: u64 = (1 << 48) - 1;

/// Asks the session with `session_id` to zero yaw and re-level its orientation estimate.
pub fn request_recenter(session_id: u64) {
    let mut cur = RECENTER_REQUEST.load(Ordering::Acquire);
    loop {
        let generation = ((cur >> 48) + 1) & 0xFFFF;
        let next = (generation << 48) | (session_id & SESSION_MASK);
        match RECENTER_REQUEST.compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Acquire)
        {
            Ok(_) => break,
            Err(actual) => cur = actual,
        }
    }
}

/// Per-session observer of [`request_recenter`] calls (one relaxed load per report).
#[derive(Debug, Clone, Copy)]
pub struct RecenterWatch {
    seen: u64,
}

impl Default for RecenterWatch {
    fn default() -> Self {
        Self::new()
    }
}

impl RecenterWatch {
    pub fn new() -> Self {
        Self {
            seen: RECENTER_REQUEST.load(Ordering::Acquire),
        }
    }

    /// `true` once for each new recenter request addressed to `session_id`.
    #[inline]
    pub fn poll(&mut self, session_id: u64) -> bool {
        let cur = RECENTER_REQUEST.load(Ordering::Acquire);
        if cur == self.seen {
            return false;
        }
        self.seen = cur;
        cur & SESSION_MASK == session_id & SESSION_MASK
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    const DEG: f32 = std::f32::consts::PI / 180.0;
    const FORWARD: [f32; 3] = [0.0, 0.0, -1.0];
    const RIGHT: [f32; 3] = [1.0, 0.0, 0.0];

    fn approx(a: f32, b: f32, tol: f32) -> bool {
        (a - b).abs() <= tol
    }

    fn run(f: &mut OrientationFilter, gyro: [f32; 3], accel: [f32; 3], secs: f32, hz: f32) {
        let dt = 1.0 / hz;
        for _ in 0..(secs * hz).round() as usize {
            f.update(gyro, accel, dt);
        }
    }

    /// Gyro-only filter (no gravity correction) starting level.
    fn gyro_only() -> OrientationFilter {
        let mut f = OrientationFilter::new();
        f.recenter(WORLD_UP);
        f
    }

    #[test]
    fn quaternion_basics() {
        let q = Quat::from_axis_angle([0.0, 1.0, 0.0], 90.0 * DEG);
        let v = q.rotate([1.0, 0.0, 0.0]);
        // +90° about up turns +X (right) into −Z (forward).
        assert!(approx(v[0], 0.0, 1e-5) && approx(v[2], -1.0, 1e-5), "{v:?}");
        let id = q.mul(q.conj());
        assert!(approx(id.w, 1.0, 1e-6));
        let m = q.to_matrix();
        let mv = [
            m[0][0] * 1.0 + m[0][1] * 2.0 + m[0][2] * 3.0,
            m[1][0] * 1.0 + m[1][1] * 2.0 + m[1][2] * 3.0,
            m[2][0] * 1.0 + m[2][1] * 2.0 + m[2][2] * 3.0,
        ];
        let rv = q.rotate([1.0, 2.0, 3.0]);
        for i in 0..3 {
            assert!(approx(mv[i], rv[i], 1e-5));
        }
    }

    #[test]
    fn ypr_round_trip() {
        for &(y, p, r) in &[
            (0.0, 0.0, 0.0),
            (30.0, 10.0, -20.0),
            (-120.0, -45.0, 60.0),
            (170.0, 80.0, -170.0),
        ] {
            let q = Quat::from_ypr(y * DEG, p * DEG, r * DEG);
            let (y2, p2, r2) = q.to_ypr();
            assert!(approx(y2, y * DEG, 1e-3), "yaw {y} -> {}", y2 / DEG);
            assert!(approx(p2, p * DEG, 1e-3), "pitch {p} -> {}", p2 / DEG);
            assert!(approx(r2, r * DEG, 1e-3), "roll {r} -> {}", r2 / DEG);
        }
    }

    #[test]
    fn gyro_integration_matches_rate_times_time() {
        let mut f = gyro_only();
        // 90 °/s of yaw for 1 s at 250 Hz, accel invalid (free fall) → pure integration.
        run(&mut f, [0.0, 90.0, 0.0], [0.0; 3], 1.0, 250.0);
        let (yaw, pitch, roll) = f.quat().to_ypr();
        assert!(approx(yaw, 90.0 * DEG, 0.2 * DEG), "yaw {}", yaw / DEG);
        assert!(approx(pitch, 0.0, 1e-3) && approx(roll, 0.0, 1e-3));
    }

    #[test]
    fn positive_pitch_rate_raises_the_nose() {
        let mut f = gyro_only();
        run(&mut f, [60.0, 0.0, 0.0], [0.0; 3], 0.5, 500.0);
        let fwd = f.quat().rotate(FORWARD);
        assert!(approx(fwd[1], (30.0 * DEG).sin(), 1e-3), "{fwd:?}");
        let (_, pitch, _) = f.quat().to_ypr();
        assert!(approx(pitch, 30.0 * DEG, 0.1 * DEG));
    }

    #[test]
    fn positive_yaw_rate_turns_left() {
        let mut f = gyro_only();
        run(&mut f, [0.0, 45.0, 0.0], [0.0; 3], 1.0, 250.0);
        let fwd = f.quat().rotate(FORWARD);
        assert!(fwd[0] < -0.6 && approx(fwd[1], 0.0, 1e-4), "{fwd:?}");
    }

    #[test]
    fn positive_roll_rate_raises_right_grip() {
        let mut f = gyro_only();
        run(&mut f, [0.0, 0.0, 30.0], [0.0; 3], 1.0, 250.0);
        let right = f.quat().rotate(RIGHT);
        assert!(approx(right[1], 0.5, 1e-3), "{right:?}");
    }

    #[test]
    fn accel_levels_pitch_and_roll() {
        // Face up: gravity reaction along +Y.
        assert_eq!(level_from_accel([0.0, 1.0, 0.0]), Some((0.0, 0.0)));
        // Nose up 30°: world-up seen from the body tilts toward +Z (the player).
        let (p, r) = level_from_accel([0.0, (30.0 * DEG).cos(), -(30.0 * DEG).sin()]).unwrap();
        assert!(approx(p, 30.0 * DEG, 1e-4) && approx(r, 0.0, 1e-4));
        // Right grip up 20°: world-up seen from the body leans toward +X.
        let (p, r) = level_from_accel([(20.0 * DEG).sin(), (20.0 * DEG).cos(), 0.0]).unwrap();
        assert!(approx(p, 0.0, 1e-4) && approx(r, 20.0 * DEG, 1e-4));
        assert_eq!(level_from_accel([0.0, 0.1, 0.0]), None);

        // A filter initialized from that reading shows the right grip raised.
        let mut f = OrientationFilter::new();
        f.update(
            [0.0; 3],
            [(20.0 * DEG).sin(), (20.0 * DEG).cos(), 0.0],
            0.004,
        );
        assert!(f.quat().rotate(RIGHT)[1] > 0.33);
    }

    #[test]
    fn gravity_correction_converges_from_wrong_attitude() {
        let mut f = OrientationFilter::new();
        f.recenter(WORLD_UP);
        run(&mut f, [0.0; 3], WORLD_UP, 1.0, 250.0); // finish settling
        // Controller actually rolled 25° (right grip up) but the estimate says level.
        let a = [(25.0 * DEG).sin(), (25.0 * DEG).cos(), 0.0];
        run(&mut f, [0.0; 3], a, 6.0, 250.0);
        let (_, pitch, roll) = f.quat().to_ypr();
        assert!(approx(roll, 25.0 * DEG, 0.5 * DEG), "roll {}", roll / DEG);
        assert!(approx(pitch, 0.0, 0.5 * DEG));
        // The gravity estimate now agrees with the measurement.
        let est_up = f.quat().conj().rotate(WORLD_UP);
        assert!(approx(est_up[0], a[0], 0.01) && approx(est_up[1], a[1], 0.01));
    }

    #[test]
    fn recenter_zeroes_yaw_and_relevels() {
        let mut f = gyro_only();
        run(&mut f, [0.0, 50.0, 0.0], [0.0; 3], 1.0, 250.0);
        assert!(f.quat().to_ypr().0 > 40.0 * DEG);
        let tilted = [0.0, (15.0 * DEG).cos(), -(15.0 * DEG).sin()];
        f.recenter(tilted);
        let (yaw, pitch, roll) = f.quat().to_ypr();
        assert!(approx(yaw, 0.0, 1e-4));
        assert!(approx(pitch, 15.0 * DEG, 1e-3) && approx(roll, 0.0, 1e-3));
    }

    #[test]
    fn stationary_bias_is_learned_and_stops_yaw_drift() {
        let mut f = OrientationFilter::new();
        let bias = [0.8, -1.2, 0.5];
        run(&mut f, bias, WORLD_UP, 12.0, 250.0);
        let b = f.bias_dps();
        for i in 0..3 {
            assert!(approx(b[i], bias[i], 0.05), "bias {b:?}");
        }
        let yaw_before = f.quat().to_ypr().0;
        run(&mut f, bias, WORLD_UP, 10.0, 250.0);
        let drift = (f.quat().to_ypr().0 - yaw_before).abs() / DEG;
        assert!(drift < 0.5, "yaw drifted {drift}°");
    }

    #[test]
    fn motion_is_not_absorbed_as_bias() {
        let mut f = OrientationFilter::new();
        run(&mut f, [0.0, 30.0, 0.0], WORLD_UP, 3.0, 250.0);
        assert_eq!(f.bias_dps(), [0.0; 3]);
    }

    #[test]
    fn clock_prefers_sensor_timestamps_and_handles_wrap() {
        let mut c = ImuClock::default();
        let t0 = Instant::now();
        assert_eq!(c.step(u32::MAX - 5_999, t0), 0.0);
        // 12 000 ticks = 4 ms across the u32 wrap, even if the OS delivered it late.
        let dt = c.step(6_000, t0 + Duration::from_millis(9));
        assert!(approx(dt, 0.004, 1e-6), "{dt}");
        // Stuck timestamp (e.g. a virtual device) → wall clock.
        let dt = c.step(6_000, t0 + Duration::from_millis(13));
        assert!(approx(dt, 0.004, 1e-4), "{dt}");
        // Long stall is clamped.
        let dt = c.step(6_000, t0 + Duration::from_secs(5));
        assert!(approx(dt, MAX_DT_SECS, 1e-6));
    }

    #[test]
    fn recenter_requests_are_per_session() {
        let mut a = RecenterWatch::new();
        let mut b = RecenterWatch::new();
        request_recenter(7);
        assert!(a.poll(7));
        assert!(!a.poll(7), "one-shot");
        assert!(!b.poll(8));
        request_recenter(8);
        assert!(b.poll(8));
    }
}
