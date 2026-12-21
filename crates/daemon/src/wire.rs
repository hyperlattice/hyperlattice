//! A two-way stream of JSON messages, whatever carries it.
//!
//! Clients on this machine, peers on a private network, and peers behind a hub all speak the
//! same protocol. Everything above this module only sees a `Wire`.

use futures_util::{SinkExt as _, StreamExt as _};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message as Frame;

/// Messages that may wait in each direction before the sender has to.
const WAITING: usize = 64;

/// The connection ends when either side is dropped. Messages already sent still go out.
pub struct Wire {
    pub incoming: mpsc::Receiver<String>,
    pub outgoing: mpsc::Sender<String>,
}

impl Wire {
    /// Two ends of one connection.
    pub fn pair() -> (Self, Self) {
        let (left, from_left) = mpsc::channel(WAITING);
        let (right, from_right) = mpsc::channel(WAITING);
        let ours = Self {
            incoming: from_right,
            outgoing: left,
        };
        let theirs = Self {
            incoming: from_left,
            outgoing: right,
        };
        (ours, theirs)
    }

    pub fn over<S>(socket: WebSocketStream<S>) -> Self
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let (ours, mut theirs) = Self::pair();
        let (mut sink, mut stream) = socket.split();
        // Two tasks, so that a full buffer in one direction cannot block the other.
        let received = theirs.outgoing;
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    () = received.closed() => return,
                    frame = stream.next() => match frame {
                        Some(Ok(Frame::Text(text))) => {
                            if received.send(text.as_str().to_owned()).await.is_err() {
                                return;
                            }
                        }
                        Some(Ok(Frame::Close(_)) | Err(_)) | None => return,
                        Some(Ok(_)) => {}
                    }
                }
            }
        });
        tokio::spawn(async move {
            while let Some(text) = theirs.incoming.recv().await {
                if sink.send(Frame::text(text)).await.is_err() {
                    return;
                }
            }
            let _ = sink.close().await;
        });
        ours
    }
}
