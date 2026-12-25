use gpui::{ClipboardItem, Context, Div, div, prelude::*};

use super::page_header;
use crate::i18n::{t, t_args_str, t_str};
use crate::protocol::{BatteryStatus, Transport};
use crate::ui::spectrum::{SpButton, SpSection, SpSettingRow, SpStatusLight, StatusTone};
use crate::ui::theme::Theme;
use crate::ui::widgets::info_kv_tile;
use crate::ui::{
    ActiveSlider, BT_IDLE_MAX_MINS, DsMasterView, NOTICE_ERROR_TTL, NOTICE_TTL, fmt_hms,
};

impl DsMasterView {
    /// Page: Device info & hardware diagnostics
    pub(crate) fn render_device_info_page(&self, cx: &mut Context<Self>) -> Div {
        let theme = Theme::of(cx);
        let view_weak = cx.entity().downgrade();
        let connected = !self.handles.is_empty();
        let snap = self.selected_snapshot().copied().unwrap_or_default();

        let model_str = if !connected {
            t_str("state-disconnected")
        } else {
            crate::protocol::constants::model_name(snap.product_id).to_owned()
        };
        let vid_pid_str = if connected && snap.product_id != 0 {
            format!("0x054C:0x{:04X}", snap.product_id)
        } else {
            "—".to_owned()
        };
        let mac_str = if connected && snap.mac_address != [0; 6] {
            let m = snap.mac_address;
            format!(
                "{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}",
                m[0], m[1], m[2], m[3], m[4], m[5]
            )
        } else {
            t_str("devinfo-unavailable")
        };
        let transport_str = if !connected {
            "—"
        } else {
            match snap.transport {
                Transport::Usb => "USB",
                Transport::Bluetooth => "Bluetooth",
            }
        };
        let fw_str = if connected && snap.firmware_version != 0 {
            format!("0x{:08X}", snap.firmware_version)
        } else {
            t_str("devinfo-unavailable")
        };
        let hw_str = if connected && snap.hardware_version != 0 {
            format!("0x{:08X}", snap.hardware_version)
        } else {
            t_str("devinfo-unavailable")
        };
        let fw_date_raw = String::from_utf8_lossy(&snap.firmware_date);
        let fw_date_trimmed = fw_date_raw.trim_matches('\0').trim();
        let fw_date_str = if connected && !fw_date_trimmed.is_empty() {
            fw_date_trimmed.to_owned()
        } else {
            t_str("devinfo-unavailable")
        };
        let batt_str = if !connected {
            "—".to_owned()
        } else {
            let st = match snap.battery_status {
                BatteryStatus::Charging => t_str("state-charging"),
                BatteryStatus::Full => t_str("devinfo-batt-full"),
                BatteryStatus::Discharging => t_str("devinfo-batt-discharging"),
                BatteryStatus::TempOrVoltageError => t_str("devinfo-batt-error"),
                BatteryStatus::Unknown => t_str("state-unknown"),
            };
            format!("{}% ({st})", snap.battery_percent)
        };
        let poll_str = if connected {
            format!("{:.0} Hz", snap.polling_hz)
        } else {
            "—".to_owned()
        };
        let conn_dur = if connected {
            fmt_hms(snap.connected_secs)
        } else {
            "00:00:00".to_owned()
        };
        let idle_dur = if connected {
            fmt_hms(snap.idle_secs)
        } else {
            "00:00:00".to_owned()
        };
        let audio_str = if !connected {
            "—".to_owned()
        } else {
            let hp = if snap.headphone_connected {
                t_str("devinfo-jack-in")
            } else {
                t_str("devinfo-no-jack")
            };
            let mic = if snap.mic_muted_hw {
                t_str("devinfo-mic-muted")
            } else if snap.mic_connected {
                t_str("devinfo-mic-ready")
            } else if snap.is_ds4() {
                t_str("devinfo-unavailable")
            } else {
                t_str("devinfo-mic-internal")
            };
            format!("{hp} · {mic}")
        };

        let copy_summary = format!(
            "Model: {model_str}\nVID:PID: {vid_pid_str}\nMAC: {mac_str}\nTransport: {transport_str}\nFirmware: {fw_str}\nBuild Date: {fw_date_str}\nHardware: {hw_str}\nBattery: {batt_str}\nPolling: {poll_str}\nConnected: {conn_dur}\nIdle: {idle_dur}\nAudio: {audio_str}"
        );

        let info_card = SpSection::new(t("devinfo-hw-card"))
            .action(
                SpButton::new("di-copy-btn", t("devinfo-copy-info"))
                    .secondary()
                    .small()
                    .on_click({
                        let view = view_weak.clone();
                        move |_, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copy_summary.clone()));
                            let _ = view.update(cx, |this, cx| {
                                this.set_status_notice(
                                    t("devinfo-copied-notice"),
                                    Some(NOTICE_TTL),
                                );
                                cx.notify();
                            });
                        }
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_3()
                    .child(info_kv_tile(t("devinfo-kv-model"), model_str, &theme))
                    .child(info_kv_tile(t("devinfo-kv-vidpid"), vid_pid_str, &theme))
                    .child(info_kv_tile(t("devinfo-kv-mac"), mac_str, &theme))
                    .child(info_kv_tile(t("devinfo-kv-transport"), transport_str, &theme))
                    .child(info_kv_tile(t("devinfo-kv-firmware"), fw_str, &theme))
                    .child(info_kv_tile(t("devinfo-kv-fw-build"), fw_date_str, &theme))
                    .child(info_kv_tile(t("devinfo-kv-hardware"), hw_str, &theme))
                    .child(info_kv_tile(t("devinfo-kv-battery"), batt_str, &theme))
                    .child(info_kv_tile(t("devinfo-kv-polling"), poll_str, &theme))
                    .child(info_kv_tile(t("devinfo-kv-conn-time"), conn_dur, &theme))
                    .child(info_kv_tile(t("devinfo-kv-idle-time"), idle_dur, &theme))
                    .child(info_kv_tile(t("devinfo-kv-audio-mic"), audio_str, &theme)),
            );

