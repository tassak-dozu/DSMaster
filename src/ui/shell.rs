//! Pinned Spectrum application shell surfaces: workspace toolbar, bottom telemetry status bar,
//! and global `SpInlineAlert` banners (update, first-run Linux setup, DSX profile import).

use std::time::{Duration, Instant};

use gpui::{
    Animation, AnimationExt, AnyElement, Context, Div, FontWeight, SharedString, Window, div,
    ease_out_quint, prelude::*, px,
};

use super::icons::{battery_icon, bolt_icon, close_x_icon};
use super::platform_text;
use super::spectrum::motion::{BASE_MS, enter_slide, lerp};
use super::spectrum::{
    MotionPrefs, SpActionButton, SpActionGroup, SpButton, SpInlineAlert, SpPicker, SpStatusLight,
    SpSwitch, StatusTone,
};
use super::theme::{FONT_MONO, Theme, color, metrics};
use super::widgets::text_tooltip;
use super::window_chrome::WindowFrame;
use super::{ActivePage, DsMasterView, NOTICE_ERROR_TTL};
use crate::drivers::{DriverInstallJob, DriverInstallPhase, DriverKind};
use crate::emu::EmulationMode;
use crate::engine::session::is_low_battery_alert;
use crate::engine::{Engine, TelemetrySnapshot};
use crate::i18n::{t, t_args, t_args_str, t_str};
use crate::protocol::{BatteryStatus, Transport};
use crate::updater::{CURRENT_VERSION, open_release_url};

pub(super) fn format_session_duration(secs: u32) -> String {
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m {:02}s", secs / 60, secs % 60)
    } else {
        format!("{}h {:02}m", secs / 3600, (secs % 3600) / 60)
    }
}

pub(super) fn format_audio_route(snap: &TelemetrySnapshot) -> String {
    if snap.bt_audio_streaming {
        t_str("audio-route-bt-audio")
    } else if snap.bt_haptics_streaming {
        t_str("audio-route-bt-haptics")
    } else if snap.headphone_connected {
        t_str("audio-route-headset")
    } else if snap.transport == Transport::Usb {
        t_str("audio-route-usb")
    } else {
        t_str("audio-route-idle")
    }
}

struct ToolbarVisState {
    last_show: bool,
    changed_at: Instant,
    anim_gen: u64,
}

impl DsMasterView {
    /// Smoothly expands/collapses the 52px workspace toolbar when switching between Controller
    /// pages and Profiles/Settings. Removes `overflow_hidden` once expanded so the Profile picker
    /// dropdown is never clipped, and unmounts the hidden toolbar after collapsing.
    pub(super) fn render_workspace_toolbar_slot(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let show = self.page.is_controller_section();
        let reduced = MotionPrefs::reduced(cx);
        let state = window.use_keyed_state("sp-toolbar-vis", cx, |_, _| ToolbarVisState {
            last_show: show,
            changed_at: Instant::now() - Duration::from_secs(1),
            anim_gen: 0,
        });
        let (anim_gen, changed_at) = state.update(cx, |s, _| {
            if s.last_show != show {
                s.last_show = show;
                s.changed_at = Instant::now();
                s.anim_gen = s.anim_gen.wrapping_add(1).max(1);
            }
            (s.anim_gen, s.changed_at)
        });

        if reduced || anim_gen == 0 {
            return if show {
                self.render_workspace_toolbar(cx).into_any_element()
            } else {
                div().h(px(0.0)).into_any_element()
            };
        }

        if !show && changed_at.elapsed() >= Duration::from_millis(BASE_MS + 60) {
            return div().h(px(0.0)).into_any_element();
        }

        let bar = self.render_workspace_toolbar(cx);
        div()
            .w_full()
            .flex_shrink_0()
            .child(bar)
            .with_animation(
                ("sp-toolbar-vis-anim", anim_gen),
                Animation::new(Duration::from_millis(BASE_MS)).with_easing(ease_out_quint()),
                move |el, t| {
                    let p = if show { t } else { 1.0 - t };
                    let h = lerp(0.0, 52.0, p);
                    let styled = el.h(px(h)).opacity(p);
                    if show && t >= 0.99 {
                        styled
                    } else {
                        styled.overflow_hidden()
                    }
                },
            )
            .into_any_element()
    }

