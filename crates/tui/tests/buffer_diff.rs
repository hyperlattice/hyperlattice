use ratatui::buffer::{Buffer, CellWidth};
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use unicode_width::UnicodeWidthStr;

#[test]
fn single_character_widths_match_string_widths() {
    for c in (0..=u32::from(char::MAX)).filter_map(char::from_u32) {
        if c.is_control() {
            continue;
        }
        let mut bytes = [0; 4];
        let symbol = c.encode_utf8(&mut bytes);
        let expected = if matches!(c, '\u{FF9E}' | '\u{FF9F}') {
            1
        } else {
            symbol.width() as u16
        };
        assert_eq!(symbol.cell_width(), expected, "U+{:04X}", u32::from(c));
    }
}

#[test]
fn multi_character_widths_keep_sequence_rules() {
    assert_eq!("e\u{301}".cell_width(), 1);
    assert_eq!("👍🏽".cell_width(), 2);
    assert_eq!("❤\u{FE0F}".cell_width(), 2);
}

fn updates(prev: &Buffer, next: &Buffer) -> Vec<(u16, u16, String)> {
    prev.diff(next)
        .into_iter()
        .map(|(x, y, cell)| (x, y, cell.symbol().to_owned()))
        .collect()
}

#[test]
fn equal_wide_cells_skip_their_hidden_trailing_cell() {
    let area = Rect::new(0, 0, 4, 1);
    let mut prev = Buffer::empty(area);
    let mut next = Buffer::empty(area);
    prev.set_string(0, 0, "コab", Style::default());
    next.set_string(0, 0, "コab", Style::default());
    prev[(1, 0)].set_symbol("x");
    assert!(updates(&prev, &next).is_empty());
}

#[test]
fn diff_reports_symbol_style_and_width_changes() {
    let area = Rect::new(0, 0, 6, 2);
    let mut prev = Buffer::empty(area);
    prev.set_string(0, 0, "─│ab", Style::default());
    prev.set_string(0, 1, "コcd", Style::default());
    let mut next = prev.clone();
    assert!(updates(&prev, &next).is_empty());
    next[(0, 0)].set_symbol("┃");
    next[(2, 0)].set_fg(Color::Red);
    next.set_string(0, 1, "xy", Style::default());
    assert_eq!(
        updates(&prev, &next),
        vec![
            (0, 0, "┃".to_owned()),
            (2, 0, "a".to_owned()),
            (0, 1, "x".to_owned()),
            (1, 1, "y".to_owned()),
        ]
    );
}

#[test]
fn blank_cells_equal_space_cells() {
    let area = Rect::new(0, 0, 3, 1);
    let prev = Buffer::empty(area);
    let mut next = Buffer::empty(area);
    next.set_string(0, 0, "   ", Style::default());
    assert!(updates(&prev, &next).is_empty());
}
