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

use std::cell::Cell;
use std::fs;
use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use tracing::debug;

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

/// Writes one report from `buf` (declared length of `buf[0]`) with a POLLOUT wait on EAGAIN.
#[inline]
fn write_with_timeout(
    fd: &OwnedFd,
    lengths: &OutputLengths,
    buf: &[u8],
    timeout_ms: u32,
    op: &'static str,
) -> Result<(), HidError> {
    let len = lengths.write_len(buf);
    let deadline = deadline_after(timeout_ms);
    loop {
        let n = unsafe { libc::write(fd.as_raw_fd(), buf.as_ptr().cast::<libc::c_void>(), len) };
        if n >= 0 {
            return Ok(());
        }
        let e = errno();
        match e {
            libc::EINTR => continue,
            libc::EAGAIN => {
                let mut fds = [pollfd(fd.as_raw_fd(), libc::POLLOUT)];
                match poll_fds(&mut fds, deadline) {
                    Ok(0) => return Err(HidError::Os(op, libc::ETIMEDOUT as u32)),
                    Ok(_) => {
                        if fds[0].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                            return Err(HidError::Os(op, libc::ENODEV as u32));
                        }
                    }
                    Err(err) => return Err(open_error(op, err)),
                }
            }
            _ => return Err(HidError::Os(op, e as u32)),
        }
    }
}

pub struct DualSenseDevice {
    info: DeviceInfo,
    fd: OwnedFd,
    cancel: Arc<CancelInner>,
    out_lengths: OutputLengths,
    read_buf: Box<[u8]>,
    write_buf: Box<[u8]>,
    raw_calibration_05: Cell<Option<[u8; DS_FEATURE_REPORT_CALIBRATION_SIZE]>>,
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

        Ok(Self {
            info,
            fd,
            cancel: Arc::new(CancelInner {
                flag: AtomicBool::new(false),
                event,
            }),
            out_lengths,
            read_buf,
            write_buf,
            raw_calibration_05: Cell::new(None),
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
    #[inline]
    pub fn write_report(&mut self, timeout_ms: u32) -> Result<(), HidError> {
        write_with_timeout(
            &self.fd,
            &self.out_lengths,
            &self.write_buf,
            timeout_ms,
            "write(hidraw)",
        )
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
        let dev = DualSenseDevice {
            read_buf: vec![0u8; info.input_report_len].into_boxed_slice(),
            write_buf: vec![0u8; info.output_report_len].into_boxed_slice(),
            info,
            fd: a,
            cancel: Arc::new(CancelInner {
                flag: AtomicBool::new(false),
                event: EventFd::new().unwrap(),
            }),
            out_lengths: OutputLengths(Some(table(DUALSENSE_BT_DESCRIPTOR))),
            raw_calibration_05: Cell::new(None),
        };
        (dev, b)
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
        let n = unsafe { libc::read(peer.as_raw_fd(), got.as_mut_ptr().cast(), got.len()) };
        assert_eq!(n, 78);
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
