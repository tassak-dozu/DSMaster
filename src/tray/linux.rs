//! Linux tray / notifications / single-instance. STUB.

use crossbeam_channel::Sender;

use super::{TrayAction, TrayState};

pub fn init_app_user_model_id() {}

pub struct SingleInstanceGuard;

pub fn acquire_single_instance() -> Option<SingleInstanceGuard> {
    Some(SingleInstanceGuard)
}

pub struct SystemTray {
    _tx: Sender<TrayAction>,
}

impl SystemTray {
    pub fn start(tx: Sender<TrayAction>, _initial_state: TrayState) -> Option<Self> {
        Some(Self { _tx: tx })
    }

    pub fn update_state(&self, _next: TrayState) {}

    pub fn show_notification(
        &self,
        _title: impl Into<String>,
        _body: impl Into<String>,
        _warning: bool,
    ) {
    }
}

pub fn apply_window_icon(_raw_hwnd: isize) {}
