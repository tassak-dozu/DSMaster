//! Linux evdev/uinput ABI and I/O shared by the virtual controller, keyboard and mouse.

use std::ffi::CString;
use std::io;
use std::os::fd::{OwnedFd, RawFd};
use std::path::Path;
use std::time::{Duration, Instant};

pub(crate) use crate::hid::linux_sys::{EventFd, IOC_READ, IOC_WRITE, ioc};
use crate::hid::linux_sys::{open_raw, poll_fds, pollfd};

pub(crate) const IOC_NONE: u32 = 0;

pub(crate) const EV_SYN: u16 = 0x00;
pub(crate) const EV_KEY: u16 = 0x01;
pub(crate) const EV_REL: u16 = 0x02;
pub(crate) const SYN_REPORT: u16 = 0;

pub(crate) const UI_DEV_CREATE: u32 = ioc(IOC_NONE, b'U', 1, 0);
pub(crate) const UI_DEV_SETUP: u32 = ioc(IOC_WRITE, b'U', 3, size_of::<libc::uinput_setup>());
pub(crate) const UI_SET_EVBIT: u32 = ioc(IOC_WRITE, b'U', 100, size_of::<libc::c_int>());
pub(crate) const UI_SET_KEYBIT: u32 = ioc(IOC_WRITE, b'U', 101, size_of::<libc::c_int>());
pub(crate) const UI_SET_RELBIT: u32 = ioc(IOC_WRITE, b'U', 102, size_of::<libc::c_int>());

/// `struct input_event` (libc's definition tracks the per-architecture `timeval` layout).
pub(crate) type InputEvent = libc::input_event;

/// Builds an `input_event` with a zero timestamp (the kernel stamps injected events).
#[inline]
pub(crate) fn input_event(kind: u16, code: u16, value: i32) -> InputEvent {
    // SAFETY: `input_event` is plain old data; all-zero is a valid value.
    let mut ev: InputEvent = unsafe { std::mem::zeroed() };
    ev.type_ = kind;
    ev.code = code;
    ev.value = value;
    ev
}

pub(crate) fn input_event_bytes(events: &[InputEvent]) -> &[u8] {
    // SAFETY: Linux input_event is a timestamp followed by two u16s and an i32,
    // with no padding. The returned slice borrows the initialized events.
    unsafe { std::slice::from_raw_parts(events.as_ptr().cast(), size_of_val(events)) }
}

/// Opens a character device read/write, non-blocking and close-on-exec.
pub(crate) fn open_rw_nonblock(path: &str) -> io::Result<OwnedFd> {
    open_raw(Path::new(path), libc::O_RDWR | libc::O_NONBLOCK)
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
pub(crate) fn wait_readable(fd: RawFd, stop: &EventFd, timeout: Option<Duration>) -> Wake {
    let mut fds = [pollfd(stop.raw(), libc::POLLIN), pollfd(fd, libc::POLLIN)];
    let deadline = timeout.map(|duration| Instant::now() + duration);
    match poll_fds(&mut fds, deadline) {
        Ok(0) => Wake::Timeout,
        Ok(_) if fds[0].revents != 0 => Wake::Stop,
        Ok(_) if fds[1].revents & libc::POLLIN != 0 => Wake::Readable,
        _ => Wake::Hangup,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ioc_matches_kernel_encoding() {
        assert_eq!(UI_DEV_CREATE, 0x5501);
        assert_eq!(UI_DEV_SETUP, 0x405C_5503);
        assert_eq!(UI_SET_EVBIT, 0x4004_5564);
        assert_eq!(UI_SET_KEYBIT, 0x4004_5565);
        assert_eq!(UI_SET_RELBIT, 0x4004_5566);
        // UI_BEGIN_FF_UPLOAD = _IOWR('U', 200, struct uinput_ff_upload /* 104 bytes */)
        assert_eq!(ioc(IOC_READ | IOC_WRITE, b'U', 200, 104), 0xC068_55C8);
        // EVIOCSFF = _IOW('E', 0x80, struct ff_effect /* 48 bytes */)
        assert_eq!(ioc(IOC_WRITE, b'E', 0x80, 48), 0x4030_4580);
    }

    #[test]
    fn stop_signal_wakes_waiter() {
        let stop = EventFd::new().unwrap();
        let other = EventFd::new().unwrap();
        assert_eq!(
            wait_readable(other.raw(), &stop, Some(Duration::from_millis(1))),
            Wake::Timeout
        );
        stop.signal();
        assert_eq!(wait_readable(other.raw(), &stop, None), Wake::Stop);
    }
}
