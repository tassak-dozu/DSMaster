//! Shared tray flyout (Windows & Linux): a small borderless popup anchored next to the
//! tray icon with each connected controller's connection and battery (and Bluetooth
//! disconnect), the output mode, a profile select (one per controller when several are
//! connected), and open/quit. Works both when the main window is open and when it is
//! closed/stashed to the system tray.

use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use crossbeam_channel::Sender;
use gpui::{
    Animation, AnimationExt, App, Context, Div, FocusHandle, FontWeight, KeyDownEvent, Render,
    SharedString, Subscription, Task, Window, WindowBackgroundAppearance, WindowBounds,
    WindowDecorations, WindowKind, WindowOptions, deferred, div, ease_out_quint, point,
    prelude::*, px, size,
};

use super::icons::{check_icon, chevron_down_icon, power_icon};
use super::native_window;
use super::theme::{
    ACCENT, BORDER, BORDER_STRONG, DANGER, DANGER_BORDER, DANGER_SURFACE_HOVER, FONT_SANS, RAIL_BG,
    SUCCESS, SURFACE, SURFACE_HOVER, TEXT, TEXT_MUTED, TEXT_SECONDARY, WARN, WELL_BG, color,
    overlay_shadow,
};
use super::widgets::{segmented_button, text_tooltip};
use crate::emu::EmulationMode;
use crate::engine::TelemetrySnapshot;
use crate::protocol::{BatteryStatus, Transport};
use crate::tray::TrayAction;

const W: f32 = 340.0;
/// Height with one (or no) controller; each further controller adds a row.
const H: f32 = 282.0;
const CONTROLLER_ROW_H: f32 = 48.0;
/// Height of a settings row and of a menu row.
const ROW_H: f32 = 40.0;
const MENU_H: f32 = 34.0;
/// A right-click on the tray icon while the flyout is open first closes it (focus loss);
/// the open request that follows within this window is the same click, so it stays closed.
/// The profile select works the same way with its own button.
const REOPEN_DEBOUNCE: Duration = Duration::from_millis(350);
const PROFILE_MENU_MAX_H: f32 = 140.0;

const MODES: [(EmulationMode, &str); 4] = [
    (EmulationMode::None, "Off"),
    (EmulationMode::Xbox360, "Xbox 360"),
    (EmulationMode::DualShock4, "DS4"),
    (EmulationMode::DualSense, "DualSense"),
];

/// Pure geometry calculation for Wayland layer-shell popup placement given the SNI click
/// coordinates `anchor` and the target output's `(ox, oy, dw, dh, scale)` logical bounds.
///
/// When `anchor_is_physical` is `true` (KDE Plasma 6 multiplies `ContextMenu(x, y)` by the
/// output's device pixel ratio), or when `anchor` lies outside the output's logical bounds,
/// `anchor` is divided by `scale` to convert it into Wayland logical coordinates.
#[cfg(target_os = "linux")]
fn compute_wayland_popup_placement(
    anchor: (i32, i32),
    display: Option<(i32, i32, i32, i32, f32)>,
    anchor_is_physical: bool,
    w: f32,
) -> gpui::LinuxPopupPlacement {
    const GAP: i32 = 8;
    let Some((ox, oy, raw_dw, raw_dh, raw_scale)) = display else {
        return gpui::LinuxPopupPlacement {
            anchor_top: false,
            anchor_right: true,
            margin_x: GAP,
            margin_y: GAP,
        };
    };
    let dw = raw_dw.max(w.round() as i32 + GAP * 2);
    let dh = raw_dh.max(200);
    let wi = w.round() as i32;
    let scale = if raw_scale.is_finite() && raw_scale > 0.5 {
        raw_scale
    } else {
        1.0
    };

    if anchor.0 == 0 && anchor.1 == 0 {
        return gpui::LinuxPopupPlacement {
            anchor_top: false,
            anchor_right: true,
            margin_x: GAP,
            margin_y: GAP,
        };
    }

    let exceeds_logical = anchor.0 >= ox + dw || anchor.1 >= oy + dh;
    let (ax, ay) = if (anchor_is_physical || exceeds_logical) && (scale - 1.0).abs() > 0.01 {
        (
            (anchor.0 as f32 / scale).round() as i32,
            (anchor.1 as f32 / scale).round() as i32,
        )
    } else {
        anchor
    };

    let rel_x = ax - ox;
    let rel_y = ay - oy;
    let anchor_top = rel_y < dh / 2;
    let anchor_right = rel_x >= dw / 2;
    let max_margin = (dw - wi - GAP).max(GAP);
    let margin_x = if anchor_right {
        (dw - rel_x - wi / 2).clamp(GAP, max_margin)
    } else {
        (rel_x - wi / 2).clamp(GAP, max_margin)
    };
    gpui::LinuxPopupPlacement {
        anchor_top,
        anchor_right,
        margin_x,
        margin_y: GAP,
    }
}

