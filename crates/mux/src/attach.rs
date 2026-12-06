use crate::client::MuxClient;
use crate::render::{Snapshot, decode_snapshot};
use crate::wire::{Request, Response, SpawnRequest};
use base64::Engine as _;
use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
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
            event::EnableBracketedPaste,
            event::EnableFocusChange,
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
            event::DisableBracketedPaste,
            event::DisableFocusChange,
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
    let mut workspace_rows = rows.saturating_sub(1).max(1);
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
    let mut mouse_capture = false;
    let mut host_focused = true;
    // A fast server can publish the first frame before this receiver is
    // created. Consume any already-current frame explicitly; otherwise an idle
    // session would never produce a later version for changed() to observe.
    if let Some(payload) = snapshots.borrow_and_update().clone()
        && let Some(snapshot) = decode_snapshot(&payload)
    {
        sync_mouse_capture(&snapshot, &mut mouse_capture, false)?;
        sync_focus_change(&client, latest.as_ref(), &snapshot, host_focused).await?;
        draw(&snapshot)?;
        latest = Some(snapshot);
    }
    let mut prefix = false;
    let mut scrollback: Option<ScrollbackView> = None;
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
                        sync_mouse_capture(&snapshot, &mut mouse_capture, scrollback.is_some())?;
                        sync_focus_change(&client, latest.as_ref(), &snapshot, host_focused).await?;
                        if scrollback.is_none() {
                            draw(&snapshot)?;
                        }
                        latest = Some(snapshot);
                    }
            }
            key = events.next() => {
                match key {
                    Some(Ok(Event::Key(key))) => {
                        if scrollback.is_some() {
                            if key.code == KeyCode::Char('\\')
                                && key.modifiers == KeyModifiers::CONTROL
                            {
                                break;
                            }
                            let editing_search = scrollback
                                .as_ref()
                                .is_some_and(|view| view.editing_search);
                            if !editing_search
                                && (matches!(key.code, KeyCode::Esc | KeyCode::Char('q'))
                                    || (key.code == KeyCode::Char('c')
                                        && key.modifiers == KeyModifiers::CONTROL))
                            {
                                scrollback = None;
                                if let Some(snapshot) = latest.as_ref() {
                                    sync_mouse_capture(snapshot, &mut mouse_capture, false)?;
                                    draw(snapshot)?;
                                }
                            } else if let Some(view) = scrollback.as_mut()
                                && handle_scrollback_key(view, key, workspace_rows)
                            {
                                draw_scrollback(view, workspace_rows)?;
                            }
                            continue;
                        }
                        if prefix {
                            prefix = false;
                            if handle_prefix(&client, session, key, &latest, workspace_rows, &mut scrollback).await? {
                                break;
                            }
                            if scrollback.is_some() && !mouse_capture {
                                execute!(std::io::stdout(), event::EnableMouseCapture)?;
                                mouse_capture = true;
                            }
                        } else if key.code == KeyCode::Char('b') && key.modifiers == KeyModifiers::CONTROL {
                            prefix = true;
                        } else if key.code == KeyCode::Char('\\') && key.modifiers == KeyModifiers::CONTROL {
                            break;
                        } else if let Some(pane) = latest.as_ref().and_then(focused_pane)
                            && let Some(bytes) = encode_key(key, pane.application_cursor)
                        {
                            client.input(&pane.id, &bytes).await?;
                        }
                    }
                    Some(Ok(Event::Resize(cols, rows))) => {
                        workspace_rows = rows.saturating_sub(1).max(1);
                        if let Some(view) = scrollback.as_mut() {
                            view.clamp(workspace_rows);
                            draw_scrollback(view, workspace_rows)?;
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
                    Some(Ok(Event::Mouse(mouse))) => {
                        if let Some(view) = scrollback.as_mut() {
                            match mouse.kind {
                                MouseEventKind::ScrollUp => view.scroll_up(3, workspace_rows),
                                MouseEventKind::ScrollDown => view.scroll_down(3),
                                MouseEventKind::Down(MouseButton::Left) => {
                                    if let Some(position) =
                                        view.position_at(mouse.row, mouse.column, workspace_rows)
                                    {
                                        view.begin_selection(position);
                                    }
                                }
                                MouseEventKind::Drag(MouseButton::Left) => {
                                    if let Some(position) =
                                        view.position_at(mouse.row, mouse.column, workspace_rows)
                                    {
                                        view.extend_selection(position);
                                    }
                                }
                                _ => {}
                            }
                            draw_scrollback(view, workspace_rows)?;
                            continue;
                        }
                        if let Some(snapshot) = latest.as_ref()
                            && let Some(pane) = snapshot.panes.iter().find(|pane| {
                                mouse.column >= pane.rect.x
                                    && mouse.column < pane.rect.x + pane.rect.cols
                                    && mouse.row >= pane.rect.y
                                    && mouse.row < pane.rect.y + pane.rect.rows
                            })
                        {
                            if !pane.focused {
                                let _ = client
                                    .request(Request::Focus {
                                        session: Some(session.to_owned()),
                                        target: pane.id.to_string(),
                                    })
                                    .await;
                            }
                            if let Some(bytes) = encode_mouse(mouse, pane) {
                                client.input(&pane.id, &bytes).await?;
                            }
                        }
                    }
                    Some(Ok(Event::FocusGained)) => {
                        host_focused = true;
                        if let Some(pane) = latest.as_ref().and_then(focused_pane)
                            && pane.focus_events
                        {
                            client.input(&pane.id, focus_event_sequence(true)).await?;
                        }
                    }
                    Some(Ok(Event::FocusLost)) => {
                        if host_focused
                            && let Some(pane) = latest.as_ref().and_then(focused_pane)
                            && pane.focus_events
                        {
                            client.input(&pane.id, focus_event_sequence(false)).await?;
                        }
                        host_focused = false;
                    }
                    Some(Ok(Event::Paste(text))) => {
                        if let Some(view) = scrollback.as_mut() {
                            if view.editing_search {
                                append_search_text(view, &text);
                                draw_scrollback(view, workspace_rows)?;
                            }
                            continue;
                        }
                        if let Some(pane) = latest.as_ref().and_then(focused_pane) {
                            let bytes = paste_bytes(&text, pane.bracketed_paste);
                            client.input(&pane.id, &bytes).await?;
                        }
                    }
                    Some(Err(_)) | None => break,
                }
            }
        }
    }
    if host_focused
        && let Some(pane) = latest.as_ref().and_then(focused_pane)
        && pane.focus_events
    {
        let _ = client.input(&pane.id, focus_event_sequence(false)).await;
    }
    let _ = client.detach().await;
    Ok(())
}

