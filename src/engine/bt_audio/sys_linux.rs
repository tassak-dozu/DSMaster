//! Linux audio plumbing for the Bluetooth audio worker.
//!
//! * [`LoopbackCapture`] records the default output device's monitor (what the PC is playing)
//!   as 48 kHz stereo `f32` by spawning PulseAudio's `parec` (served by `pipewire-pulse` on
//!   PipeWire systems), falling back to PipeWire's native `pw-record`. Spawning a helper keeps
//!   DSMaster free of a hard link-time dependency on libpulse/libpipewire.
//! * [`HighResTimer`] is a relative `clock_nanosleep` with 1 µs timer slack.
//! * [`WakeEvent`] is an auto-reset event built on a mutex + condvar.
//! * [`AudioThreadInit`] best-effort raises the worker's scheduling priority.

use std::io::{ErrorKind, Read};
use std::os::fd::AsRawFd;
#[cfg(test)]
use std::path::Path;
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use parking_lot::{Condvar, Mutex};

use super::{StereoRing, TARGET_RATE};

const CAPTURE_CHANNELS: usize = 2;
const BYTES_PER_FRAME: usize = CAPTURE_CHANNELS * 4;

/// PulseAudio name of the default output device's monitor source.
const DEFAULT_MONITOR: &str = "@DEFAULT_MONITOR@";
/// Requested capture latency; the worker drains the pipe every ~10.7 ms tick.
const CAPTURE_LATENCY_MS: u32 = 10;
/// How long a freshly spawned helper is watched for an immediate failure.
const STARTUP_GRACE: Duration = Duration::from_millis(30);

/// Hand-off slot between [`LoopbackCapture`] and its helper-starter thread. All transitions
/// happen under the mutex, so a helper is always owned (and eventually killed) by exactly one
/// side, even when the capture is dropped while the helper is still starting.
enum StartSlot {
    Pending,
    Ready(Child, ChildStdout),
    Failed(String),
    /// The capture was dropped; the starter must kill whatever it spawned.
    Cancelled,
}

type SharedSlot = Arc<Mutex<StartSlot>>;

enum Stream {
    Starting(SharedSlot),
    Running { child: Child, stdout: ChildStdout },
}

pub(super) struct LoopbackCapture {
    stream: Stream,
    pub(super) src_rate: u32,
    pub(super) channels: usize,
    buf: Vec<u8>,
    pending: Vec<u8>,
}

/// Command lines for the capture helpers, in order of preference. `device` is a PulseAudio
/// source name; [`DEFAULT_MONITOR`] means "monitor of the default sink".
fn helper_commands(device: &str) -> [(&'static str, Vec<String>); 2] {
    // pw-record: capture the default sink's monitor, or the named sink's monitor.
    let sink_target = device.strip_suffix(".monitor");
    let mut pw_props = String::from("{ stream.capture.sink = true ");
    pw_props.push_str("node.name = dsmaster-loopback node.description = \"DSMaster loopback\" ");
    if let Some(sink) = sink_target {
        pw_props.push_str(&format!("target.object = \"{sink}\" "));
    }
    pw_props.push('}');
    [
        (
            "parec",
            vec![
                format!("--device={device}"),
                "--format=float32le".into(),
                format!("--rate={TARGET_RATE}"),
                format!("--channels={CAPTURE_CHANNELS}"),
                format!("--latency-msec={CAPTURE_LATENCY_MS}"),
                "--raw".into(),
                "--client-name=DSMaster".into(),
                "--stream-name=DualSense audio loopback".into(),
            ],
        ),
        (
            "pw-record",
            vec![
                "-P".into(),
                pw_props,
                "--format=f32".into(),
                format!("--rate={TARGET_RATE}"),
                format!("--channels={CAPTURE_CHANNELS}"),
                format!("--latency={CAPTURE_LATENCY_MS}ms"),
                "-".into(),
            ],
        ),
    ]
}

fn kill_and_reap(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

/// Spawns the first helper that starts and survives [`STARTUP_GRACE`] (e.g. `parec` is
/// installed but no PulseAudio-compatible server runs: fall through to `pw-record`).
/// Blocking; runs on the starter thread. Gives up early once `slot` is cancelled.
fn spawn_first(
    commands: impl IntoIterator<Item = (&'static str, Vec<String>)>,
    slot: &Mutex<StartSlot>,
) -> Result<(Child, ChildStdout), String> {
    let cancelled = || matches!(*slot.lock(), StartSlot::Cancelled);
    let mut errors = Vec::new();
    for (program, args) in commands {
        if cancelled() {
            return Err("capture cancelled".to_owned());
        }
        let mut child = match Command::new(program)
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(child) => child,
            Err(e) => {
                errors.push(format!("{program}: {e}"));
                continue;
            }
        };
        let Some(stdout) = child.stdout.take() else {
            kill_and_reap(&mut child);
            errors.push(format!("{program}: no stdout pipe"));
            continue;
        };
        let deadline = Instant::now() + STARTUP_GRACE;
        let exited = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Some(status),
                Ok(None) if cancelled() => {
                    kill_and_reap(&mut child);
                    return Err("capture cancelled".to_owned());
                }
                Ok(None) if Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(5));
                }
                _ => break None,
            }
        };
        if let Some(status) = exited {
            errors.push(format!("{program}: exited early ({status})"));
            continue;
        }
        return Ok((child, stdout));
    }
    Err(format!(
        "no working audio capture helper ({}); install pulseaudio-utils (parec) or \
         pipewire-utils (pw-record)",
        errors.join("; ")
    ))
}