#[cfg(target_os = "linux")]
fn is_kde_desktop() -> bool {
    std::env::var("XDG_CURRENT_DESKTOP")
        .map(|v| v.split(':').any(|p| p.eq_ignore_ascii_case("KDE")))
        .unwrap_or(false)
}

/// Computes Wayland layer-shell anchor corner and margins from the SNI click coordinates
/// and GPUI's Wayland output list, placing the flyout right next to the clicked tray icon.
#[cfg(target_os = "linux")]
fn wayland_popup_placement(anchor: (i32, i32), w: f32, cx: &App) -> gpui::LinuxPopupPlacement {
    let kde = is_kde_desktop();
    let outputs = gpui::linux_wayland_output_scales();
    let target = outputs
        .iter()
        .copied()
        .find(|&(ox, oy, dw, dh, scale)| {
            let (ax, ay) = if kde && (scale - 1.0).abs() > 0.01 {
                (
                    (anchor.0 as f32 / scale).round() as i32,
                    (anchor.1 as f32 / scale).round() as i32,
                )
            } else {
                anchor
            };
            ax >= ox && ax < ox + dw && ay >= oy && ay < oy + dh
        })
        .or_else(|| outputs.first().copied())
        .or_else(|| {
            cx.displays().first().map(|disp| {
                let b = disp.bounds();
                (
                    f32::from(b.origin.x) as i32,
                    f32::from(b.origin.y) as i32,
                    f32::from(b.size.width) as i32,
                    f32::from(b.size.height) as i32,
                    1.0,
                )
            })
        });
    let placement = compute_wayland_popup_placement(anchor, target, kde, w);
    tracing::debug!(?anchor, ?target, kde, ?placement, "Wayland tray flyout placement");
    placement
}

/// Opens the flyout anchored at the tray icon (`anchor`, screen pixels), sized for
/// `controllers` connected controllers.
pub fn toggle(
    anchor: (i32, i32),
    controllers: usize,
    flyout_closed_at: &Rc<Cell<Option<Instant>>>,
    cx: &mut App,
) {
    if flyout_closed_at
        .get()
        .is_some_and(|t| t.elapsed() < REOPEN_DEBOUNCE)
    {
        return;
    }
    let extra = controllers.saturating_sub(1);
    // With several controllers each row carries its own profile select instead of the
    // shared Profile row.
    let shared_row = if controllers > 1 { 8.0 } else { ROW_H + 8.0 };
    let h = H - (ROW_H + 8.0) + shared_row + CONTROLLER_ROW_H * extra as f32;
    let closed_at = Rc::clone(flyout_closed_at);

    let on_wayland = cfg!(target_os = "linux") && cx.compositor_name() != "X11";
    #[cfg(target_os = "linux")]
    if on_wayland {
        gpui::linux_set_next_popup_placement(wayland_popup_placement(anchor, W, cx));
    }

    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(gpui::Bounds::new(
            point(px(0.0), px(0.0)),
            size(px(W), px(h)),
        ))),
        titlebar: None,
        focus: true,
        // Shown natively by `place_flyout` on Windows/X11; shown directly on Wayland layer-shell.
        show: on_wayland,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        window_decorations: cfg!(target_os = "linux").then_some(WindowDecorations::Client),
        window_background: if on_wayland {
            WindowBackgroundAppearance::Transparent
        } else {
            WindowBackgroundAppearance::Opaque
        },
        ..Default::default()
    };
    cx.defer(move |cx| {
        if let Ok(handle) = cx.open_window(options, move |window, cx| {
            if !on_wayland {
                let raw = crate::native_window_id(window, cx);
                native_window::place_flyout(raw, anchor, W, h, BORDER_STRONG);
            }
            cx.new(|cx| TrayFlyout::new(closed_at, window, cx))
        }) {
            if cx.has_global::<super::AppTrayHost>() {
                cx.global_mut::<super::AppTrayHost>().flyout_window = Some(handle);
            }
        }
    });
}

