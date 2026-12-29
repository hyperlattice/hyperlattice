//! Runs the daemon: one process per data folder, answering clients on the loopback interface.

use crate::apps::Apps;
use crate::chat::{self, Chats};
use crate::core::{self, Message as CoreMessage, Options};
use crate::hub::{self, Hub};
use crate::links::{self, Links, pictures, talk};
use crate::log::{self, note};
use crate::loops::{self, Loops};
use crate::peers::{self, Peers};
use crate::policy::BUILT_IN;
use crate::protocol::{
    Call, ChangeQuery, Cursor, Endpoint, Greeting, Message, Request, Status, Subscribed, VERSION,
};
use crate::settings::Settings;
use crate::start::{self, Starts};
use crate::store::Store;
use crate::wire::Wire;
use crate::workspace::Workspace;
use crate::{fork, panes, query, share};
use hl_core::{Event, EventBody, LoopOp, Machine, MachineId};
use hl_engine::history::Stores;
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use std::ffi::OsString;
use std::fs::{File, TryLockError};
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{broadcast, oneshot, watch};
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;

const HELLO_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_REQUEST_BYTES: usize = 1024 * 1024;
const EVENT_BATCH: usize = 200;
/// Slows down whoever guesses tokens or codes.
const REFUSAL_DELAY: Duration = Duration::from_secs(1);
/// Peers ask for `Status` more often than this. One that does not has lost its network.
const PEER_SILENCE: Duration = Duration::from_secs(120);
/// Pushed messages a slow client may fall behind.
const PUSHES: usize = 1024;

/// Where one daemon keeps its files.
#[derive(Clone, Debug)]
pub struct Home {
    pub config: PathBuf,
    pub data: PathBuf,
}

impl Home {
    pub fn folder(&self) -> PathBuf {
        self.data.join("daemon")
    }

    pub fn endpoint(&self) -> PathBuf {
        self.folder().join("endpoint.json")
    }

    /// The running daemon's address. A crash can leave an old one behind.
    pub fn read_endpoint(&self) -> Option<Endpoint> {
        serde_json::from_slice(&std::fs::read(self.endpoint()).ok()?).ok()
    }

    pub fn log(&self) -> PathBuf {
        self.folder().join("daemon.log")
    }

    fn database(&self) -> PathBuf {
        self.folder().join("events.db")
    }

    /// Held for as long as the daemon runs. The operating system releases it after a crash.
    pub fn lock(&self) -> std::io::Result<Option<File>> {
        let file = File::options()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(self.folder().join("lock"))?;
        match file.try_lock() {
            Ok(()) => Ok(Some(file)),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(error)) => Err(error),
        }
    }
}

/// What every part of the daemon can reach.
pub(crate) struct Shared {
    pub home: Home,
    pub machine: MachineId,
    token: String,
    settings: Mutex<Settings>,
    /// The core is the only writer of the event log.
    pub core: Sender<CoreMessage>,
    /// The last event in the log.
    pub latest: watch::Receiver<u64>,
    /// Messages for this machine's own clients that are not in its event log.
    pub pushes: broadcast::Sender<Message>,
    pub peers: Peers,
    pub loops: Loops,
    pub hub: Hub,
    pub chats: Chats,
    pub starts: Starts,
    pub workspace: Workspace,
    pub apps: Apps,
    pub links: Links,
}

