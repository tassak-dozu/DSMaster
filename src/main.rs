#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

#[cfg_attr(target_os = "linux", path = "cloak/linux.rs")]
#[cfg_attr(target_os = "macos", path = "cloak/macos.rs")]
mod cloak;
#[cfg_attr(target_os = "linux", path = "drivers_linux.rs")]
#[cfg_attr(target_os = "macos", path = "drivers_macos.rs")]
mod drivers;
mod emu;
mod engine;
mod hid;
mod protocol;
#[cfg_attr(target_os = "linux", path = "startup_linux.rs")]
#[cfg_attr(target_os = "macos", path = "startup_macos.rs")]
mod startup;
mod tray;
mod ui;
mod updater;

use std::borrow::Cow;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use gpui::{
    App, Application, Bounds, TitlebarOptions, WindowBounds, WindowOptions, prelude::*, px, size,
};

use crate::cloak::HidHideManager;
use crate::emu::dualsense::is_usbip_win2_installed;
use crate::emu::vigem::is_vigem_installed;
use crate::engine::Engine;
use crate::engine::profiles_store::load_config;
use crate::ui::{DsMasterView, WindowControlState};

/// Main window title (also used to identify the window on X11).
const WINDOW_TITLE: &str = "DSMaster";

/// Desktop identity on Linux: Wayland `app_id`, X11 `WM_CLASS`, and the desktop file id
/// (`packaging/linux/dsmaster.desktop`, icon name `dsmaster`).
#[cfg(target_os = "linux")]
const LINUX_APP_ID: &str = "dsmaster";

/// Log filter used when `RUST_LOG` is unset. Windows builds have no console, so they keep
/// tracing's default (errors only); on Linux the app is often started from a terminal or
/// under systemd/journald, where warnings and DSMaster's own info messages are useful.
fn default_log_filter() -> tracing_subscriber::EnvFilter {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    if std::env::var_os(tracing_subscriber::EnvFilter::DEFAULT_ENV).is_none() {
        return tracing_subscriber::EnvFilter::new("warn,dsmaster=info");
    }
    tracing_subscriber::EnvFilter::from_default_env()
}

/// Platform-specific additions to the main window options.
///
/// Linux: request client-side decorations so the custom dark titlebar (with its own window
/// buttons, rounded corners and shadow) is the only one — otherwise KWin / wlroots would add
/// a second, server-drawn titlebar. Compositors without CSD support (X11 without a
/// compositing manager) fall back to server decorations and the UI hides its duplicate
/// buttons. The background is transparent so the shadow inset around the frame is
/// see-through; the UI paints every pixel of the content itself.
#[cfg(target_os = "linux")]
fn platform_window_options(options: WindowOptions) -> WindowOptions {
    WindowOptions {
        app_id: Some(LINUX_APP_ID.to_owned()),
        window_decorations: Some(gpui::WindowDecorations::Client),
        window_background: gpui::WindowBackgroundAppearance::Transparent,
        ..options
    }
}

