use crate::remote;
use eyre::{Context as _, Result, bail};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

const MULTIPASS: &str = "multipass";
const SSH: &str = "ssh";
const SSH_KEYGEN: &str = "ssh-keygen";
const VM_USER: &str = "ubuntu";

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct VmInfo {
    pub name: String,
    pub state: String,
    pub ipv4: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct VmListEntry {
    pub name: String,
    pub state: String,
    pub ipv4: Vec<String>,
    pub release: String,
    pub registered: bool,
    pub workspace: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct VmSpec {
    pub image: Option<String>,
    pub cpus: Option<u16>,
    pub memory: Option<String>,
    pub disk: Option<String>,
    pub identity: Option<PathBuf>,
    pub workspace_path: Option<String>,
    pub bootstrap: Option<bool>,
    pub bootstrap_script: Option<PathBuf>,
    pub forward_agent: Option<bool>,
    pub packages: Vec<String>,
    pub networks: Vec<String>,
    pub bridged: Option<bool>,
    pub timeout_seconds: Option<u64>,
    pub count: Option<u8>,
    pub jobs: Option<u8>,
}

pub const EXAMPLE_SPEC: &str = r##"# Hyperlattice cloud VM fleet spec
image = "lts"
cpus = 2
memory = "2G"
disk = "10G"
workspace_path = "hyperlattice-workspace"
count = 1
timeout_seconds = 90
# jobs = 4
bootstrap = true
# identity = "keys/builder"
# bootstrap_script = "setup.sh"
# forward_agent = true  # requires passing --forward-agent for confirmation
packages = ["git", "ripgrep"]
# networks = ["name=br0"]
# bridged = true
"##;

pub fn write_spec(path: &Path, force: bool) -> Result<()> {
    if path.exists() && !force {
        bail!("{} exists; pass --force to replace it", path.display());
    }
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, EXAMPLE_SPEC)
        .with_context(|| format!("could not write VM spec {}", path.display()))
}

pub fn load_spec(path: &Path) -> Result<VmSpec> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("could not read VM spec {}", path.display()))?;
    let mut spec: VmSpec = toml::from_str(&text)
        .with_context(|| format!("could not parse VM spec {}", path.display()))?;
    let absolute_path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let base = absolute_path.parent().unwrap_or_else(|| Path::new("."));
    for path in [&mut spec.identity, &mut spec.bootstrap_script]
        .into_iter()
        .flatten()
    {
        if path.is_relative() {
            *path = base.join(&path);
        }
    }
    Ok(spec)
}

pub fn resolve_forward_agent(
    cli_forward_agent: bool,
    spec_forward_agent: Option<bool>,
) -> Result<bool> {
    if spec_forward_agent == Some(true) && !cli_forward_agent {
        bail!("VM spec requests SSH agent forwarding; pass --forward-agent to confirm it")
    }
    Ok(cli_forward_agent)
}

#[derive(Clone, Debug, Serialize)]
pub struct CreateOptions {
    pub name: String,
    pub image: String,
    pub cpus: Option<u16>,
    pub memory: Option<String>,
    pub disk: Option<String>,
    pub identity: Option<PathBuf>,
    pub workspace_path: String,
    pub bootstrap: bool,
    pub bootstrap_script: Option<PathBuf>,
    pub forward_agent: bool,
    pub packages: Vec<String>,
    pub networks: Vec<String>,
    pub bridged: bool,
    pub force: bool,
    pub reuse: bool,
    pub timeout_seconds: u64,
}

fn validate_create_options(options: &CreateOptions) -> Result<()> {
    validate_name(&options.name)?;
    if options.cpus == Some(0) {
        bail!("--cpus must be at least 1");
    }
    if options.timeout_seconds == 0 {
        bail!("--timeout must be at least 1 second");
    }
    if options.image.trim().is_empty() {
        bail!("--image cannot be empty");
    }
    if options.workspace_path.trim().is_empty() {
        bail!("--path cannot be empty");
    }
    for (flag, value) in [("--memory", &options.memory), ("--disk", &options.disk)] {
        if let Some(value) = value.as_deref() {
            if value.trim().is_empty() {
                bail!("{flag} cannot be empty");
            }
            if !valid_launch_size(value) {
                bail!("{flag} must be a positive size such as 2G or 512M");
            }
        }
    }
    for package in &options.packages {
        if package.trim().is_empty() || package.chars().any(char::is_control) {
            bail!("--package values cannot be empty or contain control characters");
        }
    }
    for network in &options.networks {
        if network.trim().is_empty() || network.chars().any(char::is_control) {
            bail!("--network values cannot be empty or contain control characters");
        }
        if !valid_network_spec(network) {
            bail!("--network values must be interface names or comma-separated key=value settings");
        }
    }
    Ok(())
}

pub fn create(config: &Path, options: &CreateOptions) -> Result<VmInfo> {
    validate_create_options(options)?;
    if remote::load(config)?.remotes.contains_key(&options.name) && !options.force {
        bail!(
            "remote {} already exists; pass --force to replace its registration",
            options.name
        );
    }

    let identity = ensure_identity(config, &options.name, options.identity.as_deref())?;
    let public_key = public_key(&identity)?;

    if options.reuse {
        let existing = info(&options.name).with_context(|| {
            format!(
                "could not inspect existing VM {}; install Multipass or create the VM first",
                options.name
            )
        })?;
        if existing.state != "Running" {
            multipass_status(&["start", &options.name], "start VM")?;
        }
    } else {
        let cloud_init_dir = tempfile::tempdir().context("could not create cloud-init folder")?;
        let cloud_init = cloud_init_dir.path().join("user-data");
        std::fs::write(
            &cloud_init,
            cloud_init_user_data(&public_key, &options.packages),
        )
        .context("could not write cloud-init file")?;
        let args = launch_args(options, &cloud_init);
        multipass_status(
            &args.iter().map(String::as_str).collect::<Vec<_>>(),
            "launch VM",
        )?;
    }

    let info = wait_ready(
        &options.name,
        Some(&identity),
        VM_USER,
        options.timeout_seconds,
        true,
    )?;
    let host = info
        .ipv4
        .first()
        .cloned()
        .ok_or_else(|| eyre::eyre!("VM {} did not report an IPv4 address", options.name))?;
    let remote = remote::Remote {
        host,
        user: Some(VM_USER.to_owned()),
        port: Some(22),
        path: options.workspace_path.clone(),
        identity: Some(identity),
        jump: None,
        keepalive: Some(30),
        control_persist: Some(300),
        forward_agent: options.forward_agent,
    };
    remote::add(config, &options.name, remote.clone(), options.force)?;
    if options.bootstrap || options.bootstrap_script.is_some() {
        let code = remote::bootstrap(&remote, options.bootstrap_script.as_deref())?;
        if code != 0 {
            bail!(
                "bootstrap for VM {} failed with exit status {code}",
                options.name
            );
        }
    }
    Ok(info)
}

