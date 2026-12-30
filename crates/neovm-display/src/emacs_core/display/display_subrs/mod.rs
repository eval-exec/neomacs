//! The display-owned C14 registrar (D1 / H3a-style display registrar split).
//!
//! Signed shape (LEAD 03:4xZ / peer 03:4xZ): production-order-preserving; ONE
//! typed registrar fn per canonical display step, called by core exactly where
//! the code it replaces ran. Steps, ids and boundaries are gapsurvey canonical
//! generated canonical plan (display_segment ids, descriptive/stable).
//!
//! Batch runs call the existing localized batch registrars in their canonical
//! order; inline runs register their moved specs in canonical order. The two
//! macOS-gated ns-resource specs keep their cfg.

use crate::emacs_core::frame::{builtin_next_frame, builtin_previous_frame};
use neovm_eval::emacs_core::builtins::{
    set_frame_height_interactive_spec, set_frame_width_interactive_spec,
};
use neovm_eval::emacs_core::eval::Context;
use neovm_eval::emacs_core::subr::{
    FixedMin1, FixedMin2, FixedMin3, FixedMin4, FixedMin5, FixedMin6, FixedMin7, NoEvalPlaceholder,
    SubrSpec,
};

/// Canonical display step `terminal_shader_video_xwidget` (46 registrations;
/// the xwidget batch is present only with the `xwidgets` feature).
#[doc(hidden)]
pub fn register_terminal_shader_video_xwidget(ctx: &mut Context) {
    crate::emacs_core::neo::terminal::register_subrs(ctx);
    crate::emacs_core::shader_surface::register_subrs(ctx);
    crate::emacs_core::video::register_subrs(ctx);
    #[cfg(feature = "xwidgets")]
    crate::emacs_core::xwidget::register_subrs(ctx);
}

/// Canonical display step `buffer_text_pixel_size` (1 registrations).
const SPEC_BUFFER_TEXT_PIXEL_SIZE_00: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed4(
        "buffer-text-pixel-size",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3| {
            crate::emacs_core::xdisp::builtin_buffer_text_pixel_size(
                ctx,
                &[fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3],
            )
        },
        FixedMin4::Zero,
    ));
#[doc(hidden)]
pub fn register_buffer_text_pixel_size(ctx: &mut Context) {
    ctx.register_subr(SPEC_BUFFER_TEXT_PIXEL_SIZE_00);
}

/// Canonical display step `format_mode_line` (7 registrations).
const SPEC_FORMAT_MODE_LINE_00: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed4(
        "format-mode-line",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3| {
            crate::emacs_core::xdisp::builtin_format_mode_line_ctx(
                ctx,
                &[fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3],
            )
        },
        FixedMin4::One,
    ));
const SPEC_FORMAT_MODE_LINE_01: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "window-line-height",
        |ctx, fixed_arg_0, fixed_arg_1| crate::emacs_core::xdisp::builtin_window_line_height(
            ctx,
            &[fixed_arg_0, fixed_arg_1]
        ),
        FixedMin2::Zero,
    ))
    .placeholder(NoEvalPlaceholder::WindowLineHeight);
const SPEC_FORMAT_MODE_LINE_02: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "posn-at-point",
        |ctx, fixed_arg_0, fixed_arg_1| crate::emacs_core::xdisp::builtin_posn_at_point(
            ctx,
            &[fixed_arg_0, fixed_arg_1]
        ),
        FixedMin2::Zero,
    ));
const SPEC_FORMAT_MODE_LINE_03: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed4(
        "posn-at-x-y",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3| {
            crate::emacs_core::xdisp::builtin_posn_at_x_y(
                ctx,
                &[fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3],
            )
        },
        FixedMin4::Two,
    ));
const SPEC_FORMAT_MODE_LINE_04: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "coordinates-in-window-p",
        |ctx, fixed_arg_0, fixed_arg_1| {
            crate::emacs_core::window_cmds::builtin_coordinates_in_window_p(
                ctx,
                &[fixed_arg_0, fixed_arg_1],
            )
        },
        FixedMin2::Two,
    ));
const SPEC_FORMAT_MODE_LINE_05: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "tool-bar-height",
        |ctx, fixed_arg_0, fixed_arg_1| crate::emacs_core::xdisp::builtin_tool_bar_height_ctx(
            ctx,
            &[fixed_arg_0, fixed_arg_1]
        ),
        FixedMin2::Zero,
    ));
const SPEC_FORMAT_MODE_LINE_06: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "tab-bar-height",
        |ctx, fixed_arg_0, fixed_arg_1| crate::emacs_core::xdisp::builtin_tab_bar_height_ctx(
            ctx,
            &[fixed_arg_0, fixed_arg_1]
        ),
        FixedMin2::Zero,
    ));
#[doc(hidden)]
pub fn register_format_mode_line(ctx: &mut Context) {
    ctx.register_subr(SPEC_FORMAT_MODE_LINE_00);
    ctx.register_subr(SPEC_FORMAT_MODE_LINE_01);
    ctx.register_subr(SPEC_FORMAT_MODE_LINE_02);
    ctx.register_subr(SPEC_FORMAT_MODE_LINE_03);
    ctx.register_subr(SPEC_FORMAT_MODE_LINE_04);
    ctx.register_subr(SPEC_FORMAT_MODE_LINE_05);
    ctx.register_subr(SPEC_FORMAT_MODE_LINE_06);
}

/// Canonical display step `selected_window` (67 registrations).
const SPEC_SELECTED_WINDOW_00: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed0("selected-window", |ctx| {
        crate::emacs_core::window_cmds::builtin_selected_window(ctx, &[])
    },));
const SPEC_SELECTED_WINDOW_01: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed0("old-selected-window", |ctx| {
        crate::emacs_core::window_cmds::builtin_old_selected_window(ctx, &[])
    },))
    .requires_eval_state();
const SPEC_SELECTED_WINDOW_02: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "minibuffer-window",
        |ctx, fixed_arg_0| crate::emacs_core::window_cmds::builtin_minibuffer_window(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
const SPEC_SELECTED_WINDOW_03: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "window-parameter",
        |ctx, fixed_arg_0, fixed_arg_1| crate::emacs_core::window_cmds::builtin_window_parameter(
            ctx,
            &[fixed_arg_0, fixed_arg_1]
        ),
        FixedMin2::Two,
    ));
const SPEC_SELECTED_WINDOW_04: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "set-window-parameter",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            crate::emacs_core::window_cmds::builtin_set_window_parameter(
                ctx,
                &[fixed_arg_0, fixed_arg_1, fixed_arg_2],
            )
        },
        FixedMin3::Three,
    ));
const SPEC_SELECTED_WINDOW_05: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "window-parameters",
        |ctx, fixed_arg_0| crate::emacs_core::window_cmds::builtin_window_parameters(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
const SPEC_SELECTED_WINDOW_06: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "window-parent",
        |ctx, fixed_arg_0| crate::emacs_core::window_cmds::builtin_window_parent(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
const SPEC_SELECTED_WINDOW_07: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "window-top-child",
        |ctx, fixed_arg_0| crate::emacs_core::window_cmds::builtin_window_top_child(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
const SPEC_SELECTED_WINDOW_08: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "window-left-child",
        |ctx, fixed_arg_0| crate::emacs_core::window_cmds::builtin_window_left_child(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ))
    .requires_eval_state();
const SPEC_SELECTED_WINDOW_09: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "window-next-sibling",
        |ctx, fixed_arg_0| crate::emacs_core::window_cmds::builtin_window_next_sibling(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ))
    .requires_eval_state();
const SPEC_SELECTED_WINDOW_10: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "window-prev-sibling",
        |ctx, fixed_arg_0| crate::emacs_core::window_cmds::builtin_window_prev_sibling(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ))
    .requires_eval_state();
const SPEC_SELECTED_WINDOW_11: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "window-normal-size",
        |ctx, fixed_arg_0, fixed_arg_1| crate::emacs_core::window_cmds::builtin_window_normal_size(
            ctx,
            &[fixed_arg_0, fixed_arg_1]
        ),
        FixedMin2::Zero,
    ))
    .requires_eval_state();
const SPEC_SELECTED_WINDOW_12: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "window-display-table",
        |ctx, fixed_arg_0| crate::emacs_core::window_cmds::builtin_window_display_table(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
const SPEC_SELECTED_WINDOW_13: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "window-cursor-type",
        |ctx, fixed_arg_0| crate::emacs_core::window_cmds::builtin_window_cursor_type(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
const SPEC_SELECTED_WINDOW_14: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "window-buffer",
        |ctx, fixed_arg_0| crate::emacs_core::window_cmds::builtin_window_buffer(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
const SPEC_SELECTED_WINDOW_15: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "window-start",
        |ctx, fixed_arg_0| crate::emacs_core::window_cmds::builtin_window_start(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
const SPEC_SELECTED_WINDOW_16: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "window-end",
        |ctx, fixed_arg_0, fixed_arg_1| crate::emacs_core::window_cmds::builtin_window_end(
            ctx,
            &[fixed_arg_0, fixed_arg_1]
        ),
        FixedMin2::Zero,
    ));
const SPEC_SELECTED_WINDOW_17: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "window-point",
        |ctx, fixed_arg_0| crate::emacs_core::window_cmds::builtin_window_point(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
const SPEC_SELECTED_WINDOW_18: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "window-use-time",
        |ctx, fixed_arg_0| crate::emacs_core::window_cmds::builtin_window_use_time(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
const SPEC_SELECTED_WINDOW_19: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "window-bump-use-time",
        |ctx, fixed_arg_0| crate::emacs_core::window_cmds::builtin_window_bump_use_time(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ))
    .requires_eval_state();
const SPEC_SELECTED_WINDOW_20: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "window-old-point",
        |ctx, fixed_arg_0| crate::emacs_core::window_cmds::builtin_window_old_point(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
const SPEC_SELECTED_WINDOW_21: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "window-old-buffer",
        |ctx, fixed_arg_0| crate::emacs_core::window_cmds::builtin_window_old_buffer(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
const SPEC_SELECTED_WINDOW_22: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "window-prev-buffers",
        |ctx, fixed_arg_0| crate::emacs_core::window_cmds::builtin_window_prev_buffers(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
const SPEC_SELECTED_WINDOW_23: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "window-next-buffers",
        |ctx, fixed_arg_0| crate::emacs_core::window_cmds::builtin_window_next_buffers(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
const SPEC_SELECTED_WINDOW_24: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "window-left-column",
        |ctx, fixed_arg_0| crate::emacs_core::window_cmds::builtin_window_left_column(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
const SPEC_SELECTED_WINDOW_25: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "window-top-line",
        |ctx, fixed_arg_0| crate::emacs_core::window_cmds::builtin_window_top_line(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
const SPEC_SELECTED_WINDOW_26: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "window-pixel-left",
        |ctx, fixed_arg_0| crate::emacs_core::window_cmds::builtin_window_pixel_left(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
const SPEC_SELECTED_WINDOW_27: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "window-pixel-top",
        |ctx, fixed_arg_0| crate::emacs_core::window_cmds::builtin_window_pixel_top(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
const SPEC_SELECTED_WINDOW_28: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "window-hscroll",
        |ctx, fixed_arg_0| crate::emacs_core::window_cmds::builtin_window_hscroll(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
const SPEC_SELECTED_WINDOW_29: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "window-vscroll",
        |ctx, fixed_arg_0, fixed_arg_1| crate::emacs_core::window_cmds::builtin_window_vscroll(
            ctx,
            &[fixed_arg_0, fixed_arg_1]
        ),
        FixedMin2::Zero,
    ));
const SPEC_SELECTED_WINDOW_30: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "window-margins",
        |ctx, fixed_arg_0| crate::emacs_core::window_cmds::builtin_window_margins(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
const SPEC_SELECTED_WINDOW_31: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "window-fringes",
        |ctx, fixed_arg_0| crate::emacs_core::window_cmds::builtin_window_fringes(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
const SPEC_SELECTED_WINDOW_32: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "window-scroll-bars",
        |ctx, fixed_arg_0| crate::emacs_core::window_cmds::builtin_window_scroll_bars(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
const SPEC_SELECTED_WINDOW_33: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "window-pixel-height",
        |ctx, fixed_arg_0| crate::emacs_core::window_cmds::builtin_window_pixel_height(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
const SPEC_SELECTED_WINDOW_34: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "window-pixel-width",
        |ctx, fixed_arg_0| crate::emacs_core::window_cmds::builtin_window_pixel_width(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
const SPEC_SELECTED_WINDOW_35: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "window-body-height",
        |ctx, fixed_arg_0, fixed_arg_1| crate::emacs_core::window_cmds::builtin_window_body_height(
            ctx,
            &[fixed_arg_0, fixed_arg_1]
        ),
        FixedMin2::Zero,
    ));
const SPEC_SELECTED_WINDOW_36: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "window-body-width",
        |ctx, fixed_arg_0, fixed_arg_1| crate::emacs_core::window_cmds::builtin_window_body_width(
            ctx,
            &[fixed_arg_0, fixed_arg_1]
        ),
        FixedMin2::Zero,
    ));
const SPEC_SELECTED_WINDOW_37: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "window-text-height",
        |ctx, fixed_arg_0, fixed_arg_1| {
            crate::emacs_core::window_cmds::builtin_window_text_height(
                ctx,
                &[fixed_arg_0, fixed_arg_1],
            )
        },
        FixedMin2::Zero,
    ));
const SPEC_SELECTED_WINDOW_38: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "window-text-width",
        |ctx, fixed_arg_0, fixed_arg_1| {
            crate::emacs_core::window_cmds::builtin_window_text_width(
                ctx,
                &[fixed_arg_0, fixed_arg_1],
            )
        },
        FixedMin2::Zero,
    ));
const SPEC_SELECTED_WINDOW_39: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "window-total-height",
        |ctx, fixed_arg_0, fixed_arg_1| crate::emacs_core::window_cmds::builtin_window_total_height(
            ctx,
            &[fixed_arg_0, fixed_arg_1]
        ),
        FixedMin2::Zero,
    ));
const SPEC_SELECTED_WINDOW_40: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "window-total-width",
        |ctx, fixed_arg_0, fixed_arg_1| {
            crate::emacs_core::window_cmds::builtin_window_total_width(
                ctx,
                &[fixed_arg_0, fixed_arg_1],
            )
        },
        FixedMin2::Zero,
    ));
const SPEC_SELECTED_WINDOW_41: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "window-list",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            crate::emacs_core::window_cmds::builtin_window_list(
                ctx,
                &[fixed_arg_0, fixed_arg_1, fixed_arg_2],
            )
        },
        FixedMin3::Zero,
    ));
