//! Default system microphone mute control on Linux (PulseAudio / PipeWire via `pactl`).
//!
//! `is_muted`/`toggle_mute` are called from the latency-critical controller loop, so they never
//! block: a shared background worker owns all `pactl` invocations and keeps a cached state.
//! The cache is refreshed on `pactl subscribe` source/server events (falling back to periodic
//! polling when the subscription is unavailable), and toggles are applied asynchronously while
//! the predicted state is reported immediately.

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, OnceLock, Weak};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, unbounded};
use parking_lot::Mutex;
use tracing::{debug, info};

const DEFAULT_SOURCE: &str = "@DEFAULT_SOURCE@";
/// Safety-net refresh period while `pactl subscribe` is delivering change events.
const REFRESH_SUBSCRIBED: Duration = Duration::from_secs(5);
/// Refresh period when change events are unavailable.
const REFRESH_POLLING: Duration = Duration::from_secs(1);
/// Retry period when `pactl` is not installed or the sound server is unreachable.
const REFRESH_UNAVAILABLE: Duration = Duration::from_secs(10);
/// Upper bound for a single `pactl` command.
const PACTL_TIMEOUT: Duration = Duration::from_secs(2);

/// Reads and toggles the default capture device's mute state. The name is shared with the
/// Windows backend so callers stay platform-neutral.
pub struct WindowsMicControl {
    worker: OnceLock<Arc<MicWorker>>,
}

impl WindowsMicControl {
    pub fn new() -> Self {
        Self {
            worker: OnceLock::new(),
        }
    }

    fn worker(&self) -> &MicWorker {
        self.worker.get_or_init(MicWorker::shared)
    }

    /// Cached mute state of the default source; `None` until known or if unavailable.
    pub fn is_muted(&self) -> Option<bool> {
        self.worker().state.lock().muted
    }

    /// Requests a mute toggle and returns the predicted new state (`None` if the current state
    /// is unknown; the toggle is still attempted).
    pub fn toggle_mute(&self) -> Option<bool> {
        let worker = self.worker();
        let mut st = worker.state.lock();
        st.generation = st.generation.wrapping_add(1);
        st.pending_sets += 1;
        let next = st.muted.map(|m| !m);
        st.muted = next;
        drop(st);
        let _ = worker.cmd_tx.send(Cmd::SetMute(next));
        next
    }
}

#[derive(Debug, Default)]
struct MicState {
    muted: Option<bool>,
    /// Set commands queued or in flight; refresh results are discarded while non-zero.
    pending_sets: u32,
    /// Bumped by every toggle so a refresh that raced a toggle is discarded.
    generation: u64,
}

enum Cmd {
    /// `Some(v)`: set mute to `v`; `None`: toggle (state was unknown).
    SetMute(Option<bool>),
    Refresh,
    Stop,
}

struct MicWorker {
    state: Arc<Mutex<MicState>>,
    cmd_tx: Sender<Cmd>,
    thread: Option<JoinHandle<()>>,
}

impl MicWorker {
    /// Returns the process-wide worker, starting it if no session currently holds one.
    fn shared() -> Arc<Self> {
        static SHARED: Mutex<Weak<MicWorker>> = Mutex::new(Weak::new());
        let mut slot = SHARED.lock();
        if let Some(w) = slot.upgrade() {
            return w;
        }
        let w = Arc::new(Self::start());
        *slot = Arc::downgrade(&w);
        w
    }

    fn start() -> Self {
        let state = Arc::new(Mutex::new(MicState::default()));
        let (cmd_tx, cmd_rx) = unbounded();
        let thread = {
            let state = Arc::clone(&state);
            let cmd_tx = cmd_tx.clone();
            thread::Builder::new()
                .name("ds-mic-mute".to_owned())
                .spawn(move || worker_thread(&state, &cmd_tx, &cmd_rx))
                .map_err(|e| info!(error = %e, "Could not spawn mic mute worker"))
                .ok()
        };
        Self {
            state,
            cmd_tx,
            thread,
        }
    }
}

