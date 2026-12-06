use eyre::{Result, bail};
use std::path::{Path, PathBuf};

const SYSTEMD_SERVICE: &str = "hyperlattice-mux.service";
const LAUNCHD_LABEL: &str = "com.hyperlattice.mux";

fn home_dir() -> Result<PathBuf> {
    dirs::home_dir().ok_or_else(|| eyre::eyre!("home folder unavailable"))
}

fn wrapper_path(root: &Path) -> PathBuf {
    root.join("service-run.sh")
}

fn shell_quote(value: &Path) -> String {
    format!("'{}'", value.to_string_lossy().replace('\'', "'\\''"))
}

fn wrapper_contents(executable: &Path, root: &Path) -> String {
    format!(
        "#!/bin/sh\nexec {} mux server run --root {}\n",
        shell_quote(executable),
        shell_quote(root)
    )
}

fn write_wrapper(root: &Path) -> Result<PathBuf> {
    std::fs::create_dir_all(root)?;
    let executable = std::env::current_exe()?;
    let path = wrapper_path(root);
    std::fs::write(&path, wrapper_contents(&executable, root))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(path)
}

fn systemd_quote(path: &Path) -> String {
    format!(
        "\"{}\"",
        path.to_string_lossy()
            .replace('\\', "\\\\")
            .replace('%', "%%")
            .replace('"', "\\\"")
    )
}

fn systemd_unit(wrapper: &Path) -> String {
    format!(
        "[Unit]\nDescription=Hyperlattice terminal multiplexor\n\n[Service]\nType=simple\nExecStart={}\nRestart=on-failure\nRestartSec=2\n\n[Install]\nWantedBy=default.target\n",
        systemd_quote(wrapper)
    )
}

fn systemd_unit_path() -> Result<PathBuf> {
    let home = home_dir()?;
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config"));
    Ok(config.join("systemd").join("user").join(SYSTEMD_SERVICE))
}

fn xml_escape(value: &Path) -> String {
    value
        .to_string_lossy()
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn launchd_plist(wrapper: &Path) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n<dict>\n  <key>Label</key>\n  <string>{LAUNCHD_LABEL}</string>\n  <key>ProgramArguments</key>\n  <array>\n    <string>{}</string>\n  </array>\n  <key>RunAtLoad</key>\n  <true/>\n  <key>KeepAlive</key>\n  <true/>\n</dict>\n</plist>\n",
        xml_escape(wrapper)
    )
}

fn launchd_plist_path() -> Result<PathBuf> {
    Ok(home_dir()?
        .join("Library")
        .join("LaunchAgents")
        .join(format!("{LAUNCHD_LABEL}.plist")))
}

fn run_command(program: &str, args: &[&str], required: bool) -> Result<()> {
    let output = std::process::Command::new(program).args(args).output();
    match output {
        Ok(output) if output.status.success() => Ok(()),
        Ok(output) if !required => {
            let _ = output;
            Ok(())
        }
        Ok(output) => bail!(
            "{program} failed with status {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ),
        Err(error) if !required => {
            let _ = error;
            Ok(())
        }
        Err(error) => bail!("could not run {program}: {error}"),
    }
}

pub fn install(root: &Path) -> Result<String> {
    std::fs::create_dir_all(root)?;
    let root = root.canonicalize()?;
    let wrapper = write_wrapper(&root)?;
    if cfg!(target_os = "linux") {
        let unit = systemd_unit_path()?;
        if let Some(parent) = unit.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&unit, systemd_unit(&wrapper))?;
        run_command("systemctl", &["--user", "daemon-reload"], true)?;
        run_command(
            "systemctl",
            &["--user", "enable", "--now", SYSTEMD_SERVICE],
            true,
        )?;
        Ok(format!(
            "installed and started systemd user service {}",
            unit.display()
        ))
    } else if cfg!(target_os = "macos") {
        let plist = launchd_plist_path()?;
        if let Some(parent) = plist.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&plist, launchd_plist(&wrapper))?;
        let plist_text = plist.to_string_lossy().into_owned();
        run_command("launchctl", &["unload", "-w", &plist_text], false)?;
        run_command("launchctl", &["load", "-w", &plist_text], true)?;
        Ok(format!(
            "installed and started launchd agent {}",
            plist.display()
        ))
    } else {
        bail!("mux service installation currently supports systemd on Linux and launchd on macOS")
    }
}

pub fn uninstall(root: &Path) -> Result<String> {
    let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    if cfg!(target_os = "linux") {
        let unit = systemd_unit_path()?;
        run_command(
            "systemctl",
            &["--user", "disable", "--now", SYSTEMD_SERVICE],
            false,
        )?;
        if unit.exists() {
            std::fs::remove_file(&unit)?;
        }
        run_command("systemctl", &["--user", "daemon-reload"], false)?;
        let _ = std::fs::remove_file(wrapper_path(&root));
        Ok(format!("removed systemd user service {}", unit.display()))
    } else if cfg!(target_os = "macos") {
        let plist = launchd_plist_path()?;
        let plist_text = plist.to_string_lossy().into_owned();
        run_command("launchctl", &["unload", "-w", &plist_text], false)?;
        if plist.exists() {
            std::fs::remove_file(&plist)?;
        }
        let _ = std::fs::remove_file(wrapper_path(&root));
        Ok(format!("removed launchd agent {}", plist.display()))
    } else {
        bail!("mux service installation currently supports systemd on Linux and launchd on macOS")
    }
}

pub fn status() -> Result<String> {
    if cfg!(target_os = "linux") {
        let unit = systemd_unit_path()?;
        if !unit.exists() {
            return Ok(format!(
                "service not installed (expected at {})",
                unit.display()
            ));
        }
        let output = std::process::Command::new("systemctl")
            .args(["--user", "is-active", SYSTEMD_SERVICE])
            .output()?;
        let state = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        Ok(format!(
            "systemd user service {}: {}",
            unit.display(),
            if state.is_empty() { "unknown" } else { &state }
        ))
    } else if cfg!(target_os = "macos") {
        let plist = launchd_plist_path()?;
        if !plist.exists() {
            return Ok(format!(
                "service not installed (expected at {})",
                plist.display()
            ));
        }
        let output = std::process::Command::new("launchctl")
            .args(["list", LAUNCHD_LABEL])
            .output()?;
        if output.status.success() {
            Ok(format!("launchd agent {}: running", plist.display()))
        } else {
            Ok(format!("launchd agent {}: not running", plist.display()))
        }
    } else {
        bail!("mux service status currently supports systemd on Linux and launchd on macOS")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrapper_invokes_the_mux_server_with_shell_quoted_paths() {
        let text = wrapper_contents(Path::new("/tmp/hyper lattice"), Path::new("/tmp/mux's"));
        assert!(text.starts_with("#!/bin/sh\nexec "));
        assert!(text.contains("'/tmp/hyper lattice' mux server run"));
        assert!(text.contains("--root '/tmp/mux'\\''"));
    }

    #[test]
    fn service_definitions_are_persistent_and_restartable() {
        let wrapper = Path::new("/tmp/hyper lattice/service-run.sh");
        let unit = systemd_unit(wrapper);
        assert!(unit.contains("Restart=on-failure"));
        assert!(unit.contains("WantedBy=default.target"));
        assert!(unit.contains("\"/tmp/hyper lattice/service-run.sh\""));
        assert!(systemd_unit(Path::new("/tmp/100%/svc")).contains("/tmp/100%%/svc"));
        let plist = launchd_plist(Path::new("/tmp/a&b"));
        assert!(plist.contains("<true/>"));
        assert!(plist.contains("/tmp/a&amp;b"));
    }
}