pub fn plan_fleet(config: &Path, options: &CreateOptions, count: u8) -> Result<Vec<CreateOptions>> {
    let names = fleet_names(&options.name, count)?;
    let remotes = remote::load(config)?.remotes;
    if !options.force {
        for name in &names {
            if remotes.contains_key(name) {
                bail!("remote {name} already exists; pass --force to replace its registration");
            }
        }
    }
    names
        .into_iter()
        .map(|name| {
            let mut item = options.clone();
            item.name = name;
            item.bootstrap |= item.bootstrap_script.is_some();
            validate_create_options(&item)?;
            Ok(item)
        })
        .collect()
}

pub fn create_fleet(
    config: &Path,
    options: &CreateOptions,
    count: u8,
    jobs: u8,
) -> Result<Vec<(String, VmInfo)>> {
    if jobs == 0 {
        bail!("--jobs must be at least 1");
    }
    let plan = plan_fleet(config, options, count)?;
    let jobs = usize::from(jobs).min(plan.len());
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(jobs)
        .build()
        .context("could not create VM provisioning worker pool")?;
    let results: Vec<Result<(String, VmInfo)>> = pool.install(|| {
        plan.par_iter()
            .map(|item| {
                let name = item.name.clone();
                create(config, item).map(|info| (name, info))
            })
            .collect()
    });
    let mut created = Vec::new();
    let mut errors = Vec::new();
    for result in results {
        match result {
            Ok(item) => created.push(item),
            Err(error) => errors.push(error),
        }
    }
    if errors.len() == 1 {
        return Err(errors.remove(0));
    }
    if !errors.is_empty() {
        let first = errors.remove(0);
        bail!(
            "{} fleet VMs failed to provision; first error: {first}",
            errors.len() + 1
        );
    }
    Ok(created)
}

fn fleet_names(base: &str, count: u8) -> Result<Vec<String>> {
    if count == 0 {
        bail!("--count must be at least 1");
    }
    if count == 1 {
        return Ok(vec![base.to_owned()]);
    }
    Ok((1..=count).map(|index| format!("{base}-{index}")).collect())
}

fn with_ephemeral<T>(
    config: &Path,
    options: &CreateOptions,
    purge: bool,
    operation_name: &str,
    operation: impl FnOnce(&remote::Remote) -> Result<T>,
) -> Result<T> {
    validate_create_options(options)?;
    let name = options.name.clone();
    if remote::load(config)?.remotes.contains_key(&name) {
        bail!("ephemeral VM workspace {name} is already registered");
    }
    if info(&name).is_ok() {
        bail!("Multipass VM {name} already exists");
    }
    if let Err(create_error) = create(config, options) {
        let cleanup_error = cleanup_ephemeral(config, &name, purge).err();
        return match cleanup_error {
            None => Err(create_error),
            Some(cleanup_error) => bail!(
                "ephemeral VM creation failed: {create_error}; cleanup also failed: {cleanup_error}"
            ),
        };
    }

    let run_result = (|| {
        let remote = remote::get(config, &name)?;
        operation(&remote)
    })();
    let cleanup_result = cleanup_ephemeral(config, &name, purge);
    match (run_result, cleanup_result) {
        (Ok(value), Ok(())) => Ok(value),
        (Err(run_error), Ok(())) => Err(run_error),
        (Ok(_), Err(cleanup_error)) => {
            bail!("ephemeral VM {operation_name} finished, but cleanup failed: {cleanup_error}")
        }
        (Err(run_error), Err(cleanup_error)) => {
            bail!(
                "ephemeral VM {operation_name} failed: {run_error}; cleanup also failed: {cleanup_error}"
            )
        }
    }
}

pub fn run_ephemeral(
    config: &Path,
    options: &CreateOptions,
    run_options: remote::RunOptions<'_>,
    purge: bool,
    args: &[String],
) -> Result<i32> {
    if args.is_empty() {
        bail!("remote vm run needs a command after --");
    }
    with_ephemeral(config, options, purge, "command", |remote| {
        let prepare_code = remote::ensure_workspace(remote)?;
        if prepare_code != 0 {
            return Ok(prepare_code);
        }
        remote::run(remote, run_options, args)
    })
}

pub fn agent_ephemeral(
    config: &Path,
    options: &CreateOptions,
    run_options: remote::RunOptions<'_>,
    purge: bool,
    prompt: &str,
    exec_args: &[String],
) -> Result<i32> {
    if prompt.trim().is_empty() {
        bail!("--agent prompt cannot be empty");
    }
    with_ephemeral(config, options, purge, "agent", |remote| {
        let prepare_code = remote::ensure_workspace(remote)?;
        if prepare_code != 0 {
            return Ok(prepare_code);
        }
        remote::agent(remote, run_options, prompt, exec_args)
    })
}

#[derive(Clone, Copy, Debug)]
pub struct EphemeralFleetConfig {
    pub count: u8,
    pub jobs: u8,
    pub purge: bool,
}

type EphemeralOperation<'a> =
    dyn Fn(&remote::Remote, &str, usize, usize) -> Result<i32> + Send + Sync + 'a;

fn cleanup_ephemeral_fleet(config: &Path, names: &[String], purge: bool, jobs: u8) -> Result<()> {
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(usize::from(jobs).max(1).min(names.len().max(1)))
        .build()
        .context("could not create VM cleanup worker pool")?;
    let results: Vec<Result<()>> = pool.install(|| {
        names
            .par_iter()
            .map(|name| cleanup_ephemeral(config, name, false))
            .collect()
    });
    let mut errors = Vec::new();
    for result in results {
        if let Err(error) = result {
            errors.push(error);
        }
    }
    if errors.len() == 1 {
        return Err(errors.remove(0));
    }
    if !errors.is_empty() {
        let first = errors.remove(0);
        bail!(
            "{} ephemeral VM cleanups failed; first error: {first}",
            errors.len() + 1
        );
    }
    if purge {
        multipass_status(&["purge"], "purge deleted VMs")?;
    }
    Ok(())
}

