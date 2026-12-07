//! Linux foreground application watcher.
//!
//! Watches the X11 root window's `_NET_ACTIVE_WINDOW` property on a dedicated connection and
//! emits the lowercase executable basename of the focused window's process whenever it
//! changes. This also covers XWayland windows inside Wayland sessions (where most Proton/Wine
//! games run). For Wine processes the Windows executable name (e.g. `eldenring.exe`) is
//! reported, so profile links are portable between Windows and Linux.
//!
//! Without an X display (pure Wayland session, or the connection fails) the watcher degrades
//! silently: it logs once and periodically retries in the background.

use std::ffi::OsStr;
use std::fs;
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crossbeam_channel::{Receiver, Sender, bounded};
use tracing::{debug, info};
use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ChangeWindowAttributesAux, ConnectionExt as _, EventMask, Window,
};
use x11rb::rust_connection::RustConnection;

use crate::hid::linux_sys::{poll_fds, pollfd};

/// Delay between reconnection attempts when the X server is unavailable or went away.
const RECONNECT_INTERVAL: Duration = Duration::from_secs(30);

pub struct ForegroundAppWatcher {
    rx: Receiver<String>,
    // Kept alive so the receiver never reports "disconnected" (the manager selects on it).
    _tx: Sender<String>,
    worker: Option<(UnixStream, JoinHandle<()>)>,
}

impl ForegroundAppWatcher {
    pub fn start() -> Self {
        let (tx, rx) = bounded::<String>(16);
        let worker = if std::env::var_os("DISPLAY").is_none_or(|d| d.is_empty()) {
            info!("No X11/XWayland display. Automatic per-app profile switching is unavailable.");
            None
        } else {
            Self::spawn(tx.clone())
                .inspect_err(|error| {
                    info!(%error, "Could not start automatic per-app profile switching");
                })
                .ok()
        };
        Self {
            rx,
            _tx: tx,
            worker,
        }
    }

    fn spawn(tx: Sender<String>) -> io::Result<(UnixStream, JoinHandle<()>)> {
        // Closing our end wakes the worker both in X11 poll and in the reconnect delay.
        let (stop, worker_stop) = UnixStream::pair()?;
        worker_stop.set_read_timeout(Some(RECONNECT_INTERVAL))?;
        let handle = thread::Builder::new()
            .name("ds-fg-watcher".to_owned())
            .spawn(move || watcher_thread(&tx, &worker_stop))?;
        Ok((stop, handle))
    }

    #[inline]
    pub fn receiver(&self) -> &Receiver<String> {
        &self.rx
    }
}

impl Drop for ForegroundAppWatcher {
    fn drop(&mut self) {
        if let Some((stop, worker)) = self.worker.take() {
            drop(stop);
            let _ = worker.join();
        }
    }
}

/// Waits for the stop socket to close or for its reconnect timeout to elapse.
/// The socket read also backs off when polling the X connection itself failed.
fn wait_for_stop(mut stop: &UnixStream) -> bool {
    loop {
        let Err(error) = stop.read(&mut [0]) else {
            return true;
        };
        match error.kind() {
            io::ErrorKind::Interrupted => continue,
            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut => return false,
            _ => return true,
        }
    }
}

enum RunEnd {
    Stopped,
    Disconnected,
}

fn watcher_thread(tx: &Sender<String>, stop: &UnixStream) {
    let mut last: Option<String> = None;
    let mut logged_failure = false;
    loop {
        match X11Session::connect() {
            Ok(session) => {
                debug!("Foreground-app watcher connected to X11");
                logged_failure = false;
                match session.run(tx, stop, &mut last) {
                    RunEnd::Stopped => return,
                    RunEnd::Disconnected => {
                        debug!("Foreground-app watcher lost its X11 connection; will retry");
                    }
                }
            }
            Err(e) => {
                if !logged_failure {
                    logged_failure = true;
                    info!(
                        error = %e,
                        "Cannot connect to the X11/XWayland display; automatic per-app profile \
                         switching is paused and retried periodically"
                    );
                }
            }
        }
        if wait_for_stop(stop) {
            return;
        }
    }
}

struct X11Session {
    conn: RustConnection,
    root: Window,
    net_active_window: Atom,
    net_wm_pid: Atom,
}

type BoxError = Box<dyn std::error::Error + Send + Sync>;