impl LoopbackCapture {
    /// Starts capturing the default sink's monitor. Returns immediately: the helper is spawned
    /// and vetted on a background thread (this runs on the ~10.7 ms audio tick), frames flow
    /// once it is up, and a start-up failure surfaces as an `Err` from
    /// [`Self::drain_to_48k_stereo`] so the worker's retry logic applies.
    pub(super) fn open() -> Result<Self, String> {
        Self::open_with(Vec::from(helper_commands(DEFAULT_MONITOR)))
    }

    fn open_with(commands: Vec<(&'static str, Vec<String>)>) -> Result<Self, String> {
        let slot: SharedSlot = Arc::new(Mutex::new(StartSlot::Pending));
        let starter_slot = Arc::clone(&slot);
        thread::Builder::new()
            .name("ds-capture-start".to_owned())
            .spawn(move || {
                let result = spawn_first(commands, &starter_slot);
                let mut slot = starter_slot.lock();
                match (&*slot, result) {
                    (StartSlot::Cancelled, Ok((mut child, _))) => kill_and_reap(&mut child),
                    (StartSlot::Cancelled, Err(_)) => {}
                    (_, Ok((child, stdout))) => *slot = StartSlot::Ready(child, stdout),
                    (_, Err(e)) => *slot = StartSlot::Failed(e),
                }
            })
            .map_err(|e| format!("could not spawn capture starter thread: {e}"))?;
        Ok(Self::with_stream(Stream::Starting(slot)))
    }

    fn with_stream(stream: Stream) -> Self {
        Self {
            stream,
            src_rate: TARGET_RATE,
            channels: CAPTURE_CHANNELS,
            buf: vec![0u8; 16 * 1024],
            pending: Vec::with_capacity(BYTES_PER_FRAME),
        }
    }

    /// Promotes a started helper to `Running`. `Ok(false)` while it is still starting.
    fn poll_started(&mut self) -> Result<bool, String> {
        let Stream::Starting(slot) = &self.stream else {
            return Ok(true);
        };
        let mut guard = slot.lock();
        match std::mem::replace(&mut *guard, StartSlot::Pending) {
            StartSlot::Pending => Ok(false),
            StartSlot::Ready(child, stdout) => {
                drop(guard);
                set_nonblocking(&stdout);
                self.stream = Stream::Running { child, stdout };
                Ok(true)
            }
            StartSlot::Failed(e) => {
                *guard = StartSlot::Failed(e.clone());
                Err(e)
            }
            StartSlot::Cancelled => Err("audio capture cancelled".to_owned()),
        }
    }

    /// Drains every captured frame currently buffered in the pipe into `ring` (48 kHz stereo),
    /// then trims the ring if it lags (e.g. after a stall or the helper's start-up burst).
    /// Delivers nothing while the helper is still starting.
    pub(super) fn drain_to_48k_stereo(&mut self, ring: &mut StereoRing) -> Result<(), String> {
        if !self.poll_started()? {
            return Ok(());
        }
        let Stream::Running { child, stdout } = &mut self.stream else {
            return Ok(());
        };
        loop {
            match stdout.read(&mut self.buf) {
                Ok(0) => return Err("audio capture helper closed its output".to_owned()),
                Ok(n) => push_bytes(&mut self.pending, &self.buf[..n], ring),
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) => return Err(format!("audio capture read failed: {e}")),
            }
        }
        ring.trim_if_lagging();
        if let Ok(Some(status)) = child.try_wait() {
            return Err(format!("audio capture helper exited ({status})"));
        }
        Ok(())
    }
}

