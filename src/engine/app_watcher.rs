use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, OnceLock};
use std::thread::{self, JoinHandle};

use crossbeam_channel::{Receiver, Sender, bounded};
use parking_lot::Mutex;
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC, GetDIBits,
    GetObjectW, HBITMAP, ReleaseDC,
};
use windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES;
use windows::Win32::UI::Shell::{SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGetFileInfoW};
use windows::Win32::System::Threading::{
    GetCurrentThreadId, OpenProcess, PROCESS_NAME_FORMAT, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW,
};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, EVENT_SYSTEM_FOREGROUND, EnumWindows, GW_OWNER, GWL_EXSTYLE, GetMessageW,
    GetWindow, GetWindowLongW, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible, MSG,
    PostThreadMessageW, TranslateMessage, WINEVENT_OUTOFCONTEXT, WM_QUIT, WS_EX_TOOLWINDOW,
    DestroyIcon, GetIconInfo, HICON, ICONINFO,
};
use windows::core::{BOOL, HSTRING, PWSTR};

static HOOK_SENDER: OnceLock<Sender<String>> = OnceLock::new();
/// Full paths of executables seen this session (focused or listed), by lowercase file name,
/// so linked games can show their icons.
static KNOWN_PATHS: LazyLock<Mutex<HashMap<String, PathBuf>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

pub struct ForegroundAppWatcher {
    rx: Receiver<String>,
    thread_id: u32,
    join_handle: Option<JoinHandle<()>>,
}

impl ForegroundAppWatcher {
    pub fn start() -> Self {
        let (tx, rx) = bounded::<String>(16);
        let _ = HOOK_SENDER.set(tx);

        let (ready_tx, ready_rx) = bounded::<u32>(1);
        let handle = thread::Builder::new()
            .name("ds-fg-watcher".to_owned())
            .spawn(move || {
                let tid = unsafe { GetCurrentThreadId() };
                let hook: HWINEVENTHOOK = unsafe {
                    SetWinEventHook(
                        EVENT_SYSTEM_FOREGROUND,
                        EVENT_SYSTEM_FOREGROUND,
                        None,
                        Some(win_event_proc),
                        0,
                        0,
                        WINEVENT_OUTOFCONTEXT,
                    )
                };
                let _ = ready_tx.send(tid);
                let mut msg = MSG::default();
                unsafe {
                    while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                    if !hook.is_invalid() {
                        let _ = UnhookWinEvent(hook);
                    }
                }
            })
            .ok();

        let thread_id = ready_rx.recv().unwrap_or(0);

        Self {
            rx,
            thread_id,
            join_handle: handle,
        }
    }

    #[inline]
    pub fn receiver(&self) -> &Receiver<String> {
        &self.rx
    }
}

impl Drop for ForegroundAppWatcher {
    fn drop(&mut self) {
        if self.thread_id != 0 {
            unsafe {
                let _ = PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0));
            }
        }
        if let Some(h) = self.join_handle.take() {
            let _ = h.join();
        }
    }
}

unsafe extern "system" fn win_event_proc(
    _hook: HWINEVENTHOOK,
    _event: u32,
    hwnd: HWND,
    _id_object: i32,
    _id_child: i32,
    _event_thread: u32,
    _event_time: u32,
) {
    if hwnd.is_invalid() {
        return;
    }
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    if let Some(exe) = exe_name(pid)
        && let Some(tx) = HOOK_SENDER.get()
    {
        let _ = tx.try_send(exe);
    }
}

