use super::*;

/// GNU reaches a `vertical-motion` goal column at `first_x + to_x`
/// (`src/indent.c:2540`), `first_x` being `it.first_visible_x` (`:2321`), i.e.
/// the hscroll.  The scanner in `indent.rs` counts columns from the LINE start,
/// so the window-relative goal has to be moved into that space.
///
/// The table is GNU Emacs 31.0.90's own, 80x24 pty, `truncate-lines' t, a line
/// starting at 202 (`scripts/l216-hscroll-origin-probe.el`, PARTA): at hscroll
/// 5 the goals 0 / 10 / 40 / 79 answer 207 / 217 / 247 / 286, every one
/// `202 + hscroll + goal`.
#[test]
fn a_goal_column_is_window_relative_and_the_walk_is_line_relative() {
    let unscrolled = ScreenLineExtent {
        first_visible_col: 0,
        last_visible_col: 79,
    };
    let scrolled = ScreenLineExtent {
        first_visible_col: 5,
        last_visible_col: 84,
    };
    // A terminal cell is one pixel, so the measured GNU column table is the
    // same table in pixels.
    let cell = FrameColumnWidth::new(1);
    let goal = |col: f64| cell.goal_x(col).expect("in range");
    for col in [0.0, 10.0, 40.0, 79.0] {
        assert_eq!(
            unscrolled.goal_px_in_line_space(goal(col), cell).px(),
            col as i64
        );
        assert_eq!(
            scrolled.goal_px_in_line_space(goal(col), cell).px(),
            col as i64 + 5
        );
    }
    // GNU clamps a negative COLS to the row start, not to a negative column.
    assert_eq!(scrolled.goal_px_in_line_space(goal(-3.0), cell).px(), 5);
    // The edge is the OTHER term and is not the goal's business: a goal past
    // it stays past it, and the walk clamps.
    assert_eq!(scrolled.goal_px_in_line_space(goal(200.0), cell).px(), 205);
    // On a GUI frame the hscroll origin is `first_visible_x` in PIXELS
    // (src/xdisp.c:3500-3501), never a column count folded back into the goal.
    let gui_cell = FrameColumnWidth::new(24);
    // Column 10 on a 24-pixel grid is a 240-pixel goal.
    let gui_goal = gui_cell.goal_x(10.0).expect("in range");
    assert_eq!(
        scrolled.goal_px_in_line_space(gui_goal, gui_cell).px(),
        5 * 24 + 240
    );
}

/// `window_column_x` (src/indent.c:2176-2186) keeps the column fraction until
/// its single `+ 0.5` rounding, and only the rounded pixel value reaches the
/// walk. The table is GNU 31.1 at frame-char-width 24: a row ending at
/// `200 + 24 = 224` pixels answers the row end for goals 9.3333, 9.5 and 9.9,
/// and stays one glyph left for 9.0 and 9.1.
#[test]
fn goal_x_is_pixels_with_one_rounding_not_a_truncated_column() {
    let w = FrameColumnWidth::new(24);
    let px = |col: f64| w.goal_x(col).expect("in range").px();
    assert_eq!(px(9.0), 216);
    assert_eq!(px(9.1), 218); // 9.1*24+0.5 = 218.9 -> 218
    assert_eq!(px(9.3333), 224); // 224.4992 -> 224
    assert_eq!(px(9.5), 228);
    assert_eq!(px(9.9), 238); // 238.1 -> 238
    // A TTY cell is 1 px: 9.9 rounds to 10, not 9.
    let tty = FrameColumnWidth::new(1);
    assert_eq!(tty.goal_x(9.9).unwrap().px(), 10);
    assert_eq!(tty.goal_x(9.5).unwrap().px(), 10);
    assert_eq!(tty.goal_x(9.4).unwrap().px(), 9);
    // Outside the C int range GNU signals args-out-of-range.
    assert_eq!(w.goal_x(f64::NAN), None);
    assert_eq!(w.goal_x(1e12), None);
}

/// GNU's WORD_WRAP goal backtrack lives in `move_it_in_display_line`
/// (`src/xdisp.c:10859-10888`), the CALLER of the walk, and applies only to a
/// row the walk left by continuation.  Measured, GNU Emacs 31.0.90, 80x24 pty,
/// one 300-character line of `x' with no wrap opportunity in it
/// (`tmp/l216/wrapgoal-gnu-cold.txt`): goal 80 answers 80 with `word-wrap' nil
/// and 79 with it t, while goal 79 answers 80 under both.
#[test]
fn only_word_wrap_backs_a_goal_off_the_row_edge() {
    assert!(LineWrap::Truncate.goal_stops_at_row_edge());
    assert!(LineWrap::WindowWrap.goal_stops_at_row_edge());
    assert!(!LineWrap::WordWrap.goal_stops_at_row_edge());
}

