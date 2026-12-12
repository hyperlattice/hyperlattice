use crate::client::MuxClient;
use crate::render::Snapshot;
use crate::wire::{Request, Response, SpawnRequest};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use crossterm::{cursor, event, execute, terminal};
use eyre::{Result, bail};
use std::future::Future;
use std::io::Write as _;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use unicode_width::UnicodeWidthChar;

pub type MuxReconnectFuture = Pin<Box<dyn Future<Output = Result<MuxClient>> + Send>>;
pub type MuxReconnect = Arc<dyn Fn(Arc<AtomicU64>) -> MuxReconnectFuture + Send + Sync>;

const PENDING_INPUT_LIMIT: usize = 64 * 1024;

fn buffer_pending_input(pending: &mut Vec<u8>, bytes: &[u8]) {
    if bytes.len() <= PENDING_INPUT_LIMIT.saturating_sub(pending.len()) {
        pending.extend_from_slice(bytes);
    }
}

async fn replay_pending_input(
    client: &Arc<MuxClient>,
    latest: &Option<Snapshot>,
    pending: &mut Vec<u8>,
) -> Result<()> {
    if pending.is_empty() {
        return Ok(());
    }
    let Some(pane) = latest.as_ref().and_then(focused_pane) else {
        return Ok(());
    };
    client.input(&pane, pending).await?;
    pending.clear();
    Ok(())
}

struct TerminalGuard;

impl TerminalGuard {
    fn enter() -> Result<Self> {
        terminal::enable_raw_mode()?;
        execute!(
            std::io::stdout(),
            terminal::EnterAlternateScreen,
            terminal::Clear(terminal::ClearType::All),
            cursor::Hide
        )?;
        Ok(Self)
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = execute!(
            std::io::stdout(),
            cursor::Show,
            terminal::LeaveAlternateScreen
        );
        let _ = terminal::disable_raw_mode();
    }
}

pub async fn attach(client: Arc<MuxClient>, session: &str) -> Result<()> {
    attach_inner(client, session, None).await
}

pub async fn attach_reconnecting(
    client: Arc<MuxClient>,
    session: &str,
    reconnect: MuxReconnect,
) -> Result<()> {
    attach_inner(client, session, Some(reconnect)).await
}

