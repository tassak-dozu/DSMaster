//! Small, allocation-free wrappers around the raw Linux syscalls used by the HID transport,
//! hot-plug monitor and evdev cloak: `ioctl` request encoding, `eventfd` wake-ups, `poll`,
//! and `inotify` event decoding.

use std::ffi::CString;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::time::{Duration, Instant};

// ---------------------------------------------------------------------------------------------
// ioctl request encoding (asm-generic layout, used by x86, x86_64, arm, aarch64 and riscv).
// ---------------------------------------------------------------------------------------------

const IOC_NRBITS: u32 = 8;
const IOC_TYPEBITS: u32 = 8;
const IOC_SIZEBITS: u32 = 14;
const IOC_NRSHIFT: u32 = 0;
const IOC_TYPESHIFT: u32 = IOC_NRSHIFT + IOC_NRBITS;
const IOC_SIZESHIFT: u32 = IOC_TYPESHIFT + IOC_TYPEBITS;
const IOC_DIRSHIFT: u32 = IOC_SIZESHIFT + IOC_SIZEBITS;

pub(crate) const IOC_WRITE: u32 = 1;
pub(crate) const IOC_READ: u32 = 2;

/// Largest payload size encodable in an ioctl request number (14 bits).
pub(crate) const IOC_SIZE_MAX: usize = (1 << IOC_SIZEBITS) - 1;

/// Equivalent of the kernel's `_IOC(dir, type, nr, size)` macro.
pub(crate) const fn ioc(dir: u32, ty: u8, nr: u8, size: usize) -> u32 {
    (dir << IOC_DIRSHIFT)
        | ((ty as u32) << IOC_TYPESHIFT)
        | ((nr as u32) << IOC_NRSHIFT)
        | (((size & IOC_SIZE_MAX) as u32) << IOC_SIZESHIFT)
}

/// `struct hidraw_report_descriptor { __u32 size; __u8 value[HID_MAX_DESCRIPTOR_SIZE]; }`
pub(crate) const HID_MAX_DESCRIPTOR_SIZE: usize = 4096;

/// `HIDIOCGRDESCSIZE` = `_IOR('H', 0x01, int)`.
pub(crate) const HIDIOCGRDESCSIZE: u32 = ioc(IOC_READ, b'H', 0x01, size_of::<libc::c_int>());
/// `HIDIOCGRDESC` = `_IOR('H', 0x02, struct hidraw_report_descriptor)`.
pub(crate) const HIDIOCGRDESC: u32 = ioc(IOC_READ, b'H', 0x02, 4 + HID_MAX_DESCRIPTOR_SIZE);

/// `HIDIOCGFEATURE(len)` = `_IOC(_IOC_WRITE | _IOC_READ, 'H', 0x07, len)`.
#[inline]
pub(crate) const fn hidiocgfeature(len: usize) -> u32 {
    ioc(IOC_WRITE | IOC_READ, b'H', 0x07, len)
}

/// `EVIOCGRAB` = `_IOW('E', 0x90, int)`.
pub(crate) const EVIOCGRAB: u32 = ioc(IOC_WRITE, b'E', 0x90, size_of::<libc::c_int>());

// ---------------------------------------------------------------------------------------------
// errno helpers
// ---------------------------------------------------------------------------------------------

#[inline]
pub(crate) fn errno() -> i32 {
    io::Error::last_os_error()
        .raw_os_error()
        .unwrap_or(libc::EIO)
}

/// `true` for errno values meaning the underlying device is gone (unplugged / unbound).
#[inline]
pub(crate) const fn is_disconnect_errno(code: i32) -> bool {
    matches!(
        code,
        libc::ENODEV | libc::EIO | libc::ENXIO | libc::ESHUTDOWN | libc::EPIPE | libc::EBADF
    )
}

pub(crate) fn path_cstring(path: &Path) -> io::Result<CString> {
    CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::from_raw_os_error(libc::EINVAL))
}

/// Opens `path` with raw `open(2)` flags (always adding `O_CLOEXEC`).
pub(crate) fn open_raw(path: &Path, flags: libc::c_int) -> io::Result<OwnedFd> {
    let c = path_cstring(path)?;
    let fd = unsafe { libc::open(c.as_ptr(), flags | libc::O_CLOEXEC) };
    if fd < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }
}

/// `access(2)` with `R_OK | W_OK`: honours POSIX ACLs such as udev's `uaccess` grants.
pub(crate) fn is_read_writable(path: &Path) -> bool {
    path_cstring(path)
        .map(|c| unsafe { libc::access(c.as_ptr(), libc::R_OK | libc::W_OK) } == 0)
        .unwrap_or(false)
}

