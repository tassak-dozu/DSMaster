//! Physical-controller cloaking on Linux (the counterpart of HidHide on Windows).
//!
//! Mechanism: an exclusive `EVIOCGRAB` on every evdev node the kernel's `hid-playstation`
//! driver created for the physical controller (gamepad, motion sensors and touchpad). While
//! DSMaster holds the grab, input events are delivered only to DSMaster's (unread) handle, so
//! games, joydev (`/dev/input/js*`), mousedev and the desktop see nothing from the physical
//! pad and only the virtual controller remains visible. The nodes are found from the HID
//! device's sysfs directory carried in `DeviceInfo::instance_id`
//! (`<instance_id>/input/input*/event*`), and the file descriptors are kept open for as long
//! as cloaking is enabled; closing them (disable / `Drop`) releases the grab.
//!
//! Limitations: `EVIOCGRAB` only affects evdev consumers. Applications that read the
//! controller's **hidraw** node directly — Steam Input, SDL's HIDAPI driver (many native
//! games), Wine/Proton's `winebus` hidraw backend for PlayStation pads, browsers using WebHID —
//! still see the physical controller. Users should disable those per-application (e.g.
//! `SDL_JOYSTICK_HIDAPI_PS5=0`, Steam's "PlayStation Controller Support" off) when relying on
//! cloaking. Grabbing requires read access to the evdev nodes, which DSMaster's udev rules
//! (`70-dsmaster.rules`) grant via `uaccess`.
//!
//! Virtual devices are never grabbed: instance ids belonging to DSMaster's own virtual
//! controllers (UHID, `phys = "dsmaster-virtual"`, `DSMASTER-VDS` serials, dynamic registry)
//! are filtered out before any node is touched.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use thiserror::Error;
use tracing::{debug, info, warn};

use crate::hid::enumerate::is_virtual_dualsense_instance;
use crate::hid::enumerate::sys::{SYSFS_ROOT, is_virtual_hid_device, read_hid_uevent};
use crate::hid::linux_sys::{EVIOCGRAB, EventFd, Inotify, InotifyBuf, open_raw, poll_fds, pollfd};

const INPUT_DEV_ROOT: &str = "/dev/input";
/// Coalescing delay after `/dev/input` changes before re-scanning (udev applies ACLs in bursts).
const RESCAN_DEBOUNCE: Duration = Duration::from_millis(50);

#[derive(Debug, Error)]
pub enum CloakError {
    #[error("controller cloaking is unavailable (no /dev/input)")]
    DriverNotFound,
    #[error(
        "permission denied grabbing the controller's input devices (code {0}); install DSMaster's udev rules"
    )]
    AccessDenied(u32),
    #[error("OS error in {0}: code {1}")]
    Os(&'static str, u32),
}

struct Roots {
    sysfs: PathBuf,
    input_dev: PathBuf,
}

/// One held evdev grab.
struct Grab {
    instance_id: String,
    rdev: libc::dev_t,
    _fd: OwnedFd,
}

#[derive(Default)]
struct CloakState {
    enabled: bool,
    /// Instance ids (sysfs HID device dirs) that should currently be cloaked.
    desired: Vec<String>,
    /// Held grabs keyed by evdev node name (`eventN`).
    grabs: HashMap<String, Grab>,
    /// `(eventN, errno)` failures already logged, to log each problem once.
    warned: HashSet<(String, i32)>,
}

struct Shared {
    roots: Roots,
    state: Mutex<CloakState>,
}

/// Summary of one re-scan.
#[derive(Default)]
struct ScanResult {
    grabbed_new: usize,
    failures: Vec<(&'static str, i32)>,
}

pub struct HidHideManager {
    shared: Arc<Shared>,
    watcher: Mutex<Option<NodeWatcher>>,
}

impl HidHideManager {
    pub fn new() -> Self {
        Self::with_roots(PathBuf::from(SYSFS_ROOT), PathBuf::from(INPUT_DEV_ROOT))
    }

