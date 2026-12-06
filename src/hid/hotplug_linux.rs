//! HID hot-plug notifications on Linux.
//!
//! Mechanism: inotify on `/dev` (`IN_CREATE | IN_ATTRIB | IN_DELETE`) filtered to `hidraw*`
//! names, rather than a `NETLINK_KOBJECT_UEVENT` socket. Kernel uevents arrive *before* udev
//! has processed the device, so the node may not exist yet and certainly lacks the `uaccess`
//! ACL; listening to udev's own netlink group would require re-implementing libudev's private
//! message framing. Watching `/dev` observes exactly the two things that matter: devtmpfs
//! creating the node (`IN_CREATE`) and udev applying the ACL afterwards (`IN_ATTRIB`, since
//! setting a POSIX ACL changes the inode's xattrs).
//!
//! `Arrived("/dev/hidrawN")` is emitted only for physical DualSense gamepad interfaces (sysfs
//! checked via the enumeration code) and only once the node is openable read/write by this
//! process; until then the node is re-checked on every `IN_ATTRIB` and every 100 ms for up to
//! 2 s. If it never becomes accessible the event is still emitted after the grace period (so
//! the engine logs the open failure), and a later ACL change re-announces it.
//! `Removed("/dev/hidrawN")` is emitted for every hidraw removal, because sysfs is already
//! gone by then and the engine simply ignores unknown paths.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, bounded};
use tracing::{debug, warn};

use super::HidError;
use super::enumerate::sys::{DEV_ROOT, HidrawProbe, SYSFS_ROOT, hidraw_name, probe_hidraw};
use super::linux_sys::{EventFd, Inotify, InotifyBuf, is_read_writable, poll_fds, pollfd};

#[derive(Debug, Clone)]
pub enum HotPlugEvent {
    Arrived(String),
    Removed(String),
}

/// How long a freshly created node may take to become accessible (udev `uaccess` ACL).
const ACCESS_GRACE: Duration = Duration::from_secs(2);
/// Re-check interval for pending nodes, independent of `IN_ATTRIB`.
const RECHECK_INTERVAL: Duration = Duration::from_millis(100);

pub struct HotPlugMonitor {
    rx: Receiver<HotPlugEvent>,
    stop: Option<Arc<EventFd>>,
    thread: Option<JoinHandle<()>>,
}

impl HotPlugMonitor {
    pub fn new() -> Result<Self, HidError> {
        Ok(Self::with_roots(
            PathBuf::from(SYSFS_ROOT),
            PathBuf::from(DEV_ROOT),
        ))
    }

    /// Starts a monitor over custom sysfs / dev roots. Never fails: if inotify is unavailable
    /// the monitor degrades to one that never fires (already-connected controllers still work).
    fn with_roots(sysfs_root: PathBuf, dev_root: PathBuf) -> Self {
        let (tx, rx) = bounded(64);
        match Self::spawn(sysfs_root, dev_root, tx) {
            Ok((stop, thread)) => Self {
                rx,
                stop: Some(stop),
                thread: Some(thread),
            },
            Err(e) => {
                warn!(error = %e, "HID hot-plug monitoring unavailable; reconnect controllers after restarting DSMaster");
                Self {
                    rx,
                    stop: None,
                    thread: None,
                }
            }
        }
    }

    fn spawn(
        sysfs_root: PathBuf,
        dev_root: PathBuf,
        tx: Sender<HotPlugEvent>,
    ) -> std::io::Result<(Arc<EventFd>, JoinHandle<()>)> {
        let inotify = Inotify::new()?;
        inotify.add_watch(
            &dev_root,
            libc::IN_CREATE | libc::IN_ATTRIB | libc::IN_DELETE,
        )?;
        let stop = Arc::new(EventFd::new()?);
        let stop_c = Arc::clone(&stop);
        let thread = thread::Builder::new()
            .name("ds-hotplug".to_owned())
            .spawn(move || {
                let mut w = Watcher {
                    sysfs_root,
                    dev_root,
                    tx,
                    pending: HashMap::new(),
                    announced: HashSet::new(),
                };
                w.run(&inotify, &stop_c);
            })?;
        Ok((stop, thread))
    }

    #[inline]
    pub fn receiver(&self) -> &Receiver<HotPlugEvent> {
        &self.rx
    }
}

