// Regression coverage for the compressed row representations in the vendored vt100 dependency.
use vt100::Color;

fn cell(parser: &vt100::Parser, row: u16, col: u16) -> vt100::Cell {
    parser.screen().cell(row, col).unwrap().clone()
}

#[test]
fn recycled_plain_rows_do_not_leak_stale_cells() {
    let mut parser = vt100::Parser::new(2, 8, 1);
    parser.process(b"xxxxxxxx\r\nyyy\r\nzzz\r\nabc");

    for (col, expected) in (*b"abc").into_iter().enumerate() {
        assert_eq!(
            cell(&parser, 1, col as u16).contents(),
            (expected as char).to_string()
        );
    }
    for col in 3..8 {
        assert!(
            !cell(&parser, 1, col).has_contents(),
            "column {col} should be empty"
        );
    }

    let scrollback = parser
        .screen()
        .scrollback_row_cells(0)
        .unwrap()
        .collect::<Vec<_>>();
    assert_eq!(scrollback[0].contents(), "y");
    assert_eq!(scrollback[2].contents(), "y");
    for cell in &scrollback[3..] {
        assert!(!cell.has_contents());
    }
}

#[test]
fn styled_partial_rows_keep_default_empty_tail() {
    let mut parser = vt100::Parser::new(4, 12, 20);
    parser.process(b"\x1b[32mab");

    assert_eq!(cell(&parser, 0, 0).contents(), "a");
    assert_eq!(cell(&parser, 0, 0).fgcolor(), Color::Idx(2));
    assert_eq!(cell(&parser, 0, 1).contents(), "b");
    assert_eq!(cell(&parser, 0, 1).fgcolor(), Color::Idx(2));
    for col in 2..12 {
        let cell = cell(&parser, 0, col);
        assert!(!cell.has_contents(), "column {col} should be empty");
        assert_eq!(cell.fgcolor(), Color::Default, "column {col}");
    }
}

#[test]
fn spanned_plain_inline_rows_trim_default_empty_tail() {
    let mut parser = vt100::Parser::new(4, 12, 20);
    parser.process(b"\x1b[32mab\x1b[m");

    let mut data = Vec::new();
    let ranges = parser
        .screen()
        .write_inline_rows(12, 1, b"\x1b[m", &mut data);
    let row = &data[ranges[0].clone()];
    assert!(
        !row.contains(&b' '),
        "inline row included default trailing blanks: {row:?}"
    );
}

#[test]
fn same_style_jump_write_does_not_fill_the_gap() {
    let mut parser = vt100::Parser::new(4, 12, 20);
    parser.process(b"\x1b[32mab\x1b[1;6Hcd");

    assert_eq!(cell(&parser, 0, 0).contents(), "a");
    assert_eq!(cell(&parser, 0, 1).contents(), "b");
    for col in 2..5 {
        let cell = cell(&parser, 0, col);
        assert!(!cell.has_contents(), "column {col} should remain empty");
        assert_eq!(cell.fgcolor(), Color::Default, "column {col}");
    }
    assert_eq!(cell(&parser, 0, 5).contents(), "c");
    assert_eq!(cell(&parser, 0, 5).fgcolor(), Color::Idx(2));
    assert_eq!(cell(&parser, 0, 6).contents(), "d");
    assert_eq!(cell(&parser, 0, 6).fgcolor(), Color::Idx(2));
}

#[test]
fn clearing_styled_rows_does_not_resurrect_stale_bytes() {
    let mut parser = vt100::Parser::new(4, 12, 20);
    parser.process(b"\x1b[32mabcdefgh");
    parser.process(b"\x1b[2K\x1b[1;1H\x1b[32mab");
    parser.process(b"\x1b[mcd");

    assert_eq!(cell(&parser, 0, 0).contents(), "a");
    assert_eq!(cell(&parser, 0, 1).contents(), "b");
    assert_eq!(cell(&parser, 0, 2).contents(), "c");
    assert_eq!(cell(&parser, 0, 3).contents(), "d");
    for col in 4..8 {
        let cell = cell(&parser, 0, col);
        assert!(
            !cell.has_contents(),
            "column {col} resurrected stale output"
        );
    }
}

