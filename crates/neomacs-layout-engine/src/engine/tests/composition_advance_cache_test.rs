//! The retained automatic-composition advance cache must seed a full body
//! layout only while every input that decides the shaped width is unchanged,
//! and it must not retain entries for windows the accepted frame dropped
//! (N-orphan C1/C2/C3).

use super::*;

/// One fully populated cache whose validation inputs are easy to shift one at
/// a time.
fn baseline_advances() -> RetainedCompositionAdvances {
    RetainedCompositionAdvances {
        buffer_id: neovm_core::buffer::BufferId(7),
        buffer_modiff: 11,
        overlay_modified_tick: 13,
        face_change_count: 17,
        display_vars: neovm_core::window::DisplayVarFingerprint::Cached(19),
        window_display_table: neovm_core::window::DisplayVarFingerprint::Cached(0),
        body_redisplay: neovm_core::window::BodyRedisplayRevision::new(23, 29, 31),
        fontset_generation: 37,
        window_parameters_generation: 41,
        function_epoch: 43,
        char_width_bits: 8.0f32.to_bits(),
        advances: rustc_hash::FxHashMap::default(),
    }
}

#[allow(clippy::too_many_arguments)]
fn current(
    cache: &RetainedCompositionAdvances,
    buffer_id: neovm_core::buffer::BufferId,
    buffer_modiff: i64,
    overlay_modified_tick: i64,
    face_change_count: u64,
    display_vars: neovm_core::window::DisplayVarFingerprint,
    body_redisplay: neovm_core::window::BodyRedisplayRevision,
    fontset_generation: u64,
    window_parameters_generation: u64,
    char_width_bits: u32,
) -> bool {
    cache.is_current_for(
        buffer_id,
        buffer_modiff,
        overlay_modified_tick,
        face_change_count,
        display_vars,
        cache.window_display_table,
        body_redisplay,
        fontset_generation,
        window_parameters_generation,
        cache.function_epoch,
        char_width_bits,
    )
}

/// Every field of the cache key is load-bearing: moving exactly one of them
/// must reject the retained advances, including the face-remapping
/// (`display_vars`) and forced-body-redisplay (`body_redisplay`)
/// terms that a `text-scale-adjust`/`force-window-update` moves without
/// touching any buffer/face/font tick.
#[test]
fn retained_composition_advances_reject_each_moved_input() {
    let cache = baseline_advances();
    let body = cache.body_redisplay;
    let buffer = cache.buffer_id;
    let bits = cache.char_width_bits;
    let unchanged = |cache: &RetainedCompositionAdvances| {
        current(
            cache,
            buffer,
            cache.buffer_modiff,
            cache.overlay_modified_tick,
            cache.face_change_count,
            cache.display_vars,
            body,
            cache.fontset_generation,
            cache.window_parameters_generation,
            bits,
        )
    };
    assert!(unchanged(&cache), "the baseline key must accept itself");

    assert!(
        !current(
            &cache,
            buffer,
            cache.buffer_modiff + 1,
            cache.overlay_modified_tick,
            cache.face_change_count,
            cache.display_vars,
            body,
            cache.fontset_generation,
            cache.window_parameters_generation,
            bits,
        ),
        "a text/property edit must reject the retained advances"
    );
    assert!(
        !current(
            &cache,
            buffer,
            cache.buffer_modiff,
            cache.overlay_modified_tick + 1,
            cache.face_change_count,
            cache.display_vars,
            body,
            cache.fontset_generation,
            cache.window_parameters_generation,
            bits,
        ),
        "an overlay edit must reject the retained advances"
    );
    assert!(
        !current(
            &cache,
            buffer,
            cache.buffer_modiff,
            cache.overlay_modified_tick,
            cache.face_change_count + 1,
            cache.display_vars,
            body,
            cache.fontset_generation,
            cache.window_parameters_generation,
            bits,
        ),
        "a face definition change must reject the retained advances"
    );
    assert!(
        !current(
            &cache,
            buffer,
            cache.buffer_modiff,
            cache.overlay_modified_tick,
            cache.face_change_count,
            neovm_core::window::DisplayVarFingerprint::Cached(20),
            body,
            cache.fontset_generation,
            cache.window_parameters_generation,
            bits,
        ),
        "a face-remapping-alist write (text scale) must reject the retained advances"
    );
    assert!(
        !current(
            &cache,
            buffer,
            cache.buffer_modiff,
            cache.overlay_modified_tick,
            cache.face_change_count,
            neovm_core::window::DisplayVarFingerprint::Uncacheable,
            body,
            cache.fontset_generation,
            cache.window_parameters_generation,
            bits,
        ),
        "an uncacheable display-var fingerprint must fail closed and reject retained advances"
    );
    assert!(
        !cache.is_current_for(
            buffer,
            cache.buffer_modiff,
            cache.overlay_modified_tick,
            cache.face_change_count,
            cache.display_vars,
            neovm_core::window::DisplayVarFingerprint::Cached(99),
            body,
            cache.fontset_generation,
            cache.window_parameters_generation,
            cache.function_epoch,
            bits,
        ),
        "a window display-table change must reject the retained advances"
    );
    assert!(
        !cache.is_current_for(
            buffer,
            cache.buffer_modiff,
            cache.overlay_modified_tick,
            cache.face_change_count,
            cache.display_vars,
            cache.window_display_table,
            body,
            cache.fontset_generation,
            cache.window_parameters_generation,
            cache.function_epoch + 1,
            bits,
        ),
        "a function_epoch move (fset redefining composer) must reject the retained advances"
    );
    assert!(
        !current(
            &cache,
            buffer,
            cache.buffer_modiff,
            cache.overlay_modified_tick,
            cache.face_change_count,
            cache.display_vars,
            neovm_core::window::BodyRedisplayRevision::new(23, 29, 32),
            cache.fontset_generation,
            cache.window_parameters_generation,
            bits,
        ),
        "a force-window-update on the buffer must reject the retained advances"
    );
    assert!(
        !current(
            &cache,
            buffer,
            cache.buffer_modiff,
            cache.overlay_modified_tick,
            cache.face_change_count,
            cache.display_vars,
            neovm_core::window::BodyRedisplayRevision::new(23, 30, 31),
            cache.fontset_generation,
            cache.window_parameters_generation,
            bits,
        ),
        "a force-window-update on the window must reject the retained advances"
    );
    assert!(
        !current(
            &cache,
            buffer,
            cache.buffer_modiff,
            cache.overlay_modified_tick,
            cache.face_change_count,
            cache.display_vars,
            neovm_core::window::BodyRedisplayRevision::new(24, 29, 31),
            cache.fontset_generation,
            cache.window_parameters_generation,
            bits,
        ),
        "a force-window-update for all windows must reject the retained advances"
    );
    assert!(
        !current(
            &cache,
            buffer,
            cache.buffer_modiff,
            cache.overlay_modified_tick,
            cache.face_change_count,
            cache.display_vars,
            body,
            cache.fontset_generation + 1,
            cache.window_parameters_generation,
            bits,
        ),
        "a fontset change must reject the retained advances"
    );
    assert!(
        !current(
            &cache,
            buffer,
            cache.buffer_modiff,
            cache.overlay_modified_tick,
            cache.face_change_count,
            cache.display_vars,
            body,
            cache.fontset_generation,
            cache.window_parameters_generation + 1,
            bits,
        ),
        "a window face parameter change must reject the retained advances"
    );
    assert!(
        !current(
            &cache,
            buffer,
            cache.buffer_modiff,
            cache.overlay_modified_tick,
            cache.face_change_count,
            cache.display_vars,
            body,
            cache.fontset_generation,
            cache.window_parameters_generation,
            9.0f32.to_bits(),
        ),
        "a window char-width change must reject the retained advances"
    );
    assert!(
        !current(
            &cache,
            neovm_core::buffer::BufferId(8),
            cache.buffer_modiff,
            cache.overlay_modified_tick,
            cache.face_change_count,
            cache.display_vars,
            body,
            cache.fontset_generation,
            cache.window_parameters_generation,
            bits,
        ),
        "a different displayed buffer must reject the retained advances"
    );
}

