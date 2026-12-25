//! Windows HID enumeration via SetupAPI, HidD/HidP and the CfgMgr32 devnode tree.

use std::ffi::{OsString, c_void};
use std::os::windows::ffi::OsStringExt;
use std::ptr;

use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CM_DRP_SERVICE, CM_Get_DevNode_Registry_PropertyW,
    CM_Get_Device_IDW, CM_Get_Device_Interface_PropertyW, CM_Get_Parent, CM_LOCATE_DEVNODE_NORMAL,
    CM_Locate_DevNodeW, CR_SUCCESS, DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, HDEVINFO,
    SP_DEVICE_INTERFACE_DATA, SP_DEVICE_INTERFACE_DETAIL_DATA_W, SetupDiDestroyDeviceInfoList,
    SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW, SetupDiGetDeviceInterfaceDetailW,
};
use windows::Win32::Devices::HumanInterfaceDevice::{
    HIDD_ATTRIBUTES, HIDP_CAPS, HidD_FreePreparsedData, HidD_GetAttributes, HidD_GetHidGuid,
    HidD_GetPreparsedData, HidD_GetSerialNumberString, HidP_GetCaps, PHIDP_PREPARSED_DATA,
};
use windows::Win32::Devices::Properties::{DEVPKEY_Device_InstanceId, DEVPROPTYPE};
use windows::Win32::Foundation::{CloseHandle, ERROR_NO_MORE_ITEMS, HANDLE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::core::{GUID, PCWSTR};

use tracing::debug;

use super::{DeviceInfo, is_excluded_virtual_identifier, parse_bt_mac_from_pnp_id, parse_mac_str};
use crate::hid::HidError;
use super::SUPPORTED_PIDS;
use crate::protocol::{DUALSENSE_EDGE_PID, SONY_VID, Transport};

const USAGE_PAGE_GENERIC_DESKTOP: u16 = 0x01;
const USAGE_GAMEPAD: u16 = 0x05;

/// Returns `true` if `id` identifies a Bluetooth HID or Bluetooth bus devnode.
/// DSMaster's virtual DualSense is always USB, so walking past a Bluetooth bus into
/// the underlying USB host controller (e.g. a Bluetooth dongle attached via `usbip-win2`)
/// would falsely classify a physical Bluetooth controller as virtual.
pub(super) fn is_bluetooth_pnp_id(id: &str) -> bool {
    let lower = id.to_ascii_lowercase();
    lower.starts_with("bthenum\\")
        || lower.starts_with("bth\\")
        || lower.contains("{00001124-0000-1000-8000-00805f9b34fb}")
}

// ViGEm's DS4 has the same VID/PID as a retail v1. Its bus can be named
// ROOT\SYSTEM\000x, so check the ancestor's service as well as the ID.
fn is_virtual_bus(devinst: u32) -> bool {
    let mut buf = [0u16; 128];
    let mut len = std::mem::size_of_val(&buf) as u32;
    let result = unsafe {
        CM_Get_DevNode_Registry_PropertyW(
            devinst, CM_DRP_SERVICE, None, Some(buf.as_mut_ptr().cast()), &mut len, 0,
        )
    };
    if result != CR_SUCCESS {
        return false;
    }
    let service = wide_to_string(&buf).to_ascii_lowercase();
    service.ends_with("vigembus") || service == "nssvpd"
}

/// Walks up the Windows PnP devnode ancestor chain (up to 8 hops) for `instance_id` and
/// returns `true` if any parent/ancestor devnode belongs to a virtual bus (`USBIP`, `VHF`)
/// or matches a virtual DualSense serial/registry entry.
fn has_virtual_pnp_ancestor(instance_id: &str) -> bool {
    if instance_id.is_empty() || is_bluetooth_pnp_id(instance_id) {
        return false;
    }
    let id_w = to_wide_null(instance_id);
    let mut devinst = 0u32;
    let cr = unsafe {
        CM_Locate_DevNodeW(
            &mut devinst,
            PCWSTR(id_w.as_ptr()),
            CM_LOCATE_DEVNODE_NORMAL,
        )
    };
    if cr != CR_SUCCESS {
        return false;
    }

    let mut current = devinst;
    let mut buf = [0u16; 512];
    for _ in 0..8 {
        let mut parent = 0u32;
        if unsafe { CM_Get_Parent(&mut parent, current, 0) } != CR_SUCCESS || parent == 0 {
            break;
        }
        if is_virtual_bus(parent) {
            return true;
        }
        buf.fill(0);
        if unsafe { CM_Get_Device_IDW(parent, &mut buf, 0) } == CR_SUCCESS {
            let parent_id = wide_to_string(&buf);
            if parent_id.eq_ignore_ascii_case(r"HTREE\ROOT\0") || is_bluetooth_pnp_id(&parent_id) {
                break;
            }
            if is_excluded_virtual_identifier(&parent_id) {
                return true;
            }
        }
        current = parent;
    }
    false
}

/// Returns `true` if `instance_id` identifies a virtual DualSense directly (by static marker
/// or dynamic registry) or via a virtual bus ancestor in the live PnP device tree.
pub fn is_virtual_dualsense_instance(instance_id: &str) -> bool {
    if instance_id.is_empty() {
        return false;
    }
    is_excluded_virtual_identifier(instance_id) || has_virtual_pnp_ancestor(instance_id)
}

/// Attempts to resolve a Bluetooth HID device's 6-byte MSB-first MAC address from its
/// instance ID, device path, or up to 4 PnP ancestor devnodes (typically `BTHENUM\...`).
fn query_bt_pnp_mac(instance_id: &str, device_path: &str) -> Option<[u8; 6]> {
    if let Some(mac) = parse_bt_mac_from_pnp_id(instance_id) {
        return Some(mac);
    }
    if let Some(mac) = parse_bt_mac_from_pnp_id(device_path) {
        return Some(mac);
    }
    if instance_id.is_empty() {
        return None;
    }

    let id_w = to_wide_null(instance_id);
    let mut devinst = 0u32;
    let cr = unsafe {
        CM_Locate_DevNodeW(
            &mut devinst,
            PCWSTR(id_w.as_ptr()),
            CM_LOCATE_DEVNODE_NORMAL,
        )
    };
    if cr != CR_SUCCESS {
        return None;
    }

    let mut current = devinst;
    let mut buf = [0u16; 512];
    for _ in 0..4 {
        let mut parent = 0u32;
        if unsafe { CM_Get_Parent(&mut parent, current, 0) } != CR_SUCCESS || parent == 0 {
            break;
        }
        buf.fill(0);
        if unsafe { CM_Get_Device_IDW(parent, &mut buf, 0) } == CR_SUCCESS {
            let parent_id = wide_to_string(&buf);
            if parent_id.eq_ignore_ascii_case(r"HTREE\ROOT\0") {
                break;
            }
            if let Some(mac) = parse_bt_mac_from_pnp_id(&parent_id) {
                return Some(mac);
            }
        }
        current = parent;
    }
    None
}

struct DevInfoSet(HDEVINFO);
impl Drop for DevInfoSet {
    fn drop(&mut self) {
        unsafe {
            let _ = SetupDiDestroyDeviceInfoList(self.0);
        }
    }
}

struct PreparsedGuard(PHIDP_PREPARSED_DATA);
impl Drop for PreparsedGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = HidD_FreePreparsedData(self.0);
        }
    }
}

