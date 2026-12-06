//! Live end-to-end checks against the running kernel / sound server. Ignored by default;
//! run with `cargo test emu::vigem::live_tests -- --ignored --nocapture --test-threads=1`.
//!
//! They need writable `/dev/uinput` + `/dev/uhid`, `hid-playstation`, and a PulseAudio or
//! PipeWire-pulse server. Every created device / module is removed again when a test ends.

use std::fs;
use std::os::fd::{AsRawFd, OwnedFd};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::{Duration, Instant};

use super::sys::{self, IOC_READ, IOC_WRITE, ioc, ioctl_ptr, read_record, write_record};
use super::x360::{
    EV_ABS, EV_FF, EV_KEY, InputEvent, XPAD_NAME, Xbox360Target, input_event, rumble_effect,
};
use super::{VigemClient, ds4::DualShock4Target};
use crate::emu::VirtualController;
use crate::emu::audio_device::{SharedAudioBridge, VirtualAudioDevice, VirtualAudioMode};
use crate::emu::dualsense::{UsbipDualSenseTarget, VirtualDualSenseConfig};
use crate::emu::mapping::{XINPUT_GAMEPAD_A, XINPUT_GAMEPAD_DPAD_DOWN};
use crate::emu::vigem::ioctl::XusbReport;
use crate::engine::processing::ProcessedInput;
use crate::hid::enumerate::is_registered_virtual_serial;
use crate::protocol::input::TouchPoint;
use crate::protocol::{
    BatteryStatus, DPad, DualSenseButtons, RawInputState, encode_usb_input_report,
};

const BTN_SOUTH: u16 = 0x130;
const ABS_Y: u16 = 0x01;

#[derive(Debug, Default, Clone)]
struct ProcInputDev {
    name: String,
    phys: String,
    uniq: String,
    sysfs: String,
    handlers: Vec<String>,
}

impl ProcInputDev {
    fn event_node(&self) -> Option<String> {
        self.handlers
            .iter()
            .find(|h| h.starts_with("event"))
            .map(|h| format!("/dev/input/{h}"))
    }
}

fn proc_input_devices() -> Vec<ProcInputDev> {
    let text = fs::read_to_string("/proc/bus/input/devices").unwrap_or_default();
    let mut out = Vec::new();
    for block in text.split("\n\n") {
        let mut d = ProcInputDev::default();
        for line in block.lines() {
            let val = |p: &str| line.strip_prefix(p).map(|v| v.trim_matches('"').to_owned());
            if let Some(v) = val("N: Name=") {
                d.name = v;
            } else if let Some(v) = val("P: Phys=") {
                d.phys = v;
            } else if let Some(v) = val("U: Uniq=") {
                d.uniq = v;
            } else if let Some(v) = val("S: Sysfs=") {
                d.sysfs = v;
            } else if let Some(v) = val("H: Handlers=") {
                d.handlers = v.split_whitespace().map(str::to_owned).collect();
            }
        }
        if !d.name.is_empty() {
            out.push(d);
        }
    }
    out
}

fn wait_for<T>(timeout: Duration, mut f: impl FnMut() -> Option<T>) -> Option<T> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(v) = f() {
            return Some(v);
        }
        if Instant::now() >= deadline {
            return None;
        }
        thread::sleep(Duration::from_millis(10));
    }
}

fn find_input(name: &str, phys: &str) -> Option<ProcInputDev> {
    proc_input_devices()
        .into_iter()
        .find(|d| d.name == name && d.phys == phys)
}

/// Input devices created by a HID driver for the HID device at `hid_dir` (`hid-playstation`
/// leaves `phys` empty, so they are matched by their sysfs parent instead).
fn inputs_under(hid_dir: &std::path::Path) -> Vec<ProcInputDev> {
    let base = hid_dir.file_name().unwrap().to_string_lossy().into_owned();
    proc_input_devices()
        .into_iter()
        .filter(|d| {
            d.sysfs.starts_with("/devices/virtual/") && d.sysfs.contains(&format!("/{base}/input/"))
        })
        .collect()
}

/// Opens an evdev node once udev has applied its ACL.
fn open_evdev(node: &str) -> OwnedFd {
    wait_for(Duration::from_secs(3), || sys::open_rw_nonblock(node).ok())
        .unwrap_or_else(|| panic!("cannot open {node}"))
}

fn read_events(fd: &OwnedFd, timeout: Duration) -> Vec<InputEvent> {
    let deadline = Instant::now() + timeout;
    let mut all = Vec::new();
    let mut evs = [input_event(0, 0, 0); 64];
    while Instant::now() < deadline {
        // SAFETY: plain-data buffer.
        let buf = unsafe {
            std::slice::from_raw_parts_mut(evs.as_mut_ptr().cast::<u8>(), size_of_val(&evs))
        };
        match read_record(fd.as_raw_fd(), buf) {
            Ok(Some(n)) if n > 0 => all.extend_from_slice(&evs[..n / size_of::<InputEvent>()]),
            _ => thread::sleep(Duration::from_millis(5)),
        }
    }
    all
}

