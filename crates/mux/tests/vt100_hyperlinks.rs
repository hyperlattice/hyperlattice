#[test]
fn osc8_hyperlinks_are_attached_to_cells() {
    let mut parser = vt100::Parser::new(1, 20, 0);
    parser.process(b"\x1b]8;;https://example.com\x1b\\x\x1b]8;;\x1b\\y");
    assert_eq!(
        parser.screen().cell(0, 0).unwrap().hyperlink(),
        Some("https://example.com")
    );
    assert_eq!(parser.screen().cell(0, 1).unwrap().hyperlink(), None);
}

#[test]
fn hyperlinks_are_rendered_in_vt_output() {
    let mut parser = vt100::Parser::new(1, 20, 0);
    parser.process(b"\x1b]8;;https://example.com\x1b\\x");
    let contents = parser.screen().contents_formatted();
    assert!(
        contents
            .windows(b"\x1b]8;;https://example.com\x1b\\".len())
            .any(|window| window == b"\x1b]8;;https://example.com\x1b\\")
    );
}

#[test]
fn hyperlinks_are_rendered_as_html_anchors() {
    let mut parser = vt100::Parser::new(1, 20, 0);
    parser.process(b"\x1b]8;;https://example.com\x1b\\x");
    let html = hl_mux::render::capture_html(parser.screen(), false, false);
    assert!(html.contains("<a href=\"https://example.com\""));
}

#[test]
fn html_captures_do_not_link_script_schemes() {
    let mut parser = vt100::Parser::new(1, 20, 0);
    parser.process(b"\x1b]8;;javascript:alert(1)\x1b\\x");
    let html = hl_mux::render::capture_html(parser.screen(), false, false);
    assert!(!html.contains("<a href=\"javascript:"));
}

#[test]
fn mux_vt_captures_include_hyperlinks() {
    let mut parser = vt100::Parser::new(1, 20, 0);
    parser.process(b"\x1b]8;;https://example.com\x1b\\x");
    let capture = hl_mux::render::capture_vt(parser.screen(), false, false);
    assert!(
        capture
            .windows(b"\x1b]8;;https://example.com\x1b\\".len())
            .any(|window| window == b"\x1b]8;;https://example.com\x1b\\")
    );
}

#[test]
fn mux_pane_rows_close_hyperlinks() {
    let mut parser = vt100::Parser::new(1, 20, 0);
    parser.process(b"\x1b]8;;https://example.com\x1b\\x");
    let rows = hl_mux::render::pane_rows(parser.screen(), 20, 1);
    assert!(rows[0].ends_with(b"\x1b[m\x1b]8;;\x1b\\"));
}

#[test]
fn hyperlink_interning_accepts_more_than_four_thousand_targets() {
    let mut parser = vt100::Parser::new(1, 20, 0);
    for index in 0..4100 {
        parser.process(format!("\x1b]8;;https://example.com/{index}\x1b\\").as_bytes());
    }
    parser.process(b"\x1b]8;;https://example.com/final\x1b\\x");
    assert_eq!(
        parser.screen().cell(0, 0).unwrap().hyperlink(),
        Some("https://example.com/final")
    );
}

#[test]
fn unsupported_hyperlink_targets_do_not_reuse_previous_destinations() {
    let mut parser = vt100::Parser::new(1, 20, 0);
    parser.process(b"\x1b]8;;https://example.com\x1b\\");
    parser.process(format!("\x1b]8;;https://example.com/{}\x1b\\", "x".repeat(600)).as_bytes());
    parser.process(b"x");
    assert_eq!(parser.screen().cell(0, 0).unwrap().hyperlink(), None);
}

#[test]
fn sgr_reset_does_not_clear_hyperlink_state() {
    let mut parser = vt100::Parser::new(1, 20, 0);
    parser.process(b"\x1b]8;;https://example.com\x1b\\\x1b[0mx");
    assert_eq!(
        parser.screen().cell(0, 0).unwrap().hyperlink(),
        Some("https://example.com")
    );
}

#[test]
fn blocked_hyperlinks_close_html_spans() {
    let mut parser = vt100::Parser::new(1, 20, 0);
    parser.process(b"\x1b[31m\x1b]8;;javascript:alert(1)\x1b\\x");
    let html = hl_mux::render::capture_html(parser.screen(), false, false);
    assert!(html.contains("</span>"));
    assert!(!html.contains("</a>"));
}
