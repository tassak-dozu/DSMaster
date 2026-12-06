//! Native show/hide of the main window on Linux (for hide-to-tray).
//!
//! * **X11** (`raw` is the X11 window id): hiding withdraws the window (ICCCM: unmap plus a
//!   synthetic `UnmapNotify` to the root window), so it disappears from the taskbar just like
//!   `ShowWindow(SW_HIDE)` on Windows. Showing maps it again, raises it and asks the window
//!   manager to activate it via `_NET_ACTIVE_WINDOW` (source indication "pager", which WMs
//!   honour without focus-stealing prevention). These rare operations use a short-lived
//!   connection; the frequent "is it hidden?" query uses one lazily opened connection and a
//!   short cache because the UI asks on every frame.
//! * **Wayland** (`raw == 0`): xdg-shell gives a client no way to unmap its own toplevel
//!   and keep it, and GPUI exits its event loop when the last window closes, so a toplevel
//!   cannot be "hidden to tray". [`hide`] / [`show`] return `false` and the caller falls back
//!   to minimizing / activating through GPUI (see `DsMasterView::hide_to_tray`).

use std::error::Error;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use tracing::{debug, warn};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ClientMessageEvent, ConfigureWindowAux, ConnectionExt as _, EventMask,
    MapState, StackMode, UNMAP_NOTIFY_EVENT, UnmapNotifyEvent,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

/// How long a hidden/minimized query result is reused.
const STATE_CACHE_TTL: Duration = Duration::from_millis(200);
/// `_NET_ACTIVE_WINDOW` source indication: request from a pager / taskbar / tray.
const SOURCE_PAGER: u32 = 2;

type X11Result<T> = Result<T, Box<dyn Error>>;

/// Last `(window, queried_at, hidden)` answer of [`is_minimized_or_hidden`].
static STATE_CACHE: Mutex<Option<(u32, Instant, bool)>> = Mutex::new(None);

#[inline]
fn x11_window(raw: isize) -> Option<u32> {
    (raw > 0 && raw <= u32::MAX as isize).then_some(raw as u32)
}

/// Whether a system-tray host (StatusNotifierWatcher) is available to bring a hidden window
/// back. When it is not, hiding falls back to minimizing so the window stays reachable from
/// the taskbar / dock.
///
/// MERGE: temporary shim — replace the body with `crate::tray::tray_host_available()` once
/// the desktop agent's tray module exposes it.
pub fn tray_host_available() -> bool {
    true
}

/// Whether the window is withdrawn/unmapped or iconified (`_NET_WM_STATE_HIDDEN`).
/// Always `false` on Wayland, where the caller tracks hide-to-tray state itself.
pub fn is_minimized_or_hidden(raw: isize) -> bool {
    let Some(win) = x11_window(raw) else {
        return false;
    };

    let now = Instant::now();
    if let Some((cached_win, at, hidden)) = *STATE_CACHE.lock()
        && cached_win == win
        && now.duration_since(at) < STATE_CACHE_TTL
    {
        return hidden;
    }

    let hidden = query_hidden(win).unwrap_or_else(|e| {
        debug!(error = %e, "X11 window state query failed");
        false
    });
    *STATE_CACHE.lock() = Some((win, now, hidden));
    hidden
}

/// Withdraws the X11 window. Returns `false` when there is no native way to hide the window
/// (Wayland) or the request failed, so the caller can fall back to minimizing.
pub fn hide(raw: isize) -> bool {
    let Some(win) = x11_window(raw) else {
        return false;
    };
    invalidate_state_cache();
    match with_short_connection(|conn| withdraw(conn, win)) {
        Ok(()) => true,
        Err(e) => {
            warn!(error = %e, "failed to hide X11 window");
            false
        }
    }
}

/// Maps, raises and activates the X11 window. Returns `false` on Wayland or failure.
pub fn show(raw: isize) -> bool {
    let Some(win) = x11_window(raw) else {
        return false;
    };
    invalidate_state_cache();
    match with_short_connection(|conn| map_and_activate(conn, win)) {
        Ok(()) => true,
        Err(e) => {
            warn!(error = %e, "failed to show X11 window");
            false
        }
    }
}

fn invalidate_state_cache() {
    *STATE_CACHE.lock() = None;
}

