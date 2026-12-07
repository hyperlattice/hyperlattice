use clap::{Args, Subcommand, ValueEnum};
use eyre::{Result, bail, eyre};
use hl_engine::orchestrator::{
    self, EventEnvelope, OrchestrationEvent, OrchestratorStore, ProcessRecord, WorkerDriver,
    WorkerRecord,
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
                DriverKind::Structured => WorkerDriver::structured(
                    provider.unwrap_or_else(|| "hyperlattice".into()),
                    account,
                    model,
                    effort,
                ),
                DriverKind::Pty => {
                    if cmd.as_deref().map(str::trim).unwrap_or_default().is_empty() {
                        bail!("--driver pty requires --cmd");
                    }
                    bail!("pty orchestrator workers are not implemented yet")
                }
                DriverKind::Cloud => bail!("cloud orchestrator workers are not implemented yet"),
            };
            let cwd = cwd.unwrap_or(std::env::current_dir()?).canonicalize()?;
            let worker = store.add_worker(label.clone(), driver, owns, cwd, worktree, branch)?;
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
        OrchestrationEvent::WorkerSpawned { worker, label } => {
            format!("worker_spawned {label} {worker}")
        }
        OrchestrationEvent::WorkerStatusChanged { worker, from, to } => {
            format!("worker_status_changed {worker} {from}->{to}")
        }
        OrchestrationEvent::WorkerOutputDelta { worker, bytes } => {
            format!("worker_output_delta {worker} {bytes} bytes")
        }
        OrchestrationEvent::WorkerCompleted {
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
        OrchestrationEvent::ContextUpdated { key } => format!("context_updated {key}"),
    };
    println!(
        "{}\t{}\t{}",
        envelope.sequence,
        envelope.at.to_rfc3339(),
        description
    );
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
    let WorkerDriver::Structured {
        provider,
        account,
        model,
        effort,
    } = &worker.driver
    else {
        bail!("orchestrate send currently supports structured workers only");
    };
    let (worker, old_status, old_turn) = store.reserve_worker_turn(label)?;
    let executable = std::env::current_exe()?;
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
        .clone()
        .or_else(|| (provider != "hyperlattice").then(|| provider.clone()));
    if let Some(account) = account_selection {
        args.push("--account".into());
        args.push(account);
    }
    if let Some(model) = model {
        args.push("--model".into());
        args.push(model.clone());
    }
    if let Some(effort) = effort {
        args.push("--effort".into());
        args.push(effort.clone());
    }
    let turn = worker.turn;
    let stdout = store
        .root()
        .join("outputs")
        .join(format!("{}.stdout.ndjson", worker.id));
    let stderr = store
        .root()
        .join("outputs")
        .join(format!("{}.stderr.log", worker.id));
    let mut env = BTreeMap::new();
    env.insert("HYPERLATTICE_RUN_ID".into(), store.run().id.to_string());
    env.insert("HYPERLATTICE_WORKER_ID".into(), worker.id.to_string());
    let pid =
        match orchestrator::spawn_detached(&executable, &args, &worker.cwd, &env, &stdout, &stderr)
        {
            Ok(pid) => pid,
            Err(error) => {
                let message = format!("could not spawn worker process: {error}");
                let _ = store.restore_worker_turn(label, old_status, old_turn, message);
                return Err(error.into());
            }
        };
    let process = ProcessRecord {
        pid,
        turn,
        started_at: chrono::Utc::now(),
        stdout,
        stderr,
        program: executable,
        args,
    };
    Ok(store.mark_worker_running(label, process)?)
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
            .map(|worker| worker.label)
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
    if provider != "hyperlattice" {
        let Some(native) = worker.native_session_id() else {
            bail!("worker has no native provider session yet");
        };
        let profiles = Profiles::load(context.data.clone(), context.adopt);
        let wanted = account.as_deref().unwrap_or(provider);
        let Some(record) = profiles.accounts().iter().find(|record| {
            record.slug.eq_ignore_ascii_case(wanted)
                || record.label.eq_ignore_ascii_case(wanted)
                || record.provider.slug().eq_ignore_ascii_case(wanted)
        }) else {
            bail!("no account matches {wanted:?}");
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
    fn parses_durations() {
        assert_eq!(parse_duration("250ms").unwrap(), Duration::from_millis(250));
        assert_eq!(parse_duration("10s").unwrap(), Duration::from_secs(10));
        assert_eq!(parse_duration("5m").unwrap(), Duration::from_secs(300));
    }
}