    fn with_roots(sysfs: PathBuf, input_dev: PathBuf) -> Self {
        Self {
            shared: Arc::new(Shared {
                roots: Roots { sysfs, input_dev },
                state: Mutex::new(CloakState::default()),
            }),
            watcher: Mutex::new(None),
        }
    }

    /// Cloaking needs only a usable `/dev/input` (evdev); per-node access is checked at grab
    /// time and reported through [`HidHideManager::sync_cloaked`].
    /// Full controller access (cloaking every evdev node, touchpad takeover) needs DSMaster's
    /// udev rules: without them only the joystick node is usually accessible, so the UI keeps
    /// offering the permission setup until the rules are installed.
    pub fn is_available() -> bool {
        input_dir_usable() && crate::drivers::device_rules_installed()
    }

    /// Grabs (enabled) or releases (disabled) the evdev nodes of `physical_instance_ids`.
    ///
    /// Idempotent and cheap: each call re-scans the controllers' evdev children (a few sysfs
    /// directory reads), grabs nodes not yet held and drops grabs of nodes that disappeared or
    /// whose controller is no longer listed. Returns an error only if not a single node of the
    /// listed controllers could be grabbed; when that happens while switching cloaking on, the
    /// manager stays disabled.
    pub fn sync_cloaked(
        &self,
        enabled: bool,
        physical_instance_ids: &[String],
    ) -> Result<(), CloakError> {
        if !enabled {
            self.stop_watcher();
            let mut st = self.shared.state.lock();
            if st.enabled || !st.grabs.is_empty() {
                let n = st.grabs.len();
                st.grabs.clear();
                st.desired.clear();
                st.enabled = false;
                if n > 0 {
                    info!(
                        nodes = n,
                        "Released controller evdev grabs (cloak disabled)"
                    );
                }
            }
            return Ok(());
        }

        if !self.shared.roots.input_dev.is_dir() {
            return Err(CloakError::DriverNotFound);
        }
        let desired =
            filter_cloakable_instance_ids(&self.shared.roots.sysfs, physical_instance_ids);
        let result = {
            let mut st = self.shared.state.lock();
            let was_enabled = st.enabled;
            st.enabled = true;
            st.desired = desired;
            let res = rescan(&self.shared.roots, &mut st);
            if st.grabs.is_empty() && !res.failures.is_empty() {
                let (op, code) = res.failures[0];
                if !was_enabled {
                    st.enabled = false;
                    st.desired.clear();
                }
                Err(if code == libc::EACCES || code == libc::EPERM {
                    CloakError::AccessDenied(code as u32)
                } else {
                    CloakError::Os(op, code as u32)
                })
            } else {
                Ok(())
            }
        };
        if self.shared.state.lock().enabled {
            self.ensure_watcher();
        }
        result
    }

    fn ensure_watcher(&self) {
        let mut w = self.watcher.lock();
        if w.is_none() {
            match NodeWatcher::start(Arc::clone(&self.shared)) {
                Ok(nw) => *w = Some(nw),
                Err(e) => {
                    debug!(error = %e, "evdev node watcher unavailable; late nodes are grabbed on the next sync")
                }
            }
        }
    }

