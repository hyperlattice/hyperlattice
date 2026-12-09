use super::print::print_json_line;
use super::pty::{pty_shell_command, send_pty, spawn_pty, validate_mux_endpoint};
use super::{DriverKind, OrchestrateContext, RunSelector, SpawnOptions, open_store};
use eyre::{Result, bail, eyre};
use hl_engine::accounts::Profiles;
use hl_engine::orchestrator::{
    self, AccountId, OrchestratorStore, WorkerDriver, WorkerLabel, WorkerProvider, WorkerRecord,
    structured_driver,
};
use std::collections::BTreeMap;

pub(crate) fn build_structured_driver(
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
    let account = selector
        .as_deref()
        .map(|selector| resolve_structured_account(context, provider, selector))
        .transpose()?;
    Ok(structured_driver(provider, account, model, effort))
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

pub(crate) fn spawn_structured(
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
            model,
            effort,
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
            .map(|account| account.to_string())
            .or_else(|| {
                (*provider != WorkerProvider::Hyperlattice).then(|| provider.slug().to_owned())
            });
        if let Some(account) = account_selection {
            args.push("--account".into());
            args.push(account);
        }
        if let Some(model) = model {
            args.push("--model".into());
            args.push(model.to_string());
        }
        if let Some(effort) = effort {
            args.push("--effort".into());
            args.push(effort.to_string());
        }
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

pub(crate) fn remove_created_worktree(
    repo: &std::path::Path,
    path: &std::path::Path,
    branch: &str,
) {
    let _ = std::process::Command::new("git")
        .current_dir(repo)
        .args(["worktree", "remove", "--force"])
        .arg(path)
        .output();
    let _ = std::process::Command::new("git")
        .current_dir(repo)
        .args(["branch", "-D", branch])
        .output();
}

pub(super) async fn spawn_worker(
    context: &OrchestrateContext,
    label: String,
    options: Box<SpawnOptions>,
) -> Result<()> {
    let SpawnOptions {
        driver,
        provider,
        account,
        model,
        effort,
        cmd,
        server,
        worktree,
        branch,
        owns,
        prompt,
        cwd,
        selector,
        json,
    } = *options;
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
            let Some(cmd) = cmd.as_deref().map(str::trim).filter(|cmd| !cmd.is_empty()) else {
                bail!("--driver pty requires --cmd");
            };
            WorkerDriver::PtyMux {
                server: server.map(hl_core::SharedText::from),
                session: None,
                pane: None,
                command: pty_shell_command(cmd)
                    .into_iter()
                    .map(hl_core::SharedText::from)
                    .collect(),
            }
        }
        DriverKind::Cloud => bail!("cloud orchestrator workers are not implemented yet"),
    };
    if let WorkerDriver::PtyMux {
        server: Some(server),
        ..
    } = &driver
    {
        validate_mux_endpoint(server)?;
    }
    if branch.is_some() && !worktree {
        bail!("--branch requires --worktree");
    }
    orchestrator::validate_label(&label)?;
    if store.find_worker(&label)?.is_some() {
        bail!("worker label {label:?} already exists");
    }
    let mut cwd = cwd.unwrap_or(std::env::current_dir()?).canonicalize()?;
    let mut branch = branch;
    let created_worktree = if worktree {
        let fallback = format!(
            "hl-{}",
            &orchestrator::worker_id_for(store.run().id, &label).to_string()[..8]
        );
        let branch_name = branch
            .clone()
            .filter(|branch| !branch.trim().is_empty())
            .unwrap_or(fallback);
        let worktree_path = cwd.join(".worktrees").join(branch_name.replace('/', "-"));
        let mut created_worktree = None;
        if matches!(driver, WorkerDriver::PtyMux { .. }) {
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
        created_worktree
    } else {
        None
    };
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
                remove_created_worktree(&repo, &path, &branch);
            }
            return Err(error.into());
        }
    };
    let worker = match &worker.driver {
        WorkerDriver::Structured { .. } if prompt.is_some() => {
            spawn_structured(context, &mut store, &label, prompt.as_deref())?
        }
        WorkerDriver::PtyMux { .. } => {
            spawn_pty(context, &mut store, &label, prompt.as_deref()).await?
        }
        _ => worker,
    };
    if json {
        print_json_line(&worker)?;
    } else {
        println!("{}\t{}\t{}", worker.label, worker.id, worker.status);
    }
    Ok(())
}

pub(super) async fn send_worker(
    context: &OrchestrateContext,
    label: String,
    prompt: String,
    selector: RunSelector,
) -> Result<()> {
    let mut store = open_store(context, selector.run.as_deref())?;
    let driver = store.worker(&label)?.driver.clone();
    let worker = match driver {
        WorkerDriver::Structured { .. } => {
            spawn_structured(context, &mut store, &label, Some(&prompt))?
        }
        WorkerDriver::PtyMux { .. } => send_pty(context, &mut store, &label, &prompt, None).await?,
        WorkerDriver::Cloud { .. } => {
            bail!("cloud orchestrator workers are not implemented yet")
        }
    };
    println!("{}\t{}\t{}", worker.label, worker.id, worker.status);
    Ok(())
}
