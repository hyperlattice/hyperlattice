use crate::client::MuxClient;
use crate::model::{PaneId, PaneStatus, Rect};
use crate::render::{Snapshot, decode_snapshot};
use crate::wire::{Request, Response, SpawnRequest};
use crossterm::event::{
    DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyModifiers, MouseButton,
    MouseEvent, MouseEventKind,
};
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
        let _ = write_host_mouse_capture(HostMouseCapture::Off);
        let _ = execute!(
            std::io::stdout(),
            cursor::Show,
            terminal::LeaveAlternateScreen
        );
        let _ = terminal::disable_raw_mode();
    }
}

#[derive(Clone)]
struct MouseTarget {
    id: PaneId,
    rect: Rect,
    focused: bool,
    mode: vt100::MouseProtocolMode,
    encoding: vt100::MouseProtocolEncoding,
    terminal_cols: u16,
    terminal_rows: u16,
}

fn mouse_target(pane: &crate::render::SnapshotPane) -> MouseTarget {
    MouseTarget {
        id: pane.id.clone(),
        rect: pane.rect,
        focused: pane.focused,
        mode: pane.mouse_mode,
        encoding: pane.mouse_encoding,
        terminal_cols: pane.terminal_cols,
        terminal_rows: pane.terminal_rows,
    }
}

fn pane_at(snapshot: &Snapshot, column: u16, row: u16) -> Option<MouseTarget> {
    snapshot
        .panes
        .iter()
        .find(|pane| {
            !pane.rect.is_empty()
                && column >= pane.rect.x
                && u32::from(column) < u32::from(pane.rect.x) + u32::from(pane.rect.cols)
                && row >= pane.rect.y
                && u32::from(row) < u32::from(pane.rect.y) + u32::from(pane.rect.rows)
        })
        .map(mouse_target)
}

