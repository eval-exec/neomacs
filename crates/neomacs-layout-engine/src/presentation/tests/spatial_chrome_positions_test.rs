//! `NEOMACS_PRESENT_CHROME_POS=rows` finds exactly the chrome string
//! positions the whole-frame walk finds.

use super::{ChromePositionSource, set_chrome_position_source_for_test};
use neovm_core::emacs_core::Value;
use neovm_core::window::DisplayFrameManagerExt;

fn positions_both_ways(
    state: &neomacs_display_protocol::glyph_matrix::FrameDisplayState,
) -> (
    Vec<neomacs_display_protocol::PresentedStringPosition>,
    Vec<neomacs_display_protocol::PresentedStringPosition>,
) {
    set_chrome_position_source_for_test(Some(ChromePositionSource::Frame));
    let frame = super::window_chrome_string_positions(state).expect("frame walk");
    set_chrome_position_source_for_test(Some(ChromePositionSource::Rows));
    let rows = super::window_chrome_string_positions(state).expect("row walk");
    set_chrome_position_source_for_test(None);
    (frame, rows)
}

/// Lay out a frame whose windows carry string-sourced tab, header and mode
/// lines, as a terminal frame or a graphical one, split or not.
fn laid_out_frame(
    window_system: bool,
    split: bool,
) -> neomacs_display_protocol::glyph_matrix::FrameDisplayState {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer_id = eval
        .buffer_manager()
        .current_buffer()
        .expect("current buffer")
        .id();
    {
        let buffer = eval
            .buffer_manager_mut()
            .get_mut(buffer_id)
            .expect("buffer");
        buffer.insert("line one\nline two\nline three\n");
        buffer.set_buffer_local(
            "tab-line-format",
            Value::list(vec![Value::string(" tab-one "), Value::string(" tab-two ")]),
        );
        buffer.set_buffer_local(
            "header-line-format",
            Value::string(" header \u{4e2d}\u{6587} text "),
        );
        buffer.set_buffer_local(
            "mode-line-format",
            Value::list(vec![Value::string("-- mode "), Value::string("line --")]),
        );
    }
    let (width, height) = (800, 600);
    let frame_id =
        eval.frame_manager_mut()
            .create_frame("chrome-positions", width, height, buffer_id);
    if window_system {
        eval.frame_manager_mut()
            .get_mut(frame_id)
            .expect("frame")
            .set_window_system(Some(Value::symbol("neo")));
    }
    if split {
        let selected = eval
            .frame_manager()
            .get(frame_id)
            .expect("frame")
            .selected_window;
        let left = eval
            .frame_manager_mut()
            .split_window(
                frame_id,
                selected,
                neovm_core::window::SplitDirection::Horizontal,
                buffer_id,
                None,
                neovm_core::window::SplitPlacement::BeforeTarget,
            )
            .expect("side-by-side windows");
        eval.frame_manager_mut()
            .split_window(
                frame_id,
                left,
                neovm_core::window::SplitDirection::Vertical,
                buffer_id,
                None,
                neovm_core::window::SplitPlacement::AfterTarget,
            )
            .expect("stacked windows");
    }
    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    engine.layout_frame_rust(&mut eval, frame_id);
    engine
        .last_frame_display_state
        .clone()
        .expect("a laid-out frame")
        .into_state()
}

#[test]
fn row_walk_finds_the_whole_frame_walks_chrome_string_positions() {
    for window_system in [false, true] {
        for split in [false, true] {
            let state = laid_out_frame(window_system, split);
            let (frame, rows) = positions_both_ways(&state);
            assert!(
                !frame.is_empty(),
                "fixture has chrome strings (window_system={window_system}, split={split})"
            );
            assert_eq!(rows, frame, "window_system={window_system}, split={split}");
        }
    }
}

