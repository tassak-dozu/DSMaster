//! macOS DualSense enumeration via IOKit HID (`IOHIDManager`).

use std::ffi::c_void;

use super::{DeviceInfo, is_excluded_virtual_identifier, parse_mac_str};
use crate::hid::HidError;
use crate::hid::macos_sys::{
    CFSetGetCount, CFSetGetValues, CfRef, IOHIDDeviceRef, IOHIDManagerClose,
    IOHIDManagerCopyDevices, IOHIDManagerCreate, IOHIDManagerOpen,
    IOHIDManagerSetDeviceMatchingMultiple, create_hid_device_by_entry_id, device_entry_id,
    device_prop_bytes, device_prop_i64, device_prop_string, dualsense_matching_array,
    format_entry_path, kCFAllocatorDefault, kIOHIDOptionsTypeNone, kIOReturnSuccess,
    parse_entry_path,
};
use crate::hid::report_descriptor::{ReportDescriptorSummary, ReportKind};
use super::SUPPORTED_PIDS;
use crate::protocol::{DUALSENSE_EDGE_PID, SONY_VID, Transport};

const USAGE_PAGE_GENERIC_DESKTOP: i64 = 0x01;
const USAGE_GAMEPAD: i64 = 0x05;

fn classify_transport(raw: Option<&str>) -> Transport {
    match raw {
        Some(s) if s.to_ascii_lowercase().contains("bluetooth") => Transport::Bluetooth,
        _ => Transport::Usb,
    }
}

pub(crate) unsafe fn device_info_from_hid(dev: IOHIDDeviceRef) -> Option<DeviceInfo> {
    let vid = unsafe { device_prop_i64(dev, "VendorID") }? as u16;
    let pid = unsafe { device_prop_i64(dev, "ProductID") }? as u16;
    if vid != SONY_VID || !SUPPORTED_PIDS.contains(&pid) {
        return None;
    }

    let entry_id = unsafe { device_entry_id(dev) }?;
    let device_path = format_entry_path(entry_id);

    let serial = unsafe { device_prop_string(dev, "SerialNumber") }.unwrap_or_default();
    let addr = unsafe { device_prop_string(dev, "DeviceAddress") }.unwrap_or_default();
    if is_excluded_virtual_identifier(&serial)
        || is_excluded_virtual_identifier(&addr)
        || is_excluded_virtual_identifier(&device_path)
    {
        return None;
    }

    let desc_summary = unsafe { device_prop_bytes(dev, "ReportDescriptor") }
        .and_then(|bytes| ReportDescriptorSummary::parse(&bytes).ok());
    let is_gamepad = match &desc_summary {
        Some(summary) => summary.is_gamepad(),
        None => unsafe {
            device_prop_i64(dev, "PrimaryUsagePage") == Some(USAGE_PAGE_GENERIC_DESKTOP)
                && device_prop_i64(dev, "PrimaryUsage") == Some(USAGE_GAMEPAD)
        },
    };
    if !is_gamepad {
        return None;
    }

    let transport_str = unsafe { device_prop_string(dev, "Transport") };
    let transport = classify_transport(transport_str.as_deref());
    let mac_address = parse_mac_str(&serial).or_else(|| parse_mac_str(&addr));

    let (def_in, def_out, def_feat) = match transport {
        Transport::Usb if crate::protocol::constants::is_ds4(pid) => (64, 32, 64),
        Transport::Bluetooth if crate::protocol::constants::is_ds4(pid) => (78, 78, 64),
        Transport::Usb => (64usize, 48usize, 64usize),
        Transport::Bluetooth => (78usize, 547usize, 64usize),
    };

    let prop_len = |key: &str| {
        unsafe { device_prop_i64(dev, key) }
            .and_then(|v| usize::try_from(v).ok())
            .filter(|&v| v > 0)
    };

    let input_report_len = desc_summary
        .as_ref()
        .map(|s| s.max_report_byte_len(ReportKind::Input))
        .filter(|&n| n > 0)
        .or_else(|| prop_len("MaxInputReportSize"))
        .unwrap_or(def_in);
    let output_report_len = desc_summary
        .as_ref()
        .map(|s| s.max_report_byte_len(ReportKind::Output))
        .filter(|&n| n > 0)
        .or_else(|| prop_len("MaxOutputReportSize"))
        .unwrap_or(def_out);
    let feature_report_len = desc_summary
        .as_ref()
        .map(|s| s.max_report_byte_len(ReportKind::Feature))
        .filter(|&n| n > 0)
        .or_else(|| prop_len("MaxFeatureReportSize"))
        .unwrap_or(def_feat);

    Some(DeviceInfo {
        instance_id: device_path.clone(),
        device_path,
        product_id: pid,
        is_edge: pid == DUALSENSE_EDGE_PID,
        transport,
        mac_address,
        input_report_len,
        output_report_len,
        feature_report_len,
    })
}

