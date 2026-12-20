//! macOS menu bar status item (`NSStatusItem`), notifications, Dock icon and single-instance guard.

#![allow(non_camel_case_types, non_upper_case_globals)]

use std::ffi::{CString, c_char, c_void};
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crossbeam_channel::Sender;
use parking_lot::Mutex;
use tracing::{debug, warn};

use super::{TrayAction, TrayState, render_battery_icon_rgba};
use crate::emu::EmulationMode;

const APP_ICON_SVG: &str = include_str!("../../assets/icon.svg");
const LOCK_FILE_NAME: &str = "dsmaster.lock";
const SOCKET_FILE_NAME: &str = "dsmaster.sock";
const SHOW_REQUEST: &str = "show";

const TAG_TOGGLE_VISIBILITY: isize = 1;
const TAG_EMU_NONE: isize = 10;
const TAG_EMU_X360: isize = 11;
const TAG_EMU_DS4: isize = 12;
const TAG_EMU_DS: isize = 13;
const TAG_QUIT: isize = 99;

#[repr(C)]
#[derive(Clone, Copy)]
struct NSSize {
    width: f64,
    height: f64,
}

#[link(name = "AppKit", kind = "framework")]
unsafe extern "C" {}

#[link(name = "objc")]
unsafe extern "C" {
    fn objc_getClass(name: *const c_char) -> *mut c_void;
    fn sel_registerName(name: *const c_char) -> *mut c_void;
    fn objc_msgSend();
    fn objc_allocateClassPair(
        superclass: *mut c_void,
        name: *const c_char,
        extra_bytes: usize,
    ) -> *mut c_void;
    fn class_addMethod(
        cls: *mut c_void,
        name: *mut c_void,
        imp: *const c_void,
        types: *const c_char,
    ) -> i8;
    fn objc_registerClassPair(cls: *mut c_void);
    fn objc_autoreleasePoolPush() -> *mut c_void;
    fn objc_autoreleasePoolPop(pool: *mut c_void);
}

#[link(name = "System")]
unsafe extern "C" {
    static _dispatch_main_q: c_void;
    fn dispatch_async_f(
        queue: *const c_void,
        context: *mut c_void,
        work: unsafe extern "C" fn(*mut c_void),
    );
}

unsafe fn is_main_thread() -> bool {
    let cls = unsafe { objc_getClass(c"NSThread".as_ptr()) };
    if cls.is_null() {
        return false;
    }
    let msg: unsafe extern "C" fn(*mut c_void, *mut c_void) -> i8 =
        unsafe { std::mem::transmute(objc_msgSend as *const ()) };
    unsafe { msg(cls, sel_registerName(c"isMainThread".as_ptr())) != 0 }
}

fn run_on_main_thread<F: FnOnce() + Send + 'static>(f: F) {
    if unsafe { is_main_thread() } {
        f();
        return;
    }
    unsafe extern "C" fn trampoline<F: FnOnce()>(ctx: *mut c_void) {
        let boxed = unsafe { Box::from_raw(ctx.cast::<F>()) };
        boxed();
    }
    let ptr = Box::into_raw(Box::new(f)).cast::<c_void>();
    unsafe {
        dispatch_async_f(&_dispatch_main_q, ptr, trampoline::<F>);
    }
}

unsafe fn ns_string(s: &str) -> *mut c_void {
    let Ok(cstr) = CString::new(s) else {
        return ptr::null_mut();
    };
    let cls = unsafe { objc_getClass(c"NSString".as_ptr()) };
    let msg: unsafe extern "C" fn(*mut c_void, *mut c_void, *const c_char) -> *mut c_void =
        unsafe { std::mem::transmute(objc_msgSend as *const ()) };
    unsafe { msg(cls, sel_registerName(c"stringWithUTF8String:".as_ptr()), cstr.as_ptr()) }
}

pub(crate) fn render_app_icon_rgba(size: u32) -> Option<Vec<u8>> {
    let tree = resvg::usvg::Tree::from_str(APP_ICON_SVG, &resvg::usvg::Options::default()).ok()?;
    let mut pixmap = tiny_skia::Pixmap::new(size, size)?;
    let ts = tree.size();
    let scale = (size as f32 / ts.width().max(1.0)).min(size as f32 / ts.height().max(1.0));
    let tx = (size as f32 - ts.width() * scale) * 0.5;
    let ty = (size as f32 - ts.height() * scale) * 0.5;
    let tf = tiny_skia::Transform::from_scale(scale, scale).post_translate(tx, ty);
    resvg::render(&tree, tf, &mut pixmap.as_mut());
    Some(
        pixmap
            .pixels()
            .iter()
            .flat_map(|px| {
                let c = px.demultiply();
                [c.red(), c.green(), c.blue(), c.alpha()]
            })
            .collect(),
    )
}

