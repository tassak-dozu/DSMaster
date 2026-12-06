//! Live end-to-end test of the Linux HID backend against a kernel-side DualSense created
//! through `/dev/uhid` (no physical controller needed).
//!
//! The fake controller uses the Bluetooth bus, exactly like BlueZ's default UHID backend,
//! so the kernel binds `hid-playstation` to it, udev applies the hidraw `uaccess` ACL, and
//! the code under test sees it as a physical Bluetooth DualSense. The test answers the
//! driver's feature-report requests (with Bluetooth CRCs) and records output reports.
//!
//! Ignored by default because it creates a system-visible input device and depends on udev
//! rules granting access to DualSense hidraw nodes (DSMaster's `70-dsmaster.rules`). Run with:
//! `cargo test hid::live -- --ignored --test-threads=1`

use std::os::fd::{AsRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, unbounded};

use super::linux_sys::{EVIOCGRAB, errno, open_raw};
use super::report_descriptor::tests::DUALSENSE_BT_DESCRIPTOR;
use super::{
    DualSenseDevice, DualSenseWriteHandle, HotPlugEvent, HotPlugMonitor, ReadOutcome,
    inspect_hid_path,
};
use crate::cloak::HidHideManager;
use crate::protocol::constants::{PS_INPUT_CRC32_SEED, crc32_with_seed};
use crate::protocol::{
    BtAudioRoute, DUALSENSE_PID, OutputState, SONY_VID, Transport, build_calibration_feature_05,
    build_firmware_feature_20, build_pairing_feature_09, encode_bt_speaker_report_35,
    encode_output_report,
};

const UHID_EVENT_SIZE: usize = 4380;
const UHID_DESTROY: u32 = 1;
const UHID_OUTPUT: u32 = 6;
const UHID_GET_REPORT: u32 = 9;
const UHID_GET_REPORT_REPLY: u32 = 10;
const UHID_CREATE2: u32 = 11;
const UHID_INPUT2: u32 = 12;
const UHID_SET_REPORT: u32 = 13;
const UHID_SET_REPORT_REPLY: u32 = 14;
const BUS_BLUETOOTH: u16 = 0x05;
const PS_FEATURE_CRC32_SEED: u8 = 0xA3;

const TEST_MAC: [u8; 6] = [0x02, 0xD5, 0x7E, 0x57, 0x00, 0x01];
const TEST_UNIQ: &str = "02:d5:7e:57:00:01";

fn uhid_write(fd: &OwnedFd, ev: &[u8; UHID_EVENT_SIZE]) {
    let n = unsafe { libc::write(fd.as_raw_fd(), ev.as_ptr().cast(), ev.len()) };
    assert_eq!(
        n as usize,
        UHID_EVENT_SIZE,
        "uhid write failed: errno {}",
        errno()
    );
}

fn put_u32(ev: &mut [u8], off: usize, v: u32) {
    ev[off..off + 4].copy_from_slice(&v.to_ne_bytes());
}

fn put_u16(ev: &mut [u8], off: usize, v: u16) {
    ev[off..off + 2].copy_from_slice(&v.to_ne_bytes());
}

fn with_feature_crc(mut buf: Vec<u8>) -> Vec<u8> {
    let n = buf.len();
    let crc = crc32_with_seed(PS_FEATURE_CRC32_SEED, &buf[..n - 4]);
    buf[n - 4..].copy_from_slice(&crc.to_le_bytes());
    buf
}

fn feature_reply(rnum: u8) -> Option<Vec<u8>> {
    match rnum {
        0x05 => Some(with_feature_crc(
            build_calibration_feature_05(None).to_vec(),
        )),
        0x09 => Some(with_feature_crc(
            build_pairing_feature_09(TEST_MAC).to_vec(),
        )),
        0x20 => Some(with_feature_crc(build_firmware_feature_20().to_vec())),
        _ => None,
    }
}

/// Kernel-side fake DualSense: answers GET/SET_REPORT and forwards output reports.
struct FakeDualSense {
    fd: Arc<OwnedFd>,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
    outputs: Receiver<Vec<u8>>,
}

impl FakeDualSense {
    fn create() -> Option<Self> {
        let fd = match open_raw(Path::new("/dev/uhid"), libc::O_RDWR | libc::O_NONBLOCK) {
            Ok(fd) => Arc::new(fd),
            Err(e) => {
                eprintln!("skipping: cannot open /dev/uhid: {e}");
                return None;
            }
        };
        let (tx, outputs) = unbounded();
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let fd = Arc::clone(&fd);
            let stop = Arc::clone(&stop);
            thread::spawn(move || responder(&fd, &stop, &tx))
        };

