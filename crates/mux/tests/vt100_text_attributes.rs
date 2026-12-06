#[test]
fn blink_conceal_and_strikethrough_roundtrip_through_formatted_rows() {
    let mut parser = vt100::Parser::new(4, 20, 0);
    parser.process(b"\x1b[5;8;9msecret");
    let cell = parser.screen().cell(0, 0).unwrap();
    assert!(cell.blink());
    assert!(cell.conceal());
    assert!(cell.strikethrough());

    let row = parser.screen().rows_formatted(0, 20).next().unwrap();
    let row = String::from_utf8_lossy(&row);
    assert!(row.contains("\x1b[5;8;9m"), "{row:?}");

    parser.process(b"\x1b[25;28;29mplain");
    let cell = parser.screen().cell(0, 6).unwrap();
    assert!(!cell.blink());
    assert!(!cell.conceal());
    assert!(!cell.strikethrough());
}
