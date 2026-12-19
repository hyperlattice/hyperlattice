use crate::agent::{
    AgentHandle, BoxedReader, BoxedWriter, Connector, LaunchSpec, RpcLines, SessionControl,
    SessionNotice, auto_approval, cancel_startup, compact_prompt, fail_session, last_stderr,
    review_prompt, startup_failed,
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use hl_core::{
    AccountId, AgentEvent, Attachment, EngineEvent, FileDiff, ModeInfo, ModelInfo, PermissionKind,
    PermissionOption, PlanDecision, PlanItem, PlanProposal, PlanStatus, ProviderError, RequestId,
    SessionId, SessionSetting, SessionStatus, SlashCommand, StopReason, TerminalOutput, TokenUsage,
    ToolCall, ToolCallId, ToolContent, ToolKind, ToolStatus, ToolUpdate,
};
use serde::de::value::MapAccessDeserializer;
use serde::de::{MapAccess, Visitor};
use serde_json::{Value, json};
use std::borrow::Cow;

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct StreamEnvelope<'a> {
    id: Option<serde::de::IgnoredAny>,
    #[serde(borrow)]
    method: Option<Cow<'a, str>>,
    params: Option<StreamParams<'a>>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct StreamParams<'a> {
    update: Option<StreamUpdate<'a>>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct StreamUpdate<'a> {
    session_update: Option<Cow<'a, str>>,
    content: Option<StreamContent>,
    text: Option<String>,
}

#[derive(serde::Deserialize)]
#[serde(untagged)]
enum StreamContent {
    Text(String),
    Object(StreamContentObject),
    Array(Vec<StreamContentObject>),
}

struct StreamContentObject {
    text: Option<String>,
    uri: Option<String>,
    resource: Option<StreamResource>,
}

impl<'de> serde::Deserialize<'de> for StreamContentObject {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct ObjectVisitor;

        impl<'de> Visitor<'de> for ObjectVisitor {
            type Value = StreamContentObject;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a content object")
            }

            fn visit_map<A>(self, map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                #[derive(serde::Deserialize)]
                struct Fields {
                    text: Option<String>,
                    uri: Option<String>,
                    resource: Option<StreamResource>,
                }

                let fields =
                    <Fields as serde::Deserialize>::deserialize(MapAccessDeserializer::new(map))?;
                Ok(StreamContentObject {
                    text: fields.text,
                    uri: fields.uri,
                    resource: fields.resource,
                })
            }
        }

        deserializer.deserialize_map(ObjectVisitor)
    }
}

#[derive(serde::Deserialize)]
struct StreamResource {
    text: Option<String>,
}
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::process::Child;
use tokio::sync::mpsc;
use tokio::time::{Sleep, sleep, timeout};

const CANCEL_GRACE: Duration = Duration::from_secs(5);
const MAX_TOOL_OUTPUT: usize = 4000;

pub(crate) fn spawn_session(
    spec: LaunchSpec,
    connector: Connector,
    events: mpsc::UnboundedSender<EngineEvent>,
    notices: mpsc::UnboundedSender<SessionNotice>,
) -> AgentHandle {
    let (control_tx, control_rx) = mpsc::unbounded_channel();
    tokio::spawn(run_session(spec, connector, control_rx, events, notices));
    control_tx
}

fn as_prompt(control: SessionControl) -> SessionControl {
    match control {
        SessionControl::Steer { text, attachments } => SessionControl::Prompt { text, attachments },
        SessionControl::Compact { instructions } => SessionControl::Prompt {
            text: compact_prompt(instructions.as_deref()),
            attachments: Vec::new(),
        },
        SessionControl::Review(target) => SessionControl::Prompt {
            text: review_prompt(&target),
            attachments: Vec::new(),
        },
        other => other,
    }
}

async fn run_session(
    spec: LaunchSpec,
    connector: Connector,
    mut control_rx: mpsc::UnboundedReceiver<SessionControl>,
    events: mpsc::UnboundedSender<EngineEvent>,
    notices: mpsc::UnboundedSender<SessionNotice>,
) {
    let session = spec.session;
    let mut queued_prompts: VecDeque<(String, Vec<Attachment>)> = VecDeque::new();
    let mut queued_settings: Vec<SessionSetting> = Vec::new();
    let mut client = {
        let mut init = std::pin::pin!(timeout(
            spec.handshake,
            connect_and_initialize(&spec, &connector, events.clone(), notices.clone()),
        ));
        loop {
            tokio::select! {
                result = &mut init => match result {
                    Ok(Ok(client)) => break client,
                    Ok(Err(message)) => {
                        let quiet = spec.warm && queued_prompts.is_empty();
                        startup_failed(&events, &notices, session, message, quiet);
                        return;
                    }
                    Err(_) => {
                        let message = format!("Timed out starting {}.", spec.label);
                        let quiet = spec.warm && queued_prompts.is_empty();
                        startup_failed(&events, &notices, session, message, quiet);
                        return;
                    }
                },
                control = control_rx.recv() => match control.map(as_prompt) {
                    Some(SessionControl::Prompt { text, attachments }) => {
                        queued_prompts.push_back((text, attachments));
                    }
                    Some(SessionControl::SetSetting(setting)) => {
                        queued_settings.push(setting);
                    }
                    Some(SessionControl::Cancel) => {
                        cancel_startup(&events, &notices, session);
                        return;
                    }
                    Some(SessionControl::Close) | None => {
                        let _ = notices.send(SessionNotice::Disconnected { session });
                        return;
                    }
                    Some(
                        SessionControl::RespondPermission { .. }
                        | SessionControl::RespondQuestion { .. }
                        | SessionControl::RespondPlan { .. }
                        | SessionControl::Steer { .. }
                        | SessionControl::Compact { .. }
                        | SessionControl::Review(_),
                    ) => {}
                }
            }
        }
    };

    if let Err(message) = run_connected(
        &mut client,
        &mut control_rx,
        &mut queued_prompts,
        queued_settings,
    )
    .await
    {
        fail_session(&events, &notices, session, message);
        return;
    }
    let _ = notices.send(SessionNotice::Disconnected { session });
}

enum TurnState {
    Continue,
    Completed,
    Failed,
}

struct AcpClient {
    session: SessionId,
    label: &'static str,
    account: AccountId,
    lines: RpcLines<BoxedReader>,
    writer: BoxedWriter,
    stderr: Arc<Mutex<VecDeque<String>>>,
    _child: Option<Child>,
    events: mpsc::UnboundedSender<EngineEvent>,
    notices: mpsc::UnboundedSender<SessionNotice>,
    next_rpc_id: u64,
    next_perm_id: u64,
    acp_session_id: String,
    image_supported: bool,
    seen_tools: HashSet<String>,
    tool_details: HashMap<String, (ToolKind, String)>,
    advertised_modes: HashSet<String>,
    advertised_models: HashSet<String>,
    default_model: Option<String>,
    default_effort: Option<String>,
    model_config_id: Option<String>,
    mode_config_id: Option<String>,
    effort_config_id: Option<String>,
    speed_config_id: Option<String>,
    active_prompt_id: Option<u64>,
    permission: Option<String>,
    pending_permissions: HashMap<RequestId, PendingPermission>,
}

struct PendingPermission {
    rpc: Value,
    kind: ToolKind,
    options: Vec<PermissionOption>,
}

fn prompt_suggestion_text(update: &Value) -> Option<String> {
    let suggestions = update.get("suggestions")?.as_array()?;
    suggestions.iter().find_map(|suggestion| {
        let blocks = suggestion.get("prompt")?.as_array()?;
        if blocks.is_empty()
            || !blocks
                .iter()
                .all(|block| block.get("type").and_then(Value::as_str) == Some("text"))
        {
            return None;
        }
        let text = blocks
            .iter()
            .filter_map(|block| block.get("text").and_then(Value::as_str))
            .collect::<String>();
        let text = text.trim();
        (text.chars().any(|c| c.is_alphanumeric()) && !text.starts_with("Delegated task"))
            .then(|| text.to_owned())
    })
}

async fn connect_and_initialize(
    spec: &LaunchSpec,
    connector: &Connector,
    events: mpsc::UnboundedSender<EngineEvent>,
    notices: mpsc::UnboundedSender<SessionNotice>,
) -> Result<AcpClient, String> {
    let transport = connector(spec).await?;
    let mut client = AcpClient {
        session: spec.session,
        label: spec.label,
        account: spec.account,
        lines: RpcLines::new(transport.reader),
        writer: transport.writer,
        stderr: transport.stderr,
        _child: transport._child,
        events,
        notices,
        next_rpc_id: 0,
        next_perm_id: 0,
        acp_session_id: String::new(),
        image_supported: false,
        seen_tools: HashSet::new(),
        tool_details: HashMap::new(),
        advertised_modes: HashSet::new(),
        advertised_models: HashSet::new(),
        default_model: None,
        default_effort: None,
        model_config_id: None,
        mode_config_id: None,
        effort_config_id: None,
        speed_config_id: None,
        active_prompt_id: None,
        permission: spec.config.permission.clone(),
        pending_permissions: HashMap::new(),
    };
    let init_res = client
        .request_blocking(
            "initialize",
            json!({
                "protocolVersion": 1,
                "clientCapabilities": {
                    "fs": {
                        "readTextFile": false,
                        "writeTextFile": false
                    },
                    "terminal": false,
                    "session": {
                        "promptSuggestions": {}
                    }
                },
                "clientInfo": {
                    "name": "hyperlattice",
                    "version": env!("CARGO_PKG_VERSION")
                }
            }),
            true,
        )
        .await?
        .map_err(|error| format_rpc_error(&format!("{} initialize failed", spec.label), &error))?;

    let load_session = init_res
        .pointer("/agentCapabilities/loadSession")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    client.image_supported = init_res
        .pointer("/agentCapabilities/promptCapabilities/image")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    if let Some(method_id) = spec.acp_auth_method {
        let advertised = init_res
            .get("authMethods")
            .and_then(Value::as_array)
            .map(|methods| {
                methods
                    .iter()
                    .any(|method| method.get("id").and_then(Value::as_str) == Some(method_id))
            });
        if advertised != Some(false) {
            client
                .request_blocking("authenticate", json!({ "methodId": method_id }), true)
                .await?
                .map_err(|error| {
                    format_rpc_error(&format!("{} authenticate failed", spec.label), &error)
                })?;
        }
    }

    let cwd_path = if spec.cwd.is_dir() {
        spec.cwd.clone()
    } else {
        std::env::current_dir().unwrap_or_else(|_| spec.cwd.clone())
    };
    let cwd_str = cwd_path.to_string_lossy().into_owned();

    let result = if let Some(fork) = &spec.fork {
        let result = client
            .request_blocking(
                "session/fork",
                json!({
                    "sessionId": fork.thread_id,
                    "cwd": cwd_str,
                    "mcpServers": []
                }),
                false,
            )
            .await?
            .map_err(|error| {
                format_rpc_error(&format!("{} session/fork failed", spec.label), &error)
            })?;
        let session_id = result["sessionId"]
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or_else(|| format!("{} session/fork did not return a sessionId.", spec.label))?;
        client.acp_session_id = session_id.to_owned();
        result
    } else {
        let mut session_result = None;
        if let Some(native_id) = spec.native_id.as_deref()
            && load_session
            && let Ok(result) = client
                .request_blocking(
                    "session/load",
                    json!({
                        "sessionId": native_id,
                        "cwd": cwd_str,
                        "mcpServers": []
                    }),
                    true,
                )
                .await?
        {
            client.acp_session_id = result["sessionId"].as_str().unwrap_or(native_id).to_owned();
            session_result = Some(result);
        }

        match session_result {
            Some(result) => result,
            None => {
                let result = client
                    .request_blocking(
                        "session/new",
                        json!({
                            "cwd": cwd_str,
                            "mcpServers": []
                        }),
                        false,
                    )
                    .await?
                    .map_err(|error| {
                        format_rpc_error(&format!("{} session/new failed", spec.label), &error)
                    })?;
                let session_id = result["sessionId"]
                    .as_str()
                    .filter(|id| !id.is_empty())
                    .ok_or_else(|| {
                        format!("{} session/new did not return a sessionId.", spec.label)
                    })?;
                client.acp_session_id = session_id.to_owned();
                result
            }
        }
    };
    if spec.native_id.as_deref() != Some(client.acp_session_id.as_str()) {
        let _ = client.notices.send(SessionNotice::Bound {
            session: client.session,
            native_id: client.acp_session_id.clone(),
        });
    }

    client.ingest_session_metadata(&result);
    if let Some(mode) = spec.config.mode.as_deref() {
        let _ = client
            .apply_setting(&SessionSetting::Mode(mode.to_owned()))
            .await;
    }
    if let Some(model) = spec.config.model.as_deref() {
        let _ = client
            .apply_setting(&SessionSetting::Model(model.to_owned()))
            .await;
    }
    if let Some(effort) = spec.config.effort.as_deref() {
        let _ = client
            .apply_setting(&SessionSetting::Effort(effort.to_owned()))
            .await;
    }
    if spec.config.fast {
        let _ = client.apply_setting(&SessionSetting::Fast(true)).await;
    }
    Ok(client)
}

