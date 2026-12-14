use super::print::{print_json_line, print_workers};
use super::{OrchestrateContext, RunSelector, open_store};
use eyre::{Result, bail, eyre};
use hl_engine::orchestrator::{OrchestratorStore, WorkerRecord};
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
    let workers = wait_workers(&mut store, &labels, any, timeout).await?;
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
    let started = Instant::now();
    loop {
        let mut workers = Vec::with_capacity(labels.len());
        for label in &labels {
            workers.push(store.refresh_worker(label)?);
        }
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
