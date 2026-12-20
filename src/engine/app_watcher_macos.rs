//! macOS foreground application watcher via AppKit (`NSWorkspace`).

use std::collections::HashMap;
use std::ffi::{CStr, c_char, c_void};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crossbeam_channel::{Receiver, Sender, bounded};
use parking_lot::Mutex;

const POLL_INTERVAL: Duration = Duration::from_millis(400);

#[link(name = "AppKit", kind = "framework")]
unsafe extern "C" {}

#[link(name = "objc")]
unsafe extern "C" {
    fn objc_getClass(name: *const c_char) -> *mut c_void;
    fn sel_registerName(name: *const c_char) -> *mut c_void;
    fn objc_msgSend();
    fn objc_autoreleasePoolPush() -> *mut c_void;
    fn objc_autoreleasePoolPop(pool: *mut c_void);
}

fn known_paths() -> &'static Mutex<HashMap<String, PathBuf>> {
    static PATHS: OnceLock<Mutex<HashMap<String, PathBuf>>> = OnceLock::new();
    PATHS.get_or_init(|| Mutex::new(HashMap::new()))
}

pub struct ForegroundAppWatcher {
    rx: Receiver<String>,
    _tx: Sender<String>,
    stop_tx: Option<Sender<()>>,
    worker: Option<JoinHandle<()>>,
}

impl ForegroundAppWatcher {
    pub fn start() -> Self {
        let (tx, rx) = bounded::<String>(16);
        let (stop_tx, stop_rx) = bounded::<()>(1);
        let tx_bg = tx.clone();
        let worker = thread::Builder::new()
            .name("ds-fg-watcher".to_owned())
            .spawn(move || {
                let mut last: Option<String> = None;
                loop {
                    if let Some(exe) = query_frontmost_exe() {
                        if last.as_deref() != Some(exe.as_str()) {
                            last = Some(exe.clone());
                            let _ = tx_bg.try_send(exe);
                        }
                    }
                    if stop_rx.recv_timeout(POLL_INTERVAL).is_ok() {
                        return;
                    }
                }
            })
            .ok();

        Self {
            rx,
            _tx: tx,
            stop_tx: Some(stop_tx),
            worker,
        }
    }

    #[inline]
    pub fn receiver(&self) -> &Receiver<String> {
        &self.rx
    }
}

