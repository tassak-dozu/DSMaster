//! macOS steps of the updater: `curl` / `tar`, Mach-O validation (thin & universal fat),
//! atomic binary swap, `kqueue` parent wait, and relaunch.

use std::fs::{self, File};
use std::io::{self, Read};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;

use tracing::debug;

use super::{
    MACOS_AARCH64_ASSET, MACOS_X86_64_ASSET, PreparedUpdate, ReleaseAssetSpec,
    WAIT_PARENT_TIMEOUT_MS, WAIT_PID_ARG, check_release_url, old_binary_path,
    parse_wait_pid_from_args,
};

const MIN_BINARY_BYTES: u64 = 100 * 1024;
const INSTALL_TMP_PREFIX: &str = ".dsmaster.update-";

const MH_MAGIC_64: u32 = 0xFEED_FACF;
const FAT_MAGIC: u32 = 0xCAFE_BABE;
const FAT_CIGAM: u32 = 0xBEBA_FECA;
const CPU_TYPE_X86_64: u32 = 0x0100_0007;
const CPU_TYPE_ARM64: u32 = 0x0100_000C;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct MacOsArchSpec {
    #[cfg_attr(not(test), allow(dead_code))]
    archive_arch: &'static str,
    asset: ReleaseAssetSpec,
    cpu_type: u32,
    label: &'static str,
}

#[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
const ARCH_X86_64: MacOsArchSpec = MacOsArchSpec {
    archive_arch: "x86_64",
    asset: MACOS_X86_64_ASSET,
    cpu_type: CPU_TYPE_X86_64,
    label: "x86_64",
};

#[cfg_attr(not(target_arch = "aarch64"), allow(dead_code))]
const ARCH_AARCH64: MacOsArchSpec = MacOsArchSpec {
    archive_arch: "aarch64",
    asset: MACOS_AARCH64_ASSET,
    cpu_type: CPU_TYPE_ARM64,
    label: "arm64",
};

const CURRENT_ARCH: Option<MacOsArchSpec> = {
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

pub(super) const CURL_PROGRAM: &str = "/usr/bin/curl";
pub(super) const RELEASE_ASSET: Option<ReleaseAssetSpec> = match CURRENT_ARCH {
    Some(spec) => Some(spec.asset),
    None => None,
};
pub(super) const BINARY_NAME: &str = "dsmaster";
pub(super) const BINARY_HASH_ENTRY: Option<&str> = Some(BINARY_NAME);
pub(super) const BINARY_HASH_REQUIRED: bool = false;

pub(super) fn curl_command() -> Command {
    let mut cmd = Command::new(CURL_PROGRAM);
    cmd.stdin(Stdio::null());
    cmd
}

/// `~/Library/Caches/DSMaster/updates`.
pub(super) fn staging_root() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|h| h.is_absolute())
        .map(|h| h.join("Library").join("Caches").join("DSMaster").join("updates"))
        .unwrap_or_else(|| {
            let uid = unsafe { libc::getuid() };
            std::env::temp_dir()
                .join(format!("dsmaster-{uid}"))
                .join("updates")
        })
}

pub(super) fn preflight_install() -> Result<(), String> {
    install_target().map(|_| ())
}

