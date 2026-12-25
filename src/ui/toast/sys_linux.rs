//! Linux presentation of the toast banner + chime playback.
//!
//! * Banner: an override-redirect, 32-bit ARGB X11 window (native X11, or XWayland on Wayland
//!   sessions) placed in the top-right corner of the primary monitor's work area, animated
//!   with the same slide + fade timing as the Windows layered window. Each toast runs on its
//!   own thread with its own X connection; a newer toast replaces the active one.
//!   Without a reachable X display or a compositing manager (needed for per-pixel alpha) the
//!   rendered banner is sent as a freedesktop notification image instead.
//! * Chime: the embedded WAV (scaled by the volume) is written to `$XDG_RUNTIME_DIR` and played
//!   with `pw-play`, falling back to `paplay`; at most one playback runs at a time.

use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use tracing::{debug, warn};
use wayland_client::protocol::{
    wl_buffer, wl_compositor, wl_pointer, wl_registry, wl_seat, wl_shm, wl_shm_pool, wl_surface,
};
use wayland_client::{
    Connection as WlConnection, Dispatch, Proxy, QueueHandle, WEnum, delegate_noop,
};
use wayland_protocols::wp::fractional_scale::v1::client::{
    wp_fractional_scale_manager_v1, wp_fractional_scale_v1,
};
use wayland_protocols::wp::viewporter::client::{wp_viewport, wp_viewporter};
use wayland_protocols_wlr::layer_shell::v1::client::{zwlr_layer_shell_v1, zwlr_layer_surface_v1};
use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::randr::ConnectionExt as _;
use x11rb::protocol::xproto::{
    AtomEnum, ChangeWindowAttributesAux, ColormapAlloc, ConfigureWindowAux, ConnectionExt as _,
    CreateWindowAux, EventMask, ImageFormat, ImageOrder, PropMode, Screen, VisualClass,
    WindowClass,
};
use x11rb::wrapper::ConnectionExt as _;

use super::*;
use crate::tray::{DesktopNotification, send_desktop_notification};

/// Upper bound for one chime playback before the player is stopped.
const CHIME_MAX_DURATION: Duration = Duration::from_secs(10);
const CHIME_POLL_INTERVAL: Duration = Duration::from_millis(100);

/// Bumped by every toast; a toast thread exits as soon as it is no longer the newest.
static TOAST_GENERATION: AtomicU64 = AtomicU64::new(0);

// ---------------------------------------------------------------------------
// Chime
// ---------------------------------------------------------------------------

struct Playback {
    generation: u64,
    child: Child,
    player: &'static str,
}

/// The single in-flight chime player (replaced — like `PlaySoundW` — by a newer chime).
static PLAYBACK: Mutex<Option<Playback>> = Mutex::new(None);
static PLAYBACK_GENERATION: AtomicU64 = AtomicU64::new(0);
const PLAYERS: [&str; 2] = ["pw-play", "paplay"];

/// Plays the embedded notification chime asynchronously at `volume_percent` (0..=100).
pub fn play_notify_sound(volume_percent: u8) {
    let vol = volume_percent.min(100);
    if vol == 0 {
        return;
    }
    let generation = PLAYBACK_GENERATION.fetch_add(1, Ordering::AcqRel) + 1;
    let _ = thread::Builder::new()
        .name("ds-chime".to_owned())
        .spawn(move || run_chime(vol, generation));
}

fn chime_path() -> PathBuf {
    match std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from) {
        Some(dir) if dir.is_absolute() && dir.is_dir() => dir.join("dsmaster-notify.wav"),
        // SAFETY: getuid never fails.
        _ => {
            std::env::temp_dir().join(format!("dsmaster-notify-{}.wav", unsafe { libc::getuid() }))
        }
    }
}

fn stop_playback(slot: &mut Option<Playback>) {
    if let Some(mut old) = slot.take() {
        let _ = old.child.kill();
        let _ = old.child.wait();
    }
}

fn spawn_player(players: &[&'static str], path: &std::path::Path) -> Option<(Child, &'static str)> {
    players.iter().find_map(|&player| {
        Command::new(player)
            .arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map(|child| (child, player))
            .map_err(|err| debug!("{player} unavailable: {err}"))
            .ok()
    })
}

fn run_chime(vol: u8, generation: u64) {
    let path = chime_path();
    {
        let mut slot = PLAYBACK.lock();
        if PLAYBACK_GENERATION.load(Ordering::Acquire) != generation {
            return; // A newer chime superseded this one before it started.
        }
        // Stop the previous player before rewriting the file it may still be reading.
        stop_playback(&mut slot);
        let wav = scale_wav_pcm16(NOTIFY_WAV_BYTES, vol);
        let written = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&path)
            .and_then(|mut f| f.write_all(&wav));
        if let Err(err) = written {
            debug!("Cannot write chime to {}: {err}", path.display());
            return;
        }
        let Some((child, player)) = spawn_player(&PLAYERS, &path) else {
            warn_once_no_player();
            return;
        };
        *slot = Some(Playback {
            generation,
            child,
            player,
        });
    }

    // Reap the player (or fall back to `paplay` if `pw-play` failed) without holding the lock.
    let started = Instant::now();
    loop {
        thread::sleep(CHIME_POLL_INTERVAL);
        let mut slot = PLAYBACK.lock();
        let Some(current) = slot.as_mut().filter(|p| p.generation == generation) else {
            return; // Replaced (and reaped) by a newer chime.
        };
        match current.child.try_wait() {
            Ok(None) if started.elapsed() < CHIME_MAX_DURATION => continue,
            Ok(Some(status)) if !status.success() && current.player == PLAYERS[0] => {
                // pw-play exists but PipeWire is not usable: retry through PulseAudio.
                *slot = spawn_player(&PLAYERS[1..], &path).map(|(child, player)| Playback {
                    generation,
                    child,
                    player,
                });
                if slot.is_none() {
                    return;
                }
            }
            Ok(Some(_)) | Err(_) => {
                *slot = None;
                return;
            }
            Ok(None) => {
                stop_playback(&mut slot);
                return;
            }
        }
    }
}

