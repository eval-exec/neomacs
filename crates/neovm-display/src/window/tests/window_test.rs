#[cfg(test)]
#[path = "attempt_freshness_span_test.rs"]
mod attempt_freshness_span_test;

use super::*;
use crate::window::DisplayFrameTestExt;
use crate::window::display::WindowDisplayContextExt;
use crate::window::geometry::DisplayGeometryExt;
use crate::window::{DisplayFrameExt, DisplayFrameManagerExt};
use neomacs_display_protocol::TransitionDirection;
use neovm_edit::buffer::{CharLen, EmacsByteLen};
use neovm_value::display_vocab::SourcePreloadWindowRetirementRefusal;
use neovm_value::display_vocab::WindowSystemKind;
use neovm_value::gc_trace::GcTrace;
use neovm_value::heap_types::byte_positions::EmacsBytePos;
use std::sync::Arc;

#[cfg(test)]
#[path = "point_rows_query_test.rs"]
mod point_rows_query_test;

#[test]
fn layout_variable_enum_covers_the_display_dirty_registry() {
    crate::test_utils::init_test_tracing();
    use neovm_edit::buffer::buffer::variable_affects_display_by_sym_id;
    use strum::VariantArray;

    // Every `WindowLayoutVariable` read by layout must be explicitly classified
    // by `invalidates_display_cache()`, and `variable_affects_display_by_sym_id`
    // must match it 1-for-1 (single source of truth).
    let eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    for &var in WindowLayoutVariable::VARIANTS {
        let id = var.sym_id();
        assert_eq!(
            variable_affects_display_by_sym_id(id),
            var.invalidates_display_cache(),
            "WindowLayoutVariable::{var:?} ({:?}) must match variable_affects_display_by_sym_id",
            var.name(),
        );
        assert_eq!(
            eval.obarray().is_display_affecting_id(id),
            var.invalidates_display_cache(),
            "WindowLayoutVariable::{var:?} ({:?}) must match obarray display_affecting bit",
            var.name(),
        );
        if var.invalidates_display_cache() {
            assert!(
                eval.runtime_binding_has_projection(id),
                "display-invalidating WindowLayoutVariable::{var:?} must be in runtime_projection_mask",
            );
        }
    }
    // Pin the S1 layout-read variables that were previously missing from hand lists.
    for var in [
        WindowLayoutVariable::LargeHscrollThreshold,
        WindowLayoutVariable::FillColumn,
        WindowLayoutVariable::NeomacsVisualCursors,
        WindowLayoutVariable::NeomacsCursorEffect,
    ] {
        assert!(
            var.invalidates_display_cache(),
            "WindowLayoutVariable::{var:?} is read by layout and must invalidate display caches",
        );
    }
    // GNU Emacs 31.1 (`src/xdisp.c:3411,33856-33886`, `lisp/indent.el:680-690`)
    // never reads `tab-stop-list` during display; it is purely for editing
    // commands (`tab-to-tab-stop`) and must not invalidate display caches.
    let tab_stop_list_id = neovm_value::intern::intern("tab-stop-list");
    assert!(!variable_affects_display_by_sym_id(tab_stop_list_id));
    assert!(!eval.obarray().is_display_affecting_id(tab_stop_list_id));
}

#[test]
fn measured_suffix_reindexes_end_record_without_changing_source_offsets() {
    let original = WindowEndRecord::from_positions(
        LispCharPos1::new(200),
        EmacsBytePos::new(340),
        LispCharPos1::new(150),
        EmacsBytePos::new(225),
        MatrixRow0::new(8),
    );
    let suffix_end = original.with_matrix_row(MatrixRow0::new(3));
    assert_eq!(suffix_end.char_offset_from_z(), CharLen::new(50));
    assert_eq!(suffix_end.byte_offset_from_z(), EmacsByteLen::new(115));
    assert_eq!(
        suffix_end.charpos_from_z(LispCharPos1::new(200)),
        LispCharPos1::new(150)
    );
    assert_eq!(
        suffix_end.bytepos_from_z(EmacsBytePos::new(340)),
        EmacsBytePos::new(225)
    );
    assert_eq!(suffix_end.matrix_row(), MatrixRow0::new(3));
    assert_eq!(original.matrix_row(), MatrixRow0::new(8));
}

#[test]
fn window_end_state_preserves_one_atomic_record_across_invalidation() {
    crate::test_utils::init_test_tracing();
    let mut window = Window::new_leaf(WindowId(11), BufferId(1), Rect::new(0.0, 0.0, 800.0, 600.0));

    assert_eq!(window.window_end_state(), Some(WindowEndState::Unrecorded));

    window.set_window_end_from_positions(
        LispCharPos1::new(200),
        EmacsBytePos::new(240),
        LispCharPos1::new(150),
        EmacsBytePos::new(175),
        3,
    );

    let Some(WindowEndState::Current(record)) = window.window_end_state() else {
        panic!("completed redisplay should publish one current window-end record");
    };
    assert_eq!(record.char_offset_from_z(), CharLen::new(50));
    assert_eq!(record.byte_offset_from_z(), EmacsByteLen::new(65));
    assert_eq!(record.matrix_row(), MatrixRow0::new(3));

    window.invalidate_display_state();

    let Some(WindowEndState::Stale(record)) = window.window_end_state() else {
        panic!("invalidation should preserve the last presented record as stale");
    };
    assert_eq!(record.char_offset_from_z(), CharLen::new(50));
    assert_eq!(record.byte_offset_from_z(), EmacsByteLen::new(65));
    assert_eq!(record.matrix_row(), MatrixRow0::new(3));
    assert_eq!(
        window.window_end_charpos(LispCharPos1::new(200)),
        Some(LispCharPos1::new(150)),
        "UPDATE=nil semantics retain the last recorded offset"
    );
}

#[test]
fn prepared_presentation_publishes_one_atomic_window_redisplay_output() {
    crate::test_utils::init_test_tracing();
    use super::geometry::PresentationId;
    let mut frames = FrameManager::new();
    let frame_id = frames.create_frame("atomic-window-output", 800, 600, BufferId(1));
    let frame = frames.get_mut(frame_id).expect("frame");
    let window_id = frame.selected_window;
    let first_end = WindowEndRecord::from_positions(
        LispCharPos1::new(300),
        EmacsBytePos::new(360),
        LispCharPos1::new(120),
        EmacsBytePos::new(150),
        MatrixRow0::new(8),
    );
    let first_cursor = WindowCursorPos {
        x: 24,
        y: 32,
        row: 2,
        col: 3,
    };
    let first_snapshot = WindowDisplaySnapshot {
        point_rows: None,
        window_id,
        window_end_record: Some(first_end),
        logical_cursor: Some(first_cursor),
        rows: vec![DisplayRowSnapshot {
            row: 0,
            start_buffer_pos: Some(LispCharPos1::new(10)),
            end_buffer_pos: Some(LispCharPos1::new(119)),
            ..DisplayRowSnapshot::default()
        }],
        ..WindowDisplaySnapshot::default()
    };

    frame
        .prepare_live_window_presentation(PresentationId::new(41), vec![first_snapshot])
        .expect("prepare first output");
    let first = frame
        .find_window(window_id)
        .expect("window")
        .redisplay_output()
        .expect("atomic output");
    assert_eq!(first.generation(), PresentationId::new(41));
    assert_eq!(first.window_end(), first_end);
    assert_eq!(
        first.visible_span(),
        Some(WindowVisibleBufferSpan::new(
            LispCharPos1::new(10),
            LispCharPos1::new(119)
        ))
    );
    assert_eq!(first.logical_cursor(), Some(first_cursor));

    let second_end = WindowEndRecord::from_positions(
        LispCharPos1::new(300),
        EmacsBytePos::new(360),
        LispCharPos1::new(180),
        EmacsBytePos::new(220),
        MatrixRow0::new(11),
    );
    let second_snapshot = WindowDisplaySnapshot {
        point_rows: None,
        window_id,
        window_end_record: Some(second_end),
        rows: vec![DisplayRowSnapshot {
            row: 0,
            start_buffer_pos: Some(LispCharPos1::new(70)),
            end_buffer_pos: Some(LispCharPos1::new(179)),
            ..DisplayRowSnapshot::default()
        }],
        ..WindowDisplaySnapshot::default()
    };
    frame
        .prepare_live_window_presentation(PresentationId::new(42), vec![second_snapshot])
        .expect("prepare second output");
    let second = frame
        .find_window(window_id)
        .expect("window")
        .redisplay_output()
        .expect("replacement output");
    assert_eq!(second.generation(), PresentationId::new(42));
    assert_eq!(second.window_end(), second_end);
    assert_eq!(
        second.visible_span(),
        Some(WindowVisibleBufferSpan::new(
            LispCharPos1::new(70),
            LispCharPos1::new(179)
        ))
    );
    assert_eq!(second.logical_cursor(), None);
}

#[test]
fn snapshot_window_geometry_keeps_pixel_spaces_and_cell_origin_distinct() {
    crate::test_utils::init_test_tracing();
    use super::geometry::{PresentationGeometry, PresentationId};
    use neomacs_display_protocol::types::Rect as TransportRect;
    use neovm_eval::emacs_core::eval::data::window_state::{Column, Line};

    let mut window = Window::new_leaf(
        WindowId(11),
        BufferId(1),
        Rect::new(144.0, 24.0, 1831.0, 1172.0),
    );
    window.set_left_col(18);
    window.set_top_line(2);
    let snapshot = WindowDisplaySnapshot {
        point_rows: None,
        window_id: WindowId(11),
        cell_origin: super::geometry::CellOrigin::new(18, 2),
        regions: PresentedWindowRegions {
            outer: TransportRect::new(144.0, 24.0, 1831.0, 1172.0),
            text_body: TransportRect::new(168.0, 41.0, 1807.0, 1138.0),
            ..PresentedWindowRegions::default()
        },
        regions_materialized: true,
        // Deliberately stale compatibility scalars: typed geometry must use
        // the explicit regions above instead.
        text_area_left_offset: 999,
        header_line_height: 88,
        tab_line_height: 99,
        points: vec![DisplayPointSnapshot {
            role: DisplayPointRole::Glyph,
            buffer_pos: LispCharPos1::ONE,
            x: 475,
            y: 340,
            width: 7,
            height: 17,
            row: 20,
            col: 66,
        }],
        body_rows: vec![PresentedBodyRowSnapshot {
            output_row: 20,
            body_row: 18,
            body_y: 323,
        }],
        ..WindowDisplaySnapshot::default()
    };

    // The published view must not reread mutable live geometry.
    window.set_bounds(Rect::new(999.0, 999.0, 1.0, 1.0));
    window.set_left_col(99);
    window.set_top_line(99);
    let presented = PresentationGeometry::new(FrameId(7), PresentationId::new(41), [snapshot])
        .expect("valid presented geometry");
    let geometry = presented
        .resolve(super::geometry::WindowGeometryQuery::new(
            PresentationId::new(41),
            window.id(),
        ))
        .expect("valid presented geometry");
    assert_eq!(geometry.presentation(), PresentationId::new(41));
    assert_eq!(geometry.cell_origin().column(), Column::new(18));
    assert_eq!(geometry.cell_origin().line(), Line::new(2));

    let body_origin_in_window = geometry.text_body_origin_in_window();
    assert_eq!(body_origin_in_window.x().get(), 24.0);
    assert_eq!(body_origin_in_window.y().get(), 17.0);

    let body_origin = geometry
        .text_body_origin_in_frame()
        .expect("body origin composes into frame space");
    assert_eq!(body_origin.x().get(), 168.0);
    assert_eq!(body_origin.y().get(), 41.0);

    let point = geometry
        .point_for_buffer_pos(LispCharPos1::ONE)
        .expect("valid snapshot geometry")
        .expect("visible point");
    let body_point = point.in_text_body();
    assert_eq!(body_point.x().get(), 475.0);
    assert_eq!(body_point.y().get(), 323.0);

    let frame_point = point.in_frame();
    assert_eq!(frame_point.frame(), FrameId(7));
    assert_eq!(frame_point.x().get(), 643.0);
    assert_eq!(frame_point.y().get(), 364.0);
}

#[test]
fn presented_coordinate_queries_cover_the_full_mixed_font_row() {
    use super::geometry::{PresentationGeometry, PresentationId, WindowCoordinateQuery};
    use neomacs_display_protocol::types::Rect as TransportRect;
    let presentation = PresentationId::new(1);
    let window = WindowId(1);
    // Short glyphs still own the full line's hit area. The first row is
    // partially scrolled, with only its extra descent/spacing visible.
    for vscroll in [0, 29] {
        let snapshot = WindowDisplaySnapshot {
            point_rows: None,
            window_id: window,
            regions: PresentedWindowRegions {
                outer: TransportRect::new(0.0, 0.0, 800.0, 600.0),
                text_body: TransportRect::new(0.0, 0.0, 800.0, 600.0),
                ..PresentedWindowRegions::default()
            },
            regions_materialized: true,
            rows: vec![DisplayRowSnapshot {
                row: 0,
                y: -vscroll,
                height: 35,
                start_buffer_pos: Some(LispCharPos1::ONE),
                end_buffer_pos: Some(LispCharPos1::new(3)),
                ..DisplayRowSnapshot::default()
            }],
            body_rows: vec![PresentedBodyRowSnapshot {
                output_row: 0,
                body_row: 0,
                body_y: -vscroll,
            }],
            points: vec![
                DisplayPointSnapshot {
                    role: DisplayPointRole::Glyph,
                    buffer_pos: LispCharPos1::ONE,
                    x: 0,
                    y: -vscroll,
                    width: 10,
                    height: 12,
                    row: 0,
                    col: 0,
                },
                DisplayPointSnapshot {
                    role: DisplayPointRole::Glyph,
                    buffer_pos: LispCharPos1::new(2),
                    x: 10,
                    y: -vscroll,
                    width: 20,
                    height: 29,
                    row: 0,
                    col: 1,
                },
            ],
            ..WindowDisplaySnapshot::default()
        };
        let geometry = PresentationGeometry::new(FrameId(1), presentation, [snapshot]).unwrap();
        for y in 0..35 - vscroll {
            for (x, expected, glyph_height) in [(0, 1, 12.0), (15, 2, 29.0)] {
                let point = geometry
                    .resolve(WindowCoordinateQuery::in_text_body(
                        presentation,
                        window,
                        x,
                        y,
                    ))
                    .unwrap_or_else(|error| panic!("vscroll={vscroll}, ({x},{y}): {error:?}"));
                assert_eq!(
                    point.buffer_pos(),
                    LispCharPos1::new(expected),
                    "vscroll={vscroll}, ({x},{y}) selected another font's glyph"
                );
                assert_eq!(point.height().get(), glyph_height);
            }
        }
    }
}

#[test]
fn sealed_geometry_queries_reject_stale_presentations_and_use_explicit_regions() {
    use super::geometry::{
        GeometryQueryError, PresentationGeometry, PresentationId, WindowCoordinateQuery,
        WindowGeometryQuery,
    };
    use neomacs_display_protocol::types::Rect as TransportRect;

    let frame_point = |x, y| {
        neomacs_display_protocol::PresentedFramePoint::from_px(x as f32, y as f32)
            .expect("valid frame point")
    };

    let window_id = WindowId(11);
    let presentation = PresentationId::new(41);
    let publication = PresentationGeometry::new(
        FrameId(7),
        presentation,
        [WindowDisplaySnapshot {
            point_rows: None,
            window_id,
            regions: PresentedWindowRegions {
                outer: TransportRect::new(144.0, 24.0, 800.0, 600.0),
                text_body: TransportRect::new(180.0, 60.0, 700.0, 520.0),
                left_scroll_bar: Some(TransportRect::new(144.0, 60.0, 12.0, 520.0)),
                ..PresentedWindowRegions::default()
            },
            regions_materialized: true,
            text_area_left_offset: 999,
            header_line_height: 88,
            tab_line_height: 99,
            points: vec![DisplayPointSnapshot {
                role: DisplayPointRole::Glyph,
                buffer_pos: LispCharPos1::ONE,
                x: 10,
                y: 999,
                width: 7,
                height: 17,
                row: 8,
                col: 3,
            }],
            body_rows: vec![PresentedBodyRowSnapshot {
                output_row: 8,
                body_row: 2,
                body_y: 20,
            }],
            ..WindowDisplaySnapshot::default()
        }],
    )
    .expect("valid presented geometry");

    let error = publication
        .resolve(WindowGeometryQuery::new(PresentationId::new(40), window_id))
        .expect_err("stale presentation must not resolve");
    assert_eq!(
        error,
        GeometryQueryError::StalePresentation {
            requested: PresentationId::new(40),
            available: presentation,
        }
    );
    assert_eq!(
        publication
            .resolve(WindowCoordinateQuery::in_frame(
                presentation,
                WindowId(99),
                frame_point(190, 80),
            ))
            .expect_err("unknown window must not resolve"),
        GeometryQueryError::MissingWindow(WindowId(99))
    );

    let skipped = PresentationGeometry::new(
        FrameId(7),
        PresentationId::new(42),
        [WindowDisplaySnapshot {
            point_rows: None,
            window_id,
            regions: PresentedWindowRegions {
                outer: TransportRect::new(144.0, 24.0, 800.0, 600.0),
                ..PresentedWindowRegions::default()
            },
            regions_materialized: false,
            ..WindowDisplaySnapshot::default()
        }],
    )
    .expect("valid skipped window publication");
    assert_eq!(
        skipped
            .resolve(WindowCoordinateQuery::in_frame(
                PresentationId::new(42),
                window_id,
                frame_point(190, 80),
            ))
            .expect_err("coordinate query requires materialized geometry"),
        GeometryQueryError::MissingMaterializedGeometry(window_id)
    );

    for query in [
        WindowCoordinateQuery::in_text_body(presentation, window_id, 10, 56),
        WindowCoordinateQuery::in_whole_window(presentation, window_id, 46, 56),
        WindowCoordinateQuery::in_frame(presentation, window_id, frame_point(190, 80)),
    ] {
        let point = publication.resolve(query).expect("visible coordinate");
        assert_eq!(point.buffer_pos(), LispCharPos1::ONE);
        assert_eq!(point.in_text_body().x().get(), 10.0);
        assert_eq!(point.in_text_body().y().get(), 20.0);
    }

    let error = publication
        .resolve(WindowCoordinateQuery::in_frame(
            PresentationId::new(40),
            window_id,
            frame_point(190, 80),
        ))
        .expect_err("stale coordinate query must not resolve");
    assert_eq!(
        error,
        GeometryQueryError::StalePresentation {
            requested: PresentationId::new(40),
            available: presentation,
        }
    );
}

#[test]
fn prepare_activate_replaces_geometry_and_presentation_together() {
    crate::test_utils::init_test_tracing();
    use super::geometry::{PresentationId, PresentationPrepareError};

    let mut manager = FrameManager::new();
    let frame_id = manager.create_frame("F1", 800, 600, BufferId(1));
    let frame = manager.get_mut(frame_id).expect("frame");
    let window_id = frame.selected_window;

    frame
        .prepare_and_activate_display_presentation_for_test(
            PresentationId::new(41),
            vec![WindowDisplaySnapshot {
                point_rows: None,
                window_id,
                text_area_left_offset: 8,
                ..WindowDisplaySnapshot::default()
            }],
        )
        .expect("first presentation");
    assert_eq!(frame.active_presentation(), Some(PresentationId::new(41)));
    assert_eq!(
        frame
            .redisplay_snapshot(window_id)
            .expect("published snapshot")
            .text_area_left_offset,
        8
    );

    frame.remove_redisplay_snapshot(window_id);
    assert_eq!(frame.active_presentation(), Some(PresentationId::new(41)));
    assert!(frame.redisplay_snapshot(window_id).is_none());

    assert_eq!(
        frame.prepare_and_activate_display_presentation_for_test(
            PresentationId::new(41),
            Vec::new()
        ),
        Err(PresentationPrepareError::ReusedPresentation(
            PresentationId::new(41)
        ))
    );

    frame
        .prepare_and_activate_display_presentation_for_test(PresentationId::new(42), Vec::new())
        .expect("newer presentation");
    assert_eq!(frame.active_presentation(), Some(PresentationId::new(42)));
    assert!(frame.redisplay_snapshot(window_id).is_none());

    frame.replace_redisplay_cache_for_test(Vec::new());
    assert_eq!(frame.active_presentation(), Some(PresentationId::new(42)));
    assert!(frame.retire_display_presentation(PresentationId::new(42)));
    assert_eq!(frame.active_presentation(), None);
}

#[test]
fn prepared_display_presentation_does_not_replace_active_geometry() {
    crate::test_utils::init_test_tracing();
    use super::geometry::PresentationId;

    let mut manager = FrameManager::new();
    let frame_id = manager.create_frame("prepared-presentation", 800, 600, BufferId(1));
    let frame = manager.get_mut(frame_id).expect("frame");
    let window_id = frame.selected_window;

    frame
        .prepare_live_window_presentation(
            PresentationId::new(41),
            vec![WindowDisplaySnapshot {
                point_rows: None,
                window_id,
                text_area_left_offset: 8,
                ..WindowDisplaySnapshot::default()
            }],
        )
        .expect("prepare first presentation");
    assert_eq!(frame.active_presentation(), None);
    assert_eq!(
        frame
            .redisplay_snapshot(window_id)
            .expect("prepared redisplay cache")
            .text_area_left_offset,
        8
    );

    assert_eq!(
        frame
            .activate_display_presentation(PresentationId::new(41))
            .expect("activate first presentation"),
        None
    );
    assert_eq!(frame.active_presentation(), Some(PresentationId::new(41)));
    assert_eq!(
        frame
            .redisplay_snapshot(window_id)
            .expect("active snapshot")
            .text_area_left_offset,
        8
    );

    frame
        .prepare_live_window_presentation(
            PresentationId::new(42),
            vec![WindowDisplaySnapshot {
                point_rows: None,
                window_id,
                text_area_left_offset: 24,
                ..WindowDisplaySnapshot::default()
            }],
        )
        .expect("prepare replacement");
    assert_eq!(frame.active_presentation(), Some(PresentationId::new(41)));
    assert_eq!(
        frame
            .redisplay_snapshot(window_id)
            .expect("latest redisplay cache")
            .text_area_left_offset,
        24
    );
    assert_eq!(
        frame
            .active_presentation_geometry()
            .expect("old presentation remains active")
            .presentation(),
        PresentationId::new(41)
    );

    assert!(frame.discard_display_presentation(PresentationId::new(42)));
    assert_eq!(frame.active_presentation(), Some(PresentationId::new(41)));
}

#[test]
fn geometry_only_snapshot_is_interactive_but_not_live_redisplay_evidence() {
    crate::test_utils::init_test_tracing();
    use super::geometry::{PresentationId, PresentationPrepareError};

    let mut manager = FrameManager::new();
    let frame_id = manager.create_frame("temporary-echo-presentation", 800, 600, BufferId(1));
    let frame = manager.get_mut(frame_id).expect("frame");
    let window_id = frame.selected_window;

    frame
        .prepare_live_window_presentation(
            PresentationId::new(41),
            vec![WindowDisplaySnapshot {
                point_rows: None,
                window_id,
                text_area_left_offset: 8,
                ..WindowDisplaySnapshot::default()
            }],
        )
        .expect("prepare live presentation");
    frame
        .activate_display_presentation(PresentationId::new(41))
        .expect("activate live presentation");

    frame
        .prepare_display_presentation(
            PresentationId::new(42),
            vec![WindowPresentationSnapshot::geometry_only(
                WindowDisplaySnapshot {
                    point_rows: None,
                    window_id,
                    text_area_left_offset: 24,
                    ..WindowDisplaySnapshot::default()
                },
            )],
        )
        .expect("prepare temporary echo geometry");
    frame
        .activate_display_presentation(PresentationId::new(42))
        .expect("activate temporary echo geometry");

    assert_eq!(
        frame
            .active_window_presentation(window_id)
            .expect("interaction geometry keeps the temporary window")
            .display_snapshot()
            .text_area_left_offset,
        24
    );
    assert_eq!(
        frame
            .redisplay_snapshot(window_id)
            .expect("temporary geometry preserves prior live evidence")
            .text_area_left_offset,
        8
    );
    assert_eq!(
        frame.prepare_display_presentation(
            PresentationId::new(42),
            vec![WindowPresentationSnapshot::live(WindowDisplaySnapshot {
                point_rows: None,
                window_id,
                text_area_left_offset: 24,
                ..WindowDisplaySnapshot::default()
            },)],
        ),
        Err(PresentationPrepareError::ReusedPresentation(
            PresentationId::new(42)
        )),
        "an active identity cannot be reused with a different publication domain"
    );
}

#[test]
fn preparing_accepted_presentation_commits_live_window_output() {
    crate::test_utils::init_test_tracing();
    use super::geometry::PresentationId;

    let mut manager = FrameManager::new();
    let frame_id = manager.create_frame("accepted-output", 800, 600, BufferId(1));
    let frame = manager.get_mut(frame_id).expect("frame");
    let window_id = frame.selected_window;
    let logical_cursor = WindowCursorPos {
        x: 44,
        y: 29,
        row: 1,
        col: 8,
    };

    frame
        .prepare_live_window_presentation(
            PresentationId::new(41),
            vec![WindowDisplaySnapshot {
                point_rows: None,
                window_id,
                logical_cursor: Some(logical_cursor),
                rows: vec![DisplayRowSnapshot {
                    truncated_end_buffer_pos: None,
                    row: 1,
                    y: 29,
                    height: 16,
                    extra_line_spacing: 0,
                    start_x: 0,
                    start_col: 0,
                    end_x: 44,
                    end_col: 8,
                    start_buffer_pos: Some(neovm_edit::buffer::LispCharPos1::ONE),
                    end_buffer_pos: Some(neovm_edit::buffer::LispCharPos1::new(8)),
                    end_source: Default::default(),
                    leading_skip: Default::default(),
                    scrolled_start: None,
                    fringe: Default::default(),
                }],
                ..WindowDisplaySnapshot::default()
            }],
        )
        .expect("accepted presentation");

    let display = frame
        .find_window(window_id)
        .and_then(|window| window.display())
        .expect("window display state");
    assert_eq!(display.cursor, Some(logical_cursor));
    assert_eq!(display.output_cursor, Some(logical_cursor));
}

#[test]
fn discarded_snapshot_preserves_latest_completed_coordinate_queries() {
    use super::geometry::PresentationId;
    use neomacs_display_protocol::types::Rect as TransportRect;
    use neovm_eval::emacs_core::eval::Context;

    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let buffer_id = eval
        .buffer_manager()
        .current_buffer_id()
        .expect("scratch buffer");
    eval.buffer_manager_mut()
        .get_mut(buffer_id)
        .unwrap()
        .insert("ab\n");
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("snapshot-observer", 800, 600, buffer_id);
    eval.frame_manager_mut().select_frame(frame_id);
    let window_id = eval.frame_manager().get(frame_id).unwrap().selected_window;
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .unwrap()
        .set_window_system(Some(Value::symbol("x")));
    let snapshot = |position| WindowDisplaySnapshot {
        point_rows: None,
        window_id,
        regions_materialized: true,
        regions: PresentedWindowRegions {
            outer: TransportRect::new(0.0, 0.0, 800.0, 600.0),
            text_body: TransportRect::new(0.0, 0.0, 800.0, 600.0),
            ..Default::default()
        },
        points: vec![DisplayPointSnapshot {
            role: DisplayPointRole::Glyph,
            buffer_pos: LispCharPos1::new(position),
            x: 0,
            y: 0,
            width: 8,
            height: 16,
            row: 0,
            col: 0,
        }],
        body_rows: vec![PresentedBodyRowSnapshot {
            output_row: 0,
            body_row: 0,
            body_y: 0,
        }],
        rows: vec![DisplayRowSnapshot {
            row: 0,
            y: 0,
            height: 16,
            start_buffer_pos: Some(LispCharPos1::new(position)),
            end_buffer_pos: Some(LispCharPos1::new(position)),
            ..Default::default()
        }],
        ..Default::default()
    };
    let frame = eval.frame_manager_mut().get_mut(frame_id).unwrap();
    frame
        .prepare_live_window_presentation(PresentationId::new(41), vec![snapshot(1)])
        .unwrap();
    frame
        .activate_display_presentation(PresentationId::new(41))
        .unwrap();
    assert_eq!(
        eval.eval_str("(nth 1 (posn-at-x-y 0 0))").unwrap().as_int(),
        Some(1)
    );

    // Frame snapshots accept output, then discard the renderer ticket.
    let frame = eval.frame_manager_mut().get_mut(frame_id).unwrap();
    frame
        .prepare_live_window_presentation(PresentationId::new(42), vec![snapshot(2)])
        .unwrap();
    assert!(frame.discard_display_presentation(PresentationId::new(42)));
    assert_eq!(frame.active_presentation(), Some(PresentationId::new(41)));
    assert_eq!(
        eval.eval_str("(nth 1 (posn-at-x-y 0 0))")
            .expect("snapshot discard must preserve coordinate queries")
            .as_int(),
        Some(2)
    );
    assert_eq!(
        eval.frame_manager()
            .get(frame_id)
            .unwrap()
            .completed_presentation_geometry()
            .unwrap()
            .presentation(),
        PresentationId::new(42)
    );
}

