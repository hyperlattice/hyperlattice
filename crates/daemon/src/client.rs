//! Talks to a running daemon.

use crate::protocol::{Call, Endpoint, Greeting, Message, Request, VERSION};
use crate::server::Home;
use futures_util::{SinkExt as _, StreamExt as _};
use serde::de::DeserializeOwned;
use std::collections::VecDeque;
use std::fmt;
use std::time::Duration;
use tokio::net::TcpStream;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message as Frame;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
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
    socket: WebSocketStream<TcpStream>,
    next: u64,
    /// Events and resets that arrived while waiting for a reply.
    waiting: VecDeque<Message>,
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
        let endpoint: Endpoint = std::fs::read(home.endpoint())
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .ok_or(Error::NotRunning)?;
        tokio::time::timeout(CONNECT_TIMEOUT, Self::open(endpoint))
            .await
            .map_err(|_| Error::NotRunning)?
    }

    async fn open(endpoint: Endpoint) -> Result<(Self, u32), Error> {
        // A crash leaves the endpoint file behind, and another program may own the port now.
        // It fails the handshake below.
        let stream = TcpStream::connect(endpoint.address)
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
        let mut client = Self {
            socket,
            next: 1,
            waiting: VecDeque::new(),
        };
        let greeting: Greeting = client
            .call(Call::Hello {
                token: endpoint.token,
            })
            .await?;
        Ok((client, greeting.protocol))
    }

    /// Sends one request and waits for its reply. `Call` documents each reply's type.
    pub async fn call<T: DeserializeOwned>(&mut self, call: Call) -> Result<T, Error> {
        let id = self.next;
        self.next += 1;
        let text = serde_json::to_string(&Request { id, call })
            .map_err(|error| Error::Refused(error.to_string()))?;
        self.socket
            .send(Frame::text(text))
            .await
            .map_err(|_| Error::Closed)?;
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
        loop {
            match self.socket.next().await {
                Some(Ok(Frame::Text(text))) => {
                    return serde_json::from_str(&text)
                        .map_err(|error| Error::Refused(format!("unexpected message: {error}")));
                }
                Some(Ok(Frame::Close(_)) | Err(_)) | None => return Err(Error::Closed),
                Some(Ok(_)) => {}
            }
        }
    }
}
