//! Freshness must agree with the geometry produced by a full layout.
use super::*;

/// A single cached file whose replacement has a different decoded extent.
/// Only explicit cache invalidation exposes the replacement to layout.
#[derive(Clone, Default)]
struct ReloadingImageHost(std::rc::Rc<std::cell::Cell<bool>>);

impl DisplayHost for ReloadingImageHost {
    fn realize_gui_frame(&mut self, _: GuiFrameHostRequest) -> Result<(), String> {
        Ok(())
    }

    fn resize_gui_frame(&mut self, _: GuiFrameHostRequest) -> Result<(), String> {
        Ok(())
    }

    fn image_catalog(&self) -> Option<&dyn ImageCatalog> {
        Some(self)
    }

    fn image_catalog_shared(&self) -> Option<std::rc::Rc<dyn ImageCatalog>> {
        Some(std::rc::Rc::new(self.clone()))
    }
}

impl ImageCatalog for ReloadingImageHost {
    fn lookup(&self, _: ImageResolveRequest, _limit: ImageSizeLimit) -> ImageLookup {
        ImageLookup::Ready(ReadyImage {
            load: test_image_load(if self.0.get() { 78 } else { 77 }),
            metadata:
                neovm_core::emacs_core::image_catalog::ResolvedImageMetadata::layout_is_image_pixels(
                    if self.0.get() { 60 } else { 20 },
                    24,
                    0,
                    false,
                    Default::default(),
                ),
        })
    }

    fn invalidate(
        &self,
        _: neovm_core::emacs_core::image_catalog::ImageInvalidation,
    ) -> neovm_core::emacs_core::image_catalog::ImageInvalidationResult {
        use neovm_core::emacs_core::image_catalog::ImageInvalidationResult;
        if self.0.replace(true) {
            ImageInvalidationResult::Unchanged
        } else {
            ImageInvalidationResult::Changed
        }
    }
}

/// Host boundary fixture: pending images reserve their explicitly requested
/// extent. Pixel arithmetic and ordinary layout receive the same catalog.
struct ExplicitExtentImageHost;

impl DisplayHost for ExplicitExtentImageHost {
    fn realize_gui_frame(&mut self, _: GuiFrameHostRequest) -> Result<(), String> {
        Ok(())
    }

    fn resize_gui_frame(&mut self, _: GuiFrameHostRequest) -> Result<(), String> {
        Ok(())
    }

    fn image_catalog(&self) -> Option<&dyn ImageCatalog> {
        Some(self)
    }

    fn image_catalog_shared(&self) -> Option<std::rc::Rc<dyn ImageCatalog>> {
        Some(std::rc::Rc::new(Self))
    }
}

impl ImageCatalog for ExplicitExtentImageHost {
    fn lookup(&self, request: ImageResolveRequest, _limit: ImageSizeLimit) -> ImageLookup {
        let (width, height) = request.size.placeholder_extent().expect("explicit extent");
        ImageLookup::Pending(PendingImage::new(
            test_image_load(77),
            neomacs_display_protocol::ImageLayoutExtent::new(width, height),
        ))
    }
}

/// Fixed 32×24 image host for tests that run both live redisplay and
/// synchronous `WindowLayoutQueryEngine` queries (`assert_layout_mutation_with_host`),
/// where synchronous queries legitimately probe `resolve_image_sync` and fall
/// back to the pending placement when unsupported.
struct FixedPendingImageHost;

impl DisplayHost for FixedPendingImageHost {
    fn realize_gui_frame(&mut self, _: GuiFrameHostRequest) -> Result<(), String> {
        Ok(())
    }

    fn resize_gui_frame(&mut self, _: GuiFrameHostRequest) -> Result<(), String> {
        Ok(())
    }

    fn image_catalog(&self) -> Option<&dyn ImageCatalog> {
        Some(self)
    }

    fn image_catalog_shared(&self) -> Option<std::rc::Rc<dyn ImageCatalog>> {
        Some(std::rc::Rc::new(Self))
    }
}

impl ImageCatalog for FixedPendingImageHost {
    fn lookup(&self, _request: ImageResolveRequest, _limit: ImageSizeLimit) -> ImageLookup {
        ImageLookup::Pending(PendingImage::new(
            test_image_load(77),
            neomacs_display_protocol::ImageLayoutExtent::new(32, 24),
        ))
    }
}

