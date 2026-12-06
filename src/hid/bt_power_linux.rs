//! Bluetooth power-off (ACL disconnect) on Linux via BlueZ.
//!
//! Primary path: the system D-Bus (`org.bluez`): `ObjectManager.GetManagedObjects` on `/`,
//! find the `org.bluez.Device1` object whose `Address` matches, and call its `Disconnect`
//! method. Fallback (no D-Bus / policy denial): `bluetoothctl disconnect AA:BB:CC:DD:EE:FF`
//! with a timeout. Dropping the link makes a DualSense power itself off, exactly like
//! `IOCTL_BTH_DISCONNECT_DEVICE` on Windows.

use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use tracing::{debug, info, warn};
use zbus::blocking::Connection;
use zbus::blocking::fdo::ObjectManagerProxy;
use zbus::zvariant::{OwnedObjectPath, Value};

use super::mac::format_mac;

const BLUEZ_SERVICE: &str = "org.bluez";
const BLUEZ_DEVICE_IFACE: &str = "org.bluez.Device1";
const BLUETOOTHCTL_TIMEOUT: Duration = Duration::from_secs(8);

/// Disconnects a Bluetooth device by its 6-byte MAC address through BlueZ.
///
/// Dropping the ACL link causes a DualSense / DualSense Edge controller to power itself off
/// immediately to conserve battery (or switch cleanly to wired mode when plugged into USB).
pub fn disconnect_bluetooth_device(mac: [u8; 6]) -> Result<(), String> {
    disconnect_bluetooth_device_inner(mac, true)
}

/// Best-effort Bluetooth disconnect that logs at `debug` level instead of `warn` when the
/// device is already disconnected or BlueZ does not accept the disconnect.
pub fn disconnect_bluetooth_device_quiet(mac: [u8; 6]) -> Result<(), String> {
    disconnect_bluetooth_device_inner(mac, false)
}

/// Outcome of the D-Bus attempt.
enum DbusOutcome {
    Disconnected,
    /// BlueZ knows the device but it is not connected (nothing to do).
    NotConnected,
    /// BlueZ has no such device (or no adapter).
    NotFound,
    /// D-Bus itself failed (no system bus, BlueZ not running, access denied, call error).
    Failed(String),
}

fn disconnect_bluetooth_device_inner(mac: [u8; 6], warn_on_failure: bool) -> Result<(), String> {
    if mac == [0; 6] {
        return Err("Bluetooth MAC address unavailable".to_owned());
    }
    let mac_str = format_mac(mac);

    let dbus_err = match disconnect_via_dbus(&mac_str) {
        DbusOutcome::Disconnected => {
            info!(mac = %mac_str, "Disconnected Bluetooth controller via BlueZ Device1.Disconnect");
            return Ok(());
        }
        DbusOutcome::NotConnected => {
            if warn_on_failure {
                warn!(mac = %mac_str, "Bluetooth controller is not connected; nothing to disconnect");
            } else {
                debug!(mac = %mac_str, "Bluetooth controller is already disconnected");
            }
            return Err("Bluetooth device is not connected".to_owned());
        }
        DbusOutcome::NotFound => "device unknown to BlueZ".to_owned(),
        DbusOutcome::Failed(e) => e,
    };

    match disconnect_via_bluetoothctl(&mac_str) {
        Ok(()) => {
            info!(mac = %mac_str, "Disconnected Bluetooth controller via bluetoothctl");
            Ok(())
        }
        Err(ctl_err) => {
            if warn_on_failure {
                warn!(
                    mac = %mac_str,
                    dbus_error = %dbus_err,
                    bluetoothctl_error = %ctl_err,
                    "BlueZ did not disconnect the Bluetooth controller"
                );
            } else {
                debug!(
                    mac = %mac_str,
                    dbus_error = %dbus_err,
                    bluetoothctl_error = %ctl_err,
                    "BlueZ did not disconnect the Bluetooth controller"
                );
            }
            Err("Failed to disconnect Bluetooth device".to_owned())
        }
    }
}

