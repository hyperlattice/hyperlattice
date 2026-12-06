use crate::client::MuxClient;
use crate::render::{Snapshot, decode_snapshot};
use crate::wire::{Request, Response, SpawnRequest};
use crossterm::event::{
    DisableFocusChange, DisableMouseCapture, EnableFocusChange, EnableMouseCapture, Event, KeyCode,
    KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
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
        let _ = std::io::stdout().write_all(cursor_restore_sequence());
        let _ = execute!(std::io::stdout(), DisableFocusChange);
        let _ = execute!(std::io::stdout(), DisableMouseCapture);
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
    execute!(std::io::stdout(), EnableFocusChange)?;
    let mut snapshots = client.snapshots();
    let mut latest: Option<Snapshot> = None;
    let mut host_cursor_shape = None;
    let mut mouse_capture = false;
    let mut mouse_drag_pane = None;
    let mut host_focused = true;
    let mut detaching = false;
    let mut pane_picker = false;
    // A fast server can publish the first frame before this receiver is
    // created. Consume any already-current frame explicitly; otherwise an idle
    // session would never produce a later version for changed() to observe.
    if let Some(payload) = snapshots.borrow_and_update().clone()
        && let Some(snapshot) = decode_snapshot(&payload)
    {
        sync_mouse_capture(&snapshot, &mut mouse_capture)?;
        if !mouse_capture {
            mouse_drag_pane = None;
        }
        send_pane_focus_transition(&client, latest.as_ref(), &snapshot, host_focused).await;
        draw(&snapshot, &mut host_cursor_shape)?;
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
                        sync_mouse_capture(&snapshot, &mut mouse_capture)?;
                        if !mouse_capture {
                            mouse_drag_pane = None;
                        }
                        send_pane_focus_transition(&client, latest.as_ref(), &snapshot, host_focused)
                            .await;
                        draw(&snapshot, &mut host_cursor_shape)?;
                        if pane_picker {
                            draw_pane_picker(&snapshot)?;
                        }
                        latest = Some(snapshot);
                    }
            }
            key = events.next() => {
                match key {
                    Some(Ok(Event::Key(key))) => {
                        if key.kind == KeyEventKind::Release {
                            continue;
                        }
                        if pane_picker {
                            pane_picker = false;
                            if let Some(pane) = latest.as_ref().and_then(|snapshot| pane_pick(snapshot, key)) {
                                client
                                    .request(Request::Focus {
                                        session: Some(session.to_owned()),
                                        target: pane.to_string(),
                                    })
                                    .await?;
                            }
                            if let Some(snapshot) = latest.as_ref() {
                                draw(snapshot, &mut host_cursor_shape)?;
                            }
                            continue;
                        }
                        if prefix {
                            prefix = false;
                            if key.code == KeyCode::Char('q') && key.modifiers.is_empty() {
                                pane_picker = true;
                                if let Some(snapshot) = latest.as_ref() {
                                    draw_pane_picker(snapshot)?;
                                }
                                continue;
                            }
                            if handle_prefix(&client, session, key, &latest).await? {
                                detaching = true;
                                break;
                            }
                        } else if key.code == KeyCode::Char('b') && key.modifiers == KeyModifiers::CONTROL {
                            prefix = true;
                        } else if key.code == KeyCode::Char('\\') && key.modifiers == KeyModifiers::CONTROL {
                            detaching = true;
                            break;
                        } else if let Some((pane, application_cursor)) =
                            latest.as_ref().and_then(focused_pane_state)
                            && let Some(bytes) = encode_key_for_mode(key, application_cursor)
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
                    Some(Ok(Event::FocusGained)) => {
                        host_focused = true;
                        if let Some(snapshot) = latest.as_ref()
                            && let Some(pane) = focused_snapshot_pane(snapshot)
                            && pane.focus_events
                        {
                            let pane = pane.id.clone();
                            let _ = client.input(&pane, b"\x1b[I").await;
                        }
                    }
                    Some(Ok(Event::FocusLost)) => {
                        host_focused = false;
                        if let Some(snapshot) = latest.as_ref()
                            && let Some(pane) = focused_snapshot_pane(snapshot)
                            && pane.focus_events
                        {
                            let pane = pane.id.clone();
                            let _ = client.input(&pane, b"\x1b[O").await;
                        }
                    }
                    Some(Ok(Event::Mouse(mouse))) => {
                        if let Some(snapshot) = latest.as_ref() {
                            if matches!(mouse.kind, MouseEventKind::Down(_)) {
                                mouse_drag_pane = None;
                            }
                            let encoded = if matches!(
                                mouse.kind,
                                MouseEventKind::Drag(_) | MouseEventKind::Up(_)
                            ) && let Some(target) = mouse_drag_pane.as_ref()
                            {
                                encode_mouse_in_target(snapshot, mouse, target)
                            } else {
                                encode_mouse(snapshot, mouse)
                            };
                            if let Some((pane, bytes)) = encoded {
                                if matches!(mouse.kind, MouseEventKind::Down(_)) {
                                    mouse_drag_pane = Some((*pane).clone());
                                    if !snapshot.panes.iter().any(|target| {
                                        target.id == *pane && target.focused
                                    }) {
                                        client
                                            .request(Request::Focus {
                                                session: Some(session.to_owned()),
                                                target: pane.to_string(),
                                            })
                                            .await?;
                                    }
                                }
                                client.input(pane, &bytes).await?;
                            } else if matches!(mouse.kind, MouseEventKind::Down(_))
                                && let Some(pane) = mouse_target(snapshot, mouse.column, mouse.row)
                                && !pane.focused
                            {
                                mouse_drag_pane = None;
                                client
                                    .request(Request::Focus {
                                        session: Some(session.to_owned()),
                                        target: pane.id.to_string(),
                                    })
                                    .await?;
                            }
                            if matches!(mouse.kind, MouseEventKind::Up(_)) {
                                mouse_drag_pane = None;
                            }
                        }
                    }
                    Some(Err(_)) | None => break,
                }
            }
        }
    }
    if detaching
        && host_focused
        && let Some(snapshot) = latest.as_ref()
        && let Some(pane) = focused_snapshot_pane(snapshot)
        && pane.focus_events
    {
        let pane = pane.id.clone();
        let _ = client.input(&pane, b"\x1b[O").await;
    }
    let _ = client.detach().await;
    Ok(())
}

