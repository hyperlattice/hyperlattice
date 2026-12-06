#[test]
fn insert_mode_shifts_cells_instead_of_replacing_them() {
    let mut parser = vt100::Parser::new(2, 4, 0);
    parser.process(b"abc\x1b[2G\x1b[4hX");
    assert!(parser.screen().insert_mode());
    assert_eq!(parser.screen().rows(0, 4).next().unwrap(), "aXbc");

    parser.process(b"\x1b[4lY");
    assert!(!parser.screen().insert_mode());
    assert_eq!(parser.screen().rows(0, 4).next().unwrap(), "aXYc");
}

#[test]
fn insert_mode_moves_wide_characters_together() {
    let mut parser = vt100::Parser::new(2, 5, 0);
    parser.process("ab\u{754c}".as_bytes());
    parser.process(b"\x1b[2G\x1b[4hZ");
    assert_eq!(parser.screen().rows(0, 5).next().unwrap(), "aZb\u{754c}");
}

#[test]
fn insert_mode_shifts_a_wide_character_at_the_cursor() {
    let mut parser = vt100::Parser::new(2, 5, 0);
    parser.process("a\u{754c}".as_bytes());
    parser.process(b"\x1b[2G\x1b[4hZ");
    assert_eq!(parser.screen().rows(0, 5).next().unwrap(), "aZ\u{754c}");
}

#[test]
fn insert_mode_reserves_both_cells_for_a_wide_character() {
    let mut parser = vt100::Parser::new(2, 5, 0);
    parser.process(b"abc\x1b[1G\x1b[4h");
    parser.process("\u{754c}".as_bytes());
    assert_eq!(parser.screen().rows(0, 5).next().unwrap(), "\u{754c}abc");
}

#[test]
fn insert_mode_at_a_wide_continuation_removes_the_split_glyph() {
    let mut parser = vt100::Parser::new(2, 6, 0);
    parser.process("a\u{754c}bc".as_bytes());
    parser.process(b"\x1b[3G\x1b[4hX");
    assert_eq!(parser.screen().rows(0, 6).next().unwrap(), "a X bc");
}

#[test]
fn insert_mode_batches_contiguous_ascii() {
    let mut parser = vt100::Parser::new(2, 8, 0);
    parser.process(b"abc\x1b[2G\x1b[4hXYZ");
    assert_eq!(parser.screen().rows(0, 8).next().unwrap(), "aXYZbc");
}
