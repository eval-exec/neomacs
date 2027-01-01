//! The walker's synchronization test (`EditSyncStop::reached_at`) and the
//! placement of the synchronized rows (`EditSyncPlan::install`).

use super::*;
use neomacs_display_protocol::frame_glyphs::GlyphRowRole;

fn row(start: usize, y: f32) -> MatrixRow {
    let mut row = GlyphRow::new(GlyphRowRole::Text);
    row.enabled = true;
    row.start_charpos = start;
    row.end_charpos = start + 5;
    row.pixel_y = y;
    row.height_px = 10.0;
    MatrixRow::new(row)
}

/// Three rows below an edit, at old indices 5..8 and y 50..80, whose first
/// row starts at 100 after the edit.
fn plan() -> EditSyncPlan {
    EditSyncPlan {
        stop_charpos: 100,
        first_unchanged_index: 5,
        first_unchanged_y: 50.0,
        rows: CandidateRows::ready(vec![
            (5, row(100, 50.0)),
            (6, row(106, 60.0)),
            (7, row(112, 70.0)),
        ]),
        row_snapshots: Vec::new(),
        points: Vec::new(),
        point_rows: None,
        display_strings: Default::default(),
    }
}

#[test]
fn the_walk_synchronizes_only_at_the_exact_stop_position() {
    let stop = plan().stop();
    assert!(stop.reached_at(LayoutCharPos0::new(99), 50.0, 5).is_none());
    assert!(stop.reached_at(LayoutCharPos0::new(101), 50.0, 5).is_none());
    assert_eq!(
        stop.reached_at(LayoutCharPos0::new(100), 60.0, 6),
        Some(EditSyncReached {
            display_row_index: 6,
            y: 60.0
        })
    );
}

#[test]
fn rows_that_would_move_up_are_left_to_the_walk() {
    let stop = plan().stop();
    assert!(stop.reached_at(LayoutCharPos0::new(100), 40.0, 4).is_none());
    // Rows keeping their place synchronize.
    assert!(stop.reached_at(LayoutCharPos0::new(100), 50.0, 5).is_some());
}

#[test]
fn installing_moves_every_row_and_drops_what_falls_off() {
    let placed = plan().install(
        EditSyncReached {
            display_row_index: 6,
            y: 60.0,
        },
        80.0,
        usize::MAX,
    );
    assert_eq!(placed.dy, 10.0);
    let placed_rows: Vec<(usize, f32)> = placed
        .rows
        .iter()
        .map(|(index, row)| (*index, row.pixel_y))
        .collect();
    assert_eq!(placed_rows, vec![(6, 60.0), (7, 70.0)]);
}

#[test]
fn installing_in_place_keeps_the_shared_rows() {
    let plan = plan();
    let original = plan.rows.placement_rows()[0].1.clone();
    let placed = plan.install(
        EditSyncReached {
            display_row_index: 5,
            y: 50.0,
        },
        80.0,
        usize::MAX,
    );
    assert_eq!(placed.dy, 0.0);
    assert!(std::ptr::eq(placed.rows[0].1.as_ref(), original.as_ref()));
    assert_eq!(placed.rows.len(), 3);
}

#[test]
fn installing_respects_the_chrome_index_limit() {
    let placed = plan().install(
        EditSyncReached {
            display_row_index: 6,
            y: 60.0,
        },
        f32::INFINITY,
        8,
    );
    let indices: Vec<usize> = placed.rows.iter().map(|(index, _)| *index).collect();
    assert_eq!(indices, vec![6, 7]);
}

struct StillGuard;

impl StillGuard {
    fn on() -> Self {
        set_edit_sync_still_for_test(Some(true));
        Self
    }
}

impl Drop for StillGuard {
    fn drop(&mut self) {
        set_edit_sync_still_for_test(None);
    }
}

fn populated_plan() -> EditSyncPlan {
    let mut plan = plan();
    plan.row_snapshots = plan
        .rows
        .placement_rows()
        .iter()
        .map(|(index, row)| DisplayRowSnapshot {
            row: *index as i64,
            y: row.pixel_y as i64,
            height: 10,
            start_buffer_pos: Some(LispCharPos1::from_one_based_usize(row.start_charpos + 1)),
            end_buffer_pos: Some(LispCharPos1::from_one_based_usize(row.end_charpos + 1)),
            end_x: 20,
            end_col: 2,
            ..DisplayRowSnapshot::default()
        })
        .collect();
    plan.points = plan
        .rows
        .placement_rows()
        .iter()
        .flat_map(|(index, row)| {
            (0..2).map(move |col| DisplayPointSnapshot {
                buffer_pos: LispCharPos1::from_one_based_usize(row.start_charpos + col + 1),
                role: neovm_core::window::DisplayPointRole::Glyph,
                x: col as i64 * 10,
                y: row.pixel_y as i64,
                width: 10,
                height: 10,
                row: *index as i64,
                col: col as i64,
            })
        })
        .collect();
    plan.point_rows = Some(neovm_core::window::DisplayPointRows::from_points(
        plan.points.clone(),
    ));
    plan
}

