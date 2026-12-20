//! macOS presentation of the toast notification + chime playback (`afplay`).

use std::fs::OpenOptions;
use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use tracing::debug;

use super::*;

const CHIME_MAX_DURATION: Duration = Duration::from_secs(10);
const CHIME_POLL_INTERVAL: Duration = Duration::from_millis(100);

struct Playback {
    generation: u64,
    child: Child,
}

static PLAYBACK: Mutex<Option<Playback>> = Mutex::new(None);
static PLAYBACK_GENERATION: AtomicU64 = AtomicU64::new(0);

/// Plays the embedded notification chime asynchronously at `volume_percent` (0..=100) using
/// macOS's built-in `/usr/bin/afplay`.
pub fn play_notify_sound(volume_percent: u8) {
    let vol = volume_percent.min(100);
    if vol == 0 {
        return;
    }
    let generation = PLAYBACK_GENERATION.fetch_add(1, Ordering::AcqRel) + 1;
    let _ = thread::Builder::new()
        .name("ds-chime".to_owned())
        .spawn(move || run_chime(vol, generation));
}

fn chime_path() -> PathBuf {
    let uid = unsafe { libc::getuid() };
    std::env::temp_dir().join(format!("dsmaster-notify-{uid}.wav"))
}

fn stop_playback(slot: &mut Option<Playback>) {
    if let Some(mut old) = slot.take() {
        let _ = old.child.kill();
        let _ = old.child.wait();
    }
}

fn run_chime(vol: u8, generation: u64) {
    let path = chime_path();
    {
        let mut slot = PLAYBACK.lock();
        if PLAYBACK_GENERATION.load(Ordering::Acquire) != generation {
            return;
        }
        stop_playback(&mut slot);
        let wav = scale_wav_pcm16(NOTIFY_WAV_BYTES, vol);
        let written = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&path)
            .and_then(|mut f| f.write_all(&wav));
        if let Err(err) = written {
            debug!("Cannot write chime to {}: {err}", path.display());
            return;
        }
        let Ok(child) = Command::new("/usr/bin/afplay")
            .arg(&path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        else {
            return;
        };
        *slot = Some(Playback { generation, child });
    }

    let started = Instant::now();
    loop {
        thread::sleep(CHIME_POLL_INTERVAL);
        let mut slot = PLAYBACK.lock();
        let Some(current) = slot.as_mut().filter(|p| p.generation == generation) else {
            return;
        };
        match current.child.try_wait() {
            Ok(None) if started.elapsed() < CHIME_MAX_DURATION => continue,
            Ok(Some(_)) | Err(_) => {
                *slot = None;
                return;
            }
            Ok(None) => {
                stop_playback(&mut slot);
                return;
            }
        }
    }
}

fn toast_text(payload: &ToastPayload) -> (String, String) {
    let (use_edge, _) = payload.appearance.resolve(payload.is_edge);
    let model = if use_edge {
        "DualSense Edge"
    } else {
        "DualSense"
    };
    match payload.kind {
        ToastKind::Connected => {
            let body = match (payload.battery_status, payload.battery_percent) {
                (BatteryStatus::Full, _) => "Battery 100%".to_owned(),
                (BatteryStatus::Charging, Some(pct)) => format!("Charging · {}%", pct.min(100)),
                (BatteryStatus::Discharging, Some(pct)) => format!("Battery {}%", pct.min(100)),
                _ => String::new(),
            };
            (format!("{model} Connected"), body)
        }
        ToastKind::Disconnected => (format!("{model} Disconnected"), String::new()),
        ToastKind::LowBattery => {
            let body = match payload.battery_percent {
                Some(pct) => format!("Connect USB to charge · {}%", pct.min(100)),
                None => "Connect USB to charge".to_owned(),
            };
            (format!("{model} Low Battery"), body)
        }
    }
}

fn escape_applescript(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' | '\r' => out.push(' '),
            _ => out.push(ch),
        }
    }
    out
}

pub fn show_toast_popup(payload: ToastPayload) {
    if payload.play_sound && payload.sound_volume_percent > 0 {
        play_notify_sound(payload.sound_volume_percent);
    }
    let (title, body) = toast_text(&payload);
    let script = format!(
        "display notification \"{}\" with title \"{}\"",
        escape_applescript(&body),
        escape_applescript(&title),
    );
    let _ = thread::Builder::new()
        .name("ds-toast".to_owned())
        .spawn(move || {
            let _ = Command::new("/usr/bin/osascript")
                .args(["-e", &script])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        });
}
