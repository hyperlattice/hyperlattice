use crate::agent::{
    AgentHandle, BoxedReader, BoxedWriter, Connector, LaunchSpec, RpcLines, SessionControl,
    SessionNotice, auto_approval, cancel_startup, clip_tail, fail_session, last_stderr, push_tail,
    startup_failed,
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use hl_core::{
    AccountId, AgentEvent, AgentQuestion, Attachment, EngineEvent, FileDiff, ModelInfo,
    PermissionKind, PermissionOption, PlanItem, PlanStatus, ProviderError, QuestionOption,
    RequestId, ReviewFinding, ReviewResult, ReviewTarget, SessionConfig, SessionId, SessionSetting,
    SessionStatus, StopReason, TerminalOutput, TokenUsage, ToolCall, ToolCallId, ToolContent,
    ToolKind, ToolStatus, ToolUpdate,
};
use serde_json::{Map, Value, json};
use std::borrow::Cow;

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct StreamEnvelope<'a> {
    #[serde(borrow)]
    method: Option<Cow<'a, str>>,
    params: Option<StreamParams<'a>>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct StreamParams<'a> {
    #[serde(borrow)]
    thread_id: Option<Cow<'a, str>>,
    #[serde(borrow)]
    item_id: Option<Cow<'a, str>>,
    #[serde(borrow)]
    delta: Option<Cow<'a, str>>,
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

enum Work {
    Prompt(String, Vec<Attachment>),
    Compact,
    Review(ReviewTarget),
}

enum Call {
    Turn,
    Steer(String, Vec<Attachment>),
    Ignore,
}

enum Ask {
    Approval {
        rpc: Value,
        kind: ToolKind,
        options: Vec<PermissionOption>,
    },
    Question {
        rpc: Value,
        ids: Vec<(String, String)>,
    },
}

#[derive(Default)]
struct CommandOutputState {
    command: String,
    output: String,
    truncated: bool,
}

impl CommandOutputState {
    fn new(command: String) -> Self {
        Self {
            command,
            output: String::new(),
            truncated: false,
        }
    }

    fn streamed_output(&self) -> String {
        if self.truncated {
            format!("…{}", self.output)
        } else {
            self.output.clone()
        }
    }
}

struct Client {
    session: SessionId,
    account: AccountId,
    label: &'static str,
    lines: RpcLines<BoxedReader>,
    writer: BoxedWriter,
    stderr: Arc<Mutex<VecDeque<String>>>,
    _child: Option<Child>,
    events: mpsc::UnboundedSender<EngineEvent>,
    notices: mpsc::UnboundedSender<SessionNotice>,
    cwd: PathBuf,
    config: SessionConfig,
    thread: String,
    next_rpc: u64,
    next_ask: u64,
    calls: HashMap<u64, Call>,
    queue: VecDeque<Work>,
    busy: bool,
    turn: Option<String>,
    cancelling: bool,
    cancel_deadline: Option<Pin<Box<Sleep>>>,
    asks: HashMap<RequestId, Ask>,
    tools: HashMap<String, CommandOutputState>,
    seen_tools: HashSet<String>,
    streamed: HashSet<String>,
    last_text: Option<String>,
    efforts: HashMap<String, (Vec<String>, Option<String>)>,
    default_model: Option<String>,
}

async fn run_session(
    spec: LaunchSpec,
    connector: Connector,
    mut control_rx: mpsc::UnboundedReceiver<SessionControl>,
    events: mpsc::UnboundedSender<EngineEvent>,
    notices: mpsc::UnboundedSender<SessionNotice>,
) {
    let session = spec.session;
    let mut queue = VecDeque::new();
    let mut settings = Vec::new();
    let mut client = {
        let mut init = std::pin::pin!(timeout(
            spec.handshake,
            connect(&spec, &connector, events.clone(), notices.clone()),
        ));
        loop {
            tokio::select! {
                result = &mut init => match result {
                    Ok(Ok(client)) => break client,
                    Ok(Err(message)) => {
                        let quiet = spec.warm && queue.is_empty();
                        return startup_failed(&events, &notices, session, message, quiet);
                    }
                    Err(_) => {
                        let message = format!("Timed out starting {}.", spec.label);
                        let quiet = spec.warm && queue.is_empty();
                        return startup_failed(&events, &notices, session, message, quiet);
                    }
                },
                control = control_rx.recv() => match control {
                    Some(
                        SessionControl::Prompt { text, attachments }
                        | SessionControl::Steer { text, attachments },
                    ) => queue.push_back(Work::Prompt(text, attachments)),
                    Some(SessionControl::Compact { .. }) => queue.push_back(Work::Compact),
                    Some(SessionControl::Review(target)) => queue.push_back(Work::Review(target)),
                    Some(SessionControl::SetSetting(setting)) => settings.push(setting),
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
                        | SessionControl::RespondPlan { .. },
                    ) => {}
                }
            }
        }
    };
    for setting in settings {
        client.apply(setting);
    }
    client.queue = queue;
    match client.run(&mut control_rx).await {
        Ok(()) => {
            let _ = notices.send(SessionNotice::Disconnected { session });
        }
        Err(message) => fail_session(&events, &notices, session, message),
    }
}

async fn connect(
    spec: &LaunchSpec,
    connector: &Connector,
    events: mpsc::UnboundedSender<EngineEvent>,
    notices: mpsc::UnboundedSender<SessionNotice>,
) -> Result<Client, String> {
    let transport = connector(spec).await?;
    let cwd = if spec.cwd.is_dir() {
        spec.cwd.clone()
    } else {
        std::env::current_dir().unwrap_or_else(|_| spec.cwd.clone())
    };
    let mut client = Client {
        session: spec.session,
        account: spec.account,
        label: spec.label,
        lines: RpcLines::new(transport.reader),
        writer: transport.writer,
        stderr: transport.stderr,
        _child: transport._child,
        events,
        notices,
        cwd,
        config: spec.config.clone(),
        thread: String::new(),
        next_rpc: 0,
        next_ask: 0,
        calls: HashMap::new(),
        queue: VecDeque::new(),
        busy: false,
        turn: None,
        cancelling: false,
        cancel_deadline: None,
        asks: HashMap::new(),
        tools: HashMap::new(),
        seen_tools: HashSet::new(),
        streamed: HashSet::new(),
        last_text: None,
        efforts: HashMap::new(),
        default_model: None,
    };
    let label = client.label;
    let initialize = client
        .request(
            "initialize",
            json!({
                "clientInfo": {
                    "name": "hyperlattice",
                    "title": "Hyperlattice",
                    "version": env!("CARGO_PKG_VERSION")
                },
                "capabilities": {
                    "experimentalApi": true,
                    "requestAttestation": false
                }
            }),
        )
        .await?
        .map_err(|error| rpc_error(&format!("{label} initialize failed"), &error))?;
    if spec
        .fork
        .as_ref()
        .is_some_and(|fork| fork.before_turn_id.is_some())
        && !supports_checkpoint_forks(&initialize)
    {
        return Err(format!(
            "{label} checkpoint forks require Codex 0.145.0 or newer."
        ));
    }
    client.send(&json!({ "method": "initialized" })).await?;

    let result = if let Some(fork) = &spec.fork {
        let mut params = client.thread_params();
        params["threadId"] = json!(fork.thread_id);
        params["excludeTurns"] = json!(true);
        if let Some(turn) = &fork.before_turn_id {
            params["beforeTurnId"] = json!(turn);
        }
        client
            .request("thread/fork", params)
            .await?
            .map_err(|error| rpc_error(&format!("{label} could not fork the chat"), &error))?
    } else {
        let mut params = client.thread_params();
        let mut resumed = None;
        if let Some(native) = spec.native_id.as_deref() {
            params["threadId"] = json!(native);
            params["excludeTurns"] = json!(true);
            resumed = client.request("thread/resume", params.clone()).await?.ok();
        }
        match resumed {
            Some(result) => result,
            None => {
                let params = client.thread_params();
                client
                    .request("thread/start", params)
                    .await?
                    .map_err(|error| {
                        rpc_error(&format!("{label} could not start a chat"), &error)
                    })?
            }
        }
    };
    let thread = result
        .pointer("/thread/id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| format!("{label} did not return a chat id."))?
        .to_owned();
    client.thread = thread.clone();
    if spec.native_id.as_deref() != Some(thread.as_str()) {
        let _ = client.notices.send(SessionNotice::Bound {
            session: client.session,
            native_id: thread,
        });
    }
    let started_model = result
        .get("model")
        .and_then(Value::as_str)
        .map(str::to_owned);
    if let Some(model) = &started_model
        && client.config.model.is_none()
    {
        let _ = client.notices.send(SessionNotice::ModelChanged {
            session: client.session,
            model: model.clone(),
        });
    }
    let mut models = Vec::new();
    if let Ok(list) = client.request("model/list", json!({})).await? {
        for entry in list
            .get("data")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|model| !model["hidden"].as_bool().unwrap_or(false))
        {
            let Some(id) = entry["model"].as_str().or_else(|| entry["id"].as_str()) else {
                continue;
            };
            let label = entry["displayName"].as_str().unwrap_or(id);
            let efforts = entry["supportedReasoningEfforts"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|effort| {
                    effort["reasoningEffort"]
                        .as_str()
                        .or_else(|| effort.as_str())
                        .map(str::to_owned)
                })
                .collect::<Vec<_>>();
            models.push(ModelInfo {
                id: id.to_owned(),
                label: label.to_owned(),
                efforts: efforts.clone(),
            });
            let default = entry["defaultReasoningEffort"].as_str().map(str::to_owned);
            client.efforts.insert(id.to_owned(), (efforts, default));
            if entry["isDefault"].as_bool().unwrap_or(false) {
                client.default_model = Some(id.to_owned());
            }
        }
    }
    let current = client
        .config
        .model
        .clone()
        .or(started_model)
        .or_else(|| client.default_model.clone());
    let efforts = current
        .as_deref()
        .and_then(|model| client.efforts.get(model))
        .cloned();
    let _ = client.notices.send(SessionNotice::Capabilities {
        account: client.account,
        models: (!models.is_empty()).then_some(models),
        modes: None,
        efforts: efforts.as_ref().map(|(efforts, _)| efforts.clone()),
        slash_commands: None,
    });
    let effort = result
        .get("reasoningEffort")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| efforts.and_then(|(_, default)| default));
    if let Some(effort) = effort
        && client.config.effort.is_none()
    {
        let _ = client.notices.send(SessionNotice::EffortChanged {
            session: client.session,
            effort,
        });
    }
    Ok(client)
}

