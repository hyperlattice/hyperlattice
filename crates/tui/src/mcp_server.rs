use crate::orchestrate::{
    self, OrchestrateContext, build_structured_driver, capture_pty_text, connect_mux,
    parse_duration, pty_shell_command, read_structured_output, refresh_worker_any,
    refresh_workers_selected, send_pty, spawn_pty, spawn_structured, wait_workers,
    worker_diff_text,
};
use eyre::{Result, bail, eyre};
use hl_engine::orchestrator::{self, OrchestratorStore, WorkerDriver, WorkerLabel};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

struct ServerState<'a> {
    context: &'a OrchestrateContext,
    stores: HashMap<String, OrchestratorStore>,
    local_mux: Option<Arc<hl_mux::client::MuxClient>>,
}

impl<'a> ServerState<'a> {
    fn new(context: &'a OrchestrateContext) -> Self {
        Self {
            context,
            stores: HashMap::new(),
            local_mux: None,
        }
    }

    fn store(&mut self, selector: Option<&str>) -> Result<&mut OrchestratorStore> {
        let run = orchestrator::resolve_run(self.context.root(), selector)?;
        let key = run.to_string();
        if !self.stores.contains_key(&key) {
            self.stores.insert(
                key.clone(),
                OrchestratorStore::open(self.context.root(), run)?,
            );
        }
        Ok(self.stores.get_mut(&key).expect("store was inserted"))
    }

    async fn local_mux(&mut self) -> Result<Arc<hl_mux::client::MuxClient>> {
        if self.local_mux.is_none() {
            self.local_mux = Some(Arc::new(connect_mux(self.context, None).await?));
        }
        Ok(self.local_mux.as_ref().expect("mux was inserted").clone())
    }
}

fn worker_value(worker: &hl_engine::orchestrator::WorkerRecord) -> Value {
    json!({
        "id": worker.id,
        "run": worker.run,
        "label": worker.label,
        "driver": worker.driver,
        "status": worker.status,
        "owns": worker.owns,
        "cwd": worker.cwd,
        "worktree": worker.worktree,
        "branch": worker.branch,
        "turn": worker.turn,
        "error": worker.error,
        "created_at": worker.created_at,
        "updated_at": worker.updated_at,
        "output": {
            "session_id": worker.output.session_id,
            "session_cwd": worker.output.session_cwd,
            "session_branch": worker.output.session_branch,
            "output_bytes": worker.output.output_bytes,
            "text_bytes": worker.output.text_bytes,
            "event_count": worker.output.event_count,
            "result_success": worker.output.result_success,
            "result_error": worker.output.result_error,
            "cancelled": worker.output.cancelled,
            "waiting_for_approval": worker.output.waiting_for_approval,
            "waiting_for_input": worker.output.waiting_for_input,
        }
    })
}

fn local_pty(worker: &hl_engine::orchestrator::WorkerRecord) -> bool {
    matches!(&worker.driver, WorkerDriver::PtyMux { server: None, .. })
}

fn mux_ref(mux: &Option<Arc<hl_mux::client::MuxClient>>) -> Option<&hl_mux::client::MuxClient> {
    mux.as_ref().map(|client| client.as_ref())
}

fn mux_unreachable(worker: &hl_engine::orchestrator::WorkerRecord) -> bool {
    worker.error.as_deref().is_some_and(|error| {
        error.contains("mux is unreachable") || error.contains("pty pane is unreachable")
    })
}

pub async fn serve(context: OrchestrateContext) -> Result<()> {
    let mut input = BufReader::new(tokio::io::stdin()).lines();
    let output = Arc::new(tokio::sync::Mutex::new(tokio::io::stdout()));
    let mut state = ServerState::new(&context);
    while let Some(line) = input.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        let parsed = serde_json::from_str::<Value>(&line);
        if let Ok(message) = &parsed
            && is_wait_call(message)
        {
            let message = message.clone();
            let context = context.clone();
            let output = Arc::clone(&output);
            tokio::spawn(async move {
                let response = handle_wait_message(context, message).await;
                let _ = write_response(&output, response).await;
            });
            continue;
        }
        let response = match parsed {
            Ok(message) => handle_message(&mut state, &message).await,
            Err(error) => Some(error_response(
                Value::Null,
                -32700,
                &format!("parse error: {error}"),
            )),
        };
        if let Some(response) = response {
            write_response(&output, response).await?;
        }
    }
    Ok(())
}

