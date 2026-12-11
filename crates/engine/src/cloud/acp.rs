use super::client::{CloudError, CloudStreamPromptState, CloudStreamSession};
use agent_client_protocol::schema::{MaybeUndefined, ProtocolVersion};
use agent_client_protocol::v2::{ConnectionTo, schema};
use agent_client_protocol::{Agent, Client, ConnectTo, Error, Lines};
use futures_util::{SinkExt, StreamExt};
use std::fmt;
use std::io;
use std::sync::Arc;
use tokio::sync::mpsc::channel;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::{Message, protocol::WebSocketConfig};

pub const DEFAULT_ACP_URL: &str = "wss://api.devin.ai/acp/live";

const ACP_READ_BUFFER_SIZE: usize = 16 * 1024;
const ACP_WRITE_BUFFER_SIZE: usize = 16 * 1024;
const ACP_MAX_WRITE_BUFFER_SIZE: usize = 1024 * 1024;
const ACP_MAX_MESSAGE_SIZE: usize = 4 * 1024 * 1024;
const ACP_MAX_FRAME_SIZE: usize = 1024 * 1024;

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

fn is_loopback_ws_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("ws://") else {
        return false;
    };
    let authority = rest.split('/').next().unwrap_or_default();
    let authority = authority.rsplit('@').next().unwrap_or_default();
    let host = if let Some(bracketed) = authority.strip_prefix('[') {
        bracketed.split(']').next().unwrap_or_default()
    } else {
        authority.split(':').next().unwrap_or_default()
    };
    host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" || host == "::1"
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
        let loopback_ws = is_loopback_ws_url(&url);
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

    async fn connect_transport(&self) -> Result<impl ConnectTo<Client>, CloudError> {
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
        let config = WebSocketConfig::default()
            .read_buffer_size(ACP_READ_BUFFER_SIZE)
            .write_buffer_size(ACP_WRITE_BUFFER_SIZE)
            .max_write_buffer_size(ACP_MAX_WRITE_BUFFER_SIZE)
            .max_message_size(Some(ACP_MAX_MESSAGE_SIZE))
            .max_frame_size(Some(ACP_MAX_FRAME_SIZE));
        let (websocket, _) =
            tokio_tungstenite::connect_async_with_config(request, Some(config), false)
                .await
                .map_err(|_| {
                    CloudError::Transport("could not connect to the Devin ACP endpoint")
                })?;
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
        Ok(Lines::new(outgoing, incoming))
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
        F: FnMut(AcpStreamEvent) + Send + 'static,
    {
        let mut on_event = on_event;
        let parent_session = std::sync::Arc::new(std::sync::Mutex::new(None::<String>));
        let observed_parent = std::sync::Arc::clone(&parent_session);
        let mut outcomes = self
            .stream_prompt_batch_inner(
                vec![AcpPromptSubmission::new(prompt)],
                move |event| {
                    let is_parent = parent_session
                        .lock()
                        .map(|parent| parent.as_deref() == Some(&*event.session_id))
                        .unwrap_or(false);
                    if is_parent {
                        on_event(event.event);
                    }
                },
                Some(observed_parent),
            )
            .await?;
        Ok(outcomes.remove(0))
    }

    /// Resumes existing sessions, submits one follow-up prompt to each, and
    /// multiplexes their resulting turns over one websocket. Resume uses no
    /// history replay; only output emitted after attachment is projected.
    pub async fn stream_steered_prompts<F>(
        &self,
        prompts: Vec<(String, String)>,
        on_event: F,
    ) -> Result<Vec<AcpPromptOutcome>, CloudError>
    where
        F: FnMut(AcpSessionEvent) + Send + 'static,
    {
        let prompts = prompts
            .into_iter()
            .map(|(session_id, prompt)| (session_id, AcpPromptSubmission::new(prompt)))
            .collect();
        self.stream_steered_prompt_submissions(prompts, on_event)
            .await
    }

    /// Variant of [`Self::stream_steered_prompts`] that can carry an ACP
    /// idempotency key for each prompt. Use
    /// [`AcpPromptSubmission::retry_with_idempotency_key`] when retrying a
    /// submission whose first response may have been lost; deduplicated retries
    /// complete at acceptance because they are not guaranteed to echo or start
    /// another turn on this connection.
    pub async fn stream_steered_prompt_submissions<F>(
        &self,
        prompts: Vec<(String, AcpPromptSubmission)>,
        on_event: F,
    ) -> Result<Vec<AcpPromptOutcome>, CloudError>
    where
        F: FnMut(AcpSessionEvent) + Send + 'static,
    {
        for (_, submission) in &prompts {
            submission.validate()?;
        }
        if prompts.is_empty() {
            return Ok(Vec::new());
        }
        let mut unique_sessions = std::collections::HashSet::new();
        if !prompts
            .iter()
            .all(|(session_id, _)| unique_sessions.insert(session_id))
        {
            return Err(CloudError::InvalidConfiguration(
                "streamed follow-up prompts require unique session ids",
            ));
        }
        let transport = self.connect_transport().await?;
        let (completion_tx, mut completion_rx) = channel(prompts.len());
        let setup_completion_tx = completion_tx.clone();
        let expected_sessions = std::sync::Arc::new(std::sync::Mutex::new(
            std::collections::HashSet::<String>::new(),
        ));
        let processor = std::sync::Arc::new(std::sync::Mutex::new(AcpStreamProcessor::new(
            on_event,
            std::sync::Arc::clone(&expected_sessions),
        )));
        if let Ok(mut processor_guard) = processor.lock() {
            for (session_id, _) in &prompts {
                processor_guard.require_user_completion(session_id);
            }
        }
        let prompt_processor = std::sync::Arc::clone(&processor);

        let (session_ids, mut completions, setup_error) = Client
            .v2()
            .on_receive_notification(
                async move |notification: schema::UpdateSessionNotification,
                            _cx: ConnectionTo<Agent>| {
                    let completion = processor
                        .lock()
                        .map_err(|_| {
                            Error::into_internal_error(io::Error::other(
                                "ACP event processor poisoned",
                            ))
                        })?
                        .handle(notification);
                    if let Some(completion) = completion {
                        completion_tx
                            .send(completion)
                            .await
                            .map_err(Error::into_internal_error)?;
                    }
                    Ok(())
                },
                agent_client_protocol::on_receive_notification!(),
            )
            .connect_with(transport, async move |cx| {
                cx.send_request(schema::InitializeRequest::new(
                    ProtocolVersion::V2,
                    schema::Implementation::new("hyperlattice", env!("CARGO_PKG_VERSION")),
                ))
                .block_task()
                .await?;

                let prompt_count = prompts.len();
                let session_states =
                    std::sync::Arc::new(std::sync::Mutex::new(vec![
                        None::<CloudStreamSession>;
                        prompt_count
                    ]));
                let mut setup_tasks = futures_util::stream::FuturesUnordered::new();
                for (index, (requested_id, prompt)) in prompts.into_iter().enumerate() {
                    let cx = cx.clone();
                    let expected_sessions = std::sync::Arc::clone(&expected_sessions);
                    let session_states = std::sync::Arc::clone(&session_states);
                    let prompt_processor = std::sync::Arc::clone(&prompt_processor);
                    let setup_completion_tx = setup_completion_tx.clone();
                    setup_tasks.push(async move {
                        let opened = cx
                            .resume_session(requested_id.as_str(), "/")
                            .start_session()
                            .block_task()
                            .await
                            .map_err(|error| (index, error))?;
                        let session = opened.session;
                        let session_id = session.session_id().to_string();
                        if let Ok(mut processor) = prompt_processor.lock() {
                            processor.require_user_completion(&session_id);
                        }
                        if let Ok(mut expected_sessions) = expected_sessions.lock() {
                            expected_sessions.insert(session_id.clone());
                        }
                        if let Ok(mut states) = session_states.lock() {
                            states[index] = Some(CloudStreamSession {
                                prompt_index: index,
                                session_id: session_id.clone(),
                                prompt_state: CloudStreamPromptState::Unconfirmed,
                            });
                        }
                        let acceptance_only = prompt.acceptance_only;
                        let prompt_key = prompt.send_key();
                        let prompt_request = if let Some(key) = prompt_key {
                            session.send_prompt_blocks_with_key(vec![prompt.prompt.into()], key)
                        } else {
                            session.send_prompt(prompt.prompt)
                        };
                        match prompt_request.block_task().await {
                            Ok(response) => {
                                if acceptance_only {
                                    let _ = setup_completion_tx
                                        .send((
                                            session_id.clone(),
                                            "accepted_unobserved".to_owned(),
                                            0,
                                        ))
                                        .await;
                                } else {
                                    let deferred_completion =
                                        if let Ok(mut processor) = prompt_processor.lock() {
                                            processor.arm_user_completion(
                                                &session_id,
                                                &response.message_id.0,
                                            )
                                        } else {
                                            None
                                        };
                                    if let Some((stop_reason, events)) = deferred_completion {
                                        let _ = setup_completion_tx
                                            .send((session_id.clone(), stop_reason, events))
                                            .await;
                                    }
                                }
                                if let Ok(mut states) = session_states.lock()
                                    && let Some(started) =
                                        states.get_mut(index).and_then(Option::as_mut)
                                {
                                    started.prompt_state = CloudStreamPromptState::Accepted;
                                }
                                Ok((index, session_id))
                            }
                            Err(error) => {
                                if let Ok(mut states) = session_states.lock()
                                    && let Some(started) =
                                        states.get_mut(index).and_then(Option::as_mut)
                                {
                                    started.prompt_state =
                                        if agent_client_protocol::is_incoming_transport_closed(
                                            &error,
                                        ) || agent_client_protocol::is_connection_terminated(
                                            &error,
                                        ) {
                                            CloudStreamPromptState::Unconfirmed
                                        } else {
                                            CloudStreamPromptState::Rejected
                                        };
                                }
                                Err((index, error))
                            }
                        }
                    });
                }

                let mut setup_error = None;
                while let Some(result) = setup_tasks.next().await {
                    if let Err((index, error)) = result {
                        setup_error.get_or_insert((index, error.to_string()));
                    }
                }
                let session_ids = session_states
                    .lock()
                    .map(|states| states.iter().flatten().cloned().collect::<Vec<_>>())
                    .unwrap_or_default();
                if let Some((index, message)) = setup_error {
                    return Ok((
                        session_ids,
                        std::collections::HashMap::new(),
                        Some((index, message)),
                    ));
                }

                let mut remaining: std::collections::HashSet<_> = session_ids
                    .iter()
                    .map(|started| started.session_id.clone())
                    .collect();
                let mut completions = std::collections::HashMap::new();
                while !remaining.is_empty() {
                    let completion = tokio::select! {
                        _ = cx.incoming_closed() => None,
                        completion = completion_rx.recv() => completion,
                    };
                    let Some((session_id, stop_reason, events)) = completion else {
                        break;
                    };
                    if remaining.remove(&session_id) {
                        completions.insert(session_id, (stop_reason, events));
                    }
                }
                Ok((session_ids, completions, None))
            })
            .await
            .map_err(|_| CloudError::Transport("Devin ACP steering stream failed"))?;

        if let Some((_, message)) = setup_error {
            return Err(CloudError::Stream {
                message,
                started_sessions: session_ids,
            });
        }
        let mut outcomes = Vec::new();
        for started in &session_ids {
            let Some((stop_reason, events)) = completions.remove(&started.session_id) else {
                return Err(CloudError::Stream {
                    message: "stream ended before every steered turn completed".to_owned(),
                    started_sessions: session_ids,
                });
            };
            outcomes.push(AcpPromptOutcome {
                session_id: started.session_id.clone(),
                events,
                stop_reason,
            });
        }
        Ok(outcomes)
    }

    /// Resumes existing cloud sessions over one websocket and streams updates
    /// until each session reaches an idle boundary. Resume synchronizes the
    /// current foreground state without replaying conversation history, so
    /// event counts cover only updates observed after this attachment.
    pub async fn stream_resumed_sessions<F>(
        &self,
        session_ids: Vec<String>,
        on_event: F,
    ) -> Result<Vec<AcpPromptOutcome>, CloudError>
    where
        F: FnMut(AcpSessionEvent) + Send + 'static,
    {
        if session_ids.is_empty() {
            return Ok(Vec::new());
        }
        let transport = self.connect_transport().await?;
        let (completion_tx, mut completion_rx) = channel(session_ids.len());
        let expected_sessions = std::sync::Arc::new(std::sync::Mutex::new(
            session_ids
                .iter()
                .cloned()
                .collect::<std::collections::HashSet<_>>(),
        ));
        let processor = std::sync::Arc::new(std::sync::Mutex::new(AcpStreamProcessor::new(
            on_event,
            std::sync::Arc::clone(&expected_sessions),
        )));
        if let Ok(mut processor_guard) = processor.lock() {
            for session_id in &session_ids {
                processor_guard.active.insert(session_id.as_str().into());
            }
        }

        let requested_ids = session_ids.clone();
        let mut completions = Client
            .v2()
            .on_receive_notification(
                async move |notification: schema::UpdateSessionNotification,
                            _cx: ConnectionTo<Agent>| {
                    let completion = processor
                        .lock()
                        .map_err(|_| {
                            Error::into_internal_error(io::Error::other(
                                "ACP event processor poisoned",
                            ))
                        })?
                        .handle(notification);
                    if let Some(completion) = completion {
                        completion_tx
                            .send(completion)
                            .await
                            .map_err(Error::into_internal_error)?;
                    }
                    Ok(())
                },
                agent_client_protocol::on_receive_notification!(),
            )
            .connect_with(transport, async move |cx| {
                cx.send_request(schema::InitializeRequest::new(
                    ProtocolVersion::V2,
                    schema::Implementation::new("hyperlattice", env!("CARGO_PKG_VERSION")),
                ))
                .block_task()
                .await?;

                let mut resume_requests = Vec::new();
                for session_id in &requested_ids {
                    resume_requests
                        .push(cx.resume_session(session_id.as_str(), "/").start_session());
                }
                for request in resume_requests {
                    request.block_task().await?;
                }

                let mut remaining: std::collections::HashSet<_> =
                    requested_ids.iter().cloned().collect();
                let mut completions = std::collections::HashMap::new();
                while !remaining.is_empty() {
                    let completion = tokio::select! {
                        _ = cx.incoming_closed() => None,
                        completion = completion_rx.recv() => completion,
                    };
                    let Some((session_id, stop_reason, events)) = completion else {
                        break;
                    };
                    if remaining.remove(&session_id) {
                        completions.insert(session_id, (stop_reason, events));
                    }
                }
                Ok(completions)
            })
            .await
            .map_err(|_| CloudError::Transport("Devin ACP resume stream failed"))?;

        let mut outcomes = Vec::new();
        for session_id in session_ids {
            let Some((stop_reason, events)) = completions.remove(&session_id) else {
                return Err(CloudError::InvalidResponse(
                    "Devin ACP resume stream ended before every session synchronized",
                ));
            };
            outcomes.push(AcpPromptOutcome {
                session_id,
                events,
                stop_reason,
            });
        }
        Ok(outcomes)
    }

    /// Checks session liveness and foreground state over one websocket without
    /// resuming workers or replaying transcript history. Every input receives
    /// an outcome so one missing worker does not hide the rest of the fleet.
    pub async fn stream_session_statuses(
        &self,
        session_ids: Vec<String>,
    ) -> Result<Vec<AcpSessionStatusOutcome>, CloudError> {
        if session_ids.is_empty() {
            return Ok(Vec::new());
        }
        let transport = self.connect_transport().await?;
        Client
            .v2()
            .on_receive_notification(
                async move |_notification: schema::UpdateSessionNotification,
                            _cx: ConnectionTo<Agent>| { Ok(()) },
                agent_client_protocol::on_receive_notification!(),
            )
            .connect_with(transport, async move |cx| {
                cx.send_request(schema::InitializeRequest::new(
                    ProtocolVersion::V2,
                    schema::Implementation::new("hyperlattice", env!("CARGO_PKG_VERSION")),
                ))
                .block_task()
                .await?;

                let session_count = session_ids.len();
                let mut tasks = futures_util::stream::FuturesUnordered::new();
                for (index, requested_id) in session_ids.into_iter().enumerate() {
                    let cx = cx.clone();
                    tasks.push(async move {
                        let outcome = match cx
                            .send_request(schema::SessionStatusRequest::new(requested_id.as_str()))
                            .block_task()
                            .await
                        {
                            Ok(response) => AcpSessionStatusOutcome {
                                session_id: requested_id,
                                status: response.status.into(),
                                foreground_state: response.state.map(AcpStreamState::from),
                                error: None,
                            },
                            Err(error) => AcpSessionStatusOutcome {
                                session_id: requested_id,
                                status: AcpSessionStatus::Unknown,
                                foreground_state: None,
                                error: Some(error.to_string()),
                            },
                        };
                        (index, outcome)
                    });
                }

                let mut outcomes = vec![
                    AcpSessionStatusOutcome {
                        session_id: String::new(),
                        status: AcpSessionStatus::Unknown,
                        foreground_state: None,
                        error: Some("status task did not finish".to_owned()),
                    };
                    session_count
                ];
                while let Some((index, outcome)) = tasks.next().await {
                    outcomes[index] = outcome;
                }
                Ok(outcomes)
            })
            .await
            .map_err(|_| CloudError::Transport("Devin ACP status stream failed"))
    }

    /// Resumes existing sessions over one websocket and asks each to cancel
    /// its current foreground work with `session/cancel`. Every input receives
    /// an outcome so one missing worker does not hide successful cancellation
    /// of the rest of the fleet.
    pub async fn cancel_active_sessions(
        &self,
        session_ids: Vec<String>,
    ) -> Result<Vec<AcpCancellationOutcome>, CloudError> {
        if session_ids.is_empty() {
            return Ok(Vec::new());
        }
        let transport = self.connect_transport().await?;
        Client
            .v2()
            .on_receive_notification(
                async move |_notification: schema::UpdateSessionNotification,
                            _cx: ConnectionTo<Agent>| { Ok(()) },
                agent_client_protocol::on_receive_notification!(),
            )
            .connect_with(transport, async move |cx| {
                cx.send_request(schema::InitializeRequest::new(
                    ProtocolVersion::V2,
                    schema::Implementation::new("hyperlattice", env!("CARGO_PKG_VERSION")),
                ))
                .block_task()
                .await?;

                let session_count = session_ids.len();
                let mut tasks = futures_util::stream::FuturesUnordered::new();
                for (index, requested_id) in session_ids.into_iter().enumerate() {
                    let cx = cx.clone();
                    tasks.push(async move {
                        let opened = match cx
                            .resume_session(requested_id.as_str(), "/")
                            .start_session()
                            .block_task()
                            .await
                        {
                            Ok(opened) => opened,
                            Err(error) => {
                                return (
                                    index,
                                    AcpCancellationOutcome {
                                        session_id: requested_id,
                                        cancelled: false,
                                        error: Some(error.to_string()),
                                    },
                                );
                            }
                        };
                        let session = opened.session;
                        let session_id = session.session_id().to_string();
                        let error = session
                            .cancel_active_work()
                            .err()
                            .map(|error| error.to_string());
                        (
                            index,
                            AcpCancellationOutcome {
                                session_id,
                                cancelled: error.is_none(),
                                error,
                            },
                        )
                    });
                }

                let mut outcomes = vec![
                    AcpCancellationOutcome {
                        session_id: String::new(),
                        cancelled: false,
                        error: Some("cancellation task did not finish".to_owned()),
                    };
                    session_count
                ];
                while let Some((index, outcome)) = tasks.next().await {
                    outcomes[index] = outcome;
                }
                if let Some(flush_session) = outcomes
                    .iter()
                    .find(|outcome| outcome.cancelled)
                    .map(|outcome| outcome.session_id.clone())
                {
                    // Cancellation is a notification, so queueing it locally is
                    // not proof that the websocket writer transmitted it before
                    // this connection closes. Awaiting any later ordered request
                    // is a flush barrier; even an unsupported-method error proves
                    // the peer received the bytes after the cancellation frames.
                    let _ = tokio::time::timeout(
                        std::time::Duration::from_secs(5),
                        cx.send_request(schema::SessionStatusRequest::new(flush_session))
                            .block_task(),
                    )
                    .await;
                }
                Ok(outcomes)
            })
            .await
            .map_err(|_| CloudError::Transport("Devin ACP cancellation stream failed"))
    }

    /// Starts several cloud sessions over one websocket and streams all of
    /// their updates concurrently. Multiplexing the fleet on one connection
    /// avoids one websocket or repeated REST polling loop per worker. Events
    /// are processed while additional sessions are still being started, so a
    /// fast worker cannot back up the bounded protocol queue behind slow setup.
    pub async fn stream_prompt_batch<F>(
        &self,
        prompts: Vec<String>,
        on_event: F,
    ) -> Result<Vec<AcpPromptOutcome>, CloudError>
    where
        F: FnMut(AcpSessionEvent) + Send + 'static,
    {
        self.stream_prompt_batch_inner(
            prompts.into_iter().map(AcpPromptSubmission::new).collect(),
            on_event,
            None,
        )
        .await
    }

    async fn stream_prompt_batch_inner<F>(
        &self,
        prompts: Vec<AcpPromptSubmission>,
        on_event: F,
        created_session: Option<std::sync::Arc<std::sync::Mutex<Option<String>>>>,
    ) -> Result<Vec<AcpPromptOutcome>, CloudError>
    where
        F: FnMut(AcpSessionEvent) + Send + 'static,
    {
        if prompts.is_empty() {
            return Ok(Vec::new());
        }
        for submission in &prompts {
            submission.validate()?;
        }
        let transport = self.connect_transport().await?;
        let (completion_tx, mut completion_rx) = channel(prompts.len());
        let expected_sessions = std::sync::Arc::new(std::sync::Mutex::new(
            std::collections::HashSet::<String>::new(),
        ));
        let processor = std::sync::Arc::new(std::sync::Mutex::new(AcpStreamProcessor::new(
            on_event,
            std::sync::Arc::clone(&expected_sessions),
        )));

        let org_id = self.org_id.clone();
        let started_sessions =
            std::sync::Arc::new(std::sync::Mutex::new(vec![None; prompts.len()]));
        let session_states = std::sync::Arc::clone(&started_sessions);
        let (session_ids, mut completions, setup_error) = Client
            .v2()
            .on_receive_notification(
                async move |notification: schema::UpdateSessionNotification,
                            _cx: ConnectionTo<Agent>| {
                    let completion = processor
                        .lock()
                        .map_err(|_| {
                            Error::into_internal_error(io::Error::other(
                                "ACP event processor poisoned",
                            ))
                        })?
                        .handle(notification);
                    if let Some(completion) = completion {
                        completion_tx
                            .send(completion)
                            .await
                            .map_err(Error::into_internal_error)?;
                    }
                    Ok(())
                },
                agent_client_protocol::on_receive_notification!(),
            )
            .connect_with(transport, async move |cx| {
                cx.send_request(schema::InitializeRequest::new(
                    ProtocolVersion::V2,
                    schema::Implementation::new("hyperlattice", env!("CARGO_PKG_VERSION")),
                ))
                .block_task()
                .await?;

                let mut setup_tasks = futures_util::stream::FuturesUnordered::new();
                for (index, prompt) in prompts.into_iter().enumerate() {
                    let mut new_session = schema::NewSessionRequest::new("/");
                    if let Some(org_id) = &org_id {
                        let mut meta = serde_json::Map::new();
                        meta.insert("cognition.ai/orgId".to_owned(), org_id.clone().into());
                        new_session = new_session.meta(meta);
                    }
                    let cx = cx.clone();
                    let expected_sessions = std::sync::Arc::clone(&expected_sessions);
                    let created_session = created_session.clone();
                    let session_states = std::sync::Arc::clone(&session_states);
                    setup_tasks.push(async move {
                        let opened = cx
                            .build_session_from(new_session)
                            .start_session()
                            .block_task()
                            .await
                            .map_err(|error| (index, error))?;
                        let session = opened.session;
                        let session_id = session.session_id().to_string();
                        if let Some(created_session) = &created_session
                            && let Ok(mut created_session) = created_session.lock()
                        {
                            *created_session = Some(session_id.clone());
                        }
                        if let Ok(mut expected_sessions) = expected_sessions.lock() {
                            expected_sessions.insert(session_id.clone());
                        }
                        if let Ok(mut states) = session_states.lock() {
                            states[index] = Some(CloudStreamSession {
                                prompt_index: index,
                                session_id: session_id.clone(),
                                prompt_state: CloudStreamPromptState::Unconfirmed,
                            });
                        }
                        let prompt_key = prompt.send_key();
                        let prompt_request = if let Some(key) = prompt_key {
                            session.send_prompt_blocks_with_key(vec![prompt.prompt.into()], key)
                        } else {
                            session.send_prompt(prompt.prompt)
                        };
                        match prompt_request.block_task().await {
                            Ok(_) => {
                                if let Ok(mut states) = session_states.lock()
                                    && let Some(started) =
                                        states.get_mut(index).and_then(Option::as_mut)
                                {
                                    started.prompt_state = CloudStreamPromptState::Accepted;
                                }
                                Ok((index, session_id))
                            }
                            Err(error) => {
                                if let Ok(mut states) = session_states.lock()
                                    && let Some(started) =
                                        states.get_mut(index).and_then(Option::as_mut)
                                {
                                    started.prompt_state =
                                        if agent_client_protocol::is_incoming_transport_closed(
                                            &error,
                                        ) || agent_client_protocol::is_connection_terminated(
                                            &error,
                                        ) {
                                            CloudStreamPromptState::Unconfirmed
                                        } else {
                                            CloudStreamPromptState::Rejected
                                        };
                                }
                                Err((index, error))
                            }
                        }
                    });
                }

                let mut setup_error = None;
                while let Some(result) = setup_tasks.next().await {
                    if let Err((index, error)) = result {
                        setup_error.get_or_insert((index, error.to_string()));
                    }
                }
                let session_ids = session_states
                    .lock()
                    .map(|states| states.iter().flatten().cloned().collect::<Vec<_>>())
                    .unwrap_or_default();

                if let Some((index, message)) = setup_error {
                    return Ok((
                        session_ids,
                        std::collections::HashMap::new(),
                        Some((index, message)),
                    ));
                }

                let mut remaining: std::collections::HashSet<_> = session_ids
                    .iter()
                    .map(|started| started.session_id.clone())
                    .collect();
                let mut completions = std::collections::HashMap::new();
                while !remaining.is_empty() {
                    let completion = tokio::select! {
                        _ = cx.incoming_closed() => None,
                        completion = completion_rx.recv() => completion,
                    };
                    let Some((session_id, stop_reason, events)) = completion else {
                        break;
                    };
                    if remaining.remove(&session_id) {
                        completions.insert(session_id, (stop_reason, events));
                    }
                }
                Ok((session_ids, completions, None))
            })
            .await
            .map_err(|_| {
                let message = "Devin ACP streaming session failed";
                let started_sessions = started_sessions
                    .lock()
                    .map(|states| states.iter().flatten().cloned().collect::<Vec<_>>())
                    .unwrap_or_default();
                if started_sessions.is_empty() {
                    CloudError::Transport(message)
                } else {
                    CloudError::Stream {
                        message: message.to_owned(),
                        started_sessions,
                    }
                }
            })?;

        if let Some((_, message)) = setup_error {
            return Err(CloudError::Stream {
                message,
                started_sessions: session_ids,
            });
        }

        let mut outcomes = Vec::new();
        for started in &session_ids {
            let Some((stop_reason, events)) = completions.remove(&started.session_id) else {
                return Err(CloudError::Stream {
                    message: "stream ended before every turn completed".to_owned(),
                    started_sessions: session_ids,
                });
            };
            outcomes.push(AcpPromptOutcome {
                session_id: started.session_id.clone(),
                events,
                stop_reason,
            });
        }
        Ok(outcomes)
    }
}

