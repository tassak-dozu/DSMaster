//! macOS audio plumbing for the Bluetooth audio worker.

use std::time::Duration;

use parking_lot::{Condvar, Mutex};

use super::{StereoRing, TARGET_RATE};

pub(super) struct LoopbackCapture {
    pub(super) src_rate: u32,
    pub(super) channels: usize,
}

impl LoopbackCapture {
    pub(super) fn open() -> Result<Self, String> {
        Err(
            "System audio loopback capture on macOS requires a virtual loopback driver \
             (such as BlackHole)."
                .to_owned(),
        )
    }

    pub(super) fn drain_to_48k_stereo(&mut self, _ring: &mut StereoRing) -> Result<(), String> {
        let _ = (self.src_rate, self.channels, TARGET_RATE);
        Err("System audio loopback capture is unavailable on macOS".to_owned())
    }
}

pub(super) struct HighResTimer;

impl HighResTimer {
    pub(super) fn new() -> Option<Self> {
        Some(Self)
    }

    pub(super) fn wait_us(&self, us: u64) {
        let mut req = libc::timespec {
            tv_sec: (us / 1_000_000) as libc::time_t,
            tv_nsec: ((us % 1_000_000) * 1_000) as libc::c_long,
        };
        let mut rem = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        loop {
            let rc = unsafe { libc::nanosleep(&req, &mut rem) };
            if rc == 0 {
                break;
            }
            if std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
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

pub(super) struct AudioThreadInit;

impl AudioThreadInit {
    pub(super) fn new() -> Self {
        crate::engine::rt::boost_current_thread(crate::engine::rt::ThreadPriority::AboveNormal);
        Self
    }
}
