//! Linux steps of the updater: the system `curl` / `tar`, ELF validation, an atomic
//! rename over the running binary and the relaunch.
//!
//! Only installs in a folder the user can write (e.g. `~/.local/bin` from `install.sh`) update
//! in place; system locations (`/usr`, distro packages) are refused with a hint instead of
//! attempting privileged writes.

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
    LINUX_AARCH64_ASSET, LINUX_X86_64_ASSET, PreparedUpdate, ReleaseAssetSpec,
    WAIT_PARENT_TIMEOUT_MS, WAIT_PID_ARG, check_release_url, old_binary_path,
    parse_wait_pid_from_args,
};

const MIN_BINARY_BYTES: u64 = 100 * 1024;
/// Prefix of the temporary copy placed next to the binary before the atomic rename.
const INSTALL_TMP_PREFIX: &str = ".dsmaster.update-";
const ELF_MAGIC: &[u8; 4] = b"\x7fELF";
#[allow(dead_code)]
const ELFCLASS32: u8 = 1;
const ELFCLASS64: u8 = 2;
const ELFDATA2LSB: u8 = 1;
const ELFDATA2MSB: u8 = 2;
const EM_X86_64: u16 = 62;
const EM_AARCH64: u16 = 183;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ElfArch {
    class: u8,
    data: u8,
    machine: u16,
    label: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LinuxArchSpec {
    #[cfg_attr(not(test), allow(dead_code))]
    archive_arch: &'static str,
    asset: ReleaseAssetSpec,
    elf: ElfArch,
}

#[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
const ARCH_X86_64: LinuxArchSpec = LinuxArchSpec {
    archive_arch: "x86_64",
    asset: LINUX_X86_64_ASSET,
    elf: ElfArch {
        class: ELFCLASS64,
        data: ELFDATA2LSB,
        machine: EM_X86_64,
        label: "x86-64",
    },
};

#[cfg_attr(not(target_arch = "aarch64"), allow(dead_code))]
const ARCH_AARCH64: LinuxArchSpec = LinuxArchSpec {
    archive_arch: "aarch64",
    asset: LINUX_AARCH64_ASSET,
    elf: ElfArch {
        class: ELFCLASS64,
        data: ELFDATA2LSB,
        machine: EM_AARCH64,
        label: "aarch64",
    },
};

const CURRENT_ARCH: Option<LinuxArchSpec> = {
    #[cfg(target_arch = "x86_64")]
    {
        Some(ARCH_X86_64)
    }
    #[cfg(target_arch = "aarch64")]
    {
        Some(ARCH_AARCH64)
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    {
        None
    }
};

pub(super) const CURL_PROGRAM: &str = "curl";
pub(super) const RELEASE_ASSET: Option<ReleaseAssetSpec> = match CURRENT_ARCH {
    Some(spec) => Some(spec.asset),
    None => None,
};
pub(super) const BINARY_NAME: &str = "dsmaster";
/// The tarball's own checksum already covers the binary inside it; a separate `dsmaster`
/// entry in `SHA256SUMS.txt` is verified when present.
pub(super) const BINARY_HASH_ENTRY: Option<&str> = Some(BINARY_NAME);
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
/// `DSMaster-<tag>-linux-<arch>/` directory.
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

/// Checks size and the ELF header against this build's target architecture.
pub(super) fn validate_binary(path: &Path) -> Result<(), String> {
    let expected = CURRENT_ARCH
        .ok_or_else(|| "Automatic updates are not available for this CPU architecture".to_owned())?
        .elf;
    let meta = fs::metadata(path).map_err(|e| format!("Staged binary unreadable: {e}"))?;
    if meta.len() < MIN_BINARY_BYTES {
        return Err(format!("Extracted {BINARY_NAME} is unexpectedly small"));
    }
    let mut f = File::open(path).map_err(|e| format!("Failed to open staged binary: {e}"))?;
    let mut header = [0u8; 20];
    f.read_exact(&mut header)
        .map_err(|e| format!("Failed to read staged binary header: {e}"))?;
    validate_elf_header_for(&header, expected)
}

fn validate_elf_header_for(header: &[u8; 20], expected: ElfArch) -> Result<(), String> {
    if &header[..4] != ELF_MAGIC {
        return Err(format!(
            "Extracted {BINARY_NAME} is not a valid Linux executable"
        ));
    }
    let machine = match expected.data {
        ELFDATA2LSB => u16::from_le_bytes([header[18], header[19]]),
        ELFDATA2MSB => u16::from_be_bytes([header[18], header[19]]),
        _ => return Err(format!("Unsupported ELF data encoding for {}", expected.label)),
    };
    if header[4] != expected.class || header[5] != expected.data || machine != expected.machine {
        return Err(format!(
            "Extracted {BINARY_NAME} is not a Linux {} executable",
            expected.label
        ));
    }
    Ok(())
}

/// Resolves the binary to replace, refusing installs that can't be updated in place.
fn install_target() -> Result<PathBuf, String> {
    let exe = std::env::current_exe()
        .map_err(|e| format!("Unable to find the DSMaster program file: {e}"))?;
    install_target_for(&exe)
}

fn install_target_for(exe: &Path) -> Result<PathBuf, String> {
    if exe.as_os_str().as_bytes().ends_with(b" (deleted)") {
        return Err(
            "DSMaster was reinstalled or removed while running — restart DSMaster first".to_owned(),
        );
    }
    let dir = exe
        .parent()
        .ok_or_else(|| "Unable to find the DSMaster install folder".to_owned())?;
    if !dir_is_writable(dir) {
        return Err(not_writable_message(dir));
    }
    Ok(exe.to_path_buf())
}

fn not_writable_message(dir: &Path) -> String {
    format!(
        "DSMaster can't update itself in {} (no write access). Download the new release and \
         run ./install.sh, or update it with your package manager",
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
        .ok_or_else(|| "Unable to find the DSMaster install folder".to_owned())?;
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

    fn fake_elf_for(elf: ElfArch) -> Vec<u8> {
        let mut bin = vec![0u8; MIN_BINARY_BYTES as usize];
        bin[..4].copy_from_slice(ELF_MAGIC);
        bin[4] = elf.class;
        bin[5] = elf.data;
        let machine_bytes = match elf.data {
            ELFDATA2MSB => elf.machine.to_be_bytes(),
            _ => elf.machine.to_le_bytes(),
        };
        bin[18..20].copy_from_slice(&machine_bytes);
        bin
    }

    #[test]
    fn validates_elf_headers_for_supported_arches() {
        let x86_hdr: [u8; 20] = fake_elf_for(ARCH_X86_64.elf)[..20].try_into().unwrap();
        let arm_hdr: [u8; 20] = fake_elf_for(ARCH_AARCH64.elf)[..20].try_into().unwrap();

        assert!(validate_elf_header_for(&x86_hdr, ARCH_X86_64.elf).is_ok());
        assert!(
            validate_elf_header_for(&arm_hdr, ARCH_X86_64.elf)
                .unwrap_err()
                .contains("x86-64")
        );

        assert!(validate_elf_header_for(&arm_hdr, ARCH_AARCH64.elf).is_ok());
        assert!(
            validate_elf_header_for(&x86_hdr, ARCH_AARCH64.elf)
                .unwrap_err()
                .contains("aarch64")
        );

        let mut elf32 = arm_hdr;
        elf32[4] = ELFCLASS32;
        assert!(validate_elf_header_for(&elf32, ARCH_AARCH64.elf).is_err());

        let mut big_endian = arm_hdr;
        big_endian[5] = ELFDATA2MSB;
        assert!(validate_elf_header_for(&big_endian, ARCH_AARCH64.elf).is_err());
    }

    #[test]
    fn validates_elf_binaries() {
        let Some(arch) = CURRENT_ARCH else {
            return;
        };
        let other = if arch == ARCH_X86_64 {
            ARCH_AARCH64
        } else {
            ARCH_X86_64
        };

        let dir = temp_dir("elf");
        let good = dir.join("good");
        fs::write(&good, fake_elf_for(arch.elf)).unwrap();
        assert!(validate_binary(&good).is_ok());

        let wrong_arch = dir.join("wrong-arch");
        fs::write(&wrong_arch, fake_elf_for(other.elf)).unwrap();
        assert!(validate_binary(&wrong_arch).unwrap_err().contains(arch.elf.label));

        let pe = dir.join("pe");
        let mut mz = fake_elf_for(arch.elf);
        mz[..4].copy_from_slice(b"MZ\0\0");
        fs::write(&pe, mz).unwrap();
        assert!(validate_binary(&pe).unwrap_err().contains("not a valid"));

        let small = dir.join("small");
        fs::write(&small, &fake_elf_for(arch.elf)[..1024]).unwrap();
        assert!(validate_binary(&small).unwrap_err().contains("small"));

        // The test binary itself is a real ELF for this target architecture.
        assert!(validate_binary(&std::env::current_exe().unwrap()).is_ok());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn locates_binary_in_release_layout() {
        let dir = temp_dir("locate");
        assert_eq!(locate_extracted_binary(&dir), None);
        let arch = CURRENT_ARCH.map_or("x86_64", |a| a.archive_arch);
        let nested = dir.join(format!("DSMaster-v0.5.0-linux-{arch}"));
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
        let Some(arch) = CURRENT_ARCH else {
            return;
        };
        let dir = temp_dir("tar");
        let top = format!("DSMaster-v0.5.0-linux-{}", arch.archive_arch);
        let src = dir.join("src").join(&top);
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("dsmaster"), fake_elf_for(arch.elf)).unwrap();
        let archive = dir.join(format!("{top}.tar.gz"));
        let status = Command::new("tar")
            .arg("-czf")
            .arg(&archive)
            .arg("-C")
            .arg(dir.join("src"))
            .arg(&top)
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
    fn refuses_read_only_and_replaced_installs() {
        // SAFETY: getuid never fails.
        if unsafe { libc::getuid() } != 0 {
            let err = install_target_for(Path::new("/usr/bin/dsmaster")).unwrap_err();
            assert!(err.contains("./install.sh"));
        }
        let dir = temp_dir("target");
        let exe = dir.join("dsmaster");
        assert_eq!(install_target_for(&exe), Ok(exe.clone()));
        assert!(
            install_target_for(Path::new("/opt/x/dsmaster (deleted)"))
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

    /// Full verify → extract → validate pipeline on a locally built release tarball.
    #[test]
    fn verifies_and_stages_a_linux_release() {
        use super::super::{ReleaseInfo, UpdateInstallPhase, sha256_file, verify_and_stage};
        use parking_lot::Mutex;
        use std::sync::Arc;

        let Some(arch) = CURRENT_ARCH else {
            return;
        };

        let dir = temp_dir("pipeline");
        let tag = "v9.9.9";
        let top = format!("DSMaster-{tag}-linux-{}", arch.archive_arch);
        let archive_name = format!("{top}.tar.gz");
        let src = dir.join("src").join(&top);
        fs::create_dir_all(&src).unwrap();
        let elf = fake_elf_for(arch.elf);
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
