//! The desktop shell. It makes sure that the daemon runs, and shows the interface that the
//! daemon's server serves.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod apps;
#[cfg_attr(not(windows), path = "no_windows.rs")]
mod windows;

use hl_daemon::client::{Client, Error as ClientError};
use hl_daemon::launch;
use hl_daemon::protocol::Call;
use hyperlattice::daemon_cli;
use hyperlattice::paths::Paths;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::ffi::OsStr;
use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use tauri::webview::{NewWindowResponse, PageLoadEvent};
use tauri::window::Color;
use tauri::{
    Manager, RunEvent, State, Theme, Url, Webview, WebviewUrl, WebviewWindowBuilder, Window,
};
use tauri_plugin_deep_link::DeepLinkExt;

/// The app starts itself with this flag to run the daemon, so an installer has one program.
const DAEMON_FLAG: &str = "--daemon";
const SCHEME: &str = "hyperlattice://";
/// WebView2 also runs a page's start scripts in its frames, which have no window of their own.
const TITLEBAR: &str = concat!(
    "if (window.top === window) (() => {\n",
    include_str!("titlebar.js"),
    "})();"
);

#[derive(Default)]
struct Opened {
    /// Idle authenticated connections for independent, read-only refreshes.
    readers: Mutex<Vec<Client>>,
    /// The server's own address. No other page may load in the window.
    interface: Mutex<Option<Url>>,
    /// A `hyperlattice://` link that the interface has not picked up yet.
    link: Mutex<Option<String>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}

/// Connects to the daemon, and starts it first if it isn't running.
async fn daemon(paths: &Paths) -> Result<Client, String> {
    /// At first, several ask for it at once.
    static STARTING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    if let Ok(client) = Client::connect(&daemon_cli::home(paths)).await {
        return Ok(client);
    }
    let _one = STARTING.lock().await;
    let program = std::env::current_exe().map_err(|error| error.to_string())?;
    let arguments = [Path::new(DAEMON_FLAG), &paths.config, &paths.data];
    let (daemon, _) = launch::ensure(&daemon_cli::home(paths), &program, &arguments).await?;
    Ok(daemon)
}

impl Opened {
    /// A refresh may wait for a peer. Never queue another window behind it, and only
    /// retry reads when a cached connection has gone away (e.g. a daemon restart).
    async fn read(
        &self,
        call: Call,
        connect: impl Future<Output = Result<Client, String>>,
    ) -> Result<Value, String> {
        let idle = lock(&self.readers).pop();
        if let Some(mut cached) = idle {
            match cached.call(call.clone()).await {
                Ok(value) => {
                    self.recycle(cached);
                    return Ok(value);
                }
                Err(ClientError::Closed) => (),
                Err(error) => return Err(error.to_string()),
            }
        }
        let mut client = connect.await?;
        let value = client.call(call).await.map_err(|error| error.to_string())?;
        self.recycle(client);
        Ok(value)
    }

    fn recycle(&self, client: Client) {
        let mut idle = lock(&self.readers);
        if idle.len() < 4 {
            idle.push(client);
        }
    }
}

/// What the interface was signed in with before. A cookie is for a host, whatever the port.
fn cookies(webview: &Webview) -> String {
    let host = Url::parse("http://127.0.0.1/").ok();
    host.and_then(|host| webview.cookies_for_url(host).ok())
        .unwrap_or_default()
        .iter()
        .map(|cookie| format!("{}={}", cookie.name(), cookie.value()))
        .collect::<Vec<_>>()
        .join("; ")
}

/// Starts what is not running yet, then shows the interface.
#[tauri::command]
async fn open_workspace(
    webview: Webview,
    paths: State<'_, Paths>,
    opened: State<'_, Opened>,
) -> Result<(), String> {
    let mut client = daemon(&paths).await?;
    let cookies = cookies(&webview);
    let known = if cookies.is_empty() {
        None
    } else {
        match client
            .call::<Option<Url>>(Call::ResumeWorkspace { cookies })
            .await
        {
            Ok(url) => url,
            // A daemon from before an update can hang up on a call it doesn't know.
            Err(_) => {
                client = daemon(&paths).await?;
                None
            }
        }
    };
    let address = match known {
        Some(address) => address,
        None => client
            .call(Call::OpenWorkspace)
            .await
            .map_err(|error| error.to_string())?,
    };
    opened.recycle(client);
    *lock(&opened.interface) = Some(address.clone());
    webview.navigate(address).map_err(|error| error.to_string())
}

