<h1 align="center">
  <img src="assets/icon-blue.svg" alt="DSMaster" width="96" align="absmiddle" />
  &nbsp;DSMaster
</h1>

<p align="center">
  Fast, lightweight Windows app for PlayStation 5 DualSense and DualSense Edge controllers, with experimental Linux support. Built in Rust with a GPU-accelerated <a href="https://gpui.rs/">GPUI</a> interface.
</p>

**Linux support is experimental.** Prebuilt `x86_64` and `aarch64` (ARM64) builds run on Wayland and X11. [Install on Linux](#install-on-linux) · [Linux feature matrix](#linux-feature-matrix)

![DSMaster Overview](assets/screenshot.jpg)

## Features

- **USB & Bluetooth DualSense / DualSense Edge:** Plug-and-play support over USB or Bluetooth with live input monitoring, battery level, and hardware/firmware diagnostics.
- **Controller Emulation:** Emulate an **Xbox 360** or **DualShock 4** controller (ViGEmBus on Windows, `uinput` for Xbox 360 and UHID for DualShock 4 on Linux), or a **Virtual DualSense** (`usbip-win2` on Windows, UHID on Linux) so games get native adaptive triggers, lightbar RGB, player LEDs, and rumble even over Bluetooth.
- **Double-Input Protection:** Built-in cloaking hides your physical controller from games so you never get duplicate inputs (**HidHide** on Windows, an exclusive evdev grab on Linux — see the [Linux feature matrix](#linux-feature-matrix)).
- **Adaptive Triggers & Rumble:** Independent L2/R2 trigger presets (`Off`, `Soft`, `Rigid`, `Weapon`, `Bow`, `Slope`, `Pulse`, `Machine`, `Galloping`, `Custom`), custom force/position tuning, and rumble intensity scaling with live motor testing.
- **Lighting & LEDs:** Full RGB color picker, lightbar animations (`Static`, `Breathing`, `Rainbow`, `Battery`, `Trigger`), brightness control, player LEDs, mic mute LED override, low-battery red flash, and idle dim timer.
- **Bluetooth Audio, Mic & Audio-to-Haptics:** Stream PC audio to the controller's built-in speaker or 3.5 mm headphone jack over Bluetooth, use the controller's microphone as a system input device (Windows Sound, or PipeWire / PulseAudio on Linux), and turn PC or controller audio into live HD haptics.
- **Sticks, Triggers, Remapping & Hotkeys:** Radial/Axial deadzones, anti-deadzone, outer deadzone, response curves, hair-triggers, full button-to-button remapping, Turbo rapid-fire, and **keyboard hotkeys, media keys, and multi-step macros** (e.g. bind the controller's Mic button to mute Discord).
- **Touchpad Mouse, Gyro Aim & Flick Stick:** Use the touchpad as a desktop mouse (2-finger scroll, tap-to-click, split L/R click), aim with calibrated gyro (mouse or right stick), and snap-turn with **Flick Stick**.
- **Emulator & Mod Support:** Built-in **CemuHook / DSU** motion server (port `26760`) for Cemu, Dolphin, Ryujinx, and RPCS3, plus a **DSX-compatible UDP mod server** (port `6969`) for game mods that drive adaptive triggers and LEDs.
- **Per-App Profiles & Desktop Quality of Life:** Automatic profile switching per game, TOML export/import, live battery icon in the system tray, desktop notifications (connect, disconnect, low battery), optional Bluetooth idle auto-disconnect, launch at startup, and built-in GitHub Releases auto-updater.

## Requirements

### Windows

- Windows 10 or Windows 11 (`x64` or `ARM64`)
- [Nefarius ViGEmBus](https://github.com/nefarius/ViGEmBus/releases) driver for Xbox 360 and DualShock 4 emulation (the unified installer supports both x64 and ARM64)
- [Nefarius HidHide](https://github.com/nefarius/HidHide/releases) driver (optional) for hiding the physical controller. On Windows ARM64, HidHide requires a [manual ARM64 installation](https://docs.nefarius.at/projects/HidHide/Manual-installation-on-ARM64/).
- [vadimgrn/usbip-win2](https://github.com/vadimgrn/usbip-win2/releases) (BSD-2-Clause, optional) for Virtual DualSense emulation (official `x64` and `arm64` installers). *Anti-cheat note:* Virtual USB/IP emulation is intended for single-player and native-DualSense PC titles; switch DSMaster to **Passthrough** mode (and avoid running `usbip-win2`) when playing competitive titles with strict kernel anti-cheat (e.g., FACEIT, Vanguard, Ricochet).

### Linux requirements

- `x86_64` or `aarch64` (ARM64), Wayland or X11, with a working Vulkan driver (Mesa or the NVIDIA driver). The prebuilt archives target Ubuntu 22.04 (glibc 2.35) and newer compatible systems.
- Install the xkbcommon and XCB runtime libraries. On Ubuntu or Debian the packages are `libxkbcommon0`, `libxkbcommon-x11-0` and `libxcb1`.
- Kernel 5.12 or newer (in-tree `hid-playstation`; the DualSense Edge needs a recent kernel)
- PipeWire or PulseAudio with the `pactl` / `parec` tools (Fedora/Debian/Ubuntu: `pulseaudio-utils`, Arch: `libpulse`) for the audio features; BlueZ for Bluetooth controllers
- For the tray icon, a desktop with a system tray (KDE Plasma, Cinnamon, XFCE, LXQt, Budgie, Waybar…). On GNOME, install the *AppIndicator and KStatusNotifierItem Support* extension.

#### Install on Linux

1. Download an experimental Linux build for your CPU architecture (`x86_64` or `aarch64`).

   - For a tagged release, look for `DSMaster-<tag>-linux-<arch>.tar.gz` (e.g. `DSMaster-<tag>-linux-x86_64.tar.gz` or `DSMaster-<tag>-linux-aarch64.tar.gz`) under **Assets**. [GitHub Releases](https://github.com/tassak-dozu/DSMaster/releases)
   - To try the port before a Linux release is available, sign in to GitHub, open a successful CI run for the Linux port, and download **dsmaster-linux-x86_64** or **dsmaster-linux-aarch64** under **Artifacts**. Unzip the artifact to get the `.tar.gz` archive. [CI runs](https://github.com/tassak-dozu/DSMaster/actions/workflows/ci.yml)
   - To compile a checkout yourself, follow the [Linux build instructions](#build-on-linux).

2. In a directory containing just the downloaded DSMaster archive, run:

   ```sh
   tar xzf DSMaster-*-linux-*.tar.gz
   cd DSMaster-*-linux-*
   ./install.sh
   ```

3. Open **DSMaster** from your app menu. By default the installer places the executable at `~/.local/bin/dsmaster`.
4. Choose **Set up** when DSMaster offers to configure controller permissions, enter your password, and reconnect your DualSense. You can also run `./install.sh --system` from the extracted directory or use **Settings → System permissions** later.

The permissions let DSMaster stop the controller's touchpad from moving your mouse while it runs, hide the real controller from games while it emulates another one, and create virtual controllers.

DSMaster updates itself from inside the app; re-running `./install.sh` from a newer download works too.

**Uninstall:** run `./install.sh --uninstall --system` from the extracted folder to remove the app and the permissions (leave out `--system` to keep the permissions). Your settings in `~/.config/DSMaster` are kept.

<details>
<summary>What the permission setup installs</summary>

Linux needs no extra drivers, only access to a few devices. [`70-dsmaster.rules`](packaging/linux/70-dsmaster.rules) gives the logged-in user (`uaccess`) access to `/dev/uinput`, `/dev/uhid` and the DualSense / DualSense Edge `hidraw` and `evdev` nodes (USB and Bluetooth), and [`dsmaster-modules.conf`](packaging/linux/dsmaster-modules.conf) loads `uinput` and `uhid` at boot. The in-app setup installs the same two files through `pkexec` (polkit); `install.sh --system` uses `sudo`.

Like Steam's input rules, this lets any program running as you inject keyboard/mouse input (`/dev/uinput`) and create virtual HID devices (`/dev/uhid`). If you only use Xbox 360 emulation, you can omit the `uhid` rule from `/etc/udev/rules.d/70-dsmaster.rules`. DualShock 4 and Virtual DualSense both require it.

</details>

#### Linux feature matrix

| Feature | Linux | Notes |
| --- | --- | --- |
| USB & Bluetooth DualSense / Edge input, output, battery, firmware info | Yes | Through `hidraw` alongside the kernel `hid-playstation` driver |
| Xbox 360 / DualShock 4 emulation | Yes | Xbox 360 uses `uinput`. DualShock 4 uses UHID with the kernel's `hid-playstation` driver. |
| Virtual DualSense | Yes | `UHID` virtual device. It has no USB audio interface: speaker and microphone go through the PipeWire / PulseAudio virtual devices instead |
| Cloak (double-input protection) | Partial | Exclusive `EVIOCGRAB` on the controller's evdev nodes hides it from evdev / SDL-evdev games. It cannot hide the `hidraw` node, so Steam Input and SDL's HIDAPI backend still see the physical controller — disable Steam's PlayStation controller support (or use the virtual controller through Steam) when that causes double input |
| Bluetooth speaker / headphone audio, Audio-to-Haptics | Yes | Captures the default output's monitor via `parec` (or `pw-record`) |
| Virtual speaker & microphone devices | Yes | PipeWire / PulseAudio virtual sink and source |
| Bluetooth microphone | Driver-dependent | Choose **Test microphone** on **Audio & mic** or select the virtual microphone in a recording app. Some versions of `hid-playstation` interpret audio packets as mute-button presses. If DSMaster detects this, it pauses Bluetooth mic capture for that connection. Use USB for microphone input on affected kernels. |
| Mic button controls the system microphone | Yes | Default PipeWire / PulseAudio source mute |
| Keyboard hotkeys, media keys, macros, touchpad mouse, gyro mouse | Yes | `uinput` virtual keyboard / mouse. Hotkey **recording** works while the DSMaster window is focused (Windows records globally) |
| Per-app profile switching | Partial | Reads the focused X11 / XWayland window. Wine / Proton games appear as their `.exe` name (e.g. `eldenring.exe`), native games by process name (e.g. `hl2_linux`). Native Wayland windows cannot be detected |
| CemuHook DSU & DSX UDP servers | Yes | Same ports as on Windows |
| Tray icon & desktop notifications | Yes | StatusNotifierItem + freedesktop notifications |
| Hide to tray / Start minimized | Partial | X11: the window is fully hidden. Wayland does not let apps hide their own window, so DSMaster minimizes instead (it also minimizes when no tray host is running). Run with `WAYLAND_DISPLAY=` (XWayland) for true hide-to-tray. On Wayland, restoring a minimized window from the tray or by relaunching depends on the compositor honouring focus requests (it may only flash the taskbar entry) |
| Launch at login | Yes | XDG autostart entry |
| Bluetooth idle auto-disconnect | Yes | BlueZ |
| Auto-updater | Yes | Verifies the release tarball against `SHA256SUMS.txt` |

If DSMaster still shows Bluetooth after you plug in the USB cable, disconnect the controller in Bluetooth settings, then unplug and reconnect the cable. On some kernels, `hid-playstation` keeps the first input connection for a controller even when its USB microphone is available.

## Building

### Windows: MSVC (with Windows 11 SDK)

```powershell
cargo build --release
```

On Windows ARM64 (`aarch64-pc-windows-msvc`), also install LLVM (`clang`) and the MSVC ARM64 build tools (required by `ring` and `psm`), and ensure `fxc.exe` from the Windows 11 SDK is on `PATH` or set `GPUI_FXC_PATH`.

### Windows: MinGW / GNU (`x86_64-pc-windows-gnu`)

```powershell
cargo build --profile gui
```

### Build on Linux

Use the current stable Rust toolchain with Cargo. Install the C/C++ toolchain and GPUI development libraries for your distribution.

```sh
# Fedora
sudo dnf install gcc gcc-c++ make pkgconf-pkg-config libxkbcommon-devel libxkbcommon-x11-devel libxcb-devel wayland-devel vulkan-loader-devel fontconfig-devel
# Debian / Ubuntu
sudo apt install build-essential pkg-config libxkbcommon-dev libxkbcommon-x11-dev libxcb1-dev libwayland-dev libvulkan-dev libfontconfig-dev
# Arch
sudo pacman -S --needed base-devel libxkbcommon libxkbcommon-x11 libxcb wayland vulkan-icd-loader vulkan-headers fontconfig
```

Then build and install from the checkout:

```sh
cargo build --locked --release
packaging/linux/install.sh          # add --system to also set up controller permissions
```

To package a cross-compiled binary (for example `aarch64-unknown-linux-gnu`), pass the architecture and binary path to `packaging/linux/package.sh`:

```sh
sh packaging/linux/package.sh v0.5.0 aarch64 target/aarch64-unknown-linux-gnu/release/dsmaster
```

Set `RUST_LOG` (e.g. `RUST_LOG=dsmaster=debug`) to change the log level; Linux builds log warnings and DSMaster's own info messages to stderr by default.

### Build on macOS

Requires macOS 12+ with Xcode Command Line Tools (`xcode-select --install`) and the current stable Rust toolchain:

```sh
cargo build --locked --release
sh packaging/macos/package.sh v0.5.1
```

This creates `dist/DSMaster-v0.5.1-macos-<arch>.tar.gz` containing `DSMaster.app`. Grant **Input Monitoring** and **Accessibility** in **System Settings → Privacy & Security** so DSMaster can read DualSense HID reports and inject touchpad mouse / gyro aim / keyboard hotkeys. Virtual gamepad emulation (Xbox 360 / DS4 / Virtual DualSense) is unavailable on macOS without a signed Apple DriverKit extension; use **Passthrough** mode for native DualSense support.

### Tests

```sh
cargo test
```

## Architecture

Platform-independent code (protocol, processing, profiles, UI) is shared; every OS-specific module has a Windows and a Linux implementation with an identical API, selected at compile time with `#[cfg_attr(windows, path = …)]` / `#[cfg_attr(target_os = "linux", path = …)]` (Linux files are named `*_linux.rs`, `linux.rs` or `sys_linux.rs`).

- `src/protocol/` — Zero-allocation DualSense USB/Bluetooth report parser & encoder, output parser/encoder, IMU calibration, adaptive trigger payloads, synthetic feature reports (`0x05`, `0x09`, `0x20`), and clean-room USB/HID descriptors.
- `src/hid/` — HID transport (`device.rs`: overlapped Win32 HID · `device_linux.rs`: `hidraw`), enumeration (`enumerate/sys_*.rs`), device arrival/removal monitor (`hotplug.rs` PnP · `hotplug_linux.rs` inotify on `/dev` + sysfs), virtual-device self-exclusion, and Bluetooth power disconnect (`bt_power.rs` `IOCTL_BTH_DISCONNECT_DEVICE` · `bt_power_linux.rs` BlueZ).
- `src/emu/` — DualSense-to-XUSB/DS4 mapping; Xbox 360 / DS4 backends (`vigem/` pure-Rust `ViGEmBus` IOCTL client · `vigem_linux/` Xbox 360 via `uinput`, DS4 via UHID); Virtual DualSense (`dualsense/` clean-room USB/IP v1.1.1 for `usbip-win2` · `dualsense_linux/` `UHID`); virtual speaker/mic (`audio_device.rs` UAC over USB/IP · `audio_device_linux.rs` PipeWire / PulseAudio).
- `src/cloak/` — Physical-controller cloaking (`mod.rs`: direct `HidHide` IOCTL client with NT path translation · `linux.rs`: `EVIOCGRAB` on the controller's evdev nodes), with virtual-device safety guards.
- `src/engine/` — Per-controller I/O loop (MMCSS `"Games"` on Windows), input processing, mouse/Flick Stick & keyboard/macro injection (`mouse/`, `keyboard/`: `SendInput` · `uinput`), Bluetooth audio (`bt_audio/`: WASAPI · PipeWire/PulseAudio), system mic mute (`win_mic*.rs`), foreground app watcher (`app_watcher*.rs`), CemuHook DSU & DSX UDP servers, `ArcSwap` profiles, and wait-free `SeqLock` telemetry.
- `src/tray/`, `src/startup*.rs`, `src/drivers*.rs`, `src/updater/` — System tray & notifications (Shell notify icon · StatusNotifierItem + freedesktop notifications), single-instance guard, launch at startup (registry · XDG autostart), driver installers (official installers · udev permission rules via `pkexec`), and GitHub Releases updater.
- `src/ui/` — GPUI interface (`theme`, `widgets`, `icons`, `controller_view`, `sidebar`, `DsMasterView`), plus `platform_text.rs` (per-platform wording), `window_chrome.rs` (Linux client-side decorations: shadow, resize edges, window buttons), `native_window_*.rs` (hide-to-tray: `ShowWindow` · X11 withdraw / Wayland minimize), and `vk_map.rs` (GPUI key names → Windows virtual-key codes for hotkey recording on Linux).
- `packaging/linux/` — udev rules, modules-load.d entry, desktop entry, icon, and `install.sh`.

## Disclaimer

DSMaster is an independent, clean-room open-source project and is not affiliated with, endorsed by, or sponsored by Sony Interactive Entertainment LLC, Microsoft Corporation, or Valve Corporation. Linux is a registered trademark of Linus Torvalds. PlayStation, DualSense, DualShock, and Xbox are trademarks of their respective owners, used strictly for interoperability identification.

## License

Licensed under the [MIT License](LICENSE).