impl Shared {
    pub fn settings(&self) -> Settings {
        self.settings
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    /// Changes some settings without losing what others change at the same time.
    pub fn change_settings(&self, change: impl FnOnce(&mut Settings)) -> Result<(), String> {
        let mut settings = self.settings();
        change(&mut settings);
        self.save_settings(settings)
    }

    pub fn save_settings(&self, settings: Settings) -> Result<(), String> {
        settings.validate()?;
        let mut current = self
            .settings
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        settings.save(&self.home.config)?;
        let changed = settings.paused != current.paused;
        *current = settings.clone();
        // Before anyone else changes it again. Without its files, the server lets no guest in.
        let paused = if changed {
            self.links.pause(settings.paused)
        } else {
            Ok(())
        };
        drop(current);
        if changed && settings.paused {
            self.links.refresh_guests();
        }
        self.peers.settings_changed(settings.accept_peers);
        let _ = self.core.send(CoreMessage::Settings(Box::new(settings)));
        paused
    }

    /// This machine, as others see it.
    pub fn machine(&self) -> Machine {
        let settings = self.settings();
        Machine {
            id: self.machine,
            name: settings.machine_name.unwrap_or_else(host_name),
            owner: settings.person,
            online: true,
            last_seen: None,
            agents: start::agents(),
        }
    }

    pub fn reader(&self) -> Result<Store, String> {
        Store::reader(&self.home.database()).map_err(storage)
    }

    pub fn push(&self, message: Message) {
        // Nobody may be listening.
        let _ = self.pushes.send(message);
    }

    /// Adds events to the log and returns them once they are safe on disk.
    pub async fn record(&self, bodies: Vec<EventBody>) -> Result<Vec<Event>, String> {
        let (reply, recorded) = oneshot::channel();
        let _ = self.core.send(CoreMessage::Record(bodies, reply));
        recorded.await.map_err(|_| "the daemon is stopping".into())
    }

    /// Stores loop operations from other machines and returns the new ones.
    pub async fn import(&self, ops: Vec<LoopOp>) -> Result<Vec<LoopOp>, String> {
        let (reply, imported) = oneshot::channel();
        let _ = self.core.send(CoreMessage::Import(ops, reply));
        imported.await.map_err(|_| "the daemon is stopping".into())
    }
}

/// Who is on the other end of a connection.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Access {
    /// This machine's own user.
    Owner,
    Peer(MachineId),
}

/// Runs one of the app's own commands in this terminal.
pub async fn app(home: &Home, arguments: &[OsString]) -> Result<ExitStatus, String> {
    Workspace::new(home).command(arguments).await
}

/// Runs until a client asks it to stop or the process is interrupted.
pub async fn run(home: Home, stores: Box<dyn Fn() -> Stores + Send>) -> Result<(), String> {
    let folder = home.folder();
    let file = |path: &Path, error: std::io::Error| format!("{}: {error}", path.display());
    create_private_folder(&folder).map_err(|error| file(&folder, error))?;
    let _lock = home
        .lock()
        .map_err(|error| file(&folder, error))?
        .ok_or("the daemon is already running")?;
    log::open(&home.log()).map_err(|error| file(&home.log(), error))?;
    let result = serve(home, stores).await;
    match &result {
        Ok(()) => note("stopped"),
        Err(error) => note(format!("stopped: {error}")),
    }
    result
}

async fn serve(home: Home, stores: Box<dyn Fn() -> Stores + Send>) -> Result<(), String> {
    let settings = Settings::load(&home.config)?;
    let limit = u64::from(settings.max_log_mb) * 1024 * 1024;
    let hub = Hub::load(&home)?;
    let store = Store::open_with_machine(&home.database(), limit, hub.machine())
        .map_err(|error| format!("event log: {error}"))?;
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .await
        .map_err(|error| format!("cannot listen on the loopback interface: {error}"))?;
    let address = listener.local_addr().map_err(|error| error.to_string())?;
    let endpoint = Endpoint {
        address,
        token: format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        ),
        pid: std::process::id(),
    };

    let (core, messages) = channel();
    let (latest, seen) = watch::channel(0);
    let shared = Arc::new(Shared {
        machine: store.machine_id().map_err(storage)?,
        token: endpoint.token.clone(),
        settings: Mutex::new(settings.clone()),
        core: core.clone(),
        latest: seen,
        pushes: broadcast::Sender::new(PUSHES),
        peers: Peers::load(&home)?,
        loops: Loops::load(&home)?,
        hub,
        chats: Chats::default(),
        starts: Starts::default(),
        workspace: Workspace::new(&home),
        apps: Apps::new(&home),
        links: Links::load(&home, settings.paused)?,
        home: home.clone(),
    });
    let options = Options {
        cache: home.folder().join("cache"),
        settings,
        stores,
    };
    let sender = core.clone();
    // Also stops the core if this future is dropped. Otherwise it would run on unnoticed.
    let stop = StopOnDrop(core);
    let mut running =
        tokio::task::spawn_blocking(move || core::run(store, options, sender, messages, latest));
    write_private(
        &home.endpoint(),
        &serde_json::to_vec(&endpoint).unwrap_or_default(),
    )
    .map_err(|error| format!("{}: {error}", home.endpoint().display()))?;
    loops::start(&shared);
    peers::start(&shared);
    hub::start(&shared);
    panes::start(&shared);
    links::start(&shared);
    note(format!(
        "started version {} on {address}",
        env!("CARGO_PKG_VERSION")
    ));

    let mut interrupted = std::pin::pin!(interruption());
    let result = loop {
        tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => {
                    let shared = shared.clone();
                    tokio::spawn(async move {
                        connection(stream, shared).await;
                    });
                }
                Err(error) => {
                    note(format!("cannot accept a client: {error}"));
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            },
            () = &mut interrupted => {
                stop.now();
                break (&mut running).await;
            }
            result = &mut running => break result,
        }
    };
    let _ = std::fs::remove_file(home.endpoint());
    shared.links.close().await;
    shared.apps.stop().await;
    shared.workspace.stop().await;
    result.unwrap_or_else(|error| Err(format!("internal error: {error}")))
}

