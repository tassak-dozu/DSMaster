//! IOKit HID-backed DualSense transport on macOS.
//!
//! Opens the `IOHIDDeviceRef` by its IORegistry entry ID with `kIOHIDOptionsTypeNone` (so
//! macOS games and GameController.framework keep working in Passthrough mode). Input reports
//! arrive via `IOHIDDeviceRegisterInputReportCallback` on a dedicated `CFRunLoop` thread and
//! are copied into a pre-allocated ring buffer (zero allocations on the hot path). Output
//! reports are written asynchronously on a dedicated writer thread using `IOHIDDeviceSetReport`
//! trimmed to the report ID's declared descriptor length.

use std::cell::Cell;
use std::ffi::c_void;
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use parking_lot::{Condvar, Mutex};
use tracing::{debug, warn};

use super::HidError;
use super::enumerate::DeviceInfo;
use super::macos_sys::{
    CFIndex, CFRunLoopGetCurrent, CFRunLoopRef, CFRunLoopRunInMode, CFRunLoopStop, CfRef,
    IOHIDDeviceClose, IOHIDDeviceGetReport, IOHIDDeviceOpen,
    IOHIDDeviceRegisterInputReportCallback, IOHIDDeviceRegisterRemovalCallback,
    IOHIDDeviceScheduleWithRunLoop, IOHIDDeviceSetReport, IOHIDDeviceUnscheduleFromRunLoop,
    IOHIDReportType, IOReturn, create_hid_device_by_entry_id, device_prop_bytes,
    kCFRunLoopDefaultMode, kIOHIDOptionsTypeNone, kIOHIDReportTypeFeature, kIOHIDReportTypeOutput,
    kIOReturnSuccess, parse_entry_path,
};
use super::report_descriptor::{ReportDescriptorSummary, ReportKind};
use crate::protocol::{
    DS_FEATURE_REPORT_CALIBRATION, DS_FEATURE_REPORT_CALIBRATION_SIZE, FEATURE_REPORT_FIRMWARE_ID,
    FEATURE_REPORT_FIRMWARE_SIZE, FEATURE_REPORT_PAIRING_ID, FEATURE_REPORT_PAIRING_SIZE,
    FirmwareInfo, ImuCalibration, parse_calibration_report, parse_firmware_feature_20,
    parse_pairing_feature_09,
};

const MAX_REPORT_LEN: usize = 4096;
const READ_RING_DEPTH: usize = 16;
const WRITE_QUEUE_DEPTH: usize = 4;

type OutputLengths = Option<Box<[u16; 256]>>;

fn load_output_lengths(dev: &CfRef) -> OutputLengths {
    let table = unsafe { device_prop_bytes(dev.as_mut_ptr(), "ReportDescriptor") }
        .and_then(|d| ReportDescriptorSummary::parse(&d).ok())
        .map(|s| Box::new(s.byte_len_table(ReportKind::Output)));
    if table.is_none() {
        debug!("No usable HID report descriptor; writes will send the full output buffer");
    }
    table
}

#[inline]
fn write_len(table: &OutputLengths, buf: &[u8]) -> usize {
    let Some(&id) = buf.first() else {
        return 0;
    };
    match table.as_ref().map(|t| t[id as usize] as usize) {
        Some(len) if len > 0 => len.min(buf.len()),
        _ => buf.len(),
    }
}

fn deadline_after(timeout_ms: u32) -> Option<Instant> {
    if timeout_ms == u32::MAX {
        None
    } else {
        Some(Instant::now() + Duration::from_millis(u64::from(timeout_ms)))
    }
}

/// Sends one HID output report via `IOHIDDeviceSetReport`.
///
/// For numbered reports (`buf[0] != 0`, which is always true for DualSense), Apple's IOKit
/// expects `reportID = buf[0]` and `report` starting at `buf[0]` (matching `hidapi` `mac/hid.c`).
fn set_output_report(dev_ptr: usize, data: &[u8]) -> IOReturn {
    if data.is_empty() {
        return kIOReturnSuccess;
    }
    let report_id = data[0];
    let (ptr, len) = if report_id == 0 {
        if data.len() <= 1 {
            return kIOReturnSuccess;
        }
        (data[1..].as_ptr(), (data.len() - 1) as CFIndex)
    } else {
        (data.as_ptr(), data.len() as CFIndex)
    };
    unsafe {
        IOHIDDeviceSetReport(
            dev_ptr as *mut c_void,
            kIOHIDReportTypeOutput,
            CFIndex::from(report_id),
            ptr,
            len,
        )
    }
}

