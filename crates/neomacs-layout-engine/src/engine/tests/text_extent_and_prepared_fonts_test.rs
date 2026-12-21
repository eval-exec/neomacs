//! Regression tests for GH #1182:
//! - Persistent `ParkedGuiFrameFonts` reuse and invalidation across frame/query
//!   entry points.
//! - Direct printable-ASCII `TextExtentGeometry` measurement parity against
//!   canonical `TextExtent` layout, plus fail-closed fallback on display hazards.

use super::*;
use neovm_core::buffer::{BufferId, LispCharPos1};
use neovm_core::window::{FrameId, WindowDisplaySnapshot, WindowId, WindowLayoutQueryScope};

fn gui_text_frame(text: &str) -> (Context, FrameId, BufferId, WindowId, LayoutEngine) {
    let (mut eval, frame_id, buf_id, window_id) = super::incr_editing_frame(text, 800, 320);
    // Ensure GUI window-system is active so `ParkedGuiFrameFonts` and
    // `direct_text_extent` engage.
    if let Some(frame) = eval.frame_manager_mut().get_mut(frame_id) {
        frame.set_window_system(Some(Value::symbol("neo")));
    }
    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    // Seed the frame with one initial redisplay so `ParkedGuiFrameFonts` is warm.
    let attempt = engine.redisplay_frame_attempt(&mut eval, frame_id);
    assert!(
        matches!(attempt, FrameLayoutAttempt::Prepared(_)),
        "initial GUI redisplay must succeed"
    );
    (eval, frame_id, buf_id, window_id, engine)
}

fn assert_row_geometry_eq(
    label: &str,
    direct: &WindowDisplaySnapshot,
    canonical: &WindowDisplaySnapshot,
) {
    assert_eq!(
        direct.rows.len(),
        canonical.rows.len(),
        "{label}: row count mismatch\ndirect={:#?}\ncanonical={:#?}",
        direct.rows,
        canonical.rows
    );
    for (idx, (d, c)) in direct.rows.iter().zip(canonical.rows.iter()).enumerate() {
        assert_eq!(d.row, c.row, "{label} row[{idx}].row");
        assert_eq!(d.y, c.y, "{label} row[{idx}].y");
        assert_eq!(d.height, c.height, "{label} row[{idx}].height");
        assert_eq!(
            d.extra_line_spacing, c.extra_line_spacing,
            "{label} row[{idx}].extra_line_spacing"
        );
        assert_eq!(d.start_x, c.start_x, "{label} row[{idx}].start_x");
        assert_eq!(d.start_col, c.start_col, "{label} row[{idx}].start_col");
        assert_eq!(d.end_x, c.end_x, "{label} row[{idx}].end_x");
        assert_eq!(d.end_col, c.end_col, "{label} row[{idx}].end_col");
        assert_eq!(
            d.start_buffer_pos, c.start_buffer_pos,
            "{label} row[{idx}].start_buffer_pos"
        );
        assert_eq!(
            d.end_buffer_pos, c.end_buffer_pos,
            "{label} row[{idx}].end_buffer_pos"
        );
        assert_eq!(d.end_source, c.end_source, "{label} row[{idx}].end_source");
    }
}