async fn write_response(
    output: &tokio::sync::Mutex<tokio::io::Stdout>,
    response: Value,
) -> Result<()> {
    let mut encoded = serde_json::to_vec(&response)?;
    encoded.push(b'\n');
    let mut output = output.lock().await;
    output.write_all(&encoded).await?;
    output.flush().await?;
    Ok(())
}

fn is_wait_call(message: &Value) -> bool {
    message.get("id").is_some()
        && message.get("method").and_then(Value::as_str) == Some("tools/call")
        && message
            .get("params")
            .and_then(|params| params.get("name"))
            .and_then(Value::as_str)
            == Some("orchestrate_wait")
}

async fn handle_wait_message(context: OrchestrateContext, message: Value) -> Value {
    let id = message.get("id").cloned().unwrap_or(Value::Null);
    match call_wait_independent(&context, message.get("params")).await {
        Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
        Err(error) => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "content": [{ "type": "text", "text": error.to_string() }],
                "isError": true
            }
        }),
    }
}

async fn call_wait_independent(
    context: &OrchestrateContext,
    params: Option<&Value>,
) -> Result<Value> {
    let empty = json!({});
    let args = params
        .and_then(|params| params.get("arguments"))
        .unwrap_or(&empty);
    wait_tool_value(context, args, string_arg(args, "run")?).await
}

async fn wait_tool_value(
    context: &OrchestrateContext,
    args: &Value,
    selector: Option<String>,
) -> Result<Value> {
    let labels = strings_arg(args, "labels")?;
    let any = bool_arg(args, "any")?;
    let timeout = string_arg(args, "timeout")?
        .as_deref()
        .map(parse_duration)
        .transpose()?;
    let run = match selector {
        Some(run) => orchestrator::resolve_run(context.root(), Some(&run))?,
        None => orchestrator::resolve_run(context.root(), None)?,
    };
    let mut store = OrchestratorStore::open(context.root(), run)?;
    let workers = wait_workers(context, &mut store, &labels, any, timeout).await?;
    let value = json!({ "workers": workers.iter().map(worker_value).collect::<Vec<_>>() });
    tool_success(value)
}

async fn handle_message(state: &mut ServerState<'_>, message: &Value) -> Option<Value> {
    let id = message.get("id").cloned();
    let Some(method) = message.get("method").and_then(Value::as_str) else {
        return id.map(|id| error_response(id, -32600, "missing method"));
    };
    if method.starts_with("notifications/") {
        return None;
    }
    let id = id?;
    let result = match method {
        "initialize" => Ok(initialize_result(message.get("params"))),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": tools() })),
        "tools/call" => match call_tool(state, message.get("params")).await {
            Ok(result) => Ok(result),
            Err(error) => {
                state.local_mux = None;
                Ok(tool_error(error))
            }
        },
        _ => Err((-32601, format!("method not found: {method}"))),
    };
    Some(match result {
        Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
        Err((code, message)) => error_response(id, code, &message),
    })
}

fn initialize_result(params: Option<&Value>) -> Value {
    let requested = params
        .and_then(|params| params.get("protocolVersion"))
        .and_then(Value::as_str)
        .unwrap_or("2025-06-18");
    json!({
        "protocolVersion": requested,
        "capabilities": {
            "tools": { "listChanged": false }
        },
        "serverInfo": {
            "name": "hyperlattice",
            "version": env!("CARGO_PKG_VERSION"),
        },
        "instructions": "Use the orchestrate_* tools to create, control, read, and wait for Hyperlattice workers."
    })
}

fn error_response(id: Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": message }
    })
}

