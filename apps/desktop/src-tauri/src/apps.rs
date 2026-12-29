//! Shows other apps inside the window. Some are programs with a window of their own (see
//! `windows`). Each of the others is a page of its own on top of the interface: it has its own
//! cookies, and may ask nothing of this program (see `capabilities`).

use crate::windows::{self, Release};
use crate::{Opened, daemon, lock, open_outside};
use hl_daemon::programs::{self, Found};
use hl_daemon::protocol::Call;
use hyperlattice::paths::Paths;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::io::ErrorKind;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tauri::webview::{NewWindowResponse, PageLoadEvent, WebviewBuilder};
use tauri::{
    AppHandle, Manager, PhysicalPosition, PhysicalSize, Rect, State, Url, Webview, WebviewUrl,
};

const PREFIX: &str = "app-";
/// How often to try to delete what a page kept, while its programs let go of it.
const TRIES: u32 = 40;
/// How long a program may take to open its window.
const START: Duration = Duration::from_secs(45);
/// How long the interface may take to make room for a window.
const ROOM: Duration = Duration::from_secs(1);

/// Where the interface leaves room for an app, in pixels of the screen.
#[derive(Clone, Copy, Deserialize)]
pub struct Area {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Default)]
pub struct Apps {
    /// Where each app belongs now. Without an area it is hidden, and keeps running.
    places: Mutex<HashMap<String, Option<Area>>>,
    /// The pages that are loading, by label.
    loading: Mutex<HashSet<String>>,
}

/// An app's page or window that is open here, shown or not.
#[derive(Serialize)]
pub struct Page {
    id: String,
    /// Whose page it is now. Never the whole address, which may sign in.
    site: Option<String>,
    secure: bool,
    loading: bool,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Back,
    Forward,
    Reload,
    Zoom(f64),
    /// Opens the page in the default browser too. A window goes back to where it was.
    Outside,
    /// Ends the page. The app itself keeps its threads, and a program stays open.
    Close,
}

/// What an app should show, other than what it showed last.
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ask {
    New { folder: Option<String> },
    Thread { id: String },
}

impl Ask {
    fn tell(&self, program: &Found) -> Result<(), String> {
        match self {
            Self::New { folder } => program.new_thread(folder.as_deref()),
            Self::Thread { id } => program.open_thread(id),
        }
    }
}

fn label(id: &str) -> Result<String, String> {
    let valid = !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    valid
        .then(|| format!("{PREFIX}{id}"))
        .ok_or_else(|| "This is not an app.".into())
}

impl Area {
    fn rect(self) -> Rect {
        Rect {
            position: PhysicalPosition::new(self.x.round(), self.y.round()).into(),
            size: PhysicalSize::new(self.width.max(1.0).round(), self.height.max(1.0).round())
                .into(),
        }
    }
}

fn settle(webview: &Webview, area: Option<Area>) -> tauri::Result<()> {
    match area {
        Some(area) => {
            webview.set_bounds(area.rect())?;
            webview.show()
        }
        None => webview.hide(),
    }
}

/// Hides every app. The interface asks again for the one that it has room for.
pub fn hide_all(app: &AppHandle) {
    lock(&app.state::<Apps>().places).clear();
    windows::hide_all();
    for (label, webview) in app.webviews() {
        if label.starts_with(PREFIX)
            && let Err(error) = webview.hide()
        {
            eprintln!("cannot hide {label}: {error}");
        }
    }
}

/// Moves or hides an app. Also takes effect on one that is still opening.
#[tauri::command]
pub fn place_app(
    app: AppHandle,
    apps: State<'_, Apps>,
    id: String,
    area: Option<Area>,
) -> Result<(), String> {
    let label = label(&id)?;
    lock(&apps.places).insert(id.clone(), area);
    if windows::place(&id, area)? {
        return Ok(());
    }
    app.get_webview(&label)
        .map_or(Ok(()), |webview| settle(&webview, area))
        .map_err(|error| error.to_string())
}

/// Runs what must happen on the main thread.
async fn on_main<T: Send + 'static>(
    app: &AppHandle,
    act: impl FnOnce(&AppHandle) -> T + Send + 'static,
) -> Result<T, String> {
    let (reply, done) = tokio::sync::oneshot::channel();
    let here = app.clone();
    app.run_on_main_thread(move || {
        let _ = reply.send(act(&here));
    })
    .map_err(|error| error.to_string())?;
    done.await.map_err(|_| "The window is gone.".into())
}

