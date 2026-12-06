//! Cross-platform worker-thread priority boost for the latency-critical I/O loops.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThreadPriority {
    /// Bluetooth audio/haptics worker.
    AboveNormal,
    /// Per-controller HID read/process/write loop.
    Highest,
}

/// Best-effort priority boost for the calling thread. Failures are ignored.
#[cfg(windows)]
pub fn boost_current_thread(priority: ThreadPriority) {
    use windows::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL, THREAD_PRIORITY_HIGHEST,
    };
    let level = match priority {
        ThreadPriority::AboveNormal => THREAD_PRIORITY_ABOVE_NORMAL,
        ThreadPriority::Highest => THREAD_PRIORITY_HIGHEST,
    };
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), level);
    }
}

/// Best-effort priority boost for the calling thread. Failures are ignored.
///
/// Lowers the thread's nice value directly when permitted (`RLIMIT_NICE` / `CAP_SYS_NICE`),
/// otherwise asks RealtimeKit (`org.freedesktop.RealtimeKit1`, shipped by most desktop
/// distributions) to do it on our behalf. Never real-time scheduling, mirroring the Windows
/// `THREAD_PRIORITY_*` levels.
#[cfg(target_os = "linux")]
pub fn boost_current_thread(priority: ThreadPriority) {
    linux::boost_current_thread(priority);
}

#[cfg(target_os = "linux")]
mod linux {
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use tracing::debug;

    use super::ThreadPriority;

    const RTKIT_NAME: &str = "org.freedesktop.RealtimeKit1";
    const RTKIT_PATH: &str = "/org/freedesktop/RealtimeKit1";
    /// Bounds every RealtimeKit round trip so a stuck bus cannot stall a worker start.
    const RTKIT_TIMEOUT: Duration = Duration::from_millis(500);

    pub(super) fn boost_current_thread(priority: ThreadPriority) {
        let nice: i32 = match priority {
            ThreadPriority::AboveNormal => -5,
            ThreadPriority::Highest => -10,
        };
        // SAFETY: plain syscalls on the calling thread.
        let tid = unsafe { libc::syscall(libc::SYS_gettid) } as libc::pid_t;
        let direct = unsafe { libc::setpriority(libc::PRIO_PROCESS, tid as libc::id_t, nice) } == 0;
        let outcome = if direct {
            Ok("setpriority")
        } else {
            rtkit_make_high_priority(tid, nice).map(|()| "RealtimeKit")
        };

        static LOGGED: AtomicBool = AtomicBool::new(false);
        if !LOGGED.swap(true, Ordering::Relaxed) {
            match outcome {
                Ok(via) => debug!(?priority, nice, via, "Raised worker thread priority"),
                Err(e) => {
                    debug!(?priority, nice, error = %e, "Could not raise worker thread priority");
                }
            }
        }
    }

    fn rtkit_make_high_priority(tid: libc::pid_t, nice: i32) -> Result<(), String> {
        static CONN: OnceLock<Option<zbus::blocking::Connection>> = OnceLock::new();
        let conn = CONN
            .get_or_init(|| {
                zbus::blocking::connection::Builder::system()
                    .and_then(|b| b.method_timeout(RTKIT_TIMEOUT).build())
                    .map_err(|e| debug!(error = %e, "System D-Bus unavailable for RealtimeKit"))
                    .ok()
            })
            .as_ref()
            .ok_or("system D-Bus unavailable")?;
        conn.call_method(
            Some(RTKIT_NAME),
            RTKIT_PATH,
            Some(RTKIT_NAME),
            "MakeThreadHighPriority",
            &(tid as u64, nice),
        )
        .map(drop)
        .map_err(|e| e.to_string())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn boost_never_panics_and_is_bounded() {
            let t = std::time::Instant::now();
            std::thread::spawn(|| {
                boost_current_thread(ThreadPriority::AboveNormal);
                boost_current_thread(ThreadPriority::Highest);
            })
            .join()
            .unwrap();
            assert!(t.elapsed() < RTKIT_TIMEOUT * 4 + Duration::from_secs(2));
        }

        /// Run with `cargo test -- --ignored rtkit` on a desktop with rtkit-daemon.
        #[test]
        #[ignore = "needs rtkit-daemon on the system bus"]
        fn live_rtkit_lowers_nice() {
            std::thread::spawn(|| {
                let tid = unsafe { libc::syscall(libc::SYS_gettid) } as libc::pid_t;
                rtkit_make_high_priority(tid, -5).expect("rtkit call");
                let nice = unsafe { libc::getpriority(libc::PRIO_PROCESS, tid as libc::id_t) };
                assert_eq!(nice, -5);
            })
            .join()
            .unwrap();
        }
    }
}
