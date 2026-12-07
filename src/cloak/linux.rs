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
//! controller's **hidraw** node directly (Steam Input, SDL's HIDAPI driver, Wine/Proton's
//! hidraw backend, WebHID) still see the physical controller. Grabbing needs read access to
//! the evdev nodes, which DSMaster's udev rules (`70-dsmaster.rules`) grant via `uaccess`.
//! DSMaster's own virtual controllers are never grabbed.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use thiserror::Error;
use tracing::{debug, info, warn};

use crate::hid::enumerate::is_virtual_dualsense_instance;
use crate::hid::enumerate::sys::{SYSFS_ROOT, is_virtual_instance_in};
use crate::hid::linux_sys::{
    EVIOCGRAB, EventFd, Inotify, StoppableThread, errno, open_raw, path_cstring, poll_fds, pollfd,
};

const INPUT_DEV_ROOT: &str = "/dev/input";
/// Coalescing delay after `/dev/input` changes before re-scanning (udev applies ACLs in bursts).
const RESCAN_DEBOUNCE: Duration = Duration::from_millis(50);

/// Shown in the UI after "Cloak error: ".
#[derive(Debug, Error)]
pub enum CloakError {
    #[error("hiding controllers isn't supported on this system (/dev/input is missing)")]
    DriverNotFound,
    #[error(
        "no permission to hide the controller; run Settings > System permissions > Set up permissions"
    )]
    AccessDenied,
    #[error("another program has exclusive access to the controller's input devices")]
    Busy,
    #[error("couldn't hide the controller ({op}: {})", io::Error::from_raw_os_error(*code))]
    Os { op: &'static str, code: i32 },
}

impl CloakError {
    fn from_errno(op: &'static str, code: i32) -> Self {
        match code {
            libc::EACCES | libc::EPERM => Self::AccessDenied,
            libc::EBUSY => Self::Busy,
            _ => Self::Os { op, code },
        }
    }
}

struct Roots {
    sysfs: PathBuf,
    input_dev: PathBuf,
}

/// One held evdev grab.
struct Grab {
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

pub struct HidHideManager {
    shared: Arc<Shared>,
    /// Re-scans when evdev nodes appear or get their ACL after the last sync.
    watcher: Mutex<Option<StoppableThread>>,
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

    /// Needs `/dev/input` plus DSMaster's udev rules: without them usually only the joystick
    /// node is accessible, so the UI keeps offering the permission setup until installed.
    pub fn is_available() -> bool {
        input_dir_usable() && crate::drivers::device_rules_installed()
    }

    /// Grabs (enabled) or releases (disabled) the evdev nodes of `physical_instance_ids`.
    ///
    /// Idempotent and cheap: re-scans the controllers' evdev children, grabs nodes not yet held
    /// and drops grabs of nodes that disappeared. Returns an error only if not a single node
    /// could be grabbed; when that happens while switching cloaking on, it stays disabled.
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
            match rescan(&self.shared.roots, &mut st) {
                Some((op, code)) if st.grabs.is_empty() => {
                    if !was_enabled {
                        st.enabled = false;
                        st.desired.clear();
                    }
                    Err(CloakError::from_errno(op, code))
                }
                _ => Ok(()),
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
            let shared = Arc::clone(&self.shared);
            match Inotify::watch_dir(&shared.roots.input_dev).and_then(|inotify| {
                StoppableThread::spawn("ds-cloak-watch", move |stop| {
                    watch_loop(&shared, inotify, stop)
                })
            }) {
                Ok(t) => *w = Some(t),
                Err(e) => {
                    debug!(error = %e, "evdev node watcher unavailable; late nodes are grabbed on the next sync")
                }
            }
        }
    }

    fn stop_watcher(&self) {
        let _ = self.watcher.lock().take();
    }
}

impl Drop for HidHideManager {
    fn drop(&mut self) {
        let _ = self.sync_cloaked(false, &[]);
    }
}

/// Returns `true` if `instance_id` must never be grabbed: not a sysfs path, gone, or one of
/// DSMaster's own virtual controllers.
fn is_uncloakable_instance(sysfs_root: &Path, instance_id: &str) -> bool {
    !Path::new(instance_id).is_absolute()
        || is_virtual_instance_in(sysfs_root, instance_id).unwrap_or(true)
}