fn assert_prefix_mutation_invalidates_geometry(variable: &str, mutation: &str) {
    assert_prefix_spec_mutation_invalidates_geometry(variable, r#"(copy-sequence "  ")"#, mutation);
}

fn assert_prefix_spec_mutation_invalidates_geometry(variable: &str, initial: &str, mutation: &str) {
    assert_layout_mutation_invalidates_geometry(&format!("(setq {variable} {initial})"), mutation);
}

fn assert_layout_mutation_invalidates_geometry(setup: &str, mutation: &str) {
    assert_layout_mutation_with_measurement(setup, mutation, false);
}

fn assert_layout_mutation_with_measurement(setup: &str, mutation: &str, graphical: bool) {
    assert_layout_mutation_with_host(setup, mutation, graphical, None);
}

fn assert_layout_mutation_with_host(
    setup: &str,
    mutation: &str,
    graphical: bool,
    host: Option<Box<dyn DisplayHost>>,
) {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    if let Some(host) = host {
        eval.set_display_host(host);
    }
    let buffer = eval.buffer_manager().current_buffer().unwrap().id();
    eval.buffer_manager_mut()
        .get_mut(buffer)
        .unwrap()
        .insert(&"abcdefghij".repeat(20));
    let frame = eval
        .frame_manager_mut()
        .create_frame("prefix-freshness", 160, 160, buffer);
    let window = eval.frame_manager().get(frame).unwrap().selected_window;
    if graphical {
        eval.frame_manager_mut()
            .get_mut(frame)
            .unwrap()
            .window_system = Some(Value::symbol("neomacs"));
    }
    eval.eval_str(&format!(r#"(progn (goto-char 1) {setup})"#))
        .unwrap();
    let mut engine = if graphical {
        crate::font::metrics::test_catalog::layout_engine()
    } else {
        LayoutEngine::new_without_font_metrics()
    };
    engine.layout_frame_rust(&mut eval, frame);
    let original = eval
        .fresh_window_display_snapshot(frame, window, buffer)
        .unwrap()
        .iter_points()
        .collect::<Vec<_>>();

    engine.layout_frame_rust(&mut eval, frame);
    assert!(
        engine.last_layout_stats().reused_rows > 0,
        "unchanged inputs retain row reuse"
    );
    let before = eval
        .window_layout_attempt_freshness(frame, window, buffer)
        .unwrap();
    eval.eval_str(mutation).unwrap();
    let after = eval
        .window_layout_attempt_freshness(frame, window, buffer)
        .unwrap();
    let stale_accepted = eval
        .fresh_window_display_snapshot(frame, window, buffer)
        .is_some();
    let mut query_engine = if graphical {
        crate::font::metrics::test_catalog::query_engine()
    } else {
        WindowLayoutQueryEngine::new_without_font_metrics()
    };
    let measured = query_engine
        .query_window_layout(
            &mut eval,
            frame,
            window,
            neovm_core::window::WindowLayoutQueryScope::Viewport,
        )
        .unwrap()
        .into_geometry()
        .unwrap()
        .iter_points()
        .collect::<Vec<_>>();
    engine.layout_frame_rust(&mut eval, frame);
    let full_windows = engine.last_layout_stats().full_windows;
    let incremental = eval
        .fresh_window_display_snapshot(frame, window, buffer)
        .unwrap()
        .iter_points()
        .collect::<Vec<_>>();
    let mut full = if graphical {
        crate::font::metrics::test_catalog::layout_engine()
    } else {
        LayoutEngine::new_without_font_metrics()
    };
    full.layout_frame_rust(&mut eval, frame);
    let reference = eval
        .fresh_window_display_snapshot(frame, window, buffer)
        .unwrap()
        .iter_points()
        .collect::<Vec<_>>();
    assert_ne!(
        &original, &reference,
        "the mutation must change actual layout geometry"
    );
    assert_eq!(
        &incremental, &reference,
        "retained engine agrees with a fresh full layout"
    );
    assert_ne!(
        before, after,
        "in-flight attempts detect the same input mutation"
    );
    assert!(full_windows > 0, "input changes invalidate row reuse");
    assert_eq!(
        &measured, &reference,
        "synchronous query agrees with redisplay"
    );
    assert!(
        !stale_accepted,
        "geometry from before a layout input change must not be reported fresh"
    );
}

fn assert_decoration_mutation_invalidates_presentation(setup: &str, mutation: &str) {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer = eval.buffer_manager().current_buffer().unwrap().id();
    eval.buffer_manager_mut()
        .get_mut(buffer)
        .unwrap()
        .insert("abc");
    let frame = eval
        .frame_manager_mut()
        .create_frame("box-inputs", 160, 160, buffer);
    eval.frame_manager_mut()
        .get_mut(frame)
        .unwrap()
        .window_system = Some(Value::symbol("neomacs"));
    eval.eval_str(&format!(
        r##"(progn (goto-char 1) (setq line-prefix (copy-sequence "xx")) {setup})"##
    ))
    .unwrap();
    let render = |engine: &mut LayoutEngine, eval: &mut Context| {
        let FrameLayoutAttempt::Prepared(state) = engine.redisplay_frame_attempt(eval, frame)
        else {
            panic!("presentation aborted")
        };
        let glyph = state
            .window_matrices
            .iter()
            .flat_map(|window| &window.matrix.rows)
            .flat_map(|row| &row.glyphs[GlyphArea::Text.index()])
            .find(|glyph| matches!(glyph.glyph_type, GlyphType::Char { ch: 'x' }))
            .expect("prefix glyph");
        let face = &state.faces[&glyph.face_id];
        (
            face.box_line_width,
            face.box_color,
            face.underline_style,
            face.underline_placement,
            face.underline_color,
            face.stipple.clone(),
        )
    };
    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    let before = render(&mut engine, &mut eval);
    assert_eq!(before, render(&mut engine, &mut eval));
    assert!(engine.last_layout_stats().reused_rows > 0);
    eval.eval_str(mutation).unwrap();
    let incremental = render(&mut engine, &mut eval);
    let reference = render(
        &mut crate::font::metrics::test_catalog::layout_engine(),
        &mut eval,
    );
    assert_ne!(
        before, reference,
        "mutation must change the rendered decoration"
    );
    assert_eq!(
        incremental, reference,
        "retained decoration agrees with fresh layout"
    );
}

#[test]
fn retained_geometry_tracks_explicit_prefix_stretch_height() {
    assert_layout_mutation_with_measurement(
        "(setq prefix-height (list 24) line-prefix (list 'space :width 1 :height prefix-height))",
        "(setcar prefix-height 60)",
        true,
    );
}

#[test]
fn tall_stretch_prefix_reserves_vertical_space_before_next_line() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer = eval.buffer_manager().current_buffer().unwrap().id();
    eval.buffer_manager_mut()
        .get_mut(buffer)
        .unwrap()
        .insert("a\nb\n");
    let frame = eval
        .frame_manager_mut()
        .create_frame("tall-prefix", 160, 300, buffer);
    let window = eval.frame_manager().get(frame).unwrap().selected_window;
    eval.frame_manager_mut()
        .get_mut(frame)
        .unwrap()
        .window_system = Some(Value::symbol("neomacs"));
    eval.eval_str("(setq line-prefix '(space :width 1 :height (60) :ascent 80))")
        .unwrap();
    crate::font::metrics::test_catalog::layout_engine().layout_frame_rust(&mut eval, frame);
    let snapshot = eval
        .fresh_window_display_snapshot(frame, window, buffer)
        .unwrap();
    let first = snapshot
        .iter_points()
        .find(|point| point.buffer_pos.as_i64() == 1)
        .unwrap();
    let second = snapshot
        .iter_points()
        .find(|point| point.buffer_pos.as_i64() == 3)
        .unwrap();
    assert!(
        second.y - first.y >= 60,
        "the 60px prefix must fit before the next line"
    );
}

#[test]
fn retained_geometry_tracks_prefix_image_operand_height() {
    assert_layout_mutation_with_host(
        r##"(setq image-dimensions (list :height 24 :width 20)
                   image-spec (cons 'image (cons :file (cons "prefix.png" image-dimensions)))
                   line-prefix (list 'space :width 1 :height image-spec))"##,
        "(setcar (cdr image-dimensions) 60)",
        true,
        Some(Box::new(ExplicitExtentImageHost)),
    );
}

#[test]
fn retained_geometry_tracks_wrap_prefix_string_stretch_height() {
    assert_layout_mutation_with_measurement(
        r##"(setq prefix-height (list 24) wrap-prefix (copy-sequence " "))
             (put-text-property 0 1 'display
               (list 'space :width 1 :height prefix-height) wrap-prefix)"##,
        "(setcar prefix-height 60)",
        true,
    );
}

#[test]
fn image_cache_flush_rebuilds_retained_prefix_geometry() {
    for flush in [
        "(image-flush image-spec t)",
        "(clear-image-cache t)",
        r##"(clear-image-cache "prefix.png")"##,
    ] {
        assert_layout_mutation_with_host(
            r##"(setq image-spec (list 'image :type 'png :file "prefix.png")
                       line-prefix (list 'space :width image-spec))"##,
            flush,
            true,
            Some(Box::new(ReloadingImageHost::default())),
        );
    }
}

#[test]
fn retained_geometry_rejects_mutated_pixel_arithmetic_image_width() {
    assert_layout_mutation_with_host(
        r##"(setq image-dimensions (list :width 20 :height 24)
                   image-spec (cons 'image (cons :file (cons "prefix.png" image-dimensions)))
                   line-prefix (list 'space :width (list '+ (list 5) (cons 0.5 image-spec))))"##,
        "(setcar (cdr image-dimensions) 60)",
        true,
        Some(Box::new(ExplicitExtentImageHost)),
    );
}

#[test]
fn retained_geometry_rejects_mutated_direct_pixel_image_width() {
    assert_layout_mutation_with_host(
        r##"(setq image-dimensions (list :width 24 :height 20)
                   image-spec (cons 'image (cons :file (cons "prefix.png" image-dimensions)))
                   line-prefix (list 'space :width image-spec))"##,
        "(setcar (cdr image-dimensions) 48)",
        true,
        Some(Box::new(ExplicitExtentImageHost)),
    );
}

#[test]
fn retained_geometry_rejects_mutated_image_operand_in_wrap_prefix_string() {
    assert_layout_mutation_with_host(
        r##"(setq image-dimensions (list :width 20 :height 24)
                   image-spec (cons 'image (cons :file (cons "prefix.png" image-dimensions)))
                   wrap-prefix (copy-sequence " "))
             (put-text-property 0 1 'display
               (list 'space :width (list '- (list 80) (cons 0.5 image-spec))) wrap-prefix)"##,
        "(setcar (cdr image-dimensions) 60)",
        true,
        Some(Box::new(ExplicitExtentImageHost)),
    );
}

#[test]
fn retained_geometry_rejects_mutated_literal_when_payload() {
    assert_prefix_spec_mutation_invalidates_geometry(
        "line-prefix",
        r##"(progn (setq prefix-space (list 'space :width 2) prefix-text (copy-sequence " "))
             (put-text-property 0 1 'display (cons 'when (cons t prefix-space)) prefix-text)
             prefix-text)"##,
        "(setcar (cdr (cdr prefix-space)) 6)",
    );
}

#[test]
fn retained_geometry_rejects_mutated_literal_when_condition() {
    assert_prefix_spec_mutation_invalidates_geometry(
        "line-prefix",
        r##"(progn (setq conditional (list 'when t 'space :width 6)
                           prefix-text (copy-sequence " "))
             (put-text-property 0 1 'display conditional prefix-text) prefix-text)"##,
        "(setcar (cdr conditional) nil)",
    );
}

#[test]
fn retained_geometry_tracks_literal_when_payload_under_disable_eval() {
    assert_prefix_spec_mutation_invalidates_geometry(
        "wrap-prefix",
        r##"(progn (setq prefix-space (list 'space :width 2) prefix-text (copy-sequence " "))
             (put-text-property 0 1 'display
               (list 'disable-eval (vector (cons 'when (cons t prefix-space)))) prefix-text)
             prefix-text)"##,
        "(setcar (cdr (cdr prefix-space)) 6)",
    );
}

#[test]
fn retained_geometry_tracks_prefix_image_vertical_margin() {
    for variable in ["line-prefix", "wrap-prefix"] {
        assert_layout_mutation_with_host(
            &format!(
                r##"(setq image-margin (cons 0 0) {variable} (copy-sequence " "))
                     (put-text-property 0 1 'display
                       (list 'image :type 'png :file "prefix.png" :margin image-margin)
                       {variable})"##
            ),
            "(setcdr image-margin 10)",
            true,
            Some(Box::new(FixedPendingImageHost)),
        );
    }
}

#[test]
fn published_prefix_image_reserves_both_vertical_margins() {
    let hosts: Vec<Box<dyn DisplayHost>> = vec![
        Box::new(RecordingImageDisplayHost::default()),
        Box::new(ReloadingImageHost::default()),
    ];
    for host in hosts {
        let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
        eval.set_display_host(host);
        let buffer = eval.buffer_manager().current_buffer().unwrap().id();
        eval.buffer_manager_mut()
            .get_mut(buffer)
            .unwrap()
            .insert("a\nb\n");
        let frame = eval
            .frame_manager_mut()
            .create_frame("image-margins", 160, 300, buffer);
        let window = eval.frame_manager().get(frame).unwrap().selected_window;
        eval.frame_manager_mut()
            .get_mut(frame)
            .unwrap()
            .window_system = Some(Value::symbol("neomacs"));
        eval.eval_str(
            r##"(progn (setq line-prefix (copy-sequence " "))
          (put-text-property 0 1 'display
            '(image :type png :file "prefix.png" :margin (0 . 10)) line-prefix))"##,
        )
        .unwrap();
        let FrameLayoutAttempt::Prepared(state) =
            crate::font::metrics::test_catalog::layout_engine()
                .redisplay_frame_attempt(&mut eval, frame)
        else {
            panic!("image prefix must produce a presentation");
        };
        let matrix = &state
            .window_matrices
            .iter()
            .find(|entry| entry.window_id.get() == window.0 as i64)
            .unwrap()
            .matrix;
        let row_for = |ch| {
            matrix
                .rows
                .iter()
                .find(|row| {
                    row.glyphs[GlyphArea::Text.index()].iter()
            .any(|glyph| matches!(glyph.glyph_type, GlyphType::Char { ch: actual } if actual == ch))
                })
                .unwrap()
        };
        let first = row_for('a');
        let second = row_for('b');
        assert!(first.height_px >= 44.0, "24px image plus two 10px margins");
        assert!(
            second.pixel_y - first.pixel_y >= first.height_px,
            "published rows must not overlap"
        );
    }
}

#[test]
fn retained_geometry_rejects_mutated_prefix_image_margin() {
    assert_layout_mutation_with_host(
        r##"(setq image-margin (cons 0 0)
                   line-prefix (copy-sequence " "))
             (put-text-property 0 1 'display
               (list 'image :type 'png :file "prefix.png" :margin image-margin)
               line-prefix)"##,
        "(setcar image-margin 20)",
        true,
        Some(Box::new(FixedPendingImageHost)),
    );
}

#[test]
fn retained_geometry_rejects_mutated_wrap_prefix_image_margin() {
    assert_layout_mutation_with_host(
        r##"(setq image-margin (cons 0 0)
                   wrap-prefix (copy-sequence " "))
             (put-text-property 0 1 'display
               (vector (list 'image :type 'png :file "prefix.png" :margin image-margin))
               wrap-prefix)"##,
        "(setcar image-margin 10)",
        true,
        Some(Box::new(FixedPendingImageHost)),
    );
}

#[test]
fn retained_geometry_rejects_mutation_late_in_long_image_spec() {
    assert_layout_mutation_with_host(
        r##"(setq image-margin (cons 0 0)
                   image-properties (list :type 'png :file "prefix.png" :margin image-margin)
                   n 0 line-prefix (copy-sequence " "))
             (while (< n 256)
               (setq image-properties (cons :unused (cons nil image-properties)) n (+ n 1)))
             (put-text-property 0 1 'display (cons 'image image-properties) line-prefix)"##,
        "(setcar image-margin 20)",
        true,
        Some(Box::new(FixedPendingImageHost)),
    );
}

