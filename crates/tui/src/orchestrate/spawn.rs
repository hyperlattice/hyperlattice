use super::print::print_json_line;
use super::{DriverKind, OrchestrateContext, RunSelector, open_store};
use crate::daemon;
use crate::paths::Paths;
use eyre::{Result, bail, eyre};
use hl_core::{PlacementConstraints, ProviderId, WorkerPlacement};
use hl_engine::accounts::Profiles;
use hl_engine::orchestrator::{
    self, AccountId, NewWorker, OrchestratorStore, WorkerDriver, WorkerLabel, WorkerProvider,
    WorkerRecord, structured_driver,
};
use std::collections::BTreeMap;
use std::path::PathBuf;

pub(super) fn build_structured_driver(
    context: &OrchestrateContext,
    provider: &str,
    account: Option<&str>,
    model: Option<String>,
    effort: Option<String>,
) -> Result<WorkerDriver> {
    let provider = provider
        .to_ascii_lowercase()
        .parse::<WorkerProvider>()
        .map_err(|_| eyre!("unsupported structured provider {provider:?}"))?;
    let selector = account
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .or_else(|| (provider != WorkerProvider::Hyperlattice).then(|| provider.slug().to_owned()));
    let provider_wide = selector
        .as_deref()
        .and_then(ProviderId::parse)
        .is_some_and(|parsed| Some(parsed) == provider.as_account_provider());
    let account = selector
        .as_deref()
        .map(|selector| resolve_structured_account(context, provider, selector))
        .transpose()?;
    let mut driver = structured_driver(provider, account, model, effort);
    if provider_wide
        && let WorkerDriver::Structured {
            provider_wide_account,
            ..
        } = &mut driver
    {
        *provider_wide_account = true;
    }
    Ok(driver)
}
pub(super) fn resolve_structured_account(
    context: &OrchestrateContext,
    provider: WorkerProvider,
    selector: &str,
) -> Result<AccountId> {
    if let Some(slot) = provider.parse_account_slot(selector) {
        return Ok(slot.id());
    }
    let profiles = Profiles::load(context.data.clone(), context.adopt);
    let expected_provider = provider.as_account_provider();
    if let Ok(account) = selector.parse::<AccountId>() {
        let Some(record) = profiles.get(account) else {
            bail!("no account matches {selector:?}");
        };
        if expected_provider.is_some_and(|expected| record.provider != expected) {
            bail!("account {selector:?} does not belong to provider {provider}");
        }
        return Ok(account);
    }
    let candidates = profiles
        .accounts()
        .iter()
        .filter(|record| expected_provider.is_none_or(|expected| record.provider == expected))
        .collect::<Vec<_>>();
    if let Some(record) = candidates
        .iter()
        .find(|record| record.slug.eq_ignore_ascii_case(selector))
    {
        return Ok(record.id);
    }
    for matches in [
        candidates
            .iter()
            .filter(|record| record.provider.slug().eq_ignore_ascii_case(selector))
            .copied()
            .collect::<Vec<_>>(),
        candidates
            .iter()
            .filter(|record| {
                format!("{} {}", record.provider.name(), record.label)
                    .eq_ignore_ascii_case(selector)
            })
            .copied()
            .collect::<Vec<_>>(),
        candidates
            .iter()
            .filter(|record| record.label.eq_ignore_ascii_case(selector))
            .copied()
            .collect::<Vec<_>>(),
    ] {
        if provider == WorkerProvider::Hyperlattice
            && matches!(selector.to_ascii_lowercase().as_str(), "main" | "alt")
            && matches.len() > 1
        {
            bail!(
                "account {selector:?} is ambiguous for provider hyperlattice; use a full account slug"
            );
        }
        if let Some(record) = matches.first() {
            return Ok(record.id);
        }
    }
    bail!("no account matches {selector:?}")
}
fn infer_worker_account_requirements(
    context: &OrchestrateContext,
    driver: &WorkerDriver,
    account: Option<&str>,
    node: Option<&str>,
    requirements: Vec<String>,
) -> Result<Vec<String>> {
    let automatic_placement = node
        .map(str::trim)
        .filter(|node| !node.is_empty())
        .is_some_and(|node| node == "auto")
        || (node.is_none() && !requirements.is_empty());
    if !automatic_placement {
        return Ok(requirements);
    }
    let Some(selector) = account
        .map(str::trim)
        .filter(|selector| !selector.is_empty())
    else {
        return Ok(requirements);
    };
    if ProviderId::parse(selector).is_some() {
        return Ok(requirements);
    }
    let WorkerDriver::Structured {
        account: Some(account),
        ..
    } = driver
    else {
        return Ok(requirements);
    };
    let profiles = Profiles::load(context.data.clone(), context.adopt);
    let Some(record) = profiles.get(*account) else {
        return Ok(requirements);
    };
    let mut placement = daemon::PlacementOptions {
        requirements,
        ..daemon::PlacementOptions::default()
    };
    daemon::infer_account_placement(
        context.data.clone(),
        context.adopt,
        &mut placement,
        Some(&record.slug),
    )?;
    Ok(placement.requirements)
}