pub fn enumerate_dualsense_devices() -> Result<Vec<DeviceInfo>, HidError> {
    let mgr_raw = unsafe { IOHIDManagerCreate(kCFAllocatorDefault, kIOHIDOptionsTypeNone) };
    let Some(mgr) = (unsafe { CfRef::from_owned(mgr_raw.cast_const()) }) else {
        return Err(HidError::Os("IOHIDManagerCreate", 1));
    };
    if let Some(matching) = dualsense_matching_array() {
        unsafe { IOHIDManagerSetDeviceMatchingMultiple(mgr.as_mut_ptr(), matching.as_ptr()) };
    }
    let rc = unsafe { IOHIDManagerOpen(mgr.as_mut_ptr(), kIOHIDOptionsTypeNone) };
    if rc != kIOReturnSuccess {
        return Err(HidError::Os("IOHIDManagerOpen", rc as u32));
    }

    let mut out = Vec::new();
    let set_raw = unsafe { IOHIDManagerCopyDevices(mgr.as_mut_ptr()) };
    if let Some(set) = unsafe { CfRef::from_owned(set_raw) } {
        let count = unsafe { CFSetGetCount(set.as_ptr()) };
        if count > 0 {
            let mut ptrs: Vec<*const c_void> = vec![std::ptr::null(); count as usize];
            unsafe { CFSetGetValues(set.as_ptr(), ptrs.as_mut_ptr()) };
            for ptr in ptrs {
                if !ptr.is_null() {
                    if let Some(info) = unsafe { device_info_from_hid(ptr.cast_mut()) } {
                        out.push(info);
                    }
                }
            }
        }
    }
    unsafe { IOHIDManagerClose(mgr.as_mut_ptr(), kIOHIDOptionsTypeNone) };
    Ok(out)
}

pub fn inspect_hid_path(path: &str) -> Option<DeviceInfo> {
    if is_excluded_virtual_identifier(path) {
        return None;
    }
    let entry_id = parse_entry_path(path)?;
    let dev = create_hid_device_by_entry_id(entry_id)?;
    unsafe { device_info_from_hid(dev.as_mut_ptr()) }
}

pub fn is_virtual_dualsense_instance(instance_id: &str) -> bool {
    is_excluded_virtual_identifier(instance_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transport_classification_handles_usb_and_bluetooth() {
        assert_eq!(classify_transport(Some("USB")), Transport::Usb);
        assert_eq!(classify_transport(Some("Bluetooth")), Transport::Bluetooth);
        assert_eq!(
            classify_transport(Some("BluetoothLowEnergy")),
            Transport::Bluetooth
        );
        assert_eq!(classify_transport(None), Transport::Usb);
    }

    #[test]
    fn virtual_identifiers_are_detected() {
        assert!(is_virtual_dualsense_instance("DSMASTER-VDS-01"));
        assert!(!is_virtual_dualsense_instance("iokit:0x00000001000004a2"));
    }
}
