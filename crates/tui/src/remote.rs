use eyre::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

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
    pub jump: Option<String>,
    pub keepalive: Option<u16>,
    pub control_persist: Option<u16>,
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

fn control_path() -> Option<PathBuf> {
    dirs::home_dir().map(|home| home.join(".ssh").join("hyperlattice-%C"))
}

fn ensure_control_dir() {
    if let Some(path) = control_path().and_then(|path| path.parent().map(Path::to_owned)) {
        let _ = std::fs::create_dir_all(&path);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700));
        }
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
    if let Some(jump) = &remote.jump {
        command.arg("-J").arg(jump);
    }
    command.arg("-o").arg("BatchMode=yes");
    if let Some(keepalive) = remote.keepalive {
        command
            .arg("-o")
            .arg(format!("ServerAliveInterval={keepalive}"));
    }
    if let Some(persist) = remote.control_persist {
        ensure_control_dir();
        command.arg("-o").arg("ControlMaster=auto");
        command.arg("-o").arg(format!("ControlPersist={persist}"));
        if let Some(path) = control_path() {
            command
                .arg("-o")
                .arg(format!("ControlPath={}", path.display()));
        }
    }
    command.args(options);
    command.arg(remote.destination());
    command
}

fn ssh_shell_string(remote: &Remote) -> String {
    if remote.control_persist.is_some() {
        ensure_control_dir();
    }
    let mut parts = vec![SSH.to_owned(), "-o".into(), "BatchMode=yes".into()];
    if let Some(port) = remote.port {
        parts.push("-p".into());
        parts.push(port.to_string());
    }
    if let Some(identity) = &remote.identity {
        parts.push("-i".into());
        parts.push(identity.to_string_lossy().into_owned());
    }
    if let Some(jump) = &remote.jump {
        parts.push("-J".into());
        parts.push(jump.clone());
    }
    if let Some(keepalive) = remote.keepalive {
        parts.push("-o".into());
        parts.push(format!("ServerAliveInterval={keepalive}"));
    }
    if let Some(persist) = remote.control_persist {
        parts.push("-o".into());
        parts.push("ControlMaster=auto".into());
        parts.push("-o".into());
        parts.push(format!("ControlPersist={persist}"));
        if let Some(path) = control_path() {
            parts.push("-o".into());
            parts.push(format!("ControlPath={}", path.display()));
        }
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

fn run_status_with_timeout(
    command: &mut Command,
    what: &str,
    timeout_seconds: Option<u64>,
) -> Result<i32> {
    let Some(timeout_seconds) = timeout_seconds else {
        return run_status(command, what);
    };
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        command.process_group(0);
    }
    let mut child = command
        .spawn()
        .with_context(|| format!("could not start {what}"))?;
    let started = std::time::Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status.code().unwrap_or(1));
        }
        if started.elapsed() >= std::time::Duration::from_secs(timeout_seconds) {
            #[cfg(unix)]
            {
                if let Some(pid) = rustix::process::Pid::from_raw(child.id() as i32) {
                    let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
                }
            }
            #[cfg(not(unix))]
            let _ = child.kill();
            let _ = child.wait();
            eprintln!("remote command timed out after {timeout_seconds}s");
            return Ok(124);
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

#[allow(clippy::too_many_arguments)]
pub fn sync(
    remote: &Remote,
    local: &Path,
    delete: bool,
    excludes: &[String],
    dry_run: bool,
    download: bool,
    bandwidth_limit: Option<u64>,
    checksum: bool,
    partial: bool,
    stats: bool,
    files_from: &[PathBuf],
    exclude_files: &[PathBuf],
) -> Result<i32> {
    if download {
        std::fs::create_dir_all(local)?;
    }
    if !local.is_dir() {
        bail!("local workspace {} is not a folder", local.display());
    }
    if !download {
        let mut mkdir = ssh_command(remote);
        mkdir.arg(format!("mkdir -p {}", remote_path(&remote.path)));
        let code = run_status(&mut mkdir, "ssh")?;
        if code != 0 {
            return Ok(code);
        }
    }
    let mut local_root = local.as_os_str().to_os_string();
    local_root.push("/");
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
    for exclude_file in exclude_files {
        if exclude_file.as_os_str().is_empty() {
            bail!("sync exclude file paths cannot be empty");
        }
        if !exclude_file.is_file() {
            bail!(
                "sync exclude file {} does not exist",
                exclude_file.display()
            );
        }
        command.arg(format!("--exclude-from={}", exclude_file.display()));
    }
    if delete {
        command.arg("--delete");
    }
    if dry_run {
        command.arg("--dry-run").arg("--itemize-changes");
    }
    if let Some(limit) = bandwidth_limit {
        command.arg(format!("--bwlimit={limit}"));
    }
    if checksum {
        command.arg("--checksum");
    }
    if partial {
        command.arg("--partial");
    }
    if stats {
        command.arg("--stats");
    }
    for list in files_from {
        command.arg(format!("--files-from={}", list.display()));
    }
    let remote_root = format!("{}:{}/", remote.destination(), remote_path(&remote.path));
    command.arg("-e").arg(ssh_shell_string(remote));
    if download {
        command.arg(remote_root).arg(local_root);
    } else {
        command.arg(local_root).arg(remote_root);
    }
    run_status(&mut command, "rsync")
}

#[derive(Clone, Debug, Serialize)]
pub struct DoctorReport {
    pub local_ssh: bool,
    pub local_rsync: bool,
    pub connect: bool,
    pub workspace: bool,
    pub remote_rsync: bool,
    pub remote_hyperlattice: bool,
}

impl DoctorReport {
    pub fn healthy(&self) -> bool {
        self.local_ssh
            && self.local_rsync
            && self.connect
            && self.workspace
            && self.remote_rsync
            && self.remote_hyperlattice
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
    let remote_hyperlattice = if connect {
        let binary = remote_path("~/.local/bin/hyperlattice");
        let mut command = ssh_command(remote);
        command.arg(format!(
            "test -x {binary} || command -v hyperlattice >/dev/null 2>&1"
        ));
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
        remote_hyperlattice,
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

pub fn tunnel(
    remote: &Remote,
    local: &[String],
    reverse: &[String],
    background: bool,
) -> Result<i32> {
    if local.is_empty() && reverse.is_empty() {
        bail!("remote tunnel needs at least one --local or --remote forwarding rule");
    }
    let options: Vec<&str> = if background {
        vec!["-N", "-f", "-o", "ExitOnForwardFailure=yes"]
    } else {
        vec!["-N"]
    };
    let mut command = ssh_command_with_options(remote, &options);
    for spec in local {
        command.arg("-L").arg(spec);
    }
    for spec in reverse {
        command.arg("-R").arg(spec);
    }
    run_status(&mut command, "ssh")
}

fn ssh_output(remote: &Remote, script: &str) -> Result<(i32, String)> {
    let mut command = ssh_command(remote);
    command.arg(script);
    let output = command.output().with_context(|| "could not start ssh")?;
    Ok((
        output.status.code().unwrap_or(1),
        String::from_utf8_lossy(&output.stdout).into_owned(),
    ))
}

fn uname_arch(value: &str) -> &str {
    match value {
        "arm64" => "aarch64",
        other => other,
    }
}

fn compatible_platform(system: &str, arch: &str) -> bool {
    let system = match system {
        "Linux" => "linux",
        "Darwin" => "macos",
        other => other,
    };
    system == std::env::consts::OS && uname_arch(arch) == std::env::consts::ARCH
}

pub fn bootstrap(remote: &Remote, script: Option<&Path>) -> Result<i32> {
    if !local_tool(RSYNC, "--version") {
        bail!("bootstrap needs rsync installed locally");
    }
    let executable = std::env::current_exe()?.canonicalize()?;
    if !executable.is_file() {
        bail!("the current Hyperlattice executable is not available");
    }
    let (code, uname) = ssh_output(remote, "uname -s && uname -m")?;
    if code != 0 {
        return Ok(code);
    }
    let mut lines = uname.lines();
    let system = lines.next().unwrap_or_default().trim();
    let arch = lines.next().unwrap_or_default().trim();
    if !compatible_platform(system, arch) {
        bail!(
            "remote platform {system}/{arch} does not match this executable ({}/{})",
            std::env::consts::OS,
            std::env::consts::ARCH
        );
    }
    let install_dir = remote_path("~/.local/bin");
    let target = format!("{}/hyperlattice", install_dir);
    let mut mkdir = ssh_command(remote);
    mkdir.arg(format!("mkdir -p {install_dir}"));
    let code = run_status(&mut mkdir, "ssh")?;
    if code != 0 {
        return Ok(code);
    }
    let mut copy = rsync_command(remote);
    copy.arg(&executable)
        .arg(format!("{}:{target}", remote.destination()));
    let code = run_status(&mut copy, "rsync")?;
    if code != 0 {
        return Ok(code);
    }
    let mut chmod = ssh_command(remote);
    chmod.arg(format!(
        "chmod 755 {target} && {target} --version >/dev/null"
    ));
    let code = run_status(&mut chmod, "ssh")?;
    if code != 0 {
        return Ok(code);
    }
    if let Some(script) = script {
        if !script.is_file() {
            bail!("bootstrap script {} does not exist", script.display());
        }
        let input = std::fs::File::open(script)?;
        let mut setup = ssh_command(remote);
        setup.arg("sh -s");
        setup.stdin(std::process::Stdio::from(input));
        return run_status(&mut setup, "ssh");
    }
    Ok(code)
}

pub fn snapshot(remote: &Remote, output: &Path, force: bool, excludes: &[String]) -> Result<i32> {
    if let Some(parent) = output.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let file = if force {
        std::fs::File::create(output)?
    } else {
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(output)
            .with_context(|| {
                format!(
                    "could not create {}; pass --force to replace it",
                    output.display()
                )
            })?
    };
    let mut tar = String::from("tar -czf -");
    for exclude in excludes {
        if exclude.trim().is_empty() {
            bail!("snapshot exclude patterns cannot be empty");
        }
        tar.push_str(" --exclude=");
        tar.push_str(&shell_quote(exclude));
    }
    tar.push_str(&format!(" -C {} .", remote_path(&remote.path)));
    let mut command = ssh_command(remote);
    command.arg(tar);
    command.stdout(std::process::Stdio::from(file.try_clone()?));
    let code = run_status(&mut command, "ssh")?;
    file.sync_all()?;
    if code != 0 {
        drop(file);
        let _ = std::fs::remove_file(output);
    }
    Ok(code)
}

pub fn restore(remote: &Remote, input: &Path) -> Result<i32> {
    if !input.is_file() {
        bail!("snapshot {} does not exist", input.display());
    }
    let mut mkdir = ssh_command(remote);
    mkdir.arg(format!("mkdir -p {}", remote_path(&remote.path)));
    let code = run_status(&mut mkdir, "ssh")?;
    if code != 0 {
        return Ok(code);
    }
    let file = std::fs::File::open(input)?;
    let mut command = ssh_command(remote);
    command.arg(format!("tar -xzf - -C {}", remote_path(&remote.path)));
    command.stdin(std::process::Stdio::from(file));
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

fn parse_env(value: &str) -> Result<(String, String)> {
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
    Ok((name.to_owned(), text.to_owned()))
}

pub fn load_env_file(path: &Path) -> Result<Vec<String>> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("could not read environment file {}", path.display()))?;
    let mut env = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line);
        let (name, value) = parse_env(line).map_err(|error| {
            eyre::eyre!(
                "invalid environment line {} in {}: {error}",
                index + 1,
                path.display()
            )
        })?;
        env.push(format!("{name}={value}"));
    }
    Ok(env)
}

fn env_assignment(value: &str) -> Result<String> {
    let (name, text) = parse_env(value)?;
    Ok(format!("{name}={}", shell_quote(&text)))
}

#[derive(Default)]
pub struct RunOptions<'a> {
    pub local: Option<&'a Path>,
    pub sync_first: bool,
    pub download_back: bool,
    pub delete: bool,
    pub excludes: &'a [String],
    pub env: &'a [String],
    pub timeout_seconds: Option<u64>,
    pub background: bool,
    pub job_name: Option<&'a str>,
}

