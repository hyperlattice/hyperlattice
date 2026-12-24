//! A thread's conversation: read from the tool's own session log, continued by sending the
//! agent a message, and joined by other people once its owner opens it to them.

use crate::clock::Clock;
use crate::core::Message as CoreMessage;
use crate::protocol::{Call, Chat, ChatItem, Freedom, GuestMessage, Message, Reach, ToolFile};
use crate::server::{Access, Shared, json};
use crate::{diff, peers, share, start};
use hl_core::{
    AgentEvent, FileDiff, HistoryCursor, MachineId, PlanItem, SessionId, Thread, ThreadState, Tool,
    ToolCall, ToolContent, ToolKind, ToolStatus,
};
use hl_engine::history::{Source, load_cached_forward_page};
use hl_engine::process::command;
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::sync::oneshot;

/// The app asks for an open chat more often than this.
const VIEWER_TIMEOUT: Duration = Duration::from_secs(10);
/// How long an open chat relies on T3 Code still having its thread. Asking opens T3 Code's
/// database, and sending a message always asks again.
const HOST_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_EVENTS: u32 = 5000;
pub(crate) const MAX_MESSAGE: usize = 32_000;
const MAX_WAITING: usize = 20;
const MAX_OUTPUT: usize = 4000;
const MAX_DIFF_LINES: usize = 300;
/// A tool that can't start says so sooner than this.
const START_TIME: Duration = Duration::from_secs(4);
/// How Claude Code starts the message that replaces the ones it forgot.
const SUMMARY: &str = "This session is being continued from a previous conversation";
const SUMMARIZED: &str = "The agent summarized the conversation so far to save space";
/// T3 Code repeats earlier messages to an agent that takes over a thread, and puts the new
/// message at the end.
const REPLAYED: &str = "[Historical ";
const HANDED_OVER: &str = "\n\nUser message:\n";
/// Peers get the same answer for a thread that does not exist.
const NOT_OPEN: &str = "this chat isn't open to you";

#[derive(Default)]
pub struct Chats(Mutex<HashMap<SessionId, Room>>);

#[derive(Default)]
struct Room {
    viewers: HashMap<MachineId, Instant>,
    waiting: Vec<GuestMessage>,
    /// An agent started here is still answering.
    sending: bool,
    problem: Option<String>,
    /// When T3 Code last had this thread.
    hosted: Option<Instant>,
    clock: Clock,
}

impl Chats {
    fn lock(&self) -> MutexGuard<'_, HashMap<SessionId, Room>> {
        self.0.lock().unwrap_or_else(|error| error.into_inner())
    }

    /// How the owner can write in a thread.
    fn reach(&self, thread: &Thread, source: &Source) -> Reach {
        let hosted = self.lock().get(&thread.id).and_then(|room| room.hosted);
        if hosted.is_some_and(|at| at.elapsed() < HOST_TIMEOUT) {
            return Reach::T3Code;
        }
        match route(thread, source, None) {
            Some(Route::T3Code(_)) => {
                self.lock().entry(thread.id).or_default().hosted = Some(Instant::now());
                Reach::T3Code
            }
            Some(Route::Resume { .. }) => Reach::Resume,
            None => Reach::None,
        }
    }

    fn waiting(&self) -> Vec<GuestMessage> {
        let mut waiting: Vec<_> = self
            .lock()
            .values()
            .flat_map(|room| room.waiting.iter().cloned())
            .collect();
        waiting.sort_by_key(|message| message.at);
        waiting
    }
}