impl Drop for MicWorker {
    fn drop(&mut self) {
        let _ = self.cmd_tx.send(Cmd::Stop);
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
    }
}

/// `pactl subscribe` child plus the thread forwarding its source/server events as refreshes.
struct Subscription {
    child: Child,
    reader: Option<JoinHandle<()>>,
}

impl Subscription {
    fn spawn(cmd_tx: &Sender<Cmd>) -> Option<Self> {
        let mut child = pactl_command()
            .arg("subscribe")
            .stdout(Stdio::piped())
            .spawn()
            .ok()?;
        let stdout = child.stdout.take()?;
        let tx = cmd_tx.clone();
        let reader = thread::Builder::new()
            .name("ds-mic-events".to_owned())
            .spawn(move || {
                for line in BufReader::new(stdout).lines() {
                    let Ok(line) = line else { break };
                    if is_relevant_event(&line) {
                        let _ = tx.send(Cmd::Refresh);
                    }
                }
            });
        match reader {
            Ok(reader) => Some(Self {
                child,
                reader: Some(reader),
            }),
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                None
            }
        }
    }

    fn is_alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(r) = self.reader.take() {
            let _ = r.join();
        }
    }
}

/// `pactl subscribe` lines that can change the default source's mute state: the source
/// itself, sources appearing/disappearing, and server changes (new default source).
fn is_relevant_event(line: &str) -> bool {
    line.starts_with("Event ") && (line.contains(" on source ") || line.ends_with(" on server"))
}

fn worker_thread(state: &Mutex<MicState>, cmd_tx: &Sender<Cmd>, cmd_rx: &Receiver<Cmd>) {
    let mut sub = Subscription::spawn(cmd_tx);
    let mut available = true;
    let mut next_refresh = Instant::now();
    loop {
        let interval = if !available {
            REFRESH_UNAVAILABLE
        } else if sub.as_mut().is_some_and(Subscription::is_alive) {
            REFRESH_SUBSCRIBED
        } else {
            REFRESH_POLLING
        };

        let mut refresh = false;
        match cmd_rx.recv_timeout(next_refresh.saturating_duration_since(Instant::now())) {
            Ok(cmd) => {
                // Apply this command and everything already queued, then refresh once.
                let mut cmd = Some(cmd);
                while let Some(c) = cmd.take().or_else(|| cmd_rx.try_recv().ok()) {
                    match c {
                        Cmd::Stop => return,
                        Cmd::Refresh => refresh = true,
                        Cmd::SetMute(target) => {
                            let arg = match target {
                                Some(true) => "1",
                                Some(false) => "0",
                                None => "toggle",
                            };
                            if run_pactl(&["set-source-mute", DEFAULT_SOURCE, arg]).is_none() {
                                debug!("pactl set-source-mute failed");
                            }
                            let mut st = state.lock();
                            st.pending_sets = st.pending_sets.saturating_sub(1);
                            refresh = true;
                        }
                    }
                }
            }
            Err(RecvTimeoutError::Timeout) => refresh = true,
            Err(RecvTimeoutError::Disconnected) => return,
        }

        if refresh {
            let generation = state.lock().generation;
            let result = run_pactl(&["get-source-mute", DEFAULT_SOURCE]);
            let muted = result.as_deref().and_then(parse_mute);
            if result.is_none() && available {
                info!(
                    "Cannot read the system microphone's mute state (is PulseAudio/PipeWire \
                     running and pactl installed?); mic mute sync is paused"
                );
            } else if result.is_some() && !available {
                info!("System microphone mute sync is working again");
            }
            available = result.is_some();
            let mut st = state.lock();
            if st.pending_sets == 0 && st.generation == generation {
                st.muted = muted;
            }
            drop(st);
            next_refresh = Instant::now() + interval;

            if available && sub.as_mut().is_none_or(|s| !s.is_alive()) {
                sub = Subscription::spawn(cmd_tx);
            }
        }
    }
}