#[test]
fn prepared_gui_fonts_cache_hits_and_invalidates_1182() {
    let (mut eval, frame_id, buf_id, window_id, mut engine) = gui_text_frame("hello world\n");
    assert_eq!(engine.prepared_gui_fonts_misses, 1);
    assert_eq!(engine.prepared_gui_fonts_hits, 0);

    // Steady-state canonical TextExtent queries must reuse the parked GUI
    // resolver without rebuilding `FaceResolver` or re-realizing basic faces.
    let scope = WindowLayoutQueryScope::TextExtent {
        buffer: buf_id,
        start: LispCharPos1::ONE,
        end: LispCharPos1::new(13),
        width: None,
        height: None,
    };
    let _ = engine
        .query_window_layout(&mut eval, frame_id, window_id, scope)
        .expect("first steady-state query");
    assert_eq!(engine.prepared_gui_fonts_misses, 1);
    assert_eq!(engine.prepared_gui_fonts_hits, 1);

    let _ = engine
        .query_window_layout(&mut eval, frame_id, window_id, scope)
        .expect("second steady-state query");
    assert_eq!(engine.prepared_gui_fonts_misses, 1);
    assert_eq!(engine.prepared_gui_fonts_hits, 2);

    // 1. Face epoch bump (e.g. `set-face-attribute` / `clear-face-cache`) must
    // invalidate and re-park cleanly.
    eval.eval_str("(clear-face-cache)")
        .expect("clear-face-cache");
    let _ = engine
        .query_window_layout(&mut eval, frame_id, window_id, scope)
        .expect("post face-epoch bump query");
    assert_eq!(engine.prepared_gui_fonts_misses, 2);
    assert_eq!(engine.prepared_gui_fonts_hits, 2);
    let _ = engine
        .query_window_layout(&mut eval, frame_id, window_id, scope)
        .expect("re-parked hit after face-epoch bump");
    assert_eq!(engine.prepared_gui_fonts_misses, 2);
    assert_eq!(engine.prepared_gui_fonts_hits, 3);

    // 2. `face-font-rescale-alist` mutation must invalidate.
    eval.eval_str("(setq face-font-rescale-alist '((\"Probe\" . 1.25)))")
        .expect("set rescale alist");
    let _ = engine
        .query_window_layout(&mut eval, frame_id, window_id, scope)
        .expect("post rescale change query");
    assert_eq!(engine.prepared_gui_fonts_misses, 3);
    let _ = engine
        .query_window_layout(&mut eval, frame_id, window_id, scope)
        .expect("re-parked hit after rescale change");
    assert_eq!(engine.prepared_gui_fonts_misses, 3);
    assert_eq!(engine.prepared_gui_fonts_hits, 4);

    // 3. `font-encoding-charset-alist` mutation must invalidate.
    eval.eval_str("(setq font-encoding-charset-alist '((ascii . iso-8859-1)))")
        .expect("set font-encoding-charset-alist");
    let _ = engine
        .query_window_layout(&mut eval, frame_id, window_id, scope)
        .expect("post font-encoding-charset-alist query");
    assert_eq!(engine.prepared_gui_fonts_misses, 4);
    let _ = engine
        .query_window_layout(&mut eval, frame_id, window_id, scope)
        .expect("re-parked hit after font-encoding-charset-alist");
    assert_eq!(engine.prepared_gui_fonts_misses, 4);
    assert_eq!(engine.prepared_gui_fonts_hits, 5);

    // 4. `set_font_sizing` must invalidate via `prepared_gui_fonts_epoch`.
    engine.set_font_sizing(crate::font::sizing::FontSizing::for_layout_dpi(144.0));
    let _ = engine
        .query_window_layout(&mut eval, frame_id, window_id, scope)
        .expect("post font-sizing change query");
    assert_eq!(engine.prepared_gui_fonts_misses, 5);
    let _ = engine
        .query_window_layout(&mut eval, frame_id, window_id, scope)
        .expect("re-parked hit after font-sizing change");
    assert_eq!(engine.prepared_gui_fonts_misses, 5);
    assert_eq!(engine.prepared_gui_fonts_hits, 6);
}