/// Non-blocking reads so a tick only drains what has already been captured.
fn set_nonblocking(stdout: &ChildStdout) {
    let fd = stdout.as_raw_fd();
    // SAFETY: `fd` is the pipe we own; only file status flags are changed.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags >= 0 {
            libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
        }
    }
}

/// Decodes interleaved stereo `f32` bytes into `ring`, carrying a partial trailing frame
/// over in `pending` (pipe reads are not frame aligned).
fn push_bytes(pending: &mut Vec<u8>, mut data: &[u8], ring: &mut StereoRing) {
    if !pending.is_empty() {
        let take = (BYTES_PER_FRAME - pending.len()).min(data.len());
        pending.extend_from_slice(&data[..take]);
        data = &data[take..];
        if pending.len() < BYTES_PER_FRAME {
            return;
        }
        let (l, r) = decode_frame(pending);
        ring.push_frame(l, r);
        pending.clear();
    }
    let mut frames = data.chunks_exact(BYTES_PER_FRAME);
    for frame in &mut frames {
        let (l, r) = decode_frame(frame);
        ring.push_frame(l, r);
    }
    pending.extend_from_slice(frames.remainder());
}

#[inline]
fn decode_frame(frame: &[u8]) -> (f32, f32) {
    let l = f32::from_le_bytes([frame[0], frame[1], frame[2], frame[3]]);
    let r = f32::from_le_bytes([frame[4], frame[5], frame[6], frame[7]]);
    let sanitize = |v: f32| {
        if v.is_finite() {
            v.clamp(-1.0, 1.0)
        } else {
            0.0
        }
    };
    (sanitize(l), sanitize(r))
}

impl Drop for LoopbackCapture {
    fn drop(&mut self) {
        match &mut self.stream {
            Stream::Running { child, .. } => kill_and_reap(child),
            Stream::Starting(slot) => {
                // A helper still being vetted is killed by the starter thread on seeing
                // `Cancelled`; one already handed over is killed here.
                let prev = std::mem::replace(&mut *slot.lock(), StartSlot::Cancelled);
                if let StartSlot::Ready(mut child, _) = prev {
                    kill_and_reap(&mut child);
                }
            }
        }
    }
}

pub(super) struct HighResTimer;

impl HighResTimer {
    pub(super) fn new() -> Option<Self> {
        // Default timer slack is 50 µs; tighten it to 1 µs (the value is in nanoseconds) for
        // the ~10.67 ms audio tick.
        unsafe {
            libc::prctl(libc::PR_SET_TIMERSLACK, 1_000 as libc::c_ulong, 0, 0, 0);
        }
        Some(Self)
    }

    pub(super) fn wait_us(&self, us: u64) {
        let ts = libc::timespec {
            tv_sec: (us / 1_000_000) as libc::time_t,
            tv_nsec: ((us % 1_000_000) * 1_000) as libc::c_long,
        };
        let mut rem = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        let mut req = ts;
        loop {
            let rc = unsafe { libc::clock_nanosleep(libc::CLOCK_MONOTONIC, 0, &req, &mut rem) };
            if rc == libc::EINTR {
                req = rem;
                continue;
            }
            break;
        }
    }
}

/// Auto-reset event: `signal` wakes one pending (or the next) `wait_ms` call.
pub(super) struct WakeEvent {
    flag: Mutex<bool>,
    cv: Condvar,
}

impl WakeEvent {
    pub(super) fn new() -> Option<Self> {
        Some(Self {
            flag: Mutex::new(false),
            cv: Condvar::new(),
        })
    }

    pub(super) fn signal(&self) {
        let mut set = self.flag.lock();
        *set = true;
        self.cv.notify_one();
    }

    pub(super) fn wait_ms(&self, ms: u32) {
        let mut set = self.flag.lock();
        if !*set {
            let _ = self
                .cv
                .wait_for(&mut set, Duration::from_millis(u64::from(ms)));
        }
        *set = false;
    }
}