fn pactl_command() -> Command {
    let mut cmd = Command::new("pactl");
    // Output strings ("Mute: yes") are localised otherwise.
    cmd.env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd
}

/// Runs `pactl` with a timeout; returns stdout on success.
pub(super) fn run_pactl(args: &[&str]) -> Option<String> {
    let mut child = pactl_command()
        .args(args)
        .stdout(Stdio::piped())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + PACTL_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(2)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    if !status.success() {
        return None;
    }
    // The output is tiny and the process has exited, so this cannot block.
    let mut out = String::new();
    std::io::Read::read_to_string(child.stdout.as_mut()?, &mut out).ok()?;
    Some(out)
}

fn parse_mute(output: &str) -> Option<bool> {
    let value = output
        .lines()
        .find_map(|l| l.trim().strip_prefix("Mute:"))?;
    match value.trim() {
        "yes" => Some(true),
        "no" => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_pactl_mute_output() {
        assert_eq!(parse_mute("Mute: yes\n"), Some(true));
        assert_eq!(parse_mute("Mute: no\n"), Some(false));
        assert_eq!(parse_mute("garbage"), None);
        assert_eq!(parse_mute(""), None);
    }

    #[test]
    fn filters_subscribe_events() {
        assert!(is_relevant_event("Event 'change' on source #173"));
        assert!(is_relevant_event("Event 'new' on source #12"));
        assert!(is_relevant_event("Event 'change' on server"));
        assert!(!is_relevant_event("Event 'change' on source-output #5"));
        assert!(!is_relevant_event("Event 'change' on client #7860"));
        assert!(!is_relevant_event("Event 'change' on sink #1"));
        assert!(!is_relevant_event("Event 'change' on card #165"));
    }

    #[test]
    fn is_muted_never_blocks() {
        let ctl = WindowsMicControl::new();
        for _ in 0..10 {
            let t = Instant::now();
            let _ = ctl.is_muted();
            assert!(t.elapsed() < Duration::from_millis(20));
            thread::sleep(Duration::from_millis(5));
        }
        // Dropping the last control stops the worker (and its `pactl subscribe`) promptly.
        let t = Instant::now();
        drop(ctl);
        assert!(t.elapsed() < Duration::from_secs(1));
    }

    /// Toggles the real default microphone twice (ending in its original state).
    /// Run with `cargo test -- --ignored mic`.
    #[test]
    #[ignore = "briefly toggles the real default microphone"]
    fn live_mic_toggle_predicts_and_restores() {
        let ctl = WindowsMicControl::new();
        let deadline = Instant::now() + Duration::from_secs(3);
        while ctl.is_muted().is_none() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        let Some(initial) = ctl.is_muted() else {
            return; // no pactl / sound server here
        };

        let t = Instant::now();
        assert_eq!(ctl.toggle_mute(), Some(!initial));
        assert_eq!(ctl.is_muted(), Some(!initial));
        assert_eq!(ctl.toggle_mute(), Some(initial));
        assert!(t.elapsed() < Duration::from_millis(50));

        // Shared worker: a second control sees the same cached state.
        let other = WindowsMicControl::new();
        assert_eq!(other.is_muted(), Some(initial));
        assert!(Arc::ptr_eq(
            ctl.worker.get().unwrap(),
            other.worker.get_or_init(MicWorker::shared)
        ));

        // After both toggles are applied the real state settles back to the original.
        let deadline = Instant::now() + Duration::from_secs(3);
        while ctl.worker().state.lock().pending_sets > 0 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        thread::sleep(Duration::from_millis(200));
        assert_eq!(ctl.is_muted(), Some(initial));
        let real = run_pactl(&["get-source-mute", DEFAULT_SOURCE]).and_then(|o| parse_mute(&o));
        assert_eq!(real, Some(initial));
    }
}
