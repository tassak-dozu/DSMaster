# Architecture

Platform-independent code (protocol, input processing, profiles, UI) is shared across all targets. OS-specific modules expose a uniform API for Windows, Linux, and macOS and are selected at compile time via `#[cfg_attr(...)]` (typically named `*_linux.rs` / `*_macos.rs`, `linux.rs` / `macos.rs`, or `sys_*.rs`).

## Module Layout

- **`src/protocol/`** — Zero-allocation DualShock 4 and DualSense USB/Bluetooth report parser & encoder, output parser/encoder, IMU calibration, adaptive trigger payloads, Bluetooth audio framing, synthetic feature reports (`0x05`, `0x09`, `0x20`), and clean-room USB/HID descriptors.
- **`src/hid/`** — HID transport (`device.rs` Win32 overlapped HID · `device_linux.rs` `hidraw` · `device_macos.rs` IOKit), enumeration (`enumerate/sys_*.rs`), hotplug monitoring (`hotplug*.rs`), virtual-device self-exclusion, and Bluetooth disconnect (`bt_power*.rs`).
- **`src/emu/`** — DualSense-to-XUSB/DS4 mapping; Xbox 360 / DS4 backends (`vigem/` pure-Rust `ViGEmBus` IOCTL client · `vigem_linux/` `uinput` + UHID · `vigem_macos/` stubs); Virtual DualSense (`dualsense/` clean-room USB/IP v1.1.1 for `usbip-win2` · `dualsense_linux/` UHID · `dualsense_macos/` stubs); virtual speaker/mic (`audio_device*.rs`).
- **`src/cloak/`** — Physical-controller cloaking (`mod.rs` direct `HidHide` IOCTL client · `linux.rs` `EVIOCGRAB` on evdev nodes · `macos.rs` stub), with virtual-device safety guards.
- **`src/engine/`** — Per-controller I/O loop (MMCSS `"Games"` on Windows), input processing, mouse/Flick Stick & keyboard/macro injection (`mouse/`, `keyboard/`), Bluetooth audio (`bt_audio/`), system mic mute (`win_mic*.rs`), foreground app watcher (`app_watcher*.rs`), CemuHook DSU & DSX UDP servers, DSX profile importer (`dsx_import.rs`), `ArcSwap` profiles, and wait-free `SeqLock` telemetry.
- **`src/tray/`, `src/startup*.rs`, `src/drivers*.rs`, `src/updater/`** — System tray & notifications, single-instance guard, launch at startup, driver/permission helpers, and GitHub Releases auto-updater.
- **`src/ui/`** — GPUI interface (`theme`, `spectrum/` design system, `pages/`, `controller_view`, `gyro_view/` 3D controller renderer, `sidebar`, `toast/`, `tray_flyout`, `platform_text.rs`, `window_chrome.rs`, `native_window_*.rs`, and `vk_map.rs`).
- **`installer/` & `packaging/`** — Windows Inno Setup script (`installer/dsmaster.iss`), Linux udev rules / desktop entry / `install.sh` / `package.sh` (`packaging/linux/`), and macOS `Info.plist` / `package.sh` (`packaging/macos/`).
