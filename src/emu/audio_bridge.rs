//! Platform-independent audio plumbing shared by the virtual audio endpoints and the
//! Bluetooth audio worker: the lock-light speaker/haptics/mic rings and endpoint flags.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};

use crossbeam_channel::{Receiver, Sender, bounded};
use parking_lot::Mutex;

use crate::protocol::constants::DS_BT_MIC_OPUS_BYTES;

/// Which virtual system audio endpoints (speaker and/or microphone) are exposed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VirtualAudioMode {
    SpeakerOnly,
    MicOnly,
    Both,
}

impl VirtualAudioMode {
    #[inline]
    pub const fn from_flags(speaker: bool, mic: bool) -> Option<Self> {
        match (speaker, mic) {
            (true, true) => Some(Self::Both),
            (true, false) => Some(Self::SpeakerOnly),
            (false, true) => Some(Self::MicOnly),
            (false, false) => None,
        }
    }

    #[inline]
    pub const fn has_speaker(self) -> bool {
        matches!(self, Self::SpeakerOnly | Self::Both)
    }

    #[inline]
    pub const fn has_mic(self) -> bool {
        matches!(self, Self::MicOnly | Self::Both)
    }
}

const RING_CAP_FRAMES: usize = 9600;
const RING_LAG_LIMIT: usize = 5760;
const SPEAKER_TRIM_TARGET: usize = 1920;
const SPEAKER_PREBUFFER_FRAMES: usize = 1440;
const MIC_TRIM_TARGET: usize = 960;

/// Thread-safe audio bridge shared between the virtual USB/IP audio device and the Bluetooth worker.
pub struct SharedAudioBridge {
    #[cfg(target_os = "linux")]
    pub(crate) session_id: Option<u64>,
    #[cfg(target_os = "linux")]
    pub(crate) mic_driver_conflict: AtomicBool,
    pub speaker_ring: Mutex<VecDeque<(f32, f32)>>,
    pub haptics_ring: Mutex<VecDeque<(f32, f32)>>,
    pub mic_ring: Mutex<VecDeque<f32>>,
    pub mic_opus_tx: Sender<[u8; DS_BT_MIC_OPUS_BYTES]>,
    pub mic_opus_rx: Receiver<[u8; DS_BT_MIC_OPUS_BYTES]>,
    pub speaker_endpoint_open: AtomicBool,
    pub mic_endpoint_open: AtomicBool,
    pub virtual_audio_attached: AtomicBool,
    pub headphone_connected: AtomicBool,
    pub(crate) speaker_primed: AtomicBool,
    haptics_primed: AtomicBool,
}

impl std::fmt::Debug for SharedAudioBridge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedAudioBridge")
            .field(
                "speaker_endpoint_open",
                &self.speaker_endpoint_open.load(Ordering::Relaxed),
            )
            .field(
                "mic_endpoint_open",
                &self.mic_endpoint_open.load(Ordering::Relaxed),
            )
            .field(
                "virtual_audio_attached",
                &self.virtual_audio_attached.load(Ordering::Relaxed),
            )
            .finish()
    }
}

impl SharedAudioBridge {
    #[cfg(target_os = "linux")]
    pub fn for_session(session_id: u64) -> Self {
        Self {
            session_id: Some(session_id),
            ..Self::new()
        }
    }

    pub fn new() -> Self {
        let (mic_opus_tx, mic_opus_rx) = bounded(32);
        Self {
            #[cfg(target_os = "linux")]
            session_id: None,
            #[cfg(target_os = "linux")]
            mic_driver_conflict: AtomicBool::new(false),
            speaker_ring: Mutex::new(VecDeque::with_capacity(RING_CAP_FRAMES)),
            haptics_ring: Mutex::new(VecDeque::with_capacity(RING_CAP_FRAMES)),
            mic_ring: Mutex::new(VecDeque::with_capacity(RING_CAP_FRAMES)),
            mic_opus_tx,
            mic_opus_rx,
            speaker_endpoint_open: AtomicBool::new(false),
            mic_endpoint_open: AtomicBool::new(false),
            virtual_audio_attached: AtomicBool::new(false),
            headphone_connected: AtomicBool::new(false),
            speaker_primed: AtomicBool::new(false),
            haptics_primed: AtomicBool::new(false),
        }
    }