impl Client {
    fn emit(&self, event: AgentEvent) {
        let _ = self.events.send(EngineEvent::Agent {
            session: self.session,
            event,
        });
    }

    fn status(&self, status: SessionStatus) {
        let _ = self.events.send(EngineEvent::SessionStatus {
            session: self.session,
            status,
        });
    }

    fn disconnect(&self, fallback: &str) -> String {
        last_stderr(&self.stderr, fallback)
    }

    async fn send(&mut self, value: &Value) -> Result<(), String> {
        let mut bytes = serde_json::to_vec(value)
            .map_err(|error| format!("Could not encode a {} message: {error}", self.label))?;
        bytes.push(b'\n');
        let label = self.label;
        self.writer
            .write_all(&bytes)
            .await
            .map_err(|error| self.disconnect(&format!("{label} write failed: {error}")))?;
        self.writer
            .flush()
            .await
            .map_err(|error| self.disconnect(&format!("{label} write failed: {error}")))
    }

    async fn call(&mut self, method: &str, params: Value) -> Result<u64, String> {
        self.next_rpc += 1;
        let id = self.next_rpc;
        self.send(&json!({ "id": id, "method": method, "params": params }))
            .await?;
        Ok(id)
    }

    async fn respond(&mut self, id: Value, result: Value) -> Result<(), String> {
        self.send(&json!({ "id": id, "result": result })).await
    }

    async fn request(
        &mut self,
        method: &str,
        params: Value,
    ) -> Result<Result<Value, Value>, String> {
        let id = self.call(method, params).await?;
        let label = self.label;
        loop {
            let line = self
                .lines
                .next_line()
                .await
                .map_err(|error| self.disconnect(&format!("{label} read failed: {error}")))?
                .ok_or_else(|| self.disconnect(&format!("{label} closed the connection")))?;
            let Ok(message) = serde_json::from_str::<Value>(line.trim()) else {
                continue;
            };
            match (message.get("method"), message.get("id")) {
                (None, Some(reply)) if reply.as_u64() == Some(id) => {
                    return Ok(match message.get("error") {
                        Some(error) => Err(error.clone()),
                        None => Ok(message.get("result").cloned().unwrap_or(Value::Null)),
                    });
                }
                (Some(method), Some(rpc)) => {
                    let (method, rpc) =
                        (method.as_str().unwrap_or_default().to_owned(), rpc.clone());
                    self.unsupported(rpc, &method).await?;
                }
                _ => {}
            }
        }
    }

    async fn unsupported(&mut self, id: Value, method: &str) -> Result<(), String> {
        self.send(&json!({
            "id": id,
            "error": { "code": -32601, "message": format!("Hyperlattice does not support {method}") }
        }))
        .await
    }

    fn thread_params(&self) -> Value {
        let mut params = json!({ "cwd": self.cwd.to_string_lossy() });
        if let Some((approval, sandbox, _)) = permission(self.config.permission.as_deref()) {
            params["approvalPolicy"] = json!(approval);
            params["sandbox"] = json!(sandbox);
        }
        if let Some(model) = &self.config.model {
            params["model"] = json!(model);
        }
        params
    }

    fn apply(&mut self, setting: SessionSetting) {
        match setting {
            SessionSetting::Model(value) => {
                if let Some((efforts, _)) = self.efforts.get(&value)
                    && !efforts.is_empty()
                {
                    let _ = self.notices.send(SessionNotice::Capabilities {
                        account: self.account,
                        models: None,
                        modes: None,
                        efforts: Some(efforts.clone()),
                        slash_commands: None,
                    });
                }
                self.config.model = Some(value);
            }
            SessionSetting::Effort(value) => self.config.effort = Some(value),
            SessionSetting::ClearModel => {
                self.config.model = self.default_model.clone();
            }
            SessionSetting::ClearEffort => {
                let model = self
                    .config
                    .model
                    .clone()
                    .or_else(|| self.default_model.clone());
                self.config.effort = model
                    .as_deref()
                    .and_then(|model| self.efforts.get(model))
                    .and_then(|(_, default)| default.clone());
            }
            SessionSetting::Mode(value) => self.config.mode = Some(value),
            SessionSetting::Permission(value) => self.config.permission = Some(value),
            SessionSetting::Fast(value) => self.config.fast = value,
            SessionSetting::UsageResume(reset) => self.config.usage_resume_reset = reset,
        }
    }

    async fn run(
        &mut self,
        control_rx: &mut mpsc::UnboundedReceiver<SessionControl>,
    ) -> Result<(), String> {
        self.start_next().await?;
        loop {
            tokio::select! {
                line = self.lines.next_line() => match line {
                    Ok(Some(raw)) => {
                        let trimmed = raw.trim();
                        if let Ok(envelope) = serde_json::from_str::<StreamEnvelope<'_>>(trimmed)
                            && let (Some(method), Some(params)) = (envelope.method, envelope.params)
                            && self.stream_notification(&method, &params)
                        {
                            continue;
                        }
                        if let Ok(message) = serde_json::from_str::<Value>(trimmed) {
                            self.handle(message).await?;
                        }
                    }
                    Ok(None) | Err(_) => {
                        if self.busy {
                            return Err(self.disconnect(&format!("{} exited unexpectedly", self.label)));
                        }
                        return Ok(());
                    }
                },
                control = control_rx.recv() => match control {
                    Some(SessionControl::Prompt { text, attachments }) => {
                        self.queue.push_back(Work::Prompt(text, attachments));
                        self.start_next().await?;
                    }
                    Some(SessionControl::Steer { text, attachments }) => match self.turn.clone() {
                        Some(turn) if self.busy && !self.cancelling => {
                            let input = self.input(&text, &attachments);
                            let params = json!({
                                "threadId": self.thread,
                                "input": input,
                                "expectedTurnId": turn
                            });
                            let id = self.call("turn/steer", params).await?;
                            self.calls.insert(id, Call::Steer(text, attachments));
                        }
                        _ => {
                            self.queue.push_back(Work::Prompt(text, attachments));
                            self.start_next().await?;
                        }
                    },
                    Some(SessionControl::Compact { .. }) => {
                        self.queue.push_back(Work::Compact);
                        self.start_next().await?;
                    }
                    Some(SessionControl::Review(target)) => {
                        self.queue.push_back(Work::Review(target));
                        self.start_next().await?;
                    }
                    Some(SessionControl::Cancel) => self.cancel().await?,
                    Some(SessionControl::RespondPermission { request, option }) => {
                        self.approve(&request, &option).await?;
                    }
                    Some(SessionControl::RespondQuestion { request, answers }) => {
                        let valid = matches!(
                            self.asks.get(&request),
                            Some(Ask::Question { ids, .. })
                                if !ids.is_empty()
                                    && answers.len() == ids.len()
                                    && ids.iter().all(|(header, _)| {
                                        answers.iter().any(|(answered, _)| answered == header)
                                    })
                                    && answers.iter().all(|(answered, answer)| {
                                        !answer.trim().is_empty()
                                            && ids.iter().any(|(header, _)| header == answered)
                                    })
                        );
                        if valid
                            && let Some(Ask::Question { rpc, ids }) = self.asks.remove(&request)
                        {
                            let mut map = Map::new();
                            for (header, answer) in answers.iter() {
                                if let Some((_, id)) = ids.iter().find(|(name, _)| name == header) {
                                    map.insert(id.clone(), json!({ "answers": [answer] }));
                                }
                            }
                            self.respond(rpc, json!({ "answers": map })).await?;
                            self.emit(AgentEvent::QuestionResolved {
                                id: request.clone(),
                                answers,
                            });
                            self.resume_running();
                        }
                    }
                    Some(SessionControl::RespondPlan { .. }) => {}
                    Some(SessionControl::SetSetting(setting)) => {
                        self.apply(setting);
                        self.approve_allowed().await?;
                    }
                    Some(SessionControl::Close) | None => {
                        if self.busy {
                            let _ = self.interrupt().await;
                        }
                        return Ok(());
                    }
                },
                _ = async {
                    if let Some(deadline) = self.cancel_deadline.as_mut() {
                        deadline.await;
                    }
                }, if self.cancel_deadline.is_some() => {
                    self.emit(AgentEvent::TurnEnded(StopReason::Cancelled));
                    self.finish_turn();
                    self.status(SessionStatus::Idle);
                }
            }
        }
    }

    async fn approve(&mut self, request: &RequestId, option: &str) -> Result<(), String> {
        if !matches!(
            self.asks.get(request),
            Some(Ask::Approval { options, .. })
                if options.iter().any(|candidate| candidate.id == option)
        ) {
            return Ok(());
        }
        if let Some(Ask::Approval { rpc, .. }) = self.asks.remove(request) {
            self.respond(rpc, json!({ "decision": option })).await?;
            self.emit(AgentEvent::PermissionResolved {
                id: request.clone(),
                option: option.to_owned(),
            });
            self.resume_running();
        }
        Ok(())
    }

    async fn approve_allowed(&mut self) -> Result<(), String> {
        let approved: Vec<(RequestId, String)> = self
            .asks
            .iter()
            .filter_map(|(request, ask)| match ask {
                Ask::Approval { kind, options, .. } => {
                    auto_approval(self.config.permission.as_deref(), *kind, options)
                        .map(|option| (request.clone(), option))
                }
                Ask::Question { .. } => None,
            })
            .collect();
        for (request, option) in approved {
            self.approve(&request, &option).await?;
        }
        Ok(())
    }

