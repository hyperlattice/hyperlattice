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
async fn attach(
    webview: tauri::Webview,
    paths: State<'_, Paths>,
    start: bool,
) -> Result<Endpoint, String> {
    local(&webview)?;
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
    let mode = arguments.next();
    if mode.as_deref() == Some(std::ffi::OsStr::new("mux")) {
        if arguments.next().is_none_or(|a| a != "server")
            || arguments.next().is_none_or(|a| a != "run")
            || arguments.next().is_none_or(|a| a != "--root")
        {
            return Err("Invalid mux launch.".into());
        }
        let root = arguments.next().ok_or("Missing mux folder.")?;
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()?;
        runtime
            .block_on(hl_mux::server::run_server(root.into(), 10000))
            .map_err(|e| e.to_string())?;
        return Ok(());
    }
    if mode.is_some_and(|flag| flag == DAEMON_FLAG) {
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
        .plugin(tauri_plugin_single_instance::init(|app, args, _| {
            if let Some(window) = app.get_window("main") {
                let _ = window.unminimize();
                let _ = window.set_focus();
            }
            if let Some(link) = args
                .get(1)
                .filter(|link| link.starts_with("hyperlattice://open/"))
            {
                let _ = app.emit_to("main", "open-link", link);
            }
        }))
        .plugin(tauri_plugin_deep_link::init())
        .setup(|app| {
            let handle = app.handle().clone();
            app.deep_link().on_open_url(move |event| {
                for url in event.urls() {
                    let _ = handle.emit_to("main", "open-link", url.to_string());
                }
            });
            Ok(())
        })
        .manage(terminal::Terminal::default())
        .manage(paths)
        .invoke_handler(tauri::generate_handler![
            attach,
            pending_link,
            open_in,
            open_link,
            environment,
            close_environment,
            terminal::terminal_open,
            terminal::terminal_send
        ])
        .run(tauri::generate_context!())?;
    Ok(())
}
mod terminal;

use tauri::{Emitter, LogicalPosition, LogicalSize, Manager, Rect, Webview, WebviewUrl};
use tauri_plugin_deep_link::DeepLinkExt;

fn local(webview: &Webview) -> Result<(), String> {
    if webview.label() == "main" {
        Ok(())
    } else {
        Err("Only the main view may use this command.".into())
    }
}

#[tauri::command]
fn pending_link(webview: Webview) -> Result<Option<String>, String> {
    local(&webview)?;
    Ok(webview
        .app_handle()
        .deep_link()
        .get_current()
        .map_err(|e| e.to_string())?
        .and_then(|urls| urls.into_iter().next())
        .map(|url| url.to_string()))
}

#[tauri::command]
async fn open_in(webview: Webview, editor: String, path: String) -> Result<(), String> {
    local(&webview)?;
    let path = std::fs::canonicalize(path).map_err(|e| e.to_string())?;
    if !path.is_dir() {
        return Err("Choose a local folder.".into());
    }
    let mut command = match editor.as_str() {
        "cursor" | "code" => {
            #[cfg(windows)]
            let mut cmd = {
                let relative = if editor == "code" {
                    "Microsoft VS Code/Code.exe"
                } else {
                    "cursor/Cursor.exe"
                };
                let program = std::env::var_os("LOCALAPPDATA")
                    .map(|p| Path::new(&p).join("Programs").join(relative))
                    .filter(|p| p.is_file())
                    .or_else(|| {
                        std::env::var_os("ProgramFiles").map(|p| Path::new(&p).join(relative))
                    })
                    .ok_or("Cannot find the editor.")?;
                std::process::Command::new(program)
            };
            #[cfg(not(windows))]
            let mut cmd = std::process::Command::new(&editor);
            cmd.arg(path);
            cmd
        }
        "ghostty" => {
            let mut cmd = std::process::Command::new("ghostty");
            cmd.current_dir(path);
            cmd
        }
        _ => return Err("Choose a supported editor.".into()),
    };
    let mut child = command
        .spawn()
        .map_err(|e| format!("Cannot open {editor}. Check its installation. {e}"))?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

fn allowed(url: &tauri::Url) -> bool {
    url.username().is_empty()
        && url.password().is_none()
        && match url.scheme() {
            "https" => url.host_str() != Some("tauri.localhost"),
            "http" => matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]")),
            _ => false,
        }
}

/// Opens a link from a chat in the default browser. It must never load inside the app.
#[tauri::command]
async fn open_link(webview: Webview, url: String) -> Result<(), String> {
    local(&webview)?;
    let url = tauri::Url::parse(&url).map_err(|e| e.to_string())?;
    if !allowed(&url) {
        return Err("Only HTTPS links and local pages can be opened.".into());
    }
    let mut command = if cfg!(windows) {
        let mut command = std::process::Command::new("rundll32");
        command.arg("url.dll,FileProtocolHandler");
        command
    } else if cfg!(target_os = "macos") {
        std::process::Command::new("open")
    } else {
        std::process::Command::new("xdg-open")
    };
    let mut child = command
        .arg(url.as_str())
        .spawn()
        .map_err(|e| format!("Cannot open the browser. {e}"))?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

#[tauri::command]
async fn environment(
    webview: Webview,
    id: String,
    url: String,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
) -> Result<(), String> {
    local(&webview)?;
    if !id.starts_with("environment-") {
        return Err("Invalid view.".into());
    }
    let position = LogicalPosition::new(x, y);
    let size = LogicalSize::new(width, height);
    if let Some(view) = webview.app_handle().get_webview(&id) {
        return view
            .set_bounds(Rect {
                position: position.into(),
                size: size.into(),
            })
            .map_err(|e| e.to_string());
    }
    let url = tauri::Url::parse(&url).map_err(|e| e.to_string())?;
    if !allowed(&url) {
        return Err("Use HTTPS or a local HTTP address without credentials.".into());
    }
    let builder =
        tauri::webview::WebviewBuilder::new(id, WebviewUrl::External(url)).on_navigation(allowed);
    webview
        .window()
        .add_child(builder, position, size)
        .map_err(|e| e.to_string())?;
    Ok(())
}

#[tauri::command]
async fn close_environment(webview: Webview, id: String) -> Result<(), String> {
    local(&webview)?;
    if id.starts_with("environment-")
        && let Some(view) = webview.app_handle().get_webview(&id)
    {
        view.close().map_err(|e| e.to_string())?;
    }
    Ok(())
}
