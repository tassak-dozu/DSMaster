//! One-way import of DSX (Paliverse, Steam app 1812620) v3 controller profiles.
//!
//! DSX keeps its profiles as JSON `.dsx` files under
//! `<Steam library>\steamapps\common\DSX\Main_v3_Beta\DSX_Savefile`. Only settings DSMaster
//! has an equivalent for are carried over: virtual device, lightbar / player LEDs, adaptive
//! triggers, stick and trigger deadzones, inversion, rumble, and game links.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::profile::{
    ControllerProfile, CustomTriggerConfig, CustomTriggerMode, DeadzoneShape, LightbarMode,
    StickTuning, TriggerPreset,
};
use super::profiles_store::NamedProfile;
use crate::emu::EmulationMode;
use crate::protocol::LedBrightness;

const SAVEFILE_REL: &str = "steamapps/common/DSX/Main_v3_Beta/DSX_Savefile";

/// The DSX save folder, if DSX is installed in any Steam library.
pub fn find_savefile() -> Option<PathBuf> {
    steam_libraries()
        .into_iter()
        .map(|lib| lib.join(SAVEFILE_REL))
        .find(|p| p.join("Configuration Files/Controller Profiles").is_dir())
}

#[cfg(windows)]
fn steam_libraries() -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = steam_path_from_registry().into_iter().collect();
    if let Some(pf) = std::env::var_os("ProgramFiles(x86)") {
        roots.push(PathBuf::from(pf).join("Steam"));
    }
    let mut libs = Vec::new();
    for root in roots {
        if let Ok(vdf) = fs::read_to_string(root.join("steamapps/libraryfolders.vdf")) {
            libs.extend(vdf_library_paths(&vdf));
        }
        libs.push(root);
    }
    libs
}

#[cfg(not(windows))]
fn steam_libraries() -> Vec<PathBuf> {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return Vec::new();
    };
    let roots = [
        home.join(".local/share/Steam"),
        home.join(".steam/steam"),
        home.join(".var/app/com.valvesoftware.Steam/.local/share/Steam"),
        home.join("Library/Application Support/Steam"),
    ];
    let mut libs = Vec::new();
    let mut push_unique = |p: PathBuf| {
        if !libs.contains(&p) {
            libs.push(p);
        }
    };
    for root in roots {
        if !root.is_dir() {
            continue;
        }
        if let Ok(vdf) = fs::read_to_string(root.join("steamapps/libraryfolders.vdf")) {
            for lib in vdf_library_paths(&vdf) {
                push_unique(lib);
            }
        }
        push_unique(root);
    }
    libs
}

#[cfg(windows)]
fn steam_path_from_registry() -> Option<PathBuf> {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW};
    use windows::core::w;
    let mut buf = [0u16; 520];
    let mut len = (buf.len() * 2) as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Valve\\Steam"),
            w!("SteamPath"),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut len),
        )
    };
    if status.is_err() {
        return None;
    }
    let s = String::from_utf16_lossy(&buf[..(len as usize / 2).saturating_sub(1)]);
    (!s.is_empty()).then(|| PathBuf::from(s))
}

/// `"path"  "D:\\SteamLibrary"` lines of Steam's `libraryfolders.vdf`.
fn vdf_library_paths(vdf: &str) -> impl Iterator<Item = PathBuf> + '_ {
    vdf.lines().filter_map(|line| {
        let rest = line.trim().strip_prefix("\"path\"")?;
        Some(PathBuf::from(
            rest.trim().trim_matches('"').replace("\\\\", "\\"),
        ))
    })
}

