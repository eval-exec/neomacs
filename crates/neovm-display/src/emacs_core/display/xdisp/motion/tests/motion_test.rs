//! Unit tests for the row lookup display motion answers from.

use super::*;

use crate::test_utils::motion_test_upper_layer_helpers::{eob_overlay_snapshot, row};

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
            goal_column: None,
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
