use super::*;
use crate::buffer_source::body_render::BufferSourceWalkSetupRequest;
use crate::buffer_source::loop_context::BufferSourceLoopRequestContext;
use crate::buffer_source::render_plan::BufferSourceOutputSetup;
use crate::display_row::face_state::DisplayRowMeasurementMode;
use crate::display_row::metrics::DisplayRowFallbackMetrics;
use crate::types::WindowKind;
use crate::window_layout::{WindowChromeMetrics, WindowDividerLayout, WindowLayoutBox};
use neomacs_display_protocol::types::{Color, Rect};
use neovm_core::window::{FrameId, WindowId};

fn window_params() -> WindowParams {
    WindowParams {
        space_image_catalog: None,
        platform_colors: neomacs_display_protocol::PlatformColorMap::empty_arc(),
        pending_sync_images: None,
        window_id: 1,
        buffer_id: 1,
        bounds: Rect::new(0.0, 8.0, 240.0, 120.0),
        text_bounds: Rect::new(16.0, 32.0, 160.0, 80.0),
        selected: true,
        cursor_role: crate::types::WindowCursorRole::Active,
        mode_line_active: true,
        kind: WindowKind::Main,
        left_col: 0,
        top_line: 0,
        window_start: 17,
        measurement_rows: None,
        measurement_width: None,
        source_extent: crate::types::WindowSourceExtent::Viewport,
        measurement_pixels: None,
        measurement_end_charpos: None,
        measurement_stop_after_charpos: None,
        snapshot_content_kind: neovm_core::window::SnapshotContentKind::FullPresentation,
        query_target: None,
        force_start: false,
        previous_visible_end: None,
        point: 17,
        buffer_size: 80,
        buffer_modiff: 0,
        buffer_begv: 1,
        display_line_numbers: DisplayLineNumbersMode::Off,
        hscroll: 0,
        vscroll: 0,
        wrap_mode: LineWrapMode::Wrap,
        word_wrap: false,
        word_wrap_policy: Default::default(),
        tab_width: 8,
        scroll_conservatively: 0,
        scroll_step: 0,
        scroll_minibuffer_conservatively: true,
        make_cursor_line_fully_visible: true,
        scroll_margin: neovm_core::window::ScrollMargin::default(),
        default_fg: 0x00ff_ffff,
        frame_foreground: 0x00ff_ffff,
        frame_background: 0,
        default_bg: 0,
        char_width: 8.0,
        char_height: 16.0,
        window_system: true,
        glyph_matrix_row_scale: std::num::NonZeroU32::MIN,
        glyph_matrix_rows: None,
        smallest_opened_font_height: Some(16),
        font_pixel_size: 14.0,
        image_scale_environment: Default::default(),
        font_ascent: 11.0,
        mode_line_height: 0.0,
        header_line_height: 0.0,
        tab_line_height: 0.0,
        cursor_kind: neomacs_display_protocol::frame_glyphs::CursorKind::FilledBox,
        cursor_bar_width: neomacs_display_protocol::cursor::CursorBarWidth::TWO,
        x_stretch_cursor: false,
        cursor_follow_glyph: false,
        cursor_color: 0x00ff_ffff,
        cursor_foreground: 0,
        cursor_effects: None,
        visual_cursors: Vec::new(),
        left_fringe_width: 8.0,
        right_fringe_width: 8.0,
        fringes_outside_margins: false,
        indicate_empty_lines: 2,
        show_trailing_whitespace: false,
        trailing_ws_bg: 0,
        fill_column_indicator: 3,
        fill_column_indicator_char: '|',
        fill_column_indicator_fg: 0,
        extra_line_spacing: 0.0,
        overline_margin: crate::types::OverlineMargin::GNU_DEFAULT,
        selective_display: 0,
        escape_glyph_fg: 0,
        nobreak_char_display: crate::types::NobreakDisplayMode::Literal,
        nobreak_char_fg: 0,
        glyphless_char_fg: 0,
        wrap_prefix: vec![],
        line_prefix: vec![],
        left_margin_width: 0.0,
        left_margin_columns: 0,
        right_margin_width: 0.0,
        right_margin_columns: 0,
        vertical_scroll_bar_side: None,
        horizontal_scroll_bar: false,
        scroll_bar_pixel_width: 0.0,
        scroll_bar_pixel_height: 0.0,
        bidi_paragraph_directions: Default::default(),
    }
}

