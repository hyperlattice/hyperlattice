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
        if bytes.remaining() < 17 {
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
    let mut remaining = scrollback;
    while remaining > 0 {
        let mut view = screen.clone();
        view.set_scrollback(remaining);
        let take = remaining.min(usize::from(rows));
        all.extend(view.rows_detailed(0, cols).take(take));
        remaining -= take;
    }
    all.extend(screen.rows_detailed(0, cols));
    let mut text = rows_to_text(&all, unwrap);
    if trim {
        while text.ends_with(['\n', ' ']) {
            text.pop();
        }
    }
    if !text.is_empty() {
        text.push('\n');
    }
    text
}

pub fn capture_html(screen: &vt100::Screen, trim: bool, unwrap: bool) -> String {
    let text = capture_text(screen, trim, unwrap);
    let mut html = String::from("<pre class=\"terminal\">");
    for byte in text.bytes() {
        match byte {
            b'&' => html.push_str("&amp;"),
            b'<' => html.push_str("&lt;"),
            b'>' => html.push_str("&gt;"),
            b'\"' => html.push_str("&quot;"),
            0x20..=0x7e => html.push(byte as char),
            b'\n' => html.push('\n'),
            _ => {}
        }
    }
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
    fn capture_preserves_scrollback() {
        let mut parser = vt100::Parser::new(3, 8, 10);
        parser.process(b"one\r\ntwo\r\nthree\r\nfour\r\nfive\r\n");
        let text = capture_text(parser.screen(), false, false);
        assert!(text.contains("one"));
        assert!(text.contains("five"));
    }
}
