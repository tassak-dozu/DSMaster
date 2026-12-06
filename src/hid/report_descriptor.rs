//! Minimal USB-IF HID 1.11 report-descriptor parser.
//!
//! On Windows, DSMaster reads report sizes from `HidP_GetCaps` (`InputReportByteLength`,
//! `OutputReportByteLength`, `FeatureReportByteLength`) and the top-level collection usage.
//! On Linux the same information is derived here from the raw descriptor exposed by sysfs
//! (`/sys/class/hidraw/hidrawN/device/report_descriptor`) or `HIDIOCGRDESC`.
//!
//! Lengths follow HidP semantics exactly: the byte length of a report is the bit total of all
//! of its main items rounded up to whole bytes, plus one byte for the report ID (always added,
//! even for descriptors without report IDs, where the prefix byte is `0`). The device-wide
//! length of a report kind is the maximum over all report IDs of that kind.

use thiserror::Error;

pub const USAGE_PAGE_GENERIC_DESKTOP: u16 = 0x01;
pub const USAGE_GAMEPAD: u16 = 0x05;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReportKind {
    Input = 0,
    Output = 1,
    Feature = 2,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum DescriptorError {
    #[error("HID report descriptor item at offset {0} is truncated")]
    Truncated(usize),
    #[error("HID report descriptor Pop without matching Push at offset {0}")]
    StackUnderflow(usize),
}

/// Per-report-ID sizes and top-level collections of one HID report descriptor.
#[derive(Clone)]
pub struct ReportDescriptorSummary {
    /// `(usage_page, usage)` of every top-level Application collection, in order.
    top_level: Vec<(u16, u16)>,
    /// Bit totals indexed by `[kind][report_id]`.
    bits: Box<[[u32; 256]; 3]>,
    uses_report_ids: bool,
}

#[derive(Clone, Copy, Default)]
struct Globals {
    usage_page: u16,
    report_size: u32,
    report_count: u32,
    report_id: u8,
}

impl ReportDescriptorSummary {
    /// Parses `desc`. Long items are skipped; unknown items are ignored.
    pub fn parse(desc: &[u8]) -> Result<Self, DescriptorError> {
        let mut bits = Box::new([[0u32; 256]; 3]);
        let mut top_level = Vec::new();
        let mut uses_report_ids = false;

        let mut g = Globals::default();
        let mut stack: Vec<Globals> = Vec::new();
        // First Usage local item since the last main item, as (page_override, usage).
        let mut first_usage: Option<(Option<u16>, u16)> = None;
        let mut depth = 0u32;

        let mut i = 0usize;
        while i < desc.len() {
            let prefix = desc[i];
            if prefix == 0xFE {
                // Long item: bDataSize, bLongItemTag, data.
                let Some(&size) = desc.get(i + 1) else {
                    return Err(DescriptorError::Truncated(i));
                };
                let end = i + 3 + size as usize;
                if end > desc.len() {
                    return Err(DescriptorError::Truncated(i));
                }
                i = end;
                continue;
            }
            let size = match prefix & 0x03 {
                0 => 0,
                1 => 1,
                2 => 2,
                _ => 4,
            };
            let start = i + 1;
            let end = start + size;
            if end > desc.len() {
                return Err(DescriptorError::Truncated(i));
            }
            let data = &desc[start..end];
            let uval: u32 = match size {
                0 => 0,
                1 => data[0] as u32,
                2 => u16::from_le_bytes([data[0], data[1]]) as u32,
                _ => u32::from_le_bytes([data[0], data[1], data[2], data[3]]),
            };
            let item_type = (prefix >> 2) & 0x03;
            let tag = prefix >> 4;

            match item_type {
                // Main items
                0 => {
                    match tag {
                        0x8 | 0x9 | 0xB => {
                            let kind = match tag {
                                0x8 => ReportKind::Input,
                                0x9 => ReportKind::Output,
                                _ => ReportKind::Feature,
                            };
                            let slot = &mut bits[kind as usize][g.report_id as usize];
                            *slot =
                                slot.saturating_add(g.report_size.saturating_mul(g.report_count));
                        }
                        0xA => {
                            // Collection: 0x01 = Application.
                            if depth == 0 && (uval & 0xFF) == 0x01 {
                                let (page, usage) = match first_usage {
                                    Some((Some(page), usage)) => (page, usage),
                                    Some((None, usage)) => (g.usage_page, usage),
                                    None => (g.usage_page, 0),
                                };
                                top_level.push((page, usage));
                            }
                            depth += 1;
                        }
                        0xC => depth = depth.saturating_sub(1),
                        _ => {}
                    }
                    // Local items only apply to the next main item.
                    first_usage = None;
                }
                // Global items
                1 => match tag {
                    0x0 => g.usage_page = uval as u16,
                    0x7 => g.report_size = uval,
                    0x8 => {
                        g.report_id = uval as u8;
                        uses_report_ids = true;
                    }
                    0x9 => g.report_count = uval,
                    0xA => stack.push(g),
                    0xB => g = stack.pop().ok_or(DescriptorError::StackUnderflow(i))?,
                    _ => {}
                },
                // Local items
                2 => {
                    if tag == 0x0 && first_usage.is_none() {
                        first_usage = Some(if size == 4 {
                            (Some((uval >> 16) as u16), uval as u16)
                        } else {
                            (None, uval as u16)
                        });
                    }
                }
                _ => {}
            }
            i = end;
        }

        Ok(Self {
            top_level,
            bits,
            uses_report_ids,
        })
    }

    /// `true` if any top-level Application collection is `(usage_page, usage)`.
    pub fn has_top_level(&self, usage_page: u16, usage: u16) -> bool {
        self.top_level.contains(&(usage_page, usage))
    }

    /// `true` for a Generic Desktop / Game Pad top-level collection (the DualSense gamepad
    /// interface, matching the Windows `HidP_GetCaps` UsagePage/Usage check).
    pub fn is_gamepad(&self) -> bool {
        self.has_top_level(USAGE_PAGE_GENERIC_DESKTOP, USAGE_GAMEPAD)
    }

    #[allow(dead_code)]
    pub fn uses_report_ids(&self) -> bool {
        self.uses_report_ids
    }

    /// Byte length (including the report-ID byte) of report `id` of `kind`, or 0 if the
    /// descriptor declares no such report.
    pub fn report_byte_len(&self, kind: ReportKind, id: u8) -> usize {
        let b = self.bits[kind as usize][id as usize];
        if b == 0 {
            0
        } else {
            (b as usize).div_ceil(8) + 1
        }
    }

    /// HidP-style `*ReportByteLength`: the largest report of `kind` including its ID byte.
    pub fn max_report_byte_len(&self, kind: ReportKind) -> usize {
        (0..=255u8)
            .map(|id| self.report_byte_len(kind, id))
            .max()
            .unwrap_or(0)
    }

    /// Lookup table of [`Self::report_byte_len`] for every report ID (0 = undeclared),
    /// saturated to `u16`, for allocation-free lookups on the I/O hot path.
    pub fn byte_len_table(&self, kind: ReportKind) -> [u16; 256] {
        let mut out = [0u16; 256];
        for (id, slot) in out.iter_mut().enumerate() {
            *slot = self.report_byte_len(kind, id as u8).min(u16::MAX as usize) as u16;
        }
        out
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::protocol::HID_REPORT_DESCRIPTOR;

    /// DualSense Bluetooth report descriptor, reconstructed from the published layout of
    /// the physical controller's BT HID descriptor (input `0x01`/`0x31`, output `0x31..0x39`
    /// growing in 64-byte steps up to 547 bytes, and the usual feature reports).
    #[rustfmt::skip]
    pub(crate) const DUALSENSE_BT_DESCRIPTOR: &[u8] = &[
        0x05, 0x01, 0x09, 0x05, 0xA1, 0x01, // Generic Desktop / Game Pad / Application
        // Input 0x01 (simple report, 9 payload bytes)
        0x85, 0x01, 0x09, 0x30, 0x09, 0x31, 0x09, 0x32, 0x09, 0x35, 0x15, 0x00, 0x26, 0xFF,
        0x00, 0x75, 0x08, 0x95, 0x04, 0x81, 0x02, 0x09, 0x39, 0x15, 0x00, 0x25, 0x07, 0x35,
        0x00, 0x46, 0x3B, 0x01, 0x65, 0x14, 0x75, 0x04, 0x95, 0x01, 0x81, 0x42, 0x65, 0x00,
        0x05, 0x09, 0x19, 0x01, 0x29, 0x0E, 0x15, 0x00, 0x25, 0x01, 0x75, 0x01, 0x95, 0x0E,
        0x81, 0x02, 0x75, 0x06, 0x95, 0x01, 0x81, 0x01, 0x05, 0x01, 0x09, 0x33, 0x09, 0x34,
        0x15, 0x00, 0x26, 0xFF, 0x00, 0x75, 0x08, 0x95, 0x02, 0x81, 0x02,
        // Vendor page, 8-bit fields
        0x06, 0x00, 0xFF, 0x15, 0x00, 0x26, 0xFF, 0x00, 0x75, 0x08,
        // 0x31: output 77 + input 77 payload bytes (78 with ID)
        0x95, 0x4D, 0x85, 0x31, 0x09, 0x31, 0x91, 0x02, 0x09, 0x3B, 0x81, 0x02,
        // 0x32..0x39 outputs: 141, 205, 269, 333, 397, 461, 525, 546 payload bytes
        0x85, 0x32, 0x09, 0x32, 0x95, 0x8D, 0x91, 0x02,
        0x85, 0x33, 0x09, 0x33, 0x95, 0xCD, 0x91, 0x02,
        0x85, 0x34, 0x09, 0x34, 0x96, 0x0D, 0x01, 0x91, 0x02,
        0x85, 0x35, 0x09, 0x35, 0x96, 0x4D, 0x01, 0x91, 0x02,
        0x85, 0x36, 0x09, 0x36, 0x96, 0x8D, 0x01, 0x91, 0x02,
        0x85, 0x37, 0x09, 0x37, 0x96, 0xCD, 0x01, 0x91, 0x02,
        0x85, 0x38, 0x09, 0x38, 0x96, 0x0D, 0x02, 0x91, 0x02,
        0x85, 0x39, 0x09, 0x39, 0x96, 0x22, 0x02, 0x91, 0x02,
        // Feature reports
        0x06, 0x80, 0xFF,
        0x85, 0x05, 0x09, 0x33, 0x95, 0x28, 0xB1, 0x02, // 0x05 calibration (41)
        0x85, 0x08, 0x09, 0x34, 0x95, 0x2F, 0xB1, 0x02, // 0x08 (48)
        0x85, 0x09, 0x09, 0x24, 0x95, 0x13, 0xB1, 0x02, // 0x09 pairing (20)
        0x85, 0x20, 0x09, 0x26, 0x95, 0x3F, 0xB1, 0x02, // 0x20 firmware (64)
        0x85, 0x22, 0x09, 0x40, 0x95, 0x3F, 0xB1, 0x02,
        0x85, 0x80, 0x09, 0x28, 0x95, 0x3F, 0xB1, 0x02,
        0x85, 0x81, 0x09, 0x29, 0x95, 0x3F, 0xB1, 0x02,
        0x85, 0x82, 0x09, 0x2A, 0x95, 0x09, 0xB1, 0x02,
        0x85, 0x83, 0x09, 0x2B, 0x95, 0x3F, 0xB1, 0x02,
        0x85, 0xF1, 0x09, 0x31, 0x95, 0x3F, 0xB1, 0x02,
        0x85, 0xF2, 0x09, 0x32, 0x95, 0x0F, 0xB1, 0x02,
        0x85, 0xF0, 0x09, 0x30, 0x95, 0x3F, 0xB1, 0x02,
        0xC0,
    ];

    #[test]
    fn dualsense_usb_descriptor_matches_hidp_caps() {
        let s = ReportDescriptorSummary::parse(HID_REPORT_DESCRIPTOR).unwrap();
        assert!(s.is_gamepad());
        assert!(s.uses_report_ids());
        assert_eq!(s.max_report_byte_len(ReportKind::Input), 64);
        assert_eq!(s.max_report_byte_len(ReportKind::Output), 48);
        assert_eq!(s.max_report_byte_len(ReportKind::Feature), 64);
        assert_eq!(s.report_byte_len(ReportKind::Input, 0x01), 64);
        assert_eq!(s.report_byte_len(ReportKind::Output, 0x02), 48);
        assert_eq!(s.report_byte_len(ReportKind::Output, 0x31), 0);
        assert_eq!(s.report_byte_len(ReportKind::Feature, 0x05), 41);
        assert_eq!(s.report_byte_len(ReportKind::Feature, 0x09), 20);
        assert_eq!(s.report_byte_len(ReportKind::Feature, 0x20), 64);
        assert_eq!(s.report_byte_len(ReportKind::Feature, 0x85), 3);
        let table = s.byte_len_table(ReportKind::Output);
        assert_eq!(table[0x02], 48);
        assert_eq!(table.iter().filter(|&&l| l != 0).count(), 1);
    }

    #[test]
    fn dualsense_bt_descriptor_matches_hidp_caps() {
        let s = ReportDescriptorSummary::parse(DUALSENSE_BT_DESCRIPTOR).unwrap();
        assert!(s.is_gamepad());
        assert_eq!(s.report_byte_len(ReportKind::Input, 0x01), 10);
        assert_eq!(s.report_byte_len(ReportKind::Input, 0x31), 78);
        assert_eq!(s.max_report_byte_len(ReportKind::Input), 78);
        let expected_out = [
            (0x31, 78),
            (0x32, 142),
            (0x33, 206),
            (0x34, 270),
            (0x35, 334),
            (0x36, 398),
            (0x37, 462),
            (0x38, 526),
            (0x39, 547),
        ];
        for (id, len) in expected_out {
            assert_eq!(
                s.report_byte_len(ReportKind::Output, id),
                len,
                "output 0x{id:02X}"
            );
        }
        assert_eq!(s.max_report_byte_len(ReportKind::Output), 547);
        assert_eq!(s.report_byte_len(ReportKind::Feature, 0x05), 41);
        assert_eq!(s.report_byte_len(ReportKind::Feature, 0x09), 20);
        assert_eq!(s.report_byte_len(ReportKind::Feature, 0x20), 64);
        assert_eq!(s.max_report_byte_len(ReportKind::Feature), 64);
        // Protocol encoders' logical sizes match the descriptor-declared sizes.
        assert_eq!(
            s.report_byte_len(
                ReportKind::Output,
                crate::protocol::constants::DS_OUTPUT_REPORT_BT
            ),
            crate::protocol::constants::DS_OUTPUT_REPORT_BT_SIZE
        );
        assert_eq!(
            s.report_byte_len(
                ReportKind::Output,
                crate::protocol::constants::DS_OUTPUT_REPORT_BT_HAPTICS
            ),
            crate::protocol::constants::DS_OUTPUT_REPORT_BT_HAPTICS_SIZE
        );
        assert_eq!(
            s.report_byte_len(
                ReportKind::Output,
                crate::protocol::constants::DS_OUTPUT_REPORT_BT_AUDIO
            ),
            crate::protocol::constants::DS_OUTPUT_REPORT_BT_AUDIO_SIZE
        );
    }

    #[test]
    fn non_gamepad_and_multi_collection_descriptors() {
        // Mouse (Generic Desktop / Mouse) without report IDs: 3 buttons + 5 pad + X/Y bytes.
        let mouse = [
            0x05, 0x01, 0x09, 0x02, 0xA1, 0x01, 0x09, 0x01, 0xA1, 0x00, 0x05, 0x09, 0x19, 0x01,
            0x29, 0x03, 0x15, 0x00, 0x25, 0x01, 0x95, 0x03, 0x75, 0x01, 0x81, 0x02, 0x95, 0x01,
            0x75, 0x05, 0x81, 0x01, 0x05, 0x01, 0x09, 0x30, 0x09, 0x31, 0x15, 0x81, 0x25, 0x7F,
            0x75, 0x08, 0x95, 0x02, 0x81, 0x06, 0xC0, 0xC0,
        ];
        let s = ReportDescriptorSummary::parse(&mouse).unwrap();
        assert!(!s.is_gamepad());
        assert!(s.has_top_level(0x01, 0x02));
        assert!(!s.uses_report_ids());
        // 3 + 5 + 16 bits = 3 bytes, plus the implicit report-ID byte.
        assert_eq!(s.max_report_byte_len(ReportKind::Input), 4);
        assert_eq!(s.max_report_byte_len(ReportKind::Output), 0);

        // Keyboard + gamepad TLCs, gamepad usage given as an extended 32-bit usage.
        let combo = [
            0x05, 0x01, 0x09, 0x06, 0xA1, 0x01, 0x85, 0x01, 0x75, 0x08, 0x95, 0x08, 0x81, 0x00,
            0xC0, 0x0B, 0x05, 0x00, 0x01, 0x00, 0xA1, 0x01, 0x85, 0x02, 0x75, 0x01, 0x95, 0x03,
            0x81, 0x02, 0xC0,
        ];
        let s = ReportDescriptorSummary::parse(&combo).unwrap();
        assert!(s.has_top_level(0x01, 0x06));
        assert!(s.is_gamepad());
        assert_eq!(s.report_byte_len(ReportKind::Input, 1), 9);
        assert_eq!(s.report_byte_len(ReportKind::Input, 2), 2);
    }

    #[test]
    fn push_pop_long_items_and_errors() {
        let desc = [
            0x05, 0x01, 0x09, 0x05, 0xA1, 0x01, 0x85, 0x07, 0x75, 0x08, 0x95, 0x02, //
            0xA4, // Push
            0x95, 0x10, 0x91, 0x02, // Output 16 bytes
            0xB4, // Pop -> count 2 again
            0xFE, 0x02, 0x10, 0xAA, 0xBB, // long item (skipped)
            0x91, 0x02, // Output 2 more bytes
            0xC0,
        ];
        let s = ReportDescriptorSummary::parse(&desc).unwrap();
        assert_eq!(s.report_byte_len(ReportKind::Output, 7), 19);

        assert_eq!(
            ReportDescriptorSummary::parse(&[0x05, 0x01, 0x26, 0xFF]).err(),
            Some(DescriptorError::Truncated(2))
        );
        assert_eq!(
            ReportDescriptorSummary::parse(&[0xB4]).err(),
            Some(DescriptorError::StackUnderflow(0))
        );
        assert_eq!(
            ReportDescriptorSummary::parse(&[0xFE, 0x05, 0x00, 0x01]).err(),
            Some(DescriptorError::Truncated(0))
        );
        let empty = ReportDescriptorSummary::parse(&[]).unwrap();
        assert!(!empty.is_gamepad());
        assert_eq!(empty.max_report_byte_len(ReportKind::Input), 0);
    }
}
