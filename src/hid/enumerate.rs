use std::collections::HashSet;
use std::sync::OnceLock;

use parking_lot::Mutex;

use crate::protocol::Transport;
use crate::protocol::constants::{SUPPORTED_PIDS, is_ds4};

// OS device enumeration (SetupAPI/CfgMgr32 on Windows, sysfs + hidraw on Linux, IOKit on macOS).
#[cfg_attr(windows, path = "enumerate/sys_windows.rs")]
#[cfg_attr(target_os = "linux", path = "enumerate/sys_linux.rs")]
#[cfg_attr(target_os = "macos", path = "enumerate/sys_macos.rs")]
pub(crate) mod sys;
pub use self::sys::{enumerate_dualsense_devices, inspect_hid_path};
#[cfg_attr(target_os = "macos", allow(unused_imports))]
pub use self::sys::is_virtual_dualsense_instance;
#[cfg(windows)]
pub(crate) use self::sys::{to_wide_null, wide_to_string};

static VIRTUAL_SERIAL_REGISTRY: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();

fn virtual_registry() -> &'static Mutex<HashSet<String>> {
    VIRTUAL_SERIAL_REGISTRY.get_or_init(|| Mutex::new(HashSet::new()))
}

/// Registers an active virtual DualSense serial number or PnP instance ID so DSMaster
/// will never open it as a physical controller or add it to HidHide's cloak blacklist.
#[allow(dead_code)]
pub fn register_virtual_serial(serial: &str) {
    let norm = serial.trim().to_ascii_lowercase();
    if norm.is_empty() {
        return;
    }
    virtual_registry().lock().insert(norm);
}

/// Unregisters a previously registered virtual DualSense serial number or instance ID.
#[allow(dead_code)]
pub fn unregister_virtual_serial(serial: &str) {
    let norm = serial.trim().to_ascii_lowercase();
    if norm.is_empty() {
        return;
    }
    virtual_registry().lock().remove(&norm);
}

/// Returns `true` if `s` matches or contains any dynamically registered virtual DualSense
/// serial number or instance ID (case-insensitive).
pub fn is_registered_virtual_serial(s: &str) -> bool {
    if s.is_empty() {
        return false;
    }
    let norm = s.to_ascii_lowercase();
    let guard = virtual_registry().lock();
    guard.iter().any(|entry| norm.contains(entry.as_str()))
}

/// Returns `true` if a HID path, serial string, or PnP instance/ancestor ID carries a known
/// virtual DualSense marker (`DSMASTER-VDS`, `USBIP` / `USBIP2`, `VHF\`, or `ROOT\USB\`).
pub fn is_virtual_dualsense_str(s: &str) -> bool {
    if s.is_empty() {
        return false;
    }
    let lower = s.to_ascii_lowercase();
    lower.contains("dsmaster-vds")
        || lower.contains("dsmaster_vds")
        || lower.contains("vigem")
        || lower.contains("usbip")
        || lower.contains("usbip2")
        || lower.contains("vhf\\")
        || lower.contains("vhf#")
        || lower.starts_with("root\\usb\\")
}

/// Returns `true` if `s` matches either a static virtual DualSense marker or a dynamically
/// registered virtual DualSense serial/instance identifier.
pub fn is_excluded_virtual_identifier(s: &str) -> bool {
    is_virtual_dualsense_str(s) || is_registered_virtual_serial(s)
}

#[derive(Debug, Clone)]
pub struct DeviceInfo {
    pub device_path: String,
    pub instance_id: String,
    pub product_id: u16,
    pub is_edge: bool,
    pub transport: Transport,
    pub mac_address: Option<[u8; 6]>,
    pub input_report_len: usize,
    pub output_report_len: usize,
    pub feature_report_len: usize,
}

impl DeviceInfo {
    pub fn is_ds4(&self) -> bool {
        is_ds4(self.product_id)
    }
}