/// Premultiplies straight RGBA8 pixels for `NSBitmapImageRep` (which expects premultiplied alpha
/// when created without `NSBitmapFormatAlphaNonpremultiplied`).
fn premultiply_rgba(rgba: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(rgba.len());
    for px in rgba.chunks_exact(4) {
        let a = u16::from(px[3]);
        out.push(((u16::from(px[0]) * a + 127) / 255) as u8);
        out.push(((u16::from(px[1]) * a + 127) / 255) as u8);
        out.push(((u16::from(px[2]) * a + 127) / 255) as u8);
        out.push(px[3]);
    }
    out
}

/// Creates an autoreleased `NSImage` from straight RGBA8 pixels with the given point size.
unsafe fn ns_image_from_rgba(rgba: &[u8], w: usize, h: usize, pt_w: f64, pt_h: f64) -> *mut c_void {
    let rep_cls = unsafe { objc_getClass(c"NSBitmapImageRep".as_ptr()) };
    let img_cls = unsafe { objc_getClass(c"NSImage".as_ptr()) };
    if rep_cls.is_null() || img_cls.is_null() {
        return ptr::null_mut();
    }
    let msg_id: unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void =
        unsafe { std::mem::transmute(objc_msgSend as *const ()) };
    let rep_alloc = unsafe { msg_id(rep_cls, sel_registerName(c"alloc".as_ptr())) };
    if rep_alloc.is_null() {
        return ptr::null_mut();
    }

    let sel_init_rep = unsafe {
        sel_registerName(
            c"initWithBitmapDataPlanes:pixelsWide:pixelsHigh:bitsPerSample:samplesPerPixel:hasAlpha:isPlanar:colorSpaceName:bytesPerRow:bitsPerPixel:"
                .as_ptr(),
        )
    };
    let msg_init_rep: unsafe extern "C" fn(
        *mut c_void,
        *mut c_void,
        *mut *mut u8,
        isize,
        isize,
        isize,
        isize,
        i8,
        i8,
        *mut c_void,
        isize,
        isize,
    ) -> *mut c_void = unsafe { std::mem::transmute(objc_msgSend as *const ()) };

    let cs_name = unsafe { ns_string("NSCalibratedRGBColorSpace") };
    let rep = unsafe {
        msg_init_rep(
            rep_alloc,
            sel_init_rep,
            ptr::null_mut(),
            w as isize,
            h as isize,
            8,
            4,
            1,
            0,
            cs_name,
            (w * 4) as isize,
            32,
        )
    };
    if rep.is_null() {
        return ptr::null_mut();
    }

    let msg_ptr: unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut u8 =
        unsafe { std::mem::transmute(objc_msgSend as *const ()) };
    let dst = unsafe { msg_ptr(rep, sel_registerName(c"bitmapData".as_ptr())) };
    if !dst.is_null() {
        let premul = premultiply_rgba(rgba);
        let copy_len = premul.len().min(w * h * 4);
        unsafe { ptr::copy_nonoverlapping(premul.as_ptr(), dst, copy_len) };
    }

    let img_alloc = unsafe { msg_id(img_cls, sel_registerName(c"alloc".as_ptr())) };
    let msg_init_img: unsafe extern "C" fn(*mut c_void, *mut c_void, NSSize) -> *mut c_void =
        unsafe { std::mem::transmute(objc_msgSend as *const ()) };
    let img = unsafe {
        msg_init_img(
            img_alloc,
            sel_registerName(c"initWithSize:".as_ptr()),
            NSSize {
                width: pt_w,
                height: pt_h,
            },
        )
    };
    if !img.is_null() {
        let msg_add: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) =
            unsafe { std::mem::transmute(objc_msgSend as *const ()) };
        unsafe { msg_add(img, sel_registerName(c"addRepresentation:".as_ptr()), rep) };
        let _ = unsafe { msg_id(img, sel_registerName(c"autorelease".as_ptr())) };
    }
    let msg_void: unsafe extern "C" fn(*mut c_void, *mut c_void) =
        unsafe { std::mem::transmute(objc_msgSend as *const ()) };
    unsafe { msg_void(rep, sel_registerName(c"release".as_ptr())) };
    img
}

