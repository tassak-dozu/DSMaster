//! hidraw-backed DualSense transport on Linux.
//!
//! The node is opened `O_RDWR | O_NONBLOCK | O_CLOEXEC` alongside the kernel's
//! `hid-playstation` driver (which stays bound and keeps providing evdev nodes). Reads use
//! `poll(2)` on the hidraw fd plus an `eventfd` that implements [`CancelHandle`]: once
//! cancelled, every subsequent read returns [`ReadOutcome::Cancelled`] immediately, matching
//! the never-reset manual-reset event of the Windows backend.
//!
//! ## Output report lengths
//!
//! Windows' `WriteFile` on a HID handle always transfers the full `OutputReportByteLength`
//! buffer and the HID class driver trims it to the size declared for the report ID in
//! `buf[0]`. Linux hidraw instead sends exactly the bytes written. The DualSense validates
//! Bluetooth reports by a CRC32 placed at the end of the *declared* report size (e.g. bytes
//! 74..78 of report `0x31`, 138..142 of `0x32`, 330..334 of `0x35`), which is also exactly
//! what DSMaster's encoders produce and what the kernel's own `hid-playstation` driver
//! sends. So every write sends the declared byte length of the report ID found in `buf[0]`
//! (looked up in a table parsed once from the report descriptor), falling back to the whole
//! buffer for unknown IDs. For USB report `0x02` this is 48 bytes; for Bluetooth
//! `0x31`/`0x32`/`0x35`/`0x39` it is 78/142/334/547 bytes even though the shared write buffer
//! is sized for the largest report (547).
//!
//! ## Asynchronous writes
//!
//! hidraw ignores `O_NONBLOCK` for writes: on USB, `write(2)` blocks inside `usbhid` until
//! the interrupt-OUT transfer completes (1–4 ms, up to 5 s on a stalled endpoint). Windows
//! used overlapped I/O with a real timeout, so to keep the session read loop responsive each
//! [`DualSenseDevice`] owns a writer thread fed by a small bounded FIFO of fixed-size slots.
//! [`DualSenseDevice::write_report`] copies the report into a free slot (no allocation),
//! waiting at most `timeout_ms` for space, and returns. Reports are never coalesced, because
//! consecutive output reports may carry different valid-flag fields. Errors of asynchronous
//! writes are reported by the next `write_report`; disconnect errors stay sticky.

use std::cell::Cell;
use std::fs;
use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Instant;

use parking_lot::{Condvar, Mutex};
use tracing::{debug, warn};

use super::HidError;
use super::enumerate::DeviceInfo;
use super::linux_sys::{
    EventFd, HID_MAX_DESCRIPTOR_SIZE, HIDIOCGRDESC, HIDIOCGRDESCSIZE, IOC_SIZE_MAX, deadline_after,
    errno, hidiocgfeature, is_disconnect_errno, open_raw, poll_fds, pollfd,
};
use super::report_descriptor::{ReportDescriptorSummary, ReportKind};
use crate::protocol::{
    DS_FEATURE_REPORT_CALIBRATION, DS_FEATURE_REPORT_CALIBRATION_SIZE, FEATURE_REPORT_FIRMWARE_ID,
    FEATURE_REPORT_FIRMWARE_SIZE, FEATURE_REPORT_PAIRING_ID, FEATURE_REPORT_PAIRING_SIZE,
    FirmwareInfo, ImuCalibration, parse_calibration_report, parse_firmware_feature_20,
    parse_pairing_feature_09,
};

const MAX_REPORT_LEN: usize = 4096;
/// Depth of the per-device output FIFO (≈ 4 ms of USB backlog at most).
const WRITE_QUEUE_DEPTH: usize = 4;
/// How long the writer thread waits for POLLOUT when a write reports `EAGAIN`.
const WRITER_EAGAIN_TIMEOUT_MS: u32 = 1000;

struct CancelInner {
    flag: AtomicBool,
    event: EventFd,
}

#[derive(Clone)]
pub struct CancelHandle {
    inner: Arc<CancelInner>,
}

