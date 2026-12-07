//! Windows steps of the updater: Windows' built-in `curl.exe` / `tar.exe`, `dsmaster.exe`
//! validation, the in-place swap (with an elevated PowerShell helper when the install folder
//! needs administrator rights) and the relaunch.

use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::Duration;

use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};
use windows::Win32::UI::Shell::{SHELLEXECUTEINFOW, ShellExecuteExW, ShellExecuteW};
use windows::Win32::UI::WindowsAndMessaging::{SW_HIDE, SW_SHOWNORMAL};
use windows::core::PCWSTR;

use super::{
    PreparedUpdate, ReleaseAssetSpec, WAIT_PARENT_TIMEOUT_MS, WAIT_PID_ARG, WINDOWS_ARM64_ASSET,
    WINDOWS_X64_ASSET, check_release_url, old_binary_path, parse_wait_pid_from_args,
};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const MIN_EXE_BYTES: u64 = 100 * 1024;
const PE_SIGNATURE: &[u8; 4] = b"PE\0\0";
const IMAGE_FILE_MACHINE_AMD64: u16 = 0x8664;
const IMAGE_FILE_MACHINE_ARM64: u16 = 0xAA64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PeArch {
    machine: u16,
    label: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct WindowsArchSpec {
    asset: ReleaseAssetSpec,
    pe: PeArch,
    binary_hash_entry: Option<&'static str>,
    binary_hash_required: bool,
}

#[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
const ARCH_X64: WindowsArchSpec = WindowsArchSpec {
    asset: WINDOWS_X64_ASSET,
    pe: PeArch {
        machine: IMAGE_FILE_MACHINE_AMD64,
        label: "x64",
    },
    // Preserve the separate `dsmaster.exe` entry check on x64 (also required by v0.5.0 clients).
    binary_hash_entry: Some("dsmaster.exe"),
    binary_hash_required: true,
};

#[cfg_attr(not(target_arch = "aarch64"), allow(dead_code))]
const ARCH_ARM64: WindowsArchSpec = WindowsArchSpec {
    asset: WINDOWS_ARM64_ASSET,
    pe: PeArch {
        machine: IMAGE_FILE_MACHINE_ARM64,
        label: "ARM64",
    },
    // The zip checksum covers `dsmaster.exe`; skip the legacy x64 `dsmaster.exe` line in SHA256SUMS.txt.
    binary_hash_entry: None,
    binary_hash_required: false,
};

const CURRENT_ARCH: Option<WindowsArchSpec> = {
    #[cfg(target_arch = "x86_64")]
    {
        Some(ARCH_X64)
    }
    #[cfg(target_arch = "aarch64")]
    {
        Some(ARCH_ARM64)
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    {
        None
    }
};

pub(super) const CURL_PROGRAM: &str = "curl.exe";
pub(super) const RELEASE_ASSET: Option<ReleaseAssetSpec> = match CURRENT_ARCH {
    Some(spec) => Some(spec.asset),
    None => None,
};
pub(super) const BINARY_NAME: &str = "dsmaster.exe";
pub(super) const BINARY_HASH_ENTRY: Option<&str> = match CURRENT_ARCH {
    Some(spec) => spec.binary_hash_entry,
    None => None,
};
pub(super) const BINARY_HASH_REQUIRED: bool = match CURRENT_ARCH {
    Some(spec) => spec.binary_hash_required,
    None => false,
};

/// `curl.exe` without a console window.
pub(super) fn curl_command() -> Command {
    let mut cmd = Command::new(CURL_PROGRAM);
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd
}

pub(super) fn staging_root() -> PathBuf {
    std::env::temp_dir().join("DSMaster").join("updates")
}

/// Nothing to check up front: an install folder needing admin rights is handled at swap
/// time by the elevated helper.
pub(super) fn preflight_install() -> Result<(), String> {
    Ok(())
}

pub(super) fn extract_archive(archive: &Path, dest_dir: &Path) -> Result<(), String> {
    extract_zip(archive, dest_dir)
}

pub(super) fn locate_extracted_binary(extract_dir: &Path) -> Option<PathBuf> {
    locate_extracted_exe(extract_dir)
}

pub(super) fn validate_binary(path: &Path) -> Result<(), String> {
    validate_exe_file(path)
}

fn extract_zip(zip_path: &Path, dest_dir: &Path) -> Result<(), String> {
    let out = Command::new("tar.exe")
        .arg("-xf")
        .arg(zip_path)
        .arg("-C")
        .arg(dest_dir)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("Failed to invoke tar.exe: {e}"))?;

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

fn locate_extracted_exe(extract_dir: &Path) -> Option<PathBuf> {
    let direct = extract_dir.join("dsmaster.exe");
    if direct.is_file() {
        return Some(direct);
    }
    let nested = extract_dir.join("DSMaster").join("dsmaster.exe");
    if nested.is_file() {
        return Some(nested);
    }
    None
}

fn validate_exe_file(path: &Path) -> Result<(), String> {
    let expected = CURRENT_ARCH
        .ok_or_else(|| "Automatic updates are not available for this CPU architecture".to_owned())?
        .pe;
    validate_exe_file_for(path, expected)
}

fn validate_exe_file_for(path: &Path, expected: PeArch) -> Result<(), String> {
    let meta = fs::metadata(path).map_err(|e| format!("Staged binary unreadable: {e}"))?;
    if meta.len() < MIN_EXE_BYTES {
        return Err("Extracted dsmaster.exe is unexpectedly small".to_owned());
    }
    let mut f = File::open(path).map_err(|e| format!("Failed to open staged binary: {e}"))?;
    let mut dos_header = [0u8; 64];
    f.read_exact(&mut dos_header)
        .map_err(|e| format!("Failed to read staged binary header: {e}"))?;
    if &dos_header[..2] != b"MZ" {
        return Err("Extracted dsmaster.exe is not a valid Windows executable".to_owned());
    }
    let pe_offset = u32::from_le_bytes([
        dos_header[60],
        dos_header[61],
        dos_header[62],
        dos_header[63],
    ]) as u64;
    if pe_offset < 64 || pe_offset.saturating_add(6) > meta.len() {
        return Err("Extracted dsmaster.exe is not a valid Windows executable".to_owned());
    }
    f.seek(SeekFrom::Start(pe_offset))
        .map_err(|e| format!("Failed to seek to PE header: {e}"))?;
    let mut pe_header = [0u8; 6];
    f.read_exact(&mut pe_header)
        .map_err(|e| format!("Failed to read PE header: {e}"))?;
    if &pe_header[..4] != PE_SIGNATURE {
        return Err("Extracted dsmaster.exe is not a valid Windows executable".to_owned());
    }
    let machine = u16::from_le_bytes([pe_header[4], pe_header[5]]);
    if machine != expected.machine {
        return Err(format!(
            "Extracted dsmaster.exe is not a Windows {} executable",
            expected.label
        ));
    }
    Ok(())
}

#[derive(Debug)]
enum SwapError {
    PermissionDenied,
    Other(String),
}

fn swap_binary_in_place(current_exe: &Path, staged_exe: &Path) -> Result<(), SwapError> {
    let backup = old_binary_path(current_exe);
    if backup.exists()
        && let Err(e) = fs::remove_file(&backup)
    {
        return if e.kind() == io::ErrorKind::PermissionDenied {
            Err(SwapError::PermissionDenied)
        } else {
            Err(SwapError::Other(format!(
                "Failed to remove previous backup binary: {e}"
            )))
        };
    }

    if let Err(e) = fs::rename(current_exe, &backup) {
        return if e.kind() == io::ErrorKind::PermissionDenied {
            Err(SwapError::PermissionDenied)
        } else {
            Err(SwapError::Other(format!(
                "Failed to move running executable aside: {e}"
            )))
        };
    }

    if let Err(e) = fs::copy(staged_exe, current_exe) {
        let _ = fs::rename(&backup, current_exe);
        return if e.kind() == io::ErrorKind::PermissionDenied {
            Err(SwapError::PermissionDenied)
        } else {
            Err(SwapError::Other(format!(
                "Failed to copy updated executable into place: {e}"
            )))
        };
    }

    Ok(())
}

/// Applies a verified update and relaunches DSMaster.
///
/// `before_relaunch` is invoked only after the replacement has succeeded (or the
/// elevated helper has been accepted through UAC), so a failure or canceled UAC
/// prompt leaves the running app completely untouched.
pub fn apply_and_relaunch<F: FnOnce()>(
    prepared: &PreparedUpdate,
    before_relaunch: F,
) -> Result<(), String> {
    let current_exe =
        std::env::current_exe().map_err(|e| format!("Unable to resolve current exe path: {e}"))?;
    let current_pid = std::process::id();

    match swap_binary_in_place(&current_exe, &prepared.staged_exe) {
        Ok(()) => {
            before_relaunch();
            Command::new(&current_exe)
                .arg(WAIT_PID_ARG)
                .arg(current_pid.to_string())
                .spawn()
                .map_err(|e| format!("Updated binary installed, but failed to relaunch: {e}"))?;
            Ok(())
        }
        Err(SwapError::PermissionDenied) => {
            launch_elevated_swap_helper(&current_exe, &prepared.staged_exe, current_pid)?;
            before_relaunch();
            Ok(())
        }
        Err(SwapError::Other(msg)) => Err(msg),
    }
}

fn ps_single_quote(path: &Path) -> String {
    path.to_string_lossy().replace('\'', "''")
}

fn encode_utf16le_base64(text: &str) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut raw = Vec::with_capacity(text.len() * 2);
    for unit in text.encode_utf16() {
        raw.extend_from_slice(&unit.to_le_bytes());
    }
    let mut out = String::with_capacity(raw.len().div_ceil(3) * 4);
    for chunk in raw.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn launch_elevated_swap_helper(
    current_exe: &Path,
    staged_exe: &Path,
    parent_pid: u32,
) -> Result<(), String> {
    let exe_q = ps_single_quote(current_exe);
    let staged_q = ps_single_quote(staged_exe);
    let backup_q = ps_single_quote(&old_binary_path(current_exe));

    let script = format!(
        "$p = Get-Process -Id {parent_pid} -ErrorAction SilentlyContinue; \
         if ($p) {{ $p.WaitForExit(15000) | Out-Null }}; \
         if (Test-Path -LiteralPath '{backup_q}') {{ Remove-Item -LiteralPath '{backup_q}' -Force -ErrorAction SilentlyContinue }}; \
         Move-Item -LiteralPath '{exe_q}' -Destination '{backup_q}' -Force; \
         try {{ Copy-Item -LiteralPath '{staged_q}' -Destination '{exe_q}' -Force }} \
         catch {{ Move-Item -LiteralPath '{backup_q}' -Destination '{exe_q}' -Force; exit 1 }}; \
         Start-Process -FilePath '{exe_q}'"
    );

    let encoded = encode_utf16le_base64(&script);
    let verb = wide_null(OsStr::new("runas"));
    let file = wide_null(OsStr::new("powershell.exe"));
    let params_str =
        format!("-NoProfile -NonInteractive -WindowStyle Hidden -EncodedCommand {encoded}");
    let params = wide_null(OsStr::new(&params_str));

    let mut sei = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        lpVerb: PCWSTR(verb.as_ptr()),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(params.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };

    // SAFETY: `sei` points to valid NUL-terminated UTF-16 buffers for the duration of the call.
    unsafe {
        ShellExecuteExW(&mut sei)
            .map_err(|e| format!("Administrator permission was canceled or failed ({e})"))?;
    }
    Ok(())
}

pub fn open_release_url(url: &str) -> Result<(), String> {
    check_release_url(url)?;
    let verb = wide_null(OsStr::new("open"));
    let target = wide_null(OsStr::new(url));
    // SAFETY: `verb` and `target` are valid NUL-terminated UTF-16 strings.
    let res = unsafe {
        ShellExecuteW(
            None,
            PCWSTR(verb.as_ptr()),
            PCWSTR(target.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    if (res.0 as isize) <= 32 {
        return Err("Failed to open release notes in browser".to_owned());
    }
    Ok(())
}

/// When relaunched by an update, waits for the exiting previous process to finish
/// so the single-instance mutex and `.old` executable lock are released first.
pub fn wait_for_parent_exit_if_requested() {
    let Some(pid) = parse_wait_pid_from_args(std::env::args().skip(1)) else {
        return;
    };
    if pid == 0 || pid == std::process::id() {
        return;
    }
    // SAFETY: Standard Win32 synchronization wait on the parent process ID.
    unsafe {
        if let Ok(handle) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
            let _ = WaitForSingleObject(handle, WAIT_PARENT_TIMEOUT_MS);
            let _ = CloseHandle(handle);
        }
    }
}

/// Removes any leftover `dsmaster.exe.old` left behind by a previous update.
pub fn cleanup_old_binary() {
    let Ok(current_exe) = std::env::current_exe() else {
        return;
    };
    let backup = old_binary_path(&current_exe);
    if !backup.exists() {
        return;
    }
    for _ in 0..3 {
        if fs::remove_file(&backup).is_ok() {
            return;
        }
        thread::sleep(Duration::from_millis(100));
    }
}

fn wide_null(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_pe(machine: u16) -> Vec<u8> {
        let mut bin = vec![0u8; MIN_EXE_BYTES as usize];
        bin[..2].copy_from_slice(b"MZ");
        let pe_offset: u32 = 0x80;
        bin[60..64].copy_from_slice(&pe_offset.to_le_bytes());
        bin[0x80..0x84].copy_from_slice(PE_SIGNATURE);
        bin[0x84..0x86].copy_from_slice(&machine.to_le_bytes());
        bin
    }

    #[test]
    fn validates_pe_binaries_for_supported_arches() {
        let base = std::env::temp_dir().join(format!("dsmaster-pe-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();

        let x64_exe = base.join("x64.exe");
        fs::write(&x64_exe, fake_pe(IMAGE_FILE_MACHINE_AMD64)).unwrap();
        let arm64_exe = base.join("arm64.exe");
        fs::write(&arm64_exe, fake_pe(IMAGE_FILE_MACHINE_ARM64)).unwrap();

        assert!(validate_exe_file_for(&x64_exe, ARCH_X64.pe).is_ok());
        assert!(
            validate_exe_file_for(&arm64_exe, ARCH_X64.pe)
                .unwrap_err()
                .contains("x64")
        );
        assert!(validate_exe_file_for(&arm64_exe, ARCH_ARM64.pe).is_ok());
        assert!(
            validate_exe_file_for(&x64_exe, ARCH_ARM64.pe)
                .unwrap_err()
                .contains("ARM64")
        );

        let bad_sig = base.join("bad.exe");
        let mut elf = fake_pe(IMAGE_FILE_MACHINE_AMD64);
        elf[..4].copy_from_slice(b"\x7fELF");
        fs::write(&bad_sig, elf).unwrap();
        assert!(
            validate_exe_file_for(&bad_sig, ARCH_X64.pe)
                .unwrap_err()
                .contains("not a valid")
        );

        if CURRENT_ARCH.is_some() {
            assert!(validate_binary(&std::env::current_exe().unwrap()).is_ok());
        }
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn swap_binary_in_place_replaces_and_rolls_back_on_error() {
        let base = std::env::temp_dir().join(format!("dsmaster-swap-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();

        let current = base.join("dsmaster.exe");
        let staged = base.join("new.exe");
        let backup = old_binary_path(&current);

        fs::write(&current, b"old-binary").unwrap();
        fs::write(&staged, b"new-binary").unwrap();

        swap_binary_in_place(&current, &staged).unwrap();
        assert_eq!(fs::read(&current).unwrap(), b"new-binary");
        assert_eq!(fs::read(&backup).unwrap(), b"old-binary");

        // Rollback check when staged file is missing
        let missing = base.join("missing.exe");
        assert!(swap_binary_in_place(&current, &missing).is_err());
        assert_eq!(fs::read(&current).unwrap(), b"new-binary");

        let _ = fs::remove_dir_all(&base);
    }
}
