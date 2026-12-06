//! Virtual Xbox 360 controller on Linux. STUB.

use super::VigemClient;
use super::ioctl::XusbReport;
use crate::emu::mapping::map_to_xusb;
use crate::emu::{EmuError, FeedbackState, VirtualController};
use crate::engine::processing::ProcessedInput;

pub struct Xbox360Target {
    _private: (),
}

impl Xbox360Target {
    pub fn new(_client: &VigemClient) -> Result<Self, EmuError> {
        Err(EmuError::DriverNotFound)
    }

    pub fn submit_raw(&mut self, _report: XusbReport) -> Result<(), EmuError> {
        Ok(())
    }
}

impl VirtualController for Xbox360Target {
    fn submit(&mut self, input: &ProcessedInput) -> Result<(), EmuError> {
        let report = map_to_xusb(input);
        self.submit_raw(report)
    }

    fn poll_feedback(&mut self) -> Option<FeedbackState> {
        None
    }
}