struct StopOnDrop(Sender<CoreMessage>);

impl StopOnDrop {
    fn now(&self) {
        let _ = self.0.send(CoreMessage::Stop);
    }
}

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.now();
    }
}

async fn interruption() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let Ok(mut terminate) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = terminate.recv() => {}
            }
            return;
        }
    }
    if tokio::signal::ctrl_c().await.is_err() {
        std::future::pending::<()>().await;
    }
}

async fn connection(stream: TcpStream, shared: Arc<Shared>) {
    // Events are small and are wanted right away.
    let _ = stream.set_nodelay(true);
    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_REQUEST_BYTES))
        .max_frame_size(Some(MAX_REQUEST_BYTES));
    let greeting = tokio_tungstenite::accept_async_with_config(stream, Some(config));
    if let Ok(Ok(socket)) = tokio::time::timeout(HELLO_TIMEOUT, greeting).await {
        session(Wire::over(socket), shared, Origin::Local).await;
    }
}

/// Where a connection comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Origin {
    /// The loopback listener, which only accepts this machine's own token.
    Local,
    /// Another machine, which only a pairing lets in.
    Remote(std::net::IpAddr),
    /// A member of this machine's organization. The encrypted channel through the hub has
    /// already proven which one, so its token is not checked.
    Member(MachineId),
}

/// Serves one connection until it ends. Returning drops the wire, which closes it.
pub(crate) fn session(
    wire: Wire,
    shared: Arc<Shared>,
    origin: Origin,
) -> futures_util::future::BoxFuture<'static, ()> {
    // A pairing request can start a listener that serves another session.
    Box::pin(run_session(wire, shared, origin))
}

async fn run_session(mut wire: Wire, shared: Arc<Shared>, origin: Origin) {
    let greeting = greet(&mut wire, &shared, origin);
    let Ok(Some((access, reverse))) = tokio::time::timeout(HELLO_TIMEOUT, greeting).await else {
        return;
    };
    match access {
        Access::Owner => exchange(wire, shared, access).await,
        Access::Peer(peer) => tokio::select! {
            biased;
            () = peers::ended(&shared, peer, origin) => {}
            () = async {
                if reverse {
                    peers::reverse(&shared,peer,wire).await;
                } else {
                    exchange(wire,shared.clone(),access).await;
                }
            } => {}
        },
    }
}