fn valid_job_id(job: &str) -> bool {
    valid_name(job) && job.len() <= 128 && job != "." && job != ".."
}

fn new_job_id() -> String {
    let uuid = uuid::Uuid::new_v4().simple().to_string();
    format!(
        "{}-{}",
        chrono::Utc::now().format("%Y%m%dT%H%M%SZ"),
        &uuid[..8]
    )
}

fn job_relative_path(job: &str, file: &str) -> String {
    format!(".hyperlattice/jobs/{job}/{file}")
}

fn job_remote_path(remote: &Remote, job: &str, file: &str) -> String {
    format!(
        "{}/{}",
        remote_path(&remote.path),
        shell_quote(&job_relative_path(job, file))
    )
}

pub fn validate_job_id(job: &str) -> Result<()> {
    if valid_job_id(job) {
        Ok(())
    } else {
        bail!("remote job ids may contain only letters, numbers, dots, dashes, and underscores")
    }
}

pub fn job_list(remote: &Remote) -> Result<(i32, String)> {
    let workspace = remote_path(&remote.path);
    let script = format!(
        "cd {workspace} || exit 1\nroot='.hyperlattice/jobs'\ntest -d \"$root\" || exit 0\nfor dir in \"$root\"/*; do\n  test -d \"$dir\" || continue\n  job=${{dir##*/}}\n  pidfile=\"$dir/pid\"\n  statusfile=\"$dir/status\"\n  if test -f \"$pidfile\" && kill -0 \"$(cat \"$pidfile\")\" 2>/dev/null; then\n    state=running\n    exit_status=-\n  elif test -f \"$statusfile\"; then\n    state=finished\n    exit_status=$(cat \"$statusfile\")\n  elif test -f \"$pidfile\"; then\n    state=finished\n    exit_status=unknown\n  else\n    state=unknown\n    exit_status=unknown\n  fi\n  printf '%s\\t%s\\t%s\\n' \"$job\" \"$state\" \"$exit_status\"\ndone\n"
    );
    ssh_output(remote, &script)
}