pub struct TrayFlyout {
    focus: FocusHandle,
    /// The open profile menu, by controller slot.
    profiles_open: Option<usize>,
    profiles_closed: Option<(usize, Instant)>,
    _deactivate: Subscription,
    _main_changed: Subscription,
    _poll_task: Task<()>,
}

impl TrayFlyout {
    fn new(
        closed_at: Rc<Cell<Option<Instant>>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        focus.focus(window);
        let opened_at = Instant::now();
        let was_active = Rc::new(Cell::new(window.is_window_active()));
        let was_active_cb = Rc::clone(&was_active);
        let _deactivate = cx.observe_window_activation(window, move |_, window, cx| {
            if window.is_window_active() {
                was_active_cb.set(true);
            } else if was_active_cb.get() || opened_at.elapsed() > Duration::from_millis(250) {
                closed_at.set(Some(Instant::now()));
                if cx.has_global::<super::AppTrayHost>() {
                    cx.global_mut::<super::AppTrayHost>().flyout_window = None;
                }
                window.remove_window();
            }
        });
        // Mode, profile and battery changes land in the main view when open; mirror them.
        let main = super::flyout_snapshot(cx).and_then(|s| s.main);
        let _main_changed = match main.and_then(|m| m.upgrade()) {
            Some(m) => cx.observe(&m, |_, _, cx| cx.notify()),
            None => Subscription::new(|| {}),
        };
        // Keep battery/controller/mode state live when the main window is closed to the tray.
        let _poll_task = cx.spawn(async move |weak_this, cx| loop {
            cx.background_executor()
                .timer(Duration::from_millis(250))
                .await;
            if weak_this.update(cx, |_, cx| cx.notify()).is_err() {
                break;
            }
        });
        Self {
            focus,
            profiles_open: None,
            profiles_closed: None,
            _deactivate,
            _main_changed,
            _poll_task,
        }
    }

    fn close_profiles(&mut self, cx: &mut Context<Self>) {
        if let Some(slot) = self.profiles_open.take() {
            self.profiles_closed = Some((slot, Instant::now()));
            cx.notify();
        }
    }

