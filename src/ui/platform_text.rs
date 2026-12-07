//! Platform-specific UI wording: every user-visible string that names an OS component
//! (drivers, sound system, autostart) lives here so render code needs no `#[cfg]`s.
//! Windows strings are the original ones, verbatim. Linux strings use plain language and the
//! names "Virtual controllers", "Controller access" and "Virtual DualSense" for the three
//! permission rows; no kernel interface names on screen.
//!
//! Both variants are always compiled (selected with `cfg!`), so a string cannot be added for
//! one platform only.

use crate::emu::EmulationMode;

/// Declares `pub const NAME: &str` items with a Windows and a Linux variant.
macro_rules! platform_strings {
    ($( $(#[$meta:meta])* $name:ident { windows: $win:expr, linux: $linux:expr $(,)? } )*) => {
        $(
            $(#[$meta])*
            pub const $name: &str = if cfg!(windows) { $win } else { $linux };
        )*

        /// Every string pair, for tests: `(name, windows, linux)`.
        #[cfg(test)]
        pub const ALL: &[(&str, &str, &str)] = &[$((stringify!($name), $win, $linux)),*];
    };
}

platform_strings! {
    // ---- Virtual controller backends -------------------------------------------------
    /// Status notice when Virtual DualSense is selected but its backend is unavailable.
    VDS_MISSING_NOTICE {
        windows: "usbip-win2 not detected — install vadimgrn/usbip-win2 for Virtual DualSense",
        linux: "To emulate a DualShock 4 or DualSense, set up Virtual DualSense in Settings → System permissions",
    }
    /// Status notice when Xbox 360 / DS4 emulation is selected but its backend is unavailable.
    VIGEM_MISSING_NOTICE {
        windows: "ViGEmBus not detected — install Nefarius ViGEmBus",
        linux: "To emulate an Xbox 360 controller, set up Virtual controllers in Settings → System permissions",
    }
    /// Tooltip for the DualSense emulation segment when the backend is available.
    VDS_TOOLTIP_READY {
        windows: "Emulate a virtual USB DualSense via usbip-win2",
        linux: "Emulate a virtual DualSense",
    }
    /// Tooltip for the DualSense emulation segment when the backend is missing.
    VDS_TOOLTIP_MISSING {
        windows: "Requires user-installed usbip-win2 driver (vadimgrn/usbip-win2)",
        linux: "Needs permission setup — see Settings → System permissions",
    }

    // ---- Cloak ----------------------------------------------------------------------
    /// Status notice when cloaking is toggled but unavailable.
    CLOAK_UNAVAILABLE_NOTICE {
        windows: "HidHide driver is not installed",
        linux: "Hiding the controller needs permission setup — open Settings → System permissions",
    }
    /// Prefix for cloak backend errors (`"{prefix}: {err}"`).
    CLOAK_ERROR_PREFIX {
        windows: "HidHide error",
        linux: "Could not hide the controller",
    }
    /// Cloak switch tooltip while cloaked.
    CLOAK_TOOLTIP_ON {
        windows: "Physical DualSense hidden via HidHide — click to uncloak",
        linux: "Physical DualSense hidden from games and apps — click to uncloak",
    }
    /// Cloak switch tooltip while not cloaked.
    CLOAK_TOOLTIP_OFF {
        windows: "Hide physical DualSense via HidHide to prevent double input",
        linux: "Hide the physical DualSense from games to prevent double input",
    }

    // ---- Audio page -----------------------------------------------------------------
    /// Title of the virtual speaker / microphone card.
    AUDIO_DEVICE_CARD_TITLE {
        windows: "Windows audio device (Speaker & Mic)",
        linux: "System audio device (PipeWire / PulseAudio)",
    }
    /// Hint shown when the virtual audio backend is missing (Windows only, see
    /// [`VIRTUAL_AUDIO_REQUIRES_VDS`]).
    AUDIO_DEVICE_REQUIREMENT {
        windows: "usbip-win2 driver is required to register virtual Windows audio endpoints.",
        linux: "Device permissions are required to create the DualSense audio devices.",
    }
    /// USB microphone instructions below the Audio page's meter.
    USB_MIC_NOTE {
        windows: "Connected over USB: the controller's microphone is a regular USB microphone. Select \"DualSense Wireless Controller\" as the input in Windows Sound settings or your app. The meter above shows the Bluetooth microphone.",
        linux: "To use the controller's microphone over USB, select \"DualSense Wireless Controller\" as the input device in your sound settings or app.",
    }
    /// Button that jumps to the driver / permission settings.
    OPEN_DRIVER_SETTINGS {
        windows: "Open driver settings",
        linux: "Open permission settings",
    }
    /// Warning shown when the BT microphone is enabled while the physical pad is not cloaked.
    AUDIO_CLOAK_WARNING {
        windows: "Enable HidHide cloaking (with a virtual controller) to activate the Bluetooth microphone without triggering Steam ghost inputs.",
        linux: "Enable cloaking (with a virtual controller) to activate the Bluetooth microphone without duplicate game input. Steam Input may still see the controller.",
    }
    /// Description of the virtual speaker toggle.
    AUDIO_SPEAKER_DESC {
        windows: "Registers Speakers endpoint in Windows Sound",
        linux: "Creates a DualSense speaker output in PipeWire / PulseAudio",
    }
    /// Description of the virtual microphone toggle.
    AUDIO_MIC_DESC {
        windows: "Registers Microphone endpoint in Windows Sound",
        linux: "Creates a DualSense microphone input in PipeWire / PulseAudio",
    }

    // ---- Mic button → system microphone ---------------------------------------------
    /// Remap grid badge for the Mic Mute button while it drives the system microphone.
    SYS_MIC_BADGE {
        windows: "Win Mic",
        linux: "Sys Mic",
    }
    /// Setting title for "mic button controls the OS microphone".
    SYS_MIC_TOGGLE_TITLE {
        windows: "Mic button controls Windows mic",
        linux: "Mic button controls system mic",
    }
    /// Setting description for "mic button controls the OS microphone".
    SYS_MIC_TOGGLE_DESC {
        windows: "Toggle default Windows microphone mute & sync the orange Mic LED (disables custom Mic Mute remap)",
        linux: "Toggle the default PipeWire / PulseAudio microphone mute & sync the orange Mic LED (disables custom Mic Mute remap)",
    }
    /// Info pill when the Mic Mute button is selected in the remap grid but locked.
    SYS_MIC_LOCKED_INFO {
        windows: "Mic Mute is currently controlling your Windows microphone — turn off \"Mic button controls Windows mic\" above to customize its remap or hotkey",
        linux: "Mic Mute is currently controlling your system microphone — turn off \"Mic button controls system mic\" above to customize its remap or hotkey",
    }

    // ---- Hotkeys --------------------------------------------------------------------
    /// Quick-pick label for the left Windows / Super key (VK 0x5B).
    QUICK_KEY_LEFT_META {
        windows: "Win",
        linux: "Super",
    }
    /// Quick-pick label for the right Windows / Super key (VK 0x5C).
    QUICK_KEY_RIGHT_META {
        windows: "RWin",
        linux: "RSuper",
    }
    /// Recording prompt on the "Record hotkey" pill.
    HOTKEY_RECORD_PROMPT {
        windows: "Press any key… (Esc cancels)",
        linux: "Press any key in this window… (Esc cancels)",
    }

    /// Recording prompt on the "+ Record step" macro pill.
    MACRO_STEP_RECORD_PROMPT {
        windows: "Press step key… (Esc cancels)",
        linux: "Press step key in this window… (Esc cancels)",
    }

    // ---- Profiles / app linking -----------------------------------------------------
    /// Hint shown before any foreground app has been detected.
    FOREGROUND_APP_HINT {
        windows: "Focus any game or application window, then return here to link it to a profile",
        linux: "Focus any game or application window, then return here to link it to a profile (Wine / Proton games appear as their .exe name, native apps by process name)",
    }

    // ---- Settings: startup & tray ---------------------------------------------------
    /// Description for "Separate battery tray icon".
    SEPARATE_BATTERY_TRAY_DESC {
        windows: "Show the live battery as a separate tray icon only while a controller is connected (pin it once to auto-hide when disconnected)",
        linux: "Show the live battery as a separate tray icon only while a controller is connected",
    }
    /// Title for the launch-at-login toggle.
    RUN_AT_STARTUP_TITLE {
        windows: "Launch at Windows startup",
        linux: "Launch at login",
    }
    /// Description for the launch-at-login toggle.
    RUN_AT_STARTUP_DESC {
        windows: "Start DSMaster automatically when signing in to Windows",
        linux: "Start DSMaster automatically when you log in",
    }
    /// Prefix for launch-at-login errors (`"{prefix}: {err}"`).
    RUN_AT_STARTUP_ERROR_PREFIX {
        windows: "Startup registry error",
        linux: "Autostart error",
    }

    // ---- Settings: drivers / permissions --------------------------------------------
    /// Settings card title.
    DRIVERS_CARD_TITLE {
        windows: "System drivers",
        linux: "System permissions",
    }
    /// Settings page subtitle.
    SETTINGS_SUBTITLE {
        windows: "Application startup, notifications, integrations, system drivers, and local configuration",
        linux: "Application startup, notifications, integrations, system permissions, and local configuration",
    }
    /// Row title for the ViGEmBus / uinput backend.
    VIGEM_ROW_TITLE {
        windows: "ViGEmBus",
        linux: "Virtual controllers",
    }
    /// Row description for the ViGEmBus / uinput backend.
    VIGEM_ROW_DESC {
        windows: "Emulates virtual Xbox 360 and DualShock 4 controllers",
        linux: "Lets DSMaster emulate an Xbox 360 controller, mouse and keyboard",
    }
    /// Row title for the HidHide / evdev-grab backend.
    HIDHIDE_ROW_TITLE {
        windows: "HidHide",
        linux: "Controller access",
    }
    /// Row description for the HidHide / evdev-grab backend.
    HIDHIDE_ROW_DESC {
        windows: if cfg!(target_arch = "aarch64") {
            "Cloaks the physical DualSense to prevent double input · manual ARM64 install (opens guide)"
        } else {
            "Cloaks the physical DualSense to prevent double input"
        },
        linux: "Lets DSMaster read the DualSense and hide it from games to prevent double input",
    }
    /// Row title for the usbip-win2 / UHID backend.
    VDS_ROW_TITLE {
        windows: "usbip-win2",
        linux: "Virtual DualSense",
    }
    /// Row description for the usbip-win2 / UHID backend.
    VDS_ROW_DESC {
        windows: "Virtual USB host for DualSense emulation · use Passthrough for strict anti-cheat",
        linux: "Lets DSMaster emulate a DualShock 4 or DualSense · use Passthrough for strict anti-cheat",
    }
    /// Install / set-up button label.
    DRIVER_INSTALL_BUTTON {
        windows: "Install",
        linux: "Set up permissions",
    }
    /// Driver row status: available.
    DRIVER_STATUS_OK {
        windows: "Installed",
        linux: "Ready",
    }
    /// Driver row status: unavailable.
    DRIVER_STATUS_MISSING {
        windows: "Missing",
        linux: "No access",
    }
    /// Driver row progress label while the installer is being fetched / prepared.
    DRIVER_PHASE_DOWNLOADING {
        windows: "Downloading…",
        linux: "Preparing…",
    }
    /// Driver row progress label while the installer / authorization prompt runs.
    DRIVER_PHASE_RUNNING {
        windows: "Installing…",
        linux: "Authorizing…",
    }
    /// Footer hint when some drivers are missing.
    DRIVERS_MISSING_HINT {
        windows: "Click Install on any missing driver to run its official installer",
        linux: "Click Set up permissions to give DSMaster access to your controller (asks for your password once)",
    }
    /// Notice after clicking Recheck.
    DRIVERS_REFRESHED_NOTICE {
        windows: "Driver status refreshed",
        linux: "Permission status refreshed",
    }

    // ---- Settings: notifications / config -------------------------------------------
    /// Description for the custom popup toggle.
    CUSTOM_POPUP_DESC {
        windows: "Use the modern controller overlay popup instead of default Windows notifications",
        linux: "Use the modern controller overlay popup instead of standard desktop notifications",
    }
    /// Config path shown when the real path cannot be resolved.
    CONFIG_PATH_FALLBACK {
        windows: "%APPDATA%\\DSMaster\\profiles.toml",
        linux: "~/.config/DSMaster/profiles.toml",
    }
}

/// Whether the virtual speaker / microphone devices depend on the Virtual DualSense
/// backend. On Windows they are USB audio interfaces of the usbip-win2 virtual DualSense;
/// on Linux they are plain PipeWire / PulseAudio devices with no driver prerequisite.
pub const VIRTUAL_AUDIO_REQUIRES_VDS: bool = cfg!(windows);

/// Windows uses ViGEmBus for DualShock 4. Linux creates it through the same device as DualSense.
pub fn missing_emulation_notice(
    mode: EmulationMode,
    xbox_available: bool,
    dualsense_available: bool,
) -> Option<&'static str> {
    let (available, notice) = match mode {
        EmulationMode::None => return None,
        EmulationMode::DualSense => (dualsense_available, VDS_MISSING_NOTICE),
        EmulationMode::DualShock4 if cfg!(target_os = "linux") => {
            (dualsense_available, VDS_MISSING_NOTICE)
        }
        EmulationMode::Xbox360 | EmulationMode::DualShock4 => {
            (xbox_available, VIGEM_MISSING_NOTICE)
        }
    };
    (!available).then_some(notice)
}

/// Status notice when a driver install / permission setup starts.
pub fn driver_install_started(name: &str) -> String {
    if cfg!(windows) {
        format!("Downloading {name} installer...")
    } else {
        "Preparing device permission setup...".to_owned()
    }
}

/// Status notice while the installer / authorization prompt runs.
pub fn driver_install_running(name: &str) -> String {
    if cfg!(windows) {
        format!("Running {name} installer...")
    } else {
        "Waiting for your password...".to_owned()
    }
}

/// Status notice when the backend became available but needs an app restart.
pub fn driver_installed_restart(name: &str) -> String {
    if cfg!(windows) {
        format!("{name} installed — restart DSMaster to enable Xbox 360 / DS4")
    } else {
        driver_installed(name)
    }
}

/// Status notice when the backend became available.
pub fn driver_installed(name: &str) -> String {
    if cfg!(windows) {
        format!("{name} installed")
    } else {
        "Permissions are ready. Reconnect your controller to apply them.".to_owned()
    }
}

/// Status notice when setup finished but the backend is still not detected.
pub fn driver_install_incomplete(name: &str) -> String {
    if cfg!(windows) {
        format!("{name} installer closed — click Recheck or reboot if prompted")
    } else {
        "Setup finished, but access is not active yet — reconnect the controller (or log out and back in), then click Recheck".to_owned()
    }
}

/// Status notice when the install / setup failed.
pub fn driver_install_failed(name: &str, err: &str) -> String {
    if cfg!(windows) {
        format!("{name} install failed: {err}")
    } else {
        format!("Permission setup failed: {err}")
    }
}

/// Settings footer while the installer is being fetched / prepared.
pub fn driver_footer_downloading(name: &str) -> String {
    if cfg!(windows) {
        format!("Downloading official {name} installer...")
    } else {
        "Preparing permission setup...".to_owned()
    }
}

/// Settings footer while the installer / authorization prompt runs.
pub fn driver_footer_running(name: &str) -> String {
    if cfg!(windows) {
        format!("Complete the {name} installer window to continue")
    } else {
        "Enter your password in the prompt to finish setup".to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check_linux_text(label: &str, message: &str) {
        const FORBIDDEN: &[&str] = &[
            "windows",
            "vigem",
            "hidhide",
            "usbip",
            "registry",
            "%appdata%",
            "installer",
            "win mic",
            "signing in",
            "uinput",
            "uhid",
            "evdev",
            "pkexec",
            "udev",
            "xdg",
        ];
        let lower = message.to_ascii_lowercase();
        assert!(!lower.is_empty(), "{label} is empty");
        for &word in FORBIDDEN {
            assert!(
                !lower.contains(word),
                "{label} mentions {word:?}: {message}"
            );
        }
    }

    #[test]
    fn platform_strings_have_both_variants_and_linux_uses_plain_language() {
        for &(label, windows, linux) in ALL {
            assert!(!windows.is_empty(), "{label} has an empty Windows string");
            check_linux_text(label, linux);
        }
    }

    #[test]
    fn mode_notices_follow_the_selected_backend() {
        use EmulationMode::*;
        assert!(missing_emulation_notice(EmulationMode::None, false, false).is_none());
        assert!(missing_emulation_notice(Xbox360, true, false).is_none());
        assert!(missing_emulation_notice(Xbox360, false, true).is_some());
        assert!(missing_emulation_notice(DualSense, true, false).is_some());
        assert!(missing_emulation_notice(DualSense, false, true).is_none());
        if cfg!(target_os = "linux") {
            assert_eq!(
                missing_emulation_notice(DualShock4, true, false),
                Some(VDS_MISSING_NOTICE)
            );
            assert!(missing_emulation_notice(DualShock4, false, true).is_none());
        } else {
            assert!(missing_emulation_notice(DualShock4, true, false).is_none());
            assert_eq!(
                missing_emulation_notice(DualShock4, false, true),
                Some(VIGEM_MISSING_NOTICE)
            );
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn permission_messages_use_plain_language() {
        let name = "Virtual controllers";
        for message in [
            driver_install_started(name),
            driver_install_running(name),
            driver_installed_restart(name),
            driver_installed(name),
            driver_install_incomplete(name),
            driver_install_failed(name, "denied"),
            driver_footer_downloading(name),
            driver_footer_running(name),
        ] {
            check_linux_text("permission message", &message);
        }
    }

    #[test]
    fn selected_variant_matches_target() {
        if cfg!(target_os = "linux") {
            assert_eq!(RUN_AT_STARTUP_TITLE, "Launch at login");
            assert_eq!(VIGEM_ROW_TITLE, "Virtual controllers");
            assert!(!VIRTUAL_AUDIO_REQUIRES_VDS);
        } else {
            assert_eq!(RUN_AT_STARTUP_TITLE, "Launch at Windows startup");
            assert!(VIRTUAL_AUDIO_REQUIRES_VDS);
        }
    }
}
