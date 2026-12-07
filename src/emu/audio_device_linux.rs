//! Virtual DualSense speaker / microphone endpoints on Linux (PipeWire or PulseAudio).
//!
//! The Windows build exposes a USB Audio Class device; on Linux the same role is played by
//! two server-side modules loaded through `pactl` (works with PulseAudio and `pipewire-pulse`):
//!
//! * **Speaker**: `module-null-sink` (`"DualSense Wireless Controller"`, s16le 48 kHz, stereo
//!   or 4-channel `FL FR RL RR` for the virtual DualSense where the rear pair carries haptics).
//!   While an application stream is attached, its monitor is captured with `parec` and pushed
//!   into [`SharedAudioBridge`]. The server applies the sink volume / mute before the monitor
//!   (the Windows path applies the UAC volume itself), so samples are pushed at unity gain.
//! * **Microphone**: `module-pipe-source` reading a FIFO in `$XDG_RUNTIME_DIR`, fed from
//!   [`SharedAudioBridge::pull_mic_i16_mono`] at real-time pace while a recording stream is
//!   attached (the server applies the source volume).
//!
//! `speaker_endpoint_open` / `mic_endpoint_open` follow whether a non-corked client stream is
//! attached (tracked with `pactl subscribe` plus a slow periodic resync). Everything that talks
//! to the sound server runs on a worker thread, so neither [`VirtualAudioDevice::spawn`] nor
//! [`Drop`] blocks the session thread: dropping releases the bridge flags at once and the
//! worker unloads the modules on its own. Modules left behind by a crashed (or exiting)
//! DSMaster (tagged with `dsmaster.owner_pid`) are removed on the next spawn.

use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::FileTypeExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, bounded, unbounded};
use parking_lot::{Condvar, Mutex};
use tracing::{debug, info, trace, warn};

pub use super::audio_bridge::{SharedAudioBridge, VirtualAudioMode};

/// User-visible name of both endpoints.
const ENDPOINT_DESCRIPTION: &str = "DualSense Wireless Controller";
const SPEAKER_NAME_BASE: &str = "dsmaster_dualsense_speaker";
const MIC_NAME_BASE: &str = "dsmaster_dualsense_mic";
/// Module-argument property identifying the owning DSMaster process (stale-module cleanup).
const OWNER_PID_PROP: &str = "dsmaster.owner_pid";
const OWNER_START_PROP: &str = "dsmaster.owner_start";

const SAMPLE_RATE: u32 = 48_000;
/// Mic feeder period: 10 ms (480 frames).
const MIC_TICK: Duration = Duration::from_millis(10);
const MIC_TICK_FRAMES: usize = (SAMPLE_RATE as usize) / 100;
/// FIFO capacity for the mic pipe: one page bounds the added latency to ~21-42 ms.
const MIC_PIPE_BYTES: libc::c_int = 4096;

const PACTL_TIMEOUT: Duration = Duration::from_secs(3);
/// Periodic resync even without `pactl subscribe` events (also restarts a dead subscriber).
const RESYNC_INTERVAL: Duration = Duration::from_secs(5);
/// Coalesces bursts of subscribe events into one state query.
const EVENT_DEBOUNCE: Duration = Duration::from_millis(30);

/// Which endpoints to expose and with how many channels (`0` = not exposed).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PulseEndpointsConfig {
    pub(crate) speaker_channels: u8,
    pub(crate) mic_channels: u8,
}

impl PulseEndpointsConfig {
    /// Virtual DualSense composite audio: 4-channel speaker (front = speaker, rear = haptics)
    /// and 2-channel microphone, like the DualSense's own USB audio interface.
    pub(crate) const DUALSENSE_COMPOSITE: Self = Self {
        speaker_channels: 4,
        mic_channels: 2,
    };

    /// Standalone virtual audio device: stereo speaker and/or mono microphone.
    pub(crate) const fn standalone(mode: VirtualAudioMode) -> Self {
        Self {
            speaker_channels: if mode.has_speaker() { 2 } else { 0 },
            mic_channels: if mode.has_mic() { 1 } else { 0 },
        }
    }
}

// ---- pactl plumbing ----

fn find_in_path(program: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(program))
        .find(|p| p.is_file())
}

/// Runs `pactl <args>` (C locale) with a timeout; returns stdout on success.
///
/// The `Child` stays owned here and is only reaped by this function, so killing it on timeout
/// can never hit a recycled PID. Output pipes are drained on a helper thread (a full pipe
/// would otherwise stall pactl); that thread ends at EOF, i.e. when pactl exits or is killed.
fn pactl(args: &[&str]) -> Result<String, String> {
    let cmd = args.first().copied().unwrap_or_default();
    let mut child = Command::new("pactl")
        .args(args)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("failed to run pactl: {e}"))?;
    let (Some(mut stdout), Some(mut stderr)) = (child.stdout.take(), child.stderr.take()) else {
        let _ = child.kill();
        let _ = child.wait();
        return Err("pactl pipes unavailable".to_owned());
    };
    let (tx, rx) = bounded(1);
    let reader = thread::Builder::new()
        .name("pactl-read".to_owned())
        .spawn(move || {
            let mut out = Vec::new();
            let mut err = Vec::new();
            let _ = stdout.read_to_end(&mut out);
            let _ = stderr.read_to_end(&mut err);
            let _ = tx.send((out, err));
        });
    if let Err(e) = reader {
        let _ = child.kill();
        let _ = child.wait();
        return Err(format!("failed to spawn pactl reader: {e}"));
    }
    match rx.recv_timeout(PACTL_TIMEOUT) {
        Ok((out, err)) => match child.wait() {
            Ok(status) if status.success() => Ok(String::from_utf8_lossy(&out).into_owned()),
            Ok(_) => Err(format!(
                "pactl {cmd} failed: {}",
                String::from_utf8_lossy(&err).trim()
            )),
            Err(e) => Err(format!("pactl {cmd} failed: {e}")),
        },
        Err(_) => {
            // Still unreaped (only we wait on it), so this signals our own child.
            let _ = child.kill();
            let _ = child.wait();
            Err(format!("pactl {cmd} timed out"))
        }
    }
}

