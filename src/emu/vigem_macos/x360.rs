//! Virtual Xbox 360 target (unavailable on macOS without a signed DriverKit extension).

use super::VigemClient;
use crate::emu::{EmuError, FeedbackState, VirtualController};
use crate::engine::processing::ProcessedInput;

pub struct Xbox360Target;

impl Xbox360Target {
    pub fn new(_client: &VigemClient) -> Result<Self, EmuError> {
        Err(EmuError::DriverNotFound)
    }
}

impl VirtualController for Xbox360Target {
    fn submit(&mut self, _input: &ProcessedInput) -> Result<(), EmuError> {
        Err(EmuError::DriverNotFound)
    }

    fn poll_feedback(&mut self) -> Option<FeedbackState> {
        None
    }
}