#[test]
fn completed_geometry_survives_initial_snapshot_discard_and_renderer_retirement() {
    crate::test_utils::init_test_tracing();
    use super::geometry::PresentationId;

    let mut manager = FrameManager::new();
    let frame_id = manager.create_frame("snapshot-only", 800, 600, BufferId(1));
    let frame = manager.get_mut(frame_id).unwrap();
    frame
        .prepare_live_window_presentation(PresentationId::new(41), Vec::new())
        .unwrap();
    assert!(frame.discard_display_presentation(PresentationId::new(41)));
    assert_eq!(frame.active_presentation(), None);
    assert_eq!(
        frame
            .completed_presentation_geometry()
            .unwrap()
            .presentation(),
        PresentationId::new(41)
    );

    frame
        .prepare_live_window_presentation(PresentationId::new(42), Vec::new())
        .unwrap();
    frame
        .activate_display_presentation(PresentationId::new(42))
        .unwrap();
    assert!(frame.retire_display_presentation(PresentationId::new(42)));
    assert_eq!(frame.active_presentation_geometry(), None);
    assert_eq!(
        frame
            .completed_presentation_geometry()
            .unwrap()
            .presentation(),
        PresentationId::new(42)
    );
}

#[test]
fn completed_geometry_releases_superseded_discarded_snapshots() {
    crate::test_utils::init_test_tracing();
    use super::geometry::PresentationId;

    let mut manager = FrameManager::new();
    let frame_id = manager.create_frame("completed-geometry-ownership", 800, 600, BufferId(1));
    let frame = manager.get_mut(frame_id).unwrap();
    frame
        .prepare_live_window_presentation(PresentationId::new(41), Vec::new())
        .unwrap();
    let first = Arc::downgrade(
        frame
            .presentation_state
            .completed_geometry
            .as_ref()
            .unwrap(),
    );
    assert!(Arc::ptr_eq(
        frame
            .presentation_state
            .completed_geometry
            .as_ref()
            .unwrap(),
        &frame.presentation_state.prepared[&PresentationId::new(41)].geometry,
    ));
    assert!(frame.discard_display_presentation(PresentationId::new(41)));
    assert!(first.upgrade().is_some());

    frame
        .prepare_live_window_presentation(PresentationId::new(42), Vec::new())
        .unwrap();
    assert!(frame.discard_display_presentation(PresentationId::new(42)));
    assert!(
        first.upgrade().is_none(),
        "only the latest completed geometry is retained"
    );
    let latest = Arc::downgrade(
        frame
            .presentation_state
            .completed_geometry
            .as_ref()
            .unwrap(),
    );
    drop(manager);
    assert!(latest.upgrade().is_none());
}

#[test]
fn discarded_display_presentation_cannot_be_activated() {
    crate::test_utils::init_test_tracing();
    use super::geometry::{PresentationActivateError, PresentationId, PresentationPrepareError};

    let mut manager = FrameManager::new();
    let frame_id = manager.create_frame("discarded-presentation", 800, 600, BufferId(1));
    let frame = manager.get_mut(frame_id).expect("frame");

    frame
        .prepare_live_window_presentation(PresentationId::new(41), Vec::new())
        .expect("prepare presentation");
    assert!(frame.discard_display_presentation(PresentationId::new(41)));
    assert_eq!(
        frame.prepare_live_window_presentation(PresentationId::new(41), Vec::new()),
        Err(PresentationPrepareError::ReusedPresentation(
            PresentationId::new(41)
        ))
    );
    assert_eq!(
        frame.activate_display_presentation(PresentationId::new(41)),
        Err(PresentationActivateError::UnknownPresentation(
            PresentationId::new(41)
        ))
    );
}

#[test]
fn presentation_identity_rejects_zero() {
    use super::geometry::PresentationId;

    assert_eq!(PresentationId::try_new(0), None);
    assert_eq!(PresentationId::try_new(7).map(PresentationId::get), Some(7));
}

#[test]
fn presented_child_placement_applies_external_bar_insets_without_desktop_offsets() {
    crate::test_utils::init_test_tracing();
    use super::geometry::PresentationId;

    let mut manager = FrameManager::new();
    let root = manager.create_frame("root-placement", 800, 600, BufferId(1));
    let child = manager.create_frame("child-placement", 300, 200, BufferId(1));
    let nested = manager.create_frame("nested-placement", 100, 80, BufferId(1));
    {
        let root_frame = manager.get_mut(root).unwrap();
        root_frame.left_pos = 900;
        root_frame.top_pos = 700;
        root_frame.menu_bar_height = 30;
        root_frame.tool_bar_height = 40;
        root_frame
            .prepare_and_activate_display_presentation_for_test(PresentationId::new(40), vec![])
            .unwrap();
    }
    {
        let child_frame = manager.get_mut(child).unwrap();
        child_frame.parent_frame = Value::make_frame(root.0);
        child_frame.left_pos = 100;
        child_frame.top_pos = 80;
        child_frame
            .prepare_and_activate_display_presentation_for_test(PresentationId::new(41), vec![])
            .unwrap();
    }
    {
        let nested_frame = manager.get_mut(nested).unwrap();
        nested_frame.parent_frame = Value::make_frame(child.0);
        nested_frame.left_pos = 15;
        nested_frame.top_pos = 12;
        nested_frame
            .prepare_and_activate_display_presentation_for_test(PresentationId::new(42), vec![])
            .unwrap();
    }

    let child_place = manager
        .place_active_frame(child, PresentationId::new(41))
        .unwrap();
    assert_eq!(
        (
            child_place.parent_relative().x(),
            child_place.parent_relative().y()
        ),
        (100.0, 80.0)
    );
    // GNU positions child frames below their parent's external menu and tool
    // bars (30 + 40 = 70), while ignoring desktop coordinates (900, 700).
    assert_eq!(
        (
            child_place.root_relative().x(),
            child_place.root_relative().y()
        ),
        (100.0, 150.0)
    );
    let nested_place = manager
        .place_active_frame(nested, PresentationId::new(42))
        .unwrap();
    assert_eq!(
        (
            nested_place.parent_relative().x(),
            nested_place.parent_relative().y()
        ),
        (15.0, 12.0)
    );
    assert_eq!(
        (
            nested_place.root_relative().x(),
            nested_place.root_relative().y()
        ),
        (115.0, 162.0)
    );
    assert!(matches!(
        manager.place_active_frame(nested, PresentationId::new(41)),
        Err(neomacs_display_protocol::PlaceChildError::StalePresentation { .. })
    ));
}

#[test]
fn popup_anchor_translates_with_side_window_without_changing_body_local_cursor_geometry() {
    crate::test_utils::init_test_tracing();
    use super::geometry::{PresentationId, WindowGeometryQuery};
    use neomacs_display_protocol::types::Rect as TransportRect;

    /// The body-local cursor `(x, y, width, height)`, the text-body origin
    /// `(x, y)` in the frame, and the popup's root-relative placement `(x, y)`.
    type AnchorScenario = ((f32, f32, f32, f32), (f32, f32), (f32, f32));

    fn scenario(body_left: f32) -> AnchorScenario {
        let mut manager = FrameManager::new();
        let root = manager.create_frame("popup-parent", 800, 600, BufferId(1));
        let popup = manager.create_frame("corfu-popup", 240, 160, BufferId(1));
        let window = manager.get(root).unwrap().selected_window;
        let presentation = PresentationId::new(40);
        manager
            .get_mut(root)
            .unwrap()
            .prepare_and_activate_display_presentation_for_test(
                presentation,
                vec![WindowDisplaySnapshot {
                    point_rows: None,
                    window_id: window,
                    regions: PresentedWindowRegions {
                        outer: TransportRect::new(body_left, 50.0, 536.0, 500.0),
                        text_body: TransportRect::new(body_left, 50.0, 536.0, 500.0),
                        ..PresentedWindowRegions::default()
                    },
                    regions_materialized: true,
                    points: vec![DisplayPointSnapshot {
                        role: DisplayPointRole::Glyph,
                        buffer_pos: LispCharPos1::ONE,
                        x: 80,
                        y: 96,
                        width: 8,
                        height: 16,
                        row: 6,
                        col: 10,
                    }],
                    body_rows: vec![PresentedBodyRowSnapshot {
                        output_row: 6,
                        body_row: 6,
                        body_y: 96,
                    }],
                    ..WindowDisplaySnapshot::default()
                }],
            )
            .unwrap();

        let geometry = manager
            .get(root)
            .unwrap()
            .active_presentation_geometry()
            .unwrap()
            .resolve(WindowGeometryQuery::new(presentation, window))
            .unwrap();
        let body_origin = geometry.text_body_origin_in_frame().unwrap();
        let cursor = geometry
            .point_for_buffer_pos(LispCharPos1::ONE)
            .unwrap()
            .unwrap();
        let cursor_local = cursor.in_text_body();
        let anchor = (
            body_origin.x().get() + cursor_local.x().get(),
            body_origin.y().get() + cursor_local.y().get() + cursor.height().get(),
        );

        let popup_frame = manager.get_mut(popup).unwrap();
        popup_frame.parent_frame = Value::make_frame(root.0);
        popup_frame.left_pos = anchor.0 as i64;
        popup_frame.top_pos = anchor.1 as i64;
        popup_frame
            .prepare_and_activate_display_presentation_for_test(PresentationId::new(41), vec![])
            .unwrap();
        let placed = manager
            .place_active_frame(popup, PresentationId::new(41))
            .unwrap();

        (
            (
                cursor_local.x().get(),
                cursor_local.y().get(),
                cursor.width().get(),
                cursor.height().get(),
            ),
            (body_origin.x().get(), body_origin.y().get()),
            (placed.root_relative().x(), placed.root_relative().y()),
        )
    }

    let with_side = scenario(264.0);
    assert_eq!(with_side.0, (80.0, 96.0, 8.0, 16.0));
    assert_eq!(with_side.1, (264.0, 50.0));
    assert_eq!(with_side.2, (344.0, 162.0));

    let without_side = scenario(24.0);
    assert_eq!(without_side.0, with_side.0);
    assert_eq!(without_side.1, (24.0, 50.0));
    assert_eq!(without_side.2, (104.0, 162.0));
    assert_eq!(without_side.1.0 - with_side.1.0, -240.0);
    assert_eq!(without_side.2.0 - with_side.2.0, -240.0);
}

#[test]
fn active_visual_anchors_are_semantic_and_presentation_qualified() {
    crate::test_utils::init_test_tracing();
    use super::geometry::{
        AnchorEdge, GeometryQueryError, PresentationId, VisualAnchor, VisualAnchorQuery,
    };
    use neomacs_display_protocol::types::Rect as TransportRect;

    let mut manager = FrameManager::new();
    let frame_id = manager.create_frame("anchor-parent", 800, 600, BufferId(1));
    let window = manager.get(frame_id).unwrap().selected_window;
    let presentation = PresentationId::new(51);
    manager
        .get_mut(frame_id)
        .unwrap()
        .prepare_live_window_presentation(
            presentation,
            vec![WindowDisplaySnapshot {
                point_rows: None,
                window_id: window,
                regions: PresentedWindowRegions {
                    outer: TransportRect::new(240.0, 40.0, 560.0, 520.0),
                    text_body: TransportRect::new(264.0, 50.0, 536.0, 500.0),
                    ..PresentedWindowRegions::default()
                },
                regions_materialized: true,
                logical_cursor: Some(WindowCursorPos {
                    x: 80,
                    y: 96,
                    row: 6,
                    col: 10,
                }),
                points: vec![DisplayPointSnapshot {
                    role: DisplayPointRole::Glyph,
                    buffer_pos: LispCharPos1::ONE,
                    x: 80,
                    y: 96,
                    width: 8,
                    height: 16,
                    row: 6,
                    col: 10,
                }],
                body_rows: vec![PresentedBodyRowSnapshot {
                    output_row: 6,
                    body_row: 6,
                    body_y: 96,
                }],
                ..WindowDisplaySnapshot::default()
            }],
        )
        .unwrap();

    let cursor_query = VisualAnchorQuery::new(presentation, VisualAnchor::CursorBottom { window });
    assert_eq!(
        manager
            .get(frame_id)
            .unwrap()
            .resolve_active_visual_anchor(cursor_query),
        Err(GeometryQueryError::NotYetActive { frame: frame_id })
    );

    manager
        .get_mut(frame_id)
        .unwrap()
        .activate_display_presentation(presentation)
        .unwrap();
    let cursor = manager
        .get(frame_id)
        .unwrap()
        .resolve_active_visual_anchor(cursor_query)
        .unwrap();
    assert_eq!(cursor.edge(), AnchorEdge::Bottom);
    assert_eq!(
        (cursor.x().get(), cursor.y().get()),
        (344.0, 162.0),
        "cursor bottom includes side-window translation and text-body origin"
    );

    let position = manager
        .get(frame_id)
        .unwrap()
        .resolve_active_visual_anchor(VisualAnchorQuery::new(
            presentation,
            VisualAnchor::BufferPositionBottom {
                window,
                position: LispCharPos1::ONE,
            },
        ))
        .unwrap();
    assert_eq!(position, cursor);

    assert_eq!(
        manager
            .get(frame_id)
            .unwrap()
            .resolve_active_visual_anchor(VisualAnchorQuery::new(
                PresentationId::new(50),
                VisualAnchor::CursorBottom { window },
            )),
        Err(GeometryQueryError::StalePresentation {
            requested: PresentationId::new(50),
            available: PresentationId::new(51),
        })
    );
}

#[test]
fn duplicate_windows_reject_candidate_without_replacing_publication() {
    crate::test_utils::init_test_tracing();
    use super::geometry::{GeometryError, PresentationId, PresentationPrepareError};

    let mut manager = FrameManager::new();
    let frame_id = manager.create_frame("duplicate-publication", 800, 600, BufferId(1));
    let frame = manager.get_mut(frame_id).expect("frame");
    let window_id = frame.selected_window;
    frame
        .prepare_and_activate_display_presentation_for_test(
            PresentationId::new(1),
            vec![WindowDisplaySnapshot {
                point_rows: None,
                window_id,
                ..WindowDisplaySnapshot::default()
            }],
        )
        .expect("initial publication");

    let result = frame.prepare_and_activate_display_presentation_for_test(
        PresentationId::new(2),
        vec![
            WindowDisplaySnapshot {
                point_rows: None,
                window_id,
                ..WindowDisplaySnapshot::default()
            },
            WindowDisplaySnapshot {
                point_rows: None,
                window_id,
                ..WindowDisplaySnapshot::default()
            },
        ],
    );

    assert_eq!(
        result,
        Err(PresentationPrepareError::InvalidGeometry(
            GeometryError::DuplicateWindow(window_id)
        ))
    );
    assert_eq!(frame.active_presentation(), Some(PresentationId::new(1)));
}

#[test]
fn presented_positions_require_body_local_row_facts() {
    use super::geometry::{GeometryError, PresentationGeometry, PresentationId};

    let window_id = WindowId(11);
    let result = PresentationGeometry::new(
        FrameId(7),
        PresentationId::new(1),
        [WindowDisplaySnapshot {
            point_rows: None,
            window_id,
            points: vec![DisplayPointSnapshot {
                role: DisplayPointRole::Glyph,
                buffer_pos: LispCharPos1::ONE,
                x: 0,
                y: 10,
                width: 8,
                height: 16,
                row: 2,
                col: 0,
            }],
            ..WindowDisplaySnapshot::default()
        }],
    );

    assert_eq!(
        result,
        Err(GeometryError::MissingBodyRow {
            window: window_id,
            output_row: 2,
        })
    );
}

#[test]
fn legacy_unowned_snapshots_do_not_create_an_authoritative_geometry_view() {
    crate::test_utils::init_test_tracing();
    let mut manager = FrameManager::new();
    let frame_id = manager.create_frame("legacy", 800, 600, BufferId(1));
    let frame = manager.get_mut(frame_id).expect("frame");
    let window_id = frame.selected_window;
    frame.replace_redisplay_cache_for_test(vec![WindowDisplaySnapshot {
        point_rows: None,
        window_id,
        ..WindowDisplaySnapshot::default()
    }]);

    assert!(frame.redisplay_snapshot(window_id).is_some());
    assert!(frame.active_presentation_geometry().is_none());
}
use neovm_edit::buffer::LispCharPos1;

#[test]
fn window_cursor_kind_codes_match_gnu_text_cursor_kinds() {
    crate::test_utils::init_test_tracing();

    let cases = [
        (WindowCursorKind::NoCursor, -1),
        (WindowCursorKind::FilledBox, 0),
        (WindowCursorKind::HollowBox, 1),
        (WindowCursorKind::Bar, 2),
        (WindowCursorKind::Hbar, 3),
    ];

    for (kind, code) in cases {
        assert_eq!(kind.gnu_code(), code);
        assert_eq!(WindowCursorKind::from_gnu_code(code), Some(kind));
    }

    assert_eq!(WindowCursorKind::from_gnu_code(-2), None);
    assert_eq!(WindowCursorKind::from_gnu_code(4), None);
}

#[test]
fn source_preload_window_sequence_retirement_refuses_live_frames() {
    crate::test_utils::init_test_tracing();
    let mut frames = FrameManager::new();
    let frame = frames.create_frame("preload", 80, 25, BufferId(1));
    let root = frames.get(frame).expect("preload frame").selected_window;
    assert_eq!(
        frames.retire_source_preload_window_sequences(),
        Err(SourcePreloadWindowRetirementRefusal::LiveFramesRemain),
    );
    assert_eq!(frames.window_sequence_number(root).to_string(), "1");
    assert_eq!(
        frames.window_sequence_number(WindowId(u64::MAX)),
        WindowSequenceNumber::Unminted(WindowId(u64::MAX))
    );
}

#[test]
fn create_frame_and_window() {
    crate::test_utils::init_test_tracing();
    let mut mgr = FrameManager::new();
    let fid = mgr.create_frame("F1", 800, 600, BufferId(1));
    let frame = mgr.get(fid).unwrap();

    assert_eq!(frame.window_count(), 1);
    assert!(frame.selected_window().is_some());
    assert!(frame.selected_window().unwrap().is_leaf());
    assert_eq!(frame.parameter("tab-bar-lines"), Some(Value::fixnum(0)));
}

#[test]
fn gui_default_parameters_seed_scroll_bar_and_fringe_chrome() {
    crate::test_utils::init_test_tracing();
    let mut mgr = FrameManager::new();
    let fid = mgr.create_frame("F1", 800, 600, BufferId(1));
    let frame = mgr.get_mut(fid).expect("frame");
    frame.install_gnu_gui_default_parameters();

    // GNU's gui_default_parameter (xfns.c) seeds these on every GUI frame.
    // Without them, `(frame-parameter f 'vertical-scroll-bars)` reports nil even
    // though the layout already reserves and draws the scroll bar — the frame
    // parameter lied about what is on screen. NS additionally reserves its
    // canonical two-pixel internal border (nsfns.m:1348); GTK defaults to zero.
    // scroll-bar-width stays unseeded on purpose: GNU reports the
    // configured thickness from `frame-parameter' even when the alist has no
    // entry (src/frame.c:5437-5456), and Neomacs answers it from
    // frame_config_scroll_bar_width's toolkit default (16) in the parameter
    // getter, so a seed would only duplicate that source of truth.
    assert_eq!(
        frame.known_parameter(FrameParam::VerticalScrollBars),
        Some(Value::symbol("right"))
    );
    assert_eq!(
        frame.known_parameter(FrameParam::HorizontalScrollBars),
        Some(Value::NIL)
    );
    assert_eq!(
        frame.known_parameter(FrameParam::LeftFringe),
        Some(Value::fixnum(8))
    );
    assert_eq!(
        frame.known_parameter(FrameParam::RightFringe),
        Some(Value::fixnum(8))
    );
    assert_eq!(
        frame.known_parameter(FrameParam::InternalBorderWidth),
        Some(Value::fixnum(if cfg!(target_os = "macos") { 2 } else { 0 }))
    );
    assert_eq!(
        frame.known_parameter(FrameParam::BorderWidth),
        Some(Value::fixnum(0))
    );
    // GNU seeds `icon-type` with `gui_default_parameter`: `t` on X11
    // (`src/xfns.c`) and PGTK, `nil` on Windows (`src/w32fns.c`) and NS
    // (`src/nsfns.m`).
    assert_eq!(
        frame.known_parameter(FrameParam::IconType),
        Some(if cfg!(any(target_os = "windows", target_os = "macos")) {
            Value::NIL
        } else {
            Value::T
        })
    );
}

#[test]
fn selected_window_accessor_includes_minibuffer_leaf() {
    crate::test_utils::init_test_tracing();
    let mut mgr = FrameManager::new();
    let fid = mgr.create_frame("F1", 800, 600, BufferId(1));
    let minibuffer = mgr
        .get(fid)
        .and_then(|frame| frame.minibuffer_window)
        .expect("frame minibuffer");

    {
        let frame = mgr.get_mut(fid).expect("frame");
        assert!(frame.select_window(minibuffer));
    }

    let frame = mgr.get(fid).expect("frame");
    assert_eq!(
        frame.selected_window().map(|window| window.id()),
        Some(minibuffer)
    );
}

#[test]
fn deleting_child_frame_that_shares_minibuffer_does_not_delete_owner_minibuffer() {
    crate::test_utils::init_test_tracing();
    let mut mgr = FrameManager::new();
    let root_id = mgr.create_frame("F1", 80, 25, BufferId(1));
    let child_id = mgr.create_frame("child", 10, 4, BufferId(1));
    let root_minibuffer = mgr
        .get(root_id)
        .and_then(|frame| frame.minibuffer_window)
        .expect("root minibuffer");

    {
        let child = mgr.get_mut(child_id).expect("child frame");
        child.parent_frame = Value::make_frame(root_id.0);
        child.minibuffer_window = Some(root_minibuffer);
        child.minibuffer_leaf = None;
    }

    assert_eq!(mgr.find_window_frame_id(root_minibuffer), Some(root_id));
    assert_eq!(
        mgr.find_valid_window_frame_id(root_minibuffer),
        Some(root_id)
    );
    assert!(mgr.delete_frame(child_id).was_deleted());
    assert!(!mgr.deleted_windows.contains_key(&root_minibuffer));
    assert_eq!(mgr.find_window_frame_id(root_minibuffer), Some(root_id));
    assert!(mgr.lookup_window(root_minibuffer).is_some());
}

#[test]
fn gui_internal_border_width_insets_root_and_minibuffer_geometry() {
    crate::test_utils::init_test_tracing();
    let mut mgr = FrameManager::new();
    let fid = mgr.create_frame("F1", 100, 80, BufferId(1));

    {
        let frame = mgr.get_mut(fid).expect("frame");
        frame.set_window_system(Some(Value::symbol("x")));
        frame.set_parameter(Value::symbol("internal-border-width"), Value::fixnum(4));
        frame.sync_window_area_bounds();
    }

    let frame = mgr.get(fid).expect("frame");
    assert_eq!(
        *frame.root_window().bounds(),
        Rect::new(4.0, 4.0, 92.0, 56.0)
    );
    assert_eq!(
        *frame.minibuffer_leaf.as_ref().expect("minibuffer").bounds(),
        Rect::new(4.0, 60.0, 92.0, 16.0)
    );
}

#[test]
fn tty_internal_border_width_parameters_do_not_inset_geometry() {
    crate::test_utils::init_test_tracing();
    let mut mgr = FrameManager::new();
    let fid = mgr.create_frame("F1", 100, 80, BufferId(1));

    {
        let frame = mgr.get_mut(fid).expect("frame");
        frame.set_parameter(Value::symbol("internal-border-width"), Value::fixnum(4));
        frame.set_parameter(Value::symbol("child-frame-border-width"), Value::fixnum(2));
        frame.sync_window_area_bounds();
    }

    let frame = mgr.get(fid).expect("frame");
    assert_eq!(frame.internal_border_width(), 0);
    assert_eq!(frame.frame_child_frame_border_width(), 0);
    assert_eq!(
        *frame.root_window().bounds(),
        Rect::new(0.0, 0.0, 100.0, 64.0)
    );
    assert_eq!(
        *frame.minibuffer_leaf.as_ref().expect("minibuffer").bounds(),
        Rect::new(0.0, 64.0, 100.0, 16.0)
    );
}

#[test]
fn nil_window_system_parameter_does_not_make_tty_frame_graphic() {
    crate::test_utils::init_test_tracing();
    let mut mgr = FrameManager::new();
    let fid = mgr.create_frame("F1", 100, 80, BufferId(1));

    {
        let frame = mgr.get_mut(fid).expect("frame");
        frame.set_parameter(Value::symbol("window-system"), Value::NIL);
        frame.set_parameter(Value::symbol("internal-border-width"), Value::fixnum(4));
        frame.sync_window_area_bounds();
    }

    let frame = mgr.get(fid).expect("frame");
    assert_eq!(frame.effective_window_system(), None);
    assert_eq!(frame.internal_border_width(), 0);
    assert_eq!(
        *frame.root_window().bounds(),
        Rect::new(0.0, 0.0, 100.0, 64.0)
    );
}

#[test]
fn nil_internal_window_system_does_not_make_tty_frame_graphic() {
    crate::test_utils::init_test_tracing();
    let mut mgr = FrameManager::new();
    let fid = mgr.create_frame("F1", 100, 80, BufferId(1));

    {
        let frame = mgr.get_mut(fid).expect("frame");
        frame.set_window_system(Some(Value::NIL));
        frame.set_parameter(Value::symbol("internal-border-width"), Value::fixnum(4));
        frame.sync_window_area_bounds();
    }

    let frame = mgr.get(fid).expect("frame");
    assert_eq!(frame.effective_window_system(), None);
    assert_eq!(frame.internal_border_width(), 0);
    assert_eq!(
        *frame.root_window().bounds(),
        Rect::new(0.0, 0.0, 100.0, 64.0)
    );
}

#[test]
fn window_system_frame_parameter_does_not_change_the_output_method() {
    crate::test_utils::init_test_tracing();
    let mut mgr = FrameManager::new();
    let fid = mgr.create_frame("F1", 100, 80, BufferId(1));
    let frame = mgr.get_mut(fid).expect("frame");
    assert_eq!(frame.effective_window_system(), None);

    // GNU 31.1 src/frame.c:415-436: Fwindow_system reads the frame's output
    // method (Fframep), never the Lisp `window-system` frame parameter.
    // Oracle on the pinned a360712c9d build for a termcap frame:
    //   (modify-frame-parameters f '((window-system . x)))
    //   => (window-system) nil, (frame-parameter f 'window-system) x,
    //      (framep f) t
    frame.set_parameter(Value::symbol("window-system"), Value::symbol("neo"));
    assert_eq!(frame.effective_window_system(), None);
    frame.set_parameter(Value::symbol("window-system"), Value::symbol("x"));
    assert_eq!(frame.effective_window_system(), None);
    frame.remove_parameter(Value::symbol("window-system"));
    assert_eq!(frame.effective_window_system(), None);

    // The typed fixture constructor is the one path that installs a GUI
    // output method on a frame no backend created.
    frame.install_backend_less_gui_kind(WindowSystemKind::Neo);
    assert_eq!(frame.effective_window_system(), Some(Value::symbol("neo")));
    frame.install_backend_less_gui_kind(WindowSystemKind::X);
    assert_eq!(frame.effective_window_system(), Some(Value::symbol("x")));
}

#[test]
fn internal_window_system_kind_wins_over_the_parameter() {
    crate::test_utils::init_test_tracing();
    let mut mgr = FrameManager::new();
    let fid = mgr.create_frame("F1", 100, 80, BufferId(1));
    let frame = mgr.get_mut(fid).expect("frame");
    frame.set_window_system(Some(Value::symbol("x")));

    // GNU's FRAME_WINDOW_P follows the output method: the Lisp parameter
    // cannot retract the internal kind, and removing it leaves the kind.
    frame.set_parameter(Value::symbol("window-system"), Value::NIL);
    assert_eq!(frame.effective_window_system(), Some(Value::symbol("x")));
    frame.remove_parameter(Value::symbol("window-system"));
    assert_eq!(frame.effective_window_system(), Some(Value::symbol("x")));
}

