use crate::prefs::Prefs;
use eyre::{Result, bail, eyre};
use hl_core::{
    AccountId, AgentEvent, Attachment, Capabilities, EngineCommand, EngineEvent, Notice,
    NoticeLevel, PermissionKind, ProjectId, ProviderId, SessionId, SessionSetting, SessionStatus,
    StopReason, TokenUsage, UsageState, compare_quota_headroom,
};
use hl_engine::{EngineHandle, history, orchestrator};
use serde::Serialize;
use std::io::{self, Write};
use std::path::PathBuf;
use std::time::Duration;
use tokio::time::{Instant, timeout};

#[derive(Clone, Copy, Debug, clap::ValueEnum)]
pub enum Permission {
    Auto,
    ReadOnly,
    FullAccess,
}

pub struct ExecOptions {
    pub cwd: PathBuf,
    pub prompt: String,
    pub attachments: Vec<Attachment>,
    pub session: Option<SessionId>,
    pub last: bool,
    pub fork: Option<SessionId>,
    pub require_local_session_cwd: bool,
    pub worktree: bool,
    pub branch: Option<String>,
    pub account: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub clear_model: bool,
    pub clear_effort: bool,
    pub permission: Permission,
    pub timeout_seconds: Option<u64>,
    pub output_last_message: Option<PathBuf>,
    pub json: bool,
    pub prefs_path: PathBuf,
    pub remote_repository: Option<String>,
}

fn image_mime(data: &[u8]) -> Option<&'static str> {
    if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some("image/png");
    }
    if data.starts_with(b"\xff\xd8\xff") {
        return Some("image/jpeg");
    }
    if data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a") {
        return Some("image/gif");
    }
    if data.len() >= 12 && data.starts_with(b"RIFF") && &data[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    if data.starts_with(b"BM") {
        return Some("image/bmp");
    }
    if data.starts_with(b"II*\0") || data.starts_with(b"MM\0*") {
        return Some("image/tiff");
    }
    None
}

pub fn load_attachments(images: &[PathBuf], files: &[PathBuf]) -> Result<Vec<Attachment>> {
    let mut attachments = Vec::new();
    for path in images {
        let data = std::fs::read(path)
            .map_err(|error| eyre::eyre!("cannot read image {}: {error}", path.display()))?;
        let mime = image_mime(&data)
            .ok_or_else(|| eyre::eyre!("{} is not a supported image", path.display()))?;
        attachments.push(Attachment::Image {
            mime: mime.into(),
            data: data.into(),
        });
    }
    for path in files {
        let path = path
            .canonicalize()
            .map_err(|error| eyre::eyre!("cannot read file {}: {error}", path.display()))?;
        if !path.is_file() {
            bail!("{} is not a file", path.display());
        }
        attachments.push(Attachment::File(path));
    }
    Ok(attachments)
}

fn account_matches(account: &hl_core::Account, wanted: &str) -> bool {
    wanted.parse::<AccountId>().ok() == Some(account.id)
        || account.slug() == wanted
        || account.display_name().eq_ignore_ascii_case(wanted)
        || account.provider.slug() == wanted
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum JsonLine<'a> {
    TurnStarted {
        session: SessionId,
        worktree: bool,
        branch: Option<&'a str>,
        cwd: &'a PathBuf,
        parent: Option<SessionId>,
        #[serde(skip_serializing_if = "Option::is_none")]
        remote_node: Option<&'a str>,
    },
    SessionBound {
        session: SessionId,
        native_id: String,
        resume_session: SessionId,
    },
    Agent {
        session: SessionId,
        event: &'a AgentEvent,
    },
    Notice {
        notice: &'a Notice,
    },
    Result {
        success: bool,
        response: &'a str,
        session: Option<SessionId>,
        error: Option<&'a str>,
        usage: Option<&'a TokenUsage>,
    },
}

fn emit(line: &JsonLine) -> Result<()> {
    let mut out = io::stdout().lock();
    serde_json::to_writer(&mut out, line)?;
    out.write_all(b"\n")?;
    out.flush()?;
    Ok(())
}

pub fn emit_result(
    session: Option<SessionId>,
    response: &str,
    error: Option<&str>,
    usage: Option<&TokenUsage>,
) -> Result<i32> {
    emit(&JsonLine::Result {
        success: error.is_none(),
        response,
        session,
        error,
        usage,
    })?;
    Ok(if error.is_none() { 0 } else { 1 })
}

#[derive(Default)]
struct Outcome {
    session: Option<SessionId>,
    answer: String,
    failed: Option<String>,
    usage: Option<TokenUsage>,
}