async fn attach_request(client: &MuxClient, session: &str, cols: u16, rows: u16) -> Result<String> {
    let response = client
        .request(Request::Attach {
            session: session.to_owned(),
            rows: rows.saturating_sub(1).max(1),
            cols,
        })
        .await;
    let response = match response {
        Err(error) if session.is_empty() && error.to_string().contains("specify a session") => {
            if let Ok(Response::Sessions(sessions)) = client.request(Request::ListSessions).await {
                if sessions.is_empty() {
                    bail!("mux server has no sessions");
                }
                let choices = sessions
                    .iter()
                    .map(|session| {
                        format!(
                            "{} ({})",
                            session.id.short(),
                            session.label.as_deref().unwrap_or("unlabeled")
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                bail!("specify a session: {choices}");
            }
            return Err(error);
        }
        result => result?,
    };
    let Response::Attach(accepted) = response else {
        bail!("unexpected mux attach response");
    };
    Ok(accepted.session.to_string())
}

async fn attach_inner(
    mut client: Arc<MuxClient>,
    session: &str,
    reconnect: Option<MuxReconnect>,
) -> Result<()> {
    if !std::io::IsTerminal::is_terminal(&std::io::stdin())
        || !std::io::IsTerminal::is_terminal(&std::io::stdout())
    {
        bail!("mux attach needs an interactive terminal");
    }
    let (mut cols, mut rows) = terminal::size()?;
    let session = attach_request(&client, session, cols, rows).await?;
    let session = session.as_str();
    let _guard = TerminalGuard::enter()?;
    let mut server_events = client.events();
    let mut snapshots = client.snapshots();
    let mut latest: Option<Snapshot> = None;
    // A fast server can publish the first frame before this receiver is
    // created. Consume any already-current frame explicitly; otherwise an idle
    // session would never produce a later version for changed() to observe.
    if let Some(snapshot) = snapshots.borrow_and_update().clone() {
        draw(&snapshot, latest.as_ref(), cols, rows)?;
        latest = Some(snapshot);
    }
    let mut prefix = false;
    let mut resize_settle = None;
    let mut pending_input = Vec::new();
    let mut reconnect_future: Option<MuxReconnectFuture> = None;
    let mut reconnect_started: Option<std::time::Instant> = None;
    let mut reconnect_attempts: Option<Arc<AtomicU64>> = None;
    let mut events = event::EventStream::new();
    let mut reconnect_tick = tokio::time::interval(std::time::Duration::from_secs(1));
    use futures_util::StreamExt as _;
    loop {
        tokio::select! {
            mux_event = server_events.recv() => {
                match mux_event {
                    Ok(event) if event.kind == "mux_disconnected" => {
                        if !begin_reconnect(
                            &reconnect,
                            &mut reconnect_future,
                            &mut reconnect_started,
                            &mut reconnect_attempts,
                            cols,
                            rows,
                            pending_input.len(),
                        )? {
                            bail!("mux server disconnected");
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                        if !begin_reconnect(
                            &reconnect,
                            &mut reconnect_future,
                            &mut reconnect_started,
                            &mut reconnect_attempts,
                            cols,
                            rows,
                            pending_input.len(),
                        )? {
                            bail!("mux server disconnected");
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) | Ok(_) => {}
                }
            }
            reconnected = async {
                if let Some(future) = reconnect_future.as_mut() {
                    future.await
                } else {
                    std::future::pending::<Result<MuxClient>>().await
                }
            } => {
                reconnect_future = None;
                reconnect_started = None;
                reconnect_attempts = None;
                let reconnected = reconnected?;
                client = Arc::new(reconnected);
                match attach_request(&client, session, cols, rows).await {
                    Ok(_) => {
                        server_events = client.events();
                        snapshots = client.snapshots();
                        latest = None;
                        if let Some(snapshot) = snapshots.borrow_and_update().clone() {
                            resize_settle = None;
                            draw(&snapshot, None, cols, rows)?;
                            latest = Some(snapshot);
                        }
                        if let Err(error) =
                            replay_pending_input(&client, &latest, &mut pending_input).await
                        {
                            if disconnect_error(&error)
                                && begin_reconnect(
                                    &reconnect,
                                    &mut reconnect_future,
                                    &mut reconnect_started,
                                    &mut reconnect_attempts,
                                    cols,
                                    rows,
                                    pending_input.len(),
                                )?
                            {
                                continue;
                            }
                            return Err(error);
                        }
                    }
                    Err(error) if disconnect_error(&error) => {
                        if !begin_reconnect(
                            &reconnect,
                            &mut reconnect_future,
                            &mut reconnect_started,
                            &mut reconnect_attempts,
                            cols,
                            rows,
                            pending_input.len(),
                        )? {
                            return Err(error);
                        }
                    }
                    Err(error) => return Err(error),
                }
            }
            changed = snapshots.changed() => {
                if changed.is_err() {
                    break;
                }
                if reconnect_future.is_none()
                    && let Some(snapshot) = snapshots.borrow_and_update().clone()
                {
                    if resize_settle.is_none() {
                        draw(&snapshot, latest.as_ref(), cols, rows)?;
                    } else if viewer_fits(&snapshot, cols, rows) {
                        resize_settle = None;
                        draw(&snapshot, None, cols, rows)?;
                    }
                    latest = Some(snapshot);
                    if let Err(error) =
                        replay_pending_input(&client, &latest, &mut pending_input).await
                    {
                        if disconnect_error(&error)
                            && begin_reconnect(
                                &reconnect,
                                &mut reconnect_future,
                                &mut reconnect_started,
                                &mut reconnect_attempts,
                                cols,
                                rows,
                                pending_input.len(),
                            )?
                        {
                            continue;
                        }
                        return Err(error);
                    }
                }
            }
            () = async {
                if let Some(deadline) = resize_settle {
                    tokio::time::sleep_until(deadline).await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {
                resize_settle = None;
                if reconnect_future.is_none()
                    && let Some(snapshot) = latest.as_ref()
                {
                    draw(snapshot, None, cols, rows)?;
                }
            }
            _ = reconnect_tick.tick(), if reconnect_future.is_some() => {
                draw_reconnecting(
                    cols,
                    rows,
                    reconnect_started
                        .map(|started| started.elapsed())
                        .unwrap_or_default(),
                    pending_input.len(),
                    reconnect_attempt_count(&reconnect_attempts),
                )?;
            }
            key = events.next() => {
                match key {
                    Some(Ok(Event::Key(key))) => {
                        if reconnect_future.is_some() {
                            if prefix {
                                prefix = false;
                                if key.code == KeyCode::Char('d') {
                                    break;
                                }
                                if key.code == KeyCode::Char('u') {
                                    pending_input.clear();
                                    draw_reconnecting(
                                        cols,
                                        rows,
                                        reconnect_started
                                            .map(|started| started.elapsed())
                                            .unwrap_or_default(),
                                        pending_input.len(),
                                        reconnect_attempt_count(&reconnect_attempts),
                                    )?;
                                }
                            } else if key.code == KeyCode::Char('b') && key.modifiers == KeyModifiers::CONTROL {
                                prefix = true;
                            } else if key.code == KeyCode::Char('\\') && key.modifiers == KeyModifiers::CONTROL {
                                break;
                            } else if let Some(bytes) = encode_key(key) {
                                buffer_pending_input(&mut pending_input, &bytes);
                                draw_reconnecting(
                                    cols,
                                    rows,
                                    reconnect_started
                                        .map(|started| started.elapsed())
                                        .unwrap_or_default(),
                                    pending_input.len(),
                                    reconnect_attempt_count(&reconnect_attempts),
                                )?;
                            }
                        } else if prefix {
                            prefix = false;
                            let fits = latest
                                .as_ref()
                                .is_none_or(|snapshot| viewer_fits(snapshot, cols, rows));
                            if !fits && key.code != KeyCode::Char('d') {
                                continue;
                            }
                            match handle_prefix(&client, session, key, &latest).await {
                                Ok(true) => break,
                                Ok(false) => {}
                                Err(error) if disconnect_error(&error) => {
                                    if !begin_reconnect(
                                        &reconnect,
                                        &mut reconnect_future,
                                        &mut reconnect_started,
                                        &mut reconnect_attempts,
                                        cols,
                                        rows,
                                        pending_input.len(),
                                    )? {
                                        return Err(error);
                                    }
                                }
                                Err(error) => return Err(error),
                            }
                        } else if key.code == KeyCode::Char('b') && key.modifiers == KeyModifiers::CONTROL {
                            prefix = true;
                        } else if key.code == KeyCode::Char('\\') && key.modifiers == KeyModifiers::CONTROL {
                            break;
                        } else if let Some(bytes) = encode_key(key)
                            && let Some(pane) = latest
                                .as_ref()
                                .filter(|snapshot| viewer_fits(snapshot, cols, rows))
                                .and_then(focused_pane)
                            && let Err(error) = client.input(&pane, &bytes).await
                        {
                            if disconnect_error(&error)
                                && begin_reconnect(
                                    &reconnect,
                                    &mut reconnect_future,
                                    &mut reconnect_started,
                                    &mut reconnect_attempts,
                                    cols,
                                    rows,
                                    pending_input.len(),
                                )?
                            {
                                continue;
                            }
                            return Err(error);
                        }
                    }
                    Some(Ok(Event::Resize(next_cols, next_rows))) => {
                        let previous_size = (cols, rows);
                        cols = next_cols;
                        rows = next_rows;
                        if reconnect_future.is_some() {
                            resize_settle = None;
                            draw_reconnecting(
                                cols,
                                rows,
                                reconnect_started
                                    .map(|started| started.elapsed())
                                    .unwrap_or_default(),
                                pending_input.len(),
                                reconnect_attempt_count(&reconnect_attempts),
                            )?;
                        } else {
                            if let Some(snapshot) = latest.as_ref() {
                                let was_fit =
                                    viewer_fits(snapshot, previous_size.0, previous_size.1);
                                let fits = viewer_fits(snapshot, cols, rows);
                                if was_fit && !fits {
                                    // A follow-client daemon may shrink the shared viewport after
                                    // the resize request below. Wait briefly for that frame; a
                                    // pinned daemon will send none, so keep the pause bounded.
                                    resize_settle = Some(
                                        tokio::time::Instant::now()
                                            + std::time::Duration::from_millis(150),
                                    );
                                } else {
                                    resize_settle = None;
                                    draw(snapshot, None, cols, rows)?;
                                }
                            }
                            let client = Arc::clone(&client);
                            let session = session.to_owned();
                            tokio::spawn(async move {
                                let _ = client
                                    .request(Request::AttachResize {
                                        session,
                                        rows: rows.saturating_sub(1).max(1),
                                        cols,
                                    })
                                    .await;
                            });
                        }
                    }
                    Some(Ok(Event::Paste(text))) => {
                        if reconnect_future.is_some() {
                            buffer_pending_input(&mut pending_input, text.as_bytes());
                            draw_reconnecting(
                                cols,
                                rows,
                                reconnect_started
                                    .map(|started| started.elapsed())
                                    .unwrap_or_default(),
                                pending_input.len(),
                                reconnect_attempt_count(&reconnect_attempts),
                            )?;
                        } else if let Some(pane) = latest
                            .as_ref()
                            .filter(|snapshot| viewer_fits(snapshot, cols, rows))
                            .and_then(focused_pane)
                            && let Err(error) = client.input(&pane, text.as_bytes()).await
                        {
                            if disconnect_error(&error)
                                && begin_reconnect(
                                    &reconnect,
                                    &mut reconnect_future,
                                    &mut reconnect_started,
                                    &mut reconnect_attempts,
                                    cols,
                                    rows,
                                    pending_input.len(),
                                )?
                            {
                                continue;
                            }
                            return Err(error);
                        }
                    }
                    Some(Err(_)) | None => break,
                    _ => {}
                }
            }
        }
    }
    let _ = client.detach().await;
    Ok(())
}

fn begin_reconnect(
    reconnect: &Option<MuxReconnect>,
    reconnect_future: &mut Option<MuxReconnectFuture>,
    reconnect_started: &mut Option<std::time::Instant>,
    reconnect_attempts: &mut Option<Arc<AtomicU64>>,
    cols: u16,
    rows: u16,
    buffered_input: usize,
) -> Result<bool> {
    if reconnect_future.is_some() {
        return Ok(true);
    }
    let Some(reconnect) = reconnect else {
        return Ok(false);
    };
    *reconnect_started = Some(std::time::Instant::now());
    draw_reconnecting(cols, rows, std::time::Duration::ZERO, buffered_input, 0)?;
    let attempts = Arc::new(AtomicU64::new(0));
    *reconnect_future = Some(reconnect(Arc::clone(&attempts)));
    *reconnect_attempts = Some(attempts);
    Ok(true)
}

fn reconnect_attempt_count(attempts: &Option<Arc<AtomicU64>>) -> u64 {
    attempts
        .as_ref()
        .map(|attempts| attempts.load(Ordering::Relaxed))
        .unwrap_or(0)
}

fn disconnect_error(error: &eyre::Error) -> bool {
    let message = format!("{error:?}").to_ascii_lowercase();
    [
        "mux server disconnected",
        "mux response task stopped",
        "broken pipe",
        "connection reset",
        "connection refused",
    ]
    .iter()
    .any(|needle| message.contains(needle))
}

fn draw_reconnecting(
    cols: u16,
    rows: u16,
    elapsed: std::time::Duration,
    buffered_input: usize,
    attempts: u64,
) -> Result<()> {
    let mut out = std::io::stdout().lock();
    write_move(&mut out, 0, rows.saturating_sub(1))?;
    out.write_all(b"\x1b[?25l\x1b[7m\x1b[2K")?;
    let input_state = if buffered_input == 0 {
        "typeahead on".to_owned()
    } else if buffered_input >= PENDING_INPUT_LIMIT {
        "input buffer full".to_owned()
    } else {
        format!("{buffered_input}B typeahead")
    };
    let attempt_state = if attempts == 0 {
        "connecting".to_owned()
    } else {
        format!("try {attempts}")
    };
    let status = format!(
        " mux reconnecting {}s | {attempt_state} | {input_state} | ^B d detach  ^B u clear ",
        elapsed.as_secs()
    );
    out.write_all(clip_display_width(&status, cols).as_bytes())?;
    out.write_all(b"\x1b[m")?;
    out.flush()?;
    Ok(())
}

fn focused_pane(snapshot: &Snapshot) -> Option<crate::model::PaneId> {
    snapshot
        .panes
        .iter()
        .find(|pane| pane.focused)
        .map(|pane| pane.id.clone())
        .or_else(|| snapshot.panes.first().map(|pane| pane.id.clone()))
}

async fn handle_prefix(
    client: &Arc<MuxClient>,
    session: &str,
    key: KeyEvent,
    latest: &Option<Snapshot>,
) -> Result<bool> {
    match key.code {
        KeyCode::Char('d') => return Ok(true),
        KeyCode::Char('c') => {
            client
                .request(Request::CreatePane {
                    session: Some(session.to_owned()),
                    window: None,
                    anchor: None,
                    direction: None,
                    ratio: 50,
                    new_window: true,
                    focus: true,
                    spawn: SpawnRequest {
                        argv: Vec::new(),
                        cwd: None,
                        keep_open: false,
                        resume: false,
                        shell: None,
                        shell_none: false,
                        interactive: false,
                        env: Vec::new(),
                        label: None,
                        scrollback: None,
                        rows: None,
                        cols: None,
                        stream_output: false,
                    },
                })
                .await?;
        }
        KeyCode::Char('n') => focus(client, session, "next").await?,
        KeyCode::Char('p') => focus(client, session, "prev").await?,
        KeyCode::Right => focus_direction(client, session, "right", Some("next")).await?,
        KeyCode::Left => focus_direction(client, session, "left", Some("prev")).await?,
        KeyCode::Up => focus_direction(client, session, "up", None).await?,
        KeyCode::Down => focus_direction(client, session, "down", None).await?,
        KeyCode::Char(';') => focus(client, session, "last-pane").await?,
        KeyCode::Char('z') => {
            client
                .request(Request::Zoom {
                    session: Some(session.to_owned()),
                    pane: None,
                    on: None,
                })
                .await?;
        }
        KeyCode::Char('x') => {
            if let Some(pane) = latest.as_ref().and_then(focused_pane) {
                client
                    .request(Request::ClosePanes {
                        targets: vec![pane.to_string()],
                        session: Some(session.to_owned()),
                    })
                    .await?;
            }
        }
        KeyCode::Char(ch) if ch.is_ascii_digit() && ch != '0' => {
            focus(client, session, &ch.to_string()).await?;
        }
        _ => {}
    }
    Ok(false)
}

async fn focus_direction(
    client: &Arc<MuxClient>,
    session: &str,
    direction: &str,
    fallback: Option<&str>,
) -> Result<()> {
    let namespaced = format!("direction:{direction}");
    match focus(client, session, &namespaced).await {
        Err(error) if error.to_string().starts_with("pane not found:") => {
            if let Some(fallback) = fallback {
                focus(client, session, fallback).await
            } else {
                Ok(())
            }
        }
        result => result,
    }
}

async fn focus(client: &Arc<MuxClient>, session: &str, target: &str) -> Result<()> {
    client
        .request(Request::Focus {
            session: Some(session.to_owned()),
            target: target.to_owned(),
        })
        .await?;
    Ok(())
}

fn viewer_fits(snapshot: &Snapshot, cols: u16, rows: u16) -> bool {
    snapshot.cols <= cols && snapshot.rows < rows
}

fn draw(snapshot: &Snapshot, previous: Option<&Snapshot>, cols: u16, rows: u16) -> Result<()> {
    let frame = if viewer_fits(snapshot, cols, rows) {
        render_frame(
            snapshot,
            previous.filter(|previous| viewer_fits(previous, cols, rows)),
        )?
    } else {
        if previous.is_some_and(|previous| {
            !viewer_fits(previous, cols, rows)
                && (previous.cols, previous.rows) == (snapshot.cols, snapshot.rows)
        }) {
            return Ok(());
        }
        let required_rows = u32::from(snapshot.rows) + 1;
        let message = format!(
            "Enlarge terminal to {}x{} or detach (Ctrl+B, d)",
            snapshot.cols, required_rows
        );
        let mut frame = b"\x1b[?25l\x1b[2J\x1b[H".to_vec();
        frame.extend_from_slice(clip_display_width(&message, cols).as_bytes());
        frame
    };
    let mut out = std::io::stdout().lock();
    out.write_all(&frame)?;
    out.flush()?;
    Ok(())
}

fn clip_display_width(text: &str, width: u16) -> String {
    let mut clipped = String::new();
    let mut used = 0_usize;
    let width = usize::from(width);
    for ch in text.chars() {
        let ch_width = UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + ch_width > width {
            break;
        }
        clipped.push(ch);
        used += ch_width;
    }
    clipped
}

fn render_frame(snapshot: &Snapshot, previous: Option<&Snapshot>) -> std::io::Result<Vec<u8>> {
    let structural_change = previous.is_none_or(|previous| {
        previous.cols != snapshot.cols
            || previous.rows != snapshot.rows
            || previous.panes.len() != snapshot.panes.len()
            || previous
                .panes
                .iter()
                .zip(&snapshot.panes)
                .any(|(old, new)| old.id != new.id || old.rect != new.rect)
    });
    let capacity = snapshot
        .panes
        .iter()
        .flat_map(|pane| &pane.rows)
        .map(bytes::Bytes::len)
        .sum::<usize>()
        + 1024;
    let mut out = Vec::with_capacity(capacity);
    out.write_all(b"\x1b[?25l")?;
    if structural_change {
        out.write_all(b"\x1b[2J")?;
    }
    for (pane_index, pane) in snapshot.panes.iter().enumerate() {
        if pane.rect.is_empty() {
            continue;
        }
        let previous_pane = if structural_change {
            None
        } else {
            previous.and_then(|previous| previous.panes.get(pane_index))
        };
        for row in 0..pane.rect.rows {
            let bytes = pane.rows.get(usize::from(row));
            let unchanged = !structural_change
                && previous_pane
                    .is_some_and(|previous| previous.rows.get(usize::from(row)) == bytes);
            if unchanged {
                continue;
            }
            let y = pane.rect.y + row;
            write_move(&mut out, pane.rect.x, y)?;
            out.write_all(b"\x1b[K")?;
            if let Some(bytes) = bytes {
                out.write_all(bytes)?;
            }
        }
    }
    draw_dividers(&mut out, snapshot)?;
    let status_y = snapshot.rows;
    write_move(&mut out, 0, status_y)?;
    out.write_all(b"\x1b[7m\x1b[2K")?;
    let locked = snapshot
        .panes
        .iter()
        .find(|pane| pane.focused)
        .is_some_and(|pane| pane.input_locked);
    let status = format!(
        " {} / {}{}  |  Ctrl-B d detach  c window  n/p pane  z zoom  x close ",
        snapshot.session_label,
        snapshot.window_label,
        if locked { "  LOCKED" } else { "" }
    );
    out.write_all(clip_display_width(&status, snapshot.cols).as_bytes())?;
    out.write_all(b"\x1b[m")?;
    if let Some(pane) = snapshot
        .panes
        .iter()
        .find(|pane| pane.focused && pane.cursor_visible)
        && !pane.rect.is_empty()
        && pane.cursor_row < pane.rect.rows
        && pane.cursor_col < pane.rect.cols
    {
        write_move(
            &mut out,
            pane.rect.x + pane.cursor_col,
            pane.rect.y + pane.cursor_row,
        )?;
        out.write_all(b"\x1b[?25h")?;
    }
    Ok(out)
}

fn write_move(out: &mut impl std::io::Write, x: u16, y: u16) -> std::io::Result<()> {
    write!(out, "\x1b[{};{}H", y + 1, x + 1)
}

fn overlapping(start_a: u16, len_a: u16, start_b: u16, len_b: u16) -> bool {
    start_a < start_b + len_b && start_b < start_a + len_a
}

fn draw_dividers(out: &mut impl std::io::Write, snapshot: &Snapshot) -> std::io::Result<()> {
    for pane in &snapshot.panes {
        if pane.rect.is_empty() {
            continue;
        }
        let x_divider = pane.rect.x + pane.rect.cols;
        if x_divider < snapshot.cols
            && snapshot.panes.iter().any(|other| {
                other.rect.x == x_divider + 1
                    && overlapping(pane.rect.y, pane.rect.rows, other.rect.y, other.rect.rows)
            })
        {
            for row in 0..pane.rect.rows {
                write_move(out, x_divider, pane.rect.y + row)?;
                out.write_all("│".as_bytes())?;
            }
        }
        let y_divider = pane.rect.y + pane.rect.rows;
        if y_divider < snapshot.rows
            && snapshot.panes.iter().any(|other| {
                other.rect.y == y_divider + 1
                    && overlapping(pane.rect.x, pane.rect.cols, other.rect.x, other.rect.cols)
            })
        {
            write_move(out, pane.rect.x, y_divider)?;
            for _ in 0..pane.rect.cols {
                out.write_all("─".as_bytes())?;
            }
        }
    }
    Ok(())
}

pub fn encode_key(key: KeyEvent) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    if key.modifiers.contains(KeyModifiers::ALT) {
        out.push(0x1b);
    }
    match key.code {
        KeyCode::Char(ch) => {
            if key.modifiers.contains(KeyModifiers::CONTROL) {
                let lower = ch.to_ascii_lowercase();
                match lower {
                    'a'..='z' => out.push(lower as u8 - b'a' + 1),
                    '[' => out.push(0x1b),
                    '\\' => out.push(0x1c),
                    ']' => out.push(0x1d),
                    '^' => out.push(0x1e),
                    '_' => out.push(0x1f),
                    ' ' => out.push(0),
                    _ => return None,
                }
            } else {
                let mut bytes = [0_u8; 4];
                out.extend_from_slice(ch.encode_utf8(&mut bytes).as_bytes());
            }
        }
        KeyCode::Enter => out.push(b'\r'),
        KeyCode::Backspace => out.push(0x7f),
        KeyCode::Tab => out.push(b'\t'),
        KeyCode::BackTab => out.extend_from_slice(b"\x1b[Z"),
        KeyCode::Esc => out.push(0x1b),
        KeyCode::Up => out.extend_from_slice(b"\x1b[A"),
        KeyCode::Down => out.extend_from_slice(b"\x1b[B"),
        KeyCode::Right => out.extend_from_slice(b"\x1b[C"),
        KeyCode::Left => out.extend_from_slice(b"\x1b[D"),
        KeyCode::Home => out.extend_from_slice(b"\x1b[H"),
        KeyCode::End => out.extend_from_slice(b"\x1b[F"),
        KeyCode::Delete => out.extend_from_slice(b"\x1b[3~"),
        KeyCode::Insert => out.extend_from_slice(b"\x1b[2~"),
        KeyCode::PageUp => out.extend_from_slice(b"\x1b[5~"),
        KeyCode::PageDown => out.extend_from_slice(b"\x1b[6~"),
        KeyCode::F(1) => out.extend_from_slice(b"\x1bOP"),
        KeyCode::F(2) => out.extend_from_slice(b"\x1bOQ"),
        KeyCode::F(3) => out.extend_from_slice(b"\x1bOR"),
        KeyCode::F(4) => out.extend_from_slice(b"\x1bOS"),
        KeyCode::F(n @ 5..=12) => out.extend_from_slice(format!("\x1b[{}~", n + 7).as_bytes()),
        _ => return None,
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{PaneStatus, Rect};

    fn snapshot(row_zero: &str) -> Snapshot {
        let pane_id = crate::model::PaneId::new();
        Snapshot {
            revision: 1,
            cols: 80,
            rows: 24,
            session_label: "session".into(),
            window_label: "window".into(),
            panes: vec![crate::render::SnapshotPane {
                id: pane_id,
                rect: Rect {
                    x: 0,
                    y: 0,
                    cols: 80,
                    rows: 24,
                },
                focused: true,
                status: PaneStatus::Running,
                cursor_row: 0,
                cursor_col: 0,
                cursor_visible: true,
                input_locked: false,
                rows: vec![
                    bytes::Bytes::copy_from_slice(row_zero.as_bytes()),
                    bytes::Bytes::copy_from_slice(b"stable"),
                ],
            }],
        }
    }

    #[test]
    fn shared_viewport_reserves_one_row_for_status() {
        let frame = snapshot("example");
        assert!(viewer_fits(&frame, 80, 25));
        assert!(!viewer_fits(&frame, 79, 25));
        assert!(!viewer_fits(&frame, 80, 24));
    }

    #[test]
    fn status_text_clips_to_display_width() {
        assert_eq!(clip_display_width("abcdef", 4), "abcd");
        assert_eq!(clip_display_width("a漢字", 2), "a");
        assert_eq!(clip_display_width("a漢字", 3), "a漢");
    }

    #[test]
    fn repeat_frames_only_repaint_changed_rows() {
        let before = snapshot("first");
        let mut after = snapshot("second");
        after.panes[0].id = before.panes[0].id.clone();
        let first = render_frame(&before, None).unwrap();
        let second = render_frame(&after, Some(&before)).unwrap();
        let clear_count = |frame: &[u8]| String::from_utf8_lossy(frame).matches("\x1b[K").count();
        assert_eq!(clear_count(&first), 24);
        assert_eq!(clear_count(&second), 1);
        assert!(!String::from_utf8_lossy(&second).contains("stable"));
        assert!(String::from_utf8_lossy(&second).contains("second"));
    }

    #[test]
    fn layout_changes_force_a_full_repaint() {
        let before = snapshot("first");
        let mut after = snapshot("first");
        after.panes[0].id = before.panes[0].id.clone();
        after.panes[0].rect.cols = 40;
        let frame = render_frame(&after, Some(&before)).unwrap();
        assert!(frame.windows(4).any(|bytes| bytes == b"\x1b[2J"));
    }
}