impl X11Session {
    fn connect() -> Result<Self, BoxError> {
        let (conn, screen) = x11rb::connect(None)?;
        let root = conn
            .setup()
            .roots
            .get(screen)
            .ok_or("invalid X11 screen")?
            .root;
        Self::watching(conn, root)
    }

    /// Watches `_NET_ACTIVE_WINDOW` on `root` (the screen's root window; tests use their own
    /// unmapped window so the real desktop state is never touched).
    fn watching(conn: RustConnection, root: Window) -> Result<Self, BoxError> {
        let net_active_window = conn.intern_atom(false, b"_NET_ACTIVE_WINDOW")?;
        let net_wm_pid = conn.intern_atom(false, b"_NET_WM_PID")?;
        let net_active_window = net_active_window.reply()?.atom;
        let net_wm_pid = net_wm_pid.reply()?.atom;
        conn.change_window_attributes(
            root,
            &ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE),
        )?
        .check()?;
        Ok(Self {
            conn,
            root,
            net_active_window,
            net_wm_pid,
        })
    }

    fn run(&self, tx: &Sender<String>, stop: &UnixStream, last: &mut Option<String>) -> RunEnd {
        let mut emit = |active: Active| match active {
            Active::App(name) if last.as_deref() != Some(name.as_str()) => {
                debug!(exe = %name, "Foreground app changed");
                let _ = tx.try_send(name.clone());
                *last = Some(name);
            }
            // Focus left X11 (e.g. to a native Wayland window): report the next X11 app again
            // even if it is the same one, like Windows does on every foreground change.
            Active::NoWindow => *last = None,
            Active::App(_) | Active::Unknown => {}
        };

        match self.active_app() {
            Ok(active) => emit(active),
            Err(_) => return RunEnd::Disconnected,
        }

        let mut fds = [
            pollfd(stop.as_raw_fd(), libc::POLLIN),
            pollfd(self.conn.stream().as_raw_fd(), libc::POLLIN),
        ];
        loop {
            // Drain everything x11rb has already buffered before sleeping on the socket.
            let mut active_changed = false;
            loop {
                match self.conn.poll_for_event() {
                    Ok(Some(Event::PropertyNotify(ev)))
                        if ev.window == self.root && ev.atom == self.net_active_window =>
                    {
                        active_changed = true;
                    }
                    Ok(Some(_)) => {}
                    Ok(None) => break,
                    Err(_) => return RunEnd::Disconnected,
                }
            }
            if active_changed {
                match self.active_app() {
                    Ok(active) => emit(active),
                    Err(_) => return RunEnd::Disconnected,
                }
                // Replies may have pulled further events into x11rb's buffer.
                continue;
            }
            if self.conn.flush().is_err() {
                return RunEnd::Disconnected;
            }
            match poll_fds(&mut fds, None) {
                Ok(_) if fds[0].revents != 0 => return RunEnd::Stopped,
                Ok(_) if fds[1].revents & libc::POLLIN != 0 => {}
                _ => return RunEnd::Disconnected,
            }
        }
    }

    /// Resolves the focused window's process name.
    fn active_app(&self) -> Result<Active, BoxError> {
        let reply = self
            .conn
            .get_property(
                false,
                self.root,
                self.net_active_window,
                AtomEnum::WINDOW,
                0,
                1,
            )?
            .reply()?;
        let Some(window) = reply
            .value32()
            .and_then(|mut v| v.next())
            .filter(|&w| w != 0)
        else {
            return Ok(Active::NoWindow);
        };

        let pid_cookie =
            self.conn
                .get_property(false, window, self.net_wm_pid, AtomEnum::CARDINAL, 0, 1)?;
        let class_cookie =
            self.conn
                .get_property(false, window, AtomEnum::WM_CLASS, AtomEnum::STRING, 0, 256)?;
        // A window destroyed in the meantime yields BadWindow: not a connection failure.
        let pid = pid_cookie
            .reply()
            .ok()
            .and_then(|r| r.value32().and_then(|mut v| v.next()))
            .filter(|&p| p > 0);
        let class = class_cookie.reply().ok().map(|r| r.value);

        let by_pid = pid.and_then(|pid| process_name(Path::new("/proc"), pid));
        Ok(by_pid
            .or_else(|| class.as_deref().and_then(name_from_wm_class))
            .map_or(Active::Unknown, Active::App))
    }
}