#[test]
fn direct_text_extent_matches_canonical_bit_for_bit_1182() {
    let text = "plain line\nsecond line with bold and italic\ntall line\n";
    let (mut eval, frame_id, buf_id, window_id, mut engine) = gui_text_frame(text);

    let check_case = |label: &str,
                      eval: &mut Context,
                      engine: &mut LayoutEngine,
                      start: i64,
                      end: i64,
                      width: Option<usize>,
                      height: Option<std::num::NonZeroUsize>| {
        let hits_before = engine.direct_text_extent_hits;
        let direct = engine
            .query_window_layout(
                eval,
                frame_id,
                window_id,
                WindowLayoutQueryScope::TextExtentGeometry {
                    buffer: buf_id,
                    start: LispCharPos1::new(start),
                    end: LispCharPos1::new(end),
                    width,
                    height,
                },
            )
            .expect("direct TextExtentGeometry query");
        assert_eq!(
            engine.direct_text_extent_hits,
            hits_before + 1,
            "{label}: expected direct_text_extent fast path to hit"
        );
        let canonical = engine
            .query_window_layout(
                eval,
                frame_id,
                window_id,
                WindowLayoutQueryScope::TextExtent {
                    buffer: buf_id,
                    start: LispCharPos1::new(start),
                    end: LispCharPos1::new(end),
                    width,
                    height,
                },
            )
            .expect("canonical TextExtent query");
        assert_eq!(direct.end(), canonical.end(), "{label}: query.end mismatch");
        let direct_snapshot = direct.geometry().expect("direct snapshot");
        assert_eq!(
            direct_snapshot.content_kind,
            neovm_core::window::SnapshotContentKind::GUI_ROW_GEOMETRY_ONLY,
            "{label}: direct TextExtentGeometry must stamp GUI_ROW_GEOMETRY_ONLY"
        );
        assert_row_geometry_eq(
            label,
            direct_snapshot,
            canonical.geometry().expect("canonical snapshot"),
        );
    };

    // 1. Unstyled single-line (no trailing newline), multi-line, trailing newline,
    // and y_limit clipping.
    check_case("single-line", &mut eval, &mut engine, 1, 11, None, None);
    check_case(
        "trailing-newline",
        &mut eval,
        &mut engine,
        1,
        12,
        None,
        None,
    );
    check_case(
        "multi-line-full",
        &mut eval,
        &mut engine,
        1,
        (text.len() + 1) as i64,
        None,
        None,
    );
    check_case(
        "multi-line-y-limit-1px",
        &mut eval,
        &mut engine,
        1,
        (text.len() + 1) as i64,
        None,
        std::num::NonZeroUsize::new(1),
    );
    check_case(
        "multi-line-y-limit-25px",
        &mut eval,
        &mut engine,
        1,
        (text.len() + 1) as i64,
        None,
        std::num::NonZeroUsize::new(25),
    );

    // 2. Faced runs: bold, italic, mixed inline plist with larger `:height 1.5`.
    {
        let buf = eval.buffer_manager_mut().get_mut(buf_id).expect("buffer");
        let face_key = Value::symbol("face");
        // "bold" on line 2
        buf.put_text_property(28, 32, face_key, Value::symbol("bold"));
        // "italic" on line 2
        buf.put_text_property(37, 43, face_key, Value::symbol("italic"));
        // "tall" on line 3 with `:height 1.5`
        buf.put_text_property(
            44,
            48,
            face_key,
            Value::list(vec![Value::keyword("height"), Value::make_float(1.5)]),
        );
    }
    check_case(
        "faced-mixed-lines",
        &mut eval,
        &mut engine,
        1,
        (text.len() + 1) as i64,
        None,
        None,
    );
    check_case(
        "faced-single-line-tall",
        &mut eval,
        &mut engine,
        45,
        54,
        None,
        None,
    );
    drop(engine);
    drop(eval);

    // 3. Fractional row height (`device_scale_factor = 2.0`, `overline-margin = 1`,
    // `:overline t` adds 0.5 logical px per row): `row_y` accumulation and `y_limit`
    // must stay in unrounded `f32` so multi-row `y` and cutoff match canonical bit-for-bit.
    {
        let (mut eval, frame_id, buf_id, window_id, mut engine) = gui_text_frame("a\nb\nc\nd\n");
        if let Some(frame) = eval.frame_manager_mut().get_mut(frame_id) {
            frame.device_scale_factor = 2.0;
        }
        eval.buffer_manager_mut()
            .get_mut(buf_id)
            .expect("buffer")
            .set_buffer_local("overline-margin", Value::fixnum(1));
        {
            let buf = eval.buffer_manager_mut().get_mut(buf_id).expect("buffer");
            buf.put_text_property(
                0,
                8,
                Value::symbol("face"),
                Value::list(vec![Value::keyword("overline"), Value::T]),
            );
        }
        // Re-warm parked fonts after changing `device_scale_factor`.
        let attempt = engine.redisplay_frame_attempt(&mut eval, frame_id);
        assert!(matches!(attempt, FrameLayoutAttempt::Prepared(_)));
        let hits_before = engine.direct_text_extent_hits;
        let direct = engine
            .query_window_layout(
                &mut eval,
                frame_id,
                window_id,
                WindowLayoutQueryScope::TextExtentGeometry {
                    buffer: buf_id,
                    start: LispCharPos1::ONE,
                    end: LispCharPos1::new(9),
                    width: None,
                    height: std::num::NonZeroUsize::new(34),
                },
            )
            .expect("direct fractional overline query");
        assert_eq!(engine.direct_text_extent_hits, hits_before + 1);
        let canonical = engine
            .query_window_layout(
                &mut eval,
                frame_id,
                window_id,
                WindowLayoutQueryScope::TextExtent {
                    buffer: buf_id,
                    start: LispCharPos1::ONE,
                    end: LispCharPos1::new(9),
                    width: None,
                    height: std::num::NonZeroUsize::new(34),
                },
            )
            .expect("canonical fractional overline query");
        assert_eq!(direct.end(), canonical.end());
        assert_row_geometry_eq(
            "fractional-overline-y-limit",
            direct.geometry().expect("direct fractional snapshot"),
            canonical.geometry().expect("canonical fractional snapshot"),
        );
    }
}