fn cursor_restore_sequence() -> &'static [u8] {
    let term_program = std::env::var("TERM_PROGRAM")
        .unwrap_or_default()
        .to_ascii_lowercase();
    let term = std::env::var("TERM")
        .unwrap_or_default()
        .to_ascii_lowercase();
    let xterm = if term_program.is_empty() {
        term == "xterm" || (term.starts_with("xterm-") && term != "xterm-kitty")
    } else {
        term_program == "xterm"
    };
    if xterm { b"\x1b[7 q" } else { b"\x1b[0 q" }
}

fn sync_mouse_capture(snapshot: &Snapshot, enabled: &mut bool) -> Result<()> {
    let needed = snapshot.panes.iter().any(|pane| {
        pane.status == crate::model::PaneStatus::Running
            && pane.mouse_mode != vt100::MouseProtocolMode::None
            && !pane.rect.is_empty()
    });
    if needed != *enabled {
        if needed {
            execute!(std::io::stdout(), EnableMouseCapture)?;
        } else {
            execute!(std::io::stdout(), DisableMouseCapture)?;
        }
        *enabled = needed;
    }
    Ok(())
}

fn focused_snapshot_pane(snapshot: &Snapshot) -> Option<&crate::render::SnapshotPane> {
    snapshot
        .panes
        .iter()
        .find(|pane| pane.focused)
        .or_else(|| snapshot.panes.first())
}

