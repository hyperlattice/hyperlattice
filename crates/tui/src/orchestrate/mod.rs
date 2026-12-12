mod attach;
mod print;
mod spawn;
mod wait;

use crate::daemon;
use crate::paths::Paths;
use clap::{Args, Subcommand, ValueEnum};
use eyre::Result;
use hl_core::EngineCommand;
use hl_engine::orchestrator::{self, OrchestratorStore, WorkerRecord};
use hl_engine::remote;
use std::path::PathBuf;
use std::time::Duration;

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
#[allow(clippy::large_enum_variant)]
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
        #[arg(
            long,
            help = "Pin a worker node, or use auto for constraint-based placement"
        )]
        node: Option<String>,
        #[arg(
            long = "require",
            help = "Placement constraint tag:x, repo:x, os:x, arch:x, account:x, provider:x, or quota:n; repeatable"
        )]
        requirements: Vec<String>,
        #[command(flatten)]
        selector: Box<RunSelector>,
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
        OrchestrateCommand::Init { name, goal, json } => init_run(&context, name, goal, json)?,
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
            node,
            requirements,
            selector,
            json,
        } => {
            spawn::spawn_worker(
                &context,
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
                node,
                requirements,
                *selector,
                json,
            )
            .await?
        }
        OrchestrateCommand::Ls { selector, json } => print::list_workers(&context, selector, json)?,
        OrchestrateCommand::Status {
            label,
            selector,
            json,
        } => print::show_status(&context, label, selector, json)?,
        OrchestrateCommand::Send {
            label,
            prompt,
            selector,
        } => spawn::send_worker(&context, label, prompt, selector)?,
        OrchestrateCommand::Read {
            label,
            tail,
            diff,
            json,
            selector,
        } => print::read_worker(&context, label, tail, diff, json, selector)?,
        OrchestrateCommand::Wait {
            labels,
            any,
            timeout,
            json,
            selector,
        } => wait::wait_command(&context, labels, any, timeout, json, selector).await?,
        OrchestrateCommand::Attach { label, selector } => {
            attach::attach_command(&context, label, selector)?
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
        print::print_json_line(store.run())?;
    } else {
        println!("{}", store.run().id);
    }
    Ok(())
}

async fn cancel_remote_turn(context: &OrchestrateContext, worker: &WorkerRecord) {
    let Some(session) = worker.output.session_id else {
        return;
    };
    let Some(endpoint) = worker
        .placement
        .as_ref()
        .and_then(|placement| placement.endpoint.as_ref())
    else {
        return;
    };
    let paths = Paths {
        config: context.config.clone(),
        data: context.data.clone(),
    };
    let Some(token) = daemon::token_for_endpoint(&paths, endpoint) else {
        return;
    };
    let _ = tokio::time::timeout(
        Duration::from_secs(2),
        remote::send_remote_command(endpoint, &token, EngineCommand::CancelTurn { session }),
    )
    .await;
}

async fn cancel_worker(
    context: &OrchestrateContext,
    label: String,
    selector: RunSelector,
    json: bool,
) -> Result<()> {
    let mut store = open_store(context, selector.run.as_deref())?;
    let refreshed = store.refresh_worker(&label)?;
    cancel_remote_turn(context, &refreshed).await;
    let worker = store.cancel_worker(&label)?;
    if json {
        print::print_json_line(&worker)?;
    } else {
        print::print_workers(std::slice::from_ref(&worker), false)?;
    }
    Ok(())
}

pub(super) fn open_store(
    context: &OrchestrateContext,
    selector: Option<&str>,
) -> Result<OrchestratorStore> {
    let run = orchestrator::resolve_run(context.root(), selector)?;
    Ok(OrchestratorStore::open(context.root(), run)?)
}

#[cfg(test)]
mod tests {
    use super::OrchestrateContext;
    use super::spawn::resolve_structured_account;
    use super::wait::parse_duration;
    use hl_engine::accounts::Profiles;
    use hl_engine::orchestrator::WorkerProvider;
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

    #[tokio::test]
    async fn cancelling_a_remote_worker_forwards_cancel_turn() {
        use chrono::Utc;
        use hl_core::{
            EngineCommand, NodeId, OrchestrationRunId, SessionId, WorkerDriver, WorkerId,
            WorkerLabel, WorkerPlacement, WorkerStatus,
        };
        use hl_engine::orchestrator::{OutputCursor, WorkerRecord};
        use hl_engine::remote;
        use tokio::net::TcpListener;
        use tokio::sync::mpsc;

        let temporary = tempfile::tempdir().unwrap();
        let data = temporary.path().join("data");
        let daemon_root = data.join("daemon");
        std::fs::create_dir_all(&daemon_root).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("tcp://{}", listener.local_addr().unwrap());
        let token = "test-token".to_string();
        let file = remote::DaemonFile {
            pid: std::process::id(),
            endpoint: endpoint.clone(),
            token: token.clone(),
            node: NodeId::random(),
            node_name: "testbox".into(),
            protocol: remote::REMOTE_ENGINE_PROTOCOL,
            version: "test".into(),
            started: Utc::now(),
        };
        std::fs::write(
            remote::daemon_file(&daemon_root),
            serde_json::to_vec(&file).unwrap(),
        )
        .unwrap();

        let (command_sender, mut command_receiver) = mpsc::unbounded_channel();
        let (_event_sender, event_receiver) = mpsc::unbounded_channel();
        let engine = hl_engine::EngineHandle {
            commands: command_sender,
            events: event_receiver,
        };
        let server = tokio::spawn(remote::serve_remote_engine(
            listener,
            token,
            file.node,
            "testbox".into(),
            engine,
        ));

        let session = SessionId::random();
        let worker = WorkerRecord {
            id: WorkerId::random(),
            run: OrchestrationRunId::random(),
            label: WorkerLabel::new("remote-worker"),
            driver: WorkerDriver::PtyMux {
                server: None,
                session: None,
                pane: None,
                command: Vec::new(),
            },
            status: WorkerStatus::Running,
            owns: Vec::new(),
            cwd: temporary.path().to_path_buf(),
            worktree: false,
            branch: None,
            placement: Some(WorkerPlacement {
                node: "testbox".into(),
                automatic: true,
                endpoint: Some(endpoint.into()),
                constraints: Vec::new(),
            }),
            created_at: Utc::now(),
            updated_at: Utc::now(),
            turn: 1,
            process: None,
            output: OutputCursor {
                session_id: Some(session),
                ..OutputCursor::default()
            },
            error: None,
        };
        let context = OrchestrateContext {
            config: temporary.path().join("config"),
            data,
            engine: "fake",
            explicit_config: true,
            explicit_data: true,
            adopt: false,
        };

        super::cancel_remote_turn(&context, &worker).await;
        let command = tokio::time::timeout(Duration::from_secs(2), command_receiver.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            command,
            EngineCommand::CancelTurn { session: cancelled } if cancelled == session
        ));
        server.abort();
    }

    #[test]
    fn parses_durations() {
        assert_eq!(parse_duration("250ms").unwrap(), Duration::from_millis(250));
        assert_eq!(parse_duration("10s").unwrap(), Duration::from_secs(10));
        assert_eq!(parse_duration("5m").unwrap(), Duration::from_secs(300));
    }
}
