#!/bin/sh
# DSMaster Linux installer.
#
#   ./install.sh                  install for the current user (binary, launcher, icon)
#   ./install.sh --system         ... and install the device permission rules (prompts for sudo)
#   ./install.sh --uninstall      remove the per-user install
#   ./install.sh --uninstall --system   ... and remove the device permission rules
#
# Per-user files:
#   ${XDG_BIN_HOME:-~/.local/bin}/dsmaster
#   ${XDG_DATA_HOME:-~/.local/share}/applications/dsmaster.desktop
#   ${XDG_DATA_HOME:-~/.local/share}/icons/hicolor/scalable/apps/dsmaster.svg
# System files (--system):
#   /etc/udev/rules.d/70-dsmaster.rules            uaccess for /dev/uinput, /dev/uhid and the
#                                                  DualSense hidraw / evdev nodes
#   /etc/modules-load.d/dsmaster-modules.conf      load uinput + uhid at boot
#
# Works from an extracted release tarball (files next to this script) and from a source
# checkout (binary taken from target/release/dsmaster). Override with DSMASTER_BIN=/path.

set -eu

if [ "$(id -u)" = 0 ] && [ -n "${SUDO_USER:-}" ]; then
    printf '%s\n' "Run install.sh as your normal user (without sudo); it asks for sudo itself" \
        "when --system needs it. Under sudo the per-user files would land in /root." >&2
    exit 1
fi

APP_ID=dsmaster
UDEV_RULES_DEST=/etc/udev/rules.d/70-dsmaster.rules
MODULES_DEST=/etc/modules-load.d/dsmaster-modules.conf

BIN_DIR=${XDG_BIN_HOME:-$HOME/.local/bin}
DATA_DIR=${XDG_DATA_HOME:-$HOME/.local/share}
APPS_DIR=$DATA_DIR/applications
ICON_DIR=$DATA_DIR/icons/hicolor/scalable/apps

SCRIPT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)

usage() {
    sed -n '2,8p' "$0" | sed 's/^# \{0,1\}//'
}

say() {
    printf '%s\n' "$*"
}

die() {
    printf 'error: %s\n' "$*" >&2
    exit 1
}

SYSTEM=0
UNINSTALL=0
for arg in "$@"; do
    case $arg in
        --system) SYSTEM=1 ;;
        --uninstall) UNINSTALL=1 ;;
        -h | --help)
            usage
            exit 0
            ;;
        *)
            usage >&2
            die "unknown option: $arg"
            ;;
    esac
done

# Runs a command as root (directly when already root, otherwise through sudo).
as_root() {
    if [ "$(id -u)" -eq 0 ]; then
        "$@"
    elif command -v sudo >/dev/null 2>&1; then
        sudo "$@"
    else
        die "root privileges are required for --system (install sudo or run as root)"
    fi
}

# First existing file among the arguments.
first_file() {
    for candidate in "$@"; do
        if [ -f "$candidate" ]; then
            printf '%s\n' "$candidate"
            return 0
        fi
    done
    return 1
}

find_payload() {
    first_file "$SCRIPT_DIR/$1" "$SCRIPT_DIR/../../packaging/linux/$1" \
        || die "cannot find $1 next to install.sh"
}

refresh_desktop_caches() {
    if command -v update-desktop-database >/dev/null 2>&1; then
        update-desktop-database -q "$APPS_DIR" 2>/dev/null || true
    fi
    # No gtk-update-icon-cache here: a per-user hicolor cache that later goes stale hides
    # icons; without one, toolkits scan the directory directly.
}

