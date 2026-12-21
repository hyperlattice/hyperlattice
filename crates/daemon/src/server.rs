//! Runs the daemon: one process per data folder, answering clients on the loopback interface.

use crate::core::{self, Message as CoreMessage, Options};
use crate::log::{self, note};
use crate::policy::BUILT_IN;
use crate::protocol::{
    Call, Cursor, Endpoint, Greeting, Message, Request, Status, Subscribed, VERSION,
};
use crate::query;
use crate::settings::Settings;
use crate::store::Store;
use futures_util::{SinkExt as _, StreamExt as _};
use hl_core::Machine;
use hl_engine::history::Stores;
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use std::fs::{File, TryLockError};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message as Frame;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;

const HELLO_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_REQUEST_BYTES: usize = 1024 * 1024;
const EVENT_BATCH: usize = 200;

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

struct Shared {
    home: Home,
    token: String,
    settings: Mutex<Settings>,
    core: Sender<CoreMessage>,
    latest: watch::Receiver<u64>,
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
    let store =
        Store::open(&home.database(), limit).map_err(|error| format!("event log: {error}"))?;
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
        token: endpoint.token.clone(),
        settings: Mutex::new(settings.clone()),
        core: core.clone(),
        latest: seen,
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
                        // A client that goes away mid-message is not worth a note.
                        let _ = connection(stream, shared).await;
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

type Socket = WebSocketStream<TcpStream>;
type SocketResult<T> = Result<T, tokio_tungstenite::tungstenite::Error>;

async fn connection(stream: TcpStream, shared: Arc<Shared>) -> SocketResult<()> {
    // Events are small and are wanted right away.
    let _ = stream.set_nodelay(true);
    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_REQUEST_BYTES))
        .max_frame_size(Some(MAX_REQUEST_BYTES));
    let greeting = async {
        let mut socket = tokio_tungstenite::accept_async_with_config(stream, Some(config)).await?;
        let allowed = greet(&mut socket, &shared).await?;
        SocketResult::Ok(allowed.then_some(socket))
    };
    let Ok(greeted) = tokio::time::timeout(HELLO_TIMEOUT, greeting).await else {
        return Ok(());
    };
    let Some(mut socket) = greeted? else {
        return Ok(());
    };
    let store = match Store::reader(&shared.home.database()) {
        Ok(store) => Arc::new(Mutex::new(store)),
        Err(error) => {
            note(format!("cannot read the event log: {error}"));
            return socket.close(None).await;
        }
    };

    let mut latest = shared.latest.clone();
    let mut subscription: Option<u64> = None;
    loop {
        tokio::select! {
            frame = socket.next() => {
                let Some(frame) = frame else { return Ok(()) };
                let Some(request) = parse(&mut socket, frame?).await? else { continue };
                let id = request.id;
                let stop = matches!(request.call, Call::Stop);
                let result = match request.call {
                    Call::Subscribe { after } => {
                        read(&store, move |store| subscribe(store, after)).await.map(|subscribed| {
                            subscription = Some(subscribed.cursor.seq);
                            latest.mark_changed();
                            json(&subscribed)
                        })
                    }
                    call => {
                        let shared = shared.clone();
                        read(&store, move |store| answer(store, &shared, call)).await
                    }
                };
                send(&mut socket, &match result {
                    Ok(result) => Message::Reply { id, result },
                    Err(message) => Message::Error { id, message },
                }).await?;
                if stop {
                    let _ = shared.core.send(CoreMessage::Stop);
                }
            }
            changed = latest.changed(), if subscription.is_some() => {
                if changed.is_err() {
                    return socket.close(None).await;
                }
                while let Some(seq) = subscription {
                    let batch = read(&store, move |store| next_batch(store, seq)).await;
                    let Ok(batch) = batch else {
                        return socket.close(None).await;
                    };
                    let Some((messages, seq)) = batch else { break };
                    subscription = Some(seq);
                    for message in messages {
                        socket.feed(frame(&message)).await?;
                    }
                    socket.flush().await?;
                }
            }
        }
    }
}

