#[test]
fn autowrap_mode_controls_right_margin_output() {
    let mut parser = vt100::Parser::new(2, 3, 0);
    parser.process(b"abcde");
    let rows: Vec<_> = parser.screen().rows_detailed(0, 3).collect();
    assert_eq!(rows, [("abc".to_string(), true), ("de".to_string(), false)]);

    let mut parser = vt100::Parser::new(2, 3, 0);
    parser.process(b"\x1b[?7labcde");
    assert!(!parser.screen().autowrap());
    let rows: Vec<_> = parser.screen().rows_detailed(0, 3).collect();
    assert_eq!(rows, [("abe".to_string(), false), (String::new(), false)]);
    assert_eq!(parser.screen().cursor_position(), (0, 2));

    parser.process(b"\x1b[?7hf");
    assert!(parser.screen().autowrap());
    let rows: Vec<_> = parser.screen().rows_detailed(0, 3).collect();
    assert_eq!(rows, [("abf".to_string(), false), (String::new(), false)]);
}

#[test]
fn nowrap_does_not_scroll_for_a_wide_character_that_cannot_fit() {
    let mut parser = vt100::Parser::new(2, 3, 0);
    parser.process("\x1b[?7lab\u{754c}x".as_bytes());
    let rows: Vec<_> = parser.screen().rows_detailed(0, 3).collect();
    assert_eq!(rows, [("abx".to_string(), false), (String::new(), false)]);
}

#[test]
fn nowrap_combining_marks_attach_to_the_right_margin_glyph() {
    let mut parser = vt100::Parser::new(2, 3, 0);
    parser.process("\x1b[?7labc\u{301}".as_bytes());
    assert_eq!(parser.screen().rows(0, 3).next().unwrap(), "abc\u{301}");
}

#[test]
fn nowrap_clamps_the_cursor_after_a_wide_character_fills_the_row() {
    let mut parser = vt100::Parser::new(2, 4, 0);
    parser.process("\x1b[?7lab\u{754c}".as_bytes());
    assert_eq!(parser.screen().cursor_position(), (0, 3));
    assert_eq!(parser.screen().rows(0, 4).next().unwrap(), "ab\u{754c}");
}

#[test]
fn bulk_printable_output_matches_byte_at_a_time_autowrap() {
    for (rows, cols, prefix, len) in [
        (4u16, 5u16, "", 1024usize),
        (4, 5, "ab", 1024),
        (4, 5, "abcde", 1024),
        (24, 80, "shell$ command\n", 1024),
        (3, 7, "123456789", 977),
    ] {
        let mut bulk = vt100::Parser::new(rows, cols, 0);
        let mut reference = vt100::Parser::new(rows, cols, 0);
        bulk.process(prefix.as_bytes());
        reference.process(prefix.as_bytes());
        let bytes = vec![b'x'; len];
        bulk.process(&bytes);
        for byte in &bytes {
            reference.process(&[*byte]);
        }

        assert_eq!(bulk.screen().contents(), reference.screen().contents());
        assert_eq!(
            bulk.screen().cursor_position(),
            reference.screen().cursor_position()
        );
        for row in 0..rows {
            assert_eq!(
                bulk.screen().row_wrapped(row),
                reference.screen().row_wrapped(row)
            );
        }
    }
}

#[test]
fn bulk_printable_output_matches_byte_at_a_time_across_chunk_boundaries() {
    let rows = 24;
    let cols = 80;
    let bytes = vec![b'x'; 8192];
    let mut chunked = vt100::Parser::new(rows, cols, 0);
    let mut reference = vt100::Parser::new(rows, cols, 0);
    for chunk in bytes.chunks(1024) {
        chunked.process(chunk);
    }
    for byte in &bytes {
        reference.process(&[*byte]);
    }

    assert_eq!(chunked.screen().contents(), reference.screen().contents());
    assert_eq!(
        chunked.screen().cursor_position(),
        reference.screen().cursor_position()
    );
    for row in 0..rows {
        assert_eq!(
            chunked.screen().row_wrapped(row),
            reference.screen().row_wrapped(row)
        );
    }
}

#[test]
fn bulk_printable_output_matches_byte_at_a_time_for_partial_final_rows() {
    for (rows, cols, prefix, len, chunk) in [
        (4u16, 5u16, "", 1027usize, 256usize),
        (5, 17, "abc", 1031, 300),
        (24, 80, "shell$ ", 4097, 1024),
        (3, 31, "1234567890123456789012345678901", 977, 512),
    ] {
        let mut chunked = vt100::Parser::new(rows, cols, 0);
        let mut reference = vt100::Parser::new(rows, cols, 0);
        chunked.process(prefix.as_bytes());
        reference.process(prefix.as_bytes());
        let bytes: Vec<u8> = (0..len).map(|index| b'a' + (index % 23) as u8).collect();
        for part in bytes.chunks(chunk) {
            chunked.process(part);
        }
        for byte in &bytes {
            reference.process(&[*byte]);
        }

        assert_eq!(chunked.screen().contents(), reference.screen().contents());
        assert_eq!(
            chunked.screen().cursor_position(),
            reference.screen().cursor_position()
        );
        for row in 0..rows {
            assert_eq!(
                chunked.screen().row_wrapped(row),
                reference.screen().row_wrapped(row)
            );
        }
    }
}

#[test]
fn bulk_printable_output_preserves_scrollback() {
    for (rows, cols, prefix, len, chunk, scrollback) in [
        (4u16, 5u16, "", 257usize, 64usize, 100usize),
        (5, 17, "abc", 1031, 300, 128),
        (24, 80, "shell$ ", 4097, 1024, 2000),
        (3, 31, "1234567890123456789012345678901", 977, 512, 12),
    ] {
        let mut chunked = vt100::Parser::new(rows, cols, scrollback);
        let mut reference = vt100::Parser::new(rows, cols, scrollback);
        chunked.process(prefix.as_bytes());
        reference.process(prefix.as_bytes());
        let bytes: Vec<u8> = (0..len).map(|index| b'a' + (index % 23) as u8).collect();
        for part in bytes.chunks(chunk) {
            chunked.process(part);
        }
        for byte in &bytes {
            reference.process(&[*byte]);
        }

        assert_eq!(
            chunked.screen().scrollback_rows(),
            reference.screen().scrollback_rows()
        );
        let chunked_scrollback: Vec<_> =
            chunked.screen().scrollback_rows_detailed(0, cols).collect();
        let reference_scrollback: Vec<_> = reference
            .screen()
            .scrollback_rows_detailed(0, cols)
            .collect();
        assert_eq!(chunked_scrollback, reference_scrollback);
        assert_eq!(chunked.screen().contents(), reference.screen().contents());
        assert_eq!(
            chunked.screen().cursor_position(),
            reference.screen().cursor_position()
        );
    }
}
