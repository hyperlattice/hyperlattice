//! The encrypted stream between two members. The hub carries it without being able to read,
//! change, repeat or reorder any of it. All it can do is cut it.

use crate::client::Error;
use crate::keys::{Identity, NoiseKey, OrganizationId};
use crate::message::{IDLE, MAX_FRAME, send};
use crate::roster::{Invalid, Position};
use futures_util::{Sink, Stream as Frames, StreamExt as _};
use hl_core::MachineId;
use snow::{Builder, HandshakeState, TransportState};
use std::sync::Mutex;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::{Error as WsError, Message as Frame};
use zeroize::Zeroizing;

/// Both sides know the other's key beforehand, from the member list. Neither gets anywhere
/// with someone who does not hold the matching private key.
const PATTERN: &str = "Noise_KK_25519_ChaChaPoly_SHA256";
const TAG: usize = 16;
/// The first byte of every piece says whether the message goes on after it.
const MORE: u8 = 0;
const LAST: u8 = 1;
const PIECE: usize = MAX_FRAME - TAG - 1;
/// Messages that may wait in each direction before the sender has to.
const WAITING: usize = 4;

/// Messages to and from another member. The connection ends when both halves are dropped, or
/// when the other side goes away. Messages already sent still go out.
pub struct Stream {
    pub incoming: mpsc::Receiver<String>,
    pub outgoing: mpsc::Sender<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Side {
    Dialing,
    Answering,
}

pub(crate) struct Peer {
    pub machine: MachineId,
    pub key: NoiseKey,
}

pub(crate) struct Channel<S> {
    socket: WebSocketStream<S>,
    noise: Mutex<TransportState>,
}

impl<S: AsyncRead + AsyncWrite + Unpin + Send + 'static> Channel<S> {
    /// Proves both machines to each other and agrees on fresh keys. Also returns how much of
    /// the member list the other side has seen.
    pub async fn open(
        mut socket: WebSocketStream<S>,
        identity: &Identity,
        organization: OrganizationId,
        peer: &Peer,
        side: Side,
        position: Position,
    ) -> Result<(Self, Position), Error> {
        let mut noise = start(identity, organization, peer, side).map_err(|_| Error::Handshake)?;
        let position = crate::message::text(&position);
        let theirs = match side {
            Side::Dialing => {
                write(&mut noise, &mut socket, &position).await?;
                read(&mut noise, &mut socket).await?
            }
            Side::Answering => {
                let theirs = read(&mut noise, &mut socket).await?;
                write(&mut noise, &mut socket, &position).await?;
                theirs
            }
        };
        let noise = noise.into_transport_mode().map_err(|_| Error::Handshake)?;
        let channel = Self {
            socket,
            noise: Mutex::new(noise),
        };
        Ok((channel, theirs))
    }

    pub async fn send(&mut self, text: &str) -> Result<(), Error> {
        send_text(&self.noise, &mut self.socket, text).await
    }

    pub async fn receive(&mut self, limit: usize) -> Result<String, Error> {
        receive_text(&self.noise, &mut self.socket, limit).await
    }

    /// Carries messages of up to `limit` bytes until either side is done or `ended` is.
    pub fn run(self, limit: usize, ended: impl Future<Output = ()> + Send + 'static) -> Stream {
        let (outgoing, mut queued) = mpsc::channel::<String>(WAITING);
        let (received, incoming) = mpsc::channel(WAITING);
        tokio::spawn(async move {
            let Self { socket, noise } = self;
            let (mut sink, mut stream) = socket.split();
            let sending = async {
                while let Some(text) = queued.recv().await {
                    if send_text(&noise, &mut sink, &text).await.is_err() {
                        return;
                    }
                }
                let _ = send(&mut sink, Frame::Close(None)).await;
            };
            let receiving = async {
                while let Ok(text) = receive_text(&noise, &mut stream, limit).await {
                    if received.send(text).await.is_err() {
                        // Nobody reads here any more, but there may be messages left to send.
                        std::future::pending::<()>().await;
                    }
                }
            };
            tokio::select! {
                () = sending => {}
                () = receiving => {}
                () = ended => {}
            }
        });
        Stream { incoming, outgoing }
    }
}

