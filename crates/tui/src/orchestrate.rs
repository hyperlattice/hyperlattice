use clap::{Args, Subcommand, ValueEnum};
use eyre::{Result, bail, eyre};
use hl_engine::orchestrator::{
    self, AccountId, ControlPlaneEvent, EventEnvelope, OrchestratorStore, WorkerDriver,
    WorkerLabel, WorkerProvider, WorkerRecord, structured_driver,
};
use hl_engine::{accounts::Profiles, live::native_session};
use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::PathBuf;
use std::time::Duration;
use tokio::time::{Instant, sleep};

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum DriverKind {
    Structured,
    Pty,
    Cloud,
}

#[derive(Clone, Debug, Default, Args)]
pub struct RunSelector {
    #[arg(long, help = "Run id, unique id prefix, or run name")]
    pub run: Option<String>,
}

#[derive(Debug, Subcommand)]
pub enum OrchestrateCommand {
    #[command(about = "Create an orchestration run")]
    Init {
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        goal: Option<String>,
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Add a worker to an orchestration run")]
    Spawn {
        label: String,
        #[arg(long, value_enum, default_value_t = DriverKind::Structured)]
        driver: DriverKind,
        #[arg(long)]
        provider: Option<String>,
        #[arg(long)]
        account: Option<String>,
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        effort: Option<String>,
        #[arg(long, help = "Raw CLI command for PTY workers")]
        cmd: Option<String>,
        #[arg(long)]
        worktree: bool,
        #[arg(long)]
        branch: Option<String>,
        #[arg(long = "owns", help = "File glob owned by this worker")]
        owns: Vec<String>,
        #[arg(long)]
        prompt: Option<String>,
        #[arg(long)]
        cwd: Option<PathBuf>,
        #[command(flatten)]
        selector: RunSelector,
        #[arg(long)]
        json: bool,
    },
    #[command(visible_alias = "list", about = "List workers in an orchestration run")]
    Ls {
        #[command(flatten)]
        selector: RunSelector,
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Show one worker's status")]
    Status {
        label: String,
        #[command(flatten)]
        selector: RunSelector,
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Send a prompt or input to a worker")]
    Send {
        label: String,
        prompt: String,
        #[command(flatten)]
        selector: RunSelector,
    },
    #[command(about = "Read a worker's output or git diff")]
    Read {
        label: String,
        #[arg(long, default_value_t = 200)]
        tail: usize,
        #[arg(long)]
        diff: bool,
        #[arg(long)]
        json: bool,
        #[command(flatten)]
        selector: RunSelector,
    },
    #[command(about = "Wait for workers to reach a terminal state")]
    Wait {
        labels: Vec<String>,
        #[arg(long)]
        any: bool,
        #[arg(long, value_name = "DURATION", help = "Give up after 10s, 5m, or 1h")]
        timeout: Option<String>,
        #[arg(long)]
        json: bool,
        #[command(flatten)]
        selector: RunSelector,
    },
    #[command(about = "Attach to a worker's native interface")]
    Attach {
        label: String,
        #[command(flatten)]
        selector: RunSelector,
    },
    #[command(about = "Cancel a worker")]
    Cancel {
        label: String,
        #[command(flatten)]
        selector: RunSelector,
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Print orchestration events")]
    Events {
        #[command(flatten)]
        selector: RunSelector,
        #[arg(long)]
        json: bool,
        #[arg(long)]
        tail: Option<usize>,
    },
}

pub struct OrchestrateContext {
    pub config: PathBuf,
    pub data: PathBuf,
    pub engine: &'static str,
    pub explicit_config: bool,
    pub explicit_data: bool,
    pub adopt: bool,
}

impl OrchestrateContext {
    fn root(&self) -> PathBuf {
        self.data.join("orchestrator")
    }
}

pub async fn run(context: OrchestrateContext, command: OrchestrateCommand) -> Result<()> {
    match command {
        OrchestrateCommand::Init { name, goal, json } => {
            let cwd = std::env::current_dir()?;
            let store = OrchestratorStore::init(context.root(), name, goal, cwd)?;
            if json {
                print_json_line(store.run())?;
            } else {
                println!("{}", store.run().id);
            }
        }
        OrchestrateCommand::Spawn {
            label,
            driver,
            provider,
            account,
            model,
            effort,
            cmd,
            worktree,
            branch,
            owns,
            prompt,
            cwd,
            selector,
            json,
        } => {
            let mut store = open_store(&context, selector.run.as_deref())?;
            let driver = match driver {
                DriverKind::Structured => build_structured_driver(
                    &context,
                    provider.as_deref().unwrap_or("hyperlattice"),
                    account.as_deref(),
                    model,
                    effort,
                )?,
                DriverKind::Pty => {
                    if cmd.as_deref().map(str::trim).unwrap_or_default().is_empty() {
                        bail!("--driver pty requires --cmd");
                    }
                    bail!("pty orchestrator workers are not implemented yet")
                }
                DriverKind::Cloud => bail!("cloud orchestrator workers are not implemented yet"),
            };
            let cwd = cwd.unwrap_or(std::env::current_dir()?).canonicalize()?;
            let worker = store.add_worker(
                WorkerLabel::new(&label),
                driver,
                owns,
                cwd,
                worktree,
                branch,
            )?;
            let worker = if prompt.is_some() {
                spawn_structured(&context, &mut store, &label, prompt.as_deref())?
            } else {
                worker
            };
            if json {
                print_json_line(&worker)?;
            } else {
                println!("{}\t{}\t{}", worker.label, worker.id, worker.status);
            }
        }
        OrchestrateCommand::Ls { selector, json } => {
            let mut store = open_store(&context, selector.run.as_deref())?;
            let workers = store.refresh_workers()?;
            print_workers(&workers, json)?;
        }
        OrchestrateCommand::Status {
            label,
            selector,
            json,
        } => {
            let mut store = open_store(&context, selector.run.as_deref())?;
            let worker = store.refresh_worker(&label)?;
            print_workers(std::slice::from_ref(&worker), json)?;
        }
        OrchestrateCommand::Send {
            label,
            prompt,
            selector,
        } => {
            let mut store = open_store(&context, selector.run.as_deref())?;
            let worker = spawn_structured(&context, &mut store, &label, Some(&prompt))?;
            println!("{}\t{}\t{}", worker.label, worker.id, worker.status);
        }
        OrchestrateCommand::Read {
            label,
            tail,
            diff,
            json,
            selector,
        } => {
            let mut store = open_store(&context, selector.run.as_deref())?;
            let worker = store.refresh_worker(&label)?;
            if diff {
                print_diff(&worker)?;
            } else {
                print_worker_output(&worker, tail, json)?;
            }
        }
        OrchestrateCommand::Wait {
            labels,
            any,
            timeout,
            json,
            selector,
        } => {
            let mut store = open_store(&context, selector.run.as_deref())?;
            let timeout = timeout.as_deref().map(parse_duration).transpose()?;
            let workers = wait_workers(&mut store, &labels, any, timeout).await?;
            if json {
                for worker in &workers {
                    print_json_line(worker)?;
                }
            } else {
                print_workers(&workers, false)?;
            }
        }
        OrchestrateCommand::Attach { label, selector } => {
            let mut store = open_store(&context, selector.run.as_deref())?;
            let worker = store.refresh_worker(&label)?;
            attach_worker(&context, &worker)?;
        }
        OrchestrateCommand::Cancel {
            label,
            selector,
            json,
        } => {
            let mut store = open_store(&context, selector.run.as_deref())?;
            store.refresh_worker(&label)?;
            let worker = store.cancel_worker(&label)?;
            if json {
                print_json_line(&worker)?;
            } else {
                print_workers(std::slice::from_ref(&worker), false)?;
            }
        }
        OrchestrateCommand::Events {
            selector,
            json,
            tail,
        } => {
            let store = open_store(&context, selector.run.as_deref())?;
            let events = if let Some(tail) = tail {
                store.events_tail(tail)?
            } else {
                store.events()?
            };
            if json {
                for event in events {
                    print_json_line(&event)?;
                }
            } else {
                for event in events {
                    print_event(&event);
                }
            }
        }
    }
    Ok(())
}

fn open_store(context: &OrchestrateContext, selector: Option<&str>) -> Result<OrchestratorStore> {
    let run = orchestrator::resolve_run(context.root(), selector)?;
    Ok(OrchestratorStore::open(context.root(), run)?)
}

fn print_json_line<T: serde::Serialize>(value: &T) -> Result<()> {
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    serde_json::to_writer(&mut out, value)?;
    out.write_all(b"\n")?;
    Ok(())
}

fn print_workers(workers: &[WorkerRecord], json: bool) -> Result<()> {
    if json {
        for worker in workers {
            print_json_line(worker)?;
        }
        return Ok(());
    }
    for worker in workers {
        let session = worker
            .session_id()
            .map(|session| session.to_string())
            .unwrap_or_else(|| "-".into());
        println!(
            "{}\t{}\t{}\t{}\t{}",
            worker.label,
            worker.status,
            worker.driver.kind(),
            session,
            worker.branch.as_deref().unwrap_or("-")
        );
        if let Some(error) = &worker.error {
            println!("error\t{error}");
        }
    }
    Ok(())
}

fn print_event(envelope: &EventEnvelope) {
    let description = match &envelope.event {
        ControlPlaneEvent::WorkerSpawned { worker, label } => {
            format!("worker_spawned {label} {worker}")
        }
        ControlPlaneEvent::WorkerStatusChanged { worker, from, to } => {
            format!("worker_status_changed {worker} {from}->{to}")
        }
        ControlPlaneEvent::WorkerOutputDelta { worker, bytes } => {
            format!("worker_output_delta {worker} {bytes} bytes")
        }
        ControlPlaneEvent::WorkerCompleted {
            worker,
            success,
            error,
        } => format!(
            "worker_completed {worker} success={success}{}",
            error
                .as_deref()
                .map(|error| format!(" error={error}"))
                .unwrap_or_default()
        ),
        ControlPlaneEvent::ContextUpdated { key } => format!("context_updated {key}"),
    };
    println!(
        "{}\t{}\t{}",
        envelope.sequence,
        envelope.at.to_rfc3339(),
        description
    );
}

fn build_structured_driver(
    context: &OrchestrateContext,
    provider: &str,
    account: Option<&str>,
    model: Option<String>,
    effort: Option<String>,
) -> Result<WorkerDriver> {
    let provider = provider
        .to_ascii_lowercase()
        .parse::<WorkerProvider>()
        .map_err(|_| eyre!("unsupported structured provider {provider:?}"))?;
    let selector = account
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .or_else(|| (provider != WorkerProvider::Hyperlattice).then(|| provider.slug().to_owned()));
    let account = selector
        .as_deref()
        .map(|selector| resolve_structured_account(context, provider, selector))
        .transpose()?;
    Ok(structured_driver(provider, account, model, effort))
}

fn resolve_structured_account(
    context: &OrchestrateContext,
    provider: WorkerProvider,
    selector: &str,
) -> Result<AccountId> {
    if let Some(slot) = provider.parse_account_slot(selector) {
        return Ok(slot.id());
    }
    let profiles = Profiles::load(context.data.clone(), context.adopt);
    let expected_provider = provider.as_account_provider();
    if let Ok(account) = selector.parse::<AccountId>() {
        let Some(record) = profiles.get(account) else {
            bail!("no account matches {selector:?}");
        };
        if expected_provider.is_some_and(|expected| record.provider != expected) {
            bail!("account {selector:?} does not belong to provider {provider}");
        }
        return Ok(account);
    }
    let candidates = profiles
        .accounts()
        .iter()
        .filter(|record| expected_provider.is_none_or(|expected| record.provider == expected))
        .collect::<Vec<_>>();
    if let Some(record) = candidates
        .iter()
        .find(|record| record.slug.eq_ignore_ascii_case(selector))
    {
        return Ok(record.id);
    }
    for matches in [
        candidates
            .iter()
            .filter(|record| record.provider.slug().eq_ignore_ascii_case(selector))
            .copied()
            .collect::<Vec<_>>(),
        candidates
            .iter()
            .filter(|record| {
                format!("{} {}", record.provider.name(), record.label)
                    .eq_ignore_ascii_case(selector)
            })
            .copied()
            .collect::<Vec<_>>(),
        candidates
            .iter()
            .filter(|record| record.label.eq_ignore_ascii_case(selector))
            .copied()
            .collect::<Vec<_>>(),
    ] {
        if provider == WorkerProvider::Hyperlattice
            && matches!(selector.to_ascii_lowercase().as_str(), "main" | "alt")
            && matches.len() > 1
        {
            bail!(
                "account {selector:?} is ambiguous for provider hyperlattice; use a full account slug"
            );
        }
        if let Some(record) = matches.first() {
            return Ok(record.id);
        }
    }
    bail!("no account matches {selector:?}")
}

fn spawn_structured(
    context: &OrchestrateContext,
    store: &mut OrchestratorStore,
    label: &str,
    prompt: Option<&str>,
) -> Result<WorkerRecord> {
    let worker = store.refresh_worker(label)?;
    if !matches!(worker.driver, WorkerDriver::Structured { .. }) {
        bail!("orchestrate send currently supports structured workers only");
    }
    let Some(prompt) = prompt else {
        return Ok(worker);
    };
    if prompt.trim().is_empty() {
        bail!("prompt cannot be empty");
    }
    let executable = std::env::current_exe()?;
    let run_id = store.run().id.to_string();
    let stdout = store
        .root()
        .join("outputs")
        .join(format!("{}.stdout.ndjson", worker.id));
    let stderr = store
        .root()
        .join("outputs")
        .join(format!("{}.stderr.log", worker.id));
    Ok(store.start_worker_turn(label, move |worker| {
        let WorkerDriver::Structured {
            provider,
            account,
            model,
            effort,
            ..
        } = &worker.driver
        else {
            return Err(invalid_launch(
                "orchestrate send currently supports structured workers only",
            ));
        };
        let mut args = vec!["--engine".into(), context.engine.into()];
        if context.explicit_config {
            args.push("--config-dir".into());
            args.push(context.config.to_string_lossy().into_owned());
        }
        if context.explicit_data {
            args.push("--data-dir".into());
            args.push(context.data.to_string_lossy().into_owned());
        }
        args.extend(["exec".into(), prompt.into(), "--json".into()]);
        if let Some(session) = worker.session_id() {
            args.push("--session".into());
            args.push(session.to_string());
        } else {
            if worker.worktree {
                args.push("--worktree".into());
            }
            if let Some(branch) = &worker.branch {
                args.push("--branch".into());
                args.push(branch.clone());
            }
        }
        let account_selection = account
            .as_ref()
            .map(|account| account.to_string())
            .or_else(|| {
                (*provider != WorkerProvider::Hyperlattice).then(|| provider.slug().to_owned())
            });
        if let Some(account) = account_selection {
            args.push("--account".into());
            args.push(account);
        }
        if let Some(model) = model {
            args.push("--model".into());
            args.push(model.to_string());
        }
        if let Some(effort) = effort {
            args.push("--effort".into());
            args.push(effort.to_string());
        }
        let mut env = BTreeMap::new();
        env.insert("HYPERLATTICE_RUN_ID".into(), run_id.clone());
        env.insert("HYPERLATTICE_WORKER_ID".into(), worker.id.to_string());
        Ok(orchestrator::ProcessLaunch {
            program: executable.clone(),
            args,
            env,
            stdout: stdout.clone(),
            stderr: stderr.clone(),
        })
    })?)
}

fn invalid_launch(message: &str) -> orchestrator::OrchestratorError {
    orchestrator::OrchestratorError::Invalid(message.into())
}

fn print_worker_output(worker: &WorkerRecord, tail: usize, json: bool) -> Result<()> {
    let Some(process) = &worker.process else {
        return Ok(());
    };
    let rows = orchestrator::read_tail(&process.stdout, tail)?;
    if json {
        for row in rows {
            println!("{row}");
        }
        return Ok(());
    }
    let mut text = String::new();
    let mut errors = Vec::new();
    let mut final_response = None;
    for row in rows {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&row) else {
            continue;
        };
        match value.get("type").and_then(|kind| kind.as_str()) {
            Some("agent") => {
                if let Some(delta) = value
                    .get("event")
                    .and_then(|event| event.get("TextDelta"))
                    .and_then(|delta| delta.as_str())
                {
                    text.push_str(delta);
                }
                if let Some(error) = value
                    .get("event")
                    .and_then(|event| event.get("Error"))
                    .and_then(|error| error.get("message"))
                    .and_then(|message| message.as_str())
                {
                    errors.push(error.to_owned());
                }
            }
            Some("result") => {
                final_response = value
                    .get("response")
                    .and_then(|response| response.as_str())
                    .map(str::to_owned);
                if let Some(error) = value.get("error").and_then(|error| error.as_str()) {
                    errors.push(error.to_owned());
                }
            }
            _ => {}
        }
    }
    if text.is_empty()
        && let Some(response) = final_response
    {
        text = response;
    }
    print!("{text}");
    if !text.ends_with('\n') && !text.is_empty() {
        println!();
    }
    for error in errors {
        eprintln!("{error}");
    }
    Ok(())
}

fn print_diff(worker: &WorkerRecord) -> Result<()> {
    let output = std::process::Command::new("git")
        .args(["diff", "--"])
        .current_dir(&worker.cwd)
        .output()?;
    if !output.status.success() {
        bail!(
            "git diff failed in {}: {}",
            worker.cwd.display(),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    print!("{}", String::from_utf8_lossy(&output.stdout));
    Ok(())
}

async fn wait_workers(
    store: &mut OrchestratorStore,
    labels: &[String],
    any: bool,
    timeout: Option<Duration>,
) -> Result<Vec<WorkerRecord>> {
    let labels = if labels.is_empty() {
        store
            .workers()?
            .into_iter()
            .map(|worker| worker.label.to_string())
            .collect()
    } else {
        labels.to_vec()
    };
    if labels.is_empty() {
        bail!("no workers to wait for");
    }
    let started = Instant::now();
    loop {
        let mut workers = Vec::with_capacity(labels.len());
        for label in &labels {
            workers.push(store.refresh_worker(label)?);
        }
        let done = if any {
            workers.iter().any(|worker| worker.status.terminal())
        } else {
            workers.iter().all(|worker| worker.status.terminal())
        };
        if done {
            return Ok(workers);
        }
        if let Some(timeout) = timeout
            && started.elapsed() >= timeout
        {
            bail!("orchestrate wait timed out");
        }
        sleep(Duration::from_millis(100)).await;
    }
}

fn parse_duration(value: &str) -> Result<Duration> {
    let split = value
        .find(|character: char| character.is_ascii_alphabetic())
        .unwrap_or(value.len());
    let amount: u64 = value[..split]
        .parse()
        .map_err(|_| eyre!("invalid duration {value:?}"))?;
    let seconds = match &value[split..] {
        "" | "s" => amount,
        "ms" => return Ok(Duration::from_millis(amount)),
        "m" => amount
            .checked_mul(60)
            .ok_or_else(|| eyre!("duration overflow"))?,
        "h" => amount
            .checked_mul(60 * 60)
            .ok_or_else(|| eyre!("duration overflow"))?,
        unit => bail!("unsupported duration unit {unit:?}"),
    };
    Ok(Duration::from_secs(seconds))
}

fn reconcile_native_sessions(context: &OrchestrateContext) -> Result<()> {
    let config = context.config.to_string_lossy().into_owned();
    let data = context.data.to_string_lossy().into_owned();
    let mut args = vec!["--engine", context.engine];
    if context.explicit_config {
        args.extend(["--config-dir", &config]);
    }
    if context.explicit_data {
        args.extend(["--data-dir", &data]);
    }
    args.extend(["sessions", "--limit", "1"]);
    let status = std::process::Command::new(std::env::current_exe()?)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()?;
    if !status.success() {
        bail!("native session reconciliation exited with {status}");
    }
    Ok(())
}

fn attach_worker(context: &OrchestrateContext, worker: &WorkerRecord) -> Result<()> {
    let WorkerDriver::Structured {
        provider, account, ..
    } = &worker.driver
    else {
        bail!("attach currently supports structured workers only");
    };
    if *provider != WorkerProvider::Hyperlattice {
        let Some(native) = worker.native_session_id() else {
            bail!("worker has no native provider session yet");
        };
        let profiles = Profiles::load(context.data.clone(), context.adopt);
        let record = if let Some(account) = account {
            profiles.get(*account)
        } else {
            profiles
                .accounts()
                .iter()
                .find(|record| Some(record.provider) == provider.as_account_provider())
        };
        let Some(record) = record else {
            bail!("no account matches worker provider {provider}");
        };
        let Some(mut launch) = native_session(&profiles, record.id, Some(native), None) else {
            bail!("native attach is unavailable for account {}", record.slug);
        };
        launch.cwd = Some(worker.cwd.clone()).filter(|cwd| cwd.is_dir());
        let mut command = std::process::Command::new(&launch.program);
        command.args(&launch.args);
        if let Some(cwd) = launch.cwd {
            command.current_dir(cwd);
        }
        for (key, value) in launch.env {
            command.env(key, value);
        }
        for key in launch.env_remove {
            command.env_remove(key);
        }
        let status = command.status()?;
        if !status.success() {
            bail!("native attach exited with {status}");
        }
        reconcile_native_sessions(context)?;
        return Ok(());
    }
    let Some(session) = worker.session_id() else {
        bail!("worker has no session yet");
    };
    let config = context.config.to_string_lossy().into_owned();
    let data = context.data.to_string_lossy().into_owned();
    let session = session.to_string();
    let mut args = vec!["--engine", context.engine];
    if context.explicit_config {
        args.extend(["--config-dir", &config]);
    }
    if context.explicit_data {
        args.extend(["--data-dir", &data]);
    }
    args.extend(["open", &session]);
    let status = std::process::Command::new(std::env::current_exe()?)
        .args(args)
        .status()?;
    if !status.success() {
        bail!("attach exited with {status}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn structured_accounts_resolve_to_canonical_slots() {
        let temporary = tempfile::tempdir().unwrap();
        let context = OrchestrateContext {
            config: temporary.path().join("config"),
            data: temporary.path().join("data"),
            engine: "fake",
            explicit_config: true,
            explicit_data: true,
            adopt: false,
        };
        assert_eq!(
            resolve_structured_account(&context, WorkerProvider::Claude, "main").unwrap(),
            hl_core::AccountSlot::ClaudeMain.id()
        );
        assert_eq!(
            resolve_structured_account(&context, WorkerProvider::Codex, "codex-alt").unwrap(),
            hl_core::AccountSlot::CodexAlt.id()
        );
        assert_eq!(
            resolve_structured_account(
                &context,
                WorkerProvider::Claude,
                &hl_core::AccountSlot::ClaudeMain.id().to_string()
            )
            .unwrap(),
            hl_core::AccountSlot::ClaudeMain.id()
        );
        assert!(
            resolve_structured_account(
                &context,
                WorkerProvider::Codex,
                &hl_core::AccountSlot::ClaudeMain.id().to_string()
            )
            .is_err()
        );
        assert!(
            resolve_structured_account(&context, WorkerProvider::Hyperlattice, "main").is_err()
        );
        assert_eq!(
            resolve_structured_account(&context, WorkerProvider::Hyperlattice, "claude-main")
                .unwrap(),
            hl_core::AccountSlot::ClaudeMain.id()
        );
    }

    #[test]
    fn provider_defaults_win_over_custom_labels() {
        let temporary = tempfile::tempdir().unwrap();
        let data = temporary.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let mut profiles = Profiles::load(data.clone(), false);
        profiles
            .add(hl_core::ProviderId::Codex, "Codex".into(), None)
            .unwrap();
        profiles
            .add(hl_core::ProviderId::Claude, "Codex".into(), None)
            .unwrap();
        let context = OrchestrateContext {
            config: temporary.path().join("config"),
            data,
            engine: "fake",
            explicit_config: true,
            explicit_data: true,
            adopt: false,
        };
        assert_eq!(
            resolve_structured_account(&context, WorkerProvider::Codex, "codex").unwrap(),
            hl_core::AccountSlot::CodexMain.id()
        );
        assert_eq!(
            resolve_structured_account(&context, WorkerProvider::Hyperlattice, "codex").unwrap(),
            hl_core::AccountSlot::CodexMain.id()
        );
    }

    #[test]
    fn exact_account_slugs_win_over_custom_labels() {
        let temporary = tempfile::tempdir().unwrap();
        let data = temporary.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let mut profiles = Profiles::load(data.clone(), false);
        let codex = profiles
            .add(hl_core::ProviderId::Codex, "claude-research".into(), None)
            .unwrap();
        let claude = profiles
            .add(hl_core::ProviderId::Claude, "Research".into(), None)
            .unwrap();
        assert_ne!(codex.slug, claude.slug);
        assert_eq!(claude.slug, "claude-research");
        let context = OrchestrateContext {
            config: temporary.path().join("config"),
            data,
            engine: "fake",
            explicit_config: true,
            explicit_data: true,
            adopt: false,
        };
        assert_eq!(
            resolve_structured_account(&context, WorkerProvider::Hyperlattice, "claude-research")
                .unwrap(),
            claude.id
        );
    }

    #[test]
    fn parses_durations() {
        assert_eq!(parse_duration("250ms").unwrap(), Duration::from_millis(250));
        assert_eq!(parse_duration("10s").unwrap(), Duration::from_secs(10));
        assert_eq!(parse_duration("5m").unwrap(), Duration::from_secs(300));
    }
}