/// Parses `pactl list short {sinks,sources}` and returns the index of `name`.
fn parse_short_index(listing: &str, name: &str) -> Option<u32> {
    listing.lines().find_map(|line| {
        let mut cols = line.split('\t');
        let idx = cols.next()?.trim().parse().ok()?;
        (cols.next()? == name).then_some(idx)
    })
}

/// One client stream from `pactl list sink-inputs` / `source-outputs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct StreamInfo {
    target: u32,
    corked: bool,
    peak_detect: bool,
}

/// Parses the long `pactl list sink-inputs` (`header = "Sink Input #"`, `field = "Sink:"`) or
/// `source-outputs` (`"Source Output #"`, `"Source:"`) listing.
fn parse_streams(listing: &str, header: &str, field: &str) -> Vec<StreamInfo> {
    let mut out = Vec::new();
    let mut cur: Option<StreamInfo> = None;
    for line in listing.lines() {
        if line.starts_with(header) {
            out.extend(cur.take());
            cur = Some(StreamInfo {
                target: u32::MAX,
                corked: false,
                peak_detect: false,
            });
            continue;
        }
        let Some(s) = cur.as_mut() else {
            continue;
        };
        let t = line.trim();
        if let Some(v) = t.strip_prefix(field) {
            s.target = v.trim().parse().unwrap_or(u32::MAX);
        } else if let Some(v) = t.strip_prefix("Corked:") {
            s.corked = v.trim() == "yes";
        } else if t == "media.name = \"Peak detect\"" {
            s.peak_detect = true;
        }
    }
    out.extend(cur);
    out
}

/// `true` if any active (non-corked, non-meter) stream targets `index`.
fn has_active_stream(streams: &[StreamInfo], index: u32) -> bool {
    streams
        .iter()
        .any(|s| s.target == index && !s.corked && !s.peak_detect)
}

/// The start time is absent on modules created by older versions.
fn parse_owned_modules(listing: &str) -> Vec<(u32, u32, Option<u64>)> {
    let pid_key = format!("{OWNER_PID_PROP}=");
    let start_key = format!("{OWNER_START_PROP}=");
    listing
        .lines()
        .filter_map(|line| {
            let mut cols = line.splitn(3, '\t');
            let idx: u32 = cols.next()?.trim().parse().ok()?;
            let name = cols.next()?;
            if name != "module-null-sink" && name != "module-pipe-source" {
                return None;
            }
            let args = cols.next()?;
            let number = |key: &str| {
                let value = args.split_once(key)?.1;
                Some(&value[..value.bytes().take_while(u8::is_ascii_digit).count()])
            };
            Some((
                idx,
                number(&pid_key)?.parse().ok()?,
                number(&start_key).and_then(|n| n.parse().ok()),
            ))
        })
        .collect()
}

/// Field 22 of proc_pid_stat is the process start time in clock ticks since boot.
fn process_start(pid: u32) -> std::io::Result<u64> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat"))?;
    stat.rsplit_once(')')
        .and_then(|(_, fields)| fields.split_ascii_whitespace().nth(19))
        .and_then(|n| n.parse().ok())
        .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::InvalidData))
}

fn owner_is_gone(pid: u32, recorded_start: Option<u64>) -> bool {
    match process_start(pid) {
        Ok(start) => recorded_start.is_some_and(|recorded| recorded != start),
        Err(err) => err.kind() == std::io::ErrorKind::NotFound,
    }
}

/// Blocks for at most `timeout` until every virtual audio instance has unloaded its modules
/// (teardown runs on detached workers so the controller loop never waits). Call at exit.
pub fn wait_for_teardown(timeout: Duration) {
    let (lock, cv) = name_registry();
    let deadline = Instant::now() + timeout;
    let mut names = lock.lock();
    while !names.is_empty() {
        if cv.wait_until(&mut names, deadline).timed_out() {
            break;
        }
    }
}

/// Unloads virtual audio modules left behind by a DSMaster process that was killed before it
/// could clean up (run at startup and before loading new modules). Spawns `pactl`, so call it
/// off the UI thread.
pub fn cleanup_stale_endpoints() {
    let Ok(listing) = pactl(&["list", "short", "modules"]) else {
        return;
    };
    let own_pid = std::process::id();
    for (idx, pid, start) in parse_owned_modules(&listing) {
        if pid == own_pid || !owner_is_gone(pid, start) {
            continue;
        }
        match pactl(&["unload-module", &idx.to_string()]) {
            Ok(_) => info!(
                module = idx,
                owner_pid = pid,
                "removed stale DSMaster audio module"
            ),
            Err(e) => debug!(module = idx, error = %e, "failed to remove stale audio module"),
        }
    }
}

