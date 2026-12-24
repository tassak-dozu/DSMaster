# Patched `gpui 0.2.2`

Vendored from crates.io (Apache-2.0, `examples/` and `tests/` omitted) with platform fixes wired via `[patch.crates-io]` in the top-level `Cargo.toml`:

1. **Headless / tray-backed lifecycle (`linux_set_quit_on_last_window_closed`)**:
   Guards `state.common.signal.stop()` in `WaylandClient::drop_window` and `X11Client::drop_window` so closing the main window to the system tray does not terminate the event loop on Wayland or X11.
2. **Wayland external XDG activation tokens (`linux_set_activation_token`)**:
   Consumes an externally provided `xdg_activation_v1` token (from `ksni` tray clicks or second-instance launches) in `WaylandWindow::new` and `WaylandWindow::activate` so compositors (KWin, Mutter) raise and focus the window.
3. **Wayland toplevel icons (`linux_set_window_icon_rgba`)**:
   Binds `xdg_toplevel_icon_manager_v1` (`wayland-protocols 0.32.12`) and attaches RGBA icon buffers via `wl_shm` so Wayland taskbars show DSMaster's icon even when run without installing `.desktop` files.
4. **Fix `WmCapabilities` button detection (`wayland/window.rs`)**:
   Initializes `WindowControls` to all-`false` before parsing `xdg_toplevel::Event::WmCapabilities` instead of starting from all-`true` defaults.
5. **Implement `HasWindowHandle` for `X11Window` (`x11/window.rs`)**:
   Returns `XcbWindowHandle` instead of panicking with `unimplemented!()`.
6. **Physical Linux evdev keycode tracking (`linux_last_evdev_keycode`)**:
   Records the raw evdev keycode on `wl_keyboard::Event::Key` and X11 `Event::KeyPress` for layout-independent hotkey recording.
7. **Wayland layer-shell popup windows (`linux_set_next_popup_placement`)**:
   Binds `zwlr_layer_shell_v1` (`wayland-protocols-wlr`) and creates `WindowKind::PopUp` windows as `Layer::Overlay` surfaces anchored to the requested screen corner/margins (starting with `Exclusive` keyboard interactivity and downgrading to `OnDemand` on first keyboard enter so Escape and click-outside dismiss work cleanly on KWin and wlroots compositors).
8. **Wayland fractional-scaled logical output bounds (`zxdg_output_manager_v1`)**:
   Binds `zxdg_output_manager_v1` so `WaylandClient::displays()` and `WaylandWindow::display()` report exact compositor logical geometry under fractional scaling (e.g. `2048×1280` for `2560×1600 @ 1.25×`) instead of dividing physical pixels by the rounded-up integer `wl_output::Scale`.
9. **Windows tray visibility on monitor disconnect (`windows/events.rs`)**:
   Only restore visible windows on `WM_DISPLAYCHANGE`. Update the monitor for hidden windows without showing them.
