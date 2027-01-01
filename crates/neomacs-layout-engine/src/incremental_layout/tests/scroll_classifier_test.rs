use super::*;
use neomacs_display_protocol::frame_glyphs::GlyphRowRole;
use neovm_core::window::{ScrollMargin, WindowDisplaySnapshot, WindowId};

fn synthetic_key(window_start: i64, point: i64) -> RetainedWindowKey {
    RetainedWindowKey {
        fontset_generation: 1,
        prefixes: Default::default(),
        invisibility: Default::default(),
        char_table_revision: Default::default(),
        symbol_property_revision: Default::default(),
        display_table: Default::default(),
        media_generation: 0,
        body_redisplay: Default::default(),
        buffer_id: 1,
        window_start,
        point,
        display_line_numbers: DisplayLineNumbersMode::Off,
        buffer_begv: 0,
        buffer_size: 1000,
        partition: WindowPartitionSignature::from_regions(
            neovm_core::window::PresentedWindowRegions {
                outer: Rect::new(0.0, 0.0, 800.0, 616.0),
                text_body: Rect::new(0.0, 0.0, 800.0, 600.0),
                mode_line: Some(Rect::new(0.0, 600.0, 800.0, 16.0)),
                ..Default::default()
            },
        ),
        hscroll: 0,
        vscroll: VscrollMode::ZERO_GUI,
        wrap_mode: LineWrapMode::Truncate,
        word_wrap: false,
        word_wrap_policy: Default::default(),
        bidi_paragraph_directions: Default::default(),
        tab_width: 8,
        char_width: 8.0,
        char_height: 16.0,
        smallest_opened_font_height: Some(16),
        glyph_matrix_row_scale: std::num::NonZeroU32::MIN,
        glyph_matrix_rows: None,
        font_pixel_size: 16.0,
        extra_line_spacing: 0.0,
        overline_margin: crate::types::OverlineMargin::GNU_DEFAULT,
        default_line_pixel_height: 16,
        selective_display: 0,
        selected: true,
        scroll_margin: Default::default(),
        viewport_rows: 5,
        cursor_role: crate::types::WindowCursorRole::Active,
        cursor_kind: neomacs_display_protocol::frame_glyphs::CursorKind::FilledBox,
        cursor_bar_width: neomacs_display_protocol::cursor::CursorBarWidth::TWO,
        cursor_follow_glyph: false,
        show_trailing_whitespace: false,
        trailing_ws_bg: 0,
        nobreak_char_display: NobreakDisplayMode::Literal,
        glyphless_char_fg: 0,
        indicate_empty_lines: 0,
        line_prefix: Vec::new(),
        wrap_prefix: Vec::new(),
        is_multibyte: true,
        chars_modified_tick: 5,
        props_modified_tick: 5,
        overlay_modified_tick: 5,
        overlay_digest: 0x51_9e_5a_11,
        face_overlay_coverage: Default::default(),
        overlay_arrows: Vec::new(),
        face_change_count: 5,
        display_vars: neovm_core::window::DisplayVarFingerprint::Cached(5),
        window_display_table: neovm_core::window::DisplayVarFingerprint::Cached(0),
        face_remapping_alist: neovm_core::window::DisplayVarFingerprint::Cached(0),
    }
}

/// A retained matrix with `n_body` 16px Text rows (10 chars each, the first
/// starting at `base`) plus a mode-line row.
pub(super) fn synthetic_matrix(base: i64, n_body: usize) -> RetainedWindowMatrix {
    let mut matrix = neomacs_display_protocol::glyph_matrix::GlyphMatrix::new(n_body + 1, 100);
    for i in 0..n_body {
        let row = MatrixRow::make_mut(&mut matrix.rows[i]);
        row.enabled = true;
        row.role = GlyphRowRole::Text;
        row.displays_text = true;
        row.start_charpos = (base + (i as i64) * 10) as usize;
        row.end_charpos = (base + (i as i64) * 10 + 9) as usize;
        row.pixel_y = (i as f32) * 16.0;
        row.height_px = 16.0;
        row.ascent_px = 16.0;
    }
    let ml = MatrixRow::make_mut(&mut matrix.rows[n_body]);
    ml.enabled = true;
    ml.role = GlyphRowRole::ModeLine;
    ml.mode_line = true;
    ml.pixel_y = (n_body as f32) * 16.0;
    ml.height_px = 16.0;
    RetainedWindowMatrix {
        matrix: matrix.seal(),
        key: synthetic_key(base, 0),
        gnu_accuracy: None,
        validity: MatrixValidity::Valid,
        display_snapshot: std::sync::Arc::new(WindowDisplaySnapshot {
            point_rows: None,
            window_id: WindowId(1),
            text_area_left_offset: 0,
            mode_line_height: 16,
            header_line_height: 0,
            tab_line_height: 0,
            logical_cursor: None,
            phys_cursor: None,
            points: Vec::new(),
            rows: Vec::new(),
            ..WindowDisplaySnapshot::default()
        }),
        presented_cursor: None,
        face_generation: FrameFaceGeneration::default(),
        text_props_mutation_tick: None,
        unchanged_modified_tick: None,
        recorded_overlay_start_bound: RecordedOverlayStartBound::Unknown,
        chrome_uses_column: false,
        chrome_modified_flag: false,
        chrome_fingerprints: None,
        start_at_line_beg: true,
        cached_body_face_ids: std::sync::OnceLock::new(),
        cached_all_face_ids: std::sync::OnceLock::new(),
        cached_image_ids: std::sync::OnceLock::new(),
        body_content_id: 0,
    }
}