fn ephemeral_fleet(
    config: &Path,
    options: &CreateOptions,
    fleet: EphemeralFleetConfig,
    operation_name: &str,
    operation: &EphemeralOperation<'_>,
) -> Result<i32> {
    validate_create_options(options)?;
    if fleet.jobs == 0 {
        bail!("--jobs must be at least 1");
    }
    let plan = plan_fleet(config, options, fleet.count)?;
    for item in &plan {
        if info(&item.name).is_ok() {
            bail!("Multipass VM {} already exists", item.name);
        }
    }
    let names: Vec<String> = plan.iter().map(|item| item.name.clone()).collect();
    if let Err(create_error) = create_fleet(config, options, fleet.count, fleet.jobs) {
        let cleanup_error = cleanup_ephemeral_fleet(config, &names, fleet.purge, fleet.jobs).err();
        return match cleanup_error {
            None => Err(create_error),
            Some(cleanup_error) => bail!(
                "ephemeral VM fleet creation failed: {create_error}; cleanup also failed: {cleanup_error}"
            ),
        };
    }

    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(usize::from(fleet.jobs).min(names.len()))
        .build()
        .context("could not create ephemeral VM execution worker pool")?;
    let results: Vec<Result<i32>> = pool.install(|| {
        names
            .par_iter()
            .enumerate()
            .map(|(index, name)| {
                eprintln!("==> {name}");
                let remote = remote::get(config, name)?;
                operation(&remote, name, index + 1, names.len())
            })
            .collect()
    });
    let mut exit_code = 0;
    let mut errors = Vec::new();
    for result in results {
        match result {
            Ok(code) => {
                if exit_code == 0 {
                    exit_code = code;
                }
            }
            Err(error) => errors.push(error),
        }
    }
    let run_result = if errors.len() == 1 {
        Err(errors.remove(0))
    } else if errors.is_empty() {
        Ok(exit_code)
    } else {
        let first = errors.remove(0);
        Err(eyre::eyre!(
            "{} ephemeral VM {}s failed; first error: {first}",
            errors.len() + 1,
            operation_name
        ))
    };
    let cleanup_result = cleanup_ephemeral_fleet(config, &names, fleet.purge, fleet.jobs);
    match (run_result, cleanup_result) {
        (Ok(code), Ok(())) => Ok(code),
        (Err(run_error), Ok(())) => Err(run_error),
        (Ok(_), Err(cleanup_error)) => bail!(
            "ephemeral VM fleet {operation_name} finished, but cleanup failed: {cleanup_error}"
        ),
        (Err(run_error), Err(cleanup_error)) => bail!(
            "ephemeral VM fleet {operation_name} failed: {run_error}; cleanup also failed: {cleanup_error}"
        ),
    }
}

fn prepare_ephemeral_remote(remote: &remote::Remote) -> Result<Option<i32>> {
    let prepare_code = remote::ensure_workspace(remote)?;
    if prepare_code == 0 {
        Ok(None)
    } else {
        Ok(Some(prepare_code))
    }
}

fn fleet_environment(base: &[String], name: &str, index: usize, fleet_size: usize) -> Vec<String> {
    let mut env = base.to_vec();
    env.push(format!("HL_VM_NAME={name}"));
    env.push(format!("HL_VM_INDEX={index}"));
    env.push(format!("HL_VM_COUNT={fleet_size}"));
    env
}

pub fn run_ephemeral_fleet(
    config: &Path,
    options: &CreateOptions,
    fleet: EphemeralFleetConfig,
    run_options: remote::RunOptions<'_>,
    args: &[String],
) -> Result<i32> {
    if args.is_empty() {
        bail!("remote vm run needs a command after --");
    }
    if run_options.download_back {
        bail!("--download is not supported for ephemeral VM fleets");
    }
    let operation = |remote: &remote::Remote, name: &str, index: usize, fleet_size: usize| {
        if let Some(code) = prepare_ephemeral_remote(remote)? {
            return Ok(code);
        }
        let env = fleet_environment(run_options.env, name, index, fleet_size);
        let mut item_options = run_options;
        item_options.env = &env;
        remote::run(remote, item_options, args)
    };
    ephemeral_fleet(config, options, fleet, "command", &operation)
}

pub fn agent_ephemeral_fleet(
    config: &Path,
    options: &CreateOptions,
    fleet: EphemeralFleetConfig,
    run_options: remote::RunOptions<'_>,
    prompt: &str,
    exec_args: &[String],
) -> Result<i32> {
    if prompt.trim().is_empty() {
        bail!("--agent prompt cannot be empty");
    }
    if run_options.download_back {
        bail!("--download is not supported for ephemeral VM fleets");
    }
    let operation = |remote: &remote::Remote, name: &str, index: usize, fleet_size: usize| {
        if let Some(code) = prepare_ephemeral_remote(remote)? {
            return Ok(code);
        }
        let env = fleet_environment(run_options.env, name, index, fleet_size);
        let mut item_options = run_options;
        item_options.env = &env;
        remote::agent(remote, item_options, prompt, exec_args)
    };
    ephemeral_fleet(config, options, fleet, "agent", &operation)
}

fn cleanup_ephemeral(config: &Path, name: &str, purge: bool) -> Result<()> {
    if info(name).is_ok() {
        delete(config, name, purge)?;
    } else {
        remote::remove(config, name)?;
    }
    Ok(())
}

