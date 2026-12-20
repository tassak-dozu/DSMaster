//! CoreFoundation and IOKit HID FFI helpers for macOS.

#![allow(non_camel_case_types, non_upper_case_globals, dead_code)]

use std::ffi::{CStr, c_char, c_void};
use std::ptr::{self, NonNull};

use crate::protocol::{DUALSENSE_EDGE_PID, DUALSENSE_PID, SONY_VID};

pub type CFTypeRef = *const c_void;
pub type CFAllocatorRef = *const c_void;
pub type CFStringRef = *const c_void;
pub type CFNumberRef = *const c_void;
pub type CFDataRef = *const c_void;
pub type CFDictionaryRef = *const c_void;
pub type CFMutableDictionaryRef = *mut c_void;
pub type CFArrayRef = *const c_void;
pub type CFSetRef = *const c_void;
pub type CFRunLoopRef = *mut c_void;
pub type CFRunLoopMode = CFStringRef;
pub type CFIndex = isize;
pub type CFTypeID = usize;
pub type CFStringEncoding = u32;
pub type CFNumberType = isize;
pub type Boolean = u8;

pub type IOReturn = i32;
pub type IOOptionBits = u32;
pub type mach_port_t = u32;
pub type io_object_t = u32;
pub type io_service_t = io_object_t;
pub type io_registry_entry_t = io_object_t;
pub type IOHIDManagerRef = *mut c_void;
pub type IOHIDDeviceRef = *mut c_void;
pub type IOHIDReportType = u32;

pub const kCFAllocatorDefault: CFAllocatorRef = ptr::null();
pub const kCFStringEncodingUTF8: CFStringEncoding = 0x0800_0100;
pub const kCFNumberSInt32Type: CFNumberType = 3;
pub const kCFNumberSInt64Type: CFNumberType = 4;

pub const kIOReturnSuccess: IOReturn = 0;
pub const kIOHIDOptionsTypeNone: IOOptionBits = 0;
pub const kIOMainPortDefault: mach_port_t = 0;

pub const kIOHIDReportTypeInput: IOHIDReportType = 0;
pub const kIOHIDReportTypeOutput: IOHIDReportType = 1;
pub const kIOHIDReportTypeFeature: IOHIDReportType = 2;

pub type IOHIDDeviceCallback = unsafe extern "C" fn(
    context: *mut c_void,
    result: IOReturn,
    sender: *mut c_void,
    device: IOHIDDeviceRef,
);

pub type IOHIDReportCallback = unsafe extern "C" fn(
    context: *mut c_void,
    result: IOReturn,
    sender: *mut c_void,
    report_type: IOHIDReportType,
    report_id: u32,
    report: *mut u8,
    report_length: CFIndex,
);