/// Takes in the window of a program, and starts that first if it isn't open.
async fn open_window(app: &AppHandle, program: Found, ask: Option<Ask>) -> Result<bool, String> {
    // A link starts the program too.
    let start = || {
        ask.as_ref()
            .map_or_else(|| program.start(), |ask| ask.tell(&program))
    };
    // A terminal may host unrelated tabs. Never take its window.
    if program.terminal() || !windows::AVAILABLE {
        return start().map(|()| false);
    }
    let id = program.id;
    if on_main(app, move |_| {
        windows::docked().iter().any(|here| here == id)
    })
    .await?
    {
        if let Some(ask) = &ask {
            has_room(app, id).await;
            ask.tell(&program)?;
        }
        return Ok(true);
    }
    let mut window = windows::find(&program);
    let running = window.is_some();
    if !running {
        start()?;
        let start = Instant::now();
        while window.is_none() {
            if start.elapsed() > START {
                return Err(format!("{} didn't open its window.", program.name));
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
            window = windows::find(&program);
        }
    }
    let Some(window) = window else {
        return Ok(false);
    };
    let found = program.clone();
    on_main(app, move |app| {
        windows::dock(&found, window, area(&app.state::<Apps>(), id))
    })
    .await??;
    if let Some(ask) = ask.filter(|_| running) {
        has_room(app, id).await;
        ask.tell(&program)?;
    }
    Ok(true)
}

fn area(apps: &Apps, id: &str) -> Option<Area> {
    lock(&apps.places).get(id).copied().flatten()
}

/// Waits until a window is shown here. A program that is asked for something comes up, and one
/// that comes up while it is hidden goes back to the desktop.
async fn has_room(app: &AppHandle, id: &str) {
    let start = Instant::now();
    while area(&app.state::<Apps>(), id).is_none() && start.elapsed() < ROOM {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Opens an app's page or window, unless it is open. It shows up where `place_app` last said.
/// Replies with whether it is inside the window.
#[tauri::command]
pub async fn open_app(
    app: AppHandle,
    paths: State<'_, Paths>,
    apps: State<'_, Apps>,
    id: String,
    ask: Option<Ask>,
) -> Result<bool, String> {
    let label = label(&id)?;
    if let Some(program) = programs::find(&id) {
        return open_window(&app, program, ask).await;
    }
    if let Some(webview) = app.get_webview(&label) {
        // The front page of T3 Code is a new thread. A page that just opened is there already.
        if id == "t3code" && matches!(ask, Some(Ask::New { .. })) {
            let mut front = webview.url().map_err(|error| error.to_string())?;
            front.set_path("/");
            front.set_query(None);
            front.set_fragment(None);
            webview.navigate(front).map_err(|error| error.to_string())?;
        }
        return Ok(true);
    }
    let url: Url = daemon(&paths)
        .await?
        .call(Call::OpenApp { id: id.clone() })
        .await
        .map_err(|error| error.to_string())?;
    let interface = lock(&app.state::<Opened>().interface).clone();
    if interface
        .as_ref()
        .is_some_and(|own| own.origin() == url.origin())
    {
        return Err("This is the address of Hyperlattice itself.".into());
    }
    if cfg!(target_os = "linux") {
        // Pages can't be placed inside a window there.
        return open_outside(&url).map(|()| false);
    }
    let window = app.get_window("main").ok_or("The window is gone.")?;
    let page = WebviewBuilder::new(&label, WebviewUrl::External(url))
        .data_directory(paths.data.join("apps").join(&id))
        .profile_identifier(profile(&id))
        .disable_drag_drop_handler()
        .zoom_hotkeys_enabled(true)
        .on_page_load(|webview, load| {
            let apps = webview.state::<Apps>();
            let mut loading = lock(&apps.loading);
            match load.event() {
                PageLoadEvent::Started => loading.insert(webview.label().to_owned()),
                PageLoadEvent::Finished => loading.remove(webview.label()),
            };
        })
        .on_navigation(move |url| {
            let own = interface
                .as_ref()
                .is_some_and(|own| own.origin() == url.origin());
            !own && matches!(url.scheme(), "http" | "https" | "about" | "blob" | "data")
        })
        .on_new_window(|url, features| {
            // Sign-in windows report back to the page that opened them. Links don't.
            if features.size().is_some() || url.scheme() == "about" {
                return NewWindowResponse::Allow;
            }
            let _ = open_outside(&url);
            NewWindowResponse::Deny
        });
    let first = area(&apps, &id).map(Area::rect).unwrap_or_default();
    let webview = match window.add_child(page, first.position, first.size) {
        Ok(webview) => webview,
        // The interface was loaded again while this ran, and asked for it twice.
        Err(_) if app.get_webview(&label).is_some() => return Ok(true),
        Err(error) => return Err(error.to_string()),
    };
    // The place may have changed since.
    settle(&webview, area(&apps, &id)).map_err(|error| error.to_string())?;
    Ok(true)
}

/// The apps that are open here.
#[tauri::command]
pub fn app_pages(app: AppHandle, apps: State<'_, Apps>) -> Vec<Page> {
    let loading = lock(&apps.loading).clone();
    let mut pages: Vec<Page> = app
        .webviews()
        .into_iter()
        .filter_map(|(label, webview)| {
            let id = label.strip_prefix(PREFIX)?.to_owned();
            let url = webview.url().ok();
            Some(Page {
                id,
                site: url.as_ref().and_then(|url| {
                    let host = url.host_str()?;
                    Some(
                        url.port()
                            .map_or_else(|| host.to_owned(), |port| format!("{host}:{port}")),
                    )
                }),
                secure: url.is_some_and(|url| url.scheme() == "https"),
                loading: loading.contains(&label),
            })
        })
        .collect();
    pages.extend(windows::docked().into_iter().map(|id| Page {
        id,
        site: None,
        secure: false,
        loading: false,
    }));
    pages.sort_by(|a, b| a.id.cmp(&b.id));
    pages
}

#[tauri::command]
pub fn app_action(
    app: AppHandle,
    apps: State<'_, Apps>,
    id: String,
    action: Action,
) -> Result<(), String> {
    let label = label(&id)?;
    let released = match action {
        Action::Outside => windows::release(&id, Release::Front),
        Action::Close => windows::release(&id, Release::Behind),
        Action::Back | Action::Forward | Action::Reload | Action::Zoom(_) => false,
    };
    if released {
        return Ok(());
    }
    let Some(webview) = app.get_webview(&label) else {
        return Ok(());
    };
    match action {
        Action::Back => webview.eval("history.back()"),
        Action::Forward => webview.eval("history.forward()"),
        Action::Reload => webview.reload(),
        Action::Zoom(scale) if (0.5..=2.0).contains(&scale) => webview.set_zoom(scale),
        Action::Zoom(_) => return Err("Choose a zoom between 50% and 200%.".into()),
        Action::Outside => {
            let url = webview.url().map_err(|error| error.to_string())?;
            return open_outside(&url);
        }
        Action::Close => {
            lock(&apps.loading).remove(&label);
            webview.close()
        }
    }
    .map_err(|error| error.to_string())
}

/// Ends an app's page and deletes what it kept here, such as its sign-in.
#[tauri::command]
pub async fn forget_app(
    app: AppHandle,
    paths: State<'_, Paths>,
    apps: State<'_, Apps>,
    id: String,
) -> Result<(), String> {
    let label = label(&id)?;
    lock(&apps.places).remove(&id);
    let window = id.clone();
    on_main(&app, move |_| windows::release(&window, Release::Behind)).await?;
    lock(&apps.loading).remove(&label);
    if let Some(webview) = app.get_webview(&label) {
        // macOS keeps it elsewhere, and the folder below is not there.
        let _ = webview.clear_all_browsing_data();
        webview.close().map_err(|error| error.to_string())?;
    }
    let folder = paths.data.join("apps").join(&id);
    for _ in 0..TRIES {
        match tokio::fs::remove_dir_all(&folder).await {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
            Err(_) => tokio::time::sleep(Duration::from_millis(250)).await,
        }
    }
    Err("Its page is still closing, so you may still be signed in there. Try again.".into())
}

/// Keeps an app's cookies apart on macOS too, which has no folder for them.
fn profile(id: &str) -> [u8; 16] {
    let mut name = [0; 16];
    for (index, byte) in id.bytes().enumerate() {
        name[index % 16] ^= byte.rotate_left(u32::try_from(index / 16).unwrap_or(0));
    }
    name
}