const SPEC_SELECTED_WINDOW_42: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "window-list-1",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            crate::emacs_core::window_cmds::builtin_window_list_1(
                ctx,
                &[fixed_arg_0, fixed_arg_1, fixed_arg_2],
            )
        },
        FixedMin3::Zero,
    ))
    .requires_eval_state();
const SPEC_SELECTED_WINDOW_43: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "get-buffer-window",
        |ctx, fixed_arg_0, fixed_arg_1| {
            crate::emacs_core::window_cmds::builtin_get_buffer_window(
                ctx,
                &[fixed_arg_0, fixed_arg_1],
            )
        },
        FixedMin2::Zero,
    ));
const SPEC_SELECTED_WINDOW_44: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "window-dedicated-p",
        |ctx, fixed_arg_0| crate::emacs_core::window_cmds::builtin_window_dedicated_p(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
const SPEC_SELECTED_WINDOW_45: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "window-minibuffer-p",
        |ctx, fixed_arg_0| crate::emacs_core::window_cmds::builtin_window_minibuffer_p(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
const SPEC_SELECTED_WINDOW_46: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "window-at",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            crate::emacs_core::window_cmds::builtin_window_at(
                ctx,
                &[fixed_arg_0, fixed_arg_1, fixed_arg_2],
            )
        },
        FixedMin3::Two,
    ))
    .requires_eval_state();
const SPEC_SELECTED_WINDOW_47: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "window-live-p",
        |ctx, fixed_arg_0| crate::emacs_core::window_cmds::builtin_window_live_p(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::One,
    ));
const SPEC_SELECTED_WINDOW_48: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "set-window-start",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            crate::emacs_core::window_cmds::builtin_set_window_start(
                ctx,
                &[fixed_arg_0, fixed_arg_1, fixed_arg_2],
            )
        },
        FixedMin3::Two,
    ));
const SPEC_SELECTED_WINDOW_49: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "set-window-hscroll",
        |ctx, fixed_arg_0, fixed_arg_1| crate::emacs_core::window_cmds::builtin_set_window_hscroll(
            ctx,
            &[fixed_arg_0, fixed_arg_1]
        ),
        FixedMin2::Two,
    ));
const SPEC_SELECTED_WINDOW_50: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "set-window-margins",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            crate::emacs_core::window_cmds::builtin_set_window_margins(
                ctx,
                &[fixed_arg_0, fixed_arg_1, fixed_arg_2],
            )
        },
        FixedMin3::Two,
    ));
const SPEC_SELECTED_WINDOW_51: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed5(
        "set-window-fringes",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3, fixed_arg_4| {
            crate::emacs_core::window_cmds::builtin_set_window_fringes(
                ctx,
                &[
                    fixed_arg_0,
                    fixed_arg_1,
                    fixed_arg_2,
                    fixed_arg_3,
                    fixed_arg_4,
                ],
            )
        },
        FixedMin5::Two,
    ));
const SPEC_SELECTED_WINDOW_52: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed4(
        "set-window-vscroll",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3| {
            crate::emacs_core::window_cmds::builtin_set_window_vscroll(
                ctx,
                &[fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3],
            )
        },
        FixedMin4::Two,
    ));
const SPEC_SELECTED_WINDOW_53: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "set-window-point",
        |ctx, fixed_arg_0, fixed_arg_1| {
            crate::emacs_core::window_cmds::builtin_set_window_point(
                ctx,
                &[fixed_arg_0, fixed_arg_1],
            )
        },
        FixedMin2::Two,
    ));
const SPEC_SELECTED_WINDOW_54: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed5(
        "split-window-internal",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3, fixed_arg_4| {
            crate::emacs_core::window_cmds::builtin_split_window_internal(
                ctx,
                &[
                    fixed_arg_0,
                    fixed_arg_1,
                    fixed_arg_2,
                    fixed_arg_3,
                    fixed_arg_4,
                ],
            )
        },
        FixedMin5::Four,
    ))
    .requires_eval_state();
const SPEC_SELECTED_WINDOW_55: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "select-window",
        |ctx, fixed_arg_0, fixed_arg_1| crate::emacs_core::window_cmds::builtin_select_window(
            ctx,
            &[fixed_arg_0, fixed_arg_1]
        ),
        FixedMin2::One,
    ));
const SPEC_SELECTED_WINDOW_56: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "scroll-up",
        |ctx, fixed_arg_0| crate::emacs_core::window_cmds::builtin_scroll_up(ctx, &[fixed_arg_0]),
        FixedMin1::Zero,
    ))
    .interactive(
        neovm_eval::emacs_core::eval::interactive_registry::BuiltinInteractiveSpec::String("^P"),
    );
const SPEC_SELECTED_WINDOW_57: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "scroll-down",
        |ctx, fixed_arg_0| crate::emacs_core::window_cmds::builtin_scroll_down(ctx, &[fixed_arg_0]),
        FixedMin1::Zero,
    ))
    .interactive(
        neovm_eval::emacs_core::eval::interactive_registry::BuiltinInteractiveSpec::String("^P"),
    );
const SPEC_SELECTED_WINDOW_58: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "scroll-left",
        |ctx, fixed_arg_0, fixed_arg_1| crate::emacs_core::window_cmds::builtin_scroll_left(
            ctx,
            &[fixed_arg_0, fixed_arg_1]
        ),
        FixedMin2::Zero,
    ))
    .interactive(
        neovm_eval::emacs_core::eval::interactive_registry::BuiltinInteractiveSpec::String("^P\np"),
    );
const SPEC_SELECTED_WINDOW_59: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "scroll-right",
        |ctx, fixed_arg_0, fixed_arg_1| crate::emacs_core::window_cmds::builtin_scroll_right(
            ctx,
            &[fixed_arg_0, fixed_arg_1]
        ),
        FixedMin2::Zero,
    ))
    .interactive(
        neovm_eval::emacs_core::eval::interactive_registry::BuiltinInteractiveSpec::String("^P\np"),
    );
const SPEC_SELECTED_WINDOW_60: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "window-resize-apply",
        |ctx, fixed_arg_0, fixed_arg_1| crate::emacs_core::window_cmds::builtin_window_resize_apply(
            ctx,
            &[fixed_arg_0, fixed_arg_1]
        ),
        FixedMin2::Zero,
    ));
const SPEC_SELECTED_WINDOW_61: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "recenter",
        |ctx, fixed_arg_0, fixed_arg_1| crate::emacs_core::window_cmds::builtin_recenter(
            ctx,
            &[fixed_arg_0, fixed_arg_1]
        ),
        FixedMin2::Zero,
    ))
    .interactive(
        neovm_eval::emacs_core::eval::interactive_registry::BuiltinInteractiveSpec::String("P\np"),
    );
const SPEC_SELECTED_WINDOW_62: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "next-window",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            crate::emacs_core::window_cmds::builtin_next_window(
                ctx,
                &[fixed_arg_0, fixed_arg_1, fixed_arg_2],
            )
        },
        FixedMin3::Zero,
    ));
const SPEC_SELECTED_WINDOW_63: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "previous-window",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            crate::emacs_core::window_cmds::builtin_previous_window(
                ctx,
                &[fixed_arg_0, fixed_arg_1, fixed_arg_2],
            )
        },
        FixedMin3::Zero,
    ));
const SPEC_SELECTED_WINDOW_64: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "set-window-buffer",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            crate::emacs_core::window_cmds::builtin_set_window_buffer(
                ctx,
                &[fixed_arg_0, fixed_arg_1, fixed_arg_2],
            )
        },
        FixedMin3::Two,
    ));
const SPEC_SELECTED_WINDOW_65: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "neomacs--record-window-navigation-intent",
        |ctx, fixed_arg_0, fixed_arg_1| {
            crate::emacs_core::window_cmds::builtin_neomacs_record_window_navigation_intent(
                ctx,
                &[fixed_arg_0, fixed_arg_1],
            )
        },
        FixedMin2::One,
    ));
const SPEC_SELECTED_WINDOW_66: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "neomacs--record-frame-navigation-intent",
        |ctx, fixed_arg_0, fixed_arg_1| {
            crate::emacs_core::window_cmds::builtin_neomacs_record_frame_navigation_intent(
                ctx,
                &[fixed_arg_0, fixed_arg_1],
            )
        },
        FixedMin2::One,
    ));
#[doc(hidden)]
pub fn register_selected_window(ctx: &mut Context) {
    ctx.register_subr(SPEC_SELECTED_WINDOW_00);
    ctx.register_subr(SPEC_SELECTED_WINDOW_01);
    ctx.register_subr(SPEC_SELECTED_WINDOW_02);
    ctx.register_subr(SPEC_SELECTED_WINDOW_03);
    ctx.register_subr(SPEC_SELECTED_WINDOW_04);
    ctx.register_subr(SPEC_SELECTED_WINDOW_05);
    ctx.register_subr(SPEC_SELECTED_WINDOW_06);
    ctx.register_subr(SPEC_SELECTED_WINDOW_07);
    ctx.register_subr(SPEC_SELECTED_WINDOW_08);
    ctx.register_subr(SPEC_SELECTED_WINDOW_09);
    ctx.register_subr(SPEC_SELECTED_WINDOW_10);
    ctx.register_subr(SPEC_SELECTED_WINDOW_11);
    ctx.register_subr(SPEC_SELECTED_WINDOW_12);
    ctx.register_subr(SPEC_SELECTED_WINDOW_13);
    ctx.register_subr(SPEC_SELECTED_WINDOW_14);
    ctx.register_subr(SPEC_SELECTED_WINDOW_15);
    ctx.register_subr(SPEC_SELECTED_WINDOW_16);
    ctx.register_subr(SPEC_SELECTED_WINDOW_17);
    ctx.register_subr(SPEC_SELECTED_WINDOW_18);
    ctx.register_subr(SPEC_SELECTED_WINDOW_19);
    ctx.register_subr(SPEC_SELECTED_WINDOW_20);
    ctx.register_subr(SPEC_SELECTED_WINDOW_21);
    ctx.register_subr(SPEC_SELECTED_WINDOW_22);
    ctx.register_subr(SPEC_SELECTED_WINDOW_23);
    ctx.register_subr(SPEC_SELECTED_WINDOW_24);
    ctx.register_subr(SPEC_SELECTED_WINDOW_25);
    ctx.register_subr(SPEC_SELECTED_WINDOW_26);
    ctx.register_subr(SPEC_SELECTED_WINDOW_27);
    ctx.register_subr(SPEC_SELECTED_WINDOW_28);
    ctx.register_subr(SPEC_SELECTED_WINDOW_29);
    ctx.register_subr(SPEC_SELECTED_WINDOW_30);
    ctx.register_subr(SPEC_SELECTED_WINDOW_31);
    ctx.register_subr(SPEC_SELECTED_WINDOW_32);
    ctx.register_subr(SPEC_SELECTED_WINDOW_33);
    ctx.register_subr(SPEC_SELECTED_WINDOW_34);
    ctx.register_subr(SPEC_SELECTED_WINDOW_35);
    ctx.register_subr(SPEC_SELECTED_WINDOW_36);
    ctx.register_subr(SPEC_SELECTED_WINDOW_37);
    ctx.register_subr(SPEC_SELECTED_WINDOW_38);
    ctx.register_subr(SPEC_SELECTED_WINDOW_39);
    ctx.register_subr(SPEC_SELECTED_WINDOW_40);
    ctx.register_subr(SPEC_SELECTED_WINDOW_41);
    ctx.register_subr(SPEC_SELECTED_WINDOW_42);
    ctx.register_subr(SPEC_SELECTED_WINDOW_43);
    ctx.register_subr(SPEC_SELECTED_WINDOW_44);
    ctx.register_subr(SPEC_SELECTED_WINDOW_45);
    ctx.register_subr(SPEC_SELECTED_WINDOW_46);
    ctx.register_subr(SPEC_SELECTED_WINDOW_47);
    ctx.register_subr(SPEC_SELECTED_WINDOW_48);
    ctx.register_subr(SPEC_SELECTED_WINDOW_49);
    ctx.register_subr(SPEC_SELECTED_WINDOW_50);
    ctx.register_subr(SPEC_SELECTED_WINDOW_51);
    ctx.register_subr(SPEC_SELECTED_WINDOW_52);
    ctx.register_subr(SPEC_SELECTED_WINDOW_53);
    ctx.register_subr(SPEC_SELECTED_WINDOW_54);
    ctx.register_subr(SPEC_SELECTED_WINDOW_55);
    ctx.register_subr(SPEC_SELECTED_WINDOW_56);
    ctx.register_subr(SPEC_SELECTED_WINDOW_57);
    ctx.register_subr(SPEC_SELECTED_WINDOW_58);
    ctx.register_subr(SPEC_SELECTED_WINDOW_59);
    ctx.register_subr(SPEC_SELECTED_WINDOW_60);
    ctx.register_subr(SPEC_SELECTED_WINDOW_61);
    ctx.register_subr(SPEC_SELECTED_WINDOW_62);
    ctx.register_subr(SPEC_SELECTED_WINDOW_63);
    ctx.register_subr(SPEC_SELECTED_WINDOW_64);
    ctx.register_subr(SPEC_SELECTED_WINDOW_65);
    ctx.register_subr(SPEC_SELECTED_WINDOW_66);
}

/// Canonical display step `selected_frame` (1 registrations).
const SPEC_SELECTED_FRAME_00: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed0("selected-frame", |ctx| {
        crate::emacs_core::frame::builtin_selected_frame(ctx, &[])
    },));
#[doc(hidden)]
pub fn register_selected_frame(ctx: &mut Context) {
    ctx.register_subr(SPEC_SELECTED_FRAME_00);
}

