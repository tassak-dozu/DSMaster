//! Physical DualShock 4 reports. Normalize to the same units as DualSense at the HID boundary.
use super::constants::{PS_INPUT_CRC32_SEED, PS_OUTPUT_CRC32_SEED, check_crc, crc32_with_seed};
use super::input::parse_touch_point;
use super::{
    BatteryStatus, DPad, DualSenseButtons, FirmwareInfo, OutputState, ProtocolError, RawInputState,
    Transport,
};

pub const USB_CALIBRATION: u8 = 0x02;
pub const BT_CALIBRATION: u8 = 0x05;
pub const PAIRING: u8 = 0x12;
pub const FIRMWARE: u8 = 0xa3;

/// Convert the DS4 references to USB DualSense order for both the IMU and virtual controller.
pub fn calibration_05(buf: &[u8], transport: Transport) -> Option<[u8; 41]> {
    let mut out = [0; 41];
    match transport {
        Transport::Usb if buf.len() >= 37 && buf[0] == USB_CALIBRATION => {
            out[1..35].copy_from_slice(&buf[1..35]);
        }
        Transport::Bluetooth if buf.len() >= 41 && buf[0] == BT_CALIBRATION => {
            check_crc(&buf[..41], 0xa3).ok()?;
            out[1..35].copy_from_slice(&buf[1..35]);
            // BT groups positive references, then negative ones. USB interleaves them.
            for (i, offset) in [7, 13, 9, 15, 11, 17].into_iter().enumerate() {
                out[7 + 2 * i..9 + 2 * i].copy_from_slice(&buf[offset..offset + 2]);
            }
        }
        _ => return None,
    }
    out[0] = 0x05;
    Some(out)
}

pub fn firmware(buf: &[u8]) -> Option<FirmwareInfo> {
    if buf.len() < 49 || buf[0] != FIRMWARE {
        return None;
    }
    Some(FirmwareInfo {
        build_date: buf[1..12].try_into().unwrap(),
        build_time: buf[17..25].try_into().unwrap(),
        hw_info: u16::from_le_bytes([buf[35], buf[36]]).into(),
        main_fw_version: u16::from_le_bytes([buf[41], buf[42]]).into(),
        ..Default::default()
    })
}

#[derive(Default)]
pub struct InputParser {
    ticks: u32,
}

impl InputParser {
    pub fn parse(
        &mut self,
        data: &[u8],
        transport: Transport,
    ) -> Result<RawInputState, ProtocolError> {
        let id = data.first().copied().ok_or(ProtocolError::ReportTooShort {
            expected: 1,
            actual: 0,
        })?;
        let (len, offset) = match (transport, id) {
            (Transport::Usb, 0x01) => (64, 1),
            (Transport::Bluetooth, 0x11) => (78, 3),
            (Transport::Bluetooth, 0x01) => (10, 1),
            _ => return Err(ProtocolError::UnexpectedReportId(id)),
        };
        if data.len() < len {
            return Err(ProtocolError::ReportTooShort {
                expected: len,
                actual: data.len(),
            });
        }
        if id == 0x11 {
            check_crc(&data[..len], PS_INPUT_CRC32_SEED)?;
        }
        let p = &data[offset..len];
        let mut raw = RawInputState {
            left_x: p[0],
            left_y: p[1],
            right_x: p[2],
            right_y: p[3],
            dpad: DPad::from_hat(p[4]),
            buttons: DualSenseButtons::from_common_bytes(p[4], p[5], p[6]),
            seq_number: p[6] >> 2,
            l2_analog: p[7],
            r2_analog: p[8],
            ..Default::default()
        };
        // Bluetooth may initially deliver basic controls only (including padded Windows reads).
        if len == 10 {
            return Ok(raw);
        }
        // Extend the wrapping 16-bit clock before converting 16/3 us ticks to 3 MHz.
        let ts = u16::from_le_bytes([p[9], p[10]]);
        self.ticks = self
            .ticks
            .wrapping_add(u32::from(ts.wrapping_sub(self.ticks as u16)));
        raw.sensor_timestamp = self.ticks << 4;
        let axis = |i: usize| i16::from_le_bytes([p[i], p[i + 1]]);
        raw.gyro = [axis(12), axis(14), axis(16)];
        raw.accel = [axis(18), axis(20), axis(22)];
        let status = p[29];
        let level = status & 0x0f;
        let percent = (level * 10 + 5).min(100);
        (raw.battery_percent, raw.battery_status) = match (status & 0x10 != 0, level) {
            (false, _) => (percent, BatteryStatus::Discharging),
            (true, 0..=10) => (percent, BatteryStatus::Charging),
            (true, 11) => (100, BatteryStatus::Full),
            (true, 14 | 15) => (0, BatteryStatus::TempOrVoltageError),
            _ => (0, BatteryStatus::Unknown),
        };
        raw.headphone_connected = status & 0x20 != 0;
        raw.mic_connected = status & 0x40 != 0;

        // Each touch frame has a counter and two packed contacts. Use the latest valid frame.
        let count = usize::from(p[32]);
        if (1..=if id == 0x11 { 4 } else { 3 }).contains(&count) {
            let start = 34 + (count - 1) * 9;
            for (point, bytes) in raw.touch.iter_mut().zip(p[start..].chunks_exact(4)) {
                *point = parse_touch_point(bytes);
                point.y = (u32::from(point.y.min(942)) * 1080).div_ceil(943) as u16;
            }
        }
        Ok(raw)
    }
}

