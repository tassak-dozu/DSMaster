mod auto_deadzone;
mod controller_view;
mod dualsense_paths;
pub(crate) mod gyro_view;
mod icons;
#[cfg_attr(windows, path = "native_window_windows.rs")]
#[cfg_attr(target_os = "linux", path = "native_window_linux.rs")]
#[cfg_attr(target_os = "macos", path = "native_window_macos.rs")]
pub(crate) mod native_window;
mod platform_text;
mod profiles_page;
mod sidebar;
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
    Animation, AnimationExt, App, AsyncApp, Bounds, ClipboardItem, Context, Div, FocusHandle,
    FontWeight, Global, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, PathBuilder,
    Pixels, RenderImage, ScrollHandle, SharedString, Subscription, Task, Window, WindowControlArea,
    WindowHandle, canvas, deferred, div, ease_out_quint, point, prelude::*, px, relative,
};

use self::auto_deadzone::{AutoDeadzoneState, AutoDeadzoneTarget};
use self::controller_view::{ControllerPreviewState, HighlightZone, virtual_dualsense};
use self::icons::{
    check_icon, chevron_down_icon, close_x_icon, gamepad_icon, stick_icon, win_close_icon,
    win_max_icon, win_min_icon,
};
use self::stage_transition::{
    FLAT_CAPTION_GAP, FLAT_CAPTION_H, FLAT_STAGE_COMPACT_H, FLAT_STAGE_H, StageFrame, StageKind,
    page_content_frame, stage_frame, transition_ms,
};
use self::theme::{
    ACCENT, ACCENT_FG, ACCENT_SOLID, ACCENT_SOLID_HOVER, BORDER, BORDER_STRONG, CANVAS_BG,
    CLOSE_HOVER, DANGER, DANGER_BORDER, DANGER_SURFACE, FONT_SANS, RAIL_BG, SUCCESS, SURFACE,
    SURFACE_ALT, SURFACE_HOVER, TEXT, TEXT_MUTED, TEXT_SECONDARY, WARN, WARN_BORDER, WARN_SURFACE,
    WELL_BG, ZONE_BLUE, ZONE_SECONDARY, color, color_alpha, hsv_to_rgb, overlay_shadow, rgb_to_hsv,
    rgb_to_u32,
};
use self::toast::{ToastKind, ToastPayload, show_toast_popup};
use self::widgets::{
    SLIDER_SLOTS, danger_button, deadzone_showcase, driver_status_pill, hue_slider_bar,
    info_kv_tile, meter_row, meter_row_with_width, pill_button,
    response_curve_chart, rgb_channel_bar, section_card, section_card_with_action,
    segmented_button, setting_row, slider_bar, status_info_pill, status_inset_pill, subtle_button,
    sv_color_pad, text_tooltip, toggle_switch, trigger_travel_gauge,
};
use self::window_chrome::WindowFrame;
use crate::cloak::HidHideManager;
use crate::drivers::{DriverInstallJob, DriverInstallPhase, DriverKind};
use crate::emu::EmulationMode;
use crate::emu::dualsense::is_usbip_win2_installed;
use crate::emu::vigem::is_vigem_installed;
use crate::engine::keyboard::{play_macro_test, poll_recorded_hotkey, send_combo_tap};
use crate::engine::profile::{
    ButtonAction, CustomTriggerMode, DeadzoneShape, GyroAimMode, GyroOutputMode, LightbarMode,
    MAX_MACRO_STEPS, MOD_ALT, MOD_CTRL, MOD_SHIFT, MacroStep, MediaKey, MicMuteLedOverride,
    RemappableButton, ResponseCurve, StickTuning, TriggerPreset, format_key_combo,
};
use crate::engine::profiles_store::{
    AppConfig, ControllerAppearance, NamedProfile, config_path, load_config, mac_key,
    open_config_dir,
    save_config,
};
use crate::engine::session::is_low_battery_alert;
use crate::engine::{Engine, SeqLock, TelemetrySnapshot};
use crate::protocol::{
    BatteryStatus, BtAudioRoute, BtMicRoute, DPad, DualSenseButtons, LedBrightness, Transport,
};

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

/// Bitmask over `RemappableButton::SOURCES` (`bit i` corresponds to `SOURCES[i]`).
fn all_buttons_pressed_mask(snap: &TelemetrySnapshot) -> u32 {
    let mut mask = 0u32;
    for (i, &btn) in RemappableButton::SOURCES.iter().enumerate() {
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
            RemappableButton::Options => snap.buttons.contains(DualSenseButtons::OPTIONS),
            RemappableButton::Create => snap.buttons.contains(DualSenseButtons::CREATE),
            RemappableButton::Touchpad => snap.buttons.contains(DualSenseButtons::TOUCHPAD),
            RemappableButton::MicMute => {
                !snap.is_ds4() && snap.buttons.contains(DualSenseButtons::MIC_MUTE)
            }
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
            RemappableButton::EdgeFn1 => {
                !snap.is_ds4() && snap.buttons.contains(DualSenseButtons::EDGE_FN1)
            }
            RemappableButton::EdgeFn2 => {
                !snap.is_ds4() && snap.buttons.contains(DualSenseButtons::EDGE_FN2)
            }
            RemappableButton::EdgePaddleL => {
                !snap.is_ds4() && snap.buttons.contains(DualSenseButtons::EDGE_PADDLE_L)
            }
            RemappableButton::EdgePaddleR => {
                !snap.is_ds4() && snap.buttons.contains(DualSenseButtons::EDGE_PADDLE_R)
            }
            RemappableButton::None => false,
        };
        if pressed {
            mask |= 1u32 << i;
        }
    }
    mask
}

/// Returns the first `RemappableButton::SOURCES` button that transitioned from released to pressed.
fn detect_newly_pressed_button(prev_mask: u32, cur_mask: u32) -> Option<RemappableButton> {
    let newly_pressed = cur_mask & !prev_mask;
    if newly_pressed == 0 {
        return None;
    }
    RemappableButton::SOURCES
        .get(newly_pressed.trailing_zeros() as usize)
        .copied()
}
use crate::startup::{is_run_at_startup_enabled, set_run_at_startup};
use crate::tray::{SystemTray, TrayAction, TrayState};
use crate::updater::{
    CURRENT_VERSION, ReleaseInfo, UpdateCheckJob, UpdateCheckOutcome, UpdateInstallJob,
    UpdateInstallPhase, apply_and_relaunch, open_release_url,
};

