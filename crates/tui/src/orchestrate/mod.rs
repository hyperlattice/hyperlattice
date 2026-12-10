mod attach;
mod print;
mod pty;
mod spawn;
mod wait;

use clap::{Args, Subcommand, ValueEnum};
use eyre::Result;
use hl_engine::orchestrator::{self, OrchestratorStore, WorkerDriver};
use print::{print_json_line, print_workers};
use std::path::PathBuf;

pub(crate) use print::{read_structured_output, worker_diff_text};
pub(crate) use pty::{
    cancel_pty_worker, capture_pty_text, connect_mux, pty_shell_command, refresh_worker_any,
    refresh_workers_selected, send_pty, spawn_pty, validate_mux_endpoint,
};
pub(crate) use spawn::{build_structured_driver, remove_created_worktree, spawn_structured};
pub(crate) use wait::{parse_duration, wait_workers};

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

#[derive(Debug, Args)]
pub struct SpawnOptions {
    #[arg(long, value_enum, default_value_t = DriverKind::Structured)]
    pub driver: DriverKind,
    #[arg(long)]
    pub provider: Option<String>,
    #[arg(long)]
    pub account: Option<String>,
    #[arg(long)]
    pub model: Option<String>,
    #[arg(long)]
    pub effort: Option<String>,
    #[arg(long, help = "Raw CLI command for PTY workers")]
    pub cmd: Option<String>,
    #[arg(long, help = "Remote multiplexor endpoint for PTY workers")]
    pub server: Option<String>,
    #[arg(long)]
    pub worktree: bool,
    #[arg(long)]
    pub branch: Option<String>,
    #[arg(long = "owns", help = "File glob owned by this worker")]
    pub owns: Vec<String>,
    #[arg(long)]
    pub prompt: Option<String>,
    #[arg(long)]
    pub cwd: Option<PathBuf>,
    #[command(flatten)]
    pub selector: RunSelector,
    #[arg(long)]
    pub json: bool,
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
        #[command(flatten)]
        options: Box<SpawnOptions>,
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

#[derive(Clone)]
pub struct OrchestrateContext {
    pub config: PathBuf,
    pub data: PathBuf,
    pub engine: &'static str,
    pub explicit_config: bool,
    pub explicit_data: bool,
    pub adopt: bool,
}

impl OrchestrateContext {
    pub(crate) fn root(&self) -> PathBuf {
        self.data.join("orchestrator")
    }
}

pub async fn run(context: OrchestrateContext, command: OrchestrateCommand) -> Result<()> {
    match command {
        OrchestrateCommand::Init { name, goal, json } => init_run(&context, name, goal, json)?,
        OrchestrateCommand::Spawn { label, options } => {
            spawn::spawn_worker(&context, label, options).await?
        }
        OrchestrateCommand::Ls { selector, json } => {
            print::list_workers(&context, selector, json).await?
        }
        OrchestrateCommand::Status {
            label,
            selector,
            json,
        } => print::show_status(&context, label, selector, json).await?,
        OrchestrateCommand::Send {
            label,
            prompt,
            selector,
        } => spawn::send_worker(&context, label, prompt, selector).await?,
        OrchestrateCommand::Read {
            label,
            tail,
            diff,
            json,
            selector,
        } => print::read_worker(&context, label, tail, diff, json, selector).await?,
        OrchestrateCommand::Wait {
            labels,
            any,
            timeout,
            json,
            selector,
        } => wait::wait_command(&context, labels, any, timeout, json, selector).await?,
        OrchestrateCommand::Attach { label, selector } => {
            attach::attach_command(&context, label, selector).await?
        }
        OrchestrateCommand::Cancel {
            label,
            selector,
            json,
        } => cancel_worker(&context, label, selector, json).await?,
        OrchestrateCommand::Events {
            selector,
            json,
            tail,
        } => print::show_events(&context, selector, json, tail)?,
    }
    Ok(())
}

fn init_run(
    context: &OrchestrateContext,
    name: Option<String>,
    goal: Option<String>,
    json: bool,
) -> Result<()> {
    let cwd = std::env::current_dir()?;
    let store = OrchestratorStore::init(context.root(), name, goal, cwd)?;
    if json {
        print_json_line(store.run())?;
    } else {
        println!("{}", store.run().id);
    }
    Ok(())
}

async fn cancel_worker(
    context: &OrchestrateContext,
    label: String,
    selector: RunSelector,
    json: bool,
) -> Result<()> {
    let mut store = open_store(context, selector.run.as_deref())?;
    let _ = refresh_worker_any(context, &mut store, &label, None).await?;
    let worker = if matches!(store.worker(&label)?.driver, WorkerDriver::PtyMux { .. }) {
        cancel_pty_worker(context, &mut store, &label, None).await?
    } else {
        store.cancel_worker(&label)?
    };
    if json {
        print_json_line(&worker)?;
    } else {
        print_workers(std::slice::from_ref(&worker), false)?;
    }
    Ok(())
}

pub(crate) fn open_store(
    context: &OrchestrateContext,
    selector: Option<&str>,
) -> Result<OrchestratorStore> {
    let run = orchestrator::resolve_run(context.root(), selector)?;
    Ok(OrchestratorStore::open(context.root(), run)?)
}

#[cfg(test)]
mod tests {
    use super::pty::{
        loopback_tcp_endpoint, record_missing_pty_worker, update_pty_worker_from_info,
    };
    use super::spawn::resolve_structured_account;
    use super::wait::parse_duration;
    use super::*;
    use hl_engine::accounts::Profiles;
    use hl_engine::orchestrator::{WorkerLabel, WorkerProvider, WorkerRecord, WorkerStatus};
    use hl_mux::model::{PaneInfo, PaneStatus};
    use std::time::Duration;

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