/// Canonical display step `next_frame` (35 registrations).
const SPEC_NEXT_FRAME_00: SubrSpec = neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
    "next-frame",
    |ctx, fixed_arg_0, fixed_arg_1| builtin_next_frame(ctx, &[fixed_arg_0, fixed_arg_1]),
    FixedMin2::Zero,
))
.placeholder(NoEvalPlaceholder::Nil);
const SPEC_NEXT_FRAME_01: SubrSpec = neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
    "previous-frame",
    |ctx, fixed_arg_0, fixed_arg_1| builtin_previous_frame(ctx, &[fixed_arg_0, fixed_arg_1]),
    FixedMin2::Zero,
))
.placeholder(NoEvalPlaceholder::Nil);
const SPEC_NEXT_FRAME_02: SubrSpec = neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
    "select-frame",
    |ctx, fixed_arg_0, fixed_arg_1| crate::emacs_core::frame::builtin_select_frame(
        ctx,
        &[fixed_arg_0, fixed_arg_1]
    ),
    FixedMin2::One,
))
.interactive(
    neovm_eval::emacs_core::eval::interactive_registry::BuiltinInteractiveSpec::String("e"),
);
const SPEC_NEXT_FRAME_03: SubrSpec = neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed0(
    "last-nonminibuffer-frame",
    |ctx| crate::emacs_core::frame::builtin_selected_frame(ctx, &[]),
));
const SPEC_NEXT_FRAME_04: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed0("visible-frame-list", |ctx| {
        crate::emacs_core::frame::builtin_visible_frame_list(ctx, &[])
    },));
const SPEC_NEXT_FRAME_05: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed0("frame-list", |ctx| {
        crate::emacs_core::frame::builtin_frame_list(ctx, &[])
    },));
const SPEC_NEXT_FRAME_06: SubrSpec = neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
    "x-create-frame",
    |ctx, fixed_arg_0| crate::emacs_core::window_cmds::builtin_x_create_frame(ctx, &[fixed_arg_0]),
    FixedMin1::One,
));
const SPEC_NEXT_FRAME_07: SubrSpec = neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
    "make-frame-visible",
    |ctx, fixed_arg_0| crate::emacs_core::frame::builtin_make_frame_visible(ctx, &[fixed_arg_0]),
    FixedMin1::Zero,
))
.interactive(
    neovm_eval::emacs_core::eval::interactive_registry::BuiltinInteractiveSpec::String(""),
);
const SPEC_NEXT_FRAME_08: SubrSpec = neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
    "iconify-frame",
    |ctx, fixed_arg_0| crate::emacs_core::frame::builtin_iconify_frame(ctx, &[fixed_arg_0]),
    FixedMin1::Zero,
))
.interactive(
    neovm_eval::emacs_core::eval::interactive_registry::BuiltinInteractiveSpec::String(""),
);
const SPEC_NEXT_FRAME_09: SubrSpec = neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
    "delete-frame",
    |ctx, fixed_arg_0, fixed_arg_1| crate::emacs_core::frame::builtin_delete_frame(
        ctx,
        &[fixed_arg_0, fixed_arg_1]
    ),
    FixedMin2::Zero,
))
.interactive(
    neovm_eval::emacs_core::eval::interactive_registry::BuiltinInteractiveSpec::String(""),
);
const SPEC_NEXT_FRAME_10: SubrSpec = neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
    "frame-char-height",
    |ctx, fixed_arg_0| crate::emacs_core::frame::builtin_frame_char_height(ctx, &[fixed_arg_0]),
    FixedMin1::Zero,
));
const SPEC_NEXT_FRAME_11: SubrSpec = neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
    "frame-char-width",
    |ctx, fixed_arg_0| crate::emacs_core::frame::builtin_frame_char_width(ctx, &[fixed_arg_0]),
    FixedMin1::Zero,
));
const SPEC_NEXT_FRAME_12: SubrSpec = neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
    "frame-native-height",
    |ctx, fixed_arg_0| crate::emacs_core::frame::builtin_frame_native_height(ctx, &[fixed_arg_0]),
    FixedMin1::Zero,
));
const SPEC_NEXT_FRAME_13: SubrSpec = neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
    "frame-native-width",
    |ctx, fixed_arg_0| crate::emacs_core::frame::builtin_frame_native_width(ctx, &[fixed_arg_0]),
    FixedMin1::Zero,
));
const SPEC_NEXT_FRAME_14: SubrSpec = neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
    "frame-text-cols",
    |ctx, fixed_arg_0| crate::emacs_core::frame::builtin_frame_text_cols(ctx, &[fixed_arg_0]),
    FixedMin1::Zero,
));
const SPEC_NEXT_FRAME_15: SubrSpec = neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
    "frame-text-height",
    |ctx, fixed_arg_0| crate::emacs_core::frame::builtin_frame_text_height(ctx, &[fixed_arg_0]),
    FixedMin1::Zero,
));
const SPEC_NEXT_FRAME_16: SubrSpec = neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
    "frame-text-lines",
    |ctx, fixed_arg_0| crate::emacs_core::frame::builtin_frame_text_lines(ctx, &[fixed_arg_0]),
    FixedMin1::Zero,
));
const SPEC_NEXT_FRAME_17: SubrSpec = neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
    "frame-text-width",
    |ctx, fixed_arg_0| crate::emacs_core::frame::builtin_frame_text_width(ctx, &[fixed_arg_0]),
    FixedMin1::Zero,
));
const SPEC_NEXT_FRAME_18: SubrSpec = neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
    "frame-total-cols",
    |ctx, fixed_arg_0| crate::emacs_core::frame::builtin_frame_total_cols(ctx, &[fixed_arg_0]),
    FixedMin1::Zero,
));
const SPEC_NEXT_FRAME_19: SubrSpec = neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
    "frame-total-lines",
    |ctx, fixed_arg_0| crate::emacs_core::frame::builtin_frame_total_lines(ctx, &[fixed_arg_0]),
    FixedMin1::Zero,
));
const SPEC_NEXT_FRAME_20: SubrSpec = neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
    "frame-position",
    |ctx, fixed_arg_0| crate::emacs_core::frame::builtin_frame_position(ctx, &[fixed_arg_0]),
    FixedMin1::Zero,
));
const SPEC_NEXT_FRAME_21: SubrSpec = neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
    "frame-parameters",
    |ctx, fixed_arg_0| crate::emacs_core::frame::builtin_frame_parameters(ctx, &[fixed_arg_0]),
    FixedMin1::Zero,
));
const SPEC_NEXT_FRAME_22: SubrSpec = neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed4(
    "set-frame-height",
    |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3| {
        crate::emacs_core::frame::builtin_set_frame_height(
            ctx,
            &[fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3],
        )
    },
    FixedMin4::Two,
))
.interactive(
    neovm_eval::emacs_core::eval::interactive_registry::BuiltinInteractiveSpec::Form(
        set_frame_height_interactive_spec,
    ),
);
const SPEC_NEXT_FRAME_23: SubrSpec = neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed4(
    "set-frame-width",
    |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3| {
        crate::emacs_core::frame::builtin_set_frame_width(
            ctx,
            &[fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3],
        )
    },
    FixedMin4::Two,
))
.interactive(
    neovm_eval::emacs_core::eval::interactive_registry::BuiltinInteractiveSpec::Form(
        set_frame_width_interactive_spec,
    ),
);
const SPEC_NEXT_FRAME_24: SubrSpec = neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed4(
    "set-frame-size",
    |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3| {
        crate::emacs_core::frame::builtin_set_frame_size(
            ctx,
            &[fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3],
        )
    },
    FixedMin4::Three,
));
const SPEC_NEXT_FRAME_25: SubrSpec = neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed3(
    "set-frame-position",
    |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
        crate::emacs_core::frame::builtin_set_frame_position(
            ctx,
            &[fixed_arg_0, fixed_arg_1, fixed_arg_2],
        )
    },
    FixedMin3::Three,
));
const SPEC_NEXT_FRAME_26: SubrSpec = neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
    "frame-visible-p",
    |ctx, fixed_arg_0| crate::emacs_core::frame::builtin_frame_visible_p(ctx, &[fixed_arg_0]),
    FixedMin1::One,
));
const SPEC_NEXT_FRAME_27: SubrSpec = neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
    "frame-live-p",
    |ctx, fixed_arg_0| crate::emacs_core::frame::builtin_frame_live_p(ctx, &[fixed_arg_0]),
    FixedMin1::One,
));
const SPEC_NEXT_FRAME_28: SubrSpec = neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
    "frame-initial-p",
    |ctx, fixed_arg_0| crate::emacs_core::terminal::pure::builtin_frame_initial_p(
        ctx,
        &[fixed_arg_0]
    ),
    FixedMin1::Zero,
));
const SPEC_NEXT_FRAME_29: SubrSpec = neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
    "frame-first-window",
    |ctx, fixed_arg_0| crate::emacs_core::window_cmds::builtin_frame_first_window(
        ctx,
        &[fixed_arg_0]
    ),
    FixedMin1::Zero,
));
const SPEC_NEXT_FRAME_30: SubrSpec = neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
    "frame-root-window",
    |ctx, fixed_arg_0| crate::emacs_core::window_cmds::builtin_frame_root_window(
        ctx,
        &[fixed_arg_0]
    ),
    FixedMin1::Zero,
));
const SPEC_NEXT_FRAME_31: SubrSpec = neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
    "windowp",
    |ctx, fixed_arg_0| crate::emacs_core::window_cmds::builtin_windowp(ctx, &[fixed_arg_0]),
    FixedMin1::One,
));
const SPEC_NEXT_FRAME_32: SubrSpec = neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
    "window-valid-p",
    |ctx, fixed_arg_0| crate::emacs_core::window_cmds::builtin_window_valid_p(ctx, &[fixed_arg_0]),
    FixedMin1::One,
));
const SPEC_NEXT_FRAME_33: SubrSpec = neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
    "framep",
    |ctx, fixed_arg_0| crate::emacs_core::frame::builtin_framep(ctx, &[fixed_arg_0]),
    FixedMin1::One,
));
const SPEC_NEXT_FRAME_34: SubrSpec = neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
    "window-frame",
    |ctx, fixed_arg_0| crate::emacs_core::window_cmds::builtin_window_frame(ctx, &[fixed_arg_0]),
    FixedMin1::Zero,
));
#[doc(hidden)]
pub fn register_next_frame(ctx: &mut Context) {
    ctx.register_subr(SPEC_NEXT_FRAME_00);
    ctx.register_subr(SPEC_NEXT_FRAME_01);
    ctx.register_subr(SPEC_NEXT_FRAME_02);
    ctx.register_subr(SPEC_NEXT_FRAME_03);
    ctx.register_subr(SPEC_NEXT_FRAME_04);
    ctx.register_subr(SPEC_NEXT_FRAME_05);
    ctx.register_subr(SPEC_NEXT_FRAME_06);
    ctx.register_subr(SPEC_NEXT_FRAME_07);
    ctx.register_subr(SPEC_NEXT_FRAME_08);
    ctx.register_subr(SPEC_NEXT_FRAME_09);
    ctx.register_subr(SPEC_NEXT_FRAME_10);
    ctx.register_subr(SPEC_NEXT_FRAME_11);
    ctx.register_subr(SPEC_NEXT_FRAME_12);
    ctx.register_subr(SPEC_NEXT_FRAME_13);
    ctx.register_subr(SPEC_NEXT_FRAME_14);
    ctx.register_subr(SPEC_NEXT_FRAME_15);
    ctx.register_subr(SPEC_NEXT_FRAME_16);
    ctx.register_subr(SPEC_NEXT_FRAME_17);
    ctx.register_subr(SPEC_NEXT_FRAME_18);
    ctx.register_subr(SPEC_NEXT_FRAME_19);
    ctx.register_subr(SPEC_NEXT_FRAME_20);
    ctx.register_subr(SPEC_NEXT_FRAME_21);
    ctx.register_subr(SPEC_NEXT_FRAME_22);
    ctx.register_subr(SPEC_NEXT_FRAME_23);
    ctx.register_subr(SPEC_NEXT_FRAME_24);
    ctx.register_subr(SPEC_NEXT_FRAME_25);
    ctx.register_subr(SPEC_NEXT_FRAME_26);
    ctx.register_subr(SPEC_NEXT_FRAME_27);
    ctx.register_subr(SPEC_NEXT_FRAME_28);
    ctx.register_subr(SPEC_NEXT_FRAME_29);
    ctx.register_subr(SPEC_NEXT_FRAME_30);
    ctx.register_subr(SPEC_NEXT_FRAME_31);
    ctx.register_subr(SPEC_NEXT_FRAME_32);
    ctx.register_subr(SPEC_NEXT_FRAME_33);
    ctx.register_subr(SPEC_NEXT_FRAME_34);
}

/// Canonical display step `x_open_connection` (14 registrations).
const SPEC_X_OPEN_CONNECTION_00: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "x-open-connection",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            crate::emacs_core::display::builtin_x_open_connection(
                ctx,
                &[fixed_arg_0, fixed_arg_1, fixed_arg_2],
            )
        },
        FixedMin3::One,
    ));
const SPEC_X_OPEN_CONNECTION_01: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed4(
        "x-get-resource",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3| {
            crate::emacs_core::display::builtin_x_get_resource(
                ctx,
                &[fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3],
            )
        },
        FixedMin4::Two,
    ));
#[cfg(target_os = "macos")]
const SPEC_X_OPEN_CONNECTION_02: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "ns-get-resource",
        |ctx, fixed_arg_0, fixed_arg_1| crate::emacs_core::display::builtin_ns_get_resource(
            ctx,
            &[fixed_arg_0, fixed_arg_1]
        ),
        FixedMin2::Two,
    ));
#[cfg(target_os = "macos")]
const SPEC_X_OPEN_CONNECTION_03: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "ns-set-resource",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            crate::emacs_core::display::builtin_ns_set_resource(
                ctx,
                &[fixed_arg_0, fixed_arg_1, fixed_arg_2],
            )
        },
        FixedMin3::Three,
    ));
#[cfg(target_os = "macos")]
const SPEC_X_OPEN_CONNECTION_NS_HIDE_OTHERS: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed0("ns-hide-others", |ctx| {
        crate::emacs_core::display::builtin_ns_hide_others(ctx, &[])
    },));
#[cfg(target_os = "macos")]
const SPEC_X_OPEN_CONNECTION_NS_HIDE_EMACS: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "ns-hide-emacs",
        |ctx, fixed_arg_0| crate::emacs_core::display::builtin_ns_hide_emacs(ctx, &[fixed_arg_0]),
        FixedMin1::One,
    ));
