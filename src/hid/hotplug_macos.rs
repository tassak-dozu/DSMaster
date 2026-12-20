//! HID hot-plug notifications on macOS via `IOHIDManager`.

use std::ffi::c_void;
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};

use crossbeam_channel::{Receiver, Sender, bounded};
use parking_lot::{Condvar, Mutex};
use tracing::{debug, warn};

use super::HidError;
use super::enumerate::sys::device_info_from_hid;
use super::macos_sys::{
    CFRunLoopGetCurrent, CFRunLoopRef, CFRunLoopRunInMode, CFRunLoopStop, CfRef, IOHIDDeviceRef,
    IOHIDManagerClose, IOHIDManagerCreate, IOHIDManagerOpen,
    IOHIDManagerRegisterDeviceMatchingCallback, IOHIDManagerRegisterDeviceRemovalCallback,
    IOHIDManagerScheduleWithRunLoop, IOHIDManagerSetDeviceMatchingMultiple,
    IOHIDManagerUnscheduleFromRunLoop, IOReturn, device_entry_id, dualsense_matching_array,
    format_entry_path, kCFAllocatorDefault, kCFRunLoopDefaultMode, kIOHIDOptionsTypeNone,
    kIOReturnSuccess,
};

#[derive(Debug, Clone)]
pub enum HotPlugEvent {
    Arrived(String),
    Removed(String),
}