#[test]
fn gui_child_frame_border_width_acts_as_child_internal_border() {
    crate::test_utils::init_test_tracing();
    let mut mgr = FrameManager::new();
    let parent_id = mgr.create_frame("parent", 100, 80, BufferId(1));
    let child_id = mgr.create_frame("child", 40, 30, BufferId(1));
    let parent_minibuffer = mgr
        .get(parent_id)
        .and_then(|frame| frame.minibuffer_window)
        .expect("parent minibuffer");

    {
        let parent = mgr.get_mut(parent_id).expect("parent frame");
        parent.set_window_system(Some(Value::symbol("x")));
    }

    {
        let child = mgr.get_mut(child_id).expect("child frame");
        child.set_window_system(Some(Value::symbol("x")));
        child.parent_frame = Value::make_frame(parent_id.0);
        child.minibuffer_window = Some(parent_minibuffer);
        child.minibuffer_leaf = None;
        child.set_parameter(Value::symbol("internal-border-width"), Value::fixnum(4));
        child.set_parameter(Value::symbol("child-frame-border-width"), Value::fixnum(2));
        child.sync_window_area_bounds();
    }

    let child = mgr.get(child_id).expect("child frame");
    assert_eq!(child.internal_border_width(), 2);
    assert_eq!(
        *child.root_window().bounds(),
        Rect::new(2.0, 2.0, 36.0, 26.0)
    );
}

#[test]
fn tty_child_frame_border_width_parameters_do_not_inset_geometry() {
    crate::test_utils::init_test_tracing();
    let mut mgr = FrameManager::new();
    let parent_id = mgr.create_frame("parent", 100, 80, BufferId(1));
    let child_id = mgr.create_frame("child", 40, 30, BufferId(1));
    let parent_minibuffer = mgr
        .get(parent_id)
        .and_then(|frame| frame.minibuffer_window)
        .expect("parent minibuffer");

    {
        let child = mgr.get_mut(child_id).expect("child frame");
        child.parent_frame = Value::make_frame(parent_id.0);
        child.minibuffer_window = Some(parent_minibuffer);
        child.minibuffer_leaf = None;
        child.set_parameter(Value::symbol("internal-border-width"), Value::fixnum(4));
        child.set_parameter(Value::symbol("child-frame-border-width"), Value::fixnum(2));
        child.sync_window_area_bounds();
    }

    let child = mgr.get(child_id).expect("child frame");
    assert_eq!(child.internal_border_width(), 0);
    assert_eq!(child.frame_child_frame_border_width(), 0);
    assert_eq!(
        *child.root_window().bounds(),
        Rect::new(0.0, 0.0, 40.0, 30.0)
    );
}

#[test]
fn render_frame_tree_returns_root_relative_bottom_to_top_nodes() {
    crate::test_utils::init_test_tracing();
    let mut mgr = FrameManager::new();
    let root_id = mgr.create_frame("root", 80, 25, BufferId(1));
    let back_id = mgr.create_frame("back", 10, 4, BufferId(1));
    let front_id = mgr.create_frame("front", 10, 4, BufferId(1));
    let nested_id = mgr.create_frame("nested", 4, 2, BufferId(1));

    {
        let back = mgr.get_mut(back_id).expect("back child");
        back.parent_frame = Value::make_frame(root_id.0);
        back.left_pos = 10;
        back.top_pos = 20;
        back.z_order = 1;
    }
    {
        let front = mgr.get_mut(front_id).expect("front child");
        front.parent_frame = Value::make_frame(root_id.0);
        front.left_pos = 30;
        front.top_pos = 40;
        front.z_order = 2;
    }
    {
        let nested = mgr.get_mut(nested_id).expect("nested child");
        nested.parent_frame = Value::make_frame(front_id.0);
        nested.left_pos = 3;
        nested.top_pos = 4;
        nested.z_order = 1;
    }

    let tree = mgr
        .render_frame_tree(nested_id, RenderFrameVisibility::VisibleOnly)
        .expect("render frame tree");
    let ids: Vec<_> = tree
        .frames_bottom_to_top
        .iter()
        .map(|node| node.frame_id)
        .collect();

    assert_eq!(tree.root_id, root_id);
    assert_eq!(ids, vec![root_id, back_id, front_id, nested_id]);
    let nested = tree
        .frames_bottom_to_top
        .iter()
        .find(|node| node.frame_id == nested_id)
        .expect("nested node");
    assert_eq!(nested.parent_id, Some(front_id));
    assert_eq!(nested.origin_in_root_x, 33.0);
    assert_eq!(nested.origin_in_root_y, 44.0);
}

#[test]
fn render_frame_forest_returns_each_visible_native_window_tree_once() {
    crate::test_utils::init_test_tracing();
    let mut mgr = FrameManager::new();
    let first = mgr.create_frame("first", 80, 25, BufferId(1));
    let child = mgr.create_frame("child", 20, 10, BufferId(1));
    let second = mgr.create_frame("second", 80, 25, BufferId(1));
    let hidden = mgr.create_frame("hidden", 80, 25, BufferId(1));
    let tty = mgr.create_frame("tty", 80, 25, BufferId(1));

    for frame_id in [first, second, hidden] {
        mgr.get_mut(frame_id)
            .expect("native frame")
            .set_window_system(Some(Value::symbol("neo")));
    }
    mgr.get_mut(child).expect("child").parent_frame = Value::make_frame(first.0);
    mgr.get_mut(hidden).expect("hidden frame").visibility = FrameVisibility::Invisible;

    let forest = mgr.render_frame_forest(
        RenderFrameScope::AllNativeWindowTrees,
        RenderFrameVisibility::VisibleOnly,
    );

    assert_eq!(
        forest.iter().map(|tree| tree.root_id).collect::<Vec<_>>(),
        vec![first, second]
    );
    assert_eq!(
        forest[0]
            .frames_bottom_to_top
            .iter()
            .map(|node| node.frame_id)
            .collect::<Vec<_>>(),
        vec![first, child]
    );
    assert!(
        forest
            .iter()
            .flat_map(|tree| &tree.frames_bottom_to_top)
            .all(|node| node.frame_id != hidden && node.frame_id != tty)
    );
}

#[test]
fn child_frame_origin_is_relative_to_parent_child_frame_viewport() {
    crate::test_utils::init_test_tracing();
    let mut mgr = FrameManager::new();
    let root_id = mgr.create_frame("root", 800, 600, BufferId(1));
    let child_id = mgr.create_frame("child", 160, 90, BufferId(1));
    let nested_id = mgr.create_frame("nested", 80, 40, BufferId(1));

    {
        let root = mgr.get_mut(root_id).expect("root");
        root.menu_bar_height = 33;
        root.tool_bar_height = 44;
        root.compact_bar_height = 12;
        root.tab_bar_height = 22;
    }
    {
        let child = mgr.get_mut(child_id).expect("child");
        child.parent_frame = Value::make_frame(root_id.0);
        child.left_pos = 20;
        child.top_pos = 20;
        child.menu_bar_height = 11;
    }
    {
        let nested = mgr.get_mut(nested_id).expect("nested");
        nested.parent_frame = Value::make_frame(child_id.0);
        nested.left_pos = 5;
        nested.top_pos = 7;
    }

    // GNU Emacs positions child frames relative to the parent's native frame
    // (`src/xterm.c:27528-27649`, `src/xfns.c:6814-6900`): below external
    // menu/tool/compact bars (33 + 44 + 12 = 89), excluding the tab bar (22).
    assert_eq!(mgr.frame_origin_in_root(child_id), Some((20.0, 109.0)));
    assert_eq!(mgr.frame_origin_in_root(nested_id), Some((25.0, 127.0)));
}

#[test]
fn frame_manager_gc_traces_name_icon_name_and_title_values() {
    crate::test_utils::init_test_tracing();
    let mut mgr = FrameManager::new();
    let fid = mgr.create_frame("F1", 800, 600, BufferId(1));
    let focus_fid = mgr.create_frame("F2", 800, 600, BufferId(2));
    {
        let frame = mgr.get_mut(fid).expect("frame");
        frame.icon_name = Value::string("Frame Icon");
        frame.title = Value::string("Frame Title");
        frame.focus_frame = Value::make_frame(focus_fid.0);
    }

    let frame = mgr.get(fid).expect("frame");
    let name = frame.name_value();
    let icon_name = frame.icon_name_value();
    let title = frame.title_value();
    let focus_frame = frame.focus_frame_value();

    let mut roots = Vec::new();
    mgr.trace_roots(&mut roots);

    assert!(roots.contains(&name));
    assert!(roots.contains(&icon_name));
    assert!(roots.contains(&title));
    assert!(roots.contains(&focus_frame));
}

#[test]
fn prepared_and_active_chrome_strings_are_rooted_by_their_shared_roots() {
    crate::test_utils::init_test_tracing();
    let mut heap = neovm_value::tagged::gc::TaggedHeap::new();
    let displayed = heap.alloc_string(neovm_value::heap_types::LispString::from_utf8(
        "displayed tab line",
    ));
    let collect = |heap: &mut neovm_value::tagged::gc::TaggedHeap| {
        let mut roots = Vec::new();
        neovm_value::tagged::transport::collect_shared_root_gc_roots(&heap, &mut roots);
        heap.collect_rooted(roots.into_iter());
    };
    // SAFETY: `displayed` was just allocated by this heap. All collections
    // below seed the shared-root table, and the heap outlives materialization
    // and use of its prepared and active snapshots.
    let displayed_root =
        unsafe { neovm_value::tagged::transport::SharedRoot::new(&heap, displayed) };
    let mut mgr = FrameManager::new();
    let frame_id = mgr.create_frame("chrome-roots", 800, 600, BufferId(1));
    let window_id = mgr.get(frame_id).unwrap().selected_window;
    mgr.get_mut(frame_id)
        .unwrap()
        .prepare_live_window_presentation(
            geometry::PresentationId::new(9),
            vec![WindowDisplaySnapshot {
                point_rows: None,
                window_id,
                chrome_strings: vec![PresentedWindowChromeString::new(
                    PresentedWindowChromeArea::TabLine,
                    neomacs_display_protocol::GlyphStringId::new(1),
                    displayed_root,
                )]
                .into(),
                ..Default::default()
            }],
        )
        .unwrap();

    // The frame manager no longer traces chrome strings itself: each copy of
    // a snapshot, including render-thread copies, roots its own object.
    let mut roots = Vec::new();
    mgr.trace_roots(&mut roots);
    assert!(!roots.iter().any(|root| root.bits() == displayed.bits()));
    collect(&mut heap);
    assert!(heap.owns_heap_value_for_test(displayed));

    mgr.get_mut(frame_id)
        .unwrap()
        .activate_display_presentation(geometry::PresentationId::new(9))
        .unwrap();
    collect(&mut heap);
    assert!(heap.owns_heap_value_for_test(displayed));

    drop(mgr);
    collect(&mut heap);
    assert!(!heap.owns_heap_value_for_test(displayed));
}

/// GNU `mode_line_string`: the glyph under X names the string, its character,
/// the column and the size of the hit.
#[test]
fn a_chrome_line_hit_reads_the_glyph_under_the_mouse() {
    let mut eval = neovm_eval::emacs_core::Context::new(crate::test_utils::unit_runtime());
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("chrome-hit", 640, 384, BufferId(1));
    let object = Value::string("ab");
    // SAFETY: `object` was just allocated on this evaluator, which outlives
    // the root, and nothing has collected since.
    let root = unsafe { eval.share_value(object) };
    let glyph = |col, x, width, charpos| ChromeStringGlyph {
        col,
        x,
        width,
        charpos,
    };
    let snapshot = WindowDisplaySnapshot {
        point_rows: None,
        mode_line_height: 16,
        rows: vec![DisplayRowSnapshot {
            truncated_end_buffer_pos: None,
            row: 23,
            y: 368,
            height: 16,
            extra_line_spacing: 0,
            start_x: 0,
            start_col: 0,
            end_x: 80,
            end_col: 9,
            start_buffer_pos: None,
            end_buffer_pos: None,
            end_source: Default::default(),
            leading_skip: Default::default(),
            scrolled_start: None,
            fringe: Default::default(),
        }],
        chrome_strings: vec![
            PresentedWindowChromeString::new(
                PresentedWindowChromeArea::ModeLine,
                neomacs_display_protocol::GlyphStringId::new(1),
                root,
            )
            .with_glyphs(vec![glyph(1, 8, 16, 0), glyph(2, 24, 8, 1)]),
        ]
        .into(),
        ..Default::default()
    };
    let units = ChromeLineUnits::of_frame(eval.frame_manager().get(frame_id).expect("frame"));
    let hit = |x| {
        let hit = snapshot.chrome_line_hit(WindowChromeLine::ModeLine, x, 370, 384, units);
        let charpos = hit.string.map(|string| {
            let named = string.posn_object(&eval).expect("the string's object");
            assert_eq!(named.cons_car().bits(), object.bits());
            named.cons_cdr().as_fixnum().expect("a character position")
        });
        (hit.col, hit.dx, hit.width, charpos)
    };
    assert_eq!(hit(7), (0, 7, 8, None), "before the string");
    assert_eq!(hit(8), (1, 0, 16, Some(0)));
    assert_eq!(hit(23), (1, 15, 16, Some(0)));
    assert_eq!(hit(24), (2, 0, 8, Some(1)));
    assert_eq!(hit(32), (4, 0, 8, None), "after the string");
    assert_eq!(hit(100), (11, 20, 0, None), "after the row");
}

#[test]
fn frozen_chrome_clone_keeps_shared_root_alive_until_last_collection_drop() {
    let mut heap = neovm_value::tagged::gc::TaggedHeap::new();
    let displayed = heap.alloc_string(neovm_value::heap_types::LispString::from_utf8(
        "shared immutable chrome",
    ));
    // SAFETY: this freshly allocated string belongs to `heap`. Every
    // collection below seeds its shared-root table, and the heap outlives
    // both immutable collection holders and their final root retirement.
    let root = unsafe { neovm_value::tagged::transport::SharedRoot::new(&heap, displayed) };
    let sources: PresentedWindowChromeStrings = vec![PresentedWindowChromeString::new(
        PresentedWindowChromeArea::ModeLine,
        neomacs_display_protocol::GlyphStringId::new(1),
        root,
    )]
    .into();
    let retained = sources.clone();
    assert_eq!(sources.as_slice().as_ptr(), retained.as_slice().as_ptr());
    drop(sources);

    let collect = |heap: &mut neovm_value::tagged::gc::TaggedHeap| {
        let mut roots = Vec::new();
        neovm_value::tagged::transport::collect_shared_root_gc_roots(&heap, &mut roots);
        heap.collect_rooted(roots.into_iter());
    };
    collect(&mut heap);
    assert!(heap.owns_heap_value_for_test(displayed));
    // A reader transfers only the immutable rooted collection, never a raw
    // Value or a Context, and returns the same last collection holder.
    let retained = std::thread::spawn(move || {
        assert_eq!(retained.len(), 1);
        retained
    })
    .join()
    .unwrap();
    collect(&mut heap);
    assert!(heap.owns_heap_value_for_test(displayed));

    drop(retained);
    collect(&mut heap);
    assert!(!heap.owns_heap_value_for_test(displayed));
}

#[test]
fn frozen_chrome_empty_collection_has_no_shared_allocation() {
    let default = PresentedWindowChromeStrings::default();
    let from_empty: PresentedWindowChromeStrings = Vec::new().into();
    assert!(!default.is_allocated_for_test());
    assert!(!from_empty.is_allocated_for_test());
    assert_eq!(default, from_empty);
    assert!(from_empty.as_slice().is_empty());
}

#[test]
fn default_gui_tool_bar_line_height_uses_gnu_image_margin_relief_model() {
    assert_eq!(default_gui_tool_bar_line_height(14.0), 34);
    assert_eq!(default_gui_tool_bar_line_height(28.0), 68);
    assert_eq!(default_gui_tool_bar_line_height(f32::NAN), 34);
}

#[test]
fn sync_tool_bar_height_uses_scaled_gnu_pixel_height_for_gui_frames() {
    crate::test_utils::init_test_tracing();
    let mut mgr = FrameManager::new();
    let fid = mgr.create_frame("F1", 800, 600, BufferId(1));
    let frame = mgr.get_mut(fid).unwrap();

    frame.set_window_system(Some(Value::symbol("neo")));
    frame.font_pixel_size = 28.0;
    frame.char_height = 33.0;
    frame.set_parameter(Value::symbol("tool-bar-lines"), Value::fixnum(2));
    frame.sync_tool_bar_height_from_parameters();

    // GNU NS draws its tool bar as the native, external NSToolbar, so no
    // tool-bar rows come out of the frame's text area there.
    let expected = if cfg!(target_os = "macos") { 0 } else { 136 };
    assert_eq!(frame.tool_bar_height, expected);
}

#[test]
fn sync_tool_bar_height_keeps_tty_line_height_contract() {
    crate::test_utils::init_test_tracing();
    let mut mgr = FrameManager::new();
    let fid = mgr.create_frame("F1", 800, 600, BufferId(1));
    let frame = mgr.get_mut(fid).unwrap();

    frame.font_pixel_size = 28.0;
    frame.char_height = 33.0;
    frame.set_parameter(Value::symbol("tool-bar-lines"), Value::fixnum(2));
    frame.sync_tool_bar_height_from_parameters();

    assert_eq!(frame.tool_bar_height, 66);
}

#[test]
fn split_window_horizontal() {
    crate::test_utils::init_test_tracing();
    let mut mgr = FrameManager::new();
    let fid = mgr.create_frame("F1", 800, 600, BufferId(1));
    let wid = mgr.get(fid).unwrap().window_list()[0];

    let new_wid = mgr.split_window(
        fid,
        wid,
        SplitDirection::Horizontal,
        BufferId(2),
        None,
        SplitPlacement::AfterTarget,
    );
    assert!(new_wid.is_some());

    let frame = mgr.get(fid).unwrap();
    assert_eq!(frame.window_count(), 2);
}

#[test]
fn window_tree_path_rejects_a_different_topology_generation() {
    crate::test_utils::init_test_tracing();
    let mut mgr = FrameManager::new();
    let fid = mgr.create_frame("F1", 800, 600, BufferId(1));
    let wid = mgr.get(fid).unwrap().window_list()[0];
    let path = mgr
        .leaf_window_paths(fid)
        .expect("frame paths")
        .into_iter()
        .find_map(|(id, path)| (id == wid).then_some(path))
        .expect("selected leaf path");

    mgr.split_window(
        fid,
        wid,
        SplitDirection::Horizontal,
        BufferId(2),
        None,
        SplitPlacement::AfterTarget,
    )
    .expect("split window");

    assert!(
        mgr.frame_and_window_at_path(fid, &path).is_none(),
        "a structurally valid-looking old route must be rejected before any live publication"
    );
}

#[test]
fn split_window_vertical() {
    crate::test_utils::init_test_tracing();
    let mut mgr = FrameManager::new();
    let fid = mgr.create_frame("F1", 800, 600, BufferId(1));
    let wid = mgr.get(fid).unwrap().window_list()[0];

    let new_wid = mgr.split_window(
        fid,
        wid,
        SplitDirection::Vertical,
        BufferId(2),
        None,
        SplitPlacement::AfterTarget,
    );
    assert!(new_wid.is_some());

    let frame = mgr.get(fid).unwrap();
    assert_eq!(frame.window_count(), 2);
}

#[test]
fn split_window_copies_window_display_state() {
    crate::test_utils::init_test_tracing();
    let mut mgr = FrameManager::new();
    let fid = mgr.create_frame("F1", 800, 600, BufferId(1));
    {
        let frame = mgr.get_mut(fid).unwrap();
        frame.set_window_system(Some(Value::symbol("neo")));
        let wid = frame.window_list()[0];
        let display = frame
            .find_window_mut(wid)
            .and_then(Window::display_mut)
            .expect("leaf display");
        display.display_table = Value::fixnum(17);
        display.cursor_type = Value::NIL;
        display.left_fringe_width = 3;
        display.right_fringe_width = 5;
        display.fringes_outside_margins = true;
        display.fringes_persistent = true;
        display.scroll_bar_width = 11;
        display.vertical_scroll_bar_type = Value::T;
        display.scroll_bar_height = 7;
        display.horizontal_scroll_bar_type = Value::NIL;
        display.scroll_bars_persistent = true;
    }

    let original_wid = mgr.get(fid).unwrap().window_list()[0];
    let new_wid = mgr
        .split_window(
            fid,
            original_wid,
            SplitDirection::Horizontal,
            BufferId(2),
            None,
            SplitPlacement::AfterTarget,
        )
        .expect("split");

    let frame = mgr.get(fid).unwrap();
    let original_display = frame
        .find_window(original_wid)
        .and_then(Window::display)
        .expect("original display");
    let new_display = frame
        .find_window(new_wid)
        .and_then(Window::display)
        .expect("new display");

    assert_eq!(original_display.display_table, Value::fixnum(17));
    assert_eq!(new_display.display_table, Value::fixnum(17));
    assert_eq!(original_display.cursor_type, Value::NIL);
    assert_eq!(new_display.cursor_type, Value::NIL);
    assert_eq!(original_display.left_fringe_width, 3);
    assert_eq!(new_display.left_fringe_width, 3);
    assert_eq!(original_display.right_fringe_width, 5);
    assert_eq!(new_display.right_fringe_width, 5);
    assert!(original_display.fringes_outside_margins);
    assert!(new_display.fringes_outside_margins);
    assert!(original_display.fringes_persistent);
    assert!(new_display.fringes_persistent);
    assert_eq!(original_display.scroll_bar_width, 11);
    assert_eq!(new_display.scroll_bar_width, 11);
    assert_eq!(original_display.vertical_scroll_bar_type, Value::T);
    assert_eq!(new_display.vertical_scroll_bar_type, Value::T);
    assert_eq!(original_display.scroll_bar_height, 7);
    assert_eq!(new_display.scroll_bar_height, 7);
    assert_eq!(original_display.horizontal_scroll_bar_type, Value::NIL);
    assert_eq!(new_display.horizontal_scroll_bar_type, Value::NIL);
    assert!(original_display.scroll_bars_persistent);
    assert!(new_display.scroll_bars_persistent);
}

#[test]
fn split_window_resets_new_leaf_vscroll_state() {
    crate::test_utils::init_test_tracing();
    let mut mgr = FrameManager::new();
    let fid = mgr.create_frame("F1", 800, 600, BufferId(1));
    let original_wid = mgr.get(fid).unwrap().window_list()[0];

    if let Some(Window::Leaf {
        vscroll,
        preserve_vscroll_p,
        ..
    }) = mgr
        .get_mut(fid)
        .and_then(|frame| frame.find_window_mut(original_wid))
    {
        *vscroll = -19;
        *preserve_vscroll_p = true;
    }

    let new_wid = mgr
        .split_window(
            fid,
            original_wid,
            SplitDirection::Horizontal,
            BufferId(2),
            None,
            SplitPlacement::AfterTarget,
        )
        .expect("split");

    let frame = mgr.get(fid).unwrap();
    let Window::Leaf {
        vscroll: original_vscroll,
        preserve_vscroll_p: original_preserve,
        ..
    } = frame.find_window(original_wid).unwrap()
    else {
        panic!("expected original leaf");
    };
    let Window::Leaf {
        vscroll: new_vscroll,
        preserve_vscroll_p: new_preserve,
        ..
    } = frame.find_window(new_wid).unwrap()
    else {
        panic!("expected new leaf");
    };

    assert_eq!(*original_vscroll, -19);
    assert!(*original_preserve);
    assert_eq!(*new_vscroll, 0);
    assert!(!*new_preserve);
}

#[test]
fn delete_window() {
    crate::test_utils::init_test_tracing();
    let mut mgr = FrameManager::new();
    let fid = mgr.create_frame("F1", 800, 600, BufferId(1));
    let wid = mgr.get(fid).unwrap().window_list()[0];

    // Split first.
    let new_wid = mgr
        .split_window(
            fid,
            wid,
            SplitDirection::Horizontal,
            BufferId(2),
            None,
            SplitPlacement::AfterTarget,
        )
        .unwrap();

    // Delete the new window.
    assert!(mgr.delete_window(fid, new_wid));
    assert_eq!(mgr.get(fid).unwrap().window_count(), 1);
}

#[test]
fn cannot_delete_last_window() {
    crate::test_utils::init_test_tracing();
    let mut mgr = FrameManager::new();
    let fid = mgr.create_frame("F1", 800, 600, BufferId(1));
    let wid = mgr.get(fid).unwrap().window_list()[0];

    assert!(!mgr.delete_window(fid, wid));
}

#[test]
fn select_window() {
    crate::test_utils::init_test_tracing();
    let mut mgr = FrameManager::new();
    let fid = mgr.create_frame("F1", 800, 600, BufferId(1));
    let wid = mgr.get(fid).unwrap().window_list()[0];

    let new_wid = mgr
        .split_window(
            fid,
            wid,
            SplitDirection::Horizontal,
            BufferId(2),
            None,
            SplitPlacement::AfterTarget,
        )
        .unwrap();

    assert!(mgr.get_mut(fid).unwrap().select_window(new_wid));
    assert_eq!(mgr.get(fid).unwrap().selected_window.0, new_wid.0,);
}

#[test]
fn window_at_coordinates() {
    crate::test_utils::init_test_tracing();
    let mut mgr = FrameManager::new();
    let fid = mgr.create_frame("F1", 800, 600, BufferId(1));
    let wid = mgr.get(fid).unwrap().window_list()[0];

    mgr.split_window(
        fid,
        wid,
        SplitDirection::Horizontal,
        BufferId(2),
        None,
        SplitPlacement::AfterTarget,
    );

    let frame = mgr.get(fid).unwrap();
    // Left half
    let left = frame.window_at(100.0, 300.0);
    assert!(left.is_some());
    // Right half
    let right = frame.window_at(600.0, 300.0);
    assert!(right.is_some());
    // Should be different windows
    assert_ne!(left, right);
}

#[test]
fn frame_columns_and_lines() {
    crate::test_utils::init_test_tracing();
    let mut mgr = FrameManager::new();
    let fid = mgr.create_frame("F1", 800, 600, BufferId(1));
    let frame = mgr.get(fid).unwrap();

    assert_eq!(frame.columns(), 100); // 800/8
    assert_eq!(frame.lines(), 37); // 600/16 = 37
}

#[test]
fn delete_frame() {
    crate::test_utils::init_test_tracing();
    let mut mgr = FrameManager::new();
    let fid = mgr.create_frame("F1", 800, 600, BufferId(1));
    assert_eq!(
        mgr.delete_frame(fid),
        FrameDeletion::Deleted {
            selected: SelectedFrameAfterDeletion::Cleared,
        }
    );
    assert!(mgr.get(fid).is_none());
    assert_eq!(mgr.delete_frame(fid), FrameDeletion::NotFound);
}

#[test]
fn frame_deletion_replacement_policy_distinguishes_mru_from_frame_list_order() {
    crate::test_utils::init_test_tracing();
    let mut mgr = FrameManager::new();
    let oldest = mgr.create_frame("oldest", 80, 25, BufferId(1));
    let middle = mgr.create_frame("middle", 80, 25, BufferId(2));
    let newest = mgr.create_frame("newest", 80, 25, BufferId(3));
    let oldest_window = mgr.get(oldest).expect("oldest frame").selected_window;

    mgr.note_window_selected(oldest_window);
    assert!(mgr.select_frame(newest));

    assert_eq!(
        mgr.replacement_frame_for_deletion(newest, FrameDeletionSelectionPolicy::MostRecentlyUsed,),
        Some(oldest)
    );
    assert_eq!(
        mgr.replacement_frame_for_deletion(newest, FrameDeletionSelectionPolicy::FrameListOrder,),
        Some(middle)
    );
}

#[test]
fn navigation_intents_are_scoped_and_acknowledged_by_identity() {
    crate::test_utils::init_test_tracing();
    let mut manager = FrameManager::new();
    let frame_id = manager.create_frame("intent-frame", 80, 24, BufferId(1));
    let window_id = manager.get(frame_id).expect("frame").selected_window;

    let first_window_intent =
        manager.record_window_navigation_intent(window_id, TransitionDirection::Backward);
    let frame_intent =
        manager.record_frame_navigation_intent(frame_id, TransitionDirection::Forward);

    assert_eq!(
        manager.pending_window_navigation_intent(window_id),
        Some(first_window_intent)
    );
    assert_eq!(
        manager.pending_frame_navigation_intent(frame_id),
        Some(frame_intent)
    );

    let newer_same_direction =
        manager.record_window_navigation_intent(window_id, TransitionDirection::Backward);
    assert_ne!(first_window_intent, newer_same_direction);
    manager.acknowledge_window_navigation_intent(window_id, first_window_intent);
    assert_eq!(
        manager.pending_window_navigation_intent(window_id),
        Some(newer_same_direction),
        "an old presentation must not consume newer same-direction intent"
    );

    manager.acknowledge_window_navigation_intent(window_id, newer_same_direction);
    manager.acknowledge_frame_navigation_intent(frame_id, frame_intent);
    assert_eq!(manager.pending_window_navigation_intent(window_id), None);
    assert_eq!(manager.pending_frame_navigation_intent(frame_id), None);
}

