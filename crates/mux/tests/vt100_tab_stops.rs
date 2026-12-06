#[test]
fn hts_sets_a_custom_tab_stop() {
    let mut parser = vt100::Parser::new(2, 30, 0);
    parser.process(b"\x1b[4G\x1bH\x1b[1G");
    parser.process(b"\t");
    assert_eq!(parser.screen().cursor_position(), (0, 3));
}

#[test]
fn tbc_clears_current_or_all_tab_stops() {
    let mut parser = vt100::Parser::new(2, 30, 0);
    parser.process(b"\x1b[9G\x1b[0g\x1b[1G\t");
    assert_eq!(parser.screen().cursor_position(), (0, 16));

    parser.process(b"\x1b[3g\x1b[1G\t");
    assert_eq!(parser.screen().cursor_position(), (0, 29));
}

#[test]
fn backtab_uses_custom_tab_stops() {
    let mut parser = vt100::Parser::new(2, 30, 0);
    parser.process(b"\x1b[3g\x1b[4G\x1bH\x1b[20G\x1b[1Z");
    assert_eq!(parser.screen().cursor_position(), (0, 3));
}

#[test]
fn tab_stops_are_shared_with_the_alternate_screen() {
    let mut parser = vt100::Parser::new(1, 20, 0);
    parser.process(b"\x1b[4G\x1bH");
    parser.process(b"\x1b[?47h\x1b[1G");
    parser.process(b"\t");
    assert_eq!(parser.screen().cursor_position(), (0, 3));
}

#[test]
fn hidden_custom_tab_stops_survive_narrowing_and_widening() {
    let mut parser = vt100::Parser::new(1, 20, 0);
    parser.process(b"\x1b[4G\x1bH");
    parser.screen_mut().set_size(1, 2);
    parser.screen_mut().set_size(1, 20);
    parser.process(b"\x1b[1G");
    parser.process(b"\t");
    assert_eq!(parser.screen().cursor_position(), (0, 3));
}
