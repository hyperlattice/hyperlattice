use crate::model::{PaneId, PaneStatus, Rect};
use bytes::{Buf, BufMut, Bytes, BytesMut};
use std::collections::HashMap;

pub const SNAPSHOT_MAGIC: &[u8; 4] = b"HMX1";
pub const SNAPSHOT_DELTA_MAGIC: &[u8; 4] = b"HMD1";

#[derive(Clone, Debug)]
pub struct SnapshotPane {
    pub id: PaneId,
    pub rect: Rect,
    pub focused: bool,
    pub status: PaneStatus,
    pub cursor_row: u16,
    pub cursor_col: u16,
    pub cursor_visible: bool,
    pub input_locked: bool,
    pub rows: Vec<Bytes>,
}

#[derive(Clone, Debug)]
pub struct Snapshot {
    pub revision: u64,
    pub cols: u16,
    pub rows: u16,
    pub session_label: String,
    pub window_label: String,
    pub panes: Vec<SnapshotPane>,
}

pub fn compress_encoded_snapshot(encoded: &[u8]) -> Bytes {
    Bytes::from(lz4_flex::block::compress_prepend_size(encoded))
}

pub fn decode_snapshot_lz4(encoded: &[u8]) -> Option<Bytes> {
    let (size, _) = lz4_flex::block::uncompressed_size(encoded).ok()?;
    if size > crate::wire::MAX_FRAME {
        return None;
    }
    lz4_flex::block::decompress_size_prepended(encoded)
        .ok()
        .map(Bytes::from)
}

pub fn snapshot_zstd_compressor() -> Option<zstd::bulk::Compressor<'static>> {
    let mut compressor = zstd::bulk::Compressor::new(1).ok()?;
    compressor
        .set_parameter(zstd::zstd_safe::CParameter::WindowLog(
            crate::wire::ZSTD_WINDOW_LOG,
        ))
        .ok()?;
    Some(compressor)
}

pub fn compress_encoded_snapshot_zstd_with(
    compressor: &mut zstd::bulk::Compressor<'static>,
    encoded: &[u8],
) -> Option<Bytes> {
    let mut compressed = Vec::with_capacity(encoded.len().saturating_sub(1));
    compressor
        .compress_to_buffer(encoded, &mut compressed)
        .ok()?;
    compressed.shrink_to_fit();
    Some(Bytes::from(compressed))
}

pub fn compress_encoded_snapshot_zstd(encoded: &[u8]) -> Option<Bytes> {
    compress_encoded_snapshot_zstd_with(&mut snapshot_zstd_compressor()?, encoded)
}

pub fn decode_snapshot_zstd_with(
    decompressor: &mut zstd::bulk::Decompressor<'_>,
    encoded: &[u8],
) -> Option<Bytes> {
    crate::wire::decode_zstd_frame_with(decompressor, encoded, crate::wire::MAX_FRAME)
        .map(Bytes::from)
}

pub fn decode_snapshot_zstd(encoded: &[u8]) -> Option<Bytes> {
    crate::wire::decode_zstd_frame(encoded, crate::wire::MAX_FRAME).map(Bytes::from)
}

fn put_status(out: &mut BytesMut, status: &PaneStatus) {
    out.put_u8(match status {
        PaneStatus::Running => 0,
        PaneStatus::Exited(_) => 1,
        PaneStatus::Closed => 2,
    });
}

fn take_status(data: &mut &[u8]) -> Option<PaneStatus> {
    if data.remaining() < 1 {
        return None;
    }
    Some(match data.get_u8() {
        0 => PaneStatus::Running,
        1 => PaneStatus::Exited(0),
        2 => PaneStatus::Closed,
        _ => return None,
    })
}

pub fn encode_snapshot(snapshot: &Snapshot) -> Bytes {
    let mut out = BytesMut::new();
    out.extend_from_slice(SNAPSHOT_MAGIC);
    out.put_u64_le(snapshot.revision);
    out.put_u16_le(snapshot.cols);
    out.put_u16_le(snapshot.rows);
    put_string(&mut out, &snapshot.session_label);
    put_string(&mut out, &snapshot.window_label);
    out.put_u16_le(snapshot.panes.len() as u16);
    for pane in &snapshot.panes {
        put_string(&mut out, pane.id.as_str());
        out.put_u16_le(pane.rect.x);
        out.put_u16_le(pane.rect.y);
        out.put_u16_le(pane.rect.cols);
        out.put_u16_le(pane.rect.rows);
        out.put_u8(u8::from(pane.focused));
        put_status(&mut out, &pane.status);
        out.put_u16_le(pane.cursor_row);
        out.put_u16_le(pane.cursor_col);
        out.put_u8(u8::from(pane.cursor_visible));
        out.put_u8(u8::from(pane.input_locked));
        out.put_u16_le(pane.rows.len() as u16);
        for row in &pane.rows {
            out.put_u32_le(row.len() as u32);
            out.extend_from_slice(row);
        }
    }
    out.freeze()
}

fn put_string(out: &mut BytesMut, value: &str) {
    let end = value.floor_char_boundary(u16::MAX as usize);
    out.put_u16_le(end as u16);
    out.extend_from_slice(&value.as_bytes()[..end]);
}

fn take_string(data: &mut &[u8]) -> Option<String> {
    if data.remaining() < 2 {
        return None;
    }
    let len = usize::from(data.get_u16_le());
    if data.remaining() < len {
        return None;
    }
    let (bytes, rest) = data.split_at(len);
    *data = rest;
    std::str::from_utf8(bytes).ok().map(str::to_owned)
}

fn snapshot_structure_matches(previous: &Snapshot, current: &Snapshot) -> bool {
    previous.cols == current.cols
        && previous.rows == current.rows
        && previous.session_label == current.session_label
        && previous.window_label == current.window_label
        && previous.panes.len() == current.panes.len()
        && previous
            .panes
            .iter()
            .zip(&current.panes)
            .all(|(previous, current)| {
                previous.id == current.id
                    && previous.rect == current.rect
                    && previous.rows.len() == current.rows.len()
            })
}

pub fn encode_snapshot_delta(previous: &Snapshot, current: &Snapshot) -> Option<Bytes> {
    if !snapshot_structure_matches(previous, current) {
        return None;
    }
    let mut out = BytesMut::new();
    out.extend_from_slice(SNAPSHOT_DELTA_MAGIC);
    out.put_u64_le(previous.revision);
    out.put_u64_le(current.revision);
    out.put_u16_le(current.panes.len() as u16);
    for (previous_pane, current_pane) in previous.panes.iter().zip(&current.panes) {
        // Cursor and focus updates often leave every row unchanged.
        let previous_positions = std::cell::LazyCell::new(|| {
            previous_pane
                .rows
                .iter()
                .enumerate()
                .map(|(index, row)| (row.as_ref(), index))
                .collect::<HashMap<_, _>>()
        });
        put_string(&mut out, current_pane.id.as_str());
        out.put_u8(u8::from(current_pane.focused));
        put_status(&mut out, &current_pane.status);
        out.put_u16_le(current_pane.cursor_row);
        out.put_u16_le(current_pane.cursor_col);
        out.put_u8(u8::from(current_pane.cursor_visible));
        out.put_u8(u8::from(current_pane.input_locked));
        out.put_u16_le(current_pane.rows.len() as u16);
        for (row_index, row) in current_pane.rows.iter().enumerate() {
            if previous_pane.rows[row_index] == *row {
                out.put_u8(0);
            } else if let Some(copy_from) = previous_positions.get(row.as_ref()) {
                out.put_u8(1);
                out.put_u16_le(*copy_from as u16);
            } else {
                out.put_u8(2);
                out.put_u32_le(row.len() as u32);
                out.extend_from_slice(row);
            }
        }
    }
    Some(out.freeze())
}

