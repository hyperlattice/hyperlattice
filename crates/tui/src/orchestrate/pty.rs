use super::OrchestrateContext;
use super::print::print_json_line;
use base64::Engine as _;
use eyre::{Result, bail, eyre};
use hl_engine::orchestrator::{
    ControlPlaneEvent, OrchestratorStore, WorkerDriver, WorkerRecord, WorkerStatus,
};
use hl_mux::client::MuxClient;
use hl_mux::model::{CaptureFormat, PaneInfo, PaneStatus};
use hl_mux::wire::{Request, Response, SpawnRequest};
use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;

#[cfg(not(windows))]
pub(crate) fn pty_shell_command(command: &str) -> Vec<String> {
    vec!["/bin/sh".into(), "-lc".into(), command.into()]
}

#[cfg(windows)]
pub(crate) fn pty_shell_command(command: &str) -> Vec<String> {
    vec!["cmd.exe".into(), "/C".into(), command.into()]
}

pub(super) fn loopback_tcp_endpoint(endpoint: &str) -> bool {
    let address = endpoint.strip_prefix("tcp://").unwrap_or(endpoint);
    let host = address
        .split(['/', '?'])
        .next()
        .unwrap_or_default()
        .rsplit_once(':')
        .map(|(host, _)| host)
        .unwrap_or(address)
        .trim_matches(['[', ']']);
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback() || ip.is_unspecified())
}

fn missing_mux_target(error: &eyre::Report) -> bool {
    let message = error.to_string();
    message.contains("pane not found") || message.contains("session not found")
}

pub(crate) fn validate_mux_endpoint(endpoint: &str) -> Result<()> {
    if !endpoint.starts_with("ssh://") && !loopback_tcp_endpoint(endpoint) {
        bail!("remote mux endpoints must use encrypted ssh:// transport");
    }
    Ok(())
}

pub(crate) async fn connect_mux(
    context: &OrchestrateContext,
    server: Option<&str>,
) -> Result<MuxClient> {
    if let Some(endpoint) = server {
        validate_mux_endpoint(endpoint)?;
        let token = std::env::var("HYPERLATTICE_MUX_TOKEN")
            .map_err(|_| eyre!("remote PTY workers need HYPERLATTICE_MUX_TOKEN"))?;
        return MuxClient::connect(endpoint, &token).await;
    }
    MuxClient::connect_root(&context.data.join("mux"), true).await
}

fn pty_target(worker: &WorkerRecord) -> Result<(Option<String>, String, String)> {
    let WorkerDriver::PtyMux {
        server,
        session,
        pane,
        ..
    } = &worker.driver
    else {
        bail!("worker is not a PTY worker");
    };
    let (Some(session), Some(pane)) = (session, pane) else {
        bail!("PTY worker has not been started");
    };
    Ok((
        server.as_ref().map(|server| server.to_string()),
        session.to_string(),
        pane.to_string(),
    ))
}

fn same_pty_attachment(left: &WorkerRecord, right: &WorkerRecord) -> bool {
    let WorkerDriver::PtyMux {
        server: left_server,
        pane: left_pane,
        ..
    } = &left.driver
    else {
        return false;
    };
    let WorkerDriver::PtyMux {
        server: right_server,
        pane: right_pane,
        ..
    } = &right.driver
    else {
        return false;
    };
    left_server == right_server && left_pane == right_pane
}

pub(super) fn record_missing_pty_worker(
    store: &mut OrchestratorStore,
    label: &str,
    current: &WorkerRecord,
) -> Result<WorkerRecord> {
    Ok(store
        .update_worker_guarded(
            label,
            |worker| same_pty_attachment(worker, current),
            |worker| {
                if hl_engine::orchestrator::cancellation_request_active(worker) {
                    worker.status = WorkerStatus::Cancelled;
                    worker.output.cancelled = true;
                    worker.error = Some("cancelled".into());
                } else {
                    worker.status = WorkerStatus::Failed;
                    worker.error = Some("pty pane is no longer present in the mux".into());
                }
            },
        )?
        .0)
}

