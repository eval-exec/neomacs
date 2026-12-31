//! Unit tests for the row lookup display motion answers from.

use super::*;

use crate::test_utils::motion_test_upper_layer_helpers::{eob_overlay_snapshot, row};
use neovm_edit::emacs_core::display_metrics::FrameColumnWidth;

const BUFFER_END: i64 = 302;

/// The rows a real redisplay publishes for 300 `x` characters followed by a
/// newline, in a 160-column window with `truncate-lines` on.
///
/// Read from a live TTY session: the truncated row stops where the drawing
/// stopped (GNU makes `maxpos` `it->current.pos` for "Line is truncated on
/// right", src/xdisp.c:25269), and the empty end-of-buffer row follows at the
/// line's end.  No row covers positions 160 through 301.
fn truncated_line_rows() -> Vec<DisplayRowSnapshot> {
    vec![row(0, 1, 159), row(1, BUFFER_END, BUFFER_END)]
}

fn lookup_ending_at(rows: &[DisplayRowSnapshot], pos: i64, end: i64) -> Option<usize> {
    let rows = SnapshotTextRows::Borrowed(rows);
    snapshot_row_index_for_pos_or_truncated_line(
        &rows,
        LispCharPos1::new(pos),
        LispCharPos1::new(end),
    )
}

fn lookup(rows: &[DisplayRowSnapshot], pos: i64) -> Option<usize> {
    lookup_ending_at(rows, pos, BUFFER_END)
}

#[test]
fn a_position_inside_a_row_keeps_using_that_row() {
    let rows = truncated_line_rows();
    assert_eq!(lookup(&rows, 1), Some(0));
    assert_eq!(lookup(&rows, 159), Some(0));
}

/// GNU's `Fvertical_motion` walks forward from the start of the origin's line
/// and backtracks one line when that walk overshoots a line truncated on the
/// right (src/indent.c:2393-2400).  That lands on the truncated row itself, so
/// a point past the right margin resolves to the row it is drawn on -- the
/// `C-e` case, which otherwise leaves point unable to reach the line's end.
#[test]
fn a_position_past_the_right_margin_belongs_to_the_truncated_row() {
    let rows = truncated_line_rows();
    assert_eq!(lookup(&rows, 160), Some(0));
    assert_eq!(lookup(&rows, 300), Some(0));
    assert_eq!(lookup(&rows, 301), Some(0));
}

/// The row below starts where the truncated line ends, and it keeps every
/// position from there on: the overflow rule must not reach past the line the
/// origin is on.
#[test]
fn a_position_from_the_next_row_start_belongs_to_the_row_below() {
    let rows = truncated_line_rows();
    assert_eq!(lookup(&rows, BUFFER_END), Some(1));
}

/// A gap between one row's end and the next row's start is text that row
/// stopped drawing without ending its line, so it belongs to the row above --
/// the same widening the overflow rule makes for the truncated case.
#[test]
fn a_gap_belongs_to_the_row_above_it() {
    let rows = vec![row(0, 10, 20), row(1, 30, 40)];
    assert_eq!(lookup(&rows, 25), Some(0));
}

/// A position no row starts at or before is still nothing to answer with: the
/// rule only widens a row to the end of its own line, it does not invent one.
#[test]
fn a_position_before_every_row_has_no_row() {
    let rows = vec![row(0, 10, 20), row(1, 30, 40)];
    assert_eq!(lookup(&rows, 5), None);
}

/// The last row owns the buffer's end position too, since no row follows it to
/// take it.  Measured against live GNU: for 300 characters and no trailing
/// newline in a truncated window, `(vertical-motion -1)` at the end answers the
/// line's start with 0 lines moved -- the row's own start -- not a failure to
/// resolve the origin.
#[test]
fn the_last_row_owns_the_buffer_end() {
    // 300 characters, no trailing newline: the buffer ends at 301 and only the
    // truncated row is published.
    let mut rows = vec![row(0, 1, 159)];
    rows[0].truncated_end_buffer_pos = Some(LispCharPos1::new(301));
    assert_eq!(lookup_ending_at(&rows, 301, 301), Some(0));
}

