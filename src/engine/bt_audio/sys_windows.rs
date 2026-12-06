//! Windows audio plumbing for the Bluetooth audio worker: WASAPI loopback capture,
//! high-resolution waitable timer, auto-reset wake event, and per-thread COM init.

use std::thread;
use std::time::Duration;

use super::{StereoRing, TARGET_RATE};
use windows::Win32::Foundation::{CloseHandle, HANDLE, S_FALSE, S_OK};
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK,
    IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator, MMDeviceEnumerator, WAVEFORMATEX,
    eConsole, eRender,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize,
};
use windows::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateEventW, CreateWaitableTimerExW, SetEvent,
    SetWaitableTimerEx, TIMER_ALL_ACCESS, WaitForSingleObject,
};
use windows::core::GUID;

const WAVE_FORMAT_PCM: u16 = 0x0001;
const WAVE_FORMAT_IEEE_FLOAT: u16 = 0x0003;
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;

const KSDATAFORMAT_SUBTYPE_PCM: GUID = GUID::from_u128(0x00000001_0000_0010_8000_00aa00389b71);
const KSDATAFORMAT_SUBTYPE_IEEE_FLOAT: GUID =
    GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);

#[derive(Clone, Copy)]
enum SampleFormat {
    Float32,
    Int16,
}

pub(super) struct LoopbackCapture {
    audio_client: IAudioClient,
    capture_client: IAudioCaptureClient,
    pub(super) src_rate: u32,
    pub(super) channels: usize,
    format: SampleFormat,
    src_pos: f64,
    prev_sample: (f32, f32),
    scratch_stereo: Vec<(f32, f32)>,
}

impl LoopbackCapture {
    pub(super) fn open() -> Result<Self, String> {
        unsafe {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                    .map_err(|e| format!("CoCreateInstance(MMDeviceEnumerator): {e}"))?;
            let device = enumerator
                .GetDefaultAudioEndpoint(eRender, eConsole)
                .map_err(|e| format!("GetDefaultAudioEndpoint: {e}"))?;
            let audio_client: IAudioClient = device
                .Activate(CLSCTX_ALL, None)
                .map_err(|e| format!("Activate(IAudioClient): {e}"))?;
            let pwfx = audio_client
                .GetMixFormat()
                .map_err(|e| format!("GetMixFormat: {e}"))?;

            let parse_res = parse_wave_format(pwfx);
            let init_res = match parse_res {
                Ok((src_rate, channels, format)) => {
                    let hns_buffer = 1_000_000_i64; // 100 ms
                    audio_client
                        .Initialize(
                            AUDCLNT_SHAREMODE_SHARED,
                            AUDCLNT_STREAMFLAGS_LOOPBACK,
                            hns_buffer,
                            0,
                            pwfx,
                            None,
                        )
                        .map(|()| (src_rate, channels, format))
                        .map_err(|e| format!("IAudioClient::Initialize: {e}"))
                }
                Err(e) => Err(e),
            };
            CoTaskMemFree(Some(pwfx as *const _));
            let (src_rate, channels, format) = init_res?;

            let capture_client: IAudioCaptureClient = audio_client
                .GetService()
                .map_err(|e| format!("GetService(IAudioCaptureClient): {e}"))?;
            audio_client
                .Start()
                .map_err(|e| format!("IAudioClient::Start: {e}"))?;

            Ok(Self {
                audio_client,
                capture_client,
                src_rate,
                channels,
                format,
                src_pos: 0.0,
                prev_sample: (0.0, 0.0),
                scratch_stereo: Vec::with_capacity(2048),
            })
        }
    }

    pub(super) fn drain_to_48k_stereo(&mut self, ring: &mut StereoRing) -> Result<(), String> {
        loop {
            let packet_frames = unsafe {
                self.capture_client
                    .GetNextPacketSize()
                    .map_err(|e| format!("GetNextPacketSize: {e}"))?
            };
            if packet_frames == 0 {
                break;
            }

            let mut data_ptr = std::ptr::null_mut();
            let mut frames_avail = 0u32;
            let mut flags = 0u32;
            unsafe {
                self.capture_client
                    .GetBuffer(&mut data_ptr, &mut frames_avail, &mut flags, None, None)
                    .map_err(|e| format!("GetBuffer: {e}"))?;
            }

            let frame_count = frames_avail as usize;
            self.scratch_stereo.clear();
            let is_silent = (flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)) != 0;
            if is_silent || data_ptr.is_null() {
                self.scratch_stereo.resize(frame_count, (0.0, 0.0));
            } else {
                match self.format {
                    SampleFormat::Float32 => {
                        let total = frame_count * self.channels;
                        let slice =
                            unsafe { std::slice::from_raw_parts(data_ptr as *const f32, total) };
                        for frame in slice.chunks_exact(self.channels) {
                            let (l, r) = match self.channels {
                                1 => (frame[0], frame[0]),
                                _ => (frame[0], frame[1]),
                            };
                            self.scratch_stereo.push((l, r));
                        }
                    }
                    SampleFormat::Int16 => {
                        let total = frame_count * self.channels;
                        let slice =
                            unsafe { std::slice::from_raw_parts(data_ptr as *const i16, total) };
                        for frame in slice.chunks_exact(self.channels) {
                            let l = (frame[0] as f32) / 32768.0;
                            let r = if self.channels == 1 {
                                l
                            } else {
                                (frame[1] as f32) / 32768.0
                            };
                            self.scratch_stereo.push((l, r));
                        }
                    }
                }
            }

            unsafe {
                let _ = self.capture_client.ReleaseBuffer(frames_avail);
            }

            if self.src_rate == TARGET_RATE {
                for &(l, r) in &self.scratch_stereo {
                    ring.push_frame(l, r);
                }
            } else if !self.scratch_stereo.is_empty() {
                let step = (self.src_rate as f64) / (TARGET_RATE as f64);
                let len = self.scratch_stereo.len();
                while self.src_pos < len as f64 {
                    let idx = self.src_pos as usize;
                    let frac = (self.src_pos - idx as f64) as f32;
                    let s0 = if idx == 0 {
                        self.prev_sample
                    } else {
                        self.scratch_stereo[idx - 1]
                    };
                    let s1 = self.scratch_stereo[idx];
                    let l = s0.0 + (s1.0 - s0.0) * frac;
                    let r = s0.1 + (s1.1 - s0.1) * frac;
                    ring.push_frame(l, r);
                    self.src_pos += step;
                }
                self.src_pos -= len as f64;
                self.prev_sample = *self.scratch_stereo.last().unwrap_or(&(0.0, 0.0));
            }
        }
        ring.trim_if_lagging();
        Ok(())
    }
}