fn pane_focus_transition_events(
    previous: Option<&Snapshot>,
    next: &Snapshot,
    host_focused: bool,
) -> Vec<(crate::model::PaneId, &'static [u8])> {
    if !host_focused {
        return Vec::new();
    }
    let Some(next) = focused_snapshot_pane(next).map(|pane| (pane.id.clone(), pane.focus_events))
    else {
        return Vec::new();
    };
    let Some(previous) = previous.and_then(|snapshot| {
        focused_snapshot_pane(snapshot).map(|pane| (pane.id.clone(), pane.focus_events))
    }) else {
        return if next.1 {
            vec![(next.0, b"\x1b[I".as_slice())]
        } else {
            Vec::new()
        };
    };
    if previous.0 == next.0 {
        return Vec::new();
    }
    let mut events = Vec::new();
    if previous.1 {
        events.push((previous.0, b"\x1b[O".as_slice()));
    }
    if next.1 {
        events.push((next.0, b"\x1b[I".as_slice()));
    }
    events
}

async fn send_pane_focus_transition(
    client: &Arc<MuxClient>,
    previous: Option<&Snapshot>,
    next: &Snapshot,
    host_focused: bool,
) {
    for (pane, bytes) in pane_focus_transition_events(previous, next, host_focused) {
        let _ = client.input(&pane, bytes).await;
    }
}

fn focused_pane_state(snapshot: &Snapshot) -> Option<(crate::model::PaneId, bool)> {
    snapshot
        .panes
        .iter()
        .find(|pane| pane.focused)
        .or_else(|| snapshot.panes.first())
        .map(|pane| (pane.id.clone(), pane.application_cursor))
}

