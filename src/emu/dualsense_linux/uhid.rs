//! Minimal `/dev/uhid` (user-space HID transport) device: `UHID_CREATE2`, `UHID_INPUT2`,
//! `GET_REPORT` / `SET_REPORT` replies and `UHID_OUTPUT` dispatch on a background thread.
//!
//! Shared by the virtual DualSense and the virtual DualShock 4. The kernel binds the regular HID
//! driver (`hid-playstation`) to the device exactly as for a USB-connected controller, so it
//! gets hidraw + evdev nodes that SDL, Steam Input and games use unchanged.

use std::io;
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::sync::Arc;
use std::thread::{self, JoinHandle};

use tracing::{trace, warn};

use crate::emu::vigem::sys::{self, StopSignal, Wake, read_record, wait_readable, write_record};

pub(crate) const UHID_PATH: &str = "/dev/uhid";

const UHID_DESTROY: u32 = 1;
const UHID_START: u32 = 2;
const UHID_STOP: u32 = 3;
const UHID_OPEN: u32 = 4;
const UHID_CLOSE: u32 = 5;
const UHID_OUTPUT: u32 = 6;
const UHID_GET_REPORT: u32 = 9;
const UHID_GET_REPORT_REPLY: u32 = 10;
const UHID_CREATE2: u32 = 11;
const UHID_INPUT2: u32 = 12;
const UHID_SET_REPORT: u32 = 13;
const UHID_SET_REPORT_REPLY: u32 = 14;

/// `UHID_DATA_MAX` / `HID_MAX_DESCRIPTOR_SIZE`.
pub(crate) const UHID_DATA_MAX: usize = 4096;
/// `sizeof(struct uhid_event)` (packed: `u32 type` + the largest union member, `create2`).
pub(crate) const UHID_EVENT_SIZE: usize = 4 + 128 + 64 + 64 + 2 + 2 + 4 * 4 + UHID_DATA_MAX;

/// `enum uhid_report_type`.
pub(crate) const UHID_FEATURE_REPORT: u8 = 0;
pub(crate) const UHID_OUTPUT_REPORT: u8 = 1;
pub(crate) const UHID_INPUT_REPORT: u8 = 2;

pub(crate) const BUS_USB: u16 = 0x03;

/// `EIO`, returned for feature reports the virtual device does not implement.
pub(crate) const ERR_EIO: u16 = 5;

/// Static identity of a UHID device.
#[derive(Debug, Clone, Copy)]
pub(crate) struct UhidSpec<'a> {
    pub(crate) name: &'a str,
    pub(crate) phys: &'a str,
    pub(crate) uniq: &'a str,
    pub(crate) bus: u16,
    pub(crate) vendor: u32,
    pub(crate) product: u32,
    pub(crate) version: u32,
    pub(crate) country: u32,
    pub(crate) report_descriptor: &'a [u8],
}

/// A decoded kernel -> user-space UHID event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UhidEvent<'a> {
    Start {
        dev_flags: u64,
    },
    Stop,
    Open,
    Close,
    Output {
        rtype: u8,
        data: &'a [u8],
    },
    GetReport {
        id: u32,
        rnum: u8,
        rtype: u8,
    },
    SetReport {
        id: u32,
        rnum: u8,
        rtype: u8,
        data: &'a [u8],
    },
    Other(u32),
}

#[inline]
fn rd_u16(b: &[u8], off: usize) -> u16 {
    u16::from_ne_bytes([b[off], b[off + 1]])
}

#[inline]
fn rd_u32(b: &[u8], off: usize) -> u32 {
    u32::from_ne_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

fn put_cstr(dst: &mut [u8], s: &str) {
    let n = s.len().min(dst.len() - 1);
    dst[..n].copy_from_slice(&s.as_bytes()[..n]);
}

/// Encodes a `UHID_CREATE2` event.
pub(crate) fn encode_create2(spec: &UhidSpec<'_>) -> io::Result<Vec<u8>> {
    if spec.report_descriptor.len() > UHID_DATA_MAX {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "HID report descriptor too large",
        ));
    }
    let mut ev = vec![0u8; UHID_EVENT_SIZE];
    ev[0..4].copy_from_slice(&UHID_CREATE2.to_ne_bytes());
    let p = &mut ev[4..];
    put_cstr(&mut p[0..128], spec.name);
    put_cstr(&mut p[128..192], spec.phys);
    put_cstr(&mut p[192..256], spec.uniq);
    p[256..258].copy_from_slice(&(spec.report_descriptor.len() as u16).to_ne_bytes());
    p[258..260].copy_from_slice(&spec.bus.to_ne_bytes());
    p[260..264].copy_from_slice(&spec.vendor.to_ne_bytes());
    p[264..268].copy_from_slice(&spec.product.to_ne_bytes());
    p[268..272].copy_from_slice(&spec.version.to_ne_bytes());
    p[272..276].copy_from_slice(&spec.country.to_ne_bytes());
    p[276..276 + spec.report_descriptor.len()].copy_from_slice(spec.report_descriptor);
    Ok(ev)
}

