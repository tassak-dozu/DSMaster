//! Linux steps of the updater: the system `curl` / `tar`, ELF validation, an atomic
//! rename over the running binary and the relaunch.
//!
//! Only self-contained installs (the release tarball unpacked somewhere the user can write,
//! e.g. `~/.local/bin`) update in place. Binaries in system locations (`/usr`, distro
//! packages) and AppImages are refused with a hint instead of attempting privileged writes.

use std::fs::{self, File};
use std::io::{self, Read};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use tracing::debug;

use super::{
    LINUX_X86_64_ASSET, PreparedUpdate, ReleaseAssetSpec, WAIT_PARENT_TIMEOUT_MS, WAIT_PID_ARG,
    check_release_url, old_binary_path, parse_wait_pid_from_args,
};

const MIN_BINARY_BYTES: u64 = 100 * 1024;
/// Prefix of the temporary copy placed next to the binary before the atomic rename.
const INSTALL_TMP_PREFIX: &str = ".dsmaster.update-";
const ELF_MAGIC: &[u8; 4] = b"\x7fELF";
const ELFCLASS64: u8 = 2;
const ELFDATA2LSB: u8 = 1;
const EM_X86_64: u16 = 62;

pub(super) const CURL_PROGRAM: &str = "curl";
pub(super) const RELEASE_ASSET: ReleaseAssetSpec = LINUX_X86_64_ASSET;
pub(super) const BINARY_NAME: &str = "dsmaster";
/// The tarball's own checksum already covers the binary inside it; a separate `dsmaster`
/// entry in `SHA256SUMS.txt` is verified when present.
pub(super) const BINARY_HASH_REQUIRED: bool = false;

pub(super) fn curl_command() -> Command {
    let mut cmd = Command::new(CURL_PROGRAM);
    cmd.stdin(Stdio::null());
    cmd
}

/// `$XDG_CACHE_HOME/dsmaster/updates` (private to the user, unlike a shared `/tmp` path).
pub(super) fn staging_root() -> PathBuf {
    let absolute = |p: PathBuf| p.is_absolute().then_some(p);
    std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .and_then(absolute)
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .and_then(absolute)
                .map(|h| h.join(".cache"))
        })
        .map(|cache| cache.join("dsmaster").join("updates"))
        .unwrap_or_else(|| {
            // SAFETY: getuid never fails.
            let uid = unsafe { libc::getuid() };
            std::env::temp_dir()
                .join(format!("dsmaster-{uid}"))
                .join("updates")
        })
}

/// Fails fast (before downloading) when this install cannot be updated in place.
pub(super) fn preflight_install() -> Result<(), String> {
    install_target().map(|_| ())
}

pub(super) fn extract_archive(archive: &Path, dest_dir: &Path) -> Result<(), String> {
    let out = Command::new("tar")
        .arg("-xzf")
        .arg(archive)
        .arg("-C")
        .arg(dest_dir)
        .args(["--no-same-owner", "--no-same-permissions"])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("Failed to invoke tar: {e}"))?;

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        return Err(if stderr.is_empty() {
            format!("Extraction failed (exit {:?})", out.status.code())
        } else {
            format!("Extraction failed: {stderr}")
        });
    }
    Ok(())
}

/// Finds `dsmaster` at the archive root or inside its top-level
/// `DSMaster-<tag>-linux-x86_64/` directory.
pub(super) fn locate_extracted_binary(extract_dir: &Path) -> Option<PathBuf> {
    let direct = extract_dir.join(BINARY_NAME);
    if direct.is_file() {
        return Some(direct);
    }
    let mut dirs: Vec<PathBuf> = fs::read_dir(extract_dir)
        .ok()?
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter(|e| {
            e.file_name()
                .as_bytes()
                .to_ascii_lowercase()
                .starts_with(b"dsmaster")
        })
        .map(|e| e.path())
        .collect();
    dirs.sort();
    dirs.into_iter()
        .map(|d| d.join(BINARY_NAME))
        .find(|p| p.is_file())
}