#[test]
fn a_bounded_last_row_does_not_own_unmeasured_source() {
    let rows = vec![row(0, 1, 20), row(1, 21, 40)];
    assert_eq!(lookup(&rows, 90), None);
    let mut truncated = vec![row(0, 1, 20)];
    truncated[0].truncated_end_buffer_pos = Some(LispCharPos1::new(50));
    assert_eq!(lookup(&truncated, 50), Some(0));
    assert_eq!(lookup(&truncated, 51), None);
}

fn overlay_motion(
    snapshot: &WindowDisplaySnapshot,
    end: i64,
    origin: i64,
    lines: i64,
) -> RowMotion {
    use neovm_edit::buffer::{CharLen, CharPos0, CharRange};

    vertical_motion_on_rows(
        snapshot,
        MotionRequest {
            buffer: BufferId(1),
            window: None,
            origin: LispCharPos1::new(origin),
            rows: lines,
            goal_x: None,
            start_x: None,
            column_width_px: FrameColumnWidth::new(1),
        },
        AccessibleCharRange::new(CharRange::from_start_len(
            CharPos0::new(0),
            CharLen::new((end - 1) as usize),
        )),
        LineWrap::WindowWrap,
    )
}

#[test]
fn positive_motion_starting_at_eob_does_not_count_virtual_rows() {
    for extra_rows in 0..3 {
        let snapshot = eob_overlay_snapshot(false, extra_rows);
        for lines in [1, 2, 10] {
            let motion = overlay_motion(&snapshot, 4, 4, lines)
                .settled()
                .expect("EOB is covered even without a later buffer-source row");
            assert_eq!((motion.moved, motion.target.as_i64()), (0, 4));
        }
        for origin in [1, 4] {
            for lines in [0, -1] {
                let motion = overlay_motion(&snapshot, 4, origin, lines)
                    .settled()
                    .expect("virtual EOB rows must not affect backward or zero motion");
                assert_eq!((motion.moved, motion.target.as_i64()), (0, 1));
            }
        }
    }
}

#[test]
fn a_source_row_ending_in_an_eob_overlay_keeps_its_line_start() {
    for extra_rows in 0..3 {
        let snapshot = eob_overlay_snapshot(true, extra_rows);
        for (origin, lines, expected) in [
            (1, 1, (1, 5)),
            (1, 2, (extra_rows as i64 + 2, 8)),
            (8, 1, (0, 8)),
            (8, -1, (-1, 1)),
            (8, 0, (0, 5)),
        ] {
            let motion = overlay_motion(&snapshot, 8, origin, lines)
                .settled()
                .expect("motion resolves the source row before its virtual tail");
            assert_eq!((motion.moved, motion.target.as_i64()), expected);
        }
    }
}

#[test]
fn an_overlay_at_a_partial_query_boundary_still_requires_more_source_rows() {
    let snapshot = eob_overlay_snapshot(false, 2);
    assert!(overlay_motion(&snapshot, 8, 1, 1).settled().is_none());
    assert!(overlay_motion(&snapshot, 8, 7, 1).settled().is_none());
}