/// Encodes a `UHID_INPUT2` event into `out` (only the used prefix is written; the kernel
/// zero-fills the remainder of its event buffer).
pub(crate) fn encode_input2(report: &[u8], out: &mut Vec<u8>) {
    let n = report.len().min(UHID_DATA_MAX);
    out.clear();
    out.extend_from_slice(&UHID_INPUT2.to_ne_bytes());
    out.extend_from_slice(&(n as u16).to_ne_bytes());
    out.extend_from_slice(&report[..n]);
}

/// Encodes a `UHID_GET_REPORT_REPLY` (`err != 0` reports failure with no data).
pub(crate) fn encode_get_report_reply(id: u32, result: Result<&[u8], u16>) -> Vec<u8> {
    let (err, data): (u16, &[u8]) = match result {
        Ok(d) => (0, &d[..d.len().min(UHID_DATA_MAX)]),
        Err(e) => (e, &[]),
    };
    let mut ev = Vec::with_capacity(12 + data.len());
    ev.extend_from_slice(&UHID_GET_REPORT_REPLY.to_ne_bytes());
    ev.extend_from_slice(&id.to_ne_bytes());
    ev.extend_from_slice(&err.to_ne_bytes());
    ev.extend_from_slice(&(data.len() as u16).to_ne_bytes());
    ev.extend_from_slice(data);
    ev
}

/// Encodes a `UHID_SET_REPORT_REPLY`.
pub(crate) fn encode_set_report_reply(id: u32, err: u16) -> [u8; 10] {
    let mut ev = [0u8; 10];
    ev[0..4].copy_from_slice(&UHID_SET_REPORT_REPLY.to_ne_bytes());
    ev[4..8].copy_from_slice(&id.to_ne_bytes());
    ev[8..10].copy_from_slice(&err.to_ne_bytes());
    ev
}

/// Decodes one event read from `/dev/uhid` (`None` for truncated records).
pub(crate) fn decode_event(buf: &[u8]) -> Option<UhidEvent<'_>> {
    if buf.len() < 4 {
        return None;
    }
    let p = &buf[4..];
    Some(match rd_u32(buf, 0) {
        UHID_START => {
            let flags = p.get(0..8)?;
            UhidEvent::Start {
                dev_flags: u64::from_ne_bytes(flags.try_into().ok()?),
            }
        }
        UHID_STOP => UhidEvent::Stop,
        UHID_OPEN => UhidEvent::Open,
        UHID_CLOSE => UhidEvent::Close,
        UHID_OUTPUT => {
            if p.len() < UHID_DATA_MAX + 3 {
                return None;
            }
            let size = (rd_u16(p, UHID_DATA_MAX) as usize).min(UHID_DATA_MAX);
            UhidEvent::Output {
                rtype: p[UHID_DATA_MAX + 2],
                data: &p[..size],
            }
        }
        UHID_GET_REPORT => {
            if p.len() < 6 {
                return None;
            }
            UhidEvent::GetReport {
                id: rd_u32(p, 0),
                rnum: p[4],
                rtype: p[5],
            }
        }
        UHID_SET_REPORT => {
            if p.len() < 8 {
                return None;
            }
            let size = (rd_u16(p, 6) as usize).min(UHID_DATA_MAX);
            UhidEvent::SetReport {
                id: rd_u32(p, 0),
                rnum: p[4],
                rtype: p[5],
                data: p.get(8..8 + size)?,
            }
        }
        other => UhidEvent::Other(other),
    })
}

/// Device-specific behaviour of a UHID device, run on its servicing thread.
pub(crate) trait UhidHandler: Send + 'static {
    /// Answers a `GET_REPORT` (`Ok` data must start with the report ID; `Err` is an errno).
    fn get_report(&mut self, rnum: u8, rtype: u8) -> Result<Vec<u8>, u16>;

    /// Handles a `SET_REPORT`; returns the errno to reply with (0 = success).
    fn set_report(&mut self, rnum: u8, rtype: u8, data: &[u8]) -> u16;

    /// Handles a `UHID_OUTPUT` report (`data[0]` is the report ID for numbered reports).
    fn output(&mut self, rtype: u8, data: &[u8]);

    /// Called on `UHID_START` (the HID driver bound and started the device).
    fn started(&mut self) {}
}