        let mut ev = [0u8; UHID_EVENT_SIZE];
        put_u32(&mut ev, 0, UHID_CREATE2);
        let u = 4;
        let name = b"DSMaster live-test DualSense";
        ev[u..u + name.len()].copy_from_slice(name);
        let phys = b"00:00:00:00:00:00";
        ev[u + 128..u + 128 + phys.len()].copy_from_slice(phys);
        ev[u + 192..u + 192 + TEST_UNIQ.len()].copy_from_slice(TEST_UNIQ.as_bytes());
        put_u16(&mut ev, u + 256, DUALSENSE_BT_DESCRIPTOR.len() as u16);
        put_u16(&mut ev, u + 258, BUS_BLUETOOTH);
        put_u32(&mut ev, u + 260, u32::from(SONY_VID));
        put_u32(&mut ev, u + 264, u32::from(DUALSENSE_PID));
        put_u32(&mut ev, u + 268, 0x0100);
        ev[u + 276..u + 276 + DUALSENSE_BT_DESCRIPTOR.len()]
            .copy_from_slice(DUALSENSE_BT_DESCRIPTOR);
        uhid_write(&fd, &ev);

        Some(Self {
            fd,
            stop,
            thread: Some(thread),
            outputs,
        })
    }

    /// Waits for an output report starting with `id` (other driver traffic is skipped).
    fn wait_output(&self, id: u8, timeout: Duration) -> Option<Vec<u8>> {
        let deadline = Instant::now() + timeout;
        while let Some(rem) = deadline.checked_duration_since(Instant::now()) {
            match self.outputs.recv_timeout(rem) {
                Ok(data) if data.first() == Some(&id) => return Some(data),
                Ok(_) => continue,
                Err(_) => return None,
            }
        }
        None
    }

    fn destroy(&mut self) {
        let mut ev = [0u8; UHID_EVENT_SIZE];
        put_u32(&mut ev, 0, UHID_DESTROY);
        let _ = unsafe { libc::write(self.fd.as_raw_fd(), ev.as_ptr().cast(), ev.len()) };
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        // UHID teardown is asynchronous; wait until the kernel has really removed the device
        // so a following test can reuse TEST_MAC (hid-playstation rejects duplicate MACs).
        let deadline = Instant::now() + Duration::from_secs(3);
        while fake_still_present() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for FakeDualSense {
    fn drop(&mut self) {
        self.destroy();
    }
}

/// Injects a CRC-valid Bluetooth `0x31` input report with the given L2 analog value.
fn send_input_0x31(uhid: &OwnedFd, counter: u8, l2: u8) -> [u8; 78] {
    let mut report = [0u8; 78];
    report[0] = 0x31;
    report[2..6].fill(0x80); // sticks centred
    report[6] = l2;
    report[8] = counter;
    report[9] = 0x08; // d-pad neutral
    send_bt_report(uhid, report)
}

fn send_bt_report(uhid: &OwnedFd, mut report: [u8; 78]) -> [u8; 78] {
    let crc = crc32_with_seed(PS_INPUT_CRC32_SEED, &report[..74]);
    report[74..78].copy_from_slice(&crc.to_le_bytes());
    let mut ev = [0u8; UHID_EVENT_SIZE];
    put_u32(&mut ev, 0, UHID_INPUT2);
    put_u16(&mut ev, 4, report.len() as u16);
    ev[6..6 + report.len()].copy_from_slice(&report);
    uhid_write(uhid, &ev);
    report
}

/// `true` while any HID device with our test MAC as `HID_UNIQ` is still registered.
fn fake_still_present() -> bool {
    let needle = format!("HID_UNIQ={TEST_UNIQ}");
    std::fs::read_dir("/sys/bus/hid/devices")
        .map(|entries| {
            entries.flatten().any(|e| {
                std::fs::read_to_string(e.path().join("uevent"))
                    .is_ok_and(|u| u.lines().any(|l| l.eq_ignore_ascii_case(&needle)))
            })
        })
        .unwrap_or(false)
}

fn responder(fd: &OwnedFd, stop: &AtomicBool, outputs: &Sender<Vec<u8>>) {
    let mut ev = [0u8; UHID_EVENT_SIZE];
    while !stop.load(Ordering::Acquire) {
        let mut pfd = [libc::pollfd {
            fd: fd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        }];
        if unsafe { libc::poll(pfd.as_mut_ptr(), 1, 50) } <= 0 {
            continue;
        }
        let n = unsafe { libc::read(fd.as_raw_fd(), ev.as_mut_ptr().cast(), ev.len()) };
        if n < 4 {
            continue;
        }
        let ty = u32::from_ne_bytes([ev[0], ev[1], ev[2], ev[3]]);
        match ty {
            UHID_OUTPUT => {
                let size = u16::from_ne_bytes([ev[4 + 4096], ev[4 + 4097]]) as usize;
                let _ = outputs.send(ev[4..4 + size.min(4096)].to_vec());
            }
            UHID_GET_REPORT => {
                let id = u32::from_ne_bytes([ev[4], ev[5], ev[6], ev[7]]);
                let rnum = ev[8];
                let mut reply = [0u8; UHID_EVENT_SIZE];
                put_u32(&mut reply, 0, UHID_GET_REPORT_REPLY);
                put_u32(&mut reply, 4, id);
                match feature_reply(rnum) {
                    Some(data) => {
                        put_u16(&mut reply, 10, data.len() as u16);
                        reply[12..12 + data.len()].copy_from_slice(&data);
                    }
                    None => put_u16(&mut reply, 8, libc::EIO as u16),
                }
                uhid_write(fd, &reply);
            }
            UHID_SET_REPORT => {
                let id = u32::from_ne_bytes([ev[4], ev[5], ev[6], ev[7]]);
                let mut reply = [0u8; UHID_EVENT_SIZE];
                put_u32(&mut reply, 0, UHID_SET_REPORT_REPLY);
                put_u32(&mut reply, 4, id);
                uhid_write(fd, &reply);
            }
            _ => {}
        }
    }
}

/// Tries to grab an evdev node from a second descriptor; `EBUSY` means someone holds it.
fn grab_probe(path: &Path) -> Result<(), i32> {
    let fd = open_raw(path, libc::O_RDONLY | libc::O_NONBLOCK)
        .map_err(|e| e.raw_os_error().unwrap_or(libc::EIO))?;
    let one: libc::c_int = 1;
    if unsafe { libc::ioctl(fd.as_raw_fd(), EVIOCGRAB as _, one) } != 0 {
        return Err(errno());
    }
    Ok(())
}

/// Live tests share `TEST_MAC` (hid-playstation rejects duplicate controller MACs) and
/// system-wide hot-plug events, so they must not run concurrently.
static LIVE_TEST_LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

/// Driver compatibility test. Run with DSMaster closed so every output comes from the kernel.
#[test]
#[ignore = "requires hid-playstation with Bluetooth microphone packet support"]
fn live_driver_passes_mic_packets_without_toggling_hardware_mute() {
    let _serial = LIVE_TEST_LOCK.lock();
    let fake = FakeDualSense::create().expect("writable /dev/uhid");
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut dev = loop {
        if let Some(info) = super::enumerate_dualsense_devices()
            .unwrap()
            .into_iter()
            .find(|d| d.mac_address == Some(TEST_MAC))
            && let Ok(device) = DualSenseDevice::open(info)
        {
            break device;
        }
        assert!(Instant::now() < deadline, "test controller did not bind");
        thread::sleep(Duration::from_millis(20));
    };
    let mut report = send_input_0x31(&fake.fd, 0, 0);
    // The same bit is a mute button in a state report and arbitrary Opus data in a mic report.
    report[1] = 0x02;
    report[11] = 0x04;
    while fake.outputs.try_recv().is_ok() {}
    let expected = send_bt_report(&fake.fd, report);
    let deadline = Instant::now() + Duration::from_secs(1);
    loop {
        if let ReadOutcome::Report(data) = dev.read_report(100).unwrap()
            && data == expected
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "mic packet did not reach hidraw intact"
        );
    }
    let mute_command = |r: &Vec<u8>| r.len() == 78 && r[0] == 0x31 && r[4] & 1 != 0;
    thread::sleep(Duration::from_millis(100));
    assert!(
        !fake.outputs.try_iter().any(|r| mute_command(&r)),
        "kernel issued a mute LED command for an audio packet"
    );
    send_input_0x31(&fake.fd, 1, 0);
    report[1] = 0x01;
    send_bt_report(&fake.fd, report);
    let deadline = Instant::now() + Duration::from_secs(1);
    loop {
        let r = fake
            .outputs
            .recv_deadline(deadline)
            .expect("real mute button did not produce a hardware command");
        if mute_command(&r) {
            assert_eq!(r[11], 1, "real mute button lights the LED");
            break;
        }
    }
}