pub fn clone(
    config: &Path,
    source: &str,
    name: &str,
    force: bool,
    timeout_seconds: u64,
) -> Result<VmInfo> {
    validate_name(source)?;
    validate_name(name)?;
    if timeout_seconds == 0 {
        bail!("--timeout must be at least 1 second");
    }
    if remote::load(config)?.remotes.contains_key(name) && !force {
        bail!("remote {name} already exists; pass --force to replace its registration");
    }
    let source_remote = remote::get(config, source)
        .with_context(|| format!("clone registration requires a cloud workspace named {source}"))?;
    multipass_status(&["clone", source, "--name", name], "clone VM")?;
    multipass_status(&["start", name], "start cloned VM")?;
    let user = source_remote.user.as_deref().unwrap_or(VM_USER).to_owned();
    let identity = source_remote.identity.clone();
    let info = wait_ready(name, identity.as_deref(), &user, timeout_seconds, false)?;
    let host = info
        .ipv4
        .first()
        .cloned()
        .ok_or_else(|| eyre::eyre!("cloned VM {name} did not report an IPv4 address"))?;
    let mut cloned_remote = source_remote;
    cloned_remote.host = host;
    remote::add(config, name, cloned_remote, force)?;
    Ok(info)
}

pub fn snapshot(name: &str, snapshot: Option<&str>, comment: Option<&str>) -> Result<()> {
    validate_name(name)?;
    if let Some(snapshot) = snapshot {
        validate_name(snapshot)?;
    }
    let mut args = vec!["snapshot"];
    if let Some(snapshot) = snapshot {
        args.push("--name");
        args.push(snapshot);
    }
    if let Some(comment) = comment {
        if comment.trim().is_empty() {
            bail!("--comment cannot be empty");
        }
        args.push("--comment");
        args.push(comment);
    }
    args.push(name);
    multipass_status(&args, "snapshot VM")
}

pub fn restore(name: &str, snapshot: &str, destructive: bool) -> Result<()> {
    validate_name(name)?;
    validate_name(snapshot)?;
    if !destructive {
        bail!("pass --destructive to discard the current VM state and restore the snapshot");
    }
    let target = format!("{name}.{snapshot}");
    multipass_status(
        &["restore", "--destructive", &target],
        "restore VM snapshot",
    )
}

pub fn delete(config: &Path, name: &str, purge: bool) -> Result<bool> {
    validate_name(name)?;
    multipass_status(&["delete", name], "delete VM")?;
    if purge {
        multipass_status(&["purge"], "purge deleted VMs")?;
    }
    remote::remove(config, name)
}

pub fn wait_many(
    config: &Path,
    names: &[String],
    timeout_seconds: u64,
    cloud_init: bool,
    jobs: u8,
) -> Result<Vec<VmInfo>> {
    if names.is_empty() {
        bail!("pass at least one VM name");
    }
    if jobs == 0 {
        bail!("--jobs must be at least 1");
    }
    for name in names {
        validate_name(name)?;
    }
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(usize::from(jobs).min(names.len()))
        .build()
        .context("could not create VM wait worker pool")?;
    let results: Vec<Result<VmInfo>> = pool.install(|| {
        names
            .par_iter()
            .map(|name| wait(config, name, timeout_seconds, cloud_init))
            .collect()
    });
    let mut infos = Vec::new();
    let mut errors = Vec::new();
    for result in results {
        match result {
            Ok(info) => infos.push(info),
            Err(error) => errors.push(error),
        }
    }
    if errors.len() == 1 {
        return Err(errors.remove(0));
    }
    if !errors.is_empty() {
        let first = errors.remove(0);
        bail!(
            "{} VMs failed to become ready; first error: {first}",
            errors.len() + 1
        );
    }
    Ok(infos)
}

fn lifecycle_names(names: &[String], action: &str) -> Result<()> {
    if names.is_empty() {
        bail!("pass at least one VM name");
    }
    for name in names {
        validate_name(name)?;
    }
    let mut args = vec![action];
    args.extend(names.iter().map(String::as_str));
    multipass_status(&args, &format!("{action} VMs"))
}

pub fn start(names: &[String]) -> Result<()> {
    lifecycle_names(names, "start")
}

pub fn stop(names: &[String]) -> Result<()> {
    lifecycle_names(names, "stop")
}

pub fn restart(names: &[String]) -> Result<()> {
    lifecycle_names(names, "restart")
}

pub fn suspend(names: &[String]) -> Result<()> {
    lifecycle_names(names, "suspend")
}

pub fn wait(config: &Path, name: &str, timeout_seconds: u64, cloud_init: bool) -> Result<VmInfo> {
    validate_name(name)?;
    if timeout_seconds == 0 {
        bail!("--timeout must be at least 1 second");
    }
    let registered = remote::load(config)?.remotes.get(name).cloned();
    let user = registered
        .as_ref()
        .and_then(|remote| remote.user.as_deref())
        .unwrap_or(VM_USER);
    let identity = registered
        .as_ref()
        .and_then(|remote| remote.identity.as_deref());
    wait_ready(name, identity, user, timeout_seconds, cloud_init)
}

pub fn images(filter: Option<&str>, json: bool) -> Result<Vec<u8>> {
    if filter.is_some_and(|value| value.trim().is_empty()) {
        bail!("image filter cannot be empty");
    }
    let mut args = vec!["find"];
    if json {
        args.push("--format");
        args.push("json");
    }
    if let Some(filter) = filter {
        args.push(filter);
    }
    multipass_output(&args, "list VM images")
}

pub fn networks(json: bool) -> Result<Vec<u8>> {
    if json {
        multipass_output(&["networks", "--format", "json"], "list VM networks")
    } else {
        multipass_output(&["networks"], "list VM networks")
    }
}

pub fn mount(name: &str, source: &Path, target: Option<&Path>) -> Result<()> {
    let args = mount_args(name, source, target)?;
    multipass_status(
        &args.iter().map(String::as_str).collect::<Vec<_>>(),
        "mount host directory",
    )
}

pub fn unmount(name: &str, target: &Path) -> Result<()> {
    let args = unmount_args(name, target)?;
    multipass_status(
        &args.iter().map(String::as_str).collect::<Vec<_>>(),
        "unmount host directory",
    )
}

pub fn copy(source: &str, destination: &str) -> Result<()> {
    let args = transfer_args(source, destination)?;
    multipass_status(
        &args.iter().map(String::as_str).collect::<Vec<_>>(),
        "transfer files",
    )
}

pub fn list(config: &Path) -> Result<Vec<VmListEntry>> {
    let stdout = multipass_output(&["list", "--format", "json"], "list VMs")?;
    let text = String::from_utf8(stdout).context("Multipass returned non-UTF-8 output")?;
    let mut entries = parse_list(&text)?;
    let remotes = remote::load(config)?.remotes;
    for entry in &mut entries {
        if let Some(remote) = remotes.get(&entry.name) {
            entry.registered = true;
            entry.workspace = Some(remote.path.clone());
        }
    }
    Ok(entries)
}

