use super::PaneId;
use std::time::Instant;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectionMode {
    Char,
    Word,
    Line,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MouseSelection {
    pub pane: PaneId,
    pub anchor: (u16, u16),
    pub head: (u16, u16),
    pub mode: SelectionMode,
    pub active: bool,
}

impl MouseSelection {
    pub fn normalized(&self) -> ((u16, u16), (u16, u16)) {
        if (self.anchor.1, self.anchor.0) <= (self.head.1, self.head.0) {
            (self.anchor, self.head)
        } else {
            (self.head, self.anchor)
        }
    }

    pub fn contains_cell(&self, pane: PaneId, col: u16, row: u16) -> bool {
        if self.pane != pane {
            return false;
        }
        let ((start_col, start_row), (end_col, end_row)) = self.normalized();
        if row < start_row || row > end_row {
            return false;
        }
        if start_row == end_row {
            col >= start_col && col <= end_col
        } else if row == start_row {
            col >= start_col
        } else if row == end_row {
            col <= end_col
        } else {
            true
        }
    }

    pub fn is_non_empty(&self) -> bool {
        matches!(self.mode, SelectionMode::Word | SelectionMode::Line) || self.anchor != self.head
    }
}

#[derive(Clone, Copy, Debug)]
pub struct LastClick {
    pub pane: PaneId,
    pub col: u16,
    pub row: u16,
    pub count: u8,
    pub at: Instant,
}

impl LastClick {
    pub fn next_count(&self, pane: PaneId, col: u16, row: u16, now: Instant) -> u8 {
        if self.pane == pane
            && self.col == col
            && self.row == row
            && now.duration_since(self.at).as_millis() <= 400
        {
            match self.count {
                1 => 2,
                2 => 3,
                _ => 1,
            }
        } else {
            1
        }
    }
}

fn is_token_char(ch: char) -> bool {
    ch.is_alphanumeric()
        || matches!(
            ch,
            '_' | '-' | '.' | '/' | ':' | '~' | '@' | '+' | '=' | '?' | '&' | '%' | '#'
        )
}

pub fn word_bounds_at(screen: &vt100::Screen, row: u16, col: u16) -> (u16, u16) {
    let (_, cols) = screen.size();
    if cols == 0 {
        return (0, 0);
    }
    let col = col.min(cols - 1);
    let cell_char = |c: u16| -> char {
        screen
            .cell(row, c)
            .and_then(|cell| cell.contents().chars().next())
            .unwrap_or(' ')
    };
    let target = cell_char(col);
    let token = is_token_char(target);
    let mut start = col;
    while start > 0 && is_token_char(cell_char(start - 1)) == token && cell_char(start - 1) != ' ' {
        start -= 1;
    }
    let mut end = col;
    while end + 1 < cols && is_token_char(cell_char(end + 1)) == token && cell_char(end + 1) != ' '
    {
        end += 1;
    }
    (start, end)
}

pub fn extract_selected_text(screen: &vt100::Screen, selection: &MouseSelection) -> String {
    let (rows, cols) = screen.size();
    if rows == 0 || cols == 0 {
        return String::new();
    }
    let ((start_col, start_row), (end_col, end_row)) = selection.normalized();
    let start_row = start_row.min(rows - 1);
    let end_row = end_row.min(rows - 1);
    let mut lines = Vec::new();
    for row in start_row..=end_row {
        let c0 = if row == start_row {
            start_col.min(cols - 1)
        } else {
            0
        };
        let c1 = if row == end_row {
            end_col.min(cols - 1)
        } else {
            cols - 1
        };
        let mut line = String::new();
        for col in c0..=c1 {
            if let Some(cell) = screen.cell(row, col) {
                if cell.is_wide_continuation() {
                    continue;
                }
                let text = cell.contents();
                if text.is_empty() {
                    line.push(' ');
                } else {
                    line.push_str(text);
                }
            }
        }
        lines.push(line.trim_end().to_owned());
    }
    lines.join("\n")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HoveredLink {
    pub pane: PaneId,
    pub url: String,
    /// Visible (row, start_col, end_col_inclusive) segments to underline.
    pub spans: Vec<(u16, u16, u16)>,
}

impl HoveredLink {
    pub fn contains_cell(&self, pane: PaneId, col: u16, row: u16) -> bool {
        self.pane == pane
            && self
                .spans
                .iter()
                .any(|&(r, c0, c1)| r == row && col >= c0 && col <= c1)
    }
}

/// Detects an OSC 8 hyperlink or an `http://`/`https://` URL under `(col, row)`,
/// including wrapped URLs spanning consecutive rows.
pub fn link_at(screen: &vt100::Screen, pane: PaneId, col: u16, row: u16) -> Option<HoveredLink> {
    let (rows, cols) = screen.size();
    if row >= rows || col >= cols {
        return None;
    }

    // 1. Check OSC 8 hyperlink attached to the cell first.
    if let Some(uri) = screen.cell(row, col).and_then(|cell| cell.hyperlink()) {
        let mut spans = Vec::new();
        for r in 0..rows {
            let mut c = 0;
            while c < cols {
                if screen.cell(r, c).and_then(|cell| cell.hyperlink()) == Some(uri) {
                    let start = c;
                    while c + 1 < cols
                        && screen.cell(r, c + 1).and_then(|cell| cell.hyperlink()) == Some(uri)
                    {
                        c += 1;
                    }
                    spans.push((r, start, c));
                }
                c += 1;
            }
        }
        return Some(HoveredLink {
            pane,
            url: uri.to_owned(),
            spans,
        });
    }

    // 2. Scan for plain `http://` or `https://` URLs across the logical wrapped paragraph.
    let mut top = row;
    while top > 0 && row_is_full(screen, top - 1, cols) {
        top -= 1;
    }
    let mut bottom = row;
    while bottom + 1 < rows && row_is_full(screen, bottom, cols) {
        bottom += 1;
    }

    let mut joined = String::new();
    let mut positions: Vec<(u16, u16)> = Vec::new();
    let mut target_char_index = None;
    for r in top..=bottom {
        for c in 0..cols {
            if let Some(cell) = screen.cell(r, c) {
                if cell.is_wide_continuation() {
                    continue;
                }
                let text = cell.contents();
                let ch = text.chars().next().unwrap_or(' ');
                if r == row && c == col {
                    target_char_index = Some(positions.len());
                }
                joined.push(ch);
                positions.push((r, c));
            }
        }
    }
    let target_idx = target_char_index?;
    let chars: Vec<char> = joined.chars().collect();

    for scheme in ["https://", "http://"] {
        let mut search_from = 0usize;
        while let Some(byte_pos) = joined[search_from..].find(scheme) {
            let start_byte = search_from + byte_pos;
            let start_char = joined[..start_byte].chars().count();
            let mut end_char = start_char;
            while end_char < chars.len() && is_url_char(chars[end_char]) {
                end_char += 1;
            }
            // Trim common trailing punctuation that isn't part of a URL.
            while end_char > start_char
                && matches!(
                    chars[end_char - 1],
                    '.' | ',' | ';' | ':' | '!' | '?' | ')' | ']' | '}' | '\'' | '"' | '>'
                )
            {
                end_char -= 1;
            }
            if target_idx >= start_char && target_idx < end_char {
                let url: String = chars[start_char..end_char].iter().collect();
                let mut spans: Vec<(u16, u16, u16)> = Vec::new();
                for &(r, c) in &positions[start_char..end_char] {
                    if let Some(last) = spans.last_mut()
                        && last.0 == r
                        && last.2 + 1 == c
                    {
                        last.2 = c;
                    } else {
                        spans.push((r, c, c));
                    }
                }
                return Some(HoveredLink { pane, url, spans });
            }
            search_from = start_byte + scheme.len();
        }
    }
    None
}

fn row_is_full(screen: &vt100::Screen, row: u16, cols: u16) -> bool {
    if cols == 0 {
        return false;
    }
    screen
        .cell(row, cols - 1)
        .is_some_and(|cell| !cell.contents().trim().is_empty())
}

fn is_url_char(ch: char) -> bool {
    !ch.is_whitespace() && !ch.is_control() && !matches!(ch, '<' | '>' | '"' | '\'' | '`')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_drag_selection_and_word_bounds() {
        let mut parser = vt100::Parser::new(4, 30, 0);
        parser.process(b"hello world-123 test\r\nsecond line");
        let (s, e) = word_bounds_at(parser.screen(), 0, 8);
        assert_eq!((s, e), (6, 14));
        let sel = MouseSelection {
            pane: PaneId::from_number(1),
            anchor: (s, 0),
            head: (e, 0),
            mode: SelectionMode::Word,
            active: false,
        };
        assert_eq!(extract_selected_text(parser.screen(), &sel), "world-123");
    }

    #[test]
    fn detects_plain_and_osc8_hyperlinks() {
        let mut parser = vt100::Parser::new(4, 60, 0);
        parser.process(b"Visit https://example.com/tui/docs/. now\r\n");
        parser.process(b"\x1b]8;;https://github.com/hyperlattice\x1b\\Click me\x1b]8;;\x1b\\");
        let pane = PaneId::from_number(1);
        let plain = link_at(parser.screen(), pane, 10, 0).expect("plain url detected");
        assert_eq!(plain.url, "https://example.com/tui/docs/");
        let osc = link_at(parser.screen(), pane, 2, 1).expect("osc8 link detected");
        assert_eq!(osc.url, "https://github.com/hyperlattice");
    }
}
