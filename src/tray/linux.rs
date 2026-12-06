//! Linux tray icon, desktop notifications, single-instance guard and X11 window icons.
//!
//! * Tray: a StatusNotifierItem (KDE/freedesktop SNI over D-Bus, via `ksni`) mirroring the
//!   Windows `Shell_NotifyIcon` behaviour — same tooltip, same context menu, the same dynamic
//!   battery glyph and the optional second battery-only item.
//! * Notifications: `org.freedesktop.Notifications.Notify` (via `zbus`), sent from a worker
//!   thread so the UI thread never blocks on D-Bus.
//! * Single instance: `flock` on `$XDG_RUNTIME_DIR/dsmaster.lock`; a second launch sends `show`
//!   over `$XDG_RUNTIME_DIR/dsmaster.sock` and exits, and the running instance turns that into
//!   [`TrayAction::ShowWindow`] (buffered until [`SystemTray::start`] registers a sender).
//! * Window icon: `_NET_WM_ICON` on X11 windows (Wayland windows take their icon from the
//!   `dsmaster` desktop entry instead).
//!
//! When no `StatusNotifierWatcher` is running (e.g. GNOME without the AppIndicator extension)
//! [`SystemTray::start`] still succeeds: notifications keep working, the item registers itself
//! automatically if a watcher appears later, and a single warning is logged. Until then there
//! is no tray icon to restore a hidden window from — relaunching DSMaster (single-instance
//! `show` request) is the only way back.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, TrySendError, bounded};
use ksni::blocking::{Handle as KsniHandle, TrayMethods};
use ksni::menu::{CheckmarkItem, MenuItem, StandardItem};
use parking_lot::{Condvar, Mutex};
use tracing::{debug, info, warn};
use zbus::zvariant::{Structure, Value};

use super::{TrayAction, TrayState, render_battery_icon_rgba};
use crate::emu::EmulationMode;

const APP_NAME: &str = "DSMaster";
/// Icon / desktop-entry id (`packaging/linux/dsmaster.desktop`, Wayland app_id).
pub(crate) const APP_ID: &str = "dsmaster";
const APP_ICON_SVG: &str = include_str!("../../assets/icon.svg");
/// Pixmap sizes offered to SNI hosts (they pick / scale the closest one).
const TRAY_ICON_SIZES: [u32; 4] = [22, 32, 48, 64];
/// Sizes written to `_NET_WM_ICON`.
const WINDOW_ICON_SIZES: [u32; 5] = [16, 32, 48, 64, 128];
/// Size of the app icon attached to notifications as `image-data`.
const NOTIFICATION_ICON_SIZE: u32 = 64;
const MAX_PENDING_NOTIFICATIONS: usize = 8;
/// Minimum delay between attempts to (re)create the tray item after a D-Bus failure.
const TRAY_RETRY_INTERVAL: Duration = Duration::from_secs(10);
/// Upper bound for a single notification D-Bus call.
const DBUS_CALL_TIMEOUT: Duration = Duration::from_secs(5);
/// How long `Drop` waits for a worker stuck in D-Bus I/O before detaching it.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);

const LOCK_FILE_NAME: &str = "dsmaster.lock";
const SOCKET_FILE_NAME: &str = "dsmaster.sock";
const SHOW_REQUEST: &str = "show";

// ---------------------------------------------------------------------------
// Worker threads
// ---------------------------------------------------------------------------

/// A named worker thread whose shutdown wait is bounded, so a D-Bus call stuck on an
/// unresponsive service can never hang the caller's `Drop` (and with it app exit).
struct WorkerThread {
    thread: Option<JoinHandle<()>>,
    done: Receiver<()>,
}

impl WorkerThread {
    fn spawn(name: &str, f: impl FnOnce() + Send + 'static) -> Option<Self> {
        let (done_tx, done) = bounded::<()>(0);
        let thread = thread::Builder::new()
            .name(name.to_owned())
            .spawn(move || {
                let _done = done_tx;
                f();
            })
            .map_err(|err| warn!("Failed to spawn {name} thread: {err}"))
            .ok()?;
        Some(Self {
            thread: Some(thread),
            done,
        })
    }

    /// Joins the thread once it signals completion, waiting at most `timeout`.
    fn join_bounded(&mut self, timeout: Duration) {
        let Some(thread) = self.thread.take() else {
            return;
        };
        if self.done.recv_timeout(timeout) == Err(RecvTimeoutError::Timeout) {
            let name = thread.thread().name().unwrap_or("worker").to_owned();
            warn!("{name} thread did not stop within {timeout:?}; detaching it");
            return;
        }
        let _ = thread.join();
    }
}

// ---------------------------------------------------------------------------
// Icon rendering
// ---------------------------------------------------------------------------

/// Renders `assets/icon.svg` into a `size`×`size` straight-alpha RGBA8 buffer.
pub(crate) fn render_app_icon_rgba(size: u32) -> Option<Vec<u8>> {
    let tree = resvg::usvg::Tree::from_str(APP_ICON_SVG, &resvg::usvg::Options::default()).ok()?;
    let mut pixmap = tiny_skia::Pixmap::new(size, size)?;
    let ts = tree.size();
    let scale = (size as f32 / ts.width().max(1.0)).min(size as f32 / ts.height().max(1.0));
    let tx = (size as f32 - ts.width() * scale) * 0.5;
    let ty = (size as f32 - ts.height() * scale) * 0.5;
    let tf = tiny_skia::Transform::from_scale(scale, scale).post_translate(tx, ty);
    resvg::render(&tree, tf, &mut pixmap.as_mut());
    Some(
        pixmap
            .pixels()
            .iter()
            .flat_map(|px| {
                let c = px.demultiply();
                [c.red(), c.green(), c.blue(), c.alpha()]
            })
            .collect(),
    )
}