/// Checks size and the ELF header (64-bit little-endian x86-64).
pub(super) fn validate_binary(path: &Path) -> Result<(), String> {
    let meta = fs::metadata(path).map_err(|e| format!("Staged binary unreadable: {e}"))?;
    if meta.len() < MIN_BINARY_BYTES {
        return Err(format!("Extracted {BINARY_NAME} is unexpectedly small"));
    }
    let mut f = File::open(path).map_err(|e| format!("Failed to open staged binary: {e}"))?;
    let mut header = [0u8; 20];
    f.read_exact(&mut header)
        .map_err(|e| format!("Failed to read staged binary header: {e}"))?;
    validate_elf_header(&header)
}

fn validate_elf_header(header: &[u8; 20]) -> Result<(), String> {
    if &header[..4] != ELF_MAGIC {
        return Err(format!(
            "Extracted {BINARY_NAME} is not a valid Linux executable"
        ));
    }
    let machine = u16::from_le_bytes([header[18], header[19]]);
    if header[4] != ELFCLASS64 || header[5] != ELFDATA2LSB || machine != EM_X86_64 {
        return Err(format!(
            "Extracted {BINARY_NAME} is not an x86-64 Linux executable"
        ));
    }
    Ok(())
}

/// Resolves the binary to replace, refusing installs that can't be updated in place.
fn install_target() -> Result<PathBuf, String> {
    let appimage = std::env::var_os("APPIMAGE").filter(|v| !v.is_empty());
    let exe =
        std::env::current_exe().map_err(|e| format!("Unable to resolve current exe path: {e}"))?;
    install_target_for(&exe, appimage.is_some())
}

fn install_target_for(exe: &Path, is_appimage: bool) -> Result<PathBuf, String> {
    if is_appimage {
        return Err(
            "DSMaster is running as an AppImage, which can't update itself — download the new \
             AppImage from the release page instead"
                .to_owned(),
        );
    }
    if exe.as_os_str().as_bytes().ends_with(b" (deleted)") {
        return Err(
            "The running DSMaster binary was replaced or removed — restart DSMaster first"
                .to_owned(),
        );
    }
    let dir = exe
        .parent()
        .ok_or_else(|| "Unable to resolve the install folder".to_owned())?;
    if !dir_is_writable(dir) {
        return Err(not_writable_message(dir));
    }
    Ok(exe.to_path_buf())
}

fn not_writable_message(dir: &Path) -> String {
    format!(
        "DSMaster is installed in {} which your user can't write to (system or distro \
         package) — update it with your package manager, or install the new release tarball \
         manually",
        dir.display()
    )
}

fn dir_is_writable(dir: &Path) -> bool {
    let Ok(c_dir) = std::ffi::CString::new(dir.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `c_dir` is a valid NUL-terminated path for the duration of the call.
    unsafe { libc::access(c_dir.as_ptr(), libc::W_OK | libc::X_OK) == 0 }
}

/// Copies `staged` next to `target` and atomically renames it over `target`. The running
/// process keeps executing its (now unlinked) old inode, so no backup file is needed.
fn install_binary(staged: &Path, target: &Path) -> Result<(), String> {
    let dir = target
        .parent()
        .ok_or_else(|| "Unable to resolve the install folder".to_owned())?;
    let tmp = dir.join(format!("{INSTALL_TMP_PREFIX}{}", std::process::id()));
    let map_err = |e: io::Error, what: &str| {
        let _ = fs::remove_file(&tmp);
        if matches!(
            e.kind(),
            io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem
        ) {
            not_writable_message(dir)
        } else {
            format!("Failed to {what}: {e}")
        }
    };

    fs::copy(staged, &tmp).map_err(|e| map_err(e, "copy the updated binary into place"))?;
    fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755))
        .map_err(|e| map_err(e, "mark the updated binary executable"))?;
    File::open(&tmp)
        .and_then(|f| f.sync_all())
        .map_err(|e| map_err(e, "flush the updated binary"))?;
    fs::rename(&tmp, target).map_err(|e| map_err(e, "replace the running binary"))?;
    if let Ok(d) = File::open(dir) {
        let _ = d.sync_all();
    }
    Ok(())
}

/// Applies a verified update and relaunches DSMaster.
///
/// `before_relaunch` is invoked only after the replacement has succeeded, so a failure
/// leaves the running app completely untouched.
pub fn apply_and_relaunch<F: FnOnce()>(
    prepared: &PreparedUpdate,
    before_relaunch: F,
) -> Result<(), String> {
    let target = install_target()?;
    // Re-check the staged binary right before it replaces the running one.
    validate_binary(&prepared.staged_exe)?;
    install_binary(&prepared.staged_exe, &target)?;

    before_relaunch();
    Command::new(&target)
        .arg(WAIT_PID_ARG)
        .arg(std::process::id().to_string())
        .stdin(Stdio::null())
        .spawn()
        .map_err(|e| format!("Updated binary installed, but failed to relaunch: {e}"))?;
    Ok(())
}