    /// A profile select for the controller in `slot` (`mac` zero with none connected). Its
    /// menu lists the profiles, then "Use active profile" when the controller is pinned.
    /// `drop_down` opens it below the select.
    #[allow(clippy::too_many_arguments)]
    fn profile_select(
        &self,
        slot: usize,
        mac: [u8; 6],
        current: &str,
        pinned: bool,
        profiles: &[String],
        drop_down: bool,
        tx: &Sender<TrayAction>,
        cx: &mut Context<Self>,
    ) -> Div {
        let open = self.profiles_open == Some(slot);
        let mut ctl = div().relative().child(
            div()
                .id(("fly-profile", slot))
                .h(px(28.0))
                .max_w(px(150.0))
                .pl(px(10.0))
                .pr_2()
                .flex()
                .items_center()
                .gap_1p5()
                .rounded(px(6.0))
                .bg(color(WELL_BG))
                .border_1()
                .border_color(color(if open { BORDER_STRONG } else { BORDER }))
                .text_size(px(13.0))
                .cursor_pointer()
                .hover(|s| s.border_color(color(BORDER_STRONG)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    // The outside-click that just closed this menu is this same click.
                    let just_closed = this.profiles_closed.is_some_and(|(s, t)| {
                        s == slot && t.elapsed() < Duration::from_millis(200)
                    });
                    if this.profiles_open != Some(slot) && !just_closed {
                        this.profiles_open = Some(slot);
                        cx.notify();
                    }
                }))
                .child(
                    div()
                        .min_w(px(0.0))
                        .whitespace_nowrap()
                        .overflow_hidden()
                        .text_ellipsis()
                        .child(SharedString::from(current.to_owned())),
                )
                .child(chevron_down_icon(14.0, TEXT_MUTED)),
        );
        if !open {
            return ctl;
        }
        let set = |id: (&'static str, usize), name: Option<String>, cx: &mut Context<Self>| {
            let tx = tx.clone();
            div()
                .id(id)
                .flex_shrink_0()
                .h(px(30.0))
                .px_2()
                .flex()
                .items_center()
                .justify_between()
                .gap_3()
                .rounded(px(6.0))
                .text_size(px(13.0))
                .cursor_pointer()
                .hover(|s| s.bg(color(SURFACE_HOVER)).text_color(color(TEXT)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    let _ = tx.try_send(TrayAction::SetControllerProfile {
                        mac,
                        profile: name.clone(),
                    });
                    this.close_profiles(cx);
                }))
        };
        let mut list = div()
            .id(("fly-profile-list", slot))
            .flex()
            .flex_col()
            .max_h(px(PROFILE_MENU_MAX_H))
            .overflow_y_scroll();
        for (i, name) in profiles.iter().enumerate() {
            let selected = name == current;
            list = list.child(
                set(("fly-profile-item", i), Some(name.clone()), cx)
                    .text_color(color(if selected { TEXT } else { TEXT_SECONDARY }))
                    .child(div().whitespace_nowrap().child(name.clone()))
                    .when(selected, |d| d.child(check_icon(14.0, ACCENT))),
            );
        }
        let mut menu = div()
            .occlude()
            .absolute()
            .right_0()
            .min_w(px(180.0))
            .p_1()
            .rounded(px(8.0))
            .bg(color(RAIL_BG))
            .border_1()
            .border_color(color(BORDER_STRONG))
            .shadow(overlay_shadow())
            .on_mouse_down_out(cx.listener(|this, _, _, cx| this.close_profiles(cx)))
            .child(list);
        if pinned {
            menu = menu.child(div().h(px(1.0)).my_1().bg(color(BORDER))).child(
                set(("fly-profile-follow", slot), None, cx)
                    .text_color(color(TEXT_SECONDARY))
                    .child("Use active profile"),
            );
        }
        // Eases into place next to the select while fading in.
        let menu = if drop_down {
            menu.with_animation(
                ("fly-profile-menu-down", slot),
                Animation::new(Duration::from_millis(160)).with_easing(ease_out_quint()),
                |el, t| el.opacity(t).top(px(32.0 - 6.0 * (1.0 - t))),
            )
        } else {
            menu.with_animation(
                ("fly-profile-menu-up", slot),
                Animation::new(Duration::from_millis(160)).with_easing(ease_out_quint()),
                |el, t| el.opacity(t).bottom(px(32.0 - 6.0 * (1.0 - t))),
            )
        };
        ctl = ctl.child(deferred(menu));
        ctl
    }
}

/// Switches a Bluetooth controller off (same call as Device info).
fn disconnect_bluetooth(tx: &Sender<TrayAction>, mac: [u8; 6]) {
    let _ = tx.try_send(TrayAction::DisconnectBluetooth(mac));
}

/// Battery glyph: a small outlined cell filled to `pct` in the tray icon's colours.
fn battery_glyph(pct: u8, charging: bool) -> Div {
    let fill = if charging || pct > 40 {
        SUCCESS
    } else if pct > 20 {
        WARN
    } else {
        DANGER
    };
    div()
        .flex()
        .items_center()
        .child(
            div()
                .w(px(20.0))
                .h(px(10.0))
                .p(px(1.5))
                .rounded(px(3.0))
                .border_1()
                .border_color(color(TEXT_SECONDARY))
                .child(
                    div()
                        .h_full()
                        .w(px(15.0 * pct.min(100) as f32 / 100.0))
                        .rounded(px(1.5))
                        .bg(color(fill)),
                ),
        )
        .child(
            div()
                .w(px(2.0))
                .h(px(4.0))
                .rounded_r(px(1.0))
                .bg(color(TEXT_SECONDARY)),
        )
}

fn hairline() -> Div {
    div().h(px(1.0)).mx_4().bg(color(BORDER))
}

/// A settings row: label on the left, control on the right.
fn row(label: &'static str, control: impl IntoElement) -> Div {
    div()
        .h(px(ROW_H))
        .flex()
        .items_center()
        .justify_between()
        .gap_3()
        .child(
            div()
                .text_size(px(13.0))
                .text_color(color(TEXT_SECONDARY))
                .child(label),
        )
        .child(control)
}