/// A window nothing touched reuses its body verbatim even when its point
/// sits on the LAST visible row with more buffer below it. That geometry
/// is a scroll hazard only for a point MOVE -- the full pass that produced
/// this matrix already made whatever scroll decision these inputs call
/// for. Ungated, this rejected 200 consecutive frames of the
/// rust-lsp-typing fixture with `differing=[]`, rebuilding a 7-row window
/// in full every time for a window nothing had touched.
#[test]
fn cursor_only_reuses_an_untouched_window_whose_point_sits_on_the_last_row() {
    let mut m = synthetic_matrix(0, 5); // rows span 0-9, 10-19, ... 40-49 (y=0..80)
    // Make row 4 (y=64..80) partially clipped at the bottom of the text body
    // (height 72) with more buffer below it.
    m.key.partition =
        WindowPartitionSignature::from_regions(neovm_core::window::PresentedWindowRegions {
            outer: Rect::new(0.0, 0.0, 800.0, 88.0),
            text_body: Rect::new(0.0, 0.0, 800.0, 72.0),
            mode_line: Some(Rect::new(0.0, 72.0, 800.0, 16.0)),
            ..Default::default()
        });
    // Point on the last body row, and the buffer does NOT end there.
    m.key.point = 45;
    for row in m.matrix.edit().rows.iter_mut() {
        MatrixRow::make_mut(row).ends_at_zv = false;
    }
    let unchanged = m.key.clone();
    assert_eq!(
        m.key.differing_fields(&unchanged),
        Vec::<&str>::new(),
        "the fixture must present an IDENTICAL key, or it pins nothing"
    );
    assert!(
        m.cursor_only_replay(&unchanged).is_ok(),
        "an untouched window must reuse its body verbatim even when the last row is clipped"
    );

    // The same clipped geometry with point MOVED onto that row keeps declining:
    // a full pass answers the move by scrolling the clipped row into view.
    let mut moved = m.key.clone();
    moved.point = 46;
    assert_eq!(
        m.cursor_only_replay(&moved).err(),
        Some(CursorOnlyDecline::PointMoveMayScrollDown),
        "a point move onto a clipped last row with buffer below still declines"
    );

    // When the last row fits completely inside the text body (y=64..80 <= 80)
    // and is not continued, GNU `try_cursor_movement` (`src/xdisp.c:20099`)
    // never scrolls on a move onto it with `scroll-margin == 0`, so cursor-only
    // reuses the body instead of forcing a full layout.
    let mut exact_fit = synthetic_matrix(0, 5);
    exact_fit.key.partition =
        WindowPartitionSignature::from_regions(neovm_core::window::PresentedWindowRegions {
            outer: Rect::new(0.0, 0.0, 800.0, 96.0),
            text_body: Rect::new(0.0, 0.0, 800.0, 80.0),
            mode_line: Some(Rect::new(0.0, 80.0, 800.0, 16.0)),
            ..Default::default()
        });
    exact_fit.key.point = 35;
    for row in exact_fit.matrix.edit().rows.iter_mut() {
        MatrixRow::make_mut(row).ends_at_zv = false;
    }
    let mut moved_exact = exact_fit.key.clone();
    moved_exact.point = 45;
    assert!(
        exact_fit.cursor_only_replay(&moved_exact).is_ok(),
        "a point move onto a fully visible, non-continued last row with scroll-margin 0 must reuse"
    );

    // With `scroll-margin > 0` and rows taller than one frame line (e.g.
    // `line-spacing`), the last row's index is below `last_usable_row`, yet
    // GNU's pixel-based `last_y = text_bottom - margin` (`src/xdisp.c:19938`)
    // still triggers a scroll. Cursor-only must decline so the full pass runs.
    // Physical tall-row geometry: 5 rows of 32px (`char_height = 16`,
    // `line-spacing = 16`, `default_line_pixel_height = 32`) in a 160px body
    // (10 frame lines, 5 effective lines). With `scroll-margin = 2`, GNU clamps
    // to 1 line = 32px (`last_y = 128`): row 4 (`y=128..160`) is inside the
    // pixel margin and must decline even though row ordinal 4 <= last_usable_row.
    let mut tall_margin = synthetic_matrix(0, 5);
    for (idx, row) in tall_margin.matrix.edit().rows.iter_mut().enumerate() {
        let r = MatrixRow::make_mut(row);
        r.ends_at_zv = false;
        r.pixel_y = (idx as f32) * 32.0;
        r.height_px = 32.0;
    }
    tall_margin.key.partition =
        WindowPartitionSignature::from_regions(neovm_core::window::PresentedWindowRegions {
            outer: Rect::new(0.0, 0.0, 800.0, 176.0),
            text_body: Rect::new(0.0, 0.0, 800.0, 160.0),
            mode_line: Some(Rect::new(0.0, 160.0, 800.0, 16.0)),
            ..Default::default()
        });
    tall_margin.key.extra_line_spacing = 16.0;
    tall_margin.key.default_line_pixel_height = 32;
    tall_margin.key.viewport_rows = 10; // 160 / 16 frame lines -> last_usable_row = 7 > 4
    tall_margin.key.scroll_margin = neovm_core::window::ScrollMargin::from_lisp_values(2, None);
    tall_margin.key.point = 35;
    let mut moved_margin = tall_margin.key.clone();
    moved_margin.point = 45;
    assert_eq!(
        tall_margin.cursor_only_replay(&moved_margin).err(),
        Some(CursorOnlyDecline::PointMoveMayScrollDown),
        "a point move onto an exact-fit last row with scroll-margin > 0 must decline to scroll"
    );

    // Physical interior tall-row case (GNU `window_scroll_margin` with
    // `default_line_pixel_height = 32` = 16 + 16): 10 rows of 32px fill a
    // 320px body (`viewport_rows = 20` frame lines, 10 effective lines). With
    // `scroll-margin = 2`, GNU gives `2 * 32 = 64px` (`last_y = 256`):
    //   - row 7 (`y = 224..256`, bottom == 256) is outside the margin (allowed);
    //   - row 8 (`y = 256..288`, interior row `last_body_index - 1`, bottom 288 > 256)
    //     is inside GNU's pixel margin even though row 8 <= last_usable_row(20) = 17,
    //     and must decline.
    let mut tall_interior = synthetic_matrix(0, 10);
    for (idx, row) in tall_interior.matrix.edit().rows.iter_mut().enumerate() {
        let r = MatrixRow::make_mut(row);
        r.ends_at_zv = false;
        r.pixel_y = (idx as f32) * 32.0;
        r.height_px = 32.0;
    }
    tall_interior.key.partition =
        WindowPartitionSignature::from_regions(neovm_core::window::PresentedWindowRegions {
            outer: Rect::new(0.0, 0.0, 800.0, 336.0),
            text_body: Rect::new(0.0, 0.0, 800.0, 320.0),
            mode_line: Some(Rect::new(0.0, 320.0, 800.0, 16.0)),
            ..Default::default()
        });
    tall_interior.key.extra_line_spacing = 16.0;
    tall_interior.key.default_line_pixel_height = 32;
    tall_interior.key.viewport_rows = 20; // 320 / 16 frame lines -> last_usable_row = 17
    tall_interior.key.scroll_margin = neovm_core::window::ScrollMargin::from_lisp_values(2, None);
    tall_interior.key.point = 15; // row 1 (y=32..64)
    let mut moved_outside = tall_interior.key.clone();
    moved_outside.point = 75; // row 7 (y=224..256 == 320 - 64)
    assert!(
        tall_interior.cursor_only_replay(&moved_outside).is_ok(),
        "row 7 ends exactly at last_y = 256 and must remain cursor-only eligible"
    );
    let mut moved_interior = tall_interior.key.clone();
    moved_interior.point = 85; // row 8 (y=256..288 > 320 - 64 = 256)
    assert_eq!(
        tall_interior.cursor_only_replay(&moved_interior).err(),
        Some(CursorOnlyDecline::PointMoveMayScrollDown),
        "a point move onto interior tall row 8 inside GNU's 64px scroll-margin must decline"
    );
}

#[test]
fn cursor_replay_declines_unmeasured_raised_and_lowered_cursor_rows() {
    for offset in [-4.0, 4.0] {
        let mut retained = synthetic_matrix(0, 5);
        let current = retained.key.clone();
        assert!(retained.cursor_only_replay(&current).is_ok());
        let mut edit = retained.matrix.edit();
        let row = MatrixRow::make_mut(&mut edit.rows[0]);
        let mut glyph = neomacs_display_protocol::glyph_matrix::Glyph::stretch(
            1,
            neomacs_display_protocol::types::FaceId::new(1),
        );
        glyph.vertical_offset_px = offset;
        row.glyphs[neomacs_display_protocol::glyph_matrix::GlyphArea::Text.index()].push(glyph);
        drop(edit);
        assert_eq!(
            retained.cursor_only_replay(&current).err(),
            Some(CursorOnlyDecline::CursorRowNotReDecoratable),
        );
    }
}

