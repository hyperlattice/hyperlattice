use super::print::{print_json_line, print_workers};
use super::pty::{connect_mux, refresh_workers_selected};
use super::{OrchestrateContext, RunSelector, open_store};
use eyre::{Result, bail, eyre};
use hl_engine::orchestrator::{OrchestratorStore, WorkerDriver, WorkerRecord};
use hl_mux::wire::{Request, Response};
use std::time::Duration;
use tokio::time::{Instant, sleep};

pub(super) async fn wait_command(
    context: &OrchestrateContext,
    labels: Vec<String>,
    any: bool,
    timeout: Option<String>,
    json: bool,
    selector: RunSelector,
) -> Result<()> {
    let mut store = open_store(context, selector.run.as_deref())?;
    let timeout = timeout.as_deref().map(parse_duration).transpose()?;
    let workers = wait_workers(context, &mut store, &labels, any, timeout).await?;
    if json {
        for worker in &workers {
            print_json_line(worker)?;
        }
    } else {
        print_workers(&workers, false)?;
    }
    Ok(())
}

pub(crate) async fn wait_workers(
    context: &OrchestrateContext,
    store: &mut OrchestratorStore,
    labels: &[String],
    any: bool,
    timeout: Option<Duration>,
) -> Result<Vec<WorkerRecord>> {
    let labels = if labels.is_empty() {
        store
            .workers()?
            .into_iter()
            .map(|worker| worker.label.to_string())
            .collect()
    } else {
        labels.to_vec()
    };
    if labels.is_empty() {
        bail!("no workers to wait for");
    }
    for label in &labels {
        store.worker(label)?;
    }
    let shared_client = if labels.iter().any(|label| {
        store
            .worker(label)
            .is_ok_and(|worker| matches!(&worker.driver, WorkerDriver::PtyMux { server: None, .. }))
    }) {
        connect_mux(context, None).await.ok()
    } else {
        None
    };
    let mut pane_events = if labels.iter().all(|label| {
        store
            .worker(label)
            .is_ok_and(|worker| matches!(&worker.driver, WorkerDriver::PtyMux { server: None, .. }))
    }) {
        if let Some(client) = &shared_client {
            let events = client.events();
            match client
                .request(Request::SubscribeEvents {
                    session: None,
                    all: true,
                    kinds: vec![
                        "pane_exited".into(),
                        "pane_closed".into(),
                        "pane_moved".into(),
                    ],
                })
                .await
            {
                Ok(Response::EventsSubscribed) => Some(events),
                _ => None,
            }
        } else {
            None
        }
    } else {
        None
    };
    let started = Instant::now();
    loop {
        let workers =
            refresh_workers_selected(context, store, Some(&labels), shared_client.as_ref()).await?;
        let done = if any {
            workers.iter().any(|worker| worker.status.terminal())
        } else {
            workers.iter().all(|worker| worker.status.terminal())
        };
        if done {
            return Ok(workers);
        }
        if let Some(timeout) = timeout
            && started.elapsed() >= timeout
        {
            bail!("orchestrate wait timed out");
        }
        if let Some(events) = &mut pane_events {
            let wait = Duration::from_secs(1);
            let received = if let Some(timeout) = timeout {
                let remaining = timeout.saturating_sub(started.elapsed()).min(wait);
                tokio::time::timeout(remaining, events.recv()).await.ok()
            } else {
                tokio::time::timeout(wait, events.recv()).await.ok()
            };
            match received {
                Some(Ok(_))
                | Some(Err(tokio::sync::broadcast::error::RecvError::Lagged(_)))
                | None => {}
                Some(Err(tokio::sync::broadcast::error::RecvError::Closed)) => {
                    pane_events = None;
                }
            }
            continue;
        }
        sleep(Duration::from_millis(100)).await;
    }
}

pub(crate) fn parse_duration(value: &str) -> Result<Duration> {
    let split = value
        .find(|character: char| character.is_ascii_alphabetic())
        .unwrap_or(value.len());
    let amount: u64 = value[..split]
        .parse()
        .map_err(|_| eyre!("invalid duration {value:?}"))?;
    let seconds = match &value[split..] {
        "" | "s" => amount,
        "ms" => return Ok(Duration::from_millis(amount)),
        "m" => amount
            .checked_mul(60)
            .ok_or_else(|| eyre!("duration overflow"))?,
        "h" => amount
            .checked_mul(60 * 60)
            .ok_or_else(|| eyre!("duration overflow"))?,
        unit => bail!("unsupported duration unit {unit:?}"),
    };
    Ok(Duration::from_secs(seconds))
}