#[cfg(target_os = "macos")]
const SPEC_X_OPEN_CONNECTION_NS_READ_FILE_NAME: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed5(
        "ns-read-file-name",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3, fixed_arg_4| {
            crate::emacs_core::display::builtin_ns_read_file_name(
                ctx,
                &[
                    fixed_arg_0,
                    fixed_arg_1,
                    fixed_arg_2,
                    fixed_arg_3,
                    fixed_arg_4,
                ],
            )
        },
        FixedMin5::One,
    ));
#[cfg(target_os = "macos")]
const SPEC_X_OPEN_CONNECTION_NS_POPUP_COLOR_PANEL: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "ns-popup-color-panel",
        |ctx, fixed_arg_0| crate::emacs_core::display::builtin_ns_popup_color_panel(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ))
    .interactive(
        neovm_eval::emacs_core::eval::interactive_registry::BuiltinInteractiveSpec::String(""),
    );
#[cfg(target_os = "macos")]
const SPEC_X_OPEN_CONNECTION_NS_SHOW_CHARACTER_PALETTE: SubrSpec = neovm_eval::emacs_core::subr::world_subr!(
    SubrSpec::fixed0("ns-show-character-palette", |ctx| {
        crate::emacs_core::display::builtin_ns_show_character_palette(ctx, &[])
    },)
);
#[cfg(target_os = "macos")]
const SPEC_X_OPEN_CONNECTION_X_SELECT_FONT: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "x-select-font",
        |ctx, fixed_arg_0, fixed_arg_1| crate::emacs_core::display::builtin_x_select_font(
            ctx,
            &[fixed_arg_0, fixed_arg_1]
        ),
        FixedMin2::Zero,
    ));
#[cfg(target_os = "macos")]
const SPEC_X_OPEN_CONNECTION_NS_BADGE: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "ns-badge",
        |ctx, fixed_arg_0| crate::emacs_core::display::builtin_ns_badge(ctx, &[fixed_arg_0]),
        FixedMin1::One,
    ));
#[cfg(target_os = "macos")]
const SPEC_X_OPEN_CONNECTION_NS_REQUEST_USER_ATTENTION: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "ns-request-user-attention",
        |ctx, fixed_arg_0| crate::emacs_core::display::builtin_ns_request_user_attention(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::One,
    ));
#[cfg(target_os = "macos")]
const SPEC_X_OPEN_CONNECTION_NS_PROGRESS_INDICATOR: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "ns-progress-indicator",
        |ctx, fixed_arg_0| crate::emacs_core::display::builtin_ns_progress_indicator(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::One,
    ));
#[cfg(target_os = "macos")]
const SPEC_X_OPEN_CONNECTION_NS_DO_APPLESCRIPT: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "ns-do-applescript",
        |ctx, fixed_arg_0| crate::emacs_core::display::builtin_ns_do_applescript(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::One,
    ));
#[cfg(target_os = "macos")]
const SPEC_X_OPEN_CONNECTION_NS_FRAME_LIST_Z_ORDER: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "ns-frame-list-z-order",
        |ctx, fixed_arg_0| crate::emacs_core::window_cmds::builtin_ns_frame_list_z_order(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
#[cfg(target_os = "macos")]
const SPEC_X_OPEN_CONNECTION_NS_FRAME_RESTACK: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "ns-frame-restack",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            crate::emacs_core::window_cmds::builtin_ns_frame_restack(
                ctx,
                &[fixed_arg_0, fixed_arg_1, fixed_arg_2],
            )
        },
        FixedMin3::Two,
    ));
const SPEC_X_OPEN_CONNECTION_NEOMACS_FRAME_LIST_Z_ORDER: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "neomacs-frame-list-z-order",
        |ctx, fixed_arg_0| crate::emacs_core::window_cmds::builtin_neomacs_frame_list_z_order(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
const SPEC_X_OPEN_CONNECTION_NEOMACS_FRAME_RESTACK: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "neomacs-frame-restack",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            crate::emacs_core::window_cmds::builtin_neomacs_frame_restack(
                ctx,
                &[fixed_arg_0, fixed_arg_1, fixed_arg_2],
            )
        },
        FixedMin3::Two,
    ));
#[cfg(windows)]
const SPEC_X_OPEN_CONNECTION_W32_FRAME_LIST_Z_ORDER: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "w32-frame-list-z-order",
        |ctx, fixed_arg_0| crate::emacs_core::display::builtin_w32_frame_list_z_order(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
#[cfg(windows)]
const SPEC_X_OPEN_CONNECTION_W32_FRAME_RESTACK: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "w32-frame-restack",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            crate::emacs_core::display::builtin_w32_frame_restack(
                ctx,
                &[fixed_arg_0, fixed_arg_1, fixed_arg_2],
            )
        },
        FixedMin3::Two,
    ));
#[cfg(target_os = "macos")]
const SPEC_X_OPEN_CONNECTION_NS_LIST_SERVICES: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed0("ns-list-services", |_ctx| {
        crate::emacs_core::display::builtin_ns_list_services(&[])
    }));
#[cfg(target_os = "macos")]
const SPEC_X_OPEN_CONNECTION_NS_PERFORM_SERVICE: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "ns-perform-service",
        |ctx, fixed_arg_0, fixed_arg_1| crate::emacs_core::display::builtin_ns_perform_service(
            ctx,
            &[fixed_arg_0, fixed_arg_1]
        ),
        FixedMin2::Two,
    ));
const SPEC_X_OPEN_CONNECTION_04: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed5(
        "x-list-fonts",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3, fixed_arg_4| {
            crate::emacs_core::display::builtin_x_list_fonts(
                ctx,
                &[
                    fixed_arg_0,
                    fixed_arg_1,
                    fixed_arg_2,
                    fixed_arg_3,
                    fixed_arg_4,
                ],
            )
        },
        FixedMin5::One,
    ));
const SPEC_X_OPEN_CONNECTION_05: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "window-system",
        |ctx, fixed_arg_0| crate::emacs_core::display::builtin_window_system(ctx, &[fixed_arg_0]),
        FixedMin1::Zero,
    ))
    .requires_eval_state();
const SPEC_X_OPEN_CONNECTION_06: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "x-server-version",
        |ctx, fixed_arg_0| crate::emacs_core::display::builtin_x_server_version(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
#[cfg(not(any(windows, target_os = "macos")))]
const SPEC_X_OPEN_CONNECTION_07: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "x-server-input-extension-version",
        |ctx, fixed_arg_0| {
            crate::emacs_core::display::builtin_x_server_input_extension_version(
                ctx,
                &[fixed_arg_0],
            )
        },
        FixedMin1::Zero,
    ));
const SPEC_X_OPEN_CONNECTION_08: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "x-server-vendor",
        |ctx, fixed_arg_0| crate::emacs_core::display::builtin_x_server_vendor(ctx, &[fixed_arg_0]),
        FixedMin1::Zero,
    ));
const SPEC_X_OPEN_CONNECTION_09: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "x-display-mm-height",
        |ctx, fixed_arg_0| crate::emacs_core::display::builtin_x_display_mm_height(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
const SPEC_X_OPEN_CONNECTION_10: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "x-display-mm-width",
        |ctx, fixed_arg_0| crate::emacs_core::display::builtin_x_display_mm_width(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
const SPEC_X_OPEN_CONNECTION_11: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "x-display-planes",
        |ctx, fixed_arg_0| crate::emacs_core::display::builtin_x_display_planes(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
const SPEC_X_OPEN_CONNECTION_12: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "x-display-screens",
        |ctx, fixed_arg_0| crate::emacs_core::display::builtin_x_display_screens(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
const SPEC_X_OPEN_CONNECTION_13: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "x-close-connection",
        |ctx, fixed_arg_0| crate::emacs_core::display::builtin_x_close_connection(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::One,
    ));
#[doc(hidden)]
pub fn register_x_open_connection(ctx: &mut Context) {
    ctx.register_subr(SPEC_X_OPEN_CONNECTION_00);
    ctx.register_subr(SPEC_X_OPEN_CONNECTION_01);
    #[cfg(target_os = "macos")]
    ctx.register_subr(SPEC_X_OPEN_CONNECTION_02);
    #[cfg(target_os = "macos")]
    ctx.register_subr(SPEC_X_OPEN_CONNECTION_03);
    #[cfg(target_os = "macos")]
    ctx.register_subr(SPEC_X_OPEN_CONNECTION_NS_HIDE_OTHERS);
    #[cfg(target_os = "macos")]
    ctx.register_subr(SPEC_X_OPEN_CONNECTION_NS_HIDE_EMACS);
    #[cfg(target_os = "macos")]
    ctx.register_subr(SPEC_X_OPEN_CONNECTION_NS_READ_FILE_NAME);
    #[cfg(target_os = "macos")]
    ctx.register_subr(SPEC_X_OPEN_CONNECTION_NS_POPUP_COLOR_PANEL);
    #[cfg(target_os = "macos")]
    ctx.register_subr(SPEC_X_OPEN_CONNECTION_NS_SHOW_CHARACTER_PALETTE);
    #[cfg(target_os = "macos")]
    ctx.register_subr(SPEC_X_OPEN_CONNECTION_X_SELECT_FONT);
    #[cfg(target_os = "macos")]
    ctx.register_subr(SPEC_X_OPEN_CONNECTION_NS_BADGE);
    #[cfg(target_os = "macos")]
    ctx.register_subr(SPEC_X_OPEN_CONNECTION_NS_REQUEST_USER_ATTENTION);
    #[cfg(target_os = "macos")]
    ctx.register_subr(SPEC_X_OPEN_CONNECTION_NS_PROGRESS_INDICATOR);
    #[cfg(target_os = "macos")]
    ctx.register_subr(SPEC_X_OPEN_CONNECTION_NS_DO_APPLESCRIPT);
    #[cfg(target_os = "macos")]
    ctx.register_subr(SPEC_X_OPEN_CONNECTION_NS_LIST_SERVICES);
    #[cfg(target_os = "macos")]
    ctx.register_subr(SPEC_X_OPEN_CONNECTION_NS_PERFORM_SERVICE);
    #[cfg(target_os = "macos")]
    ctx.register_subr(SPEC_X_OPEN_CONNECTION_NS_FRAME_LIST_Z_ORDER);
    #[cfg(target_os = "macos")]
    ctx.register_subr(SPEC_X_OPEN_CONNECTION_NS_FRAME_RESTACK);
    ctx.register_subr(SPEC_X_OPEN_CONNECTION_NEOMACS_FRAME_LIST_Z_ORDER);
    ctx.register_subr(SPEC_X_OPEN_CONNECTION_NEOMACS_FRAME_RESTACK);
    #[cfg(windows)]
    ctx.register_subr(SPEC_X_OPEN_CONNECTION_W32_FRAME_LIST_Z_ORDER);
    #[cfg(windows)]
    ctx.register_subr(SPEC_X_OPEN_CONNECTION_W32_FRAME_RESTACK);
    ctx.register_subr(SPEC_X_OPEN_CONNECTION_04);
    ctx.register_subr(SPEC_X_OPEN_CONNECTION_05);
    ctx.register_subr(SPEC_X_OPEN_CONNECTION_06);
    #[cfg(not(any(windows, target_os = "macos")))]
    ctx.register_subr(SPEC_X_OPEN_CONNECTION_07);
    ctx.register_subr(SPEC_X_OPEN_CONNECTION_08);
    ctx.register_subr(SPEC_X_OPEN_CONNECTION_09);
    ctx.register_subr(SPEC_X_OPEN_CONNECTION_10);
    ctx.register_subr(SPEC_X_OPEN_CONNECTION_11);
    ctx.register_subr(SPEC_X_OPEN_CONNECTION_12);
    ctx.register_subr(SPEC_X_OPEN_CONNECTION_13);
}

/// Canonical display step `face_font` (1 registrations).
const SPEC_FACE_FONT_00: SubrSpec = neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed3(
    "face-font",
    |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| crate::emacs_core::xfaces::builtin_face_font(
        ctx,
        &[fixed_arg_0, fixed_arg_1, fixed_arg_2]
    ),
    FixedMin3::One,
));
#[doc(hidden)]
pub fn register_face_font(ctx: &mut Context) {
    ctx.register_subr(SPEC_FACE_FONT_00);
}

/// Canonical display step `frame_parameter` (21 registrations).
const SPEC_FRAME_PARAMETER_00: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "frame-parameter",
        |ctx, fixed_arg_0, fixed_arg_1| crate::emacs_core::frame::builtin_frame_parameter(
            ctx,
            &[fixed_arg_0, fixed_arg_1]
        ),
        FixedMin2::Two,
    ));
const SPEC_FRAME_PARAMETER_01: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "send-string-to-terminal",
        |ctx, fixed_arg_0, fixed_arg_1| {
            crate::emacs_core::dispnew::pure::builtin_send_string_to_terminal(
                ctx,
                &[fixed_arg_0, fixed_arg_1],
            )
        },
        FixedMin2::One,
    ));
const SPEC_FRAME_PARAMETER_02: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "internal-show-cursor",
        |ctx, fixed_arg_0, fixed_arg_1| {
            crate::emacs_core::dispnew::pure::builtin_internal_show_cursor(
                ctx,
                &[fixed_arg_0, fixed_arg_1],
            )
        },
        FixedMin2::Two,
    ));
const SPEC_FRAME_PARAMETER_03: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "internal-show-cursor-p",
        |ctx, fixed_arg_0| crate::emacs_core::dispnew::pure::builtin_internal_show_cursor_p(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
const SPEC_FRAME_PARAMETER_04: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "redraw-frame",
        |ctx, fixed_arg_0| crate::emacs_core::dispnew::pure::builtin_redraw_frame(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
const SPEC_FRAME_PARAMETER_05: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "display-supports-face-attributes-p",
        |ctx, fixed_arg_0, fixed_arg_1| {
            crate::emacs_core::display::builtin_display_supports_face_attributes_p(
                ctx,
                &[fixed_arg_0, fixed_arg_1],
            )
        },
        FixedMin2::One,
    ));
const SPEC_FRAME_PARAMETER_06: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "terminal-name",
        |ctx, fixed_arg_0| crate::emacs_core::terminal::pure::builtin_terminal_name(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ))
    .requires_eval_state();
