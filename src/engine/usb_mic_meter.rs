//! Live input level of a USB-connected controller's microphone (Linux).
//!
//! Over USB the DualSense microphone is a regular USB audio device owned by the sound server,
//! so the controller session never sees its samples. The Audio page meter opens a low-rate
//! capture stream on the controller's PipeWire / PulseAudio source instead (`parec`, falling
//! back to `pw-record`). The UI keeps a [`UsbMicMeter`] alive only while that page is on
//! screen, because an open capture stream turns on the desktop's "microphone in use" indicator.

use std::collections::HashMap;
use std::io::{self, Read};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use tracing::{debug, info};

use super::win_mic::run_pactl;
use crate::protocol::constants::{DUALSENSE_EDGE_PID, DUALSENSE_PID, SONY_VID};

const SAMPLE_RATE: u32 = 16_000;
/// 20 ms of mono s16le audio.
const CHUNK_BYTES: usize = 320 * 2;
/// Per-chunk release factor: the meter falls by half about every 100 ms after a peak.
const DECAY_PER_CHUNK: f32 = 0.87;
/// Wait before looking for the source again (not plugged in yet, or the stream ended).
const RETRY_DELAY: Duration = Duration::from_secs(2);

/// Measures one controller's USB microphone until dropped. Dropping it kills the capture
/// process without blocking; the worker thread reaps it and exits on its own.
pub struct UsbMicMeter {
    session_id: u64,
    shared: Arc<Shared>,
}

struct Shared {
    /// Smoothed peak, `0..=255` (the scale of `TelemetrySnapshot::bt_mic_level`).
    level: AtomicU8,
    stop: AtomicBool,
    recorder: Mutex<Option<Child>>,
}

impl UsbMicMeter {
    /// Starts measuring the controller whose HID sysfs directory is `instance_id`.
    pub fn start(session_id: u64, instance_id: String, product_id: u16) -> Self {
        let shared = Arc::new(Shared {
            level: AtomicU8::new(0),
            stop: AtomicBool::new(false),
            recorder: Mutex::new(None),
        });
        let worker = Arc::clone(&shared);
        if let Err(e) = thread::Builder::new()
            .name("ds-usb-mic-meter".to_owned())
            .spawn(move || run(&worker, &instance_id, product_id))
        {
            debug!(error = %e, "Could not start the USB microphone meter");
        }
        Self { session_id, shared }
    }

    pub fn session_id(&self) -> u64 {
        self.session_id
    }

    pub fn level(&self) -> u8 {
        self.shared.level.load(Ordering::Acquire)
    }
}

impl Drop for UsbMicMeter {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        if let Some(child) = self.shared.recorder.lock().as_mut() {
            let _ = child.kill();
        }
    }
}

fn run(shared: &Shared, instance_id: &str, product_id: u16) {
    let usb_device = usb_device_dir(instance_id);
    while !shared.stop.load(Ordering::Acquire) {
        let sources = run_pactl(&["list", "sources"]).map(|out| parse_sources(&out));
        match sources
            .as_deref()
            .and_then(|s| pick_source(s, usb_device.as_deref(), product_id))
        {
            Some(source) => capture(shared, source),
            None => debug!("USB microphone source not found yet"),
        }
        shared.level.store(0, Ordering::Release);
        let until = Instant::now() + RETRY_DELAY;
        while Instant::now() < until && !shared.stop.load(Ordering::Acquire) {
            thread::sleep(Duration::from_millis(50));
        }
    }
}

/// Streams `source` until the recorder exits or the meter is dropped.
fn capture(shared: &Shared, source: &str) {
    let Some(mut child) = spawn_recorder(source) else {
        return;
    };
    let Some(mut stdout) = child.stdout.take() else {
        reap(child);
        return;
    };
    {
        // Checked under the lock `Drop` takes, so a stop can never miss this child.
        let mut slot = shared.recorder.lock();
        if shared.stop.load(Ordering::Acquire) {
            drop(slot);
            reap(child);
            return;
        }
        *slot = Some(child);
    }
    debug!(source, "Measuring the USB microphone level");
    let mut meter = LevelMeter::default();
    let mut chunk = [0u8; CHUNK_BYTES];
    while stdout.read_exact(&mut chunk).is_ok() {
        shared.level.store(meter.feed(&chunk), Ordering::Release);
    }
    if let Some(child) = shared.recorder.lock().take() {
        reap(child);
    }
}