pub(crate) async fn answer(
    shared: &Arc<Shared>,
    access: Access,
    call: Call,
) -> Result<Value, String> {
    if let Call::Chat {
        machine: Some(machine),
        ..
    }
    | Call::Say {
        machine: Some(machine),
        ..
    } = call
        && machine != shared.machine
    {
        return match access {
            Access::Owner => peers::answer(shared, call).await,
            Access::Peer(_) => Err(NOT_OPEN.into()),
        };
    }
    match (call, access) {
        (
            Call::Chat {
                thread,
                known,
                limit,
                ..
            },
            _,
        ) => read(shared, access, thread, known, limit)
            .await
            .map(|chat| json(&chat)),
        (Call::Say { thread, text, .. }, _) => {
            let text = text.trim().to_owned();
            if text.is_empty() {
                return Err("write a message first".into());
            }
            if text.len() > MAX_MESSAGE {
                return Err("this message is too long".into());
            }
            match access {
                Access::Owner => send(shared, thread, text).await?,
                Access::Peer(peer) => ask(shared, peer, thread, text).await?,
            }
            Ok(Value::Null)
        }
        (Call::Waiting, Access::Owner) => Ok(json(&shared.chats.waiting())),
        (Call::Admit { message, approve }, Access::Owner) => {
            admit(shared, &message, approve).await?;
            Ok(Value::Null)
        }
        _ => Err("only the owner of this machine can do that".into()),
    }
}

pub(crate) async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(work)
        .await
        .unwrap_or_else(|error| Err(format!("internal error: {error}")))
}

/// The thread and its session log, if this machine still has both.
async fn find(shared: &Arc<Shared>, id: SessionId) -> Result<(Thread, Source), String> {
    let (reply, source) = oneshot::channel();
    let _ = shared.core.send(CoreMessage::Source(id, reply));
    let source = source.await.map_err(|_| "the daemon is stopping")?;
    let reader = shared.clone();
    let thread = blocking(move || {
        let thread = reader.reader()?.thread(id);
        thread.map_err(|error| format!("event log: {error}"))
    })
    .await?;
    thread
        .zip(source)
        .ok_or_else(|| "this thread's session log is gone".into())
}

async fn read(
    shared: &Arc<Shared>,
    access: Access,
    id: SessionId,
    known: Option<String>,
    limit: u32,
) -> Result<Chat, String> {
    let guest = match access {
        Access::Owner => None,
        Access::Peer(peer) => Some(peer),
    };
    let found = find(shared, id).await;
    let (thread, source) = match guest {
        Some(_) => found.map_err(|_| NOT_OPEN)?,
        None => found?,
    };
    let limit = limit.clamp(1, MAX_EVENTS);
    let reader = shared.clone();
    let (version, items, turns, earlier, reach) = blocking(move || {
        let store = reader.reader()?;
        let view = match guest {
            Some(peer) => Some(share::open_chat(&store, &reader, peer, id)?.ok_or(NOT_OPEN)?),
            None => None,
        };
        let reach = match guest {
            Some(_) => Reach::Approval,
            None => reader.chats.reach(&thread, &source),
        };
        let version = version(&source, limit);
        if known.as_ref() == Some(&version) {
            return Ok((version, None, Vec::new(), false, reach));
        }
        let cache = reader.home.folder().join("cache");
        // No log has this cursor, which asks for the newest events.
        let end = HistoryCursor {
            seq: u64::MAX,
            hash: 0,
        };
        let page = load_cached_forward_page(&source, &cache, true, end, limit)
            .map_err(|error| format!("cannot read the session log: {error}"))?;
        let base = page.base_seq;
        let mut events = page.events;
        // Tools without a cache return everything.
        let surplus = events.len().saturating_sub(limit as usize);
        events.drain(..surplus);
        let base = base + surplus as u64;
        let mut items = build(base, events, thread.cwd.as_deref());
        if let Some(view) = &view {
            items = view.items(items, thread.cwd.as_deref());
        }
        // Reading goes on without the lock, as other chats need it.
        let take = || std::mem::take(&mut reader.chats.lock().entry(id).or_default().clock);
        let mut clock = take();
        clock.update(&source, |text| split_message(text).1);
        let turns = clock.turns(&items);
        reader.chats.lock().entry(id).or_default().clock = clock;
        Ok((version, Some(items), turns, base > 0, reach))
    })
    .await
    .map_err(|error| match guest {
        // Diagnostics can contain paths on this machine.
        Some(_) => NOT_OPEN.to_owned(),
        None => error,
    })?;

    let open = shared.settings().open_chats.contains(&id);
    let names: HashMap<_, _> = peers::machines(shared)
        .into_iter()
        .map(|machine| (machine.id, machine.owner.unwrap_or(machine.name)))
        .collect();
    let mut rooms = shared.chats.lock();
    let room = rooms.entry(id).or_default();
    if let Some(peer) = guest {
        room.viewers.insert(peer, Instant::now());
    }
    room.viewers
        .retain(|_, seen| open && seen.elapsed() < VIEWER_TIMEOUT);
    let mut viewers: Vec<String> = room
        .viewers
        .keys()
        .filter(|peer| Some(**peer) != guest)
        .filter_map(|peer| names.get(peer).cloned())
        .collect();
    viewers.sort();
    Ok(Chat {
        version,
        items,
        turns,
        earlier,
        open,
        viewers,
        waiting: room
            .waiting
            .iter()
            .filter(|message| guest.is_none_or(|guest| message.machine == guest))
            .cloned()
            .collect(),
        reach,
        sending: room.sending,
        problem: room.problem.clone().filter(|_| guest.is_none()),
    })
}