async fn wait_for_launch_commit() -> Result<()> {
    let Some(path) = std::env::var_os(orchestrator::LAUNCH_WORKER_FILE_ENV).map(PathBuf::from)
    else {
        return Ok(());
    };
    let Some(launch_id) = std::env::var(orchestrator::LAUNCH_ID_ENV).ok() else {
        return Ok(());
    };
    let Some(turn) = std::env::var_os(orchestrator::LAUNCH_TURN_ENV)
        .and_then(|value| value.to_string_lossy().parse::<u64>().ok())
    else {
        return Ok(());
    };
    for _ in 0..3000 {
        if let Ok(text) = std::fs::read_to_string(&path)
            && let Ok(worker) = serde_json::from_str::<orchestrator::WorkerRecord>(&text)
            && worker
                .process
                .as_ref()
                .is_some_and(|process| process.turn == turn && process.launch_id == launch_id)
        {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // An unmatched launch was never committed to the control plane. Exit
    // silently so its output files cannot poison a later committed turn.
    std::process::exit(2);
}

pub async fn run(
    engine: EngineHandle,
    options: ExecOptions,
    shutdown_completion: Option<tokio::sync::mpsc::UnboundedReceiver<()>>,
) -> Result<i32> {
    wait_for_launch_commit().await?;
    let json = options.json;
    let mut outcome = Outcome::default();
    let result = execute(engine, options, &mut outcome, shutdown_completion).await;
    if !json {
        return result;
    }
    let error = match result {
        Ok(_) => outcome.failed,
        Err(report) => Some(report.to_string()),
    };
    emit_result(
        outcome.session,
        &outcome.answer,
        error.as_deref(),
        outcome.usage.as_ref(),
    )
}

fn remote_project_root(
    snapshot: &hl_core::Snapshot,
    cwd: &std::path::Path,
    repository: Option<&str>,
) -> Option<PathBuf> {
    let wanted = repository?.trim();
    if wanted.is_empty() {
        return None;
    }
    let matches: Vec<_> = snapshot
        .projects
        .iter()
        .filter(|project| project.name == wanted || project.id.to_string() == wanted)
        .collect();
    match matches.as_slice() {
        [project] => return Some(project.root.clone()),
        [] => return None,
        _ => {}
    }
    matches
        .into_iter()
        .find(|project| project.root == cwd)
        .map(|project| project.root.clone())
}

async fn execute(
    mut engine: EngineHandle,
    mut options: ExecOptions,
    outcome: &mut Outcome,
    mut shutdown_completion: Option<tokio::sync::mpsc::UnboundedReceiver<()>>,
) -> Result<i32> {
    let mut remote_node = None;
    let snapshot = timeout(Duration::from_secs(30), async {
        loop {
            match engine.events.recv().await {
                Some(EngineEvent::RemoteNode {
                    name,
                    connected: true,
                    ..
                }) => remote_node = Some(name),
                Some(EngineEvent::Snapshot(snapshot)) => return Ok(snapshot),
                Some(_) => {}
                None => bail!("engine stopped before startup completed"),
            }
        }
    })
    .await
    .map_err(|_| eyre!("engine startup timed out"))??;
    if let Some(root) = remote_project_root(
        &snapshot,
        &options.cwd,
        options.remote_repository.as_deref(),
    ) {
        options.cwd = root;
    }
    let wanted = options
        .account
        .as_deref()
        .map(str::trim)
        .filter(|requested| !requested.is_empty())
        .map(str::to_ascii_lowercase);
    if (options.session.is_some() || options.last || options.fork.is_some())
        && let Some(wanted) = &wanted
        && !snapshot
            .accounts
            .iter()
            .any(|account| account_matches(account, wanted))
    {
        bail!("no account matches {}", options.account.as_deref().unwrap());
    }
    let account_matches_session = |meta: &hl_core::SessionMeta| {
        wanted.as_ref().is_none_or(|wanted| {
            snapshot
                .accounts
                .iter()
                .find(|account| account.id == meta.account)
                .is_some_and(|account| account_matches(account, wanted))
        })
    };
    let resume = if let Some(session) = options.session {
        let meta = snapshot
            .sessions
            .iter()
            .find(|meta| meta.id == session)
            .ok_or_else(|| eyre::eyre!("no session matches {session}"))?
            .clone();
        outcome.session = Some(session);
        if meta.archived {
            bail!("that session is archived; unarchive it before continuing");
        }
        Some(meta)
    } else if options.last {
        let meta = snapshot
            .sessions
            .iter()
            .filter(|meta| !meta.archived && account_matches_session(meta))
            .max_by_key(|meta| meta.updated_at)
            .cloned()
            .ok_or_else(|| eyre::eyre!("no recent session matches --last"))?;
        outcome.session = Some(meta.id);
        Some(meta)
    } else {
        None
    };
    let fork = if let Some(session) = options.fork {
        let meta = snapshot
            .sessions
            .iter()
            .find(|meta| meta.id == session)
            .ok_or_else(|| eyre::eyre!("no session matches {session}"))?
            .clone();
        if meta.archived {
            bail!("that session is archived; unarchive it before forking");
        }
        if !account_matches_session(&meta) {
            bail!("session {session} belongs to a different account");
        }
        Some(meta)
    } else {
        None
    };
    let default_account = Prefs::load(&options.prefs_path).default_account;
    let source = resume.as_ref().or(fork.as_ref());
    if options.require_local_session_cwd
        && let Some(meta) = source
        && !meta.cwd.is_dir()
    {
        bail!(
            "session {session} working directory {} does not exist",
            meta.cwd.display(),
            session = meta.id
        );
    }
    let account = if let Some(meta) = source {
        let slug = snapshot
            .accounts
            .iter()
            .find(|account| account.id == meta.account)
            .map(|account| account.slug())
            .ok_or_else(|| eyre::eyre!("the session's account is not available"))?;
        let keeps_account = wanted.as_ref().is_none() || account_matches_session(meta);
        select_account(
            &mut engine,
            &snapshot,
            if keeps_account {
                Some(&slug)
            } else {
                options.account.as_deref()
            },
            None,
            options.permission,
        )
        .await?
    } else {
        select_account(
            &mut engine,
            &snapshot,
            options.account.as_deref(),
            default_account,
            options.permission,
        )
        .await?
    };
    let (session, session_meta) = if let Some(meta) = resume {
        (meta.id, meta)
    } else if let Some(parent) = fork {
        let existing: std::collections::HashSet<SessionId> =
            snapshot.sessions.iter().map(|session| session.id).collect();
        engine.commands.send(EngineCommand::ForkSession {
            session: parent.id,
            at_turn: None,
        })?;
        let meta = wait_for_fork(&mut engine, parent.id, &existing).await?;
        (meta.id, meta)
    } else {
        let project = history::project_id(&options.cwd);
        engine.commands.send(EngineCommand::AddProject {
            root: options.cwd.clone(),
        })?;
        if options.worktree {
            engine.commands.send(EngineCommand::CreateWorktreeSession {
                account,
                project,
                branch: options.branch.clone(),
            })?;
        } else {
            engine
                .commands
                .send(EngineCommand::CreateSession { account, project })?;
        }
        let existing: std::collections::HashSet<SessionId> =
            snapshot.sessions.iter().map(|session| session.id).collect();
        let meta = wait_for_session(
            &mut engine,
            account,
            project,
            &existing,
            options.worktree,
            options.json,
        )
        .await?;
        (meta.id, meta)
    };
    let (session, session_meta) = if session_meta.account == account {
        (session, session_meta)
    } else {
        switch_account(&mut engine, session, account).await?
    };
    outcome.session = Some(session);
    let capabilities = snapshot
        .capabilities
        .iter()
        .find_map(|(id, capabilities)| (*id == account).then_some(capabilities));
    if options
        .attachments
        .iter()
        .any(|attachment| matches!(attachment, Attachment::Image { .. }))
        && !capabilities.is_some_and(|capabilities| capabilities.images)
    {
        bail!("the selected account does not accept images");
    }
    let permission = permission_mode(capabilities, options.permission)
        .ok_or_else(|| eyre::eyre!("the selected account does not support that permission mode"))?;
    engine.commands.send(EngineCommand::SetSessionConfig {
        session,
        setting: SessionSetting::Permission(permission),
    })?;
    if options.clear_model {
        engine.commands.send(EngineCommand::SetSessionConfig {
            session,
            setting: SessionSetting::ClearModel,
        })?;
    }
    if let Some(model) = options.model {
        engine.commands.send(EngineCommand::SetSessionConfig {
            session,
            setting: SessionSetting::Model(model),
        })?;
    }
    if options.clear_effort {
        engine.commands.send(EngineCommand::SetSessionConfig {
            session,
            setting: SessionSetting::ClearEffort,
        })?;
    }
    if let Some(effort) = options.effort {
        engine.commands.send(EngineCommand::SetSessionConfig {
            session,
            setting: SessionSetting::Effort(effort),
        })?;
    }
    if !options.json
        && let Some(remote_node) = remote_node.as_deref()
    {
        eprintln!("Running on remote Hyperlattice node {remote_node}");
    }
    engine.commands.send(EngineCommand::Prompt {
        session,
        text: options.prompt,
        attachments: options.attachments,
    })?;
    if options.json {
        emit(&JsonLine::TurnStarted {
            session,
            worktree: session_meta.worktree,
            branch: session_meta.branch.as_deref(),
            cwd: &session_meta.cwd,
            parent: session_meta.parent,
            remote_node: remote_node.as_deref(),
        })?;
    }

    let deadline = options
        .timeout_seconds
        .map(|seconds| Instant::now() + Duration::from_secs(seconds));
    let Outcome {
        answer,
        failed,
        usage,
        ..
    } = outcome;
    let mut ends_with_newline = true;
    loop {
        let next = if let Some(deadline) = deadline {
            let now = Instant::now();
            if now >= deadline {
                let _ = engine.commands.send(EngineCommand::CancelTurn { session });
                let _ = engine.commands.send(EngineCommand::Shutdown);
                bail!("headless run timed out");
            }
            match timeout(deadline - now, engine.events.recv()).await {
                Ok(next) => next,
                Err(_) => {
                    let _ = engine.commands.send(EngineCommand::CancelTurn { session });
                    let _ = engine.commands.send(EngineCommand::Shutdown);
                    bail!("headless run timed out");
                }
            }
        } else {
            engine.events.recv().await
        };
        let Some(event) = next else {
            let _ = engine.commands.send(EngineCommand::Shutdown);
            bail!("engine stopped during the run");
        };
        match event {
            EngineEvent::SessionBound {
                session: id,
                native_id,
                resume_session,
                ..
            } if id == session && options.json => {
                emit(&JsonLine::SessionBound {
                    session,
                    native_id,
                    resume_session,
                })?;
            }
            EngineEvent::Agent { session: id, event } if id == session => {
                if options.json {
                    emit(&JsonLine::Agent {
                        session,
                        event: &event,
                    })?;
                }
                match event {
                    AgentEvent::TextItemStarted => answer.clear(),
                    AgentEvent::TextDelta(text) => {
                        answer.push_str(&text);
                        if !options.json {
                            print!("{text}");
                            io::stdout().flush()?;
                            ends_with_newline = text.ends_with('\n');
                        }
                    }
                    AgentEvent::Error(error) => {
                        eprintln!("{}", error.message);
                        *failed = Some(error.message);
                    }
                    AgentEvent::PermissionRequest { id, options, .. } => {
                        if let Some(reject) = options.iter().find_map(|option| {
                            matches!(
                                option.kind,
                                PermissionKind::RejectOnce | PermissionKind::RejectAlways
                            )
                            .then(|| option.id.clone())
                        }) {
                            engine.commands.send(EngineCommand::RespondPermission {
                                session,
                                request: id,
                                option: reject,
                            })?;
                        } else {
                            let _ = engine.commands.send(EngineCommand::CancelTurn { session });
                            *failed = Some("headless run cannot answer a permission prompt".into());
                        }
                    }
                    AgentEvent::QuestionRequest { .. } | AgentEvent::PlanProposal(_) => {
                        let _ = engine.commands.send(EngineCommand::CancelTurn { session });
                        *failed = Some("headless run cannot answer an interactive prompt".into());
                    }
                    AgentEvent::TurnEnded(reason) => {
                        let stop_error = match reason {
                            StopReason::EndTurn => None,
                            StopReason::MaxTokens => {
                                Some("agent stopped because the output token limit was reached")
                            }
                            StopReason::Refusal => Some("agent refused the request"),
                            StopReason::Cancelled => Some("agent turn was cancelled"),
                        };
                        if failed.is_none() {
                            *failed = stop_error.map(str::to_owned);
                        }
                        break;
                    }
                    _ => {}
                }
            }
            EngineEvent::TokenUsage {
                session: id,
                usage: next,
            } if id == session => {
                *usage = Some(next);
            }
            EngineEvent::SessionStatus {
                session: id,
                status,
            } if id == session && status == SessionStatus::Failed => {
                if failed.is_none() {
                    *failed = Some("agent turn failed".into());
                }
                break;
            }
            EngineEvent::Notice(notice)
                if matches!(notice.level, NoticeLevel::Warning | NoticeLevel::Error) =>
            {
                if options.json {
                    emit(&JsonLine::Notice { notice: &notice })?;
                }
                eprintln!("{}", notice.text);
                if notice.level == NoticeLevel::Error && failed.is_none() {
                    *failed = Some(notice.text);
                }
            }
            _ => {}
        }
    }
    let _ = engine.commands.send(EngineCommand::Shutdown);
    if let Some(mut completion) = shutdown_completion.take() {
        wait_for_shutdown_completion(&engine, session, &mut completion, deadline).await?;
    }
    if !options.json && !ends_with_newline {
        println!();
    }
    if failed.is_none()
        && let Some(path) = options.output_last_message
    {
        std::fs::write(path, &*answer)?;
    }
    Ok(if failed.is_some() { 1 } else { 0 })
}

async fn wait_for_shutdown_completion(
    engine: &EngineHandle,
    session: SessionId,
    completion: &mut tokio::sync::mpsc::UnboundedReceiver<()>,
    deadline: Option<Instant>,
) -> Result<()> {
    let expired = if let Some(deadline) = deadline {
        let remaining = deadline.saturating_duration_since(Instant::now());
        timeout(remaining, completion.recv()).await.is_err()
    } else {
        let _ = completion.recv().await;
        false
    };
    if expired {
        let _ = engine
            .commands
            .send(EngineCommand::CancelWorktreeSetup { session });
        let _ = timeout(Duration::from_secs(2), completion.recv()).await;
        bail!("headless run timed out");
    }
    Ok(())
}

async fn wait_for_fork(
    engine: &mut EngineHandle,
    parent: SessionId,
    existing: &std::collections::HashSet<SessionId>,
) -> Result<hl_core::SessionMeta> {
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(10) {
        match timeout(Duration::from_secs(1), engine.events.recv()).await {
            Ok(Some(EngineEvent::SessionUpserted(meta)))
                if meta.parent == Some(parent) && !existing.contains(&meta.id) =>
            {
                return Ok(meta);
            }
            Ok(Some(_)) => {}
            Ok(None) => bail!("engine stopped while forking the session"),
            Err(_) => {}
        }
    }
    bail!("session fork timed out")
}

async fn switch_account(
    engine: &mut EngineHandle,
    session: SessionId,
    account: AccountId,
) -> Result<(SessionId, hl_core::SessionMeta)> {
    engine
        .commands
        .send(EngineCommand::SwitchAccount { session, account })?;
    let started = Instant::now();
    loop {
        if started.elapsed() >= Duration::from_secs(5) {
            bail!("account switch timed out");
        }
        match timeout(Duration::from_secs(1), engine.events.recv()).await {
            Ok(Some(EngineEvent::SessionUpserted(meta)))
                if meta.account == account
                    && (meta.id == session || meta.parent == Some(session)) =>
            {
                return Ok((meta.id, meta));
            }
            Ok(Some(EngineEvent::Notice(notice)))
                if matches!(notice.level, NoticeLevel::Warning | NoticeLevel::Error) =>
            {
                bail!(notice.text);
            }
            Ok(Some(_)) => {}
            Ok(None) => bail!("engine stopped while switching accounts"),
            Err(_) => {}
        }
    }
}

async fn wait_for_session(
    engine: &mut EngineHandle,
    account: AccountId,
    project: ProjectId,
    existing: &std::collections::HashSet<SessionId>,
    worktree: bool,
    json: bool,
) -> Result<hl_core::SessionMeta> {
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(10) {
        match timeout(Duration::from_secs(1), engine.events.recv()).await {
            Ok(Some(EngineEvent::SessionUpserted(meta)))
                if meta.account == account
                    && meta.project == project
                    && !existing.contains(&meta.id) =>
            {
                return Ok(meta);
            }
            Ok(Some(EngineEvent::Notice(notice)))
                if worktree
                    && matches!(notice.level, NoticeLevel::Warning | NoticeLevel::Error)
                    && (notice.text.starts_with("Could not create worktree:")
                        || (notice.level == NoticeLevel::Error
                            && notice.text.contains("worktree"))) =>
            {
                bail!(notice.text);
            }
            Ok(Some(EngineEvent::Notice(notice)))
                if worktree && notice.level == NoticeLevel::Warning =>
            {
                if json {
                    emit(&JsonLine::Notice { notice: &notice })?;
                } else {
                    eprintln!("{}", notice.text);
                }
            }
            Ok(Some(_)) => {}
            Ok(None) => bail!("engine stopped while creating the session"),
            Err(_) => {}
        }
    }
    bail!("session creation timed out")
}

fn best_usage_account<'a>(
    entries: impl IntoIterator<Item = (AccountId, Option<&'a UsageState>)>,
) -> Option<AccountId> {
    let mut best: Option<(AccountId, Option<f32>)> = None;
    for (account, state) in entries {
        let headroom = state.and_then(UsageState::quota_headroom_pct);
        if best.is_none_or(|(_, best_headroom)| {
            compare_quota_headroom(headroom, best_headroom) == std::cmp::Ordering::Greater
        }) {
            best = Some((account, headroom));
        }
    }
    best.map(|(account, _)| account)
}

async fn select_account(
    engine: &mut EngineHandle,
    snapshot: &hl_core::Snapshot,
    requested: Option<&str>,
    default_account: Option<AccountId>,
    permission: Permission,
) -> Result<AccountId> {
    let accounts = &snapshot.accounts;
    let mut requested_provider = None;
    let requested = if let Some(requested) = requested {
        let wanted = requested.trim().to_ascii_lowercase();
        if let Some(provider) = ProviderId::parse(&wanted) {
            requested_provider = Some(provider);
            None
        } else {
            let wanted_id = wanted.parse::<AccountId>().ok();
            Some(
                accounts
                    .iter()
                    .find(|account| {
                        wanted_id == Some(account.id)
                            || account.slug() == wanted
                            || account.display_name().eq_ignore_ascii_case(&wanted)
                    })
                    .map(|account| account.id)
                    .ok_or_else(|| eyre::eyre!("no account matches {requested}"))?,
            )
        }
    } else {
        None
    };
    let candidates = accounts
        .iter()
        .filter(|account| requested_provider.is_none_or(|provider| account.provider == provider))
        .collect::<Vec<_>>();
    if let Some(provider) = requested_provider
        && candidates.is_empty()
    {
        bail!("no account matches {}", provider.slug());
    }
    let mut usage: std::collections::HashMap<AccountId, UsageState> =
        snapshot.usage.iter().cloned().collect();
    let checking = |state: &UsageState| matches!(state, UsageState::Unavailable(text) if text == "Checking usage…");
    let usable = |usage: &std::collections::HashMap<AccountId, UsageState>, account: AccountId| {
        !matches!(usage.get(&account), Some(UsageState::SignedOut))
            && !usage.get(&account).is_some_and(checking)
    };
    let supports = |account: AccountId| {
        permission_mode(
            snapshot
                .capabilities
                .iter()
                .find_map(|(id, capabilities)| (*id == account).then_some(capabilities)),
            permission,
        )
        .is_some()
    };
    let fallback = |usage: &std::collections::HashMap<AccountId, UsageState>| {
        best_usage_account(candidates.iter().filter_map(|account| {
            (supports(account.id) && !matches!(usage.get(&account.id), Some(UsageState::SignedOut)))
                .then_some((account.id, usage.get(&account.id)))
        }))
    };
    let mut preferred = requested
        .or_else(|| {
            (requested_provider.is_none())
                .then_some(default_account)
                .flatten()
        })
        .filter(|account| candidates.iter().any(|candidate| candidate.id == *account));
    if preferred.is_none() && candidates.len() == 1 {
        return Ok(candidates[0].id);
    }
    let started = Instant::now();
    loop {
        if let Some(account) = preferred {
            if matches!(usage.get(&account), Some(UsageState::SignedOut)) {
                if requested == Some(account) {
                    bail!("the selected account is signed out; run hyperlattice login first");
                }
                preferred = None;
            } else if usable(&usage, account) {
                return Ok(account);
            }
        } else if let Some(account) = best_usage_account(candidates.iter().filter_map(|account| {
            (supports(account.id) && usable(&usage, account.id))
                .then_some((account.id, usage.get(&account.id)))
        })) {
            return Ok(account);
        }
        if started.elapsed() >= Duration::from_secs(5) {
            break;
        }
        match timeout(Duration::from_secs(1), engine.events.recv()).await {
            Ok(Some(EngineEvent::Usage { account, state })) => {
                usage.insert(account, state);
            }
            Ok(Some(_)) => {}
            Ok(None) => bail!("engine stopped while checking accounts"),
            Err(_) => break,
        }
    }
    if let Some(account) = preferred {
        if matches!(usage.get(&account), Some(UsageState::SignedOut)) {
            if requested == Some(account) {
                bail!("the selected account is signed out; run hyperlattice login first");
            }
        } else {
            return Ok(account);
        }
    }
    fallback(&usage).ok_or_else(|| {
        eyre::eyre!("no signed-in accounts are available; run hyperlattice login first")
    })
}

fn permission_mode(capabilities: Option<&Capabilities>, requested: Permission) -> Option<String> {
    let has = |id: &str| {
        capabilities
            .map(|capabilities| {
                capabilities
                    .permission_modes
                    .iter()
                    .any(|mode| mode.id == id)
            })
            .unwrap_or(true)
    };
    match requested {
        Permission::Auto if has("auto") => Some("auto".into()),
        Permission::Auto if has("accept-edits") => Some("accept-edits".into()),
        Permission::ReadOnly if has("read-only") => Some("read-only".into()),
        Permission::FullAccess if has("full-access") => Some("full-access".into()),
        Permission::FullAccess if has("bypass") => Some("bypass".into()),
        Permission::Auto | Permission::ReadOnly | Permission::FullAccess => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{account_matches, best_usage_account, image_mime, load_attachments};
    use std::path::{Path, PathBuf};

    #[test]
    fn remote_project_root_uses_a_unique_matching_project() {
        let project = hl_core::Project {
            id: hl_core::ProjectId::from_u128(90),
            root: PathBuf::from("/remote/website"),
            name: "website".into(),
        };
        let snapshot = hl_core::Snapshot {
            projects: vec![project.clone()],
            ..hl_core::Snapshot::default()
        };
        assert_eq!(
            super::remote_project_root(&snapshot, Path::new("/local/website"), Some("website")),
            Some(PathBuf::from("/remote/website"))
        );
        assert_eq!(
            super::remote_project_root(&snapshot, Path::new("/local/website"), Some("missing")),
            None
        );
    }

    #[tokio::test]
    async fn strict_resume_rejects_a_missing_session_working_directory() {
        let (commands, _commands_inbox) = tokio::sync::mpsc::unbounded_channel();
        let (events_out, events) = tokio::sync::mpsc::unbounded_channel();
        let session = hl_core::SessionId::from_u128(91);
        let missing = PathBuf::from("/definitely/missing/hyperlattice-automation-worktree");
        events_out
            .send(hl_core::EngineEvent::Snapshot(hl_core::Snapshot {
                sessions: vec![hl_core::SessionMeta {
                    id: session,
                    account: hl_core::AccountId::from_u128(1),
                    project: hl_core::ProjectId::from_u128(2),
                    title: "automation".into(),
                    cwd: missing.clone(),
                    branch: None,
                    updated_at: chrono::Utc::now(),
                    archived: false,
                    worktree: true,
                    parent: None,
                }],
                ..hl_core::Snapshot::default()
            }))
            .unwrap();
        drop(events_out);
        let mut outcome = super::Outcome::default();
        let error = super::execute(
            hl_engine::EngineHandle { commands, events },
            super::ExecOptions {
                cwd: PathBuf::from("."),
                prompt: "test".into(),
                attachments: Vec::new(),
                session: Some(session),
                last: false,
                fork: None,
                require_local_session_cwd: true,
                worktree: false,
                branch: None,
                account: None,
                model: None,
                effort: None,
                clear_model: false,
                clear_effort: false,
                permission: super::Permission::Auto,
                timeout_seconds: Some(1),
                output_last_message: None,
                json: true,
                prefs_path: PathBuf::from("prefs.json"),
                remote_repository: None,
            },
            &mut outcome,
            None,
        )
        .await
        .unwrap_err();
        assert!(
            error.to_string().contains("working directory")
                && error.to_string().contains("does not exist"),
            "unexpected error: {error}"
        );
    }

    #[tokio::test]
    async fn execute_accepts_remote_metadata_before_the_snapshot() {
        let (commands, _commands_inbox) = tokio::sync::mpsc::unbounded_channel();
        let (events_out, events) = tokio::sync::mpsc::unbounded_channel();
        events_out
            .send(hl_core::EngineEvent::RemoteNode {
                node: hl_core::NodeId::from_u128(1),
                name: "earth".into(),
                connected: true,
            })
            .unwrap();
        events_out
            .send(hl_core::EngineEvent::Snapshot(hl_core::Snapshot::default()))
            .unwrap();
        drop(events_out);
        let mut outcome = super::Outcome::default();
        let error = super::execute(
            hl_engine::EngineHandle { commands, events },
            super::ExecOptions {
                cwd: PathBuf::from("."),
                prompt: "test".into(),
                attachments: Vec::new(),
                session: None,
                last: false,
                fork: None,
                require_local_session_cwd: false,
                worktree: false,
                branch: None,
                account: None,
                model: None,
                effort: None,
                clear_model: false,
                clear_effort: false,
                permission: super::Permission::Auto,
                timeout_seconds: Some(1),
                output_last_message: None,
                json: true,
                prefs_path: PathBuf::from("prefs.json"),
                remote_repository: None,
            },
            &mut outcome,
            None,
        )
        .await
        .unwrap_err();
        assert!(
            !error.to_string().contains("startup"),
            "unexpected error: {error}"
        );
    }

    #[tokio::test]
    async fn worktree_creation_warnings_do_not_fail_session_wait() {
        let (commands, _commands_inbox) = tokio::sync::mpsc::unbounded_channel();
        let (events_out, events) = tokio::sync::mpsc::unbounded_channel();
        let account = hl_core::AccountId::from_u128(11);
        let project = hl_core::ProjectId::from_u128(12);
        let meta = hl_core::SessionMeta {
            id: hl_core::SessionId::from_u128(13),
            account,
            project,
            title: "worktree:test".into(),
            cwd: PathBuf::from("/tmp/worktree"),
            branch: Some("test".into()),
            updated_at: chrono::Utc::now(),
            archived: false,
            worktree: true,
            parent: None,
        };
        events_out
            .send(hl_core::EngineEvent::Notice(hl_core::Notice {
                level: hl_core::NoticeLevel::Warning,
                text: ".hyperlattice.toml is invalid; using the default worktree checkout".into(),
            }))
            .unwrap();
        events_out
            .send(hl_core::EngineEvent::SessionUpserted(meta.clone()))
            .unwrap();
        let mut engine = hl_engine::EngineHandle { commands, events };
        let found = super::wait_for_session(
            &mut engine,
            account,
            project,
            &std::collections::HashSet::new(),
            true,
            true,
        )
        .await
        .unwrap();
        assert_eq!(found, meta);
    }

    #[tokio::test]
    async fn fatal_worktree_creation_warnings_fail_session_wait() {
        let (commands, _commands_inbox) = tokio::sync::mpsc::unbounded_channel();
        let (events_out, events) = tokio::sync::mpsc::unbounded_channel();
        events_out
            .send(hl_core::EngineEvent::Notice(hl_core::Notice {
                level: hl_core::NoticeLevel::Warning,
                text: "Could not create worktree: target exists".into(),
            }))
            .unwrap();
        let mut engine = hl_engine::EngineHandle { commands, events };
        let error = super::wait_for_session(
            &mut engine,
            hl_core::AccountId::from_u128(11),
            hl_core::ProjectId::from_u128(12),
            &std::collections::HashSet::new(),
            true,
            true,
        )
        .await
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            "Could not create worktree: target exists"
        );
    }
    #[tokio::test]
    async fn shutdown_deadline_cancels_worktree_setup_drain() {
        let (commands, mut commands_inbox) = tokio::sync::mpsc::unbounded_channel();
        let (_events_out, events) = tokio::sync::mpsc::unbounded_channel();
        let (completion_out, completion) = tokio::sync::mpsc::unbounded_channel();
        let session = hl_core::SessionId::from_u128(77);
        let engine = hl_engine::EngineHandle { commands, events };
        let task = tokio::spawn(async move {
            let mut completion = completion;
            super::wait_for_shutdown_completion(
                &engine,
                session,
                &mut completion,
                Some(tokio::time::Instant::now()),
            )
            .await
        });

        assert!(matches!(
            commands_inbox.recv().await,
            Some(hl_core::EngineCommand::CancelWorktreeSetup { session: id }) if id == session
        ));
        completion_out.send(()).unwrap();
        let error = task.await.unwrap().unwrap_err();
        assert!(error.to_string().contains("timed out"), "{error}");
    }

    #[test]
    fn turn_started_json_includes_remote_node_only_when_remote() {
        let cwd = PathBuf::from("/tmp/project");
        let session = hl_core::SessionId::from_u128(7);
        let remote = super::JsonLine::TurnStarted {
            session,
            worktree: false,
            branch: None,
            cwd: &cwd,
            parent: None,
            remote_node: Some("earth"),
        };
        let remote = serde_json::to_value(&remote).unwrap();
        assert_eq!(remote["remote_node"], "earth");

        let local = super::JsonLine::TurnStarted {
            session,
            worktree: false,
            branch: None,
            cwd: &cwd,
            parent: None,
            remote_node: None,
        };
        let local = serde_json::to_value(&local).unwrap();
        assert!(local.get("remote_node").is_none());
    }

    #[test]
    fn best_usage_account_prefers_observed_headroom_then_unknown() {
        let exhausted = hl_core::AccountId::from_u128(1);
        let unknown = hl_core::AccountId::from_u128(2);
        let low = hl_core::AccountId::from_u128(3);
        let high = hl_core::AccountId::from_u128(4);
        let window = |used_pct| {
            hl_core::UsageState::Fresh(vec![hl_core::UsageWindow {
                label: "5h".into(),
                used_pct,
                resets_at: None,
            }])
        };
        let exhausted_usage = window(100.0);
        let low_usage = window(80.0);
        let high_usage = window(20.0);
        assert_eq!(
            best_usage_account([
                (exhausted, Some(&exhausted_usage)),
                (unknown, None),
                (low, Some(&low_usage)),
                (high, Some(&high_usage)),
            ]),
            Some(high)
        );
        assert_eq!(
            best_usage_account([(exhausted, Some(&exhausted_usage)), (unknown, None)]),
            Some(unknown)
        );
        assert_eq!(
            best_usage_account([(unknown, None), (low, Some(&low_usage))]),
            Some(low)
        );
    }

    fn selection_account(id: hl_core::AccountId, label: &str) -> hl_core::Account {
        hl_core::Account {
            id,
            provider: hl_core::ProviderId::Codex,
            label: label.into(),
            identity: None,
            profile: hl_core::Profile::Adopted,
            login: Vec::new(),
            removable: false,
        }
    }

    fn usage_with_headroom(headroom: f32) -> hl_core::UsageState {
        hl_core::UsageState::Fresh(vec![hl_core::UsageWindow {
            label: "5h".into(),
            used_pct: 100.0 - headroom,
            resets_at: None,
        }])
    }

    async fn selected_account(
        snapshot: &hl_core::Snapshot,
        requested: Option<&str>,
        default_account: Option<hl_core::AccountId>,
    ) -> hl_core::AccountId {
        let (commands, _commands_inbox) = tokio::sync::mpsc::unbounded_channel();
        let (_events_out, events) = tokio::sync::mpsc::unbounded_channel();
        super::select_account(
            &mut hl_engine::EngineHandle { commands, events },
            snapshot,
            requested,
            default_account,
            super::Permission::Auto,
        )
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn provider_selection_uses_the_best_quota_instead_of_the_default() {
        let main = hl_core::AccountSlot::CodexMain.id();
        let alt = hl_core::AccountSlot::CodexAlt.id();
        let snapshot = hl_core::Snapshot {
            accounts: vec![
                selection_account(main, "Main"),
                selection_account(alt, "Alt"),
            ],
            usage: vec![
                (main, usage_with_headroom(5.0)),
                (alt, usage_with_headroom(80.0)),
            ],
            ..hl_core::Snapshot::default()
        };
        assert_eq!(
            selected_account(&snapshot, Some("codex"), Some(main)).await,
            alt
        );
    }

    #[tokio::test]
    async fn provider_selection_skips_signed_out_accounts() {
        let main = hl_core::AccountSlot::CodexMain.id();
        let alt = hl_core::AccountSlot::CodexAlt.id();
        let snapshot = hl_core::Snapshot {
            accounts: vec![
                selection_account(main, "Main"),
                selection_account(alt, "Alt"),
            ],
            usage: vec![(main, hl_core::UsageState::SignedOut)],
            ..hl_core::Snapshot::default()
        };
        assert_eq!(
            selected_account(&snapshot, Some("codex"), Some(main)).await,
            alt
        );
    }

    #[tokio::test]
    async fn exact_account_selection_still_honors_the_requested_account() {
        let main = hl_core::AccountSlot::CodexMain.id();
        let alt = hl_core::AccountSlot::CodexAlt.id();
        let snapshot = hl_core::Snapshot {
            accounts: vec![
                selection_account(main, "Main"),
                selection_account(alt, "Alt"),
            ],
            usage: vec![
                (main, usage_with_headroom(5.0)),
                (alt, usage_with_headroom(80.0)),
            ],
            ..hl_core::Snapshot::default()
        };
        assert_eq!(
            selected_account(&snapshot, Some("codex-main"), None).await,
            main
        );
    }

    #[test]
    fn best_usage_account_keeps_first_account_on_ties() {
        let first = hl_core::AccountId::from_u128(1);
        let second = hl_core::AccountId::from_u128(2);
        assert_eq!(
            best_usage_account([(first, None), (second, None)]),
            Some(first)
        );
    }

    #[test]
    fn account_matches_accepts_canonical_ids() {
        let account = hl_core::Account {
            id: hl_core::AccountSlot::ClaudeMain.id(),
            provider: hl_core::ProviderId::Claude,
            label: "Main".into(),
            identity: None,
            profile: hl_core::Profile::Adopted,
            login: Vec::new(),
            removable: false,
        };
        assert!(account_matches(
            &account,
            &hl_core::AccountSlot::ClaudeMain.id().to_string()
        ));
        assert!(account_matches(&account, "claude-main"));
        assert!(!account_matches(
            &account,
            &hl_core::AccountSlot::CodexMain.id().to_string()
        ));
    }

    #[test]
    fn image_mime_reads_common_magic_bytes() {
        assert_eq!(image_mime(b"\x89PNG\r\n\x1a\nrest"), Some("image/png"));
        assert_eq!(image_mime(b"\xff\xd8\xffrest"), Some("image/jpeg"));
        assert_eq!(image_mime(b"GIF89a rest"), Some("image/gif"));
        assert_eq!(image_mime(b"RIFF\0\0\0\0WEBP rest"), Some("image/webp"));
        assert_eq!(image_mime(b"BM rest"), Some("image/bmp"));
        assert_eq!(image_mime(b"II*\0rest"), Some("image/tiff"));
        assert_eq!(image_mime(b"plain text"), None);
    }

    #[test]
    fn load_attachments_reads_images_and_canonicalizes_files() {
        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("image.bin");
        let file = dir.path().join("notes.txt");
        std::fs::write(&image, b"\xff\xd8\xffrest").unwrap();
        std::fs::write(&file, "notes").unwrap();
        let attachments = load_attachments(&[image], std::slice::from_ref(&file)).unwrap();
        assert_eq!(attachments.len(), 2);
        assert!(attachments[1] == hl_core::Attachment::File(file.canonicalize().unwrap()));
    }
}