/// The published map is bounded by the current snapshot's spans: a resolved
/// span the snapshot still has wins, a span this pass did not resolve keeps
/// its validated seed (a replay band must not erase a full-screen pass), and
/// anything outside the current spans is dropped.
#[test]
fn retained_advances_keep_seeded_widths_only_for_current_spans() {
    use crate::neovm_bridge::AutomaticCompositionResolution;

    let mut resolved = rustc_hash::FxHashMap::default();
    resolved.insert(
        (0usize, 2usize),
        AutomaticCompositionResolution::Accepted(7.0),
    );
    resolved.insert((20usize, 22usize), AutomaticCompositionResolution::Rejected);
    let mut seeded = rustc_hash::FxHashMap::default();
    seeded.insert(
        (0usize, 2usize),
        AutomaticCompositionResolution::Accepted(1.0),
    ); // resolution wins
    seeded.insert(
        (10usize, 14usize),
        AutomaticCompositionResolution::Accepted(3.0),
    ); // seeded, unresolved this pass
    seeded.insert(
        (40usize, 44usize),
        AutomaticCompositionResolution::Accepted(5.0),
    ); // outside the snapshot
    let spans = [(0usize, 2usize), (10usize, 14usize)];
    let retained = retained_composition_advances_for_spans(spans.into_iter(), &resolved, &seeded);
    assert_eq!(
        retained.get(&(0, 2)),
        Some(&AutomaticCompositionResolution::Accepted(7.0))
    );
    assert_eq!(
        retained.get(&(10, 14)),
        Some(&AutomaticCompositionResolution::Accepted(3.0))
    );
    assert_eq!(
        retained.get(&(20, 22)),
        Some(&AutomaticCompositionResolution::Rejected),
        "rejected resolutions from this pass must be retained"
    );
    assert_eq!(
        retained.len(),
        3,
        "stale seeded spans outside the snapshot are dropped"
    );
}

/// The accepted break drops parked advances for windows this frame no longer
/// has, so a deleted window cannot leave its shaped widths behind.
#[test]
fn retained_advance_pruning_drops_windows_the_frame_no_longer_has() {
    let mut caches = rustc_hash::FxHashMap::default();
    for id in 1..=3 {
        caches.insert(DisplayWindowId::new(id), baseline_advances());
    }
    prune_retained_composition_advances(&mut caches, |window| window.get() == 2);
    assert_eq!(caches.len(), 1);
    assert!(caches.contains_key(&DisplayWindowId::new(2)));
}

/// A real layout records the key the C1 invalidation reads, and each
/// production mutation path moves exactly the term it owns. The point-only
/// control keeps seeding: it is deliberately not part of the key because
/// GNU's matrix-row reuse survives cursor motion.
#[test]
fn composition_cache_key_tracks_real_display_inputs() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    crate::test_composition::install_rules(&mut eval);
    let buf_id = eval
        .buffer_manager()
        .current_buffer()
        .expect("current buffer")
        .id();
    eval.buffer_manager_mut()
        .get_mut(buf_id)
        .expect("buffer")
        .insert("e\u{301}b\n");
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("composition-cache-key", 640, 160, buf_id);
    let window_id = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window;
    realize_test_gui_frame(&mut eval, frame_id);
    let window = DisplayWindowId::new(window_id.0 as i64);

    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    engine.layout_frame_rust(&mut eval, frame_id);

    let key = |engine: &LayoutEngine| {
        let cache = engine
            .retained_composition_advances
            .get(&window)
            .expect("every laid-out window has a composition cache entry");
        (
            cache.buffer_modiff,
            cache.overlay_modified_tick,
            cache.face_change_count,
            cache.display_vars,
            cache.body_redisplay,
        )
    };

    let before = key(&engine);
    // `setq-local` is a Lisp macro from subr.el and this is an unbootstrapped
    // VM; `set` writes the buffer-local slot and changes the buffer's
    // per-buffer `DisplayVarFingerprint`.
    eval.eval_str("(set 'face-remapping-alist '((default (:height 2.0))))")
        .expect("face-remapping-alist is a display-affecting buffer-local");
    engine.retained_window_matrices.clear();
    engine.layout_frame_rust(&mut eval, frame_id);
    let after = key(&engine);
    assert_ne!(
        after.3, before.3,
        "a face-remapping-alist write must move display_vars fingerprint"
    );

    let before = after;
    eval.force_body_redisplay(neovm_core::window::ForcedBodyRedisplay::AllWindows);
    engine.retained_window_matrices.clear();
    engine.layout_frame_rust(&mut eval, frame_id);
    let after = key(&engine);
    assert_ne!(
        after.4, before.4,
        "force-window-update must move body_redisplay"
    );

    let before = after;
    eval.eval_str("(progn (goto-char (point-max)) (insert \"x\"))")
        .expect("edit");
    engine.retained_window_matrices.clear();
    engine.layout_frame_rust(&mut eval, frame_id);
    let after = key(&engine);
    assert_ne!(after.0, before.0, "an edit must move buffer_modiff");

    let before = after;
    eval.eval_str("(overlay-put (make-overlay 1 2) 'face 'bold)")
        .expect("overlay");
    engine.retained_window_matrices.clear();
    engine.layout_frame_rust(&mut eval, frame_id);
    let after = key(&engine);
    assert_ne!(
        after.1, before.1,
        "an overlay change must move overlay_modified_tick"
    );

    let before = after;
    eval.eval_str("(set-window-point (selected-window) 2)")
        .expect("point motion");
    engine.retained_window_matrices.clear();
    engine.layout_frame_rust(&mut eval, frame_id);
    let after = key(&engine);
    assert_eq!(
        after, before,
        "point/repaint-only motion must keep every composition input unchanged"
    );
}