fn reap(mut child: Child) {
    let _ = child.kill();
    let _ = child.wait();
}

fn spawn_recorder(source: &str) -> Option<Child> {
    let rate = SAMPLE_RATE.to_string();
    // `node.dont-reconnect` keeps PipeWire from moving the stream to another microphone
    // when the controller is unplugged.
    let parec = Command::new("parec")
        .arg(format!("--device={source}"))
        .args([
            "--raw",
            "--format=s16le",
            "--channels=1",
            "--latency-msec=20",
        ])
        .arg(format!("--rate={rate}"))
        .args(["--client-name=DSMaster", "--stream-name=Microphone level"])
        .arg("--property=node.dont-reconnect=true")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn();
    let err = match parec {
        Ok(child) => return Some(child),
        Err(e) => e,
    };
    let pw_record = Command::new("pw-record")
        .args(["--target", source, "--rate", &rate, "--channels", "1"])
        .args(["--format", "s16", "--latency", "20ms", "--raw"])
        .args([
            "-P",
            "{ application.name = DSMaster node.dont-reconnect = true }",
            "-",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn();
    match pw_record {
        Ok(child) => Some(child),
        Err(_) if err.kind() == io::ErrorKind::NotFound => {
            static LOGGED: AtomicBool = AtomicBool::new(false);
            if !LOGGED.swap(true, Ordering::Relaxed) {
                info!(
                    "The USB microphone meter needs `parec` (pulseaudio-utils) or `pw-record` \
                     (pipewire-utils); install one of them to see the level"
                );
            }
            None
        }
        Err(e) => {
            debug!(error = %e, "Could not start the microphone level capture");
            None
        }
    }
}

/// Peak meter with instant attack and a short release, so speech reads as a steady bar.
#[derive(Default)]
struct LevelMeter {
    level: f32,
}

impl LevelMeter {
    /// Feeds one chunk of mono s16le samples; returns the level on a `0..=255` scale.
    fn feed(&mut self, chunk: &[u8]) -> u8 {
        let peak = chunk
            .chunks_exact(2)
            .map(|b| i16::from_le_bytes([b[0], b[1]]).unsigned_abs())
            .max()
            .unwrap_or(0);
        self.level = (f32::from(peak) / 32768.0).max(self.level * DECAY_PER_CHUNK);
        (self.level.clamp(0.0, 1.0) * 255.0).round() as u8
    }
}

/// One source block of `LC_ALL=C pactl list sources`.
#[derive(Debug, Default)]
struct Source {
    name: String,
    props: HashMap<String, String>,
}

impl Source {
    fn prop(&self, key: &str) -> Option<&str> {
        self.props.get(key).map(String::as_str)
    }

    /// A hex id property such as `"0x054C"`.
    fn hex_prop(&self, key: &str) -> Option<u16> {
        let v = self.prop(key)?;
        u16::from_str_radix(v.strip_prefix("0x").unwrap_or(v), 16).ok()
    }

    fn matches_model(&self, product_id: u16) -> bool {
        !self.name.is_empty()
            && self.prop("device.class") != Some("monitor")
            && self.hex_prop("device.vendor.id") == Some(SONY_VID)
            && self.hex_prop("device.product.id") == Some(product_id)
    }
}

fn parse_sources(out: &str) -> Vec<Source> {
    let mut sources: Vec<Source> = Vec::new();
    for line in out.lines() {
        if line.starts_with("Source #") {
            sources.push(Source::default());
            continue;
        }
        let Some(src) = sources.last_mut() else {
            continue;
        };
        let line = line.trim();
        if let Some(name) = line.strip_prefix("Name: ") {
            src.name = name.to_owned();
        } else if let Some((key, value)) = line.split_once(" = ")
            && let Some(value) = value.strip_prefix('"').and_then(|v| v.strip_suffix('"'))
        {
            src.props.insert(key.to_owned(), value.to_owned());
        }
    }
    sources
}

/// Picks the controller's microphone source. A source whose `sysfs.path` lies under the
/// controller's USB device wins; sources on another USB device are never used. Without
/// sysfs information the first DualSense source of the same model is taken.
fn pick_source<'a>(
    sources: &'a [Source],
    usb_device: Option<&str>,
    product_id: u16,
) -> Option<&'a str> {
    if !matches!(product_id, DUALSENSE_PID | DUALSENSE_EDGE_PID) {
        return None;
    }
    let mut fallback = None;
    for source in sources.iter().filter(|s| s.matches_model(product_id)) {
        if let (Some(device), Some(path)) = (usb_device, source.prop("sysfs.path")) {
            if is_under(path, device) {
                return Some(source.name.as_str());
            }
        } else if fallback.is_none() {
            fallback = Some(source.name.as_str());
        }
    }
    fallback
}