fn focus_event_sequence(gained: bool) -> &'static [u8] {
    if gained { b"\x1b[I" } else { b"\x1b[O" }
}

async fn sync_focus_change(
    client: &Arc<MuxClient>,
    previous: Option<&Snapshot>,
    current: &Snapshot,
    host_focused: bool,
) -> Result<()> {
    if !host_focused {
        return Ok(());
    }
    let previous_pane = previous.and_then(focused_pane);
    let current_pane = focused_pane(current);
    if previous_pane.map(|pane| &pane.id) == current_pane.map(|pane| &pane.id) {
        if let (Some(previous), Some(current)) = (previous_pane, current_pane)
            && current.focus_events
            && !previous.focus_events
        {
            client
                .input(&current.id, focus_event_sequence(true))
                .await?;
        }
        return Ok(());
    }
    if let Some(pane) = previous_pane
        && pane.focus_events
    {
        client.input(&pane.id, focus_event_sequence(false)).await?;
    }
    if let Some(pane) = current_pane
        && pane.focus_events
    {
        client.input(&pane.id, focus_event_sequence(true)).await?;
    }
    Ok(())
}

fn paste_bytes(text: &str, bracketed: bool) -> Vec<u8> {
    if !bracketed {
        return text.as_bytes().to_vec();
    }
    let mut bytes = Vec::with_capacity(text.len() + 12);
    bytes.extend_from_slice(b"\x1b[200~");
    bytes.extend_from_slice(text.as_bytes());
    bytes.extend_from_slice(b"\x1b[201~");
    bytes
}

fn sync_mouse_capture(snapshot: &Snapshot, enabled: &mut bool, viewer_open: bool) -> Result<()> {
    let needed = viewer_open
        || snapshot
            .panes
            .iter()
            .any(|pane| !pane.rect.is_empty() && pane.mouse_mode != vt100::MouseProtocolMode::None);
    if needed == *enabled {
        return Ok(());
    }
    if needed {
        execute!(std::io::stdout(), event::EnableMouseCapture)?;
    } else {
        execute!(std::io::stdout(), event::DisableMouseCapture)?;
    }
    *enabled = needed;
    Ok(())
}

fn mouse_button_bits(button: MouseButton) -> u8 {
    match button {
        MouseButton::Left => 0,
        MouseButton::Middle => 1,
        MouseButton::Right => 2,
    }
}

