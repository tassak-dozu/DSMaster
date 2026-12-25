mod controller_view;
mod dualsense_paths;
pub(crate) mod gyro_view;
mod icons;
#[cfg_attr(windows, path = "native_window_windows.rs")]
#[cfg_attr(target_os = "linux", path = "native_window_linux.rs")]
#[cfg_attr(target_os = "macos", path = "native_window_macos.rs")]
pub(crate) mod native_window;
mod pages;
mod platform_text;
mod profiles_page;
mod remap_diagram;
mod shell;
mod sidebar;
pub mod spectrum;
mod stage_transition;
pub mod theme;
mod toast;
mod tray_flyout;
mod vk_map;
mod widgets;
mod window_chrome;

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const NOTICE_TTL: Duration = Duration::from_secs(4);
const NOTICE_ERROR_TTL: Duration = Duration::from_secs(7);

use gpui::{
    App, AsyncApp, Bounds, Context, Div, FocusHandle, FontWeight, Global, KeyDownEvent,
    MouseButton, MouseDownEvent, MouseMoveEvent, PathBuilder, Pixels, RenderImage, ScrollHandle,
    Subscription, Task, Window, WindowControlArea, WindowHandle, canvas, div, point, prelude::*,
    px, relative,
};

use self::controller_view::{ControllerPreviewState, HighlightZone, virtual_dualsense};
use self::icons::{win_close_icon, win_max_icon, win_min_icon};
use self::spectrum::{FocusGate, MotionPrefs};
use self::stage_transition::{
    FLAT_CAPTION_GAP, FLAT_CAPTION_H, FLAT_STAGE_COMPACT_H, FLAT_STAGE_H, StageFrame, StageKind,
    page_content_frame, stage_frame, transition_ms,
};
use self::theme::{FONT_SANS, Theme, color, color_alpha, hsv_to_rgb, rgb_to_hsv};
use self::toast::{ToastKind, ToastPalette, ToastPayload, show_toast_popup};
use self::widgets::{SLIDER_SLOTS, text_tooltip};
use self::window_chrome::WindowFrame;
use crate::cloak::HidHideManager;
use crate::drivers::{DriverInstallJob, DriverInstallPhase, DriverKind};
use crate::emu::EmulationMode;
use crate::emu::dualsense::is_usbip_win2_installed;
use crate::emu::vigem::is_vigem_installed;
use crate::engine::keyboard::poll_recorded_hotkey;
use crate::engine::profile::{
    ButtonAction, ControllerProfile, CustomTriggerConfig, MAX_MACRO_STEPS, MacroStep,
    RemappableButton, TriggerPreset, format_key_combo,
};
use crate::engine::profiles_store::{
    AppConfig, NamedProfile, ThemeAccent, ThemeMode, ThemePalette, config_path, mac_key,
    save_config,
};
use crate::engine::session::is_low_battery_alert;
use crate::engine::{Engine, SeqLock, TelemetrySnapshot};
use crate::protocol::{BatteryStatus, DPad, DualSenseButtons, Transport};

/// Bitmask over `RemappableButton::TURBO_TARGETS` (`bit i` corresponds to `TURBO_TARGETS[i]`).
fn turbo_targets_pressed_mask(snap: &TelemetrySnapshot) -> u16 {
    let mut mask = 0u16;
    for (i, &btn) in RemappableButton::TURBO_TARGETS.iter().enumerate() {
        let pressed = match btn {
            RemappableButton::Cross => snap.buttons.contains(DualSenseButtons::CROSS),
            RemappableButton::Circle => snap.buttons.contains(DualSenseButtons::CIRCLE),
            RemappableButton::Square => snap.buttons.contains(DualSenseButtons::SQUARE),
            RemappableButton::Triangle => snap.buttons.contains(DualSenseButtons::TRIANGLE),
            RemappableButton::L1 => snap.buttons.contains(DualSenseButtons::L1),
            RemappableButton::R1 => snap.buttons.contains(DualSenseButtons::R1),
            RemappableButton::L2 => snap.l2_analog >= 64,
            RemappableButton::R2 => snap.r2_analog >= 64,
            RemappableButton::L3 => snap.buttons.contains(DualSenseButtons::L3),
            RemappableButton::R3 => snap.buttons.contains(DualSenseButtons::R3),
            RemappableButton::DpadUp => {
                matches!(snap.dpad, DPad::North | DPad::NorthEast | DPad::NorthWest)
            }
            RemappableButton::DpadDown => {
                matches!(snap.dpad, DPad::South | DPad::SouthEast | DPad::SouthWest)
            }
            RemappableButton::DpadLeft => {
                matches!(snap.dpad, DPad::West | DPad::NorthWest | DPad::SouthWest)
            }
            RemappableButton::DpadRight => {
                matches!(snap.dpad, DPad::East | DPad::NorthEast | DPad::SouthEast)
            }
            _ => false,
        };
        if pressed {
            mask |= 1u16 << i;
        }
    }
    mask
}