/// A plain menu item, like the native context menu this replaces.
/// `danger` items (Quit) are red, with a faint red hover.
fn menu_item(id: &'static str, label: &'static str, danger: bool) -> gpui::Stateful<Div> {
    let (fg, hover_bg) = if danger {
        (DANGER, DANGER_SURFACE_HOVER)
    } else {
        (TEXT, SURFACE_HOVER)
    };
    div()
        .id(id)
        .h(px(MENU_H))
        .px(px(10.0))
        .flex()
        .items_center()
        .rounded(px(6.0))
        .text_size(px(13.0))
        .text_color(color(fg))
        .cursor_pointer()
        .hover(move |s| s.bg(color(hover_bg)))
        .child(label)
}

fn section_label(text: &'static str) -> Div {
    div()
        .text_size(px(11.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(color(TEXT_MUTED))
        .child(text)
}

/// A controller's name with its link and battery, then `control` (its profile select) or,
/// without one, Disconnect when it is on Bluetooth; `None` is the placeholder shown with no
/// controller connected.
fn controller_row(
    snap: Option<&TelemetrySnapshot>,
    i: usize,
    control: Option<Div>,
    tx: &Sender<TrayAction>,
) -> Div {
    let Some(snap) = snap else {
        return div()
            .flex()
            .flex_col()
            .gap_0p5()
            .child(
                div()
                    .text_size(px(15.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("No controller"),
            )
            .child(
                div()
                    .text_size(px(12.0))
                    .text_color(color(TEXT_SECONDARY))
                    .child("Connect over USB or Bluetooth"),
            );
    };
    let link = match snap.transport {
        Transport::Usb => "USB",
        Transport::Bluetooth => "Bluetooth",
    };
    let charging = snap.battery_status == BatteryStatus::Charging;
    let pct = snap.battery_percent.min(100);
    let mut row = div().flex().items_start().justify_between().child(
        div()
            .flex()
            .flex_col()
            .gap_0p5()
            .child(
                div()
                    .text_size(px(15.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(crate::protocol::constants::model_name(snap.product_id)),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_size(px(12.0))
                    .text_color(color(TEXT_SECONDARY))
                    .child(link)
                    .child(div().text_color(color(TEXT_MUTED)).child("·"))
                    .child(battery_glyph(pct, charging))
                    .child(if charging {
                        format!("{pct}%, charging")
                    } else {
                        format!("{pct}%")
                    }),
            ),
    );
    if let Some(control) = control {
        // Centre on the two text lines' glyphs, which sit ~2px below their line boxes' centre.
        return row
            .items_center()
            .child(control.relative().top(px(2.0)));
    }
    if snap.transport == Transport::Bluetooth {
        let mac = snap.mac_address;
        let tx = tx.clone();
        row = row.child(
            div()
                .id(("fly-disconnect", i))
                .h(px(26.0))
                .px_2()
                .flex()
                .items_center()
                .rounded(px(6.0))
                .text_size(px(12.5))
                .text_color(color(DANGER))
                .cursor_pointer()
                .hover(|s| s.bg(color(DANGER_SURFACE_HOVER)))
                .on_click(move |_, _, _| disconnect_bluetooth(&tx, mac))
                .child("Disconnect"),
        );
    }
    row
}

impl Render for TrayFlyout {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let root = div()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                if ev.keystroke.key == "escape" {
                    if this.profiles_open.is_some() {
                        this.close_profiles(cx);
                    } else {
                        if cx.has_global::<super::AppTrayHost>() {
                            cx.global_mut::<super::AppTrayHost>().flyout_window = None;
                        }
                        window.remove_window();
                    }
                }
            }))
            .size_full()
            .font_family(FONT_SANS)
            .bg(color(SURFACE))
            .text_color(color(TEXT))
            .when(cfg!(target_os = "linux"), |d| {
                d.rounded(px(10.0))
                    .border_1()
                    .border_color(color(BORDER_STRONG))
            });
        let Some(snap) = super::flyout_snapshot(cx) else {
            return root;
        };
        let controllers = &snap.controllers;
        let profiles = &snap.profiles;
        let tx = snap.tx.clone();
        let multi = controllers.len() > 1;
        let select_for = |slot: usize, mac: [u8; 6], drop_down, cx: &mut Context<Self>| {
            let (current, pinned) = snap.profile_for(mac);
            self.profile_select(slot, mac, current, pinned, profiles, drop_down, &tx, cx)
        };

        // ── Who: one row per connected controller (name, link, battery, Bluetooth disconnect;
        // with several, each has its own profile select).
        let mut header = div().px_4().pt_4().flex().flex_col().gap_3();
        if controllers.is_empty() {
            header = header.child(controller_row(None, 0, None, &tx));
        }
        for (i, c) in controllers.iter().enumerate() {
            let select = multi.then(|| {
                let mac = c.mac_address;
                let disc_tx = tx.clone();
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .when(c.transport == Transport::Bluetooth, |d| {
                        d.child(
                            div()
                                .id(("fly-disconnect-icon", i))
                                .size(px(28.0))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(px(6.0))
                                .bg(color(WELL_BG))
                                .border_1()
                                .border_color(color(BORDER))
                                .cursor_pointer()
                                .hover(|s| {
                                    s.bg(color(DANGER_SURFACE_HOVER))
                                        .border_color(color(DANGER_BORDER))
                                })
                                .tooltip(text_tooltip("Disconnect"))
                                .on_click(move |_, _, _| disconnect_bluetooth(&disc_tx, mac))
                                .child(power_icon(14.0, DANGER)),
                        )
                    })
                    .child(select_for(i, mac, true, cx))
            });
            header = header.child(controller_row(Some(c), i, select, &tx));
        }

        // ── Output: segmented control in a recessed well.
        let mut modes = div()
            .flex()
            .gap_1()
            .p(px(3.0))
            .rounded(px(9.0))
            .bg(color(WELL_BG))
            .border_1()
            .border_color(color(BORDER));
        for (mode, label) in MODES {
            let mode_tx = tx.clone();
            modes = modes.child(
                segmented_button(format!("fly-mode-{label}"), label, snap.emulation == mode)
                    .flex_1()
                    .px_1()
                    .on_click(cx.listener(move |_, _, _, cx| {
                        let _ = mode_tx.try_send(TrayAction::SetEmulation(mode));
                        cx.notify();
                    })),
            );
        }

        // ── Profile: a select; the menu opens upward over the output control.
        let shared_profile = (!multi).then(|| {
            let mac = controllers.first().map_or([0; 6], |s| s.mac_address);
            row("Profile", select_for(0, mac, false, cx))
        });

        let open_tx = tx.clone();
        // The content eases in on open; the window background stays solid behind it.
        let content = div()
            .size_full()
            .flex()
            .flex_col()
            .child(header.pb_1())
            .child(
                div()
                    .px_4()
                    .pt_3()
                    .pb_1()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(section_label("OUTPUT"))
                    .child(modes)
                    .children(shared_profile),
            )
            .child(hairline())
            .child(
                div()
                    .p_1p5()
                    .child(menu_item("fly-open", "Open DSMaster", false).on_click(
                        move |_, window, cx| {
                            let _ = open_tx.try_send(TrayAction::ShowWindow);
                            if cx.has_global::<super::AppTrayHost>() {
                                cx.global_mut::<super::AppTrayHost>().flyout_window = None;
                            }
                            window.remove_window();
                        },
                    ))
                    .child(menu_item("fly-quit", "Quit DSMaster", true).on_click(
                        move |_, _, _| {
                            let _ = tx.try_send(TrayAction::Quit);
                        },
                    )),
            );
        root.child(content.with_animation(
            "fly-in",
            Animation::new(Duration::from_millis(180)).with_easing(ease_out_quint()),
            |el, t| el.opacity(t).relative().top(px(8.0 * (1.0 - t))),
        ))
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn centers_flyout_under_top_panel_icon_on_fractional_scaled_output() {
        // Real KDE Plasma 6 log: 2560x1600 @ 1.25x = 2048x1280 logical output;
        // Plasma sends ContextMenu(2116, 23) in physical pixels -> logical (1693, 18).
        let p = compute_wayland_popup_placement((2116, 23), Some((0, 0, 2048, 1280, 1.25)), true, W);
        assert!(p.anchor_top);
        assert!(p.anchor_right);
        // Right margin = 2048 - 1693 - 170 = 185px (centered directly under x=1693).
        assert_eq!(p.margin_x, 185);
        assert_eq!(p.margin_y, 8);
    }

    #[test]
    fn clamps_flyout_near_screen_edge_and_handles_bottom_panel() {
        let p = compute_wayland_popup_placement((2020, 1260), Some((0, 0, 2048, 1280, 1.0)), false, W);
        assert!(!p.anchor_top);
        assert!(p.anchor_right);
        assert_eq!(p.margin_x, 8);
        assert_eq!(p.margin_y, 8);
    }
}
