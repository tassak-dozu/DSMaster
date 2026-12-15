//! Launch-at-login on macOS via a per-user LaunchAgent (`~/Library/LaunchAgents/com.dsmaster.app.plist`).

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

const PLIST_LABEL: &str = "com.dsmaster.app";
const PLIST_FILE_NAME: &str = "com.dsmaster.app.plist";

fn launch_agent_file() -> Option<PathBuf> {
    let home = PathBuf::from(std::env::var_os("HOME")?);
    home.is_absolute()
        .then(|| home.join("Library").join("LaunchAgents").join(PLIST_FILE_NAME))
}

fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

fn build_plist(exe_path: &Path) -> Result<String, String> {
    let raw = exe_path
        .to_str()
        .ok_or_else(|| "Executable path is not valid UTF-8".to_owned())?;
    let escaped = xml_escape(raw);
    Ok(format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \
         \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n\
         <dict>\n\
             <key>Label</key>\n\
             <string>{PLIST_LABEL}</string>\n\
             <key>ProgramArguments</key>\n\
             <array>\n\
                 <string>{escaped}</string>\n\
             </array>\n\
             <key>RunAtLoad</key>\n\
             <true/>\n\
             <key>ProcessType</key>\n\
             <string>Interactive</string>\n\
         </dict>\n\
         </plist>\n"
    ))
}

fn is_enabled_at(file: &Path) -> bool {
    fs::read_to_string(file).is_ok_and(|c| !c.contains("<key>Disabled</key>\n    <true/>"))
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
    let plist = build_plist(exe_path)?;
    let dir = file.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(dir).map_err(|e| format!("Could not create {}: {e}", dir.display()))?;
    let tmp = file.with_extension("plist.tmp");
    fs::write(&tmp, plist)
        .and_then(|()| fs::rename(&tmp, file))
        .map_err(|e| {
            let _ = fs::remove_file(&tmp);
            format!("Could not write {}: {e}", file.display())
        })
}

pub fn is_run_at_startup_enabled() -> bool {
    launch_agent_file().is_some_and(|f| is_enabled_at(&f))
}

pub fn set_run_at_startup(enabled: bool) -> Result<(), String> {
    let file = launch_agent_file()
        .ok_or_else(|| "Cannot find LaunchAgents folder (HOME is not set)".to_owned())?;
    let exe = if enabled {
        std::env::current_exe().map_err(|e| e.to_string())?
    } else {
        PathBuf::new()
    };
    set_enabled_at(&file, enabled, &exe)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xml_escaping_handles_special_chars() {
        assert_eq!(xml_escape("/Applications/A&B <1>.app"), "/Applications/A&amp;B &lt;1&gt;.app");
    }

    #[test]
    fn enable_disable_roundtrip() {
        let root = std::env::temp_dir().join(format!("dsmaster-launchagent-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let file = root.join(PLIST_FILE_NAME);
        assert!(!is_enabled_at(&file));

        set_enabled_at(
            &file,
            true,
            Path::new("/Applications/DSMaster.app/Contents/MacOS/dsmaster"),
        )
        .unwrap();
        assert!(is_enabled_at(&file));
        let body = fs::read_to_string(&file).unwrap();
        assert!(body.contains("<string>com.dsmaster.app</string>"));
        assert!(body.contains("/Applications/DSMaster.app/Contents/MacOS/dsmaster"));

        set_enabled_at(&file, false, Path::new("")).unwrap();
        assert!(!file.exists());
        let _ = fs::remove_dir_all(&root);
    }
}