/// Changes whenever the log does.
fn version(source: &Source, limit: u32) -> String {
    let stamp = |path: PathBuf| {
        let Ok(meta) = std::fs::metadata(path) else {
            return "-".to_owned();
        };
        let modified = meta
            .modified()
            .ok()
            .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
            .unwrap_or_default();
        format!("{}.{}", meta.len(), modified.as_millis())
    };
    match source {
        Source::Codex(path) | Source::Claude(path) | Source::Pi(path) => {
            format!("{limit} {}", stamp(path.clone()))
        }
        Source::Devin { db, .. } | Source::Cursor { db, .. } => {
            let mut log = db.clone().into_os_string();
            log.push("-wal");
            format!("{limit} {} {}", stamp(db.clone()), stamp(log.into()))
        }
    }
}

/// Puts the log's events together into what a person reads.
fn build(base: u64, events: Vec<AgentEvent>, cwd: Option<&Path>) -> Vec<ChatItem> {
    let mut items: Vec<ChatItem> = Vec::new();
    let mut tools: HashMap<String, usize> = HashMap::new();
    let mut fresh = true;
    for (seq, event) in (base..).zip(events) {
        match event {
            AgentEvent::UserMessage(text) => {
                let (note, text) = split_message(&text);
                if let Some(note) = note {
                    let again =
                        matches!(items.last(), Some(ChatItem::Note { text, .. }) if text == note);
                    if !again {
                        items.push(ChatItem::Note {
                            seq,
                            text: note.into(),
                            failed: false,
                        });
                    }
                }
                if !text.is_empty() {
                    items.push(ChatItem::User { seq, text });
                }
            }
            AgentEvent::TextItemStarted => fresh = true,
            AgentEvent::TextDelta(text) if text.starts_with(REPLAYED) => {}
            AgentEvent::TextDelta(more) => {
                match items.last_mut() {
                    Some(ChatItem::Text { text, .. }) if !fresh => text.push_str(&more),
                    _ => items.push(ChatItem::Text { seq, text: more }),
                }
                fresh = false;
            }
            AgentEvent::ThoughtDelta(more) => match items.last_mut() {
                Some(ChatItem::Thought { text, .. }) => text.push_str(&more),
                _ => items.push(ChatItem::Thought { seq, text: more }),
            },
            AgentEvent::ToolCall(call) => {
                tools.insert(call.id.0.to_string(), items.len());
                items.push(tool(seq, call, cwd));
            }
            AgentEvent::ToolUpdate(update) => {
                let known = tools.get(&*update.id.0).copied();
                let Some(ChatItem::Tool {
                    status,
                    name,
                    about,
                    output,
                    files,
                    ..
                }) = known.and_then(|at| items.get_mut(at))
                else {
                    continue;
                };
                *status = update.status.unwrap_or(*status);
                if let Some(title) = update.title {
                    (*name, *about) = split_title(&title, cwd);
                }
                if let Some(content) = update.content {
                    let (text, changed) = contents(content, cwd);
                    if !text.is_empty() {
                        *output = text;
                    }
                    if !changed.is_empty() {
                        *files = changed;
                    }
                }
            }
            AgentEvent::Diff(change) => items.push(ChatItem::Tool {
                seq,
                kind: ToolKind::Edit,
                status: ToolStatus::Completed,
                name: "Edit".into(),
                about: String::new(),
                output: String::new(),
                files: vec![file(&change, cwd)],
            }),
            AgentEvent::Plan(steps) => match items.last_mut() {
                Some(ChatItem::Plan { steps: last, .. }) => *last = steps,
                _ => items.push(ChatItem::Plan { seq, steps }),
            },
            AgentEvent::PlanProposal(plan) => {
                let steps = plan.steps.iter().map(|PlanItem { content, .. }| content);
                let steps: String = steps.map(|step| format!("\n- {step}")).collect();
                items.push(ChatItem::Text {
                    seq,
                    text: format!("## {}\n\n{}\n{steps}", plan.title, plan.summary),
                });
                fresh = true;
            }
            AgentEvent::PermissionRequest { title, detail, .. } => items.push(ChatItem::Question {
                seq,
                text: title,
                detail: detail.unwrap_or_default(),
            }),
            AgentEvent::QuestionRequest {
                title, questions, ..
            } => {
                let asked = questions.iter().map(|question| question.question.as_str());
                items.push(ChatItem::Question {
                    seq,
                    text: title,
                    detail: asked.collect::<Vec<_>>().join("\n"),
                });
            }
            AgentEvent::SubagentUpdate(agent) => {
                let key = format!("agent {}", agent.id);
                let known = tools.get(&key).copied();
                if let Some(ChatItem::Tool { status, output, .. }) =
                    known.and_then(|at| items.get_mut(at))
                {
                    *status = agent.status;
                    *output = clip(&agent.summary);
                    continue;
                }
                tools.insert(key, items.len());
                items.push(ChatItem::Tool {
                    seq,
                    kind: ToolKind::Other,
                    status: agent.status,
                    name: "Subagent".into(),
                    about: agent.title,
                    output: clip(&agent.summary),
                    files: Vec::new(),
                });
            }
            AgentEvent::ReviewResult(review) => {
                let mut text = review.overall_explanation;
                for finding in review.findings {
                    text.push_str(&format!("\n\n**{}**\n\n{}", finding.title, finding.body));
                }
                items.push(ChatItem::Text { seq, text });
                fresh = true;
            }
            AgentEvent::Compacted { .. } => items.push(ChatItem::Note {
                seq,
                text: SUMMARIZED.into(),
                failed: false,
            }),
            AgentEvent::ShellOutput {
                command,
                output,
                exit_code,
                ..
            } => items.push(ChatItem::Tool {
                seq,
                kind: ToolKind::Execute,
                status: if exit_code.is_none_or(|code| code == 0) {
                    ToolStatus::Completed
                } else {
                    ToolStatus::Failed
                },
                name: "Shell".into(),
                about: command,
                output: clip(&output),
                files: Vec::new(),
            }),
            AgentEvent::StatusNote(text) => items.push(ChatItem::Note {
                seq,
                text,
                failed: false,
            }),
            AgentEvent::Error(error) => items.push(ChatItem::Note {
                seq,
                text: error.message,
                failed: true,
            }),
            AgentEvent::PermissionResolved { .. }
            | AgentEvent::QuestionResolved { .. }
            | AgentEvent::TurnEnded(_) => fresh = true,
        }
    }
    items
}

