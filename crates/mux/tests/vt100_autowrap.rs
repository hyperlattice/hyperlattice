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

#[test]
fn nowrap_does_not_scroll_for_a_wide_character_that_cannot_fit() {
    let mut parser = vt100::Parser::new(2, 3, 0);
    parser.process("\x1b[?7lab\u{754c}x".as_bytes());
    let rows: Vec<_> = parser.screen().rows_detailed(0, 3).collect();
    assert_eq!(rows, [("abx".to_string(), false), (String::new(), false)]);
}

#[test]
fn nowrap_combining_marks_attach_to_the_right_margin_glyph() {
    let mut parser = vt100::Parser::new(2, 3, 0);
    parser.process("\x1b[?7labc\u{301}".as_bytes());
    assert_eq!(parser.screen().rows(0, 3).next().unwrap(), "abc\u{301}");
}

#[test]
fn nowrap_clamps_the_cursor_after_a_wide_character_fills_the_row() {
    let mut parser = vt100::Parser::new(2, 4, 0);
    parser.process("\x1b[?7lab\u{754c}".as_bytes());
    assert_eq!(parser.screen().cursor_position(), (0, 3));
    assert_eq!(parser.screen().rows(0, 4).next().unwrap(), "ab\u{754c}");
}
