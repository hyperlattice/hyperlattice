use eyre::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const SSH: &str = "ssh";
const RSYNC: &str = "rsync";

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct RemoteConfig {
    #[serde(default)]
    pub remotes: BTreeMap<String, Remote>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Remote {
    pub host: String,
    pub user: Option<String>,
    pub port: Option<u16>,
    pub path: String,
    pub identity: Option<PathBuf>,
}

impl Remote {
    pub fn destination(&self) -> String {
        match &self.user {
            Some(user) => format!("{user}@{}", self.host),
            None => self.host.clone(),
        }
    }
}

pub fn config_path(config: &Path) -> PathBuf {
    config.join("remotes.toml")
}

pub fn load(config: &Path) -> Result<RemoteConfig> {
    let path = config_path(config);
    if !path.exists() {
        return Ok(RemoteConfig::default());
    }
    let text = std::fs::read_to_string(&path)
        .with_context(|| format!("could not read {}", path.display()))?;
    toml::from_str(&text).with_context(|| format!("could not parse {}", path.display()))
}

fn save(config: &Path, remotes: &RemoteConfig) -> Result<()> {
    std::fs::create_dir_all(config)?;
    let text = toml::to_string_pretty(remotes)?;
    let path = config_path(config);
    let tmp = config.join(".remotes.toml.tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(tmp, path)?;
    Ok(())
}

pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

pub fn add(config: &Path, name: &str, remote: Remote, force: bool) -> Result<()> {
    if !valid_name(name) {
        bail!("remote names may contain only letters, numbers, dots, dashes, and underscores");
    }
    if remote.host.trim().is_empty() {
        bail!("remote host cannot be empty");
    }
    if remote.path.trim().is_empty() {
        bail!("remote path cannot be empty");
    }
    let mut config_file = load(config)?;
    if config_file.remotes.contains_key(name) && !force {
        bail!("remote {name} already exists; pass --force to replace it");
    }
    config_file.remotes.insert(name.to_owned(), remote);
    save(config, &config_file)
}

pub fn remove(config: &Path, name: &str) -> Result<bool> {
    let mut config_file = load(config)?;
    let removed = config_file.remotes.remove(name).is_some();
    if removed {
        save(config, &config_file)?;
    }
    Ok(removed)
}

pub fn get(config: &Path, name: &str) -> Result<Remote> {
    load(config)?
        .remotes
        .get(name)
        .cloned()
        .ok_or_else(|| eyre::eyre!("no remote named {name}"))
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn remote_path(path: &str) -> String {
    if path == "~" {
        "$HOME".into()
    } else if let Some(rest) = path.strip_prefix("~/") {
        format!("$HOME/{}", shell_quote(rest))
    } else {
        shell_quote(path)
    }
}

fn ssh_command(remote: &Remote) -> Command {
    ssh_command_with_options(remote, &[])
}

fn ssh_command_with_options(remote: &Remote, options: &[&str]) -> Command {
    let mut command = Command::new(SSH);
    if let Some(port) = remote.port {
        command.arg("-p").arg(port.to_string());
    }
    if let Some(identity) = &remote.identity {
        command.arg("-i").arg(identity);
    }
    command.arg("-o").arg("BatchMode=yes");
    command.args(options);
    command.arg(remote.destination());
    command
}

fn ssh_shell_string(remote: &Remote) -> String {
    let mut parts = vec![SSH.to_owned(), "-o".into(), "BatchMode=yes".into()];
    if let Some(port) = remote.port {
        parts.push("-p".into());
        parts.push(port.to_string());
    }
    if let Some(identity) = &remote.identity {
        parts.push("-i".into());
        parts.push(identity.to_string_lossy().into_owned());
    }
    parts
        .into_iter()
        .map(|part| shell_quote(&part))
        .collect::<Vec<_>>()
        .join(" ")
}

fn run_status(command: &mut Command, what: &str) -> Result<i32> {
    let status = command
        .status()
        .with_context(|| format!("could not start {what}"))?;
    Ok(status.code().unwrap_or(1))
}

fn run_status_with_input(command: &mut Command, what: &str, input: &[u8]) -> Result<i32> {
    let mut child = command
        .stdin(Stdio::piped())
        .spawn()
        .with_context(|| format!("could not start {what}"))?;
    let write_result = child.stdin.take().expect("piped stdin").write_all(input);
    let status = child
        .wait()
        .with_context(|| format!("could not wait for {what}"))?;
    match write_result {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe => {}
        Err(error) => return Err(error).context("could not send remote command"),
    }
    Ok(status.code().unwrap_or(1))
}

fn random_hex(bytes: usize) -> Result<String> {
    let mut entropy = vec![0_u8; bytes];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut entropy)?;
    Ok(entropy.iter().map(|byte| format!("{byte:02x}")).collect())
}

pub fn sync(
    remote: &Remote,
    local: &Path,
    delete: bool,
    excludes: &[String],
    dry_run: bool,
) -> Result<i32> {
    if !local.is_dir() {
        bail!("local workspace {} is not a folder", local.display());
    }
    let mut mkdir = ssh_command(remote);
    mkdir.arg(format!("mkdir -p {}", remote_path(&remote.path)));
    let code = run_status(&mut mkdir, "ssh")?;
    if code != 0 {
        return Ok(code);
    }
    let mut source = local.as_os_str().to_os_string();
    source.push("/");
    let mut command = Command::new(RSYNC);
    command
        .arg("-az")
        .arg("--omit-dir-times")
        .arg("--exclude")
        .arg("target/")
        .arg("--exclude")
        .arg("node_modules/")
        .arg("--exclude")
        .arg(".venv/")
        .arg("--exclude")
        .arg(".hyperlattice/");
    for exclude in excludes {
        if exclude.trim().is_empty() {
            bail!("sync exclude patterns cannot be empty");
        }
        command.arg("--exclude").arg(exclude);
    }
    if delete {
        command.arg("--delete");
    }
    if dry_run {
        command.arg("--dry-run").arg("--itemize-changes");
    }
    command
        .arg("-e")
        .arg(ssh_shell_string(remote))
        .arg(source)
        .arg(format!(
            "{}:{}/",
            remote.destination(),
            remote_path(&remote.path)
        ));
    run_status(&mut command, "rsync")
}

#[derive(Clone, Debug, Serialize)]
pub struct DoctorReport {
    pub local_ssh: bool,
    pub local_rsync: bool,
    pub connect: bool,
    pub workspace: bool,
    pub remote_rsync: bool,
}

impl DoctorReport {
    pub fn healthy(&self) -> bool {
        self.local_ssh && self.local_rsync && self.connect && self.workspace && self.remote_rsync
    }
}

fn quiet_status(command: &mut Command, what: &str) -> Result<i32> {
    let status = command
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .with_context(|| format!("could not start {what}"))?;
    Ok(status.code().unwrap_or(1))
}

fn local_tool(name: &str, version_arg: &str) -> bool {
    Command::new(name)
        .arg(version_arg)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

pub fn doctor(remote: &Remote) -> Result<DoctorReport> {
    let local_ssh = local_tool(SSH, "-V");
    let local_rsync = local_tool(RSYNC, "--version");
    let mut connect = ssh_command(remote);
    connect.arg("true");
    let connect = quiet_status(&mut connect, "ssh")? == 0;
    let workspace = if connect {
        let mut command = ssh_command(remote);
        command.arg(format!(
            "test -d {0} && test -w {0}",
            remote_path(&remote.path)
        ));
        quiet_status(&mut command, "ssh")? == 0
    } else {
        false
    };
    let remote_rsync = if connect {
        let mut command = ssh_command(remote);
        command.arg("command -v rsync >/dev/null 2>&1");
        quiet_status(&mut command, "ssh")? == 0
    } else {
        false
    };
    Ok(DoctorReport {
        local_ssh,
        local_rsync,
        connect,
        workspace,
        remote_rsync,
    })
}

fn workspace_remote_path(remote: &Remote, path: &str) -> String {
    if path.starts_with('/') || path == "~" || path.starts_with("~/") {
        remote_path(path)
    } else {
        format!("{}/{}", remote_path(&remote.path), shell_quote(path))
    }
}

fn rsync_command(remote: &Remote) -> Command {
    let mut command = Command::new(RSYNC);
    command.arg("-az").arg("-e").arg(ssh_shell_string(remote));
    command
}

pub fn push(remote: &Remote, local: &Path, target: &str) -> Result<i32> {
    if !local.exists() {
        bail!("local path {} does not exist", local.display());
    }
    let target = workspace_remote_path(remote, target);
    let mut mkdir = ssh_command(remote);
    mkdir.arg(format!("mkdir -p \"$(dirname {target})\""));
    let code = run_status(&mut mkdir, "ssh")?;
    if code != 0 {
        return Ok(code);
    }
    let mut command = rsync_command(remote);
    command
        .arg(local)
        .arg(format!("{}:{target}", remote.destination()));
    run_status(&mut command, "rsync")
}

pub fn pull(remote: &Remote, source: &str, local: &Path) -> Result<i32> {
    if let Some(parent) = local.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let source = workspace_remote_path(remote, source);
    let mut command = rsync_command(remote);
    command
        .arg(format!("{}:{source}", remote.destination()))
        .arg(local);
    run_status(&mut command, "rsync")
}

pub fn tunnel(remote: &Remote, local: &[String], reverse: &[String]) -> Result<i32> {
    if local.is_empty() && reverse.is_empty() {
        bail!("remote tunnel needs at least one --local or --remote forwarding rule");
    }
    let mut command = ssh_command_with_options(remote, &["-N"]);
    for spec in local {
        command.arg("-L").arg(spec);
    }
    for spec in reverse {
        command.arg("-R").arg(spec);
    }
    run_status(&mut command, "ssh")
}

pub fn shell(remote: &Remote) -> Result<i32> {
    let mut command = ssh_command_with_options(remote, &["-t"]);
    command.arg(format!(
        "cd {} && exec ${{SHELL:-/bin/sh}} -l",
        remote_path(&remote.path)
    ));
    run_status(&mut command, "ssh")
}

fn env_assignment(value: &str) -> Result<String> {
    let Some((name, text)) = value.split_once('=') else {
        bail!("remote environment variables use NAME=value");
    };
    let mut chars = name.chars();
    if !chars
        .next()
        .is_some_and(|c| c == '_' || c.is_ascii_alphabetic())
        || !chars.all(|c| c == '_' || c.is_ascii_alphanumeric())
    {
        bail!("invalid remote environment variable name {name}");
    }
    Ok(format!("{name}={text}"))
}

pub fn run(
    remote: &Remote,
    local: Option<&Path>,
    sync_first: bool,
    delete: bool,
    excludes: &[String],
    env: &[String],
    args: &[String],
) -> Result<i32> {
    if args.is_empty() {
        bail!("remote run needs a command after --");
    }
    let assignments = env
        .iter()
        .map(|value| env_assignment(value))
        .collect::<Result<Vec<_>>>()?;
    if sync_first {
        let local = local.ok_or_else(|| eyre::eyre!("--sync needs a local workspace path"))?;
        let code = sync(remote, local, delete, excludes, false)?;
        if code != 0 {
            return Ok(code);
        }
    }
    let mut command_line = String::from("exec env");
    for assignment in &assignments {
        command_line.push(' ');
        command_line.push_str(&shell_quote(assignment));
    }
    for arg in args {
        command_line.push(' ');
        command_line.push_str(&shell_quote(arg));
    }
    let script = format!(
        "cd {} || exit 1\n{}\n",
        remote_path(&remote.path),
        command_line
    );
    let script_path = format!("/tmp/hyperlattice-run-{}.sh", random_hex(16)?);
    let mut upload = ssh_command(remote);
    upload.arg(format!("umask 077 && cat > {}", shell_quote(&script_path)));
    let code = run_status_with_input(&mut upload, "ssh", script.as_bytes())?;
    if code != 0 {
        return Ok(code);
    }
    let quoted_path = shell_quote(&script_path);
    let mut command = ssh_command(remote);
    command.arg(format!(
        "sh {quoted_path}; rc=$?; rm -f {quoted_path}; exit $rc"
    ));
    run_status(&mut command, "ssh")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remotes_round_trip_and_validate_names() {
        let dir = tempfile::tempdir().unwrap();
        let remote = Remote {
            host: "builder.example".into(),
            user: Some("ubuntu".into()),
            port: Some(2222),
            path: "~/work/project".into(),
            identity: Some(PathBuf::from("/home/me/.ssh/builder")),
        };
        add(dir.path(), "builder", remote.clone(), false).unwrap();
        assert_eq!(get(dir.path(), "builder").unwrap(), remote);
        assert!(add(dir.path(), "builder", remote, false).is_err());
        assert!(valid_name("build-box.1"));
        assert!(!valid_name("bad/name"));
        assert!(remove(dir.path(), "builder").unwrap());
        assert!(!remove(dir.path(), "builder").unwrap());
    }

    #[test]
    fn shell_quoting_preserves_single_quotes() {
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
        assert_eq!(remote_path("cloud/project"), "'cloud/project'");
        assert_eq!(remote_path("~/work/project"), "$HOME/'work/project'");
    }
    #[test]
    fn remote_environment_assignments_validate_names() {
        assert_eq!(
            env_assignment("GREETING=it's here").unwrap(),
            "GREETING=it's here"
        );
        assert!(env_assignment("BAD-NAME=x").is_err());
        assert!(env_assignment("MISSING").is_err());
    }
}