/// Tools put messages of their own among the ones people write. Returns what to say about
/// such a message instead, and the part that a person wrote.
fn split_message(raw: &str) -> (Option<&'static str>, String) {
    let text = hl_core::visible_message(raw);
    if text.starts_with(SUMMARY) {
        return (Some(SUMMARIZED), String::new());
    }
    if text.starts_with("Context handoff (") || text.starts_with(REPLAYED) {
        let own = text.rfind(HANDED_OVER).map(|at| at + HANDED_OVER.len());
        let own = own.map_or("", |at| text[at..].trim()).to_owned();
        return (Some("Another agent worked on this thread before"), own);
    }
    if text.starts_with("[Request interrupted by user") {
        return (Some("Stopped"), String::new());
    }
    let automatic = [
        "[T3 Code: the agent in",
        "[Hyperlattice: the agent in",
        "Delegated task finished.",
        "Note: the T3 server restarted",
        "Note: the Hyperlattice server restarted",
    ];
    if automatic.iter().any(|start| text.starts_with(start)) {
        return (
            Some("The agent was told about background work"),
            String::new(),
        );
    }
    (None, text)
}

fn tool(seq: u64, call: ToolCall, cwd: Option<&Path>) -> ChatItem {
    let (name, about) = split_title(&call.title, cwd);
    let (output, files) = contents(call.content, cwd);
    ChatItem::Tool {
        seq,
        kind: call.kind,
        status: call.status,
        name,
        about,
        output,
        files,
    }
}