#[test]
fn styled_rows_survive_scrolling_and_scrollback_queries() {
    let mut parser = vt100::Parser::new(3, 8, 20);
    parser.process(b"\x1b[32mone\r\ntwo\r\nthree\r\nfour");

    assert_eq!(parser.screen().scrollback_rows(), 1);
    let first = parser
        .screen()
        .scrollback_row_cells(0)
        .unwrap()
        .collect::<Vec<_>>();
    assert_eq!(first[0].contents(), "o");
    assert_eq!(first[0].fgcolor(), Color::Idx(2));
    assert_eq!(first[1].contents(), "n");
    assert_eq!(first[2].contents(), "e");
    for cell in &first[3..] {
        assert!(!cell.has_contents());
        assert_eq!(cell.fgcolor(), Color::Default);
    }
}

#[test]
fn plain_rows_preserve_cursor_gaps_in_text_contents() {
    let mut parser = vt100::Parser::new(1, 12, 20);
    parser.process(b"ab\x1b[1;8Hcd");

    assert_eq!(parser.screen().contents(), "ab     cd");
}

#[test]
fn scrolled_visible_rows_follow_compressed_scrollback_boundaries() {
    let mut parser = vt100::Parser::new(3, 8, 20);
    parser.process(b"one\r\ntwo\r\nthree\r\nfour\r\nfive");
    parser.screen_mut().set_scrollback(2);

    let rows = parser.screen().rows(0, 8).collect::<Vec<_>>();
    assert_eq!(rows.len(), 3);
    assert!(rows[0].starts_with("one"), "{rows:?}");
    assert!(rows[1].starts_with("two"));
    assert!(rows[2].starts_with("three"));
}

#[test]
fn compressed_rows_resize_without_inventing_styled_cells() {
    let mut parser = vt100::Parser::new(3, 8, 20);
    parser.process(b"\x1b[31mabc");
    parser.screen_mut().set_size(3, 12);

    assert_eq!(cell(&parser, 0, 0).contents(), "a");
    assert_eq!(cell(&parser, 0, 0).fgcolor(), Color::Idx(1));
    for col in 3..12 {
        let cell = cell(&parser, 0, col);
        assert!(!cell.has_contents(), "column {col} should be empty");
        assert_eq!(cell.fgcolor(), Color::Default, "column {col}");
    }

    parser.process(b"\x1b[1;5H\x1b[31md");
    assert_eq!(cell(&parser, 0, 4).contents(), "d");
    assert_eq!(cell(&parser, 0, 4).fgcolor(), Color::Idx(1));
}

#[test]
fn sparse_styled_prefix_resets_to_default_text() {
    let mut parser = vt100::Parser::new(4, 16, 20);
    parser.process(b"\x1b[32mok\x1b[0m plain tail");

    assert_eq!(cell(&parser, 0, 0).contents(), "o");
    assert_eq!(cell(&parser, 0, 0).fgcolor(), Color::Idx(2));
    assert_eq!(cell(&parser, 0, 1).contents(), "k");
    assert_eq!(cell(&parser, 0, 1).fgcolor(), Color::Idx(2));
    assert_eq!(cell(&parser, 0, 2).contents(), " ");
    assert_eq!(cell(&parser, 0, 2).fgcolor(), Color::Default);
    assert_eq!(cell(&parser, 0, 3).contents(), "p");
    assert_eq!(cell(&parser, 0, 3).fgcolor(), Color::Default);
}