fn tool_error(error: eyre::Report) -> Value {
    json!({
        "content": [{ "type": "text", "text": error.to_string() }],
        "isError": true
    })
}

fn tool_success(value: Value) -> Result<Value> {
    let text = serde_json::to_string(&value)?;
    Ok(json!({
        "content": [{ "type": "text", "text": text }]
    }))
}

async fn call_tool(state: &mut ServerState<'_>, params: Option<&Value>) -> Result<Value> {
    let Some(name) = params
        .and_then(|params| params.get("name"))
        .and_then(Value::as_str)
    else {
        bail!("tools/call requires a tool name");
    };
    let context = state.context;
    let empty = json!({});
    let args = params
        .and_then(|params| params.get("arguments"))
        .unwrap_or(&empty);
    let pinned_run = if name == "orchestrate_init" {
        None
    } else {
        Some(match string_arg(args, "run")? {
            Some(run) => run,
            None => orchestrator::resolve_run(state.context.root(), None)?.to_string(),
        })
    };
    let value = match name {
        "orchestrate_init" => tool_init(context, args)?,
        "orchestrate_spawn" => tool_spawn(state, args, pinned_run.clone()).await?,
        "orchestrate_status" => {
            let label = required_string(args, "label")?;
            let selector = pinned_run.clone();
            let uses_mux = local_pty(&state.store(selector.as_deref())?.worker(&label)?);
            let mux = if uses_mux {
                state.local_mux().await.ok()
            } else {
                None
            };
            let store = state.store(selector.as_deref())?;
            let worker = refresh_worker_any(context, store, &label, mux_ref(&mux)).await?;
            let stale_mux = uses_mux && mux_unreachable(&worker);
            if stale_mux {
                state.local_mux = None;
            }
            worker_value(&worker)
        }
        "orchestrate_list" => {
            let selector = pinned_run.clone();
            let uses_mux = state
                .store(selector.as_deref())?
                .workers()?
                .iter()
                .any(local_pty);
            let mux = if uses_mux {
                state.local_mux().await.ok()
            } else {
                None
            };
            let store = state.store(selector.as_deref())?;
            let workers = refresh_workers_selected(context, store, None, mux_ref(&mux)).await?;
            if uses_mux && workers.iter().any(mux_unreachable) {
                state.local_mux = None;
            }
            json!(workers.iter().map(worker_value).collect::<Vec<_>>())
        }
        "orchestrate_send" => {
            let label = required_string(args, "label")?;
            let prompt = required_string(args, "prompt")?;
            let selector = pinned_run.clone();
            let driver = state
                .store(selector.as_deref())?
                .worker(&label)?
                .driver
                .clone();
            let uses_mux = matches!(&driver, WorkerDriver::PtyMux { server: None, .. });
            let mux = if uses_mux {
                state.local_mux().await.ok()
            } else {
                None
            };
            let store = state.store(selector.as_deref())?;
            let worker = match driver {
                WorkerDriver::Structured { .. } => {
                    spawn_structured(context, store, &label, Some(&prompt))?
                }
                WorkerDriver::PtyMux { .. } => {
                    send_pty(context, store, &label, &prompt, mux_ref(&mux)).await?
                }
                WorkerDriver::Cloud { .. } => {
                    bail!("cloud orchestrator workers are not implemented yet")
                }
            };
            worker_value(&worker)
        }
        "orchestrate_read" => tool_read(state, args, pinned_run.clone()).await?,
        "orchestrate_wait" => return wait_tool_value(context, args, pinned_run).await,
        "orchestrate_cancel" => {
            let label = required_string(args, "label")?;
            let selector = pinned_run.clone();
            let uses_mux = local_pty(&state.store(selector.as_deref())?.worker(&label)?);
            let mux = if uses_mux {
                state.local_mux().await.ok()
            } else {
                None
            };
            let store = state.store(selector.as_deref())?;
            refresh_worker_any(context, store, &label, mux_ref(&mux)).await?;
            let worker = if matches!(store.worker(&label)?.driver, WorkerDriver::PtyMux { .. }) {
                orchestrate::cancel_pty_worker(context, store, &label, mux_ref(&mux)).await?
            } else {
                store.cancel_worker(&label)?
            };
            worker_value(&worker)
        }
        "orchestrate_events" => {
            let selector = pinned_run.clone();
            let tail = usize_arg(args, "tail")?.unwrap_or(100).max(1);
            let store = state.store(selector.as_deref())?;
            let run_id = store.run().id.to_string();
            let mut since = usize_arg(args, "since")?.unwrap_or(0) as u64;
            let mut offset = None;
            if let Some(cursor) = args.get("cursor") {
                let cursor_run = cursor.get("run").and_then(Value::as_str);
                if cursor_run == Some(run_id.as_str()) {
                    since = cursor
                        .get("sequence")
                        .and_then(Value::as_u64)
                        .ok_or_else(|| eyre!("cursor requires an integer sequence"))?;
                    offset = cursor
                        .get("offset")
                        .map(|value| {
                            value
                                .as_u64()
                                .ok_or_else(|| eyre!("cursor offset requires an integer"))
                        })
                        .transpose()?;
                } else {
                    since = 0;
                }
            }
            let (events, next_offset, has_more) =
                store.events_since_from_offset(since, offset.unwrap_or(0), tail)?;
            let next_since = events.last().map(|event| event.sequence).unwrap_or(since);
            json!({
                "events": events,
                "next_since": next_since,
                "cursor": { "run": run_id, "sequence": next_since, "offset": next_offset },
                "has_more": has_more,
            })
        }
        _ => bail!("unknown tool: {name}"),
    };
    tool_success(value)
}