fn setup_request() -> BufferSourceWalkSetupRequest {
    BufferSourceWalkSetupRequest::new(
        17,
        24.0,
        16.0,
        160.0,
        32.0,
        8.0,
        12.0,
        5,
        DisplayRowFallbackMetrics::from_default_face_extents(8.0, 16.0, 11.0),
        DisplayRowMeasurementMode::LogicalCells,
        LineWrapMode::Truncate,
        3,
        true,
        true,
        true,
        true,
        false,
        4,
        true,
        0x00ff00,
    )
}

fn geometry_request(
    params: &WindowParams,
    char_width: f32,
    char_height: f32,
    mode_line_height: f32,
    header_line_height: f32,
    tab_line_height: f32,
) -> BufferWindowGeometryRequest {
    let layout_box = WindowLayoutBox::resolve(
        params,
        WindowChromeMetrics {
            tab_line_height,
            header_line_height,
            mode_line_height,
        },
        WindowDividerLayout::without_dividers(params),
    );
    BufferWindowGeometryRequest::new(params, &layout_box, char_width, char_height)
}

#[test]
fn geometry_request_derives_text_area_and_matrix_rows() {
    let params = window_params();
    let request = geometry_request(&params, 8.0, 16.0, 12.0, 10.0, 6.0);

    // GNU uses ceil(92 / 16) font rows plus five matrix reserve rows.
    assert_eq!(request.line_number_row_capacity(), 11);

    let geometry = request.into_geometry(
        crate::display_row::walk_state::LineNumberFieldLayout::new(3, 8.0),
    );

    assert_eq!(geometry.text_x, 16.0);
    assert_eq!(geometry.text_y, 24.0);
    assert_eq!(geometry.text_width, 160.0);
    assert_eq!(geometry.text_height, 92.0);
    assert_eq!(geometry.char_width, 8.0);
    assert_eq!(geometry.char_height, 16.0);
    assert_eq!(geometry.max_rows, 6);
    assert_eq!(geometry.display_text_row_base, 2);
    assert_eq!(geometry.display_text_rows, 6);
    assert_eq!(geometry.bottom_chrome_rows, 1);
    assert_eq!(geometry.mode_line_display_row, 8);
    assert_eq!(geometry.line_number_pixel_width, 24.0);
    assert_eq!(geometry.content_x, 40.0);
    assert_eq!(geometry.matrix_columns.get(), 20);
}

#[test]
fn geometry_reserves_the_measured_line_number_face_extent() {
    let params = window_params();
    let request = geometry_request(&params, 8.0, 16.0, 12.0, 10.0, 6.0);
    let field = crate::display_row::walk_state::LineNumberFieldLayout::new(3, 21.0);

    let geometry = request.into_geometry(field);

    assert_eq!(geometry.line_number_pixel_width, 63.0);
    assert_eq!(geometry.content_x, geometry.text_x + 63.0);
}

#[test]
fn geometry_request_includes_partial_rows_for_gui_and_minibuffer() {
    let mut params = window_params();
    params.bounds.height = 15.0;
    params.text_bounds.height = 15.0;

    let ordinary = geometry_request(&params, 8.0, 16.0, 0.0, 0.0, 0.0).into_geometry(
        crate::display_row::walk_state::LineNumberFieldLayout::new(0, 8.0),
    );
    assert_eq!(ordinary.max_rows, 1);

    params.kind = WindowKind::Minibuffer;
    let minibuffer = geometry_request(&params, 8.0, 16.0, 0.0, 0.0, 0.0).into_geometry(
        crate::display_row::walk_state::LineNumberFieldLayout::new(0, 8.0),
    );
    assert_eq!(minibuffer.max_rows, 1);
}

#[test]
fn geometry_request_measures_minibuffer_up_to_max_mini_window_rows() {
    // GNU `resize_mini_window` measures the mini-window content unclamped and
    // clips only to `max-mini-window-height`. `with_max_mini_window_rows` lets
    // the walk emit up to that ceiling even when the window is one row tall.
    let mut params = window_params();
    params.kind = WindowKind::Minibuffer;
    // One physical row tall (16px), but a ceiling of 3 rows.
    params.bounds.height = 16.0;
    params.text_bounds.height = 16.0;
    let request = geometry_request(&params, 8.0, 16.0, 0.0, 0.0, 0.0).with_max_mini_window_rows(3);

    let geometry = request.into_geometry(
        crate::display_row::walk_state::LineNumberFieldLayout::new(0, 8.0),
    );

    assert_eq!(geometry.max_rows, 3);
    assert_eq!(geometry.display_text_rows, 3);
    assert_eq!(geometry.mode_line_display_row, 3);
    // The visibility bottom is lifted so the walk can emit all three rows even
    // though the window is physically one row tall.
    assert_eq!(geometry.walk_bottom_y, geometry.text_y + 3.0 * 16.0);
}