#[test]
fn printable_ascii_prefix_len_matches_naive_for_every_byte_and_offset() {
    let naive = |slice: &[u8]| {
        slice
            .iter()
            .take_while(|&&b| (0x20..=0x7E).contains(&b))
            .count()
    };

    assert_eq!(printable_ascii_prefix_len(&[]), 0);
    // Pure printable buffers across all alignment and unroll boundaries (0..=96).
    let full = [b'A'; 96];
    for len in 0..=full.len() {
        assert_eq!(printable_ascii_prefix_len(&full[..len]), len);
    }
    // Every possible byte (0..=255) placed at every position in a 40-byte buffer.
    for pos in 0..40 {
        for byte in 0u8..=255 {
            let mut buf = [b'x'; 40];
            buf[pos] = byte;
            assert_eq!(
                printable_ascii_prefix_len(&buf),
                naive(&buf),
                "pos={pos} byte={byte:#04x}"
            );
        }
    }
    // Unaligned sub-slices and multi-byte carry/borrow pairs within one 8-byte word.
    let carry_pairs: &[(u8, u8)] = &[
        (0x00, 0x20),
        (0x7F, 0xFF),
        (0x1F, 0x80),
        (0x80, 0x7F),
        (0x01, 0x00),
        (0x7E, 0x7F),
    ];
    for &(a, b) in carry_pairs {
        for offset in 0..8 {
            let mut buf = [b'z'; 24];
            buf[offset] = a;
            buf[offset + 1] = b;
            for slice_start in 0..=offset.min(3) {
                let sub = &buf[slice_start..];
                assert_eq!(printable_ascii_prefix_len(sub), naive(sub));
            }
        }
    }
}