impl Drop for HotPlugMonitor {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            stop.signal();
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

struct Watcher {
    sysfs_root: PathBuf,
    dev_root: PathBuf,
    tx: Sender<HotPlugEvent>,
    /// Nodes awaiting sysfs population or accessibility, with their give-up deadline.
    pending: HashMap<String, Instant>,
    /// Nodes for which `Arrived` was emitted while accessible.
    announced: HashSet<String>,
}

enum Check {
    /// Announced (or deliberately ignored): stop tracking.
    Done,
    /// Keep waiting.
    Wait,
}

impl Watcher {
    fn run(&mut self, inotify: &Inotify, stop: &EventFd) {
        let mut buf = InotifyBuf::new();
        loop {
            let deadline = if self.pending.is_empty() {
                None
            } else {
                Some(Instant::now() + RECHECK_INTERVAL)
            };
            let mut fds = [
                pollfd(inotify.raw(), libc::POLLIN),
                pollfd(stop.raw(), libc::POLLIN),
            ];
            if let Err(e) = poll_fds(&mut fds, deadline) {
                warn!(error = %e, "HID hot-plug poll failed; monitor stopped");
                return;
            }
            if fds[1].revents != 0 {
                return;
            }
            if fds[0].revents & libc::POLLIN != 0 {
                let mut overflow = false;
                let mut batch: Vec<(u32, String)> = Vec::new();
                inotify.drain_events(&mut buf, |ev| {
                    if ev.mask & libc::IN_Q_OVERFLOW != 0 {
                        overflow = true;
                        return;
                    }
                    if let Ok(name) = std::str::from_utf8(ev.name) {
                        if hidraw_name(name).is_some() {
                            batch.push((ev.mask, name.to_owned()));
                        }
                    }
                });
                for (mask, name) in batch {
                    self.on_event(mask, name);
                }
                if overflow {
                    self.resync();
                }
            } else if fds[0].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                warn!("HID hot-plug inotify descriptor failed; monitor stopped");
                return;
            }
            self.recheck_pending();
        }
    }

    fn dev_path(&self, name: &str) -> String {
        self.dev_root.join(name).to_string_lossy().into_owned()
    }

    fn on_event(&mut self, mask: u32, name: String) {
        if mask & libc::IN_DELETE != 0 {
            self.pending.remove(&name);
            self.announced.remove(&name);
            let path = self.dev_path(&name);
            debug!(path = %path, "hidraw node removed");
            let _ = self.tx.try_send(HotPlugEvent::Removed(path));
            return;
        }
        if mask & (libc::IN_CREATE | libc::IN_ATTRIB) == 0 || self.announced.contains(&name) {
            return;
        }
        let now = Instant::now();
        if mask & libc::IN_CREATE != 0 {
            self.pending.insert(name.clone(), now + ACCESS_GRACE);
        } else {
            self.pending
                .entry(name.clone())
                .or_insert(now + ACCESS_GRACE);
        }
        if let Check::Done = self.check(&name, false) {
            self.pending.remove(&name);
        }
    }

    fn recheck_pending(&mut self) {
        if self.pending.is_empty() {
            return;
        }
        let now = Instant::now();
        let names: Vec<(String, Instant)> =
            self.pending.iter().map(|(n, d)| (n.clone(), *d)).collect();
        for (name, deadline) in names {
            let expired = now >= deadline;
            if matches!(self.check(&name, expired), Check::Done) || expired {
                self.pending.remove(&name);
            }
        }
    }

    /// Evaluates one node. With `final_attempt`, a DualSense that is still inaccessible is
    /// announced anyway (without being recorded, so a later ACL change re-announces it).
    fn check(&mut self, name: &str, final_attempt: bool) -> Check {
        let path = self.dev_path(name);
        match probe_hidraw(&self.sysfs_root, name, &path) {
            HidrawProbe::Ignore => Check::Done,
            HidrawProbe::NotReady => {
                if final_attempt {
                    debug!(path = %path, "hidraw node never exposed complete sysfs attributes");
                }
                Check::Wait
            }
            HidrawProbe::DualSense(_) => {
                if is_read_writable(Path::new(&path)) {
                    self.announced.insert(name.to_owned());
                    debug!(path = %path, "DualSense hidraw node arrived");
                    let _ = self.tx.try_send(HotPlugEvent::Arrived(path));
                    Check::Done
                } else if final_attempt {
                    warn!(
                        path = %path,
                        "DualSense hidraw node is not accessible; install DSMaster's udev rules (70-dsmaster.rules)"
                    );
                    let _ = self.tx.try_send(HotPlugEvent::Arrived(path));
                    Check::Done
                } else {
                    Check::Wait
                }
            }
        }
    }