fn start(
    identity: &Identity,
    organization: OrganizationId,
    peer: &Peer,
    side: Side,
) -> Result<HandshakeState, snow::Error> {
    let (ours, theirs) = (identity.machine(), peer.machine);
    let (dialing, answering) = match side {
        Side::Dialing => (ours, theirs),
        Side::Answering => (theirs, ours),
    };
    // The handshake only succeeds if both sides agree on all of this.
    let prologue = [
        b"hyperlattice stream v1\0".as_slice(),
        &organization.0,
        dialing.0.as_bytes(),
        answering.0.as_bytes(),
    ]
    .concat();
    let builder = Builder::new(PATTERN.parse()?)
        .prologue(&prologue)?
        .local_private_key(identity.noise.as_slice())?
        .remote_public_key(&peer.key.0)?;
    match side {
        Side::Dialing => builder.build_initiator(),
        Side::Answering => builder.build_responder(),
    }
}

async fn write<S>(noise: &mut HandshakeState, socket: &mut S, payload: &str) -> Result<(), Error>
where
    S: Sink<Frame, Error = WsError> + Unpin,
{
    let mut message = vec![0; MAX_FRAME];
    let length = noise
        .write_message(payload.as_bytes(), &mut message)
        .map_err(|_| Error::Handshake)?;
    message.truncate(length);
    send(socket, Frame::binary(message))
        .await
        .map_err(|()| Error::Closed)
}

async fn read<S>(noise: &mut HandshakeState, socket: &mut S) -> Result<Position, Error>
where
    S: Frames<Item = Result<Frame, WsError>> + Unpin,
{
    let message = next_piece(socket).await?;
    let mut payload = vec![0; MAX_FRAME];
    let length = noise
        .read_message(&message, &mut payload)
        .map_err(|_| Error::Handshake)?;
    serde_json::from_slice(&payload[..length]).map_err(|_| Error::Handshake)
}

async fn send_text<S>(
    noise: &Mutex<TransportState>,
    socket: &mut S,
    text: &str,
) -> Result<(), Error>
where
    S: Sink<Frame, Error = WsError> + Unpin,
{
    let mut rest = text.as_bytes();
    loop {
        let (piece, after) = rest.split_at(rest.len().min(PIECE));
        rest = after;
        let mut plain = Zeroizing::new(Vec::with_capacity(piece.len() + 1));
        plain.push(if rest.is_empty() { LAST } else { MORE });
        plain.extend_from_slice(piece);
        let mut message = vec![0; plain.len() + TAG];
        let length = lock(noise)
            .write_message(&plain, &mut message)
            .map_err(|_| Error::Tampered)?;
        message.truncate(length);
        send(socket, Frame::binary(message))
            .await
            .map_err(|()| Error::Closed)?;
        if rest.is_empty() {
            return Ok(());
        }
    }
}

async fn receive_text<S>(
    noise: &Mutex<TransportState>,
    socket: &mut S,
    limit: usize,
) -> Result<String, Error>
where
    S: Frames<Item = Result<Frame, WsError>> + Unpin,
{
    let mut text = Vec::new();
    loop {
        let message = next_piece(socket).await?;
        let mut plain = vec![0; message.len()];
        // Each message only decrypts at its own place in the stream, so this also catches
        // messages that were dropped, repeated or reordered.
        let length = lock(noise)
            .read_message(&message, &mut plain)
            .map_err(|_| Error::Tampered)?;
        let Some((mark, piece)) = plain[..length].split_first() else {
            return Err(Error::Tampered);
        };
        if text.len() + piece.len() > limit {
            return Err(Error::TooLong);
        }
        text.extend_from_slice(piece);
        match *mark {
            LAST => return String::from_utf8(text).map_err(|_| Error::Tampered),
            MORE => {}
            _ => return Err(Error::Tampered),
        }
    }
}

async fn next_piece<S>(socket: &mut S) -> Result<tokio_tungstenite::tungstenite::Bytes, Error>
where
    S: Frames<Item = Result<Frame, WsError>> + Unpin,
{
    loop {
        match tokio::time::timeout(IDLE, socket.next()).await {
            Ok(Some(Ok(Frame::Binary(message)))) => return Ok(message),
            // The hub checks that this side is still there. The library answers.
            Ok(Some(Ok(Frame::Ping(_) | Frame::Pong(_)))) => {}
            // Text is not encrypted, so a stream never contains any.
            Ok(Some(Ok(_))) => return Err(Error::Closed),
            Ok(Some(Err(_)) | None) | Err(_) => return Err(Error::Closed),
        }
    }
}

fn lock(noise: &Mutex<TransportState>) -> std::sync::MutexGuard<'_, TransportState> {
    noise.lock().unwrap_or_else(|error| error.into_inner())
}

/// A list that does not fit the other side's means that one of them was shown a false one.
pub(crate) fn split_view(_: Invalid) -> Error {
    Error::SplitView
}