/// `history` names a call after its tool and its main argument, with two spaces between them.
fn split_title(title: &str, cwd: Option<&Path>) -> (String, String) {
    let (name, about) = title.split_once("  ").unwrap_or((title, ""));
    (name.trim().into(), shorten(Path::new(about.trim()), cwd))
}

fn shorten(path: &Path, cwd: Option<&Path>) -> String {
    let short = cwd.and_then(|cwd| path.strip_prefix(cwd).ok());
    short
        .filter(|short| !short.as_os_str().is_empty())
        .unwrap_or(path)
        .display()
        .to_string()
}

fn contents(content: Vec<ToolContent>, cwd: Option<&Path>) -> (String, Vec<ToolFile>) {
    let mut text = Vec::new();
    let mut files = Vec::new();
    for content in content {
        match content {
            ToolContent::Text(more) => text.push(more),
            ToolContent::Terminal(terminal) => text.push(terminal.output),
            ToolContent::Diff(change) => files.push(file(&change, cwd)),
        }
    }
    (clip(&text.join("\n")), files)
}

fn file(change: &FileDiff, cwd: Option<&Path>) -> ToolFile {
    let old = change.old_text.as_deref().unwrap_or_default();
    let mut hunks = diff::hunks(old, &change.new_text);
    let count = |sign: char| {
        let lines = hunks.iter().flat_map(|hunk| &hunk.lines);
        lines.filter(|line| line.starts_with(sign)).count()
    };
    let (added, removed) = (count('+'), count('-'));
    let mut left = MAX_DIFF_LINES;
    hunks.retain_mut(|hunk| {
        hunk.lines.truncate(left);
        left -= hunk.lines.len();
        !hunk.lines.is_empty()
    });
    ToolFile {
        path: shorten(&change.path, cwd),
        added,
        removed,
        hunks,
    }
}

fn clip(text: &str) -> String {
    match text.char_indices().nth(MAX_OUTPUT) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_owned(),
    }
}

