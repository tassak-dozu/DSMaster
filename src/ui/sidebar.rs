use gpui::{Context, Div, FontWeight, SharedString, Stateful, div, prelude::*, px, relative};

use super::icons::{
    battery_icon, bolt_icon, gamepad_icon, gyro_icon, info_icon, layers_icon, settings_icon,
    speaker_icon, stick_icon, sun_icon, trigger_icon,
};
use super::theme::{
    ACCENT, BORDER, BORDER_STRONG, DANGER, DRAWER_BG, RAIL_BG, SUCCESS, SURFACE, SURFACE_ALT,
    SURFACE_HOVER, TEXT, TEXT_MUTED, TEXT_SECONDARY, WARN, WELL_BG, color, color_alpha,
};
use super::widgets::{pill_button, text_tooltip};
use super::{ActivePage, DsMasterView};
use crate::emu::EmulationMode;
use crate::protocol::{BatteryStatus, Transport};

/// Left sidebar navigation row styled with DSMaster's graphite and PlayStation Cobalt palette.
fn sidebar_nav_item(
    id: impl Into<SharedString>,
    icon: Div,
    label: impl Into<SharedString>,
    trailing: Option<Div>,
    height: f32,
    active: bool,
    show_indicator: bool,
) -> Stateful<Div> {
    let bg = if active {
        color(SURFACE_ALT)
    } else {
        color(DRAWER_BG)
    };
    let border = if active {
        color_alpha(BORDER_STRONG, 0x88)
    } else {
        color(DRAWER_BG)
    };
    let text_col = if active { TEXT } else { TEXT_SECONDARY };

    let mut row = div()
        .id(id.into())
        .relative()
        .w_full()
        .h(px(height))
        .pl(px(12.0))
        .pr(px(10.0))
        .rounded(px(6.0))
        .bg(bg)
        .border_1()
        .border_color(border)
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .cursor_pointer()
        .hover(move |s| {
            if active {
                s.bg(color(SURFACE_HOVER))
            } else {
                s.bg(color(SURFACE))
                    .border_color(color(SURFACE))
                    .text_color(color(TEXT))
            }
        })
        .active(|s| s.bg(color_alpha(SURFACE_ALT, 0x70)));

    if show_indicator {
        let pill_top = ((height - 16.0) * 0.5).max(0.0);
        row = row.child(
            div()
                .absolute()
                .left(px(0.0))
                .top(px(pill_top))
                .w(px(3.0))
                .h(px(16.0))
                .rounded_full()
                .bg(color(ACCENT)),
        );
    }

    row = row.child(
        div()
            .flex()
            .items_center()
            .gap(px(10.0))
            .min_w(px(0.0))
            .child(icon)
            .child(
                div()
                    .text_size(px(13.0))
                    .font_weight(if active {
                        FontWeight::MEDIUM
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(color(text_col))
                    .whitespace_nowrap()
                    .child(label.into()),
            ),
    );

    if let Some(right) = trailing {
        row = row.child(right);
    }

    row
}

impl DsMasterView {
    /// Unified left sidebar (primary workspace navigation, device status & controller
    /// sub-navigation, and active profile footer).
    pub(super) fn render_sidebar(&self, cx: &mut Context<Self>) -> Div {
        let on_ctrl = self.page.is_controller_section();
        let on_prof = self.page == ActivePage::Profiles;
        let on_set = self.page == ActivePage::Settings;

        let profile_count = self.config.profiles.len();
        let prof_count_label = if profile_count == 1 {
            "1 profile".to_owned()
        } else {
            format!("{profile_count} profiles")
        };

        // Card 1: Top primary workspace navigation
        let settings_trailing = self.available_update.as_ref().map(|rel| {
            div()
                .px(px(6.0))
                .py(px(1.0))
                .rounded(px(4.0))
                .bg(color(SURFACE_ALT))
                .border_1()
                .border_color(color(BORDER_STRONG))
                .text_size(px(11.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(color(ACCENT))
                .whitespace_nowrap()
                .child(format!("v{}", rel.version))
        });

        let top_nav_card = div()
            .w_full()
            .rounded(px(10.0))
            .bg(color(DRAWER_BG))
            .border_1()
            .border_color(color(BORDER))
            .p(px(6.0))
            .flex()
            .flex_col()
            .gap(px(2.0))
            .child(
                sidebar_nav_item(
                    "sidebar-nav-controller",
                    gamepad_icon(16.0, if on_ctrl { TEXT } else { TEXT_MUTED }),
                    "Controller",
                    None,
                    36.0,
                    on_ctrl,
                    false,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    if !this.page.is_controller_section() {
                        this.page = ActivePage::QuickSettings;
                        cx.notify();
                    }
                })),
            )
            .child(
                sidebar_nav_item(
                    "sidebar-nav-profiles",
                    layers_icon(16.0, if on_prof { TEXT } else { TEXT_MUTED }),
                    "Profiles",
                    Some(
                        div()
                            .text_size(px(11.5))
                            .text_color(color(TEXT_MUTED))
                            .whitespace_nowrap()
                            .child(prof_count_label.clone()),
                    ),
                    36.0,
                    on_prof,
                    on_prof,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.page = ActivePage::Profiles;
                    cx.notify();
                })),
            )
            .child(
                sidebar_nav_item(
                    "sidebar-nav-settings",
                    settings_icon(16.0, if on_set { TEXT } else { TEXT_MUTED }),
                    "Settings",
                    settings_trailing,
                    36.0,
                    on_set,
                    on_set,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.page = ActivePage::Settings;
                    cx.notify();
                })),
            );

        // Card 2: Device summary + controller sub-navigation
        let snap = self.selected_snapshot().copied();
        let count = self.handles.len();

        let mut device_box = match snap {
            Some(s) => {
                let model_base = if s.is_edge {
                    "DualSense Edge"
                } else {
                    "DualSense"
                };
                let model_title = if count > 1 {
                    format!("{model_base} ({count})")
                } else {
                    model_base.to_owned()
                };
                let is_charging = s.battery_status == BatteryStatus::Charging;
                let batt_pct = s.battery_percent.min(100);
                let batt_col = if is_charging || batt_pct > 20 {
                    SUCCESS
                } else if batt_pct > 10 {
                    WARN
                } else {
                    DANGER
                };
                let bar_frac = if batt_pct == 0 {
                    0.0
                } else {
                    (batt_pct as f32 / 100.0).max(0.05)
                };
                let transport_lbl = match (s.transport, is_charging) {
                    (Transport::Bluetooth, false) => "Bluetooth",
                    (Transport::Usb, false) => "USB",
                    (Transport::Bluetooth, true) => "BT · Charging",
                    (Transport::Usb, true) => "USB · Charging",
                };
                let emu_lbl = match s.emulation {
                    EmulationMode::None => "Passthrough",
                    EmulationMode::Xbox360 => "Xbox 360",
                    EmulationMode::DualShock4 => "DualShock 4",
                    EmulationMode::DualSense => "DualSense",
                };

                div()
                    .w_full()
                    .px(px(12.0))
                    .py(px(10.0))
                    .rounded(px(8.0))
                    .bg(color(WELL_BG))
                    .border_1()
                    .border_color(color(BORDER))
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .text_size(px(13.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(color(TEXT))
                                    .whitespace_nowrap()
                                    .child(model_title),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(5.0))
                                    .flex_shrink_0()
                                    .child(if is_charging {
                                        bolt_icon(12.0, SUCCESS)
                                    } else {
                                        battery_icon(15.0, batt_pct, batt_col)
                                    })
                                    .child(
                                        div()
                                            .text_size(px(12.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(color(batt_col))
                                            .whitespace_nowrap()
                                            .child(format!("{batt_pct}%")),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .h(px(4.0))
                            .rounded_full()
                            .bg(color(SURFACE_ALT))
                            .overflow_hidden()
                            .child(
                                div()
                                    .h_full()
                                    .w(relative(bar_frac))
                                    .rounded_full()
                                    .bg(color(batt_col)),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(color(TEXT_MUTED))
                                    .whitespace_nowrap()
                                    .child(transport_lbl),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(color(TEXT_SECONDARY))
                                    .whitespace_nowrap()
                                    .child(emu_lbl),
                            ),
                    )
            }
            None => div()
                .w_full()
                .px(px(12.0))
                .py(px(10.0))
                .rounded(px(8.0))
                .bg(color(WELL_BG))
                .border_1()
                .border_color(color(BORDER))
                .flex()
                .flex_col()
                .gap(px(3.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .text_size(px(13.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(color(TEXT_SECONDARY))
                                .whitespace_nowrap()
                                .child("No controller"),
                        )
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(color(TEXT_MUTED))
                                .whitespace_nowrap()
                                .child("Offline"),
                        ),
                )
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(color(TEXT_MUTED))
                        .whitespace_nowrap()
                        .child("Connect via USB or Bluetooth"),
                ),
        };

        if count > 1 {
            let mut switcher = div().flex().flex_wrap().gap_1().pt_1();
            for idx in 0..count {
                let active = idx == self.selected_idx;
                switcher = switcher.child(
                    pill_button(
                        SharedString::from(format!("sidebar-dev-slot-{idx}")),
                        format!("Pad {}", idx + 1),
                        active,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.selected_idx = idx;
                        this.sync_picker_hsv();
                        cx.notify();
                    })),
                );
            }
            device_box = device_box.child(switcher);
        }

        let sub_icon_col = |p: ActivePage| if self.page == p { TEXT } else { TEXT_MUTED };

        let hub_card = div()
            .flex_1()
            .min_h(px(0.0))
            .w_full()
            .rounded(px(10.0))
            .bg(color(DRAWER_BG))
            .border_1()
            .border_color(color(BORDER))
            .p(px(10.0))
            .flex()
            .flex_col()
            .child(device_box)
            .child(
                div()
                    .mt(px(12.0))
                    .mb(px(6.0))
                    .px(px(6.0))
                    .text_size(px(11.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(color(TEXT_MUTED))
                    .child("Controller"),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        sidebar_nav_item(
                            "sidebar-sub-overview",
                            layers_icon(15.0, sub_icon_col(ActivePage::QuickSettings)),
                            "Overview",
                            None,
                            34.0,
                            self.page == ActivePage::QuickSettings,
                            self.page == ActivePage::QuickSettings,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.page = ActivePage::QuickSettings;
                            cx.notify();
                        })),
                    )
                    .child(
                        sidebar_nav_item(
                            "sidebar-sub-sticks",
                            stick_icon(15.0, sub_icon_col(ActivePage::Sticks)),
                            "Sticks & curves",
                            None,
                            34.0,
                            self.page == ActivePage::Sticks,
                            self.page == ActivePage::Sticks,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.page = ActivePage::Sticks;
                            cx.notify();
                        })),
                    )
                    .child(
                        sidebar_nav_item(
                            "sidebar-sub-triggers",
                            trigger_icon(15.0, sub_icon_col(ActivePage::Triggers)),
                            "Triggers & haptics",
                            None,
                            34.0,
                            self.page == ActivePage::Triggers,
                            self.page == ActivePage::Triggers,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.page = ActivePage::Triggers;
                            cx.notify();
                        })),
                    )
                    .child(
                        sidebar_nav_item(
                            "sidebar-sub-audio",
                            speaker_icon(15.0, sub_icon_col(ActivePage::Audio)),
                            "Audio & mic",
                            None,
                            34.0,
                            self.page == ActivePage::Audio,
                            self.page == ActivePage::Audio,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.page = ActivePage::Audio;
                            cx.notify();
                        })),
                    )
                    .child(
                        sidebar_nav_item(
                            "sidebar-sub-lighting",
                            sun_icon(15.0, sub_icon_col(ActivePage::Lighting)),
                            "Lighting & LEDs",
                            None,
                            34.0,
                            self.page == ActivePage::Lighting,
                            self.page == ActivePage::Lighting,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.page = ActivePage::Lighting;
                            cx.notify();
                        })),
                    )
                    .child(
                        sidebar_nav_item(
                            "sidebar-sub-motion",
                            gyro_icon(15.0, sub_icon_col(ActivePage::MotionRemap)),
                            "Motion & remap",
                            None,
                            34.0,
                            self.page == ActivePage::MotionRemap,
                            self.page == ActivePage::MotionRemap,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.page = ActivePage::MotionRemap;
                            cx.notify();
                        })),
                    )
                    .child(
                        sidebar_nav_item(
                            "sidebar-sub-devinfo",
                            info_icon(15.0, sub_icon_col(ActivePage::DeviceInfo)),
                            "Device info",
                            None,
                            34.0,
                            self.page == ActivePage::DeviceInfo,
                            self.page == ActivePage::DeviceInfo,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.page = ActivePage::DeviceInfo;
                            cx.notify();
                        })),
                    ),
            );

        // Card 3: Bottom active profile & version footer card
        let footer_card = div()
            .id("sidebar-footer-profile")
            .w_full()
            .rounded(px(10.0))
            .bg(color(DRAWER_BG))
            .border_1()
            .border_color(color(BORDER))
            .p(px(10.0))
            .flex()
            .items_center()
            .gap(px(10.0))
            .cursor_pointer()
            .hover(|s| s.bg(color(SURFACE)).border_color(color(BORDER_STRONG)))
            .tooltip(text_tooltip("Open profiles"))
            .on_click(cx.listener(|this, _, _, cx| {
                this.page = ActivePage::Profiles;
                cx.notify();
            }))
            .child(
                div()
                    .size(px(32.0))
                    .rounded(px(8.0))
                    .bg(color(WELL_BG))
                    .border_1()
                    .border_color(color(BORDER_STRONG))
                    .flex()
                    .items_center()
                    .justify_center()
                    .flex_shrink_0()
                    .child(gamepad_icon(16.0, ACCENT)),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .min_w(px(0.0))
                    .flex_1()
                    .gap(px(1.0))
                    .child(
                        div()
                            .text_size(px(13.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(color(TEXT))
                            .whitespace_nowrap()
                            .child(self.config.profile_name_for(self.edit_mac()).to_owned()),
                    )
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(color(TEXT_MUTED))
                            .whitespace_nowrap()
                            .child(format!(
                                "{prof_count_label} · DSMaster v{}",
                                env!("CARGO_PKG_VERSION")
                            )),
                    ),
            );

        div()
            .w(px(252.0))
            .flex_shrink_0()
            .h_full()
            .bg(color(RAIL_BG))
            .border_r_1()
            .border_color(color(BORDER))
            .p(px(10.0))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(top_nav_card)
            .child(hub_card)
            .child(footer_card)
    }
}