#[test]
fn forced_start_reuse_still_rejects_a_point_move_into_a_clipped_bottom_row() {
    let mut retained = synthetic_matrix(0, 5);
    let mut current = retained.key.clone();
    current.point = 46;
    assert!(
        retained
            .cursor_only_replay_with_forced_start(&current, true, None)
            .is_ok()
    );
    MatrixRow::make_mut(&mut retained.matrix.edit().rows[4]).pixel_y = 590.0;
    assert_eq!(
        retained
            .cursor_only_replay_with_forced_start(&current, true, None)
            .err(),
        Some(CursorOnlyDecline::PointMoveMayScrollDown)
    );
}

/// GNU computes the margin from the window's height, not from the rows a walk
/// emitted: a window near end-of-buffer can hold fewer body rows than its
/// viewport capacity, and the margin must not shrink with them
/// (window_scroll_margin, src/window.c:6216).
#[test]
fn cursor_replay_margin_uses_viewport_capacity_not_emitted_rows() {
    // Five emitted rows (100..149) in a 20-row viewport.
    let mut retained = synthetic_matrix(100, 5);
    retained.key.window_start = 100;
    retained.key.buffer_begv = 0;
    retained.key.viewport_rows = 20;
    retained.key.scroll_margin = ScrollMargin::from_lisp_values(6, Some(0.5));
    let mut current = retained.key.clone();
    current.point = 125; // third emitted row, inside the six-row top margin
    assert_eq!(
        retained.cursor_only_replay(&current).err(),
        Some(CursorOnlyDecline::PointMoveMayScrollUp),
        "a 20-row viewport keeps a six-line margin even when only five rows were emitted"
    );
}

/// GNU `try_window` (`src/xdisp.c:21718`) checks `w->cursor.y` against the
/// bottom scroll margin even when the cursor row ends at ZV: moving point
/// onto a ZV row inside the bottom margin must decline cursor-only replay so
/// redisplay can scroll.
#[test]
fn cursor_replay_declines_zv_row_inside_bottom_scroll_margin() {
    let mut retained = synthetic_matrix(0, 10); // 10 rows in a 10-row viewport
    retained.key.viewport_rows = 10;
    retained.key.scroll_margin = ScrollMargin::from_lisp_values(3, Some(0.5));
    // Mark the last row as ending at ZV (e.g. a 10-line buffer in a 10-row window).
    MatrixRow::make_mut(retained.matrix.edit().rows.last_mut().unwrap()).ends_at_zv = true;
    let mut current = retained.key.clone();
    current.point = 95; // row 9 (ZV), past last_usable_row = 10 - 1 - 3 = 6
    assert_eq!(
        retained.cursor_only_replay(&current).err(),
        Some(CursorOnlyDecline::PointMoveMayScrollDown),
        "moving point onto a ZV row inside the bottom scroll margin must decline"
    );
}

/// Issue #898: localized edit replay (`BelowReuse::Prove` / `Off`) never
/// re-derives `window_start`, so it must decline whenever `scroll-margin > 0`
/// (matching GNU `try_window_id`, src/xdisp.c:23091-23115, and
/// `edit_sync::sync_layout_conditions`).
#[test]
fn edit_replay_declines_when_scroll_margin_is_nonzero() {
    let mut retained = synthetic_matrix(0, 5);
    retained.key.scroll_margin = ScrollMargin::from_lisp_values(9, Some(0.25));
    let mut current = retained.key.clone();
    current.buffer_size += 6;
    current.chars_modified_tick += 1;
    current.point = 45;
    let damage = EditDamage::new(40, 46, 6, 1);
    assert!(
        retained
            .edit_replay_with(&current, damage, edit_sync::BelowReuse::Prove)
            .is_none(),
        "Prove edit replay must decline when scroll-margin is non-zero"
    );
    assert!(
        retained
            .edit_replay_with(&current, damage, edit_sync::BelowReuse::Off)
            .is_none(),
        "above-only edit replay must decline when scroll-margin is non-zero"
    );
}

#[test]
fn scroll_replay_detects_whole_row_scroll_down() {
    let m = synthetic_matrix(0, 5); // rows start at 0,10,20,30,40
    let curr = synthetic_key(20, 25); // scrolled to row 2, point followed
    let r = m
        .scroll_replay(&curr)
        .expect("whole-row scroll-down is eligible");
    assert_eq!(r.dvpos, -32.0, "removed two 16px rows");
    // Rows [2,3,4] reused into matrix indices [0,1,2] with shifted pixel_y.
    assert_eq!(
        r.reused_rows.iter().map(|(i, _)| *i).collect::<Vec<_>>(),
        vec![0, 1, 2]
    );
    assert_eq!(r.reused_rows[0].1.pixel_y, 0.0);
    assert_eq!(r.reused_rows[2].1.pixel_y, 32.0);
    assert_eq!(
        r.exposed_row_count, 2,
        "two newly-exposed rows at the bottom"
    );
    assert_eq!(r.exposed_row_base, 3);
    assert_eq!(r.walk_start.get(), 50); // after row 4 (chars 40..49)
    assert_eq!(r.exposed_text_y, 48.0); // 3rd visual row top
    assert_eq!(r.new_point, 25);
}

#[test]
fn replay_face_references_come_from_the_rows_being_reused() {
    use neomacs_display_protocol::glyph_matrix::Glyph;

    let mut retained = synthetic_matrix(0, 3);
    MatrixRow::make_mut(&mut retained.matrix.edit().rows[0]).glyphs[GlyphArea::Text.index()]
        .push(Glyph::char('a', FaceId::new(27), 0));
    MatrixRow::make_mut(&mut retained.matrix.edit().rows[1]).glyphs[GlyphArea::Text.index()]
        .push(Glyph::char('b', FaceId::new(31), 10));

    let replay = retained
        .cursor_only_replay(&synthetic_key(0, 15))
        .expect("pure point movement reuses retained body rows");
    assert_eq!(
        replay.retained_face_ids(),
        vec![FaceId::new(27), FaceId::new(31)]
    );
}

#[test]
fn scroll_replay_refuses_vertical_shift_for_window_fitted_video_rows() {
    use neomacs_display_protocol::glyph_matrix::{Glyph, GlyphType};
    use neomacs_display_protocol::types::VideoId;

    let mut m = synthetic_matrix(0, 5); // rows start at 0,10,20,30,40
    let mut glyph = Glyph::char(' ', FaceId::default(), 20);
    glyph.glyph_type = GlyphType::Video {
        fit_window: true,
        video_id: VideoId::new(9),
        width_cols: 40,
        opacity: 1.0,
    };
    glyph.pixel_width = 320.0;
    glyph.pixel_height = 80.0;
    MatrixRow::make_mut(&mut m.matrix.edit().rows[2]).glyphs[GlyphArea::Text.index()].push(glyph);
    // Scrolling row 2 upward to y=0 would leave stale fitted height (height
    // computed for its old y=32 instead of y=0); shifted reuse must bail.
    let curr = synthetic_key(20, 25);
    assert!(m.scroll_replay(&curr).is_none());

    // Even a subpixel shift (such as a fractional-pixel vscroll delta that can
    // cross `floor(body_bottom - row.pixel_y)`) must refuse shifted prefix reuse.
    let body: Vec<(usize, &MatrixRow)> = m
        .matrix
        .rows
        .iter()
        .enumerate()
        .map(|(i, row)| (i, row))
        .collect();
    assert!(
        m.build_shifted_prefix_replay(
            &synthetic_key(0, 5),
            &body,
            0,
            2,
            0.0005,
            30,
            48.0,
            false,
            100.25,
            false,
        )
        .is_none(),
        "subpixel vertical shift on a window-fitted video row must bail"
    );
}