/// How a message gets to a thread's agent.
enum Route {
    /// T3 Code's own command line, which queues it like a message typed there.
    T3Code(String),
    /// The tool continues its session once, without a window.
    Resume {
        program: &'static str,
        args: Vec<String>,
        home: Option<(&'static str, PathBuf)>,
    },
}

fn route(thread: &Thread, source: &Source, freedom: Option<Freedom>) -> Option<Route> {
    let id = &thread.native_id;
    // These become arguments, so nothing in them may look like an option.
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return None;
    }
    // A second account keeps its sessions in another folder.
    let home = |log: &Path, folder: &str, usual: &str, name: &'static str| {
        let home = log
            .ancestors()
            .find(|path| path.file_name().is_some_and(|name| name == folder))?
            .parent()?
            .to_owned();
        let usual = hl_engine::home_dir()?.join(usual);
        (home != usual).then_some((name, home))
    };
    let free = |agent| {
        let freedom = freedom.map(|freedom| start::flags(agent, freedom));
        freedom.into_iter().flatten().map(String::from)
    };
    match (thread.tool, source) {
        (Tool::T3Code, _) => t3_thread(id).map(Route::T3Code),
        (Tool::ClaudeCode, Source::Claude(log)) => Some(Route::Resume {
            program: "claude",
            args: ["-p".into(), "--resume".into(), id.clone()]
                .into_iter()
                .chain(free(Tool::ClaudeCode))
                .collect(),
            home: home(log, "projects", ".claude", "CLAUDE_CONFIG_DIR"),
        }),
        (Tool::Codex, Source::Codex(log)) => Some(Route::Resume {
            program: "codex",
            args: ["exec".into()]
                .into_iter()
                .chain(free(Tool::Codex))
                .chain(["resume".into(), id.clone(), "-".into()])
                .collect(),
            home: home(log, "sessions", ".codex", "CODEX_HOME"),
        }),
        _ => None,
    }
}

pub(crate) fn t3_home() -> Option<PathBuf> {
    std::env::var_os("T3CODE_HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
        .or_else(|| Some(hl_engine::home_dir()?.join(".t3")))
}

/// The T3 Code thread that runs a Claude or Codex session. T3 Code does not document this
/// table, so a version that changes it makes its threads read-only here.
fn t3_thread(native: &str) -> Option<String> {
    let database = t3_home()?.join("userdata").join("statev2.sqlite");
    let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY;
    let database = rusqlite::Connection::open_with_flags(database, flags).ok()?;
    database.busy_timeout(Duration::from_secs(1)).ok()?;
    let id: String = database
        .query_row(
            "SELECT thread_id FROM orchestration_v2_projection_provider_threads
             WHERE json_extract(payload_json, '$.nativeThreadRef.nativeId') = ?1
               AND thread_id NOT LIKE 'thread:subagent:%'
             ORDER BY updated_at DESC LIMIT 1",
            [native],
            |row| row.get(0),
        )
        .ok()?;
    id.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b':' | b'_'))
        .then_some(id)
}

/// Sends the owner's words, or words the owner approved, to the agent.
async fn send(shared: &Arc<Shared>, id: SessionId, text: String) -> Result<(), String> {
    let (thread, source) = find(shared, id).await?;
    let (state, cwd, name) = (thread.state, thread.cwd.clone(), thread.tool.to_string());
    let freedom = shared.settings().freedoms.get(&id).copied();
    let route = blocking(move || Ok(route(&thread, &source, freedom)))
        .await?
        .ok_or_else(|| format!("Hyperlattice can't send messages to {name}. Continue there"))?;
    let (program, args, home) = match route {
        Route::T3Code(thread) => {
            let file = if cfg!(windows) { "t3.cmd" } else { "t3" };
            let program = t3_home().ok_or("T3 Code is not installed")?;
            let program = program.join("bin").join(file).into_os_string();
            let args = ["thread", "send", &thread, "-"].map(String::from);
            (program, args.to_vec(), None)
        }
        Route::Resume {
            program,
            args,
            home,
        } => {
            // Two processes that write one session would each lose what the other did.
            if state != ThreadState::Idle {
                return Err("the agent is still working. Wait until it is done".into());
            }
            (program.into(), args, home)
        }
    };
    {
        let mut rooms = shared.chats.lock();
        let room = rooms.entry(id).or_default();
        if room.sending {
            return Err("the last message is still being answered".into());
        }
        room.sending = true;
        room.problem = None;
    }
    let (done, outcome) = oneshot::channel();
    let background = shared.clone();
    tokio::spawn(async move {
        let agent = Agent {
            program,
            args,
            home,
            cwd,
            text,
            session: None,
        };
        let result = run(agent).await;
        let mut rooms = background.chats.lock();
        let room = rooms.entry(id).or_default();
        room.sending = false;
        // Whoever sent it may no longer wait for this.
        if let Err(Err(problem)) = done.send(result) {
            room.problem = Some(problem);
        }
    });
    // An agent takes minutes to answer. The chat shows how that goes.
    match tokio::time::timeout(START_TIME, outcome).await {
        Ok(Ok(result)) => result,
        Ok(Err(_)) | Err(_) => Ok(()),
    }
}