    fn stop_watcher(&self) {
        // Dropping the watcher signals and joins its thread.
        let _ = self.watcher.lock().take();
    }
}

impl Drop for HidHideManager {
    fn drop(&mut self) {
        let _ = self.sync_cloaked(false, &[]);
    }
}

/// Returns `true` if `instance_id` must never be grabbed: empty, not a sysfs path, or a
/// virtual controller (DSMaster's own UHID devices, by identifier or live sysfs attributes).
fn is_virtual_device_instance_in(sysfs_root: &Path, instance_id: &str) -> bool {
    if instance_id.is_empty() || is_virtual_dualsense_instance(instance_id) {
        return true;
    }
    let dir = Path::new(instance_id);
    if !dir.is_absolute() {
        return true;
    }
    match read_hid_uevent(dir) {
        Some(ev) => is_virtual_hid_device(sysfs_root, dir, &ev),
        // Vanished device: nothing to grab, so treating it as non-cloakable is harmless.
        None => true,
    }
}

fn filter_cloakable_instance_ids(sysfs_root: &Path, ids: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(ids.len());
    for id in ids {
        if !out.contains(id) && !is_virtual_device_instance_in(sysfs_root, id) {
            out.push(id.clone());
        }
    }
    out
}

/// Parses a sysfs `dev` attribute (`"13:81\n"`) into a `dev_t`.
fn parse_dev_attr(s: &str) -> Option<libc::dev_t> {
    let (maj, min) = s.trim().split_once(':')?;
    Some(libc::makedev(maj.parse().ok()?, min.parse().ok()?))
}

/// Lists `(eventN, dev_t)` for every evdev child of the HID device directory.
fn list_event_nodes(hid_dir: &Path) -> Vec<(String, libc::dev_t)> {
    let mut out = Vec::new();
    let Ok(inputs) = fs::read_dir(hid_dir.join("input")) else {
        return out;
    };
    for input in inputs.filter_map(|e| e.ok()) {
        let Ok(children) = fs::read_dir(input.path()) else {
            continue;
        };
        for child in children.filter_map(|e| e.ok()) {
            let Ok(name) = child.file_name().into_string() else {
                continue;
            };
            if !is_event_node_name(&name) {
                continue;
            }
            if let Some(rdev) = fs::read_to_string(child.path().join("dev"))
                .ok()
                .as_deref()
                .and_then(parse_dev_attr)
            {
                out.push((name, rdev));
            }
        }
    }
    out.sort();
    out
}

fn is_event_node_name(name: &str) -> bool {
    name.strip_prefix("event")
        .is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
}

/// Opens `/dev/input/eventN`, verifies it is the expected character device, and grabs it.
fn grab_node(path: &Path, expected_rdev: libc::dev_t) -> Result<OwnedFd, (&'static str, i32)> {
    let fd = open_raw(path, libc::O_RDONLY | libc::O_NONBLOCK)
        .map_err(|e: io::Error| ("open(evdev)", e.raw_os_error().unwrap_or(libc::EIO)))?;
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(fd.as_raw_fd(), &mut st) } != 0 {
        return Err(("fstat(evdev)", crate::hid::linux_sys::errno()));
    }
    if (st.st_mode & libc::S_IFMT) != libc::S_IFCHR || st.st_rdev != expected_rdev {
        // Stale or renumbered node; the next scan will see the right one.
        return Err(("stat(evdev)", libc::ENODEV));
    }
    let one: libc::c_int = 1;
    if unsafe { libc::ioctl(fd.as_raw_fd(), EVIOCGRAB as _, one) } != 0 {
        return Err(("EVIOCGRAB", crate::hid::linux_sys::errno()));
    }
    Ok(fd)
}

fn input_dir_usable() -> bool {
    let p = Path::new(INPUT_DEV_ROOT);
    p.is_dir()
        && crate::hid::linux_sys::path_cstring(p)
            .map(|c| unsafe { libc::access(c.as_ptr(), libc::R_OK | libc::X_OK) } == 0)
            .unwrap_or(false)
}

/// `dev_t`s of touchpad evdev nodes currently held by a [`TouchpadGrab`]; the cloak treats
/// them as already grabbed instead of failing with `EBUSY`.
static TOUCHPAD_HELD: Mutex<Vec<libc::dev_t>> = Mutex::new(Vec::new());
static TOUCHPAD_ACCESS_HINT_LOGGED: AtomicBool = AtomicBool::new(false);
/// Retry cadence while the touchpad isn't held: fast at first (udev may create the node or
/// apply its ACL slightly after the hidraw node), then slowly for the rest of the session so
/// permissions installed later (in-app setup) take effect without reconnecting.
const TOUCHPAD_GRAB_FAST_FOR: Duration = Duration::from_secs(5);
const TOUCHPAD_GRAB_FAST_EVERY: Duration = Duration::from_millis(250);
const TOUCHPAD_GRAB_SLOW_EVERY: Duration = Duration::from_secs(2);