/// Remaining milliseconds until `deadline` (`None` = infinite) as a `poll(2)` timeout.
#[inline]
pub(crate) fn remaining_poll_ms(deadline: Option<Instant>) -> libc::c_int {
    match deadline {
        None => -1,
        Some(d) => {
            let rem = d.saturating_duration_since(Instant::now());
            // Round up so a sub-millisecond remainder does not spin with a 0 timeout.
            let ms = rem.as_micros().div_ceil(1000);
            ms.min(i32::MAX as u128) as libc::c_int
        }
    }
}

#[inline]
pub(crate) fn deadline_after(timeout_ms: u32) -> Option<Instant> {
    if timeout_ms == u32::MAX {
        None
    } else {
        Some(Instant::now() + Duration::from_millis(u64::from(timeout_ms)))
    }
}

/// `poll(2)` that transparently retries on `EINTR` (keeping the original deadline).
/// Returns the number of ready descriptors (0 on timeout).
pub(crate) fn poll_fds(fds: &mut [libc::pollfd], deadline: Option<Instant>) -> io::Result<usize> {
    loop {
        let timeout = remaining_poll_ms(deadline);
        let rc = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout) };
        if rc >= 0 {
            return Ok(rc as usize);
        }
        let e = errno();
        if e != libc::EINTR {
            return Err(io::Error::from_raw_os_error(e));
        }
    }
}

#[inline]
pub(crate) fn pollfd(fd: RawFd, events: libc::c_short) -> libc::pollfd {
    libc::pollfd {
        fd,
        events,
        revents: 0,
    }
}

// ---------------------------------------------------------------------------------------------
// eventfd
// ---------------------------------------------------------------------------------------------

/// Non-blocking `eventfd` used as a level-triggered wake-up / cancellation signal.
///
/// [`EventFd::signal`] increments the counter; the counter is never drained by
/// [`EventFd::is_signaled`], so once signalled it stays readable — the same semantics as a
/// Win32 manual-reset event that is never reset.
pub(crate) struct EventFd(OwnedFd);

impl EventFd {
    pub(crate) fn new() -> io::Result<Self> {
        let fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
        if fd < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(Self(unsafe { OwnedFd::from_raw_fd(fd) }))
        }
    }

    #[inline]
    pub(crate) fn signal(&self) {
        let one: u64 = 1;
        // EAGAIN only happens when the counter would overflow, i.e. it is already signalled.
        let _ = unsafe {
            libc::write(
                self.0.as_raw_fd(),
                (&one as *const u64).cast::<libc::c_void>(),
                size_of::<u64>(),
            )
        };
    }

    /// Non-destructive check (does not consume the signal).
    #[allow(dead_code)]
    pub(crate) fn is_signaled(&self) -> bool {
        let mut fds = [pollfd(self.0.as_raw_fd(), libc::POLLIN)];
        unsafe { libc::poll(fds.as_mut_ptr(), 1, 0) > 0 && (fds[0].revents & libc::POLLIN) != 0 }
    }

    /// Drains the counter (used for edge-style wake-ups such as "re-scan now").
    #[allow(dead_code)]
    pub(crate) fn drain(&self) {
        let mut v: u64 = 0;
        let _ = unsafe {
            libc::read(
                self.0.as_raw_fd(),
                (&mut v as *mut u64).cast::<libc::c_void>(),
                size_of::<u64>(),
            )
        };
    }

    #[inline]
    pub(crate) fn raw(&self) -> RawFd {
        self.0.as_raw_fd()
    }
}

// ---------------------------------------------------------------------------------------------
// inotify
// ---------------------------------------------------------------------------------------------

/// Non-blocking inotify instance.
pub(crate) struct Inotify(OwnedFd);

/// One decoded inotify event (`name` borrows the read buffer).
pub(crate) struct InotifyEvent<'a> {
    pub mask: u32,
    pub name: &'a [u8],
}

/// 8-byte aligned read buffer large enough for many `struct inotify_event` records.
#[repr(C, align(8))]
pub(crate) struct InotifyBuf(pub [u8; 4096]);

impl InotifyBuf {
    pub(crate) fn new() -> Self {
        Self([0u8; 4096])
    }
}