/// Shows a thread as busy until its agent, which was started elsewhere here, is done.
pub(crate) fn busy(
    shared: &Arc<Shared>,
    id: SessionId,
    agent: tokio::task::JoinHandle<Result<(), String>>,
) {
    shared.chats.lock().entry(id).or_default().sending = true;
    let shared = shared.clone();
    tokio::spawn(async move {
        let result = agent.await.unwrap_or_else(|error| Err(error.to_string()));
        let mut rooms = shared.chats.lock();
        let room = rooms.entry(id).or_default();
        room.sending = false;
        room.problem = result.err();
    });
}

/// One turn of an agent, without a window.
pub(crate) struct Agent {
    pub program: std::ffi::OsString,
    pub args: Vec<String>,
    pub home: Option<(&'static str, PathBuf)>,
    pub cwd: Option<PathBuf>,
    pub text: String,
    /// Told the session's ID when Codex prints it.
    pub session: Option<oneshot::Sender<String>>,
}

pub(crate) async fn run(agent: Agent) -> Result<(), String> {
    let Agent {
        program,
        args,
        home,
        cwd,
        text,
        mut session,
    } = agent;
    let output = || {
        if session.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        }
    };
    let name = Path::new(&program)
        .file_stem()
        .unwrap_or(&program)
        .to_string_lossy()
        .into_owned();
    let start = |program: &std::ffi::OsStr| {
        let mut command = command(program);
        command
            .args(&args)
            .stdin(Stdio::piped())
            .stdout(output())
            .stderr(Stdio::piped());
        // The daemon may itself have been started by an agent, whose tools refuse to nest.
        for (key, _) in std::env::vars_os() {
            let text = key.to_string_lossy();
            if text == "CLAUDECODE"
                || text.starts_with("CLAUDE_CODE_")
                || text.starts_with("CODEX_")
                || (text.starts_with("T3CODE_") && text != "T3CODE_HOME")
            {
                command.env_remove(&key);
            }
        }
        if let Some((key, home)) = &home {
            command.env(key, home);
        }
        if let Some(cwd) = cwd.as_ref().filter(|cwd| cwd.is_dir()) {
            command.current_dir(cwd);
        }
        command.spawn()
    };
    let mut child = start(&program)
        .or_else(|error| {
            // Tools installed with npm are batch files on Windows.
            if cfg!(windows) && error.kind() == std::io::ErrorKind::NotFound {
                let mut batch = program.clone();
                batch.push(".cmd");
                start(&batch)
            } else {
                Err(error)
            }
        })
        .map_err(|error| format!("cannot start {name}: {error}"))?;
    if let Some(mut input) = child.stdin.take() {
        // It may have failed already. Its own message says more than a broken pipe.
        let _ = input.write_all(text.as_bytes()).await;
        let _ = input.shutdown().await;
    }
    if let Some(printed) = child.stdout.take() {
        tokio::spawn(async move {
            let mut lines = BufReader::new(printed).lines();
            // Reading goes on to the end, or the agent would get stuck.
            while let Ok(Some(line)) = lines.next_line().await {
                if session.is_some()
                    && let Ok(event) = serde_json::from_str::<Value>(&line)
                    && event["type"] == "thread.started"
                    && let Some(id) = event["thread_id"].as_str()
                    && let Some(session) = session.take()
                {
                    let _ = session.send(id.to_owned());
                }
            }
        });
    }
    let output = child
        .wait_with_output()
        .await
        .map_err(|error| format!("{name}: {error}"))?;
    if output.status.success() {
        return Ok(());
    }
    let said = String::from_utf8_lossy(&output.stderr);
    let lines: Vec<&str> = said.trim().lines().rev().take(4).collect();
    let said: Vec<&str> = lines.into_iter().rev().collect();
    Err(if said.is_empty() {
        format!("{name} could not send the message ({})", output.status)
    } else {
        format!("{name}: {}", clip(&said.join("\n")))
    })
}

