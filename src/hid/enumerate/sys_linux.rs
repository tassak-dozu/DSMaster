//! Linux HID enumeration via sysfs (`/sys/class/hidraw`).
//!
//! Every `hidrawN` class device links (`device`) to its HID device directory, e.g.
//! `/sys/devices/pci0000:00/.../0003:054C:0CE6.0007`, which holds the `uevent`
//! (`HID_ID=bus:vendor:product`, `HID_NAME`, `HID_PHYS`, `HID_UNIQ`) and the raw
//! `report_descriptor`. That canonical directory is the device's `instance_id`; the hidraw
//! node (`/dev/hidrawN`) is its `device_path`.
//!
//! Virtual devices: DSMaster's own UHID devices live under `/sys/devices/virtual/` with
//! `phys = "dsmaster-virtual"` and a `DSMASTER-VDS…` `uniq`. Note that BlueZ also creates
//! Bluetooth HID devices through UHID by default (`UserspaceHID=true` in `input.conf`), so a
//! physical Bluetooth DualSense can legitimately live under `/sys/devices/virtual/misc/uhid/`;
//! only non-Bluetooth devices there are treated as virtual.

use std::fs;
use std::path::{Path, PathBuf};

use tracing::debug;

use super::{DeviceInfo, is_excluded_virtual_identifier, parse_mac_str};
use crate::hid::HidError;
use crate::hid::report_descriptor::{ReportDescriptorSummary, ReportKind};
use super::SUPPORTED_PIDS;
use crate::protocol::{DUALSENSE_EDGE_PID, SONY_VID, Transport};

pub(crate) const SYSFS_ROOT: &str = "/sys";
pub(crate) const DEV_ROOT: &str = "/dev";

pub(crate) const BUS_USB: u16 = 0x0003;
pub(crate) const BUS_BLUETOOTH: u16 = 0x0005;

/// `phys` string DSMaster assigns to its own UHID virtual controllers.
pub(crate) const VIRTUAL_PHYS: &str = "dsmaster-virtual";

/// Parsed `uevent` of a HID device directory.
#[derive(Default)]
struct HidUevent {
    bus: u16,
    vendor: u16,
    product: u16,
    phys: String,
    uniq: String,
}

/// Parses a HID device `uevent` (`HID_ID=0005:0000054C:00000CE6` …). Returns `None` when
/// `HID_ID` is missing or malformed.
fn parse_hid_uevent(text: &str) -> Option<HidUevent> {
    let mut ev = HidUevent::default();
    let mut have_id = false;
    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        match key {
            "HID_ID" => {
                let mut parts = value.trim().split(':');
                let bus = u32::from_str_radix(parts.next()?, 16).ok()?;
                let vendor = u32::from_str_radix(parts.next()?, 16).ok()?;
                let product = u32::from_str_radix(parts.next()?, 16).ok()?;
                ev.bus = bus as u16;
                ev.vendor = vendor as u16;
                ev.product = product as u16;
                have_id = true;
            }
            "HID_PHYS" => ev.phys = value.to_owned(),
            "HID_UNIQ" => ev.uniq = value.to_owned(),
            _ => {}
        }
    }
    have_id.then_some(ev)
}

fn read_hid_uevent(hid_dir: &Path) -> Option<HidUevent> {
    parse_hid_uevent(&fs::read_to_string(hid_dir.join("uevent")).ok()?)
}

/// Returns the `hidrawN` file name of a `/dev/hidrawN`-style path, if it has that shape.
pub(crate) fn hidraw_name(device_path: &str) -> Option<&str> {
    let name = device_path.rsplit('/').next()?;
    let digits = name.strip_prefix("hidraw")?;
    (!digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())).then_some(name)
}

fn hidraw_index(name: &str) -> u32 {
    name.strip_prefix("hidraw")
        .and_then(|d| d.parse().ok())
        .unwrap_or(u32::MAX)
}

/// Canonical sysfs HID device directory backing `hidrawN`.
fn hid_dir_for_hidraw(sysfs_root: &Path, name: &str) -> Option<PathBuf> {
    fs::canonicalize(sysfs_root.join("class/hidraw").join(name).join("device")).ok()
}