pub fn status(name: &str) -> Result<VmInfo> {
    validate_name(name)?;
    info(name)
}

fn validate_vm_path(path: &Path, flag: &str) -> Result<()> {
    let text = path.to_string_lossy();
    if text.trim().is_empty() || text.chars().any(char::is_control) {
        bail!("{flag} cannot be empty or contain control characters");
    }
    Ok(())
}

fn mount_args(name: &str, source: &Path, target: Option<&Path>) -> Result<Vec<String>> {
    validate_name(name)?;
    validate_vm_path(source, "mount source")?;
    if !source.is_dir() {
        bail!("mount source {} is not a directory", source.display());
    }
    if let Some(target) = target {
        validate_vm_path(target, "mount target")?;
    }
    let source = source
        .canonicalize()
        .with_context(|| format!("could not resolve mount source {}", source.display()))?;
    let destination = target.map_or_else(
        || name.to_owned(),
        |target| format!("{name}:{}", target.to_string_lossy()),
    );
    Ok(vec![
        "mount".into(),
        source.to_string_lossy().into_owned(),
        destination,
    ])
}

fn unmount_args(name: &str, target: &Path) -> Result<Vec<String>> {
    validate_name(name)?;
    validate_vm_path(target, "unmount target")?;
    Ok(vec![
        "umount".into(),
        format!("{name}:{}", target.to_string_lossy()),
    ])
}

fn validate_transfer_endpoint(endpoint: &str) -> Result<()> {
    if endpoint.trim().is_empty() || endpoint.chars().any(char::is_control) {
        bail!("copy paths cannot be empty or contain control characters");
    }
    let windows_drive = endpoint.len() >= 3
        && endpoint.as_bytes()[0].is_ascii_alphabetic()
        && endpoint.as_bytes()[1] == b':'
        && matches!(endpoint.as_bytes()[2], b'/' | b'\\');
    if windows_drive {
        return Ok(());
    }
    if let Some((name, path)) = endpoint.split_once(':') {
        validate_name(name)?;
        if path.is_empty() {
            bail!("copy path after {name}: cannot be empty");
        }
    }
    Ok(())
}

fn transfer_args(source: &str, destination: &str) -> Result<Vec<String>> {
    validate_transfer_endpoint(source)?;
    validate_transfer_endpoint(destination)?;
    Ok(vec![
        "transfer".into(),
        source.to_owned(),
        destination.to_owned(),
    ])
}

fn launch_args(options: &CreateOptions, cloud_init: &Path) -> Vec<String> {
    let mut args = vec![
        "launch".to_owned(),
        "--name".to_owned(),
        options.name.clone(),
        "--cloud-init".to_owned(),
        cloud_init.to_string_lossy().into_owned(),
    ];
    if let Some(cpus) = options.cpus {
        args.push("--cpus".to_owned());
        args.push(cpus.to_string());
    }
    if let Some(memory) = &options.memory {
        args.push("--memory".to_owned());
        args.push(memory.clone());
    }
    if let Some(disk) = &options.disk {
        args.push("--disk".to_owned());
        args.push(disk.clone());
    }
    for network in &options.networks {
        args.push("--network".to_owned());
        args.push(network.clone());
    }
    if options.bridged {
        args.push("--bridged".to_owned());
    }
    args.push(options.image.clone());
    args
}

fn valid_launch_size(value: &str) -> bool {
    let value = value.trim();
    let split = value
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(value.len());
    let (number, unit) = value.split_at(split);
    if number.is_empty() || number.parse::<f64>().is_ok_and(|number| number <= 0.0) {
        return false;
    }
    if number.parse::<f64>().is_err() {
        return false;
    }
    unit.is_empty()
        || matches!(
            unit.to_ascii_lowercase().as_str(),
            "b" | "k" | "kb" | "m" | "mb" | "g" | "gb" | "t" | "tb"
        )
}

fn valid_network_spec(value: &str) -> bool {
    value.split(',').all(|part| {
        if part.is_empty() {
            return false;
        }
        if let Some((key, setting)) = part.split_once('=') {
            !key.is_empty() && !setting.is_empty()
        } else {
            !part.contains('=')
        }
    })
}

fn validate_name(name: &str) -> Result<()> {
    let valid = name.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
        && name
            .chars()
            .last()
            .is_some_and(|c| c.is_ascii_alphanumeric())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    if valid {
        Ok(())
    } else {
        bail!(
            "Multipass VM names must contain only letters, numbers, and hyphens; start with a letter; and end with a letter or number"
        )
    }
}

fn multipass_status(args: &[&str], action: &str) -> Result<()> {
    let status = Command::new(MULTIPASS)
        .args(args)
        .status()
        .with_context(|| format!("could not start Multipass while trying to {action}"))?;
    if status.success() {
        Ok(())
    } else {
        bail!(
            "Multipass could not {action} (exit status {})",
            status.code().unwrap_or(1)
        )
    }
}

fn multipass_output(args: &[&str], action: &str) -> Result<Vec<u8>> {
    let output = Command::new(MULTIPASS)
        .args(args)
        .output()
        .with_context(|| format!("could not start Multipass while trying to {action}"))?;
    if output.status.success() {
        Ok(output.stdout)
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!(
            "Multipass could not {action} (exit status {}): {}",
            output.status.code().unwrap_or(1),
            stderr.trim()
        )
    }
}

fn default_identity(config: &Path, name: &str) -> PathBuf {
    config.join("cloud-vm-keys").join(name).join("id_ed25519")
}

