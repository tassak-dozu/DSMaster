//! Default system microphone mute control on Linux. STUB.

pub struct WindowsMicControl;

impl WindowsMicControl {
    pub fn new() -> Self {
        Self
    }

    pub fn is_muted(&self) -> Option<bool> {
        None
    }

    pub fn toggle_mute(&self) -> Option<bool> {
        None
    }
}