pub fn apply_snapshot_delta(previous: &Snapshot, mut bytes: &[u8]) -> Option<Snapshot> {
    if bytes.remaining() < 4 || &bytes[..4] != SNAPSHOT_DELTA_MAGIC {
        return None;
    }
    bytes.advance(4);
    if bytes.remaining() < 18 {
        return None;
    }
    let base_revision = bytes.get_u64_le();
    if base_revision != previous.revision {
        return None;
    }
    let revision = bytes.get_u64_le();
    let pane_count = usize::from(bytes.get_u16_le());
    if pane_count != previous.panes.len() {
        return None;
    }
    let mut next = previous.clone();
    next.revision = revision;
    for (pane, old_pane) in next.panes.iter_mut().zip(&previous.panes) {
        let id: crate::model::PaneId = take_string(&mut bytes)?.parse().ok()?;
        if id != pane.id {
            return None;
        }
        if bytes.remaining() < 10 {
            return None;
        }
        let focused = bytes.get_u8() != 0;
        let status = take_status(&mut bytes)?;
        let cursor_row = bytes.get_u16_le();
        let cursor_col = bytes.get_u16_le();
        let cursor_visible = bytes.get_u8() != 0;
        let input_locked = bytes.get_u8() != 0;
        if bytes.remaining() < 2 {
            return None;
        }
        let row_count = usize::from(bytes.get_u16_le());
        if row_count != pane.rows.len() {
            return None;
        }
        let old_rows = &old_pane.rows;
        for row in &mut pane.rows {
            if bytes.remaining() < 1 {
                return None;
            }
            match bytes.get_u8() {
                0 => {}
                1 => {
                    if bytes.remaining() < 2 {
                        return None;
                    }
                    let copy_from = usize::from(bytes.get_u16_le());
                    *row = old_rows.get(copy_from)?.clone();
                }
                2 => {
                    if bytes.remaining() < 4 {
                        return None;
                    }
                    let len = bytes.get_u32_le() as usize;
                    if bytes.remaining() < len {
                        return None;
                    }
                    *row = bytes.copy_to_bytes(len);
                }
                _ => return None,
            }
        }
        pane.focused = focused;
        pane.status = status;
        pane.cursor_row = cursor_row;
        pane.cursor_col = cursor_col;
        pane.cursor_visible = cursor_visible;
        pane.input_locked = input_locked;
    }
    bytes.is_empty().then_some(next)
}

pub fn decode_snapshot(mut bytes: &[u8]) -> Option<Snapshot> {
    if bytes.remaining() < 4 || &bytes[..4] != SNAPSHOT_MAGIC {
        return None;
    }
    bytes.advance(4);
    if bytes.remaining() < 12 {
        return None;
    }
    let revision = bytes.get_u64_le();
    let cols = bytes.get_u16_le();
    let rows = bytes.get_u16_le();
    let session_label = take_string(&mut bytes)?;
    let window_label = take_string(&mut bytes)?;
    if bytes.remaining() < 2 {
        return None;
    }
    let pane_count = usize::from(bytes.get_u16_le());
    // Each pane needs at least a string length and 18 fixed bytes.
    if pane_count > bytes.remaining() / 20 {
        return None;
    }
    let mut panes = Vec::with_capacity(pane_count);
    for _ in 0..pane_count {
        let id = take_string(&mut bytes)?.parse().ok()?;
        if bytes.remaining() < 18 {
            return None;
        }
        let rect = Rect {
            x: bytes.get_u16_le(),
            y: bytes.get_u16_le(),
            cols: bytes.get_u16_le(),
            rows: bytes.get_u16_le(),
        };
        let focused = bytes.get_u8() != 0;
        let status = take_status(&mut bytes)?;
        let cursor_row = bytes.get_u16_le();
        let cursor_col = bytes.get_u16_le();
        let cursor_visible = bytes.get_u8() != 0;
        let input_locked = bytes.get_u8() != 0;
        if bytes.remaining() < 2 {
            return None;
        }
        let row_count = usize::from(bytes.get_u16_le());
        if row_count > bytes.remaining() / 4 {
            return None;
        }
        let mut rows = Vec::with_capacity(row_count);
        for _ in 0..row_count {
            if bytes.remaining() < 4 {
                return None;
            }
            let len = bytes.get_u32_le() as usize;
            if bytes.remaining() < len {
                return None;
            }
            rows.push(bytes.copy_to_bytes(len));
        }
        panes.push(SnapshotPane {
            id,
            rect,
            focused,
            status,
            cursor_row,
            cursor_col,
            cursor_visible,
            input_locked,
            rows,
        });
    }
    bytes.is_empty().then_some(Snapshot {
        revision,
        cols,
        rows,
        session_label,
        window_label,
        panes,
    })
}

pub fn rows_to_text(rows: &[(String, bool)], unwrap: bool) -> String {
    let mut out = String::new();
    for (row, wrapped) in rows {
        out.push_str(row);
        if !(unwrap && *wrapped) {
            out.push('\n');
        }
    }
    while out.ends_with('\n') {
        out.pop();
    }
    out
}

fn capture_tail_bounds(screen: &vt100::Screen, lines: usize) -> (usize, usize) {
    let (visible_rows, _) = screen.size();
    let scrollback_rows = screen.scrollback_rows();
    let total_rows = scrollback_rows + usize::from(visible_rows);
    let skip_rows = total_rows.saturating_sub(lines);
    (
        scrollback_rows.saturating_sub(skip_rows),
        skip_rows.saturating_sub(scrollback_rows),
    )
}

fn scrollback_tail_views(screen: &vt100::Screen, count: usize) -> Vec<vt100::ScrollbackRow<'_>> {
    let mut rows: Vec<_> = screen.scrollback_row_views_rev().take(count).collect();
    rows.reverse();
    rows
}

pub fn capture_text(screen: &vt100::Screen, trim: bool, unwrap: bool) -> String {
    capture_text_limited(screen, trim, unwrap, None)
}