    fn pty_worker_store(temporary: &tempfile::TempDir) -> (OrchestratorStore, WorkerRecord) {
        let mut store = OrchestratorStore::init(
            temporary.path(),
            Some("test".into()),
            None,
            PathBuf::from("/tmp"),
        )
        .unwrap();
        store
            .add_worker(
                WorkerLabel::new("worker"),
                WorkerDriver::PtyMux {
                    server: None,
                    session: Some("session".into()),
                    pane: Some("pane".into()),
                    command: vec!["sh".into()],
                },
                Vec::new(),
                PathBuf::from("/tmp"),
                false,
                None,
            )
            .unwrap();
        store
            .update_worker("worker", |worker| worker.status = WorkerStatus::Running)
            .unwrap();
        let worker = store.worker("worker").unwrap();
        (store, worker)
    }

    fn pane_info(status: PaneStatus) -> PaneInfo {
        PaneInfo {
            id: "pane".parse().unwrap(),
            session: "session".parse().unwrap(),
            window: None,
            label: None,
            status,
            rows: 24,
            cols: 80,
            output_bytes: 100,
            pid: Some(1),
            cwd: None,
            command: vec!["sh".into()],
            title: None,
            input_locked: false,
        }
    }

    #[test]
    fn stale_running_snapshot_does_not_overwrite_cancellation() {
        let temporary = tempfile::tempdir().unwrap();
        let (mut store, current) = pty_worker_store(&temporary);
        store.cancel_worker("worker").unwrap();
        let before_events = store.events().unwrap().len();
        let worker = update_pty_worker_from_info(
            &mut store,
            "worker",
            &current,
            pane_info(PaneStatus::Running),
        )
        .unwrap();
        assert_eq!(worker.status, WorkerStatus::Cancelled);
        assert_eq!(store.events().unwrap().len(), before_events);
    }

    #[test]
    fn stale_missing_snapshot_does_not_overwrite_cancellation() {
        let temporary = tempfile::tempdir().unwrap();
        let (mut store, current) = pty_worker_store(&temporary);
        store.cancel_worker("worker").unwrap();
        let worker = record_missing_pty_worker(&mut store, "worker", &current).unwrap();
        assert_eq!(worker.status, WorkerStatus::Cancelled);
    }

    #[test]
    fn active_cancellation_marks_a_missing_pane_cancelled() {
        let temporary = tempfile::tempdir().unwrap();
        let (mut store, current) = pty_worker_store(&temporary);
        store.request_worker_cancellation("worker").unwrap();
        let worker = record_missing_pty_worker(&mut store, "worker", &current).unwrap();
        assert_eq!(worker.status, WorkerStatus::Cancelled);
    }

    #[test]
    fn abandoned_cancellation_marks_a_missing_pane_failed() {
        let temporary = tempfile::tempdir().unwrap();
        let (mut store, current) = pty_worker_store(&temporary);
        store.request_worker_cancellation("worker").unwrap();
        let mut worker = store.worker("worker").unwrap();
        worker.output.cancel_owner_pid = Some((i32::MAX - 1) as u32);
        store.save_worker(&worker).unwrap();
        let worker = record_missing_pty_worker(&mut store, "worker", &current).unwrap();
        assert_eq!(worker.status, WorkerStatus::Failed);
        assert!(!worker.output.cancel_requested);
    }

    #[test]
    fn loopback_tcp_endpoint_only_accepts_loopback() {
        assert!(loopback_tcp_endpoint("tcp://127.0.0.1:9000"));
        assert!(loopback_tcp_endpoint("tcp://localhost:9000"));
        assert!(loopback_tcp_endpoint("tcp://[::1]:9000"));
        assert!(loopback_tcp_endpoint("tcp://0.0.0.0:9000"));
        assert!(!loopback_tcp_endpoint("tcp://example.com:9000"));
        assert!(!loopback_tcp_endpoint("example.com:9000"));
    }

    #[test]
    fn parses_durations() {
        assert_eq!(parse_duration("250ms").unwrap(), Duration::from_millis(250));
        assert_eq!(parse_duration("10s").unwrap(), Duration::from_secs(10));
        assert_eq!(parse_duration("5m").unwrap(), Duration::from_secs(300));
    }
}
