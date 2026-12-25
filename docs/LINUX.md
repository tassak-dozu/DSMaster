# Linux Guide

> [!NOTE]
> Linux support is **experimental**. Prebuilt `x86_64` and `aarch64` (ARM64) archives run on Wayland and X11.

## Requirements

- `x86_64` or `aarch64` (ARM64), Wayland or X11, with a working Vulkan driver (Mesa or NVIDIA). Prebuilt archives target Ubuntu 22.04 (glibc 2.35) and newer compatible systems.
- Runtime libraries: `libxkbcommon0`, `libxkbcommon-x11-0`, and `libxcb1` (Debian/Ubuntu package names).
- Linux kernel **5.12+** (in-tree `hid-playstation`; DualSense Edge requires a recent kernel).
- PipeWire or PulseAudio with `pactl` / `parec` (`pulseaudio-utils` on Debian/Ubuntu/Fedora, `libpulse` on Arch) for audio features; BlueZ for Bluetooth controllers.
- A desktop with a system tray (KDE Plasma, Cinnamon, XFCE, LXQt, Budgie, Waybar, etc.) for the tray icon. On GNOME, install the *AppIndicator and KStatusNotifierItem Support* extension.

## Installation

1. Download `DSMaster-<tag>-linux-<arch>.tar.gz` (`x86_64` or `aarch64`) from [GitHub Releases](https://github.com/tassak-dozu/DSMaster/releases) (or download an artifact from [CI runs](https://github.com/tassak-dozu/DSMaster/actions/workflows/ci.yml) to test unreleased builds).
2. Extract and run the installer:

   ```sh
   tar xzf DSMaster-*-linux-*.tar.gz
   cd DSMaster-*-linux-*
   ./install.sh
   ```

3. Launch **DSMaster** from your app menu (installed to `~/.local/bin/dsmaster` by default).
4. Choose **Set up** when prompted to configure controller permissions, enter your password, and reconnect your controller. You can also run `./install.sh --system` or use **Settings → System permissions** later.

DSMaster updates itself from inside the app; re-running `./install.sh` from a newer download works too.

### Uninstall

Run `./install.sh --uninstall --system` from the extracted folder to remove the app and system permissions (omit `--system` to keep the permissions). Your configuration in `~/.config/DSMaster` is preserved.

<details>
<summary>What the permission setup installs</summary>

Linux requires no extra drivers—only access to a few device nodes:

- [`70-dsmaster.rules`](../packaging/linux/70-dsmaster.rules) grants the logged-in user (`uaccess`) access to `/dev/uinput`, `/dev/uhid`, and DualShock 4 / DualSense / DualSense Edge `hidraw` and `evdev` nodes (USB and Bluetooth).
- [`dsmaster-modules.conf`](../packaging/linux/dsmaster-modules.conf) loads `uinput` and `uhid` at boot.

The in-app setup installs these via `pkexec` (polkit); `install.sh --system` uses `sudo`. Like Steam's input rules, this allows programs running as your user to inject keyboard/mouse input (`/dev/uinput`) and create virtual HID devices (`/dev/uhid`). If you only use Xbox 360 emulation, you can omit the `uhid` rule from `/etc/udev/rules.d/70-dsmaster.rules`. DualShock 4 and Virtual DualSense both require it.

</details>

## Feature Matrix

| Feature | Status | Notes |
| --- | --- | --- |
| USB & Bluetooth DualShock 4 / DualSense / Edge input, output, battery, firmware info | Yes | Via `hidraw` alongside the kernel `hid-playstation` driver |
| Xbox 360 / DualShock 4 emulation | Yes | Xbox 360 via `uinput`; DualShock 4 via UHID with `hid-playstation` |
| Virtual DualSense | Yes | UHID virtual device; speaker and mic go through PipeWire / PulseAudio virtual devices |
| Cloak (double-input protection) | Partial | Exclusive `EVIOCGRAB` on evdev nodes hides the controller from evdev/SDL-evdev games, but cannot hide `hidraw`. Disable Steam Input's PlayStation support if you see duplicate input |
| Bluetooth speaker / headphone audio, Audio-to-Haptics | Yes | Captures default output monitor via `parec` (or `pw-record`) |
| Virtual speaker & microphone devices | Yes | PipeWire / PulseAudio virtual sink and source |
| Bluetooth microphone | Driver-dependent | Some `hid-playstation` versions misinterpret audio packets as mute-button presses; DSMaster pauses BT mic capture if detected. Use USB mic on affected kernels |
| Mic button controls system microphone | Yes | Toggles default PipeWire / PulseAudio source mute |
| Keyboard hotkeys, media keys, macros, touchpad mouse, gyro mouse | Yes | `uinput` virtual keyboard/mouse. Hotkey recording works while the DSMaster window is focused |
| Per-app profile switching | Partial | Tracks focused X11 / XWayland windows (Wine/Proton `.exe` and native apps) plus native Wayland windows on compositors with `zwlr_foreign_toplevel_management_v1` (Sway, Hyprland, River, Wayfire, COSMIC) |
| CemuHook DSU & DSX UDP servers | Yes | Same ports as Windows (`26760` / `6969`) |
| Tray icon, flyout & desktop notifications | Yes | StatusNotifierItem + tray flyout (`zwlr_layer_shell_v1` on Wayland, positioned overlay on X11) + freedesktop notifications |
| Hide to tray / Start minimized | Yes | True hide-to-tray on both Wayland and X11; restores and focuses via `xdg_activation_v1` on Wayland and `_NET_ACTIVE_WINDOW` on X11 |
| Launch at login | Yes | XDG autostart entry |
| Bluetooth idle auto-disconnect | Yes | BlueZ |
| Auto-updater | Yes | Verifies release tarball against `SHA256SUMS.txt` |

## Troubleshooting

- **Controller stays on Bluetooth after plugging in USB:** Disconnect the controller in Bluetooth settings, then unplug and reconnect the USB cable. Some kernels keep the first input connection active even when USB audio is available.