// ---------------------------------------------------------------------------
// App identity / Dock icon
// ---------------------------------------------------------------------------

pub fn init_app_user_model_id() {}

pub fn apply_window_icon(_raw_hwnd: isize) {
    let Some(rgba) = render_app_icon_rgba(256) else {
        return;
    };
    run_on_main_thread(move || unsafe {
        let pool = objc_autoreleasePoolPush();
        let app_cls = objc_getClass(c"NSApplication".as_ptr());
        if !app_cls.is_null() {
            let msg_id: unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void =
                std::mem::transmute(objc_msgSend as *const ());
            let app = msg_id(app_cls, sel_registerName(c"sharedApplication".as_ptr()));
            if !app.is_null() {
                let img = ns_image_from_rgba(&rgba, 256, 256, 256.0, 256.0);
                if !img.is_null() {
                    let msg_set: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) =
                        std::mem::transmute(objc_msgSend as *const ());
                    msg_set(
                        app,
                        sel_registerName(c"setApplicationIconImage:".as_ptr()),
                        img,
                    );
                }
            }
        }
        objc_autoreleasePoolPop(pool);
    });
}

// ---------------------------------------------------------------------------
// Action delivery & single-instance guard
// ---------------------------------------------------------------------------

struct ActionSink {
    tx: Option<Sender<TrayAction>>,
    pending_show: bool,
}

static ACTION_SINK: Mutex<ActionSink> = Mutex::new(ActionSink {
    tx: None,
    pending_show: false,
});

fn deliver_action(action: TrayAction) {
    let mut sink = ACTION_SINK.lock();
    if let Some(tx) = sink.tx.as_ref() {
        let _ = tx.try_send(action);
    } else if action == TrayAction::ShowWindow {
        sink.pending_show = true;
    }
}

pub fn request_quit() -> bool {
    let sink = ACTION_SINK.lock();
    if let Some(tx) = sink.tx.as_ref() {
        tx.try_send(TrayAction::Quit).is_ok()
    } else {
        false
    }
}

pub fn tray_host_available() -> bool {
    true
}

fn runtime_dir() -> PathBuf {
    let uid = unsafe { libc::getuid() };
    std::env::temp_dir().join(format!("dsmaster-{uid}"))
}

pub struct SingleInstanceGuard {
    _lock_file: File,
    sock_path: PathBuf,
    stop: Arc<AtomicBool>,
    listener_thread: Option<JoinHandle<()>>,
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = UnixStream::connect(&self.sock_path);
        if let Some(t) = self.listener_thread.take() {
            let _ = t.join();
        }
        let _ = std::fs::remove_file(&self.sock_path);
    }
}

