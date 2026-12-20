//! Default system microphone mute control on macOS via CoreAudio (`CoreAudio.framework`).
//!
//! `is_muted`/`toggle_mute` are called from the latency-critical controller loop, so they
//! never block: a shared background worker performs all CoreAudio property queries/updates
//! and keeps a cached state.

#![allow(non_camel_case_types, non_upper_case_globals)]

use std::ffi::c_void;
use std::ptr;
use std::sync::{Arc, OnceLock, Weak};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, unbounded};
use parking_lot::Mutex;
use tracing::{debug, info};

type OSStatus = i32;
type AudioObjectID = u32;
type AudioObjectPropertySelector = u32;
type AudioObjectPropertyScope = u32;
type AudioObjectPropertyElement = u32;

const kAudioObjectSystemObject: AudioObjectID = 1;
const kAudioObjectUnknown: AudioObjectID = 0;

const fn fourcc(s: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*s)
}

const kAudioHardwarePropertyDefaultInputDevice: AudioObjectPropertySelector = fourcc(b"dIn ");
const kAudioDevicePropertyMute: AudioObjectPropertySelector = fourcc(b"mute");
const kAudioObjectPropertyScopeGlobal: AudioObjectPropertyScope = fourcc(b"glob");
const kAudioDevicePropertyScopeInput: AudioObjectPropertyScope = fourcc(b"inpt");
const kAudioObjectPropertyElementMain: AudioObjectPropertyElement = 0;

#[repr(C)]
#[derive(Clone, Copy)]
struct AudioObjectPropertyAddress {
    m_selector: AudioObjectPropertySelector,
    m_scope: AudioObjectPropertyScope,
    m_element: AudioObjectPropertyElement,
}

#[link(name = "CoreAudio", kind = "framework")]
unsafe extern "C" {
    fn AudioObjectHasProperty(
        object_id: AudioObjectID,
        address: *const AudioObjectPropertyAddress,
    ) -> u8;
    fn AudioObjectGetPropertyData(
        object_id: AudioObjectID,
        address: *const AudioObjectPropertyAddress,
        qualifier_data_size: u32,
        qualifier_data: *const c_void,
        io_data_size: *mut u32,
        out_data: *mut c_void,
    ) -> OSStatus;
    fn AudioObjectSetPropertyData(
        object_id: AudioObjectID,
        address: *const AudioObjectPropertyAddress,
        qualifier_data_size: u32,
        qualifier_data: *const c_void,
        data_size: u32,
        data: *const c_void,
    ) -> OSStatus;
}

const REFRESH_INTERVAL: Duration = Duration::from_secs(1);

pub struct WindowsMicControl {
    worker: OnceLock<Arc<MicWorker>>,
}

impl WindowsMicControl {
    pub fn new() -> Self {
        Self {
            worker: OnceLock::new(),
        }
    }

    fn worker(&self) -> &MicWorker {
        self.worker.get_or_init(MicWorker::shared)
    }

    pub fn is_muted(&self) -> Option<bool> {
        self.worker().state.lock().muted
    }

    pub fn toggle_mute(&self) -> Option<bool> {
        let worker = self.worker();
        let mut st = worker.state.lock();
        st.generation = st.generation.wrapping_add(1);
        st.pending_sets += 1;
        let next = st.muted.map(|m| !m);
        st.muted = next;
        drop(st);
        let _ = worker.cmd_tx.send(Cmd::SetMute(next));
        next
    }
}

#[derive(Debug, Default)]
struct MicState {
    muted: Option<bool>,
    pending_sets: u32,
    generation: u64,
}

enum Cmd {
    SetMute(Option<bool>),
    Stop,
}

struct MicWorker {
    state: Arc<Mutex<MicState>>,
    cmd_tx: Sender<Cmd>,
    thread: Option<JoinHandle<()>>,
}

impl MicWorker {
    fn shared() -> Arc<Self> {
        static SHARED: Mutex<Weak<MicWorker>> = Mutex::new(Weak::new());
        let mut slot = SHARED.lock();
        if let Some(w) = slot.upgrade() {
            return w;
        }
        let w = Arc::new(Self::start());
        *slot = Arc::downgrade(&w);
        w
    }

