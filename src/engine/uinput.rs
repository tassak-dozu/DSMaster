//! Minimal process-wide uinput virtual input devices (Linux only).
//!
//! [`LazyDevice`] creates its `/dev/uinput` device on first use and keeps it for the lifetime
//! of the process (the kernel destroys it when the fd is closed at exit). All callers share one
//! device per kind behind a mutex, so concurrent controller sessions inject through the same
//! virtual keyboard/mouse.
//!
//! A freshly created device is not opened by the compositor/libinput until udev has processed
//! it (typically 50–150 ms). Events written before that are silently lost, so events emitted
//! during a short warm-up window after creation are queued and flushed by a helper thread once
//! the window has elapsed, preserving their order relative to later events.

use std::fs::File;
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use tracing::{debug, info, warn};

use crate::emu::vigem::UINPUT_PATH;
pub(crate) use crate::emu::vigem::sys::{EV_KEY, EV_REL, EV_SYN};
use crate::emu::vigem::sys::{
    InputEvent, SYN_REPORT, UI_DEV_CREATE, UI_DEV_SETUP, UI_SET_EVBIT, UI_SET_KEYBIT,
    UI_SET_RELBIT, input_event, input_event_bytes, ioctl_int, ioctl_ptr,
};
use crate::hid::linux_sys::open_raw;

const BUS_VIRTUAL: u16 = 0x06;
/// How long events are held back after device creation so libinput can open the device.
const WARMUP: Duration = Duration::from_millis(200);
const OPEN_RETRY: Duration = Duration::from_secs(2);

/// One raw evdev event (`type`, `code`, `value`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RawEvent {
    pub kind: u16,
    pub code: u16,
    pub value: i32,
}

impl RawEvent {
    #[inline]
    pub(crate) const fn key(code: u16, down: bool) -> Self {
        Self {
            kind: EV_KEY,
            code,
            value: down as i32,
        }
    }

    #[inline]
    pub(crate) const fn rel(code: u16, value: i32) -> Self {
        Self {
            kind: EV_REL,
            code,
            value,
        }
    }

    #[inline]
    pub(crate) const fn syn() -> Self {
        Self {
            kind: EV_SYN,
            code: SYN_REPORT,
            value: 0,
        }
    }
}

/// Static description of a virtual device's capabilities.
pub(crate) struct DeviceSpec {
    pub name: &'static str,
    pub product: u16,
    pub keys: fn() -> Vec<u16>,
    pub rels: &'static [u16],
}

struct Created {
    file: File,
    ready_at: Instant,
    /// Events held back during the warm-up; non-empty exactly while a flush is scheduled.
    pending: Vec<RawEvent>,
}

enum State {
    Uninit,
    RetryAt(Instant),
    Ready(Created),
}

impl State {
    /// A failed open can recover after in-app permission setup. Only the first failure is logged.
    fn open_if_due(&mut self, now: Instant, name: &str, open: impl FnOnce() -> io::Result<File>) {
        match self {
            Self::Ready(_) => return,
            Self::RetryAt(deadline) if now < *deadline => return,
            _ => {}
        }
        *self = match open() {
            Ok(file) => {
                info!(name, "Created virtual input device");
                Self::Ready(Created {
                    file,
                    ready_at: Instant::now() + WARMUP,
                    pending: Vec::new(),
                })
            }
            Err(error) => {
                if matches!(self, Self::Uninit) {
                    warn!(name, %error, "Could not create the virtual input device. Open Settings → System permissions to enable keyboard and mouse mappings.");
                }
                Self::RetryAt(now + OPEN_RETRY)
            }
        };
    }
}

/// A uinput device that is created on first [`LazyDevice::emit`].
pub(crate) struct LazyDevice {
    spec: DeviceSpec,
    state: Mutex<State>,
}

impl LazyDevice {
    pub(crate) const fn new(spec: DeviceSpec) -> Self {
        Self {
            spec,
            state: Mutex::new(State::Uninit),
        }
    }