struct HandleGuard(HANDLE);
impl Drop for HandleGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

pub(crate) fn wide_to_string(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    OsString::from_wide(&buf[..len])
        .to_string_lossy()
        .into_owned()
}

pub(crate) fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn query_instance_id(path_w: &[u16]) -> String {
    let mut prop_type = DEVPROPTYPE::default();
    let mut needed = 0u32;
    let cr = unsafe {
        CM_Get_Device_Interface_PropertyW(
            PCWSTR(path_w.as_ptr()),
            &DEVPKEY_Device_InstanceId,
            &mut prop_type,
            None,
            &mut needed,
            0,
        )
    };
    if needed == 0 && cr != CR_SUCCESS {
        return String::new();
    }
    let mut buf = vec![0u8; needed as usize];
    let cr = unsafe {
        CM_Get_Device_Interface_PropertyW(
            PCWSTR(path_w.as_ptr()),
            &DEVPKEY_Device_InstanceId,
            &mut prop_type,
            Some(buf.as_mut_ptr()),
            &mut needed,
            0,
        )
    };
    if cr != CR_SUCCESS {
        return String::new();
    }
    let mut wide = Vec::with_capacity(buf.len() / 2);
    for chunk in buf.chunks_exact(2) {
        wide.push(u16::from_le_bytes([chunk[0], chunk[1]]));
    }
    wide_to_string(&wide)
}

fn query_serial_number(handle: HANDLE) -> Option<String> {
    let mut buf = [0u16; 128];
    let ok = unsafe {
        HidD_GetSerialNumberString(
            handle,
            buf.as_mut_ptr() as *mut c_void,
            (buf.len() * 2) as u32,
        )
    };
    if !ok {
        return None;
    }
    let serial = wide_to_string(&buf);
    if serial.is_empty() {
        None
    } else {
        Some(serial)
    }
}