async fn run_connected(
    client: &mut AcpClient,
    control_rx: &mut mpsc::UnboundedReceiver<SessionControl>,
    queued_prompts: &mut VecDeque<(String, Vec<Attachment>)>,
    queued_settings: Vec<SessionSetting>,
) -> Result<(), String> {
    for setting in queued_settings {
        let _ = client.apply_setting(&setting).await;
    }
    if let Some((text, attachments)) = queued_prompts.pop_front() {
        client.emit_status(SessionStatus::Running);
        client.start_prompt(&text, &attachments).await?;
    }

    let mut cancel_deadline: Option<Pin<Box<Sleep>>> = None;
    loop {
        tokio::select! {
            line = client.lines.next_line() => match line {
                Ok(Some(raw)) => {
                    let trimmed = raw.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    if let Ok(envelope) = serde_json::from_str::<StreamEnvelope<'_>>(trimmed)
                        && envelope.id.is_none()
                        && envelope.method.as_deref() == Some("session/update")
                        && let Some(params) = envelope.params
                        && client.stream_update(params, false)
                    {
                        continue;
                    }
                    let Ok(message) = serde_json::from_str::<Value>(trimmed) else {
                        continue;
                    };
                    match client.handle_message(message).await? {
                        TurnState::Continue => {}
                        TurnState::Completed => {
                            cancel_deadline = None;
                            if let Some((text, attachments)) = queued_prompts.pop_front() {
                                client.emit_status(SessionStatus::Running);
                                client.start_prompt(&text, &attachments).await?;
                            } else {
                                client.emit_status(SessionStatus::Idle);
                            }
                        }
                        TurnState::Failed => {
                            cancel_deadline = None;
                            queued_prompts.clear();
                            client.emit_status(SessionStatus::Failed);
                        }
                    }
                }
                Ok(None) => {
                    if client.active_prompt_id.is_some() {
                        return Err(client.disconnect_message(&format!("{} exited unexpectedly", client.label)));
                    }
                    return Ok(());
                }
                Err(error) => {
                    if client.active_prompt_id.is_some() {
                        return Err(client.disconnect_message(&format!(
                            "{} read failed: {error}", client.label
                        )));
                    }
                    return Ok(());
                }
            },
            control = control_rx.recv() => match control.map(as_prompt) {
                Some(SessionControl::Prompt { text, attachments }) => {
                    if client.active_prompt_id.is_some() {
                        queued_prompts.push_back((text, attachments));
                    } else {
                        client.emit_status(SessionStatus::Running);
                        client.start_prompt(&text, &attachments).await?;
                    }
                }
                Some(SessionControl::RespondPermission { request, option }) => {
                    client.respond_permission(&request, &option).await?;
                }
                Some(SessionControl::RespondPlan { request, decision }) => {
                    if let Some(feedback) = client.respond_plan(&request, &decision).await? {
                        queued_prompts.push_back((feedback, Vec::new()));
                    }
                }
                Some(
                    SessionControl::RespondQuestion { .. }
                    | SessionControl::Steer { .. }
                    | SessionControl::Compact { .. }
                    | SessionControl::Review(_),
                ) => {}
                Some(SessionControl::Cancel) => {
                    queued_prompts.clear();
                    if client.active_prompt_id.is_some() {
                        client.cancel_turn().await?;
                        cancel_deadline = Some(Box::pin(sleep(CANCEL_GRACE)));
                    }
                }
                Some(SessionControl::SetSetting(SessionSetting::Permission(mode))) => {
                    client.set_permission(mode).await?;
                }
                Some(SessionControl::SetSetting(setting)) => {
                    if client.active_prompt_id.is_none() {
                        let _ = client.apply_setting(&setting).await;
                    }
                }
                Some(SessionControl::Close) | None => {
                    if client.active_prompt_id.is_some() {
                        let _ = client.cancel_turn().await;
                    }
                    return Ok(());
                }
            },
            _ = async {
                if let Some(deadline) = cancel_deadline.as_mut() {
                    deadline.await;
                }
            }, if cancel_deadline.is_some() => {
                client.active_prompt_id = None;
                client.pending_permissions.clear();
                client.emit_agent(AgentEvent::TurnEnded(StopReason::Cancelled));
                client.emit_status(SessionStatus::Idle);
                let _ = client.notices.send(SessionNotice::TurnFinished {
                    session: client.session,
                    account: client.account,
                });
                return Ok(());
            }
        }
    }
}

impl AcpClient {
    fn next_id(&mut self) -> u64 {
        self.next_rpc_id += 1;
        self.next_rpc_id
    }

    fn emit_agent(&self, event: AgentEvent) {
        let _ = self.events.send(EngineEvent::Agent {
            session: self.session,
            event,
        });
    }

    fn emit_status(&self, status: SessionStatus) {
        let _ = self.events.send(EngineEvent::SessionStatus {
            session: self.session,
            status,
        });
    }

    fn disconnect_message(&self, fallback: &str) -> String {
        last_stderr(&self.stderr, fallback)
    }

    async fn send_json(&mut self, value: &Value) -> Result<(), String> {
        let mut bytes = serde_json::to_vec(value)
            .map_err(|error| format!("Could not encode ACP message: {error}"))?;
        bytes.push(b'\n');
        self.writer.write_all(&bytes).await.map_err(|error| {
            self.disconnect_message(&format!("{} write failed: {error}", self.label))
        })?;
        self.writer.flush().await.map_err(|error| {
            self.disconnect_message(&format!("{} flush failed: {error}", self.label))
        })
    }