        let caps = [
            ("devinfo-cap-triggers", !snap.is_ds4()),
            ("devinfo-cap-haptics", !snap.is_ds4()),
            ("devinfo-cap-lightbar", true),
            ("devinfo-cap-player-leds", !snap.is_ds4()),
            ("devinfo-cap-mic-led", !snap.is_ds4()),
            ("devinfo-cap-touchpad", true),
            ("devinfo-cap-imu", true),
            ("devinfo-cap-rumble", true),
        ];
        let cap_tone = if connected {
            StatusTone::Positive
        } else {
            StatusTone::Neutral
        };
        let mut caps_grid = div().flex().flex_wrap().gap_x_5().gap_y_3();
        for (cap, supported) in caps {
            if !supported {
                continue;
            }
            caps_grid = caps_grid.child(SpStatusLight::new(t(cap), cap_tone));
        }

        let bt_idle_mins = self.config.bt_idle_disconnect_mins;
        let selected_bt_mac = self
            .selected_snapshot()
            .filter(|s| s.transport == Transport::Bluetooth && s.mac_address != [0; 6])
            .map(|s| s.mac_address);

        let bt_controls = div().flex().items_center().when_some(selected_bt_mac, |d, mac| {
            d.child(
                SpButton::new("di-bt-disc-now", t("devinfo-bt-disconnect-btn"))
                    .negative()
                    .small()
                    .on_click({
                        let view = view_weak.clone();
                        move |_, cx| {
                            let _ = view.update(cx, |this, cx| {
                                if let Some(engine) = &this.engine {
                                    match engine.disconnect_bluetooth_mac(mac) {
                                        Ok(()) => this.set_status_notice(
                                            t("devinfo-bt-disconnected-notice"),
                                            Some(NOTICE_TTL),
                                        ),
                                        Err(e) => this.set_status_notice(
                                            t_args_str(
                                                "devinfo-bt-disconnect-failed",
                                                &[("err", e.to_string().into())],
                                            ),
                                            Some(NOTICE_ERROR_TTL),
                                        ),
                                    }
                                    cx.notify();
                                }
                            });
                        }
                    }),
            )
        });

        let bt_power_card = SpSection::new(t("devinfo-bt-power-card"))
            .child(
                SpSettingRow::new(t("devinfo-bt-auto-disconnect"), bt_controls)
                    .description(t("devinfo-bt-auto-disconnect-desc")),
            )
            .child(self.render_sp_slider(
                "di-bt-idle-slider",
                t("devinfo-inactivity-timeout"),
                if bt_idle_mins == 0 {
                    t_str("state-off")
                } else {
                    t_args_str("devinfo-timeout-mins", &[("mins", bt_idle_mins.into())])
                },
                f32::from(bt_idle_mins.min(BT_IDLE_MAX_MINS)) / f32::from(BT_IDLE_MAX_MINS),
                1.0 / f32::from(BT_IDLE_MAX_MINS),
                true,
                false,
                ActiveSlider::BtIdleMinutes,
                cx,
            ));

        let caps_card = SpSection::new(t("devinfo-caps-card")).child(caps_grid);

        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(page_header(
                t("devinfo-title"),
                t("devinfo-subtitle"),
                &theme,
            ))
            .child(self.card_enter(info_card, 0, cx))
            .child(self.card_enter(bt_power_card, 1, cx))
            .child(self.card_enter(caps_card, 2, cx))
    }
}
