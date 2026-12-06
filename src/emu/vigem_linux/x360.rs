//! Virtual Xbox 360 controller on Linux via `/dev/uinput`.
//!
//! The device mirrors what the kernel `xpad` driver registers for a wired Xbox 360 pad
//! (`"Microsoft X-Box 360 pad"`, `BUS_USB 045E:028E`, same key / axis set, ranges, fuzz/flat and
//! axis polarity) so SDL, Steam Input, Wine/Proton and native games treat it as the real thing.
//!
//! Force feedback follows `ff-memless` semantics (which is what `xpad` uses): up to
//! [`FF_MAX_EFFECTS`] uploaded `FF_RUMBLE` / `FF_PERIODIC` effects, `EV_FF` play/stop with
//! replay delay/length and repeat count, and `FF_GAIN`. The combined strong/weak magnitudes are
//! converted to the XUSB `(large_motor, small_motor)` bytes exactly as `xpad` builds its rumble
//! packet (`magnitude >> 8`) and published through the same single-word mailbox the Windows
//! ViGEm backend uses.

use std::ffi::CString;
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use tracing::{debug, trace, warn};

use super::VigemClient;
use super::ioctl::XusbReport;
use super::sys::{
    self, IOC_NONE, IOC_READ, IOC_WRITE, StopSignal, Wake, ioc, ioctl_int, ioctl_ptr, read_record,
    wait_readable, write_record,
};
use crate::emu::mapping::{
    XINPUT_GAMEPAD_A, XINPUT_GAMEPAD_B, XINPUT_GAMEPAD_BACK, XINPUT_GAMEPAD_DPAD_DOWN,
    XINPUT_GAMEPAD_DPAD_LEFT, XINPUT_GAMEPAD_DPAD_RIGHT, XINPUT_GAMEPAD_DPAD_UP,
    XINPUT_GAMEPAD_GUIDE, XINPUT_GAMEPAD_LEFT_SHOULDER, XINPUT_GAMEPAD_LEFT_THUMB,
    XINPUT_GAMEPAD_RIGHT_SHOULDER, XINPUT_GAMEPAD_RIGHT_THUMB, XINPUT_GAMEPAD_START,
    XINPUT_GAMEPAD_X, XINPUT_GAMEPAD_Y, map_to_xusb,
};
use crate::emu::{EmuError, FeedbackState, VirtualController};
use crate::engine::processing::ProcessedInput;

// ---- Kernel ABI (linux/input.h, linux/input-event-codes.h, linux/uinput.h) ----

pub(crate) const EV_SYN: u16 = 0x00;
pub(crate) const EV_KEY: u16 = 0x01;
pub(crate) const EV_ABS: u16 = 0x03;
pub(crate) const EV_FF: u16 = 0x15;
const EV_UINPUT: u16 = 0x0101;
const SYN_REPORT: u16 = 0;
const UI_FF_UPLOAD: u16 = 1;
const UI_FF_ERASE: u16 = 2;

const BTN_A: u16 = 0x130;
const BTN_B: u16 = 0x131;
const BTN_X: u16 = 0x133;
const BTN_Y: u16 = 0x134;
const BTN_TL: u16 = 0x136;
const BTN_TR: u16 = 0x137;
const BTN_SELECT: u16 = 0x13A;
const BTN_START: u16 = 0x13B;
const BTN_MODE: u16 = 0x13C;
const BTN_THUMBL: u16 = 0x13D;
const BTN_THUMBR: u16 = 0x13E;

const ABS_X: u16 = 0x00;
const ABS_Y: u16 = 0x01;
const ABS_Z: u16 = 0x02;
const ABS_RX: u16 = 0x03;
const ABS_RY: u16 = 0x04;
const ABS_RZ: u16 = 0x05;
const ABS_HAT0X: u16 = 0x10;
const ABS_HAT0Y: u16 = 0x11;

pub(crate) const FF_RUMBLE: u16 = 0x50;
const FF_PERIODIC: u16 = 0x51;
const FF_SQUARE: u16 = 0x58;
const FF_TRIANGLE: u16 = 0x59;
const FF_SINE: u16 = 0x5A;
const FF_SAW_UP: u16 = 0x5B;
const FF_SAW_DOWN: u16 = 0x5C;
const FF_GAIN: u16 = 0x60;

const BUS_USB: u16 = 0x03;
pub(crate) const XPAD_NAME: &str = "Microsoft X-Box 360 pad";
const XPAD_VENDOR: u16 = 0x045E;
const XPAD_PRODUCT: u16 = 0x028E;
const XPAD_VERSION: u16 = 0x0110;
const VIRTUAL_PHYS: &str = "dsmaster-virtual";

