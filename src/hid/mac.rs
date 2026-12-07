//! Platform-neutral Bluetooth MAC address helpers shared by the Windows and Linux backends.

/// Converts a standard MSB-first 6-byte MAC address (`[b0, b1, b2, b3, b4, b5]`)
/// into Windows' `BTH_ADDR` (`u64`) representation (also used as DSMaster's packed MAC).
#[inline]
pub fn mac_to_bth_addr(mac: [u8; 6]) -> u64 {
    let mut be = [0u8; 8];
    be[2..].copy_from_slice(&mac);
    u64::from_be_bytes(be)
}

/// Converts Windows' `BTH_ADDR` (`u64`) representation back into a standard MSB-first
/// 6-byte MAC address (`[b0, b1, b2, b3, b4, b5]`).
#[inline]
pub fn bth_addr_to_mac(addr: u64) -> [u8; 6] {
    let be = addr.to_be_bytes();
    [be[2], be[3], be[4], be[5], be[6], be[7]]
}

/// Formats a MAC address as upper-case colon-separated hex (`AA:BB:CC:DD:EE:FF`), the
/// canonical form used in logs and by BlueZ.
pub fn format_mac(mac: [u8; 6]) -> String {
    format!(
        "{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}",
        mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mac_to_bth_addr_packs_msb_first() {
        let mac = [0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF];
        let packed = mac_to_bth_addr(mac);
        assert_eq!(packed, 0x0000_AABB_CCDD_EEFF);
        assert_eq!(bth_addr_to_mac(packed), mac);
        assert_eq!(bth_addr_to_mac(mac_to_bth_addr([0; 6])), [0; 6]);
    }

    #[test]
    fn format_mac_is_uppercase_colon_separated() {
        assert_eq!(
            format_mac([0x0a, 0xb1, 0xc2, 0xd3, 0xe4, 0xf5]),
            "0A:B1:C2:D3:E4:F5"
        );
        assert_eq!(
            crate::hid::enumerate::parse_mac_str(&format_mac([1, 2, 3, 4, 5, 6])),
            Some([1, 2, 3, 4, 5, 6])
        );
    }
}