pub fn encode_output(
    state: &OutputState,
    transport: Transport,
    out: &mut [u8],
) -> Result<usize, ProtocolError> {
    let (len, header): (usize, &[u8]) = match transport {
        Transport::Usb => (32, &[0x05]),
        Transport::Bluetooth => (78, &[0x11, 0xc4, 0]), // HID, CRC, 4 ms
    };
    if out.len() < len {
        return Err(ProtocolError::BufferTooSmall {
            expected: len,
            actual: out.len(),
        });
    }
    out.fill(0);
    out[..header.len()].copy_from_slice(header);
    let p = &mut out[header.len()..];
    if state.update_rumble {
        p[0] |= 1;
        p[3] = state.motor_right;
        p[4] = state.motor_left;
    }
    if state.update_lightbar {
        p[0] |= 0x06; // RGB and clear any previous hardware blink
        p[5..8].copy_from_slice(&state.lightbar_rgb);
    }
    if transport == Transport::Bluetooth {
        let crc = crc32_with_seed(PS_OUTPUT_CRC32_SEED, &out[..74]);
        out[74..78].copy_from_slice(&crc.to_le_bytes());
    }
    Ok(len)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{DualSenseButtons as Buttons, parse_calibration_report};

    fn usb() -> [u8; 64] {
        let mut data = [0; 64];
        data[..10].copy_from_slice(&[1, 10, 20, 30, 40, 0x27, 0x19, 0xff, 100, 200]);
        data[10..12].copy_from_slice(&0xfff0_u16.to_le_bytes());
        data[13..15].copy_from_slice(&(-99_i16).to_le_bytes());
        data[23..25].copy_from_slice(&8192_i16.to_le_bytes());
        data[30] = 0x1b;
        data[33] = 2;
        // Second frame, first contact active (x=1919, y=942), second released.
        data[44..49].copy_from_slice(&[7, 0x7f, 0xe7, 0x3a, 0x81]);
        data
    }

    #[test]
    fn usb_controls_sensors_touch_and_counter_wrap() {
        let mut parser = InputParser::default();
        let mut data = usb();
        let raw = parser.parse(&data, Transport::Usb).unwrap();
        assert_eq!(
            [raw.left_x, raw.left_y, raw.right_x, raw.right_y],
            [10, 20, 30, 40]
        );
        assert_eq!((raw.l2_analog, raw.r2_analog), (100, 200));
        assert_eq!(raw.seq_number, 63);
        assert_eq!(raw.dpad, DPad::NorthWest);
        assert_eq!(
            raw.buttons,
            Buttons::CROSS
                | Buttons::L1
                | Buttons::R2_DIGITAL
                | Buttons::CREATE
                | Buttons::PS_HOME
                | Buttons::TOUCHPAD
        );
        assert_eq!(raw.gyro, [-99, 0, 0]);
        assert_eq!(raw.accel, [0, 0, 8192]);
        assert_eq!(
            (raw.battery_status, raw.battery_percent),
            (BatteryStatus::Full, 100)
        );
        let tp = raw.touch[0];
        assert!(tp.active && !raw.touch[1].active);
        assert_eq!((tp.id, tp.x, tp.y), (7, 1919, 1079));
        data[10..12].copy_from_slice(&0x10_u16.to_le_bytes());
        data[33] = 255;
        data[30] = 0x14;
        let next = parser.parse(&data, Transport::Usb).unwrap();
        assert_eq!(next.sensor_timestamp - raw.sensor_timestamp, 32 * 16);
        assert!(!next.touch[0].active);
        assert_eq!(
            (next.battery_status, next.battery_percent),
            (BatteryStatus::Charging, 45)
        );
    }

    #[test]
    fn bluetooth_basic_and_full_reports_validate_lengths_and_crc() {
        let mut parser = InputParser::default();
        let mut data = [0; 547];
        data[..64].copy_from_slice(&usb());
        let basic = parser.parse(&data, Transport::Bluetooth).unwrap();
        assert_eq!(basic.battery_status, BatteryStatus::Unknown);
        assert_eq!(basic.r2_analog, 200);
        assert_eq!(basic.gyro, [0; 3]);
        assert!(parser.parse(&data[..9], Transport::Bluetooth).is_err());
        assert!(parser.parse(&data[..63], Transport::Usb).is_err());
        data.copy_within(1..64, 3);
        data[..3].copy_from_slice(&[0x11, 0xc0, 0]);
        data[32] = 0x06;
        let crc = crc32_with_seed(0xa1, &data[..74]);
        data[74..78].copy_from_slice(&crc.to_le_bytes());
        let full = parser.parse(&data, Transport::Bluetooth).unwrap();
        assert_eq!(full.buttons, basic.buttons);
        assert_eq!(full.gyro[0], -99);
        assert_eq!(full.touch[0].id, 7);
        assert_eq!(
            (full.battery_status, full.battery_percent),
            (BatteryStatus::Discharging, 65)
        );
        assert!(parser.parse(&data[..77], Transport::Bluetooth).is_err());
        assert!(parser.parse(&data, Transport::Usb).is_err());
        data[5] ^= 1;
        assert!(matches!(
            parser.parse(&data, Transport::Bluetooth),
            Err(ProtocolError::InvalidCrc { .. })
        ));
    }

    #[test]
    fn calibration_preserves_axis_pairs_across_transports() {
        let mut usb = [0; 37];
        usb[0] = 2;
        let mut bt = [0; 41];
        bt[0] = 5;
        for (i, x) in [10i16, -10, 20, -20, 30, -30].into_iter().enumerate() {
            let j = [7, 13, 9, 15, 11, 17][i];
            usb[7 + i * 2..9 + i * 2].copy_from_slice(&x.to_le_bytes());
            bt[j..j + 2].copy_from_slice(&x.to_le_bytes());
        }
        usb[19] = 10;
        bt[19] = 10;
        let crc = crc32_with_seed(0xa3, &bt[..37]);
        bt[37..].copy_from_slice(&crc.to_le_bytes());
        let normalized = calibration_05(&bt, Transport::Bluetooth).unwrap();
        assert_eq!(calibration_05(&usb, Transport::Usb), Some(normalized));
        assert_eq!(
            parse_calibration_report(&normalized)
                .unwrap()
                .gyro
                .map(|a| a.sens_denom),
            [20, 40, 60]
        );
        bt[10] ^= 1;
        assert!(calibration_05(&bt, Transport::Bluetooth).is_none());
        assert!(calibration_05(&usb[..35], Transport::Usb).is_none());
    }

    #[test]
    fn usb_and_bt_output_use_independent_motor_and_lightbar_flags() {
        let mut state = OutputState {
            update_rumble: true,
            motor_left: 123,
            motor_right: 45,
            lightbar_rgb: [1, 2, 3],
            update_left_trigger: true,
            update_player_leds: true,
            ..Default::default()
        };
        let mut out = [0xff; 547];
        assert_eq!(encode_output(&state, Transport::Usb, &mut out), Ok(32));
        assert_eq!(&out[..9], &[5, 1, 0, 0, 45, 123, 0, 0, 0]);
        assert!(out[9..].iter().all(|&b| b == 0));
        state.update_lightbar = true;
        assert_eq!(
            encode_output(&state, Transport::Bluetooth, &mut out),
            Ok(78)
        );
        assert_eq!(&out[..11], &[0x11, 0xc4, 0, 7, 0, 0, 45, 123, 1, 2, 3]);
        assert_eq!(
            &out[74..78],
            &crc32_with_seed(0xa2, &out[..74]).to_le_bytes()
        );
        assert!(out[78..].iter().all(|&b| b == 0));
        state.update_rumble = false;
        encode_output(&state, Transport::Usb, &mut out).unwrap();
        assert_eq!(&out[..9], &[5, 6, 0, 0, 0, 0, 1, 2, 3]);
        assert!(encode_output(&state, Transport::Bluetooth, &mut out[..77]).is_err());
    }
}