fn structured_account_spawn_selector(context: &OrchestrateContext, account: AccountId) -> String {
    Profiles::load(context.data.clone(), context.adopt)
        .get(account)
        .map(|record| record.slug.clone())
        .unwrap_or_else(|| account.to_string())
}

fn structured_worker_account_selection(
    context: &OrchestrateContext,
    provider: WorkerProvider,
    account: AccountId,
    provider_wide: bool,
) -> String {
    if provider_wide {
        provider.slug().to_owned()
    } else {
        structured_account_spawn_selector(context, account)
    }
}

fn push_driver_override_args(
    args: &mut Vec<String>,
    model: Option<&str>,
    effort: Option<&str>,
    clear_model: bool,
    clear_effort: bool,
) {
    if let Some(model) = model {
        args.push("--model".into());
        args.push(model.to_string());
    } else if clear_model {
        args.push("--clear-model".into());
    }
    if let Some(effort) = effort {
        args.push("--effort".into());
        args.push(effort.to_string());
    } else if clear_effort {
        args.push("--clear-effort".into());
    }
}

fn spawn_structured(
    context: &OrchestrateContext,
    store: &mut OrchestratorStore,
    label: &str,
    prompt: Option<&str>,
) -> Result<WorkerRecord> {
    let worker = store.refresh_worker(label)?;
    if !matches!(worker.driver, WorkerDriver::Structured { .. }) {
        bail!("orchestrate send currently supports structured workers only");
    }
    let Some(prompt) = prompt else {
        return Ok(worker);
    };
    if prompt.trim().is_empty() {
        bail!("prompt cannot be empty");
    }
    let executable = std::env::current_exe()?;
    let run_id = store.run().id.to_string();
    let stdout = store
        .root()
        .join("outputs")
        .join(format!("{}.stdout.ndjson", worker.id));
    let stderr = store
        .root()
        .join("outputs")
        .join(format!("{}.stderr.log", worker.id));
    Ok(store.start_worker_turn(label, move |worker| {
        let WorkerDriver::Structured {
            provider,
            account,
            provider_wide_account,
            model,
            effort,
            clear_model,
            clear_effort,
            ..
        } = &worker.driver
        else {
            return Err(invalid_launch(
                "orchestrate send currently supports structured workers only",
            ));
        };
        let mut args = vec!["--engine".into(), context.engine.into()];
        if context.explicit_config {
            args.push("--config-dir".into());
            args.push(context.config.to_string_lossy().into_owned());
        }
        if context.explicit_data {
            args.push("--data-dir".into());
            args.push(context.data.to_string_lossy().into_owned());
        }
        if let Some(endpoint) = worker
            .placement
            .as_ref()
            .and_then(|placement| placement.endpoint.as_ref())
        {
            args.push("--engine-server".into());
            args.push(endpoint.to_string());
        }
        args.extend(["exec".into(), prompt.into(), "--json".into()]);
        if let Some(session) = worker.session_id() {
            args.push("--session".into());
            args.push(session.to_string());
        } else {
            if worker.worktree {
                args.push("--worktree".into());
            }
            if let Some(branch) = &worker.branch {
                args.push("--branch".into());
                args.push(branch.clone());
            }
        }
        let account_selection = account
            .as_ref()
            .map(|account| {
                structured_worker_account_selection(
                    context,
                    *provider,
                    *account,
                    *provider_wide_account,
                )
            })
            .or_else(|| {
                (*provider != WorkerProvider::Hyperlattice).then(|| provider.slug().to_owned())
            });
        if let Some(account) = account_selection {
            args.push("--account".into());
            args.push(account);
        }
        push_driver_override_args(
            &mut args,
            model.as_deref(),
            effort.as_deref(),
            *clear_model,
            *clear_effort,
        );
        let mut env = BTreeMap::new();
        env.insert("HYPERLATTICE_RUN_ID".into(), run_id.clone());
        env.insert("HYPERLATTICE_WORKER_ID".into(), worker.id.to_string());
        Ok(orchestrator::ProcessLaunch {
            program: executable.clone(),
            args,
            env,
            stdout: stdout.clone(),
            stderr: stderr.clone(),
        })
    })?)
}
fn invalid_launch(message: &str) -> orchestrator::OrchestratorError {
    orchestrator::OrchestratorError::Invalid(message.into())
}