pub fn acquire_single_instance() -> Option<SingleInstanceGuard> {
    let dir = runtime_dir();
    if let Err(e) = std::fs::create_dir_all(&dir) {
        warn!(error = %e, "Cannot create runtime dir; skipping single-instance lock");
        return None;
    }
    let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    let lock_path = dir.join(LOCK_FILE_NAME);
    let sock_path = dir.join(SOCKET_FILE_NAME);

    let lock_file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(&lock_path)
        .ok()?;

    let rc = unsafe { libc::flock(lock_file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc != 0 {
        if let Ok(mut stream) = UnixStream::connect(&sock_path) {
            let _ = stream.set_write_timeout(Some(Duration::from_secs(1)));
            let _ = writeln!(stream, "{SHOW_REQUEST}");
        }
        return None;
    }

    let _ = std::fs::remove_file(&sock_path);
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop);
    let sock_bg = sock_path.clone();
    let listener_thread = UnixListener::bind(&sock_path).ok().and_then(|listener| {
        thread::Builder::new()
            .name("ds-instance".to_owned())
            .spawn(move || {
                for conn in listener.incoming() {
                    if stop_bg.load(Ordering::Acquire) {
                        break;
                    }
                    let Ok(stream) = conn else { continue };
                    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
                    let mut line = String::new();
                    if BufReader::new(stream).read_line(&mut line).is_ok()
                        && line.trim() == SHOW_REQUEST
                    {
                        deliver_action(TrayAction::ShowWindow);
                    }
                }
                let _ = std::fs::remove_file(&sock_bg);
            })
            .ok()
    });

    Some(SingleInstanceGuard {
        _lock_file: lock_file,
        sock_path,
        stop,
        listener_thread,
    })
}

// ---------------------------------------------------------------------------
// NSStatusItem menu bar tray
// ---------------------------------------------------------------------------

unsafe extern "C" fn on_menu_item(_this: *mut c_void, _sel: *mut c_void, sender: *mut c_void) {
    if sender.is_null() {
        return;
    }
    let msg_tag: unsafe extern "C" fn(*mut c_void, *mut c_void) -> isize =
        unsafe { std::mem::transmute(objc_msgSend as *const ()) };
    let tag = unsafe { msg_tag(sender, sel_registerName(c"tag".as_ptr())) };
    let action = match tag {
        TAG_TOGGLE_VISIBILITY => TrayAction::ToggleVisibility,
        TAG_EMU_NONE => TrayAction::SetEmulation(EmulationMode::None),
        TAG_EMU_X360 => TrayAction::SetEmulation(EmulationMode::Xbox360),
        TAG_EMU_DS4 => TrayAction::SetEmulation(EmulationMode::DualShock4),
        TAG_EMU_DS => TrayAction::SetEmulation(EmulationMode::DualSense),
        TAG_QUIT => TrayAction::Quit,
        _ => return,
    };
    deliver_action(action);
}

fn tray_target_instance() -> *mut c_void {
    static TARGET: OnceLock<usize> = OnceLock::new();
    *TARGET.get_or_init(|| unsafe {
        let mut cls = objc_getClass(c"DSMasterTrayTarget".as_ptr());
        if cls.is_null() {
            let super_cls = objc_getClass(c"NSObject".as_ptr());
            cls = objc_allocateClassPair(super_cls, c"DSMasterTrayTarget".as_ptr(), 0);
            if !cls.is_null() {
                class_addMethod(
                    cls,
                    sel_registerName(c"onMenuItem:".as_ptr()),
                    on_menu_item as *const c_void,
                    c"v@:@".as_ptr(),
                );
                objc_registerClassPair(cls);
            }
        }
        if cls.is_null() {
            return 0;
        }
        let msg_id: unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void =
            std::mem::transmute(objc_msgSend as *const ());
        let obj = msg_id(cls, sel_registerName(c"new".as_ptr()));
        obj as usize
    }) as *mut c_void
}

unsafe fn build_menu(state: &TrayState) -> *mut c_void {
    let menu_cls = unsafe { objc_getClass(c"NSMenu".as_ptr()) };
    let item_cls = unsafe { objc_getClass(c"NSMenuItem".as_ptr()) };
    let msg_id: unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void =
        unsafe { std::mem::transmute(objc_msgSend as *const ()) };
    let msg_add: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) =
        unsafe { std::mem::transmute(objc_msgSend as *const ()) };
    let msg_init_item: unsafe extern "C" fn(
        *mut c_void,
        *mut c_void,
        *mut c_void,
        *mut c_void,
        *mut c_void,
    ) -> *mut c_void = unsafe { std::mem::transmute(objc_msgSend as *const ()) };
    let msg_set_tag: unsafe extern "C" fn(*mut c_void, *mut c_void, isize) =
        unsafe { std::mem::transmute(objc_msgSend as *const ()) };
    let msg_set_state: unsafe extern "C" fn(*mut c_void, *mut c_void, isize) =
        unsafe { std::mem::transmute(objc_msgSend as *const ()) };

    let menu = unsafe {
        let m = msg_id(menu_cls, sel_registerName(c"new".as_ptr()));
        msg_id(m, sel_registerName(c"autorelease".as_ptr()))
    };
    let target = tray_target_instance();
    let sel_action = unsafe { sel_registerName(c"onMenuItem:".as_ptr()) };
    let sel_add = unsafe { sel_registerName(c"addItem:".as_ptr()) };
    let sel_init = unsafe { sel_registerName(c"initWithTitle:action:keyEquivalent:".as_ptr()) };
    let sel_set_target = unsafe { sel_registerName(c"setTarget:".as_ptr()) };
    let sel_set_tag = unsafe { sel_registerName(c"setTag:".as_ptr()) };
    let sel_set_state = unsafe { sel_registerName(c"setState:".as_ptr()) };
    let empty_key = unsafe { ns_string("") };

    let add_entry = |title: &str, tag: isize, checked: bool| unsafe {
        let alloc = msg_id(item_cls, sel_registerName(c"alloc".as_ptr()));
        let item = msg_init_item(alloc, sel_init, ns_string(title), sel_action, empty_key);
        let item = msg_id(item, sel_registerName(c"autorelease".as_ptr()));
        msg_add(item, sel_set_target, target);
        msg_set_tag(item, sel_set_tag, tag);
        if checked {
            msg_set_state(item, sel_set_state, 1);
        }
        msg_add(menu, sel_add, item);
    };
    let add_sep = || unsafe {
        let sep = msg_id(item_cls, sel_registerName(c"separatorItem".as_ptr()));
        msg_add(menu, sel_add, sep);
    };

    let show_label = if state.window_visible {
        "Hide DSMaster"
    } else {
        "Show DSMaster"
    };
    add_entry(show_label, TAG_TOGGLE_VISIBILITY, false);
    add_sep();
    add_entry(
        "Mode: Passthrough",
        TAG_EMU_NONE,
        state.emulation == EmulationMode::None,
    );
    add_entry(
        "Mode: Xbox 360",
        TAG_EMU_X360,
        state.emulation == EmulationMode::Xbox360,
    );
    add_entry(
        "Mode: DualShock 4",
        TAG_EMU_DS4,
        state.emulation == EmulationMode::DualShock4,
    );
    add_entry(
        "Mode: DualSense",
        TAG_EMU_DS,
        state.emulation == EmulationMode::DualSense,
    );
    add_sep();
    add_entry("Quit DSMaster", TAG_QUIT, false);
    menu
}