fn warn_once_no_player() {
    static WARNED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if !WARNED.swap(true, Ordering::AcqRel) {
        warn!(
            "Notification sounds are muted: neither pw-play (PipeWire) nor paplay (PulseAudio) is installed"
        );
    }
}

// ---------------------------------------------------------------------------
// Pure helpers (geometry, scaling, pixel conversion)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Rect {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

impl Rect {
    fn right(self) -> i32 {
        self.x + self.w
    }
    fn bottom(self) -> i32 {
        self.y + self.h
    }
}

/// Clips the primary monitor to the desktop work area (`_NET_WORKAREA`, which excludes
/// panels) so the banner never lands under a top panel. Falls back to the monitor if the
/// two don't overlap meaningfully.
fn clip_to_work_area(monitor: Rect, work_area: Option<Rect>) -> Rect {
    let Some(wa) = work_area else {
        return monitor;
    };
    let x = monitor.x.max(wa.x);
    let y = monitor.y.max(wa.y);
    let right = monitor.right().min(wa.right());
    let bottom = monitor.bottom().min(wa.bottom());
    if right - x < monitor.w / 2 || bottom - y < monitor.h / 2 {
        return monitor;
    }
    Rect {
        x,
        y,
        w: right - x,
        h: bottom - y,
    }
}

/// Resting top-left position of a `width`-wide banner in `work` (same margins as Windows).
fn toast_rest_position(work: Rect, width: i32, scale: f32) -> (i32, i32) {
    (
        work.right() - width - (MARGIN_RIGHT_LOGICAL * scale).round() as i32,
        work.y + (MARGIN_TOP_LOGICAL * scale).round() as i32,
    )
}

/// Banner scale: the Windows base factor (1.25 at 96 DPI) times the X resource DPI ratio
/// (HiDPI desktops) times the user's 50–200% scale setting.
fn toast_scale(scale_percent: u16, xft_dpi: Option<f32>) -> f32 {
    let dpi_ratio = xft_dpi
        .filter(|d| d.is_finite() && *d > 0.0)
        .map_or(1.0, |d| (d / 96.0).clamp(1.0, 4.0));
    1.25 * dpi_ratio * (scale_percent.clamp(50, 200) as f32 / 100.0)
}

/// Extracts `Xft.dpi` from the root window's `RESOURCE_MANAGER` string.
fn parse_xft_dpi(resources: &str) -> Option<f32> {
    resources.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        (key.trim() == "Xft.dpi").then(|| value.trim().parse::<f32>().ok())?
    })
}

/// Converts tiny-skia premultiplied RGBA into an X11 32-bit ZPixmap (premultiplied ARGB in
/// the server's byte order), applying the whole-window fade `alpha` like Windows'
/// `SourceConstantAlpha`.
fn premultiplied_to_x11(src: &[u8], alpha: u8, msb_first: bool, out: &mut Vec<u8>) {
    out.clear();
    out.reserve(src.len());
    let a = u16::from(alpha);
    let fade = |c: u8| ((u16::from(c) * a + 127) / 255) as u8;
    for px in src.chunks_exact(4) {
        let (r, g, b, al) = (fade(px[0]), fade(px[1]), fade(px[2]), fade(px[3]));
        if msb_first {
            out.extend_from_slice(&[al, r, g, b]);
        } else {
            out.extend_from_slice(&[b, g, r, al]);
        }
    }
}

/// Rows per `PutImage` so each request stays under the server's maximum request size.
fn rows_per_put_image(max_request_bytes: usize, width: usize) -> usize {
    const PUT_IMAGE_HEADER: usize = 24;
    let row = (width * 4).max(1);
    (max_request_bytes.saturating_sub(PUT_IMAGE_HEADER) / row).max(1)
}

fn sleep_ms_for(elapsed_ms: f32) -> u64 {
    if elapsed_ms >= ENTER_MS && elapsed_ms < ENTER_MS + HOLD_MS - 40.0 {
        30
    } else {
        16
    }
}

/// Blits a premultiplied RGBA8 banner (`src_w`×`src_h`) into a wider `dst_w`×`dst_h`
/// premultiplied ARGB8888 (little-endian `[b, g, r, a]`) Wayland shm frame at horizontal
/// offset `offset_x`, applying whole-window fade `alpha`. Pixels outside `0..dst_w` are
/// clipped cleanly against the screen edge during slide-in/slide-out.
fn blit_premultiplied_to_wayland_argb(
    src: &[u8],
    src_w: usize,
    src_h: usize,
    dst_w: usize,
    dst_h: usize,
    offset_x: i32,
    alpha: u8,
    out: &mut Vec<u8>,
) {
    out.clear();
    out.resize(dst_w * dst_h * 4, 0);
    if alpha == 0 || src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 {
        return;
    }
    let a = u16::from(alpha);
    let fade = |c: u8| ((u16::from(c) * a + 127) / 255) as u8;
    let copy_h = src_h.min(dst_h);
    let x_start_src = if offset_x < 0 {
        (-offset_x) as usize
    } else {
        0
    };
    let x_start_dst = if offset_x > 0 { offset_x as usize } else { 0 };
    if x_start_src >= src_w || x_start_dst >= dst_w {
        return;
    }
    let copy_w = (src_w - x_start_src).min(dst_w - x_start_dst);
    for y in 0..copy_h {
        let src_row = (y * src_w + x_start_src) * 4;
        let dst_row = (y * dst_w + x_start_dst) * 4;
        for x in 0..copy_w {
            let s = src_row + x * 4;
            let d = dst_row + x * 4;
            out[d] = fade(src[s + 2]);
            out[d + 1] = fade(src[s + 1]);
            out[d + 2] = fade(src[s]);
            out[d + 3] = fade(src[s + 3]);
        }
    }
}