struct AcpStreamProcessor<F> {
    on_event: F,
    active: std::collections::HashSet<Arc<str>>,
    counts: std::collections::HashMap<Arc<str>, usize>,
    completed: std::collections::HashSet<Arc<str>>,
    completion_requires_user: std::collections::HashSet<Arc<str>>,
    completion_armed: std::collections::HashSet<Arc<str>>,
    pending_user_messages: std::collections::HashMap<Arc<str>, Vec<Arc<str>>>,
    unmatched_user_messages:
        std::collections::HashMap<Arc<str>, std::collections::VecDeque<(Arc<str>, u64)>>,
    deferred_completions: std::collections::HashMap<Arc<str>, Vec<(u64, String, usize)>>,
    sequences: std::collections::HashMap<Arc<str>, u64>,
    expected_sessions: std::sync::Arc<std::sync::Mutex<std::collections::HashSet<String>>>,
}

impl<F> AcpStreamProcessor<F>
where
    F: FnMut(AcpSessionEvent),
{
    fn new(
        on_event: F,
        expected_sessions: std::sync::Arc<std::sync::Mutex<std::collections::HashSet<String>>>,
    ) -> Self {
        Self {
            on_event,
            active: std::collections::HashSet::new(),
            counts: std::collections::HashMap::new(),
            completed: std::collections::HashSet::new(),
            completion_requires_user: std::collections::HashSet::new(),
            completion_armed: std::collections::HashSet::new(),
            pending_user_messages: std::collections::HashMap::new(),
            unmatched_user_messages: std::collections::HashMap::new(),
            deferred_completions: std::collections::HashMap::new(),
            sequences: std::collections::HashMap::new(),
            expected_sessions,
        }
    }

    fn require_user_completion(&mut self, session_id: &str) {
        self.completion_requires_user.insert(session_id.into());
    }

    fn arm_user_completion(
        &mut self,
        session_id: &str,
        message_id: &Arc<str>,
    ) -> Option<(String, usize)> {
        if self.completion_armed.contains(session_id) {
            return None;
        }
        let seen_sequence = self
            .unmatched_user_messages
            .get_mut(session_id)
            .and_then(|messages| {
                messages
                    .iter()
                    .position(|(seen, _)| seen == message_id)
                    .and_then(|index| messages.remove(index))
            })
            .map(|(_, sequence)| sequence);
        if let Some(sequence) = seen_sequence {
            self.completion_armed.insert(session_id.into());
            return self.take_deferred_completion(session_id, sequence);
        }
        self.pending_user_messages
            .entry(session_id.into())
            .or_default()
            .push(message_id.clone());
        None
    }

    fn observe_user_message(
        &mut self,
        session_id: &str,
        message_id: &Arc<str>,
        sequence: u64,
    ) -> Option<(String, usize)> {
        if self.completion_armed.contains(session_id) {
            return None;
        }
        let matched = self
            .pending_user_messages
            .get_mut(session_id)
            .and_then(|pending| {
                pending
                    .iter()
                    .position(|pending| pending == message_id)
                    .map(|index| pending.remove(index))
            })
            .is_some();
        if matched {
            self.completion_armed.insert(session_id.into());
            return self.take_deferred_completion(session_id, sequence);
        }
        if !self.completion_requires_user.contains(session_id) {
            return None;
        }
        let messages = self
            .unmatched_user_messages
            .entry(session_id.into())
            .or_default();
        if !messages.iter().any(|(seen, _)| seen == message_id) {
            messages.push_back((message_id.clone(), sequence));
            while messages.len() > 16 {
                messages.pop_front();
            }
        }
        None
    }

    fn take_deferred_completion(
        &mut self,
        session_id: &str,
        user_sequence: u64,
    ) -> Option<(String, usize)> {
        let completions = self.deferred_completions.get_mut(session_id)?;
        let index = completions
            .iter()
            .position(|(sequence, _, _)| *sequence > user_sequence)?;
        let (_, stop_reason, events) = completions.remove(index);
        if completions.is_empty() {
            self.deferred_completions.remove(session_id);
        }
        self.completed
            .insert(session_id.into())
            .then_some((stop_reason, events))
    }

    fn handle(
        &mut self,
        notification: schema::UpdateSessionNotification,
    ) -> Option<(String, String, usize)> {
        let session_id = notification.session_id.0.clone();
        let sequence = self.sequences.entry(session_id.clone()).or_insert(0);
        *sequence = sequence.saturating_add(1);
        let sequence = *sequence;
        let user_message_id = match &notification.update {
            schema::SessionUpdate::UserMessageChunk(chunk) => Some(chunk.message_id.0.clone()),
            schema::SessionUpdate::UserMessage(message) => Some(message.message_id.0.clone()),
            _ => None,
        };
        let mut completion = None;
        if let Some(message_id) = user_message_id
            && let Some((stop_reason, events)) =
                self.observe_user_message(&session_id, &message_id, sequence)
        {
            completion = Some((stop_reason, events));
        }
        let event = AcpStreamEvent::from_update(notification.update)?;
        match &event {
            AcpStreamEvent::State(AcpStreamState::Idle { stop_reason }) => {
                let requires_user = self.completion_requires_user.contains(&session_id);
                let completion_armed =
                    !requires_user || self.completion_armed.contains(&session_id);
                let was_active = self.active.remove(&session_id);
                let event_count = self
                    .counts
                    .get(&session_id)
                    .copied()
                    .unwrap_or(0)
                    .saturating_add(1);
                if was_active && requires_user && !completion_armed {
                    let deferred = self
                        .deferred_completions
                        .entry(session_id.clone())
                        .or_default();
                    if deferred.len() < 16 {
                        deferred.push((sequence, stop_reason.clone(), event_count));
                    }
                }
                if was_active
                    && completion_armed
                    && self
                        .expected_sessions
                        .lock()
                        .map(|expected| expected.contains(&*session_id))
                        .unwrap_or(false)
                    && self.completed.insert(session_id.clone())
                {
                    completion = Some((stop_reason.clone(), event_count));
                }
            }
            AcpStreamEvent::State(_) => {
                self.active.insert(session_id.clone());
            }
            AcpStreamEvent::UserText { .. }
            | AcpStreamEvent::UserMessageSnapshot { .. }
            | AcpStreamEvent::Usage(_) => {}
            AcpStreamEvent::AgentText { .. }
            | AcpStreamEvent::AgentThought { .. }
            | AcpStreamEvent::AgentMessageSnapshot { .. }
            | AcpStreamEvent::AgentThoughtSnapshot { .. } => {
                self.active.insert(session_id.clone());
            }
        }
        let count = self.counts.entry(session_id.clone()).or_insert(0usize);
        *count = count.saturating_add(1);
        (self.on_event)(AcpSessionEvent {
            session_id: session_id.clone(),
            event,
        });
        completion
            .map(|(stop_reason, events)| (session_id.as_ref().to_owned(), stop_reason, events))
    }
}