impl CancelHandle {
    /// Wakes any blocked [`DualSenseDevice::read_report`] and makes all further reads return
    /// [`ReadOutcome::Cancelled`].
    #[inline]
    pub fn cancel(&self) {
        self.inner.flag.store(true, Ordering::Release);
        self.inner.event.signal();
    }
}

pub enum ReadOutcome<'a> {
    Report(&'a [u8]),
    Timeout,
    Cancelled,
    Disconnected,
}

/// Declared output report byte lengths (including the ID byte) indexed by report ID.
struct OutputLengths(Option<Box<[u16; 256]>>);

impl OutputLengths {
    fn load(fd: &OwnedFd, sysfs_hid_dir: Option<&str>) -> Self {
        let desc = read_report_descriptor_ioctl(fd).or_else(|| {
            sysfs_hid_dir.and_then(|dir| fs::read(Path::new(dir).join("report_descriptor")).ok())
        });
        let table = desc
            .and_then(|d| ReportDescriptorSummary::parse(&d).ok())
            .map(|s| Box::new(s.byte_len_table(ReportKind::Output)));
        if table.is_none() {
            debug!("No usable HID report descriptor; writes will send the full output buffer");
        }
        Self(table)
    }

    /// Bytes of `buf` to hand to `write(2)`: the declared size of report `buf[0]`, clamped
    /// to the buffer, or the whole buffer when the ID is unknown.
    #[inline]
    fn write_len(&self, buf: &[u8]) -> usize {
        write_len_for(self.0.as_deref(), buf)
    }
}

#[inline]
fn write_len_for(table: Option<&[u16; 256]>, buf: &[u8]) -> usize {
    let Some(&id) = buf.first() else {
        return 0;
    };
    match table.map(|t| t[id as usize] as usize) {
        Some(len) if len > 0 => len.min(buf.len()),
        _ => buf.len(),
    }
}

/// Reads the raw report descriptor with `HIDIOCGRDESCSIZE` + `HIDIOCGRDESC`.
fn read_report_descriptor_ioctl(fd: &OwnedFd) -> Option<Vec<u8>> {
    let mut size: libc::c_int = 0;
    if unsafe { libc::ioctl(fd.as_raw_fd(), HIDIOCGRDESCSIZE as _, &mut size) } < 0 {
        return None;
    }
    let size = usize::try_from(size).ok()?.min(HID_MAX_DESCRIPTOR_SIZE);
    // struct hidraw_report_descriptor { __u32 size; __u8 value[4096]; }
    let mut raw = vec![0u8; 4 + HID_MAX_DESCRIPTOR_SIZE];
    raw[..4].copy_from_slice(&(size as u32).to_ne_bytes());
    if unsafe { libc::ioctl(fd.as_raw_fd(), HIDIOCGRDESC as _, raw.as_mut_ptr()) } < 0 {
        return None;
    }
    raw.truncate(4 + size);
    raw.drain(..4);
    Some(raw)
}

fn open_error(op: &'static str, err: io::Error) -> HidError {
    HidError::Os(op, err.raw_os_error().unwrap_or(libc::EIO) as u32)
}

/// Writes `data` as one report, waiting for POLLOUT on `EAGAIN` until `deadline` or until
/// `stop` (if given) is signalled. Returns the errno on failure.
fn write_raw(
    fd: &OwnedFd,
    data: &[u8],
    deadline: Option<Instant>,
    stop: Option<&EventFd>,
) -> Result<(), i32> {
    loop {
        let n = unsafe {
            libc::write(
                fd.as_raw_fd(),
                data.as_ptr().cast::<libc::c_void>(),
                data.len(),
            )
        };
        if n >= 0 {
            return Ok(());
        }
        match errno() {
            libc::EINTR => continue,
            libc::EAGAIN => {
                let mut fds = [
                    pollfd(fd.as_raw_fd(), libc::POLLOUT),
                    pollfd(stop.map_or(-1, EventFd::raw), libc::POLLIN),
                ];
                match poll_fds(&mut fds, deadline) {
                    Ok(0) => return Err(libc::ETIMEDOUT),
                    Ok(_) => {
                        if fds[1].revents != 0 {
                            return Err(libc::ECANCELED);
                        }
                        if fds[0].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                            return Err(libc::ENODEV);
                        }
                    }
                    Err(err) => return Err(err.raw_os_error().unwrap_or(libc::EIO)),
                }
            }
            e => return Err(e),
        }
    }
}