fn evdev_name(fd: &OwnedFd) -> String {
    let mut buf = [0u8; 256];
    ioctl_ptr(fd.as_raw_fd(), ioc(IOC_READ, b'E', 0x06, 256), &mut buf).unwrap();
    let end = buf.iter().position(|&b| b == 0).unwrap_or(0);
    String::from_utf8_lossy(&buf[..end]).into_owned()
}

fn evdev_id(fd: &OwnedFd) -> [u16; 4] {
    let mut id = [0u16; 4];
    ioctl_ptr(fd.as_raw_fd(), ioc(IOC_READ, b'E', 0x02, 8), &mut id).unwrap();
    id
}

/// `[value, min, max, fuzz, flat, resolution]`
fn evdev_absinfo(fd: &OwnedFd, code: u16) -> [i32; 6] {
    let mut info = [0i32; 6];
    ioctl_ptr(
        fd.as_raw_fd(),
        ioc(IOC_READ, b'E', 0x40 + code as u32, 24),
        &mut info,
    )
    .unwrap();
    info
}

fn evdev_effects_max(fd: &OwnedFd) -> i32 {
    let mut n: libc::c_int = 0;
    ioctl_ptr(fd.as_raw_fd(), ioc(IOC_READ, b'E', 0x84, 4), &mut n).unwrap();
    n
}

fn evdev_upload_rumble(fd: &OwnedFd, id: i16, strong: u16, weak: u16, length_ms: u16) -> i16 {
    let mut effect = rumble_effect(id, strong, weak, length_ms);
    ioctl_ptr(
        fd.as_raw_fd(),
        ioc(IOC_WRITE, b'E', 0x80, size_of::<libc::ff_effect>()),
        &mut effect,
    )
    .expect("EVIOCSFF");
    effect.id
}

fn evdev_write(fd: &OwnedFd, kind: u16, code: u16, value: i32) {
    let ev = input_event(kind, code, value);
    // SAFETY: plain-data struct viewed as bytes.
    let bytes = unsafe {
        std::slice::from_raw_parts(
            (&ev as *const InputEvent).cast::<u8>(),
            size_of::<InputEvent>(),
        )
    };
    write_record(fd.as_raw_fd(), bytes).expect("evdev write");
}

/// `(sysfs dir, bound driver)` of the UHID device with the given IDs and DSMaster's phys.
fn find_hid_device(vid: u16, pid: u16) -> Option<(PathBuf, Option<String>)> {
    let want = format!("HID_ID=0003:{:08X}:{:08X}", vid, pid);
    for entry in fs::read_dir("/sys/bus/hid/devices").ok()?.flatten() {
        let path = entry.path();
        let uevent = fs::read_to_string(path.join("uevent")).unwrap_or_default();
        if uevent.lines().any(|l| l == want)
            && uevent.lines().any(|l| l == "HID_PHYS=dsmaster-virtual")
        {
            let driver = fs::read_link(path.join("driver"))
                .ok()
                .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()));
            return Some((fs::canonicalize(&path).unwrap_or(path), driver));
        }
    }
    None
}

fn hidraw_node(hid_dir: &PathBuf) -> Option<String> {
    let entry = fs::read_dir(hid_dir.join("hidraw"))
        .ok()?
        .flatten()
        .next()?;
    Some(format!("/dev/{}", entry.file_name().to_string_lossy()))
}

fn neutral_processed() -> ProcessedInput {
    ProcessedInput {
        raw_left_x: 128,
        raw_left_y: 128,
        raw_right_x: 128,
        raw_right_y: 128,
        left_x: 128,
        left_y: 128,
        right_x: 128,
        right_y: 128,
        l2_analog: 0,
        r2_analog: 0,
        seq_number: 0,
        dpad: DPad::Center,
        buttons: DualSenseButtons::empty(),
        gyro: [0; 3],
        accel: [0, 8192, 0],
        calibrated_gyro: [0; 3],
        sensor_timestamp: 0,
        touch: [TouchPoint::default(); 2],
        battery_percent: 100,
        battery_status: BatteryStatus::Full,
        headphone_connected: false,
        mic_connected: false,
        mic_muted_hw: false,
    }
}