fn ensure_identity(config: &Path, name: &str, identity: Option<&Path>) -> Result<PathBuf> {
    let identity = match identity {
        Some(path) => path.to_owned(),
        None => default_identity(config, name),
    };
    if identity.exists() {
        return Ok(identity);
    }
    if identity != default_identity(config, name) {
        bail!("identity file {} does not exist", identity.display());
    }
    let parent = identity
        .parent()
        .ok_or_else(|| eyre::eyre!("identity path has no parent"))?;
    std::fs::create_dir_all(parent)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))?;
    }
    let output = Command::new(SSH_KEYGEN)
        .arg("-t")
        .arg("ed25519")
        .arg("-N")
        .arg("")
        .arg("-C")
        .arg(format!("hyperlattice-vm-{name}"))
        .arg("-f")
        .arg(&identity)
        .output()
        .context("could not start ssh-keygen")?;
    if !output.status.success() {
        bail!(
            "ssh-keygen could not create {}: {}",
            identity.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&identity, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(identity)
}

fn public_key(identity: &Path) -> Result<String> {
    let mut public_path = identity.as_os_str().to_owned();
    public_path.push(".pub");
    let public_path = PathBuf::from(public_path);
    if public_path.exists() {
        let key = std::fs::read_to_string(&public_path)
            .with_context(|| format!("could not read {}", public_path.display()))?
            .trim()
            .to_owned();
        if key.is_empty() {
            bail!("public key {} is empty", public_path.display());
        }
        return Ok(key);
    }
    let output = Command::new(SSH_KEYGEN)
        .arg("-y")
        .arg("-f")
        .arg(identity)
        .output()
        .context("could not start ssh-keygen")?;
    if !output.status.success() {
        bail!(
            "could not derive the public key for {}: {}",
            identity.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let key = String::from_utf8(output.stdout)
        .context("ssh-keygen returned non-UTF-8 public key output")?
        .trim()
        .to_owned();
    if key.is_empty() {
        bail!("could not derive the public key for {}", identity.display());
    }
    Ok(key)
}

fn yaml_double_quoted(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
        .replace('\t', "\\t")
}

fn cloud_init_user_data(public_key: &str, packages: &[String]) -> String {
    let mut output = format!(
        "#cloud-config\nssh_authorized_keys:\n  - \"{}\"\n",
        yaml_double_quoted(public_key)
    );
    if !packages.is_empty() {
        output.push_str("packages:\n");
        for package in packages {
            output.push_str(&format!("  - \"{}\"\n", yaml_double_quoted(package)));
        }
    }
    output
}

fn parse_list(output: &str) -> Result<Vec<VmListEntry>> {
    let json: serde_json::Value =
        serde_json::from_str(output).context("could not parse Multipass JSON output")?;
    let items = json
        .get("list")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| eyre::eyre!("Multipass output did not include a VM list"))?;
    let mut entries = Vec::new();
    for item in items {
        let name = item
            .get("name")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| eyre::eyre!("Multipass list entry did not include a name"))?;
        entries.push(VmListEntry {
            name: name.to_owned(),
            state: item
                .get("state")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("Unknown")
                .to_owned(),
            ipv4: item
                .get("ipv4")
                .and_then(serde_json::Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(serde_json::Value::as_str)
                .filter(|address| !address.is_empty())
                .map(str::to_owned)
                .collect(),
            release: item
                .get("release")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("unknown")
                .to_owned(),
            registered: false,
            workspace: None,
        });
    }
    entries.sort_by(|left, right| left.name.cmp(&right.name));
    Ok(entries)
}

fn parse_info(name: &str, output: &str) -> Result<VmInfo> {
    let json: serde_json::Value =
        serde_json::from_str(output).context("could not parse Multipass JSON output")?;
    let item = json
        .get("info")
        .and_then(|info| info.get(name))
        .ok_or_else(|| eyre::eyre!("Multipass output did not include VM {name}"))?;
    let state = item
        .get("state")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("Unknown")
        .to_owned();
    let ipv4 = item
        .get("ipv4")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(serde_json::Value::as_str)
        .map(str::to_owned)
        .collect();
    Ok(VmInfo {
        name: name.to_owned(),
        state,
        ipv4,
    })
}

fn info(name: &str) -> Result<VmInfo> {
    let stdout = multipass_output(&["info", "--format", "json", name], "inspect VM")?;
    let text = String::from_utf8(stdout).context("Multipass returned non-UTF-8 output")?;
    parse_info(name, &text)
}

fn wait_ready(
    name: &str,
    identity: Option<&Path>,
    user: &str,
    timeout_seconds: u64,
    wait_cloud_init: bool,
) -> Result<VmInfo> {
    let deadline = Instant::now() + Duration::from_secs(timeout_seconds);
    let mut last_error = "VM is not running yet".to_owned();
    let mut ssh_ready = false;
    while Instant::now() < deadline {
        match info(name) {
            Ok(info) if info.state == "Running" && !info.ipv4.is_empty() => {
                ssh_ready = ssh_ready || probe_ssh(&info, identity, user);
                if ssh_ready {
                    if !wait_cloud_init || probe_cloud_init(&info, identity, user) {
                        return Ok(info);
                    }
                    last_error = "VM is running but cloud-init is not finished yet".to_owned();
                } else {
                    last_error = "VM is running but SSH is not ready yet".to_owned();
                }
            }
            Ok(info) => {
                last_error = format!("VM state is {}", info.state);
            }
            Err(error) => {
                last_error = error.to_string();
            }
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    bail!("timed out waiting for VM {name}: {last_error}")
}

fn ssh_probe_args(
    info: &VmInfo,
    identity: Option<&Path>,
    user: &str,
    remote_command: &str,
) -> Option<Vec<String>> {
    let host = info.ipv4.first()?;
    let mut args = Vec::new();
    if let Some(identity) = identity {
        args.push("-i".into());
        args.push(identity.to_string_lossy().into_owned());
    }
    args.extend([
        "-p".into(),
        "22".into(),
        "-o".into(),
        "BatchMode=yes".into(),
        "-o".into(),
        "ConnectTimeout=3".into(),
        "-o".into(),
        "StrictHostKeyChecking=accept-new".into(),
        format!("{user}@{host}"),
        remote_command.into(),
    ]);
    Some(args)
}

fn probe_ssh(info: &VmInfo, identity: Option<&Path>, user: &str) -> bool {
    let Some(args) = ssh_probe_args(info, identity, user, "true") else {
        return false;
    };
    Command::new(SSH)
        .args(args)
        .output()
        .is_ok_and(|output| output.status.success())
}

fn probe_cloud_init(info: &VmInfo, identity: Option<&Path>, user: &str) -> bool {
    let Some(args) = ssh_probe_args(info, identity, user, "cloud-init status --wait") else {
        return false;
    };
    Command::new(SSH)
        .args(args)
        .output()
        .is_ok_and(|output| output.status.success())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cloud_init_probe_waits_for_completion() {
        let info = VmInfo {
            name: "builder".into(),
            state: "Running".into(),
            ipv4: vec!["192.0.2.10".into()],
        };
        let args = ssh_probe_args(
            &info,
            Some(Path::new("/tmp/id_ed25519")),
            "ubuntu",
            "cloud-init status --wait",
        )
        .unwrap();
        assert_eq!(args.last(), Some(&"cloud-init status --wait".to_owned()));
        assert!(args.iter().any(|arg| arg == "BatchMode=yes"));
        assert!(args.iter().any(|arg| arg == "ubuntu@192.0.2.10"));
    }

    #[test]
    fn cloud_init_quotes_public_keys() {
        let cloud_init = cloud_init_user_data("ssh-ed25519 AAA\\\" test key", &[]);
        assert!(cloud_init.starts_with("#cloud-config\n"));
        assert!(cloud_init.contains("ssh-ed25519 AAA\\\\\\\" test key"));
    }

    fn create_options() -> CreateOptions {
        CreateOptions {
            name: "builder".into(),
            image: "lts".into(),
            cpus: None,
            memory: None,
            disk: None,
            identity: None,
            workspace_path: "workspace".into(),
            bootstrap: false,
            bootstrap_script: None,
            forward_agent: false,
            packages: Vec::new(),
            networks: Vec::new(),
            bridged: false,
            force: false,
            reuse: false,
            timeout_seconds: 90,
        }
    }

    #[test]
    fn fleet_jobs_must_be_positive() {
        let dir = tempfile::tempdir().unwrap();
        assert!(create_fleet(dir.path(), &create_options(), 1, 0).is_err());
    }

    #[test]
    fn ephemeral_commands_validate_before_contacting_multipass() {
        let dir = tempfile::tempdir().unwrap();
        let options = create_options();
        assert!(
            run_ephemeral(
                dir.path(),
                &options,
                remote::RunOptions::default(),
                false,
                &[]
            )
            .is_err()
        );
        assert!(
            agent_ephemeral(
                dir.path(),
                &options,
                remote::RunOptions::default(),
                false,
                "  ",
                &[],
            )
            .is_err()
        );
        assert!(
            run_ephemeral_fleet(
                dir.path(),
                &options,
                EphemeralFleetConfig {
                    count: 2,
                    jobs: 1,
                    purge: false,
                },
                remote::RunOptions::default(),
                &[],
            )
            .is_err()
        );
        let download = remote::RunOptions {
            download_back: true,
            ..Default::default()
        };
        assert!(
            run_ephemeral_fleet(
                dir.path(),
                &options,
                EphemeralFleetConfig {
                    count: 2,
                    jobs: 1,
                    purge: false,
                },
                download,
                &["true".into()]
            )
            .is_err()
        );
    }

    #[test]
    fn fleet_environment_adds_sharding_variables_after_user_values() {
        let env = fleet_environment(&["TASK=build".into()], "builder-2", 2, 5);
        assert_eq!(
            env,
            [
                "TASK=build",
                "HL_VM_NAME=builder-2",
                "HL_VM_INDEX=2",
                "HL_VM_COUNT=5"
            ]
        );
    }

    #[test]
    fn parallel_vm_waits_validate_names_and_jobs() {
        let dir = tempfile::tempdir().unwrap();
        assert!(wait_many(dir.path(), &[], 90, true, 1).is_err());
        assert!(wait_many(dir.path(), &["builder".into()], 90, true, 0).is_err());
    }

    #[test]
    fn vm_specs_parse_and_resolve_relative_paths() {
        let dir = tempfile::tempdir().unwrap();
        let spec_path = dir.path().join("builder.toml");
        std::fs::write(
            &spec_path,
            r##"
image = "lts"
cpus = 4
memory = "4G"
identity = "keys/builder"
workspace_path = "workspace"
bootstrap = true
bootstrap_script = "setup.sh"
packages = ["git", "ripgrep"]
networks = ["name=br0"]
count = 3
jobs = 2
timeout_seconds = 120
forward_agent = true
"##,
        )
        .unwrap();
        let spec = load_spec(&spec_path).unwrap();
        assert_eq!(spec.cpus, Some(4));
        assert_eq!(spec.identity, Some(dir.path().join("keys/builder")));
        assert_eq!(spec.bootstrap_script, Some(dir.path().join("setup.sh")));
        assert_eq!(spec.packages, vec!["git", "ripgrep"]);
        assert_eq!(spec.count, Some(3));
        assert_eq!(spec.jobs, Some(2));
        assert_eq!(spec.forward_agent, Some(true));
        std::fs::write(dir.path().join("bad.toml"), "unknown = true").unwrap();
        assert!(load_spec(&dir.path().join("bad.toml")).is_err());
    }

    #[test]
    fn relative_vm_specs_resolve_paths_absolutely() {
        let name = format!("hyperlattice-test-spec-{}.toml", uuid::Uuid::new_v4());
        let spec_path = Path::new(&name);
        std::fs::write(spec_path, "identity = \"keys/builder\"\n").unwrap();
        let spec = load_spec(spec_path).unwrap();
        std::fs::remove_file(spec_path).unwrap();
        let identity = spec.identity.unwrap();
        assert!(identity.is_absolute());
        assert!(identity.ends_with(Path::new("keys").join("builder")));
    }

    #[test]
    fn spec_agent_forwarding_requires_cli_confirmation() {
        assert!(!resolve_forward_agent(false, None).unwrap());
        assert!(resolve_forward_agent(true, None).unwrap());
        assert!(resolve_forward_agent(true, Some(true)).unwrap());
        assert!(resolve_forward_agent(false, Some(true)).is_err());
        assert!(!resolve_forward_agent(false, Some(false)).unwrap());
    }

    #[test]
    fn image_discovery_rejects_empty_filters() {
        assert!(images(Some(""), false).is_err());
        assert!(images(Some("  "), true).is_err());
    }

    #[test]
    fn lifecycle_validation_rejects_empty_and_invalid_names() {
        assert!(lifecycle_names(&[], "start").is_err());
        assert!(lifecycle_names(&["bad name".into()], "start").is_err());
    }

    #[test]
    fn wait_validation_rejects_zero_timeouts() {
        let dir = tempfile::tempdir().unwrap();
        assert!(wait(dir.path(), "builder", 0, false).is_err());
    }

    #[test]
    fn fleet_plans_validate_without_creating_vms() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        let mut options = create_options();
        options.packages.push("git".into());
        let plan = plan_fleet(&config, &options, 2).unwrap();
        assert_eq!(plan.len(), 2);
        assert_eq!(plan[0].name, "builder-1");
        let mut invalid = create_options();
        invalid.networks.push("bad\nnetwork".into());
        assert!(plan_fleet(&config, &invalid, 1).is_err());
    }

    #[test]
    fn launch_validation_rejects_invalid_sizes_and_networks() {
        let mut options = create_options();
        options.memory = Some("four".into());
        assert!(plan_fleet(Path::new("/tmp"), &options, 1).is_err());
        options.memory = Some("2G".into());
        options.disk = Some("10G".into());
        options.networks = vec!["name=".into()];
        assert!(plan_fleet(Path::new("/tmp"), &options, 1).is_err());
        options.networks = vec!["name=br0,mode=manual".into(), "br1".into()];
        assert!(plan_fleet(Path::new("/tmp"), &options, 1).is_ok());
    }

    #[test]
    fn provisioning_preview_reflects_script_bootstrap() {
        let mut options = create_options();
        options.bootstrap_script = Some(PathBuf::from("setup.sh"));
        let plan = plan_fleet(Path::new("/tmp"), &options, 1).unwrap();
        assert!(plan[0].bootstrap);
    }

    #[test]
    fn file_exchange_commands_validate_vm_endpoints() {
        let dir = tempfile::tempdir().unwrap();
        let mount = mount_args("builder", dir.path(), Some(Path::new("/mnt/workspace"))).unwrap();
        assert_eq!(
            mount,
            vec![
                "mount",
                dir.path().to_string_lossy().as_ref(),
                "builder:/mnt/workspace"
            ]
        );
        assert!(mount_args("bad_name", dir.path(), None).is_err());
        assert_eq!(
            unmount_args("builder", Path::new("/mnt/workspace")).unwrap(),
            vec!["umount", "builder:/mnt/workspace"]
        );
        assert_eq!(
            transfer_args("builder:/tmp/out", "./artifact").unwrap(),
            vec!["transfer", "builder:/tmp/out", "./artifact"]
        );
        assert!(transfer_args("bad_name:/tmp/out", "./artifact").is_err());
        assert!(transfer_args("builder:", "./artifact").is_err());
    }

    #[test]
    fn launch_args_include_network_configuration() {
        let mut options = create_options();
        options.networks = vec!["name=br0,mode=manual".into()];
        options.bridged = true;
        let args = launch_args(&options, Path::new("/tmp/user-data"));
        let network = args.iter().position(|arg| arg == "--network").unwrap();
        assert_eq!(args[network + 1], "name=br0,mode=manual");
        assert!(args.iter().any(|arg| arg == "--bridged"));
        assert_eq!(args.last(), Some(&"lts".to_owned()));
    }

    #[test]
    fn cloud_init_includes_packages() {
        let cloud_init = cloud_init_user_data(
            "ssh-ed25519 AAA test",
            &["git".to_owned(), "build-essential".to_owned()],
        );
        assert!(cloud_init.contains("packages:\n  - \"git\"\n  - \"build-essential\""));
    }

    #[test]
    fn parses_multipass_lists() {
        let output = r##"{"list":[{"ipv4":["10.0.0.2"],"name":"builder","release":"24.04 LTS","state":"Running"},{"ipv4":[],"name":"worker","release":"24.04 LTS","state":"Stopped"}]}"##;
        let entries = parse_list(output).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].name, "builder");
        assert_eq!(entries[0].ipv4, vec!["10.0.0.2"]);
        assert_eq!(entries[0].release, "24.04 LTS");
        assert!(!entries[0].registered);
        assert_eq!(entries[1].name, "worker");
    }

    #[test]
    fn parses_multipass_info() {
        let output = r##"{
            "errors": [],
            "info": {
                "builder": {
                    "ipv4": ["10.39.17.42"],
                    "state": "Running"
                }
            }
        }"##;
        assert_eq!(
            parse_info("builder", output).unwrap(),
            VmInfo {
                name: "builder".into(),
                state: "Running".into(),
                ipv4: vec!["10.39.17.42".into()],
            }
        );
    }

    #[test]
    fn fleet_names_use_the_exact_name_for_one_vm() {
        assert_eq!(fleet_names("builder", 1).unwrap(), vec!["builder"]);
        assert_eq!(
            fleet_names("builder", 3).unwrap(),
            vec!["builder-1", "builder-2", "builder-3"]
        );
        assert!(fleet_names("builder", 0).is_err());
    }

    #[test]
    fn reads_existing_public_keys_without_deriving_them() {
        let dir = tempfile::tempdir().unwrap();
        let identity = dir.path().join("id_ed25519");
        std::fs::write(&identity, "private").unwrap();
        std::fs::write(dir.path().join("id_ed25519.pub"), "ssh-ed25519 AAA test\n").unwrap();
        assert_eq!(public_key(&identity).unwrap(), "ssh-ed25519 AAA test");
    }

    #[test]
    fn validates_multipass_names() {
        assert!(validate_name("builder-1").is_ok());
        assert!(validate_name("Builder").is_ok());
        assert!(validate_name("1builder").is_err());
        assert!(validate_name("builder-").is_err());
        assert!(validate_name("builder.test").is_err());
        assert!(validate_name("").is_err());
    }

    #[test]
    fn parses_empty_addresses() {
        let output = r##"{"info":{"builder":{"ipv4":[],"state":"Stopped"}}}"##;
        let info = parse_info("builder", output).unwrap();
        assert_eq!(info.state, "Stopped");
        assert!(info.ipv4.is_empty());
    }
}

#[cfg(test)]
mod spec_init_tests {
    use super::*;

    #[test]
    fn initialized_specs_are_valid_and_force_is_required() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fleet.toml");
        write_spec(&path, false).unwrap();
        assert!(write_spec(&path, false).is_err());
        let spec = load_spec(&path).unwrap();
        assert_eq!(spec.cpus, Some(2));
        assert_eq!(spec.count, Some(1));
        assert!(spec.bootstrap.unwrap_or(false));
        write_spec(&path, true).unwrap();
    }
}