/// What currently has X11 input focus.
#[derive(Debug, PartialEq, Eq)]
enum Active {
    /// No X11 window is active (e.g. a native Wayland window has focus).
    NoWindow,
    /// An X11 window that cannot be attributed to a process.
    Unknown,
    App(String),
}

/// Resolves a process to the name used for profile links, reading `<proc_root>/<pid>/…`.
fn process_name(proc_root: &Path, pid: u32) -> Option<String> {
    let dir = proc_root.join(pid.to_string());
    let cmdline = fs::read(dir.join("cmdline")).ok();
    let exe = fs::read_link(dir.join("exe")).ok();
    let comm = fs::read_to_string(dir.join("comm")).ok();
    name_from_proc_parts(cmdline.as_deref(), exe.as_deref(), comm.as_deref())
}

/// Picks the executable name from `/proc` data, in order of preference:
/// 1. argv\[0\] when it looks like a Windows path (Wine/Proton rewrite it to the `.exe` path),
/// 2. the basename of the `exe` link,
/// 3. `comm`.
fn name_from_proc_parts(
    cmdline: Option<&[u8]>,
    exe: Option<&Path>,
    comm: Option<&str>,
) -> Option<String> {
    let argv0 = cmdline
        .and_then(|c| c.split(|&b| b == 0).next())
        .map(String::from_utf8_lossy)
        .filter(|a| !a.is_empty());
    if let Some(argv0) = argv0
        && looks_like_windows_exe(&argv0)
        && let Some(base) = windows_basename(&argv0)
    {
        return Some(base.to_lowercase());
    }

    if let Some(base) = exe.and_then(Path::file_name).map(OsStr::as_bytes) {
        let base = String::from_utf8_lossy(base);
        let base = base.strip_suffix(" (deleted)").unwrap_or(&base);
        if !base.is_empty() {
            return Some(base.to_lowercase());
        }
    }

    comm.map(str::trim)
        .filter(|c| !c.is_empty())
        .map(str::to_lowercase)
}

/// Wine sets argv\[0\] to the Windows image path (`C:\…\game.exe`, `Z:\home\…\game.exe`).
fn looks_like_windows_exe(argv0: &str) -> bool {
    let b = argv0.as_bytes();
    let drive =
        b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/');
    drive || argv0.contains('\\') || argv0.to_ascii_lowercase().ends_with(".exe")
}

/// Basename splitting on both `\` and `/`.
fn windows_basename(path: &str) -> Option<&str> {
    path.rsplit(['\\', '/'])
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// Fallback when the PID is unknown or not visible (e.g. sandboxed PID namespace): Wine sets
/// the `WM_CLASS` instance name to the `.exe` name. Other toolkits are not trusted here.
fn name_from_wm_class(raw: &[u8]) -> Option<String> {
    raw.split(|&b| b == 0)
        .map(String::from_utf8_lossy)
        .find(|s| s.to_ascii_lowercase().ends_with(".exe"))
        .and_then(|s| windows_basename(&s).map(str::to_lowercase))
}

/// An app with a window on the desktop, for picking games to link to a profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunningApp {
    pub exe: String,
    pub title: String,
}

/// Not listed on Linux yet: the game picker offers recently focused apps and a file browser.
pub fn running_apps() -> Vec<RunningApp> {
    Vec::new()
}

/// App icons are Windows-only for now (the picker shows letter tiles instead).
pub fn remember_exe_path(path: &Path) -> Option<String> {
    Some(path.file_name()?.to_str()?.to_ascii_lowercase())
}

pub fn known_exe_path(_exe: &str) -> Option<std::path::PathBuf> {
    None
}