    pub fn mic_requested(&self) -> bool {
        #[cfg(target_os = "linux")]
        if self.mic_driver_conflict.load(Ordering::Acquire) {
            return false;
        }
        self.mic_endpoint_open.load(Ordering::Acquire)
    }

    pub fn clear_speaker(&self) {
        self.speaker_ring.lock().clear();
        self.speaker_primed.store(false, Ordering::Release);
        self.haptics_ring.lock().clear();
        self.haptics_primed.store(false, Ordering::Release);
    }

    #[allow(dead_code)]
    pub fn push_speaker_i16_stereo(&self, bytes: &[u8], gain: f32, muted: bool) {
        let mut ring = self.speaker_ring.lock();
        let scale = if muted { 0.0 } else { gain } / 32768.0;
        for frame in bytes.chunks_exact(4) {
            let l = i16::from_le_bytes([frame[0], frame[1]]) as f32 * scale;
            let r = i16::from_le_bytes([frame[2], frame[3]]) as f32 * scale;
            if ring.len() >= RING_CAP_FRAMES {
                ring.pop_front();
            }
            ring.push_back((l.clamp(-1.0, 1.0), r.clamp(-1.0, 1.0)));
        }
        if ring.len() > RING_LAG_LIMIT {
            let drop_n = ring.len() - SPEAKER_TRIM_TARGET;
            ring.drain(..drop_n);
        }
    }

    /// Pushes 4-channel 16-bit LE Quadraphonic DualSense PCM (`[FL, FR, RL, RR]`, 8 bytes/frame):
    /// Front L/R feeds `speaker_ring`; Rear L/R feeds `haptics_ring` for native DualSense haptics.
    #[allow(dead_code)]
    pub fn push_speaker_i16_quad(&self, bytes: &[u8], gain: f32, muted: bool) {
        self.push_speaker_i16_quad_gains(bytes, [gain; 4], muted);
    }

    /// Pushes 4-channel 16-bit LE Quadraphonic DualSense PCM (`[FL, FR, RL, RR]`, 8 bytes/frame)
    /// with independent per-channel linear gains `[FL, FR, RL, RR]`.
    pub fn push_speaker_i16_quad_gains(&self, bytes: &[u8], gains: [f32; 4], muted: bool) {
        let scale = if muted {
            [0.0; 4]
        } else {
            [
                gains[0] / 32768.0,
                gains[1] / 32768.0,
                gains[2] / 32768.0,
                gains[3] / 32768.0,
            ]
        };
        let mut spk_ring = self.speaker_ring.lock();
        let mut hap_ring = self.haptics_ring.lock();
        for frame in bytes.chunks_exact(8) {
            let fl = i16::from_le_bytes([frame[0], frame[1]]) as f32 * scale[0];
            let fr = i16::from_le_bytes([frame[2], frame[3]]) as f32 * scale[1];
            let rl = i16::from_le_bytes([frame[4], frame[5]]) as f32 * scale[2];
            let rr = i16::from_le_bytes([frame[6], frame[7]]) as f32 * scale[3];
            if spk_ring.len() >= RING_CAP_FRAMES {
                spk_ring.pop_front();
            }
            spk_ring.push_back((fl.clamp(-1.0, 1.0), fr.clamp(-1.0, 1.0)));
            if hap_ring.len() >= RING_CAP_FRAMES {
                hap_ring.pop_front();
            }
            hap_ring.push_back((rl.clamp(-1.0, 1.0), rr.clamp(-1.0, 1.0)));
        }
        if spk_ring.len() > RING_LAG_LIMIT {
            let drop_n = spk_ring.len() - SPEAKER_TRIM_TARGET;
            spk_ring.drain(..drop_n);
        }
        if hap_ring.len() > RING_LAG_LIMIT {
            let drop_n = hap_ring.len() - SPEAKER_TRIM_TARGET;
            hap_ring.drain(..drop_n);
        }
    }

