use std::rc::Rc;

use gpui::{Context, Div, FontWeight, SharedString, div, prelude::*, px};

use crate::engine::profile::{GyroAimMode, LightbarMode};
use crate::i18n::{t, t_args, t_args_str, t_str};
use crate::ui::spectrum::{
    SpActionButton, SpButton, SpColorPreview, SpColorSlider, SpDivider, SpSection,
    SpSegmentedControl, SpSettingRow, SpSwatch, SpSwitch,
};
use crate::ui::theme::{FONT_MONO, Theme, color, metrics, rgb_to_u32};
use crate::ui::widgets::{meter_row_with_width, text_tooltip};
use crate::ui::{
    ActivePage, ActiveSlider, DsMasterView, MAX_TRIGGER_DZ_PCT, RGB_SWATCHES,
};

use super::page_header;

impl DsMasterView {
    /// Page: Overview (Hero controller stage + balanced 2-column Quick Controls deck;
    /// live telemetry lives in the pinned bottom status bar.)
    pub(crate) fn render_quick_settings(&self, cx: &mut Context<Self>) -> Div {
        let theme = Theme::of(cx);
        let view_weak = cx.entity().downgrade();
        let profile = self.config.settings_for(self.edit_mac());
        let s = self.selected_snapshot().copied().unwrap_or_default();

        // Card 1: Adaptive triggers & haptics
        let trig_dz_pct = (profile.triggers.deadzone as f32 * 100.0 / 255.0).round() as u32;
        let trig_dz_slider = self.render_sp_slider(
            "qs-trig-dz-slider",
            t("overview-trigger-deadzone"),
            format!("{trig_dz_pct}%"),
            (trig_dz_pct as f32 / MAX_TRIGGER_DZ_PCT).clamp(0.0, 1.0),
            1.0 / MAX_TRIGGER_DZ_PCT,
            true,
            false,
            ActiveSlider::Trigger,
            cx,
        );

        let hair_on = profile.triggers.hair_trigger < 255;
        let hair_desc = if hair_on {
            let pct = (profile.triggers.hair_trigger as f32 * 100.0 / 255.0).round() as u32;
            t_args_str("overview-hair-trigger-active", &[("percent", pct.into())])
        } else {
            t_str("overview-hair-trigger-full")
        };

        let triggers_action = div()
            .flex()
            .items_center()
            .gap_2()
            .when(!s.is_ds4(), |d| d.child(self.trigger_override("qs-trig-override", cx)))
            .child(
                SpButton::new("qs-open-triggers", t("overview-triggers-link"))
                    .quiet()
                    .small()
                    .on_click({
                        let view = view_weak.clone();
                        move |_, cx| {
                            let _ = view.update(cx, |this, cx| {
                                this.page = ActivePage::Triggers;
                                cx.notify();
                            });
                        }
                    }),
            );

        let triggers_card = if s.is_ds4() {
            SpSection::new(t("triggers-title"))
        } else {
            SpSection::new(t("overview-triggers-card"))
                .child(self.trigger_preset_row(true, cx))
                .child(self.trigger_preset_row(false, cx))
                .child(SpDivider::horizontal())
        }
        .action(triggers_action)
            .child(trig_dz_slider)
            .child(
                SpSettingRow::new(
                    t("overview-hair-trigger"),
                    SpSwitch::new("qs-hair-trig-sw", hair_on)
                        .emphasized(true)
                        .on_change({
                            let view = view_weak.clone();
                            move |checked, _, cx| {
                                let _ = view.update(cx, |this, cx| {
                                    let st = this.config.settings_mut_for(this.edit_mac());
                                    let next = if checked { 64 } else { 255 };
                                    st.triggers.hair_trigger = next;
                                    if !st.link_triggers {
                                        st.right_trigger_tuning.hair_trigger = next;
                                    }
                                    this.commit_config(cx);
                                });
                            }
                        }),
                )
                .description(hair_desc),
            )
            .child(SpDivider::horizontal())
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(meter_row_with_width(
                        t("overview-l2-pull"),
                        56.0,
                        s.l2_analog,
                        theme.accent_default,
                        &theme,
                    ))
                    .child(meter_row_with_width(
                        t("overview-r2-pull"),
                        56.0,
                        s.r2_analog,
                        theme.accent_default,
                        &theme,
                    ))
                    .child(meter_row_with_width(
                        t("overview-motors"),
                        56.0,
                        s.rumble_large.max(s.rumble_small),
                        theme.notice,
                        &theme,
                    )),
            );

