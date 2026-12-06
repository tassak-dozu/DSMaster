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

use std::ffi::c_int;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::thread;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use tracing::{debug, info, warn};

pub(crate) const EV_SYN: u16 = 0x00;
pub(crate) const EV_KEY: u16 = 0x01;
pub(crate) const EV_REL: u16 = 0x02;
pub(crate) const SYN_REPORT: u16 = 0;

const BUS_VIRTUAL: u16 = 0x06;
const UINPUT_PATH: &str = "/dev/uinput";
/// How long events are held back after device creation so libinput can open the device.
const WARMUP: Duration = Duration::from_millis(200);

const IOC_WRITE: u32 = 1;
const fn ioc(dir: u32, nr: u32, size: usize) -> u32 {
    (dir << 30) | ((size as u32) << 16) | ((b'U' as u32) << 8) | nr
}
const UI_DEV_CREATE: u32 = ioc(0, 1, 0);
const UI_DEV_SETUP: u32 = ioc(IOC_WRITE, 3, size_of::<libc::uinput_setup>());
const UI_SET_EVBIT: u32 = ioc(IOC_WRITE, 100, size_of::<c_int>());
const UI_SET_KEYBIT: u32 = ioc(IOC_WRITE, 101, size_of::<c_int>());
const UI_SET_RELBIT: u32 = ioc(IOC_WRITE, 102, size_of::<c_int>());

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
    pending: Vec<RawEvent>,
    flush_scheduled: bool,
}

enum State {
    Uninit,
    Unavailable,
    Ready(Created),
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
        if matches!(*state, State::Uninit) {
            *state = match create_device(&self.spec) {
                Ok(file) => {
                    info!(name = self.spec.name, "Created uinput virtual device");
                    State::Ready(Created {
                        file,
                        ready_at: Instant::now() + WARMUP,
                        pending: Vec::new(),
                        flush_scheduled: false,
                    })
                }
                Err(e) => {
                    warn!(
                        name = self.spec.name,
                        error = %e,
                        "uinput unavailable; key/mouse injection disabled (check that the uinput \
                         module is loaded and /dev/uinput is accessible)"
                    );
                    State::Unavailable
                }
            };
        }
        let State::Ready(dev) = &mut *state else {
            return;
        };
        if dev.flush_scheduled || Instant::now() < dev.ready_at {
            dev.pending.extend_from_slice(events);
            if !dev.flush_scheduled {
                dev.flush_scheduled = true;
                let wait = dev.ready_at.saturating_duration_since(Instant::now());
                let spawned = thread::Builder::new()
                    .name("ds-uinput-warmup".to_owned())
                    .spawn(move || {
                        thread::sleep(wait);
                        self.flush_pending();
                    });
                if spawned.is_err() {
                    // Could not defer: write immediately rather than dropping the events.
                    dev.flush_scheduled = false;
                    let pending = std::mem::take(&mut dev.pending);
                    write_events(&mut dev.file, &pending, self.spec.name);
                }
            }
            return;
        }
        write_events(&mut dev.file, events, self.spec.name);
    }

    fn flush_pending(&self) {
        let mut state = self.state.lock();
        if let State::Ready(dev) = &mut *state {
            let pending = std::mem::take(&mut dev.pending);
            dev.flush_scheduled = false;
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
    let mut raw: Vec<libc::input_event> = Vec::with_capacity(events.len());
    for ev in events {
        // SAFETY: `input_event` is plain old data; all-zero is a valid value (timestamp 0
        // is replaced by the kernel).
        let mut out: libc::input_event = unsafe { std::mem::zeroed() };
        out.type_ = ev.kind;
        out.code = ev.code;
        out.value = ev.value;
        raw.push(out);
    }
    // SAFETY: `raw` is a contiguous slice of `repr(C)` structs; viewing it as bytes is sound.
    let bytes = unsafe {
        std::slice::from_raw_parts(
            raw.as_ptr().cast::<u8>(),
            raw.len() * size_of::<libc::input_event>(),
        )
    };
    if let Err(e) = file.write_all(bytes) {
        debug!(name, error = %e, "uinput write failed");
    }
}

fn create_device(spec: &DeviceSpec) -> std::io::Result<File> {
    let file = OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(UINPUT_PATH)?;
    let fd = file.as_raw_fd();

    let ioctl_int = |req: u32, arg: u16| -> std::io::Result<()> {
        // SAFETY: `fd` is a valid uinput fd; these requests take an `int` by value.
        let rc = unsafe { libc::ioctl(fd, req as _, c_int::from(arg)) };
        if rc < 0 {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(())
        }
    };

    let keys = (spec.keys)();
    if !keys.is_empty() {
        ioctl_int(UI_SET_EVBIT, EV_KEY)?;
        for &key in &keys {
            ioctl_int(UI_SET_KEYBIT, key)?;
        }
    }
    if !spec.rels.is_empty() {
        ioctl_int(UI_SET_EVBIT, EV_REL)?;
        for &rel in spec.rels {
            ioctl_int(UI_SET_RELBIT, rel)?;
        }
    }

    // SAFETY: `uinput_setup` is plain old data.
    let mut setup: libc::uinput_setup = unsafe { std::mem::zeroed() };
    setup.id.bustype = BUS_VIRTUAL;
    setup.id.vendor = 0;
    setup.id.product = spec.product;
    setup.id.version = 1;
    for (dst, &src) in setup.name.iter_mut().zip(
        spec.name
            .as_bytes()
            .iter()
            .take(libc::UINPUT_MAX_NAME_SIZE - 1),
    ) {
        *dst = src as libc::c_char;
    }
    // SAFETY: valid fd and a properly initialised `uinput_setup`.
    if unsafe { libc::ioctl(fd, UI_DEV_SETUP as _, &setup as *const libc::uinput_setup) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: valid fd; UI_DEV_CREATE takes no argument.
    if unsafe { libc::ioctl(fd, UI_DEV_CREATE as _) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ioctl_numbers_match_kernel_headers() {
        assert_eq!(UI_DEV_CREATE, 0x5501);
        assert_eq!(UI_DEV_SETUP, 0x405c_5503);
        assert_eq!(UI_SET_EVBIT, 0x4004_5564);
        assert_eq!(UI_SET_KEYBIT, 0x4004_5565);
        assert_eq!(UI_SET_RELBIT, 0x4004_5566);
    }

    /// Returns the `/proc/bus/input/devices` block for a device named `name`, if present.
    pub(crate) fn proc_input_device(name: &str) -> Option<String> {
        let all = std::fs::read_to_string("/proc/bus/input/devices").ok()?;
        all.split("\n\n")
            .find(|block| block.contains(&format!("N: Name=\"{name}\"")))
            .map(str::to_owned)
    }
}

#[cfg(test)]
pub(crate) use tests::proc_input_device;