#[test]
fn positive_motion_before_eob_counts_completed_overlay_rows() {
    use crate::window::DisplayRowEndSource;

    // Live GNU -nw: "abc" with an EOB after-string "\nX" moves one
    // physical row from BOL, while "\nX\nY" moves two. Point reaches ZV
    // in either case; only motion starting at ZV gets GNU's zero correction.
    for source in [
        DisplayRowEndSource::OverlayBeforeString,
        DisplayRowEndSource::OverlayAfterString,
    ] {
        for (extra_rows, physical_rows) in [(0, 1), (1, 2), (2, 3)] {
            let mut snapshot = eob_overlay_snapshot(false, extra_rows);
            for row in &mut snapshot.rows {
                if row.end_source.is_overlay_string() {
                    row.end_source = source;
                }
            }
            for origin in [1, 2, 3] {
                for lines in [1, 2, 10] {
                    let motion = overlay_motion(&snapshot, 4, origin, lines)
                        .settled()
                        .expect("completed overlay traversal has a physical distance");
                    assert_eq!(
                        (motion.moved, motion.target.as_i64()),
                        (physical_rows, 4),
                        "{source:?}, origin={origin}, lines={lines}"
                    );
                }
            }
        }
    }
}

#[test]
fn incomplete_eob_overlay_only_settles_motion_that_starts_at_eob() {
    use crate::window::EobOverlayMotionCoverage;

    let mut snapshot = eob_overlay_snapshot(false, 2);
    snapshot.eob_overlay_motion = EobOverlayMotionCoverage::Incomplete {
        anchor: LispCharPos1::new(4),
    };
    for origin in [1, 2, 3] {
        assert!(overlay_motion(&snapshot, 4, origin, 1).settled().is_none());
    }
    let motion = overlay_motion(&snapshot, 4, 4, 1)
        .settled()
        .expect("GNU's EOB-origin correction does not traverse the tail");
    assert_eq!((motion.moved, motion.target.as_i64()), (0, 4));
}

#[test]
fn completed_eob_overlay_extent_is_relative_and_ignores_chrome_rows() {
    let mut snapshot = eob_overlay_snapshot(true, 1);
    for row in &mut snapshot.rows {
        row.row += 42;
    }
    snapshot.rows.push(DisplayRowSnapshot {
        row: 90,
        ..Default::default()
    });
    let motion = overlay_motion(&snapshot, 8, 1, 10)
        .settled()
        .expect("body traversal uses the producer extent, not sourceless chrome");
    assert_eq!((motion.moved, motion.target.as_i64()), (3, 8));
}

#[test]
fn unobserved_eob_overlay_extent_does_not_guess_a_physical_distance() {
    use crate::window::EobOverlayMotionCoverage;

    let mut snapshot = eob_overlay_snapshot(false, 2);
    snapshot.eob_overlay_motion = EobOverlayMotionCoverage::NotObserved;
    assert!(overlay_motion(&snapshot, 4, 1, 1).settled().is_none());
}

#[test]
fn an_eob_overlay_extent_for_another_anchor_is_not_motion_evidence() {
    use crate::window::{CompletedEobOverlayMotionExtent, EobOverlayMotionCoverage};

    let mut snapshot = eob_overlay_snapshot(false, 2);
    snapshot.eob_overlay_motion = EobOverlayMotionCoverage::Complete(
        CompletedEobOverlayMotionExtent::from_physical_rows(LispCharPos1::new(8), 0, 3)
            .expect("forward extent"),
    );
    assert!(overlay_motion(&snapshot, 4, 1, 1).settled().is_none());
}

fn text_row_at(row: i64, start: i64, end: i64, y: i64, height: i64) -> DisplayRowSnapshot {
    DisplayRowSnapshot {
        row,
        y,
        height,
        start_buffer_pos: Some(LispCharPos1::new(start)),
        end_buffer_pos: Some(LispCharPos1::new(end)),
        ..Default::default()
    }
}