#[cfg(target_os = "macos")]
fn platform_window_options(mut options: WindowOptions) -> WindowOptions {
    if let Some(tb) = options.titlebar.as_mut() {
        tb.traffic_light_position = Some(gpui::point(px(14.0), px(14.0)));
    }
    options
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn platform_window_options(options: WindowOptions) -> WindowOptions {
    options
}

/// Raw native window id used for hide-to-tray and the window icon: the `HWND` on Windows,
/// or the `NSView` pointer on macOS.
#[cfg(not(target_os = "linux"))]
pub(crate) fn native_window_id(window: &gpui::Window, _cx: &App) -> isize {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    HasWindowHandle::window_handle(window)
        .ok()
        .and_then(|h| match h.as_raw() {
            RawWindowHandle::Win32(w) => Some(w.hwnd.get()),
            RawWindowHandle::AppKit(w) => Some(w.ns_view.as_ptr() as isize),
            _ => None,
        })
        .unwrap_or(0)
}

/// Raw native window id on Linux: the X11 window id, or 0 on Wayland (surfaces have no
/// global id). GPUI's X11 backend panics in `HasWindowHandle::window_handle`, so the id is
/// looked up through the X server instead.
#[cfg(target_os = "linux")]
pub(crate) fn native_window_id(_window: &gpui::Window, cx: &App) -> isize {
    if cx.compositor_name() == "X11" {
        ui::native_window::find_own_x11_window(LINUX_APP_ID, WINDOW_TITLE)
    } else {
        0
    }
}

fn main() {
    // Must run before any other thread exists so every thread inherits the blocked mask.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    install_termination_handler();

    let _ = tracing_subscriber::fmt()
        .with_env_filter(default_log_filter())
        .try_init();

    updater::wait_for_parent_exit_if_requested();

    let Some(_instance_guard) = tray::acquire_single_instance() else {
        return;
    };

    tray::init_app_user_model_id();
    updater::cleanup_old_binary();
    #[cfg(target_os = "linux")]
    let _ = std::thread::Builder::new()
        .name("ds-stale-audio".to_owned())
        .spawn(emu::audio_device::cleanup_stale_endpoints);

    let vigem_available = is_vigem_installed();
    let hidhide_available = HidHideManager::is_available();
    let vds_available = is_usbip_win2_installed();
    let initial_config = load_config();
    let start_hidden = initial_config.work_in_background && initial_config.start_minimized;
    let mut engine_opt = Some(Engine::start(initial_config.clone()).map_err(|e| e.to_string()));

    Application::new().run(move |cx: &mut App| {
        let _ = cx.text_system().add_fonts(vec![
            Cow::Borrowed(include_bytes!("../assets/fonts/DMSans-400.ttf").as_slice()),
            Cow::Borrowed(include_bytes!("../assets/fonts/DMSans-500.ttf").as_slice()),
            Cow::Borrowed(include_bytes!("../assets/fonts/DMSans-600.ttf").as_slice()),
            Cow::Borrowed(include_bytes!("../assets/fonts/DMSans-700.ttf").as_slice()),
        ]);

        let bounds = Bounds::centered(None, size(px(1560.0), px(940.0)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(1120.0), px(700.0))),
            show: !start_hidden,
            titlebar: Some(TitlebarOptions {
                title: Some(WINDOW_TITLE.into()),
                appears_transparent: true,
                ..Default::default()
            }),
            ..Default::default()
        };
        let options = platform_window_options(options);

        let engine_res = engine_opt
            .take()
            .unwrap_or_else(|| Err("Engine already initialized".to_owned()));

        let _ = cx.open_window(options, move |window, cx| {
            let raw_hwnd = native_window_id(window, cx);

            tray::apply_window_icon(raw_hwnd);

            let ctl = WindowControlState {
                raw_hwnd,
                work_in_background: Arc::new(AtomicBool::new(initial_config.work_in_background)),
                window_hidden: Arc::new(AtomicBool::new(start_hidden)),
                force_quit: Arc::new(AtomicBool::new(false)),
            };

            let view = cx.new(|cx| {
                DsMasterView::new(
                    engine_res,
                    vigem_available,
                    hidhide_available,
                    vds_available,
                    initial_config,
                    ctl,
                    window,
                    cx,
                )
            });

            let view_for_close = view.clone();
            window.on_window_should_close(cx, move |window, cx| {
                view_for_close.update(cx, |v, cx| v.handle_close_request(window, cx))
            });

            // GPUI on Linux/macOS ignores `show: false`; hide (or minimize) once the window exists.
            if start_hidden && cfg!(any(target_os = "linux", target_os = "macos")) {
                let view_for_hide = view.clone();
                window.on_next_frame(move |window, cx| {
                    view_for_hide.update(cx, |v, cx| v.hide_to_tray(window, cx));
                });
            }

            view
        });

        if !start_hidden {
            cx.activate(true);
        }
    });
}

/// Turns SIGTERM / SIGINT / SIGHUP into a clean quit (same path as the tray's Quit item) so
/// virtual controllers, evdev grabs and PipeWire endpoints are torn down instead of leaking.
/// The signals are blocked process-wide and consumed by a dedicated `sigwait` thread; child
/// processes get a reset signal mask from `std::process::Command`.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn install_termination_handler() {
    // SAFETY: plain libc signal-set manipulation on locals; called before other threads exist.
    let set = unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        for sig in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
            libc::sigaddset(&mut set, sig);
        }
        if libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut()) != 0 {
            return;
        }
        set
    };
    let _ = std::thread::Builder::new()
        .name("ds-signals".to_owned())
        .spawn(move || {
            let mut sig: libc::c_int = 0;
            // SAFETY: `set` is a valid, initialised signal set.
            while unsafe { libc::sigwait(&set, &mut sig) } != 0 {}
            tracing::info!(signal = sig, "Termination signal received; shutting down");
            if tray::request_quit() {
                // Safety net if the UI is wedged: give the clean shutdown a few seconds.
                std::thread::sleep(std::time::Duration::from_secs(5));
                tracing::warn!("Clean shutdown timed out; exiting");
            }
            std::process::exit(0);
        });
}
