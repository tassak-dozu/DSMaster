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

use std::fs::OpenOptions;
use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use tracing::{debug, warn};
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
use crate::tray::{DesktopNotification, NotificationClient};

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
        warn!("Neither pw-play nor paplay is available; notification chimes are muted");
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

// ---------------------------------------------------------------------------
// X11 popup
// ---------------------------------------------------------------------------

type XResult<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

enum ToastOutcome {
    Shown,
    /// The popup cannot be shown with per-pixel alpha; use the notification fallback.
    Unsupported(String),
}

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

fn run_x11_toast(payload: &ToastPayload, generation: u64) -> XResult<ToastOutcome> {
    let (conn, screen_num) = x11rb::connect(None)?;
    let screen = conn
        .setup()
        .roots
        .get(screen_num)
        .ok_or("X11 screen missing")?
        .clone();
    let Some(visual) = find_argb_visual(&screen) else {
        return Ok(ToastOutcome::Unsupported(
            "no 32-bit ARGB visual".to_owned(),
        ));
    };
    if !has_compositing_manager(&conn, screen_num)? {
        return Ok(ToastOutcome::Unsupported(
            "no compositing manager".to_owned(),
        ));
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
    result.map(|()| ToastOutcome::Shown)
}

// ---------------------------------------------------------------------------
// Notification fallback
// ---------------------------------------------------------------------------

fn fallback_text(payload: &ToastPayload) -> (String, String) {
    let (use_edge, _) = payload.appearance.resolve(payload.is_edge);
    let model = if use_edge {
        "DualSense Edge"
    } else {
        "DualSense"
    };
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
    let image = render_toast_pixmap(payload, 1.0).map(|pm| {
        let rgba = pm
            .pixels()
            .iter()
            .flat_map(|px| {
                let c = px.demultiply();
                [c.red(), c.green(), c.blue(), c.alpha()]
            })
            .collect();
        (pm.width(), pm.height(), rgba)
    });
    let (title, body) = fallback_text(payload);
    let notification = DesktopNotification {
        title,
        body,
        critical: false,
        image,
        expire_ms: TOTAL_MS as i32,
    };
    if let Err(err) = NotificationClient::connect().and_then(|c| c.notify(&notification)) {
        debug!("Toast notification fallback failed: {err}");
    }
}

fn run_toast(payload: ToastPayload, generation: u64) {
    match run_x11_toast(&payload, generation) {
        Ok(ToastOutcome::Shown) => {}
        Ok(ToastOutcome::Unsupported(reason)) => {
            debug!("Toast popup unsupported ({reason}); using a desktop notification");
            show_notification_fallback(&payload);
        }
        Err(err) => {
            debug!("Toast popup unavailable ({err}); using a desktop notification");
            if TOAST_GENERATION.load(Ordering::Acquire) == generation {
                show_notification_fallback(&payload);
            }
        }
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
            is_edge: false,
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
        let outcome = run_x11_toast(&p, generation).expect("X11 toast runs");
        assert!(matches!(outcome, ToastOutcome::Shown), "popup shown");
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