pub(super) fn update_pty_worker_from_info(
    store: &mut OrchestratorStore,
    label: &str,
    current: &WorkerRecord,
    info: PaneInfo,
) -> Result<WorkerRecord> {
    let (status, error) = match info.status {
        PaneStatus::Running => (WorkerStatus::Running, None),
        PaneStatus::Exited(0) => (WorkerStatus::Done, None),
        PaneStatus::Exited(code) => (
            WorkerStatus::Failed,
            Some(format!("pty exited with status {code}")),
        ),
        PaneStatus::Closed => (WorkerStatus::Cancelled, Some("pty pane closed".into())),
    };
    let output_bytes = info.output_bytes;
    let mut delta = 0;
    let moved_session = info.session.to_string();
    let (worker, applied) = store.update_worker_guarded(
        label,
        |worker| same_pty_attachment(worker, current),
        |worker| {
            worker.status = status;
            worker.error = error.clone();
            delta = output_bytes.saturating_sub(worker.output.output_bytes);
            worker.output.output_bytes = output_bytes;
            if let WorkerDriver::PtyMux { session, .. } = &mut worker.driver {
                *session = Some(hl_core::SharedText::from(moved_session.clone()));
            }
            if let Some(cwd) = info.cwd.as_deref() {
                worker.cwd = PathBuf::from(cwd);
            }
        },
    )?;
    if applied && delta > 0 {
        store.append_event(ControlPlaneEvent::WorkerOutputDelta {
            worker: worker.id,
            bytes: delta,
        })?;
    }
    Ok(worker)
}

async fn refresh_pty_worker(
    context: &OrchestrateContext,
    store: &mut OrchestratorStore,
    label: &str,
    shared_client: Option<&MuxClient>,
) -> Result<WorkerRecord> {
    let current = store.worker(label)?;
    if current.status.terminal() {
        return Ok(current);
    }
    let (server, _, pane) = match pty_target(&current) {
        Ok(target) => target,
        Err(_) => return Ok(current),
    };
    let owned_client;
    let client = if let Some(client) = shared_client {
        client
    } else {
        match connect_mux(context, server.as_deref()).await {
            Ok(client) => {
                owned_client = client;
                &owned_client
            }
            Err(error) => {
                let message = format!("mux is unreachable: {error}");
                return Ok(store.update_worker(label, |worker| {
                    worker.error = Some(message.clone());
                })?);
            }
        }
    };
    let response = client
        .request(Request::InspectPane {
            target: pane,
            session: None,
        })
        .await;
    let info = match response {
        Ok(Response::Pane(info)) => info,
        Ok(_) => bail!("unexpected mux response"),
        Err(error) => {
            let message = format!("pty pane is unreachable: {error}");
            if missing_mux_target(&error) {
                return record_missing_pty_worker(store, label, &current);
            }
            return Ok(store.update_worker(label, |worker| {
                worker.error = Some(message.clone());
            })?);
        }
    };
    update_pty_worker_from_info(store, label, &current, info)
}

pub(crate) async fn refresh_worker_any(
    context: &OrchestrateContext,
    store: &mut OrchestratorStore,
    label: &str,
    shared_client: Option<&MuxClient>,
) -> Result<WorkerRecord> {
    if matches!(store.worker(label)?.driver, WorkerDriver::PtyMux { .. }) {
        refresh_pty_worker(context, store, label, shared_client).await
    } else {
        Ok(store.refresh_worker(label)?)
    }
}

pub(crate) async fn refresh_workers_any(
    context: &OrchestrateContext,
    store: &mut OrchestratorStore,
) -> Result<Vec<WorkerRecord>> {
    refresh_workers_selected(context, store, None, None).await
}