#[test]
#[ignore = "live: needs writable /dev/uinput"]
fn live_x360_uinput_device_input_and_rumble() {
    let client = VigemClient::connect().expect("uinput accessible");
    let mut target = Xbox360Target::new(&client).expect("create x360");
    let dev = wait_for(Duration::from_secs(2), || {
        find_input(XPAD_NAME, "dsmaster-virtual")
    })
    .expect("xpad-like input device listed in /proc/bus/input/devices");
    println!("x360: /proc/bus/input/devices entry: {dev:?}");
    println!(
        "x360: sysfs dir via UI_GET_SYSNAME: {:?}",
        target.sys_input_dir()
    );
    let node = dev.event_node().expect("event handler");
    let fd = open_evdev(&node);
    assert_eq!(evdev_name(&fd), XPAD_NAME);
    assert_eq!(evdev_id(&fd), [0x0003, 0x045E, 0x028E, 0x0110]);
    assert_eq!(evdev_absinfo(&fd, 0x00)[1..5], [-32768, 32767, 16, 128]);
    assert_eq!(evdev_absinfo(&fd, 0x02)[1..5], [0, 255, 0, 0]);
    assert_eq!(evdev_absinfo(&fd, 0x10)[1..5], [-1, 1, 0, 0]);
    assert_eq!(evdev_effects_max(&fd), 16);
    let udev = Command::new("udevadm")
        .args(["info", "--query=property", &format!("--name={node}")])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    let joystick = udev.lines().any(|l| l == "ID_INPUT_JOYSTICK=1");
    println!("x360: {node} ID_INPUT_JOYSTICK={joystick}");

    // Input: A + D-pad down, left stick fully up (XInput +32767 -> evdev -32768).
    let _ = read_events(&fd, Duration::from_millis(20));
    target
        .submit_raw(XusbReport {
            buttons: XINPUT_GAMEPAD_A | XINPUT_GAMEPAD_DPAD_DOWN,
            thumb_ly: 32767,
            left_trigger: 200,
            ..Default::default()
        })
        .unwrap();
    let evs = read_events(&fd, Duration::from_millis(50));
    println!(
        "x360: events after submit: {:?}",
        evs.iter()
            .map(|e| (e.type_, e.code, e.value))
            .collect::<Vec<_>>()
    );
    assert!(
        evs.iter()
            .any(|e| e.type_ == EV_KEY && e.code == BTN_SOUTH && e.value == 1)
    );
    assert!(
        evs.iter()
            .any(|e| e.type_ == EV_ABS && e.code == ABS_Y && e.value == -32768)
    );
    assert!(
        evs.iter()
            .any(|e| e.type_ == EV_ABS && e.code == 0x11 && e.value == 1)
    );
    assert!(
        evs.iter()
            .any(|e| e.type_ == EV_ABS && e.code == 0x02 && e.value == 200)
    );
    // Unchanged report: no events at all.
    target
        .submit_raw(XusbReport {
            buttons: XINPUT_GAMEPAD_A | XINPUT_GAMEPAD_DPAD_DOWN,
            thumb_ly: 32767,
            left_trigger: 200,
            ..Default::default()
        })
        .unwrap();
    assert!(read_events(&fd, Duration::from_millis(30)).is_empty());

    // Rumble through the evdev FF API (what SDL / Wine do).
    assert_eq!(target.poll_feedback(), None);
    let id = evdev_upload_rumble(&fd, -1, 0xC000, 0x4000, 200);
    println!("x360: uploaded rumble effect id {id}");
    evdev_write(&fd, EV_FF, id as u16, 1);
    let fb = wait_for(Duration::from_secs(1), || target.poll_feedback()).expect("rumble feedback");
    println!("x360: feedback after play: {fb:?}");
    assert_eq!(fb.rumble, Some((0xC0, 0x40)));
    let stop =
        wait_for(Duration::from_secs(1), || target.poll_feedback()).expect("expiry feedback");
    println!("x360: feedback after replay.length expiry: {stop:?}");
    assert_eq!(stop.rumble, Some((0, 0)));

    // Update a playing infinite effect in place, then remove it by closing the fd.
    let id = evdev_upload_rumble(&fd, id, 0xFFFF, 0x0000, 0);
    evdev_write(&fd, EV_FF, id as u16, 1);
    let fb = wait_for(Duration::from_secs(1), || target.poll_feedback()).unwrap();
    assert_eq!(fb.rumble, Some((0xFF, 0x00)));
    evdev_upload_rumble(&fd, id, 0x8000, 0x8000, 0);
    let fb = wait_for(Duration::from_secs(1), || target.poll_feedback()).unwrap();
    assert_eq!(fb.rumble, Some((0x80, 0x80)));
    drop(fd); // input core erases this client's effects
    let fb = wait_for(Duration::from_secs(1), || target.poll_feedback()).unwrap();
    println!("x360: feedback after evdev close (effects flushed): {fb:?}");
    assert_eq!(fb.rumble, Some((0, 0)));

    drop(target);
    assert!(
        wait_for(Duration::from_secs(2), || find_input(
            XPAD_NAME,
            "dsmaster-virtual"
        )
        .is_none()
        .then_some(()))
        .is_some(),
        "device removed on drop"
    );
}