fn tool_init(context: &OrchestrateContext, args: &Value) -> Result<Value> {
    let cwd = std::env::current_dir()?;
    let store = OrchestratorStore::init(
        context.root(),
        string_arg(args, "name")?,
        string_arg(args, "goal")?,
        cwd,
    )?;
    Ok(serde_json::to_value(store.run())?)
}

async fn tool_spawn(
    state: &mut ServerState<'_>,
    args: &Value,
    pinned_run: Option<String>,
) -> Result<Value> {
    let context = state.context;
    let label = required_string(args, "label")?;
    let prompt = string_arg(args, "prompt")?;
    let worktree = bool_arg(args, "worktree")?;
    let mut branch = string_arg(args, "branch")?;
    if branch.is_some() && !worktree {
        bail!("branch requires worktree");
    }
    let driver = match string_arg(args, "driver")?
        .as_deref()
        .unwrap_or("structured")
    {
        "structured" => build_structured_driver(
            context,
            string_arg(args, "provider")?
                .as_deref()
                .unwrap_or("hyperlattice"),
            string_arg(args, "account")?.as_deref(),
            string_arg(args, "model")?,
            string_arg(args, "effort")?,
        )?,
        "pty" => {
            let Some(command) =
                string_arg(args, "cmd")?.filter(|command| !command.trim().is_empty())
            else {
                bail!("pty workers require cmd");
            };
            WorkerDriver::PtyMux {
                server: string_arg(args, "server")?.map(hl_core::SharedText::from),
                session: None,
                pane: None,
                command: pty_shell_command(&command)
                    .into_iter()
                    .map(hl_core::SharedText::from)
                    .collect(),
            }
        }
        "cloud" => bail!("cloud orchestrator workers are not implemented yet"),
        driver => bail!("unknown driver: {driver}"),
    };
    if let WorkerDriver::PtyMux {
        server: Some(server),
        ..
    } = &driver
    {
        orchestrate::validate_mux_endpoint(server.as_ref())?;
    }
    let mut cwd = match string_arg(args, "cwd")? {
        Some(cwd) => PathBuf::from(cwd),
        None => std::env::current_dir()?,
    }
    .canonicalize()?;
    let owns = strings_arg(args, "owns")?;
    let selector = pinned_run.clone();
    let store = state.store(selector.as_deref())?;
    orchestrator::validate_label(&label)?;
    if store.find_worker(&label)?.is_some() {
        bail!("worker label {label:?} already exists");
    }
    let mut created_worktree = None;
    if worktree {
        let fallback = format!(
            "hl-{}",
            &orchestrator::worker_id_for(store.run().id, &label).to_string()[..8]
        );
        let branch_name = branch
            .clone()
            .filter(|branch| !branch.trim().is_empty())
            .unwrap_or(fallback);
        if matches!(driver, WorkerDriver::PtyMux { .. }) {
            let worktree_path = cwd.join(".worktrees").join(branch_name.replace('/', "-"));
            let repo = cwd.clone();
            let output = std::process::Command::new("git")
                .current_dir(&cwd)
                .args(["worktree", "add", "-b", &branch_name])
                .arg(&worktree_path)
                .output()?;
            if !output.status.success() {
                bail!(
                    "git worktree add failed: {}",
                    String::from_utf8_lossy(&output.stderr).trim()
                );
            }
            cwd = worktree_path.clone();
            created_worktree = Some((repo, worktree_path, branch_name.clone()));
        }
        branch = Some(branch_name);
    }
    let worker = match store.add_worker(
        WorkerLabel::new(&label),
        driver,
        owns,
        cwd,
        worktree,
        branch,
    ) {
        Ok(worker) => worker,
        Err(error) => {
            if let Some((repo, path, branch)) = created_worktree {
                orchestrate::remove_created_worktree(&repo, &path, &branch);
            }
            return Err(error.into());
        }
    };
    let worker = match &worker.driver {
        WorkerDriver::Structured { .. } if prompt.is_some() => {
            spawn_structured(context, store, &label, prompt.as_deref())?
        }
        WorkerDriver::PtyMux { .. } => spawn_pty(context, store, &label, prompt.as_deref()).await?,
        _ => worker,
    };
    Ok(worker_value(&worker))
}