#[test]
fn multi_window_display_var_fingerprint_isolates_unrelated_window_and_fails_closed() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let b1 = eval.buffer_manager().current_buffer().expect("b1").id();
    let b2 = eval.buffer_manager_mut().create_buffer("*dvf-win2*");
    eval.buffer_manager_mut()
        .get_mut(b1)
        .expect("b1")
        .insert(&"alpha beta gamma delta\n".repeat(20));
    eval.buffer_manager_mut()
        .get_mut(b2)
        .expect("b2")
        .insert(&"one two three four\n".repeat(20));
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("dvf-multi-window", 800, 400, b1);
    let w1 = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window;
    let w2 = eval
        .frame_manager_mut()
        .split_window(
            frame_id,
            w1,
            neovm_core::window::SplitDirection::Horizontal,
            b2,
            None,
            neovm_core::window::SplitPlacement::AfterTarget,
        )
        .expect("split window");
    realize_test_gui_frame(&mut eval, frame_id);

    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    engine.layout_frame_rust(&mut eval, frame_id);

    let key_for = |engine: &LayoutEngine, w: neovm_core::window::WindowId| {
        engine
            .retained_window_matrices
            .get(&DisplayWindowId::new(w.0 as i64))
            .expect("retained window matrix")
            .key
            .clone()
    };

    let prev_w1 = key_for(&engine, w1);
    let prev_w2 = key_for(&engine, w2);

    // 1. Buffer-local `truncate-lines` in b1 changes w1's fingerprint only; w2
    // stays completely still and takes the retained-row fast path.
    eval.eval_str("(set (make-local-variable 'truncate-lines) t)")
        .expect("local truncate-lines in b1");
    engine.layout_frame_rust(&mut eval, frame_id);
    let curr_w1 = key_for(&engine, w1);
    let curr_w2 = key_for(&engine, w2);
    assert!(
        crate::incremental_layout::WindowDelta::between(&prev_w1, &curr_w1).other_changed,
        "w1 must escalate when b1's truncate-lines changes"
    );
    assert!(
        crate::incremental_layout::WindowDelta::between(&prev_w2, &curr_w2).is_still(),
        "w2 on unrelated buffer b2 must stay still when b1's display var changes"
    );

    // 2. Setting an Uncacheable value in b1 (`hash-table` in
    // `face-remapping-alist`) fails closed on w1 while keeping w2 still.
    let prev_w1 = curr_w1;
    let prev_w2 = curr_w2;
    eval.eval_str("(set (make-local-variable 'face-remapping-alist) (make-hash-table))")
        .expect("uncacheable face-remapping-alist in b1");
    engine.layout_frame_rust(&mut eval, frame_id);
    let curr_w1 = key_for(&engine, w1);
    let curr_w2 = key_for(&engine, w2);
    assert!(
        matches!(
            curr_w1.display_vars,
            neovm_core::window::DisplayVarFingerprint::Uncacheable
        ),
        "b1 with hash-table face-remapping-alist must be Uncacheable"
    );
    assert!(
        crate::incremental_layout::WindowDelta::between(&prev_w1, &curr_w1).other_changed,
        "w1 with Uncacheable fingerprint must fail closed"
    );
    assert!(
        crate::incremental_layout::WindowDelta::between(&curr_w1, &curr_w1).other_changed,
        "Uncacheable must never match even itself"
    );
    assert!(
        crate::incremental_layout::WindowDelta::between(&prev_w2, &curr_w2).is_still(),
        "w2 on unrelated buffer b2 must stay still when b1 becomes Uncacheable"
    );
}

struct CompositionQueryFontHost;
impl neovm_core::emacs_core::display_host::DisplayHost for CompositionQueryFontHost {
    fn realize_gui_frame(
        &mut self,
        _request: neovm_core::emacs_core::GuiFrameHostRequest,
    ) -> Result<(), String> {
        Ok(())
    }
    fn resize_gui_frame(
        &mut self,
        _request: neovm_core::emacs_core::GuiFrameHostRequest,
    ) -> Result<(), String> {
        Ok(())
    }
    fn resolve_font_for_char(
        &mut self,
        _request: neovm_core::emacs_core::display_host::FontResolveRequest,
    ) -> Result<Option<neovm_core::emacs_core::eval::ResolvedFontMatch>, String> {
        use neomacs_display_protocol::font::{
            FontBackendKind, FontMemoryAsset, FontOutlineAsset, FontReplay, FontSlantKind,
            ResolvedFont, ResolvedFontId, ResolvedFontIdentity,
        };
        Ok(Some(neovm_core::emacs_core::eval::ResolvedFontMatch {
            font: neovm_core::emacs_core::eval::ResolvedOpenedFont {
                resolved: ResolvedFont {
                    id: ResolvedFontId(0),
                    identity: ResolvedFontIdentity::from_memory(
                        FontBackendKind::Fontconfig,
                        "test:composition-query".to_owned(),
                        0,
                        None,
                    ),
                    replay: FontReplay::Swash {
                        asset: FontOutlineAsset::Memory(
                            FontMemoryAsset::new(
                                "test:composition-query".to_owned(),
                                std::sync::Arc::new(vec![0, 1, 0, 0]),
                                0,
                            )
                            .expect("non-empty test font"),
                        ),
                    },
                    family: "Monospace".to_owned(),
                    full_name: None,
                    postscript_name: None,
                    weight: 400,
                    slant: FontSlantKind::Normal,
                    width: 5,
                    pixel_size: 14.0,
                    ascent_px: 12.0,
                    descent_px: 4.0,
                    space_advance_px: 8.0,
                    glyph_advance: Default::default(),
                    spacing: None,
                    raster_policy: neomacs_display_protocol::FaceRasterPolicy::Unmatched,
                },
                foundry: None,
                slant: neovm_core::face::FontSlant::Normal,
                metrics: neovm_core::emacs_core::eval::FontPxProbeResult {
                    pixel_size: 14,
                    height: 16,
                    ascent: 12,
                    descent: 4,
                    max_width: 8,
                    space_width: 8,
                    average_width: 8,
                },
                capability: None,
            },
            glyph_code: Some(1),
        }))
    }
}

fn setup_composition_query_fixture(
    frame_name: &str,
    line_count: usize,
    probe_line: usize,
) -> (
    neovm_core::emacs_core::Context,
    neovm_core::window::FrameId,
    neovm_core::window::WindowId,
    usize,
) {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    eval.set_display_host(Box::new(CompositionQueryFontHost));
    crate::test_composition::install_rules(&mut eval);
    // Minimal graphical `auto-compose-chars` + `save-match-data` for the
    // unbootstrapped unit context so `gstring_pixel_advance` records a
    // concrete width per composition span.
    eval.eval_str(
        "(progn
           (fset 'save-match-data
                 (cons 'macro (lambda (&rest body) (cons 'progn body))))
           (fset 'auto-compose-chars
                 (lambda (_func from to font-object string &rest _rest)
                   (let ((gs (composition-get-gstring from to font-object string)))
                     (aset gs 2 (vector 0 1 101 101 10 0 10 8 2 nil))
                     gs))))",
    )
    .expect("install auto-compose-chars");
    let buf_id = eval
        .buffer_manager()
        .current_buffer()
        .expect("current buffer")
        .id();
    let mut text = String::new();
    let mut probe_char_pos = 0usize;
    for i in 0..line_count {
        if i == probe_line {
            probe_char_pos = text.chars().count();
        }
        text.push_str(&format!(
            "Line {i:02}: cafe\u{0301} na\u{0308}ive re\u{0301}sume\u{0301} entry padding text here\n"
        ));
    }
    eval.buffer_manager_mut()
        .get_mut(buf_id)
        .expect("buffer")
        .insert(&text);
    let frame_id = eval
        .frame_manager_mut()
        .create_frame(frame_name, 800, 720, buf_id);
    let window_id = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window;
    realize_test_gui_frame(&mut eval, frame_id);
    (eval, frame_id, window_id, probe_char_pos)
}

/// GH #840 R1: a transient synchronous layout query (`vertical-motion` /
/// `next-line` `WindowLayoutQueryScope::Rows`) snapshots only a narrow band
/// around point. It must NOT evict the displayed viewport's validated
/// `RetainedCompositionAdvances`, which would otherwise force the following
/// redisplay to re-resolve every dropped composition span from scratch.
#[test]
fn narrow_synchronous_query_preserves_retained_viewport_composition_advances() {
    let (mut eval, frame_id, window_id, line_15_char_pos) =
        setup_composition_query_fixture("composition-query-preserve", 45, 15);
    let window = DisplayWindowId::new(window_id.0 as i64);

    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    engine.layout_frame_rust(&mut eval, frame_id);
    let initial_retained = engine
        .retained_composition_advances
        .get(&window)
        .expect("initial full layout must retain composition advances")
        .advances
        .len();
    assert!(
        initial_retained >= 40,
        "expected >= 40 retained composition spans across viewport, got {initial_retained}"
    );

    // Simulate `next-line` -> `vertical-motion`: a narrow 2-row synchronous
    // query starting at line 15 (past char 0..line_15_char_pos).
    engine
        .query_window_layout(
            &mut eval,
            frame_id,
            window_id,
            neovm_core::window::WindowLayoutQueryScope::Rows {
                start: neovm_core::buffer::LispCharPos1::new((line_15_char_pos + 1) as i64),
                count: std::num::NonZeroUsize::new(2).expect("non-zero"),
            },
        )
        .expect("narrow Rows query must succeed");

    let after_query_retained = engine
        .retained_composition_advances
        .get(&window)
        .expect("retained composition advances after narrow query")
        .advances
        .len();
    assert!(
        after_query_retained >= initial_retained,
        "narrow Rows query evicted viewport composition advances: {initial_retained} -> {after_query_retained}"
    );

    // The following full redisplay must hit 100% of retained spans (0 misses).
    let misses_before_redisplay = engine.composition_resolve_misses;
    engine.layout_frame_rust(&mut eval, frame_id);
    let redisplay_misses = engine.composition_resolve_misses - misses_before_redisplay;
    assert_eq!(
        redisplay_misses, 0,
        "full redisplay after narrow Rows query must not re-resolve evicted composition spans"
    );
}