#[test]
fn snapshot_text_rows_borrows_contiguous_sorted_run_including_chrome_brackets() {
    let mut snapshot = WindowDisplaySnapshot::default();
    assert!(matches!(
        snapshot_text_rows(&snapshot),
        SnapshotTextRows::Borrowed([])
    ));

    snapshot.rows = vec![
        DisplayRowSnapshot {
            row: 0,
            ..Default::default()
        },
        text_row_at(1, 1, 10, 0, 17),
        text_row_at(2, 11, 20, 17, 17),
        text_row_at(3, 21, 30, 34, 17),
        DisplayRowSnapshot {
            row: 4,
            ..Default::default()
        },
    ];
    let mut rows = snapshot_text_rows(&snapshot);
    assert!(matches!(rows, SnapshotTextRows::Borrowed(_)));
    assert_eq!(rows.len(), 3);
    assert!(rows.has_contiguous_y());
    assert_eq!(
        rows.iter().map(|r| r.row).collect::<Vec<_>>(),
        vec![1, 2, 3]
    );
    assert_eq!(
        rows.iter().rev().map(|r| r.row).collect::<Vec<_>>(),
        vec![3, 2, 1]
    );
    assert_eq!(
        rows.slice(1..).iter().map(|r| r.row).collect::<Vec<_>>(),
        vec![2, 3]
    );
    rows.pop();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows.last().map(|r| r.row), Some(2));
    rows.truncate(1);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows.first().map(|r| r.row), Some(1));
}

#[test]
fn vertical_motion_covers_leading_zero_glyph_rows_matching_gnu_952() {
    use crate::window::{
        DisplayPointRole, DisplayPointSnapshot, DisplayRowEndSource, DisplayRowLeadingSkip,
    };
    // Issue #952: rows starting with a zero-glyph character (e.g. `\r` mapped
    // to `[]` in `buffer-display-table`) keep `start_buffer_pos` at `\r` while
    // publishing display points starting at the first visible glyph / newline.
    // Match attested GNU Emacs 31.1:
    // - without goal column: lands on `row.start_buffer_pos` (`74`, `84`);
    // - with goal column `0`: lands on the first drawn stop (`75`, `85`).
    let row_with_skip =
        |row: i64, start: i64, end: i64, y: i64, end_col: i64, leading_skip| DisplayRowSnapshot {
            row,
            y,
            height: 1,
            extra_line_spacing: 0,
            start_x: 0,
            start_col: 0,
            end_x: end_col,
            end_col,
            start_buffer_pos: Some(LispCharPos1::new(start)),
            end_buffer_pos: Some(LispCharPos1::new(end)),
            truncated_end_buffer_pos: None,
            end_source: DisplayRowEndSource::Buffer,
            leading_skip,
            scrolled_start: None,
            fringe: Default::default(),
        };
    let pt = |pos: i64, row: i64, col: i64| DisplayPointSnapshot {
        role: DisplayPointRole::Glyph,
        buffer_pos: LispCharPos1::new(pos),
        x: col,
        y: row,
        width: 1,
        height: 1,
        row,
        col,
    };
    let snapshot = WindowDisplaySnapshot {
        line_number_cols: 4,
        rows: vec![
            row_with_skip(4, 68, 73, 4, 7, DisplayRowLeadingSkip::None),
            row_with_skip(5, 74, 75, 5, 4, DisplayRowLeadingSkip::Invisible),
            row_with_skip(6, 76, 80, 6, 8, DisplayRowLeadingSkip::None),
            row_with_skip(7, 81, 83, 7, 6, DisplayRowLeadingSkip::None),
            row_with_skip(8, 84, 87, 8, 6, DisplayRowLeadingSkip::Invisible),
        ],
        points: vec![
            pt(68, 4, 4),
            pt(70, 4, 5),
            pt(71, 4, 6),
            pt(73, 4, 7),
            pt(75, 5, 4),
            pt(76, 6, 4),
            pt(80, 6, 8),
            pt(81, 7, 4),
            pt(83, 7, 6),
            pt(85, 8, 4),
            pt(86, 8, 5),
            pt(87, 8, 6),
        ],
        ..Default::default()
    };
    use neovm_edit::buffer::{CharLen, CharPos0, CharRange};
    let accessible = AccessibleCharRange::new(CharRange::from_start_len(
        CharPos0::new(0),
        CharLen::new(86),
    ));

    // From line 9 BOL (pos 84 = `\r`): `vertical-motion -1` moves to line 8 (`81`),
    // and `vertical-motion 0` stays on `84`.
    let run = |origin: i64, rows: i64, goal_column: Option<i64>| {
        let motion = vertical_motion_on_rows(
            &snapshot,
            MotionRequest {
                buffer: BufferId(1),
                window: None,
                origin: LispCharPos1::new(origin),
                rows,
                goal_x: goal_column.map(|col| {
                    FrameColumnWidth::new(1)
                        .goal_x(col as f64)
                        .expect("in-range test goal")
                }),
                start_x: None,
                column_width_px: FrameColumnWidth::new(1),
            },
            accessible,
            LineWrap::WordWrap,
        )
        .settled()
        .expect("motion must settle");
        (motion.moved, motion.target.as_i64())
    };
    assert_eq!(run(84, 0, None), (0, 84));
    assert_eq!(run(84, -1, None), (-1, 81));
    // From line 6 BOL (pos 74 = `\r`): `vertical-motion -1` moves to line 5 (`68`),
    // NOT skipping line 5!
    assert_eq!(run(74, -1, None), (-1, 68));
    // From line 7 (`76`) up to line 6 (`\r\n`): without goal -> `74`, with goal 0 -> `75`.
    assert_eq!(run(76, -1, None), (-1, 74));
    assert_eq!(run(76, -1, Some(0)), (-1, 75));
    // From line 8 (`81`) down to line 9 (`\r ?`): without goal -> `84`, with goal 0 -> `85`.
    assert_eq!(run(81, 1, None), (1, 84));
    assert_eq!(run(81, 1, Some(0)), (1, 85));
}

