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
use std::process::{Child, ChildStdout, Command, Stdio};
use std::time::Duration;

use parking_lot::{Condvar, Mutex};

use super::{StereoRing, TARGET_RATE};

const CAPTURE_CHANNELS: usize = 2;
const BYTES_PER_FRAME: usize = CAPTURE_CHANNELS * 4;

pub(super) struct LoopbackCapture {
    child: Child,
    stdout: ChildStdout,
    pub(super) src_rate: u32,
    pub(super) channels: usize,
    buf: Vec<u8>,
    pending: Vec<u8>,
}

fn spawn_capture_helper() -> Result<Child, String> {
    let latency_ms = "10";
    let attempts: [(&str, Vec<String>); 2] = [
        (
            "parec",
            vec![
                "--device=@DEFAULT_MONITOR@".into(),
                "--format=float32le".into(),
                format!("--rate={TARGET_RATE}"),
                format!("--channels={CAPTURE_CHANNELS}"),
                format!("--latency-msec={latency_ms}"),
                "--raw".into(),
                "--client-name=DSMaster".into(),
                "--stream-name=DualSense audio loopback".into(),
            ],
        ),
        (
            "pw-record",
            vec![
                "-P".into(),
                "{ stream.capture.sink = true node.name = dsmaster-loopback node.description = \"DSMaster loopback\" }".into(),
                "--format=f32".into(),
                format!("--rate={TARGET_RATE}"),
                format!("--channels={CAPTURE_CHANNELS}"),
                format!("--latency={latency_ms}ms"),
                "-".into(),
            ],
        ),
    ];
    let mut errors = Vec::new();
    for (program, args) in attempts {
        match Command::new(program)
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(child) => return Ok(child),
            Err(e) => errors.push(format!("{program}: {e}")),
        }
    }
    Err(format!(
        "no audio capture helper available ({}); install pulseaudio-utils (parec) or pipewire-utils (pw-record)",
        errors.join("; ")
    ))
}

impl LoopbackCapture {
    pub(super) fn open() -> Result<Self, String> {
        let mut child = spawn_capture_helper()?;
        let Some(stdout) = child.stdout.take() else {
            let _ = child.kill();
            let _ = child.wait();
            return Err("capture helper has no stdout pipe".to_owned());
        };
        // Non-blocking reads so a tick only drains what has already been captured.
        let fd = stdout.as_raw_fd();
        unsafe {
            let flags = libc::fcntl(fd, libc::F_GETFL);
            if flags >= 0 {
                libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
            }
        }
        // Give the helper a moment to fail fast (e.g. no PulseAudio/PipeWire server running).
        std::thread::sleep(Duration::from_millis(30));
        if let Ok(Some(status)) = child.try_wait() {
            return Err(format!("audio capture helper exited early ({status})"));
        }
        Ok(Self {
            child,
            stdout,
            src_rate: TARGET_RATE,
            channels: CAPTURE_CHANNELS,
            buf: vec![0u8; 16 * 1024],
            pending: Vec::with_capacity(BYTES_PER_FRAME),
        })
    }

    /// Drains every captured frame currently buffered in the pipe into `ring` (48 kHz stereo).
    pub(super) fn drain_to_48k_stereo(&mut self, ring: &mut StereoRing) -> Result<(), String> {
        loop {
            match self.stdout.read(&mut self.buf) {
                Ok(0) => return Err("audio capture helper closed its output".to_owned()),
                Ok(n) => {
                    let mut data = &self.buf[..n];
                    // Complete a frame split across two reads.
                    if !self.pending.is_empty() {
                        let need = BYTES_PER_FRAME - self.pending.len();
                        let take = need.min(data.len());
                        self.pending.extend_from_slice(&data[..take]);
                        data = &data[take..];
                        if self.pending.len() == BYTES_PER_FRAME {
                            let (l, r) = decode_frame(&self.pending);
                            ring.push_frame(l, r);
                            self.pending.clear();
                        }
                    }
                    let whole = data.len() / BYTES_PER_FRAME * BYTES_PER_FRAME;
                    for frame in data[..whole].chunks_exact(BYTES_PER_FRAME) {
                        let (l, r) = decode_frame(frame);
                        ring.push_frame(l, r);
                    }
                    self.pending.extend_from_slice(&data[whole..]);
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) => return Err(format!("audio capture read failed: {e}")),
            }
        }
        if let Ok(Some(status)) = self.child.try_wait() {
            return Err(format!("audio capture helper exited ({status})"));
        }
        Ok(())
    }
}

#[inline]
fn decode_frame(frame: &[u8]) -> (f32, f32) {
    let l = f32::from_le_bytes([frame[0], frame[1], frame[2], frame[3]]);
    let r = f32::from_le_bytes([frame[4], frame[5], frame[6], frame[7]]);
    let sanitize = |v: f32| if v.is_finite() { v.clamp(-1.0, 1.0) } else { 0.0 };
    (sanitize(l), sanitize(r))
}

impl Drop for LoopbackCapture {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub(super) struct HighResTimer;

impl HighResTimer {
    pub(super) fn new() -> Option<Self> {
        // Default timer slack is 50 µs; tighten it for the ~10.67 ms audio tick.
        unsafe {
            libc::prctl(libc::PR_SET_TIMERSLACK, 1 as libc::c_ulong, 0, 0, 0);
        }
        Some(Self)
    }

    pub(super) fn wait_us(&self, us: u64) {
        let ts = libc::timespec {
            tv_sec: (us / 1_000_000) as libc::time_t,
            tv_nsec: ((us % 1_000_000) * 1_000) as libc::c_long,
        };
        let mut rem = libc::timespec { tv_sec: 0, tv_nsec: 0 };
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
