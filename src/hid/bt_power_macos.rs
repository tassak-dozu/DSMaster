//! Bluetooth power-off (ACL disconnect) on macOS via `IOBluetooth.framework`.
//!
//! Dynamically loads `IOBluetooth.framework`, looks up `IOBluetoothDevice` by its
//! hyphen-separated address (`aa-bb-cc-dd-ee-ff`), and calls `-closeConnection` on a
//! detached worker thread so callers on the UI or session threads never block.

use std::collections::HashSet;
use std::ffi::{CString, c_char, c_void};
use std::sync::OnceLock;
use std::thread;

use parking_lot::Mutex;
use tracing::{debug, info, warn};

use super::mac::format_mac;

#[link(name = "objc")]
unsafe extern "C" {
    fn objc_getClass(name: *const c_char) -> *mut c_void;
    fn sel_registerName(name: *const c_char) -> *mut c_void;
    fn objc_msgSend();
    fn objc_autoreleasePoolPush() -> *mut c_void;
    fn objc_autoreleasePoolPop(pool: *mut c_void);
}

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

fn format_iobluetooth_address(mac: [u8; 6]) -> String {
    format!(
        "{:02x}-{:02x}-{:02x}-{:02x}-{:02x}-{:02x}",
        mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]
    )
}

pub fn disconnect_bluetooth_device(mac: [u8; 6]) -> Result<(), String> {
    disconnect_inner(mac, true)
}

pub fn disconnect_bluetooth_device_quiet(mac: [u8; 6]) -> Result<(), String> {
    disconnect_inner(mac, false)
}

fn disconnect_inner(mac: [u8; 6], warn_on_failure: bool) -> Result<(), String> {
    if mac == [0; 6] {
        return Err("the controller's Bluetooth address is unknown".to_owned());
    }
    let mac_str = format_mac(mac);
    if !in_flight().lock().insert(mac) {
        debug!(mac = %mac_str, "Bluetooth disconnect already in progress");
        return Ok(());
    }
    let guard = InFlightGuard(mac);
    let bt_addr = format_iobluetooth_address(mac);

    thread::Builder::new()
        .name("ds-bt-disconnect".to_owned())
        .spawn(move || {
            let _guard = guard;
            match close_iobluetooth_connection(&bt_addr) {
                Ok(()) => info!(mac = %mac_str, "Disconnected Bluetooth controller via IOBluetooth"),
                Err(detail) => {
                    if warn_on_failure {
                        warn!(mac = %mac_str, detail = %detail, "IOBluetooth did not disconnect the controller");
                    } else {
                        debug!(mac = %mac_str, detail = %detail, "IOBluetooth did not disconnect the controller");
                    }
                }
            }
        })
        .map(|_| ())
        .map_err(|e| format!("could not start the disconnect ({e})"))
}

fn close_iobluetooth_connection(addr: &str) -> Result<(), String> {
    static LOADED: OnceLock<bool> = OnceLock::new();
    let ok = *LOADED.get_or_init(|| {
        let path = c"/System/Library/Frameworks/IOBluetooth.framework/IOBluetooth";
        let handle = unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_LAZY) };
        !handle.is_null()
    });
    if !ok {
        return Err("IOBluetooth.framework could not be loaded".to_owned());
    }

    let c_addr = CString::new(addr).map_err(|_| "invalid Bluetooth address".to_owned())?;

    unsafe {
        let pool = objc_autoreleasePoolPush();
        let res = (|| -> Result<(), String> {
            let ns_string_cls = objc_getClass(c"NSString".as_ptr());
            let bt_dev_cls = objc_getClass(c"IOBluetoothDevice".as_ptr());
            if ns_string_cls.is_null() || bt_dev_cls.is_null() {
                return Err("IOBluetoothDevice class unavailable".to_owned());
            }

            let sel_utf8 = sel_registerName(c"stringWithUTF8String:".as_ptr());
            let msg_str: unsafe extern "C" fn(*mut c_void, *mut c_void, *const c_char) -> *mut c_void =
                std::mem::transmute(objc_msgSend as *const ());
            let ns_addr = msg_str(ns_string_cls, sel_utf8, c_addr.as_ptr());
            if ns_addr.is_null() {
                return Err("failed to allocate NSString".to_owned());
            }

            let sel_with_addr = sel_registerName(c"deviceWithAddressString:".as_ptr());
            let msg_dev: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> *mut c_void =
                std::mem::transmute(objc_msgSend as *const ());
            let dev = msg_dev(bt_dev_cls, sel_with_addr, ns_addr);
            if dev.is_null() {
                return Err("controller is not paired in IOBluetooth".to_owned());
            }

            let sel_is_connected = sel_registerName(c"isConnected".as_ptr());
            let msg_bool: unsafe extern "C" fn(*mut c_void, *mut c_void) -> i8 =
                std::mem::transmute(objc_msgSend as *const ());
            if msg_bool(dev, sel_is_connected) == 0 {
                return Err("controller is not connected over Bluetooth".to_owned());
            }

            let sel_close = sel_registerName(c"closeConnection".as_ptr());
            let msg_ioret: unsafe extern "C" fn(*mut c_void, *mut c_void) -> i32 =
                std::mem::transmute(objc_msgSend as *const ());
            let rc = msg_ioret(dev, sel_close);
            if rc == 0 {
                Ok(())
            } else {
                Err(format!("closeConnection returned 0x{:08X}", rc as u32))
            }
        })();
        objc_autoreleasePoolPop(pool);
        res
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

    #[test]
    fn iobluetooth_address_uses_lowercase_hyphens() {
        assert_eq!(
            format_iobluetooth_address([0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF]),
            "aa-bb-cc-dd-ee-ff"
        );
    }

    #[test]
    fn concurrent_requests_are_deduplicated() {
        let mac = [0x02, 0xD5, 0x7E, 0x57, 0xEE, 0x01];
        in_flight().lock().insert(mac);
        assert!(disconnect_bluetooth_device_quiet(mac).is_ok());
        drop(InFlightGuard(mac));
        assert!(!in_flight().lock().contains(&mac));
    }
}