/// Passes on what the People section asks for.
#[tauri::command]
async fn links(
    paths: State<'_, Paths>,
    opened: State<'_, Opened>,
    call: Call,
) -> Result<Value, String> {
    match call {
        Call::Links
        | Call::Machines
        | Call::Threads
        | Call::OwnSessions
        | Call::Chat { .. }
        | Call::Talks { .. }
        | Call::Talk { .. }
        | Call::Picture { .. }
        | Call::Apps => return opened.read(call, daemon(&paths)).await,
        Call::InviteDevice { .. }
        | Call::WithdrawInvite { .. }
        | Call::ReadInvite { .. }
        | Call::AcceptInvite { .. }
        | Call::SignIn { .. }
        | Call::Unlink { .. }
        | Call::ShareProject { .. }
        | Call::ShareThread { .. }
        | Call::ShareAi { .. }
        | Call::Introduce { .. }
        | Call::SetPicture { .. }
        | Call::Pause { .. }
        | Call::Tell { .. }
        | Call::Heard { .. }
        | Call::EndTalk { .. }
        | Call::AddApp { .. }
        | Call::RemoveApp { .. }
        | Call::QuitApp { .. } => {}
        _ => return Err("The interface may not ask for this.".into()),
    }
    daemon(&paths)
        .await?
        .call(call)
        .await
        .map_err(|error| error.to_string())
}

#[tauri::command]
fn take_link(opened: State<'_, Opened>) -> Option<String> {
    lock(&opened.link).take()
}

