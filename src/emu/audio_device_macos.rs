//! Virtual system audio endpoints on macOS.
//!
//! Registering virtual CoreAudio output/input devices requires a system AudioServerPlugIn in
//! `/Library/Audio/Plug-Ins/HAL/`. Direct Bluetooth speaker/haptics tests still work via HID.

use std::sync::Arc;

pub use super::audio_bridge::{SharedAudioBridge, VirtualAudioMode};

pub struct VirtualAudioDevice {
    mode: VirtualAudioMode,
}

impl VirtualAudioDevice {
    pub fn spawn(_bridge: Arc<SharedAudioBridge>, _mode: VirtualAudioMode) -> Result<Self, String> {
        Err(
            "Virtual system audio endpoints are unavailable on macOS (requires a CoreAudio HAL \
             plug-in)."
                .to_owned(),
        )
    }

    #[inline]
    pub fn mode(&self) -> VirtualAudioMode {
        self.mode
    }
}