fn encode_mouse(mouse: MouseEvent, pane: &crate::render::SnapshotPane) -> Option<Vec<u8>> {
    let mode = pane.mouse_mode;
    let kind = mouse.kind;
    let scroll = matches!(
        kind,
        MouseEventKind::ScrollDown
            | MouseEventKind::ScrollUp
            | MouseEventKind::ScrollLeft
            | MouseEventKind::ScrollRight
    );
    let allowed = match mode {
        vt100::MouseProtocolMode::None => false,
        vt100::MouseProtocolMode::Press => matches!(kind, MouseEventKind::Down(_)) || scroll,
        vt100::MouseProtocolMode::PressRelease => {
            !matches!(kind, MouseEventKind::Drag(_) | MouseEventKind::Moved)
        }
        vt100::MouseProtocolMode::ButtonMotion => !matches!(kind, MouseEventKind::Moved),
        vt100::MouseProtocolMode::AnyMotion => true,
    };
    if !allowed {
        return None;
    }

    let (mut bits, release) = match kind {
        MouseEventKind::Down(button) => (mouse_button_bits(button), false),
        MouseEventKind::Up(button) => (mouse_button_bits(button), true),
        MouseEventKind::Drag(button) => (mouse_button_bits(button) + 32, false),
        MouseEventKind::Moved => (3 + 32, false),
        MouseEventKind::ScrollUp => (64, false),
        MouseEventKind::ScrollDown => (65, false),
        MouseEventKind::ScrollLeft => (66, false),
        MouseEventKind::ScrollRight => (67, false),
    };
    let mut modifier_bits = 0;
    if mouse.modifiers.contains(KeyModifiers::SHIFT) {
        modifier_bits += 4;
    }
    if mouse.modifiers.contains(KeyModifiers::ALT) {
        modifier_bits += 8;
    }
    if mouse.modifiers.contains(KeyModifiers::CONTROL) {
        modifier_bits += 16;
    }
    bits += modifier_bits;

    let x = mouse.column - pane.rect.x + 1;
    let y = mouse.row - pane.rect.y + 1;
    if pane.mouse_encoding == vt100::MouseProtocolEncoding::Sgr {
        let mut out = format!("\x1b[<{bits};{x};{y}").into_bytes();
        out.push(if release { b'm' } else { b'M' });
        return Some(out);
    }

    if release {
        bits = 3 + modifier_bits;
    }
    if pane.mouse_encoding == vt100::MouseProtocolEncoding::Default {
        let mut out = b"\x1b[M".to_vec();
        for value in [u16::from(bits), x, y] {
            out.push(u8::try_from(value).ok()?.checked_add(32)?);
        }
        return Some(out);
    }

    let mut out = b"\x1b[M".to_vec();
    for value in [u32::from(bits), u32::from(x), u32::from(y)] {
        let encoded = char::from_u32(value + 32)?;
        let mut bytes = [0; 4];
        out.extend_from_slice(encoded.encode_utf8(&mut bytes).as_bytes());
    }
    Some(out)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct TextPosition {
    line: usize,
    col: usize,
}

#[derive(Clone, Copy, Debug)]
struct Selection {
    anchor: TextPosition,
    head: TextPosition,
    active: bool,
}

impl Selection {
    fn bounds(self) -> (TextPosition, TextPosition) {
        if self.anchor <= self.head {
            (self.anchor, self.head)
        } else {
            (self.head, self.anchor)
        }
    }
}

struct ScrollbackView {
    text: String,
    lines: Vec<std::ops::Range<usize>>,
    offset: usize,
    query: Option<String>,
    draft: String,
    editing_search: bool,
    current_match: Option<usize>,
    selection: Option<Selection>,
}

impl ScrollbackView {
    fn new(text: String) -> Self {
        let mut lines = Vec::new();
        let mut start = 0;
        let trim_end = |mut end: usize, start: usize| {
            while end > start && text.as_bytes()[end - 1] == b'\r' {
                end -= 1;
            }
            end
        };
        for (index, byte) in text.bytes().enumerate() {
            if byte == b'\n' {
                lines.push(start..trim_end(index, start));
                start = index + 1;
            }
        }
        if start < text.len() {
            lines.push(start..trim_end(text.len(), start));
        }
        Self {
            text,
            lines,
            offset: 0,
            query: None,
            draft: String::new(),
            editing_search: false,
            current_match: None,
            selection: None,
        }
    }

    fn line(&self, index: usize) -> Option<&str> {
        self.lines.get(index).map(|range| &self.text[range.clone()])
    }

    fn max_offset(&self, rows: u16) -> usize {
        self.lines.len().saturating_sub(usize::from(rows))
    }

    fn end(&self) -> usize {
        self.lines.len().saturating_sub(self.offset)
    }

    fn start(&self, rows: u16) -> usize {
        self.end().saturating_sub(usize::from(rows))
    }

    fn clamp(&mut self, rows: u16) {
        self.offset = self.offset.min(self.max_offset(rows));
        self.current_match = None;
    }

    fn scroll_up(&mut self, amount: usize, rows: u16) {
        self.offset = (self.offset + amount).min(self.max_offset(rows));
        self.current_match = None;
    }

    fn scroll_down(&mut self, amount: usize) {
        self.offset = self.offset.saturating_sub(amount);
        self.current_match = None;
    }

    fn scroll_to_line(&mut self, line: usize, rows: u16) {
        let end = (line + usize::from(rows)).min(self.lines.len());
        self.offset = self.lines.len() - end;
        self.current_match = Some(line);
    }

    fn display_line_width(&self, line: usize) -> usize {
        self.line(line)
            .map(|line| line.chars().map(display_width).sum())
            .unwrap_or(0)
    }

    fn position_at(&self, row: u16, col: u16, rows: u16) -> Option<TextPosition> {
        if row >= rows {
            return None;
        }
        let index = self.start(rows) + usize::from(row);
        if index >= self.end() {
            return None;
        }
        let width = self.display_line_width(index);
        Some(TextPosition {
            line: index,
            col: usize::from(col).min(width),
        })
    }

    fn begin_selection(&mut self, position: TextPosition) {
        self.selection = Some(Selection {
            anchor: position,
            head: position,
            active: false,
        });
    }

    fn extend_selection(&mut self, position: TextPosition) {
        if let Some(selection) = self.selection.as_mut() {
            selection.head = position;
            selection.active = true;
        }
    }

    fn selected_text(&self) -> Option<String> {
        let selection = self.selection?;
        if !selection.active {
            return None;
        }
        let (start, end) = selection.bounds();
        let mut out = String::new();
        for line_index in start.line..=end.line.min(self.lines.len().saturating_sub(1)) {
            let Some(line) = self.line(line_index) else {
                continue;
            };
            let from = if line_index == start.line {
                byte_index_including_display_cell(line, start.col)
            } else {
                0
            };
            let to = if line_index == end.line {
                byte_index_after_display_cell(line, end.col)
            } else {
                line.len()
            };
            if line_index != start.line {
                out.push('\n');
            }
            if to > from {
                out.push_str(&line[from..to]);
            }
        }
        (!out.is_empty()).then_some(out)
    }

    fn finish_search(&mut self, rows: u16) {
        self.editing_search = false;
        if self.draft.is_empty() {
            return;
        }
        let query = self.draft.clone();
        if let Some(line) = find_backward(self, &query, self.end()) {
            self.scroll_to_line(line, rows);
        }
        self.query = Some(query);
        self.draft.clear();
    }

    fn search_next(&mut self, rows: u16, backwards: bool) {
        let Some(query) = self.query.clone() else {
            return;
        };
        let anchor = self.current_match.unwrap_or_else(|| self.start(rows));
        let line = if backwards {
            find_backward(self, &query, anchor)
        } else {
            find_forward(self, &query, anchor)
        };
        if let Some(line) = line {
            self.scroll_to_line(line, rows);
        }
    }
}

fn position_ascii_case_insensitive(text: &str, query: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let query = query.as_bytes();
    let (&first, rest) = query.split_first()?;
    let mut offset = 0;
    while let Some(found) = memchr::memchr2(
        first.to_ascii_lowercase(),
        first.to_ascii_uppercase(),
        &bytes[offset..],
    ) {
        let at = offset + found;
        if bytes.len() - at < query.len() {
            return None;
        }
        if bytes[at + 1..at + query.len()].eq_ignore_ascii_case(rest) {
            return Some(at);
        }
        offset = at + 1;
    }
    None
}

fn line_matches(line: &str, query: &str) -> bool {
    if query.is_ascii() {
        position_ascii_case_insensitive(line, query).is_some()
    } else {
        line.to_lowercase().contains(query)
    }
}

fn find_backward(view: &ScrollbackView, query: &str, before: usize) -> Option<usize> {
    let query = query.to_lowercase();
    let query = query.as_str();
    let before = before.min(view.lines.len());
    (0..before)
        .rev()
        .find(|&index| {
            view.line(index)
                .is_some_and(|line| line_matches(line, query))
        })
        .or_else(|| {
            (before..view.lines.len()).rev().find(|&index| {
                view.line(index)
                    .is_some_and(|line| line_matches(line, query))
            })
        })
}

fn find_forward(view: &ScrollbackView, query: &str, start: usize) -> Option<usize> {
    let query = query.to_lowercase();
    let query = query.as_str();
    let start = start.min(view.lines.len().saturating_sub(1));
    (start + 1..view.lines.len())
        .find(|&index| {
            view.line(index)
                .is_some_and(|line| line_matches(line, query))
        })
        .or_else(|| {
            (0..=start).find(|&index| {
                view.line(index)
                    .is_some_and(|line| line_matches(line, query))
            })
        })
}

fn byte_index_including_display_cell(line: &str, column: usize) -> usize {
    let mut used = 0;
    for (index, ch) in line.char_indices() {
        let width = display_width(ch);
        if width == 0 {
            continue;
        }
        if column < used + width {
            return index;
        }
        used += width;
    }
    line.len()
}

fn byte_index_after_display_cell(line: &str, column: usize) -> usize {
    let mut chars = line.char_indices().peekable();
    let mut used = 0;
    while let Some((index, ch)) = chars.next() {
        let width = display_width(ch);
        if width == 0 {
            continue;
        }
        if column < used + width {
            let mut end = index + ch.len_utf8();
            while let Some((_, next)) = chars.peek().copied() {
                if display_width(next) != 0 {
                    break;
                }
                chars.next();
                end += next.len_utf8();
            }
            return end;
        }
        used += width;
    }
    line.len()
}

fn display_width(ch: char) -> usize {
    unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0)
}