pub(crate) async fn refresh_workers_selected(
    context: &OrchestrateContext,
    store: &mut OrchestratorStore,
    labels: Option<&[String]>,
    external_client: Option<&MuxClient>,
) -> Result<Vec<WorkerRecord>> {
    let mut records = store.workers()?;
    if let Some(labels) = labels {
        records.retain(|worker| {
            labels
                .iter()
                .any(|label| label.as_str() == &*worker.label.0)
        });
    }
    let mut servers = BTreeSet::new();
    for worker in &records {
        if let WorkerDriver::PtyMux {
            server,
            pane: Some(_),
            ..
        } = &worker.driver
            && !worker.status.terminal()
        {
            servers.insert(server.as_ref().map(|server| server.to_string()));
        }
    }
    let mut local_client = None;
    let mut pane_sets = HashMap::new();
    for server in servers {
        let owned_client;
        let client = if server.is_none() {
            if let Some(client) = external_client {
                client
            } else {
                match connect_mux(context, None).await {
                    Ok(client) => {
                        local_client = Some(client);
                        local_client.as_ref().unwrap()
                    }
                    Err(_) => continue,
                }
            }
        } else {
            match connect_mux(context, server.as_deref()).await {
                Ok(client) => {
                    owned_client = client;
                    &owned_client
                }
                Err(_) => continue,
            }
        };
        if let Ok(Response::Panes(panes)) =
            client.request(Request::ListPanes { session: None }).await
        {
            pane_sets.insert(
                server,
                panes
                    .into_iter()
                    .map(|pane| (pane.id.to_string(), pane))
                    .collect::<HashMap<_, _>>(),
            );
        }
    }
    let shared_client = external_client.or(local_client.as_ref());
    let mut workers = Vec::with_capacity(records.len());
    for current in records {
        let label = current.label.0.clone();
        if let WorkerDriver::PtyMux {
            server,
            pane: Some(pane),
            ..
        } = &current.driver
            && !current.status.terminal()
        {
            let server_key = server.as_ref().map(|server| server.to_string());
            if let Some(panes) = pane_sets.get(&server_key) {
                if let Some(info) = panes.get(pane.as_ref()) {
                    workers.push(update_pty_worker_from_info(
                        store,
                        &label,
                        &current,
                        info.clone(),
                    )?);
                } else {
                    workers.push(record_missing_pty_worker(store, &label, &current)?);
                }
                continue;
            }
        }
        let shared = matches!(&current.driver, WorkerDriver::PtyMux { server: None, .. })
            .then_some(shared_client)
            .flatten();
        workers.push(refresh_worker_any(context, store, &label, shared).await?);
    }
    workers.sort_by(|left, right| left.label.cmp(&right.label));
    Ok(workers)
}

pub(crate) async fn spawn_pty(
    context: &OrchestrateContext,
    store: &mut OrchestratorStore,
    label: &str,
    prompt: Option<&str>,
) -> Result<WorkerRecord> {
    let worker = store.worker(label)?;
    let WorkerDriver::PtyMux {
        server, command, ..
    } = &worker.driver
    else {
        bail!("worker is not a PTY worker");
    };
    if command.is_empty() {
        bail!("PTY worker command cannot be empty");
    }
    let client = connect_mux(context, server.as_deref()).await?;
    let response = client
        .request(Request::NewSession {
            label: Some(format!("orchestrate:{label}")),
            window_label: Some(label.into()),
            spawn: SpawnRequest {
                argv: command.iter().map(ToString::to_string).collect(),
                cwd: Some(worker.cwd.display().to_string()),
                keep_open: true,
                shell: None,
                shell_none: true,
                interactive: false,
                env: vec![
                    format!("HYPERLATTICE_RUN_ID={}", store.run().id),
                    format!("HYPERLATTICE_WORKER_ID={}", worker.id),
                ],
                label: Some(label.into()),
                scrollback: None,
            },
        })
        .await?;
    let Response::CreatedSession(created) = response else {
        bail!("unexpected mux response");
    };
    let Some(pane_id) = created.pane_ids.first() else {
        bail!("mux session did not create a pane");
    };
    let session = hl_core::SharedText::from(created.session_id.to_string());
    let pane = hl_core::SharedText::from(pane_id.to_string());
    let server = server.clone();
    let command = command.clone();
    let mut worker = store.update_worker_even_terminal(label, |worker| {
        worker.driver = WorkerDriver::PtyMux {
            server: server.clone(),
            session: Some(session.clone()),
            pane: Some(pane.clone()),
            command: command.clone(),
        };
        if !worker.status.terminal() {
            worker.status = WorkerStatus::Running;
            worker.error = None;
        }
    })?;
    if worker.status.terminal() {
        let _ = client
            .request(Request::ClosePanes {
                targets: vec![pane.to_string()],
                session: Some(session.to_string()),
            })
            .await;
        return Ok(worker);
    }
    if let Some(prompt) = prompt.filter(|prompt| !prompt.trim().is_empty()) {
        send_mux_input(&client, &worker, prompt).await?;
        worker = store.worker(label)?;
    }
    Ok(worker)
}