const SPEC_FRAME_PARAMETER_07: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "terminal-live-p",
        |ctx, fixed_arg_0| crate::emacs_core::terminal::pure::builtin_terminal_live_p(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::One,
    ))
    .requires_eval_state();
const SPEC_FRAME_PARAMETER_08: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "terminal-parameter",
        |ctx, fixed_arg_0, fixed_arg_1| {
            crate::emacs_core::terminal::pure::builtin_terminal_parameter(
                ctx,
                &[fixed_arg_0, fixed_arg_1],
            )
        },
        FixedMin2::Two,
    ));
const SPEC_FRAME_PARAMETER_09: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "terminal-parameters",
        |ctx, fixed_arg_0| crate::emacs_core::terminal::pure::builtin_terminal_parameters(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
const SPEC_FRAME_PARAMETER_10: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "set-terminal-parameter",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            crate::emacs_core::terminal::pure::builtin_set_terminal_parameter(
                ctx,
                &[fixed_arg_0, fixed_arg_1, fixed_arg_2],
            )
        },
        FixedMin3::Three,
    ));
const SPEC_FRAME_PARAMETER_11: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "tty-type",
        |ctx, fixed_arg_0| crate::emacs_core::terminal::pure::builtin_tty_type(ctx, &[fixed_arg_0]),
        FixedMin1::Zero,
    ));
const SPEC_FRAME_PARAMETER_12: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "tty-top-frame",
        |ctx, fixed_arg_0| crate::emacs_core::terminal::pure::builtin_tty_top_frame(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
const SPEC_FRAME_PARAMETER_13: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "tty-display-color-p",
        |ctx, fixed_arg_0| crate::emacs_core::terminal::pure::builtin_tty_display_color_p(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
const SPEC_FRAME_PARAMETER_14: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "tty-display-color-cells",
        |ctx, fixed_arg_0| crate::emacs_core::terminal::pure::builtin_tty_display_color_cells(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
const SPEC_FRAME_PARAMETER_15: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "tty-no-underline",
        |ctx, fixed_arg_0| crate::emacs_core::terminal::pure::builtin_tty_no_underline(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
const SPEC_FRAME_PARAMETER_16: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "controlling-tty-p",
        |ctx, fixed_arg_0| crate::emacs_core::terminal::pure::builtin_controlling_tty_p(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
const SPEC_FRAME_PARAMETER_17: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "suspend-tty",
        |ctx, fixed_arg_0| crate::emacs_core::terminal::pure::builtin_suspend_tty(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
const SPEC_FRAME_PARAMETER_18: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "resume-tty",
        |ctx, fixed_arg_0| crate::emacs_core::terminal::pure::builtin_resume_tty(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
const SPEC_FRAME_PARAMETER_19: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "frame-terminal",
        |ctx, fixed_arg_0| crate::emacs_core::terminal::pure::builtin_frame_terminal(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
#[cfg(not(any(windows, target_os = "macos")))]
const SPEC_FRAME_PARAMETER_20: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "x-display-monitor-attributes-list",
        |ctx, fixed_arg_0| {
            crate::emacs_core::display::builtin_x_display_monitor_attributes_list(
                ctx,
                std::slice::from_ref(&fixed_arg_0),
            )
        },
        FixedMin1::Zero,
    ));
#[cfg(windows)]
const SPEC_FRAME_PARAMETER_W32_USE_VIRTUAL_TERMINAL_P: SubrSpec = neovm_eval::emacs_core::subr::world_subr!(
    SubrSpec::fixed0("w32-use-virtual-terminal-p", |ctx| {
        crate::emacs_core::terminal::w32console::builtin_w32_use_virtual_terminal_p(ctx, &[])
    },)
);
#[cfg(windows)]
const SPEC_FRAME_PARAMETER_GET_SCREEN_COLOR: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "get-screen-color",
        |ctx, fixed_arg_0| crate::emacs_core::terminal::w32console::builtin_get_screen_color(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
#[cfg(windows)]
const SPEC_FRAME_PARAMETER_SET_SCREEN_COLOR: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "set-screen-color",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            crate::emacs_core::terminal::w32console::builtin_set_screen_color(
                ctx,
                &[fixed_arg_0, fixed_arg_1, fixed_arg_2],
            )
        },
        FixedMin3::Two,
    ));
#[cfg(windows)]
const SPEC_FRAME_PARAMETER_SET_MESSAGE_BEEP: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "set-message-beep",
        |ctx, sound| {
            crate::emacs_core::terminal::w32bell::builtin_set_message_beep(ctx, &[sound])
        },
        FixedMin1::One,
    ));
#[doc(hidden)]
pub fn register_frame_parameter(ctx: &mut Context) {
    ctx.register_subr(SPEC_FRAME_PARAMETER_00);
    ctx.register_subr(SPEC_FRAME_PARAMETER_01);
    ctx.register_subr(SPEC_FRAME_PARAMETER_02);
    ctx.register_subr(SPEC_FRAME_PARAMETER_03);
    ctx.register_subr(SPEC_FRAME_PARAMETER_04);
    ctx.register_subr(SPEC_FRAME_PARAMETER_05);
    ctx.register_subr(SPEC_FRAME_PARAMETER_06);
    ctx.register_subr(SPEC_FRAME_PARAMETER_07);
    ctx.register_subr(SPEC_FRAME_PARAMETER_08);
    ctx.register_subr(SPEC_FRAME_PARAMETER_09);
    ctx.register_subr(SPEC_FRAME_PARAMETER_10);
    ctx.register_subr(SPEC_FRAME_PARAMETER_11);
    ctx.register_subr(SPEC_FRAME_PARAMETER_12);
    ctx.register_subr(SPEC_FRAME_PARAMETER_13);
    ctx.register_subr(SPEC_FRAME_PARAMETER_14);
    ctx.register_subr(SPEC_FRAME_PARAMETER_15);
    ctx.register_subr(SPEC_FRAME_PARAMETER_16);
    ctx.register_subr(SPEC_FRAME_PARAMETER_17);
    ctx.register_subr(SPEC_FRAME_PARAMETER_18);
    ctx.register_subr(SPEC_FRAME_PARAMETER_19);
    #[cfg(not(any(windows, target_os = "macos")))]
    ctx.register_subr(SPEC_FRAME_PARAMETER_20);
    #[cfg(windows)]
    ctx.register_subr(SPEC_FRAME_PARAMETER_W32_USE_VIRTUAL_TERMINAL_P);
    #[cfg(windows)]
    ctx.register_subr(SPEC_FRAME_PARAMETER_GET_SCREEN_COLOR);
    #[cfg(windows)]
    ctx.register_subr(SPEC_FRAME_PARAMETER_SET_SCREEN_COLOR);
    #[cfg(windows)]
    ctx.register_subr(SPEC_FRAME_PARAMETER_SET_MESSAGE_BEEP);
}

/// Canonical display step `internal_lisp_face_p` (3 registrations).
const SPEC_INTERNAL_LISP_FACE_P_00: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "internal-lisp-face-p",
        |ctx, fixed_arg_0, fixed_arg_1| {
            crate::emacs_core::xfaces::builtin_internal_lisp_face_p(
                ctx,
                &[fixed_arg_0, fixed_arg_1],
            )
        },
        FixedMin2::One,
    ));
const SPEC_INTERNAL_LISP_FACE_P_01: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "internal-make-lisp-face",
        |ctx, fixed_arg_0, fixed_arg_1| {
            crate::emacs_core::xfaces::builtin_internal_make_lisp_face(
                ctx,
                &[fixed_arg_0, fixed_arg_1],
            )
        },
        FixedMin2::One,
    ));
const SPEC_INTERNAL_LISP_FACE_P_02: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed4(
        "internal-set-lisp-face-attribute",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3| {
            crate::emacs_core::xfaces::builtin_internal_set_lisp_face_attribute(
                ctx,
                &[fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3],
            )
        },
        FixedMin4::Three,
    ));
#[doc(hidden)]
pub fn register_internal_lisp_face_p(ctx: &mut Context) {
    ctx.register_subr(SPEC_INTERNAL_LISP_FACE_P_00);
    ctx.register_subr(SPEC_INTERNAL_LISP_FACE_P_01);
    ctx.register_subr(SPEC_INTERNAL_LISP_FACE_P_02);
}

/// Canonical display step `set_frame_size_and_position_pixelwise` (1 registrations).
const SPEC_SET_FRAME_SIZE_AND_POSITION_PIXELWISE_00: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed6(
        "set-frame-size-and-position-pixelwise",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3, fixed_arg_4, fixed_arg_5| {
            crate::emacs_core::frame::builtin_set_frame_size_and_position_pixelwise(
                ctx,
                &[
                    fixed_arg_0,
                    fixed_arg_1,
                    fixed_arg_2,
                    fixed_arg_3,
                    fixed_arg_4,
                    fixed_arg_5,
                ],
            )
        },
        FixedMin6::Five,
    ));
#[doc(hidden)]
pub fn register_set_frame_size_and_position_pixelwise(ctx: &mut Context) {
    ctx.register_subr(SPEC_SET_FRAME_SIZE_AND_POSITION_PIXELWISE_00);
}

/// Canonical display step `font_get_system_font` (2 registrations).
#[cfg(not(any(windows, target_os = "macos")))]
const SPEC_FONT_GET_SYSTEM_FONT_00: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed0("font-get-system-font", |ctx| {
        crate::emacs_core::font::builtin_font_get_system_font(ctx, &[])
    },));
#[cfg(not(any(windows, target_os = "macos")))]
const SPEC_FONT_GET_SYSTEM_FONT_01: SubrSpec = neovm_eval::emacs_core::subr::world_subr!(
    SubrSpec::fixed0("font-get-system-normal-font", |ctx| {
        crate::emacs_core::font::builtin_font_get_system_normal_font(ctx, &[])
    },)
);
#[doc(hidden)]
#[cfg_attr(any(windows, target_os = "macos"), expect(unused_variables))]
pub fn register_font_get_system_font(ctx: &mut Context) {
    // Both subrs are X11-only, so a non-X11 build compiles an empty body and
    // the expectation above covers its unused parameter.
    #[cfg(not(any(windows, target_os = "macos")))]
    ctx.register_subr(SPEC_FONT_GET_SYSTEM_FONT_00);
    #[cfg(not(any(windows, target_os = "macos")))]
    ctx.register_subr(SPEC_FONT_GET_SYSTEM_FONT_01);
}

/// Canonical display step `frame_ancestor_p` (4 registrations).
const SPEC_FRAME_ANCESTOR_P_00: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "frame-ancestor-p",
        |ctx, fixed_arg_0, fixed_arg_1| crate::emacs_core::frame::builtin_frame_ancestor_p(
            ctx,
            &[fixed_arg_0, fixed_arg_1]
        ),
        FixedMin2::Two,
    ));
const SPEC_FRAME_ANCESTOR_P_01: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "frame-bottom-divider-width",
        |ctx, fixed_arg_0| crate::emacs_core::frame::builtin_frame_bottom_divider_width(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
const SPEC_FRAME_ANCESTOR_P_02: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "frame-child-frame-border-width",
        |ctx, fixed_arg_0| crate::emacs_core::frame::builtin_frame_child_frame_border_width(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
const SPEC_FRAME_ANCESTOR_P_03: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "frame-focus",
        |ctx, fixed_arg_0| crate::emacs_core::frame::builtin_frame_focus(ctx, &[fixed_arg_0]),
        FixedMin1::Zero,
    ));
#[doc(hidden)]
pub fn register_frame_ancestor_p(ctx: &mut Context) {
    ctx.register_subr(SPEC_FRAME_ANCESTOR_P_00);
    ctx.register_subr(SPEC_FRAME_ANCESTOR_P_01);
    ctx.register_subr(SPEC_FRAME_ANCESTOR_P_02);
    ctx.register_subr(SPEC_FRAME_ANCESTOR_P_03);
}

/// Canonical display step `frame_internal_border_width` (3 registrations).
const SPEC_FRAME_INTERNAL_BORDER_WIDTH_00: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "frame-internal-border-width",
        |ctx, fixed_arg_0| crate::emacs_core::frame::builtin_frame_internal_border_width(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
const SPEC_FRAME_INTERNAL_BORDER_WIDTH_01: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "frame-or-buffer-changed-p",
        |ctx, fixed_arg_0| crate::emacs_core::dispnew::builtin_frame_or_buffer_changed_p(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
const SPEC_FRAME_INTERNAL_BORDER_WIDTH_02: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "frame-parent",
        |ctx, fixed_arg_0| crate::emacs_core::frame::builtin_frame_parent(ctx, &[fixed_arg_0]),
        FixedMin1::Zero,
    ));
#[doc(hidden)]
pub fn register_frame_internal_border_width(ctx: &mut Context) {
    ctx.register_subr(SPEC_FRAME_INTERNAL_BORDER_WIDTH_00);
    ctx.register_subr(SPEC_FRAME_INTERNAL_BORDER_WIDTH_01);
    ctx.register_subr(SPEC_FRAME_INTERNAL_BORDER_WIDTH_02);
}

/// Canonical display step `frame_right_divider_width` (2 registrations).
const SPEC_FRAME_RIGHT_DIVIDER_WIDTH_00: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "frame-right-divider-width",
        |ctx, fixed_arg_0| crate::emacs_core::frame::builtin_frame_right_divider_width(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
const SPEC_FRAME_RIGHT_DIVIDER_WIDTH_01: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "frame-scale-factor",
        |ctx, fixed_arg_0| crate::emacs_core::frame::builtin_frame_scale_factor(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
#[doc(hidden)]
pub fn register_frame_right_divider_width(ctx: &mut Context) {
    ctx.register_subr(SPEC_FRAME_RIGHT_DIVIDER_WIDTH_00);
    ctx.register_subr(SPEC_FRAME_RIGHT_DIVIDER_WIDTH_01);
}

/// Canonical display step `frame_window_state_change` (2 registrations).
const SPEC_FRAME_WINDOW_STATE_CHANGE_00: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "frame-window-state-change",
        |ctx, fixed_arg_0| crate::emacs_core::frame::builtin_frame_window_state_change(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
const SPEC_FRAME_WINDOW_STATE_CHANGE_01: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "fringe-bitmaps-at-pos",
        |ctx, fixed_arg_0, fixed_arg_1| {
            crate::emacs_core::xdisp::builtin_fringe_bitmaps_at_pos(
                ctx,
                &[fixed_arg_0, fixed_arg_1],
            )
        },
        FixedMin2::Zero,
    ))
    .requires_eval_state();
#[doc(hidden)]
pub fn register_frame_window_state_change(ctx: &mut Context) {
    ctx.register_subr(SPEC_FRAME_WINDOW_STATE_CHANGE_00);
    ctx.register_subr(SPEC_FRAME_WINDOW_STATE_CHANGE_01);
}

/// Canonical display step `handle_switch_frame` (1 registrations).
const SPEC_HANDLE_SWITCH_FRAME_00: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "handle-switch-frame",
        crate::emacs_core::frame::builtin_handle_switch_frame,
        FixedMin1::One,
    ))
    .requires_eval_state()
    .interactive(
        neovm_eval::emacs_core::eval::interactive_registry::BuiltinInteractiveSpec::String("^e"),
    );