#[test]
fn direct_text_extent_fails_closed_to_canonical_on_hazards_1182() {
    let assert_falls_back_and_matches =
        |label: &str,
         eval: &mut Context,
         frame_id: FrameId,
         buf_id: BufferId,
         window_id: WindowId,
         engine: &mut LayoutEngine,
         start: i64,
         end: i64,
         width: Option<usize>,
         height: Option<std::num::NonZeroUsize>| {
            let hits_before = engine.direct_text_extent_hits;
            let query = engine
                .query_window_layout(
                    eval,
                    frame_id,
                    window_id,
                    WindowLayoutQueryScope::TextExtentGeometry {
                        buffer: buf_id,
                        start: LispCharPos1::new(start),
                        end: LispCharPos1::new(end),
                        width,
                        height,
                    },
                )
                .expect("TextExtentGeometry query with hazard");
            assert_eq!(
                engine.direct_text_extent_hits, hits_before,
                "{label}: direct_text_extent must fail closed to canonical layout"
            );
            let canonical = engine
                .query_window_layout(
                    eval,
                    frame_id,
                    window_id,
                    WindowLayoutQueryScope::TextExtent {
                        buffer: buf_id,
                        start: LispCharPos1::new(start),
                        end: LispCharPos1::new(end),
                        width,
                        height,
                    },
                )
                .expect("canonical TextExtent query with hazard");
            assert_eq!(query.end(), canonical.end(), "{label}: query.end mismatch");
            assert_row_geometry_eq(
                label,
                query.geometry().expect("fallback snapshot"),
                canonical.geometry().expect("canonical snapshot"),
            );
        };

    // 1. Wrapping past `width` limit.
    {
        let (mut eval, frame_id, buf_id, window_id, mut engine) =
            gui_text_frame("abcdefghijklmnopqrstuvwxyz");
        assert_falls_back_and_matches(
            "width-overflow",
            &mut eval,
            frame_id,
            buf_id,
            window_id,
            &mut engine,
            1,
            27,
            Some(24),
            None,
        );
    }

    // 2. Tabs and non-ASCII characters.
    {
        let (mut eval, frame_id, buf_id, window_id, mut engine) = gui_text_frame("a\tb");
        assert_falls_back_and_matches(
            "tab-char",
            &mut eval,
            frame_id,
            buf_id,
            window_id,
            &mut engine,
            1,
            4,
            None,
            None,
        );
    }
    {
        let (mut eval, frame_id, buf_id, window_id, mut engine) = gui_text_frame("café");
        assert_falls_back_and_matches(
            "non-ascii",
            &mut eval,
            frame_id,
            buf_id,
            window_id,
            &mut engine,
            1,
            5,
            None,
            None,
        );
    }

    // 3. Overlays.
    {
        let (mut eval, frame_id, buf_id, window_id, mut engine) = gui_text_frame("hello");
        eval.eval_str("(let ((ov (make-overlay 1 4))) (overlay-put ov 'before-string \">>\"))")
            .expect("create overlay");
        assert_falls_back_and_matches(
            "overlay",
            &mut eval,
            frame_id,
            buf_id,
            window_id,
            &mut engine,
            1,
            6,
            None,
            None,
        );
    }

    // 4. Hazard text properties (`display`, `invisible`), `:box` face, and invalid face name.
    {
        let (mut eval, frame_id, buf_id, window_id, mut engine) = gui_text_frame("hello");
        {
            let buf = eval.buffer_manager_mut().get_mut(buf_id).expect("buffer");
            buf.put_text_property(0, 2, Value::symbol("display"), Value::string("REPLACED"));
        }
        assert_falls_back_and_matches(
            "display-prop",
            &mut eval,
            frame_id,
            buf_id,
            window_id,
            &mut engine,
            1,
            6,
            None,
            None,
        );
    }
    {
        let (mut eval, frame_id, buf_id, window_id, mut engine) = gui_text_frame("hello");
        {
            let buf = eval.buffer_manager_mut().get_mut(buf_id).expect("buffer");
            buf.put_text_property(0, 2, Value::symbol("invisible"), Value::T);
        }
        assert_falls_back_and_matches(
            "invisible-prop",
            &mut eval,
            frame_id,
            buf_id,
            window_id,
            &mut engine,
            1,
            6,
            None,
            None,
        );
    }
    {
        let (mut eval, frame_id, buf_id, window_id, mut engine) = gui_text_frame("hello");
        {
            let buf = eval.buffer_manager_mut().get_mut(buf_id).expect("buffer");
            buf.put_text_property(
                0,
                5,
                Value::symbol("face"),
                Value::list(vec![Value::keyword("box"), Value::fixnum(2)]),
            );
        }
        assert_falls_back_and_matches(
            "box-face",
            &mut eval,
            frame_id,
            buf_id,
            window_id,
            &mut engine,
            1,
            6,
            None,
            None,
        );
    }
    {
        let (mut eval, frame_id, buf_id, window_id, mut engine) = gui_text_frame("hello");
        {
            let buf = eval.buffer_manager_mut().get_mut(buf_id).expect("buffer");
            buf.put_text_property(
                0,
                5,
                Value::symbol("face"),
                Value::symbol("definitely-missing-face-1182"),
            );
        }
        assert_falls_back_and_matches(
            "invalid-face-name",
            &mut eval,
            frame_id,
            buf_id,
            window_id,
            &mut engine,
            1,
            6,
            None,
            None,
        );
    }

    // 5. Buffer/global variables: `line-spacing`, `face-remapping-alist`,
    // `composition-function-table` rule on ASCII.
    {
        let (mut eval, frame_id, buf_id, window_id, mut engine) = gui_text_frame("a\nb\n");
        eval.buffer_manager_mut()
            .get_mut(buf_id)
            .expect("buffer")
            .set_buffer_local("line-spacing", Value::fixnum(4));
        assert_falls_back_and_matches(
            "line-spacing",
            &mut eval,
            frame_id,
            buf_id,
            window_id,
            &mut engine,
            1,
            5,
            None,
            None,
        );
    }
    {
        let (mut eval, frame_id, buf_id, window_id, mut engine) = gui_text_frame("hello");
        let remapping = eval
            .eval_str("'((default (:height 1.5)))")
            .expect("build face-remapping-alist value");
        eval.buffer_manager_mut()
            .get_mut(buf_id)
            .expect("buffer")
            .set_buffer_local("face-remapping-alist", remapping);
        assert_falls_back_and_matches(
            "face-remapping-alist",
            &mut eval,
            frame_id,
            buf_id,
            window_id,
            &mut engine,
            1,
            6,
            None,
            None,
        );
    }
    {
        let (mut eval, frame_id, buf_id, window_id, mut engine) = gui_text_frame("a->b");
        eval.eval_str(
            "(let ((tbl (make-char-table 'composition-function-table))) \
               (set-char-table-range tbl ?- '([\"->\" 0 font-shape-gstring])) \
               (setq auto-composition-mode t) \
               (setq auto-composition-function 'auto-compose-chars) \
               (setq composition-function-table tbl))",
        )
        .expect("install ascii composition rule");
        assert_falls_back_and_matches(
            "ascii-composition-rule",
            &mut eval,
            frame_id,
            buf_id,
            window_id,
            &mut engine,
            1,
            5,
            None,
            None,
        );
    }

    // 6. Buffer-local `line-prefix`, `glyphless-char-display` ASCII override,
    // and degenerate `width = Some(0)` on `"\n"`.
    {
        let (mut eval, frame_id, buf_id, window_id, mut engine) = gui_text_frame("hello");
        eval.buffer_manager_mut()
            .get_mut(buf_id)
            .expect("buffer")
            .set_buffer_local("line-prefix", Value::string(">>>> "));
        assert_falls_back_and_matches(
            "line-prefix-var",
            &mut eval,
            frame_id,
            buf_id,
            window_id,
            &mut engine,
            1,
            6,
            None,
            None,
        );
    }
    {
        let (mut eval, frame_id, buf_id, window_id, mut engine) = gui_text_frame("aaaa");
        let tbl = eval
            .eval_str(
                "(let ((tbl (make-char-table 'glyphless-char-display))) \
                   (set-char-table-range tbl ?a 'zero-width) \
                   tbl)",
            )
            .expect("build glyphless-char-display table");
        eval.buffer_manager_mut()
            .get_mut(buf_id)
            .expect("buffer")
            .set_buffer_local("glyphless-char-display", tbl);
        assert_falls_back_and_matches(
            "glyphless-char-display-ascii",
            &mut eval,
            frame_id,
            buf_id,
            window_id,
            &mut engine,
            1,
            5,
            None,
            None,
        );
    }
    {
        let (mut eval, frame_id, buf_id, window_id, mut engine) = gui_text_frame("\n");
        let hits_before = engine.direct_text_extent_hits;
        let query = engine
            .query_window_layout(
                &mut eval,
                frame_id,
                window_id,
                WindowLayoutQueryScope::TextExtentGeometry {
                    buffer: buf_id,
                    start: LispCharPos1::ONE,
                    end: LispCharPos1::new(2),
                    width: Some(0),
                    height: None,
                },
            )
            .expect("zero-width TextExtentGeometry");
        assert_eq!(
            engine.direct_text_extent_hits, hits_before,
            "width = Some(0) must fail closed to canonical"
        );
        let canonical = engine
            .query_window_layout(
                &mut eval,
                frame_id,
                window_id,
                WindowLayoutQueryScope::TextExtent {
                    buffer: buf_id,
                    start: LispCharPos1::ONE,
                    end: LispCharPos1::new(2),
                    width: Some(0),
                    height: None,
                },
            )
            .expect("zero-width canonical TextExtent");
        assert_eq!(query.end(), canonical.end());
        assert_eq!(
            query.geometry().map(|s| s.rows.len()),
            canonical.geometry().map(|s| s.rows.len())
        );
    }
}
