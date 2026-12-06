//! Small raw-`libc` helpers shared by the Linux virtual controller backends (uinput / UHID):
//! character-device access, `ioctl` request encoding, an `eventfd` stop signal and a two-fd
//! `poll` wait used by every background servicing thread.

use std::ffi::CString;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::time::Duration;

const IOC_NRBITS: u32 = 8;
const IOC_TYPEBITS: u32 = 8;
const IOC_SIZEBITS: u32 = 14;
const IOC_NRSHIFT: u32 = 0;
const IOC_TYPESHIFT: u32 = IOC_NRSHIFT + IOC_NRBITS;
const IOC_SIZESHIFT: u32 = IOC_TYPESHIFT + IOC_TYPEBITS;
const IOC_DIRSHIFT: u32 = IOC_SIZESHIFT + IOC_SIZEBITS;

pub(crate) const IOC_NONE: u32 = 0;
pub(crate) const IOC_WRITE: u32 = 1;
pub(crate) const IOC_READ: u32 = 2;

/// Equivalent of the kernel's `_IOC(dir, type, nr, size)` macro.
#[inline]
pub(crate) const fn ioc(dir: u32, ty: u8, nr: u32, size: usize) -> u32 {
    (dir << IOC_DIRSHIFT)
        | ((ty as u32) << IOC_TYPESHIFT)
        | (nr << IOC_NRSHIFT)
        | ((size as u32) << IOC_SIZESHIFT)
}