impl Drop for LoopbackCapture {
    fn drop(&mut self) {
        unsafe {
            let _ = self.audio_client.Stop();
        }
    }
}

unsafe fn parse_wave_format(pwfx: *const WAVEFORMATEX) -> Result<(u32, usize, SampleFormat), String> {
    if pwfx.is_null() {
        return Err("GetMixFormat returned null".to_owned());
    }
    let wfx = unsafe { *pwfx };
    let channels = wfx.nChannels as usize;
    let rate = wfx.nSamplesPerSec;
    let tag = wfx.wFormatTag;
    let bits = wfx.wBitsPerSample;

    if channels == 0 || rate == 0 {
        return Err("Invalid WASAPI mix format (0 channels or rate)".to_owned());
    }

    let fmt = if tag == WAVE_FORMAT_IEEE_FLOAT && bits == 32 {
        SampleFormat::Float32
    } else if tag == WAVE_FORMAT_PCM && bits == 16 {
        SampleFormat::Int16
    } else if tag == WAVE_FORMAT_EXTENSIBLE && wfx.cbSize >= 22 {
        let sub_ptr = unsafe { (pwfx as *const u8).add(24) as *const GUID };
        let sub = unsafe { std::ptr::read_unaligned(sub_ptr) };
        if sub == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT && bits == 32 {
            SampleFormat::Float32
        } else if sub == KSDATAFORMAT_SUBTYPE_PCM && bits == 16 {
            SampleFormat::Int16
        } else {
            return Err(format!("Unsupported WASAPI extensible format ({bits}-bit)"));
        }
    } else {
        return Err(format!("Unsupported WASAPI format tag 0x{tag:04X} ({bits}-bit)"));
    };

    Ok((rate, channels, fmt))
}

pub(super) struct HighResTimer(HANDLE);

impl HighResTimer {
    pub(super) fn new() -> Option<Self> {
        let h = unsafe {
            CreateWaitableTimerExW(
                None,
                None,
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS.0,
            )
        }
        .ok()?;
        Some(Self(h))
    }

    pub(super) fn wait_us(&self, us: u64) {
        let due_100ns = -((us as i64) * 10);
        unsafe {
            if SetWaitableTimerEx(self.0, &due_100ns, 0, None, None, None, 0).is_ok() {
                let _ = WaitForSingleObject(self.0, 100);
            } else {
                thread::sleep(Duration::from_micros(us));
            }
        }
    }
}

impl Drop for HighResTimer {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

pub(super) struct WakeEvent(HANDLE);

unsafe impl Send for WakeEvent {}
unsafe impl Sync for WakeEvent {}

impl WakeEvent {
    pub(super) fn new() -> Option<Self> {
        unsafe { CreateEventW(None, false, false, None) }.ok().map(Self)
    }

    pub(super) fn signal(&self) {
        unsafe {
            let _ = SetEvent(self.0);
        }
    }

    pub(super) fn wait_ms(&self, ms: u32) {
        unsafe {
            let _ = WaitForSingleObject(self.0, ms);
        }
    }
}

impl Drop for WakeEvent {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// Per-thread audio API init: raises the worker priority and joins the COM MTA for WASAPI.
pub(super) struct AudioThreadInit {
    com_owned: bool,
}

impl AudioThreadInit {
    pub(super) fn new() -> Self {
        crate::engine::rt::boost_current_thread(crate::engine::rt::ThreadPriority::AboveNormal);
        let com_hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        Self {
            com_owned: com_hr == S_OK || com_hr == S_FALSE,
        }
    }
}

impl Drop for AudioThreadInit {
    fn drop(&mut self) {
        if self.com_owned {
            unsafe { CoUninitialize() };
        }
    }
}