pub type IOHIDCallback =
    unsafe extern "C" fn(context: *mut c_void, result: IOReturn, sender: *mut c_void);

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    pub static kCFRunLoopDefaultMode: CFRunLoopMode;
    pub static kCFTypeDictionaryKeyCallBacks: c_void;
    pub static kCFTypeDictionaryValueCallBacks: c_void;
    pub static kCFTypeArrayCallBacks: c_void;

    pub fn CFRetain(cf: CFTypeRef) -> CFTypeRef;
    pub fn CFRelease(cf: CFTypeRef);
    pub fn CFGetTypeID(cf: CFTypeRef) -> CFTypeID;
    pub fn CFStringGetTypeID() -> CFTypeID;
    pub fn CFNumberGetTypeID() -> CFTypeID;
    pub fn CFDataGetTypeID() -> CFTypeID;

    pub fn CFStringCreateWithBytes(
        alloc: CFAllocatorRef,
        bytes: *const u8,
        num_bytes: CFIndex,
        encoding: CFStringEncoding,
        is_external_representation: Boolean,
    ) -> CFStringRef;
    pub fn CFStringGetLength(the_string: CFStringRef) -> CFIndex;
    pub fn CFStringGetCString(
        the_string: CFStringRef,
        buffer: *mut c_char,
        buffer_size: CFIndex,
        encoding: CFStringEncoding,
    ) -> Boolean;

    pub fn CFNumberCreate(
        allocator: CFAllocatorRef,
        the_type: CFNumberType,
        value_ptr: *const c_void,
    ) -> CFNumberRef;
    pub fn CFNumberGetValue(
        number: CFNumberRef,
        the_type: CFNumberType,
        value_ptr: *mut c_void,
    ) -> Boolean;

    pub fn CFDataGetLength(the_data: CFDataRef) -> CFIndex;
    pub fn CFDataGetBytePtr(the_data: CFDataRef) -> *const u8;

    pub fn CFDictionaryCreateMutable(
        allocator: CFAllocatorRef,
        capacity: CFIndex,
        key_callbacks: *const c_void,
        value_callbacks: *const c_void,
    ) -> CFMutableDictionaryRef;
    pub fn CFDictionarySetValue(
        the_dict: CFMutableDictionaryRef,
        key: *const c_void,
        value: *const c_void,
    );

    pub fn CFArrayCreate(
        allocator: CFAllocatorRef,
        values: *const *const c_void,
        num_values: CFIndex,
        callbacks: *const c_void,
    ) -> CFArrayRef;

    pub fn CFSetGetCount(the_set: CFSetRef) -> CFIndex;
    pub fn CFSetGetValues(the_set: CFSetRef, values: *mut *const c_void);

    pub fn CFRunLoopGetCurrent() -> CFRunLoopRef;
    pub fn CFRunLoopRun();
    pub fn CFRunLoopRunInMode(
        mode: CFRunLoopMode,
        seconds: f64,
        return_after_source_handled: Boolean,
    ) -> i32;
    pub fn CFRunLoopStop(rl: CFRunLoopRef);
}

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    pub fn IOHIDManagerCreate(allocator: CFAllocatorRef, options: IOOptionBits) -> IOHIDManagerRef;
    pub fn IOHIDManagerSetDeviceMatchingMultiple(manager: IOHIDManagerRef, multiple: CFArrayRef);
    pub fn IOHIDManagerOpen(manager: IOHIDManagerRef, options: IOOptionBits) -> IOReturn;
    pub fn IOHIDManagerClose(manager: IOHIDManagerRef, options: IOOptionBits) -> IOReturn;
    pub fn IOHIDManagerCopyDevices(manager: IOHIDManagerRef) -> CFSetRef;
    pub fn IOHIDManagerRegisterDeviceMatchingCallback(
        manager: IOHIDManagerRef,
        callback: Option<IOHIDDeviceCallback>,
        context: *mut c_void,
    );
    pub fn IOHIDManagerRegisterDeviceRemovalCallback(
        manager: IOHIDManagerRef,
        callback: Option<IOHIDDeviceCallback>,
        context: *mut c_void,
    );
    pub fn IOHIDManagerScheduleWithRunLoop(
        manager: IOHIDManagerRef,
        run_loop: CFRunLoopRef,
        run_loop_mode: CFRunLoopMode,
    );
    pub fn IOHIDManagerUnscheduleFromRunLoop(
        manager: IOHIDManagerRef,
        run_loop: CFRunLoopRef,
        run_loop_mode: CFRunLoopMode,
    );

    pub fn IOHIDDeviceCreate(allocator: CFAllocatorRef, service: io_service_t) -> IOHIDDeviceRef;
    pub fn IOHIDDeviceOpen(device: IOHIDDeviceRef, options: IOOptionBits) -> IOReturn;
    pub fn IOHIDDeviceClose(device: IOHIDDeviceRef, options: IOOptionBits) -> IOReturn;
    pub fn IOHIDDeviceGetService(device: IOHIDDeviceRef) -> io_service_t;
    pub fn IOHIDDeviceGetProperty(device: IOHIDDeviceRef, key: CFStringRef) -> CFTypeRef;
    pub fn IOHIDDeviceGetReport(
        device: IOHIDDeviceRef,
        report_type: IOHIDReportType,
        report_id: CFIndex,
        report: *mut u8,
        p_report_length: *mut CFIndex,
    ) -> IOReturn;
    pub fn IOHIDDeviceSetReport(
        device: IOHIDDeviceRef,
        report_type: IOHIDReportType,
        report_id: CFIndex,
        report: *const u8,
        report_length: CFIndex,
    ) -> IOReturn;
    pub fn IOHIDDeviceRegisterInputReportCallback(
        device: IOHIDDeviceRef,
        report: *mut u8,
        report_length: CFIndex,
        callback: Option<IOHIDReportCallback>,
        context: *mut c_void,
    );
    pub fn IOHIDDeviceRegisterRemovalCallback(
        device: IOHIDDeviceRef,
        callback: Option<IOHIDCallback>,
        context: *mut c_void,
    );
    pub fn IOHIDDeviceScheduleWithRunLoop(
        device: IOHIDDeviceRef,
        run_loop: CFRunLoopRef,
        run_loop_mode: CFRunLoopMode,
    );
    pub fn IOHIDDeviceUnscheduleFromRunLoop(
        device: IOHIDDeviceRef,
        run_loop: CFRunLoopRef,
        run_loop_mode: CFRunLoopMode,
    );

    pub fn IORegistryEntryGetRegistryEntryID(
        entry: io_registry_entry_t,
        entry_id: *mut u64,
    ) -> IOReturn;
    pub fn IORegistryEntryIDMatching(entry_id: u64) -> CFMutableDictionaryRef;
    pub fn IOServiceGetMatchingService(
        main_port: mach_port_t,
        matching: CFDictionaryRef,
    ) -> io_service_t;
    pub fn IOObjectRelease(object: io_object_t) -> IOReturn;
}