/// Converts straight RGBA8 to the SNI pixmap format (ARGB32, network byte order).
fn rgba_to_argb_be(rgba: &[u8]) -> Vec<u8> {
    rgba.chunks_exact(4)
        .flat_map(|p| [p[3], p[0], p[1], p[2]])
        .collect()
}

/// Converts straight RGBA8 to `_NET_WM_ICON` CARDINALs (`0xAARRGGBB`, host order).
fn rgba_to_cardinals(rgba: &[u8]) -> impl Iterator<Item = u32> + '_ {
    rgba.chunks_exact(4).map(|p| {
        (u32::from(p[3]) << 24) | (u32::from(p[0]) << 16) | (u32::from(p[1]) << 8) | u32::from(p[2])
    })
}

fn app_tray_icons() -> Arc<Vec<ksni::Icon>> {
    static ICONS: OnceLock<Arc<Vec<ksni::Icon>>> = OnceLock::new();
    Arc::clone(ICONS.get_or_init(|| {
        let icons: Vec<ksni::Icon> = TRAY_ICON_SIZES
            .iter()
            .filter_map(|&size| {
                render_app_icon_rgba(size).map(|rgba| ksni::Icon {
                    width: size as i32,
                    height: size as i32,
                    data: rgba_to_argb_be(&rgba),
                })
            })
            .collect();
        if icons.is_empty() {
            // Never leave the item blank: fall back to the idle battery outline.
            return battery_tray_icons(None, false);
        }
        Arc::new(icons)
    }))
}

fn battery_tray_icons(battery_percent: Option<u8>, charging: bool) -> Arc<Vec<ksni::Icon>> {
    Arc::new(
        TRAY_ICON_SIZES
            .iter()
            .map(|&size| {
                let (w, h, rgba) = render_battery_icon_rgba(
                    size as usize,
                    size as usize,
                    battery_percent,
                    charging,
                );
                ksni::Icon {
                    width: w as i32,
                    height: h as i32,
                    data: rgba_to_argb_be(&rgba),
                }
            })
            .collect(),
    )
}

// ---------------------------------------------------------------------------
// App identity / window icon
// ---------------------------------------------------------------------------

/// Windows registers an AppUserModelID here; Linux identifies the app through the
/// `dsmaster` desktop entry / Wayland app_id, so there is nothing to do.
pub fn init_app_user_model_id() {}

/// Sets `_NET_WM_ICON` on an X11 window (`raw_hwnd` = X window id). Wayland surfaces have
/// no global id (`0`) and take their icon from the desktop entry, so `0` is a no-op.
pub fn apply_window_icon(raw_hwnd: isize) {
    let Ok(window) = u32::try_from(raw_hwnd) else {
        return;
    };
    if window == 0 {
        return;
    }
    let _ = thread::Builder::new()
        .name("ds-wm-icon".to_owned())
        .spawn(move || {
            if let Err(err) = set_net_wm_icon(window) {
                debug!("Failed to set _NET_WM_ICON on X11 window {window:#x}: {err}");
            }
        });
}

fn set_net_wm_icon(window: u32) -> Result<(), Box<dyn std::error::Error>> {
    use x11rb::connection::Connection as _;
    use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _, PropMode};
    use x11rb::wrapper::ConnectionExt as _;

    let mut data: Vec<u32> = Vec::new();
    for size in WINDOW_ICON_SIZES {
        if let Some(rgba) = render_app_icon_rgba(size) {
            data.push(size);
            data.push(size);
            data.extend(rgba_to_cardinals(&rgba));
        }
    }
    if data.is_empty() {
        return Err("icon rendering failed".into());
    }

    let (conn, _screen) = x11rb::connect(None)?;
    let atom = conn.intern_atom(false, b"_NET_WM_ICON")?.reply()?.atom;
    conn.change_property32(PropMode::REPLACE, window, atom, AtomEnum::CARDINAL, &data)?
        .check()?;
    conn.flush()?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Action delivery (tray menu + single-instance "show" requests)
// ---------------------------------------------------------------------------

struct ActionSink {
    tx: Option<Sender<TrayAction>>,
    pending_show: bool,
}

/// Where single-instance `show` requests go. They can arrive before the UI created the tray
/// (and with it the action channel), so one request is buffered until a sender registers.
static ACTION_SINK: Mutex<ActionSink> = Mutex::new(ActionSink {
    tx: None,
    pending_show: false,
});

fn deliver_show_request() {
    let mut sink = ACTION_SINK.lock();
    match sink
        .tx
        .as_ref()
        .map(|tx| tx.try_send(TrayAction::ShowWindow))
    {
        Some(Ok(())) | Some(Err(TrySendError::Full(_))) => {}
        Some(Err(TrySendError::Disconnected(_))) | None => {
            sink.tx = None;
            sink.pending_show = true;
        }
    }
}

/// Asks the UI to quit through the same path as the tray's Quit item (used for SIGTERM /
/// SIGINT). Returns `false` when no UI has registered yet.
pub fn request_quit() -> bool {
    let tx = ACTION_SINK.lock().tx.clone();
    tx.is_some_and(|tx| tx.send_timeout(TrayAction::Quit, Duration::from_secs(1)).is_ok())
}

fn register_action_sender(tx: &Sender<TrayAction>) {
    let mut sink = ACTION_SINK.lock();
    sink.tx = Some(tx.clone());
    if std::mem::take(&mut sink.pending_show) {
        let _ = tx.try_send(TrayAction::ShowWindow);
    }
}

fn unregister_action_sender(tx: &Sender<TrayAction>) {
    let mut sink = ACTION_SINK.lock();
    if sink.tx.as_ref().is_some_and(|cur| cur.same_channel(tx)) {
        sink.tx = None;
    }
}