/// Synchronous write of the declared length of `buf[0]` (used by [`DualSenseWriteHandle`]).
#[inline]
fn write_with_timeout(
    fd: &OwnedFd,
    lengths: &OutputLengths,
    buf: &[u8],
    timeout_ms: u32,
    op: &'static str,
) -> Result<(), HidError> {
    let len = lengths.write_len(buf);
    write_raw(fd, &buf[..len], deadline_after(timeout_ms), None)
        .map_err(|e| HidError::Os(op, e as u32))
}

/// Fixed-size ring of pending output reports.
struct WriteQueue {
    slots: Box<[Box<[u8]>]>,
    lens: [usize; WRITE_QUEUE_DEPTH],
    head: usize,
    count: usize,
    shutdown: bool,
}

struct WriterShared {
    queue: Mutex<WriteQueue>,
    not_empty: Condvar,
    not_full: Condvar,
    /// errno of the last failed asynchronous write (0 = none).
    error: AtomicI32,
    /// Interrupts a POLLOUT wait of the writer thread on shutdown.
    stop: EventFd,
}

/// Per-device writer thread draining a bounded FIFO of output reports.
struct AsyncWriter {
    shared: Arc<WriterShared>,
    thread: Option<JoinHandle<()>>,
}

impl AsyncWriter {
    fn spawn(fd: Arc<OwnedFd>, slot_len: usize) -> io::Result<Self> {
        let shared = Arc::new(WriterShared {
            queue: Mutex::new(WriteQueue {
                slots: (0..WRITE_QUEUE_DEPTH)
                    .map(|_| vec![0u8; slot_len].into_boxed_slice())
                    .collect(),
                lens: [0; WRITE_QUEUE_DEPTH],
                head: 0,
                count: 0,
                shutdown: false,
            }),
            not_empty: Condvar::new(),
            not_full: Condvar::new(),
            error: AtomicI32::new(0),
            stop: EventFd::new()?,
        });
        let shared_c = Arc::clone(&shared);
        let thread = thread::Builder::new()
            .name("ds-hid-writer".to_owned())
            .spawn(move || writer_loop(&fd, &shared_c, slot_len))?;
        Ok(Self {
            shared,
            thread: Some(thread),
        })
    }

    /// Copies `data` into the FIFO, waiting up to `timeout_ms` for a free slot.
    fn submit(&self, data: &[u8], timeout_ms: u32) -> Result<(), HidError> {
        const OP: &str = "write(hidraw)";
        let prev = self.shared.error.load(Ordering::Acquire);
        if prev != 0 && is_disconnect_errno(prev) {
            return Err(HidError::Os(OP, prev as u32));
        }
        let deadline = deadline_after(timeout_ms);
        {
            let mut q = self.shared.queue.lock();
            while q.count == WRITE_QUEUE_DEPTH {
                match deadline {
                    None => self.shared.not_full.wait(&mut q),
                    Some(d) => {
                        if self.shared.not_full.wait_until(&mut q, d).timed_out()
                            && q.count == WRITE_QUEUE_DEPTH
                        {
                            return Err(HidError::Os(OP, libc::ETIMEDOUT as u32));
                        }
                    }
                }
            }
            let idx = (q.head + q.count) % WRITE_QUEUE_DEPTH;
            let len = data.len().min(q.slots[idx].len());
            q.slots[idx][..len].copy_from_slice(&data[..len]);
            q.lens[idx] = len;
            q.count += 1;
        }
        self.shared.not_empty.notify_one();
        // Report a non-fatal error of an earlier asynchronous write once.
        if prev != 0 {
            let _ =
                self.shared
                    .error
                    .compare_exchange(prev, 0, Ordering::AcqRel, Ordering::Relaxed);
            return Err(HidError::Os(OP, prev as u32));
        }
        Ok(())
    }
}

