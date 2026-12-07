//! The Linux Audio page reads the selected controller's sound-server source. Over USB
//! this is the hardware microphone. Opening the virtual Bluetooth source requests
//! microphone packets through the same path a recording application uses.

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

pub enum MicSource {
    Usb {
        instance_id: String,
        product_id: u16,
    },
    Bluetooth,
}

/// Measures one controller's microphone until dropped. Dropping it kills the capture
/// process without blocking; the worker thread reaps it and exits on its own.
pub struct MicMeter {
    session_id: u64,
    shared: Arc<Shared>,
}

struct Shared {
    /// Smoothed peak, `0..=255` (the scale of `TelemetrySnapshot::bt_mic_level`).
    level: AtomicU8,
    stop: AtomicBool,
    recorder: Mutex<Option<Child>>,
}

impl MicMeter {
    pub fn start(session_id: u64, source: MicSource) -> Self {
        let shared = Arc::new(Shared {
            level: AtomicU8::new(0),
            stop: AtomicBool::new(false),
            recorder: Mutex::new(None),
        });
        let worker = Arc::clone(&shared);
        if let Err(e) = thread::Builder::new()
            .name("ds-mic-meter".to_owned())
            .spawn(move || run(&worker, session_id, source))
        {
            debug!(error = %e, "Could not start the microphone meter");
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

impl Drop for MicMeter {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        if let Some(child) = self.shared.recorder.lock().as_mut() {
            let _ = child.kill();
        }
    }
}

fn run(shared: &Shared, session_id: u64, source: MicSource) {
    while !shared.stop.load(Ordering::Acquire) {
        let name = match &source {
            MicSource::Usb {
                instance_id,
                product_id,
            } => {
                let device = usb_device_dir(instance_id);
                run_pactl(&["list", "sources"]).and_then(|out| {
                    pick_source(&parse_sources(&out), device.as_deref(), *product_id)
                        .map(str::to_owned)
                })
            }
            MicSource::Bluetooth => {
                crate::emu::audio_device::microphone_source_for_session(session_id)
            }
        };
        if let Some(name) = name {
            capture(shared, &name);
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
    debug!(source, "Measuring the controller microphone level");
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
/// sysfs information, use a model match only when it identifies a single source.
fn pick_source<'a>(
    sources: &'a [Source],
    usb_device: Option<&str>,
    product_id: u16,
) -> Option<&'a str> {
    if !matches!(product_id, DUALSENSE_PID | DUALSENSE_EDGE_PID) {
        return None;
    }
    let candidates = sources.iter().filter(|s| s.matches_model(product_id));
    if let Some(device) = usb_device
        && let Some(source) = candidates.clone().find(|s| {
            s.prop("sysfs.path")
                .is_some_and(|path| is_under(path, device))
        })
    {
        return Some(&source.name);
    }
    let mut fallback =
        candidates.filter(|s| usb_device.is_none() || s.prop("sysfs.path").is_none());
    let source = fallback.next()?;
    fallback.next().is_none().then_some(source.name.as_str())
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
    fn two_controllers_of_the_same_model_need_an_exact_match() {
        let mut sources = parse_sources(PACTL);
        let first = sources.iter().find(|s| s.name == DS_SOURCE).unwrap();
        let mut second = Source {
            name: "second_controller_mic".into(),
            props: first.props.clone(),
        };
        second.props.remove("sysfs.path");
        sources.insert(0, second);
        assert_eq!(pick_source(&sources, None, DUALSENSE_PID), None);
        let device = Some("/devices/pci0000:00/0000:06:00.3/usb1/1-1");
        assert_eq!(
            pick_source(&sources, device, DUALSENSE_PID),
            Some(DS_SOURCE)
        );
        for source in &mut sources {
            source.props.remove("sysfs.path");
        }
        assert_eq!(pick_source(&sources, device, DUALSENSE_PID), None);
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

    #[test]
    #[ignore = "creates virtual microphone sources on the current sound server"]
    fn live_bluetooth_meter_opens_and_releases_only_its_own_source() {
        use crate::emu::audio_device::{SharedAudioBridge, VirtualAudioDevice, VirtualAudioMode};

        let first = Arc::new(SharedAudioBridge::for_session(11));
        let selected = Arc::new(SharedAudioBridge::for_session(12));
        let _first_device =
            VirtualAudioDevice::spawn(Arc::clone(&first), VirtualAudioMode::MicOnly).unwrap();
        let _selected_device =
            VirtualAudioDevice::spawn(Arc::clone(&selected), VirtualAudioMode::MicOnly).unwrap();
        let meter = MicMeter::start(12, MicSource::Bluetooth);
        let deadline = Instant::now() + Duration::from_secs(10);
        // A 1 kHz tone survives the sound server's resampling to the meter's 16 kHz.
        let tone: Vec<f32> = (0..480)
            .map(|i| 0.5 * (i as f32 * std::f32::consts::TAU / 48.0).sin())
            .collect();
        while meter.level() < 80 {
            assert!(
                Instant::now() < deadline,
                "selected source never reached the meter"
            );
            assert!(!first.mic_endpoint_open.load(Ordering::Acquire));
            if selected.mic_endpoint_open.load(Ordering::Acquire) {
                selected.push_mic_mono_f32(&tone);
            }
            thread::sleep(Duration::from_millis(10));
        }
        drop(meter);
        let deadline = Instant::now() + Duration::from_secs(6);
        while selected.mic_endpoint_open.load(Ordering::Acquire) {
            assert!(Instant::now() < deadline, "meter kept the source open");
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// Captures the real USB controller microphone (ambient noise is enough).
    /// Run with `cargo test usb_mic -- --ignored` while a DualSense is connected over USB.
    #[test]
    #[ignore = "opens the connected controller's microphone"]
    fn live_usb_mic_meter_reads_levels() {
        // USB audio remains available when hid-playstation binds input over Bluetooth.
        let instance_id = std::fs::read_dir("/sys/bus/hid/devices")
            .unwrap()
            .filter_map(|e| std::fs::canonicalize(e.ok()?.path()).ok())
            .map(|p| p.to_string_lossy().into_owned())
            .find(|p| {
                (p.contains(":054C:0CE6.") || p.contains(":054C:0DF2."))
                    && usb_device_dir(p).is_some()
            })
            .expect("no DualSense connected over USB");
        let product_id = if instance_id.contains(":0DF2.") {
            0x0df2
        } else {
            0x0ce6
        };

        let meter = MicMeter::start(
            1,
            MicSource::Usb {
                instance_id,
                product_id,
            },
        );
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
