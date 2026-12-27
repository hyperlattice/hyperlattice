//! Starts agent threads: for this machine's owner, and for people the owner lets in.

use crate::chat::{self, Agent};
use crate::protocol::{Beginning, Call, Freedom, Message, NewThread, ThreadRequest};
use crate::server::{Access, Shared, json};
use crate::{peers, share};
use hl_core::{MachineId, SessionId, Tool};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Duration;
use tokio::sync::oneshot;

const MAX_WAITING: usize = 20;
/// Finished ones stay this long at least, for whoever asks how it went.
const MAX_KEPT: usize = 200;
const LOOK_AGAIN: Duration = Duration::from_millis(400);
/// An agent writes its session log within this time, or something is wrong.
const LOG_TIME: Duration = Duration::from_secs(90);
/// Peers get the same answer for a worktree that does not exist.
const NOT_SHARED: &str = "this project isn't shared with you";
const FAILED: &str = "the agent could not start there. Its owner can see why";

#[derive(Default)]
pub struct Starts(Mutex<HashMap<String, Start>>);

struct Start {
    request: ThreadRequest,
    /// `None` when this machine's owner asked.
    from: Option<MachineId>,
    state: Beginning,
}

impl Starts {
    fn lock(&self) -> MutexGuard<'_, HashMap<String, Start>> {
        self.0.lock().unwrap_or_else(|error| error.into_inner())
    }

    fn waiting(&self) -> Vec<ThreadRequest> {
        let mut waiting: Vec<_> = self
            .lock()
            .values()
            .filter(|start| start.state == Beginning::Waiting)
            .map(|start| start.request.clone())
            .collect();
        waiting.sort_by_key(|request| request.at);
        waiting
    }

    fn set(&self, id: &str, state: Beginning) {
        if let Some(start) = self.lock().get_mut(id) {
            start.state = state;
        }
    }
}

/// The agents that can be started here.
pub fn agents() -> Vec<Tool> {
    static AGENTS: OnceLock<Vec<Tool>> = OnceLock::new();
    let installed = |name: &str| {
        let path = hl_engine::process::path_with_user_bins().unwrap_or_default();
        let endings: &[&str] = if cfg!(windows) {
            &["exe", "cmd"]
        } else {
            &[""]
        };
        std::env::split_paths(&path).any(|folder| {
            let file = |ending| folder.join(name).with_extension(ending);
            endings.iter().any(|ending| file(ending).is_file())
        })
    };
    let known = [(Tool::ClaudeCode, "claude"), (Tool::Codex, "codex")];
    let found = known.into_iter().filter(|(_, name)| installed(name));
    AGENTS
        .get_or_init(|| found.map(|(tool, _)| tool).collect())
        .clone()
}

pub(crate) async fn answer(
    shared: &Arc<Shared>,
    access: Access,
    call: Call,
) -> Result<Value, String> {
    if let Call::Begin {
        machine: Some(machine),
        ..
    }
    | Call::Begun {
        machine: Some(machine),
        ..
    } = call
        && machine != shared.machine
    {
        return match access {
            Access::Owner => peers::answer(shared, call).await,
            Access::Peer(_) => Err(NOT_SHARED.into()),
        };
    }
    let from = match access {
        Access::Owner => None,
        Access::Peer(peer) => Some(peer),
    };
    match (call, access) {
        (Call::Begin { thread, .. }, _) => {
            begin(shared, from, thread).await.map(|state| json(&state))
        }
        (Call::Begun { id, .. }, _) => {
            let starts = shared.starts.lock();
            let start = starts.get(&id).filter(|start| start.from == from);
            let start = start.ok_or("this request is gone. Start the thread again")?;
            Ok(json(&told(&start.state, from)))
        }
        (Call::Requests, Access::Owner) => Ok(json(&shared.starts.waiting())),
        (Call::AnswerRequest { id, approve }, Access::Owner) => {
            {
                let mut starts = shared.starts.lock();
                let start = starts
                    .get_mut(&id)
                    .filter(|start| start.state == Beginning::Waiting)
                    .ok_or("this request no longer waits")?;
                start.state = if approve {
                    Beginning::Starting
                } else {
                    Beginning::Declined
                };
            }
            shared.push(Message::Requests(shared.starts.waiting()));
            if approve {
                tokio::spawn(run(shared.clone(), id));
            }
            Ok(Value::Null)
        }
        _ => Err("only the owner of this machine can do that".into()),
    }
}

