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

#[test]
fn restoring_active_alternate_screen_does_not_erase_it() {
    let mut parser = vt100::Parser::new(2, 10, 0);
    parser.process(b"\x1b[?1049hX\x1b[?1049sY\x1b[?1049r");
    assert_eq!(parser.screen().cell(0, 0).unwrap().contents(), "X");
    assert_eq!(parser.screen().cell(0, 1).unwrap().contents(), "Y");
}

#[test]
fn restoring_inactive_alternate_screen_does_not_restore_cursor() {
    let mut parser = vt100::Parser::new(4, 10, 0);
    parser.process(b"\x1b[2;5H\x1b[?1049s\x1b[3;7H\x1b[?1049r");
    assert_eq!(parser.screen().cursor_position(), (2, 6));
}

#[test]
fn mouse_mode_saves_restore_the_complete_tracking_mode() {
    let mut parser = vt100::Parser::new(2, 10, 0);
    parser.process(b"\x1b[?1002h\x1b[?1000s\x1b[?1003h\x1b[?1000r");
    assert_eq!(
        parser.screen().mouse_protocol_mode(),
        vt100::MouseProtocolMode::ButtonMotion
    );
}

#[test]
fn mouse_encoding_saves_restore_the_complete_encoding() {
    let mut parser = vt100::Parser::new(2, 10, 0);
    parser.process(b"\x1b[?1006h\x1b[?1005s\x1b[?1005l\x1b[?1005r");
    assert_eq!(
        parser.screen().mouse_protocol_encoding(),
        vt100::MouseProtocolEncoding::Sgr
    );
}