install_user() {
    if [ -n "${DSMASTER_BIN:-}" ]; then
        bin=$DSMASTER_BIN
        [ -f "$bin" ] || die "DSMASTER_BIN does not exist: $bin"
    else
        bin=$(first_file "$SCRIPT_DIR/dsmaster" "$SCRIPT_DIR/../../target/release/dsmaster") \
            || die "cannot find the dsmaster binary (build with 'cargo build --release' or set DSMASTER_BIN)"
    fi
    desktop=$(find_payload dsmaster.desktop)
    icon=$(find_payload dsmaster.svg)

    mkdir -p "$BIN_DIR" "$APPS_DIR" "$ICON_DIR"
    # Copy to a temp name first so a running instance's binary is replaced atomically.
    cp "$bin" "$BIN_DIR/.$APP_ID.new"
    chmod 0755 "$BIN_DIR/.$APP_ID.new"
    mv -f "$BIN_DIR/.$APP_ID.new" "$BIN_DIR/$APP_ID"

    # Launchers do not always have ~/.local/bin on PATH: point Exec/TryExec at the binary.
    # Exec takes a quoted argument (Desktop Entry spec: escape " ` $ \ inside quotes, then
    # backslashes again at the string level); TryExec is a plain string value.
    target="$BIN_DIR/$APP_ID"
    exec_quoted=$(printf '%s' "$target" | sed -e 's/[\\"`$]/\\&/g' -e 's/\\/\\\\/g')
    tryexec_escaped=$(printf '%s' "$target" | sed -e 's/\\/\\\\/g')
    EXEC_LINE="Exec=\"$exec_quoted\"" TRYEXEC_LINE="TryExec=$tryexec_escaped" awk '
        /^Exec=dsmaster$/    { print ENVIRON["EXEC_LINE"]; next }
        /^TryExec=dsmaster$/ { print ENVIRON["TRYEXEC_LINE"]; next }
        { print }
    ' "$desktop" >"$APPS_DIR/$APP_ID.desktop"
    chmod 0644 "$APPS_DIR/$APP_ID.desktop"
    install -m 0644 "$icon" "$ICON_DIR/$APP_ID.svg"
    refresh_desktop_caches

    say "Installed $BIN_DIR/$APP_ID"
    say "Installed $APPS_DIR/$APP_ID.desktop"
    say "Installed $ICON_DIR/$APP_ID.svg"
    case ":$PATH:" in
        *":$BIN_DIR:"*) ;;
        *) say "Note: $BIN_DIR is not on your PATH; the app menu launcher still works." ;;
    esac
}

install_system() {
    rules=$(find_payload 70-dsmaster.rules)
    modules=$(find_payload dsmaster-modules.conf)

    say "Installing device permission rules (requires root)..."
    as_root install -D -m 0644 "$rules" "$UDEV_RULES_DEST"
    as_root install -D -m 0644 "$modules" "$MODULES_DEST"
    as_root modprobe uinput 2>/dev/null || say "Note: could not load the uinput module now"
    as_root modprobe uhid 2>/dev/null || say "Note: could not load the uhid module now"
    if command -v udevadm >/dev/null 2>&1; then
        as_root udevadm control --reload-rules
        as_root udevadm trigger --action=change --subsystem-match=misc \
            --subsystem-match=hidraw --subsystem-match=input
        as_root udevadm settle --timeout=10 2>/dev/null || true
    fi
    say "Installed $UDEV_RULES_DEST"
    say "Installed $MODULES_DEST"
    say "Reconnect your DualSense if it was already plugged in."
}

uninstall_user() {
    rm -f "$BIN_DIR/$APP_ID" "$APPS_DIR/$APP_ID.desktop" "$ICON_DIR/$APP_ID.svg"
    # Autostart entry created by "Launch at login".
    rm -f "${XDG_CONFIG_HOME:-$HOME/.config}/autostart/$APP_ID.desktop"
    refresh_desktop_caches
    say "Removed the per-user DSMaster install (settings in ~/.config are kept)."
}

uninstall_system() {
    say "Removing device permission rules (requires root)..."
    as_root rm -f "$UDEV_RULES_DEST" "$MODULES_DEST"
    if command -v udevadm >/dev/null 2>&1; then
        as_root udevadm control --reload-rules
    fi
    say "Removed $UDEV_RULES_DEST and $MODULES_DEST"
}

if [ "$UNINSTALL" -eq 1 ]; then
    uninstall_user
    if [ "$SYSTEM" -eq 1 ]; then
        uninstall_system
    fi
else
    install_user
    if [ "$SYSTEM" -eq 1 ]; then
        install_system
    else
        say "Tip: run '$0 --system' (or use Settings > System permissions in the app) to grant"
        say "     access to the controller, /dev/uinput and /dev/uhid."
    fi
fi