pub fn open_release_url(url: &str) -> Result<(), String> {
    check_release_url(url)?;
    let mut child = Command::new("xdg-open")
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "Failed to open release notes in browser".to_owned())?;
    // Reap the launcher off the UI thread (xdg-open may block while the browser starts).
    let _ = thread::Builder::new()
        .name("ds-xdg-open".to_owned())
        .spawn(move || {
            let _ = child.wait();
        });
    Ok(())
}

/// When relaunched by an update, waits for the exiting previous process to finish
/// so the single-instance lock is released first.
pub fn wait_for_parent_exit_if_requested() {
    let Some(pid) = parse_wait_pid_from_args(std::env::args().skip(1)) else {
        return;
    };
    if pid == 0 || pid == std::process::id() {
        return;
    }
    wait_for_pid_exit(
        pid,
        Duration::from_millis(u64::from(WAIT_PARENT_TIMEOUT_MS)),
    );
}

/// Waits until `pid` has exited (zombies count as exited) or `timeout` elapses.
fn wait_for_pid_exit(pid: u32, timeout: Duration) {
    let Ok(raw_pid) = libc::pid_t::try_from(pid) else {
        return;
    };
    // SAFETY: pidfd_open takes a pid and flags and returns a new fd or -1.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, raw_pid, 0) };
    if fd >= 0 {
        let fd = fd as libc::c_int;
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            // SAFETY: `pfd` is a valid pollfd for the duration of the call.
            let rc =
                unsafe { libc::poll(&mut pfd, 1, left.as_millis().min(i32::MAX as u128) as i32) };
            let interrupted =
                rc < 0 && io::Error::last_os_error().raw_os_error() == Some(libc::EINTR);
            if !interrupted || left.is_zero() {
                break;
            }
        }
        // SAFETY: `fd` was returned by pidfd_open and is closed exactly once.
        unsafe {
            libc::close(fd);
        }
        return;
    }
    if io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) {
        return; // Already gone.
    }
    // Kernels without pidfd_open (< 5.3): poll /proc.
    let deadline = Instant::now() + timeout;
    while process_is_running(pid) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(50));
    }
}

/// `true` while `/proc/<pid>` exists and is not a zombie.
fn process_is_running(pid: u32) -> bool {
    match fs::read_to_string(format!("/proc/{pid}/stat")) {
        // Format: `pid (comm) S ...`; comm may contain spaces/parens, so split at the last ')'.
        Ok(stat) => stat
            .rsplit_once(')')
            .and_then(|(_, rest)| rest.split_whitespace().next())
            .is_some_and(|state| state != "Z" && state != "X"),
        Err(_) => false,
    }
}

