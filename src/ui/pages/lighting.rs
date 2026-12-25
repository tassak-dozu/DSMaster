use std::rc::Rc;

use gpui::{ClipboardItem, Context, Div, FontWeight, SharedString, div, prelude::*, px};

use crate::engine::profile::{LightbarMode, MicMuteLedOverride};
use crate::i18n::{t, t_args_str, t_str};
use crate::protocol::LedBrightness;
use crate::ui::spectrum::motion::{FAST_MS, enter_slide};
use crate::ui::spectrum::{
    MotionPrefs, SpActionButton, SpColorArea, SpColorPreview, SpColorSlider, SpDivider, SpListRow,
    SpSection, SpSegmentedControl, SpSettingRow, SpSwatch, SpSwitch,
};
use crate::ui::theme::{FONT_MONO, Theme, color, metrics, rgb_to_u32};
use crate::ui::widgets::text_tooltip;
use crate::ui::{
    ActiveSlider, DsMasterView, NOTICE_TTL, PLAYER_LED_OPTIONS, RGB_SWATCHES, SENSITIVITY_STEPS,
};

use super::page_header;

impl DsMasterView {
    /// Page: Lighting & player LEDs
    pub(crate) fn render_lighting_page(&self, cx: &mut Context<Self>) -> Div {
        let theme = Theme::of(cx);
        let view_weak = cx.entity().downgrade();
        let profile = self.config.settings_for(self.edit_mac());
        let snap = self.selected_snapshot().copied().unwrap_or_default();

        let custom_color_active =
            profile.override_lightbar && profile.lightbar_mode.uses_custom_color();

        let cur_rgb = profile.lightbar_rgb;
        let cur_hex = rgb_to_u32(cur_rgb);
        let game_controlling_lb = !profile.override_lightbar && snap.active_lightbar_rgb.is_some();
        let active_rgb = if custom_color_active {
            cur_rgb
        } else if profile.override_lightbar {
            snap.active_lightbar_rgb.unwrap_or(cur_rgb)
        } else {
            snap.active_lightbar_rgb.unwrap_or([0, 112, 255])
        };
        let active_hex = rgb_to_u32(active_rgb);
        let copy_hex_str = format!("#{:02X}{:02X}{:02X}", cur_rgb[0], cur_rgb[1], cur_rgb[2]);

        let (hue, sat, val) = self.picker_hsv;

        // Left studio column: 2D SV ColorArea + Hue bar + Quick Swatch strip
        let sv_dragging = self.active_sv_pad.is_some();
        let hue_dragging = self
            .active_slider
            .is_some_and(|(s, _, _)| s == ActiveSlider::HueBar);
        let color_dragging = sv_dragging
            || matches!(
                self.active_slider,
                Some((
                    ActiveSlider::HueBar
                        | ActiveSlider::RedChannel
                        | ActiveSlider::GreenChannel
                        | ActiveSlider::BlueChannel,
                    _,
                    _
                ))
            );
        let sv_area = SpColorArea::new("lp-sv-area", hue, sat, val)
            .dimensions(px(236.0), px(164.0))
            .dragging(sv_dragging)
            .bounds_store(Rc::clone(&self.sv_pad_bounds))
            .on_mouse_down({
                let view = view_weak.clone();
                move |ev, _, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.start_sv_drag(ev.position.x, ev.position.y, cx);
                    });
                }
            })
            .on_keyboard_change({
                let view = view_weak.clone();
                move |ns, nv, _, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.apply_sv_live(ns, nv, cx);
                        this.commit_config(cx);
                    });
                }
            });

        let hue_slider = SpColorSlider::hue("lp-hue-slider", hue)
            .dragging(hue_dragging)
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

        let mut swatch_row = div().flex().flex_wrap().items_center().gap(px(6.0));
        for (name, rgb_val) in RGB_SWATCHES {
            let active = custom_color_active && profile.lightbar_rgb == rgb_val;
            let hex = rgb_to_u32(rgb_val);
            let display_hex = if hex == 0 { theme.bg_canvas } else { hex };
            swatch_row = swatch_row.child(
                SpSwatch::new(SharedString::from(format!("lp-rgb-{name}")), display_hex)
                    .size_px(24.0)
                    .selected(active)
                    .on_click({
                        let view = view_weak.clone();
                        move |_, cx| {
                            let _ = view.update(cx, |this, cx| {
                                let s = this.config.settings_mut_for(this.edit_mac());
                                s.set_custom_lightbar_rgb(rgb_val);
                                this.sync_picker_hsv();
                                this.commit_config(cx);
                            });
                        }
                    }),
            );
        }

        let studio_left = div()
            .w(px(236.0))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap_3()
            .child(sv_area)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(color(theme.text_muted))
                                    .child(t("lighting-hue")),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_family(FONT_MONO)
                                    .text_color(color(theme.text_secondary))
                                    .child(format!("{:.0}°", hue.round())),
                            ),
                    )
                    .child(hue_slider),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .text_color(color(theme.text_muted))
                            .child(t("lighting-presets")),
                    )
                    .child(swatch_row),
            );

        // Right studio column: active preview + copyable hex + RGB channel sliders + mode/brightness/speed
        let lb_status_text = if !profile.override_lightbar && !game_controlling_lb {
            t_str("lighting-native-default")
        } else if profile.override_lightbar && !custom_color_active {
            let mode_lbl = profile.lightbar_mode.label();
            t_args_str("lighting-effect-active", &[("mode", mode_lbl.as_ref().into())])
        } else if active_hex == 0 {
            t_str("lighting-lightbar-off")
        } else {
            format!(
                "#{:02X}{:02X}{:02X}",
                active_rgb[0], active_rgb[1], active_rgb[2]
            )
        };
        let lb_is_hex = (custom_color_active || game_controlling_lb) && active_hex != 0;

        let copy_hex_btn = SpActionButton::new("lp-copy-hex")
            .label(copy_hex_str.clone())
            .tooltip(text_tooltip(t("lighting-copy-hex-tip")))
            .on_click({
                let view = view_weak.clone();
                let hex_to_copy = copy_hex_str.clone();
                move |_, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(hex_to_copy.clone()));
                    let _ = view.update(cx, |this, cx| {
                        this.set_status_notice(
                            t_args_str("lighting-copied-hex", &[("hex", hex_to_copy.as_str().into())]),
                            Some(NOTICE_TTL),
                        );
                        cx.notify();
                    });
                }
            });

        let color_header = div()
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        SpColorPreview::new(
                            "lp-active-preview",
                            if !profile.override_lightbar && !game_controlling_lb {
                                theme.zone_blue
                            } else if active_hex == 0 {
                                theme.bg_canvas
                            } else {
                                active_hex
                            },
                        )
                        .size_px(30.0)
                        .radius(metrics::RADIUS_SM)
                        .instant(color_dragging),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(1.0))
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(color(theme.text_primary))
                                    .child(t("lighting-active-output")),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .when(lb_is_hex, |d| d.font_family(FONT_MONO))
                                    .text_color(color(if lb_is_hex {
                                        theme.text_secondary
                                    } else {
                                        theme.text_muted
                                    }))
                                    .child(lb_status_text),
                            ),
                    ),
            )
            .child(copy_hex_btn);

        let make_channel_row = |id: &'static str,
                                ch_label: &'static str,
                                ch_val: u8,
                                min_hex: u32,
                                max_hex: u32,
                                slider: ActiveSlider| {
            let view_md = view_weak.clone();
            let view_kb = view_weak.clone();
            div()
                .flex()
                .items_center()
                .gap_3()
                .child(
                    div()
                        .w(px(14.0))
                        .flex_shrink_0()
                        .text_xs()
                        .font_family(FONT_MONO)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(color(theme.text_muted))
                        .child(ch_label),
                )
                .child(
                    div().flex_1().min_w(px(0.0)).child(
                        SpColorSlider::channel(id, ch_val as f32 / 255.0, min_hex, max_hex, cur_hex)
                            .dragging(self.active_slider.is_some_and(|(s, _, _)| s == slider))
                            .bounds_slot(slider.slot(), Rc::clone(&self.slider_bounds))
                            .on_mouse_down(move |ev, _, cx| {
                                let _ = view_md.update(cx, |this, cx| {
                                    this.start_slider_drag(slider, ev.position.x, cx);
                                });
                            })
                            .on_keyboard_change(move |next_ratio, _, cx| {
                                let _ = view_kb.update(cx, |this, cx| {
                                    this.apply_slider_live(slider, next_ratio, cx);
                                    this.commit_config(cx);
                                });
                            }),
                    ),
                )
                .child(
                    div()
                        .w(px(40.0))
                        .h(px(24.0))
                        .rounded(metrics::RADIUS_XS)
                        .bg(color(theme.bg_control))
                        .border_1()
                        .border_color(color(theme.border_divider))
                        .flex()
                        .items_center()
                        .justify_center()
                        .flex_shrink_0()
                        .text_xs()
                        .font_family(FONT_MONO)
                        .text_color(color(theme.text_primary))
                        .child(format!("{ch_val}")),
                )
        };

        let r_row = make_channel_row(
            "lp-ch-r",
            "R",
            cur_rgb[0],
            rgb_to_u32([0, cur_rgb[1], cur_rgb[2]]),
            rgb_to_u32([255, cur_rgb[1], cur_rgb[2]]),
            ActiveSlider::RedChannel,
        );
        let g_row = make_channel_row(
            "lp-ch-g",
            "G",
            cur_rgb[1],
            rgb_to_u32([cur_rgb[0], 0, cur_rgb[2]]),
            rgb_to_u32([cur_rgb[0], 255, cur_rgb[2]]),
            ActiveSlider::GreenChannel,
        );
        let b_row = make_channel_row(
            "lp-ch-b",
            "B",
            cur_rgb[2],
            rgb_to_u32([cur_rgb[0], cur_rgb[1], 0]),
            rgb_to_u32([cur_rgb[0], cur_rgb[1], 255]),
            ActiveSlider::BlueChannel,
        );

        let mode_idx = LightbarMode::ALL
            .iter()
            .position(|&m| m == profile.lightbar_mode)
            .unwrap_or(0);
        let mode_seg = SpSegmentedControl::new(
            "lp-mode-seg",
            LightbarMode::ALL.iter().map(|m| m.label()).collect(),
        )
        .selected(mode_idx)
        .w_full()
        .on_select({
            let view = view_weak.clone();
            move |idx, _, cx| {
                if let Some(&mode) = LightbarMode::ALL.get(idx) {
                    let _ = view.update(cx, |this, cx| {
                        let s = this.config.settings_mut_for(this.edit_mac());
                        s.override_lightbar = true;
                        s.lightbar_mode = mode;
                        this.commit_config(cx);
                    });
                }
            }
        });

        let brightness_slider = self.render_sp_slider(
            "lp-brightness-slider",
            t("lighting-brightness"),
            format!("{}%", (profile.lightbar_brightness * 100.0).round() as u32),
            profile.lightbar_brightness,
            0.05,
            true,
            false,
            ActiveSlider::LightbarBrightness,
            cx,
        );

        let mut studio_right = div()
            .flex_1()
            .min_w(px(240.0))
            .flex()
            .flex_col()
            .gap_3()
            .child(color_header)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(r_row)
                    .child(g_row)
                    .child(b_row),
            )
            .child(SpDivider::horizontal())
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
            .child(brightness_slider);

        if matches!(
            profile.lightbar_mode,
            LightbarMode::Breathing | LightbarMode::Rainbow
        ) {
            let spd_idx = SENSITIVITY_STEPS
                .iter()
                .position(|&(_, spd)| (profile.lightbar_speed - spd).abs() < 0.05)
                .unwrap_or(1);
            let spd_seg = SpSegmentedControl::new(
                "lp-speed-seg",
                SENSITIVITY_STEPS.iter().map(|&(lbl, _)| lbl).collect(),
            )
            .selected(spd_idx)
            .w_full()
            .on_select({
                let view = view_weak.clone();
                move |idx, _, cx| {
                    if let Some(&(_, spd)) = SENSITIVITY_STEPS.get(idx) {
                        let _ = view.update(cx, |this, cx| {
                            let s = this.config.settings_mut_for(this.edit_mac());
                            s.override_lightbar = true;
                            s.lightbar_speed = spd;
                            this.commit_config(cx);
                        });
                    }
                }
            });
            studio_right = studio_right.child(enter_slide(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_size(px(13.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(color(theme.text_secondary))
                            .child(t("lighting-anim-speed")),
                    )
                    .child(spd_seg),
                "lp-speed-reveal",
                FAST_MS,
                -5.0,
                MotionPrefs::reduced(cx),
            ));
        }

        let lb_override_action = div()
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
                SpSwitch::new("lp-lb-override", profile.override_lightbar)
                    .emphasized(true)
                    .on_change({
                        let view = view_weak.clone();
                        move |checked, _, cx| {
                            let _ = view.update(cx, |this, cx| {
                                let s = this.config.settings_mut_for(this.edit_mac());
                                s.override_lightbar = checked;
                                this.commit_config(cx);
                            });
                        }
                    }),
            );

        let rgb_card = SpSection::new(t("lighting-card-title"))
            .action(lb_override_action)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_start()
                    .gap_5()
                    .child(studio_left)
                    .child(studio_right),
            );

        // Right card: Player, mute & power LEDs
        let mut led_rows = div().flex().flex_col().gap(px(6.0));
        for (label, mask) in PLAYER_LED_OPTIONS {
            let active = profile.override_lightbar && profile.player_leds == mask;
            let mut segments = div().flex().items_center().gap(px(6.0));
            for i in 0..5u8 {
                let lit = (mask & (1 << i)) != 0;
                segments = segments.child(
                    div()
                        .w(px(12.0))
                        .h(px(4.0))
                        .rounded_full()
                        .bg(color(if lit {
                            if active {
                                theme.accent_default
                            } else {
                                theme.gray_800
                            }
                        } else {
                            theme.gray_300
                        })),
                );
            }
            let row_label = if label == "Off" {
                t_str("lighting-leds-all-off")
            } else {
                t_args_str(
                    "lighting-leds-player",
                    &[("num", label.trim_start_matches('P').into())],
                )
            };
            led_rows = led_rows.child(
                SpListRow::new(SharedString::from(format!("lp-led-{label}")), row_label)
                    .selected(active)
                    .trailing(segments)
                    .on_click({
                        let view = view_weak.clone();
                        move |_, cx| {
                            let _ = view.update(cx, |this, cx| {
                                let s = this.config.settings_mut_for(this.edit_mac());
                                s.override_lightbar = true;
                                s.player_leds = mask;
                                this.commit_config(cx);
                            });
                        }
                    }),
            );
        }

        let led_br_idx = LedBrightness::ALL
            .iter()
            .position(|&b| b == profile.player_led_brightness)
            .unwrap_or(0);
        let led_br_seg = SpSegmentedControl::new(
            "lp-bright-seg",
            LedBrightness::ALL.iter().map(|b| b.label()).collect(),
        )
        .selected(led_br_idx)
        .w_full()
        .on_select({
            let view = view_weak.clone();
            move |idx, _, cx| {
                if let Some(&br) = LedBrightness::ALL.get(idx) {
                    let _ = view.update(cx, |this, cx| {
                        let s = this.config.settings_mut_for(this.edit_mac());
                        s.override_lightbar = true;
                        s.player_led_brightness = br;
                        this.commit_config(cx);
                    });
                }
            }
        });

        let mute_idx = MicMuteLedOverride::ALL
            .iter()
            .position(|&m| m == profile.mic_mute_led)
            .unwrap_or(0);
        let mute_seg = SpSegmentedControl::new(
            "lp-mute-seg",
            MicMuteLedOverride::ALL.iter().map(|m| m.label()).collect(),
        )
        .selected(mute_idx)
        .w_full()
        .on_select({
            let view = view_weak.clone();
            move |idx, _, cx| {
                if let Some(&mode) = MicMuteLedOverride::ALL.get(idx) {
                    let _ = view.update(cx, |this, cx| {
                        this.config.settings_mut_for(this.edit_mac()).mic_mute_led = mode;
                        this.commit_config(cx);
                    });
                }
            }
        });

        let bth_options: [u8; 3] = [15, 20, 30];
        let bth_idx = bth_options
            .iter()
            .position(|&p| p == profile.low_battery_threshold)
            .unwrap_or(1);
        let bth_seg = SpSegmentedControl::new("lp-bth-seg", vec!["15%", "20%", "30%"])
            .selected(bth_idx)
            .w_full()
            .on_select({
                let view = view_weak.clone();
                move |idx, _, cx| {
                    if let Some(&pct) = bth_options.get(idx) {
                        let _ = view.update(cx, |this, cx| {
                            let s = this.config.settings_mut_for(this.edit_mac());
                            s.low_battery_alert = true;
                            s.low_battery_threshold = pct;
                            this.commit_config(cx);
                        });
                    }
                }
            });

        let idle_options: [(SharedString, u16); 4] = [
            (t("state-off"), 0),
            ("1m".into(), 60),
            ("3m".into(), 180),
            ("5m".into(), 300),
        ];
        let idle_idx = idle_options
            .iter()
            .position(|(_, secs)| *secs == profile.idle_dim_secs)
            .unwrap_or(0);
        let idle_seg = SpSegmentedControl::new(
            "lp-idle-seg",
            idle_options.iter().map(|(lbl, _)| lbl.clone()).collect(),
        )
        .selected(idle_idx)
        .w_full()
        .on_select({
            let view = view_weak.clone();
            move |idx, _, cx| {
                if let Some((_, secs)) = idle_options.get(idx) {
                    let secs = *secs;
                    let _ = view.update(cx, |this, cx| {
                        this.config.settings_mut_for(this.edit_mac()).idle_dim_secs = secs;
                        this.commit_config(cx);
                    });
                }
            }
        });

        let leds_card = if snap.is_ds4() {
            SpSection::new(t("devinfo-kv-battery"))
        } else {
            SpSection::new(t("lighting-leds-card"))
                .child(
                    div()
                        .text_xs()
                        .text_color(color(theme.text_muted))
                        .child(t("lighting-leds-desc")),
                )
                .child(led_rows)
                .child(SpDivider::horizontal())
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
                                .child(t("lighting-led-brightness")),
                        )
                        .child(led_br_seg),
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
                                .child(t("lighting-mic-mute-led")),
                        )
                        .child(mute_seg),
                )
                .child(SpDivider::horizontal())
        };
        let leds_card = leds_card
            .child(
                SpSettingRow::new(
                    t("lighting-low-batt-flash"),
                    SpSwitch::new("lp-lowbatt-sw", profile.low_battery_alert)
                        .emphasized(true)
                        .on_change({
                            let view = view_weak.clone();
                            move |checked, _, cx| {
                                let _ = view.update(cx, |this, cx| {
                                    this.config
                                        .settings_mut_for(this.edit_mac())
                                        .low_battery_alert = checked;
                                    this.commit_config(cx);
                                });
                            }
                        }),
                )
                .description(t("lighting-low-batt-flash-desc")),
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
                            .child(t("lighting-alert-threshold")),
                    )
                    .child(bth_seg),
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
                            .child(t("lighting-idle-dim")),
                    )
                    .child(idle_seg),
            );

        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .child(page_header(
                        t(if snap.is_ds4() { "nav-lighting" } else { "lighting-title" }),
                        t(if snap.is_ds4() { "devinfo-cap-lightbar" } else { "lighting-subtitle" }),
                        &theme,
                    ))
                    .child(self.render_raw_output_toggle(cx)),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_start()
                    .gap_4()
                    .child(div().flex_1().min_w(px(460.0)).child(self.card_enter(rgb_card, 0, cx)))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(300.0))
                            .max_w(px(360.0))
                            .child(self.card_enter(leds_card, 1, cx)),
                    ),
            )
    }
}
