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
/// Lowers the thread's nice value when permitted (`RLIMIT_NICE` / `CAP_SYS_NICE`).
#[cfg(target_os = "linux")]
pub fn boost_current_thread(priority: ThreadPriority) {
    let nice = match priority {
        ThreadPriority::AboveNormal => -5,
        ThreadPriority::Highest => -10,
    };
    unsafe {
        let tid = libc::syscall(libc::SYS_gettid) as libc::id_t;
        let _ = libc::setpriority(libc::PRIO_PROCESS, tid, nice);
    }
}
