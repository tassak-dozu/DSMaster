# Windows Guide

## Requirements

- Windows 10 or Windows 11 (`x64` or `ARM64`)

## Installation

Download either the installer (`DSMaster-<tag>-windows-<arch>-setup.exe`) or the portable archive (`DSMaster-<tag>-windows-<arch>.zip`) from [GitHub Releases](https://github.com/tassak-dozu/DSMaster/releases).

DSMaster includes a built-in auto-updater that verifies downloads against `SHA256SUMS.txt`.

## Optional Drivers

DSMaster works out of the box in **Passthrough** mode. Install the drivers below (or trigger their installers from inside DSMaster's Settings) to unlock virtual controllers and cloaking:

- **[Nefarius ViGEmBus](https://github.com/nefarius/ViGEmBus/releases)** — Required for **Xbox 360** and **DualShock 4** emulation. The unified installer supports both `x64` and `ARM64`.
- **[Nefarius HidHide](https://github.com/nefarius/HidHide/releases)** — Hides the physical DualSense from games so you never get double input. On Windows ARM64, follow the [manual ARM64 installation guide](https://docs.nefarius.at/projects/HidHide/Manual-installation-on-ARM64/).
- **[vadimgrn/usbip-win2](https://github.com/vadimgrn/usbip-win2/releases)** *(BSD-2-Clause)* — Required for **Virtual DualSense** emulation and virtual Windows speaker/microphone endpoints (official `x64` and `arm64` installers).

> [!WARNING]
> **Anti-cheat note:** Virtual USB/IP emulation (`usbip-win2`) is intended for single-player and native-DualSense PC titles. Switch DSMaster to **Passthrough** mode (and avoid running `usbip-win2`) when playing competitive titles with strict kernel anti-cheat (e.g., FACEIT, Vanguard, Ricochet).