#[test]
fn still_installation_keeps_geometry_storage_and_snapshot_answers() {
    let _still = StillGuard::on();
    let plan = populated_plan();
    let original = plan.clone();
    let row_storage = plan.rows.placement_rows().as_ptr();
    let snapshot_storage = plan.row_snapshots.as_ptr();
    let point_storage = plan.points.as_ptr();
    let point_row_storage = plan.point_rows.as_ref().unwrap().rows.as_ptr();
    let placed = plan.install(
        EditSyncReached {
            display_row_index: 5,
            y: 50.0,
        },
        80.0,
        usize::MAX,
    );
    assert_eq!(placed.dy, 0.0);
    assert_eq!(placed.rows.as_ptr(), row_storage);
    assert_eq!(placed.row_snapshots.as_ptr(), snapshot_storage);
    assert_eq!(placed.points.as_ptr(), point_storage);
    assert_eq!(
        placed.point_rows.as_ref().unwrap().rows.as_ptr(),
        point_row_storage
    );
    for ((index, row), (old_index, old_row)) in
        placed.rows.iter().zip(original.rows.placement_rows())
    {
        assert_eq!(index, old_index);
        assert!(std::ptr::eq(row.as_ref(), old_row.as_ref()));
    }
    assert_eq!(placed.row_snapshots, original.row_snapshots);
    assert_eq!(placed.points, original.points);
    assert_eq!(placed.point_rows, original.point_rows);
}

#[test]
fn still_installation_clips_geometry_at_the_exact_visible_bottom() {
    let _still = StillGuard::on();
    let original = populated_plan();
    for (bottom, kept) in [(70.5, 2), (75.0, 3)] {
        let placed = original.clone().install(
            EditSyncReached {
                display_row_index: 5,
                y: 50.0,
            },
            bottom,
            usize::MAX,
        );
        assert_eq!(placed.rows.len(), kept);
        assert_eq!(placed.row_snapshots, original.row_snapshots[..kept]);
        assert_eq!(placed.points, original.points[..kept * 2]);
        let rows = placed.point_rows.as_ref().unwrap();
        assert_eq!(rows.rows.len(), kept);
        assert_eq!(rows.iter_points().collect::<Vec<_>>(), placed.points);
        assert_eq!(
            rows.rows.iter().map(|row| row.row()).collect::<Vec<_>>(),
            (5..5 + kept as i64).collect::<Vec<_>>()
        );
    }
}

#[test]
fn still_installation_clips_geometry_at_the_chrome_index() {
    let _still = StillGuard::on();
    let original = populated_plan();
    let placed = original.clone().install(
        EditSyncReached {
            display_row_index: 5,
            y: 50.0,
        },
        f32::INFINITY,
        7,
    );
    assert_eq!(placed.rows.len(), 2);
    assert_eq!(placed.row_snapshots, original.row_snapshots[..2]);
    assert_eq!(placed.points, original.points[..4]);
    let rows = placed.point_rows.as_ref().unwrap();
    assert_eq!(rows.rows.len(), 2);
    assert_eq!(rows.iter_points().collect::<Vec<_>>(), placed.points);
    assert_eq!(
        rows.rows.iter().map(|row| row.row()).collect::<Vec<_>>(),
        vec![5, 6]
    );
}

#[test]
fn still_installation_remaps_row_indices_even_when_y_stays_fixed() {
    let _still = StillGuard::on();
    let mut original = populated_plan();
    let placed = original.clone().install(
        EditSyncReached {
            display_row_index: 6,
            y: 50.0,
        },
        80.0,
        usize::MAX,
    );
    assert_eq!(placed.dy, 0.0);
    assert_eq!(
        placed
            .rows
            .iter()
            .map(|(index, _)| *index)
            .collect::<Vec<_>>(),
        vec![6, 7, 8]
    );
    for row in &mut original.row_snapshots {
        row.row += 1;
    }
    for point in &mut original.points {
        point.row += 1;
    }
    assert_eq!(placed.row_snapshots, original.row_snapshots);
    assert_eq!(placed.points, original.points);
    let rows = placed.point_rows.as_ref().unwrap();
    assert_eq!(rows.rows.len(), 3);
    assert_eq!(rows.iter_points().collect::<Vec<_>>(), placed.points);
    assert_eq!(
        rows.rows.iter().map(|row| row.row()).collect::<Vec<_>>(),
        vec![6, 7, 8]
    );
}

struct ShiftSkipGuard;

impl ShiftSkipGuard {
    fn set(enabled: bool) -> Self {
        set_shift_skip_for_test(Some(enabled));
        Self
    }
}

impl Drop for ShiftSkipGuard {
    fn drop(&mut self) {
        set_shift_skip_for_test(None);
    }
}