// ---------------------------------------------------------------------------
// Single instance
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
struct InstancePaths {
    lock: PathBuf,
    socket: PathBuf,
    /// Private fallback directory that must be created/validated before use (no
    /// `XDG_RUNTIME_DIR`); `None` when the paths live in the runtime dir.
    private_dir: Option<PathBuf>,
}

impl InstancePaths {
    fn resolve() -> Self {
        let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
        // SAFETY: getuid never fails.
        let uid = unsafe { libc::getuid() };
        Self::for_runtime_dir(
            runtime.as_deref().filter(|p| p.is_absolute() && p.is_dir()),
            uid,
        )
    }

    fn for_runtime_dir(runtime_dir: Option<&Path>, uid: u32) -> Self {
        match runtime_dir {
            Some(dir) => Self {
                lock: dir.join(LOCK_FILE_NAME),
                socket: dir.join(SOCKET_FILE_NAME),
                private_dir: None,
            },
            // A per-user 0700 directory instead of predictable files directly in /tmp, so
            // another local user can't pre-create (and hold) the lock or plant the socket.
            None => {
                let dir = PathBuf::from(format!("/tmp/dsmaster-{uid}"));
                Self {
                    lock: dir.join(LOCK_FILE_NAME),
                    socket: dir.join(SOCKET_FILE_NAME),
                    private_dir: Some(dir),
                }
            }
        }
    }
}

/// Creates `dir` with mode 0700 if missing and verifies it is a real directory (not a
/// symlink) owned by us and inaccessible to others.
fn ensure_private_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    match std::fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    let meta = std::fs::symlink_metadata(dir)?;
    // SAFETY: getuid never fails.
    let uid = unsafe { libc::getuid() };
    if !meta.file_type().is_dir() || meta.uid() != uid || meta.mode() & 0o077 != 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "not a private directory owned by the current user",
        ));
    }
    Ok(())
}

/// Holds the instance lock and serves `show` requests from later launches.
pub struct SingleInstanceGuard {
    _lock: Option<File>,
    _listener: Option<InstanceListener>,
}

struct InstanceListener {
    socket_path: PathBuf,
    listener: Arc<UnixListener>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for InstanceListener {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        // Wakes the blocking accept() (Linux returns EINVAL for shut-down listeners).
        // SAFETY: the fd stays owned by `self.listener` for the duration of the call.
        unsafe {
            libc::shutdown(self.listener.as_raw_fd(), libc::SHUT_RDWR);
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

pub fn acquire_single_instance() -> Option<SingleInstanceGuard> {
    acquire_single_instance_at(&InstancePaths::resolve())
}

fn acquire_single_instance_at(paths: &InstancePaths) -> Option<SingleInstanceGuard> {
    if let Some(dir) = &paths.private_dir
        && let Err(err) = ensure_private_dir(dir)
    {
        warn!(
            "Unsafe or unusable instance directory {}: {err}; single-instance detection disabled",
            dir.display()
        );
        return Some(SingleInstanceGuard {
            _lock: None,
            _listener: None,
        });
    }
    let lock = match OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&paths.lock)
    {
        Ok(file) => file,
        Err(err) => {
            warn!(
                "Cannot open instance lock {}: {err}; single-instance detection disabled",
                paths.lock.display()
            );
            return Some(SingleInstanceGuard {
                _lock: None,
                _listener: None,
            });
        }
    };

    // SAFETY: valid open fd owned by `lock`.
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::EWOULDBLOCK) {
            wake_existing_instance(&paths.socket);
            return None;
        }
        warn!(
            "flock({}) failed: {err}; single-instance detection disabled",
            paths.lock.display()
        );
        // Without the lock we can't know the socket is stale — never replace another
        // instance's listener.
        return Some(SingleInstanceGuard {
            _lock: None,
            _listener: None,
        });
    }

    let listener = start_instance_listener(&paths.socket);
    Some(SingleInstanceGuard {
        _lock: Some(lock),
        _listener: listener,
    })
}

fn wake_existing_instance(socket: &Path) {
    let result = (|| -> std::io::Result<()> {
        let mut stream = UnixStream::connect(socket)?;
        stream.set_write_timeout(Some(Duration::from_secs(1)))?;
        stream.set_read_timeout(Some(Duration::from_secs(1)))?;
        stream.write_all(format!("{SHOW_REQUEST}\n").as_bytes())?;
        let _ = stream.shutdown(std::net::Shutdown::Write);
        let mut ack = [0u8; 8];
        let _ = stream.read(&mut ack);
        Ok(())
    })();
    match result {
        Ok(()) => info!("DSMaster is already running; asked it to show its window"),
        Err(err) => warn!(
            "DSMaster is already running but {} is unreachable: {err}",
            socket.display()
        ),
    }
}

fn start_instance_listener(socket: &Path) -> Option<InstanceListener> {
    // We hold the instance lock, so any existing socket file is stale.
    let _ = std::fs::remove_file(socket);
    let listener = match UnixListener::bind(socket) {
        Ok(l) => Arc::new(l),
        Err(err) => {
            warn!(
                "Cannot listen on {}: {err}; relaunching DSMaster won't restore the window",
                socket.display()
            );
            return None;
        }
    };
    let _ = std::fs::set_permissions(socket, std::fs::Permissions::from_mode(0o600));

    let stop = Arc::new(AtomicBool::new(false));
    let thread = {
        let listener = Arc::clone(&listener);
        let stop = Arc::clone(&stop);
        thread::Builder::new()
            .name("ds-instance".to_owned())
            .spawn(move || run_instance_listener(&listener, &stop))
            .ok()?
    };

    Some(InstanceListener {
        socket_path: socket.to_path_buf(),
        listener,
        stop,
        thread: Some(thread),
    })
}

