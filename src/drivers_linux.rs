//! Driver / permission setup on Linux. STUB.

use std::sync::Arc;

use parking_lot::Mutex;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriverKind {
    VigemBus,
    HidHide,
    UsbipWin2,
}

impl DriverKind {
    pub fn display_name(self) -> &'static str {
        match self {
            Self::VigemBus => "uinput",
            Self::HidHide => "evdev",
            Self::UsbipWin2 => "uhid",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DriverInstallPhase {
    Downloading,
    RunningInstaller,
    Finished(Result<(), String>),
}

pub struct DriverInstallJob {
    pub kind: DriverKind,
    phase: Arc<Mutex<DriverInstallPhase>>,
}

impl DriverInstallJob {
    pub fn spawn(kind: DriverKind) -> Self {
        Self {
            kind,
            phase: Arc::new(Mutex::new(DriverInstallPhase::Finished(Err(
                "not implemented on Linux yet".to_owned(),
            )))),
        }
    }

    pub fn phase(&self) -> DriverInstallPhase {
        self.phase.lock().clone()
    }
}