#[test]
fn wrap_boundary_zero_glyph_gap_resolves_to_continuation_row_while_truncated_stays_on_row() {
    use neovm_edit::buffer::{CharLen, CharPos0, CharRange};

    // Row 0 ends at 79; pos 80 (`\r -> []`) was skipped across the wrap
    // boundary before continuation row 1 started at 81 (`'b'`).
    let snapshot = WindowDisplaySnapshot {
        rows: vec![row(0, 1, 79), row(1, 81, 84)],
        ..Default::default()
    };
    let accessible = AccessibleCharRange::new(CharRange::from_start_len(
        CharPos0::new(0),
        CharLen::new(84),
    ));
    let req = |origin: i64, rows: i64| MotionRequest {
        buffer: BufferId(1),
        window: None,
        origin: LispCharPos1::new(origin),
        rows,
        goal_x: None,
        start_x: None,
        column_width_px: FrameColumnWidth::new(1),
    };

    // Under WindowWrap / WordWrap (non-truncated): GNU `src/indent.c:2439` does
    // NOT backtrack to row 0; pos 80 belongs to continuation row 1 (`start=81`).
    for wrap in [LineWrap::WindowWrap, LineWrap::WordWrap] {
        let vm0 = vertical_motion_on_rows(&snapshot, req(80, 0), accessible, wrap)
            .settled()
            .expect("vm0 must settle");
        assert_eq!((vm0.moved, vm0.target.as_i64()), (0, 81));
        let vm_up = vertical_motion_on_rows(&snapshot, req(80, -1), accessible, wrap)
            .settled()
            .expect("vm-1 must settle");
        assert_eq!((vm_up.moved, vm_up.target.as_i64()), (-1, 1));
    }

    // Under Truncate: pos 80 is in row 0's right-truncated tail -> row 0 (`start=1`).
    let trunc_vm0 = vertical_motion_on_rows(&snapshot, req(80, 0), accessible, LineWrap::Truncate)
        .settled()
        .expect("truncated vm0 must settle");
    assert_eq!((trunc_vm0.moved, trunc_vm0.target.as_i64()), (0, 1));

    // Lazy wrap lookup requests wrap info on an unannotated inter-row gap.
    assert!(matches!(
        vertical_motion_on_rows_opt_wrap(&snapshot, req(80, 0), accessible, None),
        RowMotion::NeedsWrapInfo
    ));

    // If `RowsUntil` stopped before admitting continuation row 1 (leaving only
    // `[row0]` covering 1..79), a non-truncated wrap-gap origin at 80 is NOT on
    // row 0: `vertical_motion_on_rows` must request more rows rather than
    // settling on row 0 or silently backing up onto the previous line.
    let truncated_snapshot = WindowDisplaySnapshot {
        rows: vec![row(0, 1, 79)],
        ..Default::default()
    };
    for wrap in [LineWrap::WindowWrap, LineWrap::WordWrap] {
        assert!(matches!(
            vertical_motion_on_rows(&truncated_snapshot, req(80, -1), accessible, wrap),
            RowMotion::NeedsMoreRows
        ));
    }

    // Degraded fallback never signals even if a synthetic snapshot omits an origin.
    let rows = snapshot_text_rows(&snapshot);
    let degraded = degraded_motion_from_rows(
        &snapshot,
        &rows,
        req(80, -1),
        accessible,
        LineWrap::WindowWrap,
    );
    assert_eq!((degraded.moved, degraded.target.as_i64()), (-1, 1));
}

