use super::*;
use crate::display_row::face_state::DisplayRowGlyphMeasurer;
use crate::font::frame_fonts::FrameFonts;
use crate::glyph_advance::GlyphAdvanceQuantization;
use crate::neovm_bridge::ResolvedFace;

fn geometry(width: f32) -> RowProgramGeometry {
    RowProgramGeometry {
        inherited_line_spacing: 0.0,
        overline_margin: crate::types::OverlineMargin::GNU_DEFAULT,
        character_wrap: false,
        word_wrap: false,
        word_wrap_policy: Default::default(),
        fringe: None,
        width,
        text_origin: crate::display_row::geometry::DisplayRowTextAreaOrigin::row_local(),
        metrics: DisplayRowFallbackMetrics::from_default_face_extents(8.0, 16.0, 12.0),
        tabs: DisplayTabPolicy::every(4),
        base_face: FaceId::new(1),
        background: Color::BLACK,
    }
}
fn limits() -> RowProgramLimits {
    RowProgramLimits {
        items: 16,
        text_bytes: 4096,
        glyphs: 1024,
    }
}
fn items() -> Vec<DisplayItem> {
    let text = |id, text: &str| {
        DisplayItem::new(
            SourceSpan::synthetic(id, 0, text.chars().count()),
            RenderFaceRef::FaceId(FaceId::new(id as u32)),
            DisplayItemKind::TextRun(DisplayTextRun::independent(text)),
        )
    };
    let mut raised = text(2, "affinity 好 café á שלום سلام");
    raised.layout.raise = Some(0.25);
    let mut spaced = text(1, "a b\tc");
    spaced.layout.space_width = Some(1.7);
    vec![
        raised,
        spaced,
        DisplayItem::new(
            SourceSpan::synthetic(1, 40, 41),
            RenderFaceRef::FaceId(FaceId::new(1)),
            DisplayItemKind::RowBreak(DisplayRowBreak {
                line_height: DisplayLineHeightPolicy::Default,
                line_spacing: DisplayLineSpacingPolicy::Inherit,
            }),
        ),
    ]
}
fn faces() -> Vec<DisplayRowFace> {
    let base = ResolvedFace::default();
    let mut tall = base.clone();
    tall.font_size = 26.0;
    vec![
        DisplayRowFace::from_resolved(FaceId::new(1), &base),
        DisplayRowFace::from_resolved(FaceId::new(2), &tall),
    ]
}

fn narrow_newline_face() -> ResolvedFace {
    let mut face = ResolvedFace::default();
    face.set_measured_char_width_px(19.0);
    face.font_ascent = 14.0;
    face.font_line_height = 18.0;
    face
}

#[test]
fn row_capture_preserves_a_measured_face_width_below_the_frame_grid() {
    use crate::display_row::face_state::DisplayRowFaceRealizer;

    let mut native_fonts = None;
    let captured = DisplayRowFaceRealizer::new(FrameFonts::of_optional(&mut native_fonts))
        .realize_face(FaceId::new(1), &narrow_newline_face(), 20.0, 14.0, 18.0);
    // Capture retains the measured fact. Interpreting it as GUI pixels or
    // terminal cells belongs to replay, after the measurement mode is known.
    assert_eq!(captured.metrics.char_width_px(1.0), 19.0);
    assert_eq!(captured.metrics.line_height_px(), 18.0);
}

fn assert_captured_newline_matches_canonical_width(
    mode: DisplayRowMeasurementMode,
    expected_width: f32,
) {
    use crate::display_row::face_state::{DisplayRowFaceRealizer, DisplayRowMeasurementPolicy};
    use crate::font::metrics::FontMetrics;

    let id = FaceId::new(1);
    let resolved = narrow_newline_face();
    let fallback = DisplayRowFallbackMetrics::from_default_face_extents(20.0, 18.0, 14.0);
    let metrics = FontMetrics {
        ascent: 14.0,
        descent: 4.0,
        line_height: 18.0,
        char_width: 19.0,
        space_width: 19.0,
    };
    let mut native_fonts = None;
    let canonical = DisplayRowMeasurementPolicy::for_mode(mode).measured_face(
        id,
        &resolved,
        Some(metrics),
        20.0,
        fallback,
        FrameFonts::of_optional(&mut native_fonts),
    );
    assert_eq!(canonical.metrics().char_width(), expected_width);
    // The direct face isolates the replay getter from realization; the
    // realized face also exercises the actual worker capture boundary.
    let realized = DisplayRowFaceRealizer::new(FrameFonts::of_optional(&mut native_fonts))
        .realize_face(id, &resolved, 20.0, 14.0, 18.0);
    for face in [DisplayRowFace::from_resolved(id, &resolved), realized] {
        let faces = vec![face];
        let mut geometry = geometry(200.0);
        geometry.metrics = fallback;
        let mut measurer = DisplayRowGlyphMeasurer::with_mode(
            &faces,
            None,
            20.0,
            GlyphAdvanceQuantization::PreserveLogicalPixels,
            mode,
            crate::types::OverlineMargin::GNU_DEFAULT,
        );
        // No glyph shaping or native service is needed for an empty line.
        // GNU still appends a face-font space to size its newline cursor.
        let row = RowProgram::capture(
            geometry,
            [DisplayItem::new(
                SourceSpan::synthetic(1, 0, 1),
                RenderFaceRef::FaceId(id),
                DisplayItemKind::RowBreak(DisplayRowBreak {
                    line_height: DisplayLineHeightPolicy::Default,
                    line_spacing: DisplayLineSpacingPolicy::Inherit,
                }),
            )],
            faces.clone(),
            &mut measurer,
            limits(),
        )
        .unwrap()
        .compute(|| false)
        .unwrap();
        assert_eq!(row.end_kind, ComputedRowEnd::Newline);
        assert_eq!(row.terminator_width, canonical.metrics().char_width());
        assert_eq!(row.terminator_height, 18.0);
    }
}