/// Returns the first `TURBO_TARGETS` button that transitioned from released to pressed.
fn detect_newly_pressed_turbo_target(prev_mask: u16, cur_mask: u16) -> Option<RemappableButton> {
    let newly_pressed = cur_mask & !prev_mask;
    if newly_pressed == 0 {
        return None;
    }
    RemappableButton::TURBO_TARGETS
        .get(newly_pressed.trailing_zeros() as usize)
        .copied()
}
use crate::startup::is_run_at_startup_enabled;
use crate::tray::{SystemTray, TrayAction, TrayState};
use crate::updater::{
    CURRENT_VERSION, ReleaseInfo, UpdateCheckJob, UpdateCheckOutcome, UpdateInstallJob,
    UpdateInstallPhase, apply_and_relaunch,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum MotionRemapTab {
    GyroTouchpad,
    ButtonRemap,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SettingsTab {
    General,
    Drivers,
    Integrations,
    Updates,
}

impl SettingsTab {
    const ALL: [Self; 4] = [Self::General, Self::Drivers, Self::Integrations, Self::Updates];

    fn label(self) -> gpui::SharedString {
        match self {
            Self::General => crate::i18n::t("settings-tab-general"),
            Self::Drivers => crate::i18n::t_os("settings-tab-drivers"),
            Self::Integrations => crate::i18n::t("settings-tab-integrations"),
            Self::Updates => crate::i18n::t("settings-tab-updates"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActivePage {
    QuickSettings,
    Profiles,
    Sticks,
    Triggers,
    Audio,
    Lighting,
    MotionRemap,
    DeviceInfo,
    Settings,
}

impl ActivePage {
    fn highlight_zone(self) -> HighlightZone {
        match self {
            Self::Sticks => HighlightZone::Sticks,
            Self::Triggers => HighlightZone::Triggers,
            Self::Lighting => HighlightZone::Lighting,
            Self::MotionRemap => HighlightZone::Buttons,
            _ => HighlightZone::None,
        }
    }

    /// Which controller stage the page shows at the top of the canvas: the live 3D model on
    /// the Motion page, the flat 2D drawing on the other controller pages.
    fn stage_kind(self) -> StageKind {
        match self {
            Self::MotionRemap => StageKind::Orbit,
            Self::QuickSettings => StageKind::Flat(FLAT_STAGE_H),
            p if p.shows_controller_stage() => StageKind::Flat(FLAT_STAGE_COMPACT_H),
            _ => StageKind::None,
        }
    }

    fn shows_controller_stage(self) -> bool {
        matches!(
            self,
            Self::QuickSettings
                | Self::Sticks
                | Self::Triggers
                | Self::Audio
                | Self::Lighting
                | Self::MotionRemap
        )
    }

    fn is_controller_section(self) -> bool {
        !matches!(self, Self::Profiles | Self::Settings)
    }
}

#[derive(Clone)]
pub struct WindowControlState {
    pub raw_hwnd: isize,
    pub work_in_background: Arc<AtomicBool>,
    pub window_hidden: Arc<AtomicBool>,
    pub force_quit: Arc<AtomicBool>,
}

const RGB_SWATCHES: [(&str, [u8; 3]); 8] = [
    ("Off", [0, 0, 0]),
    ("Cobalt", [0, 102, 255]),
    ("Ice", [210, 224, 240]),
    ("Cyan", [0, 212, 255]),
    ("Emerald", [0, 224, 48]),
    ("Gold", [255, 196, 0]),
    ("Crimson", [255, 0, 0]),
    ("Violet", [148, 0, 255]),
];

const PLAYER_LED_OPTIONS: [(&str, u8); 5] = [
    ("Off", 0x00),
    ("P1", 0x04),
    ("P2", 0x0A),
    ("P3", 0x15),
    ("P4", 0x1B),
];

const MAX_STICK_DZ: f32 = 0.35;
const MAX_OUTER_DZ: f32 = 0.40;
const MAX_TRIGGER_DZ_PCT: f32 = 35.0;
const MAX_GYRO_DZ: f32 = 8.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ActiveSlider {
    LeftInner,
    LeftAnti,
    RightInner,
    RightAnti,
    Trigger,
    HueBar,
    RedChannel,
    GreenChannel,
    BlueChannel,
    LeftOuter,
    RightOuter,
    RightTriggerDz,
    RumbleStrength,
    LightbarBrightness,
    GyroDeadzone,
    CustomLeftStart,
    CustomLeftEnd,
    CustomLeftForce,
    CustomLeftFreq,
    CustomRightStart,
    CustomRightEnd,
    CustomRightForce,
    CustomRightFreq,
    BtSpeakerVolume,
    BtHapticsGain,
    BtMicGain,
    PopupVolume,
    BtIdleMinutes,
}

impl ActiveSlider {
    #[inline]
    fn slot(self) -> usize {
        match self {
            Self::LeftInner => 0,
            Self::LeftAnti => 1,
            Self::RightInner => 2,
            Self::RightAnti => 3,
            Self::Trigger => 4,
            Self::HueBar => 5,
            Self::RedChannel => 6,
            Self::GreenChannel => 7,
            Self::BlueChannel => 8,
            Self::LeftOuter => 9,
            Self::RightOuter => 10,
            Self::RightTriggerDz => 11,
            Self::RumbleStrength => 12,
            Self::LightbarBrightness => 13,
            Self::GyroDeadzone => 14,
            Self::CustomLeftStart => 15,
            Self::CustomLeftEnd => 16,
            Self::CustomLeftForce => 17,
            Self::CustomLeftFreq => 18,
            Self::CustomRightStart => 19,
            Self::CustomRightEnd => 20,
            Self::CustomRightForce => 21,
            Self::CustomRightFreq => 22,
            Self::BtSpeakerVolume => 23,
            Self::BtHapticsGain => 24,
            Self::BtMicGain => 25,
            Self::PopupVolume => 26,
            Self::BtIdleMinutes => 27,
        }
    }

    /// Default normalized ratio (`0.0..=1.0`) for double-click reset on Spectrum sliders.
    pub(crate) fn default_ratio(self) -> Option<f32> {
        let p = ControllerProfile::default();
        let c = AppConfig::default();
        let ct = CustomTriggerConfig::default();
        Some(match self {
            Self::LeftInner | Self::RightInner => (p.left_stick.deadzone / MAX_STICK_DZ).clamp(0.0, 1.0),
            Self::LeftAnti | Self::RightAnti => (p.left_stick.anti_deadzone / MAX_STICK_DZ).clamp(0.0, 1.0),
            Self::LeftOuter | Self::RightOuter => (p.left_stick.outer_deadzone / MAX_OUTER_DZ).clamp(0.0, 1.0),
            Self::Trigger | Self::RightTriggerDz => {
                ((p.triggers.deadzone as f32 * 100.0 / 255.0) / MAX_TRIGGER_DZ_PCT).clamp(0.0, 1.0)
            }
            Self::RumbleStrength => p.rumble_strength.clamp(0.0, 1.0),
            Self::LightbarBrightness => p.lightbar_brightness.clamp(0.0, 1.0),
            Self::GyroDeadzone => (p.gyro_deadzone / MAX_GYRO_DZ).clamp(0.0, 1.0),
            Self::CustomLeftStart | Self::CustomRightStart => (ct.start_position as f32 / 8.0).clamp(0.0, 1.0),
            Self::CustomLeftEnd | Self::CustomRightEnd => {
                (ct.end_position.saturating_sub(1) as f32 / 8.0).clamp(0.0, 1.0)
            }
            Self::CustomLeftForce | Self::CustomRightForce => {
                (ct.strength.saturating_sub(1) as f32 / 7.0).clamp(0.0, 1.0)
            }
            Self::CustomLeftFreq | Self::CustomRightFreq => {
                (ct.frequency.saturating_sub(1) as f32 / 99.0).clamp(0.0, 1.0)
            }
            Self::BtSpeakerVolume => p.bt_speaker_volume.clamp(0.0, 1.0),
            Self::BtHapticsGain => p.bt_haptics_gain.clamp(0.0, 1.0),
            Self::BtMicGain => (p.bt_mic_gain / 2.0).clamp(0.0, 1.0),
            Self::PopupVolume => (c.popup_volume_percent as f32 / 100.0).clamp(0.0, 1.0),
            Self::BtIdleMinutes => {
                (c.bt_idle_disconnect_mins as f32 / BT_IDLE_MAX_MINS as f32).clamp(0.0, 1.0)
            }
            Self::HueBar | Self::RedChannel | Self::GreenChannel | Self::BlueChannel => return None,
        })
    }
}

/// Maps `Ctrl+<key>` global navigation shortcuts to their target [`ActivePage`].
fn shortcut_page_for_key(key: &str) -> Option<ActivePage> {
    match key.to_ascii_lowercase().as_str() {
        "1" => Some(ActivePage::QuickSettings),
        "2" => Some(ActivePage::Sticks),
        "3" => Some(ActivePage::Triggers),
        "4" => Some(ActivePage::Audio),
        "5" => Some(ActivePage::Lighting),
        "6" => Some(ActivePage::MotionRemap),
        "7" => Some(ActivePage::DeviceInfo),
        "8" | "p" => Some(ActivePage::Profiles),
        "9" | "," => Some(ActivePage::Settings),
        _ => None,
    }
}

/// Longest Bluetooth idle timeout the slider offers (0 = off).
const BT_IDLE_MAX_MINS: u16 = 60;

const HAIR_TRIGGER_STEPS: [(&str, u8); 4] =
    [("Full", 255), ("75%", 190), ("50%", 128), ("25%", 64)];

const SENSITIVITY_STEPS: [(&str, f32); 4] =
    [("0.5x", 0.5), ("1.0x", 1.0), ("1.5x", 1.5), ("2.0x", 2.0)];

fn trigger_preset_desc(preset: TriggerPreset) -> gpui::SharedString {
    match preset {
        TriggerPreset::Off => crate::i18n::t("enum-trigger-desc-off"),
        TriggerPreset::Soft => crate::i18n::t("enum-trigger-desc-soft"),
        TriggerPreset::Rigid => crate::i18n::t("enum-trigger-desc-rigid"),
        TriggerPreset::Weapon => crate::i18n::t("enum-trigger-desc-weapon"),
        TriggerPreset::Bow => crate::i18n::t("enum-trigger-desc-bow"),
        TriggerPreset::Slope => crate::i18n::t("enum-trigger-desc-slope"),
        TriggerPreset::Pulse => crate::i18n::t("enum-trigger-desc-pulse"),
        TriggerPreset::Machine => crate::i18n::t("enum-trigger-desc-machine"),
        TriggerPreset::Galloping => crate::i18n::t("enum-trigger-desc-galloping"),
        TriggerPreset::Custom => crate::i18n::t("enum-trigger-desc-custom"),
    }
}

fn fmt_hms(secs: u32) -> String {
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    format!("{h:02}:{m:02}:{s:02}")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HotkeyRecordTarget {
    SingleKey(RemappableButton),
    MacroStep(RemappableButton),
}

/// Whether hotkeys are recorded from GPUI key-down events in the DSMaster window.
/// Windows polls the global key state instead (`poll_recorded_hotkey`), which also works
/// while another window is focused; Linux has no portable equivalent.
const KEY_EVENT_HOTKEY_RECORDING: bool = !cfg!(windows);

/// Whether closing the main window must explicitly quit the app. GPUI on Linux keeps the
/// event loop alive while any window exists (e.g. a toast popup), so a real close quits
/// explicitly; Windows keeps its existing behaviour.
#[cfg(not(target_os = "linux"))]
const QUIT_ON_MAIN_WINDOW_CLOSE: bool = !cfg!(windows);

const CONNECT_NOTIFY_BATTERY_WAIT: Duration = Duration::from_secs(3);
const LOW_BATTERY_AFTER_CONNECT_DELAY: Duration = Duration::from_secs(4);

#[derive(Debug, Clone, Copy)]
struct KnownSessionInfo {
    product_id: u16,
    transport: Transport,
    mac_address: [u8; 6],
    first_seen: Instant,
    connect_notified: bool,
    connect_notified_at: Option<Instant>,
}

fn format_connected_notification_body(
    transport: Transport,
    battery_percent: u8,
    battery_status: BatteryStatus,
) -> String {
    let tr = match transport {
        Transport::Usb => "USB",
        Transport::Bluetooth => "Bluetooth",
    };
    let pct = battery_percent.min(100);
    match battery_status {
        BatteryStatus::Discharging => crate::i18n::t_args_str(
            "notif-body-discharging",
            &[("transport", tr.into()), ("percent", pct.into())],
        ),
        BatteryStatus::Charging => crate::i18n::t_args_str(
            "notif-body-charging",
            &[("transport", tr.into()), ("percent", pct.into())],
        ),
        BatteryStatus::Full => {
            crate::i18n::t_args_str("notif-body-full", &[("transport", tr.into())])
        }
        BatteryStatus::TempOrVoltageError => {
            crate::i18n::t_args_str("notif-body-error", &[("transport", tr.into())])
        }
        BatteryStatus::Unknown => tr.to_owned(),
    }
}

/// Maximum controllers tracked inline in `UiVisibleDigest` without heap allocation.
const DIGEST_MAX_SIDEBAR: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SidebarEntryDigest {
    session_id: u64,
    active: bool,
    battery_percent: u8,
    battery_status: BatteryStatus,
    emulation: EmulationMode,
    transport: Transport,
}

impl SidebarEntryDigest {
    const EMPTY: Self = Self {
        session_id: 0,
        active: false,
        battery_percent: 0,
        battery_status: BatteryStatus::Unknown,
        emulation: EmulationMode::None,
        transport: Transport::Usb,
    };
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct StageDigest {
    session_id: u64,
    active: bool,
    left_stick: [u8; 2],
    right_stick: [u8; 2],
    raw_left_stick: [u8; 2],
    raw_right_stick: [u8; 2],
    l2_analog: u8,
    r2_analog: u8,
    dpad: DPad,
    buttons: DualSenseButtons,
    touch: [(bool, u16, u16); 2],
    active_lightbar_rgb: Option<[u8; 3]>,
    headphone_connected: bool,
    mic_connected: bool,
    mic_muted_hw: bool,
    #[cfg(target_os = "linux")]
    bt_mic_driver_conflict: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PageExtraDigest {
    None,
    QuickSettings {
        polling_hz_round: u16,
        interval_x10: u16,
        connected_secs: u32,
        rumble_max: u8,
        bt_streaming: bool,
    },
    Triggers {
        rumble_large: u8,
        rumble_small: u8,
    },
    Audio {
        bt_audio_streaming: bool,
        bt_haptics_streaming: bool,
        bt_mic_streaming: bool,
        bt_speaker_level: u8,
        bt_haptics_level: u8,
        bt_mic_level: u8,
        mic_meter_level: Option<u8>,
    },
    MotionRemap {
        /// Canonicalized unit quaternion quantized to 1/2048 (~0.03° resolution).
        orientation_q: [i16; 4],
        gyro_x10: [i32; 3],
        accel_x100: [i32; 3],
        buttons: DualSenseButtons,
        dpad: DPad,
    },
    DeviceInfo {
        polling_hz_round: u16,
        connected_secs: u32,
        idle_secs: u32,
        firmware_version: u32,
        hardware_version: u32,
        mac_address: [u8; 6],
        headphone_connected: bool,
        mic_connected: bool,
        mic_muted_hw: bool,
    },
}

/// Digest of the pinned bottom status bar's live fields (visible on every page).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct StatusBarDigest {
    active: bool,
    product_id: u16,
    transport: Transport,
    battery_percent: u8,
    battery_status: BatteryStatus,
    polling_hz_round: u16,
    connected_secs: u32,
    audio_route: u8,
}

/// Zero-allocation digest of all live telemetry fields visibly rendered on the current page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct UiVisibleDigest {
    page: ActivePage,
    selected_idx: usize,
    show_raw_sticks: bool,
    sidebar_count: usize,
    sidebar: [SidebarEntryDigest; DIGEST_MAX_SIDEBAR],
    status_bar: Option<StatusBarDigest>,
    stage: Option<StageDigest>,
    extra: PageExtraDigest,
}

fn quantize_orientation(q: [f32; 4]) -> [i16; 4] {
    let norm = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
    let (w, x, y, z) = if norm > 1e-6 {
        let inv = 1.0 / norm;
        (q[0] * inv, q[1] * inv, q[2] * inv, q[3] * inv)
    } else {
        (1.0, 0.0, 0.0, 0.0)
    };
    // Canonicalize sign (`q` and `-q` represent the exact same 3D rotation).
    let sign = if w < 0.0
        || (w == 0.0 && (x < 0.0 || (x == 0.0 && (y < 0.0 || (y == 0.0 && z < 0.0)))))
    {
        -1.0
    } else {
        1.0
    };
    let quant = |v: f32| (v * sign * 2048.0).round().clamp(-2048.0, 2048.0) as i16;
    [quant(w), quant(x), quant(y), quant(z)]
}

fn build_visible_digest(
    page: ActivePage,
    selected_idx: usize,
    show_raw_sticks: bool,
    snapshots: &[TelemetrySnapshot],
    mic_meter_level: Option<u8>,
) -> UiVisibleDigest {
    let mut sidebar = [SidebarEntryDigest::EMPTY; DIGEST_MAX_SIDEBAR];
    for (slot, snap) in sidebar.iter_mut().zip(snapshots.iter()) {
        *slot = SidebarEntryDigest {
            session_id: snap.session_id,
            active: snap.active,
            battery_percent: snap.battery_percent,
            battery_status: snap.battery_status,
            emulation: snap.emulation,
            transport: snap.transport,
        };
    }

    let sel = snapshots
        .get(selected_idx)
        .or_else(|| snapshots.first());

    let stage = if page.shows_controller_stage() {
        sel.map(|s| StageDigest {
            session_id: s.session_id,
            active: s.active,
            left_stick: s.left_stick,
            right_stick: s.right_stick,
            raw_left_stick: s.raw_left_stick,
            raw_right_stick: s.raw_right_stick,
            l2_analog: s.l2_analog,
            r2_analog: s.r2_analog,
            dpad: s.dpad,
            buttons: s.buttons,
            touch: [
                (s.touch[0].active, s.touch[0].x, s.touch[0].y),
                (s.touch[1].active, s.touch[1].x, s.touch[1].y),
            ],
            active_lightbar_rgb: s.active_lightbar_rgb,
            headphone_connected: s.headphone_connected,
            mic_connected: s.mic_connected,
            mic_muted_hw: s.mic_muted_hw,
            #[cfg(target_os = "linux")]
            bt_mic_driver_conflict: s.bt_mic_driver_conflict,
        })
    } else {
        None
    };

    let extra = match (page, sel) {
        (ActivePage::QuickSettings, Some(s)) => {
            let hz_round = s.polling_hz.max(0.0).round().min(u16::MAX as f32) as u16;
            let interval_x10 = if s.polling_hz > 0.5 {
                ((1000.0 / s.polling_hz) * 10.0)
                    .round()
                    .clamp(0.0, u16::MAX as f32) as u16
            } else {
                0
            };
            PageExtraDigest::QuickSettings {
                polling_hz_round: hz_round,
                interval_x10,
                connected_secs: s.connected_secs,
                rumble_max: s.rumble_large.max(s.rumble_small),
                bt_streaming: s.bt_audio_streaming || s.bt_haptics_streaming,
            }
        }
        (ActivePage::Triggers, Some(s)) => PageExtraDigest::Triggers {
            rumble_large: s.rumble_large,
            rumble_small: s.rumble_small,
        },
        (ActivePage::Audio, Some(s)) => PageExtraDigest::Audio {
            bt_audio_streaming: s.bt_audio_streaming,
            bt_haptics_streaming: s.bt_haptics_streaming,
            bt_mic_streaming: s.bt_mic_streaming,
            bt_speaker_level: s.bt_speaker_level,
            bt_haptics_level: s.bt_haptics_level,
            bt_mic_level: s.bt_mic_level,
            mic_meter_level,
        },
        (ActivePage::MotionRemap, Some(s)) => PageExtraDigest::MotionRemap {
            orientation_q: quantize_orientation(s.orientation),
            gyro_x10: s.gyro_dps.map(|v| (v * 10.0).round() as i32),
            accel_x100: s.accel_g.map(|v| (v * 100.0).round() as i32),
            buttons: s.buttons,
            dpad: s.dpad,
        },
        (ActivePage::DeviceInfo, Some(s)) => PageExtraDigest::DeviceInfo {
            polling_hz_round: s.polling_hz.max(0.0).round().min(u16::MAX as f32) as u16,
            connected_secs: s.connected_secs,
            idle_secs: s.idle_secs,
            firmware_version: s.firmware_version,
            hardware_version: s.hardware_version,
            mac_address: s.mac_address,
            headphone_connected: s.headphone_connected,
            mic_connected: s.mic_connected,
            mic_muted_hw: s.mic_muted_hw,
        },
        _ => PageExtraDigest::None,
    };

    let status_bar = sel.map(|s| {
        let audio_route = if s.bt_audio_streaming {
            3
        } else if s.bt_haptics_streaming {
            2
        } else if s.headphone_connected {
            1
        } else {
            0
        };
        StatusBarDigest {
            active: s.active,
            product_id: s.product_id,
            transport: s.transport,
            battery_percent: s.battery_percent,
            battery_status: s.battery_status,
            polling_hz_round: s.polling_hz.max(0.0).round().min(u16::MAX as f32) as u16,
            connected_secs: s.connected_secs,
            audio_route,
        }
    });

    UiVisibleDigest {
        page,
        selected_idx,
        show_raw_sticks,
        sidebar_count: snapshots.len(),
        sidebar,
        status_bar,
        stage,
        extra,
    }
}

/// Maximum duration an inactive Wayland window holds the 3D gyro renderer before releasing it.
#[cfg(target_os = "linux")]
const WAYLAND_INACTIVE_RELEASE_AFTER: Duration = Duration::from_secs(5);

fn current_tray_battery_for(
    snapshots: &[TelemetrySnapshot],
    selected_idx: usize,
) -> Option<(u8, bool)> {
    let snap = snapshots.get(selected_idx).or_else(|| snapshots.first())?;
    if snap.battery_status == BatteryStatus::Unknown {
        return None;
    }
    Some((
        snap.battery_percent,
        snap.battery_status == BatteryStatus::Charging,
    ))
}

fn tray_battery_digest(snapshots: &[TelemetrySnapshot]) -> Vec<(u64, Option<u8>, bool)> {
    snapshots
        .iter()
        .filter(|s| s.active)
        .map(|s| {
            let pct = (s.battery_status != BatteryStatus::Unknown).then_some(s.battery_percent);
            (s.session_id, pct, s.battery_status == BatteryStatus::Charging)
        })
        .collect()
}

fn active_toast_led_rgb_for(
    config: &AppConfig,
    edit_mac: [u8; 6],
    snap: Option<&TelemetrySnapshot>,
) -> [u8; 3] {
    if let Some(rgb) = snap.and_then(|s| s.active_lightbar_rgb) {
        return rgb;
    }
    let prof = config.settings_for(edit_mac);
    if prof.override_lightbar {
        return prof.lightbar_rgb;
    }
    [31, 92, 255]
}

fn build_tray_state_from(
    engine: Option<&Engine>,
    config: &AppConfig,
    snapshots: &[TelemetrySnapshot],
    selected_idx: usize,
    hidhide_available: bool,
    window_visible: bool,
) -> TrayState {
    let cloak_enabled = engine
        .map(Engine::is_cloak_enabled)
        .unwrap_or(config.cloak_physical);
    let (battery_percent, battery_charging) =
        match current_tray_battery_for(snapshots, selected_idx) {
            Some((pct, chg)) => (Some(pct), chg),
            None => (None, false),
        };
    let edit_mac = snapshots
        .get(selected_idx)
        .map(|s| s.mac_address)
        .unwrap_or([0; 6]);
    let connected_count = snapshots.iter().filter(|s| s.active).count();
    TrayState {
        window_visible,
        emulation: config.settings_for(edit_mac).emulation,
        cloak_enabled,
        hidhide_available,
        connected_count,
        battery_percent,
        battery_charging,
        separate_battery_icon: config.separate_battery_tray_icon,
        locale: crate::i18n::current_locale(),
    }
}

fn set_controller_profile_on(
    config: &mut AppConfig,
    snapshots: &[TelemetrySnapshot],
    mac: [u8; 6],
    name: Option<String>,
) {
    let key = mac_key(mac);
    let connected = snapshots.iter().filter(|s| s.active).count();
    match name {
        None => {
            config.controller_profiles.remove(&key);
        }
        Some(name)
            if mac == [0; 6] || (connected <= 1 && config.pinned_profile(mac).is_none()) =>
        {
            config.active_profile = name;
        }
        Some(name) => {
            config.controller_profiles.insert(key, name);
        }
    }
}

fn active_lightbar_accent_rgb_for(config: &AppConfig, edit_mac: [u8; 6]) -> Option<[u8; 3]> {
    let prof = config.settings_for(edit_mac);
    if prof.override_lightbar && prof.lightbar_mode.uses_custom_color() {
        Some(prof.lightbar_rgb)
    } else {
        None
    }
}

fn check_notifications_for(
    config: &AppConfig,
    snapshots: &[TelemetrySnapshot],
    edit_mac: [u8; 6],
    known_sessions: &mut HashMap<u64, KnownSessionInfo>,
    low_battery_notified: &mut HashSet<u64>,
    tray: Option<&SystemTray>,
    palette: ToastPalette,
) {
    let mut current: HashMap<u64, TelemetrySnapshot> = HashMap::new();
    for &snap in snapshots {
        if snap.session_id != 0 && snap.active {
            current.insert(snap.session_id, snap);
        }
    }

    let now = Instant::now();
    let notify_all = config.notifications_enabled;
    let notify_conn = notify_all && config.notify_connect_disconnect;
    let notify_low = notify_all && config.notify_low_battery;
    let use_custom_popup = config.custom_popup_notifications;
    let appearance = config.controller_appearance;
    let play_sound = config.popup_sound_enabled;
    let sound_volume_percent = config.popup_volume_percent.min(100);
    let scale_percent = config.popup_scale_percent.clamp(50, 200);

    let mut pending_popups: Vec<ToastPayload> = Vec::new();

    // Detect newly connected controllers. Wait briefly for the first battery
    // reading from the HID input loop before firing the connect notification.
    for (&sid, snap) in &current {
        let info = known_sessions.entry(sid).or_insert(KnownSessionInfo {
            product_id: snap.product_id,
            transport: snap.transport,
            mac_address: snap.mac_address,
            first_seen: now,
            connect_notified: !notify_conn,
            connect_notified_at: None,
        });
        if snap.mac_address != [0; 6] {
            info.mac_address = snap.mac_address;
        }
        if !info.connect_notified {
            if !notify_conn {
                info.connect_notified = true;
            } else if snap.battery_status != BatteryStatus::Unknown
                || now.saturating_duration_since(info.first_seen) >= CONNECT_NOTIFY_BATTERY_WAIT
            {
                info.connect_notified = true;
                if use_custom_popup {
                    info.connect_notified_at = Some(now);
                    let batt_pct = if snap.battery_status == BatteryStatus::Unknown {
                        None
                    } else {
                        Some(snap.battery_percent)
                    };
                    pending_popups.push(ToastPayload {
                        product_id: snap.product_id,
                        appearance,
                        kind: ToastKind::Connected,
                        transport: snap.transport,
                        battery_percent: batt_pct,
                        battery_status: snap.battery_status,
                        led_rgb: active_toast_led_rgb_for(config, edit_mac, Some(snap)),
                        play_sound,
                        sound_volume_percent,
                        scale_percent,
                        palette,
                    });
                } else if let Some(tray) = tray {
                    let model = crate::protocol::constants::model_name(snap.product_id);
                    let body = format_connected_notification_body(
                        snap.transport,
                        snap.battery_percent,
                        snap.battery_status,
                    );
                    tray.show_notification(
                        crate::i18n::t_args_str("toast-connected", &[("model", model.into())]),
                        body,
                        false,
                    );
                }
            }
        }
    }

    // Detect disconnected controllers.
    let removed: Vec<(u64, KnownSessionInfo)> = known_sessions
        .iter()
        .filter(|(sid, _)| !current.contains_key(sid))
        .map(|(&sid, &info)| (sid, info))
        .collect();
    for (sid, info) in removed {
        known_sessions.remove(&sid);
        low_battery_notified.remove(&sid);
        let handed_off = info.mac_address != [0; 6]
            && current.values().any(|s| s.mac_address == info.mac_address);
        if notify_conn && info.connect_notified && !handed_off {
            if use_custom_popup {
                pending_popups.push(ToastPayload {
                    product_id: info.product_id,
                    appearance,
                    kind: ToastKind::Disconnected,
                    transport: info.transport,
                    battery_percent: None,
                    battery_status: BatteryStatus::Unknown,
                    led_rgb: active_toast_led_rgb_for(config, edit_mac, None),
                    play_sound,
                    sound_volume_percent,
                    scale_percent,
                    palette,
                });
            } else if let Some(tray) = tray {
                let model = crate::protocol::constants::model_name(info.product_id);
                let tr = match info.transport {
                    Transport::Usb => "USB",
                    Transport::Bluetooth => "Bluetooth",
                };
                tray.show_notification(
                    crate::i18n::t_args_str("toast-disconnected", &[("model", model.into())]),
                    tr,
                    false,
                );
            }
        }
    }

    // Detect low battery transitions with 5% hysteresis.
    let threshold = config.active_settings().low_battery_threshold.clamp(5, 50);
    for (&sid, snap) in &current {
        let is_low = snap.battery_status == BatteryStatus::Discharging
            && snap.battery_percent > 0
            && snap.battery_percent <= threshold;
        let recovered = snap.battery_status != BatteryStatus::Discharging
            || snap.battery_percent > threshold.saturating_add(5);
        if recovered {
            low_battery_notified.remove(&sid);
        } else if is_low && !low_battery_notified.contains(&sid) {
            if use_custom_popup
                && known_sessions
                    .get(&sid)
                    .and_then(|info| info.connect_notified_at)
                    .is_some_and(|t| {
                        now.saturating_duration_since(t) < LOW_BATTERY_AFTER_CONNECT_DELAY
                    })
            {
                continue;
            }
            low_battery_notified.insert(sid);
            if notify_low {
                if use_custom_popup {
                    pending_popups.push(ToastPayload {
                        product_id: snap.product_id,
                        appearance,
                        kind: ToastKind::LowBattery,
                        transport: snap.transport,
                        battery_percent: Some(snap.battery_percent),
                        battery_status: snap.battery_status,
                        led_rgb: [239, 68, 68],
                        play_sound,
                        sound_volume_percent,
                        scale_percent,
                        palette,
                    });
                } else if let Some(tray) = tray {
                    let model = crate::protocol::constants::model_name(snap.product_id);
                    tray.show_notification(
                        crate::i18n::t_args_str(
                            "notif-low-battery-title",
                            &[
                                ("model", model.into()),
                                ("percent", snap.battery_percent.into()),
                            ],
                        ),
                        crate::i18n::t_str("notif-low-battery-body"),
                        true,
                    );
                }
            }
        }
    }

    for payload in pending_popups {
        show_toast_popup(payload);
    }
}

/// Persistent application state held while the main window is closed to the system tray
/// (used on Linux for true close-to-tray and silent start-minimized, and to carry state
/// into [`DsMasterView`] whenever a window opens).
struct BackgroundStash {
    engine: Option<Engine>,
    engine_error: Option<String>,
    vigem_available: bool,
    hidhide_available: bool,
    vds_available: bool,
    config: AppConfig,
    tray_tx: crossbeam_channel::Sender<TrayAction>,
    tray: Option<SystemTray>,
    last_topology_version: u64,
    handles: Vec<Arc<SeqLock<TelemetrySnapshot>>>,
    selected_idx: usize,
    snapshots: Vec<TelemetrySnapshot>,
    known_sessions: HashMap<u64, KnownSessionInfo>,
    low_battery_notified: HashSet<u64>,
    last_tray_digest: Vec<(u64, Option<u8>, bool)>,
    page: ActivePage,
    startup_update_checked: bool,
    available_update: Option<ReleaseInfo>,
    update_banner_dismissed: bool,
    setup_banner_note: Option<String>,
    dsx_import_offer: Option<std::path::PathBuf>,
}

impl BackgroundStash {
    fn new(
        engine: Result<Engine, String>,
        vigem_available: bool,
        hidhide_available: bool,
        vds_available: bool,
        config: AppConfig,
        tray_tx: crossbeam_channel::Sender<TrayAction>,
    ) -> Self {
        let (engine, engine_error) = match engine {
            Ok(e) => (Some(e), None),
            Err(err) => (None, Some(err)),
        };
        let mut stash = Self {
            engine,
            engine_error,
            vigem_available,
            hidhide_available,
            vds_available,
            config,
            tray_tx,
            tray: None,
            last_topology_version: 0,
            handles: Vec::new(),
            selected_idx: 0,
            snapshots: Vec::new(),
            known_sessions: HashMap::new(),
            low_battery_notified: HashSet::new(),
            last_tray_digest: Vec::new(),
            page: ActivePage::QuickSettings,
            startup_update_checked: false,
            available_update: None,
            update_banner_dismissed: false,
            setup_banner_note: None,
            dsx_import_offer: config_path()
                .is_some_and(|p| !p.exists())
                .then(crate::engine::dsx_import::find_savefile)
                .flatten(),
        };
        stash.sync_from_engine();
        stash.read_snapshots();
        stash.seed_known_sessions();
        stash.last_tray_digest = tray_battery_digest(&stash.snapshots);
        stash
    }

    fn edit_mac(&self) -> [u8; 6] {
        self.snapshots
            .get(self.selected_idx)
            .map(|s| s.mac_address)
            .unwrap_or([0; 6])
    }

    fn sync_from_engine(&mut self) -> bool {
        let Some(engine) = &self.engine else {
            return false;
        };
        let ver = engine.topology_version();
        if ver == self.last_topology_version {
            return false;
        }
        self.last_topology_version = ver;
        self.handles = engine.telemetry_handles();
        if self.selected_idx >= self.handles.len() {
            self.selected_idx = 0;
        }
        let engine_prof = engine.active_profile_name();
        if self.config.active_profile != engine_prof {
            self.config.active_profile = engine_prof;
        }
        true
    }

    fn read_snapshots(&mut self) {
        self.snapshots.clear();
        for handle in &self.handles {
            self.snapshots.push(handle.read());
        }
    }

    fn seed_known_sessions(&mut self) {
        self.known_sessions.clear();
        let now = Instant::now();
        for snap in &self.snapshots {
            if snap.session_id != 0 {
                self.known_sessions.insert(
                    snap.session_id,
                    KnownSessionInfo {
                        product_id: snap.product_id,
                        transport: snap.transport,
                        mac_address: snap.mac_address,
                        first_seen: now,
                        connect_notified: true,
                        connect_notified_at: None,
                    },
                );
            }
        }
    }

    fn sync_tray_state(&mut self, window_visible: bool) {
        let state = build_tray_state_from(
            self.engine.as_ref(),
            &self.config,
            &self.snapshots,
            self.selected_idx,
            self.hidhide_available,
            window_visible,
        );
        if let Some(tray) = &self.tray {
            tray.update_state(state);
        } else {
            self.tray = SystemTray::start(self.tray_tx.clone(), state);
        }
    }

    fn tick(&mut self) {
        let mut eng_changed = self.sync_from_engine();
        if eng_changed || !self.handles.is_empty() {
            self.read_snapshots();
            if self.snapshots.iter().any(|s| !s.active) {
                if let Some(engine) = &self.engine {
                    self.handles = engine.telemetry_handles();
                    if self.selected_idx >= self.handles.len() {
                        self.selected_idx = 0;
                    }
                    self.read_snapshots();
                    eng_changed = true;
                }
            }
        }
        let edit_mac = self.edit_mac();
        let is_dark = self.config.theme_mode != ThemeMode::Light;
        let bg_theme = Theme::preview(
            is_dark,
            self.config.theme_palette,
            self.config.theme_accent,
            active_lightbar_accent_rgb_for(&self.config, edit_mac),
        );
        check_notifications_for(
            &self.config,
            &self.snapshots,
            edit_mac,
            &mut self.known_sessions,
            &mut self.low_battery_notified,
            self.tray.as_ref(),
            ToastPalette::from_theme(&bg_theme),
        );
        let cur_digest = tray_battery_digest(&self.snapshots);
        if eng_changed || cur_digest != self.last_tray_digest {
            self.last_tray_digest = cur_digest;
            self.sync_tray_state(false);
        }
    }

    fn handle_background_tray_action(&mut self, action: TrayAction) {
        match action {
            TrayAction::SetEmulation(mode) => {
                let mac = self.edit_mac();
                self.config.settings_mut_for(mac).emulation = mode;
                if let Some(engine) = &self.engine {
                    engine.apply_config(&self.config);
                }
                let _ = save_config(&self.config);
                self.sync_tray_state(false);
            }
            TrayAction::SetControllerProfile { mac, profile } => {
                set_controller_profile_on(&mut self.config, &self.snapshots, mac, profile);
                if let Some(engine) = &self.engine {
                    engine.apply_config(&self.config);
                }
                let _ = save_config(&self.config);
                self.sync_tray_state(false);
            }
            TrayAction::DisconnectBluetooth(mac) => {
                if let Some(engine) = &self.engine {
                    let _ = engine.disconnect_bluetooth_mac(mac);
                }
            }
            TrayAction::ShowWindow
            | TrayAction::ToggleVisibility
            | TrayAction::Quit
            | TrayAction::OpenFlyout { .. } => {}
        }
    }

    fn shutdown_all(&mut self) {
        self.tray = None;
        if let Some(mut engine) = self.engine.take() {
            engine.shutdown();
        }
        #[cfg(target_os = "linux")]
        crate::emu::audio_device::wait_for_teardown(Duration::from_secs(3));
    }
}

impl Drop for BackgroundStash {
    fn drop(&mut self) {
        if self.engine.is_some() || self.tray.is_some() {
            self.shutdown_all();
        }
    }
}

pub(super) struct FlyoutSnapshot {
    pub controllers: Vec<TelemetrySnapshot>,
    pub emulation: EmulationMode,
    pub profiles: Vec<String>,
    pub active_profile: String,
    pub pinned_profiles: HashMap<[u8; 6], String>,
    pub tx: crossbeam_channel::Sender<TrayAction>,
    pub main: Option<gpui::WeakEntity<DsMasterView>>,
}

impl FlyoutSnapshot {
    pub fn profile_for(&self, mac: [u8; 6]) -> (&str, bool) {
        if mac != [0; 6]
            && let Some(pinned) = self.pinned_profiles.get(&mac)
        {
            return (pinned.as_str(), true);
        }
        (self.active_profile.as_str(), false)
    }
}

fn flyout_snapshot_from(
    config: &AppConfig,
    handles: &[Arc<SeqLock<TelemetrySnapshot>>],
    selected_idx: usize,
    tx: crossbeam_channel::Sender<TrayAction>,
    main: Option<gpui::WeakEntity<DsMasterView>>,
) -> FlyoutSnapshot {
    let controllers: Vec<TelemetrySnapshot> = handles
        .iter()
        .map(|h| h.read())
        .filter(|s| s.active)
        .collect();
    let edit_mac = controllers
        .get(selected_idx)
        .or_else(|| controllers.first())
        .map(|s| s.mac_address)
        .unwrap_or([0; 6]);
    let mut pinned_profiles = HashMap::new();
    for c in &controllers {
        if let Some(p) = config.pinned_profile(c.mac_address) {
            pinned_profiles.insert(c.mac_address, p.to_owned());
        }
    }
    FlyoutSnapshot {
        controllers,
        emulation: config.settings_for(edit_mac).emulation,
        profiles: config.profiles.iter().map(|p| p.name.clone()).collect(),
        active_profile: config.active_profile.clone(),
        pinned_profiles,
        tx,
        main,
    }
}

pub(super) fn flyout_snapshot(cx: &App) -> Option<FlyoutSnapshot> {
    let host = cx.try_global::<AppTrayHost>()?;
    if let Some(win) = host.main_window {
        let main_weak = win.entity(cx).ok().map(|e| e.downgrade());
        if let Ok(snap) = win.read_with(cx, |view, _| {
            flyout_snapshot_from(
                &view.config,
                &view.handles,
                view.selected_idx,
                view.tray_tx.clone(),
                main_weak,
            )
        }) {
            return Some(snap);
        }
    }
    let stash = host.stash.as_ref()?;
    Some(flyout_snapshot_from(
        &stash.config,
        &stash.handles,
        stash.selected_idx,
        stash.tray_tx.clone(),
        None,
    ))
}

struct AppTrayHost {
    #[cfg(target_os = "linux")]
    tray_tx: crossbeam_channel::Sender<TrayAction>,
    main_window: Option<WindowHandle<DsMasterView>>,
    flyout_window: Option<WindowHandle<tray_flyout::TrayFlyout>>,
    stash: Option<BackgroundStash>,
    _tray_task: Task<()>,
    _bg_watch_task: Task<()>,
    flyout_closed_at: Rc<Cell<Option<Instant>>>,
}

impl Global for AppTrayHost {}

fn spawn_bg_watch_task(cx: &App) -> Task<()> {
    cx.spawn(async move |cx: &mut AsyncApp| loop {
        cx.background_executor()
            .timer(Duration::from_millis(250))
            .await;
        let keep_running = cx
            .update(|cx| {
                if !cx.has_global::<AppTrayHost>() {
                    return false;
                }
                let host = cx.global_mut::<AppTrayHost>();
                if let Some(stash) = host.stash.as_mut() {
                    stash.tick();
                    true
                } else {
                    false
                }
            })
            .unwrap_or(false);
        if !keep_running {
            break;
        }
    })
}

fn open_main_window(stash: BackgroundStash, show: bool, cx: &mut App) {
    let options = crate::main_window_options(show, cx);
    let work_in_background = stash.config.work_in_background;
    let Ok(handle) = cx.open_window(options, move |window, cx| {
        let raw_hwnd = crate::native_window_id(window, cx);
        crate::tray::apply_window_icon(raw_hwnd);
        let window_ctl = WindowControlState {
            raw_hwnd,
            work_in_background: Arc::new(AtomicBool::new(work_in_background)),
            window_hidden: Arc::new(AtomicBool::new(!show)),
            force_quit: Arc::new(AtomicBool::new(false)),
        };
        let view = cx.new(|cx| DsMasterView::from_stash(stash, window_ctl, window, cx));
        let view_for_close = view.clone();
        window.on_window_should_close(cx, move |window, cx| {
            view_for_close.update(cx, |v, cx| v.handle_close_request(window, cx))
        });
        if !show && cfg!(target_os = "macos") {
            let view_for_hide = view.clone();
            window.on_next_frame(move |window, cx| {
                view_for_hide.update(cx, |v, cx| {
                    if v.window_ctl.window_hidden.load(Ordering::Acquire) {
                        v.hide_to_tray(window, cx);
                    }
                });
            });
        }
        view
    }) else {
        return;
    };
    cx.global_mut::<AppTrayHost>().main_window = Some(handle);
    if show {
        let _ = handle.update(cx, |_, window, _| {
            window.activate_window();
        });
    }
}

fn dispatch_tray_action(action: TrayAction, cx: &mut App) {
    if let TrayAction::OpenFlyout { x, y } = action {
        let (existing_flyout, closed_at) = {
            let Some(host) = cx.try_global::<AppTrayHost>() else {
                return;
            };
            (host.flyout_window, Rc::clone(&host.flyout_closed_at))
        };
        if let Some(fw) = existing_flyout {
            let closed = fw
                .update(cx, |_, window, _| {
                    window.remove_window();
                })
                .is_ok();
            if cx.has_global::<AppTrayHost>() {
                cx.global_mut::<AppTrayHost>().flyout_window = None;
            }
            if closed {
                closed_at.set(Some(Instant::now()));
                return;
            }
        }
        let controllers = flyout_snapshot(cx)
            .map(|s| s.controllers.len())
            .unwrap_or(0);
        tray_flyout::toggle((x, y), controllers, &closed_at, cx);
        return;
    }

    let win = cx
        .try_global::<AppTrayHost>()
        .and_then(|host| host.main_window);
    if let Some(win) = win {
        let delivered = win.update(cx, |view, window, cx| {
            view.handle_tray_action(action.clone(), window, cx);
        });
        if delivered.is_ok() {
            return;
        }
        if cx.has_global::<AppTrayHost>() {
            cx.global_mut::<AppTrayHost>().main_window = None;
        }
    }

    match action {
        TrayAction::ShowWindow | TrayAction::ToggleVisibility => {
            let stash = if cx.has_global::<AppTrayHost>() {
                let host = cx.global_mut::<AppTrayHost>();
                host._bg_watch_task = Task::ready(());
                host.stash.take()
            } else {
                None
            };
            if let Some(stash) = stash {
                open_main_window(stash, true, cx);
            }
        }
        TrayAction::Quit => {
            let stash = if cx.has_global::<AppTrayHost>() {
                let host = cx.global_mut::<AppTrayHost>();
                host._bg_watch_task = Task::ready(());
                #[cfg(target_os = "linux")]
                crate::tray::unregister_action_sender(&host.tray_tx);
                host.stash.take()
            } else {
                None
            };
            if let Some(mut stash) = stash {
                stash.shutdown_all();
            }
            cx.quit();
        }
        other => {
            if cx.has_global::<AppTrayHost>() {
                if let Some(stash) = cx.global_mut::<AppTrayHost>().stash.as_mut() {
                    stash.handle_background_tray_action(other);
                }
            }
        }
    }
}

/// Restores the main window when the user clicks DSMaster's Dock icon on macOS.
#[cfg(target_os = "macos")]
pub fn handle_macos_reopen(cx: &mut App) {
    dispatch_tray_action(TrayAction::ShowWindow, cx);
}

/// Application entry point invoked inside GPUI's `Application::run`.
#[allow(clippy::too_many_arguments)]
pub fn start_app(
    engine_res: Result<Engine, String>,
    vigem_available: bool,
    hidhide_available: bool,
    vds_available: bool,
    initial_config: AppConfig,
    start_hidden: bool,
    cx: &mut App,
) {
    cx.set_global(Theme::resolve(
        initial_config.theme_mode,
        initial_config.theme_palette,
        initial_config.theme_accent,
        active_lightbar_accent_rgb_for(&initial_config, [0; 6]),
        cx.window_appearance(),
    ));

    let (tray_tx, tray_rx) = crossbeam_channel::bounded::<TrayAction>(32);
    #[cfg(target_os = "linux")]
    crate::tray::register_action_sender(&tray_tx);

    let mut stash = BackgroundStash::new(
        engine_res,
        vigem_available,
        hidhide_available,
        vds_available,
        initial_config,
        tray_tx.clone(),
    );

    // On Linux, start the tray first so `tray_host_available()` can check whether a tray host
    // actually exists before deciding to start headlessly without creating any window.
    let linux_start_hidden = if cfg!(target_os = "linux") && start_hidden {
        stash.sync_tray_state(false);
        native_window::tray_host_available()
    } else {
        false
    };

    let tray_task = cx.spawn(async move |cx: &mut AsyncApp| loop {
        let rx_clone = tray_rx.clone();
        let maybe_action = cx
            .background_executor()
            .spawn(async move { rx_clone.recv().ok() })
            .await;
        let Some(action) = maybe_action else {
            break;
        };
        let res = cx.update(|cx| dispatch_tray_action(action, cx));
        if res.is_err() {
            break;
        }
    });

    let bg_watch_task = if linux_start_hidden {
        spawn_bg_watch_task(cx)
    } else {
        Task::ready(())
    };

    let (host_stash, open_stash) = if linux_start_hidden {
        (Some(stash), None)
    } else {
        (None, Some(stash))
    };

    cx.set_global(AppTrayHost {
        #[cfg(target_os = "linux")]
        tray_tx,
        main_window: None,
        flyout_window: None,
        stash: host_stash,
        _tray_task: tray_task,
        _bg_watch_task: bg_watch_task,
        flyout_closed_at: Rc::default(),
    });

    if let Some(stash) = open_stash {
        let show = if cfg!(target_os = "linux") {
            true
        } else {
            !start_hidden
        };
        open_main_window(stash, show, cx);
    }
}

pub struct DsMasterView {
    engine: Option<Engine>,
    engine_error: Option<String>,
    status_notice: Option<String>,
    status_notice_expires_at: Option<Instant>,
    status_notice_is_error: bool,
    low_battery_toast_dismissed: Option<u64>,
    vigem_available: bool,
    hidhide_available: bool,
    vds_available: bool,
    driver_install: Option<DriverInstallJob>,
    last_install_phase: Option<DriverInstallPhase>,
    update_check: Option<UpdateCheckJob>,
    update_check_manual: bool,
    available_update: Option<ReleaseInfo>,
    update_banner_dismissed: bool,
    update_install: Option<UpdateInstallJob>,
    last_update_phase: Option<UpdateInstallPhase>,
    update_status_text: Option<String>,
    /// Outcome of the last permission setup that did not fully succeed, shown on the
    /// first-run setup banner (Linux).
    setup_banner_note: Option<String>,
    /// First run with DSX installed: its save folder, while the import offer is open.
    dsx_import_offer: Option<std::path::PathBuf>,
    /// Captures the selected controller's microphone while the Audio page is visible.
    #[cfg(target_os = "linux")]
    mic_meter: Option<crate::engine::mic_meter::MicMeter>,
    config: AppConfig,
    page: ActivePage,
    /// Page the last frame showed; differs from `page` right after a page switch.
    shown_page: ActivePage,
    /// Stage kind the last frame showed (tracks Motion & Remap sub-tab stage hide/reveal too).
    shown_stage_kind: StageKind,
    /// Outgoing `(page, stage_kind)` and timestamp while a transition animates.
    page_transition: Option<(ActivePage, StageKind, Instant)>,
    /// Monotonic counter incremented on page changes to key staggered card entrances.
    page_enter_gen: usize,
    show_raw_sticks: bool,
    selected_remap_src: Option<RemappableButton>,
    /// Profile shown on the Profiles page (`None`: the active one).
    profile_view: Option<String>,
    /// Open game picker on the Profiles page.
    game_picker: Option<profiles_page::GamePicker>,
    /// Profile whose Delete was clicked once and now asks to confirm.
    confirm_delete: Option<String>,
    settings_tab: SettingsTab,
    motion_tab: MotionRemapTab,
    /// App icons by executable name (`None`: no icon available).
    app_icons: RefCell<HashMap<String, Option<Arc<RenderImage>>>>,
    recording_hotkey: Option<HotkeyRecordTarget>,
    macro_step_delay_ms: u16,
    last_topology_version: u64,
    handles: Vec<Arc<SeqLock<TelemetrySnapshot>>>,
    selected_idx: usize,
    snapshots: Vec<TelemetrySnapshot>,
    known_sessions: HashMap<u64, KnownSessionInfo>,
    low_battery_notified: HashSet<u64>,
    last_tray_digest: Vec<(u64, Option<u8>, bool)>,
    window_active: bool,
    inactive_since: Option<Instant>,
    released_while_inactive: bool,
    stashed_to_tray: bool,
    startup_update_checked: bool,
    last_rendered_digest: Option<UiVisibleDigest>,
    window_ctl: WindowControlState,
    run_at_startup: bool,
    tray_tx: crossbeam_channel::Sender<TrayAction>,
    tray: Option<SystemTray>,
    active_slider: Option<(ActiveSlider, f32, f32)>,
    slider_bounds: Rc<RefCell<[Bounds<Pixels>; SLIDER_SLOTS]>>,
    active_sv_pad: Option<(f32, f32, f32, f32)>,
    sv_pad_bounds: Rc<RefCell<Bounds<Pixels>>>,
    capturing_turbo_button: Option<u16>,
    picker_hsv: (f32, f32, f32),
    main_scroll: ScrollHandle,
    /// Root focus target; key-down events reach the hotkey recorder through it on platforms
    /// without global key-state polling (see [`KEY_EVENT_HOTKEY_RECORDING`]).
    focus_handle: FocusHandle,
    /// Left button went down on the custom titlebar; the next drag starts a compositor move
    /// (client-side decorations only).
    titlebar_move_pending: bool,
    _window_activation_sub: Subscription,
    _window_appearance_sub: Subscription,
    _watch_task: Task<()>,
    _startup_update_task: Task<()>,
}

impl DsMasterView {
    fn from_stash(
        mut stash: BackgroundStash,
        window_ctl: WindowControlState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let engine = stash.engine.take();
        let engine_error = stash.engine_error.take();
        let vigem_available = stash.vigem_available;
        let hidhide_available = stash.hidhide_available;
        let vds_available = stash.vds_available;
        let config = std::mem::take(&mut stash.config);
        let tray_tx = stash.tray_tx.clone();
        let tray = stash.tray.take();
        let last_topology_version = stash.last_topology_version;
        let handles = std::mem::take(&mut stash.handles);
        let selected_idx = stash.selected_idx;
        let snapshots = std::mem::take(&mut stash.snapshots);
        let known_sessions = std::mem::take(&mut stash.known_sessions);
        let low_battery_notified = std::mem::take(&mut stash.low_battery_notified);
        let last_tray_digest = std::mem::take(&mut stash.last_tray_digest);
        let page = stash.page;
        let startup_update_checked = stash.startup_update_checked;
        let available_update = stash.available_update.take();
        let update_banner_dismissed = stash.update_banner_dismissed;
        let setup_banner_note = stash.setup_banner_note.take();
        let dsx_import_offer = stash.dsx_import_offer.take();

        let run_at_startup = is_run_at_startup_enabled();
        let init_rgb = config.active_settings().lightbar_rgb;
        let (init_h, init_s, init_v) = rgb_to_hsv(init_rgb);
        let initial_hsv = if init_s < 0.01 || init_v < 0.01 {
            (216.0, init_s, init_v)
        } else {
            (init_h, init_s, init_v)
        };

        let window_activation_sub = cx.observe_window_activation(window, |view, window, cx| {
            view.window_active = window.is_window_active();
            if view.window_active {
                view.inactive_since = None;
                view.released_while_inactive = false;
            } else if view.inactive_since.is_none() {
                view.inactive_since = Some(Instant::now());
            }
            // Linux can minimize to the taskbar when hiding to the tray is unavailable.
            // Restoring it there must also update the tray menu.
            if cfg!(any(target_os = "linux", target_os = "macos"))
                && view.window_active
                && view.window_ctl.window_hidden.load(Ordering::Acquire)
            {
                view.window_ctl
                    .window_hidden
                    .store(false, Ordering::Release);
                view.sync_tray_state();
            }
            cx.notify();
        });
        let window_appearance_sub = cx.observe_window_appearance(window, |view, window, cx| {
            view.sync_theme(window.appearance(), cx);
        });
        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle);
        let initial_window_active = window.is_window_active();

        let mut this = Self {
            engine,
            engine_error,
            status_notice: None,
            status_notice_expires_at: None,
            status_notice_is_error: false,
            low_battery_toast_dismissed: None,
            vigem_available,
            hidhide_available,
            vds_available,
            driver_install: None,
            last_install_phase: None,
            update_check: None,
            update_check_manual: false,
            available_update,
            update_banner_dismissed,
            update_install: None,
            last_update_phase: None,
            update_status_text: None,
            setup_banner_note,
            dsx_import_offer,
            #[cfg(target_os = "linux")]
            mic_meter: None,
            config,
            page,
            shown_page: page,
            shown_stage_kind: page.stage_kind(),
            page_transition: None,
            page_enter_gen: 0,
            show_raw_sticks: false,
            selected_remap_src: Some(RemappableButton::Cross),
            profile_view: None,
            game_picker: None,
            confirm_delete: None,
            settings_tab: SettingsTab::General,
            motion_tab: MotionRemapTab::GyroTouchpad,
            app_icons: RefCell::default(),
            recording_hotkey: None,
            macro_step_delay_ms: 50,
            last_topology_version,
            handles,
            selected_idx,
            snapshots,
            known_sessions,
            low_battery_notified,
            last_tray_digest,
            window_active: initial_window_active,
            inactive_since: (!initial_window_active).then(Instant::now),
            released_while_inactive: false,
            stashed_to_tray: false,
            startup_update_checked,
            last_rendered_digest: None,
            window_ctl,
            run_at_startup,
            tray_tx,
            tray,
            active_slider: None,
            slider_bounds: Rc::new(RefCell::new([Bounds::default(); SLIDER_SLOTS])),
            active_sv_pad: None,
            sv_pad_bounds: Rc::new(RefCell::new(Bounds::default())),
            capturing_turbo_button: None,
            picker_hsv: initial_hsv,
            main_scroll: ScrollHandle::new(),
            focus_handle,
            titlebar_move_pending: false,
            _window_activation_sub: window_activation_sub,
            _window_appearance_sub: window_appearance_sub,
            _watch_task: Task::ready(()),
            _startup_update_task: Task::ready(()),
        };
        this.sync_from_engine();
        this.read_snapshots();
        if this.known_sessions.is_empty() {
            this.seed_known_sessions();
        }
        this.last_tray_digest = tray_battery_digest(&this.snapshots);
        this.sync_tray_state();

        this._watch_task = cx.spawn(async move |weak_this, cx| {
            loop {
                let poll_ms = weak_this
                    .read_with(cx, |view, _| view.watch_poll_interval_ms())
                    .unwrap_or(250);
                cx.background_executor()
                    .timer(Duration::from_millis(poll_ms))
                    .await;
                let res = weak_this.update(cx, |view, cx| {
                    let hotkey_changed = view.poll_hotkey_recording(cx);
                    let mut eng_changed = view.sync_from_engine();
                    let install_changed = view.poll_driver_install();
                    let update_check_changed = view.poll_update_check();
                    let update_install_changed = view.poll_update_install(cx);
                    let notice_expired = view.expire_status_notice();
                    if eng_changed || !view.handles.is_empty() {
                        view.read_snapshots();
                        if view.snapshots.iter().any(|s| !s.active) {
                            if let Some(engine) = &view.engine {
                                view.handles = engine.telemetry_handles();
                                if view.selected_idx >= view.handles.len() {
                                    view.selected_idx = 0;
                                }
                                view.read_snapshots();
                                eng_changed = true;
                            }
                        }
                    }
                    let turbo_capture_changed = view.poll_turbo_button_capture(cx);
                    let _ = view.sync_mic_meter();
                    view.check_notifications(cx);
                    let cur_tray_digest = tray_battery_digest(&view.snapshots);
                    if eng_changed || cur_tray_digest != view.last_tray_digest {
                        view.last_tray_digest = cur_tray_digest;
                        view.sync_tray_state();
                    }
                    // On Wayland, minimizing a window leaves no minimized-state signal, only focus
                    // loss; release the 3D gyro renderer once inactive for a few seconds.
                    #[cfg(target_os = "linux")]
                    if view.window_ctl.raw_hwnd == 0
                        && !view.window_active
                        && !view.released_while_inactive
                        && view
                            .inactive_since
                            .is_some_and(|t| t.elapsed() >= WAYLAND_INACTIVE_RELEASE_AFTER)
                    {
                        gyro_view::release();
                        view.released_while_inactive = true;
                    }
                    let hidden = view.is_window_minimized_or_hidden();
                    let telemetry_changed = if hidden {
                        false
                    } else if view.window_active {
                        let digest = view.visible_telemetry_digest();
                        view.last_rendered_digest != Some(digest)
                    } else {
                        // When unfocused (e.g. visible on a second monitor while gaming), avoid
                        // re-rendering for live stick/button/gyro motion; only refresh if the
                        // sidebar's connection or battery state changed.
                        view.last_rendered_digest.is_some_and(|prev| {
                            let cur = view.visible_telemetry_digest();
                            prev.sidebar_count != cur.sidebar_count || prev.sidebar != cur.sidebar
                        })
                    };
                    let gyro_frame_ready =
                        !hidden && view.window_active && gyro_view::has_ready_frame();
                    let integrations_live = view.page == ActivePage::Settings
                        && (view.config.dsu_enabled || view.config.dsx_udp_enabled);
                    if !hidden
                        && (hotkey_changed
                            || turbo_capture_changed
                            || eng_changed
                            || install_changed
                            || update_check_changed
                            || update_install_changed
                            || notice_expired
                            || telemetry_changed
                            || gyro_frame_ready
                            || integrations_live)
                    {
                        cx.notify();
                    }
                });
                if res.is_err() {
                    break;
                }
            }
        });

        if this.config.auto_check_updates && !this.startup_update_checked {
            this.startup_update_checked = true;
            this._startup_update_task = cx.spawn(async move |weak_this, cx| {
                cx.background_executor()
                    .timer(Duration::from_secs(3))
                    .await;
                let _ = weak_this.update(cx, |view, cx| {
                    if view.config.auto_check_updates {
                        view.start_update_check(false, cx);
                    }
                });
            });
        }

        this
    }

    fn sync_from_engine(&mut self) -> bool {
        let Some(engine) = &self.engine else {
            return false;
        };
        let ver = engine.topology_version();
        if ver == self.last_topology_version {
            return false;
        }
        self.last_topology_version = ver;
        self.handles = engine.telemetry_handles();
        if self.selected_idx >= self.handles.len() {
            self.selected_idx = 0;
        }
        let engine_prof = engine.active_profile_name();
        if self.config.active_profile != engine_prof {
            self.config.active_profile = engine_prof;
            self.sync_picker_hsv();
        }
        true
    }

    fn read_snapshots(&mut self) {
        self.snapshots.clear();
        for handle in &self.handles {
            self.snapshots.push(handle.read());
        }
    }

    fn watch_poll_interval_ms(&self) -> u64 {
        if self.capturing_turbo_button.is_some() {
            16
        } else if self.recording_hotkey.is_some() {
            30
        } else if !self.is_window_minimized_or_hidden()
            && self.window_active
            && !self.handles.is_empty()
            && self.page.shows_controller_stage()
        {
            // Cap live controller telemetry redraw checks to ~60 Hz so 144/240 Hz displays
            // don't burn CPU/GPU rebuilding the full GPUI tree on every vsync.
            16
        } else {
            250
        }
    }

    fn visible_telemetry_digest(&self) -> UiVisibleDigest {
        build_visible_digest(
            self.page,
            self.selected_idx,
            self.show_raw_sticks,
            &self.snapshots,
            self.mic_meter_level(),
        )
    }

    fn poll_hotkey_recording(&mut self, cx: &mut Context<Self>) -> bool {
        if self.recording_hotkey.is_none() {
            return false;
        }
        let Some(res) = poll_recorded_hotkey() else {
            return false;
        };
        self.finish_hotkey_recording(res, cx)
    }

    /// Starts or cancels listening for a controller button press to pick the Turbo target.
    fn toggle_turbo_button_capture(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.recording_hotkey = None;
        if self.capturing_turbo_button.is_some() {
            self.capturing_turbo_button = None;
            cx.notify();
            return;
        }
        let Some(snap) = self.selected_snapshot().copied().filter(|s| s.active) else {
            self.set_status_notice(crate::i18n::t_str("notice-connect-first"), Some(NOTICE_ERROR_TTL));
            cx.notify();
            return;
        };
        self.capturing_turbo_button = Some(turbo_targets_pressed_mask(&snap));
        window.focus(&self.focus_handle);
        cx.notify();
    }

    fn poll_turbo_button_capture(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(prev_mask) = self.capturing_turbo_button else {
            return false;
        };
        if self.page != ActivePage::MotionRemap {
            self.capturing_turbo_button = None;
            return true;
        }
        let Some(snap) = self.selected_snapshot().copied().filter(|s| s.active) else {
            self.capturing_turbo_button = None;
            self.set_status_notice(
                crate::i18n::t_str("notice-controller-disconnected"),
                Some(NOTICE_ERROR_TTL),
            );
            return true;
        };
        let cur_mask = turbo_targets_pressed_mask(&snap);
        self.capturing_turbo_button = Some(cur_mask);
        if let Some(btn) = detect_newly_pressed_turbo_target(prev_mask, cur_mask) {
            self.capturing_turbo_button = None;
            self.config.settings_mut_for(self.edit_mac()).turbo.target = btn;
            self.commit_config(cx);
            self.set_status_notice(
                crate::i18n::t_args_str(
                    "notice-turbo-set",
                    &[("button", btn.display_label().into())],
                ),
                Some(NOTICE_TTL),
            );
            return true;
        }
        false
    }

    /// Starts recording a hotkey for `target`, or stops if it is already being recorded.
    fn toggle_hotkey_recording(
        &mut self,
        target: HotkeyRecordTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.capturing_turbo_button = None;
        self.recording_hotkey = if self.recording_hotkey == Some(target) {
            None
        } else {
            if KEY_EVENT_HOTKEY_RECORDING {
                // Key events are delivered along the focus path; make sure the root has it.
                window.focus(&self.focus_handle);
            }
            Some(target)
        };
        cx.notify();
    }

    /// Key-down handler on the root element: handles Escape cancellation on all platforms and
    /// records hotkeys from in-window key presses on platforms without global key-state polling.
    fn on_root_key_down(
        &mut self,
        ev: &KeyDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if ev.is_held {
            return;
        }
        if ev.keystroke.key.eq_ignore_ascii_case("escape") && self.recording_hotkey.is_none() {
            if self.capturing_turbo_button.take().is_some() {
                self.set_status_notice(
                    crate::i18n::t_str("notice-button-selection-cancelled"),
                    Some(NOTICE_TTL),
                );
                cx.stop_propagation();
                cx.notify();
                return;
            }
            if self.status_notice.is_some() {
                self.clear_status_notice();
                cx.stop_propagation();
                cx.notify();
                return;
            }
            if let Some(sid) = self.selected_snapshot().and_then(|s| {
                (!self.handles.is_empty()
                    && self.low_battery_toast_dismissed != Some(s.session_id)
                    && is_low_battery_alert(
                        &self.config.settings_for(self.edit_mac()),
                        s.battery_percent,
                        s.battery_status,
                    ))
                .then_some(s.session_id)
            }) {
                self.low_battery_toast_dismissed = Some(sid);
                cx.stop_propagation();
                cx.notify();
                return;
            }
        }
        if self.recording_hotkey.is_none()
            && self.capturing_turbo_button.is_none()
            && !FocusGate::is_capturing(cx)
            && !ev.keystroke.modifiers.alt
            && !ev.keystroke.modifiers.shift
        {
            let primary_mod = if cfg!(target_os = "macos") {
                ev.keystroke.modifiers.platform && !ev.keystroke.modifiers.control
            } else {
                ev.keystroke.modifiers.control && !ev.keystroke.modifiers.platform
            };
            if primary_mod {
                if cfg!(any(target_os = "linux", target_os = "macos"))
                    && ev.keystroke.key.eq_ignore_ascii_case("q")
                {
                    cx.stop_propagation();
                    self.quit_app(cx);
                    return;
                }
                if let Some(target_page) = shortcut_page_for_key(&ev.keystroke.key) {
                    if self.page != target_page {
                        self.page = target_page;
                        cx.notify();
                    }
                    cx.stop_propagation();
                    return;
                }
            }
        }
        if !KEY_EVENT_HOTKEY_RECORDING || self.recording_hotkey.is_none() {
            return;
        }
        let Some(res) = vk_map::recorded_hotkey_from_event(
            &ev.keystroke,
            gpui::linux_last_evdev_keycode(),
        ) else {
            return;
        };
        cx.stop_propagation();
        if self.finish_hotkey_recording(res, cx) {
            cx.notify();
        }
    }

    /// Applies a recorder result (`Err` = cancelled) to the active recording target.
    fn finish_hotkey_recording(
        &mut self,
        res: Result<(u16, u8), ()>,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(target) = self.recording_hotkey.take() else {
            return false;
        };
        match res {
            Err(()) => {
                self.set_status_notice(crate::i18n::t_str("notice-hotkey-cancelled"), Some(NOTICE_TTL));
                true
            }
            Ok((vk, modifiers)) => {
                let label = format_key_combo(vk, modifiers);
                match target {
                    HotkeyRecordTarget::SingleKey(src) => {
                        let hold = matches!(
                            self.config.settings_for(self.edit_mac()).action_map.get(src),
                            ButtonAction::Key { hold: true, .. }
                        );
                        self.config.settings_mut_for(self.edit_mac()).action_map.set(
                            src,
                            ButtonAction::Key {
                                vk,
                                modifiers,
                                hold,
                            },
                        );
                        self.commit_config(cx);
                        self.set_status_notice(
                            crate::i18n::t_args_str(
                                "notice-hotkey-bound",
                                &[
                                    ("button", src.display_label().into()),
                                    ("combo", label.as_str().into()),
                                ],
                            ),
                            Some(NOTICE_TTL),
                        );
                    }
                    HotkeyRecordTarget::MacroStep(src) => {
                        let cur = self.config.settings_for(self.edit_mac()).action_map.get(src);
                        let (mut steps, mut len) = match cur {
                            ButtonAction::Macro { steps, len } => (steps, len as usize),
                            _ => ([MacroStep::default(); MAX_MACRO_STEPS], 0),
                        };
                        if len < MAX_MACRO_STEPS {
                            steps[len] = MacroStep {
                                vk,
                                modifiers,
                                delay_ms: self.macro_step_delay_ms,
                            };
                            len += 1;
                            self.config
                                .active_settings_mut()
                                .action_map
                                .set(src, ButtonAction::Macro { steps, len: len as u8 });
                            self.commit_config(cx);
                            self.set_status_notice(
                                crate::i18n::t_args_str(
                                    "notice-macro-step-added",
                                    &[
                                        ("step", len.into()),
                                        ("combo", label.as_str().into()),
                                        ("button", src.display_label().into()),
                                    ],
                                ),
                                Some(NOTICE_TTL),
                            );
                        } else {
                            self.set_status_notice(
                                crate::i18n::t_str("notice-macro-full"),
                                Some(NOTICE_ERROR_TTL),
                            );
                        }
                    }
                }
                true
            }
        }
    }

    fn seed_known_sessions(&mut self) {
        self.known_sessions.clear();
        let now = Instant::now();
        for snap in &self.snapshots {
            if snap.session_id != 0 {
                self.known_sessions.insert(
                    snap.session_id,
                    KnownSessionInfo {
                        product_id: snap.product_id,
                        transport: snap.transport,
                        mac_address: snap.mac_address,
                        first_seen: now,
                        connect_notified: true,
                        connect_notified_at: None,
                    },
                );
            }
        }
    }

    fn active_toast_led_rgb(&self, snap: Option<&TelemetrySnapshot>) -> [u8; 3] {
        active_toast_led_rgb_for(&self.config, self.edit_mac(), snap)
    }

    fn sample_toast_payload(&self, play_sound: bool) -> ToastPayload {
        let snap = self.selected_snapshot().copied();
        ToastPayload {
            product_id: snap.map(|s| s.product_id).unwrap_or(crate::protocol::DUALSENSE_EDGE_PID),
            appearance: self.config.controller_appearance,
            kind: ToastKind::Connected,
            transport: snap.map(|s| s.transport).unwrap_or(Transport::Bluetooth),
            battery_percent: snap
                .filter(|s| s.battery_status != BatteryStatus::Unknown)
                .map(|s| s.battery_percent)
                .or(Some(85)),
            battery_status: snap
                .map(|s| s.battery_status)
                .filter(|&st| st != BatteryStatus::Unknown)
                .unwrap_or(BatteryStatus::Discharging),
            led_rgb: self.active_toast_led_rgb(snap.as_ref()),
            play_sound,
            sound_volume_percent: self.config.popup_volume_percent.min(100),
            scale_percent: self.config.popup_scale_percent.clamp(50, 200),
            palette: ToastPalette::from_theme(&Theme::preview(
                self.config.theme_mode != ThemeMode::Light,
                self.config.theme_palette,
                self.config.theme_accent,
                self.active_lightbar_accent_rgb(),
            )),
        }
    }

    fn show_connection_popup(&mut self, mut payload: ToastPayload, cx: &mut Context<Self>) {
        payload.palette = ToastPalette::from_theme(&Theme::of(cx));
        show_toast_popup(payload);
    }

    fn check_notifications(&mut self, cx: &mut Context<Self>) {
        let edit_mac = self.edit_mac();
        let palette = ToastPalette::from_theme(&Theme::of(cx));
        check_notifications_for(
            &self.config,
            &self.snapshots,
            edit_mac,
            &mut self.known_sessions,
            &mut self.low_battery_notified,
            self.tray.as_ref(),
            palette,
        );
    }

    fn set_status_notice(&mut self, msg: impl Into<String>, ttl: Option<Duration>) {
        self.status_notice = Some(msg.into());
        self.status_notice_expires_at = ttl.map(|d| Instant::now() + d);
        self.status_notice_is_error = ttl == Some(NOTICE_ERROR_TTL);
    }

    fn clear_status_notice(&mut self) {
        self.status_notice = None;
        self.status_notice_expires_at = None;
        self.status_notice_is_error = false;
    }

    fn expire_status_notice(&mut self) -> bool {
        if self
            .status_notice_expires_at
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            self.clear_status_notice();
            return true;
        }
        false
    }

    fn commit_config(&mut self, cx: &mut Context<Self>) {
        self.clear_status_notice();
        if self.config.theme_accent == ThemeAccent::MatchLightbar {
            self.sync_theme_preserving_polarity(cx);
        }
        if let Some(engine) = &self.engine {
            engine.apply_config(&self.config);
        }
        if let Err(err) = save_config(&self.config) {
            self.set_status_notice(
                crate::i18n::t_args_str(
                    "notice-config-save-failed",
                    &[("err", err.to_string().into())],
                ),
                Some(NOTICE_ERROR_TTL),
            );
        }
        self.sync_tray_state();
        cx.notify();
    }

    fn set_emulation_mode(&mut self, mode: EmulationMode, cx: &mut Context<Self>) {
        self.config.settings_mut_for(self.edit_mac()).emulation = mode;
        self.commit_config(cx);
        if let Some(notice) =
            platform_text::missing_emulation_notice(mode, self.vigem_available, self.vds_available)
        {
            self.set_status_notice(notice, Some(NOTICE_ERROR_TTL));
            cx.notify();
        }
    }

    fn toggle_cloak(&mut self, cx: &mut Context<Self>) {
        if !self.hidhide_available {
            self.set_status_notice(
                platform_text::cloak_unavailable_notice(),
                Some(NOTICE_ERROR_TTL),
            );
            cx.notify();
            return;
        }
        let next = !self.config.cloak_physical;
        if let Some(engine) = &self.engine {
            match engine.set_cloak_enabled(next) {
                Ok(()) => {
                    self.config.cloak_physical = next;
                    self.clear_status_notice();
                    let _ = save_config(&self.config);
                }
                Err(e) => {
                    self.set_status_notice(
                        format!("{}: {e}", platform_text::cloak_error_prefix()),
                        Some(NOTICE_ERROR_TTL),
                    );
                }
            }
        }
        self.sync_tray_state();
        cx.notify();
    }

    fn build_tray_state(&self) -> TrayState {
        build_tray_state_from(
            self.engine.as_ref(),
            &self.config,
            &self.snapshots,
            self.selected_idx,
            self.hidhide_available,
            !self.window_ctl.window_hidden.load(Ordering::Acquire),
        )
    }

    fn sync_tray_state(&mut self) {
        self.window_ctl
            .work_in_background
            .store(self.config.work_in_background, Ordering::Release);
        let state = self.build_tray_state();
        if let Some(tray) = &self.tray {
            tray.update_state(state);
        } else {
            self.tray = SystemTray::start(self.tray_tx.clone(), state);
        }
    }

    fn is_window_minimized_or_hidden(&self) -> bool {
        if self.window_ctl.window_hidden.load(Ordering::Acquire) {
            return true;
        }
        native_window::is_minimized_or_hidden(self.window_ctl.raw_hwnd)
    }

    /// Transfers the engine, tray and session tracking into [`AppTrayHost`] so the main
    /// window can be truly closed/destroyed on Linux while DSMaster keeps running in the tray.
    #[cfg(target_os = "linux")]
    fn stash_to_background(&mut self, cx: &mut Context<Self>) {
        if self.stashed_to_tray {
            return;
        }
        self.stashed_to_tray = true;
        self.window_ctl.window_hidden.store(true, Ordering::Release);
        gyro_view::release();
        self.mic_meter = None;

        let mut stash = BackgroundStash {
            engine: self.engine.take(),
            engine_error: self.engine_error.take(),
            vigem_available: self.vigem_available,
            hidhide_available: self.hidhide_available,
            vds_available: self.vds_available,
            config: std::mem::take(&mut self.config),
            tray_tx: self.tray_tx.clone(),
            tray: self.tray.take(),
            last_topology_version: self.last_topology_version,
            handles: std::mem::take(&mut self.handles),
            selected_idx: self.selected_idx,
            snapshots: std::mem::take(&mut self.snapshots),
            known_sessions: std::mem::take(&mut self.known_sessions),
            low_battery_notified: std::mem::take(&mut self.low_battery_notified),
            last_tray_digest: std::mem::take(&mut self.last_tray_digest),
            page: self.page,
            startup_update_checked: self.startup_update_checked,
            available_update: self.available_update.take(),
            update_banner_dismissed: self.update_banner_dismissed,
            setup_banner_note: self.setup_banner_note.take(),
            dsx_import_offer: self.dsx_import_offer.take(),
        };
        stash.sync_tray_state(false);
        let bg_task = spawn_bg_watch_task(cx);
        let host = cx.global_mut::<AppTrayHost>();
        host.main_window = None;
        host.stash = Some(stash);
        host._bg_watch_task = bg_task;
    }

    /// Hides the main window to the tray.
    ///
    /// On Linux, when a tray host is available, the main window is truly closed and destroyed
    /// (freeing its Wayland surface / X11 window and GPU buffers) while the engine and tray
    /// continue running in [`AppTrayHost`]. Without a tray host, the window is minimized so it
    /// remains reachable from the taskbar / dock.
    pub fn hide_to_tray(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Make sure the tray exists before deciding whether hiding is recoverable.
        self.sync_tray_state();
        #[cfg(target_os = "linux")]
        {
            if native_window::tray_host_available() {
                self.stash_to_background(cx);
                window.remove_window();
            } else {
                self.set_status_notice(
                    crate::i18n::t_str("notice-tray-unavailable-minimized"),
                    Some(NOTICE_TTL),
                );
                window.minimize_window();
                gyro_view::release();
                cx.notify();
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            self.window_ctl.window_hidden.store(true, Ordering::Release);
            let hidden = native_window::tray_host_available()
                && native_window::hide(self.window_ctl.raw_hwnd);
            if !hidden {
                window.minimize_window();
            }
            // Nothing draws the 3D controller in the tray; give its memory back.
            gyro_view::release();
            self.sync_mic_meter();
            self.sync_tray_state();
            cx.notify();
        }
    }

    pub fn show_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.window_ctl
            .window_hidden
            .store(false, Ordering::Release);
        native_window::show(self.window_ctl.raw_hwnd);
        window.activate_window();
        self.sync_tray_state();
        cx.notify();
    }

    /// Handles a request to close the main window (title bar close button, Alt+F4, compositor
    /// close). With "Work in background" enabled and a tray host present, hides to the tray;
    /// otherwise quits the app cleanly.
    pub fn handle_close_request(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let bg = self.window_ctl.work_in_background.load(Ordering::Acquire);
        let quitting = self.window_ctl.force_quit.load(Ordering::Acquire);
        #[cfg(target_os = "linux")]
        {
            let _ = window;
            if bg && !quitting && native_window::tray_host_available() {
                self.stash_to_background(cx);
                true
            } else {
                self.window_ctl.force_quit.store(true, Ordering::Release);
                self.shutdown_all();
                crate::tray::unregister_action_sender(&self.tray_tx);
                cx.quit();
                true
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            if bg && !quitting {
                self.hide_to_tray(window, cx);
                false
            } else {
                self.shutdown_all();
                if QUIT_ON_MAIN_WINDOW_CLOSE {
                    cx.quit();
                }
                true
            }
        }
    }

    pub fn shutdown_all(&mut self) {
        self.tray = None;
        #[cfg(target_os = "linux")]
        {
            self.mic_meter = None;
        }
        if let Some(mut engine) = self.engine.take() {
            engine.shutdown();
        }
        // Virtual audio endpoints are unloaded on detached workers; let them finish before
        // the process exits so no PipeWire/PulseAudio modules are left behind.
        #[cfg(target_os = "linux")]
        crate::emu::audio_device::wait_for_teardown(std::time::Duration::from_secs(3));
    }

    fn quit_app(&mut self, cx: &mut Context<Self>) {
        self.window_ctl.force_quit.store(true, Ordering::Release);
        self.shutdown_all();
        #[cfg(target_os = "linux")]
        crate::tray::unregister_action_sender(&self.tray_tx);
        cx.quit();
    }

    fn handle_tray_action(
        &mut self,
        action: TrayAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            TrayAction::ShowWindow => self.show_window(window, cx),
            TrayAction::ToggleVisibility => {
                if self.window_ctl.window_hidden.load(Ordering::Acquire) {
                    self.show_window(window, cx);
                } else {
                    self.hide_to_tray(window, cx);
                }
            }
            TrayAction::SetEmulation(mode) => {
                self.set_emulation_mode(mode, cx);
            }
            TrayAction::SetControllerProfile { mac, profile } => {
                self.set_controller_profile(mac, profile);
                self.commit_config(cx);
            }
            TrayAction::DisconnectBluetooth(mac) => {
                if let Some(engine) = &self.engine {
                    match engine.disconnect_bluetooth_mac(mac) {
                        Ok(()) => self.set_status_notice(
                            crate::i18n::t_str("devinfo-bt-disconnected"),
                            Some(NOTICE_TTL),
                        ),
                        Err(e) => self.set_status_notice(
                            crate::i18n::t_args_str(
                                "devinfo-bt-disconnect-failed",
                                &[("err", e.to_string().into())],
                            ),
                            Some(NOTICE_ERROR_TTL),
                        ),
                    }
                    cx.notify();
                }
            }
            TrayAction::Quit => self.quit_app(cx),
            TrayAction::OpenFlyout { .. } => {}
        }
    }

    fn recheck_drivers(&mut self) -> (bool, bool, bool) {
        self.vigem_available = is_vigem_installed();
        self.hidhide_available = HidHideManager::is_available();
        self.vds_available = is_usbip_win2_installed();
        (self.vigem_available, self.hidhide_available, self.vds_available)
    }

    fn start_driver_install(&mut self, kind: DriverKind, cx: &mut Context<Self>) {
        if self.driver_install.is_some() {
            return;
        }
        self.driver_install = Some(DriverInstallJob::spawn(kind));
        self.last_install_phase = Some(DriverInstallPhase::Downloading);
        self.set_status_notice(
            platform_text::driver_install_started(kind.display_name()),
            None,
        );
        cx.notify();
    }

    fn poll_driver_install(&mut self) -> bool {
        let Some(job) = self.driver_install.as_ref() else {
            return false;
        };
        let phase = job.phase();
        if self.last_install_phase.as_ref() == Some(&phase) {
            return false;
        }

        let kind = job.kind;
        let name = kind.display_name();
        match phase {
            DriverInstallPhase::Downloading => {
                self.last_install_phase = Some(DriverInstallPhase::Downloading);
                self.set_status_notice(platform_text::driver_install_started(name), None);
            }
            DriverInstallPhase::RunningInstaller => {
                self.last_install_phase = Some(DriverInstallPhase::RunningInstaller);
                self.set_status_notice(platform_text::driver_install_running(name), None);
            }
            DriverInstallPhase::Finished(res) => {
                self.driver_install = None;
                self.last_install_phase = None;
                let was_vigem = self.vigem_available;
                let (vigem, hidhide, vds) = self.recheck_drivers();
                #[cfg(target_os = "macos")]
                let now_installed = match kind {
                    DriverKind::HidHide => crate::drivers::input_monitoring_granted(),
                    DriverKind::VigemBus | DriverKind::UsbipWin2 => {
                        crate::drivers::accessibility_granted()
                    }
                };
                #[cfg(not(target_os = "macos"))]
                let now_installed = match kind {
                    // Every Linux setup button installs the same permissions.
                    _ if cfg!(target_os = "linux") => vigem && hidhide && vds,
                    DriverKind::VigemBus => vigem,
                    DriverKind::HidHide => hidhide,
                    DriverKind::UsbipWin2 => vds,
                };
                let (msg, ttl) = match res {
                    Ok(()) if now_installed => {
                        if kind == DriverKind::VigemBus && !was_vigem {
                            (
                                platform_text::driver_installed_restart(name),
                                NOTICE_ERROR_TTL,
                            )
                        } else {
                            (platform_text::driver_installed(name), NOTICE_TTL)
                        }
                    }
                    Ok(()) => (
                        platform_text::driver_install_incomplete(name),
                        NOTICE_ERROR_TTL,
                    ),
                    Err(err) => (
                        platform_text::driver_install_failed(name, &err),
                        NOTICE_ERROR_TTL,
                    ),
                };
                self.setup_banner_note = (ttl == NOTICE_ERROR_TTL).then(|| msg.clone());
                self.set_status_notice(msg, Some(ttl));
                self.sync_tray_state();
            }
        }
        true
    }

    fn start_update_check(&mut self, manual: bool, cx: &mut Context<Self>) {
        if self.update_check.is_some() || self.update_install.is_some() {
            return;
        }
        self.update_check = Some(UpdateCheckJob::spawn());
        self.update_check_manual = manual;
        if manual {
            self.update_status_text = Some(crate::i18n::t_str("updater-checking-releases"));
        }
        cx.notify();
    }

    fn poll_update_check(&mut self) -> bool {
        let Some(job) = self.update_check.as_ref() else {
            return false;
        };
        let Some(outcome) = job.take_result() else {
            return false;
        };
        self.update_check = None;
        let manual = self.update_check_manual;
        self.update_check_manual = false;

        match outcome {
            UpdateCheckOutcome::Available(rel) => {
                let is_new_ver = self
                    .available_update
                    .as_ref()
                    .map(|prev| prev.version.as_str())
                    != Some(rel.version.as_str());
                if is_new_ver {
                    self.update_banner_dismissed = false;
                }
                let ver = rel.version.clone();
                self.available_update = Some(rel);
                self.update_status_text = Some(crate::i18n::t_args_str(
                    "banner-update-title",
                    &[("version", ver.as_str().into())],
                ));
                if manual {
                    self.set_status_notice(
                        crate::i18n::t_args_str(
                            "updater-available-notice",
                            &[("version", ver.as_str().into())],
                        ),
                        Some(NOTICE_TTL),
                    );
                }
            }
            UpdateCheckOutcome::UpToDate => {
                self.available_update = None;
                self.update_status_text = Some(crate::i18n::t_str("updater-up-to-date"));
                if manual {
                    self.set_status_notice(
                        crate::i18n::t_args_str(
                            "updater-up-to-date-notice",
                            &[("version", CURRENT_VERSION.into())],
                        ),
                        Some(NOTICE_TTL),
                    );
                }
            }
            UpdateCheckOutcome::Failed(err) => {
                if manual {
                    self.update_status_text = Some(err.clone());
                    self.set_status_notice(err, Some(NOTICE_ERROR_TTL));
                }
            }
        }
        true
    }

    fn start_update_install(&mut self, cx: &mut Context<Self>) {
        if self.update_install.is_some() {
            return;
        }
        let Some(release) = self.available_update.clone() else {
            return;
        };
        let ver = release.version.clone();
        self.update_install = Some(UpdateInstallJob::spawn(release));
        self.last_update_phase = Some(UpdateInstallPhase::Downloading);
        let msg = crate::i18n::t_args_str(
            "updater-downloading",
            &[("version", ver.as_str().into())],
        );
        self.update_status_text = Some(msg.clone());
        self.set_status_notice(msg, None);
        cx.notify();
    }

    fn poll_update_install(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(job) = self.update_install.as_ref() else {
            return false;
        };
        let phase = job.phase();
        if self.last_update_phase.as_ref() == Some(&phase) {
            return false;
        }
        let ver = job.release.version.clone();

        match phase {
            UpdateInstallPhase::Downloading => {
                self.last_update_phase = Some(UpdateInstallPhase::Downloading);
                let msg = crate::i18n::t_args_str(
                    "updater-downloading",
                    &[("version", ver.as_str().into())],
                );
                self.update_status_text = Some(msg.clone());
                self.set_status_notice(msg, None);
            }
            UpdateInstallPhase::Verifying => {
                self.last_update_phase = Some(UpdateInstallPhase::Verifying);
                let msg = crate::i18n::t_args_str(
                    "updater-verifying",
                    &[("version", ver.as_str().into())],
                );
                self.update_status_text = Some(msg.clone());
                self.set_status_notice(msg, None);
            }
            UpdateInstallPhase::Extracting => {
                self.last_update_phase = Some(UpdateInstallPhase::Extracting);
                let msg = crate::i18n::t_args_str(
                    "updater-extracting",
                    &[("version", ver.as_str().into())],
                );
                self.update_status_text = Some(msg.clone());
                self.set_status_notice(msg, None);
            }
            UpdateInstallPhase::ReadyToRestart(prepared) => {
                self.update_install = None;
                self.last_update_phase = None;
                let mut did_shutdown = false;
                match apply_and_relaunch(&prepared, || {
                    did_shutdown = true;
                    self.shutdown_all();
                }) {
                    Ok(()) => {
                        self.window_ctl.force_quit.store(true, Ordering::Release);
                        if !did_shutdown {
                            self.shutdown_all();
                        }
                        cx.quit();
                    }
                    Err(err) => {
                        self.update_status_text = Some(err.clone());
                        self.set_status_notice(
                            crate::i18n::t_args_str(
                                "updater-failed",
                                &[("err", err.as_str().into())],
                            ),
                            Some(NOTICE_ERROR_TTL),
                        );
                    }
                }
            }
            UpdateInstallPhase::Failed(err) => {
                self.update_install = None;
                self.last_update_phase = None;
                self.update_status_text = Some(err.clone());
                self.set_status_notice(
                    crate::i18n::t_args_str("updater-failed", &[("err", err.as_str().into())]),
                    Some(NOTICE_ERROR_TTL),
                );
            }
        }
        true
    }

    fn update_install_label(&self) -> Option<gpui::SharedString> {
        self.update_install.as_ref().map(|job| match job.phase() {
            UpdateInstallPhase::Downloading => crate::i18n::t("updater-phase-downloading"),
            UpdateInstallPhase::Verifying => crate::i18n::t("updater-phase-verifying"),
            UpdateInstallPhase::Extracting => crate::i18n::t("updater-phase-extracting"),
            UpdateInstallPhase::ReadyToRestart(_) => crate::i18n::t("updater-phase-restarting"),
            UpdateInstallPhase::Failed(_) => crate::i18n::t("updater-phase-failed"),
        })
    }

    fn selected_snapshot(&self) -> Option<&TelemetrySnapshot> {
        self.snapshots.get(self.selected_idx)
    }

    /// MAC of the controller the settings pages edit (zero when none is connected, which
    /// resolves to the active profile).
    fn edit_mac(&self) -> [u8; 6] {
        self.selected_snapshot()
            .map(|s| s.mac_address)
            .unwrap_or([0; 6])
    }

    /// Points a controller at a profile, or back at the active one with `None`. The only
    /// connected controller, when not pinned, just switches the active profile; otherwise
    /// the controller gets its own pin so the others keep theirs.
    pub(crate) fn set_controller_profile(&mut self, mac: [u8; 6], name: Option<String>) {
        set_controller_profile_on(&mut self.config, &self.snapshots, mac, name);
        self.sync_picker_hsv();
    }

    /// Keep the selected microphone open while its meter is on screen.
    fn sync_mic_meter(&mut self) -> bool {
        #[cfg(target_os = "linux")]
        {
            use crate::engine::mic_meter::{MicMeter, MicSource};

            let visible = self.page == ActivePage::Audio && !self.is_window_minimized_or_hidden();
            let selected = self.selected_snapshot().filter(|s| visible && s.active && !s.is_ds4());
            let bluetooth_page = selected.is_some_and(|s| s.transport == Transport::Bluetooth);
            let wanted = selected
                .filter(|s| {
                    s.transport == Transport::Usb
                        || (self.mic_meter.as_ref().is_some_and(|meter| meter.session_id() == s.session_id)
                            && !s.bt_mic_driver_conflict
                            && self.config.settings_for(self.edit_mac()).virtual_mic_device
                            && self.engine.as_ref().is_some_and(Engine::is_cloak_enabled))
                })
                .map(|s| (s.session_id, s.transport, s.product_id));
            if self.mic_meter.as_ref().map(MicMeter::session_id) != wanted.map(|w| w.0) {
                self.mic_meter = wanted.and_then(|(session_id, transport, product_id)| {
                    let source = match transport {
                        Transport::Usb => MicSource::Usb {
                            instance_id: self.engine.as_ref()?.instance_id_for_session(session_id)?,
                            product_id,
                        },
                        Transport::Bluetooth => MicSource::Bluetooth,
                    };
                    Some(MicMeter::start(session_id, source))
                });
            }
            self.mic_meter.is_some() || bluetooth_page
        }
        #[cfg(not(target_os = "linux"))]
        false
    }

    fn mic_meter_level(&self) -> Option<u8> {
        #[cfg(target_os = "linux")]
        return self.mic_meter.as_ref().map(|m| m.level());
        #[cfg(not(target_os = "linux"))]
        None
    }

    pub(crate) fn active_lightbar_accent_rgb(&self) -> Option<[u8; 3]> {
        active_lightbar_accent_rgb_for(&self.config, self.edit_mac())
    }

    pub(crate) fn sync_theme(
        &self,
        appearance: gpui::WindowAppearance,
        cx: &mut Context<Self>,
    ) {
        let next = Theme::resolve(
            self.config.theme_mode,
            self.config.theme_palette,
            self.config.theme_accent,
            self.active_lightbar_accent_rgb(),
            appearance,
        );
        if Theme::of(cx) != next {
            cx.set_global(next);
            cx.refresh_windows();
        }
    }

    fn sync_theme_preserving_polarity(&self, cx: &mut Context<Self>) {
        let cur = Theme::of(cx);
        let appearance = if cur.is_dark {
            gpui::WindowAppearance::Dark
        } else {
            gpui::WindowAppearance::Light
        };
        self.sync_theme(appearance, cx);
    }

    fn set_theme_mode(&mut self, mode: ThemeMode, window: &Window, cx: &mut Context<Self>) {
        if self.config.theme_mode == mode {
            return;
        }
        self.config.theme_mode = mode;
        self.sync_theme(window.appearance(), cx);
        self.commit_config(cx);
    }

    pub(crate) fn set_theme_palette(
        &mut self,
        palette: ThemePalette,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if self.config.theme_palette == palette {
            return;
        }
        self.config.theme_palette = palette;
        self.sync_theme(window.appearance(), cx);
        self.commit_config(cx);
    }

    pub(crate) fn set_theme_accent(
        &mut self,
        accent: ThemeAccent,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if self.config.theme_accent == accent {
            return;
        }
        self.config.theme_accent = accent;
        self.sync_theme(window.appearance(), cx);
        self.commit_config(cx);
    }

    pub(crate) fn set_language(&mut self, language: Option<String>, cx: &mut Context<Self>) {
        if self.config.language == language {
            return;
        }
        self.config.language = language;
        crate::i18n::set_language(self.config.language.as_deref());
        self.commit_config(cx);
        self.sync_tray_state();
        cx.refresh_windows();
    }

    fn sync_picker_hsv(&mut self) {
        let rgb = self.config.settings_for(self.edit_mac()).lightbar_rgb;
        let (h, s, v) = rgb_to_hsv(rgb);
        let keep_h = if s < 0.01 || v < 0.01 {
            self.picker_hsv.0
        } else {
            h
        };
        self.picker_hsv = (keep_h, s, v);
    }

    fn start_slider_drag(&mut self, slider: ActiveSlider, mouse_x: Pixels, cx: &mut Context<Self>) {
        self.active_sv_pad = None;
        let bounds = self.slider_bounds.borrow()[slider.slot()];
        let origin_x = f32::from(bounds.origin.x);
        let width = f32::from(bounds.size.width);
        if width > 1.0 {
            self.active_slider = Some((slider, origin_x, width));
            let t = ((f32::from(mouse_x) - origin_x) / width).clamp(0.0, 1.0);
            self.apply_slider_live(slider, t, cx);
        }
    }

    fn start_sv_drag(&mut self, mouse_x: Pixels, mouse_y: Pixels, cx: &mut Context<Self>) {
        self.active_slider = None;
        let bounds = *self.sv_pad_bounds.borrow();
        let ox = f32::from(bounds.origin.x);
        let oy = f32::from(bounds.origin.y);
        let w = f32::from(bounds.size.width);
        let h = f32::from(bounds.size.height);
        if w > 1.0 && h > 1.0 {
            self.active_sv_pad = Some((ox, oy, w, h));
            let sat = ((f32::from(mouse_x) - ox) / w).clamp(0.0, 1.0);
            let val = (1.0 - (f32::from(mouse_y) - oy) / h).clamp(0.0, 1.0);
            self.apply_sv_live(sat, val, cx);
        }
    }

    fn apply_sv_live(&mut self, sat: f32, val: f32, cx: &mut Context<Self>) {
        let sat = sat.clamp(0.0, 1.0);
        let val = val.clamp(0.0, 1.0);
        let h = self.picker_hsv.0;
        self.picker_hsv = (h, sat, val);
        let st = self.config.settings_mut_for(self.edit_mac());
        st.set_custom_lightbar_rgb(hsv_to_rgb(h, sat, val));
        if self.config.theme_accent == ThemeAccent::MatchLightbar {
            self.sync_theme_preserving_polarity(cx);
        }
        if let Some(engine) = &self.engine {
            engine.apply_config(&self.config);
        }
        cx.notify();
    }

    fn apply_slider_live(&mut self, slider: ActiveSlider, t: f32, cx: &mut Context<Self>) {
        let t = t.clamp(0.0, 1.0);
        match slider {
            ActiveSlider::LeftInner
            | ActiveSlider::LeftAnti
            | ActiveSlider::RightInner
            | ActiveSlider::RightAnti
            | ActiveSlider::LeftOuter
            | ActiveSlider::RightOuter
            | ActiveSlider::Trigger
            | ActiveSlider::RightTriggerDz => {
                let stick_val =
                    ((t * MAX_STICK_DZ * 100.0).round() / 100.0).clamp(0.0, MAX_STICK_DZ);
                let outer_val =
                    ((t * MAX_OUTER_DZ * 100.0).round() / 100.0).clamp(0.0, MAX_OUTER_DZ);
                let trig_pct = (t * MAX_TRIGGER_DZ_PCT)
                    .round()
                    .clamp(0.0, MAX_TRIGGER_DZ_PCT);
                let trig_u8 = (trig_pct * 255.0 / 100.0).round() as u8;

                let s = self.config.settings_mut_for(self.edit_mac());
                match slider {
                    ActiveSlider::LeftInner => s.left_stick.deadzone = stick_val,
                    ActiveSlider::LeftAnti => s.left_stick.anti_deadzone = stick_val,
                    ActiveSlider::LeftOuter => s.left_stick.outer_deadzone = outer_val,
                    ActiveSlider::RightInner => s.right_stick.deadzone = stick_val,
                    ActiveSlider::RightAnti => s.right_stick.anti_deadzone = stick_val,
                    ActiveSlider::RightOuter => s.right_stick.outer_deadzone = outer_val,
                    ActiveSlider::Trigger => s.triggers.deadzone = trig_u8,
                    ActiveSlider::RightTriggerDz => s.right_trigger_tuning.deadzone = trig_u8,
                    _ => {}
                }
            }
            ActiveSlider::RumbleStrength => {
                let val = ((t * 20.0).round() / 20.0).clamp(0.0, 1.0);
                self.config.settings_mut_for(self.edit_mac()).rumble_strength = val;
            }
            ActiveSlider::BtSpeakerVolume => {
                let val = ((t * 20.0).round() / 20.0).clamp(0.0, 1.0);
                self.config.settings_mut_for(self.edit_mac()).bt_speaker_volume = val;
            }
            ActiveSlider::BtHapticsGain => {
                let val = ((t * 20.0).round() / 20.0).clamp(0.0, 1.0);
                self.config.settings_mut_for(self.edit_mac()).bt_haptics_gain = val;
            }
            ActiveSlider::BtMicGain => {
                let val = ((t * 20.0).round() / 10.0).clamp(0.0, 2.0);
                self.config.settings_mut_for(self.edit_mac()).bt_mic_gain = val;
            }
            ActiveSlider::PopupVolume => {
                let pct = (t * 100.0).round().clamp(0.0, 100.0) as u8;
                self.config.popup_volume_percent = pct;
            }
            ActiveSlider::BtIdleMinutes => {
                self.config.bt_idle_disconnect_mins =
                    (t * BT_IDLE_MAX_MINS as f32).round() as u16;
            }
            ActiveSlider::LightbarBrightness => {
                let val = ((t * 100.0).round() / 100.0).clamp(0.0, 1.0);
                let s = self.config.settings_mut_for(self.edit_mac());
                s.override_lightbar = true;
                s.lightbar_brightness = val;
            }
            ActiveSlider::GyroDeadzone => {
                let val = ((t * MAX_GYRO_DZ * 2.0).round() / 2.0).clamp(0.0, MAX_GYRO_DZ);
                self.config.settings_mut_for(self.edit_mac()).gyro_deadzone = val;
            }
            ActiveSlider::CustomLeftStart
            | ActiveSlider::CustomLeftEnd
            | ActiveSlider::CustomLeftForce
            | ActiveSlider::CustomLeftFreq
            | ActiveSlider::CustomRightStart
            | ActiveSlider::CustomRightEnd
            | ActiveSlider::CustomRightForce
            | ActiveSlider::CustomRightFreq => {
                let s = self.config.settings_mut_for(self.edit_mac());
                s.override_triggers = true;
                let (cfg, is_start, is_end, is_force, is_freq) = match slider {
                    ActiveSlider::CustomLeftStart => (&mut s.left_custom_trigger, true, false, false, false),
                    ActiveSlider::CustomLeftEnd => (&mut s.left_custom_trigger, false, true, false, false),
                    ActiveSlider::CustomLeftForce => (&mut s.left_custom_trigger, false, false, true, false),
                    ActiveSlider::CustomLeftFreq => (&mut s.left_custom_trigger, false, false, false, true),
                    ActiveSlider::CustomRightStart => (&mut s.right_custom_trigger, true, false, false, false),
                    ActiveSlider::CustomRightEnd => (&mut s.right_custom_trigger, false, true, false, false),
                    ActiveSlider::CustomRightForce => (&mut s.right_custom_trigger, false, false, true, false),
                    _ => (&mut s.right_custom_trigger, false, false, false, true),
                };
                if is_start {
                    cfg.start_position = (t * 8.0).round().clamp(0.0, 8.0) as u8;
                    if cfg.end_position <= cfg.start_position {
                        cfg.end_position = (cfg.start_position + 1).min(9);
                    }
                } else if is_end {
                    cfg.end_position = (1.0 + t * 8.0).round().clamp(1.0, 9.0) as u8;
                    if cfg.end_position <= cfg.start_position {
                        cfg.start_position = cfg.end_position.saturating_sub(1);
                    }
                } else if is_force {
                    cfg.strength = (1.0 + t * 7.0).round().clamp(1.0, 8.0) as u8;
                } else if is_freq {
                    cfg.frequency = (1.0 + t * 99.0).round().clamp(1.0, 100.0) as u8;
                }
            }
            ActiveSlider::HueBar => {
                let h = (t * 360.0).clamp(0.0, 359.99);
                let (sat, val) = if self.page == ActivePage::Lighting {
                    let s = if self.picker_hsv.1 < 0.20 {
                        1.0
                    } else {
                        self.picker_hsv.1
                    };
                    let v = if self.picker_hsv.2 < 0.15 {
                        1.0
                    } else {
                        self.picker_hsv.2
                    };
                    (s, v)
                } else {
                    (1.0, 1.0)
                };
                self.picker_hsv = (h, sat, val);
                let s = self.config.settings_mut_for(self.edit_mac());
                s.set_custom_lightbar_rgb(hsv_to_rgb(h, sat, val));
            }
            ActiveSlider::RedChannel | ActiveSlider::GreenChannel | ActiveSlider::BlueChannel => {
                let ch = (t * 255.0).round().clamp(0.0, 255.0) as u8;
                let s = self.config.settings_mut_for(self.edit_mac());
                let mut rgb = s.lightbar_rgb;
                match slider {
                    ActiveSlider::RedChannel => rgb[0] = ch,
                    ActiveSlider::GreenChannel => rgb[1] = ch,
                    ActiveSlider::BlueChannel => rgb[2] = ch,
                    _ => {}
                }
                s.set_custom_lightbar_rgb(rgb);
                let (h, sat, val) = rgb_to_hsv(rgb);
                let keep_h = if sat < 0.01 || val < 0.01 {
                    self.picker_hsv.0
                } else {
                    h
                };
                self.picker_hsv = (keep_h, sat, val);
            }
        }

        if matches!(
            slider,
            ActiveSlider::HueBar
                | ActiveSlider::RedChannel
                | ActiveSlider::GreenChannel
                | ActiveSlider::BlueChannel
        ) && self.config.theme_accent == ThemeAccent::MatchLightbar
        {
            self.sync_theme_preserving_polarity(cx);
        }
        if let Some(engine) = &self.engine {
            engine.apply_config(&self.config);
        }
        cx.notify();
    }

    pub(crate) fn reset_slider_to_default(&mut self, slider: ActiveSlider, cx: &mut Context<Self>) {
        let Some(default_ratio) = slider.default_ratio() else {
            return;
        };
        self.active_slider = None;
        self.apply_slider_live(slider, default_ratio, cx);
        self.commit_config(cx);
        self.set_status_notice(
            crate::i18n::t_str("notice-reset-to-default"),
            Some(NOTICE_TTL),
        );
    }

    fn finish_slider_drag(&mut self, cx: &mut Context<Self>) {
        let finished_slider = self.active_slider.take().map(|(s, _, _)| s);
        let had_sv = self.active_sv_pad.take().is_some();
        if finished_slider.is_some() || had_sv {
            self.commit_config(cx);
            if finished_slider == Some(ActiveSlider::PopupVolume)
                && self.config.popup_sound_enabled
                && self.config.popup_volume_percent > 0
            {
                toast::play_notify_sound(self.config.popup_volume_percent);
            }
        }
    }

    fn create_profile(&mut self, cx: &mut Context<Self>) {
        let mut n = 2usize;
        let name = loop {
            let candidate =
                crate::i18n::t_args_str("profiles-numbered-name", &[("number", n.into())]);
            if !self.config.profiles.iter().any(|p| p.name == candidate) {
                break candidate;
            }
            n += 1;
        };
        let settings = self.config.settings_for(self.edit_mac());
        self.config.profiles.push(NamedProfile {
            name: name.clone(),
            games: Vec::new(),
            settings,
        });
        self.set_controller_profile(self.edit_mac(), Some(name));
        self.commit_config(cx);
    }

    fn delete_profile(&mut self, name: &str, cx: &mut Context<Self>) {
        if self.config.profiles.len() <= 1 {
            return;
        }
        self.config.profiles.retain(|p| p.name != name);
        self.config.controller_profiles.retain(|_, p| p != name);
        if self.config.active_profile == name {
            if let Some(first) = self.config.profiles.first() {
                self.config.active_profile = first.name.clone();
            }
        }
        self.sync_picker_hsv();
        self.commit_config(cx);
    }

    /// Minimal 40px Spectrum titlebar (app title + native/CSD window buttons).
    /// Transient notices render in the bottom-right floating Spectrum toast instead.
    fn render_titlebar(&self, frame: WindowFrame, window: &Window, cx: &mut Context<Self>) -> Div {
        let theme = Theme::of(cx);

        let title = div()
            .text_sm()
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(color(theme.text_primary))
            .child("DSMaster");
        let radius = frame.inner_radius();

        let mut drag_area = div()
            .id("titlebar-drag")
            .flex_1()
            .h_full()
            .px_4()
            .when(cfg!(target_os = "macos"), |d| d.pl(px(80.0)))
            .flex()
            .items_center()
            .gap_3()
            .child(title);
        if window_chrome::NATIVE_CAPTION_HIT_TEST || cfg!(target_os = "macos") {
            drag_area = drag_area.window_control_area(WindowControlArea::Drag);
            if cfg!(target_os = "macos") {
                drag_area = drag_area.on_click(|ev, window, _| {
                    if ev.click_count() == 2 {
                        window.zoom_window();
                    }
                });
            }
        } else if frame.custom_window_controls() {
            // Start the compositor-driven move on the first drag motion (not on press), so a
            // plain click or double-click on the title bar does not begin a move grab.
            drag_area = drag_area
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _: &MouseDownEvent, _, _| {
                        this.titlebar_move_pending = true;
                    }),
                )
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(|this, _, _, _| {
                        this.titlebar_move_pending = false;
                    }),
                )
                .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, window, _| {
                    if this.titlebar_move_pending {
                        this.titlebar_move_pending = false;
                        if ev.pressed_button == Some(MouseButton::Left) {
                            window.start_window_move();
                        }
                    }
                }))
                .on_click(|ev, window, _| {
                    if ev.click_count() == 2 {
                        window.zoom_window();
                    }
                })
                .on_mouse_down(MouseButton::Right, |ev: &MouseDownEvent, window, _| {
                    if window.window_controls().window_menu {
                        window.show_window_menu(ev.position);
                    }
                });
        }

        let bar = div()
            .w_full()
            .h(px(40.0))
            .flex_shrink_0()
            .bg(color(theme.bg_panel))
            .border_b_1()
            .border_color(color(theme.border_divider))
            .when(frame.round_top_left(), |d| d.rounded_tl(radius))
            .when(frame.round_top_right(), |d| d.rounded_tr(radius))
            .flex()
            .items_center()
            .justify_between()
            .child(drag_area);

        if !frame.show_window_controls() {
            return bar;
        }

        // Window buttons (uniform 48px width).
        let button = |id: &'static str, hover_bg: u32| {
            div()
                .id(id)
                .w(px(48.0))
                .h_full()
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .hover(move |s| s.bg(color(hover_bg)))
        };
        let mut min_btn =
            button("win-min", theme.bg_control_hover).child(win_min_icon(theme.text_secondary));
        let mut max_btn =
            button("win-max", theme.bg_control_hover).child(win_max_icon(theme.text_secondary));
        let mut close_btn = button("win-close", theme.close_hover)
            .when(frame.round_top_right(), |d| d.rounded_tr(radius))
            .child(win_close_icon(theme.text_secondary));
        let (show_min, show_max) = if window_chrome::NATIVE_CAPTION_HIT_TEST {
            min_btn = min_btn.window_control_area(WindowControlArea::Min);
            max_btn = max_btn.window_control_area(WindowControlArea::Max);
            close_btn = close_btn.window_control_area(WindowControlArea::Close);
            (true, true)
        } else {
            // Keep presses on the buttons from reaching the drag / resize handlers.
            let swallow_press =
                |_: &MouseDownEvent, _: &mut Window, cx: &mut gpui::App| cx.stop_propagation();
            min_btn = min_btn
                .on_mouse_down(MouseButton::Left, swallow_press)
                .on_click(|_, window, cx| {
                    cx.stop_propagation();
                    window.minimize_window();
                });
            max_btn = max_btn
                .on_mouse_down(MouseButton::Left, swallow_press)
                .on_click(|_, window, cx| {
                    cx.stop_propagation();
                    window.zoom_window();
                });
            close_btn = close_btn
                .on_mouse_down(MouseButton::Left, swallow_press)
                .on_click(cx.listener(|this, _, window, cx| {
                    cx.stop_propagation();
                    // Same path as a compositor close request (`on_window_should_close`).
                    if this.handle_close_request(window, cx) {
                        window.remove_window();
                    }
                }));
            let controls = window.window_controls();
            (controls.minimize, controls.maximize)
        };

        let mut buttons = div().flex().items_center().h_full().flex_shrink_0();
        if show_min {
            buttons = buttons.child(min_btn);
        }
        if show_max {
            buttons = buttons.child(max_btn);
        }
        bar.child(buttons.child(close_btn))
    }

    /// stage); `stage_h` is the drawing height (animated during page transitions).
    fn render_controller_stage(
        &self,
        page: ActivePage,
        stage_h: f32,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = Theme::of(cx);
        let profile = self.config.settings_for(self.edit_mac());
        let snap = self.selected_snapshot().copied().unwrap_or_default();
        let connected = !self.handles.is_empty();
        // Lock overlay width to the exact 430:228 canvas aspect ratio so hit zones align at every height
        let stage_w = stage_h * (430.0 / 228.0);

        let state = ControllerPreviewState {
            snap,
            override_lightbar: profile.override_lightbar,
            lightbar_rgb: profile.lightbar_rgb,
            show_raw_sticks: self.show_raw_sticks,
            highlight: page.highlight_zone(),
            connected,
        };

        let hl_trig = page == ActivePage::Triggers;
        let gauge_lbl_col = if hl_trig { theme.accent_default } else { theme.text_muted };

        let stage_interactive = div()
            .relative()
            .w(px(stage_w))
            .h(px(stage_h))
            .flex_shrink_0()
            .child(virtual_dualsense(state, stage_h, theme))
            .child(
                div()
                    .absolute()
                    .left(relative(0.036))
                    .top(relative(0.045))
                    .text_xs()
                    .text_color(color(gauge_lbl_col))
                    .child("L2"),
            )
            .child(
                div()
                    .absolute()
                    .right(relative(0.034))
                    .top(relative(0.045))
                    .text_xs()
                    .text_color(color(gauge_lbl_col))
                    .child("R2"),
            )
            // Aspect-locked interactive hit zones matching the 912×640 DualSense CAD geometry on 430×228 stage
            .child(
                div()
                    .id("zone-l2")
                    .absolute()
                    .left(relative(0.225))
                    .top(relative(0.035))
                    .w(relative(0.110))
                    .h(relative(0.145))
                    .rounded(px(8.0))
                    .cursor_pointer()
                    .hover(move |s| s.bg(color_alpha(theme.text_primary, 0x12)))
                    .tooltip(text_tooltip(crate::i18n::t("nav-triggers")))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.page = ActivePage::Triggers;
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .id("zone-r2")
                    .absolute()
                    .left(relative(0.665))
                    .top(relative(0.035))
                    .w(relative(0.110))
                    .h(relative(0.145))
                    .rounded(px(8.0))
                    .cursor_pointer()
                    .hover(move |s| s.bg(color_alpha(theme.text_primary, 0x12)))
                    .tooltip(text_tooltip(crate::i18n::t("nav-triggers")))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.page = ActivePage::Triggers;
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .id("zone-lightbar")
                    .absolute()
                    .left(relative(0.340))
                    .top(relative(0.115))
                    .w(relative(0.320))
                    .h(relative(0.290))
                    .rounded(px(8.0))
                    .cursor_pointer()
                    .hover(move |s| s.bg(color_alpha(theme.text_primary, 0x12)))
                    .tooltip(text_tooltip(crate::i18n::t("nav-lighting")))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.page = ActivePage::Lighting;
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .id("zone-sticks")
                    .absolute()
                    .left(relative(0.328))
                    .top(relative(0.418))
                    .w(relative(0.344))
                    .h(relative(0.195))
                    .rounded(px(8.0))
                    .cursor_pointer()
                    .hover(move |s| s.bg(color_alpha(theme.text_primary, 0x12)))
                    .tooltip(text_tooltip(crate::i18n::t("nav-sticks")))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.page = ActivePage::Sticks;
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .id("zone-dpad")
                    .absolute()
                    .left(relative(0.218))
                    .top(relative(0.230))
                    .w(relative(0.112))
                    .h(relative(0.210))
                    .rounded(px(8.0))
                    .cursor_pointer()
                    .hover(move |s| s.bg(color_alpha(theme.text_primary, 0x12)))
                    .tooltip(text_tooltip(crate::i18n::t("nav-motion")))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.page = ActivePage::MotionRemap;
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .id("zone-face")
                    .absolute()
                    .left(relative(0.650))
                    .top(relative(0.200))
                    .w(relative(0.148))
                    .h(relative(0.265))
                    .rounded(px(8.0))
                    .cursor_pointer()
                    .hover(move |s| s.bg(color_alpha(theme.text_primary, 0x12)))
                    .tooltip(text_tooltip(crate::i18n::t("nav-motion")))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.page = ActivePage::MotionRemap;
                        cx.notify();
                    })),
            );

        let ls = if self.show_raw_sticks {
            snap.raw_left_stick
        } else {
            snap.left_stick
        };
        let rs = if self.show_raw_sticks {
            snap.raw_right_stick
        } else {
            snap.right_stick
        };

        let l2_pct = ((snap.l2_analog as f32 / 255.0) * 100.0).round() as u32;
        let r2_pct = ((snap.r2_analog as f32 / 255.0) * 100.0).round() as u32;

        let caption_row = if connected {
            div()
                .flex()
                .items_center()
                .justify_center()
                .gap_4()
                .child(
                    div()
                        .text_size(px(13.0))
                        .text_color(color(theme.text_muted))
                        .child(crate::i18n::t("overview-select-zone")),
                )
                .child(
                    div()
                        .text_size(px(13.0))
                        .text_color(color(theme.text_secondary))
                        .child(format!(
                            "LS {},{} · RS {},{} · L2 {l2_pct}% · R2 {r2_pct}%",
                            ls[0], ls[1], rs[0], rs[1]
                        )),
                )
        } else {
            div()
                .flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .text_size(px(13.0))
                        .text_color(color(theme.text_muted))
                        .child(crate::i18n::t("gyro-stage-connect-hint")),
                )
        };

        div()
            .w_full()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(FLAT_CAPTION_GAP))
            .child(stage_interactive)
            .child(caption_row.h(px(FLAT_CAPTION_H)).flex_shrink_0())
    }

    /// The controller stage slot at the top of the canvas, for one (possibly mid-transition)
    /// frame: the flat 2D stage, the 3D stage, or both cross-fading on top of each other.
    fn render_stage_slot(
        &self,
        frame: StageFrame,
        flat_page: ActivePage,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = Theme::of(cx);
        let flat = frame.flat.filter(|l| l.opacity > 0.001).map(|l| {
            div()
                .absolute()
                .left(px(l.dx))
                .w_full()
                .top(px(l.top))
                .opacity(l.opacity)
                .child(self.render_controller_stage(flat_page, l.stage_h, cx))
        });
        let orbit = frame.orbit.filter(|l| l.opacity > 0.001).map(|l| {
            let snap = self.selected_snapshot().copied().unwrap_or_default();
            div()
                .absolute()
                .left_0()
                .right_0()
                .top_0()
                .child(gyro_view::orbit_stage(
                    &snap,
                    !self.handles.is_empty(),
                    self.show_raw_sticks,
                    l,
                 theme))
        });
        // The incoming layer paints (and takes clicks) on top.
        let (below, above) = if frame.orbit_on_top {
            (flat, orbit)
        } else {
            (orbit, flat)
        };
        div()
            .relative()
            .w_full()
            .flex_shrink_0()
            .h(px(frame.slot_h))
            .overflow_hidden()
            .children(below)
            .children(above)
    }

}