/// Owned CoreFoundation object released with `CFRelease` on drop.
pub(crate) struct CfRef(NonNull<c_void>);

impl CfRef {
    #[inline]
    pub(crate) unsafe fn from_owned(ptr: *const c_void) -> Option<Self> {
        NonNull::new(ptr.cast_mut()).map(Self)
    }

    #[inline]
    pub(crate) fn as_ptr(&self) -> *const c_void {
        self.0.as_ptr().cast_const()
    }

    #[inline]
    pub(crate) fn as_mut_ptr(&self) -> *mut c_void {
        self.0.as_ptr()
    }
}

impl Drop for CfRef {
    fn drop(&mut self) {
        unsafe { CFRelease(self.0.as_ptr().cast_const()) };
    }
}

pub(crate) fn cf_string(s: &str) -> Option<CfRef> {
    let raw = unsafe {
        CFStringCreateWithBytes(
            kCFAllocatorDefault,
            s.as_ptr(),
            s.len() as CFIndex,
            kCFStringEncodingUTF8,
            0,
        )
    };
    unsafe { CfRef::from_owned(raw) }
}

pub(crate) fn cf_number_i32(val: i32) -> Option<CfRef> {
    let raw = unsafe {
        CFNumberCreate(
            kCFAllocatorDefault,
            kCFNumberSInt32Type,
            (&val as *const i32).cast::<c_void>(),
        )
    };
    unsafe { CfRef::from_owned(raw) }
}

pub(crate) unsafe fn cf_to_string(val: CFTypeRef) -> Option<String> {
    if val.is_null() || unsafe { CFGetTypeID(val) != CFStringGetTypeID() } {
        return None;
    }
    let len = unsafe { CFStringGetLength(val) };
    if len <= 0 {
        return Some(String::new());
    }
    let cap = (len as usize).saturating_mul(4).saturating_add(1);
    let mut buf = vec![0u8; cap];
    let ok = unsafe {
        CFStringGetCString(
            val,
            buf.as_mut_ptr().cast::<c_char>(),
            cap as CFIndex,
            kCFStringEncodingUTF8,
        )
    };
    if ok == 0 {
        return None;
    }
    let cstr = unsafe { CStr::from_ptr(buf.as_ptr().cast::<c_char>()) };
    Some(cstr.to_string_lossy().into_owned())
}

pub(crate) unsafe fn cf_to_i64(val: CFTypeRef) -> Option<i64> {
    if val.is_null() || unsafe { CFGetTypeID(val) != CFNumberGetTypeID() } {
        return None;
    }
    let mut out: i64 = 0;
    let ok = unsafe {
        CFNumberGetValue(
            val,
            kCFNumberSInt64Type,
            (&mut out as *mut i64).cast::<c_void>(),
        )
    };
    (ok != 0).then_some(out)
}

pub(crate) unsafe fn cf_to_bytes(val: CFTypeRef) -> Option<Vec<u8>> {
    if val.is_null() || unsafe { CFGetTypeID(val) != CFDataGetTypeID() } {
        return None;
    }
    let len = unsafe { CFDataGetLength(val) };
    if len <= 0 {
        return Some(Vec::new());
    }
    let ptr = unsafe { CFDataGetBytePtr(val) };
    if ptr.is_null() {
        return None;
    }
    Some(unsafe { std::slice::from_raw_parts(ptr, len as usize) }.to_vec())
}

pub(crate) unsafe fn device_prop_string(dev: IOHIDDeviceRef, key: &str) -> Option<String> {
    let k = cf_string(key)?;
    let v = unsafe { IOHIDDeviceGetProperty(dev, k.as_ptr()) };
    unsafe { cf_to_string(v) }
}