#[test]
fn snapshot_text_rows_falls_back_to_sorted_owned_on_interleaved_or_unsorted_rows() {
    let interleaved = WindowDisplaySnapshot {
        rows: vec![
            text_row_at(1, 1, 10, 0, 17),
            DisplayRowSnapshot {
                row: 2,
                ..Default::default()
            },
            text_row_at(3, 11, 20, 17, 17),
        ],
        ..Default::default()
    };
    let rows = snapshot_text_rows(&interleaved);
    assert!(matches!(rows, SnapshotTextRows::Owned(_)));
    assert_eq!(rows.iter().map(|r| r.row).collect::<Vec<_>>(), vec![1, 3]);
    assert!(rows.has_contiguous_y());

    let unsorted = WindowDisplaySnapshot {
        rows: vec![
            text_row_at(5, 21, 30, 34, 17),
            text_row_at(1, 1, 10, 0, 17),
            text_row_at(3, 11, 20, 17, 17),
        ],
        ..Default::default()
    };
    let mut rows = snapshot_text_rows(&unsorted);
    assert!(matches!(rows, SnapshotTextRows::Owned(_)));
    assert_eq!(
        rows.iter().map(|r| r.row).collect::<Vec<_>>(),
        vec![1, 3, 5]
    );
    assert!(rows.has_contiguous_y());
    rows.pop();
    assert_eq!(rows.iter().map(|r| r.row).collect::<Vec<_>>(), vec![1, 3]);
    rows.truncate(1);
    assert_eq!(rows.iter().map(|r| r.row).collect::<Vec<_>>(), vec![1]);
}