impl Drop for DsMasterView {
    fn drop(&mut self) {
        if !self.stashed_to_tray {
            self.shutdown_all();
        }
    }
}

impl Render for DsMasterView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx);
        MotionPrefs::set_reduced(cx, self.config.reduce_motion);
        FocusGate::set_capturing(
            cx,
            self.recording_hotkey.is_some() || self.capturing_turbo_button.is_some(),
        );
        let reduced_motion = self.config.reduce_motion;
        let mut ui_perf = crate::perf::ui_render_scope();
        self.window_active = window.is_window_active();
        self.sync_from_engine();
        self.read_snapshots();

        // Page-switch transition: remember where we came from and when; every frame derives
        // its animation state from the elapsed time.
        let to_stage = if self.page == ActivePage::MotionRemap
            && self.motion_tab == MotionRemapTab::ButtonRemap
        {
            StageKind::None
        } else {
            self.page.stage_kind()
        };
        if self.page != self.shown_page || to_stage != self.shown_stage_kind {
            if !reduced_motion {
                self.page_transition = Some((self.shown_page, self.shown_stage_kind, Instant::now()));
            }
            if self.page != self.shown_page {
                self.page_enter_gen = self.page_enter_gen.wrapping_add(1);
                self.capturing_turbo_button = None;
            }
            self.shown_page = self.page;
            self.shown_stage_kind = to_stage;
        }
        let transition = if reduced_motion {
            None
        } else {
            self.page_transition.and_then(|(from_page, from_stage, at)| {
                let elapsed_ms = at.elapsed().as_secs_f32() * 1000.0;
                let total = transition_ms(from_stage, to_stage);
                (elapsed_ms < total).then_some((from_page, from_stage, elapsed_ms))
            })
        };
        if transition.is_none() {
            self.page_transition = None;
        }
        self.sync_mic_meter();
        self.last_rendered_digest = Some(self.visible_telemetry_digest());
        let hidden = self.is_window_minimized_or_hidden();

        // Only request continuous vsync frames during active page-switch transitions; live
        // controller telemetry is change-driven from `_watch_task` (capped at ~60 Hz) so idle
        // controller pages don't rebuild the GPUI tree at 60-240 Hz.
        if transition.is_some() && !hidden {
            ui_perf.mark_animated();
            window.request_animation_frame();
        }

        let frame = WindowFrame::from_window(window);
        let titlebar = self.render_titlebar(frame, window, cx);

        let page_content = match self.page {
            ActivePage::QuickSettings => self.render_quick_settings(cx),
            ActivePage::Profiles => self.render_profiles_page(cx),
            ActivePage::Sticks => self.render_sticks_page(cx),
            ActivePage::Triggers => self.render_triggers_page(cx),
            ActivePage::Audio => self.render_audio_page(cx),
            ActivePage::Lighting => self.render_lighting_page(cx),
            ActivePage::MotionRemap => self.render_motion_remap_page(cx),
            ActivePage::DeviceInfo => self.render_device_info_page(cx),
            ActivePage::Settings => self.render_settings_page(cx),
        };

        let mut content_column = div()
            .w_full()
            .max_w(px(1160.0))
            .mx_auto()
            .flex()
            .flex_col()
            .gap_4()
            .flex_shrink_0();

        if let Some(banner) = self.render_update_banner(cx) {
            content_column = content_column.child(banner);
        }
        if let Some(banner) = self.render_setup_banner(cx) {
            content_column = content_column.child(banner);
        }
        if let Some(banner) = self.render_dsx_import_banner(cx) {
            content_column = content_column.child(banner);
        }

        if to_stage != StageKind::None {
            let (from_page, from_stage, elapsed_ms) =
                transition.unwrap_or((self.page, to_stage, 0.0));
            let frame = stage_frame(from_stage, to_stage, elapsed_ms);
            // While morphing into the 3D stage the 2D layer is the outgoing page's drawing.
            let flat_page = if to_stage == StageKind::Orbit {
                from_page
            } else {
                self.page
            };
            content_column = content_column.child(self.render_stage_slot(frame, flat_page, cx));
        }

        let page_content = page_content.w_full().flex_shrink_0();
        let page_content = match transition {
            Some((_, _, elapsed_ms)) => {
                let (opacity, dy) = page_content_frame(elapsed_ms);
                page_content.relative().top(px(dy)).opacity(opacity)
            }
            None => page_content,
        };
        content_column = content_column.child(page_content);

        let canvas_inner = div()
            .id("main-scroll")
            .track_scroll(&self.main_scroll)
            .flex()
            .flex_col()
            .flex_1()
            .min_h(px(0.0))
            .overflow_y_scroll()
            .px_6()
            .py_4()
            .child(content_column);

        // Subtle palette-themed vertical scrollbar overlay (visible only when content overflows viewport)
        let scroll_for_bar = self.main_scroll.clone();
        let scrollbar_overlay = div()
            .absolute()
            .top(px(6.0))
            .bottom(px(6.0))
            .right(px(4.0))
            .w(px(6.0))
            .child(
                canvas(
                    |_, _, _| {},
                    move |bounds, _, window, _| {
                        let max_y = f32::from(scroll_for_bar.max_offset().height);
                        let view_h = f32::from(scroll_for_bar.bounds().size.height);
                        if max_y <= 1.0 || view_h <= 24.0 {
                            return;
                        }
                        let scroll_y = (-f32::from(scroll_for_bar.offset().y)).clamp(0.0, max_y);
                        let track_x = f32::from(bounds.origin.x);
                        let track_y = f32::from(bounds.origin.y);
                        let track_w = f32::from(bounds.size.width).max(4.0);
                        let track_h = f32::from(bounds.size.height).max(24.0);
                        let total_h = view_h + max_y;
                        let thumb_h = ((view_h / total_h) * track_h).clamp(28.0, track_h);
                        let thumb_y = track_y + (scroll_y / max_y) * (track_h - thumb_h);

                        let paint_capsule = |win: &mut Window, x: f32, y: f32, w: f32, h: f32, col: gpui::Rgba| {
                            let r = (w * 0.5).min(h * 0.5);
                            let mut b = PathBuilder::fill();
                            b.move_to(point(px(x + r), px(y)));
                            b.line_to(point(px(x + w - r), px(y)));
                            b.curve_to(point(px(x + w), px(y + r)), point(px(x + w), px(y)));
                            b.line_to(point(px(x + w), px(y + h - r)));
                            b.curve_to(point(px(x + w - r), px(y + h)), point(px(x + w), px(y + h)));
                            b.line_to(point(px(x + r), px(y + h)));
                            b.curve_to(point(px(x), px(y + h - r)), point(px(x), px(y + h)));
                            b.line_to(point(px(x), px(y + r)));
                            b.curve_to(point(px(x + r), px(y)), point(px(x), px(y)));
                            b.close();
                            if let Ok(path) = b.build() {
                                win.paint_path(path, col);
                            }
                        };

                        let track_col = if theme.is_dark {
                            color_alpha(theme.gray_100, 0x99)
                        } else {
                            color_alpha(theme.gray_200, 0x88)
                        };
                        let thumb_col = if theme.is_dark {
                            color(theme.border_field)
                        } else {
                            color_alpha(theme.gray_500, 0xCC)
                        };
                        paint_capsule(window, track_x, track_y, track_w, track_h, track_col);
                        paint_capsule(window, track_x, thumb_y, track_w, thumb_h, thumb_col);
                    },
                )
                .size_full(),
            );

        let scroll_viewport = div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_h(px(0.0))
            .w_full()
            .child(canvas_inner)
            .child(scrollbar_overlay);

        let main_column = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w(px(0.0))
            .h_full()
            .bg(color(theme.bg_canvas))
            .when(frame.round_bottom_right(), |d| {
                d.rounded_br(frame.inner_radius())
            })
            .child(self.render_workspace_toolbar_slot(window, cx))
            .child(scroll_viewport)
            .child(self.render_status_bar(frame, cx));

        // Clicks focus the app here, below the title bar: a focusable element claims every
        // press over it, which would swallow the native caption buttons and window drag.
        let workspace_row = div()
            .track_focus(&self.focus_handle)
            .flex()
            .flex_row()
            .flex_1()
            .min_h(px(0.0))
            .w_full()
            .child(
                self.render_sidebar(window, cx)
                    .when(frame.round_bottom_left(), |d| {
                        d.rounded_bl(frame.inner_radius())
                    }),
            )
            .child(main_column);

        let root = div()
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .font_family(FONT_SANS)
            // Under client-side decorations the rounded children paint the background, so the
            // square root background must not show through the rounded corners.
            .when(!frame.client, |d| d.bg(color(theme.bg_canvas)))
            .text_color(color(theme.text_primary))
            .on_key_down(cx.listener(Self::on_root_key_down))
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                if let Some((slider, origin_x, width)) = this.active_slider {
                    if ev.pressed_button == Some(MouseButton::Left) {
                        let t = ((f32::from(ev.position.x) - origin_x) / width).clamp(0.0, 1.0);
                        this.apply_slider_live(slider, t, cx);
                    } else {
                        this.finish_slider_drag(cx);
                    }
                } else if let Some((ox, oy, w, h)) = this.active_sv_pad {
                    if ev.pressed_button == Some(MouseButton::Left) {
                        let sat = ((f32::from(ev.position.x) - ox) / w).clamp(0.0, 1.0);
                        let val = (1.0 - (f32::from(ev.position.y) - oy) / h).clamp(0.0, 1.0);
                        this.apply_sv_live(sat, val, cx);
                    } else {
                        this.finish_slider_drag(cx);
                    }
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.finish_slider_drag(cx);
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.finish_slider_drag(cx);
                }),
            )
            .child(titlebar)
            .child(workspace_row)
            .children(self.render_floating_toast(cx));

        window_chrome::decorate(root, frame, &theme, window)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connected_notification_body_includes_battery_status() {
        assert_eq!(
            format_connected_notification_body(Transport::Bluetooth, 85, BatteryStatus::Discharging),
            "Bluetooth · Battery 85%"
        );
        assert_eq!(
            format_connected_notification_body(Transport::Usb, 65, BatteryStatus::Charging),
            "USB · Battery 65% (Charging)"
        );
        assert_eq!(
            format_connected_notification_body(Transport::Usb, 100, BatteryStatus::Full),
            "USB · Battery 100% (Full)"
        );
        assert_eq!(
            format_connected_notification_body(Transport::Bluetooth, 0, BatteryStatus::TempOrVoltageError),
            "Bluetooth · Battery error"
        );
        assert_eq!(
            format_connected_notification_body(Transport::Bluetooth, 0, BatteryStatus::Unknown),
            "Bluetooth"
        );
    }

    #[test]
    fn turbo_target_mask_detects_all_targets_and_ignores_non_targets() {
        let mut snap = TelemetrySnapshot::default();
        assert_eq!(turbo_targets_pressed_mask(&snap), 0);

        // Non-turbo buttons are ignored.
        snap.buttons = DualSenseButtons::OPTIONS
            | DualSenseButtons::CREATE
            | DualSenseButtons::TOUCHPAD
            | DualSenseButtons::MIC_MUTE;
        assert_eq!(turbo_targets_pressed_mask(&snap), 0);

        // Trigger threshold: below 64 is ignored, >= 64 is detected.
        snap = TelemetrySnapshot::default();
        snap.l2_analog = 63;
        snap.r2_analog = 63;
        assert_eq!(turbo_targets_pressed_mask(&snap), 0);

        snap.l2_analog = 64;
        assert_eq!(
            detect_newly_pressed_turbo_target(0, turbo_targets_pressed_mask(&snap)),
            Some(RemappableButton::L2)
        );
        snap.l2_analog = 0;
        snap.r2_analog = 64;
        assert_eq!(
            detect_newly_pressed_turbo_target(0, turbo_targets_pressed_mask(&snap)),
            Some(RemappableButton::R2)
        );

        // Face / shoulder / stick buttons.
        for (flag, expected) in [
            (DualSenseButtons::CROSS, RemappableButton::Cross),
            (DualSenseButtons::CIRCLE, RemappableButton::Circle),
            (DualSenseButtons::SQUARE, RemappableButton::Square),
            (DualSenseButtons::TRIANGLE, RemappableButton::Triangle),
            (DualSenseButtons::L1, RemappableButton::L1),
            (DualSenseButtons::R1, RemappableButton::R1),
            (DualSenseButtons::L3, RemappableButton::L3),
            (DualSenseButtons::R3, RemappableButton::R3),
        ] {
            let s = TelemetrySnapshot {
                buttons: flag,
                ..TelemetrySnapshot::default()
            };
            assert_eq!(
                detect_newly_pressed_turbo_target(0, turbo_targets_pressed_mask(&s)),
                Some(expected)
            );
        }

        // D-Pad cardinals and diagonals.
        for (dpad, expected) in [
            (DPad::North, RemappableButton::DpadUp),
            (DPad::South, RemappableButton::DpadDown),
            (DPad::West, RemappableButton::DpadLeft),
            (DPad::East, RemappableButton::DpadRight),
            (DPad::NorthEast, RemappableButton::DpadUp),
            (DPad::SouthWest, RemappableButton::DpadDown),
        ] {
            let s = TelemetrySnapshot {
                dpad,
                ..TelemetrySnapshot::default()
            };
            assert_eq!(
                detect_newly_pressed_turbo_target(0, turbo_targets_pressed_mask(&s)),
                Some(expected)
            );
        }
    }

    #[test]
    fn turbo_target_detection_is_edge_triggered() {
        let held = TelemetrySnapshot {
            buttons: DualSenseButtons::L1,
            ..TelemetrySnapshot::default()
        };
        let held_mask = turbo_targets_pressed_mask(&held);

        // Already held when capture begins -> does not fire.
        assert_eq!(detect_newly_pressed_turbo_target(held_mask, held_mask), None);

        // Pressing a new button while L1 is still held -> detects the new button.
        let both = TelemetrySnapshot {
            buttons: DualSenseButtons::L1 | DualSenseButtons::CROSS,
            ..TelemetrySnapshot::default()
        };
        assert_eq!(
            detect_newly_pressed_turbo_target(held_mask, turbo_targets_pressed_mask(&both)),
            Some(RemappableButton::Cross)
        );

        // After releasing L1 (mask becomes 0), pressing L1 again detects L1.
        assert_eq!(detect_newly_pressed_turbo_target(held_mask, 0), None);
        assert_eq!(
            detect_newly_pressed_turbo_target(0, held_mask),
            Some(RemappableButton::L1)
        );
    }

    #[test]
    fn visible_digest_skips_unrelated_changes_and_catches_visible_ones() {
        let base = TelemetrySnapshot {
            session_id: 1,
            active: true,
            battery_percent: 80,
            battery_status: BatteryStatus::Discharging,
            polling_hz: 500.0,
            connected_secs: 42,
            idle_secs: 3,
            orientation: [1.0, 0.0, 0.0, 0.0],
            ..TelemetrySnapshot::default()
        };

        // Identical snapshot produces identical digest.
        let d0 = build_visible_digest(ActivePage::Sticks, 0, false, &[base], None);
        let d1 = build_visible_digest(ActivePage::Sticks, 0, false, &[base], None);
        assert_eq!(d0, d1);

        // Changing idle_secs alone does NOT dirty pages that don't show idle time,
        // but DOES dirty DeviceInfo.
        let mut idled = base;
        idled.idle_secs = 4;
        for quiet_page in [
            ActivePage::QuickSettings,
            ActivePage::Sticks,
            ActivePage::Triggers,
            ActivePage::Audio,
            ActivePage::Lighting,
            ActivePage::MotionRemap,
        ] {
            assert_eq!(
                build_visible_digest(quiet_page, 0, false, &[base], None),
                build_visible_digest(quiet_page, 0, false, &[idled], None),
                "page {quiet_page:?} should ignore idle_secs ticks"
            );
        }
        assert_ne!(
            build_visible_digest(ActivePage::DeviceInfo, 0, false, &[base], None),
            build_visible_digest(ActivePage::DeviceInfo, 0, false, &[idled], None),
        );

        // Changing connected_secs updates the pinned bottom status bar on every page.
        let mut ticked = base;
        ticked.connected_secs = 43;
        for page in [
            ActivePage::QuickSettings,
            ActivePage::Sticks,
            ActivePage::Settings,
            ActivePage::DeviceInfo,
        ] {
            assert_ne!(
                build_visible_digest(page, 0, false, &[base], None),
                build_visible_digest(page, 0, false, &[ticked], None),
                "page {page:?} should reflect status bar session tick"
            );
        }

        // Moving a stick dirties controller stage pages, not DeviceInfo.
        let mut moved = base;
        moved.left_stick = [200, 128];
        assert_ne!(
            build_visible_digest(ActivePage::Sticks, 0, false, &[base], None),
            build_visible_digest(ActivePage::Sticks, 0, false, &[moved], None),
        );
        assert_eq!(
            build_visible_digest(ActivePage::DeviceInfo, 0, false, &[base], None),
            build_visible_digest(ActivePage::DeviceInfo, 0, false, &[moved], None),
        );

        // Quaternion sign flip (-q == q) and sub-threshold noise do not dirty MotionRemap,
        // while a real rotation does (and does not dirty QuickSettings).
        let mut flipped = base;
        flipped.orientation = [-1.0, 0.0, 0.0, 0.0];
        assert_eq!(
            build_visible_digest(ActivePage::MotionRemap, 0, false, &[base], None),
            build_visible_digest(ActivePage::MotionRemap, 0, false, &[flipped], None),
        );
        let mut tilted = base;
        let half = (2.0_f32).to_radians() * 0.5;
        tilted.orientation = [half.cos(), half.sin(), 0.0, 0.0];
        assert_ne!(
            build_visible_digest(ActivePage::MotionRemap, 0, false, &[base], None),
            build_visible_digest(ActivePage::MotionRemap, 0, false, &[tilted], None),
        );
        assert_eq!(
            build_visible_digest(ActivePage::QuickSettings, 0, false, &[base], None),
            build_visible_digest(ActivePage::QuickSettings, 0, false, &[tilted], None),
        );

        // Audio mic meter / speaker level changes dirty Audio only.
        assert_ne!(
            build_visible_digest(ActivePage::Audio, 0, false, &[base], Some(0)),
            build_visible_digest(ActivePage::Audio, 0, false, &[base], Some(12)),
        );
    }

    #[test]
    fn global_shortcuts_cover_every_page_and_slider_defaults_stay_normalized() {
        assert_eq!(shortcut_page_for_key("1"), Some(ActivePage::QuickSettings));
        assert_eq!(shortcut_page_for_key("7"), Some(ActivePage::DeviceInfo));
        assert_eq!(shortcut_page_for_key("p"), Some(ActivePage::Profiles));
        assert_eq!(shortcut_page_for_key(","), Some(ActivePage::Settings));
        assert_eq!(shortcut_page_for_key("x"), None);

        for slider in [
            ActiveSlider::LeftInner,
            ActiveSlider::LeftOuter,
            ActiveSlider::LeftAnti,
            ActiveSlider::Trigger,
            ActiveSlider::RumbleStrength,
            ActiveSlider::LightbarBrightness,
            ActiveSlider::GyroDeadzone,
            ActiveSlider::CustomLeftStart,
            ActiveSlider::CustomLeftEnd,
            ActiveSlider::CustomLeftForce,
            ActiveSlider::CustomLeftFreq,
            ActiveSlider::BtSpeakerVolume,
            ActiveSlider::BtHapticsGain,
            ActiveSlider::BtMicGain,
            ActiveSlider::PopupVolume,
            ActiveSlider::BtIdleMinutes,
        ] {
            let r = slider.default_ratio().expect("slider must have default ratio");
            assert!(
                (0.0..=1.0).contains(&r),
                "default ratio for {slider:?} out of bounds: {r}"
            );
        }
        assert_eq!(ActiveSlider::HueBar.default_ratio(), None);
    }
}