#[test]
fn multiple_frames() {
    crate::test_utils::init_test_tracing();
    let mut mgr = FrameManager::new();
    let f1 = mgr.create_frame("F1", 800, 600, BufferId(1));
    let f2 = mgr.create_frame("F2", 1024, 768, BufferId(2));

    assert_eq!(mgr.frame_list().len(), 2);
    assert!(mgr.select_frame(f2));
    assert_eq!(mgr.selected_frame().unwrap().id, f2);

    assert!(mgr.delete_frame(f1).was_deleted());
    assert_eq!(mgr.frame_list().len(), 1);
}

#[test]
fn terminal_top_frame_survives_selecting_a_frame_on_another_terminal() {
    crate::test_utils::init_test_tracing();
    let mut mgr = FrameManager::new();
    let gui = mgr.create_frame_on_terminal("GUI", 0, 800, 600, BufferId(1));
    let first_tty = mgr.create_frame_on_terminal("TTY-1", 7, 80, 25, BufferId(2));
    let second_tty = mgr.create_frame_on_terminal("TTY-2", 7, 80, 25, BufferId(3));

    assert_eq!(mgr.top_frame_on_terminal(7), Some(first_tty));
    assert!(mgr.select_frame(second_tty));
    assert_eq!(mgr.top_frame_on_terminal(7), Some(second_tty));

    assert!(mgr.select_frame(gui));
    assert_eq!(
        mgr.top_frame_on_terminal(7),
        Some(second_tty),
        "another terminal's selection must not erase this TTY's top frame"
    );

    assert!(mgr.delete_frame(second_tty).was_deleted());
    assert_eq!(mgr.top_frame_on_terminal(7), Some(first_tty));
}

#[test]
fn select_frame_retargets_focus_redirections_from_previous_selection() {
    crate::test_utils::init_test_tracing();
    let mut mgr = FrameManager::new();
    let selected = mgr.create_frame("F1", 800, 600, BufferId(1));
    let redirected_to_selected = mgr.create_frame("F2", 800, 600, BufferId(2));
    let untouched = mgr.create_frame("F3", 800, 600, BufferId(3));

    mgr.get_mut(redirected_to_selected).unwrap().focus_frame = Value::make_frame(selected.0);
    mgr.get_mut(untouched).unwrap().focus_frame = Value::NIL;

    assert!(mgr.select_frame(redirected_to_selected));
    assert_eq!(
        mgr.get(redirected_to_selected).unwrap().focus_frame_value(),
        Value::make_frame(redirected_to_selected.0)
    );
    assert_eq!(mgr.get(untouched).unwrap().focus_frame_value(), Value::NIL);
}

#[test]
fn rect_contains() {
    crate::test_utils::init_test_tracing();
    let r = Rect::new(10.0, 20.0, 100.0, 50.0);
    assert!(r.contains(10.0, 20.0));
    assert!(r.contains(50.0, 40.0));
    assert!(!r.contains(9.0, 20.0));
    assert!(!r.contains(110.0, 70.0));
}

#[test]
fn find_window_frame_id() {
    crate::test_utils::init_test_tracing();
    let mut mgr = FrameManager::new();
    let fid = mgr.create_frame("F1", 800, 600, BufferId(1));
    let wid = mgr.get(fid).unwrap().window_list()[0];

    assert_eq!(mgr.find_window_frame_id(wid), Some(fid));
    assert_eq!(mgr.find_window_frame_id(WindowId(99999)), None);
}

#[test]
fn is_live_window_id() {
    crate::test_utils::init_test_tracing();
    let mut mgr = FrameManager::new();
    let fid = mgr.create_frame("F1", 800, 600, BufferId(1));
    let wid = mgr.get(fid).unwrap().window_list()[0];

    assert!(mgr.is_live_window_id(wid));
    assert!(!mgr.is_live_window_id(WindowId(99999)));
}

#[test]
fn window_parameters() {
    crate::test_utils::init_test_tracing();
    let mut mgr = FrameManager::new();
    let fid = mgr.create_frame("F1", 800, 600, BufferId(1));
    let wid = mgr.get(fid).unwrap().window_list()[0];

    let key = Value::symbol("my-param");
    let val = Value::fixnum(42);

    // Initially no parameter
    assert!(mgr.window_parameter(wid, &key).is_none());

    mgr.set_window_parameter(wid, key, val);
    assert_eq!(mgr.window_parameter(wid, &key), Some(Value::fixnum(42)));
}

#[test]
fn layout_freshness_admits_late_chrome_cache_and_source_writes_after_body() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let buffer_id = eval
        .buffer_manager()
        .current_buffer()
        .expect("current buffer")
        .id();
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("chrome-freshness", 800, 600, buffer_id);
    let window_id = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window;
    let before = eval
        .window_layout_attempt_freshness(frame_id, window_id, buffer_id)
        .expect("initial freshness");

    eval.frame_manager_mut().set_window_parameter(
        window_id,
        Value::symbol("tab-line-buffers"),
        Value::list(vec![Value::make_buffer(buffer_id)]),
    );
    eval.obarray_mut()
        .set_symbol_function("neomacs-test-chrome-lazy-load", Value::T);
    let after_chrome_cache = eval
        .window_layout_attempt_freshness(frame_id, window_id, buffer_id)
        .expect("freshness after chrome cache write");

    assert!(
        !before.remains_valid_across(&after_chrome_cache, WindowLayoutLispBoundary::BufferBody,)
    );
    assert!(
        before.remains_valid_across(&after_chrome_cache, WindowLayoutLispBoundary::WindowChrome,)
    );

    eval.buffer_manager_mut()
        .get_mut(buffer_id)
        .expect("buffer")
        .insert("body changed");
    let after_body_mutation = eval
        .window_layout_attempt_freshness(frame_id, window_id, buffer_id)
        .expect("freshness after body mutation");
    assert!(
        !after_chrome_cache
            .remains_valid_across(&after_body_mutation, WindowLayoutLispBoundary::BufferBody,)
    );
    assert!(
        after_chrome_cache
            .remains_valid_across(&after_body_mutation, WindowLayoutLispBoundary::WindowChrome,)
    );
    assert_ne!(after_chrome_cache, after_body_mutation);
}

#[test]
fn split_window_does_not_copy_window_parameters() {
    crate::test_utils::init_test_tracing();
    let mut mgr = FrameManager::new();
    let fid = mgr.create_frame("F1", 800, 600, BufferId(1));
    let wid = mgr.get(fid).unwrap().window_list()[0];
    let key = Value::symbol("my-param");

    mgr.set_window_parameter(wid, key, Value::fixnum(42));
    let new_wid = mgr
        .split_window(
            fid,
            wid,
            SplitDirection::Horizontal,
            BufferId(2),
            None,
            SplitPlacement::AfterTarget,
        )
        .expect("split");

    assert_eq!(mgr.window_parameter(wid, &key), Some(Value::fixnum(42)));
    assert_eq!(mgr.window_parameter(new_wid, &key), None);
}

#[test]
fn deleted_window_retains_window_parameters() {
    crate::test_utils::init_test_tracing();
    let mut mgr = FrameManager::new();
    let fid = mgr.create_frame("F1", 800, 600, BufferId(1));
    let wid = mgr.get(fid).unwrap().window_list()[0];
    let other = mgr
        .split_window(
            fid,
            wid,
            SplitDirection::Horizontal,
            BufferId(2),
            None,
            SplitPlacement::AfterTarget,
        )
        .expect("split");
    let key = Value::symbol("deleted-param");

    mgr.set_window_parameter(other, key, Value::fixnum(7));
    assert!(mgr.delete_window(fid, other));
    assert_eq!(mgr.window_parameter(other, &key), Some(Value::fixnum(7)));
}

#[test]
fn replace_buffer_in_windows() {
    crate::test_utils::init_test_tracing();
    let mut mgr = FrameManager::new();
    let fid = mgr.create_frame("F1", 800, 600, BufferId(1));
    let wid = mgr.get(fid).unwrap().window_list()[0];

    // Window should show buffer 1
    let frame = mgr.get(fid).unwrap();
    assert_eq!(
        frame.find_window(wid).unwrap().buffer_id(),
        Some(BufferId(1))
    );

    // Replace buffer 1 with buffer 2
    mgr.replace_buffer_in_windows(BufferId(1), BufferId(2));

    let frame = mgr.get(fid).unwrap();
    assert_eq!(
        frame.find_window(wid).unwrap().buffer_id(),
        Some(BufferId(2))
    );
}

#[test]
fn deep_split_and_delete() {
    crate::test_utils::init_test_tracing();
    let mut mgr = FrameManager::new();
    let fid = mgr.create_frame("F1", 800, 600, BufferId(1));
    let w1 = mgr.get(fid).unwrap().window_list()[0];

    // Split w1 horizontally → w2
    let w2 = mgr
        .split_window(
            fid,
            w1,
            SplitDirection::Horizontal,
            BufferId(2),
            None,
            SplitPlacement::AfterTarget,
        )
        .unwrap();

    // Split w2 vertically → w3
    let w3 = mgr
        .split_window(
            fid,
            w2,
            SplitDirection::Vertical,
            BufferId(3),
            None,
            SplitPlacement::AfterTarget,
        )
        .unwrap();

    assert_eq!(mgr.get(fid).unwrap().window_count(), 3);

    // Delete w3
    assert!(mgr.delete_window(fid, w3));
    assert_eq!(mgr.get(fid).unwrap().window_count(), 2);

    // Delete w2
    assert!(mgr.delete_window(fid, w2));
    assert_eq!(mgr.get(fid).unwrap().window_count(), 1);

    // w1 is the last one, can't delete
    assert!(!mgr.delete_window(fid, w1));
}

#[test]
fn note_window_selected_updates_use_time() {
    crate::test_utils::init_test_tracing();
    let mut mgr = FrameManager::new();
    let fid = mgr.create_frame("F1", 800, 600, BufferId(1));
    let w1 = mgr.get(fid).unwrap().window_list()[0];
    let w2 = mgr
        .split_window(
            fid,
            w1,
            SplitDirection::Horizontal,
            BufferId(2),
            None,
            SplitPlacement::AfterTarget,
        )
        .unwrap();

    let t1 = mgr.note_window_selected(w1);
    let t2 = mgr.note_window_selected(w2);
    // Each selection should get a monotonically increasing use-time
    assert!(t2 > t1);
}

#[test]
fn window_set_buffer_resets_position() {
    crate::test_utils::init_test_tracing();
    let mut mgr = FrameManager::new();
    let fid = mgr.create_frame("F1", 800, 600, BufferId(1));
    let wid = mgr.get(fid).unwrap().window_list()[0];

    // Modify point
    let frame = mgr.get_mut(fid).unwrap();
    if let Some(Window::Leaf { point, .. }) = frame.find_window_mut(wid) {
        *point = LispCharPos1::from_one_based_usize(100);
    }

    // Set buffer resets point to 1
    let frame = mgr.get_mut(fid).unwrap();
    if let Some(w) = frame.find_window_mut(wid) {
        w.set_buffer(BufferId(2));
    }

    let frame = mgr.get(fid).unwrap();
    let w = frame.find_window(wid).unwrap();
    if let Window::Leaf {
        point, buffer_id, ..
    } = w
    {
        assert_eq!(*buffer_id, BufferId(2));
        assert_eq!(*point, LispCharPos1::ONE);
    }
}

#[test]
fn window_start_marker_stays_before_insert_at_start() {
    crate::test_utils::init_test_tracing();
    let mut buffers = neovm_edit::buffer::BufferManager::new();
    let buffer_id = buffers.create_buffer("bob-test");
    buffers
        .insert_into_buffer(buffer_id, "line A\nline B\n")
        .expect("insert test text");
    buffers
        .goto_buffer_emacs_byte_pos(buffer_id, neovm_edit::buffer::EmacsBytePos::new(0))
        .expect("move point to beginning");

    let mut frames = FrameManager::new();
    let frame_id = frames.create_frame("F1", 800, 600, buffer_id);
    let selected_window = frames.get(frame_id).expect("frame").selected_window;
    {
        let frame = frames.get_mut(frame_id).expect("frame");
        let window = frame
            .find_window_mut(selected_window)
            .expect("selected window");
        let mut buffer_view = neovm_edit::buffer::BufferManagerMut::new(&mut buffers);
        crate::window::window_markers::attach_window_position_markers(&mut buffer_view, window);
    }

    buffers
        .insert_into_buffer(buffer_id, "X")
        .expect("insert before window start");
    crate::window::window_markers::sync_window_positions_from_markers(
        frames.get_mut(frame_id).expect("frame"),
        buffer_id,
    );

    let frame = frames.get(frame_id).expect("frame");
    let Window::Leaf { window_start, .. } = frame.find_window(selected_window).expect("window")
    else {
        panic!("selected window should be a leaf");
    };
    assert_eq!(*window_start, LispCharPos1::ONE);
}

#[test]
fn frame_resize_pixelwise_updates_window_tree_and_invalidates_display_state() {
    crate::test_utils::init_test_tracing();
    let mut mgr = FrameManager::new();
    let fid = mgr.create_frame("F1", 800, 600, BufferId(1));
    let w1 = mgr.get(fid).unwrap().window_list()[0];
    let w2 = mgr
        .split_window(
            fid,
            w1,
            SplitDirection::Horizontal,
            BufferId(2),
            None,
            SplitPlacement::AfterTarget,
        )
        .unwrap();

    let frame = mgr.get_mut(fid).unwrap();
    frame.char_width = 10.0;
    frame.char_height = 20.0;
    frame.commit_redisplay_cache_for_test(vec![WindowDisplaySnapshot {
        point_rows: None,
        window_id: w1,
        phys_cursor: Some(WindowCursorSnapshot {
            kind: WindowCursorKind::Bar,
            x: 7,
            y: 13,
            width: 9,
            height: 17,
            ascent: 12,
            row: 2,
            col: 5,
        }),
        ..WindowDisplaySnapshot::default()
    }]);

    frame
        .find_window_mut(w1)
        .unwrap()
        .set_window_end_from_positions(
            LispCharPos1::from_one_based_usize(200),
            EmacsBytePos::new(200),
            LispCharPos1::from_one_based_usize(50),
            EmacsBytePos::new(50),
            3,
        );
    frame
        .find_window_mut(w2)
        .unwrap()
        .set_window_end_from_positions(
            LispCharPos1::from_one_based_usize(200),
            EmacsBytePos::new(200),
            LispCharPos1::from_one_based_usize(60),
            EmacsBytePos::new(60),
            3,
        );

    // GNU resize_frame_windows uses one current FRAME_LINE_HEIGHT for the
    // ordinary minibuffer on a vertical resize, not its old 16px allocation.
    frame.resize_pixelwise(400, 260);

    assert_eq!(frame.width, 400);
    assert_eq!(frame.height, 260);
    assert!(frame.redisplay_snapshot(w1).is_none());
    assert!(frame.redisplay_snapshot(w2).is_none());
    assert!(
        frame
            .find_window(w1)
            .and_then(|window| window.display())
            .and_then(|display| display.phys_cursor.as_ref())
            .is_none()
    );
    assert_eq!(frame.parameter("width"), Some(Value::fixnum(40)));
    assert_eq!(frame.parameter("height"), Some(Value::fixnum(13)));

    let root_bounds = *frame.root_window().bounds();
    assert_eq!(root_bounds, Rect::new(0.0, 0.0, 400.0, 240.0));

    let mini_bounds = *frame.minibuffer_leaf.as_ref().unwrap().bounds();
    assert_eq!(mini_bounds, Rect::new(0.0, 240.0, 400.0, 20.0));

    assert_eq!(
        frame.find_window(w1).unwrap().bounds(),
        &Rect::new(0.0, 0.0, 200.0, 240.0)
    );
    assert_eq!(
        frame.find_window(w2).unwrap().bounds(),
        &Rect::new(200.0, 0.0, 200.0, 240.0)
    );
    assert_eq!(
        frame.find_window(w1).unwrap().window_end_valid(),
        Some(false)
    );
    assert_eq!(
        frame.find_window(w2).unwrap().window_end_valid(),
        Some(false)
    );
    assert_eq!(
        frame.minibuffer_leaf.as_ref().unwrap().window_end_valid(),
        Some(false)
    );
}

#[test]
fn frame_resize_pixelwise_noop_matrix_preserves_display_state_like_gnu() {
    crate::test_utils::init_test_tracing();

    #[derive(Clone, Copy, Debug)]
    enum FrameCase {
        GuiDefault,
        GuiWithChromeBars,
        GuiAfterLiveResizeTextLinesOverride,
        TtyBatchNoChrome,
        TtyInteractiveWithBars,
        ChildFrame,
        NoMinibuffer,
        MinibufferOnly,
    }

    let cases = [
        (FrameCase::GuiDefault, 640u32, 459u32),
        (FrameCase::GuiWithChromeBars, 640, 459),
        (FrameCase::GuiAfterLiveResizeTextLinesOverride, 640, 459),
        (FrameCase::TtyBatchNoChrome, 80, 24),
        (FrameCase::TtyInteractiveWithBars, 80, 24),
        (FrameCase::ChildFrame, 320, 204),
        (FrameCase::NoMinibuffer, 400, 255),
        (FrameCase::MinibufferOnly, 400, 17),
    ];

    for (case, width, height) in cases {
        let mut mgr = FrameManager::new();
        let parent_fid = mgr.create_frame("parent", 800, 600, BufferId(1));
        let fid = mgr.create_frame(
            "target",
            width.saturating_add(16),
            height.saturating_add(17),
            BufferId(1),
        );

        let w1 = mgr.get(fid).unwrap().window_list()[0];
        let frame = mgr.get_mut(fid).unwrap();
        match case {
            FrameCase::MinibufferOnly => {
                let root_id = frame.root_window().id();
                frame.minibuffer_leaf = None;
                frame.minibuffer_window = Some(root_id);
            }
            FrameCase::NoMinibuffer => {
                frame.minibuffer_leaf = None;
                frame.minibuffer_window = None;
            }
            _ => {}
        }
        match case {
            FrameCase::GuiDefault
            | FrameCase::GuiWithChromeBars
            | FrameCase::GuiAfterLiveResizeTextLinesOverride
            | FrameCase::NoMinibuffer
            | FrameCase::MinibufferOnly => {
                frame.set_window_system(Some(Value::symbol("neo")));
                frame.char_width = 8.0;
                frame.char_height = 17.0;
                if matches!(
                    case,
                    FrameCase::GuiWithChromeBars | FrameCase::GuiAfterLiveResizeTextLinesOverride
                ) {
                    frame.displays_chrome = true;
                    frame.set_parameter(Value::symbol("menu-bar-lines"), Value::fixnum(1));
                    frame.set_parameter(Value::symbol("tool-bar-lines"), Value::fixnum(1));
                    frame.set_parameter(Value::symbol("tab-bar-lines"), Value::fixnum(1));
                    frame.sync_tab_bar_height_from_parameters();
                    frame.sync_bar_heights_from_parameters();
                }
            }
            FrameCase::TtyBatchNoChrome => {
                frame.char_width = 1.0;
                frame.char_height = 1.0;
                frame.displays_chrome = false;
                frame.set_parameter(Value::symbol("menu-bar-lines"), Value::fixnum(1));
            }
            FrameCase::TtyInteractiveWithBars => {
                frame.char_width = 1.0;
                frame.char_height = 1.0;
                frame.displays_chrome = true;
                frame.set_parameter(Value::symbol("menu-bar-lines"), Value::fixnum(1));
                frame.set_parameter(Value::symbol("tab-bar-lines"), Value::fixnum(1));
                frame.sync_tab_bar_height_from_parameters();
                frame.sync_bar_heights_from_parameters();
            }
            FrameCase::ChildFrame => {
                frame.set_window_system(Some(Value::symbol("neo")));
                frame.char_width = 8.0;
                frame.char_height = 17.0;
                frame.parent_frame = Value::make_frame(parent_fid.0);
                frame.set_known_parameter(FrameParam::ParentFrame, frame.parent_frame);
            }
        }

        // 1. Perform a real resize to establish target geometry and parameters.
        frame.resize_pixelwise(width, height);
        if matches!(case, FrameCase::GuiAfterLiveResizeTextLinesOverride) {
            // Mirror `resize_live_gui_frame(..., include_tool_bar = true)` setting
            // `neovm--frame-text-lines` to the frame text-line count (including
            // minibuffer).
            frame.set_parameter(Value::symbol("neovm--frame-text-lines"), Value::fixnum(24));
        }

        // 2. Commit a published display snapshot + valid window-end + phys cursor.
        frame.commit_redisplay_cache_for_test(vec![WindowDisplaySnapshot {
            point_rows: None,
            window_id: w1,
            phys_cursor: Some(WindowCursorSnapshot {
                kind: WindowCursorKind::FilledBox,
                x: 0,
                y: 0,
                width: 8,
                height: 17,
                ascent: 13,
                row: 0,
                col: 0,
            }),
            ..WindowDisplaySnapshot::default()
        }]);
        frame
            .find_window_mut(w1)
            .unwrap()
            .set_window_end_from_positions(
                LispCharPos1::from_one_based_usize(16),
                EmacsBytePos::new(16),
                LispCharPos1::from_one_based_usize(16),
                EmacsBytePos::new(16),
                2,
            );

        // 3. No-op resize_pixelwise(w, h) + unchanged bar-height/area syncs must
        //    preserve published display state (GNU `adjust_frame_size`,
        //    `src/frame.c:1014-1026`).
        frame.resize_pixelwise(width, height);
        assert!(
            frame.redisplay_snapshot(w1).is_some(),
            "{case:?}: no-op resize_pixelwise must preserve redisplay_snapshot"
        );
        assert_eq!(
            frame.find_window(w1).unwrap().window_end_valid(),
            Some(true),
            "{case:?}: no-op resize_pixelwise must preserve window_end_valid"
        );
        assert!(
            frame
                .find_window(w1)
                .and_then(|window| window.display())
                .and_then(|display| display.phys_cursor.as_ref())
                .is_some(),
            "{case:?}: no-op resize_pixelwise must preserve phys_cursor"
        );

        frame.sync_tab_bar_height_from_parameters();
        frame.sync_bar_heights_from_parameters();
        frame.sync_window_area_bounds();
        assert!(
            frame.redisplay_snapshot(w1).is_some(),
            "{case:?}: unchanged bar/area sync must preserve redisplay_snapshot"
        );
        assert_eq!(
            frame.find_window(w1).unwrap().window_end_valid(),
            Some(true),
            "{case:?}: unchanged bar/area sync must preserve window_end_valid"
        );

        // 4. Control: a real size change still invalidates published display state.
        frame.resize_pixelwise(width + 16, height + 17);
        assert!(
            frame.redisplay_snapshot(w1).is_none(),
            "{case:?}: real resize_pixelwise must clear redisplay_snapshot"
        );
        assert_eq!(
            frame.find_window(w1).unwrap().window_end_valid(),
            Some(false),
            "{case:?}: real resize_pixelwise must invalidate window_end_valid"
        );
    }
}

#[test]
fn resize_pixelwise_minibuffer_only_does_not_add_minibuffer_line() {
    crate::test_utils::init_test_tracing();
    let mut mgr = FrameManager::new();
    let fid = mgr.create_frame("mini", 100, 60, BufferId(1));
    let frame = mgr.get_mut(fid).expect("frame");
    frame.set_window_system(Some(Value::symbol("x")));
    frame.char_height = 15.0;
    let root_window_id = frame.root_window().id();
    frame.minibuffer_leaf = None;
    frame.minibuffer_window = Some(root_window_id);

    frame.resize_pixelwise(100, 60);

    assert_eq!(frame.parameter("height"), Some(Value::fixnum(4)));
    assert_eq!(
        frame.parameter("neovm--frame-text-lines"),
        Some(Value::fixnum(4))
    );
}

fn expanded_mini_frame_for_resize_control() -> FrameManager {
    let mut frames = FrameManager::new();
    let fid = frames.create_frame("expanded-mini-resize", 80, 29, BufferId(1));
    let frame = frames.get_mut(fid).expect("frame");
    frame.char_width = 1.0;
    frame.char_height = 1.0;
    frame.shrink_mini_window();
    frame.grow_mini_window_with_max_lines(10, 20.0);
    assert_eq!(
        frame
            .minibuffer_leaf
            .as_ref()
            .expect("mini")
            .bounds()
            .height,
        11.0
    );
    frames
}

#[test]
fn width_only_frame_resize_preserves_expanded_minibuffer_height() {
    crate::test_utils::init_test_tracing();
    let mut frames = expanded_mini_frame_for_resize_control();
    let frame = frames.selected_frame_mut().expect("frame");
    frame.resize_pixelwise(100, 29);
    assert_eq!(
        frame
            .minibuffer_leaf
            .as_ref()
            .expect("mini")
            .bounds()
            .height,
        11.0
    );
    assert_eq!(
        frame.minibuffer_leaf.as_ref().expect("mini").bounds().width,
        100.0
    );
}

#[test]
fn same_size_frame_refresh_preserves_expanded_minibuffer_height() {
    crate::test_utils::init_test_tracing();
    let mut frames = expanded_mini_frame_for_resize_control();
    let frame = frames.selected_frame_mut().expect("frame");
    frame.resize_pixelwise(80, 29);
    assert_eq!(
        frame
            .minibuffer_leaf
            .as_ref()
            .expect("mini")
            .bounds()
            .height,
        11.0
    );
}

#[test]
fn font_geometry_refresh_preserves_expanded_minibuffer_pixel_allocation() {
    crate::test_utils::init_test_tracing();
    let mut frames = expanded_mini_frame_for_resize_control();
    let frame = frames.selected_frame_mut().expect("frame");
    frame.char_width = 2.0;
    frame.refresh_geometry_for_changed_font(&neovm_edit::buffer::BufferManager::new());
    assert_eq!(
        frame
            .minibuffer_leaf
            .as_ref()
            .expect("mini")
            .bounds()
            .height,
        11.0
    );
}

#[test]
fn frame_resize_discards_geometry_dependent_auto_hscroll() {
    crate::test_utils::init_test_tracing();
    let mut mgr = FrameManager::new();
    let fid = mgr.create_frame("posframe", 9, 19, BufferId(1));
    let frame = mgr.get_mut(fid).expect("frame");
    let window = frame
        .find_window_mut(frame.selected_window)
        .expect("selected window");
    let Window::Leaf {
        hscroll,
        min_hscroll,
        suspend_auto_hscroll,
        ..
    } = window
    else {
        panic!("selected window should be a leaf");
    };
    // A current-line auto-hscroll pass ran while the child frame was only one
    // column wide.  The offset is derived from that geometry, not user intent.
    *hscroll = 15;
    *min_hscroll = 0;
    *suspend_auto_hscroll = false;

    frame.resize_pixelwise(1_955, 376);

    assert_eq!(
        frame
            .find_window(frame.selected_window)
            .expect("selected window")
            .hscroll(),
        0,
        "a resized child frame must not present an auto-hscroll offset computed for its bootstrap size"
    );
}

#[test]
fn frame_resize_preserves_manual_hscroll() {
    crate::test_utils::init_test_tracing();
    let mut mgr = FrameManager::new();
    let fid = mgr.create_frame("manual-hscroll", 800, 600, BufferId(1));
    let frame = mgr.get_mut(fid).expect("frame");
    let window = frame
        .find_window_mut(frame.selected_window)
        .expect("selected window");
    let Window::Leaf {
        hscroll,
        min_hscroll,
        suspend_auto_hscroll,
        ..
    } = window
    else {
        panic!("selected window should be a leaf");
    };
    // Mirrors `(set-window-hscroll WINDOW 12)`: GNU marks this state as
    // suspended so redisplay does not reinterpret an explicit user offset.
    *hscroll = 12;
    // Keep the automatic lower bound distinct: resetting every window to
    // min_hscroll would erase the explicit offset and must fail this test.
    *min_hscroll = 0;
    *suspend_auto_hscroll = true;

    frame.resize_pixelwise(1_200, 700);

    assert_eq!(
        frame
            .find_window(frame.selected_window)
            .expect("selected window")
            .hscroll(),
        12
    );
}

