#[test]
fn horizontal_position_absolute_matches_cha() {
    let mut parser = vt100::Parser::new(2, 20, 0);
    parser.process(b"\x1b[12`");
    assert_eq!(parser.screen().cursor_position(), (0, 11));
}
