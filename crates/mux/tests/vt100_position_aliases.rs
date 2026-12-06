#[test]
fn horizontal_vertical_position_moves_the_cursor() {
    let mut parser = vt100::Parser::new(5, 10, 0);
    parser.process(b"\x1b[2;3f");
    assert_eq!(parser.screen().cursor_position(), (1, 2));
}

#[test]
fn vertical_and_horizontal_position_relative_move_the_cursor() {
    let mut parser = vt100::Parser::new(8, 12, 0);
    parser.process(b"\x1b[2;3f\x1b[2e\x1b[4a");
    assert_eq!(parser.screen().cursor_position(), (3, 6));
}