/// Answers requests and sends events to someone who proved who they are.
async fn exchange(mut wire: Wire, shared: Arc<Shared>, access: Access) {
    // Many connections only ask for links, messages or workspace access.
    let mut store = None;
    let mut latest = shared.latest.clone();
    let mut pushes: Option<broadcast::Receiver<Message>> = None;
    let mut subscription: Option<u64> = None;
    let mut heard = tokio::time::Instant::now();
    loop {
        tokio::select! {
            () = tokio::time::sleep_until(heard + PEER_SILENCE),
                if matches!(access, Access::Peer(_)) => return,
            text = wire.incoming.recv() => {
                let Some(text) = text else { return };
                heard = tokio::time::Instant::now();
                let Some(Request { id, call }) = parse(&wire, &text).await else { continue };
                let stop = matches!((&call, access), (Call::Stop, Access::Owner));
                let result = match call {
                    Call::Subscribe { after } => {
                        if matches!(access, Access::Owner) && pushes.is_none() {
                            // Listen before reading the cursor so a simultaneous push is not lost.
                            pushes = Some(shared.pushes.subscribe());
                        }
                        read(&mut store, &shared, move |store| subscribe(store, after)).await.map(|subscribed| {
                            subscription = Some(subscribed.cursor.seq);
                            latest.mark_changed();
                            json(&subscribed)
                        })
                    }
                    Call::Stop if matches!(access, Access::Owner) => Ok(Value::Null),
                    Call::Settings if matches!(access, Access::Owner) => Ok(json(&shared.settings())),
                    call if is_quick(&call, access, shared.machine) => {
                        let service = shared.clone();
                        read(&mut store, &shared, move |store| match access {
                            Access::Owner => answer(store, &service, call),
                            // Git and filesystem diagnostics can contain the local worktree path.
                            Access::Peer(peer) => share::answer(store, &service, peer, call)
                                .map_err(|_| "this information is unavailable".to_owned()),
                        }).await
                    }
                    call => {
                        // May wait for another machine. Events must not wait with it.
                        let shared = shared.clone();
                        let outgoing = wire.outgoing.clone();
                        tokio::spawn(async move {
                            let result = answer_slowly(&shared, access, call).await;
                            let _ = outgoing.send(text_of(&reply(id, result))).await;
                        });
                        continue;
                    }
                };
                if wire.outgoing.send(text_of(&reply(id, result))).await.is_err() {
                    return;
                }
                if stop {
                    let _ = shared.core.send(CoreMessage::Stop);
                }
            }
            changed = latest.changed(), if subscription.is_some() => {
                if changed.is_err() {
                    return;
                }
                if let Some(seq) = subscription {
                    let filter = shared.clone();
                    let batch = read(&mut store, &shared, move |store| {
                        let Some((mut messages, seq)) = next_batch(store, seq)? else {
                            return Ok(None);
                        };
                        // A peer may see none of the events on a full page.
                        let full = messages.len() == EVENT_BATCH;
                        if let Access::Peer(peer) = access {
                            messages = share::outgoing(store, &filter, peer, messages)?;
                        }
                        Ok(Some((messages, seq, full)))
                    })
                    .await;
                    let Ok(batch) = batch else { return };
                    let Some((messages, seq, full)) = batch else { continue };
                    // Give requests a turn between catch-up pages. Otherwise a large log
                    // can block the peer's heartbeat until the connection times out.
                    if full {
                        latest.mark_changed();
                    }
                    subscription = Some(seq);
                    for message in messages {
                        if wire.outgoing.send(text_of(&message)).await.is_err() {
                            return;
                        }
                    }
                }
            }
            pushed = async { pushes.as_mut().unwrap().recv().await }, if pushes.is_some() => {
                let message = match pushed {
                    Ok(message) => message,
                    // A client this far behind has to reload anyway.
                    Err(broadcast::error::RecvError::Lagged(_)) => return,
                    Err(broadcast::error::RecvError::Closed) => return,
                };
                if subscription.is_some()
                    && matches!(access, Access::Owner)
                    && wire.outgoing.send(text_of(&message)).await.is_err()
                {
                    return;
                }
            }
        }
    }
}

/// Who the client proved to be, or `None` if the connection should end.
async fn greet(wire: &mut Wire, shared: &Arc<Shared>, origin: Origin) -> Option<(Access, bool)> {
    loop {
        let text = wire.incoming.recv().await?;
        let Some(Request { id, call }) = parse(wire, &text).await else {
            continue;
        };
        let reverse = matches!(call, Call::Reverse { .. });
        let (result, access) = match call {
            Call::Reverse { token } if matches!(origin, Origin::Remote(_)) => {
                let access = peers::authenticate(shared, &token).map(Access::Peer);
                (
                    access
                        .map(|_| Value::Null)
                        .ok_or_else(|| "wrong token".to_string()),
                    access,
                )
            }
            Call::Hello { token } => {
                let access = match origin {
                    // Hashing makes the comparison take the same time wherever they differ.
                    Origin::Local => (Sha256::digest(&token) == Sha256::digest(&shared.token))
                        .then_some(Access::Owner),
                    Origin::Remote(_) => peers::authenticate(shared, &token).map(Access::Peer),
                    Origin::Member(machine) => {
                        peers::welcomes(shared, machine).then_some(Access::Peer(machine))
                    }
                };
                let result = match access {
                    Some(_) => Ok(json(&Greeting { protocol: VERSION })),
                    None => Err("wrong token".into()),
                };
                (result, access)
            }
            Call::Pair {
                code,
                machine,
                token,
                addresses,
            } if matches!(origin, Origin::Remote(_)) => {
                let addresses = addresses
                    .into_iter()
                    .filter(|a| Origin::Remote(a.ip()) == origin && !a.ip().is_loopback())
                    .collect::<Vec<_>>();
                let paired = peers::pair(shared, &code, machine, token, &addresses);
                (paired.map(|paired| json(&paired)), None)
            }
            _ => (Err("the first message must be `hello`".into()), None),
        };
        if result.is_err() && matches!(origin, Origin::Remote(_)) {
            tokio::time::sleep(REFUSAL_DELAY).await;
        }
        let sent = wire.outgoing.send(text_of(&reply(id, result))).await;
        return access
            .filter(|_| sent.is_ok())
            .map(|access| (access, reverse));
    }
}