#[test]
fn sparse_midrow_styled_text_survives_scrolling() {
    let mut parser = vt100::Parser::new(3, 16, 20);
    parser.process(b"pre \x1b[32mmid\x1b[0m post\r\nnext\r\nthird\r\nfourth");

    assert!(parser.screen().scrollback_rows() >= 1);
    let first = parser
        .screen()
        .scrollback_row_cells(0)
        .unwrap()
        .collect::<Vec<_>>();
    assert_eq!(first[0].contents(), "p");
    assert_eq!(first[0].fgcolor(), Color::Default);
    assert_eq!(first[4].contents(), "m");
    assert_eq!(first[4].fgcolor(), Color::Idx(2));
    assert_eq!(first[6].contents(), "d");
    assert_eq!(first[6].fgcolor(), Color::Idx(2));
    assert_eq!(first[7].contents(), " ");
    assert_eq!(first[7].fgcolor(), Color::Default);
    assert_eq!(first[8].contents(), "p");
    assert_eq!(first[8].fgcolor(), Color::Default);
}

#[test]
fn disjoint_same_style_writes_keep_default_gap() {
    let mut parser = vt100::Parser::new(4, 16, 20);
    parser.process(b"\x1b[32mab\x1b[1;8Hcd\x1b[0mef");

    assert_eq!(cell(&parser, 0, 0).fgcolor(), Color::Idx(2));
    assert_eq!(cell(&parser, 0, 1).fgcolor(), Color::Idx(2));
    for col in 2..7 {
        assert_eq!(
            cell(&parser, 0, col).fgcolor(),
            Color::Default,
            "column {col}"
        );
    }
    assert_eq!(cell(&parser, 0, 7).contents(), "c");
    assert_eq!(cell(&parser, 0, 7).fgcolor(), Color::Idx(2));
    assert_eq!(cell(&parser, 0, 8).contents(), "d");
    assert_eq!(cell(&parser, 0, 8).fgcolor(), Color::Idx(2));
    assert_eq!(cell(&parser, 0, 9).contents(), "e");
    assert_eq!(cell(&parser, 0, 9).fgcolor(), Color::Default);
}

#[test]
fn alternate_screen_and_edit_controls_retain_contents() {
    let mut parser = vt100::Parser::new(5, 12, 20);
    parser.process(b"\x1b[32mmain\x1b[?1049halt\x1b[2K\x1b[1;1Hxy\x1b[?1049l");

    assert_eq!(cell(&parser, 0, 0).contents(), "m");
    assert_eq!(cell(&parser, 0, 0).fgcolor(), Color::Idx(2));
    assert_eq!(cell(&parser, 0, 3).contents(), "n");
    assert!(!cell(&parser, 0, 4).has_contents());
}

#[test]
fn erasing_compressed_rows_preserves_observable_cells() {
    let mut parser = vt100::Parser::new(2, 8, 20);
    parser.process(b"abcdefgh\x1b[1;3H\x1b[2X");
    assert_eq!(cell(&parser, 0, 0).contents(), "a");
    assert_eq!(cell(&parser, 0, 1).contents(), "b");
    assert!(!cell(&parser, 0, 2).has_contents());
    assert!(!cell(&parser, 0, 3).has_contents());
    assert_eq!(cell(&parser, 0, 4).contents(), "e");
    assert_eq!(cell(&parser, 0, 7).contents(), "h");

    let mut parser = vt100::Parser::new(2, 8, 20);
    parser.process(b"\x1b[31mabcdefgh\x1b[1;1H\x1b[3X");
    for col in 0..3 {
        let erased = cell(&parser, 0, col);
        assert!(!erased.has_contents(), "column {col} should be erased");
        assert_eq!(erased.fgcolor(), Color::Idx(1), "column {col}");
    }
    assert_eq!(cell(&parser, 0, 3).contents(), "d");
    assert_eq!(cell(&parser, 0, 3).fgcolor(), Color::Idx(1));
}