async fn send_mux_input(client: &MuxClient, worker: &WorkerRecord, prompt: &str) -> Result<()> {
    let (_, session, pane) = pty_target(worker)?;
    let mut input = prompt.strip_suffix('\n').unwrap_or(prompt).to_owned();
    if !input.ends_with('\r') {
        input.push('\r');
    }
    client
        .request(Request::Input {
            pane,
            session: Some(session),
            data_base64: base64::engine::general_purpose::STANDARD.encode(input),
        })
        .await?;
    Ok(())
}

pub(crate) async fn send_pty(
    context: &OrchestrateContext,
    store: &mut OrchestratorStore,
    label: &str,
    prompt: &str,
    shared_client: Option<&MuxClient>,
) -> Result<WorkerRecord> {
    if prompt.trim().is_empty() {
        bail!("prompt cannot be empty");
    }
    let worker = refresh_pty_worker(context, store, label, shared_client).await?;
    if worker.status.terminal() {
        bail!("worker {label:?} is already {}", worker.status);
    }
    let (server, _, _) = pty_target(&worker)?;
    let owned_client;
    let client = if let Some(client) = shared_client.filter(|_| server.is_none()) {
        client
    } else {
        owned_client = connect_mux(context, server.as_deref()).await?;
        &owned_client
    };
    send_mux_input(client, &worker, prompt).await?;
    Ok(store.worker(label)?)
}

pub(crate) async fn cancel_pty_worker(
    context: &OrchestrateContext,
    store: &mut OrchestratorStore,
    label: &str,
    shared_client: Option<&MuxClient>,
) -> Result<WorkerRecord> {
    let worker = store.request_worker_cancellation(label)?;
    if worker.status.terminal() {
        return Ok(worker);
    }
    if !matches!(worker.driver, WorkerDriver::PtyMux { .. }) {
        bail!("worker {label:?} is not a PTY worker");
    }
    match close_pty(context, &worker, shared_client).await {
        Ok(()) => Ok(store.cancel_worker(label)?),
        Err(error) if missing_mux_target(&error) => Ok(store.cancel_worker(label)?),
        Err(error) => {
            let _ = store.clear_worker_cancellation(label);
            Err(error)
        }
    }
}

pub(crate) async fn close_pty(
    context: &OrchestrateContext,
    worker: &WorkerRecord,
    shared_client: Option<&MuxClient>,
) -> Result<()> {
    let Ok((server, _, pane)) = pty_target(worker) else {
        return Ok(());
    };
    let owned_client;
    let client = if let Some(client) = shared_client.filter(|_| server.is_none()) {
        client
    } else {
        owned_client = connect_mux(context, server.as_deref()).await?;
        &owned_client
    };
    client
        .request(Request::ClosePanes {
            targets: vec![pane],
            session: None,
        })
        .await?;
    Ok(())
}

pub(crate) async fn capture_pty_text(
    context: &OrchestrateContext,
    worker: &WorkerRecord,
    tail: usize,
    shared_client: Option<&MuxClient>,
) -> Result<String> {
    let (server, session, pane) = pty_target(worker)?;
    let owned_client;
    let client = if let Some(client) = shared_client.filter(|_| server.is_none()) {
        client
    } else {
        owned_client = connect_mux(context, server.as_deref()).await?;
        &owned_client
    };
    let Response::Capture(capture) = client
        .request(Request::Capture {
            pane: Some(pane),
            session: Some(session),
            window: None,
            format: CaptureFormat::Text,
            trim: false,
            unwrap: false,
            tail_lines: Some(tail),
        })
        .await?
    else {
        bail!("unexpected mux response");
    };
    let bytes = base64::engine::general_purpose::STANDARD.decode(capture.bytes_base64)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

pub(super) async fn print_pty_output(
    context: &OrchestrateContext,
    worker: &WorkerRecord,
    tail: usize,
    json: bool,
) -> Result<()> {
    let text = capture_pty_text(context, worker, tail, None).await?;
    if json {
        return print_json_line(&serde_json::json!({
            "type": "pty_capture",
            "worker": worker.id,
            "label": worker.label,
            "status": worker.status,
            "text": text,
        }));
    }
    let lines = text.lines().collect::<Vec<_>>();
    for line in lines.iter().skip(lines.len().saturating_sub(tail)) {
        println!("{line}");
    }
    Ok(())
}
