//! Shows other apps inside the window. Each is a page of its own on top of the interface: it has
//! its own cookies, and may ask nothing of this program (see `capabilities`).

use crate::{Opened, daemon, lock, open_outside};
use hl_daemon::protocol::Call;
use hyperlattice::paths::Paths;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::io::ErrorKind;
use std::sync::Mutex;
use std::time::Duration;
use tauri::webview::{NewWindowResponse, PageLoadEvent, WebviewBuilder};
use tauri::{
    AppHandle, Manager, PhysicalPosition, PhysicalSize, Rect, State, Url, Webview, WebviewUrl,
};

const PREFIX: &str = "app-";
/// How often to try to delete what a page kept, while its programs let go of it.
const TRIES: u32 = 40;

/// Where the interface leaves room for an app, in pixels of the screen.
#[derive(Clone, Copy, Deserialize)]
pub struct Area {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

#[derive(Default)]
pub struct Apps {
    /// Where each app belongs now. Without an area it is hidden, and keeps running.
    places: Mutex<HashMap<String, Option<Area>>>,
    /// The pages that are loading, by label.
    loading: Mutex<HashSet<String>>,
    titles: Mutex<HashMap<String, String>>,
}

/// An app's page that is open, shown or not.
#[derive(Serialize)]
pub struct Page {
    id: String,
    /// Whose page it is now. Never the whole address, which may sign in.
    site: Option<String>,
    title: Option<String>,
    secure: bool,
    loading: bool,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Back,
    Forward,
    Reload,
    /// Opens the page in the default browser too.
    Outside,
    /// Ends the page. The app itself keeps its threads.
    Close,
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
    for (label, webview) in app.webviews() {
        if label.starts_with(PREFIX)
            && let Err(error) = webview.hide()
        {
            eprintln!("cannot hide {label}: {error}");
        }
    }
}

/// Moves or hides an app's page. Also takes effect on one that is still opening.
#[tauri::command]
pub fn place_app(
    app: AppHandle,
    apps: State<'_, Apps>,
    id: String,
    area: Option<Area>,
) -> Result<(), String> {
    let label = label(&id)?;
    lock(&apps.places).insert(id, area);
    app.get_webview(&label)
        .map_or(Ok(()), |webview| settle(&webview, area))
        .map_err(|error| error.to_string())
}

/// Opens an app's page, unless it is open. It shows up where `place_app` last said.
/// Replies with whether it is inside the window.
#[tauri::command]
pub async fn open_app(
    app: AppHandle,
    paths: State<'_, Paths>,
    apps: State<'_, Apps>,
    id: String,
) -> Result<bool, String> {
    let label = label(&id)?;
    if app.get_webview(&label).is_some() {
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
        .on_document_title_changed(|webview, title| {
            let apps = webview.state::<Apps>();
            let mut titles = lock(&apps.titles);
            let title = title.trim();
            if title.is_empty() || title.contains("://") {
                titles.remove(webview.label());
            } else {
                titles.insert(
                    webview.label().to_owned(),
                    title.chars().take(160).collect(),
                );
            }
        })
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
    let area = lock(&apps.places).get(&id).copied().flatten();
    let first = area.map(Area::rect).unwrap_or_default();
    let webview = match window.add_child(page, first.position, first.size) {
        Ok(webview) => webview,
        // The interface was loaded again while this ran, and asked for it twice.
        Err(_) if app.get_webview(&label).is_some() => return Ok(true),
        Err(error) => return Err(error.to_string()),
    };
    // The place may have changed since.
    let area = lock(&apps.places).get(&id).copied().flatten();
    settle(&webview, area).map_err(|error| error.to_string())?;
    Ok(true)
}

/// The apps whose pages are open.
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
                title: lock(&apps.titles).get(&label).cloned(),
                secure: url.is_some_and(|url| url.scheme() == "https"),
                loading: loading.contains(&label),
            })
        })
        .collect();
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
    let Some(webview) = app.get_webview(&label) else {
        return Ok(());
    };
    match action {
        Action::Back => webview.eval("history.back()"),
        Action::Forward => webview.eval("history.forward()"),
        Action::Reload => webview.reload(),
        Action::Outside => {
            let url = webview.url().map_err(|error| error.to_string())?;
            return open_outside(&url);
        }
        Action::Close => {
            lock(&apps.loading).remove(&label);
            lock(&apps.titles).remove(&label);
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
    lock(&apps.loading).remove(&label);
    lock(&apps.titles).remove(&label);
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
