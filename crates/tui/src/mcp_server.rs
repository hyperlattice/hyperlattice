use crate::orchestrate::parse_duration;
use crate::paths::Paths;
use eyre::{Result, bail, eyre};
use hl_core::OrchestrationRunId;
use hl_engine::orchestrator::{self, OrchestratorStore};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot};
use tokio::time::timeout;

const CLI_TIMEOUT: Duration = Duration::from_secs(45);
const DEFAULT_READ_CHARS: usize = 100_000;
const MAX_READ_CHARS: usize = 1_000_000;

#[derive(Clone, Debug)]
pub struct McpServerOptions {
    pub paths: Paths,
    pub engine: &'static str,
    pub engine_server: Option<String>,
    pub engine_token: Option<String>,
    pub explicit_config_path: bool,
    pub explicit_data_path: bool,
}

pub async fn run(options: McpServerOptions) -> Result<()> {
    let stdin = tokio::io::stdin();
    let stdout = tokio::io::stdout();
    let mut lines = BufReader::new(stdin).lines();
    let (responses, mut response_rx) = mpsc::unbounded_channel::<Value>();
    let writer = tokio::spawn(async move {
        let mut out = tokio::io::BufWriter::new(stdout);
        while let Some(response) = response_rx.recv().await {
            let mut text = serde_json::to_string(&response)?;
            text.push('\n');
            out.write_all(text.as_bytes()).await?;
            out.flush().await?;
        }
        out.flush().await?;
        Ok::<(), eyre::Error>(())
    });
    let options = Arc::new(options);
    let pending = PendingRequests::default();
    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        handle_incoming(&options, &line, &responses, &pending).await;
    }
    drop(responses);
    writer.await??;
    Ok(())
}

type ResponseSender = mpsc::UnboundedSender<Value>;
type PendingRequests = Arc<Mutex<HashMap<String, oneshot::Sender<()>>>>;

fn request_key(id: &Value) -> String {
    serde_json::to_string(id).unwrap_or_default()
}

fn valid_request_id(id: &Value) -> bool {
    id.is_string() || id.as_i64().is_some() || id.as_u64().is_some()
}

fn cancel_pending(params: &Value, pending: &PendingRequests) {
    let Some(id) = params.get("requestId").filter(|id| valid_request_id(id)) else {
        return;
    };
    if let Some(cancel) = pending
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .remove(&request_key(id))
    {
        let _ = cancel.send(());
    }
}

fn send_response(responses: &ResponseSender, response: Value) {
    let _ = responses.send(response);
}

fn implicit_wait_run(
    options: &McpServerOptions,
    method: &str,
    params: &Value,
) -> Option<OrchestrationRunId> {
    if method != "tools/call"
        || params.get("name").and_then(Value::as_str) != Some("hyperlattice_worker_wait")
    {
        return None;
    }
    let needs_run = match params.get("arguments") {
        None | Some(Value::Null) => true,
        Some(Value::Object(arguments)) => arguments.get("run").is_none_or(|run| {
            run.is_null() || run.as_str().is_some_and(|run| run.trim().is_empty())
        }),
        Some(_) => false,
    };
    if !needs_run {
        return None;
    }
    let root = options.paths.data.join("orchestrator");
    orchestrator::resolve_run(&root, None).ok()
}