/// Removes leftovers of an interrupted update next to the binary (`.dsmaster.update-*`
/// temporaries, or a `dsmaster.old` from older update schemes).
pub fn cleanup_old_binary() {
    let Ok(current_exe) = std::env::current_exe() else {
        return;
    };
    let _ = fs::remove_file(old_binary_path(&current_exe));
    let Some(dir) = current_exe.parent() else {
        return;
    };
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        if entry
            .file_name()
            .as_bytes()
            .starts_with(INSTALL_TMP_PREFIX.as_bytes())
            && let Err(err) = fs::remove_file(entry.path())
        {
            debug!(
                "Cannot remove stale update file {}: {err}",
                entry.path().display()
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("dsmaster-upd-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn fake_elf(machine: u16) -> Vec<u8> {
        let mut bin = vec![0u8; MIN_BINARY_BYTES as usize];
        bin[..4].copy_from_slice(ELF_MAGIC);
        bin[4] = ELFCLASS64;
        bin[5] = ELFDATA2LSB;
        bin[18..20].copy_from_slice(&machine.to_le_bytes());
        bin
    }

    #[test]
    fn validates_elf_binaries() {
        let dir = temp_dir("elf");
        let good = dir.join("good");
        fs::write(&good, fake_elf(EM_X86_64)).unwrap();
        assert!(validate_binary(&good).is_ok());

        let arm = dir.join("arm");
        fs::write(&arm, fake_elf(183)).unwrap();
        assert!(validate_binary(&arm).unwrap_err().contains("x86-64"));

        let pe = dir.join("pe");
        let mut mz = fake_elf(EM_X86_64);
        mz[..4].copy_from_slice(b"MZ\0\0");
        fs::write(&pe, mz).unwrap();
        assert!(validate_binary(&pe).unwrap_err().contains("not a valid"));

        let small = dir.join("small");
        fs::write(&small, &fake_elf(EM_X86_64)[..1024]).unwrap();
        assert!(validate_binary(&small).unwrap_err().contains("small"));

        // The test binary itself is a real x86-64 ELF.
        assert!(validate_binary(&std::env::current_exe().unwrap()).is_ok());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn locates_binary_in_release_layout() {
        let dir = temp_dir("locate");
        assert_eq!(locate_extracted_binary(&dir), None);
        let nested = dir.join("DSMaster-v0.5.0-linux-x86_64");
        fs::create_dir_all(&nested).unwrap();
        fs::write(nested.join("README.md"), b"x").unwrap();
        assert_eq!(locate_extracted_binary(&dir), None);
        fs::write(nested.join("dsmaster"), b"x").unwrap();
        assert_eq!(locate_extracted_binary(&dir), Some(nested.join("dsmaster")));
        fs::write(dir.join("dsmaster"), b"x").unwrap();
        assert_eq!(locate_extracted_binary(&dir), Some(dir.join("dsmaster")));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn extracts_release_tarball_with_tar() {
        let dir = temp_dir("tar");
        let src = dir.join("src/DSMaster-v0.5.0-linux-x86_64");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("dsmaster"), fake_elf(EM_X86_64)).unwrap();
        let archive = dir.join("DSMaster-v0.5.0-linux-x86_64.tar.gz");
        let status = Command::new("tar")
            .arg("-czf")
            .arg(&archive)
            .arg("-C")
            .arg(dir.join("src"))
            .arg("DSMaster-v0.5.0-linux-x86_64")
            .status()
            .unwrap();
        assert!(status.success());

        let out = dir.join("out");
        fs::create_dir_all(&out).unwrap();
        extract_archive(&archive, &out).unwrap();
        let found = locate_extracted_binary(&out).unwrap();
        assert!(validate_binary(&found).is_ok());

        assert!(extract_archive(&dir.join("missing.tar.gz"), &out).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn installs_by_atomic_rename() {
        let dir = temp_dir("install");
        let target = dir.join("dsmaster");
        let staged = dir.join("staged");
        fs::write(&target, b"old").unwrap();
        fs::write(&staged, b"new").unwrap();

        // An open handle on the old binary keeps seeing the old inode.
        let mut old_handle = File::open(&target).unwrap();
        install_binary(&staged, &target).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"new");
        let mode = fs::metadata(&target).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o755);
        let mut old = Vec::new();
        old_handle.read_to_end(&mut old).unwrap();
        assert_eq!(old, b"old");
        // No temporary left behind.
        let leftovers = fs::read_dir(&dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| {
                e.file_name()
                    .as_bytes()
                    .starts_with(INSTALL_TMP_PREFIX.as_bytes())
            })
            .count();
        assert_eq!(leftovers, 0);

        // A missing staged file fails without touching the target.
        assert!(install_binary(&dir.join("missing"), &target).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"new");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn refuses_appimage_and_read_only_installs() {
        let err = install_target_for(Path::new("/tmp/x/dsmaster"), true).unwrap_err();
        assert!(err.contains("AppImage"));

        let err = install_target_for(Path::new("/usr/bin/dsmaster"), false);
        // SAFETY: getuid never fails.
        if unsafe { libc::getuid() } != 0 {
            assert!(err.unwrap_err().contains("package manager"));
        }

        let dir = temp_dir("target");
        let exe = dir.join("dsmaster");
        assert_eq!(install_target_for(&exe, false), Ok(exe.clone()));
        assert!(
            install_target_for(Path::new("/opt/x/dsmaster (deleted)"), false)
                .unwrap_err()
                .contains("restart")
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn waits_for_process_exit() {
        let mut child = Command::new("sleep").arg("0.3").spawn().unwrap();
        let started = Instant::now();
        wait_for_pid_exit(child.id(), Duration::from_secs(5));
        let waited = started.elapsed();
        assert!(
            waited >= Duration::from_millis(250),
            "returned early: {waited:?}"
        );
        assert!(
            waited < Duration::from_secs(3),
            "missed the exit: {waited:?}"
        );
        // Unreaped (zombie) children count as exited.
        assert!(!process_is_running(child.id()));
        let _ = child.wait();

        // A live process times out.
        let mut child = Command::new("sleep").arg("5").spawn().unwrap();
        let started = Instant::now();
        wait_for_pid_exit(child.id(), Duration::from_millis(200));
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(process_is_running(child.id()));
        let _ = child.kill();
        let _ = child.wait();

        // Nonexistent pids return immediately.
        let started = Instant::now();
        wait_for_pid_exit(u32::MAX >> 1, Duration::from_secs(5));
        assert!(started.elapsed() < Duration::from_millis(100));
    }

    #[test]
    fn staging_root_is_user_private() {
        let root = staging_root();
        assert!(root.ends_with("dsmaster/updates"));
        assert!(!root.starts_with("/tmp/DSMaster"));
    }

    /// Full verify → extract → validate pipeline on a locally built release tarball.
    #[test]
    fn verifies_and_stages_a_linux_release() {
        use super::super::{ReleaseInfo, UpdateInstallPhase, sha256_file, verify_and_stage};
        use parking_lot::Mutex;
        use std::sync::Arc;

        let dir = temp_dir("pipeline");
        let tag = "v9.9.9";
        let top = format!("DSMaster-{tag}-linux-x86_64");
        let archive_name = format!("{top}.tar.gz");
        let src = dir.join("src").join(&top);
        fs::create_dir_all(&src).unwrap();
        let elf = fake_elf(EM_X86_64);
        fs::write(src.join("dsmaster"), &elf).unwrap();
        fs::write(src.join("70-dsmaster.rules"), b"# rules\n").unwrap();
        let bin_hash = sha256_file(&src.join("dsmaster")).unwrap();

        let stage = dir.join("stage");
        let release = ReleaseInfo {
            version: "9.9.9".to_owned(),
            tag: tag.to_owned(),
            release_url: String::new(),
            zip_name: archive_name.clone(),
            zip_url: String::new(),
            sums_url: String::new(),
        };
        let phase = Arc::new(Mutex::new(UpdateInstallPhase::Downloading));
        // Recreates the "downloaded" stage dir; `sums` receives the archive hash.
        let run = |sums: &dyn Fn(&str) -> String| {
            let _ = fs::remove_dir_all(&stage);
            fs::create_dir_all(&stage).unwrap();
            let status = Command::new("tar")
                .arg("-czf")
                .arg(stage.join(&archive_name))
                .arg("-C")
                .arg(dir.join("src"))
                .arg(&top)
                .status()
                .unwrap();
            assert!(status.success());
            let archive_hash = sha256_file(&stage.join(&archive_name)).unwrap();
            fs::write(stage.join("SHA256SUMS.txt"), sums(&archive_hash)).unwrap();
            verify_and_stage(&release, &stage, &phase)
        };

        // Tarball entry only (Windows entries are ignored).
        let windows_line = format!("{}  dsmaster.exe\n", "c".repeat(64));
        let prepared = run(&|h| format!("{windows_line}{h}  {archive_name}\n")).unwrap();
        assert_eq!(prepared.version, "9.9.9");
        assert_eq!(fs::read(&prepared.staged_exe).unwrap(), elf);
        assert_eq!(*phase.lock(), UpdateInstallPhase::Extracting);

        // A listed binary hash must match.
        assert!(run(&|h| format!("{h}  {archive_name}\n{bin_hash}  dsmaster\n")).is_ok());
        assert_eq!(
            run(&|h| format!("{h}  {archive_name}\n{}  dsmaster\n", "0".repeat(64))),
            Err("Extracted dsmaster failed SHA-256 verification".to_owned())
        );

        // The archive must be listed and match.
        assert_eq!(
            run(&|_| windows_line.clone()),
            Err(format!("SHA256SUMS.txt has no entry for {archive_name}"))
        );
        assert_eq!(
            run(&|_| format!("{}  {archive_name}\n", "1".repeat(64))),
            Err("Downloaded archive failed SHA-256 verification".to_owned())
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
