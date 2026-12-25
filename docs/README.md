<h1 align="center">
  <img src="../assets/icon-blue.svg" alt="DSMaster" width="88" align="absmiddle" />
  &nbsp;DSMaster
</h1>

<p align="center">
  Fast, lightweight controller manager for DualShock 4, DualSense &amp; DualSense Edge.<br/>
  Built in Rust with a GPU-accelerated <a href="https://gpui.rs/">GPUI</a> interface.
</p>

<p align="center">
  <a href="https://github.com/tassak-dozu/DSMaster/releases"><img src="https://img.shields.io/github/v/release/tassak-dozu/DSMaster?style=flat-square" alt="Latest Release" /></a>
  <a href="../LICENSE"><img src="https://img.shields.io/github/license/tassak-dozu/DSMaster?style=flat-square" alt="License" /></a>
  <img src="https://img.shields.io/badge/platform-Windows%20%7C%20Linux%20%7C%20macOS-blue?style=flat-square" alt="Platforms" />
</p>

<p align="center">
  <a href="#download">Download</a> ·
  <a href="#features">Features</a> ·
  <a href="#platform-support">Platform Support</a> ·
  <a href="#documentation">Documentation</a>
</p>

![DSMaster Overview](../assets/screenshot.jpg)

## Features

- **USB & Bluetooth DualShock 4 / DualSense / Edge** — Live input monitoring, 3D gyro view, battery telemetry, and firmware diagnostics.
- **Controller Emulation & Cloaking** — Emulate Xbox 360, DualShock 4, or a Virtual DualSense (native triggers, lightbar, and rumble over Bluetooth) with double-input protection.
- **Adaptive Triggers & Rumble** — Independent L2/R2 trigger presets, custom force/position curves, rumble scaling, and live motor testing.
- **Lighting & Themes** — Full RGB lightbar animations, player & mic LEDs, idle dim, plus built-in UI themes.
- **Audio, Mic & Audio-to-Haptics** — Stream PC audio to the controller speaker/headphone jack over Bluetooth, use the controller mic, and drive HD haptics from audio.
- **Remapping, Gyro & Flick Stick** — Deadzones, response curves, hair-triggers, Turbo, keyboard hotkeys & macros, touchpad mouse, gyro aim, and Flick Stick.
- **Emulators, Mods & Profiles** — CemuHook/DSU motion server (`:26760`), DSX UDP mod server (`:6969`), per-app auto-switching, TOML export/import, and DSX profile import.
- **Desktop QoL** — System tray with live battery icon, desktop notifications, Bluetooth idle auto-disconnect, launch at startup, and built-in auto-updater.

Both DualShock 4 revisions support direct USB and Bluetooth connections, remapping, gyro, touchpad, standard rumble, and RGB lightbar control. Share uses the Create binding in existing profiles. Adaptive triggers, player and mic LEDs, and Bluetooth audio streaming are DualSense features.

Choose the interface language under **Settings → General → Appearance → Language**. All 22 bundled locales cover the full interface message catalog, including controller settings, platform permissions, profile management, and notifications.

## Download

Grab the latest build from [GitHub Releases](https://github.com/tassak-dozu/DSMaster/releases):

- **Windows** (`x64`, `arm64`) — Run the installer (`-setup.exe`) or portable `.zip`. Optional drivers for emulation and cloaking are covered in [WINDOWS.md](WINDOWS.md).
- **Linux *(experimental)*** (`x86_64`, `aarch64`) — Extract the `.tar.gz` and run `./install.sh`. See [LINUX.md](LINUX.md) for dependencies and permissions.
- **macOS *(experimental)*** (`aarch64`, `x86_64`) — Extract `DSMaster.app` from the `.tar.gz` and grant Input Monitoring & Accessibility. See [MACOS.md](MACOS.md).

## Platform Support

| Capability | Windows | Linux *(exp.)* | macOS *(exp.)* |
| --- | :---: | :---: | :---: |
| USB & Bluetooth input, triggers, LEDs, rumble | Yes | Yes | Yes |
| Xbox 360 / DS4 / Virtual DualSense emulation | Yes | Yes | No *(Passthrough only)* |
| Physical controller cloaking | Yes | Partial | No |
| Bluetooth audio, mic & Audio-to-Haptics | Yes | Yes | Partial *(USB mic; no virtual audio)* |
| Touchpad mouse, gyro aim, Flick Stick, hotkeys | Yes | Yes | Yes |
| Per-app profile switching | Yes | Partial *(X11 / wlroots Wayland)* | Yes |
| CemuHook DSU & DSX UDP servers | Yes | Yes | Yes |
| System tray, hide-to-tray, notifications & auto-updater | Yes | Yes | Yes |

## Documentation

- [Windows Guide](WINDOWS.md) — Requirements, optional drivers, and anti-cheat notes
- [Linux Guide](LINUX.md) — Dependencies, installation, udev permissions, and full feature matrix
- [macOS Guide](MACOS.md) — Installation, Privacy & Security permissions, and limitations
- [Building from Source](BUILDING.md) — Build, cross-compile, package, and test instructions
- [Architecture](ARCHITECTURE.md) — Codebase layout across Windows, Linux, and macOS

## Disclaimer

DSMaster is an independent, clean-room open-source project and is not affiliated with, endorsed by, or sponsored by Sony Interactive Entertainment LLC, Microsoft Corporation, Apple Inc., or Valve Corporation. PlayStation, DualSense, DualShock, Xbox, and macOS are trademarks of their respective owners, used strictly for interoperability identification.

## License

Licensed under the [MIT License](../LICENSE).