/// Reads every DSX controller profile in `savefile`, with its linked game executables.
pub fn import_profiles(savefile: &Path) -> Vec<NamedProfile> {
    let read_json = |p: PathBuf| -> Option<Value> {
        let raw = fs::read_to_string(p).ok()?;
        serde_json::from_str(raw.trim_start_matches('\u{feff}')).ok()
    };
    let cfg = savefile.join("Configuration Files");
    let games = read_json(cfg.join("Game Profiles/GameProfilesUpdates.json"));
    let Ok(entries) = fs::read_dir(cfg.join("Controller Profiles")) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("dsx")))
        .collect();
    paths.sort();
    paths
        .into_iter()
        .filter_map(|p| {
            let doc = read_json(p.clone())?;
            let name = doc["name"]
                .as_str()
                .map(str::to_owned)
                .or_else(|| Some(p.file_stem()?.to_string_lossy().into_owned()))?;
            Some(NamedProfile {
                games: games
                    .as_ref()
                    .map(|g| linked_games(g, &name))
                    .unwrap_or_default(),
                settings: convert(&doc),
                name,
            })
        })
        .collect()
}

/// The profile DSX had active when it last ran.
pub fn last_used_profile(savefile: &Path) -> Option<String> {
    let raw = fs::read_to_string(savefile.join("app_settings.json")).ok()?;
    let v: Value = serde_json::from_str(raw.trim_start_matches('\u{feff}')).ok()?;
    v["SaveFile_LastUsedProfile"].as_str().map(str::to_owned)
}

/// Executable names DSX links to `profile` (`{ "<appid>": { ProfileName, ExePath } }`).
fn linked_games(games: &Value, profile: &str) -> Vec<String> {
    let Some(map) = games.as_object() else {
        return Vec::new();
    };
    let mut out: Vec<String> = map
        .values()
        .filter(|g| g["ProfileName"].as_str() == Some(profile))
        .filter_map(|g| {
            let exe = g["ExePath"].as_str()?;
            Some(exe.rsplit(['\\', '/']).next()?.to_ascii_lowercase())
        })
        .filter(|exe| !exe.is_empty())
        .collect();
    out.sort();
    out.dedup();
    out
}

fn num(v: &Value) -> Option<f64> {
    v.as_f64().or_else(|| v.as_str()?.parse().ok())
}

fn u8_of(v: &Value) -> Option<u8> {
    num(v).map(|n| n.clamp(0.0, 255.0) as u8)
}

/// DSX keeps the live values of a section either inline (`*_active_preset` 0) or in
/// `*_preset_list[active - 1]`.
fn active_section<'a>(doc: &'a Value, section: &str) -> &'a Value {
    let active = doc[format!("controller_{section}_active_preset")]
        .as_u64()
        .unwrap_or(0) as usize;
    match active.checked_sub(1) {
        Some(i) => doc[format!("controller_{section}_preset_list")]
            .get(i)
            .unwrap_or(&doc[format!("controller_{section}")]),
        None => &doc[format!("controller_{section}")],
    }
}

/// `#RRGGBB` or `#AARRGGBB`.
fn parse_hex_color(s: &str) -> Option<[u8; 3]> {
    let hex = s.trim().trim_start_matches('#');
    let hex = match hex.len() {
        6 => hex,
        8 => &hex[2..],
        _ => return None,
    };
    let v = u32::from_str_radix(hex, 16).ok()?;
    Some([(v >> 16) as u8, (v >> 8) as u8, v as u8])
}

pub fn convert(doc: &Value) -> ControllerProfile {
    let mut p = ControllerProfile::default();
    let general = &doc["controller_general"];

    if let Some(dev) = general["ActiveVirtualDevice"].as_str() {
        p.emulation = match dev {
            d if d.starts_with("XBOX") => EmulationMode::Xbox360,
            d if d.starts_with("DUALSHOCK") => EmulationMode::DualShock4,
            d if d.starts_with("DUALSENSE") => EmulationMode::DualSense,
            _ => EmulationMode::None,
        };
    }
    for (key, flag) in [
        ("IsLeftAnalogXInverted", &mut p.left_stick.invert_x),
        ("IsLeftAnalogYInverted", &mut p.left_stick.invert_y),
        ("IsRightAnalogXInverted", &mut p.right_stick.invert_x),
        ("IsRightAnalogYInverted", &mut p.right_stick.invert_y),
    ] {
        *flag |= general[key].as_bool().unwrap_or(false);
    }
    p.swap_sticks = doc["controller_sticks"]["joysticks_swapped"]
        .as_bool()
        .unwrap_or(false);

    convert_led(active_section(doc, "led"), &mut p);
    convert_triggers(active_section(doc, "adaptive_triggers"), &mut p);
    convert_deadzones(&doc["controller_deadzone"], &mut p);

    let rumble = &active_section(doc, "haptics")["rumble"];
    if let Some(on) = rumble["enabled"].as_bool() {
        p.enable_rumble = on;
    }
    p
}