async fn parse(wire: &Wire, text: &str) -> Option<Request> {
    match serde_json::from_str(text) {
        Ok(request) => Some(request),
        Err(error) => {
            let id = serde_json::from_str::<Value>(text)
                .ok()
                .and_then(|value| value["id"].as_u64())
                .unwrap_or(0);
            let result = Err(format!("bad request: {error}"));
            let _ = wire.outgoing.send(text_of(&reply(id, result))).await;
            None
        }
    }
}

pub(crate) fn json(value: &impl serde::Serialize) -> Value {
    // The wire types have string keys and no custom serializers, so this cannot fail.
    serde_json::to_value(value).unwrap_or_default()
}

fn text_of(message: &Message) -> String {
    serde_json::to_string(message).unwrap_or_default()
}

fn reply(id: u64, result: Result<Value, String>) -> Message {
    match result {
        Ok(result) => Message::Reply { id, result },
        Err(message) => Message::Error { id, message },
    }
}

fn storage(error: rusqlite::Error) -> String {
    format!("event log: {error}")
}

/// The exchange processes local reads in order. Move its connection to the blocking
/// worker for the duration of each query, opening it there on first use.
async fn read<T: Send + 'static>(
    store: &mut Option<Store>,
    shared: &Arc<Shared>,
    query: impl FnOnce(&Store) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let previous = store.take();
    let shared = shared.clone();
    let (reader, result) = tokio::task::spawn_blocking(move || {
        let reader = match previous {
            Some(reader) => reader,
            None => shared.reader()?,
        };
        let result = query(&reader);
        Ok::<_, String>((reader, result))
    })
    .await
    .map_err(|error| format!("internal error: {error}"))??;
    *store = Some(reader);
    result
}

pub(crate) fn cursor(store: &Store) -> Result<Cursor, String> {
    store
        .cursor()
        .map(|(log, seq)| Cursor { log, seq })
        .map_err(|error| format!("event log: {error}"))
}

fn subscribe(store: &Store, after: Option<Cursor>) -> Result<Subscribed, String> {
    let now = cursor(store)?;
    let Some(after) = after else {
        return Ok(Subscribed {
            cursor: now,
            reset: false,
        });
    };
    let pruned = store
        .pruned()
        .map_err(|error| format!("event log: {error}"))?;
    let reset = after.log != now.log || after.seq > now.seq || after.seq < pruned;
    Ok(Subscribed {
        cursor: if reset { now } else { after },
        reset,
    })
}

/// The next events for a subscriber at `seq`, and its position after them.
fn next_batch(store: &Store, seq: u64) -> Result<Option<(Vec<Message>, u64)>, String> {
    match store
        .read_on(seq, EVENT_BATCH)
        .map_err(|error| format!("event log: {error}"))?
    {
        Some(events) => Ok(events
            .last()
            .map(|event| event.seq)
            .map(|last| (events.into_iter().map(Message::Event).collect(), last))),
        None => {
            let now = cursor(store)?;
            let seq = now.seq;
            Ok(Some((vec![Message::Reset(now)], seq)))
        }
    }
}

