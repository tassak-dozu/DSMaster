# Building from Source

Requires the current stable Rust toolchain (`rust-version = 1.88` or newer) with Cargo.

## Windows

### MSVC (with Windows 11 SDK)

```powershell
cargo build --release --locked
```

On Windows ARM64 (`aarch64-pc-windows-msvc`), also install LLVM (`clang`) and the MSVC ARM64 build tools (required by `ring` and `psm`), and ensure `fxc.exe` from the Windows 11 SDK is on `PATH` or set `GPUI_FXC_PATH`.

### MinGW / GNU (`x86_64-pc-windows-gnu`)

```powershell
cargo build --profile gui
```

## Linux

Install the C/C++ toolchain and GPUI development libraries for your distribution:

```sh
# Fedora
sudo dnf install gcc gcc-c++ make pkgconf-pkg-config libxkbcommon-devel libxkbcommon-x11-devel libxcb-devel wayland-devel vulkan-loader-devel fontconfig-devel

# Debian / Ubuntu
sudo apt install build-essential pkg-config libxkbcommon-dev libxkbcommon-x11-dev libxcb1-dev libwayland-dev libvulkan-dev libfontconfig-dev

# Arch
sudo pacman -S --needed base-devel libxkbcommon libxkbcommon-x11 libxcb wayland vulkan-icd-loader vulkan-headers fontconfig
```

Build and install from the checkout:

```sh
cargo build --locked --release
packaging/linux/install.sh          # add --system to also set up controller permissions
```

To package a (cross-compiled) release tarball:

```sh
sh packaging/linux/package.sh <tag> <arch> [path/to/dsmaster]
```

## macOS

Requires macOS 12+ with Xcode Command Line Tools (`xcode-select --install`):

```sh
cargo build --locked --release
sh packaging/macos/package.sh <tag>
```

This creates `dist/DSMaster-<tag>-macos-<arch>.tar.gz` containing `DSMaster.app`.

## Logging & Tests

Set `RUST_LOG` (e.g. `RUST_LOG=dsmaster=debug`) to adjust log verbosity.

Run the test suite:

```sh
cargo test --locked
```
