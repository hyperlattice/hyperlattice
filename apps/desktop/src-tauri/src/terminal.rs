use super::local;
use hl_mux::client::MuxClient;
use hl_mux::model::{PaneId, PaneStatus};
use hl_mux::wire::{Request, Response, SpawnRequest};
use hyperlattice::paths::Paths;
use std::sync::Arc;
use tauri::{State, Webview, ipc::Channel};
use tokio::sync::Mutex;

struct Attached {
    id: String,
    client: Arc<MuxClient>,
    pane: PaneId,
    reader: tokio::task::JoinHandle<()>,
}

impl Drop for Attached {
    fn drop(&mut self) {
        self.reader.abort();
    }
}

#[derive(Default)]
pub struct Terminal(Mutex<Option<Attached>>);

#[derive(serde::Deserialize)]
pub struct Open {
    id: String,
    thread: String,
    cwd: String,
    rows: u16,
    cols: u16,
}

fn error(e: impl std::fmt::Display) -> String {
    e.to_string()
}

#[tauri::command]
pub async fn terminal_open(
    webview: Webview,
    paths: State<'_, Paths>,
    state: State<'_, Terminal>,
    open: Open,
    output: Channel<Vec<u8>>,
) -> Result<(), String> {
    local(&webview)?;
    let mut slot = state.0.lock().await;
    let client = Arc::new(
        MuxClient::connect_root(&paths.data.join("mux"), true)
            .await
            .map_err(error)?,
    );
    let label = format!("hyperlattice-{}", open.thread);
    let Response::Panes(panes) = client
        .request(Request::ListPanes {
            session: None,
            since_revision: None,
        })
        .await
        .map_err(error)?
    else {
        return Err("Cannot list terminal panes.".into());
    };
    let pane = if let Some(pane) = panes
        .into_iter()
        .find(|p| p.label.as_ref() == Some(&label) && matches!(p.status, PaneStatus::Running))
    {
        pane.id
    } else {
        let spawn = SpawnRequest {
            argv: vec![],
            cwd: Some(open.cwd),
            keep_open: false,
            resume: false,
            shell: None,
            shell_none: false,
            interactive: true,
            env: vec![],
            label: Some(label),
            scrollback: None,
            rows: Some(open.rows),
            cols: Some(open.cols),
            stream_output: false,
        };
        let Response::CreatedSession(session) = client
            .request(Request::NewSession {
                label: None,
                window_label: None,
                spawn,
            })
            .await
            .map_err(error)?
        else {
            return Err("Cannot start the terminal.".into());
        };
        session
            .pane_ids
            .into_iter()
            .next()
            .ok_or("The shell did not start.")?
    };
    let mut stream = client.outputs();
    stream.set_pane(pane.as_str());
    let Response::Capture(capture) = client
        .request(Request::StreamPane {
            pane: pane.to_string(),
            session: None,
            rows: Some(open.rows),
            cols: Some(open.cols),
            compressed: false,
            since_output_offset: None,
            after: None,
            require_unwatched: false,
        })
        .await
        .map_err(error)?
    else {
        return Err("Cannot attach to the terminal.".into());
    };
    output
        .send(
            capture
                .decode_bytes_shared()
                .ok_or("Cannot read the terminal.")?
                .to_vec(),
        )
        .map_err(error)?;
    let reader = tokio::spawn(async move {
        while let Some(chunk) = stream.recv().await {
            let Some(bytes) = chunk.bytes() else { break };
            if output.send(bytes.to_vec()).is_err() {
                break;
            }
        }
    });
    *slot = Some(Attached {
        id: open.id,
        client,
        pane,
        reader,
    });
    Ok(())
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Input(String),
    Resize { rows: u16, cols: u16 },
    Detach,
}

#[tauri::command]
pub async fn terminal_send(
    webview: Webview,
    state: State<'_, Terminal>,
    id: String,
    action: Action,
) -> Result<(), String> {
    local(&webview)?;
    let mut slot = state.0.lock().await;
    let Some(active) = slot.as_ref().filter(|a| a.id == id) else {
        return Ok(());
    };
    match action {
        Action::Input(text) => active
            .client
            .input(&active.pane, text.as_bytes())
            .await
            .map_err(error)?,
        Action::Resize { rows, cols } => {
            active
                .client
                .request(Request::ResizePane {
                    pane: active.pane.to_string(),
                    session: None,
                    rows,
                    cols,
                })
                .await
                .map_err(error)?;
        }
        Action::Detach => *slot = None,
    }
    Ok(())
}