#[test]
fn geometry_request_does_not_apply_max_mini_window_rows_to_ordinary_windows() {
    let mut params = window_params();
    params.bounds.height = 16.0;
    params.text_bounds.height = 16.0;
    let request = geometry_request(&params, 8.0, 16.0, 0.0, 0.0, 0.0).with_max_mini_window_rows(5);

    let geometry = request.into_geometry(
        crate::display_row::walk_state::LineNumberFieldLayout::new(0, 8.0),
    );

    // Ordinary windows ignore the minibuffer ceiling and keep the physical
    // row count and physical visibility bottom.
    assert_eq!(geometry.max_rows, 1);
    assert_eq!(geometry.walk_bottom_y, geometry.text_y + 16.0);
}

#[test]
fn ordinary_window_vscroll_shifts_row_origin_and_keeps_full_height() {
    // GNU `w->vscroll` scrolls an ordinary window's contents UP by `vscroll`
    // pixels: the text area keeps its full height, the row-walk origin moves up
    // to `text_y - vscroll` (top-clipped first row), and one extra partially
    // visible row is exposed at the bottom.  `w->vscroll` is stored negative.
    let mut params = window_params();
    // vscroll of 8px (half a 16px row).
    params.vscroll = -8;
    // mode-line only (no header/tab) => text_height is a clean multiple of the
    // row height: 120 - 8 = 112 = 7 rows.
    let request = geometry_request(&params, 8.0, 16.0, 8.0, 0.0, 0.0);
    let geometry = request.into_geometry(
        crate::display_row::walk_state::LineNumberFieldLayout::new(0, 8.0),
    );

    // Full height is retained (NOT shrunk by vscroll) for an ordinary window.
    assert_eq!(geometry.text_y, 8.0);
    assert_eq!(geometry.text_height, 112.0);
    // The applied content-up shift and the shifted walk origin.
    assert_eq!(geometry.vscroll_px(), 8.0);
    assert_eq!(geometry.row_origin_y(), 0.0);
    // base rows (7) + one exposed bottom row = 8.
    assert_eq!(geometry.max_rows, 8);
    assert_eq!(geometry.display_text_rows, 8);
    // Walk bottom lifted to the shifted last-row edge so the extra bottom row is
    // emitted; the physical text area still ends at text_y + text_height = 120.
    assert_eq!(geometry.physical_text_bottom_y(), 120.0);
    assert_eq!(geometry.walk_bottom_y, 128.0);
    assert_eq!(
        geometry.row_origin_y() + geometry.max_rows as f32 * 16.0,
        128.0
    );
}

#[test]
fn minibuffer_vscroll_preserves_shrink_and_unshifted_origin() {
    // A minibuffer repurposes vscroll to HIDE content by shrinking the visible
    // area (vertico-posframe): the historical shrink is preserved and the origin
    // is NOT shifted (row_origin_y == text_y).
    let mut params = window_params();
    params.kind = WindowKind::Minibuffer;
    params.vscroll = -8;
    let request = geometry_request(&params, 8.0, 16.0, 8.0, 0.0, 0.0);
    let geometry = request.into_geometry(
        crate::display_row::walk_state::LineNumberFieldLayout::new(0, 8.0),
    );

    // Height IS shrunk by vscroll for a minibuffer: 112 - 8 = 104.
    assert_eq!(geometry.text_y, 8.0);
    assert_eq!(geometry.text_height, 104.0);
    // No content-up shift applied to the origin.
    assert_eq!(geometry.vscroll_px(), 0.0);
    assert_eq!(geometry.row_origin_y(), 8.0);
    // floor(104 / 16) = 6 physical rows.
    assert_eq!(geometry.max_rows, 6);
}

#[test]
fn tty_window_vscroll_keeps_historical_shrink_not_shift() {
    // The GNU content-up shift is a graphical concept; a TTY (non-window-system)
    // frame is a char-cell grid and must keep the historical behavior (vscroll
    // shrinks text_height, origin unshifted) -- byte-identical to pre-fix, so
    // "do NOT change TTY".
    let mut params = window_params();
    params.window_system = false;
    params.vscroll = -8;
    let geometry = geometry_request(&params, 8.0, 16.0, 8.0, 0.0, 0.0).into_geometry(
        crate::display_row::walk_state::LineNumberFieldLayout::new(0, 8.0),
    );

    // Shrunk like before (112 - 8 = 104); NO origin shift; physical row count.
    assert_eq!(geometry.text_height, 104.0);
    assert_eq!(geometry.vscroll_px(), 0.0);
    assert_eq!(geometry.row_origin_y(), geometry.text_y);
    assert_eq!(geometry.max_rows, 6);
    assert_eq!(geometry.walk_bottom_y, geometry.text_y + 104.0);
}