#[inline]
fn is_supported_controller(ev: &HidUevent) -> bool {
    ev.vendor == SONY_VID
        && SUPPORTED_PIDS.contains(&ev.product)
        && (ev.bus == BUS_USB || ev.bus == BUS_BLUETOOTH)
}

/// `true` if the HID device at `hid_dir` (with parsed `ev`) is a DSMaster virtual device or
/// any other non-Bluetooth device under `<sysfs_root>/devices/virtual`.
fn is_virtual_hid_device(sysfs_root: &Path, hid_dir: &Path, ev: &HidUevent) -> bool {
    if ev.phys.trim().eq_ignore_ascii_case(VIRTUAL_PHYS)
        || is_excluded_virtual_identifier(ev.uniq.trim())
        || is_excluded_virtual_identifier(ev.phys.trim())
        || is_excluded_virtual_identifier(&hid_dir.to_string_lossy())
    {
        return true;
    }
    let virtual_root = fs::canonicalize(sysfs_root)
        .unwrap_or_else(|_| sysfs_root.to_path_buf())
        .join("devices/virtual");
    hid_dir.starts_with(&virtual_root) && ev.bus != BUS_BLUETOOTH
}

/// Returns `true` if `instance_id` identifies one of DSMaster's own virtual DualSense devices,
/// either by identifier (static marker / dynamic registry) or by its live sysfs attributes.
pub fn is_virtual_dualsense_instance(instance_id: &str) -> bool {
    !instance_id.is_empty()
        && is_virtual_instance_in(Path::new(SYSFS_ROOT), instance_id).unwrap_or(false)
}

/// [`is_virtual_dualsense_instance`] under `sysfs_root`; `None` if the device is gone.
pub(crate) fn is_virtual_instance_in(sysfs_root: &Path, instance_id: &str) -> Option<bool> {
    if is_excluded_virtual_identifier(instance_id) {
        return Some(true);
    }
    let dir = Path::new(instance_id);
    let ev = read_hid_uevent(dir)?;
    Some(is_virtual_hid_device(sysfs_root, dir, &ev))
}

/// Result of inspecting one `hidrawN` node via sysfs.
#[derive(Debug)]
pub(crate) enum HidrawProbe {
    /// sysfs is not (yet) populated for this node; worth retrying shortly after creation.
    NotReady,
    /// Not a physical DualSense gamepad interface (other vendor, virtual, wrong collection…).
    Ignore,
    DualSense(DeviceInfo),
}

/// Inspects `hidrawN` under the given sysfs root; `device_path` is reported verbatim.
pub(crate) fn probe_hidraw(sysfs_root: &Path, name: &str, device_path: &str) -> HidrawProbe {
    let Some(hid_dir) = hid_dir_for_hidraw(sysfs_root, name) else {
        return HidrawProbe::NotReady;
    };
    let Some(ev) = read_hid_uevent(&hid_dir) else {
        return HidrawProbe::NotReady;
    };
    if !is_supported_controller(&ev) {
        return HidrawProbe::Ignore;
    }
    if is_virtual_hid_device(sysfs_root, &hid_dir, &ev) {
        debug!(
            path = %device_path,
            instance_id = %hid_dir.display(),
            "Skipping virtual DualSense HID device"
        );
        return HidrawProbe::Ignore;
    }
    let Ok(desc) = fs::read(hid_dir.join("report_descriptor")) else {
        return HidrawProbe::NotReady;
    };
    let summary = match ReportDescriptorSummary::parse(&desc) {
        Ok(s) => s,
        Err(e) => {
            debug!(path = %device_path, error = %e, "Unparseable HID report descriptor");
            return HidrawProbe::Ignore;
        }
    };
    if !summary.is_gamepad() {
        return HidrawProbe::Ignore;
    }

    let transport = if ev.bus == BUS_BLUETOOTH {
        Transport::Bluetooth
    } else {
        Transport::Usb
    };
    let mac_address = match transport {
        Transport::Bluetooth => parse_mac_str(&ev.uniq),
        Transport::Usb => None,
    };

    HidrawProbe::DualSense(DeviceInfo {
        device_path: device_path.to_owned(),
        instance_id: hid_dir.to_string_lossy().into_owned(),
        product_id: ev.product,
        is_edge: ev.product == DUALSENSE_EDGE_PID,
        transport,
        mac_address,
        input_report_len: summary.max_report_byte_len(ReportKind::Input),
        output_report_len: summary.max_report_byte_len(ReportKind::Output),
        feature_report_len: summary.max_report_byte_len(ReportKind::Feature),
    })
}