pub struct HotPlugMonitor {
    rx: Receiver<HotPlugEvent>,
    runloop_ptr: Arc<Mutex<Option<usize>>>,
    runloop_stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

struct CallbackCtx {
    tx: Sender<HotPlugEvent>,
}

unsafe extern "C" fn on_device_matched(
    context: *mut c_void,
    _result: IOReturn,
    _sender: *mut c_void,
    device: IOHIDDeviceRef,
) {
    if context.is_null() || device.is_null() {
        return;
    }
    let ctx = unsafe { &*(context.cast::<CallbackCtx>()) };
    if let Some(info) = unsafe { device_info_from_hid(device) } {
        debug!(path = %info.device_path, "DualSense HID device arrived (IOKit)");
        let _ = ctx.tx.try_send(HotPlugEvent::Arrived(info.device_path));
    }
}

unsafe extern "C" fn on_device_removed(
    context: *mut c_void,
    _result: IOReturn,
    _sender: *mut c_void,
    device: IOHIDDeviceRef,
) {
    if context.is_null() || device.is_null() {
        return;
    }
    let ctx = unsafe { &*(context.cast::<CallbackCtx>()) };
    if let Some(entry_id) = unsafe { device_entry_id(device) } {
        let path = format_entry_path(entry_id);
        debug!(path = %path, "DualSense HID device removed (IOKit)");
        let _ = ctx.tx.try_send(HotPlugEvent::Removed(path));
    }
}

impl HotPlugMonitor {
    pub fn new() -> Result<Self, HidError> {
        let (tx, rx) = bounded(64);
        let runloop_ptr = Arc::new(Mutex::new(None));
        let runloop_stop = Arc::new(AtomicBool::new(false));
        let ready = Arc::new((Mutex::new(false), Condvar::new()));

        let rl_ptr_c = Arc::clone(&runloop_ptr);
        let rl_stop_c = Arc::clone(&runloop_stop);
        let ready_c = Arc::clone(&ready);

        let thread = thread::Builder::new()
            .name("ds-hotplug".to_owned())
            .spawn(move || {
                let mgr_raw =
                    unsafe { IOHIDManagerCreate(kCFAllocatorDefault, kIOHIDOptionsTypeNone) };
                let Some(mgr) = (unsafe { CfRef::from_owned(mgr_raw.cast_const()) }) else {
                    warn!("IOHIDManagerCreate failed; controller hot-plug detection unavailable");
                    let mut done = ready_c.0.lock();
                    *done = true;
                    ready_c.1.notify_all();
                    return;
                };
                if let Some(matching) = dualsense_matching_array() {
                    unsafe {
                        IOHIDManagerSetDeviceMatchingMultiple(mgr.as_mut_ptr(), matching.as_ptr());
                    }
                }

                let ctx = Box::new(CallbackCtx { tx });
                let ctx_ptr = (&*ctx as *const CallbackCtx).cast_mut().cast::<c_void>();
                let rl = unsafe { CFRunLoopGetCurrent() };

                unsafe {
                    IOHIDManagerRegisterDeviceMatchingCallback(
                        mgr.as_mut_ptr(),
                        Some(on_device_matched),
                        ctx_ptr,
                    );
                    IOHIDManagerRegisterDeviceRemovalCallback(
                        mgr.as_mut_ptr(),
                        Some(on_device_removed),
                        ctx_ptr,
                    );
                    IOHIDManagerScheduleWithRunLoop(mgr.as_mut_ptr(), rl, kCFRunLoopDefaultMode);
                }

                let rc = unsafe { IOHIDManagerOpen(mgr.as_mut_ptr(), kIOHIDOptionsTypeNone) };
                if rc != kIOReturnSuccess {
                    warn!(
                        ioreturn = format_args!("0x{:08X}", rc as u32),
                        "IOHIDManagerOpen failed; controller hot-plug detection unavailable"
                    );
                    unsafe {
                        IOHIDManagerRegisterDeviceMatchingCallback(
                            mgr.as_mut_ptr(),
                            None,
                            ptr::null_mut(),
                        );
                        IOHIDManagerRegisterDeviceRemovalCallback(
                            mgr.as_mut_ptr(),
                            None,
                            ptr::null_mut(),
                        );
                        IOHIDManagerUnscheduleFromRunLoop(
                            mgr.as_mut_ptr(),
                            rl,
                            kCFRunLoopDefaultMode,
                        );
                    }
                    let mut done = ready_c.0.lock();
                    *done = true;
                    ready_c.1.notify_all();
                    return;
                }

                *rl_ptr_c.lock() = Some(rl as usize);
                {
                    let mut done = ready_c.0.lock();
                    *done = true;
                    ready_c.1.notify_all();
                }

                while !rl_stop_c.load(Ordering::Acquire) {
                    unsafe { CFRunLoopRunInMode(kCFRunLoopDefaultMode, 0.25, 0) };
                }

                // Clear the stored CFRunLoopRef while this thread (and its runloop) is still
                // alive so `Drop` can never pass a destroyed CFRunLoopRef to `CFRunLoopStop`.
                *rl_ptr_c.lock() = None;

                unsafe {
                    IOHIDManagerRegisterDeviceMatchingCallback(
                        mgr.as_mut_ptr(),
                        None,
                        ptr::null_mut(),
                    );
                    IOHIDManagerRegisterDeviceRemovalCallback(
                        mgr.as_mut_ptr(),
                        None,
                        ptr::null_mut(),
                    );
                    IOHIDManagerUnscheduleFromRunLoop(mgr.as_mut_ptr(), rl, kCFRunLoopDefaultMode);
                    IOHIDManagerClose(mgr.as_mut_ptr(), kIOHIDOptionsTypeNone);
                }
                drop(ctx);
            })
            .ok();

        if thread.is_some() {
            let mut done = ready.0.lock();
            while !*done {
                ready.1.wait(&mut done);
            }
        }

        Ok(Self {
            rx,
            runloop_ptr,
            runloop_stop,
            thread,
        })
    }

    #[inline]
    pub fn receiver(&self) -> &Receiver<HotPlugEvent> {
        &self.rx
    }
}

impl Drop for HotPlugMonitor {
    fn drop(&mut self) {
        self.runloop_stop.store(true, Ordering::Release);
        {
            let rl_guard = self.runloop_ptr.lock();
            if let Some(rl) = *rl_guard {
                unsafe { CFRunLoopStop(rl as CFRunLoopRef) };
            }
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}