#[test]
fn ordinary_window_zero_vscroll_is_unchanged() {
    // vscroll == 0 must be byte-identical to the pre-fix behavior: no shift, no
    // extra row, visibility bottom at the physical text-area bottom.
    let params = window_params();
    assert_eq!(params.vscroll, 0);
    let geometry = geometry_request(&params, 8.0, 16.0, 8.0, 0.0, 0.0).into_geometry(
        crate::display_row::walk_state::LineNumberFieldLayout::new(0, 8.0),
    );

    assert_eq!(geometry.vscroll_px(), 0.0);
    assert_eq!(geometry.text_height, 112.0);
    assert_eq!(geometry.row_origin_y(), geometry.text_y);
    assert_eq!(geometry.max_rows, 7);
    assert_eq!(
        geometry.walk_bottom_y,
        geometry.text_y + geometry.text_height
    );
}

#[test]
fn walk_setup_initializes_source_position_and_geometry_state() {
    let setup = setup_request().into_setup();

    assert_eq!(setup.byte_idx, 0);
    assert_eq!(setup.charpos, 17);
    assert_eq!(setup.x, 24.0);
    assert_eq!(setup.col, 0);
    assert_eq!(setup.text_area_left, 16.0);
    assert_eq!(setup.window_top, 8.0);
    assert_eq!(setup.row_flags.len(), 5);
    assert_eq!(setup.row_geometry.row(), 0);
    assert_eq!(setup.row_geometry.y(), 32.0);
    assert_eq!(setup.row_geometry.height(), 16.0);
    assert_eq!(setup.row_geometry.ascent(), 11.0);
    assert_eq!(setup.row_source_start.start(), 17);
}

#[test]
fn walk_setup_applies_hscroll_prefix_and_reserved_surface_policy() {
    let setup = setup_request().into_setup();

    assert!(setup.hscroll_skip.should_skip());
    assert_eq!(setup.hscroll_skip.consumed_columns(), 0);
    assert!(setup.prefix_request.is_requested());
    assert_eq!(setup.text_append_surface.content_x(), 24.0);
    assert_eq!(setup.text_append_surface.right_edge(), 164.0);
    assert!(setup.trailing_whitespace.background().is_some());
}

#[test]
fn output_setup_derives_begin_request_and_row_limits_from_walk_setup() {
    let walk_setup = setup_request().into_setup();
    let output_setup = BufferSourceOutputSetup::new(
        FrameId(3),
        WindowId(9),
        99,
        2,
        6,
        1,
        0,
        Rect::new(0.0, 8.0, 240.0, 120.0),
        Rect::new(16.0, 32.0, 160.0, 80.0),
        Rect::new(16.0, 32.0, 160.0, 48.0),
        true,
        32.0,
        48.0,
        80.0,
        5,
        &walk_setup,
    );

    assert_eq!(output_setup.row_visibility_limit().max_rows, 5);
    assert_eq!(output_setup.row_visibility_limit().bottom_y, 80.0);
    assert_eq!(output_setup.row_limit().max_rows, 5);
    assert_eq!(output_setup.body_install_context().output_cols(), 1);
    assert_eq!(output_setup.retry_bounds().text_area_top(), 24);
    assert_eq!(output_setup.retry_bounds().text_area_bottom(), 72);
}

#[test]
fn loop_request_context_carries_buffer_and_window_policy() {
    let params = window_params();
    let walk_setup = setup_request().into_setup();
    let output_setup = BufferSourceOutputSetup::new(
        FrameId(3),
        WindowId(9),
        99,
        2,
        6,
        1,
        20,
        params.bounds,
        params.text_bounds,
        Rect::new(16.0, 32.0, 160.0, 48.0),
        params.selected,
        32.0,
        48.0,
        80.0,
        5,
        &walk_setup,
    );
    let context = BufferSourceLoopRequestContext::new(
        neovm_core::buffer::BufferId(42),
        11,
        80,
        17,
        &params,
        24.0,
        true,
        DisplayRowFallbackMetrics::from_default_face_extents(8.0, 16.0, 11.0),
        output_setup.row_visibility_limit(),
        walk_setup.row_geometry_defaults,
        2,
        5,
        output_setup.row_limit(),
        Color::from_pixel(0x00FFFFFF),
    );

    assert_eq!(context.buffer_id(), neovm_core::buffer::BufferId(42));
    assert_eq!(context.text_start_byte(), 11);
    assert_eq!(context.accessible_end(), 80);
    assert_eq!(context.selective_display(), params.selective_display);
    assert_eq!(context.tab_width(), params.tab_width);
    assert_eq!(context.row_limit(), output_setup.row_limit());
}

