use crate::client::MuxClient;
use crate::render::{
    Snapshot, SnapshotFrame, apply_snapshot_delta_in_place, decode_snapshot_frame,
};
use crate::wire::{Request, Response, SpawnRequest};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use crossterm::{cursor, event, execute, terminal};
use eyre::{Result, bail};
use std::io::Write as _;
use std::sync::Arc;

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
    if !std::io::IsTerminal::is_terminal(&std::io::stdin())
        || !std::io::IsTerminal::is_terminal(&std::io::stdout())
    {
        bail!("mux attach needs an interactive terminal");
    }
    let (cols, rows) = terminal::size()?;
    let workspace_rows = rows.saturating_sub(1).max(1);
    let snapshot_client = Arc::new(client.connect_snapshot_like().await?);
    let mut snapshots = snapshot_client.take_snapshots()?;
    let response = snapshot_client
        .request(Request::Attach {
            session: session.to_owned(),
            rows: workspace_rows,
            cols,
            snapshot_deltas: true,
        })
        .await?;
    let Response::Attach(_) = response else {
        bail!("unexpected mux attach response");
    };
    let _guard = TerminalGuard::enter()?;
    let mut latest: Option<Snapshot> = None;
    let mut prefix = false;
    let mut events = event::EventStream::new();
    use futures_util::StreamExt as _;
    loop {
        tokio::select! {
            frame = snapshots.recv() => {
                let Some(payload) = frame else {
                    break;
                };
                match decode_snapshot_frame(&payload) {
                    Some(SnapshotFrame::Full(snapshot)) => {
                        draw(&snapshot, latest.as_ref())?;
                        latest = Some(snapshot);
                    }
                    Some(SnapshotFrame::Delta(delta)) => {
                        let mut redraw_status = false;
                        let applied = latest.as_mut().is_some_and(|base| {
                            let labels_changed = base.session_label != delta.session_label
                                || base.window_label != delta.window_label;
                            let locked_before = focused_input_locked(base);
                            if !apply_snapshot_delta_in_place(base, &delta) {
                                return false;
                            }
                            redraw_status =
                                labels_changed || locked_before != focused_input_locked(base);
                            true
                        });
                        if applied
                            && let Some(snapshot) = latest.as_ref()
                        {
                            draw_delta(snapshot, &delta, redraw_status)?;
                        }
                    }
                    None => {}
                }
            }
            key = events.next() => {
                match key {
                    Some(Ok(Event::Key(key))) => {
                        if prefix {
                            prefix = false;
                            if handle_prefix(&client, session, key, &latest).await? {
                                break;
                            }
                        } else if key.code == KeyCode::Char('b') && key.modifiers == KeyModifiers::CONTROL {
                            prefix = true;
                        } else if key.code == KeyCode::Char('\\') && key.modifiers == KeyModifiers::CONTROL {
                            break;
                        } else if let Some(bytes) = encode_key(key)
                            && let Some(pane) = latest.as_ref().and_then(focused_pane)
                        {
                            client.input(&pane, &bytes).await?;
                        }
                    }
                    Some(Ok(Event::Resize(cols, rows))) => {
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
                    Some(Ok(Event::Paste(text))) => {
                        if let Some(pane) = latest.as_ref().and_then(focused_pane) {
                            client.input(&pane, text.as_bytes()).await?;
                        }
                    }
                    Some(Err(_)) | None => break,
                    _ => {}
                }
            }
        }
    }
    let _ = snapshot_client.detach().await;
    let _ = client.detach().await;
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
                        shell: None,
                        shell_none: false,
                        interactive: false,
                        env: Vec::new(),
                        label: None,
                        scrollback: None,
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

fn draw(snapshot: &Snapshot, previous: Option<&Snapshot>) -> Result<()> {
    let frame = render_frame(snapshot, previous)?;
    let mut out = std::io::stdout().lock();
    out.write_all(&frame)?;
    out.flush()?;
    Ok(())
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
    draw_chrome(&mut out, snapshot)?;
    Ok(out)
}

fn draw_delta(
    snapshot: &Snapshot,
    delta: &crate::render::SnapshotDelta,
    redraw_status: bool,
) -> Result<()> {
    let frame = render_frame_delta(snapshot, delta, redraw_status)?;
    let mut out = std::io::stdout().lock();
    out.write_all(&frame)?;
    out.flush()?;
    Ok(())
}

fn render_frame_delta(
    snapshot: &Snapshot,
    delta: &crate::render::SnapshotDelta,
    redraw_status: bool,
) -> std::io::Result<Vec<u8>> {
    let capacity = delta
        .panes
        .iter()
        .flat_map(|pane| &pane.rows)
        .map(|(_, row)| row.len())
        .sum::<usize>()
        + 1024;
    let mut out = Vec::with_capacity(capacity);
    out.write_all(b"\x1b[?25l")?;
    for pane_delta in &delta.panes {
        let Some(pane) = snapshot.panes.get(usize::from(pane_delta.pane_index)) else {
            continue;
        };
        if pane.rect.is_empty() {
            continue;
        }
        for (row, _) in &pane_delta.rows {
            if *row >= pane.rect.rows {
                continue;
            }
            let y = pane.rect.y + *row;
            write_move(&mut out, pane.rect.x, y)?;
            out.write_all(b"\x1b[K")?;
            if let Some(bytes) = pane.rows.get(usize::from(*row)) {
                out.write_all(bytes)?;
            }
        }
    }
    if redraw_status {
        draw_status(&mut out, snapshot)?;
    }
    draw_cursor(&mut out, snapshot)?;
    Ok(out)
}

fn draw_chrome(out: &mut Vec<u8>, snapshot: &Snapshot) -> std::io::Result<()> {
    draw_dividers(out, snapshot)?;
    draw_status(out, snapshot)?;
    draw_cursor(out, snapshot)
}

fn focused_input_locked(snapshot: &Snapshot) -> bool {
    snapshot
        .panes
        .iter()
        .find(|pane| pane.focused)
        .is_some_and(|pane| pane.input_locked)
}

fn fit_status(status: &str, cols: u16) -> String {
    let mut fitted = String::new();
    let mut width = 0_usize;
    for ch in status.chars() {
        let ch_width = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        if width + ch_width > usize::from(cols) {
            break;
        }
        width += ch_width;
        fitted.push(ch);
    }
    fitted
}

fn draw_status(out: &mut Vec<u8>, snapshot: &Snapshot) -> std::io::Result<()> {
    let status_y = snapshot.rows;
    write_move(out, 0, status_y)?;
    out.write_all(b"\x1b[7m\x1b[2K")?;
    let locked = focused_input_locked(snapshot);
    let status = format!(
        " {} / {}{}  |  Ctrl-B d detach  c window  n/p pane  z zoom  x close ",
        snapshot.session_label,
        snapshot.window_label,
        if locked { "  LOCKED" } else { "" }
    );
    out.write_all(fit_status(&status, snapshot.cols).as_bytes())?;
    out.write_all(b"\x1b[m")?;
    Ok(())
}

fn draw_cursor(out: &mut Vec<u8>, snapshot: &Snapshot) -> std::io::Result<()> {
    if let Some(pane) = snapshot
        .panes
        .iter()
        .find(|pane| pane.focused && pane.cursor_visible)
        && !pane.rect.is_empty()
        && pane.cursor_row < pane.rect.rows
        && pane.cursor_col < pane.rect.cols
    {
        write_move(
            out,
            pane.rect.x + pane.cursor_col,
            pane.rect.y + pane.cursor_row,
        )?;
        out.write_all(b"\x1b[?25h")?;
    }
    Ok(())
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
                row_revision: 0,
                rows: vec![
                    bytes::Bytes::copy_from_slice(row_zero.as_bytes()),
                    bytes::Bytes::copy_from_slice(b"stable"),
                ],
            }],
        }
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
    fn delta_frames_repaint_only_delta_rows() {
        let before = snapshot("first");
        let mut after = snapshot("second");
        after.revision = 2;
        after.panes[0].id = before.panes[0].id.clone();
        after.panes[0].row_revision = 1;
        let encoded = crate::render::encode_snapshot_delta(&before, &after).unwrap();
        let SnapshotFrame::Delta(delta) = crate::render::decode_snapshot_frame(&encoded).unwrap()
        else {
            panic!("expected delta snapshot");
        };
        let mut in_place = before.clone();
        assert!(apply_snapshot_delta_in_place(&mut in_place, &delta));
        let frame = render_frame_delta(&in_place, &delta, false).unwrap();
        let text = String::from_utf8_lossy(&frame);
        assert!(text.contains("second"));
        assert!(!text.contains("stable"));
        assert_eq!(text.matches("\x1b[K").count(), 1);
        assert!(!text.contains("Ctrl-B"));
    }

    #[test]
    fn status_text_is_truncated_to_terminal_width() {
        assert_eq!(fit_status("session/window", 7), "session");
        assert_eq!(fit_status("abＣd", 3), "ab");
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