#[test]
fn scroll_replay_bails_on_partial_row_scroll() {
    let m = synthetic_matrix(0, 5);
    let curr = synthetic_key(15, 15); // not a row boundary
    assert!(m.scroll_replay(&curr).is_none());
}

#[test]
fn scroll_replay_prepares_backward_synchronization() {
    let m = synthetic_matrix(20, 5); // rows start at 20,30,40,50,60
    let curr = synthetic_key(0, 5); // above the retained top
    let replay = m.scroll_replay(&curr).expect("backward plan");
    assert!(replay.sync.is_some());
    assert!(
        replay.reused_rows.is_empty(),
        "the walk must prove synchronization first"
    );
}

#[test]
fn scroll_replay_bails_on_tick_change() {
    let m = synthetic_matrix(0, 5);
    let mut curr = synthetic_key(20, 25);
    curr.props_modified_tick += 1; // a text-property write co-occurred
    assert!(m.scroll_replay(&curr).is_none());
}

#[test]
fn scroll_replay_bails_on_vscroll() {
    let m = synthetic_matrix(0, 5);
    let mut curr = synthetic_key(20, 25);
    curr.vscroll = VscrollMode::ShrinkViewport { raw: 1 }; // pixel-level scroll offset
    assert!(m.scroll_replay(&curr).is_none());
}

#[test]
fn vscroll_mode_handles_boundaries_minibuffer_and_tty_safely() {
    assert_eq!(
        VscrollMode::from_window_params(-14, true, false),
        VscrollMode::ShiftContentUp { pixels: 14 }
    );
    assert_eq!(
        VscrollMode::from_window_params(-14, true, false).raw_vscroll(),
        -14
    );
    assert_eq!(
        VscrollMode::from_window_params(-14, false, false),
        VscrollMode::ShrinkViewport { raw: -14 }
    );
    assert_eq!(
        VscrollMode::from_window_params(-14, true, true),
        VscrollMode::ShrinkViewport { raw: -14 }
    );
    assert_eq!(
        VscrollMode::from_window_params(5, true, false),
        VscrollMode::ShrinkViewport { raw: 5 }
    );
    assert_eq!(
        VscrollMode::from_window_params(i32::MIN, true, false),
        VscrollMode::ShrinkViewport { raw: i32::MIN }
    );
    // Saturating negation never panics or flips sign even for extreme `u32` pixels.
    assert_eq!(
        VscrollMode::ShiftContentUp { pixels: u32::MAX }.raw_vscroll(),
        i32::MIN
    );
    assert_eq!(
        VscrollMode::ShiftContentUp {
            pixels: (i32::MAX as u32) + 1
        }
        .raw_vscroll(),
        i32::MIN
    );
    assert_eq!(
        VscrollMode::ShrinkViewport { raw: 0 }.delta_to(VscrollMode::ShrinkViewport { raw: -4 }),
        VscrollChange::ViewportGeometryChanged
    );
}

#[test]
fn scroll_replay_bails_when_unchanged() {
    let m = synthetic_matrix(0, 5);
    let curr = synthetic_key(0, 0); // window_start did not move
    assert!(m.scroll_replay(&curr).is_none());
}