#[test]
fn row_prelude_request_context_carries_margin_and_prefix_policy() {
    let prefix_values =
        crate::display_row::lisp_string::DisplayRowPrefixValues::default_values(None, None);
    let context = BufferSourceRowPreludeRequestContext::new(
        DisplayLineNumbersMode::Relative,
        true,
        3,
        4,
        crate::display_row::walk_state::LineNumberFieldLayout::new(5, 8.0),
        prefix_values,
        DisplayRowFallbackMetrics::from_default_face_extents(8.0, 16.0, 12.0),
    );

    assert_eq!(context.line_number_mode(), DisplayLineNumbersMode::Relative);
    assert_eq!(context.prefix_values(), prefix_values);
    assert_eq!(context.char_width(), 8.0);
}

#[test]
fn local_display_policy_builds_row_prelude_context() {
    let prefix_values =
        crate::display_row::lisp_string::DisplayRowPrefixValues::default_values(None, None);
    let policy = BufferWindowLocalDisplayPolicy::from_parts(
        DisplayLineNumbersMode::Relative,
        false,
        3,
        prefix_values,
    );
    let context = policy.row_prelude_context(
        crate::display_row::walk_state::LineNumberFieldLayout::new(6, 8.0),
        DisplayRowFallbackMetrics::from_default_face_extents(8.0, 16.0, 12.0),
    );

    assert!(!policy.has_prefix());
    assert!(!policy.has_line_default_prefix());
    assert_eq!(context.line_number_mode(), DisplayLineNumbersMode::Relative);
    assert_eq!(context.prefix_values(), prefix_values);
    assert_eq!(context.char_width(), 8.0);
}

fn gutter_buffer() -> neovm_core::buffer::Buffer {
    use neovm_core::buffer::{Buffer, BufferId};
    use neovm_core::emacs_core::Value;

    let mut buffer = Buffer::new_standalone(BufferId(42), Value::string("*gutter-geometry*"));
    buffer.insert(&"row\n".repeat(1200));
    buffer.set_buffer_local("display-line-numbers-current-absolute", Value::T);
    buffer.set_buffer_local("display-line-numbers-width", Value::NIL);
    buffer
}

fn gutter_params() -> WindowParams {
    let mut params = window_params();
    params.bounds = Rect::new(0.0, 0.0, 80.0, 24.0);
    params.text_bounds = params.bounds;
    params.left_fringe_width = 0.0;
    params.right_fringe_width = 0.0;
    params.char_width = 1.0;
    params.char_height = 1.0;
    params.window_start = 4000;
    params.point = 4008;
    params.window_system = false;
    params
}

fn gutter_plan(
    buffer: &neovm_core::buffer::Buffer,
    params: &WindowParams,
    face_cell_width: f32,
) -> BufferWindowGeometryPlan {
    let policy = BufferWindowLocalDisplayPolicy::from_window(buffer, params);
    geometry_request(params, 1.0, 1.0, 0.0, 0.0, 0.0).into_window_plan(
        &policy,
        &RustBufferAccess::new(buffer),
        params.window_start,
        params.point,
        face_cell_width,
    )
}