#[test]
fn forced_window_update_rebuilds_a_mutated_buffer_image_spec() {
    assert_layout_mutation_with_host(
        r#"(setq mutable-avatar (list 'image :type 'png :file "avatar.png" :width 20 :height 24))
           (put-text-property 1 2 'display mutable-avatar)"#,
        r#"(setcdr mutable-avatar (list :type 'png :file "delivered-avatar.png" :width 60 :height 24))
           (image-flush mutable-avatar t)
           (force-window-update)"#,
        true,
        Some(Box::new(ExplicitExtentImageHost)),
    );
}

/// A presentation-only redisplay invalidation (`redisplay_generation` moves:
/// messages, chrome, mode lines) must NOT relayout body text.  If retained
/// bodies were keyed on the generic generation this window would rebuild.
#[test]
fn presentation_only_redisplay_invalidation_retains_body_rows() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer = eval.buffer_manager().current_buffer().unwrap().id();
    eval.buffer_manager_mut()
        .get_mut(buffer)
        .unwrap()
        .insert(&"abcdefghij".repeat(20));
    let frame = eval
        .frame_manager_mut()
        .create_frame("presentation-only", 160, 160, buffer);
    let window = eval.frame_manager().get(frame).unwrap().selected_window;
    let mut engine = LayoutEngine::new_without_font_metrics();
    engine.layout_frame_rust(&mut eval, frame);
    let original = eval
        .fresh_window_display_snapshot(frame, window, buffer)
        .unwrap()
        .iter_points()
        .collect::<Vec<_>>();
    engine.layout_frame_rust(&mut eval, frame);
    assert!(
        engine.last_layout_stats().reused_rows > 0,
        "unchanged inputs retain row reuse"
    );

    let generation_before = eval.redisplay_generation();
    // A real public presentation-only entry point: GNU's global
    // `force-mode-line-update` raises update_mode_lines and rebuilds chrome,
    // moving the generic redisplay generation without touching body inputs.
    eval.eval_str("(force-mode-line-update t)")
        .expect("force-mode-line-update");
    assert!(
        eval.redisplay_generation() > generation_before,
        "the generic redisplay generation moves"
    );
    engine.layout_frame_rust(&mut eval, frame);
    assert!(
        engine.last_layout_stats().reused_rows > 0,
        "a presentation-only invalidation must not relayout body text"
    );
    let after = eval
        .fresh_window_display_snapshot(frame, window, buffer)
        .unwrap()
        .iter_points()
        .collect::<Vec<_>>();
    assert_eq!(
        original, after,
        "presentation-only invalidation keeps geometry"
    );
}

/// A forced body redisplay names exactly one window: the other frame's window
/// keeps reusing its retained rows, and only the targeted window escalates to
/// a full rebuild (GNU `Fforce_window_update`, src/window.c:4492).
#[test]
fn forced_body_redisplay_rebuilds_only_the_targeted_window() {
    use neovm_core::window::ForcedBodyRedisplay;

    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer_a = eval.buffer_manager().current_buffer().unwrap().id();
    eval.buffer_manager_mut()
        .get_mut(buffer_a)
        .unwrap()
        .insert(&"a-line\n".repeat(40));
    let frame_a = eval
        .frame_manager_mut()
        .create_frame("forced-a", 160, 160, buffer_a);
    let buffer_b = eval.buffer_manager_mut().create_buffer("forced-b");
    eval.buffer_manager_mut()
        .get_mut(buffer_b)
        .unwrap()
        .insert(&"b-line\n".repeat(40));
    let frame_b = eval
        .frame_manager_mut()
        .create_frame("forced-b-frame", 160, 160, buffer_b);
    let window_a = eval.frame_manager().get(frame_a).unwrap().selected_window;

    let mut engine = LayoutEngine::new_without_font_metrics();
    engine.layout_frame_rust(&mut eval, frame_a);
    engine.layout_frame_rust(&mut eval, frame_b);
    engine.layout_frame_rust(&mut eval, frame_b);
    assert!(
        engine.last_layout_stats().reused_rows > 0,
        "the unchanged second frame reuses its body rows"
    );

    eval.force_body_redisplay(ForcedBodyRedisplay::Window(window_a));
    engine.layout_frame_rust(&mut eval, frame_b);
    assert!(
        engine.last_layout_stats().reused_rows > 0,
        "forcing another window's body must not relayout this window"
    );
    engine.layout_frame_rust(&mut eval, frame_a);
    assert!(
        engine.last_layout_stats().full_windows > 0,
        "the targeted window must rebuild its body"
    );
}

#[test]
fn retained_presentation_rejects_mutated_prefix_stipple_bytes() {
    assert_decoration_mutation_invalidates_presentation(
        r##"(setq bitmap-data (copy-sequence "A"))
             (put-text-property 0 2 'face
               (list :stipple (list 8 1 bitmap-data)) line-prefix)"##,
        "(aset bitmap-data 0 66)",
    );
}