impl Drop for AsyncWriter {
    fn drop(&mut self) {
        self.shared.queue.lock().shutdown = true;
        self.shared.not_empty.notify_all();
        self.shared.stop.signal();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Drains the FIFO in order. On shutdown, already-queued reports are still flushed (e.g. a
/// final "stop rumble" report) unless a write would have to wait for POLLOUT.
fn writer_loop(fd: &OwnedFd, shared: &WriterShared, slot_len: usize) {
    let mut local = vec![0u8; slot_len];
    let mut logged = false;
    loop {
        let len = {
            let mut q = shared.queue.lock();
            while q.count == 0 && !q.shutdown {
                shared.not_empty.wait(&mut q);
            }
            if q.count == 0 {
                return;
            }
            let idx = q.head;
            let len = q.lens[idx];
            local[..len].copy_from_slice(&q.slots[idx][..len]);
            q.head = (q.head + 1) % WRITE_QUEUE_DEPTH;
            q.count -= 1;
            len
        };
        shared.not_full.notify_one();

        let sticky = shared.error.load(Ordering::Acquire);
        if sticky != 0 && is_disconnect_errno(sticky) {
            continue; // device gone: discard the backlog quickly
        }
        let deadline = deadline_after(WRITER_EAGAIN_TIMEOUT_MS);
        match write_raw(fd, &local[..len], deadline, Some(&shared.stop)) {
            Ok(()) => logged = false,
            Err(libc::ECANCELED) => return,
            Err(e) => {
                if !logged && !is_disconnect_errno(e) {
                    warn!(errno = e, "Asynchronous hidraw output report write failed");
                    logged = true;
                }
                shared.error.store(e, Ordering::Release);
            }
        }
    }
}

pub struct DualSenseDevice {
    info: DeviceInfo,
    fd: Arc<OwnedFd>,
    cancel: Arc<CancelInner>,
    out_lengths: OutputLengths,
    read_buf: Box<[u8]>,
    write_buf: Box<[u8]>,
    writer: AsyncWriter,
    raw_calibration_05: Cell<Option<[u8; DS_FEATURE_REPORT_CALIBRATION_SIZE]>>,
    /// Keeps the desktop from using the controller touchpad as a pointer while DSMaster owns
    /// the controller (matches Windows, where the touchpad is inert without Touchpad Mouse).
    _touchpad: crate::cloak::TouchpadGrab,
}

impl DualSenseDevice {
    pub fn open(info: DeviceInfo) -> Result<Self, HidError> {
        if info.input_report_len == 0
            || info.output_report_len == 0
            || info.input_report_len > MAX_REPORT_LEN
            || info.output_report_len > MAX_REPORT_LEN
        {
            return Err(HidError::ReportSizeOutOfBounds {
                input: info.input_report_len,
                output: info.output_report_len,
            });
        }

        let fd = open_raw(
            Path::new(&info.device_path),
            libc::O_RDWR | libc::O_NONBLOCK,
        )
        .map_err(|e| open_error("open(hidraw)", e))?;
        let event = EventFd::new().map_err(|e| open_error("eventfd", e))?;
        let out_lengths = OutputLengths::load(&fd, Some(info.instance_id.as_str()));
        let read_buf = vec![0u8; info.input_report_len].into_boxed_slice();
        let write_buf = vec![0u8; info.output_report_len].into_boxed_slice();
        let fd = Arc::new(fd);
        let writer = AsyncWriter::spawn(Arc::clone(&fd), info.output_report_len)
            .map_err(|e| open_error("spawn(hidraw writer)", e))?;
        let touchpad = crate::cloak::TouchpadGrab::acquire(&info.instance_id);

        Ok(Self {
            info,
            fd,
            writer,
            cancel: Arc::new(CancelInner {
                flag: AtomicBool::new(false),
                event,
            }),
            out_lengths,
            read_buf,
            write_buf,
            raw_calibration_05: Cell::new(None),
            _touchpad: touchpad,
        })
    }

    #[inline]
    pub fn info(&self) -> &DeviceInfo {
        &self.info
    }

    /// Returns the raw 41-byte Feature Report `0x05` captured during `read_feature_calibration`.
    #[allow(dead_code)]
    #[inline]
    pub fn raw_calibration_05(&self) -> Option<[u8; DS_FEATURE_REPORT_CALIBRATION_SIZE]> {
        self.raw_calibration_05.get()
    }

    #[inline]
    pub fn cancel_handle(&self) -> CancelHandle {
        CancelHandle {
            inner: Arc::clone(&self.cancel),
        }
    }

    /// Mutable access to the pre-allocated output report buffer of `output_report_len` bytes.
    #[inline]
    pub fn write_buf_mut(&mut self) -> &mut [u8] {
        &mut self.write_buf
    }

    /// `HIDIOCGFEATURE` for report `id` into a buffer of at least `min_len` bytes.
    fn get_feature(&self, id: u8, min_len: usize) -> Result<Vec<u8>, i32> {
        let len = self.info.feature_report_len.max(min_len).min(IOC_SIZE_MAX);
        let mut buf = vec![0u8; len];
        buf[0] = id;
        let rc = unsafe {
            libc::ioctl(
                self.fd.as_raw_fd(),
                hidiocgfeature(len) as _,
                buf.as_mut_ptr(),
            )
        };
        if rc < 0 {
            return Err(errno());
        }
        Ok(buf)
    }

    /// Queries Feature Report `0x05` (calibration), which also activates full `0x31` Bluetooth reporting.
    pub fn read_feature_calibration(&self) -> Result<Option<ImuCalibration>, HidError> {
        let buf = self
            .get_feature(
                DS_FEATURE_REPORT_CALIBRATION,
                DS_FEATURE_REPORT_CALIBRATION_SIZE,
            )
            .map_err(|e| HidError::Os("HIDIOCGFEATURE(0x05)", e as u32))?;
        match parse_calibration_report(&buf) {
            Ok(cal) => {
                let mut raw = [0u8; DS_FEATURE_REPORT_CALIBRATION_SIZE];
                raw.copy_from_slice(&buf[..DS_FEATURE_REPORT_CALIBRATION_SIZE]);
                self.raw_calibration_05.set(Some(raw));
                Ok(Some(cal))
            }
            Err(_) => Ok(None),
        }
    }

    /// Queries Feature Report `0x09` (Bluetooth MAC / pairing address), returning `None` if unsupported.
    pub fn read_feature_pairing_mac(&self) -> Option<[u8; 6]> {
        let buf = self
            .get_feature(FEATURE_REPORT_PAIRING_ID, FEATURE_REPORT_PAIRING_SIZE)
            .ok()?;
        parse_pairing_feature_09(&buf)
    }

    /// Queries Feature Report `0x20` (firmware & hardware info), returning `None` if unsupported.
    pub fn read_feature_firmware_info(&self) -> Option<FirmwareInfo> {
        let buf = self
            .get_feature(FEATURE_REPORT_FIRMWARE_ID, FEATURE_REPORT_FIRMWARE_SIZE)
            .ok()?;
        parse_firmware_feature_20(&buf)
    }

    /// Reads one HID input report with zero heap allocations, waiting up to `timeout_ms`
    /// (`u32::MAX` = forever) for data or cancellation.
    #[inline]
    pub fn read_report(&mut self, timeout_ms: u32) -> Result<ReadOutcome<'_>, HidError> {
        let deadline = deadline_after(timeout_ms);
        let fd = self.fd.as_raw_fd();
        loop {
            if self.cancel.flag.load(Ordering::Acquire) {
                return Ok(ReadOutcome::Cancelled);
            }
            let n = unsafe {
                libc::read(
                    fd,
                    self.read_buf.as_mut_ptr().cast::<libc::c_void>(),
                    self.read_buf.len(),
                )
            };
            if n > 0 {
                return Ok(ReadOutcome::Report(&self.read_buf[..n as usize]));
            }
            if n == 0 {
                // EOF: hidraw never yields empty reports while the device exists.
                return Ok(ReadOutcome::Disconnected);
            }
            let e = errno();
            match e {
                libc::EAGAIN => {}
                libc::EINTR => continue,
                e if is_disconnect_errno(e) => return Ok(ReadOutcome::Disconnected),
                e => return Err(HidError::Os("read(hidraw)", e as u32)),
            }
            // EAGAIN: wait for data, cancellation, or the deadline.
            let mut fds = [
                pollfd(fd, libc::POLLIN),
                pollfd(self.cancel.event.raw(), libc::POLLIN),
            ];
            match poll_fds(&mut fds, deadline) {
                Ok(0) => return Ok(ReadOutcome::Timeout),
                Ok(_) => {
                    if fds[1].revents & libc::POLLIN != 0 {
                        return Ok(ReadOutcome::Cancelled);
                    }
                    let re = fds[0].revents;
                    if re & libc::POLLIN == 0
                        && re & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0
                    {
                        return Ok(ReadOutcome::Disconnected);
                    }
                }
                Err(e) => {
                    return Err(HidError::Os(
                        "poll(hidraw read)",
                        e.raw_os_error().unwrap_or(libc::EIO) as u32,
                    ));
                }
            }
        }
    }

    /// Writes the report in `write_buf` (declared length of its report ID; zero alloc).
    ///
    /// The report is queued for the device's writer thread; this waits at most `timeout_ms`
    /// for queue space and reports errors of earlier asynchronous writes.
    #[inline]
    pub fn write_report(&mut self, timeout_ms: u32) -> Result<(), HidError> {
        let len = self.out_lengths.write_len(&self.write_buf);
        self.writer.submit(&self.write_buf[..len], timeout_ms)
    }
}

impl Drop for DualSenseDevice {
    fn drop(&mut self) {
        self.cancel_handle().cancel();
        // `fd` is closed by OwnedFd.
    }
}

/// Dedicated write-only hidraw handle for asynchronous Bluetooth audio/haptics streaming.
pub struct DualSenseWriteHandle {
    fd: OwnedFd,
    out_lengths: OutputLengths,
    write_buf: Box<[u8]>,
}

impl DualSenseWriteHandle {
    pub fn open(device_path: &str, output_report_len: usize) -> Result<Self, HidError> {
        if output_report_len == 0 || output_report_len > MAX_REPORT_LEN {
            return Err(HidError::ReportSizeOutOfBounds {
                input: 0,
                output: output_report_len,
            });
        }
        let fd = open_raw(Path::new(device_path), libc::O_WRONLY | libc::O_NONBLOCK)
            .map_err(|e| open_error("open(hidraw, write handle)", e))?;
        let sysfs_dir = super::enumerate::sys::hidraw_name(device_path).and_then(|name| {
            super::enumerate::sys::hid_dir_for_hidraw(
                Path::new(super::enumerate::sys::SYSFS_ROOT),
                name,
            )
        });
        let sysfs_dir = sysfs_dir.map(|p| p.to_string_lossy().into_owned());
        let out_lengths = OutputLengths::load(&fd, sysfs_dir.as_deref());
        Ok(Self {
            fd,
            out_lengths,
            write_buf: vec![0u8; output_report_len].into_boxed_slice(),
        })
    }

    #[inline]
    pub fn write_buf_mut(&mut self) -> &mut [u8] {
        &mut self.write_buf
    }

    #[inline]
    pub fn write_report(&mut self, timeout_ms: u32) -> Result<(), HidError> {
        write_with_timeout(
            &self.fd,
            &self.out_lengths,
            &self.write_buf,
            timeout_ms,
            "write(hidraw, write handle)",
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hid::report_descriptor::tests::DUALSENSE_BT_DESCRIPTOR;
    use crate::protocol::{
        HID_REPORT_DESCRIPTOR, OutputState, Transport, encode_bt_haptics_report_32,
        encode_bt_speaker_report_35, encode_output_report,
    };
    use std::os::fd::FromRawFd;
    use std::time::{Duration, Instant};

    fn table(desc: &[u8]) -> Box<[u16; 256]> {
        Box::new(
            ReportDescriptorSummary::parse(desc)
                .unwrap()
                .byte_len_table(ReportKind::Output),
        )
    }

    #[test]
    fn write_len_uses_declared_size_of_report_id() {
        let bt = table(DUALSENSE_BT_DESCRIPTOR);
        let usb = table(HID_REPORT_DESCRIPTOR);
        let mut buf = vec![0u8; 547];

        encode_output_report(&OutputState::default(), Transport::Bluetooth, 0, &mut buf).unwrap();
        assert_eq!(write_len_for(Some(&bt), &buf), 78);
        encode_bt_haptics_report_32(0, 0, 48, false, &[0; 64], &mut buf).unwrap();
        assert_eq!(write_len_for(Some(&bt), &buf), 142);
        encode_bt_speaker_report_35(
            0,
            0,
            48,
            false,
            crate::protocol::BtAudioRoute::Speaker,
            &[0; 200],
            &mut buf,
        )
        .unwrap();
        assert_eq!(write_len_for(Some(&bt), &buf), 334);
        buf[0] = 0x39;
        assert_eq!(write_len_for(Some(&bt), &buf), 547);
        // Unknown ID or no table -> whole buffer; declared size larger than buffer -> clamp.
        buf[0] = 0x77;
        assert_eq!(write_len_for(Some(&bt), &buf), 547);
        assert_eq!(write_len_for(None, &buf), 547);
        assert_eq!(write_len_for(Some(&bt), &buf[..100]), 100);
        assert_eq!(write_len_for(Some(&bt), &[]), 0);

        let mut usb_buf = vec![0u8; 48];
        encode_output_report(&OutputState::default(), Transport::Usb, 0, &mut usb_buf).unwrap();
        assert_eq!(write_len_for(Some(&usb), &usb_buf), 48);
    }

    /// Builds a `DualSenseDevice` around one end of a socketpair (stands in for hidraw).
    fn device_on_socketpair() -> (DualSenseDevice, OwnedFd) {
        let mut sv = [0; 2];
        let rc = unsafe {
            libc::socketpair(
                libc::AF_UNIX,
                libc::SOCK_SEQPACKET | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
                0,
                sv.as_mut_ptr(),
            )
        };
        assert_eq!(rc, 0);
        let (a, b) = unsafe { (OwnedFd::from_raw_fd(sv[0]), OwnedFd::from_raw_fd(sv[1])) };
        let info = DeviceInfo {
            device_path: "/dev/hidraw-test".to_owned(),
            instance_id: String::new(),
            product_id: 0x0CE6,
            is_edge: false,
            transport: Transport::Bluetooth,
            mac_address: None,
            input_report_len: 78,
            output_report_len: 547,
            feature_report_len: 64,
        };
        let fd = Arc::new(a);
        let dev = DualSenseDevice {
            read_buf: vec![0u8; info.input_report_len].into_boxed_slice(),
            write_buf: vec![0u8; info.output_report_len].into_boxed_slice(),
            writer: AsyncWriter::spawn(Arc::clone(&fd), info.output_report_len).unwrap(),
            info,
            fd,
            cancel: Arc::new(CancelInner {
                flag: AtomicBool::new(false),
                event: EventFd::new().unwrap(),
            }),
            out_lengths: OutputLengths(Some(table(DUALSENSE_BT_DESCRIPTOR))),
            raw_calibration_05: Cell::new(None),
            _touchpad: crate::cloak::TouchpadGrab::acquire(""),
        };
        (dev, b)
    }

    /// Reads one datagram from `peer`, waiting up to `ms`.
    fn read_peer(peer: &OwnedFd, buf: &mut [u8], ms: i32) -> isize {
        let mut fds = [pollfd(peer.as_raw_fd(), libc::POLLIN)];
        if unsafe { libc::poll(fds.as_mut_ptr(), 1, ms) } <= 0 {
            return -1;
        }
        unsafe { libc::read(peer.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) }
    }

    #[test]
    fn async_writes_keep_order_time_out_when_full_and_surface_errors() {
        let (mut dev, peer) = device_on_socketpair();

        // FIFO order, no coalescing, declared lengths (0x31 -> 78, 0x32 -> 142).
        for i in 0..3u8 {
            let buf = dev.write_buf_mut();
            buf.fill(0);
            buf[0] = if i == 1 { 0x32 } else { 0x31 };
            buf[1] = i;
            dev.write_report(50).unwrap();
        }
        let mut got = [0u8; 600];
        for (i, len) in [(0u8, 78), (1, 142), (2, 78)] {
            assert_eq!(read_peer(&peer, &mut got, 1000), len);
            assert_eq!(got[1], i);
        }

        // Peer stops reading: the socket buffer fills, the writer waits for POLLOUT, the FIFO
        // fills and write_report must give up after its timeout instead of blocking.
        dev.write_buf_mut()[0] = 0x39;
        let mut timed_out = false;
        for _ in 0..10_000 {
            let t0 = Instant::now();
            match dev.write_report(20) {
                Ok(()) => {}
                Err(HidError::Os(_, code)) if code == libc::ETIMEDOUT as u32 => {
                    assert!(t0.elapsed() >= Duration::from_millis(15));
                    assert!(t0.elapsed() < Duration::from_millis(500));
                    timed_out = true;
                    break;
                }
                Err(e) => panic!("unexpected error {e}"),
            }
        }
        assert!(timed_out, "full queue must time out");

        // Drop while the writer is parked in a POLLOUT wait must not hang.
        let t0 = Instant::now();
        drop(dev);
        assert!(t0.elapsed() < Duration::from_millis(500));
        drop(peer);

        // Disconnect errors of asynchronous writes are sticky on later write_report calls.
        let (mut dev, peer) = device_on_socketpair();
        drop(peer);
        dev.write_buf_mut()[0] = 0x31;
        let _ = dev.write_report(50);
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut failed = false;
        while Instant::now() < deadline {
            if dev.write_report(50).is_err() {
                failed = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(failed, "write error must surface on a later write_report");
        assert!(
            dev.write_report(50).is_err(),
            "disconnect errors are sticky"
        );
    }

    #[test]
    fn read_write_timeout_cancel_and_disconnect() {
        let (mut dev, peer) = device_on_socketpair();

        // Timeout with no data.
        let t0 = Instant::now();
        assert!(matches!(dev.read_report(30).unwrap(), ReadOutcome::Timeout));
        assert!(t0.elapsed() >= Duration::from_millis(25));

        // Data available -> Report with exact length.
        let report = [0x31u8; 78];
        assert_eq!(
            unsafe { libc::write(peer.as_raw_fd(), report.as_ptr().cast(), report.len()) },
            78
        );
        match dev.read_report(100).unwrap() {
            ReadOutcome::Report(bytes) => assert_eq!(bytes, &report[..]),
            _ => panic!("expected report"),
        }

        // write_report sends the declared size of buf[0] (0x31 -> 78 of 547 bytes).
        encode_output_report(
            &OutputState::default(),
            Transport::Bluetooth,
            3,
            dev.write_buf_mut(),
        )
        .unwrap();
        dev.write_report(50).unwrap();
        let mut got = [0u8; 600];
        assert_eq!(read_peer(&peer, &mut got, 1000), 78);
        assert_eq!(got[0], 0x31);

        // Cancel from another thread wakes a blocked infinite read and sticks.
        let cancel = dev.cancel_handle();
        let waker = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            cancel.cancel();
        });
        let t0 = Instant::now();
        assert!(matches!(
            dev.read_report(u32::MAX).unwrap(),
            ReadOutcome::Cancelled
        ));
        assert!(t0.elapsed() < Duration::from_secs(2));
        waker.join().unwrap();
        assert!(matches!(
            dev.read_report(0).unwrap(),
            ReadOutcome::Cancelled
        ));

        // Peer hang-up -> Disconnected (fresh device so cancel is not set).
        let (mut dev2, peer2) = device_on_socketpair();
        drop(peer2);
        assert!(matches!(
            dev2.read_report(1000).unwrap(),
            ReadOutcome::Disconnected
        ));
    }
}
