use crate::model::{PaneId, PaneStatus, Rect};
use bytes::{Buf, BufMut, Bytes, BytesMut};

pub const SNAPSHOT_MAGIC: &[u8; 4] = b"HMX1";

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
    pub row_revision: u64,
    pub rows: Vec<Bytes>,
}

#[derive(Clone, Debug)]
pub struct SnapshotDelta {
    pub base_revision: u64,
    pub revision: u64,
    pub cols: u16,
    pub rows: u16,
    pub session_label: String,
    pub window_label: String,
    pub pane_count: u16,
    pub panes: Vec<SnapshotPaneDelta>,
}

#[derive(Clone, Debug)]
pub struct SnapshotPaneDelta {
    pub pane_index: u16,
    pub id: PaneId,
    pub rect: Rect,
    pub focused: bool,
    pub status: PaneStatus,
    pub cursor_row: u16,
    pub cursor_col: u16,
    pub cursor_visible: bool,
    pub input_locked: bool,
    pub rows: Vec<(u16, Bytes)>,
}

pub enum SnapshotFrame {
    Full(Snapshot),
    Delta(SnapshotDelta),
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
        out.put_u8(match pane.status {
            PaneStatus::Running => 0,
            PaneStatus::Exited(_) => 1,
            PaneStatus::Closed => 2,
        });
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
    out.put_u16_le(value.len().min(u16::MAX as usize) as u16);
    out.extend_from_slice(&value.as_bytes()[..value.len().min(u16::MAX as usize)]);
}

fn take_string(data: &mut &[u8]) -> Option<String> {
    if data.remaining() < 2 {
        return None;
    }
    let len = usize::from(data.get_u16_le());
    if data.remaining() < len {
        return None;
    }
    let bytes = data.copy_to_bytes(len);
    String::from_utf8(bytes.to_vec()).ok()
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
        let status = match bytes.get_u8() {
            0 => PaneStatus::Running,
            1 => PaneStatus::Exited(0),
            _ => PaneStatus::Closed,
        };
        let cursor_row = bytes.get_u16_le();
        let cursor_col = bytes.get_u16_le();
        let cursor_visible = bytes.get_u8() != 0;
        let input_locked = bytes.get_u8() != 0;
        if bytes.remaining() < 2 {
            return None;
        }
        let row_count = usize::from(bytes.get_u16_le());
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
            row_revision: 0,
            rows,
        });
    }
    Some(Snapshot {
        revision,
        cols,
        rows,
        session_label,
        window_label,
        panes,
    })
}

fn put_pane_metadata(out: &mut BytesMut, pane: &SnapshotPane) {
    put_string(out, pane.id.as_str());
    out.put_u16_le(pane.rect.x);
    out.put_u16_le(pane.rect.y);
    out.put_u16_le(pane.rect.cols);
    out.put_u16_le(pane.rect.rows);
    out.put_u8(u8::from(pane.focused));
    out.put_u8(match pane.status {
        PaneStatus::Running => 0,
        PaneStatus::Exited(_) => 1,
        PaneStatus::Closed => 2,
    });
    out.put_u16_le(pane.cursor_row);
    out.put_u16_le(pane.cursor_col);
    out.put_u8(u8::from(pane.cursor_visible));
    out.put_u8(u8::from(pane.input_locked));
}

struct PaneMetadata {
    id: PaneId,
    rect: Rect,
    focused: bool,
    status: PaneStatus,
    cursor_row: u16,
    cursor_col: u16,
    cursor_visible: bool,
    input_locked: bool,
}

