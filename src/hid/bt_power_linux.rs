//! Bluetooth power-off (ACL disconnect) on Linux via BlueZ.
//!
//! Primary path: the system D-Bus (`org.bluez`): `ObjectManager.GetManagedObjects` on `/`,
//! find the `org.bluez.Device1` object whose `Address` matches, and call its `Disconnect`
//! method. Fallback (no D-Bus / policy denial / failed call): `bluetoothctl disconnect
//! AA:BB:CC:DD:EE:FF` with a timeout. Dropping the link makes a DualSense power itself off,
//! exactly like `IOCTL_BTH_DISCONNECT_DEVICE` on Windows.
//!
//! The public functions never block their caller for long (they run on the UI thread and on
//! controller session loops): only the device lookup runs inline, bounded by a 1.5 s D-Bus
//! method timeout. `Device1.Disconnect` replies only once the link is down (0.5–2 s) and the
//! `bluetoothctl` fallback can take seconds, so both run on a detached worker thread; the
//! call returns `Ok` once the request is dispatched and the worker logs the eventual outcome
//! (`warn` for the normal variant, `debug` for the quiet one).

use std::collections::HashSet;
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use tracing::{debug, info, warn};
use zbus::blocking::Connection;
use zbus::blocking::fdo::ObjectManagerProxy;
use zbus::zvariant::{OwnedObjectPath, Value};

use super::mac::format_mac;

const BLUEZ_SERVICE: &str = "org.bluez";
const BLUEZ_DEVICE_IFACE: &str = "org.bluez.Device1";
/// Bound for the inline device lookup (same budget as the RealtimeKit calls).
const LOOKUP_TIMEOUT: Duration = Duration::from_millis(1500);
/// Bound for `Device1.Disconnect`, which replies only after the link is torn down.
const DISCONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const BLUETOOTHCTL_TIMEOUT: Duration = Duration::from_secs(8);

/// Disconnects a Bluetooth device by its 6-byte MAC address through BlueZ.
///
/// Dropping the ACL link causes a DualSense / DualSense Edge controller to power itself off
/// immediately to conserve battery (or switch cleanly to wired mode when plugged into USB).
/// Returns once the disconnect has been dispatched (see the module docs).
pub fn disconnect_bluetooth_device(mac: [u8; 6]) -> Result<(), String> {
    disconnect_bluetooth_device_inner(mac, true)
}

/// Best-effort Bluetooth disconnect that logs at `debug` level instead of `warn` when the
/// device is already disconnected or BlueZ does not accept the disconnect.
pub fn disconnect_bluetooth_device_quiet(mac: [u8; 6]) -> Result<(), String> {
    disconnect_bluetooth_device_inner(mac, false)
}

/// Result of looking the device up in BlueZ.
enum Lookup {
    /// Device object path and whether it is currently connected.
    Found(OwnedObjectPath, bool),
    /// BlueZ has no such device (or no adapter).
    NotFound,
    /// D-Bus itself failed (no system bus, BlueZ not running, access denied, timeout).
    Failed(String),
}

/// MACs with a disconnect worker in flight (avoids piling up workers on repeated requests).
fn in_flight() -> &'static Mutex<HashSet<[u8; 6]>> {
    static IN_FLIGHT: OnceLock<Mutex<HashSet<[u8; 6]>>> = OnceLock::new();
    IN_FLIGHT.get_or_init(|| Mutex::new(HashSet::new()))
}

struct InFlightGuard([u8; 6]);

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        in_flight().lock().remove(&self.0);
    }
}

fn log_failure(warn_on_failure: bool, mac_str: &str, msg: &str, detail: &str) {
    if warn_on_failure {
        warn!(mac = %mac_str, detail = %detail, "{msg}");
    } else {
        debug!(mac = %mac_str, detail = %detail, "{msg}");
    }
}

fn disconnect_bluetooth_device_inner(mac: [u8; 6], warn_on_failure: bool) -> Result<(), String> {
    if mac == [0; 6] {
        return Err("the controller's Bluetooth address is unknown".to_owned());
    }
    let mac_str = format_mac(mac);
    if !in_flight().lock().insert(mac) {
        debug!(mac = %mac_str, "Bluetooth disconnect already in progress");
        return Ok(());
    }
    let guard = InFlightGuard(mac);

    let dbus_target = match lookup_device(&mac_str) {
        Lookup::Found(path, true) => Some(path),
        Lookup::Found(_, false) => {
            log_failure(
                warn_on_failure,
                &mac_str,
                "Bluetooth controller is not connected; nothing to disconnect",
                "Device1.Connected = false",
            );
            return Err("the controller is not connected over Bluetooth".to_owned());
        }
        Lookup::NotFound => {
            log_failure(
                warn_on_failure,
                &mac_str,
                "BlueZ does not know this Bluetooth controller",
                "no org.bluez.Device1 with this Address",
            );
            return Err("the controller is not paired with this computer".to_owned());
        }
        Lookup::Failed(e) => {
            debug!(mac = %mac_str, error = %e, "BlueZ lookup failed; falling back to bluetoothctl");
            None
        }
    };

    let worker_mac = mac_str.clone();
    thread::Builder::new()
        .name("ds-bt-disconnect".to_owned())
        .spawn(move || {
            let _guard = guard;
            disconnect_worker(&worker_mac, dbus_target, warn_on_failure);
        })
        .map(|_| ())
        .map_err(|e| format!("could not start the disconnect ({e})"))
}