async fn handle_incoming(
    options: &Arc<McpServerOptions>,
    line: &str,
    responses: &ResponseSender,
    pending: &PendingRequests,
) {
    let request = match serde_json::from_str::<Value>(line) {
        Ok(request) => request,
        Err(error) => {
            send_response(
                responses,
                error_response(Value::Null, -32700, format!("parse error: {error}")),
            );
            return;
        }
    };
    let id = request.get("id").cloned();
    let has_valid_id = id.as_ref().is_some_and(valid_request_id);
    let malformed = request.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
        || (id.is_some() && !has_valid_id)
        || request.get("method").and_then(Value::as_str).is_none();
    if malformed {
        send_response(
            responses,
            error_response(
                if has_valid_id {
                    id.clone().unwrap_or(Value::Null)
                } else {
                    Value::Null
                },
                -32600,
                "invalid request".into(),
            ),
        );
        return;
    }
    let method = request
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let params = request.get("params").cloned().unwrap_or(Value::Null);
    if method.starts_with("notifications/") {
        if method == "notifications/cancelled" {
            cancel_pending(&params, pending);
        }
        return;
    }
    let Some(id) = id else {
        // Requests such as tools/call must carry an id. Without one they are
        // notifications, so they must not mutate orchestration state.
        return;
    };
    let is_wait = method == "tools/call"
        && params.get("name").and_then(Value::as_str) == Some("hyperlattice_worker_wait");
    if is_wait {
        let pinned_wait_run = implicit_wait_run(options, &method, &params);
        let key = request_key(&id);
        let (cancel, cancelled) = oneshot::channel();
        pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(key.clone(), cancel);
        let options = options.clone();
        let responses = responses.clone();
        let pending = pending.clone();
        tokio::spawn(async move {
            // Cancellation removes the request before signalling. Claim completion
            // under the same lock so a ready result cannot overtake cancellation.
            let result = tokio::select! {
                biased;
                _ = cancelled => None,
                result = handle_method(&options, &method, params, pinned_wait_run) => {
                    pending.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
                        .remove(&key).map(|_| result)
                }
            };
            let response = match result {
                None => error_response(id, -32800, "request cancelled".into()),
                Some(Ok(result)) => json!({"jsonrpc":"2.0","id":id,"result":result}),
                Some(Err(error)) => error_response(id, error.code, error.message),
            };
            send_response(&responses, response);
        });
        return;
    }
    let result = handle_method(options, &method, params, None).await;
    send_response(
        responses,
        match result {
            Ok(result) => json!({"jsonrpc":"2.0","id":id,"result":result}),
            Err(error) => error_response(id, error.code, error.message),
        },
    );
}

struct RpcError {
    code: i64,
    message: String,
}

fn rpc_error(code: i64, message: impl Into<String>) -> RpcError {
    RpcError {
        code,
        message: message.into(),
    }
}

fn error_response(id: Value, code: i64, message: String) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}

async fn handle_method(
    options: &McpServerOptions,
    method: &str,
    params: Value,
    pinned_wait_run: Option<OrchestrationRunId>,
) -> std::result::Result<Value, RpcError> {
    match method {
        "initialize" => {
            let requested = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or("2025-06-18");
            let protocol = if requested == "2025-06-18" {
                requested
            } else {
                "2025-06-18"
            };
            Ok(json!({
                "protocolVersion": protocol,
                "capabilities": {"tools": {"listChanged": false}},
                "serverInfo": {
                    "name": "hyperlattice",
                    "version": env!("CARGO_PKG_VERSION"),
                },
                "instructions": "Use the hyperlattice tools to inspect sessions and control background agent workers. Worker actions affect the local Hyperlattice data directory used to start this server."
            }))
        }
        "notifications/initialized" | "notifications/cancelled" => Ok(Value::Null),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({"tools": tools()})),
        "tools/call" => {
            let name = params
                .get("name")
                .and_then(Value::as_str)
                .ok_or_else(|| rpc_error(-32602, "tools/call requires a tool name"))?;
            let arguments = match params.get("arguments") {
                None | Some(Value::Null) => json!({}),
                Some(value) if value.is_object() => value.clone(),
                Some(_) => return Err(rpc_error(-32602, "tools/call arguments must be an object")),
            };
            Ok(call_tool(options, name, arguments, pinned_wait_run).await)
        }
        _ => Err(rpc_error(-32601, format!("method not found: {method}"))),
    }
}

