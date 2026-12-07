use super::pty::{connect_mux, refresh_worker_any};
use super::{OrchestrateContext, RunSelector, open_store};
use eyre::{Result, bail};
use hl_engine::accounts::Profiles;
use hl_engine::live::native_session;
use hl_engine::orchestrator::{WorkerDriver, WorkerProvider, WorkerRecord};
use std::sync::Arc;

pub(super) async fn attach_command(
    context: &OrchestrateContext,
    label: String,
    selector: RunSelector,
) -> Result<()> {
    let mut store = open_store(context, selector.run.as_deref())?;
    let worker = refresh_worker_any(context, &mut store, &label, None).await?;
    attach_worker(context, &worker).await?;
    Ok(())
}

fn reconcile_native_sessions(context: &OrchestrateContext) -> Result<()> {
    let config = context.config.to_string_lossy().into_owned();
    let data = context.data.to_string_lossy().into_owned();
    let mut args = vec!["--engine", context.engine];
    if context.explicit_config {
        args.extend(["--config-dir", &config]);
    }
    if context.explicit_data {
        args.extend(["--data-dir", &data]);
    }
    args.extend(["sessions", "--limit", "1"]);
    let status = std::process::Command::new(std::env::current_exe()?)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()?;
    if !status.success() {
        bail!("native session reconciliation exited with {status}");
    }
    Ok(())
}

async fn attach_worker(context: &OrchestrateContext, worker: &WorkerRecord) -> Result<()> {
    match &worker.driver {
        WorkerDriver::Structured {
            provider, account, ..
        } => {
            if *provider != WorkerProvider::Hyperlattice {
                let Some(native) = worker.native_session_id() else {
                    bail!("worker has no native provider session yet");
                };
                let profiles = Profiles::load(context.data.clone(), context.adopt);
                let record = if let Some(account) = account {
                    profiles.get(*account)
                } else {
                    profiles
                        .accounts()
                        .iter()
                        .find(|record| Some(record.provider) == provider.as_account_provider())
                };
                let Some(record) = record else {
                    bail!("no account matches worker provider {provider}");
                };
                let Some(mut launch) = native_session(&profiles, record.id, Some(native), None)
                else {
                    bail!("native attach is unavailable for account {}", record.slug);
                };
                launch.cwd = Some(worker.cwd.clone()).filter(|cwd| cwd.is_dir());
                let mut command = std::process::Command::new(&launch.program);
                command.args(&launch.args);
                if let Some(cwd) = launch.cwd {
                    command.current_dir(cwd);
                }
                for (key, value) in launch.env {
                    command.env(key, value);
                }
                for key in launch.env_remove {
                    command.env_remove(key);
                }
                let status = command.status()?;
                if !status.success() {
                    bail!("native attach exited with {status}");
                }
                reconcile_native_sessions(context)?;
                return Ok(());
            }
            let Some(session) = worker.session_id() else {
                bail!("worker has no session yet");
            };
            let config = context.config.to_string_lossy().into_owned();
            let data = context.data.to_string_lossy().into_owned();
            let session = session.to_string();
            let mut args = vec!["--engine", context.engine];
            if context.explicit_config {
                args.extend(["--config-dir", &config]);
            }
            if context.explicit_data {
                args.extend(["--data-dir", &data]);
            }
            args.extend(["open", &session]);
            let status = std::process::Command::new(std::env::current_exe()?)
                .args(args)
                .status()?;
            if !status.success() {
                bail!("attach exited with {status}");
            }
            Ok(())
        }
        WorkerDriver::PtyMux {
            server,
            session,
            pane,
            ..
        } => {
            let (Some(session), Some(pane)) = (session, pane) else {
                bail!("worker has no mux session yet");
            };
            let client = Arc::new(connect_mux(context, server.as_deref()).await?);
            hl_mux::attach::attach_with_pane(client, session, Some(pane)).await
        }
        WorkerDriver::Cloud { .. } => bail!("cloud orchestrator workers are not implemented yet"),
    }
}