fn take_pane_metadata(data: &mut &[u8]) -> Option<PaneMetadata> {
    let id = take_string(data)?.parse().ok()?;
    if data.remaining() < 16 {
        return None;
    }
    let rect = Rect {
        x: data.get_u16_le(),
        y: data.get_u16_le(),
        cols: data.get_u16_le(),
        rows: data.get_u16_le(),
    };
    let focused = data.get_u8() != 0;
    let status = match data.get_u8() {
        0 => PaneStatus::Running,
        1 => PaneStatus::Exited(0),
        _ => PaneStatus::Closed,
    };
    let cursor_row = data.get_u16_le();
    let cursor_col = data.get_u16_le();
    let cursor_visible = data.get_u8() != 0;
    let input_locked = data.get_u8() != 0;
    Some(PaneMetadata {
        id,
        rect,
        focused,
        status,
        cursor_row,
        cursor_col,
        cursor_visible,
        input_locked,
    })
}

pub fn encode_snapshot_delta(base: &Snapshot, snapshot: &Snapshot) -> Option<Bytes> {
    if base.cols != snapshot.cols
        || base.rows != snapshot.rows
        || base.panes.len() != snapshot.panes.len()
    {
        return None;
    }
    let mut out = BytesMut::new();
    out.extend_from_slice(b"HMX2");
    out.put_u64_le(base.revision);
    out.put_u64_le(snapshot.revision);
    out.put_u16_le(snapshot.cols);
    out.put_u16_le(snapshot.rows);
    put_string(&mut out, &snapshot.session_label);
    put_string(&mut out, &snapshot.window_label);
    out.put_u16_le(snapshot.panes.len() as u16);
    let update_count_offset = out.len();
    out.put_u16_le(0);
    let mut update_count = 0_u16;
    for (pane_index, (base_pane, pane)) in base.panes.iter().zip(&snapshot.panes).enumerate() {
        if base_pane.id != pane.id
            || base_pane.rect != pane.rect
            || base_pane.rows.len() != pane.rows.len()
        {
            return None;
        }
        let changed: Vec<_> = if base_pane.row_revision == pane.row_revision {
            Vec::new()
        } else {
            pane.rows
                .iter()
                .zip(&base_pane.rows)
                .enumerate()
                .filter(|(_, (row, base_row))| row != base_row)
                .map(|(index, (row, _))| (index as u16, row))
                .collect()
        };
        let metadata_changed = base_pane.focused != pane.focused
            || base_pane.status != pane.status
            || base_pane.cursor_row != pane.cursor_row
            || base_pane.cursor_col != pane.cursor_col
            || base_pane.cursor_visible != pane.cursor_visible
            || base_pane.input_locked != pane.input_locked;
        if changed.is_empty() && !metadata_changed {
            continue;
        }
        update_count += 1;
        out.put_u16_le(pane_index as u16);
        put_pane_metadata(&mut out, pane);
        out.put_u16_le(changed.len() as u16);
        for (index, row) in changed {
            out.put_u16_le(index);
            out.put_u32_le(row.len() as u32);
            out.extend_from_slice(row);
        }
    }
    out[update_count_offset..update_count_offset + 2].copy_from_slice(&update_count.to_le_bytes());
    Some(out.freeze())
}