#[test]
fn captured_newline_preserves_concrete_face_width_below_the_frame_grid() {
    assert_captured_newline_matches_canonical_width(DisplayRowMeasurementMode::ConcreteFont, 19.0);
}

#[test]
fn captured_newline_keeps_the_logical_cell_grid_for_a_narrower_face() {
    assert_captured_newline_matches_canonical_width(DisplayRowMeasurementMode::LogicalCells, 20.0);
}

fn ascii_wrapped_program(text: &str) -> RowProgram {
    let face = FaceId::new(1);
    let faces = vec![DisplayRowFace::from_resolved(
        face,
        &ResolvedFace::default(),
    )];
    let mut measurer = DisplayRowGlyphMeasurer::new(&faces, None, 8.0);
    let mut geometry = geometry(32.0);
    geometry.character_wrap = true;
    RowProgram::capture(
        geometry,
        [
            DisplayItem::new(
                SourceSpan::synthetic(1, 0, text.len()),
                RenderFaceRef::FaceId(face),
                DisplayItemKind::TextRun(DisplayTextRun::independent(text)),
            ),
            DisplayItem::new(
                SourceSpan::synthetic(1, text.len(), text.len() + 1),
                RenderFaceRef::FaceId(face),
                DisplayItemKind::RowBreak(DisplayRowBreak {
                    line_height: DisplayLineHeightPolicy::Default,
                    line_spacing: DisplayLineSpacingPolicy::Inherit,
                }),
            ),
        ],
        faces.clone(),
        &mut measurer,
        limits(),
    )
    .unwrap()
}

fn measured_fragment(text: &str, start: usize, complete: bool) -> RowProgram {
    let mut program = ascii_wrapped_program(text);
    for (operation, _) in &mut program.operations {
        let offset = if matches!(operation, Operation::Break { .. }) {
            text.len()
        } else {
            0
        };
        let span = match operation {
            Operation::Text(input) => &mut input.span,
            Operation::Break { span, .. } => span,
            _ => unreachable!(),
        };
        let length = if offset == 0 { text.len() } else { 1 };
        *span = SourceSpan::synthetic(1, start + offset, start + offset + length);
    }
    if !complete {
        program.operations.pop();
    }
    program
}

#[test]
fn fragment_assembly_preserves_visual_rows_and_drops_unfinished_tail() {
    let mut prefix = measured_fragment("abcdef", 0, false);
    let partial = prefix.clone().compute_visual_rows(16, || false).unwrap();
    assert!(
        partial
            .iter()
            .all(|row| row.end_kind == ComputedRowEnd::Continuation)
    );
    assert!(partial.iter().map(|row| row.slots.len()).sum::<usize>() < 6);
    prefix
        .append_measured_fragment(
            measured_fragment("ghijkl", 6, true),
            RowProgramLimits {
                items: 64,
                text_bytes: 16384,
                glyphs: 4096,
            },
        )
        .unwrap();
    let joined = prefix.compute_visual_rows(16, || false).unwrap();
    let whole = ascii_wrapped_program("abcdefghijkl")
        .compute_visual_rows(16, || false)
        .unwrap();
    assert_eq!(joined.len(), whole.len());
    for (joined, whole) in joined.iter().zip(&whole) {
        assert_eq!(joined.source, whole.source);
        assert_eq!(joined.end_kind, whole.end_kind);
        assert_eq!(joined.slots.len(), whole.slots.len());
        // `==`, not the Debug text: each row carries its own appearance
        // id (`RowAppearance`), an identity that row equality ignores.
        assert_eq!(joined.row, whole.row);
    }
}

#[test]
fn fragment_assembly_rejects_gaps_geometry_changes_and_budget_overflow() {
    let maximum = RowProgramLimits {
        items: 64,
        text_bytes: 16384,
        glyphs: 4096,
    };
    let prefix = measured_fragment("abcd", 0, false);
    assert!(matches!(
        prefix
            .clone()
            .append_measured_fragment(measured_fragment("efgh", 5, true), maximum),
        Err(RowProgramError::Unsupported)
    ));
    let mut next = measured_fragment("efgh", 4, true);
    next.geometry.width += 1.0;
    assert!(matches!(
        prefix.clone().append_measured_fragment(next, maximum),
        Err(RowProgramError::Unsupported)
    ));
    assert!(matches!(
        prefix
            .clone()
            .append_measured_fragment(measured_fragment("efgh", 4, true), limits()),
        Err(RowProgramError::Budget)
    ));
    let mut next = measured_fragment("efgh", 4, true);
    next.measurements.char_width += 1.0;
    assert!(matches!(
        prefix.clone().append_measured_fragment(next, maximum),
        Err(RowProgramError::Unsupported)
    ));
    let mut next = measured_fragment("efgh", 4, true);
    next.faces[0].font_size += 1.0;
    assert!(matches!(
        prefix.clone().append_measured_fragment(next, maximum),
        Err(RowProgramError::Cancelled)
    ));
    assert!(matches!(
        prefix.compute_visual_rows(16, || true),
        Err(RowProgramError::Cancelled)
    ));
}

#[test]
fn wrapped_program_bounds_visual_rows_and_total_glyphs() {
    let program = ascii_wrapped_program("abcdefghijkl");
    let rows = program.clone().compute_visual_rows(16, || false).unwrap();
    assert!(rows.len() > 1);
    assert!(
        rows[..rows.len() - 1]
            .iter()
            .all(|row| row.end_kind == ComputedRowEnd::Continuation)
    );
    assert_eq!(rows.last().unwrap().end_kind, ComputedRowEnd::Newline);
    assert_eq!(rows.iter().map(|row| row.slots.len()).sum::<usize>(), 12);
    let prefix = program.clone().compute_visual_rows(1, || false).unwrap();
    assert_eq!(prefix.len(), 1);
    assert_eq!(prefix[0].end_kind, ComputedRowEnd::Continuation);
    assert!(matches!(
        program.clone().compute(|| false),
        Err(RowProgramError::Overflow)
    ));
    assert!(matches!(
        program.clone().compute_visual_rows(0, || false),
        Err(RowProgramError::Budget)
    ));
    let mut small = program;
    small.limits.glyphs = 5;
    assert!(matches!(
        small.compute_visual_rows(16, || false),
        Err(RowProgramError::Budget)
    ));
}

