#[test]
fn overline_attributes_are_tracked() {
    let mut parser = vt100::Parser::new(1, 10, 0);
    parser.process(b"\x1b[53mx\x1b[55my");
    assert!(parser.screen().cell(0, 0).unwrap().overline());
    assert!(!parser.screen().cell(0, 1).unwrap().overline());
}

#[test]
fn overline_attributes_are_rendered_in_vt_captures() {
    let mut parser = vt100::Parser::new(1, 10, 0);
    parser.process(b"\x1b[53mx");
    let contents = parser.screen().contents_formatted();
    assert!(contents.windows(5).any(|window| window == b"\x1b[53m"));
}

#[test]
fn mux_vt_captures_include_overline_attributes() {
    let mut parser = vt100::Parser::new(1, 10, 0);
    parser.process(b"\x1b[53mx");
    let capture = hl_mux::render::capture_vt(parser.screen(), false, false);
    assert!(capture.windows(5).any(|window| window == b"\x1b[53m"));
}

#[test]
fn underline_color_parameters_do_not_change_overline_state() {
    let mut parser = vt100::Parser::new(1, 10, 0);
    parser.process(b"\x1b[58;5;53mx");
    assert!(!parser.screen().cell(0, 0).unwrap().overline());
}