fn focused_pane(snapshot: &Snapshot) -> Option<crate::model::PaneId> {
    focused_pane_state(snapshot).map(|(pane, _)| pane)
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

fn picker_panes(snapshot: &Snapshot) -> Vec<&crate::render::SnapshotPane> {
    let mut panes: Vec<_> = snapshot
        .panes
        .iter()
        .filter(|pane| !pane.rect.is_empty())
        .collect();
    panes.sort_by_key(|pane| (pane.rect.y, pane.rect.x));
    panes.truncate(9);
    panes
}

fn pane_pick(snapshot: &Snapshot, key: KeyEvent) -> Option<crate::model::PaneId> {
    let KeyCode::Char(ch) = key.code else {
        return None;
    };
    let digit = ch.to_digit(10)?;
    if digit == 0 || !key.modifiers.is_empty() {
        return None;
    }
    picker_panes(snapshot)
        .get(usize::try_from(digit).ok()? - 1)
        .map(|pane| pane.id.clone())
}

fn draw_pane_picker(snapshot: &Snapshot) -> Result<()> {
    let mut out = std::io::stdout().lock();
    for (index, pane) in picker_panes(snapshot).iter().enumerate() {
        let x = pane.rect.x + pane.rect.cols / 2;
        let y = pane.rect.y + pane.rect.rows / 2;
        write_move(&mut out, x, y)?;
        write!(out, "\x1b[7m{}\x1b[0m", index + 1)?;
    }
    out.flush()?;
    Ok(())
}

fn draw(snapshot: &Snapshot, host_cursor_shape: &mut Option<vt100::CursorShape>) -> Result<()> {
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
        if pane.cursor_shape == vt100::CursorShape::Unspecified {
            if host_cursor_shape.take().is_some() {
                out.write_all(cursor_restore_sequence())?;
            }
        } else if *host_cursor_shape != Some(pane.cursor_shape) {
            let shape = match pane.cursor_shape {
                vt100::CursorShape::Unspecified => unreachable!(),
                vt100::CursorShape::BlinkingBlock => 1,
                vt100::CursorShape::SteadyBlock => 2,
                vt100::CursorShape::BlinkingUnderline => 3,
                vt100::CursorShape::SteadyUnderline => 4,
                vt100::CursorShape::BlinkingBar => 5,
                vt100::CursorShape::SteadyBar => 6,
                vt100::CursorShape::InitialResources => 7,
            };
            write!(out, "\x1b[{shape} q")?;
            *host_cursor_shape = Some(pane.cursor_shape);
        }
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

fn mouse_target(
    snapshot: &Snapshot,
    column: u16,
    row: u16,
) -> Option<&crate::render::SnapshotPane> {
    snapshot.panes.iter().find(|pane| {
        !pane.rect.is_empty()
            && u32::from(column) >= u32::from(pane.rect.x)
            && u32::from(column) < u32::from(pane.rect.x) + u32::from(pane.rect.cols)
            && u32::from(row) >= u32::from(pane.rect.y)
            && u32::from(row) < u32::from(pane.rect.y) + u32::from(pane.rect.rows)
    })
}

fn encode_mouse(
    snapshot: &Snapshot,
    event: MouseEvent,
) -> Option<(&crate::model::PaneId, Vec<u8>)> {
    let pane = mouse_target(snapshot, event.column, event.row)?;
    encode_mouse_in_pane(pane, event).map(|bytes| (&pane.id, bytes))
}

fn encode_mouse_in_target<'a>(
    snapshot: &'a Snapshot,
    event: MouseEvent,
    target: &crate::model::PaneId,
) -> Option<(&'a crate::model::PaneId, Vec<u8>)> {
    let pane = snapshot.panes.iter().find(|pane| &pane.id == target)?;
    encode_mouse_in_pane(pane, event).map(|bytes| (&pane.id, bytes))
}

fn encode_mouse_in_pane(pane: &crate::render::SnapshotPane, event: MouseEvent) -> Option<Vec<u8>> {
    if pane.status != crate::model::PaneStatus::Running
        || pane.mouse_mode == vt100::MouseProtocolMode::None
    {
        return None;
    }
    let motion_allowed = match pane.mouse_mode {
        vt100::MouseProtocolMode::None => false,
        vt100::MouseProtocolMode::Press | vt100::MouseProtocolMode::PressRelease => false,
        vt100::MouseProtocolMode::ButtonMotion => {
            matches!(event.kind, MouseEventKind::Drag(_))
        }
        vt100::MouseProtocolMode::AnyMotion => true,
    };
    if pane.mouse_mode == vt100::MouseProtocolMode::Press
        && !matches!(event.kind, MouseEventKind::Down(_))
    {
        return None;
    }
    match event.kind {
        MouseEventKind::Drag(_) | MouseEventKind::Moved if !motion_allowed => return None,
        _ => {}
    }

    let max_x = pane.rect.x.saturating_add(pane.rect.cols.saturating_sub(1));
    let max_y = pane.rect.y.saturating_add(pane.rect.rows.saturating_sub(1));
    let x = event.column.clamp(pane.rect.x, max_x) - pane.rect.x + 1;
    let y = event.row.clamp(pane.rect.y, max_y) - pane.rect.y + 1;
    let mut button = match event.kind {
        MouseEventKind::Down(button) | MouseEventKind::Drag(button) => mouse_button_code(button),
        MouseEventKind::Up(button) => {
            if pane.mouse_encoding == vt100::MouseProtocolEncoding::Sgr {
                mouse_button_code(button)
            } else {
                3
            }
        }
        MouseEventKind::Moved => 35,
        MouseEventKind::ScrollUp => 64,
        MouseEventKind::ScrollDown => 65,
        MouseEventKind::ScrollLeft => 66,
        MouseEventKind::ScrollRight => 67,
    };
    if matches!(event.kind, MouseEventKind::Drag(_)) {
        button += 32;
    }
    if pane.mouse_mode != vt100::MouseProtocolMode::Press {
        if event.modifiers.contains(KeyModifiers::SHIFT) {
            button += 4;
        }
        if event.modifiers.contains(KeyModifiers::ALT) {
            button += 8;
        }
        if event.modifiers.contains(KeyModifiers::CONTROL) {
            button += 16;
        }
    }

    let release = matches!(event.kind, MouseEventKind::Up(_));
    let bytes = if pane.mouse_encoding == vt100::MouseProtocolEncoding::Sgr {
        use std::io::Write as _;
        let mut bytes = Vec::with_capacity(24);
        write!(
            bytes,
            "\x1b[<{button};{x};{y}{}",
            if release { 'm' } else { 'M' }
        )
        .unwrap();
        bytes
    } else {
        let utf8 = pane.mouse_encoding == vt100::MouseProtocolEncoding::Utf8;
        let mut bytes = b"\x1b[M".to_vec();
        if !push_mouse_value(&mut bytes, button, utf8)
            || !push_mouse_value(&mut bytes, x, utf8)
            || !push_mouse_value(&mut bytes, y, utf8)
        {
            return None;
        }
        bytes
    };
    Some(bytes)
}

fn mouse_button_code(button: MouseButton) -> u16 {
    match button {
        MouseButton::Left => 0,
        MouseButton::Middle => 1,
        MouseButton::Right => 2,
    }
}

fn push_mouse_value(out: &mut Vec<u8>, value: u16, utf8: bool) -> bool {
    if utf8 {
        if value > 2015 {
            return false;
        }
        let scalar = u32::from(value) + 32;
        let Some(ch) = char::from_u32(scalar) else {
            return false;
        };
        let mut encoded = [0_u8; 4];
        out.extend_from_slice(ch.encode_utf8(&mut encoded).as_bytes());
    } else {
        if value > 223 {
            return false;
        }
        out.push((value + 32) as u8);
    }
    true
}

pub fn encode_key(key: KeyEvent) -> Option<Vec<u8>> {
    encode_key_for_mode(key, false)
}

fn encode_key_for_mode(key: KeyEvent, application_cursor: bool) -> Option<Vec<u8>> {
    let modifier = 1
        + u8::from(key.modifiers.contains(KeyModifiers::SHIFT))
        + 2 * u8::from(key.modifiers.contains(KeyModifiers::ALT))
        + 4 * u8::from(key.modifiers.contains(KeyModifiers::CONTROL));
    let modified = modifier != 1;
    let modified_navigation = modified
        && matches!(
            key.code,
            KeyCode::Up
                | KeyCode::Down
                | KeyCode::Right
                | KeyCode::Left
                | KeyCode::Home
                | KeyCode::End
                | KeyCode::Delete
                | KeyCode::Insert
                | KeyCode::PageUp
                | KeyCode::PageDown
        );
    let mut out = Vec::new();
    if key.modifiers.contains(KeyModifiers::ALT) && !modified_navigation {
        out.push(0x1b);
    }
    fn push_csi(out: &mut Vec<u8>, number: u8, modifier: u8, final_byte: u8) {
        use std::io::Write as _;
        write!(out, "\x1b[{number};{modifier}{}", final_byte as char).unwrap();
    }
    fn push_tilde(out: &mut Vec<u8>, number: u8, modifier: u8) {
        use std::io::Write as _;
        write!(out, "\x1b[{number};{modifier}~").unwrap();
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
        KeyCode::Up => {
            if modified {
                push_csi(&mut out, 1, modifier, b'A');
            } else if application_cursor {
                out.extend_from_slice(b"\x1bOA");
            } else {
                out.extend_from_slice(b"\x1b[A");
            }
        }
        KeyCode::Down => {
            if modified {
                push_csi(&mut out, 1, modifier, b'B');
            } else if application_cursor {
                out.extend_from_slice(b"\x1bOB");
            } else {
                out.extend_from_slice(b"\x1b[B");
            }
        }
        KeyCode::Right => {
            if modified {
                push_csi(&mut out, 1, modifier, b'C');
            } else if application_cursor {
                out.extend_from_slice(b"\x1bOC");
            } else {
                out.extend_from_slice(b"\x1b[C");
            }
        }
        KeyCode::Left => {
            if modified {
                push_csi(&mut out, 1, modifier, b'D');
            } else if application_cursor {
                out.extend_from_slice(b"\x1bOD");
            } else {
                out.extend_from_slice(b"\x1b[D");
            }
        }
        KeyCode::Home => {
            if modified {
                push_csi(&mut out, 1, modifier, b'H');
            } else if application_cursor {
                out.extend_from_slice(b"\x1bOH");
            } else {
                out.extend_from_slice(b"\x1b[H");
            }
        }
        KeyCode::End => {
            if modified {
                push_csi(&mut out, 1, modifier, b'F');
            } else if application_cursor {
                out.extend_from_slice(b"\x1bOF");
            } else {
                out.extend_from_slice(b"\x1b[F");
            }
        }
        KeyCode::Delete => {
            if modified {
                push_tilde(&mut out, 3, modifier);
            } else {
                out.extend_from_slice(b"\x1b[3~");
            }
        }
        KeyCode::Insert => {
            if modified {
                push_tilde(&mut out, 2, modifier);
            } else {
                out.extend_from_slice(b"\x1b[2~");
            }
        }
        KeyCode::PageUp => {
            if modified {
                push_tilde(&mut out, 5, modifier);
            } else {
                out.extend_from_slice(b"\x1b[5~");
            }
        }
        KeyCode::PageDown => {
            if modified {
                push_tilde(&mut out, 6, modifier);
            } else {
                out.extend_from_slice(b"\x1b[6~");
            }
        }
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

    fn mouse_snapshot(
        mode: vt100::MouseProtocolMode,
        encoding: vt100::MouseProtocolEncoding,
    ) -> Snapshot {
        Snapshot {
            revision: 1,
            cols: 80,
            rows: 24,
            session_label: "session".into(),
            window_label: "window".into(),
            panes: vec![crate::render::SnapshotPane {
                id: crate::model::PaneId::new(),
                rect: crate::model::Rect {
                    x: 10,
                    y: 5,
                    cols: 20,
                    rows: 10,
                },
                focused: true,
                status: crate::model::PaneStatus::Running,
                cursor_row: 0,
                cursor_col: 0,
                cursor_visible: true,
                application_cursor: false,
                focus_events: false,
                cursor_shape: vt100::CursorShape::Unspecified,
                mouse_mode: mode,
                mouse_encoding: encoding,
                rows: Vec::new(),
            }],
        }
    }

    #[test]
    fn mouse_events_use_pane_local_sgr_coordinates() {
        let snapshot = mouse_snapshot(
            vt100::MouseProtocolMode::PressRelease,
            vt100::MouseProtocolEncoding::Sgr,
        );
        let (_, bytes) = encode_mouse(
            &snapshot,
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 12,
                row: 7,
                modifiers: KeyModifiers::NONE,
            },
        )
        .unwrap();
        assert_eq!(bytes, b"\x1b[<0;3;3M");
        let (_, bytes) = encode_mouse(
            &snapshot,
            MouseEvent {
                kind: MouseEventKind::Up(MouseButton::Left),
                column: 12,
                row: 7,
                modifiers: KeyModifiers::CONTROL,
            },
        )
        .unwrap();
        assert_eq!(bytes, b"\x1b[<16;3;3m");

        let target = snapshot.panes[0].id.clone();
        let (_, bytes) = encode_mouse_in_target(
            &snapshot,
            MouseEvent {
                kind: MouseEventKind::Up(MouseButton::Left),
                column: 35,
                row: 7,
                modifiers: KeyModifiers::NONE,
            },
            &target,
        )
        .unwrap();
        assert_eq!(bytes, b"\x1b[<0;20;3m");
    }

    #[test]
    fn mouse_events_use_legacy_encoding_and_respect_motion_modes() {
        let snapshot = mouse_snapshot(
            vt100::MouseProtocolMode::PressRelease,
            vt100::MouseProtocolEncoding::Default,
        );
        let event = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 12,
            row: 7,
            modifiers: KeyModifiers::NONE,
        };
        let (_, bytes) = encode_mouse(&snapshot, event).unwrap();
        assert_eq!(bytes, [0x1b, b'[', b'M', 32, 35, 35]);
        assert!(
            encode_mouse(
                &snapshot,
                MouseEvent {
                    kind: MouseEventKind::Moved,
                    column: 12,
                    row: 7,
                    modifiers: KeyModifiers::NONE,
                },
            )
            .is_none()
        );

        let snapshot = mouse_snapshot(
            vt100::MouseProtocolMode::AnyMotion,
            vt100::MouseProtocolEncoding::Default,
        );
        assert!(
            encode_mouse(
                &snapshot,
                MouseEvent {
                    kind: MouseEventKind::Moved,
                    column: 12,
                    row: 7,
                    modifiers: KeyModifiers::NONE,
                },
            )
            .is_some()
        );

        let x10 = mouse_snapshot(
            vt100::MouseProtocolMode::Press,
            vt100::MouseProtocolEncoding::Default,
        );
        assert!(
            encode_mouse(
                &x10,
                MouseEvent {
                    kind: MouseEventKind::ScrollUp,
                    column: 12,
                    row: 7,
                    modifiers: KeyModifiers::NONE,
                },
            )
            .is_none()
        );
        let (_, bytes) = encode_mouse(
            &x10,
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 12,
                row: 7,
                modifiers: KeyModifiers::CONTROL,
            },
        )
        .unwrap();
        assert_eq!(bytes, [0x1b, b'[', b'M', 32, 35, 35]);
    }

    #[test]
    fn pane_picker_uses_spatial_digit_order() {
        let mut snapshot = mouse_snapshot(
            vt100::MouseProtocolMode::None,
            vt100::MouseProtocolEncoding::Default,
        );
        snapshot.panes[0].rect.x = 20;
        let mut left = snapshot.panes[0].clone();
        left.id = crate::model::PaneId::new();
        left.rect.x = 0;
        snapshot.panes.insert(0, left);
        let left_id = snapshot.panes[0].id.clone();
        let right_id = snapshot.panes[1].id.clone();

        assert_eq!(
            pane_pick(
                &snapshot,
                KeyEvent::new(KeyCode::Char('1'), KeyModifiers::NONE)
            ),
            Some(left_id)
        );
        assert_eq!(
            pane_pick(
                &snapshot,
                KeyEvent::new(KeyCode::Char('2'), KeyModifiers::NONE)
            ),
            Some(right_id)
        );
        assert!(
            pane_pick(
                &snapshot,
                KeyEvent::new(KeyCode::Char('0'), KeyModifiers::NONE)
            )
            .is_none()
        );
        assert!(
            pane_pick(
                &snapshot,
                KeyEvent::new(KeyCode::Char('1'), KeyModifiers::CONTROL)
            )
            .is_none()
        );
    }

    #[test]
    fn modified_navigation_keys_use_xterm_parameters() {
        assert_eq!(
            encode_key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL)).unwrap(),
            b"\x1b[1;5D"
        );
        assert_eq!(
            encode_key(KeyEvent::new(
                KeyCode::Delete,
                KeyModifiers::CONTROL | KeyModifiers::ALT,
            ))
            .unwrap(),
            b"\x1b[3;7~"
        );
        assert_eq!(
            encode_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE)).unwrap(),
            b"\x1b[A"
        );
        assert_eq!(
            encode_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::ALT)).unwrap(),
            b"\x1bx"
        );
        assert_eq!(
            encode_key_for_mode(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE), true).unwrap(),
            b"\x1bOA"
        );
        assert_eq!(
            encode_key_for_mode(KeyEvent::new(KeyCode::Up, KeyModifiers::CONTROL), true).unwrap(),
            b"\x1b[1;5A"
        );
    }

    #[test]
    fn focus_transitions_leave_and_enter_capable_panes() {
        let mut previous = mouse_snapshot(
            vt100::MouseProtocolMode::None,
            vt100::MouseProtocolEncoding::Default,
        );
        previous.panes[0].focus_events = true;
        let mut capable_next = previous.clone();
        capable_next.panes[0].focus_events = true;

        assert!(pane_focus_transition_events(Some(&previous), &capable_next, false).is_empty());
        assert!(
            pane_focus_transition_events(Some(&previous), &capable_next, true).is_empty(),
            "same focused pane should not produce events"
        );
        let initial = pane_focus_transition_events(None, &capable_next, true);
        assert_eq!(initial.len(), 1);
        assert_eq!(initial[0].0, capable_next.panes[0].id);
        assert_eq!(initial[0].1, b"\x1b[I");

        let mut different = capable_next.clone();
        different.panes[0].id = crate::model::PaneId::new();
        let events = pane_focus_transition_events(Some(&previous), &different, true);
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].0, previous.panes[0].id);
        assert_eq!(events[0].1, b"\x1b[O");
        assert_eq!(events[1].0, different.panes[0].id);
        assert_eq!(events[1].1, b"\x1b[I");
    }
}