/// Whether the client proved that it may connect.
async fn greet(socket: &mut Socket, shared: &Shared) -> SocketResult<bool> {
    while let Some(frame) = socket.next().await {
        let Some(request) = parse(socket, frame?).await? else {
            continue;
        };
        let refusal = match request.call {
            // Hashing makes the comparison take the same time wherever they differ.
            Call::Hello { token } if Sha256::digest(&token) != Sha256::digest(&shared.token) => {
                "wrong token"
            }
            Call::Hello { .. } => {
                let message = Message::Reply {
                    id: request.id,
                    result: json(&Greeting { protocol: VERSION }),
                };
                send(socket, &message).await?;
                return Ok(true);
            }
            _ => "the first message must be `hello`",
        };
        let message = Message::Error {
            id: request.id,
            message: refusal.into(),
        };
        send(socket, &message).await?;
        break;
    }
    socket.close(None).await?;
    Ok(false)
}

async fn parse(socket: &mut Socket, frame: Frame) -> SocketResult<Option<Request>> {
    let Frame::Text(text) = frame else {
        return Ok(None);
    };
    match serde_json::from_str(&text) {
        Ok(request) => Ok(Some(request)),
        Err(error) => {
            let id = serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|value| value["id"].as_u64())
                .unwrap_or(0);
            let message = Message::Error {
                id,
                message: format!("bad request: {error}"),
            };
            send(socket, &message).await?;
            Ok(None)
        }
    }
}

fn json(value: &impl serde::Serialize) -> Value {
    // The wire types have string keys and no custom serializers, so this cannot fail.
    serde_json::to_value(value).unwrap_or_default()
}

fn frame(message: &Message) -> Frame {
    Frame::text(serde_json::to_string(message).unwrap_or_default())
}

async fn send(socket: &mut Socket, message: &Message) -> SocketResult<()> {
    socket.send(frame(message)).await
}

async fn read<T: Send + 'static>(
    store: &Arc<Mutex<Store>>,
    query: impl FnOnce(&Store) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let store = store.clone();
    tokio::task::spawn_blocking(move || {
        query(&store.lock().unwrap_or_else(|error| error.into_inner()))
    })
    .await
    .unwrap_or_else(|error| Err(format!("internal error: {error}")))
}

fn cursor(store: &Store) -> Result<Cursor, String> {
    let read = || -> rusqlite::Result<Cursor> {
        Ok(Cursor {
            log: store.log_id()?,
            seq: store.latest()?,
        })
    };
    read().map_err(|error| format!("event log: {error}"))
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

fn answer(store: &Store, shared: &Shared, call: Call) -> Result<Value, String> {
    let storage = |error: rusqlite::Error| format!("event log: {error}");
    let settings = || {
        shared
            .settings
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    };
    Ok(match call {
        Call::Status => {
            let settings = settings().clone();
            json(&Status {
                machine: Machine {
                    id: store.machine_id().map_err(storage)?,
                    name: settings.machine_name.unwrap_or_else(host_name),
                    online: true,
                },
                version: env!("CARGO_PKG_VERSION").into(),
                pid: std::process::id(),
                paused: settings.paused,
                built_in_deny: BUILT_IN.iter().map(|&entry| entry.into()).collect(),
                cursor: cursor(store)?,
            })
        }
        Call::Threads => {
            let mut threads = store.threads().map_err(storage)?;
            threads.sort_by_key(|thread| std::cmp::Reverse(thread.updated_at));
            json(&threads)
        }
        Call::Worktrees => json(&store.worktrees().map_err(storage)?),
        Call::Changes(query) => json(&query::changes(store, query)?),
        Call::Diff { worktree, base } => json(&query::diff(store, worktree, base)?),
        Call::File { change } => json(&query::revision(store, change)?),
        Call::Settings => json(&*settings()),
        Call::SaveSettings(new) => {
            new.validate()?;
            let mut settings = settings();
            new.save(&shared.home.config)?;
            *settings = new.clone();
            let _ = shared.core.send(CoreMessage::Settings(Box::new(new)));
            Value::Null
        }
        Call::Stop => Value::Null,
        Call::Hello { .. } | Call::Subscribe { .. } => return Err("unexpected request".into()),
    })
}

fn host_name() -> String {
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
}

fn create_private_folder(path: &Path) -> std::io::Result<()> {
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
fn write_private(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    let folder = path.parent().unwrap_or(Path::new("."));
    let mut file = tempfile::NamedTempFile::new_in(folder)?;
    file.write_all(contents)?;
    file.persist(path)?;
    Ok(())
}
