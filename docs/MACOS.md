# macOS Guide

> [!NOTE]
> macOS support is **experimental**. Prebuilt `aarch64` (Apple Silicon) and `x86_64` (Intel) bundles target macOS 12+.

## Requirements

- macOS 12 (Monterey) or newer (`aarch64` or `x86_64`)

## Installation

1. Download `DSMaster-<tag>-macos-<arch>.tar.gz` from [GitHub Releases](https://github.com/tassak-dozu/DSMaster/releases).
2. Extract the archive and move `DSMaster.app` to `/Applications`.
3. Open **DSMaster** and grant the required permissions in **System Settings → Privacy & Security** (DSMaster can open these panes directly from Settings):
   - **Input Monitoring** — Required to read DualShock 4 / DualSense / DualSense Edge HID reports.
   - **Accessibility** — Required for touchpad mouse, gyro aim, Flick Stick, and keyboard/macro injection.

## Feature Support & Limitations

- **Supported:** USB & Bluetooth DualShock 4 / DualSense / Edge input, DualSense adaptive triggers, rumble, RGB lightbar & LEDs, touchpad mouse, gyro aim, Flick Stick, keyboard hotkeys/macros, system microphone mute sync (CoreAudio), per-app profile switching, CemuHook DSU & DSX UDP servers, menu bar tray, notifications, launch at login, and auto-updater.
- **Virtual gamepad emulation (Xbox 360 / DS4 / Virtual DualSense):** Unavailable on macOS without a signed Apple DriverKit extension. Use **Passthrough** mode for native controller support.
- **Physical controller cloaking:** Not supported on macOS.
- **Virtual audio endpoints:** Virtual speaker/microphone endpoints are not supported on macOS without a CoreAudio HAL plug-in. Connect over USB to use the controller's built-in microphone directly in **System Settings → Sound**.
- **Hotkey recording:** Works while the DSMaster window is focused.
