use crate::model::{PaneId, PaneStatus, Rect};
use bytes::{Buf, BufMut, Bytes, BytesMut};

pub const SNAPSHOT_MAGIC: &[u8; 4] = b"HMX7";

#[derive(Clone, Debug)]
pub struct SnapshotPane {
    pub id: PaneId,
    pub rect: Rect,
    pub focused: bool,
    pub status: PaneStatus,
    pub cursor_row: u16,
    pub cursor_col: u16,
    pub cursor_visible: bool,
    pub cursor_style: vt100::CursorStyle,
    pub bracketed_paste: bool,
    pub focus_events: bool,
    pub application_cursor: bool,
    pub mouse_mode: vt100::MouseProtocolMode,
    pub mouse_encoding: vt100::MouseProtocolEncoding,
    pub label: String,
    pub title: String,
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

pub fn encode_snapshot(snapshot: &Snapshot) -> Bytes {
    encode_snapshot_for_protocol(snapshot, crate::model::PROTOCOL_VERSION)
}

pub fn encode_snapshot_for_protocol(snapshot: &Snapshot, protocol: u16) -> Bytes {
    let protocol = protocol.clamp(1, crate::model::PROTOCOL_VERSION);
    let magic = match protocol {
        1 => b"HMX1",
        2 => b"HMX2",
        3 => b"HMX3",
        4 => b"HMX4",
        5 => b"HMX5",
        6 => b"HMX6",
        _ => SNAPSHOT_MAGIC,
    };
    let mut out = BytesMut::new();
    out.extend_from_slice(magic);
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
        if protocol >= 7 {
            out.put_u8(cursor_style_code(pane.cursor_style));
        }
        if protocol >= 2 {
            out.put_u8(u8::from(pane.bracketed_paste));
        }
        if protocol >= 4 {
            out.put_u8(u8::from(pane.focus_events));
        }
        if protocol >= 5 {
            out.put_u8(u8::from(pane.application_cursor));
        }
        if protocol >= 3 {
            out.put_u8(match pane.mouse_mode {
                vt100::MouseProtocolMode::None => 0,
                vt100::MouseProtocolMode::Press => 1,
                vt100::MouseProtocolMode::PressRelease => 2,
                vt100::MouseProtocolMode::ButtonMotion => 3,
                vt100::MouseProtocolMode::AnyMotion => 4,
            });
            out.put_u8(match pane.mouse_encoding {
                vt100::MouseProtocolEncoding::Default => 0,
                vt100::MouseProtocolEncoding::Utf8 => 1,
                vt100::MouseProtocolEncoding::Sgr => 2,
            });
        }
        if protocol >= 6 {
            put_string(&mut out, &pane.label);
            put_string(&mut out, &pane.title);
        }
        out.put_u16_le(pane.rows.len() as u16);
        for row in &pane.rows {
            out.put_u32_le(row.len() as u32);
            out.extend_from_slice(row);
        }
    }
    out.freeze()
}

fn cursor_style_code(style: vt100::CursorStyle) -> u8 {
    match style {
        vt100::CursorStyle::BlinkingBlock => 1,
        vt100::CursorStyle::SteadyBlock => 2,
        vt100::CursorStyle::BlinkingUnderline => 3,
        vt100::CursorStyle::SteadyUnderline => 4,
        vt100::CursorStyle::BlinkingBar => 5,
        vt100::CursorStyle::SteadyBar => 6,
    }
}