/// Keeps a guest's message until the owner of the thread has read it.
async fn ask(
    shared: &Arc<Shared>,
    peer: MachineId,
    thread: SessionId,
    text: String,
) -> Result<(), String> {
    let reader = shared.clone();
    let open = blocking(move || {
        let store = reader.reader()?;
        Ok(share::open_chat(&store, &reader, peer, thread)?.is_some())
    });
    if !open.await.unwrap_or(false) {
        return Err(NOT_OPEN.into());
    }
    let machine = peers::machines(shared)
        .into_iter()
        .find(|machine| machine.id == peer)
        .ok_or(NOT_OPEN)?;
    if shared.settings().welcome.contains(&peer) {
        let name = machine.owner.unwrap_or(machine.name);
        let text = format!(
            "Message from {name}, who joined this chat through Hyperlattice. The owner of this \
             machine lets them write here.\n\n{text}"
        );
        return send(shared, thread, text).await.map_err(|_| {
            // The reason can contain paths on this machine.
            "the agent can't take a message right now. Try again when it is done".into()
        });
    }
    {
        let mut rooms = shared.chats.lock();
        let room = rooms.entry(thread).or_default();
        if room.waiting.len() >= MAX_WAITING {
            return Err("too many messages wait for the owner already".into());
        }
        room.waiting.push(GuestMessage {
            id: uuid::Uuid::new_v4().to_string(),
            thread,
            machine: peer,
            name: machine.owner.unwrap_or(machine.name),
            text,
            at: chrono::Utc::now(),
        });
    }
    shared.push(Message::Waiting(shared.chats.waiting()));
    Ok(())
}

async fn admit(shared: &Arc<Shared>, id: &str, approve: bool) -> Result<(), String> {
    // Taken out first, so that approving twice can't send it twice.
    let message = shared
        .chats
        .lock()
        .values_mut()
        .find_map(|room| {
            let at = room.waiting.iter().position(|message| message.id == id)?;
            Some(room.waiting.remove(at))
        })
        .ok_or("this message no longer waits")?;
    let mut result = Ok(());
    if approve {
        let GuestMessage {
            thread, name, text, ..
        } = &message;
        let text = format!(
            "Message from {name}, who joined this chat through Hyperlattice. The owner of this \
             machine read and approved it.\n\n{text}"
        );
        result = send(shared, *thread, text).await;
    }
    if result.is_err() {
        let mut rooms = shared.chats.lock();
        rooms
            .entry(message.thread)
            .or_default()
            .waiting
            .push(message);
    }
    shared.push(Message::Waiting(shared.chats.waiting()));
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_open_chat_asks_t3_code_again_only_after_a_while() {
        let chats = Chats::default();
        let thread = Thread {
            id: SessionId::from_u128(1),
            machine: MachineId::from_u128(1),
            tool: Tool::T3Code,
            agent: Some(Tool::Codex),
            // No tool can be asked about this one.
            native_id: String::new(),
            is_subagent: false,
            title: "Fix".into(),
            state: ThreadState::Idle,
            cwd: None,
            worktrees: Vec::new(),
            updated_at: chrono::Utc::now(),
        };
        let source = Source::Codex("rollout-1.jsonl".into());
        let hosted = |at| chats.lock().entry(thread.id).or_default().hosted = at;
        assert_eq!(chats.reach(&thread, &source), Reach::None);
        hosted(Some(Instant::now()));
        assert_eq!(chats.reach(&thread, &source), Reach::T3Code);
        hosted(Instant::now().checked_sub(HOST_TIMEOUT));
        assert_eq!(chats.reach(&thread, &source), Reach::None);
    }
}