#[test]
fn erasing_a_styled_tail_preserves_unerased_default_gaps() {
    let mut parser = vt100::Parser::new(2, 8, 20);
    parser.process(b"\x1b[31mab\x1b[1;6H\x1b[K");

    assert_eq!(cell(&parser, 0, 0).contents(), "a");
    assert_eq!(cell(&parser, 0, 1).contents(), "b");
    for col in 2..5 {
        let gap = cell(&parser, 0, col);
        assert!(
            !gap.has_contents(),
            "column {col} should remain a default gap"
        );
        assert_eq!(gap.fgcolor(), Color::Default, "column {col}");
    }
    for col in 5..8 {
        let erased = cell(&parser, 0, col);
        assert!(!erased.has_contents(), "column {col} should be erased");
        assert_eq!(erased.fgcolor(), Color::Idx(1), "column {col}");
    }

    parser.process(b"\x1b[1;1H\x1b[K");
    for col in 0..8 {
        let erased = cell(&parser, 0, col);
        assert!(!erased.has_contents(), "column {col} should be erased");
        assert_eq!(erased.fgcolor(), Color::Idx(1), "column {col}");
    }
}

#[test]
fn inserting_and_deleting_compressed_plain_rows_preserves_observable_cells() {
    let mut parser = vt100::Parser::new(2, 8, 20);
    parser.process(b"abcdefgh\x1b[1;3H\x1b[2@");
    let expected = [
        Some("a"),
        Some("b"),
        None,
        None,
        Some("c"),
        Some("d"),
        Some("e"),
        Some("f"),
    ];
    for (col, expected) in expected.into_iter().enumerate() {
        let actual = cell(&parser, 0, col as u16);
        if let Some(expected) = expected {
            assert_eq!(actual.contents(), expected, "column {col}");
        } else {
            assert!(!actual.has_contents(), "column {col} should be empty");
        }
    }

    parser.process(b"\x1b[1;3H\x1b[2P");
    let expected = [
        Some("a"),
        Some("b"),
        Some("c"),
        Some("d"),
        Some("e"),
        Some("f"),
    ];
    for (col, expected) in expected.into_iter().enumerate() {
        assert_eq!(
            cell(&parser, 0, col as u16).contents(),
            expected.unwrap(),
            "column {col}"
        );
    }
    assert!(!cell(&parser, 0, 6).has_contents());
    assert!(!cell(&parser, 0, 7).has_contents());
}

#[test]
fn recycled_dirty_plain_row_converted_to_spanned_plain_does_not_leak_stale_tail() {
    let mut parser = vt100::Parser::new(2, 40, 2);
    // Fill scrollback and force row recycling of a long plain row.
    parser.process(b"GET /api/v1/sessions/sess-0 HTTP/1.1 200\r\n");
    parser.process(b"second-long-plain-row-with-trailing-data\r\n");
    parser.process(b"third-long-plain-row-with-trailing-bytes\r\n");
    parser.process(b"fourth-long-plain-row-triggering-evict!!\r\n");
    // Now write a short plain prefix followed by a styled span onto the recycled row,
    // then push it into scrollback.
    parser.process(b"test case ... \x1b[32mok\x1b[0m (4ms)\r\nnext\r\n");

    let screen = parser.screen();
    let last_row = screen
        .scrollback_rows_detailed_rev(0, 40)
        .next()
        .expect("expected scrollback row");
    assert_eq!(last_row.0, "test case ... ok (4ms)");
}