#[test]
fn wrapped_program_supports_tab_after_continuation_and_rejects_cancellation() {
    let rows = ascii_wrapped_program("abcdefghijkl\tz")
        .compute_visual_rows(16, || false)
        .unwrap();
    assert_eq!(rows.last().unwrap().end_kind, ComputedRowEnd::Newline);
    let calls = std::cell::Cell::new(0);
    assert!(matches!(
        ascii_wrapped_program("abcdefghijkl").compute_visual_rows(16, || {
            calls.set(calls.get() + 1);
            calls.get() > 1
        }),
        Err(RowProgramError::Cancelled)
    ));
}

/// Worker reconstruction must preserve the captured fonts' exact row geometry.
#[test]
fn complete_row_program_uses_exact_captured_fonts_on_worker() {
    fn require_send<T: Send + 'static>() {}
    require_send::<RowProgram>();
    require_send::<ComputedRow>();
    let faces = faces();
    let mut fonts = crate::font::metrics::test_catalog::metrics_service();
    let mut measurer = DisplayRowGlyphMeasurer::with_mode(
        &faces,
        Some(&mut fonts),
        8.0,
        GlyphAdvanceQuantization::PreserveLogicalPixels,
        DisplayRowMeasurementMode::ConcreteFont,
        crate::types::OverlineMargin::GNU_DEFAULT,
    );
    let geometry = geometry(2000.0);
    let inputs = items();
    let job = RowProgram::capture(
        geometry.clone(),
        inputs.clone(),
        faces.clone(),
        &mut measurer,
        limits(),
    )
    .unwrap();
    // Independent synchronous writer call: no capture or replay adapter.
    let layout = geometry.layout();
    let mut expected = new_display_row(&layout);
    let mut position = DisplayRowPosition::new(0.0, 0);
    let mut slots = Vec::new();
    for input in inputs {
        // Match the buffer source's active-face installation before
        // handing the item to the independent synchronous glyph writer.
        let face = faces
            .iter()
            .find(|face| face.face_id == render_face_ref_id(input.face, geometry.base_face))
            .unwrap();
        let minimum = measurer.face_vertical_metrics_px(face.face_id).unwrap_or(
            DisplayRowVerticalMetrics::new(face.metrics.line_height_px(), face.metrics.ascent_px()),
        );
        let mut item_layout = layout.clone();
        item_layout.height_px = expected.height_px.max(minimum.height_px());
        item_layout.ascent_px = expected.ascent_px.max(minimum.ascent_px());
        let newline = match input.kind {
            DisplayItemKind::RowBreak(value) => Some(value),
            _ => None,
        };
        let progress = DisplayRowProgressWriter::with_glyph_measurer(
            &item_layout,
            &mut expected,
            &mut measurer,
            position,
            geometry.width,
        )
        .push_item(input);
        assert_ne!(progress.status(), DisplayRowAppendStatus::Clipped);
        position = progress.end();
        slots.extend(progress.slots().iter().cloned());
        if let Some(newline) = newline {
            // Supply this independent measurer's primary newline extents,
            // just as the buffer reader and captured worker do. Without
            // them, the finalizer keeps seeded rather than actual maxima.
            let _ = DisplayRowLineEndFinalizer::new(
                newline,
                FaceId::new(1),
                geometry.width - position.x_px(),
                geometry.metrics,
                geometry.background,
                DisplayRowMeasurementMode::ConcreteFont,
                Default::default(),
                Default::default(),
            )
            .with_newline_font_metrics(minimum)
            .finalize(&mut expected, &faces);
        }
    }
    crate::glyph_row_writer::normalize_external_row(&mut expected);
    // Dropping the real font service before spawning prevents accidental
    // dependence on a live catalog or a fresh default-font worker.
    drop(measurer);
    drop(fonts);
    let actual = std::thread::spawn(move || job.compute(|| false))
        .join()
        .unwrap()
        .unwrap();
    assert_eq!(actual.row, expected);
    assert_eq!(actual.slots, slots);
}

#[test]
fn incomplete_overbudget_cancelled_and_clipped_rows_are_never_admitted() {
    let faces = faces();
    let mut measurer = DisplayRowGlyphMeasurer::new(&faces, None, 8.0);
    assert!(matches!(
        RowProgram::capture(
            geometry(2000.0),
            items().into_iter().take(1),
            faces.clone(),
            &mut measurer,
            limits()
        ),
        Err(RowProgramError::Incomplete)
    ));
    for budget in [
        RowProgramLimits {
            items: 1,
            ..limits()
        },
        RowProgramLimits {
            text_bytes: 1,
            ..limits()
        },
        RowProgramLimits {
            glyphs: 1,
            ..limits()
        },
    ] {
        assert!(matches!(
            RowProgram::capture(
                geometry(2000.0),
                items(),
                faces.clone(),
                &mut measurer,
                budget
            ),
            Err(RowProgramError::Budget)
        ));
    }
    let job = RowProgram::capture(
        geometry(2000.0),
        items(),
        faces.clone(),
        &mut measurer,
        limits(),
    )
    .unwrap();
    assert!(matches!(
        job.compute(|| true),
        Err(RowProgramError::Cancelled)
    ));
    let job = RowProgram::capture(
        geometry(8.0),
        items(),
        faces.clone(),
        &mut measurer,
        limits(),
    )
    .unwrap();
    assert!(matches!(
        job.compute(|| false),
        Err(RowProgramError::Overflow)
    ));
}

#[test]
fn named_line_spacing_never_crosses_worker_boundary() {
    let _eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let faces = faces();
    let mut measurer = DisplayRowGlyphMeasurer::new(&faces, None, 8.0);
    let mut input = items();
    if let DisplayItemKind::RowBreak(value) = &mut input.last_mut().unwrap().kind {
        value.line_spacing = DisplayLineSpacingPolicy::Scale {
            factor: 1.5,
            reference: DisplayLineSpacingReference::Named(neovm_core::emacs_core::Value::symbol(
                "default",
            )),
        };
    }
    assert!(matches!(
        RowProgram::capture(
            geometry(2000.0),
            input,
            faces.clone(),
            &mut measurer,
            limits()
        ),
        Err(RowProgramError::Unsupported)
    ));
}