fn truncate_display(value: &str, width: usize) -> &str {
    let mut used = 0;
    for (index, ch) in value.char_indices() {
        let ch_width = display_width(ch);
        if used + ch_width > width {
            return &value[..index];
        }
        used += ch_width;
    }
    value
}

fn tail_display(value: &str, width: usize) -> &str {
    if width == 0 {
        return "";
    }
    let mut used = 0;
    let mut start = 0;
    for (index, ch) in value.char_indices().rev() {
        let ch_width = display_width(ch);
        if used + ch_width > width {
            start = index + ch.len_utf8();
            break;
        }
        used += ch_width;
    }
    &value[start..]
}

fn append_search_text(view: &mut ScrollbackView, text: &str) {
    view.draft.extend(
        text.chars()
            .map(|ch| if ch.is_control() { ' ' } else { ch }),
    );
}

fn handle_scrollback_key(view: &mut ScrollbackView, key: KeyEvent, rows: u16) -> bool {
    if view.editing_search {
        match key.code {
            KeyCode::Esc => {
                view.editing_search = false;
                view.draft.clear();
            }
            KeyCode::Enter => view.finish_search(rows),
            KeyCode::Backspace => {
                view.draft.pop();
            }
            KeyCode::Char(ch)
                if key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT =>
            {
                view.draft.push(ch);
            }
            _ => {}
        }
        return true;
    }

    let page = usize::from(rows.saturating_sub(1).max(1));
    match key.code {
        KeyCode::Up | KeyCode::Char('k') => view.scroll_up(1, rows),
        KeyCode::Down | KeyCode::Char('j') => view.scroll_down(1),
        KeyCode::PageUp => view.scroll_up(page, rows),
        KeyCode::PageDown => view.scroll_down(page),
        KeyCode::Home | KeyCode::Char('g') => {
            view.offset = view.max_offset(rows);
            view.current_match = None;
        }
        KeyCode::End | KeyCode::Char('G') => {
            view.offset = 0;
            view.current_match = None;
        }
        KeyCode::Char('/') => {
            view.editing_search = true;
            view.draft = view.query.clone().unwrap_or_default();
        }
        KeyCode::Char('n') => view.search_next(rows, false),
        KeyCode::Char('N') => view.search_next(rows, true),
        KeyCode::Char('y') => {
            if let Some(text) = view.selected_text() {
                write_terminal_clipboard(&text);
                view.selection = None;
            }
        }
        _ => return false,
    }
    true
}

