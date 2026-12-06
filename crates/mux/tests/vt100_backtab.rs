#[test]
fn backward_tab_moves_to_previous_tab_stops() {
    let mut parser = vt100::Parser::new(1, 30, 0);
    parser.process(b"\x1b[20G\x1b[Z");
    assert_eq!(parser.screen().cursor_position(), (0, 16));
    parser.process(b"\x1b[2Z");
    assert_eq!(parser.screen().cursor_position(), (0, 0));
}