#[test]
fn narrow_query_seeded_composition_advances_invalidate_on_edit_face_and_text_scale() {
    // 200 lines (~11K chars) puts line 150 well past the initial screenful
    // resolve horizon (~4.6K chars), so the narrow query genuinely resolves and
    // seeds brand-new advances into the retained set.
    let (mut eval, frame_id, window_id, line_150_char_pos) =
        setup_composition_query_fixture("composition-query-invalidate", 200, 150);
    let window = DisplayWindowId::new(window_id.0 as i64);

    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    engine.layout_frame_rust(&mut eval, frame_id);

    let run_narrow_query = |engine: &mut LayoutEngine,
                            eval: &mut neovm_core::emacs_core::Context| {
        let before_count = engine
            .retained_composition_advances
            .get(&window)
            .expect("retained advances before narrow query")
            .advances
            .len();
        engine
            .query_window_layout(
                eval,
                frame_id,
                window_id,
                neovm_core::window::WindowLayoutQueryScope::Rows {
                    start: neovm_core::buffer::LispCharPos1::new((line_150_char_pos + 1) as i64),
                    count: std::num::NonZeroUsize::new(2).expect("non-zero"),
                },
            )
            .expect("narrow Rows query must succeed");
        let after_count = engine
            .retained_composition_advances
            .get(&window)
            .expect("retained advances after narrow query")
            .advances
            .len();
        assert!(
            after_count > before_count,
            "narrow Rows query at offscreen line 150 must seed new advances: {before_count} -> {after_count}"
        );
    };

    // Row 1: buffer edit after narrow query must invalidate merged retained advances.
    run_narrow_query(&mut engine, &mut eval);
    eval.eval_str(r#"(save-excursion (goto-char (point-min)) (insert "x"))"#)
        .expect("insert x");
    let before_edit_redisplay = engine.composition_resolve_misses;
    engine.layout_frame_rust(&mut eval, frame_id);
    let edit_misses = engine.composition_resolve_misses - before_edit_redisplay;
    assert!(
        edit_misses > 0,
        "buffer edit after narrow query must re-resolve composition advances, got {edit_misses} misses"
    );

    // Steady-state follow-up must hit again.
    let before_steady = engine.composition_resolve_misses;
    engine.layout_frame_rust(&mut eval, frame_id);
    assert_eq!(
        engine.composition_resolve_misses - before_steady,
        0,
        "steady-state redisplay after edit must reuse retained composition advances"
    );

    // Row 2: face attribute change after narrow query must invalidate merged retained advances.
    run_narrow_query(&mut engine, &mut eval);
    eval.eval_str("(internal-set-lisp-face-attribute 'default :height 200 (selected-frame))")
        .expect("set default face :height 200");
    let before_face_redisplay = engine.composition_resolve_misses;
    engine.layout_frame_rust(&mut eval, frame_id);
    let face_misses = engine.composition_resolve_misses - before_face_redisplay;
    assert!(
        face_misses > 0,
        "face attribute change after narrow query must re-resolve composition advances, got {face_misses} misses"
    );

    // Row 3: text-scale / face-remapping-alist change after narrow query must invalidate merged advances.
    run_narrow_query(&mut engine, &mut eval);
    eval.eval_str("(set (make-local-variable 'face-remapping-alist) '((default (:height 1.5))))")
        .expect("set buffer-local face-remapping-alist");
    let before_scale_redisplay = engine.composition_resolve_misses;
    engine.layout_frame_rust(&mut eval, frame_id);
    let scale_misses = engine.composition_resolve_misses - before_scale_redisplay;
    assert!(
        scale_misses > 0,
        "text-scale (face-remapping-alist) change after narrow query must re-resolve composition advances, got {scale_misses} misses"
    );
}

#[test]
fn merge_query_composition_advances_evicts_distant_entries_instead_of_starving_new_spans() {
    use crate::neovm_bridge::AutomaticCompositionResolution;

    let mut retained = rustc_hash::FxHashMap::default();
    let viewport_anchor = 100usize;
    // Seed 50 hot viewport spans near `viewport_anchor` and distant spans to
    // reach the 4096 cap.
    for i in 0..50usize {
        retained.insert(
            (viewport_anchor + i * 2, viewport_anchor + i * 2 + 2),
            AutomaticCompositionResolution::Accepted(10.0),
        );
    }
    let remaining = MAX_TRANSIENT_QUERY_RETAINED_COMPOSITION_ADVANCES - retained.len();
    for i in 0..remaining {
        let pos = 200_000 + i * 2;
        retained.insert(
            (pos, pos + 2),
            AutomaticCompositionResolution::Accepted(11.0),
        );
    }
    assert_eq!(
        retained.len(),
        MAX_TRANSIENT_QUERY_RETAINED_COMPOSITION_ADVANCES
    );

    // Merging a brand-new span at 50_000 when already at capacity must evict
    // distant entries and retain BOTH the new span AND hot viewport spans.
    let mut resolved = rustc_hash::FxHashMap::default();
    resolved.insert(
        (50_000usize, 50_002usize),
        AutomaticCompositionResolution::Accepted(12.5),
    );
    merge_query_composition_advances_in_place(&mut retained, &resolved, viewport_anchor);

    assert_eq!(
        retained.get(&(50_000, 50_002)),
        Some(&AutomaticCompositionResolution::Accepted(12.5)),
        "new query span must not be starved at the 4096 cap"
    );
    assert!(
        retained.len() <= MAX_TRANSIENT_QUERY_RETAINED_COMPOSITION_ADVANCES,
        "retained map must remain bounded: len={}",
        retained.len()
    );
    for i in 0..50usize {
        assert_eq!(
            retained.get(&(viewport_anchor + i * 2, viewport_anchor + i * 2 + 2)),
            Some(&AutomaticCompositionResolution::Accepted(10.0)),
            "viewport span {i} near anchor must survive distant eviction"
        );
    }
}

#[test]
fn text_extent_foreign_buffer_check_compares_against_window_buffer_not_cache_entry() {
    let (mut eval, frame_id, window_id, _) =
        setup_composition_query_fixture("composition-foreign-buf", 10, 0);
    let window = DisplayWindowId::new(window_id.0 as i64);
    let buf_a = eval.buffer_manager().current_buffer().expect("buf_a").id();
    let buf_b = eval.buffer_manager_mut().create_buffer("*foreign-comp-b*");
    eval.buffer_manager_mut()
        .get_mut(buf_b)
        .expect("buf_b")
        .insert("cafe\u{0301} na\u{0308}ive\n");

    let mut engine = crate::font::metrics::test_catalog::layout_engine();

    // Case A: window displays `buf_a` with NO cached entry yet. Running
    // `TextExtent` on foreign `buf_b` must NOT pollute `window`'s cache slot.
    assert!(engine.retained_composition_advances.get(&window).is_none());
    let text_extent_b = neovm_core::window::WindowLayoutQueryScope::TextExtent {
        buffer: buf_b,
        start: neovm_core::buffer::LispCharPos1::new(1),
        end: neovm_core::buffer::LispCharPos1::new(12),
        width: None,
        height: None,
    };
    engine
        .query_window_layout(&mut eval, frame_id, window_id, text_extent_b)
        .expect("foreign TextExtent query must succeed");
    assert!(
        engine.retained_composition_advances.get(&window).is_none(),
        "foreign TextExtent on empty window cache must not pollute window slot with foreign buffer"
    );

    // Case B: lay out `buf_a` so cache holds `buf_a`, then switch the window to
    // display `buf_b`. Now `TextExtent` on `buf_b` IS the window's own buffer
    // and must replace the stale `buf_a` cache entry rather than preserving it.
    engine.layout_frame_rust(&mut eval, frame_id);
    assert_eq!(
        engine
            .retained_composition_advances
            .get(&window)
            .map(|c| c.buffer_id),
        Some(buf_a)
    );
    eval.eval_str("(set-window-buffer nil \"*foreign-comp-b*\")")
        .expect("switch window buffer to buf_b");
    engine
        .query_window_layout(&mut eval, frame_id, window_id, text_extent_b)
        .expect("own-buffer TextExtent query must succeed");
    assert_eq!(
        engine
            .retained_composition_advances
            .get(&window)
            .map(|c| c.buffer_id),
        Some(buf_b),
        "TextExtent on the window's newly displayed buffer must update the stale prior-buffer cache"
    );
}

/// GH #840 Wave 3 (W3-4): A `CursorOnlyReplay` reuses the retained body rows
/// verbatim without walking a single buffer character. It must NOT scan the
/// buffer/overlays for `category` plists, resolve automatic composition
/// advances, or scan text properties/overlays for `display (when ...)` sites
/// when the prior frame already proved `DisplayWhenRecord::NoSites` and no
/// property/overlay/display-var input changed.
#[test]
fn cursor_only_replay_skips_category_composition_and_no_sites_display_when_scans() {
    use std::sync::atomic::Ordering;

    let (mut eval, frame_id, window_id, _) =
        setup_composition_query_fixture("cursor-only-skip-scans", 25, 0);
    let window = DisplayWindowId::new(window_id.0 as i64);
    let mut engine = crate::font::metrics::test_catalog::layout_engine();

    // First pass: full layout establishes retained matrix, composition cache,
    // and `DisplayWhenRecord::NoSites`.
    engine.layout_frame_rust(&mut eval, frame_id);
    activate_last_engine_presentation(&mut eval, &engine, frame_id);

    // Move point down 5 lines inside the visible viewport; each frame must
    // take `CursorOnlyReplay` on `window` and perform ZERO category plist
    // scans, ZERO composition advance resolutions, and ZERO display-when scans
    // for the replayed window. (The minibuffer may run its own layout if not
    // skipped, so check deltas across cursor-only moves on the selected window.)
    crate::neovm_bridge::CATEGORY_PLIST_SCANS.store(0, Ordering::Relaxed);
    crate::display_when::DISPLAY_WHEN_SCANS.store(0, Ordering::Relaxed);
    crate::buffer_source::window_source::WINDOW_SOURCE_READ_CALLS.store(0, Ordering::Relaxed);
    engine.composition_resolve_calls = 0;

    for _ in 0..5 {
        eval.eval_str("(progn (forward-line 1) (set-window-point nil (point)))")
            .expect("move point down one line");
        engine.layout_frame_rust(&mut eval, frame_id);
        activate_last_engine_presentation(&mut eval, &engine, frame_id);
        assert!(
            engine.verbatim_body_replays.contains_key(&window),
            "point-only move inside viewport must take CursorOnlyReplay"
        );
    }

    assert_eq!(
        engine.composition_resolve_calls, 0,
        "CursorOnlyReplay must not run automatic-composition advance resolution"
    );
    assert_eq!(
        crate::neovm_bridge::CATEGORY_PLIST_SCANS.load(Ordering::Relaxed),
        0,
        "CursorOnlyReplay must not scan buffer/overlays for category plists"
    );
    assert_eq!(
        crate::display_when::DISPLAY_WHEN_SCANS.load(Ordering::Relaxed),
        0,
        "CursorOnlyReplay with unchanged DisplayWhenRecord::NoSites must not scan for display-when sites"
    );
    assert_eq!(
        crate::buffer_source::window_source::WINDOW_SOURCE_READ_CALLS.load(Ordering::Relaxed),
        0,
        "CursorOnlyReplay must not scan preserved newlines or copy buffer text via read_resolved_into"
    );

    // Invalidation check: adding a `display (when ...)` text property MUST
    // invalidate `NoSites` and run the display-when scan + evaluation.
    eval.eval_str(
        "(progn
           (defvar w34-when-ran 0)
           (put-text-property 1 5 'display '(when (progn (setq w34-when-ran (1+ w34-when-ran)) t) . \"REPL\")))",
    )
    .expect("install display-when property");
    engine.layout_frame_rust(&mut eval, frame_id);
    activate_last_engine_presentation(&mut eval, &engine, frame_id);
    assert!(
        crate::display_when::DISPLAY_WHEN_SCANS.load(Ordering::Relaxed) >= 1,
        "adding a display-when property must re-scan for display-when sites"
    );
    assert!(
        eval.eval_str("w34-when-ran")
            .expect("read counter")
            .as_fixnum()
            .unwrap_or(0)
            >= 1,
        "newly added display-when form must be evaluated"
    );
}

/// GH #840 Wave 3 (W3-5): On steady-state `CursorOnlyReplay` frames, body rows
/// are reused verbatim, so `realize_frame_fonts` must hit the cached body font
/// realization instead of re-scanning all ~30 body rows per frame while
/// producing bit-for-bit identical `fonts`, `char_fonts`, and `shaped_clusters`.
#[test]
fn cursor_only_replay_reuses_cached_body_font_realization_bit_for_bit() {
    use std::sync::atomic::Ordering;

    let (mut eval, frame_id, window_id, _) =
        setup_composition_query_fixture("cursor-only-body-fonts", 25, 0);
    let window = DisplayWindowId::new(window_id.0 as i64);
    let mut engine = crate::font::metrics::test_catalog::layout_engine();

    // Cold pass builds the retained matrix and populates the body font cache.
    engine.layout_frame_rust(&mut eval, frame_id);
    activate_last_engine_presentation(&mut eval, &engine, frame_id);

    crate::font::metrics::REALIZE_FRAME_CHAR_FONT_ROWS_SCANNED.store(0, Ordering::Relaxed);
    for _ in 0..5 {
        eval.eval_str("(progn (forward-line 1) (set-window-point nil (point)))")
            .expect("move point down one line");
        engine.layout_frame_rust(&mut eval, frame_id);
        activate_last_engine_presentation(&mut eval, &engine, frame_id);
        assert!(
            engine.verbatim_body_replays.contains_key(&window),
            "point-only move inside viewport must take CursorOnlyReplay"
        );
    }

    let scanned =
        crate::font::metrics::REALIZE_FRAME_CHAR_FONT_ROWS_SCANNED.load(Ordering::Relaxed);
    // With 25 body rows x 5 frames, uncached scanning visits >100 rows.
    // With body font realization cached, only chrome + uncached minibuffer rows
    // (<= 3 per frame = <= 15 total) should be scanned.
    assert!(
        scanned <= 15,
        "CursorOnlyReplay must not re-scan retained body rows in realize_frame_char_fonts (scanned {scanned} rows across 5 frames)"
    );

    // Bit-for-bit parity check against a fresh uncached realize_frame_fonts pass
    // on the exact same final FrameDisplayState.
    let cached_state = engine
        .last_frame_display_state
        .as_ref()
        .expect("sealed frame state")
        .state()
        .clone();
    let mut uncached_state = cached_state.clone();
    uncached_state.fonts.clear();
    uncached_state.char_fonts.clear();
    uncached_state.shaped_clusters.clear();
    for face in uncached_state.faces.values_mut() {
        face.default_resolved_font_id = None;
    }
    crate::font::metrics::realize_frame_fonts(&mut uncached_state, engine.test_frame_fonts());
    assert_eq!(
        cached_state.fonts, uncached_state.fonts,
        "fonts must match uncached realize_frame_fonts bit-for-bit"
    );
    assert_eq!(
        cached_state.char_fonts, uncached_state.char_fonts,
        "char_fonts must match uncached realize_frame_fonts bit-for-bit"
    );
    assert_eq!(
        cached_state.shaped_clusters, uncached_state.shaped_clusters,
        "shaped_clusters must match uncached realize_frame_fonts bit-for-bit"
    );
}

/// GH #840 Wave 3 (W3-7): On steady-state `CursorOnlyReplay` frames:
/// 1. `RetainedWindowKey::from_params` must not be recomputed redundantly across
///    Phase A replay classification, Phase B window 0, and unchanged
///    `CursorOnlyReplay` `layout_window_rust` (<= 3 builds/frame instead of 7).
/// 2. Unchanged GUI menu-bar headings must reuse the cached shaped
///    `MenuBarContent` instead of calling HarfBuzz shaping every frame.
#[test]
fn cursor_only_replay_dedupes_retained_key_builds_and_caches_menu_bar_shapes() {
    use std::sync::atomic::Ordering;

    let (mut eval, frame_id, window_id, _) =
        setup_composition_query_fixture("cursor-only-key-menu", 25, 0);
    eval.eval_str(
        "(progn
           (modify-frame-parameters nil '((menu-bar-lines . 1)))
           (setq menu-bar-mode t)
           (let ((map (make-sparse-keymap)))
             (define-key map [menu-bar file] '(\"File\" . ignore))
             (define-key map [menu-bar edit] '(\"Edit\" . ignore))
             (use-local-map map)))",
    )
    .expect("enable menu bar with two headings");
    let window = DisplayWindowId::new(window_id.0 as i64);
    let mut engine = crate::font::metrics::test_catalog::layout_engine();

    // Cold pass builds retained matrix and caches GUI menu-bar layout.
    engine.layout_frame_rust(&mut eval, frame_id);
    activate_last_engine_presentation(&mut eval, &engine, frame_id);

    crate::incremental_layout::RETAINED_WINDOW_KEY_BUILDS.store(0, Ordering::Relaxed);
    crate::gui_chrome::GUI_MENU_HEADING_SHAPES.store(0, Ordering::Relaxed);

    for _ in 0..5 {
        eval.eval_str("(progn (forward-line 1) (set-window-point nil (point)))")
            .expect("move point down one line");
        engine.layout_frame_rust(&mut eval, frame_id);
        activate_last_engine_presentation(&mut eval, &engine, frame_id);
        assert!(
            engine.verbatim_body_replays.contains_key(&window),
            "point-only move inside viewport must take CursorOnlyReplay"
        );
    }

    let key_builds = crate::incremental_layout::RETAINED_WINDOW_KEY_BUILDS.load(Ordering::Relaxed);
    let menu_shapes = crate::gui_chrome::GUI_MENU_HEADING_SHAPES.load(Ordering::Relaxed);
    assert!(
        key_builds <= 15,
        "CursorOnlyReplay should build RetainedWindowKey at most 3x/frame (got {key_builds} across 5 frames)"
    );
    assert_eq!(
        menu_shapes, 0,
        "unchanged GUI menu-bar headings must hit cache instead of re-shaping every frame (shaped {menu_shapes})"
    );

    // Same invariant when compact-bar-mode is active (default Neomacs GUI bar):
    eval.eval_str(
        "(progn
           (setq compact-bar-mode t)
           (modify-frame-parameters nil '((menu-bar-lines . 1) (tool-bar-lines . 1) (compact-bar-lines . 1))))",
    )
    .expect("enable compact bar");
    if let Some(frame) = eval.frame_manager_mut().get_mut(frame_id) {
        frame.menu_bar_height = 0;
        frame.tool_bar_height = 0;
        frame.compact_bar_height = 28;
    }
    engine.layout_frame_rust(&mut eval, frame_id);
    activate_last_engine_presentation(&mut eval, &engine, frame_id);

    crate::gui_chrome::GUI_MENU_HEADING_SHAPES.store(0, Ordering::Relaxed);
    for _ in 0..5 {
        eval.eval_str("(progn (forward-line 1) (set-window-point nil (point)))")
            .expect("move point down one line in compact bar mode");
        engine.layout_frame_rust(&mut eval, frame_id);
        activate_last_engine_presentation(&mut eval, &engine, frame_id);
        assert!(
            engine.verbatim_body_replays.contains_key(&window),
            "point-only move inside viewport must take CursorOnlyReplay in compact bar mode"
        );
    }
    let compact_shapes = crate::gui_chrome::GUI_MENU_HEADING_SHAPES.load(Ordering::Relaxed);
    assert_eq!(
        compact_shapes, 0,
        "unchanged compact-bar headings must hit cache instead of re-shaping every frame (shaped {compact_shapes})"
    );
}

/// GH #840 Wave 5: Normal redisplay scrolls merge newly resolved viewport spans
/// into the validated per-window `retained_composition_advances` map in place
/// (bounded at 4,096 with farthest-from-viewport eviction) instead of dropping
/// off-snapshot spans, so scrolling down and back up reuses validated widths
/// with zero composition misses while buffer edits and face remapping still
/// invalidate immediately.
#[test]
fn normal_redisplay_scroll_retains_validated_advances_across_revisits_and_invalidates_on_edit() {
    let (mut eval, frame_id, window_id, _) =
        setup_composition_query_fixture("wave5-scroll-retain", 120, 0);
    let mut engine = crate::font::metrics::test_catalog::layout_engine();

    // Pass 1: top of buffer (line 1).
    engine.layout_frame_rust(&mut eval, frame_id);
    activate_last_engine_presentation(&mut eval, &engine, frame_id);

    // Scroll far down past the initial snapshot window so off-snapshot spans
    // would previously have been discarded.
    eval.eval_str(
        "(progn
           (goto-char (point-min))
           (forward-line 80)
           (set-window-start (selected-window) (point))
           (set-window-point (selected-window) (point)))",
    )
    .expect("scroll down to line 81");
    engine.layout_frame_rust(&mut eval, frame_id);
    activate_last_engine_presentation(&mut eval, &engine, frame_id);

    // Scroll back to top of buffer: every span on lines 1..20 must hit the
    // retained validated cache with ZERO misses.
    engine.composition_resolve_misses = 0;
    eval.eval_str(
        "(progn
           (goto-char (point-min))
           (set-window-start (selected-window) (point-min))
           (set-window-point (selected-window) (point-min)))",
    )
    .expect("scroll back to top");
    engine.layout_frame_rust(&mut eval, frame_id);
    activate_last_engine_presentation(&mut eval, &engine, frame_id);
    assert_eq!(
        engine.composition_resolve_misses, 0,
        "revisiting validated scrolled-past lines must reuse retained composition advances with 0 misses"
    );

    // Editing the buffer MUST invalidate the retained advances and re-resolve.
    engine.composition_resolve_misses = 0;
    eval.eval_str("(save-excursion (goto-char (point-max)) (insert \"x\"))")
        .expect("edit buffer");
    engine.layout_frame_rust(&mut eval, frame_id);
    activate_last_engine_presentation(&mut eval, &engine, frame_id);
    assert!(
        engine.composition_resolve_misses > 0,
        "buffer edit must invalidate retained composition advances across scrolls"
    );
    let _ = window_id;
}

/// GH #840 Wave 5: Single-pass line-batched automatic composition resolution
/// must produce the exact same resolved advances as per-target
/// `find-composition-internal` on lines containing multiple combining spans,
/// stored `composition` properties, and non-composable control characters.
#[test]
fn batched_line_composition_resolution_matches_per_target_find_composition_internal() {
    use neovm_core::emacs_core::edit_host::EditHost;

    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    crate::test_composition::install_rules(&mut eval);
    let buf_id = eval
        .buffer_manager()
        .current_buffer()
        .expect("current buffer")
        .id();
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("wave5-batch-parity", 640, 240, buf_id);
    let window = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window;

    // Line 1: 4 automatic compositions on one line.
    // Line 2: automatic composition + stored `composition` property + another automatic composition.
    // Line 3: automatic composition + control char (\x01, non-composable) + automatic composition.
    eval.eval_str(
        "(progn
           (erase-buffer)
           (insert \"cafe\u{0301} e\u{0301}lan re\u{0301}sume\u{0301}\\n\")
           (insert \"cafe\u{0301} stored e\u{0301}lan\\n\")
           (insert \"cafe\u{0301}\u{0001}e\u{0301}lan\\n\")
           (goto-char (point-min))
           (search-forward \"stored\")
           (compose-region-internal (match-beginning 0) (match-end 0) \"S\")
           (goto-char (point-min)))",
    )
    .expect("seed parity buffer");

    let table = eval.visible_variable_value_or_nil("composition-function-table");
    let (spans, text_len) = {
        let buf = eval.buffer_manager().get(buf_id).expect("buffer");
        let text = buf.buffer_string();
        let spans =
            neovm_core::emacs_core::composite::automatic_composition_spans(buf, table, &text);
        (spans, text.chars().count())
    };
    assert!(
        spans.len() >= 7,
        "expected >= 7 automatic composition spans across 3 lines, got {} (len={text_len})",
        spans.len()
    );
    let targets: Vec<usize> = spans.iter().map(|s| s.start()).collect();

    // Baseline: per-target `find-composition-internal`.
    let mut expected: Vec<(usize, Value)> = Vec::new();
    let _ = eval.with_current_buffer_scope(buf_id, |eval| {
        for &start in &targets {
            let pos = Value::fixnum(start as i64 + 1);
            if let Ok(result) = neovm_core::emacs_core::composite::find_composition_internal(
                eval,
                &[pos, Value::NIL, Value::NIL, Value::NIL],
            ) && result.is_cons()
                && result.cons_car().as_int() == Some(start as i64 + 1)
            {
                let rest = result.cons_cdr();
                if rest.is_cons() {
                    let gstring = rest.cons_cdr().cons_car();
                    if gstring.is_vector() {
                        let gstring = eval.composition_gstring_put_cache(gstring);
                        expected.push((start, gstring));
                    }
                }
            }
        }
        Ok(Value::NIL)
    });

    // Batched: `resolve_automatic_composition_gstrings_in_buffer` inside one
    // composition font pass.
    let mut actual: Vec<(usize, Value)> = Vec::new();
    let _ = eval.with_current_buffer_scope(buf_id, |eval| {
        let mut pass = neovm_core::emacs_core::font::composition_font_pass(window);
        neovm_core::emacs_core::composite::resolve_automatic_composition_gstrings_in_buffer(
            eval,
            &mut pass,
            &targets,
            |eval, start, gstring| {
                let gstring = eval.composition_gstring_put_cache(gstring);
                actual.push((start, gstring));
            },
        );
        Ok(Value::NIL)
    });

    assert_eq!(
        actual.len(),
        expected.len(),
        "batched resolver must resolve the exact same count of spans as per-target find-composition-internal"
    );
    for ((act_start, act_gs), (exp_start, exp_gs)) in actual.iter().zip(expected.iter()) {
        assert_eq!(act_start, exp_start, "matched span start must match");
        assert!(
            neovm_core::emacs_core::value::equal_value(act_gs, exp_gs, 0),
            "resolved gstring at {act_start} must be `equal` to per-target find-composition-internal"
        );
    }
}

/// Text of another coding system decoded as UTF-8 (GitHub issue 1700): raw
/// bytes, and marks where two of its bytes happen to be one. The batch must end
/// and agree with `find-composition-internal` at every position, also at a raw
/// byte, at a newline and on an empty line.
#[test]
fn batched_resolver_agrees_at_every_position_of_a_buffer_with_raw_bytes() {
    let (mut eval, _frame_id, window, _) =
        setup_composition_query_fixture("composition-raw-bytes", 0, 0);
    eval.eval_str(
        "(let ((raw (string-to-multibyte (unibyte-string #xD4 #xDD))))
           (erase-buffer)
           (insert raw \"\u{0363}\u{0301}abc cafe\u{0301} \" raw \"e\u{0301}\n\n\")
           (insert \"\u{0301}x\n\u{0301}\n\" raw \"\ne\u{0301}\" raw))",
    )
    .expect("seed raw bytes");
    let len = eval
        .buffer_manager()
        .current_buffer()
        .expect("current buffer")
        .point_max_char_pos()
        .get();
    let targets: Vec<usize> = (0..len).collect();
    let mut expected = Vec::new();
    for &start in &targets {
        let position = Value::fixnum(start as i64 + 1);
        let found = neovm_core::emacs_core::composite::find_composition_internal(
            &mut eval,
            &[position, Value::NIL, Value::NIL, Value::NIL],
        )
        .expect("find-composition-internal");
        if found.is_cons() && found.cons_car() == position {
            expected.push(start);
        }
    }
    assert!(expected.len() >= 4, "too few compositions: {expected:?}");

    let mut actual = Vec::new();
    let mut pass = neovm_core::emacs_core::font::composition_font_pass(window);
    neovm_core::emacs_core::composite::resolve_automatic_composition_gstrings_in_buffer(
        &mut eval,
        &mut pass,
        &targets,
        |_, start, _| actual.push(start),
    );
    assert_eq!(actual, expected);
}

/// GNU's display code composes for the window it lays out (`it->w`), also when
/// that window shows another buffer: `buffer-text-pixel-size`, and through it
/// `string-pixel-width`, measures a hidden buffer.
#[test]
fn hidden_buffer_is_measured_with_its_compositions() {
    let (mut eval, frame_id, window_id, _) =
        setup_composition_query_fixture("composition-hidden-buf", 1, 0);
    let hidden = eval.buffer_manager_mut().create_buffer("*hidden-comp*");
    eval.buffer_manager_mut()
        .get_mut(hidden)
        .expect("hidden buffer")
        .insert("e\u{0301}e\u{0301}e\u{0301}\n");
    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    let mut width = |eval: &mut neovm_core::emacs_core::Context| {
        engine
            .query_window_layout(
                eval,
                frame_id,
                window_id,
                neovm_core::window::WindowLayoutQueryScope::TextExtent {
                    buffer: hidden,
                    start: neovm_core::buffer::LispCharPos1::new(1),
                    end: neovm_core::buffer::LispCharPos1::new(7),
                    width: None,
                    height: None,
                },
            )
            .expect("TextExtent query")
            .geometry()
            .expect("geometry")
            .rows[0]
            .end_x
    };
    // The fixture's composer gives every gstring a width of 10.
    assert_eq!(width(&mut eval), 30, "hidden buffer");
    eval.eval_str("(set-window-buffer nil \"*hidden-comp*\")")
        .expect("display the buffer");
    assert_eq!(width(&mut eval), 30, "displayed buffer");
}

/// The window laid out need not be on the selected frame either.
#[test]
fn compositions_resolve_in_a_window_of_an_unselected_frame() {
    use crate::neovm_bridge::AutomaticCompositionResolution;

    let (mut eval, _, _, _) = setup_composition_query_fixture("composition-selected", 1, 0);
    let other_buffer = eval.buffer_manager_mut().create_buffer("*other-frame*");
    eval.buffer_manager_mut()
        .get_mut(other_buffer)
        .expect("other buffer")
        .insert("e\u{0301}\n");
    let selected = eval.frame_manager().selected_frame().expect("selected").id;
    let other =
        eval.frame_manager_mut()
            .create_frame("composition-unselected", 640, 240, other_buffer);
    realize_test_gui_frame(&mut eval, other);
    assert!(eval.frame_manager_mut().select_frame(selected));
    let window = eval
        .frame_manager()
        .get(other)
        .expect("other frame")
        .selected_window;
    let mut engine = crate::font::metrics::test_catalog::layout_engine();
    engine.layout_frame_rust(&mut eval, other);
    assert_eq!(
        engine
            .retained_composition_advances
            .get(&DisplayWindowId::new(window.0 as i64))
            .and_then(|retained| retained.advances.get(&(0, 2))),
        Some(&AutomaticCompositionResolution::Accepted(10.0))
    );
}

#[test]
fn rejected_auto_composition_candidate_is_pruned_and_preserves_face_boundary() {
    use crate::neovm_bridge::AutomaticCompositionResolution;

    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    eval.set_display_host(Box::new(CompositionQueryFontHost));
    eval.eval_str(
        "(progn
           (defvar test-lambda-composer-calls 0)
           (defvar test-named-composer-calls 0)
           (defvar test-redefined-composer-calls 0)
           (fset 'test-reject-auto-composer
                 (lambda (&rest _args)
                   (setq test-named-composer-calls (1+ test-named-composer-calls))
                   nil))
           (erase-buffer)
           (insert \"xy\\n\")
           (put-text-property 2 3 'face 'bold)
           (set (make-local-variable 'auto-composition-mode) t)
           (set (make-local-variable 'auto-composition-function)
                (lambda (&rest _args)
                  (setq test-lambda-composer-calls (1+ test-lambda-composer-calls))
                  nil))
           (let ((tbl (make-char-table 'composition-function-table)))
             (set-char-table-range tbl ?x (list (vector \"xy\" 0 'compose-gstring-for-graphic)))
             (set (make-local-variable 'composition-function-table) tbl))
           (goto-char (point-min)))",
    )
    .expect("seed rejected custom auto-composition buffer");

    let buf_id = eval
        .buffer_manager()
        .current_buffer()
        .expect("current buffer")
        .id();
    let frame_id =
        eval.frame_manager_mut()
            .create_frame("rejected-auto-comp-face-boundary", 640, 240, buf_id);
    let win_id = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window;
    let display_win = DisplayWindowId::new(win_id.0 as i64);
    realize_test_gui_frame(&mut eval, frame_id);

    let mut engine = crate::font::metrics::test_catalog::layout_engine();

    let assert_distinct_xy_faces = |engine: &LayoutEngine| {
        let matrix = engine
            .retained_window_matrices
            .get(&display_win)
            .expect("retained window matrix");
        let first_row = matrix.matrix.rows.first().expect("first laid-out row");
        let glyphs: Vec<(char, FaceId)> = first_row.glyphs
            [neomacs_display_protocol::glyph_matrix::GlyphArea::Text as usize]
            .iter()
            .filter_map(|g| match &g.glyph_type {
                neomacs_display_protocol::glyph_matrix::GlyphType::Char { ch } => {
                    Some((*ch, g.face_id))
                }
                neomacs_display_protocol::glyph_matrix::GlyphType::Composite { text }
                | neomacs_display_protocol::glyph_matrix::GlyphType::AutomaticComposite {
                    text,
                    ..
                } => text.chars().next().map(|ch| (ch, g.face_id)),
                _ => None,
            })
            .collect();
        let x_face = glyphs
            .iter()
            .find(|(ch, _)| *ch == 'x')
            .map(|(_, face)| *face)
            .expect("row must contain 'x'");
        let y_face = glyphs
            .iter()
            .find(|(ch, _)| *ch == 'y')
            .map(|(_, face)| *face)
            .expect(
                "row must contain 'y' as its own glyph, not swallowed into rejected composition",
            );
        assert_ne!(
            x_face, y_face,
            "rejected automatic composition candidate must be pruned so 'y' keeps its bold face (glyphs={glyphs:?})"
        );
    };

    // 1. Cold pass with rejecting lambda closure must actually invoke the
    //    composer for the captured ASCII "xy" span and preserve distinct faces.
    engine.layout_frame_rust(&mut eval, frame_id);
    assert_distinct_xy_faces(&engine);
    let lambda_calls = eval
        .eval_str("test-lambda-composer-calls")
        .expect("read lambda call counter")
        .as_int()
        .expect("int");
    assert!(
        lambda_calls > 0,
        "cold pass must invoke lambda auto-composition-function on captured xy span, got {lambda_calls}"
    );
    assert_eq!(
        engine
            .retained_composition_advances
            .get(&display_win)
            .and_then(|retained| retained.advances.get(&(0, 2))),
        Some(&AutomaticCompositionResolution::Rejected),
        "retained map must record Rejected for the captured (0, 2) xy span"
    );

    // 2. Cold pass with named rejecting composer invokes it, caches Rejected,
    //    and preserves distinct faces.
    eval.eval_str(
        "(set (make-local-variable 'auto-composition-function) 'test-reject-auto-composer)",
    )
    .expect("switch to named rejecting composer");
    engine.retained_window_matrices.clear();
    engine.layout_frame_rust(&mut eval, frame_id);
    assert_distinct_xy_faces(&engine);
    let named_calls_after_cold = eval
        .eval_str("test-named-composer-calls")
        .expect("read named call counter")
        .as_int()
        .expect("int");
    assert!(
        named_calls_after_cold > 0,
        "cold pass must invoke named auto-composition-function on captured xy span"
    );
    assert_eq!(
        engine
            .retained_composition_advances
            .get(&display_win)
            .and_then(|retained| retained.advances.get(&(0, 2))),
        Some(&AutomaticCompositionResolution::Rejected),
        "retained map must record Rejected for named composer on (0, 2)"
    );

    // 3. Unchanged frame with the same named composer reuses the retained
    //    rejection without re-invoking the Lisp composer.
    let misses_before = engine.composition_resolve_misses;
    engine.retained_window_matrices.clear();
    engine.layout_frame_rust(&mut eval, frame_id);
    assert_distinct_xy_faces(&engine);
    assert_eq!(
        engine.composition_resolve_misses, misses_before,
        "retained rejection must avoid re-running auto-composition-function on unchanged frame"
    );
    let named_calls_after_cached = eval
        .eval_str("test-named-composer-calls")
        .expect("read named call counter after cached pass")
        .as_int()
        .expect("int");
    assert_eq!(
        named_calls_after_cached, named_calls_after_cold,
        "cached rejection must not invoke the named composer again"
    );

    // 4. Redefining the named composer via `fset` bumps `function_epoch` and
    //    invalidates the retained rejection so the new definition runs.
    eval.eval_str(
        "(fset 'test-reject-auto-composer
               (lambda (&rest _args)
                 (setq test-redefined-composer-calls (1+ test-redefined-composer-calls))
                 nil))",
    )
    .expect("redefine named composer via fset");
    engine.retained_window_matrices.clear();
    engine.layout_frame_rust(&mut eval, frame_id);
    assert_distinct_xy_faces(&engine);
    let redefined_calls = eval
        .eval_str("test-redefined-composer-calls")
        .expect("read redefined call counter")
        .as_int()
        .expect("int");
    assert!(
        redefined_calls > 0,
        "fset redefining the named composer must invalidate retained rejection and invoke the new function"
    );
}