/// Lowercase executable file name of a process (`apex.exe`).
fn exe_name(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    let proc_handle =
        unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let mut buf = [0u16; 512];
    let mut len = buf.len() as u32;
    let ok = unsafe {
        QueryFullProcessImageNameW(
            proc_handle,
            PROCESS_NAME_FORMAT(0),
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
    };
    unsafe {
        let _ = CloseHandle(proc_handle);
    }
    if ok.is_err() || len == 0 {
        return None;
    }
    let full = PathBuf::from(OsString::from_wide(&buf[..len as usize]));
    remember_exe_path(&full)
}

/// Records where an executable lives; returns its lowercase file name.
pub fn remember_exe_path(path: &Path) -> Option<String> {
    let exe = path.file_name()?.to_str()?.to_ascii_lowercase();
    KNOWN_PATHS.lock().insert(exe.clone(), path.to_path_buf());
    Some(exe)
}

/// Full path of an executable seen this session.
pub fn known_exe_path(exe: &str) -> Option<PathBuf> {
    KNOWN_PATHS.lock().get(exe).cloned()
}

/// The executable's 32×32 shell icon as `(width, height, top-down BGRA pixels)`.
pub fn exe_icon(path: &Path) -> Option<(u32, u32, Vec<u8>)> {
    let mut info = SHFILEINFOW::default();
    let found = unsafe {
        SHGetFileInfoW(
            &HSTRING::from(path.as_os_str()),
            FILE_FLAGS_AND_ATTRIBUTES(0),
            Some(&raw mut info),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON | SHGFI_LARGEICON,
        )
    };
    if found == 0 || info.hIcon.is_invalid() {
        return None;
    }
    let pixels = icon_bgra(info.hIcon);
    unsafe {
        let _ = DestroyIcon(info.hIcon);
    }
    pixels
}

fn icon_bgra(icon: HICON) -> Option<(u32, u32, Vec<u8>)> {
    let mut ii = ICONINFO::default();
    unsafe { GetIconInfo(icon, &raw mut ii) }.ok()?;
    let read = |bmp: HBITMAP, w: i32, h: i32| -> Option<Vec<u8>> {
        let mut bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h, // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut px = vec![0u8; (w * h * 4) as usize];
        let dc = unsafe { GetDC(None) };
        let lines = unsafe {
            GetDIBits(dc, bmp, 0, h as u32, Some(px.as_mut_ptr().cast()), &raw mut bmi, DIB_RGB_COLORS)
        };
        unsafe {
            ReleaseDC(None, dc);
        }
        (lines > 0).then_some(px)
    };
    let mut bm = BITMAP::default();
    let got = unsafe {
        GetObjectW(
            ii.hbmColor.into(),
            std::mem::size_of::<BITMAP>() as i32,
            Some((&raw mut bm).cast()),
        )
    };
    let (w, h) = (bm.bmWidth, bm.bmHeight);
    let out = (got != 0 && w > 0 && h > 0)
        .then(|| read(ii.hbmColor, w, h))
        .flatten()
        .map(|mut px| {
            // Icons without an alpha channel carry transparency in the AND mask.
            if px.chunks_exact(4).all(|p| p[3] == 0) {
                if let Some(mask) = read(ii.hbmMask, w, h) {
                    for (p, m) in px.chunks_exact_mut(4).zip(mask.chunks_exact(4)) {
                        p[3] = if m[0] == 0 { 255 } else { 0 };
                    }
                }
            }
            (w as u32, h as u32, px)
        });
    unsafe {
        let _ = DeleteObject(ii.hbmColor.into());
        let _ = DeleteObject(ii.hbmMask.into());
    }
    out
}

/// An app with a window on the desktop, for picking games to link to a profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunningApp {
    /// Lowercase executable file name.
    pub exe: String,
    /// Title of its main window.
    pub title: String,
}

/// Shell processes whose windows are never games.
const NOT_APPS: [&str; 5] = [
    "explorer.exe",
    "applicationframehost.exe",
    "textinputhost.exe",
    "shellexperiencehost.exe",
    "dsmaster.exe",
];

/// Apps with a visible, titled top-level window (the ones on the taskbar), one per
/// executable, sorted by title.
pub fn running_apps() -> Vec<RunningApp> {
    unsafe extern "system" fn collect(hwnd: HWND, out: LPARAM) -> BOOL {
        let out = unsafe { &mut *(out.0 as *mut Vec<RunningApp>) };
        unsafe {
            let owned = GetWindow(hwnd, GW_OWNER).is_ok_and(|o| !o.is_invalid());
            let tool = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 != 0;
            let mut cloaked = 0u32;
            let _ = DwmGetWindowAttribute(
                hwnd,
                DWMWA_CLOAKED,
                (&raw mut cloaked).cast(),
                std::mem::size_of::<u32>() as u32,
            );
            if !IsWindowVisible(hwnd).as_bool() || owned || tool || cloaked != 0 {
                return BOOL(1);
            }
            let mut buf = [0u16; 256];
            let n = GetWindowTextW(hwnd, &mut buf);
            if n <= 0 {
                return BOOL(1);
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if let Some(exe) = exe_name(pid)
                && !NOT_APPS.contains(&exe.as_str())
                && !out.iter().any(|a| a.exe == exe)
            {
                out.push(RunningApp {
                    exe,
                    title: String::from_utf16_lossy(&buf[..n as usize]),
                });
            }
        }
        BOOL(1)
    }
    let mut apps: Vec<RunningApp> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(collect), LPARAM((&raw mut apps) as isize));
    }
    apps.sort_by_key(|a| a.title.to_lowercase());
    apps
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_an_exe_icon_with_alpha() {
        let windir = std::env::var_os("WINDIR").expect("WINDIR");
        let (w, h, px) = exe_icon(&Path::new(&windir).join("explorer.exe")).expect("icon");
        assert!(w >= 16 && h >= 16);
        assert_eq!(px.len(), (w * h * 4) as usize);
        let opaque = px.chunks_exact(4).filter(|p| p[3] > 0).count();
        // Some of the icon is drawn and some of it is transparent.
        assert!(opaque > 0 && opaque < (w * h) as usize, "{opaque}");
    }

    #[test]
    fn running_apps_are_named_and_deduplicated() {
        let apps = running_apps();
        for a in &apps {
            // Image names need not end in .exe (CI runners have some that don't).
            assert!(!a.exe.is_empty() && a.exe == a.exe.to_ascii_lowercase());
            assert!(!a.title.is_empty());
            assert!(known_exe_path(&a.exe).is_some());
        }
        let unique: std::collections::HashSet<_> = apps.iter().map(|a| &a.exe).collect();
        assert_eq!(unique.len(), apps.len());
    }
}