fn disconnect_via_dbus(mac_str: &str) -> DbusOutcome {
    let conn = match Connection::system() {
        Ok(c) => c,
        Err(e) => return DbusOutcome::Failed(format!("system bus: {e}")),
    };
    let objects = match ObjectManagerProxy::builder(&conn)
        .destination(BLUEZ_SERVICE)
        .and_then(|b| b.path("/"))
        .and_then(|b| b.build())
        .and_then(|p| p.get_managed_objects().map_err(zbus::Error::from))
    {
        Ok(o) => o,
        Err(e) => return DbusOutcome::Failed(format!("GetManagedObjects: {e}")),
    };

    let mut found: Option<(OwnedObjectPath, bool)> = None;
    for (path, ifaces) in objects {
        let Some(props) = ifaces
            .iter()
            .find(|(name, _)| name.as_str() == BLUEZ_DEVICE_IFACE)
            .map(|(_, p)| p)
        else {
            continue;
        };
        let addr_matches = props.get("Address").is_some_and(
            |v| matches!(&**v, Value::Str(s) if s.as_str().eq_ignore_ascii_case(mac_str)),
        );
        if !addr_matches {
            continue;
        }
        let connected = props
            .get("Connected")
            .is_some_and(|v| matches!(&**v, Value::Bool(true)));
        // Several adapters may know the same device; prefer the connected one.
        if connected || found.is_none() {
            found = Some((path, connected));
        }
        if connected {
            break;
        }
    }

    let Some((path, connected)) = found else {
        return DbusOutcome::NotFound;
    };
    if !connected {
        return DbusOutcome::NotConnected;
    }
    match conn.call_method(
        Some(BLUEZ_SERVICE),
        path.as_ref(),
        Some(BLUEZ_DEVICE_IFACE),
        "Disconnect",
        &(),
    ) {
        Ok(_) => DbusOutcome::Disconnected,
        Err(e) => DbusOutcome::Failed(format!("Device1.Disconnect: {e}")),
    }
}

fn disconnect_via_bluetoothctl(mac_str: &str) -> Result<(), String> {
    let mut child = Command::new("bluetoothctl")
        .args(["disconnect", mac_str])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("spawn bluetoothctl: {e}"))?;
    // bluetoothctl waits forever when bluetoothd is not running; bound it.
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(status)) => return Err(format!("bluetoothctl exited with {status}")),
            Ok(None) if start.elapsed() >= BLUETOOTHCTL_TIMEOUT => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("bluetoothctl timed out".to_owned());
            }
            Ok(None) => thread::sleep(Duration::from_millis(50)),
            Err(e) => return Err(format!("wait bluetoothctl: {e}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_mac_is_rejected() {
        assert!(disconnect_bluetooth_device([0; 6]).is_err());
        assert!(disconnect_bluetooth_device_quiet([0; 6]).is_err());
    }

    /// Talks to the real BlueZ daemon: an unknown address must fail cleanly (D-Bus lookup
    /// finds nothing, the bluetoothctl fallback refuses) without hanging.
    #[test]
    #[ignore = "talks to the system BlueZ daemon"]
    fn live_unknown_device_fails_cleanly() {
        match disconnect_via_dbus("02:D5:7E:57:FF:FE") {
            DbusOutcome::NotFound => {}
            // No system bus / BlueZ not running on this machine.
            DbusOutcome::Failed(e) => eprintln!("BlueZ unavailable: {e}"),
            _ => panic!("unknown device must not be found"),
        }
        let t0 = Instant::now();
        assert!(disconnect_bluetooth_device_quiet([0x02, 0xD5, 0x7E, 0x57, 0xFF, 0xFE]).is_err());
        assert!(t0.elapsed() < BLUETOOTHCTL_TIMEOUT + Duration::from_secs(2));
    }
}
