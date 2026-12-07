use super::client::CloudError;
use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v2::{ConnectionTo, schema};
use agent_client_protocol::{Agent, Client, Error, Lines};
use futures_util::{SinkExt, StreamExt};
use std::fmt;
use std::io;
use tokio::sync::mpsc::channel;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

pub const DEFAULT_ACP_URL: &str = "wss://api.devin.ai/acp/live";

/// Event-streaming Devin Cloud transport using the ACP WebSocket endpoint.
///
/// This transport is intentionally opt-in: the service documents the endpoint
/// as unstable, while the REST backend remains the compatibility fallback. A
/// streaming run does not close the cloud session when the websocket detaches;
/// lifecycle changes remain explicit REST operations.
#[derive(Clone)]
pub struct DevinAcpClient {
    url: String,
    token: String,
    org_id: Option<String>,
}

impl fmt::Debug for DevinAcpClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DevinAcpClient")
            .field("url", &self.url)
            .field("token", &"<redacted>")
            .field("org_id", &self.org_id)
            .finish()
    }
}

impl DevinAcpClient {
    pub fn new(
        token: impl Into<String>,
        org_id: Option<impl Into<String>>,
    ) -> Result<Self, CloudError> {
        Self::with_url(DEFAULT_ACP_URL, token, org_id)
    }

    pub fn with_url(
        url: impl Into<String>,
        token: impl Into<String>,
        org_id: Option<impl Into<String>>,
    ) -> Result<Self, CloudError> {
        let url = url.into();
        let token = token.into();
        let loopback_ws = url.starts_with("ws://127.0.0.1")
            || url.starts_with("ws://localhost")
            || url.starts_with("ws://[::1]");
        if !(url.starts_with("wss://") || loopback_ws) {
            return Err(CloudError::InvalidConfiguration(
                "Devin ACP URL must use wss",
            ));
        }
        if token.trim().is_empty() {
            return Err(CloudError::InvalidConfiguration("Devin PAT is empty"));
        }
        Ok(Self {
            url,
            token,
            org_id: org_id.map(Into::into),
        })
    }