fn convert_led(led: &Value, p: &mut ControllerProfile) {
    let mode = led["colormode"].as_str().unwrap_or("");
    let (lightbar_mode, color_key) = match mode {
        "STATIC" => (Some(LightbarMode::Static), "static_color"),
        "BREATHING" => (Some(LightbarMode::Breathing), "breathing_color"),
        "STROBE" => (Some(LightbarMode::Breathing), "strobe_color"),
        m if m.starts_with("MULTI") => (Some(LightbarMode::Rainbow), "static_color"),
        m if m.starts_with("BATTERY") => (Some(LightbarMode::BatteryIndicator), "static_color"),
        _ => (None, "static_color"),
    };
    if let Some(m) = lightbar_mode {
        p.override_lightbar = true;
        p.lightbar_mode = m;
    }
    if let Some(rgb) = led[color_key].as_str().and_then(parse_hex_color) {
        p.lightbar_rgb = rgb;
    }
    if let Some(b) = num(&led["brightness"]) {
        p.lightbar_brightness = (b / 100.0).clamp(0.0, 1.0) as f32;
    }
    if let Some(on) = led["battery_use_flash"].as_bool() {
        p.low_battery_alert = on;
    }
    if let Some(t) = u8_of(&led["battery_minimum_percentage"]) {
        p.low_battery_threshold = t.min(100);
    }
    // Standard DualSense player patterns; anything else falls back to DSX's per-LED toggles.
    p.player_leds = match led["ds_player_mode"].as_str().unwrap_or("") {
        "OFF" | "NONE" => 0,
        "ONE" => 0x04,
        "TWO" => 0x0A,
        "THREE" => 0x15,
        "FOUR" => 0x1B,
        "FIVE" | "ALL" => 0x1F,
        _ => (1..=5)
            .filter(|i| led[format!("ds_player_individual_{i}")].as_bool() == Some(true))
            .fold(0, |bits, i| bits | 1 << (i - 1)),
    };
    p.player_led_brightness = match led["ds_util_brightness"].as_str() {
        Some("LOW") => LedBrightness::Low,
        Some("MEDIUM") => LedBrightness::Medium,
        _ => LedBrightness::High,
    };
}

fn convert_triggers(t: &Value, p: &mut ControllerProfile) {
    let left = trigger(t, "lt");
    let right = trigger(t, "rt");
    p.override_triggers = left.is_some() || right.is_some();
    for (side, slot, custom) in [
        (left, &mut p.left_trigger_preset, &mut p.left_custom_trigger),
        (
            right,
            &mut p.right_trigger_preset,
            &mut p.right_custom_trigger,
        ),
    ] {
        match side {
            Some(cfg) => {
                *slot = TriggerPreset::Custom;
                *custom = cfg;
            }
            None => *slot = TriggerPreset::Off,
        }
    }
}