#[test]
fn frame_resize_pixelwise_preserves_fixed_width_side_window() {
    crate::test_utils::init_test_tracing();
    let mut mgr = FrameManager::new();
    let fid = mgr.create_frame("F1", 400, 260, BufferId(1));
    let frame = mgr.get_mut(fid).unwrap();
    frame.char_width = 10.0;
    frame.char_height = 20.0;
    let w1 = mgr.get(fid).unwrap().window_list()[0];
    let side = mgr
        .split_window(
            fid,
            w1,
            SplitDirection::Horizontal,
            BufferId(2),
            Some(200),
            SplitPlacement::BeforeTarget,
        )
        .unwrap();

    let frame = mgr.get_mut(fid).unwrap();
    frame
        .find_window_mut(side)
        .unwrap()
        .set_fixed_width_cols(20);

    frame.resize_pixelwise(800, 260);

    assert_eq!(
        frame.find_window(side).unwrap().bounds(),
        &Rect::new(0.0, 0.0, 200.0, 244.0)
    );
    assert_eq!(
        frame.find_window(w1).unwrap().bounds(),
        &Rect::new(200.0, 0.0, 600.0, 244.0)
    );
}

#[test]
fn frame_resize_pixelwise_preserves_flexible_window_proportions() {
    crate::test_utils::init_test_tracing();
    let mut mgr = FrameManager::new();
    let fid = mgr.create_frame("F1", 800, 600, BufferId(1));
    let frame = mgr.get_mut(fid).unwrap();
    frame.char_width = 10.0;
    frame.char_height = 20.0;
    let main = mgr.get(fid).unwrap().window_list()[0];
    let side = mgr
        .split_window(
            fid,
            main,
            SplitDirection::Horizontal,
            BufferId(2),
            Some(200),
            SplitPlacement::BeforeTarget,
        )
        .unwrap();

    let frame = mgr.get_mut(fid).unwrap();
    // GNU resize_frame_windows uses one current FRAME_LINE_HEIGHT for the
    // ordinary minibuffer on a vertical resize, not its old 16px allocation.
    frame.resize_pixelwise(800, 260);

    assert_eq!(
        frame.find_window(side).unwrap().bounds(),
        &Rect::new(0.0, 0.0, 200.0, 240.0)
    );
    assert_eq!(
        frame.find_window(main).unwrap().bounds(),
        &Rect::new(200.0, 0.0, 600.0, 240.0)
    );
}

#[test]
fn completed_redisplay_syncs_live_window_cursor_state() {
    crate::test_utils::init_test_tracing();
    let mut mgr = FrameManager::new();
    let fid = mgr.create_frame("F1", 800, 600, BufferId(1));
    let wid = mgr.get(fid).unwrap().selected_window;
    let cursor = WindowCursorSnapshot {
        kind: WindowCursorKind::Bar,
        x: 11,
        y: 29,
        width: 3,
        height: 16,
        ascent: 12,
        row: 1,
        col: 4,
    };
    let output_cursor = WindowCursorPos {
        x: 44,
        y: 29,
        row: 1,
        col: 8,
    };

    let frame = mgr.get_mut(fid).unwrap();
    frame.commit_redisplay_cache_for_test(vec![WindowDisplaySnapshot {
        point_rows: None,
        window_id: wid,
        phys_cursor: Some(cursor.clone()),
        rows: vec![DisplayRowSnapshot {
            truncated_end_buffer_pos: None,
            row: 1,
            y: 29,
            height: 16,
            extra_line_spacing: 0,
            start_x: 0,
            start_col: 0,
            end_x: output_cursor.x,
            end_col: output_cursor.col,
            start_buffer_pos: Some(neovm_edit::buffer::LispCharPos1::new(1)),
            end_buffer_pos: Some(neovm_edit::buffer::LispCharPos1::new(8)),
            end_source: Default::default(),
            leading_skip: Default::default(),
            scrolled_start: None,
            fringe: Default::default(),
        }],
        ..WindowDisplaySnapshot::default()
    }]);

    let display = frame
        .find_window(wid)
        .and_then(|window| window.display())
        .expect("window display state");
    let cursor_pos = WindowCursorPos::from_snapshot(&cursor);
    assert!(display.phys_cursor_on_p);
    assert_eq!(display.phys_cursor_type, WindowCursorKind::Bar);
    assert!(!display.last_cursor_off_p);
    assert_eq!(display.last_cursor_vpos, cursor.row);
    assert_eq!(display.cursor.as_ref(), Some(&cursor_pos));
    assert_eq!(display.phys_cursor.as_ref(), Some(&cursor));
    assert_eq!(display.output_cursor.as_ref(), Some(&output_cursor));
}

#[test]
fn completed_redisplay_replaces_old_output_cursor_progress() {
    crate::test_utils::init_test_tracing();
    let mut mgr = FrameManager::new();
    let fid = mgr.create_frame("F1", 800, 600, BufferId(1));
    let wid = mgr.get(fid).unwrap().selected_window;
    let frame = mgr.get_mut(fid).unwrap();

    frame.commit_redisplay_cache_for_test(vec![WindowDisplaySnapshot {
        point_rows: None,
        window_id: wid,
        rows: vec![DisplayRowSnapshot {
            truncated_end_buffer_pos: None,
            row: 1,
            y: 29,
            height: 16,
            extra_line_spacing: 0,
            start_x: 0,
            start_col: 0,
            end_x: 44,
            end_col: 8,
            start_buffer_pos: Some(neovm_edit::buffer::LispCharPos1::new(1)),
            end_buffer_pos: Some(neovm_edit::buffer::LispCharPos1::new(8)),
            end_source: Default::default(),
            leading_skip: Default::default(),
            scrolled_start: None,
            fringe: Default::default(),
        }],
        ..WindowDisplaySnapshot::default()
    }]);

    frame.commit_redisplay_cache_for_test(vec![WindowDisplaySnapshot {
        point_rows: None,
        window_id: wid,
        rows: vec![DisplayRowSnapshot {
            truncated_end_buffer_pos: None,
            row: 3,
            y: 61,
            height: 16,
            extra_line_spacing: 0,
            start_x: 0,
            start_col: 0,
            end_x: 88,
            end_col: 12,
            start_buffer_pos: Some(neovm_edit::buffer::LispCharPos1::new(20)),
            end_buffer_pos: Some(neovm_edit::buffer::LispCharPos1::new(32)),
            end_source: Default::default(),
            leading_skip: Default::default(),
            scrolled_start: None,
            fringe: Default::default(),
        }],
        ..WindowDisplaySnapshot::default()
    }]);

    let display = frame
        .find_window(wid)
        .and_then(|window| window.display())
        .expect("window display state");
    assert_eq!(
        display.output_cursor,
        Some(WindowCursorPos {
            x: 88,
            y: 61,
            row: 3,
            col: 12,
        })
    );
}

#[test]
fn cache_only_fixture_preserves_live_window_cursor_state() {
    crate::test_utils::init_test_tracing();
    let mut mgr = FrameManager::new();
    let fid = mgr.create_frame("F1", 800, 600, BufferId(1));
    let wid = mgr.get(fid).unwrap().selected_window;
    let cursor = WindowCursorSnapshot {
        kind: WindowCursorKind::Bar,
        x: 11,
        y: 29,
        width: 3,
        height: 16,
        ascent: 12,
        row: 1,
        col: 4,
    };
    let cursor_pos = WindowCursorPos::from_snapshot(&cursor);
    let output_cursor = WindowCursorPos {
        x: 44,
        y: 29,
        row: 1,
        col: 8,
    };
    let snapshot = WindowDisplaySnapshot {
        point_rows: None,
        window_id: wid,
        phys_cursor: Some(cursor.clone()),
        rows: vec![DisplayRowSnapshot {
            truncated_end_buffer_pos: None,
            row: 1,
            y: 29,
            height: 16,
            extra_line_spacing: 0,
            start_x: 0,
            start_col: 0,
            end_x: output_cursor.x,
            end_col: output_cursor.col,
            start_buffer_pos: Some(neovm_edit::buffer::LispCharPos1::new(1)),
            end_buffer_pos: Some(neovm_edit::buffer::LispCharPos1::new(8)),
            end_source: Default::default(),
            leading_skip: Default::default(),
            scrolled_start: None,
            fringe: Default::default(),
        }],
        ..WindowDisplaySnapshot::default()
    };

    let frame = mgr.get_mut(fid).unwrap();
    frame.begin_display_output_pass();
    frame.replay_window_output_snapshot(&snapshot);
    frame.replace_redisplay_cache_for_test(vec![WindowDisplaySnapshot {
        point_rows: None,
        window_id: wid,
        phys_cursor: None,
        ..WindowDisplaySnapshot::default()
    }]);

    let display = frame
        .find_window(wid)
        .and_then(|window| window.display())
        .expect("window display state");
    assert_eq!(display.cursor.as_ref(), Some(&cursor_pos));
    assert_eq!(display.output_cursor.as_ref(), Some(&output_cursor));
    assert_eq!(display.phys_cursor.as_ref(), Some(&cursor));
    assert_eq!(
        frame
            .redisplay_snapshot(wid)
            .and_then(|snapshot| snapshot.phys_cursor.as_ref()),
        None
    );
}

#[test]
fn no_op_set_window_vscroll_preserves_display_snapshot() {
    crate::test_utils::init_test_tracing();
    let mut mgr = FrameManager::new();
    let fid = mgr.create_frame("F1", 800, 600, BufferId(1));
    let wid = mgr.get(fid).unwrap().selected_window;
    {
        let frame = mgr.get_mut(fid).unwrap();
        frame.set_window_system(Some(Value::symbol("x")));
        frame.replace_redisplay_cache_for_test(vec![WindowDisplaySnapshot {
            point_rows: None,
            window_id: wid,
            points: vec![DisplayPointSnapshot {
                role: DisplayPointRole::Glyph,
                buffer_pos: neovm_edit::buffer::LispCharPos1::new(5),
                x: 64,
                y: 0,
                width: 16,
                height: 33,
                row: 0,
                col: 4,
            }],
            rows: vec![DisplayRowSnapshot {
                truncated_end_buffer_pos: None,
                row: 0,
                y: 0,
                height: 33,
                extra_line_spacing: 0,
                start_x: 0,
                start_col: 0,
                end_x: 96,
                end_col: 6,
                start_buffer_pos: Some(neovm_edit::buffer::LispCharPos1::new(1)),
                end_buffer_pos: Some(neovm_edit::buffer::LispCharPos1::new(6)),
                end_source: Default::default(),
                leading_skip: Default::default(),
                scrolled_start: None,
                fringe: Default::default(),
            }],
            ..WindowDisplaySnapshot::default()
        }]);
    }

    let returned = mgr.set_window_vscroll(wid, 0.0, true, true);

    assert_eq!(returned, Some(Value::fixnum(0)));
    assert!(
        mgr.get(fid)
            .and_then(|frame| frame.redisplay_snapshot(wid))
            .and_then(|snapshot| {
                snapshot.point_for_buffer_pos(neovm_edit::buffer::LispCharPos1::new(5))
            })
            .is_some(),
        "GNU Fset_window_vscroll only invalidates redisplay when vscroll changes"
    );
}

#[test]
fn completed_redisplay_preserves_logical_cursor_without_physical_cursor() {
    crate::test_utils::init_test_tracing();
    let mut mgr = FrameManager::new();
    let fid = mgr.create_frame("F1", 800, 600, BufferId(1));
    let wid = mgr.get(fid).unwrap().selected_window;
    let logical_cursor = WindowCursorPos {
        x: 24,
        y: 16,
        row: 1,
        col: 3,
    };

    let frame = mgr.get_mut(fid).unwrap();
    frame.commit_redisplay_cache_for_test(vec![WindowDisplaySnapshot {
        point_rows: None,
        window_id: wid,
        logical_cursor: Some(logical_cursor),
        rows: vec![DisplayRowSnapshot {
            truncated_end_buffer_pos: None,
            row: 1,
            y: 16,
            height: 16,
            extra_line_spacing: 0,
            start_x: 0,
            start_col: 0,
            end_x: 64,
            end_col: 8,
            start_buffer_pos: Some(neovm_edit::buffer::LispCharPos1::new(10)),
            end_buffer_pos: Some(neovm_edit::buffer::LispCharPos1::new(18)),
            end_source: Default::default(),
            leading_skip: Default::default(),
            scrolled_start: None,
            fringe: Default::default(),
        }],
        ..WindowDisplaySnapshot::default()
    }]);

    let display = frame
        .find_window(wid)
        .and_then(|window| window.display())
        .expect("window display state");
    assert_eq!(display.cursor, Some(logical_cursor));
    assert_eq!(
        display.output_cursor,
        Some(WindowCursorPos {
            x: 64,
            y: 16,
            row: 1,
            col: 8,
        })
    );
    assert_eq!(display.phys_cursor, None);
    assert_eq!(display.phys_cursor_type, WindowCursorKind::NoCursor);
    assert!(!display.phys_cursor_on_p);
}

#[test]
fn completed_redisplay_commits_last_cursor_visibility_state() {
    crate::test_utils::init_test_tracing();
    let mut mgr = FrameManager::new();
    let fid = mgr.create_frame("F1", 800, 600, BufferId(1));
    let wid = mgr.get(fid).unwrap().selected_window;
    let cursor = WindowCursorSnapshot {
        kind: WindowCursorKind::FilledBox,
        x: 4,
        y: 8,
        width: 8,
        height: 16,
        ascent: 12,
        row: 0,
        col: 0,
    };

    let frame = mgr.get_mut(fid).unwrap();
    let display = frame
        .find_window_mut(wid)
        .and_then(|window| window.display_mut())
        .expect("window display state");
    display.cursor_off_p = true;

    frame.commit_redisplay_cache_for_test(vec![WindowDisplaySnapshot {
        point_rows: None,
        window_id: wid,
        phys_cursor: Some(cursor),
        ..WindowDisplaySnapshot::default()
    }]);

    let display = frame
        .find_window(wid)
        .and_then(|window| window.display())
        .expect("window display state");
    assert!(display.cursor_off_p);
    assert!(display.last_cursor_off_p);
}

#[test]
fn clear_physical_cursor_state_preserves_committed_cursor_history() {
    let cursor = WindowCursorSnapshot {
        kind: WindowCursorKind::FilledBox,
        x: 9,
        y: 21,
        width: 8,
        height: 16,
        ascent: 12,
        row: 2,
        col: 5,
    };
    let snapshot = WindowDisplaySnapshot {
        point_rows: None,
        window_id: WindowId(1),
        phys_cursor: Some(cursor.clone()),
        rows: vec![DisplayRowSnapshot {
            truncated_end_buffer_pos: None,
            row: 2,
            y: 21,
            height: 16,
            extra_line_spacing: 0,
            start_x: 0,
            start_col: 0,
            end_x: 9,
            end_col: 5,
            start_buffer_pos: Some(neovm_edit::buffer::LispCharPos1::new(11)),
            end_buffer_pos: Some(neovm_edit::buffer::LispCharPos1::new(11)),
            end_source: Default::default(),
            leading_skip: Default::default(),
            scrolled_start: None,
            fringe: Default::default(),
        }],
        ..WindowDisplaySnapshot::default()
    };
    let mut display = WindowDisplayState::default();
    display.begin_output_pass();
    display.install_logical_cursor(Some(WindowCursorPos::from_snapshot(&cursor)));
    {
        let mut update = WindowOutputUpdate::new(&mut display);
        update.replay_output_rows(&snapshot.rows);
    }
    display.apply_physical_cursor_snapshot(Some(cursor.clone()));
    display.commit_completed_redisplay();

    display.clear_physical_cursor_state();

    let cursor_pos = WindowCursorPos::from_snapshot(&cursor);
    assert_eq!(display.cursor, Some(cursor_pos));
    assert_eq!(display.output_cursor, Some(cursor_pos));
    assert_eq!(display.phys_cursor, None);
    assert_eq!(display.phys_cursor_type, WindowCursorKind::NoCursor);
    assert!(!display.phys_cursor_on_p);
    assert!(!display.last_cursor_off_p);
    assert_eq!(display.last_cursor_vpos, cursor.row);
}

#[test]
fn begin_output_pass_preserves_committed_output_cursor_until_next_commit() {
    let cursor = WindowCursorSnapshot {
        kind: WindowCursorKind::FilledBox,
        x: 9,
        y: 21,
        width: 8,
        height: 16,
        ascent: 12,
        row: 2,
        col: 5,
    };
    let cursor_pos = WindowCursorPos::from_snapshot(&cursor);
    let mut display = WindowDisplayState::default();

    display.install_logical_cursor(Some(cursor_pos));
    display.output_cursor_to(cursor_pos);
    display.apply_physical_cursor_snapshot(Some(cursor.clone()));

    display.begin_output_pass();

    assert_eq!(display.cursor, None);
    assert_eq!(display.output_cursor, Some(cursor_pos));
    assert_eq!(display.phys_cursor, None);
    assert_eq!(display.phys_cursor_type, WindowCursorKind::NoCursor);
    assert!(!display.phys_cursor_on_p);
}

#[test]
fn begin_window_output_update_clears_output_cursor_for_active_window() {
    let cursor = WindowCursorSnapshot {
        kind: WindowCursorKind::FilledBox,
        x: 9,
        y: 21,
        width: 8,
        height: 16,
        ascent: 12,
        row: 2,
        col: 5,
    };
    let cursor_pos = WindowCursorPos::from_snapshot(&cursor);
    let mut display = WindowDisplayState::default();

    display.install_logical_cursor(Some(cursor_pos));
    display.output_cursor_to(cursor_pos);
    display.apply_physical_cursor_snapshot(Some(cursor));

    display.begin_window_output_update();

    assert_eq!(display.cursor, None);
    assert_eq!(display.output_cursor, None);
    assert_eq!(display.phys_cursor, None);
    assert_eq!(display.phys_cursor_type, WindowCursorKind::NoCursor);
    assert!(!display.phys_cursor_on_p);
}

#[test]
fn output_cursor_tracks_explicit_output_lifecycle() {
    let logical_cursor = WindowCursorPos {
        x: 12,
        y: 24,
        row: 1,
        col: 3,
    };
    let mut display = WindowDisplayState::default();

    display.install_logical_cursor(Some(logical_cursor));
    assert_eq!(display.cursor, Some(logical_cursor));
    assert_eq!(display.output_cursor, None);

    display.output_cursor_to(logical_cursor);
    assert_eq!(display.output_cursor, Some(logical_cursor));

    display.output_cursor_to(WindowCursorPos {
        x: 36,
        y: 24,
        row: 1,
        col: 6,
    });
    assert_eq!(
        display.output_cursor,
        Some(WindowCursorPos {
            x: 36,
            y: 24,
            row: 1,
            col: 6,
        })
    );
    assert_eq!(display.cursor, Some(logical_cursor));
}

#[test]
fn completed_redisplay_preserves_point_row_history_over_output_progress() {
    let mut display = WindowDisplayState::default();
    display.install_logical_cursor(Some(WindowCursorPos {
        x: 12,
        y: 24,
        row: 1,
        col: 3,
    }));
    display.output_cursor_to(WindowCursorPos {
        x: 80,
        y: 72,
        row: 4,
        col: 9,
    });

    display.commit_completed_redisplay();

    // GNU xdisp.c commits `w->last_cursor_vpos = w->cursor.vpos`, so live
    // output progress must not override the window's logical cursor row.
    assert_eq!(display.last_cursor_vpos, 1);
}

#[test]
fn output_pass_commits_output_cursor_from_row_geometry() {
    let cursor = WindowCursorSnapshot {
        kind: WindowCursorKind::Bar,
        x: 44,
        y: 32,
        width: 3,
        height: 16,
        ascent: 12,
        row: 2,
        col: 7,
    };
    let snapshot = WindowDisplaySnapshot {
        point_rows: None,
        window_id: WindowId(1),
        phys_cursor: Some(cursor.clone()),
        rows: vec![DisplayRowSnapshot {
            truncated_end_buffer_pos: None,
            row: 2,
            y: 32,
            height: 16,
            extra_line_spacing: 0,
            start_x: 0,
            start_col: 0,
            end_x: 80,
            end_col: 12,
            start_buffer_pos: Some(neovm_edit::buffer::LispCharPos1::new(20)),
            end_buffer_pos: Some(neovm_edit::buffer::LispCharPos1::new(32)),
            end_source: Default::default(),
            leading_skip: Default::default(),
            scrolled_start: None,
            fringe: Default::default(),
        }],
        ..WindowDisplaySnapshot::default()
    };
    let mut display = WindowDisplayState::default();

    display.begin_output_pass();
    display.install_logical_cursor(Some(WindowCursorPos::from_snapshot(&cursor)));
    {
        let mut update = WindowOutputUpdate::new(&mut display);
        update.replay_output_rows(&snapshot.rows);
    }
    display.apply_physical_cursor_snapshot(Some(cursor.clone()));
    display.commit_completed_redisplay();

    assert_eq!(
        display.output_cursor,
        Some(WindowCursorPos {
            x: 80,
            y: 32,
            row: 2,
            col: 12,
        })
    );
    assert_eq!(display.last_cursor_vpos, 2);
    assert_eq!(display.phys_cursor, Some(cursor));
}

#[test]
fn explicit_window_output_finalization_prefers_live_output_progress() {
    crate::test_utils::init_test_tracing();
    let mut mgr = FrameManager::new();
    let fid = mgr.create_frame("F1", 800, 600, BufferId(1));
    let wid = mgr.get(fid).unwrap().selected_window;
    let cursor = WindowCursorSnapshot {
        kind: WindowCursorKind::Bar,
        x: 44,
        y: 32,
        width: 3,
        height: 16,
        ascent: 12,
        row: 2,
        col: 7,
    };
    let frame = mgr.get_mut(fid).expect("frame");
    frame.begin_display_output_pass();
    {
        let mut update = frame.window_output_update(wid).expect("window update");
        update.begin_update();
        update.output_cursor_to_coords(2, 0, 32, 0);
        update.output_cursor_to_coords(2, 12, 32, 80);
        update.finalize_live_update(
            Some(WindowCursorPos::from_snapshot(&cursor)),
            Some(cursor.clone()),
        );
    }

    let display = frame
        .find_window(wid)
        .and_then(|window| window.display())
        .expect("window display state");
    assert_eq!(
        display.output_cursor,
        Some(WindowCursorPos {
            x: 80,
            y: 32,
            row: 2,
            col: 12,
        })
    );
    assert_eq!(display.phys_cursor, Some(cursor));
}

#[test]
fn frame_output_progress_api_tracks_intra_row_progress() {
    crate::test_utils::init_test_tracing();
    let mut mgr = FrameManager::new();
    let fid = mgr.create_frame("F1", 800, 600, BufferId(1));
    let wid = mgr.get(fid).unwrap().selected_window;
    let frame = mgr.get_mut(fid).expect("frame");

    frame.begin_display_output_pass();
    {
        let mut update = frame.window_output_update(wid).expect("window update");
        update.begin_update();
        update.output_cursor_to_coords(2, 3, 32, 24);
        update.output_cursor_to_coords(2, 7, 32, 56);
    }

    let display = frame
        .find_window(wid)
        .and_then(|window| window.display())
        .expect("window display state");
    assert_eq!(
        display.output_cursor,
        Some(WindowCursorPos {
            x: 56,
            y: 32,
            row: 2,
            col: 7,
        })
    );
}

#[test]
fn output_pass_keeps_cursor_target_and_output_progress_separate() {
    let cursor = WindowCursorSnapshot {
        kind: WindowCursorKind::Bar,
        x: 18,
        y: 16,
        width: 3,
        height: 16,
        ascent: 12,
        row: 1,
        col: 2,
    };
    let snapshot = WindowDisplaySnapshot {
        point_rows: None,
        window_id: WindowId(1),
        phys_cursor: Some(cursor.clone()),
        rows: vec![
            DisplayRowSnapshot {
                truncated_end_buffer_pos: None,
                row: 0,
                y: 0,
                height: 16,
                extra_line_spacing: 0,
                start_x: 0,
                start_col: 0,
                end_x: 64,
                end_col: 8,
                start_buffer_pos: Some(neovm_edit::buffer::LispCharPos1::new(1)),
                end_buffer_pos: Some(neovm_edit::buffer::LispCharPos1::new(8)),
                end_source: Default::default(),
                leading_skip: Default::default(),
                scrolled_start: None,
                fringe: Default::default(),
            },
            DisplayRowSnapshot {
                truncated_end_buffer_pos: None,
                row: 1,
                y: 16,
                height: 16,
                extra_line_spacing: 0,
                start_x: 0,
                start_col: 0,
                end_x: 72,
                end_col: 9,
                start_buffer_pos: Some(neovm_edit::buffer::LispCharPos1::new(9)),
                end_buffer_pos: Some(neovm_edit::buffer::LispCharPos1::new(17)),
                end_source: Default::default(),
                leading_skip: Default::default(),
                scrolled_start: None,
                fringe: Default::default(),
            },
            DisplayRowSnapshot {
                truncated_end_buffer_pos: None,
                row: 2,
                y: 32,
                height: 16,
                extra_line_spacing: 0,
                start_x: 0,
                start_col: 0,
                end_x: 80,
                end_col: 10,
                start_buffer_pos: Some(neovm_edit::buffer::LispCharPos1::new(18)),
                end_buffer_pos: Some(neovm_edit::buffer::LispCharPos1::new(27)),
                end_source: Default::default(),
                leading_skip: Default::default(),
                scrolled_start: None,
                fringe: Default::default(),
            },
        ],
        ..WindowDisplaySnapshot::default()
    };
    let mut display = WindowDisplayState::default();

    display.begin_output_pass();
    display.install_logical_cursor(Some(WindowCursorPos::from_snapshot(&cursor)));
    {
        let mut update = WindowOutputUpdate::new(&mut display);
        update.replay_output_rows(&snapshot.rows);
    }
    display.apply_physical_cursor_snapshot(Some(cursor.clone()));
    display.commit_completed_redisplay();

    assert_eq!(
        display.cursor,
        Some(WindowCursorPos {
            x: 18,
            y: 16,
            row: 1,
            col: 2,
        })
    );
    assert_eq!(
        display.output_cursor,
        Some(WindowCursorPos {
            x: 80,
            y: 32,
            row: 2,
            col: 10,
        })
    );
    assert_eq!(display.last_cursor_vpos, 1);
    assert_eq!(display.phys_cursor, Some(cursor));
}

#[test]
fn completed_redisplay_preserves_output_cursor_for_omitted_windows() {
    crate::test_utils::init_test_tracing();
    let mut mgr = FrameManager::new();
    let fid = mgr.create_frame("F1", 800, 600, BufferId(1));
    let wid = mgr.get(fid).unwrap().selected_window;
    let cursor = WindowCursorSnapshot {
        kind: WindowCursorKind::FilledBox,
        x: 18,
        y: 36,
        width: 8,
        height: 16,
        ascent: 12,
        row: 2,
        col: 6,
    };
    let cursor_pos = WindowCursorPos::from_snapshot(&cursor);

    let frame = mgr.get_mut(fid).unwrap();
    let display = frame
        .find_window_mut(wid)
        .and_then(|window| window.display_mut())
        .expect("window display state");
    display.install_logical_cursor(Some(cursor_pos));
    display.output_cursor_to(cursor_pos);
    display.apply_physical_cursor_snapshot(Some(cursor));
    display.commit_completed_redisplay();

    frame.commit_redisplay_cache_for_test(Vec::new());

    let display = frame
        .find_window(wid)
        .and_then(|window| window.display())
        .expect("window display state");
    assert_eq!(display.cursor, None);
    assert_eq!(display.output_cursor, Some(cursor_pos));
    assert_eq!(display.phys_cursor, None);
    assert_eq!(display.phys_cursor_type, WindowCursorKind::NoCursor);
    assert!(!display.phys_cursor_on_p);
    assert_eq!(display.last_cursor_vpos, cursor_pos.row);
}