/// The USB device directory (relative to `/sys`, as in `sysfs.path`) above a hidraw
/// `instance_id` such as `/sys/devices/.../usb1/1-1/1-1:1.3/0003:054C:0CE6.0053`.
fn usb_device_dir(instance_id: &str) -> Option<String> {
    let interface = Path::new(instance_id).ancestors().find(|p| {
        p.file_name()
            .and_then(|n| n.to_str())
            .is_some_and(is_usb_interface_name)
    })?;
    let dev = interface.parent()?.to_str()?;
    Some(dev.strip_prefix("/sys").unwrap_or(dev).to_owned())
}

/// `<bus>-<port[.port…]>:<config>.<interface>`, e.g. `1-1:1.3` or `3-2.4:1.0`.
fn is_usb_interface_name(name: &str) -> bool {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let Some((port, iface)) = name.split_once(':') else {
        return false;
    };
    port.split_once('-')
        .is_some_and(|(bus, path)| digits(bus) && !path.is_empty() && path.split('.').all(digits))
        && iface
            .split_once('.')
            .is_some_and(|(cfg, num)| digits(cfg) && digits(num))
}

fn is_under(path: &str, dir: &str) -> bool {
    path.strip_prefix(dir)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PACTL: &str = r#"Source #7965
	State: SUSPENDED
	Name: alsa_output.usb-Sony_Interactive_Entertainment_DualSense_Wireless_Controller-00.Direct__Direct__sink.monitor
	Volume: front-left: 65536 / 100% / 0.00 dB,   front-right: 65536 / 100% / 0.00 dB
	Properties:
		device.class = "monitor"
		sysfs.path = "/devices/pci0000:00/0000:06:00.3/usb1/1-1/1-1:1.0/sound/card3"
		device.vendor.id = "0x054c"
		device.product.id = "0x0ce6"
Source #7966
	Name: alsa_input.pci-0000_06_00.6.HiFi__Mic1__source
	Properties:
		device.class = "sound"
		device.vendor.id = "0x1022"
		device.product.id = "0x15e3"
Source #9880
	Name: alsa_input.usb-Sony_Interactive_Entertainment_DualSense_Wireless_Controller-00.Direct__Direct__source
	Properties:
		device.class = "sound"
		sysfs.path = "/devices/pci0000:00/0000:06:00.3/usb1/1-1/1-1:1.0/sound/card3"
		device.vendor.id = "0x054c"
		device.product.id = "0x0ce6"
Source #9900
	Name: alsa_input.usb-Sony_Interactive_Entertainment_DualSense_Edge_Wireless_Controller-00.source
	Properties:
		device.class = "sound"
		sysfs.path = "/devices/pci0000:00/0000:06:00.3/usb1/1-2/1-2:1.0/sound/card4"
		device.vendor.id = "0x054C"
		device.product.id = "0x0DF2"
"#;
    const DS_SOURCE: &str = "alsa_input.usb-Sony_Interactive_Entertainment_DualSense_Wireless_Controller-00.Direct__Direct__source";
    const EDGE_SOURCE: &str = "alsa_input.usb-Sony_Interactive_Entertainment_DualSense_Edge_Wireless_Controller-00.source";

    #[test]
    fn finds_the_usb_device_of_a_hidraw_instance() {
        assert_eq!(
            usb_device_dir(
                "/sys/devices/pci0000:00/0000:06:00.3/usb1/1-1/1-1:1.3/0003:054C:0CE6.0053"
            )
            .as_deref(),
            Some("/devices/pci0000:00/0000:06:00.3/usb1/1-1")
        );
        assert_eq!(
            usb_device_dir("/sys/devices/x/usb3/3-2/3-2.4/3-2.4:1.3/0003:054C:0DF2.0001")
                .as_deref(),
            Some("/devices/x/usb3/3-2/3-2.4")
        );
        // Bluetooth / virtual controllers have no USB interface ancestor.
        assert_eq!(
            usb_device_dir("/sys/devices/virtual/misc/uhid/0005:054C:0CE6.0007"),
            None
        );
    }

    #[test]
    fn picks_the_selected_controllers_source() {
        let sources = parse_sources(PACTL);
        assert_eq!(sources.len(), 4);
        let ds_dev = Some("/devices/pci0000:00/0000:06:00.3/usb1/1-1");
        let edge_dev = Some("/devices/pci0000:00/0000:06:00.3/usb1/1-2");
        assert_eq!(pick_source(&sources, ds_dev, 0x0ce6), Some(DS_SOURCE));
        assert_eq!(pick_source(&sources, edge_dev, 0x0df2), Some(EDGE_SOURCE));
        // A controller whose audio interface is not exposed never borrows another's mic.
        assert_eq!(
            pick_source(&sources, Some("/devices/pci0000:00/usb2/2-1"), 0x0ce6),
            None
        );
        // Without sysfs information the model decides.
        assert_eq!(pick_source(&sources, None, 0x0df2), Some(EDGE_SOURCE));
        assert_eq!(pick_source(&sources, None, 0x0ce6), Some(DS_SOURCE));
        // Only the Edge microphone is present. A standard DualSense cannot use it.
        assert_eq!(pick_source(&sources[3..], None, DUALSENSE_PID), None);
        assert_eq!(pick_source(&parse_sources(""), ds_dev, 0x0ce6), None);
    }

    #[test]
    fn level_attacks_instantly_and_releases_smoothly() {
        let chunk = |v: i16| v.to_le_bytes().repeat(CHUNK_BYTES / 2);
        let mut m = LevelMeter::default();
        assert_eq!(m.feed(&chunk(0)), 0);
        assert_eq!(m.feed(&chunk(i16::MIN)), 255);
        assert_eq!(m.feed(&chunk(16384)), 222); // max(0.5, 0.87)
        let mut last = 222;
        for _ in 0..5 {
            let next = m.feed(&chunk(0));
            assert!(next < last);
            last = next;
        }
        // About 100 ms (five chunks) later the level has roughly halved.
        assert!((100..=130).contains(&last), "{last}");
        assert_eq!(m.feed(&chunk(-16384)), 128);
    }

    /// Captures the real USB controller microphone (ambient noise is enough).
    /// Run with `cargo test usb_mic -- --ignored` while a DualSense is connected over USB.
    #[test]
    #[ignore = "opens the connected controller's microphone"]
    fn live_usb_mic_meter_reads_levels() {
        let instance_id = std::fs::read_dir("/sys/class/hidraw")
            .unwrap()
            .filter_map(|e| std::fs::canonicalize(e.ok()?.path().join("device")).ok())
            .map(|p| p.to_string_lossy().into_owned())
            .find(|p| p.contains(":054C:0CE6.") || p.contains(":054C:0DF2."))
            .and_then(|p| usb_device_dir(&p).map(|_| p))
            .expect("no DualSense connected over USB");
        let product_id = if instance_id.contains(":0DF2.") {
            0x0df2
        } else {
            0x0ce6
        };

        let meter = UsbMicMeter::start(1, instance_id, product_id);
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut max = 0;
        while Instant::now() < deadline {
            max = max.max(meter.level());
            thread::sleep(Duration::from_millis(20));
        }
        assert!(max > 0, "no level measured");

        let shared = Arc::clone(&meter.shared);
        drop(meter);
        let deadline = Instant::now() + Duration::from_secs(1);
        while shared.recorder.lock().is_some() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(shared.recorder.lock().is_none(), "recorder not reaped");
        println!("peak level {max}/255");
    }
}