fn inspect_hid_path_in(sysfs_root: &Path, device_path: &str) -> Option<DeviceInfo> {
    let name = hidraw_name(device_path)?;
    match probe_hidraw(sysfs_root, name, device_path) {
        HidrawProbe::DualSense(info) => Some(info),
        HidrawProbe::NotReady | HidrawProbe::Ignore => None,
    }
}

fn enumerate_in(sysfs_root: &Path, dev_root: &Path) -> Vec<DeviceInfo> {
    let Ok(entries) = fs::read_dir(sysfs_root.join("class/hidraw")) else {
        debug!("No hidraw class in sysfs; is the hidraw driver available?");
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .filter_map(|e| e.ok())
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| hidraw_name(n).is_some())
        .collect();
    names.sort_by_key(|n| hidraw_index(n));
    names
        .iter()
        .filter_map(|name| {
            let path = dev_root.join(name);
            inspect_hid_path_in(sysfs_root, &path.to_string_lossy())
        })
        .collect()
}

/// Inspects a single `/dev/hidrawN` path and returns `Some(DeviceInfo)` if it is a physical
/// DualSense gamepad (excluding DSMaster's own virtual DualSense devices).
pub fn inspect_hid_path(device_path: &str) -> Option<DeviceInfo> {
    inspect_hid_path_in(Path::new(SYSFS_ROOT), device_path)
}

/// Enumerates all currently present Sony DualSense and DualSense Edge gamepad hidraw nodes.
pub fn enumerate_dualsense_devices() -> Result<Vec<DeviceInfo>, HidError> {
    Ok(enumerate_in(Path::new(SYSFS_ROOT), Path::new(DEV_ROOT)))
}

/// Fake sysfs / dev trees for unit tests (shared with the hot-plug and cloak tests).
#[cfg(test)]
pub(crate) mod fake {
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU32, Ordering};

    /// Self-deleting temporary directory.
    pub(crate) struct TempDir(PathBuf);

    impl TempDir {
        pub(crate) fn new(tag: &str) -> Self {
            static SEQ: AtomicU32 = AtomicU32::new(0);
            let dir = std::env::temp_dir().join(format!(
                "dsmaster-test-{tag}-{}-{}",
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(fs::canonicalize(&dir).unwrap())
        }

        pub(crate) fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    pub(crate) struct FakeHid<'a> {
        /// Parent device directory relative to the sysfs root (e.g. `devices/pci0000:00/usb1`).
        pub parent: &'a str,
        pub bus: u16,
        pub vendor: u16,
        pub product: u16,
        pub seq: u16,
        pub phys: &'a str,
        pub uniq: &'a str,
        pub descriptor: &'a [u8],
        pub hidraw: u32,
        /// `(inputN, eventM)` evdev children.
        pub events: &'a [(u32, u32)],
    }

    impl FakeHid<'_> {
        /// Creates the HID device directory, its hidraw class link and evdev children under
        /// `root`; returns the HID device directory (the `instance_id`).
        pub(crate) fn create(&self, root: &Path) -> PathBuf {
            let hid_dir = root.join(self.parent).join(format!(
                "{:04X}:{:04X}:{:04X}.{:04X}",
                self.bus, self.vendor, self.product, self.seq
            ));
            fs::create_dir_all(&hid_dir).unwrap();
            fs::write(
                hid_dir.join("uevent"),
                format!(
                    "DRIVER=playstation\nHID_ID={:04X}:{:08X}:{:08X}\nHID_NAME=Sony Interactive Entertainment DualSense Wireless Controller\nHID_PHYS={}\nHID_UNIQ={}\nMODALIAS=hid:b{:04X}g0000v{:08X}p{:08X}\n",
                    self.bus, self.vendor, self.product, self.phys, self.uniq, self.bus, self.vendor, self.product
                ),
            )
            .unwrap();
            fs::write(hid_dir.join("report_descriptor"), self.descriptor).unwrap();

            let raw_dir = hid_dir
                .join("hidraw")
                .join(format!("hidraw{}", self.hidraw));
            fs::create_dir_all(&raw_dir).unwrap();
            fs::write(raw_dir.join("dev"), format!("241:{}\n", self.hidraw)).unwrap();
            symlink(&hid_dir, raw_dir.join("device")).unwrap();
            let class = root.join("class/hidraw");
            fs::create_dir_all(&class).unwrap();
            symlink(&raw_dir, class.join(format!("hidraw{}", self.hidraw))).unwrap();

            for &(input, event) in self.events {
                let ev_dir = hid_dir
                    .join("input")
                    .join(format!("input{input}"))
                    .join(format!("event{event}"));
                fs::create_dir_all(&ev_dir).unwrap();
                fs::write(ev_dir.join("dev"), format!("13:{}\n", 64 + event)).unwrap();
            }
            hid_dir
        }
    }

    pub(crate) fn remove_hidraw(root: &Path, hidraw: u32) {
        let _ = fs::remove_file(root.join("class/hidraw").join(format!("hidraw{hidraw}")));
    }
}

