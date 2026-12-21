//! The desktop shell. It makes sure a daemon is running and hands its address to the web
//! view, which talks to the daemon directly.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use hl_daemon::client::Client;
use hl_daemon::launch;
use hl_daemon::protocol::Endpoint;
use hyperlattice::daemon_cli;
use hyperlattice::paths::Paths;
use std::path::Path;
use tauri::State;

/// The app starts itself with this flag to run the daemon, so an installer has one program.
const DAEMON_FLAG: &str = "--daemon";

/// Finds the running daemon. With `start`, starts one if needed.
#[tauri::command]
async fn attach(paths: State<'_, Paths>, start: bool) -> Result<Endpoint, String> {
    let home = daemon_cli::home(&paths);
    if start {
        let program = std::env::current_exe().map_err(|error| error.to_string())?;
        let arguments = [Path::new(DAEMON_FLAG), &paths.config, &paths.data];
        launch::ensure(&home, &program, &arguments).await?;
    } else {
        Client::connect(&home)
            .await
            .map_err(|error| error.to_string())?;
    }
    home.read_endpoint()
        .ok_or_else(|| "the daemon is not running".into())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut arguments = std::env::args_os().skip(1);
    if arguments.next().is_some_and(|flag| flag == DAEMON_FLAG) {
        let (Some(config), Some(data)) = (arguments.next(), arguments.next()) else {
            return Err("--daemon needs a config folder and a data folder".into());
        };
        let paths = Paths {
            config: config.into(),
            data: data.into(),
        };
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        return Ok(runtime.block_on(daemon_cli::serve(&paths))?);
    }
    let paths = Paths::resolve(None, None, None)?;
    tauri::Builder::default()
        .manage(paths)
        .invoke_handler(tauri::generate_handler![attach])
        .run(tauri::generate_context!())?;
    Ok(())
}
