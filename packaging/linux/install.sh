#!/bin/sh
# DSMaster installer for Linux.
#
#   ./install.sh                        install DSMaster for your user
#   ./install.sh --system               ... and set up controller permissions (asks for sudo)
#   ./install.sh --uninstall            remove DSMaster (your settings are kept)
#   ./install.sh --uninstall --system   ... and remove the controller permissions
#
# Per-user files: ~/.local/bin/dsmaster, its app-menu entry and icon (XDG_BIN_HOME /
# XDG_DATA_HOME are honoured). --system adds /etc/udev/rules.d/70-dsmaster.rules (device
# access for the logged-in user) and /etc/modules-load.d/dsmaster-modules.conf (uinput + uhid).
# Works from the release tarball and from a source checkout (target/release/dsmaster);
# DSMASTER_BIN=/path/to/dsmaster overrides the binary.

set -eu

if [ "$(id -u)" = 0 ] && [ -n "${SUDO_USER:-}" ]; then
    echo "Please run ./install.sh without sudo - it asks for your password itself when needed." >&2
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

die() {
    printf 'Error: %s\n' "$*" >&2
    exit 1
}

SYSTEM=0
UNINSTALL=0
for arg in "$@"; do
    case $arg in
        --system) SYSTEM=1 ;;
        --uninstall) UNINSTALL=1 ;;
        -h | --help)
            sed -n '4,7p' "$0" | sed 's/^# \{0,1\}//'
            exit 0
            ;;
        *) die "unknown option '$arg' (see ./install.sh --help)" ;;
    esac
done

as_root() {
    if [ "$(id -u)" -eq 0 ]; then
        "$@"
    elif command -v sudo >/dev/null 2>&1; then
        sudo "$@"
    else
        die "--system needs root: install sudo or run it as root"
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
        || die "$1 is missing - run install.sh from the extracted DSMaster folder"
}

refresh_desktop_caches() {
    # No gtk-update-icon-cache: a stale per-user hicolor cache hides icons, while without
    # one toolkits scan the directory directly.
    if command -v update-desktop-database >/dev/null 2>&1; then
        update-desktop-database -q "$APPS_DIR" 2>/dev/null || true
    fi
}

install_user() {
    if [ -n "${DSMASTER_BIN:-}" ]; then
        bin=$DSMASTER_BIN
        [ -f "$bin" ] || die "DSMASTER_BIN does not exist: $bin"
    else
        bin=$(first_file "$SCRIPT_DIR/dsmaster" "$SCRIPT_DIR/../../target/release/dsmaster") \
            || die "dsmaster binary not found (build it with 'cargo build --release' or set DSMASTER_BIN)"
    fi
    desktop=$(find_payload dsmaster.desktop)
    icon=$(find_payload dsmaster.svg)

    mkdir -p "$BIN_DIR" "$APPS_DIR" "$ICON_DIR"
    # Temp name + rename, so a running DSMaster keeps its old binary until it restarts.
    cp "$bin" "$BIN_DIR/.$APP_ID.new"
    chmod 0755 "$BIN_DIR/.$APP_ID.new"
    mv -f "$BIN_DIR/.$APP_ID.new" "$BIN_DIR/$APP_ID"

    # Launchers do not always have ~/.local/bin on PATH, so Exec/TryExec use the full path.
    # Exec is a quoted argument (Desktop Entry spec: escape " ` $ \ inside the quotes, then
    # backslashes again at the string level); TryExec is a plain string.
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

    echo "DSMaster for Linux (experimental) is installed. Open it from your app menu (or run $target)."
}

install_system() {
    rules=$(find_payload 70-dsmaster.rules)
    modules=$(find_payload dsmaster-modules.conf)

    echo "Setting up controller permissions (you may be asked for your password)..."
    as_root install -D -m 0644 "$rules" "$UDEV_RULES_DEST"
    as_root install -D -m 0644 "$modules" "$MODULES_DEST"
    as_root modprobe uinput 2>/dev/null || true
    as_root modprobe uhid 2>/dev/null || true
    if command -v udevadm >/dev/null 2>&1; then
        as_root udevadm control --reload-rules
        as_root udevadm trigger --action=change --subsystem-match=misc \
            --subsystem-match=hidraw --subsystem-match=input
        as_root udevadm settle --timeout=10 2>/dev/null || true
    fi
    echo "Controller permissions are set up. Reconnect your controller if it is plugged in."
}

uninstall_user() {
    rm -f "$BIN_DIR/$APP_ID" "$APPS_DIR/$APP_ID.desktop" "$ICON_DIR/$APP_ID.svg"
    # Created by "Launch at login".
    rm -f "${XDG_CONFIG_HOME:-$HOME/.config}/autostart/$APP_ID.desktop"
    refresh_desktop_caches
    echo "DSMaster is uninstalled. Your settings in ~/.config/DSMaster were kept."
}

uninstall_system() {
    echo "Removing controller permissions (you may be asked for your password)..."
    as_root rm -f "$UDEV_RULES_DEST" "$MODULES_DEST"
    if command -v udevadm >/dev/null 2>&1; then
        as_root udevadm control --reload-rules
    fi
    echo "Controller permissions are removed."
}

if [ "$UNINSTALL" -eq 1 ]; then
    uninstall_user
    if [ "$SYSTEM" -eq 1 ]; then
        uninstall_system
    elif [ -f "$UDEV_RULES_DEST" ]; then
        echo "Controller permissions are still set up; remove them with: $0 --uninstall --system"
    fi
elif [ "$SYSTEM" -eq 1 ]; then
    install_user
    install_system
else
    install_user
    if [ ! -f "$UDEV_RULES_DEST" ]; then
        echo "On first start DSMaster offers to set up controller permissions (one password"
        echo "prompt). To do it from this terminal instead, run: $0 --system"
    fi
fi