    fn resume_running(&self) {
        if self.asks.is_empty() && self.busy {
            self.status(SessionStatus::Running);
        }
    }

    async fn start_next(&mut self) -> Result<(), String> {
        if self.busy {
            return Ok(());
        }
        let Some(work) = self.queue.pop_front() else {
            return Ok(());
        };
        self.busy = true;
        self.turn = None;
        self.cancelling = false;
        self.last_text = None;
        self.status(SessionStatus::Running);
        let (method, params) = match work {
            Work::Prompt(text, attachments) => {
                ("turn/start", self.turn_params(&text, &attachments))
            }
            Work::Compact => ("thread/compact/start", json!({ "threadId": self.thread })),
            Work::Review(target) => (
                "review/start",
                json!({
                    "threadId": self.thread,
                    "target": review_target(&target),
                    "delivery": "inline"
                }),
            ),
        };
        let id = self.call(method, params).await?;
        self.calls.insert(id, Call::Turn);
        Ok(())
    }

    fn input(&self, text: &str, attachments: &[Attachment]) -> Vec<Value> {
        let mut input = Vec::new();
        if !text.is_empty() || attachments.is_empty() {
            input.push(json!({ "type": "text", "text": text, "text_elements": [] }));
        }
        for attachment in attachments {
            input.push(match attachment {
                Attachment::Image { mime, data } => json!({
                    "type": "image",
                    "url": format!("data:{mime};base64,{}", STANDARD.encode(data.as_slice()))
                }),
                Attachment::File(path) => json!({
                    "type": "mention",
                    "name": path.file_name().map_or_else(
                        || path.to_string_lossy().into_owned(),
                        |name| name.to_string_lossy().into_owned(),
                    ),
                    "path": path.to_string_lossy()
                }),
            });
        }
        input
    }

    fn turn_params(&self, text: &str, attachments: &[Attachment]) -> Value {
        let mut params = json!({
            "threadId": self.thread,
            "input": self.input(text, attachments),
        });
        if let Some(model) = &self.config.model {
            params["model"] = json!(model);
        }
        if let Some(effort) = &self.config.effort {
            params["effort"] = json!(effort);
        }
        if let Some((approval, _, sandbox)) = permission(self.config.permission.as_deref()) {
            params["approvalPolicy"] = json!(approval);
            params["sandboxPolicy"] = sandbox;
        }
        params
    }

    async fn interrupt(&mut self) -> Result<(), String> {
        let Some(turn) = self.turn.clone() else {
            return Ok(());
        };
        let params = json!({ "threadId": self.thread, "turnId": turn });
        let id = self.call("turn/interrupt", params).await?;
        self.calls.insert(id, Call::Ignore);
        Ok(())
    }

    async fn cancel(&mut self) -> Result<(), String> {
        self.queue.clear();
        if !self.busy || self.cancelling {
            return Ok(());
        }
        self.cancelling = true;
        for (_, ask) in std::mem::take(&mut self.asks) {
            match ask {
                Ask::Approval { rpc, .. } => {
                    self.respond(rpc, json!({ "decision": "cancel" })).await?
                }
                Ask::Question { rpc, .. } => self.respond(rpc, json!({ "answers": {} })).await?,
            }
        }
        self.interrupt().await?;
        self.cancel_deadline = Some(Box::pin(sleep(CANCEL_GRACE)));
        Ok(())
    }

    fn finish_turn(&mut self) {
        self.busy = false;
        self.turn = None;
        self.cancelling = false;
        self.cancel_deadline = None;
        self.asks.clear();
        let _ = self.notices.send(SessionNotice::TurnFinished {
            session: self.session,
            account: self.account,
        });
    }

    fn fail_turn(&mut self, message: String) {
        self.emit(AgentEvent::Error(ProviderError {
            message,
            retryable: true,
        }));
        self.queue.clear();
        self.finish_turn();
        self.status(SessionStatus::Failed);
    }

    async fn handle(&mut self, message: Value) -> Result<(), String> {
        if let Some(method) = message.get("method").and_then(Value::as_str) {
            static NULL: Value = Value::Null;
            let params = message.get("params").unwrap_or(&NULL);
            return match message.get("id").cloned() {
                Some(rpc) => self.server_request(rpc, method, params).await,
                None => self.notification(method, params).await,
            };
        }
        let Some(call) = message["id"].as_u64().and_then(|id| self.calls.remove(&id)) else {
            return Ok(());
        };
        match (call, message.get("error")) {
            (Call::Turn, Some(error)) => {
                let text = rpc_error(&format!("{} could not start the turn", self.label), error);
                self.fail_turn(text);
            }
            (Call::Turn, None) => {
                if let Some(turn) = message.pointer("/result/turn/id").and_then(Value::as_str)
                    && self.turn.is_none()
                {
                    self.turn = Some(turn.to_owned());
                    if self.cancelling {
                        self.interrupt().await?;
                    }
                }
            }
            (Call::Steer(text, attachments), Some(_)) => {
                self.queue.push_front(Work::Prompt(text, attachments));
            }
            _ => {}
        }
        Ok(())
    }

    fn stream_notification(&mut self, method: &str, params: &StreamParams<'_>) -> bool {
        if !matches!(
            method,
            "item/agentMessage/delta"
                | "item/reasoning/summaryTextDelta"
                | "item/reasoning/textDelta"
                | "item/commandExecution/outputDelta"
        ) {
            return false;
        }
        if params
            .thread_id
            .as_deref()
            .is_some_and(|thread| thread != self.thread)
        {
            return true;
        }
        match method {
            "item/agentMessage/delta" => {
                let item = params.item_id.as_deref().unwrap_or_default();
                if !self.streamed.contains(item) {
                    self.streamed.insert(item.to_owned());
                }
                self.text(item, params.delta.as_deref().unwrap_or_default());
            }
            "item/reasoning/summaryTextDelta" | "item/reasoning/textDelta" => {
                let delta = params.delta.as_deref().unwrap_or_default();
                if !delta.is_empty() {
                    self.emit(AgentEvent::ThoughtDelta(delta.to_owned()));
                }
            }
            "item/commandExecution/outputDelta" => {
                let item = params.item_id.as_deref().unwrap_or_default();
                let delta = params.delta.as_deref().unwrap_or_default();
                if let Some(state) = self.tools.get_mut(item) {
                    state.truncated |= push_tail(&mut state.output, delta, MAX_TOOL_OUTPUT);
                    let content = vec![ToolContent::Terminal(Box::new(TerminalOutput {
                        command: state.command.clone(),
                        output: state.streamed_output(),
                        exit_code: None,
                    }))];
                    self.emit(AgentEvent::ToolUpdate(ToolUpdate {
                        id: ToolCallId::new(item),
                        status: None,
                        title: None,
                        content: Some(content),
                    }));
                }
            }
            _ => return false,
        }
        true
    }

