#[cfg_attr(target_os = "linux", path = "bt_power_linux.rs")]
pub mod bt_power;
#[cfg_attr(target_os = "linux", path = "device_linux.rs")]
pub mod device;
pub mod enumerate;
#[cfg_attr(target_os = "linux", path = "hotplug_linux.rs")]
pub mod hotplug;
#[cfg(target_os = "linux")]
pub(crate) mod linux_sys;
#[cfg(all(test, target_os = "linux"))]
mod live_uhid_tests;
pub mod mac;
#[cfg(target_os = "linux")]
pub(crate) mod report_descriptor;

use thiserror::Error;

pub use bt_power::{disconnect_bluetooth_device, disconnect_bluetooth_device_quiet};
pub use device::{CancelHandle, DualSenseDevice, DualSenseWriteHandle, ReadOutcome};
pub use enumerate::{DeviceInfo, enumerate_dualsense_devices, inspect_hid_path};
pub use hotplug::{HotPlugEvent, HotPlugMonitor};
pub use mac::{bth_addr_to_mac, mac_to_bth_addr};

#[derive(Debug, Error)]
pub enum HidError {
    #[cfg_attr(not(windows), allow(dead_code))]
    #[error("Win32 API {0} failed with HRESULT/code 0x{1:08X}")]
    Win32(&'static str, u32),
    #[error("OS error in {0}: code {1}")]
    Os(&'static str, u32),
    #[cfg_attr(not(windows), allow(dead_code))]
    #[error("CfgMgr32 {0} failed with CONFIGRET 0x{1:08X}")]
    ConfigManager(&'static str, u32),
    #[error("HID report size out of bounds (input={input}, output={output})")]
    ReportSizeOutOfBounds { input: usize, output: usize },
}