#[test]
fn fixed_terminal_prepared_per_char_program_replays_exact_captured_advances() {
    struct CaptureOnly {
        glyph_calls: Vec<(char, u8)>,
        run_queries: usize,
    }
    impl DisplayGlyphMeasurer for CaptureOnly {
        fn display_geometry_backend(&self) -> DisplayGeometryBackend {
            DisplayGeometryBackend::TerminalCells
        }
        fn glyph_advance_px(&mut self, ch: char, _: FaceId, columns: u8, _: f32) -> Option<f32> {
            self.glyph_calls.push((ch, columns));
            let unit = match ch {
                'm' => 12.0,
                'i' => 4.0,
                ' ' => 8.0,
                _ => panic!("unexpected capture character"),
            };
            Some(unit * f32::from(columns))
        }
        fn text_run_advances_px(
            &mut self,
            _: &str,
            _: FaceId,
            _: f32,
        ) -> DisplayTextRunMeasurement {
            self.run_queries += 1;
            DisplayTextRunMeasurement::PerChar
        }
        // The capture source and actual Measurements adapter both keep the
        // trait's default None. No production replay hook is added.
    }
    let face = FaceId::new(1);
    let faces = vec![DisplayRowFace::from_resolved(
        face,
        &ResolvedFace::default(),
    )];
    let text = DisplayItem::new(
        SourceSpan::synthetic(1, 0, 2),
        RenderFaceRef::FaceId(face),
        DisplayItemKind::TextRun(DisplayTextRun::independent("mi")),
    );
    let newline = DisplayItem::new(
        SourceSpan::synthetic(1, 2, 3),
        RenderFaceRef::FaceId(face),
        DisplayItemKind::RowBreak(DisplayRowBreak {
            line_height: DisplayLineHeightPolicy::Default,
            line_spacing: DisplayLineSpacingPolicy::Inherit,
        }),
    );
    let mut capture = CaptureOnly {
        glyph_calls: Vec::new(),
        run_queries: 0,
    };
    let program = RowProgram::capture(
        geometry(200.0),
        [text, newline],
        faces,
        &mut capture,
        limits(),
    )
    .unwrap();
    assert_eq!(capture.run_queries, 1);
    assert_eq!(
        capture.glyph_calls,
        [
            ('m', 0),
            ('m', 1),
            ('m', 2),
            ('i', 0),
            ('i', 1),
            ('i', 2),
            (' ', 0),
            (' ', 1),
            (' ', 2),
        ]
    );
    assert!(matches!(
        &program.operations[0].1,
        DisplayTextRunMeasurement::PerChar
    ));
    assert!(
        program
            .measurements
            .fixed_terminal_cell_advances(face, 8.0)
            .is_none()
    );
    assert!(!program.measurements.missing);
    drop(capture);

    // Removing a recorded width must still reject replay, proving default
    // None does not permit substituting a guessed fixed width on the worker.
    let mut missing = program.clone();
    assert!(
        missing
            .measurements
            .advances
            .remove(&('m', face, 1))
            .is_some()
    );
    assert!(matches!(
        missing.compute(|| false),
        Err(RowProgramError::MissingMeasurement)
    ));
    let actual = std::thread::spawn(move || program.compute(|| false))
        .join()
        .unwrap()
        .unwrap();
    assert_eq!(actual.end, DisplayRowPosition::new(16.0, 2));
    assert_eq!(actual.end_kind, ComputedRowEnd::Newline);
    assert_eq!(
        actual
            .slots
            .iter()
            .map(|slot| slot.width_px())
            .collect::<Vec<_>>(),
        [12.0, 4.0]
    );
    let glyphs = &actual.row.glyphs[GlyphArea::Text.index()];
    assert!(matches!(
        glyphs[0].glyph_type,
        neomacs_display_protocol::glyph_matrix::GlyphType::Char { ch: 'm' }
    ));
    assert!(matches!(
        glyphs[1].glyph_type,
        neomacs_display_protocol::glyph_matrix::GlyphType::Char { ch: 'i' }
    ));
    assert_eq!([glyphs[0].pixel_width, glyphs[1].pixel_width], [12.0, 4.0]);
}

#[test]
fn contextual_gui_resume_requires_its_native_font_authority() {
    use crate::font::metrics::test_catalog::TestFontCatalog;
    let catalog = TestFontCatalog::from_files(&[
        neomacs_test_fonts::noto_sans_mono_variable(),
        neomacs_test_fonts::noto_sans_arabic_variable(),
    ])
    .expect("pinned contextual shaping fonts");
    let mut fonts = catalog.metrics_service();
    let faces = vec![DisplayRowFace::from_resolved(
        FaceId::new(1),
        &ResolvedFace::default(),
    )];
    let text = "سلامسلامسلامسلام";
    let chars = text.chars().count();
    let inputs = vec![
        DisplayItem::new(
            SourceSpan::synthetic(1, 0, chars),
            RenderFaceRef::FaceId(FaceId::new(1)),
            DisplayItemKind::TextRun(DisplayTextRun::independent(text)),
        ),
        DisplayItem::new(
            SourceSpan::synthetic(1, chars, chars + 1),
            RenderFaceRef::FaceId(FaceId::new(1)),
            DisplayItemKind::RowBreak(DisplayRowBreak {
                line_height: DisplayLineHeightPolicy::Default,
                line_spacing: DisplayLineSpacingPolicy::Inherit,
            }),
        ),
    ];
    let mut geometry = geometry(32.0);
    geometry.character_wrap = true;
    let mut native = DisplayRowGlyphMeasurer::with_mode(
        &faces,
        Some(&mut fonts),
        8.0,
        GlyphAdvanceQuantization::PreserveLogicalPixels,
        DisplayRowMeasurementMode::ConcreteFont,
        crate::types::OverlineMargin::GNU_DEFAULT,
    );
    let captured = RowProgram::capture(
        geometry.clone(),
        inputs.clone(),
        faces.clone(),
        &mut native,
        limits(),
    )
    .unwrap();
    assert!(matches!(
        captured.compute_visual_rows(16, || false),
        Err(RowProgramError::Unsupported)
    ));
    let mut terminal = DisplayRowGlyphMeasurer::with_mode(
        &faces,
        None,
        8.0,
        GlyphAdvanceQuantization::PreserveLogicalPixels,
        DisplayRowMeasurementMode::LogicalCells,
        crate::types::OverlineMargin::GNU_DEFAULT,
    );
    let captured =
        RowProgram::capture(geometry, inputs, faces.clone(), &mut terminal, limits()).unwrap();
    assert!(captured.compute_visual_rows(16, || false).unwrap().len() > 1);
}