struct StatusItems {
    main_item: usize,
    battery_item: usize,
}

unsafe fn create_status_item() -> usize {
    let bar_cls = unsafe { objc_getClass(c"NSStatusBar".as_ptr()) };
    if bar_cls.is_null() {
        return 0;
    }
    let msg_id: unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void =
        unsafe { std::mem::transmute(objc_msgSend as *const ()) };
    let msg_item: unsafe extern "C" fn(*mut c_void, *mut c_void, f64) -> *mut c_void =
        unsafe { std::mem::transmute(objc_msgSend as *const ()) };
    let bar = unsafe { msg_id(bar_cls, sel_registerName(c"systemStatusBar".as_ptr())) };
    if bar.is_null() {
        return 0;
    }
    // NSVariableStatusItemLength == -1.0
    let item = unsafe { msg_item(bar, sel_registerName(c"statusItemWithLength:".as_ptr()), -1.0) };
    if !item.is_null() {
        let _ = unsafe { msg_id(item, sel_registerName(c"retain".as_ptr())) };
    }
    item as usize
}

unsafe fn remove_status_item(item_ptr: usize) {
    if item_ptr == 0 {
        return;
    }
    let item = item_ptr as *mut c_void;
    let bar_cls = unsafe { objc_getClass(c"NSStatusBar".as_ptr()) };
    let msg_id: unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void =
        unsafe { std::mem::transmute(objc_msgSend as *const ()) };
    let msg_remove: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) =
        unsafe { std::mem::transmute(objc_msgSend as *const ()) };
    let msg_void: unsafe extern "C" fn(*mut c_void, *mut c_void) =
        unsafe { std::mem::transmute(objc_msgSend as *const ()) };
    if !bar_cls.is_null() {
        let bar = unsafe { msg_id(bar_cls, sel_registerName(c"systemStatusBar".as_ptr())) };
        if !bar.is_null() {
            unsafe { msg_remove(bar, sel_registerName(c"removeStatusItem:".as_ptr()), item) };
        }
    }
    unsafe { msg_void(item, sel_registerName(c"release".as_ptr())) };
}

unsafe fn apply_status_item(
    item_ptr: usize,
    rgba: &[u8],
    w: usize,
    h: usize,
    tooltip: &str,
    menu: *mut c_void,
) {
    if item_ptr == 0 {
        return;
    }
    let item = item_ptr as *mut c_void;
    let msg_id: unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void =
        unsafe { std::mem::transmute(objc_msgSend as *const ()) };
    let msg_set: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) =
        unsafe { std::mem::transmute(objc_msgSend as *const ()) };

    let button = unsafe { msg_id(item, sel_registerName(c"button".as_ptr())) };
    if !button.is_null() {
        let img = unsafe { ns_image_from_rgba(rgba, w, h, 18.0, 18.0) };
        if !img.is_null() {
            unsafe { msg_set(button, sel_registerName(c"setImage:".as_ptr()), img) };
        }
        unsafe {
            msg_set(
                button,
                sel_registerName(c"setToolTip:".as_ptr()),
                ns_string(tooltip),
            );
        }
    }
    unsafe { msg_set(item, sel_registerName(c"setMenu:".as_ptr()), menu) };
}

