//! Device-permission setup on Linux (the counterpart of the Windows driver installers).
//!
//! Linux needs no extra kernel drivers, only access: one `pkexec` prompt installs DSMaster's
//! udev rules (`uaccess` on `/dev/uinput`, `/dev/uhid` and the DualSense hidraw/evdev nodes)
//! plus a modules-load.d entry. The Windows `DriverKind`s are kept so the UI stays
//! backend-agnostic; every kind installs the same rule set, so one prompt fixes all three.

use std::io;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::thread;

use parking_lot::Mutex;

const UDEV_RULES: &str = include_str!("../packaging/linux/70-dsmaster.rules");
const MODULES_LOAD_CONF: &str = include_str!("../packaging/linux/dsmaster-modules.conf");

const UDEV_RULES_DEST: &str = "/etc/udev/rules.d/70-dsmaster.rules";
const MODULES_LOAD_DEST: &str = "/etc/modules-load.d/dsmaster-modules.conf";
const PKEXEC: &str = "pkexec";
const SHELL: &str = "/bin/sh";
const HEREDOC_MARKER: &str = "DSMASTER_EOF";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriverKind {
    VigemBus,
    HidHide,
    UsbipWin2,
}

/// Whether DSMaster's udev rules are installed (by the in-app setup, `install.sh --system`,
/// or a distro package).
pub fn device_rules_installed() -> bool {
    [
        UDEV_RULES_DEST,
        "/usr/lib/udev/rules.d/70-dsmaster.rules",
        "/lib/udev/rules.d/70-dsmaster.rules",
    ]
    .iter()
    .any(|p| std::path::Path::new(p).is_file())
}