    fn start() -> Self {
        let state = Arc::new(Mutex::new(MicState::default()));
        let (cmd_tx, cmd_rx) = unbounded();
        let thread = {
            let state = Arc::clone(&state);
            thread::Builder::new()
                .name("ds-mic-mute".to_owned())
                .spawn(move || worker_thread(&state, &cmd_rx))
                .map_err(|e| info!(error = %e, "Could not spawn mic mute worker"))
                .ok()
        };
        Self {
            state,
            cmd_tx,
            thread,
        }
    }
}

impl Drop for MicWorker {
    fn drop(&mut self) {
        let _ = self.cmd_tx.send(Cmd::Stop);
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
    }
}

fn default_input_device() -> Option<AudioObjectID> {
    let addr = AudioObjectPropertyAddress {
        m_selector: kAudioHardwarePropertyDefaultInputDevice,
        m_scope: kAudioObjectPropertyScopeGlobal,
        m_element: kAudioObjectPropertyElementMain,
    };
    let mut dev: AudioObjectID = kAudioObjectUnknown;
    let mut size = std::mem::size_of::<AudioObjectID>() as u32;
    let status = unsafe {
        AudioObjectGetPropertyData(
            kAudioObjectSystemObject,
            &addr,
            0,
            ptr::null(),
            &mut size,
            (&mut dev as *mut AudioObjectID).cast::<c_void>(),
        )
    };
    (status == 0 && dev != kAudioObjectUnknown).then_some(dev)
}

fn mute_property_address(dev: AudioObjectID) -> Option<AudioObjectPropertyAddress> {
    for element in [kAudioObjectPropertyElementMain, 1u32] {
        let addr = AudioObjectPropertyAddress {
            m_selector: kAudioDevicePropertyMute,
            m_scope: kAudioDevicePropertyScopeInput,
            m_element: element,
        };
        if unsafe { AudioObjectHasProperty(dev, &addr) } != 0 {
            return Some(addr);
        }
    }
    None
}

fn query_default_mic_muted() -> Option<bool> {
    let dev = default_input_device()?;
    let addr = mute_property_address(dev)?;
    let mut muted: u32 = 0;
    let mut size = std::mem::size_of::<u32>() as u32;
    let status = unsafe {
        AudioObjectGetPropertyData(
            dev,
            &addr,
            0,
            ptr::null(),
            &mut size,
            (&mut muted as *mut u32).cast::<c_void>(),
        )
    };
    (status == 0).then_some(muted != 0)
}

fn set_default_mic_muted(muted: bool) -> Result<(), OSStatus> {
    let Some(dev) = default_input_device() else {
        return Err(-1);
    };
    let Some(addr) = mute_property_address(dev) else {
        return Err(-1);
    };
    let val: u32 = u32::from(muted);
    let status = unsafe {
        AudioObjectSetPropertyData(
            dev,
            &addr,
            0,
            ptr::null(),
            std::mem::size_of::<u32>() as u32,
            (&val as *const u32).cast::<c_void>(),
        )
    };
    if status == 0 { Ok(()) } else { Err(status) }
}

fn worker_thread(state: &Mutex<MicState>, cmd_rx: &Receiver<Cmd>) {
    loop {
        let gen_before = state.lock().generation;
        let fresh = query_default_mic_muted();
        {
            let mut st = state.lock();
            if st.pending_sets == 0 && st.generation == gen_before {
                st.muted = fresh;
            }
        }

        match cmd_rx.recv_timeout(REFRESH_INTERVAL) {
            Ok(Cmd::Stop) | Err(RecvTimeoutError::Disconnected) => return,
            Err(RecvTimeoutError::Timeout) => {}
            Ok(Cmd::SetMute(target)) => {
                let desired = target.unwrap_or_else(|| !query_default_mic_muted().unwrap_or(false));
                if let Err(err) = set_default_mic_muted(desired) {
                    debug!(status = err, "CoreAudio mic mute toggle failed");
                }
                let actual = query_default_mic_muted().or(Some(desired));
                let mut st = state.lock();
                st.pending_sets = st.pending_sets.saturating_sub(1);
                if st.pending_sets == 0 {
                    st.muted = actual;
                }
            }
        }
    }
}