fn tools() -> Vec<Value> {
    vec![
        tool(
            "hyperlattice_session_list",
            "List imported Hyperlattice sessions, optionally filtered by transcript search, account, or project.",
            json!({
                "type":"object",
                "properties":{
                    "query":{"type":"string","description":"Transcript text to search for"},
                    "account":{"type":"string","description":"Account slug or provider id"},
                    "project":{"type":"string","description":"Project id, name, or folder"},
                    "limit":{"type":"integer","minimum":1,"maximum":500,"default":50},
                    "includeArchived":{"type":"boolean","default":false}
                }
            }),
        ),
        tool(
            "hyperlattice_session_read",
            "Read an imported Hyperlattice session transcript by id, unique title, or @last.",
            json!({
                "type":"object",
                "properties":{
                    "session":{"type":"string","description":"Session id, unique title, or @last"},
                    "format":{"type":"string","enum":["markdown","jsonl"],"default":"markdown"},
                    "maxChars":{"type":"integer","minimum":1000,"maximum":1000000,"default":100000}
                },
                "required":["session"]
            }),
        ),
        tool(
            "hyperlattice_run_create",
            "Create a durable orchestration run for one or more background workers.",
            json!({
                "type":"object",
                "properties":{
                    "name":{"type":"string"},
                    "goal":{"type":"string"}
                }
            }),
        ),
        tool(
            "hyperlattice_worker_start",
            "Start a background agent worker in an orchestration run. Workers continue after the tool call returns.",
            json!({
                "type":"object",
                "properties":{
                    "run":{"type":"string","description":"Run id, unique id prefix, or run name; omit for the newest run"},
                    "label":{"type":"string","description":"Unique worker label within the run"},
                    "prompt":{"type":"string","description":"Initial prompt; omit to create an idle worker"},
                    "provider":{"type":"string","description":"Structured provider such as claude, codex, cursor, devin, or hyperlattice"},
                    "account":{"type":"string","description":"Account slug or provider id"},
                    "model":{"type":"string"},
                    "effort":{"type":"string"},
                    "cwd":{"type":"string","description":"Working directory for the worker"},
                    "worktree":{"type":"boolean","default":false},
                    "branch":{"type":"string"},
                    "node":{"type":"string","description":"Placement node, auto, or local"},
                    "requirements":{"type":"array","items":{"type":"string"},"description":"Placement constraints such as tag:linux or repo:hyperlattice/hyperlattice"}
                },
                "required":["label"]
            }),
        ),
        tool(
            "hyperlattice_worker_send",
            "Send a prompt or input to an existing background worker.",
            json!({
                "type":"object",
                "properties":{
                    "run":{"type":"string"},
                    "label":{"type":"string"},
                    "prompt":{"type":"string"}
                },
                "required":["label","prompt"]
            }),
        ),
        tool(
            "hyperlattice_worker_list",
            "List workers in an orchestration run.",
            json!({
                "type":"object",
                "properties":{"run":{"type":"string"}}
            }),
        ),
        tool(
            "hyperlattice_worker_status",
            "Read one background worker's current status.",
            json!({
                "type":"object",
                "properties":{
                    "run":{"type":"string"},
                    "label":{"type":"string"}
                },
                "required":["label"]
            }),
        ),
        tool(
            "hyperlattice_worker_read",
            "Read a worker's recent agent output or its current Git diff.",
            json!({
                "type":"object",
                "properties":{
                    "run":{"type":"string"},
                    "label":{"type":"string"},
                    "tail":{"type":"integer","minimum":1,"maximum":2000,"default":200},
                    "diff":{"type":"boolean","default":false},
                    "maxChars":{"type":"integer","minimum":1000,"maximum":1000000,"default":100000,"description":"Maximum diff characters returned when diff is true"}
                },
                "required":["label"]
            }),
        ),
        tool(
            "hyperlattice_worker_wait",
            "Wait for background workers to reach a terminal state.",
            json!({
                "type":"object",
                "properties":{
                    "run":{"type":"string"},
                    "labels":{"type":"array","items":{"type":"string"},"description":"Worker labels; omit to wait for every worker in the run"},
                    "any":{"type":"boolean","default":false},
                    "timeout":{"type":"string","description":"Duration such as 10s, 5m, or 1h","default":"10m"}
                }
            }),
        ),
        tool(
            "hyperlattice_worker_cancel",
            "Cancel a background worker.",
            json!({
                "type":"object",
                "properties":{
                    "run":{"type":"string"},
                    "label":{"type":"string"}
                },
                "required":["label"]
            }),
        ),
        tool(
            "hyperlattice_run_events",
            "Read orchestration control-plane events for a run.",
            json!({
                "type":"object",
                "properties":{
                    "run":{"type":"string"},
                    "tail":{"type":"integer","minimum":1,"maximum":2000}
                }
            }),
        ),
    ]
}

fn tool(name: &str, description: &str, schema: Value) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": schema,
    })
}