#[test]
fn zero_dy_shift_ledger_is_absent_only_with_the_new_gate() {
    // Matrix indices may still change independently of y. The installer must
    // keep remapping every position snapshot even when the ledger is absent.
    for new_index in [5, 6] {
        let original = populated_plan();
        let placed = original.clone().install(
            EditSyncReached {
                display_row_index: new_index,
                y: 50.0,
            },
            80.0,
            usize::MAX,
        );
        let indices: Vec<usize> = (new_index..new_index + 3).collect();
        {
            let _off = ShiftSkipGuard::set(false);
            assert_eq!(placed.shift_ledger(), Some((indices.clone(), 0.0)));
        }
        let _on = ShiftSkipGuard::set(true);
        assert!(placed.shift_ledger().is_none());
        assert_eq!(
            placed
                .rows
                .iter()
                .map(|(index, _)| *index)
                .collect::<Vec<_>>(),
            indices
        );
        let delta = new_index as i64 - 5;
        let mut expected_snapshots = original.row_snapshots;
        let mut expected_points = original.points;
        for row in &mut expected_snapshots {
            row.row += delta;
        }
        for point in &mut expected_points {
            point.row += delta;
        }
        assert_eq!(placed.row_snapshots, expected_snapshots);
        assert_eq!(placed.points, expected_points);
        assert_eq!(placed.rows[2].1.pixel_y, 70.0);
        let point_rows = placed.point_rows.unwrap();
        assert_eq!(point_rows.iter_points().collect::<Vec<_>>(), placed.points);
        assert_eq!(
            point_rows
                .rows
                .iter()
                .map(|row| row.row())
                .collect::<Vec<_>>(),
            (new_index as i64..new_index as i64 + 3).collect::<Vec<_>>()
        );
    }
}

#[test]
fn nonzero_dy_shift_ledger_retains_every_kept_row_index() {
    let _on = ShiftSkipGuard::set(true);
    let original = populated_plan();
    let placed = original.clone().install(
        EditSyncReached {
            display_row_index: 6,
            y: 60.0,
        },
        80.0,
        usize::MAX,
    );
    assert_eq!(placed.shift_ledger(), Some((vec![6, 7], 10.0)));
    assert_eq!(
        placed
            .rows
            .iter()
            .map(|(index, row)| (*index, row.pixel_y))
            .collect::<Vec<_>>(),
        vec![(6, 60.0), (7, 70.0)]
    );
    let mut expected_snapshots = original.row_snapshots[..2].to_vec();
    let mut expected_points = original.points[..4].to_vec();
    for row in &mut expected_snapshots {
        row.row += 1;
        row.y += 10;
    }
    for point in &mut expected_points {
        point.row += 1;
        point.y += 10;
    }
    assert_eq!(placed.row_snapshots, expected_snapshots);
    assert_eq!(placed.points, expected_points);
    let point_rows = placed.point_rows.unwrap();
    assert_eq!(point_rows.iter_points().collect::<Vec<_>>(), placed.points);
    assert_eq!(
        point_rows
            .rows
            .iter()
            .map(|row| row.row())
            .collect::<Vec<_>>(),
        vec![6, 7]
    );
}

#[test]
fn edit_sync_refuses_vertical_shift_for_window_fitted_video_rows() {
    use neomacs_display_protocol::glyph_matrix::{Glyph, GlyphArea, GlyphType};
    use neomacs_display_protocol::types::{FaceId, VideoId};

    let mut plan = populated_plan();
    let mut video_row = GlyphRow::clone(&plan.rows.face_rows().next().unwrap());
    let mut glyph = Glyph::char(' ', FaceId::default(), 100);
    glyph.glyph_type = GlyphType::Video {
        fit_window: true,
        video_id: VideoId::new(7),
        width_cols: 40,
        opacity: 1.0,
    };
    glyph.pixel_width = 320.0;
    glyph.pixel_height = 80.0;
    video_row.glyphs[GlyphArea::Text.index()].push(glyph);
    plan.rows = CandidateRows::ready(vec![(5, MatrixRow::new(video_row))]);
    let stop = plan.stop();

    // Unshifted (dy == 0) still synchronizes cleanly.
    assert!(stop.reached_at(LayoutCharPos0::new(100), 50.0, 5).is_some());
    // Exact |dy| == 0.5 boundary (where installers apply shift_y) must bail.
    assert!(stop.reached_at(LayoutCharPos0::new(100), 50.5, 5).is_none());
    assert!(stop.reached_at(LayoutCharPos0::new(100), 49.5, 5).is_none());
    // Shifted downward (dy > 0.5) must bail so the walker recomputes fitted height.
    assert!(stop.reached_at(LayoutCharPos0::new(100), 66.0, 6).is_none());
    // Even a tiny subpixel shift (which can cross `(body_bottom - y).floor()`) must bail.
    assert!(
        stop.reached_at(LayoutCharPos0::new(100), 50.0005, 5)
            .is_none()
    );
    plan.first_unchanged_y = 49.8;
    let subpixel_stop = plan.stop();
    assert!(
        subpixel_stop
            .reached_at(LayoutCharPos0::new(100), 50.05, 5)
            .is_none()
    );
}

#[cfg(test)]
#[path = "edit_sync_dense_index_install_test.rs"]
mod dense_index_install_tests;