#[test]
#[ignore = "live: needs writable /dev/uhid and hid-playstation"]
fn live_ds4_uhid_binds_hid_playstation() {
    let client = VigemClient::connect().expect("uinput accessible");
    let mut target = DualShock4Target::new(&client).expect("create ds4");
    let (dir, driver) = wait_for(Duration::from_secs(3), || {
        find_hid_device(0x054C, 0x09CC).filter(|(_, d)| d.is_some())
    })
    .expect("hid device bound");
    println!("ds4: hid device {} driver {:?}", dir.display(), driver);
    assert_eq!(driver.as_deref(), Some("playstation"));
    println!("ds4: hidraw node {:?}", hidraw_node(&dir));

    let name = "Sony Interactive Entertainment Wireless Controller";
    let pad = wait_for(Duration::from_secs(2), || {
        inputs_under(&dir).into_iter().find(|d| d.name == name)
    })
    .expect("ds4 gamepad evdev");
    for d in inputs_under(&dir) {
        println!("ds4: input device {d:?}");
    }
    assert!(pad.uniq.starts_with("02:44:53:34:"));

    let fd = open_evdev(&pad.event_node().unwrap());
    let _ = read_events(&fd, Duration::from_millis(20));
    let mut input = neutral_processed();
    input.buttons = DualSenseButtons::CROSS;
    input.left_y = 0;
    for _ in 0..3 {
        target.submit(&input).unwrap();
        thread::sleep(Duration::from_millis(4));
    }
    let evs = read_events(&fd, Duration::from_millis(50));
    println!(
        "ds4: events {:?}",
        evs.iter()
            .map(|e| (e.type_, e.code, e.value))
            .collect::<Vec<_>>()
    );
    assert!(
        evs.iter()
            .any(|e| e.type_ == EV_KEY && e.code == BTN_SOUTH && e.value == 1)
    );
    assert!(
        evs.iter()
            .any(|e| e.type_ == EV_ABS && e.code == ABS_Y && e.value == 0)
    );

    let probe_fb = target.poll_feedback();
    println!("ds4: feedback pending right after probe (lightbar must be suppressed): {probe_fb:?}");
    assert!(probe_fb.is_none_or(|f| f.lightbar_rgb.is_none()));

    let id = evdev_upload_rumble(&fd, -1, 0xC000, 0x4000, 0);
    evdev_write(&fd, EV_FF, id as u16, 1);
    let fb = wait_for(Duration::from_secs(1), || {
        target.poll_feedback().filter(|f| f.rumble.is_some())
    })
    .expect("ds4 rumble feedback");
    println!("ds4: feedback after evdev rumble: {fb:?}");
    assert_eq!(fb.rumble, Some((0xC0, 0x40)));
    evdev_write(&fd, EV_FF, id as u16, 0);
    drop(fd);
    drop(target);
    assert!(
        wait_for(Duration::from_secs(2), || find_hid_device(0x054C, 0x09CC)
            .is_none()
            .then_some(()))
        .is_some()
    );
}