    /// Batched stereo push across all ISO packet slices in a single URB (1 mutex lock per URB).
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn push_speaker_i16_stereo_urb(
        &self,
        out_buf: &[u8],
        ranges: &[(usize, usize)],
        gain: f32,
        muted: bool,
    ) {
        if ranges.is_empty() {
            return;
        }
        let scale = if muted { 0.0 } else { gain } / 32768.0;
        let mut ring = self.speaker_ring.lock();
        for &(start, end) in ranges {
            if let Some(bytes) = out_buf.get(start..end) {
                for frame in bytes.chunks_exact(4) {
                    let l = i16::from_le_bytes([frame[0], frame[1]]) as f32 * scale;
                    let r = i16::from_le_bytes([frame[2], frame[3]]) as f32 * scale;
                    if ring.len() >= RING_CAP_FRAMES {
                        ring.pop_front();
                    }
                    ring.push_back((l.clamp(-1.0, 1.0), r.clamp(-1.0, 1.0)));
                }
            }
        }
        if ring.len() > RING_LAG_LIMIT {
            let drop_n = ring.len() - SPEAKER_TRIM_TARGET;
            ring.drain(..drop_n);
        }
    }

    /// Batched 4-channel Quadraphonic DualSense push across all ISO packet slices in a single URB.
    /// Locks `speaker_ring` once for FL/FR, releases it, then locks `haptics_ring` once for RL/RR.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn push_speaker_i16_quad_urb(
        &self,
        out_buf: &[u8],
        ranges: &[(usize, usize)],
        gains: [f32; 4],
        muted: bool,
    ) {
        if ranges.is_empty() {
            return;
        }
        let scale = if muted {
            [0.0; 4]
        } else {
            [
                gains[0] / 32768.0,
                gains[1] / 32768.0,
                gains[2] / 32768.0,
                gains[3] / 32768.0,
            ]
        };
        {
            let mut spk_ring = self.speaker_ring.lock();
            for &(start, end) in ranges {
                if let Some(bytes) = out_buf.get(start..end) {
                    for frame in bytes.chunks_exact(8) {
                        let fl = i16::from_le_bytes([frame[0], frame[1]]) as f32 * scale[0];
                        let fr = i16::from_le_bytes([frame[2], frame[3]]) as f32 * scale[1];
                        if spk_ring.len() >= RING_CAP_FRAMES {
                            spk_ring.pop_front();
                        }
                        spk_ring.push_back((fl.clamp(-1.0, 1.0), fr.clamp(-1.0, 1.0)));
                    }
                }
            }
            if spk_ring.len() > RING_LAG_LIMIT {
                let drop_n = spk_ring.len() - SPEAKER_TRIM_TARGET;
                spk_ring.drain(..drop_n);
            }
        }
        {
            let mut hap_ring = self.haptics_ring.lock();
            for &(start, end) in ranges {
                if let Some(bytes) = out_buf.get(start..end) {
                    for frame in bytes.chunks_exact(8) {
                        let rl = i16::from_le_bytes([frame[4], frame[5]]) as f32 * scale[2];
                        let rr = i16::from_le_bytes([frame[6], frame[7]]) as f32 * scale[3];
                        if hap_ring.len() >= RING_CAP_FRAMES {
                            hap_ring.pop_front();
                        }
                        hap_ring.push_back((rl.clamp(-1.0, 1.0), rr.clamp(-1.0, 1.0)));
                    }
                }
            }
            if hap_ring.len() > RING_LAG_LIMIT {
                let drop_n = hap_ring.len() - SPEAKER_TRIM_TARGET;
                hap_ring.drain(..drop_n);
            }
        }
    }

    pub fn pull_speaker_512(&self, out: &mut [f32; 512 * 2]) -> bool {
        let mut ring = self.speaker_ring.lock();
        if !self.speaker_primed.load(Ordering::Acquire) {
            if ring.len() < SPEAKER_PREBUFFER_FRAMES {
                out.fill(0.0);
                return false;
            }
            self.speaker_primed.store(true, Ordering::Release);
        }
        if ring.is_empty() {
            self.speaker_primed.store(false, Ordering::Release);
            out.fill(0.0);
            return false;
        }
        let avail = ring.len().min(512);
        for i in 0..avail {
            let (l, r) = ring.pop_front().unwrap_or((0.0, 0.0));
            out[i * 2] = l;
            out[i * 2 + 1] = r;
        }
        if avail < 512 {
            out[avail * 2..].fill(0.0);
            self.speaker_primed.store(false, Ordering::Release);
        }
        true
    }

    pub fn pull_haptics_512(&self, out: &mut [f32; 512 * 2]) -> bool {
        let mut ring = self.haptics_ring.lock();
        if !self.haptics_primed.load(Ordering::Acquire) {
            if ring.len() < SPEAKER_PREBUFFER_FRAMES {
                out.fill(0.0);
                return false;
            }
            self.haptics_primed.store(true, Ordering::Release);
        }
        if ring.is_empty() {
            self.haptics_primed.store(false, Ordering::Release);
            out.fill(0.0);
            return false;
        }
        let avail = ring.len().min(512);
        for i in 0..avail {
            let (l, r) = ring.pop_front().unwrap_or((0.0, 0.0));
            out[i * 2] = l;
            out[i * 2 + 1] = r;
        }
        if avail < 512 {
            out[avail * 2..].fill(0.0);
            self.haptics_primed.store(false, Ordering::Release);
        }
        true
    }

    pub fn push_mic_mono_f32(&self, samples: &[f32]) {
        let mut ring = self.mic_ring.lock();
        for &s in samples {
            if ring.len() >= RING_CAP_FRAMES {
                ring.pop_front();
            }
            ring.push_back(s.clamp(-1.0, 1.0));
        }
        if ring.len() > RING_LAG_LIMIT {
            let drop_n = ring.len() - MIC_TRIM_TARGET;
            ring.drain(..drop_n);
        }
    }

    pub fn pull_mic_i16_mono(
        &self,
        sample_count: usize,
        gain: f32,
        muted: bool,
        out_bytes: &mut Vec<u8>,
    ) {
        out_bytes.clear();
        out_bytes.reserve(sample_count * 2);
        let mut ring = self.mic_ring.lock();
        let scale = if muted { 0.0 } else { gain } * 32767.0;
        for _ in 0..sample_count {
            let s = ring.pop_front().unwrap_or(0.0);
            let pcm = (s * scale).round().clamp(-32768.0, 32767.0) as i16;
            out_bytes.extend_from_slice(&pcm.to_le_bytes());
        }
    }

    /// Pulls `frame_count` mono mic samples and duplicates each into a 2-channel 16-bit LE frame
    /// (`4 * frame_count` bytes) for the composite DualSense UAC 1.0 2ch AudioStreaming IN pipe.
    #[allow(dead_code)]
    pub fn pull_mic_i16_stereo(
        &self,
        frame_count: usize,
        gain: f32,
        muted: bool,
        out_bytes: &mut Vec<u8>,
    ) {
        self.pull_mic_i16_stereo_gains(frame_count, [gain; 2], muted, out_bytes);
    }

    /// Pulls `frame_count` mono mic samples into a 2-channel 16-bit LE frame (`4 * frame_count`
    /// bytes) with independent left/right linear channel gains.
    pub fn pull_mic_i16_stereo_gains(
        &self,
        frame_count: usize,
        gains: [f32; 2],
        muted: bool,
        out_bytes: &mut Vec<u8>,
    ) {
        out_bytes.clear();
        out_bytes.reserve(frame_count * 4);
        let mut ring = self.mic_ring.lock();
        let scale_l = if muted { 0.0 } else { gains[0] } * 32767.0;
        let scale_r = if muted { 0.0 } else { gains[1] } * 32767.0;
        for _ in 0..frame_count {
            let s = ring.pop_front().unwrap_or(0.0);
            let pcm_l = (s * scale_l).round().clamp(-32768.0, 32767.0) as i16;
            let pcm_r = (s * scale_r).round().clamp(-32768.0, 32767.0) as i16;
            out_bytes.extend_from_slice(&pcm_l.to_le_bytes());
            out_bytes.extend_from_slice(&pcm_r.to_le_bytes());
        }
    }
}

impl Default for SharedAudioBridge {
    fn default() -> Self {
        Self::new()
    }
}

/// Converts a UAC Q8.8 dB volume to a linear gain (USB/IP UAC endpoints on Windows).
#[cfg_attr(not(windows), allow(dead_code))]
#[inline]
pub(crate) fn db_q8_to_linear(vol_q8: i16) -> f32 {
    if vol_q8 <= -0x4000 {
        return 0.0;
    }
    let db = (vol_q8 as f32) / 256.0;
    10.0_f32.powf(db / 20.0).clamp(0.0, 2.0)
}