pub fn job_clean(remote: &Remote, dry_run: bool) -> Result<(i32, String)> {
    let workspace = remote_path(&remote.path);
    let action = if dry_run {
        "printf '%s\\tdry-run\\n' \"$job\""
    } else {
        "if rm -rf \"$dir\"; then printf '%s\\tcleaned\\n' \"$job\"; else printf '%s\\terror\\n' \"$job\"; fi"
    };
    let script = format!(
        "cd {workspace} || exit 1\nroot='.hyperlattice/jobs'\ntest -d \"$root\" || exit 0\nfor dir in \"$root\"/*; do\n  test -d \"$dir\" || continue\n  job=${{dir##*/}}\n  pidfile=\"$dir/pid\"\n  statusfile=\"$dir/status\"\n  if test -f \"$pidfile\" && kill -0 \"$(cat \"$pidfile\")\" 2>/dev/null; then\n    printf '%s\\tskipped-running\\n' \"$job\"\n  elif test -f \"$pidfile\" || test -f \"$statusfile\"; then\n    {action}\n  else\n    printf '%s\\tskipped-unknown\\n' \"$job\"\n  fi\ndone\n"
    );
    ssh_output(remote, &script)
}

pub fn job_log(remote: &Remote, job: &str) -> Result<i32> {
    job_log_options(remote, job, None, false, None)
}

