#[test]
fn newline_mode_controls_line_feed_carriage_return_behavior() {
    let mut parser = vt100::Parser::new(3, 5, 0);
    parser.process(b"abc\nx");
    assert!(!parser.screen().newline_mode());
    let rows: Vec<_> = parser.screen().rows(0, 5).collect();
    assert_eq!(rows[0], "abc");
    assert_eq!(rows[1], "   x");

    let mut parser = vt100::Parser::new(3, 5, 0);
    parser.process(b"\x1b[20habc\nx");
    assert!(parser.screen().newline_mode());
    let rows: Vec<_> = parser.screen().rows(0, 5).collect();
    assert_eq!(rows[0], "abc");
    assert_eq!(rows[1], "x");

    parser.process(b"\x1b[20l");
    assert!(!parser.screen().newline_mode());
}