/// One streaming prompt submission. An idempotency key is optional; when it
/// is retained by the agent, retrying the same prompt and key returns the
/// original user-message insertion instead of creating a duplicate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AcpPromptSubmission {
    prompt: String,
    idempotency_key: Option<String>,
    acceptance_only: bool,
}

impl AcpPromptSubmission {
    pub fn new(prompt: impl Into<String>) -> Self {
        Self {
            prompt: prompt.into(),
            idempotency_key: None,
            acceptance_only: false,
        }
    }

    pub fn with_idempotency_key(
        prompt: impl Into<String>,
        idempotency_key: impl Into<String>,
    ) -> Result<Self, CloudError> {
        let submission = Self {
            prompt: prompt.into(),
            idempotency_key: Some(idempotency_key.into()),
            acceptance_only: false,
        };
        submission.validate()?;
        Ok(submission)
    }

    /// Builds a retry for a prompt previously submitted to an existing
    /// session. Retry completion means the keyed submission was accepted; the
    /// client intentionally does not wait for a user-message echo or turn
    /// boundary because a deduplicated retry may not emit either on this
    /// connection. Use `stream_resumed_sessions` to observe the original turn.
    pub fn retry_with_idempotency_key(
        prompt: impl Into<String>,
        idempotency_key: impl Into<String>,
    ) -> Result<Self, CloudError> {
        let mut submission = Self::with_idempotency_key(prompt, idempotency_key)?;
        submission.acceptance_only = true;
        Ok(submission)
    }