/// An owned UHID device; destroyed (and its kernel driver unbound) on [`Drop`].
pub(crate) struct UhidDevice {
    fd: Arc<OwnedFd>,
    stop: Arc<StopSignal>,
    thread: Option<JoinHandle<()>>,
    input_buf: Vec<u8>,
}

impl UhidDevice {
    /// Creates the device and starts servicing kernel requests on a thread named `thread_name`.
    pub(crate) fn create<H: UhidHandler>(
        spec: &UhidSpec<'_>,
        handler: H,
        thread_name: &str,
    ) -> io::Result<Self> {
        let fd = sys::open_rw_nonblock(UHID_PATH)?;
        let stop = Arc::new(StopSignal::new()?);
        let fd = Arc::new(fd);

        // Start servicing before CREATE2: the driver probe (run from a kernel worker right
        // after CREATE2) issues GET_REPORTs that must be answered promptly.
        let thread_fd = Arc::clone(&fd);
        let thread_stop = Arc::clone(&stop);
        let thread = thread::Builder::new()
            .name(thread_name.to_owned())
            .spawn(move || service_loop(&thread_fd, &thread_stop, handler))?;

        let dev = Self {
            fd,
            stop,
            thread: Some(thread),
            input_buf: Vec::with_capacity(6 + 128),
        };
        let create = encode_create2(spec)?;
        // On failure `dev` is dropped, which stops the servicing thread again.
        write_record(dev.fd.as_raw_fd(), &create)?;
        Ok(dev)
    }

    /// Sends one input report (`report[0]` = report ID for numbered reports).
    #[inline]
    pub(crate) fn send_input(&mut self, report: &[u8]) -> io::Result<()> {
        encode_input2(report, &mut self.input_buf);
        write_record(self.fd.as_raw_fd(), &self.input_buf)
    }
}

impl Drop for UhidDevice {
    fn drop(&mut self) {
        self.stop.raise();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        let _ = write_record(self.fd.as_raw_fd(), &UHID_DESTROY.to_ne_bytes());
    }
}

fn reply(fd: RawFd, ev: &[u8]) {
    if let Err(e) = write_record(fd, ev) {
        trace!(error = %e, "failed to write UHID reply");
    }
}