        // Card 2: Lightbar, touchpad & gyro
        let custom_color_active =
            profile.override_lightbar && profile.lightbar_mode.uses_custom_color();

        let mut swatch_row = div().flex().flex_wrap().items_center().gap_2();
        for (name, rgb_val) in RGB_SWATCHES {
            let active = custom_color_active && profile.lightbar_rgb == rgb_val;
            let hex = rgb_to_u32(rgb_val);
            let display_hex = if hex == 0 { theme.bg_canvas } else { hex };
            swatch_row = swatch_row.child(
                SpSwatch::new(SharedString::from(format!("qs-rgb-{name}")), display_hex)
                    .size_px(24.0)
                    .selected(active)
                    .on_click({
                        let view = view_weak.clone();
                        move |_, cx| {
                            let _ = view.update(cx, |this, cx| {
                                let st = this.config.settings_mut_for(this.edit_mac());
                                st.set_custom_lightbar_rgb(rgb_val);
                                this.sync_picker_hsv();
                                this.commit_config(cx);
                            });
                        }
                    }),
            );
        }

        let active_lb_rgb = if !profile.override_lightbar {
            s.active_lightbar_rgb.unwrap_or([0, 112, 255])
        } else if custom_color_active {
            profile.lightbar_rgb
        } else {
            s.active_lightbar_rgb.unwrap_or(profile.lightbar_rgb)
        };
        let active_lb_hex = rgb_to_u32(active_lb_rgb);
        let active_lb_label = if !profile.override_lightbar {
            t_str("overview-lightbar-native")
        } else if !custom_color_active {
            profile.lightbar_mode.label().to_string()
        } else if active_lb_hex == 0 {
            t_str("state-off")
        } else {
            format!(
                "#{:02X}{:02X}{:02X}",
                active_lb_rgb[0], active_lb_rgb[1], active_lb_rgb[2]
            )
        };
        let lb_label_is_hex = custom_color_active && active_lb_hex != 0;