#[test]
fn line_number_geometry_uses_narrowed_viewport_for_all_modes() {
    use neovm_core::buffer::EmacsByteRange;
    use neovm_core::emacs_core::Value;

    let _runtime = neovm_core::emacs_core::eval_hook_installers::new_context();
    let mut buffer = gutter_buffer();
    buffer.narrow_to_emacs_byte_range(EmacsByteRange::from_usize(4000, 4020));
    let mut params = gutter_params();
    for mode in [
        DisplayLineNumbersMode::Absolute,
        DisplayLineNumbersMode::Relative,
        DisplayLineNumbersMode::Visual,
    ] {
        params.display_line_numbers = mode;
        for (widen, columns, first_line, point_line) in
            [(Value::NIL, 4, 1, 3), (Value::T, 6, 1001, 1003)]
        {
            buffer.set_buffer_local("display-line-numbers-widen", widen);
            let plan = gutter_plan(&buffer, &params, 2.0);
            assert_eq!(
                plan.line_number_field.columns(),
                columns,
                "{mode:?}/{widen:?}"
            );
            assert_eq!(plan.geometry.line_number_pixel_width, columns as f32 * 2.0);
            let state = BufferWindowLocalDisplayPolicy::from_window(&buffer, &params)
                .initial_line_numbers(&RustBufferAccess::new(&buffer), 4000, 4008);
            assert_eq!(state.current_line(), first_line);
            assert_eq!(state.point_line(), point_line);
        }
    }
    params.display_line_numbers = DisplayLineNumbersMode::Off;
    assert_eq!(
        gutter_plan(&buffer, &params, 2.0)
            .line_number_field
            .columns(),
        0
    );

    let mut small = neovm_core::buffer::Buffer::new_standalone(
        neovm_core::buffer::BufferId(43),
        Value::string("*small-gutter*"),
    );
    small.insert("one\ntwo\nthree\nfour\nfive");
    params.display_line_numbers = DisplayLineNumbersMode::Absolute;
    params.window_start = 0;
    params.point = 8;
    // The 24-row viewport reserves two digits even for only five lines.
    assert_eq!(
        gutter_plan(&small, &params, 1.0)
            .line_number_field
            .columns(),
        4
    );
}

#[test]
fn line_number_geometry_uses_window_start_and_point_at_digit_thresholds() {
    use neovm_core::emacs_core::Value;

    let _runtime = neovm_core::emacs_core::eval_hook_installers::new_context();
    let mut buffer = gutter_buffer();
    let mut params = gutter_params();
    params.bounds.height = 4.0;
    params.text_bounds.height = 4.0;
    params.window_start = 96 * 4; // Line 97: the viewport bound is 99.
    params.point = 98 * 4;
    params.display_line_numbers = DisplayLineNumbersMode::Absolute;
    assert_eq!(
        gutter_plan(&buffer, &params, 1.0)
            .line_number_field
            .columns(),
        4
    );
    params.window_start = 97 * 4; // Line 98: the bound crosses 100.
    assert_eq!(
        gutter_plan(&buffer, &params, 1.0)
            .line_number_field
            .columns(),
        5
    );

    params.window_start = 96 * 4;
    params.display_line_numbers = DisplayLineNumbersMode::Visual;
    // Visual/current-absolute uses point's logical index, not window start.
    assert_eq!(
        gutter_plan(&buffer, &params, 1.0)
            .line_number_field
            .columns(),
        5
    );
    buffer.set_buffer_local("display-line-numbers-current-absolute", Value::NIL);
    for mode in [
        DisplayLineNumbersMode::Relative,
        DisplayLineNumbersMode::Visual,
    ] {
        params.display_line_numbers = mode;
        assert_eq!(
            gutter_plan(&buffer, &params, 1.0)
                .line_number_field
                .columns(),
            3
        );
    }
}

#[test]
fn line_number_geometry_clips_minimum_using_canonical_text_width() {
    use neovm_core::emacs_core::Value;

    let _runtime = neovm_core::emacs_core::eval_hook_installers::new_context();
    let mut buffer = gutter_buffer();
    let mut params = gutter_params();
    params.bounds.width = 20.0;
    params.text_bounds.width = 20.0;
    params.bounds.height = 4.0;
    params.text_bounds.height = 4.0;
    params.window_start = 0;
    params.point = 0;
    params.display_line_numbers = DisplayLineNumbersMode::Absolute;
    buffer.set_buffer_local("display-line-numbers-width", Value::fixnum(100));
    let plan = gutter_plan(&buffer, &params, 1.0);
    assert_eq!(plan.line_number_field.columns(), 15); // 20 - 7 digits + 2 spaces.
    assert_eq!(plan.geometry.line_number_pixel_width, 15.0);
    for width in [
        Value::fixnum(0),
        Value::fixnum(-4),
        Value::make_float(100.0),
    ] {
        buffer.set_buffer_local("display-line-numbers-width", width);
        assert_eq!(
            gutter_plan(&buffer, &params, 1.0)
                .line_number_field
                .columns(),
            3
        );
    }
}