pub(crate) unsafe fn device_prop_i64(dev: IOHIDDeviceRef, key: &str) -> Option<i64> {
    let k = cf_string(key)?;
    let v = unsafe { IOHIDDeviceGetProperty(dev, k.as_ptr()) };
    unsafe { cf_to_i64(v) }
}

pub(crate) unsafe fn device_prop_bytes(dev: IOHIDDeviceRef, key: &str) -> Option<Vec<u8>> {
    let k = cf_string(key)?;
    let v = unsafe { IOHIDDeviceGetProperty(dev, k.as_ptr()) };
    unsafe { cf_to_bytes(v) }
}

pub(crate) unsafe fn device_entry_id(dev: IOHIDDeviceRef) -> Option<u64> {
    let service = unsafe { IOHIDDeviceGetService(dev) };
    if service == 0 {
        return None;
    }
    let mut id: u64 = 0;
    let rc = unsafe { IORegistryEntryGetRegistryEntryID(service, &mut id) };
    (rc == kIOReturnSuccess && id != 0).then_some(id)
}

const IOKIT_PATH_PREFIX: &str = "iokit:0x";

pub(crate) fn format_entry_path(entry_id: u64) -> String {
    format!("{IOKIT_PATH_PREFIX}{entry_id:016x}")
}

pub(crate) fn parse_entry_path(path: &str) -> Option<u64> {
    let hex = path
        .strip_prefix(IOKIT_PATH_PREFIX)
        .or_else(|| path.strip_prefix("IOKIT:0X"))?;
    if hex.is_empty() || hex.len() > 16 {
        return None;
    }
    let id = u64::from_str_radix(hex, 16).ok()?;
    (id != 0).then_some(id)
}

/// Opens an `IOHIDDeviceRef` from its IORegistry entry ID (retained; caller releases).
pub(crate) fn create_hid_device_by_entry_id(entry_id: u64) -> Option<CfRef> {
    let matching = unsafe { IORegistryEntryIDMatching(entry_id) };
    if matching.is_null() {
        return None;
    }
    // `IOServiceGetMatchingService` consumes one reference to `matching`.
    let service = unsafe { IOServiceGetMatchingService(kIOMainPortDefault, matching.cast_const()) };
    if service == 0 {
        return None;
    }
    let dev = unsafe { IOHIDDeviceCreate(kCFAllocatorDefault, service) };
    unsafe { IOObjectRelease(service) };
    unsafe { CfRef::from_owned(dev.cast_const()) }
}

/// Builds a CoreFoundation array of matching dictionaries for DualSense and DualSense Edge.
pub(crate) fn dualsense_matching_array() -> Option<CfRef> {
    let k_vid = cf_string("VendorID")?;
    let k_pid = cf_string("ProductID")?;
    let v_vid = cf_number_i32(i32::from(SONY_VID))?;

    let mut dicts = Vec::with_capacity(2);
    for pid in [DUALSENSE_PID, DUALSENSE_EDGE_PID] {
        let dict_raw = unsafe {
            CFDictionaryCreateMutable(
                kCFAllocatorDefault,
                2,
                &kCFTypeDictionaryKeyCallBacks,
                &kCFTypeDictionaryValueCallBacks,
            )
        };
        let dict = unsafe { CfRef::from_owned(dict_raw.cast_const()) }?;
        let v_pid = cf_number_i32(i32::from(pid))?;
        unsafe {
            CFDictionarySetValue(dict.as_mut_ptr(), k_vid.as_ptr(), v_vid.as_ptr());
            CFDictionarySetValue(dict.as_mut_ptr(), k_pid.as_ptr(), v_pid.as_ptr());
        }
        dicts.push(dict);
    }

    let ptrs: Vec<*const c_void> = dicts.iter().map(CfRef::as_ptr).collect();
    let arr = unsafe {
        CFArrayCreate(
            kCFAllocatorDefault,
            ptrs.as_ptr(),
            ptrs.len() as CFIndex,
            &kCFTypeArrayCallBacks,
        )
    };
    unsafe { CfRef::from_owned(arr) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entry_path_round_trips_and_rejects_invalid() {
        let id = 0x0000_0001_0000_04a2u64;
        let path = format_entry_path(id);
        assert_eq!(path, "iokit:0x00000001000004a2");
        assert_eq!(parse_entry_path(&path), Some(id));
        assert_eq!(parse_entry_path("iokit:0x0"), None);
        assert_eq!(parse_entry_path("iokit:0x"), None);
        assert_eq!(parse_entry_path("/dev/hidraw0"), None);
    }
}