#[doc(hidden)]
pub fn register_handle_switch_frame(ctx: &mut Context) {
    ctx.register_subr(SPEC_HANDLE_SWITCH_FRAME_00);
}

/// Canonical display step `make_frame_invisible` (1 registrations).
const SPEC_MAKE_FRAME_INVISIBLE_00: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "make-frame-invisible",
        |ctx, fixed_arg_0, fixed_arg_1| {
            crate::emacs_core::frame::builtin_make_frame_invisible(ctx, &[fixed_arg_0, fixed_arg_1])
        },
        FixedMin2::Zero,
    ))
    .requires_eval_state()
    .interactive(
        neovm_eval::emacs_core::eval::interactive_registry::BuiltinInteractiveSpec::String(""),
    );
#[doc(hidden)]
pub fn register_make_frame_invisible(ctx: &mut Context) {
    ctx.register_subr(SPEC_MAKE_FRAME_INVISIBLE_00);
}

/// Canonical display step `neomacs_frame_snapshot` (3 registrations).
const SPEC_NEOMACS_FRAME_SNAPSHOT_00: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "neomacs--frame-snapshot",
        |ctx, fixed_arg_0, fixed_arg_1| {
            crate::emacs_core::xdisp::builtin_neomacs_frame_snapshot(
                ctx,
                &[fixed_arg_0, fixed_arg_1],
            )
        },
        FixedMin2::Zero,
    ));
const SPEC_NEOMACS_FRAME_SNAPSHOT_01: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "neomacs--write-frame-snapshot",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            crate::emacs_core::xdisp::builtin_neomacs_write_frame_snapshot(
                ctx,
                &[fixed_arg_0, fixed_arg_1, fixed_arg_2],
            )
        },
        FixedMin3::One,
    ));
const SPEC_NEOMACS_FRAME_SNAPSHOT_02: SubrSpec = neovm_eval::emacs_core::subr::world_subr!(
    SubrSpec::fixed0("neomacs--debug-lose-device", |ctx| {
        crate::emacs_core::xdisp::builtin_neomacs_debug_lose_device(ctx, &[])
    },)
);
#[doc(hidden)]
pub fn register_neomacs_frame_snapshot(ctx: &mut Context) {
    ctx.register_subr(SPEC_NEOMACS_FRAME_SNAPSHOT_00);
    ctx.register_subr(SPEC_NEOMACS_FRAME_SNAPSHOT_01);
    ctx.register_subr(SPEC_NEOMACS_FRAME_SNAPSHOT_02);
}

/// Canonical display step `redirect_frame_focus` (1 registrations).
const SPEC_REDIRECT_FRAME_FOCUS_00: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "redirect-frame-focus",
        |ctx, fixed_arg_0, fixed_arg_1| {
            crate::emacs_core::frame::builtin_redirect_frame_focus(ctx, &[fixed_arg_0, fixed_arg_1])
        },
        FixedMin2::One,
    ));
#[doc(hidden)]
pub fn register_redirect_frame_focus(ctx: &mut Context) {
    ctx.register_subr(SPEC_REDIRECT_FRAME_FOCUS_00);
}

/// Canonical display step `resize_mini_window_internal` (1 registrations).
const SPEC_RESIZE_MINI_WINDOW_INTERNAL_00: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "resize-mini-window-internal",
        |ctx, fixed_arg_0| {
            crate::emacs_core::window_cmds::builtin_resize_mini_window_internal(ctx, &[fixed_arg_0])
        },
        FixedMin1::One,
    ));
#[doc(hidden)]
pub fn register_resize_mini_window_internal(ctx: &mut Context) {
    ctx.register_subr(SPEC_RESIZE_MINI_WINDOW_INTERNAL_00);
}

/// Canonical display step `set_frame_window_state_change` (1 registrations).
const SPEC_SET_FRAME_WINDOW_STATE_CHANGE_00: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "set-frame-window-state-change",
        |ctx, fixed_arg_0, fixed_arg_1| {
            crate::emacs_core::frame::builtin_set_frame_window_state_change(
                ctx,
                &[fixed_arg_0, fixed_arg_1],
            )
        },
        FixedMin2::Zero,
    ));
#[doc(hidden)]
pub fn register_set_frame_window_state_change(ctx: &mut Context) {
    ctx.register_subr(SPEC_SET_FRAME_WINDOW_STATE_CHANGE_00);
}

/// Canonical display step `set_window_new_normal` (3 registrations).
const SPEC_SET_WINDOW_NEW_NORMAL_00: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "set-window-new-normal",
        |ctx, fixed_arg_0, fixed_arg_1| {
            crate::emacs_core::window_cmds::builtin_set_window_new_normal(
                ctx,
                &[fixed_arg_0, fixed_arg_1],
            )
        },
        FixedMin2::One,
    ));
const SPEC_SET_WINDOW_NEW_NORMAL_01: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "set-window-new-pixel",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            crate::emacs_core::window_cmds::builtin_set_window_new_pixel(
                ctx,
                &[fixed_arg_0, fixed_arg_1, fixed_arg_2],
            )
        },
        FixedMin3::Two,
    ));
const SPEC_SET_WINDOW_NEW_NORMAL_02: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "set-window-new-total",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            crate::emacs_core::window_cmds::builtin_set_window_new_total(
                ctx,
                &[fixed_arg_0, fixed_arg_1, fixed_arg_2],
            )
        },
        FixedMin3::Two,
    ));
#[doc(hidden)]
pub fn register_set_window_new_normal(ctx: &mut Context) {
    ctx.register_subr(SPEC_SET_WINDOW_NEW_NORMAL_00);
    ctx.register_subr(SPEC_SET_WINDOW_NEW_NORMAL_01);
    ctx.register_subr(SPEC_SET_WINDOW_NEW_NORMAL_02);
}

/// Canonical display step `tty_frame_at` (4 registrations).
const SPEC_TTY_FRAME_AT_00: SubrSpec = neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
    "tty-frame-at",
    |ctx, fixed_arg_0, fixed_arg_1| crate::emacs_core::window_cmds::builtin_tty_frame_at(
        ctx,
        &[fixed_arg_0, fixed_arg_1]
    ),
    FixedMin2::Two,
));
const SPEC_TTY_FRAME_AT_01: SubrSpec = neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
    "tty-frame-edges",
    |ctx, fixed_arg_0, fixed_arg_1| crate::emacs_core::window_cmds::builtin_tty_frame_edges(
        ctx,
        &[fixed_arg_0, fixed_arg_1]
    ),
    FixedMin2::Zero,
));
const SPEC_TTY_FRAME_AT_02: SubrSpec = neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
    "tty-frame-geometry",
    |ctx, fixed_arg_0| crate::emacs_core::window_cmds::builtin_tty_frame_geometry(
        ctx,
        &[fixed_arg_0]
    ),
    FixedMin1::Zero,
));
const SPEC_TTY_FRAME_AT_03: SubrSpec = neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
    "tty-frame-list-z-order",
    |ctx, fixed_arg_0| crate::emacs_core::window_cmds::builtin_tty_frame_list_z_order(
        ctx,
        &[fixed_arg_0]
    ),
    FixedMin1::Zero,
));
#[doc(hidden)]
pub fn register_tty_frame_at(ctx: &mut Context) {
    ctx.register_subr(SPEC_TTY_FRAME_AT_00);
    ctx.register_subr(SPEC_TTY_FRAME_AT_01);
    ctx.register_subr(SPEC_TTY_FRAME_AT_02);
    ctx.register_subr(SPEC_TTY_FRAME_AT_03);
}

/// Canonical display step `window_bottom_divider_width` (12 registrations).
const SPEC_WINDOW_BOTTOM_DIVIDER_WIDTH_00: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "window-bottom-divider-width",
        |ctx, fixed_arg_0| {
            crate::emacs_core::window_cmds::builtin_window_bottom_divider_width(ctx, &[fixed_arg_0])
        },
        FixedMin1::Zero,
    ));
const SPEC_WINDOW_BOTTOM_DIVIDER_WIDTH_01: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed6(
        "window-lines-pixel-dimensions",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3, fixed_arg_4, fixed_arg_5| {
            crate::emacs_core::window_cmds::builtin_window_lines_pixel_dimensions(
                ctx,
                &[
                    fixed_arg_0,
                    fixed_arg_1,
                    fixed_arg_2,
                    fixed_arg_3,
                    fixed_arg_4,
                    fixed_arg_5,
                ],
            )
        },
        FixedMin6::Zero,
    ));
const SPEC_WINDOW_BOTTOM_DIVIDER_WIDTH_02: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "window-new-normal",
        |ctx, fixed_arg_0| crate::emacs_core::window_cmds::builtin_window_new_normal(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
const SPEC_WINDOW_BOTTOM_DIVIDER_WIDTH_03: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "window-new-pixel",
        |ctx, fixed_arg_0| crate::emacs_core::window_cmds::builtin_window_new_pixel(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
const SPEC_WINDOW_BOTTOM_DIVIDER_WIDTH_04: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "window-new-total",
        |ctx, fixed_arg_0| crate::emacs_core::window_cmds::builtin_window_new_total(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
const SPEC_WINDOW_BOTTOM_DIVIDER_WIDTH_05: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "window-old-body-pixel-height",
        |ctx, fixed_arg_0| crate::emacs_core::window_cmds::builtin_window_old_body_pixel_height(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ))
    .placeholder(NoEvalPlaceholder::FixnumZero);
const SPEC_WINDOW_BOTTOM_DIVIDER_WIDTH_06: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "window-old-body-pixel-width",
        |ctx, fixed_arg_0| crate::emacs_core::window_cmds::builtin_window_old_body_pixel_width(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
const SPEC_WINDOW_BOTTOM_DIVIDER_WIDTH_07: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "window-old-pixel-height",
        |ctx, fixed_arg_0| crate::emacs_core::window_cmds::builtin_window_old_pixel_height(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
const SPEC_WINDOW_BOTTOM_DIVIDER_WIDTH_08: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "window-old-pixel-width",
        |ctx, fixed_arg_0| crate::emacs_core::window_cmds::builtin_window_old_pixel_width(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
const SPEC_WINDOW_BOTTOM_DIVIDER_WIDTH_09: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "window-right-divider-width",
        |ctx, fixed_arg_0| crate::emacs_core::window_cmds::builtin_window_right_divider_width(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
const SPEC_WINDOW_BOTTOM_DIVIDER_WIDTH_10: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "window-scroll-bar-height",
        |ctx, fixed_arg_0| crate::emacs_core::window_cmds::builtin_window_scroll_bar_height(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
const SPEC_WINDOW_BOTTOM_DIVIDER_WIDTH_11: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "window-scroll-bar-width",
        |ctx, fixed_arg_0| crate::emacs_core::window_cmds::builtin_window_scroll_bar_width(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
#[doc(hidden)]
pub fn register_window_bottom_divider_width(ctx: &mut Context) {
    ctx.register_subr(SPEC_WINDOW_BOTTOM_DIVIDER_WIDTH_00);
    ctx.register_subr(SPEC_WINDOW_BOTTOM_DIVIDER_WIDTH_01);
    ctx.register_subr(SPEC_WINDOW_BOTTOM_DIVIDER_WIDTH_02);
    ctx.register_subr(SPEC_WINDOW_BOTTOM_DIVIDER_WIDTH_03);
    ctx.register_subr(SPEC_WINDOW_BOTTOM_DIVIDER_WIDTH_04);
    ctx.register_subr(SPEC_WINDOW_BOTTOM_DIVIDER_WIDTH_05);
    ctx.register_subr(SPEC_WINDOW_BOTTOM_DIVIDER_WIDTH_06);
    ctx.register_subr(SPEC_WINDOW_BOTTOM_DIVIDER_WIDTH_07);
    ctx.register_subr(SPEC_WINDOW_BOTTOM_DIVIDER_WIDTH_08);
    ctx.register_subr(SPEC_WINDOW_BOTTOM_DIVIDER_WIDTH_09);
    ctx.register_subr(SPEC_WINDOW_BOTTOM_DIVIDER_WIDTH_10);
    ctx.register_subr(SPEC_WINDOW_BOTTOM_DIVIDER_WIDTH_11);
}

/// Canonical display step `font` (20 registrations).
#[doc(hidden)]
pub fn register_font(ctx: &mut Context) {
    crate::emacs_core::font::register_subrs(ctx);
}

/// Canonical display step `neomacs_frame_edges` (1 registrations).
const SPEC_NEOMACS_FRAME_EDGES_00: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "neomacs-frame-edges",
        |ctx, fixed_arg_0, fixed_arg_1| crate::emacs_core::window_cmds::builtin_neomacs_frame_edges(
            ctx,
            &[fixed_arg_0, fixed_arg_1]
        ),
        FixedMin2::Zero,
    ));
#[doc(hidden)]
pub fn register_neomacs_frame_edges(ctx: &mut Context) {
    ctx.register_subr(SPEC_NEOMACS_FRAME_EDGES_00);
    // The absolute-pointer pair shares this step's native origin. Its Lisp
    // names stay in the eval table, so this call only publishes the
    // function pointers.
    crate::emacs_core::window_cmds::install_neomacs_mouse_absolute_pixel_position();
    crate::emacs_core::window_cmds::install_neomacs_frame_geometry_origin();
}

/// Canonical display step `effects_modifiers_chrome` (8 registrations).
#[doc(hidden)]
pub fn register_effects_modifiers_chrome(ctx: &mut Context) {
    crate::emacs_core::neo::effects::register_subrs(ctx);
    crate::emacs_core::neo::modifiers::register_subrs(ctx);
    crate::emacs_core::neo::chrome::register_subrs(ctx);
}

/// Canonical display step `window_discard_buffer_from_window` (4 registrations).
const SPEC_WINDOW_DISCARD_BUFFER_FROM_WINDOW_00: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "window-discard-buffer-from-window",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            crate::emacs_core::window_cmds::builtin_window_discard_buffer_from_window(
                ctx,
                &[fixed_arg_0, fixed_arg_1, fixed_arg_2],
            )
        },
        FixedMin3::Two,
    ));
const SPEC_WINDOW_DISCARD_BUFFER_FROM_WINDOW_01: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "window-cursor-info",
        |ctx, fixed_arg_0| crate::emacs_core::window_cmds::builtin_window_cursor_info(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
const SPEC_WINDOW_DISCARD_BUFFER_FROM_WINDOW_02: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "combine-windows",
        |ctx, fixed_arg_0, fixed_arg_1| crate::emacs_core::window_cmds::builtin_combine_windows(
            ctx,
            &[fixed_arg_0, fixed_arg_1]
        ),
        FixedMin2::Two,
    ));
const SPEC_WINDOW_DISCARD_BUFFER_FROM_WINDOW_03: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "uncombine-window",
        |ctx, fixed_arg_0| crate::emacs_core::window_cmds::builtin_uncombine_window(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::One,
    ));
#[doc(hidden)]
pub fn register_window_discard_buffer_from_window(ctx: &mut Context) {
    ctx.register_subr(SPEC_WINDOW_DISCARD_BUFFER_FROM_WINDOW_00);
    ctx.register_subr(SPEC_WINDOW_DISCARD_BUFFER_FROM_WINDOW_01);
    ctx.register_subr(SPEC_WINDOW_DISCARD_BUFFER_FROM_WINDOW_02);
    ctx.register_subr(SPEC_WINDOW_DISCARD_BUFFER_FROM_WINDOW_03);
}

/// Canonical display step `window_text_pixel_size` (3 registrations).
const SPEC_WINDOW_TEXT_PIXEL_SIZE_00: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed7(
        "window-text-pixel-size",
        |ctx,
         fixed_arg_0,
         fixed_arg_1,
         fixed_arg_2,
         fixed_arg_3,
         fixed_arg_4,
         fixed_arg_5,
         fixed_arg_6| crate::emacs_core::xdisp::builtin_window_text_pixel_size_ctx(
            ctx,
            &[
                fixed_arg_0,
                fixed_arg_1,
                fixed_arg_2,
                fixed_arg_3,
                fixed_arg_4,
                fixed_arg_5,
                fixed_arg_6
            ]
        ),
        FixedMin7::Zero,
    ));