async fn tool_read(
    state: &mut ServerState<'_>,
    args: &Value,
    pinned_run: Option<String>,
) -> Result<Value> {
    let context = state.context;
    let label = required_string(args, "label")?;
    let tail = usize_arg(args, "tail")?.unwrap_or(200);
    let selector = pinned_run.clone();
    let uses_mux = local_pty(&state.store(selector.as_deref())?.worker(&label)?);
    let mux = if uses_mux {
        state.local_mux().await.ok()
    } else {
        None
    };
    let store = state.store(selector.as_deref())?;
    let worker = refresh_worker_any(context, store, &label, mux_ref(&mux)).await?;
    if uses_mux && mux_unreachable(&worker) {
        state.local_mux = None;
    }
    if bool_arg(args, "diff")? {
        return Ok(json!({
            "worker": worker_value(&worker),
            "diff": worker_diff_text(&worker)?,
        }));
    }
    if matches!(worker.driver, WorkerDriver::PtyMux { .. }) {
        return Ok(json!({
            "worker": worker_value(&worker),
            "text": capture_pty_text(context, &worker, tail, mux_ref(&mux)).await?,
        }));
    }
    let output = read_structured_output(&worker, tail)?;
    if bool_arg(args, "json")? {
        Ok(json!({
            "worker": worker_value(&worker),
            "events": output.rows,
        }))
    } else {
        Ok(json!({
            "worker": worker_value(&worker),
            "text": output.text,
            "errors": output.errors,
        }))
    }
}

fn required_string(args: &Value, key: &str) -> Result<String> {
    string_arg(args, key)?.ok_or_else(|| eyre!("missing required argument: {key}"))
}

fn string_arg(args: &Value, key: &str) -> Result<Option<String>> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok((!value.trim().is_empty()).then(|| value.clone())),
        Some(_) => bail!("argument {key} must be a string"),
    }
}

fn bool_arg(args: &Value, key: &str) -> Result<bool> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(value)) => Ok(*value),
        Some(_) => bail!("argument {key} must be a boolean"),
    }
}