pub fn capture_text_limited(
    screen: &vt100::Screen,
    trim: bool,
    unwrap: bool,
    lines: Option<usize>,
) -> String {
    let (rows, cols) = screen.size();
    let mut text = String::new();
    let mut append = |row: vt100::ScrollbackRow<'_>| {
        row.write_contents(&mut text, 0, cols);
        if !(unwrap && row.wrapped()) {
            text.push('\n');
        }
    };
    let visible_skip = if let Some(lines) = lines {
        let (scrollback_take, visible_skip) = capture_tail_bounds(screen, lines);
        for row in scrollback_tail_views(screen, scrollback_take) {
            append(row);
        }
        visible_skip
    } else {
        screen.scrollback_row_views().for_each(append);
        0
    };
    for row in visible_skip as u16..rows {
        screen.write_row_contents(&mut text, row, 0, cols);
        if !(unwrap && screen.row_wrapped(row)) {
            text.push('\n');
        }
    }
    let end = if trim {
        text.trim_end_matches(['\n', ' ']).len()
    } else {
        text.trim_end_matches('\n').len()
    };
    text.truncate(end);
    text.push('\n');
    text
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct HtmlCellStyle {
    fg: vt100::Color,
    bg: vt100::Color,
    bold: bool,
    dim: bool,
    italic: bool,
    underline: bool,
    inverse: bool,
    blink: bool,
    conceal: bool,
    strikethrough: bool,
    hyperlink: Option<&'static str>,
}

impl HtmlCellStyle {
    fn from_cell(cell: &vt100::Cell) -> Self {
        Self {
            fg: cell.fgcolor(),
            bg: cell.bgcolor(),
            bold: cell.bold(),
            dim: cell.dim(),
            italic: cell.italic(),
            underline: cell.underline(),
            inverse: cell.inverse(),
            blink: cell.blink(),
            conceal: cell.conceal(),
            strikethrough: cell.strikethrough(),
            hyperlink: cell.hyperlink(),
        }
    }

    fn is_default(self) -> bool {
        self == Self::default()
    }

    fn css(self) -> String {
        let mut css = String::new();
        if let Some(color) = html_color(self.fg) {
            css.push_str("color:");
            css.push_str(&color);
            css.push(';');
        }
        if let Some(color) = html_color(self.bg) {
            css.push_str("background-color:");
            css.push_str(&color);
            css.push(';');
        }
        if self.bold {
            css.push_str("font-weight:bold;");
        }
        if self.dim {
            css.push_str("opacity:.65;");
        }
        if self.italic {
            css.push_str("font-style:italic;");
        }
        match (self.underline, self.strikethrough) {
            (true, true) => css.push_str("text-decoration:underline line-through;"),
            (true, false) => css.push_str("text-decoration:underline;"),
            (false, true) => css.push_str("text-decoration:line-through;"),
            (false, false) => {}
        }
        if self.inverse {
            css.push_str("filter:invert(1);");
        }
        if self.blink {
            css.push_str("animation:hl-terminal-blink 1s steps(2,start) infinite;");
        }
        if self.conceal {
            css.push_str("visibility:hidden;");
        }
        css
    }
}

fn html_color(color: vt100::Color) -> Option<String> {
    match color {
        vt100::Color::Default => None,
        vt100::Color::Rgb(red, green, blue) => Some(format!("#{red:02x}{green:02x}{blue:02x}")),
        vt100::Color::Idx(index) => {
            const BASE: [u32; 16] = [
                0x000000, 0xcc0000, 0x4e9a06, 0xc4a000, 0x3465a4, 0x75507b, 0x06989a, 0xd3d7cf,
                0x555753, 0xef2929, 0x8ae234, 0xfce94f, 0x729fcf, 0xad7fa8, 0x34e2e2, 0xeeeeec,
            ];
            let rgb = match index {
                0..=15 => BASE[usize::from(index)],
                16..=231 => {
                    let index = u32::from(index - 16);
                    let levels = [0_u32, 95, 135, 175, 215, 255];
                    let red = levels[usize::try_from(index / 36 % 6).unwrap_or(0)];
                    let green = levels[usize::try_from(index / 6 % 6).unwrap_or(0)];
                    let blue = levels[usize::try_from(index % 6).unwrap_or(0)];
                    red << 16 | green << 8 | blue
                }
                232..=255 => {
                    let level = u32::from(index - 232) * 10 + 8;
                    level << 16 | level << 8 | level
                }
            };
            Some(format!("#{rgb:06x}"))
        }
    }
}

fn push_html_escaped(html: &mut String, text: &str) {
    for ch in text.chars() {
        match ch {
            '&' => html.push_str("&amp;"),
            '<' => html.push_str("&lt;"),
            '>' => html.push_str("&gt;"),
            '"' => html.push_str("&quot;"),
            _ => html.push(ch),
        }
    }
}

fn safe_html_hyperlink(uri: &str) -> bool {
    let Some(scheme) = uri.split(':').next() else {
        return false;
    };
    uri.contains(':')
        && matches!(
            scheme.to_ascii_lowercase().as_str(),
            "http" | "https" | "mailto" | "ssh" | "ftp"
        )
}

fn html_style(cell: &vt100::Cell) -> HtmlCellStyle {
    let mut style = HtmlCellStyle::from_cell(cell);
    if style.hyperlink.is_some_and(|uri| !safe_html_hyperlink(uri)) {
        style.hyperlink = None;
    }
    style
}

fn render_html_row<'a>(
    html: &mut String,
    cells: impl Iterator<Item = &'a vt100::Cell>,
    width: u16,
) {
    let cells = cells.take(usize::from(width)).collect::<Vec<_>>();
    let mut end = cells.len();
    while end > 0 {
        let cell = cells[end - 1];
        if cell.has_contents() || !html_style(cell).is_default() {
            break;
        }
        end -= 1;
    }

    let mut active_style = None::<HtmlCellStyle>;
    let mut text = String::new();
    for cell in &cells[..end] {
        if cell.is_wide_continuation() {
            continue;
        }
        let style = html_style(cell);
        if active_style != Some(style) {
            push_html_escaped(html, &text);
            text.clear();
            if let Some(active) = active_style {
                html.push_str(if active.hyperlink.is_some() {
                    "</a>"
                } else {
                    "</span>"
                });
            }
            active_style = None;
            if !style.is_default() {
                if let Some(hyperlink) = style.hyperlink {
                    html.push_str("<a href=\"");
                    push_html_escaped(html, hyperlink);
                    html.push_str("\" style=\"");
                    html.push_str(&style.css());
                    html.push_str("\">");
                } else {
                    html.push_str("<span style=\"");
                    html.push_str(&style.css());
                    html.push_str("\">");
                }
                active_style = Some(style);
            }
        }
        if cell.has_contents() {
            text.push_str(cell.contents());
        } else {
            text.push(' ');
        }
    }
    push_html_escaped(html, &text);
    if let Some(active) = active_style {
        html.push_str(if active.hyperlink.is_some() {
            "</a>"
        } else {
            "</span>"
        });
    }
}