#[test]
fn category_word_wrap_worker_uses_frozen_rules_after_lisp_table_changes() {
    use neovm_core::buffer::{BufferId, CharPos0, EmacsBytePos};
    use neovm_core::window::{WordWrapMode, word_wrap_policy_for_buffer};
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    eval.eval_str("(progn (define-category ?| \"line breakable\") (modify-category-entry ?x ?|))")
        .unwrap();
    let policy = word_wrap_policy_for_buffer(
        eval.buffer_manager().current_buffer().unwrap(),
        WordWrapMode::Category,
    );
    let text = "a xxxxxxxxx";
    let face = FaceId::new(1);
    let faces = vec![DisplayRowFace::from_resolved(
        face,
        &ResolvedFace::default(),
    )];
    let mut measurer = DisplayRowGlyphMeasurer::new(&faces, None, 8.0);
    let mut geometry = geometry(40.0);
    geometry.character_wrap = true;
    geometry.word_wrap = true;
    geometry.word_wrap_policy = policy;
    let pos =
        |n| DisplaySourcePosition::buffer(BufferId(1), CharPos0::new(n), EmacsBytePos::new(n));
    let program = RowProgram::capture(
        geometry,
        [
            DisplayItem::new(
                SourceSpan::new(pos(0), pos(text.len())),
                RenderFaceRef::FaceId(face),
                DisplayItemKind::TextRun(DisplayTextRun::independent(text)),
            ),
            DisplayItem::new(
                SourceSpan::new(pos(text.len()), pos(text.len() + 1)),
                RenderFaceRef::FaceId(face),
                DisplayItemKind::RowBreak(DisplayRowBreak {
                    line_height: DisplayLineHeightPolicy::Default,
                    line_spacing: DisplayLineSpacingPolicy::Inherit,
                }),
            ),
        ],
        faces.clone(),
        &mut measurer,
        limits(),
    )
    .unwrap();
    eval.eval_str("(aset (char-category-set ?x) ?| nil)")
        .unwrap();
    let first_row_chars = std::thread::spawn(move || {
        program.compute_visual_rows(16, || false).unwrap()[0]
            .slots
            .len()
    })
    .join()
    .unwrap();
    assert_eq!(
        first_row_chars, 5,
        "the worker must fill the row using the captured category rules"
    );
}

#[test]
fn word_wrap_after_string_checkpoint_does_not_restart_inserted_text_on_worker() {
    use neomacs_display_protocol::glyph_matrix::GlyphType;
    use neovm_core::buffer::{BufferId, CharPos0, EmacsBytePos};

    let face = FaceId::new(1);
    let faces = vec![DisplayRowFace::from_resolved(
        face,
        &ResolvedFace::default(),
    )];
    let pos =
        |n| DisplaySourcePosition::buffer(BufferId(1), CharPos0::new(n), EmacsBytePos::new(n));
    let text_item = |span, text: &str| {
        DisplayItem::new(
            span,
            RenderFaceRef::FaceId(face),
            DisplayItemKind::TextRun(DisplayTextRun::independent(text)),
        )
    };
    let tail = "x".repeat(300);
    let inputs = [
        text_item(SourceSpan::new(pos(0), pos(3)), "see"),
        // This insertion has been consumed when the first buffer x records
        // the word boundary after its trailing space. It must stay on the
        // preceding row when the long buffer word is rolled back.
        text_item(
            SourceSpan::new(
                DisplaySourcePosition::lisp_string(77, 0, 0),
                DisplaySourcePosition::lisp_string(77, 6, 6),
            ),
            " hint ",
        ),
        text_item(SourceSpan::new(pos(3), pos(303)), &tail),
        DisplayItem::new(
            SourceSpan::new(pos(303), pos(304)),
            RenderFaceRef::FaceId(face),
            DisplayItemKind::RowBreak(DisplayRowBreak {
                line_height: DisplayLineHeightPolicy::Default,
                line_spacing: DisplayLineSpacingPolicy::Inherit,
            }),
        ),
    ];
    let mut geometry = geometry(640.0);
    geometry.character_wrap = true;
    geometry.word_wrap = true;
    let mut measurer = DisplayRowGlyphMeasurer::new(&faces, None, 8.0);
    let program = RowProgram::capture(geometry, inputs, faces.clone(), &mut measurer, limits())
        .expect("capture bounded after-string program");
    // The existing program row limit bounds a faulty replay. Running the
    // owned program on a worker also guards against relying on evaluator TLS.
    let rows = std::thread::spawn(move || program.compute_visual_rows(16, || false))
        .join()
        .expect("worker completed")
        .expect("the short insertion and 300-character tail fit in sixteen rows");
    let displayed: String = rows
        .iter()
        .flat_map(|row| row.row.glyphs[GlyphArea::Text.index()].iter())
        .filter(|glyph| !glyph.padding)
        .filter_map(|glyph| match &glyph.glyph_type {
            GlyphType::Char { ch } => Some(*ch),
            _ => None,
        })
        .collect();
    assert_eq!(
        displayed.matches("hint").count(),
        1,
        "the already-consumed insertion is retained once: {displayed:?}"
    );
    assert_eq!(
        displayed.chars().filter(|ch| *ch == 'x').count(),
        300,
        "the worker reaches the whole buffer tail: {displayed:?}"
    );
    let tail_positions: Vec<_> = rows
        .iter()
        .flat_map(|row| row.slots.iter())
        .filter_map(|slot| match slot.source() {
            DisplaySourcePosition::Buffer { char_pos, .. }
                if (3..303).contains(&char_pos.get()) =>
            {
                Some(char_pos.get())
            }
            _ => None,
        })
        .collect();
    assert_eq!(tail_positions, (3..303).collect::<Vec<_>>());
    assert!(
        rows.iter()
            .any(|row| row.end_kind == ComputedRowEnd::Newline),
        "the row limit must not conceal an unfinished repeated insertion"
    );
}