    /// After an inotify queue overflow: reconcile against the current `/dev` contents.
    fn resync(&mut self) {
        let present: HashSet<String> = std::fs::read_dir(&self.dev_root)
            .map(|rd| {
                rd.filter_map(|e| e.ok())
                    .filter_map(|e| e.file_name().into_string().ok())
                    .filter(|n| hidraw_name(n).is_some())
                    .collect()
            })
            .unwrap_or_default();
        let gone: Vec<String> = self
            .announced
            .iter()
            .filter(|n| !present.contains(*n))
            .cloned()
            .collect();
        for name in gone {
            self.on_event(libc::IN_DELETE, name);
        }
        for name in present {
            if !self.announced.contains(&name) {
                self.on_event(libc::IN_ATTRIB, name);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hid::enumerate::sys::BUS_BLUETOOTH;
    use crate::hid::enumerate::sys::fake::{FakeHid, TempDir};
    use crate::hid::report_descriptor::tests::DUALSENSE_BT_DESCRIPTOR;
    use crate::protocol::{DUALSENSE_PID, SONY_VID};
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    fn fake_bt(hidraw: u32) -> FakeHid<'static> {
        FakeHid {
            parent: "devices/virtual/misc/uhid",
            bus: BUS_BLUETOOTH,
            vendor: SONY_VID,
            product: DUALSENSE_PID,
            seq: hidraw as u16,
            phys: "00:11:22:33:44:55",
            uniq: "a1:b2:c3:d4:e5:f6",
            descriptor: DUALSENSE_BT_DESCRIPTOR,
            hidraw,
            events: &[],
        }
    }

    /// Atomically creates `path` with `mode` (no window where it is accessible).
    fn create_mode(path: &Path, mode: u32) {
        use std::os::unix::fs::OpenOptionsExt;
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(path)
            .unwrap();
    }

    fn recv(m: &HotPlugMonitor, ms: u64) -> Option<HotPlugEvent> {
        m.receiver().recv_timeout(Duration::from_millis(ms)).ok()
    }

    #[test]
    fn emits_arrival_after_access_and_removal_for_every_node() {
        let sys = TempDir::new("hp-sys");
        let dev = TempDir::new("hp-dev");
        fake_bt(4).create(sys.path());
        // A non-DualSense hidraw that must never be announced.
        FakeHid {
            vendor: 0x046D,
            product: 0xC52B,
            ..fake_bt(5)
        }
        .create(sys.path());

        let mon = HotPlugMonitor::with_roots(sys.path().to_path_buf(), dev.path().to_path_buf());
        assert!(mon.thread.is_some());
        let node = dev.path().join("hidraw4");
        let node_str = node.to_string_lossy().into_owned();

        if unsafe { libc::geteuid() } != 0 {
            // Node created without access: no Arrived until the "ACL" (mode) is applied.
            create_mode(&node, 0o000);
            assert!(recv(&mon, 300).is_none(), "must wait for accessibility");
            fs::set_permissions(&node, fs::Permissions::from_mode(0o600)).unwrap();
        } else {
            create_mode(&node, 0o600);
        }
        match recv(&mon, 1500) {
            Some(HotPlugEvent::Arrived(p)) => assert_eq!(p, node_str),
            other => panic!("expected Arrived, got {other:?}"),
        }
        // Further attribute changes do not re-announce.
        fs::set_permissions(&node, fs::Permissions::from_mode(0o660)).unwrap();
        assert!(recv(&mon, 300).is_none());

        // Unrelated hidraw: no Arrived, but Removed is forwarded.
        let other = dev.path().join("hidraw5");
        fs::write(&other, b"").unwrap();
        assert!(recv(&mon, 300).is_none());
        fs::remove_file(&other).unwrap();
        match recv(&mon, 1000) {
            Some(HotPlugEvent::Removed(p)) => assert_eq!(p, other.to_string_lossy()),
            other => panic!("expected Removed, got {other:?}"),
        }
        // Non-hidraw names are ignored entirely.
        fs::write(dev.path().join("event3"), b"").unwrap();
        assert!(recv(&mon, 200).is_none());

        fs::remove_file(&node).unwrap();
        match recv(&mon, 1000) {
            Some(HotPlugEvent::Removed(p)) => assert_eq!(p, node_str),
            other => panic!("expected Removed, got {other:?}"),
        }

        let t0 = Instant::now();
        drop(mon);
        assert!(
            t0.elapsed() < Duration::from_secs(1),
            "Drop must stop the thread promptly"
        );
    }

    #[test]
    fn inaccessible_dualsense_is_announced_after_grace_period() {
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let sys = TempDir::new("hp-sys2");
        let dev = TempDir::new("hp-dev2");
        fake_bt(7).create(sys.path());
        let mon = HotPlugMonitor::with_roots(sys.path().to_path_buf(), dev.path().to_path_buf());
        let node = dev.path().join("hidraw7");
        let t0 = Instant::now();
        create_mode(&node, 0o000);
        match recv(&mon, 4000) {
            Some(HotPlugEvent::Arrived(p)) => assert_eq!(p, node.to_string_lossy()),
            other => panic!("expected Arrived, got {other:?}"),
        }
        assert!(t0.elapsed() >= ACCESS_GRACE - Duration::from_millis(200));
        // Once access is granted later (e.g. `udevadm trigger`), it is announced again.
        fs::set_permissions(&node, fs::Permissions::from_mode(0o600)).unwrap();
        match recv(&mon, 1000) {
            Some(HotPlugEvent::Arrived(p)) => assert_eq!(p, node.to_string_lossy()),
            other => panic!("expected re-announcement, got {other:?}"),
        }
    }

    #[test]
    fn missing_dev_root_degrades_to_idle_monitor() {
        let mon = HotPlugMonitor::with_roots(
            PathBuf::from("/nonexistent-sysfs"),
            PathBuf::from("/nonexistent-dev-dir-dsmaster"),
        );
        assert!(mon.thread.is_none());
        assert!(recv(&mon, 50).is_none());
    }
}
