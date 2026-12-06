#[test]
fn sgr_attributes_can_be_pushed_and_popped() {
    let mut parser = vt100::Parser::new(1, 20, 0);
    parser.process(b"\x1b[1;31m\x1b[#{\x1b[3;32m\x1b[#}x");
    let cell = parser.screen().cell(0, 0).unwrap();
    assert!(cell.bold());
    assert!(!cell.italic());
    assert_eq!(cell.fgcolor(), vt100::Color::Idx(1));
}

#[test]
fn sgr_attribute_pops_restore_only_selected_attributes() {
    let mut parser = vt100::Parser::new(1, 20, 0);
    parser.process(b"\x1b[1m\x1b[30#{\x1b[0m\x1b[4;31m\x1b[#}x");
    let cell = parser.screen().cell(0, 0).unwrap();
    assert!(!cell.bold());
    assert!(cell.underline());
    assert_eq!(cell.fgcolor(), vt100::Color::Default);
}

#[test]
fn sgr_attribute_aliases_are_supported() {
    let mut parser = vt100::Parser::new(1, 20, 0);
    parser.process(b"\x1b[4m\x1b[#p\x1b[24m\x1b[#qx");
    assert!(parser.screen().cell(0, 0).unwrap().underline());
}

#[test]
fn sgr_attribute_stack_entries_beyond_ten_are_discarded() {
    let mut parser = vt100::Parser::new(1, 20, 0);
    parser.process(b"\x1b[1m");
    for _ in 0..11 {
        parser.process(b"\x1b[#p");
    }
    parser.process(b"\x1b[0m\x1b[#q\x1b[#qx");
    assert!(parser.screen().cell(0, 0).unwrap().bold());
}

#[test]
fn selective_bold_pops_preserve_unselected_faint_state() {
    let mut parser = vt100::Parser::new(1, 20, 0);
    parser.process(b"\x1b[1#{\x1b[2m\x1b[#}x");
    let cell = parser.screen().cell(0, 0).unwrap();
    assert!(!cell.bold());
    assert!(cell.dim());
}
