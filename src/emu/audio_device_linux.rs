//! Virtual DualSense speaker / microphone endpoints on Linux. STUB.

use std::sync::Arc;

pub use super::audio_bridge::{SharedAudioBridge, VirtualAudioMode};
#[allow(unused_imports)]
pub(crate) use super::audio_bridge::db_q8_to_linear;

pub struct VirtualAudioDevice {
    mode: VirtualAudioMode,
}

impl VirtualAudioDevice {
    pub fn spawn(_bridge: Arc<SharedAudioBridge>, _mode: VirtualAudioMode) -> Result<Self, String> {
        Err("virtual audio endpoints are not implemented on Linux yet".to_owned())
    }

    #[inline]
    pub fn mode(&self) -> VirtualAudioMode {
        self.mode
    }
}
