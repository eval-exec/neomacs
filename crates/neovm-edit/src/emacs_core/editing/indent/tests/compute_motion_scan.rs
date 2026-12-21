//! `compute-motion` scans its span of the buffer in place.

use super::super::*;
use crate::buffer::{BufferId, LispCharPos1};
use neovm_value::heap_types::LispString;

fn buffer_with(text: &str) -> Buffer {
    crate::test_utils::init_test_tracing();
    let mut buf = Buffer::new_standalone(BufferId(1), Value::string("compute-motion"));
    buf.insert(text);
    buf.widen();
    buf
}

fn origin(pos: EmacsBytePos) -> MotionScan {
    MotionScan {
        pos,
        hpos: 0,
        vpos: 0,
        prev_hpos: 0,
        contin: false,
    }
}

fn limits(width: i64) -> PlainMotionLimits {
    PlainMotionLimits::simple(width)
}

fn scan_all(buf: &Buffer, limits: PlainMotionLimits) -> MotionScan {
    let span = buf.accessible_emacs_byte_range();
    scan_compute_motion(buf, span, origin(span.start()), limits)
}

fn at(pos: usize, hpos: i64, vpos: i64, prev_hpos: i64, contin: bool) -> MotionScan {
    MotionScan {
        pos: EmacsBytePos::new(pos),
        hpos,
        vpos,
        prev_hpos,
        contin,
    }
}

#[test]
fn compute_motion_copies_no_buffer_text_for_a_short_span() {
    let buf = buffer_with(&"a".repeat(1 << 20));
    let from = buf.lisp_pos_to_accessible_emacs_byte_pos(LispCharPos1::new(500_000));
    let to = buf.lisp_pos_to_accessible_emacs_byte_pos(LispCharPos1::new(500_010));
    let copied = crate::buffer::buffer_text::text_bytes_copied();
    let scan = scan_compute_motion(
        &buf,
        EmacsByteRange::new(from, to),
        origin(from),
        limits(80),
    );
    let copied = crate::buffer::buffer_text::text_bytes_copied() - copied;
    // Stopping at TO before ZV steps onto TO and rewinds, leaving prev_hpos = 10
    // (GNU `src/indent.c:1532-1539, 1584`).
    assert_eq!(scan, at(from.get() + 10, 10, 0, 10, false));
    assert_eq!(
        copied, 0,
        "a 10-character span copied {copied} bytes out of a 1 MB buffer"
    );
}

#[test]
fn compute_motion_counts_tabs_newlines_and_wide_characters() {
    let buf = buffer_with("ab\tc\nxyz");
    assert_eq!(scan_all(&buf, limits(80)), at(8, 3, 1, 2, false));

    // é is one column, 漢 two.
    let buf = buffer_with("é漢x");
    assert_eq!(scan_all(&buf, limits(80)), at(6, 4, 0, 3, false));
}

#[test]
fn compute_motion_continues_lines_at_width() {
    // `contin` is true only when the scan just continued a line (`contin_hpos && prev_hpos == 0`,
    // GNU `src/indent.c:1841`), so "abcde" sets `contin = true` and "abcdef" resets it to `false`.
    let buf = buffer_with("abcde");
    assert_eq!(scan_all(&buf, limits(4)), at(5, 1, 1, 4, true));

    let buf = buffer_with("abcdef");
    assert_eq!(scan_all(&buf, limits(4)), at(6, 2, 1, 1, false));
}

#[test]
fn compute_motion_stops_at_topos() {
    let buf = buffer_with("abcdef");
    let stop = PlainMotionLimits {
        to_hpos: 3,
        to_vpos: 0,
        ..limits(80)
    };
    assert_eq!(scan_all(&buf, stop), at(3, 3, 0, 2, false));
}

#[test]
fn compute_motion_scans_across_the_gap() {
    let mut buf = buffer_with("漢字");
    buf.goto_emacs_byte_pos(EmacsBytePos::new(3));
    buf.insert("ab");
    assert_eq!(scan_all(&buf, limits(80)), at(8, 6, 0, 4, false));
}