#[test]
#[ignore = "live: needs writable /dev/uhid and hid-playstation"]
fn live_dualsense_uhid_binds_hid_playstation() {
    let serial = "DSMASTER-VDS-LIVE".to_owned();
    let mac = [0x02, 0x44, 0x53, 0x4D, 0xEE, 0x01];
    let mut target = UsbipDualSenseTarget::spawn(VirtualDualSenseConfig {
        serial_tag: serial.clone(),
        virtual_mac: mac,
        ..Default::default()
    })
    .expect("spawn virtual DualSense");
    assert!(is_registered_virtual_serial(&serial));
    assert!(is_registered_virtual_serial("02:44:53:4d:ee:01"));

    let (dir, driver) = wait_for(Duration::from_secs(3), || {
        find_hid_device(0x054C, 0x0CE6).filter(|(_, d)| d.is_some())
    })
    .expect("hid device bound");
    let uevent = fs::read_to_string(dir.join("uevent")).unwrap_or_default();
    println!(
        "dualsense: hid device {} driver {:?}\n{uevent}",
        dir.display(),
        driver
    );
    assert_eq!(driver.as_deref(), Some("playstation"));
    assert!(dir.starts_with("/sys/devices/virtual/"));
    let hidraw = hidraw_node(&dir);
    if let Some(node) = &hidraw {
        let meta = Command::new("ls").args(["-l", node]).output().unwrap();
        let acl = Command::new("getfacl")
            .args(["-p", node])
            .stderr(Stdio::null())
            .output();
        println!(
            "dualsense: hidraw {}acl: {}",
            String::from_utf8_lossy(&meta.stdout),
            acl.map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                .unwrap_or_default()
        );
    }

    let name = "Sony Interactive Entertainment DualSense Wireless Controller";
    let pad = wait_for(Duration::from_secs(2), || {
        inputs_under(&dir).into_iter().find(|d| d.name == name)
    })
    .expect("dualsense gamepad evdev");
    for d in inputs_under(&dir) {
        println!("dualsense: input device {d:?}");
    }
    assert_eq!(pad.uniq, "02:44:53:4d:ee:01");

    let fd = open_evdev(&pad.event_node().unwrap());
    let _ = read_events(&fd, Duration::from_millis(20));
    let mut state = RawInputState {
        left_x: 0x80,
        left_y: 0x80,
        right_x: 0x80,
        right_y: 0x80,
        dpad: DPad::Center,
        buttons: DualSenseButtons::CROSS,
        battery_percent: 100,
        battery_status: BatteryStatus::Full,
        ..Default::default()
    };
    state.left_y = 0;
    let mut report = [0u8; 64];
    encode_usb_input_report(&state, &mut report);
    for _ in 0..3 {
        target.submit_report(&report);
        thread::sleep(Duration::from_millis(4));
    }
    let evs = read_events(&fd, Duration::from_millis(50));
    println!(
        "dualsense: events {:?}",
        evs.iter()
            .map(|e| (e.type_, e.code, e.value))
            .collect::<Vec<_>>()
    );
    assert!(
        evs.iter()
            .any(|e| e.type_ == EV_KEY && e.code == BTN_SOUTH && e.value == 1)
    );
    assert!(
        evs.iter()
            .any(|e| e.type_ == EV_ABS && e.code == ABS_Y && e.value == 0)
    );

    let probe_fb = target.poll_feedback();
    println!(
        "dualsense: feedback pending right after probe (LEDs must be suppressed): {probe_fb:?}"
    );
    assert!(probe_fb.is_none_or(|f| f.lightbar_rgb.is_none() && f.player_leds.is_none()));

    let id = evdev_upload_rumble(&fd, -1, 0xC000, 0x4000, 0);
    evdev_write(&fd, EV_FF, id as u16, 1);
    let fb = wait_for(Duration::from_secs(1), || {
        target.poll_feedback().filter(|f| f.rumble.is_some())
    })
    .expect("dualsense rumble feedback");
    println!("dualsense: feedback after evdev rumble: {fb:?}");
    assert_eq!(fb.rumble, Some((0xC0, 0x40)));
    evdev_write(&fd, EV_FF, id as u16, 0);
    drop(fd);

    drop(target);
    assert!(!is_registered_virtual_serial(&serial));
    assert!(
        wait_for(Duration::from_secs(2), || find_hid_device(0x054C, 0x0CE6)
            .is_none()
            .then_some(()))
        .is_some()
    );
}

fn pactl_out(args: &[&str]) -> String {
    Command::new("pactl")
        .args(args)
        .env("LC_ALL", "C")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default()
}

