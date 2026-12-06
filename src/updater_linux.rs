//! GitHub Releases updater on Linux. STUB — always reports "up to date".

use std::path::PathBuf;

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub version: String,
    pub tag: String,
    pub release_url: String,
    pub zip_name: String,
    pub zip_url: String,
    pub sums_url: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateCheckOutcome {
    UpToDate,
    Available(ReleaseInfo),
    Failed(String),
}

pub struct UpdateCheckJob;

impl UpdateCheckJob {
    pub fn spawn() -> Self {
        Self
    }

    pub fn take_result(&self) -> Option<UpdateCheckOutcome> {
        Some(UpdateCheckOutcome::UpToDate)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedUpdate {
    pub version: String,
    pub staged_exe: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateInstallPhase {
    Downloading,
    Verifying,
    Extracting,
    ReadyToRestart(PreparedUpdate),
    Failed(String),
}

pub struct UpdateInstallJob {
    pub release: ReleaseInfo,
}

impl UpdateInstallJob {
    pub fn spawn(release: ReleaseInfo) -> Self {
        Self { release }
    }

    pub fn phase(&self) -> UpdateInstallPhase {
        UpdateInstallPhase::Failed("updates are not implemented on Linux yet".to_owned())
    }
}

pub fn apply_and_relaunch<F: FnOnce()>(
    _prepared: &PreparedUpdate,
    _before_relaunch: F,
) -> Result<(), String> {
    Err("updates are not implemented on Linux yet".to_owned())
}

pub fn open_release_url(_url: &str) -> Result<(), String> {
    Err("not implemented".to_owned())
}

pub fn wait_for_parent_exit_if_requested() {}

pub fn cleanup_old_binary() {}
