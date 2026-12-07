//! Windows presentation of the toast banner: per-pixel-alpha layered popup window and
//! `PlaySoundW` chime playback.

use std::sync::atomic::{AtomicIsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use parking_lot::Mutex;

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
    CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, ReleaseDC,
    SelectObject,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
    GetSystemMetrics, MSG, PM_REMOVE, PeekMessageW, PostMessageW, PostQuitMessage, RegisterClassW,
    SM_CXSCREEN, SPI_GETWORKAREA, SW_SHOWNOACTIVATE, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
    ShowWindow, SystemParametersInfoW, TranslateMessage, ULW_ALPHA, UpdateLayeredWindow, WM_CLOSE,
    WM_DESTROY, WM_LBUTTONUP, WM_RBUTTONUP, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::PCWSTR;

use super::*;

const TOAST_CLASS_NAME: &str = "DSMasterToastPopup";

const SND_ASYNC: u32 = 0x0001;
const SND_NODEFAULT: u32 = 0x0002;
const SND_MEMORY: u32 = 0x0004;

static ACTIVE_TOAST_HWND: AtomicIsize = AtomicIsize::new(0);
/// Holds the most recently scaled WAV buffer alive while `PlaySoundW(SND_MEMORY | SND_ASYNC)`
/// reads from it asynchronously. Always stop playback before mutating this buffer.
static SCALED_WAV_BUF: Mutex<Vec<u8>> = Mutex::new(Vec::new());

#[link(name = "winmm")]
unsafe extern "system" {
    fn PlaySoundW(psz_sound: *const u8, hmod: isize, fdw_sound: u32) -> i32;
}

/// Plays the embedded notification chime asynchronously at `volume_percent` (0..=100).
pub fn play_notify_sound(volume_percent: u8) {
    let vol = volume_percent.min(100);
    if vol == 0 {
        return;
    }

    let mut buf = SCALED_WAV_BUF.lock();
    if vol == 100 {
        unsafe {
            let _ = PlaySoundW(
                NOTIFY_WAV_BYTES.as_ptr(),
                0,
                SND_MEMORY | SND_ASYNC | SND_NODEFAULT,
            );
        }
        return;
    }

    unsafe {
        // Stop any in-flight async playback before replacing the shared memory buffer.
        let _ = PlaySoundW(std::ptr::null(), 0, 0);
    }
    *buf = scale_wav_pcm16(NOTIFY_WAV_BYTES, vol);
    unsafe {
        let _ = PlaySoundW(
            buf.as_ptr(),
            0,
            SND_MEMORY | SND_ASYNC | SND_NODEFAULT,
        );
    }
}

fn primary_work_area() -> RECT {
    let mut rc = RECT::default();
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some(&mut rc as *mut RECT as *mut core::ffi::c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    if ok.is_ok() && rc.right > rc.left && rc.bottom > rc.top {
        rc
    } else {
        let w = unsafe { GetSystemMetrics(SM_CXSCREEN) }.max(1920);
        RECT {
            left: 0,
            top: 0,
            right: w,
            bottom: 1080,
        }
    }
}

unsafe extern "system" fn toast_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_LBUTTONUP | WM_RBUTTONUP | WM_CLOSE => {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn run_layered_toast(payload: ToastPayload) {
    let scale = 1.25f32 * (payload.scale_percent.clamp(50, 200) as f32 / 100.0);
    let Some(pixmap) = render_toast_pixmap(&payload, scale) else {
        return;
    };
    let width = pixmap.width() as i32;
    let height = pixmap.height() as i32;

    let hmod = unsafe { GetModuleHandleW(PCWSTR::null()) }.unwrap_or_default();
    let class_name = to_wide_null(TOAST_CLASS_NAME);
    let wc = WNDCLASSW {
        lpfnWndProc: Some(toast_wnd_proc),
        hInstance: hmod.into(),
        lpszClassName: PCWSTR(class_name.as_ptr()),
        ..Default::default()
    };
    unsafe {
        let _ = RegisterClassW(&wc);
    }

    let work = primary_work_area();
    let rest_x = work.right - width - (MARGIN_RIGHT_LOGICAL * scale).round() as i32;
    let rest_y = work.top + (MARGIN_TOP_LOGICAL * scale).round() as i32;
    let slide_px = SLIDE_DISTANCE_LOGICAL * scale;

    let Ok(hwnd) = (unsafe {
        CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            PCWSTR(class_name.as_ptr()),
            PCWSTR::null(),
            WS_POPUP,
            rest_x + slide_px.round() as i32,
            rest_y,
            width,
            height,
            None,
            None,
            Some(hmod.into()),
            None,
        )
    }) else {
        return;
    };

    let prev = ACTIVE_TOAST_HWND.swap(hwnd.0 as isize, Ordering::AcqRel);
    if prev != 0 {
        let prev_hwnd = HWND(prev as *mut core::ffi::c_void);
        unsafe {
            let _ = PostMessageW(Some(prev_hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }

    // Create a 32-bit top-down premultiplied BGRA DIB section from the tiny-skia pixmap.
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height, // top-down
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let screen_dc = unsafe { GetDC(None) };
    let mem_dc = unsafe { CreateCompatibleDC(Some(screen_dc)) };
    let mut bits_ptr: *mut core::ffi::c_void = std::ptr::null_mut();
    let Ok(hbmp) = (unsafe {
        CreateDIBSection(
            Some(screen_dc),
            &bmi,
            DIB_RGB_COLORS,
            &mut bits_ptr,
            None,
            0,
        )
    }) else {
        unsafe {
            let _ = DeleteDC(mem_dc);
            let _ = ReleaseDC(None, screen_dc);
            let _ = DestroyWindow(hwnd);
        }
        return;
    };

    if !bits_ptr.is_null() {
        let src = pixmap.data(); // premultiplied RGBA
        let dst = unsafe { std::slice::from_raw_parts_mut(bits_ptr as *mut u8, src.len()) };
        for (s, d) in src.chunks_exact(4).zip(dst.chunks_exact_mut(4)) {
            d[0] = s[2]; // B
            d[1] = s[1]; // G
            d[2] = s[0]; // R
            d[3] = s[3]; // A
        }
    }

    let old_obj = unsafe { SelectObject(mem_dc, hbmp.into()) };
    let src_pt = POINT { x: 0, y: 0 };
    let win_size = SIZE {
        cx: width,
        cy: height,
    };

    let apply_frame = |alpha: u8, offset_x: i32| {
        let dst_pt = POINT {
            x: rest_x + offset_x,
            y: rest_y,
        };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: alpha,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        unsafe {
            let _ = UpdateLayeredWindow(
                hwnd,
                Some(screen_dc),
                Some(&dst_pt),
                Some(&win_size),
                Some(mem_dc),
                Some(&src_pt),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
        }
    };

    apply_frame(0, slide_px.round() as i32);
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }

    let started = Instant::now();
    let mut msg = MSG::default();
    let mut closed = false;

    loop {
        while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
            if msg.message == windows::Win32::UI::WindowsAndMessaging::WM_QUIT {
                closed = true;
                break;
            }
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        if closed {
            break;
        }

        let elapsed = started.elapsed().as_secs_f32() * 1000.0;
        if elapsed >= TOTAL_MS {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
                unsafe {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            break;
        }

        let (alpha, offset_x) = animation_frame(elapsed, slide_px);
        apply_frame(alpha, offset_x);

        let sleep_ms = if elapsed >= ENTER_MS && elapsed < ENTER_MS + HOLD_MS - 40.0 {
            30
        } else {
            16
        };
        thread::sleep(Duration::from_millis(sleep_ms));
    }

    let _ = ACTIVE_TOAST_HWND.compare_exchange(
        hwnd.0 as isize,
        0,
        Ordering::AcqRel,
        Ordering::Relaxed,
    );

    unsafe {
        SelectObject(mem_dc, old_obj);
        let _ = DeleteObject(hbmp.into());
        let _ = DeleteDC(mem_dc);
        let _ = ReleaseDC(None, screen_dc);
    }
}

/// Shows a per-pixel-transparent PS5-style notification banner in the top-right corner
/// with a slide-left fade-in and slide-right fade-out animation, plus optional sound effect.
pub fn show_toast_popup(payload: ToastPayload) {
    if payload.play_sound && payload.sound_volume_percent > 0 {
        play_notify_sound(payload.sound_volume_percent);
    }
    let _ = thread::Builder::new()
        .name("ds-toast".to_owned())
        .spawn(move || run_layered_toast(payload));
}