// ---------------------------------------------------------------------------
// Wayland layer-shell popup (native Wayland: KWin, Sway, Hyprland, River, ...)
// ---------------------------------------------------------------------------

struct WlToastState {
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    layer_shell: Option<zwlr_layer_shell_v1::ZwlrLayerShellV1>,
    viewporter: Option<wp_viewporter::WpViewporter>,
    fractional_scale_mgr: Option<wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1>,
    pointer: Option<wl_pointer::WlPointer>,
    configured_serial: Option<u32>,
    preferred_fractional_scale: Option<u32>,
    preferred_buffer_scale: Option<i32>,
    buffer_busy: [bool; 2],
    closed: bool,
    dismissed: bool,
}

impl WlToastState {
    fn new() -> Self {
        Self {
            compositor: None,
            shm: None,
            layer_shell: None,
            viewporter: None,
            fractional_scale_mgr: None,
            pointer: None,
            configured_serial: None,
            preferred_fractional_scale: None,
            preferred_buffer_scale: None,
            buffer_busy: [false; 2],
            closed: false,
            dismissed: false,
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for WlToastState {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &WlConnection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_compositor" => {
                    state.compositor =
                        Some(registry.bind(name, version.min(6), qh, ()));
                }
                "wl_shm" => {
                    state.shm = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "zwlr_layer_shell_v1" => {
                    state.layer_shell =
                        Some(registry.bind(name, version.min(4), qh, ()));
                }
                "wp_viewporter" => {
                    state.viewporter = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "wp_fractional_scale_manager_v1" => {
                    state.fractional_scale_mgr =
                        Some(registry.bind(name, version.min(1), qh, ()));
                }
                "wl_seat" if state.pointer.is_none() => {
                    let _seat: wl_seat::WlSeat =
                        registry.bind(name, version.min(7), qh, ());
                }
                _ => {}
            }
        }
    }
}

delegate_noop!(WlToastState: ignore wl_compositor::WlCompositor);
delegate_noop!(WlToastState: ignore wl_shm::WlShm);
delegate_noop!(WlToastState: ignore wl_shm_pool::WlShmPool);
delegate_noop!(WlToastState: ignore zwlr_layer_shell_v1::ZwlrLayerShellV1);
delegate_noop!(WlToastState: ignore wp_viewporter::WpViewporter);
delegate_noop!(WlToastState: ignore wp_viewport::WpViewport);
delegate_noop!(WlToastState: ignore wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1);

impl Dispatch<wl_surface::WlSurface, ()> for WlToastState {
    fn event(
        state: &mut Self,
        _: &wl_surface::WlSurface,
        event: wl_surface::Event,
        _: &(),
        _: &WlConnection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_surface::Event::PreferredBufferScale { factor } = event {
            if factor > 0 {
                state.preferred_buffer_scale = Some(factor);
            }
        }
    }
}

impl Dispatch<wp_fractional_scale_v1::WpFractionalScaleV1, ()> for WlToastState {
    fn event(
        state: &mut Self,
        _: &wp_fractional_scale_v1::WpFractionalScaleV1,
        event: wp_fractional_scale_v1::Event,
        _: &(),
        _: &WlConnection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event {
            if scale > 0 {
                state.preferred_fractional_scale = Some(scale);
            }
        }
    }
}

impl Dispatch<zwlr_layer_surface_v1::ZwlrLayerSurfaceV1, ()> for WlToastState {
    fn event(
        state: &mut Self,
        layer_surface: &zwlr_layer_surface_v1::ZwlrLayerSurfaceV1,
        event: zwlr_layer_surface_v1::Event,
        _: &(),
        _: &WlConnection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_layer_surface_v1::Event::Configure { serial, .. } => {
                layer_surface.ack_configure(serial);
                state.configured_serial = Some(serial);
            }
            zwlr_layer_surface_v1::Event::Closed => {
                state.closed = true;
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_buffer::WlBuffer, usize> for WlToastState {
    fn event(
        state: &mut Self,
        _: &wl_buffer::WlBuffer,
        event: wl_buffer::Event,
        slot: &usize,
        _: &WlConnection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_buffer::Event::Release = event {
            if let Some(busy) = state.buffer_busy.get_mut(*slot) {
                *busy = false;
            }
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for WlToastState {
    fn event(
        state: &mut Self,
        seat: &wl_seat::WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &WlConnection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        } = event
        {
            if caps.contains(wl_seat::Capability::Pointer) && state.pointer.is_none() {
                state.pointer = Some(seat.get_pointer(qh, ()));
            }
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for WlToastState {
    fn event(
        state: &mut Self,
        _: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &WlConnection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_pointer::Event::Button {
            state: WEnum::Value(wl_pointer::ButtonState::Pressed),
            ..
        } = event
        {
            state.dismissed = true;
        }
    }
}

fn create_wayland_shm_file(size: usize) -> XResult<File> {
    let name = c"dsmaster-toast";
    // SAFETY: `memfd_create` with a static C string and `MFD_CLOEXEC` is memory-safe.
    let fd = unsafe { libc::memfd_create(name.as_ptr(), libc::MFD_CLOEXEC) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    // SAFETY: `fd` is a freshly created owned file descriptor.
    let owned = unsafe { OwnedFd::from_raw_fd(fd) };
    let file = File::from(owned);
    file.set_len(size as u64)?;
    Ok(file)
}

/// Renders and animates the toast natively on Wayland using `zwlr_layer_shell_v1`
/// (`Layer::Overlay`, anchored top-right, zero keyboard focus steal). Returns `Err` if
/// Wayland or `zwlr_layer_shell_v1` is unavailable (e.g. GNOME Wayland).
fn run_wayland_toast(payload: &ToastPayload, generation: u64) -> XResult<()> {
    let conn = WlConnection::connect_to_env()?;
    let mut event_queue = conn.new_event_queue::<WlToastState>();
    let qh = event_queue.handle();
    let display = conn.display();
    let _registry = display.get_registry(&qh, ());

    let mut state = WlToastState::new();
    event_queue.roundtrip(&mut state)?;

    let compositor = state
        .compositor
        .clone()
        .ok_or("wl_compositor unavailable")?;
    let shm = state.shm.clone().ok_or("wl_shm unavailable")?;
    let layer_shell = state
        .layer_shell
        .clone()
        .ok_or("zwlr_layer_shell_v1 unavailable")?;

    let user_scale = 1.25 * (payload.scale_percent.clamp(50, 200) as f32 / 100.0);
    let logical_banner_w = (CANVAS_W * user_scale).round().max(1.0) as u32;
    let logical_banner_h = (CANVAS_H * user_scale).round().max(1.0) as u32;
    let margin_right_logical = (MARGIN_RIGHT_LOGICAL * user_scale).round().max(0.0) as u32;
    let margin_top_logical = (MARGIN_TOP_LOGICAL * user_scale).round().max(0.0) as i32;
    // Extending the transparent surface all the way to the right screen edge lets the banner
    // slide smoothly in and out without per-frame `set_margin` configure roundtrips.
    let surf_logical_w = logical_banner_w + margin_right_logical;
    let surf_logical_h = logical_banner_h;

    let surface = compositor.create_surface(&qh, ());
    let viewport = state
        .viewporter
        .as_ref()
        .map(|vp| vp.get_viewport(&surface, &qh, ()));
    let fractional_scale = state
        .fractional_scale_mgr
        .as_ref()
        .map(|fs| fs.get_fractional_scale(&surface, &qh, ()));

    let layer_surface = layer_shell.get_layer_surface(
        &surface,
        None,
        zwlr_layer_shell_v1::Layer::Overlay,
        "dsmaster-toast".to_owned(),
        &qh,
        (),
    );
    layer_surface.set_anchor(
        zwlr_layer_surface_v1::Anchor::Top | zwlr_layer_surface_v1::Anchor::Right,
    );
    layer_surface.set_exclusive_zone(0);
    layer_surface.set_keyboard_interactivity(zwlr_layer_surface_v1::KeyboardInteractivity::None);
    layer_surface.set_size(surf_logical_w, surf_logical_h);
    layer_surface.set_margin(margin_top_logical, 0, 0, 0);
    surface.commit();

    // Wait for initial configure + preferred scale from the compositor.
    event_queue.roundtrip(&mut state)?;
    if state.configured_serial.is_none() {
        event_queue.roundtrip(&mut state)?;
    }
    if state.closed {
        return Ok(());
    }

    let (display_scale, use_viewport) = if let (Some(frac), Some(_)) =
        (state.preferred_fractional_scale, viewport.as_ref())
    {
        ((frac as f32 / 120.0).clamp(1.0, 4.0), true)
    } else if let Some(int_scale) = state.preferred_buffer_scale {
        (f32::from(int_scale.clamp(1, 4) as u16), false)
    } else {
        (1.0, viewport.is_some())
    };

    let render_scale = user_scale * display_scale;
    let pixmap = render_toast_pixmap(payload, render_scale).ok_or("toast rendering failed")?;
    let (buf_w, buf_h) = if use_viewport {
        if let Some(vp) = &viewport {
            vp.set_destination(surf_logical_w as i32, surf_logical_h as i32);
        }
        (
            (surf_logical_w as f32 * display_scale).round().max(1.0) as u32,
            pixmap.height().max(1),
        )
    } else {
        let int_scale = display_scale.round().clamp(1.0, 4.0) as i32;
        if surface.version() >= 3 {
            surface.set_buffer_scale(int_scale);
        }
        (
            surf_logical_w * int_scale as u32,
            surf_logical_h * int_scale as u32,
        )
    };

    let stride = (buf_w * 4) as i32;
    let frame_bytes = (buf_w as usize) * (buf_h as usize) * 4;
    let shm_file = create_wayland_shm_file(frame_bytes * 2)?;
    let pool = shm.create_pool(shm_file.as_fd(), (frame_bytes * 2) as i32, &qh, ());
    let buffers = [
        pool.create_buffer(
            0,
            buf_w as i32,
            buf_h as i32,
            stride,
            wl_shm::Format::Argb8888,
            &qh,
            0usize,
        ),
        pool.create_buffer(
            frame_bytes as i32,
            buf_w as i32,
            buf_h as i32,
            stride,
            wl_shm::Format::Argb8888,
            &qh,
            1usize,
        ),
    ];

    let slide_px = SLIDE_DISTANCE_LOGICAL * render_scale;
    let mut frame_buf = Vec::with_capacity(frame_bytes);
    let mut shown: Option<(u8, i32)> = None;
    let mut next_slot = 0usize;
    let started = Instant::now();

    let result = (|| -> XResult<()> {
        loop {
            // Drain any pending Wayland events (buffer release, pointer clicks, closed) without blocking.
            let _ = event_queue.dispatch_pending(&mut state);
            if let Some(guard) = conn.prepare_read() {
                let mut pfd = libc::pollfd {
                    fd: guard.connection_fd().as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                // SAFETY: valid single pollfd with timeout 0 (non-blocking).
                let ready = unsafe { libc::poll(&mut pfd, 1, 0) };
                if ready > 0 && (pfd.revents & libc::POLLIN) != 0 {
                    let _ = guard.read();
                    let _ = event_queue.dispatch_pending(&mut state);
                } else {
                    drop(guard);
                }
            }

            if state.closed
                || state.dismissed
                || TOAST_GENERATION.load(Ordering::Acquire) != generation
            {
                return Ok(());
            }

            let elapsed = started.elapsed().as_secs_f32() * 1000.0;
            if elapsed >= TOTAL_MS {
                return Ok(());
            }

            let (alpha, offset_x) = animation_frame(elapsed, slide_px);
            if shown != Some((alpha, offset_x)) {
                let slot = if !state.buffer_busy[next_slot] {
                    next_slot
                } else if !state.buffer_busy[1 - next_slot] {
                    1 - next_slot
                } else {
                    next_slot
                };
                blit_premultiplied_to_wayland_argb(
                    pixmap.data(),
                    pixmap.width() as usize,
                    pixmap.height() as usize,
                    buf_w as usize,
                    buf_h as usize,
                    offset_x,
                    alpha,
                    &mut frame_buf,
                );
                shm_file.write_all_at(&frame_buf, (slot * frame_bytes) as u64)?;
                state.buffer_busy[slot] = true;
                surface.attach(Some(&buffers[slot]), 0, 0);
                if surface.version() >= 4 {
                    surface.damage_buffer(0, 0, buf_w as i32, buf_h as i32);
                } else {
                    surface.damage(0, 0, surf_logical_w as i32, surf_logical_h as i32);
                }
                surface.commit();
                conn.flush()?;
                next_slot = 1 - slot;
                shown = Some((alpha, offset_x));
            }

            thread::sleep(Duration::from_millis(sleep_ms_for(elapsed)));
        }
    })();

    layer_surface.destroy();
    if let Some(fs) = fractional_scale {
        fs.destroy();
    }
    if let Some(vp) = viewport {
        vp.destroy();
    }
    if let Some(ptr) = state.pointer.take() {
        ptr.release();
    }
    for buf in &buffers {
        buf.destroy();
    }
    pool.destroy();
    surface.destroy();
    let _ = conn.flush();
    result
}

// ---------------------------------------------------------------------------
// X11 popup
// ---------------------------------------------------------------------------

type XResult<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

fn find_argb_visual(screen: &Screen) -> Option<u32> {
    screen
        .allowed_depths
        .iter()
        .filter(|d| d.depth == 32)
        .flat_map(|d| d.visuals.iter())
        .find(|v| {
            v.class == VisualClass::TRUE_COLOR
                && v.red_mask == 0x00ff_0000
                && v.green_mask == 0x0000_ff00
                && v.blue_mask == 0x0000_00ff
        })
        .map(|v| v.visual_id)
}

fn intern(conn: &impl Connection, name: &[u8]) -> XResult<u32> {
    Ok(conn.intern_atom(false, name)?.reply()?.atom)
}

fn has_compositing_manager(conn: &impl Connection, screen_num: usize) -> XResult<bool> {
    let atom = intern(conn, format!("_NET_WM_CM_S{screen_num}").as_bytes())?;
    Ok(conn.get_selection_owner(atom)?.reply()?.owner != x11rb::NONE)
}

fn read_xft_dpi(conn: &impl Connection, root: u32) -> Option<f32> {
    let reply = conn
        .get_property(
            false,
            root,
            AtomEnum::RESOURCE_MANAGER,
            AtomEnum::STRING,
            0,
            1 << 16,
        )
        .ok()?
        .reply()
        .ok()?;
    parse_xft_dpi(std::str::from_utf8(&reply.value).ok()?)
}

fn primary_monitor(conn: &impl Connection, screen: &Screen) -> Rect {
    let root_rect = Rect {
        x: 0,
        y: 0,
        w: i32::from(screen.width_in_pixels),
        h: i32::from(screen.height_in_pixels),
    };
    let monitors = conn
        .randr_get_monitors(screen.root, true)
        .ok()
        .and_then(|c| c.reply().ok())
        .map(|r| r.monitors)
        .unwrap_or_default();
    monitors
        .iter()
        .find(|m| m.primary)
        .or_else(|| monitors.iter().find(|m| m.x == 0 && m.y == 0))
        .or_else(|| monitors.first())
        .filter(|m| m.width > 0 && m.height > 0)
        .map_or(root_rect, |m| Rect {
            x: i32::from(m.x),
            y: i32::from(m.y),
            w: i32::from(m.width),
            h: i32::from(m.height),
        })
}

fn net_work_area(conn: &impl Connection, root: u32) -> Option<Rect> {
    let atom = intern(conn, b"_NET_WORKAREA").ok()?;
    let reply = conn
        .get_property(false, root, atom, AtomEnum::CARDINAL, 0, 4)
        .ok()?
        .reply()
        .ok()?;
    let v: Vec<u32> = reply.value32()?.collect();
    (v.len() >= 4 && v[2] > 0 && v[3] > 0).then(|| Rect {
        x: v[0] as i32,
        y: v[1] as i32,
        w: v[2] as i32,
        h: v[3] as i32,
    })
}

fn put_image_rows(
    conn: &impl Connection,
    drawable: u32,
    gc: u32,
    width: u16,
    height: u16,
    data: &[u8],
) -> XResult<()> {
    let row_bytes = usize::from(width) * 4;
    let rows = rows_per_put_image(conn.maximum_request_bytes(), usize::from(width));
    let mut y = 0usize;
    while y < usize::from(height) {
        let n = rows.min(usize::from(height) - y);
        conn.put_image(
            ImageFormat::Z_PIXMAP,
            drawable,
            gc,
            width,
            n as u16,
            0,
            y as i16,
            0,
            32,
            &data[y * row_bytes..(y + n) * row_bytes],
        )?;
        y += n;
    }
    Ok(())
}

/// Shows the banner; an error (no X display, no ARGB visual or compositor) means the caller
/// should fall back to a desktop notification.
fn run_x11_toast(payload: &ToastPayload, generation: u64) -> XResult<()> {
    let (conn, screen_num) = x11rb::connect(None)?;
    let screen = conn
        .setup()
        .roots
        .get(screen_num)
        .ok_or("X11 screen missing")?
        .clone();
    let visual = find_argb_visual(&screen).ok_or("no 32-bit ARGB visual")?;
    if !has_compositing_manager(&conn, screen_num)? {
        return Err("no compositing manager".into());
    }

    let scale = toast_scale(payload.scale_percent, read_xft_dpi(&conn, screen.root));
    let pixmap = render_toast_pixmap(payload, scale).ok_or("toast rendering failed")?;
    let width = u16::try_from(pixmap.width()).map_err(|_| "toast too wide")?;
    let height = u16::try_from(pixmap.height()).map_err(|_| "toast too tall")?;

    let work = clip_to_work_area(
        primary_monitor(&conn, &screen),
        net_work_area(&conn, screen.root),
    );
    let (rest_x, rest_y) = toast_rest_position(work, i32::from(width), scale);
    let slide_px = SLIDE_DISTANCE_LOGICAL * scale;
    let msb_first = conn.setup().image_byte_order == ImageOrder::MSB_FIRST;

    let colormap = conn.generate_id()?;
    conn.create_colormap(ColormapAlloc::NONE, colormap, screen.root, visual)?;
    let window = conn.generate_id()?;
    conn.create_window(
        32,
        window,
        screen.root,
        (rest_x + slide_px.round() as i32) as i16,
        rest_y as i16,
        width,
        height,
        0,
        WindowClass::INPUT_OUTPUT,
        visual,
        &CreateWindowAux::new()
            .background_pixel(0)
            .border_pixel(0)
            .colormap(colormap)
            .override_redirect(1)
            .event_mask(EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE),
    )?;
    let back = conn.generate_id()?;
    conn.create_pixmap(32, back, window, width, height)?;
    let gc = conn.generate_id()?;
    conn.create_gc(gc, back, &Default::default())?;

    let result = (|| -> XResult<()> {
        let net_wm_window_type = intern(&conn, b"_NET_WM_WINDOW_TYPE")?;
        let notification_type = intern(&conn, b"_NET_WM_WINDOW_TYPE_NOTIFICATION")?;
        conn.change_property32(
            PropMode::REPLACE,
            window,
            net_wm_window_type,
            AtomEnum::ATOM,
            &[notification_type],
        )?;
        conn.change_property8(
            PropMode::REPLACE,
            window,
            AtomEnum::WM_CLASS,
            AtomEnum::STRING,
            b"dsmaster\0DSMaster\0",
        )?;
        conn.change_property8(
            PropMode::REPLACE,
            window,
            AtomEnum::WM_NAME,
            AtomEnum::STRING,
            b"DSMaster",
        )?;

        let mut frame = Vec::new();
        let mut shown: Option<(u8, i32)> = None;
        let mut apply_frame = |alpha: u8, offset_x: i32| -> XResult<()> {
            if shown.map(|(a, _)| a) != Some(alpha) {
                premultiplied_to_x11(pixmap.data(), alpha, msb_first, &mut frame);
                put_image_rows(&conn, back, gc, width, height, &frame)?;
                conn.clear_area(false, window, 0, 0, 0, 0)?;
            }
            if shown.map(|(_, x)| x) != Some(offset_x) {
                conn.configure_window(window, &ConfigureWindowAux::new().x(rest_x + offset_x))?;
            }
            shown = Some((alpha, offset_x));
            conn.flush()?;
            Ok(())
        };

        conn.change_window_attributes(
            window,
            &ChangeWindowAttributesAux::new().background_pixmap(back),
        )?;
        apply_frame(0, slide_px.round() as i32)?;
        conn.map_window(window)?;
        conn.flush()?;

        let started = Instant::now();
        loop {
            while let Some(event) = conn.poll_for_event()? {
                if let Event::ButtonRelease(ev) = event
                    && (ev.detail == 1 || ev.detail == 3)
                {
                    return Ok(());
                }
            }
            if TOAST_GENERATION.load(Ordering::Acquire) != generation {
                return Ok(()); // Replaced by a newer toast.
            }
            let elapsed = started.elapsed().as_secs_f32() * 1000.0;
            if elapsed >= TOTAL_MS {
                return Ok(());
            }
            let (alpha, offset_x) = animation_frame(elapsed, slide_px);
            apply_frame(alpha, offset_x)?;
            thread::sleep(Duration::from_millis(sleep_ms_for(elapsed)));
        }
    })();

    let _ = conn.destroy_window(window);
    let _ = conn.free_gc(gc);
    let _ = conn.free_pixmap(back);
    let _ = conn.free_colormap(colormap);
    let _ = conn.flush();
    result
}

// ---------------------------------------------------------------------------
// Notification fallback
// ---------------------------------------------------------------------------

fn fallback_text(payload: &ToastPayload) -> (String, String) {
    let model = crate::protocol::constants::model_name(payload.product_id);
    match payload.kind {
        ToastKind::Connected => {
            let body = match (payload.battery_status, payload.battery_percent) {
                (BatteryStatus::Full, _) => "Battery 100%".to_owned(),
                (BatteryStatus::Charging, Some(pct)) => format!("Charging · {}%", pct.min(100)),
                (BatteryStatus::Discharging, Some(pct)) => format!("Battery {}%", pct.min(100)),
                _ => String::new(),
            };
            (format!("{model} Connected"), body)
        }
        ToastKind::Disconnected => (format!("{model} Disconnected"), String::new()),
        ToastKind::LowBattery => {
            let body = match payload.battery_percent {
                Some(pct) => format!("Connect USB to charge · {}%", pct.min(100)),
                None => "Connect USB to charge".to_owned(),
            };
            (format!("{model} Low Battery"), body)
        }
    }
}

fn show_notification_fallback(payload: &ToastPayload) {
    let image = render_toast_square_icon(payload, 96);
    let (title, body) = fallback_text(payload);
    send_desktop_notification(DesktopNotification {
        title,
        body,
        critical: false,
        image,
        expire_ms: TOTAL_MS as i32,
    });
}

fn run_toast(payload: ToastPayload, generation: u64) {
    let on_wayland = std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty());
    if on_wayland {
        match run_wayland_toast(&payload, generation) {
            Ok(()) => return,
            Err(err) => {
                debug!("Wayland layer-shell toast unavailable ({err}); using desktop notification");
            }
        }
    } else {
        match run_x11_toast(&payload, generation) {
            Ok(()) => return,
            Err(err) => {
                debug!("X11 toast popup unavailable ({err}); using desktop notification");
            }
        }
    }
    if TOAST_GENERATION.load(Ordering::Acquire) == generation {
        show_notification_fallback(&payload);
    }
}

/// Shows a per-pixel-transparent PS5-style notification banner in the top-right corner
/// with a slide-left fade-in and slide-right fade-out animation, plus optional sound effect.
pub fn show_toast_popup(payload: ToastPayload) {
    if payload.play_sound && payload.sound_volume_percent > 0 {
        play_notify_sound(payload.sound_volume_percent);
    }
    let generation = TOAST_GENERATION.fetch_add(1, Ordering::AcqRel) + 1;
    let _ = thread::Builder::new()
        .name("ds-toast".to_owned())
        .spawn(move || run_toast(payload, generation));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn payload(kind: ToastKind) -> ToastPayload {
        ToastPayload {
            product_id: crate::protocol::DUALSENSE_PID,
            appearance: ControllerAppearance::AutoWhite,
            kind,
            transport: Transport::Usb,
            battery_percent: Some(15),
            battery_status: BatteryStatus::Discharging,
            led_rgb: [31, 92, 255],
            play_sound: false,
            sound_volume_percent: 100,
            scale_percent: 100,
        }
    }

    #[test]
    fn converts_premultiplied_rgba_to_x11_pixels_with_fade() {
        let src = [200u8, 100, 50, 255, 10, 20, 30, 40];
        let mut out = Vec::new();
        premultiplied_to_x11(&src, 255, false, &mut out);
        assert_eq!(out, [50, 100, 200, 255, 30, 20, 10, 40]);
        premultiplied_to_x11(&src, 255, true, &mut out);
        assert_eq!(out, [255, 200, 100, 50, 40, 10, 20, 30]);
        premultiplied_to_x11(&src, 128, false, &mut out);
        assert_eq!(&out[..4], [25, 50, 100, 128]);
        premultiplied_to_x11(&src, 0, false, &mut out);
        assert!(out.iter().all(|&b| b == 0));
    }

    #[test]
    fn places_banner_top_right_of_primary_work_area() {
        let monitor = Rect {
            x: 1920,
            y: 0,
            w: 2560,
            h: 1440,
        };
        // Desktop-wide work area with a 32 px top panel.
        let wa = Rect {
            x: 0,
            y: 32,
            w: 4480,
            h: 1408,
        };
        let work = clip_to_work_area(monitor, Some(wa));
        assert_eq!(
            work,
            Rect {
                x: 1920,
                y: 32,
                w: 2560,
                h: 1408
            }
        );
        let scale = 1.25;
        let width = (CANVAS_W * scale).round() as i32;
        let (x, y) = toast_rest_position(work, width, scale);
        assert_eq!(x, 1920 + 2560 - width - 25);
        assert_eq!(y, 32 + 25);
        // A bogus work area is ignored.
        let tiny = Rect {
            x: 0,
            y: 0,
            w: 10,
            h: 10,
        };
        assert_eq!(clip_to_work_area(monitor, Some(tiny)), monitor);
        assert_eq!(clip_to_work_area(monitor, None), monitor);
    }

    #[test]
    fn scale_follows_xft_dpi_and_user_setting() {
        assert_eq!(toast_scale(100, None), 1.25);
        assert_eq!(toast_scale(100, Some(96.0)), 1.25);
        assert_eq!(toast_scale(100, Some(192.0)), 2.5);
        assert_eq!(toast_scale(10, Some(72.0)), 0.625);
        assert_eq!(toast_scale(400, None), 2.5);
        assert_eq!(
            parse_xft_dpi("Xft.antialias:\t1\nXft.dpi:\t144\n"),
            Some(144.0)
        );
        assert_eq!(parse_xft_dpi("*.foreground: red\n"), None);
    }

    #[test]
    fn put_image_is_split_under_request_limit() {
        assert_eq!(rows_per_put_image(262_140, 553), 118);
        assert_eq!(rows_per_put_image(16, 553), 1);
        let rows = rows_per_put_image(262_140, 1105);
        assert!(24 + rows * 1105 * 4 <= 262_140);
    }

    #[test]
    fn fallback_text_matches_banner() {
        assert_eq!(
            fallback_text(&payload(ToastKind::LowBattery)),
            (
                "DualSense Low Battery".to_owned(),
                "Connect USB to charge · 15%".to_owned()
            )
        );
        assert_eq!(
            fallback_text(&payload(ToastKind::Connected)),
            ("DualSense Connected".to_owned(), "Battery 15%".to_owned())
        );
        assert_eq!(fallback_text(&payload(ToastKind::Disconnected)).1, "");
    }

    #[test]
    fn blits_wayland_argb_with_horizontal_clip_and_fade() {
        // 2x1 premultiplied RGBA source: pixel 0 = (200, 100, 50, 255), pixel 1 = (10, 20, 30, 40)
        let src = [200u8, 100, 50, 255, 10, 20, 30, 40];
        let mut out = Vec::new();
        // Shift right by 1 inside a 2px-wide destination: pixel 0 stays transparent, pixel 1 gets src[0], src[1] clips.
        blit_premultiplied_to_wayland_argb(&src, 2, 1, 2, 1, 1, 255, &mut out);
        assert_eq!(out, [0, 0, 0, 0, 50, 100, 200, 255]);
        // Fade to half alpha at offset 0.
        blit_premultiplied_to_wayland_argb(&src, 2, 1, 2, 1, 0, 128, &mut out);
        assert_eq!(&out[..4], [25, 50, 100, 128]);
        // Zero alpha clears the entire frame.
        blit_premultiplied_to_wayland_argb(&src, 2, 1, 2, 1, 0, 0, &mut out);
        assert!(out.iter().all(|&b| b == 0));
    }

    #[test]
    fn renders_square_fallback_icon() {
        let (w, h, rgba) =
            render_toast_square_icon(&payload(ToastKind::Connected), 96).expect("square icon");
        assert_eq!((w, h), (96, 96));
        assert_eq!(rgba.len(), 96 * 96 * 4);
        // Center pixel should be opaque (dark badge / controller), corner should be transparent.
        assert_eq!(rgba[3], 0);
        let center = ((48 * 96) + 48) * 4 + 3;
        assert!(rgba[center] > 200);
    }

    /// Live desktop test: `cargo test live_toast -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn live_toast_popup_and_chime() {
        {
            let (conn, n) = x11rb::connect(None).expect("X display");
            let screen = conn.setup().roots[n].clone();
            let monitor = primary_monitor(&conn, &screen);
            let wa = net_work_area(&conn, screen.root);
            let dpi = read_xft_dpi(&conn, screen.root);
            eprintln!(
                "monitor={monitor:?} workarea={wa:?} xft_dpi={dpi:?} argb={:?} cm={:?}",
                find_argb_visual(&screen),
                has_compositing_manager(&conn, n).ok()
            );
        }
        let p = payload(ToastKind::Connected);
        let generation = TOAST_GENERATION.fetch_add(1, Ordering::AcqRel) + 1;
        let started = Instant::now();
        run_x11_toast(&p, generation).expect("X11 toast shown");
        let ms = started.elapsed().as_millis();
        assert!((3600..5000).contains(&ms), "full animation took {ms} ms");

        // A newer toast replaces the active one promptly.
        let first = TOAST_GENERATION.fetch_add(1, Ordering::AcqRel) + 1;
        let handle = thread::spawn(move || run_x11_toast(&payload(ToastKind::LowBattery), first));
        thread::sleep(Duration::from_millis(500));
        TOAST_GENERATION.fetch_add(1, Ordering::AcqRel);
        let started = Instant::now();
        assert!(handle.join().unwrap().is_ok());
        assert!(started.elapsed() < Duration::from_millis(200));

        play_notify_sound(10);
        thread::sleep(Duration::from_millis(50));
        play_notify_sound(10);
        thread::sleep(Duration::from_millis(300));
        assert!(PLAYBACK.lock().is_some(), "one chime is playing");
        thread::sleep(Duration::from_secs(3));
        assert!(PLAYBACK.lock().is_none(), "player reaped");
        let _ = std::fs::remove_file(chime_path());
    }
}