#[test]
fn row_walk_of_a_frame_without_chrome_strings_is_empty() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer_id = eval
        .buffer_manager()
        .current_buffer()
        .expect("current buffer")
        .id();
    eval.buffer_manager_mut()
        .get_mut(buffer_id)
        .expect("buffer")
        .set_buffer_local("mode-line-format", Value::NIL);
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("no-chrome", 80, 24, buffer_id);
    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    engine.layout_frame_rust(&mut eval, frame_id);
    let state = engine
        .last_frame_display_state
        .clone()
        .expect("frame")
        .into_state();
    let (frame, rows) = positions_both_ways(&state);
    assert_eq!(rows, frame);
}

#[test]
fn header_line_svg_image_and_stretch_preserve_string_provenance_and_local_map_hit() {
    use std::rc::Rc;

    use neomacs_display_protocol::{
        ImageEmbeddedMetadata, ImageId, ImageLayoutExtent, ImageLoadAttempt, ImageLoadToken,
        ImageMaskKind,
    };
    use neovm_core::emacs_core::eval::{DisplayHost, GuiFrameHostRequest};
    use neovm_core::emacs_core::image_catalog::{
        ImageCatalog, ImageLookup, ImageResolveRequest, ImageSizeLimit, ReadyImage,
        ResolvedImageMetadata,
    };

    struct ReadySvgCatalog {
        extent: ImageLayoutExtent,
    }

    impl ImageCatalog for ReadySvgCatalog {
        fn lookup(&self, _request: ImageResolveRequest, _limit: ImageSizeLimit) -> ImageLookup {
            ImageLookup::Ready(ReadyImage {
                load: ImageLoadToken::new(
                    ImageId::new(1240),
                    ImageLoadAttempt::new(1).expect("nonzero test attempt"),
                ),
                metadata: ResolvedImageMetadata {
                    layout: self.extent,
                    background: 0,
                    background_transparent: true,
                    mask: ImageMaskKind::None,
                    embedded: ImageEmbeddedMetadata::EMPTY,
                },
            })
        }
    }

    struct ReadySvgHost {
        catalog: Rc<ReadySvgCatalog>,
    }

    impl DisplayHost for ReadySvgHost {
        fn realize_gui_frame(&mut self, _: GuiFrameHostRequest) -> Result<(), String> {
            Ok(())
        }
        fn resize_gui_frame(&mut self, _: GuiFrameHostRequest) -> Result<(), String> {
            Ok(())
        }
        fn image_catalog(&self) -> Option<&dyn ImageCatalog> {
            Some(self.catalog.as_ref())
        }
        fn image_catalog_shared(&self) -> Option<Rc<dyn ImageCatalog>> {
            Some(Rc::clone(&self.catalog) as Rc<dyn ImageCatalog>)
        }
    }

    // Regression test for #1240 (`agent-shell` graphical SVG header-line menu):
    // an SVG image and a `(space :width ...)` stretch inside `header-line-format`
    // must preserve `GlyphProvenance::Str`, produce valid `PresentedStringPosition`
    // hit boxes (clipped to the header-line band, matching between Frame and Rows
    // walks), resolve `POSN_STRING` + `'local-map` on click, and resolve `'help-echo`
    // on hover.
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    eval.set_display_host(Box::new(ReadySvgHost {
        catalog: Rc::new(ReadySvgCatalog {
            extent: ImageLayoutExtent::new(220, 42),
        }),
    }));
    eval.eval_str(
        r#"(progn
             (setq issue1240-menu (make-sparse-keymap "Agent shell"))
             (define-key issue1240-menu [model]
                         '(menu-item "LLM model" (keymap "LLM model")))
             (setq issue1240-local-map (make-sparse-keymap))
             (define-key issue1240-local-map [header-line down-mouse-1] #'ignore)
             (define-key issue1240-local-map [header-line mouse-1] issue1240-menu)
             (let ((svg-cell (propertize " "
                                         'display '(image :type svg
                                                          :margin (6 . 4)
                                                          :ascent 80
                                                          :data "<svg xmlns='http://www.w3.org/2000/svg' width='220' height='42'><rect width='220' height='42' fill='blue'/></svg>")))
                   (gap-cell (propertize " " 'display '(space :width 4))))
               (set (make-local-variable 'header-line-format)
                    (propertize (concat " " svg-cell gap-cell)
                                'help-echo "Open settings menu"
                                'mouse-face 'mode-line-highlight
                                'local-map issue1240-local-map))))"#,
    )
    .expect("setup agent-shell-style SVG header-line");

    let buffer_id = eval
        .buffer_manager()
        .current_buffer()
        .expect("current buffer")
        .id();
    let frame_id =
        eval.frame_manager_mut()
            .create_frame("issue1240-svg-header", 640, 480, buffer_id);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("frame")
        .set_window_system(Some(Value::symbol("neo")));
    eval.frame_manager_mut().select_frame(frame_id);

    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    engine.layout_frame_rust(&mut eval, frame_id);
    let state = engine
        .last_frame_display_state
        .clone()
        .expect("laid-out frame")
        .into_state();

    // Confirm the header-line actually materialized a `FrameGlyph::Image`
    // (not a fallback space char) and preserved `GlyphProvenance::Str` at index 1.
    let mut has_header_image_glyph = false;
    state.for_each_window_matrix_row_materialized_glyph(
        |_, _, row| row.enabled && row.role == neomacs_display_protocol::GlyphRowRole::HeaderLine,
        |frame_glyph, glyph, _row| {
            if matches!(
                frame_glyph,
                neomacs_display_protocol::frame_glyphs::FrameGlyph::Image { .. }
            ) && matches!(
                glyph.provenance,
                neomacs_display_protocol::glyph_matrix::GlyphProvenance::Str { index: 1, .. }
            ) {
                has_header_image_glyph = true;
            }
        },
    );
    assert!(
        has_header_image_glyph,
        "SVG header-line must materialize a FrameGlyph::Image with GlyphProvenance::Str at index 1"
    );

    // Both chrome string walks must agree and include the leading space (0),
    // the SVG image glyph (1), and the `(space :width 4)` stretch glyph (2).
    let (frame_positions, row_positions) = positions_both_ways(&state);
    assert_eq!(row_positions, frame_positions);
    let image_pos = row_positions
        .iter()
        .find(|p| {
            p.area() == neomacs_display_protocol::PresentedWindowChromeArea::HeaderLine
                && p.char_index() == 1
        })
        .expect("SVG image glyph at header-line char index 1 must emit PresentedStringPosition");
    let stretch_pos = row_positions
        .iter()
        .find(|p| {
            p.area() == neomacs_display_protocol::PresentedWindowChromeArea::HeaderLine
                && p.char_index() == 2
        })
        .expect("stretch glyph at header-line char index 2 must emit PresentedStringPosition");
    assert!(
        image_pos.bounds().width() >= 220.0,
        "SVG image hit box should span the rendered image cell + margins (got {:?})",
        image_pos.bounds()
    );
    assert!(
        stretch_pos.bounds().width() > 0.0,
        "stretch glyph hit box should be non-empty (got {:?})",
        stretch_pos.bounds()
    );

    // Activate the prepared presentation so `active_window_presentation` and
    // `resolve_text_area_help_echo_event` see it just as a real GUI frame does.
    let presentation_id =
        neovm_core::window::geometry::PresentationId::new(state.presentation_id.get());
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("frame")
        .activate_display_presentation(presentation_id)
        .expect("activate prepared display presentation");

    // The sealed PresentedHitIndex installed by layout_frame_rust must validate
    // containment inside regions.header_line even with `:margin` and `:ascent`.
    let hit_index = &state.presented_hit_index;

    let resolve_hit = |x: f32, y: f32| {
        let point =
            neomacs_display_protocol::InteractionProjection::settled(hit_index.presentation())
                .map(
                    neomacs_display_protocol::GeometryPoint::<
                        neomacs_display_protocol::RootSurfaceSpace,
                        neomacs_display_protocol::LogicalPixels,
                    >::from_px(x, y)
                    .expect("finite hit point"),
                )
                .expect("map hit point");
        hit_index
            .resolve(neomacs_display_protocol::PresentedHitQuery::new(point))
            .expect("resolve hit")
    };

    // Probe the center of the SVG image (as well as its margin band).
    let click_x = (image_pos.bounds().x() + image_pos.bounds().width() * 0.5).round();
    let click_y = (image_pos.bounds().y() + image_pos.bounds().height() * 0.5).round();
    let hit = resolve_hit(click_x, click_y)
        .expect("clicking center of SVG header-line must hit header-line");
    assert_eq!(
        hit.region().kind(),
        neomacs_display_protocol::PresentedRegionKind::HeaderLine
    );
    let str_hit = hit
        .string_position()
        .expect("SVG header-line hit must carry string_position");
    assert_eq!(str_hit.char_index(), 1);

    // Clicking inside the margin inset (top-left corner of the image cell) must
    // also hit char index 1 with no dead zone.
    let margin_hit = resolve_hit(image_pos.bounds().x() + 1.0, image_pos.bounds().y() + 1.0)
        .expect("clicking SVG margin band must still hit header-line");
    assert_eq!(
        margin_hit.string_position().map(|p| p.char_index()),
        Some(1)
    );

    // Verify `presented_string_position_value` resolves the propertized Lisp string
    // carrying `'local-map` (with `[header-line mouse-1]` -> `issue1240-menu`) and
    // `'help-echo`.
    let window_id = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window;
    let posn_str = neovm_core::emacs_core::eval::Context::presented_string_position_value(
        &eval,
        eval.frame_manager().get(frame_id).expect("frame"),
        window_id,
        hit,
    )
    .expect("presented_string_position_value must materialize the header-line string");
    assert!(posn_str.is_cons());
    let str_obj = posn_str.cons_car();
    let str_idx = posn_str.cons_cdr();
    assert_eq!(str_idx.as_fixnum(), Some(1));

    let local_map = neovm_core::emacs_core::textprop::builtin_get_text_property_in_state(
        eval.variables(),
        eval.buffer_manager(),
        &[str_idx, Value::symbol("local-map"), str_obj],
    )
    .expect("get-text-property local-map");
    assert!(
        !local_map.is_nil(),
        "materialized header-line string at image index 1 must carry 'local-map"
    );

    // Deliver the exact presented-region hover observation through the input
    // queue and verify `resolve_text_area_help_echo_event` synthesizes the
    // `(help-echo FRAME "Open settings menu" WINDOW OBJECT 1)` event.
    eval.command_loop_mut()
        .keyboard
        .pending_input_events
        .push_back(neovm_core::keyboard::InputEvent::PresentedRegion {
            presentation: presentation_id.get(),
            hit: Some(hit),
            x: click_x,
            y: click_y,
            target_frame_id: frame_id.0,
        });
    eval.read_char_with_timeout(Some(std::time::Duration::ZERO))
        .expect("drain presented region hover observation");
    let help_event = eval
        .resolve_text_area_help_echo_event(frame_id, click_x as i64, click_y as i64)
        .expect("hovering SVG header-line must produce a help-echo event");
    let help_fields = neovm_core::emacs_core::value::list_to_vec(&help_event)
        .expect("help-echo event must be a proper list");
    assert_eq!(help_fields[0], Value::symbol("help-echo"));
    assert_eq!(
        help_fields[2].as_utf8_str(),
        Some("Open settings menu"),
        "help-echo event text must match header-line 'help-echo property"
    );
    assert_eq!(help_fields[5].as_fixnum(), Some(1));
}