/// Parses a 6-byte MSB-first MAC address from either 12 raw hex digits (`a1b2c3d4e5f6`)
/// or 6 byte pairs consistently separated by `:` or `-` (`a1:b2:c3:d4:e5:f6`, `A1-B2-C3-D4-E5-F6`).
/// Returns `None` for malformed strings or all-zero MACs.
pub fn parse_mac_str(s: &str) -> Option<[u8; 6]> {
    let trimmed = s.trim();
    let mut mac = [0u8; 6];
    if trimmed.len() == 12 {
        if !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        for i in 0..6 {
            mac[i] = u8::from_str_radix(&trimmed[i * 2..i * 2 + 2], 16).ok()?;
        }
    } else if trimmed.len() == 17 {
        let sep = trimmed.as_bytes()[2];
        if sep != b':' && sep != b'-' {
            return None;
        }
        let parts: Vec<&str> = trimmed.split(sep as char).collect();
        if parts.len() != 6 {
            return None;
        }
        for (i, part) in parts.iter().enumerate() {
            if part.len() != 2 || !part.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            mac[i] = u8::from_str_radix(part, 16).ok()?;
        }
    } else {
        return None;
    }

    if mac == [0; 6] {
        None
    } else {
        Some(mac)
    }
}

/// Extracts a 6-byte MSB-first Bluetooth MAC address from a Windows Bluetooth PnP ID or path
/// (e.g. `BTHENUM\{...}\8&123456&0&A1B2C3D4E5F6_C00000000` or `BTHENUM\DEV_E8473A3F843C\...`).
#[cfg_attr(not(windows), allow(dead_code))]
pub fn parse_bt_mac_from_pnp_id(id: &str) -> Option<[u8; 6]> {
    if id.is_empty() {
        return None;
    }

    // Check for `DEV_<12 hex>` segment (case-insensitive) after `\` or `#`.
    for seg in id.split(['\\', '#']) {
        if seg.len() >= 16 && seg[..4].eq_ignore_ascii_case("dev_") {
            let candidate = &seg[4..16];
            if seg.len() == 16 || matches!(seg.as_bytes()[16], b'_' | b'&' | b'\\' | b'#') {
                if let Some(mac) = parse_mac_str(candidate) {
                    return Some(mac);
                }
            }
        }
    }

    // Check the final instance segment (after the last `\`, or `#`-delimited segments for device paths).
    let last_seg = id.rsplit('\\').next()?;
    let last_token = last_seg.rsplit('&').next()?;
    let raw_mac = last_token.split('_').next()?;
    if raw_mac.len() == 12 {
        return parse_mac_str(raw_mac);
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    use super::sys::is_bluetooth_pnp_id;

    #[cfg(windows)]
    #[test]
    #[ignore = "temporarily creates a virtual DS4 via ViGEmBus"]
    fn live_ds4_vigem_is_excluded() {
        use crate::emu::vigem::{VigemClient, ds4::DualShock4Target};
        let physical = || {
            enumerate_dualsense_devices().unwrap().into_iter()
                .filter(DeviceInfo::is_ds4)
                .map(|d| d.device_path)
                .collect::<HashSet<_>>()
        };
        let before = physical();
        let bus = VigemClient::connect().unwrap();
        let _target = DualShock4Target::new(&bus).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(500));
        assert!(physical() == before, "ViGEm DS4 was enumerated as physical");
    }

    #[test]
    #[cfg(windows)]
    fn physical_dualsense_identifiers_are_accepted() {
        let physical_usb = r"USB\VID_054C&PID_0CE6\8&11403F6E&7&0000";
        let physical_hid = r"HID\VID_054C&PID_0CE6&MI_03\8&11403F6E&7&0000";
        let physical_bt = r"BTHENUM\{00001124-0000-1000-8000-00805F9B34FB}_VID&0002054C_PID&0CE6\8&123456&0&A1B2C3D4E5F6_C00000000";
        let physical_bt_edge_hid = r"HID\{00001124-0000-1000-8000-00805F9B34FB}_VID&0002054C_PID&0DF2\5&255951E&0&0000";
        let physical_mac_serial = "a1:b2:c3:d4:e5:f6";

        assert!(!is_virtual_dualsense_str(physical_usb));
        assert!(!is_virtual_dualsense_str(physical_hid));
        assert!(!is_virtual_dualsense_str(physical_bt));
        assert!(!is_virtual_dualsense_str(physical_bt_edge_hid));
        assert!(!is_virtual_dualsense_str(physical_mac_serial));

        assert!(!is_virtual_dualsense_instance(physical_usb));
        assert!(!is_virtual_dualsense_instance(physical_bt));
        assert!(!is_virtual_dualsense_instance(physical_bt_edge_hid));
        assert!(is_bluetooth_pnp_id(physical_bt));
        assert!(is_bluetooth_pnp_id(physical_bt_edge_hid));
        assert!(!is_bluetooth_pnp_id(physical_usb));
    }

    #[test]
    #[cfg(windows)]
    fn static_virtual_dualsense_identifiers_are_rejected() {
        let cases = [
            "DSMASTER-VDS-01",
            "dsmaster-vds-99",
            r"USB\VID_054C&PID_0CE6\DSMASTER-VDS-01",
            r"USBIP\VID_054C&PID_0CE6\0001",
            r"ROOT\USBIP_WIN2\0000",
            r"ROOT\USB\0002",
            r"USBIP2_UDE\VID_054C&PID_0CE6\0001",
            r"VHF\VID_054C&PID_0CE6\0001",
            r"\\?\hid#vhf#vid_054c&pid_0ce6#0001#{4d1e55b2-f16f-11cf-88cb-001111000030}",
        ];
        for id in cases {
            assert!(
                is_virtual_dualsense_str(id),
                "expected virtual identifier to be rejected: {id}"
            );
            assert!(is_virtual_dualsense_instance(id));
        }
        assert!(
            inspect_hid_path(
                r"\\?\hid#vid_054c&pid_0ce6#dsmaster-vds-01#{4d1e55b2-f16f-11cf-88cb-001111000030}"
            )
            .is_none()
        );
    }

    #[test]
    fn dynamic_virtual_serial_registry_round_trip() {
        let serial = "ENUM-TEST-VIRTUAL-SERIAL-77";
        let instance = r"USB\VID_054C&PID_0CE6\ENUM-TEST-VIRTUAL-SERIAL-77";

        assert!(!is_registered_virtual_serial(serial));
        assert!(!is_excluded_virtual_identifier(instance));

        register_virtual_serial(serial);
        assert!(is_registered_virtual_serial(serial));
        assert!(is_registered_virtual_serial("enum-test-virtual-serial-77"));
        assert!(is_excluded_virtual_identifier(instance));
        assert!(is_virtual_dualsense_instance(instance));

        // Empty/whitespace registration must never match anything.
        register_virtual_serial("   ");
        assert!(!is_registered_virtual_serial(
            r"USB\VID_054C&PID_0CE6\PHYSICAL_UNRELATED"
        ));

        unregister_virtual_serial(serial);
        assert!(!is_registered_virtual_serial(serial));
        assert!(!is_excluded_virtual_identifier(instance));
    }

    #[test]
    fn parse_mac_str_handles_common_formats_and_rejects_invalid() {
        let expected = [0xA1, 0xB2, 0xC3, 0xD4, 0xE5, 0xF6];
        assert_eq!(parse_mac_str("a1:b2:c3:d4:e5:f6"), Some(expected));
        assert_eq!(parse_mac_str("A1-B2-C3-D4-E5-F6"), Some(expected));
        assert_eq!(parse_mac_str("  a1b2c3d4e5f6  "), Some(expected));
        assert_eq!(parse_mac_str("00:00:00:00:00:00"), None);
        assert_eq!(parse_mac_str("000000000000"), None);
        assert_eq!(parse_mac_str("a1:b2-c3:d4:e5:f6"), None);
        assert_eq!(parse_mac_str("not-a-mac"), None);
        assert_eq!(parse_mac_str("DSMASTER-VDS-01"), None);
    }

    #[test]
    fn parse_bt_mac_from_pnp_id_extracts_bthenum_macs_and_ignores_non_macs() {
        assert_eq!(
            parse_bt_mac_from_pnp_id(
                r"BTHENUM\{00001124-0000-1000-8000-00805F9B34FB}_VID&0002054C_PID&0CE6\8&123456&0&A1B2C3D4E5F6_C00000000"
            ),
            Some([0xA1, 0xB2, 0xC3, 0xD4, 0xE5, 0xF6])
        );
        assert_eq!(
            parse_bt_mac_from_pnp_id(r"BTHENUM\DEV_E8473A3F843C\8&123456&0&BluetoothDevice_E8473A3F843C"),
            Some([0xE8, 0x47, 0x3A, 0x3F, 0x84, 0x3C])
        );
        assert_eq!(
            parse_bt_mac_from_pnp_id(
                r"HID\{00001124-0000-1000-8000-00805F9B34FB}_VID&0002054C_PID&0DF2\5&255951E&0&0000"
            ),
            None
        );
        assert_eq!(
            parse_bt_mac_from_pnp_id(r"USB\VID_054C&PID_0CE6\8&11403F6E&7&0000"),
            None
        );
        assert_eq!(
            parse_bt_mac_from_pnp_id(
                r"BTHENUM\{00001124-0000-1000-8000-00805F9B34FB}\8&123456&0&000000000000_C00000000"
            ),
            None
        );
    }
}