impl DriverKind {
    pub fn display_name(self) -> &'static str {
        match self {
            Self::VigemBus => "Virtual controllers",
            Self::HidHide => "Controller access",
            Self::UsbipWin2 => "Virtual DualSense",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DriverInstallPhase {
    Downloading,
    RunningInstaller,
    Finished(Result<(), String>),
}

pub struct DriverInstallJob {
    pub kind: DriverKind,
    phase: Arc<Mutex<DriverInstallPhase>>,
}

impl DriverInstallJob {
    pub fn spawn(kind: DriverKind) -> Self {
        let phase = Arc::new(Mutex::new(DriverInstallPhase::Downloading));
        let phase_bg = Arc::clone(&phase);

        let spawned = thread::Builder::new()
            .name("ds-drv-perms".to_owned())
            .spawn(move || {
                *phase_bg.lock() = DriverInstallPhase::RunningInstaller;
                let result = install_device_permissions();
                *phase_bg.lock() = DriverInstallPhase::Finished(result);
            });
        if let Err(err) = spawned {
            *phase.lock() = DriverInstallPhase::Finished(Err(format!(
                "Could not start the permission setup ({err})"
            )));
        }

        Self { kind, phase }
    }

    pub fn phase(&self) -> DriverInstallPhase {
        self.phase.lock().clone()
    }
}

/// Wraps `contents` in a quoted heredoc that writes `path` (the quoted marker disables all
/// shell expansion inside the body).
fn heredoc_write(path: &str, contents: &str) -> String {
    let mut body = contents.to_owned();
    if !body.ends_with('\n') {
        body.push('\n');
    }
    format!("cat > \"{path}\" <<'{HEREDOC_MARKER}'\n{body}{HEREDOC_MARKER}\n")
}

/// The root shell script run through `pkexec`: stage both files in a private temp dir,
/// `install -m 0644` them, load the modules and re-apply udev rules to existing devices.
fn build_install_script() -> String {
    wrap_exit_codes(&build_install_script_to(UDEV_RULES_DEST, MODULES_LOAD_DEST))
}

/// pkexec itself reports a canceled / denied authorization as exit 126 / 127; run the body
/// in a subshell and remap those codes (e.g. "command not found" = 127) so a failure inside
/// the script is never mistaken for an authorization problem.
fn wrap_exit_codes(body: &str) -> String {
    format!(
        "(\n{body})\n\
         rc=$?\n\
         if [ \"$rc\" -eq 126 ] || [ \"$rc\" -eq 127 ]; then exit 3; fi\n\
         exit \"$rc\"\n"
    )
}

fn build_install_script_to(rules_dest: &str, modules_dest: &str) -> String {
    let mut script = String::from(
        "set -e\n\
         umask 022\n\
         tmp=$(mktemp -d)\n\
         trap 'rm -rf \"$tmp\"' EXIT\n",
    );
    script.push_str(&heredoc_write("$tmp/rules", UDEV_RULES));
    script.push_str(&heredoc_write("$tmp/modules", MODULES_LOAD_CONF));
    script.push_str(&format!(
        "install -D -m 0644 \"$tmp/rules\" '{rules_dest}'\n\
         install -D -m 0644 \"$tmp/modules\" '{modules_dest}'\n\
         modprobe uinput || true\n\
         modprobe uhid || true\n\
         udevadm control --reload-rules\n\
         udevadm trigger --action=change --subsystem-match=misc --subsystem-match=hidraw \
         --subsystem-match=input\n\
         udevadm settle --timeout=10 || true\n"
    ));
    script
}

const TERMINAL_HINT: &str =
    "run ./install.sh --system from the DSMaster download folder in a terminal instead";

/// Maps a failed `pkexec` run to a user-facing message.
fn describe_pkexec_failure(code: Option<i32>, stderr: &str) -> String {
    let stderr = stderr.trim();
    if stderr.contains("No authentication agent found") {
        return format!("No password prompt is available on this desktop; {TERMINAL_HINT}");
    }
    match code {
        Some(126) => "Canceled".to_owned(),
        Some(127) => "Not authorized (wrong password or no administrator rights)".to_owned(),
        _ => match stderr.lines().last() {
            Some(detail) => format!("{detail}; {TERMINAL_HINT}"),
            None => format!("unexpected error; {TERMINAL_HINT}"),
        },
    }
}

fn install_device_permissions() -> Result<(), String> {
    let out = Command::new(PKEXEC)
        .arg(SHELL)
        .arg("-c")
        .arg(build_install_script())
        .stdin(Stdio::null())
        .output()
        .map_err(|e| {
            if e.kind() == io::ErrorKind::NotFound {
                format!("polkit (pkexec) is not installed; {TERMINAL_HINT}")
            } else {
                format!("Could not run pkexec ({e}); {TERMINAL_HINT}")
            }
        })?;
    if out.status.success() {
        Ok(())
    } else {
        Err(describe_pkexec_failure(
            out.status.code(),
            &String::from_utf8_lossy(&out.stderr),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules_cover_required_nodes() {
        for needle in [
            r#"KERNEL=="uinput", SUBSYSTEM=="misc", OPTIONS+="static_node=uinput", TAG+="uaccess""#,
            r#"KERNEL=="uhid", SUBSYSTEM=="misc", OPTIONS+="static_node=uhid", TAG+="uaccess""#,
        ] {
            assert!(UDEV_RULES.contains(needle), "missing rule: {needle}");
        }
        for pid in crate::protocol::constants::SUPPORTED_PIDS {
            let usb = format!(r#"ATTRS{{idVendor}}=="054c", ATTRS{{idProduct}}=="{pid:04x}""#);
            let bt = format!(r#"KERNELS=="*054C:{pid:04X}*""#);
            for id in [usb, bt] {
                for node in [r#"KERNEL=="hidraw*""#, r#"KERNEL=="event*""#] {
                    assert!(UDEV_RULES.contains(&format!("{node}, {id}")), "{node}, {id}");
                }
            }
        }
        let modules: Vec<&str> = MODULES_LOAD_CONF
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .collect();
        assert_eq!(modules, ["uinput", "uhid"]);
    }

    /// Runs the generated script with a stubbed root filesystem: every absolute destination
    /// and privileged tool is redirected so it can execute unprivileged.
    #[test]
    fn install_script_runs_in_sandbox() {
        assert!(
            !UDEV_RULES.contains(HEREDOC_MARKER) && !MODULES_LOAD_CONF.contains(HEREDOC_MARKER)
        );
        let root = std::env::temp_dir().join(format!("dsmaster-drv-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let bin = root.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        for tool in ["modprobe", "udevadm"] {
            let path = bin.join(tool);
            std::fs::write(
                &path,
                format!(
                    "#!/bin/sh\necho {tool} \"$@\" >> \"{}/log\"\n",
                    root.display()
                ),
            )
            .unwrap();
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let rules_dest = root.join("etc/udev/rules.d/70-dsmaster.rules");
        let modules_dest = root.join("etc/modules-load.d/dsmaster-modules.conf");
        let script =
            build_install_script_to(rules_dest.to_str().unwrap(), modules_dest.to_str().unwrap());
        let status = Command::new(SHELL)
            .arg("-c")
            .arg(&script)
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
            .status()
            .unwrap();
        assert!(status.success());
        let rules =
            std::fs::read_to_string(root.join("etc/udev/rules.d/70-dsmaster.rules")).unwrap();
        assert_eq!(rules, UDEV_RULES);
        let modules =
            std::fs::read_to_string(root.join("etc/modules-load.d/dsmaster-modules.conf")).unwrap();
        assert_eq!(modules, MODULES_LOAD_CONF);
        let log = std::fs::read_to_string(root.join("log")).unwrap();
        assert!(log.contains("modprobe uinput") && log.contains("modprobe uhid"));
        assert!(log.contains("udevadm control --reload-rules"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn script_failures_never_look_like_pkexec_auth_errors() {
        let run = |body: &str| {
            std::process::Command::new("sh")
                .arg("-c")
                .arg(wrap_exit_codes(body))
                .status()
                .unwrap()
                .code()
        };
        assert_eq!(run("set -e\ntrue\n"), Some(0));
        assert_eq!(run("set -e\nexit 1\n"), Some(1));
        assert_eq!(run("set -e\ndsmaster-no-such-command-xyz\n"), Some(3));
        assert_eq!(run("exit 126\n"), Some(3));
    }

    #[test]
    fn pkexec_failures_are_friendly() {
        assert_eq!(describe_pkexec_failure(Some(126), ""), "Canceled");
        assert!(describe_pkexec_failure(Some(127), "Not authorized").starts_with("Not authorized"));
        assert!(
            describe_pkexec_failure(Some(127), "No authentication agent found.")
                .contains("./install.sh --system")
        );
        assert!(
            describe_pkexec_failure(Some(1), "line1\nudevadm: boom\n")
                .starts_with("udevadm: boom;")
        );
    }
}
