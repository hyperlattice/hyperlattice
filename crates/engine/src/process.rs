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

static GIT_PROGRAM: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();

pub fn git_command() -> std::process::Command {
    let mut command = blocking_command(git_program());
    command.env("LANGUAGE", "C");
    command
}

#[cfg(target_os = "macos")]
pub(crate) fn low_priority_git_command() -> std::process::Command {
    static TASKPOLICY: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let taskpolicy =
        *TASKPOLICY.get_or_init(|| std::path::Path::new("/usr/sbin/taskpolicy").is_file());
    let mut command = if taskpolicy {
        let mut command = blocking_command("/usr/sbin/taskpolicy");
        command.arg("-b");
        command
    } else {
        let mut command = blocking_command("/usr/bin/nice");
        command.args(["-n", "10"]);
        command
    };
    command.arg(git_program());
    command.env("LANGUAGE", "C");
    command
}

fn git_program() -> &'static std::path::Path {
    GIT_PROGRAM.get_or_init(resolve_git_program)
}

#[cfg(target_os = "macos")]
fn resolve_git_program() -> std::path::PathBuf {
    if path_lookup("git").as_deref() == Some(std::path::Path::new("/usr/bin/git"))
        && let Some(git) = xcrun_git()
    {
        return git;
    }
    std::path::PathBuf::from("git")
}

#[cfg(not(target_os = "macos"))]
fn resolve_git_program() -> std::path::PathBuf {
    std::path::PathBuf::from("git")
}

#[cfg(target_os = "macos")]
fn path_lookup(program: &str) -> Option<std::path::PathBuf> {
    path_with_user_bins().and_then(|path| {
        std::env::split_paths(&path)
            .map(|entry| entry.join(program))
            .find(|candidate| {
                candidate.is_file()
                    && std::fs::metadata(candidate)
                        .map(|metadata| {
                            use std::os::unix::fs::PermissionsExt as _;
                            metadata.permissions().mode() & 0o111 != 0
                        })
                        .unwrap_or(false)
            })
    })
}

#[cfg(target_os = "macos")]
fn xcrun_git() -> Option<std::path::PathBuf> {
    let output = std::process::Command::new("/usr/bin/xcrun")
        .args(["--find", "git"])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8(output.stdout).ok()?;
    let path = std::path::PathBuf::from(text.trim());
    (path.is_absolute() && path.is_file()).then_some(path)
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

#[cfg(test)]
mod tests {
    #[test]
    fn git_commands_use_english_messages() {
        let command = super::git_command();
        assert!(command.get_envs().any(|(name, value)| {
            name == "LANGUAGE" && value.is_some_and(|value| value == "C")
        }));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn xcode_git_resolution_is_absolute_when_the_shim_is_first() {
        if super::path_lookup("git").as_deref() == Some(std::path::Path::new("/usr/bin/git"))
            && let Some(path) = super::xcrun_git()
        {
            assert!(path.is_absolute());
            assert!(path.is_file());
        }
    }
}