const SPEC_WINDOW_TEXT_PIXEL_SIZE_01: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "pos-visible-in-window-p",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            crate::emacs_core::xdisp::builtin_pos_visible_in_window_p_ctx(
                ctx,
                &[fixed_arg_0, fixed_arg_1, fixed_arg_2],
            )
        },
        FixedMin3::Zero,
    ));
const SPEC_WINDOW_TEXT_PIXEL_SIZE_02: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "frame--face-hash-table",
        |ctx, fixed_arg_0| crate::emacs_core::xfaces::builtin_frame_face_hash_table(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
#[doc(hidden)]
pub fn register_window_text_pixel_size(ctx: &mut Context) {
    ctx.register_subr(SPEC_WINDOW_TEXT_PIXEL_SIZE_00);
    ctx.register_subr(SPEC_WINDOW_TEXT_PIXEL_SIZE_01);
    ctx.register_subr(SPEC_WINDOW_TEXT_PIXEL_SIZE_02);
}

/// Canonical display step `active_minibuffer_window` (30 registrations).
const SPEC_ACTIVE_MINIBUFFER_WINDOW_00: SubrSpec = neovm_eval::emacs_core::subr::world_subr!(
    SubrSpec::fixed0("active-minibuffer-window", |ctx| {
        crate::emacs_core::window_cmds::builtin_active_minibuffer_window(ctx, &[])
    },)
);
const SPEC_ACTIVE_MINIBUFFER_WINDOW_01: SubrSpec = neovm_eval::emacs_core::subr::world_subr!(
    SubrSpec::fixed0("minibuffer-selected-window", |ctx| {
        crate::emacs_core::window_cmds::builtin_minibuffer_selected_window(ctx, &[])
    },)
);
const SPEC_ACTIVE_MINIBUFFER_WINDOW_02: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "window-mode-line-height",
        |ctx, fixed_arg_0| crate::emacs_core::window_cmds::builtin_window_mode_line_height(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
const SPEC_ACTIVE_MINIBUFFER_WINDOW_03: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "window-header-line-height",
        |ctx, fixed_arg_0| crate::emacs_core::window_cmds::builtin_window_header_line_height(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
const SPEC_ACTIVE_MINIBUFFER_WINDOW_04: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "window-tab-line-height",
        |ctx, fixed_arg_0| crate::emacs_core::window_cmds::builtin_window_tab_line_height(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ))
    .placeholder(NoEvalPlaceholder::FixnumZero);
const SPEC_ACTIVE_MINIBUFFER_WINDOW_05: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "set-window-display-table",
        |ctx, fixed_arg_0, fixed_arg_1| {
            crate::emacs_core::window_cmds::builtin_set_window_display_table(
                ctx,
                &[fixed_arg_0, fixed_arg_1],
            )
        },
        FixedMin2::Two,
    ));
const SPEC_ACTIVE_MINIBUFFER_WINDOW_06: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "set-window-cursor-type",
        |ctx, fixed_arg_0, fixed_arg_1| {
            crate::emacs_core::window_cmds::builtin_set_window_cursor_type(
                ctx,
                &[fixed_arg_0, fixed_arg_1],
            )
        },
        FixedMin2::Two,
    ));
const SPEC_ACTIVE_MINIBUFFER_WINDOW_07: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed6(
        "set-window-scroll-bars",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3, fixed_arg_4, fixed_arg_5| {
            crate::emacs_core::window_cmds::builtin_set_window_scroll_bars(
                ctx,
                &[
                    fixed_arg_0,
                    fixed_arg_1,
                    fixed_arg_2,
                    fixed_arg_3,
                    fixed_arg_4,
                    fixed_arg_5,
                ],
            )
        },
        FixedMin6::One,
    ));
const SPEC_ACTIVE_MINIBUFFER_WINDOW_08: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "set-window-next-buffers",
        |ctx, fixed_arg_0, fixed_arg_1| {
            crate::emacs_core::window_cmds::builtin_set_window_next_buffers(
                ctx,
                &[fixed_arg_0, fixed_arg_1],
            )
        },
        FixedMin2::Two,
    ));
const SPEC_ACTIVE_MINIBUFFER_WINDOW_09: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "set-window-prev-buffers",
        |ctx, fixed_arg_0, fixed_arg_1| {
            crate::emacs_core::window_cmds::builtin_set_window_prev_buffers(
                ctx,
                &[fixed_arg_0, fixed_arg_1],
            )
        },
        FixedMin2::Two,
    ));
const SPEC_ACTIVE_MINIBUFFER_WINDOW_10: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "set-window-dedicated-p",
        |ctx, fixed_arg_0, fixed_arg_1| {
            crate::emacs_core::window_cmds::builtin_set_window_dedicated_p(
                ctx,
                &[fixed_arg_0, fixed_arg_1],
            )
        },
        FixedMin2::Two,
    ));
const SPEC_ACTIVE_MINIBUFFER_WINDOW_11: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "delete-window-internal",
        |ctx, fixed_arg_0| crate::emacs_core::window_cmds::builtin_delete_window_internal(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::One,
    ));
const SPEC_ACTIVE_MINIBUFFER_WINDOW_12: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "delete-other-windows-internal",
        |ctx, fixed_arg_0, fixed_arg_1| {
            crate::emacs_core::window_cmds::builtin_delete_other_windows_internal(
                ctx,
                &[fixed_arg_0, fixed_arg_1],
            )
        },
        FixedMin2::Zero,
    ))
    .interactive(
        neovm_eval::emacs_core::eval::interactive_registry::BuiltinInteractiveSpec::String(""),
    );
const SPEC_ACTIVE_MINIBUFFER_WINDOW_13: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "window-combination-limit",
        |ctx, fixed_arg_0| crate::emacs_core::window_cmds::builtin_window_combination_limit(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::One,
    ));
const SPEC_ACTIVE_MINIBUFFER_WINDOW_14: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "set-window-combination-limit",
        |ctx, fixed_arg_0, fixed_arg_1| {
            crate::emacs_core::window_cmds::builtin_set_window_combination_limit(
                ctx,
                &[fixed_arg_0, fixed_arg_1],
            )
        },
        FixedMin2::Two,
    ));
const SPEC_ACTIVE_MINIBUFFER_WINDOW_15: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "window-resize-apply-total",
        |ctx, fixed_arg_0, fixed_arg_1| {
            crate::emacs_core::window_cmds::builtin_window_resize_apply_total(
                ctx,
                &[fixed_arg_0, fixed_arg_1],
            )
        },
        FixedMin2::Zero,
    ));
const SPEC_ACTIVE_MINIBUFFER_WINDOW_16: SubrSpec = neovm_eval::emacs_core::subr::world_subr!(
    SubrSpec::fixed0("other-window-for-scrolling", |ctx| {
        crate::emacs_core::window_cmds::builtin_other_window_for_scrolling(ctx, &[])
    },)
);
const SPEC_ACTIVE_MINIBUFFER_WINDOW_17: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "modify-frame-parameters",
        |ctx, fixed_arg_0, fixed_arg_1| {
            crate::emacs_core::frame::builtin_modify_frame_parameters(
                ctx,
                &[fixed_arg_0, fixed_arg_1],
            )
        },
        FixedMin2::Two,
    ));
const SPEC_ACTIVE_MINIBUFFER_WINDOW_18: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "frame-selected-window",
        |ctx, fixed_arg_0| crate::emacs_core::window_cmds::builtin_frame_selected_window(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
const SPEC_ACTIVE_MINIBUFFER_WINDOW_19: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "frame-old-selected-window",
        |ctx, fixed_arg_0| crate::emacs_core::window_cmds::builtin_frame_old_selected_window(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ))
    .requires_eval_state();
const SPEC_ACTIVE_MINIBUFFER_WINDOW_20: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "set-frame-selected-window",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            crate::emacs_core::window_cmds::builtin_set_frame_selected_window(
                ctx,
                &[fixed_arg_0, fixed_arg_1, fixed_arg_2],
            )
        },
        FixedMin3::Two,
    ))
    .requires_eval_state();
const SPEC_ACTIVE_MINIBUFFER_WINDOW_21: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "x-display-pixel-width",
        |ctx, fixed_arg_0| crate::emacs_core::display::builtin_x_display_pixel_width(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
const SPEC_ACTIVE_MINIBUFFER_WINDOW_22: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "x-display-pixel-height",
        |ctx, fixed_arg_0| crate::emacs_core::display::builtin_x_display_pixel_height(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
const SPEC_ACTIVE_MINIBUFFER_WINDOW_23: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "x-server-max-request-size",
        |ctx, fixed_arg_0| crate::emacs_core::display::builtin_x_server_max_request_size(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
const SPEC_ACTIVE_MINIBUFFER_WINDOW_24: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "x-display-grayscale-p",
        |ctx, fixed_arg_0| crate::emacs_core::display::builtin_x_display_grayscale_p(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
const SPEC_ACTIVE_MINIBUFFER_WINDOW_25: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "x-display-backing-store",
        |ctx, fixed_arg_0| crate::emacs_core::display::builtin_x_display_backing_store(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
const SPEC_ACTIVE_MINIBUFFER_WINDOW_26: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "x-display-color-cells",
        |ctx, fixed_arg_0| crate::emacs_core::display::builtin_x_display_color_cells(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
const SPEC_ACTIVE_MINIBUFFER_WINDOW_27: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "x-display-save-under",
        |ctx, fixed_arg_0| crate::emacs_core::display::builtin_x_display_save_under(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
#[cfg(not(any(windows, target_os = "macos")))]
const SPEC_ACTIVE_MINIBUFFER_WINDOW_28: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "x-display-set-last-user-time",
        |ctx, fixed_arg_0, fixed_arg_1| {
            crate::emacs_core::display::builtin_x_display_set_last_user_time(
                ctx,
                &[fixed_arg_0, fixed_arg_1],
            )
        },
        FixedMin2::One,
    ));
const SPEC_ACTIVE_MINIBUFFER_WINDOW_29: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "x-display-visual-class",
        |ctx, fixed_arg_0| crate::emacs_core::display::builtin_x_display_visual_class(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
#[doc(hidden)]
pub fn register_active_minibuffer_window(ctx: &mut Context) {
    ctx.register_subr(SPEC_ACTIVE_MINIBUFFER_WINDOW_00);
    ctx.register_subr(SPEC_ACTIVE_MINIBUFFER_WINDOW_01);
    ctx.register_subr(SPEC_ACTIVE_MINIBUFFER_WINDOW_02);
    ctx.register_subr(SPEC_ACTIVE_MINIBUFFER_WINDOW_03);
    ctx.register_subr(SPEC_ACTIVE_MINIBUFFER_WINDOW_04);
    ctx.register_subr(SPEC_ACTIVE_MINIBUFFER_WINDOW_05);
    ctx.register_subr(SPEC_ACTIVE_MINIBUFFER_WINDOW_06);
    ctx.register_subr(SPEC_ACTIVE_MINIBUFFER_WINDOW_07);
    ctx.register_subr(SPEC_ACTIVE_MINIBUFFER_WINDOW_08);
    ctx.register_subr(SPEC_ACTIVE_MINIBUFFER_WINDOW_09);
    ctx.register_subr(SPEC_ACTIVE_MINIBUFFER_WINDOW_10);
    ctx.register_subr(SPEC_ACTIVE_MINIBUFFER_WINDOW_11);
    ctx.register_subr(SPEC_ACTIVE_MINIBUFFER_WINDOW_12);
    ctx.register_subr(SPEC_ACTIVE_MINIBUFFER_WINDOW_13);
    ctx.register_subr(SPEC_ACTIVE_MINIBUFFER_WINDOW_14);
    ctx.register_subr(SPEC_ACTIVE_MINIBUFFER_WINDOW_15);
    ctx.register_subr(SPEC_ACTIVE_MINIBUFFER_WINDOW_16);
    ctx.register_subr(SPEC_ACTIVE_MINIBUFFER_WINDOW_17);
    ctx.register_subr(SPEC_ACTIVE_MINIBUFFER_WINDOW_18);
    ctx.register_subr(SPEC_ACTIVE_MINIBUFFER_WINDOW_19);
    ctx.register_subr(SPEC_ACTIVE_MINIBUFFER_WINDOW_20);
    ctx.register_subr(SPEC_ACTIVE_MINIBUFFER_WINDOW_21);
    ctx.register_subr(SPEC_ACTIVE_MINIBUFFER_WINDOW_22);
    ctx.register_subr(SPEC_ACTIVE_MINIBUFFER_WINDOW_23);
    ctx.register_subr(SPEC_ACTIVE_MINIBUFFER_WINDOW_24);
    ctx.register_subr(SPEC_ACTIVE_MINIBUFFER_WINDOW_25);
    ctx.register_subr(SPEC_ACTIVE_MINIBUFFER_WINDOW_26);
    ctx.register_subr(SPEC_ACTIVE_MINIBUFFER_WINDOW_27);
    #[cfg(not(any(windows, target_os = "macos")))]
    ctx.register_subr(SPEC_ACTIVE_MINIBUFFER_WINDOW_28);
    ctx.register_subr(SPEC_ACTIVE_MINIBUFFER_WINDOW_29);
}

/// Canonical display step `internal_lisp_face_equal_p` (2 registrations).
const SPEC_INTERNAL_LISP_FACE_EQUAL_P_00: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "internal-lisp-face-equal-p",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            crate::emacs_core::xfaces::builtin_internal_lisp_face_equal_p(
                ctx,
                &[fixed_arg_0, fixed_arg_1, fixed_arg_2],
            )
        },
        FixedMin3::Two,
    ));
const SPEC_INTERNAL_LISP_FACE_EQUAL_P_01: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "internal-lisp-face-empty-p",
        |ctx, fixed_arg_0, fixed_arg_1| {
            crate::emacs_core::xfaces::builtin_internal_lisp_face_empty_p(
                ctx,
                &[fixed_arg_0, fixed_arg_1],
            )
        },
        FixedMin2::One,
    ));
#[doc(hidden)]
pub fn register_internal_lisp_face_equal_p(ctx: &mut Context) {
    ctx.register_subr(SPEC_INTERNAL_LISP_FACE_EQUAL_P_00);
    ctx.register_subr(SPEC_INTERNAL_LISP_FACE_EQUAL_P_01);
}

/// Canonical display step `merge_face_attribute` (2 registrations).
const SPEC_MERGE_FACE_ATTRIBUTE_00: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "merge-face-attribute",
        |ctx, attribute, value1, value2| {
            Ok(crate::emacs_core::xfaces::merge_face_attribute(
                Some(ctx),
                attribute,
                value1,
                value2,
            ))
        },
        FixedMin3::Three,
    ));