pub(super) fn extract_archive(archive: &Path, dest_dir: &Path) -> Result<(), String> {
    let out = Command::new("/usr/bin/tar")
        .arg("-xzf")
        .arg(archive)
        .arg("-C")
        .arg(dest_dir)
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

/// Locates `dsmaster` directly, inside `DSMaster.app/Contents/MacOS/dsmaster`, or inside a
/// top-level `DSMaster-*` directory.
pub(super) fn locate_extracted_binary(extract_dir: &Path) -> Option<PathBuf> {
    let candidates = [
        extract_dir.join(BINARY_NAME),
        extract_dir.join("DSMaster.app/Contents/MacOS").join(BINARY_NAME),
    ];
    for c in candidates {
        if c.is_file() {
            return Some(c);
        }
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
    for d in dirs {
        let app_bin = d.join("DSMaster.app/Contents/MacOS").join(BINARY_NAME);
        if app_bin.is_file() {
            return Some(app_bin);
        }
        let direct = d.join(BINARY_NAME);
        if direct.is_file() {
            return Some(direct);
        }
    }
    None
}

pub(super) fn validate_binary(path: &Path) -> Result<(), String> {
    let expected = CURRENT_ARCH
        .ok_or_else(|| "Automatic updates are not available for this CPU architecture".to_owned())?;
    let meta = fs::metadata(path).map_err(|e| format!("Staged binary unreadable: {e}"))?;
    if meta.len() < MIN_BINARY_BYTES {
        return Err(format!("Extracted {BINARY_NAME} is unexpectedly small"));
    }
    let mut f = File::open(path).map_err(|e| format!("Failed to open staged binary: {e}"))?;
    let mut header = [0u8; 256];
    let n = f
        .read(&mut header)
        .map_err(|e| format!("Failed to read staged binary header: {e}"))?;
    validate_macho_header_for(&header[..n], expected)
}

fn validate_macho_header_for(header: &[u8], expected: MacOsArchSpec) -> Result<(), String> {
    if header.len() < 8 {
        return Err(format!("Extracted {BINARY_NAME} is truncated"));
    }
    let magic_le = u32::from_le_bytes([header[0], header[1], header[2], header[3]]);
    if magic_le == MH_MAGIC_64 {
        let cputype = u32::from_le_bytes([header[4], header[5], header[6], header[7]]);
        if cputype == expected.cpu_type {
            return Ok(());
        }
        return Err(format!(
            "Extracted {BINARY_NAME} is not a macOS {} executable",
            expected.label
        ));
    }

    let magic_be = u32::from_be_bytes([header[0], header[1], header[2], header[3]]);
    if magic_be == FAT_MAGIC || magic_le == FAT_CIGAM {
        let nfat = u32::from_be_bytes([header[4], header[5], header[6], header[7]]) as usize;
        for i in 0..nfat.min(12) {
            let off = 8 + i * 20;
            if off + 4 > header.len() {
                break;
            }
            let cputype = u32::from_be_bytes([
                header[off],
                header[off + 1],
                header[off + 2],
                header[off + 3],
            ]);
            if cputype == expected.cpu_type {
                return Ok(());
            }
        }
        return Err(format!(
            "Universal {BINARY_NAME} does not contain a macOS {} slice",
            expected.label
        ));
    }

    Err(format!(
        "Extracted {BINARY_NAME} is not a valid macOS Mach-O executable"
    ))
}

fn install_target() -> Result<PathBuf, String> {
    let exe = std::env::current_exe()
        .map_err(|e| format!("Unable to find the DSMaster program file: {e}"))?;
    let dir = exe
        .parent()
        .ok_or_else(|| "Unable to find the DSMaster install folder".to_owned())?;
    if !dir_is_writable(dir) {
        return Err(format!(
            "DSMaster can't update itself in {} (no write access). Download the latest release \
             and replace DSMaster.app manually.",
            dir.display()
        ));
    }
    Ok(exe)
}

fn dir_is_writable(dir: &Path) -> bool {
    let Ok(c_dir) = std::ffi::CString::new(dir.as_os_str().as_bytes()) else {
        return false;
    };
    unsafe { libc::access(c_dir.as_ptr(), libc::W_OK | libc::X_OK) == 0 }
}

fn install_binary(staged: &Path, target: &Path) -> Result<(), String> {
    let dir = target
        .parent()
        .ok_or_else(|| "Unable to find the DSMaster install folder".to_owned())?;
    let tmp = dir.join(format!("{INSTALL_TMP_PREFIX}{}", std::process::id()));
    let cleanup_err = |e: io::Error, what: &str| {
        let _ = fs::remove_file(&tmp);
        format!("Failed to {what}: {e}")
    };

    fs::copy(staged, &tmp).map_err(|e| cleanup_err(e, "copy the updated binary into place"))?;
    fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755))
        .map_err(|e| cleanup_err(e, "mark the updated binary executable"))?;
    File::open(&tmp)
        .and_then(|f| f.sync_all())
        .map_err(|e| cleanup_err(e, "flush the updated binary"))?;
    fs::rename(&tmp, target).map_err(|e| cleanup_err(e, "replace the running binary"))?;
    sync_app_bundle_metadata(staged, target);
    Ok(())
}

/// Returns the enclosing `*.app` bundle path when `exe` is `<App>.app/Contents/MacOS/<bin>`.
fn app_bundle_root(exe: &Path) -> Option<PathBuf> {
    let macos_dir = exe.parent()?;
    if macos_dir.file_name()?.as_bytes() != b"MacOS" {
        return None;
    }
    let contents_dir = macos_dir.parent()?;
    if contents_dir.file_name()?.as_bytes() != b"Contents" {
        return None;
    }
    let bundle = contents_dir.parent()?;
    let is_app = bundle
        .extension()
        .is_some_and(|ext| ext.as_bytes().eq_ignore_ascii_case(b"app"));
    is_app.then(|| bundle.to_path_buf())
}

