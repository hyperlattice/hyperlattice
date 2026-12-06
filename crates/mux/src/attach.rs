use crate::client::MuxClient;
use crate::render::{Snapshot, decode_snapshot};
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
    let response = client
        .request(Request::Attach {
            session: session.to_owned(),
            rows: workspace_rows,
            cols,
        })
        .await?;
    let Response::Attach(_) = response else {
        bail!("unexpected mux attach response");
    };
    let _guard = TerminalGuard::enter()?;
    let mut snapshots = client.snapshots();
    let mut latest: Option<Snapshot> = None;
    // A fast server can publish the first frame before this receiver is
    // created. Consume any already-current frame explicitly; otherwise an idle
    // session would never produce a later version for changed() to observe.
    if let Some(payload) = snapshots.borrow_and_update().clone()
        && let Some(snapshot) = decode_snapshot(&payload)
    {
        draw(&snapshot, None)?;
        latest = Some(snapshot);
    }
    let mut prefix = false;
    let mut events = event::EventStream::new();
    use futures_util::StreamExt as _;
    loop {
        tokio::select! {
            changed = snapshots.changed() => {
                if changed.is_err() {
                    break;
                }
                let payload = snapshots.borrow_and_update().clone();
                if let Some(payload) = payload
                    && let Some(snapshot) = decode_snapshot(&payload) {
                        draw(&snapshot, latest.as_ref())?;
                        latest = Some(snapshot);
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
                    },
                })
                .await?;
        }
        KeyCode::Char('n') | KeyCode::Right => focus(client, session, "next").await?,
        KeyCode::Char('p') | KeyCode::Left => focus(client, session, "prev").await?,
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
    let mut out = std::io::stdout().lock();
    draw_to(&mut out, snapshot, previous)?;
    out.flush()?;
    Ok(())
}

fn draw_to(
    out: &mut impl std::io::Write,
    snapshot: &Snapshot,
    previous: Option<&Snapshot>,
) -> Result<()> {
    out.write_all(b"\x1b[?25l")?;
    for pane in &snapshot.panes {
        if pane.rect.is_empty() {
            continue;
        }
        let previous_pane = previous.and_then(|previous| {
            previous
                .panes
                .iter()
                .find(|candidate| candidate.id == pane.id && candidate.rect == pane.rect)
        });
        for row in 0..pane.rect.rows {
            let row_index = usize::from(row);
            if previous_pane
                .is_some_and(|previous| previous.rows.get(row_index) == pane.rows.get(row_index))
            {
                continue;
            }
            let y = pane.rect.y + row;
            write_move(out, pane.rect.x, y)?;
            out.write_all(b"\x1b[K")?;
            if let Some(bytes) = pane.rows.get(row_index) {
                out.write_all(bytes)?;
            }
        }
    }
    draw_dividers(out, snapshot)?;
    let status_y = snapshot.rows;
    write_move(out, 0, status_y)?;
    out.write_all(b"\x1b[7m\x1b[2K")?;
    let status = format!(
        " {} / {}  |  Ctrl-B d detach  c window  n/p pane  z zoom  x close ",
        snapshot.session_label, snapshot.window_label
    );
    out.write_all(status.as_bytes())?;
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
            out,
            pane.rect.x + pane.cursor_col,
            pane.rect.y + pane.cursor_row,
        )?;
        out.write_all(b"\x1b[?25h")?;
    }
    out.flush()?;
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
    use super::draw_to;
    use crate::model::{PaneStatus, Rect};
    use crate::render::{Snapshot, SnapshotPane};
    use bytes::Bytes;

    fn snapshot_with_row(row: &[u8]) -> Snapshot {
        Snapshot {
            revision: 1,
            cols: 20,
            rows: 2,
            session_label: "session".into(),
            window_label: "window".into(),
            panes: vec![SnapshotPane {
                id: "pane:test".parse().unwrap(),
                rect: Rect {
                    x: 0,
                    y: 0,
                    cols: 20,
                    rows: 2,
                },
                focused: true,
                status: PaneStatus::Running,
                cursor_row: 0,
                cursor_col: 0,
                cursor_visible: false,
                rows: vec![Bytes::copy_from_slice(row), Bytes::from_static(b"static")],
            }],
        }
    }

    #[test]
    fn redraw_skips_unchanged_rows() {
        let previous = snapshot_with_row(b"alpha");
        let next = snapshot_with_row(b"alpha");
        let mut out = Vec::new();

        draw_to(&mut out, &next, Some(&previous)).unwrap();

        assert!(!out.windows(5).any(|window| window == b"alpha"));
        assert!(!out.windows(6).any(|window| window == b"static"));
    }

    #[test]
    fn redraw_writes_changed_rows_only() {
        let previous = snapshot_with_row(b"alpha");
        let next = snapshot_with_row(b"beta");
        let mut out = Vec::new();

        draw_to(&mut out, &next, Some(&previous)).unwrap();

        assert!(out.windows(4).any(|window| window == b"beta"));
        assert!(!out.windows(5).any(|window| window == b"alpha"));
        assert!(!out.windows(6).any(|window| window == b"static"));
    }
}