/// What the caller may know. Diagnostics can contain paths on this machine.
fn told(state: &Beginning, from: Option<MachineId>) -> Beginning {
    match state {
        Beginning::Failed { .. } if from.is_some() => Beginning::Failed {
            problem: FAILED.into(),
        },
        state => state.clone(),
    }
}

async fn begin(
    shared: &Arc<Shared>,
    from: Option<MachineId>,
    mut thread: NewThread,
) -> Result<Beginning, String> {
    thread.text = thread.text.trim().to_owned();
    if thread.text.is_empty() {
        return Err("write a message first".into());
    }
    if thread.text.len() > chat::MAX_MESSAGE {
        return Err("this message is too long".into());
    }
    let plain = |text: &str, extra: &str| {
        (1..=80).contains(&text.len())
            && text.starts_with(|c: char| c.is_ascii_alphanumeric())
            && text
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || extra.contains(c))
    };
    // These become arguments, so nothing in them may look like an option.
    if !plain(&thread.id, "-") || !thread.model.as_deref().is_none_or(|m| plain(m, "-._:/[]")) {
        return Err("this request is not valid".into());
    }
    if !agents().contains(&thread.agent) {
        return Err(format!("{} is not installed there", thread.agent));
    }
    let worktree = thread.worktree;
    let reader = shared.clone();
    let shown = chat::blocking(move || {
        let store = reader.reader()?;
        match from {
            Some(peer) => share::sees(&store, &reader, peer, worktree),
            None => Ok(store
                .worktree(worktree)
                .ok()
                .flatten()
                .and_then(|tree| tree.path)
                .is_some()),
        }
    });
    if !shown.await.unwrap_or(false) {
        return Err(NOT_SHARED.into());
    }

    let mut name = "You".to_owned();
    let mut state = Beginning::Starting;
    if let Some(peer) = from {
        let machine = peers::machines(shared)
            .into_iter()
            .find(|machine| machine.id == peer)
            .ok_or(NOT_SHARED)?;
        name = machine.owner.unwrap_or(machine.name);
        // A person elsewhere never gets the whole machine, whoever approves it.
        thread.freedom = thread.freedom.min(Freedom::Edit);
        thread.open = true;
        if !shared.settings().welcome.contains(&peer) {
            state = Beginning::Waiting;
        }
    }
    let id = thread.id.clone();
    {
        let mut starts = shared.starts.lock();
        // The answer to the first try may have been lost on the way.
        if let Some(start) = starts.get(&id) {
            return if start.from == from {
                Ok(told(&start.state, from))
            } else {
                Err("this request is not valid".into())
            };
        }
        let waiting = |start: &&Start| start.state == Beginning::Waiting;
        if starts.values().filter(waiting).count() >= MAX_WAITING {
            return Err("too many requests wait for the owner already".into());
        }
        if starts.len() >= MAX_KEPT {
            starts
                .retain(|_, start| matches!(start.state, Beginning::Waiting | Beginning::Starting));
        }
        let request = ThreadRequest {
            machine: from.unwrap_or(shared.machine),
            name,
            at: chrono::Utc::now(),
            thread,
        };
        starts.insert(
            id.clone(),
            Start {
                request,
                from,
                state: state.clone(),
            },
        );
    }
    if state == Beginning::Waiting {
        shared.push(Message::Requests(shared.starts.waiting()));
    } else {
        tokio::spawn(run(shared.clone(), id));
    }
    Ok(state)
}

/// Starts the agent and says so once its thread shows up.
async fn run(shared: Arc<Shared>, id: String) {
    let result = launch(&shared, &id).await;
    shared.starts.set(
        &id,
        match result {
            Ok(thread) => Beginning::Started { thread },
            Err(problem) => Beginning::Failed { problem },
        },
    );
    // The settings changed too, and clients read them again after this.
    shared.push(Message::Requests(shared.starts.waiting()));
}

