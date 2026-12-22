//! Shows other apps inside the window. Each is a page of its own on top of the interface: it has
//! its own cookies, and may ask nothing of this program (see `capabilities`).

use crate::{Opened, daemon, lock, open_outside};
use hl_daemon::protocol::Call;
use hyperlattice::paths::Paths;
use serde::Deserialize;
use std::collections::HashMap;
use std::sync::Mutex;
use tauri::webview::{NewWindowResponse, WebviewBuilder};
use tauri::{
    AppHandle, Manager, PhysicalPosition, PhysicalSize, Rect, State, Url, Webview, WebviewUrl,
};

/// Where the interface leaves room for an app, in pixels of the screen.
#[derive(Clone, Copy, Deserialize)]
pub struct Area {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

/// Where each app belongs now. Without an area it is hidden, and keeps running.
#[derive(Default)]
pub struct Places(Mutex<HashMap<String, Option<Area>>>);

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Back,
    Forward,
    Reload,
    /// Ends the page. The app itself keeps its threads.
    Close,
}

fn label(id: &str) -> Result<String, String> {
    let valid = !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    valid
        .then(|| format!("app-{id}"))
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

/// Moves or hides an app's page. Also takes effect on one that is still opening.
#[tauri::command]
pub fn place_app(
    app: AppHandle,
    places: State<'_, Places>,
    id: String,
    area: Option<Area>,
) -> Result<(), String> {
    let label = label(&id)?;
    lock(&places.0).insert(id, area);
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
    places: State<'_, Places>,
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
    if cfg!(target_os = "linux") {
        // Pages can't be placed inside a window there.
        return open_outside(&url).map(|()| false);
    }
    // It may have been asked for twice.
    if app.get_webview(&label).is_some() {
        return Ok(true);
    }
    let window = app.get_window("main").ok_or("The window is gone.")?;
    let interface = lock(&app.state::<Opened>().interface).clone();
    let page = WebviewBuilder::new(&label, WebviewUrl::External(url))
        .data_directory(paths.data.join("apps").join(&id))
        .profile_identifier(profile(&id))
        .disable_drag_drop_handler()
        .zoom_hotkeys_enabled(true)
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
    let area = lock(&places.0).get(&id).copied().flatten();
    let first = area.map(Area::rect).unwrap_or_default();
    let webview = window
        .add_child(page, first.position, first.size)
        .map_err(|error| error.to_string())?;
    // The place may have changed since.
    let area = lock(&places.0).get(&id).copied().flatten();
    settle(&webview, area).map_err(|error| error.to_string())?;
    Ok(true)
}

#[tauri::command]
pub fn app_action(app: AppHandle, id: String, action: Action) -> Result<(), String> {
    let Some(webview) = app.get_webview(&label(&id)?) else {
        return Ok(());
    };
    match action {
        Action::Back => webview.eval("history.back()"),
        Action::Forward => webview.eval("history.forward()"),
        Action::Reload => webview.reload(),
        Action::Close => webview.close(),
    }
    .map_err(|error| error.to_string())
}

/// Keeps an app's cookies apart on macOS too, which has no folder for them.
fn profile(id: &str) -> [u8; 16] {
    let mut name = [0; 16];
    for (index, byte) in id.bytes().enumerate() {
        name[index % 16] ^= byte.rotate_left(u32::try_from(index / 16).unwrap_or(0));
    }
    name
}
