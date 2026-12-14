use super::print::print_json_line;
use super::{OrchestrateContext, RunSelector, open_store};
use eyre::{Result, bail};
use hl_core::SharedText;
use hl_engine::orchestrator::{WorkerDriver, WorkerProvider};

pub(super) struct ConfigureChanges {
    pub provider: Option<String>,
    pub account: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
}

pub(super) fn configure_worker(
    context: &OrchestrateContext,
    label: String,
    changes: ConfigureChanges,
    selector: RunSelector,
    json: bool,
) -> Result<()> {
    let ConfigureChanges {
        provider,
        account,
        model,
        effort,
    } = changes;
    if provider.is_none() && account.is_none() && model.is_none() && effort.is_none() {
        bail!("configure needs --provider, --account, --model, or --effort");
    }
    let provider = required_value("--provider", provider)?
        .map(|value| {
            value
                .to_ascii_lowercase()
                .parse::<WorkerProvider>()
                .map_err(|_| eyre::eyre!("unsupported structured provider {value:?}"))
        })
        .transpose()?;
    let account = required_value("--account", account)?;
    let model = required_value("--model", model)?;
    let effort = required_value("--effort", effort)?;
    let mut store = open_store(context, selector.run.as_deref())?;
    let worker = store.update_worker(&label, |worker| {
        let WorkerDriver::Structured {
            provider: current_provider,
            account: current_account,
            provider_wide_account: current_provider_wide,
            model: current_model,
            effort: current_effort,
            ..
        } = &mut worker.driver
        else {
            return Err(orchestrator_error(
                "orchestrate configure currently supports structured workers only",
            ));
        };
        if provider.is_some() || account.is_some() {
            let next_provider = provider.unwrap_or(*current_provider);
            let provider_changed = next_provider != *current_provider;
            if account.is_some() || provider_changed {
                let rebuilt = super::spawn::build_structured_driver(
                    context,
                    next_provider.slug(),
                    account.as_deref(),
                    None,
                    None,
                )
                .map_err(|error| orchestrator_error(&error.to_string()))?;
                let WorkerDriver::Structured {
                    provider: rebuilt_provider,
                    account: rebuilt_account,
                    provider_wide_account: rebuilt_provider_wide,
                    ..
                } = rebuilt
                else {
                    return Err(orchestrator_error("structured driver rebuild failed"));
                };
                *current_provider = rebuilt_provider;
                *current_account = rebuilt_account;
                *current_provider_wide = rebuilt_provider_wide;
            }
        }
        if let Some(model) = model.clone() {
            *current_model = Some(SharedText::from(model));
        }
        if let Some(effort) = effort.clone() {
            *current_effort = Some(SharedText::from(effort));
        }
        Ok(())
    })?;
    if json {
        print_json_line(&worker)?;
    } else {
        super::print::print_workers(std::slice::from_ref(&worker), false)?;
    }
    Ok(())
}

fn required_value(name: &str, value: Option<String>) -> Result<Option<String>> {
    match value {
        Some(value) if value.trim().is_empty() => bail!("{name} cannot be empty"),
        Some(value) => Ok(Some(value.trim().to_owned())),
        None => Ok(None),
    }
}

fn orchestrator_error(message: &str) -> hl_engine::orchestrator::OrchestratorError {
    hl_engine::orchestrator::OrchestratorError::Invalid(message.into())
}