    /// Writes `events` (which should end with a `SYN_REPORT`) to the device in one `write`,
    /// creating the device on first use. No-op if uinput is unavailable (logged once).
    pub(crate) fn emit(&'static self, events: &[RawEvent]) {
        if events.is_empty() {
            return;
        }
        let mut state = self.state.lock();
        state.open_if_due(Instant::now(), self.spec.name, || create_device(&self.spec));
        let State::Ready(dev) = &mut *state else {
            return;
        };
        let flush_scheduled = !dev.pending.is_empty();
        if !flush_scheduled && Instant::now() >= dev.ready_at {
            write_events(&mut dev.file, events, self.spec.name);
            return;
        }
        dev.pending.extend_from_slice(events);
        if flush_scheduled {
            return;
        }
        let wait = dev.ready_at.saturating_duration_since(Instant::now());
        let spawned = thread::Builder::new()
            .name("ds-uinput-warmup".to_owned())
            .spawn(move || {
                thread::sleep(wait);
                self.flush_pending();
            });
        if spawned.is_err() {
            // Could not defer: write immediately rather than dropping the events.
            let pending = std::mem::take(&mut dev.pending);
            write_events(&mut dev.file, &pending, self.spec.name);
        }
    }

    fn flush_pending(&self) {
        if let State::Ready(dev) = &mut *self.state.lock() {
            let pending = std::mem::take(&mut dev.pending);
            write_events(&mut dev.file, &pending, self.spec.name);
        }
    }

    /// Creates the device now if it does not exist yet. Returns whether it is available.
    #[cfg(test)]
    pub(crate) fn ensure_created(&'static self) -> bool {
        // An empty SYN_REPORT frame is harmless for every consumer.
        self.emit(&[RawEvent::syn()]);
        matches!(*self.state.lock(), State::Ready(_))
    }
}

fn write_events(file: &mut File, events: &[RawEvent], name: &str) {
    if events.is_empty() {
        return;
    }
    let raw: Vec<InputEvent> = events
        .iter()
        .map(|ev| input_event(ev.kind, ev.code, ev.value))
        .collect();
    if let Err(e) = file.write_all(input_event_bytes(&raw)) {
        debug!(name, error = %e, "uinput write failed");
    }
}

fn create_device(spec: &DeviceSpec) -> io::Result<File> {
    let file = File::from(open_raw(
        Path::new(UINPUT_PATH),
        libc::O_WRONLY | libc::O_NONBLOCK,
    )?);
    let fd = file.as_raw_fd();

    let keys = (spec.keys)();
    if !keys.is_empty() {
        ioctl_int(fd, UI_SET_EVBIT, EV_KEY.into())?;
        for key in keys {
            ioctl_int(fd, UI_SET_KEYBIT, key.into())?;
        }
    }
    if !spec.rels.is_empty() {
        ioctl_int(fd, UI_SET_EVBIT, EV_REL.into())?;
        for &rel in spec.rels {
            ioctl_int(fd, UI_SET_RELBIT, rel.into())?;
        }
    }

    // SAFETY: `uinput_setup` is plain old data.
    let mut setup: libc::uinput_setup = unsafe { std::mem::zeroed() };
    setup.id.bustype = BUS_VIRTUAL;
    setup.id.product = spec.product;
    setup.id.version = 1;
    for (dst, &src) in setup.name[..libc::UINPUT_MAX_NAME_SIZE - 1]
        .iter_mut()
        .zip(spec.name.as_bytes())
    {
        *dst = src as libc::c_char;
    }
    ioctl_ptr(fd, UI_DEV_SETUP, &mut setup)?;
    ioctl_int(fd, UI_DEV_CREATE, 0)?;
    Ok(file)
}

/// Returns the `/proc/bus/input/devices` block for a device named `name`, if present.
#[cfg(test)]
pub(crate) fn proc_input_device(name: &str) -> Option<String> {
    let all = std::fs::read_to_string("/proc/bus/input/devices").ok()?;
    all.split("\n\n")
        .find(|block| block.contains(&format!("N: Name=\"{name}\"")))
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_opens_on_later_input_after_permissions_change() {
        let mut state = State::Uninit;
        let now = Instant::now();
        state.open_if_due(now, "keyboard", || {
            Err(io::ErrorKind::PermissionDenied.into())
        });
        assert!(matches!(state, State::RetryAt(_)));
        state.open_if_due(now, "keyboard", || panic!("retried before the deadline"));
        state.open_if_due(now + OPEN_RETRY, "keyboard", || File::open("/dev/null"));
        assert!(matches!(state, State::Ready(_)));
        state.open_if_due(now + OPEN_RETRY, "keyboard", || {
            panic!("reopened an active device")
        });
    }
}