impl Inotify {
    pub(crate) fn new() -> io::Result<Self> {
        let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        if fd < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(Self(unsafe { OwnedFd::from_raw_fd(fd) }))
        }
    }

    pub(crate) fn add_watch(&self, path: &Path, mask: u32) -> io::Result<i32> {
        let c = path_cstring(path)?;
        let wd = unsafe { libc::inotify_add_watch(self.0.as_raw_fd(), c.as_ptr(), mask) };
        if wd < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(wd)
        }
    }

    #[inline]
    pub(crate) fn raw(&self) -> RawFd {
        self.0.as_raw_fd()
    }

    /// Reads all queued events (non-blocking) and invokes `f` for each one.
    pub(crate) fn drain_events(&self, buf: &mut InotifyBuf, mut f: impl FnMut(InotifyEvent<'_>)) {
        loop {
            let n = unsafe {
                libc::read(
                    self.0.as_raw_fd(),
                    buf.0.as_mut_ptr().cast::<libc::c_void>(),
                    buf.0.len(),
                )
            };
            if n <= 0 {
                // EAGAIN (queue empty) or EINTR; both just end this drain pass.
                return;
            }
            for ev in parse_inotify_events(&buf.0[..n as usize]) {
                f(ev);
            }
        }
    }
}

/// Decodes a packed sequence of `struct inotify_event { int wd; u32 mask; u32 cookie;
/// u32 len; char name[len]; }` records. Truncated trailing records are ignored.
pub(crate) fn parse_inotify_events(data: &[u8]) -> impl Iterator<Item = InotifyEvent<'_>> {
    const HDR: usize = 16;
    let mut off = 0usize;
    std::iter::from_fn(move || {
        if off + HDR > data.len() {
            return None;
        }
        let rd = |o: usize| u32::from_ne_bytes([data[o], data[o + 1], data[o + 2], data[o + 3]]);
        let mask = rd(off + 4);
        let len = rd(off + 12) as usize;
        let name_start = off + HDR;
        let name_end = name_start.checked_add(len)?;
        if name_end > data.len() {
            return None;
        }
        let raw = &data[name_start..name_end];
        let nul = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
        off = name_end;
        Some(InotifyEvent {
            mask,
            name: &raw[..nul],
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ioctl_numbers_match_linux_uapi_headers() {
        // Reference values printed from <linux/hidraw.h> / <linux/input.h> on x86_64.
        assert_eq!(HIDIOCGRDESCSIZE, 0x8004_4801);
        assert_eq!(HIDIOCGRDESC, 0x9004_4802);
        assert_eq!(hidiocgfeature(64), 0xC040_4807);
        assert_eq!(hidiocgfeature(41), 0xC029_4807);
        assert_eq!(EVIOCGRAB, 0x4004_4590);
        // HIDIOCGRAWINFO = _IOR('H', 0x03, struct hidraw_devinfo /* 8 bytes */)
        assert_eq!(ioc(IOC_READ, b'H', 0x03, 8), 0x8008_4803);
    }

    #[test]
    fn inotify_records_are_decoded_with_padding_and_truncation() {
        let mut data = Vec::new();
        let mut push = |mask: u32, name: &[u8], padded: usize| {
            data.extend_from_slice(&1i32.to_ne_bytes());
            data.extend_from_slice(&mask.to_ne_bytes());
            data.extend_from_slice(&0u32.to_ne_bytes());
            data.extend_from_slice(&(padded as u32).to_ne_bytes());
            let mut n = name.to_vec();
            n.resize(padded, 0);
            data.extend_from_slice(&n);
        };
        push(libc::IN_CREATE, b"hidraw3", 16);
        push(libc::IN_DELETE, b"event12", 8);
        push(libc::IN_ATTRIB, b"", 0);
        let mut truncated = data.clone();
        truncated.extend_from_slice(&[0u8; 10]);

        let evs: Vec<(u32, Vec<u8>)> = parse_inotify_events(&truncated)
            .map(|e| (e.mask, e.name.to_vec()))
            .collect();
        assert_eq!(
            evs,
            vec![
                (libc::IN_CREATE, b"hidraw3".to_vec()),
                (libc::IN_DELETE, b"event12".to_vec()),
                (libc::IN_ATTRIB, Vec::new()),
            ]
        );
    }

    #[test]
    fn eventfd_stays_signaled_until_drained() {
        let efd = EventFd::new().unwrap();
        assert!(!efd.is_signaled());
        efd.signal();
        assert!(efd.is_signaled());
        assert!(efd.is_signaled(), "check must not consume the signal");
        efd.drain();
        assert!(!efd.is_signaled());
    }

    #[test]
    fn poll_timeouts_are_converted() {
        assert_eq!(remaining_poll_ms(None), -1);
        assert_eq!(remaining_poll_ms(Some(Instant::now())), 0);
        assert!(remaining_poll_ms(deadline_after(50)) > 0);
    }
}