fn push_sgr_color(out: &mut Vec<u8>, color: vt100::Color, background: bool) {
    match color {
        vt100::Color::Default => {}
        vt100::Color::Rgb(red, green, blue) => {
            out.extend_from_slice(if background { b"48;2;" } else { b"38;2;" });
            out.extend_from_slice(format!("{red};{green};{blue}").as_bytes());
        }
        vt100::Color::Idx(index) if background && index < 8 => {
            out.extend_from_slice(format!("4{index}").as_bytes());
        }
        vt100::Color::Idx(index) if !background && index < 8 => {
            out.extend_from_slice(format!("3{index}").as_bytes());
        }
        vt100::Color::Idx(index) if background && index < 16 => {
            out.extend_from_slice(format!("{}", 100 + index - 8).as_bytes());
        }
        vt100::Color::Idx(index) if !background && index < 16 => {
            out.extend_from_slice(format!("{}", 90 + index - 8).as_bytes());
        }
        vt100::Color::Idx(index) => {
            out.extend_from_slice(if background { b"48;5;" } else { b"38;5;" });
            out.extend_from_slice(index.to_string().as_bytes());
        }
    }
}

fn style_sgr(style: HtmlCellStyle) -> Vec<u8> {
    let mut codes = Vec::new();
    if style.bold {
        codes.push(b"1".to_vec());
    }
    if style.dim {
        codes.push(b"2".to_vec());
    }
    if style.italic {
        codes.push(b"3".to_vec());
    }
    if style.underline {
        codes.push(b"4".to_vec());
    }
    if style.inverse {
        codes.push(b"7".to_vec());
    }
    if style.blink {
        codes.push(b"5".to_vec());
    }
    if style.conceal {
        codes.push(b"8".to_vec());
    }
    if style.strikethrough {
        codes.push(b"9".to_vec());
    }
    let mut color = Vec::new();
    push_sgr_color(&mut color, style.fg, false);
    if !color.is_empty() {
        codes.push(color);
    }
    let mut color = Vec::new();
    push_sgr_color(&mut color, style.bg, true);
    if !color.is_empty() {
        codes.push(color);
    }
    codes.join(b";".as_slice())
}

fn push_hyperlink(out: &mut Vec<u8>, hyperlink: Option<&str>) {
    out.extend_from_slice(b"\x1b]8;;");
    if let Some(hyperlink) = hyperlink {
        out.extend_from_slice(hyperlink.as_bytes());
    }
    out.extend_from_slice(b"\x1b\\");
}

fn render_vt_row<'a>(out: &mut Vec<u8>, cells: impl Iterator<Item = &'a vt100::Cell>, width: u16) {
    let cells = cells
        .take(usize::from(width))
        .collect::<smallvec::SmallVec<[_; 256]>>();
    let mut end = cells.len();
    while end > 0 {
        let cell = cells[end - 1];
        if cell.has_contents() || !HtmlCellStyle::from_cell(cell).is_default() {
            break;
        }
        end -= 1;
    }
    let mut active = HtmlCellStyle::default();
    for cell in &cells[..end] {
        if cell.is_wide_continuation() {
            continue;
        }
        let style = HtmlCellStyle::from_cell(cell);
        if style != active {
            if style.hyperlink != active.hyperlink {
                push_hyperlink(out, style.hyperlink);
            }
            out.extend_from_slice(b"\x1b[0m");
            if !style.is_default() {
                out.extend_from_slice(b"\x1b[");
                out.extend_from_slice(&style_sgr(style));
                out.push(b'm');
            }
            active = style;
        }
        if cell.has_contents() {
            out.extend_from_slice(cell.contents().as_bytes());
        } else {
            out.push(b' ');
        }
    }
    if !active.is_default() {
        out.extend_from_slice(b"\x1b[0m");
    }
    if active.hyperlink.is_some() {
        push_hyperlink(out, None);
    }
}

pub fn capture_vt(screen: &vt100::Screen, trim: bool, unwrap: bool) -> Vec<u8> {
    capture_vt_limited(screen, trim, unwrap, None)
}

fn append_capture_vt_line_ending(out: &mut Vec<u8>, wrapped: bool) {
    if !wrapped {
        out.extend_from_slice(b"\r\n");
    }
}

fn append_capture_vt_row<'a>(
    out: &mut Vec<u8>,
    cells: impl Iterator<Item = &'a vt100::Cell>,
    cols: u16,
    wrapped: bool,
) {
    render_vt_row(out, cells, cols);
    append_capture_vt_line_ending(out, wrapped);
}

fn capture_vt_line_ending_len(wrapped: bool) -> usize {
    if wrapped { 0 } else { 2 }
}

fn finish_capture_vt(mut out: Vec<u8>, screen: &vt100::Screen, include_cursor: bool) -> Vec<u8> {
    // Row separators are terminal input, not text-file newlines. A separator
    // after the bottom row scrolls the replayed screen one row too far.
    if out.ends_with(b"\r\n") {
        out.truncate(out.len() - 2);
    }
    let (rows, _) = screen.size();
    let (scroll_top, scroll_bottom) = screen.scroll_region();
    if include_cursor && (scroll_top != 0 || scroll_bottom + 1 != rows) {
        out.extend_from_slice(format!("\x1b[{};{}r", scroll_top + 1, scroll_bottom + 1).as_bytes());
    }
    if include_cursor {
        out.extend_from_slice(&screen.cursor_state_formatted());
        out.extend_from_slice(&screen.attributes_formatted());
        out.extend_from_slice(&screen.input_mode_formatted());
        if screen.insert_mode() {
            out.extend_from_slice(b"\x1b[4h");
        }
        if screen.newline_mode() {
            out.extend_from_slice(b"\x1b[20h");
        }
        if screen.origin_mode() {
            out.extend_from_slice(b"\x1b[?6h");
        }
        if !screen.autowrap() {
            out.extend_from_slice(b"\x1b[?7l");
        }
    }
    out
}

fn full_capture_vt_capacity(screen: &vt100::Screen, rows: u16, cols: u16) -> usize {
    let row_len = |len: Option<usize>, wrapped: bool| {
        len.unwrap_or(usize::from(cols)) + capture_vt_line_ending_len(wrapped)
    };
    let scrollback = screen
        .scrollback_rows()
        .saturating_mul(usize::from(cols) + 2);
    let visible = (0..rows)
        .map(|row| {
            row_len(
                screen.plain_row_contents_len(row, cols),
                screen.row_wrapped(row),
            )
        })
        .sum::<usize>();
    scrollback + visible + 2
}

pub fn capture_vt_limited(
    screen: &vt100::Screen,
    trim: bool,
    unwrap: bool,
    lines: Option<usize>,
) -> Vec<u8> {
    capture_vt_limited_inner(screen, trim, unwrap, lines, true)
}