async fn open_scrollback(
    client: &Arc<MuxClient>,
    session: &str,
    pane: &str,
    rows: u16,
) -> Result<Option<ScrollbackView>> {
    let Response::Capture(capture) = client
        .request(Request::Capture {
            pane: Some(pane.to_owned()),
            session: Some(session.to_owned()),
            window: None,
            format: crate::model::CaptureFormat::Text,
            trim: false,
            unwrap: false,
        })
        .await?
    else {
        bail!("unexpected mux response");
    };
    let bytes = base64::engine::general_purpose::STANDARD.decode(capture.bytes_base64)?;
    let text = match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(error) => String::from_utf8_lossy(error.as_bytes()).into_owned(),
    };
    let mut view = ScrollbackView::new(text);
    view.clamp(rows);
    Ok(Some(view))
}

fn write_terminal_clipboard(text: &str) {
    let encoded = base64::engine::general_purpose::STANDARD.encode(text.as_bytes());
    let mut out = std::io::stdout().lock();
    let _ = out.write_all(format!("\x1b]52;c;{encoded}\x07").as_bytes());
    let _ = out.flush();
}

fn write_scrollback_line(
    out: &mut impl std::io::Write,
    line: &str,
    cols: usize,
    selection: Option<(usize, usize)>,
) -> std::io::Result<()> {
    let Some((start_col, end_col)) = selection.filter(|(start, end)| end > start) else {
        out.write_all(truncate_display(line, cols).as_bytes())?;
        return Ok(());
    };
    let start = byte_index_including_display_cell(line, start_col);
    let end = end_col
        .checked_sub(1)
        .map(|last| byte_index_after_display_cell(line, last))
        .unwrap_or(start)
        .max(start);
    let prefix = truncate_display(&line[..start], cols);
    out.write_all(prefix.as_bytes())?;
    let used = prefix.chars().map(display_width).sum::<usize>();
    if used >= cols {
        return Ok(());
    }
    let selected = truncate_display(&line[start..end], cols - used);
    if !selected.is_empty() {
        out.write_all(b"\x1b[7m")?;
        out.write_all(selected.as_bytes())?;
        out.write_all(b"\x1b[27m")?;
    }
    let used = used + selected.chars().map(display_width).sum::<usize>();
    if used < cols && end < line.len() {
        out.write_all(truncate_display(&line[end..], cols - used).as_bytes())?;
    }
    Ok(())
}

fn draw_scrollback(view: &ScrollbackView, rows: u16) -> Result<()> {
    let cols = terminal::size()
        .map(|(cols, _)| usize::from(cols))
        .unwrap_or(80);
    let mut out = std::io::stdout().lock();
    out.write_all(b"\x1b[?25l")?;
    let end = view.lines.len().saturating_sub(view.offset);
    let start = end.saturating_sub(usize::from(rows));
    for row in 0..rows {
        write_move(&mut out, 0, row)?;
        out.write_all(b"\x1b[K")?;
        let index = start + usize::from(row);
        if index < end
            && let Some(line) = view.line(index)
        {
            let selection = view.selection.and_then(|selection| {
                if !selection.active {
                    return None;
                }
                let (start, end) = selection.bounds();
                if index < start.line || index > end.line {
                    return None;
                }
                let width = line.chars().map(display_width).sum::<usize>();
                let start_col = if index == start.line { start.col } else { 0 };
                let end_col = if index == end.line {
                    end.col.saturating_add(1)
                } else {
                    width
                };
                Some((start_col.min(width), end_col.min(width)))
            });
            write_scrollback_line(&mut out, line, cols, selection)?;
        }
    }
    write_move(&mut out, 0, rows)?;
    out.write_all(b"\x1b[7m\x1b[2K")?;
    let max = view.max_offset(rows);
    let position = ((max - view.offset) * 100).checked_div(max).unwrap_or(100);
    let status = if view.editing_search {
        format!("/{}", tail_display(&view.draft, cols.saturating_sub(1)))
    } else {
        let search = view
            .query
            .as_ref()
            .map(|query| format!("  /{query}  n/N next"))
            .unwrap_or_default();
        format!(
            " scrollback {position}%  {} lines{search}  |  q/Esc exit  / search  drag select  y copy ",
            view.lines.len()
        )
    };
    out.write_all(truncate_display(&status, cols).as_bytes())?;
    out.write_all(b"\x1b[m")?;
    out.flush()?;
    Ok(())
}