/// Exclusive hold on a physical controller's touchpad evdev node(s) for the lifetime of its
/// controller session.
///
/// Linux's `hid-playstation` exposes the DualSense touchpad as a regular touchpad, so the
/// desktop (libinput) moves the cursor with it. On Windows the touchpad does nothing unless
/// DSMaster's own *Touchpad Mouse* is enabled; grabbing the node restores that behaviour
/// (DSMaster still reads the touchpad from the HID reports).
pub struct TouchpadGrab {
    held: Arc<Mutex<Vec<(libc::dev_t, OwnedFd)>>>,
    stop: Arc<AtomicBool>,
    retry: Option<JoinHandle<()>>,
}

impl TouchpadGrab {
    /// Grabs the touchpad node(s) of the HID device at sysfs path `instance_id`, retrying in
    /// the background for a few seconds if the node or its permissions aren't there yet.
    pub fn acquire(instance_id: &str) -> Self {
        let held = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let mut this = Self {
            held: Arc::clone(&held),
            stop: Arc::clone(&stop),
            retry: None,
        };
        let hid_dir = PathBuf::from(instance_id);
        if instance_id.is_empty() || is_virtual_device_instance_in(Path::new(SYSFS_ROOT), instance_id)
        {
            return this;
        }
        if try_grab_touchpads(&hid_dir, &held) {
            return this;
        }
        this.retry = thread::Builder::new()
            .name("ds-touchpad-grab".to_owned())
            .spawn(move || {
                let fast_until = Instant::now() + TOUCHPAD_GRAB_FAST_FOR;
                while !stop.load(Ordering::Acquire) {
                    let step = if Instant::now() < fast_until {
                        TOUCHPAD_GRAB_FAST_EVERY
                    } else {
                        TOUCHPAD_GRAB_SLOW_EVERY
                    };
                    // Sleep in short slices so Drop (session end) never waits long.
                    let wake = Instant::now() + step;
                    while Instant::now() < wake {
                        if stop.load(Ordering::Acquire) {
                            return;
                        }
                        thread::sleep(Duration::from_millis(50));
                    }
                    if try_grab_touchpads(&hid_dir, &held) || !hid_dir.exists() {
                        return;
                    }
                }
            })
            .ok();
        this
    }
}

impl Drop for TouchpadGrab {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.retry.take() {
            let _ = t.join();
        }
        let held = std::mem::take(&mut *self.held.lock());
        if held.is_empty() {
            return;
        }
        TOUCHPAD_HELD
            .lock()
            .retain(|d| !held.iter().any(|(h, _)| h == d));
        // Closing the fds releases the grabs.
        drop(held);
    }
}

/// `(eventN, dev_t)` of the evdev children whose input device is the touchpad.
fn list_touchpad_nodes(hid_dir: &Path) -> Vec<(String, libc::dev_t)> {
    let mut out = Vec::new();
    let Ok(inputs) = fs::read_dir(hid_dir.join("input")) else {
        return out;
    };
    for input in inputs.filter_map(|e| e.ok()) {
        let is_touchpad = fs::read_to_string(input.path().join("name"))
            .is_ok_and(|n| n.trim_end().ends_with("Touchpad"));
        if !is_touchpad {
            continue;
        }
        let Ok(children) = fs::read_dir(input.path()) else {
            continue;
        };
        for child in children.filter_map(|e| e.ok()) {
            let Ok(name) = child.file_name().into_string() else {
                continue;
            };
            if let Some(rdev) = is_event_node_name(&name)
                .then(|| fs::read_to_string(child.path().join("dev")).ok())
                .flatten()
                .as_deref()
                .and_then(parse_dev_attr)
            {
                out.push((name, rdev));
            }
        }
    }
    out
}