pub fn job_log_options(
    remote: &Remote,
    job: &str,
    tail: Option<u64>,
    follow: bool,
    timeout_seconds: Option<u64>,
) -> Result<i32> {
    validate_job_id(job)?;
    let path = job_remote_path(remote, job, "output.log");
    let script = match (tail, follow) {
        (Some(lines), true) => format!("tail -n {lines} -f {path}"),
        (Some(lines), false) => format!("tail -n {lines} {path}"),
        (None, true) => format!("tail -f {path}"),
        (None, false) => format!("cat {path}"),
    };
    let mut command = ssh_command(remote);
    command.arg(script);
    run_status_with_timeout(&mut command, "ssh", timeout_seconds)
}

pub fn job_status(remote: &Remote, job: &str) -> Result<(i32, String)> {
    validate_job_id(job)?;
    let pid = job_remote_path(remote, job, "pid");
    let status = job_remote_path(remote, job, "status");
    let script = format!(
        "if test -f {pid} && kill -0 \"$(cat {pid})\" 2>/dev/null; then echo running; elif test -f {status}; then printf 'finished\\t'; cat {status}; elif test -f {pid}; then echo 'finished\\tunknown'; else echo missing; exit 1; fi"
    );
    let (code, output) = ssh_output(remote, &script)?;
    Ok((code, output))
}