#[test]
fn retained_presentation_rejects_mutated_stipple_dimensions() {
    for mutation in [
        "(setcar bitmap 4)",
        "(setcar (cdr bitmap) 2)",
        "(setcdr bitmap (list 2 (copy-sequence \"CD\")))",
    ] {
        assert_decoration_mutation_invalidates_presentation(
            r##"(setq bitmap (list 8 1 (copy-sequence "AB")))
                 (put-text-property 0 2 'face (list :stipple bitmap) line-prefix)"##,
            mutation,
        );
    }
}

#[test]
fn retained_presentation_rejects_mutated_replacement_stipple_bytes() {
    assert_decoration_mutation_invalidates_presentation(
        r##"(setq bitmap-data (copy-sequence "A")
                   replacement (copy-sequence "xx")
                   line-prefix (copy-sequence " "))
             (put-text-property 0 2 'face
               (list :stipple (list 8 1 bitmap-data)) replacement)
             (put-text-property 0 1 'display replacement line-prefix)"##,
        "(aset bitmap-data 0 66)",
    );
}

#[test]
fn retained_presentation_rejects_mutated_prefix_box_line_width() {
    assert_decoration_mutation_invalidates_presentation(
        "(setq box-spec (list :line-width 1)) (put-text-property 0 2 'face (list :box box-spec) line-prefix)",
        "(setcar (cdr box-spec) 6)",
    );
}

#[test]
fn retained_presentation_rejects_mutated_box_width_pair() {
    assert_decoration_mutation_invalidates_presentation(
        "(setq widths (cons 1 1)) (put-text-property 0 2 'face (list :box (list :line-width widths)) line-prefix)",
        "(setcar widths 6)",
    );
}

#[test]
fn retained_presentation_rejects_mutated_underline_style() {
    assert_decoration_mutation_invalidates_presentation(
        "(setq underline-spec (list :style 'line)) (put-text-property 0 2 'face (list :underline underline-spec) line-prefix)",
        "(setcar (cdr underline-spec) 'wave)",
    );
}

#[test]
fn retained_presentation_rejects_mutated_underline_position() {
    assert_decoration_mutation_invalidates_presentation(
        "(setq underline-spec (list :position 0)) (put-text-property 0 2 'face (list :underline underline-spec) line-prefix)",
        "(setcar (cdr underline-spec) 4)",
    );
}

#[test]
fn retained_presentation_rejects_mutated_decoration_color_string() {
    assert_decoration_mutation_invalidates_presentation(
        r##"(setq color (copy-sequence "#ff0000")) (put-text-property 0 2 'face (list :underline (list :color color)) line-prefix)"##,
        "(aset color 1 48)",
    );
}

#[test]
fn retained_geometry_rejects_mutated_filtered_prefix_face_height() {
    assert_layout_mutation_with_measurement(
        r##"(setq prefix-face (list :height 1.0)
                   line-prefix (copy-sequence "xx"))
             (put-text-property 0 2 'face
               (list :filtered (list :window-system 'neomacs) prefix-face)
               line-prefix)"##,
        "(setcar (cdr prefix-face) 2.0)",
        true,
    );
}

#[test]
fn retained_geometry_rejects_mutated_prefix_window_filter_operand() {
    assert_layout_mutation_with_measurement(
        r##"(set-window-parameter nil 'prefix-scale 'large)
             (setq prefix-filter (list :window 'prefix-scale 'large)
                   line-prefix (copy-sequence "xx"))
             (put-text-property 0 2 'face
               (list :filtered prefix-filter (list :height 2.0)) line-prefix)"##,
        "(setcar (cdr (cdr prefix-filter)) 'small)",
        true,
    );
}

#[test]
fn retained_geometry_rejects_mutated_replacement_window_system_filter() {
    assert_layout_mutation_with_measurement(
        r##"(setq prefix-filter (list :window-system 'neomacs)
                   replacement (copy-sequence "xx")
                   line-prefix (copy-sequence " "))
             (put-text-property 0 2 'face
               (list :filtered prefix-filter (list :height 2.0)) replacement)
             (put-text-property 0 1 'display replacement line-prefix)"##,
        "(setcar (cdr prefix-filter) nil)",
        true,
    );
}

#[test]
fn retained_geometry_rejects_mutated_prefix_face_height() {
    assert_layout_mutation_with_measurement(
        r##"(setq prefix-face (list :height 1.0) line-prefix (copy-sequence "xx")) (put-text-property 0 2 'face prefix-face line-prefix)"##,
        "(setcar (cdr prefix-face) 2.0)",
        true,
    );
}

#[test]
fn retained_geometry_rejects_mutated_inherited_prefix_face_height() {
    assert_layout_mutation_with_measurement(
        r##"(setq parent-face (list :height 1.0) wrap-prefix (copy-sequence "xx")) (put-text-property 0 2 'face (list (list :inherit parent-face)) wrap-prefix)"##,
        "(setcar (cdr parent-face) 2.0)",
        true,
    );
}

#[test]
fn retained_geometry_rejects_mutated_replacement_face_height() {
    assert_layout_mutation_with_measurement(
        r##"(setq replacement-face (list :height 1.0) replacement (copy-sequence "xx") line-prefix (copy-sequence " ")) (put-text-property 0 2 'face replacement-face replacement) (put-text-property 0 1 'display replacement line-prefix)"##,
        "(setcar (cdr replacement-face) 2.0)",
        true,
    );
}

#[test]
fn cyclic_face_inheritance_capture_tracks_other_attributes() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer = eval.buffer_manager().current_buffer().unwrap().id();
    let frame = eval
        .frame_manager_mut()
        .create_frame("face-cycle", 160, 160, buffer);
    let window = eval.frame_manager().get(frame).unwrap().selected_window;
    eval.eval_str(r##"(progn (setq height-tail (list :height 1) cyclic-face (cons :inherit (cons nil height-tail)) line-prefix (copy-sequence "x")) (setcar (cdr cyclic-face) cyclic-face) (put-text-property 0 1 'face cyclic-face line-prefix))"##).unwrap();
    let before = eval
        .window_layout_attempt_freshness(frame, window, buffer)
        .unwrap();
    assert_eq!(
        before,
        eval.window_layout_attempt_freshness(frame, window, buffer)
            .unwrap()
    );
    eval.eval_str("(setcar (cdr height-tail) 2)").unwrap();
    assert_ne!(
        before,
        eval.window_layout_attempt_freshness(frame, window, buffer)
            .unwrap()
    );
    eval.eval_str("(setcar (cdr height-tail) 1)").unwrap();
    assert_eq!(
        before,
        eval.window_layout_attempt_freshness(frame, window, buffer)
            .unwrap()
    );
}

#[test]
fn string_face_freshness_tracks_mutable_color_bytes() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer = eval.buffer_manager().current_buffer().unwrap().id();
    let frame = eval
        .frame_manager_mut()
        .create_frame("face-inputs", 160, 160, buffer);
    let window = eval.frame_manager().get(frame).unwrap().selected_window;
    eval.eval_str(r##"(progn (setq color (copy-sequence "#ff0000") line-prefix (copy-sequence "x")) (put-text-property 0 1 'face (list :foreground color) line-prefix))"##).unwrap();
    let before = eval
        .window_layout_attempt_freshness(frame, window, buffer)
        .unwrap();
    eval.eval_str("(aset color 1 48)").unwrap();
    assert_ne!(
        before,
        eval.window_layout_attempt_freshness(frame, window, buffer)
            .unwrap()
    );
    eval.eval_str("(aset color 1 102)").unwrap();
    assert_eq!(
        before,
        eval.window_layout_attempt_freshness(frame, window, buffer)
            .unwrap()
    );
}

#[test]
fn retained_geometry_rejects_mutated_prefix_replacement_string() {
    assert_prefix_spec_mutation_invalidates_geometry(
        "line-prefix",
        r##"(progn (setq replacement (copy-sequence " ") prefix-text (copy-sequence " ")) (put-text-property 0 1 'display replacement prefix-text) prefix-text)"##,
        "(aset replacement 0 9)",
    );
}

#[test]
fn retained_geometry_rejects_mutated_wrapped_replacement_string() {
    assert_prefix_spec_mutation_invalidates_geometry(
        "wrap-prefix",
        r##"(progn (setq replacement (copy-sequence " ") prefix-text (copy-sequence " ")) (put-text-property 0 1 'display (list 'disable-eval (vector replacement)) prefix-text) prefix-text)"##,
        "(aset replacement 0 9)",
    );
}

#[test]
fn replacement_string_freshness_does_not_recurse_through_display_properties() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer = eval.buffer_manager().current_buffer().unwrap().id();
    let frame = eval
        .frame_manager_mut()
        .create_frame("replacement-inputs", 160, 160, buffer);
    let window = eval.frame_manager().get(frame).unwrap().selected_window;
    eval.eval_str(r##"(progn (setq replacement (copy-sequence " ") line-prefix (copy-sequence " ")) (put-text-property 0 1 'display replacement line-prefix) (put-text-property 0 1 'display replacement replacement))"##).unwrap();
    let before = eval
        .window_layout_attempt_freshness(frame, window, buffer)
        .unwrap();
    assert_eq!(
        before,
        eval.window_layout_attempt_freshness(frame, window, buffer)
            .unwrap()
    );
    eval.eval_str("(aset replacement 0 9)").unwrap();
    assert_ne!(
        before,
        eval.window_layout_attempt_freshness(frame, window, buffer)
            .unwrap()
    );
    eval.eval_str("(aset replacement 0 32)").unwrap();
    assert_eq!(
        before,
        eval.window_layout_attempt_freshness(frame, window, buffer)
            .unwrap()
    );
}

#[test]
fn retained_geometry_rejects_mutated_list_display_space() {
    assert_prefix_spec_mutation_invalidates_geometry(
        "wrap-prefix",
        r##"(progn (setq prefix-space (list 'space :width 2) prefix-text (copy-sequence " ")) (put-text-property 0 1 'display (list '(raise 0) prefix-space) prefix-text) prefix-text)"##,
        "(setcar (cdr (cdr prefix-space)) 6)",
    );
}

#[test]
fn retained_geometry_rejects_mutated_disabled_display_space() {
    assert_prefix_spec_mutation_invalidates_geometry(
        "line-prefix",
        r##"(progn (setq prefix-space (list 'space :width 2) prefix-text (copy-sequence " ")) (put-text-property 0 1 'display (list 'disable-eval (vector prefix-space)) prefix-text) prefix-text)"##,
        "(setcar (cdr (cdr prefix-space)) 6)",
    );
}

#[test]
fn retained_geometry_rejects_display_vector_precedence_changes() {
    assert_prefix_spec_mutation_invalidates_geometry(
        "line-prefix",
        r##"(progn (setq specs (vector '(raise 0) '(space :width 6)) prefix-text (copy-sequence " ")) (put-text-property 0 1 'display specs prefix-text) prefix-text)"##,
        r##"(aset specs 0 "x")"##,
    );
}

#[test]
fn cyclic_display_spec_capture_terminates_and_tracks_changes() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer = eval.buffer_manager().current_buffer().unwrap().id();
    let frame = eval
        .frame_manager_mut()
        .create_frame("cyclic-display", 160, 160, buffer);
    let window = eval.frame_manager().get(frame).unwrap().selected_window;
    eval.eval_str(r##"(progn (setq space (list 'space :width 2) specs (list space) line-prefix (copy-sequence " ")) (setcdr specs specs) (put-text-property 0 1 'display specs line-prefix))"##).unwrap();
    let before = eval
        .window_layout_attempt_freshness(frame, window, buffer)
        .unwrap();
    assert_eq!(
        before,
        eval.window_layout_attempt_freshness(frame, window, buffer)
            .unwrap()
    );
    eval.eval_str("(setcar (cdr (cdr space)) 6)").unwrap();
    assert_ne!(
        before,
        eval.window_layout_attempt_freshness(frame, window, buffer)
            .unwrap()
    );
    eval.eval_str("(setcar (cdr (cdr space)) 2)").unwrap();
    assert_eq!(
        before,
        eval.window_layout_attempt_freshness(frame, window, buffer)
            .unwrap()
    );
}

#[test]
fn retained_geometry_rejects_mutated_vector_display_space() {
    assert_prefix_spec_mutation_invalidates_geometry(
        "line-prefix",
        r##"(progn (setq prefix-space (list 'space :width 2) prefix-text (copy-sequence " ")) (put-text-property 0 1 'display (vector prefix-space) prefix-text) prefix-text)"##,
        "(setcar (cdr (cdr prefix-space)) 6)",
    );
}

#[test]
fn retained_geometry_rejects_mutated_prefix_string_display_space() {
    assert_prefix_spec_mutation_invalidates_geometry(
        "line-prefix",
        r##"(progn (setq prefix-space (list 'space :width 2) prefix-text (copy-sequence " ")) (put-text-property 0 1 'display prefix-space prefix-text) prefix-text)"##,
        "(setcar (cdr (cdr prefix-space)) 6)",
    );
}

#[test]
fn retained_geometry_rejects_mutated_wrap_string_space_expression() {
    assert_prefix_spec_mutation_invalidates_geometry(
        "wrap-prefix",
        r##"(progn (setq dimension (list 16) prefix-space (list 'space :width (list '+ dimension 1)) prefix-text (copy-sequence " ")) (put-text-property 0 1 'display prefix-space prefix-text) prefix-text)"##,
        "(setcar dimension 48)",
    );
}

#[test]
fn prefix_string_space_freshness_ignores_unrelated_property_payloads() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer = eval.buffer_manager().current_buffer().unwrap().id();
    let frame = eval
        .frame_manager_mut()
        .create_frame("string-space", 160, 160, buffer);
    let window = eval.frame_manager().get(frame).unwrap().selected_window;
    eval.eval_str(r##"(progn (setq space (list 'space :width 2) unrelated (list 1) line-prefix (copy-sequence " ")) (put-text-property 0 1 'display space line-prefix) (put-text-property 0 1 'help-echo unrelated line-prefix))"##).unwrap();
    let before = eval
        .window_layout_attempt_freshness(frame, window, buffer)
        .unwrap();
    eval.eval_str("(setcar unrelated 6)").unwrap();
    assert_eq!(
        before,
        eval.window_layout_attempt_freshness(frame, window, buffer)
            .unwrap()
    );
    eval.eval_str("(setcar (cdr (cdr space)) 6)").unwrap();
    assert_ne!(
        before,
        eval.window_layout_attempt_freshness(frame, window, buffer)
            .unwrap()
    );
    eval.eval_str("(setcar (cdr (cdr space)) 2)").unwrap();
    assert_eq!(
        before,
        eval.window_layout_attempt_freshness(frame, window, buffer)
            .unwrap()
    );
}

#[test]
fn retained_geometry_rejects_mutated_display_table_glyph_vector() {
    assert_layout_mutation_invalidates_geometry(
        "(put 'display-table 'char-table-extra-slots 18) (setq glyphs (vector 97) buffer-display-table (make-char-table 'display-table nil)) (aset buffer-display-table 97 glyphs)",
        "(aset glyphs 0 30028)",
    );
}

#[test]
fn retained_geometry_rejects_mutated_standard_display_table_glyph() {
    assert_layout_mutation_invalidates_geometry(
        "(put 'display-table 'char-table-extra-slots 18) (setq glyph (cons 97 0) standard-display-table (make-char-table 'display-table nil)) (aset standard-display-table 97 (vector glyph))",
        "(setcar glyph 30028)",
    );
}

#[test]
fn retained_geometry_rejects_mutated_default_glyph_vector() {
    assert_layout_mutation_invalidates_geometry(
        "(put 'display-table 'char-table-extra-slots 18) (setq glyphs (vector 97) buffer-display-table (make-char-table 'display-table nil)) (set-char-table-range buffer-display-table nil glyphs)",
        "(aset glyphs 0 30028)",
    );
}

#[test]
fn retained_geometry_rejects_mutated_parent_table_glyph_vector() {
    // GNU `DISP_CHAR_VECTOR` (`src/disptab.h:57-64`, `src/xdisp.c:18414-18434`)
    // traverses parent char-tables only for non-ASCII characters (`>= 128`).
    assert_layout_mutation_invalidates_geometry(
        "(put 'display-table 'char-table-extra-slots 18) (insert \"é\") (goto-char 1) (setq glyphs (vector 97) parent-table (make-char-table 'display-table nil) buffer-display-table (make-char-table 'display-table nil)) (aset parent-table ?é glyphs) (set-char-table-parent buffer-display-table parent-table)",
        "(aset glyphs 0 30028)",
    );
}

#[test]
fn retained_geometry_rejects_mutated_ellipsis_glyph_vector() {
    assert_layout_mutation_invalidates_geometry(
        "(put 'display-table 'char-table-extra-slots 18) (setq glyphs (vector 97) buffer-display-table (make-char-table 'display-table nil) buffer-invisibility-spec '((hidden . t))) (set-char-table-extra-slot buffer-display-table 4 glyphs) (put-text-property 1 31 'invisible 'hidden)",
        "(aset glyphs 0 30028)",
    );
}

#[test]
fn display_table_freshness_ignores_unrelated_vector_mutations() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer = eval.buffer_manager().current_buffer().unwrap().id();
    let frame = eval
        .frame_manager_mut()
        .create_frame("glyph-inputs", 160, 160, buffer);
    let window = eval.frame_manager().get(frame).unwrap().selected_window;
    eval.eval_str("(progn (put 'display-table 'char-table-extra-slots 18) (setq glyphs (vector 97) unrelated (vector 97) buffer-display-table (make-char-table 'display-table nil) standard-display-table (make-char-table 'display-table nil)) (aset buffer-display-table 97 glyphs) (aset standard-display-table 97 unrelated))").unwrap();
    let before = eval
        .window_layout_attempt_freshness(frame, window, buffer)
        .unwrap();
    eval.eval_str("(aset unrelated 0 30028)").unwrap();
    assert_eq!(
        before,
        eval.window_layout_attempt_freshness(frame, window, buffer)
            .unwrap()
    );
    eval.eval_str("(aset glyphs 0 30028)").unwrap();
    assert_ne!(
        before,
        eval.window_layout_attempt_freshness(frame, window, buffer)
            .unwrap()
    );
    eval.eval_str("(aset glyphs 0 97)").unwrap();
    assert_eq!(
        before,
        eval.window_layout_attempt_freshness(frame, window, buffer)
            .unwrap()
    );
}

#[test]
fn retained_geometry_rejects_mutated_display_table_entry() {
    assert_layout_mutation_invalidates_geometry(
        "(put 'display-table 'char-table-extra-slots 18) (setq buffer-display-table (make-char-table 'display-table nil)) (aset buffer-display-table 97 [97])",
        "(aset buffer-display-table 97 [97 97 97 97])",
    );
}

#[test]
fn retained_geometry_rejects_mutated_display_table_default() {
    assert_layout_mutation_invalidates_geometry(
        "(put 'display-table 'char-table-extra-slots 18) (setq buffer-display-table (make-char-table 'display-table nil)) (set-char-table-range buffer-display-table nil [97])",
        "(set-char-table-range buffer-display-table nil [97 97 97 97])",
    );
}

#[test]
fn retained_geometry_rejects_mutated_invisibility_membership() {
    assert_layout_mutation_invalidates_geometry(
        "(setq buffer-invisibility-spec (list 'hidden)) (put-text-property 1 11 'invisible 'hidden)",
        "(setcar buffer-invisibility-spec 'visible)",
    );
}

#[test]
fn retained_geometry_rejects_mutated_invisibility_ellipsis() {
    assert_layout_mutation_invalidates_geometry(
        "(setq category (cons 'hidden nil) buffer-invisibility-spec (list category)) (put-text-property 1 31 'invisible 'hidden)",
        "(setcdr category t)",
    );
}

#[test]
fn invisibility_freshness_tracks_ellipsis_truthiness_not_identity() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer = eval.buffer_manager().current_buffer().unwrap().id();
    let frame = eval
        .frame_manager_mut()
        .create_frame("invisibility", 160, 160, buffer);
    let window = eval.frame_manager().get(frame).unwrap().selected_window;
    eval.eval_str("(setq category (cons 'hidden t) buffer-invisibility-spec (list category))")
        .unwrap();
    let before = eval
        .window_layout_attempt_freshness(frame, window, buffer)
        .unwrap();
    eval.eval_str("(setcdr category 'another-non-nil-value)")
        .unwrap();
    assert_eq!(
        before,
        eval.window_layout_attempt_freshness(frame, window, buffer)
            .unwrap()
    );
    eval.eval_str("(setcdr category nil)").unwrap();
    assert_ne!(
        before,
        eval.window_layout_attempt_freshness(frame, window, buffer)
            .unwrap()
    );
    eval.eval_str("(setcdr category t)").unwrap();
    assert_eq!(
        before,
        eval.window_layout_attempt_freshness(frame, window, buffer)
            .unwrap()
    );
}