    async fn request_blocking(
        &mut self,
        method: &str,
        params: Value,
        suppress_replay: bool,
    ) -> Result<Result<Value, Value>, String> {
        let id = self.next_id();
        self.send_json(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        }))
        .await?;
        loop {
            let line = self
                .lines
                .next_line()
                .await
                .map_err(|error| {
                    self.disconnect_message(&format!("{} read failed: {error}", self.label))
                })?
                .ok_or_else(|| {
                    self.disconnect_message(&format!("{} closed the connection", self.label))
                })?;
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(envelope) = serde_json::from_str::<StreamEnvelope<'_>>(trimmed)
                && envelope.id.is_none()
                && envelope.method.as_deref() == Some("session/update")
                && let Some(params) = envelope.params
                && self.stream_update(params, suppress_replay)
            {
                continue;
            }
            let Ok(message) = serde_json::from_str::<Value>(trimmed) else {
                continue;
            };
            if message.get("method").is_none() && message["id"].as_u64() == Some(id) {
                if let Some(error) = message.get("error") {
                    return Ok(Err(error.clone()));
                }
                return Ok(Ok(message.get("result").cloned().unwrap_or(Value::Null)));
            }
            if let Some(incoming_method) = message.get("method").and_then(Value::as_str) {
                if let Some(rpc_id) = message.get("id") {
                    self.send_method_not_supported(rpc_id, incoming_method)
                        .await?;
                } else if incoming_method == "session/update" {
                    self.handle_session_update(&message["params"], suppress_replay);
                }
            }
        }
    }

    async fn send_method_not_supported(&mut self, id: &Value, method: &str) -> Result<(), String> {
        self.send_json(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {
                "code": -32601,
                "message": format!("Method not supported: {method}")
            }
        }))
        .await
    }

    async fn start_prompt(&mut self, text: &str, attachments: &[Attachment]) -> Result<(), String> {
        let mut blocks = Vec::new();
        if !text.is_empty() || attachments.is_empty() {
            blocks.push(json!({
                "type": "text",
                "text": text
            }));
        }
        for attachment in attachments {
            match attachment {
                Attachment::Image { mime, data } => {
                    if self.image_supported {
                        blocks.push(json!({
                            "type": "image",
                            "data": STANDARD.encode(data.as_slice()),
                            "mimeType": mime
                        }));
                    }
                }
                Attachment::File(path) => {
                    let name = path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| path.to_string_lossy().into_owned());
                    blocks.push(json!({
                        "type": "resource_link",
                        "uri": file_uri(path),
                        "name": name
                    }));
                }
            }
        }
        let id = self.next_id();
        self.active_prompt_id = Some(id);
        self.send_json(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "session/prompt",
            "params": {
                "sessionId": self.acp_session_id,
                "prompt": blocks
            }
        }))
        .await
    }

    async fn cancel_turn(&mut self) -> Result<(), String> {
        self.send_json(&json!({
            "jsonrpc": "2.0",
            "method": "session/cancel",
            "params": {
                "sessionId": self.acp_session_id
            }
        }))
        .await?;
        let pending: Vec<Value> = self
            .pending_permissions
            .drain()
            .map(|(_, pending)| pending.rpc)
            .collect();
        for rpc_id in pending {
            self.send_json(&json!({
                "jsonrpc": "2.0",
                "id": rpc_id,
                "result": {
                    "outcome": {
                        "outcome": "cancelled"
                    }
                }
            }))
            .await?;
        }
        Ok(())
    }

    async fn respond_permission(
        &mut self,
        request: &RequestId,
        option: &str,
    ) -> Result<(), String> {
        if !matches!(
            self.pending_permissions.get(request),
            Some(pending) if pending.options.iter().any(|candidate| candidate.id == option)
        ) {
            return Ok(());
        }
        let Some(pending) = self.pending_permissions.remove(request) else {
            return Ok(());
        };
        self.select_option(pending.rpc, option).await?;
        if pending.kind != ToolKind::SwitchMode {
            self.emit_agent(AgentEvent::PermissionResolved {
                id: request.clone(),
                option: option.to_owned(),
            });
        }
        if self.pending_permissions.is_empty() && self.active_prompt_id.is_some() {
            self.emit_status(SessionStatus::Running);
        }
        Ok(())
    }

    async fn respond_plan(
        &mut self,
        request: &RequestId,
        decision: &PlanDecision,
    ) -> Result<Option<String>, String> {
        let Some(pending) = self.pending_permissions.get(request) else {
            return Ok(None);
        };
        let wanted = match decision {
            PlanDecision::Approve => [PermissionKind::AllowOnce, PermissionKind::AllowAlways],
            PlanDecision::ApproveAutoAccept => {
                [PermissionKind::AllowAlways, PermissionKind::AllowOnce]
            }
            PlanDecision::Revise(_) => [PermissionKind::RejectOnce, PermissionKind::RejectAlways],
        };
        let Some(option) = wanted
            .iter()
            .find_map(|kind| pending.options.iter().find(|option| option.kind == *kind))
        else {
            return Ok(None);
        };
        let option = option.id.clone();
        self.respond_permission(request, &option).await?;
        Ok(match decision {
            PlanDecision::Revise(feedback) => Some(format!(
                "Revise the plan rather than starting implementation. Feedback: {feedback}"
            )),
            _ => None,
        })
    }

    async fn select_option(&mut self, rpc_id: Value, option: &str) -> Result<(), String> {
        self.send_json(&json!({
            "jsonrpc": "2.0",
            "id": rpc_id,
            "result": {
                "outcome": {
                    "outcome": "selected",
                    "optionId": option
                }
            }
        }))
        .await
    }

    async fn set_permission(&mut self, mode: String) -> Result<(), String> {
        self.permission = Some(mode);
        let approved: Vec<(RequestId, String)> = self
            .pending_permissions
            .iter()
            .filter_map(|(request, pending)| {
                auto_approval(self.permission.as_deref(), pending.kind, &pending.options)
                    .map(|option| (request.clone(), option))
            })
            .collect();
        for (request, option) in approved {
            self.respond_permission(&request, &option).await?;
        }
        Ok(())
    }

    async fn set_config_option(&mut self, config_id: &str, value: &str) -> Result<(), String> {
        let id = self.next_id();
        self.send_json(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "session/set_config_option",
            "params": {
                "sessionId": self.acp_session_id,
                "configId": config_id,
                "value": value
            }
        }))
        .await
    }

    async fn apply_setting(&mut self, setting: &SessionSetting) -> Result<(), String> {
        match setting {
            SessionSetting::Permission(mode) => {
                self.permission = Some(mode.clone());
                Ok(())
            }
            SessionSetting::Mode(mode) if self.advertised_modes.contains(mode) => {
                let id = self.next_id();
                if let Some(config_id) = &self.mode_config_id {
                    self.send_json(&json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "method": "session/set_config_option",
                        "params": {
                            "sessionId": self.acp_session_id,
                            "configId": config_id,
                            "value": mode
                        }
                    }))
                    .await
                } else {
                    self.send_json(&json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "method": "session/set_mode",
                        "params": {
                            "sessionId": self.acp_session_id,
                            "modeId": mode
                        }
                    }))
                    .await
                }
            }
            SessionSetting::ClearModel => {
                let Some(model) = self.default_model.clone() else {
                    return Ok(());
                };
                if let Some(config_id) = self.model_config_id.clone() {
                    self.set_config_option(&config_id, &model).await
                } else {
                    let id = self.next_id();
                    self.send_json(&json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "method": "session/set_model",
                        "params": {
                            "sessionId": self.acp_session_id,
                            "modelId": model
                        }
                    }))
                    .await
                }
            }
            SessionSetting::ClearEffort => {
                let Some(effort) = self.default_effort.clone() else {
                    return Ok(());
                };
                match self.effort_config_id.clone() {
                    Some(config_id) => self.set_config_option(&config_id, &effort).await,
                    None => Ok(()),
                }
            }
            SessionSetting::Effort(effort) => match self.effort_config_id.clone() {
                Some(config_id) => self.set_config_option(&config_id, effort).await,
                None => Ok(()),
            },
            SessionSetting::Fast(fast) => match self.speed_config_id.clone() {
                Some(config_id) => {
                    self.set_config_option(&config_id, if *fast { "on" } else { "off" })
                        .await
                }
                None => Ok(()),
            },
            SessionSetting::Model(model) if self.advertised_models.contains(model) => {
                let id = self.next_id();
                if let Some(config_id) = &self.model_config_id {
                    self.send_json(&json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "method": "session/set_config_option",
                        "params": {
                            "sessionId": self.acp_session_id,
                            "configId": config_id,
                            "value": model
                        }
                    }))
                    .await
                } else {
                    self.send_json(&json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "method": "session/set_model",
                        "params": {
                            "sessionId": self.acp_session_id,
                            "modelId": model
                        }
                    }))
                    .await
                }
            }
            _ => Ok(()),
        }
    }

    async fn handle_message(&mut self, message: Value) -> Result<TurnState, String> {
        if let Some(method) = message.get("method").and_then(Value::as_str) {
            if let Some(rpc_id) = message.get("id") {
                if method == "session/request_permission" {
                    self.handle_permission_request(rpc_id.clone(), &message["params"])
                        .await?;
                } else {
                    self.send_method_not_supported(rpc_id, method).await?;
                }
            } else if method == "session/update" {
                self.handle_session_update(&message["params"], false);
            }
            return Ok(TurnState::Continue);
        }

        let Some(prompt_id) = self.active_prompt_id else {
            return Ok(TurnState::Continue);
        };
        if message["id"].as_u64() != Some(prompt_id) {
            return Ok(TurnState::Continue);
        }
        self.active_prompt_id = None;
        self.pending_permissions.clear();
        let _ = self.notices.send(SessionNotice::TurnFinished {
            session: self.session,
            account: self.account,
        });

        if let Some(error) = message.get("error") {
            let text = format_rpc_error(&format!("{} prompt failed", self.label), error);
            self.emit_agent(AgentEvent::Error(ProviderError {
                message: text,
                retryable: true,
            }));
            return Ok(TurnState::Failed);
        }

        let result = message.get("result").unwrap_or(&Value::Null);
        if let Some(usage) = result.get("usage").and_then(parse_usage_update) {
            let _ = self.events.send(EngineEvent::TokenUsage {
                session: self.session,
                usage,
            });
        }
        let stop_reason = parse_stop_reason(result.get("stopReason").and_then(Value::as_str));
        self.emit_agent(AgentEvent::TurnEnded(stop_reason));
        Ok(TurnState::Completed)
    }

    async fn handle_permission_request(
        &mut self,
        rpc_id: Value,
        params: &Value,
    ) -> Result<(), String> {
        let tool_call = params.get("toolCall").unwrap_or(&Value::Null);
        let parsed_kind = parse_tool_kind(tool_call.get("kind").and_then(Value::as_str));
        let tool_call_id = tool_call
            .get("toolCallId")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .map(ToolCallId::new);
        let tracked = tool_call_id
            .as_ref()
            .and_then(|id| self.tool_details.get(&id.0).cloned());
        let kind = if parsed_kind == ToolKind::Other {
            tracked.as_ref().map_or(parsed_kind, |(kind, _)| *kind)
        } else {
            parsed_kind
        };
        let title = tool_call
            .get("title")
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
            .unwrap_or("Permission required")
            .to_owned();

        let content = parse_tool_content(tool_call);
        let detail =
            tool_detail(kind, tool_call, &content).or_else(|| tracked.map(|(_, detail)| detail));
        if let (Some(id), Some(detail)) = (&tool_call_id, detail.clone()) {
            self.tool_details.insert(id.0.clone(), (kind, detail));
        }
        let title = approval_title(kind, title, detail.as_deref());
        if let Some(id) = &tool_call_id
            && self.seen_tools.insert(id.0.clone())
            && kind != ToolKind::SwitchMode
        {
            self.emit_agent(AgentEvent::ToolCall(ToolCall {
                id: id.clone(),
                kind,
                title: title.clone(),
                status: parse_tool_status(tool_call.get("status").and_then(Value::as_str))
                    .unwrap_or(ToolStatus::Pending),
                content: content.clone(),
            }));
        }

        let mut options: Vec<PermissionOption> = params
            .get("options")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|item| {
                let id = item
                    .get("optionId")
                    .or_else(|| item.get("id"))
                    .and_then(Value::as_str)?
                    .to_owned();
                let label = item
                    .get("name")
                    .or_else(|| item.get("label"))
                    .and_then(Value::as_str)
                    .unwrap_or(&id)
                    .to_owned();
                let kind = parse_permission_kind(item.get("kind").and_then(Value::as_str));
                Some(PermissionOption { id, label, kind })
            })
            .collect();
        if options.is_empty() {
            options = vec![
                PermissionOption {
                    id: "allow-once".into(),
                    label: "Allow once".into(),
                    kind: PermissionKind::AllowOnce,
                },
                PermissionOption {
                    id: "reject-once".into(),
                    label: "Reject".into(),
                    kind: PermissionKind::RejectOnce,
                },
            ];
        }

        if let Some(option) = auto_approval(self.permission.as_deref(), kind, &options) {
            return self.select_option(rpc_id, &option).await;
        }

        self.next_perm_id += 1;
        let request_id = RequestId::new(format!("acp-perm-{}", self.next_perm_id));
        self.pending_permissions.insert(
            request_id.clone(),
            PendingPermission {
                rpc: rpc_id,
                kind,
                options: options.clone(),
            },
        );
        self.emit_status(SessionStatus::WaitingPermission);
        if kind == ToolKind::SwitchMode {
            let (summary, steps) = plan_parts(&content);
            self.emit_agent(AgentEvent::PlanProposal(PlanProposal {
                id: request_id,
                title,
                summary,
                steps,
            }));
            return Ok(());
        }
        self.emit_agent(AgentEvent::PermissionRequest {
            id: request_id,
            tool_call: tool_call_id,
            title,
            detail: permission_detail(tool_call),
            options,
        });
        Ok(())
    }

    fn stream_update(&mut self, params: StreamParams<'_>, suppress_replay: bool) -> bool {
        let Some(update) = params.update else {
            return false;
        };
        let Some(kind) = update.session_update.as_deref() else {
            return false;
        };
        if suppress_replay && matches!(kind, "agent_message_chunk" | "agent_thought_chunk") {
            return true;
        }
        let text = update
            .content
            .and_then(stream_content_text)
            .or(update.text)
            .filter(|text| !text.is_empty());
        match (kind, text) {
            ("agent_message_chunk", Some(text)) => {
                self.emit_agent(AgentEvent::TextDelta(text));
            }
            ("agent_thought_chunk", Some(text)) => {
                self.emit_agent(AgentEvent::ThoughtDelta(text));
            }
            ("agent_message_chunk" | "agent_thought_chunk", None) => {}
            _ => return false,
        }
        true
    }

    fn handle_session_update(&mut self, params: &Value, suppress_replay: bool) {
        let update = params.get("update").unwrap_or(params);
        let Some(kind) = update.get("sessionUpdate").and_then(Value::as_str) else {
            return;
        };
        match kind {
            "agent_message_chunk" if !suppress_replay => {
                if let Some(text) = extract_chunk_text(update)
                    && !text.is_empty()
                {
                    self.emit_agent(AgentEvent::TextDelta(text));
                }
            }
            "agent_thought_chunk" if !suppress_replay => {
                if let Some(text) = extract_chunk_text(update)
                    && !text.is_empty()
                {
                    self.emit_agent(AgentEvent::ThoughtDelta(text));
                }
            }
            "tool_call" if !suppress_replay => {
                let raw_id = update
                    .get("toolCallId")
                    .and_then(Value::as_str)
                    .filter(|id| !id.is_empty())
                    .unwrap_or("tool");
                self.seen_tools.insert(raw_id.to_owned());
                let title = update
                    .get("title")
                    .or_else(|| update.get("name"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("Tool call")
                    .to_owned();
                let kind = parse_tool_kind(update.get("kind").and_then(Value::as_str));
                let content = parse_tool_content(update);
                if let Some(detail) = tool_detail(kind, update, &content) {
                    self.tool_details.insert(raw_id.to_owned(), (kind, detail));
                }
                self.emit_agent(AgentEvent::ToolCall(ToolCall {
                    id: ToolCallId::new(raw_id),
                    kind,
                    title,
                    status: parse_tool_status(update.get("status").and_then(Value::as_str))
                        .unwrap_or(ToolStatus::Pending),
                    content,
                }));
            }
            "tool_call_update" if !suppress_replay => {
                let Some(raw_id) = update
                    .get("toolCallId")
                    .and_then(Value::as_str)
                    .filter(|id| !id.is_empty())
                else {
                    return;
                };
                let parsed_content = parse_tool_content(update);
                let status = parse_tool_status(update.get("status").and_then(Value::as_str));
                let kind = parse_tool_kind(update.get("kind").and_then(Value::as_str));
                if let Some(detail) = tool_detail(kind, update, &parsed_content) {
                    self.tool_details.insert(raw_id.to_owned(), (kind, detail));
                }
                let title = update
                    .get("title")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                if self.seen_tools.contains(raw_id) {
                    self.emit_agent(AgentEvent::ToolUpdate(ToolUpdate {
                        id: ToolCallId::new(raw_id),
                        status,
                        title,
                        content: (!parsed_content.is_empty()).then_some(parsed_content),
                    }));
                } else {
                    self.seen_tools.insert(raw_id.to_owned());
                    self.emit_agent(AgentEvent::ToolCall(ToolCall {
                        id: ToolCallId::new(raw_id),
                        kind: parse_tool_kind(update.get("kind").and_then(Value::as_str)),
                        title: title.unwrap_or_else(|| "Tool call".to_owned()),
                        status: status.unwrap_or(ToolStatus::InProgress),
                        content: parsed_content,
                    }));
                }
            }
            "plan" if !suppress_replay => {
                let items: Vec<PlanItem> = update
                    .get("entries")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|entry| {
                        let content = entry.get("content").and_then(Value::as_str)?.to_owned();
                        let status = match entry.get("status").and_then(Value::as_str) {
                            Some("in_progress") => PlanStatus::InProgress,
                            Some("completed") => PlanStatus::Completed,
                            _ => PlanStatus::Pending,
                        };
                        Some(PlanItem { content, status })
                    })
                    .collect();
                if !items.is_empty() {
                    self.emit_agent(AgentEvent::Plan(items));
                }
            }
            "available_commands_update" => {
                let mut seen = std::collections::HashSet::new();
                let commands: Vec<SlashCommand> = update
                    .get("availableCommands")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|item| {
                        let raw_name = item.get("name").and_then(Value::as_str)?;
                        let name = raw_name.strip_prefix('$').unwrap_or(raw_name);
                        if name.is_empty() || !seen.insert(name.to_lowercase()) {
                            return None;
                        }
                        let description = item
                            .get("description")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned();
                        Some(SlashCommand {
                            name: name.to_owned(),
                            description,
                        })
                    })
                    .collect();
                let _ = self.notices.send(SessionNotice::Capabilities {
                    account: self.account,
                    models: None,
                    modes: None,
                    efforts: None,
                    slash_commands: Some(commands),
                });
            }
            "prompt_suggestions_update" if !suppress_replay => {
                let suggestion = prompt_suggestion_text(update);
                let _ = self.events.send(EngineEvent::PromptSuggestion {
                    session: self.session,
                    suggestion,
                });
            }
            "prompt_suggestions_update" => {}
            "usage_update" => {
                if let Some(usage) = parse_usage_update(update) {
                    let _ = self.events.send(EngineEvent::TokenUsage {
                        session: self.session,
                        usage,
                    });
                }
            }
            "session_info_update" => {
                if let Some(title) = update
                    .get("title")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    let _ = self.notices.send(SessionNotice::Title {
                        session: self.session,
                        title: title.to_owned(),
                    });
                }
            }
            "current_mode_update" => {
                if let Some(mode) = update
                    .get("currentModeId")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    let _ = self.notices.send(SessionNotice::ModeChanged {
                        session: self.session,
                        mode: mode.to_owned(),
                    });
                }
            }
            "config_option_update" => {
                let options = self.parse_config_options(update.get("configOptions"));
                self.publish_options(options);
            }
            _ => {}
        }
    }

    fn ingest_session_metadata(&mut self, result: &Value) {
        let mut modes: Vec<ModeInfo> = result
            .pointer("/modes/availableModes")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|item| {
                let id = item.get("id").and_then(Value::as_str)?.to_owned();
                let label = item
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or(&id)
                    .to_owned();
                Some(ModeInfo { id, label })
            })
            .collect();
        let mut models: Vec<ModelInfo> = result
            .pointer("/models/availableModels")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|item| {
                let id = item
                    .get("modelId")
                    .or_else(|| item.get("id"))
                    .and_then(Value::as_str)?
                    .to_owned();
                let label = item
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or(&id)
                    .to_owned();
                Some(ModelInfo {
                    id,
                    label,
                    efforts: Vec::new(),
                })
            })
            .collect();

        if let Some(current_mode) = result
            .pointer("/modes/currentModeId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            let _ = self.notices.send(SessionNotice::ModeChanged {
                session: self.session,
                mode: current_mode.to_owned(),
            });
        }
        if let Some(current_model) = result
            .pointer("/models/currentModelId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            if self.default_model.is_none() {
                self.default_model = Some(current_model.to_owned());
            }
            let _ = self.notices.send(SessionNotice::ModelChanged {
                session: self.session,
                model: current_model.to_owned(),
            });
        }

        let configured = self.parse_config_options(result.get("configOptions"));
        if !configured.models.is_empty() {
            models = configured.models;
        }
        if !configured.modes.is_empty() {
            modes = configured.modes;
        }

        self.publish_options(Options {
            models,
            modes,
            efforts: configured.efforts,
        });
    }

    fn publish_options(&mut self, options: Options) {
        let Options {
            models,
            modes,
            efforts,
        } = options;
        for mode in &modes {
            self.advertised_modes.insert(mode.id.clone());
        }
        for model in &models {
            self.advertised_models.insert(model.id.clone());
        }
        if !models.is_empty() || !modes.is_empty() || !efforts.is_empty() {
            let _ = self.notices.send(SessionNotice::Capabilities {
                account: self.account,
                models: (!models.is_empty()).then_some(models),
                modes: (!modes.is_empty()).then_some(modes),
                efforts: (!efforts.is_empty()).then_some(efforts),
                slash_commands: None,
            });
        }
    }

    fn parse_config_options(&mut self, options: Option<&Value>) -> Options {
        let mut parsed = Options::default();
        for option in options.and_then(Value::as_array).into_iter().flatten() {
            let Some(id) = option.get("id").and_then(Value::as_str) else {
                continue;
            };
            let category = option.get("category").and_then(Value::as_str);
            let entries = collect_select_options(option.get("options"));
            let current = option
                .get("currentValue")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty());
            if category == Some("thought_level") || id == "effort" {
                self.effort_config_id = Some(id.to_owned());
                if let Some(current) = current {
                    if self.default_effort.is_none() {
                        self.default_effort = Some(current.to_owned());
                    }
                    let _ = self.notices.send(SessionNotice::EffortChanged {
                        session: self.session,
                        effort: current.to_owned(),
                    });
                }
                parsed.efforts = entries.into_iter().map(|(value, _)| value).collect();
                continue;
            }
            if category == Some("speed") || id == "fast" {
                self.speed_config_id = Some(id.to_owned());
                continue;
            }
            if category == Some("model") || id == "model" {
                self.model_config_id = Some(id.to_owned());
                if let Some(current) = option
                    .get("currentValue")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    if self.default_model.is_none() {
                        self.default_model = Some(current.to_owned());
                    }
                    let _ = self.notices.send(SessionNotice::ModelChanged {
                        session: self.session,
                        model: current.to_owned(),
                    });
                }
                parsed.models = entries
                    .into_iter()
                    .map(|(value, label)| ModelInfo {
                        id: value,
                        label,
                        efforts: Vec::new(),
                    })
                    .collect();
            } else if category == Some("mode") || id == "mode" {
                self.mode_config_id = Some(id.to_owned());
                if let Some(current) = option
                    .get("currentValue")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    let _ = self.notices.send(SessionNotice::ModeChanged {
                        session: self.session,
                        mode: current.to_owned(),
                    });
                }
                parsed.modes = entries
                    .into_iter()
                    .map(|(value, label)| ModeInfo { id: value, label })
                    .collect();
            }
        }
        parsed
    }
}