fn with_short_connection<R>(f: impl FnOnce(&RustConnection) -> X11Result<R>) -> X11Result<R> {
    let (conn, _screen) = x11rb::connect(None)?;
    let out = f(&conn)?;
    conn.sync()?;
    Ok(out)
}

fn intern(conn: &impl Connection, name: &[u8]) -> X11Result<Atom> {
    Ok(conn.intern_atom(false, name)?.reply()?.atom)
}

fn root_of(conn: &impl Connection, win: u32) -> X11Result<u32> {
    Ok(conn.get_geometry(win)?.reply()?.root)
}

fn withdraw(conn: &impl Connection, win: u32) -> X11Result<()> {
    let root = root_of(conn, win)?;
    conn.unmap_window(win)?;
    // ICCCM 4.1.4: a client withdrawing its window also sends a synthetic UnmapNotify to the
    // root so reparenting window managers drop it from their taskbar immediately.
    let ev = UnmapNotifyEvent {
        response_type: UNMAP_NOTIFY_EVENT,
        sequence: 0,
        event: root,
        window: win,
        from_configure: false,
    };
    conn.send_event(
        false,
        root,
        EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
        ev,
    )?;
    Ok(())
}

fn map_and_activate(conn: &impl Connection, win: u32) -> X11Result<()> {
    let root = root_of(conn, win)?;
    conn.map_window(win)?;
    conn.configure_window(win, &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE))?;
    let net_active = intern(conn, b"_NET_ACTIVE_WINDOW")?;
    let ev = ClientMessageEvent::new(
        32,
        win,
        net_active,
        [SOURCE_PAGER, x11rb::CURRENT_TIME, 0, 0, 0],
    );
    conn.send_event(
        false,
        root,
        EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
        ev,
    )?;
    Ok(())
}

/// Finds this process's top-level X11 window with the given `WM_CLASS` (GPUI's `app_id`),
/// preferring one titled `title`. GPUI's X11 backend does not implement `HasWindowHandle`,
/// so the main window's id is looked up through the server instead (once, at startup:
/// GPUI has mapped the window and synchronised with the server by then).
///
/// Returns `0` (behave like Wayland: minimize instead of hide) when nothing matches.
pub fn find_own_x11_window(app_id: &str, title: &str) -> isize {
    match with_short_connection(|conn| search_own_window(conn, app_id, title)) {
        Ok(Some(win)) => {
            debug!(window = format_args!("{win:#x}"), "found main X11 window");
            win as isize
        }
        Ok(None) => {
            warn!("main X11 window not found; hide-to-tray will minimize instead");
            0
        }
        Err(e) => {
            warn!(error = %e, "X11 window lookup failed; hide-to-tray will minimize instead");
            0
        }
    }
}

fn search_own_window(conn: &impl Connection, app_id: &str, title: &str) -> X11Result<Option<u32>> {
    let pid = std::process::id();
    let net_wm_pid = intern(conn, b"_NET_WM_PID")?;
    let net_wm_name = intern(conn, b"_NET_WM_NAME")?;

    // Top-level candidates: children of each root, plus their children (the client window
    // sits inside the frame once a reparenting window manager has picked it up).
    let mut candidates = Vec::new();
    for screen in &conn.setup().roots {
        let top = conn.query_tree(screen.root)?.reply()?.children;
        let cookies = top
            .iter()
            .map(|&w| conn.query_tree(w))
            .collect::<Result<Vec<_>, _>>()?;
        candidates.extend_from_slice(&top);
        for cookie in cookies {
            // Windows can vanish between the two requests; skip them.
            if let Ok(tree) = cookie.reply() {
                candidates.extend(tree.children);
            }
        }
    }

    let pid_cookies = candidates
        .iter()
        .map(|&w| conn.get_property(false, w, net_wm_pid, AtomEnum::CARDINAL, 0, 1))
        .collect::<Result<Vec<_>, _>>()?;
    let mut fallback = None;
    for (&win, cookie) in candidates.iter().zip(pid_cookies) {
        let Ok(reply) = cookie.reply() else { continue };
        if reply.value32().and_then(|mut v| v.next()) != Some(pid) {
            continue;
        }
        let Ok(Some(class)) = x11rb::properties::WmClass::get(conn, win)?.reply() else {
            continue;
        };
        if class.instance() != app_id.as_bytes() && class.class() != app_id.as_bytes() {
            continue;
        }
        let name = conn
            .get_property(false, win, net_wm_name, AtomEnum::ANY, 0, 256)?
            .reply()
            .map(|r| r.value)
            .unwrap_or_default();
        if name == title.as_bytes() {
            return Ok(Some(win));
        }
        fallback.get_or_insert(win);
    }
    Ok(fallback)
}