#[test]
fn retained_geometry_rejects_in_place_line_prefix_changes() {
    assert_prefix_mutation_invalidates_geometry("line-prefix", "(aset line-prefix 0 9)");
}

#[test]
fn retained_geometry_rejects_mutated_nested_space_expression() {
    assert_prefix_spec_mutation_invalidates_geometry(
        "line-prefix",
        "(progn (setq dimension (list 16)) (list 'space :width (list '+ dimension 1)))",
        "(setcar dimension 48)",
    );
}

#[test]
fn retained_geometry_rejects_mutated_scaled_space_expression() {
    assert_prefix_spec_mutation_invalidates_geometry(
        "wrap-prefix",
        "(progn (setq dimension (cons 2 1)) (list 'space :width (list '- dimension 1)))",
        "(setcdr dimension 3)",
    );
}

#[test]
fn cyclic_pixel_input_capture_terminates_and_detects_operand_changes() {
    // Only capture freshness: evaluating cyclic arithmetic is not supported.
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer = eval.buffer_manager().current_buffer().unwrap().id();
    let frame = eval
        .frame_manager_mut()
        .create_frame("cyclic-prefix", 160, 160, buffer);
    let window = eval.frame_manager().get(frame).unwrap().selected_window;
    eval.eval_str("(progn (setq dimension (list 1) line-prefix (list 'space :width (cons '+ dimension))) (setcdr dimension dimension))").unwrap();
    let before = eval
        .window_layout_attempt_freshness(frame, window, buffer)
        .unwrap();
    assert_eq!(
        before,
        eval.window_layout_attempt_freshness(frame, window, buffer)
            .unwrap()
    );
    eval.eval_str("(setcar dimension 2)").unwrap();
    assert_ne!(
        before,
        eval.window_layout_attempt_freshness(frame, window, buffer)
            .unwrap()
    );
    eval.eval_str("(setcar dimension 1)").unwrap();
    assert_eq!(
        before,
        eval.window_layout_attempt_freshness(frame, window, buffer)
            .unwrap()
    );
}

#[test]
fn retained_geometry_rejects_mutated_space_prefix_width() {
    assert_prefix_spec_mutation_invalidates_geometry(
        "line-prefix",
        "(list 'space :width 2)",
        "(setcar (cdr (cdr line-prefix)) 6)",
    );
}

#[test]
fn retained_geometry_rejects_mutated_wrap_space_prefix_width() {
    assert_prefix_spec_mutation_invalidates_geometry(
        "wrap-prefix",
        "(list 'space :width 2)",
        "(setcar (cdr (cdr wrap-prefix)) 6)",
    );
}

#[test]
fn space_prefix_freshness_ignores_shadowed_and_unknown_operands() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer = eval.buffer_manager().current_buffer().unwrap().id();
    let frame = eval
        .frame_manager_mut()
        .create_frame("space-prefix", 160, 160, buffer);
    let window = eval.frame_manager().get(frame).unwrap().selected_window;
    eval.eval_str("(setq tail (list :width 8 :unknown 9) line-prefix (cons 'space (cons :width (cons 2 tail))))").unwrap();
    let before = eval
        .window_layout_attempt_freshness(frame, window, buffer)
        .unwrap();
    eval.eval_str("(setcar (cdr tail) 20)").unwrap();
    assert_eq!(
        before,
        eval.window_layout_attempt_freshness(frame, window, buffer)
            .unwrap()
    );
    eval.eval_str("(setcar (cdr (cdr (cdr tail))) 30)").unwrap();
    assert_eq!(
        before,
        eval.window_layout_attempt_freshness(frame, window, buffer)
            .unwrap()
    );
    eval.eval_str("(setcar (cdr (cdr line-prefix)) 6)").unwrap();
    assert_ne!(
        before,
        eval.window_layout_attempt_freshness(frame, window, buffer)
            .unwrap()
    );
    eval.eval_str("(setcar (cdr (cdr line-prefix)) 2)").unwrap();
    assert_eq!(
        before,
        eval.window_layout_attempt_freshness(frame, window, buffer)
            .unwrap()
    );
}

