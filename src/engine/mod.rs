#[cfg_attr(target_os = "linux", path = "app_watcher_linux.rs")]
#[cfg_attr(target_os = "macos", path = "app_watcher_macos.rs")]
pub mod app_watcher;
pub mod bt_audio;
pub mod dsu;
pub mod dsx_import;
pub mod dsx_udp;
pub mod imu;
pub mod keyboard;
pub mod mouse;
pub mod processing;
pub mod profile;
pub mod profiles_store;
pub mod rt;
pub mod seqlock;
pub mod session;
pub mod telemetry;
#[cfg(target_os = "linux")]
mod uinput;
#[cfg(target_os = "linux")]
#[path = "mic_meter_linux.rs"]
pub mod mic_meter;
#[cfg_attr(target_os = "linux", path = "win_mic_linux.rs")]
#[cfg_attr(target_os = "macos", path = "win_mic_macos.rs")]
pub mod win_mic;

pub use dsu::{DsuServer, DsuStatus};
pub use dsx_udp::{DsxOverrideState, DsxUdpServer, DsxUdpStatus};
pub use profile::ControllerProfile;
pub use profiles_store::AppConfig;
pub use seqlock::SeqLock;
pub use telemetry::TelemetrySnapshot;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use arc_swap::ArcSwap;
use crossbeam_channel::{Sender, bounded, select, tick};
use parking_lot::Mutex;
use thiserror::Error;
use tracing::{info, warn};

use self::app_watcher::ForegroundAppWatcher;
pub use self::app_watcher::{
    RunningApp, exe_icon, known_exe_path, remember_exe_path, running_apps,
};

/// How many recently focused apps the game picker offers.
const RECENT_APPS: usize = 12;
use self::bt_audio::BtAudioTestSignal;
use self::session::{ControllerSessionHandle, TestRumbleSignal};
use crate::cloak::HidHideManager;
use crate::emu::EmuBackends;
use crate::emu::vigem::VigemClient;
use crate::hid::{
    DeviceInfo, DualSenseDevice, HotPlugEvent, HotPlugMonitor, enumerate_dualsense_devices,
    inspect_hid_path,
};
use crate::protocol::Transport;