/// Best-effort priority boost for the audio worker thread (no-op without privileges).
pub(super) struct AudioThreadInit;

impl AudioThreadInit {
    pub(super) fn new() -> Self {
        crate::engine::rt::boost_current_thread(crate::engine::rt::ThreadPriority::AboveNormal);
        Self
    }
}

/// Older hid-playstation drivers interpret Bluetooth Opus bytes as gamepad buttons.
/// Detect repeated hardware mute changes following those packets, but allow the real mic button.
#[derive(Default)]
pub(crate) struct MicMuteGuard {
    audio_button_at: Option<Instant>,
    real_button_at: Option<Instant>,
    last_muted: Option<bool>,
    unexpected_change_at: Option<Instant>,
}

impl MicMuteGuard {
    pub fn audio_packet(&mut self, now: Instant, kernel_sees_press: bool) {
        if kernel_sees_press {
            self.audio_button_at = Some(now);
        }
    }

    pub fn state_report(&mut self, now: Instant, pressed: bool, muted: bool) -> bool {
        const WINDOW: Duration = Duration::from_millis(250);
        if pressed {
            self.real_button_at = Some(now);
            self.unexpected_change_at = None;
        }
        if !self
            .last_muted
            .replace(muted)
            .is_some_and(|previous| previous != muted)
            || self
                .real_button_at
                .is_some_and(|t| now.duration_since(t) < WINDOW)
            || !self
                .audio_button_at
                .is_some_and(|t| now.duration_since(t) < WINDOW)
        {
            return false;
        }
        self.unexpected_change_at
            .replace(now)
            .is_some_and(|t| now.duration_since(t) < WINDOW)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_uncommanded_mute_flapping_during_mic_packets_trips_the_guard() {
        let mut guard = MicMuteGuard::default();
        let t = Instant::now();
        assert!(!guard.state_report(t, false, false));
        assert!(!guard.state_report(t, false, true));
        assert!(!guard.state_report(t, false, false));
        guard.audio_packet(t, true);
        assert!(!guard.state_report(t, true, false));
        assert!(!guard.state_report(t, false, true));
        let t = t + Duration::from_secs(1);
        guard.audio_packet(t, true);
        assert!(!guard.state_report(t, false, false));
        guard.audio_packet(t + Duration::from_millis(20), true);
        assert!(guard.state_report(t + Duration::from_millis(21), false, true));
    }

    use std::io::Write;

    fn frame_bytes(l: f32, r: f32) -> Vec<u8> {
        let mut v = l.to_le_bytes().to_vec();
        v.extend_from_slice(&r.to_le_bytes());
        v
    }

    #[test]
    fn partial_frames_are_reassembled_across_reads() {
        let mut bytes = Vec::new();
        for i in 0..5 {
            bytes.extend(frame_bytes(i as f32 * 0.1, -(i as f32) * 0.1));
        }
        bytes.extend(frame_bytes(f32::NAN, 2.0)); // sanitised to (0, 1)
        // Feed in awkward chunk sizes, including 1-byte reads.
        let mut ring = StereoRing::new(64);
        let mut pending = Vec::new();
        for chunk in bytes.chunks(3).take(4).chain(bytes[12..].chunks(11)) {
            push_bytes(&mut pending, chunk, &mut ring);
        }
        assert!(pending.is_empty());
        let got: Vec<(f32, f32)> = ring.buf.iter().copied().collect();
        assert_eq!(got.len(), 6);
        for (i, &(l, r)) in got.iter().take(5).enumerate() {
            assert!((l - i as f32 * 0.1).abs() < 1e-6 && (r + i as f32 * 0.1).abs() < 1e-6);
        }
        assert_eq!(got[5], (0.0, 1.0));

        let mut ring = StereoRing::new(4);
        push_bytes(&mut pending, &bytes[..1], &mut ring);
        push_bytes(&mut pending, &bytes[1..7], &mut ring);
        assert!(ring.buf.is_empty());
        assert_eq!(pending.len(), 7);
        push_bytes(&mut pending, &bytes[7..9], &mut ring);
        assert_eq!(ring.buf.len(), 1);
        assert_eq!(pending.len(), 1);
    }

    fn no_slot() -> Mutex<StartSlot> {
        Mutex::new(StartSlot::Pending)
    }

    #[test]
    fn missing_or_failing_helpers_error_cleanly() {
        let slot = no_slot();
        let err = spawn_first(
            [
                ("dsmaster-no-such-helper-a", vec![]),
                ("dsmaster-no-such-helper-b", vec![]),
            ],
            &slot,
        )
        .err()
        .expect("must fail");
        assert!(err.contains("dsmaster-no-such-helper-a"), "{err}");
        assert!(err.contains("dsmaster-no-such-helper-b"), "{err}");

        // A helper that exits immediately is skipped in favour of the next one.
        let err = spawn_first([("false", vec![])], &slot)
            .err()
            .expect("must fail");
        assert!(err.contains("exited early"), "{err}");
        let (mut child, _out) =
            spawn_first([("false", vec![]), ("sleep", vec!["5".into()])], &slot)
                .expect("falls through");
        kill_and_reap(&mut child);
    }

    /// PIDs of our child processes whose argv matches exactly.
    fn children_with_args(args: &[&str]) -> Vec<u32> {
        let me = std::process::id().to_string();
        let want: Vec<u8> = args
            .iter()
            .flat_map(|a| [a.as_bytes(), b"\0"].concat())
            .collect();
        std::fs::read_dir("/proc")
            .unwrap()
            .filter_map(|e| e.ok()?.file_name().to_str()?.parse::<u32>().ok())
            .filter(|pid| {
                let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
                let ppid = stat
                    .rsplit(')')
                    .next()
                    .and_then(|r| r.split_whitespace().nth(1));
                ppid == Some(me.as_str())
                    && std::fs::read(format!("/proc/{pid}/cmdline")).ok() == Some(want.clone())
            })
            .collect()
    }

    #[test]
    fn open_returns_immediately_and_surfaces_failure_later() {
        let t = Instant::now();
        let mut cap = LoopbackCapture::open_with(vec![
            ("dsmaster-no-such-helper", vec![]),
            ("false", vec![]),
        ])
        .expect("open never fails synchronously");
        assert!(t.elapsed() < Duration::from_millis(10), "{:?}", t.elapsed());
        let mut ring = StereoRing::new(64);
        let deadline = Instant::now() + Duration::from_secs(2);
        let err = loop {
            let t = Instant::now();
            let res = cap.drain_to_48k_stereo(&mut ring);
            assert!(t.elapsed() < Duration::from_millis(5));
            match res {
                Ok(()) => assert!(Instant::now() < deadline, "failure never surfaced"),
                Err(e) => break e,
            }
            thread::sleep(Duration::from_millis(5));
        };
        assert!(err.contains("exited early"), "{err}");
        assert!(ring.buf.is_empty());
        // Stays failed on further drains.
        assert!(cap.drain_to_48k_stereo(&mut ring).is_err());
    }

    #[test]
    fn drop_while_starting_kills_helper() {
        let args = ["sleep", "7.031"];
        let cap = LoopbackCapture::open_with(vec![("sleep", vec![args[1].into()])]).unwrap();
        // Let the starter spawn the helper, then drop inside the start-up grace period.
        let deadline = Instant::now() + Duration::from_secs(1);
        while children_with_args(&args).is_empty() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(children_with_args(&args).len(), 1, "helper spawned");
        drop(cap);
        let deadline = Instant::now() + Duration::from_secs(1);
        while !children_with_args(&args).is_empty() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        assert!(children_with_args(&args).is_empty(), "helper still running");
    }

    #[test]
    fn drop_after_start_before_drain_kills_helper() {
        let args = ["sleep", "7.032"];
        let cap = LoopbackCapture::open_with(vec![("sleep", vec![args[1].into()])]).unwrap();
        // Wait until the starter has handed the helper over (past the grace period).
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let Stream::Starting(slot) = &cap.stream else {
                unreachable!()
            };
            if matches!(*slot.lock(), StartSlot::Ready(..)) {
                break;
            }
            assert!(Instant::now() < deadline, "helper never became ready");
            thread::sleep(Duration::from_millis(5));
        }
        drop(cap);
        assert!(children_with_args(&args).is_empty(), "helper still running");
    }

