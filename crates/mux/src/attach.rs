use base64::Engine as _;
use unicode_width::UnicodeWidthChar;

use crate::client::MuxClient;
use crate::model::CaptureFormat;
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

pub(crate) fn parse_prefix_key(value: &str) -> Result<char> {
    let key = value.trim().to_ascii_lowercase();
    let key = key
        .strip_prefix("ctrl-")
        .or_else(|| key.strip_prefix("c-"))
        .unwrap_or(&key);
    let mut chars = key.chars();
    let Some(ch) = chars.next() else {
        bail!("mux prefix cannot be empty");
    };
    if chars.next().is_some() || !ch.is_ascii_alphabetic() {
        bail!("mux prefix must be a control letter such as ctrl-a or ctrl-b");
    }
    Ok(ch)
}

fn matches_prefix(key: KeyEvent, prefix: char) -> bool {
    key.code == KeyCode::Char(prefix) && key.modifiers == KeyModifiers::CONTROL
}

fn prefix_label(prefix: char) -> String {
    format!("Ctrl-{}", prefix.to_ascii_uppercase())
}

struct ScrollbackView {
    pane: crate::model::PaneId,
    lines: Vec<String>,
    search_lines: Vec<String>,
    line_starts: Vec<usize>,
    offset: usize,
    search: String,
    search_match: Option<usize>,
    searching: bool,
    cols: u16,
    rows: u16,
}

impl ScrollbackView {
    fn height(&self) -> usize {
        usize::from(self.rows.saturating_sub(1).max(1))
    }

    fn max_offset(&self) -> usize {
        self.lines.len().saturating_sub(self.height())
    }

    fn clamp(&mut self) {
        self.offset = self.offset.min(self.max_offset());
    }

    fn scroll_lines(&mut self, amount: usize, up: bool) {
        if up {
            self.offset = (self.offset + amount).min(self.max_offset());
        } else {
            self.offset = self.offset.saturating_sub(amount);
        }
    }
}

fn fit_terminal_line(line: &str, cols: u16) -> String {
    let cols = usize::from(cols);
    let mut width = 0;
    let mut end = line.len();
    for (index, ch) in line.char_indices() {
        let ch_width = UnicodeWidthChar::width(ch).unwrap_or(0);
        if width + ch_width > cols {
            end = index;
            break;
        }
        width += ch_width;
    }
    line[..end].to_owned()
}

fn visible_scrollback_lines(view: &ScrollbackView) -> Vec<&str> {
    let end = view.lines.len().saturating_sub(view.offset);
    let start = end.saturating_sub(view.height());
    view.lines[start..end].iter().map(String::as_str).collect()
}

fn reflow_terminal_lines(lines: &[String], cols: u16) -> (Vec<String>, Vec<usize>) {
    let cols = usize::from(cols.max(1));
    let mut wrapped = Vec::new();
    let mut starts = Vec::new();
    for line in lines {
        starts.push(wrapped.len());
        let mut width = 0;
        let mut start = 0;
        let mut used = false;
        for (index, ch) in line.char_indices() {
            let ch_width = UnicodeWidthChar::width(ch).unwrap_or(0).max(1);
            if width + ch_width > cols {
                wrapped.push(line[start..index].to_owned());
                start = index;
                width = 0;
                used = true;
            }
            width += ch_width;
        }
        if start < line.len() || !used {
            wrapped.push(line[start..].to_owned());
        }
    }
    (wrapped, starts)
}

fn search_matches(lines: &[String], query: &str) -> Vec<usize> {
    if query.is_empty() {
        return Vec::new();
    }
    lines
        .iter()
        .enumerate()
        .filter_map(|(index, line)| line.contains(query).then_some(index))
        .collect()
}

fn scrollback_top_line(view: &ScrollbackView) -> usize {
    let end = view.lines.len().saturating_sub(view.offset);
    end.saturating_sub(view.height())
}

fn logical_line_at_display(view: &ScrollbackView, display: usize) -> usize {
    match view.line_starts.binary_search(&display) {
        Ok(index) => index,
        Err(index) => index.saturating_sub(1),
    }
}

fn set_scrollback_top_line(view: &mut ScrollbackView, line: usize) {
    view.offset = view
        .lines
        .len()
        .saturating_sub(view.height())
        .saturating_sub(line);
    view.clamp();
}

