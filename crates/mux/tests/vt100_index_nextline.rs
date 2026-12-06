#[test]
fn index_moves_down_without_changing_the_column() {
    let mut parser = vt100::Parser::new(4, 10, 0);
    parser.process(b"\x1b[1;3H\x1bD");
    assert_eq!(parser.screen().cursor_position(), (1, 2));
}

#[test]
fn next_line_moves_down_to_the_first_column() {
    let mut parser = vt100::Parser::new(4, 10, 0);
    parser.process(b"\x1b[1;3H\x1bE");
    assert_eq!(parser.screen().cursor_position(), (1, 0));
}