/// Whether the event log on this machine is enough to answer the call.
fn is_quick(call: &Call, access: Access, here: MachineId) -> bool {
    match (access, call) {
        // These check for themselves what a peer may do.
        (
            Access::Peer(_),
            Call::Chat { .. } | Call::Say { .. } | Call::Begin { .. } | Call::Begun { .. },
        ) => false,
        // Peers may only ask about this machine, and `share` refuses everything else.
        (Access::Peer(_), _) => true,
        (
            Access::Owner,
            Call::Changes(ChangeQuery { machine, .. })
            | Call::Diff { machine, .. }
            | Call::File { machine, .. },
        ) => machine.is_none_or(|machine| machine == here),
        (
            Access::Owner,
            Call::Status
            | Call::Threads
            | Call::Worktrees
            | Call::SentDigests { .. }
            | Call::SaveSettings(_)
            | Call::Hello { .. }
            | Call::Pair { .. }
            | Call::Subscribe { .. },
        ) => true,
        (Access::Owner, _) => false,
    }
}

/// Answers this machine's own user from its event log.
fn answer(store: &Store, shared: &Shared, call: Call) -> Result<Value, String> {
    Ok(match call {
        Call::Status => json(&Status {
            machine: shared.machine(),
            version: env!("CARGO_PKG_VERSION").into(),
            pid: std::process::id(),
            paused: shared.settings().paused,
            built_in_deny: BUILT_IN.iter().map(|&entry| entry.into()).collect(),
            cursor: cursor(store)?,
        }),
        Call::Threads => {
            let mut threads = store.threads().map_err(storage)?;
            threads.extend(peers::threads(shared));
            threads.sort_by_key(|thread| std::cmp::Reverse(thread.updated_at));
            json(&threads)
        }
        Call::Worktrees => {
            let mut worktrees = store.worktrees().map_err(storage)?;
            worktrees.extend(peers::worktrees(shared));
            json(&worktrees)
        }
        Call::Changes(query) => json(&query::changes(store, query)?),
        Call::Diff { worktree, base, .. } => json(&query::diff(store, worktree, base)?),
        Call::File { change, .. } => json(&query::revision(store, change)?),
        Call::SentDigests { loop_id } => share::digest_preview(store, shared, loop_id)?,
        Call::SaveSettings(settings) => json(&shared.save_settings(settings)?),
        _ => return Err("unexpected request".into()),
    })
}

