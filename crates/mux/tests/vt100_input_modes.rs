#[test]
fn focus_event_mode_roundtrips_through_parser_and_input_modes() {
    let mut parser = vt100::Parser::new(24, 80, 0);
    assert!(!parser.screen().focus_events());

    parser.process(b"\x1b[?1004h");
    assert!(parser.screen().focus_events());
    assert!(
        parser
            .screen()
            .input_mode_formatted()
            .windows(8)
            .any(|window| window == b"\x1b[?1004h")
    );

    let previous = parser.screen().clone();
    parser.process(b"\x1b[?1004l");
    assert!(!parser.screen().focus_events());
    assert!(
        parser
            .screen()
            .input_mode_diff(&previous)
            .windows(8)
            .any(|window| window == b"\x1b[?1004l")
    );
}

#[test]
fn cursor_style_roundtrips_through_parser() {
    let mut parser = vt100::Parser::new(24, 80, 0);
    assert_eq!(
        parser.screen().cursor_style(),
        vt100::CursorStyle::BlinkingBlock
    );

    parser.process(b"\x1b[6 q");
    assert_eq!(
        parser.screen().cursor_style(),
        vt100::CursorStyle::SteadyBar
    );

    parser.process(b"\x1b[4 q");
    assert_eq!(
        parser.screen().cursor_style(),
        vt100::CursorStyle::SteadyUnderline
    );

    parser.process(b"\x1bc");
    assert_eq!(
        parser.screen().cursor_style(),
        vt100::CursorStyle::BlinkingBlock
    );
}