async fn call_tool(
    options: &McpServerOptions,
    name: &str,
    arguments: Value,
    pinned_wait_run: Option<OrchestrationRunId>,
) -> Value {
    match execute_tool(options, name, arguments, pinned_wait_run).await {
        Ok((text, structured)) => {
            let mut result = json!({
                "content":[{"type":"text","text":text}],
                "isError":false,
            });
            if let Some(structured) = structured {
                result["structuredContent"] = structured;
            }
            result
        }
        Err(error) => json!({
            "content":[{"type":"text","text":error.to_string()}],
            "isError":true,
        }),
    }
}

async fn execute_tool(
    options: &McpServerOptions,
    name: &str,
    arguments: Value,
    pinned_wait_run: Option<OrchestrationRunId>,
) -> Result<(String, Option<Value>)> {
    match name {
        "hyperlattice_session_list" => session_list(options, &arguments).await,
        "hyperlattice_session_read" => session_read(options, &arguments).await,
        "hyperlattice_run_create" => run_create(options, &arguments).await,
        "hyperlattice_worker_start" => worker_start(options, &arguments).await,
        "hyperlattice_worker_send" => worker_send(options, &arguments).await,
        "hyperlattice_worker_list" => worker_list(options, &arguments).await,
        "hyperlattice_worker_status" => worker_status(options, &arguments).await,
        "hyperlattice_worker_read" => worker_read(options, &arguments).await,
        "hyperlattice_worker_wait" => worker_wait(options, &arguments, pinned_wait_run).await,
        "hyperlattice_worker_cancel" => worker_cancel(options, &arguments).await,
        "hyperlattice_run_events" => run_events(options, &arguments).await,
        _ => bail!("unknown tool {name}"),
    }
}

fn string_arg<'a>(arguments: &'a Value, name: &str) -> Result<Option<&'a str>> {
    let Some(value) = arguments.get(name) else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    let Some(value) = value.as_str() else {
        bail!("argument {name} must be a string");
    };
    Ok(Some(value.trim()).filter(|value| !value.is_empty()))
}

fn required_string<'a>(arguments: &'a Value, name: &str) -> Result<&'a str> {
    string_arg(arguments, name)?.ok_or_else(|| eyre!("missing required string argument {name}"))
}

fn bool_arg(arguments: &Value, name: &str) -> bool {
    arguments
        .get(name)
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

fn option_arg(flag: &str, value: impl AsRef<str>) -> String {
    format!("{flag}={}", value.as_ref())
}

fn push_option(args: &mut Vec<String>, flag: &str, value: impl AsRef<str>) {
    args.push(option_arg(flag, value));
}

fn usize_arg(arguments: &Value, name: &str, default: usize) -> Result<usize> {
    match arguments.get(name) {
        None => Ok(default),
        Some(value) => value
            .as_u64()
            .and_then(|value| usize::try_from(value).ok())
            .filter(|value| *value > 0)
            .ok_or_else(|| eyre!("argument {name} must be a positive integer")),
    }
}

fn strings_arg(arguments: &Value, name: &str) -> Result<Vec<String>> {
    match arguments.get(name) {
        None => Ok(Vec::new()),
        Some(Value::Array(values)) => values
            .iter()
            .map(|value| {
                value
                    .as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| eyre!("argument {name} must contain only strings"))
            })
            .collect(),
        _ => bail!("argument {name} must be an array of strings"),
    }
}

fn cli_command(options: &McpServerOptions) -> Result<Command> {
    let executable = std::env::current_exe()?;
    let mut command = Command::new(executable);
    command.arg("--engine").arg(options.engine);
    if options.explicit_config_path {
        command.arg("--config-dir").arg(&options.paths.config);
    }
    if options.explicit_data_path {
        command.arg("--data-dir").arg(&options.paths.data);
    }
    command
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    if let Some(endpoint) = &options.engine_server {
        command.arg("--engine-server").arg(endpoint);
    }
    if let Some(token) = &options.engine_token {
        command.env("HYPERLATTICE_ENGINE_TOKEN", token);
    }
    Ok(command)
}

async fn run_cli(options: &McpServerOptions, args: &[String], limit: Duration) -> Result<String> {
    let mut command = cli_command(options)?;
    command.args(args);
    let output = match timeout(limit, command.output()).await {
        Ok(output) => output?,
        Err(_) => bail!("hyperlattice CLI timed out after {}s", limit.as_secs()),
    };
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    if output.status.success() {
        Ok(stdout)
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = stderr
            .lines()
            .find(|line| !line.trim().is_empty())
            .or_else(|| stdout.lines().next())
            .unwrap_or("hyperlattice command failed");
        bail!("{detail}")
    }
}