#[test]
fn line_number_geometry_offset_shares_the_rendered_counting_origin() {
    use neovm_core::buffer::EmacsByteRange;
    use neovm_core::emacs_core::Value;

    let _runtime = neovm_core::emacs_core::eval_hook_installers::new_context();
    let mut buffer = gutter_buffer();
    buffer.narrow_to_emacs_byte_range(EmacsByteRange::from_usize(4000, 4020));
    buffer.set_buffer_local("display-line-numbers-widen", Value::NIL);
    buffer.set_buffer_local("display-line-numbers-offset", Value::fixnum(7));
    let mut params = gutter_params();
    for (mode, columns, first_line) in [
        (DisplayLineNumbersMode::Absolute, 6, 1001),
        (DisplayLineNumbersMode::Relative, 4, 1),
        (DisplayLineNumbersMode::Visual, 4, 1),
    ] {
        params.display_line_numbers = mode;
        assert_eq!(
            gutter_plan(&buffer, &params, 1.0)
                .line_number_field
                .columns(),
            columns
        );
        let state = BufferWindowLocalDisplayPolicy::from_window(&buffer, &params)
            .initial_line_numbers(&RustBufferAccess::new(&buffer), 4000, 4008);
        assert_eq!(state.current_line(), first_line);
    }
}

#[test]
fn identity_less_gui_frames_keep_line_count_matrix_capacity() {
    let mut params = window_params();
    params.bounds.height = 80.0;
    params.text_bounds.height = 80.0;
    params.smallest_opened_font_height = None;
    let request = geometry_request(&params, 8.0, 16.0, 0.0, 0.0, 0.0);
    // GNU required_matrix_height falls back to WINDOW_TOTAL_LINES when the
    // frame has no graphical display (src/dispnew.c:1758-1772): one row per
    // body pixel would exhaust the prepared-viewport row budget and make the
    // semantic capacity boundary unreachable for such frames.
    assert_eq!(request.line_number_row_capacity(), 5);
    let geometry = request.into_geometry(LineNumberFieldLayout::new(0, params.char_width));
    assert_eq!(geometry.desired_matrix_rows, None);
    assert_eq!(geometry.matrix_body_rows, geometry.display_text_rows);
}

#[test]
fn gui_gutter_matrix_capacity_does_not_change_physical_viewport_rows() {
    let mut params = window_params();
    params.bounds.height = 80.0;
    params.text_bounds.height = 80.0;
    params.smallest_opened_font_height = Some(8);
    params.glyph_matrix_row_scale = std::num::NonZeroU32::new(2).unwrap();
    let request = geometry_request(&params, 8.0, 16.0, 0.0, 0.0, 0.0);
    assert_eq!(request.line_number_row_capacity(), 25);
    let geometry = request.into_geometry(LineNumberFieldLayout::new(0, params.char_width));
    assert_eq!(geometry.max_rows, 5);
}

#[test]
fn semantic_matrix_exhaustion_is_independent_of_fixed_viewport_limits() {
    let params = window_params();
    let setup = setup_request().into_setup();
    let context = BufferSourceLoopRequestContext::new(
        neovm_core::buffer::BufferId(42),
        0,
        100,
        0,
        &params,
        0.0,
        false,
        DisplayRowFallbackMetrics::from_default_face_extents(8.0, 16.0, 11.0),
        crate::display_row::geometry::DisplayRowVisibilityLimit {
            allow_partial: true,
            max_rows: 5,
            bottom_y: 80.0,
        },
        setup.row_geometry_defaults,
        2,
        5,
        crate::display_row::geometry::DisplayRowLimit { max_rows: 5 },
        Color::from_pixel(0),
    )
    .with_desired_matrix_rows(Some(11));
    let row = |index, y| {
        crate::display_row::geometry::DisplayRowGeometryState::for_measurement_mode(
            index,
            y,
            0.0,
            1.0,
            1.0,
            DisplayRowMeasurementMode::LogicalCells,
        )
    };
    // The physical five-row budget is not a semantic matrix overflow.
    assert!(!context.glyph_matrix_capacity_exhausted(&row(5, 40.0)));
    // Two top-chrome rows make body row9 the actual matrix row11.
    assert!(!context.glyph_matrix_capacity_exhausted(&row(8, 60.0)));
    assert!(context.glyph_matrix_capacity_exhausted(&row(9, 60.0)));
    // A clipped next row and a measurement without capacity authority do not grow scale.
    assert!(!context.glyph_matrix_capacity_exhausted(&row(9, 80.0)));
    assert!(
        !context
            .with_desired_matrix_rows(None)
            .glyph_matrix_capacity_exhausted(&row(9, 60.0))
    );
}