#[test]
fn frame_resize_pixelwise_reserves_tab_bar_height_above_root_window_tree() {
    crate::test_utils::init_test_tracing();
    let mut mgr = FrameManager::new();
    let fid = mgr.create_frame("F1", 800, 600, BufferId(1));
    let frame = mgr.get_mut(fid).unwrap();
    frame.char_width = 10.0;
    frame.char_height = 20.0;
    // GNU offsets the tab-bar only on a displayed frame (commit 1030f559b);
    // mark this test frame displayed so the reflow reserves the bar.
    frame.displays_chrome = true;
    frame.set_parameter(Value::symbol("tab-bar-lines"), Value::fixnum(1));

    frame.sync_tab_bar_height_from_parameters();
    // GNU resize_frame_windows uses one current FRAME_LINE_HEIGHT for the
    // ordinary minibuffer on a vertical resize, not its old 16px allocation.
    frame.resize_pixelwise(400, 260);

    assert_eq!(frame.tab_bar_height, 20);
    assert_eq!(
        *frame.root_window().bounds(),
        Rect::new(0.0, 20.0, 400.0, 220.0)
    );
    assert_eq!(
        *frame.minibuffer_leaf.as_ref().unwrap().bounds(),
        Rect::new(0.0, 240.0, 400.0, 20.0)
    );
    assert_eq!(frame.parameter("height"), Some(Value::fixnum(12)));
}

/// `reposition_minibuffer_below_root` derives the minibuffer's character row
/// from its PIXEL row, and deliberately does not sum the root's fields.
///
/// GNU's `m->top_line = r->top_line + r->total_lines` is a resize-time
/// assignment, applied in exactly three places -- `Fwindow_resize_apply_total`
/// (`src/window.c:5030`), `resize_frame_windows` (`:5131`) and
/// `resize_mini_window_apply` (`:5874`) -- and nowhere else.  neomacs carries
/// it in `builtin_window_resize_apply_total`, which is the only site that also
/// moves the root's own row to the frame's top margin.
///
/// It was briefly applied here instead, and the oracle caught that: this
/// helper runs after every split and delete, while GNU leaves the minibuffer's
/// row alone across those.  Creating a side window moves GNU's root to
/// `top_line` 1 while its minibuffer stays at 24, so summing here reported 25
/// where GNU says 24 (`oracle_side_window_deep_minibuffer_window_edges`).
#[test]
fn repositioning_the_minibuffer_takes_its_character_row_from_its_pixel_row() {
    crate::test_utils::init_test_tracing();
    let mut mgr = FrameManager::new();
    let fid = mgr.create_frame("F1", 80, 25, BufferId(1));
    let frame = mgr.get_mut(fid).expect("frame");
    // One pixel per character cell, so a pixel row and a character row are the
    // same number and the derivation is visible.
    frame.char_width = 1.0;
    frame.char_height = 1.0;
    // A root whose character row has been moved off its pixel row, as a
    // realized top margin leaves it.  The minibuffer must follow the PIXELS.
    frame.root_window_mut().set_top_line(1);
    frame.reposition_minibuffer_below_root();

    let root_bounds = *frame.root_window().bounds();
    let expected = (root_bounds.y + root_bounds.height).round() as i64;
    assert_eq!(
        frame
            .minibuffer_leaf
            .as_ref()
            .expect("frame has a minibuffer")
            .top_line(),
        expected,
        "the row comes from the pixel bottom, not from root.top_line + total_lines"
    );
}

#[test]
fn grow_and_shrink_mini_window_adjusts_bounds() {
    crate::test_utils::init_test_tracing();
    let mut mgr = FrameManager::new();
    let fid = mgr.create_frame("F1", 80, 24, BufferId(1));
    // Treat the frame as a TTY-style frame where 1 px == 1 character row.
    // char_height=1.0 means `grow_mini_window` grows by 1 row per delta,
    // and max-mini-window-height (25% of 24 rows = 6 rows) is comfortably
    // above the 1-row minimum.
    // Re-initialize the minibuffer to exactly 1 row so that it starts at
    // the minimum height and has room to grow.
    {
        let frame = mgr.get_mut(fid).unwrap();
        frame.char_height = 1.0;
        frame.char_width = 1.0;
        if let Some(mini) = frame.minibuffer_leaf.as_mut() {
            let mut b = *mini.bounds();
            b.height = 1.0;
            mini.set_bounds(b);
        }
        frame.sync_window_area_bounds();
    }
    let frame = mgr.get(fid).unwrap();
    let initial_mini_h = frame.minibuffer_leaf.as_ref().unwrap().bounds().height;

    mgr.get_mut(fid).unwrap().grow_mini_window(3);
    let grown_h = mgr
        .get(fid)
        .unwrap()
        .minibuffer_leaf
        .as_ref()
        .unwrap()
        .bounds()
        .height;
    assert!(
        grown_h > initial_mini_h,
        "minibuffer should grow: initial={initial_mini_h} grown={grown_h}"
    );

    mgr.get_mut(fid).unwrap().shrink_mini_window();
    let shrunk_h = mgr
        .get(fid)
        .unwrap()
        .minibuffer_leaf
        .as_ref()
        .unwrap()
        .bounds()
        .height;
    assert!(
        shrunk_h < grown_h,
        "minibuffer should shrink: grown={grown_h} shrunk={shrunk_h}"
    );
}

#[test]
fn grow_mini_window_with_explicit_max_lines_honors_integer_limit() {
    crate::test_utils::init_test_tracing();
    let mut mgr = FrameManager::new();
    let fid = mgr.create_frame("F1", 80, 24, BufferId(1));
    {
        let frame = mgr.get_mut(fid).unwrap();
        frame.char_height = 1.0;
        frame.char_width = 1.0;
        if let Some(mini) = frame.minibuffer_leaf.as_mut() {
            let mut b = *mini.bounds();
            b.height = 1.0;
            mini.set_bounds(b);
        }
        frame.sync_window_area_bounds();
    }

    mgr.get_mut(fid)
        .unwrap()
        .grow_mini_window_with_max_lines(20, 8.0);
    let grown_h = mgr
        .get(fid)
        .unwrap()
        .minibuffer_leaf
        .as_ref()
        .unwrap()
        .bounds()
        .height;

    assert_eq!(
        grown_h, 8.0,
        "explicit integer max-mini-window-height should win"
    );
}

#[test]
fn grow_mini_window_with_max_lines_one_caps_at_one_row_not_whole_frame() {
    // Regression: `max-mini-window-height = 1` (an integer 1 line, e.g. set
    // buffer-local by vertico-posframe) must cap the mini-window at ONE row.
    // A prior bug treated `max_lines <= 1.0` as a *fraction* of the frame, so a
    // 1-line cap grew the mini-window to the whole frame and crushed the main
    // window (the `SPC SPC` posframe "echo area fills the main frame" bug).
    crate::test_utils::init_test_tracing();
    let mut mgr = FrameManager::new();
    let fid = mgr.create_frame("F1", 80, 24, BufferId(1));
    {
        let frame = mgr.get_mut(fid).unwrap();
        frame.char_height = 1.0;
        frame.char_width = 1.0;
        if let Some(mini) = frame.minibuffer_leaf.as_mut() {
            let mut b = *mini.bounds();
            b.height = 1.0;
            mini.set_bounds(b);
        }
        frame.sync_window_area_bounds();
    }

    // Ask to grow by 34 rows (as vertico's 35-candidate overlay would), capped
    // at a 1-line `max-mini-window-height`.
    mgr.get_mut(fid)
        .unwrap()
        .grow_mini_window_with_max_lines(34, 1.0);
    let grown_h = mgr
        .get(fid)
        .unwrap()
        .minibuffer_leaf
        .as_ref()
        .unwrap()
        .bounds()
        .height;

    assert_eq!(
        grown_h, 1.0,
        "a 1-line cap must keep the mini-window at one row, not grow to the frame"
    );
}

#[test]
fn grow_mini_window_lands_on_whole_rows_of_the_current_unit() {
    // GNU `grow_mini_window` adds the pixel difference between content and
    // box text height (window.c:5896-5930), so the mini-window ends at the
    // content height: for row content, whole rows of the current line height.
    // A mini-window left at 11px under a 17px font (font change, restored
    // configuration) growing by one row must land on 17px, not 28px.
    crate::test_utils::init_test_tracing();
    let mut mgr = FrameManager::new();
    let fid = mgr.create_frame("F1", 502, 430, BufferId(1));
    {
        let frame = mgr.get_mut(fid).unwrap();
        frame.char_height = 17.0;
        frame.char_width = 6.0;
        let mini = frame.minibuffer_leaf.as_mut().unwrap();
        let mut b = *mini.bounds();
        b.height = 11.0;
        mini.set_bounds(b);
        frame.sync_window_area_bounds();
    }

    mgr.get_mut(fid)
        .unwrap()
        .grow_mini_window_with_max_lines(1, 8.0);
    let frame = mgr.get(fid).unwrap();
    let mini = frame.minibuffer_leaf.as_ref().unwrap().bounds();
    assert_eq!(mini.height, 17.0, "one row of the current 17px unit");
    assert_eq!(
        mini.y + mini.height,
        430.0,
        "mini-window ends at the frame bottom"
    );
    assert_eq!(
        frame.root_window().bounds().y + frame.root_window().bounds().height,
        mini.y,
        "root window ends where the mini-window starts"
    );

    // A stale 22px base (two 11px rows) under a 19px font growing by two rows
    // lands on three rows of 19px, as GNU's pixel delta would.
    {
        let frame = mgr.get_mut(fid).unwrap();
        frame.char_height = 19.0;
        let mini = frame.minibuffer_leaf.as_mut().unwrap();
        let mut b = *mini.bounds();
        b.height = 22.0;
        mini.set_bounds(b);
        frame.sync_window_area_bounds();
        frame.grow_mini_window_with_max_lines(2, 8.0);
    }
    assert_eq!(
        mgr.get(fid)
            .unwrap()
            .minibuffer_leaf
            .as_ref()
            .unwrap()
            .bounds()
            .height,
        57.0
    );
}

#[test]
fn mini_window_pixel_resize_stops_when_frame_cannot_hold_a_full_line() {
    crate::test_utils::init_test_tracing();
    let mut frames = FrameManager::new();
    let id = frames.create_frame("short-frame", 320, 10, BufferId(1));
    let frame = frames.get_mut(id).expect("frame");
    frame.char_height = 17.0;
    frame.sync_window_area_bounds();
    if let Some(resize) = frame.plan_mini_window_resize(17.0, 10.0) {
        frame.apply_mini_window_resize(resize);
    }
    assert!(
        frame.plan_mini_window_resize(17.0, 10.0).is_none(),
        "an impossible growth must not trigger another redisplay retry"
    );
    let mini = frame.minibuffer_leaf.as_ref().expect("minibuffer").bounds();
    assert_eq!(mini.height, 10.0);
    assert_eq!(mini.y + mini.height, 10.0);
}

#[test]
fn mini_window_pixel_resize_keeps_the_last_whole_line_at_a_fractional_unit() {
    crate::test_utils::init_test_tracing();
    let mut frames = FrameManager::new();
    let id = frames.create_frame("fractional-mini-cap", 320, 200, BufferId(1));
    let frame = frames.get_mut(id).expect("frame");
    frame.char_height = 11.9;
    frame.sync_window_area_bounds();
    let resize = frame
        .plan_mini_window_resize(60.0, 3.0)
        .expect("content grows to the three-line cap");
    frame.apply_mini_window_resize(resize);
    assert_eq!(
        frame
            .minibuffer_leaf
            .as_ref()
            .expect("minibuffer")
            .bounds()
            .height,
        35.699997,
        "a three-line cap must not lose its last line to float division"
    );
    assert!(frame.plan_mini_window_resize(60.0, 3.0).is_none());
}

#[test]
fn mini_window_rows_tolerates_float_division_at_whole_rows() {
    // 3 * 11.9 divides to 2.9999998 in f32; that is three rows, not two.
    assert_eq!(mini_window_rows(3.0 * 11.9, 11.9), 3);
    assert_eq!(mini_window_rows(11.0, 17.0), 0);
    assert_eq!(mini_window_rows(22.0, 19.0), 1);
    assert_eq!(mini_window_rows(0.0, 17.0), 0);
}

#[test]
fn grow_mini_window_always_moves_from_a_whole_row_count_at_a_fractional_unit() {
    // A three-row mini-window at an 11.9px unit asked to grow by one row must
    // land on four rows, not on its own height (which would make the engine
    // retry until its layout budget was gone).
    crate::test_utils::init_test_tracing();
    let mut mgr = FrameManager::new();
    let fid = mgr.create_frame("F1", 502, 430, BufferId(1));
    {
        let frame = mgr.get_mut(fid).unwrap();
        frame.char_height = 11.9;
        frame.char_width = 6.0;
        let mini = frame.minibuffer_leaf.as_mut().unwrap();
        let mut b = *mini.bounds();
        b.height = 3.0 * 11.9;
        mini.set_bounds(b);
        frame.sync_window_area_bounds();
        frame.grow_mini_window_with_max_lines(1, 8.0);
    }
    let h = mgr
        .get(fid)
        .unwrap()
        .minibuffer_leaf
        .as_ref()
        .unwrap()
        .bounds()
        .height;
    assert!((h - 4.0 * 11.9).abs() < 0.01, "expected four rows, got {h}");
}

/// A prepared presentation's publication and the frame's redisplay cache hold
/// the same window snapshot: preparing one copies no visible position or row.
#[test]
fn a_prepared_presentation_shares_its_window_snapshots() {
    crate::test_utils::init_test_tracing();
    use super::geometry::PresentationId;

    let mut manager = FrameManager::new();
    let frame_id = manager.create_frame("shared-snapshots", 800, 600, BufferId(1));
    let frame = manager.get_mut(frame_id).expect("frame");
    let window_id = frame.selected_window;
    let publication = WindowPresentationSnapshot::live(WindowDisplaySnapshot {
        point_rows: None,
        window_id,
        text_area_left_offset: 8,
        ..WindowDisplaySnapshot::default()
    });
    let shared = publication.shared_display_snapshot().clone();
    frame
        .prepare_display_presentation(PresentationId::new(7), vec![publication])
        .expect("prepare");
    frame
        .activate_display_presentation(PresentationId::new(7))
        .expect("activate");
    let cached = frame.redisplay_snapshot(window_id).expect("cached");
    assert!(
        std::ptr::eq(cached, &*shared),
        "the cache shares the snapshot"
    );
    let active = frame
        .active_window_presentation(window_id)
        .expect("active publication")
        .display_snapshot();
    assert!(
        std::ptr::eq(active, &*shared),
        "the publication shares the snapshot"
    );
}

#[cfg(test)]
#[path = "split_hook_epoch_test.rs"]
mod split_hook_epoch;

#[test]
fn selected_window_read_tracks_exact_ids_live_contents_and_sparse_tables() {
    crate::test_utils::init_test_tracing();
    let mut frames = FrameManager::new();
    assert!(frames.selected_window().is_none());
    let first = frames.create_frame("first", 800, 600, BufferId(1));
    let root = frames.selected_frame().unwrap().selected_window;
    assert_eq!(frames.selected_window().unwrap().id(), root);
    frames
        .get_mut(first)
        .unwrap()
        .find_window_mut(root)
        .unwrap()
        .set_buffer(BufferId(3));
    assert_eq!(
        frames.selected_window().unwrap().buffer_id(),
        Some(BufferId(3))
    );
    frames.selected = Some(FrameId(u64::MAX));
    assert!(frames.selected_window().is_none());
    frames.selected = Some(first);
    let frame = frames.get_mut(first).unwrap();
    frame.selected_window = WindowId(u64::MAX);
    assert!(frames.selected_window().is_none());
    let frame = frames.get_mut(first).unwrap();
    frame.selected_window = root;
    let minibuffer = frame.minibuffer_leaf.as_ref().unwrap().id();
    frame.selected_window = minibuffer;
    assert_eq!(frames.selected_window().unwrap().id(), minibuffer);
    frames.get_mut(first).unwrap().selected_window = root;
    frames
        .get_mut(first)
        .unwrap()
        .tree
        .reserve_nodes_for_test(64);
    assert!(frames.get(first).unwrap().tree.nodes_capacity_for_test() > 7);
    assert_eq!(frames.selected_window().unwrap().id(), root);
    frames.frames.reserve(64);
    assert!(frames.frames.capacity() > 7);
    assert_eq!(frames.selected_window().unwrap().id(), root);
    let second = frames.create_frame("second", 800, 600, BufferId(2));
    frames.selected = Some(second);
    let expected = frames.get(second).unwrap().selected_window;
    assert_eq!(frames.selected_window().unwrap().id(), expected);
    assert_eq!(
        frames.selected_window().unwrap().buffer_id(),
        Some(BufferId(2))
    );
    frames.selected = Some(first);
    assert_eq!(frames.selected_window().unwrap().id(), root);
}

/// GNU `pos_visible_p` on a right-truncated line (src/xdisp.c:1772-1830,
/// :11122-11146): every position of the tail the row did not draw, through
/// the line terminator, is visible at the truncation column of its row, and
/// `posn-point` there is the `$` glyph's own position (the first hidden
/// character; GNU 31.1 answers 102938 for the whole tail of a line starting at
/// 102819 in a 120-column window).  One past the terminator is the next row.
#[test]
fn positions_in_a_truncated_tail_resolve_to_the_truncation_marker() {
    let glyph = |pos: i64, col: i64| DisplayPointSnapshot {
        role: DisplayPointRole::Glyph,
        buffer_pos: LispCharPos1::new(pos),
        x: col,
        y: 10,
        width: 1,
        height: 1,
        row: 10,
        col,
    };
    // Row 10 shows positions 101..=219 in columns 0..=118, then the `$`
    // marker at column 119 standing for position 220, the first character
    // not drawn; the line's terminator is at 302 and the next row starts at
    // 303.
    let mut points: Vec<DisplayPointSnapshot> = (0..119).map(|i| glyph(101 + i, i)).collect();
    points.push(DisplayPointSnapshot {
        role: DisplayPointRole::OverlaidMarker,
        ..glyph(220, 119)
    });
    points.push(glyph(303, 0));
    points[120].row = 11;
    points[120].y = 11;
    let row = |row: i64, y: i64, start: i64, end: i64, end_col: i64| DisplayRowSnapshot {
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
        end_source: Default::default(),
        leading_skip: Default::default(),
        scrolled_start: None,
        fringe: Default::default(),
    };
    let mut truncated = row(10, 10, 101, 219, 120);
    truncated.truncated_end_buffer_pos = Some(LispCharPos1::new(302));
    let snapshot = WindowDisplaySnapshot {
        point_rows: None,
        window_id: WindowId(11),
        points,
        rows: vec![truncated, row(11, 11, 303, 303, 1)],
        ..WindowDisplaySnapshot::default()
    };

    let at = |pos: i64| snapshot.point_for_buffer_pos(LispCharPos1::new(pos));
    // A drawn glyph answers for itself.
    let drawn = at(150).expect("drawn glyph");
    assert_eq!(
        (drawn.x, drawn.row, drawn.buffer_pos.as_i64()),
        (49, 10, 150)
    );
    // The first hidden character is the marker's own position.
    let marker = at(220).expect("marker column");
    assert_eq!(
        (marker.x, marker.row, marker.role),
        (119, 10, DisplayPointRole::OverlaidMarker)
    );
    // Deeper into the tail, and the terminator itself: the same marker, with
    // the marker's position as GNU's `posn-point`.
    for pos in [221, 250, 301, 302] {
        let point = at(pos).unwrap_or_else(|| panic!("tail position {pos} is visible"));
        assert_eq!((point.x, point.row, point.col), (119, 10, 119), "pos {pos}");
        assert_eq!(point.buffer_pos.as_i64(), 220, "posn-point for {pos}");
        assert_eq!(point.role, DisplayPointRole::OverlaidMarker);
    }
    // The next line starts on the next row.
    let next = at(303).expect("next row start");
    assert_eq!((next.row, next.x), (11, 0));
    // The window's span now reaches through the truncated tail of its last
    // row, so `pos-visible-in-window-p` does not refuse the tail up front.
    let mut last_truncated = snapshot.clone();
    last_truncated.rows.truncate(1);
    last_truncated.points.truncate(120);
    let span = last_truncated.visible_buffer_span().expect("span");
    assert_eq!((span.start().as_i64(), span.end().as_i64()), (101, 302));
    assert!(
        last_truncated
            .point_for_buffer_pos(LispCharPos1::new(302))
            .is_some()
    );
    assert!(
        last_truncated
            .point_for_buffer_pos(LispCharPos1::new(303))
            .is_none()
    );
}

/// A row hscrolled by 85 starts at its line start but draws from column 85:
/// positions before its first drawn glyph are hidden by the hscroll (GNU still
/// reports them, left of the text area), positions at or after it are not,
/// and positions on no row are not either.
#[test]
fn positions_left_of_a_rows_first_glyph_are_hidden_by_hscroll() {
    let glyph = |pos: i64, col: i64| DisplayPointSnapshot {
        role: DisplayPointRole::Glyph,
        buffer_pos: LispCharPos1::new(pos),
        x: col,
        y: 10,
        width: 1,
        height: 1,
        row: 10,
        col,
    };
    // Line starts at 101; columns 0..85 (positions 101..=185) are hidden;
    // the row draws positions 186.. from x 0.
    let points: Vec<DisplayPointSnapshot> = (0..30).map(|i| glyph(186 + i, i)).collect();
    let snapshot = WindowDisplaySnapshot {
        point_rows: None,
        window_id: WindowId(11),
        points,
        rows: vec![DisplayRowSnapshot {
            row: 10,
            y: 10,
            height: 1,
            extra_line_spacing: 0,
            start_x: 0,
            start_col: 0,
            end_x: 30,
            end_col: 30,
            start_buffer_pos: Some(LispCharPos1::new(101)),
            end_buffer_pos: Some(LispCharPos1::new(215)),
            truncated_end_buffer_pos: None,
            end_source: Default::default(),
            leading_skip: crate::window::DisplayRowLeadingSkip::Hscroll,
            scrolled_start: None,
            fringe: Default::default(),
        }],
        ..WindowDisplaySnapshot::default()
    };
    for pos in [101, 150, 185] {
        assert!(
            snapshot.position_hidden_by_hscroll(LispCharPos1::new(pos)),
            "pos {pos}"
        );
        assert!(
            snapshot
                .point_for_buffer_pos(LispCharPos1::new(pos))
                .is_none()
        );
    }
    for pos in [100, 186, 200, 215, 216] {
        assert!(
            !snapshot.position_hidden_by_hscroll(LispCharPos1::new(pos)),
            "pos {pos}"
        );
    }
}

/// A leading invisible prefix (not hscroll) is NOT hidden by hscroll:
/// GNU `pos_visible_p` (`src/xdisp.c:1808-1813`) overshoots the invisible
/// span to the row's first visible glyph.
#[test]
fn leading_invisible_prefix_resolves_to_first_visible_glyph() {
    let glyph = |pos: i64, col: i64| DisplayPointSnapshot {
        role: DisplayPointRole::Glyph,
        buffer_pos: LispCharPos1::new(pos),
        x: col,
        y: 17,
        width: 8,
        height: 17,
        row: 1,
        col,
    };
    let points: Vec<DisplayPointSnapshot> = (0..4).map(|i| glyph(14007 + i, i)).collect();
    let snapshot = WindowDisplaySnapshot {
        point_rows: None,
        window_id: WindowId(11),
        points,
        rows: vec![DisplayRowSnapshot {
            row: 1,
            y: 17,
            height: 17,
            extra_line_spacing: 0,
            start_x: 0,
            start_col: 0,
            end_x: 32,
            end_col: 4,
            start_buffer_pos: Some(LispCharPos1::new(7)),
            end_buffer_pos: Some(LispCharPos1::new(14010)),
            truncated_end_buffer_pos: None,
            end_source: Default::default(),
            leading_skip: crate::window::DisplayRowLeadingSkip::Invisible,
            scrolled_start: None,
            fringe: Default::default(),
        }],
        ..WindowDisplaySnapshot::default()
    };
    for pos in [7, 100, 14006] {
        assert!(
            !snapshot.position_hidden_by_hscroll(LispCharPos1::new(pos)),
            "pos {pos} is invisible, not hscrolled"
        );
        let resolved = snapshot
            .point_for_buffer_pos(LispCharPos1::new(pos))
            .unwrap_or_else(|| panic!("pos {pos} should resolve to first visible glyph"));
        assert_eq!(resolved.buffer_pos, LispCharPos1::new(14007));
        assert_eq!((resolved.x, resolved.y), (0, 17));
    }
}

#[test]
fn split_window_resets_new_leaf_glyph_matrix_row_scale() {
    crate::test_utils::init_test_tracing();
    let mut mgr = FrameManager::new();
    let fid = mgr.create_frame("F1", 800, 600, BufferId(1));
    let original = mgr.get(fid).unwrap().window_list()[0];
    mgr.get_mut(fid)
        .unwrap()
        .set_window_system(Some(Value::symbol("neo")));
    let scale = std::num::NonZeroU32::new(3).unwrap();
    let display = mgr
        .get_mut(fid)
        .unwrap()
        .find_window_mut(original)
        .and_then(Window::display_mut)
        .unwrap();
    assert_eq!(
        display.glyph_matrix_row_scale.current(),
        std::num::NonZeroU32::MIN
    );
    let two = display
        .glyph_matrix_row_scale
        .grow_if(std::num::NonZeroU32::MIN)
        .unwrap();
    assert_eq!(display.glyph_matrix_row_scale.grow_if(two), Some(scale));
    let sibling = mgr
        .split_window(
            fid,
            original,
            SplitDirection::Horizontal,
            BufferId(1),
            None,
            SplitPlacement::AfterTarget,
        )
        .expect("split");
    let frame = mgr.get(fid).unwrap();
    assert_eq!(
        frame
            .window_layout_inputs(original)
            .unwrap()
            .glyph_matrix_row_scale
            .row_scale(),
        scale
    );
    assert_eq!(
        frame
            .window_layout_inputs(sibling)
            .unwrap()
            .glyph_matrix_row_scale
            .row_scale(),
        std::num::NonZeroU32::MIN
    );
}

#[test]
fn display_row_leading_skip_none_default_is_neither_hscroll_nor_invisible() {
    let glyph = |pos: i64, col: i64| DisplayPointSnapshot {
        role: DisplayPointRole::Glyph,
        buffer_pos: LispCharPos1::new(pos),
        x: col * 8,
        y: 0,
        width: 8,
        height: 17,
        row: 0,
        col,
    };
    let snapshot = WindowDisplaySnapshot {
        point_rows: None,
        window_id: WindowId(13),
        points: vec![glyph(10, 0), glyph(11, 1)],
        rows: vec![DisplayRowSnapshot {
            row: 0,
            y: 0,
            height: 17,
            extra_line_spacing: 0,
            start_x: 0,
            start_col: 0,
            end_x: 16,
            end_col: 2,
            start_buffer_pos: Some(LispCharPos1::new(5)),
            end_buffer_pos: Some(LispCharPos1::new(11)),
            truncated_end_buffer_pos: None,
            end_source: Default::default(),
            leading_skip: Default::default(),
            scrolled_start: None,
            fringe: Default::default(),
        }],
        ..WindowDisplaySnapshot::default()
    };
    assert_eq!(
        snapshot.rows[0].leading_skip,
        crate::window::DisplayRowLeadingSkip::None
    );
    assert!(!snapshot.position_hidden_by_hscroll(LispCharPos1::new(7)));
    assert!(
        snapshot
            .point_for_buffer_pos(LispCharPos1::new(7))
            .is_none()
    );
}