pub fn job_wait(remote: &Remote, job: &str, timeout_seconds: Option<u64>) -> Result<i32> {
    validate_job_id(job)?;
    let pid = job_remote_path(remote, job, "pid");
    let status = job_remote_path(remote, job, "status");
    let timeout = timeout_seconds.unwrap_or(0);
    let script = format!(
        "elapsed=0
while test -f {pid} && kill -0 \"$(cat {pid})\" 2>/dev/null; do
  if test {timeout} -gt 0 && test \"$elapsed\" -ge {timeout}; then
    echo 'wait\ttimeout'
    exit 124
  fi
  sleep 1
  elapsed=$((elapsed + 1))
done
if test -f {status}; then
  code=\"$(cat {status})\"
  printf 'finished\t%s\n' \"$code\"
  exit \"$code\"
fi
echo 'finished\tunknown'
exit 1"
    );
    let mut command = ssh_command(remote);
    command.arg(script);
    run_status(&mut command, "ssh")
}

pub fn job_download(
    remote: &Remote,
    job: &str,
    output: &Path,
    force: bool,
    timeout_seconds: Option<u64>,
) -> Result<i32> {
    validate_job_id(job)?;
    if output.exists() {
        if !output.is_dir() {
            bail!("job download output {} is not a folder", output.display());
        }
        if !force && std::fs::read_dir(output)?.next().is_some() {
            bail!(
                "job download output {} is not empty; pass --force to reuse it",
                output.display()
            );
        }
    } else {
        std::fs::create_dir_all(output)?;
    }
    let mut local_root = output.as_os_str().to_os_string();
    local_root.push("/");
    let job_dir = shell_quote(&format!(".hyperlattice/jobs/{job}/"));
    let remote_source = format!(
        "{}:{}/{}",
        remote.destination(),
        remote_path(&remote.path),
        job_dir
    );
    let mut command = rsync_command(remote);
    command.arg(remote_source).arg(local_root);
    run_status_with_timeout(&mut command, "rsync", timeout_seconds)
}

pub fn job_rerun(remote: &Remote, job: &str, job_name: Option<&str>) -> Result<(i32, String)> {
    validate_job_id(job)?;
    let new_job = job_name.map(str::to_owned).unwrap_or_else(new_job_id);
    validate_job_id(&new_job)?;
    let workspace = remote_path(&remote.path);
    let source = shell_quote(&job_relative_path(job, "run.sh"));
    let jobs_root = shell_quote(".hyperlattice/jobs");
    let job_dir = shell_quote(&format!(".hyperlattice/jobs/{new_job}"));
    let runner = shell_quote(&job_relative_path(&new_job, "run.sh"));
    let source_command = shell_quote(&job_relative_path(job, "command"));
    let command_file = shell_quote(&job_relative_path(&new_job, "command"));
    let log = shell_quote(&job_relative_path(&new_job, "output.log"));
    let status = shell_quote(&job_relative_path(&new_job, "status"));
    let pid_file = shell_quote(&job_relative_path(&new_job, "pid"));
    let script = format!(
        "cd {workspace} || exit 1\ntest -f {source} || {{ echo 'remote job has no reusable command' >&2; exit 1; }}\nmkdir -p {jobs_root} || exit 1\ntest ! -e {job_dir} || {{ echo 'remote job already exists' >&2; exit 1; }}\nmkdir {job_dir} || exit 1\nchmod 700 {job_dir} || exit 1\ncp {source} {runner} || exit 1\ncp {source_command} {command_file} 2>/dev/null || true\nchmod 600 {runner} {command_file} 2>/dev/null || true\nrm -f {log} {status} {pid_file}\nif command -v setsid >/dev/null 2>&1; then\n  nohup setsid sh {runner} > {log} 2>&1 < /dev/null &\nelse\n  nohup sh {runner} > {log} 2>&1 < /dev/null &\nfi\npid=$!\nprintf '%s\\n' \"$pid\" > {pid_file}\n"
    );
    let mut command = ssh_command(remote);
    command.arg(script);
    let output = command.output().with_context(|| "could not start ssh")?;
    if !output.status.success() {
        eprint!("{}", String::from_utf8_lossy(&output.stderr));
    }
    Ok((output.status.code().unwrap_or(1), new_job))
}