/// Grabs every not-yet-held touchpad node; returns `true` once at least one is held.
fn try_grab_touchpads(hid_dir: &Path, held: &Mutex<Vec<(libc::dev_t, OwnedFd)>>) -> bool {
    for (name, rdev) in list_touchpad_nodes(hid_dir) {
        if held.lock().iter().any(|(d, _)| *d == rdev) {
            continue;
        }
        let path = Path::new(INPUT_DEV_ROOT).join(&name);
        match grab_node(&path, rdev) {
            Ok(fd) => {
                debug!(node = %path.display(), "Grabbed controller touchpad (desktop pointer disabled)");
                TOUCHPAD_HELD.lock().push(rdev);
                held.lock().push((rdev, fd));
            }
            Err((_, code)) if code == libc::EACCES || code == libc::EPERM => {
                if !TOUCHPAD_ACCESS_HINT_LOGGED.swap(true, Ordering::AcqRel) {
                    info!(
                        node = %path.display(),
                        "No access to the controller touchpad device, so the desktop keeps using \
                         it as a mouse; run Settings > System permissions > Set up permissions"
                    );
                }
            }
            Err((op, code)) => debug!(node = %path.display(), op, code, "Touchpad grab failed"),
        }
    }
    !held.lock().is_empty()
}

/// Brings held grabs in line with `st.desired` (no-op when disabled).
fn rescan(roots: &Roots, st: &mut CloakState) -> ScanResult {
    let mut res = ScanResult::default();
    if !st.enabled {
        return res;
    }
    let mut present: HashSet<String> = HashSet::new();
    let desired = st.desired.clone();
    for id in &desired {
        for (name, rdev) in list_event_nodes(Path::new(id)) {
            present.insert(name.clone());
            if TOUCHPAD_HELD.lock().contains(&rdev) {
                // Already exclusively held by this process via the session's TouchpadGrab.
                continue;
            }
            if let Some(g) = st.grabs.get(&name) {
                if g.rdev == rdev && g.instance_id == *id {
                    continue;
                }
                st.grabs.remove(&name);
            }
            let path = roots.input_dev.join(&name);
            match grab_node(&path, rdev) {
                Ok(fd) => {
                    st.warned.retain(|(n, _)| n != &name);
                    info!(node = %path.display(), instance_id = %id, "Cloaked physical controller input node (EVIOCGRAB)");
                    st.grabs.insert(
                        name,
                        Grab {
                            instance_id: id.clone(),
                            rdev,
                            _fd: fd,
                        },
                    );
                    res.grabbed_new += 1;
                }
                Err((op, code)) => {
                    if st.warned.insert((name.clone(), code)) {
                        warn!(
                            node = %path.display(),
                            op,
                            code,
                            "Could not cloak physical controller input node"
                        );
                    }
                    res.failures.push((op, code));
                }
            }
        }
    }
    let before = st.grabs.len();
    st.grabs.retain(|name, _| present.contains(name));
    let released = before - st.grabs.len();
    if released > 0 || res.grabbed_new > 0 {
        debug!(
            held = st.grabs.len(),
            new = res.grabbed_new,
            released,
            "Cloak evdev grab set updated"
        );
    }
    res
}

/// Background inotify watcher on `/dev/input` that re-scans when evdev nodes appear or get
/// their ACL after the last sync (e.g. `hid-playstation` creating the motion/touchpad nodes,
/// or udev applying `uaccess` slightly after the hidraw node arrived).
struct NodeWatcher {
    stop: Arc<EventFd>,
    thread: Option<JoinHandle<()>>,
}