/// Picks `base`, `base_2`, ... not present in `listing` and not rejected by `taken`.
fn unique_name(listing: &str, base: &str, taken: impl Fn(&str) -> bool) -> String {
    (1..)
        .map(|n| {
            if n == 1 {
                base.to_owned()
            } else {
                format!("{base}_{n}")
            }
        })
        .find(|candidate| parse_short_index(listing, candidate).is_none() && !taken(candidate))
        .unwrap_or_else(|| base.to_owned())
}

/// Per-instance stop state. Teardown of the sound-server modules happens asynchronously on
/// the worker, so the shared bridge flags are owned by the instance only until it is stopped:
/// every flag write goes through [`Lifecycle::update`], which is a no-op once [`Lifecycle::stop`]
/// ran. A replacement instance sharing the same bridge can therefore never be clobbered by a
/// still-exiting predecessor.
struct Lifecycle {
    bridge: Arc<SharedAudioBridge>,
    stopped: AtomicBool,
    flag_lock: Mutex<()>,
}

impl Lifecycle {
    fn new(bridge: Arc<SharedAudioBridge>) -> Self {
        Self {
            bridge,
            stopped: AtomicBool::new(false),
            flag_lock: Mutex::new(()),
        }
    }

    #[inline]
    fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }

    /// Runs `f` on the bridge unless the instance has been stopped.
    fn update(&self, f: impl FnOnce(&SharedAudioBridge)) {
        let _guard = self.flag_lock.lock();
        if !self.is_stopped() {
            f(&self.bridge);
        }
    }

    /// Marks the instance stopped and releases its bridge flags (non-blocking).
    fn stop(&self) {
        let _guard = self.flag_lock.lock();
        if self.stopped.swap(true, Ordering::AcqRel) {
            return;
        }
        let br = &self.bridge;
        br.speaker_endpoint_open.store(false, Ordering::Release);
        br.mic_endpoint_open.store(false, Ordering::Release);
        br.clear_speaker();
        br.virtual_audio_attached.store(false, Ordering::Release);
    }
}

/// Process-wide registry of sink/source names held by live or still-exiting instances.
///
/// Prevents two instances from choosing the same name concurrently, and lets a replacement
/// wait briefly for its predecessor's teardown so it reuses the base name (and with it the
/// sound server's remembered volume) instead of falling back to `_2`.
fn name_registry() -> &'static (Mutex<HashMap<String, Arc<Lifecycle>>>, Condvar) {
    static REG: OnceLock<(Mutex<HashMap<String, Arc<Lifecycle>>>, Condvar)> = OnceLock::new();
    REG.get_or_init(|| (Mutex::new(HashMap::new()), Condvar::new()))
}

/// The selected controller can own a suffixed source when several controllers are connected.
pub(crate) fn microphone_source_for_session(session_id: u64) -> Option<String> {
    name_registry().0.lock().iter().find_map(|(name, owner)| {
        (name.starts_with(MIC_NAME_BASE)
            && owner.bridge.session_id == Some(session_id)
            && !owner.is_stopped()
            && owner.bridge.virtual_audio_attached.load(Ordering::Acquire))
        .then(|| name.clone())
    })
}

/// How long a new instance waits for a stopping predecessor to release the base name.
const NAME_HANDOVER_WAIT: Duration = Duration::from_secs(8);

/// Reserves a unique sink (`is_sink`) or source name starting with `base` for `owner`.
fn reserve_name(base: &str, is_sink: bool, owner: &Arc<Lifecycle>) -> Result<String, String> {
    let (lock, cv) = name_registry();
    {
        let deadline = Instant::now() + NAME_HANDOVER_WAIT;
        let mut names = lock.lock();
        while names.get(base).is_some_and(|o| o.is_stopped()) && !owner.is_stopped() {
            if cv.wait_until(&mut names, deadline).timed_out() {
                break;
            }
        }
    }
    let listing = pactl(&["list", "short", if is_sink { "sinks" } else { "sources" }])?;
    let mut names = lock.lock();
    let name = unique_name(&listing, base, |n| names.contains_key(n));
    names.insert(name.clone(), Arc::clone(owner));
    Ok(name)
}

fn release_name(name: &str) {
    let (lock, cv) = name_registry();
    lock.lock().remove(name);
    cv.notify_all();
}

const fn channel_map(channels: u8) -> &'static str {
    match channels {
        1 => "mono",
        2 => "front-left,front-right",
        _ => "front-left,front-right,rear-left,rear-right",
    }
}

/// `extra` is appended verbatim inside the property list.
fn properties_arg(key: &str, extra: &str) -> String {
    let pid = std::process::id();
    let start = process_start(pid)
        .map(|ticks| format!(" {OWNER_START_PROP}={ticks}"))
        .unwrap_or_default();
    format!(
        "{key}='device.description=\"{ENDPOINT_DESCRIPTION}\" device.icon_name=input-gaming \
         {OWNER_PID_PROP}={pid}{start}{extra}'"
    )
}

/// PipeWire only applies a sink's volume / mute to its monitor ports when
/// `monitor.channel-volumes` is set (its built-in default is `false`; some pipewire-pulse
/// configurations enable it). Force it so the user's volume and mute on the virtual speaker
/// reach the controller like the UAC volume does on Windows. PulseAudio monitors are always
/// post-volume and ignore the unknown property.
const SINK_EXTRA_PROPS: &str = " monitor.channel-volumes=true";