/// GNU `display_line` restores the iterator to before an element that drew
/// GNU `setup_for_ellipsis` (src/xdisp.c:5653-5672) and
/// `next_element_from_display_vector` (src/xdisp.c:9258) produce one dot per
/// element and resume mid-vector on the continuation row (xdisp.c:4115-4121).
/// When one dot fits in the leftover cell on row 0, row 0 keeps that dot and
/// row 1 continues with the remaining two dots while holding the unconsumed
/// buffer anchor (`preserves_buffer_anchor`). When zero dots fit, all three
/// dots continue on row 1.
#[test]
fn zero_fit_invisible_ellipsis_continues_on_the_next_row() {
    use crate::display_row::source_append::SyntheticTextMarker;
    use neomacs_display_protocol::glyph_matrix::{GlyphArea, GlyphProvenance, GlyphType};

    let face = FaceId::new(1);
    let faces = vec![DisplayRowFace::from_resolved(
        face,
        &ResolvedFace::default(),
    )];
    let ellipsis = SyntheticTextMarker::InvisibleEllipsis;
    let text = |id, start, end, body: &str| {
        DisplayItem::new(
            SourceSpan::synthetic(id, start, end),
            RenderFaceRef::FaceId(face),
            DisplayItemKind::TextRun(DisplayTextRun::independent(body)),
        )
    };
    let chars = |row: &ComputedRow| -> String {
        row.row.glyphs[GlyphArea::Text.index()]
            .iter()
            .filter(|glyph| !glyph.padding)
            // GNU `append_space_for_newline` (src/xdisp.c:24141) stamps a
            // positionless space on the terminated row. It is not ellipsis text.
            .filter(|glyph| glyph.provenance != GlyphProvenance::line_end())
            .filter_map(|glyph| match glyph.glyph_type {
                GlyphType::Char { ch } => Some(ch),
                _ => None,
            })
            .collect()
    };

    // One leftover cell (40px = 5 cells after 4-cell "abcd"): 1 dot fits on
    // row 0, remaining 2 dots continue on row 1.
    let mut split_geometry = geometry(40.0);
    split_geometry.character_wrap = true;
    let mut measurer = DisplayRowGlyphMeasurer::new(&faces, None, 8.0);
    let program = RowProgram::capture(
        split_geometry,
        [
            text(1, 0, 4, "abcd"),
            text(ellipsis.source_id(), 0, 3, ellipsis.text()),
            DisplayItem::new(
                SourceSpan::synthetic(1, 4, 5),
                RenderFaceRef::FaceId(face),
                DisplayItemKind::RowBreak(DisplayRowBreak {
                    line_height: DisplayLineHeightPolicy::Default,
                    line_spacing: DisplayLineSpacingPolicy::Inherit,
                }),
            ),
        ],
        faces.clone(),
        &mut measurer,
        limits(),
    )
    .expect("capture the split ellipsis program");
    let rows = program
        .compute_visual_rows(4, || false)
        .expect("a partially fitting ellipsis splits across visual rows");
    assert_eq!(chars(&rows[0]), "abcd.");
    assert_eq!(rows[0].end_kind, ComputedRowEnd::Continuation);
    assert_eq!(chars(&rows[1]), "..");
    assert_eq!(rows[1].source.start, rows[0].source.end);
    assert!(
        preserves_buffer_anchor(&rows[1].slots[0].source()),
        "the continued ellipsis keeps its display-vector anchor"
    );

    // Zero leftover cells (32px = 4 cells after 4-cell "abcd"): all 3 dots
    // continue on row 1.
    let mut zero_geometry = geometry(32.0);
    zero_geometry.character_wrap = true;
    let mut measurer = DisplayRowGlyphMeasurer::new(&faces, None, 8.0);
    let program = RowProgram::capture(
        zero_geometry,
        [
            text(1, 0, 4, "abcd"),
            text(ellipsis.source_id(), 0, 3, ellipsis.text()),
            DisplayItem::new(
                SourceSpan::synthetic(1, 4, 5),
                RenderFaceRef::FaceId(face),
                DisplayItemKind::RowBreak(DisplayRowBreak {
                    line_height: DisplayLineHeightPolicy::Default,
                    line_spacing: DisplayLineSpacingPolicy::Inherit,
                }),
            ),
        ],
        faces.clone(),
        &mut measurer,
        limits(),
    )
    .expect("capture the zero-fit ellipsis program");
    let rows = program
        .compute_visual_rows(4, || false)
        .expect("a zero-fit ellipsis moves to the next row");
    assert_eq!(chars(&rows[0]), "abcd");
    assert_eq!(rows[0].end_kind, ComputedRowEnd::Continuation);
    assert_eq!(chars(&rows[1]), "...");
    assert_eq!(rows[1].source.start, rows[0].source.end);
    assert!(
        preserves_buffer_anchor(&rows[1].slots[0].source()),
        "the continued ellipsis keeps its display-vector anchor"
    );
}