impl NodeWatcher {
    fn start(shared: Arc<Shared>) -> io::Result<Self> {
        let inotify = Inotify::new()?;
        inotify.add_watch(
            &shared.roots.input_dev,
            libc::IN_CREATE | libc::IN_ATTRIB | libc::IN_DELETE,
        )?;
        let stop = Arc::new(EventFd::new()?);
        let stop_c = Arc::clone(&stop);
        let thread = thread::Builder::new()
            .name("ds-cloak-watch".to_owned())
            .spawn(move || watch_loop(&shared, &inotify, &stop_c))?;
        Ok(Self {
            stop,
            thread: Some(thread),
        })
    }
}

impl Drop for NodeWatcher {
    fn drop(&mut self) {
        self.stop.signal();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn watch_loop(shared: &Shared, inotify: &Inotify, stop: &EventFd) {
    let mut buf = InotifyBuf::new();
    let mut rescan_at: Option<Instant> = None;
    loop {
        let mut fds = [
            pollfd(inotify.raw(), libc::POLLIN),
            pollfd(stop.raw(), libc::POLLIN),
        ];
        if poll_fds(&mut fds, rescan_at).is_err() || fds[1].revents != 0 {
            return;
        }
        if fds[0].revents & libc::POLLIN != 0 {
            let mut relevant = false;
            inotify.drain_events(&mut buf, |ev| {
                if ev.mask & libc::IN_Q_OVERFLOW != 0
                    || std::str::from_utf8(ev.name).is_ok_and(is_event_node_name)
                {
                    relevant = true;
                }
            });
            if relevant && rescan_at.is_none() {
                rescan_at = Some(Instant::now() + RESCAN_DEBOUNCE);
            }
        } else if fds[0].revents != 0 {
            return;
        }
        if rescan_at.is_some_and(|t| Instant::now() >= t) {
            rescan_at = None;
            let mut st = shared.state.lock();
            if st.enabled && !st.desired.is_empty() {
                let _ = rescan(&shared.roots, &mut st);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hid::enumerate::sys::fake::{FakeHid, TempDir};
    use crate::hid::enumerate::sys::{BUS_BLUETOOTH, BUS_USB, VIRTUAL_PHYS};
    use crate::hid::enumerate::{register_virtual_serial, unregister_virtual_serial};
    use crate::protocol::{DUALSENSE_PID, HID_REPORT_DESCRIPTOR, SONY_VID};

    fn usb(hidraw: u32, events: &'static [(u32, u32)]) -> FakeHid<'static> {
        FakeHid {
            parent: "devices/pci0000:00/0000:00:14.0/usb1/1-2/1-2:1.3",
            bus: BUS_USB,
            vendor: SONY_VID,
            product: DUALSENSE_PID,
            seq: hidraw as u16,
            phys: "usb-0000:00:14.0-2/input3",
            uniq: "",
            descriptor: HID_REPORT_DESCRIPTOR,
            hidraw,
            events,
        }
    }

    #[test]
    fn dev_attr_and_event_names() {
        assert_eq!(parse_dev_attr("13:81\n"), Some(libc::makedev(13, 81)));
        assert_eq!(parse_dev_attr("x:1"), None);
        assert!(is_event_node_name("event17"));
        assert!(!is_event_node_name("event"));
        assert!(!is_event_node_name("js0"));
        assert!(!is_event_node_name("mouse2"));
    }

    #[test]
    fn evdev_children_are_listed_from_sysfs() {
        let tmp = TempDir::new("cloak-list");
        let dir = usb(3, &[(40, 10), (41, 11), (42, 12)]).create(tmp.path());
        // A js node next to event10 must not be listed.
        fs::create_dir_all(dir.join("input/input40/js0")).unwrap();
        let nodes = list_event_nodes(&dir);
        assert_eq!(
            nodes,
            vec![
                ("event10".to_owned(), libc::makedev(13, 74)),
                ("event11".to_owned(), libc::makedev(13, 75)),
                ("event12".to_owned(), libc::makedev(13, 76)),
            ]
        );
        assert!(list_event_nodes(&tmp.path().join("missing")).is_empty());
    }

    #[test]
    fn virtual_and_invalid_instances_are_never_cloaked() {
        let tmp = TempDir::new("cloak-filter");
        let root = tmp.path();
        let phys = usb(3, &[(40, 10)])
            .create(root)
            .to_string_lossy()
            .into_owned();
        let bt_uhid = FakeHid {
            parent: "devices/virtual/misc/uhid",
            bus: BUS_BLUETOOTH,
            uniq: "a1:b2:c3:d4:e5:f6",
            phys: "00:11:22:33:44:55",
            ..usb(4, &[])
        }
        .create(root)
        .to_string_lossy()
        .into_owned();
        let vds = FakeHid {
            parent: "devices/virtual/misc/uhid",
            phys: VIRTUAL_PHYS,
            uniq: "DSMASTER-VDS-01",
            ..usb(5, &[(50, 20)])
        }
        .create(root)
        .to_string_lossy()
        .into_owned();
        let dyn_serial = FakeHid {
            uniq: "CLOAK-LINUX-DYN-5",
            ..usb(6, &[])
        }
        .create(root)
        .to_string_lossy()
        .into_owned();

        register_virtual_serial("CLOAK-LINUX-DYN-5");
        let ids = vec![
            phys.clone(),
            phys.clone(),
            bt_uhid.clone(),
            vds,
            dyn_serial,
            String::new(),
            "relative/path".to_owned(),
            root.join("devices/gone").to_string_lossy().into_owned(),
        ];
        let filtered = filter_cloakable_instance_ids(root, &ids);
        unregister_virtual_serial("CLOAK-LINUX-DYN-5");
        assert_eq!(filtered, vec![phys, bt_uhid]);
    }

    #[test]
    fn failed_grabs_report_errors_and_roll_back_initial_enable() {
        let sys = TempDir::new("cloak-sys");
        let input = TempDir::new("cloak-input");
        let dir = usb(3, &[(40, 10)]).create(sys.path());
        // Regular file instead of a character device: the grab must be refused.
        fs::write(input.path().join("event10"), b"").unwrap();

        let mgr = HidHideManager::with_roots(sys.path().to_path_buf(), input.path().to_path_buf());
        let ids = vec![dir.to_string_lossy().into_owned()];
        assert!(mgr.sync_cloaked(true, &ids).is_err());
        {
            let st = mgr.shared.state.lock();
            assert!(
                !st.enabled,
                "failed initial enable must leave cloak disabled"
            );
            assert!(st.grabs.is_empty());
        }
        assert!(mgr.watcher.lock().is_none());

        // No evdev nodes yet (controller still initialising): enable succeeds and stays armed.
        let bare = usb(7, &[]).create(sys.path());
        let bare_ids = vec![bare.to_string_lossy().into_owned()];
        mgr.sync_cloaked(true, &bare_ids).unwrap();
        assert!(mgr.shared.state.lock().enabled);
        assert!(mgr.watcher.lock().is_some());

        // Topology sync while enabled keeps the manager enabled even if a grab fails.
        assert!(mgr.sync_cloaked(true, &ids).is_err());
        assert!(mgr.shared.state.lock().enabled);

        mgr.sync_cloaked(false, &[]).unwrap();
        assert!(!mgr.shared.state.lock().enabled);
        assert!(mgr.watcher.lock().is_none());
        // Disabling twice is a cheap no-op.
        mgr.sync_cloaked(false, &[]).unwrap();
    }

    #[test]
    fn is_available_needs_dev_input_and_rules() {
        assert_eq!(input_dir_usable(), Path::new("/dev/input").is_dir());
        assert_eq!(
            HidHideManager::is_available(),
            input_dir_usable() && crate::drivers::device_rules_installed()
        );
    }
}