fn load_module(args: &[String]) -> Result<u32, String> {
    let argv: Vec<&str> = std::iter::once("load-module")
        .chain(args.iter().map(String::as_str))
        .collect();
    let out = pactl(&argv)?;
    out.trim()
        .parse()
        .map_err(|_| format!("unexpected load-module reply: {}", out.trim()))
}

fn unload_module(index: u32) {
    if let Err(e) = pactl(&["unload-module", &index.to_string()]) {
        debug!(module = index, error = %e, "failed to unload audio module");
    }
}

fn mic_fifo_path(source_name: &str) -> PathBuf {
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
        .unwrap_or_else(std::env::temp_dir);
    dir.join(format!("{source_name}.fifo"))
}

/// Removes the mic FIFO at `path` (never anything that is not a FIFO).
fn remove_fifo(path: &Path) {
    if fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_fifo()) {
        let _ = fs::remove_file(path);
    }
}

/// Reserves a name starting with `base` and loads the module built by `args(name)`; the name
/// is released again if loading fails.
fn load_named(
    base: &str,
    is_sink: bool,
    owner: &Arc<Lifecycle>,
    args: impl FnOnce(&str) -> Vec<String>,
) -> Result<(u32, String), String> {
    let name = reserve_name(base, is_sink, owner)?;
    match load_module(&args(&name)) {
        Ok(idx) => Ok((idx, name)),
        Err(e) => {
            release_name(&name);
            Err(e)
        }
    }
}

/// Loaded server-side modules.
#[derive(Debug, Default)]
struct LoadedModules {
    speaker: Option<(u32, String)>,
    mic: Option<(u32, String, PathBuf)>,
}

impl LoadedModules {
    fn load(cfg: PulseEndpointsConfig, owner: &Arc<Lifecycle>) -> Result<Self, String> {
        let mut loaded = Self::default();
        if cfg.speaker_channels > 0 {
            loaded.speaker = Some(load_named(SPEAKER_NAME_BASE, true, owner, |name| {
                vec![
                    "module-null-sink".to_owned(),
                    format!("sink_name={name}"),
                    properties_arg("sink_properties", SINK_EXTRA_PROPS),
                    "format=s16le".to_owned(),
                    format!("rate={SAMPLE_RATE}"),
                    format!("channels={}", cfg.speaker_channels),
                    format!("channel_map={}", channel_map(cfg.speaker_channels)),
                ]
            })?);
        }
        if cfg.mic_channels > 0 {
            let mic = load_named(MIC_NAME_BASE, false, owner, |name| {
                let fifo = mic_fifo_path(name);
                remove_fifo(&fifo);
                let file = fifo.to_string_lossy();
                let file_arg = if file.contains(char::is_whitespace) {
                    format!("file=\"{file}\"")
                } else {
                    format!("file={file}")
                };
                vec![
                    "module-pipe-source".to_owned(),
                    format!("source_name={name}"),
                    file_arg,
                    properties_arg("source_properties", ""),
                    "format=s16le".to_owned(),
                    format!("rate={SAMPLE_RATE}"),
                    format!("channels={}", cfg.mic_channels),
                    format!("channel_map={}", channel_map(cfg.mic_channels)),
                ]
            });
            match mic {
                Ok((idx, name)) => {
                    let fifo = mic_fifo_path(&name);
                    loaded.mic = Some((idx, name, fifo));
                }
                Err(e) => {
                    loaded.unload();
                    return Err(e);
                }
            }
        }
        Ok(loaded)
    }

    fn unload(&mut self) {
        if let Some((idx, name)) = self.speaker.take() {
            unload_module(idx);
            release_name(&name);
        }
        if let Some((idx, name, fifo)) = self.mic.take() {
            unload_module(idx);
            remove_fifo(&fifo);
            release_name(&name);
        }
    }

    /// Queries whether active client streams are attached to `(speaker, mic)`.
    /// `None` if the server could not be queried or a module disappeared.
    fn query_open(&self) -> Option<(bool, bool)> {
        let speaker_open = match &self.speaker {
            Some((_, name)) => stream_attached(name, true)?,
            None => false,
        };
        let mic_open = match &self.mic {
            Some((_, name, _)) => stream_attached(name, false)?,
            None => false,
        };
        Some((speaker_open, mic_open))
    }
}

/// Whether an active client stream is attached to the sink (`is_sink`) or source `name`.
fn stream_attached(name: &str, is_sink: bool) -> Option<bool> {
    let (kind, streams, header, field) = if is_sink {
        ("sinks", "sink-inputs", "Sink Input #", "Sink:")
    } else {
        ("sources", "source-outputs", "Source Output #", "Source:")
    };
    let idx = parse_short_index(&pactl(&["list", "short", kind]).ok()?, name)?;
    let listing = pactl(&["list", streams]).ok()?;
    Some(has_active_stream(
        &parse_streams(&listing, header, field),
        idx,
    ))
}

// ---- Speaker monitor capture ----

/// Pushes raw interleaved s16le frames into the bridge (`channels` = 2 or 4).
fn push_speaker_frames(bridge: &SharedAudioBridge, channels: u8, bytes: &[u8]) {
    if channels >= 4 {
        bridge.push_speaker_i16_quad_gains(bytes, [1.0; 4], false);
    } else {
        bridge.push_speaker_i16_stereo(bytes, 1.0, false);
    }
}

struct SpeakerCapture {
    child: Child,
    thread: Option<JoinHandle<()>>,
}