#[test]
fn motion_and_position_gate_honors_three_state_display_when_and_point_sensitive_modes() {
    use crate::window::SnapshotDisplayWhenStatus;
    use crate::window::display::WindowDisplayContextExt;

    let (mut eval, buf_id, fid, wid) =
        crate::test_utils::upper_layer_helpers::attempt_freshness_projections(
            neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime()),
        );
    eval.edit
        .buffers
        .get_mut(buf_id)
        .expect("buffer")
        .insert("line1\nline2\nline3\n");
    eval.edit
        .buffers
        .get_mut(buf_id)
        .expect("buffer")
        .goto_emacs_byte_pos(neovm_edit::buffer::EmacsBytePos::new(0));
    eval.set_window_point_for_redisplay(fid, wid, LispCharPos1::new(1));

    let install_snapshot = |eval: &mut neovm_eval::emacs_core::eval::Context,
                            status: SnapshotDisplayWhenStatus| {
        let freshness = eval
            .window_display_snapshot_freshness_at_live_point(fid, wid, buf_id)
            .expect("freshness");
        eval.frame_manager_mut()
            .get_mut(fid)
            .expect("frame")
            .commit_redisplay_cache_for_test(vec![WindowDisplaySnapshot {
                window_id: wid,
                layout_freshness: Some(freshness),
                display_when_status: status,
                ..WindowDisplaySnapshot::default()
            }]);
    };

    // Record snapshot at point 1, then move live buffer point to 10 (without
    // syncing window.point, exactly as `goto-char` does before redisplay).
    install_snapshot(&mut eval, SnapshotDisplayWhenStatus::HasSitesOrUnknown);
    eval.edit
        .buffers
        .get_mut(buf_id)
        .expect("buffer")
        .goto_emacs_byte_pos(neovm_edit::buffer::EmacsBytePos::new(9));

    let live = eval
        .window_display_snapshot_freshness_at_live_point(fid, wid, buf_id)
        .expect("live freshness");
    assert_eq!(live.window.point, LispCharPos1::new(10));
    assert!(
        eval.fresh_window_display_snapshot_for(fid, wid, &live)
            .is_none(),
        "exact-point freshness must reject snapshot recorded at point 1 when live point is 10"
    );

    // Item 3: HasSitesOrUnknown MUST deny point-ignoring reuse in BOTH motion
    // and position queries even when the buffer has no display/prefix/category
    // text properties (the scan must NEVER override HasSitesOrUnknown).
    assert!(
        eval.fresh_viewport_or_scroll_carried_snapshot_for_motion(fid, wid, buf_id, &live)
            .is_none(),
        "HasSitesOrUnknown must deny motion point-ignoring reuse"
    );
    assert!(
        !eval.retained_position_rows_fresh_ignoring_point(fid, wid, buf_id, &live),
        "HasSitesOrUnknown must deny position point-ignoring reuse"
    );

    // NoSites allows point-ignoring reuse when no point-sensitive mode is active.
    eval.edit
        .buffers
        .get_mut(buf_id)
        .expect("buffer")
        .goto_emacs_byte_pos(neovm_edit::buffer::EmacsBytePos::new(0));
    install_snapshot(&mut eval, SnapshotDisplayWhenStatus::NoSites);
    eval.edit
        .buffers
        .get_mut(buf_id)
        .expect("buffer")
        .goto_emacs_byte_pos(neovm_edit::buffer::EmacsBytePos::new(9));
    let live = eval
        .window_display_snapshot_freshness_at_live_point(fid, wid, buf_id)
        .expect("live freshness");
    assert!(
        eval.fresh_viewport_or_scroll_carried_snapshot_for_motion(fid, wid, buf_id, &live)
            .is_some(),
        "NoSites should allow motion point-ignoring reuse on plain buffer"
    );
    assert!(
        eval.retained_position_rows_fresh_ignoring_point(fid, wid, buf_id, &live),
        "NoSites should allow position point-ignoring reuse on plain buffer"
    );

    // Item 8: `composition-break-at-point = t` denies BOTH motion and position
    // point-ignoring reuse.
    eval.eval_str("(setq composition-break-at-point t)")
        .expect("set composition-break-at-point");
    let live = eval
        .window_display_snapshot_freshness_at_live_point(fid, wid, buf_id)
        .expect("live freshness");
    assert!(
        eval.fresh_viewport_or_scroll_carried_snapshot_for_motion(fid, wid, buf_id, &live)
            .is_none(),
        "composition-break-at-point must deny motion point-ignoring reuse"
    );
    assert!(
        !eval.retained_position_rows_fresh_ignoring_point(fid, wid, buf_id, &live),
        "composition-break-at-point must deny position point-ignoring reuse"
    );
    eval.eval_str("(setq composition-break-at-point nil)")
        .expect("clear composition-break-at-point");

    // Wave 3 F5: `composition-break-at-point` MUST be read from the window's
    // buffer (`w->contents`, GNU `xdisp.c:20554`), NOT the current buffer.
    // Set buffer-local `composition-break-at-point = t` in the window's buffer
    // while switching current buffer to an unrelated scratch buffer (where it
    // is nil): reuse MUST still be denied. Conversely, setting it buffer-local
    // only in the other current buffer MUST NOT deny reuse for the window's
    // buffer.
    let other_buf_id = eval
        .edit
        .buffers
        .create_buffer(" *w3-f5-other-current-buf*");
    eval.eval_str("(set (make-local-variable 'composition-break-at-point) t)")
        .expect("set buffer-local composition-break-at-point in window buffer");
    eval.set_current_buffer_unrecorded(other_buf_id)
        .expect("switch to other current buffer");
    let live = eval
        .window_display_snapshot_freshness_at_live_point(fid, wid, buf_id)
        .expect("live freshness");
    assert!(
        eval.fresh_viewport_or_scroll_carried_snapshot_for_motion(fid, wid, buf_id, &live)
            .is_none(),
        "F5: window buffer's local composition-break-at-point=t must deny motion reuse even when current buffer differs"
    );
    assert!(
        !eval.retained_position_rows_fresh_ignoring_point(fid, wid, buf_id, &live),
        "F5: window buffer's local composition-break-at-point=t must deny position reuse even when current buffer differs"
    );
    // Flip: clear in window's buffer, set buffer-local t in other current buffer -> reuse allowed.
    eval.set_current_buffer_unrecorded(buf_id)
        .expect("switch back to window buffer");
    eval.eval_str("(kill-local-variable 'composition-break-at-point)")
        .expect("clear window buffer local");
    eval.set_current_buffer_unrecorded(other_buf_id)
        .expect("switch to other current buffer");
    eval.eval_str("(set (make-local-variable 'composition-break-at-point) t)")
        .expect("set local in other buffer");
    let live = eval
        .window_display_snapshot_freshness_at_live_point(fid, wid, buf_id)
        .expect("live freshness");
    assert!(
        eval.fresh_viewport_or_scroll_carried_snapshot_for_motion(fid, wid, buf_id, &live)
            .is_some(),
        "F5: other current buffer's local composition-break-at-point=t must not deny reuse for window buffer"
    );
    assert!(
        eval.retained_position_rows_fresh_ignoring_point(fid, wid, buf_id, &live),
        "F5: other current buffer's local composition-break-at-point=t must not deny position reuse for window buffer"
    );
    eval.set_current_buffer_unrecorded(buf_id)
        .expect("restore window buffer as current");

    // Item 8: `auto-hscroll-mode = 'current-line` denies BOTH motion and
    // position point-ignoring reuse.
    eval.eval_str("(setq auto-hscroll-mode 'current-line)")
        .expect("set auto-hscroll-mode");
    let live = eval
        .window_display_snapshot_freshness_at_live_point(fid, wid, buf_id)
        .expect("live freshness");
    assert!(
        eval.fresh_viewport_or_scroll_carried_snapshot_for_motion(fid, wid, buf_id, &live)
            .is_none(),
        "auto-hscroll-mode='current-line must deny motion point-ignoring reuse"
    );
    assert!(
        !eval.retained_position_rows_fresh_ignoring_point(fid, wid, buf_id, &live),
        "auto-hscroll-mode='current-line must deny position point-ignoring reuse"
    );
    eval.eval_str("(setq auto-hscroll-mode t)")
        .expect("restore auto-hscroll-mode");

    // Item 2: when `display-line-numbers` is enabled and live point has NOT
    // moved, live-point freshness STILL hits `same_viewport_rows` (unlike using
    // `request.origin = window-start`), while moving live point rejects it.
    eval.eval_str("(setq display-line-numbers t)")
        .expect("set display-line-numbers");
    eval.set_window_point_for_redisplay(fid, wid, LispCharPos1::new(10));
    install_snapshot(&mut eval, SnapshotDisplayWhenStatus::NoSites);
    let live_same = eval
        .window_display_snapshot_freshness_at_live_point(fid, wid, buf_id)
        .expect("live freshness at point 10");
    assert!(
        eval.fresh_viewport_or_scroll_carried_snapshot_for_motion(fid, wid, buf_id, &live_same)
            .is_some(),
        "live-point freshness must hit same_viewport_rows with display-line-numbers when point did not move"
    );
    eval.edit
        .buffers
        .get_mut(buf_id)
        .expect("buffer")
        .goto_emacs_byte_pos(neovm_edit::buffer::EmacsBytePos::new(3));
    let live_moved = eval
        .window_display_snapshot_freshness_at_live_point(fid, wid, buf_id)
        .expect("live freshness at point 4");
    assert!(
        eval.fresh_viewport_or_scroll_carried_snapshot_for_motion(fid, wid, buf_id, &live_moved)
            .is_none(),
        "moving live point with display-line-numbers must reject stale snapshot"
    );
}

#[test]
fn snapshot_live_query_admission_rejects_display_when_and_pending_fontification() {
    use crate::window::{DisplayRowSnapshot, SnapshotDisplayWhenStatus};

    let mut eval = crate::test_utils::unit_context();
    let buf_id = eval
        .edit
        .buffers
        .create_buffer(" *snapshot-admission-22138*");
    eval.set_current_buffer_unrecorded(buf_id)
        .expect("switch buffer");
    eval.edit
        .buffers
        .get_mut(buf_id)
        .expect("buffer")
        .insert("line1\nline2\nline3\n");
    eval.edit
        .buffers
        .get_mut(buf_id)
        .expect("buffer")
        .goto_emacs_byte_pos(neovm_edit::buffer::EmacsBytePos::new(0));
    let fid = eval.frame_manager_mut().create_frame("F", 640, 480, buf_id);
    let wid = eval
        .frame_manager()
        .get(fid)
        .expect("frame")
        .selected_window;

    let install_snapshot = |eval: &mut neovm_eval::emacs_core::eval::Context,
                            status: SnapshotDisplayWhenStatus| {
        let freshness = eval
            .window_display_snapshot_freshness_at_live_point(fid, wid, buf_id)
            .expect("freshness");
        eval.frame_manager_mut()
            .get_mut(fid)
            .expect("frame")
            .commit_redisplay_cache_for_test(vec![WindowDisplaySnapshot {
                window_id: wid,
                layout_freshness: Some(freshness),
                display_when_status: status,
                rows: vec![DisplayRowSnapshot {
                    row: 0,
                    y: 0,
                    height: 16,
                    start_buffer_pos: Some(LispCharPos1::new(1)),
                    end_buffer_pos: Some(LispCharPos1::new(18)),
                    ..DisplayRowSnapshot::default()
                }],
                ..WindowDisplaySnapshot::default()
            }]);
    };

    // 1. HasSitesOrUnknown must deny BOTH exact-point and point-ignoring reuse
    //    because `(when FORM . SPEC)` can read an arbitrary Lisp variable
    //    mutated via `setq` without moving point.
    install_snapshot(&mut eval, SnapshotDisplayWhenStatus::HasSitesOrUnknown);
    let same_pt = eval
        .window_display_snapshot_freshness_at_live_point(fid, wid, buf_id)
        .expect("freshness");
    assert!(
        eval.fresh_window_display_snapshot_for(fid, wid, &same_pt)
            .is_none(),
        "HasSitesOrUnknown must deny exact-point reuse"
    );
    assert!(
        eval.fresh_viewport_or_scroll_carried_snapshot_for(fid, wid, &same_pt)
            .is_none(),
        "HasSitesOrUnknown must deny viewport reuse"
    );
    assert!(
        eval.fresh_viewport_or_scroll_carried_snapshot_for_motion(fid, wid, buf_id, &same_pt)
            .is_none(),
        "HasSitesOrUnknown must deny motion reuse even at same point"
    );

    // 2. Non-nil `fontification-functions` with unfontified text in the
    //    snapshot span denies reuse (exact and point-ignoring).
    eval.eval_str("(set (make-local-variable 'fontification-functions) (list 'ignore))")
        .expect("set fontification-functions");
    install_snapshot(&mut eval, SnapshotDisplayWhenStatus::NoSites);
    let same_pt = eval
        .window_display_snapshot_freshness_at_live_point(fid, wid, buf_id)
        .expect("freshness");
    assert!(
        eval.fresh_window_display_snapshot_for(fid, wid, &same_pt)
            .is_none(),
        "unfontified text with fontification-functions must deny exact reuse"
    );
    assert!(
        eval.fresh_viewport_or_scroll_carried_snapshot_for_motion(fid, wid, buf_id, &same_pt)
            .is_none(),
        "unfontified text with fontification-functions must deny motion reuse"
    );

    // 3. Marking the snapshot range `fontified = t` across multiple face
    //    intervals restores reuse (steady state under jit-lock-mode after
    //    redisplay) AND populates the per-snapshot `fontified_span_memo`.
    {
        let buf = eval.edit.buffers.get_mut(buf_id).expect("buffer");
        let region = buf.accessible_emacs_byte_region();
        let range = neovm_edit::buffer::EmacsByteRange::new(region.start(), region.end());
        buf.text_props_put_property_in_emacs_byte_range(
            range,
            Value::from_sym_id(neovm_value::intern::WellKnown::Fontified.id()),
            Value::T,
        );
        // Split into multiple text-property intervals with distinct faces so
        // the `fontified` run loop must cross interval boundaries.
        let face_key = Value::from_sym_id(neovm_value::intern::WellKnown::Face.id());
        buf.text_props_put_property_in_emacs_byte_range(
            neovm_edit::buffer::EmacsByteRange::from_usize(0, 6),
            face_key,
            Value::symbol("bold"),
        );
        buf.text_props_put_property_in_emacs_byte_range(
            neovm_edit::buffer::EmacsByteRange::from_usize(6, 12),
            face_key,
            Value::symbol("italic"),
        );
    }
    install_snapshot(&mut eval, SnapshotDisplayWhenStatus::NoSites);
    eval.edit
        .buffers
        .get_mut(buf_id)
        .expect("buffer")
        .goto_emacs_byte_pos(neovm_edit::buffer::EmacsBytePos::new(6));
    let moved_pt = eval
        .window_display_snapshot_freshness_at_live_point(fid, wid, buf_id)
        .expect("freshness");
    let reused = eval
        .fresh_viewport_or_scroll_carried_snapshot_for_motion(fid, wid, buf_id, &moved_pt)
        .expect("fully fontified multi-interval snapshot range must allow motion reuse");
    assert_eq!(
        reused.fontified_span_memo.get(),
        Some(true),
        "live query must memoize fully-fontified result on published snapshot"
    );
    assert!(
        eval.retained_position_rows_fresh_ignoring_point(fid, wid, buf_id, &moved_pt),
        "fully fontified snapshot range must allow position reuse under jit-lock"
    );

    // 4. `NotWalked` snapshot: allowed when buffer lacks `display (when ...)`
    //    sources, denied on BOTH exact-point and point-ignoring queries once a
    //    `display` text property is present (M1).
    install_snapshot(&mut eval, SnapshotDisplayWhenStatus::NotWalked);
    let same_pt = eval
        .window_display_snapshot_freshness_at_live_point(fid, wid, buf_id)
        .expect("freshness");
    assert!(
        eval.fresh_window_display_snapshot_for(fid, wid, &same_pt)
            .is_some(),
        "NotWalked without display-when sources allows exact-point reuse"
    );
    {
        let buf = eval.edit.buffers.get_mut(buf_id).expect("buffer");
        buf.text_props_put_property_in_emacs_byte_range(
            neovm_edit::buffer::EmacsByteRange::from_usize(0, 5),
            Value::from_sym_id(neovm_value::intern::WellKnown::Display.id()),
            Value::string("X"),
        );
    }
    install_snapshot(&mut eval, SnapshotDisplayWhenStatus::NotWalked);
    let same_pt = eval
        .window_display_snapshot_freshness_at_live_point(fid, wid, buf_id)
        .expect("freshness");
    assert!(
        eval.fresh_window_display_snapshot_for(fid, wid, &same_pt)
            .is_none(),
        "NotWalked with display text property must deny exact-point reuse"
    );
    assert!(
        eval.fresh_viewport_or_scroll_carried_snapshot_for_motion(fid, wid, buf_id, &same_pt)
            .is_none(),
        "NotWalked with display text property must deny motion reuse"
    );

    // 5. Scroll-carried snapshot path (`fresh_scroll_carried_snapshot_for_motion`
    //    and `fresh_viewport_or_scroll_carried_snapshot_for`) enforces the same
    //    live-query gate.
    let install_scroll_carried = |eval: &mut neovm_eval::emacs_core::eval::Context,
                                  status: SnapshotDisplayWhenStatus,
                                  start_pos: i64,
                                  end_pos: i64| {
        let freshness = eval
            .window_display_snapshot_freshness_at_live_point(fid, wid, buf_id)
            .expect("freshness");
        let snap = std::sync::Arc::new(WindowDisplaySnapshot {
            window_id: wid,
            layout_freshness: Some(freshness),
            display_when_status: status,
            rows: vec![DisplayRowSnapshot {
                row: 0,
                y: 0,
                height: 16,
                start_buffer_pos: Some(LispCharPos1::new(start_pos)),
                end_buffer_pos: Some(LispCharPos1::new(end_pos)),
                ..DisplayRowSnapshot::default()
            }],
            ..WindowDisplaySnapshot::default()
        });
        let frame = eval.frame_manager_mut().get_mut(fid).expect("frame");
        frame.commit_redisplay_cache_for_test(Vec::new());
        frame.set_scroll_carried_snapshot(wid, Some(snap));
    };
    install_scroll_carried(
        &mut eval,
        SnapshotDisplayWhenStatus::HasSitesOrUnknown,
        1,
        18,
    );
    let cur = eval
        .window_display_snapshot_freshness_at_live_point(fid, wid, buf_id)
        .expect("freshness");
    assert!(
        eval.fresh_scroll_carried_snapshot_for_motion(fid, wid, buf_id, &cur)
            .is_none(),
        "scroll-carried HasSitesOrUnknown must deny motion reuse"
    );
    install_scroll_carried(&mut eval, SnapshotDisplayWhenStatus::NoSites, 1, 18);
    assert!(
        eval.fresh_scroll_carried_snapshot_for_motion(fid, wid, buf_id, &cur)
            .is_some(),
        "scroll-carried NoSites fully fontified must allow motion reuse"
    );

    // 6. Unfontified hole OUTSIDE the snapshot span keeps reuse, while an
    //    unfontified prefix on a continued first line (before `window-start`)
    //    denies reuse (LOW (a)), and narrowed `ZV < Z` with unfontified `ZV`
    //    denies reuse (LOW (b)).
    {
        let buf = eval.edit.buffers.get_mut(buf_id).expect("buffer");
        let fontified_key = Value::from_sym_id(neovm_value::intern::WellKnown::Fontified.id());
        // Mark line3 (bytes 12..18) unfontified while line1..line2 (bytes 0..12)
        // remain fontified.
        buf.text_props_put_property_in_emacs_byte_range(
            neovm_edit::buffer::EmacsByteRange::from_usize(12, 18),
            fontified_key,
            Value::NIL,
        );
    }
    // Snapshot covering only bytes 0..11 (1-based 1..11) has no unfontified chars.
    install_scroll_carried(&mut eval, SnapshotDisplayWhenStatus::NoSites, 1, 11);
    let cur = eval
        .window_display_snapshot_freshness_at_live_point(fid, wid, buf_id)
        .expect("freshness");
    assert!(
        eval.fresh_scroll_carried_snapshot_for_motion(fid, wid, buf_id, &cur)
            .is_some(),
        "unfontified hole outside snapshot span must keep reuse"
    );
    // Continued line starting mid-line (1-based pos 15 inside line3 = 13..18),
    // with 15..18 fontified and prefix 13..14 unfontified: must deny reuse!
    {
        let buf = eval.edit.buffers.get_mut(buf_id).expect("buffer");
        let fontified_key = Value::from_sym_id(neovm_value::intern::WellKnown::Fontified.id());
        buf.text_props_put_property_in_emacs_byte_range(
            neovm_edit::buffer::EmacsByteRange::from_usize(14, 18),
            fontified_key,
            Value::T,
        );
    }
    install_scroll_carried(&mut eval, SnapshotDisplayWhenStatus::NoSites, 15, 18);
    let cur = eval
        .window_display_snapshot_freshness_at_live_point(fid, wid, buf_id)
        .expect("freshness");
    assert!(
        eval.fresh_scroll_carried_snapshot_for_motion(fid, wid, buf_id, &cur)
            .is_none(),
        "continued first row with unfontified line prefix before window-start must deny reuse"
    );
    // Narrow to 1..13 (0-based 0..12, ZV = 13 < Z = 19) where chars 1..12 are
    // fontified and char at ZV = 13 (0-based 12) is unfontified: must deny reuse!
    {
        let buf = eval.edit.buffers.get_mut(buf_id).expect("buffer");
        buf.narrow_to_emacs_byte_range(neovm_edit::buffer::EmacsByteRange::from_usize(0, 12));
    }
    install_scroll_carried(&mut eval, SnapshotDisplayWhenStatus::NoSites, 1, 13);
    let cur = eval
        .window_display_snapshot_freshness_at_live_point(fid, wid, buf_id)
        .expect("freshness");
    assert!(
        eval.fresh_scroll_carried_snapshot_for_motion(fid, wid, buf_id, &cur)
            .is_none(),
        "narrowed buffer with unfontified char at ZV < Z must deny reuse"
    );
    // Empty narrowed region at BEGV == ZV == 13 < Z with unfontified char at 13:
    {
        let buf = eval.edit.buffers.get_mut(buf_id).expect("buffer");
        buf.narrow_to_emacs_byte_range(neovm_edit::buffer::EmacsByteRange::from_usize(12, 12));
    }
    install_scroll_carried(&mut eval, SnapshotDisplayWhenStatus::NoSites, 13, 13);
    let cur = eval
        .window_display_snapshot_freshness_at_live_point(fid, wid, buf_id)
        .expect("freshness");
    assert!(
        eval.fresh_scroll_carried_snapshot_for_motion(fid, wid, buf_id, &cur)
            .is_none(),
        "empty narrowed region with BEGV == ZV < Z and unfontified char at ZV must deny reuse"
    );
}

#[test]
fn query_window_layout_scope_unavailable_preserves_window_point() {
    let mut eval = crate::test_utils::unit_context();
    let buf_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    {
        let buf = eval.edit.buffers.get_mut(buf_id).expect("buffer");
        buf.insert("alpha line\nbeta line\ngamma line\n");
    }
    let fid = eval
        .frame_manager_mut()
        .create_frame("test", 800, 600, buf_id);
    let wid = eval
        .frame_manager()
        .get(fid)
        .expect("frame")
        .selected_window;
    eval.set_window_point_for_redisplay(fid, wid, LispCharPos1::new(1));
    // Move buffer point without syncing `Window::Leaf.point`, matching
    // `(goto-char ...)` before a display pass.
    eval.edit
        .buffers
        .get_mut(buf_id)
        .expect("buffer")
        .goto_emacs_byte_pos(neovm_edit::buffer::EmacsBytePos::new(15));

    let outcome = eval
        .query_window_layout_scope(
            fid,
            wid,
            crate::window::WindowLayoutQueryScope::Position {
                target: LispCharPos1::new(16),
            },
        )
        .expect("unavailable layout query should not error");
    assert!(
        matches!(
            outcome,
            crate::window::WindowLayoutQueryOutcome::Unavailable
        ),
        "expected Unavailable without an installed adapter"
    );
    let leaf_point = match eval
        .frame_manager()
        .get(fid)
        .expect("frame")
        .find_window(wid)
        .expect("leaf")
    {
        Window::Leaf { point, .. } => point,
        other => panic!("expected leaf window, got {other:?}"),
    };
    assert_eq!(
        *leaf_point,
        LispCharPos1::new(1),
        "Unavailable layout query must not mutate Window::Leaf.point"
    );
}

#[test]
fn whole_scroll_inhibits_fontification_functions_for_long_lines_and_fast_scroll() {
    let mut eval = crate::test_utils::unit_context();
    let buf_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    {
        let buf = eval.edit.buffers.get_mut(buf_id).expect("buffer");
        buf.insert(&"a".repeat(20_000));
        buf.insert("\n");
        for i in 0..80 {
            buf.insert(&format!("line-{i:03}\n"));
        }
        buf.goto_emacs_byte_pos(neovm_edit::buffer::EmacsBytePos::new(0));
    }
    let fid = eval
        .frame_manager_mut()
        .create_frame("test", 800, 320, buf_id);
    eval.frame_manager_mut()
        .get_mut(fid)
        .expect("frame")
        .initial = false;
    let wid = eval
        .frame_manager()
        .get(fid)
        .expect("frame")
        .selected_window;
    eval.eval_str(
        "(progn
           (setq truncate-lines t)
           (setq long-line-threshold 10000)
           (set (make-local-variable 'fontification-functions)
                (list (lambda (_p) (setq test-font-calls (1+ test-font-calls)) nil)))
           (setq test-font-calls 0))",
    )
    .expect("setup long-line buffer");
    eval.refresh_long_line_optimizations(buf_id);
    assert!(
        eval.edit
            .buffers
            .get(buf_id)
            .expect("buffer")
            .long_line_optimizations_p(),
        "long-line threshold should be active"
    );
    // Install a query adapter that observes `fontification-functions` inside
    // `scroll-down`'s `pos-visible-in-window-p` call, proving GNU `src/window.c:6178-6179`
    // binds `fontification-functions` to nil for the whole scroll AND restores
    // the buffer-local binding afterward (including on `beginning-of-buffer` error).
    let observed_called = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let observed_non_nil = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let called_clone = observed_called.clone();
    let non_nil_clone = observed_non_nil.clone();
    eval.install_window_layout_query(move |ctx, _f, _w, _scope| {
        called_clone.store(true, std::sync::atomic::Ordering::SeqCst);
        let is_non_nil = ctx
            .edit
            .buffers
            .get(buf_id)
            .and_then(|buf| {
                ctx.variable_value_in_buffer_inline(
                    Some(buf),
                    neovm_value::intern::WellKnown::FontificationFunctions.id(),
                )
            })
            .is_some_and(|v| !v.is_nil());
        non_nil_clone.store(is_non_nil, std::sync::atomic::Ordering::SeqCst);
        crate::window::WindowLayoutQueryOutcome::Unavailable
    })
    .expect("install query adapter");
    // `scroll-down` at BOB signals `beginning-of-buffer`; verify it still
    // binds `fontification-functions` to nil during the scroll and restores
    // the buffer-local value on unwind.
    let err = crate::emacs_core::window_cmds::builtin_scroll_down(&mut eval, &[]);
    assert!(err.is_err(), "scroll-down at BOB must signal error");
    assert!(
        observed_called.load(std::sync::atomic::Ordering::SeqCst),
        "scroll-down should reach layout query probe"
    );
    assert!(
        !observed_non_nil.load(std::sync::atomic::Ordering::SeqCst),
        "fontification-functions must be specbound to nil during whole long-line scroll"
    );
    let restored = eval
        .edit
        .buffers
        .get(buf_id)
        .and_then(|buf| {
            eval.variable_value_in_buffer_inline(
                Some(buf),
                neovm_value::intern::WellKnown::FontificationFunctions.id(),
            )
        })
        .is_some_and(|v| !v.is_nil());
    assert!(
        restored,
        "buffer-local fontification-functions must be restored after scroll unwind"
    );
    let _ = wid;
}