fn usize_arg(args: &Value, key: &str) -> Result<Option<usize>> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(value)) => {
            let value = value
                .as_u64()
                .ok_or_else(|| eyre!("argument {key} must be a nonnegative integer"))?;
            usize::try_from(value)
                .map(Some)
                .map_err(|_| eyre!("argument {key} is too large"))
        }
        Some(_) => bail!("argument {key} must be an integer"),
    }
}

fn strings_arg(args: &Value, key: &str) -> Result<Vec<String>> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(values)) => values
            .iter()
            .map(|value| {
                value
                    .as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| eyre!("argument {key} must contain only strings"))
            })
            .collect(),
        Some(_) => bail!("argument {key} must be an array"),
    }
}

fn tools() -> Vec<Value> {
    let run = json!({ "type": "string", "description": "Run id, unique id prefix, or run name" });
    let label = json!({ "type": "string", "description": "Worker label" });
    vec![
        tool(
            "orchestrate_init",
            "Create an orchestration run",
            json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string" },
                    "goal": { "type": "string" }
                }
            }),
        ),
        tool(
            "orchestrate_spawn",
            "Add and start a worker",
            json!({
                "type": "object",
                "properties": {
                    "label": label,
                    "run": run,
                    "driver": { "type": "string", "enum": ["structured", "pty", "cloud"] },
                    "prompt": { "type": "string" },
                    "cmd": { "type": "string", "description": "Raw command for a PTY worker" },
                    "server": { "type": "string", "description": "Remote mux endpoint for a PTY worker" },
                    "provider": { "type": "string" },
                    "account": { "type": "string" },
                    "model": { "type": "string" },
                    "effort": { "type": "string" },
                    "worktree": { "type": "boolean" },
                    "branch": { "type": "string" },
                    "cwd": { "type": "string" },
                    "owns": { "type": "array", "items": { "type": "string" } }
                },
                "required": ["label"]
            }),
        ),
        tool(
            "orchestrate_status",
            "Refresh and return one worker",
            json!({
                "type": "object",
                "properties": { "label": label, "run": run },
                "required": ["label"]
            }),
        ),
        tool(
            "orchestrate_list",
            "Refresh and list workers",
            json!({
                "type": "object",
                "properties": { "run": run }
            }),
        ),
        tool(
            "orchestrate_send",
            "Send a prompt or terminal input to a worker",
            json!({
                "type": "object",
                "properties": {
                    "label": label,
                    "prompt": { "type": "string" },
                    "run": run
                },
                "required": ["label", "prompt"]
            }),
        ),
        tool(
            "orchestrate_read",
            "Read worker output, events, or its git diff",
            json!({
                "type": "object",
                "properties": {
                    "label": label,
                    "run": run,
                    "tail": { "type": "integer", "minimum": 1 },
                    "diff": { "type": "boolean" },
                    "json": { "type": "boolean" }
                },
                "required": ["label"]
            }),
        ),
        tool(
            "orchestrate_wait",
            "Wait for workers to reach terminal states",
            json!({
                "type": "object",
                "properties": {
                    "labels": { "type": "array", "items": { "type": "string" } },
                    "any": { "type": "boolean" },
                    "timeout": { "type": "string", "description": "Duration such as 10s, 5m, or 1h" },
                    "run": run
                }
            }),
        ),
        tool(
            "orchestrate_cancel",
            "Cancel a worker",
            json!({
                "type": "object",
                "properties": { "label": label, "run": run },
                "required": ["label"]
            }),
        ),
        tool(
            "orchestrate_events",
            "Read orchestration events",
            json!({
                "type": "object",
                "properties": {
                    "tail": { "type": "integer", "minimum": 1, "default": 100 },
                    "since": { "type": "integer", "minimum": 0 },
                    "cursor": {
                        "type": "object",
                        "properties": {
                            "run": { "type": "string" },
                            "sequence": { "type": "integer", "minimum": 0 },
                            "offset": { "type": "integer", "minimum": 0 }
                        }
                    },
                    "run": run
                }
            }),
        ),
    ]
}

fn tool(name: &str, description: &str, input_schema: Value) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": input_schema,
    })
}