fn service_loop<H: UhidHandler>(fd: &OwnedFd, stop: &StopSignal, mut handler: H) {
    let raw = fd.as_raw_fd();
    let mut buf = vec![0u8; UHID_EVENT_SIZE];
    loop {
        match wait_readable(raw, stop, None) {
            Wake::Stop | Wake::Hangup => return,
            Wake::Timeout => continue,
            Wake::Readable => {}
        }
        loop {
            let n = match read_record(raw, &mut buf) {
                Ok(Some(n)) if n > 0 => n,
                Ok(_) => break,
                Err(e) => {
                    warn!(error = %e, "UHID read failed; stopping virtual device servicing");
                    return;
                }
            };
            let Some(ev) = decode_event(&buf[..n]) else {
                continue;
            };
            match ev {
                UhidEvent::GetReport { id, rnum, rtype } => {
                    let result = handler.get_report(rnum, rtype);
                    trace!(rnum, rtype, ok = result.is_ok(), "UHID GET_REPORT");
                    let ev = encode_get_report_reply(id, result.as_deref().map_err(|&e| e));
                    reply(raw, &ev);
                }
                UhidEvent::SetReport {
                    id,
                    rnum,
                    rtype,
                    data,
                } => {
                    let err = handler.set_report(rnum, rtype, data);
                    reply(raw, &encode_set_report_reply(id, err));
                }
                UhidEvent::Output { rtype, data } => handler.output(rtype, data),
                UhidEvent::Start { .. } => handler.started(),
                UhidEvent::Stop | UhidEvent::Open | UhidEvent::Close | UhidEvent::Other(_) => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_size_matches_kernel_struct() {
        assert_eq!(UHID_EVENT_SIZE, 4376);
    }

    #[test]
    fn create2_layout() {
        let rd = [0x05, 0x01, 0x09, 0x05, 0xA1, 0x01, 0xC0];
        let spec = UhidSpec {
            name: "Pad",
            phys: "dsmaster-virtual",
            uniq: "UNIQ",
            bus: BUS_USB,
            vendor: 0x054C,
            product: 0x0CE6,
            version: 0x0100,
            country: 0,
            report_descriptor: &rd,
        };
        let ev = encode_create2(&spec).unwrap();
        assert_eq!(ev.len(), UHID_EVENT_SIZE);
        assert_eq!(rd_u32(&ev, 0), UHID_CREATE2);
        assert_eq!(&ev[4..8], b"Pad\0");
        assert_eq!(&ev[4 + 128..4 + 128 + 17], b"dsmaster-virtual\0");
        assert_eq!(&ev[4 + 192..4 + 197], b"UNIQ\0");
        assert_eq!(rd_u16(&ev, 4 + 256), rd.len() as u16);
        assert_eq!(rd_u16(&ev, 4 + 258), BUS_USB);
        assert_eq!(rd_u32(&ev, 4 + 260), 0x054C);
        assert_eq!(rd_u32(&ev, 4 + 264), 0x0CE6);
        assert_eq!(rd_u32(&ev, 4 + 268), 0x0100);
        assert_eq!(&ev[4 + 276..4 + 276 + rd.len()], &rd);

        let long_name = "x".repeat(300);
        let ev = encode_create2(&UhidSpec {
            name: &long_name,
            ..spec
        })
        .unwrap();
        assert_eq!(ev[4 + 127], 0, "name stays NUL-terminated");
    }

    #[test]
    fn input_and_reply_encoding() {
        let mut out = Vec::new();
        encode_input2(&[0x01, 0xAA, 0xBB], &mut out);
        assert_eq!(rd_u32(&out, 0), UHID_INPUT2);
        assert_eq!(rd_u16(&out, 4), 3);
        assert_eq!(&out[6..], &[0x01, 0xAA, 0xBB]);

        let ok = encode_get_report_reply(7, Ok(&[0x05, 1, 2]));
        assert_eq!(rd_u32(&ok, 0), UHID_GET_REPORT_REPLY);
        assert_eq!(rd_u32(&ok, 4), 7);
        assert_eq!(rd_u16(&ok, 8), 0);
        assert_eq!(rd_u16(&ok, 10), 3);
        assert_eq!(&ok[12..], &[0x05, 1, 2]);

        let err = encode_get_report_reply(8, Err(ERR_EIO));
        assert_eq!(rd_u16(&err, 8), ERR_EIO);
        assert_eq!(rd_u16(&err, 10), 0);
        assert_eq!(err.len(), 12);

        let set = encode_set_report_reply(9, 0);
        assert_eq!(rd_u32(&set, 0), UHID_SET_REPORT_REPLY);
        assert_eq!(rd_u32(&set, 4), 9);
        assert_eq!(rd_u16(&set, 8), 0);
    }

    #[test]
    fn decode_kernel_events() {
        let mut ev = vec![0u8; UHID_EVENT_SIZE];
        ev[0..4].copy_from_slice(&UHID_GET_REPORT.to_ne_bytes());
        ev[4..8].copy_from_slice(&42u32.to_ne_bytes());
        ev[8] = 0x05;
        ev[9] = UHID_FEATURE_REPORT;
        assert_eq!(
            decode_event(&ev),
            Some(UhidEvent::GetReport {
                id: 42,
                rnum: 0x05,
                rtype: UHID_FEATURE_REPORT
            })
        );

        let mut ev = vec![0u8; UHID_EVENT_SIZE];
        ev[0..4].copy_from_slice(&UHID_OUTPUT.to_ne_bytes());
        ev[4] = 0x02;
        ev[5] = 0xFF;
        ev[4 + UHID_DATA_MAX..4 + UHID_DATA_MAX + 2].copy_from_slice(&2u16.to_ne_bytes());
        ev[4 + UHID_DATA_MAX + 2] = UHID_OUTPUT_REPORT;
        assert_eq!(
            decode_event(&ev),
            Some(UhidEvent::Output {
                rtype: UHID_OUTPUT_REPORT,
                data: &[0x02, 0xFF]
            })
        );

        let mut ev = vec![0u8; UHID_EVENT_SIZE];
        ev[0..4].copy_from_slice(&UHID_SET_REPORT.to_ne_bytes());
        ev[4..8].copy_from_slice(&3u32.to_ne_bytes());
        ev[8] = 0x08;
        ev[9] = UHID_FEATURE_REPORT;
        ev[10..12].copy_from_slice(&2u16.to_ne_bytes());
        ev[12] = 0x08;
        ev[13] = 0x01;
        assert_eq!(
            decode_event(&ev),
            Some(UhidEvent::SetReport {
                id: 3,
                rnum: 0x08,
                rtype: UHID_FEATURE_REPORT,
                data: &[0x08, 0x01]
            })
        );

        let mut ev = vec![0u8; UHID_EVENT_SIZE];
        ev[0..4].copy_from_slice(&UHID_START.to_ne_bytes());
        ev[4] = 0x07;
        assert_eq!(decode_event(&ev), Some(UhidEvent::Start { dev_flags: 7 }));
        assert_eq!(
            decode_event(&UHID_OPEN.to_ne_bytes()),
            Some(UhidEvent::Open)
        );
        assert_eq!(decode_event(&[0, 0]), None);
        assert_eq!(
            decode_event(&0x99u32.to_ne_bytes()),
            Some(UhidEvent::Other(0x99))
        );
    }
}
