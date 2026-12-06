// Regression coverage for the compressed row representations in the vendored vt100 dependency.
use vt100::Color;

fn cell(parser: &vt100::Parser, row: u16, col: u16) -> vt100::Cell {
    parser.screen().cell(row, col).unwrap().clone()
}

#[test]
fn styled_partial_rows_keep_default_empty_tail() {
    let mut parser = vt100::Parser::new(4, 12, 20);
    parser.process(b"\x1b[32mab");

    assert_eq!(cell(&parser, 0, 0).contents(), "a");
    assert_eq!(cell(&parser, 0, 0).fgcolor(), Color::Idx(2));
    assert_eq!(cell(&parser, 0, 1).contents(), "b");
    assert_eq!(cell(&parser, 0, 1).fgcolor(), Color::Idx(2));
    for col in 2..12 {
        let cell = cell(&parser, 0, col);
        assert!(!cell.has_contents(), "column {col} should be empty");
        assert_eq!(cell.fgcolor(), Color::Default, "column {col}");
    }
}

#[test]
fn same_style_jump_write_does_not_fill_the_gap() {
    let mut parser = vt100::Parser::new(4, 12, 20);
    parser.process(b"\x1b[32mab\x1b[1;6Hcd");

    assert_eq!(cell(&parser, 0, 0).contents(), "a");
    assert_eq!(cell(&parser, 0, 1).contents(), "b");
    for col in 2..5 {
        let cell = cell(&parser, 0, col);
        assert!(!cell.has_contents(), "column {col} should remain empty");
        assert_eq!(cell.fgcolor(), Color::Default, "column {col}");
    }
    assert_eq!(cell(&parser, 0, 5).contents(), "c");
    assert_eq!(cell(&parser, 0, 5).fgcolor(), Color::Idx(2));
    assert_eq!(cell(&parser, 0, 6).contents(), "d");
    assert_eq!(cell(&parser, 0, 6).fgcolor(), Color::Idx(2));
}

#[test]
fn styled_rows_survive_scrolling_and_scrollback_queries() {
    let mut parser = vt100::Parser::new(3, 8, 20);
    parser.process(b"\x1b[32mone\r\ntwo\r\nthree\r\nfour");

    assert_eq!(parser.screen().scrollback_rows(), 1);
    let first = parser
        .screen()
        .scrollback_row_cells(0)
        .unwrap()
        .collect::<Vec<_>>();
    assert_eq!(first[0].contents(), "o");
    assert_eq!(first[0].fgcolor(), Color::Idx(2));
    assert_eq!(first[1].contents(), "n");
    assert_eq!(first[2].contents(), "e");
    for cell in &first[3..] {
        assert!(!cell.has_contents());
        assert_eq!(cell.fgcolor(), Color::Default);
    }
}

#[test]
fn compressed_rows_resize_without_inventing_styled_cells() {
    let mut parser = vt100::Parser::new(3, 8, 20);
    parser.process(b"\x1b[31mabc");
    parser.screen_mut().set_size(3, 12);

    assert_eq!(cell(&parser, 0, 0).contents(), "a");
    assert_eq!(cell(&parser, 0, 0).fgcolor(), Color::Idx(1));
    for col in 3..12 {
        let cell = cell(&parser, 0, col);
        assert!(!cell.has_contents(), "column {col} should be empty");
        assert_eq!(cell.fgcolor(), Color::Default, "column {col}");
    }

    parser.process(b"\x1b[1;5H\x1b[31md");
    assert_eq!(cell(&parser, 0, 4).contents(), "d");
    assert_eq!(cell(&parser, 0, 4).fgcolor(), Color::Idx(1));
}

#[test]
fn alternate_screen_and_edit_controls_retain_contents() {
    let mut parser = vt100::Parser::new(5, 12, 20);
    parser.process(b"\x1b[32mmain\x1b[?1049halt\x1b[2K\x1b[1;1Hxy\x1b[?1049l");

    assert_eq!(cell(&parser, 0, 0).contents(), "m");
    assert_eq!(cell(&parser, 0, 0).fgcolor(), Color::Idx(2));
    assert_eq!(cell(&parser, 0, 3).contents(), "n");
    assert!(!cell(&parser, 0, 4).has_contents());
}

#[test]
fn full_plain_rows_format_as_contiguous_bytes() {
    let mut parser = vt100::Parser::new(2, 8, 20);
    parser.process(b"abcdefgh");

    let row = parser.screen().rows_formatted(0, 8).next().unwrap();
    assert_eq!(row, b"abcdefgh");
}

#[test]
fn full_uniform_styled_rows_keep_their_style_prefix() {
    let mut parser = vt100::Parser::new(2, 8, 20);
    parser.process(b"\x1b[32mabcdefgh");

    let row = parser.screen().rows_formatted(0, 8).next().unwrap();
    assert_eq!(row, b"\x1b[32mabcdefgh");
    assert_eq!(cell(&parser, 0, 0).fgcolor(), Color::Idx(2));
}

#[test]
fn formatted_full_rows_advance_to_later_rows() {
    let mut parser = vt100::Parser::new(3, 8, 20);
    parser.process(b"abcdefgh\r\nijklmnop");

    let contents = parser.screen().contents_formatted();
    let first = contents
        .windows(8)
        .position(|part| part == b"abcdefgh")
        .unwrap();
    let second = contents
        .windows(8)
        .position(|part| part == b"ijklmnop")
        .unwrap();
    assert!(first < second);
    assert!(
        contents.windows(2).any(|part| part == b"\r\n"),
        "formatted rows must move the cursor to the second row: {contents:?}"
    );
}