    /// Pinned 52px Spectrum workspace toolbar shown above the scroll area on Controller pages.
    pub(super) fn render_workspace_toolbar(&self, cx: &mut Context<Self>) -> Div {
        let theme = Theme::of(cx);
        let view_weak = cx.entity().downgrade();
        let profile = self.config.settings_for(self.edit_mac());
        let shown = self.config.profile_name_for(self.edit_mac()).to_owned();
        let pinned = self.config.pinned_profile(self.edit_mac()).is_some();
        let active_named = self.config.profiles.iter().find(|p| p.name == shown);
        let games = active_named.map(|p| p.games.as_slice()).unwrap_or_default();
        let cloak_on = self
            .engine
            .as_ref()
            .map(Engine::is_cloak_enabled)
            .unwrap_or(self.config.cloak_physical);

        let profile_names: Vec<String> = self
            .config
            .profiles
            .iter()
            .map(|p| p.name.clone())
            .collect();
        let selected_profile_idx = profile_names
            .iter()
            .position(|name| name == &shown)
            .unwrap_or(0);

        let context_note = if pinned {
            Some(t_str("toolbar-pinned"))
        } else if let [first, rest @ ..] = games {
            if rest.is_empty() {
                Some(t_args_str("toolbar-auto-game", &[("game", first.as_str().into())]))
            } else {
                Some(t_args_str(
                    "toolbar-auto-games",
                    &[("game", first.as_str().into()), ("extra", rest.len().into())],
                ))
            }
        } else {
            None
        };

        let profile_names_pick = profile_names.clone();
        let profile_group = div()
            .flex()
            .items_center()
            .gap(px(10.0))
            .min_w(px(0.0))
            .child(
                div()
                    .text_size(px(12.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(color(theme.gray_700))
                    .whitespace_nowrap()
                    .child(t("toolbar-profile")),
            )
            .child(
                SpPicker::new("toolbar-profile-picker", profile_names)
                    .selected(selected_profile_idx)
                    .min_w(px(164.0))
                    .max_w(px(210.0))
                    .menu_min_w(px(216.0))
                    .align_left()
                    .on_select({
                        let view = view_weak.clone();
                        move |idx, _, cx| {
                            if let Some(name) = profile_names_pick.get(idx).cloned() {
                                let _ = view.update(cx, |this, cx| {
                                    this.set_controller_profile(this.edit_mac(), Some(name));
                                    this.commit_config(cx);
                                });
                            }
                        }
                    })
                    .footer_action(t("toolbar-manage-profiles"), {
                        let view = view_weak.clone();
                        move |_, cx| {
                            let _ = view.update(cx, |this, cx| {
                                this.page = ActivePage::Profiles;
                                cx.notify();
                            });
                        }
                    }),
            )
            .when_some(context_note, |d, note| {
                d.child(
                    div()
                        .text_size(px(12.0))
                        .text_color(color(theme.gray_600))
                        .whitespace_nowrap()
                        .child(note),
                )
            });

        let vds_tip = if self.vds_available {
            platform_text::vds_tooltip_ready()
        } else {
            platform_text::vds_tooltip_missing()
        };
        let make_emu_btn = |id: &'static str, label: SharedString, mode: EmulationMode| {
            SpActionButton::new(id)
                .label(label)
                .selected(profile.emulation == mode)
                .on_click({
                    let view = view_weak.clone();
                    move |_, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.set_emulation_mode(mode, cx);
                        });
                    }
                })
        };
        let emu_group = SpActionGroup::new()
            .child(make_emu_btn("top-emu-none", t("emu-passthrough"), EmulationMode::None))
            .child(make_emu_btn("top-emu-x360", t("emu-xbox360"), EmulationMode::Xbox360))
            .child(make_emu_btn(
                "top-emu-ds4",
                t("emu-ds4"),
                EmulationMode::DualShock4,
            ))
            .child(
                make_emu_btn("top-emu-ds5", t("emu-dualsense"), EmulationMode::DualSense)
                    .tooltip(text_tooltip(vds_tip)),
            );

        let cloak_tip = if cloak_on {
            platform_text::cloak_tooltip_on()
        } else {
            platform_text::cloak_tooltip_off()
        };
        let cloak_ctrl = div()
            .flex()
            .items_center()
            .gap(px(8.0))
            .flex_shrink_0()
            .child(
                div()
                    .text_size(px(13.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(color(if cloak_on {
                        theme.gray_900
                    } else {
                        theme.gray_800
                    }))
                    .whitespace_nowrap()
                    .child(t("toolbar-cloak")),
            )
            .child(
                SpSwitch::new("top-cloak-sw", cloak_on)
                    .emphasized(true)
                    .tooltip(text_tooltip(cloak_tip))
                    .on_change({
                        let view = view_weak.clone();
                        move |_, _, cx| {
                            let _ = view.update(cx, |this, cx| {
                                this.toggle_cloak(cx);
                            });
                        }
                    }),
            );

        div()
            .w_full()
            .min_h(px(52.0))
            .flex_shrink_0()
            .px_4()
            .py_2()
            .bg(color(theme.bg_panel))
            .border_b_1()
            .border_color(color(theme.border_divider))
            .flex()
            .items_center()
            .gap_3()
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .items_center()
                    .justify_start()
                    .child(profile_group),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(emu_group),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .items_center()
                    .justify_end()
                    .child(cloak_ctrl),
            )
    }

    /// Pinned 38px Spectrum bottom status bar showing live controller status and telemetry.
    pub(super) fn render_status_bar(&self, frame: WindowFrame, cx: &mut Context<Self>) -> Div {
        let theme = Theme::of(cx);
        let snap = self.selected_snapshot().copied().filter(|s| s.active);

        let (status_label, status_tone, batt_text, batt_color, poll_text, audio_text, session_text) =
            match snap {
                Some(s) => {
                    let model = crate::protocol::constants::model_name(s.product_id);
                    let transport = match s.transport {
                        Transport::Usb => "USB",
                        Transport::Bluetooth => "Bluetooth",
                    };
                    let pct = s.battery_percent.min(100);
                    let charging = s.battery_status == BatteryStatus::Charging;
                    let (tone, bcol) = if charging {
                        (StatusTone::Positive, theme.positive)
                    } else if pct <= 10 {
                        (StatusTone::Negative, theme.negative)
                    } else if pct <= 20 {
                        (StatusTone::Notice, theme.notice)
                    } else {
                        (StatusTone::Positive, theme.gray_900)
                    };
                    let batt = if charging {
                        t_args_str("statusbar-battery-charging", &[("percent", pct.into())])
                    } else {
                        format!("{pct}%")
                    };
                    let hz = s.polling_hz.max(0.0).round() as u32;
                    let poll = if hz > 0 {
                        format!("{hz} Hz")
                    } else {
                        t_str("state-idle")
                    };
                    let audio = format_audio_route(&s);
                    let session = format_session_duration(s.connected_secs);
                    let pad_suffix = if self.handles.len() > 1 {
                        format!(
                            " {}",
                            t_args_str(
                                "statusbar-pad-suffix",
                                &[("index", (self.selected_idx + 1).into())]
                            )
                        )
                    } else {
                        String::new()
                    };
                    (
                        format!("{model} · {transport}{pad_suffix}"),
                        tone,
                        batt,
                        bcol,
                        poll,
                        audio,
                        session,
                    )
                }
                None => (
                    t_str("statusbar-no-controller"),
                    StatusTone::Neutral,
                    "—".to_owned(),
                    theme.gray_700,
                    t_str("state-idle"),
                    "—".to_owned(),
                    "—".to_owned(),
                ),
            };

        let batt_icon = snap.map(|s| {
            let pct = s.battery_percent.min(100);
            if s.battery_status == BatteryStatus::Charging {
                bolt_icon(11.0, theme.positive)
            } else {
                battery_icon(14.0, pct, batt_color)
            }
        });

        let metric = |label: SharedString, value: String, val_col: u32, mono: bool| {
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .text_size(px(12.0))
                .whitespace_nowrap()
                .child(div().text_color(color(theme.gray_700)).child(label))
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(color(val_col))
                        .when(mono, |d| d.font_family(FONT_MONO))
                        .child(SharedString::from(value)),
                )
        };

        let batt_metric = div()
            .flex()
            .items_center()
            .gap(px(6.0))
            .text_size(px(12.0))
            .whitespace_nowrap()
            .child(div().text_color(color(theme.gray_700)).child(t("statusbar-battery")))
            .children(batt_icon)
            .child(
                div()
                    .font_family(FONT_MONO)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(color(batt_color))
                    .child(SharedString::from(batt_text)),
            );

        div()
            .w_full()
            .min_h(px(38.0))
            .flex_shrink_0()
            .px_4()
            .py(px(6.0))
            .bg(color(theme.bg_panel))
            .border_t_1()
            .border_color(color(theme.border_divider))
            .when(frame.round_bottom_right(), |d| {
                d.rounded_br(frame.inner_radius())
            })
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_x_5()
            .gap_y_1()
            .child(SpStatusLight::new(status_label, status_tone).animated("sb-status-light"))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_x_5()
                    .gap_y_1()
                    .child(batt_metric)
                    .child(metric(t("statusbar-polling-rate"), poll_text, theme.gray_900, true))
                    .child(metric(t("statusbar-audio"), audio_text, theme.gray_900, false))
                    .child(metric(t("statusbar-session"), session_text, theme.gray_900, true)),
            )
    }

    pub(super) fn render_update_banner(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.page == ActivePage::Settings || self.update_banner_dismissed {
            return None;
        }
        let release = self.available_update.as_ref()?;
        let view_weak = cx.entity().downgrade();
        let ver = release.version.clone();
        let release_url = release.release_url.clone();
        let active_phase = self.update_install_label();

        let mut actions = div()
            .flex()
            .items_center()
            .gap_2()
            .flex_shrink_0()
            .child(
                SpButton::new("upd-banner-notes", t("banner-update-release-notes"))
                    .secondary()
                    .small()
                    .on_click({
                        let view = view_weak.clone();
                        move |_, cx| {
                            if let Err(err) = open_release_url(&release_url) {
                                let _ = view.update(cx, |this, cx| {
                                    this.set_status_notice(err, Some(NOTICE_ERROR_TTL));
                                    cx.notify();
                                });
                            }
                        }
                    }),
            );

        if let Some(label) = active_phase {
            actions = actions.child(SpStatusLight::new(label, StatusTone::Informative));
        } else {
            actions = actions
                .child(
                    SpButton::new("upd-banner-install", t("banner-update-install"))
                        .accent()
                        .small()
                        .on_click({
                            let view = view_weak.clone();
                            move |_, cx| {
                                let _ = view.update(cx, |this, cx| {
                                    this.start_update_install(cx);
                                });
                            }
                        }),
                )
                .child(
                    SpButton::new("upd-banner-later", t("action-later"))
                        .quiet()
                        .small()
                        .on_click({
                            let view = view_weak.clone();
                            move |_, cx| {
                                let _ = view.update(cx, |this, cx| {
                                    this.update_banner_dismissed = true;
                                    cx.notify();
                                });
                            }
                        }),
                );
        }

        let alert = SpInlineAlert::new(
            t_args("banner-update-title", &[("version", ver.as_str().into())]),
            StatusTone::Informative,
        )
        .body(t_args(
            "banner-update-body",
            &[("current", CURRENT_VERSION.into())],
        ))
        .action(actions);
        Some(enter_slide(
            div().w_full().flex_shrink_0().child(alert),
            "banner-update-in",
            BASE_MS,
            -6.0,
            MotionPrefs::reduced(cx),
        ))
    }

    /// First-run prompt (Linux) to install the device permission rules.
    pub(super) fn render_setup_banner(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let all_ready = self.vigem_available && self.hidhide_available && self.vds_available;
        let installing = self.driver_install.as_ref().map(DriverInstallJob::phase);
        if !cfg!(target_os = "linux")
            || self.page != ActivePage::QuickSettings
            || self.config.setup_prompt_dismissed
            || (all_ready && installing.is_none())
        {
            return None;
        }
        let view_weak = cx.entity().downgrade();

        let mut actions = div().flex().items_center().gap_2().flex_shrink_0();
        if let Some(phase) = &installing {
            let label = match phase {
                DriverInstallPhase::RunningInstaller => t("banner-setup-waiting-password"),
                _ => t("banner-setup-setting-up"),
            };
            actions = actions.child(SpStatusLight::new(label, StatusTone::Informative));
        } else {
            actions = actions
                .child(
                    SpButton::new("setup-banner-run", t("banner-setup-run"))
                        .accent()
                        .small()
                        .on_click({
                            let view = view_weak.clone();
                            move |_, cx| {
                                let _ = view.update(cx, |this, cx| {
                                    this.setup_banner_note = None;
                                    this.start_driver_install(DriverKind::VigemBus, cx);
                                });
                            }
                        }),
                )
                .child(
                    SpButton::new("setup-banner-later", t("action-not-now"))
                        .quiet()
                        .small()
                        .on_click({
                            let view = view_weak.clone();
                            move |_, cx| {
                                let _ = view.update(cx, |this, cx| {
                                    this.config.setup_prompt_dismissed = true;
                                    this.commit_config(cx);
                                });
                            }
                        }),
                );
        }

        let (tone, detail) = match &self.setup_banner_note {
            Some(note) if installing.is_none() => (StatusTone::Notice, note.clone()),
            _ => (StatusTone::Informative, t_str("banner-setup-body")),
        };

        let alert = SpInlineAlert::new(t("banner-setup-title"), tone)
            .body(detail)
            .action(actions);
        Some(enter_slide(
            div().w_full().flex_shrink_0().child(alert),
            "banner-setup-in",
            BASE_MS,
            -6.0,
            MotionPrefs::reduced(cx),
        ))
    }

    /// First-run offer to bring over the user's DSX profiles.
    pub(super) fn render_dsx_import_banner(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.dsx_import_offer.as_ref()?;
        let view_weak = cx.entity().downgrade();
        let actions = div()
            .flex()
            .items_center()
            .gap_2()
            .flex_shrink_0()
            .child(
                SpButton::new("dsx-import-yes", t("action-import"))
                    .accent()
                    .small()
                    .on_click({
                        let view = view_weak.clone();
                        move |_, cx| {
                            let _ = view.update(cx, |this, cx| {
                                this.dsx_import_offer = None;
                                this.import_profiles_from_dsx(cx);
                            });
                        }
                    }),
            )
            .child(
                SpButton::new("dsx-import-no", t("action-not-now"))
                    .quiet()
                    .small()
                    .on_click({
                        let view = view_weak.clone();
                        move |_, cx| {
                            let _ = view.update(cx, |this, cx| {
                                this.dsx_import_offer = None;
                                this.commit_config(cx);
                            });
                        }
                    }),
            );

        let alert = SpInlineAlert::new(t("banner-dsx-title"), StatusTone::Informative)
            .body(t("banner-dsx-body"))
            .action(actions);
        Some(enter_slide(
            div().w_full().flex_shrink_0().child(alert),
            "banner-dsx-in",
            BASE_MS,
            -6.0,
            MotionPrefs::reduced(cx),
        ))
    }

    /// Floating Spectrum toast pill anchored bottom-right above the status bar for transient
    /// status notices, engine errors, and low-battery warnings.
    pub(super) fn render_floating_toast(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let theme = Theme::of(cx);
        let view_weak = cx.entity().downgrade();

        let low_batt = self.selected_snapshot().and_then(|s| {
            if !self.handles.is_empty()
                && self.low_battery_toast_dismissed != Some(s.session_id)
                && is_low_battery_alert(
                    &self.config.settings_for(self.edit_mac()),
                    s.battery_percent,
                    s.battery_status,
                )
            {
                Some((
                    s.session_id,
                    t_args_str("toast-low-battery-inline", &[("percent", s.battery_percent.into())]),
                ))
            } else {
                None
            }
        });

        #[derive(Clone, Copy)]
        enum DismissKind {
            None,
            StatusNotice,
            LowBattery(u64),
        }

        let (msg, tone, dismiss) = if let Some(err) = &self.engine_error {
            (err.clone(), StatusTone::Negative, DismissKind::None)
        } else if let Some(notice) = &self.status_notice {
            let tone = if self.status_notice_is_error {
                StatusTone::Notice
            } else {
                StatusTone::Informative
            };
            (notice.clone(), tone, DismissKind::StatusNotice)
        } else if let Some((sid, msg)) = low_batt {
            (msg, StatusTone::Notice, DismissKind::LowBattery(sid))
        } else {
            return None;
        };

        let border_col = match tone {
            StatusTone::Negative => theme.negative,
            StatusTone::Notice => theme.notice,
            StatusTone::Positive => theme.positive,
            StatusTone::Informative => theme.border_field,
            StatusTone::Neutral => theme.border_field,
        };
        let dot_col = tone.dot_color(&theme);

        let anim_key = SharedString::from(format!("sp-toast-in-{msg}"));
        let pill = div()
            .id("sp-floating-toast")
            .occlude()
            .absolute()
            .right(px(20.0))
            .bottom(px(52.0))
            .max_w(px(460.0))
            .pl(px(14.0))
            .pr(px(10.0))
            .py(px(8.0))
            .rounded(metrics::RADIUS_MD)
            .bg(color(theme.bg_popover))
            .border_1()
            .border_color(color(border_col))
            .shadow(theme.overlay_shadow())
            .flex()
            .items_center()
            .gap(px(10.0))
            .child(
                div()
                    .size(px(8.0))
                    .rounded_full()
                    .bg(color(dot_col))
                    .flex_shrink_0(),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .text_size(px(13.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(color(theme.gray_900))
                    .child(msg),
            );

        let pill = if !matches!(dismiss, DismissKind::None) {
            pill.child(
                SpActionButton::new("sp-floating-toast-dismiss")
                    .icon(close_x_icon(12.0, theme.text_secondary))
                    .quiet(true)
                    .small()
                    .tooltip(text_tooltip(t("action-dismiss-esc")))
                    .on_click({
                        let view = view_weak;
                        move |_, cx| {
                            let _ = view.update(cx, |this, cx| {
                                match dismiss {
                                    DismissKind::StatusNotice => this.clear_status_notice(),
                                    DismissKind::LowBattery(sid) => {
                                        this.low_battery_toast_dismissed = Some(sid);
                                    }
                                    DismissKind::None => {}
                                }
                                cx.notify();
                            });
                        }
                    }),
            )
        } else {
            pill
        };

        if MotionPrefs::reduced(cx) {
            Some(pill.into_any_element())
        } else {
            Some(
                pill.with_animation(
                    gpui::ElementId::Name(anim_key),
                    Animation::new(Duration::from_millis(BASE_MS)).with_easing(ease_out_quint()),
                    |el, t| el.opacity(t).bottom(px(52.0 - 10.0 * (1.0 - t))),
                )
                .into_any_element(),
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_session_durations_cleanly() {
        assert_eq!(format_session_duration(0), "0s");
        assert_eq!(format_session_duration(42), "42s");
        assert_eq!(format_session_duration(65), "1m 05s");
        assert_eq!(format_session_duration(3661), "1h 01m");
    }

    #[test]
    fn formats_audio_route_priority() {
        let mut s = TelemetrySnapshot {
            transport: Transport::Usb,
            ..Default::default()
        };
        assert_eq!(format_audio_route(&s), "USB Audio");

        s.headphone_connected = true;
        assert_eq!(format_audio_route(&s), "Headset");

        s.bt_haptics_streaming = true;
        assert_eq!(format_audio_route(&s), "BT Haptics");

        s.bt_audio_streaming = true;
        assert_eq!(format_audio_route(&s), "BT Audio");

        let bt_idle = TelemetrySnapshot {
            transport: Transport::Bluetooth,
            ..Default::default()
        };
        assert_eq!(format_audio_route(&bt_idle), "Idle");
    }
}