#[test]
fn compressed_scrollback_blocks_preserve_order_wrapping_unicode_styles_and_resize() {
    let mut parser = vt100::Parser::new(10, 40, 300);
    for i in 0..420usize {
        match i % 6 {
            0 => parser.process(
                format!("\x1b[32mPASS\x1b[0m case_{i:04} wrapped_payload_0123456789abcdef_end\r\n")
                    .as_bytes(),
            ),
            1 => parser.process(format!("unicode {i}: ✓ 日本語 🚀\r\n").as_bytes()),
            2 => parser.process(b"same-line-for-rle\r\nsame-line-for-rle\r\n"),
            3 => parser.process(format!("\x1b[33mwarn {i}\x1b[0m: plain tail\r\n").as_bytes()),
            4 => parser.process(b"----------------------------------------\r\n"),
            _ => parser.process(format!("plain row {i}\r\n").as_bytes()),
        }
    }

    let screen = parser.screen();
    assert_eq!(screen.scrollback_rows(), 300);
    let forward: Vec<_> = screen.scrollback_rows_detailed(0, 40).collect();
    let reverse: Vec<_> = screen.scrollback_rows_detailed_rev(0, 40).collect();
    assert_eq!(forward.len(), 300);
    assert_eq!(reverse.len(), 300);
    for (idx, (f, r)) in forward.iter().zip(reverse.iter().rev()).enumerate() {
        assert_eq!(f, r, "mismatch at scrollback index {idx}");
    }
    assert!(forward.iter().any(|(_, wrapped)| *wrapped));
    assert!(forward.iter().any(|(text, _)| text.contains("日本語")));
    assert!(forward.iter().any(|(text, _)| text.contains("PASS")));

    // Scroll into archived blocks and confirm visible rows match scrollback rows.
    for offset in [1, 64, 150, 290, 300] {
        parser.screen_mut().set_scrollback(offset);
        let screen = parser.screen();
        let top_idx = screen.scrollback_rows() - offset;
        let expected_text = &forward[top_idx].0;
        let visible_text: String = screen
            .row_cells(0)
            .unwrap()
            .filter(|c| !c.is_wide_continuation())
            .map(|c| if c.has_contents() { c.contents() } else { " " })
            .collect::<String>()
            .trim_end()
            .to_string();
        assert_eq!(&visible_text, expected_text, "offset={offset}");
    }

    // Resize while scrolled and return to live view.
    parser.screen_mut().set_size(6, 40);
    assert!(parser.screen().scrollback_rows() <= 300);
    parser.screen_mut().set_scrollback(0);
    assert_eq!(parser.screen().scrollback(), 0);

    // Shrink scrollback capacity and verify newest rows are kept.
    let before_shrink: Vec<_> = parser.screen().scrollback_rows_detailed(0, 40).collect();
    parser.screen_mut().set_scrollback_len(80);
    let after_shrink: Vec<_> = parser.screen().scrollback_rows_detailed(0, 40).collect();
    assert_eq!(after_shrink.len(), 80);
    assert_eq!(
        after_shrink.as_slice(),
        &before_shrink[before_shrink.len() - 80..]
    );
}

#[test]
fn untrimmed_full_vt_capture_decodes_archived_blocks_once() {
    let mut parser = vt100::Parser::new(8, 80, 400);
    for i in 0..320usize {
        let line = format!(
            "line-{i:04} \x1b[32mok\x1b[0m payload-{}",
            "abcdef0123456789".repeat((i % 3) + 1)
        );
        parser.process(line.as_bytes());
        parser.process(b"\r\n");
    }

    let archived_blocks = parser.screen().scrollback_archived_blocks();
    assert!(
        archived_blocks >= 4,
        "expected multiple archived blocks, got {archived_blocks}"
    );

    let before = vt100::scrollback_block_decode_count();
    let captured = hl_mux::render::capture_vt_limited(parser.screen(), false, false, None);
    let decodes = vt100::scrollback_block_decode_count() - before;
    assert_eq!(
        decodes, archived_blocks as u64,
        "full untrimmed VT capture should decode each archived block once"
    );

    let mut replay = vt100::Parser::new(8, 80, 400);
    replay.process(&captured);
    assert_eq!(
        replay
            .screen()
            .scrollback_rows_detailed(0, 80)
            .collect::<Vec<_>>(),
        parser
            .screen()
            .scrollback_rows_detailed(0, 80)
            .collect::<Vec<_>>()
    );
    assert_eq!(replay.screen().contents(), parser.screen().contents());
}