/// One named change to a [`RetainedWindowKey`] under test.
type KeyMutation = (&'static str, fn(&mut RetainedWindowKey));

/// Adversarial-review fix: each layout-affecting input that does NOT bump a
/// modification tick (line-spacing, selective-display, window
/// selection, trailing-whitespace, special-char display, fringes, line/wrap
/// prefixes, multibyteness) must, when changed alone, force a FULL rebuild —
/// otherwise the fast paths would reuse rows shaped under the old setting.
#[test]
fn fast_paths_bail_when_a_non_tick_layout_param_changes() {
    let prev = synthetic_key(0, 0);
    // Baseline: a pure point move IS cursor-only.
    assert!(RetainedWindowKey::cursor_only_eligible(
        &prev,
        &synthetic_key(0, 7)
    ));

    let mutations: &[KeyMutation] = &[
        ("display_line_numbers", |k| {
            k.display_line_numbers = DisplayLineNumbersMode::Relative
        }),
        ("tab_width", |k| k.tab_width = 4),
        ("extra_line_spacing", |k| k.extra_line_spacing = 2.0),
        ("selective_display", |k| k.selective_display = 4),
        ("selected", |k| k.selected = false),
        ("show_trailing_whitespace", |k| {
            k.show_trailing_whitespace = true
        }),
        ("trailing_ws_bg", |k| k.trailing_ws_bg = 0x00ff_00ff),
        ("nobreak_char_display", |k| {
            k.nobreak_char_display = NobreakDisplayMode::HighlightOriginal
        }),
        ("glyphless_char_fg", |k| k.glyphless_char_fg = 0x00ff_ffff),
        ("indicate_empty_lines", |k| k.indicate_empty_lines = 1),
        ("left_fringe", |k| {
            k.partition.regions_mut().left_fringe = Some(Rect::new(0.0, 0.0, 8.0, 600.0))
        }),
        ("right_fringe", |k| {
            k.partition.regions_mut().right_fringe = Some(Rect::new(792.0, 0.0, 8.0, 600.0))
        }),
        ("left_margin", |k| {
            k.partition.regions_mut().left_margin = Some(Rect::new(0.0, 0.0, 16.0, 600.0))
        }),
        ("horizontal_scroll_bar", |k| {
            k.partition.regions_mut().horizontal_scroll_bar =
                Some(Rect::new(0.0, 592.0, 800.0, 8.0))
        }),
        ("text_body_origin", |k| {
            k.partition.regions_mut().text_body.x += 8.0
        }),
        ("line_prefix", |k| k.line_prefix = vec![b'>', b' ']),
        ("wrap_prefix", |k| k.wrap_prefix = vec![b' ', b' ']),
        ("is_multibyte", |k| k.is_multibyte = false),
    ];
    for (name, mutate) in mutations {
        // Cursor-only (point also moved): must bail.
        let mut curr = synthetic_key(0, 7);
        mutate(&mut curr);
        assert!(
            !RetainedWindowKey::cursor_only_eligible(&prev, &curr),
            "{name} change must block the cursor-only fast path"
        );
        // Scroll (window_start also moved): must bail.
        let mut scrolled = synthetic_key(20, 7);
        mutate(&mut scrolled);
        assert!(
            !RetainedWindowKey::scroll_eligible(&prev, &scrolled),
            "{name} change must block the scroll fast path"
        );
        // Edit (chars tick + buffer_size also moved): must bail.
        let mut edited = synthetic_key(0, 7);
        edited.chars_modified_tick = prev.chars_modified_tick + 1;
        edited.buffer_size = prev.buffer_size + 1;
        mutate(&mut edited);
        assert!(
            !RetainedWindowKey::edit_eligible(&prev, &edited),
            "{name} change must block the edit fast path"
        );
    }
}

/// Phase 3 below-reuse classifier: a simple insert into a monospace edited
/// row reuses the rows BELOW the edit (charpos shifted by the inserted count,
/// pixel_y unchanged) and bounds the walk to the edited line. Gated on
/// `allow_below_reuse`; with it off the plan is the above-only edit replay.
#[test]
fn edit_replay_below_reuse_shifts_rows_below_by_inserted_count() {
    use neomacs_display_protocol::glyph_matrix::{
        Glyph, GlyphProvenance, GlyphStringBufferRange, GlyphStringId, GlyphStringSource,
    };
    let mut m = synthetic_matrix(0, 5); // rows start at 0,10,20,30,40
    // Give the edited row (row 2, chars [20,29]) 10 monospace (8px) glyphs.
    for c in 0..10 {
        let mut g = Glyph::char('a', FaceId::new(0), (20 + c) as usize);
        g.pixel_width = 8.0;
        MatrixRow::make_mut(&mut m.matrix.edit().rows[2]).glyphs[GlyphArea::Text.index()].push(g);
    }
    let mut edit = m.matrix.edit();
    let row3 = MatrixRow::make_mut(&mut edit.rows[3]);
    let string_source = row3
        .push_string_source(GlyphStringSource::replacement(
            GlyphStringId::new(7),
            GlyphStringBufferRange::new(30, 35),
        ))
        .expect("row-local string source");
    row3.glyphs[GlyphArea::Text.index()].push(
        Glyph::char('S', FaceId::new(0), 30)
            .with_provenance(GlyphProvenance::string(string_source, 4)),
    );
    drop(edit);
    // A 1-char insert at charpos 25 (inside row 2): chars tick moved, point +
    // buffer_size grew by 1, everything else equal.
    let mut curr = synthetic_key(0, 25);
    curr.chars_modified_tick = 6;
    curr.buffer_size = 1001;

    // allow_below_reuse = true → reuse above (0,1) AND below (3,4); below rows
    // are charpos-shifted by +1; the walk is bounded to the one edited row.
    let r = m
        .edit_replay(&curr, EditDamage::new(25, 26, 1, 0), true)
        .expect("below-reuse is eligible");
    assert!(r.bound_walk, "walk bounded to the edited line");
    assert_eq!(r.exposed_row_count, 1, "only the edited line is walked");
    assert_eq!(r.exposed_row_base, 2);
    assert_eq!(
        r.reused_rows.iter().map(|(i, _)| *i).collect::<Vec<_>>(),
        vec![0, 1, 3, 4],
        "above (0,1) reused verbatim + below (3,4) reused shifted"
    );
    let below3 = r.reused_rows.iter().find(|(i, _)| *i == 3).unwrap();
    assert_eq!(below3.1.start_charpos, 31, "row 3 start 30 -> 31");
    assert_eq!(below3.1.end_charpos, 40, "row 3 end 39 -> 40");
    assert_eq!(
        below3.1.glyphs[GlyphArea::Text.index()][0].provenance,
        GlyphProvenance::string(string_source, 4),
        "reuse shifts the covered buffer range but never the string index"
    );
    assert_eq!(
        below3
            .1
            .string_source(string_source)
            .and_then(|source| source.covered_buffer_range()),
        Some(GlyphStringBufferRange::new(31, 36)),
        "reuse shifts the occurrence-wide range exactly once"
    );
    let below4 = r.reused_rows.iter().find(|(i, _)| *i == 4).unwrap();
    assert_eq!(below4.1.start_charpos, 41, "row 4 start 40 -> 41");

    // allow_below_reuse = false → the above-only edit replay (no below reuse,
    // walk runs to the bottom).
    let above_only = m
        .edit_replay(&curr, EditDamage::new(25, 26, 1, 0), false)
        .expect("above-only edit replay");
    assert!(!above_only.bound_walk);
    assert_eq!(
        above_only
            .reused_rows
            .iter()
            .map(|(i, _)| *i)
            .collect::<Vec<_>>(),
        vec![0, 1],
        "only the rows above the edit are reused"
    );
    assert_eq!(
        above_only.exposed_row_count, 3,
        "edited line + 2 rows below"
    );
}

/// An edit on the window's first row has no rows above to reuse, but the
/// rows below still reuse shifted; without below-reuse there is nothing
/// to replay and the plain rebuild owns the frame.
#[test]
fn edit_replay_on_the_first_row_reuses_the_rows_below() {
    use neomacs_display_protocol::glyph_matrix::Glyph;
    let mut m = synthetic_matrix(0, 5); // rows start at 0,10,20,30,40
    for c in 0..10 {
        let mut g = Glyph::char('a', FaceId::new(0), c as usize);
        g.pixel_width = 8.0;
        MatrixRow::make_mut(&mut m.matrix.edit().rows[0]).glyphs[GlyphArea::Text.index()].push(g);
    }
    let mut curr = synthetic_key(0, 5);
    curr.chars_modified_tick = 6;
    curr.buffer_size = 1001;
    let r = m
        .edit_replay(&curr, EditDamage::new(5, 6, 1, 0), true)
        .expect("a first-row edit reuses the rows below");
    assert_eq!(r.exposed_row_base, 0, "the walk starts at the first row");
    assert_eq!(r.exposed_row_count, 1, "only the edited row is walked");
    assert!(r.bound_walk);
    assert_eq!(
        r.reused_rows.iter().map(|(i, _)| *i).collect::<Vec<_>>(),
        vec![1, 2, 3, 4],
        "every row below the edit is reused shifted"
    );
    let below1 = r.reused_rows.iter().find(|(i, _)| *i == 1).unwrap();
    assert_eq!(below1.1.start_charpos, 11, "row 1 start 10 -> 11");
    assert!(
        m.edit_replay(&curr, EditDamage::new(5, 6, 1, 0), false)
            .is_none(),
        "with no row above and no below-reuse there is nothing to replay"
    );
}

/// A props-only refontification frame (font-lock after-the-fact pass, or
/// the props part of a keystroke): chars tick unchanged, props tick moved,
/// dirty span covering two rows. The span rows are relaid; the rows below
/// the span are reused UNSHIFTED (delta = 0); expected_walk carries the
/// span's continuity contract.
#[test]
fn edit_replay_props_only_span_relays_span_rows_and_reuses_below_unshifted() {
    use neomacs_display_protocol::glyph_matrix::Glyph;
    let mut m = synthetic_matrix(0, 5); // rows start at 0,10,20,30,40
    for row_idx in [2usize, 3] {
        let base = row_idx * 10;
        for c in 0..10 {
            let mut g = Glyph::char('a', FaceId::new(0), base + c);
            g.pixel_width = 8.0;
            MatrixRow::make_mut(&mut m.matrix.edit().rows[row_idx]).glyphs[GlyphArea::Text.index()]
                .push(g);
        }
    }
    // Font-lock rewrote faces over chars [22, 35): props tick moved, size
    // unchanged.
    let mut curr = synthetic_key(0, 25);
    curr.props_modified_tick = 6;

    let r = m
        .edit_replay(&curr, EditDamage::new(22, 35, 0, 1), true)
        .expect("props-only span replay is eligible");
    assert!(r.bound_walk);
    assert_eq!(r.exposed_row_base, 2, "span starts at row 2 (chars 20..)");
    assert_eq!(r.exposed_row_count, 2, "rows 2 and 3 intersect [22,35)");
    assert_eq!(
        r.reused_rows.iter().map(|(i, _)| *i).collect::<Vec<_>>(),
        vec![0, 1, 4],
        "above (0,1) verbatim + below-span (4) reused"
    );
    let below = r.reused_rows.iter().find(|(i, _)| *i == 4).unwrap();
    assert_eq!(below.1.start_charpos, 40, "delta 0: no shift");
    let expected = r.expected_walk.expect("bound walk carries the contract");
    assert_eq!(expected.row_count, 2);
    assert_eq!(
        expected.last_row_end_charpos, 39,
        "old row-3 end 39 + delta 0"
    );
    assert!((expected.total_height_px - 32.0).abs() < 0.01);
}

#[test]
fn edit_replay_face_change_at_row_start_invalidates_predecessor_box_terminal() {
    use neomacs_display_protocol::glyph_matrix::Glyph;

    let mut m = synthetic_matrix(0, 5); // old row ends: 9, 19, 29, 39, 49
    // Populate the two replayed span rows with fixed-width text so the
    // classifier can prove that unchanged rows below remain aligned.  The
    // assertion is then specifically about widening the property damage
    // to row 1 for row 2's source-face lookahead, not about the unrelated
    // conservative fallback for empty synthetic span rows.
    for row_idx in [1usize, 2] {
        let base = row_idx * 10;
        for charpos in base..base + 10 {
            let mut glyph = Glyph::char('a', FaceId::new(0), charpos);
            glyph.pixel_width = 8.0;
            MatrixRow::make_mut(&mut m.matrix.edit().rows[row_idx]).glyphs[GlyphArea::Text.index()]
                .push(glyph);
        }
    }
    let mut curr = synthetic_key(0, 20);
    curr.props_modified_tick += 1;

    let replay = m
        .edit_replay(&curr, EditDamage::new(20, 21, 0, 0), true)
        .expect("property-only replay is eligible");

    assert_eq!(
        replay.exposed_row_base, 1,
        "row 1 owns the box terminal whose lookahead is source position 20"
    );
    assert_eq!(
        replay
            .reused_rows
            .iter()
            .map(|(index, _)| *index)
            .collect::<Vec<_>>(),
        vec![0, 3, 4],
        "only rows strictly before the predecessor dependency and below the damage reuse"
    );
}

/// An insert whose accumulated dirty span (edit + refontification) covers
/// two rows: both span rows are relaid, rows below the span shift by the
/// insert delta.
#[test]
fn edit_replay_insert_with_multi_row_span_shifts_only_below_span() {
    use neomacs_display_protocol::glyph_matrix::Glyph;
    let mut m = synthetic_matrix(0, 5);
    for row_idx in [2usize, 3] {
        let base = row_idx * 10;
        for c in 0..10 {
            let mut g = Glyph::char('a', FaceId::new(0), base + c);
            g.pixel_width = 8.0;
            MatrixRow::make_mut(&mut m.matrix.edit().rows[row_idx]).glyphs[GlyphArea::Text.index()]
                .push(g);
        }
    }
    // Insert 1 char at 25, font-lock refontified [20, 36) (NEW coords).
    // Old-coordinate span end = 36 - 1 = 35.
    let mut curr = synthetic_key(0, 26);
    curr.chars_modified_tick = 6;
    curr.props_modified_tick = 7;
    curr.buffer_size = 1001;

    let r = m
        .edit_replay(&curr, EditDamage::new(20, 36, 1, 1), true)
        .expect("multi-row span insert replay is eligible");
    assert!(r.bound_walk);
    assert_eq!(
        r.exposed_row_base, 1,
        "row 1 owns the source lookahead into the edited span"
    );
    assert_eq!(
        r.exposed_row_count, 3,
        "topology predecessor plus rows 2 and 3 intersecting [20,35)"
    );
    assert_eq!(
        r.reused_rows.iter().map(|(i, _)| *i).collect::<Vec<_>>(),
        vec![0, 4]
    );
    let below = r.reused_rows.iter().find(|(i, _)| *i == 4).unwrap();
    assert_eq!(below.1.start_charpos, 41, "row 4 start 40 -> 41");
    let expected = r.expected_walk.unwrap();
    assert_eq!(expected.row_count, 3);
    assert_eq!(
        expected.last_row_end_charpos, 40,
        "old row-3 end 39 + delta 1"
    );
}

/// The two fast paths agreed on what an overlay CHANGE is only after the
/// delta was named. `cursor_only_eligible` compared the raw
/// `overlay_modified_tick` while `edit_eligible` compared the digest, so
/// an identical rebuild -- LSP diagnostics tearing down and recreating the
/// same overlays -- was a change to one path and a non-change to the
/// other. Nothing pointed at the inconsistency while each predicate was
/// its own private recipe of field alignments.
#[test]
fn an_identical_overlay_rebuild_is_not_a_change_to_either_fast_path() {
    let prev = synthetic_key(0, 10);

    // Tick moved, digest did not: the set was rebuilt exactly as it was.
    let mut rebuilt = prev.clone();
    rebuilt.overlay_modified_tick = prev.overlay_modified_tick + 1;
    let delta = WindowDelta::between(&prev, &rebuilt);
    assert!(
        !delta.overlays_changed,
        "an identical rebuild is not a change"
    );
    assert!(delta.is_still(), "nothing moved at all");
    assert!(
        RetainedWindowKey::cursor_only_eligible(&prev, &rebuilt),
        "the cursor-only path must reuse the body across an identical rebuild"
    );

    // A set that really changed still escalates on both paths.
    let mut changed = rebuilt.clone();
    changed.overlay_digest = prev.overlay_digest ^ 0x5bf0_3635;
    assert!(WindowDelta::between(&prev, &changed).overlays_changed);
    assert!(!RetainedWindowKey::cursor_only_eligible(&prev, &changed));
    let mut edited = changed.clone();
    edited.chars_modified_tick += 1;
    assert!(!RetainedWindowKey::edit_eligible(&prev, &edited));
}
/// Props tick movement alone now qualifies for the edit path (GNU
/// try_window_id proceeds through property changes); overlay/face moves
/// still escalate.
#[test]
fn edit_eligible_accepts_props_and_rebuilt_overlays_but_not_changed_ones() {
    let prev = synthetic_key(0, 10);
    let mut props_only = synthetic_key(0, 12);
    props_only.props_modified_tick = 9;
    assert!(RetainedWindowKey::edit_eligible(&prev, &props_only));

    // An overlay was touched but the set is byte-for-byte what it was:
    // the tick moved, the digest did not. This is the LSP-diagnostic
    // rebuild, and it must NOT cost a full relayout.
    let mut overlays_rebuilt = props_only.clone();
    overlays_rebuilt.overlay_modified_tick = 6;
    assert!(RetainedWindowKey::edit_eligible(&prev, &overlays_rebuilt));

    // The set genuinely differs: escalate, exactly as GNU's
    // `OVERLAY_MODIFF` give-up does.
    let mut overlays_changed = overlays_rebuilt.clone();
    overlays_changed.overlay_digest = prev.overlay_digest ^ 0x9e37_79b9;
    assert!(!RetainedWindowKey::edit_eligible(&prev, &overlays_changed));

    // A digest change with NO tick movement still escalates: the digest is
    // the authority, the tick is only the cheap hint.
    let mut digest_only = props_only.clone();
    digest_only.overlay_digest = prev.overlay_digest ^ 0x1234_5678;
    assert!(!RetainedWindowKey::edit_eligible(&prev, &digest_only));

    let mut face_moved = props_only.clone();
    face_moved.face_change_count = 6;
    assert!(!RetainedWindowKey::edit_eligible(&prev, &face_moved));
}

/// A simple in-line delete (delta < 0) also reuses the rows below the
/// span, shifted DOWN by the deleted count; the deleted-newline hazard is
/// owned by the post-walk expected_walk validation, so the plan builds
/// optimistically.
#[test]
fn edit_replay_delete_reuses_below_rows_with_negative_shift() {
    use neomacs_display_protocol::glyph_matrix::Glyph;
    let mut m = synthetic_matrix(0, 5); // rows start at 0,10,20,30,40
    for c in 0..10 {
        let mut g = Glyph::char('a', FaceId::new(0), 20 + c);
        g.pixel_width = 8.0;
        MatrixRow::make_mut(&mut m.matrix.edit().rows[2]).glyphs[GlyphArea::Text.index()].push(g);
    }
    // 1 char deleted at 25: old span [25, 26), new span empty; size -1.
    let mut curr = synthetic_key(0, 25);
    curr.chars_modified_tick = 6;
    curr.buffer_size = 999;

    let r = m
        .edit_replay(&curr, EditDamage::new(25, 25, -1, 0), true)
        .expect("delete below-reuse is eligible");
    assert!(r.bound_walk);
    assert_eq!(r.exposed_row_base, 2);
    assert_eq!(r.exposed_row_count, 1);
    assert_eq!(
        r.reused_rows.iter().map(|(i, _)| *i).collect::<Vec<_>>(),
        vec![0, 1, 3, 4]
    );
    let below3 = r.reused_rows.iter().find(|(i, _)| *i == 3).unwrap();
    assert_eq!(below3.1.start_charpos, 29, "row 3 start 30 -> 29");
    let expected = r.expected_walk.unwrap();
    assert_eq!(expected.row_count, 1);
    assert_eq!(
        expected.last_row_end_charpos, 28,
        "old row-2 end 29 + delta -1"
    );
}

#[test]
fn fontset_revision_invalidates_every_retained_row_fast_path() {
    let before = synthetic_key(0, 0);
    let mut after = before.clone();
    after.fontset_generation += 1;
    assert_eq!(before.differing_fields(&after), vec!["fontset_generation"]);
    assert!(!RetainedWindowKey::cursor_only_eligible(&before, &after));
    assert!(!RetainedWindowKey::row_content_eligible(&before, &after));
    after.window_start += 10;
    assert!(!RetainedWindowKey::scroll_eligible(&before, &after));
    after.window_start = before.window_start;
    after.chars_modified_tick += 1;
    assert!(!RetainedWindowKey::edit_eligible(&before, &after));
}

#[test]
fn intrinsic_row_content_survives_fractional_viewport_capacity_changes() {
    let mut before = synthetic_key(4320, 4320);
    before.vscroll = VscrollMode::ShiftContentUp { pixels: 8 };
    before.viewport_rows = 31;
    let mut placed = before.clone();
    placed.window_start += 24;
    placed.point += 24;
    placed.vscroll = VscrollMode::ShiftContentUp { pixels: 4 };
    placed.viewport_rows = 30;

    assert!(RetainedWindowKey::row_content_eligible(&before, &placed));
    assert!(RetainedWindowKey::row_content_eligible(&placed, &before));
    assert!(!RetainedWindowKey::cursor_only_eligible(&before, &placed));

    // Foreground replay still observes capacity even without a start change:
    // scroll margins must use the current visible viewport, not worker rows.
    let mut capacity_only = before.clone();
    capacity_only.viewport_rows = 30;
    assert!(RetainedWindowKey::row_content_eligible(
        &before,
        &capacity_only
    ));
    assert!(!RetainedWindowKey::cursor_only_eligible(
        &before,
        &capacity_only,
    ));
}

#[test]
fn fractional_row_content_reuse_keeps_intrinsic_layout_invalidators() {
    let mut before = synthetic_key(4320, 4320);
    before.vscroll = VscrollMode::ShiftContentUp { pixels: 8 };
    before.viewport_rows = 31;
    let mut placed = before.clone();
    placed.window_start += 24;
    placed.vscroll = VscrollMode::ShiftContentUp { pixels: 4 };
    placed.viewport_rows = 30;
    assert!(RetainedWindowKey::row_content_eligible(&before, &placed));

    let invalidators: [(&str, fn(&mut RetainedWindowKey)); 10] = [
        ("body partition", |key| {
            key.partition = WindowPartitionSignature::from_regions(
                neovm_core::window::PresentedWindowRegions {
                    outer: Rect::new(0.0, 0.0, 800.0, 616.0),
                    text_body: Rect::new(0.0, 0.0, 800.0, 584.0),
                    mode_line: Some(Rect::new(0.0, 584.0, 800.0, 16.0)),
                    ..Default::default()
                },
            );
        }),
        ("window width", |key| {
            key.partition = WindowPartitionSignature::from_regions(
                neovm_core::window::PresentedWindowRegions {
                    outer: Rect::new(0.0, 0.0, 640.0, 616.0),
                    text_body: Rect::new(0.0, 0.0, 640.0, 600.0),
                    mode_line: Some(Rect::new(0.0, 600.0, 640.0, 16.0)),
                    ..Default::default()
                },
            );
        }),
        ("font set", |key| key.fontset_generation += 1),
        ("font size", |key| key.font_pixel_size += 1.0),
        ("character width", |key| key.char_width += 1.0),
        ("source identity", |key| key.buffer_id += 1),
        ("source text", |key| key.chars_modified_tick += 1),
        ("source properties", |key| key.props_modified_tick += 1),
        ("horizontal scroll", |key| key.hscroll += 1),
        ("tab policy", |key| key.tab_width += 1),
    ];
    for (name, invalidate) in invalidators {
        let mut changed = placed.clone();
        invalidate(&mut changed);
        assert!(
            !RetainedWindowKey::row_content_eligible(&before, &changed),
            "fractional placement must not authorize changed {name}",
        );
    }
}

#[test]
fn wrapped_projection_requires_the_same_source_origin_and_a_complete_join() {
    let mut retained = synthetic_matrix(0, 5);
    MatrixRow::make_mut(&mut retained.matrix.edit().rows[0]).continued = true;
    let mut same_origin = retained.key.clone();
    same_origin.vscroll = VscrollMode::ShiftContentUp { pixels: 4 };
    assert!(
        retained
            .prepared_projection_prefix(&same_origin, -4.0)
            .is_some()
    );
    assert!(retained.scroll_replay(&same_origin).is_none());
    let moved = synthetic_key(20, 25);
    assert!(retained.prepared_projection_prefix(&moved, -4.0).is_none());
    assert!(retained.scroll_replay(&moved).is_none());
}

#[cfg(test)]
#[path = "edit_sync_lazy_proof_planner_test.rs"]
mod lazy_proof_tests;

#[test]
fn font_capacity_changes_refuse_cursor_and_scroll_reuse() {
    let retained = synthetic_matrix(0, 5);
    assert!(retained.cursor_only_replay(&retained.key).is_ok());
    assert!(retained.scroll_replay(&synthetic_key(20, 25)).is_some());

    for change_scale in [false, true] {
        let mut cursor = retained.key.clone();
        let mut scrolled = synthetic_key(20, 25);
        if change_scale {
            cursor.glyph_matrix_row_scale = std::num::NonZeroU32::new(2).unwrap();
            scrolled.glyph_matrix_row_scale = cursor.glyph_matrix_row_scale;
        } else {
            cursor.smallest_opened_font_height = Some(12);
            scrolled.smallest_opened_font_height = Some(12);
        }
        assert!(retained.cursor_only_replay(&cursor).is_err());
        assert!(retained.scroll_replay(&scrolled).is_none());
    }
}

/// GH #840 Wave 3 (W3-3b): `CursorOnlyReplay` and `GnuNoRedisplaySkip` reuse
/// lazily cached `FaceId` slices from `RetainedWindowMatrix` instead of
/// rescanning every glyph on every replay frame, matching the raw glyph scan
/// bit-for-bit.
#[test]
fn cursor_only_and_gnu_skip_cached_face_ids_match_raw_glyph_scan() {
    let mut retained = synthetic_matrix(0, 4);
    for (row_idx, face_id) in [(0, 3u32), (1, 7u32), (2, 3u32), (3, 11u32)] {
        let mut edit = retained.matrix.edit();
        let row = MatrixRow::make_mut(&mut edit.rows[row_idx]);
        row.glyphs[GlyphArea::Text.index()].push(
            neomacs_display_protocol::glyph_matrix::Glyph::char(
                'a',
                FaceId::new(face_id),
                row.start_charpos,
            ),
        );
    }
    // Mode-line row carries a distinct face (19) not present in body rows.
    let mut edit = retained.matrix.edit();
    let ml = MatrixRow::make_mut(&mut edit.rows[4]);
    ml.glyphs[GlyphArea::Text.index()].push(neomacs_display_protocol::glyph_matrix::Glyph::char(
        '-',
        FaceId::new(19),
        0,
    ));
    drop(edit);

    let replay1 = retained
        .cursor_only_replay(&retained.key)
        .expect("cursor_only_replay 1");
    let replay2 = retained
        .cursor_only_replay(&retained.key)
        .expect("cursor_only_replay 2");
    assert!(
        std::sync::Arc::ptr_eq(&replay1.body_face_ids, &replay2.body_face_ids),
        "repeated cursor-only replays must share the cached body_face_ids Arc"
    );
    let mut cached_ids = std::collections::BTreeSet::new();
    replay1.extend_retained_face_ids(&mut cached_ids);
    assert_eq!(
        cached_ids.into_iter().collect::<Vec<_>>(),
        vec![FaceId::new(3), FaceId::new(7), FaceId::new(11)],
        "cursor-only body face IDs must match distinct non-default body glyph faces"
    );
    assert_eq!(
        replay1.retained_face_ids(),
        vec![FaceId::new(3), FaceId::new(7), FaceId::new(11)]
    );

    // GnuNoRedisplaySkip must include both body and mode-line face IDs.
    std::sync::Arc::make_mut(&mut retained.display_snapshot).regions_materialized = true;
    retained.gnu_accuracy = Some(neovm_core::window::GnuWindowAccuracy {
        buffer_id: neovm_core::buffer::BufferId(1),
        modified_tick: 1,
        overlay_modified_tick: 0,
        accessible_chars: neovm_core::buffer::CharRange::new(
            neovm_core::buffer::CharPos0::ZERO,
            neovm_core::buffer::CharPos0::new(40),
        ),
        redisplay_optimizations: neovm_core::window::RedisplayOptimizationsRevision::default(),
    });
    let chrome = crate::window_layout::SizedChromeMetrics::for_test(
        crate::window_layout::WindowChromeMetrics::from_snapshot(&retained.display_snapshot),
    );
    let skip1 = retained
        .gnu_no_redisplay_skip(chrome)
        .expect("gnu_no_redisplay_skip 1");
    let skip2 = retained
        .gnu_no_redisplay_skip(chrome)
        .expect("gnu_no_redisplay_skip 2");
    assert!(
        std::sync::Arc::ptr_eq(&skip1.cached_face_ids, &skip2.cached_face_ids),
        "repeated gnu_no_redisplay_skip calls must share the cached all_face_ids Arc"
    );
    assert_eq!(
        skip1.retained_face_ids(),
        vec![
            FaceId::new(3),
            FaceId::new(7),
            FaceId::new(11),
            FaceId::new(19)
        ]
    );
}

#[test]
fn default_line_pixel_height_matches_gnu_precedence() {
    use neovm_core::window::DisplayFrameManagerExt;
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    let buffer = eval.buffer_manager().current_buffer_id().unwrap();
    let frame = eval
        .frame_manager_mut()
        .create_frame("F1", 800, 600, buffer);
    assert!(eval.frame_manager_mut().select_frame(frame));
    let window = eval.frame_manager().get(frame).unwrap().selected_window;

    // Baseline: no buffer, default, or frame line-spacing.
    assert_eq!(default_line_pixel_height(16.0, window, buffer, &eval), 16);

    // Frame parameter fallback when buffer and default are nil.
    eval.eval_str("(modify-frame-parameters nil '((line-spacing . 5)))")
        .unwrap();
    assert_eq!(default_line_pixel_height(16.0, window, buffer, &eval), 21);

    // Default `line-spacing` overrides frame parameter when buffer-local is nil.
    eval.eval_str("(set-default 'line-spacing 0.5)").unwrap();
    assert_eq!(default_line_pixel_height(16.0, window, buffer, &eval), 24);

    // Buffer-local fixnum overrides default `line-spacing`.
    eval.eval_str("(progn (make-local-variable 'line-spacing) (setq line-spacing 16))")
        .unwrap();
    assert_eq!(default_line_pixel_height(16.0, window, buffer, &eval), 32);

    // Buffer-local float uses GNU's `(int)(f * height + 0.5)` rounding.
    eval.eval_str("(setq line-spacing 0.25)").unwrap();
    assert_eq!(default_line_pixel_height(15.0, window, buffer, &eval), 19);

    // Buffer-local `nil` falls back to default `line-spacing` (GNU xdisp.c:1605).
    eval.eval_str("(setq line-spacing nil)").unwrap();
    assert_eq!(default_line_pixel_height(16.0, window, buffer, &eval), 24);
}

#[test]
fn changed_cursor_follow_glyph_rejects_unchanged_window_reuse() {
    let previous = synthetic_key(1, 3);
    assert!(RetainedWindowKey::gnu_no_redisplay_eligible(
        &previous, &previous
    ));
    let current = RetainedWindowKey {
        cursor_follow_glyph: true,
        ..previous.clone()
    };
    assert!(!RetainedWindowKey::gnu_no_redisplay_eligible(
        &previous, &current
    ));

    let remapped = RetainedWindowKey {
        face_remapping_alist: neovm_core::window::DisplayVarFingerprint::Cached(99),
        ..previous.clone()
    };
    assert!(!RetainedWindowKey::gnu_no_redisplay_eligible(
        &previous, &remapped
    ));

    let uncacheable_remap = RetainedWindowKey {
        face_remapping_alist: neovm_core::window::DisplayVarFingerprint::Uncacheable,
        ..previous.clone()
    };
    assert!(!RetainedWindowKey::gnu_no_redisplay_eligible(
        &uncacheable_remap,
        &uncacheable_remap,
    ));
    #[cfg(debug_assertions)]
    assert!(
        uncacheable_remap.same_inputs_for_debug_assert(&uncacheable_remap),
        "same_inputs_for_debug_assert must treat Uncacheable face_remapping_alist as matching"
    );
}