/// Opens a character device read/write, non-blocking and close-on-exec.
pub(crate) fn open_rw_nonblock(path: &str) -> io::Result<OwnedFd> {
    let c_path = CString::new(path).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    // SAFETY: `c_path` is a valid NUL-terminated string; the returned fd is owned below.
    let fd = unsafe {
        libc::open(
            c_path.as_ptr(),
            libc::O_RDWR | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fd` was just returned by a successful `open` and is not owned elsewhere.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// Returns `true` if the current user can open `path` for reading and writing.
pub(crate) fn is_device_writable(path: &str) -> bool {
    open_rw_nonblock(path).is_ok()
}

/// `ioctl` with an integer argument (e.g. `UI_SET_EVBIT`).
pub(crate) fn ioctl_int(fd: RawFd, request: u32, arg: libc::c_int) -> io::Result<()> {
    // SAFETY: integer-argument ioctl; the kernel does not dereference `arg`.
    let rc = unsafe { libc::ioctl(fd, request as libc::Ioctl, arg) };
    if rc < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// `ioctl` passing a pointer to `T` (input and/or output, depending on `request`).
pub(crate) fn ioctl_ptr<T>(fd: RawFd, request: u32, arg: &mut T) -> io::Result<libc::c_int> {
    // SAFETY: `arg` is a valid, properly aligned `T` that outlives the call; callers pair each
    // request code with the exact `repr(C)` layout the kernel expects for it.
    let rc = unsafe { libc::ioctl(fd, request as libc::Ioctl, arg as *mut T) };
    if rc < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(rc)
}

/// `ioctl` whose argument is a pointer to a NUL-terminated string (e.g. `UI_SET_PHYS`).
pub(crate) fn ioctl_cstr(fd: RawFd, request: u32, arg: &CString) -> io::Result<()> {
    // SAFETY: `arg` is a valid NUL-terminated string that outlives the call.
    let rc = unsafe { libc::ioctl(fd, request as libc::Ioctl, arg.as_ptr()) };
    if rc < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Writes the whole buffer with a single `write(2)` (uinput / UHID consume one record per call).
pub(crate) fn write_record(fd: RawFd, buf: &[u8]) -> io::Result<()> {
    loop {
        // SAFETY: `buf` is a valid readable slice for its full length.
        let n = unsafe { libc::write(fd, buf.as_ptr().cast(), buf.len()) };
        if n >= 0 {
            return if n as usize == buf.len() {
                Ok(())
            } else {
                Err(io::Error::from(io::ErrorKind::WriteZero))
            };
        }
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::Interrupted {
            return Err(err);
        }
    }
}

/// Reads one record; returns `Ok(None)` when the non-blocking fd has nothing to read.
pub(crate) fn read_record(fd: RawFd, buf: &mut [u8]) -> io::Result<Option<usize>> {
    loop {
        // SAFETY: `buf` is a valid writable slice for its full length.
        let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
        if n >= 0 {
            return Ok(Some(n as usize));
        }
        let err = io::Error::last_os_error();
        match err.kind() {
            io::ErrorKind::Interrupted => continue,
            io::ErrorKind::WouldBlock => return Ok(None),
            _ => return Err(err),
        }
    }
}

/// Cross-thread stop signal backed by an `eventfd`, pollable next to the device fd.
pub(crate) struct StopSignal(OwnedFd);

impl StopSignal {
    pub(crate) fn new() -> io::Result<Self> {
        // SAFETY: plain syscall; the returned fd is owned below.
        let fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `fd` was just returned by a successful `eventfd`.
        Ok(Self(unsafe { OwnedFd::from_raw_fd(fd) }))
    }

    /// Wakes every `wait_readable` call on this signal (idempotent).
    pub(crate) fn raise(&self) {
        let one: u64 = 1;
        // SAFETY: writes 8 bytes from a valid `u64` to the eventfd.
        let _ = unsafe { libc::write(self.0.as_raw_fd(), (&one as *const u64).cast(), 8) };
    }

    #[inline]
    pub(crate) fn raw(&self) -> RawFd {
        self.0.as_raw_fd()
    }
}

/// Outcome of [`wait_readable`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Wake {
    /// The device fd is readable.
    Readable,
    /// The stop signal was raised.
    Stop,
    /// The timeout elapsed.
    Timeout,
    /// The device fd reported an error / hang-up.
    Hangup,
}

/// Blocks until `fd` is readable, `stop` is raised, or `timeout` elapses (`None` = forever).
pub(crate) fn wait_readable(fd: RawFd, stop: &StopSignal, timeout: Option<Duration>) -> Wake {
    let mut fds = [
        libc::pollfd {
            fd: stop.raw(),
            events: libc::POLLIN,
            revents: 0,
        },
        libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        },
    ];
    let timeout_ms: libc::c_int = match timeout {
        // Round up so a 0.4 ms deadline does not spin with a zero timeout.
        Some(d) => d.as_micros().div_ceil(1000).min(libc::c_int::MAX as u128) as libc::c_int,
        None => -1,
    };
    loop {
        // SAFETY: `fds` is a valid array of two `pollfd`s.
        let rc = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout_ms) };
        if rc < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Wake::Hangup;
        }
        if rc == 0 {
            return Wake::Timeout;
        }
        if fds[0].revents != 0 {
            return Wake::Stop;
        }
        if fds[1].revents & libc::POLLIN != 0 {
            return Wake::Readable;
        }
        return Wake::Hangup;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ioc_matches_kernel_encoding() {
        // UI_DEV_CREATE = _IO('U', 1)
        assert_eq!(ioc(IOC_NONE, b'U', 1, 0), 0x5501);
        // UI_SET_EVBIT = _IOW('U', 100, int)
        assert_eq!(ioc(IOC_WRITE, b'U', 100, 4), 0x4004_5564);
        // UI_DEV_SETUP = _IOW('U', 3, struct uinput_setup /* 92 bytes */)
        assert_eq!(ioc(IOC_WRITE, b'U', 3, 92), 0x405C_5503);
        // UI_BEGIN_FF_UPLOAD = _IOWR('U', 200, struct uinput_ff_upload /* 104 bytes */)
        assert_eq!(ioc(IOC_READ | IOC_WRITE, b'U', 200, 104), 0xC068_55C8);
        // EVIOCSFF = _IOW('E', 0x80, struct ff_effect /* 48 bytes */)
        assert_eq!(ioc(IOC_WRITE, b'E', 0x80, 48), 0x4030_4580);
    }

    #[test]
    fn stop_signal_wakes_waiter() {
        let stop = StopSignal::new().unwrap();
        let other = StopSignal::new().unwrap();
        assert_eq!(
            wait_readable(other.raw(), &stop, Some(Duration::from_millis(1))),
            Wake::Timeout
        );
        stop.raise();
        assert_eq!(wait_readable(other.raw(), &stop, None), Wake::Stop);
    }
}