/// Inspects a single HID interface path and returns `Some(DeviceInfo)` if it is a physical
/// DualSense gamepad (excluding DSMaster's own virtual DualSense devices).
pub fn inspect_hid_path(device_path: &str) -> Option<DeviceInfo> {
    if is_excluded_virtual_identifier(device_path) {
        debug!(path = %device_path, "Skipping virtual DualSense HID path");
        return None;
    }

    let path_w = to_wide_null(device_path);
    let handle = unsafe {
        CreateFileW(
            PCWSTR(path_w.as_ptr()),
            0, // Query-only open: succeeds even when exclusive or during PnP transitions
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
    }
    .ok()?;
    let _handle_guard = HandleGuard(handle);

    let mut attrs = HIDD_ATTRIBUTES {
        Size: size_of::<HIDD_ATTRIBUTES>() as u32,
        ..Default::default()
    };
    if !unsafe { HidD_GetAttributes(handle, &mut attrs) } {
        return None;
    }
    if attrs.VendorID != SONY_VID
        || !SUPPORTED_PIDS.contains(&attrs.ProductID)
    {
        return None;
    }

    let mut preparsed = PHIDP_PREPARSED_DATA::default();
    if !unsafe { HidD_GetPreparsedData(handle, &mut preparsed) } {
        return None;
    }
    let _preparsed_guard = PreparsedGuard(preparsed);

    let mut caps = HIDP_CAPS::default();
    if unsafe { HidP_GetCaps(preparsed, &mut caps) }.is_err() {
        return None;
    }
    if caps.UsagePage != USAGE_PAGE_GENERIC_DESKTOP || caps.Usage != USAGE_GAMEPAD {
        return None;
    }

    let serial = query_serial_number(handle);
    if let Some(ref serial_str) = serial {
        if is_excluded_virtual_identifier(serial_str) {
            debug!(
                path = %device_path,
                serial = %serial_str,
                "Skipping virtual DualSense by HID serial number"
            );
            return None;
        }
    }

    let instance_id = query_instance_id(&path_w);
    if (crate::protocol::constants::is_ds4(attrs.ProductID) && instance_id.is_empty())
        || is_virtual_dualsense_instance(&instance_id)
    {
        debug!(
            path = %device_path,
            instance_id = %instance_id,
            "Skipping virtual DualSense by PnP instance/ancestor"
        );
        return None;
    }

    let lower = device_path.to_ascii_lowercase();
    let transport =
        if caps.InputReportByteLength >= 78 || lower.contains("bth") || lower.contains("{00001124")
        {
            Transport::Bluetooth
        } else {
            Transport::Usb
        };

    let mac_address = if transport == Transport::Bluetooth {
        query_bt_pnp_mac(&instance_id, device_path)
            .or_else(|| serial.as_deref().and_then(parse_mac_str))
    } else {
        None
    };

    Some(DeviceInfo {
        device_path: device_path.to_owned(),
        instance_id,
        product_id: attrs.ProductID,
        is_edge: attrs.ProductID == DUALSENSE_EDGE_PID,
        transport,
        mac_address,
        input_report_len: caps.InputReportByteLength as usize,
        output_report_len: caps.OutputReportByteLength as usize,
        feature_report_len: caps.FeatureReportByteLength as usize,
    })
}

/// Enumerates all currently present Sony DualSense and DualSense Edge gamepad HID interfaces.
pub fn enumerate_dualsense_devices() -> Result<Vec<DeviceInfo>, HidError> {
    let hid_guid: GUID = unsafe { HidD_GetHidGuid() };
    let dev_info = unsafe {
        SetupDiGetClassDevsW(
            Some(&hid_guid),
            None,
            None,
            DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
        )
    }
    .map_err(|e| HidError::Win32("SetupDiGetClassDevsW", e.code().0 as u32))?;
    let _set_guard = DevInfoSet(dev_info);

    let mut devices = Vec::new();
    let mut index = 0u32;

    loop {
        let mut iface_data = SP_DEVICE_INTERFACE_DATA {
            cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
            ..Default::default()
        };
        if let Err(e) = unsafe {
            SetupDiEnumDeviceInterfaces(dev_info, None, &hid_guid, index, &mut iface_data)
        } {
            if e.code().0 as u32 == (0x80070000 | ERROR_NO_MORE_ITEMS.0) {
                break;
            }
            break;
        }
        index += 1;

        let mut required_size = 0u32;
        let _ = unsafe {
            SetupDiGetDeviceInterfaceDetailW(
                dev_info,
                &iface_data,
                None,
                0,
                Some(&mut required_size),
                None,
            )
        };
        if required_size < size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32 {
            continue;
        }

        let mut detail_buf = vec![0u8; required_size as usize];
        let detail_ptr = detail_buf.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
        unsafe {
            ptr::write(
                ptr::addr_of_mut!((*detail_ptr).cbSize),
                size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32,
            );
        }

        if unsafe {
            SetupDiGetDeviceInterfaceDetailW(
                dev_info,
                &iface_data,
                Some(detail_ptr),
                required_size,
                None,
                None,
            )
        }
        .is_err()
        {
            continue;
        }

        let str_offset = 4usize; // cbSize is u32 (4 bytes), followed by UTF-16 DevicePath
        let u16_slice = unsafe {
            let ptr = detail_buf.as_ptr().add(str_offset) as *const u16;
            let len = (detail_buf.len() - str_offset) / 2;
            std::slice::from_raw_parts(ptr, len)
        };
        let path = wide_to_string(u16_slice);
        if let Some(info) = inspect_hid_path(&path) {
            devices.push(info);
        }
    }

    Ok(devices)
}