#[test]
fn simple_buffer_current_column_delta_matches_full_scan_and_stays_o_delta() {
    crate::test_utils::init_test_tracing();
    let mut managers = crate::buffer::BufferManager::new();
    let id = managers.create_buffer("*simple-col-test*");
    // Mix printable ASCII, tabs, control chars (including NUL and DEL), CR, and newlines.
    let line_a = format!(
        "{}\t{}\x00{}\x01{}\x7f{}\r{}\n",
        "a".repeat(2000),
        "b".repeat(100),
        "n".repeat(40),
        "c".repeat(200),
        "x".repeat(40),
        "d".repeat(500)
    );
    let line_b = "e".repeat(4096);
    managers.insert_into_buffer(id, &line_a).unwrap();
    managers.insert_into_buffer(id, &line_b).unwrap();

    let buf = managers.get(id).unwrap();
    let key = ColumnCacheKey::from_buffer(buf);

    let positions: Vec<usize> = vec![
        0,
        10,
        2000,
        2001,
        2100,
        2101,
        2102,
        2142,
        2343,
        2384,
        2800,
        line_a.len(),
        line_a.len() + 3000,
        line_a.len() + 3050,
        line_a.len() + 3010,
        line_a.len() + 4096,
        line_a.len() + 100,
        1500,
        2050,
    ];

    invalidate_current_column();
    for &p in &positions {
        let pos = EmacsBytePos::new(p);
        let style = SimpleColumnStyle::from_buffer(buf);
        let expected = simple_backward_column(
            buf,
            pos,
            None,
            style.tab_width,
            style.line_end,
            style.control,
        )
        .get();
        let (actual, actual_style) = simple_buffer_current_column(buf, key, pos);
        set_last_known_column(key, pos, actual, Some(actual_style));
        assert_eq!(actual, expected, "pos={p}");
    }

    // Verify nearby forward and backward queries on the 4096-byte line scan O(|delta|), not O(line_len).
    let p1 = EmacsBytePos::new(line_a.len() + 3500);
    let (c1, s1) = simple_buffer_current_column(buf, key, p1);
    set_last_known_column(key, p1, c1, Some(s1));

    reset_column_scan_characters_for_test();
    let p2 = EmacsBytePos::new(line_a.len() + 3540);
    let (c2, s2) = simple_buffer_current_column(buf, key, p2);
    set_last_known_column(key, p2, c2, Some(s2));
    assert_eq!(c2, 3540);
    assert_eq!(column_scan_characters_for_test(), 40);

    reset_column_scan_characters_for_test();
    let p3 = EmacsBytePos::new(line_a.len() + 3515);
    let (c3, s3) = simple_buffer_current_column(buf, key, p3);
    set_last_known_column(key, p3, c3, Some(s3));
    assert_eq!(c3, 3515);
    assert_eq!(column_scan_characters_for_test(), 25);

    // Backward jump from column 3515 back to column 12 on the same line must
    // scan `bol..12` (12 chars), NOT retract 3503 chars.
    reset_column_scan_characters_for_test();
    let p4 = EmacsBytePos::new(line_a.len() + 12);
    let (c4, s4) = simple_buffer_current_column(buf, key, p4);
    set_last_known_column(key, p4, c4, Some(s4));
    assert_eq!(c4, 12);
    assert_eq!(column_scan_characters_for_test(), 12);

    // Multi-line forward jump from line 1 col 10 to line 2 col 15 must probe
    // `prev_line_end_emacs_byte` and scan only 15 chars, NOT the ~2.9 KiB between them.
    let p_line1 = EmacsBytePos::new(10);
    let (c_l1, s_l1) = simple_buffer_current_column(buf, key, p_line1);
    set_last_known_column(key, p_line1, c_l1, Some(s_l1));
    reset_column_scan_characters_for_test();
    let p_line2 = EmacsBytePos::new(line_a.len() + 15);
    let (c_l2, s_l2) = simple_buffer_current_column(buf, key, p_line2);
    set_last_known_column(key, p_line2, c_l2, Some(s_l2));
    assert_eq!(c_l2, 15);
    assert_eq!(column_scan_characters_for_test(), 15);

    // Style changes (`ctl-arrow`, `tab-width`, `selective-display`) must
    // invalidate incremental reuse while matching `simple_backward_column`.
    let buf_mut = managers.get_mut(id).unwrap();
    buf_mut.slots[crate::buffer::buffer::BUFFER_SLOT_CTL_ARROW.index()] = Value::NIL;
    buf_mut.slots[crate::buffer::buffer::BUFFER_SLOT_TAB_WIDTH.index()] = Value::fixnum(4);
    buf_mut.slots[crate::buffer::buffer::BUFFER_SLOT_SELECTIVE_DISPLAY.index()] = Value::T;
    let buf = managers.get(id).unwrap();
    let style_changed = SimpleColumnStyle::from_buffer(buf);
    for &p in &[2001usize, 2102, 2343, 2800, line_a.len() + 20] {
        let pos = EmacsBytePos::new(p);
        let expected = simple_backward_column(
            buf,
            pos,
            None,
            style_changed.tab_width,
            style_changed.line_end,
            style_changed.control,
        )
        .get();
        let (actual, actual_style) = simple_buffer_current_column(buf, key, pos);
        set_last_known_column(key, pos, actual, Some(actual_style));
        assert_eq!(actual, expected, "changed style pos={p}");
    }

    // Backward move across a tab falls back cleanly to scanning from BOL.
    // Use a line with a partial-width tab (col 2005 -> col 2008) and assert
    // the BOL scan count so a buggy local retract cannot silently pass.
    let tab_id = managers.create_buffer("*simple-col-tab-retract*");
    let tab_line = format!("{}\t{}", "a".repeat(2005), "b".repeat(20));
    managers.insert_into_buffer(tab_id, &tab_line).unwrap();
    let tab_buf = managers.get(tab_id).unwrap();
    let tab_key = ColumnCacheKey::from_buffer(tab_buf);
    let after_tab = EmacsBytePos::new(2006);
    let (c_after_tab, s_after_tab) = simple_buffer_current_column(tab_buf, tab_key, after_tab);
    set_last_known_column(tab_key, after_tab, c_after_tab, Some(s_after_tab));
    assert_eq!(c_after_tab, 2008);
    reset_column_scan_characters_for_test();
    let before_tab = EmacsBytePos::new(2005);
    let (c_before_tab, s_before_tab) = simple_buffer_current_column(tab_buf, tab_key, before_tab);
    set_last_known_column(tab_key, before_tab, c_before_tab, Some(s_before_tab));
    assert_eq!(c_before_tab, 2005);
    // Retract attempted 1 byte (`\t`), aborted, and scanned `bol..2005`.
    assert!(column_scan_characters_for_test() >= 2005);

    // With `selective-display = t`, a large forward jump past a carriage return
    // must probe `\r` via `prev_line_end_emacs_byte` and scan only the tail
    // after `\r`, not the entire multi-kilobyte span before it.
    let sd_id = managers.create_buffer("*simple-col-selective-display*");
    let sd_line = format!(
        "{}\r{}\r{}",
        "a".repeat(4096),
        "b".repeat(512),
        "c".repeat(15)
    );
    managers.insert_into_buffer(sd_id, &sd_line).unwrap();
    managers.get_mut(sd_id).unwrap().slots
        [crate::buffer::buffer::BUFFER_SLOT_SELECTIVE_DISPLAY.index()] = Value::T;
    let sd_buf = managers.get(sd_id).unwrap();
    let sd_key = ColumnCacheKey::from_buffer(sd_buf);
    let sd_start = EmacsBytePos::new(10);
    let (sd_c0, sd_s0) = simple_buffer_current_column(sd_buf, sd_key, sd_start);
    set_last_known_column(sd_key, sd_start, sd_c0, Some(sd_s0));
    assert_eq!(sd_c0, 10);

    reset_column_scan_characters_for_test();
    let sd_end = EmacsBytePos::new(4096 + 1 + 512 + 1 + 15);
    let (sd_c1, sd_s1) = simple_buffer_current_column(sd_buf, sd_key, sd_end);
    set_last_known_column(sd_key, sd_end, sd_c1, Some(sd_s1));
    assert_eq!(sd_c1, 15);
    assert_eq!(column_scan_characters_for_test(), 15);

    // Backward jump past `\r` (`delta > 256`) under `selective-display = t`
    // also probes `\r` and scans only the short segment after the earlier `\r`.
    reset_column_scan_characters_for_test();
    let sd_mid = EmacsBytePos::new(4096 + 1 + 20);
    let (sd_c2, sd_s2) = simple_buffer_current_column(sd_buf, sd_key, sd_mid);
    set_last_known_column(sd_key, sd_mid, sd_c2, Some(sd_s2));
    assert_eq!(sd_c2, 20);
    assert_eq!(column_scan_characters_for_test(), 20);

    // Narrowing with `\r` right at `begv` under `selective-display = t`:
    // column at `begv + 1 + 7` is 7.
    managers
        .get_mut(sd_id)
        .unwrap()
        .narrow_to_emacs_byte_range(EmacsByteRange::new(
            EmacsBytePos::new(4096),
            EmacsBytePos::new(sd_line.len()),
        ));
    let sd_narrow_buf = managers.get(sd_id).unwrap();
    let sd_narrow_key = ColumnCacheKey::from_buffer(sd_narrow_buf);
    let (sd_c3, _) = simple_buffer_current_column(
        sd_narrow_buf,
        sd_narrow_key,
        EmacsBytePos::new(4096 + 1 + 7),
    );
    assert_eq!(sd_c3, 7);

    // Integer `selective-display = 2`: `\r` is a control char (width 2), NOT a line end.
    managers.get_mut(sd_id).unwrap().widen();
    managers.get_mut(sd_id).unwrap().slots
        [crate::buffer::buffer::BUFFER_SLOT_SELECTIVE_DISPLAY.index()] = Value::fixnum(2);
    let sd_int_buf = managers.get(sd_id).unwrap();
    let sd_int_key = ColumnCacheKey::from_buffer(sd_int_buf);
    let (sd_int_col, _) =
        simple_buffer_current_column(sd_int_buf, sd_int_key, EmacsBytePos::new(4096 + 1 + 5));
    assert_eq!(sd_int_col, 4096 + 2 + 5);

    // Unibyte buffer with raw bytes 0x80..=0xFF, NUL, DEL, and narrowing mid-line.
    let uni_id = managers.create_buffer("*simple-col-unibyte*");
    managers.get_mut(uni_id).unwrap().set_multibyte_value(false);
    let raw_bytes: Vec<u8> = b"abc\x00\x7f\x80\xffdef\xfeghi".to_vec();
    managers
        .get_mut(uni_id)
        .unwrap()
        .insert_lisp_string(&LispString::from_unibyte(raw_bytes));
    managers
        .get_mut(uni_id)
        .unwrap()
        .narrow_to_emacs_byte_range(EmacsByteRange::new(
            EmacsBytePos::new(2),
            EmacsBytePos::new(13),
        ));
    let uni = managers.get(uni_id).unwrap();
    let uni_key = ColumnCacheKey::from_buffer(uni);
    let uni_style = SimpleColumnStyle::from_buffer(uni);
    invalidate_current_column();
    for p in [2usize, 3, 4, 5, 6, 7, 10, 12, 13, 9, 6, 2] {
        let pos = EmacsBytePos::new(p);
        let expected = simple_backward_column(
            uni,
            pos,
            None,
            uni_style.tab_width,
            uni_style.line_end,
            uni_style.control,
        )
        .get();
        let (actual, actual_style) = simple_buffer_current_column(uni, uni_key, pos);
        set_last_known_column(uni_key, pos, actual, Some(actual_style));
        assert_eq!(actual, expected, "unibyte pos={p}");
    }

    invalidate_current_column();
}

#[cfg(test)]
#[path = "gdm_columns.rs"]
mod gdm_columns;

#[cfg(test)]
#[path = "compute_motion_scan.rs"]
mod compute_motion_scan;