        let qs_hue_dragging = self
            .active_slider
            .is_some_and(|(s, _, _)| s == ActiveSlider::HueBar);
        let qs_hue_slider = SpColorSlider::hue("qs-hue-slider", self.picker_hsv.0)
            .dragging(qs_hue_dragging)
            .bounds_slot(ActiveSlider::HueBar.slot(), Rc::clone(&self.slider_bounds))
            .on_mouse_down({
                let view = view_weak.clone();
                move |ev, _, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.start_slider_drag(ActiveSlider::HueBar, ev.position.x, cx);
                    });
                }
            })
            .on_keyboard_change({
                let view = view_weak.clone();
                move |next_ratio, _, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.apply_slider_live(ActiveSlider::HueBar, next_ratio, cx);
                        this.commit_config(cx);
                    });
                }
            });

        let mode_idx = LightbarMode::ALL
            .iter()
            .position(|&m| m == profile.lightbar_mode)
            .unwrap_or(0);
        let mode_seg = SpSegmentedControl::new(
            "qs-lb-mode-seg",
            LightbarMode::ALL.iter().map(|m| m.label()).collect(),
        )
        .selected(mode_idx)
        .w_full()
        .on_select({
            let view = view_weak.clone();
            move |idx, _, cx| {
                if let Some(&mode) = LightbarMode::ALL.get(idx) {
                    let _ = view.update(cx, |this, cx| {
                        let st = this.config.settings_mut_for(this.edit_mac());
                        st.override_lightbar = true;
                        st.lightbar_mode = mode;
                        this.commit_config(cx);
                    });
                }
            }
        });

        let lighting_action = div()
            .flex()
            .items_center()
            .gap_2()
            .when(!profile.override_lightbar, |d| {
                d.child(
                    div()
                        .text_xs()
                        .text_color(color(theme.text_muted))
                        .child(t("emu-passthrough")),
                )
            })
            .child(
                SpSwitch::new("qs-lb-override", profile.override_lightbar)
                    .emphasized(true)
                    .on_change({
                        let view = view_weak.clone();
                        move |checked, _, cx| {
                            let _ = view.update(cx, |this, cx| {
                                this.config
                                    .settings_mut_for(this.edit_mac())
                                    .override_lightbar = checked;
                                this.commit_config(cx);
                            });
                        }
                    }),
            )
            .child(
                SpButton::new("qs-open-lighting", t("overview-lighting-link"))
                    .quiet()
                    .small()
                    .on_click({
                        let view = view_weak.clone();
                        move |_, cx| {
                            let _ = view.update(cx, |this, cx| {
                                this.page = ActivePage::Lighting;
                                cx.notify();
                            });
                        }
                    }),
            );

        let gyro_on = profile.gyro_mode != GyroAimMode::Off;
        let gyro_desc = if gyro_on {
            let mode_lbl = profile.gyro_mode.label();
            t_args_str("overview-gyro-active-mode", &[("mode", mode_lbl.as_ref().into())])
        } else {
            t_str("overview-gyro-inactive-desc")
        };

        let lighting_card = SpSection::new(t("overview-lighting-card"))
            .action(lighting_action)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_size(px(13.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(color(theme.text_secondary))
                                            .child(t("overview-lightbar-color")),
                                    )
                                    .child(
                                        SpColorPreview::new(
                                            "qs-lb-preview",
                                            if active_lb_hex == 0 {
                                                theme.bg_canvas
                                            } else {
                                                active_lb_hex
                                            },
                                        )
                                        .size_px(14.0)
                                        .radius(metrics::RADIUS_XS)
                                        .instant(qs_hue_dragging),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .when(lb_label_is_hex, |d| d.font_family(FONT_MONO))
                                            .text_color(color(if lb_label_is_hex {
                                                theme.text_secondary
                                            } else {
                                                theme.text_muted
                                            }))
                                            .child(active_lb_label),
                                    ),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_family(FONT_MONO)
                                    .text_color(color(theme.text_muted))
                                    .child(t_args(
                                        "overview-hue-deg",
                                        &[("deg", (self.picker_hsv.0.round() as i32).into())],
                                    )),
                            ),
                    )
                    .child(swatch_row)
                    .child(qs_hue_slider),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_size(px(13.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(color(theme.text_secondary))
                            .child(t("overview-effect-mode")),
                    )
                    .child(mode_seg),
            )
            .child(SpDivider::horizontal())
            .child(
                SpSettingRow::new(
                    t("overview-touchpad-mouse"),
                    SpSwitch::new("qs-tpmouse", profile.touchpad_mouse)
                        .emphasized(true)
                        .on_change({
                            let view = view_weak.clone();
                            move |checked, _, cx| {
                                let _ = view.update(cx, |this, cx| {
                                    this.config
                                        .settings_mut_for(this.edit_mac())
                                        .touchpad_mouse = checked;
                                    this.commit_config(cx);
                                });
                            }
                        }),
                )
                .description(t("overview-touchpad-mouse-desc")),
            )
            .child(
                SpSettingRow::new(
                    t("overview-gyro-aim"),
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            SpButton::new("qs-open-motion", t("overview-motion-link"))
                                .quiet()
                                .small()
                                .on_click({
                                    let view = view_weak.clone();
                                    move |_, cx| {
                                        let _ = view.update(cx, |this, cx| {
                                            this.page = ActivePage::MotionRemap;
                                            cx.notify();
                                        });
                                    }
                                }),
                        )
                        .child(
                            SpSwitch::new("qs-gyro-sw", gyro_on)
                                .emphasized(true)
                                .on_change({
                                    let view = view_weak.clone();
                                    move |checked, _, cx| {
                                        let _ = view.update(cx, |this, cx| {
                                            let st =
                                                this.config.settings_mut_for(this.edit_mac());
                                            st.gyro_mode = if checked {
                                                GyroAimMode::HoldL2
                                            } else {
                                                GyroAimMode::Off
                                            };
                                            this.commit_config(cx);
                                        });
                                    }
                                }),
                        ),
                )
                .description(gyro_desc),
            );

        let header_row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_3()
            .child(page_header(
                t("overview-title"),
                t("overview-subtitle"),
                &theme,
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(self.render_raw_output_toggle(cx))
                    .child(
                        SpActionButton::new("qs-reset-overrides")
                            .label(t("overview-reset-overrides"))
                            .disabled(!profile.override_triggers && !profile.override_lightbar)
                            .tooltip(text_tooltip(t("overview-reset-overrides-tip")))
                            .on_click({
                                let view = view_weak.clone();
                                move |_, cx| {
                                    let _ = view.update(cx, |this, cx| {
                                        let st = this.config.settings_mut_for(this.edit_mac());
                                        st.override_triggers = false;
                                        st.override_lightbar = false;
                                        this.commit_config(cx);
                                    });
                                }
                            }),
                    ),
            );

        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(header_row)
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_wrap()
                    .items_start()
                    .gap_4()
                    .child(div().flex_1().min_w(px(360.0)).child(self.card_enter(triggers_card, 0, cx)))
                    .child(div().flex_1().min_w(px(360.0)).child(self.card_enter(lighting_card, 1, cx))),
            )
    }
}