pub struct SystemTray {
    items: Arc<Mutex<StatusItems>>,
}

impl SystemTray {
    pub fn start(tx: Sender<TrayAction>, initial_state: TrayState) -> Option<Self> {
        {
            let mut sink = ACTION_SINK.lock();
            if sink.pending_show {
                sink.pending_show = false;
                let _ = tx.try_send(TrayAction::ShowWindow);
            }
            sink.tx = Some(tx);
        }

        let items = Arc::new(Mutex::new(StatusItems {
            main_item: 0,
            battery_item: 0,
        }));
        let tray = Self { items };
        tray.update_state(initial_state);
        Some(tray)
    }

    pub fn update_state(&self, next: TrayState) {
        let items = Arc::clone(&self.items);
        run_on_main_thread(move || unsafe {
            let pool = objc_autoreleasePoolPush();
            let mut guard = items.lock();
            if guard.main_item == 0 {
                guard.main_item = create_status_item();
            }
            let tooltip = next.tooltip();
            let menu = build_menu(&next);

            let (mw, mh, mrgba) = if !next.separate_battery_icon && next.connected_count > 0 {
                render_battery_icon_rgba(36, 36, next.battery_percent, next.battery_charging)
            } else if let Some(rgba) = render_app_icon_rgba(36) {
                (36, 36, rgba)
            } else {
                render_battery_icon_rgba(36, 36, None, false)
            };
            apply_status_item(guard.main_item, &mrgba, mw, mh, &tooltip, menu);

            let want_battery_item = next.separate_battery_icon && next.connected_count > 0;
            if want_battery_item {
                if guard.battery_item == 0 {
                    guard.battery_item = create_status_item();
                }
                let (bw, bh, brgba) =
                    render_battery_icon_rgba(36, 36, next.battery_percent, next.battery_charging);
                let bmenu = build_menu(&next);
                apply_status_item(guard.battery_item, &brgba, bw, bh, &tooltip, bmenu);
            } else if guard.battery_item != 0 {
                remove_status_item(guard.battery_item);
                guard.battery_item = 0;
            }
            objc_autoreleasePoolPop(pool);
        });
    }

    pub fn show_notification(
        &self,
        title: impl Into<String>,
        body: impl Into<String>,
        _critical: bool,
    ) {
        let title = escape_applescript(&title.into());
        let body = escape_applescript(&body.into());
        let script = format!("display notification \"{body}\" with title \"{title}\"");
        let _ = thread::Builder::new()
            .name("ds-notify".to_owned())
            .spawn(move || {
                let res = std::process::Command::new("/usr/bin/osascript")
                    .args(["-e", &script])
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status();
                if let Err(err) = res {
                    debug!(error = %err, "osascript notification failed");
                }
            });
    }
}

impl Drop for SystemTray {
    fn drop(&mut self) {
        ACTION_SINK.lock().tx = None;
        let items = Arc::clone(&self.items);
        run_on_main_thread(move || unsafe {
            let pool = objc_autoreleasePoolPush();
            let mut guard = items.lock();
            remove_status_item(guard.main_item);
            guard.main_item = 0;
            remove_status_item(guard.battery_item);
            guard.battery_item = 0;
            objc_autoreleasePoolPop(pool);
        });
    }
}

fn escape_applescript(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' | '\r' => out.push(' '),
            _ => out.push(ch),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn applescript_escaping_neutralizes_quotes_and_backslashes() {
        assert_eq!(escape_applescript("DualSense \"Edge\"\\1\nok"), "DualSense \\\"Edge\\\"\\\\1 ok");
    }

    #[test]
    fn premultiply_rgba_scales_rgb_by_alpha() {
        let src = [255, 128, 64, 0, 200, 100, 50, 255, 255, 0, 128, 128];
        assert_eq!(
            premultiply_rgba(&src),
            vec![0, 0, 0, 0, 200, 100, 50, 255, 128, 0, 64, 128]
        );
    }
}
