//! Feature report selection is shared by all three HID transports.
use super::{DualSenseDevice, HidError};
use crate::protocol::{
    DS_FEATURE_REPORT_CALIBRATION, DS_FEATURE_REPORT_CALIBRATION_SIZE, FEATURE_REPORT_FIRMWARE_ID,
    FEATURE_REPORT_FIRMWARE_SIZE, FEATURE_REPORT_PAIRING_ID, FEATURE_REPORT_PAIRING_SIZE,
    FirmwareInfo, ImuCalibration, Transport, ds4, parse_calibration_report,
    parse_firmware_feature_20, parse_pairing_mac,
};

impl DualSenseDevice {
    /// In DualSense USB order so the virtual controller can forward it directly.
    pub fn raw_calibration_05(&self) -> Option<[u8; DS_FEATURE_REPORT_CALIBRATION_SIZE]> {
        self.raw_calibration_05.get()
    }

    /// Reading calibration also requests full Bluetooth reports on both controller families.
    pub fn read_feature_calibration(&self) -> Result<Option<ImuCalibration>, HidError> {
        let info = self.info();
        let raw = if info.is_ds4() {
            let (id, len) = match info.transport {
                Transport::Usb => (ds4::USB_CALIBRATION, 37),
                Transport::Bluetooth => (ds4::BT_CALIBRATION, 41),
            };
            ds4::calibration_05(&self.get_feature(id, len)?, info.transport)
        } else {
            let buf = self.get_feature(
                DS_FEATURE_REPORT_CALIBRATION,
                DS_FEATURE_REPORT_CALIBRATION_SIZE,
            )?;
            buf.get(..DS_FEATURE_REPORT_CALIBRATION_SIZE)
                .map(|b| b.try_into().unwrap())
        };
        let Some(raw) = raw else { return Ok(None) };
        let cal = parse_calibration_report(&raw).ok();
        if cal.is_some() {
            self.raw_calibration_05.set(Some(raw));
        }
        Ok(cal)
    }

    pub fn read_feature_pairing_mac(&self) -> Option<[u8; 6]> {
        let info = self.info();
        let (id, len) = match (info.is_ds4(), info.transport) {
            (true, Transport::Bluetooth) => return info.mac_address,
            (true, Transport::Usb) => (ds4::PAIRING, 16),
            (false, _) => (FEATURE_REPORT_PAIRING_ID, FEATURE_REPORT_PAIRING_SIZE),
        };
        parse_pairing_mac(&self.get_feature(id, len).ok()?, id)
    }

    pub fn read_feature_firmware_info(&self) -> Option<FirmwareInfo> {
        if self.info().is_ds4() {
            return ds4::firmware(&self.get_feature(ds4::FIRMWARE, 49).ok()?);
        }
        let buf = self
            .get_feature(FEATURE_REPORT_FIRMWARE_ID, FEATURE_REPORT_FIRMWARE_SIZE)
            .ok()?;
        parse_firmware_feature_20(&buf)
    }
}

#[cfg(test)]
#[test]
#[ignore = "requires a connected physical DualShock 4 over USB"]
fn live_ds4_usb() {
    use super::{ReadOutcome, enumerate_dualsense_devices};
    let info = enumerate_dualsense_devices()
        .unwrap()
        .into_iter()
        .find(|d| d.is_ds4() && d.transport == Transport::Usb)
        .expect("physical DS4 USB controller");
    let mut device = DualSenseDevice::open(info).unwrap();
    let cal = device
        .read_feature_calibration()
        .unwrap()
        .expect("calibration");
    assert!(device.read_feature_pairing_mac().is_some());
    let fw = device.read_feature_firmware_info().expect("firmware");
    assert_ne!(fw.main_fw_version, 0);
    let mut parser = ds4::InputParser::default();
    let mut last = None;
    let mut advanced = false;
    for _ in 0..128 {
        let ReadOutcome::Report(bytes) = device.read_report(500).unwrap() else {
            panic!("expected DS4 USB input");
        };
        let raw = parser.parse(bytes, Transport::Usb).unwrap();
        advanced |= last.is_some_and(|ts| ts != raw.sensor_timestamp);
        last = Some(raw.sensor_timestamp);
        assert!(raw.battery_percent <= 100);
    }
    assert!(cal.accel.iter().all(|a| a.sens_denom != 0));
    assert!(advanced);
    // No effect flags set. Exercise the write path without changing motors or LEDs.
    ds4::encode_output(&Default::default(), Transport::Usb, device.write_buf_mut()).unwrap();
    device.write_report(100).unwrap();
}