/// Performs the (slow) disconnect: `Device1.Disconnect` when the device was found, then the
/// `bluetoothctl` fallback, logging the outcome.
fn disconnect_worker(mac_str: &str, dbus_target: Option<OwnedObjectPath>, warn_on_failure: bool) {
    let dbus_err = match dbus_target {
        Some(path) => match call_disconnect(&path) {
            Ok(()) => {
                info!(mac = %mac_str, "Disconnected Bluetooth controller via BlueZ Device1.Disconnect");
                return;
            }
            Err(e) => e,
        },
        None => "BlueZ lookup failed".to_owned(),
    };
    match disconnect_via_bluetoothctl(mac_str) {
        Ok(()) => info!(mac = %mac_str, "Disconnected Bluetooth controller via bluetoothctl"),
        Err(ctl_err) => log_failure(
            warn_on_failure,
            mac_str,
            "BlueZ did not disconnect the Bluetooth controller",
            &format!("D-Bus: {dbus_err}; bluetoothctl: {ctl_err}"),
        ),
    }
}

fn system_bus(timeout: Duration) -> zbus::Result<Connection> {
    zbus::blocking::connection::Builder::system()?
        .method_timeout(timeout)
        .build()
}

/// Shared system-bus connection with the short lookup timeout (reconnects after failures).
static LOOKUP_CONN: Mutex<Option<Connection>> = Mutex::new(None);

fn lookup_connection() -> zbus::Result<Connection> {
    let mut guard = LOOKUP_CONN.lock();
    if let Some(c) = guard.as_ref() {
        return Ok(c.clone());
    }
    let c = system_bus(LOOKUP_TIMEOUT)?;
    *guard = Some(c.clone());
    Ok(c)
}

/// Drops the cached connection so the next lookup reconnects (e.g. after a bus restart).
fn forget_lookup_connection() {
    *LOOKUP_CONN.lock() = None;
}

fn lookup_device(mac_str: &str) -> Lookup {
    let conn = match lookup_connection() {
        Ok(c) => c,
        Err(e) => return Lookup::Failed(format!("system bus: {e}")),
    };
    let objects = match ObjectManagerProxy::builder(&conn)
        .destination(BLUEZ_SERVICE)
        .and_then(|b| b.path("/"))
        .and_then(|b| b.build())
        .and_then(|p| p.get_managed_objects().map_err(zbus::Error::from))
    {
        Ok(o) => o,
        Err(e) => {
            forget_lookup_connection();
            return Lookup::Failed(format!("GetManagedObjects: {e}"));
        }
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
    match found {
        Some((path, connected)) => Lookup::Found(path, connected),
        None => Lookup::NotFound,
    }
}

fn call_disconnect(path: &OwnedObjectPath) -> Result<(), String> {
    let conn = system_bus(DISCONNECT_TIMEOUT).map_err(|e| format!("system bus: {e}"))?;
    conn.call_method(
        Some(BLUEZ_SERVICE),
        path.as_ref(),
        Some(BLUEZ_DEVICE_IFACE),
        "Disconnect",
        &(),
    )
    .map(|_| ())
    .map_err(|e| format!("Device1.Disconnect: {e}"))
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

    /// Talks to the real BlueZ daemon: an unknown address must be rejected by the bounded
    /// lookup without hanging the caller.
    #[test]
    #[ignore = "talks to the system BlueZ daemon"]
    fn live_unknown_device_fails_cleanly() {
        let mac = [0x02, 0xD5, 0x7E, 0x57, 0xFF, 0xFE];
        let t0 = Instant::now();
        let lookup = lookup_device(&format_mac(mac));
        let res = disconnect_bluetooth_device_quiet(mac);
        assert!(t0.elapsed() < 2 * LOOKUP_TIMEOUT, "caller must not block");
        match lookup {
            Lookup::NotFound => assert!(res.is_err()),
            Lookup::Failed(e) => eprintln!("BlueZ unavailable ({e}); fallback dispatched: {res:?}"),
            Lookup::Found(..) => panic!("unknown device must not be found"),
        }
        // Let a possibly dispatched fallback worker finish before the process exits.
        let deadline = Instant::now() + BLUETOOTHCTL_TIMEOUT + Duration::from_secs(1);
        while in_flight().lock().contains(&mac) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn concurrent_requests_for_the_same_mac_are_deduplicated() {
        let mac = [0x02, 0xD5, 0x7E, 0x57, 0xEE, 0x01];
        in_flight().lock().insert(mac);
        assert!(disconnect_bluetooth_device_quiet(mac).is_ok());
        assert!(in_flight().lock().contains(&mac));
        drop(InFlightGuard(mac));
        assert!(!in_flight().lock().contains(&mac));
    }
}
