//! Talks to a running daemon.

use crate::protocol::{Call, Endpoint, Greeting, Message, Request, VERSION};
use crate::server::Home;
use crate::wire::Wire;
use serde::de::DeserializeOwned;
use std::collections::VecDeque;
use std::fmt;
use std::time::Duration;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a program on this computer has to take a connection. The system does that for it, at
/// once, however busy it is. When nobody listens, Windows would keep trying for two seconds.
const REACH_TIMEOUT: Duration = Duration::from_millis(250);
/// The daemon is trusted and bounds its replies; this only stops a runaway one.
const MAX_REPLY_BYTES: usize = 256 * 1024 * 1024;

#[derive(Debug)]
pub enum Error {
    NotRunning,
    /// The connection ended. The daemon may have stopped or restarted.
    Closed,
    /// The daemon speaks another version of the protocol.
    Version(u32),
    /// The daemon answered with an error.
    Refused(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotRunning => {
                f.write_str("the daemon is not running; start it with `hyperlattice daemon start`")
            }
            Self::Closed => f.write_str("the daemon closed the connection"),
            Self::Version(theirs) if *theirs < VERSION => f.write_str(
                "an older daemon is running; restart it with `hyperlattice daemon stop` and \
                 `hyperlattice daemon start`",
            ),
            Self::Version(_) => f.write_str("a newer daemon is running; update this program"),
            Self::Refused(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for Error {}

pub struct Client {
    wire: Wire,
    next: u64,
    /// Events and resets that arrived while waiting for a reply.
    waiting: VecDeque<Message>,
}

/// Connects to a program on this computer.
pub(crate) async fn reach(address: std::net::SocketAddr) -> std::io::Result<TcpStream> {
    tokio::time::timeout(REACH_TIMEOUT, TcpStream::connect(address))
        .await
        .map_err(|_| std::io::ErrorKind::ConnectionRefused)?
}

/// Whether a process is certainly gone, so that nobody has to wait for its port.
#[cfg(windows)]
pub(crate) fn has_ended(process: u32) -> bool {
    use winsafe::{HPROCESS, co};
    // Another user's process gives another error.
    HPROCESS::OpenProcess(co::PROCESS::QUERY_LIMITED_INFORMATION, false, process)
        .is_err_and(|error| error == co::ERROR::INVALID_PARAMETER)
}

/// Elsewhere, a port that nobody listens on says so at once.
#[cfg(not(windows))]
pub(crate) fn has_ended(_: u32) -> bool {
    false
}

impl Client {
    pub async fn connect(home: &Home) -> Result<Self, Error> {
        match Self::connect_any_version(home).await? {
            (client, VERSION) => Ok(client),
            (_, theirs) => Err(Error::Version(theirs)),
        }
    }

    /// Also returns the daemon's protocol version. `Status` and `Stop` work with all of them.
    pub async fn connect_any_version(home: &Home) -> Result<(Self, u32), Error> {
        let endpoint = home.read_endpoint().ok_or(Error::NotRunning)?;
        tokio::time::timeout(CONNECT_TIMEOUT, Self::open(endpoint))
            .await
            .map_err(|_| Error::NotRunning)?
    }

    async fn open(endpoint: Endpoint) -> Result<(Self, u32), Error> {
        // A crash, or turning the computer off, leaves the endpoint file behind.
        if has_ended(endpoint.pid) {
            return Err(Error::NotRunning);
        }
        // Another program may own the port now. It fails the handshake below.
        let stream = reach(endpoint.address)
            .await
            .map_err(|_| Error::NotRunning)?;
        let _ = stream.set_nodelay(true);
        let config = WebSocketConfig::default()
            .max_message_size(Some(MAX_REPLY_BYTES))
            .max_frame_size(Some(MAX_REPLY_BYTES));
        let (socket, _) = tokio_tungstenite::client_async_with_config(
            format!("ws://{}/", endpoint.address),
            stream,
            Some(config),
        )
        .await
        .map_err(|_| Error::NotRunning)?;
        Self::greet(Wire::over(socket), endpoint.token).await
    }

    /// Talks over an open connection. Also returns the other side's protocol version.
    pub async fn greet(wire: Wire, token: String) -> Result<(Self, u32), Error> {
        let mut client = Self::over(wire);
        let greeting: Greeting = client.call(Call::Hello { token }).await?;
        Ok((client, greeting.protocol))
    }

    /// A client that has not said who it is.
    pub fn over(wire: Wire) -> Self {
        Self {
            wire,
            next: 1,
            waiting: VecDeque::new(),
        }
    }

    /// Sends one request and waits for its reply. `Call` documents each reply's type.
    pub async fn call<T: DeserializeOwned>(&mut self, call: Call) -> Result<T, Error> {
        let id = self.send(call).await?;
        self.reply(id).await
    }

    /// Only pipeline calls that the peer server answers in request order.
    pub(crate) async fn send(&mut self, call: Call) -> Result<u64, Error> {
        let id = self.next;
        self.next += 1;
        let text = serde_json::to_string(&Request { id, call })
            .map_err(|error| Error::Refused(error.to_string()))?;
        self.wire
            .outgoing
            .send(text)
            .await
            .map_err(|_| Error::Closed)?;
        Ok(id)
    }

    pub(crate) async fn reply<T: DeserializeOwned>(&mut self, id: u64) -> Result<T, Error> {
        loop {
            match self.receive().await? {
                Message::Reply { id: reply, result } if reply == id => {
                    return serde_json::from_value(result)
                        .map_err(|error| Error::Refused(format!("unexpected reply: {error}")));
                }
                Message::Error { id: reply, message } if reply == id => {
                    return Err(Error::Refused(message));
                }
                // Replies to a call whose future was dropped.
                Message::Reply { .. } | Message::Error { .. } => {}
                // A peer must not be able to send an endless stream instead of replying.
                _ if self.waiting.len() >= 2048 => return Err(Error::Closed),
                message => self.waiting.push_back(message),
            }
        }
    }

    /// The next event or reset of a subscription. Dropping the future loses nothing.
    pub async fn next(&mut self) -> Result<Message, Error> {
        if let Some(message) = self.waiting.pop_front() {
            return Ok(message);
        }
        loop {
            match self.receive().await? {
                Message::Reply { .. } | Message::Error { .. } => {}
                message => return Ok(message),
            }
        }
    }

    async fn receive(&mut self) -> Result<Message, Error> {
        let text = self.wire.incoming.recv().await.ok_or(Error::Closed)?;
        serde_json::from_str(&text)
            .map_err(|error| Error::Refused(format!("unexpected message: {error}")))
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn knows_at_once_that_a_daemon_is_gone() {
        assert!(!has_ended(std::process::id()));
        let dir = tempfile::tempdir().unwrap();
        let home = Home {
            config: dir.path().join("config"),
            data: dir.path().join("data"),
        };
        let mut git = std::process::Command::new("git")
            .arg("version")
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let pid = git.id();
        git.wait().unwrap();
        drop(git);
        // It listens, but is another program by now.
        let other = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let endpoint = Endpoint {
            address: other.local_addr().unwrap(),
            token: String::new(),
            pid,
        };
        std::fs::create_dir_all(home.folder()).unwrap();
        std::fs::write(home.endpoint(), serde_json::to_vec(&endpoint).unwrap()).unwrap();
        assert!(matches!(
            tokio::time::timeout(REACH_TIMEOUT, Client::connect(&home)).await,
            Ok(Err(Error::NotRunning))
        ));
    }
}
