use std::ffi::{OsStr, OsString};

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub fn path_with_user_bins() -> Option<OsString> {
    let mut entries: Vec<std::path::PathBuf> = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect())
        .unwrap_or_default();
    let mut candidates = Vec::new();
    if let Some(home) = dirs::home_dir() {
        candidates.push(home.join(".local").join("bin"));
        candidates.push(home.join(".cursor").join("bin"));
        candidates.push(home.join("bin"));
    }
    #[cfg(not(windows))]
    {
        candidates.push("/opt/homebrew/bin".into());
        candidates.push("/usr/local/bin".into());
        candidates.push("/usr/bin".into());
        candidates.push("/bin".into());
    }
    #[cfg(windows)]
    {
        if let Some(local) = dirs::data_local_dir() {
            candidates.push(local.join("cursor-agent"));
        }
        if let Some(root) = std::env::var_os("SystemRoot") {
            candidates.push(std::path::PathBuf::from(root).join("System32"));
        }
    }
    for candidate in candidates {
        if candidate.is_dir() && !entries.contains(&candidate) {
            entries.push(candidate);
        }
    }
    std::env::join_paths(entries).ok()
}

fn add_user_bins(command: &mut tokio::process::Command) {
    if let Some(path) = path_with_user_bins() {
        command.env("PATH", path);
    }
}

fn add_user_bins_blocking(command: &mut std::process::Command) {
    if let Some(path) = path_with_user_bins() {
        command.env("PATH", path);
    }
}

pub fn command(program: impl AsRef<OsStr>) -> tokio::process::Command {
    #[cfg(windows)]
    {
        let mut command = tokio::process::Command::new(program);
        command.creation_flags(CREATE_NO_WINDOW);
        add_user_bins(&mut command);
        command
    }
    #[cfg(not(windows))]
    {
        let mut command = tokio::process::Command::new(program);
        add_user_bins(&mut command);
        command
    }
}

pub fn blocking_command(program: impl AsRef<OsStr>) -> std::process::Command {
    #[cfg(windows)]
    {
        let mut command = std::process::Command::new(program);
        std::os::windows::process::CommandExt::creation_flags(&mut command, CREATE_NO_WINDOW);
        add_user_bins_blocking(&mut command);
        command
    }
    #[cfg(not(windows))]
    {
        let mut command = std::process::Command::new(program);
        add_user_bins_blocking(&mut command);
        command
    }
}