    fn pid_alive(pid: u32) -> bool {
        Path::new(&format!("/proc/{pid}")).exists()
    }

    fn helper_pid(cap: &mut LoopbackCapture) -> u32 {
        let deadline = Instant::now() + Duration::from_secs(2);
        while !cap.poll_started().expect("helper starts") {
            assert!(Instant::now() < deadline, "helper never started");
            thread::sleep(Duration::from_millis(5));
        }
        match &cap.stream {
            Stream::Running { child, .. } => child.id(),
            Stream::Starting(_) => unreachable!(),
        }
    }
    fn drain_for(cap: &mut LoopbackCapture, dur: Duration) -> (usize, f32) {
        let mut ring = StereoRing::new(super::super::RING_CAP_FRAMES);
        let mut frames = 0;
        let mut peak = 0.0f32;
        let end = Instant::now() + dur;
        while Instant::now() < end {
            std::thread::sleep(Duration::from_millis(10));
            cap.drain_to_48k_stereo(&mut ring)
                .expect("capture keeps streaming");
            frames += ring.buf.len();
            for &(l, r) in &ring.buf {
                peak = peak.max(l.abs()).max(r.abs());
            }
            ring.buf.clear();
        }
        (frames, peak)
    }

    /// Records the default sink's monitor (non-intrusive: nothing is played) and checks the
    /// helper streams at the real-time rate; then checks Drop reaps the helper.
    #[test]
    #[ignore = "needs a running PulseAudio/PipeWire server"]
    fn live_default_monitor_streams_and_drop_kills_helper() {
        let t = Instant::now();
        let mut cap = LoopbackCapture::open().expect("open default monitor");
        assert!(t.elapsed() < Duration::from_millis(10));
        let pid = helper_pid(&mut cap);
        let (frames, _) = drain_for(&mut cap, Duration::from_millis(600));
        // ~28800 frames in 600 ms; allow start-up slack.
        assert!(frames > 14_000, "only {frames} frames captured");
        assert!(pid_alive(pid));
        drop(cap);
        assert!(!pid_alive(pid), "helper {pid} still running after drop");
    }