fn json_lines(stdout: &str) -> Result<Vec<Value>> {
    stdout
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).map_err(Into::into))
        .collect()
}

fn first_json(stdout: &str) -> Result<Value> {
    json_lines(stdout)?
        .into_iter()
        .next()
        .ok_or_else(|| eyre!("hyperlattice command produced no JSON output"))
}

fn json_text(value: &Value) -> Result<String> {
    serde_json::to_string_pretty(value).map_err(Into::into)
}

async fn session_list(
    options: &McpServerOptions,
    arguments: &Value,
) -> Result<(String, Option<Value>)> {
    let mut args = vec!["sessions".into(), "--json".into()];
    if bool_arg(arguments, "includeArchived") {
        args.push("--archived".into());
    }
    if let Some(query) = string_arg(arguments, "query")? {
        push_option(&mut args, "--search", query);
    }
    for (flag, name) in [("--account", "account"), ("--project", "project")] {
        if let Some(value) = string_arg(arguments, name)? {
            push_option(&mut args, flag, value);
        }
    }
    let limit = usize_arg(arguments, "limit", 50)?.min(500);
    push_option(&mut args, "--limit", limit.to_string());
    let stdout = run_cli(options, &args, CLI_TIMEOUT).await?;
    let sessions = json_lines(&stdout)?;
    let count = sessions.len();
    let result = json!({"sessions":sessions,"count":count});
    Ok((json_text(&result)?, Some(result)))
}

