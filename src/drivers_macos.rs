//! macOS Privacy & Security permission helper (Accessibility and Input Monitoring).

#![allow(non_upper_case_globals)]

use std::process::{Command, Stdio};
use std::sync::Arc;
use std::thread;

use parking_lot::Mutex;

const kIOHIDRequestTypeListenEvent: u32 = 1;
const kIOHIDAccessTypeGranted: u32 = 0;

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrusted() -> u8;
}

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOHIDCheckAccess(request_type: u32) -> u32;
    fn IOHIDRequestAccess(request_type: u32) -> u8;
}

#[allow(dead_code)]
pub fn accessibility_granted() -> bool {
    unsafe { AXIsProcessTrusted() != 0 }
}

#[allow(dead_code)]
pub fn input_monitoring_granted() -> bool {
    unsafe { IOHIDCheckAccess(kIOHIDRequestTypeListenEvent) == kIOHIDAccessTypeGranted }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriverKind {
    VigemBus,
    HidHide,
    UsbipWin2,
}

impl DriverKind {
    pub fn display_name(self) -> &'static str {
        match self {
            Self::VigemBus => "Virtual controllers",
            Self::HidHide => "Input permissions",
            Self::UsbipWin2 => "Virtual DualSense",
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
        let phase = Arc::new(Mutex::new(DriverInstallPhase::Downloading));
        let phase_bg = Arc::clone(&phase);

        let spawned = thread::Builder::new()
            .name("ds-macos-perms".to_owned())
            .spawn(move || {
                *phase_bg.lock() = DriverInstallPhase::RunningInstaller;
                let result = open_macos_privacy_settings(kind);
                *phase_bg.lock() = DriverInstallPhase::Finished(result);
            });
        if let Err(err) = spawned {
            *phase.lock() = DriverInstallPhase::Finished(Err(format!(
                "Could not open System Settings ({err})"
            )));
        }

        Self { kind, phase }
    }

    pub fn phase(&self) -> DriverInstallPhase {
        self.phase.lock().clone()
    }
}

fn open_macos_privacy_settings(kind: DriverKind) -> Result<(), String> {
    let url = match kind {
        DriverKind::HidHide => {
            unsafe { IOHIDRequestAccess(kIOHIDRequestTypeListenEvent) };
            "x-apple.systempreferences:com.apple.preference.security?Privacy_ListenEvent"
        }
        DriverKind::VigemBus | DriverKind::UsbipWin2 => {
            "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility"
        }
    };
    let status = Command::new("/usr/bin/open")
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|e| format!("Failed to launch System Settings: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("System Settings returned exit status {status}"))
    }
}
