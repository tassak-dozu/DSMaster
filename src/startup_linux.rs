//! Launch-at-login on Linux via the XDG Autostart specification.
//!
//! Enabling writes `$XDG_CONFIG_HOME/autostart/dsmaster.desktop` launching the running binary
//! (or `$APPIMAGE` when running from an AppImage). Disabling removes it — or, when a
//! system-wide entry exists in `$XDG_CONFIG_DIRS/autostart`, writes a `Hidden=true` user
//! override as the spec requires.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

const DESKTOP_FILE_NAME: &str = "dsmaster.desktop";

/// Resolved autostart locations (overridable in tests).
#[derive(Debug, Clone)]
struct AutostartDirs {
    /// `$XDG_CONFIG_HOME/autostart` (default `~/.config/autostart`).
    user: Option<PathBuf>,
    /// `$XDG_CONFIG_DIRS/*/autostart` (default `/etc/xdg/autostart`), most important first.
    system: Vec<PathBuf>,
}

impl AutostartDirs {
    fn from_env() -> Self {
        let absolute = |p: PathBuf| p.is_absolute().then_some(p);
        let config_home = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .and_then(absolute)
            .or_else(|| {
                std::env::var_os("HOME")
                    .map(PathBuf::from)
                    .and_then(absolute)
                    .map(|h| h.join(".config"))
            });
        let config_dirs = std::env::var("XDG_CONFIG_DIRS")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| "/etc/xdg".to_owned());
        Self {
            user: config_home.map(|d| d.join("autostart")),
            system: config_dirs
                .split(':')
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .map(|p| p.join("autostart"))
                .collect(),
        }
    }

    fn user_file(&self) -> Option<PathBuf> {
        self.user.as_ref().map(|d| d.join(DESKTOP_FILE_NAME))
    }

    fn system_file(&self) -> Option<PathBuf> {
        self.system
            .iter()
            .map(|d| d.join(DESKTOP_FILE_NAME))
            .find(|f| f.is_file())
    }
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

fn is_enabled_in(dirs: &AutostartDirs) -> bool {
    // A user entry overrides a system-wide entry of the same name.
    let file = match dirs.user_file().filter(|f| f.is_file()) {
        Some(f) => f,
        None => match dirs.system_file() {
            Some(f) => f,
            None => return false,
        },
    };
    fs::read_to_string(file).is_ok_and(|c| entry_is_enabled(&c))
}

fn write_atomically(path: &Path, contents: &str) -> io::Result<()> {
    let tmp = path.with_extension("desktop.tmp");
    fs::write(&tmp, contents)?;
    fs::rename(&tmp, path).inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })
}

fn set_enabled_in(dirs: &AutostartDirs, enabled: bool, exe_path: &Path) -> Result<(), String> {
    let user_dir = dirs
        .user
        .as_ref()
        .ok_or_else(|| "Cannot locate the autostart folder (HOME is not set)".to_owned())?;
    let user_file = user_dir.join(DESKTOP_FILE_NAME);

    if enabled {
        let exec = format_startup_command(exe_path)?;
        fs::create_dir_all(user_dir)
            .map_err(|e| format!("Failed to create {}: {e}", user_dir.display()))?;
        write_atomically(&user_file, &desktop_entry(&exec))
            .map_err(|e| format!("Failed to write {}: {e}", user_file.display()))
    } else if dirs.system_file().is_some() {
        fs::create_dir_all(user_dir)
            .map_err(|e| format!("Failed to create {}: {e}", user_dir.display()))?;
        write_atomically(
            &user_file,
            "[Desktop Entry]\nType=Application\nName=DSMaster\nHidden=true\n",
        )
        .map_err(|e| format!("Failed to write {}: {e}", user_file.display()))
    } else {
        match fs::remove_file(&user_file) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!("Failed to remove {}: {e}", user_file.display())),
        }
    }
}

/// The binary to launch at login: the AppImage itself when running from one.
fn startup_target() -> Result<PathBuf, String> {
    if let Some(appimage) = std::env::var_os("APPIMAGE").map(PathBuf::from)
        && appimage.is_absolute()
        && appimage.is_file()
    {
        return Ok(appimage);
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    Ok(live_exe_path(exe))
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
    let original = PathBuf::from(std::ffi::OsStr::from_bytes(&bytes[..bytes.len() - SUFFIX.len()]));
    if original.is_file() { original } else { exe }
}

pub fn is_run_at_startup_enabled() -> bool {
    is_enabled_in(&AutostartDirs::from_env())
}

pub fn set_run_at_startup(enabled: bool) -> Result<(), String> {
    let target = if enabled {
        startup_target()?
    } else {
        PathBuf::new()
    };
    set_enabled_in(&AutostartDirs::from_env(), enabled, &target)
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

    struct TempDirs {
        root: PathBuf,
        dirs: AutostartDirs,
    }

    impl TempDirs {
        fn new(tag: &str) -> Self {
            let root = std::env::temp_dir()
                .join(format!("dsmaster-autostart-{tag}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(&root).unwrap();
            let dirs = AutostartDirs {
                user: Some(root.join("config/autostart")),
                system: vec![root.join("xdg/autostart")],
            };
            Self { root, dirs }
        }
    }

    impl Drop for TempDirs {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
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
        let t = TempDirs::new("roundtrip");
        assert!(!is_enabled_in(&t.dirs));

        set_enabled_in(&t.dirs, true, Path::new("/usr/local/bin/dsmaster")).unwrap();
        assert!(is_enabled_in(&t.dirs));
        let written = fs::read_to_string(t.dirs.user_file().unwrap()).unwrap();
        assert!(written.starts_with("[Desktop Entry]\n"));
        assert!(written.contains("Exec=\"/usr/local/bin/dsmaster\"\n"));
        assert!(written.contains("Icon=dsmaster\n"));

        set_enabled_in(&t.dirs, false, Path::new("")).unwrap();
        assert!(!is_enabled_in(&t.dirs));
        assert!(!t.dirs.user_file().unwrap().exists());
        // Disabling twice is fine.
        set_enabled_in(&t.dirs, false, Path::new("")).unwrap();
    }

    #[test]
    fn honors_hidden_and_gnome_enabled_keys() {
        let t = TempDirs::new("keys");
        let user = t.dirs.user_file().unwrap();
        fs::create_dir_all(user.parent().unwrap()).unwrap();

        fs::write(&user, "[Desktop Entry]\nType=Application\nHidden=true\n").unwrap();
        assert!(!is_enabled_in(&t.dirs));
        fs::write(&user, "[Desktop Entry]\nX-GNOME-Autostart-enabled=false\n").unwrap();
        assert!(!is_enabled_in(&t.dirs));
        // Keys outside the main group don't count.
        fs::write(
            &user,
            "[Desktop Entry]\nExec=x\n[Desktop Action a]\nHidden=true\n",
        )
        .unwrap();
        assert!(is_enabled_in(&t.dirs));
    }

    #[test]
    fn system_entry_is_overridden_not_deleted() {
        let t = TempDirs::new("system");
        let system = t.dirs.system[0].join(DESKTOP_FILE_NAME);
        fs::create_dir_all(system.parent().unwrap()).unwrap();
        fs::write(&system, desktop_entry("dsmaster")).unwrap();
        assert!(is_enabled_in(&t.dirs));

        set_enabled_in(&t.dirs, false, Path::new("")).unwrap();
        assert!(system.exists());
        assert!(!is_enabled_in(&t.dirs));

        set_enabled_in(&t.dirs, true, Path::new("/opt/dsmaster")).unwrap();
        assert!(is_enabled_in(&t.dirs));
    }
}
