#[test]
fn decera_erases_only_the_requested_rectangle() {
    let mut parser = vt100::Parser::new(3, 5, 0);
    parser.process(b"aaaaabbbbbccccc");
    parser.process(b"\x1b[1;2;2;3$z");
    assert_eq!(parser.screen().cell(0, 0).unwrap().contents(), "a");
    assert!(!parser.screen().cell(0, 1).unwrap().has_contents());
    assert!(!parser.screen().cell(1, 2).unwrap().has_contents());
    assert_eq!(parser.screen().cell(1, 3).unwrap().contents(), "b");
    assert_eq!(parser.screen().cell(2, 1).unwrap().contents(), "c");
}

#[test]
fn decfra_fills_the_requested_rectangle() {
    let mut parser = vt100::Parser::new(3, 5, 0);
    parser.process(b"\x1b[88;2;2;3;4$x");
    assert_eq!(parser.screen().cell(1, 1).unwrap().contents(), "X");
    assert_eq!(parser.screen().cell(2, 3).unwrap().contents(), "X");
    assert!(!parser.screen().cell(0, 1).unwrap().has_contents());
    assert!(!parser.screen().cell(1, 4).unwrap().has_contents());
}

#[test]
fn rectangle_rows_respect_origin_mode() {
    let mut parser = vt100::Parser::new(4, 5, 0);
    parser.process(b"\x1b[2;4r\x1b[?6h\x1b[66;1;1;1;1$x");
    assert_eq!(parser.screen().cell(1, 0).unwrap().contents(), "B");
    assert!(!parser.screen().cell(0, 0).unwrap().has_contents());
}

#[test]
fn decfra_writes_spaces_and_wide_characters() {
    let mut parser = vt100::Parser::new(2, 5, 0);
    parser.process(b"\x1b[32;1;1;1;1$x");
    assert_eq!(parser.screen().cell(0, 0).unwrap().contents(), " ");
    parser.process(b"\x1b[30002;2;1;2;2$x");
    assert_eq!(parser.screen().cell(1, 0).unwrap().contents(), "甲");
    assert!(parser.screen().cell(1, 0).unwrap().is_wide());
    assert!(parser.screen().cell(1, 1).unwrap().is_wide_continuation());
}

#[test]
fn wide_rectangle_fill_is_clipped_at_the_right_edge() {
    let mut parser = vt100::Parser::new(1, 3, 0);
    parser.process(b"\x1b[30002;1;3;1;3$x");
    assert!(!parser.screen().cell(0, 2).unwrap().has_contents());
    assert!(!parser.screen().cell(0, 2).unwrap().is_wide());
}