pub fn job_stop(remote: &Remote, job: &str, force: bool) -> Result<i32> {
    validate_job_id(job)?;
    let pid = job_remote_path(remote, job, "pid");
    let signal = if force { "KILL" } else { "TERM" };
    let mut command = ssh_command(remote);
    command.arg(format!(
        "test -f {pid} || exit 1\njob_pid=$(cat {pid})\nkill -{signal} -\"$job_pid\" 2>/dev/null || kill -{signal} \"$job_pid\" 2>/dev/null"
    ));
    run_status(&mut command, "ssh")
}

pub fn run(remote: &Remote, options: RunOptions<'_>, args: &[String]) -> Result<i32> {
    if args.is_empty() {
        bail!("remote run needs a command after --");
    }
    if let Some(job_name) = options.job_name {
        validate_job_id(job_name)?;
    }
    if options.sync_first {
        let local = options
            .local
            .ok_or_else(|| eyre::eyre!("--sync needs a local workspace path"))?;
        let code = sync(
            remote,
            local,
            options.delete,
            options.excludes,
            false,
            false,
            None,
            false,
            false,
            false,
            &[],
            &[],
        )?;
        if code != 0 {
            return Ok(code);
        }
    }
    let joined = args
        .iter()
        .map(|arg| shell_quote(arg))
        .collect::<Vec<_>>()
        .join(" ");
    let env = options
        .env
        .iter()
        .map(|value| env_assignment(value))
        .collect::<Result<Vec<_>>>()?
        .join(" ");
    let env = if env.is_empty() {
        env
    } else {
        format!("{env} ")
    };
    if options.background {
        let job = options
            .job_name
            .map(str::to_owned)
            .unwrap_or_else(new_job_id);
        validate_job_id(&job)?;
        let jobs_root = shell_quote(".hyperlattice/jobs");
        let job_dir = shell_quote(&format!(".hyperlattice/jobs/{job}"));
        let log = shell_quote(&job_relative_path(&job, "output.log"));
        let pid_file = shell_quote(&job_relative_path(&job, "pid"));
        let command_file = shell_quote(&job_relative_path(&job, "command"));
        let runner = shell_quote(&job_relative_path(&job, "run.sh"));
        let shell_command = format!("{env}{joined}");
        let runner_content = format!(
            "#!/bin/sh\n{shell_command}\ncode=$?\nprintf '%s\\n' \"$code\" > \"$(dirname \"$0\")/status\"\nexit \"$code\"\n"
        );
        let script = format!(
            "cd {workspace} || exit 1\nmkdir -p {jobs_root} || exit 1\ntest ! -e {job_dir} || {{ echo 'remote job already exists' >&2; exit 1; }}\nmkdir {job_dir} || exit 1\nchmod 700 {job_dir} || exit 1\nprintf '%s' {runner_content} > {runner} || exit 1\nprintf '%s\\n' {shell_command} > {command_file} || exit 1\nchmod 600 {runner} {command_file} || exit 1\nif command -v setsid >/dev/null 2>&1; then\n  nohup setsid sh {runner} > {log} 2>&1 < /dev/null &\nelse\n  nohup sh {runner} > {log} 2>&1 < /dev/null &\nfi\npid=$!\nprintf '%s\\n' \"$pid\" | tee {pid_file}\n",
            workspace = remote_path(&remote.path),
            runner_content = shell_quote(&runner_content),
            shell_command = shell_quote(&shell_command),
        );
        let mut command = ssh_command(remote);
        command.arg(script);
        let output = command.output().with_context(|| "could not start ssh")?;
        if !output.status.success() {
            eprint!("{}", String::from_utf8_lossy(&output.stderr));
            return Ok(output.status.code().unwrap_or(1));
        }
        let pid = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        if pid.is_empty() || !pid.chars().all(|c| c.is_ascii_digit()) {
            bail!("remote job did not report a numeric process id");
        }
        println!("Started remote job {job} with pid {pid}");
        println!(
            "log\t{}/.hyperlattice/jobs/{job}/output.log",
            remote.path.trim_end_matches('/')
        );
        return Ok(0);
    }
    let remote_command = format!("cd {} && {env}{joined}", remote_path(&remote.path));
    let mut command = ssh_command(remote);
    command.arg(remote_command);
    let code = run_status_with_timeout(&mut command, "ssh", options.timeout_seconds)?;
    if options.download_back {
        let local = options
            .local
            .ok_or_else(|| eyre::eyre!("--download needs a local workspace path"))?;
        let sync_code = sync(
            remote,
            local,
            options.delete,
            options.excludes,
            false,
            true,
            None,
            false,
            false,
            false,
            &[],
            &[],
        )?;
        if code == 0 && sync_code != 0 {
            return Ok(sync_code);
        }
    }
    Ok(code)
}