    async fn notification(&mut self, method: &str, params: &Value) -> Result<(), String> {
        if params
            .get("threadId")
            .and_then(Value::as_str)
            .is_some_and(|thread| thread != self.thread)
        {
            return Ok(());
        }
        let text = |key: &str| params.get(key).and_then(Value::as_str).unwrap_or_default();
        match method {
            "turn/started" => {
                if let Some(turn) = params.pointer("/turn/id").and_then(Value::as_str)
                    && self.busy
                    && self.turn.is_none()
                {
                    self.turn = Some(turn.to_owned());
                    if self.cancelling {
                        self.interrupt().await?;
                    }
                }
            }
            "item/agentMessage/delta" => {
                let item = text("itemId").to_owned();
                self.streamed.insert(item.clone());
                self.text(&item, text("delta"));
            }
            "item/reasoning/summaryTextDelta" | "item/reasoning/textDelta" => {
                let delta = text("delta");
                if !delta.is_empty() {
                    self.emit(AgentEvent::ThoughtDelta(delta.to_owned()));
                }
            }
            "item/commandExecution/outputDelta" => {
                let item = text("itemId").to_owned();
                let delta = text("delta").to_owned();
                if let Some(state) = self.tools.get_mut(&item) {
                    state.truncated |= push_tail(&mut state.output, &delta, MAX_TOOL_OUTPUT);
                    let content = vec![ToolContent::Terminal(Box::new(TerminalOutput {
                        command: state.command.clone(),
                        output: state.streamed_output(),
                        exit_code: None,
                    }))];
                    self.emit(AgentEvent::ToolUpdate(ToolUpdate {
                        id: ToolCallId::new(item),
                        status: None,
                        title: None,
                        content: Some(content),
                    }));
                }
            }
            "item/started" => self.item_started(&params["item"]),
            "item/completed" => self.item_completed(&params["item"]),
            "turn/plan/updated" => {
                let items = params
                    .get("plan")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .map(|step| PlanItem {
                        content: step["step"].as_str().unwrap_or_default().to_owned(),
                        status: match step["status"].as_str() {
                            Some("completed") => PlanStatus::Completed,
                            Some("inProgress") => PlanStatus::InProgress,
                            _ => PlanStatus::Pending,
                        },
                    })
                    .collect();
                self.emit(AgentEvent::Plan(items));
            }
            "thread/tokenUsage/updated" => {
                if let Some(usage) = token_usage(&params["tokenUsage"]) {
                    let _ = self.events.send(EngineEvent::TokenUsage {
                        session: self.session,
                        usage,
                    });
                }
            }
            "thread/name/updated" => {
                let title = text("threadName");
                if !title.trim().is_empty() {
                    let _ = self.notices.send(SessionNotice::Title {
                        session: self.session,
                        title: title.to_owned(),
                    });
                }
            }
            "error" if params["willRetry"].as_bool() == Some(true) => {
                if let Some(message) = params.pointer("/error/message").and_then(Value::as_str) {
                    self.emit(AgentEvent::StatusNote(message.to_owned()));
                }
            }
            "turn/completed" if self.busy => {
                let turn = &params["turn"];
                match turn["status"].as_str() {
                    Some("failed") => {
                        let message = turn
                            .pointer("/error/message")
                            .and_then(Value::as_str)
                            .unwrap_or("The turn failed")
                            .to_owned();
                        self.fail_turn(message);
                    }
                    status => {
                        self.emit(AgentEvent::TurnEnded(match status {
                            Some("interrupted") => StopReason::Cancelled,
                            _ => StopReason::EndTurn,
                        }));
                        self.finish_turn();
                        if self.queue.is_empty() {
                            self.status(SessionStatus::Idle);
                        } else {
                            self.start_next().await?;
                        }
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn text(&mut self, item: &str, delta: &str) {
        if delta.is_empty() {
            return;
        }
        if self.last_text.as_deref() != Some(item) {
            if self.last_text.is_some() {
                self.emit(AgentEvent::TextDelta("\n\n".into()));
            }
            self.last_text = Some(item.to_owned());
            self.emit(AgentEvent::TextItemStarted);
        }
        self.emit(AgentEvent::TextDelta(delta.to_owned()));
    }

    fn start_tool(&mut self, id: &str, kind: ToolKind, title: String, content: Vec<ToolContent>) {
        if !self.seen_tools.insert(id.to_owned()) {
            return;
        }
        self.last_text = None;
        self.emit(AgentEvent::ToolCall(ToolCall {
            id: ToolCallId::new(id),
            kind,
            title,
            status: ToolStatus::InProgress,
            content,
        }));
    }

    fn item_started(&mut self, item: &Value) {
        let Some(id) = item.get("id").and_then(Value::as_str) else {
            return;
        };
        let Some((kind, title, content)) = describe(item) else {
            return;
        };
        if item["type"] == "commandExecution" {
            let command = item["command"].as_str().unwrap_or_default().to_owned();
            self.tools
                .insert(id.to_owned(), CommandOutputState::new(command));
        }
        self.start_tool(id, kind, title, content);
    }

    fn item_completed(&mut self, item: &Value) {
        let Some(id) = item.get("id").and_then(Value::as_str) else {
            return;
        };
        let kind = item["type"].as_str().unwrap_or_default();
        match kind {
            "exitedReviewMode" => {
                let body = item
                    .get("review")
                    .or_else(|| item.get("text"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if let Some(result) = parse_review_result(body) {
                    self.emit(AgentEvent::ReviewResult(result));
                } else if !self.streamed.contains(id) {
                    self.text(id, body);
                }
                return;
            }
            "agentMessage" | "plan" => {
                let body = item
                    .get("text")
                    .or_else(|| item.get("review"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if !self.streamed.contains(id) {
                    self.text(id, body);
                }
                return;
            }
            "contextCompaction" => {
                self.emit(AgentEvent::Compacted {
                    summary: String::new(),
                    before_tokens: None,
                    after_tokens: None,
                });
                return;
            }
            _ => {}
        }
        let Some((tool_kind, title, content)) = describe(item) else {
            return;
        };
        self.start_tool(id, tool_kind, title, Vec::new());
        let content = match kind {
            "commandExecution" => {
                let state = self.tools.remove(id).unwrap_or_default();
                let output = item["aggregatedOutput"].as_str().map_or_else(
                    || state.streamed_output(),
                    |output| clip_tail(output, MAX_TOOL_OUTPUT),
                );
                vec![ToolContent::Terminal(Box::new(TerminalOutput {
                    command: item["command"]
                        .as_str()
                        .map_or(state.command, str::to_owned),
                    output,
                    exit_code: item["exitCode"]
                        .as_i64()
                        .and_then(|code| i32::try_from(code).ok()),
                }))]
            }
            "mcpToolCall" => item
                .pointer("/error/message")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .or_else(|| {
                    let parts: Vec<&str> = item
                        .pointer("/result/content")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter_map(|part| part["text"].as_str())
                        .collect();
                    (!parts.is_empty()).then(|| parts.join("\n"))
                })
                .map(|text| vec![ToolContent::Text(clip_tail(&text, MAX_TOOL_OUTPUT))])
                .unwrap_or_default(),
            _ => content,
        };
        let status = match item["status"].as_str() {
            Some("failed" | "declined") => ToolStatus::Failed,
            Some("inProgress") => ToolStatus::InProgress,
            _ if item["success"].as_bool() == Some(false) => ToolStatus::Failed,
            _ => ToolStatus::Completed,
        };
        self.emit(AgentEvent::ToolUpdate(ToolUpdate {
            id: ToolCallId::new(id),
            status: Some(status),
            title: None,
            content: (!content.is_empty()).then_some(content),
        }));
    }

    async fn server_request(
        &mut self,
        rpc: Value,
        method: &str,
        params: &Value,
    ) -> Result<(), String> {
        let item = params
            .get("itemId")
            .and_then(Value::as_str)
            .map(ToolCallId::new);
        match method {
            "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => {
                let command = params.get("command").and_then(Value::as_str);
                if let (Some(id), Some(command)) = (&item, command) {
                    self.tools
                        .entry(id.0.clone())
                        .or_insert_with(|| CommandOutputState::new(command.to_owned()));
                    self.start_tool(&id.0, ToolKind::Execute, command_title(command), Vec::new());
                }
                let title = params
                    .get("reason")
                    .and_then(Value::as_str)
                    .filter(|reason| !reason.trim().is_empty())
                    .map(str::to_owned)
                    .or_else(|| command.map(|command| format!("Run {}", command_title(command))))
                    .unwrap_or_else(|| "Apply these file changes?".into());
                let options = [
                    ("accept", "Allow once", PermissionKind::AllowOnce),
                    (
                        "acceptForSession",
                        "Allow for this session",
                        PermissionKind::AllowAlways,
                    ),
                    ("decline", "Decline", PermissionKind::RejectOnce),
                ]
                .map(|(id, label, kind)| PermissionOption {
                    id: id.into(),
                    label: label.into(),
                    kind,
                })
                .to_vec();
                let kind = if method == "item/fileChange/requestApproval" {
                    ToolKind::Edit
                } else {
                    ToolKind::Execute
                };
                if let Some(option) =
                    auto_approval(self.config.permission.as_deref(), kind, &options)
                {
                    return self.respond(rpc, json!({ "decision": option })).await;
                }
                let id = self.ask(Ask::Approval {
                    rpc,
                    kind,
                    options: options.clone(),
                });
                self.status(SessionStatus::WaitingPermission);
                self.emit(AgentEvent::PermissionRequest {
                    id,
                    tool_call: item,
                    title,
                    detail: command.map(str::to_owned),
                    options,
                });
            }
            "item/tool/requestUserInput" => {
                let mut ids = Vec::new();
                let questions = params
                    .get("questions")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .map(|question| {
                        let header = question["header"].as_str().unwrap_or_default().to_owned();
                        let id = question["id"].as_str().unwrap_or(&header).to_owned();
                        ids.push((header.clone(), id));
                        AgentQuestion {
                            header,
                            question: question["question"].as_str().unwrap_or_default().to_owned(),
                            options: question["options"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .map(|option| QuestionOption {
                                    label: option["label"].as_str().unwrap_or_default().to_owned(),
                                    description: option["description"]
                                        .as_str()
                                        .unwrap_or_default()
                                        .to_owned(),
                                })
                                .collect(),
                            multi_select: false,
                        }
                    })
                    .collect();
                let id = self.ask(Ask::Question { rpc, ids });
                self.status(SessionStatus::WaitingPermission);
                self.emit(AgentEvent::QuestionRequest {
                    id,
                    title: format!("{} has a question", self.label),
                    questions,
                });
            }
            _ => self.unsupported(rpc, method).await?,
        }
        Ok(())
    }

    fn ask(&mut self, ask: Ask) -> RequestId {
        self.next_ask += 1;
        let id = RequestId::new(format!("codex-ask-{}", self.next_ask));
        self.asks.insert(id.clone(), ask);
        id
    }
}

fn describe(item: &Value) -> Option<(ToolKind, String, Vec<ToolContent>)> {
    let field = |key: &str| item.get(key).and_then(Value::as_str).unwrap_or_default();
    Some(match field("type") {
        "commandExecution" => (
            ToolKind::Execute,
            command_title(field("command")),
            Vec::new(),
        ),
        "fileChange" => {
            let changes = item["changes"].as_array().cloned().unwrap_or_default();
            let paths: Vec<String> = changes
                .iter()
                .filter_map(|change| change["path"].as_str())
                .map(|path| {
                    Path::new(path).file_name().map_or_else(
                        || path.to_owned(),
                        |name| name.to_string_lossy().into_owned(),
                    )
                })
                .collect();
            let content = changes
                .iter()
                .filter_map(file_diff)
                .map(|diff| ToolContent::Diff(Box::new(diff)))
                .collect();
            (
                ToolKind::Edit,
                format!("Edit {}", paths.join(", ")),
                content,
            )
        }
        "mcpToolCall" => (
            ToolKind::Other,
            format!("{}: {}", field("server"), field("tool")),
            Vec::new(),
        ),
        "dynamicToolCall" | "collabAgentToolCall" => {
            (ToolKind::Other, field("tool").to_owned(), Vec::new())
        }
        "webSearch" => (
            ToolKind::Fetch,
            format!("Search {}", field("query")),
            Vec::new(),
        ),
        "imageView" => (
            ToolKind::Read,
            format!("View {}", field("path")),
            Vec::new(),
        ),
        _ => return None,
    })
}

fn command_title(command: &str) -> String {
    let line = command.lines().next().unwrap_or_default().trim();
    match line.char_indices().nth(120) {
        Some((end, _)) => format!("{}…", &line[..end]),
        None => line.to_owned(),
    }
}

fn file_diff(change: &Value) -> Option<FileDiff> {
    let path = change.get("path").and_then(Value::as_str)?;
    let diff = change
        .get("diff")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let kind = change.pointer("/kind/type").and_then(Value::as_str);
    let hunked = diff.lines().any(|line| line.starts_with("@@"));
    let (mut old, mut new) = (String::new(), String::new());
    if hunked {
        for line in diff.lines() {
            if ["@@", "+++", "---", "diff ", "index "]
                .iter()
                .any(|prefix| line.starts_with(prefix))
            {
                continue;
            }
            let (marker, rest) = line.split_at(line.len().min(1));
            if marker != "+" {
                old.push_str(rest);
                old.push('\n');
            }
            if marker != "-" {
                new.push_str(rest);
                new.push('\n');
            }
        }
    } else if kind == Some("delete") {
        old = diff.to_owned();
    } else {
        new = diff.to_owned();
    }
    Some(FileDiff {
        path: PathBuf::from(path),
        old_text: (kind != Some("add")).then_some(old),
        new_text: new,
    })
}

fn token_usage(value: &Value) -> Option<TokenUsage> {
    let last = value.get("last")?;
    let number = |key: &str| last.get(key).and_then(Value::as_u64).unwrap_or(0);
    let cached = number("cachedInputTokens");
    let output_tokens = number("outputTokens");
    Some(TokenUsage {
        input_tokens: number("inputTokens").saturating_sub(cached),
        output_tokens,
        cache_read_tokens: cached,
        cache_write_tokens: number("cacheWriteInputTokens"),
        reasoning_tokens: last
            .get("reasoningOutputTokens")
            .and_then(Value::as_u64)
            .map(|tokens| tokens.min(output_tokens)),
        context_window: value
            .get("modelContextWindow")
            .and_then(Value::as_u64)
            .unwrap_or(0),
        cost_usd: None,
    })
}

fn permission(value: Option<&str>) -> Option<(&'static str, &'static str, Value)> {
    Some(match value? {
        "read-only" => (
            "on-request",
            "read-only",
            json!({ "type": "readOnly", "networkAccess": false }),
        ),
        "auto" => (
            "on-request",
            "workspace-write",
            json!({
                "type": "workspaceWrite",
                "writableRoots": [],
                "networkAccess": false,
                "excludeTmpdirEnvVar": false,
                "excludeSlashTmp": false
            }),
        ),
        "full-access" => (
            "never",
            "danger-full-access",
            json!({ "type": "dangerFullAccess" }),
        ),
        _ => return None,
    })
}

fn parse_review_result(text: &str) -> Option<ReviewResult> {
    parse_json_review_result(text).or_else(|| parse_formatted_review_result(text))
}

fn parse_review_entry_location(entry: &str) -> Option<(String, PathBuf, u32, u32)> {
    entry.match_indices(" — ").find_map(|(index, delimiter)| {
        let location = &entry[index + delimiter.len()..];
        let (path, range) = location.rsplit_once(':')?;
        let (start, end) = range.split_once('-')?;
        Some((
            entry[..index].to_owned(),
            PathBuf::from(path),
            start.parse().ok()?,
            end.parse().ok()?,
        ))
    })
}

fn parse_formatted_review_result(text: &str) -> Option<ReviewResult> {
    let normalized = text.replace("\r\n", "\n");
    let lines: Vec<&str> = normalized.lines().collect();
    let header = lines
        .iter()
        .position(|line| matches!(line.trim(), "Review comment:" | "Full review comments:"))?;
    let overall_explanation = lines[..header].join("\n").trim().to_owned();
    let mut findings = Vec::new();
    let mut index = header + 1;
    while index < lines.len() {
        let line = lines[index];
        if line.trim().is_empty() {
            index += 1;
            continue;
        }
        let Some(entry) = line.trim_start().strip_prefix("- ") else {
            break;
        };
        let entry = entry
            .strip_prefix("[x] ")
            .or_else(|| entry.strip_prefix("[ ] "))
            .unwrap_or(entry);
        let (title, path, line_start, line_end) = parse_review_entry_location(entry)?;
        let mut body = Vec::new();
        index += 1;
        while index < lines.len() {
            let body_line = lines[index];
            if body_line.starts_with("- ") {
                break;
            }
            if let Some(text) = body_line.strip_prefix("  ") {
                body.push(text);
            } else if !body_line.trim().is_empty() {
                break;
            }
            index += 1;
        }
        findings.push(ReviewFinding {
            title: title.to_owned(),
            body: body.join("\n").trim().to_owned(),
            priority: title
                .strip_prefix("[P")
                .and_then(|rest| rest.chars().next())
                .and_then(|digit| digit.to_digit(10))
                .and_then(|digit| u8::try_from(digit).ok())
                .unwrap_or(2),
            confidence_pct: None,
            path,
            line_start,
            line_end,
        });
    }
    Some(ReviewResult {
        findings,
        overall_correctness: String::new(),
        overall_explanation,
        overall_confidence_pct: None,
    })
}

fn parse_json_review_result(text: &str) -> Option<ReviewResult> {
    let trimmed = text.trim();
    let payload = if trimmed.starts_with("```") {
        trimmed
            .lines()
            .skip(1)
            .take_while(|line| !line.trim_start().starts_with("```"))
            .collect::<Vec<_>>()
            .join("\n")
    } else {
        trimmed.to_owned()
    };
    let value: Value = serde_json::from_str(payload.trim()).ok()?;
    let findings = value
        .get("findings")
        .and_then(Value::as_array)?
        .iter()
        .filter_map(|finding| {
            let location = finding.get("code_location")?;
            let range = location.get("line_range")?;
            Some(ReviewFinding {
                title: finding.get("title")?.as_str()?.to_owned(),
                body: finding
                    .get("body")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                priority: finding
                    .get("priority")
                    .and_then(Value::as_u64)
                    .unwrap_or(2)
                    .min(3) as u8,
                confidence_pct: confidence_pct(finding.get("confidence_score")),
                path: PathBuf::from(location.get("absolute_file_path")?.as_str()?),
                line_start: u32::try_from(range.get("start")?.as_u64()?).ok()?,
                line_end: u32::try_from(range.get("end")?.as_u64()?).ok()?,
            })
        })
        .collect();
    Some(ReviewResult {
        findings,
        overall_correctness: value
            .get("overall_correctness")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        overall_explanation: value
            .get("overall_explanation")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        overall_confidence_pct: confidence_pct(value.get("overall_confidence_score")),
    })
}

fn confidence_pct(value: Option<&Value>) -> Option<u8> {
    value
        .and_then(Value::as_f64)
        .map(|score| (score.clamp(0.0, 1.0) * 100.0).round() as u8)
}

fn review_target(target: &ReviewTarget) -> Value {
    match target {
        ReviewTarget::Uncommitted => json!({ "type": "uncommittedChanges" }),
        ReviewTarget::BaseBranch(branch) => json!({ "type": "baseBranch", "branch": branch }),
        ReviewTarget::Commit(sha) => json!({ "type": "commit", "sha": sha, "title": null }),
        ReviewTarget::Custom(instructions) => {
            json!({ "type": "custom", "instructions": instructions })
        }
    }
}

fn supports_checkpoint_forks(initialize: &Value) -> bool {
    let version = initialize
        .pointer("/serverInfo/version")
        .and_then(Value::as_str)
        .or_else(|| initialize.get("userAgent").and_then(Value::as_str));
    let Some(version) = version else {
        return false;
    };
    let mut parts = version
        .split(|c: char| !(c.is_ascii_digit() || c == '.'))
        .filter(|part| !part.is_empty())
        .find(|part| part.chars().next().is_some_and(|c| c.is_ascii_digit()))
        .unwrap_or_default()
        .split('.');
    let major = parts.next().and_then(|part| part.parse::<u64>().ok());
    let minor = parts.next().and_then(|part| part.parse::<u64>().ok());
    matches!((major, minor), (Some(0), Some(minor)) if minor >= 145)
        || matches!(major, Some(major) if major > 0)
}

fn rpc_error(prefix: &str, error: &Value) -> String {
    match error.get("message").and_then(Value::as_str) {
        Some(message) => format!("{prefix}: {message}"),
        None => format!("{prefix}: {error}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::AgentCommand;
    use crate::agent::testing::{Peer, mock_connector};

    #[test]
    fn token_usage_separates_reasoning_output() {
        let usage = token_usage(&json!({
            "last": {
                "inputTokens": 100,
                "cachedInputTokens": 40,
                "outputTokens": 25,
                "cacheWriteInputTokens": 3,
                "reasoningOutputTokens": 17
            },
            "modelContextWindow": 1000
        }))
        .unwrap();
        assert_eq!(usage.input_tokens, 60);
        assert_eq!(usage.output_tokens, 25);
        assert_eq!(usage.reasoning_tokens, Some(17));
        assert_eq!(usage.other_output_tokens(), 8);

        let clamped = token_usage(&json!({
            "last": { "outputTokens": 5, "reasoningOutputTokens": 9 }
        }))
        .unwrap();
        assert_eq!(clamped.reasoning_tokens, Some(5));
    }

    impl Peer {
        async fn expect(&mut self, method: &str) -> Value {
            let message = self.read().await;
            assert_eq!(message["method"], method, "{message}");
            message
        }

        async fn reply(&mut self, request: &Value, result: Value) {
            self.send(json!({ "id": request["id"], "result": result }))
                .await;
        }

        async fn notify(&mut self, method: &str, params: Value) {
            self.send(json!({ "method": method, "params": params }))
                .await;
        }

        async fn handshake(&mut self, thread: &str) -> Value {
            let init = self.expect("initialize").await;
            assert_eq!(init["params"]["clientInfo"]["name"], "hyperlattice");
            self.reply(&init, json!({ "userAgent": "test" })).await;
            self.expect("initialized").await;
            let start = self.read().await;
            self.reply(
                &start,
                json!({ "thread": { "id": thread }, "model": "gpt-test" }),
            )
            .await;
            let list = self.expect("model/list").await;
            self.reply(
                &list,
                json!({ "data": [
                    { "id": "gpt-test", "model": "gpt-test", "displayName": "GPT Test", "hidden": false },
                    { "id": "secret", "model": "secret", "displayName": "Hidden", "hidden": true }
                ] }),
            )
            .await;
            start
        }
    }

    fn spec(cwd: PathBuf, native_id: Option<&str>, config: SessionConfig) -> LaunchSpec {
        LaunchSpec {
            session: SessionId::random(),
            account: hl_core::AccountSlot::CodexMain.id(),
            label: "Codex",
            handshake: Duration::from_secs(5),
            cwd,
            native_id: native_id.map(str::to_owned),
            fork: None,
            config,
            command: Ok(AgentCommand::default()),
            acp_auth_method: None,
            warm: false,
        }
    }

    struct Watch {
        events: mpsc::UnboundedReceiver<EngineEvent>,
        notices: mpsc::UnboundedReceiver<SessionNotice>,
    }

    impl Watch {
        async fn notice(&mut self) -> SessionNotice {
            timeout(Duration::from_secs(5), self.notices.recv())
                .await
                .unwrap()
                .unwrap()
        }

        async fn agent(&mut self) -> AgentEvent {
            loop {
                match timeout(Duration::from_secs(5), self.events.recv()).await {
                    Ok(Some(EngineEvent::Agent { event, .. })) => return event,
                    Ok(Some(_)) => {}
                    other => panic!("no agent event: {other:?}"),
                }
            }
        }

        async fn status(&mut self, want: SessionStatus) {
            loop {
                match timeout(Duration::from_secs(5), self.events.recv()).await {
                    Ok(Some(EngineEvent::SessionStatus { status, .. })) if status == want => {
                        return;
                    }
                    Ok(Some(_)) => {}
                    other => panic!("never reached {want:?}: {other:?}"),
                }
            }
        }
    }

    fn start(spec: LaunchSpec, connector: Connector) -> (AgentHandle, Watch) {
        let (events_tx, events) = mpsc::unbounded_channel();
        let (notices_tx, notices) = mpsc::unbounded_channel();
        let handle = spawn_session(spec, connector, events_tx, notices_tx);
        (handle, Watch { events, notices })
    }

    fn prompt(text: &str) -> SessionControl {
        SessionControl::Prompt {
            text: text.into(),
            attachments: Vec::new(),
        }
    }

    #[test]
    fn checkpoint_forks_require_a_codex_version_that_honors_boundaries() {
        assert!(!supports_checkpoint_forks(&json!({
            "serverInfo": { "version": "0.142.0" }
        })));
        assert!(!supports_checkpoint_forks(&json!({
            "serverInfo": { "version": "0.143.0" }
        })));
        assert!(!supports_checkpoint_forks(&json!({
            "serverInfo": { "version": "0.144.0" }
        })));
        assert!(supports_checkpoint_forks(&json!({
            "serverInfo": { "version": "0.145.0" }
        })));
        assert!(supports_checkpoint_forks(&json!({
            "userAgent": "codex/0.145.0"
        })));
        assert!(!supports_checkpoint_forks(&json!({})));
    }

    #[tokio::test]
    async fn forks_a_thread_at_a_native_turn_boundary() {
        let dir = tempfile::tempdir().unwrap();
        let mut spec = spec(dir.path().to_owned(), None, SessionConfig::default());
        spec.fork = Some(crate::agent::ForkLaunch {
            thread_id: "source-thread".into(),
            before_turn_id: Some("turn-2".into()),
        });
        let (_handle, mut watch) = start(
            spec,
            mock_connector(Vec::new(), |_, mut peer| async move {
                let init = peer.expect("initialize").await;
                peer.reply(
                    &init,
                    json!({ "serverInfo": { "name": "codex", "version": "0.145.0" } }),
                )
                .await;
                peer.expect("initialized").await;
                let fork = peer.expect("thread/fork").await;
                assert_eq!(fork["params"]["threadId"], "source-thread");
                assert_eq!(fork["params"]["beforeTurnId"], "turn-2");
                assert_eq!(fork["params"]["excludeTurns"], true);
                peer.reply(&fork, json!({ "thread": { "id": "forked-thread" } }))
                    .await;
                let list = peer.expect("model/list").await;
                peer.reply(&list, json!({ "data": [] })).await;
            }),
        );
        match watch.notice().await {
            SessionNotice::Bound { native_id, .. } => assert_eq!(native_id, "forked-thread"),
            _ => panic!("expected the forked thread binding"),
        }
    }

    #[tokio::test]
    async fn a_connected_chat_reports_the_models_efforts_of_its_model_and_its_effort() {
        let dir = tempfile::tempdir().unwrap();
        let (handle, mut watch) = start(
            spec(dir.path().to_owned(), None, SessionConfig::default()),
            mock_connector(Vec::new(), |_, mut peer| async move {
                let init = peer.expect("initialize").await;
                peer.reply(&init, json!({})).await;
                peer.expect("initialized").await;
                let start = peer.expect("thread/start").await;
                peer.reply(
                    &start,
                    json!({ "thread": { "id": "thr" }, "model": "gpt-a" }),
                )
                .await;
                let list = peer.expect("model/list").await;
                peer.reply(
                    &list,
                    json!({ "data": [
                        { "model": "gpt-a", "displayName": "GPT A", "defaultReasoningEffort": "xhigh",
                          "supportedReasoningEfforts": [
                            { "reasoningEffort": "low" }, { "reasoningEffort": "xhigh" }, { "reasoningEffort": "max" }
                          ] },
                        { "model": "gpt-b", "displayName": "GPT B", "defaultReasoningEffort": "low",
                          "supportedReasoningEfforts": [{ "reasoningEffort": "minimal" }, { "reasoningEffort": "low" }] }
                    ] }),
                )
                .await;
                let _ = peer.lines.next_line().await;
            }),
        );
        let (mut efforts, mut effort) = (None, None);
        while efforts.is_none() || effort.is_none() {
            match watch.notice().await {
                SessionNotice::Capabilities {
                    models: Some(models),
                    efforts: list,
                    ..
                } => {
                    assert_eq!(models.len(), 2);
                    efforts = list;
                }
                SessionNotice::EffortChanged { effort: value, .. } => effort = Some(value),
                _ => {}
            }
        }
        assert_eq!(efforts.unwrap(), ["low", "xhigh", "max"]);
        assert_eq!(effort.as_deref(), Some("xhigh"));
        handle
            .send(SessionControl::SetSetting(SessionSetting::Model(
                "gpt-b".into(),
            )))
            .unwrap();
        loop {
            if let SessionNotice::Capabilities {
                efforts: Some(list),
                models: None,
                ..
            } = watch.notice().await
            {
                assert_eq!(list, ["minimal", "low"]);
                break;
            }
        }
    }

    #[test]
    fn parses_codex_formatted_review_output() {
        let text = "One issue remains.\n\nFull review comments:\n\n- [P1] Preserve queued input — /tmp/src/app — draft.rs:10-12\n  Cancellation drops the draft.\n  - Restore it before cancelling.\n  - Compare the helper — /tmp/src/helper.rs:30-31\n- [P2] Check the test — /tmp/src/test.rs:3-4\n  Add coverage.";

        let result = parse_review_result(text).unwrap();

        assert_eq!(result.overall_explanation, "One issue remains.");
        assert_eq!(result.findings.len(), 2);
        assert_eq!(result.findings[0].title, "[P1] Preserve queued input");
        assert_eq!(result.findings[0].priority, 1);
        assert_eq!(
            result.findings[0].path,
            Path::new("/tmp/src/app — draft.rs")
        );
        assert_eq!(result.findings[0].line_start, 10);
        assert_eq!(result.findings[0].line_end, 12);
        assert_eq!(
            result.findings[0].body,
            "Cancellation drops the draft.\n- Restore it before cancelling.\n- Compare the helper — /tmp/src/helper.rs:30-31"
        );
        assert_eq!(result.findings[1].title, "[P2] Check the test");
        assert_eq!(result.findings[1].path, Path::new("/tmp/src/test.rs"));
    }

    #[test]
    fn parses_structured_review_output() {
        let payload = r##"{
            "findings": [{
                "title": "Preserve queued input",
                "body": "Cancellation drops the user's draft.",
                "confidence_score": 0.87,
                "priority": 1,
                "code_location": {
                    "absolute_file_path": "/tmp/src/app.rs",
                    "line_range": { "start": 10, "end": 12 }
                }
            }],
            "overall_correctness": "patch is incorrect",
            "overall_explanation": "One data-loss path remains.",
            "overall_confidence_score": 0.75
        }"##;
        let result = parse_review_result(payload).unwrap();
        assert_eq!(result.findings.len(), 1);
        assert_eq!(result.findings[0].title, "Preserve queued input");
        assert_eq!(result.findings[0].confidence_pct, Some(87));
        assert_eq!(result.findings[0].path, Path::new("/tmp/src/app.rs"));
        assert_eq!(result.findings[0].line_start, 10);
        assert_eq!(result.overall_confidence_pct, Some(75));
        assert!(parse_review_result(&format!("```json\n{payload}\n```")).is_some());
        assert!(parse_review_result("No findings.").is_none());
    }

    #[tokio::test]
    async fn clearing_model_and_effort_uses_the_advertised_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let config = SessionConfig {
            model: Some("gpt-b".into()),
            effort: Some("low".into()),
            ..SessionConfig::default()
        };
        let spec = spec(dir.path().to_owned(), None, config);
        let (verified, mut verified_rx) = mpsc::unbounded_channel();
        let (handle, _watch) = start(
            spec,
            mock_connector(Vec::new(), move |_, mut peer| {
                let verified = verified.clone();
                async move {
                    let init = peer.expect("initialize").await;
                    peer.reply(&init, json!({ "userAgent": "test" })).await;
                    peer.expect("initialized").await;
                    let start = peer.expect("thread/start").await;
                    assert_eq!(start["params"]["model"], "gpt-b");
                    peer.reply(&start, json!({ "thread": { "id": "thr-defaults" } }))
                        .await;
                    let list = peer.expect("model/list").await;
                    peer.reply(
                        &list,
                        json!({ "data": [
                        { "model": "gpt-a", "displayName": "GPT A", "isDefault": true,
                          "defaultReasoningEffort": "high",
                          "supportedReasoningEfforts": [{ "reasoningEffort": "high" }] },
                        { "model": "gpt-b", "displayName": "GPT B",
                          "defaultReasoningEffort": "low",
                          "supportedReasoningEfforts": [{ "reasoningEffort": "low" }] }
                    ] }),
                    )
                    .await;
                    let turn = peer.expect("turn/start").await;
                    assert_eq!(turn["params"]["model"], "gpt-a");
                    assert_eq!(turn["params"]["effort"], "high");
                    peer.reply(&turn, json!({ "turn": { "id": "turn-defaults" } }))
                        .await;
                    let _ = verified.send(());
                }
            }),
        );
        let _ = handle.send(SessionControl::SetSetting(SessionSetting::ClearModel));
        let _ = handle.send(SessionControl::SetSetting(SessionSetting::ClearEffort));
        let _ = handle.send(prompt("use defaults"));
        timeout(Duration::from_secs(5), verified_rx.recv())
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn streams_a_turn_with_tools_approvals_plans_and_usage_into_the_transcript() {
        let dir = tempfile::tempdir().unwrap();
        let config = SessionConfig {
            permission: Some("auto".into()),
            effort: Some("high".into()),
            ..SessionConfig::default()
        };
        let spec = spec(dir.path().to_owned(), None, config);
        let cwd = dir.path().to_string_lossy().into_owned();
        let (handle, mut watch) = start(
            spec,
            mock_connector(Vec::new(), move |_, mut peer| {
                let cwd = cwd.clone();
                async move {
                    let start = peer.handshake("thr-1").await;
                    assert_eq!(start["method"], "thread/start");
                    assert_eq!(start["params"]["cwd"], cwd);
                    assert_eq!(start["params"]["approvalPolicy"], "on-request");
                    assert_eq!(start["params"]["sandbox"], "workspace-write");
                    let turn = peer.expect("turn/start").await;
                    assert_eq!(turn["params"]["threadId"], "thr-1");
                    assert_eq!(turn["params"]["input"][0]["text"], "make hello.txt");
                    assert_eq!(turn["params"]["effort"], "high");
                    assert_eq!(turn["params"]["sandboxPolicy"]["type"], "workspaceWrite");
                    peer.reply(&turn, json!({ "turn": { "id": "turn-1" } }))
                        .await;
                    let thread = json!("thr-1");
                    peer.notify(
                        "item/reasoning/summaryTextDelta",
                        json!({ "threadId": thread, "itemId": "r", "delta": "thinking" }),
                    )
                    .await;
                    peer.notify(
                        "item/agentMessage/delta",
                        json!({ "threadId": thread, "itemId": "m1", "delta": "On it." }),
                    )
                    .await;
                    peer.notify(
                        "item/started",
                        json!({ "threadId": thread, "item": {
                            "type": "commandExecution", "id": "c1", "command": "echo hi > hello.txt"
                        } }),
                    )
                    .await;
                    peer.send(json!({
                        "id": 0,
                        "method": "item/commandExecution/requestApproval",
                        "params": { "threadId": thread, "itemId": "c1", "command": "echo hi > hello.txt" }
                    }))
                    .await;
                    let answer = peer.read().await;
                    assert_eq!(answer["id"], 0);
                    assert_eq!(answer["result"]["decision"], "acceptForSession");
                    peer.notify(
                        "item/commandExecution/outputDelta",
                        json!({ "threadId": thread, "itemId": "c1", "delta": "hi" }),
                    )
                    .await;
                    let long_output = format!("{}tail", "x".repeat(4500));
                    peer.notify(
                        "item/commandExecution/outputDelta",
                        json!({ "threadId": thread, "itemId": "c1", "delta": long_output }),
                    )
                    .await;
                    peer.notify(
                        "item/completed",
                        json!({ "threadId": thread, "item": {
                            "type": "commandExecution", "id": "c1", "command": "echo hi > hello.txt",
                            "status": "completed", "aggregatedOutput": "hi\n", "exitCode": 0
                        } }),
                    )
                    .await;
                    peer.notify(
                        "item/completed",
                        json!({ "threadId": thread, "item": {
                            "type": "fileChange", "id": "f1", "status": "completed",
                            "changes": [{
                                "path": "src/lib.rs",
                                "kind": { "type": "update", "move_path": null },
                                "diff": "@@ -1 +1 @@\n-old\n+new\n"
                            }]
                        } }),
                    )
                    .await;
                    peer.notify(
                        "turn/plan/updated",
                        json!({ "threadId": thread, "plan": [
                            { "step": "write", "status": "completed" },
                            { "step": "test", "status": "inProgress" }
                        ] }),
                    )
                    .await;
                    peer.notify(
                        "thread/tokenUsage/updated",
                        json!({ "threadId": thread, "tokenUsage": {
                            "last": { "inputTokens": 100, "cachedInputTokens": 40, "outputTokens": 5, "cacheWriteInputTokens": 0 },
                            "modelContextWindow": 1000
                        } }),
                    )
                    .await;
                    peer.notify(
                        "item/agentMessage/delta",
                        json!({ "threadId": "other", "itemId": "x", "delta": "not ours" }),
                    )
                    .await;
                    peer.notify(
                        "item/agentMessage/delta",
                        json!({ "threadId": thread, "itemId": "m2", "delta": "Done." }),
                    )
                    .await;
                    peer.notify(
                        "turn/completed",
                        json!({ "threadId": thread, "turn": { "id": "turn-1", "status": "completed" } }),
                    )
                    .await;
                    let _ = peer.lines.next_line().await;
                }
            }),
        );
        handle.send(prompt("make hello.txt")).unwrap();

        let (mut bound, mut models, mut model) = (None, None, None);
        while bound.is_none() || models.is_none() || model.is_none() {
            match timeout(Duration::from_secs(5), watch.notices.recv())
                .await
                .unwrap()
                .unwrap()
            {
                SessionNotice::Bound { native_id, .. } => bound = Some(native_id),
                SessionNotice::Capabilities { models: list, .. } => models = list,
                SessionNotice::ModelChanged { model: name, .. } => model = Some(name),
                _ => {}
            }
        }
        assert_eq!(bound.as_deref(), Some("thr-1"));
        assert_eq!(model.as_deref(), Some("gpt-test"));
        assert_eq!(
            models.unwrap(),
            [ModelInfo {
                id: "gpt-test".into(),
                label: "GPT Test".into(),
                efforts: Vec::new()
            }]
        );

        assert_eq!(
            watch.agent().await,
            AgentEvent::ThoughtDelta("thinking".into())
        );
        assert_eq!(watch.agent().await, AgentEvent::TextItemStarted);
        assert_eq!(watch.agent().await, AgentEvent::TextDelta("On it.".into()));
        let AgentEvent::ToolCall(call) = watch.agent().await else {
            panic!("expected the command tool call");
        };
        assert_eq!((call.id.0.as_str(), call.kind), ("c1", ToolKind::Execute));
        let AgentEvent::PermissionRequest {
            id,
            tool_call,
            detail,
            options,
            ..
        } = watch.agent().await
        else {
            panic!("expected an approval request");
        };
        assert_eq!(tool_call, Some(ToolCallId::new("c1")));
        assert_eq!(detail.as_deref(), Some("echo hi > hello.txt"));
        let ids: Vec<&str> = options.iter().map(|option| option.id.as_str()).collect();
        assert_eq!(ids, ["accept", "acceptForSession", "decline"]);
        handle
            .send(SessionControl::RespondPermission {
                request: id.clone(),
                option: "not-an-option".into(),
            })
            .unwrap();
        handle
            .send(SessionControl::RespondPermission {
                request: id.clone(),
                option: "acceptForSession".into(),
            })
            .unwrap();
        assert_eq!(
            watch.agent().await,
            AgentEvent::PermissionResolved {
                id,
                option: "acceptForSession".into()
            }
        );

        let AgentEvent::ToolUpdate(streaming) = watch.agent().await else {
            panic!("expected streamed output");
        };
        assert_eq!(streaming.status, None);
        let AgentEvent::ToolUpdate(large) = watch.agent().await else {
            panic!("expected large streamed output");
        };
        let Some(ToolContent::Terminal(terminal)) = large.content.as_ref().and_then(|c| c.first())
        else {
            panic!("expected terminal content");
        };
        assert!(terminal.output.starts_with('…'));
        assert!(terminal.output.ends_with("tail"));
        assert!(terminal.output.len() <= MAX_TOOL_OUTPUT + '…'.len_utf8());
        let AgentEvent::ToolUpdate(done) = watch.agent().await else {
            panic!("expected the finished command");
        };
        assert_eq!(done.status, Some(ToolStatus::Completed));
        assert_eq!(
            done.content,
            Some(vec![ToolContent::Terminal(Box::new(TerminalOutput {
                command: "echo hi > hello.txt".into(),
                output: "hi\n".into(),
                exit_code: Some(0),
            }))])
        );
        let AgentEvent::ToolCall(edit) = watch.agent().await else {
            panic!("expected the edit tool call");
        };
        assert_eq!(
            (edit.kind, edit.title.as_str()),
            (ToolKind::Edit, "Edit lib.rs")
        );
        let AgentEvent::ToolUpdate(edited) = watch.agent().await else {
            panic!("expected the edit result");
        };
        assert_eq!(
            edited.content,
            Some(vec![ToolContent::Diff(Box::new(FileDiff {
                path: "src/lib.rs".into(),
                old_text: Some("old\n".into()),
                new_text: "new\n".into(),
            }))])
        );
        assert_eq!(
            watch.agent().await,
            AgentEvent::Plan(vec![
                PlanItem {
                    content: "write".into(),
                    status: PlanStatus::Completed
                },
                PlanItem {
                    content: "test".into(),
                    status: PlanStatus::InProgress
                },
            ])
        );
        assert_eq!(watch.agent().await, AgentEvent::TextItemStarted);
        assert_eq!(watch.agent().await, AgentEvent::TextDelta("Done.".into()));
        assert_eq!(
            watch.agent().await,
            AgentEvent::TurnEnded(StopReason::EndTurn)
        );
        watch.status(SessionStatus::Idle).await;
        handle.send(SessionControl::Close).unwrap();
    }

    #[tokio::test]
    async fn full_access_set_mid_turn_accepts_the_waiting_and_later_approvals() {
        let dir = tempfile::tempdir().unwrap();
        let config = SessionConfig {
            permission: Some("auto".into()),
            ..SessionConfig::default()
        };
        let spec = spec(dir.path().to_owned(), None, config);
        let (handle, mut watch) = start(
            spec,
            mock_connector(Vec::new(), |_, mut peer| async move {
                peer.handshake("thr-a").await;
                let turn = peer.expect("turn/start").await;
                peer.reply(&turn, json!({ "turn": { "id": "turn-a" } }))
                    .await;
                let approval = |id: u64, method: &str| {
                    json!({
                        "id": id,
                        "method": method,
                        "params": { "threadId": "thr-a", "itemId": format!("i{id}"), "command": "rm -rf build" }
                    })
                };
                peer.send(approval(0, "item/commandExecution/requestApproval"))
                    .await;
                let first = peer.read().await;
                assert_eq!(
                    (first["id"].clone(), first["result"]["decision"].clone()),
                    (json!(0), json!("accept"))
                );
                peer.send(approval(1, "item/fileChange/requestApproval"))
                    .await;
                let second = peer.read().await;
                assert_eq!(
                    (second["id"].clone(), second["result"]["decision"].clone()),
                    (json!(1), json!("accept"))
                );
                peer.notify(
                    "turn/completed",
                    json!({ "threadId": "thr-a", "turn": { "id": "turn-a", "status": "completed" } }),
                )
                .await;
                let _ = peer.lines.next_line().await;
            }),
        );
        handle.send(prompt("clean")).unwrap();
        let id = loop {
            if let AgentEvent::PermissionRequest { id, .. } = watch.agent().await {
                break id;
            }
        };
        handle
            .send(SessionControl::SetSetting(SessionSetting::Permission(
                "full-access".into(),
            )))
            .unwrap();
        let mut rest = Vec::new();
        loop {
            match watch.agent().await {
                AgentEvent::TurnEnded(reason) => {
                    assert_eq!(reason, StopReason::EndTurn);
                    break;
                }
                event => rest.push(event),
            }
        }
        let asks: Vec<&AgentEvent> = rest
            .iter()
            .filter(|event| {
                matches!(
                    event,
                    AgentEvent::PermissionRequest { .. } | AgentEvent::PermissionResolved { .. }
                )
            })
            .collect();
        assert_eq!(
            asks,
            [&AgentEvent::PermissionResolved {
                id,
                option: "accept".into()
            }]
        );
        handle.send(SessionControl::Close).unwrap();
    }

    #[tokio::test]
    async fn question_resolution_is_emitted_once_for_duplicate_responses() {
        let dir = tempfile::tempdir().unwrap();
        let spec = spec(dir.path().to_owned(), None, SessionConfig::default());
        let (handle, mut watch) = start(
            spec,
            mock_connector(Vec::new(), |_, mut peer| async move {
                peer.handshake("thr-q").await;
                let turn = peer.expect("turn/start").await;
                peer.reply(&turn, json!({ "turn": { "id": "turn-q" } }))
                    .await;
                peer.send(json!({
                    "id": 7,
                    "method": "item/tool/requestUserInput",
                    "params": {
                        "threadId": "thr-q",
                        "questions": [{
                            "header": "environment",
                            "id": "env",
                            "question": "Which environment?",
                            "options": [
                                { "label": "staging", "description": "Safe test environment" },
                                { "label": "production", "description": "Live environment" }
                            ]
                        }]
                    }
                }))
                .await;
                let response = peer.read().await;
                assert_eq!(response["id"], json!(7));
                assert_eq!(
                    response["result"]["answers"]["env"]["answers"],
                    json!(["production"])
                );
                peer.notify(
                    "turn/completed",
                    json!({ "threadId": "thr-q", "turn": { "id": "turn-q", "status": "completed" } }),
                )
                .await;
                let _ = peer.lines.next_line().await;
            }),
        );
        handle.send(prompt("deploy")).unwrap();
        let id = loop {
            if let AgentEvent::QuestionRequest { id, .. } = watch.agent().await {
                break id;
            }
        };
        let answers: hl_core::QuestionAnswers =
            vec![("environment".to_owned(), "production".to_owned())].into();
        handle
            .send(SessionControl::RespondQuestion {
                request: id.clone(),
                answers: vec![("unknown".to_owned(), "invalid".to_owned())].into(),
            })
            .unwrap();
        handle
            .send(SessionControl::RespondQuestion {
                request: id.clone(),
                answers: answers.clone(),
            })
            .unwrap();
        handle
            .send(SessionControl::RespondQuestion {
                request: id.clone(),
                answers: vec![("environment".to_owned(), "staging".to_owned())].into(),
            })
            .unwrap();
        assert_eq!(
            watch.agent().await,
            AgentEvent::QuestionResolved { id, answers }
        );
        loop {
            match watch.agent().await {
                AgentEvent::QuestionResolved { .. } => {
                    panic!("duplicate question response emitted a second resolution")
                }
                AgentEvent::TurnEnded(reason) => {
                    assert_eq!(reason, StopReason::EndTurn);
                    break;
                }
                _ => {}
            }
        }
        handle.send(SessionControl::Close).unwrap();
    }

    #[tokio::test]
    async fn resumes_the_native_thread_steers_and_cancels_with_interrupt() {
        let dir = tempfile::tempdir().unwrap();
        let spec = spec(
            dir.path().to_owned(),
            Some("thr-old"),
            SessionConfig::default(),
        );
        let (handle, mut watch) = start(
            spec,
            mock_connector(Vec::new(), |_, mut peer| async move {
                let resume = peer.handshake("thr-old").await;
                assert_eq!(resume["method"], "thread/resume");
                assert_eq!(resume["params"]["threadId"], "thr-old");
                let turn = peer.expect("turn/start").await;
                peer.reply(&turn, json!({ "turn": { "id": "turn-9" } }))
                    .await;
                let steer = peer.expect("turn/steer").await;
                assert_eq!(steer["params"]["expectedTurnId"], "turn-9");
                assert_eq!(steer["params"]["input"][0]["text"], "also add tests");
                peer.reply(&steer, json!({})).await;
                let interrupt = peer.expect("turn/interrupt").await;
                assert_eq!(interrupt["params"]["turnId"], "turn-9");
                peer.reply(&interrupt, json!({})).await;
                peer.notify(
                    "turn/completed",
                    json!({ "threadId": "thr-old", "turn": { "id": "turn-9", "status": "interrupted" } }),
                )
                .await;
                let _ = peer.lines.next_line().await;
            }),
        );
        handle.send(prompt("go on")).unwrap();
        watch.status(SessionStatus::Running).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        handle
            .send(SessionControl::Steer {
                text: "also add tests".into(),
                attachments: Vec::new(),
            })
            .unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        handle.send(SessionControl::Cancel).unwrap();
        assert_eq!(
            watch.agent().await,
            AgentEvent::TurnEnded(StopReason::Cancelled)
        );
        watch.status(SessionStatus::Idle).await;
        while let Ok(Some(notice)) = timeout(Duration::from_millis(300), watch.notices.recv()).await
        {
            assert!(
                !matches!(notice, SessionNotice::Bound { .. }),
                "a resumed thread keeps its id"
            );
        }
        handle.send(SessionControl::Close).unwrap();
    }

    #[tokio::test]
    async fn reviews_use_review_start_and_a_failed_turn_reports_its_error() {
        let dir = tempfile::tempdir().unwrap();
        let spec = spec(dir.path().to_owned(), None, SessionConfig::default());
        let (handle, mut watch) = start(
            spec,
            mock_connector(Vec::new(), |_, mut peer| async move {
                peer.handshake("thr-2").await;
                let review = peer.expect("review/start").await;
                assert_eq!(review["params"]["target"]["type"], "baseBranch");
                assert_eq!(review["params"]["target"]["branch"], "main");
                peer.reply(&review, json!({ "turn": { "id": "turn-r" } }))
                    .await;
                let review_payload = json!({
                    "findings": [{
                        "title": "Preserve queued input",
                        "body": "Cancellation drops the draft.",
                        "confidence_score": 0.9,
                        "priority": 1,
                        "code_location": {
                            "absolute_file_path": "/tmp/src/app.rs",
                            "line_range": { "start": 10, "end": 12 }
                        }
                    }],
                    "overall_correctness": "patch is incorrect",
                    "overall_explanation": "One issue remains.",
                    "overall_confidence_score": 0.8
                })
                .to_string();
                peer.notify(
                    "item/completed",
                    json!({ "threadId": "thr-2", "item": {
                        "type": "exitedReviewMode", "id": "rv", "review": review_payload
                    } }),
                )
                .await;
                peer.notify(
                    "turn/completed",
                    json!({ "threadId": "thr-2", "turn": { "id": "turn-r", "status": "completed" } }),
                )
                .await;
                let turn = peer.expect("turn/start").await;
                peer.reply(&turn, json!({ "turn": { "id": "turn-3" } }))
                    .await;
                peer.notify(
                    "turn/completed",
                    json!({ "threadId": "thr-2", "turn": {
                        "id": "turn-3", "status": "failed", "error": { "message": "usage limit reached" }
                    } }),
                )
                .await;
                let _ = peer.lines.next_line().await;
            }),
        );
        handle
            .send(SessionControl::Review(ReviewTarget::BaseBranch(
                "main".into(),
            )))
            .unwrap();
        let AgentEvent::ReviewResult(result) = watch.agent().await else {
            panic!("expected structured review results");
        };
        assert_eq!(result.findings.len(), 1);
        assert_eq!(result.findings[0].title, "Preserve queued input");
        assert_eq!(result.findings[0].line_end, 12);
        assert_eq!(
            watch.agent().await,
            AgentEvent::TurnEnded(StopReason::EndTurn)
        );
        handle.send(prompt("next")).unwrap();
        let AgentEvent::Error(error) = watch.agent().await else {
            panic!("expected the turn error");
        };
        assert_eq!(error.message, "usage limit reached");
        watch.status(SessionStatus::Failed).await;
        handle.send(SessionControl::Close).unwrap();
    }
}
