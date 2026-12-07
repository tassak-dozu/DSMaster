//! Tray flyout (Windows): a small borderless window above the tray icon with each connected
//! controller's connection and battery (and Bluetooth disconnect), the output mode, a profile
//! select (one per controller when several are connected), and open/quit.
//! It reads and drives the main view directly and closes as soon as it loses focus.

use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{
    Animation, AnimationExt, Context, Div, FocusHandle, FontWeight, KeyDownEvent, Render,
    SharedString, Subscription, WeakEntity, Window, WindowBackgroundAppearance, WindowBounds,
    WindowKind, WindowOptions, deferred, div, ease_out_quint, point, prelude::*, px, size,
};

use super::DsMasterView;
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

/// Opens the flyout anchored at the tray icon (`anchor`, physical screen pixels), sized for
/// `controllers` connected controllers, or closes it when it is already open.
pub fn toggle(
    anchor: (i32, i32),
    controllers: usize,
    flyout_closed_at: &Rc<Cell<Option<Instant>>>,
    cx: &mut Context<DsMasterView>,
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
    let main = cx.weak_entity();
    let closed_at = Rc::clone(flyout_closed_at);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(gpui::Bounds::new(
            point(px(0.0), px(0.0)),
            size(px(W), px(h)),
        ))),
        titlebar: None,
        focus: true,
        // Shown natively once it is placed next to the tray.
        show: false,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Opaque,
        ..Default::default()
    };
    // Opening draws the first frame right away, and that frame reads the main view, so wait
    // until the main view's current update (this tray action) has finished.
    cx.defer(move |cx| {
        let _ = cx.open_window(options, move |window, cx| {
            let raw = crate::native_window_id(window, cx);
            native_window::place_flyout(raw, anchor, W, h, BORDER_STRONG);
            cx.new(|cx| TrayFlyout::new(main, closed_at, window, cx))
        });
    });
}

pub struct TrayFlyout {
    main: WeakEntity<DsMasterView>,
    focus: FocusHandle,
    /// The open profile menu, by controller slot.
    profiles_open: Option<usize>,
    profiles_closed: Option<(usize, Instant)>,
    _deactivate: Subscription,
    _main_changed: Subscription,
}

impl TrayFlyout {
    fn new(
        main: WeakEntity<DsMasterView>,
        closed_at: Rc<Cell<Option<Instant>>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        focus.focus(window);
        let _deactivate = cx.observe_window_activation(window, move |_, window, _| {
            if !window.is_window_active() {
                closed_at.set(Some(Instant::now()));
                window.remove_window();
            }
        });
        // Mode, profile and battery changes land in the main view; mirror them.
        let _main_changed = match main.upgrade() {
            Some(m) => cx.observe(&m, |_, _, cx| cx.notify()),
            None => Subscription::new(|| {}),
        };
        Self {
            main,
            focus,
            profiles_open: None,
            profiles_closed: None,
            _deactivate,
            _main_changed,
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
            let main = self.main.clone();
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
                    let name = name.clone();
                    let _ = main.update(cx, |v, cx| {
                        v.set_controller_profile(mac, name);
                        v.commit_config(cx);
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
fn disconnect_bluetooth(main: &WeakEntity<DsMasterView>, mac: [u8; 6], cx: &mut gpui::App) {
    let _ = main.update(cx, |v, cx| {
        let Some(engine) = &v.engine else {
            return;
        };
        match engine.disconnect_bluetooth_mac(mac) {
            Ok(()) => {
                v.set_status_notice("Bluetooth controller disconnected", Some(super::NOTICE_TTL))
            }
            Err(e) => v.set_status_notice(
                format!("Bluetooth disconnect failed: {e}"),
                Some(super::NOTICE_ERROR_TTL),
            ),
        }
        cx.notify();
    });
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

/// Snapshots of the controllers that are connected right now.
fn connected_controllers(v: &DsMasterView) -> Vec<TelemetrySnapshot> {
    v.handles
        .iter()
        .map(|h| h.read())
        .filter(|s| s.active)
        .collect()
}

/// A controller's name with its link and battery, then `control` (its profile select) or,
/// without one, Disconnect when it is on Bluetooth; `None` is the placeholder shown with no
/// controller connected.
fn controller_row(
    snap: Option<&TelemetrySnapshot>,
    i: usize,
    control: Option<Div>,
    main: &WeakEntity<DsMasterView>,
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
                    .child(if snap.is_edge {
                        "DualSense Edge"
                    } else {
                        "DualSense"
                    }),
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
        let main = main.clone();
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
                .on_click(move |_, _, cx| disconnect_bluetooth(&main, mac, cx))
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
                        window.remove_window();
                    }
                }
            }))
            .size_full()
            .font_family(FONT_SANS)
            .bg(color(SURFACE))
            .text_color(color(TEXT));
        let Some(main) = self.main.upgrade() else {
            return root;
        };
        let v = main.read(cx);
        let controllers = connected_controllers(v);
        let tray = v.build_tray_state();
        let profiles: Vec<String> = v.config.profiles.iter().map(|p| p.name.clone()).collect();
        let tx = v.tray_tx.clone();
        let multi = controllers.len() > 1;
        let select_for = |slot: usize, mac: [u8; 6], drop_down, cx: &mut Context<Self>| {
            let v = main.read(cx);
            let current = v.config.profile_name_for(mac).to_owned();
            let pinned = v.config.pinned_profile(mac).is_some();
            self.profile_select(slot, mac, &current, pinned, &profiles, drop_down, cx)
        };

        // ── Who: one row per connected controller (name, link, battery, Bluetooth disconnect;
        // with several, each has its own profile select).
        let mut header = div().px_4().pt_4().flex().flex_col().gap_3();
        if controllers.is_empty() {
            header = header.child(controller_row(None, 0, None, &self.main));
        }
        for (i, snap) in controllers.iter().enumerate() {
            let select = multi.then(|| {
                let mac = snap.mac_address;
                let main = self.main.clone();
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .when(snap.transport == Transport::Bluetooth, |d| {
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
                                .on_click(move |_, _, cx| disconnect_bluetooth(&main, mac, cx))
                                .child(power_icon(14.0, DANGER)),
                        )
                    })
                    .child(select_for(i, mac, true, cx))
            });
            header = header.child(controller_row(Some(snap), i, select, &self.main));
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
            let tx = tx.clone();
            modes = modes.child(
                segmented_button(format!("fly-mode-{label}"), label, tray.emulation == mode)
                    .flex_1()
                    .px_1()
                    .on_click(move |_, _, _| {
                        let _ = tx.try_send(TrayAction::SetEmulation(mode));
                    }),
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
                        move |_, window, _| {
                            let _ = open_tx.try_send(TrayAction::ShowWindow);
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