impl SpeakerCapture {
    fn start(sink_name: &str, channels: u8, life: Arc<Lifecycle>) -> Result<Self, String> {
        let mut child = Command::new("parec")
            .arg(format!("--device={sink_name}.monitor"))
            .arg("--format=s16le")
            .arg(format!("--rate={SAMPLE_RATE}"))
            .arg(format!("--channels={channels}"))
            .arg(format!("--channel-map={}", channel_map(channels)))
            .arg("--raw")
            .arg("--latency-msec=10")
            .arg("--client-name=DSMaster")
            .arg("--stream-name=DualSense speaker bridge")
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("failed to run parec: {e}"))?;
        let Some(mut stdout) = child.stdout.take() else {
            let _ = child.kill();
            let _ = child.wait();
            return Err("parec stdout unavailable".to_owned());
        };
        let frame = 2 * channels as usize;
        let thread = thread::Builder::new()
            .name("vaudio-speaker".to_owned())
            .spawn(move || {
                // 10 ms of 4-channel audio; partial frames are carried over.
                let mut buf = vec![0u8; 3840];
                let mut filled = 0usize;
                // Exits (closing the pipe, which ends parec) as soon as the instance stops, even
                // if the worker is still busy talking to the sound server.
                while !life.is_stopped() {
                    match stdout.read(&mut buf[filled..]) {
                        Ok(0) => break,
                        Ok(n) => {
                            filled += n;
                            let usable = filled - filled % frame;
                            if usable > 0 {
                                life.update(|br| push_speaker_frames(br, channels, &buf[..usable]));
                                buf.copy_within(usable..filled, 0);
                                filled -= usable;
                            }
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                        Err(_) => break,
                    }
                }
            })
            .map_err(|e| format!("failed to spawn speaker capture thread: {e}"));
        match thread {
            Ok(t) => Ok(Self {
                child,
                thread: Some(t),
            }),
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                Err(e)
            }
        }
    }

    fn is_alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }
}

impl Drop for SpeakerCapture {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

// ---- Microphone FIFO feeder ----

fn open_fifo_writer(path: &Path) -> std::io::Result<OwnedFd> {
    let c_path = std::ffi::CString::new(path.as_os_str().as_encoded_bytes())
        .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
    // SAFETY: valid NUL-terminated path; the fd is owned below.
    let fd = unsafe {
        libc::open(
            c_path.as_ptr(),
            libc::O_WRONLY | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `fd` was just returned by a successful `open`.
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    // Keep at most one page queued so a late reader does not hear stale audio.
    // SAFETY: plain fcntl on an fd we own.
    unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETPIPE_SZ, MIC_PIPE_BYTES) };
    Ok(fd)
}

struct MicFeeder {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl MicFeeder {
    fn start(fifo: &Path, channels: u8, life: Arc<Lifecycle>) -> Result<Self, String> {
        let fd = open_fifo_writer(fifo).map_err(|e| format!("cannot open mic FIFO: {e}"))?;
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let thread = thread::Builder::new()
            .name("vaudio-mic".to_owned())
            .spawn(move || {
                let mut pcm = Vec::with_capacity(MIC_TICK_FRAMES * 4);
                let mut next = Instant::now();
                let mut dropped = 0u64;
                while !thread_stop.load(Ordering::Acquire) && !life.is_stopped() {
                    let bridge = &life.bridge;
                    if channels >= 2 {
                        bridge.pull_mic_i16_stereo_gains(
                            MIC_TICK_FRAMES,
                            [1.0, 1.0],
                            false,
                            &mut pcm,
                        );
                    } else {
                        bridge.pull_mic_i16_mono(MIC_TICK_FRAMES, 1.0, false, &mut pcm);
                    }
                    // SAFETY: writes from a valid buffer to an fd we own.
                    let n = unsafe { libc::write(fd.as_raw_fd(), pcm.as_ptr().cast(), pcm.len()) };
                    if n < 0 {
                        let err = std::io::Error::last_os_error();
                        if err.kind() == std::io::ErrorKind::WouldBlock {
                            dropped += 1; // reader not keeping up / not reading
                        } else if err.kind() != std::io::ErrorKind::Interrupted {
                            debug!(error = %err, "mic FIFO write failed; stopping feeder");
                            break;
                        }
                    }
                    next += MIC_TICK;
                    let now = Instant::now();
                    if next <= now {
                        // Fell behind (suspend, scheduling): re-anchor instead of bursting.
                        if now - next > MIC_TICK * 10 {
                            next = now;
                        }
                        continue;
                    }
                    thread::sleep(next - now);
                }
                trace!(dropped, "mic feeder stopped");
            })
            .map_err(|e| format!("failed to spawn mic feeder thread: {e}"))?;
        Ok(Self {
            stop,
            thread: Some(thread),
        })
    }
}

impl Drop for MicFeeder {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

// ---- Event subscription ----

enum Ctl {
    Changed,
    Stop,
}

type ChildSlot = Arc<Mutex<Option<Child>>>;

fn kill_child_slot(slot: &ChildSlot) {
    if let Some(mut child) = slot.lock().take() {
        let _ = child.kill();
        let _ = child.wait();
    }
}

/// Spawns `pactl subscribe` and forwards stream-related events as [`Ctl::Changed`].
fn start_subscriber(tx: Sender<Ctl>, slot: &ChildSlot) -> Option<JoinHandle<()>> {
    let mut child = Command::new("pactl")
        .arg("subscribe")
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| debug!(error = %e, "pactl subscribe unavailable; polling only"))
        .ok()?;
    let stdout = child.stdout.take()?;
    *slot.lock() = Some(child);
    let thread_slot = Arc::clone(slot);
    thread::Builder::new()
        .name("vaudio-subscribe".to_owned())
        .spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else {
                    break;
                };
                if is_relevant_event(&line) && tx.send(Ctl::Changed).is_err() {
                    break;
                }
            }
            kill_child_slot(&thread_slot);
        })
        .ok()
}