fn refresh_mouse_target(snapshot: &Snapshot, target: &MouseTarget) -> Option<MouseTarget> {
    snapshot
        .panes
        .iter()
        .find(|pane| pane.id == target.id)
        .map(mouse_target)
        .filter(|pane| pane.mode != vt100::MouseProtocolMode::None)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum HostMouseCapture {
    Off,
    Buttons,
    Drag,
    AnyMotion,
}

fn desired_mouse_capture(snapshot: &Snapshot) -> HostMouseCapture {
    let mut capture = HostMouseCapture::Off;
    for pane in &snapshot.panes {
        if pane.rect.is_empty() || pane.status != PaneStatus::Running {
            continue;
        }
        let needed = match pane.mouse_mode {
            vt100::MouseProtocolMode::None => HostMouseCapture::Off,
            vt100::MouseProtocolMode::Press | vt100::MouseProtocolMode::PressRelease => {
                HostMouseCapture::Buttons
            }
            vt100::MouseProtocolMode::ButtonMotion => HostMouseCapture::Drag,
            vt100::MouseProtocolMode::AnyMotion => HostMouseCapture::AnyMotion,
        };
        capture = match (capture, needed) {
            (HostMouseCapture::AnyMotion, _) | (_, HostMouseCapture::AnyMotion) => {
                HostMouseCapture::AnyMotion
            }
            (HostMouseCapture::Drag, _) | (_, HostMouseCapture::Drag) => HostMouseCapture::Drag,
            (HostMouseCapture::Buttons, _) | (_, HostMouseCapture::Buttons) => {
                HostMouseCapture::Buttons
            }
            (HostMouseCapture::Off, HostMouseCapture::Off) => HostMouseCapture::Off,
        };
    }
    capture
}

fn write_host_mouse_capture(capture: HostMouseCapture) -> std::io::Result<()> {
    if cfg!(windows) {
        if capture == HostMouseCapture::Off {
            execute!(std::io::stdout(), DisableMouseCapture)?;
        } else {
            execute!(std::io::stdout(), EnableMouseCapture)?;
        }
        return Ok(());
    }
    let sequence = match capture {
        HostMouseCapture::Off => "\x1b[?1006l\x1b[?1015l\x1b[?1003l\x1b[?1002l\x1b[?1000l",
        HostMouseCapture::Buttons => "\x1b[?1003l\x1b[?1002l\x1b[?1000h\x1b[?1006h",
        HostMouseCapture::Drag => "\x1b[?1003l\x1b[?1000h\x1b[?1002h\x1b[?1006h",
        HostMouseCapture::AnyMotion => "\x1b[?1002l\x1b[?1000h\x1b[?1003h\x1b[?1006h",
    };
    let mut out = std::io::stdout().lock();
    out.write_all(sequence.as_bytes())?;
    out.flush()
}

fn sync_mouse_capture(snapshot: &Snapshot, enabled: HostMouseCapture) -> Result<HostMouseCapture> {
    let needed = desired_mouse_capture(snapshot);
    if needed != enabled {
        write_host_mouse_capture(needed)?;
    }
    Ok(needed)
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
    let mut mouse_capture = HostMouseCapture::Off;
    if let Some(payload) = snapshots.borrow_and_update().clone()
        && let Some(snapshot) = decode_snapshot(&payload)
    {
        mouse_capture = sync_mouse_capture(&snapshot, mouse_capture)?;
        draw(&snapshot)?;
        latest = Some(snapshot);
    }
    let mut prefix = false;
    let mut mouse_buttons = std::collections::HashMap::<MouseButton, MouseTarget>::new();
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
                        mouse_capture = sync_mouse_capture(&snapshot, mouse_capture)?;
                        draw(&snapshot)?;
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
                    Some(Ok(Event::Mouse(mouse))) => {
                        let direct = latest
                            .as_ref()
                            .and_then(|snapshot| pane_at(snapshot, mouse.column, mouse.row));
                        let button = match mouse.kind {
                            MouseEventKind::Down(button)
                            | MouseEventKind::Drag(button)
                            | MouseEventKind::Up(button) => Some(button),
                            _ => None,
                        };
                        let dragging = matches!(
                            mouse.kind,
                            MouseEventKind::Drag(_) | MouseEventKind::Up(_)
                        );
                        let capture_button = button.and_then(|button| {
                            if mouse_buttons.contains_key(&button) {
                                Some(button)
                            } else if matches!(mouse.kind, MouseEventKind::Up(_))
                                && mouse_buttons.len() == 1
                            {
                                // Legacy mouse input reports every release as a left-button
                                // release. Use the only active capture for that release.
                                mouse_buttons.keys().next().copied()
                            } else {
                                None
                            }
                        });
                        let captured = dragging && capture_button.is_some();
                        let target = if dragging {
                            capture_button
                                .and_then(|button| mouse_buttons.get(&button).cloned())
                                .and_then(|active| {
                                    latest
                                        .as_ref()
                                        .and_then(|snapshot| refresh_mouse_target(snapshot, &active))
                                })
                        } else {
                            direct
                        };
                        if dragging && target.is_none()
                            && let Some(button) = capture_button.or(button)
                        {
                            mouse_buttons.remove(&button);
                        }
                        if let Some(target) = target {
                            if mouse.kind == MouseEventKind::Down(MouseButton::Left) && !target.focused {
                                focus(&client, session, target.id.as_str()).await?;
                            }
                            let mut wire_mouse = mouse;
                            if let (Some(captured_button), MouseEventKind::Up(button)) =
                                (capture_button, mouse.kind)
                                && captured_button != button
                            {
                                wire_mouse.kind = MouseEventKind::Up(captured_button);
                            }
                            let bytes = if captured {
                                encode_captured_mouse(&target, wire_mouse)
                            } else {
                                encode_mouse(&target, wire_mouse)
                            };
                            if let Some(bytes) = bytes {
                                if let MouseEventKind::Down(button) = mouse.kind {
                                    mouse_buttons.insert(button, target.clone());
                                }
                                client.input(&target.id, &bytes).await?;
                            }
                            if let MouseEventKind::Up(button) = mouse.kind {
                                mouse_buttons.remove(&capture_button.unwrap_or(button));
                            }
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

fn draw(snapshot: &Snapshot) -> Result<()> {
    let mut out = std::io::stdout().lock();
    out.write_all(b"\x1b[?25l")?;
    for pane in &snapshot.panes {
        if pane.rect.is_empty() {
            continue;
        }
        for row in 0..pane.rect.rows {
            let y = pane.rect.y + row;
            write_move(&mut out, pane.rect.x, y)?;
            out.write_all(b"\x1b[K")?;
            if let Some(bytes) = pane.rows.get(usize::from(row)) {
                out.write_all(bytes)?;
            }
        }
    }
    draw_dividers(&mut out, snapshot)?;
    let status_y = snapshot.rows;
    write_move(&mut out, 0, status_y)?;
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
            &mut out,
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

fn mouse_kind_reported(mode: vt100::MouseProtocolMode, kind: MouseEventKind) -> bool {
    match mode {
        vt100::MouseProtocolMode::None => false,
        vt100::MouseProtocolMode::Press => matches!(
            kind,
            MouseEventKind::Down(_)
                | MouseEventKind::ScrollUp
                | MouseEventKind::ScrollDown
                | MouseEventKind::ScrollLeft
                | MouseEventKind::ScrollRight
        ),
        vt100::MouseProtocolMode::PressRelease => matches!(
            kind,
            MouseEventKind::Down(_)
                | MouseEventKind::Up(_)
                | MouseEventKind::ScrollUp
                | MouseEventKind::ScrollDown
                | MouseEventKind::ScrollLeft
                | MouseEventKind::ScrollRight
        ),
        vt100::MouseProtocolMode::ButtonMotion => !matches!(kind, MouseEventKind::Moved),
        vt100::MouseProtocolMode::AnyMotion => true,
    }
}

fn mouse_modifiers(modifiers: KeyModifiers) -> u16 {
    let mut bits = 0;
    if modifiers.contains(KeyModifiers::SHIFT) {
        bits |= 4;
    }
    if modifiers.contains(KeyModifiers::ALT) {
        bits |= 8;
    }
    if modifiers.contains(KeyModifiers::CONTROL) {
        bits |= 16;
    }
    bits
}

fn push_encoded_mouse_value(out: &mut Vec<u8>, value: u16, utf8: bool) -> Option<()> {
    let value = u32::from(value) + 32;
    if utf8 {
        let ch = char::from_u32(value)?;
        let mut bytes = [0_u8; 4];
        out.extend_from_slice(ch.encode_utf8(&mut bytes).as_bytes());
    } else {
        out.push(u8::try_from(value).ok()?);
    }
    Some(())
}

fn encode_mouse(target: &MouseTarget, mouse: MouseEvent) -> Option<Vec<u8>> {
    encode_mouse_bounded(target, mouse, false)
}

fn encode_captured_mouse(target: &MouseTarget, mouse: MouseEvent) -> Option<Vec<u8>> {
    encode_mouse_bounded(target, mouse, true)
}

fn encode_mouse_bounded(
    target: &MouseTarget,
    mouse: MouseEvent,
    clamp_to_terminal: bool,
) -> Option<Vec<u8>> {
    if !mouse_kind_reported(target.mode, mouse.kind)
        || target.terminal_cols == 0
        || target.terminal_rows == 0
    {
        return None;
    }
    let mut column = i32::from(mouse.column) - i32::from(target.rect.x) + 1;
    let mut row = i32::from(mouse.row) - i32::from(target.rect.y) + 1;
    let column_in_bounds = column >= 1 && column <= i32::from(target.terminal_cols);
    let row_in_bounds = row >= 1 && row <= i32::from(target.terminal_rows);
    if !column_in_bounds || !row_in_bounds {
        if !clamp_to_terminal {
            return None;
        }
        column = column.clamp(1, i32::from(target.terminal_cols));
        row = row.clamp(1, i32::from(target.terminal_rows));
    }
    let column = u16::try_from(column).ok()?;
    let row = u16::try_from(row).ok()?;
    let button = match mouse.kind {
        MouseEventKind::Down(button)
        | MouseEventKind::Up(button)
        | MouseEventKind::Drag(button) => match button {
            MouseButton::Left => 0,
            MouseButton::Middle => 1,
            MouseButton::Right => 2,
        },
        MouseEventKind::Moved => 3,
        MouseEventKind::ScrollUp => 64,
        MouseEventKind::ScrollDown => 65,
        MouseEventKind::ScrollLeft => 66,
        MouseEventKind::ScrollRight => 67,
    };
    let motion = matches!(mouse.kind, MouseEventKind::Drag(_) | MouseEventKind::Moved);
    let mut bits = button + mouse_modifiers(mouse.modifiers);
    if motion {
        bits += 32;
    }
    if target.encoding == vt100::MouseProtocolEncoding::Sgr {
        let final_byte = if matches!(mouse.kind, MouseEventKind::Up(_)) {
            b'm'
        } else {
            b'M'
        };
        return Some(format!("\x1b[<{bits};{column};{row}{}", char::from(final_byte)).into_bytes());
    }

    if matches!(mouse.kind, MouseEventKind::Up(_)) {
        bits = 3 + mouse_modifiers(mouse.modifiers);
    }
    let utf8 = target.encoding == vt100::MouseProtocolEncoding::Utf8;
    let mut out = b"\x1b[M".to_vec();
    push_encoded_mouse_value(&mut out, bits, utf8)?;
    push_encoded_mouse_value(&mut out, column, utf8)?;
    push_encoded_mouse_value(&mut out, row, utf8)?;
    Some(out)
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

    fn target(
        mode: vt100::MouseProtocolMode,
        encoding: vt100::MouseProtocolEncoding,
    ) -> MouseTarget {
        MouseTarget {
            id: PaneId::new(),
            rect: Rect {
                x: 10,
                y: 5,
                cols: 20,
                rows: 10,
            },
            focused: true,
            mode,
            encoding,
            terminal_cols: 20,
            terminal_rows: 10,
        }
    }

    fn mouse(kind: MouseEventKind, modifiers: KeyModifiers) -> MouseEvent {
        MouseEvent {
            kind,
            column: 12,
            row: 8,
            modifiers,
        }
    }

    #[test]
    fn sgr_mouse_clicks_use_pane_relative_coordinates() {
        let target = target(
            vt100::MouseProtocolMode::PressRelease,
            vt100::MouseProtocolEncoding::Sgr,
        );
        let bytes = encode_mouse(
            &target,
            mouse(
                MouseEventKind::Down(MouseButton::Left),
                KeyModifiers::SHIFT | KeyModifiers::CONTROL,
            ),
        )
        .unwrap();
        assert_eq!(bytes, b"\x1b[<20;3;4M");
    }

    #[test]
    fn sgr_mouse_releases_use_lowercase_final_byte() {
        let target = target(
            vt100::MouseProtocolMode::PressRelease,
            vt100::MouseProtocolEncoding::Sgr,
        );
        let bytes = encode_mouse(
            &target,
            mouse(MouseEventKind::Up(MouseButton::Left), KeyModifiers::NONE),
        )
        .unwrap();
        assert_eq!(bytes, b"\x1b[<0;3;4m");
    }

    #[test]
    fn legacy_mouse_encoding_uses_offset_bytes() {
        let target = target(
            vt100::MouseProtocolMode::PressRelease,
            vt100::MouseProtocolEncoding::Default,
        );
        let bytes = encode_mouse(
            &target,
            mouse(MouseEventKind::Down(MouseButton::Left), KeyModifiers::NONE),
        )
        .unwrap();
        assert_eq!(bytes, b"\x1b[M #$");
    }

    #[test]
    fn clicks_outside_the_terminal_grid_are_not_forwarded() {
        let mut target = target(
            vt100::MouseProtocolMode::PressRelease,
            vt100::MouseProtocolEncoding::Sgr,
        );
        target.terminal_cols = 5;
        assert!(
            encode_mouse(
                &target,
                MouseEvent {
                    kind: MouseEventKind::Down(MouseButton::Left),
                    column: 18,
                    row: 8,
                    modifiers: KeyModifiers::NONE,
                },
            )
            .is_none()
        );
    }

    #[test]
    fn captured_drags_clamp_to_the_terminal_edge() {
        let target = target(
            vt100::MouseProtocolMode::ButtonMotion,
            vt100::MouseProtocolEncoding::Sgr,
        );
        let bytes = encode_captured_mouse(
            &target,
            MouseEvent {
                kind: MouseEventKind::Drag(MouseButton::Left),
                column: 35,
                row: 20,
                modifiers: KeyModifiers::NONE,
            },
        )
        .unwrap();
        assert_eq!(bytes, b"\x1b[<32;20;10M");
    }

    #[test]
    fn mouse_reporting_respects_the_application_mode() {
        let press = target(
            vt100::MouseProtocolMode::Press,
            vt100::MouseProtocolEncoding::Sgr,
        );
        assert!(
            encode_mouse(
                &press,
                mouse(MouseEventKind::Up(MouseButton::Left), KeyModifiers::NONE),
            )
            .is_none()
        );
        let release = target(
            vt100::MouseProtocolMode::PressRelease,
            vt100::MouseProtocolEncoding::Sgr,
        );
        assert!(
            encode_mouse(
                &release,
                mouse(MouseEventKind::Drag(MouseButton::Left), KeyModifiers::NONE),
            )
            .is_none()
        );
        let drag = target(
            vt100::MouseProtocolMode::ButtonMotion,
            vt100::MouseProtocolEncoding::Sgr,
        );
        assert!(
            encode_mouse(
                &drag,
                mouse(MouseEventKind::Drag(MouseButton::Left), KeyModifiers::NONE),
            )
            .is_some()
        );
    }
}