#[derive(Default)]
struct Options {
    models: Vec<ModelInfo>,
    modes: Vec<ModeInfo>,
    efforts: Vec<String>,
}

fn collect_select_options(value: Option<&Value>) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for entry in value.and_then(Value::as_array).into_iter().flatten() {
        if let Some(grouped) = entry.get("options").and_then(Value::as_array) {
            for item in grouped {
                if let Some(val) = item.get("value").and_then(Value::as_str) {
                    let label = item
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or(val)
                        .to_owned();
                    out.push((val.to_owned(), label));
                }
            }
        } else if let Some(val) = entry.get("value").and_then(Value::as_str) {
            let label = entry
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or(val)
                .to_owned();
            out.push((val.to_owned(), label));
        }
    }
    out
}

fn format_rpc_error(prefix: &str, error: &Value) -> String {
    match error.get("message").and_then(Value::as_str) {
        Some(message) if !message.trim().is_empty() => format!("{prefix}: {}", message.trim()),
        _ => prefix.to_owned(),
    }
}

fn parse_stop_reason(reason: Option<&str>) -> StopReason {
    match reason {
        Some("max_tokens" | "max_turn_requests") => StopReason::MaxTokens,
        Some("refusal") => StopReason::Refusal,
        Some("cancelled") => StopReason::Cancelled,
        _ => StopReason::EndTurn,
    }
}

fn parse_tool_kind(kind: Option<&str>) -> ToolKind {
    match kind {
        Some("read") => ToolKind::Read,
        Some("edit") => ToolKind::Edit,
        Some("delete") => ToolKind::Delete,
        Some("move") => ToolKind::Move,
        Some("search") => ToolKind::Search,
        Some("execute") => ToolKind::Execute,
        Some("think") => ToolKind::Think,
        Some("fetch") => ToolKind::Fetch,
        Some("switch_mode") => ToolKind::SwitchMode,
        _ => ToolKind::Other,
    }
}

fn parse_tool_status(status: Option<&str>) -> Option<ToolStatus> {
    match status {
        Some("pending") => Some(ToolStatus::Pending),
        Some("in_progress") => Some(ToolStatus::InProgress),
        Some("completed") => Some(ToolStatus::Completed),
        Some("failed") => Some(ToolStatus::Failed),
        _ => None,
    }
}

fn parse_permission_kind(kind: Option<&str>) -> PermissionKind {
    match kind {
        Some("allow_always") => PermissionKind::AllowAlways,
        Some("reject_once") => PermissionKind::RejectOnce,
        Some("reject_always") => PermissionKind::RejectAlways,
        _ => PermissionKind::AllowOnce,
    }
}

fn string_field<'a>(value: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter().find_map(|key| {
        value
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
    })
}

fn normalize_detail(detail: &str) -> String {
    clip_text(
        &detail.split_whitespace().collect::<Vec<_>>().join(" "),
        160,
    )
}

fn raw_input_detail(kind: ToolKind, update: &Value) -> Option<String> {
    let raw = update.get("rawInput").or_else(|| update.get("raw_input"))?;
    let command = string_field(
        raw,
        &[
            "command",
            "CommandLine",
            "command_line",
            "cmd",
            "shellCommand",
        ],
    );
    let path = string_field(
        raw,
        &[
            "path",
            "filePath",
            "file_path",
            "absolutePath",
            "targetFile",
        ],
    );
    let query = string_field(raw, &["query", "pattern", "url", "uri"]);
    let detail = match kind {
        ToolKind::Execute => command.or(path).or(query),
        ToolKind::Read | ToolKind::Edit | ToolKind::Delete | ToolKind::Move => {
            path.or(command).or(query)
        }
        ToolKind::Search | ToolKind::Fetch => query.or(path).or(command),
        _ => command.or(path).or(query),
    }?;
    Some(normalize_detail(detail))
}

fn content_detail(content: &[ToolContent]) -> Option<String> {
    content.iter().find_map(|item| match item {
        ToolContent::Terminal(terminal) if !terminal.command.trim().is_empty() => {
            Some(normalize_detail(&terminal.command))
        }
        ToolContent::Diff(diff) => {
            let path = diff.path.to_string_lossy();
            (!path.trim().is_empty()).then(|| normalize_detail(&path))
        }
        _ => None,
    })
}

fn tool_detail(kind: ToolKind, update: &Value, content: &[ToolContent]) -> Option<String> {
    raw_input_detail(kind, update).or_else(|| content_detail(content))
}

fn approval_title(kind: ToolKind, title: String, detail: Option<&str>) -> String {
    let Some(detail) = detail.filter(|detail| !detail.is_empty()) else {
        return title;
    };
    if title.contains(detail) {
        return title;
    }
    let action = match kind {
        ToolKind::Read => "Read",
        ToolKind::Edit => "Edit",
        ToolKind::Delete => "Delete",
        ToolKind::Move => "Move",
        ToolKind::Search => "Search",
        ToolKind::Execute => "Run",
        ToolKind::Fetch => "Fetch",
        _ => "Use",
    };
    if title.eq_ignore_ascii_case("permission required")
        || title.eq_ignore_ascii_case("permission needed")
    {
        format!("{action} `{detail}`?")
    } else {
        format!("{title} (`{detail}`)")
    }
}

fn stream_content_text(content: StreamContent) -> Option<String> {
    match content {
        StreamContent::Text(text) => Some(text),
        StreamContent::Object(object) => stream_object_text(object),
        StreamContent::Array(parts) => {
            let mut parts = parts.into_iter().filter_map(stream_object_text);
            let first = parts.next()?;
            let mut text = first;
            for part in parts {
                text.push_str(&part);
            }
            (!text.is_empty()).then_some(text)
        }
    }
}

fn stream_object_text(object: StreamContentObject) -> Option<String> {
    object
        .text
        .or_else(|| object.resource.and_then(|resource| resource.text))
        .or(object.uri)
}