fn jump_search(view: &mut ScrollbackView, backwards: bool) {
    let matches = search_matches(&view.search_lines, &view.search);
    if matches.is_empty() {
        view.search_match = None;
        return;
    }
    let target = if let Some(current) = view.search_match
        && let Some(position) = matches.iter().position(|index| *index == current)
    {
        let len = matches.len();
        if backwards {
            matches[(position + len - 1) % len]
        } else {
            matches[(position + 1) % len]
        }
    } else {
        let current = logical_line_at_display(view, scrollback_top_line(view));
        if backwards {
            matches
                .iter()
                .rev()
                .copied()
                .find(|index| *index < current)
                .unwrap_or(*matches.last().unwrap())
        } else {
            matches
                .iter()
                .copied()
                .find(|index| *index > current)
                .unwrap_or(matches[0])
        }
    };
    view.search_match = Some(target);
    let display_target = view.line_starts.get(target).copied().unwrap_or(target);
    set_scrollback_top_line(view, display_target);
}

fn copy_to_terminal_clipboard(text: &str) -> Result<()> {
    let encoded = base64::engine::general_purpose::STANDARD.encode(text);
    let mut out = std::io::stdout().lock();
    write!(out, "\x1b]52;c;{encoded}\x07")?;
    out.flush()?;
    Ok(())
}

async fn capture_scrollback(
    client: &Arc<MuxClient>,
    session: &str,
    pane: crate::model::PaneId,
) -> Result<ScrollbackView> {
    let Response::Capture(capture) = client
        .request(Request::Capture {
            pane: Some(pane.to_string()),
            session: Some(session.to_owned()),
            window: None,
            format: CaptureFormat::Text,
            trim: false,
            unwrap: true,
        })
        .await?
    else {
        bail!("unexpected mux capture response");
    };
    let bytes = base64::engine::general_purpose::STANDARD.decode(capture.bytes_base64)?;
    let text = String::from_utf8_lossy(&bytes);
    let (cols, rows) = terminal::size()?;
    let search_lines: Vec<String> = text.lines().map(str::to_owned).collect();
    let (lines, line_starts) = reflow_terminal_lines(&search_lines, cols);
    let mut view = ScrollbackView {
        pane,
        lines,
        search_lines,
        line_starts,
        offset: 0,
        search: String::new(),
        search_match: None,
        searching: false,
        cols,
        rows,
    };
    view.clamp();
    Ok(view)
}

fn draw_scrollback(view: &ScrollbackView) -> Result<()> {
    let mut out = std::io::stdout().lock();
    out.write_all(b"\x1b[?25l")?;
    let height = view.height();
    let end = view.lines.len().saturating_sub(view.offset);
    let start = end.saturating_sub(height);
    for screen_row in 0..height {
        write_move(&mut out, 0, screen_row as u16)?;
        out.write_all(b"\x1b[K")?;
        let index = start + screen_row;
        if index < end
            && let Some(line) = view.lines.get(index)
        {
            out.write_all(fit_terminal_line(line, view.cols).as_bytes())?;
        }
    }
    write_move(&mut out, 0, u16::try_from(height).unwrap_or(u16::MAX))?;
    out.write_all(b"\x1b[7m\x1b[2K")?;
    let status = if view.searching {
        format!(" /{}", view.search)
    } else {
        format!(
            " scrollback {}  {}/{}  |  Up/Down/PgUp/PgDn scroll  / search  n/N match  y copy page  r refresh  q/Esc close ",
            view.pane.short(),
            end.min(view.lines.len()),
            view.lines.len()
        )
    };
    out.write_all(fit_terminal_line(&status, view.cols).as_bytes())?;
    out.write_all(b"\x1b[m")?;
    out.flush()?;
    Ok(())
}

