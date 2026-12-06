#[test]
fn private_modes_can_be_saved_and_restored() {
    let mut parser = vt100::Parser::new(2, 10, 0);
    parser.process(b"\x1b[?1h\x1b[?2004h\x1b[?1;2004s");
    parser.process(b"\x1b[?1l\x1b[?2004l\x1b[?1;2004r");
    assert!(parser.screen().application_cursor());
    assert!(parser.screen().bracketed_paste());
}

#[test]
fn private_mode_restore_is_selective() {
    let mut parser = vt100::Parser::new(2, 10, 0);
    parser.process(b"\x1b[?2004h\x1b[?2004s");
    parser.process(b"\x1b[?1h\x1b[?2004l\x1b[?1;2004r");
    assert!(parser.screen().application_cursor());
    assert!(parser.screen().bracketed_paste());
}

#[test]
fn private_modes_restore_disabled_state() {
    let mut parser = vt100::Parser::new(2, 10, 0);
    parser.process(b"\x1b[?1s\x1b[?1h\x1b[?1r");
    assert!(!parser.screen().application_cursor());
}
