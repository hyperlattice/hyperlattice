#[test]
fn decaln_fills_the_screen_with_alignment_characters() {
    let mut parser = vt100::Parser::new(2, 4, 0);
    parser.process(b"ready");
    parser.process(b"\x1b#8");
    assert_eq!(parser.screen().contents(), "EEEE\nEEEE");
}

#[test]
fn decaln_resets_rendition_margins_and_the_cursor() {
    let mut parser = vt100::Parser::new(3, 4, 0);
    parser.process(b"\x1b[41m\x1b[2;3r\x1b[?6h\x1b[3;3H\x1b#8");
    assert_eq!(parser.screen().cursor_position(), (0, 0));
    assert_eq!(
        parser.screen().cell(0, 0).unwrap().bgcolor(),
        vt100::Color::Default
    );
}