/// Answers calls that may take a while.
async fn answer_slowly(shared: &Arc<Shared>, access: Access, call: Call) -> Result<Value, String> {
    match call {
        Call::Chat { .. } | Call::Say { .. } | Call::Waiting | Call::Admit { .. } => {
            chat::answer(shared, access, call).await
        }
        Call::Begin { .. } | Call::Begun { .. } | Call::Requests | Call::AnswerRequest { .. } => {
            start::answer(shared, access, call).await
        }
        // `is_quick` sends everything else that peers ask to `share`.
        _ if matches!(access, Access::Peer(_)) => Err("unexpected request".into()),
        Call::Changes(_)
        | Call::Diff { .. }
        | Call::File { .. }
        | Call::Invite
        | Call::Join { .. }
        | Call::Unpair { .. } => peers::answer(shared, call).await,
        Call::Fork { thread } => fork::fork(shared, thread).await.map(|forked| json(&forked)),
        Call::Loops
        | Call::Act { .. }
        | Call::JoinLoop { .. }
        | Call::Inbox
        | Call::Decide { .. }
        | Call::Trust { .. }
        | Call::SetSearchKey { .. }
        | Call::Agent { .. } => loops::answer(shared, call).await,
        Call::Hub | Call::ManageHub { .. } | Call::JoinHub { .. } | Call::LeaveHub => {
            hub::answer(shared, call).await
        }
        Call::Machines => {
            // The first lookup searches for installed programs, but never needs SQLite.
            let shared = shared.clone();
            chat::blocking(move || {
                let mut machines = vec![shared.machine()];
                machines.extend(peers::machines(&shared));
                Ok(json(&machines))
            })
            .await
        }
        Call::OpenWorkspace => links::open(&shared.workspace).await.map(|url| json(&url)),
        Call::ResumeWorkspace { cookies } => {
            let address = shared.workspace.resume(&cookies).await?;
            Ok(json(&address))
        }
        Call::OwnSessions => {
            let folder = crate::workspace::folder(&shared.home);
            chat::blocking(move || Ok(json(&crate::workspace::sessions(&folder)))).await
        }
        Call::Links => {
            // The interface asks regularly, so this also brings back its server.
            let revived = shared.clone();
            tokio::spawn(async move { revived.workspace.revive().await });
            Ok(json(&links::view(shared)))
        }
        Call::InviteDevice {
            access,
            ai,
            projects,
            past,
        } => links::invite(shared, access, ai, links::from_now(projects, past)).await,
        Call::WithdrawInvite { id } => links::withdraw(shared, id).map(|()| Value::Null),
        Call::ReadInvite { link } => links::offer(&link).map(|offer| json(&offer)),
        Call::AcceptInvite { link, gives, ai } => links::accept(shared, &link, gives, ai).await,
        Call::SignIn { device } => links::sign_in(shared, &device).await.map(|url| json(&url)),
        Call::Unlink { device } => links::unlink(shared, &device).await.map(|()| Value::Null),
        Call::ShareProject {
            devices,
            project,
            sees,
        } => shared
            .links
            .share_project(&devices, &project, sees)
            .map(|()| Value::Null),
        Call::ShareThread {
            devices,
            project,
            thread,
            on,
        } => shared
            .links
            .share_thread(&devices, &project, &thread, on)
            .map(|()| Value::Null),
        Call::ShareAi { devices, ai } => shared.links.share_ai(&devices, ai).map(|()| Value::Null),
        Call::Introduce { name } => {
            let name = name.trim().to_owned();
            shared.change_settings(|settings| {
                settings.person = Some(name).filter(|name| !name.is_empty())
            })?;
            shared.links.refresh_all();
            Ok(Value::Null)
        }
        Call::SetPicture { picture } => pictures::choose(shared, picture).map(|()| Value::Null),
        Call::Picture { hash } => Ok(json(&shared.links.picture(&hash))),
        Call::Pause { paused } => shared
            .change_settings(|settings| settings.paused = paused)
            .map(|()| Value::Null),
        Call::Apps => {
            // Looks through the registry and at every process.
            let shared = shared.clone();
            chat::blocking(move || Ok(json(&shared.apps.view()))).await
        }
        Call::AddApp { app } => shared.apps.add(&app).map(|id| json(&id)),
        Call::RemoveApp { id } => shared.apps.remove(&id).await.map(|()| Value::Null),
        Call::OpenApp { id } => shared.apps.open(&id).await.map(|url| json(&url)),
        Call::QuitApp { id } => {
            shared.apps.quit(&id).await;
            Ok(Value::Null)
        }
        Call::Talks { seen } => talk::talks(shared, seen).await.map(|talks| json(&talks)),
        Call::Talk {
            person,
            thread,
            limit,
        } => talk::talk(shared, person, thread, limit).map(|talk| json(&talk)),
        Call::Tell {
            person,
            id,
            text,
            reply_to,
        } => talk::tell(shared, person, id, &text, reply_to).map(|()| Value::Null),
        Call::Heard { messages } => talk::heard(shared, &messages).map(|()| Value::Null),
        Call::EndTalk { person } => talk::end(shared, person).map(|()| Value::Null),
        _ => Err("unexpected request".into()),
    }
}

fn host_name() -> String {
    /// Asked for with every reply that names this machine, and may take a process.
    static NAME: OnceLock<String> = OnceLock::new();
    let find = || {
        ["COMPUTERNAME", "HOSTNAME"]
            .into_iter()
            .find_map(|name| std::env::var(name).ok())
            .or_else(|| {
                let output = hl_engine::process::blocking_command("hostname")
                    .output()
                    .ok()?;
                String::from_utf8(output.stdout).ok()
            })
            .map(|name| name.trim().trim_end_matches(".local").to_owned())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "this machine".into())
    };
    NAME.get_or_init(find).clone()
}

pub(crate) fn create_private_folder(path: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// `tempfile` creates files that only the current user can read. On Windows the data folder
/// is inside the user's profile, which other users cannot open.
pub(crate) fn write_private(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    let folder = path.parent().unwrap_or(Path::new("."));
    let mut file = tempfile::NamedTempFile::new_in(folder)?;
    file.write_all(contents)?;
    file.persist(path)?;
    Ok(())
}