/// Stream attach/detach/cork changes and sink/source removal are relevant; client and module
/// chatter (including our own `pactl` invocations) is not.
fn is_relevant_event(line: &str) -> bool {
    line.contains(" on sink-input ")
        || line.contains(" on source-output ")
        || (line.contains("'remove'")
            && (line.contains(" on sink ") || line.contains(" on source ")))
}

// ---- Worker ----

struct EndpointState {
    life: Arc<Lifecycle>,
    cfg: PulseEndpointsConfig,
    modules: LoadedModules,
    speaker: Option<SpeakerCapture>,
    mic: Option<MicFeeder>,
}

impl EndpointState {
    fn apply(&mut self, speaker_open: bool, mic_open: bool) {
        // Speaker: capture the monitor only while an application is actually playing.
        if self.speaker.as_mut().is_some_and(|c| !c.is_alive()) {
            self.speaker = None;
        }
        match (&self.modules.speaker, speaker_open, self.speaker.is_some()) {
            (Some((_, name)), true, false) => {
                match SpeakerCapture::start(name, self.cfg.speaker_channels, Arc::clone(&self.life))
                {
                    Ok(c) => self.speaker = Some(c),
                    Err(e) => warn!(error = %e, "virtual speaker capture failed"),
                }
            }
            (_, false, true) => {
                self.speaker = None;
                self.life.update(|br| br.clear_speaker());
            }
            _ => {}
        }
        let spk = self.speaker.is_some();
        self.life.update(|br| {
            if br.speaker_endpoint_open.swap(spk, Ordering::AcqRel) != spk {
                debug!(open = spk, "virtual speaker endpoint");
            }
        });

        // Microphone: feed the FIFO at real-time pace while a client records.
        match (&self.modules.mic, mic_open, self.mic.is_some()) {
            (Some((_, _, fifo)), true, false) => {
                match MicFeeder::start(fifo, self.cfg.mic_channels, Arc::clone(&self.life)) {
                    Ok(f) => self.mic = Some(f),
                    Err(e) => warn!(error = %e, "virtual microphone feeder failed"),
                }
            }
            (_, false, true) => self.mic = None,
            _ => {}
        }
        let mic = self.mic.is_some();
        self.life.update(|br| {
            if br.mic_endpoint_open.swap(mic, Ordering::AcqRel) != mic {
                debug!(open = mic, "virtual microphone endpoint");
            }
        });
    }

    /// Runs on the worker after the owner was dropped (flags were already released then).
    fn teardown(&mut self) {
        self.life.stop();
        self.speaker = None;
        self.mic = None;
        self.modules.unload();
        debug!("virtual audio endpoints removed");
    }
}

fn worker(
    life: Arc<Lifecycle>,
    cfg: PulseEndpointsConfig,
    ctl_rx: Receiver<Ctl>,
    ctl_tx: Sender<Ctl>,
    sub_slot: ChildSlot,
) {
    if life.is_stopped() {
        return;
    }
    cleanup_stale_endpoints();
    let mut modules = match LoadedModules::load(cfg, &life) {
        Ok(m) => m,
        Err(e) => {
            warn!(error = %e, "failed to create virtual DualSense audio endpoints");
            return;
        }
    };
    if life.is_stopped() {
        // Dropped while loading: undo right away.
        modules.unload();
        return;
    }
    info!(
        speaker = ?modules.speaker.as_ref().map(|s| &s.1),
        mic = ?modules.mic.as_ref().map(|m| &m.1),
        "virtual DualSense audio endpoints created"
    );
    life.update(|br| br.virtual_audio_attached.store(true, Ordering::Release));
    let mut state = EndpointState {
        life,
        cfg,
        modules,
        speaker: None,
        mic: None,
    };

    let mut subscriber = start_subscriber(ctl_tx.clone(), &sub_slot);
    let mut stop = false;
    let mut missing_logged = false;
    while !stop && !state.life.is_stopped() {
        match state.modules.query_open() {
            Some((spk, mic)) => {
                missing_logged = false;
                state.apply(spk, mic);
            }
            None => {
                if !missing_logged {
                    warn!("virtual audio endpoints are not visible on the sound server");
                    missing_logged = true;
                }
                state.apply(false, false);
            }
        }
        match ctl_rx.recv_timeout(RESYNC_INTERVAL) {
            Ok(Ctl::Changed) => {
                thread::sleep(EVENT_DEBOUNCE);
                for msg in ctl_rx.try_iter() {
                    if matches!(msg, Ctl::Stop) {
                        stop = true;
                    }
                }
            }
            Ok(Ctl::Stop) | Err(RecvTimeoutError::Disconnected) => stop = true,
            Err(RecvTimeoutError::Timeout) => {
                if subscriber.as_ref().is_none_or(|t| t.is_finished()) {
                    if let Some(t) = subscriber.take() {
                        let _ = t.join();
                    }
                    subscriber = start_subscriber(ctl_tx.clone(), &sub_slot);
                }
            }
        }
    }

    kill_child_slot(&sub_slot);
    if let Some(t) = subscriber.take() {
        let _ = t.join();
    }
    state.teardown();
}