    fn validate(&self) -> Result<(), CloudError> {
        if let Some(key) = &self.idempotency_key {
            schema::IdempotencyKey::new(key.as_str()).map_err(|_| {
                CloudError::InvalidRequest("idempotency keys must contain 1 to 255 characters")
            })?;
        }
        Ok(())
    }

    fn send_key(&self) -> Option<schema::IdempotencyKey> {
        self.idempotency_key
            .as_deref()
            .map(|key| schema::IdempotencyKey::new(key).expect("validated idempotency key"))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AcpPromptOutcome {
    pub session_id: String,
    pub events: usize,
    pub stop_reason: String,
}

/// Liveness reported by the ACP session-status endpoint.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AcpSessionStatus {
    Open,
    Saved,
    Unknown,
}

impl From<schema::SessionStatus> for AcpSessionStatus {
    fn from(status: schema::SessionStatus) -> Self {
        match status {
            schema::SessionStatus::Open => Self::Open,
            schema::SessionStatus::Saved => Self::Saved,
            _ => Self::Saved,
        }
    }
}

/// Result of one streaming session-status query.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AcpSessionStatusOutcome {
    pub session_id: String,
    pub status: AcpSessionStatus,
    pub foreground_state: Option<AcpStreamState>,
    pub error: Option<String>,
}