fn override_toggle_with_label(enabled: bool, switch: impl IntoElement) -> Div {
    let mut row = div().flex().items_center().gap_2();
    if !enabled {
        row = row.child(
            div()
                .text_xs()
                .text_color(color(TEXT_MUTED))
                .whitespace_nowrap()
                .child("Passthrough"),
        );
    }
    row.child(switch)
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

    fn label(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::Drivers => "Drivers",
            Self::Integrations => "Integrations",
            Self::Updates => "Updates & data",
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
    Buttons,
    Motion,
    DeviceInfo,
    Settings,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StageZone {
    Triggers,
    Lighting,
    Sticks,
    Touchpad,
    Remap(RemappableButton),
}

/// Fractions of the 430 × 228 flat stage. Button rects match the projected 3D model meshes.
fn stage_zones(ds4: bool, picker: bool) -> impl DoubleEndedIterator<Item = (StageZone, [f32; 4])> {
    use RemappableButton as B;
    use StageZone::*;
    let circle = |zone, x, y, r: f32| {
        let ry = r * 430.0 / 228.0;
        (zone, [x - r, y - ry, 2.0 * r, 2.0 * ry])
    };
    let target = |zone, button| if picker { Remap(button) } else { zone };
    let zones: [(StageZone, [f32; 4]); 16] = if ds4 {
        [
            (target(Triggers, B::L1), [0.245, 0.144, 0.092, 0.054]),
            (target(Triggers, B::R1), [0.663, 0.144, 0.092, 0.054]),
            (Lighting, [0.379, 0.188, 0.242, 0.090]),
            (target(Touchpad, B::Touchpad), [0.379, 0.278, 0.242, 0.161]),
            circle(target(Sticks, B::L3), 0.3897, 0.5713, 0.056),
            circle(target(Sticks, B::R3), 0.6103, 0.5713, 0.056),
            circle(Remap(B::Triangle), 0.7232, 0.2885, 0.0242),
            circle(Remap(B::Circle), 0.7742, 0.3846, 0.0242),
            circle(Remap(B::Cross), 0.7232, 0.4808, 0.0242),
            circle(Remap(B::Square), 0.6722, 0.3846, 0.0242),
            (Remap(B::DpadUp), [0.258, 0.276, 0.041, 0.080]),
            (Remap(B::DpadRight), [0.294, 0.347, 0.042, 0.077]),
            (Remap(B::DpadDown), [0.258, 0.416, 0.041, 0.080]),
            (Remap(B::DpadLeft), [0.220, 0.347, 0.042, 0.077]),
            (Remap(B::Create), [0.3435, 0.2170, 0.0250, 0.0720]),
            (Remap(B::Options), [0.6315, 0.2170, 0.0250, 0.0720]),
        ]
    } else {
        [
            (target(Triggers, B::L1), [0.239, 0.135, 0.103, 0.056]),
            (target(Triggers, B::R1), [0.658, 0.135, 0.103, 0.056]),
            // The DualSense light strips flank the touch surface.
            (Lighting, [0.351, 0.143, 0.298, 0.278]),
            (target(Touchpad, B::Touchpad), [0.380, 0.143, 0.240, 0.278]),
            circle(target(Sticks, B::L3), 0.3875, 0.5554, 0.0475),
            circle(target(Sticks, B::R3), 0.6125, 0.5554, 0.0475),
            circle(Remap(B::Triangle), 0.7195, 0.2735, 0.0235),
            circle(Remap(B::Circle), 0.7700, 0.3719, 0.0235),
            circle(Remap(B::Cross), 0.7192, 0.4694, 0.0235),
            circle(Remap(B::Square), 0.6680, 0.3712, 0.0235),
            (Remap(B::DpadUp), [0.260, 0.255, 0.044, 0.085]),
            (Remap(B::DpadRight), [0.298, 0.333, 0.045, 0.081]),
            (Remap(B::DpadDown), [0.258, 0.402, 0.044, 0.086]),
            (Remap(B::DpadLeft), [0.219, 0.330, 0.045, 0.080]),
            (Remap(B::Create), [0.3245, 0.1945, 0.0222, 0.0645]),
            (Remap(B::Options), [0.6533, 0.1945, 0.0222, 0.0645]),
        ]
    };
    zones
        .into_iter()
        .filter(move |(zone, _)| !picker || *zone != Lighting)
        .chain((!ds4).then_some((Remap(B::MicMute), [0.4795, 0.6065, 0.0410, 0.0310])))
        .chain(
            [
                (Remap(B::L2), [0.030, 0.040, 0.062, 0.775]),
                (Remap(B::R2), [0.908, 0.040, 0.062, 0.775]),
            ]
            .into_iter()
            .filter(move |_| picker),
        )
}

impl ActivePage {
    fn highlight_zone(self) -> HighlightZone {
        match self {
            Self::Sticks => HighlightZone::Sticks,
            Self::Triggers => HighlightZone::Triggers,
            Self::Lighting => HighlightZone::Lighting,
            _ => HighlightZone::None,
        }
    }

    /// Which controller stage the page shows at the top of the canvas: the live 3D model on
    /// the Motion page, the flat 2D drawing on the other controller pages.
    fn stage_kind(self) -> StageKind {
        match self {
            Self::Buttons => StageKind::None, // The input picker owns the preview.
            Self::Motion => StageKind::Orbit,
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
                | Self::Buttons
                | Self::Motion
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
enum ActiveSlider {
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
}

/// Longest Bluetooth idle timeout the slider offers (0 = off).
const BT_IDLE_MAX_MINS: u16 = 60;

const HAIR_TRIGGER_STEPS: [(&str, u8); 4] =
    [("Full", 255), ("75%", 190), ("50%", 128), ("25%", 64)];

const SENSITIVITY_STEPS: [(&str, f32); 4] =
    [("0.5x", 0.5), ("1.0x", 1.0), ("1.5x", 1.5), ("2.0x", 2.0)];

fn trigger_preset_desc(preset: TriggerPreset) -> &'static str {
    match preset {
        TriggerPreset::Off => "No motorized resistance",
        TriggerPreset::Soft => "Light continuous spring tension",
        TriggerPreset::Rigid => "Firm continuous spring tension",
        TriggerPreset::Weapon => "Crisp snap-break wall halfway down",
        TriggerPreset::Bow => "Progressive draw tension with string snap-back",
        TriggerPreset::Slope => "Smoothly ramping resistance across travel",
        TriggerPreset::Pulse => "Rapid rhythmic vibration feedback",
        TriggerPreset::Machine => "Dual-amplitude automatic weapon cycling",
        TriggerPreset::Galloping => "Rhythmic dual-pulse galloping cadence",
        TriggerPreset::Custom => "Custom adaptive trigger parameters",
    }
}

fn fmt_hms(secs: u32) -> String {
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    format!("{h:02}:{m:02}:{s:02}")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RemapPanel {
    Input,
    Output,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RemapCaptureTarget {
    Input,
    Output,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActionTab {
    Off,
    Hotkey,
    Media,
    Macro,
}

fn remove_macro_step(
    mut steps: [MacroStep; MAX_MACRO_STEPS],
    len: u8,
    idx: usize,
) -> ButtonAction {
    let n = (len as usize).min(MAX_MACRO_STEPS);
    if idx >= n {
        return if n == 0 {
            ButtonAction::None
        } else {
            ButtonAction::Macro {
                steps,
                len: n as u8,
            }
        };
    }
    for i in idx..n - 1 {
        steps[i] = steps[i + 1];
    }
    steps[n - 1] = MacroStep::default();
    let next_len = n - 1;
    if next_len == 0 {
        ButtonAction::None
    } else {
        ButtonAction::Macro {
            steps,
            len: next_len as u8,
        }
    }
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
        BatteryStatus::Discharging => format!("{tr} · Battery {pct}%"),
        BatteryStatus::Charging => format!("{tr} · Battery {pct}% (Charging)"),
        BatteryStatus::Full => format!("{tr} · Battery 100% (Full)"),
        BatteryStatus::TempOrVoltageError => format!("{tr} · Battery error"),
        BatteryStatus::Unknown => tr.to_owned(),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TriggerDropdown {
    Left,
    Right,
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
    Motion {
        /// Canonicalized unit quaternion quantized to 1/2048 (~0.03° resolution).
        orientation_q: [i16; 4],
        gyro_x10: [i32; 3],
        accel_x100: [i32; 3],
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

/// Zero-allocation digest of all live telemetry fields visibly rendered on the current page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct UiVisibleDigest {
    page: ActivePage,
    selected_idx: usize,
    show_raw_sticks: bool,
    sidebar_count: usize,
    sidebar: [SidebarEntryDigest; DIGEST_MAX_SIDEBAR],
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
        (ActivePage::Motion, Some(s)) => PageExtraDigest::Motion {
            orientation_q: quantize_orientation(s.orientation),
            gyro_x10: s.gyro_dps.map(|v| (v * 10.0).round() as i32),
            accel_x100: s.accel_g.map(|v| (v * 100.0).round() as i32),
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

    UiVisibleDigest {
        page,
        selected_idx,
        show_raw_sticks,
        sidebar_count: snapshots.len(),
        sidebar,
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

fn check_notifications_for(
    config: &AppConfig,
    snapshots: &[TelemetrySnapshot],
    edit_mac: [u8; 6],
    known_sessions: &mut HashMap<u64, KnownSessionInfo>,
    low_battery_notified: &mut HashSet<u64>,
    tray: Option<&SystemTray>,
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
                    });
                } else if let Some(tray) = tray {
                    let model = crate::protocol::constants::model_name(snap.product_id);
                    let body = format_connected_notification_body(
                        snap.transport,
                        snap.battery_percent,
                        snap.battery_status,
                    );
                    tray.show_notification(format!("{model} Connected"), body, false);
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
                });
            } else if let Some(tray) = tray {
                let model = crate::protocol::constants::model_name(info.product_id);
                let tr = match info.transport {
                    Transport::Usb => "USB",
                    Transport::Bluetooth => "Bluetooth",
                };
                tray.show_notification(format!("{model} Disconnected"), tr, false);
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
                    });
                } else if let Some(tray) = tray {
                    let model = crate::protocol::constants::model_name(snap.product_id);
                    tray.show_notification(
                        format!("{model} Low Battery ({}%)", snap.battery_percent),
                        "Connect USB to charge your controller",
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
        check_notifications_for(
            &self.config,
            &self.snapshots,
            edit_mac,
            &mut self.known_sessions,
            &mut self.low_battery_notified,
            self.tray.as_ref(),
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
    /// Page switched away from and when, while its transition animates.
    page_transition: Option<(ActivePage, Instant)>,
    show_raw_sticks: bool,
    selected_remap_src: RemappableButton,
    remap_panel: Option<RemapPanel>,
    remap_action_tab: Option<ActionTab>,
    show_common_keys: bool,
    /// Profile shown on the Profiles page (`None`: the active one).
    profile_view: Option<String>,
    /// Open game picker on the Profiles page.
    game_picker: Option<profiles_page::GamePicker>,
    /// Profile whose Delete was clicked once and now asks to confirm.
    confirm_delete: Option<String>,
    /// Top bar profile menu: open, and when it last closed (its outside-click is also
    /// the trigger's click, which must not reopen it).
    topbar_profiles_open: bool,
    settings_tab: SettingsTab,
    topbar_profiles_closed_at: Option<Instant>,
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
    open_trigger_dropdown: Option<TriggerDropdown>,
    trigger_dropdown_bounds: Rc<RefCell<[Bounds<Pixels>; 2]>>,
    open_turbo_dropdown: bool,
    turbo_dropdown_bounds: Rc<RefCell<Bounds<Pixels>>>,
    remap_dropdown_bounds: Rc<RefCell<[Bounds<Pixels>; 2]>>,
    capturing_turbo_button: Option<u16>,
    capturing_remap_button: Option<(RemapCaptureTarget, u32)>,
    auto_deadzone: Option<AutoDeadzoneState>,
    picker_hsv: (f32, f32, f32),
    main_scroll: ScrollHandle,
    /// Root focus target; key-down events reach the hotkey recorder through it on platforms
    /// without global key-state polling (see [`KEY_EVENT_HOTKEY_RECORDING`]).
    focus_handle: FocusHandle,
    /// Left button went down on the custom titlebar; the next drag starts a compositor move
    /// (client-side decorations only).
    titlebar_move_pending: bool,
    _window_activation_sub: Subscription,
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
        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle);
        let initial_window_active = window.is_window_active();

        let mut this = Self {
            engine,
            engine_error,
            status_notice: None,
            status_notice_expires_at: None,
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
            page_transition: None,
            show_raw_sticks: false,
            selected_remap_src: RemappableButton::Cross,
            remap_panel: None,
            remap_action_tab: None,
            show_common_keys: false,
            profile_view: None,
            game_picker: None,
            confirm_delete: None,
            topbar_profiles_open: false,
            settings_tab: SettingsTab::General,
            topbar_profiles_closed_at: None,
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
            open_trigger_dropdown: None,
            trigger_dropdown_bounds: Rc::new(RefCell::new([Bounds::default(); 2])),
            open_turbo_dropdown: false,
            turbo_dropdown_bounds: Rc::new(RefCell::new(Bounds::default())),
            remap_dropdown_bounds: Rc::new(RefCell::new([Bounds::default(); 2])),
            capturing_turbo_button: None,
            capturing_remap_button: None,
            auto_deadzone: None,
            picker_hsv: initial_hsv,
            main_scroll: ScrollHandle::new(),
            focus_handle,
            titlebar_move_pending: false,
            _window_activation_sub: window_activation_sub,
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
                    let remap_capture_changed = view.poll_remap_button_capture(cx);
                    let auto_dz_changed = view.poll_auto_deadzone(cx);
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
                            || remap_capture_changed
                            || auto_dz_changed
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
        if self.capturing_turbo_button.is_some()
            || self.capturing_remap_button.is_some()
            || self.auto_deadzone.is_some()
        {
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
        self.open_turbo_dropdown = false;
        self.remap_panel = None;
        self.capturing_remap_button = None;
        self.recording_hotkey = None;
        if self.capturing_turbo_button.is_some() {
            self.capturing_turbo_button = None;
            cx.notify();
            return;
        }
        let Some(snap) = self.selected_snapshot().copied().filter(|s| s.active) else {
            self.set_status_notice("Connect a controller first", Some(NOTICE_ERROR_TTL));
            cx.notify();
            return;
        };
        self.capturing_turbo_button = Some(turbo_targets_pressed_mask(&snap));
        window.focus(&self.focus_handle);
        cx.notify();
    }

    /// Starts or cancels listening for a physical controller button press for Input or Send as.
    fn toggle_remap_button_capture(
        &mut self,
        target: RemapCaptureTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_turbo_dropdown = false;
        self.remap_panel = None;
        self.capturing_turbo_button = None;
        self.recording_hotkey = None;
        if self
            .capturing_remap_button
            .is_some_and(|(cur, _)| cur == target)
        {
            self.capturing_remap_button = None;
            cx.notify();
            return;
        }
        let Some(snap) = self.selected_snapshot().copied().filter(|s| s.active) else {
            self.set_status_notice("Connect a controller first", Some(NOTICE_ERROR_TTL));
            cx.notify();
            return;
        };
        self.capturing_remap_button = Some((target, all_buttons_pressed_mask(&snap)));
        window.focus(&self.focus_handle);
        cx.notify();
    }

    fn poll_remap_button_capture(&mut self, cx: &mut Context<Self>) -> bool {
        let Some((target, prev_mask)) = self.capturing_remap_button else {
            return false;
        };
        if self.page != ActivePage::Buttons {
            self.capturing_remap_button = None;
            return true;
        }
        let Some(snap) = self.selected_snapshot().copied().filter(|s| s.active) else {
            self.capturing_remap_button = None;
            self.set_status_notice("Controller disconnected", Some(NOTICE_ERROR_TTL));
            return true;
        };
        let cur_mask = all_buttons_pressed_mask(&snap);
        self.capturing_remap_button = Some((target, cur_mask));
        let Some(btn) = detect_newly_pressed_button(prev_mask, cur_mask) else {
            return false;
        };
        self.capturing_remap_button = None;
        let btn_name = if snap.is_ds4() && btn == RemappableButton::Create {
            "Share"
        } else {
            btn.label()
        };
        match target {
            RemapCaptureTarget::Input => {
                self.select_remap_button(btn);
                self.set_status_notice(format!("Selected {btn_name}"), Some(NOTICE_TTL));
            }
            RemapCaptureTarget::Output => {
                let src = self.selected_remap_src;
                let profile = self.config.settings_for(self.edit_mac());
                if src == RemappableButton::MicMute && profile.mic_button_controls_windows_mic {
                    return true;
                }
                let src_name = if snap.is_ds4() && src == RemappableButton::Create {
                    "Share"
                } else {
                    src.label()
                };
                self.config
                    .settings_mut_for(self.edit_mac())
                    .button_map
                    .set(src, btn);
                self.commit_config(cx);
                self.set_status_notice(
                    format!("Mapped {src_name} → {btn_name}"),
                    Some(NOTICE_TTL),
                );
            }
        }
        true
    }

    fn poll_turbo_button_capture(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(prev_mask) = self.capturing_turbo_button else {
            return false;
        };
        if self.page != ActivePage::Buttons {
            self.capturing_turbo_button = None;
            return true;
        }
        let Some(snap) = self.selected_snapshot().copied().filter(|s| s.active) else {
            self.capturing_turbo_button = None;
            self.set_status_notice("Controller disconnected", Some(NOTICE_ERROR_TTL));
            return true;
        };
        let cur_mask = turbo_targets_pressed_mask(&snap);
        self.capturing_turbo_button = Some(cur_mask);
        if let Some(btn) = detect_newly_pressed_turbo_target(prev_mask, cur_mask) {
            self.capturing_turbo_button = None;
            self.config.settings_mut_for(self.edit_mac()).turbo.target = btn;
            self.commit_config(cx);
            self.set_status_notice(
                format!("Turbo button set to {}", btn.label()),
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
        self.capturing_remap_button = None;
        self.open_turbo_dropdown = false;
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
        if ev.keystroke.key.eq_ignore_ascii_case("escape")
            && (self.auto_deadzone.is_some()
                || self.capturing_turbo_button.is_some()
                || self.capturing_remap_button.is_some()
                || self.open_turbo_dropdown
                || self.open_trigger_dropdown.is_some()
                || (self.remap_panel.is_some() && self.recording_hotkey.is_none()))
        {
            if self.auto_deadzone.take().is_some() {
                self.set_status_notice("Auto deadzone cancelled", Some(NOTICE_TTL));
            }
            if self.capturing_turbo_button.take().is_some()
                || self.capturing_remap_button.take().is_some()
            {
                self.set_status_notice("Button selection cancelled", Some(NOTICE_TTL));
            }
            self.open_turbo_dropdown = false;
            self.open_trigger_dropdown = None;
            self.remap_panel = None;
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if cfg!(any(target_os = "linux", target_os = "macos"))
            && self.recording_hotkey.is_none()
            && (if cfg!(target_os = "macos") {
                ev.keystroke.modifiers.platform
            } else {
                ev.keystroke.modifiers.control
            })
            && !ev.keystroke.modifiers.alt
            && !ev.keystroke.modifiers.shift
            && ev.keystroke.key.eq_ignore_ascii_case("q")
        {
            cx.stop_propagation();
            self.quit_app(cx);
            return;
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
                self.set_status_notice("Hotkey recording cancelled", Some(NOTICE_TTL));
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
                        self.remap_action_tab = None;
                        self.show_common_keys = false;
                        self.commit_config(cx);
                        self.set_status_notice(
                            format!("Bound {} → {label}", src.label()),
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
                                .settings_mut_for(self.edit_mac())
                                .action_map
                                .set(src, ButtonAction::Macro { steps, len: len as u8 });
                            self.remap_action_tab = None;
                            self.commit_config(cx);
                            self.set_status_notice(
                                format!("Added macro step {len}: {label} to {}", src.label()),
                                Some(NOTICE_TTL),
                            );
                        } else {
                            self.set_status_notice(
                                "Macro is full (max 8 steps)",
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
        }
    }

    fn show_connection_popup(&mut self, payload: ToastPayload, _cx: &mut Context<Self>) {
        show_toast_popup(payload);
    }

    fn check_notifications(&mut self, _cx: &mut Context<Self>) {
        let edit_mac = self.edit_mac();
        check_notifications_for(
            &self.config,
            &self.snapshots,
            edit_mac,
            &mut self.known_sessions,
            &mut self.low_battery_notified,
            self.tray.as_ref(),
        );
    }

    fn set_status_notice(&mut self, msg: impl Into<String>, ttl: Option<Duration>) {
        self.status_notice = Some(msg.into());
        self.status_notice_expires_at = ttl.map(|d| Instant::now() + d);
    }

    fn clear_status_notice(&mut self) {
        self.status_notice = None;
        self.status_notice_expires_at = None;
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
        if let Some(engine) = &self.engine {
            engine.apply_config(&self.config);
        }
        if let Err(err) = save_config(&self.config) {
            self.set_status_notice(format!("Failed to save config: {err}"), Some(NOTICE_ERROR_TTL));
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
                platform_text::CLOAK_UNAVAILABLE_NOTICE,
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
                        format!("{}: {e}", platform_text::CLOAK_ERROR_PREFIX),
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
                    "No system tray detected — window minimized instead",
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
                            "Bluetooth controller disconnected",
                            Some(NOTICE_TTL),
                        ),
                        Err(e) => self.set_status_notice(
                            format!("Bluetooth disconnect failed: {e}"),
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
            self.update_status_text = Some("Checking GitHub Releases…".to_owned());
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
                self.update_status_text = Some(format!("DSMaster v{ver} is available"));
                if manual {
                    self.set_status_notice(format!("Update available: v{ver}"), Some(NOTICE_TTL));
                }
            }
            UpdateCheckOutcome::UpToDate => {
                self.available_update = None;
                self.update_status_text = Some("Up to date".to_owned());
                if manual {
                    self.set_status_notice(
                        format!("DSMaster v{CURRENT_VERSION} is up to date"),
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
        self.update_status_text = Some(format!("Downloading DSMaster v{ver}…"));
        self.set_status_notice(format!("Downloading DSMaster v{ver}..."), None);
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
                self.update_status_text = Some(format!("Downloading DSMaster v{ver}…"));
                self.set_status_notice(format!("Downloading DSMaster v{ver}..."), None);
            }
            UpdateInstallPhase::Verifying => {
                self.last_update_phase = Some(UpdateInstallPhase::Verifying);
                self.update_status_text = Some(format!("Verifying SHA-256 checksum for v{ver}…"));
                self.set_status_notice(format!("Verifying DSMaster v{ver} checksum..."), None);
            }
            UpdateInstallPhase::Extracting => {
                self.last_update_phase = Some(UpdateInstallPhase::Extracting);
                self.update_status_text = Some(format!("Extracting DSMaster v{ver}…"));
                self.set_status_notice(format!("Extracting DSMaster v{ver}..."), None);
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
                            format!("Update failed: {err}"),
                            Some(NOTICE_ERROR_TTL),
                        );
                    }
                }
            }
            UpdateInstallPhase::Failed(err) => {
                self.update_install = None;
                self.last_update_phase = None;
                self.update_status_text = Some(err.clone());
                self.set_status_notice(format!("Update failed: {err}"), Some(NOTICE_ERROR_TTL));
            }
        }
        true
    }

    fn update_install_label(&self) -> Option<&'static str> {
        self.update_install.as_ref().map(|job| match job.phase() {
            UpdateInstallPhase::Downloading => "Downloading…",
            UpdateInstallPhase::Verifying => "Verifying…",
            UpdateInstallPhase::Extracting => "Extracting…",
            UpdateInstallPhase::ReadyToRestart(_) => "Restarting…",
            UpdateInstallPhase::Failed(_) => "Failed",
        })
    }

    fn render_update_banner(&self, cx: &mut Context<Self>) -> Option<Div> {
        if self.page == ActivePage::Settings || self.update_banner_dismissed {
            return None;
        }
        let release = self.available_update.as_ref()?;
        let ver = release.version.clone();
        let release_url = release.release_url.clone();
        let active_phase = self.update_install_label();

        let action_btn = if let Some(label) = active_phase {
            div()
                .h(px(32.0))
                .px_3()
                .rounded(px(8.0))
                .bg(color(SURFACE_ALT))
                .border_1()
                .border_color(color(BORDER_STRONG))
                .flex()
                .items_center()
                .text_size(px(13.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(color(ACCENT))
                .whitespace_nowrap()
                .child(label)
                .into_any_element()
        } else {
            div()
                .id("upd-banner-install")
                .h(px(32.0))
                .px_3()
                .rounded(px(8.0))
                .bg(color(ACCENT_SOLID))
                .border_1()
                .border_color(color(ACCENT_SOLID))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(13.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(color(ACCENT_FG))
                .whitespace_nowrap()
                .cursor_pointer()
                .hover(|s| {
                    s.bg(color(ACCENT_SOLID_HOVER))
                        .border_color(color(ACCENT_SOLID_HOVER))
                })
                .child("Update & restart")
                .on_click(cx.listener(|this, _, _, cx| {
                    this.start_update_install(cx);
                }))
                .into_any_element()
        };

        let mut actions = div()
            .flex()
            .items_center()
            .gap_2()
            .flex_shrink_0()
            .child(
                subtle_button("upd-banner-notes", "Release notes").on_click(cx.listener(
                    move |this, _, _, cx| {
                        if let Err(err) = open_release_url(&release_url) {
                            this.set_status_notice(err, Some(NOTICE_ERROR_TTL));
                            cx.notify();
                        }
                    },
                )),
            )
            .child(action_btn);

        if active_phase.is_none() {
            actions = actions.child(
                subtle_button("upd-banner-later", "Later").on_click(cx.listener(
                    |this, _, _, cx| {
                        this.update_banner_dismissed = true;
                        cx.notify();
                    },
                )),
            );
        }

        Some(
            div()
                .px_4()
                .py_3()
                .rounded(px(10.0))
                .bg(color(SURFACE))
                .border_1()
                .border_color(color(BORDER_STRONG))
                .flex()
                .items_center()
                .justify_between()
                .gap_4()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .min_w(px(0.0))
                        .child(
                            div()
                                .size(px(8.0))
                                .rounded_full()
                                .bg(color(ACCENT))
                                .flex_shrink_0(),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(color(TEXT))
                                        .child(format!("DSMaster v{ver} is available")),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(color(TEXT_MUTED))
                                        .child(format!(
                                            "Installed: v{CURRENT_VERSION} · Verified via GitHub Releases SHA-256"
                                        )),
                                ),
                        ),
                )
                .child(actions),
        )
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

    /// First-run prompt (Linux) to install the device permission rules, without which the
    /// controller cannot be hidden, its touchpad keeps moving the cursor and virtual
    /// controllers may be unavailable. Shown on the Quick settings page until set up or
    /// dismissed; Settings keeps the same action.
    fn render_setup_banner(&self, cx: &mut Context<Self>) -> Option<Div> {
        let all_ready = self.vigem_available && self.hidhide_available && self.vds_available;
        let installing = self.driver_install.as_ref().map(DriverInstallJob::phase);
        if !cfg!(target_os = "linux")
            || self.page != ActivePage::QuickSettings
            || self.config.setup_prompt_dismissed
            || (all_ready && installing.is_none())
        {
            return None;
        }

        let mut actions = div().flex().items_center().gap_2().flex_shrink_0();
        if let Some(phase) = &installing {
            actions = actions.child(
                div()
                    .h(px(32.0))
                    .px_3()
                    .rounded(px(8.0))
                    .bg(color(SURFACE_ALT))
                    .border_1()
                    .border_color(color(BORDER_STRONG))
                    .flex()
                    .items_center()
                    .text_size(px(13.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(color(ACCENT))
                    .whitespace_nowrap()
                    .child(match phase {
                        DriverInstallPhase::RunningInstaller => "Waiting for your password…",
                        _ => "Setting up…",
                    }),
            );
        } else {
            actions = actions
                .child(
                    div()
                        .id("setup-banner-run")
                        .h(px(32.0))
                        .px_3()
                        .rounded(px(8.0))
                        .bg(color(ACCENT_SOLID))
                        .border_1()
                        .border_color(color(ACCENT_SOLID))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(color(ACCENT_FG))
                        .whitespace_nowrap()
                        .cursor_pointer()
                        .hover(|s| {
                            s.bg(color(ACCENT_SOLID_HOVER))
                                .border_color(color(ACCENT_SOLID_HOVER))
                        })
                        .child("Set up (asks for your password)")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.setup_banner_note = None;
                            this.start_driver_install(DriverKind::VigemBus, cx);
                        })),
                )
                .child(
                    subtle_button("setup-banner-later", "Not now").on_click(cx.listener(
                        |this, _, _, cx| {
                            this.config.setup_prompt_dismissed = true;
                            this.commit_config(cx);
                        },
                    )),
                );
        }

        let (dot, detail) = match &self.setup_banner_note {
            Some(note) if installing.is_none() => (WARN, note.clone()),
            _ => (
                ACCENT,
                "Let DSMaster manage your controller: hide it from games while emulating, stop \
                 the touchpad moving the mouse, and create virtual controllers."
                    .to_owned(),
            ),
        };

        Some(Self::banner_frame(
            dot,
            "Finish setting up controller access",
            detail,
            actions,
        ))
    }

    /// First-run offer to bring over the user's DSX profiles. Answering either way saves the
    /// config, so it is only asked once.
    fn render_dsx_import_banner(&self, cx: &mut Context<Self>) -> Option<Div> {
        self.dsx_import_offer.as_ref()?;
        let actions = div()
            .flex()
            .items_center()
            .gap_2()
            .flex_shrink_0()
            .child(
                div()
                    .id("dsx-import-yes")
                    .h(px(32.0))
                    .px_3()
                    .rounded(px(8.0))
                    .bg(color(ACCENT_SOLID))
                    .border_1()
                    .border_color(color(ACCENT_SOLID))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(13.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(color(ACCENT_FG))
                    .whitespace_nowrap()
                    .cursor_pointer()
                    .hover(|s| {
                        s.bg(color(ACCENT_SOLID_HOVER))
                            .border_color(color(ACCENT_SOLID_HOVER))
                    })
                    .child("Import")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.dsx_import_offer = None;
                        this.import_profiles_from_dsx(cx);
                    })),
            )
            .child(
                subtle_button("dsx-import-no", "Not now").on_click(cx.listener(
                    |this, _, _, cx| {
                        this.dsx_import_offer = None;
                        this.commit_config(cx);
                    },
                )),
            );
        Some(Self::banner_frame(
            ACCENT,
            "Import your DSX profiles?",
            "DSX is installed. Bring its profiles, lighting, triggers and game links into \
             DSMaster."
                .to_owned(),
            actions,
        ))
    }

    fn banner_frame(dot: u32, title: &'static str, detail: String, actions: Div) -> Div {
        div()
            .px_4()
            .py_3()
            .rounded(px(10.0))
            .bg(color(SURFACE))
            .border_1()
            .border_color(color(BORDER_STRONG))
            .flex()
            .items_center()
            .justify_between()
            .gap_4()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .min_w(px(0.0))
                    .child(
                        div()
                            .size(px(8.0))
                            .rounded_full()
                            .bg(color(dot))
                            .flex_shrink_0(),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .min_w(px(0.0))
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(color(TEXT))
                                    .child(title),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(color(if dot == WARN { WARN } else { TEXT_MUTED }))
                                    .child(detail),
                            ),
                    ),
            )
            .child(actions)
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

        if let Some(engine) = &self.engine {
            engine.apply_config(&self.config);
        }
        cx.notify();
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
        while self
            .config
            .profiles
            .iter()
            .any(|p| p.name == format!("Profile {n}"))
        {
            n += 1;
        }
        let name = format!("Profile {n}");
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

    fn render_slider_row(
        &self,
        title: &'static str,
        value_label: String,
        ratio: f32,
        fill_color: u32,
        slider: ActiveSlider,
        cx: &mut Context<Self>,
    ) -> Div {
        self.render_slider_row_range(title, value_label, ratio, "0%", "35%", fill_color, slider, cx)
    }

    #[allow(clippy::too_many_arguments)]
    fn render_slider_row_range(
        &self,
        title: &'static str,
        value_label: String,
        ratio: f32,
        min_label: &'static str,
        max_label: &'static str,
        fill_color: u32,
        slider: ActiveSlider,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut col = div().flex().flex_col().gap_1();
        if !title.is_empty() {
            col = col.child(
                div()
                    .text_size(px(13.0))
                    .font_weight(FontWeight::NORMAL)
                    .text_color(color(TEXT_SECONDARY))
                    .child(title),
            );
        }
        col.child(
                div()
                    .flex()
                    .items_start()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w(px(0.0))
                            .gap_1()
                            .child(
                                slider_bar(
                                    ratio,
                                    fill_color,
                                    slider.slot(),
                                    Rc::clone(&self.slider_bounds),
                                )
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                        this.start_slider_drag(slider, ev.position.x, cx);
                                    }),
                                ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .px_1()
                                    .text_xs()
                                    .text_color(color(TEXT_MUTED))
                                    .child(min_label)
                                    .child(max_label),
                            ),
                    )
                    .child(
                        div()
                            .w(px(56.0))
                            .h(px(28.0))
                            .rounded(px(6.0))
                            .bg(color(WELL_BG))
                            .border_1()
                            .border_color(color(BORDER))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(13.0))
                            .font_weight(FontWeight::NORMAL)
                            .text_color(color(TEXT))
                            .flex_shrink_0()
                            .child(value_label),
                    ),
            )
    }

    /// Custom frameless dark Windows 11 titlebar (`#101214`, 40px tall, zero status dots).
    /// Windows uses native caption hit-testing; Linux with client-side decorations handles
    /// move / maximize / window menu / buttons itself and hides the buttons under SSD.
    fn render_titlebar(&self, frame: WindowFrame, window: &Window, cx: &mut Context<Self>) -> Div {
        let low_batt_msg = self.selected_snapshot().and_then(|s| {
            if !self.handles.is_empty()
                && is_low_battery_alert(&self.config.settings_for(self.edit_mac()), s.battery_percent, s.battery_status)
            {
                Some(format!("Low battery: {}%", s.battery_percent))
            } else {
                None
            }
        });
        let notice = self
            .engine_error
            .as_ref()
            .map(|e| (e.clone(), DANGER, DANGER_SURFACE, DANGER_BORDER))
            .or_else(|| {
                self.status_notice
                    .as_ref()
                    .map(|n| (n.clone(), WARN, WARN_SURFACE, WARN_BORDER))
            })
            .or_else(|| low_batt_msg.map(|m| (m, WARN, WARN_SURFACE, WARN_BORDER)));

        let title = div()
            .text_sm()
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(color(TEXT))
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

        let mut bar = div()
            .w_full()
            .h(px(40.0))
            .flex_shrink_0()
            .bg(color(RAIL_BG))
            .border_b_1()
            .border_color(color(BORDER))
            .when(frame.round_top_left(), |d| d.rounded_tl(radius))
            .when(frame.round_top_right(), |d| d.rounded_tr(radius))
            .flex()
            .items_center()
            .justify_between()
            .child(drag_area);

        if let Some((msg, col, bg_col, border_col)) = notice {
            bar = bar.child(
                div()
                    .px_3()
                    .h(px(28.0))
                    .mr_3()
                    .rounded(px(6.0))
                    .bg(color(bg_col))
                    .border_1()
                    .border_color(color(border_col))
                    .flex()
                    .items_center()
                    .text_size(px(13.0))
                    .text_color(color(col))
                    .whitespace_nowrap()
                    .child(msg),
            );
        }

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
        let mut min_btn = button("win-min", SURFACE_ALT).child(win_min_icon(TEXT_SECONDARY));
        let mut max_btn = button("win-max", SURFACE_ALT).child(win_max_icon(TEXT_SECONDARY));
        let mut close_btn = button("win-close", CLOSE_HOVER)
            .when(frame.round_top_right(), |d| d.rounded_tr(radius))
            .child(win_close_icon(TEXT_SECONDARY));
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

    /// Top profile & emulation bar (flat surface, quiet segmented tray, single primary CTA)
    fn close_topbar_profiles(&mut self, cx: &mut Context<Self>) {
        if self.topbar_profiles_open {
            self.topbar_profiles_open = false;
            self.topbar_profiles_closed_at = Some(Instant::now());
            cx.notify();
        }
    }

    /// The top bar's profile menu: every profile (checked: the selected controller's), then
    /// a way to the Profiles page.
    fn render_topbar_profile_menu(&self, current: &str, cx: &mut Context<Self>) -> impl IntoElement {
        let item = |id: (&'static str, usize)| {
            div()
                .id(id)
                .flex_shrink_0()
                .h(px(32.0))
                .px_2()
                .flex()
                .items_center()
                .justify_between()
                .gap_3()
                .rounded(px(6.0))
                .text_size(px(13.0))
                .cursor_pointer()
                .hover(|s| s.bg(color(SURFACE_HOVER)).text_color(color(TEXT)))
        };
        let mut list = div()
            .id("topbar-profile-list")
            .flex()
            .flex_col()
            .max_h(px(260.0))
            .overflow_y_scroll();
        for (i, p) in self.config.profiles.iter().enumerate() {
            let selected = p.name == current;
            let pick = p.name.clone();
            list = list.child(
                item(("topbar-profile-item", i))
                    .text_color(color(if selected { TEXT } else { TEXT_SECONDARY }))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_controller_profile(this.edit_mac(), Some(pick.clone()));
                        this.close_topbar_profiles(cx);
                        this.commit_config(cx);
                    }))
                    .child(div().whitespace_nowrap().child(p.name.clone()))
                    .when(selected, |d| d.child(check_icon(14.0, ACCENT))),
            );
        }
        deferred(
            div()
                .occlude()
                .absolute()
                .left_0()
                .min_w(px(220.0))
                .p_1()
                .rounded(px(8.0))
                .bg(color(RAIL_BG))
                .border_1()
                .border_color(color(BORDER_STRONG))
                .shadow(overlay_shadow())
                .on_mouse_down_out(cx.listener(|this, _, _, cx| this.close_topbar_profiles(cx)))
                .child(list)
                .child(div().h(px(1.0)).my_1().bg(color(BORDER)))
                .child(
                    item(("topbar-profile-manage", 0))
                        .text_color(color(TEXT_SECONDARY))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.page = ActivePage::Profiles;
                            this.close_topbar_profiles(cx);
                        }))
                        .child("Manage profiles"),
                )
                .with_animation(
                    "topbar-profile-menu-in",
                    Animation::new(Duration::from_millis(160)).with_easing(ease_out_quint()),
                    |el, t| el.opacity(t).top(px(42.0 - 6.0 * (1.0 - t))),
                ),
        )
        .with_priority(1)
    }

    fn render_top_profile_bar(&self, cx: &mut Context<Self>) -> Div {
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

        let mut left_group = div().flex().items_center().gap_3().min_w(px(0.0));

        let subtitle_text = if pinned {
            "This controller only".to_owned()
        } else if let [first, rest @ ..] = games {
            if rest.is_empty() {
                format!("Auto: {first}")
            } else {
                format!("Auto: {first} +{}", rest.len())
            }
        } else if self.config.profiles.len() == 1 {
            "1 profile".to_owned()
        } else {
            format!("{} profiles", self.config.profiles.len())
        };
        let prof_sub = div()
            .text_xs()
            .text_color(color(TEXT_MUTED))
            .whitespace_nowrap()
            .child(subtitle_text);

        let prof_trigger = div()
            .id("topbar-profile-btn")
            .flex()
            .items_center()
            .gap_3()
            .pr_2()
            .rounded(px(8.0))
            .cursor_pointer()
            .on_click(cx.listener(|this, _, _, cx| {
                let just_closed = this
                    .topbar_profiles_closed_at
                    .is_some_and(|t| t.elapsed() < Duration::from_millis(200));
                if !this.topbar_profiles_open && !just_closed {
                    this.topbar_profiles_open = true;
                    cx.notify();
                }
            }))
            .child(
                div()
                    .size(px(36.0))
                    .rounded(px(8.0))
                    .bg(color(SURFACE_ALT))
                    .border_1()
                    .border_color(color(BORDER))
                    .flex()
                    .items_center()
                    .justify_center()
                    .flex_shrink_0()
                    .child(gamepad_icon(16.0, TEXT_SECONDARY)),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(color(TEXT))
                            .whitespace_nowrap()
                            .child(shown.clone()),
                    )
                    .child(prof_sub),
            )
            .child(chevron_down_icon(14.0, TEXT_MUTED));

        left_group = left_group.child(
            div()
                .relative()
                .child(prof_trigger)
                .children(self.topbar_profiles_open.then(|| self.render_topbar_profile_menu(&shown, cx))),
        );

        // Center quiet segmented Emulation Mode switcher (nested 8px tray / 4px pad / 6px segment)
        let emu_group = div()
            .flex()
            .items_center()
            .gap_1()
            .p_1()
            .rounded(px(8.0))
            .bg(color(WELL_BG))
            .border_1()
            .border_color(color(BORDER))
            .child(
                segmented_button(
                    "top-emu-none",
                    "Passthrough",
                    profile.emulation == EmulationMode::None,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.set_emulation_mode(EmulationMode::None, cx);
                })),
            )
            .child(
                segmented_button(
                    "top-emu-x360",
                    "Xbox 360",
                    profile.emulation == EmulationMode::Xbox360,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.set_emulation_mode(EmulationMode::Xbox360, cx);
                })),
            )
            .child(
                segmented_button(
                    "top-emu-ds4",
                    "DualShock 4",
                    profile.emulation == EmulationMode::DualShock4,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.set_emulation_mode(EmulationMode::DualShock4, cx);
                })),
            )
            .child(
                segmented_button(
                    "top-emu-ds5",
                    "DualSense",
                    profile.emulation == EmulationMode::DualSense,
                )
                .tooltip(text_tooltip(if self.vds_available {
                    platform_text::VDS_TOOLTIP_READY
                } else {
                    platform_text::VDS_TOOLTIP_MISSING
                }))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.set_emulation_mode(EmulationMode::DualSense, cx);
                })),
            );

        // Right Cloak switch (compact recessed switch matching the rest of the UI)
        let cloak_ctrl = div()
            .h(px(36.0))
            .px_3()
            .rounded(px(8.0))
            .bg(color(WELL_BG))
            .border_1()
            .border_color(color(BORDER))
            .flex()
            .items_center()
            .gap_3()
            .flex_shrink_0()
            .child(
                div()
                    .text_size(px(13.0))
                    .text_color(color(if cloak_on { TEXT } else { TEXT_SECONDARY }))
                    .whitespace_nowrap()
                    .child("Cloak"),
            )
            .child(
                toggle_switch("top-cloak-sw", cloak_on)
                    .tooltip(text_tooltip(if cloak_on {
                        platform_text::CLOAK_TOOLTIP_ON
                    } else {
                        platform_text::CLOAK_TOOLTIP_OFF
                    }))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.toggle_cloak(cx);
                    })),
            );

        div()
            .w_full()
            .px_4()
            .py_3()
            .rounded(px(12.0))
            .bg(color(SURFACE))
            .border_1()
            .border_color(color(BORDER))
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_3()
            .child(left_group)
            .child(emu_group)
            .child(cloak_ctrl)
    }

    fn render_raw_output_toggle(&self, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .p_1()
                    .rounded(px(8.0))
                    .bg(color(WELL_BG))
                    .border_1()
                    .border_color(color(BORDER))
                    .child(
                        segmented_button("stage-out", "Processed", !self.show_raw_sticks).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.show_raw_sticks = false;
                                cx.notify();
                            }),
                        ),
                    )
                    .child(
                        segmented_button("stage-raw", "Raw input", self.show_raw_sticks).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.show_raw_sticks = true;
                                cx.notify();
                            }),
                        ),
                    ),
            )
    }

    /// `page` picks the highlight zone (it is the outgoing page while morphing into the 3D
    /// stage); `stage_h` is the drawing height (animated during page transitions).
    fn render_controller_stage(
        &self,
        page: ActivePage,
        stage_h: f32,
        selected: Option<(RemappableButton, Option<RemappableButton>)>,
        cx: &mut Context<Self>,
    ) -> Div {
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
        let gauge_lbl_col = if hl_trig { ACCENT } else { TEXT_MUTED };

        let stage_interactive = div()
            .relative()
            .w(px(stage_w))
            .h(px(stage_h))
            .flex_shrink_0()
            .child(virtual_dualsense(state, stage_h))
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
            .children(
                stage_zones(snap.is_ds4(), selected.is_some())
                    .enumerate()
                    .map(|(i, (zone, [x, y, w, h]))| {
                        use RemappableButton as B;
                        use StageZone::*;
                        let btn_name = |b: B| {
                            if snap.is_ds4() && b == B::Create {
                                "Share"
                            } else {
                                b.label()
                            }
                        };
                        let is_custom = |b: B| {
                            profile.button_map.get(b) != b
                                || !profile.action_map.get(b).is_none()
                                || (b == B::MicMute && profile.mic_button_controls_windows_mic)
                        };
                        let (target, label): (_, SharedString) = match zone {
                            Triggers => (ActivePage::Triggers, "Triggers & haptics".into()),
                            Sticks => (ActivePage::Sticks, "Sticks & curves".into()),
                            Lighting => (ActivePage::Lighting, "Lighting & LEDs".into()),
                            Touchpad => (ActivePage::Motion, "Touchpad & motion".into()),
                            Remap(src) => {
                                let name = btn_name(src);
                                let tip = if selected.is_some() && is_custom(src) {
                                    let dst = profile.button_map.get(src);
                                    let act = profile.action_map.get(src);
                                    let summary = if src == B::MicMute
                                        && profile.mic_button_controls_windows_mic
                                    {
                                        platform_text::SYS_MIC_BADGE.to_owned()
                                    } else if act.is_none() {
                                        btn_name(dst).to_owned()
                                    } else if dst == B::None {
                                        act.format_label()
                                    } else {
                                        format!("{} + {}", btn_name(dst), act.format_label())
                                    };
                                    format!("{name} → {summary}")
                                } else {
                                    format!("Remap {name}")
                                };
                                (ActivePage::Buttons, tip.into())
                            }
                        };
                        let pill_shape = matches!(
                            zone,
                            Sticks
                                | Remap(
                                    B::Triangle
                                        | B::Circle
                                        | B::Cross
                                        | B::Square
                                        | B::L3
                                        | B::R3
                                        | B::Create
                                        | B::Options
                                        | B::MicMute
                                )
                        );
                        let is_selected =
                            matches!(zone, Remap(s) if selected.is_some_and(|(sel, _)| sel == s));
                        let is_mapped_dst = matches!(
                            zone,
                            Remap(d) if selected.is_some_and(|(sel, dst)| dst == Some(d) && sel != d)
                        );
                        let is_other_custom = selected.is_some()
                            && !is_selected
                            && !is_mapped_dst
                            && matches!(zone, Remap(b) if is_custom(b));
                        div()
                            .id(("stage-zone", i))
                            .block_mouse_except_scroll()
                            .absolute()
                            .left(relative(x))
                            .top(relative(y))
                            .w(relative(w))
                            .h(relative(h))
                            .rounded(px(5.0))
                            .when(pill_shape, |d| d.rounded_full())
                            .when(is_selected, |d| {
                                d.border_2()
                                    .border_color(color(ACCENT_SOLID))
                                    .bg(color_alpha(ACCENT, 0x60))
                            })
                            .when(is_mapped_dst, |d| {
                                d.border_2()
                                    .border_color(color(SUCCESS))
                                    .bg(color_alpha(SUCCESS, 0x55))
                            })
                            .when(is_other_custom, |d| {
                                d.border_2()
                                    .border_color(color(WARN))
                                    .bg(color_alpha(WARN, 0x38))
                            })
                            .cursor_pointer()
                            .hover(|s| s.bg(color_alpha(ACCENT, 0x55)))
                            .tooltip(text_tooltip(label))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Remap(src) = zone {
                                    this.select_remap_button(src);
                                }
                                this.page = target;
                                cx.notify();
                            }))
                    }),
            );

        if selected.is_some() {
            return div().flex().justify_center().child(stage_interactive);
        }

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
                        .text_color(color(TEXT_MUTED))
                        .child(if snap.buttons.contains(DualSenseButtons::TOUCHPAD) {
                            "Touchpad pressed"
                        } else if snap.touch.iter().any(|p| p.active) {
                            "Touch detected"
                        } else {
                            "Select a zone to configure"
                        }),
                )
                .child(
                    div()
                        .text_size(px(13.0))
                        .text_color(color(TEXT_SECONDARY))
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
                        .text_color(color(TEXT_MUTED))
                        .child("Connect a controller over USB or Bluetooth"),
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
        let flat = frame.flat.filter(|l| l.opacity > 0.001).map(|l| {
            div()
                .absolute()
                .left(px(l.dx))
                .w_full()
                .top(px(l.top))
                .opacity(l.opacity)
                .child(self.render_controller_stage(flat_page, l.stage_h, None, cx))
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
                ))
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

    /// Page 1: Quick settings (Centerpiece DualSense + Asymmetric 3-card deck)
    fn render_quick_settings(&self, cx: &mut Context<Self>) -> Div {
        let profile = self.config.settings_for(self.edit_mac());
        let snap = self.selected_snapshot().copied();
        let s = snap.unwrap_or_default();
        let connected = snap.is_some();

        // Card 1: Adaptive triggers
        let trigger_dd_tile = |id: &'static str,
                               side: TriggerDropdown,
                               tag: &'static str,
                               preset: TriggerPreset,
                               cx: &mut Context<Self>| {
            let slot = match side {
                TriggerDropdown::Left => 0,
                TriggerDropdown::Right => 1,
            };
            let is_open = self.open_trigger_dropdown == Some(side);
            let bounds_store = Rc::clone(&self.trigger_dropdown_bounds);
            div()
                .id(id)
                .relative()
                .flex_1()
                .min_w(px(0.0))
                .px_3()
                .py_2()
                .rounded(px(8.0))
                .bg(color(WELL_BG))
                .border_1()
                .border_color(color(if is_open { ACCENT } else { BORDER }))
                .cursor_pointer()
                .hover(move |st| {
                    st.bg(color(SURFACE_ALT))
                        .border_color(color(if is_open { ACCENT } else { BORDER_STRONG }))
                })
                .tooltip(text_tooltip(trigger_preset_desc(preset)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.open_trigger_dropdown = if this.open_trigger_dropdown == Some(side) {
                        None
                    } else {
                        Some(side)
                    };
                    cx.notify();
                }))
                .child(
                    div().absolute().inset_0().child(
                        canvas(
                            move |bounds, _, _| {
                                bounds_store.borrow_mut()[slot] = bounds;
                            },
                            |_, _, _, _| {},
                        )
                        .size_full(),
                    ),
                )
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
                                        .text_color(color(TEXT_MUTED))
                                        .child(tag),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(color(TEXT_MUTED))
                                        .child(if is_open { "▴" } else { "▾" }),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(13.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(color(if profile.override_triggers {
                                    TEXT
                                } else {
                                    TEXT_SECONDARY
                                }))
                                .whitespace_nowrap()
                                .child(preset.label()),
                        ),
                )
        };

        let trigger_dd_row = div()
            .w_full()
            .flex()
            .gap_2()
            .child(trigger_dd_tile(
                "qs-l2-dd",
                TriggerDropdown::Left,
                "L2",
                profile.left_trigger_preset,
                cx,
            ))
            .child(trigger_dd_tile(
                "qs-r2-dd",
                TriggerDropdown::Right,
                "R2",
                profile.right_trigger_preset,
                cx,
            ));

        let trig_dz_pct = (profile.triggers.deadzone as f32 * 100.0 / 255.0).round() as u32;
        let trig_dz_slider = slider_bar(
            (trig_dz_pct as f32 / MAX_TRIGGER_DZ_PCT).clamp(0.0, 1.0),
            ACCENT,
            ActiveSlider::Trigger.slot(),
            Rc::clone(&self.slider_bounds),
        )
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                this.start_slider_drag(ActiveSlider::Trigger, ev.position.x, cx);
            }),
        );

        let hair_on = profile.triggers.hair_trigger < 255;
        let hair_label = if hair_on {
            format!(
                "{}%",
                (profile.triggers.hair_trigger as f32 * 100.0 / 255.0).round() as u32
            )
        } else {
            "Full".to_owned()
        };

        let triggers_card = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w(px(312.0))
            .gap_3()
            .p_4()
            .bg(color(SURFACE))
            .border_1()
            .border_color(color(BORDER))
            .rounded(px(12.0))
            .when(s.is_ds4(), |d| d.child("Triggers & rumble"))
            .when(!s.is_ds4(), |d| d.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .flex_shrink_0()
                            .min_h(px(24.0))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .child(
                                div()
                                    .text_base()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(color(TEXT))
                                    .child("Adaptive triggers"),
                            )
                            .child(override_toggle_with_label(
                                profile.override_triggers,
                                toggle_switch("qs-trig-override", profile.override_triggers)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let st = this.config.settings_mut_for(this.edit_mac());
                                        st.override_triggers = !st.override_triggers;
                                        this.commit_config(cx);
                                    })),
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .text_color(color(TEXT_MUTED))
                                    .child(if profile.override_triggers {
                                        "Independent motorized resistance on L2 and R2"
                                    } else {
                                        "Motors use native controller behavior"
                                    }),
                            )
                            .child(trigger_dd_row),
                    ),
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .pt_3()
                    .border_t_1()
                    .border_color(color(BORDER))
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
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_size(px(13.0))
                                            .text_color(color(TEXT_SECONDARY))
                                            .child("Trigger deadzone"),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(color(TEXT_MUTED))
                                            .child(format!("{trig_dz_pct}%")),
                                    ),
                            )
                            .child(div().w_full().flex().items_center().child(trig_dz_slider)),
                    )
                    .child(
                        div()
                            .h(px(24.0))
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
                                            .text_color(color(TEXT_SECONDARY))
                                            .child("Hair trigger"),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(color(TEXT_MUTED))
                                            .child(hair_label),
                                    ),
                            )
                            .child(toggle_switch("qs-hair-trig-sw", hair_on).on_click(
                                cx.listener(|this, _, _, cx| {
                                    let st = this.config.settings_mut_for(this.edit_mac());
                                    let next = if st.triggers.hair_trigger < 255 {
                                        255
                                    } else {
                                        64
                                    };
                                    st.triggers.hair_trigger = next;
                                    if !st.link_triggers {
                                        st.right_trigger_tuning.hair_trigger = next;
                                    }
                                    this.commit_config(cx);
                                }),
                            )),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .pt_3()
                    .border_t_1()
                    .border_color(color(BORDER))
                    .child(meter_row_with_width("L2 pull", 56.0, s.l2_analog, ACCENT))
                    .child(meter_row_with_width("R2 pull", 56.0, s.r2_analog, ACCENT)),
            );

        // Card 2: Lightbar & controls
        let custom_color_active =
            profile.override_lightbar && profile.lightbar_mode.uses_custom_color();
        let mut swatch_chips = div().w_full().flex().items_center().gap_2();
        for (name, rgb_val) in RGB_SWATCHES {
            let active = custom_color_active && profile.lightbar_rgb == rgb_val;
            let hex = rgb_to_u32(rgb_val);
            swatch_chips = swatch_chips.child(
                div()
                    .id(SharedString::from(format!("qs-rgb-{name}")))
                    .flex_1()
                    .h(px(24.0))
                    .rounded(px(6.0))
                    .bg(color(if hex == 0 { WELL_BG } else { hex }))
                    .border_2()
                    .border_color(color(if active { TEXT } else { BORDER_STRONG }))
                    .cursor_pointer()
                    .hover(|st| st.border_color(color(TEXT)))
                    .tooltip(text_tooltip(format!("Lightbar: {name}")))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let st = this.config.settings_mut_for(this.edit_mac());
                        st.set_custom_lightbar_rgb(rgb_val);
                        this.sync_picker_hsv();
                        this.commit_config(cx);
                    })),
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
            "Native".to_owned()
        } else if !custom_color_active {
            profile.lightbar_mode.label().to_owned()
        } else if active_lb_hex == 0 {
            "Off".to_owned()
        } else {
            format!(
                "#{:02X}{:02X}{:02X}",
                active_lb_rgb[0], active_lb_rgb[1], active_lb_rgb[2]
            )
        };
        let lb_label_is_hex = custom_color_active && active_lb_hex != 0;
        let lb_hex_el = div()
            .text_xs()
            .text_color(color(if lb_label_is_hex {
                TEXT_SECONDARY
            } else {
                TEXT_MUTED
            }))
            .child(active_lb_label);

        let qs_hue_bar = hue_slider_bar(
            self.picker_hsv.0,
            ActiveSlider::HueBar.slot(),
            Rc::clone(&self.slider_bounds),
        )
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                this.start_slider_drag(ActiveSlider::HueBar, ev.position.x, cx);
            }),
        );

        let mut mode_buttons = div()
            .flex_1()
            .min_w(px(0.0))
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2();
        for mode in LightbarMode::ALL {
            let active = profile.override_lightbar && profile.lightbar_mode == mode;
            mode_buttons = mode_buttons.child(
                pill_button(
                    SharedString::from(format!("qs-lb-mode-{}", mode.label())),
                    mode.label(),
                    active,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    let st = this.config.settings_mut_for(this.edit_mac());
                    st.override_lightbar = true;
                    st.lightbar_mode = mode;
                    this.commit_config(cx);
                })),
            );
        }
        let mode_row = div()
            .w_full()
            .flex()
            .items_start()
            .gap_2()
            .child(
                div()
                    .w(px(36.0))
                    .h(px(32.0))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .text_size(px(13.0))
                    .text_color(color(TEXT_MUTED))
                    .child("Mode"),
            )
            .child(mode_buttons);

        let gyro_on = profile.gyro_mode != GyroAimMode::Off;
        let lighting_card = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w(px(312.0))
            .gap_3()
            .p_4()
            .bg(color(SURFACE))
            .border_1()
            .border_color(color(BORDER))
            .rounded(px(12.0))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .flex_shrink_0()
                            .min_h(px(24.0))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .child(
                                div()
                                    .text_base()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(color(TEXT))
                                    .child("Lightbar & controls"),
                            )
                            .child(override_toggle_with_label(
                                profile.override_lightbar,
                                toggle_switch("qs-lb-override", profile.override_lightbar)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let st = this.config.settings_mut_for(this.edit_mac());
                                        st.override_lightbar = !st.override_lightbar;
                                        this.commit_config(cx);
                                    })),
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_3()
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
                                                            .text_color(color(TEXT_MUTED))
                                                            .child("Color"),
                                                    )
                                                    .child(
                                                        div()
                                                            .size(px(12.0))
                                                            .rounded(px(3.0))
                                                            .bg(color(if active_lb_hex == 0 {
                                                                WELL_BG
                                                            } else {
                                                                active_lb_hex
                                                            }))
                                                            .border_1()
                                                            .border_color(color(BORDER_STRONG)),
                                                    )
                                                    .child(lb_hex_el),
                                            )
                                            .child(
                                                div()
                                                    .id("qs-open-color-picker")
                                                    .px_2()
                                                    .py(px(2.0))
                                                    .rounded(px(6.0))
                                                    .bg(color(WELL_BG))
                                                    .border_1()
                                                    .border_color(color(BORDER))
                                                    .text_xs()
                                                    .text_color(color(TEXT_SECONDARY))
                                                    .cursor_pointer()
                                                    .hover(|st| {
                                                        st.bg(color(SURFACE_ALT))
                                                            .border_color(color(BORDER_STRONG))
                                                            .text_color(color(TEXT))
                                                    })
                                                    .tooltip(text_tooltip(
                                                        "Open full 2D color & RGB picker",
                                                    ))
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.page = ActivePage::Lighting;
                                                        cx.notify();
                                                    }))
                                                    .child("Custom"),
                                            ),
                                    )
                                    .child(swatch_chips)
                                    .child(qs_hue_bar),
                            )
                            .child(mode_row),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .pt_3()
                    .border_t_1()
                    .border_color(color(BORDER))
                    .child(
                        div()
                            .h(px(28.0))
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(color(TEXT_SECONDARY))
                                    .child("Touchpad mouse"),
                            )
                            .child(
                                toggle_switch("qs-tpmouse", profile.touchpad_mouse).on_click(
                                    cx.listener(|this, _, _, cx| {
                                        let st = this.config.settings_mut_for(this.edit_mac());
                                        st.touchpad_mouse = !st.touchpad_mouse;
                                        this.commit_config(cx);
                                    }),
                                ),
                            ),
                    )
                    .child(
                        div()
                            .h(px(28.0))
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(color(TEXT_SECONDARY))
                                    .child("Gyro aim"),
                            )
                            .child(
                                toggle_switch("qs-gyro-sw", gyro_on).on_click(cx.listener(
                                    |this, _, _, cx| {
                                        let st = this.config.settings_mut_for(this.edit_mac());
                                        st.gyro_mode = if st.gyro_mode == GyroAimMode::Off {
                                            GyroAimMode::HoldL2
                                        } else {
                                            GyroAimMode::Off
                                        };
                                        this.commit_config(cx);
                                    },
                                )),
                            ),
                    ),
            );

        // Card 3: Controller status
        let scan_label = if connected {
            format!("{:.0} Hz", s.polling_hz)
        } else {
            "Idle".to_owned()
        };
        let interval_label = if connected && s.polling_hz > 0.5 {
            format!("{:.1} ms interval", 1000.0 / s.polling_hz)
        } else if connected {
            "Measuring…".to_owned()
        } else {
            "Waiting for HID".to_owned()
        };
        let scan_val_el = div()
            .text_size(px(24.0))
            .font_weight(FontWeight::NORMAL)
            .text_color(color(if connected { ACCENT } else { TEXT_MUTED }))
            .child(scan_label);

        let interval_el = div()
            .text_size(px(13.0))
            .text_color(color(if connected {
                TEXT_SECONDARY
            } else {
                TEXT_MUTED
            }))
            .child(interval_label);

        let active_emu = if connected {
            s.emulation
        } else {
            profile.emulation
        };
        let emu_str = match active_emu {
            EmulationMode::None => "Passthrough",
            EmulationMode::Xbox360 => "Xbox 360",
            EmulationMode::DualShock4 => "DualShock 4",
            EmulationMode::DualSense => "DualSense",
        };
        let cloak_on = self
            .engine
            .as_ref()
            .map(Engine::is_cloak_enabled)
            .unwrap_or(self.config.cloak_physical);
        let audio_str = if !connected {
            "—"
        } else if s.bt_audio_streaming || s.bt_haptics_streaming {
            "BT streaming"
        } else if s.headphone_connected {
            if s.mic_muted_hw {
                "Jack · muted"
            } else {
                "Jack in"
            }
        } else if s.is_ds4() {
            "No headset"
        } else if s.mic_muted_hw {
            "Mic muted"
        } else {
            "Internal mic"
        };
        let session_str = if connected {
            fmt_hms(s.connected_secs)
        } else {
            "—".to_owned()
        };

        let status_tile = |label: &'static str, value: String, value_col: u32| {
            let val_el = div()
                .text_size(px(13.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(color(value_col))
                .whitespace_nowrap()
                .child(value);
            div()
                .flex_1()
                .min_w(px(0.0))
                .px_3()
                .py_2()
                .rounded(px(8.0))
                .bg(color(WELL_BG))
                .border_1()
                .border_color(color(BORDER))
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_xs()
                        .text_color(color(TEXT_MUTED))
                        .child(label),
                )
                .child(val_el)
        };

        let (batt_pct, batt_label, batt_col) = if let Some(sn) = snap {
            let pct = sn.battery_percent.min(100);
            let label = match sn.battery_status {
                BatteryStatus::Charging => format!("{pct}% · Charging"),
                BatteryStatus::Full => "100% · Full".to_owned(),
                _ => format!("{pct}%"),
            };
            let col = if matches!(sn.battery_status, BatteryStatus::Charging | BatteryStatus::Full)
                || pct > 25
            {
                SUCCESS
            } else if pct > 10 {
                WARN
            } else {
                DANGER
            };
            (pct, label, col)
        } else {
            (0, "—".to_owned(), TEXT_MUTED)
        };

        let batt_val_el = div()
            .text_size(px(13.0))
            .text_color(color(if connected {
                TEXT_SECONDARY
            } else {
                TEXT_MUTED
            }))
            .child(batt_label);

        let telemetry_card = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w(px(312.0))
            .gap_3()
            .p_4()
            .bg(color(SURFACE))
            .border_1()
            .border_color(color(BORDER))
            .rounded(px(12.0))
            .child(
                div()
                    .flex_shrink_0()
                    .min_h(px(24.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                            .child(
                                div()
                                    .text_base()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(color(TEXT))
                                    .child("Controller status"),
                            )
                            .child(
                                div()
                                    .id("qs-open-devinfo")
                                    .px_2()
                                    .py(px(2.0))
                                    .rounded(px(6.0))
                                    .bg(color(WELL_BG))
                                    .border_1()
                                    .border_color(color(BORDER))
                                    .text_xs()
                                    .text_color(color(TEXT_SECONDARY))
                                    .cursor_pointer()
                                    .hover(|st| {
                                        st.bg(color(SURFACE_ALT))
                                            .border_color(color(BORDER_STRONG))
                                            .text_color(color(TEXT))
                                    })
                                    .tooltip(text_tooltip(
                                        "Open hardware diagnostics & firmware info",
                                    ))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.page = ActivePage::DeviceInfo;
                                        cx.notify();
                                    }))
                                    .child("Details"),
                            ),
                    )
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
                                    .child(
                                        div()
                                            .text_size(px(13.0))
                                            .text_color(color(TEXT_SECONDARY))
                                            .child("Battery"),
                                    )
                                    .child(batt_val_el),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .h(px(6.0))
                                    .rounded_full()
                                    .bg(color(WELL_BG))
                                    .border_1()
                                    .border_color(color(BORDER))
                                    .overflow_hidden()
                                    .child(
                                        div()
                                            .h_full()
                                            .w(relative(batt_pct as f32 / 100.0))
                                            .rounded_full()
                                            .bg(color(batt_col)),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_baseline()
                            .justify_between()
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_size(px(13.0))
                                            .text_color(color(TEXT_MUTED))
                                            .child("Polling rate"),
                                    )
                                    .child(scan_val_el),
                            )
                            .child(interval_el),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(
                                div()
                                    .flex()
                                    .gap_2()
                                    .child(status_tile(
                                        "Emulation",
                                        emu_str.to_owned(),
                                        if connected { TEXT } else { TEXT_MUTED },
                                    ))
                                    .child(status_tile(
                                        "Cloak",
                                        if cloak_on { "On" } else { "Off" }.to_owned(),
                                        if cloak_on { SUCCESS } else { TEXT_MUTED },
                                    )),
                            )
                            .child(
                                div()
                                    .flex()
                                    .gap_2()
                                    .child(status_tile(
                                        "Audio",
                                        audio_str.to_owned(),
                                        if connected { TEXT } else { TEXT_MUTED },
                                    ))
                                    .child(status_tile(
                                        "Session",
                                        session_str,
                                        if connected { TEXT } else { TEXT_MUTED },
                                    )),
                            ),
                    )
            .child(
                div()
                    .pt_3()
                    .border_t_1()
                    .border_color(color(BORDER))
                    .child(meter_row_with_width(
                        "Motors",
                        56.0,
                        s.rumble_large.max(s.rumble_small),
                        WARN,
                    )),
            );

        let header_row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_3()
            .child(
                div()
                    .text_size(px(20.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(color(TEXT))
                    .child("Overview"),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(self.render_raw_output_toggle(cx))
                    .child(
                        subtle_button("qs-reset-overrides", "Reset overrides")
                            .tooltip(text_tooltip(
                                "Leave adaptive triggers and lightbar untouched",
                            ))
                            .on_click(cx.listener(|this, _, _, cx| {
                                let st = this.config.settings_mut_for(this.edit_mac());
                                st.override_triggers = false;
                                st.override_lightbar = false;
                                this.commit_config(cx);
                            })),
                    ),
            );

        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(header_row)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_4()
                    .child(triggers_card)
                    .child(lighting_card)
                    .child(telemetry_card),
            )
    }

    #[allow(clippy::too_many_arguments)]
    fn render_stick_card(
        &self,
        title: &'static str,
        prefix: &'static str,
        tuning: StickTuning,
        raw: [u8; 2],
        out: [u8; 2],
        connected: bool,
        is_left: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let dz_slider = if is_left {
            ActiveSlider::LeftInner
        } else {
            ActiveSlider::RightInner
        };
        let adz_slider = if is_left {
            ActiveSlider::LeftAnti
        } else {
            ActiveSlider::RightAnti
        };

        let outer_slider = if is_left {
            ActiveSlider::LeftOuter
        } else {
            ActiveSlider::RightOuter
        };

        let dz_row = self.render_slider_row(
            "Radial deadzone",
            format!("{}%", (tuning.deadzone * 100.0).round() as u32),
            tuning.deadzone / MAX_STICK_DZ,
            ACCENT,
            dz_slider,
            cx,
        );

        let outer_row = self.render_slider_row_range(
            "Outer deadzone",
            format!("{}%", (tuning.outer_deadzone * 100.0).round() as u32),
            tuning.outer_deadzone / MAX_OUTER_DZ,
            "0%",
            "40%",
            SUCCESS,
            outer_slider,
            cx,
        );

        let adz_row = self.render_slider_row(
            "Anti-deadzone",
            format!("{}%", (tuning.anti_deadzone * 100.0).round() as u32),
            tuning.anti_deadzone / MAX_STICK_DZ,
            ZONE_SECONDARY,
            adz_slider,
            cx,
        );

        let mut shape_pills = div().flex().flex_wrap().items_center().gap_2();
        for shape in DeadzoneShape::ALL {
            let active = tuning.shape == shape;
            shape_pills = shape_pills.child(
                pill_button(
                    SharedString::from(format!("{prefix}-sh-{}", shape.label())),
                    shape.label(),
                    active,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    let s = this.config.settings_mut_for(this.edit_mac());
                    if is_left {
                        s.left_stick.shape = shape;
                    } else {
                        s.right_stick.shape = shape;
                    }
                    this.commit_config(cx);
                })),
            );
        }

        let mut curve_pills = div().flex().flex_wrap().items_center().gap_2();
        for curve in ResponseCurve::ALL {
            let active = tuning.curve == curve;
            curve_pills = curve_pills.child(
                pill_button(
                    SharedString::from(format!("{prefix}-cv-{}", curve.label())),
                    curve.label(),
                    active,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    let s = this.config.settings_mut_for(this.edit_mac());
                    if is_left {
                        s.left_stick.curve = curve;
                    } else {
                        s.right_stick.curve = curve;
                    }
                    this.commit_config(cx);
                })),
            );
        }

        section_card_with_action(
            title,
            subtle_button(SharedString::from(format!("{prefix}-reset")), "Reset").on_click(
                cx.listener(move |this, _, _, cx| {
                    let s = this.config.settings_mut_for(this.edit_mac());
                    if is_left {
                        s.left_stick = StickTuning::default();
                    } else {
                        s.right_stick = StickTuning::default();
                    }
                    this.commit_config(cx);
                }),
            ),
        )
        .flex_1()
        .child(
            div()
                .flex()
                .items_center()
                .justify_around()
                .gap_4()
                .py_1()
                .child(deadzone_showcase(raw, out, tuning, connected))
                .child(response_curve_chart(raw, tuning)),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap_3()
                .pt_3()
                .border_t_1()
                .border_color(color(BORDER))
                .child(dz_row)
                .child(outer_row)
                .child(adz_row)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .text_size(px(13.0))
                                .text_color(color(TEXT_SECONDARY))
                                .child("Deadzone shape"),
                        )
                        .child(shape_pills),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .text_size(px(13.0))
                                .text_color(color(TEXT_SECONDARY))
                                .child("Axis inversion"),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    pill_button(
                                        SharedString::from(format!("{prefix}-invx")),
                                        "Invert X",
                                        tuning.invert_x,
                                    )
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let s = this.config.settings_mut_for(this.edit_mac());
                                        if is_left {
                                            s.left_stick.invert_x = !s.left_stick.invert_x;
                                        } else {
                                            s.right_stick.invert_x = !s.right_stick.invert_x;
                                        }
                                        this.commit_config(cx);
                                    })),
                                )
                                .child(
                                    pill_button(
                                        SharedString::from(format!("{prefix}-invy")),
                                        "Invert Y",
                                        tuning.invert_y,
                                    )
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let s = this.config.settings_mut_for(this.edit_mac());
                                        if is_left {
                                            s.left_stick.invert_y = !s.left_stick.invert_y;
                                        } else {
                                            s.right_stick.invert_y = !s.right_stick.invert_y;
                                        }
                                        this.commit_config(cx);
                                    })),
                                ),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .text_size(px(13.0))
                                .text_color(color(TEXT_SECONDARY))
                                .child("Response curve"),
                        )
                        .child(curve_pills),
                ),
        )
    }

    /// Page 2: Sticks & curves
    fn render_sticks_page(&self, cx: &mut Context<Self>) -> Div {
        let profile = self.config.settings_for(self.edit_mac());
        let snap = self.selected_snapshot().copied().unwrap_or_default();
        let connected = !self.handles.is_empty();

        let left_card = self.render_stick_card(
            "Left thumbstick",
            "ls",
            profile.left_stick,
            snap.raw_left_stick,
            snap.left_stick,
            connected,
            true,
            cx,
        );
        let right_card = self.render_stick_card(
            "Right thumbstick",
            "rs",
            profile.right_stick,
            snap.raw_right_stick,
            snap.right_stick,
            connected,
            false,
            cx,
        );

        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_size(px(20.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(color(TEXT))
                            .child("Sticks & response curves"),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_3()
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .text_color(color(TEXT_MUTED))
                                    .child("Blue: deadzone · Silver: anti-deadzone"),
                            )
                            .child(
                                div()
                                    .id("st-auto-dz")
                                    .h(px(32.0))
                                    .px_3()
                                    .rounded(px(8.0))
                                    .bg(color(ACCENT_SOLID))
                                    .border_1()
                                    .border_color(color(ACCENT_SOLID))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .gap_2()
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(color(ACCENT_FG))
                                    .whitespace_nowrap()
                                    .flex_shrink_0()
                                    .cursor_pointer()
                                    .hover(|s| {
                                        s.bg(color(ACCENT_SOLID_HOVER))
                                            .border_color(color(ACCENT_SOLID_HOVER))
                                    })
                                    .child(stick_icon(14.0, ACCENT_FG))
                                    .child("Auto deadzone")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.start_auto_deadzone(
                                            AutoDeadzoneTarget::Both,
                                            window,
                                            cx,
                                        );
                                    })),
                            )
                            .child(self.render_raw_output_toggle(cx)),
                    ),
            )
            .child(div().flex().gap_4().child(left_card).child(right_card))
            .child(
                div()
                    .px_5()
                    .py_2()
                    .bg(color(SURFACE))
                    .border_1()
                    .border_color(color(BORDER))
                    .rounded(px(12.0))
                    .child(setting_row(
                        "Swap L/R sticks",
                        "Exchange left and right thumbstick outputs after deadzone and curve processing",
                        toggle_switch("st-swap-sticks", profile.swap_sticks).on_click(
                            cx.listener(|this, _, _, cx| {
                                let s = this.config.settings_mut_for(this.edit_mac());
                                s.swap_sticks = !s.swap_sticks;
                                this.commit_config(cx);
                            }),
                        ),
                    )),
            )
    }

    /// Page 3: Triggers & haptics
    fn render_triggers_page(&self, cx: &mut Context<Self>) -> Div {
        let profile = self.config.settings_for(self.edit_mac());
        let snap = self.selected_snapshot().copied().unwrap_or_default();

        let adaptive = !snap.is_ds4() && profile.override_triggers;
        let l2_preset_lbl = if adaptive {
            profile.left_trigger_preset.label()
        } else {
            "Native"
        };
        let r2_preset_lbl = if adaptive {
            profile.right_trigger_preset.label()
        } else {
            "Native"
        };

        let left_trig_tuning = profile.left_trigger_tuning();
        let right_trig_tuning = profile.right_trigger_tuning();

        let travel_card = section_card("Trigger travel & thresholds")
        .child(
            div()
                .flex()
                .items_center()
                .gap_6()
                .child(trigger_travel_gauge(
                    "L2 trigger",
                    snap.l2_analog,
                    left_trig_tuning.deadzone,
                    left_trig_tuning.hair_trigger,
                    l2_preset_lbl,
                    adaptive,
                ))
                .child(div().w(px(1.0)).h(px(56.0)).bg(color(BORDER)))
                .child(trigger_travel_gauge(
                    "R2 trigger",
                    snap.r2_analog,
                    right_trig_tuning.deadzone,
                    right_trig_tuning.hair_trigger,
                    r2_preset_lbl,
                    adaptive,
                )),
        );

        let mut l2_grid = div().w_full().flex().flex_col().gap_2();
        for row_presets in TriggerPreset::ALL.chunks(5) {
            let mut row = div().w_full().flex().gap_2();
            for &preset in row_presets {
                let active = profile.override_triggers && profile.left_trigger_preset == preset;
                row = row.child(
                    pill_button(
                        SharedString::from(format!("tp-l2-{}", preset.label())),
                        preset.label(),
                        active,
                    )
                    .flex_1()
                    .min_w(px(0.0))
                    .px_2()
                    .tooltip(text_tooltip(trigger_preset_desc(preset)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let s = this.config.settings_mut_for(this.edit_mac());
                        s.override_triggers = true;
                        s.left_trigger_preset = preset;
                        this.commit_config(cx);
                    })),
                );
            }
            l2_grid = l2_grid.child(row);
        }

        let mut r2_grid = div().w_full().flex().flex_col().gap_2();
        for row_presets in TriggerPreset::ALL.chunks(5) {
            let mut row = div().w_full().flex().gap_2();
            for &preset in row_presets {
                let active = profile.override_triggers && profile.right_trigger_preset == preset;
                row = row.child(
                    pill_button(
                        SharedString::from(format!("tp-r2-{}", preset.label())),
                        preset.label(),
                        active,
                    )
                    .flex_1()
                    .min_w(px(0.0))
                    .px_2()
                    .tooltip(text_tooltip(trigger_preset_desc(preset)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let s = this.config.settings_mut_for(this.edit_mac());
                        s.override_triggers = true;
                        s.right_trigger_preset = preset;
                        this.commit_config(cx);
                    })),
                );
            }
            r2_grid = r2_grid.child(row);
        }

        let l2_desc = if profile.override_triggers {
            trigger_preset_desc(profile.left_trigger_preset)
        } else {
            "Using native L2 resistance"
        };
        let r2_desc = if profile.override_triggers {
            trigger_preset_desc(profile.right_trigger_preset)
        } else {
            "Using native R2 resistance"
        };

        let mut adaptive_card = section_card_with_action(
            "Adaptive trigger actuators",
            override_toggle_with_label(
                profile.override_triggers,
                toggle_switch("tp-trig-override", profile.override_triggers).on_click(cx.listener(
                    |this, _, _, cx| {
                        let s = this.config.settings_mut_for(this.edit_mac());
                        s.override_triggers = !s.override_triggers;
                        this.commit_config(cx);
                    },
                )),
            ),
        )
        .flex_1()
        .child(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .text_sm()
                        .text_color(color(TEXT_SECONDARY))
                        .child("Left trigger (L2)"),
                )
                .child(l2_grid)
                .child(
                    div()
                        .text_size(px(13.0))
                        .text_color(color(TEXT_MUTED))
                        .child(l2_desc),
                ),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .pt_3()
                .border_t_1()
                .border_color(color(BORDER))
                .child(
                    div()
                        .text_sm()
                        .text_color(color(TEXT_SECONDARY))
                        .child("Right trigger (R2)"),
                )
                .child(r2_grid)
                .child(
                    div()
                        .text_size(px(13.0))
                        .text_color(color(TEXT_MUTED))
                        .child(r2_desc),
                ),
        );

        let build_custom_block = |is_left: bool,
                                  cfg: crate::engine::profile::CustomTriggerConfig,
                                  cx: &mut Context<Self>|
         -> Div {
            let side_tag = if is_left { "L2" } else { "R2" };
            let mut mode_pills = div().flex().flex_wrap().gap_2();
            for mode in CustomTriggerMode::ALL {
                let active = cfg.mode == mode;
                mode_pills = mode_pills.child(
                    pill_button(
                        SharedString::from(format!("tp-cust-{side_tag}-{}", mode.label())),
                        mode.label(),
                        active,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let s = this.config.settings_mut_for(this.edit_mac());
                        s.override_triggers = true;
                        if is_left {
                            s.left_custom_trigger.mode = mode;
                        } else {
                            s.right_custom_trigger.mode = mode;
                        }
                        this.commit_config(cx);
                    })),
                );
            }
            let (s_sl, e_sl, f_sl, fq_sl) = if is_left {
                (
                    ActiveSlider::CustomLeftStart,
                    ActiveSlider::CustomLeftEnd,
                    ActiveSlider::CustomLeftForce,
                    ActiveSlider::CustomLeftFreq,
                )
            } else {
                (
                    ActiveSlider::CustomRightStart,
                    ActiveSlider::CustomRightEnd,
                    ActiveSlider::CustomRightForce,
                    ActiveSlider::CustomRightFreq,
                )
            };
            div()
                .flex()
                .flex_col()
                .gap_2()
                .pt_3()
                .border_t_1()
                .border_color(color(BORDER))
                .child(
                    div()
                        .text_sm()
                        .text_color(color(TEXT_SECONDARY))
                        .child(format!("{side_tag} custom parameters")),
                )
                .child(mode_pills)
                .child(self.render_slider_row_range(
                    "Start zone",
                    format!("{}", cfg.start_position),
                    cfg.start_position as f32 / 8.0,
                    "0",
                    "8",
                    ACCENT,
                    s_sl,
                    cx,
                ))
                .child(self.render_slider_row_range(
                    "End zone",
                    format!("{}", cfg.end_position),
                    (cfg.end_position.saturating_sub(1)) as f32 / 8.0,
                    "1",
                    "9",
                    ACCENT,
                    e_sl,
                    cx,
                ))
                .child(self.render_slider_row_range(
                    "Strength",
                    format!("{}/8", cfg.strength),
                    (cfg.strength.saturating_sub(1)) as f32 / 7.0,
                    "1",
                    "8",
                    ACCENT,
                    f_sl,
                    cx,
                ))
                .child(self.render_slider_row_range(
                    "Frequency",
                    format!("{} Hz", cfg.frequency),
                    (cfg.frequency.saturating_sub(1)) as f32 / 99.0,
                    "1",
                    "100",
                    ZONE_SECONDARY,
                    fq_sl,
                    cx,
                ))
        };

        if profile.override_triggers && profile.left_trigger_preset == TriggerPreset::Custom {
            adaptive_card = adaptive_card.child(build_custom_block(
                true,
                profile.left_custom_trigger,
                cx,
            ));
        }
        if profile.override_triggers && profile.right_trigger_preset == TriggerPreset::Custom {
            adaptive_card = adaptive_card.child(build_custom_block(
                false,
                profile.right_custom_trigger,
                cx,
            ));
        }

        let trig_dz_pct = (profile.triggers.deadzone as f32 * 100.0 / 255.0).round() as u32;
        let trig_dz_row = self.render_slider_row(
            if profile.link_triggers {
                "Trigger deadzone"
            } else {
                "L2 deadzone"
            },
            format!("{trig_dz_pct}%"),
            trig_dz_pct as f32 / MAX_TRIGGER_DZ_PCT,
            ACCENT,
            ActiveSlider::Trigger,
            cx,
        );

        let mut hair_pills = div().flex().flex_wrap().gap_2();
        for (label, threshold) in HAIR_TRIGGER_STEPS {
            let active = profile.triggers.hair_trigger == threshold;
            hair_pills = hair_pills.child(
                pill_button(SharedString::from(format!("tp-ht-{label}")), label, active).on_click(
                    cx.listener(move |this, _, _, cx| {
                        this.config.settings_mut_for(this.edit_mac()).triggers.hair_trigger = threshold;
                        this.commit_config(cx);
                    }),
                ),
            );
        }

        let rumble_slider_row = self.render_slider_row_range(
            "Rumble intensity",
            format!("{}%", (profile.rumble_strength * 100.0).round() as u32),
            profile.rumble_strength,
            "0%",
            "100%",
            WARN,
            ActiveSlider::RumbleStrength,
            cx,
        );

        let mut tuning_card = section_card_with_action(
            "Hair trigger & rumble motors",
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .text_size(px(13.0))
                        .text_color(color(TEXT_SECONDARY))
                        .child("Separate R2 & L2"),
                )
                .child(
                    toggle_switch("tp-link-trig", !profile.link_triggers).on_click(cx.listener(
                        |this, _, _, cx| {
                            let s = this.config.settings_mut_for(this.edit_mac());
                            s.link_triggers = !s.link_triggers;
                            this.commit_config(cx);
                        },
                    )),
                ),
        )
        .flex_1()
            .child(trig_dz_row)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_size(px(13.0))
                            .text_color(color(TEXT_SECONDARY))
                            .child(if profile.link_triggers {
                                "Hair trigger cap"
                            } else {
                                "L2 hair cap"
                            }),
                    )
                    .child(hair_pills),
            );

        if !profile.link_triggers {
            let r2_dz_pct =
                (profile.right_trigger_tuning.deadzone as f32 * 100.0 / 255.0).round() as u32;
            let r2_dz_row = self.render_slider_row(
                "R2 deadzone",
                format!("{r2_dz_pct}%"),
                r2_dz_pct as f32 / MAX_TRIGGER_DZ_PCT,
                ACCENT,
                ActiveSlider::RightTriggerDz,
                cx,
            );
            let mut r2_hair_pills = div().flex().flex_wrap().gap_2();
            for (label, threshold) in HAIR_TRIGGER_STEPS {
                let active = profile.right_trigger_tuning.hair_trigger == threshold;
                r2_hair_pills = r2_hair_pills.child(
                    pill_button(SharedString::from(format!("tp-r2-ht-{label}")), label, active)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.config
                                .active_settings_mut()
                                .right_trigger_tuning
                                .hair_trigger = threshold;
                            this.commit_config(cx);
                        })),
                );
            }
            tuning_card = tuning_card.child(r2_dz_row).child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_size(px(13.0))
                            .text_color(color(TEXT_SECONDARY))
                            .child("R2 hair cap"),
                    )
                    .child(r2_hair_pills),
            );
        }

        let tuning_card = tuning_card.child(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .pt_3()
                .border_t_1()
                .border_color(color(BORDER))
                .child(setting_row(
                    "Rumble feedback",
                    "Enable standard in-game controller vibration",
                    toggle_switch("tp-rumble-sw", profile.enable_rumble).on_click(cx.listener(
                        |this, _, _, cx| {
                            let s = this.config.settings_mut_for(this.edit_mac());
                            s.enable_rumble = !s.enable_rumble;
                            this.commit_config(cx);
                        },
                    )),
                ))
                .child(rumble_slider_row)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .text_size(px(13.0))
                                .text_color(color(TEXT_SECONDARY))
                                .child("Test motors"),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(subtle_button("tp-test-left", "Left").on_click(
                                    cx.listener(|this, _, _, _| {
                                        if let Some(eng) = &this.engine {
                                            eng.trigger_test_rumble(200, 0, 400);
                                        }
                                    }),
                                ))
                                .child(subtle_button("tp-test-right", "Right").on_click(
                                    cx.listener(|this, _, _, _| {
                                        if let Some(eng) = &this.engine {
                                            eng.trigger_test_rumble(0, 200, 400);
                                        }
                                    }),
                                ))
                                .child(subtle_button("tp-test-both", "Both").on_click(
                                    cx.listener(|this, _, _, _| {
                                        if let Some(eng) = &this.engine {
                                            eng.trigger_test_rumble(200, 200, 400);
                                        }
                                    }),
                                )),
                        ),
                )
                .child(meter_row("Large motor", snap.rumble_large, WARN))
                .child(meter_row("Small motor", snap.rumble_small, WARN)),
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
                    .child(
                        div()
                            .text_size(px(20.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(color(TEXT))
                            .child("Triggers & haptics"),
                    )
                    .child(self.render_raw_output_toggle(cx)),
            )
            .child(travel_card)
            .child(div().flex().gap_4()
                .when(!snap.is_ds4(), |d| d.child(adaptive_card))
                .child(tuning_card))
    }

    /// Page: Audio & mic (Virtual Windows Audio Device + Bluetooth Speaker, Mic & HD Haptics)
    fn render_audio_page(&self, cx: &mut Context<Self>) -> Div {
        let profile = self.config.settings_for(self.edit_mac());
        let snap = self.selected_snapshot().copied().unwrap_or_default();

        if snap.is_ds4() {
            return section_card("DualShock 4 audio")
                .child(status_inset_pill("Headset connected", snap.headphone_connected))
                .child(status_inset_pill("Headset microphone", snap.mic_connected))
                .child("Bluetooth audio streaming and HD haptics require a DualSense.");
        }

        let mic_gain_row = self.render_slider_row_range(
            "Microphone gain",
            format!("{}%", (profile.bt_mic_gain * 100.0).round() as u32),
            (profile.bt_mic_gain / 2.0).clamp(0.0, 1.0),
            "0%",
            "200%",
            SUCCESS,
            ActiveSlider::BtMicGain,
            cx,
        );

        let spk_vol_row = self.render_slider_row_range(
            "Speaker volume",
            format!("{}%", (profile.bt_speaker_volume * 100.0).round() as u32),
            profile.bt_speaker_volume,
            "0%",
            "100%",
            ACCENT,
            ActiveSlider::BtSpeakerVolume,
            cx,
        );

        let hap_gain_row = self.render_slider_row_range(
            "Haptics intensity",
            format!("{}%", (profile.bt_haptics_gain * 100.0).round() as u32),
            profile.bt_haptics_gain,
            "0%",
            "100%",
            WARN,
            ActiveSlider::BtHapticsGain,
            cx,
        );

        let mut route_pills = div().flex().flex_wrap().w_full().gap_2();
        for route in BtAudioRoute::ALL {
            let active = profile.bt_audio_route == route;
            route_pills = route_pills.child(
                pill_button(
                    format!("bt-route-{}", route.label()),
                    route.label(),
                    active,
                )
                .flex_1()
                .min_w(px(0.0))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.config.settings_mut_for(this.edit_mac()).bt_audio_route = route;
                    this.commit_config(cx);
                })),
            );
        }

        let mut mic_route_pills = div().flex().flex_wrap().w_full().gap_2();
        for route in BtMicRoute::ALL {
            let active = profile.bt_mic_route == route;
            mic_route_pills = mic_route_pills.child(
                pill_button(
                    format!("bt-mic-route-{}", route.label()),
                    route.label(),
                    active,
                )
                .flex_1()
                .min_w(px(0.0))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.config.settings_mut_for(this.edit_mac()).bt_mic_route = route;
                    this.commit_config(cx);
                })),
            );
        }

        let cloak_on = self
            .engine
            .as_ref()
            .is_some_and(Engine::is_cloak_enabled);

        let mic_hint = if snap.mic_muted_hw {
            "Muted on controller — press the mute button to unmute."
        } else if snap.mic_connected {
            "3.5 mm headset microphone detected."
        } else {
            "Opens automatically when an app records from the DualSense microphone."
        };
        #[cfg(target_os = "linux")]
        let mic_hint = if snap.active && snap.transport == Transport::Bluetooth {
            if snap.bt_mic_driver_conflict {
                "Bluetooth mic paused: the Linux controller driver treats audio as mute-button presses. Use USB for the microphone."
            } else if !profile.virtual_mic_device {
                "Enable the virtual microphone to see its input level."
            } else if !cloak_on {
                "Enable controller cloaking to use the Bluetooth microphone."
            } else if snap.mic_muted_hw || snap.mic_connected || snap.bt_mic_streaming {
                mic_hint
            } else {
                "Start a mic test or select the DualSense microphone in your recording app."
            }
        } else {
            mic_hint
        };
        #[cfg(target_os = "linux")]
        let mic_test = (snap.active && snap.transport == Transport::Bluetooth && profile.virtual_mic_device
            && cloak_on && !snap.bt_mic_driver_conflict).then(|| {
            use crate::engine::mic_meter::{MicMeter, MicSource};
            let id = snap.session_id;
            let testing = self.mic_meter.as_ref().is_some_and(|m| m.session_id() == id);
            div().flex().justify_end().child(
                subtle_button("bt-test-mic", if testing { "Stop mic test" } else { "Test microphone" })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.mic_meter = if testing { None } else { Some(MicMeter::start(id, MicSource::Bluetooth)) };
                        cx.notify();
                    })),
            )
        });
        #[cfg(not(target_os = "linux"))]
        let mic_test: Option<Div> = None;
        let mut virtual_audio_card = section_card(platform_text::AUDIO_DEVICE_CARD_TITLE);

        if cfg!(target_os = "macos") {
            virtual_audio_card = virtual_audio_card.child(
                div().text_xs().text_color(color(TEXT_SECONDARY))
                    .child(platform_text::AUDIO_DEVICE_REQUIREMENT),
            );
        } else if platform_text::VIRTUAL_AUDIO_REQUIRES_VDS && !self.vds_available {
            virtual_audio_card = virtual_audio_card.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .p_3()
                    .rounded(px(8.0))
                    .bg(color(WELL_BG))
                    .border_1()
                    .border_color(color(BORDER))
                    .child(
                        div()
                            .text_xs()
                            .text_color(color(TEXT_SECONDARY))
                            .child(platform_text::AUDIO_DEVICE_REQUIREMENT),
                    )
                    .child(
                        subtle_button("va-open-settings", platform_text::OPEN_DRIVER_SETTINGS)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.page = ActivePage::Settings;
                                cx.notify();
                            })),
                    ),
            );
        }

        if !cfg!(target_os = "macos") && profile.virtual_mic_device && !cloak_on {
            let can_cloak_now = self.hidhide_available && profile.emulation != EmulationMode::None;
            let mut cloak_warn = div()
                .flex()
                .items_center()
                .justify_between()
                .gap_3()
                .p_3()
                .rounded(px(8.0))
                .bg(color(WARN_SURFACE))
                .border_1()
                .border_color(color(WARN_BORDER))
                .child(
                    div()
                        .text_xs()
                        .text_color(color(WARN))
                        .child(platform_text::AUDIO_CLOAK_WARNING),
                );
            if can_cloak_now {
                cloak_warn = cloak_warn.child(
                    subtle_button("va-enable-cloak", "Enable cloaking").on_click(cx.listener(
                        |this, _, _, cx| {
                            if let Some(eng) = &this.engine {
                                if eng.set_cloak_enabled(true).is_ok() {
                                    this.config.cloak_physical = true;
                                    this.commit_config(cx);
                                }
                            }
                        },
                    )),
                );
            }
            virtual_audio_card = virtual_audio_card.child(cloak_warn);
        }

        virtual_audio_card = virtual_audio_card.child(
            div()
                .flex()
                .gap_6()
                .pt_3()
                .border_t_1()
                .border_color(color(BORDER))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex()
                        .flex_col()
                        .gap_3()
                        .when(!cfg!(target_os = "macos"), |d| d.child(
                            div()
                                .pb_3()
                                .border_b_1()
                                .border_color(color(BORDER))
                                .child(setting_row(
                                    "Enable DualSense speaker",
                                    platform_text::AUDIO_SPEAKER_DESC,
                                    toggle_switch(
                                        "va-speaker-toggle",
                                        profile.virtual_speaker_device,
                                    )
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        {
                                            let s = this.config.settings_mut_for(this.edit_mac());
                                            s.virtual_speaker_device = !s.virtual_speaker_device;
                                            s.virtual_audio_device =
                                                s.virtual_speaker_device || s.virtual_mic_device;
                                        }
                                        this.commit_config(cx);
                                    })),
                                )),
                        ))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_2()
                                .child(
                                    div()
                                        .text_size(px(13.0))
                                        .text_color(color(TEXT_SECONDARY))
                                        .child("Output route"),
                                )
                                .child(route_pills),
                        )
                        .child(spk_vol_row)
                        .child(meter_row("Speaker output", snap.bt_speaker_level, ACCENT))
                        .child(
                            div().flex().justify_end().child(
                                subtle_button("bt-test-speaker", "Test chime").on_click(
                                    cx.listener(|this, _, _, _| {
                                        if let Some(eng) = &this.engine {
                                            eng.trigger_test_bt_speaker();
                                        }
                                    }),
                                ),
                            ),
                        ),
                )
                .child(div().w(px(1.0)).bg(color(BORDER)))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex()
                        .flex_col()
                        .gap_3()
                        .when(!cfg!(target_os = "macos"), |d| d.child(
                            div()
                                .pb_3()
                                .border_b_1()
                                .border_color(color(BORDER))
                                .child(setting_row(
                                    "Enable DualSense microphone",
                                    platform_text::AUDIO_MIC_DESC,
                                    toggle_switch("va-mic-toggle", profile.virtual_mic_device)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            let next_on = {
                                                let s = this.config.settings_mut_for(this.edit_mac());
                                                s.virtual_mic_device = !s.virtual_mic_device;
                                                s.virtual_audio_device = s.virtual_speaker_device
                                                    || s.virtual_mic_device;
                                                s.virtual_mic_device
                                            };
                                            if next_on && this.hidhide_available {
                                                let emu = this.config.settings_for(this.edit_mac()).emulation;
                                                if emu != EmulationMode::None {
                                                    if let Some(eng) = &this.engine {
                                                        if !eng.is_cloak_enabled()
                                                            && eng.set_cloak_enabled(true).is_ok()
                                                        {
                                                            this.config.cloak_physical = true;
                                                        }
                                                    }
                                                }
                                            }
                                            this.commit_config(cx);
                                        })),
                                )),
                        ))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_2()
                                .child(
                                    div()
                                        .text_size(px(13.0))
                                        .text_color(color(TEXT_SECONDARY))
                                        .child("Input route"),
                                )
                                .child(mic_route_pills),
                        )
                        .child(mic_gain_row)
                        .child(meter_row(
                            "Microphone input",
                            self.mic_meter_level().unwrap_or(snap.bt_mic_level),
                            SUCCESS,
                        ))
                        .children(mic_test)
                        .when(snap.transport == Transport::Usb, |d| {
                            d.child(
                                div()
                                    .text_xs()
                                    .text_color(color(TEXT_MUTED))
                                    .child(platform_text::USB_MIC_NOTE),
                            )
                        })
                        .child(
                            div()
                                .min_h(px(32.0))
                                .flex()
                                .items_center()
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(color(if snap.mic_muted_hw {
                                            WARN
                                        } else {
                                            TEXT_MUTED
                                        }))
                                        .child(mic_hint),
                                ),
                        ),
                ),
        );

        let haptics_card = section_card("Bluetooth HD haptics")
            .child(setting_row(
                "Audio-to-Haptics",
                "Vibrate the controller in sync with PC bass and sound effects (replaces standard game rumble)",
                toggle_switch("bt-hap-toggle", profile.bt_haptics_enabled).on_click(
                    cx.listener(|this, _, _, cx| {
                        let s = this.config.settings_mut_for(this.edit_mac());
                        s.bt_haptics_enabled = !s.bt_haptics_enabled;
                        this.commit_config(cx);
                    }),
                ),
            ))
            .child(hap_gain_row)
            .child(meter_row("Haptics output", snap.bt_haptics_level, WARN))
            .child(
                div().flex().justify_end().child(
                    subtle_button("bt-test-haptics", "Test HD haptics").on_click(
                        cx.listener(|this, _, _, _| {
                            if let Some(eng) = &this.engine {
                                eng.trigger_test_bt_haptics();
                            }
                        }),
                    ),
                ),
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
                    .child(
                        div()
                            .text_size(px(20.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(color(TEXT))
                            .child("Audio & mic"),
                    )
                    .child(self.render_raw_output_toggle(cx)),
            )
            .child(virtual_audio_card)
            .child(haptics_card)
    }

    /// Page 4: Lighting & player LEDs
    fn render_lighting_page(&self, cx: &mut Context<Self>) -> Div {
        let profile = self.config.settings_for(self.edit_mac());
        let snap = self.selected_snapshot().copied().unwrap_or_default();

        let custom_color_active =
            profile.override_lightbar && profile.lightbar_mode.uses_custom_color();

        let make_rgb_tile = |name: &'static str, rgb_val: [u8; 3], cx: &mut Context<Self>| {
            let active = custom_color_active && profile.lightbar_rgb == rgb_val;
            let hex = rgb_to_u32(rgb_val);
            let hex_text = format!("#{:02X}{:02X}{:02X}", rgb_val[0], rgb_val[1], rgb_val[2]);
            div()
                .id(SharedString::from(format!("lp-rgb-{name}")))
                .flex_1()
                .min_w(px(124.0))
                .px_3()
                .py_2()
                .rounded(px(8.0))
                .bg(color(if active { SURFACE_ALT } else { WELL_BG }))
                .border_1()
                .border_color(color(if active { BORDER_STRONG } else { BORDER }))
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .cursor_pointer()
                .hover(|s| s.border_color(color(BORDER_STRONG)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    let s = this.config.settings_mut_for(this.edit_mac());
                    s.set_custom_lightbar_rgb(rgb_val);
                    this.sync_picker_hsv();
                    this.commit_config(cx);
                }))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .size(px(20.0))
                                .rounded(px(5.0))
                                .bg(color(if hex == 0 { SURFACE } else { hex }))
                                .border_1()
                                .border_color(color(BORDER_STRONG))
                                .flex_shrink_0(),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .child(
                                    div()
                                        .text_size(px(13.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(color(TEXT))
                                        .child(name),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(color(TEXT_MUTED))
                                        .child(hex_text),
                                ),
                        ),
                )
                .child(if active {
                    check_icon(14.0, ACCENT)
                } else {
                    div()
                })
        };

        let mut row1 = div().flex().gap_2();
        for (name, rgb_val) in &RGB_SWATCHES[..4] {
            row1 = row1.child(make_rgb_tile(name, *rgb_val, cx));
        }
        let mut row2 = div().flex().gap_2();
        for (name, rgb_val) in &RGB_SWATCHES[4..] {
            row2 = row2.child(make_rgb_tile(name, *rgb_val, cx));
        }
        let swatch_grid = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .text_xs()
                    .text_color(color(TEXT_MUTED))
                    .child("Quick presets"),
            )
            .child(row1)
            .child(row2);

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

        let (hue, sat, val) = self.picker_hsv;

        let sv_pad = sv_color_pad(hue, sat, val, cur_hex, Rc::clone(&self.sv_pad_bounds))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                    this.start_sv_drag(ev.position.x, ev.position.y, cx);
                }),
            );

        let hue_bar = hue_slider_bar(
            hue,
            ActiveSlider::HueBar.slot(),
            Rc::clone(&self.slider_bounds),
        )
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                this.start_slider_drag(ActiveSlider::HueBar, ev.position.x, cx);
            }),
        );

        let make_channel_row = |ch_label: &'static str,
                                ch_val: u8,
                                min_hex: u32,
                                max_hex: u32,
                                slider: ActiveSlider,
                                cx: &mut Context<Self>| {
            div()
                .flex()
                .items_center()
                .gap_3()
                .child(
                    div()
                        .w(px(14.0))
                        .flex_shrink_0()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(color(TEXT_MUTED))
                        .child(ch_label),
                )
                .child(
                    rgb_channel_bar(
                        min_hex,
                        max_hex,
                        ch_val as f32 / 255.0,
                        cur_hex,
                        slider.slot(),
                        Rc::clone(&self.slider_bounds),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                            this.start_slider_drag(slider, ev.position.x, cx);
                        }),
                    ),
                )
                .child(
                    div()
                        .w(px(40.0))
                        .h(px(24.0))
                        .rounded(px(6.0))
                        .bg(color(SURFACE))
                        .border_1()
                        .border_color(color(BORDER))
                        .flex()
                        .items_center()
                        .justify_center()
                        .flex_shrink_0()
                        .text_xs()
                        .text_color(color(TEXT))
                        .child(format!("{ch_val}")),
                )
        };

        let r_row = make_channel_row(
            "R",
            cur_rgb[0],
            rgb_to_u32([0, cur_rgb[1], cur_rgb[2]]),
            rgb_to_u32([255, cur_rgb[1], cur_rgb[2]]),
            ActiveSlider::RedChannel,
            cx,
        );
        let g_row = make_channel_row(
            "G",
            cur_rgb[1],
            rgb_to_u32([cur_rgb[0], 0, cur_rgb[2]]),
            rgb_to_u32([cur_rgb[0], 255, cur_rgb[2]]),
            ActiveSlider::GreenChannel,
            cx,
        );
        let b_row = make_channel_row(
            "B",
            cur_rgb[2],
            rgb_to_u32([cur_rgb[0], cur_rgb[1], 0]),
            rgb_to_u32([cur_rgb[0], cur_rgb[1], 255]),
            ActiveSlider::BlueChannel,
            cx,
        );

        let lb_is_numeric = (custom_color_active || game_controlling_lb) && active_hex != 0;
        let lb_readout_el = div()
            .text_size(px(13.0))
            .text_color(color(if lb_is_numeric { TEXT } else { TEXT_SECONDARY }))
            .child(if !profile.override_lightbar && !game_controlling_lb {
                "Native or game default".to_owned()
            } else if profile.override_lightbar && !custom_color_active {
                format!("{} mode active", profile.lightbar_mode.label())
            } else if active_hex == 0 {
                "LED off".to_owned()
            } else {
                format!(
                    "#{:02X}{:02X}{:02X}",
                    active_rgb[0], active_rgb[1], active_rgb[2]
                )
            });

        let color_picker_well = div()
            .p_4()
            .rounded(px(8.0))
            .bg(color(WELL_BG))
            .border_1()
            .border_color(color(BORDER))
            .flex()
            .gap_5()
            .child(sv_pad)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .justify_between()
                    .flex_1()
                    .min_w(px(0.0))
                    .gap_3()
                    .child(
                        div()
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
                                        div()
                                            .size(px(28.0))
                                            .rounded(px(6.0))
                                            .bg(if !profile.override_lightbar && !game_controlling_lb {
                                                color(ZONE_BLUE)
                                            } else if active_hex == 0 {
                                                color(SURFACE)
                                            } else {
                                                color(active_hex)
                                            })
                                            .border_1()
                                            .border_color(color(BORDER_STRONG))
                                            .flex_shrink_0(),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .child(
                                                div()
                                                    .text_size(px(13.0))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(color(TEXT))
                                                    .child("Custom color"),
                                            )
                                            .child(lb_readout_el),
                                    ),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(color(TEXT_MUTED))
                                    .child(format!("Hue {:.0}°", hue.round())),
                            ),
                    )
                    .child(hue_bar)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(r_row)
                            .child(g_row)
                            .child(b_row),
                    ),
            );

        let mut mode_pills = div().flex().flex_wrap().items_center().gap_2();
        for mode in LightbarMode::ALL {
            let active = profile.override_lightbar && profile.lightbar_mode == mode;
            mode_pills = mode_pills.child(
                pill_button(
                    SharedString::from(format!("lp-mode-{}", mode.label())),
                    mode.label(),
                    active,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    let s = this.config.settings_mut_for(this.edit_mac());
                    s.override_lightbar = true;
                    s.lightbar_mode = mode;
                    this.commit_config(cx);
                })),
            );
        }

        let brightness_row = self.render_slider_row_range(
            "Lightbar brightness",
            format!("{}%", (profile.lightbar_brightness * 100.0).round() as u32),
            profile.lightbar_brightness,
            "0%",
            "100%",
            ACCENT,
            ActiveSlider::LightbarBrightness,
            cx,
        );

        let mut speed_pills = div().flex().flex_wrap().items_center().gap_2();
        for (lbl, spd) in SENSITIVITY_STEPS {
            let active = (profile.lightbar_speed - spd).abs() < 0.05;
            speed_pills = speed_pills.child(
                pill_button(SharedString::from(format!("lp-spd-{lbl}")), lbl, active).on_click(
                    cx.listener(move |this, _, _, cx| {
                        let s = this.config.settings_mut_for(this.edit_mac());
                        s.override_lightbar = true;
                        s.lightbar_speed = spd;
                        this.commit_config(cx);
                    }),
                ),
            );
        }

        let mut rgb_card = section_card_with_action(
            "Lightbar color",
            override_toggle_with_label(
                profile.override_lightbar,
                toggle_switch("lp-lb-override", profile.override_lightbar).on_click(cx.listener(
                    |this, _, _, cx| {
                        let s = this.config.settings_mut_for(this.edit_mac());
                        s.override_lightbar = !s.override_lightbar;
                        this.commit_config(cx);
                    },
                )),
            ),
        )
        .flex_1()
        .child(color_picker_well)
        .child(swatch_grid)
        .child(
            div()
                .flex()
                .flex_col()
                .gap_3()
                .pt_3()
                .border_t_1()
                .border_color(color(BORDER))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .text_size(px(13.0))
                                .text_color(color(TEXT_SECONDARY))
                                .child("Effect mode"),
                        )
                        .child(mode_pills),
                )
                .child(brightness_row),
        );

        if matches!(
            profile.lightbar_mode,
            LightbarMode::Breathing | LightbarMode::Rainbow
        ) {
            rgb_card = rgb_card.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_size(px(13.0))
                            .text_color(color(TEXT_SECONDARY))
                            .child("Animation speed"),
                    )
                    .child(speed_pills),
            );
        }

        let mut led_cards = div().flex().flex_col().gap_2();
        for (label, mask) in PLAYER_LED_OPTIONS {
            let active = profile.override_lightbar && profile.player_leds == mask;
            let mut segments = div().flex().items_center().gap_2();
            for i in 0..5u8 {
                let lit = (mask & (1 << i)) != 0;
                segments = segments.child(
                    div()
                        .w(px(12.0))
                        .h(px(4.0))
                        .rounded_full()
                        .bg(color(if lit {
                            if active { ACCENT } else { TEXT }
                        } else {
                            BORDER_STRONG
                        })),
                );
            }
            led_cards = led_cards.child(
                div()
                    .id(SharedString::from(format!("lp-led-{label}")))
                    .h(px(40.0))
                    .px_3()
                    .rounded(px(8.0))
                    .bg(color(if active { SURFACE_ALT } else { WELL_BG }))
                    .border_1()
                    .border_color(color(if active { BORDER_STRONG } else { BORDER }))
                    .flex()
                    .items_center()
                    .justify_between()
                    .cursor_pointer()
                    .hover(|s| s.border_color(color(BORDER_STRONG)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let s = this.config.settings_mut_for(this.edit_mac());
                        s.override_lightbar = true;
                        s.player_leds = mask;
                        this.commit_config(cx);
                    }))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(if active {
                                FontWeight::MEDIUM
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(color(if active { TEXT } else { TEXT_SECONDARY }))
                            .child(if label == "Off" {
                                "All off".to_owned()
                            } else {
                                format!("Player {}", label.trim_start_matches('P'))
                            }),
                    )
                    .child(segments),
            );
        }

        let mut led_bright_pills = div().flex().w_full().gap_2();
        for br in LedBrightness::ALL {
            let active = profile.player_led_brightness == br;
            led_bright_pills = led_bright_pills.child(
                pill_button(
                    SharedString::from(format!("lp-bright-{}", br.label())),
                    br.label(),
                    active,
                )
                .flex_1()
                .min_w(px(0.0))
                .on_click(cx.listener(move |this, _, _, cx| {
                    let s = this.config.settings_mut_for(this.edit_mac());
                    s.override_lightbar = true;
                    s.player_led_brightness = br;
                    this.commit_config(cx);
                })),
            );
        }

        let mut mute_led_pills = div().flex().w_full().gap_2();
        for mode in MicMuteLedOverride::ALL {
            let active = profile.mic_mute_led == mode;
            mute_led_pills = mute_led_pills.child(
                pill_button(
                    SharedString::from(format!("lp-mute-{}", mode.label())),
                    mode.label(),
                    active,
                )
                .flex_1()
                .min_w(px(0.0))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.config.settings_mut_for(this.edit_mac()).mic_mute_led = mode;
                    this.commit_config(cx);
                })),
            );
        }

        let mut batt_thresh_pills = div().flex().w_full().gap_2();
        for pct in [15u8, 20, 30] {
            let active = profile.low_battery_threshold == pct;
            batt_thresh_pills = batt_thresh_pills.child(
                pill_button(
                    SharedString::from(format!("lp-bth-{pct}")),
                    format!("{pct}%"),
                    active,
                )
                .flex_1()
                .min_w(px(0.0))
                .on_click(cx.listener(move |this, _, _, cx| {
                    let s = this.config.settings_mut_for(this.edit_mac());
                    s.low_battery_alert = true;
                    s.low_battery_threshold = pct;
                    this.commit_config(cx);
                })),
            );
        }

        let mut idle_dim_pills = div().flex().w_full().gap_2();
        for (lbl, secs) in [("Off", 0u16), ("1m", 60), ("3m", 180), ("5m", 300)] {
            let active = profile.idle_dim_secs == secs;
            idle_dim_pills = idle_dim_pills.child(
                pill_button(SharedString::from(format!("lp-idle-{lbl}")), lbl, active)
                    .flex_1()
                    .min_w(px(0.0))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.config.settings_mut_for(this.edit_mac()).idle_dim_secs = secs;
                        this.commit_config(cx);
                    })),
            );
        }

        let leds_card = if snap.is_ds4() {
            section_card("Battery & power")
        } else {
            section_card("Player, mute & power LEDs")
            .child(
                div()
                    .text_size(px(13.0))
                    .text_color(color(TEXT_MUTED))
                    .child("Select the 5-LED bar pattern beneath the touchpad"),
            )
            .child(led_cards)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .pt_4()
                    .border_t_1()
                    .border_color(color(BORDER))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .text_color(color(TEXT_SECONDARY))
                                    .child("LED brightness"),
                            )
                            .child(led_bright_pills),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .text_color(color(TEXT_SECONDARY))
                                    .child("Mic mute LED"),
                            )
                            .child(mute_led_pills),
                    ),
            )
        }
            .w(px(360.0))
            .flex_shrink_0()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .pt_4()
                    .border_t_1()
                    .border_color(color(BORDER))
                    .child(setting_row(
                        "Low-battery flash",
                        "Pulse red lightbar when battery drops below threshold",
                        toggle_switch("lp-lowbatt-sw", profile.low_battery_alert).on_click(
                            cx.listener(|this, _, _, cx| {
                                let s = this.config.settings_mut_for(this.edit_mac());
                                s.low_battery_alert = !s.low_battery_alert;
                                this.commit_config(cx);
                            }),
                        ),
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .text_color(color(TEXT_SECONDARY))
                                    .child("Alert threshold"),
                            )
                            .child(batt_thresh_pills),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .text_color(color(TEXT_SECONDARY))
                                    .child("Idle dim timeout"),
                            )
                            .child(idle_dim_pills),
                    ),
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
                    .child(
                        div()
                            .text_size(px(20.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(color(TEXT))
                            .child(if snap.is_ds4() { "Lighting" } else { "Lighting & player LEDs" }),
                    )
                    .child(self.render_raw_output_toggle(cx)),
            )
            .child(div().flex().gap_4().child(rgb_card).child(leds_card))
    }

    fn select_remap_button(&mut self, src: RemappableButton) {
        self.selected_remap_src = src;
        self.remap_panel = None;
        self.remap_action_tab = None;
        self.show_common_keys = false;
        self.recording_hotkey = None;
        self.capturing_turbo_button = None;
        self.capturing_remap_button = None;
    }

    fn remap_capture_button(
        &self,
        id: &'static str,
        target: RemapCaptureTarget,
        connected: bool,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let capturing = self
            .capturing_remap_button
            .is_some_and(|(cur, _)| cur == target);
        let mut btn = div()
            .id(id)
            .h(px(40.0))
            .px_3()
            .rounded(px(8.0))
            .border_1()
            .border_color(color(if capturing { ACCENT } else { BORDER_STRONG }))
            .bg(color(if capturing { SURFACE_HOVER } else { SURFACE_ALT }))
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(13.0))
            .font_weight(if capturing {
                FontWeight::MEDIUM
            } else {
                FontWeight::NORMAL
            })
            .text_color(color(if capturing { ACCENT } else { TEXT_SECONDARY }))
            .whitespace_nowrap()
            .flex_shrink_0()
            .cursor_pointer()
            .hover(move |st| {
                if capturing {
                    st
                } else {
                    st.bg(color(SURFACE_HOVER))
                        .border_color(color(0x4A505C))
                        .text_color(color(TEXT))
                }
            })
            .tooltip(text_tooltip(if capturing {
                "Press any button on your controller, or click / press Esc to cancel"
            } else if connected {
                "Press the button on your controller to select it"
            } else {
                "Connect a controller to select a button by pressing it"
            }))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.toggle_remap_button_capture(target, window, cx);
            }))
            .child(if capturing {
                "Press a button…"
            } else {
                "Press to select"
            });
        if !connected && !capturing {
            btn = btn.opacity(0.45);
        }
        btn
    }

    fn render_buttons_page(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        use RemappableButton as B;
        let profile = self.config.settings_for(self.edit_mac());
        let snap = self.selected_snapshot().copied().unwrap_or_default();
        let label = |button: B| {
            if snap.is_ds4() && button == B::Create {
                "Share"
            } else {
                button.label()
            }
        };
        let visible = |button: B| {
            if snap.is_ds4() && (button == B::MicMute || button.is_edge_only()) {
                return false;
            }
            !button.is_edge_only()
                || snap.is_edge
                || profile.button_map.get(button) != button
                || !profile.action_map.get(button).is_none()
        };
        let src = if visible(self.selected_remap_src) {
            self.selected_remap_src
        } else {
            B::Cross
        };
        let cur_dst = profile.button_map.get(src);
        let cur_act = profile.action_map.get(src);
        let locked = src == B::MicMute && profile.mic_button_controls_windows_mic;
        let h = ((f32::from(window.viewport_size().width) - 440.0) * 0.25).clamp(158.0, 254.0);
        let mapped_dst = (!locked && cur_dst != src && cur_dst != B::None).then_some(cur_dst);
        let other_custom_count = B::SOURCES
            .iter()
            .filter(|&&b| {
                visible(b)
                    && b != src
                    && Some(b) != mapped_dst
                    && (profile.button_map.get(b) != b
                        || !profile.action_map.get(b).is_none()
                        || (b == B::MicMute && profile.mic_button_controls_windows_mic))
            })
            .count();
        let stage_caption = if mapped_dst.is_some() || other_custom_count > 0 {
            let mut row = div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_center()
                .gap_3()
                .text_size(px(13.0))
                .text_color(color(TEXT_SECONDARY));
            if let Some(dst) = mapped_dst {
                row = row.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(div().size(px(8.0)).rounded_full().bg(color(ACCENT)))
                                .child(label(src)),
                        )
                        .child(div().text_color(color(TEXT_MUTED)).child("→"))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(div().size(px(8.0)).rounded_full().bg(color(SUCCESS)))
                                .child(label(dst)),
                        ),
                );
            } else {
                row = row.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(div().size(px(8.0)).rounded_full().bg(color(ACCENT)))
                        .child(label(src)),
                );
            }
            if other_custom_count > 0 {
                row = row.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(div().size(px(8.0)).rounded_full().bg(color(WARN)))
                        .child(format!(
                            "{other_custom_count} other mapped"
                        )),
                );
            }
            row
        } else {
            div()
                .text_center()
                .text_size(px(13.0))
                .text_color(color(TEXT_MUTED))
                .child("Click a control, press a button, or pick from the menu")
        };
        let picker = section_card("Input button")
            .flex_1()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(self.remap_field("mr-input", label(src), RemapPanel::Input, cx))
                    .child(self.remap_capture_button(
                        "mr-input-capture",
                        RemapCaptureTarget::Input,
                        snap.active,
                        cx,
                    )),
            )
            .child(self.render_controller_stage(
                ActivePage::Buttons,
                h,
                Some((src, mapped_dst)),
                cx,
            ))
            .child(stage_caption);

        let mut editor = section_card_with_action(
            "Assignment",
            div().flex().items_center().gap_2().when(
                !locked && (cur_dst != src || !cur_act.is_none()),
                |d| {
                    d.child(subtle_button("mr-dst-reset-one", "Reset button").on_click(
                        cx.listener(move |this, _, _, cx| {
                            let s = this.config.settings_mut_for(this.edit_mac());
                            s.button_map.set(src, src);
                            s.action_map.set(src, ButtonAction::None);
                            this.select_remap_button(src);
                            this.commit_config(cx);
                        }),
                    ))
                },
            ),
        )
        .flex_1();
        if src == B::MicMute {
            editor = editor.child(setting_row(
                platform_text::SYS_MIC_TOGGLE_TITLE,
                platform_text::SYS_MIC_TOGGLE_DESC,
                toggle_switch("mr-win-mic-sw", profile.mic_button_controls_windows_mic).on_click(
                    cx.listener(|this, _, _, cx| {
                        let s = this.config.settings_mut_for(this.edit_mac());
                        s.mic_button_controls_windows_mic = !s.mic_button_controls_windows_mic;
                        this.select_remap_button(B::MicMute);
                        this.commit_config(cx);
                    }),
                ),
            ));
        }
        if locked {
            editor = editor.child(status_info_pill(platform_text::SYS_MIC_LOCKED_INFO));
        } else {
            let output = if cur_dst == src {
                format!("{} (default)", label(src))
            } else {
                label(cur_dst).to_owned()
            };
            editor = editor.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .text_color(color(TEXT_SECONDARY))
                            .child("Send as"),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(self.remap_field(
                                "mr-output",
                                output,
                                RemapPanel::Output,
                                cx,
                            ))
                            .child(self.remap_capture_button(
                                "mr-output-capture",
                                RemapCaptureTarget::Output,
                                snap.active,
                                cx,
                            )),
                    ),
            );
            if cur_dst != src && cur_dst != B::None {
                editor = editor.child(
                    div().flex().child(
                        subtle_button(
                            "mr-dst-swap",
                            format!("Swap {} and {}", label(src), label(cur_dst)),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let map = &mut this.config.settings_mut_for(this.edit_mac()).button_map;
                            map.set(src, src);
                            map.swap(src, cur_dst);
                            this.commit_config(cx);
                        })),
                    ),
                );
            }
            editor = editor.child(self.render_button_action(src, cur_act, cx));
        }

        let mut page = div()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                div()
                    .text_size(px(20.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(color(TEXT))
                    .child("Button remapping"),
            )
            .child(div().flex().gap_4().child(picker).child(editor));
        if profile.button_map.custom_count() + profile.action_map.custom_count() > 0 {
            let mut changes = section_card_with_action(
                "Custom assignments",
                subtle_button("mr-map-reset-all", "Reset all").on_click(cx.listener(
                    |this, _, _, cx| {
                        let s = this.config.settings_mut_for(this.edit_mac());
                        s.button_map = Default::default();
                        s.action_map = Default::default();
                        this.select_remap_button(this.selected_remap_src);
                        this.commit_config(cx);
                    },
                )),
            )
            .gap_2();
            for button in B::SOURCES {
                let dst = profile.button_map.get(button);
                let action = profile.action_map.get(button);
                if dst == button && action.is_none() {
                    continue;
                }
                let summary = if button == B::MicMute && profile.mic_button_controls_windows_mic {
                    platform_text::SYS_MIC_BADGE.to_owned()
                } else if action.is_none() {
                    label(dst).to_owned()
                } else if dst == B::None {
                    action.format_label()
                } else {
                    format!("{} + {}", label(dst), action.format_label())
                };
                let is_selected_row = button == src;
                let can_reset =
                    !(button == B::MicMute && profile.mic_button_controls_windows_mic);
                changes = changes.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(
                            div()
                                .id(("mr-change", button as usize))
                                .flex_1()
                                .min_w(px(0.0))
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .rounded(px(6.))
                                .px_2()
                                .py_1()
                                .text_sm()
                                .text_color(color(TEXT))
                                .when(is_selected_row, |d| d.bg(color(SURFACE_ALT)))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            div()
                                                .size(px(7.0))
                                                .rounded_full()
                                                .bg(color(if is_selected_row { ACCENT } else { WARN })),
                                        )
                                        .child(label(button)),
                                )
                                .child(div().text_color(color(TEXT_SECONDARY)).child(summary))
                                .when(visible(button), |d| {
                                    d.cursor_pointer()
                                        .hover(|s| s.bg(color(SURFACE_HOVER)))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.select_remap_button(button);
                                            this.main_scroll.set_offset(point(px(0.), px(0.)));
                                            cx.notify();
                                        }))
                                }),
                        )
                        .when(can_reset, |d| {
                            d.child(
                                div()
                                    .id(("mr-change-reset", button as usize))
                                    .size(px(26.0))
                                    .rounded(px(6.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .flex_shrink_0()
                                    .cursor_pointer()
                                    .hover(|s| s.bg(color(DANGER_SURFACE)))
                                    .tooltip(text_tooltip("Reset this button"))
                                    .child(close_x_icon(11.0, TEXT_MUTED))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let s = this.config.settings_mut_for(this.edit_mac());
                                        s.button_map.set(button, button);
                                        s.action_map.set(button, ButtonAction::None);
                                        if this.selected_remap_src == button {
                                            this.select_remap_button(button);
                                        }
                                        this.commit_config(cx);
                                    })),
                            )
                        }),
                );
            }
            page = page.child(changes);
        }
        page.child(self.render_turbo(cx))
    }

    fn remap_field(
        &self,
        id: &'static str,
        value: impl Into<SharedString>,
        panel: RemapPanel,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let open = self.remap_panel == Some(panel);
        let slot = match panel {
            RemapPanel::Input => 0,
            RemapPanel::Output => 1,
        };
        let bounds_ref = Rc::clone(&self.remap_dropdown_bounds);
        div()
            .id(id)
            .relative()
            .flex_1()
            .min_w(px(0.0))
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .px_3()
            .h(px(40.))
            .rounded(px(8.))
            .border_1()
            .border_color(color(if open { ACCENT } else { BORDER_STRONG }))
            .bg(color(WELL_BG))
            .text_sm()
            .text_color(color(TEXT))
            .cursor_pointer()
            .hover(|s| s.bg(color(SURFACE_ALT)))
            .child(
                div().absolute().inset_0().child(
                    canvas(
                        move |bounds, _, _| {
                            bounds_ref.borrow_mut()[slot] = bounds;
                        },
                        |_, _, _, _| {},
                    )
                    .size_full(),
                ),
            )
            .child(div().truncate().child(value.into()))
            .child(chevron_down_icon(14., TEXT_SECONDARY))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.remap_panel = (!open).then_some(panel);
                this.open_turbo_dropdown = false;
                this.recording_hotkey = None;
                this.capturing_turbo_button = None;
                this.capturing_remap_button = None;
                if this.remap_panel.is_some() {
                    window.focus(&this.focus_handle);
                }
                cx.notify();
            }))
    }

    fn render_button_action(
        &self,
        src: RemappableButton,
        cur_act: ButtonAction,
        cx: &mut Context<Self>,
    ) -> Div {
        let cur_tab = match cur_act {
            ButtonAction::None => ActionTab::Off,
            ButtonAction::Key { .. } => ActionTab::Hotkey,
            ButtonAction::Media(_) => ActionTab::Media,
            ButtonAction::Macro { .. } => ActionTab::Macro,
        };
        let active_tab = self.remap_action_tab.unwrap_or(cur_tab);

        let mut header = div()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                div()
                    .text_sm()
                    .text_color(color(TEXT_SECONDARY))
                    .child("Extra action"),
            );
        if !cur_act.is_none() && active_tab != cur_tab {
            header = header.child(
                div()
                    .text_xs()
                    .text_color(color(TEXT_MUTED))
                    .child(format!("Active: {}", cur_act.format_label())),
            );
        }

        let mut mode_bar = div()
            .flex()
            .items_center()
            .gap_1()
            .p_1()
            .rounded(px(8.0))
            .bg(color(WELL_BG))
            .border_1()
            .border_color(color(BORDER));
        for (kind, id, label) in [
            (ActionTab::Off, "mr-act-tab-off", "Off"),
            (ActionTab::Hotkey, "mr-act-tab-key", "Hotkey"),
            (ActionTab::Media, "mr-act-tab-media", "Media"),
            (ActionTab::Macro, "mr-act-tab-macro", "Macro"),
        ] {
            mode_bar = mode_bar.child(
                segmented_button(id, label, active_tab == kind)
                    .flex_1()
                    .min_w(px(0.0))
                    .px_2()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.recording_hotkey = None;
                        this.remap_panel = None;
                        if kind == ActionTab::Off {
                            this.remap_action_tab = None;
                            this.show_common_keys = false;
                            if !cur_act.is_none() {
                                this.config
                                    .settings_mut_for(this.edit_mac())
                                    .action_map
                                    .set(src, ButtonAction::None);
                                this.commit_config(cx);
                                return;
                            }
                        } else {
                            this.remap_action_tab = (kind != cur_tab).then_some(kind);
                            if kind != ActionTab::Hotkey {
                                this.show_common_keys = false;
                            }
                        }
                        cx.notify();
                    })),
            );
        }

        let mut panel = div()
            .flex()
            .flex_col()
            .gap_3()
            .pt_3()
            .border_t_1()
            .border_color(color(BORDER))
            .child(div().flex().flex_col().gap_2().child(header).child(mode_bar));

        match active_tab {
            ActionTab::Off => panel,
            ActionTab::Hotkey => {
                let recording =
                    self.recording_hotkey == Some(HotkeyRecordTarget::SingleKey(src));
                let bound_key = match cur_act {
                    ButtonAction::Key {
                        vk,
                        modifiers,
                        hold,
                    } => Some((vk, modifiers, hold)),
                    _ => None,
                };

                let left_el = if recording {
                    div()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(color(ACCENT))
                        .child(platform_text::HOTKEY_RECORD_PROMPT)
                } else if let Some((vk, modifiers, _)) = bound_key {
                    div()
                        .px_2()
                        .py(px(3.0))
                        .rounded(px(5.0))
                        .bg(color(SURFACE_ALT))
                        .border_1()
                        .border_color(color(BORDER_STRONG))
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(color(TEXT))
                        .child(format_key_combo(vk, modifiers))
                } else {
                    div()
                        .text_sm()
                        .text_color(color(TEXT_MUTED))
                        .child("Click to record a hotkey")
                };

                let hint = if recording {
                    "Cancel"
                } else if bound_key.is_some() {
                    "Rebind"
                } else {
                    "Record"
                };

                let capture_box = div()
                    .id("mr-act-rec")
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_3()
                    .h(px(40.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(color(if recording { ACCENT } else { BORDER_STRONG }))
                    .bg(color(WELL_BG))
                    .cursor_pointer()
                    .hover(move |s| {
                        s.bg(color(SURFACE_ALT))
                            .border_color(color(if recording { ACCENT } else { 0x4A505C }))
                    })
                    .child(left_el)
                    .child(
                        div()
                            .text_xs()
                            .text_color(color(if recording {
                                TEXT_SECONDARY
                            } else {
                                TEXT_MUTED
                            }))
                            .child(hint),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.toggle_hotkey_recording(
                            HotkeyRecordTarget::SingleKey(src),
                            window,
                            cx,
                        );
                    }));

                panel = panel.child(capture_box);

                if let Some((vk, modifiers, hold)) = bound_key {
                    let trigger_toggle = div()
                        .flex()
                        .items_center()
                        .gap(px(2.0))
                        .p(px(2.0))
                        .rounded(px(7.0))
                        .bg(color(WELL_BG))
                        .border_1()
                        .border_color(color(BORDER))
                        .child(
                            segmented_button("mr-act-tap", "Tap", !hold)
                                .h(px(26.0))
                                .px_3()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if hold {
                                        this.config
                                            .settings_mut_for(this.edit_mac())
                                            .action_map
                                            .set(
                                                src,
                                                ButtonAction::Key {
                                                    vk,
                                                    modifiers,
                                                    hold: false,
                                                },
                                            );
                                        this.commit_config(cx);
                                    }
                                })),
                        )
                        .child(
                            segmented_button("mr-act-hold", "Hold", hold)
                                .h(px(26.0))
                                .px_3()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if !hold {
                                        this.config
                                            .settings_mut_for(this.edit_mac())
                                            .action_map
                                            .set(
                                                src,
                                                ButtonAction::Key {
                                                    vk,
                                                    modifiers,
                                                    hold: true,
                                                },
                                            );
                                        this.commit_config(cx);
                                    }
                                })),
                        );

                    panel = panel.child(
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
                                            .text_xs()
                                            .text_color(color(TEXT_MUTED))
                                            .child("Behavior"),
                                    )
                                    .child(trigger_toggle),
                            )
                            .child(subtle_button("mr-act-test", "Test").on_click(cx.listener(
                                move |_, _, _, _| {
                                    send_combo_tap(vk, modifiers);
                                },
                            ))),
                    );
                }

                let presets_toggle = div()
                    .id("mr-presets")
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_2()
                    .py_1()
                    .rounded(px(6.0))
                    .cursor_pointer()
                    .hover(|s| s.bg(color(SURFACE_ALT)))
                    .child(
                        div()
                            .text_xs()
                            .text_color(color(TEXT_MUTED))
                            .child("Common keys"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(color(TEXT_MUTED))
                            .child(if self.show_common_keys { "▴" } else { "▾" }),
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.show_common_keys = !this.show_common_keys;
                        this.recording_hotkey = None;
                        cx.notify();
                    }));

                panel = panel.child(presets_toggle);

                if self.show_common_keys {
                    let quick_hotkeys: [(&str, u16, u8); 16] = [
                        ("Ctrl+Shift+M", 0x4D, MOD_CTRL | MOD_SHIFT),
                        ("Ctrl+Shift+D", 0x44, MOD_CTRL | MOD_SHIFT),
                        ("PrintScr", 0x2C, 0),
                        ("Alt+F10", 0x79, MOD_ALT),
                        ("F13", 0x7C, 0),
                        ("F14", 0x7D, 0),
                        ("F15", 0x7E, 0),
                        ("F16", 0x7F, 0),
                        ("LCtrl", 0xA2, 0),
                        ("RCtrl", 0xA3, 0),
                        ("LShift", 0xA0, 0),
                        ("RShift", 0xA1, 0),
                        ("LAlt", 0xA4, 0),
                        ("RAlt", 0xA5, 0),
                        (platform_text::QUICK_KEY_LEFT_META, 0x5B, 0),
                        (platform_text::QUICK_KEY_RIGHT_META, 0x5C, 0),
                    ];
                    let mut grid = div().grid().grid_cols(4).gap_1();
                    for (label, vk, mods) in quick_hotkeys {
                        let active = matches!(
                            cur_act,
                            ButtonAction::Key {
                                vk: cvk,
                                modifiers: cm,
                                ..
                            } if cvk == vk && cm == mods
                        );
                        grid = grid.child(
                            pill_button(
                                SharedString::from(format!("mr-qhk-{label}")),
                                label,
                                active,
                            )
                            .h(px(30.0))
                            .px_1()
                            .text_xs()
                            .when(active, |d| d.border_color(color(ACCENT)))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.recording_hotkey = None;
                                this.remap_action_tab = None;
                                this.show_common_keys = false;
                                this.config
                                    .settings_mut_for(this.edit_mac())
                                    .action_map
                                    .set(
                                        src,
                                        ButtonAction::Key {
                                            vk,
                                            modifiers: mods,
                                            hold: false,
                                        },
                                    );
                                this.commit_config(cx);
                            })),
                        );
                    }
                    panel = panel.child(grid);
                }

                panel
            }
            ActionTab::Media => {
                let mut grid = div().grid().grid_cols(3).gap_2();
                for mk in MediaKey::ALL {
                    let active = cur_act == ButtonAction::Media(mk);
                    grid = grid.child(
                        pill_button(
                            SharedString::from(format!("mr-mk-{}", mk.label())),
                            mk.label(),
                            active,
                        )
                        .h(px(36.0))
                        .px_2()
                        .when(active, |d| d.border_color(color(ACCENT)))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.recording_hotkey = None;
                            this.remap_action_tab = None;
                            this.config
                                .settings_mut_for(this.edit_mac())
                                .action_map
                                .set(src, ButtonAction::Media(mk));
                            this.commit_config(cx);
                        })),
                    );
                }
                panel.child(grid)
            }
            ActionTab::Macro => {
                let recording =
                    self.recording_hotkey == Some(HotkeyRecordTarget::MacroStep(src));
                let (steps, len) = match cur_act {
                    ButtonAction::Macro { steps, len } => (steps, (len as usize).min(MAX_MACRO_STEPS)),
                    _ => ([MacroStep::default(); MAX_MACRO_STEPS], 0),
                };

                let mut seq_well = div()
                    .w_full()
                    .min_h(px(48.0))
                    .p_2()
                    .rounded(px(8.0))
                    .bg(color(WELL_BG))
                    .border_1()
                    .border_color(color(BORDER))
                    .flex()
                    .items_center();

                if len == 0 {
                    seq_well = seq_well.justify_center().child(
                        div()
                            .text_xs()
                            .text_color(color(TEXT_MUTED))
                            .child("No steps yet — record keys in sequence"),
                    );
                } else {
                    let mut chips = div().flex().flex_wrap().items_center().gap_1();
                    for (idx, st) in steps.iter().take(len).enumerate() {
                        if idx > 0 {
                            chips = chips.child(
                                div()
                                    .text_xs()
                                    .text_color(color(TEXT_MUTED))
                                    .child("→"),
                            );
                        }
                        let combo = format_key_combo(st.vk, st.modifiers);
                        let delay_label = format!("{}ms", st.delay_ms);
                        chips = chips.child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1()
                                .h(px(28.0))
                                .pl_2()
                                .pr_1()
                                .rounded(px(6.0))
                                .bg(color(SURFACE_ALT))
                                .border_1()
                                .border_color(color(BORDER_STRONG))
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(color(TEXT))
                                        .child(combo),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(color(TEXT_MUTED))
                                        .child(delay_label),
                                )
                                .child(
                                    div()
                                        .id(("mr-macro-del", idx))
                                        .size(px(18.0))
                                        .rounded(px(4.0))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .cursor_pointer()
                                        .hover(|s| s.bg(color(SURFACE_HOVER)))
                                        .child(close_x_icon(10.0, TEXT_MUTED))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            let next = remove_macro_step(steps, len as u8, idx);
                                            this.recording_hotkey = None;
                                            this.remap_action_tab = Some(ActionTab::Macro);
                                            this.config
                                                .settings_mut_for(this.edit_mac())
                                                .action_map
                                                .set(src, next);
                                            this.commit_config(cx);
                                        })),
                                ),
                        );
                    }
                    seq_well = seq_well.child(chips);
                }

                let full = len >= MAX_MACRO_STEPS;
                let record_row = if full && !recording {
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .px_3()
                        .h(px(36.0))
                        .rounded(px(8.0))
                        .bg(color(WELL_BG))
                        .border_1()
                        .border_color(color(BORDER))
                        .child(
                            div()
                                .text_xs()
                                .text_color(color(TEXT_MUTED))
                                .child("Maximum steps reached"),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(color(TEXT_MUTED))
                                .child(format!("{len}/{MAX_MACRO_STEPS}")),
                        )
                        .into_any_element()
                } else {
                    div()
                        .id("mr-macro-add")
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .px_3()
                        .h(px(36.0))
                        .rounded(px(8.0))
                        .border_1()
                        .border_color(color(if recording { ACCENT } else { BORDER_STRONG }))
                        .bg(color(WELL_BG))
                        .cursor_pointer()
                        .hover(move |s| {
                            s.bg(color(SURFACE_ALT))
                                .border_color(color(if recording { ACCENT } else { 0x4A505C }))
                        })
                        .child(
                            div()
                                .text_sm()
                                .font_weight(if recording {
                                    FontWeight::MEDIUM
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(color(if recording { ACCENT } else { TEXT }))
                                .child(if recording {
                                    platform_text::MACRO_STEP_RECORD_PROMPT
                                } else {
                                    "+ Record step"
                                }),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(color(TEXT_MUTED))
                                .child(if recording {
                                    "Cancel".to_owned()
                                } else {
                                    format!("{len}/{MAX_MACRO_STEPS}")
                                }),
                        )
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.toggle_hotkey_recording(
                                HotkeyRecordTarget::MacroStep(src),
                                window,
                                cx,
                            );
                        }))
                        .into_any_element()
                };

                let mut delay_tray = div()
                    .flex()
                    .items_center()
                    .gap(px(2.0))
                    .p(px(2.0))
                    .rounded(px(7.0))
                    .bg(color(WELL_BG))
                    .border_1()
                    .border_color(color(BORDER));
                for ms in [25u16, 50, 100, 250] {
                    delay_tray = delay_tray.child(
                        segmented_button(
                            SharedString::from(format!("mr-mdel-{ms}")),
                            format!("{ms}ms"),
                            self.macro_step_delay_ms == ms,
                        )
                        .h(px(26.0))
                        .px_2()
                        .text_xs()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.macro_step_delay_ms = ms;
                            cx.notify();
                        })),
                    );
                }

                let delay_row = div()
                    .flex()
                    .flex_wrap()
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
                                    .text_xs()
                                    .text_color(color(TEXT_MUTED))
                                    .child("Step delay"),
                            )
                            .child(delay_tray),
                    )
                    .when(len > 0, |d| {
                        d.child(subtle_button("mr-macro-test", "Test").on_click(cx.listener(
                            move |_, _, _, _| {
                                play_macro_test(steps, len as u8);
                            },
                        )))
                    });

                panel.child(seq_well).child(record_row).child(delay_row)
            }
        }
    }

    fn render_turbo(&self, cx: &mut Context<Self>) -> Div {
        let profile = self.config.settings_for(self.edit_mac());
        let snap = self.selected_snapshot().copied().unwrap_or_default();
        let mut turbo_box = section_card_with_action(
            "Turbo rapid-fire",
            toggle_switch("mr-turbo-sw", profile.turbo.enabled).on_click(cx.listener(
                |this, _, _, cx| {
                    let s = this.config.settings_mut_for(this.edit_mac());
                    s.turbo.enabled = !s.turbo.enabled;
                    this.capturing_turbo_button = None;
                    this.open_turbo_dropdown = false;
                    this.commit_config(cx);
                },
            )),
        );
        if !profile.turbo.enabled {
            return turbo_box;
        }
        let turbo_dd_open = self.open_turbo_dropdown;
        let turbo_capturing = self.capturing_turbo_button.is_some();
        let turbo_dd_bounds = Rc::clone(&self.turbo_dropdown_bounds);
        let turbo_dd_btn = div()
            .id("mr-tb-dd")
            .relative()
            .h(px(32.0))
            .min_w(px(124.0))
            .px_3()
            .rounded(px(8.0))
            .bg(color(WELL_BG))
            .border_1()
            .border_color(color(if turbo_dd_open { ACCENT } else { BORDER }))
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .cursor_pointer()
            .hover(move |st| {
                st.bg(color(SURFACE_ALT))
                    .border_color(color(if turbo_dd_open { ACCENT } else { BORDER_STRONG }))
            })
            .on_click(cx.listener(|this, _, window, cx| {
                this.capturing_turbo_button = None;
                this.open_turbo_dropdown = !this.open_turbo_dropdown;
                if this.open_turbo_dropdown {
                    window.focus(&this.focus_handle);
                }
                cx.notify();
            }))
            .child(
                div().absolute().inset_0().child(
                    canvas(
                        move |bounds, _, _| {
                            *turbo_dd_bounds.borrow_mut() = bounds;
                        },
                        |_, _, _, _| {},
                    )
                    .size_full(),
                ),
            )
            .child(
                div()
                    .text_size(px(13.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(color(TEXT))
                    .whitespace_nowrap()
                    .child(profile.turbo.target.label()),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(color(TEXT_MUTED))
                    .child(if turbo_dd_open { "▴" } else { "▾" }),
            );

        let mut turbo_listen_btn = div()
            .id("mr-tb-listen")
            .h(px(32.0))
            .px_3()
            .rounded(px(8.0))
            .border_1()
            .border_color(color(if turbo_capturing { ACCENT } else { BORDER }))
            .bg(color(if turbo_capturing {
                SURFACE_HOVER
            } else {
                SURFACE_ALT
            }))
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(13.0))
            .font_weight(if turbo_capturing {
                FontWeight::MEDIUM
            } else {
                FontWeight::NORMAL
            })
            .text_color(color(if turbo_capturing {
                TEXT
            } else {
                TEXT_SECONDARY
            }))
            .whitespace_nowrap()
            .flex_shrink_0()
            .cursor_pointer()
            .hover(move |st| {
                if turbo_capturing {
                    st
                } else {
                    st.bg(color(SURFACE_HOVER))
                        .border_color(color(BORDER_STRONG))
                        .text_color(color(TEXT))
                }
            })
            .tooltip(text_tooltip(if turbo_capturing {
                "Press a button on your controller, or click / press Esc to cancel"
            } else if snap.active {
                "Press the button you want on your controller"
            } else {
                "Connect a controller to select a button by pressing it"
            }))
            .on_click(cx.listener(|this, _, window, cx| {
                this.toggle_turbo_button_capture(window, cx);
            }))
            .child(if turbo_capturing {
                "Press a button…"
            } else {
                "Press to select"
            });
        if !snap.active && !turbo_capturing {
            turbo_listen_btn = turbo_listen_btn.opacity(0.45);
        }

        let turbo_target_row = div()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                div()
                    .text_size(px(13.0))
                    .text_color(color(TEXT_SECONDARY))
                    .child("Target button"),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(turbo_dd_btn)
                    .child(turbo_listen_btn),
            );

        let mut turbo_rates = div().flex().flex_wrap().gap_2();
        for rate in [5u8, 10, 15, 20] {
            let active = profile.turbo.rate_hz == rate;
            turbo_rates = turbo_rates.child(
                pill_button(
                    SharedString::from(format!("mr-tbr-{rate}")),
                    format!("{rate} Hz"),
                    active,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    let s = this.config.settings_mut_for(this.edit_mac());
                    s.turbo.enabled = true;
                    s.turbo.rate_hz = rate;
                    this.commit_config(cx);
                })),
            );
        }

        turbo_box = turbo_box.child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_3()
                .child(turbo_target_row)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .text_size(px(13.0))
                                .text_color(color(TEXT_SECONDARY))
                                .child("Turbo rate"),
                        )
                        .child(turbo_rates),
                ),
        );

        if profile.emulation == EmulationMode::None {
            turbo_box = turbo_box.child(status_info_pill(
                "Enable Xbox 360, DualShock 4, or DualSense emulation for games to receive Turbo pulses",
            ));
        }

        turbo_box
    }

    fn render_motion_page(&self, cx: &mut Context<Self>) -> Div {
        let profile = self.config.settings_for(self.edit_mac());
        let snap = self.selected_snapshot().copied().unwrap_or_default();
        let tp_enabled = profile.touchpad_mouse;
        let mut tp_sens = div().flex().flex_wrap().gap_2();
        if !tp_enabled {
            tp_sens = tp_sens.opacity(0.45);
        }
        for (label, sens) in SENSITIVITY_STEPS {
            let active = tp_enabled && (profile.touchpad_sensitivity - sens).abs() < 0.01;
            tp_sens = tp_sens.child(
                pill_button(SharedString::from(format!("mr-tps-{label}")), label, active).on_click(
                    cx.listener(move |this, _, _, cx| {
                        let s = this.config.settings_mut_for(this.edit_mac());
                        s.touchpad_mouse = true;
                        s.touchpad_sensitivity = sens;
                        this.commit_config(cx);
                    }),
                ),
            );
        }

        let gyro_enabled = profile.gyro_mode != GyroAimMode::Off;
        let mut gyro_outputs = div().flex().flex_wrap().gap_2();
        for out_mode in GyroOutputMode::ALL {
            let active = profile.gyro_output == out_mode;
            gyro_outputs = gyro_outputs.child(
                pill_button(
                    SharedString::from(format!("mr-go-{}", out_mode.label())),
                    out_mode.label(),
                    active,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.config.settings_mut_for(this.edit_mac()).gyro_output = out_mode;
                    this.commit_config(cx);
                })),
            );
        }

        let mut gyro_modes = div().flex().flex_wrap().gap_1();
        for mode in GyroAimMode::ALL {
            let active = profile.gyro_mode == mode;
            gyro_modes = gyro_modes.child(
                pill_button(
                    SharedString::from(format!("mr-gm-{}", mode.label())),
                    mode.label(),
                    active,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.config.settings_mut_for(this.edit_mac()).gyro_mode = mode;
                    this.commit_config(cx);
                })),
            );
        }

        let mut gyro_sens = div().flex().flex_wrap().gap_2();
        if !gyro_enabled {
            gyro_sens = gyro_sens.opacity(0.45);
        }
        for (label, sens) in SENSITIVITY_STEPS {
            let active = gyro_enabled && (profile.gyro_sensitivity - sens).abs() < 0.01;
            gyro_sens = gyro_sens.child(
                pill_button(SharedString::from(format!("mr-gs-{label}")), label, active).on_click(
                    cx.listener(move |this, _, _, cx| {
                        let s = this.config.settings_mut_for(this.edit_mac());
                        if s.gyro_mode == GyroAimMode::Off {
                            s.gyro_mode = GyroAimMode::HoldL2;
                        }
                        s.gyro_sensitivity = sens;
                        this.commit_config(cx);
                    }),
                ),
            );
        }

        let gyro_dz_row = self.render_slider_row_range(
            "Gyro deadzone",
            format!("{:.1}°/s", profile.gyro_deadzone),
            profile.gyro_deadzone / MAX_GYRO_DZ,
            "0°/s",
            "8°/s",
            ACCENT,
            ActiveSlider::GyroDeadzone,
            cx,
        );

        let imu_readout = div()
            .px_3()
            .py_2()
            .rounded(px(8.0))
            .bg(color(WELL_BG))
            .border_1()
            .border_color(color(BORDER))
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .text_xs()
                    .text_color(color(TEXT_SECONDARY))
                    .child(format!(
                        "Gyro  P {:+.1} · Y {:+.1} · R {:+.1} °/s",
                        snap.gyro_dps[0], snap.gyro_dps[1], snap.gyro_dps[2]
                    )),
            )
            .child(div().text_xs().text_color(color(TEXT_MUTED)).child(format!(
                "Accel X {:+.2} · Y {:+.2} · Z {:+.2} g",
                snap.accel_g[0], snap.accel_g[1], snap.accel_g[2]
            )));

        let fs_on = profile.flick_stick_enabled;
        let mut fs_turn_pills = div().flex().flex_wrap().items_center().gap_1();
        if !fs_on {
            fs_turn_pills = fs_turn_pills.opacity(0.45);
        }
        for (label, ppt) in [
            ("2k", 2000.0f32),
            ("4k", 4000.0),
            ("8k", 8000.0),
            ("12k", 12000.0),
            ("16k", 16000.0),
        ] {
            let active = fs_on && (profile.flick_stick_pixels_per_turn - ppt).abs() < 100.0;
            fs_turn_pills = fs_turn_pills.child(
                pill_button(
                    SharedString::from(format!("mr-fs-ppt-{}", ppt as u32)),
                    label,
                    active,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    let s = this.config.settings_mut_for(this.edit_mac());
                    s.flick_stick_enabled = true;
                    s.flick_stick_pixels_per_turn = ppt;
                    this.commit_config(cx);
                })),
            );
        }
        fs_turn_pills = fs_turn_pills
            .child(
                subtle_button("mr-fs-dec", "-500").on_click(cx.listener(|this, _, _, cx| {
                    let s = this.config.settings_mut_for(this.edit_mac());
                    s.flick_stick_pixels_per_turn =
                        (s.flick_stick_pixels_per_turn - 500.0).max(200.0);
                    this.commit_config(cx);
                })),
            )
            .child(
                subtle_button("mr-fs-inc", "+500").on_click(cx.listener(|this, _, _, cx| {
                    let s = this.config.settings_mut_for(this.edit_mac());
                    s.flick_stick_pixels_per_turn =
                        (s.flick_stick_pixels_per_turn + 500.0).min(40_000.0);
                    this.commit_config(cx);
                })),
            );

        let mut fs_speed_pills = div().flex().flex_wrap().gap_1();
        if !fs_on {
            fs_speed_pills = fs_speed_pills.opacity(0.45);
        }
        for (label, ms) in [
            ("Snappy (40ms)", 40u16),
            ("Fast (80ms)", 80),
            ("Smooth (130ms)", 130),
        ] {
            let active = fs_on && profile.flick_stick_flick_ms == ms;
            fs_speed_pills = fs_speed_pills.child(
                pill_button(SharedString::from(format!("mr-fs-ms-{ms}")), label, active).on_click(
                    cx.listener(move |this, _, _, cx| {
                        let s = this.config.settings_mut_for(this.edit_mac());
                        s.flick_stick_enabled = true;
                        s.flick_stick_flick_ms = ms;
                        this.commit_config(cx);
                    }),
                ),
            );
        }

        let mut fs_thresh_pills = div().flex().flex_wrap().gap_1();
        if !fs_on {
            fs_thresh_pills = fs_thresh_pills.opacity(0.45);
        }
        for (label, th) in [("65%", 0.65f32), ("80%", 0.80), ("90%", 0.90)] {
            let active = fs_on && (profile.flick_stick_threshold - th).abs() < 0.02;
            fs_thresh_pills = fs_thresh_pills.child(
                pill_button(
                    SharedString::from(format!("mr-fs-th-{label}")),
                    label,
                    active,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    let s = this.config.settings_mut_for(this.edit_mac());
                    s.flick_stick_enabled = true;
                    s.flick_stick_threshold = th;
                    this.commit_config(cx);
                })),
            );
        }

        let mut flick_stick_box = div()
            .flex()
            .flex_col()
            .gap_2()
            .pt_3()
            .border_t_1()
            .border_color(color(BORDER))
            .child(setting_row(
                "Flick Stick (right stick)",
                "Snap-turn camera to stick angle & sweep smoothly via mouse (centers virtual R-stick)",
                toggle_switch("mr-fs-sw", fs_on).on_click(cx.listener(|this, _, _, cx| {
                    let s = this.config.settings_mut_for(this.edit_mac());
                    s.flick_stick_enabled = !s.flick_stick_enabled;
                    this.commit_config(cx);
                })),
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .text_color(color(if fs_on { TEXT_SECONDARY } else { TEXT_MUTED }))
                            .child(format!(
                                "360° counts: {} px",
                                profile.flick_stick_pixels_per_turn.round() as u32
                            )),
                    )
                    .child(fs_turn_pills),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .text_color(color(if fs_on { TEXT_SECONDARY } else { TEXT_MUTED }))
                            .child("Flick speed"),
                    )
                    .child(fs_speed_pills),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .text_color(color(if fs_on { TEXT_SECONDARY } else { TEXT_MUTED }))
                            .child("Engage threshold"),
                    )
                    .child(fs_thresh_pills),
            );

        if fs_on
            && (profile.gyro_output != GyroOutputMode::Mouse
                || profile.gyro_mode == GyroAimMode::Off)
        {
            let warn_msg = if profile.gyro_output != GyroOutputMode::Mouse {
                "Gyro is not mapped to Mouse — Flick Stick only turns horizontally; set \"Map gyro to\" to Mouse for vertical aiming"
            } else {
                "Gyro aim is Off — Flick Stick only turns horizontally; enable Gyro (Always On) for vertical aiming"
            };
            flick_stick_box = flick_stick_box.child(
                div()
                    .px_3()
                    .py_2()
                    .rounded(px(8.0))
                    .bg(color(WARN_SURFACE))
                    .border_1()
                    .border_color(color(WARN_BORDER))
                    .text_xs()
                    .text_color(color(WARN))
                    .child(warn_msg),
            );
        }

        let touchpad = section_card("Touchpad & Flick Stick")
            .flex_1()
            .child(setting_row(
                "Touchpad mouse",
                "Use the touchpad as a desktop pointer",
                toggle_switch("mr-tp-sw", profile.touchpad_mouse).on_click(cx.listener(
                    |this, _, _, cx| {
                        let s = this.config.settings_mut_for(this.edit_mac());
                        s.touchpad_mouse = !s.touchpad_mouse;
                        this.commit_config(cx);
                    },
                )),
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .text_color(color(if tp_enabled {
                                TEXT_SECONDARY
                            } else {
                                TEXT_MUTED
                            }))
                            .child("Touchpad sensitivity"),
                    )
                    .child(tp_sens),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        pill_button("mr-tp-scroll", "2-finger scroll", profile.touchpad_scroll)
                            .on_click(cx.listener(|this, _, _, cx| {
                                let s = this.config.settings_mut_for(this.edit_mac());
                                s.touchpad_scroll = !s.touchpad_scroll;
                                this.commit_config(cx);
                            })),
                    )
                    .child(
                        pill_button("mr-tp-tap", "Tap to click", profile.touchpad_tap_to_click)
                            .on_click(cx.listener(|this, _, _, cx| {
                                let s = this.config.settings_mut_for(this.edit_mac());
                                s.touchpad_tap_to_click = !s.touchpad_tap_to_click;
                                this.commit_config(cx);
                            })),
                    )
                    .child(
                        pill_button(
                            "mr-tp-split",
                            "Split L/R click",
                            profile.touchpad_split_click,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            let s = this.config.settings_mut_for(this.edit_mac());
                            s.touchpad_split_click = !s.touchpad_split_click;
                            this.commit_config(cx);
                        })),
                    ),
            )
            .child(flick_stick_box);
        let gyro = section_card("Gyro aim")
            .flex_1()
            .gap_3()
            .child(
                div()
                    .text_sm()
                    .text_color(color(TEXT_SECONDARY))
                    .child("Activation"),
            )
            .child(gyro_modes)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .when(!gyro_enabled, |d| d.opacity(0.45))
                    .child(
                        div()
                            .text_sm()
                            .text_color(color(if gyro_enabled {
                                TEXT_SECONDARY
                            } else {
                                TEXT_MUTED
                            }))
                            .child("Map gyro to"),
                    )
                    .child(gyro_outputs),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .text_color(color(if gyro_enabled {
                                TEXT_SECONDARY
                            } else {
                                TEXT_MUTED
                            }))
                            .child("Gyro sensitivity"),
                    )
                    .child(gyro_sens),
            )
            .child(gyro_dz_row)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        pill_button("mr-gy-yaw", "Yaw", profile.gyro_use_yaw).on_click(
                            cx.listener(|this, _, _, cx| {
                                let s = this.config.settings_mut_for(this.edit_mac());
                                s.gyro_use_yaw = !s.gyro_use_yaw;
                                this.commit_config(cx);
                            }),
                        ),
                    )
                    .child(
                        pill_button("mr-gy-roll", "Roll", profile.gyro_use_roll).on_click(
                            cx.listener(|this, _, _, cx| {
                                let s = this.config.settings_mut_for(this.edit_mac());
                                s.gyro_use_roll = !s.gyro_use_roll;
                                this.commit_config(cx);
                            }),
                        ),
                    )
                    .child(
                        pill_button("mr-gy-invx", "Invert X", profile.gyro_invert_x).on_click(
                            cx.listener(|this, _, _, cx| {
                                let s = this.config.settings_mut_for(this.edit_mac());
                                s.gyro_invert_x = !s.gyro_invert_x;
                                this.commit_config(cx);
                            }),
                        ),
                    )
                    .child(
                        pill_button("mr-gy-invy", "Invert Y", profile.gyro_invert_y).on_click(
                            cx.listener(|this, _, _, cx| {
                                let s = this.config.settings_mut_for(this.edit_mac());
                                s.gyro_invert_y = !s.gyro_invert_y;
                                this.commit_config(cx);
                            }),
                        ),
                    ),
            )
            .child(imu_readout);
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(20.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(color(TEXT))
                            .child("Motion & gyro"),
                    )
                    .child(self.render_raw_output_toggle(cx)),
            )
            .child(div().flex().gap_4().child(touchpad).child(gyro))
    }

    /// Page: Device info & hardware diagnostics
    fn render_device_info_page(&self, cx: &mut Context<Self>) -> Div {
        let connected = !self.handles.is_empty();
        let snap = self.selected_snapshot().copied().unwrap_or_default();

        let model_str = if !connected {
            "Disconnected".to_owned()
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
            "Unavailable".to_owned()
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
            "Unavailable".to_owned()
        };
        let hw_str = if connected && snap.hardware_version != 0 {
            format!("0x{:08X}", snap.hardware_version)
        } else {
            "Unavailable".to_owned()
        };
        let fw_date_raw = String::from_utf8_lossy(&snap.firmware_date);
        let fw_date_trimmed = fw_date_raw.trim_matches('\0').trim();
        let fw_date_str = if connected && !fw_date_trimmed.is_empty() {
            fw_date_trimmed.to_owned()
        } else {
            "Unavailable".to_owned()
        };
        let batt_str = if !connected {
            "—".to_owned()
        } else {
            let st = match snap.battery_status {
                BatteryStatus::Charging => "Charging",
                BatteryStatus::Full => "Full",
                BatteryStatus::Discharging => "Discharging",
                BatteryStatus::TempOrVoltageError => "Temp/Volt Err",
                BatteryStatus::Unknown => "Unknown",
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
            let hp = if snap.headphone_connected { "Jack In" } else { "No Jack" };
            let mic = if snap.mic_muted_hw {
                "Mic Muted"
            } else if snap.mic_connected {
                "Mic Ready"
            } else if snap.is_ds4() {
                "No Mic"
            } else {
                "Internal Mic"
            };
            format!("{hp} · {mic}")
        };

        let copy_summary = format!(
            "Model: {model_str}\nVID:PID: {vid_pid_str}\nMAC: {mac_str}\nTransport: {transport_str}\nFirmware: {fw_str}\nBuild Date: {fw_date_str}\nHardware: {hw_str}\nBattery: {batt_str}\nPolling: {poll_str}\nConnected: {conn_dur}\nIdle: {idle_dur}\nAudio: {audio_str}"
        );

        let info_card = section_card_with_action(
            "Hardware diagnostics",
            subtle_button("di-copy-btn", "Copy info").on_click(cx.listener(move |this, _, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(copy_summary.clone()));
                this.set_status_notice("Device info copied to clipboard", Some(NOTICE_TTL));
                cx.notify();
            })),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap_3()
                .child(info_kv_tile("Controller Model", model_str))
                .child(info_kv_tile("VID : PID", vid_pid_str))
                .child(info_kv_tile("MAC Address", mac_str))
                .child(info_kv_tile("Transport", transport_str))
                .child(info_kv_tile("Firmware Version", fw_str))
                .child(info_kv_tile("Firmware Build", fw_date_str))
                .child(info_kv_tile("Hardware Version", hw_str))
                .child(info_kv_tile("Battery", batt_str))
                .child(info_kv_tile("Polling Rate", poll_str))
                .child(info_kv_tile("Connection Time", conn_dur))
                .child(info_kv_tile("Idle Time", idle_dur))
                .child(info_kv_tile("Audio / Mic", audio_str)),
        );

        let mut caps_grid = div().flex().flex_wrap().gap_2();
        if !snap.is_ds4() {
            for cap in ["Adaptive Triggers", "Haptic Feedback", "Player Indicator LEDs", "Mic Mute LED"] {
                caps_grid = caps_grid.child(status_inset_pill(cap, connected));
            }
        }
        for cap in ["Lightbar RGB", "Touchpad", "Motion IMU", "Dual Rumble Motors"] {
            caps_grid = caps_grid.child(status_inset_pill(cap, connected));
        }

        let bt_idle_mins = self.config.bt_idle_disconnect_mins;
        let selected_bt_mac = self
            .selected_snapshot()
            .filter(|s| s.transport == Transport::Bluetooth && s.mac_address != [0; 6])
            .map(|s| s.mac_address);

        let mut bt_controls = div().flex().items_center();

        if let Some(mac) = selected_bt_mac {
            bt_controls = bt_controls.child(
                subtle_button("di-bt-disc-now", "Disconnect Now").on_click(cx.listener(
                    move |this, _, _, cx| {
                        if let Some(engine) = &this.engine {
                            match engine.disconnect_bluetooth_mac(mac) {
                                Ok(()) => this.set_status_notice(
                                    "Bluetooth controller disconnected",
                                    Some(NOTICE_TTL),
                                ),
                                Err(e) => this.set_status_notice(
                                    format!("Bluetooth disconnect failed: {e}"),
                                    Some(NOTICE_ERROR_TTL),
                                ),
                            }
                            cx.notify();
                        }
                    },
                )),
            );
        }

        let bt_power_card = section_card("Bluetooth power")
            .child(
                setting_row(
                    "Bluetooth auto-disconnect",
                    "Drop Bluetooth after inactivity so the controller powers off",
                    bt_controls,
                )
                .pb_0(),
            )
            .child(self.render_slider_row_range(
                "",
                if bt_idle_mins == 0 {
                    "Off".to_owned()
                } else {
                    format!("{bt_idle_mins} min")
                },
                f32::from(bt_idle_mins.min(BT_IDLE_MAX_MINS)) / f32::from(BT_IDLE_MAX_MINS),
                "Off",
                "60 min",
                if bt_idle_mins == 0 { TEXT_MUTED } else { ACCENT },
                ActiveSlider::BtIdleMinutes,
                cx,
            ));

        let caps_card = section_card("Supported device features").child(caps_grid);

        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_size(px(22.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(color(TEXT))
                            .child("Device info"),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(color(TEXT_MUTED))
                            .child("Controller firmware, hardware identifiers, and supported features"),
                    ),
            )
            .child(info_card)
            .child(bt_power_card)
            .child(caps_card)
    }

    /// Page 6: My profiles
    /// Page 7: Settings (app lifecycle, system drivers, and local config — zero duplicated controls)
    fn render_settings_page(&self, cx: &mut Context<Self>) -> Div {
        let bg_on = self.config.work_in_background;
        let start_min_on = self.config.start_minimized;
        let sep_batt_tray_on = self.config.separate_battery_tray_icon;
        let startup_on = self.run_at_startup;
        #[cfg(target_os = "macos")]
        let (vigem, hidhide) = (
            crate::drivers::accessibility_granted(),
            crate::drivers::input_monitoring_granted(),
        );
        #[cfg(not(target_os = "macos"))]
        let (vigem, hidhide) = (self.vigem_available, self.hidhide_available);
        let all_drivers_ok = vigem && hidhide && (cfg!(target_os = "macos") || self.vds_available);

        let hardware_summary = if let Some(s) = self.selected_snapshot() {
            let model = crate::protocol::constants::model_name(s.product_id);
            let tr = match s.transport {
                Transport::Usb => "USB",
                Transport::Bluetooth => "BT",
            };
            if self.handles.len() > 1 {
                format!("{} connected · {model} ({tr})", self.handles.len())
            } else {
                format!("{model} ({tr})")
            }
        } else {
            "None detected".to_owned()
        };

        let no_tray_host = cfg!(target_os = "linux") && !native_window::tray_host_available();
        let startup_card = section_card("Startup & tray")
            .flex_1()
            .when(no_tray_host, |card| {
                card.child(
                    div()
                        .px_3()
                        .py_2()
                        .rounded(px(8.0))
                        .bg(color(WARN_SURFACE))
                        .border_1()
                        .border_color(color(WARN_BORDER))
                        .text_xs()
                        .text_color(color(WARN))
                        .child(
                            "No system tray detected in this session. Closing the window will quit DSMaster instead of hiding to the tray.",
                        ),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(setting_row(
                        "Work in background",
                        "Keep running in the system tray when closing the window",
                        toggle_switch("set-bg-sw", bg_on).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.config.work_in_background = !this.config.work_in_background;
                                if !this.config.work_in_background {
                                    this.config.start_minimized = false;
                                }
                                this.commit_config(cx);
                            },
                        )),
                    ))
                    .child(setting_row(
                        "Start minimized",
                        "Launch silently into the system tray at startup",
                        toggle_switch("set-min-sw", start_min_on).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.config.start_minimized = !this.config.start_minimized;
                                if this.config.start_minimized {
                                    this.config.work_in_background = true;
                                }
                                this.commit_config(cx);
                            },
                        )),
                    ))
                    .child(setting_row(
                        "Separate battery tray icon",
                        platform_text::SEPARATE_BATTERY_TRAY_DESC,
                        toggle_switch("set-sep-batt-tray-sw", sep_batt_tray_on).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.config.separate_battery_tray_icon =
                                    !this.config.separate_battery_tray_icon;
                                this.commit_config(cx);
                            }),
                        ),
                    ))
                    .child(setting_row(
                        platform_text::RUN_AT_STARTUP_TITLE,
                        platform_text::RUN_AT_STARTUP_DESC,
                        toggle_switch("set-startup-sw", startup_on).on_click(cx.listener(
                            |this, _, _, cx| {
                                let next = !this.run_at_startup;
                                match set_run_at_startup(next) {
                                    Ok(()) => {
                                        this.run_at_startup = next;
                                        this.clear_status_notice();
                                    }
                                    Err(e) => {
                                        this.set_status_notice(
                                            format!(
                                                "{}: {e}",
                                                platform_text::RUN_AT_STARTUP_ERROR_PREFIX
                                            ),
                                            Some(NOTICE_ERROR_TTL),
                                        );
                                    }
                                }
                                cx.notify();
                            },
                        )),
                    )),
            )
            .child(
                div()
                    .mt_auto()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .pt_3()
                    .border_t_1()
                    .border_color(color(BORDER))
                    .child(
                        subtle_button("set-hide-tray", "Hide to tray").on_click(cx.listener(
                            |this, _, window, cx| {
                                this.hide_to_tray(window, cx);
                            },
                        )),
                    )
                    .child(
                        danger_button("set-quit", "Quit DSMaster").on_click(cx.listener(
                            |this, _, _, cx| {
                                this.quit_app(cx);
                            },
                        )),
                    ),
            );

        let active_install = self
            .driver_install
            .as_ref()
            .map(|job| (job.kind, job.phase()));
        let any_installing = active_install.is_some();

        let driver_row_control = |kind: DriverKind,
                                  installed: bool,
                                  btn_id: &'static str|
         -> Div {
            if installed {
                return driver_status_pill(true);
            }
            if let Some((active_kind, phase)) = active_install.as_ref()
                && *active_kind == kind
            {
                let label = match phase {
                    DriverInstallPhase::Downloading => platform_text::DRIVER_PHASE_DOWNLOADING,
                    DriverInstallPhase::RunningInstaller => platform_text::DRIVER_PHASE_RUNNING,
                    DriverInstallPhase::Finished(_) => "Finishing…",
                };
                return div()
                    .h(px(28.0))
                    .px_3()
                    .rounded(px(6.0))
                    .bg(color(SURFACE_ALT))
                    .border_1()
                    .border_color(color(BORDER_STRONG))
                    .flex()
                    .items_center()
                    .text_size(px(13.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(color(ACCENT))
                    .whitespace_nowrap()
                    .child(label);
            }

            let mut install_btn = div()
                .id(btn_id)
                .h(px(28.0))
                .px_3()
                .rounded(px(6.0))
                .bg(color(if any_installing {
                    SURFACE_ALT
                } else {
                    ACCENT_SOLID
                }))
                .border_1()
                .border_color(color(if any_installing {
                    BORDER
                } else {
                    ACCENT_SOLID
                }))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(13.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(color(if any_installing {
                    TEXT_MUTED
                } else {
                    ACCENT_FG
                }))
                .whitespace_nowrap()
                .child(platform_text::DRIVER_INSTALL_BUTTON);

            if !any_installing {
                install_btn = install_btn
                    .cursor_pointer()
                    .hover(|s| {
                        s.bg(color(ACCENT_SOLID_HOVER))
                            .border_color(color(ACCENT_SOLID_HOVER))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.start_driver_install(kind, cx);
                    }));
            }

            div()
                .flex()
                .items_center()
                .gap_2()
                .flex_shrink_0()
                .child(driver_status_pill(false))
                .child(install_btn)
        };

        let drivers_footer = if let Some((kind, phase)) = active_install.as_ref() {
            let msg = match phase {
                DriverInstallPhase::Downloading => {
                    platform_text::driver_footer_downloading(kind.display_name())
                }
                DriverInstallPhase::RunningInstaller => {
                    platform_text::driver_footer_running(kind.display_name())
                }
                DriverInstallPhase::Finished(_) => {
                    format!("Refreshing {} status...", kind.display_name())
                }
            };
            Some(status_info_pill(msg))
        } else if all_drivers_ok {
            None
        } else {
            Some(status_info_pill(platform_text::DRIVERS_MISSING_HINT))
        };

        let mut drivers_card = section_card_with_action(
            platform_text::DRIVERS_CARD_TITLE,
            subtle_button("set-recheck-drv", "Recheck").on_click(cx.listener(|this, _, _, cx| {
                this.recheck_drivers();
                this.sync_tray_state();
                this.set_status_notice(platform_text::DRIVERS_REFRESHED_NOTICE, Some(NOTICE_TTL));
                cx.notify();
            })),
        )
        .flex_1()
        .child(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(setting_row(
                    platform_text::VIGEM_ROW_TITLE,
                    platform_text::VIGEM_ROW_DESC,
                    driver_row_control(DriverKind::VigemBus, vigem, "drv-inst-vigem"),
                ))
                .child(setting_row(
                    platform_text::HIDHIDE_ROW_TITLE,
                    platform_text::HIDHIDE_ROW_DESC,
                    driver_row_control(DriverKind::HidHide, hidhide, "drv-inst-hidhide"),
                ))
                .child(setting_row(
                    platform_text::VDS_ROW_TITLE,
                    platform_text::VDS_ROW_DESC,
                    if cfg!(target_os = "macos") {
                        status_info_pill("Not supported")
                    } else {
                        driver_row_control(DriverKind::UsbipWin2, self.vds_available, "drv-inst-usbip")
                    },
                ))
                .child(setting_row(
                    "Active hardware",
                    "Controllers currently detected over USB or Bluetooth",
                    div()
                        .h(px(28.0))
                        .px_3()
                        .rounded(px(6.0))
                        .bg(color(WELL_BG))
                        .border_1()
                        .border_color(color(BORDER))
                        .flex()
                        .items_center()
                        .text_size(px(13.0))
                        .text_color(color(if self.handles.is_empty() {
                            TEXT_MUTED
                        } else {
                            TEXT_SECONDARY
                        }))
                        .child(hardware_summary),
                )),
        );
        if let Some(footer) = drivers_footer {
            drivers_card = drivers_card.child(
                div()
                    .mt_auto()
                    .pt_3()
                    .border_t_1()
                    .border_color(color(BORDER))
                    .child(footer),
            );
        }

        let cfg_path_str = config_path()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| platform_text::CONFIG_PATH_FALLBACK.to_owned());

        let config_card = section_card("Configuration & data")
            .child(
                div()
                    .text_size(px(13.0))
                    .text_color(color(TEXT_MUTED))
                    .child("Profiles and app preferences are saved locally in TOML format"),
            )
            .child(
                div()
                    .px_3()
                    .py_2()
                    .rounded(px(8.0))
                    .bg(color(WELL_BG))
                    .border_1()
                    .border_color(color(BORDER))
                    .text_size(px(13.0))
                    .text_color(color(TEXT_SECONDARY))
                    .child(cfg_path_str),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .child(
                                subtle_button("set-open-cfg", "Open config folder").on_click(
                                    cx.listener(|this, _, _, cx| {
                                        if let Err(e) = open_config_dir() {
                                            this.set_status_notice(
                                                format!("Failed to open folder: {e}"),
                                                Some(NOTICE_ERROR_TTL),
                                            );
                                            cx.notify();
                                        }
                                    }),
                                ),
                            )
                            .child(
                                subtle_button("set-reload-cfg", "Reload from disk").on_click(
                                    cx.listener(|this, _, _, cx| {
                                        this.config = load_config();
                                        this.sync_picker_hsv();
                                        if let Some(engine) = &this.engine {
                                            engine.apply_config(&this.config);
                                            if this.hidhide_available {
                                                let _ = engine
                                                    .set_cloak_enabled(this.config.cloak_physical);
                                            }
                                        }
                                        this.sync_tray_state();
                                        this.set_status_notice(
                                            "Configuration reloaded",
                                            Some(NOTICE_TTL),
                                        );
                                        cx.notify();
                                    }),
                                ),
                            ),
                    )
                    .child(
                        danger_button("set-reset-cfg", "Reset all settings").on_click(cx.listener(
                            |this, _, _, cx| {
                                this.config = AppConfig::default();
                                this.sync_picker_hsv();
                                if let Some(engine) = &this.engine {
                                    engine.apply_config(&this.config);
                                    if this.hidhide_available {
                                        let _ = engine.set_cloak_enabled(false);
                                    }
                                }
                                let _ = save_config(&this.config);
                                this.sync_tray_state();
                                this.set_status_notice(
                                    "Settings reset to defaults",
                                    Some(NOTICE_TTL),
                                );
                                cx.notify();
                            },
                        )),
                    ),
            );

        let checking_updates = self.update_check.is_some();
        let active_upd_phase = self.update_install_label();
        let updates_busy = checking_updates || active_upd_phase.is_some();

        let check_btn = if updates_busy {
            div()
                .h(px(32.0))
                .px_3()
                .rounded(px(8.0))
                .border_1()
                .border_color(color(BORDER))
                .bg(color(SURFACE_ALT))
                .flex()
                .items_center()
                .text_size(px(13.0))
                .text_color(color(TEXT_MUTED))
                .whitespace_nowrap()
                .child(if checking_updates {
                    "Checking…"
                } else {
                    active_upd_phase.unwrap_or("Updating…")
                })
                .into_any_element()
        } else {
            subtle_button("set-check-updates", "Check now")
                .on_click(cx.listener(|this, _, _, cx| {
                    this.start_update_check(true, cx);
                }))
                .into_any_element()
        };

        let mut version_badges = div().flex().items_center().gap_2();
        if let Some(msg) = self.update_status_text.as_ref() {
            let status_pill = if self.available_update.is_none() && msg.starts_with("Up to date") {
                status_inset_pill(msg.clone(), true)
            } else {
                status_info_pill(msg.clone())
            };
            version_badges = version_badges.child(status_pill);
        }
        version_badges = version_badges.child(
            div()
                .h(px(28.0))
                .px_3()
                .rounded(px(6.0))
                .bg(color(WELL_BG))
                .border_1()
                .border_color(color(BORDER))
                .flex()
                .items_center()
                .text_size(px(13.0))
                .text_color(color(TEXT_SECONDARY))
                .child(format!("v{CURRENT_VERSION}")),
        );
        if let Some(rel) = self.available_update.as_ref() {
            version_badges = version_badges.child(
                div()
                    .h(px(28.0))
                    .px_3()
                    .rounded(px(6.0))
                    .bg(color(SURFACE_ALT))
                    .border_1()
                    .border_color(color(BORDER_STRONG))
                    .flex()
                    .items_center()
                    .text_size(px(13.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(color(ACCENT))
                    .child(format!("→ v{}", rel.version)),
            );
        }

        let mut updates_card = section_card_with_action("Updates", check_btn).child(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(setting_row(
                    "Check for updates on startup",
                    "Quietly check GitHub Releases for new DSMaster versions",
                    toggle_switch("set-auto-upd-sw", self.config.auto_check_updates).on_click(
                        cx.listener(|this, _, _, cx| {
                            this.config.auto_check_updates = !this.config.auto_check_updates;
                            this.commit_config(cx);
                        }),
                    ),
                ))
                .child(setting_row(
                    "Installed version",
                    "Source: GitHub Releases (tassak-dozu/DSMaster)",
                    version_badges,
                )),
        );

        if let Some(rel) = self.available_update.as_ref() {
            let release_url = rel.release_url.clone();
            let install_ctl = if let Some(label) = active_upd_phase {
                div()
                    .h(px(32.0))
                    .px_3()
                    .rounded(px(8.0))
                    .bg(color(SURFACE_ALT))
                    .border_1()
                    .border_color(color(BORDER_STRONG))
                    .flex()
                    .items_center()
                    .text_size(px(13.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(color(ACCENT))
                    .whitespace_nowrap()
                    .child(label)
                    .into_any_element()
            } else {
                div()
                    .id("set-install-update")
                    .h(px(32.0))
                    .px_3()
                    .rounded(px(8.0))
                    .bg(color(ACCENT_SOLID))
                    .border_1()
                    .border_color(color(ACCENT_SOLID))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(13.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(color(ACCENT_FG))
                    .whitespace_nowrap()
                    .cursor_pointer()
                    .hover(|s| {
                        s.bg(color(ACCENT_SOLID_HOVER))
                            .border_color(color(ACCENT_SOLID_HOVER))
                    })
                    .child("Update & restart")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.start_update_install(cx);
                    }))
                    .into_any_element()
            };

            updates_card = updates_card.child(
                div()
                    .pt_3()
                    .border_t_1()
                    .border_color(color(BORDER))
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_end()
                    .gap_2()
                    .child(
                        subtle_button("set-release-notes", "Release notes").on_click(cx.listener(
                            move |this, _, _, cx| {
                                if let Err(err) = open_release_url(&release_url) {
                                    this.set_status_notice(err, Some(NOTICE_ERROR_TTL));
                                    cx.notify();
                                }
                            },
                        )),
                    )
                    .child(install_ctl),
            );
        }

        let notif_on = self.config.notifications_enabled;
        let notif_conn_on = self.config.notify_connect_disconnect;
        let notif_low_on = self.config.notify_low_battery;
        let custom_popup_on = self.config.custom_popup_notifications;
        let popup_sound_on = self.config.popup_sound_enabled;
        let popup_sound_active = custom_popup_on && popup_sound_on;
        let cur_popup_volume = self.config.popup_volume_percent.min(100);
        let cur_appearance = self.config.controller_appearance;
        let cur_popup_scale = self.config.popup_scale_percent.clamp(50, 200);

        let mut appearance_pills = div().flex().flex_wrap().gap_1();
        for opt in ControllerAppearance::ALL {
            appearance_pills = appearance_pills.child(
                pill_button(
                    SharedString::from(format!("set-appear-{}", opt.label())),
                    opt.label(),
                    cur_appearance == opt,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.config.controller_appearance = opt;
                    this.commit_config(cx);
                    let payload = this.sample_toast_payload(false);
                    this.show_connection_popup(payload, cx);
                })),
            );
        }

        let mut scale_pills = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1()
            .child(subtle_button("set-popup-scale-dec", "−").on_click(cx.listener(
                |this, _, _, cx| {
                    let cur = this.config.popup_scale_percent.clamp(50, 200);
                    this.config.popup_scale_percent = cur.saturating_sub(10).max(50);
                    this.commit_config(cx);
                    let payload = this.sample_toast_payload(false);
                    this.show_connection_popup(payload, cx);
                },
            )));
        for pct in [75u16, 100, 125, 150, 175, 200] {
            scale_pills = scale_pills.child(
                pill_button(
                    SharedString::from(format!("set-popup-scale-{pct}")),
                    format!("{pct}%"),
                    cur_popup_scale == pct,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.config.popup_scale_percent = pct;
                    this.commit_config(cx);
                    let payload = this.sample_toast_payload(false);
                    this.show_connection_popup(payload, cx);
                })),
            );
        }
        scale_pills = scale_pills.child(subtle_button("set-popup-scale-inc", "+").on_click(
            cx.listener(|this, _, _, cx| {
                let cur = this.config.popup_scale_percent.clamp(50, 200);
                this.config.popup_scale_percent = (cur + 10).min(200);
                this.commit_config(cx);
                let payload = this.sample_toast_payload(false);
                this.show_connection_popup(payload, cx);
            }),
        ));

        let power_notif_card = section_card_with_action(
            "Notifications",
            subtle_button("set-test-popup", "Test popup").on_click(cx.listener(
                |this, _, _, cx| {
                    if this.config.custom_popup_notifications {
                        let payload = this.sample_toast_payload(this.config.popup_sound_enabled);
                        this.show_connection_popup(payload, cx);
                    } else if let Some(tray) = &this.tray {
                        let sample = this.sample_toast_payload(false);
                        let model = crate::protocol::constants::model_name(sample.product_id);
                        let body = format_connected_notification_body(
                            sample.transport,
                            sample.battery_percent.unwrap_or(85),
                            sample.battery_status,
                        );
                        tray.show_notification(format!("{model} Connected"), body, false);
                    }
                },
            )),
        )
            .flex_1()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(setting_row(
                        "Desktop notifications",
                        "Show notifications when controllers connect, disconnect, or run low",
                        toggle_switch("set-notif-all-sw", notif_on).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.config.notifications_enabled =
                                    !this.config.notifications_enabled;
                                this.commit_config(cx);
                            },
                        )),
                    ))
                    .child(setting_row(
                        "Custom popup notifications",
                        platform_text::CUSTOM_POPUP_DESC,
                        toggle_switch("set-notif-custom-sw", notif_on && custom_popup_on).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.config.custom_popup_notifications =
                                    !this.config.custom_popup_notifications;
                                if this.config.custom_popup_notifications {
                                    this.config.notifications_enabled = true;
                                }
                                this.commit_config(cx);
                            }),
                        ),
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                setting_row(
                                    "Custom popup sound effect",
                                    "Play the custom chime when the controller popup appears",
                                    toggle_switch("set-notif-sound-sw", popup_sound_active)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.config.popup_sound_enabled =
                                                !this.config.popup_sound_enabled;
                                            this.commit_config(cx);
                                        })),
                                )
                                .pb_0(),
                            )
                            .child(self.render_slider_row_range(
                                "",
                                format!("{cur_popup_volume}%"),
                                cur_popup_volume as f32 / 100.0,
                                "0%",
                                "100%",
                                if popup_sound_active {
                                    ACCENT
                                } else {
                                    TEXT_MUTED
                                },
                                ActiveSlider::PopupVolume,
                                cx,
                            )),
                    )
                    .child(
                        div()
                            .pt_2()
                            .border_t_1()
                            .border_color(color(BORDER))
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(color(TEXT))
                                    .child("Custom popup controller artwork"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(color(TEXT_MUTED))
                                    .child("Choose DualSense artwork. DualShock 4 uses its own model."),
                            )
                            .child(appearance_pills),
                    )
                    .child(
                        div()
                            .pt_2()
                            .border_t_1()
                            .border_color(color(BORDER))
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(color(TEXT))
                                            .child("Custom popup size"),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(color(TEXT_MUTED))
                                            .child(format!("{cur_popup_scale}%")),
                                    ),
                            )
                            .child(scale_pills),
                    )
                    .child(
                        div()
                            .pt_2()
                            .border_t_1()
                            .border_color(color(BORDER))
                            .child(setting_row(
                                "Connect & disconnect alerts",
                                "Notify when a controller connects or disconnects",
                                toggle_switch("set-notif-conn-sw", notif_on && notif_conn_on)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.config.notify_connect_disconnect =
                                            !this.config.notify_connect_disconnect;
                                        if this.config.notify_connect_disconnect {
                                            this.config.notifications_enabled = true;
                                        }
                                        this.commit_config(cx);
                                    })),
                            )),
                    )
                    .child(setting_row(
                        "Low battery alerts",
                        "Warn when battery drops to your low-battery threshold",
                        toggle_switch("set-notif-low-sw", notif_on && notif_low_on).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.config.notify_low_battery = !this.config.notify_low_battery;
                                if this.config.notify_low_battery {
                                    this.config.notifications_enabled = true;
                                }
                                this.commit_config(cx);
                            }),
                        ),
                    )),
            );

        let dsu_on = self.config.dsu_enabled;
        let dsx_on = self.config.dsx_udp_enabled;
        let dsu_status = self
            .engine
            .as_ref()
            .map(Engine::dsu_status)
            .unwrap_or_default();
        let dsx_status = self
            .engine
            .as_ref()
            .map(Engine::dsx_udp_status)
            .unwrap_or_default();

        let dsu_status_text = if !dsu_on {
            "Off".to_owned()
        } else if let Some(err) = dsu_status.last_error.as_ref() {
            err.clone()
        } else if dsu_status.running {
            format!(
                "Listening 127.0.0.1:{} · {} client{}",
                dsu_status.port,
                dsu_status.subscriber_count,
                if dsu_status.subscriber_count == 1 {
                    ""
                } else {
                    "s"
                }
            )
        } else {
            format!("Starting on :{}", self.config.dsu_port)
        };

        let dsx_status_text = if !dsx_on {
            "Off".to_owned()
        } else if let Some(err) = dsx_status.last_error.as_ref() {
            err.clone()
        } else if dsx_status.running {
            let state_label = if dsx_status.override_active {
                "Mod override active"
            } else {
                "Waiting for mods"
            };
            format!(
                "Listening 127.0.0.1:{} · {state_label} ({} pkts)",
                dsx_status.port, dsx_status.packets_received
            )
        } else {
            format!("Starting on :{}", self.config.dsx_udp_port)
        };

        let mut integrations_card = section_card("Integrations (CemuHook & DSX Mods)")
            .flex_1()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(setting_row(
                        "CemuHook / DSU server",
                        "Stream calibrated gyro, accel & touchpad to emulators (Cemu, Dolphin, Ryujinx, RPCS3)",
                        toggle_switch("set-dsu-sw", dsu_on).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.config.dsu_enabled = !this.config.dsu_enabled;
                                this.commit_config(cx);
                            },
                        )),
                    ))
                    .child(if dsu_on && dsu_status.running && dsu_status.last_error.is_none() {
                        status_inset_pill(dsu_status_text, true)
                    } else {
                        status_info_pill(dsu_status_text)
                    })
                    .child(
                        div()
                            .pt_2()
                            .border_t_1()
                            .border_color(color(BORDER))
                            .child(setting_row(
                                "DSX UDP mod server",
                                "Listen on DSX's UDP port (6969) so game mods can drive adaptive triggers & LEDs",
                                toggle_switch("set-dsx-udp-sw", dsx_on).on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.config.dsx_udp_enabled = !this.config.dsx_udp_enabled;
                                        this.commit_config(cx);
                                    },
                                )),
                            )),
                    )
                    .child(if dsx_on && dsx_status.running && dsx_status.last_error.is_none() {
                        status_inset_pill(dsx_status_text, true)
                    } else {
                        status_info_pill(dsx_status_text)
                    }),
            );

        if dsx_on && dsx_status.override_active {
            integrations_card = integrations_card.child(
                div()
                    .mt_auto()
                    .pt_3()
                    .border_t_1()
                    .border_color(color(BORDER))
                    .flex()
                    .items_center()
                    .justify_end()
                    .child(
                        subtle_button("set-dsx-reset", "Reset mod override").on_click(
                            cx.listener(|this, _, _, cx| {
                                if let Some(engine) = &this.engine {
                                    engine.clear_dsx_override();
                                }
                                this.set_status_notice(
                                    "Cleared DSX mod override",
                                    Some(NOTICE_TTL),
                                );
                                cx.notify();
                            }),
                        ),
                    ),
            );
        }

        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_size(px(22.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(color(TEXT))
                            .child("Settings"),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(color(TEXT_MUTED))
                            .child(
                                platform_text::SETTINGS_SUBTITLE,
                            ),
                    ),
            )
            .child(self.render_settings_tabs(!all_drivers_ok, cx))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .children(match self.settings_tab {
                        SettingsTab::General => {
                            vec![startup_card.into_any_element(), power_notif_card.into_any_element()]
                        }
                        SettingsTab::Drivers => vec![drivers_card.into_any_element()],
                        SettingsTab::Integrations => vec![integrations_card.into_any_element()],
                        SettingsTab::Updates => {
                            vec![updates_card.into_any_element(), config_card.into_any_element()]
                        }
                    })
                    // Each tab's cards ease in when it is picked.
                    .with_animation(
                        ("settings-tab-in", self.settings_tab as usize),
                        Animation::new(Duration::from_millis(200)).with_easing(ease_out_quint()),
                        |el, t| el.opacity(t).relative().top(px(6.0 * (1.0 - t))),
                    ),
            )
    }

    /// Underlined tab strip for the Settings page; `drivers_attention` puts a warning dot on
    /// Drivers.
    fn render_settings_tabs(&self, drivers_attention: bool, cx: &mut Context<Self>) -> Div {
        let mut strip = div().flex().gap_5().border_b_1().border_color(color(BORDER));
        for tab in SettingsTab::ALL {
            let on = self.settings_tab == tab;
            strip = strip.child(
                div()
                    .id(("settings-tab", tab as usize))
                    .h(px(36.0))
                    // Overlap the strip's hairline so the active underline replaces it.
                    .mb(px(-1.0))
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .border_b_2()
                    .border_color(color(if on { TEXT } else { 0x00000000 }))
                    .text_size(px(14.0))
                    .font_weight(if on { FontWeight::MEDIUM } else { FontWeight::NORMAL })
                    .text_color(color(if on { TEXT } else { TEXT_SECONDARY }))
                    .cursor_pointer()
                    .hover(|s| s.text_color(color(TEXT)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.settings_tab = tab;
                        cx.notify();
                    }))
                    .child(tab.label())
                    .when(tab == SettingsTab::Drivers && drivers_attention, |d| {
                        d.child(div().size(px(6.0)).rounded_full().bg(color(WARN)))
                    }),
            );
        }
        strip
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
        let mut ui_perf = crate::perf::ui_render_scope();
        self.window_active = window.is_window_active();
        self.sync_from_engine();
        self.read_snapshots();

        // Page-switch transition: remember where we came from and when; every frame derives
        // its animation state from the elapsed time.
        if self.page != self.shown_page {
            self.page_transition = Some((self.shown_page, Instant::now()));
            self.shown_page = self.page;
            if self.page == ActivePage::Motion {
                self.main_scroll.set_offset(point(px(0.), px(0.)));
            }
            self.remap_panel = None;
            self.remap_action_tab = None;
            self.show_common_keys = false;
            self.recording_hotkey = None;
            self.open_turbo_dropdown = false;
            self.capturing_turbo_button = None;
            self.capturing_remap_button = None;
            self.auto_deadzone = None;
        }
        let transition = self.page_transition.and_then(|(from, at)| {
            let elapsed_ms = at.elapsed().as_secs_f32() * 1000.0;
            let total = transition_ms(from.stage_kind(), self.page.stage_kind());
            (elapsed_ms < total).then_some((from, elapsed_ms))
        });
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
            ActivePage::Buttons => self.render_buttons_page(window, cx),
            ActivePage::Motion => self.render_motion_page(cx),
            ActivePage::DeviceInfo => self.render_device_info_page(cx),
            ActivePage::Settings => self.render_settings_page(cx),
        };

        let mut canvas_inner = div()
            .id("main-scroll")
            .track_scroll(&self.main_scroll)
            .flex()
            .flex_col()
            .flex_1()
            .min_h(px(0.0))
            .overflow_y_scroll()
            .px_6()
            .py_4()
            .gap_4();

        if self.page != ActivePage::Settings {
            canvas_inner = canvas_inner.child(self.render_top_profile_bar(cx));
        }

        if let Some(banner) = self.render_update_banner(cx) {
            canvas_inner = canvas_inner.child(banner);
        }
        if let Some(banner) = self.render_setup_banner(cx) {
            canvas_inner = canvas_inner.child(banner);
        }
        if let Some(banner) = self.render_dsx_import_banner(cx) {
            canvas_inner = canvas_inner.child(banner);
        }

        let to_stage = self.page.stage_kind();
        if to_stage != StageKind::None {
            let (from_page, elapsed_ms) = transition.unwrap_or((self.page, 0.0));
            let frame = stage_frame(from_page.stage_kind(), to_stage, elapsed_ms);
            // While morphing into the 3D stage the 2D layer is the outgoing page's drawing.
            let flat_page = if to_stage == StageKind::Orbit {
                from_page
            } else {
                self.page
            };
            canvas_inner = canvas_inner.child(self.render_stage_slot(frame, flat_page, cx));
        }

        let page_content = match transition {
            Some((_, elapsed_ms)) => {
                let (opacity, dy) = page_content_frame(elapsed_ms);
                page_content.relative().top(px(dy)).opacity(opacity)
            }
            None => page_content,
        };
        canvas_inner = canvas_inner.child(page_content);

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

                        paint_capsule(window, track_x, track_y, track_w, track_h, color_alpha(WELL_BG, 0x99));
                        paint_capsule(window, track_x, thumb_y, track_w, thumb_h, color(BORDER_STRONG));
                    },
                )
                .size_full(),
            );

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
                self.render_sidebar(cx)
                    .when(frame.round_bottom_left(), |d| {
                        d.rounded_bl(frame.inner_radius())
                    }),
            )
            .child(
            div()
                .relative()
                .flex()
                .flex_col()
                .flex_1()
                .min_w(px(0.0))
                .h_full()
                .bg(color(CANVAS_BG))
                .when(frame.round_bottom_right(), |d| {
                    d.rounded_br(frame.inner_radius())
                })
                .child(canvas_inner)
                .child(scrollbar_overlay),
        );

        let mut root = div()
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .font_family(FONT_SANS)
            // Under client-side decorations the rounded children paint the background, so the
            // square root background must not show through the rounded corners.
            .when(!frame.client, |d| d.bg(color(CANVAS_BG)))
            .text_color(color(TEXT))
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
            .child(workspace_row);

        if self.page == ActivePage::QuickSettings
            && !self.selected_snapshot().is_some_and(|s| s.is_ds4())
            && let Some(side) = self.open_trigger_dropdown
        {
            let slot = match side {
                TriggerDropdown::Left => 0,
                TriggerDropdown::Right => 1,
            };
            let anchor = self.trigger_dropdown_bounds.borrow()[slot];
            let vp = window.viewport_size();
            // The menu is positioned relative to `root`, which sits inside the client-side
            // decoration inset on Linux; convert window coordinates into root coordinates.
            let (inset_t, inset_r, inset_b, inset_l) = frame.content_insets();
            let menu_w = f32::from(anchor.size.width).max(232.0);
            const MENU_EST_H: f32 = 196.0;
            let anchor_x = f32::from(anchor.origin.x) - f32::from(inset_l);
            let anchor_y = f32::from(anchor.origin.y) - f32::from(inset_t);
            let anchor_h = f32::from(anchor.size.height);
            let vp_w = f32::from(vp.width) - f32::from(inset_l) - f32::from(inset_r);
            let vp_h = f32::from(vp.height) - f32::from(inset_t) - f32::from(inset_b);
            let left = anchor_x.min((vp_w - menu_w - 12.0).max(8.0)).max(8.0);
            let top = if anchor_y + anchor_h + 6.0 + MENU_EST_H <= vp_h - 8.0 {
                anchor_y + anchor_h + 6.0
            } else {
                (anchor_y - MENU_EST_H - 6.0).max(8.0)
            };

            let profile = self.config.settings_for(self.edit_mac());
            let current_preset = match side {
                TriggerDropdown::Left => profile.left_trigger_preset,
                TriggerDropdown::Right => profile.right_trigger_preset,
            };
            let override_on = profile.override_triggers;

            let mut menu = div()
                .id("qs-trig-dd-menu")
                .occlude()
                .absolute()
                .left(px(left))
                .top(px(top))
                .w(px(menu_w))
                .p_2()
                .rounded(px(10.0))
                .bg(color(RAIL_BG))
                .border_1()
                .border_color(color(BORDER_STRONG))
                .shadow(overlay_shadow())
                .flex()
                .flex_col()
                .gap_1();

            for pair in TriggerPreset::ALL.chunks(2) {
                let mut row = div().w_full().flex().gap_1();
                for &preset in pair {
                    let selected = current_preset == preset;
                    let active = override_on && selected;
                    row = row.child(
                        div()
                            .id(SharedString::from(format!(
                                "qs-dd-{slot}-{}",
                                preset.label()
                            )))
                            .flex_1()
                            .min_w(px(0.0))
                            .h(px(30.0))
                            .px_2()
                            .rounded(px(6.0))
                            .bg(color(if active {
                                SURFACE_HOVER
                            } else if selected {
                                SURFACE_ALT
                            } else {
                                WELL_BG
                            }))
                            .border_1()
                            .border_color(color(if active {
                                ACCENT
                            } else if selected {
                                BORDER_STRONG
                            } else {
                                BORDER
                            }))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(13.0))
                            .font_weight(if active {
                                FontWeight::MEDIUM
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(color(if active { TEXT } else { TEXT_SECONDARY }))
                            .whitespace_nowrap()
                            .cursor_pointer()
                            .hover(move |st| {
                                st.bg(color(SURFACE_HOVER))
                                    .border_color(color(if active { ACCENT } else { BORDER_STRONG }))
                                    .text_color(color(TEXT))
                            })
                            .tooltip(text_tooltip(trigger_preset_desc(preset)))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let st = this.config.settings_mut_for(this.edit_mac());
                                st.override_triggers = true;
                                match side {
                                    TriggerDropdown::Left => st.left_trigger_preset = preset,
                                    TriggerDropdown::Right => st.right_trigger_preset = preset,
                                }
                                this.open_trigger_dropdown = None;
                                this.commit_config(cx);
                            }))
                            .child(preset.label()),
                    );
                }
                menu = menu.child(row);
            }

            root = root
                .child(
                    div()
                        .id("qs-trig-dd-backdrop")
                        .absolute()
                        .inset_0()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.open_trigger_dropdown = None;
                                cx.notify();
                            }),
                        )
                        .on_scroll_wheel(cx.listener(|this, _, _, cx| {
                            this.open_trigger_dropdown = None;
                            cx.notify();
                        })),
                )
                .child(menu);
        }

        if self.page == ActivePage::Buttons
            && let Some(panel) = self.remap_panel
        {
            use RemappableButton as B;
            let slot = match panel {
                RemapPanel::Input => 0,
                RemapPanel::Output => 1,
            };
            let is_input = panel == RemapPanel::Input;
            let anchor = self.remap_dropdown_bounds.borrow()[slot];
            let vp = window.viewport_size();
            let (inset_t, inset_r, inset_b, inset_l) = frame.content_insets();
            let menu_w = f32::from(anchor.size.width).max(240.0);
            const MENU_MAX_H: f32 = 340.0;
            let anchor_x = f32::from(anchor.origin.x) - f32::from(inset_l);
            let anchor_y = f32::from(anchor.origin.y) - f32::from(inset_t);
            let anchor_h = f32::from(anchor.size.height);
            let vp_w = f32::from(vp.width) - f32::from(inset_l) - f32::from(inset_r);
            let vp_h = f32::from(vp.height) - f32::from(inset_t) - f32::from(inset_b);
            let left = anchor_x.min((vp_w - menu_w - 12.0).max(8.0)).max(8.0);
            let space_below = vp_h - (anchor_y + anchor_h + 14.0);
            let space_above = anchor_y - 14.0;
            let (top, max_h) = if space_below >= 220.0 || space_below >= space_above {
                (anchor_y + anchor_h + 6.0, space_below.clamp(140.0, MENU_MAX_H))
            } else {
                let h = space_above.clamp(140.0, MENU_MAX_H);
                ((anchor_y - h - 6.0).max(8.0), h)
            };

            let profile = self.config.settings_for(self.edit_mac());
            let snap = self.selected_snapshot().copied().unwrap_or_default();
            let label = |button: B| {
                if snap.is_ds4() && button == B::Create {
                    "Share"
                } else {
                    button.label()
                }
            };
            let visible_input = |button: B| {
                if snap.is_ds4() && (button == B::MicMute || button.is_edge_only()) {
                    return false;
                }
                !button.is_edge_only()
                    || snap.is_edge
                    || profile.button_map.get(button) != button
                    || !profile.action_map.get(button).is_none()
            };
            let src = if visible_input(self.selected_remap_src) {
                self.selected_remap_src
            } else {
                B::Cross
            };
            let cur_dst = profile.button_map.get(src);

            let mut list = div()
                .id("mr-dd-list")
                .flex()
                .flex_col()
                .max_h(px(max_h))
                .overflow_y_scroll();

            let make_option = |b: B,
                               id: SharedString,
                               title: &'static str,
                               hint: Option<&'static str>,
                               selected: bool,
                               cx: &mut Context<Self>| {
                let mut right = div().flex().items_center().gap_2();
                if let Some(h) = hint {
                    right = right.child(
                        div()
                            .text_xs()
                            .text_color(color(TEXT_MUTED))
                            .child(h),
                    );
                }
                if selected {
                    right = right.child(check_icon(14.0, ACCENT));
                }
                div()
                    .id(id)
                    .h(px(30.0))
                    .px_2()
                    .rounded(px(6.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .text_size(px(13.0))
                    .font_weight(if selected {
                        FontWeight::MEDIUM
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(color(if selected { TEXT } else { TEXT_SECONDARY }))
                    .when(selected, |d| d.bg(color(SURFACE_ALT)))
                    .cursor_pointer()
                    .hover(|s| s.bg(color(SURFACE_HOVER)).text_color(color(TEXT)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if is_input {
                            this.select_remap_button(b);
                            cx.notify();
                        } else {
                            this.config
                                .settings_mut_for(this.edit_mac())
                                .button_map
                                .set(src, b);
                            this.remap_panel = None;
                            this.commit_config(cx);
                        }
                    }))
                    .child(div().whitespace_nowrap().child(title))
                    .child(right)
            };

            if !is_input {
                list = list
                    .child(make_option(
                        B::None,
                        SharedString::from("mr-dd-opt-off"),
                        "Off",
                        Some("Block gamepad input"),
                        cur_dst == B::None,
                        cx,
                    ))
                    .child(div().h(px(1.0)).my_1().bg(color(BORDER)));
            }

            const GROUPS: [(&str, &[B]); 6] = [
                ("Face", &[B::Cross, B::Circle, B::Square, B::Triangle]),
                ("Shoulders & triggers", &[B::L1, B::R1, B::L2, B::R2]),
                ("Sticks", &[B::L3, B::R3]),
                ("D-Pad", &[B::DpadUp, B::DpadDown, B::DpadLeft, B::DpadRight]),
                ("System", &[B::Options, B::Create, B::Touchpad, B::MicMute]),
                (
                    "DualSense Edge",
                    &[B::EdgeFn1, B::EdgeFn2, B::EdgePaddleL, B::EdgePaddleR],
                ),
            ];

            let mut first_group = true;
            for (group_name, buttons) in GROUPS {
                let mut items: Vec<B> = Vec::new();
                for &b in buttons {
                    if is_input {
                        if visible_input(b) {
                            items.push(b);
                        }
                    } else if (!snap.is_ds4() || b != B::MicMute || b == cur_dst)
                        && (!b.is_edge_only() || snap.is_edge || b == cur_dst)
                    {
                        items.push(b);
                    }
                }
                if items.is_empty() {
                    continue;
                }
                let mut header = div()
                    .px_2()
                    .pb_1()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(color(TEXT_MUTED))
                    .child(group_name);
                header = if first_group && is_input {
                    header.pt_1()
                } else {
                    header.pt_2()
                };
                first_group = false;
                list = list.child(header);
                for b in items {
                    let selected = b == if is_input { src } else { cur_dst };
                    let hint = if is_input {
                        let customized = profile.button_map.get(b) != b
                            || !profile.action_map.get(b).is_none();
                        customized.then_some("Custom")
                    } else {
                        (b == src).then_some("Default")
                    };
                    list = list.child(make_option(
                        b,
                        SharedString::from(format!("mr-dd-opt-{slot}-{}", b.label())),
                        label(b),
                        hint,
                        selected,
                        cx,
                    ));
                }
            }

            let menu = div()
                .id("mr-dd-menu")
                .occlude()
                .absolute()
                .left(px(left))
                .top(px(top))
                .w(px(menu_w))
                .p_1()
                .rounded(px(8.0))
                .bg(color(RAIL_BG))
                .border_1()
                .border_color(color(BORDER_STRONG))
                .shadow(overlay_shadow())
                .child(list);

            root = root
                .child(
                    div()
                        .id("mr-dd-backdrop")
                        .absolute()
                        .inset_0()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.remap_panel = None;
                                cx.notify();
                            }),
                        )
                        .on_scroll_wheel(cx.listener(|this, _, _, cx| {
                            this.remap_panel = None;
                            cx.notify();
                        })),
                )
                .child(menu);
        }

        if self.page == ActivePage::Buttons && self.open_turbo_dropdown {
            let anchor = *self.turbo_dropdown_bounds.borrow();
            let vp = window.viewport_size();
            let (inset_t, inset_r, inset_b, inset_l) = frame.content_insets();
            let menu_w = f32::from(anchor.size.width).max(220.0);
            const MENU_EST_H: f32 = 256.0;
            let anchor_x = f32::from(anchor.origin.x) - f32::from(inset_l);
            let anchor_y = f32::from(anchor.origin.y) - f32::from(inset_t);
            let anchor_h = f32::from(anchor.size.height);
            let vp_w = f32::from(vp.width) - f32::from(inset_l) - f32::from(inset_r);
            let vp_h = f32::from(vp.height) - f32::from(inset_t) - f32::from(inset_b);
            let left = anchor_x.min((vp_w - menu_w - 12.0).max(8.0)).max(8.0);
            let top = if anchor_y + anchor_h + 6.0 + MENU_EST_H <= vp_h - 8.0 {
                anchor_y + anchor_h + 6.0
            } else {
                (anchor_y - MENU_EST_H - 6.0).max(8.0)
            };

            let current_target = self.config.settings_for(self.edit_mac()).turbo.target;

            let mut menu = div()
                .id("mr-tb-dd-menu")
                .occlude()
                .absolute()
                .left(px(left))
                .top(px(top))
                .w(px(menu_w))
                .p_2()
                .rounded(px(10.0))
                .bg(color(RAIL_BG))
                .border_1()
                .border_color(color(BORDER_STRONG))
                .shadow(overlay_shadow())
                .flex()
                .flex_col()
                .gap_1();

            for pair in RemappableButton::TURBO_TARGETS.chunks(2) {
                let mut row = div().w_full().flex().gap_1();
                for &tgt in pair {
                    let selected = current_target == tgt;
                    row = row.child(
                        div()
                            .id(SharedString::from(format!("mr-tb-opt-{}", tgt.label())))
                            .flex_1()
                            .min_w(px(0.0))
                            .h(px(30.0))
                            .px_2()
                            .rounded(px(6.0))
                            .bg(color(if selected { SURFACE_HOVER } else { WELL_BG }))
                            .border_1()
                            .border_color(color(if selected { ACCENT } else { BORDER }))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(13.0))
                            .font_weight(if selected {
                                FontWeight::MEDIUM
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(color(if selected { TEXT } else { TEXT_SECONDARY }))
                            .whitespace_nowrap()
                            .cursor_pointer()
                            .hover(move |st| {
                                st.bg(color(SURFACE_HOVER))
                                    .border_color(color(if selected {
                                        ACCENT
                                    } else {
                                        BORDER_STRONG
                                    }))
                                    .text_color(color(TEXT))
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.config.settings_mut_for(this.edit_mac()).turbo.target = tgt;
                                this.open_turbo_dropdown = false;
                                this.commit_config(cx);
                            }))
                            .child(tgt.label()),
                    );
                }
                menu = menu.child(row);
            }

            root = root
                .child(
                    div()
                        .id("mr-tb-dd-backdrop")
                        .absolute()
                        .inset_0()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.open_turbo_dropdown = false;
                                cx.notify();
                            }),
                        )
                        .on_scroll_wheel(cx.listener(|this, _, _, cx| {
                            this.open_turbo_dropdown = false;
                            cx.notify();
                        })),
                )
                .child(menu);
        }

        if let Some(modal) = self.render_auto_deadzone_modal(cx) {
            root = root.child(modal);
        }

        window_chrome::decorate(root, frame, window)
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

        // Changing connected_secs/idle_secs does NOT dirty Sticks, Triggers, Lighting, or Audio,
        // but DOES dirty QuickSettings and DeviceInfo.
        let mut ticked = base;
        ticked.connected_secs = 43;
        ticked.idle_secs = 4;
        for quiet_page in [
            ActivePage::Sticks,
            ActivePage::Triggers,
            ActivePage::Audio,
            ActivePage::Lighting,
            ActivePage::Buttons,
            ActivePage::Motion,
        ] {
            assert_eq!(
                build_visible_digest(quiet_page, 0, false, &[base], None),
                build_visible_digest(quiet_page, 0, false, &[ticked], None),
                "page {quiet_page:?} should ignore timer ticks"
            );
        }
        assert_ne!(
            build_visible_digest(ActivePage::QuickSettings, 0, false, &[base], None),
            build_visible_digest(ActivePage::QuickSettings, 0, false, &[ticked], None),
        );
        assert_ne!(
            build_visible_digest(ActivePage::DeviceInfo, 0, false, &[base], None),
            build_visible_digest(ActivePage::DeviceInfo, 0, false, &[ticked], None),
        );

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

        // Quaternion sign flip (-q == q) and sub-threshold noise do not dirty Motion,
        // while a real rotation does (and does not dirty QuickSettings).
        let mut flipped = base;
        flipped.orientation = [-1.0, 0.0, 0.0, 0.0];
        assert_eq!(
            build_visible_digest(ActivePage::Motion, 0, false, &[base], None),
            build_visible_digest(ActivePage::Motion, 0, false, &[flipped], None),
        );
        let mut tilted = base;
        let half = (2.0_f32).to_radians() * 0.5;
        tilted.orientation = [half.cos(), half.sin(), 0.0, 0.0];
        assert_ne!(
            build_visible_digest(ActivePage::Motion, 0, false, &[base], None),
            build_visible_digest(ActivePage::Motion, 0, false, &[tilted], None),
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
    fn remove_macro_step_shifts_and_clears_when_empty() {
        let mut steps = [MacroStep::default(); MAX_MACRO_STEPS];
        steps[0] = MacroStep { vk: 0x41, modifiers: 0, delay_ms: 25 };
        steps[1] = MacroStep { vk: 0x42, modifiers: MOD_CTRL, delay_ms: 50 };
        steps[2] = MacroStep { vk: 0x43, modifiers: 0, delay_ms: 100 };

        let ButtonAction::Macro { steps: after_mid, len } = remove_macro_step(steps, 3, 1) else {
            panic!("expected Macro after removing middle step");
        };
        assert_eq!(len, 2);
        assert_eq!(after_mid[0].vk, 0x41);
        assert_eq!(after_mid[1].vk, 0x43);
        assert_eq!(after_mid[2], MacroStep::default());

        let ButtonAction::Macro { steps: after_first, len } = remove_macro_step(after_mid, len, 0) else {
            panic!("expected Macro with one step remaining");
        };
        assert_eq!(len, 1);
        assert_eq!(after_first[0].vk, 0x43);

        assert_eq!(remove_macro_step(after_first, len, 0), ButtonAction::None);
    }

    #[test]
    fn all_buttons_mask_detects_system_and_edge_buttons() {
        let mut snap = TelemetrySnapshot::default();
        assert_eq!(all_buttons_pressed_mask(&snap), 0);

        snap.buttons = DualSenseButtons::TOUCHPAD;
        let m1 = all_buttons_pressed_mask(&snap);
        assert_eq!(
            detect_newly_pressed_button(0, m1),
            Some(RemappableButton::Touchpad)
        );
        assert_eq!(detect_newly_pressed_button(m1, m1), None);

        snap.buttons |= DualSenseButtons::EDGE_PADDLE_L;
        let m2 = all_buttons_pressed_mask(&snap);
        assert_eq!(
            detect_newly_pressed_button(m1, m2),
            Some(RemappableButton::EdgePaddleL)
        );

        // DS4 ignores DualSense-only buttons.
        let ds4 = TelemetrySnapshot {
            product_id: crate::protocol::constants::DS4_V2_PID,
            buttons: DualSenseButtons::MIC_MUTE | DualSenseButtons::CREATE,
            ..TelemetrySnapshot::default()
        };
        assert_eq!(
            detect_newly_pressed_button(0, all_buttons_pressed_mask(&ds4)),
            Some(RemappableButton::Create)
        );
    }
}