pub fn exe_icon(_path: &Path) -> Option<(u32, u32, Vec<u8>)> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::Instant;

    struct FakeProc(PathBuf);

    impl FakeProc {
        fn new() -> Self {
            static N: AtomicU32 = AtomicU32::new(0);
            let dir = std::env::temp_dir().join(format!(
                "dsmaster-fakeproc-{}-{}",
                std::process::id(),
                N.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn add(&self, pid: u32, cmdline: Option<&[u8]>, exe: Option<&str>, comm: Option<&str>) {
            let d = self.0.join(pid.to_string());
            fs::create_dir_all(&d).unwrap();
            if let Some(c) = cmdline {
                fs::write(d.join("cmdline"), c).unwrap();
            }
            if let Some(e) = exe {
                std::os::unix::fs::symlink(e, d.join("exe")).unwrap();
            }
            if let Some(c) = comm {
                fs::write(d.join("comm"), c).unwrap();
            }
        }
    }

    impl Drop for FakeProc {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn wine_process_reports_windows_exe_name() {
        let p = FakeProc::new();
        p.add(
            100,
            Some(b"Z:\\home\\me\\Games\\ELDEN RING\\Game\\EldenRing.exe\0-flag\0"),
            Some("/home/me/.steam/proton/files/bin/wine64-preloader"),
            Some("EldenRing.exe\n"),
        );
        p.add(
            101,
            Some(b"C:/Program Files/Game/Launcher.EXE\0"),
            Some("/usr/bin/wine-preloader"),
            Some("Launcher.EXE\n"),
        );
        // Unix-style path to an .exe (some launchers keep it).
        p.add(
            102,
            Some(b"/home/me/games/foo/Bar.exe\0"),
            Some("/usr/bin/wine64-preloader"),
            None,
        );
        assert_eq!(process_name(&p.0, 100).as_deref(), Some("eldenring.exe"));
        assert_eq!(process_name(&p.0, 101).as_deref(), Some("launcher.exe"));
        assert_eq!(process_name(&p.0, 102).as_deref(), Some("bar.exe"));
    }

    #[test]
    fn native_process_uses_exe_link_then_comm() {
        let p = FakeProc::new();
        p.add(
            200,
            Some(b"/usr/bin/firefox\0-P\0"),
            Some("/usr/lib64/firefox/firefox"),
            Some("firefox\n"),
        );
        p.add(
            201,
            Some(b"python3\0script.py\0"),
            Some("/usr/bin/python3.13 (deleted)"),
            Some("python3\n"),
        );
        // exe link unreadable (other user's process): fall back to comm.
        p.add(202, Some(b"/opt/Foo/Foo\0"), None, Some("Foo\n"));
        // Kernel thread / zombie: empty cmdline, only comm.
        p.add(203, Some(b""), None, Some("kworker\n"));
        assert_eq!(process_name(&p.0, 200).as_deref(), Some("firefox"));
        assert_eq!(process_name(&p.0, 201).as_deref(), Some("python3.13"));
        assert_eq!(process_name(&p.0, 202).as_deref(), Some("foo"));
        assert_eq!(process_name(&p.0, 203).as_deref(), Some("kworker"));
        assert_eq!(process_name(&p.0, 999), None);
    }

    #[test]
    fn windows_path_detection() {
        assert!(looks_like_windows_exe(
            "C:\\windows\\system32\\explorer.exe"
        ));
        assert!(looks_like_windows_exe("z:/x"));
        assert!(looks_like_windows_exe("game.EXE"));
        assert!(looks_like_windows_exe("relative\\thing"));
        assert!(!looks_like_windows_exe("/usr/bin/steam"));
        assert!(!looks_like_windows_exe("bash"));
        assert_eq!(windows_basename("C:\\a/b\\c.exe"), Some("c.exe"));
        assert_eq!(windows_basename("C:\\dir\\"), None);
    }

    #[test]
    fn wm_class_fallback_only_trusts_exe_names() {
        assert_eq!(
            name_from_wm_class(b"eldenring.exe\0eldenring.exe\0").as_deref(),
            Some("eldenring.exe")
        );
        assert_eq!(
            name_from_wm_class(b"steam_app_123\0Game.EXE\0").as_deref(),
            Some("game.exe")
        );
        assert_eq!(name_from_wm_class(b"navigator\0firefox\0"), None);
        assert_eq!(name_from_wm_class(b""), None);
    }

    #[test]
    fn resolves_own_process_from_real_proc() {
        let name = process_name(Path::new("/proc"), std::process::id()).expect("own process");
        assert!(!name.is_empty());
        assert_eq!(name, name.to_lowercase());
    }

    /// Queries the live X server (read-only). Run with `cargo test -- --ignored x11`.
    #[test]
    #[ignore = "needs an X11/XWayland display"]
    fn live_x11_active_window_query() {
        let session = X11Session::connect().expect("connect to $DISPLAY");
        let name = session.active_app().expect("query succeeds");
        eprintln!("active X11 app: {name:?}");
    }

    /// End-to-end through the event loop on the live X server without touching desktop state:
    /// the "root" is an unmapped window we own, carrying `_NET_WM_PID` = our PID.
    #[test]
    #[ignore = "needs an X11/XWayland display"]
    fn live_x11_event_loop_emits_and_stops() {
        use x11rb::protocol::xproto::{CreateWindowAux, PropMode, WindowClass};
        use x11rb::wrapper::ConnectionExt as _;

        let (ctl, screen) = x11rb::connect(None).expect("connect to $DISPLAY");
        let root = ctl.setup().roots[screen].root;
        let win = ctl.generate_id().unwrap();
        ctl.create_window(
            0,
            win,
            root,
            -10,
            -10,
            1,
            1,
            0,
            WindowClass::INPUT_ONLY,
            0,
            &CreateWindowAux::new(),
        )
        .unwrap()
        .check()
        .unwrap();
        let atom = |n: &[u8]| ctl.intern_atom(false, n).unwrap().reply().unwrap().atom;
        let (net_active, net_pid) = (atom(b"_NET_ACTIVE_WINDOW"), atom(b"_NET_WM_PID"));
        ctl.change_property32(
            PropMode::REPLACE,
            win,
            net_pid,
            AtomEnum::CARDINAL,
            &[std::process::id()],
        )
        .unwrap();
        ctl.flush().unwrap();

        let (conn, _) = x11rb::connect(None).unwrap();
        let session = X11Session::watching(conn, win).expect("session");
        let (stop, worker_stop) = UnixStream::pair().unwrap();
        let (tx, rx) = bounded(4);
        let handle = thread::spawn(move || {
            matches!(session.run(&tx, &worker_stop, &mut None), RunEnd::Stopped)
        });

        thread::sleep(Duration::from_millis(100));
        assert!(rx.try_recv().is_err(), "nothing active yet");
        ctl.change_property32(PropMode::REPLACE, win, net_active, AtomEnum::WINDOW, &[win])
            .unwrap();
        ctl.flush().unwrap();
        let got = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("emitted on change");
        let expected = process_name(Path::new("/proc"), std::process::id()).unwrap();
        assert_eq!(got, expected);

        // Same window again: deduplicated. Focus leaving X11 and returning: re-emitted.
        let set_active = |w: u32| {
            ctl.change_property32(PropMode::REPLACE, win, net_active, AtomEnum::WINDOW, &[w])
                .unwrap();
            ctl.flush().unwrap();
        };
        set_active(win);
        assert!(rx.recv_timeout(Duration::from_millis(200)).is_err());
        set_active(0);
        // Notifications carry no value; the state is read when they are processed.
        thread::sleep(Duration::from_millis(100));
        set_active(win);
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(2)).as_deref(),
            Ok(expected.as_str())
        );

        let t = Instant::now();
        drop(stop);
        assert!(handle.join().unwrap(), "run ended by stop");
        assert!(t.elapsed() < Duration::from_millis(500));
        let _ = ctl.destroy_window(win);
        let _ = ctl.flush();
    }

    #[test]
    fn wait_for_stop_times_out_or_wakes_on_stop() {
        let (stop, worker_stop) = UnixStream::pair().unwrap();
        worker_stop
            .set_read_timeout(Some(Duration::from_millis(1)))
            .unwrap();
        assert!(!wait_for_stop(&worker_stop));
        worker_stop
            .set_read_timeout(Some(RECONNECT_INTERVAL))
            .unwrap();
        let t = Instant::now();
        let waiter = thread::spawn(move || wait_for_stop(&worker_stop));
        thread::sleep(Duration::from_millis(20));
        drop(stop);
        assert!(waiter.join().unwrap());
        assert!(t.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn receiver_stays_connected_and_drop_is_prompt() {
        let w = ForegroundAppWatcher::start();
        // Give the thread a moment to connect (or fail) and block.
        thread::sleep(Duration::from_millis(100));
        assert!(matches!(
            w.receiver().try_recv(),
            Ok(_) | Err(crossbeam_channel::TryRecvError::Empty)
        ));
        let t = Instant::now();
        drop(w);
        assert!(
            t.elapsed() < Duration::from_secs(1),
            "drop took {:?}",
            t.elapsed()
        );
    }
}
