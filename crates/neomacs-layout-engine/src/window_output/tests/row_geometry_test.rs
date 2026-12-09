use super::*;
use crate::window_output::DisplayRowTerminatorCell;

#[test]
fn unfinished_row_moves_to_worker_with_rewind_and_terminator_state() {
    fn require_send_sync<T: Send + Sync + 'static>() {}
    require_send_sync::<WindowRowGeometry>();
    let mut geometry = WindowRowGeometry::new(2, 8.0, 12.0);
    geometry.begin_current_row_progress(Some(0), 2, 0, 8, 0);
    geometry.note_row_walk_start(LispCharPos1::new(1));
    geometry.push_text_display_point(LispCharPos1::new(2), 16.0, 20.0, 8.0, 16.0, 0, 1);
    geometry.update_current_row_progress(2, 2, 8, 16);
    let checkpoint = geometry.display_point_len();
    let (first, last) = geometry.current_row_display_positions();
    // A rejected wrap candidate must not survive the handoff.
    geometry.push_text_display_point(LispCharPos1::new(99), 24.0, 20.0, 8.0, 16.0, 0, 2);
    geometry.truncate_display_points(checkpoint);
    geometry.restore_current_row_display_positions(first, last);
    geometry.note_row_terminator(DisplayRowTerminator::new(
        LispCharPos1::new(3),
        DisplayRowTerminatorCell::new(8.0, 16.0),
    ));
    geometry.note_display_string_wrap(LispCharPos1::new(3));
    let prepared = std::thread::spawn(move || {
        geometry.push_text_row(DisplayTextRowMetrics {
            y: 20.0,
            height: 19.0,
            ascent: 12.0,
            line_spacing: 3.0,
        });
        assert_eq!(geometry.row_metrics()[0].height(), 19.0);
        assert_eq!(geometry.row_metrics()[0].ascent(), 12.0);
        geometry.finish(8)
    })
    .join()
    .unwrap();
    assert_eq!(prepared.rows.len(), 1);
    let row = &prepared.rows[0];
    // Preserve both the vertical advance and its trailing spacing across the
    // worker handoff; consumers must distinguish them when fitting the last row.
    assert_eq!((row.height, row.extra_line_spacing), (19, 3));
    assert_eq!(row.start_buffer_pos, Some(LispCharPos1::new(1)));
    assert_eq!(row.end_buffer_pos, Some(LispCharPos1::new(3)));
    assert_eq!(row.end_source, DisplayRowEndSource::DisplayStringWrap);
    assert_eq!((row.row, row.y, row.end_x, row.end_col), (2, 8, 16, 2));
    let points = prepared
        .point_rows
        .as_ref()
        .map(|rows| rows.iter_points().collect::<Vec<_>>())
        .unwrap_or_else(|| prepared.points.clone());
    assert_eq!(points.len(), 2);
    assert_eq!(points[0].buffer_pos, LispCharPos1::new(2));
    assert_eq!(points[1].buffer_pos, LispCharPos1::new(3));
    assert_eq!((points[1].x, points[1].width), (16, 8));
    assert_eq!(prepared.body_rows.len(), 1);
    assert_eq!(prepared.body_rows[0].body_row, 0);
    assert_eq!(prepared.body_rows[0].body_y, 0);
}

#[test]
fn has_covered_target_admits_one_continuation_row_past_wrap_boundary_gap() {
    let mut geometry = WindowRowGeometry::new(0, 0.0, 0.0);
    let wrap_gap = LispCharPos1::new(80);
    let cont_start = LispCharPos1::new(81);

    // Row 0 covers 1..=79 and stops before the zero-glyph wrap-boundary gap at 80.
    geometry.begin_current_row_progress_with_walk_start(
        Some(0),
        0,
        0,
        0,
        0,
        Some(LispCharPos1::new(1)),
    );
    geometry.push_text_display_point(LispCharPos1::new(79), 0.0, 0.0, 8.0, 16.0, 0, 78);
    assert!(
        !geometry.has_covered_target(wrap_gap),
        "live row ending before wrap gap must NOT count as covering target"
    );
    geometry.push_text_row(DisplayTextRowMetrics {
        y: 0.0,
        height: 16.0,
        ascent: 12.0,
        line_spacing: 0.0,
    });
    assert!(
        !geometry.has_covered_target(wrap_gap),
        "finished row ending at 79 must leave wrap-gap target 80 uncovered so continuation row 1 is admitted"
    );

    // Continuation row 1 begins at 81 (> 80): `walk_start > target` immediately
    // marks target 80 covered so the walk stops after row 1 (at most one extra row).
    geometry.begin_current_row_progress_with_walk_start(Some(1), 1, 0, 16, 0, Some(cont_start));
    assert!(
        geometry.has_covered_target(wrap_gap),
        "continuation row starting past wrap gap must mark target covered even before glyphs"
    );
    geometry.push_text_display_point(cont_start, 0.0, 16.0, 8.0, 16.0, 1, 0);
    geometry.push_text_row(DisplayTextRowMetrics {
        y: 16.0,
        height: 16.0,
        ascent: 12.0,
        line_spacing: 0.0,
    });
    assert!(
        geometry.has_covered_target(wrap_gap),
        "finished continuation row starting past wrap gap must keep target covered"
    );

    // Right-truncated row explicitly covering target via `truncated_end_buffer_pos`.
    let mut trunc_geometry = WindowRowGeometry::new(0, 0.0, 0.0);
    trunc_geometry.begin_current_row_progress(Some(0), 0, 0, 0, 0);
    trunc_geometry.note_row_walk_start(LispCharPos1::new(1));
    trunc_geometry.push_text_display_point(LispCharPos1::new(79), 0.0, 0.0, 8.0, 16.0, 0, 78);
    trunc_geometry.note_truncated_end(LispCharPos1::new(90));
    assert!(
        trunc_geometry.has_covered_target(wrap_gap),
        "right-truncated row reaching past target must count as covered"
    );
}