#[tauri::command]
async fn open_link(url: Url) -> Result<(), String> {
    open_outside(&url)
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum WindowAction {
    Minimize,
    ToggleMaximize,
    Close,
    /// Follows the pointer until its button is released.
    Drag,
    /// Changes nothing.
    State,
}

#[derive(Serialize)]
struct WindowState {
    maximized: bool,
    fullscreen: bool,
}

/// What the page's own title bar may do to the window.
#[tauri::command]
fn window_control(window: Window, action: WindowAction) -> tauri::Result<WindowState> {
    let fullscreen = window.is_fullscreen()?;
    match action {
        WindowAction::Minimize => window.minimize()?,
        WindowAction::ToggleMaximize if fullscreen => {}
        WindowAction::ToggleMaximize if window.is_maximized()? => window.unmaximize()?,
        WindowAction::ToggleMaximize => window.maximize()?,
        WindowAction::Close => window.close()?,
        WindowAction::Drag if !fullscreen => window.start_dragging()?,
        WindowAction::Drag | WindowAction::State => {}
    }
    Ok(WindowState {
        maximized: window.is_maximized()?,
        fullscreen,
    })
}

/// Opens a page in the default browser.
fn open_outside(url: &Url) -> Result<(), String> {
    let allowed = matches!(url.scheme(), "https" | "http")
        && url.username().is_empty()
        && url.password().is_none();
    if !allowed {
        return Err("Only web pages can be opened.".into());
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
        .map_err(|error| format!("Cannot open the browser. {error}"))?;
    std::thread::spawn(move || child.wait());
    Ok(())
}

/// Whether a page belongs in the window.
fn belongs(url: &Url, opened: &Opened) -> bool {
    match url.scheme() {
        "tauri" | "about" | "blob" => true,
        "http" | "https" if url.host_str() == Some("tauri.localhost") => true,
        _ => lock(&opened.interface)
            .as_ref()
            .is_some_and(|interface| interface.origin() == url.origin()),
    }
}

fn receive(app: &tauri::AppHandle, link: &str) {
    if link.starts_with(SCHEME) {
        *lock(&app.state::<Opened>().link) = Some(link.to_owned());
    }
    if let Some(window) = app.get_window("main") {
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut arguments = std::env::args_os().skip(1);
    let mode = arguments.next();
    if mode.as_deref() == Some(OsStr::new("mux")) {
        let expected = ["server", "run", "--root"];
        if expected.map(|word| arguments.next().is_some_and(|given| given == word)) != [true; 3] {
            return Err("Invalid mux launch.".into());
        }
        let root = arguments.next().ok_or("Missing mux folder.")?;
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()?;
        runtime
            .block_on(hl_mux::server::run_server(root.into(), 10000))
            .map_err(|error| error.to_string())?;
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
            receive(app, args.get(1).map_or("", String::as_str));
        }))
        .plugin(tauri_plugin_deep_link::init())
        .manage(Opened::default())
        .manage(apps::Apps::default())
        .manage(paths)
        .setup(|app| {
            // An installer does this too, but the program also runs without one.
            #[cfg(any(windows, target_os = "linux"))]
            if let Err(error) = app.deep_link().register_all() {
                eprintln!("cannot register hyperlattice:// links: {error}");
            }
            // Goes on while the window is made, which takes a second too.
            let early = app.state::<Paths>().inner().clone();
            tauri::async_runtime::spawn(async move {
                if let Ok(mut daemon) = daemon(&early).await {
                    // Replies with the links, and starts the server.
                    let _ = daemon.call::<Value>(Call::Links).await;
                }
            });
            let handle = app.handle().clone();
            for url in app.deep_link().get_current()?.into_iter().flatten() {
                receive(&handle, url.as_str());
            }
            app.deep_link().on_open_url(move |event| {
                for url in event.urls() {
                    receive(&handle, url.as_str());
                }
            });
            let (here, popups) = (app.handle().clone(), app.handle().clone());
            let window = WebviewWindowBuilder::new(app, "main", WebviewUrl::default())
                .title("Hyperlattice")
                .initialization_script(TITLEBAR)
                .visible(false)
                .inner_size(1200.0, 800.0)
                .min_inner_size(768.0, 480.0)
                .on_navigation(move |url| {
                    let stays = belongs(url, &here.state::<Opened>());
                    if !stays {
                        let _ = open_outside(url);
                    }
                    stays
                })
                // Another page of the window leaves no room for an app.
                .on_page_load(|window, load| {
                    if load.event() == PageLoadEvent::Started {
                        apps::hide_all(window.app_handle());
                    }
                })
                .on_new_window(move |url, _| {
                    if belongs(&url, &popups.state::<Opened>()) {
                        return NewWindowResponse::Allow;
                    }
                    let _ = open_outside(&url);
                    NewWindowResponse::Deny
                });
            // The page draws the title bar: see titlebar.js.
            #[cfg(target_os = "macos")]
            let window = window
                .title_bar_style(tauri::TitleBarStyle::Overlay)
                .hidden_title(true)
                .traffic_light_position(tauri::LogicalPosition::new(16.0, 26.0));
            #[cfg(not(target_os = "macos"))]
            let window = window.decorations(false).shadow(true);
            let window = window.build()?;
            // Shown until a page paints, so that no white window appears first.
            let dark = matches!(window.theme(), Ok(Theme::Dark));
            let background = if dark { [0, 0, 0] } else { [255, 255, 255] };
            if let Err(error) = window.set_background_color(Some(Color::from(background))) {
                eprintln!("cannot set the window's background: {error}");
            }
            windows::attach(&window)?;
            window.show()?;
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            open_workspace,
            links,
            take_link,
            open_link,
            window_control,
            apps::place_app,
            apps::open_app,
            apps::app_action,
            apps::app_pages,
            apps::forget_app
        ])
        .build(tauri::generate_context!())?
        .run(|_, event| {
            if let RunEvent::Exit = event {
                windows::release_all();
            }
        });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use hl_daemon::protocol::{Message, Request};
    use hl_daemon::wire::Wire;

    #[tokio::test]
    async fn refreshes_reuse_a_connection_then_recover_after_restart() {
        let opened = Opened::default();
        for _ in 0..2 {
            let (wire, mut peer) = Wire::pair();
            let serve = tokio::spawn(async move {
                for expected in 1..=2 {
                    let text = peer.incoming.recv().await.unwrap();
                    let request: Request = serde_json::from_str(&text).unwrap();
                    assert_eq!(request.id, expected);
                    let reply = Message::Reply {
                        id: expected,
                        result: Value::from(expected),
                    };
                    peer.outgoing
                        .send(serde_json::to_string(&reply).unwrap())
                        .await
                        .unwrap();
                }
            });
            assert_eq!(
                opened
                    .read(Call::Links, async { Ok(Client::over(wire)) })
                    .await
                    .unwrap(),
                1
            );
            assert_eq!(
                opened
                    .read(Call::Links, async { panic!("unexpected connection") })
                    .await
                    .unwrap(),
                2
            );
            serve.await.unwrap();
        }
    }
}