struct ReadRing {
    slots: Box<[Box<[u8]>]>,
    lens: [usize; READ_RING_DEPTH],
    head: usize,
    count: usize,
    disconnected: bool,
}

impl ReadRing {
    fn new(slot_len: usize) -> Self {
        Self {
            slots: (0..READ_RING_DEPTH)
                .map(|_| vec![0u8; slot_len].into_boxed_slice())
                .collect(),
            lens: [0; READ_RING_DEPTH],
            head: 0,
            count: 0,
            disconnected: false,
        }
    }

    fn push(&mut self, report_id: u32, bytes: &[u8]) {
        // Drop oldest report if full so the session always sees fresh controller state.
        if self.count == READ_RING_DEPTH {
            self.head = (self.head + 1) % READ_RING_DEPTH;
            self.count -= 1;
        }
        let idx = (self.head + self.count) % READ_RING_DEPTH;
        let slot = &mut self.slots[idx];
        let need_prefix = report_id != 0 && (bytes.is_empty() || bytes[0] != report_id as u8);
        let len = if need_prefix {
            let copy_n = bytes.len().min(slot.len().saturating_sub(1));
            if !slot.is_empty() {
                slot[0] = report_id as u8;
                slot[1..1 + copy_n].copy_from_slice(&bytes[..copy_n]);
                1 + copy_n
            } else {
                0
            }
        } else {
            let copy_n = bytes.len().min(slot.len());
            slot[..copy_n].copy_from_slice(&bytes[..copy_n]);
            copy_n
        };
        self.lens[idx] = len;
        self.count += 1;
    }

    fn pop_into(&mut self, dst: &mut [u8]) -> Option<usize> {
        if self.count == 0 {
            return None;
        }
        let idx = self.head;
        let len = self.lens[idx].min(dst.len());
        dst[..len].copy_from_slice(&self.slots[idx][..len]);
        self.head = (self.head + 1) % READ_RING_DEPTH;
        self.count -= 1;
        Some(len)
    }
}

struct ReadShared {
    ring: Mutex<ReadRing>,
    ready: Condvar,
    cancelled: AtomicBool,
}

#[derive(Clone)]
pub struct CancelHandle {
    shared: Arc<ReadShared>,
}

impl CancelHandle {
    #[inline]
    pub fn cancel(&self) {
        self.shared.cancelled.store(true, Ordering::Release);
        let _guard = self.shared.ring.lock();
        self.shared.ready.notify_all();
    }
}

pub enum ReadOutcome<'a> {
    Report(&'a [u8]),
    Timeout,
    Cancelled,
    Disconnected,
}

unsafe extern "C" fn on_input_report(
    context: *mut c_void,
    _result: IOReturn,
    _sender: *mut c_void,
    _report_type: IOHIDReportType,
    report_id: u32,
    report: *mut u8,
    report_length: CFIndex,
) {
    if context.is_null() || report.is_null() || report_length <= 0 {
        return;
    }
    let shared = unsafe { &*(context.cast::<ReadShared>()) };
    let bytes = unsafe { std::slice::from_raw_parts(report, report_length as usize) };
    {
        let mut ring = shared.ring.lock();
        ring.push(report_id, bytes);
    }
    shared.ready.notify_one();
}

unsafe extern "C" fn on_device_removed(
    context: *mut c_void,
    _result: IOReturn,
    _sender: *mut c_void,
) {
    if context.is_null() {
        return;
    }
    let shared = unsafe { &*(context.cast::<ReadShared>()) };
    {
        let mut ring = shared.ring.lock();
        ring.disconnected = true;
    }
    shared.ready.notify_all();
}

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
    error: AtomicI32,
}

struct AsyncWriter {
    shared: Arc<WriterShared>,
    thread: Option<JoinHandle<()>>,
}