#[test]
fn clipped_overlay_string_splits_mid_string_preserving_buffer_anchor() {
    use neomacs_display_protocol::glyph_matrix::{GlyphArea, GlyphProvenance, GlyphType};

    let face = FaceId::new(1);
    let faces = vec![DisplayRowFace::from_resolved(
        face,
        &ResolvedFace::default(),
    )];
    let buffer_id = neovm_core::buffer::BufferId(1);
    let buf_pos = |pos: usize| {
        DisplaySourcePosition::buffer(
            buffer_id,
            neovm_core::buffer::CharPos0::new(pos),
            neovm_core::buffer::EmacsBytePos::new(pos),
        )
    };
    let str_pos = |pos: usize| DisplaySourcePosition::lisp_string(9, pos, pos);
    let mut geometry = geometry(64.0);
    geometry.character_wrap = true;
    let mut measurer = DisplayRowGlyphMeasurer::new(&faces, None, 8.0);
    let program = RowProgram::capture(
        geometry,
        [
            DisplayItem::new(
                SourceSpan::new(buf_pos(0), buf_pos(4)),
                RenderFaceRef::FaceId(face),
                DisplayItemKind::TextRun(DisplayTextRun::independent("abcd")),
            ),
            DisplayItem::new(
                SourceSpan::new(str_pos(0), str_pos(10)),
                RenderFaceRef::FaceId(face),
                DisplayItemKind::TextRun(DisplayTextRun::independent("edge-after")),
            ),
            DisplayItem::new(
                SourceSpan::new(buf_pos(4), buf_pos(5)),
                RenderFaceRef::FaceId(face),
                DisplayItemKind::RowBreak(DisplayRowBreak {
                    line_height: DisplayLineHeightPolicy::Default,
                    line_spacing: DisplayLineSpacingPolicy::Inherit,
                }),
            ),
        ],
        faces.clone(),
        &mut measurer,
        limits(),
    )
    .expect("capture overlay string wrap program")
    .with_overlay_string_kinds(vec![(1, crate::display_origin::OverlayStringKind::After)]);
    let rows = program
        .compute_visual_rows(4, || false)
        .expect("clipped overlay string splits across visual rows");
    let chars = |row: &ComputedRow| -> String {
        row.row.glyphs[GlyphArea::Text.index()]
            .iter()
            .filter(|glyph| !glyph.padding)
            .filter(|glyph| glyph.provenance != GlyphProvenance::line_end())
            .filter_map(|glyph| match glyph.glyph_type {
                GlyphType::Char { ch } => Some(ch),
                _ => None,
            })
            .collect()
    };
    assert_eq!(chars(&rows[0]), "abcdedge");
    assert_eq!(
        rows[0].end_kind,
        ComputedRowEnd::OverlayContinuation(crate::display_origin::OverlayStringKind::After)
    );
    assert_eq!(chars(&rows[1]), "-after");
    assert_eq!(rows[0].source.end, buf_pos(4));
    assert_eq!(rows[1].source.start, buf_pos(4));
}

#[test]
fn clipped_invisible_ellipsis_under_word_wrap_rewinds_to_word_boundary() {
    use crate::display_row::source_append::SyntheticTextMarker;
    use neomacs_display_protocol::glyph_matrix::{GlyphArea, GlyphProvenance, GlyphType};

    let face = FaceId::new(1);
    let faces = vec![DisplayRowFace::from_resolved(
        face,
        &ResolvedFace::default(),
    )];
    let buffer_id = neovm_core::buffer::BufferId(1);
    let buf_pos = |pos: usize| {
        DisplaySourcePosition::buffer(
            buffer_id,
            neovm_core::buffer::CharPos0::new(pos),
            neovm_core::buffer::EmacsBytePos::new(pos),
        )
    };
    let ellipsis = SyntheticTextMarker::InvisibleEllipsis;
    let chars = |row: &ComputedRow| -> String {
        row.row.glyphs[GlyphArea::Text.index()]
            .iter()
            .filter(|glyph| !glyph.padding)
            .filter(|glyph| glyph.provenance != GlyphProvenance::line_end())
            .filter_map(|glyph| match glyph.glyph_type {
                GlyphType::Char { ch } => Some(ch),
                _ => None,
            })
            .collect()
    };

    // Case 1: word before hidden span (`aa bbbbbb<hidden>T\n`) in 10-cell (80px) width.
    let mut ww_geometry = geometry(80.0);
    ww_geometry.character_wrap = true;
    ww_geometry.word_wrap = true;
    let mut measurer = DisplayRowGlyphMeasurer::new(&faces, None, 8.0);
    let program = RowProgram::capture(
        ww_geometry.clone(),
        [
            DisplayItem::new(
                SourceSpan::new(buf_pos(0), buf_pos(9)),
                RenderFaceRef::FaceId(face),
                DisplayItemKind::TextRun(DisplayTextRun::independent("aa bbbbbb")),
            ),
            DisplayItem::new(
                SourceSpan::new(buf_pos(9), buf_pos(15)),
                RenderFaceRef::FaceId(face),
                DisplayItemKind::TextRun(DisplayTextRun::independent("")),
            ),
            DisplayItem::new(
                SourceSpan::synthetic(ellipsis.source_id(), 0, 3),
                RenderFaceRef::FaceId(face),
                DisplayItemKind::TextRun(DisplayTextRun::independent(ellipsis.text())),
            ),
            DisplayItem::new(
                SourceSpan::new(buf_pos(15), buf_pos(16)),
                RenderFaceRef::FaceId(face),
                DisplayItemKind::TextRun(DisplayTextRun::independent("T")),
            ),
            DisplayItem::new(
                SourceSpan::new(buf_pos(16), buf_pos(17)),
                RenderFaceRef::FaceId(face),
                DisplayItemKind::RowBreak(DisplayRowBreak {
                    line_height: DisplayLineHeightPolicy::Default,
                    line_spacing: DisplayLineSpacingPolicy::Inherit,
                }),
            ),
        ],
        faces.clone(),
        &mut measurer,
        limits(),
    )
    .expect("capture word-wrap ellipsis program");
    let rows = program
        .compute_visual_rows(4, || false)
        .expect("word-wrap ellipsis rewinds to preceding word boundary");
    assert_eq!(chars(&rows[0]), "aa ");
    assert_eq!(rows[0].source.end, buf_pos(3));
    assert_eq!(chars(&rows[1]), "bbbbbb...T");
    assert_eq!(rows[1].source.start, buf_pos(3));

    // Case 2: space immediately before hidden span (`aaaaaaaa <hidden>TAIL\n`) in 10-cell (80px) width.
    let mut measurer = DisplayRowGlyphMeasurer::new(&faces, None, 8.0);
    let program = RowProgram::capture(
        ww_geometry,
        [
            DisplayItem::new(
                SourceSpan::new(buf_pos(0), buf_pos(9)),
                RenderFaceRef::FaceId(face),
                DisplayItemKind::TextRun(DisplayTextRun::independent("aaaaaaaa ")),
            ),
            DisplayItem::new(
                SourceSpan::new(buf_pos(9), buf_pos(15)),
                RenderFaceRef::FaceId(face),
                DisplayItemKind::TextRun(DisplayTextRun::independent("")),
            ),
            DisplayItem::new(
                SourceSpan::synthetic(ellipsis.source_id(), 0, 3),
                RenderFaceRef::FaceId(face),
                DisplayItemKind::TextRun(DisplayTextRun::independent(ellipsis.text())),
            ),
            DisplayItem::new(
                SourceSpan::new(buf_pos(15), buf_pos(19)),
                RenderFaceRef::FaceId(face),
                DisplayItemKind::TextRun(DisplayTextRun::independent("TAIL")),
            ),
            DisplayItem::new(
                SourceSpan::new(buf_pos(19), buf_pos(20)),
                RenderFaceRef::FaceId(face),
                DisplayItemKind::RowBreak(DisplayRowBreak {
                    line_height: DisplayLineHeightPolicy::Default,
                    line_spacing: DisplayLineSpacingPolicy::Inherit,
                }),
            ),
        ],
        faces.clone(),
        &mut measurer,
        limits(),
    )
    .expect("capture space-before-ellipsis program");
    let rows = program
        .compute_visual_rows(4, || false)
        .expect("space before ellipsis moves whole ellipsis to row 1");
    assert_eq!(chars(&rows[0]), "aaaaaaaa ");
    assert_eq!(rows[0].source.end, buf_pos(15));
    assert_eq!(chars(&rows[1]), "...TAIL");
    assert_eq!(rows[1].source.start, buf_pos(15));
}