#[derive(Debug, Error)]
pub enum EngineError {
    #[error("HID error: {0}")]
    Hid(#[from] crate::hid::HidError),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

pub struct Engine {
    config: Arc<Mutex<AppConfig>>,
    sessions: Arc<Mutex<HashMap<String, ControllerSessionHandle>>>,
    suppressed_bt: Arc<Mutex<HashMap<String, DeviceInfo>>>,
    active_usb_macs: Arc<Mutex<HashMap<u64, [u8; 6]>>>,
    hidhide: Arc<HidHideManager>,
    cloak_enabled: Arc<AtomicBool>,
    bt_idle_disconnect_mins: Arc<AtomicU16>,
    dsx_override: Arc<ArcSwap<DsxOverrideState>>,
    dsu_server: Mutex<Option<DsuServer>>,
    dsx_server: Mutex<Option<DsxUdpServer>>,
    /// Apps that took focus, most recent first (at most [`RECENT_APPS`]).
    recent_fg_exes: Arc<Mutex<Vec<String>>>,
    topology_version: Arc<AtomicU64>,
    test_rumble: Arc<TestRumbleSignal>,
    bt_audio_test: Arc<BtAudioTestSignal>,
    stop_tx: Option<Sender<()>>,
    manager_thread: Option<JoinHandle<()>>,
}

impl Engine {
    pub fn start(initial_config: AppConfig) -> Result<Self, EngineError> {
        let cloak_flag = initial_config.cloak_physical;
        let initial_bt_idle_mins = initial_config.bt_idle_disconnect_mins;
        let initial_dsu = (initial_config.dsu_enabled, initial_config.dsu_port);
        let initial_dsx = (initial_config.dsx_udp_enabled, initial_config.dsx_udp_port);
        let config = Arc::new(Mutex::new(initial_config));
        let sessions = Arc::new(Mutex::new(HashMap::new()));
        let suppressed_bt = Arc::new(Mutex::new(HashMap::new()));
        let active_usb_macs = Arc::new(Mutex::new(HashMap::new()));
        let hidhide = Arc::new(HidHideManager::new());
        let cloak_enabled = Arc::new(AtomicBool::new(cloak_flag));
        let bt_idle_disconnect_mins = Arc::new(AtomicU16::new(initial_bt_idle_mins));
        let dsx_override = Arc::new(ArcSwap::from_pointee(DsxOverrideState::default()));
        let recent_fg_exes = Arc::new(Mutex::new(Vec::new()));
        let topology_version = Arc::new(AtomicU64::new(1));
        let test_rumble = Arc::new(TestRumbleSignal::default());
        let bt_audio_test = Arc::new(BtAudioTestSignal::default());

        let dsu_server = Mutex::new(if initial_dsu.0 {
            Some(DsuServer::start(initial_dsu.1, Arc::clone(&sessions)))
        } else {
            None
        });
        let dsx_server = Mutex::new(if initial_dsx.0 {
            Some(DsxUdpServer::start(
                initial_dsx.1,
                Arc::clone(&dsx_override),
                Arc::clone(&sessions),
            ))
        } else {
            None
        });

        let vigem = match VigemClient::connect() {
            Ok(c) => Some(c),
            Err(e) => {
                #[cfg(windows)]
                warn!(error = %e, "ViGEmBus unavailable; Xbox 360 / DualShock 4 emulation unavailable");
                #[cfg(not(windows))]
                warn!(error = %e, "Xbox 360 / DualShock 4 emulation unavailable");
                None
            }
        };
        let backends = EmuBackends { vigem };

        let mut initial_devices = enumerate_dualsense_devices()?;
        sort_devices_usb_first(&mut initial_devices);
        for info in initial_devices {
            try_attach_device(
                info,
                &backends,
                &config,
                &sessions,
                &suppressed_bt,
                &active_usb_macs,
                &topology_version,
                &test_rumble,
                &bt_audio_test,
                &cloak_enabled,
                &bt_idle_disconnect_mins,
                &dsx_override,
            );
        }
        if cloak_flag {
            let ids = collect_instance_ids(&sessions, &suppressed_bt);
            if let Err(e) = hidhide.sync_cloaked(true, &ids) {
                warn!(error = %e, "Initial HidHide cloak sync failed");
            }
        }

        let hotplug = HotPlugMonitor::new()?;
        let watcher = ForegroundAppWatcher::start();
        let (stop_tx, stop_rx) = bounded::<()>(1);

        let sessions_c = Arc::clone(&sessions);
        let suppressed_bt_c = Arc::clone(&suppressed_bt);
        let active_usb_macs_c = Arc::clone(&active_usb_macs);
        let config_c = Arc::clone(&config);
        let hidhide_c = Arc::clone(&hidhide);
        let cloak_c = Arc::clone(&cloak_enabled);
        let bt_idle_c = Arc::clone(&bt_idle_disconnect_mins);
        let dsx_override_c = Arc::clone(&dsx_override);
        let fg_c = Arc::clone(&recent_fg_exes);
        let topo_c = Arc::clone(&topology_version);
        let test_rumble_c = Arc::clone(&test_rumble);
        let bt_audio_test_c = Arc::clone(&bt_audio_test);

        let manager_thread = thread::Builder::new()
            .name("ds-mgr".to_owned())
            .spawn(move || {
                let hp_rx = hotplug.receiver();
                let fg_rx = watcher.receiver();
                let reconcile_tick = tick(Duration::from_secs(1));
                loop {
                    select! {
                        recv(stop_rx) -> _ => break,
                        recv(hp_rx) -> msg => {
                            let Ok(ev) = msg else { break; };
                            match ev {
                                HotPlugEvent::Arrived(path) => {
                                    let key = path.to_ascii_lowercase();
                                    let already_attached = sessions_c.lock().contains_key(&key);
                                    let already_suppressed = suppressed_bt_c
                                        .lock()
                                        .get(&key)
                                        .and_then(|d| d.mac_address)
                                        .is_some_and(|mac| has_live_usb_mac(&sessions_c, mac));
                                    if !already_attached && !already_suppressed {
                                        if let Some(info) = inspect_hid_path(&path) {
                                            try_attach_device(
                                                info,
                                                &backends,
                                                &config_c,
                                                &sessions_c,
                                                &suppressed_bt_c,
                                                &active_usb_macs_c,
                                                &topo_c,
                                                &test_rumble_c,
                                                &bt_audio_test_c,
                                                &cloak_c,
                                                &bt_idle_c,
                                                &dsx_override_c,
                                            );
                                        }
                                    }
                                }
                                HotPlugEvent::Removed(path) => {
                                    let key = path.to_ascii_lowercase();
                                    suppressed_bt_c.lock().remove(&key);
                                    let removed = sessions_c.lock().remove(&key);
                                    if let Some(mut handle) = removed {
                                        handle.stop();
                                        topo_c.fetch_add(1, Ordering::Release);
                                    }
                                }
                            }
                            reconcile_suppressed_bt(
                                &backends,
                                &config_c,
                                &sessions_c,
                                &suppressed_bt_c,
                                &active_usb_macs_c,
                                &topo_c,
                                &test_rumble_c,
                                &bt_audio_test_c,
                                &cloak_c,
                                &bt_idle_c,
                                &dsx_override_c,
                            );
                            if cloak_c.load(Ordering::Acquire) {
                                let ids = collect_instance_ids(&sessions_c, &suppressed_bt_c);
                                let _ = hidhide_c.sync_cloaked(true, &ids);
                            }
                        }
                        recv(reconcile_tick) -> _ => {
                            if !suppressed_bt_c.lock().is_empty() {
                                let changed = reconcile_suppressed_bt(
                                    &backends,
                                    &config_c,
                                    &sessions_c,
                                    &suppressed_bt_c,
                                    &active_usb_macs_c,
                                    &topo_c,
                                    &test_rumble_c,
                                    &bt_audio_test_c,
                                    &cloak_c,
                                    &bt_idle_c,
                                    &dsx_override_c,
                                );
                                if changed && cloak_c.load(Ordering::Acquire) {
                                    let ids = collect_instance_ids(&sessions_c, &suppressed_bt_c);
                                    let _ = hidhide_c.sync_cloaked(true, &ids);
                                }
                            }
                        }
                        recv(fg_rx) -> msg => {
                            let Ok(exe) = msg else { continue; };
                            // Ignore our own window (Windows exe / Linux binary name).
                            if exe.eq_ignore_ascii_case("dsmaster.exe")
                                || exe.eq_ignore_ascii_case("dsmaster")
                            {
                                continue;
                            }
                            {
                                let mut recent = fg_c.lock();
                                recent.retain(|e| e != &exe);
                                recent.insert(0, exe.clone());
                                recent.truncate(RECENT_APPS);
                            }
                            let mut cfg = config_c.lock();
                            if cfg.auto_switch_profiles {
                                if let Some(found) = cfg.profiles.iter().find(|p| p.has_game(&exe)) {
                                    let next_name = found.name.clone();
                                    if cfg.active_profile != next_name {
                                        cfg.active_profile = next_name;
                                        refresh_session_profiles(&cfg, &sessions_c);
                                        topo_c.fetch_add(1, Ordering::Release);
                                    }
                                }
                            }
                        }
                    }
                }
            })?;

        Ok(Self {
            config,
            sessions,
            suppressed_bt,
            active_usb_macs,
            hidhide,
            cloak_enabled,
            bt_idle_disconnect_mins,
            dsx_override,
            dsu_server,
            dsx_server,
            recent_fg_exes,
            topology_version,
            test_rumble,
            bt_audio_test,
            stop_tx: Some(stop_tx),
            manager_thread: Some(manager_thread),
        })
    }

    pub fn trigger_test_rumble(&self, large: u8, small: u8, duration_ms: u16) {
        self.test_rumble.trigger(large, small, duration_ms);
    }

    pub fn trigger_test_bt_speaker(&self) {
        self.bt_audio_test.trigger_speaker();
    }

    pub fn trigger_test_bt_haptics(&self) {
        self.bt_audio_test.trigger_haptics();
    }

    pub fn apply_config(&self, next: &AppConfig) {
        *self.config.lock() = next.clone();
        refresh_session_profiles(next, &self.sessions);
        self.bt_idle_disconnect_mins
            .store(next.bt_idle_disconnect_mins, Ordering::Release);
        self.sync_dsu_server(next.dsu_enabled, next.dsu_port);
        self.sync_dsx_server(next.dsx_udp_enabled, next.dsx_udp_port);
    }

    fn sync_dsu_server(&self, enabled: bool, port: u16) {
        let mut guard = self.dsu_server.lock();
        match (enabled, guard.as_ref().map(|s| s.status().port)) {
            (true, Some(cur_port)) if cur_port == port => {}
            (true, _) => {
                *guard = None;
                *guard = Some(DsuServer::start(port, Arc::clone(&self.sessions)));
            }
            (false, _) => {
                *guard = None;
            }
        }
    }

    fn sync_dsx_server(&self, enabled: bool, port: u16) {
        let mut guard = self.dsx_server.lock();
        match (enabled, guard.as_ref().map(|s| s.status().port)) {
            (true, Some(cur_port)) if cur_port == port => {}
            (true, _) => {
                *guard = None;
                *guard = Some(DsxUdpServer::start(
                    port,
                    Arc::clone(&self.dsx_override),
                    Arc::clone(&self.sessions),
                ));
            }
            (false, _) => {
                *guard = None;
            }
        }
    }

    pub fn dsu_status(&self) -> DsuStatus {
        self.dsu_server
            .lock()
            .as_ref()
            .map(DsuServer::status)
            .unwrap_or_default()
    }

    pub fn dsx_udp_status(&self) -> DsxUdpStatus {
        self.dsx_server
            .lock()
            .as_ref()
            .map(DsxUdpServer::status)
            .unwrap_or_default()
    }

    pub fn clear_dsx_override(&self) {
        if let Some(srv) = self.dsx_server.lock().as_ref() {
            srv.clear_override();
        } else {
            let prev = **self.dsx_override.load();
            self.dsx_override.store(Arc::new(DsxOverrideState {
                active: false,
                generation: prev.generation.wrapping_add(1),
                ..Default::default()
            }));
        }
    }

    pub fn disconnect_bluetooth_mac(&self, mac: [u8; 6]) -> Result<(), String> {
        crate::hid::disconnect_bluetooth_device(mac)
    }

    pub fn active_profile_name(&self) -> String {
        self.config.lock().active_profile.clone()
    }

    /// Apps that recently took focus, most recent first.
    pub fn recent_foreground_exes(&self) -> Vec<String> {
        self.recent_fg_exes.lock().clone()
    }

    pub fn is_cloak_enabled(&self) -> bool {
        self.cloak_enabled.load(Ordering::Acquire)
    }

    pub fn set_cloak_enabled(&self, enabled: bool) -> Result<(), String> {
        let ids = collect_instance_ids(&self.sessions, &self.suppressed_bt);
        self.hidhide
            .sync_cloaked(enabled, &ids)
            .map_err(|e| e.to_string())?;
        self.cloak_enabled.store(enabled, Ordering::Release);
        self.config.lock().cloak_physical = enabled;
        Ok(())
    }

    #[inline]
    pub fn topology_version(&self) -> u64 {
        self.topology_version.load(Ordering::Acquire)
    }

    pub fn telemetry_handles(&self) -> Vec<Arc<SeqLock<TelemetrySnapshot>>> {
        let mut guard = self.sessions.lock();
        guard.retain(|_, h| !h.is_finished());
        guard
            .values()
            .filter(|h| h.telemetry.read().active)
            .map(|h| Arc::clone(&h.telemetry))
            .collect()
    }

    /// Instance id (on Linux the HID sysfs directory) of the controller with `session_id`.
    #[cfg(target_os = "linux")]
    pub fn instance_id_for_session(&self, session_id: u64) -> Option<String> {
        self.sessions
            .lock()
            .values()
            .find(|h| h.telemetry.read().session_id == session_id)
            .map(|h| h.instance_id.clone())
    }

    pub fn shutdown(&mut self) {
        *self.dsu_server.lock() = None;
        *self.dsx_server.lock() = None;
        if let Some(tx) = self.stop_tx.take() {
            let _ = tx.send(());
        }
        if let Some(h) = self.manager_thread.take() {
            let _ = h.join();
        }
        let mut guard = self.sessions.lock();
        for (_, mut session) in guard.drain() {
            session.stop();
        }
        drop(guard);
        self.suppressed_bt.lock().clear();
        self.active_usb_macs.lock().clear();
        let _ = self.hidhide.sync_cloaked(false, &[]);
        self.topology_version.fetch_add(1, Ordering::Release);
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn spawn_bt_disconnect_quiet(mac: [u8; 6]) {
    if mac == [0; 6] {
        return;
    }
    let _ = thread::Builder::new()
        .name("ds-bt-drop".to_owned())
        .spawn(move || {
            let _ = crate::hid::disconnect_bluetooth_device_quiet(mac);
        });
}

fn resolve_usb_mac(device: &DualSenseDevice) -> [u8; 6] {
    device
        .read_feature_pairing_mac()
        .or_else(|| {
            thread::sleep(Duration::from_millis(25));
            device.read_feature_pairing_mac()
        })
        .unwrap_or([0; 6])
}

fn sort_devices_usb_first(devices: &mut [DeviceInfo]) {
    devices.sort_by_key(|d| match d.transport {
        Transport::Usb => 0u8,
        Transport::Bluetooth => 1u8,
    });
}

fn has_live_usb_mac(
    sessions: &Arc<Mutex<HashMap<String, ControllerSessionHandle>>>,
    mac: [u8; 6],
) -> bool {
    if mac == [0; 6] {
        return false;
    }
    sessions
        .lock()
        .values()
        .any(|h| !h.is_finished() && h.transport() == Transport::Usb && h.mac_address() == mac)
}

fn suppressed_bt_keys_to_restore(
    suppressed: &HashMap<String, DeviceInfo>,
    active_usb_macs: &HashSet<[u8; 6]>,
) -> Vec<String> {
    suppressed
        .iter()
        .filter(|(_, info)| match info.mac_address {
            Some(mac) if mac != [0; 6] => !active_usb_macs.contains(&mac),
            _ => true,
        })
        .map(|(k, _)| k.clone())
        .collect()
}

fn collect_instance_ids(
    sessions: &Arc<Mutex<HashMap<String, ControllerSessionHandle>>>,
    suppressed_bt: &Arc<Mutex<HashMap<String, DeviceInfo>>>,
) -> Vec<String> {
    let mut ids: Vec<String> = sessions
        .lock()
        .values()
        .map(|h| h.instance_id.clone())
        .filter(|id| !id.is_empty())
        .collect();
    ids.extend(
        suppressed_bt
            .lock()
            .values()
            .map(|d| d.instance_id.clone())
            .filter(|id| !id.is_empty()),
    );
    ids
}

/// Points every live controller at the profile the config gives it (pinned or active).
fn refresh_session_profiles(
    cfg: &AppConfig,
    sessions: &Mutex<HashMap<String, ControllerSessionHandle>>,
) {
    for h in sessions.lock().values() {
        let next = cfg.settings_for(h.mac_address());
        if **h.profile.load() != next {
            h.profile.store(Arc::new(next));
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn reconcile_suppressed_bt(
    backends: &EmuBackends,
    config: &Arc<Mutex<AppConfig>>,
    sessions: &Arc<Mutex<HashMap<String, ControllerSessionHandle>>>,
    suppressed_bt: &Arc<Mutex<HashMap<String, DeviceInfo>>>,
    active_usb_macs: &Arc<Mutex<HashMap<u64, [u8; 6]>>>,
    topology_version: &Arc<AtomicU64>,
    test_rumble: &Arc<TestRumbleSignal>,
    bt_audio_test: &Arc<BtAudioTestSignal>,
    cloak_enabled: &Arc<AtomicBool>,
    bt_idle_disconnect_mins: &Arc<AtomicU16>,
    dsx_override: &Arc<ArcSwap<DsxOverrideState>>,
) -> bool {
    let mut changed = false;
    let active_usb_set: HashSet<[u8; 6]> = {
        let mut guard = sessions.lock();
        let before = guard.len();
        guard.retain(|_, h| !h.is_finished());
        if guard.len() != before {
            topology_version.fetch_add(1, Ordering::Release);
            changed = true;
        }
        guard
            .values()
            .filter(|h| h.transport() == Transport::Usb)
            .map(ControllerSessionHandle::mac_address)
            .filter(|&mac| mac != [0; 6])
            .collect()
    };

    let to_restore: Vec<(String, DeviceInfo)> = {
        let mut guard = suppressed_bt.lock();
        let keys = suppressed_bt_keys_to_restore(&guard, &active_usb_set);
        let mut out = Vec::with_capacity(keys.len());
        for k in keys {
            if let Some(info) = guard.remove(&k) {
                out.push((k, info));
            }
        }
        out
    };

    for (bt_key, bt_info) in to_restore {
        changed = true;
        if sessions.lock().contains_key(&bt_key) {
            continue;
        }
        if let Some(fresh_info) = inspect_hid_path(&bt_info.device_path) {
            try_attach_device(
                fresh_info,
                backends,
                config,
                sessions,
                suppressed_bt,
                active_usb_macs,
                topology_version,
                test_rumble,
                bt_audio_test,
                cloak_enabled,
                bt_idle_disconnect_mins,
                dsx_override,
            );
        }
    }

    changed
}

#[allow(clippy::too_many_arguments)]
fn try_attach_device(
    info: DeviceInfo,
    backends: &EmuBackends,
    config: &Arc<Mutex<AppConfig>>,
    sessions: &Arc<Mutex<HashMap<String, ControllerSessionHandle>>>,
    suppressed_bt: &Arc<Mutex<HashMap<String, DeviceInfo>>>,
    active_usb_macs: &Arc<Mutex<HashMap<u64, [u8; 6]>>>,
    topology_version: &Arc<AtomicU64>,
    test_rumble: &Arc<TestRumbleSignal>,
    bt_audio_test: &Arc<BtAudioTestSignal>,
    cloak_enabled: &Arc<AtomicBool>,
    bt_idle_disconnect_mins: &Arc<AtomicU16>,
    dsx_override: &Arc<ArcSwap<DsxOverrideState>>,
) {
    let key = info.device_path.to_ascii_lowercase();
    if info.transport == Transport::Bluetooth {
        let candidate_mac = info.mac_address.unwrap_or([0; 6]);
        if candidate_mac != [0; 6] && has_live_usb_mac(sessions, candidate_mac) {
            info!(
                path = %info.device_path,
                "Suppressing duplicate Bluetooth device because USB is active for the same controller"
            );
            suppressed_bt.lock().insert(key, info);
            spawn_bt_disconnect_quiet(candidate_mac);
            return;
        }

        match DualSenseDevice::open(info) {
            Ok(device) => {
                let bt_mac = if candidate_mac != [0; 6] {
                    candidate_mac
                } else {
                    device.read_feature_pairing_mac().unwrap_or([0; 6])
                };
                if bt_mac != [0; 6] && has_live_usb_mac(sessions, bt_mac) {
                    let mut parked = device.info().clone();
                    parked.mac_address = Some(bt_mac);
                    drop(device);
                    info!(
                        path = %parked.device_path,
                        "Suppressing duplicate Bluetooth device because USB is active for the same controller"
                    );
                    suppressed_bt.lock().insert(key, parked);
                    spawn_bt_disconnect_quiet(bt_mac);
                    return;
                }
                suppressed_bt.lock().remove(&key);
                match ControllerSessionHandle::spawn(
                    device,
                    bt_mac,
                    backends.clone(),
                    Arc::new(ArcSwap::from_pointee(config.lock().settings_for(bt_mac))),
                    Arc::clone(topology_version),
                    Arc::clone(test_rumble),
                    Arc::clone(bt_audio_test),
                    Arc::clone(cloak_enabled),
                    Arc::clone(bt_idle_disconnect_mins),
                    Arc::clone(dsx_override),
                    Arc::clone(active_usb_macs),
                ) {
                    Ok(handle) => {
                        sessions.lock().insert(key, handle);
                        topology_version.fetch_add(1, Ordering::Release);
                    }
                    Err(e) => warn!(error = %e, "Failed to spawn controller session"),
                }
            }
            Err(e) => info!(error = %e, "Skipping DualSense device open"),
        }
        return;
    }

    match DualSenseDevice::open(info) {
        Ok(device) => {
            let usb_mac = resolve_usb_mac(&device);
            if usb_mac != [0; 6] {
                let superseded: Vec<(String, ControllerSessionHandle)> = {
                    let mut guard = sessions.lock();
                    let bt_keys: Vec<String> = guard
                        .iter()
                        .filter(|(_, h)| {
                            h.transport() == Transport::Bluetooth && h.mac_address() == usb_mac
                        })
                        .map(|(k, _)| k.clone())
                        .collect();
                    let mut removed = Vec::with_capacity(bt_keys.len());
                    for k in bt_keys {
                        if let Some(h) = guard.remove(&k) {
                            removed.push((k, h));
                        }
                    }
                    removed
                };
                let had_superseded = !superseded.is_empty();
                for (bt_key, mut bt_handle) in superseded {
                    let mut bt_info = bt_handle.device_info.clone();
                    bt_info.mac_address = Some(usb_mac);
                    bt_handle.stop();
                    info!(
                        path = %bt_info.device_path,
                        "Suppressed Bluetooth session in favor of USB connection for the same controller"
                    );
                    suppressed_bt.lock().insert(bt_key, bt_info);
                }
                let has_parked_bt = had_superseded
                    || suppressed_bt
                        .lock()
                        .values()
                        .any(|d| d.mac_address == Some(usb_mac));
                if has_parked_bt {
                    spawn_bt_disconnect_quiet(usb_mac);
                }
            }

            match ControllerSessionHandle::spawn(
                device,
                usb_mac,
                backends.clone(),
                Arc::new(ArcSwap::from_pointee(config.lock().settings_for(usb_mac))),
                Arc::clone(topology_version),
                Arc::clone(test_rumble),
                Arc::clone(bt_audio_test),
                Arc::clone(cloak_enabled),
                Arc::clone(bt_idle_disconnect_mins),
                Arc::clone(dsx_override),
                Arc::clone(active_usb_macs),
            ) {
                Ok(handle) => {
                    sessions.lock().insert(key, handle);
                    topology_version.fetch_add(1, Ordering::Release);
                }
                Err(e) => warn!(error = %e, "Failed to spawn controller session"),
            }
        }
        Err(e) => info!(error = %e, "Skipping DualSense device open"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dummy_device(path: &str, transport: Transport, mac: Option<[u8; 6]>) -> DeviceInfo {
        DeviceInfo {
            device_path: path.to_owned(),
            instance_id: format!("INST\\{path}"),
            product_id: 0x0CE6,
            is_edge: false,
            transport,
            mac_address: mac,
            input_report_len: if transport == Transport::Bluetooth { 78 } else { 64 },
            output_report_len: if transport == Transport::Bluetooth { 78 } else { 48 },
            feature_report_len: 64,
        }
    }

    #[test]
    fn sort_devices_usb_first_orders_usb_before_bluetooth() {
        let mut devices = vec![
            dummy_device("bt-1", Transport::Bluetooth, Some([1, 2, 3, 4, 5, 6])),
            dummy_device("usb-1", Transport::Usb, None),
            dummy_device("bt-2", Transport::Bluetooth, Some([6, 5, 4, 3, 2, 1])),
            dummy_device("usb-2", Transport::Usb, None),
        ];
        sort_devices_usb_first(&mut devices);
        assert_eq!(devices[0].transport, Transport::Usb);
        assert_eq!(devices[1].transport, Transport::Usb);
        assert_eq!(devices[2].transport, Transport::Bluetooth);
        assert_eq!(devices[3].transport, Transport::Bluetooth);
    }

    #[test]
    fn suppressed_bt_keys_to_restore_restores_only_unmatched_macs() {
        let mac_a = [0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0x01];
        let mac_b = [0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0x02];

        let mut suppressed = HashMap::new();
        suppressed.insert(
            "bt-a".to_owned(),
            dummy_device("bt-a", Transport::Bluetooth, Some(mac_a)),
        );
        suppressed.insert(
            "bt-b".to_owned(),
            dummy_device("bt-b", Transport::Bluetooth, Some(mac_b)),
        );
        suppressed.insert(
            "bt-unknown".to_owned(),
            dummy_device("bt-unknown", Transport::Bluetooth, None),
        );

        let mut active_usb = HashSet::new();
        active_usb.insert(mac_a);

        let mut to_restore = suppressed_bt_keys_to_restore(&suppressed, &active_usb);
        to_restore.sort();
        assert_eq!(to_restore, vec!["bt-b".to_owned(), "bt-unknown".to_owned()]);

        active_usb.clear();
        let mut all_restore = suppressed_bt_keys_to_restore(&suppressed, &active_usb);
        all_restore.sort();
        assert_eq!(
            all_restore,
            vec!["bt-a".to_owned(), "bt-b".to_owned(), "bt-unknown".to_owned()]
        );
    }
}
