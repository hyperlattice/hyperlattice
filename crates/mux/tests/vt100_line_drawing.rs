#[test]
fn dec_graphics_translate_line_drawing_characters() {
    let mut parser = vt100::Parser::new(2, 20, 0);
    parser.process(b"\x1b(0jklqx\x1b(Bz");
    assert_eq!(parser.screen().rows(0, 20).next().unwrap(), "┘┐┌─│z");
}

#[test]
fn g1_graphics_require_shift_out() {
    let mut parser = vt100::Parser::new(2, 20, 0);
    parser.process(b"\x1b)0q\x0eq\x0fq");
    assert_eq!(parser.screen().rows(0, 20).next().unwrap(), "q─q");
}

#[test]
fn graphics_translate_long_ascii_fast_path_runs() {
    let mut parser = vt100::Parser::new(1, 20, 0);
    let mut input = b"\x1b(0".to_vec();
    input.extend_from_slice(&[b'q'; 12]);
    parser.process(&input);
    assert_eq!(parser.screen().rows(0, 20).next().unwrap(), "────────────");
}

#[test]
fn scanline_nine_uses_the_horizontal_line_glyph() {
    let mut parser = vt100::Parser::new(1, 4, 0);
    parser.process(b"\x1b(0s");
    assert_eq!(parser.screen().rows(0, 4).next().unwrap(), "⎽");
}

#[test]
fn saving_and_restoring_the_cursor_restores_charsets() {
    let mut parser = vt100::Parser::new(1, 8, 0);
    parser.process(b"x\x1b(0\x1b7\x1b(B\x1b8q");
    assert_eq!(parser.screen().rows(0, 8).next().unwrap(), "x─");
}

#[test]
fn graphics_batch_wraps_width_one_runs() {
    let mut parser = vt100::Parser::new(2, 4, 0);
    parser.process(b"\x1b(0qqqqq");
    let mut rows = parser.screen().rows(0, 4);
    assert_eq!(rows.next().unwrap(), "────");
    assert_eq!(rows.next().unwrap(), "─");
}

#[test]
fn graphics_batch_preserves_wide_character_overwrites() {
    let mut parser = vt100::Parser::new(1, 6, 0);
    parser.process("\u{3042}".as_bytes());
    parser.process(b"\x1b[1G\x1b(0q");
    assert_eq!(parser.screen().rows(0, 6).next().unwrap(), "─ ");
}