fn capture_vt_limited_inner(
    screen: &vt100::Screen,
    trim: bool,
    _unwrap: bool,
    lines: Option<usize>,
    compose_alternate: bool,
) -> Vec<u8> {
    if compose_alternate
        && !trim
        && lines.is_none()
        && let Some(primary) = screen.primary_screen_state()
    {
        let mut out = capture_vt_limited_inner(&primary, trim, _unwrap, lines, false);
        if screen.alternate_screen_saves_cursor() {
            out.extend_from_slice(b"\x1b[?1049h");
        } else {
            out.extend_from_slice(b"\x1b[?47h");
        }
        out.extend_from_slice(b"\x1b[m\x1b[4l\x1b[20l\x1b[?6l\x1b[?7h");
        out.extend_from_slice(&capture_vt_limited_inner(
            screen, trim, _unwrap, lines, false,
        ));
        return out;
    }
    let (rows, cols) = screen.size();
    if !trim {
        let mut out = if lines.is_none() {
            Vec::with_capacity(full_capture_vt_capacity(screen, rows, cols))
        } else {
            Vec::with_capacity((rows as usize + 1) * (cols as usize + 2))
        };
        let visible_skip = if let Some(lines) = lines {
            let (scrollback_take, visible_skip) = capture_tail_bounds(screen, lines);
            for row in scrollback_tail_views(screen, scrollback_take) {
                let rendered = row.write_plain_contents_bytes(&mut out, cols)
                    || row.write_styled_plain_contents_bytes(&mut out, cols)
                    || row.write_cells_contents_bytes(&mut out, cols);
                if rendered {
                    append_capture_vt_line_ending(&mut out, row.wrapped());
                } else {
                    append_capture_vt_row(&mut out, row.cells(), cols, row.wrapped());
                }
            }
            visible_skip
        } else {
            for row in screen.scrollback_row_views() {
                let rendered = row.write_plain_contents_bytes(&mut out, cols)
                    || row.write_styled_plain_contents_bytes(&mut out, cols)
                    || row.write_cells_contents_bytes(&mut out, cols);
                if rendered {
                    append_capture_vt_line_ending(&mut out, row.wrapped());
                } else {
                    append_capture_vt_row(&mut out, row.cells(), cols, row.wrapped());
                }
            }
            0
        };
        for row in (visible_skip as u16)..rows {
            let wrapped = screen.row_wrapped(row);
            let rendered = screen.write_plain_row_contents_bytes(row, &mut out, cols)
                || screen.write_styled_plain_row_contents_bytes(row, &mut out, cols)
                || screen.write_cells_row_contents_bytes(row, &mut out, cols);
            if rendered {
                append_capture_vt_line_ending(&mut out, wrapped);
            } else if let Some(cells) = screen.row_cells(row) {
                append_capture_vt_row(&mut out, cells, cols, wrapped);
            } else {
                append_capture_vt_row(&mut out, std::iter::empty(), cols, wrapped);
            }
        }
        return finish_capture_vt(out, screen, lines.is_none());
    }
    let mut out = Vec::new();
    let mut keep = 0;
    let mut append = |row: vt100::ScrollbackRow<'_>| {
        let start = out.len();
        render_vt_row(&mut out, row.cells(), cols);
        let nonempty = out.len() != start;
        append_capture_vt_line_ending(&mut out, row.wrapped());
        if nonempty {
            keep = out.len();
        }
    };
    let visible_skip = if let Some(lines) = lines {
        let (scrollback_take, visible_skip) = capture_tail_bounds(screen, lines);
        for row in scrollback_tail_views(screen, scrollback_take) {
            append(row);
        }
        visible_skip
    } else {
        screen.scrollback_row_views().for_each(append);
        0
    };
    for row in (visible_skip as u16)..rows {
        let start = out.len();
        if let Some(cells) = screen.row_cells(row) {
            render_vt_row(&mut out, cells, cols);
        }
        let nonempty = out.len() != start;
        append_capture_vt_line_ending(&mut out, screen.row_wrapped(row));
        if nonempty {
            keep = out.len();
        }
    }
    out.truncate(keep);
    finish_capture_vt(out, screen, false)
}

pub fn capture_html(screen: &vt100::Screen, trim: bool, unwrap: bool) -> String {
    capture_html_limited(screen, trim, unwrap, None)
}

pub fn capture_html_limited(
    screen: &vt100::Screen,
    trim: bool,
    unwrap: bool,
    lines: Option<usize>,
) -> String {
    let (rows, cols) = screen.size();
    let mut body = String::new();
    let visible_skip = if let Some(lines) = lines {
        let (scrollback_take, visible_skip) = capture_tail_bounds(screen, lines);
        for row in scrollback_tail_views(screen, scrollback_take) {
            render_html_row(&mut body, row.cells(), cols);
            if !(unwrap && row.wrapped()) {
                body.push('\n');
            }
        }
        visible_skip
    } else {
        for row in screen.scrollback_row_views() {
            render_html_row(&mut body, row.cells(), cols);
            if !(unwrap && row.wrapped()) {
                body.push('\n');
            }
        }
        0
    };
    for row in (visible_skip as u16)..rows {
        if let Some(cells) = screen.row_cells(row) {
            render_html_row(&mut body, cells, cols);
        }
        if !(unwrap && screen.row_wrapped(row)) {
            body.push('\n');
        }
    }
    while body.ends_with('\n') {
        body.pop();
    }
    if trim {
        while body.ends_with(['\n', ' ']) {
            body.pop();
        }
    }
    if !body.is_empty() {
        body.push('\n');
    }
    let mut html = String::from(
        "<style>@keyframes hl-terminal-blink{50%{visibility:hidden}}</style><pre class=\"terminal\" style=\"background:#111;color:#d3d7cf;line-height:1.15\">",
    );
    html.push_str(&body);
    html.push_str("</pre>\n");
    html
}