async fn launch(shared: &Arc<Shared>, id: &str) -> Result<SessionId, String> {
    let (request, from) = {
        let starts = shared.starts.lock();
        let start = starts.get(id).ok_or("this request is gone")?;
        (start.request.clone(), start.from)
    };
    let ThreadRequest { name, thread, .. } = request;
    let reader = shared.clone();
    let cwd = chat::blocking(move || {
        reader
            .reader()?
            .worktree(thread.worktree)
            .map_err(|error| format!("event log: {error}"))?
            .and_then(|tree| tree.path)
            .ok_or_else(|| "this project's folder is gone".into())
    })
    .await?;
    let text = if from.is_some() {
        format!(
            "{}\n\n---\nStarted by {name} through Hyperlattice, with the permission of this \
             machine's owner.",
            thread.text
        )
    } else {
        thread.text
    };

    let (session, mut native) = oneshot::channel();
    let mut args: Vec<String> = Vec::new();
    let (program, session) = match thread.agent {
        Tool::ClaudeCode => {
            let native = uuid::Uuid::new_v4().to_string();
            args.extend(["-p".into(), "--session-id".into(), native.clone()]);
            let _ = session.send(native);
            ("claude", None)
        }
        Tool::Codex => {
            args.extend(["exec".into(), "--json".into()]);
            ("codex", Some(session))
        }
        other => return Err(format!("Hyperlattice can't start {other} yet")),
    };
    args.extend(flags(thread.agent, thread.freedom).map(String::from));
    if let Some(model) = thread.model {
        args.extend(["--model".into(), model]);
    }
    if thread.agent == Tool::Codex {
        args.push("-".into());
    }
    let mut agent = tokio::spawn(chat::run(Agent {
        program: program.into(),
        args,
        home: None,
        cwd: Some(cwd),
        text,
        session,
    }));

    let found = async {
        let native = (&mut native).await.map_err(|_| String::new())?;
        let mut latest = shared.latest.clone();
        loop {
            // Mark before looking so that a commit during the query wakes us too.
            latest.borrow_and_update();
            let reader = shared.clone();
            let id = native.clone();
            let session = chat::blocking(move || {
                let matches = reader
                    .reader()?
                    .thread_candidates(&id)
                    .map_err(|error| format!("event log: {error}"))?;
                Ok(matches.into_iter().find(|thread| thread.native_id == id))
            })
            .await?;
            if let Some(thread) = session {
                return Ok::<_, String>(thread.id);
            }
            // A new session publishes a thread event. Keep the old fallback if a busy
            // daemon has committed it but has not published the cursor yet.
            if let Ok(Err(_)) = tokio::time::timeout(LOOK_AGAIN, latest.changed()).await {
                return Err("the daemon stopped".into());
            }
        }
    };
    tokio::pin!(found);
    let late = tokio::time::sleep(LOG_TIME);
    tokio::pin!(late);
    let mut ended = false;
    let session = loop {
        tokio::select! {
            session = &mut found => {
                match session {
                    Ok(session) => break session,
                    // Codex ended without naming its session. How it ended says why.
                    Err(problem) if problem.is_empty() && !ended => {
                        let outcome = (&mut agent).await.map_err(|error| error.to_string());
                        outcome??;
                        return Err(format!("{program} did not start a session"));
                    }
                    Err(problem) => return Err(problem),
                }
            }
            outcome = &mut agent, if !ended => {
                outcome.map_err(|error| error.to_string())??;
                ended = true;
            }
            () = &mut late => return Err(format!("{program} did not write a session log")),
        }
    };

    shared.change_settings(|settings| {
        settings.freedoms.insert(session, thread.freedom);
        if thread.open {
            settings.open_chats.insert(session);
        }
    })?;
    if !ended {
        chat::busy(shared, session, agent);
    }
    Ok(session)
}

/// What the agent may do without anyone there to ask.
pub fn flags(agent: Tool, freedom: Freedom) -> impl Iterator<Item = &'static str> {
    let flags: &[&str] = match (agent, freedom) {
        (Tool::ClaudeCode, Freedom::Read) => &["--permission-mode", "dontAsk"],
        (Tool::ClaudeCode, Freedom::Edit) => &["--permission-mode", "acceptEdits"],
        (Tool::ClaudeCode, Freedom::Full) => &["--dangerously-skip-permissions"],
        (Tool::Codex, Freedom::Read) => &["--sandbox", "read-only"],
        (Tool::Codex, Freedom::Edit) => &["--sandbox", "workspace-write"],
        (Tool::Codex, Freedom::Full) => &["--dangerously-bypass-approvals-and-sandbox"],
        _ => &[],
    };
    flags.iter().copied()
}
