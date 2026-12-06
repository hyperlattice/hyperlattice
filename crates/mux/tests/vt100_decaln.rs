#[test]
fn decaln_fills_the_screen_with_alignment_characters() {
    let mut parser = vt100::Parser::new(2, 4, 0);
    parser.process(b"ready");
    parser.process(b"\x1b#8");
    assert_eq!(parser.screen().contents(), "EEEE\nEEEE");
}

#[test]
fn decaln_uses_current_attributes() {
    let mut parser = vt100::Parser::new(1, 2, 0);
    parser.process(b"\x1b[41m\x1b#8");
    assert_eq!(
        parser.screen().cell(0, 0).unwrap().bgcolor(),
        vt100::Color::Idx(1)
    );
}