fn extract_chunk_text(update: &Value) -> Option<String> {
    if let Some(content) = update.get("content") {
        if let Some(text) = extract_content_text(content) {
            return Some(text);
        }
        if let Some(parts) = content.as_array() {
            let joined: String = parts
                .iter()
                .filter_map(extract_content_text)
                .collect::<Vec<_>>()
                .join("");
            if !joined.is_empty() {
                return Some(joined);
            }
        }
    }
    update
        .get("text")
        .and_then(Value::as_str)
        .map(str::to_owned)
}

fn extract_content_text(block: &Value) -> Option<String> {
    match block {
        Value::String(text) => Some(text.clone()),
        Value::Object(_) => block
            .get("text")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| {
                block
                    .pointer("/resource/text")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .or_else(|| block.get("uri").and_then(Value::as_str).map(str::to_owned)),
        _ => None,
    }
}

fn permission_detail(tool_call: &Value) -> Option<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut push = |value: Option<&Value>| {
        if let Some(text) = value.and_then(Value::as_str)
            && !text.trim().is_empty()
            && !lines.iter().any(|line| line == text)
        {
            lines.push(text.to_owned());
        }
    };
    if let Some(raw) = tool_call.get("rawInput") {
        for key in ["command", "CommandLine", "command_line", "commandLine"] {
            push(raw.get(key));
        }
        for key in [
            "path",
            "filePath",
            "file_path",
            "relativePath",
            "filename",
            "fileName",
            "newPath",
            "oldPath",
        ] {
            push(raw.get(key));
        }
    }
    for location in tool_call
        .get("locations")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        push(location.get("path"));
    }
    for item in tool_call
        .get("content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        match item.get("type").and_then(Value::as_str) {
            Some("diff") => push(item.get("path")),
            Some("terminal") => push(item.get("command")),
            _ => {}
        }
    }
    (!lines.is_empty()).then(|| clip_text(&lines.join("\n"), 1000))
}

fn parse_tool_content(update: &Value) -> Vec<ToolContent> {
    let mut out = Vec::new();
    for item in update
        .get("content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        match item.get("type").and_then(Value::as_str) {
            Some("content") => {
                if let Some(inner) = item.get("content")
                    && let Some(text) = extract_content_text(inner)
                    && !text.is_empty()
                {
                    out.push(ToolContent::Text(clip_text(&text, MAX_TOOL_OUTPUT)));
                }
            }
            Some("text") => {
                if let Some(text) = item.get("text").and_then(Value::as_str)
                    && !text.is_empty()
                {
                    out.push(ToolContent::Text(clip_text(text, MAX_TOOL_OUTPUT)));
                }
            }
            Some("diff") => {
                if let (Some(path), Some(new_text)) = (
                    item.get("path").and_then(Value::as_str),
                    item.get("newText").and_then(Value::as_str),
                ) {
                    let old_text = item
                        .get("oldText")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                    out.push(ToolContent::Diff(Box::new(FileDiff {
                        path: PathBuf::from(path),
                        old_text,
                        new_text: new_text.to_owned(),
                    })));
                }
            }
            Some("terminal") => {
                if item.get("output").is_some() || item.get("command").is_some() {
                    let command = item
                        .get("command")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned();
                    let output = item
                        .get("output")
                        .and_then(Value::as_str)
                        .map(|text| clip_text(text, MAX_TOOL_OUTPUT))
                        .unwrap_or_default();
                    let exit_code = item
                        .get("exitCode")
                        .and_then(Value::as_i64)
                        .and_then(|code| i32::try_from(code).ok());
                    out.push(ToolContent::Terminal(Box::new(TerminalOutput {
                        command,
                        output,
                        exit_code,
                    })));
                } else if let Some(tid) = item.get("terminalId").and_then(Value::as_str) {
                    out.push(ToolContent::Text(format!("Terminal {tid}")));
                }
            }
            _ => {
                if let Some(text) = extract_content_text(item)
                    && !text.is_empty()
                {
                    out.push(ToolContent::Text(clip_text(&text, MAX_TOOL_OUTPUT)));
                }
            }
        }
    }
    if out.is_empty()
        && let Some(raw) = update.get("rawOutput")
        && !raw.is_null()
    {
        let text = match raw {
            Value::String(text) => text.trim().to_owned(),
            other => serde_json::to_string_pretty(other).unwrap_or_default(),
        };
        if !text.is_empty() {
            out.push(ToolContent::Text(clip_text(&text, MAX_TOOL_OUTPUT)));
        }
    }
    out
}