/// PipeWire/PulseAudio speaker and/or microphone endpoints backed by a [`SharedAudioBridge`].
///
/// Used by [`VirtualAudioDevice`] and by the Linux virtual DualSense (composite audio).
pub(crate) struct PulseEndpoints {
    life: Arc<Lifecycle>,
    ctl_tx: Sender<Ctl>,
    sub_slot: ChildSlot,
    worker: Option<JoinHandle<()>>,
}

/// Longest time [`PulseEndpoints`]' `Drop` waits for the worker before detaching it.
const DROP_JOIN_GRACE: Duration = Duration::from_millis(5);

impl PulseEndpoints {
    /// Starts the endpoint worker; module loading happens asynchronously.
    pub(crate) fn spawn(
        bridge: Arc<SharedAudioBridge>,
        cfg: PulseEndpointsConfig,
    ) -> Result<Self, String> {
        if find_in_path("pactl").is_none() {
            return Err(
                "`pactl` is not installed: install your distribution's PulseAudio \
                        utilities (e.g. pulseaudio-utils)"
                    .to_owned(),
            );
        }
        if cfg.speaker_channels > 0 && find_in_path("parec").is_none() {
            return Err(
                "`parec` is not installed: install your distribution's PulseAudio \
                        utilities (e.g. pulseaudio-utils)"
                    .to_owned(),
            );
        }
        let (ctl_tx, ctl_rx) = unbounded();
        let sub_slot: ChildSlot = Arc::new(Mutex::new(None));
        let life = Arc::new(Lifecycle::new(bridge));
        let worker_life = Arc::clone(&life);
        let worker_tx = ctl_tx.clone();
        let worker_slot = Arc::clone(&sub_slot);
        let worker = thread::Builder::new()
            .name("vaudio-worker".to_owned())
            .spawn(move || worker(worker_life, cfg, ctl_rx, worker_tx, worker_slot))
            .map_err(|e| format!("failed to spawn virtual audio worker: {e}"))?;
        Ok(Self {
            life,
            ctl_tx,
            sub_slot,
            worker: Some(worker),
        })
    }
}

impl Drop for PulseEndpoints {
    /// Non-blocking: releases the bridge flags immediately and leaves module unloading to the
    /// worker, which exits on its own (a slow sound server must never stall the session
    /// thread). Modules of a worker cut short by process exit are removed as stale on the next
    /// spawn.
    fn drop(&mut self) {
        self.life.stop();
        let _ = self.ctl_tx.send(Ctl::Stop);
        kill_child_slot(&self.sub_slot);
        if let Some(t) = self.worker.take() {
            let deadline = Instant::now() + DROP_JOIN_GRACE;
            while !t.is_finished() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(1));
            }
            if t.is_finished() {
                let _ = t.join();
            }
        }
    }
}

/// Virtual DualSense speaker and/or microphone exposed as system audio endpoints.
pub struct VirtualAudioDevice {
    mode: VirtualAudioMode,
    _endpoints: PulseEndpoints,
}

impl VirtualAudioDevice {
    /// Creates the endpoints for `mode`. Returns immediately; the sound-server modules are
    /// loaded on a worker thread, which sets `bridge.virtual_audio_attached` once they exist.
    pub fn spawn(bridge: Arc<SharedAudioBridge>, mode: VirtualAudioMode) -> Result<Self, String> {
        let endpoints = PulseEndpoints::spawn(bridge, PulseEndpointsConfig::standalone(mode))?;
        Ok(Self {
            mode,
            _endpoints: endpoints,
        })
    }