async fn resolve_session_reference(options: &McpServerOptions, session: &str) -> Result<String> {
    if session == "@last" || session.parse::<hl_core::SessionId>().is_ok() {
        return Ok(session.to_owned());
    }
    let args = vec![
        "sessions".to_owned(),
        "--json".to_owned(),
        "--archived".to_owned(),
    ];
    let stdout = run_cli(options, &args, CLI_TIMEOUT).await?;
    let matches = json_lines(&stdout)?
        .into_iter()
        .filter(|row| row.get("title").and_then(Value::as_str) == Some(session))
        .filter_map(|row| {
            row.get("session")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .collect::<Vec<_>>();
    match matches.as_slice() {
        [] => Ok(session.to_owned()),
        [session] => Ok(session.clone()),
        _ => bail!("session title is not unique: {session}"),
    }
}

async fn session_read(
    options: &McpServerOptions,
    arguments: &Value,
) -> Result<(String, Option<Value>)> {
    let session = required_string(arguments, "session")?;
    let format = string_arg(arguments, "format")?.unwrap_or("markdown");
    if !matches!(format, "markdown" | "jsonl") {
        bail!("format must be markdown or jsonl");
    }
    let max_chars =
        usize_arg(arguments, "maxChars", DEFAULT_READ_CHARS)?.clamp(1000, MAX_READ_CHARS);
    let session = resolve_session_reference(options, session).await?;
    let args = vec![
        "export".into(),
        option_arg("--format", format),
        "--".into(),
        session.clone(),
        "-".into(),
    ];
    let stdout = run_cli(options, &args, CLI_TIMEOUT).await?;
    let truncated = stdout.chars().count() > max_chars;
    let text: String = stdout.chars().take(max_chars).collect();
    let structured = json!({
        "session":session,
        "format":format,
        "truncated":truncated,
    });
    let text = if truncated {
        format!("{text}\n\n[truncated at {max_chars} characters]")
    } else {
        text
    };
    Ok((text, Some(structured)))
}

fn run_selector(arguments: &Value, args: &mut Vec<String>) -> Result<()> {
    if let Some(run) = string_arg(arguments, "run")? {
        push_option(args, "--run", run);
    }
    Ok(())
}

async fn run_create(
    options: &McpServerOptions,
    arguments: &Value,
) -> Result<(String, Option<Value>)> {
    let mut args = vec!["orchestrate".into(), "init".into(), "--json".into()];
    if let Some(name) = string_arg(arguments, "name")? {
        push_option(&mut args, "--name", name);
    }
    if let Some(goal) = string_arg(arguments, "goal")? {
        push_option(&mut args, "--goal", goal);
    }
    let stdout = run_cli(options, &args, CLI_TIMEOUT).await?;
    let run = first_json(&stdout)?;
    Ok((json_text(&run)?, Some(run)))
}

async fn worker_start(
    options: &McpServerOptions,
    arguments: &Value,
) -> Result<(String, Option<Value>)> {
    let label = required_string(arguments, "label")?;
    let mut args = vec!["orchestrate".into(), "spawn".into(), "--json".into()];
    run_selector(arguments, &mut args)?;
    if let Some(prompt) = string_arg(arguments, "prompt")? {
        push_option(&mut args, "--prompt", prompt);
    }
    for (flag, name) in [
        ("--provider", "provider"),
        ("--account", "account"),
        ("--model", "model"),
        ("--effort", "effort"),
        ("--branch", "branch"),
        ("--node", "node"),
    ] {
        if let Some(value) = string_arg(arguments, name)? {
            push_option(&mut args, flag, value);
        }
    }
    if let Some(cwd) = string_arg(arguments, "cwd")? {
        let path = PathBuf::from(cwd);
        if !path.is_dir() {
            bail!("worker cwd does not exist or is not a directory: {cwd}");
        }
        push_option(&mut args, "--cwd", cwd);
    }
    if bool_arg(arguments, "worktree") {
        args.push("--worktree".into());
    }
    for requirement in strings_arg(arguments, "requirements")? {
        push_option(&mut args, "--require", requirement);
    }
    args.extend(["--".into(), label.into()]);
    let stdout = run_cli(options, &args, CLI_TIMEOUT).await?;
    let worker = first_json(&stdout)?;
    Ok((json_text(&worker)?, Some(worker)))
}

async fn worker_send(
    options: &McpServerOptions,
    arguments: &Value,
) -> Result<(String, Option<Value>)> {
    let label = required_string(arguments, "label")?;
    let prompt = required_string(arguments, "prompt")?;
    let mut args = vec!["orchestrate".into(), "send".into()];
    run_selector(arguments, &mut args)?;
    args.extend(["--".into(), label.into(), prompt.into()]);
    let stdout = run_cli(options, &args, CLI_TIMEOUT).await?;
    if !stdout
        .lines()
        .any(|line| line.split('\t').next() == Some(label))
    {
        bail!("worker send did not confirm delivery for {label}");
    }
    let result = json!({"label":label,"sent":true});
    Ok((json_text(&result)?, Some(result)))
}

async fn worker_list(
    options: &McpServerOptions,
    arguments: &Value,
) -> Result<(String, Option<Value>)> {
    let mut args = vec!["orchestrate".into(), "ls".into(), "--json".into()];
    run_selector(arguments, &mut args)?;
    let stdout = run_cli(options, &args, CLI_TIMEOUT).await?;
    let workers = json_lines(&stdout)?;
    let count = workers.len();
    let result = json!({"workers":workers,"count":count});
    Ok((json_text(&result)?, Some(result)))
}

async fn worker_status(
    options: &McpServerOptions,
    arguments: &Value,
) -> Result<(String, Option<Value>)> {
    let label = required_string(arguments, "label")?;
    let mut args = vec!["orchestrate".into(), "status".into(), "--json".into()];
    run_selector(arguments, &mut args)?;
    args.extend(["--".into(), label.into()]);
    let stdout = run_cli(options, &args, CLI_TIMEOUT).await?;
    let worker = first_json(&stdout)?;
    Ok((json_text(&worker)?, Some(worker)))
}

async fn worker_read(
    options: &McpServerOptions,
    arguments: &Value,
) -> Result<(String, Option<Value>)> {
    let label = required_string(arguments, "label")?;
    let tail = usize_arg(arguments, "tail", 200)?.min(2000);
    let mut args = vec![
        "orchestrate".into(),
        "read".into(),
        option_arg("--tail", tail.to_string()),
        "--json".into(),
    ];
    run_selector(arguments, &mut args)?;
    if bool_arg(arguments, "diff") {
        args.push("--diff".into());
    }
    args.extend(["--".into(), label.into()]);
    let stdout = run_cli(options, &args, CLI_TIMEOUT).await?;
    if bool_arg(arguments, "diff") {
        let max_chars =
            usize_arg(arguments, "maxChars", DEFAULT_READ_CHARS)?.clamp(1000, MAX_READ_CHARS);
        let mut value = first_json(&stdout)?;
        let diff = value
            .get("diff")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let total_chars = diff.chars().count();
        if total_chars > max_chars {
            value["diff"] = Value::String(diff.chars().take(max_chars).collect());
            value["diffTruncated"] = Value::Bool(true);
            value["diffTotalChars"] = json!(total_chars);
        }
        return Ok((json_text(&value)?, Some(value)));
    }
    let rows = json_lines(&stdout)?;
    let count = rows.len();
    let result = json!({"label":label,"events":rows,"count":count});
    Ok((json_text(&result)?, Some(result)))
}

async fn worker_wait(
    options: &McpServerOptions,
    arguments: &Value,
    pinned_run: Option<OrchestrationRunId>,
) -> Result<(String, Option<Value>)> {
    let labels = strings_arg(arguments, "labels")?;
    let wait_limit = string_arg(arguments, "timeout")?.unwrap_or("10m");
    let wait_limit = parse_duration(wait_limit)?;
    let root = options.paths.data.join("orchestrator");
    let selector = string_arg(arguments, "run")?;
    let run = if let Some(selector) = selector {
        orchestrator::resolve_run(&root, Some(selector))?
    } else if let Some(pinned) = pinned_run {
        pinned
    } else {
        orchestrator::resolve_run(&root, None)?
    };
    let mut store = OrchestratorStore::open(&root, run)?;
    let workers = crate::orchestrate::wait_workers(
        &mut store,
        &labels,
        bool_arg(arguments, "any"),
        Some(wait_limit),
    )
    .await?;
    let count = workers.len();
    let result = json!({"workers":workers,"count":count});
    Ok((json_text(&result)?, Some(result)))
}

async fn worker_cancel(
    options: &McpServerOptions,
    arguments: &Value,
) -> Result<(String, Option<Value>)> {
    let label = required_string(arguments, "label")?;
    let mut args = vec!["orchestrate".into(), "cancel".into(), "--json".into()];
    run_selector(arguments, &mut args)?;
    args.extend(["--".into(), label.into()]);
    let stdout = run_cli(options, &args, CLI_TIMEOUT).await?;
    let worker = first_json(&stdout)?;
    Ok((json_text(&worker)?, Some(worker)))
}

async fn run_events(
    options: &McpServerOptions,
    arguments: &Value,
) -> Result<(String, Option<Value>)> {
    let mut args = vec!["orchestrate".into(), "events".into(), "--json".into()];
    run_selector(arguments, &mut args)?;
    if arguments.get("tail").is_some() {
        let tail = usize_arg(arguments, "tail", 1)?.min(2000);
        push_option(&mut args, "--tail", tail.to_string());
    }
    let stdout = run_cli(options, &args, CLI_TIMEOUT).await?;
    let events = json_lines(&stdout)?;
    let count = events.len();
    let result = json!({"events":events,"count":count});
    Ok((json_text(&result)?, Some(result)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_schemas_are_objects_with_unique_names() {
        let tools = tools();
        let mut names = std::collections::HashSet::new();
        for tool in tools {
            assert!(tool["description"].as_str().is_some());
            assert_eq!(tool["inputSchema"]["type"], "object");
            assert!(names.insert(tool["name"].as_str().unwrap().to_owned()));
        }
    }

    #[test]
    fn cli_commands_only_forward_explicit_paths() {
        let paths = Paths {
            config: PathBuf::from("/tmp/hyperlattice-config"),
            data: PathBuf::from("/tmp/hyperlattice-data"),
        };
        let options = McpServerOptions {
            paths: paths.clone(),
            engine: "fake",
            engine_server: None,
            engine_token: None,
            explicit_config_path: false,
            explicit_data_path: false,
        };
        let command = cli_command(&options).unwrap();
        let args = command
            .as_std()
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        assert!(!args.iter().any(|arg| arg == "--config-dir"), "{args:?}");
        assert!(!args.iter().any(|arg| arg == "--data-dir"), "{args:?}");

        let options = McpServerOptions {
            explicit_config_path: true,
            explicit_data_path: true,
            ..options
        };
        let command = cli_command(&options).unwrap();
        let args = command
            .as_std()
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        assert!(args.iter().any(|arg| arg == "--config-dir"), "{args:?}");
        assert!(args.iter().any(|arg| arg == "--data-dir"), "{args:?}");
    }
}