#[test]
#[ignore = "creates a system-visible UHID DualSense; run manually"]
fn live_uhid_dualsense_end_to_end() {
    let _serial = LIVE_TEST_LOCK.lock();
    let monitor = HotPlugMonitor::new().unwrap();
    let Some(mut fake) = FakeDualSense::create() else {
        return;
    };

    // 1. Hot-plug: Arrived only once the node is accessible.
    let t0 = Instant::now();
    let path = loop {
        match monitor.receiver().recv_timeout(Duration::from_secs(5)) {
            Ok(HotPlugEvent::Arrived(p)) => {
                if inspect_hid_path(&p).is_some_and(|i| i.mac_address == Some(TEST_MAC)) {
                    break p;
                }
            }
            Ok(_) => {}
            Err(_) => panic!("no Arrived event for the UHID DualSense"),
        }
    };
    eprintln!("Arrived {path} after {:?}", t0.elapsed());
    assert!(path.starts_with("/dev/hidraw"));

    // 2. Enumeration / inspection.
    let info = inspect_hid_path(&path).unwrap();
    eprintln!("{info:?}");
    assert_eq!(info.transport, Transport::Bluetooth);
    assert_eq!(info.input_report_len, 78);
    assert_eq!(info.output_report_len, 547);
    assert_eq!(info.feature_report_len, 64);
    assert!(
        info.instance_id
            .starts_with("/sys/devices/virtual/misc/uhid/0005:054C:0CE6.")
    );
    assert!(
        super::enumerate_dualsense_devices()
            .unwrap()
            .iter()
            .any(|d| d.device_path == path)
    );

    // 3. Device: features, read, write lengths, cancel.
    let mut dev = DualSenseDevice::open(info.clone()).unwrap();
    assert_eq!(dev.read_feature_pairing_mac(), Some(TEST_MAC));
    assert!(dev.read_feature_firmware_info().is_some());
    assert!(dev.read_feature_calibration().unwrap().is_some());
    assert!(dev.raw_calibration_05().is_some());

    // Drain anything queued, then read an injected report. The kernel drops input reports
    // while the driver is still (re)binding, so inject until one arrives.
    while let Ok(ReadOutcome::Report(_)) = dev.read_report(0) {}
    let mut sent = Vec::new();
    let got = (0..10u8).find_map(|i| {
        sent.push(send_input_0x31(&fake.fd, i, 0));
        match dev.read_report(200).unwrap() {
            ReadOutcome::Report(bytes) => Some(bytes.to_vec()),
            _ => None,
        }
    });
    let got = got.expect("no injected input report was read");
    assert!(sent.iter().any(|r| r[..] == got[..]), "unexpected report");
    assert!(matches!(dev.read_report(20).unwrap(), ReadOutcome::Timeout));

    while fake.outputs.try_recv().is_ok() {}
    let state = OutputState {
        update_lightbar: true,
        lightbar_rgb: [1, 2, 3],
        ..Default::default()
    };
    encode_output_report(&state, Transport::Bluetooth, 1, dev.write_buf_mut()).unwrap();
    dev.write_report(100).unwrap();
    let out = fake.wait_output(0x31, Duration::from_secs(2)).unwrap();
    assert_eq!(
        out.len(),
        78,
        "BT 0x31 must be written with its declared size"
    );

    let mut wh = DualSenseWriteHandle::open(&path, info.output_report_len).unwrap();
    encode_bt_speaker_report_35(
        0,
        0,
        48,
        false,
        BtAudioRoute::Speaker,
        &[0u8; 200],
        wh.write_buf_mut(),
    )
    .unwrap();
    wh.write_report(100).unwrap();
    let out = fake.wait_output(0x35, Duration::from_secs(2)).unwrap();
    assert_eq!(
        out.len(),
        334,
        "BT 0x35 must be written with its declared size"
    );

    let cancel = dev.cancel_handle();
    let waker = thread::spawn(move || {
        thread::sleep(Duration::from_millis(50));
        cancel.cancel();
    });
    assert!(matches!(
        dev.read_report(u32::MAX).unwrap(),
        ReadOutcome::Cancelled
    ));
    waker.join().unwrap();

    // 4. Cloak. The touchpad node is already held by `dev`'s TouchpadGrab (and a running
    // DSMaster instance may grab the fake controller too), so let things settle and check only
    // the nodes that are free.
    thread::sleep(Duration::from_secs(1));
    let free_nodes: Vec<PathBuf> = std::fs::read_dir(Path::new(&info.instance_id).join("input"))
        .into_iter()
        .flatten()
        .flatten()
        .flat_map(|input| {
            std::fs::read_dir(input.path())
                .into_iter()
                .flatten()
                .flatten()
        })
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n.starts_with("event"))
        .map(|n| Path::new("/dev/input").join(n))
        .filter(|p| grab_probe(p) != Err(libc::EBUSY))
        .collect();
    eprintln!("free evdev nodes: {free_nodes:?}");
    if free_nodes.is_empty() {
        eprintln!(
            "all evdev nodes are held by another program (running DSMaster?); skipping cloak"
        );
    }
    let cloak = HidHideManager::new();
    let ids = vec![info.instance_id.clone()];
    // evdev ACLs may land slightly after the hidraw node; allow a short settle time.
    let deadline = Instant::now() + Duration::from_secs(3);
    while let Err(e) = cloak.sync_cloaked(true, &ids) {
        if free_nodes.is_empty() {
            break;
        }
        assert!(Instant::now() < deadline, "cloak failed: {e}");
        thread::sleep(Duration::from_millis(100));
    }
    for p in &free_nodes {
        assert_eq!(
            grab_probe(p),
            Err(libc::EBUSY),
            "{} not cloaked",
            p.display()
        );
    }
    cloak.sync_cloaked(false, &[]).unwrap();
    for p in &free_nodes {
        assert_ne!(
            grab_probe(p),
            Err(libc::EBUSY),
            "{} still grabbed",
            p.display()
        );
    }
    drop(cloak);

    // 5. Removal: Disconnected on the open handle, Removed from hot-plug.
    // (`dev` is cancelled, so read through a fresh handle.)
    drop(wh);
    let mut dev2 = DualSenseDevice::open(info.clone()).unwrap();
    fake.destroy();
    let deadline = Instant::now() + Duration::from_secs(3);
    while !matches!(dev2.read_report(500).unwrap(), ReadOutcome::Disconnected) {
        assert!(
            Instant::now() < deadline,
            "expected Disconnected after UHID destroy"
        );
    }
    // Writes are asynchronous: the failure of a queued write surfaces on a later call.
    let deadline = Instant::now() + Duration::from_secs(1);
    let mut write_failed = false;
    while Instant::now() < deadline {
        if dev.write_report(50).is_err() {
            write_failed = true;
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert!(write_failed, "writes to a removed device must fail");
    let removed = loop {
        match monitor.receiver().recv_timeout(Duration::from_secs(3)) {
            Ok(HotPlugEvent::Removed(p)) if p == path => break true,
            Ok(_) => {}
            Err(_) => break false,
        }
    };
    assert!(removed, "no Removed event for {path}");
}

/// Full pipeline on the real kernel stack: a fake *physical* Bluetooth DualSense (UHID +
/// hid-playstation) is picked up by the real [`crate::engine::Engine`], its input flows through
/// processing into a uinput virtual Xbox 360 pad, and output reports (lightbar etc.) come back
/// at the declared 78-byte `0x31` length. Only the L2 trigger is driven, so nothing that a
/// desktop or Steam would act on is ever pressed. Real controllers that are connected get
/// their own sessions and pads; the test only looks at the fake one's.
#[test]
#[ignore = "live: needs writable /dev/uhid + /dev/uinput and hid-playstation"]
fn live_engine_bt_dualsense_to_virtual_xbox360() {
    let _serial = LIVE_TEST_LOCK.lock();
    use crate::emu::EmulationMode;
    use crate::engine::{AppConfig, Engine};

    fn x360_event_nodes() -> Vec<PathBuf> {
        let devices = std::fs::read_to_string("/proc/bus/input/devices").unwrap_or_default();
        devices
            .split("\n\n")
            .filter(|b| {
                b.contains("Name=\"Microsoft X-Box 360 pad\"")
                    && b.contains("Vendor=045e Product=028e")
            })
            .filter_map(|block| {
                let handlers = block.lines().find_map(|l| l.strip_prefix("H: Handlers="))?;
                let ev = handlers
                    .split_whitespace()
                    .find(|h| h.starts_with("event"))?;
                Some(Path::new("/dev/input").join(ev))
            })
            .collect()
    }

    /// `EVIOCGABS(abs)`: reads the current value of one absolute axis.
    fn abs_value(node: &Path, abs: u8) -> Option<i32> {
        let fd = open_raw(node, libc::O_RDONLY | libc::O_NONBLOCK).ok()?;
        let mut info = [0i32; 6];
        let req = (2u64 << 30) | (24u64 << 16) | ((b'E' as u64) << 8) | (0x40 + abs as u64);
        let rc = unsafe { libc::ioctl(fd.as_raw_fd(), req as _, info.as_mut_ptr()) };
        (rc == 0).then_some(info[0])
    }

    let _ = tracing_subscriber::fmt()
        .with_test_writer()
        .with_env_filter("dsmaster=debug")
        .try_init();
    let before = x360_event_nodes();
    let Some(fake) = FakeDualSense::create() else {
        return;
    };
    // Wait until the fake controller is enumerable (driver bound, ACL applied).
    let deadline = Instant::now() + Duration::from_secs(5);
    while !super::enumerate_dualsense_devices()
        .unwrap()
        .iter()
        .any(|d| d.mac_address == Some(TEST_MAC))
    {
        assert!(
            Instant::now() < deadline,
            "fake DualSense never became enumerable"
        );
        thread::sleep(Duration::from_millis(50));
    }

    let mut cfg = AppConfig::default();
    cfg.cloak_physical = false;
    cfg.active_settings_mut().emulation = EmulationMode::Xbox360;
    let mut engine = Engine::start(cfg).expect("engine starts");

    // Stream input at ~250 Hz with L2 at 200 while we observe.
    let stop = Arc::new(AtomicBool::new(false));
    let feeder = {
        let stop = Arc::clone(&stop);
        let fd = Arc::clone(&fake.fd);
        thread::spawn(move || {
            let mut counter = 0u8;
            while !stop.load(Ordering::Acquire) {
                send_input_0x31(&fd, counter, 200);
                counter = counter.wrapping_add(1);
                thread::sleep(Duration::from_millis(4));
            }
        })
    };

    // 1. The engine opened the controller and parses its input.
    let deadline = Instant::now() + Duration::from_secs(5);
    let snap = loop {
        let fake_snap = engine
            .telemetry_handles()
            .iter()
            .map(|t| t.read())
            .find(|s| s.active && s.mac_address == TEST_MAC && s.l2_analog >= 150);
        if let Some(s) = fake_snap {
            break s;
        }
        assert!(
            Instant::now() < deadline,
            "engine never reported live L2 input"
        );
        thread::sleep(Duration::from_millis(20));
    };
    eprintln!(
        "telemetry: transport={:?} emulation={:?} l2={} polling={:.0} Hz mac={:02x?}",
        snap.transport, snap.emulation, snap.l2_analog, snap.polling_hz, snap.mac_address
    );
    assert_eq!(snap.transport, Transport::Bluetooth);

    // 2. A new virtual Xbox 360 pad mirrors L2 on ABS_Z.
    let deadline = Instant::now() + Duration::from_secs(3);
    let (node, z) = loop {
        let hit = x360_event_nodes()
            .into_iter()
            .filter(|n| !before.contains(n))
            .find_map(|n| abs_value(&n, 0x02).filter(|&z| z >= 150).map(|z| (n, z)));
        if let Some(hit) = hit {
            break hit;
        }
        assert!(
            Instant::now() < deadline,
            "no virtual Xbox 360 pad followed L2 on ABS_Z"
        );
        thread::sleep(Duration::from_millis(20));
    };
    eprintln!("virtual Xbox 360 pad {} ABS_Z={z}", node.display());

    // 3. Output reports reach the controller at the declared Bluetooth length.
    let out = fake
        .wait_output(0x31, Duration::from_secs(3))
        .expect("engine sent no 0x31 output report");
    assert_eq!(out.len(), 78, "BT output report must be exactly 78 bytes");

    stop.store(true, Ordering::Release);
    let _ = feeder.join();
    engine.shutdown();
    drop(fake);

    // 4. Shutdown removes the virtual pads.
    let deadline = Instant::now() + Duration::from_secs(3);
    while x360_event_nodes().iter().any(|n| !before.contains(n)) {
        assert!(
            Instant::now() < deadline,
            "virtual Xbox 360 pad survived shutdown"
        );
        thread::sleep(Duration::from_millis(20));
    }
}