pub fn agent(
    remote: &Remote,
    options: RunOptions<'_>,
    prompt: &str,
    exec_args: &[String],
) -> Result<i32> {
    if prompt.trim().is_empty() {
        bail!("remote agent prompt cannot be empty");
    }
    if options.sync_first {
        let local = options
            .local
            .ok_or_else(|| eyre::eyre!("--sync needs a local workspace path"))?;
        let code = sync(
            remote,
            local,
            options.delete,
            options.excludes,
            false,
            false,
            None,
            false,
            false,
            false,
            &[],
            &[],
        )?;
        if code != 0 {
            return Ok(code);
        }
    }
    let env = options
        .env
        .iter()
        .map(|value| env_assignment(value))
        .collect::<Result<Vec<_>>>()?
        .join(" ");
    let env = if env.is_empty() {
        env
    } else {
        format!("{env} ")
    };
    let binary = remote_path("~/.local/bin/hyperlattice");
    let mut parts = vec![binary, shell_quote("exec"), shell_quote(prompt)];
    parts.extend(exec_args.iter().map(|arg| shell_quote(arg)));
    let remote_command = format!(
        "cd {} && {env}{}",
        remote_path(&remote.path),
        parts.join(" ")
    );
    let mut command = ssh_command(remote);
    command.arg(remote_command);
    let code = run_status_with_timeout(&mut command, "ssh", options.timeout_seconds)?;
    if options.download_back {
        let local = options
            .local
            .ok_or_else(|| eyre::eyre!("--download needs a local workspace path"))?;
        let sync_code = sync(
            remote,
            local,
            options.delete,
            options.excludes,
            false,
            true,
            None,
            false,
            false,
            false,
            &[],
            &[],
        )?;
        if code == 0 && sync_code != 0 {
            return Ok(sync_code);
        }
    }
    Ok(code)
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
            jump: Some("bastion.example".into()),
            keepalive: Some(30),
            control_persist: Some(60),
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
    fn ssh_commands_include_jump_hosts() {
        let remote = Remote {
            host: "internal.example".into(),
            user: None,
            port: None,
            path: "workspace".into(),
            identity: None,
            jump: Some("user@bastion.example".into()),
            keepalive: Some(30),
            control_persist: Some(60),
        };
        let shell = ssh_shell_string(&remote);
        assert!(shell.contains("'-J'"));
        assert!(shell.contains("'user@bastion.example'"));
        assert!(shell.contains("'ServerAliveInterval=30'"));
        assert!(shell.contains("'ControlMaster=auto'"));
        assert!(shell.contains("'ControlPersist=60'"));
    }

    #[test]
    fn shell_quoting_preserves_single_quotes() {
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
        assert_eq!(remote_path("cloud/project"), "'cloud/project'");
        assert_eq!(remote_path("~/work/project"), "$HOME/'work/project'");
    }
    #[test]
    fn remote_environment_assignments_validate_names_and_quote_values() {
        assert_eq!(
            env_assignment("GREETING=it's here").unwrap(),
            r#"GREETING='it'\''s here'"#
        );
        assert!(env_assignment("BAD-NAME=x").is_err());
        assert!(env_assignment("MISSING").is_err());
    }
}