fn decode_snapshot_delta(mut bytes: &[u8]) -> Option<SnapshotDelta> {
    if bytes.remaining() < 4 || &bytes[..4] != b"HMX2" {
        return None;
    }
    bytes.advance(4);
    if bytes.remaining() < 20 {
        return None;
    }
    let base_revision = bytes.get_u64_le();
    let revision = bytes.get_u64_le();
    let cols = bytes.get_u16_le();
    let rows = bytes.get_u16_le();
    let session_label = take_string(&mut bytes)?;
    let window_label = take_string(&mut bytes)?;
    if bytes.remaining() < 4 {
        return None;
    }
    let pane_count = usize::from(bytes.get_u16_le());
    let update_count = usize::from(bytes.get_u16_le());
    let mut panes = Vec::with_capacity(update_count);
    for _ in 0..update_count {
        if bytes.remaining() < 2 {
            return None;
        }
        let pane_index = bytes.get_u16_le();
        let metadata = take_pane_metadata(&mut bytes)?;
        if bytes.remaining() < 2 {
            return None;
        }
        let row_count = usize::from(bytes.get_u16_le());
        let mut rows = Vec::with_capacity(row_count);
        for _ in 0..row_count {
            if bytes.remaining() < 6 {
                return None;
            }
            let index = bytes.get_u16_le();
            let len = bytes.get_u32_le() as usize;
            if bytes.remaining() < len {
                return None;
            }
            rows.push((index, bytes.copy_to_bytes(len)));
        }
        panes.push(SnapshotPaneDelta {
            pane_index,
            id: metadata.id,
            rect: metadata.rect,
            focused: metadata.focused,
            status: metadata.status,
            cursor_row: metadata.cursor_row,
            cursor_col: metadata.cursor_col,
            cursor_visible: metadata.cursor_visible,
            input_locked: metadata.input_locked,
            rows,
        });
    }
    Some(SnapshotDelta {
        base_revision,
        revision,
        cols,
        rows,
        session_label,
        window_label,
        pane_count: pane_count as u16,
        panes,
    })
}

pub fn decode_snapshot_frame(bytes: &[u8]) -> Option<SnapshotFrame> {
    if bytes.starts_with(b"HMX2") {
        decode_snapshot_delta(bytes).map(SnapshotFrame::Delta)
    } else {
        decode_snapshot(bytes).map(SnapshotFrame::Full)
    }
}

pub fn apply_snapshot_delta_in_place(snapshot: &mut Snapshot, delta: &SnapshotDelta) -> bool {
    if snapshot.revision != delta.base_revision
        || snapshot.cols != delta.cols
        || snapshot.rows != delta.rows
        || snapshot.panes.len() != usize::from(delta.pane_count)
    {
        return false;
    }
    for pane_delta in &delta.panes {
        let Some(pane) = snapshot.panes.get(usize::from(pane_delta.pane_index)) else {
            return false;
        };
        if pane.id != pane_delta.id
            || pane.rect != pane_delta.rect
            || pane_delta
                .rows
                .iter()
                .any(|(index, _)| usize::from(*index) >= pane.rows.len())
        {
            return false;
        }
    }
    snapshot.revision = delta.revision;
    if snapshot.session_label != delta.session_label {
        snapshot.session_label = delta.session_label.clone();
    }
    if snapshot.window_label != delta.window_label {
        snapshot.window_label = delta.window_label.clone();
    }
    for pane_delta in &delta.panes {
        let pane = &mut snapshot.panes[usize::from(pane_delta.pane_index)];
        pane.focused = pane_delta.focused;
        pane.status = pane_delta.status.clone();
        pane.cursor_row = pane_delta.cursor_row;
        pane.cursor_col = pane_delta.cursor_col;
        pane.cursor_visible = pane_delta.cursor_visible;
        pane.input_locked = pane_delta.input_locked;
        for (index, row) in &pane_delta.rows {
            pane.rows[usize::from(*index)] = row.clone();
        }
    }
    true
}