#[test]
fn retained_geometry_rejects_in_place_wrap_prefix_changes() {
    assert_prefix_mutation_invalidates_geometry("wrap-prefix", "(aset wrap-prefix 0 9)");
}

#[test]
fn retained_geometry_rejects_prefix_text_property_changes() {
    assert_prefix_mutation_invalidates_geometry(
        "line-prefix",
        r#"(put-text-property 0 1 'display '(space :width 6) line-prefix)"#,
    );
}

#[test]
fn restoring_prefix_bytes_restores_attempt_validity() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer = eval.buffer_manager().current_buffer().unwrap().id();
    let frame = eval
        .frame_manager_mut()
        .create_frame("prefix-restoration", 160, 160, buffer);
    let window = eval.frame_manager().get(frame).unwrap().selected_window;
    eval.eval_str(r#"(setq line-prefix (copy-sequence "  "))"#)
        .unwrap();
    let before = eval
        .window_layout_attempt_freshness(frame, window, buffer)
        .unwrap();
    eval.eval_str("(aset line-prefix 0 9)").unwrap();
    assert_ne!(
        before,
        eval.window_layout_attempt_freshness(frame, window, buffer)
            .unwrap()
    );
    eval.eval_str("(aset line-prefix 0 32)").unwrap();
    assert_eq!(
        before,
        eval.window_layout_attempt_freshness(frame, window, buffer)
            .unwrap()
    );
}