const SPEC_MERGE_FACE_ATTRIBUTE_01: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "color-gray-p",
        |ctx, fixed_arg_0, fixed_arg_1| crate::emacs_core::xfaces::builtin_color_gray_p(
            ctx,
            &[fixed_arg_0, fixed_arg_1]
        ),
        FixedMin2::One,
    ));
#[doc(hidden)]
pub fn register_merge_face_attribute(ctx: &mut Context) {
    ctx.register_subr(SPEC_MERGE_FACE_ATTRIBUTE_00);
    ctx.register_subr(SPEC_MERGE_FACE_ATTRIBUTE_01);
}

/// Canonical display step `color_distance` (1 registrations).
const SPEC_COLOR_DISTANCE_00: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed4(
        "color-distance",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3| {
            crate::emacs_core::xfaces::builtin_color_distance(
                ctx,
                &[fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3],
            )
        },
        FixedMin4::Two,
    ));
#[doc(hidden)]
pub fn register_color_distance(ctx: &mut Context) {
    ctx.register_subr(SPEC_COLOR_DISTANCE_00);
}

/// Canonical display step `internal_copy_lisp_face` (3 registrations).
const SPEC_INTERNAL_COPY_LISP_FACE_00: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed4(
        "internal-copy-lisp-face",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3| {
            crate::emacs_core::xfaces::builtin_internal_copy_lisp_face(
                ctx,
                &[fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3],
            )
        },
        FixedMin4::Four,
    ));
const SPEC_INTERNAL_COPY_LISP_FACE_01: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "internal-get-lisp-face-attribute",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            crate::emacs_core::xfaces::builtin_internal_get_lisp_face_attribute(
                ctx,
                &[fixed_arg_0, fixed_arg_1, fixed_arg_2],
            )
        },
        FixedMin3::Two,
    ));
const SPEC_INTERNAL_COPY_LISP_FACE_02: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "internal-merge-in-global-face",
        |ctx, fixed_arg_0, fixed_arg_1| {
            crate::emacs_core::xfaces::builtin_internal_merge_in_global_face(
                ctx,
                &[fixed_arg_0, fixed_arg_1],
            )
        },
        FixedMin2::Two,
    ));
#[doc(hidden)]
pub fn register_internal_copy_lisp_face(ctx: &mut Context) {
    ctx.register_subr(SPEC_INTERNAL_COPY_LISP_FACE_00);
    ctx.register_subr(SPEC_INTERNAL_COPY_LISP_FACE_01);
    ctx.register_subr(SPEC_INTERNAL_COPY_LISP_FACE_02);
}

/// Canonical display step `redraw_display` (1 registrations).
const SPEC_REDRAW_DISPLAY_00: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed0("redraw-display", |ctx| {
        crate::emacs_core::dispnew::pure::builtin_redraw_display_in_context(ctx, &[])
    },))
    .interactive(
        neovm_eval::emacs_core::eval::interactive_registry::BuiltinInteractiveSpec::String(""),
    );
#[doc(hidden)]
pub fn register_redraw_display(ctx: &mut Context) {
    ctx.register_subr(SPEC_REDRAW_DISPLAY_00);
}

/// Canonical display step `force_window_update` (1 registrations).
const SPEC_FORCE_WINDOW_UPDATE_00: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "force-window-update",
        |ctx, fixed_arg_0| crate::emacs_core::window_cmds::builtin_force_window_update(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
#[doc(hidden)]
pub fn register_force_window_update(ctx: &mut Context) {
    ctx.register_subr(SPEC_FORCE_WINDOW_UPDATE_00);
}

/// Canonical display step `x_focus_frame` (1 registrations).
const SPEC_X_FOCUS_FRAME_00: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "x-focus-frame",
        |ctx, fixed_arg_0, fixed_arg_1| crate::emacs_core::display::builtin_x_focus_frame(
            ctx,
            &[fixed_arg_0, fixed_arg_1]
        ),
        FixedMin2::One,
    ));
#[doc(hidden)]
pub fn register_x_focus_frame(ctx: &mut Context) {
    ctx.register_subr(SPEC_X_FOCUS_FRAME_00);
}

/// Canonical display step `x_popup_dialog` (2 registrations).
const SPEC_X_POPUP_DIALOG_00: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "x-popup-dialog",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            crate::emacs_core::display::builtin_x_popup_dialog(
                ctx,
                &[fixed_arg_0, fixed_arg_1, fixed_arg_2],
            )
        },
        FixedMin3::Two,
    ));
const SPEC_X_POPUP_DIALOG_01: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "x-popup-menu",
        |ctx, fixed_arg_0, fixed_arg_1| crate::emacs_core::display::builtin_x_popup_menu(
            ctx,
            &[fixed_arg_0, fixed_arg_1]
        ),
        FixedMin2::Two,
    ));
#[doc(hidden)]
pub fn register_x_popup_dialog(ctx: &mut Context) {
    ctx.register_subr(SPEC_X_POPUP_DIALOG_00);
    ctx.register_subr(SPEC_X_POPUP_DIALOG_01);
}

/// Canonical display step `delete_terminal` (9 registrations).
const SPEC_DELETE_TERMINAL_00: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "delete-terminal",
        |ctx, fixed_arg_0, fixed_arg_1| {
            crate::emacs_core::terminal::pure::builtin_delete_terminal(
                ctx,
                &[fixed_arg_0, fixed_arg_1],
            )
        },
        FixedMin2::Zero,
    ));
const SPEC_DELETE_TERMINAL_01: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "make-terminal-frame",
        |ctx, fixed_arg_0| crate::emacs_core::frame::builtin_make_terminal_frame(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::One,
    ))
    .requires_eval_state();
const SPEC_DELETE_TERMINAL_02: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "image-size",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            crate::emacs_core::image::builtin_image_size_in_context(
                ctx,
                &[fixed_arg_0, fixed_arg_1, fixed_arg_2],
            )
        },
        FixedMin3::One,
    ))
    .requires_eval_state();
const SPEC_DELETE_TERMINAL_03: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "image-mask-p",
        |ctx, fixed_arg_0, fixed_arg_1| {
            crate::emacs_core::image::builtin_image_mask_p_in_context(
                ctx,
                &[fixed_arg_0, fixed_arg_1],
            )
        },
        FixedMin2::One,
    ))
    .requires_eval_state();
const SPEC_DELETE_TERMINAL_04: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "image-flush",
        |ctx, fixed_arg_0, fixed_arg_1| {
            crate::emacs_core::image::builtin_image_flush_in_context(
                ctx,
                &[fixed_arg_0, fixed_arg_1],
            )
        },
        FixedMin2::One,
    ))
    .requires_eval_state();
const SPEC_DELETE_TERMINAL_05: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "clear-image-cache",
        |ctx, fixed_arg_0, fixed_arg_1| {
            crate::emacs_core::image::builtin_clear_image_cache_in_context(
                ctx,
                &[fixed_arg_0, fixed_arg_1],
            )
        },
        FixedMin2::Zero,
    ))
    .requires_eval_state();
const SPEC_DELETE_TERMINAL_06: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed0("image-cache-size", |ctx| {
        crate::emacs_core::image::builtin_image_cache_size_in_context(ctx, &[])
    },))
    .requires_eval_state();
const SPEC_DELETE_TERMINAL_07: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "image-metadata",
        |ctx, fixed_arg_0, fixed_arg_1| {
            crate::emacs_core::image::builtin_image_metadata_in_context(
                ctx,
                &[fixed_arg_0, fixed_arg_1],
            )
        },
        FixedMin2::One,
    ))
    .requires_eval_state();
const SPEC_DELETE_TERMINAL_08: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "neomacs-image-extent",
        |ctx, fixed_arg_0, fixed_arg_1| {
            crate::emacs_core::image::builtin_neomacs_image_extent_in_context(
                ctx,
                &[fixed_arg_0, fixed_arg_1],
            )
        },
        FixedMin2::One,
    ))
    .requires_eval_state();
#[doc(hidden)]
pub fn register_delete_terminal(ctx: &mut Context) {
    ctx.register_subr(SPEC_DELETE_TERMINAL_00);
    ctx.register_subr(SPEC_DELETE_TERMINAL_01);
    ctx.register_subr(SPEC_DELETE_TERMINAL_02);
    ctx.register_subr(SPEC_DELETE_TERMINAL_03);
    ctx.register_subr(SPEC_DELETE_TERMINAL_04);
    ctx.register_subr(SPEC_DELETE_TERMINAL_05);
    ctx.register_subr(SPEC_DELETE_TERMINAL_06);
    ctx.register_subr(SPEC_DELETE_TERMINAL_07);
    ctx.register_subr(SPEC_DELETE_TERMINAL_08);
}

/// Canonical display step `image_transforms_p` (3 registrations).
const SPEC_IMAGE_TRANSFORMS_P_00: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "image-transforms-p",
        |ctx, fixed_arg_0| crate::emacs_core::image::builtin_image_transforms_p(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
const SPEC_IMAGE_TRANSFORMS_P_01: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "invisible-p",
        |ctx, fixed_arg_0| crate::emacs_core::xdisp::builtin_invisible_p(ctx, &[fixed_arg_0]),
        FixedMin1::One,
    ));
const SPEC_IMAGE_TRANSFORMS_P_02: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed0("line-pixel-height", |ctx| {
        crate::emacs_core::xdisp::builtin_line_pixel_height(ctx, &[])
    },));
#[doc(hidden)]
pub fn register_image_transforms_p(ctx: &mut Context) {
    ctx.register_subr(SPEC_IMAGE_TRANSFORMS_P_00);
    ctx.register_subr(SPEC_IMAGE_TRANSFORMS_P_01);
    ctx.register_subr(SPEC_IMAGE_TRANSFORMS_P_02);
}

/// Canonical display step `current_bidi_paragraph_direction` (1 registrations).
const SPEC_CURRENT_BIDI_PARAGRAPH_DIRECTION_00: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "current-bidi-paragraph-direction",
        |ctx, fixed_arg_0| crate::emacs_core::xdisp::builtin_current_bidi_paragraph_direction(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::Zero,
    ));
#[doc(hidden)]
pub fn register_current_bidi_paragraph_direction(ctx: &mut Context) {
    ctx.register_subr(SPEC_CURRENT_BIDI_PARAGRAPH_DIRECTION_00);
}

/// Canonical display step `move_to_window_line` (1 registrations).
const SPEC_MOVE_TO_WINDOW_LINE_00: SubrSpec =
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "move-to-window-line",
        |ctx, fixed_arg_0| crate::emacs_core::xdisp::builtin_move_to_window_line(
            ctx,
            &[fixed_arg_0]
        ),
        FixedMin1::One,
    ))
    .interactive(
        neovm_eval::emacs_core::eval::interactive_registry::BuiltinInteractiveSpec::String("P"),
    );
#[doc(hidden)]
pub fn register_move_to_window_line(ctx: &mut Context) {
    ctx.register_subr(SPEC_MOVE_TO_WINDOW_LINE_00);
}

#[cfg(test)]
#[path = "tests/fixed_slot_display_abi_test.rs"]
mod fixed_slot_display_abi_test;