pub fn apply_snapshot_delta(base: &Snapshot, delta: SnapshotDelta) -> Option<Snapshot> {
    let mut snapshot = base.clone();
    apply_snapshot_delta_in_place(&mut snapshot, &delta).then_some(snapshot)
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

pub fn capture_text(screen: &vt100::Screen, trim: bool, unwrap: bool) -> String {
    let (rows, cols) = screen.size();
    let scrollback = screen.scrollback_rows();
    let mut all = Vec::with_capacity(scrollback + usize::from(rows));
    all.extend(screen.scrollback_rows_detailed(0, cols));
    all.extend(screen.rows_detailed(0, cols));
    let mut text = rows_to_text(&all, unwrap);
    if trim {
        while text.ends_with(['\n', ' ']) {
            text.pop();
        }
    }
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
    let cells = cells.take(usize::from(width)).collect::<Vec<_>>();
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
    if trim {
        while rendered.last().is_some_and(|(row, _)| row.is_empty()) {
            rendered.pop();
        }
    }
    let mut out = Vec::new();
    for (row, wrapped) in rendered {
        out.extend_from_slice(&row);
        if !(unwrap && wrapped) {
            out.extend_from_slice(b"\r\n");
        }
    }
    if !out.ends_with(b"\n") {
        out.extend_from_slice(b"\r\n");
    }
    out
}

pub fn capture_html(screen: &vt100::Screen, trim: bool, unwrap: bool) -> String {
    let (rows, cols) = screen.size();
    let mut body = String::new();
    for row in screen.scrollback_row_views() {
        render_html_row(&mut body, row.cells(), cols);
        if !(unwrap && row.wrapped()) {
            body.push('\n');
        }
    }
    for row in 0..rows {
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

pub fn pane_rows_reusing(
    screen: &vt100::Screen,
    cols: u16,
    rows: u16,
    scratch: &mut Vec<u8>,
    previous: &[Bytes],
) -> Vec<Bytes> {
    scratch.clear();
    let mut ranges = screen.write_inline_rows(cols, rows, b"\x1b[m\x1b]8;;\x1b\\", scratch);
    while ranges.len() < usize::from(rows) {
        let start = scratch.len();
        scratch.extend_from_slice(b"\x1b[m\x1b]8;;\x1b\\");
        ranges.push(start..scratch.len());
    }
    ranges
        .into_iter()
        .enumerate()
        .map(|(index, range)| {
            previous
                .get(index)
                .filter(|cached| cached.as_ref() == &scratch[range.clone()])
                .cloned()
                .unwrap_or_else(|| Bytes::copy_from_slice(&scratch[range]))
        })
        .collect()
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
            row_revision: 0,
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

    fn snapshot_fixture(revision: u64, first_row: Bytes) -> Snapshot {
        Snapshot {
            revision,
            cols: 80,
            rows: 24,
            session_label: "session".into(),
            window_label: "window".into(),
            panes: vec![SnapshotPane {
                id: "pane:test".parse().unwrap(),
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
                row_revision: revision,
                rows: vec![first_row, Bytes::from(vec![b'u'; 2048])],
            }],
        }
    }

    #[test]
    fn pane_rows_reusing_reuses_unchanged_row_storage() {
        let mut parser = vt100::Parser::new(4, 16, 0);
        parser.process(b"one\r\ntwo\r\nthree");
        let before = pane_rows(parser.screen(), 16, 4);
        parser.process(b"\x1b[1;1HONE");
        let mut scratch = Vec::new();
        let after = pane_rows_reusing(parser.screen(), 16, 4, &mut scratch, &before);
        assert_eq!(after[0].as_ref()[..3], *b"ONE");
        assert_ne!(before[0].as_ptr(), after[0].as_ptr());
        assert_eq!(before[1].as_ptr(), after[1].as_ptr());
        assert_eq!(before[2].as_ptr(), after[2].as_ptr());
        assert!(scratch.capacity() >= scratch.len());
    }

    #[test]
    fn snapshot_delta_round_trips_rows_and_metadata() {
        let base = snapshot_fixture(7, Bytes::from(vec![b'a'; 2048]));
        let mut next = snapshot_fixture(8, Bytes::from(vec![b'b'; 2048]));
        next.panes[0].cursor_row = 1;
        next.panes[0].cursor_col = 4;
        next.panes[0].input_locked = true;

        let encoded = encode_snapshot_delta(&base, &next).unwrap();
        assert!(encoded.len() < encode_snapshot(&next).len());
        let frame = decode_snapshot_frame(&encoded).unwrap();
        let SnapshotFrame::Delta(delta) = frame else {
            panic!("expected delta snapshot");
        };
        let decoded = apply_snapshot_delta(&base, delta).unwrap();

        assert_eq!(decoded.revision, 8);
        assert_eq!(decoded.panes[0].rows[0], Bytes::from(vec![b'b'; 2048]));
        assert_eq!(decoded.panes[0].rows[1], Bytes::from(vec![b'u'; 2048]));
        assert!(decoded.panes[0].input_locked);
        assert_eq!(decoded.panes[0].cursor_row, 1);
        assert_eq!(decoded.panes[0].cursor_col, 4);
    }

    #[test]
    fn sparse_snapshot_delta_applies_to_multi_pane_layout() {
        let base = snapshot_fixture(7, Bytes::from_static(b"before"));
        let mut next = base.clone();
        next.revision = 8;
        next.panes.push(base.panes[0].clone());
        next.panes[1].id = "pane:second".parse().unwrap();
        next.panes[1].row_revision = base.panes[0].row_revision + 1;
        next.panes[1].rows[0] = Bytes::from_static(b"changed");
        let mut base = base;
        base.panes.push(base.panes[0].clone());
        base.panes[1].id = "pane:second".parse().unwrap();

        let encoded = encode_snapshot_delta(&base, &next).unwrap();
        let SnapshotFrame::Delta(delta) = decode_snapshot_frame(&encoded).unwrap() else {
            panic!("expected delta snapshot");
        };
        assert_eq!(delta.panes.len(), 1);
        let decoded = apply_snapshot_delta(&base, delta).unwrap();
        assert_eq!(decoded.panes[0].rows[0], Bytes::from_static(b"before"));
        assert_eq!(decoded.panes[1].rows[0], Bytes::from_static(b"changed"));
    }

    #[test]
    fn invalid_delta_does_not_partially_mutate_in_place() {
        let base = snapshot_fixture(7, Bytes::from_static(b"before"));
        let mut delta = SnapshotDelta {
            base_revision: 7,
            revision: 8,
            cols: base.cols,
            rows: base.rows,
            session_label: base.session_label.clone(),
            window_label: base.window_label.clone(),
            pane_count: 1,
            panes: vec![SnapshotPaneDelta {
                pane_index: 0,
                id: base.panes[0].id.clone(),
                rect: base.panes[0].rect,
                focused: false,
                status: PaneStatus::Closed,
                cursor_row: 9,
                cursor_col: 9,
                cursor_visible: false,
                input_locked: true,
                rows: vec![(99, Bytes::from_static(b"invalid"))],
            }],
        };
        let mut target = base.clone();
        assert!(!apply_snapshot_delta_in_place(&mut target, &delta));
        assert_eq!(target.revision, base.revision);
        assert!(target.panes[0].focused);
        delta.panes[0].rows[0].0 = 0;
        assert!(apply_snapshot_delta_in_place(&mut target, &delta));
        assert_eq!(target.revision, 8);
        assert_eq!(target.panes[0].rows[0], Bytes::from_static(b"invalid"));
        assert!(!target.panes[0].focused);
    }

    #[test]
    fn snapshot_delta_rejects_layout_or_base_mismatches() {
        let base = snapshot_fixture(7, Bytes::from_static(b"before"));
        let mut resized = snapshot_fixture(8, Bytes::from_static(b"before"));
        resized.panes[0].rect.cols = 79;
        assert!(encode_snapshot_delta(&base, &resized).is_none());

        let next = snapshot_fixture(8, Bytes::from_static(b"after"));
        let encoded = encode_snapshot_delta(&base, &next).unwrap();
        let SnapshotFrame::Delta(delta) = decode_snapshot_frame(&encoded).unwrap() else {
            panic!("expected delta snapshot");
        };
        let wrong_base = snapshot_fixture(6, Bytes::from_static(b"before"));
        assert!(apply_snapshot_delta(&wrong_base, delta).is_none());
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
        assert!(vt.windows(4).any(|bytes| bytes == b"1;32"));
        assert!(vt.ends_with(b"\r\n"));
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
