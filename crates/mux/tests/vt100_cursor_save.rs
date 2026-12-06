#[test]
fn csi_saves_and_restores_the_cursor() {
    let mut parser = vt100::Parser::new(4, 20, 0);
    parser.process(b"ab\x1b[s\x1b[3;10Hz\x1b[uc");
    assert_eq!(parser.screen().cursor_position(), (0, 3));
    assert_eq!(parser.screen().rows(0, 20).next().unwrap(), "abc");
    assert_eq!(parser.screen().cell(2, 9).unwrap().contents(), "z");
}
