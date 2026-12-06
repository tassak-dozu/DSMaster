use std::ffi::c_void;

use tracing::{debug, info, warn};
use windows::Win32::Devices::Bluetooth::{
    BLUETOOTH_FIND_RADIO_PARAMS, BluetoothFindFirstRadio, BluetoothFindNextRadio,
    BluetoothFindRadioClose,
};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::IO::DeviceIoControl;

use super::mac::{format_mac, mac_to_bth_addr};

/// `CTL_CODE(FILE_DEVICE_BLUETOOTH, 0x003, METHOD_BUFFERED, FILE_ANY_ACCESS)`
const IOCTL_BTH_DISCONNECT_DEVICE: u32 = 0x0041_000C;

/// Disconnects a Bluetooth device by its 6-byte MAC address via `IOCTL_BTH_DISCONNECT_DEVICE`
/// on every local Windows Bluetooth radio.
///
/// Dropping the ACL link causes a DualSense / DualSense Edge controller to power itself off
/// immediately to conserve battery (or switch cleanly to wired mode when plugged into USB).
pub fn disconnect_bluetooth_device(mac: [u8; 6]) -> Result<(), String> {
    disconnect_bluetooth_device_inner(mac, true)
}

/// Best-effort Bluetooth disconnect that logs at `debug` level instead of `warn` when the
/// device is already disconnected or no local Bluetooth radio accepts the disconnect.
pub fn disconnect_bluetooth_device_quiet(mac: [u8; 6]) -> Result<(), String> {
    disconnect_bluetooth_device_inner(mac, false)
}

fn disconnect_bluetooth_device_inner(mac: [u8; 6], warn_on_failure: bool) -> Result<(), String> {
    if mac == [0; 6] {
        return Err("Bluetooth MAC address unavailable".to_owned());
    }
    let mut bth_addr = mac_to_bth_addr(mac);
    let params = BLUETOOTH_FIND_RADIO_PARAMS {
        dwSize: std::mem::size_of::<BLUETOOTH_FIND_RADIO_PARAMS>() as u32,
    };

    let mut radio = HANDLE::default();
    let find_handle = unsafe { BluetoothFindFirstRadio(&params, &mut radio) }
        .map_err(|e| format!("No Bluetooth radio found: {e}"))?;

    let mut disconnected = false;
    loop {
        if !radio.is_invalid() {
            let mut bytes_returned: u32 = 0;
            let ok = unsafe {
                DeviceIoControl(
                    radio,
                    IOCTL_BTH_DISCONNECT_DEVICE,
                    Some((&mut bth_addr as *mut u64).cast::<c_void>()),
                    std::mem::size_of::<u64>() as u32,
                    None,
                    0,
                    Some(&mut bytes_returned),
                    None,
                )
            };
            unsafe {
                let _ = CloseHandle(radio);
            }
            if ok.is_ok() {
                disconnected = true;
                info!(
                    mac = format_mac(mac),
                    "Disconnected Bluetooth controller via IOCTL_BTH_DISCONNECT_DEVICE"
                );
                break;
            }
        }

        radio = HANDLE::default();
        if unsafe { BluetoothFindNextRadio(find_handle, &mut radio) }.is_err() {
            break;
        }
    }

    unsafe {
        let _ = BluetoothFindRadioClose(find_handle);
    }

    if disconnected {
        Ok(())
    } else {
        let mac_str = format_mac(mac);
        if warn_on_failure {
            warn!(
                mac = %mac_str,
                "IOCTL_BTH_DISCONNECT_DEVICE did not succeed on any local Bluetooth radio"
            );
        } else {
            debug!(
                mac = %mac_str,
                "IOCTL_BTH_DISCONNECT_DEVICE did not succeed on any local Bluetooth radio"
            );
        }
        Err("Failed to disconnect Bluetooth device".to_owned())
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
}