fn decode_cursor_style(code: u8) -> vt100::CursorStyle {
    match code {
        2 => vt100::CursorStyle::SteadyBlock,
        3 => vt100::CursorStyle::BlinkingUnderline,
        4 => vt100::CursorStyle::SteadyUnderline,
        5 => vt100::CursorStyle::BlinkingBar,
        6 => vt100::CursorStyle::SteadyBar,
        _ => vt100::CursorStyle::BlinkingBlock,
    }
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
    if bytes.remaining() < 4 {
        return None;
    }
    let protocol = match &bytes[..4] {
        b"HMX1" => 1,
        b"HMX2" => 2,
        b"HMX3" => 3,
        b"HMX4" => 4,
        b"HMX5" => 5,
        b"HMX6" => 6,
        magic if magic == SNAPSHOT_MAGIC => 7,
        _ => return None,
    };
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
        let fixed_len = 15
            + usize::from(protocol >= 2)
            + usize::from(protocol >= 3) * 2
            + usize::from(protocol >= 4)
            + usize::from(protocol >= 5)
            + usize::from(protocol >= 7);
        if bytes.remaining() < fixed_len {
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
        let cursor_style = if protocol >= 7 {
            decode_cursor_style(bytes.get_u8())
        } else {
            vt100::CursorStyle::default()
        };
        let bracketed_paste = protocol >= 2 && bytes.get_u8() != 0;
        let focus_events = protocol >= 4 && bytes.get_u8() != 0;
        let application_cursor = protocol >= 5 && bytes.get_u8() != 0;
        let mouse_mode = if protocol >= 3 {
            match bytes.get_u8() {
                1 => vt100::MouseProtocolMode::Press,
                2 => vt100::MouseProtocolMode::PressRelease,
                3 => vt100::MouseProtocolMode::ButtonMotion,
                4 => vt100::MouseProtocolMode::AnyMotion,
                _ => vt100::MouseProtocolMode::None,
            }
        } else {
            vt100::MouseProtocolMode::None
        };
        let mouse_encoding = if protocol >= 3 {
            match bytes.get_u8() {
                1 => vt100::MouseProtocolEncoding::Utf8,
                2 => vt100::MouseProtocolEncoding::Sgr,
                _ => vt100::MouseProtocolEncoding::Default,
            }
        } else {
            vt100::MouseProtocolEncoding::Default
        };
        let (label, title) = if protocol >= 6 {
            (take_string(&mut bytes)?, take_string(&mut bytes)?)
        } else {
            (String::new(), String::new())
        };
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
            cursor_style,
            bracketed_paste,
            focus_events,
            application_cursor,
            mouse_mode,
            mouse_encoding,
            label,
            title,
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
        if self.underline {
            css.push_str("text-decoration:underline;");
        }
        if self.inverse {
            css.push_str("filter:invert(1);");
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

fn render_html_row<'a>(
    html: &mut String,
    cells: impl Iterator<Item = &'a vt100::Cell>,
    width: u16,
) {
    let cells = cells.take(usize::from(width)).collect::<Vec<_>>();
    let mut end = cells.len();
    while end > 0 {
        let cell = cells[end - 1];
        if cell.has_contents() || !HtmlCellStyle::from_cell(cell).is_default() {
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
        let style = HtmlCellStyle::from_cell(cell);
        if active_style != Some(style) {
            push_html_escaped(html, &text);
            text.clear();
            if active_style.is_some() {
                html.push_str("</span>");
            }
            active_style = None;
            if !style.is_default() {
                html.push_str("<span style=\"");
                html.push_str(&style.css());
                html.push_str("\">");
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
    if active_style.is_some() {
        html.push_str("</span>");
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
}

pub fn capture_vt(screen: &vt100::Screen, trim: bool, unwrap: bool) -> Vec<u8> {
    let (rows, cols) = screen.size();
    let mut rendered = Vec::new();
    for row in 0..screen.scrollback_rows() {
        let mut bytes = Vec::new();
        if let Some(cells) = screen.scrollback_row_cells(row) {
            render_vt_row(&mut bytes, cells, cols);
        }
        rendered.push((bytes, screen.scrollback_row_wrapped(row)));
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
    for row in 0..screen.scrollback_rows() {
        if let Some(cells) = screen.scrollback_row_cells(row) {
            render_html_row(&mut body, cells, cols);
        }
        if !(unwrap && screen.scrollback_row_wrapped(row)) {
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
        "<pre class=\"terminal\" style=\"background:#111;color:#d3d7cf;line-height:1.15\">",
    );
    html.push_str(&body);
    html.push_str("</pre>\n");
    html
}

pub fn pane_rows(screen: &vt100::Screen, cols: u16, rows: u16) -> Vec<Bytes> {
    screen
        .rows_formatted(0, cols)
        .take(usize::from(rows))
        .map(|mut row| {
            row.extend_from_slice(b"\x1b[m");
            Bytes::from(row)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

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
            cursor_style: vt100::CursorStyle::SteadyBar,
            bracketed_paste: true,
            focus_events: true,
            application_cursor: true,
            mouse_mode: vt100::MouseProtocolMode::AnyMotion,
            mouse_encoding: vt100::MouseProtocolEncoding::Sgr,
            label: "worker".into(),
            title: "build output".into(),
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
        assert_eq!(decoded.panes[0].cursor_style, vt100::CursorStyle::SteadyBar);
        assert!(decoded.panes[0].bracketed_paste);
        assert!(decoded.panes[0].focus_events);
        assert!(decoded.panes[0].application_cursor);
        assert_eq!(
            decoded.panes[0].mouse_mode,
            vt100::MouseProtocolMode::AnyMotion
        );
        assert_eq!(
            decoded.panes[0].mouse_encoding,
            vt100::MouseProtocolEncoding::Sgr
        );
        assert_eq!(decoded.panes[0].label, "worker");
        assert_eq!(decoded.panes[0].title, "build output");
        assert_eq!(decoded.panes[0].rows[0].as_ref(), b"hello");
    }

    #[test]
    fn snapshot_encoding_roundtrips_every_protocol_version() {
        for protocol in 1..=crate::model::PROTOCOL_VERSION {
            let pane = SnapshotPane {
                id: PaneId::new(),
                rect: Rect {
                    x: 0,
                    y: 0,
                    cols: 30,
                    rows: 10,
                },
                focused: true,
                status: PaneStatus::Running,
                cursor_row: 0,
                cursor_col: 0,
                cursor_visible: true,
                cursor_style: vt100::CursorStyle::SteadyBar,
                bracketed_paste: true,
                focus_events: true,
                application_cursor: true,
                mouse_mode: vt100::MouseProtocolMode::AnyMotion,
                mouse_encoding: vt100::MouseProtocolEncoding::Sgr,
                label: "worker".into(),
                title: "build output".into(),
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
            let decoded = decode_snapshot(&encode_snapshot_for_protocol(&snapshot, protocol))
                .unwrap_or_else(|| panic!("protocol {protocol} did not decode"));
            assert_eq!(decoded.panes[0].rows[0].as_ref(), b"hello");
            assert_eq!(
                decoded.panes[0].cursor_style,
                if protocol >= 7 {
                    vt100::CursorStyle::SteadyBar
                } else {
                    vt100::CursorStyle::BlinkingBlock
                }
            );
            assert_eq!(decoded.panes[0].bracketed_paste, protocol >= 2);
            assert_eq!(decoded.panes[0].focus_events, protocol >= 4);
            assert_eq!(decoded.panes[0].application_cursor, protocol >= 5);
            assert_eq!(decoded.panes[0].label.is_empty(), protocol < 6);
        }
    }

    #[test]
    fn snapshot_decoder_accepts_hmx6_frames_without_cursor_styles() {
        let pane = SnapshotPane {
            id: PaneId::new(),
            rect: Rect {
                x: 0,
                y: 0,
                cols: 30,
                rows: 10,
            },
            focused: true,
            status: PaneStatus::Running,
            cursor_row: 0,
            cursor_col: 0,
            cursor_visible: true,
            cursor_style: vt100::CursorStyle::SteadyBar,
            bracketed_paste: false,
            focus_events: false,
            application_cursor: false,
            mouse_mode: vt100::MouseProtocolMode::None,
            mouse_encoding: vt100::MouseProtocolEncoding::Default,
            label: "worker".into(),
            title: "build output".into(),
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
        let mut encoded = encode_snapshot(&snapshot).to_vec();
        let mut position = 4 + 8 + 2 + 2;
        for _ in 0..2 {
            let len = u16::from_le_bytes([encoded[position], encoded[position + 1]]) as usize;
            position += 2 + len;
        }
        position += 2;
        let id_len = u16::from_le_bytes([encoded[position], encoded[position + 1]]) as usize;
        position += 2 + id_len;
        encoded.remove(position + 15);
        encoded[..4].copy_from_slice(b"HMX6");

        let decoded = decode_snapshot(&encoded).unwrap();
        assert_eq!(decoded.panes[0].label, "worker");
        assert_eq!(
            decoded.panes[0].cursor_style,
            vt100::CursorStyle::BlinkingBlock
        );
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
}