impl Drop for ForegroundAppWatcher {
    fn drop(&mut self) {
        if let Some(tx) = self.stop_tx.take() {
            let _ = tx.send(());
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

unsafe fn nsstring_to_rust(ns_str: *mut c_void) -> Option<String> {
    if ns_str.is_null() {
        return None;
    }
    let sel = unsafe { sel_registerName(c"UTF8String".as_ptr()) };
    let msg: unsafe extern "C" fn(*mut c_void, *mut c_void) -> *const c_char =
        unsafe { std::mem::transmute(objc_msgSend as *const ()) };
    let ptr = unsafe { msg(ns_str, sel) };
    if ptr.is_null() {
        return None;
    }
    Some(unsafe { CStr::from_ptr(ptr) }.to_string_lossy().into_owned())
}

unsafe fn running_app_exe_and_title(app: *mut c_void) -> Option<(String, String, Option<PathBuf>)> {
    if app.is_null() {
        return None;
    }
    let msg_id: unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void =
        unsafe { std::mem::transmute(objc_msgSend as *const ()) };

    let sel_url = unsafe { sel_registerName(c"executableURL".as_ptr()) };
    let sel_path = unsafe { sel_registerName(c"path".as_ptr()) };
    let sel_name = unsafe { sel_registerName(c"localizedName".as_ptr()) };

    let url = unsafe { msg_id(app, sel_url) };
    let path_str = if !url.is_null() {
        unsafe { nsstring_to_rust(msg_id(url, sel_path)) }
    } else {
        None
    };
    let title = unsafe { nsstring_to_rust(msg_id(app, sel_name)) }.unwrap_or_default();

    let (exe, path_buf) = if let Some(p) = path_str {
        let pb = PathBuf::from(&p);
        let base = pb
            .file_name()
            .and_then(|n| n.to_str())
            .map(str::to_ascii_lowercase)
            .filter(|s| !s.is_empty());
        (base, Some(pb))
    } else {
        (None, None)
    };

    let exe = exe.or_else(|| {
        let trimmed = title.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_ascii_lowercase())
    })?;
    let display = if title.is_empty() { exe.clone() } else { title };
    Some((exe, display, path_buf))
}

fn query_frontmost_exe() -> Option<String> {
    unsafe {
        let pool = objc_autoreleasePoolPush();
        let res = (|| -> Option<String> {
            let ws_cls = objc_getClass(c"NSWorkspace".as_ptr());
            if ws_cls.is_null() {
                return None;
            }
            let msg_id: unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void =
                std::mem::transmute(objc_msgSend as *const ());
            let ws = msg_id(ws_cls, sel_registerName(c"sharedWorkspace".as_ptr()));
            if ws.is_null() {
                return None;
            }
            let app = msg_id(ws, sel_registerName(c"frontmostApplication".as_ptr()));
            let (exe, _title, path) = running_app_exe_and_title(app)?;
            if let Some(p) = path {
                known_paths().lock().insert(exe.clone(), p);
            }
            Some(exe)
        })();
        objc_autoreleasePoolPop(pool);
        res
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunningApp {
    pub exe: String,
    pub title: String,
}

pub fn running_apps() -> Vec<RunningApp> {
    unsafe {
        let pool = objc_autoreleasePoolPush();
        let mut out = Vec::new();
        let ws_cls = objc_getClass(c"NSWorkspace".as_ptr());
        if !ws_cls.is_null() {
            let msg_id: unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void =
                std::mem::transmute(objc_msgSend as *const ());
            let msg_usize: unsafe extern "C" fn(*mut c_void, *mut c_void) -> usize =
                std::mem::transmute(objc_msgSend as *const ());
            let msg_at: unsafe extern "C" fn(*mut c_void, *mut c_void, usize) -> *mut c_void =
                std::mem::transmute(objc_msgSend as *const ());
            let msg_policy: unsafe extern "C" fn(*mut c_void, *mut c_void) -> isize =
                std::mem::transmute(objc_msgSend as *const ());

            let ws = msg_id(ws_cls, sel_registerName(c"sharedWorkspace".as_ptr()));
            let apps = if !ws.is_null() {
                msg_id(ws, sel_registerName(c"runningApplications".as_ptr()))
            } else {
                std::ptr::null_mut()
            };
            if !apps.is_null() {
                let count = msg_usize(apps, sel_registerName(c"count".as_ptr()));
                let sel_at = sel_registerName(c"objectAtIndex:".as_ptr());
                let sel_policy = sel_registerName(c"activationPolicy".as_ptr());
                for i in 0..count {
                    let app = msg_at(apps, sel_at, i);
                    // NSApplicationActivationPolicyRegular == 0 (standard GUI apps)
                    if !app.is_null() && msg_policy(app, sel_policy) == 0 {
                        if let Some((exe, title, path)) = running_app_exe_and_title(app) {
                            if exe != "dsmaster" {
                                if let Some(p) = path {
                                    known_paths().lock().insert(exe.clone(), p);
                                }
                                if !out.iter().any(|a: &RunningApp| a.exe == exe) {
                                    out.push(RunningApp { exe, title });
                                }
                            }
                        }
                    }
                }
            }
        }
        objc_autoreleasePoolPop(pool);
        out.sort_by(|a, b| a.title.to_lowercase().cmp(&b.title.to_lowercase()));
        out
    }
}

pub fn remember_exe_path(path: &Path) -> Option<String> {
    let exe = path.file_name()?.to_str()?.to_ascii_lowercase();
    known_paths().lock().insert(exe.clone(), path.to_path_buf());
    Some(exe)
}

pub fn known_exe_path(exe: &str) -> Option<PathBuf> {
    known_paths().lock().get(&exe.to_ascii_lowercase()).cloned()
}

pub fn exe_icon(_path: &Path) -> Option<(u32, u32, Vec<u8>)> {
    None
}