#[cfg(test)]
mod tests {
    use super::fake::{FakeHid, TempDir, remove_hidraw};
    use super::*;
    use crate::hid::enumerate::{register_virtual_serial, unregister_virtual_serial};
    use crate::hid::report_descriptor::tests::DUALSENSE_BT_DESCRIPTOR;
    use crate::protocol::DUALSENSE_PID;
    use crate::protocol::HID_REPORT_DESCRIPTOR;

    const USB_PARENT: &str = "devices/pci0000:00/0000:00:14.0/usb1/1-2/1-2:1.3";
    const UHID_PARENT: &str = "devices/virtual/misc/uhid";

    fn usb(hidraw: u32, seq: u16) -> FakeHid<'static> {
        FakeHid {
            parent: USB_PARENT,
            bus: BUS_USB,
            vendor: SONY_VID,
            product: DUALSENSE_PID,
            seq,
            phys: "usb-0000:00:14.0-2/input3",
            uniq: "",
            descriptor: HID_REPORT_DESCRIPTOR,
            hidraw,
            events: &[(40, 10), (41, 11), (42, 12)],
        }
    }

    #[test]
    fn uevent_parsing() {
        let ev = parse_hid_uevent(
            "DRIVER=playstation\nHID_ID=0005:0000054C:00000DF2\nHID_NAME=DualSense Edge Wireless Controller\nHID_PHYS=aa:bb:cc:dd:ee:01\nHID_UNIQ=a1:b2:c3:d4:e5:f6\n",
        )
        .unwrap();
        assert_eq!(ev.bus, BUS_BLUETOOTH);
        assert_eq!(ev.vendor, 0x054C);
        assert_eq!(ev.product, 0x0DF2);
        assert_eq!(ev.uniq, "a1:b2:c3:d4:e5:f6");
        assert_eq!(ev.phys, "aa:bb:cc:dd:ee:01");
        assert!(is_supported_controller(&ev));
        assert!(parse_hid_uevent("HID_NAME=x\n").is_none());
        assert!(parse_hid_uevent("HID_ID=zz:1:2\n").is_none());
        assert!(parse_hid_uevent("HID_ID=0003:0000054C\n").is_none());
    }

    #[test]
    fn hidraw_name_validation() {
        assert_eq!(hidraw_name("/dev/hidraw7"), Some("hidraw7"));
        assert_eq!(hidraw_name("hidraw12"), Some("hidraw12"));
        assert_eq!(hidraw_name("/dev/hidraw"), None);
        assert_eq!(hidraw_name("/dev/hidrawX"), None);
        assert_eq!(hidraw_name("/dev/input/event3"), None);
        assert_eq!(
            hidraw_name(r"\\?\hid#vid_054c&pid_0ce6#1#{4d1e55b2-f16f-11cf-88cb-001111000030}"),
            None
        );
    }

    #[test]
    fn accepts_physical_ds4_but_excludes_uhid_emulation() {
        use crate::protocol::constants::{DS4_PID, DS4_V2_PID};
        let tmp = TempDir::new("ds4");
        let root = tmp.path();
        FakeHid { product: DS4_PID, ..usb(1, 1) }.create(root);
        FakeHid {
            parent: UHID_PARENT,
            product: DS4_V2_PID,
            bus: BUS_BLUETOOTH,
            phys: "00:11:22:33:44:55",
            uniq: "a1:b2:c3:d4:e5:f6",
            descriptor: DUALSENSE_BT_DESCRIPTOR,
            ..usb(2, 2)
        }.create(root);
        FakeHid {
            parent: UHID_PARENT,
            product: DS4_V2_PID,
            phys: VIRTUAL_PHYS,
            ..usb(3, 3)
        }.create(root);
        let devices = enumerate_in(root, Path::new("/dev"));
        assert_eq!(devices.len(), 2);
        assert!(devices.iter().all(DeviceInfo::is_ds4));
        assert_eq!(devices[0].transport, Transport::Usb);
        assert_eq!(devices[1].transport, Transport::Bluetooth);
    }

    #[test]
    fn enumerates_usb_and_bluetooth_dualsense_from_fake_sysfs() {
        let tmp = TempDir::new("enum");
        let root = tmp.path();
        let usb_dir = usb(3, 7).create(root);
        // Physical BT DualSense Edge created by BlueZ through UHID (lives under devices/virtual).
        let bt_dir = FakeHid {
            parent: UHID_PARENT,
            bus: BUS_BLUETOOTH,
            vendor: SONY_VID,
            product: DUALSENSE_EDGE_PID,
            seq: 9,
            phys: "00:11:22:33:44:55",
            uniq: "a1:b2:c3:d4:e5:f6",
            descriptor: DUALSENSE_BT_DESCRIPTOR,
            hidraw: 10,
            events: &[],
        }
        .create(root);
        // Unrelated touchpad.
        FakeHid {
            parent: "devices/platform/i2c-0",
            bus: 0x18,
            vendor: 0x06CB,
            product: 0xCE17,
            seq: 1,
            phys: "i2c-SYNA",
            uniq: "",
            descriptor: &[0x05, 0x0D, 0x09, 0x05, 0xA1, 0x01, 0xC0],
            hidraw: 0,
            events: &[],
        }
        .create(root);

        let devices = enumerate_in(root, Path::new("/dev"));
        assert_eq!(devices.len(), 2, "{devices:?}");

        let u = &devices[0];
        assert_eq!(u.device_path, "/dev/hidraw3");
        assert_eq!(u.instance_id, usb_dir.to_string_lossy());
        assert_eq!(u.transport, Transport::Usb);
        assert!(!u.is_edge);
        assert_eq!(u.mac_address, None);
        assert_eq!(
            (
                u.input_report_len,
                u.output_report_len,
                u.feature_report_len
            ),
            (64, 48, 64)
        );

        let b = &devices[1];
        assert_eq!(b.device_path, "/dev/hidraw10");
        assert_eq!(b.instance_id, bt_dir.to_string_lossy());
        assert_eq!(b.transport, Transport::Bluetooth);
        assert!(b.is_edge);
        assert_eq!(b.product_id, DUALSENSE_EDGE_PID);
        assert_eq!(b.mac_address, Some([0xA1, 0xB2, 0xC3, 0xD4, 0xE5, 0xF6]));
        assert_eq!(
            (
                b.input_report_len,
                b.output_report_len,
                b.feature_report_len
            ),
            (78, 547, 64)
        );

        let again = inspect_hid_path_in(root, "/dev/hidraw10").unwrap();
        assert_eq!(again.instance_id, b.instance_id);
        assert!(inspect_hid_path_in(root, "/dev/hidraw0").is_none());
        assert!(inspect_hid_path_in(root, "/dev/hidraw99").is_none());
        assert!(matches!(
            probe_hidraw(root, "hidraw99", "/dev/hidraw99"),
            HidrawProbe::NotReady
        ));
        assert!(matches!(
            probe_hidraw(root, "hidraw0", "/dev/hidraw0"),
            HidrawProbe::Ignore
        ));

        remove_hidraw(root, 3);
        assert_eq!(enumerate_in(root, Path::new("/dev")).len(), 1);
    }

    #[test]
    fn virtual_and_non_gamepad_devices_are_skipped() {
        let tmp = TempDir::new("virt");
        let root = tmp.path();
        // DSMaster UHID virtual DualSense (USB bus, dsmaster-virtual phys, VDS serial).
        let vds = FakeHid {
            parent: UHID_PARENT,
            bus: BUS_USB,
            vendor: SONY_VID,
            product: DUALSENSE_PID,
            seq: 1,
            phys: VIRTUAL_PHYS,
            uniq: "DSMASTER-VDS-01",
            descriptor: HID_REPORT_DESCRIPTOR,
            hidraw: 1,
            events: &[(50, 20)],
        }
        .create(root);
        // Virtual device that only carries the phys marker but claims Bluetooth.
        FakeHid {
            parent: UHID_PARENT,
            bus: BUS_BLUETOOTH,
            vendor: SONY_VID,
            product: DUALSENSE_PID,
            seq: 2,
            phys: VIRTUAL_PHYS,
            uniq: "aa:bb:cc:dd:ee:ff",
            descriptor: DUALSENSE_BT_DESCRIPTOR,
            hidraw: 2,
            events: &[],
        }
        .create(root);
        // Unmarked non-Bluetooth UHID DualSense (e.g. another virtualiser).
        FakeHid {
            parent: UHID_PARENT,
            bus: BUS_USB,
            vendor: SONY_VID,
            product: DUALSENSE_PID,
            seq: 3,
            phys: "",
            uniq: "",
            descriptor: HID_REPORT_DESCRIPTOR,
            hidraw: 4,
            events: &[],
        }
        .create(root);
        // Real USB DualSense whose serial was registered dynamically as virtual.
        FakeHid {
            uniq: "ENUM-LINUX-DYN-77",
            ..usb(5, 5)
        }
        .create(root);
        // Sony DualSense VID/PID but a non-gamepad (vendor) top-level collection.
        FakeHid {
            descriptor: &[0x06, 0x00, 0xFF, 0x09, 0x01, 0xA1, 0x01, 0xC0],
            ..usb(6, 6)
        }
        .create(root);
        // An unsupported Sony peripheral.
        FakeHid {
            product: 0x0268,
            ..usb(8, 8)
        }
        .create(root);

        register_virtual_serial("ENUM-LINUX-DYN-77");
        let devices = enumerate_in(root, Path::new("/dev"));
        unregister_virtual_serial("ENUM-LINUX-DYN-77");
        assert!(devices.is_empty(), "{devices:?}");

        let ev = read_hid_uevent(&vds).unwrap();
        assert!(is_virtual_hid_device(root, &vds, &ev));
        // After unregistering, the formerly-dynamic serial device is physical again.
        assert_eq!(enumerate_in(root, Path::new("/dev")).len(), 1);
    }

    #[test]
    fn virtual_instance_check_uses_identifiers() {
        assert!(!is_virtual_dualsense_instance(""));
        assert!(is_virtual_dualsense_instance(
            "/sys/devices/virtual/misc/uhid/DSMASTER-VDS-02"
        ));
        assert!(!is_virtual_dualsense_instance(
            "/sys/devices/pci0000:00/0000:00:14.0/usb1/1-2/1-2:1.3/0003:054C:0CE6.0007"
        ));
    }
}
