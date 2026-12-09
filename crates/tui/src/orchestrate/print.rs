use super::pty::{print_pty_output, refresh_worker_any, refresh_workers_any};
use super::{OrchestrateContext, RunSelector, open_store};
use eyre::{Result, bail};
use hl_engine::orchestrator::{self, ControlPlaneEvent, EventEnvelope, WorkerDriver, WorkerRecord};
use std::io::Write as _;

pub(super) fn print_json_line<T: serde::Serialize>(value: &T) -> Result<()> {
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    serde_json::to_writer(&mut out, value)?;
    out.write_all(b"\n")?;
    Ok(())
}

pub(super) fn print_workers(workers: &[WorkerRecord], json: bool) -> Result<()> {
    if json {
        for worker in workers {
            print_json_line(worker)?;
        }
        return Ok(());
    }
    for worker in workers {
        let session = worker
            .session_id()
            .map(|session| session.to_string())
            .or_else(|| match &worker.driver {
                WorkerDriver::PtyMux { session, .. } => {
                    session.as_ref().map(|session| session.to_string())
                }
                _ => None,
            })
            .unwrap_or_else(|| "-".into());
        println!(
            "{}\t{}\t{}\t{}\t{}",
            worker.label,
            worker.status,
            worker.driver.kind(),
            session,
            worker.branch.as_deref().unwrap_or("-")
        );
        if let Some(error) = &worker.error {
            println!("error\t{error}");
        }
    }
    Ok(())
}

fn print_event(envelope: &EventEnvelope) {
    let description = match &envelope.event {
        ControlPlaneEvent::WorkerSpawned { worker, label } => {
            format!("worker_spawned {label} {worker}")
        }
        ControlPlaneEvent::WorkerStatusChanged { worker, from, to } => {
            format!("worker_status_changed {worker} {from}->{to}")
        }
        ControlPlaneEvent::WorkerOutputDelta { worker, bytes } => {
            format!("worker_output_delta {worker} {bytes} bytes")
        }
        ControlPlaneEvent::WorkerCompleted {
            worker,
            success,
            error,
        } => format!(
            "worker_completed {worker} success={success}{}",
            error
                .as_deref()
                .map(|error| format!(" error={error}"))
                .unwrap_or_default()
        ),
        ControlPlaneEvent::ContextUpdated { key } => format!("context_updated {key}"),
    };
    println!(
        "{}\t{}\t{}",
        envelope.sequence,
        envelope.at.to_rfc3339(),
        description
    );
}

pub(crate) struct StructuredRead {
    pub rows: Vec<String>,
    pub text: String,
    pub errors: Vec<String>,
}

pub(crate) fn read_structured_output(worker: &WorkerRecord, tail: usize) -> Result<StructuredRead> {
    let mut result = StructuredRead {
        rows: Vec::new(),
        text: String::new(),
        errors: Vec::new(),
    };
    let Some(process) = &worker.process else {
        return Ok(result);
    };
    result.rows = orchestrator::read_tail(&process.stdout, tail)?;
    let mut final_response = None;
    for row in &result.rows {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(row) else {
            continue;
        };
        match value.get("type").and_then(|kind| kind.as_str()) {
            Some("agent") => {
                if let Some(delta) = value
                    .get("event")
                    .and_then(|event| event.get("TextDelta"))
                    .and_then(|delta| delta.as_str())
                {
                    result.text.push_str(delta);
                }
                if let Some(error) = value
                    .get("event")
                    .and_then(|event| event.get("Error"))
                    .and_then(|error| error.get("message"))
                    .and_then(|message| message.as_str())
                {
                    result.errors.push(error.to_owned());
                }
            }
            Some("result") => {
                final_response = value
                    .get("response")
                    .and_then(|response| response.as_str())
                    .map(str::to_owned);
                if let Some(error) = value.get("error").and_then(|error| error.as_str()) {
                    result.errors.push(error.to_owned());
                }
            }
            _ => {}
        }
    }
    if result.text.is_empty()
        && let Some(response) = final_response
    {
        result.text = response;
    }
    Ok(result)
}

fn print_worker_output(worker: &WorkerRecord, tail: usize, json: bool) -> Result<()> {
    let output = read_structured_output(worker, tail)?;
    if json {
        for row in output.rows {
            println!("{row}");
        }
        return Ok(());
    }
    print!("{}", output.text);
    if !output.text.ends_with('\n') && !output.text.is_empty() {
        println!();
    }
    for error in output.errors {
        eprintln!("{error}");
    }
    Ok(())
}
pub(crate) fn worker_diff_text(worker: &WorkerRecord) -> Result<String> {
    let output = std::process::Command::new("git")
        .args(["diff", "--"])
        .current_dir(&worker.cwd)
        .output()?;
    if !output.status.success() {
        bail!(
            "git diff failed in {}: {}",
            worker.cwd.display(),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn print_diff(worker: &WorkerRecord) -> Result<()> {
    print!("{}", worker_diff_text(worker)?);
    Ok(())
}

pub(super) async fn list_workers(
    context: &OrchestrateContext,
    selector: RunSelector,
    json: bool,
) -> Result<()> {
    let mut store = open_store(context, selector.run.as_deref())?;
    let workers = refresh_workers_any(context, &mut store).await?;
    print_workers(&workers, json)?;
    Ok(())
}

pub(super) async fn show_status(
    context: &OrchestrateContext,
    label: String,
    selector: RunSelector,
    json: bool,
) -> Result<()> {
    let mut store = open_store(context, selector.run.as_deref())?;
    let worker = refresh_worker_any(context, &mut store, &label, None).await?;
    print_workers(std::slice::from_ref(&worker), json)?;
    Ok(())
}

pub(super) async fn read_worker(
    context: &OrchestrateContext,
    label: String,
    tail: usize,
    diff: bool,
    json: bool,
    selector: RunSelector,
) -> Result<()> {
    let mut store = open_store(context, selector.run.as_deref())?;
    let worker = refresh_worker_any(context, &mut store, &label, None).await?;
    if diff {
        if json {
            print_json_line(&serde_json::json!({
                "worker": worker,
                "diff": worker_diff_text(&worker)?,
            }))?;
        } else {
            print_diff(&worker)?;
        }
    } else if matches!(worker.driver, WorkerDriver::PtyMux { .. }) {
        print_pty_output(context, &worker, tail, json).await?;
    } else {
        print_worker_output(&worker, tail, json)?;
    }
    Ok(())
}

pub(super) fn show_events(
    context: &OrchestrateContext,
    selector: RunSelector,
    json: bool,
    tail: Option<usize>,
) -> Result<()> {
    let store = open_store(context, selector.run.as_deref())?;
    let events = if let Some(tail) = tail {
        store.events_tail(tail)?
    } else {
        store.events()?
    };
    if json {
        for event in events {
            print_json_line(&event)?;
        }
    } else {
        for event in events {
            print_event(&event);
        }
    }
    Ok(())
}