impl AsyncWriter {
    fn spawn(dev_ptr: usize, slot_len: usize, io_lock: Arc<Mutex<()>>) -> Result<Self, HidError> {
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
        });
        let shared_c = Arc::clone(&shared);
        let thread = thread::Builder::new()
            .name("ds-hid-writer".to_owned())
            .spawn(move || writer_loop(dev_ptr, &shared_c, slot_len, &io_lock))
            .map_err(|e| HidError::Os("spawn(hid writer)", e.raw_os_error().unwrap_or(1) as u32))?;
        Ok(Self {
            shared,
            thread: Some(thread),
        })
    }

    fn submit(&self, data: &[u8], timeout_ms: u32) -> Result<(), HidError> {
        const OP: &str = "IOHIDDeviceSetReport";
        let prev = self.shared.error.load(Ordering::Acquire);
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
        if prev != 0 {
            let _ = self
                .shared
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
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn writer_loop(dev_ptr: usize, shared: &WriterShared, slot_len: usize, io_lock: &Mutex<()>) {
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

        let rc = {
            let _io = io_lock.lock();
            set_output_report(dev_ptr, &local[..len])
        };
        if rc == kIOReturnSuccess {
            logged = false;
        } else {
            if !logged {
                warn!(
                    ioreturn = format_args!("0x{:08X}", rc as u32),
                    "Asynchronous IOKit output report write failed"
                );
                logged = true;
            }
            shared.error.store(rc, Ordering::Release);
        }
    }
}

pub struct DualSenseDevice {
    info: DeviceInfo,
    dev: CfRef,
    io_lock: Arc<Mutex<()>>,
    read_shared: Arc<ReadShared>,
    runloop_ptr: Arc<Mutex<Option<usize>>>,
    runloop_stop: Arc<AtomicBool>,
    runloop_thread: Option<JoinHandle<()>>,
    writer: Option<AsyncWriter>,
    out_lengths: OutputLengths,
    read_buf: Box<[u8]>,
    write_buf: Box<[u8]>,
    raw_calibration_05: Cell<Option<[u8; DS_FEATURE_REPORT_CALIBRATION_SIZE]>>,
}

// `IOHIDDeviceRef` is opened and scheduled on its dedicated runloop thread; synchronous
// feature/output report calls are serialized via `io_lock`, and `DualSenseDevice` is owned
// by one session thread.
unsafe impl Send for DualSenseDevice {}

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

        let entry_id = parse_entry_path(&info.device_path)
            .ok_or(HidError::Os("parse_entry_path", libc::EINVAL as u32))?;
        let dev = create_hid_device_by_entry_id(entry_id)
            .ok_or(HidError::Os("IOHIDDeviceCreate", libc::ENODEV as u32))?;
        let rc = unsafe { IOHIDDeviceOpen(dev.as_mut_ptr(), kIOHIDOptionsTypeNone) };
        if rc != kIOReturnSuccess {
            return Err(HidError::Os("IOHIDDeviceOpen", rc as u32));
        }

        let out_lengths = load_output_lengths(&dev);
        let read_shared = Arc::new(ReadShared {
            ring: Mutex::new(ReadRing::new(info.input_report_len)),
            ready: Condvar::new(),
            cancelled: AtomicBool::new(false),
        });

        let io_lock = Arc::new(Mutex::new(()));
        let dev_ptr = dev.as_mut_ptr() as usize;
        let writer = match AsyncWriter::spawn(dev_ptr, info.output_report_len, Arc::clone(&io_lock))
        {
            Ok(w) => w,
            Err(e) => {
                unsafe { IOHIDDeviceClose(dev.as_mut_ptr(), kIOHIDOptionsTypeNone) };
                return Err(e);
            }
        };

        let runloop_ptr = Arc::new(Mutex::new(None));
        let runloop_stop = Arc::new(AtomicBool::new(false));
        let rl_ready = Arc::new((Mutex::new(false), Condvar::new()));
        let rl_ptr_c = Arc::clone(&runloop_ptr);
        let rl_stop_c = Arc::clone(&runloop_stop);
        let rl_ready_c = Arc::clone(&rl_ready);
        let read_shared_c = Arc::clone(&read_shared);
        let cb_buf_len = info.input_report_len;

        let runloop_thread = match thread::Builder::new()
            .name("ds-hid-runloop".to_owned())
            .spawn(move || {
                let mut cb_buf = vec![0u8; cb_buf_len].into_boxed_slice();
                let rl = unsafe { CFRunLoopGetCurrent() };
                let ctx = Arc::as_ptr(&read_shared_c).cast_mut().cast::<c_void>();
                unsafe {
                    IOHIDDeviceRegisterInputReportCallback(
                        dev_ptr as *mut c_void,
                        cb_buf.as_mut_ptr(),
                        cb_buf.len() as CFIndex,
                        Some(on_input_report),
                        ctx,
                    );
                    IOHIDDeviceRegisterRemovalCallback(
                        dev_ptr as *mut c_void,
                        Some(on_device_removed),
                        ctx,
                    );
                    IOHIDDeviceScheduleWithRunLoop(
                        dev_ptr as *mut c_void,
                        rl,
                        kCFRunLoopDefaultMode,
                    );
                }
                *rl_ptr_c.lock() = Some(rl as usize);
                {
                    let mut started = rl_ready_c.0.lock();
                    *started = true;
                    rl_ready_c.1.notify_all();
                }

                while !rl_stop_c.load(Ordering::Acquire) {
                    unsafe { CFRunLoopRunInMode(kCFRunLoopDefaultMode, 0.25, 0) };
                }

                // Clear the stored CFRunLoopRef while this thread (and its runloop) is still
                // alive so `Drop` can never pass a destroyed CFRunLoopRef to `CFRunLoopStop`.
                *rl_ptr_c.lock() = None;

                unsafe {
                    IOHIDDeviceRegisterInputReportCallback(
                        dev_ptr as *mut c_void,
                        cb_buf.as_mut_ptr(),
                        cb_buf.len() as CFIndex,
                        None,
                        ptr::null_mut(),
                    );
                    IOHIDDeviceRegisterRemovalCallback(
                        dev_ptr as *mut c_void,
                        None,
                        ptr::null_mut(),
                    );
                    IOHIDDeviceUnscheduleFromRunLoop(
                        dev_ptr as *mut c_void,
                        rl,
                        kCFRunLoopDefaultMode,
                    );
                }
            }) {
            Ok(t) => t,
            Err(e) => {
                drop(writer);
                unsafe { IOHIDDeviceClose(dev.as_mut_ptr(), kIOHIDOptionsTypeNone) };
                return Err(HidError::Os(
                    "spawn(hid runloop)",
                    e.raw_os_error().unwrap_or(1) as u32,
                ));
            }
        };

        // Wait until the runloop is scheduled before returning.
        {
            let mut started = rl_ready.0.lock();
            while !*started {
                rl_ready.1.wait(&mut started);
            }
        }

        let read_buf = vec![0u8; info.input_report_len].into_boxed_slice();
        let write_buf = vec![0u8; info.output_report_len].into_boxed_slice();

        Ok(Self {
            info,
            dev,
            io_lock,
            read_shared,
            runloop_ptr,
            runloop_stop,
            runloop_thread: Some(runloop_thread),
            writer: Some(writer),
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

    #[inline]
    pub fn raw_calibration_05(&self) -> Option<[u8; DS_FEATURE_REPORT_CALIBRATION_SIZE]> {
        self.raw_calibration_05.get()
    }

    #[inline]
    pub fn cancel_handle(&self) -> CancelHandle {
        CancelHandle {
            shared: Arc::clone(&self.read_shared),
        }
    }

    #[inline]
    pub fn write_buf_mut(&mut self) -> &mut [u8] {
        &mut self.write_buf
    }

    fn get_feature(&self, id: u8, min_len: usize) -> Result<Vec<u8>, IOReturn> {
        let cap = self.info.feature_report_len.max(min_len).min(MAX_REPORT_LEN);
        // Reserve one extra byte so prepending a stripped report ID never drops the last byte.
        let mut buf = vec![0u8; cap + 1];
        buf[0] = id;
        let mut len = cap as CFIndex;
        let rc = {
            let _io = self.io_lock.lock();
            unsafe {
                IOHIDDeviceGetReport(
                    self.dev.as_mut_ptr(),
                    kIOHIDReportTypeFeature,
                    CFIndex::from(id),
                    buf.as_mut_ptr(),
                    &mut len,
                )
            }
        };
        if rc != kIOReturnSuccess {
            return Err(rc);
        }
        let actual = usize::try_from(len).unwrap_or(0).min(cap);
        normalize_feature_report(&mut buf, id, actual);
        Ok(buf)
    }

    pub fn read_feature_calibration(&self) -> Result<Option<ImuCalibration>, HidError> {
        let buf = self
            .get_feature(
                DS_FEATURE_REPORT_CALIBRATION,
                DS_FEATURE_REPORT_CALIBRATION_SIZE,
            )
            .map_err(|rc| HidError::Os("IOHIDDeviceGetReport(0x05)", rc as u32))?;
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

    pub fn read_feature_pairing_mac(&self) -> Option<[u8; 6]> {
        let buf = self
            .get_feature(FEATURE_REPORT_PAIRING_ID, FEATURE_REPORT_PAIRING_SIZE)
            .ok()?;
        parse_pairing_feature_09(&buf)
    }

    pub fn read_feature_firmware_info(&self) -> Option<FirmwareInfo> {
        let buf = self
            .get_feature(FEATURE_REPORT_FIRMWARE_ID, FEATURE_REPORT_FIRMWARE_SIZE)
            .ok()?;
        parse_firmware_feature_20(&buf)
    }

    #[inline]
    pub fn read_report(&mut self, timeout_ms: u32) -> Result<ReadOutcome<'_>, HidError> {
        let deadline = deadline_after(timeout_ms);
        let mut ring = self.read_shared.ring.lock();
        loop {
            if self.read_shared.cancelled.load(Ordering::Acquire) {
                return Ok(ReadOutcome::Cancelled);
            }
            if let Some(len) = ring.pop_into(&mut self.read_buf) {
                return Ok(ReadOutcome::Report(&self.read_buf[..len]));
            }
            if ring.disconnected {
                return Ok(ReadOutcome::Disconnected);
            }
            match deadline {
                None => self.read_shared.ready.wait(&mut ring),
                Some(d) => {
                    if self.read_shared.ready.wait_until(&mut ring, d).timed_out() {
                        if self.read_shared.cancelled.load(Ordering::Acquire) {
                            return Ok(ReadOutcome::Cancelled);
                        }
                        if let Some(len) = ring.pop_into(&mut self.read_buf) {
                            return Ok(ReadOutcome::Report(&self.read_buf[..len]));
                        }
                        if ring.disconnected {
                            return Ok(ReadOutcome::Disconnected);
                        }
                        return Ok(ReadOutcome::Timeout);
                    }
                }
            }
        }
    }

    #[inline]
    pub fn write_report(&mut self, timeout_ms: u32) -> Result<(), HidError> {
        let len = write_len(&self.out_lengths, &self.write_buf);
        match self.writer.as_ref() {
            Some(writer) => writer.submit(&self.write_buf[..len], timeout_ms),
            None => Err(HidError::Os("IOHIDDeviceSetReport", libc::ENODEV as u32)),
        }
    }
}

impl Drop for DualSenseDevice {
    fn drop(&mut self) {
        self.cancel_handle().cancel();
        // Stop writer before closing the IOHIDDevice.
        drop(self.writer.take());
        self.runloop_stop.store(true, Ordering::Release);
        {
            let rl_guard = self.runloop_ptr.lock();
            if let Some(rl) = *rl_guard {
                unsafe { CFRunLoopStop(rl as CFRunLoopRef) };
            }
        }
        if let Some(t) = self.runloop_thread.take() {
            let _ = t.join();
        }
        unsafe { IOHIDDeviceClose(self.dev.as_mut_ptr(), kIOHIDOptionsTypeNone) };
    }
}

fn normalize_feature_report(buf: &mut Vec<u8>, id: u8, actual: usize) {
    let actual = actual.min(buf.len());
    if id != 0 && actual > 0 && buf[0] != id {
        if buf.len() < actual + 1 {
            buf.resize(actual + 1, 0);
        }
        buf.copy_within(..actual, 1);
        buf[0] = id;
        buf.truncate(actual + 1);
    } else {
        buf.truncate(actual);
    }
}

/// Dedicated write-only IOKit HID handle for asynchronous Bluetooth audio/haptics streaming.
pub struct DualSenseWriteHandle {
    dev: CfRef,
    out_lengths: OutputLengths,
    write_buf: Box<[u8]>,
}

unsafe impl Send for DualSenseWriteHandle {}

impl DualSenseWriteHandle {
    pub fn open(device_path: &str, output_report_len: usize) -> Result<Self, HidError> {
        if output_report_len == 0 || output_report_len > MAX_REPORT_LEN {
            return Err(HidError::ReportSizeOutOfBounds {
                input: 0,
                output: output_report_len,
            });
        }
        let entry_id = parse_entry_path(device_path)
            .ok_or(HidError::Os("parse_entry_path", libc::EINVAL as u32))?;
        let dev = create_hid_device_by_entry_id(entry_id)
            .ok_or(HidError::Os("IOHIDDeviceCreate", libc::ENODEV as u32))?;
        let rc = unsafe { IOHIDDeviceOpen(dev.as_mut_ptr(), kIOHIDOptionsTypeNone) };
        if rc != kIOReturnSuccess {
            return Err(HidError::Os("IOHIDDeviceOpen(write handle)", rc as u32));
        }
        let out_lengths = load_output_lengths(&dev);
        Ok(Self {
            dev,
            out_lengths,
            write_buf: vec![0u8; output_report_len].into_boxed_slice(),
        })
    }

    #[inline]
    pub fn write_buf_mut(&mut self) -> &mut [u8] {
        &mut self.write_buf
    }

    #[inline]
    pub fn write_report(&mut self, _timeout_ms: u32) -> Result<(), HidError> {
        let len = write_len(&self.out_lengths, &self.write_buf);
        let rc = set_output_report(self.dev.as_mut_ptr() as usize, &self.write_buf[..len]);
        if rc == kIOReturnSuccess {
            Ok(())
        } else {
            Err(HidError::Os("IOHIDDeviceSetReport(write handle)", rc as u32))
        }
    }
}

impl Drop for DualSenseWriteHandle {
    fn drop(&mut self) {
        unsafe { IOHIDDeviceClose(self.dev.as_mut_ptr(), kIOHIDOptionsTypeNone) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hid::report_descriptor::tests::DUALSENSE_BT_DESCRIPTOR;
    use crate::protocol::HID_REPORT_DESCRIPTOR;

    fn table(desc: &[u8]) -> OutputLengths {
        Some(Box::new(
            ReportDescriptorSummary::parse(desc)
                .unwrap()
                .byte_len_table(ReportKind::Output),
        ))
    }

    #[test]
    fn write_len_trims_to_declared_report_size() {
        let bt = table(DUALSENSE_BT_DESCRIPTOR);
        let usb = table(HID_REPORT_DESCRIPTOR);
        let mut buf = vec![0u8; 547];
        buf[0] = 0x31;
        assert_eq!(write_len(&bt, &buf), 78);
        buf[0] = 0x32;
        assert_eq!(write_len(&bt, &buf), 142);
        buf[0] = 0x35;
        assert_eq!(write_len(&bt, &buf), 334);
        buf[0] = 0x02;
        assert_eq!(write_len(&usb, &buf), 48);
    }

    #[test]
    fn read_ring_keeps_fifo_and_drops_oldest_on_overflow() {
        let mut ring = ReadRing::new(8);
        for i in 0..(READ_RING_DEPTH + 3) {
            ring.push(0x01, &[0x01, i as u8]);
        }
        let mut out = [0u8; 8];
        let len = ring.pop_into(&mut out).unwrap();
        assert_eq!(len, 2);
        assert_eq!(out[0], 0x01);
        assert_eq!(out[1], 3);
    }

    #[test]
    fn normalize_feature_report_prepends_missing_id_without_truncating() {
        // IOKit stripped the leading report ID and filled the 4-byte payload.
        let mut buf = vec![0xAA, 0xBB, 0xCC, 0xDD, 0x00];
        normalize_feature_report(&mut buf, 0x05, 4);
        assert_eq!(buf, vec![0x05, 0xAA, 0xBB, 0xCC, 0xDD]);

        // IOKit kept the leading report ID and returned a short 3-byte report.
        let mut short = vec![0x05, 0x11, 0x22, 0x00, 0x00];
        normalize_feature_report(&mut short, 0x05, 3);
        assert_eq!(short, vec![0x05, 0x11, 0x22]);
    }
}