    /// Reads `DEVIN_PAT`, falling back to `DEVIN_API_KEY` for accounts whose
    /// service keys are allowed on the streaming endpoint. `DEVIN_ORG_ID` is
    /// optional because a PAT can use its default organization.
    pub fn from_env() -> Result<Self, CloudError> {
        let token = std::env::var("DEVIN_PAT")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .or_else(|| {
                std::env::var("DEVIN_API_KEY")
                    .ok()
                    .filter(|value| !value.trim().is_empty())
            })
            .ok_or(CloudError::InvalidConfiguration("DEVIN_PAT is not set"))?;
        let org_id = std::env::var("DEVIN_ORG_ID")
            .ok()
            .filter(|value| !value.trim().is_empty());
        let url = std::env::var("DEVIN_ACP_URL")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_ACP_URL.to_owned());
        Self::with_url(url, token, org_id)
    }

    /// Starts a cloud session, sends its first prompt, and invokes `on_event`
    /// as websocket updates arrive until the first active/idle turn boundary.
    /// The cloud session is left running/available after the websocket detaches.
    pub async fn stream_prompt<F>(
        &self,
        prompt: &str,
        on_event: F,
    ) -> Result<AcpPromptOutcome, CloudError>
    where
        F: FnMut(AcpStreamEvent),
    {
        let mut request = self
            .url
            .as_str()
            .into_client_request()
            .map_err(|_| CloudError::InvalidConfiguration("invalid Devin ACP URL"))?;
        request.headers_mut().insert(
            "Authorization",
            format!("Bearer {}", self.token).parse().map_err(|_| {
                CloudError::InvalidConfiguration("Devin PAT cannot be used in a header")
            })?,
        );
        let (websocket, _) = tokio_tungstenite::connect_async(request)
            .await
            .map_err(|_| CloudError::Transport("could not connect to the Devin ACP endpoint"))?;
        let (write, read) = websocket.split();
        let outgoing = write
            .sink_map_err(io::Error::other)
            .with(|line: String| async move {
                Ok::<_, io::Error>(Message::Text(line.trim_end().into()))
            });
        let incoming = read.filter_map(|frame| async move {
            match frame {
                Ok(Message::Text(text)) => Some(Ok(text.to_string())),
                Err(error) => Some(Err(io::Error::other(error))),
                _ => None,
            }
        });
        let (update_tx, mut update_rx) = channel(128);
        let org_id = self.org_id.clone();
        let prompt = prompt.to_owned();
        let mut on_event = on_event;

        let (session_id, events, stop_reason) = Client
            .v2()
            .on_receive_notification(
                async move |notification: schema::UpdateSessionNotification,
                            _cx: ConnectionTo<Agent>| {
                    update_tx
                        .send(notification)
                        .await
                        .map_err(Error::into_internal_error)
                },
                agent_client_protocol::on_receive_notification!(),
            )
            .connect_with(Lines::new(outgoing, incoming), async move |cx| {
                cx.send_request(schema::InitializeRequest::new(
                    ProtocolVersion::V2,
                    schema::Implementation::new("hyperlattice", env!("CARGO_PKG_VERSION")),
                ))
                .block_task()
                .await?;

                let mut new_session = schema::NewSessionRequest::new("/");
                if let Some(org_id) = org_id {
                    let mut meta = serde_json::Map::new();
                    meta.insert("cognition.ai/orgId".to_owned(), org_id.into());
                    new_session = new_session.meta(meta);
                }
                let opened = cx
                    .build_session_from(new_session)
                    .start_session()
                    .block_task()
                    .await?;
                let session = opened.session;
                let session_id = session.session_id().to_string();
                session.send_prompt(prompt).block_task().await?;

                let mut events = 0usize;
                let mut stop_reason = None;
                let mut observed_active = false;
                while let Some(notification) = update_rx.recv().await {
                    if notification.session_id.to_string() != session_id {
                        continue;
                    }
                    if let Some(event) = AcpStreamEvent::from_update(notification.update) {
                        let mut terminal = false;
                        if let AcpStreamEvent::State(state) = &event {
                            match state {
                                AcpStreamState::Idle {
                                    stop_reason: reason,
                                } if observed_active => {
                                    stop_reason = Some(reason.clone());
                                    terminal = true;
                                }
                                AcpStreamState::Idle { .. } => {}
                                _ => observed_active = true,
                            }
                        } else if !matches!(event, AcpStreamEvent::UserText(_)) {
                            observed_active = true;
                        }
                        events = events.saturating_add(1);
                        on_event(event);
                        if terminal {
                            break;
                        }
                    }
                }
                Ok((Some(session_id), events, stop_reason))
            })
            .await
            .map_err(|_| CloudError::Transport("Devin ACP streaming session failed"))?;

        let session_id = session_id.ok_or(CloudError::InvalidResponse(
            "Devin ACP session did not return a session id",
        ))?;
        let stop_reason = stop_reason.ok_or(CloudError::InvalidResponse(
            "Devin ACP stream ended before the turn completed",
        ))?;
        Ok(AcpPromptOutcome {
            session_id,
            events,
            stop_reason,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AcpPromptOutcome {
    pub session_id: String,
    pub events: usize,
    pub stop_reason: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AcpStreamEvent {
    AgentText(String),
    AgentThought(String),
    UserText(String),
    State(AcpStreamState),
}

impl AcpStreamEvent {
    fn from_update(update: schema::SessionUpdate) -> Option<Self> {
        match update {
            schema::SessionUpdate::AgentMessageChunk(chunk) => {
                text_block(chunk.content).map(Self::AgentText)
            }
            schema::SessionUpdate::AgentThoughtChunk(chunk) => {
                text_block(chunk.content).map(Self::AgentThought)
            }
            schema::SessionUpdate::UserMessageChunk(chunk) => {
                text_block(chunk.content).map(Self::UserText)
            }
            schema::SessionUpdate::StateUpdate(state) => {
                Some(Self::State(AcpStreamState::from(state)))
            }
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AcpStreamState {
    Running,
    Idle { stop_reason: String },
    RequiresAction,
    Unknown,
    Other,
}

impl From<schema::StateUpdate> for AcpStreamState {
    fn from(state: schema::StateUpdate) -> Self {
        match state {
            schema::StateUpdate::Running(_) => Self::Running,
            schema::StateUpdate::Idle(idle) => Self::Idle {
                stop_reason: idle
                    .stop_reason
                    .as_ref()
                    .map(stop_reason_name)
                    .unwrap_or("unknown")
                    .to_owned(),
            },
            schema::StateUpdate::RequiresAction(_) => Self::RequiresAction,
            schema::StateUpdate::Unknown(_) => Self::Unknown,
            schema::StateUpdate::Other(_) => Self::Other,
            _ => Self::Other,
        }
    }
}

fn stop_reason_name(reason: &schema::StopReason) -> &'static str {
    match reason {
        schema::StopReason::EndTurn => "end_turn",
        schema::StopReason::MaxTokens => "max_tokens",
        schema::StopReason::MaxTurnRequests => "max_turn_requests",
        schema::StopReason::Refusal => "refusal",
        schema::StopReason::Cancelled => "cancelled",
        schema::StopReason::Error(_) => "error",
        _ => "unknown",
    }
}

fn text_block(content: schema::ContentBlock) -> Option<String> {
    match content {
        schema::ContentBlock::Text(text) => Some(text.text),
        _ => None,
    }
}