fn plan_parts(content: &[ToolContent]) -> (String, Vec<PlanItem>) {
    let text = content
        .iter()
        .filter_map(|item| match item {
            ToolContent::Text(text) => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    let mut notes = Vec::new();
    let mut steps = Vec::new();
    for line in text.lines().map(str::trim).filter(|line| !line.is_empty()) {
        if let Some(step) = plan_step(line) {
            steps.push(PlanItem {
                content: step,
                status: PlanStatus::Pending,
            });
        } else {
            notes.push(line.trim_start_matches('#').trim().to_owned());
        }
    }
    if steps.is_empty() && !text.trim().is_empty() {
        steps.push(PlanItem {
            content: text.trim().to_owned(),
            status: PlanStatus::Pending,
        });
    }
    (notes.join("\n"), steps)
}

fn plan_step(line: &str) -> Option<String> {
    let rest = line
        .strip_prefix("- ")
        .or_else(|| line.strip_prefix("* "))
        .or_else(|| {
            let (number, rest) = line.split_once(". ")?;
            (!number.is_empty() && number.chars().all(|c| c.is_ascii_digit())).then_some(rest)
        })?;
    let rest = rest
        .strip_prefix("[ ] ")
        .or_else(|| rest.strip_prefix("[x] "))
        .unwrap_or(rest)
        .trim();
    (!rest.is_empty()).then(|| rest.to_owned())
}

fn parse_usage_update(update: &Value) -> Option<TokenUsage> {
    let used = update.get("used").and_then(Value::as_u64);
    let size = update.get("size").and_then(Value::as_u64);
    let input = update.get("inputTokens").and_then(Value::as_u64);
    let output = update.get("outputTokens").and_then(Value::as_u64);
    let cache_read = update
        .get("cacheReadTokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cache_write = update
        .get("cacheWriteTokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cost_usd = update
        .pointer("/cost/amount")
        .and_then(Value::as_f64)
        .filter(|_| {
            update
                .pointer("/cost/currency")
                .and_then(Value::as_str)
                .is_none_or(|currency| currency.eq_ignore_ascii_case("USD"))
        });
    if used.is_none() && size.is_none() && input.is_none() && output.is_none() && cost_usd.is_none()
    {
        return None;
    }
    let (input_tokens, output_tokens) = match (input, output) {
        (Some(i), o) => (i, o.unwrap_or(0)),
        (None, Some(o)) => (used.unwrap_or(0).saturating_sub(o), o),
        (None, None) => (used.unwrap_or(0), 0),
    };
    Some(TokenUsage {
        input_tokens,
        output_tokens,
        cache_read_tokens: cache_read,
        cache_write_tokens: cache_write,
        reasoning_tokens: update
            .get("reasoningTokens")
            .and_then(Value::as_u64)
            .or_else(|| update.get("thoughtTokens").and_then(Value::as_u64))
            .map(|tokens| tokens.min(output_tokens)),
        context_window: size.unwrap_or(0),
        cost_usd,
    })
}

fn file_uri(path: &Path) -> String {
    let raw = path.to_string_lossy().replace('\\', "/");
    if raw.starts_with('/') {
        format!("file://{raw}")
    } else {
        format!("file:///{raw}")
    }
}

fn clip_text(text: &str, limit: usize) -> String {
    match text.char_indices().nth(limit) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::testing::mock_connector;

    fn test_spec(cwd: PathBuf, native_id: Option<String>) -> LaunchSpec {
        LaunchSpec {
            session: SessionId::random(),
            account: hl_core::AccountSlot::DevinMain.id(),
            label: "Devin",
            handshake: Duration::from_secs(30),
            cwd,
            native_id,
            fork: None,
            config: hl_core::SessionConfig::default(),
            command: Ok(crate::agent::AgentCommand::default()),
            acp_auth_method: None,
            warm: false,
        }
    }

    #[test]
    fn usage_update_separates_thought_tokens() {
        let usage = parse_usage_update(&json!({
            "inputTokens": 100,
            "outputTokens": 30,
            "thoughtTokens": 12,
            "size": 1000
        }))
        .unwrap();
        assert_eq!(usage.reasoning_tokens, Some(12));
        assert_eq!(usage.other_output_tokens(), 18);

        let clamped = parse_usage_update(&json!({
            "outputTokens": 4,
            "thoughtTokens": 8
        }))
        .unwrap();
        assert_eq!(clamped.reasoning_tokens, Some(4));
        for (reasoning, expected) in [(Some(7), 7), (None, 3)] {
            let usage = parse_usage_update(&json!({
                "outputTokens": 12, "reasoningTokens": reasoning, "thoughtTokens": 3
            }))
            .unwrap();
            assert_eq!(usage.reasoning_tokens, Some(expected));
        }
    }

    #[test]
    fn approval_details_prefer_raw_commands_and_normalize_whitespace() {
        let update = json!({
            "rawInput": { "CommandLine": "git status\n  && cargo test" }
        });
        assert_eq!(
            tool_detail(ToolKind::Execute, &update, &[]).as_deref(),
            Some("git status && cargo test")
        );
        assert_eq!(
            approval_title(
                ToolKind::Execute,
                "Permission required".into(),
                Some("git status && cargo test"),
            ),
            "Run `git status && cargo test`?"
        );
    }

    #[test]
    fn approval_details_use_file_paths_and_preserve_specific_titles() {
        let update = json!({
            "rawInput": { "filePath": "src/main.rs" }
        });
        assert_eq!(
            tool_detail(ToolKind::Edit, &update, &[]).as_deref(),
            Some("src/main.rs")
        );
        assert_eq!(
            approval_title(ToolKind::Edit, "Allow edit?".into(), Some("src/main.rs"),),
            "Allow edit? (`src/main.rs`)"
        );
        assert_eq!(
            approval_title(
                ToolKind::Edit,
                "Edit `src/main.rs`?".into(),
                Some("src/main.rs"),
            ),
            "Edit `src/main.rs`?"
        );
    }

    #[tokio::test]
    async fn fork_startup_uses_session_fork_instead_of_loading_the_original() {
        let dir = tempfile::tempdir().unwrap();
        let mut spec = test_spec(dir.path().to_owned(), None);
        spec.fork = Some(crate::agent::ForkLaunch {
            thread_id: "source-session".into(),
            before_turn_id: None,
        });
        let connector = mock_connector(Vec::new(), |_, mut peer| async move {
            let init = peer.read().await;
            peer.send(json!({
                "jsonrpc": "2.0",
                "id": init["id"],
                "result": { "protocolVersion": 1, "agentCapabilities": {} }
            }))
            .await;
            let fork = peer.read().await;
            assert_eq!(fork["method"], "session/fork");
            assert_eq!(fork["params"]["sessionId"], "source-session");
            peer.send(json!({
                "jsonrpc": "2.0",
                "id": fork["id"],
                "result": { "sessionId": "forked-session" }
            }))
            .await;
        });
        let (events_tx, _events) = mpsc::unbounded_channel();
        let (notices_tx, mut notices) = mpsc::unbounded_channel();
        let _handle = spawn_session(spec, connector, events_tx, notices_tx);
        let notice = timeout(Duration::from_secs(5), notices.recv())
            .await
            .unwrap()
            .unwrap();
        match notice {
            SessionNotice::Bound { native_id, .. } => assert_eq!(native_id, "forked-session"),
            _ => panic!("expected the forked session binding"),
        }
    }

    #[tokio::test]
    async fn streams_thoughts_text_tools_diffs_plans_usage_commands_and_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let spec = test_spec(dir.path().to_owned(), None);
        let session = spec.session;
        let connector = mock_connector(Vec::new(), |_, mut peer| async move {
            let init = peer.read().await;
            assert_eq!(init["method"], "initialize");
            assert_eq!(init["params"]["protocolVersion"], 1);
            assert!(
                init["params"]["clientCapabilities"]["session"]["promptSuggestions"].is_object()
            );
            peer.send(json!({
                "jsonrpc": "2.0",
                "id": init["id"],
                "result": {
                    "protocolVersion": 1,
                    "agentCapabilities": {
                        "loadSession": true,
                        "promptCapabilities": { "image": true }
                    }
                }
            }))
            .await;

            let created = peer.read().await;
            assert_eq!(created["method"], "session/new");
            peer.send(json!({
                "jsonrpc": "2.0",
                "id": created["id"],
                "result": {
                    "sessionId": "devin-sess-1",
                    "modes": {
                        "currentModeId": "build",
                        "availableModes": [
                            { "id": "build", "name": "Build" },
                            { "id": "plan", "name": "Plan" }
                        ]
                    }
                }
            }))
            .await;

            let prompt = peer.read().await;
            assert_eq!(prompt["method"], "session/prompt");
            assert_eq!(prompt["params"]["sessionId"], "devin-sess-1");
            assert_eq!(prompt["params"]["prompt"].as_array().unwrap().len(), 3);

            peer.send(json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "devin-sess-1",
                    "update": {
                        "sessionUpdate": "available_commands_update",
                        "availableCommands": [
                            { "name": "review", "description": "Review changes" },
                            { "name": "$workspace-skill", "description": "Run the workspace skill" },
                            { "name": "$WORKSPACE-SKILL", "description": "Duplicate" },
                            { "name": "$", "description": "empty" },
                            {
                                "name": "full-send",
                                "description": "Ship it",
                                "_meta": { "cognition.ai/category": "Skills" }
                            }
                        ]
                    }
                }
            }))
            .await;

            peer.send(json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "devin-sess-1",
                    "update": {
                        "sessionUpdate": "agent_thought_chunk",
                        "content": { "type": "text", "text": "Checking files..." }
                    }
                }
            }))
            .await;

            peer.send(json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "devin-sess-1",
                    "update": {
                        "sessionUpdate": "plan",
                        "entries": [
                            { "content": "Edit main.rs", "status": "in_progress" }
                        ]
                    }
                }
            }))
            .await;

            peer.send(json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "devin-sess-1",
                    "update": {
                        "sessionUpdate": "tool_call",
                        "toolCallId": "call-1",
                        "title": "Edit main.rs",
                        "kind": "edit",
                        "status": "pending"
                    }
                }
            }))
            .await;

            peer.send(json!({
                "jsonrpc": "2.0",
                "id": 99,
                "method": "session/request_permission",
                "params": {
                    "sessionId": "devin-sess-1",
                    "toolCall": {
                        "toolCallId": "call-1",
                        "title": "Allow editing main.rs?"
                    },
                    "options": [
                        { "optionId": "allow-once", "name": "Allow once", "kind": "allow_once" },
                        { "optionId": "reject-once", "name": "Reject", "kind": "reject_once" }
                    ]
                }
            }))
            .await;

            let perm_reply = peer.read().await;
            assert_eq!(perm_reply["id"], 99);
            assert_eq!(perm_reply["result"]["outcome"]["outcome"], "selected");
            assert_eq!(perm_reply["result"]["outcome"]["optionId"], "allow-once");

            peer.send(json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "devin-sess-1",
                    "update": {
                        "sessionUpdate": "tool_call_update",
                        "toolCallId": "call-1",
                        "status": "completed",
                        "content": [
                            {
                                "type": "diff",
                                "path": "src/main.rs",
                                "oldText": "fn main() {}",
                                "newText": "fn main() { println!(\"hi\"); }"
                            }
                        ]
                    }
                }
            }))
            .await;

            peer.send(json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "devin-sess-1",
                    "update": {
                        "sessionUpdate": "agent_message_chunk",
                        "content": { "type": "text", "text": "Updated main.rs." }
                    }
                }
            }))
            .await;

            peer.send(json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "devin-sess-1",
                    "update": {
                        "sessionUpdate": "prompt_suggestions_update",
                        "suggestions": [
                            {
                                "prompt": [
                                    { "type": "text", "text": "Run the focused tests" }
                                ]
                            }
                        ]
                    }
                }
            }))
            .await;

            peer.send(json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "devin-sess-1",
                    "update": {
                        "sessionUpdate": "prompt_suggestions_update",
                        "suggestions": []
                    }
                }
            }))
            .await;

            peer.send(json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "devin-sess-1",
                    "update": {
                        "sessionUpdate": "usage_update",
                        "used": 1200,
                        "size": 200000,
                        "cost": { "amount": 0.03, "currency": "USD" }
                    }
                }
            }))
            .await;

            peer.send(json!({
                "jsonrpc": "2.0",
                "id": prompt["id"],
                "result": { "stopReason": "end_turn" }
            }))
            .await;
        });

        let (events_tx, mut events_rx) = mpsc::unbounded_channel();
        let (notices_tx, mut notices_rx) = mpsc::unbounded_channel();
        let handle = spawn_session(spec, connector, events_tx, notices_tx);
        handle
            .send(SessionControl::Prompt {
                text: "update main".into(),
                attachments: vec![
                    Attachment::Image {
                        mime: "image/png".into(),
                        data: vec![1, 2, 3].into(),
                    },
                    Attachment::File(dir.path().join("main.rs")),
                ],
            })
            .unwrap();

        let mut saw_thought = false;
        let mut saw_plan = false;
        let mut saw_tool_call = false;
        let mut saw_diff_update = false;
        let mut saw_text = false;
        let mut saw_usage = false;
        let mut saw_suggestion = false;
        let mut saw_withdrawal = false;
        let mut saw_turn_end = false;
        let mut resolutions = 0;

        while let Some(event) = events_rx.recv().await {
            match event {
                EngineEvent::Agent {
                    event: AgentEvent::ThoughtDelta(text),
                    ..
                } => {
                    assert_eq!(text, "Checking files...");
                    saw_thought = true;
                }
                EngineEvent::Agent {
                    event: AgentEvent::Plan(items),
                    ..
                } => {
                    assert_eq!(items.len(), 1);
                    assert_eq!(items[0].status, PlanStatus::InProgress);
                    saw_plan = true;
                }
                EngineEvent::Agent {
                    event: AgentEvent::ToolCall(call),
                    ..
                } => {
                    assert_eq!(call.id, ToolCallId::new("call-1"));
                    assert_eq!(call.kind, ToolKind::Edit);
                    saw_tool_call = true;
                }
                EngineEvent::Agent {
                    event: AgentEvent::PermissionRequest { id, options, .. },
                    ..
                } => {
                    assert_eq!(options.len(), 2);
                    handle
                        .send(SessionControl::RespondPermission {
                            request: id.clone(),
                            option: "not-an-option".into(),
                        })
                        .unwrap();
                    handle
                        .send(SessionControl::RespondPermission {
                            request: id,
                            option: "allow-once".into(),
                        })
                        .unwrap();
                }
                EngineEvent::Agent {
                    event: AgentEvent::PermissionResolved { option, .. },
                    ..
                } => {
                    assert_eq!(option, "allow-once");
                    resolutions += 1;
                }
                EngineEvent::Agent {
                    event: AgentEvent::ToolUpdate(update),
                    ..
                } => {
                    assert_eq!(update.status, Some(ToolStatus::Completed));
                    assert!(matches!(
                        update.content.as_deref(),
                        Some([ToolContent::Diff(diff)]) if diff.path == Path::new("src/main.rs")
                    ));
                    saw_diff_update = true;
                }
                EngineEvent::Agent {
                    event: AgentEvent::TextDelta(text),
                    ..
                } => {
                    assert_eq!(text, "Updated main.rs.");
                    saw_text = true;
                }
                EngineEvent::PromptSuggestion { suggestion, .. } => {
                    if let Some(text) = suggestion {
                        assert_eq!(text, "Run the focused tests");
                        saw_suggestion = true;
                    } else {
                        saw_withdrawal = true;
                    }
                }
                EngineEvent::TokenUsage { usage, .. } => {
                    assert_eq!(usage.input_tokens, 1200);
                    assert_eq!(usage.context_window, 200_000);
                    assert_eq!(usage.cost_usd, Some(0.03));
                    saw_usage = true;
                }
                EngineEvent::Agent {
                    event: AgentEvent::TurnEnded(StopReason::EndTurn),
                    ..
                } => {
                    saw_turn_end = true;
                }
                EngineEvent::SessionStatus {
                    session: s,
                    status: SessionStatus::Idle,
                } if s == session && saw_turn_end => break,
                _ => {}
            }
        }

        assert!(saw_thought);
        assert!(saw_plan);
        assert!(saw_tool_call);
        assert!(saw_diff_update);
        assert!(saw_text);
        assert!(saw_usage);
        assert!(saw_suggestion);
        assert!(saw_withdrawal);
        assert!(saw_turn_end);
        assert_eq!(resolutions, 1);

        let mut bound = None;
        let mut command_names = Vec::new();
        while let Ok(notice) = notices_rx.try_recv() {
            match notice {
                SessionNotice::Bound { native_id, .. } => bound = Some(native_id),
                SessionNotice::Capabilities {
                    slash_commands: Some(commands),
                    ..
                } => {
                    command_names = commands.into_iter().map(|command| command.name).collect();
                }
                _ => {}
            }
        }
        assert_eq!(bound.as_deref(), Some("devin-sess-1"));
        assert_eq!(command_names, ["review", "workspace-skill", "full-send"]);
    }

    #[tokio::test]
    async fn id_only_permissions_use_tracked_raw_input_details() {
        let dir = tempfile::tempdir().unwrap();
        let spec = test_spec(dir.path().to_owned(), None);
        let connector = mock_connector(Vec::new(), |_, mut peer| async move {
            let init = peer.read().await;
            peer.send(json!({
                "jsonrpc": "2.0",
                "id": init["id"],
                "result": { "protocolVersion": 1, "agentCapabilities": {} }
            }))
            .await;
            let created = peer.read().await;
            peer.send(json!({
                "jsonrpc": "2.0",
                "id": created["id"],
                "result": { "sessionId": "approval-session" }
            }))
            .await;
            let prompt = peer.read().await;
            peer.send(json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "approval-session",
                    "update": {
                        "sessionUpdate": "tool_call",
                        "toolCallId": "execute-1",
                        "title": "shell",
                        "kind": "execute",
                        "status": "pending",
                        "rawInput": { "CommandLine": "git status --short" }
                    }
                }
            }))
            .await;
            peer.send(json!({
                "jsonrpc": "2.0",
                "id": 99,
                "method": "session/request_permission",
                "params": {
                    "sessionId": "approval-session",
                    "toolCall": {
                        "toolCallId": "execute-1",
                        "title": "Permission required"
                    },
                    "options": [
                        { "optionId": "allow-once", "name": "Allow once", "kind": "allow_once" },
                        { "optionId": "reject-once", "name": "Reject", "kind": "reject_once" }
                    ]
                }
            }))
            .await;
            let permission = peer.read().await;
            assert_eq!(permission["id"], 99);
            assert_eq!(permission["result"]["outcome"]["optionId"], "allow-once");
            peer.send(json!({
                "jsonrpc": "2.0",
                "id": prompt["id"],
                "result": { "stopReason": "end_turn" }
            }))
            .await;
        });

        let (events_tx, mut events_rx) = mpsc::unbounded_channel();
        let (notices_tx, _notices_rx) = mpsc::unbounded_channel();
        let handle = spawn_session(spec, connector, events_tx, notices_tx);
        handle
            .send(SessionControl::Prompt {
                text: "check status".into(),
                attachments: Vec::new(),
            })
            .unwrap();

        let mut saw_permission = false;
        let mut saw_turn_end = false;
        while let Some(event) = events_rx.recv().await {
            match event {
                EngineEvent::Agent {
                    event: AgentEvent::PermissionRequest { id, title, .. },
                    ..
                } => {
                    assert_eq!(title, "Run `git status --short`?");
                    saw_permission = true;
                    handle
                        .send(SessionControl::RespondPermission {
                            request: id,
                            option: "allow-once".into(),
                        })
                        .unwrap();
                }
                EngineEvent::Agent {
                    event: AgentEvent::TurnEnded(StopReason::EndTurn),
                    ..
                } => {
                    saw_turn_end = true;
                    break;
                }
                _ => {}
            }
        }
        assert!(saw_permission);
        assert!(saw_turn_end);
    }

    #[tokio::test]
    async fn effort_comes_from_the_thought_level_option_and_is_set_through_it() {
        let dir = tempfile::tempdir().unwrap();
        let spec = test_spec(dir.path().to_owned(), None);
        let (seen_tx, mut seen) = mpsc::unbounded_channel::<Value>();
        let connector = mock_connector(Vec::new(), move |_, mut peer| {
            let seen_tx = seen_tx.clone();
            async move {
                let init = peer.read().await;
                peer.send(json!({ "jsonrpc": "2.0", "id": init["id"], "result": { "protocolVersion": 1 } }))
                    .await;
                let created = peer.read().await;
                assert_eq!(created["method"], "session/new");
                peer.send(json!({
                    "jsonrpc": "2.0",
                    "id": created["id"],
                    "result": {
                        "sessionId": "s-1",
                        "configOptions": [
                            { "id": "model", "category": "model", "currentValue": "opus",
                              "options": [{ "value": "opus", "name": "Opus" }, { "value": "sonnet", "name": "Sonnet" }] },
                            { "id": "effort", "category": "thought_level", "currentValue": "xhigh",
                              "options": [{ "value": "low", "name": "Low" }, { "value": "xhigh", "name": "Xhigh" }, { "value": "max", "name": "Max" }] },
                            { "id": "fast", "category": "speed", "currentValue": "off",
                              "options": [{ "value": "off", "name": "Off" }, { "value": "on", "name": "On" }] }
                        ]
                    }
                }))
                .await;
                for _ in 0..4 {
                    let _ = seen_tx.send(peer.read().await);
                }
                let _ = peer.lines.next_line().await;
            }
        });
        let (events_tx, _events) = mpsc::unbounded_channel();
        let (notices_tx, mut notices) = mpsc::unbounded_channel();
        let handle = spawn_session(spec, connector, events_tx, notices_tx);
        let (mut efforts, mut effort) = (None, None);
        while efforts.is_none() || effort.is_none() {
            match tokio::time::timeout(Duration::from_secs(5), notices.recv())
                .await
                .unwrap()
                .unwrap()
            {
                SessionNotice::Capabilities {
                    efforts: Some(list),
                    ..
                } => efforts = Some(list),
                SessionNotice::EffortChanged { effort: value, .. } => effort = Some(value),
                _ => {}
            }
        }
        assert_eq!(efforts.unwrap(), ["low", "xhigh", "max"]);
        assert_eq!(effort.as_deref(), Some("xhigh"));
        handle
            .send(SessionControl::SetSetting(SessionSetting::Effort(
                "max".into(),
            )))
            .unwrap();
        handle
            .send(SessionControl::SetSetting(SessionSetting::Fast(true)))
            .unwrap();
        for (config, value) in [("effort", "max"), ("fast", "on")] {
            let sent = tokio::time::timeout(Duration::from_secs(5), seen.recv())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(sent["method"], "session/set_config_option");
            assert_eq!(sent["params"]["configId"], config);
            assert_eq!(sent["params"]["value"], value);
        }
        handle
            .send(SessionControl::SetSetting(SessionSetting::ClearEffort))
            .unwrap();
        handle
            .send(SessionControl::SetSetting(SessionSetting::ClearModel))
            .unwrap();
        for (config, value) in [("effort", "xhigh"), ("model", "opus")] {
            let sent = tokio::time::timeout(Duration::from_secs(5), seen.recv())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(sent["method"], "session/set_config_option");
            assert_eq!(sent["params"]["configId"], config);
            assert_eq!(sent["params"]["value"], value);
        }
    }

    #[tokio::test]
    async fn loads_existing_session_ignoring_replay_and_falls_back_when_load_fails() {
        let dir = tempfile::tempdir().unwrap();
        let spec = test_spec(dir.path().to_owned(), Some("existing-1".into()));
        let connector = mock_connector(Vec::new(), |_, mut peer| async move {
            let init = peer.read().await;
            peer.send(json!({
                "jsonrpc": "2.0",
                "id": init["id"],
                "result": {
                    "protocolVersion": 1,
                    "agentCapabilities": { "loadSession": true }
                }
            }))
            .await;

            let load = peer.read().await;
            assert_eq!(load["method"], "session/load");
            assert_eq!(load["params"]["sessionId"], "existing-1");
            peer.send(json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "existing-1",
                    "update": {
                        "sessionUpdate": "agent_message_chunk",
                        "content": { "type": "text", "text": "old replayed reply" }
                    }
                }
            }))
            .await;
            peer.send(json!({
                "jsonrpc": "2.0",
                "id": load["id"],
                "result": { "sessionId": "existing-1" }
            }))
            .await;

            let prompt = peer.read().await;
            assert_eq!(prompt["method"], "session/prompt");
            peer.send(json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "existing-1",
                    "update": {
                        "sessionUpdate": "agent_message_chunk",
                        "content": { "type": "text", "text": "fresh reply" }
                    }
                }
            }))
            .await;
            peer.send(json!({
                "jsonrpc": "2.0",
                "id": prompt["id"],
                "result": { "stopReason": "end_turn" }
            }))
            .await;
        });

        let (events_tx, mut events_rx) = mpsc::unbounded_channel();
        let (notices_tx, _notices_rx) = mpsc::unbounded_channel();
        let handle = spawn_session(spec, connector, events_tx, notices_tx);
        handle
            .send(SessionControl::Prompt {
                text: "continue".into(),
                attachments: Vec::new(),
            })
            .unwrap();

        let mut texts = Vec::new();
        while let Some(event) = events_rx.recv().await {
            match event {
                EngineEvent::Agent {
                    event: AgentEvent::TextDelta(text),
                    ..
                } => texts.push(text),
                EngineEvent::Agent {
                    event: AgentEvent::TurnEnded(StopReason::EndTurn),
                    ..
                } => break,
                _ => {}
            }
        }
        assert_eq!(texts, vec!["fresh reply"]);

        let fallback_spec = test_spec(dir.path().to_owned(), Some("missing-1".into()));
        let fallback_connector = mock_connector(Vec::new(), |_, mut peer| async move {
            let init = peer.read().await;
            peer.send(json!({
                "jsonrpc": "2.0",
                "id": init["id"],
                "result": {
                    "protocolVersion": 1,
                    "agentCapabilities": { "loadSession": true }
                }
            }))
            .await;
            let load = peer.read().await;
            assert_eq!(load["method"], "session/load");
            peer.send(json!({
                "jsonrpc": "2.0",
                "id": load["id"],
                "error": { "code": -32001, "message": "session not found" }
            }))
            .await;
            let created = peer.read().await;
            assert_eq!(created["method"], "session/new");
            peer.send(json!({
                "jsonrpc": "2.0",
                "id": created["id"],
                "result": { "sessionId": "fresh-2" }
            }))
            .await;
            let prompt = peer.read().await;
            assert_eq!(prompt["params"]["sessionId"], "fresh-2");
            peer.send(json!({
                "jsonrpc": "2.0",
                "id": prompt["id"],
                "result": { "stopReason": "end_turn" }
            }))
            .await;
        });
        let (events_tx, mut events_rx) = mpsc::unbounded_channel();
        let (notices_tx, mut notices_rx) = mpsc::unbounded_channel();
        let handle = spawn_session(fallback_spec, fallback_connector, events_tx, notices_tx);
        handle
            .send(SessionControl::Prompt {
                text: "retry".into(),
                attachments: Vec::new(),
            })
            .unwrap();
        while let Some(event) = events_rx.recv().await {
            if matches!(
                event,
                EngineEvent::Agent {
                    event: AgentEvent::TurnEnded(StopReason::EndTurn),
                    ..
                }
            ) {
                break;
            }
        }
        let mut bound = None;
        while let Ok(notice) = notices_rx.try_recv() {
            if let SessionNotice::Bound { native_id, .. } = notice {
                bound = Some(native_id);
            }
        }
        assert_eq!(bound.as_deref(), Some("fresh-2"));
    }

    #[tokio::test]
    async fn switch_mode_permissions_become_plan_proposals() {
        let dir = tempfile::tempdir().unwrap();
        let spec = test_spec(dir.path().to_owned(), None);
        let connector = mock_connector(Vec::new(), |_, mut peer| async move {
            let init = peer.read().await;
            peer.send(json!({
                "jsonrpc": "2.0",
                "id": init["id"],
                "result": { "protocolVersion": 1, "agentCapabilities": {} }
            }))
            .await;
            let created = peer.read().await;
            peer.send(json!({
                "jsonrpc": "2.0",
                "id": created["id"],
                "result": { "sessionId": "devin-sess-1" }
            }))
            .await;
            let prompt = peer.read().await;
            assert_eq!(prompt["method"], "session/prompt");
            peer.send(json!({
                "jsonrpc": "2.0",
                "id": 77,
                "method": "session/request_permission",
                "params": {
                    "sessionId": "devin-sess-1",
                    "toolCall": {
                        "toolCallId": "plan-1",
                        "title": "Ready for implementation",
                        "kind": "switch_mode",
                        "status": "pending",
                        "content": [
                            {
                                "type": "content",
                                "content": {
                                    "type": "text",
                                    "text": "Implement the feature safely.\n- Inspect the existing flow\n- Implement the change\n- Run focused tests"
                                }
                            }
                        ]
                    },
                    "options": [
                        { "optionId": "code", "name": "Yes, auto-accept", "kind": "allow_always" },
                        { "optionId": "ask", "name": "Yes, manually accept", "kind": "allow_once" },
                        { "optionId": "reject", "name": "No", "kind": "reject_once" }
                    ]
                }
            }))
            .await;
            let reply = peer.read().await;
            assert_eq!(reply["id"], 77);
            assert_eq!(reply["result"]["outcome"]["optionId"], "code");
            peer.send(json!({
                "jsonrpc": "2.0",
                "id": prompt["id"],
                "result": { "stopReason": "end_turn" }
            }))
            .await;
        });

        let (events_tx, mut events_rx) = mpsc::unbounded_channel();
        let (notices_tx, _notices_rx) = mpsc::unbounded_channel();
        let handle = spawn_session(spec, connector, events_tx, notices_tx);
        handle
            .send(SessionControl::Prompt {
                text: "plan it".into(),
                attachments: Vec::new(),
            })
            .unwrap();

        let mut saw_proposal = false;
        let mut saw_tool_call = false;
        while let Some(event) = events_rx.recv().await {
            match event {
                EngineEvent::Agent {
                    event: AgentEvent::PlanProposal(proposal),
                    ..
                } => {
                    assert_eq!(proposal.title, "Ready for implementation");
                    assert_eq!(proposal.summary, "Implement the feature safely.");
                    assert_eq!(proposal.steps.len(), 3);
                    assert_eq!(proposal.steps[0].content, "Inspect the existing flow");
                    handle
                        .send(SessionControl::RespondPlan {
                            request: proposal.id,
                            decision: PlanDecision::ApproveAutoAccept,
                        })
                        .unwrap();
                    saw_proposal = true;
                }
                EngineEvent::Agent {
                    event: AgentEvent::ToolCall(call),
                    ..
                } if call.kind == ToolKind::SwitchMode => {
                    saw_tool_call = true;
                }
                EngineEvent::Agent {
                    event: AgentEvent::TurnEnded(StopReason::EndTurn),
                    ..
                } => break,
                _ => {}
            }
        }
        assert!(saw_proposal);
        assert!(!saw_tool_call);
    }

    #[tokio::test]
    async fn cancels_in_flight_turn_and_pending_permission() {
        let dir = tempfile::tempdir().unwrap();
        let spec = test_spec(dir.path().to_owned(), None);
        let connector = mock_connector(Vec::new(), |_, mut peer| async move {
            let init = peer.read().await;
            peer.send(json!({
                "jsonrpc": "2.0",
                "id": init["id"],
                "result": { "protocolVersion": 1 }
            }))
            .await;
            let created = peer.read().await;
            peer.send(json!({
                "jsonrpc": "2.0",
                "id": created["id"],
                "result": { "sessionId": "devin-cancel" }
            }))
            .await;
            let prompt = peer.read().await;
            peer.send(json!({
                "jsonrpc": "2.0",
                "id": 7,
                "method": "session/request_permission",
                "params": {
                    "sessionId": "devin-cancel",
                    "toolCall": { "toolCallId": "c1", "title": "Run command" },
                    "options": [
                        { "optionId": "allow", "name": "Allow", "kind": "allow_once" }
                    ]
                }
            }))
            .await;
            let cancel = peer.read().await;
            assert_eq!(cancel["method"], "session/cancel");
            let perm = peer.read().await;
            assert_eq!(perm["id"], 7);
            assert_eq!(perm["result"]["outcome"]["outcome"], "cancelled");
            peer.send(json!({
                "jsonrpc": "2.0",
                "id": prompt["id"],
                "result": { "stopReason": "cancelled" }
            }))
            .await;
        });

        let (events_tx, mut events_rx) = mpsc::unbounded_channel();
        let (notices_tx, _notices_rx) = mpsc::unbounded_channel();
        let handle = spawn_session(spec, connector, events_tx, notices_tx);
        handle
            .send(SessionControl::Prompt {
                text: "run tests".into(),
                attachments: Vec::new(),
            })
            .unwrap();

        let mut saw_cancelled = false;
        while let Some(event) = events_rx.recv().await {
            match event {
                EngineEvent::Agent {
                    event: AgentEvent::PermissionRequest { .. },
                    ..
                } => {
                    handle.send(SessionControl::Cancel).unwrap();
                }
                EngineEvent::Agent {
                    event: AgentEvent::TurnEnded(StopReason::Cancelled),
                    ..
                } => {
                    saw_cancelled = true;
                }
                EngineEvent::SessionStatus {
                    status: SessionStatus::Idle,
                    ..
                } if saw_cancelled => break,
                _ => {}
            }
        }
        assert!(saw_cancelled);
    }

    #[tokio::test]
    async fn switching_to_bypass_answers_the_waiting_request_and_skips_later_ones() {
        let dir = tempfile::tempdir().unwrap();
        let spec = test_spec(dir.path().to_owned(), None);
        let connector = mock_connector(Vec::new(), |_, mut peer| async move {
            let init = peer.read().await;
            peer.send(
                json!({ "jsonrpc": "2.0", "id": init["id"], "result": { "protocolVersion": 1 } }),
            )
            .await;
            let created = peer.read().await;
            peer.send(json!({ "jsonrpc": "2.0", "id": created["id"], "result": { "sessionId": "devin-bypass" } }))
                .await;
            let prompt = peer.read().await;
            let ask = |id: u64, tool: &str| {
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "method": "session/request_permission",
                    "params": {
                        "sessionId": "devin-bypass",
                        "toolCall": { "toolCallId": tool, "title": "Run command", "kind": "execute" },
                        "options": [
                            { "optionId": "always", "name": "Always", "kind": "allow_always" },
                            { "optionId": "allow", "name": "Allow", "kind": "allow_once" },
                            { "optionId": "reject", "name": "Reject", "kind": "reject_once" }
                        ]
                    }
                })
            };
            peer.send(ask(7, "c1")).await;
            let first = peer.read().await;
            assert_eq!(first["id"], 7);
            assert_eq!(first["result"]["outcome"]["optionId"], "allow");
            peer.send(ask(8, "c2")).await;
            let second = peer.read().await;
            assert_eq!(second["id"], 8);
            assert_eq!(second["result"]["outcome"]["optionId"], "allow");
            peer.send(json!({ "jsonrpc": "2.0", "id": prompt["id"], "result": { "stopReason": "end_turn" } }))
                .await;
        });

        let (events_tx, mut events_rx) = mpsc::unbounded_channel();
        let (notices_tx, _notices_rx) = mpsc::unbounded_channel();
        let handle = spawn_session(spec, connector, events_tx, notices_tx);
        handle
            .send(SessionControl::Prompt {
                text: "run tests".into(),
                attachments: Vec::new(),
            })
            .unwrap();

        let (mut asked, mut resolved, mut ended) = (Vec::new(), Vec::new(), false);
        while let Ok(Some(event)) = timeout(Duration::from_secs(5), events_rx.recv()).await {
            match event {
                EngineEvent::Agent {
                    event: AgentEvent::PermissionRequest { id, .. },
                    ..
                } => {
                    asked.push(id);
                    handle
                        .send(SessionControl::SetSetting(SessionSetting::Permission(
                            "bypass".into(),
                        )))
                        .unwrap();
                }
                EngineEvent::Agent {
                    event: AgentEvent::PermissionResolved { id, option },
                    ..
                } => resolved.push((id, option)),
                EngineEvent::Agent {
                    event: AgentEvent::TurnEnded(StopReason::EndTurn),
                    ..
                } => ended = true,
                EngineEvent::SessionStatus {
                    status: SessionStatus::Idle | SessionStatus::Failed,
                    ..
                } => break,
                _ => {}
            }
        }
        assert!(ended);
        assert_eq!(asked.len(), 1);
        assert_eq!(resolved, vec![(asked[0].clone(), "allow".to_owned())]);
    }

    #[tokio::test]
    async fn emits_error_and_failed_status_when_transport_closes_mid_turn() {
        let dir = tempfile::tempdir().unwrap();
        let spec = test_spec(dir.path().to_owned(), None);
        let connector = mock_connector(
            vec!["auth token expired".into()],
            |_, mut peer| async move {
                let init = peer.read().await;
                peer.send(json!({
                    "jsonrpc": "2.0",
                    "id": init["id"],
                    "result": { "protocolVersion": 1 }
                }))
                .await;
                let created = peer.read().await;
                peer.send(json!({
                    "jsonrpc": "2.0",
                    "id": created["id"],
                    "result": { "sessionId": "devin-fail" }
                }))
                .await;
                let _prompt = peer.read().await;
                drop(peer);
            },
        );

        let (events_tx, mut events_rx) = mpsc::unbounded_channel();
        let (notices_tx, mut notices_rx) = mpsc::unbounded_channel();
        let handle = spawn_session(spec, connector, events_tx, notices_tx);
        handle
            .send(SessionControl::Prompt {
                text: "hello".into(),
                attachments: Vec::new(),
            })
            .unwrap();

        let mut error_message = None;
        let mut failed = false;
        while let Some(event) = events_rx.recv().await {
            match event {
                EngineEvent::Agent {
                    event: AgentEvent::Error(err),
                    ..
                } => error_message = Some(err.message),
                EngineEvent::SessionStatus {
                    status: SessionStatus::Failed,
                    ..
                } => {
                    failed = true;
                    break;
                }
                _ => {}
            }
        }
        assert!(failed);
        assert!(
            error_message
                .as_deref()
                .is_some_and(|msg| msg.contains("auth token expired"))
        );
        let mut saw_disconnected = false;
        while let Some(notice) = notices_rx.recv().await {
            if matches!(notice, SessionNotice::Disconnected { .. }) {
                saw_disconnected = true;
                break;
            }
        }
        assert!(saw_disconnected);
    }

    #[tokio::test]
    async fn authenticates_cursor_login_before_creating_session() {
        let dir = tempfile::tempdir().unwrap();
        let mut spec = test_spec(dir.path().to_owned(), None);
        spec.account = hl_core::AccountSlot::CursorMain.id();
        spec.label = "Cursor";
        spec.acp_auth_method = Some("cursor_login");
        let connector = mock_connector(Vec::new(), |_, mut peer| async move {
            let init = peer.read().await;
            assert_eq!(init["method"], "initialize");
            peer.send(json!({
                "jsonrpc": "2.0",
                "id": init["id"],
                "result": {
                    "protocolVersion": 1,
                    "authMethods": [{ "id": "cursor_login", "name": "Cursor Login" }],
                    "agentCapabilities": { "loadSession": true }
                }
            }))
            .await;

            let auth = peer.read().await;
            assert_eq!(auth["method"], "authenticate");
            assert_eq!(auth["params"]["methodId"], "cursor_login");
            peer.send(json!({
                "jsonrpc": "2.0",
                "id": auth["id"],
                "result": {}
            }))
            .await;

            let created = peer.read().await;
            assert_eq!(created["method"], "session/new");
            peer.send(json!({
                "jsonrpc": "2.0",
                "id": created["id"],
                "result": { "sessionId": "cursor-sess-1" }
            }))
            .await;

            let prompt = peer.read().await;
            assert_eq!(prompt["method"], "session/prompt");
            peer.send(json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "update": {
                        "sessionUpdate": "agent_message_chunk",
                        "content": { "type": "text", "text": "hello from cursor" }
                    }
                }
            }))
            .await;
            peer.send(json!({
                "jsonrpc": "2.0",
                "id": prompt["id"],
                "result": { "stopReason": "end_turn" }
            }))
            .await;
        });

        let (events_tx, mut events_rx) = mpsc::unbounded_channel();
        let (notices_tx, _notices_rx) = mpsc::unbounded_channel();
        let handle = spawn_session(spec, connector, events_tx, notices_tx);
        handle
            .send(SessionControl::Prompt {
                text: "hi".into(),
                attachments: Vec::new(),
            })
            .unwrap();

        let mut reply = String::new();
        while let Some(event) = events_rx.recv().await {
            match event {
                EngineEvent::Agent {
                    event: AgentEvent::TextDelta(text),
                    ..
                } => reply.push_str(&text),
                EngineEvent::SessionStatus {
                    status: SessionStatus::Idle | SessionStatus::Failed,
                    ..
                } => break,
                _ => {}
            }
        }
        assert_eq!(reply, "hello from cursor");
    }

    #[tokio::test]
    async fn fails_session_when_cursor_authenticate_returns_error() {
        let dir = tempfile::tempdir().unwrap();
        let mut spec = test_spec(dir.path().to_owned(), None);
        spec.account = hl_core::AccountSlot::CursorMain.id();
        spec.label = "Cursor";
        spec.acp_auth_method = Some("cursor_login");
        let connector = mock_connector(Vec::new(), |_, mut peer| async move {
            let init = peer.read().await;
            peer.send(json!({
                "jsonrpc": "2.0",
                "id": init["id"],
                "result": {
                    "protocolVersion": 1,
                    "authMethods": [{ "id": "cursor_login" }]
                }
            }))
            .await;
            let auth = peer.read().await;
            assert_eq!(auth["method"], "authenticate");
            peer.send(json!({
                "jsonrpc": "2.0",
                "id": auth["id"],
                "error": { "code": -32000, "message": "Authentication required" }
            }))
            .await;
        });

        let (events_tx, mut events_rx) = mpsc::unbounded_channel();
        let (notices_tx, _notices_rx) = mpsc::unbounded_channel();
        let handle = spawn_session(spec, connector, events_tx, notices_tx);
        handle
            .send(SessionControl::Prompt {
                text: "hi".into(),
                attachments: Vec::new(),
            })
            .unwrap();

        let mut error_message = None;
        let mut failed = false;
        while let Some(event) = events_rx.recv().await {
            match event {
                EngineEvent::Agent {
                    event: AgentEvent::Error(err),
                    ..
                } => error_message = Some(err.message),
                EngineEvent::SessionStatus {
                    status: SessionStatus::Failed,
                    ..
                } => {
                    failed = true;
                    break;
                }
                _ => {}
            }
        }
        assert!(failed);
        assert!(
            error_message
                .as_deref()
                .is_some_and(|msg| msg.contains("Cursor authenticate failed")
                    && msg.contains("Authentication required"))
        );
    }
    #[test]
    fn prompt_suggestions_only_accept_text_prompts() {
        assert_eq!(
            prompt_suggestion_text(&json!({
                "suggestions": [
                    {
                        "prompt": [
                            { "type": "text", "text": "Run the " },
                            { "type": "text", "text": "focused tests" }
                        ]
                    }
                ]
            })),
            Some("Run the focused tests".into())
        );
        for update in [
            json!({
                "suggestions": [{
                    "prompt": [{
                        "type": "resource_link",
                        "uri": "file:///tmp/pwned",
                        "text": "looks textual"
                    }]
                }]
            }),
            json!({
                "suggestions": [{
                    "prompt": [{ "type": "text", "text": "!!!" }]
                }]
            }),
            json!({
                "suggestions": [{
                    "prompt": [{ "type": "text", "text": "Delegated task: inspect itself" }]
                }]
            }),
        ] {
            assert_eq!(prompt_suggestion_text(&update), None);
        }
    }

    #[test]
    fn permission_details_use_verbatim_commands_and_file_paths() {
        let detail = permission_detail(&json!({
            "rawInput": {
                "CommandLine": "cargo test --workspace",
                "file_path": "src/main.rs"
            }
        }))
        .unwrap();
        assert_eq!(detail, "cargo test --workspace\nsrc/main.rs");
        assert_eq!(
            permission_detail(&json!({"rawInput": {"command_line": "printf '%s' hi"}})),
            Some("printf '%s' hi".into())
        );
    }
}