#[test]
fn scroll_command_fast_imprecise_uninterned_minus_and_other_buffer_switch() {
    let mut eval = crate::test_utils::unit_context();
    let buf_a = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    {
        let buf = eval.edit.buffers.get_mut(buf_a).expect("buffer a");
        for i in 0..80 {
            buf.insert(&format!("line-{i:03}\n"));
        }
        buf.goto_emacs_byte_pos(neovm_edit::buffer::EmacsBytePos::new(0));
    }
    let buf_b = eval.edit.buffers.create_buffer("*other-scroll-test*");
    {
        let buf = eval.edit.buffers.get_mut(buf_b).expect("buffer b");
        buf.insert("short-1\nshort-2\n");
        buf.goto_emacs_byte_pos(neovm_edit::buffer::EmacsBytePos::new(5));
    }
    let fid = eval
        .frame_manager_mut()
        .create_frame("test", 800, 320, buf_a);
    eval.frame_manager_mut()
        .get_mut(fid)
        .expect("frame")
        .initial = false;
    eval.eval_str(
        "(progn
           (setq truncate-lines nil)
           (set (make-local-variable 'fontification-functions)
                (list (lambda (_p) nil))))",
    )
    .expect("setup ordinary buffer a");
    assert!(
        !eval
            .edit
            .buffers
            .get(buf_a)
            .expect("buffer a")
            .long_line_optimizations_p(),
        "ordinary buffer must not trigger long-line optimizations"
    );

    let observed_called = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let observed_font_non_nil = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let observed_cur_buf_is_a = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let c1 = observed_called.clone();
    let c2 = observed_font_non_nil.clone();
    let c3 = observed_cur_buf_is_a.clone();
    eval.install_window_layout_query(move |ctx, _f, _w, _scope| {
        c1.store(true, std::sync::atomic::Ordering::SeqCst);
        c3.store(
            ctx.edit.buffers.current_buffer_id() == Some(buf_a),
            std::sync::atomic::Ordering::SeqCst,
        );
        let is_non_nil = ctx
            .edit
            .buffers
            .get(buf_a)
            .and_then(|buf| {
                ctx.variable_value_in_buffer_inline(
                    Some(buf),
                    neovm_value::intern::WellKnown::FontificationFunctions.id(),
                )
            })
            .is_some_and(|v| !v.is_nil());
        c2.store(is_non_nil, std::sync::atomic::Ordering::SeqCst);
        crate::window::WindowLayoutQueryOutcome::Unavailable
    })
    .expect("install query adapter");

    // Case 1 (N6, non-inhibited path): current buffer is buf_b while selected
    // window shows buf_a; `fast-but-imprecise-scrolling` is nil and buf_a has
    // no long lines. `scroll-up` must switch to buf_a unconditionally, leave
    // `fontification-functions` non-nil, and restore buf_b + its point.
    eval.set_current_buffer_unrecorded(buf_b)
        .expect("switch to buf_b");
    observed_called.store(false, std::sync::atomic::Ordering::SeqCst);
    observed_font_non_nil.store(false, std::sync::atomic::Ordering::SeqCst);
    observed_cur_buf_is_a.store(false, std::sync::atomic::Ordering::SeqCst);
    crate::emacs_core::window_cmds::builtin_scroll_up(&mut eval, &[Value::fixnum(1)])
        .expect("scroll-up 1 from buf_b");
    assert!(observed_called.load(std::sync::atomic::Ordering::SeqCst));
    assert!(
        observed_cur_buf_is_a.load(std::sync::atomic::Ordering::SeqCst),
        "scroll-up must make the selected window's buffer current even on non-inhibited paths (N6)"
    );
    assert!(
        observed_font_non_nil.load(std::sync::atomic::Ordering::SeqCst),
        "non-whole scroll must keep fontification-functions non-nil"
    );
    assert_eq!(
        eval.edit.buffers.current_buffer_id(),
        Some(buf_b),
        "caller current buffer buf_b must be restored after scroll-up"
    );
    assert_eq!(
        eval.edit
            .buffers
            .get(buf_b)
            .expect("buf_b")
            .point_emacs_byte_pos(),
        neovm_edit::buffer::EmacsBytePos::new(5),
        "caller buffer point must be preserved after scroll-up"
    );

    // Case 2 (N7, fast-but-imprecise-scrolling = t on ordinary non-long-line
    // buffer, invoked from buf_b): whole scroll must bind
    // `fontification-functions` to nil in buf_a and restore it afterward.
    eval.eval_str("(setq fast-but-imprecise-scrolling t)")
        .expect("enable fast-but-imprecise-scrolling");
    observed_called.store(false, std::sync::atomic::Ordering::SeqCst);
    observed_font_non_nil.store(true, std::sync::atomic::Ordering::SeqCst);
    observed_cur_buf_is_a.store(false, std::sync::atomic::Ordering::SeqCst);
    crate::emacs_core::window_cmds::builtin_scroll_up(&mut eval, &[])
        .expect("whole scroll-up with fast-but-imprecise-scrolling from buf_b");
    assert!(observed_called.load(std::sync::atomic::Ordering::SeqCst));
    assert!(observed_cur_buf_is_a.load(std::sync::atomic::Ordering::SeqCst));
    assert!(
        !observed_font_non_nil.load(std::sync::atomic::Ordering::SeqCst),
        "whole scroll with fast-but-imprecise-scrolling = t must bind fontification-functions to nil"
    );
    assert_eq!(eval.edit.buffers.current_buffer_id(), Some(buf_b));

    // Case 3 (N5): uninterned `(make-symbol "-")` is NOT `eq` to `'-`, so it
    // takes the non-whole branch and must NOT inhibit `fontification-functions`
    // even with `fast-but-imprecise-scrolling = t`.
    let uninterned_minus = eval
        .eval_str(r#"(make-symbol "-")"#)
        .expect("uninterned minus");
    observed_called.store(false, std::sync::atomic::Ordering::SeqCst);
    observed_font_non_nil.store(false, std::sync::atomic::Ordering::SeqCst);
    crate::emacs_core::window_cmds::builtin_scroll_up(&mut eval, &[uninterned_minus])
        .expect("scroll-up with uninterned minus");
    assert!(observed_called.load(std::sync::atomic::Ordering::SeqCst));
    assert!(
        observed_font_non_nil.load(std::sync::atomic::Ordering::SeqCst),
        "uninterned \"-\" must not be classified as whole scroll (N5)"
    );
    let restored = eval
        .edit
        .buffers
        .get(buf_a)
        .and_then(|buf| {
            eval.variable_value_in_buffer_inline(
                Some(buf),
                neovm_value::intern::WellKnown::FontificationFunctions.id(),
            )
        })
        .is_some_and(|v| !v.is_nil());
    assert!(restored);
}

#[test]
fn retained_snapshot_reuse_when_fontification_functions_changes_after_display_1166() {
    use crate::window::display::WindowDisplayContextExt;

    let mut eval = crate::test_utils::unit_context();
    let buf_id = eval
        .edit
        .buffers
        .create_buffer(" *snapshot-fontification-after-display-1166*");
    eval.set_current_buffer_unrecorded(buf_id)
        .expect("switch buffer");
    eval.edit
        .buffers
        .get_mut(buf_id)
        .expect("buffer")
        .insert("line1\nline2\nline3\n");
    eval.edit
        .buffers
        .get_mut(buf_id)
        .expect("buffer")
        .goto_emacs_byte_pos(neovm_edit::buffer::EmacsBytePos::new(0));
    let fid = eval.frame_manager_mut().create_frame("F", 640, 480, buf_id);
    let wid = eval
        .frame_manager()
        .get(fid)
        .expect("frame")
        .selected_window;

    let install_snapshot = |eval: &mut neovm_eval::emacs_core::eval::Context| {
        let freshness = eval
            .window_display_snapshot_freshness_at_live_point(fid, wid, buf_id)
            .expect("freshness");
        eval.frame_manager_mut()
            .get_mut(fid)
            .expect("frame")
            .commit_redisplay_cache_for_test(vec![WindowDisplaySnapshot {
                window_id: wid,
                layout_freshness: Some(freshness),
                display_when_status: SnapshotDisplayWhenStatus::NoSites,
                rows: vec![DisplayRowSnapshot {
                    row: 0,
                    y: 0,
                    height: 16,
                    start_buffer_pos: Some(LispCharPos1::new(1)),
                    end_buffer_pos: Some(LispCharPos1::new(18)),
                    ..DisplayRowSnapshot::default()
                }],
                ..WindowDisplaySnapshot::default()
            }]);
    };

    let set_all_fontified = |eval: &mut neovm_eval::emacs_core::eval::Context, val: Value| {
        let buf = eval.edit.buffers.get_mut(buf_id).expect("buffer");
        let region = buf.accessible_emacs_byte_region();
        let range = neovm_edit::buffer::EmacsByteRange::new(region.start(), region.end());
        buf.text_props_put_property_in_emacs_byte_range(
            range,
            Value::from_sym_id(neovm_value::intern::WellKnown::Fontified.id()),
            val,
        );
    };

    // Case 1: Buffer already has `fontified = t` across the visible span,
    // snapshot was published with `fontification-functions = nil`, and then
    // `fontification-functions` becomes non-nil after display (issue #1166).
    // GNU `handle_fontified_prop` (`src/xdisp.c:4679-4689`) invokes zero
    // callbacks on already-fontified text, so retained snapshots stay reusable.
    set_all_fontified(&mut eval, Value::T);
    install_snapshot(&mut eval);
    eval.eval_str("(set (make-local-variable 'fontification-functions) (list 'ignore))")
        .expect("set fontification-functions after display");
    let current = eval
        .window_display_snapshot_freshness_at_live_point(fid, wid, buf_id)
        .expect("freshness");
    assert!(
        eval.fresh_window_display_snapshot_for(fid, wid, &current)
            .is_some(),
        "fontified span must stay reusable after fontification-functions is set post-display"
    );
    assert!(
        eval.fresh_viewport_display_snapshot(fid, wid, buf_id)
            .is_some(),
        "viewport snapshot must stay reusable after fontification-functions is set post-display"
    );
    assert!(
        eval.fresh_viewport_or_scroll_carried_snapshot_for(fid, wid, &current)
            .is_some(),
        "viewport-or-scroll snapshot must stay reusable on fontified span"
    );
    assert!(
        eval.fresh_viewport_or_scroll_carried_snapshot_for_motion(fid, wid, buf_id, &current)
            .is_some(),
        "motion snapshot must stay reusable on fontified span"
    );
    assert!(
        eval.retained_position_rows_fresh_ignoring_point(fid, wid, buf_id, &current),
        "point-ignoring position rows must stay reusable on fontified span"
    );

    // Case 2: Replacing one non-nil hook list with another on an already-fontified
    // span must also stay reusable.
    eval.eval_str("(setq fontification-functions (list (lambda (_p) nil)))")
        .expect("replace fontification-functions");
    let current = eval
        .window_display_snapshot_freshness_at_live_point(fid, wid, buf_id)
        .expect("freshness");
    assert!(
        eval.fresh_window_display_snapshot_for(fid, wid, &current)
            .is_some(),
        "replacing fontification-functions on a fontified span must stay reusable"
    );

    // Case 3: Unfontified span with `fontification-functions` set after display
    // MUST still deny reuse so GNU `handle_fontified_prop` runs.
    eval.eval_str("(setq fontification-functions nil)")
        .expect("clear hook");
    set_all_fontified(&mut eval, Value::NIL);
    install_snapshot(&mut eval);
    eval.eval_str("(setq fontification-functions (list 'ignore))")
        .expect("set fontification-functions on unfontified span");
    let current = eval
        .window_display_snapshot_freshness_at_live_point(fid, wid, buf_id)
        .expect("freshness");
    assert!(
        eval.fresh_window_display_snapshot_for(fid, wid, &current)
            .is_none(),
        "unfontified span must still reject reuse when fontification-functions is non-nil"
    );
    assert!(
        !eval.retained_position_rows_fresh_ignoring_point(fid, wid, buf_id, &current),
        "unfontified span must still reject point-ignoring reuse"
    );

    // Case 4: Clearing `fontification-functions` to nil after a snapshot was
    // published with a non-nil hook must allow reuse even if text is unfontified.
    install_snapshot(&mut eval);
    eval.eval_str("(setq fontification-functions nil)")
        .expect("clear fontification-functions");
    let current = eval
        .window_display_snapshot_freshness_at_live_point(fid, wid, buf_id)
        .expect("freshness");
    assert!(
        eval.fresh_window_display_snapshot_for(fid, wid, &current)
            .is_some(),
        "clearing fontification-functions to nil must allow reuse"
    );
}

#[test]
fn retained_snapshot_prefix_fontification_reuses_fontified_prefix_with_unfontified_tail_1171() {
    use crate::window::display::{FontificationSpan, WindowDisplayContextExt};

    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::unit_context();
    let buf_id = eval.edit.buffers.create_buffer("prefix-fontified-1171");
    eval.edit.buffers.set_current(buf_id);
    eval.edit
        .buffers
        .get_mut(buf_id)
        .expect("buffer")
        .insert("row0\nrow1\nrow2\nrow3\n");
    let fid = eval
        .frame_manager_mut()
        .create_frame("F-prefix-1171", 800, 600, buf_id);
    let wid = eval
        .frame_manager()
        .get(fid)
        .expect("frame")
        .selected_window;

    // Fontify ONLY rows 0 and 1 (`row0\nrow1\n` = bytes 0..10, 1-based 1..11),
    // leaving rows 2 and 3 (`row2\nrow3\n` = 1-based 11..21) unfontified.
    {
        let buf = eval.edit.buffers.get_mut(buf_id).expect("buffer");
        buf.text_props_put_property_in_emacs_byte_range(
            neovm_edit::buffer::EmacsByteRange::new(
                neovm_edit::buffer::EmacsBytePos::new(0),
                neovm_edit::buffer::EmacsBytePos::new(10),
            ),
            Value::from_sym_id(neovm_value::intern::WellKnown::Fontified.id()),
            Value::T,
        );
    }

    let make_row =
        |row: i64, start: i64, end: i64, end_source: DisplayRowEndSource| DisplayRowSnapshot {
            row,
            y: row * 16,
            height: 16,
            start_buffer_pos: Some(LispCharPos1::new(start)),
            end_buffer_pos: Some(LispCharPos1::new(end)),
            end_source,
            ..DisplayRowSnapshot::default()
        };
    let make_pt = |row: i64, pos: i64| DisplayPointSnapshot {
        role: DisplayPointRole::Glyph,
        buffer_pos: LispCharPos1::new(pos),
        x: ((pos - 1) % 5) * 8,
        y: row * 16,
        width: 8,
        height: 16,
        row,
        col: (pos - 1) % 5,
    };

    let freshness = eval
        .window_display_snapshot_freshness_at_live_point(fid, wid, buf_id)
        .expect("freshness");
    eval.frame_manager_mut()
        .get_mut(fid)
        .expect("frame")
        .commit_redisplay_cache_for_test(vec![WindowDisplaySnapshot {
            window_id: wid,
            layout_freshness: Some(freshness),
            display_when_status: SnapshotDisplayWhenStatus::NoSites,
            rows: vec![
                make_row(0, 1, 5, DisplayRowEndSource::BufferNewline),
                make_row(1, 6, 10, DisplayRowEndSource::BufferNewline),
                make_row(2, 11, 15, DisplayRowEndSource::BufferNewline),
                make_row(3, 16, 20, DisplayRowEndSource::BufferNewline),
            ],
            points: vec![make_pt(0, 1), make_pt(1, 6), make_pt(1, 10), make_pt(2, 11)],
            ..WindowDisplaySnapshot::default()
        }]);

    // Install `fontification-functions` post-display without modifying buffer
    // properties (`props_modified_tick` unchanged).
    eval.eval_str("(set (make-local-variable 'fontification-functions) (list 'ignore))")
        .expect("set fontification-functions");
    let current = eval
        .window_display_snapshot_freshness_at_live_point(fid, wid, buf_id)
        .expect("freshness");

    // 1. EntireSnapshot MUST be refused because rows 2..3 are unfontified.
    assert!(
        eval.fresh_window_display_snapshot_for_span(
            fid,
            wid,
            &current,
            FontificationSpan::EntireSnapshot,
        )
        .is_none(),
        "EntireSnapshot must refuse when tail rows lack fontified"
    );

    // 2. PrefixThrough on fontified clean-newline rows 0 and 1 (including `\n`
    //    at pos 10) MUST succeed (matching attested GNU 31.1 oracle:
    //    pos1=nil pos6=nil pos10=nil).
    for target in [1, 6, 10] {
        assert!(
            eval.fresh_window_display_snapshot_for_span(
                fid,
                wid,
                &current,
                FontificationSpan::PrefixThrough(LispCharPos1::new(target)),
            )
            .is_some(),
            "PrefixThrough({target}) must reuse snapshot when rows 0..=1 are fontified"
        );
    }

    // 3. PrefixThrough on unfontified row 2 (pos 11) MUST be refused (matching
    //    GNU 31.1 oracle: pos11=(11)).
    assert!(
        eval.fresh_window_display_snapshot_for_span(
            fid,
            wid,
            &current,
            FontificationSpan::PrefixThrough(LispCharPos1::new(11)),
        )
        .is_none(),
        "PrefixThrough(11) must refuse when row 2 is unfontified"
    );

    // 4. PrefixThrough for a position absent from the snapshot MUST fall back
    //    to EntireSnapshot and be refused (GNU walks the full viewport).
    assert!(
        eval.fresh_window_display_snapshot_for_span(
            fid,
            wid,
            &current,
            FontificationSpan::PrefixThrough(LispCharPos1::new(20)),
        )
        .is_none(),
        "PrefixThrough on absent target must fall back to EntireSnapshot and refuse"
    );

    // 5. Prefix hits must NEVER poison `fontified_span_memo` to true.
    assert!(
        eval.fresh_window_display_snapshot_for_span(
            fid,
            wid,
            &current,
            FontificationSpan::EntireSnapshot,
        )
        .is_none(),
        "PrefixThrough hits must not poison EntireSnapshot memoization"
    );

    let setup_case = |eval: &mut neovm_eval::emacs_core::eval::Context,
                      name: &str,
                      text: &str,
                      fontified_end_byte: usize,
                      rows: Vec<DisplayRowSnapshot>,
                      points: Vec<DisplayPointSnapshot>| {
        let buf_id = eval.edit.buffers.create_buffer(name);
        eval.edit.buffers.set_current(buf_id);
        eval.edit
            .buffers
            .get_mut(buf_id)
            .expect("buffer")
            .insert(text);
        if fontified_end_byte > 0 {
            let buf = eval.edit.buffers.get_mut(buf_id).expect("buffer");
            buf.text_props_put_property_in_emacs_byte_range(
                neovm_edit::buffer::EmacsByteRange::new(
                    neovm_edit::buffer::EmacsBytePos::new(0),
                    neovm_edit::buffer::EmacsBytePos::new(fontified_end_byte),
                ),
                Value::from_sym_id(neovm_value::intern::WellKnown::Fontified.id()),
                Value::T,
            );
        }
        let fid = eval
            .frame_manager_mut()
            .create_frame(&format!("F-{name}"), 800, 600, buf_id);
        let wid = eval
            .frame_manager()
            .get(fid)
            .expect("frame")
            .selected_window;
        let freshness = eval
            .window_display_snapshot_freshness_at_live_point(fid, wid, buf_id)
            .expect("freshness");
        eval.frame_manager_mut()
            .get_mut(fid)
            .expect("frame")
            .commit_redisplay_cache_for_test(vec![WindowDisplaySnapshot {
                window_id: wid,
                layout_freshness: Some(freshness),
                display_when_status: SnapshotDisplayWhenStatus::NoSites,
                rows,
                points,
                ..WindowDisplaySnapshot::default()
            }]);
        eval.eval_str("(set (make-local-variable 'fontification-functions) (list 'ignore))")
            .expect("set fontification-functions");
        let current = eval
            .window_display_snapshot_freshness_at_live_point(fid, wid, buf_id)
            .expect("freshness");
        (fid, wid, current)
    };

    // 6. Wrapped row boundary (no `\n` before `end_buffer_pos`): GNU `line_bottom_y`
    //    inspects the first char of the continuation row (attested GNU 31.1:
    //    `WRAP_PROBE w=80 calls=(81)`), so PrefixThrough on a wrapped row whose
    //    continuation char is unfontified MUST refuse reuse.
    let (fid2, wid2, current2) = setup_case(
        &mut eval,
        "prefix-wrapped-1171",
        "abcdefghij\n",
        5,
        vec![
            make_row(0, 1, 5, DisplayRowEndSource::Buffer),
            make_row(1, 6, 11, DisplayRowEndSource::BufferNewline),
        ],
        vec![make_pt(0, 1), make_pt(1, 6)],
    );
    assert!(
        eval.fresh_window_display_snapshot_for_span(
            fid2,
            wid2,
            &current2,
            FontificationSpan::PrefixThrough(LispCharPos1::new(1)),
        )
        .is_none(),
        "wrapped row must check next_row.start_buffer_pos (char 6) and refuse reuse when char 6 is unfontified"
    );

    // 7. Hidden newline followed by unfontified visible terminator (`"a\n\nb\n"`,
    //    pos 2 invisible, row 0 ends at visible `\n` pos 3; attested GNU 31.1:
    //    `HIDNL posn1=(3) vis1=(3)`): pos 3 MUST be checked and refused.
    let (fid3, wid3, current3) = setup_case(
        &mut eval,
        "prefix-hidden-nl-1171",
        "a\n\nb\n",
        2,
        vec![
            make_row(0, 1, 3, DisplayRowEndSource::BufferNewline),
            make_row(1, 4, 5, DisplayRowEndSource::BufferNewline),
        ],
        vec![make_pt(0, 1), make_pt(1, 4)],
    );
    assert!(
        eval.fresh_window_display_snapshot_for_span(
            fid3,
            wid3,
            &current3,
            FontificationSpan::PrefixThrough(LispCharPos1::new(1)),
        )
        .is_none(),
        "visible newline terminator at pos 3 must be checked and refuse reuse when unfontified"
    );

    // 8. `buffer-display-table` remapping `?\n` to `[? ]` draws the newline
    //    as a glyph and wraps instead of emitting `DisplayRowEndSource::BufferNewline`.
    //    Even though buffer byte at pos 5 is `\n`, `PrefixThrough(1)` MUST check
    //    `next_row.start_buffer_pos` (pos 6) and refuse reuse when pos 6 is unfontified.
    let (fid4, wid4, current4) = setup_case(
        &mut eval,
        "prefix-display-table-nl-1171",
        "aaaa\nbc\n",
        5,
        vec![
            make_row(0, 1, 5, DisplayRowEndSource::Buffer),
            make_row(1, 6, 8, DisplayRowEndSource::BufferNewline),
        ],
        vec![make_pt(0, 1), make_pt(1, 6)],
    );
    assert!(
        eval.fresh_window_display_snapshot_for_span(
            fid4,
            wid4,
            &current4,
            FontificationSpan::PrefixThrough(LispCharPos1::new(1)),
        )
        .is_none(),
        "wrapped row ending on display-table-remapped newline must check pos 6 and refuse reuse"
    );

    // 9. Wrapped row with NO subsequent sourced row before EOB (e.g. Position
    //    query snapshot ending at the wrapped target row, or bottom viewport
    //    row wrapping off-viewport): must fail closed rather than skipping an
    //    unverified continuation character, even after `EntireSnapshot` caches
    //    `fontified_span_memo = true` for the covered span `1..=5`.
    let (fid5, wid5, current5) = setup_case(
        &mut eval,
        "prefix-wrapped-no-next-1171",
        "abcdefghij\n",
        5,
        vec![make_row(0, 1, 5, DisplayRowEndSource::Buffer)],
        vec![make_pt(0, 1)],
    );
    assert!(
        eval.fresh_window_display_snapshot_for_span(
            fid5,
            wid5,
            &current5,
            FontificationSpan::PrefixThrough(LispCharPos1::new(1)),
        )
        .is_none(),
        "wrapped row with no next sourced row before EOB must fail closed"
    );
    assert!(
        eval.fresh_window_display_snapshot_for_span(
            fid5,
            wid5,
            &current5,
            FontificationSpan::EntireSnapshot,
        )
        .is_some(),
        "EntireSnapshot covers only the snapshot's fontified 1..=5 span and populates the memo"
    );
    assert!(
        eval.fresh_window_display_snapshot_for_span(
            fid5,
            wid5,
            &current5,
            FontificationSpan::PrefixThrough(LispCharPos1::new(1)),
        )
        .is_none(),
        "PrefixThrough must still fail closed on unverified continuation after EntireSnapshot memoizes true"
    );

    // 10. Wrapped row followed by a sourceless overlay row (`start_buffer_pos: None`)
    //     and then a sourced row (`start_buffer_pos: Some(6)`): must skip past the
    //     sourceless row to check pos 6 and refuse reuse when pos 6 is unfontified.
    let sourceless_row = DisplayRowSnapshot {
        row: 1,
        y: 16,
        height: 16,
        start_buffer_pos: None,
        end_buffer_pos: None,
        end_source: DisplayRowEndSource::DisplayStringWrap,
        ..DisplayRowSnapshot::default()
    };
    let (fid6, wid6, current6) = setup_case(
        &mut eval,
        "prefix-wrapped-sourceless-next-1171",
        "abcdefghij\n",
        5,
        vec![
            make_row(0, 1, 5, DisplayRowEndSource::Buffer),
            sourceless_row,
            make_row(2, 6, 11, DisplayRowEndSource::BufferNewline),
        ],
        vec![make_pt(0, 1), make_pt(2, 6)],
    );
    assert!(
        eval.fresh_window_display_snapshot_for_span(
            fid6,
            wid6,
            &current6,
            FontificationSpan::PrefixThrough(LispCharPos1::new(1)),
        )
        .is_none(),
        "wrapped row followed by sourceless row must still check next sourced row start (pos 6)"
    );

    // 11. Final non-newline row at EOB (no trailing `\n`, `max_lisp == ZV == Z`):
    //     all buffer chars `< Z` are covered, so reuse succeeds when fontified.
    let (fid7, wid7, current7) = setup_case(
        &mut eval,
        "prefix-eob-no-newline-1171",
        "abcde",
        5,
        vec![make_row(0, 1, 5, DisplayRowEndSource::Buffer)],
        vec![make_pt(0, 1)],
    );
    assert!(
        eval.fresh_window_display_snapshot_for_span(
            fid7,
            wid7,
            &current7,
            FontificationSpan::PrefixThrough(LispCharPos1::new(1)),
        )
        .is_some(),
        "non-newline final row reaching EOB has no continuation char and must allow reuse"
    );

    // 12. Lazy $O(\log R)$ `WindowDisplaySnapshot::prefix_row_span` index:
    //     covers tall sorted snapshots, unsorted/duplicate synthetic rows,
    //     sourceless intermediate rows, `truncated_end_buffer_pos`, and clean
    //     cache reset on `Clone`.
    let tall_sorted = WindowDisplaySnapshot {
        rows: (0..100i64)
            .map(|r| {
                make_row(
                    r,
                    r * 10 + 1,
                    (r + 1) * 10,
                    DisplayRowEndSource::BufferNewline,
                )
            })
            .collect(),
        ..WindowDisplaySnapshot::default()
    };
    let mid = tall_sorted.prefix_row_span(49).expect("row 49");
    assert_eq!(mid.prefix_min, Some(LispCharPos1::new(1)));
    assert_eq!(mid.prefix_max, Some(LispCharPos1::new(500)));
    assert_eq!(mid.next_sourced_row_start, Some(LispCharPos1::new(501)));
    assert_eq!(mid.end_source, DisplayRowEndSource::BufferNewline);
    assert!(!mid.truncated);
    assert_eq!(
        tall_sorted
            .prefix_row_span(99)
            .unwrap()
            .next_sourced_row_start,
        None
    );
    assert!(tall_sorted.prefix_row_span(100).is_none());
    assert_eq!(tall_sorted.fontified_span_memo.get(), None);

    let mut dup_row1_second = make_row(1, 7, 10, DisplayRowEndSource::Buffer);
    dup_row1_second.truncated_end_buffer_pos = Some(LispCharPos1::new(12));
    let complex_snap = WindowDisplaySnapshot {
        rows: vec![
            make_row(3, 15, 20, DisplayRowEndSource::BufferNewline),
            make_row(0, 1, 5, DisplayRowEndSource::BufferNewline),
            make_row(1, 6, 8, DisplayRowEndSource::BufferNewline),
            dup_row1_second,
            DisplayRowSnapshot {
                row: 2,
                y: 32,
                height: 16,
                start_buffer_pos: None,
                end_buffer_pos: None,
                end_source: DisplayRowEndSource::DisplayStringWrap,
                ..DisplayRowSnapshot::default()
            },
        ],
        ..WindowDisplaySnapshot::default()
    };
    let row0 = complex_snap.prefix_row_span(0).expect("row 0");
    assert_eq!(row0.prefix_min, Some(LispCharPos1::new(1)));
    assert_eq!(row0.prefix_max, Some(LispCharPos1::new(5)));
    assert_eq!(row0.next_sourced_row_start, Some(LispCharPos1::new(6)));

    let row1 = complex_snap.prefix_row_span(1).expect("row 1");
    assert_eq!(row1.prefix_max, Some(LispCharPos1::new(12)));
    assert!(row1.truncated);
    assert_eq!(row1.end_source, DisplayRowEndSource::Buffer);
    // Row 2 is sourceless, so `next_sourced_row_start` skips to row 3 (pos 15).
    assert_eq!(row1.next_sourced_row_start, Some(LispCharPos1::new(15)));

    let row3 = complex_snap.prefix_row_span(3).expect("row 3");
    assert_eq!(row3.prefix_max, Some(LispCharPos1::new(20)));
    assert_eq!(row3.next_sourced_row_start, None);
    assert_eq!(complex_snap.fontified_span_memo.get(), None);

    // Cloning resets `prefix_row_spans`, so mutating `cloned.rows` recomputes cleanly.
    let mut cloned = complex_snap.clone();
    cloned.rows = vec![make_row(0, 50, 60, DisplayRowEndSource::BufferNewline)];
    let cloned_row0 = cloned.prefix_row_span(0).expect("cloned row 0");
    assert_eq!(cloned_row0.prefix_min, Some(LispCharPos1::new(50)));
    assert_eq!(cloned_row0.prefix_max, Some(LispCharPos1::new(60)));
    assert_eq!(cloned_row0.next_sourced_row_start, None);
    assert!(cloned.prefix_row_span(1).is_none());
}