fn filter_cloakable_instance_ids(sysfs_root: &Path, ids: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(ids.len());
    for id in ids {
        if !out.contains(id) && !is_uncloakable_instance(sysfs_root, id) {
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

/// Lists `(eventN, dev_t)` for the evdev children of the HID device directory (only those of
/// the touchpad input device with `touchpad_only`).
fn list_event_nodes(hid_dir: &Path, touchpad_only: bool) -> Vec<(String, libc::dev_t)> {
    let mut out = Vec::new();
    let Ok(inputs) = fs::read_dir(hid_dir.join("input")) else {
        return out;
    };
    for input in inputs.filter_map(|e| e.ok()) {
        if touchpad_only
            && !fs::read_to_string(input.path().join("name"))
                .is_ok_and(|n| n.trim_end().ends_with("Touchpad"))
        {
            continue;
        }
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
        .map_err(|e| ("open", e.raw_os_error().unwrap_or(libc::EIO)))?;
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(fd.as_raw_fd(), &mut st) } != 0 {
        return Err(("stat", errno()));
    }
    if (st.st_mode & libc::S_IFMT) != libc::S_IFCHR || st.st_rdev != expected_rdev {
        // Stale or renumbered node; the next scan will see the right one.
        return Err(("stat", libc::ENODEV));
    }
    let one: libc::c_int = 1;
    if unsafe { libc::ioctl(fd.as_raw_fd(), EVIOCGRAB as _, one) } != 0 {
        return Err(("grab", errno()));
    }
    Ok(fd)
}

fn input_dir_usable() -> bool {
    let p = Path::new(INPUT_DEV_ROOT);
    p.is_dir()
        && path_cstring(p)
            .map(|c| unsafe { libc::access(c.as_ptr(), libc::R_OK | libc::X_OK) } == 0)
            .unwrap_or(false)
}

/// `dev_t`s of touchpad evdev nodes currently held by a [`TouchpadGrab`]; the cloak treats
/// them as already grabbed instead of failing with `EBUSY`.
static TOUCHPAD_HELD: Mutex<Vec<libc::dev_t>> = Mutex::new(Vec::new());
static TOUCHPAD_ACCESS_HINT_LOGGED: AtomicBool = AtomicBool::new(false);
/// Retry cadence while the touchpad isn't held: fast at first (udev may create the node or
/// apply its ACL slightly after the hidraw node), then slowly for the rest of the session so
/// permissions installed later (in-app setup) take effect without reconnecting. Failures are
/// only reported once the fast phase is over.
const TOUCHPAD_GRAB_FAST_FOR: Duration = Duration::from_secs(5);
const TOUCHPAD_GRAB_FAST_EVERY: Duration = Duration::from_millis(250);
const TOUCHPAD_GRAB_SLOW_EVERY: Duration = Duration::from_secs(2);

type HeldTouchpads = Arc<Mutex<Vec<(libc::dev_t, OwnedFd)>>>;

/// Exclusive hold on a physical controller's touchpad evdev node(s) for the lifetime of its
/// controller session.
///
/// Linux's `hid-playstation` exposes the DualSense touchpad as a regular touchpad, so the
/// desktop (libinput) moves the cursor with it. On Windows the touchpad does nothing unless
/// DSMaster's own *Touchpad Mouse* is enabled; grabbing the node restores that behaviour
/// (DSMaster still reads the touchpad from the HID reports).
pub struct TouchpadGrab {
    held: HeldTouchpads,
    /// Background retry while nothing is held yet.
    _retry: Option<StoppableThread>,
}

impl TouchpadGrab {
    /// Grabs the touchpad node(s) of the HID device at sysfs path `instance_id`, retrying in
    /// the background while the node or its permissions aren't there yet.
    pub fn acquire(instance_id: &str) -> Self {
        let held: HeldTouchpads = Arc::default();
        let hid_dir = PathBuf::from(instance_id);
        if !hid_dir.is_absolute()
            || is_virtual_dualsense_instance(instance_id)
            || try_grab_touchpads(&hid_dir, &held).is_ok()
        {
            return Self { held, _retry: None };
        }
        let held_c = Arc::clone(&held);
        let retry = StoppableThread::spawn("ds-touchpad-grab", move |stop| {
            let fast_until = Instant::now() + TOUCHPAD_GRAB_FAST_FOR;
            let mut logged = false;
            loop {
                let fast = Instant::now() < fast_until;
                let step = if fast {
                    TOUCHPAD_GRAB_FAST_EVERY
                } else {
                    TOUCHPAD_GRAB_SLOW_EVERY
                };
                let mut fds = [pollfd(stop.raw(), libc::POLLIN)];
                if !matches!(poll_fds(&mut fds, Some(Instant::now() + step)), Ok(0)) {
                    return; // stopped (session ended) or poll failed
                }
                let code = match try_grab_touchpads(&hid_dir, &held_c) {
                    Ok(()) => return,
                    Err(_) if !hid_dir.exists() => return,
                    Err(code) => code,
                };
                // Explain once the node has had time to appear and get udev's ACL.
                if !fast && !logged {
                    logged = true;
                    log_touchpad_grab_failure(code);
                }
            }
        });
        Self {
            held,
            _retry: retry.ok(),
        }
    }
}

impl Drop for TouchpadGrab {
    fn drop(&mut self) {
        // Stop the retry thread first so it can't grab a node after the cleanup below.
        drop(self._retry.take());
        let held = std::mem::take(&mut *self.held.lock());
        TOUCHPAD_HELD
            .lock()
            .retain(|d| !held.iter().any(|(h, _)| h == d));
        // `held` drops here: closing the fds releases the grabs.
    }
}

fn log_touchpad_grab_failure(code: i32) {
    if code == libc::EACCES || code == libc::EPERM {
        if !TOUCHPAD_ACCESS_HINT_LOGGED.swap(true, Ordering::AcqRel) {
            info!(
                "DSMaster has no permission to take over the controller's touchpad, so the \
                 desktop keeps using it as a mouse; run Settings > System permissions > \
                 Set up permissions"
            );
        }
    } else {
        debug!(error = %io::Error::from_raw_os_error(code), "Controller touchpad not grabbed yet; still retrying");
    }
}

/// Grabs every not-yet-held touchpad node. `Ok` once at least one is held, otherwise the
/// errno of the last failure (`ENOENT` when the touchpad node doesn't exist yet).
fn try_grab_touchpads(hid_dir: &Path, held: &HeldTouchpads) -> Result<(), i32> {
    let mut last_err = libc::ENOENT;
    for (name, rdev) in list_event_nodes(hid_dir, true) {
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
            Err((_, code)) => last_err = code,
        }
    }
    if held.lock().is_empty() {
        Err(last_err)
    } else {
        Ok(())
    }
}

/// Brings held grabs in line with `st.desired` (no-op when disabled). Returns the first grab
/// failure, if any.
fn rescan(roots: &Roots, st: &mut CloakState) -> Option<(&'static str, i32)> {
    if !st.enabled {
        return None;
    }
    let mut first_failure = None;
    let mut present: HashSet<String> = HashSet::new();
    for id in st.desired.clone() {
        for (name, rdev) in list_event_nodes(Path::new(&id), false) {
            present.insert(name.clone());
            if TOUCHPAD_HELD.lock().contains(&rdev) {
                // Already exclusively held by this process via the session's TouchpadGrab.
                continue;
            }
            if st.grabs.get(&name).is_some_and(|g| g.rdev == rdev) {
                continue;
            }
            st.grabs.remove(&name); // stale grab of a renumbered node
            let path = roots.input_dev.join(&name);
            match grab_node(&path, rdev) {
                Ok(fd) => {
                    st.warned.retain(|(n, _)| n != &name);
                    info!(node = %path.display(), instance_id = %id, "Hiding controller input node from other apps");
                    st.grabs.insert(name, Grab { rdev, _fd: fd });
                }
                Err((op, code)) => {
                    if st.warned.insert((name.clone(), code)) {
                        warn!(
                            node = %path.display(),
                            error = %CloakError::from_errno(op, code),
                            "Could not hide physical controller input node"
                        );
                    }
                    first_failure.get_or_insert((op, code));
                }
            }
        }
    }
    st.grabs.retain(|name, _| present.contains(name));
    first_failure
}

/// Re-scans (debounced) whenever `/dev/input` gains, loses or re-permissions an evdev node,
/// e.g. `hid-playstation` creating the motion/touchpad nodes or udev applying `uaccess` late.
fn watch_loop(shared: &Shared, mut inotify: Inotify, stop: &EventFd) {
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
            inotify.drain_events(|ev| {
                relevant |= ev.mask & libc::IN_Q_OVERFLOW != 0
                    || std::str::from_utf8(ev.name).is_ok_and(is_event_node_name);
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
            if !st.desired.is_empty() {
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
        let nodes = list_event_nodes(&dir, false);
        assert_eq!(
            nodes,
            vec![
                ("event10".to_owned(), libc::makedev(13, 74)),
                ("event11".to_owned(), libc::makedev(13, 75)),
                ("event12".to_owned(), libc::makedev(13, 76)),
            ]
        );
        assert!(list_event_nodes(&tmp.path().join("missing"), false).is_empty());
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
}