/// One side's DSX trigger mode as a DSMaster custom trigger; `None` for off or unsupported
/// modes (multi-position and DSX's raw custom mode).
fn trigger(t: &Value, side: &str) -> Option<CustomTriggerConfig> {
    let f = |k: &str| u8_of(&t[format!("{side}_{k}")]).unwrap_or(0);
    let cfg = |mode, start, end, strength, secondary, frequency| CustomTriggerConfig {
        mode,
        start_position: start,
        end_position: end,
        strength,
        secondary_strength: secondary,
        frequency,
    };
    Some(match t[format!("{side}_type")].as_str()? {
        "FEEDBACK" => cfg(
            CustomTriggerMode::Feedback,
            f("feedback_start"),
            9,
            f("feedback_resist"),
            0,
            0,
        ),
        "WEAPON" => cfg(
            CustomTriggerMode::Weapon,
            f("weapon_start"),
            f("weapon_end"),
            f("weapon_resist"),
            0,
            0,
        ),
        "VIBRATION" => cfg(
            CustomTriggerMode::Vibration,
            f("vib_start"),
            9,
            f("vib_amp"),
            0,
            f("vib_freq"),
        ),
        "SLOPE" | "SLOPE_FEEDBACK" => cfg(
            CustomTriggerMode::Slope,
            f("slope_start"),
            f("slope_end"),
            f("slope_resist_start"),
            f("slope_resist_end"),
            0,
        ),
        "BOW" => cfg(
            CustomTriggerMode::Bow,
            f("bow_start"),
            f("bow_end"),
            f("bow_resist"),
            f("bow_snap"),
            0,
        ),
        "GALLOPING" | "GALLOP" => cfg(
            CustomTriggerMode::Galloping,
            f("gallop_start"),
            f("gallop_end"),
            0,
            0,
            f("gallop_freq"),
        ),
        // DSMaster's Machine takes 1..=8 strengths and stores them +1 (see `effect`).
        "MACHINE" => cfg(
            CustomTriggerMode::Machine,
            f("machine_start"),
            f("machine_end"),
            f("machine_ampA") + 1,
            f("machine_ampB") + 1,
            f("machine_freq"),
        ),
        _ => return None,
    })
}

fn convert_deadzones(dz: &Value, p: &mut ControllerProfile) {
    for (prefix, stick) in [
        ("LeftStick", &mut p.left_stick),
        ("RightStick", &mut p.right_stick),
    ] {
        apply_stick(dz, prefix, stick);
    }
    let pct = |k: &str, default: f64| {
        (num(&dz[k]).unwrap_or(default).clamp(0.0, 100.0) * 2.55).round() as u8
    };
    p.triggers.deadzone = pct("lt_start", 0.0);
    p.triggers.hair_trigger = pct("lt_end", 100.0);
    p.right_trigger_tuning.deadzone = pct("rt_start", 0.0);
    p.right_trigger_tuning.hair_trigger = pct("rt_end", 100.0);
    p.link_triggers = p.triggers == p.right_trigger_tuning;
}