/// Result of one best-effort streaming cancellation request. Cancellation is
/// a notification rather than a request, so `cancelled` means the notification
/// was accepted by the local transport after the session was resumed; final
/// cancellation is still reported asynchronously as an idle update.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AcpCancellationOutcome {
    pub session_id: String,
    pub cancelled: bool,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AcpSessionEvent {
    pub session_id: Arc<str>,
    pub event: AcpStreamEvent,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AcpStreamUsage {
    /// Tokens currently in context.
    pub used: Option<u64>,
    /// Total context window size in tokens.
    pub size: Option<u64>,
    /// Patch semantics for cumulative session cost.
    pub cost: AcpStreamUsageCost,
}

#[derive(Clone, Debug, PartialEq)]
pub enum AcpStreamUsageCost {
    Unchanged,
    Cleared,
    Amount { amount: f64, currency: String },
}

#[derive(Clone, Debug, PartialEq)]
pub enum AcpStreamEvent {
    /// Incremental agent text. Chunks with the same ACP message id append.
    AgentText {
        message_id: Arc<str>,
        text: String,
    },
    /// Incremental agent reasoning text. Chunks with the same ACP message id append.
    AgentThought {
        message_id: Arc<str>,
        text: String,
    },
    /// Incremental user text. Chunks with the same ACP message id append.
    UserText {
        message_id: Arc<str>,
        text: String,
    },
    /// Complete agent message content. A repeated message id replaces prior content.
    AgentMessageSnapshot {
        message_id: Arc<str>,
        text: String,
    },
    /// Complete agent reasoning content. A repeated message id replaces prior content.
    AgentThoughtSnapshot {
        message_id: Arc<str>,
        text: String,
    },
    /// Complete user message content. A repeated message id replaces prior content.
    UserMessageSnapshot {
        message_id: Arc<str>,
        text: String,
    },
    /// Aggregate foreground context usage and optional cumulative cost.
    Usage(AcpStreamUsage),
    State(AcpStreamState),
}

impl AcpStreamEvent {
    fn from_update(update: schema::SessionUpdate) -> Option<Self> {
        match update {
            schema::SessionUpdate::AgentMessageChunk(chunk) => {
                text_block(chunk.content).map(|text| Self::AgentText {
                    message_id: chunk.message_id.0,
                    text,
                })
            }
            schema::SessionUpdate::AgentThoughtChunk(chunk) => {
                text_block(chunk.content).map(|text| Self::AgentThought {
                    message_id: chunk.message_id.0,
                    text,
                })
            }
            schema::SessionUpdate::UserMessageChunk(chunk) => {
                text_block(chunk.content).map(|text| Self::UserText {
                    message_id: chunk.message_id.0,
                    text,
                })
            }
            schema::SessionUpdate::AgentMessage(message) => {
                snapshot_text(message.content).map(|text| Self::AgentMessageSnapshot {
                    message_id: message.message_id.0,
                    text,
                })
            }
            schema::SessionUpdate::AgentThought(message) => {
                snapshot_text(message.content).map(|text| Self::AgentThoughtSnapshot {
                    message_id: message.message_id.0,
                    text,
                })
            }
            schema::SessionUpdate::UserMessage(message) => {
                snapshot_text(message.content).map(|text| Self::UserMessageSnapshot {
                    message_id: message.message_id.0,
                    text,
                })
            }
            schema::SessionUpdate::UsageUpdate(usage) => {
                let cost = match usage.cost {
                    MaybeUndefined::Undefined => AcpStreamUsageCost::Unchanged,
                    MaybeUndefined::Null => AcpStreamUsageCost::Cleared,
                    MaybeUndefined::Value(cost) => AcpStreamUsageCost::Amount {
                        amount: cost.amount,
                        currency: cost.currency,
                    },
                };
                let tokens = |field: MaybeUndefined<u64>| match field {
                    MaybeUndefined::Undefined => None,
                    MaybeUndefined::Null => Some(0),
                    MaybeUndefined::Value(value) => Some(value),
                };
                Some(Self::Usage(AcpStreamUsage {
                    used: tokens(usage.used),
                    size: tokens(usage.size),
                    cost,
                }))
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

fn snapshot_text(content: MaybeUndefined<Vec<schema::ContentBlock>>) -> Option<String> {
    match content {
        MaybeUndefined::Undefined => None,
        MaybeUndefined::Null => Some(String::new()),
        MaybeUndefined::Value(blocks) => Some(full_text(blocks).unwrap_or_default()),
    }
}

fn full_text(blocks: Vec<schema::ContentBlock>) -> Option<String> {
    let mut text = None::<String>;
    for block in blocks {
        if let schema::ContentBlock::Text(block) = block {
            match &mut text {
                // The common snapshot shape is one text block. Moving it keeps
                // large recovery snapshots zero-copy until the bounded tail
                // projection intentionally owns its retained slice.
                None => text = Some(block.text),
                Some(joined) => joined.push_str(&block.text),
            }
        }
    }
    text.filter(|text| !text.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_block_snapshots_move_text_without_copying() {
        let text = "hello".repeat(1024);
        let ptr = text.as_ptr();
        let content = MaybeUndefined::Value(vec![schema::ContentBlock::Text(
            schema::TextContent::new(text),
        )]);
        let snapshot = snapshot_text(content).unwrap();
        assert_eq!(snapshot.as_ptr(), ptr);
    }

    #[test]
    fn multi_block_snapshots_preserve_concatenation() {
        let content = MaybeUndefined::Value(vec![
            schema::ContentBlock::Text(schema::TextContent::new("hello")),
            schema::ContentBlock::Text(schema::TextContent::new(" world")),
        ]);
        assert_eq!(snapshot_text(content).unwrap(), "hello world");
    }
}