    #[inline]
    pub fn mode(&self) -> VirtualAudioMode {
        self.mode
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SINK_INPUTS: &str = "Sink Input #83
\tDriver: PipeWire
\tOwner Module: n/a
\tClient: 82
\tSink: 57
\tCorked: no
\tProperties:
\t\tmedia.name = \"Playback\"

Sink Input #7749
\tDriver: PipeWire
\tSink: 7735
\tCorked: yes

Sink Input #7750
\tSink: 7735
\tCorked: no
";

    #[test]
    fn parses_streams_and_activity() {
        let streams = parse_streams(SINK_INPUTS, "Sink Input #", "Sink:");
        assert_eq!(streams.len(), 3);
        assert_eq!(
            streams[1],
            StreamInfo {
                target: 7735,
                corked: true,
                peak_detect: false
            }
        );
        assert!(has_active_stream(&streams, 7735));
        assert!(has_active_stream(&streams, 57));
        assert!(
            !has_active_stream(&streams[..2], 7735),
            "corked stream is not active"
        );
        assert!(!has_active_stream(&streams, 1));

        let outputs = "Source Output #5\n\tSource: 9\n\tCorked: no\n\tProperties:\n\t\tmedia.name = \"Peak detect\"\n";
        let streams = parse_streams(outputs, "Source Output #", "Source:");
        assert_eq!(streams.len(), 1);
        assert!(
            !has_active_stream(&streams, 9),
            "level meters do not open the mic"
        );
        assert!(parse_streams("", "Sink Input #", "Sink:").is_empty());
    }

    #[test]
    fn parses_short_listings_and_unique_names() {
        let sinks = "57\tsink-sunshine-stereo\tPipeWire\tfloat32le 2ch 48000Hz\tSUSPENDED\n\
                     60\tdsmaster_dualsense_speaker\tPipeWire\ts16le 2ch 48000Hz\tRUNNING\n";
        assert_eq!(
            parse_short_index(sinks, "dsmaster_dualsense_speaker"),
            Some(60)
        );
        assert_eq!(parse_short_index(sinks, "dsmaster_dualsense"), None);
        assert_eq!(
            unique_name(sinks, SPEAKER_NAME_BASE, |_| false),
            "dsmaster_dualsense_speaker_2"
        );
        assert_eq!(unique_name("", MIC_NAME_BASE, |_| false), MIC_NAME_BASE);
    }

    #[test]
    fn parses_owned_modules_including_multiline_listing() {
        let listing = "1\tlibpipewire-module-rt\t{\n            nice.level    = -11\n        }\t\n\
            536870919\tmodule-null-sink\tsink_name=dsmaster_dualsense_speaker sink_properties='device.description=\"DualSense Wireless Controller\" dsmaster.owner_pid=4242 dsmaster.owner_start=12345' channels=2\t\n\
            536870920\tmodule-pipe-source\tsource_name=dsmaster_dualsense_mic file=/run/user/1000/x.fifo source_properties='dsmaster.owner_pid=77'\t\n\
            536870921\tmodule-null-sink\tsink_name=other\t\n";
        assert_eq!(
            parse_owned_modules(listing),
            vec![(536_870_919, 4242, Some(12345)), (536_870_920, 77, None)]
        );
    }

    #[test]
    fn stale_cleanup_preserves_live_owners_including_legacy_modules() {
        let pid = std::process::id();
        let start = process_start(pid).unwrap();
        assert!(!owner_is_gone(pid, Some(start)));
        assert!(!owner_is_gone(pid, None));
        assert!(owner_is_gone(pid, Some(start + 1)));
        assert!(owner_is_gone(u32::MAX, None));
    }

    #[test]
    fn event_filter() {
        assert!(is_relevant_event("Event 'new' on sink-input #45"));
        assert!(is_relevant_event("Event 'change' on source-output #3"));
        assert!(is_relevant_event("Event 'remove' on sink #60"));
        assert!(!is_relevant_event("Event 'change' on sink #60"));
        assert!(!is_relevant_event("Event 'new' on client #7"));
        assert!(!is_relevant_event("Event 'new' on module #536870919"));
    }

    #[test]
    fn config_and_arguments() {
        assert_eq!(
            PulseEndpointsConfig::standalone(VirtualAudioMode::SpeakerOnly),
            PulseEndpointsConfig {
                speaker_channels: 2,
                mic_channels: 0
            }
        );
        assert_eq!(
            PulseEndpointsConfig::standalone(VirtualAudioMode::Both).mic_channels,
            1
        );
        assert_eq!(
            channel_map(4),
            "front-left,front-right,rear-left,rear-right"
        );
        let arg = properties_arg("sink_properties", SINK_EXTRA_PROPS);
        assert!(
            arg.starts_with(
                "sink_properties='device.description=\"DualSense Wireless Controller\""
            )
        );
        assert!(arg.contains(&format!("dsmaster.owner_pid={}", std::process::id())));
        assert!(arg.ends_with(" monitor.channel-volumes=true'"));
    }

    #[test]
    fn lifecycle_stop_releases_flags_and_blocks_later_writes() {
        let bridge = Arc::new(SharedAudioBridge::new());
        let life = Lifecycle::new(Arc::clone(&bridge));
        life.update(|br| {
            br.virtual_audio_attached.store(true, Ordering::Release);
            br.speaker_endpoint_open.store(true, Ordering::Release);
            br.mic_endpoint_open.store(true, Ordering::Release);
        });
        assert!(bridge.virtual_audio_attached.load(Ordering::Acquire));
        life.stop();
        assert!(life.is_stopped());
        assert!(!bridge.virtual_audio_attached.load(Ordering::Acquire));
        assert!(!bridge.speaker_endpoint_open.load(Ordering::Acquire));
        assert!(!bridge.mic_endpoint_open.load(Ordering::Acquire));

        // A successor on the same bridge owns the flags now; the stopped one cannot touch them.
        let successor = Lifecycle::new(Arc::clone(&bridge));
        successor.update(|br| br.virtual_audio_attached.store(true, Ordering::Release));
        life.update(|br| br.virtual_audio_attached.store(false, Ordering::Release));
        life.stop();
        assert!(bridge.virtual_audio_attached.load(Ordering::Acquire));
    }

    #[test]
    fn speaker_push_routes_quad_rear_channels_to_haptics() {
        let bridge = SharedAudioBridge::new();
        let mut frame = Vec::new();
        for v in [1000i16, 2000, 3000, 4000] {
            frame.extend_from_slice(&v.to_le_bytes());
        }
        push_speaker_frames(&bridge, 4, &frame);
        assert_eq!(bridge.speaker_ring.lock().len(), 1);
        let (rl, rr) = bridge.haptics_ring.lock()[0];
        assert!((rl - 3000.0 / 32768.0).abs() < 1e-6 && (rr - 4000.0 / 32768.0).abs() < 1e-6);
        push_speaker_frames(&bridge, 2, &frame);
        assert_eq!(bridge.speaker_ring.lock().len(), 3);
    }
}
