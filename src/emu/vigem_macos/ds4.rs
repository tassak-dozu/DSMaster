//! Virtual DualShock 4 target (unavailable on macOS without a signed DriverKit extension).

use super::VigemClient;
use crate::emu::{EmuError, FeedbackState, VirtualController};
use crate::engine::processing::ProcessedInput;

pub struct DualShock4Target;

impl DualShock4Target {
    pub fn new(_client: &VigemClient) -> Result<Self, EmuError> {
        Err(EmuError::DriverNotFound)
    }
}

impl VirtualController for DualShock4Target {
    fn submit(&mut self, _input: &ProcessedInput) -> Result<(), EmuError> {
        Err(EmuError::DriverNotFound)
    }

    fn poll_feedback(&mut self) -> Option<FeedbackState> {
        None
    }
}
