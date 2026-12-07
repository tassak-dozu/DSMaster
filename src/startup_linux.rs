//! Launch-at-login on Linux: an XDG autostart entry in `$XDG_CONFIG_HOME/autostart`.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

const DESKTOP_FILE_NAME: &str = "dsmaster.desktop";

/// `$XDG_CONFIG_HOME/autostart/dsmaster.desktop` (default `~/.config/autostart`).
fn autostart_file() -> Option<PathBuf> {
    let absolute = |p: PathBuf| p.is_absolute().then_some(p);
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .and_then(absolute)
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .and_then(absolute)
                .map(|h| h.join(".config"))
        })
        .map(|d| d.join("autostart").join(DESKTOP_FILE_NAME))
}

/// Quotes one `Exec` argument per the Desktop Entry spec: the argument is wrapped in double
/// quotes with `"`, `` ` ``, `$` and `\` backslash-escaped, then the result is escaped as a
/// desktop-entry string value (`\` → `\\`) and `%` is doubled (field-code escape).
fn format_startup_command(exe_path: &Path) -> Result<String, String> {
    let raw = exe_path
        .to_str()
        .ok_or_else(|| "Executable path is not valid UTF-8".to_owned())?;
    if raw.chars().any(char::is_control) {
        return Err("Executable path contains control characters".to_owned());
    }
    let mut quoted = String::with_capacity(raw.len() + 2);
    quoted.push('"');
    for ch in raw.chars() {
        if matches!(ch, '"' | '`' | '$' | '\\') {
            quoted.push('\\');
        }
        quoted.push(ch);
    }
    quoted.push('"');
    Ok(quoted.replace('\\', "\\\\").replace('%', "%%"))
}

fn desktop_entry(exec: &str) -> String {
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=DSMaster\n\
         Comment=DualSense controller manager\n\
         Exec={exec}\n\
         Icon=dsmaster\n\
         Terminal=false\n\
         StartupNotify=false\n\
         X-GNOME-Autostart-enabled=true\n"
    )
}

/// Whether a parsed autostart entry is active (`Hidden` / `X-GNOME-Autostart-enabled`).
fn entry_is_enabled(contents: &str) -> bool {
    let mut in_main_group = false;
    for line in contents.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_main_group = line == "[Desktop Entry]";
            continue;
        }
        if !in_main_group {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let (key, value) = (key.trim(), value.trim());
        match key {
            "Hidden" if value.eq_ignore_ascii_case("true") => return false,
            "X-GNOME-Autostart-enabled" if value.eq_ignore_ascii_case("false") => return false,
            _ => {}
        }
    }
    true
}

fn is_enabled_at(file: &Path) -> bool {
    fs::read_to_string(file).is_ok_and(|c| entry_is_enabled(&c))
}

fn set_enabled_at(file: &Path, enabled: bool, exe_path: &Path) -> Result<(), String> {
    if !enabled {
        return match fs::remove_file(file) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => {
                Err(format!("Could not remove {}: {e}", file.display()))
            }
            _ => Ok(()),
        };
    }
    let exec = format_startup_command(exe_path)?;
    let dir = file.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(dir).map_err(|e| format!("Could not create {}: {e}", dir.display()))?;
    // Write to a temp file and rename, so a half-written entry is never picked up.
    let tmp = file.with_extension("desktop.tmp");
    fs::write(&tmp, desktop_entry(&exec))
        .and_then(|()| fs::rename(&tmp, file))
        .map_err(|e| {
            let _ = fs::remove_file(&tmp);
            format!("Could not write {}: {e}", file.display())
        })
}

/// When the running binary was replaced on disk (e.g. `install.sh` re-run or an update while
/// DSMaster is open), `/proc/self/exe` resolves to `"<path> (deleted)"`. The replacement lives
/// at the original path, so autostart should point there.
fn live_exe_path(exe: PathBuf) -> PathBuf {
    use std::os::unix::ffi::OsStrExt;
    const SUFFIX: &[u8] = b" (deleted)";
    let bytes = exe.as_os_str().as_bytes();
    if exe.exists() || !bytes.ends_with(SUFFIX) {
        return exe;
    }
    let original = PathBuf::from(std::ffi::OsStr::from_bytes(
        &bytes[..bytes.len() - SUFFIX.len()],
    ));
    if original.is_file() { original } else { exe }
}

pub fn is_run_at_startup_enabled() -> bool {
    autostart_file().is_some_and(|f| is_enabled_at(&f))
}

pub fn set_run_at_startup(enabled: bool) -> Result<(), String> {
    let file = autostart_file()
        .ok_or_else(|| "Cannot find your autostart folder (HOME is not set)".to_owned())?;
    let exe = if enabled {
        live_exe_path(std::env::current_exe().map_err(|e| e.to_string())?)
    } else {
        PathBuf::new()
    };
    set_enabled_at(&file, enabled, &exe)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deleted_exe_path_falls_back_to_the_replacement() {
        let dir = std::env::temp_dir().join(format!("dsm-live-exe-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let bin = dir.join("dsmaster");
        std::fs::write(&bin, b"x").unwrap();
        let deleted = PathBuf::from(format!("{} (deleted)", bin.display()));
        assert_eq!(live_exe_path(deleted.clone()), bin);
        assert_eq!(live_exe_path(bin.clone()), bin);
        std::fs::remove_file(&bin).unwrap();
        assert_eq!(live_exe_path(deleted.clone()), deleted);
        let _ = std::fs::remove_dir(&dir);
    }

    fn temp_file(tag: &str) -> PathBuf {
        let root =
            std::env::temp_dir().join(format!("dsmaster-autostart-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        root.join("autostart").join(DESKTOP_FILE_NAME)
    }

    #[test]
    fn formats_quoted_exec_per_desktop_entry_spec() {
        assert_eq!(
            format_startup_command(Path::new("/opt/DSMaster/dsmaster")).unwrap(),
            r#""/opt/DSMaster/dsmaster""#
        );
        assert_eq!(
            format_startup_command(Path::new("/home/a b/$x`y\"z\\w%1/ds")).unwrap(),
            r#""/home/a b/\\$x\\`y\\"z\\\\w%%1/ds""#
        );
        assert!(format_startup_command(Path::new("/tmp/bad\nname")).is_err());
    }

    #[test]
    fn enable_disable_roundtrip() {
        let file = temp_file("roundtrip");
        assert!(!is_enabled_at(&file));

        set_enabled_at(&file, true, Path::new("/usr/local/bin/dsmaster")).unwrap();
        assert!(is_enabled_at(&file));
        let written = fs::read_to_string(&file).unwrap();
        assert!(written.starts_with("[Desktop Entry]\n"));
        assert!(written.contains("Exec=\"/usr/local/bin/dsmaster\"\n"));

        set_enabled_at(&file, false, Path::new("")).unwrap();
        assert!(!file.exists());
        // Disabling twice is fine.
        set_enabled_at(&file, false, Path::new("")).unwrap();
        let _ = fs::remove_dir_all(file.parent().unwrap().parent().unwrap());
    }

    #[test]
    fn honors_hidden_and_gnome_enabled_keys() {
        assert!(!entry_is_enabled(
            "[Desktop Entry]\nType=Application\nHidden=true\n"
        ));
        assert!(!entry_is_enabled(
            "[Desktop Entry]\nX-GNOME-Autostart-enabled=false\n"
        ));
        // Keys outside the main group don't count.
        assert!(entry_is_enabled(
            "[Desktop Entry]\nExec=x\n[Desktop Action a]\nHidden=true\n"
        ));
    }
}