struct QueryConnection {
    conn: RustConnection,
    net_wm_state: Atom,
    net_wm_state_hidden: Atom,
}

fn query_connection() -> Option<&'static QueryConnection> {
    static CONN: OnceLock<Option<QueryConnection>> = OnceLock::new();
    CONN.get_or_init(|| {
        let open = || -> X11Result<QueryConnection> {
            let (conn, _screen) = x11rb::connect(None)?;
            let net_wm_state = intern(&conn, b"_NET_WM_STATE")?;
            let net_wm_state_hidden = intern(&conn, b"_NET_WM_STATE_HIDDEN")?;
            Ok(QueryConnection {
                conn,
                net_wm_state,
                net_wm_state_hidden,
            })
        };
        open()
            .map_err(|e| warn!(error = %e, "cannot open X11 connection for window state queries"))
            .ok()
    })
    .as_ref()
}

fn query_hidden(win: u32) -> X11Result<bool> {
    let Some(q) = query_connection() else {
        return Ok(false);
    };
    let attrs = q.conn.get_window_attributes(win)?.reply()?;
    if attrs.map_state != MapState::VIEWABLE {
        return Ok(true);
    }
    let prop = q
        .conn
        .get_property(false, win, q.net_wm_state, AtomEnum::ATOM, 0, 64)?
        .reply()?;
    Ok(prop
        .value32()
        .is_some_and(|mut atoms| atoms.any(|a| a == q.net_wm_state_hidden)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wayland_and_invalid_ids_have_no_native_window() {
        assert_eq!(x11_window(0), None);
        assert_eq!(x11_window(-5), None);
        assert_eq!(x11_window(u32::MAX as isize + 1), None);
        assert_eq!(x11_window(0x0480_0003), Some(0x0480_0003));
        // No X11 calls are made for Wayland windows.
        assert!(!hide(0));
        assert!(!show(0));
        assert!(!is_minimized_or_hidden(0));
    }

    /// Live round trip against a real X server: `cargo test -- --ignored x11_hide_show`
    /// (needs `DISPLAY`, e.g. XWayland).
    #[test]
    #[ignore = "needs an X11 display"]
    fn x11_hide_show_round_trip() {
        use x11rb::protocol::xproto::{CreateWindowAux, WindowClass};
        use x11rb::wrapper::ConnectionExt as _;

        let (conn, screen_num) = x11rb::connect(None).expect("DISPLAY not reachable");
        let screen = &conn.setup().roots[screen_num];
        let win = conn.generate_id().unwrap();
        conn.create_window(
            x11rb::COPY_DEPTH_FROM_PARENT,
            win,
            screen.root,
            0,
            0,
            200,
            120,
            0,
            WindowClass::INPUT_OUTPUT,
            0,
            &CreateWindowAux::new().background_pixel(screen.black_pixel),
        )
        .unwrap();
        conn.change_property8(
            x11rb::protocol::xproto::PropMode::REPLACE,
            win,
            AtomEnum::WM_NAME,
            AtomEnum::STRING,
            b"dsmaster-native-window-test",
        )
        .unwrap();
        conn.map_window(win).unwrap();
        conn.sync().unwrap();

        let raw = win as isize;
        let wait_for = |want_hidden: bool| {
            for _ in 0..40 {
                invalidate_state_cache();
                if is_minimized_or_hidden(raw) == want_hidden {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            false
        };

        assert!(wait_for(false), "window never became visible");
        assert!(hide(raw));
        assert!(wait_for(true), "window still visible after hide");
        assert!(show(raw));
        assert!(wait_for(false), "window still hidden after show");

        conn.destroy_window(win).unwrap();
        conn.sync().unwrap();
    }
}
