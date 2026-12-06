//! Virtual DualShock 4 controller on Linux. STUB.

use super::VigemClient;
use crate::emu::{EmuError, FeedbackState, VirtualController};
use crate::engine::processing::ProcessedInput;

pub struct DualShock4Target {
    _private: (),
}

impl DualShock4Target {
    pub fn new(_client: &VigemClient) -> Result<Self, EmuError> {
        Err(EmuError::DriverNotFound)
    }
}

impl VirtualController for DualShock4Target {
    fn submit(&mut self, _input: &ProcessedInput) -> Result<(), EmuError> {
        Ok(())
    }

    fn poll_feedback(&mut self) -> Option<FeedbackState> {
        None
    }
}