/// Keeps `Info.plist`, `DSMaster.icns`, and the ad-hoc bundle signature in sync when updating
/// an installed `.app` bundle in place.
fn sync_app_bundle_metadata(staged_exe: &Path, target_exe: &Path) {
    let Some(target_bundle) = app_bundle_root(target_exe) else {
        return;
    };
    if let Some(staged_bundle) = app_bundle_root(staged_exe) {
        for rel in ["Contents/Info.plist", "Contents/Resources/DSMaster.icns"] {
            let src = staged_bundle.join(rel);
            let dst = target_bundle.join(rel);
            if src.is_file() {
                if let Some(parent) = dst.parent() {
                    let _ = fs::create_dir_all(parent);
                }
                if let Err(err) = fs::copy(&src, &dst) {
                    debug!("Failed to update {rel} in {}: {err}", target_bundle.display());
                }
            }
        }
    }
    let status = Command::new("/usr/bin/codesign")
        .args(["--force", "--deep", "--sign", "-"])
        .arg(&target_bundle)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    if let Err(err) = status {
        debug!("Failed to re-sign {}: {err}", target_bundle.display());
    }
}

pub fn apply_and_relaunch<F: FnOnce()>(
    prepared: &PreparedUpdate,
    before_relaunch: F,
) -> Result<(), String> {
    let target = install_target()?;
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
    let mut child = Command::new("/usr/bin/open")
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "Failed to open release notes in browser".to_owned())?;
    let _ = thread::Builder::new()
        .name("ds-open-url".to_owned())
        .spawn(move || {
            let _ = child.wait();
        });
    Ok(())
}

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

fn wait_for_pid_exit(pid: u32, timeout: Duration) {
    let Ok(raw_pid) = libc::pid_t::try_from(pid) else {
        return;
    };
    let kq = unsafe { libc::kqueue() };
    if kq < 0 {
        return;
    }
    let ev = libc::kevent {
        ident: raw_pid as usize,
        filter: libc::EVFILT_PROC,
        flags: libc::EV_ADD | libc::EV_ONESHOT,
        fflags: libc::NOTE_EXIT,
        data: 0,
        udata: std::ptr::null_mut(),
    };
    let ts = libc::timespec {
        tv_sec: timeout.as_secs() as libc::time_t,
        tv_nsec: timeout.subsec_nanos() as libc::c_long,
    };
    let mut out: libc::kevent = unsafe { std::mem::zeroed() };
    unsafe {
        let _ = libc::kevent(kq, &ev, 1, &mut out, 1, &ts);
        libc::close(kq);
    }
}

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

    fn fake_macho(cpu_type: u32) -> Vec<u8> {
        let mut bin = vec![0u8; MIN_BINARY_BYTES as usize];
        bin[0..4].copy_from_slice(&MH_MAGIC_64.to_le_bytes());
        bin[4..8].copy_from_slice(&cpu_type.to_le_bytes());
        bin
    }

    fn fake_fat_macho(cpus: &[u32]) -> Vec<u8> {
        let mut bin = vec![0u8; MIN_BINARY_BYTES as usize];
        bin[0..4].copy_from_slice(&FAT_MAGIC.to_be_bytes());
        bin[4..8].copy_from_slice(&(cpus.len() as u32).to_be_bytes());
        for (i, &cpu) in cpus.iter().enumerate() {
            let off = 8 + i * 20;
            bin[off..off + 4].copy_from_slice(&cpu.to_be_bytes());
        }
        bin
    }

    #[test]
    fn validates_thin_and_universal_macho_headers() {
        let arm = fake_macho(CPU_TYPE_ARM64);
        let x64 = fake_macho(CPU_TYPE_X86_64);
        let fat = fake_fat_macho(&[CPU_TYPE_X86_64, CPU_TYPE_ARM64]);

        assert!(validate_macho_header_for(&arm, ARCH_AARCH64).is_ok());
        assert!(validate_macho_header_for(&x64, ARCH_AARCH64).is_err());
        assert!(validate_macho_header_for(&x64, ARCH_X86_64).is_ok());
        assert!(validate_macho_header_for(&arm, ARCH_X86_64).is_err());
        assert!(validate_macho_header_for(&fat, ARCH_AARCH64).is_ok());
        assert!(validate_macho_header_for(&fat, ARCH_X86_64).is_ok());

        assert!(validate_macho_header_for(b"\x7fELF\x02\x01\x01\x00", ARCH_AARCH64).is_err());
    }

    #[test]
    fn app_bundle_root_detects_macos_bundle() {
        assert_eq!(
            app_bundle_root(Path::new("/Applications/DSMaster.app/Contents/MacOS/dsmaster")),
            Some(PathBuf::from("/Applications/DSMaster.app"))
        );
        assert_eq!(app_bundle_root(Path::new("/usr/local/bin/dsmaster")), None);
    }
}