pub async fn attach(client: Arc<MuxClient>, session: &str, prefix_key: char) -> Result<()> {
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
        draw(&snapshot, prefix_key)?;
        latest = Some(snapshot);
    }
    let mut scrollback: Option<ScrollbackView> = None;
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
                        if scrollback.is_none() {
                            draw(&snapshot, prefix_key)?;
                        }
                        latest = Some(snapshot);
                    }
            }
            key = events.next() => {
                match key {
                    Some(Ok(Event::Key(key))) => {
                        if let Some(view) = scrollback.as_mut() {
                            if view.searching {
                                match key.code {
                                    KeyCode::Enter => {
                                        view.searching = false;
                                        jump_search(view, false);
                                    }
                                    KeyCode::Esc => view.searching = false,
                                    KeyCode::Backspace => {
                                        view.search.pop();
                                        view.search_match = None;
                                    }
                                    KeyCode::Char(ch) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                                        view.search.push(ch);
                                        view.search_match = None;
                                    }
                                    _ => {}
                                }
                                draw_scrollback(view)?;
                                continue;
                            }
                            let page = view.height().saturating_sub(1).max(1);
                            let mut close = false;
                            match key.code {
                                KeyCode::Esc | KeyCode::Char('q') => close = true,
                                KeyCode::Up | KeyCode::Char('k') => view.scroll_lines(1, true),
                                KeyCode::Down | KeyCode::Char('j') => view.scroll_lines(1, false),
                                KeyCode::PageUp => view.scroll_lines(page, true),
                                KeyCode::PageDown => view.scroll_lines(page, false),
                                KeyCode::Home | KeyCode::Char('g') => view.offset = view.max_offset(),
                                KeyCode::End | KeyCode::Char('G') => view.offset = 0,
                                KeyCode::Char('/') => {
                                    view.search.clear();
                                    view.searching = true;
                                }
                                KeyCode::Char('n') => jump_search(view, false),
                                KeyCode::Char('N') => jump_search(view, true),
                                KeyCode::Char('y') => {
                                    let text = visible_scrollback_lines(view).join("\n");
                                    let _ = copy_to_terminal_clipboard(&text);
                                }
                                KeyCode::Char('r') => {
                                    match capture_scrollback(&client, session, view.pane.clone()).await {
                                        Ok(mut refreshed) => {
                                            refreshed.offset = view.offset;
                                            refreshed.search = view.search.clone();
                                            refreshed.searching = view.searching;
                                            refreshed.clamp();
                                            *view = refreshed;
                                        }
                                        Err(error) => {
                                            view.lines = vec![format!("could not refresh scrollback: {error}")];
                                            view.offset = 0;
                                            view.searching = false;
                                        }
                                    }
                                }
                                _ => {}
                            }
                            if close {
                                scrollback = None;
                                if let Some(snapshot) = latest.as_ref() {
                                    draw(snapshot, prefix_key)?;
                                }
                            } else if let Some(view) = scrollback.as_ref() {
                                draw_scrollback(view)?;
                            }
                            continue;
                        }
                        if prefix {
                            prefix = false;
                            if key.code == KeyCode::Char('[') {
                                if let Some(pane) = latest.as_ref().and_then(focused_pane) {
                                    match capture_scrollback(&client, session, pane.clone()).await {
                                        Ok(view) => {
                                            draw_scrollback(&view)?;
                                            scrollback = Some(view);
                                        }
                                        Err(error) => {
                                            let (cols, rows) = terminal::size()?;
                                            let view = ScrollbackView {
                                                pane,
                                                lines: vec![format!("could not read scrollback: {error}")],
                                                search_lines: vec![format!("could not read scrollback: {error}")],
                                                line_starts: vec![0],
                                                offset: 0,
                                                search: String::new(),
                                                search_match: None,
                                                searching: false,
                                                cols,
                                                rows,
                                            };
                                            draw_scrollback(&view)?;
                                            scrollback = Some(view);
                                        }
                                    }
                                }
                            } else if handle_prefix(&client, session, key, &latest).await? {
                                break;
                            }
                        } else if matches_prefix(key, prefix_key) {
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
                        if let Some(view) = scrollback.as_mut() {
                            let at_bottom = view.offset == 0;
                            let logical = logical_line_at_display(view, scrollback_top_line(view));
                            view.cols = cols;
                            view.rows = rows;
                            let (lines, starts) = reflow_terminal_lines(&view.search_lines, cols);
                            view.lines = lines;
                            view.line_starts = starts;
                            if at_bottom {
                                view.offset = 0;
                            } else {
                                let display = view.line_starts.get(logical).copied().unwrap_or(0);
                                set_scrollback_top_line(view, display);
                            }
                            view.clamp();
                            draw_scrollback(view)?;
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
                    Some(Ok(Event::Paste(text))) => {
                        if let Some(view) = scrollback.as_mut() {
                            if view.searching {
                                view.search.push_str(&text);
                                view.search_match = None;
                                draw_scrollback(view)?;
                            }
                            continue;
                        }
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

fn draw(snapshot: &Snapshot, prefix_key: char) -> Result<()> {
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
        " {} / {}  |  {} d detach  c window  n/p pane  z zoom  x close  [ scrollback ",
        snapshot.session_label,
        snapshot.window_label,
        prefix_label(prefix_key)
    );
    out.write_all(fit_terminal_line(&status, snapshot.cols).as_bytes())?;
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
    use super::{
        ScrollbackView, fit_terminal_line, jump_search, parse_prefix_key, reflow_terminal_lines,
        scrollback_top_line, search_matches, visible_scrollback_lines,
    };

    #[test]
    fn parses_control_prefix_letters() {
        assert_eq!(parse_prefix_key("ctrl-a").unwrap(), 'a');
        assert_eq!(parse_prefix_key("C-Z").unwrap(), 'z');
        assert_eq!(parse_prefix_key("b").unwrap(), 'b');
        assert!(parse_prefix_key("ctrl-1").is_err());
        assert!(parse_prefix_key("ctrl-ab").is_err());
    }

    #[test]
    fn scrollback_offsets_clamp_to_retained_lines() {
        let mut view = ScrollbackView {
            pane: crate::model::PaneId::new(),
            lines: (0..10).map(|line| line.to_string()).collect(),
            search_lines: (0..10).map(|line| line.to_string()).collect(),
            line_starts: (0..10).collect(),
            offset: 0,
            search: String::new(),
            search_match: None,
            searching: false,
            cols: 80,
            rows: 6,
        };
        assert_eq!(view.height(), 5);
        view.scroll_lines(20, true);
        assert_eq!(view.offset, 5);
        view.scroll_lines(20, false);
        assert_eq!(view.offset, 0);
    }

    #[test]
    fn terminal_lines_fit_width_without_splitting_unicode() {
        assert_eq!(fit_terminal_line("abcdef", 3), "abc");
        assert_eq!(fit_terminal_line("a漢字", 3), "a漢");
    }

    #[test]
    fn scrollback_visible_lines_follow_bottom_offset() {
        let view = ScrollbackView {
            pane: crate::model::PaneId::new(),
            lines: (0..10).map(|line| line.to_string()).collect(),
            search_lines: (0..10).map(|line| line.to_string()).collect(),
            line_starts: (0..10).collect(),
            offset: 2,
            search: String::new(),
            search_match: None,
            searching: false,
            cols: 80,
            rows: 5,
        };
        assert_eq!(visible_scrollback_lines(&view), ["4", "5", "6", "7"]);
    }

    #[test]
    fn scrollback_search_wraps_between_matches() {
        let mut view = ScrollbackView {
            pane: crate::model::PaneId::new(),
            lines: (0..20)
                .map(|line| {
                    if line == 3 || line == 18 {
                        format!("needle {line}")
                    } else {
                        line.to_string()
                    }
                })
                .collect(),
            search_lines: (0..20)
                .map(|line| {
                    if line == 3 || line == 18 {
                        format!("needle {line}")
                    } else {
                        line.to_string()
                    }
                })
                .collect(),
            line_starts: (0..20).collect(),
            offset: 0,
            search: "needle".into(),
            search_match: None,
            searching: false,
            cols: 80,
            rows: 6,
        };
        jump_search(&mut view, false);
        assert_eq!(scrollback_top_line(&view), 15);
        jump_search(&mut view, false);
        assert_eq!(scrollback_top_line(&view), 3);
        jump_search(&mut view, false);
        assert_eq!(scrollback_top_line(&view), 15);
        jump_search(&mut view, true);
        assert_eq!(scrollback_top_line(&view), 3);
    }

    #[test]
    fn scrollback_reflow_preserves_logical_search_lines() {
        let logical = vec!["hard".to_owned(), "wrapneedlearound".to_owned()];
        let (rows, starts) = reflow_terminal_lines(&logical, 5);
        assert_eq!(rows, ["hard", "wrapn", "eedle", "aroun", "d"]);
        assert_eq!(starts, [0, 1]);
        assert_eq!(search_matches(&logical, "needlear"), [1]);
    }
}