#[test]
fn widen_body_for_shorter_face_widens_for_one_pixel_shorter_face() {
    let mut params = window_params();
    params.bounds.height = 565.0;
    params.text_bounds.height = 565.0;
    params.char_height = 19.0;
    params.smallest_opened_font_height = None;
    let request = geometry_request(&params, 10.0, 19.0, 0.0, 0.0, 0.0);
    let mut geometry = request.into_geometry(LineNumberFieldLayout::new(0, params.char_width));
    assert_eq!(geometry.matrix_body_rows, 30);
    geometry.widen_body_for_shorter_face(18.0);
    assert!(
        geometry.matrix_body_rows >= 32,
        "a 1px shorter face (18px vs 19px) saves >1 row across a 565px viewport; got {}",
        geometry.matrix_body_rows
    );
}

#[test]
fn measurement_pixels_reserves_estimated_rows_while_keeping_pixel_ceiling_914() {
    let mut params = window_params();
    params.window_system = true;
    params.char_height = 16.0;
    params.smallest_opened_font_height = Some(16);
    params.measurement_pixels = std::num::NonZeroUsize::new(1600);
    let request = geometry_request(&params, 8.0, 16.0, 0.0, 0.0, 0.0);
    let geometry = request.into_geometry(LineNumberFieldLayout::new(0, params.char_width));
    // Logical 1px-row ceiling stays 1600 so tiny-image rows never clip early.
    assert_eq!(geometry.max_rows, 1600);
    // Initial matrix reservation on GUI uses font height (1600 / 16 = 100), not 1600.
    assert_eq!(geometry.display_text_rows, 100);
    assert_eq!(geometry.matrix_body_rows, 100);

    // `measurement_pixels` is in frame units on every frame kind:
    // - Production TTY frame (`char_height = 1.0`): 48 / 1.0 = 48 rows.
    let mut tty_params = window_params();
    tty_params.window_system = false;
    tty_params.char_width = 1.0;
    tty_params.char_height = 1.0;
    tty_params.measurement_pixels = std::num::NonZeroUsize::new(48);
    let tty_geometry = geometry_request(&tty_params, 1.0, 1.0, 0.0, 0.0, 0.0)
        .into_geometry(LineNumberFieldLayout::new(0, tty_params.char_width));
    assert_eq!(tty_geometry.max_rows, 48);
    assert_eq!(tty_geometry.display_text_rows, 48);
    assert_eq!(tty_geometry.matrix_body_rows, 48);

    // - Scaled terminal-cell fixture (`char_height = 16.0`): 48 / 16.0 = 3 rows,
    //   consistent with `visibility_bottom_y` and `source_interpretation_rows`.
    let mut scaled_tty_params = window_params();
    scaled_tty_params.window_system = false;
    scaled_tty_params.char_height = 16.0;
    scaled_tty_params.measurement_pixels = std::num::NonZeroUsize::new(48);
    let scaled_tty_geometry = geometry_request(&scaled_tty_params, 8.0, 16.0, 0.0, 0.0, 0.0)
        .into_geometry(LineNumberFieldLayout::new(0, scaled_tty_params.char_width));
    assert_eq!(scaled_tty_geometry.max_rows, 48);
    assert_eq!(scaled_tty_geometry.display_text_rows, 3);
    assert_eq!(scaled_tty_geometry.matrix_body_rows, 3);
}

#[test]
fn measurement_pixels_caps_initial_growing_matrix_reservation() {
    // GH #1098: measurement_pixels walks use OutputWindowRowCapacity::Growing,
    // so a huge pixel budget must preserve `max_rows` as the logical ceiling
    // without eagerly preallocating millions of empty GlyphMatrix rows.
    let mut params = window_params();
    params.window_system = true;
    params.char_height = 16.0;
    params.smallest_opened_font_height = Some(16);
    params.measurement_pixels = std::num::NonZeroUsize::new(10_000_000);
    let geometry = geometry_request(&params, 8.0, 16.0, 0.0, 0.0, 0.0)
        .into_geometry(LineNumberFieldLayout::new(0, params.char_width));
    assert_eq!(geometry.max_rows, 10_000_000);
    assert!(
        geometry.display_text_rows <= 4096,
        "growing measurement_pixels must cap initial row reservation, got {}",
        geometry.display_text_rows
    );
    assert!(
        geometry.matrix_body_rows <= 4096,
        "growing measurement_pixels must cap initial matrix_body_rows, got {}",
        geometry.matrix_body_rows
    );
}