/// `ff-memless` supports at most 16 simultaneously uploaded effects (`FF_MEMLESS_EFFECTS`).
pub(crate) const FF_MAX_EFFECTS: usize = 16;

const EINVAL: i32 = 22;

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
struct InputId {
    bustype: u16,
    vendor: u16,
    product: u16,
    version: u16,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct UinputSetup {
    id: InputId,
    name: [u8; 80],
    ff_effects_max: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
struct InputAbsinfo {
    value: i32,
    minimum: i32,
    maximum: i32,
    fuzz: i32,
    flat: i32,
    resolution: i32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
struct UinputAbsSetup {
    code: u16,
    _pad: u16,
    absinfo: InputAbsinfo,
}

/// `struct input_event` on 64-bit Linux (`struct timeval` = two `long`s).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct InputEvent {
    pub(crate) tv_sec: i64,
    pub(crate) tv_usec: i64,
    pub(crate) kind: u16,
    pub(crate) code: u16,
    pub(crate) value: i32,
}

impl InputEvent {
    #[inline]
    pub(crate) const fn new(kind: u16, code: u16, value: i32) -> Self {
        Self {
            tv_sec: 0,
            tv_usec: 0,
            kind,
            code,
            value,
        }
    }
}

/// `struct ff_effect` (48 bytes on 64-bit: the effect union holds a pointer, hence 8-byte
/// alignment and the 2-byte hole before it).
#[repr(C, align(8))]
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct FfEffect {
    pub(crate) kind: u16,
    pub(crate) id: i16,
    pub(crate) direction: u16,
    pub(crate) trigger_button: u16,
    pub(crate) trigger_interval: u16,
    pub(crate) replay_length: u16,
    pub(crate) replay_delay: u16,
    _hole: u16,
    /// Effect-specific union (`ff_rumble_effect`, `ff_periodic_effect`, ...).
    pub(crate) u: [u8; 32],
}

impl FfEffect {
    /// Builds an `FF_RUMBLE` effect (`id = -1` asks the kernel to allocate a slot).
    #[allow(dead_code)]
    pub(crate) fn rumble(id: i16, strong: u16, weak: u16, length_ms: u16) -> Self {
        let mut e = Self {
            kind: FF_RUMBLE,
            id,
            replay_length: length_ms,
            ..Default::default()
        };
        e.u[0..2].copy_from_slice(&strong.to_ne_bytes());
        e.u[2..4].copy_from_slice(&weak.to_ne_bytes());
        e
    }

    #[inline]
    fn rumble_magnitudes(&self) -> (u16, u16) {
        (
            u16::from_ne_bytes([self.u[0], self.u[1]]),
            u16::from_ne_bytes([self.u[2], self.u[3]]),
        )
    }

    /// `ff_periodic_effect.magnitude` (`waveform`, `period` precede it).
    #[inline]
    fn periodic_magnitude(&self) -> i16 {
        i16::from_ne_bytes([self.u[4], self.u[5]])
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
struct UinputFfUpload {
    request_id: u32,
    retval: i32,
    effect: FfEffect,
    old: FfEffect,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
struct UinputFfErase {
    request_id: u32,
    retval: i32,
    effect_id: u32,
}

const _: () = {
    assert!(size_of::<UinputSetup>() == 92);
    assert!(size_of::<UinputAbsSetup>() == 28);
    assert!(size_of::<InputEvent>() == 24);
    assert!(size_of::<FfEffect>() == 48);
    assert!(size_of::<UinputFfUpload>() == 104);
    assert!(size_of::<UinputFfErase>() == 12);
};

const UI_DEV_CREATE: u32 = ioc(IOC_NONE, b'U', 1, 0);
const UI_DEV_DESTROY: u32 = ioc(IOC_NONE, b'U', 2, 0);
const UI_DEV_SETUP: u32 = ioc(IOC_WRITE, b'U', 3, size_of::<UinputSetup>());
const UI_ABS_SETUP: u32 = ioc(IOC_WRITE, b'U', 4, size_of::<UinputAbsSetup>());
const UI_SET_EVBIT: u32 = ioc(IOC_WRITE, b'U', 100, size_of::<libc::c_int>());
const UI_SET_KEYBIT: u32 = ioc(IOC_WRITE, b'U', 101, size_of::<libc::c_int>());
const UI_SET_ABSBIT: u32 = ioc(IOC_WRITE, b'U', 103, size_of::<libc::c_int>());
const UI_SET_FFBIT: u32 = ioc(IOC_WRITE, b'U', 107, size_of::<libc::c_int>());
const UI_SET_PHYS: u32 = ioc(IOC_WRITE, b'U', 108, size_of::<*const libc::c_char>());
const UI_BEGIN_FF_UPLOAD: u32 = ioc(IOC_READ | IOC_WRITE, b'U', 200, size_of::<UinputFfUpload>());
const UI_END_FF_UPLOAD: u32 = ioc(IOC_WRITE, b'U', 201, size_of::<UinputFfUpload>());
const UI_BEGIN_FF_ERASE: u32 = ioc(IOC_READ | IOC_WRITE, b'U', 202, size_of::<UinputFfErase>());
const UI_END_FF_ERASE: u32 = ioc(IOC_WRITE, b'U', 203, size_of::<UinputFfErase>());
const UI_GET_SYSNAME_LEN: usize = 64;
const UI_GET_SYSNAME: u32 = ioc(IOC_READ, b'U', 44, UI_GET_SYSNAME_LEN);

/// Keys registered by `xpad` for an Xbox 360 pad (D-pad is reported as a hat).
const XPAD_KEYS: [(u16, u16); 11] = [
    (BTN_A, XINPUT_GAMEPAD_A),
    (BTN_B, XINPUT_GAMEPAD_B),
    (BTN_X, XINPUT_GAMEPAD_X),
    (BTN_Y, XINPUT_GAMEPAD_Y),
    (BTN_TL, XINPUT_GAMEPAD_LEFT_SHOULDER),
    (BTN_TR, XINPUT_GAMEPAD_RIGHT_SHOULDER),
    (BTN_SELECT, XINPUT_GAMEPAD_BACK),
    (BTN_START, XINPUT_GAMEPAD_START),
    (BTN_MODE, XINPUT_GAMEPAD_GUIDE),
    (BTN_THUMBL, XINPUT_GAMEPAD_LEFT_THUMB),
    (BTN_THUMBR, XINPUT_GAMEPAD_RIGHT_THUMB),
];

/// `(code, min, max, fuzz, flat)` exactly as `xpad` calls `input_set_abs_params`.
const XPAD_ABS: [(u16, i32, i32, i32, i32); 8] = [
    (ABS_X, -32768, 32767, 16, 128),
    (ABS_Y, -32768, 32767, 16, 128),
    (ABS_RX, -32768, 32767, 16, 128),
    (ABS_RY, -32768, 32767, 16, 128),
    (ABS_Z, 0, 255, 0, 0),
    (ABS_RZ, 0, 255, 0, 0),
    (ABS_HAT0X, -1, 1, 0, 0),
    (ABS_HAT0Y, -1, 1, 0, 0),
];

/// FF capabilities of an `xpad` device (`FF_RUMBLE` + what `ff-memless` emulates on top).
const XPAD_FF: [u16; 8] = [
    FF_RUMBLE,
    FF_PERIODIC,
    FF_SQUARE,
    FF_TRIANGLE,
    FF_SINE,
    FF_SAW_UP,
    FF_SAW_DOWN,
    FF_GAIN,
];

/// Number of evdev values carried per report (11 keys + 8 axes).
const XPAD_VALUE_COUNT: usize = XPAD_KEYS.len() + XPAD_ABS.len();

/// Converts an XUSB report into the evdev `(type, code, value)` set `xpad` would emit.
///
/// Polarity matches `xpad_process_packet`: X axes pass through, Y axes are bitwise-inverted
/// (`~v`, i.e. evdev "down is positive" vs. XInput "up is positive"), hat X/Y are
/// `right - left` / `down - up`.
pub(crate) fn xusb_to_evdev(report: &XusbReport) -> [(u16, u16, i32); XPAD_VALUE_COUNT] {
    let b = report.buttons;
    let bit = |mask: u16| i32::from(b & mask != 0);
    let mut out = [(0u16, 0u16, 0i32); XPAD_VALUE_COUNT];
    for (slot, &(code, mask)) in out.iter_mut().zip(XPAD_KEYS.iter()) {
        *slot = (EV_KEY, code, bit(mask));
    }
    let abs = [
        (ABS_X, report.thumb_lx as i32),
        (ABS_Y, !report.thumb_ly as i32),
        (ABS_RX, report.thumb_rx as i32),
        (ABS_RY, !report.thumb_ry as i32),
        (ABS_Z, report.left_trigger as i32),
        (ABS_RZ, report.right_trigger as i32),
        (
            ABS_HAT0X,
            bit(XINPUT_GAMEPAD_DPAD_RIGHT) - bit(XINPUT_GAMEPAD_DPAD_LEFT),
        ),
        (
            ABS_HAT0Y,
            bit(XINPUT_GAMEPAD_DPAD_DOWN) - bit(XINPUT_GAMEPAD_DPAD_UP),
        ),
    ];
    for (slot, (code, value)) in out[XPAD_KEYS.len()..].iter_mut().zip(abs) {
        *slot = (EV_ABS, code, value);
    }
    out
}

// ---- ff-memless emulation ----

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FfKind {
    Rumble { strong: u16, weak: u16 },
    Periodic { magnitude: u16 },
}

#[derive(Debug, Clone, Copy)]
struct Playback {
    play_at: Instant,
    stop_at: Option<Instant>,
    count: u32,
}

#[derive(Debug, Clone, Copy)]
struct FfSlot {
    kind: FfKind,
    length: Duration,
    delay: Duration,
    playback: Option<Playback>,
}

impl FfSlot {
    fn schedule(&mut self, now: Instant, count: u32) {
        let play_at = now + self.delay;
        let stop_at = (!self.length.is_zero()).then(|| play_at + self.length);
        self.playback = Some(Playback {
            play_at,
            stop_at,
            count,
        });
    }
}

/// Memless force-feedback state machine (pure; driven by the uinput servicing thread).
#[derive(Debug, Clone)]
pub(crate) struct FfEngine {
    slots: [Option<FfSlot>; FF_MAX_EFFECTS],
    gain: u16,
}

impl Default for FfEngine {
    fn default() -> Self {
        Self {
            slots: [None; FF_MAX_EFFECTS],
            gain: 0xFFFF,
        }
    }
}

impl FfEngine {
    /// Handles `UI_FF_UPLOAD`; returns the `retval` for the kernel (0 or `-EINVAL`).
    ///
    /// Re-uploading a started effect restarts its replay timing (like `ml_ff_upload`), which is
    /// how SDL keeps a rumble alive while updating its magnitudes.
    pub(crate) fn upload(&mut self, effect: &FfEffect, now: Instant) -> i32 {
        let Ok(idx) = usize::try_from(effect.id) else {
            return -EINVAL;
        };
        if idx >= FF_MAX_EFFECTS {
            return -EINVAL;
        }
        let kind = match effect.kind {
            FF_RUMBLE => {
                let (strong, weak) = effect.rumble_magnitudes();
                FfKind::Rumble { strong, weak }
            }
            FF_PERIODIC => FfKind::Periodic {
                magnitude: effect.periodic_magnitude().unsigned_abs(),
            },
            _ => return -EINVAL,
        };
        let previous = self.slots[idx].and_then(|s| s.playback);
        let mut slot = FfSlot {
            kind,
            length: Duration::from_millis(effect.replay_length as u64),
            delay: Duration::from_millis(effect.replay_delay as u64),
            playback: None,
        };
        if let Some(p) = previous {
            slot.schedule(now, p.count);
        }
        self.slots[idx] = Some(slot);
        0
    }

    /// Handles `UI_FF_ERASE`; returns the `retval` for the kernel.
    pub(crate) fn erase(&mut self, id: u32) -> i32 {
        match self.slots.get_mut(id as usize) {
            Some(slot) => {
                *slot = None;
                0
            }
            None => -EINVAL,
        }
    }

    /// Handles an `EV_FF` play (`count > 0`) / stop (`count == 0`) event.
    pub(crate) fn playback(&mut self, id: u16, count: i32, now: Instant) {
        let Some(Some(slot)) = self.slots.get_mut(id as usize) else {
            return;
        };
        if count > 0 {
            slot.schedule(now, count as u32);
        } else {
            slot.playback = None;
        }
    }

    /// Handles `EV_FF / FF_GAIN`.
    pub(crate) fn set_gain(&mut self, gain: i32) {
        self.gain = gain.clamp(0, 0xFFFF) as u16;
    }

    /// Advances replay timers (repeat counts, expiry) and returns the combined
    /// `(strong, weak)` magnitudes like `ml_combine_effects`.
    pub(crate) fn magnitudes(&mut self, now: Instant) -> (u16, u16) {
        let gain = self.gain as u32;
        let (mut strong, mut weak) = (0u32, 0u32);
        for slot in self.slots.iter_mut().flatten() {
            let Some(mut p) = slot.playback else {
                continue;
            };
            // Expire / repeat finished plays.
            while let Some(stop_at) = p.stop_at {
                if now < stop_at {
                    break;
                }
                if p.count > 1 {
                    p.count -= 1;
                    p.play_at = stop_at + slot.delay;
                    p.stop_at = Some(p.play_at + slot.length);
                } else {
                    slot.playback = None;
                    break;
                }
            }
            if slot.playback.is_none() {
                continue;
            }
            slot.playback = Some(p);
            if now < p.play_at {
                continue;
            }
            match slot.kind {
                FfKind::Rumble { strong: s, weak: w } => {
                    strong += s as u32 * gain / 0xFFFF;
                    weak += w as u32 * gain / 0xFFFF;
                }
                FfKind::Periodic { magnitude } => {
                    let i = magnitude as u32 * gain / 0x7FFF;
                    strong += i;
                    weak += i;
                }
            }
        }
        (strong.min(0xFFFF) as u16, weak.min(0xFFFF) as u16)
    }

    /// Earliest future instant at which [`Self::magnitudes`] may change.
    pub(crate) fn next_deadline(&self, now: Instant) -> Option<Instant> {
        self.slots
            .iter()
            .flatten()
            .filter_map(|s| s.playback)
            .filter_map(|p| {
                if p.play_at > now {
                    Some(p.play_at)
                } else {
                    p.stop_at
                }
            })
            .min()
    }
}

/// Converts memless magnitudes to XUSB `(large_motor, small_motor)` exactly like `xpad`'s
/// Xbox 360 rumble packet (`strong / 256`, `weak / 256`).
#[inline]
pub(crate) const fn magnitudes_to_xusb_motors(strong: u16, weak: u16) -> (u8, u8) {
    ((strong >> 8) as u8, (weak >> 8) as u8)
}

/// Packs `(large, small)` into the Windows-compatible mailbox word (bit 24 = "new data").
#[inline]
const fn pack_mailbox(large: u8, small: u8) -> u32 {
    (1u32 << 24) | ((small as u32) << 8) | (large as u32)
}

// ---- uinput device ----

fn os_err(ctx: &'static str, e: std::io::Error) -> EmuError {
    EmuError::Os(ctx, e.raw_os_error().unwrap_or(0) as u32)
}

fn create_uinput_device(fd: RawFd) -> std::io::Result<()> {
    ioctl_int(fd, UI_SET_EVBIT, EV_KEY as i32)?;
    ioctl_int(fd, UI_SET_EVBIT, EV_ABS as i32)?;
    ioctl_int(fd, UI_SET_EVBIT, EV_FF as i32)?;
    for &(code, _) in &XPAD_KEYS {
        ioctl_int(fd, UI_SET_KEYBIT, code as i32)?;
    }
    for &(code, ..) in &XPAD_ABS {
        ioctl_int(fd, UI_SET_ABSBIT, code as i32)?;
    }
    for &code in &XPAD_FF {
        ioctl_int(fd, UI_SET_FFBIT, code as i32)?;
    }
    for &(code, minimum, maximum, fuzz, flat) in &XPAD_ABS {
        let mut abs = UinputAbsSetup {
            code,
            _pad: 0,
            absinfo: InputAbsinfo {
                value: 0,
                minimum,
                maximum,
                fuzz,
                flat,
                resolution: 0,
            },
        };
        ioctl_ptr(fd, UI_ABS_SETUP, &mut abs)?;
    }
    let mut setup = UinputSetup {
        id: InputId {
            bustype: BUS_USB,
            vendor: XPAD_VENDOR,
            product: XPAD_PRODUCT,
            version: XPAD_VERSION,
        },
        name: [0; 80],
        ff_effects_max: FF_MAX_EFFECTS as u32,
    };
    setup.name[..XPAD_NAME.len()].copy_from_slice(XPAD_NAME.as_bytes());
    ioctl_ptr(fd, UI_DEV_SETUP, &mut setup)?;
    if let Ok(phys) = CString::new(VIRTUAL_PHYS) {
        // Best effort: only used to tell DSMaster's own virtual devices apart.
        let _ = sys::ioctl_cstr(fd, UI_SET_PHYS, &phys);
    }
    ioctl_int(fd, UI_DEV_CREATE, 0)
}

fn uinput_sysname(fd: RawFd) -> Option<String> {
    let mut buf = [0u8; UI_GET_SYSNAME_LEN];
    ioctl_ptr(fd, UI_GET_SYSNAME, &mut buf).ok()?;
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    std::str::from_utf8(&buf[..end]).ok().map(str::to_owned)
}

pub struct Xbox360Target {
    fd: Arc<OwnedFd>,
    stop: Arc<StopSignal>,
    ff_thread: Option<JoinHandle<()>>,
    feedback_mailbox: Arc<AtomicU32>,
    last_values: [(u16, u16, i32); XPAD_VALUE_COUNT],
    sysname: Option<String>,
}

impl Xbox360Target {
    pub fn new(_client: &VigemClient) -> Result<Self, EmuError> {
        let fd = sys::open_rw_nonblock(super::UINPUT_PATH).map_err(|e| {
            warn!(error = %e, "cannot open {} for the virtual Xbox 360 pad", super::UINPUT_PATH);
            EmuError::DriverNotFound
        })?;
        create_uinput_device(fd.as_raw_fd()).map_err(|e| os_err("uinput device setup", e))?;
        let sysname = uinput_sysname(fd.as_raw_fd());

        let fd = Arc::new(fd);
        let stop = Arc::new(StopSignal::new().map_err(|e| os_err("eventfd", e))?);
        let feedback_mailbox = Arc::new(AtomicU32::new(0));

        let thread_fd = Arc::clone(&fd);
        let thread_stop = Arc::clone(&stop);
        let thread_mailbox = Arc::clone(&feedback_mailbox);
        let ff_thread = thread::Builder::new()
            .name("uinput-x360-ff".to_owned())
            .spawn(move || ff_loop(&thread_fd, &thread_stop, &thread_mailbox))
            .map_err(|e| os_err("spawn uinput ff thread", e))?;

        debug!(sysname = ?sysname, "created virtual Xbox 360 pad via uinput");

        // Kernel-side initial values are all zero; Y axes therefore start at 0, not `~0`.
        let mut last_values = xusb_to_evdev(&XusbReport::default());
        for v in &mut last_values {
            v.2 = 0;
        }

        Ok(Self {
            fd,
            stop,
            ff_thread: Some(ff_thread),
            feedback_mailbox,
            last_values,
            sysname,
        })
    }

    /// Writes the evdev events for every value that changed since the previous report,
    /// followed by a single `SYN_REPORT` (nothing is written when nothing changed).
    pub fn submit_raw(&mut self, report: XusbReport) -> Result<(), EmuError> {
        let values = xusb_to_evdev(&report);
        let mut events = [InputEvent::default(); XPAD_VALUE_COUNT + 1];
        let mut n = 0;
        for (new, old) in values.iter().zip(self.last_values.iter()) {
            if new.2 != old.2 {
                events[n] = InputEvent::new(new.0, new.1, new.2);
                n += 1;
            }
        }
        if n == 0 {
            return Ok(());
        }
        events[n] = InputEvent::new(EV_SYN, SYN_REPORT, 0);
        n += 1;
        // SAFETY: `InputEvent` is `repr(C)` plain data without padding; view as bytes.
        let bytes = unsafe {
            std::slice::from_raw_parts(events.as_ptr().cast::<u8>(), n * size_of::<InputEvent>())
        };
        write_record(self.fd.as_raw_fd(), bytes).map_err(|e| os_err("write /dev/uinput", e))?;
        self.last_values = values;
        Ok(())
    }

    /// `/sys/devices/virtual/input/<sysname>` of the created input device, if known.
    #[allow(dead_code)]
    pub(crate) fn sys_input_dir(&self) -> Option<PathBuf> {
        self.sysname
            .as_ref()
            .map(|s| PathBuf::from("/sys/devices/virtual/input").join(s))
    }
}

impl VirtualController for Xbox360Target {
    #[inline]
    fn submit(&mut self, input: &ProcessedInput) -> Result<(), EmuError> {
        let report = map_to_xusb(input);
        self.submit_raw(report)
    }

    #[inline]
    fn poll_feedback(&mut self) -> Option<FeedbackState> {
        let packed = self.feedback_mailbox.swap(0, Ordering::AcqRel);
        if (packed & (1 << 24)) == 0 {
            return None;
        }
        Some(FeedbackState {
            rumble: Some(((packed & 0xFF) as u8, ((packed >> 8) & 0xFF) as u8)),
            ..Default::default()
        })
    }
}

impl Drop for Xbox360Target {
    fn drop(&mut self) {
        self.stop.raise();
        if let Some(handle) = self.ff_thread.take() {
            let _ = handle.join();
        }
        let _ = ioctl_int(self.fd.as_raw_fd(), UI_DEV_DESTROY, 0);
    }
}

fn handle_ff_upload(fd: RawFd, request_id: u32, ff: &mut FfEngine) {
    let mut req = UinputFfUpload {
        request_id,
        ..Default::default()
    };
    if let Err(e) = ioctl_ptr(fd, UI_BEGIN_FF_UPLOAD, &mut req) {
        trace!(error = %e, "UI_BEGIN_FF_UPLOAD failed");
        return;
    }
    req.retval = ff.upload(&req.effect, Instant::now());
    if let Err(e) = ioctl_ptr(fd, UI_END_FF_UPLOAD, &mut req) {
        trace!(error = %e, "UI_END_FF_UPLOAD failed");
    }
}

fn handle_ff_erase(fd: RawFd, request_id: u32, ff: &mut FfEngine) {
    let mut req = UinputFfErase {
        request_id,
        ..Default::default()
    };
    if let Err(e) = ioctl_ptr(fd, UI_BEGIN_FF_ERASE, &mut req) {
        trace!(error = %e, "UI_BEGIN_FF_ERASE failed");
        return;
    }
    req.retval = ff.erase(req.effect_id);
    if let Err(e) = ioctl_ptr(fd, UI_END_FF_ERASE, &mut req) {
        trace!(error = %e, "UI_END_FF_ERASE failed");
    }
}

/// Services the uinput fd: FF upload/erase requests, play/stop/gain events and replay timers.
fn ff_loop(fd: &OwnedFd, stop: &StopSignal, mailbox: &AtomicU32) {
    let raw = fd.as_raw_fd();
    let mut ff = FfEngine::default();
    let mut last_motors = (0u8, 0u8);
    let mut events = [InputEvent::default(); 32];
    loop {
        let now = Instant::now();
        let timeout = ff
            .next_deadline(now)
            .map(|d| d.saturating_duration_since(now));
        match wait_readable(raw, stop, timeout) {
            Wake::Stop | Wake::Hangup => break,
            Wake::Timeout => {}
            Wake::Readable => loop {
                // SAFETY: `InputEvent` is plain data; any byte pattern is a valid value.
                let buf = unsafe {
                    std::slice::from_raw_parts_mut(
                        events.as_mut_ptr().cast::<u8>(),
                        size_of_val(&events),
                    )
                };
                let n = match read_record(raw, buf) {
                    Ok(Some(n)) if n > 0 => n / size_of::<InputEvent>(),
                    Ok(_) => break,
                    Err(e) => {
                        warn!(error = %e, "uinput read failed; stopping Xbox 360 FF servicing");
                        return;
                    }
                };
                for ev in &events[..n] {
                    match (ev.kind, ev.code) {
                        (EV_UINPUT, UI_FF_UPLOAD) => {
                            handle_ff_upload(raw, ev.value as u32, &mut ff)
                        }
                        (EV_UINPUT, UI_FF_ERASE) => handle_ff_erase(raw, ev.value as u32, &mut ff),
                        (EV_FF, FF_GAIN) => ff.set_gain(ev.value),
                        (EV_FF, code) => ff.playback(code, ev.value, Instant::now()),
                        _ => {}
                    }
                }
            },
        }
        let (strong, weak) = ff.magnitudes(Instant::now());
        let motors = magnitudes_to_xusb_motors(strong, weak);
        if motors != last_motors {
            last_motors = motors;
            mailbox.store(pack_mailbox(motors.0, motors.1), Ordering::Release);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emu::mapping::{u8_to_xusb_x, u8_to_xusb_y};

    fn value(values: &[(u16, u16, i32)], kind: u16, code: u16) -> i32 {
        values
            .iter()
            .find(|v| v.0 == kind && v.1 == code)
            .map(|v| v.2)
            .unwrap()
    }

    #[test]
    fn xusb_to_evdev_matches_xpad_polarity() {
        let report = XusbReport {
            buttons: XINPUT_GAMEPAD_A
                | XINPUT_GAMEPAD_GUIDE
                | XINPUT_GAMEPAD_DPAD_UP
                | XINPUT_GAMEPAD_DPAD_RIGHT,
            left_trigger: 200,
            right_trigger: 3,
            thumb_lx: u8_to_xusb_x(255),
            // Stick pushed fully up: XInput +32767, evdev (xpad) -32768.
            thumb_ly: u8_to_xusb_y(0),
            thumb_rx: -32768,
            thumb_ry: -32768,
        };
        let v = xusb_to_evdev(&report);
        assert_eq!(value(&v, EV_KEY, BTN_A), 1);
        assert_eq!(value(&v, EV_KEY, BTN_B), 0);
        assert_eq!(value(&v, EV_KEY, BTN_MODE), 1);
        assert_eq!(value(&v, EV_ABS, ABS_X), 32767);
        assert_eq!(value(&v, EV_ABS, ABS_Y), -32768);
        assert_eq!(value(&v, EV_ABS, ABS_RX), -32768);
        assert_eq!(value(&v, EV_ABS, ABS_RY), 32767);
        assert_eq!(value(&v, EV_ABS, ABS_Z), 200);
        assert_eq!(value(&v, EV_ABS, ABS_RZ), 3);
        assert_eq!(value(&v, EV_ABS, ABS_HAT0X), 1);
        assert_eq!(value(&v, EV_ABS, ABS_HAT0Y), -1);

        let centered = xusb_to_evdev(&XusbReport::default());
        assert_eq!(value(&centered, EV_ABS, ABS_Y), -1); // ~0, as xpad reports
        assert_eq!(value(&centered, EV_ABS, ABS_HAT0Y), 0);
    }

    #[test]
    fn rumble_magnitudes_convert_like_xpad() {
        assert_eq!(magnitudes_to_xusb_motors(0xFFFF, 0x0000), (0xFF, 0x00));
        assert_eq!(magnitudes_to_xusb_motors(0x8000, 0x40FF), (0x80, 0x40));
        assert_eq!(magnitudes_to_xusb_motors(0x00FF, 0x0100), (0x00, 0x01));
    }

    #[test]
    fn ff_engine_play_expire_and_erase() {
        let t0 = Instant::now();
        let mut ff = FfEngine::default();
        assert_eq!(ff.upload(&FfEffect::rumble(0, 0xC000, 0x4000, 100), t0), 0);
        assert_eq!(ff.magnitudes(t0), (0, 0)); // uploaded, not playing
        ff.playback(0, 1, t0);
        assert_eq!(ff.magnitudes(t0), (0xC000, 0x4000));
        assert_eq!(ff.next_deadline(t0), Some(t0 + Duration::from_millis(100)));
        assert_eq!(
            ff.magnitudes(t0 + Duration::from_millis(99)),
            (0xC000, 0x4000)
        );
        assert_eq!(ff.magnitudes(t0 + Duration::from_millis(100)), (0, 0));
        assert_eq!(ff.next_deadline(t0 + Duration::from_millis(100)), None);

        // Infinite effect (length 0) plays until stopped.
        ff.upload(&FfEffect::rumble(1, 0x1000, 0xFFFF, 0), t0);
        ff.playback(1, 1, t0);
        assert_eq!(
            ff.magnitudes(t0 + Duration::from_secs(600)),
            (0x1000, 0xFFFF)
        );
        assert_eq!(ff.next_deadline(t0), None);
        ff.playback(1, 0, t0);
        assert_eq!(ff.magnitudes(t0), (0, 0));

        // Erasing a playing effect silences it.
        ff.playback(1, 1, t0);
        assert_eq!(ff.erase(1), 0);
        assert_eq!(ff.magnitudes(t0), (0, 0));
        assert_eq!(ff.erase(99), -EINVAL);
    }

    #[test]
    fn ff_engine_combines_gain_delay_repeat_and_reupload() {
        let t0 = Instant::now();
        let mut ff = FfEngine::default();
        ff.upload(&FfEffect::rumble(0, 0xA000, 0x1000, 0), t0);
        ff.upload(&FfEffect::rumble(1, 0xA000, 0x2000, 0), t0);
        ff.playback(0, 1, t0);
        ff.playback(1, 1, t0);
        // Sum saturates at 0xFFFF like ml_combine_effects.
        assert_eq!(ff.magnitudes(t0), (0xFFFF, 0x3000));
        ff.set_gain(0x7FFF);
        let (s, w) = ff.magnitudes(t0);
        assert_eq!((s, w), (0x9FFE, 0x17FE));
        ff.set_gain(0xFFFF);
        ff.playback(1, 0, t0);

        // Re-upload of a started effect updates magnitudes and restarts its timing.
        let mut e = FfEffect::rumble(0, 0x2000, 0x3000, 50);
        e.replay_delay = 10;
        ff.upload(&e, t0 + Duration::from_millis(5));
        assert_eq!(ff.magnitudes(t0 + Duration::from_millis(14)), (0, 0));
        assert_eq!(
            ff.magnitudes(t0 + Duration::from_millis(15)),
            (0x2000, 0x3000)
        );
        assert_eq!(ff.magnitudes(t0 + Duration::from_millis(65)), (0, 0));

        // Repeat count: two back-to-back plays of 20 ms (no delay).
        ff.upload(&FfEffect::rumble(2, 0x0100, 0x0100, 20), t0);
        ff.playback(2, 2, t0);
        assert_eq!(
            ff.magnitudes(t0 + Duration::from_millis(25)),
            (0x0100, 0x0100)
        );
        assert_eq!(ff.magnitudes(t0 + Duration::from_millis(41)), (0, 0));

        // Periodic effects are emulated as rumble (|magnitude| scaled 0x7FFF -> 0xFFFF).
        let mut p = FfEffect {
            kind: FF_PERIODIC,
            id: 3,
            ..Default::default()
        };
        p.u[4..6].copy_from_slice(&(-0x4000i16).to_ne_bytes());
        assert_eq!(ff.upload(&p, t0), 0);
        ff.playback(3, 1, t0);
        assert_eq!(ff.magnitudes(t0), (0x8000, 0x8000));

        let bad = FfEffect {
            kind: 0x52, // FF_CONSTANT
            id: 4,
            ..Default::default()
        };
        assert_eq!(ff.upload(&bad, t0), -EINVAL);
        assert_eq!(ff.upload(&FfEffect::rumble(16, 1, 1, 0), t0), -EINVAL);
        assert_eq!(ff.upload(&FfEffect::rumble(-1, 1, 1, 0), t0), -EINVAL);
    }

    #[test]
    fn mailbox_packing_matches_windows_layout() {
        let packed = pack_mailbox(0x12, 0x34);
        assert_ne!(packed & (1 << 24), 0);
        assert_eq!(packed & 0xFF, 0x12);
        assert_eq!((packed >> 8) & 0xFF, 0x34);
    }
}