pub fn pane_rows(screen: &vt100::Screen, cols: u16, rows: u16) -> Vec<Bytes> {
    let mut data = Vec::new();
    let mut ranges = screen.write_inline_rows(cols, rows, b"\x1b[m\x1b]8;;\x1b\\", &mut data);
    while ranges.len() < usize::from(rows) {
        let start = data.len();
        data.extend_from_slice(b"\x1b[m\x1b]8;;\x1b\\");
        ranges.push(start..data.len());
    }
    let data = Bytes::from(data);
    ranges.into_iter().map(|range| data.slice(range)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn visual_contents(cell: &vt100::Cell) -> &str {
        if !cell.has_contents() && !cell.is_wide_continuation() {
            " "
        } else {
            cell.contents()
        }
    }

    #[test]
    fn capture_text_does_not_reuse_stale_bytes_after_scrollback_recycles_rows() {
        let mut parser = vt100::Parser::new(24, 80, 2_000);
        let alphabet = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
        let total = 1_048_576;
        let mut written = 0;
        while written < total {
            let end = (written + 8_192).min(total);
            let chunk: Vec<u8> = (written..end)
                .map(|index| alphabet[index % alphabet.len()])
                .collect();
            parser.process(&chunk);
            written = end;
        }

        let capture = capture_text(parser.screen(), true, false);
        let lines: Vec<&str> = capture.lines().filter(|line| !line.is_empty()).collect();
        let expected_last = total % 80;
        assert_eq!(lines.last().map(|line| line.len()), Some(expected_last));
        let final_start = total - expected_last;
        let expected: String = (final_start..total)
            .map(|index| alphabet[index % alphabet.len()] as char)
            .collect();
        assert_eq!(lines.last(), Some(&expected.as_str()));
    }

    #[test]
    fn compressed_snapshot_roundtrip() {
        let pane = SnapshotPane {
            id: PaneId::new(),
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
            rows: vec![Bytes::from_static(b"terminal output")],
        };
        let snapshot = Snapshot {
            revision: 3,
            cols: 80,
            rows: 24,
            session_label: "session".into(),
            window_label: "window".into(),
            panes: vec![pane],
        };
        let encoded = encode_snapshot(&snapshot);
        let compressed = compress_encoded_snapshot(&encoded);
        assert_eq!(decode_snapshot_lz4(&compressed), Some(encoded.clone()));
        let zstd_input = vec![b'x'; 32_768];
        let compressed = compress_encoded_snapshot_zstd(&zstd_input).unwrap();
        assert_eq!(
            decode_snapshot_zstd(&compressed),
            Some(Bytes::from(zstd_input))
        );
    }

    fn delta_test_snapshot(revision: u64, rows: &[&'static [u8]], cursor_col: u16) -> Snapshot {
        Snapshot {
            revision,
            cols: 80,
            rows: 24,
            session_label: "session".into(),
            window_label: "window".into(),
            panes: vec![SnapshotPane {
                id: "pane-test".parse().unwrap(),
                rect: Rect {
                    x: 0,
                    y: 0,
                    cols: 80,
                    rows: 24,
                },
                focused: true,
                status: PaneStatus::Running,
                cursor_row: 0,
                cursor_col,
                cursor_visible: true,
                input_locked: false,
                rows: rows.iter().map(|row| Bytes::from_static(row)).collect(),
            }],
        }
    }

    #[test]
    fn snapshot_truncates_labels_at_utf8_boundaries() {
        let mut snapshot = delta_test_snapshot(1, &[b"row"], 0);
        let prefix = "x".repeat(usize::from(u16::MAX) - 1);
        snapshot.session_label = format!("{prefix}界");
        snapshot.window_label = format!("{prefix}y");
        let decoded = decode_snapshot(&encode_snapshot(&snapshot)).unwrap();
        assert_eq!(decoded.session_label, prefix);
        assert_eq!(decoded.window_label, snapshot.window_label);
    }

    #[test]
    fn snapshot_and_cursor_delta_require_exact_frames() {
        let previous = delta_test_snapshot(1, &[b"a", b"b"], 0);
        let current = delta_test_snapshot(2, &[b"a", b"b"], 1);
        let mut full = encode_snapshot(&current).to_vec();
        let mut delta = encode_snapshot_delta(&previous, &current).unwrap().to_vec();
        assert_eq!(
            encode_snapshot(&apply_snapshot_delta(&previous, &delta).unwrap()),
            full
        );
        for len in 0..full.len() {
            assert!(decode_snapshot(&full[..len]).is_none());
        }
        full.push(0);
        delta.push(0);
        assert!(decode_snapshot(&full).is_none());
        assert!(apply_snapshot_delta(&previous, &delta).is_none());
    }

    #[test]
    fn snapshot_delta_roundtrip_reuses_scrolled_rows() {
        let previous = delta_test_snapshot(7, &[b"one", b"two", b"three"], 0);
        let current = delta_test_snapshot(8, &[b"two", b"three", b"four"], 4);
        let delta = encode_snapshot_delta(&previous, &current).unwrap();
        assert!(delta.len() < encode_snapshot(&current).len());
        let decoded = apply_snapshot_delta(&previous, &delta).unwrap();
        assert_eq!(encode_snapshot(&decoded), encode_snapshot(&current));
    }

    #[test]
    fn snapshot_delta_rejects_truncated_frames_without_panicking() {
        let previous = delta_test_snapshot(7, &[b"one", b"two", b"three"], 0);
        let current = delta_test_snapshot(8, &[b"two", b"three", b"four"], 4);
        let delta = encode_snapshot_delta(&previous, &current).unwrap();
        for len in 0..delta.len() {
            assert!(apply_snapshot_delta(&previous, &delta[..len]).is_none());
        }
    }

    #[test]
    fn snapshot_delta_rejects_structural_changes_and_wrong_base() {
        let previous = delta_test_snapshot(7, &[b"one"], 0);
        let mut current = delta_test_snapshot(8, &[b"one"], 0);
        current.panes[0].rect.cols = 40;
        assert!(encode_snapshot_delta(&previous, &current).is_none());

        let current = delta_test_snapshot(8, &[b"two"], 0);
        let delta = encode_snapshot_delta(&previous, &current).unwrap();
        let wrong_base = delta_test_snapshot(6, &[b"one"], 0);
        assert!(apply_snapshot_delta(&wrong_base, &delta).is_none());
    }

    #[test]
    fn snapshot_roundtrip() {
        let pane = SnapshotPane {
            id: PaneId::new(),
            rect: Rect {
                x: 1,
                y: 2,
                cols: 30,
                rows: 10,
            },
            focused: true,
            status: PaneStatus::Running,
            cursor_row: 3,
            cursor_col: 4,
            cursor_visible: true,
            input_locked: false,
            rows: vec![Bytes::from_static(b"hello")],
        };
        let snapshot = Snapshot {
            revision: 7,
            cols: 80,
            rows: 24,
            session_label: "session".into(),
            window_label: "window".into(),
            panes: vec![pane],
        };
        let decoded = decode_snapshot(&encode_snapshot(&snapshot)).unwrap();
        assert_eq!(decoded.revision, 7);
        assert_eq!(decoded.panes.len(), 1);
        assert_eq!(decoded.panes[0].rows[0].as_ref(), b"hello");
    }

    #[test]
    fn pane_rows_reproduce_visible_cells_when_positioned_and_cleared() {
        let mut parser = vt100::Parser::new(4, 16, 0);
        parser.process(b"\x1b[1;1Hab\x1b[1;8Hcd");
        parser.process(b"\x1b[2;1H\x1b[31mred\x1b[2;6H\x1b[44m  bg");
        parser.process("\x1b[3;2H漢字x".as_bytes());

        let rows = pane_rows(parser.screen(), 16, 4);
        let mut rendered = vt100::Parser::new(4, 16, 0);
        for (row, bytes) in rows.iter().enumerate() {
            rendered.process(format!("\x1b[{};1H\x1b[K", row + 1).as_bytes());
            rendered.process(bytes);
        }

        for row in 0..4 {
            for col in 0..16 {
                let rendered = rendered.screen().cell(row, col).unwrap();
                let expected = parser.screen().cell(row, col).unwrap();
                assert_eq!(
                    rendered.fgcolor(),
                    expected.fgcolor(),
                    "row {row} col {col}"
                );
                assert_eq!(
                    rendered.bgcolor(),
                    expected.bgcolor(),
                    "row {row} col {col}"
                );
                assert_eq!(rendered.bold(), expected.bold(), "row {row} col {col}");
                assert_eq!(rendered.dim(), expected.dim(), "row {row} col {col}");
                assert_eq!(rendered.italic(), expected.italic(), "row {row} col {col}");
                assert_eq!(
                    rendered.underline(),
                    expected.underline(),
                    "row {row} col {col}"
                );
                assert_eq!(
                    rendered.inverse(),
                    expected.inverse(),
                    "row {row} col {col}"
                );
                assert_eq!(
                    visual_contents(rendered),
                    visual_contents(expected),
                    "row {row} col {col}"
                );
                assert_eq!(
                    rendered.is_wide(),
                    expected.is_wide(),
                    "row {row} col {col}"
                );
                assert_eq!(
                    rendered.is_wide_continuation(),
                    expected.is_wide_continuation(),
                    "row {row} col {col}"
                );
            }
        }
    }

    #[test]
    fn capture_preserves_scrollback() {
        let mut parser = vt100::Parser::new(3, 8, 10);
        parser.process(b"one\r\ntwo\r\nthree\r\nfour\r\nfive\r\n");
        let text = capture_text(parser.screen(), false, false);
        assert!(text.contains("one"));
        assert!(text.contains("five"));
        assert!(text.find("one").unwrap() < text.find("five").unwrap());
    }

    #[test]
    fn capture_preserves_repeated_rows_wraps_and_trimmed_tails() {
        let mut parser = vt100::Parser::new(3, 6, 20);
        parser.process("α\r\nα\r\nα\r\n1234567\r\n\r\nend  \r\n\r\n".as_bytes());
        let screen = parser.screen();
        assert_eq!(
            capture_text(screen, false, true),
            "α\nα\nα\n1234567\n\nend  \n"
        );
        assert_eq!(
            capture_text_limited(screen, true, false, Some(6)),
            "123456\n7\n\nend\n"
        );
        assert_eq!(capture_text_limited(screen, true, false, Some(0)), "\n");
        assert_eq!(
            capture_vt_limited(screen, true, false, Some(6)),
            b"1234567\r\n\r\nend  "
        );
        assert!(capture_vt_limited(screen, true, false, Some(2)).is_empty());
    }

    #[test]
    fn capture_unwraps_softwrapped_scrollback_without_stale_cells() {
        let alphabet = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
        let total = 32 * 1024;
        let bytes: Vec<u8> = (0..total)
            .map(|index| alphabet[index % alphabet.len()])
            .collect();
        let mut parser = vt100::Parser::new(24, 80, 128);
        for chunk in bytes.chunks(8192) {
            parser.process(chunk);
        }
        let expected = String::from_utf8(bytes).unwrap();
        let captured = capture_text(parser.screen(), false, true);
        let captured = captured.trim_end_matches('\n');
        let tail = &expected[expected.len() - captured.len()..];
        assert_eq!(captured, tail);
        assert!(captured.len() < 128 * 80 + 24 * 80);
    }

    #[test]
    fn shrinking_terminal_rows_archives_top_rows() {
        let mut parser = vt100::Parser::new(3, 20, 10);
        parser.process(b"one\r\ntwo\r\nthree");
        parser.screen_mut().set_size(2, 20);
        assert_eq!(
            capture_text(parser.screen(), false, false),
            "one\ntwo\nthree\n"
        );
    }

    #[test]
    fn one_row_terminal_scrolling_does_not_panic() {
        let mut parser = vt100::Parser::new(1, 3, 10);
        parser.process(b"abcdef");
        assert_eq!(capture_text(parser.screen(), false, false), "abc\ndef\n");
        assert_eq!(capture_text(parser.screen(), false, true), "abcdef\n");

        let mut narrow = vt100::Parser::new(2, 1, 10);
        narrow.process(b"row3");
        assert_eq!(capture_text(narrow.screen(), false, false), "r\no\nw\n3\n");
        assert_eq!(capture_text(narrow.screen(), false, true), "row3\n");

        let mut wide = vt100::Parser::new(1, 1, 10);
        wide.process("漢字x".as_bytes());
        assert_eq!(capture_text(wide.screen(), false, false), "x\n");

        let mut resized = vt100::Parser::new(2, 5, 10);
        resized.process("漢".as_bytes());
        resized.screen_mut().set_size(1, 1);
        resized.process(b"x");
    }

    #[test]
    fn printable_fast_path_is_chunking_invariant() {
        let mut input = vec![b'x'; 2000];
        input.extend_from_slice(b"\r\n\x1b[1;32mok\x1b[m rest");
        input.extend_from_slice("ée\u{308}".as_bytes());
        let mut expected = vt100::Parser::new(8, 20, 30);
        expected.process(&input);
        for chunk_size in [1, 17, 255, 256, 4096] {
            let mut actual = vt100::Parser::new(8, 20, 30);
            for chunk in input.chunks(chunk_size) {
                actual.process(chunk);
            }
            assert_eq!(
                actual.screen().state_formatted(),
                expected.screen().state_formatted()
            );
            assert_eq!(
                capture_text(actual.screen(), false, false),
                capture_text(expected.screen(), false, false)
            );
        }
    }

    #[test]
    fn capture_html_preserves_styling() {
        let mut parser = vt100::Parser::new(3, 12, 10);
        parser.process(b"plain \x1b[1;32mok\x1b[m <&>\r\n");
        let html = capture_html(parser.screen(), false, false);
        assert!(html.contains("font-weight:bold"));
        assert!(html.contains("#4e9a06"));
        assert!(html.contains("&lt;&amp;&gt;"));
        assert!(html.contains("plain <span"));
        let vt = capture_vt(parser.screen(), false, false);
        assert!(vt.windows(4).any(|bytes| bytes == b"\x1b[0m"));
        assert!(
            vt.windows(4).any(|bytes| bytes == b"1;32")
                || vt.windows(4).any(|bytes| bytes == b"32;1")
        );
    }

    fn reference_capture_vt(screen: &vt100::Screen, _unwrap: bool) -> Vec<u8> {
        let (rows, cols) = screen.size();
        let mut rendered = Vec::new();
        for row in screen.scrollback_row_views() {
            let mut bytes = Vec::new();
            render_vt_row(&mut bytes, row.cells(), cols);
            rendered.push((bytes, row.wrapped()));
        }
        for row in 0..rows {
            let mut bytes = Vec::new();
            if let Some(cells) = screen.row_cells(row) {
                render_vt_row(&mut bytes, cells, cols);
            }
            rendered.push((bytes, screen.row_wrapped(row)));
        }
        let mut out = Vec::new();
        for (row, wrapped) in rendered {
            out.extend_from_slice(&row);
            if !wrapped {
                out.extend_from_slice(b"\r\n");
            }
        }
        finish_capture_vt(out, screen, true)
    }

    fn assert_screens_equivalent(left: &vt100::Screen, right: &vt100::Screen, rows: u16) {
        assert_eq!(left.contents(), right.contents());
        assert_eq!(left.cursor_position(), right.cursor_position());
        assert_eq!(left.hide_cursor(), right.hide_cursor());
        assert_eq!(left.application_keypad(), right.application_keypad());
        assert_eq!(left.application_cursor(), right.application_cursor());
        assert_eq!(left.bracketed_paste(), right.bracketed_paste());
        assert_eq!(left.mouse_protocol_mode(), right.mouse_protocol_mode());
        assert_eq!(
            left.mouse_protocol_encoding(),
            right.mouse_protocol_encoding()
        );
        assert_eq!(left.fgcolor(), right.fgcolor());
        assert_eq!(left.bgcolor(), right.bgcolor());
        assert_eq!(left.bold(), right.bold());
        assert_eq!(left.italic(), right.italic());
        assert_eq!(left.underline(), right.underline());
        assert_eq!(left.inverse(), right.inverse());
        assert_eq!(left.insert_mode(), right.insert_mode());
        assert_eq!(left.focus_reporting(), right.focus_reporting());
        assert_eq!(left.newline_mode(), right.newline_mode());
        assert_eq!(left.origin_mode(), right.origin_mode());
        assert_eq!(left.autowrap(), right.autowrap());
        assert_eq!(left.scroll_region(), right.scroll_region());
        assert_eq!(left.alternate_screen(), right.alternate_screen());
        assert_eq!(
            left.alternate_screen_saves_cursor(),
            right.alternate_screen_saves_cursor()
        );
        assert_eq!(left.scrollback_rows(), right.scrollback_rows());
        for (left_row, right_row) in left
            .scrollback_row_views()
            .zip(right.scrollback_row_views())
        {
            assert!(left_row.cells().eq(right_row.cells()));
            assert_eq!(left_row.wrapped(), right_row.wrapped());
        }
        for row in 0..rows {
            assert_eq!(left.row_wrapped(row), right.row_wrapped(row));
            match (left.row_cells(row), right.row_cells(row)) {
                (Some(left_cells), Some(right_cells)) => {
                    let left_cells = left_cells.collect::<Vec<_>>();
                    let right_cells = right_cells.collect::<Vec<_>>();
                    assert_eq!(left_cells, right_cells, "row {row} differs");
                }
                (None, None) => {}
                _ => panic!("one replay is missing row {row}"),
            }
        }
    }

    fn assert_vt_replays_equivalent(left: &[u8], right: &[u8], rows: u16, cols: u16) {
        let mut left_parser = vt100::Parser::new(rows, cols, 10);
        let mut right_parser = vt100::Parser::new(rows, cols, 10);
        left_parser.process(left);
        right_parser.process(right);
        assert_screens_equivalent(left_parser.screen(), right_parser.screen(), rows);
    }

    fn assert_capture_replays_screen(screen: &vt100::Screen, capture: &[u8], rows: u16, cols: u16) {
        let mut replay = vt100::Parser::new(rows, cols, 10);
        replay.process(capture);
        assert_screens_equivalent(screen, replay.screen(), rows);
    }

    #[test]
    fn capture_vt_fast_paths_match_row_rendering() {
        let cases: &[(u16, u16, &[u8])] = &[
            (3, 8, b"ab  cd"),
            (4, 10, b"one\r\ntwo\r\nthree\r\nfour\r\nfive\r\n"),
            (3, 12, b"\x1b[31mred\x1b[0m plain"),
            (3, 12, "unicode 🙂 e\u{301}".as_bytes()),
            (2, 8, b"wrap around text"),
            (3, 12, b"\x1b[41m   "),
            (3, 20, b"\x1b[1mbold \x1b[31mred\x1b[0m plain"),
            (
                3,
                20,
                b"\x1b]8;;https://example.com\x1b\\link\x1b]8;;\x1b\\ plain",
            ),
        ];
        for (rows, cols, input) in cases {
            let mut parser = vt100::Parser::new(*rows, *cols, 10);
            parser.process(input);
            for unwrap in [false, true] {
                let capture = capture_vt_limited(parser.screen(), false, unwrap, None);
                let reference = reference_capture_vt(parser.screen(), unwrap);
                assert_vt_replays_equivalent(&capture, &reference, *rows, *cols);
                assert_capture_replays_screen(parser.screen(), &capture, *rows, *cols);
            }
        }
    }

    #[test]
    fn capture_vt_preserves_input_modes_and_active_attributes() {
        let mut parser = vt100::Parser::new(3, 12, 10);
        parser.process(b"\x1b[?1h\x1b[?1004h\x1b[?2004h\x1b[4h\x1b[20h\x1b[?6h\x1b[?7l\x1b[1;32m");
        let capture = capture_vt(parser.screen(), false, false);
        assert_capture_replays_screen(parser.screen(), &capture, 3, 12);
    }

    #[test]
    fn capture_vt_preserves_alternate_screen_and_primary_contents() {
        let mut parser = vt100::Parser::new(3, 12, 10);
        parser.process(b"primary one\r\nprimary two");
        parser.process(b"\x1b[1;33m");
        parser.process(b"\x1b[2;3r");
        parser.process(b"\x1b[?1049h");
        parser.process(b"\x1b[0m\x1b[1;2r");
        parser.process(b"alt\r\n    here");
        parser.process(b"\x1b[4h\x1b[20h\x1b[?6h\x1b[?7l");
        let capture = capture_vt(parser.screen(), false, false);
        assert_capture_replays_screen(parser.screen(), &capture, 3, 12);

        let mut replay = vt100::Parser::new(3, 12, 10);
        replay.process(&capture);
        parser.process(b"\x1b[?1049l");
        replay.process(b"\x1b[?1049l");
        assert!(!replay.screen().alternate_screen());
        assert_eq!(parser.screen().contents(), replay.screen().contents());
        assert_eq!(
            parser.screen().cursor_position(),
            replay.screen().cursor_position()
        );
        assert_eq!(parser.screen().fgcolor(), replay.screen().fgcolor());
        assert_eq!(parser.screen().bold(), replay.screen().bold());
        assert_eq!(
            parser.screen().scroll_region(),
            replay.screen().scroll_region()
        );
        assert!(replay.screen().contents().contains("primary one"));
        assert!(!replay.screen().contents().contains("here"));
    }

    #[test]
    fn capture_vt_preserves_non_saving_alternate_screen_semantics() {
        let mut parser = vt100::Parser::new(3, 12, 10);
        parser.process(b"\x1b[31mprimary");
        parser.process(b"\x1b[?47h");
        parser.process(b"\x1b[32malt");
        let capture = capture_vt(parser.screen(), false, false);
        assert_capture_replays_screen(parser.screen(), &capture, 3, 12);

        let mut replay = vt100::Parser::new(3, 12, 10);
        replay.process(&capture);
        parser.process(b"\x1b[?47l");
        replay.process(b"\x1b[?47l");
        assert_eq!(parser.screen().contents(), replay.screen().contents());
        assert_eq!(parser.screen().fgcolor(), replay.screen().fgcolor());
        assert_eq!(replay.screen().fgcolor(), vt100::Color::Idx(2));
    }

    #[test]
    fn capture_vt_preserves_plain_interior_spaces_and_empty_rows() {
        let mut parser = vt100::Parser::new(3, 8, 10);
        parser.process(b"ab  cd");
        assert!(capture_vt(parser.screen(), false, false).starts_with(b"ab  cd\r\n\r\n"));
    }

    #[test]
    fn captures_preserve_blink_conceal_and_strikethrough() {
        let mut parser = vt100::Parser::new(3, 20, 10);
        parser.process(b"\x1b[5;8;9msecret");
        let html = capture_html(parser.screen(), false, false);
        assert!(html.contains("text-decoration:line-through"));
        assert!(html.contains("animation:hl-terminal-blink"));
        assert!(html.contains("visibility:hidden"));
        let vt = capture_vt(parser.screen(), false, false);
        assert!(vt.windows(5).any(|bytes| bytes == b"\x1b[5;8"));
    }
}