fn run_instance_listener(listener: &UnixListener, stop: &AtomicBool) {
    loop {
        let accepted = listener.accept();
        if stop.load(Ordering::Acquire) {
            return;
        }
        match accepted {
            Ok((stream, _)) => handle_instance_client(stream),
            Err(err) if err.raw_os_error() == Some(libc::EINVAL) => return,
            Err(err) => {
                debug!("instance socket accept failed: {err}");
                // Back off on persistent errors (e.g. EMFILE) instead of spinning.
                thread::sleep(Duration::from_millis(200));
            }
        }
    }
}

fn handle_instance_client(mut stream: UnixStream) {
    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
    let mut buf = [0u8; 64];
    let mut len = 0usize;
    while len < buf.len() {
        match stream.read(&mut buf[len..]) {
            Ok(0) => break,
            Ok(n) => {
                len += n;
                if buf[..len].contains(&b'\n') {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    if parse_instance_request(&buf[..len]) == Some(SHOW_REQUEST) {
        deliver_show_request();
        let _ = stream.write_all(b"ok\n");
    }
}

fn parse_instance_request(raw: &[u8]) -> Option<&str> {
    let text = std::str::from_utf8(raw).ok()?;
    let line = text.lines().next()?.trim();
    (line == SHOW_REQUEST).then_some(SHOW_REQUEST)
}

// ---------------------------------------------------------------------------
// Desktop notifications
// ---------------------------------------------------------------------------

/// A freedesktop notification request.
#[derive(Debug, Clone)]
pub(crate) struct DesktopNotification {
    pub title: String,
    pub body: String,
    pub critical: bool,
    /// Straight RGBA8 image (`width`, `height`, pixels) sent as the `image-data` hint.
    /// Defaults to the rendered app icon when `None`.
    pub image: Option<(u32, u32, Vec<u8>)>,
    /// Expiry in milliseconds; `-1` lets the notification server decide.
    pub expire_ms: i32,
}

/// Session-bus connection plus the server's markup capability.
pub(crate) struct NotificationClient {
    conn: zbus::blocking::Connection,
    body_markup: bool,
}

impl NotificationClient {
    pub(crate) fn connect() -> zbus::Result<Self> {
        let conn = zbus::blocking::connection::Builder::session()?
            .method_timeout(DBUS_CALL_TIMEOUT)
            .build()?;
        let body_markup = conn
            .call_method(
                Some("org.freedesktop.Notifications"),
                "/org/freedesktop/Notifications",
                Some("org.freedesktop.Notifications"),
                "GetCapabilities",
                &(),
            )
            .ok()
            .and_then(|reply| reply.body().deserialize::<Vec<String>>().ok())
            .is_some_and(|caps| caps.iter().any(|c| c == "body-markup"));
        Ok(Self { conn, body_markup })
    }

    pub(crate) fn notify(&self, n: &DesktopNotification) -> zbus::Result<u32> {
        let mut hints: HashMap<&str, Value<'_>> = HashMap::new();
        hints.insert("urgency", Value::U8(if n.critical { 2 } else { 1 }));
        hints.insert("desktop-entry", Value::from(APP_ID));
        let image = n.image.clone().or_else(|| {
            render_app_icon_rgba(NOTIFICATION_ICON_SIZE)
                .map(|rgba| (NOTIFICATION_ICON_SIZE, NOTIFICATION_ICON_SIZE, rgba))
        });
        if let Some((w, h, rgba)) = image {
            hints.insert("image-data", image_data_value(w, h, rgba));
        }
        let body = if self.body_markup {
            escape_markup(&n.body)
        } else {
            n.body.clone()
        };
        let reply = self.conn.call_method(
            Some("org.freedesktop.Notifications"),
            "/org/freedesktop/Notifications",
            Some("org.freedesktop.Notifications"),
            "Notify",
            &(
                APP_NAME,
                0u32,
                APP_ID,
                n.title.as_str(),
                body.as_str(),
                Vec::<&str>::new(),
                hints,
                n.expire_ms,
            ),
        )?;
        reply.body().deserialize::<u32>()
    }
}

/// Builds the `(iiibiiay)` `image-data` struct from straight RGBA8 pixels.
fn image_data_value(width: u32, height: u32, rgba: Vec<u8>) -> Value<'static> {
    Value::Structure(Structure::from((
        width as i32,
        height as i32,
        (width * 4) as i32,
        true,
        8i32,
        4i32,
        rgba,
    )))
}

fn escape_markup(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Worker thread that owns the notification D-Bus connection.
struct Notifier {
    tx: Option<Sender<DesktopNotification>>,
    thread: Option<WorkerThread>,
}

impl Notifier {
    fn start() -> Self {
        let (tx, rx) = bounded::<DesktopNotification>(MAX_PENDING_NOTIFICATIONS);
        let thread = WorkerThread::spawn("ds-notify", move || run_notifier(&rx));
        Self {
            tx: thread.as_ref().map(|_| tx),
            thread,
        }
    }

    fn send(&self, n: DesktopNotification) {
        if let Some(tx) = &self.tx
            && let Err(TrySendError::Full(_)) = tx.try_send(n)
        {
            debug!("notification queue full; dropping notification");
        }
    }
}

impl Drop for Notifier {
    fn drop(&mut self) {
        self.tx = None;
        if let Some(thread) = self.thread.as_mut() {
            thread.join_bounded(SHUTDOWN_TIMEOUT);
        }
    }
}

fn run_notifier(rx: &Receiver<DesktopNotification>) {
    let mut client: Option<NotificationClient> = None;
    let mut warned = false;
    for n in rx.iter() {
        if client.is_none() {
            match NotificationClient::connect() {
                Ok(c) => client = Some(c),
                Err(err) => {
                    if !std::mem::replace(&mut warned, true) {
                        warn!("Desktop notifications unavailable (session bus): {err}");
                    }
                    continue;
                }
            }
        }
        if let Some(c) = client.as_ref()
            && let Err(err) = c.notify(&n)
        {
            if !std::mem::replace(&mut warned, true) {
                warn!("org.freedesktop.Notifications.Notify failed: {err}");
            }
            // Reconnect next time (the bus or the notification daemon may have restarted).
            client = None;
        }
    }
}

// ---------------------------------------------------------------------------
// StatusNotifierItem
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TrayRole {
    /// The always-present item (app icon, or the battery glyph when not separate).
    Main,
    /// Extra battery-only item shown when `separate_battery_icon` and a controller is connected.
    Battery,
}

/// What a tray item currently shows.
#[derive(Clone)]
struct TrayView {
    state: TrayState,
    icons: Arc<Vec<ksni::Icon>>,
}

struct DsTray {
    role: TrayRole,
    view: TrayView,
    tx: Sender<TrayAction>,
}

static WATCHER_OFFLINE_LOGGED: AtomicBool = AtomicBool::new(false);

impl DsTray {
    fn send(&self, action: TrayAction) {
        let _ = self.tx.try_send(action);
    }
}

impl ksni::Tray for DsTray {
    fn id(&self) -> String {
        match self.role {
            TrayRole::Main => APP_ID.to_owned(),
            TrayRole::Battery => format!("{APP_ID}-battery"),
        }
    }

    fn category(&self) -> ksni::Category {
        ksni::Category::Hardware
    }

    fn title(&self) -> String {
        self.view.state.tooltip()
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        self.view.icons.as_ref().clone()
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip {
            title: self.view.state.tooltip(),
            ..Default::default()
        }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        self.send(TrayAction::ShowWindow);
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        build_menu(&self.view.state)
    }

    fn watcher_online(&self) {
        if self.role == TrayRole::Main {
            TRAY_HOST_ONLINE.store(true, Ordering::Release);
            info!("StatusNotifierWatcher is online; DSMaster tray icon registered");
        }
    }

    fn watcher_offline(&self, reason: ksni::OfflineReason) -> bool {
        if self.role == TrayRole::Main {
            TRAY_HOST_ONLINE.store(false, Ordering::Release);
        }
        if self.role == TrayRole::Main && !WATCHER_OFFLINE_LOGGED.swap(true, Ordering::AcqRel) {
            warn!(
                "No StatusNotifierWatcher ({reason:?}): the DSMaster tray icon is unavailable until \
                 one appears (GNOME needs the AppIndicator extension). Relaunch DSMaster to \
                 restore a hidden window."
            );
        }
        // Keep the service alive so the item registers once a watcher shows up.
        true
    }
}

/// Set while the main tray item is registered with a StatusNotifierWatcher.
static TRAY_HOST_ONLINE: AtomicBool = AtomicBool::new(false);
/// Set once a `SystemTray` has been started in this process.
static TRAY_STARTED: AtomicBool = AtomicBool::new(false);
/// Signalled after the first registration attempt of the main item finished (either way).
static FIRST_REGISTRATION: (Mutex<bool>, Condvar) = (Mutex::new(false), Condvar::new());
/// Upper bound on how long `tray_host_available` waits for that first attempt.
const FIRST_REGISTRATION_WAIT: Duration = Duration::from_secs(2);

fn mark_first_registration_done() {
    let (done, cv) = &FIRST_REGISTRATION;
    *done.lock() = true;
    cv.notify_all();
}

/// Whether a system-tray host currently shows DSMaster's icon, i.e. whether a window hidden to
/// the tray can be brought back from it.
///
/// Right after start-up the first registration may still be in flight (e.g. "start minimized"
/// hides on the first frame); in that case this waits briefly for its outcome. Returns `false`
/// if no tray was started.
pub fn tray_host_available() -> bool {
    if !TRAY_STARTED.load(Ordering::Acquire) {
        return false;
    }
    let (done, cv) = &FIRST_REGISTRATION;
    let mut guard = done.lock();
    if !*guard {
        let _ = cv.wait_while_for(&mut guard, |d| !*d, FIRST_REGISTRATION_WAIT);
    }
    TRAY_HOST_ONLINE.load(Ordering::Acquire)
}

/// Builds the context menu, identical in items, order, check and enabled states to the
/// Windows tray menu.
fn build_menu(state: &TrayState) -> Vec<MenuItem<DsTray>> {
    fn action_item(label: &str, action: TrayAction) -> MenuItem<DsTray> {
        StandardItem {
            label: label.to_owned(),
            activate: Box::new(move |t: &mut DsTray| t.send(action)),
            ..Default::default()
        }
        .into()
    }
    fn check_item(
        label: &str,
        checked: bool,
        enabled: bool,
        action: TrayAction,
    ) -> MenuItem<DsTray> {
        CheckmarkItem {
            label: label.to_owned(),
            checked,
            enabled,
            activate: Box::new(move |t: &mut DsTray| t.send(action)),
            ..Default::default()
        }
        .into()
    }

    let show_label = if state.window_visible {
        "Hide to Tray"
    } else {
        "Show DSMaster"
    };
    let mode = |label: &str, m: EmulationMode| {
        check_item(
            label,
            state.emulation == m,
            true,
            TrayAction::SetEmulation(m),
        )
    };

    vec![
        action_item(show_label, TrayAction::ToggleVisibility),
        MenuItem::Separator,
        mode("Mode: Off (Passthrough)", EmulationMode::None),
        mode("Mode: Xbox 360", EmulationMode::Xbox360),
        mode("Mode: DualShock 4", EmulationMode::DualShock4),
        mode("Mode: DualSense", EmulationMode::DualSense),
        MenuItem::Separator,
        check_item(
            "Cloak Physical Controller",
            state.cloak_enabled,
            state.hidhide_available,
            TrayAction::ToggleCloak,
        ),
        MenuItem::Separator,
        action_item("Quit DSMaster", TrayAction::Quit),
    ]
}

/// Battery glyph key: `(percent, charging)`, idle outline while nothing is connected.
type BatteryKey = (Option<u8>, bool);

/// Mirrors the Windows `sync_tray_icons` decision: which icons the items show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct IconPlan {
    /// `None` → app icon, `Some(key)` → battery glyph.
    main: Option<BatteryKey>,
    /// Battery glyph of the separate battery item, if it should exist.
    battery_item: Option<BatteryKey>,
}

fn plan_icons(state: &TrayState) -> IconPlan {
    let connected = state.connected_count > 0;
    let key = if connected {
        (state.battery_percent, state.battery_charging)
    } else {
        (None, false)
    };
    let separate = state.separate_battery_icon;
    IconPlan {
        main: (!separate).then_some(key),
        battery_item: (separate && connected).then_some(key),
    }
}

enum TrayMsg {
    Refresh,
    Shutdown,
}

pub struct SystemTray {
    tx: Sender<TrayAction>,
    state: Arc<Mutex<TrayState>>,
    worker_tx: Sender<TrayMsg>,
    worker: WorkerThread,
    notifier: Notifier,
}

impl SystemTray {
    pub fn start(tx: Sender<TrayAction>, initial_state: TrayState) -> Option<Self> {
        let state = Arc::new(Mutex::new(initial_state));
        let (worker_tx, worker_rx) = bounded::<TrayMsg>(1);

        let worker = {
            let tx = tx.clone();
            let state = Arc::clone(&state);
            WorkerThread::spawn("ds-tray", move || run_tray_worker(tx, state, worker_rx))?
        };

        register_action_sender(&tx);
        TRAY_STARTED.store(true, Ordering::Release);
        Some(Self {
            tx,
            state,
            worker_tx,
            worker,
            notifier: Notifier::start(),
        })
    }

    /// Stores the new state and asks the tray worker to refresh; never blocks on D-Bus.
    pub fn update_state(&self, next: TrayState) {
        {
            let mut cur = self.state.lock();
            if *cur == next {
                return;
            }
            *cur = next;
        }
        // A full queue already holds a pending refresh, which reads the latest state.
        let _ = self.worker_tx.try_send(TrayMsg::Refresh);
    }

    pub fn show_notification(
        &self,
        title: impl Into<String>,
        body: impl Into<String>,
        warning: bool,
    ) {
        self.notifier.send(DesktopNotification {
            title: title.into(),
            body: body.into(),
            critical: warning,
            image: None,
            expire_ms: -1,
        });
    }
}

impl Drop for SystemTray {
    fn drop(&mut self) {
        unregister_action_sender(&self.tx);
        let _ = self
            .worker_tx
            .send_timeout(TrayMsg::Shutdown, SHUTDOWN_TIMEOUT);
        self.worker.join_bounded(SHUTDOWN_TIMEOUT);
    }
}

/// One spawned SNI item and what it currently shows.
struct LiveItem {
    handle: KsniHandle<DsTray>,
    icon_key: Option<BatteryKey>,
    state: TrayState,
}

impl LiveItem {
    fn spawn(
        role: TrayRole,
        tx: &Sender<TrayAction>,
        state: &TrayState,
        icon_key: Option<BatteryKey>,
    ) -> Option<Self> {
        let tray = DsTray {
            role,
            view: TrayView {
                state: state.clone(),
                icons: icons_for(icon_key),
            },
            tx: tx.clone(),
        };
        match tray.assume_sni_available(true).spawn() {
            Ok(handle) => Some(Self {
                handle,
                icon_key,
                state: state.clone(),
            }),
            Err(err) => {
                if !WATCHER_OFFLINE_LOGGED.swap(true, Ordering::AcqRel) {
                    warn!(
                        "Tray icon unavailable ({err}); notifications still work. Relaunch \
                         DSMaster to restore a hidden window."
                    );
                }
                None
            }
        }
    }

    fn sync(&mut self, state: &TrayState, icon_key: Option<BatteryKey>) {
        if self.state == *state && self.icon_key == icon_key {
            return;
        }
        let icons = (self.icon_key != icon_key).then(|| icons_for(icon_key));
        let next_state = state.clone();
        self.handle.update(move |t| {
            t.view.state = next_state;
            if let Some(icons) = icons {
                t.view.icons = icons;
            }
        });
        self.state = state.clone();
        self.icon_key = icon_key;
    }

    fn shutdown(self) {
        self.handle.shutdown().wait();
    }
}

fn icons_for(key: Option<BatteryKey>) -> Arc<Vec<ksni::Icon>> {
    match key {
        None => app_tray_icons(),
        Some((pct, charging)) => battery_tray_icons(pct, charging),
    }
}

fn run_tray_worker(tx: Sender<TrayAction>, state: Arc<Mutex<TrayState>>, rx: Receiver<TrayMsg>) {
    let mut main: Option<LiveItem> = None;
    let mut battery: Option<LiveItem> = None;
    let mut last_spawn_attempt: Option<Instant> = None;

    loop {
        let snapshot = state.lock().clone();
        let plan = plan_icons(&snapshot);

        // Spawning only fails without a usable session bus; retry (rate-limited) on changes.
        if main.is_none() && last_spawn_attempt.is_none_or(|t| t.elapsed() >= TRAY_RETRY_INTERVAL) {
            last_spawn_attempt = Some(Instant::now());
            // ksni registers with the watcher synchronously inside `spawn()` and reports a
            // missing watcher through `watcher_offline` (which clears the flag); `watcher_online`
            // only fires on a later reconnect, so assume success up front.
            TRAY_HOST_ONLINE.store(true, Ordering::Release);
            main = LiveItem::spawn(TrayRole::Main, &tx, &snapshot, plan.main);
            if main.is_none() {
                TRAY_HOST_ONLINE.store(false, Ordering::Release);
            }
            mark_first_registration_done();
        }
        if let Some(item) = main.as_mut() {
            item.sync(&snapshot, plan.main);
        }

        match (
            plan.battery_item.filter(|_| main.is_some()),
            battery.as_mut(),
        ) {
            (Some(key), Some(item)) => item.sync(&snapshot, Some(key)),
            (Some(key), None) => {
                battery = LiveItem::spawn(TrayRole::Battery, &tx, &snapshot, Some(key));
            }
            (None, Some(_)) => {
                if let Some(item) = battery.take() {
                    item.shutdown();
                }
            }
            (None, None) => {}
        }

        // Without a registered item (e.g. no session bus yet during early autostart), wake up
        // on our own to retry instead of waiting for the next state change.
        let msg = if main.is_none() {
            match rx.recv_timeout(TRAY_RETRY_INTERVAL) {
                Err(crossbeam_channel::RecvTimeoutError::Timeout) => continue,
                other => other.map_err(|_| ()),
            }
        } else {
            rx.recv().map_err(|_| ())
        };
        match msg {
            Ok(TrayMsg::Refresh) => {}
            Ok(TrayMsg::Shutdown) | Err(()) => break,
        }
    }

    if let Some(item) = battery.take() {
        item.shutdown();
    }
    if let Some(item) = main.take() {
        item.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> TrayState {
        TrayState {
            window_visible: true,
            emulation: EmulationMode::DualShock4,
            cloak_enabled: true,
            hidhide_available: false,
            connected_count: 1,
            battery_percent: Some(40),
            battery_charging: false,
            separate_battery_icon: false,
        }
    }

    #[test]
    fn icon_plan_matches_windows_tray_logic() {
        let mut st = state();
        assert_eq!(
            plan_icons(&st),
            IconPlan {
                main: Some((Some(40), false)),
                battery_item: None
            }
        );
        st.separate_battery_icon = true;
        assert_eq!(
            plan_icons(&st),
            IconPlan {
                main: None,
                battery_item: Some((Some(40), false))
            }
        );
        st.connected_count = 0;
        assert_eq!(
            plan_icons(&st),
            IconPlan {
                main: None,
                battery_item: None
            }
        );
        st.separate_battery_icon = false;
        assert_eq!(
            plan_icons(&st),
            IconPlan {
                main: Some((None, false)),
                battery_item: None
            }
        );
    }

    #[test]
    fn menu_matches_windows_context_menu() {
        let menu = build_menu(&state());
        let shape: Vec<String> = menu
            .iter()
            .map(|item| match item {
                MenuItem::Standard(s) => format!("std:{}:{}", s.label, s.enabled),
                MenuItem::Checkmark(c) => format!("chk:{}:{}:{}", c.label, c.checked, c.enabled),
                MenuItem::Separator => "sep".to_owned(),
                _ => "other".to_owned(),
            })
            .collect();
        assert_eq!(
            shape,
            [
                "std:Hide to Tray:true",
                "sep",
                "chk:Mode: Off (Passthrough):false:true",
                "chk:Mode: Xbox 360:false:true",
                "chk:Mode: DualShock 4:true:true",
                "chk:Mode: DualSense:false:true",
                "sep",
                "chk:Cloak Physical Controller:true:false",
                "sep",
                "std:Quit DSMaster:true",
            ]
        );
    }

    #[test]
    fn menu_actions_reach_the_channel() {
        let (tx, rx) = bounded(8);
        let mut tray = DsTray {
            role: TrayRole::Main,
            view: TrayView {
                state: state(),
                icons: Arc::new(Vec::new()),
            },
            tx,
        };
        let menu = build_menu(&tray.view.state);
        for item in &menu {
            match item {
                MenuItem::Standard(s) => (s.activate)(&mut tray),
                MenuItem::Checkmark(c) => (c.activate)(&mut tray),
                _ => {}
            }
        }
        ksni::Tray::activate(&mut tray, 0, 0);
        let got: Vec<TrayAction> = rx.try_iter().collect();
        assert_eq!(
            got,
            [
                TrayAction::ToggleVisibility,
                TrayAction::SetEmulation(EmulationMode::None),
                TrayAction::SetEmulation(EmulationMode::Xbox360),
                TrayAction::SetEmulation(EmulationMode::DualShock4),
                TrayAction::SetEmulation(EmulationMode::DualSense),
                TrayAction::ToggleCloak,
                TrayAction::Quit,
                TrayAction::ShowWindow,
            ]
        );
    }

    #[test]
    fn app_icon_renders_to_argb_pixmaps() {
        let icons = app_tray_icons();
        assert_eq!(icons.len(), TRAY_ICON_SIZES.len());
        for (icon, size) in icons.iter().zip(TRAY_ICON_SIZES) {
            assert_eq!((icon.width, icon.height), (size as i32, size as i32));
            assert_eq!(icon.data.len(), (size * size * 4) as usize);
            assert!(icon.data.chunks_exact(4).any(|p| p[0] == 255));
        }
        let rgba = [1u8, 2, 3, 4];
        assert_eq!(rgba_to_argb_be(&rgba), [4, 1, 2, 3]);
        assert_eq!(rgba_to_cardinals(&rgba).next(), Some(0x0401_0203));
    }

    #[test]
    fn instance_paths_prefer_runtime_dir() {
        let p = InstancePaths::for_runtime_dir(Some(Path::new("/run/user/1000")), 1000);
        assert_eq!(p.lock, PathBuf::from("/run/user/1000/dsmaster.lock"));
        assert_eq!(p.socket, PathBuf::from("/run/user/1000/dsmaster.sock"));
        let p = InstancePaths::for_runtime_dir(None, 42);
        assert_eq!(p.lock, PathBuf::from("/tmp/dsmaster-42/dsmaster.lock"));
        assert_eq!(p.socket, PathBuf::from("/tmp/dsmaster-42/dsmaster.sock"));
        assert_eq!(p.private_dir, Some(PathBuf::from("/tmp/dsmaster-42")));
    }

    #[test]
    fn parses_show_requests_only() {
        assert_eq!(parse_instance_request(b"show\n"), Some("show"));
        assert_eq!(parse_instance_request(b" show \r\nextra"), Some("show"));
        assert_eq!(parse_instance_request(b"quit\n"), None);
        assert_eq!(parse_instance_request(b"\xff"), None);
    }

    #[test]
    fn markup_is_escaped() {
        assert_eq!(escape_markup("a<b>&c"), "a&lt;b&gt;&amp;c");
    }

    /// End-to-end: a second "launch" is refused and its show request is buffered until a
    /// sender registers, then delivered as `ShowWindow`.
    #[test]
    fn second_instance_show_request_is_buffered_and_delivered() {
        let dir =
            std::env::temp_dir().join(format!("dsmaster-instance-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let paths = InstancePaths::for_runtime_dir(Some(&dir), 0);

        let guard = acquire_single_instance_at(&paths).expect("first instance gets the lock");
        assert!(guard._listener.is_some());
        assert!(
            acquire_single_instance_at(&paths).is_none(),
            "second instance must be refused"
        );

        // The listener processes the request asynchronously; wait for it to be buffered.
        let mut buffered = false;
        for _ in 0..100 {
            if ACTION_SINK.lock().pending_show {
                buffered = true;
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert!(
            buffered,
            "show request should be buffered before a sender exists"
        );

        let (tx, rx) = bounded(4);
        register_action_sender(&tx);
        assert_eq!(rx.try_recv(), Ok(TrayAction::ShowWindow));

        // With a sender registered, requests are delivered directly.
        assert!(acquire_single_instance_at(&paths).is_none());
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(2)),
            Ok(TrayAction::ShowWindow)
        );
        unregister_action_sender(&tx);

        drop(guard);
        assert!(!paths.socket.exists(), "socket removed on drop");
        // The lock is free again once the guard is gone.
        let again = acquire_single_instance_at(&paths).expect("lock released on drop");
        drop(again);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn registered_sni_items() -> Vec<String> {
        let conn = zbus::blocking::Connection::session().expect("session bus");
        let proxy = zbus::blocking::fdo::PropertiesProxy::builder(&conn)
            .destination("org.kde.StatusNotifierWatcher")
            .unwrap()
            .path("/StatusNotifierWatcher")
            .unwrap()
            .build()
            .unwrap();
        let iface = zbus::names::InterfaceName::try_from("org.kde.StatusNotifierWatcher").unwrap();
        let value = proxy
            .get(iface, "RegisteredStatusNotifierItems")
            .expect("watcher property");
        Vec::<String>::try_from(value).unwrap_or_default()
    }

    /// Live desktop test (needs a session bus with a StatusNotifierWatcher and a notification
    /// daemon): `cargo test live_tray -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn live_tray_items_and_notification() {
        let own = |items: &[String]| {
            let prefix = format!("org.kde.StatusNotifierItem-{}-", std::process::id());
            items.iter().filter(|i| i.starts_with(&prefix)).count()
        };
        let (tx, _rx) = bounded(16);
        let mut st = state();
        let tray = SystemTray::start(tx, st.clone()).expect("tray starts");
        thread::sleep(Duration::from_millis(800));
        assert_eq!(own(&registered_sni_items()), 1, "main item registered");

        st.separate_battery_icon = true;
        tray.update_state(st.clone());
        thread::sleep(Duration::from_millis(800));
        assert_eq!(own(&registered_sni_items()), 2, "battery item added");

        st.connected_count = 0;
        tray.update_state(st.clone());
        thread::sleep(Duration::from_millis(800));
        assert_eq!(own(&registered_sni_items()), 1, "battery item removed");

        let client = NotificationClient::connect().expect("notification client");
        let id = client
            .notify(&DesktopNotification {
                title: "DSMaster test".to_owned(),
                body: "Direct notification <test> & check".to_owned(),
                critical: false,
                image: None,
                expire_ms: -1,
            })
            .expect("Notify succeeds");
        assert!(id > 0);
        tray.show_notification("DSMaster test", "Queued warning notification", true);
        thread::sleep(Duration::from_millis(500));
        drop(tray);
        thread::sleep(Duration::from_millis(500));
        assert_eq!(own(&registered_sni_items()), 0, "items removed on drop");
    }

    /// Run inside a bare bus: `dbus-run-session -- cargo test live_no_watcher -- --ignored`.
    #[test]
    #[ignore]
    fn live_no_watcher_still_starts_and_shuts_down() {
        let (tx, _rx) = bounded(16);
        let mut st = state();
        let tray = SystemTray::start(tx, st.clone()).expect("tray starts without a watcher");
        st.separate_battery_icon = true;
        tray.update_state(st);
        tray.show_notification("DSMaster test", "no daemon", false);
        thread::sleep(Duration::from_millis(500));
        assert!(WATCHER_OFFLINE_LOGGED.load(Ordering::Acquire));
        let started = Instant::now();
        drop(tray);
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "drop must not hang"
        );
    }
}