fn infer_worker_provider_requirement(
    node: Option<&str>,
    requirements: &[String],
    provider: Option<&str>,
) -> Result<Vec<String>> {
    let mut requirements = requirements.to_vec();
    let Some(provider) = provider
        .map(str::trim)
        .filter(|provider| !provider.is_empty())
    else {
        return Ok(requirements);
    };
    let provider = provider.to_ascii_lowercase();
    if provider == "hyperlattice" {
        return Ok(requirements);
    }
    let automatic_placement = node
        .map(str::trim)
        .filter(|node| !node.is_empty())
        .is_some_and(|node| node == "auto")
        || !requirements.is_empty();
    if !automatic_placement {
        return Ok(requirements);
    }
    let mut parsed = PlacementConstraints::default();
    for requirement in &requirements {
        parsed
            .parse_requirement(requirement)
            .map_err(|error| eyre!("invalid placement constraint {requirement:?}: {error}"))?;
    }
    if let Some(existing) = parsed.provider {
        if !existing.eq_ignore_ascii_case(&provider) {
            bail!(
                "worker provider {provider:?} conflicts with placement constraint provider:{existing}"
            );
        }
    } else {
        requirements.push(format!("provider:{provider}"));
    }
    Ok(requirements)
}

async fn resolve_worker_placement(
    context: &OrchestrateContext,
    node: Option<&str>,
    requirements: &[String],
) -> Result<Option<WorkerPlacement>> {
    let node = node.map(str::trim).filter(|node| !node.is_empty());
    if node.is_none() && requirements.is_empty() {
        return Ok(None);
    }
    let paths = Paths {
        config: context.config.clone(),
        data: context.data.clone(),
    };
    if let Some(node) = node.filter(|node| *node != "auto") {
        if !requirements.is_empty() {
            bail!("placement constraints require --node auto");
        }
        if node.eq_ignore_ascii_case("local") {
            return Ok(Some(WorkerPlacement {
                node: "local".into(),
                automatic: false,
                endpoint: None,
                constraints: Vec::new(),
            }));
        }
        return Ok(Some(WorkerPlacement {
            node: node.into(),
            automatic: false,
            endpoint: Some(daemon::remote_node_endpoint(&paths, node).into()),
            constraints: Vec::new(),
        }));
    }
    if node.is_none() && requirements.is_empty() {
        return Ok(None);
    }
    let placement = daemon::PlacementOptions {
        requirements: requirements.to_vec(),
        ..daemon::PlacementOptions::default()
    };
    let choice =
        daemon::choose_node_endpoint_for_workload(&paths, context.adopt, &placement).await?;
    Ok(Some(WorkerPlacement {
        node: choice.name.into(),
        automatic: true,
        endpoint: Some(choice.endpoint.into()),
        constraints: requirements.iter().cloned().map(Into::into).collect(),
    }))
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn spawn_worker(
    context: &OrchestrateContext,
    label: String,
    driver: DriverKind,
    provider: Option<String>,
    account: Option<String>,
    model: Option<String>,
    effort: Option<String>,
    cmd: Option<String>,
    worktree: bool,
    branch: Option<String>,
    owns: Vec<String>,
    prompt: Option<String>,
    cwd: Option<PathBuf>,
    node: Option<String>,
    requirements: Vec<String>,
    selector: RunSelector,
    json: bool,
) -> Result<()> {
    let mut store = open_store(context, selector.run.as_deref())?;
    let driver = match driver {
        DriverKind::Structured => build_structured_driver(
            context,
            provider.as_deref().unwrap_or("hyperlattice"),
            account.as_deref(),
            model,
            effort,
        )?,
        DriverKind::Pty => {
            if cmd.as_deref().map(str::trim).unwrap_or_default().is_empty() {
                bail!("--driver pty requires --cmd");
            }
            bail!("pty orchestrator workers are not implemented yet")
        }
        DriverKind::Cloud => bail!("cloud orchestrator workers are not implemented yet"),
    };
    let cwd = cwd.unwrap_or(std::env::current_dir()?).canonicalize()?;
    let requirements = infer_worker_account_requirements(
        context,
        &driver,
        account.as_deref(),
        node.as_deref(),
        requirements,
    )?;
    let requirements =
        infer_worker_provider_requirement(node.as_deref(), &requirements, provider.as_deref())?;
    let placement = resolve_worker_placement(context, node.as_deref(), &requirements).await?;
    let worker = store.add_worker_with_placement(NewWorker {
        label: WorkerLabel::new(&label),
        driver,
        owns,
        cwd,
        worktree,
        branch,
        placement,
    })?;
    let worker = if prompt.is_some() {
        spawn_structured(context, &mut store, &label, prompt.as_deref())?
    } else {
        worker
    };
    if json {
        print_json_line(&worker)?;
    } else {
        println!("{}\t{}\t{}", worker.label, worker.id, worker.status);
    }
    Ok(())
}

pub(super) fn send_worker(
    context: &OrchestrateContext,
    label: String,
    prompt: String,
    selector: RunSelector,
) -> Result<()> {
    let mut store = open_store(context, selector.run.as_deref())?;
    let worker = spawn_structured(context, &mut store, &label, Some(&prompt))?;
    println!("{}\t{}\t{}", worker.label, worker.id, worker.status);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleared_driver_overrides_are_explicitly_reset_for_headless_runs() {
        let mut args = Vec::new();
        push_driver_override_args(&mut args, None, None, true, true);
        assert_eq!(args, ["--clear-model", "--clear-effort"]);

        let mut args = Vec::new();
        push_driver_override_args(&mut args, None, None, false, false);
        assert!(args.is_empty());

        let mut args = Vec::new();
        push_driver_override_args(&mut args, Some("model-a"), Some("high"), true, true);
        assert_eq!(args, ["--model", "model-a", "--effort", "high"]);
    }

    #[test]
    fn automatic_placement_infers_the_explicit_worker_provider() {
        let requirements = infer_worker_provider_requirement(
            Some("auto"),
            &["tag:linux".to_owned()],
            Some("codex"),
        )
        .unwrap();
        assert_eq!(requirements, vec!["tag:linux", "provider:codex"]);
    }

    #[test]
    fn placement_requirements_also_trigger_worker_provider_inference() {
        let requirements = infer_worker_provider_requirement(
            None,
            &["repo:hyperlattice".to_owned()],
            Some("claude"),
        )
        .unwrap();
        assert_eq!(requirements, vec!["repo:hyperlattice", "provider:claude"]);
    }

    #[test]
    fn local_and_hyperlattice_workers_do_not_infer_provider_requirements() {
        assert!(
            infer_worker_provider_requirement(None, &[], Some("codex"))
                .unwrap()
                .is_empty()
        );
        assert!(
            infer_worker_provider_requirement(Some("auto"), &[], Some("hyperlattice"))
                .unwrap()
                .is_empty()
        );
    }

    fn account_inference_context() -> (tempfile::TempDir, OrchestrateContext) {
        let temporary = tempfile::tempdir().unwrap();
        let context = OrchestrateContext {
            config: temporary.path().join("config"),
            data: temporary.path().join("data"),
            engine: "fake",
            explicit_config: true,
            explicit_data: true,
            adopt: false,
        };
        (temporary, context)
    }

    #[test]
    fn provider_wide_structured_workers_mark_default_accounts_provider_wide() {
        let (_temporary, context) = account_inference_context();
        for account in [None, Some("codex")] {
            let driver = build_structured_driver(&context, "codex", account, None, None).unwrap();
            let WorkerDriver::Structured {
                account,
                provider_wide_account,
                ..
            } = driver
            else {
                panic!("expected structured driver");
            };
            assert_eq!(account, Some(hl_core::AccountSlot::CodexMain.id()));
            assert!(provider_wide_account);
        }
    }

    #[test]
    fn provider_wide_worker_spawns_use_provider_account_selectors() {
        let (_temporary, context) = account_inference_context();
        assert_eq!(
            structured_worker_account_selection(
                &context,
                WorkerProvider::Codex,
                hl_core::AccountSlot::CodexMain.id(),
                true,
            ),
            "codex"
        );
        assert_eq!(
            structured_worker_account_selection(
                &context,
                WorkerProvider::Codex,
                hl_core::AccountSlot::CodexAlt.id(),
                false,
            ),
            "codex-alt"
        );
    }

    #[test]
    fn exact_structured_worker_accounts_remain_explicit() {
        let (_temporary, context) = account_inference_context();
        let driver =
            build_structured_driver(&context, "codex", Some("codex-alt"), None, None).unwrap();
        let WorkerDriver::Structured {
            account,
            provider_wide_account,
            ..
        } = driver
        else {
            panic!("expected structured driver");
        };
        assert_eq!(account, Some(hl_core::AccountSlot::CodexAlt.id()));
        assert!(!provider_wide_account);
    }

    #[test]
    fn structured_worker_spawns_use_canonical_account_slugs() {
        let (_temporary, context) = account_inference_context();
        assert_eq!(
            structured_account_spawn_selector(&context, hl_core::AccountSlot::CodexAlt.id()),
            "codex-alt"
        );
    }

    #[test]
    fn explicit_worker_accounts_infer_exact_account_placement() {
        let (_temporary, context) = account_inference_context();
        let driver = structured_driver(
            WorkerProvider::Codex,
            Some(hl_core::AccountSlot::CodexAlt.id()),
            None,
            None,
        );
        let requirements = infer_worker_account_requirements(
            &context,
            &driver,
            Some("Codex Alt"),
            Some("auto"),
            Vec::new(),
        )
        .unwrap();
        assert_eq!(requirements, vec!["provider:codex", "account:codex-alt"]);
    }

    #[test]
    fn pinned_workers_do_not_infer_account_placement() {
        let (_temporary, context) = account_inference_context();
        let driver = structured_driver(
            WorkerProvider::Codex,
            Some(hl_core::AccountSlot::CodexAlt.id()),
            None,
            None,
        );
        let requirements = infer_worker_account_requirements(
            &context,
            &driver,
            Some("codex-alt"),
            Some("builder"),
            Vec::new(),
        )
        .unwrap();
        assert!(requirements.is_empty());
    }

    #[test]
    fn provider_wide_worker_accounts_do_not_infer_exact_account_placement() {
        let (_temporary, context) = account_inference_context();
        let driver = structured_driver(
            WorkerProvider::Codex,
            Some(hl_core::AccountSlot::CodexMain.id()),
            None,
            None,
        );
        let requirements = infer_worker_account_requirements(
            &context,
            &driver,
            Some("codex"),
            Some("auto"),
            Vec::new(),
        )
        .unwrap();
        assert!(requirements.is_empty());
    }

    #[test]
    fn conflicting_worker_account_constraints_are_rejected() {
        let (_temporary, context) = account_inference_context();
        let driver = structured_driver(
            WorkerProvider::Codex,
            Some(hl_core::AccountSlot::CodexAlt.id()),
            None,
            None,
        );
        let error = infer_worker_account_requirements(
            &context,
            &driver,
            Some("codex-alt"),
            Some("auto"),
            vec!["account:codex-main".into()],
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("conflicting with placement account")
        );
    }

    #[test]
    fn conflicting_provider_constraints_are_rejected() {
        let error = infer_worker_provider_requirement(
            Some("auto"),
            &["provider:claude".to_owned()],
            Some("codex"),
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("conflicts with placement constraint")
        );
    }

    #[test]
    fn matching_provider_constraints_are_not_duplicated() {
        let requirements = infer_worker_provider_requirement(
            Some("auto"),
            &["provider:codex".to_owned()],
            Some("Codex"),
        )
        .unwrap();
        assert_eq!(requirements, vec!["provider:codex"]);
    }
}