#[test]
fn row_program_invisible_ellipsis_stamps_last_invisible_charpos_across_split_wrap() {
    use crate::display_row::source_append::SyntheticTextMarker;
    use neomacs_display_protocol::glyph_matrix::{GlyphArea, GlyphProvenance, GlyphType};

    let face = FaceId::new(1);
    let faces = vec![DisplayRowFace::from_resolved(
        face,
        &ResolvedFace::default(),
    )];
    let buf_id = neovm_core::buffer::BufferId(1);
    let buf_pos = |pos: usize| {
        DisplaySourcePosition::buffer(
            buf_id,
            neovm_core::buffer::CharPos0::new(pos),
            neovm_core::buffer::EmacsBytePos::new(pos),
        )
    };
    let ellipsis = SyntheticTextMarker::InvisibleEllipsis;
    let last_invisible = neovm_core::buffer::CharPos0::new(14);
    let mut wrap_geometry = geometry(80.0);
    wrap_geometry.character_wrap = true;
    let mut measurer = DisplayRowGlyphMeasurer::new(&faces, None, 8.0);
    // 8 'a' (cols 0..7) + hidden [8, 15) with ellipsis (2 dots row 0, 1 dot row 1) + "T\n".
    let program = RowProgram::capture(
        wrap_geometry,
        [
            DisplayItem::new(
                SourceSpan::new(buf_pos(0), buf_pos(8)),
                RenderFaceRef::FaceId(face),
                DisplayItemKind::TextRun(DisplayTextRun::independent("aaaaaaaa")),
            ),
            DisplayItem::new(
                SourceSpan::new(buf_pos(8), buf_pos(15)),
                RenderFaceRef::FaceId(face),
                DisplayItemKind::TextRun(DisplayTextRun::independent("")),
            ),
            DisplayItem::new(
                SourceSpan::synthetic_at_buffer_charpos(ellipsis.source_id(), 0, 3, last_invisible),
                RenderFaceRef::FaceId(face),
                DisplayItemKind::TextRun(DisplayTextRun::independent(ellipsis.text())),
            ),
            DisplayItem::new(
                SourceSpan::new(buf_pos(15), buf_pos(16)),
                RenderFaceRef::FaceId(face),
                DisplayItemKind::TextRun(DisplayTextRun::independent("T")),
            ),
            DisplayItem::new(
                SourceSpan::new(buf_pos(16), buf_pos(17)),
                RenderFaceRef::FaceId(face),
                DisplayItemKind::RowBreak(DisplayRowBreak {
                    line_height: DisplayLineHeightPolicy::Default,
                    line_spacing: DisplayLineSpacingPolicy::Inherit,
                }),
            ),
        ],
        faces.clone(),
        &mut measurer,
        limits(),
    )
    .expect("capture split-ellipsis program");
    let rows = program
        .compute_visual_rows(4, || false)
        .expect("compute split-ellipsis rows");
    assert_eq!(rows.len(), 2);
    let dot_provenances = |row: &ComputedRow| -> Vec<GlyphProvenance> {
        row.row.glyphs[GlyphArea::Text.index()]
            .iter()
            .filter(|g| matches!(g.glyph_type, GlyphType::Char { ch: '.' }))
            .map(|g| g.provenance)
            .collect()
    };
    assert_eq!(
        dot_provenances(&rows[0]),
        vec![GlyphProvenance::buffer(14), GlyphProvenance::buffer(14)],
        "row 0 dots must share last_invisible charpos without advancing"
    );
    assert_eq!(
        dot_provenances(&rows[1]),
        vec![GlyphProvenance::buffer(14)],
        "continuation row dot must keep the same last_invisible charpos"
    );
}