    /// Plays a 440 Hz tone into a temporary null sink and checks the capture sees it.
    #[test]
    #[ignore = "needs a running PulseAudio/PipeWire server; loads a temporary null sink"]
    fn live_tone_is_captured_from_sink_monitor() {
        const SINK: &str = "dsmaster_test_sink";
        let out = Command::new("pactl")
            .args([
                "load-module",
                "module-null-sink",
                &format!("sink_name={SINK}"),
            ])
            .output()
            .expect("pactl");
        assert!(out.status.success(), "load-module failed");
        let module = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        struct Unload(String);
        impl Drop for Unload {
            fn drop(&mut self) {
                let _ = Command::new("pactl")
                    .args(["unload-module", &self.0])
                    .status();
            }
        }
        let _unload = Unload(module);

        let mut player = Command::new("pacat")
            .args([
                "--playback",
                &format!("--device={SINK}"),
                "--raw",
                "--format=float32le",
                "--rate=48000",
                "--channels=2",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("pacat");
        let mut stdin = player.stdin.take().unwrap();
        let feeder = std::thread::spawn(move || {
            let mut bytes = Vec::with_capacity(48_000 * 8 * 2);
            for i in 0..48_000 * 2 {
                let v = 0.5 * (i as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin();
                bytes.extend(frame_bytes(v, v));
            }
            let _ = stdin.write_all(&bytes);
        });

        let commands = Vec::from(helper_commands(&format!("{SINK}.monitor")));
        let mut cap = LoopbackCapture::open_with(commands).expect("open");
        let (frames, peak) = drain_for(&mut cap, Duration::from_millis(800));
        drop(cap);
        let _ = player.kill();
        let _ = player.wait();
        let _ = feeder.join();
        assert!(frames > 14_000, "only {frames} frames captured");
        assert!(peak > 0.25, "tone not captured (peak {peak})");
    }

    #[test]
    #[ignore = "needs PipeWire"]
    fn live_pw_record_fallback_streams() {
        let [_, pw] = helper_commands(DEFAULT_MONITOR);
        let mut cap = LoopbackCapture::open_with(vec![pw]).expect("open");
        let pid = helper_pid(&mut cap);
        let (frames, _) = drain_for(&mut cap, Duration::from_millis(600));
        assert!(frames > 14_000, "only {frames} frames captured");
        drop(cap);
        assert!(!pid_alive(pid));
    }
}
