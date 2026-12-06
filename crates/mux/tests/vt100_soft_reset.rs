#[test]
fn soft_reset_restores_editing_state_without_erasing_screen() {
    let mut parser = vt100::Parser::new(4, 10, 0);
    parser.process(b"ab\x1b[1;32m\x1b[?6h\x1b[?25l\x1b[2;3r\x1b[1;3H\x1b[!p");
    assert_eq!(parser.screen().cell(0, 0).unwrap().contents(), "a");
    assert!(!parser.screen().cell(0, 0).unwrap().bold());
    assert!(!parser.screen().hide_cursor());
    assert_eq!(parser.screen().cursor_position(), (1, 2));

    parser.process(b"\x1b[4;1Hx");
    assert_eq!(parser.screen().cell(3, 0).unwrap().contents(), "x");
}

#[test]
fn soft_reset_restores_application_modes_and_saved_cursor() {
    let mut parser = vt100::Parser::new(4, 10, 0);
    parser.process(b"\x1b[?1h\x1b=\x1b[3;4H\x1b7\x1b[!p\x1b8x");
    assert!(!parser.screen().application_cursor());
    assert_eq!(parser.screen().cursor_position(), (0, 1));
}

#[test]
fn alternate_screen_soft_reset_preserves_primary_saved_cursor_attributes() {
    let mut parser = vt100::Parser::new(4, 10, 0);
    parser.process(b"\x1b[1m\x1b7\x1b[?1049h\x1b[!p\x1b[?1049l\x1b8x");
    assert!(parser.screen().cell(0, 0).unwrap().bold());
}