fn focused_pane(snapshot: &Snapshot) -> Option<&crate::render::SnapshotPane> {
    snapshot
        .panes
        .iter()
        .find(|pane| pane.focused)
        .or_else(|| snapshot.panes.first())
}

async fn handle_prefix(
    client: &Arc<MuxClient>,
    session: &str,
    key: KeyEvent,
    latest: &Option<Snapshot>,
    workspace_rows: u16,
    scrollback: &mut Option<ScrollbackView>,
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
        KeyCode::Char('[') => {
            if let Some(pane) = latest.as_ref().and_then(focused_pane) {
                *scrollback =
                    open_scrollback(client, session, &pane.id.to_string(), workspace_rows).await?;
                if let Some(view) = scrollback.as_ref() {
                    draw_scrollback(view, workspace_rows)?;
                }
            }
        }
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
                        targets: vec![pane.id.to_string()],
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
        " {} / {}  |  Ctrl-B d detach  c window  n/p pane  z zoom  x close  [ scroll ",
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

fn xterm_modifier(modifiers: KeyModifiers) -> Option<u8> {
    let mut bits = 0;
    if modifiers.contains(KeyModifiers::SHIFT) {
        bits += 1;
    }
    if modifiers.contains(KeyModifiers::ALT) {
        bits += 2;
    }
    if modifiers.contains(KeyModifiers::CONTROL) {
        bits += 4;
    }
    (bits != 0).then_some(bits + 1)
}

fn modified_special_key(key: KeyEvent, application_cursor: bool) -> Option<Vec<u8>> {
    let modifier = xterm_modifier(key.modifiers);
    let sequence = match key.code {
        KeyCode::Up
        | KeyCode::Down
        | KeyCode::Right
        | KeyCode::Left
        | KeyCode::Home
        | KeyCode::End => {
            let final_byte = match key.code {
                KeyCode::Up => b'A',
                KeyCode::Down => b'B',
                KeyCode::Right => b'C',
                KeyCode::Left => b'D',
                KeyCode::Home => b'H',
                KeyCode::End => b'F',
                _ => unreachable!(),
            };
            if let Some(modifier) = modifier {
                format!("\x1b[1;{modifier}{}", final_byte as char).into_bytes()
            } else if application_cursor {
                vec![0x1b, b'O', final_byte]
            } else {
                vec![0x1b, b'[', final_byte]
            }
        }
        KeyCode::F(1..=4) => {
            let final_byte = match key.code {
                KeyCode::F(1) => b'P',
                KeyCode::F(2) => b'Q',
                KeyCode::F(3) => b'R',
                KeyCode::F(4) => b'S',
                _ => unreachable!(),
            };
            if let Some(modifier) = modifier {
                format!("\x1b[1;{modifier}{}", final_byte as char).into_bytes()
            } else {
                vec![0x1b, b'O', final_byte]
            }
        }
        KeyCode::F(5..=12) => {
            let number = match key.code {
                KeyCode::F(5) => 15,
                KeyCode::F(6) => 17,
                KeyCode::F(7) => 18,
                KeyCode::F(8) => 19,
                KeyCode::F(9) => 20,
                KeyCode::F(10) => 21,
                KeyCode::F(11) => 23,
                KeyCode::F(12) => 24,
                _ => unreachable!(),
            };
            if let Some(modifier) = modifier {
                format!("\x1b[{number};{modifier}~").into_bytes()
            } else {
                format!("\x1b[{number}~").into_bytes()
            }
        }
        KeyCode::Insert | KeyCode::Delete | KeyCode::PageUp | KeyCode::PageDown => {
            let number = match key.code {
                KeyCode::Insert => 2,
                KeyCode::Delete => 3,
                KeyCode::PageUp => 5,
                KeyCode::PageDown => 6,
                _ => unreachable!(),
            };
            if let Some(modifier) = modifier {
                format!("\x1b[{number};{modifier}~").into_bytes()
            } else {
                format!("\x1b[{number}~").into_bytes()
            }
        }
        _ => return None,
    };
    Some(sequence)
}

pub fn encode_key(key: KeyEvent, application_cursor: bool) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let special_key = modified_special_key(key, application_cursor);
    if key.modifiers.contains(KeyModifiers::ALT) && special_key.is_none() {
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
        | KeyCode::F(_) => out.extend_from_slice(&special_key?),
        _ => return None,
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{PaneId, PaneStatus, Rect};

    fn pane(
        mode: vt100::MouseProtocolMode,
        encoding: vt100::MouseProtocolEncoding,
    ) -> crate::render::SnapshotPane {
        crate::render::SnapshotPane {
            id: PaneId::new(),
            rect: Rect {
                x: 10,
                y: 5,
                cols: 20,
                rows: 10,
            },
            focused: true,
            status: PaneStatus::Running,
            cursor_row: 0,
            cursor_col: 0,
            cursor_visible: true,
            bracketed_paste: false,
            focus_events: false,
            application_cursor: false,
            mouse_mode: mode,
            mouse_encoding: encoding,
            rows: Vec::new(),
        }
    }

    fn mouse(kind: MouseEventKind) -> MouseEvent {
        MouseEvent {
            kind,
            column: 12,
            row: 8,
            modifiers: KeyModifiers::NONE,
        }
    }

    #[test]
    fn paste_is_wrapped_only_when_the_pane_requests_it() {
        assert_eq!(paste_bytes("abc", false), b"abc");
        assert_eq!(paste_bytes("abc", true), b"\x1b[200~abc\x1b[201~");
    }

    #[test]
    fn modified_special_keys_use_xterm_modifier_parameters() {
        assert_eq!(
            encode_key(KeyEvent::new(KeyCode::Right, KeyModifiers::CONTROL), false),
            Some(b"\x1b[1;5C".to_vec())
        );
        assert_eq!(
            encode_key(KeyEvent::new(KeyCode::Left, KeyModifiers::ALT), false),
            Some(b"\x1b[1;3D".to_vec())
        );
        assert_eq!(
            encode_key(
                KeyEvent::new(KeyCode::Home, KeyModifiers::SHIFT | KeyModifiers::CONTROL),
                false,
            ),
            Some(b"\x1b[1;6H".to_vec())
        );
        assert_eq!(
            encode_key(KeyEvent::new(KeyCode::Delete, KeyModifiers::CONTROL), false),
            Some(b"\x1b[3;5~".to_vec())
        );
    }

    #[test]
    fn function_keys_use_xterm_numbers_and_modifiers() {
        assert_eq!(
            encode_key(KeyEvent::new(KeyCode::F(5), KeyModifiers::NONE), false),
            Some(b"\x1b[15~".to_vec())
        );
        assert_eq!(
            encode_key(KeyEvent::new(KeyCode::F(5), KeyModifiers::SHIFT), false),
            Some(b"\x1b[15;2~".to_vec())
        );
        assert_eq!(
            encode_key(KeyEvent::new(KeyCode::F(1), KeyModifiers::CONTROL), false),
            Some(b"\x1b[1;5P".to_vec())
        );
    }

    #[test]
    fn application_cursor_changes_cursor_key_sequences() {
        let key = KeyEvent::new(KeyCode::Up, KeyModifiers::NONE);
        assert_eq!(encode_key(key, false), Some(b"\x1b[A".to_vec()));
        assert_eq!(encode_key(key, true), Some(b"\x1bOA".to_vec()));
    }

    #[test]
    fn focus_event_sequences_match_xterm() {
        assert_eq!(focus_event_sequence(true), b"\x1b[I");
        assert_eq!(focus_event_sequence(false), b"\x1b[O");
    }

    #[test]
    fn sgr_mouse_events_use_local_pane_coordinates() {
        let pane = pane(
            vt100::MouseProtocolMode::AnyMotion,
            vt100::MouseProtocolEncoding::Sgr,
        );
        assert_eq!(
            encode_mouse(mouse(MouseEventKind::Down(MouseButton::Left)), &pane),
            Some(b"\x1b[<0;3;4M".to_vec())
        );
        assert_eq!(
            encode_mouse(mouse(MouseEventKind::Up(MouseButton::Left)), &pane),
            Some(b"\x1b[<0;3;4m".to_vec())
        );
    }

    #[test]
    fn legacy_mouse_events_use_offset_bytes() {
        let pane = pane(
            vt100::MouseProtocolMode::PressRelease,
            vt100::MouseProtocolEncoding::Default,
        );
        assert_eq!(
            encode_mouse(mouse(MouseEventKind::Down(MouseButton::Left)), &pane),
            Some(b"\x1b[M #$".to_vec())
        );
    }

    #[test]
    fn mouse_mode_filters_motion_events() {
        let press = pane(
            vt100::MouseProtocolMode::Press,
            vt100::MouseProtocolEncoding::Sgr,
        );
        assert_eq!(encode_mouse(mouse(MouseEventKind::Moved), &press), None);
        let any = pane(
            vt100::MouseProtocolMode::AnyMotion,
            vt100::MouseProtocolEncoding::Sgr,
        );
        assert!(encode_mouse(mouse(MouseEventKind::Moved), &any).is_some());
    }

    #[test]
    fn scrollback_offsets_are_bounded_by_visible_rows() {
        let mut view = ScrollbackView::new("one\ntwo\nthree\nfour\n".into());
        assert_eq!(view.lines.len(), 4);
        view.scroll_up(99, 3);
        assert_eq!(view.offset, 1);
        view.scroll_down(99);
        assert_eq!(view.offset, 0);
    }

    #[test]
    fn scrollback_search_wraps_and_scrolls_to_matches() {
        let mut view = ScrollbackView::new("alpha\nbeta\ngamma\nAlpha\ndelta\n".into());
        assert_eq!(find_backward(&view, "alpha", view.end()), Some(3));
        view.scroll_to_line(3, 2);
        assert!(view.offset <= 1);
        assert_eq!(find_forward(&view, "alpha", view.start(2)), Some(0));
    }

    #[test]
    fn scrollback_repeat_search_advances_from_the_current_match() {
        let mut view = ScrollbackView::new("match\n1\n2\n3\n4\n5\n6\n7\nmatch".into());
        view.query = Some("match".into());
        view.scroll_to_line(9, 3);
        assert_eq!(view.offset, 0);
        view.search_next(3, false);
        assert_eq!(view.current_match, Some(0));
    }

    #[test]
    fn scrollback_status_truncation_keeps_search_tail() {
        assert_eq!(truncate_display("abcdef", 3), "abc");
        assert_eq!(tail_display("abcdef", 3), "def");
        assert_eq!(tail_display("a中b", 2), "b");
    }

    #[test]
    fn scrollback_search_paste_sanitizes_control_characters() {
        let mut view = ScrollbackView::new("one\n".into());
        append_search_text(&mut view, "he\nllo\t!");
        assert_eq!(view.draft, "he llo !");
    }

    #[test]
    fn scrollback_manual_scrolling_reanchors_repeat_search() {
        let mut view = ScrollbackView::new("match\n1\n2\nmatch\n4\n5".into());
        view.query = Some("match".into());
        view.scroll_to_line(3, 2);
        view.scroll_up(1, 2);
        assert_eq!(view.current_match, None);
        view.search_next(3, true);
        assert_eq!(view.current_match, Some(0));
    }

    #[test]
    fn scrollback_search_editing_accepts_text_and_finishes() {
        let mut view = ScrollbackView::new("one\ntwo\nthree\n".into());
        assert!(handle_scrollback_key(
            &mut view,
            KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE),
            2
        ));
        assert!(view.editing_search);
        for ch in "two".chars() {
            handle_scrollback_key(
                &mut view,
                KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE),
                2,
            );
        }
        handle_scrollback_key(
            &mut view,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            2,
        );
        assert!(!view.editing_search);
        assert_eq!(view.query.as_deref(), Some("two"));
    }

    #[test]
    fn scrollback_selection_copies_multiline_text() {
        let mut view = ScrollbackView::new("alpha\nbeta\ngamma\n".into());
        view.begin_selection(TextPosition { line: 0, col: 2 });
        view.extend_selection(TextPosition { line: 2, col: 4 });
        assert_eq!(view.selected_text().as_deref(), Some("pha\nbeta\ngamma"));
    }

    #[test]
    fn scrollback_blank_space_drag_starts_after_short_line() {
        let mut view = ScrollbackView::new("ab\nxy\n".into());
        let start = view.position_at(0, 10, 2).unwrap();
        let end = view.position_at(1, 1, 2).unwrap();
        view.begin_selection(start);
        view.extend_selection(end);
        assert_eq!(view.selected_text().as_deref(), Some("\nxy"));
    }

    #[test]
    fn scrollback_selection_starting_in_wide_character_includes_it() {
        let mut view = ScrollbackView::new("a🙂z\n".into());
        view.begin_selection(TextPosition { line: 0, col: 2 });
        view.extend_selection(TextPosition { line: 0, col: 3 });
        assert_eq!(view.selected_text().as_deref(), Some("🙂z"));
    }

    #[test]
    fn scrollback_selection_includes_wide_characters() {
        let mut view = ScrollbackView::new("a🙂z\n".into());
        view.begin_selection(TextPosition { line: 0, col: 0 });
        view.extend_selection(TextPosition { line: 0, col: 1 });
        assert_eq!(view.selected_text().as_deref(), Some("a🙂"));
    }

    #[test]
    fn scrollback_selection_includes_the_final_cell() {
        let mut view = ScrollbackView::new("abc\n".into());
        view.begin_selection(TextPosition { line: 0, col: 0 });
        view.extend_selection(TextPosition { line: 0, col: 2 });
        assert_eq!(view.selected_text().as_deref(), Some("abc"));
    }

    #[test]
    fn scrollback_display_boundaries_include_combining_marks() {
        assert_eq!(byte_index_after_display_cell("e\u{301}x", 0), 3);
        assert_eq!(&"e\u{301}x"[..3], "e\u{301}");
    }

    #[test]
    fn scrollback_selection_rendering_highlights_only_the_match() {
        let mut out = Vec::new();
        write_scrollback_line(&mut out, "abcdef", 4, Some((1, 3))).unwrap();
        assert_eq!(out, b"a\x1b[7mbc\x1b[27md");
    }

    #[test]
    fn scrollback_selection_honors_display_columns() {
        let mut view = ScrollbackView::new("abc\n".into());
        view.begin_selection(TextPosition { line: 0, col: 1 });
        view.extend_selection(TextPosition { line: 0, col: 4 });
        assert_eq!(view.selected_text().as_deref(), Some("bc"));
    }

    #[test]
    fn scrollback_keys_page_and_jump() {
        let mut view = ScrollbackView::new("1\n2\n3\n4\n5\n6\n7\n8".into());
        assert!(handle_scrollback_key(
            &mut view,
            KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE),
            3
        ));
        assert_eq!(view.offset, 2);
        assert!(handle_scrollback_key(
            &mut view,
            KeyEvent::new(KeyCode::Char('G'), KeyModifiers::SHIFT),
            3
        ));
        assert_eq!(view.offset, 0);
    }
}