#[test]
fn snapshot_target_pos_on_row_hscroll_does_not_jump_back_to_row_start() {
    use crate::window::{DisplayPointRole, DisplayPointSnapshot, DisplayRowLeadingSkip};
    use neovm_edit::buffer::{CharLen, CharPos0, CharRange};

    let accessible = AccessibleCharRange::new(CharRange::from_start_len(
        CharPos0::new(0),
        CharLen::new(15),
    ));
    let req = MotionRequest {
        buffer: BufferId(1),
        window: None,
        origin: LispCharPos1::new(12),
        rows: -1,
        goal_x: Some(
            FrameColumnWidth::new(1)
                .goal_x(0.0)
                .expect("in-range test goal"),
        ),
        start_x: None,
        column_width_px: FrameColumnWidth::new(1),
    };
    let make_snapshot = |leading_skip: DisplayRowLeadingSkip| {
        let mut row0 = row(0, 1, 10);
        row0.leading_skip = leading_skip;
        row0.end_col = 8;
        row0.end_x = 64;
        let mut row1 = row(1, 11, 15);
        row1.end_col = 5;
        row1.end_x = 40;
        WindowDisplaySnapshot {
            rows: vec![row0, row1],
            points: vec![
                DisplayPointSnapshot {
                    role: DisplayPointRole::Glyph,
                    buffer_pos: LispCharPos1::new(5),
                    x: 16,
                    y: 0,
                    width: 8,
                    height: 16,
                    row: 0,
                    col: 2,
                },
                DisplayPointSnapshot {
                    role: DisplayPointRole::Glyph,
                    buffer_pos: LispCharPos1::new(12),
                    x: 8,
                    y: 16,
                    width: 8,
                    height: 16,
                    row: 1,
                    col: 1,
                },
            ],
            ..Default::default()
        }
    };

    // GUI hscroll: first visible glyph at pos 5 has col 2 > target_col 0, so
    // `DisplayRowLeadingSkip::Hscroll` must land on pos 5, NOT jump back to
    // hscrolled-off row start 1.
    let hscroll_res = vertical_motion_on_rows(
        &make_snapshot(DisplayRowLeadingSkip::Hscroll),
        req,
        accessible,
        LineWrap::Truncate,
    )
    .settled()
    .expect("hscroll motion must settle");
    assert_eq!((hscroll_res.moved, hscroll_res.target.as_i64()), (-1, 5));

    // Leading invisible/zero-glyph prefix with `line-prefix`/`wrap-prefix`:
    // `DisplayRowLeadingSkip::Invisible` stops on the prefix at row start 1.
    let invis_res = vertical_motion_on_rows(
        &make_snapshot(DisplayRowLeadingSkip::Invisible),
        req,
        accessible,
        LineWrap::WindowWrap,
    )
    .settled()
    .expect("invisible-prefix motion must settle");
    assert_eq!((invis_res.moved, invis_res.target.as_i64()), (-1, 1));
}

/// #985: the goal stop is chosen by PIXEL x, not by the row's integer column
/// axis. A `(space :align-to ...)` stretch makes the two axes disagree: on
/// this row `x = 268` sits at column 16, while `x = 170` sits at column 10, so
/// a goal of 270 px answers position 3 -- a column goal of 15 would answer
/// position 2.
#[test]
fn goal_x_selects_the_stop_by_pixels_not_by_columns() {
    use crate::window::{DisplayPointRole, DisplayPointSnapshot};
    use neovm_edit::buffer::{CharLen, CharPos0, CharRange};

    let mut row0 = row(0, 1, 4);
    row0.start_col = 0;
    row0.end_col = 28;
    row0.start_x = 0;
    row0.end_x = 474;
    let point = |pos: i64, x: i64, col: i64| DisplayPointSnapshot {
        role: DisplayPointRole::Glyph,
        buffer_pos: LispCharPos1::new(pos),
        x,
        y: 0,
        width: 18,
        height: 16,
        row: 0,
        col,
    };
    let snapshot = WindowDisplaySnapshot {
        rows: vec![row0],
        points: vec![point(1, 0, 0), point(2, 170, 10), point(3, 268, 16)],
        ..Default::default()
    };
    let accessible =
        AccessibleCharRange::new(CharRange::from_start_len(CharPos0::new(0), CharLen::new(4)));
    let motion = vertical_motion_on_rows(
        &snapshot,
        MotionRequest {
            buffer: BufferId(1),
            window: None,
            origin: LispCharPos1::new(1),
            rows: 0,
            // GNU window_column_x (src/indent.c:2176-2186): 15 canonical
            // columns at an 18-px cell is to_x = 270.
            goal_x: FrameColumnWidth::new(18).goal_x(15.0),
            start_x: None,
            column_width_px: FrameColumnWidth::new(18),
        },
        accessible,
        LineWrap::Truncate,
    )
    .settled()
    .expect("pixel goal motion must settle");
    assert_eq!(motion.target.as_i64(), 3);
}