fn setup_large_overlay_buffer_for_jump_test() -> (
    neovm_core::emacs_core::Context,
    neovm_core::window::FrameId,
    neovm_core::window::WindowId,
    neovm_core::buffer::BufferId,
) {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer = eval.buffer_manager().current_buffer().unwrap().id();
    // > JOURNAL_SIZE (8192) overlays with multi-property plists so a whole-buffer
    // overlay snapshot performs well over 8192 cons writes, matching magit-log
    // after 5+ doubles on a long-history repo.
    let line_count = 9_500usize;
    let mut content = String::with_capacity(line_count * 32);
    for i in 0..line_count {
        use std::fmt::Write;
        let _ = writeln!(content, "* commit {i:06} subject line");
    }
    eval.buffer_manager_mut()
        .get_mut(buffer)
        .unwrap()
        .insert(&content);
    eval.eval_str(
        r#"(save-excursion
             (goto-char (point-min))
             (let ((i 0))
               (while (null (eobp))
                 (let* ((beg (point))
                        (end (line-end-position))
                        (ov (make-overlay beg end)))
                   (overlay-put ov 'face 'bold)
                   (overlay-put ov 'magit-section i)
                   (if (= i 0)
                       (overlay-put ov 'before-string "* "))
                   (setq i (1+ i)))
                 (forward-line 1))))"#,
    )
    .unwrap();
    let frame = eval
        .frame_manager_mut()
        .create_frame("large-overlay-jump", 640, 400, buffer);
    let window = eval.frame_manager().get(frame).unwrap().selected_window;
    (eval, frame, window, buffer)
}

#[test]
fn initial_layout_converges_on_large_overlay_buffer_with_before_string() {
    let (mut eval, frame, window, buffer) = setup_large_overlay_buffer_for_jump_test();
    eval.eval_str("(goto-char (point-min))").unwrap();
    let mut engine = LayoutEngine::new_without_font_metrics();
    engine.layout_frame_rust(&mut eval, frame);
    assert!(
        eval.fresh_window_display_snapshot(frame, window, buffer)
            .is_some(),
        "initial layout on >8192-overlay buffer must converge and publish a fresh display snapshot"
    );
}

#[test]
fn layout_converges_after_jumping_to_top_of_large_overlay_buffer() {
    let (mut eval, frame, window, buffer) = setup_large_overlay_buffer_for_jump_test();
    let mut engine = LayoutEngine::new_without_font_metrics();

    // First lay out at the bottom of the buffer (like `G` in magit-log).
    eval.eval_str("(goto-char (point-max))").unwrap();
    engine.layout_frame_rust(&mut eval, frame);
    assert!(
        eval.fresh_window_display_snapshot(frame, window, buffer)
            .is_some(),
        "layout at bottom of large overlay buffer should converge"
    );

    // Now jump to the top of the buffer (like `gg`).
    eval.eval_str("(goto-char (point-min))").unwrap();
    let frame_ref = eval.frame_manager().get(frame).unwrap();
    let win_ref = frame_ref.find_window(window).unwrap();
    let buf_ref = eval.buffer_manager().get(buffer).unwrap();
    let mut top_params = crate::neovm_bridge::window_params_from_neovm(
        win_ref,
        buf_ref,
        frame_ref,
        eval.variables(),
        eval.face_table(),
        None,
        true,
        false,
        Value::T,
        Value::NIL,
        None,
    )
    .expect("leaf window params");
    top_params.window_start = 0;
    let span_after_jump = engine
        .overlay_view_char_span_for(&top_params, buf_ref)
        .expect("retained window matrix provides an overlay view span");
    let total_chars = buf_ref.total_char_end_pos().get();
    assert!(
        span_after_jump.1 < total_chars / 2,
        "G -> gg backward jump must keep overlay view bounded near top, got {span_after_jump:?} of {total_chars}"
    );
    engine.layout_frame_rust(&mut eval, frame);
    let snapshot = eval
        .fresh_window_display_snapshot(frame, window, buffer)
        .expect("G -> gg jump on >8192-overlay buffer must converge and publish a fresh snapshot");
    let span = snapshot
        .visible_buffer_span()
        .expect("visible span at top of buffer");
    assert_eq!(
        neovm_core::buffer::CharPos0::from_lisp(span.start()).get(),
        0,
        "viewport should start at point-min"
    );

    // Verify a subsequent layout query (like `G` after `gg`) also converges.
    eval.eval_str("(goto-char (point-max))").unwrap();
    let mut query_engine = WindowLayoutQueryEngine::new_without_font_metrics();
    let queried = query_engine.query_window_layout(
        &mut eval,
        frame,
        window,
        neovm_core::window::WindowLayoutQueryScope::Viewport,
    );
    assert!(
        queried.is_ok(),
        "synchronous layout query after G -> gg must converge: {queried:?}"
    );
}

/// Regression for issue #829: on a large buffer with tens of thousands of
/// non-invisible overlays (e.g. `magit-log` commit `before-string`/`evaporate`
/// overlays), neither a fresh window's overlay-view span nor a forward jump's
/// `forward_scroll_measurement` may walk or snapshot the entire buffer.
#[test]
fn fresh_window_overlay_view_is_bounded_and_forward_jump_skips_non_collapse_overlays() {
    let (mut eval, frame, window, buffer) = setup_large_overlay_buffer_for_jump_test();
    eval.eval_str("(goto-char (point-max))").unwrap();

    let engine = LayoutEngine::new_without_font_metrics();
    let frame_ref = eval.frame_manager().get(frame).unwrap();
    let win_ref = frame_ref.find_window(window).unwrap();
    let buf_ref = eval.buffer_manager().get(buffer).unwrap();
    let params = crate::neovm_bridge::window_params_from_neovm(
        win_ref,
        buf_ref,
        frame_ref,
        eval.variables(),
        eval.face_table(),
        None,
        true,
        false,
        Value::T,
        Value::NIL,
        None,
    )
    .expect("leaf window params");

    let total_chars = buf_ref.total_char_end_pos().get();

    // (1) Fresh window (no prior retained_window_matrices entry) must still use
    // a bounded window-sized overlay view rather than a whole-buffer snapshot.
    let fresh_span = engine
        .overlay_view_char_span_for(&params, buf_ref)
        .expect("fresh window must return a bounded overlay view span, not None");
    assert!(
        fresh_span.1.saturating_sub(fresh_span.0) < total_chars / 2,
        "fresh window overlay view must stay bounded, got {fresh_span:?} of {total_chars}"
    );

    // (2) Forward jump from top to EOB across >8192 non-collapse overlays must
    // skip all non-invisible/non-display overlays in O(1) with zero observed
    // plist owners.
    let (measurement, reads) = neovm_value::tagged::collection_reads::capture(|| {
        crate::neovm_bridge::RustBufferAccess::new(buf_ref)
            .forward_scroll_measurement(0, total_chars as i64)
    });
    assert_eq!(
        measurement,
        crate::neovm_bridge::ForwardScrollMeasurement::SourceLineEstimate,
        "buffer with zero invisible/display overlays must allow source-line estimate"
    );
    let reads = reads.expect("O(1) forward_scroll_measurement must not overflow collection_reads");
    let mut owners = 0usize;
    assert!(reads.all_dependency_bits(|_| {
        owners += 1;
        true
    }));
    assert_eq!(
        owners, 0,
        "forward_scroll_measurement with no invisible/display overlays must observe 0 plist owners, saw {owners}"
    );

    // (3) Adding an active `invisible` or replacing `display` overlay into the
    // >8192-overlay buffer must still trigger `DisplayRowsRequired`, while
    // staying bounded on a cold endpoint index (no O(N) endpoint publication).
    eval.eval_str(
        "(progn
           (setq buffer-invisibility-spec '((magit-hide . t)))
           (let ((ov (make-overlay 1000 1020)))
             (overlay-put ov 'invisible 'magit-hide)
             (setq test-829-inv ov)))",
    )
    .unwrap();
    {
        let buf_ref = eval.buffer_manager().get(buffer).unwrap();
        assert_eq!(
            crate::neovm_bridge::RustBufferAccess::new(buf_ref)
                .forward_scroll_measurement(0, total_chars as i64),
            crate::neovm_bridge::ForwardScrollMeasurement::DisplayRowsRequired,
            "active invisible overlay must trigger DisplayRowsRequired"
        );
    }
    eval.eval_str("(delete-overlay test-829-inv)").unwrap();

    eval.eval_str(
        "(let ((ov (make-overlay 1200 1220)))
           (overlay-put ov 'display \"REPL\")
           (setq test-829-disp ov))",
    )
    .unwrap();
    {
        let buf_ref = eval.buffer_manager().get(buffer).unwrap();
        assert_eq!(
            crate::neovm_bridge::RustBufferAccess::new(buf_ref)
                .forward_scroll_measurement(0, total_chars as i64),
            crate::neovm_bridge::ForwardScrollMeasurement::DisplayRowsRequired,
            "replacing display overlay must trigger DisplayRowsRequired"
        );
    }
    eval.eval_str("(delete-overlay test-829-disp)").unwrap();

    // After deleting all invisible/display overlays, direct-key refcounts drop
    // back to 0 and the O(1) zero-owner fast path resumes immediately.
    {
        let buf_ref = eval.buffer_manager().get(buffer).unwrap();
        let (measurement, reads) = neovm_value::tagged::collection_reads::capture(|| {
            crate::neovm_bridge::RustBufferAccess::new(buf_ref)
                .forward_scroll_measurement(0, total_chars as i64)
        });
        assert_eq!(
            measurement,
            crate::neovm_bridge::ForwardScrollMeasurement::SourceLineEstimate,
        );
        let reads = reads.expect("fast path resumes with coherent certificate");
        let mut owners = 0usize;
        assert!(reads.all_dependency_bits(|_| {
            owners += 1;
            true
        }));
        assert_eq!(owners, 0);
    }
}

/// Exact classification of overlay collapse properties and GNU SCROLL_LIMIT-side
/// conservative fallback in `forward_scroll_measurement`.
#[test]
fn forward_scroll_measurement_classifies_collapse_properties_and_bounds_probes() {
    let text: String = (0..1_200)
        .map(|i| format!("line {i:04} abcdefghij\n"))
        .collect();
    let (mut eval, _frame, buffer, _window) =
        crate::engine::tests::incr_editing_frame(&text, 800, 600);
    let total_chars = eval
        .buffer_manager()
        .get(buffer)
        .unwrap()
        .total_char_end_pos()
        .get() as i64;

    // Non-replacing display, disabled invisible, and a higher-priority visible
    // overlay shadowing a lower-priority invisible overlay must all keep
    // SourceLineEstimate.
    eval.eval_str(
        "(progn
           (setq buffer-invisibility-spec '((magit-hide . t)))
           (let ((ov-nr (make-overlay 50 70)))
             (overlay-put ov-nr 'display '(raise 0.1)))
           (let ((ov-dis (make-overlay 100 120)))
             (overlay-put ov-dis 'invisible 'unrelated-tag))
           (let ((ov-lo (make-overlay 200 220))
                 (ov-hi (make-overlay 200 220)))
             (overlay-put ov-lo 'priority 1)
             (overlay-put ov-lo 'invisible 'magit-hide)
             (overlay-put ov-hi 'priority 10)
             (overlay-put ov-hi 'invisible 'unrelated-tag)))",
    )
    .unwrap();
    {
        let buf_ref = eval.buffer_manager().get(buffer).unwrap();
        assert_eq!(
            crate::neovm_bridge::RustBufferAccess::new(buf_ref)
                .forward_scroll_measurement(0, total_chars),
            crate::neovm_bridge::ForwardScrollMeasurement::SourceLineEstimate,
            "non-replacing display, disabled invisible, and shadowed invisible must stay SourceLineEstimate"
        );
    }

    // Pathological >4*SCROLL_LIMIT non-replacing display overlays must hit the
    // SCROLL_LIMIT-side probe cap and fall back conservatively to DisplayRowsRequired
    // (never truncating or scanning unboundedly).
    eval.eval_str(
        "(let ((pos 500) (i 0))
           (while (< i 500)
             (let ((ov (make-overlay pos (+ pos 5))))
               (overlay-put ov 'display '(raise 0.1)))
             (setq pos (+ pos 10) i (1+ i))))",
    )
    .unwrap();
    {
        let buf_ref = eval.buffer_manager().get(buffer).unwrap();
        assert_eq!(
            crate::neovm_bridge::RustBufferAccess::new(buf_ref)
                .forward_scroll_measurement(0, total_chars),
            crate::neovm_bridge::ForwardScrollMeasurement::DisplayRowsRequired,
            "exceeding SCROLL_LIMIT-side probe bound must fall back conservatively to DisplayRowsRequired"
        );
    }
}

/// Fresh window with a huge invisible overlay past the initial bounded span
/// must retry with `overlay_view_full = true` and still render trailing overlays.
#[test]
fn fresh_window_bounded_overlay_view_retries_full_on_large_invisible_fold() {
    let text: String = (0..4_000)
        .map(|line| format!("line {line:04} abcdefghij\n"))
        .collect();
    let (mut eval, frame, _buf_id, _window) =
        crate::engine::tests::incr_editing_frame(&text, 800, 600);
    eval.eval_str(
        "(progn
           (let ((hidden (make-overlay 10 60000)))
             (overlay-put hidden 'invisible t))
           (let ((trailing (make-overlay 60400 60401)))
             (overlay-put trailing 'face 'bold)
             (overlay-put trailing 'before-string \"FRESH-TRAILING\")))",
    )
    .unwrap();
    // Brand-new LayoutEngine (no prior retained_window_matrices entry).
    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    engine.layout_frame_rust(&mut eval, frame);
    let trace = crate::engine::tests::selected_window_layout_trace(&eval, &engine, frame);
    let body = crate::engine::tests::backend_trace_text_area_text(&trace);
    assert!(
        body.contains("FRESH-TRAILING"),
        "fresh window must retry whole-buffer overlay view when invisible fold exceeds bounded span; body={body:?}"
    );
}

/// Regression for P1-A review finding on #829: a fresh window with a bounded
/// overlay view `(0, 16384)` must never let post-layout
/// `forward_scroll_measurement` certify `SourceLineEstimate` past
/// `layout_overlay_view_end_char()`. When an active `invisible` overlay sits
/// beyond the bounded span and `point` lies past that fold under
/// `scroll-conservatively = 101`, the window must match the full-buffer
/// measured scroll (keeping lines before the fold visible) instead of
/// over-scrolling into the fold via raw source-line counting.
#[test]
fn fresh_window_bounded_overlay_view_does_not_certify_source_line_estimate_past_ceiling() {
    let mut text = String::new();
    // 50 long truncated lines (~359 chars each -> ~17,950 chars), so 24 visible
    // rows end well before the 16,384-char bounded overlay-view ceiling and the
    // fold starts strictly past 16,384.
    for i in 0..50 {
        text.push_str(&format!("head {i:02} {}\n", "a".repeat(350)));
    }
    let fold_start_1 = text.len() + 1;
    // 600 short lines (~12,000 chars) hidden by an invisible overlay beyond 16,384.
    for i in 0..600 {
        text.push_str(&format!("fold {i:04} hidden\n"));
    }
    let fold_end_1 = text.len() + 1;
    // 10 visible trailing lines after the fold.
    for i in 0..10 {
        text.push_str(&format!("tail {i:02} visible\n"));
    }
    let point_1 = text.len(); // near EOB, past the fold

    let setup = || {
        let (mut eval, frame, buffer, window) =
            crate::engine::tests::incr_editing_frame(&text, 640, 384);
        eval.eval_str(&format!(
            "(progn
               (setq truncate-lines t)
               (setq scroll-conservatively 101)
               (let ((ov (make-overlay {fold_start_1} {fold_end_1})))
                 (overlay-put ov 'invisible t))
               (goto-char {point_1}))"
        ))
        .unwrap();
        (eval, frame, buffer, window)
    };

    // (1) Direct unit check on a bounded LayoutBufferSnapshot whose overlay
    // span excludes the invisible overlay at [fold_start_1, fold_end_1].
    {
        let (eval, frame, buffer, window) = setup();
        let frame_ref = eval.frame_manager().get(frame).unwrap();
        let win_ref = frame_ref.find_window(window).unwrap();
        let buf_ref = eval.buffer_manager().get(buffer).unwrap();
        let params = crate::neovm_bridge::window_params_from_neovm(
            win_ref,
            buf_ref,
            frame_ref,
            eval.variables(),
            eval.face_table(),
            None,
            true,
            false,
            Value::T,
            Value::NIL,
            None,
        )
        .expect("leaf window params");
        let fresh_engine = crate::font::metrics::test_catalog::layout_engine();
        let span = fresh_engine
            .overlay_view_char_span_for(&params, buf_ref)
            .expect("fresh window produces bounded overlay span");
        assert!(
            span.1 < fold_start_1 - 1,
            "fixture invariant: bounded span {span:?} must stop before fold start {}",
            fold_start_1 - 1
        );
        let bounded_snapshot =
            crate::neovm_bridge::LayoutBufferSnapshot::from_buffer_for_window_with_symbols_and_source(
                buf_ref,
                eval.variables(),
                Some(span),
                Some(span),
                crate::display_property::DisplayPropertyTarget::Graphical,
                eval.symbol_mode(),
                &eval.owned_root_retainer(),
                crate::neovm_bridge::OverlaySourceMode::Captured,
            );
        assert_eq!(
            crate::neovm_bridge::RustBufferAccess::new(&bounded_snapshot)
                .forward_scroll_measurement(2_000, (point_1 - 1) as i64),
            crate::neovm_bridge::ForwardScrollMeasurement::DisplayRowsRequired,
            "bounded overlay snapshot must never certify SourceLineEstimate past layout_overlay_view_end_char"
        );
    }

    // (2) Full fresh-window layout must match a live-overlay (unbounded) layout
    // and must NOT over-scroll window-start into the hidden fold.
    let (mut eval_bounded, frame_bounded, _buf_b, win_b) = setup();
    let mut engine_bounded = crate::font::metrics::test_catalog::layout_engine();
    engine_bounded.layout_frame_rust(&mut eval_bounded, frame_bounded);
    let bounded_start = neovm_core::buffer::CharPos0::from_lisp(
        eval_bounded
            .frame_manager()
            .get(frame_bounded)
            .unwrap()
            .find_window(win_b)
            .unwrap()
            .window_start()
            .expect("window-start committed after layout"),
    )
    .get()
        + 1;

    assert!(
        bounded_start < fold_start_1,
        "fresh bounded layout over-scrolled into hidden fold: window_start={bounded_start}, fold_start={fold_start_1}"
    );
}

/// Symmetry follow-up for #829: a bounded overlay snapshot whose capture starts
/// at `view_start` must also refuse to certify `SourceLineEstimate` when
/// `forward_scroll_measurement` queries `char_from < view_start` (lower-bound
/// underflow), even when `char_to <= view_end`.
#[test]
fn bounded_overlay_view_does_not_certify_source_line_estimate_below_floor() {
    let text: String = (0..500)
        .map(|i| format!("line {i:04} abcdefghij\n"))
        .collect();
    let (mut eval, _frame, buffer, _window) =
        crate::engine::tests::incr_editing_frame(&text, 640, 384);
    // Active invisible overlay strictly BEFORE the bounded snapshot's floor.
    eval.eval_str(
        "(let ((ov (make-overlay 100 500)))
           (overlay-put ov 'invisible t))",
    )
    .unwrap();
    let buf_ref = eval.buffer_manager().get(buffer).unwrap();
    let bounded_snapshot =
        crate::neovm_bridge::LayoutBufferSnapshot::from_buffer_for_window_with_symbols_and_source(
            buf_ref,
            eval.variables(),
            Some((2_000, 6_000)),
            Some((2_000, 6_000)),
            crate::display_property::DisplayPropertyTarget::Graphical,
            eval.symbol_mode(),
            &eval.owned_root_retainer(),
            crate::neovm_bridge::OverlaySourceMode::Captured,
        );
    assert_eq!(
        crate::neovm_bridge::RustBufferAccess::new(&bounded_snapshot)
            .forward_scroll_measurement(0, 4_000),
        crate::neovm_bridge::ForwardScrollMeasurement::DisplayRowsRequired,
        "bounded overlay snapshot must return DisplayRowsRequired when char_from underflows view_query_floor"
    );
    assert!(
        crate::neovm_bridge::LayoutBufferView::layout_overlay_view_start_underflow(
            &bounded_snapshot
        ),
        "lower-bound query must also have latched layout_overlay_view_start_underflow"
    );
}

/// Regression test for Issue #702 RC1: under `OverlaySourceMode::Live`,
/// category-plist capture is bounded to the window's expected span. When a
/// large invisible fold pushes the walk past that initial span to a visible
/// overlay carrying an uncaptured `category` symbol, `CategoryCaptureMissed`
/// must discard the first attempt, retry with whole-buffer category capture,
/// and render the category's `before-string` identically.
#[test]
fn live_bounded_category_capture_retries_to_render_category_past_invisible_fold() {
    let mut text = String::from("head\n");
    let fold_start_1 = text.len() + 1;
    for i in 0..1500 {
        text.push_str(&format!("hidden-{i:04}-012345678901234567890123456789\n"));
    }
    let fold_end_1 = text.len() + 1;
    let tail_start_1 = fold_end_1;
    text.push_str("tail");
    let tail_end_1 = text.len() + 1;
    text.push('\n');
    let tail2_start_1 = text.len() + 1;
    text.push_str("tail2\n");
    let tail2_end_1 = text.len() + 1;

    let (mut eval, frame_id, _buf, _win) =
        crate::engine::tests::incr_editing_frame(&text, 640, 384);
    eval.eval_str(&format!(
        r##"(progn
             (put 'far-tail-cat 'display "CAT_VISIBLE:")
             (put 'far-str-cat 'face '(:foreground "#112233"))
             (let ((fold (make-overlay {fold_start_1} {fold_end_1})))
               (overlay-put fold 'invisible t))
             (let ((tail (make-overlay {tail_start_1} {tail_end_1})))
               (overlay-put tail 'category 'far-tail-cat))
             (let ((tail2 (make-overlay {tail2_start_1} {tail2_end_1})))
               (overlay-put tail2 'before-string
                            (propertize "S" 'category 'far-str-cat)))
             (goto-char (point-min)))"##
    ))
    .unwrap();

    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    engine.layout_frame_rust(&mut eval, frame_id);

    let trace = crate::engine::tests::selected_window_layout_trace(&eval, &engine, frame_id);
    assert!(
        trace
            .display_string_glyphs
            .iter()
            .any(|entry| entry.4.as_deref() == Some("CAT_VISIBLE:")),
        "bounded live category capture must retry with full coverage and render overlay category display past fold; got display_string_glyphs={:?}",
        trace.display_string_glyphs
    );
    let expected_fg = format!(
        "{:?}",
        neomacs_display_protocol::Color::from_pixel(0x112233)
    );
    let has_far_str_cat_fg = trace.matrix_rows.iter().any(|row| {
        row.glyph_areas[1]
            .iter()
            .any(|glyph| glyph.face.contains(&expected_fg))
    });
    assert!(
        has_far_str_cat_fg,
        "bounded live category capture must retry with full coverage and resolve nested before-string category face past fold (expected {expected_fg})"
    );
    assert_eq!(
        engine.last_layout_stats().category_capture_retries,
        1,
        "initial bounded live snapshot should retry once on CategoryCaptureMissed"
    );
}

/// Regression test: bounded live snapshots defer eager `display` /
/// `line-prefix` / `wrap-prefix` text-property scans to avoid walking dense
/// non-string display specs (such as `tabulated-list-mode`'s `(space :align-to N)`).
/// Verify that:
/// 1. A bounded `LayoutBufferSnapshot` defers capturing `display`-string
///    categories and signals `CategoryCaptureMissed` if queried directly.
/// 2. Live frame layout still renders the `display` string and its category
///    foreground on the `"REPLACED"` glyphs without leaking onto `" world"`.
#[test]
fn live_bounded_category_capture_renders_buffer_display_string_category() {
    // Buffer must exceed `overlay_view_char_span_for` (~20k chars on a 640x384
    // frame) so the initial live snapshot actually uses a bounded `category_span`
    // rather than collapsing `first == 0 && end >= total` to `None`.
    let mut text = String::from("hello world\n");
    for i in 0..1000 {
        text.push_str(&format!(
            "filler-line-{i:04}-012345678901234567890123456789\n"
        ));
    }
    let (mut eval, frame_id, _buf, _win) =
        crate::engine::tests::incr_editing_frame(&text, 640, 384);
    eval.eval_str(
        r##"(progn
             (put 'disp-str-cat 'face '(:foreground "#445566"))
             (put-text-property 1 6 'display
                                (propertize "REPLACED" 'category 'disp-str-cat))
             (goto-char (point-min)))"##,
    )
    .unwrap();

    // Verify the initial bounded snapshot genuinely defers scanning buffer
    // `display` properties and signals `CategoryCaptureMissed` on lookup.
    let bounded_snapshot = {
        let buffer = eval.buffer_manager().current_buffer().unwrap();
        crate::neovm_bridge::LayoutBufferSnapshot::from_buffer_for_window_with_symbols(
            buffer,
            eval.variables(),
            Some((0, 6)),
            Some((0, 6)),
            crate::display_property::DisplayPropertyTarget::Terminal,
            eval.symbol_mode(),
            &eval.owned_root_retainer(),
        )
    };
    assert!(
        crate::neovm_bridge::LayoutBufferView::layout_category_symbol_property(
            &bounded_snapshot,
            neovm_core::emacs_core::Value::symbol("disp-str-cat"),
            neovm_core::emacs_core::Value::symbol("face"),
        )
        .is_none(),
        "bounded snapshot should defer buffer display-string category capture"
    );
    assert_eq!(
        crate::neovm_bridge::LayoutBufferView::layout_overlay_view_unusable(
            &bounded_snapshot,
            neovm_core::buffer::CharPos0::new(6),
        ),
        Some(crate::neovm_bridge::OverlayViewUnusable::CategoryCaptureMissed),
        "looking up an uncaptured display-string category on a bounded snapshot must signal CategoryCaptureMissed"
    );

    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    engine.layout_frame_rust(&mut eval, frame_id);

    let trace = crate::engine::tests::selected_window_layout_trace(&eval, &engine, frame_id);
    assert!(
        trace
            .display_string_glyphs
            .iter()
            .any(|entry| entry.4.as_deref() == Some("REPLACED")),
        "bounded live category capture must render buffer display string; got display_string_glyphs={:?}",
        trace.display_string_glyphs
    );
    let expected_fg = format!(
        "{:?}",
        neomacs_display_protocol::Color::from_pixel(0x445566)
    );
    let row0_glyphs = &trace.matrix_rows[0].glyph_areas[1];
    let rendered_chars: Vec<(char, bool)> = row0_glyphs
        .iter()
        .filter_map(|glyph| match glyph.kind {
            crate::engine::tests::GlyphKindTrace::Char(ch) => {
                Some((ch, glyph.face.contains(&expected_fg)))
            }
            _ => None,
        })
        .collect();
    let rendered_text: String = rendered_chars.iter().map(|(ch, _)| *ch).collect();
    assert!(
        rendered_text.starts_with("REPLACED world"),
        "expected row 0 to start with 'REPLACED world', got {:?}",
        rendered_text
    );
    assert!(
        rendered_chars[..8].iter().all(|(_, has_fg)| *has_fg),
        "every glyph of 'REPLACED' must carry the category foreground {expected_fg}: {:?}",
        &rendered_chars[..8]
    );
    assert!(
        rendered_chars[8..14].iter().all(|(_, has_fg)| !*has_fg),
        "ordinary ' world' glyphs must not carry the display-string category foreground: {:?}",
        &rendered_chars[8..14]
    );
    assert_eq!(
        engine.last_layout_stats().category_capture_retries,
        0,
        "display-string face categories resolve via obarray on the live path without retrying"
    );
}
