#[test]
fn rep_repeats_the_preceding_ascii_character() {
    let mut parser = vt100::Parser::new(2, 8, 0);
    parser.process(b"a\x1b[5b");
    assert_eq!(parser.screen().rows(0, 8).next().unwrap(), "aaaaaa");
}

#[test]
fn rep_repeats_the_preceding_unicode_character() {
    let mut parser = vt100::Parser::new(2, 8, 0);
    parser.process("é\x1b[3b".as_bytes());
    assert_eq!(parser.screen().rows(0, 8).next().unwrap(), "éééé");
}

#[test]
fn rep_defaults_to_one_repeat() {
    let mut parser = vt100::Parser::new(2, 8, 0);
    parser.process(b"x\x1b[b");
    assert_eq!(parser.screen().rows(0, 8).next().unwrap(), "xx");
}

#[test]
fn controls_clear_the_repeatable_character() {
    let mut parser = vt100::Parser::new(2, 8, 0);
    parser.process(b"x\r\x1b[3by");
    assert_eq!(parser.screen().rows(0, 8).next().unwrap(), "y");
}

#[test]
fn rep_tracks_long_ascii_fast_path_runs() {
    let mut parser = vt100::Parser::new(1, 320, 0);
    let mut input = vec![b'a'; 300];
    input.extend_from_slice(b"\x1b[2b");
    parser.process(&input);
    assert_eq!(
        parser.screen().rows(0, 320).next().unwrap(),
        "a".repeat(302)
    );
}

#[test]
fn rep_ignores_zero_width_screens() {
    let mut parser = vt100::Parser::new(1, 4, 0);
    parser.process(b"a");
    parser.screen_mut().set_size(1, 0);
    parser.process(b"\x1b[2b");
}
