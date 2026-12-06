#[test]
fn autowrap_mode_controls_right_margin_output() {
    let mut parser = vt100::Parser::new(2, 3, 0);
    parser.process(b"abcde");
    let rows: Vec<_> = parser.screen().rows_detailed(0, 3).collect();
    assert_eq!(rows, [("abc".to_string(), true), ("de".to_string(), false)]);

    let mut parser = vt100::Parser::new(2, 3, 0);
    parser.process(b"\x1b[?7labcde");
    assert!(!parser.screen().autowrap());
    let rows: Vec<_> = parser.screen().rows_detailed(0, 3).collect();
    assert_eq!(rows, [("abe".to_string(), false), (String::new(), false)]);
    assert_eq!(parser.screen().cursor_position(), (0, 2));

    parser.process(b"\x1b[?7hf");
    assert!(parser.screen().autowrap());
    let rows: Vec<_> = parser.screen().rows_detailed(0, 3).collect();
    assert_eq!(rows, [("abf".to_string(), false), (String::new(), false)]);
}