/// Plays a 1 s stereo 440 Hz tone (peak 12000) into `sink` and returns the peak level the
/// bridge received while the speaker endpoint was open.
fn play_tone_and_measure(sink: &str, bridge: &SharedAudioBridge) -> f32 {
    bridge.clear_speaker();
    let tone: Vec<u8> = (0..48_000)
        .flat_map(|i| {
            let v = ((i as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin() * 12_000.0) as i16;
            [v.to_le_bytes(), v.to_le_bytes()].concat()
        })
        .collect();
    let mut pacat = Command::new("pacat")
        .args([
            &format!("--device={sink}"),
            "--format=s16le",
            "--rate=48000",
            "--channels=2",
            "--raw",
        ])
        .stdin(Stdio::piped())
        .spawn()
        .expect("pacat");
    let mut stdin = pacat.stdin.take().unwrap();
    let writer = thread::spawn(move || {
        use std::io::Write;
        let _ = stdin.write_all(&tone);
    });
    wait_for(Duration::from_secs(2), || {
        bridge
            .speaker_endpoint_open
            .load(Ordering::Acquire)
            .then_some(())
    })
    .expect("speaker endpoint opens while playing");
    let mut peak = 0.0f32;
    let mut frames = 0usize;
    while !writer.is_finished() || matches!(pacat.try_wait(), Ok(None)) {
        {
            let mut ring = bridge.speaker_ring.lock();
            frames += ring.len();
            peak = ring.iter().map(|(l, _)| l.abs()).fold(peak, f32::max);
            ring.clear();
        }
        thread::sleep(Duration::from_millis(20));
    }
    let _ = writer.join();
    wait_for(Duration::from_secs(3), || {
        (!bridge.speaker_endpoint_open.load(Ordering::Acquire)).then_some(())
    })
    .expect("speaker endpoint closes after playback");
    assert!(frames > 24_000, "captured {frames} frames");
    peak
}

#[test]
#[ignore = "live: needs a PulseAudio / PipeWire-pulse server"]
fn live_virtual_audio_endpoints() {
    // A module left behind by a "crashed" DSMaster (owner pid that no longer exists).
    let stale = pactl_out(&[
        "load-module",
        "module-null-sink",
        "sink_name=dsmaster_stale_live_test",
        "sink_properties='dsmaster.owner_pid=999999999'",
    ]);
    println!("audio: loaded fake stale module {}", stale.trim());
    assert!(pactl_out(&["list", "short", "sinks"]).contains("dsmaster_stale_live_test"));

    let bridge = Arc::new(SharedAudioBridge::new());
    let spawn_start = Instant::now();
    let dev = VirtualAudioDevice::spawn(Arc::clone(&bridge), VirtualAudioMode::Both)
        .expect("spawn virtual audio");
    println!("audio: spawn() returned after {:?}", spawn_start.elapsed());
    wait_for(Duration::from_secs(5), || {
        bridge
            .virtual_audio_attached
            .load(Ordering::Acquire)
            .then_some(())
    })
    .expect("endpoints attached");
    println!(
        "audio: endpoints attached after {:?}",
        spawn_start.elapsed()
    );
    assert!(
        !pactl_out(&["list", "short", "sinks"]).contains("dsmaster_stale_live_test"),
        "stale module removed at spawn"
    );
    let long_sinks = pactl_out(&["list", "sinks"]);
    assert!(long_sinks.contains("Description: DualSense Wireless Controller"));
    let sinks = pactl_out(&["list", "short", "sinks"]);
    let sources = pactl_out(&["list", "short", "sources"]);
    let sink = sinks
        .lines()
        .find(|l| l.contains("dsmaster_dualsense_speaker"))
        .expect("sink listed")
        .split('\t')
        .nth(1)
        .unwrap()
        .to_owned();
    let source = sources
        .lines()
        .find(|l| l.contains("dsmaster_dualsense_mic") && !l.contains(".monitor"))
        .expect("source listed")
        .split('\t')
        .nth(1)
        .unwrap()
        .to_owned();
    println!("audio: sink {sink}, source {source}");
    assert!(!bridge.speaker_endpoint_open.load(Ordering::Acquire));
    assert!(!bridge.mic_endpoint_open.load(Ordering::Acquire));

    // Speaker: a 1 s 440 Hz tone at full scale 12000/32768 = 0.366, at 100 %, 10 % (-60 dB)
    // and muted. The sink's volume / mute must reach the bridge (Windows applies the UAC
    // volume itself; here the server applies it to the monitor).
    let full = play_tone_and_measure(&sink, &bridge);
    println!("audio: speaker peak at 100% = {full:.5}");
    assert!((full - 0.366).abs() < 0.01, "unity gain at 100 %");
    pactl_out(&["set-sink-volume", &sink, "10%"]);
    let low = play_tone_and_measure(&sink, &bridge);
    println!("audio: speaker peak at 10% = {low:.6}");
    pactl_out(&["set-sink-volume", &sink, "100%"]);
    pactl_out(&["set-sink-mute", &sink, "1"]);
    let muted = play_tone_and_measure(&sink, &bridge);
    println!("audio: speaker peak muted = {muted:.6}");
    pactl_out(&["set-sink-mute", &sink, "0"]);
    assert!(low > 0.0 && low < 0.001, "10 % volume (-60 dB) applied");
    assert_eq!(muted, 0.0, "mute applied");

    // Microphone: feed a tone through the bridge while parec records the source.
    let mut parec = Command::new("parec")
        .args([
            &format!("--device={source}"),
            "--format=s16le",
            "--rate=48000",
            "--channels=1",
            "--raw",
        ])
        .stdout(Stdio::piped())
        .spawn()
        .expect("parec");
    let mut out = parec.stdout.take().unwrap();
    let opened = wait_for(Duration::from_secs(2), || {
        bridge
            .mic_endpoint_open
            .load(Ordering::Acquire)
            .then_some(())
    });
    println!(
        "audio: mic_endpoint_open while recording: {}",
        opened.is_some()
    );
    assert!(opened.is_some());
    let feeder_bridge = Arc::clone(&bridge);
    let feeder = thread::spawn(move || {
        for _ in 0..50 {
            let s: Vec<f32> = (0..480).map(|i| (i as f32 * 0.1).sin() * 0.5).collect();
            feeder_bridge.push_mic_mono_f32(&s);
            thread::sleep(Duration::from_millis(10));
        }
    });
    let reader = thread::spawn(move || {
        use std::io::Read;
        let mut buf = vec![0u8; 48_000];
        let mut got = 0;
        let start = Instant::now();
        while got < buf.len() && start.elapsed() < Duration::from_secs(2) {
            match out.read(&mut buf[got..]) {
                Ok(0) | Err(_) => break,
                Ok(n) => got += n,
            }
        }
        buf.truncate(got);
        buf
    });
    feeder.join().unwrap();
    let recorded = reader.join().unwrap();
    let _ = parec.kill();
    let _ = parec.wait();
    let peak = recorded
        .chunks_exact(2)
        .map(|c| i16::from_le_bytes([c[0], c[1]]).unsigned_abs())
        .max()
        .unwrap_or(0);
    println!("audio: recorded {} mic bytes, peak {peak}", recorded.len());
    assert!(recorded.len() > 20_000 && peak > 10_000);
    let closed = wait_for(Duration::from_secs(3), || {
        (!bridge.mic_endpoint_open.load(Ordering::Acquire)).then_some(())
    });
    assert!(closed.is_some());

    // Drop is non-blocking; a replacement spawned right away reuses the base names.
    let t = Instant::now();
    drop(dev);
    println!("audio: drop() returned after {:?}", t.elapsed());
    assert!(t.elapsed() < Duration::from_millis(50));
    assert!(!bridge.virtual_audio_attached.load(Ordering::Acquire));
    let dev = VirtualAudioDevice::spawn(Arc::clone(&bridge), VirtualAudioMode::SpeakerOnly)
        .expect("respawn");
    wait_for(Duration::from_secs(10), || {
        bridge
            .virtual_audio_attached
            .load(Ordering::Acquire)
            .then_some(())
    })
    .expect("replacement attached");
    let sinks: Vec<String> = pactl_out(&["list", "short", "sinks"])
        .lines()
        .filter(|l| l.contains("dsmaster_"))
        .map(|l| l.split('\t').nth(1).unwrap_or_default().to_owned())
        .collect();
    println!("audio: sinks after immediate respawn: {sinks:?}");
    assert_eq!(sinks, vec!["dsmaster_dualsense_speaker".to_owned()]);
    let sources = pactl_out(&["list", "short", "sources"]);
    assert!(
        !sources
            .lines()
            .any(|l| l.contains("dsmaster_dualsense_mic\t"))
    );
    drop(dev);
    wait_for(Duration::from_secs(10), || {
        (!pactl_out(&["list", "short", "modules"]).contains("dsmaster.owner_pid")).then_some(())
    })
    .expect("modules unloaded asynchronously after drop");
    println!("audio: modules unloaded after drop");
}

#[test]
#[ignore = "live: needs /dev/uhid, hid-playstation and a PulseAudio / PipeWire-pulse server"]
fn live_dualsense_composite_audio_is_quad() {
    let bridge = Arc::new(SharedAudioBridge::new());
    let target = UsbipDualSenseTarget::spawn(VirtualDualSenseConfig {
        serial_tag: "DSMASTER-VDS-LIVEAUDIO".to_owned(),
        audio_bridge: Some(Arc::clone(&bridge)),
        ..Default::default()
    })
    .expect("spawn");
    assert!(target.has_audio());
    wait_for(Duration::from_secs(5), || {
        bridge
            .virtual_audio_attached
            .load(Ordering::Acquire)
            .then_some(())
    })
    .expect("composite audio attached");
    let sinks = pactl_out(&["list", "short", "sinks"]);
    let line = sinks
        .lines()
        .find(|l| l.contains("dsmaster_dualsense_speaker"))
        .unwrap()
        .to_owned();
    println!("composite audio sink: {line}");
    assert!(line.contains("4ch"));
    let t = Instant::now();
    drop(target);
    println!("composite: drop() returned after {:?}", t.elapsed());
    assert!(!bridge.virtual_audio_attached.load(Ordering::Acquire));
    wait_for(Duration::from_secs(10), || {
        (!pactl_out(&["list", "short", "modules"]).contains("dsmaster.owner_pid")).then_some(())
    })
    .expect("modules unloaded asynchronously after drop");
}

/// Records every output report `hid-playstation` sends on its own after binding, to validate
/// [`PROBE_LED_SETTLE`]: all probe-time LED reports must arrive well inside the window.
#[test]
#[ignore = "live: needs writable /dev/uhid and hid-playstation"]
fn live_probe_output_timing() {
    use crate::emu::dualsense::PROBE_LED_SETTLE;
    use crate::emu::dualsense::uhid::{BUS_USB, ERR_EIO, UhidDevice, UhidHandler, UhidSpec};
    use crate::protocol::descriptors::HID_REPORT_DESCRIPTOR;
    use crate::protocol::features::{
        build_calibration_feature_05, build_firmware_feature_20, build_pairing_feature_09,
    };
    use parking_lot::Mutex;

    type Log = Arc<Mutex<Vec<(Duration, Vec<u8>)>>>;
    struct Recorder {
        log: Log,
        started: Option<Instant>,
    }
    impl UhidHandler for Recorder {
        fn get_report(&mut self, rnum: u8, _rtype: u8) -> Result<Vec<u8>, u16> {
            match rnum {
                0x05 => Ok(build_calibration_feature_05(None).to_vec()),
                0x09 => Ok(build_pairing_feature_09([0x02, 0x44, 0x53, 0x4D, 0xEE, 0x77]).to_vec()),
                0x20 => Ok(build_firmware_feature_20().to_vec()),
                _ => Err(ERR_EIO),
            }
        }
        fn set_report(&mut self, _rnum: u8, _rtype: u8, _data: &[u8]) -> u16 {
            0
        }
        fn output(&mut self, _rtype: u8, data: &[u8]) {
            let t = self.started.map(|s| s.elapsed()).unwrap_or_default();
            self.log
                .lock()
                .push((t, data[..data.len().min(48)].to_vec()));
        }
        fn started(&mut self) {
            self.started = Some(Instant::now());
        }
    }

    let log: Log = Arc::new(Mutex::new(Vec::new()));
    let spec = UhidSpec {
        name: "Sony Interactive Entertainment DualSense Wireless Controller",
        phys: "dsmaster-virtual",
        uniq: "DSMASTER-VDS-TIMING",
        bus: BUS_USB,
        vendor: 0x054C,
        product: 0x0CE6,
        version: 0x0100,
        country: 0,
        report_descriptor: HID_REPORT_DESCRIPTOR,
    };
    let dev = UhidDevice::create(
        &spec,
        Recorder {
            log: Arc::clone(&log),
            started: None,
        },
        "uhid-timing",
    )
    .unwrap();
    thread::sleep(PROBE_LED_SETTLE + Duration::from_millis(500));
    drop(dev);
    let log = log.lock();
    for (t, data) in log.iter() {
        println!(
            "probe output at +{:?}: id {:#04x} flag0 {:#04x} flag1 {:#04x} flag2 {:#04x} rgb {:?} leds {:#04x}",
            t,
            data[0],
            data[1],
            data[2],
            data.get(39).copied().unwrap_or(0),
            data.get(45..48),
            data.get(44).copied().unwrap_or(0)
        );
    }
    assert!(log.iter().all(|(t, _)| *t < PROBE_LED_SETTLE / 2));
}

/// Cross-backend guard: DSMaster must never treat its own virtual DualSense as a physical
/// controller (that would feed its output back into itself). Checks enumeration, hot-plug
/// inspection and the cloak's virtual-instance test against the real kernel device, both
/// with and without the dynamic virtual-serial registry.
#[test]
#[ignore = "live: needs writable /dev/uhid and hid-playstation"]
fn live_virtual_dualsense_is_never_enumerated_as_physical() {
    use crate::hid::enumerate::{
        enumerate_dualsense_devices, inspect_hid_path, is_virtual_dualsense_instance,
        register_virtual_serial, unregister_virtual_serial,
    };

    let serial = "DSMASTER-VDS-SELFEXCL".to_owned();
    let mac = [0x02, 0x44, 0x53, 0x4D, 0xEE, 0x07];
    let mac_str = "02:44:53:4d:ee:07";
    let target = UsbipDualSenseTarget::spawn(VirtualDualSenseConfig {
        serial_tag: serial.clone(),
        virtual_mac: mac,
        ..Default::default()
    })
    .expect("spawn virtual DualSense");

    let (dir, _driver) = wait_for(Duration::from_secs(3), || {
        find_hid_device(0x054C, 0x0CE6).filter(|(_, d)| d.is_some())
    })
    .expect("hid device bound");
    // Give udev a moment to create the hidraw node and apply its ACL.
    let hidraw = wait_for(Duration::from_secs(3), || {
        fs::read_dir(dir.join("hidraw"))
            .ok()?
            .flatten()
            .map(|e| PathBuf::from("/dev").join(e.file_name()))
            .find(|p| p.exists())
    })
    .expect("hidraw node");
    let canonical = fs::canonicalize(&dir).unwrap_or(dir.clone());
    let instance = canonical.to_string_lossy().into_owned();

    let check = |label: &str| {
        let found = enumerate_dualsense_devices().expect("enumerate");
        assert!(
            found
                .iter()
                .all(|d| !d.instance_id.eq_ignore_ascii_case(&instance)),
            "{label}: virtual DualSense was enumerated as physical: {found:?}"
        );
        assert!(
            inspect_hid_path(&hidraw.to_string_lossy()).is_none(),
            "{label}: hot-plug inspection accepted the virtual DualSense"
        );
        assert!(
            is_virtual_dualsense_instance(&instance),
            "{label}: cloak would treat the virtual DualSense as physical"
        );
    };

    check("with registry");
    // Structural markers alone (phys / UHID non-Bluetooth bus) must suffice.
    unregister_virtual_serial(&serial);
    unregister_virtual_serial(mac_str);
    check("without registry");
    register_virtual_serial(&serial);
    register_virtual_serial(mac_str);

    drop(target);
}