fn apply_stick(dz: &Value, prefix: &str, stick: &mut StickTuning) {
    let k = |s: &str| &dz[format!("{prefix}_{s}")];
    if k("DeadzoneMode").as_str() == Some("ADVANCED_DEADZONE") {
        if let Some(v) = num(k("AdvancedDeadzone_v2")) {
            stick.deadzone = (v / 100.0) as f32;
        }
        if let Some(v) = num(k("AdvancedAntiDeadzone_v2")) {
            stick.anti_deadzone = (v / 100.0) as f32;
        }
        if let Some(sat) = num(k("AdvancedSaturation_v2")) {
            stick.outer_deadzone = (1.0 - sat).clamp(0.0, 0.4) as f32;
        }
    } else if let Some(v) = num(k("SimpleDeadzone")) {
        stick.deadzone = (v / 100.0) as f32;
        stick.shape = match k("SimpleDeadzoneMode").as_str() {
            Some("AXIAL") => DeadzoneShape::Axial,
            _ => DeadzoneShape::Radial,
        };
    }
    stick.deadzone = stick.deadzone.clamp(0.0, 0.9);
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn converts_a_dsx_profile() {
        let doc = json!({
            "name": "Racing",
            "controller_general": { "ActiveVirtualDevice": "DUALSHOCK_4", "IsRightAnalogYInverted": true },
            "controller_sticks": { "joysticks_swapped": true },
            "controller_led": {
                "colormode": "STATIC", "static_color": "#FF102030", "brightness": 50,
                "ds_player_mode": "THREE", "ds_util_brightness": "LOW",
                "battery_use_flash": false, "battery_minimum_percentage": 15
            },
            "controller_adaptive_triggers_active_preset": 1,
            "controller_adaptive_triggers": { "lt_type": "OFF", "rt_type": "OFF" },
            "controller_adaptive_triggers_preset_list": [{
                "lt_type": "FEEDBACK", "lt_feedback_start": 2, "lt_feedback_resist": 6,
                "rt_type": "WEAPON", "rt_weapon_start": 2, "rt_weapon_end": 6, "rt_weapon_resist": 8
            }],
            "controller_deadzone": {
                "lt_start": 10, "lt_end": 100, "rt_start": 10, "rt_end": 100,
                "LeftStick_DeadzoneMode": "SIMPLE_DEADZONE", "LeftStick_SimpleDeadzoneMode": "AXIAL",
                "LeftStick_SimpleDeadzone": 12,
                "RightStick_DeadzoneMode": "ADVANCED_DEADZONE", "RightStick_AdvancedDeadzone_v2": 5,
                "RightStick_AdvancedAntiDeadzone_v2": 2, "RightStick_AdvancedSaturation_v2": 0.9
            },
            "controller_haptics": { "rumble": { "enabled": false } }
        });
        let p = convert(&doc);
        assert_eq!(p.emulation, EmulationMode::DualShock4);
        assert!(p.right_stick.invert_y && !p.left_stick.invert_y && p.swap_sticks);
        assert!(p.override_lightbar);
        assert_eq!(p.lightbar_mode, LightbarMode::Static);
        assert_eq!(p.lightbar_rgb, [0x10, 0x20, 0x30]);
        assert_eq!(p.lightbar_brightness, 0.5);
        assert_eq!(p.player_leds, 0x15);
        assert_eq!(p.player_led_brightness, LedBrightness::Low);
        assert!(!p.low_battery_alert);
        assert_eq!(p.low_battery_threshold, 15);
        assert!(p.override_triggers);
        assert_eq!(p.left_trigger_preset, TriggerPreset::Custom);
        assert_eq!(p.left_custom_trigger.mode, CustomTriggerMode::Feedback);
        assert_eq!(p.left_custom_trigger.strength, 6);
        assert_eq!(p.right_custom_trigger.mode, CustomTriggerMode::Weapon);
        assert_eq!(p.right_custom_trigger.end_position, 6);
        assert_eq!(p.left_stick.shape, DeadzoneShape::Axial);
        assert!((p.left_stick.deadzone - 0.12).abs() < 1e-6);
        assert!((p.right_stick.deadzone - 0.05).abs() < 1e-6);
        assert!((p.right_stick.outer_deadzone - 0.1).abs() < 1e-6);
        assert_eq!(p.triggers.deadzone, 26);
        assert_eq!(p.triggers.hair_trigger, 255);
        assert!(p.link_triggers);
        assert!(!p.enable_rumble);
    }

    #[test]
    fn empty_doc_is_default_ish() {
        let p = convert(&json!({}));
        assert!(!p.override_lightbar && !p.override_triggers);
        assert_eq!(p.emulation, ControllerProfile::default().emulation);
    }

    #[test]
    fn games_and_library_paths() {
        let games = json!({
            "1": { "ProfileName": "Racing", "ExePath": "G:\\Games\\Forza\\ForzaHorizon6.exe" },
            "2": { "ProfileName": "Other", "ExePath": "C:\\x\\y.exe" }
        });
        assert_eq!(
            linked_games(&games, "Racing"),
            vec!["forzahorizon6.exe".to_owned()]
        );
        let vdf = "\"0\"\n{\n\t\t\"path\"\t\t\"K:\\\\ISOLAR\\\\steam\"\n}";
        assert_eq!(
            vdf_library_paths(vdf).collect::<Vec<_>>(),
            vec![PathBuf::from("K:\\ISOLAR\\steam")]
        );
    }
}

#[cfg(test)]
mod live_tests {
    /// Imports the local DSX install when there is one; skips otherwise.
    #[test]
    fn imports_installed_dsx() {
        let Some(dir) = super::find_savefile() else {
            return;
        };
        let profiles = super::import_profiles(&dir);
        assert!(!profiles.is_empty(), "no profiles read from {}", dir.display());
        for p in &profiles {
            println!("{} {:?}\n{}", p.name, p.games, toml::to_string(&p.settings).unwrap());
        }
    }
}
