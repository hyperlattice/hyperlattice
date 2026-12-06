#[test]
fn ecma_cursor_aliases_move_like_their_ansi_equivalents() {
    let mut parser = vt100::Parser::new(5, 8, 0);
    parser.process(b"\x1b[2;3f");
    assert_eq!(parser.screen().cursor_position(), (1, 2));
    parser.process(b"\x1b[2a");
    assert_eq!(parser.screen().cursor_position(), (1, 4));
    parser.process(b"\x1b[1e");
    assert_eq!(parser.screen().cursor_position(), (2, 4));
    parser.process(b"\x1b[2`");
    assert_eq!(parser.screen().cursor_position(), (2, 1));
}

#[test]
fn horizontal_tab_sequences_move_by_count() {
    let mut parser = vt100::Parser::new(3, 30, 0);
    parser.process(b"\x1b[2I");
    assert_eq!(parser.screen().cursor_position(), (0, 16));
    parser.process(b"\x1b[2Z");
    assert_eq!(parser.screen().cursor_position(), (0, 0));
}