#[test]
fn compute_motion_counts_a_raw_byte_by_its_own_length() {
    // An eight-bit raw byte (#x3FFF80, bytes C0 80) before the span.
    let mut buf = buffer_with("");
    buf.insert_lisp_string(&LispString::from_emacs_bytes(b"\xC0\x80abc\tdef".to_vec()));
    let span = EmacsByteRange::new(EmacsBytePos::new(2), EmacsBytePos::new(9));
    assert_eq!(
        scan_compute_motion(&buf, span, origin(span.start()), limits(80)),
        at(9, 11, 0, 10, false)
    );
}

#[test]
fn compute_motion_counts_a_raw_byte_inside_the_span_as_four_columns() {
    // GNU displays the raw byte #x3FFF80 as `\200`: CHARACTER_WIDTH is 4
    // (indent.c MULTIBYTE_BYTES_WIDTH), so the TAB after it lands at 16.
    let mut buf = buffer_with("");
    buf.insert_lisp_string(&LispString::from_emacs_bytes(b"abc\xC0\x80d\tef".to_vec()));
    assert_eq!(scan_all(&buf, limits(80)), at(9, 18, 0, 17, false));
}

#[test]
fn compute_motion_reads_unibyte_text_byte_by_byte() {
    // The byte 0xE9 is one byte and, displayed as `\351`, four columns
    // (indent.c: `hpos += (ctl_arrow && c < 0200) ? 2 : 4`).
    let mut buf = buffer_with("");
    buf.set_multibyte_value(false);
    buf.insert_lisp_string(&LispString::from_unibyte(b"a\t\xE9b".to_vec()));
    assert_eq!(scan_all(&buf, limits(80)), at(4, 13, 0, 12, false));
}

#[test]
fn compute_motion_continues_a_wide_multibyte_character_at_its_own_start() {
    // A multibyte character wider than one column that overruns WIDTH moves
    // whole to the next line: GNU sets `wide_column_end_hpos' and the
    // continuation subtracts the column it started at, not WIDTH (indent.c
    // `compute_motion').  The raw byte `\200' is four columns, 漢 two.
    let mut buf = buffer_with("");
    buf.insert_lisp_string(&LispString::from_emacs_bytes(b"abc\xC0\x80".to_vec()));
    assert_eq!(scan_all(&buf, limits(4)), at(5, 4, 1, 3, true));

    let buf = buffer_with("abc漢");
    assert_eq!(scan_all(&buf, limits(4)), at(6, 2, 1, 3, true));
}

#[test]
fn compute_motion_continues_a_unibyte_byte_at_width() {
    // A unibyte byte >= 0x80 is not a multibyte character, so its
    // continuation subtracts WIDTH (indent.c `compute_motion').
    let mut buf = buffer_with("");
    buf.set_multibyte_value(false);
    buf.insert_lisp_string(&LispString::from_unibyte(b"abc\x80".to_vec()));
    assert_eq!(scan_all(&buf, limits(4)), at(4, 3, 1, 3, true));
}

#[test]
fn compute_motion_does_not_continue_at_exact_width() {
    // GNU continues only when `hpos > width` (src/indent.c:1474), so a wide
    // char, narrow char, tab, or raw byte ending right at WIDTH stays on the
    // current line.
    let buf = buffer_with("ab漢");
    assert_eq!(scan_all(&buf, limits(4)), at(5, 4, 0, 2, false));

    let buf = buffer_with("abcd");
    assert_eq!(scan_all(&buf, limits(4)), at(4, 4, 0, 3, false));

    let buf = buffer_with("ab\t");
    let tab4 = PlainMotionLimits {
        tab_width: TabWidth::from(Value::fixnum(4)),
        ..limits(4)
    };
    assert_eq!(scan_all(&buf, tab4), at(3, 4, 0, 2, false));

    let mut buf = buffer_with("");
    buf.insert_lisp_string(&LispString::from_emacs_bytes(b"\xC0\x80".to_vec()));
    assert_eq!(scan_all(&buf, limits(4)), at(2, 4, 0, 0, false));
}
