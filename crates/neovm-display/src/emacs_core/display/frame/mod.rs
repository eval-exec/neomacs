//! GNU Emacs frame.c builtin surface.
//!
//! Frame-object builtins (framep, frame-live-p, selected-frame, frame
//! geometry and parameter accessors, visibility, focus, deletion) that
//! GNU implements in frame.c. The Frame/FrameManager data structures
//! live in crate::window; window.c builtins stay in super::window_cmds.

mod chrome_resize;
mod cycling;
pub(crate) mod icon_type;
pub(crate) mod implied_resize;
pub(crate) mod position;
mod selection;
use crate::window::DisplayFrameExt;
use crate::window::DisplayFrameManagerExt;
#[doc(hidden)]
pub use cycling::{builtin_next_frame, builtin_previous_frame};
use position::{
    FrameCoordinateOrigin, FramePositionSpec, absolute_window_position, apply_frame_position,
};
#[doc(hidden)]
pub use selection::{builtin_handle_switch_frame, builtin_select_frame};

#[cfg(target_os = "linux")]
use super::window_cmds::frame_text_pixels_after_sent_resize;
use super::window_cmds::{
    DeleteFrameMode, FRAME_TEXT_LINES_PARAM, FRAME_TOTAL_COLS_PARAM, FRAME_TOTAL_LINES_PARAM,
    FrameResizeRequest, FrameSizeParam, MIN_FRAME_TEXT_LINES, OtherFramePurpose, ResolvedFrame,
    adjust_frame_glyph_matrices, delete_frame_owned, ensure_selected_frame_id_in_state, expect_int,
    frame_is_top_level_non_window, frame_name_parameter_value, frame_non_text_total_height_pixels,
    frame_non_text_total_width_pixels_in_state, frame_realized_lines, frame_size_param_to_cells,
    frame_size_param_to_pixels, frame_text_height_pixels, frame_text_width_pixels,
    frame_text_width_pixels_in_state, frame_total_cols, frame_total_lines,
    host_outer_non_text_height_pixels, make_frame_plain_on_terminal,
    note_explicit_tool_bar_omission, other_frames_in_state, parse_frame_size_param,
    remember_selected_window_point_in_state, request_live_gui_frame_resize, resize_live_gui_frame,
    resolve_any_frame_id, resolve_any_frame_id_in_state, resolve_frame_id,
    resolve_frame_id_in_state, select_selected_window_buffer, selected_frame_impl,
    set_frame_text_size, stringish_value,
};
#[cfg(target_os = "linux")]
use crate::window::ToolkitToolBar;
use crate::window::{DeletedFrameGeometry, FrameManager};
use crate::window::{
    FrameDivider, FrameFullscreen, FrameId, FrameParam, FrameParamKey, FrameVisibility,
};
use neovm_edit::buffer::{BufferId, BufferManager};
use neovm_value::error::Flow;
use neovm_value::error::{EvalResult, LispCondition, signal, signal_error_with_arg};
use neovm_value::error::{expect_args, expect_max_args, expect_min_args};
use neovm_value::intern::{intern, resolve_sym};
use neovm_value::value::{Value, ValueKind, VecLikeType};

pub(crate) fn implied_resize_creation_phase(
    frame: &crate::window::Frame,
) -> implied_resize::CreationPhase {
    match frame.creation_phase {
        crate::window::FrameCreationPhase::BeforeMakeFrame => {
            implied_resize::CreationPhase::BeforeMakeFrame
        }
        // Neomacs projects its own toolbar allocation synchronously during
        // construction, before Lisp marks the frame made. GTK's additional
        // first-toolkit-allocation gate is therefore already satisfied here.
        crate::window::FrameCreationPhase::Made => implied_resize::CreationPhase::Made,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum IconifyFrameAction {
    Noop,
    Iconify(FrameId),
    MakeInvisible(FrameId),
}

/// `(frame-focus &optional FRAME)` -> frame receiving FRAME's keystrokes, or nil.
#[doc(hidden)]
pub fn builtin_frame_focus(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_max_args("frame-focus", &args, 1)?;
    let fid = resolve_frame_id_in_state(
        frames,
        &mut buffers,
        args.first(),
        crate::emacs_core::window_cmds::FrameDomain::Live,
    )?;
    let frame = frames
        .get(fid)
        .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
    Ok(frame.focus_frame_value())
}

/// `(frame-parent &optional FRAME)` -> parent frame or nil.
#[doc(hidden)]
pub fn builtin_frame_parent(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("frame-parent", &args, 1)?;
    let fid = resolve_frame_id(
        eval,
        args.first(),
        crate::emacs_core::window_cmds::FrameDomain::Live,
    )?;
    let Some(parent) = eval.frame_manager().frame_parent_id(fid) else {
        return Ok(Value::NIL);
    };
    Ok(Value::make_frame(parent.0))
}

/// `(frame-ancestor-p ANCESTOR DESCENDANT)` -> t if ANCESTOR parents DESCENDANT.
#[doc(hidden)]
pub fn builtin_frame_ancestor_p(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("frame-ancestor-p", &args, 2)?;
    let ancestor = resolve_frame_id(
        eval,
        args.first(),
        crate::emacs_core::window_cmds::FrameDomain::Live,
    )?;
    let descendant = resolve_frame_id(
        eval,
        args.get(1),
        crate::emacs_core::window_cmds::FrameDomain::Live,
    )?;
    Ok(Value::bool_val(
        eval.frame_manager().frame_ancestor_p(ancestor, descendant),
    ))
}

#[doc(hidden)]
pub fn sync_gui_frame_focus_redirects(
    eval: &mut neovm_eval::emacs_core::eval::Context,
) -> EvalResult {
    let redirects = eval
        .frame_manager()
        .frame_list()
        .into_iter()
        .filter_map(|id| {
            let frame = eval.frame_manager().get(id)?;
            frame
                .effective_window_system()
                .is_some()
                .then_some((id, frame.focus_frame.as_frame_id().map(FrameId)))
        })
        .collect();
    // Where the display host is: main directly, a hosted worker over the
    // host-service hop (S3b.1 class 2).
    let redirects: Vec<(FrameId, Option<FrameId>)> = redirects;
    eval.frame_host(
        neovm_eval::emacs_core::eval::frame_host::FrameHostRequest::FocusRedirects(
            redirects
                .into_iter()
                .map(|(frame, target)| (frame.0, target.map(|target| target.0)))
                .collect(),
        ),
    )?;
    Ok(Value::NIL)
}

pub(crate) fn native_window_appearance_from_value(
    value: Value,
    symbol_mode: neovm_value::tagged::SymbolMode,
) -> neomacs_display_protocol::NativeWindowAppearance {
    let dark = neovm_value::intern::intern("dark");
    let light = neovm_value::intern::intern("light");
    match value.as_symbol_id(symbol_mode) {
        Some(id) if id == dark => neomacs_display_protocol::NativeWindowAppearance::Dark,
        Some(id) if id == light => neomacs_display_protocol::NativeWindowAppearance::Light,
        _ => neomacs_display_protocol::NativeWindowAppearance::System,
    }
}

/// Synchronize initial `ns-appearance` and `ns-transparent-titlebar` frame
/// parameters to the GUI host for a newly realized top-level frame, matching
/// GNU `Fx_create_frame` (`src/nsfns.m:1407-1419`). Parameters that were not
/// explicitly specified on the frame are left at the platform default.
pub(crate) fn sync_gui_frame_ns_chrome(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    frame: FrameId,
) -> EvalResult {
    let symbol_mode = eval.symbol_mode();
    let appearance = match eval.frame_manager().get(frame) {
        Some(f)
            if f.effective_window_system().is_some() && f.parent_frame.as_frame_id().is_none() =>
        {
            f.known_parameter(FrameParam::NsAppearance)
                .map(|val| native_window_appearance_from_value(val, symbol_mode))
        }
        _ => return Ok(Value::NIL),
    };
    if let Some(appearance) = appearance {
        eval.frame_host(
            neovm_eval::emacs_core::eval::frame_host::FrameHostRequest::Appearance {
                frame: frame.0,
                appearance: appearance.into(),
            },
        )?;
    }
    // Re-read after the routed appearance host call in case another Lisp
    // thread updated `ns-transparent-titlebar` or deleted/reparented the frame.
    let transparent = match eval.frame_manager().get(frame) {
        Some(f)
            if f.effective_window_system().is_some() && f.parent_frame.as_frame_id().is_none() =>
        {
            f.known_parameter(FrameParam::NsTransparentTitlebar)
                .map(|val| val.is_truthy())
        }
        _ => return Ok(Value::NIL),
    };
    if let Some(transparent) = transparent {
        eval.frame_host(
            neovm_eval::emacs_core::eval::frame_host::FrameHostRequest::TransparentTitlebar {
                frame: frame.0,
                transparent,
            },
        )?;
    }
    Ok(Value::NIL)
}

pub(crate) fn sync_gui_frame_alpha(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    frame: FrameId,
) -> EvalResult {
    let alpha = eval
        .frame_manager()
        .get(frame)
        .map(|frame| frame.frame_alpha)
        .unwrap_or([-1.0; 2]);
    let limit = crate::window::frame_alpha::lower_limit(
        eval.builtin_var_value(intern("frame-alpha-lower-limit"))
            .unwrap_or(Value::fixnum(20)),
    );
    eval.frame_host(
        neovm_eval::emacs_core::eval::frame_host::FrameHostRequest::Alpha {
            frame: frame.0,
            alpha_bits: alpha.map(f32::to_bits),
            limit_bits: limit.to_bits(),
        },
    )?;
    Ok(Value::NIL)
}

/// `(redirect-frame-focus FRAME FOCUS-FRAME)` -> nil.
#[doc(hidden)]
pub fn builtin_redirect_frame_focus(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_min_args("redirect-frame-focus", &args, 1)?;
    expect_max_args("redirect-frame-focus", &args, 2)?;
    let resolved = {
        let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
        resolve_any_frame_id_in_state(frames, &mut buffers, args.first())?
    };
    let focus_frame = if let Some(value) = args.get(1) {
        if value.is_nil() {
            Value::NIL
        } else {
            let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
            let focus_fid = resolve_frame_id_in_state(
                frames,
                &mut buffers,
                Some(value),
                crate::emacs_core::window_cmds::FrameDomain::Live,
            )?;
            Value::make_frame(focus_fid.0)
        }
    } else {
        Value::NIL
    };
    let ResolvedFrame::Live(fid) = resolved else {
        return Ok(Value::NIL);
    };
    let frame = eval
        .frame_manager_mut()
        .get_mut(fid)
        .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
    frame.focus_frame = focus_frame;
    sync_gui_frame_focus_redirects(eval)
}

/// `(iconify-frame &optional FRAME)` -> nil.
#[doc(hidden)]
pub fn builtin_iconify_frame(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_max_args("iconify-frame", &args, 1)?;
    let fid = resolve_frame_id_in_state(
        frames,
        &mut buffers,
        args.first(),
        crate::emacs_core::window_cmds::FrameDomain::Live,
    )?;
    let _frame = frames
        .get(fid)
        .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
    iconify_frame_in_state(eval, fid)?;
    Ok(Value::NIL)
}

fn iconify_frame_action(
    eval: &neovm_eval::emacs_core::eval::Context,
    fid: FrameId,
) -> Result<IconifyFrameAction, Flow> {
    let frame = eval
        .frame_manager()
        .get(fid)
        .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
    let is_window_frame = frame.effective_window_system().is_some();

    if frame.parent_frame.as_frame_id().is_some() {
        let child_policy = eval
            .builtin_var_value_by_name("iconify-child-frame")
            .unwrap_or(Value::NIL);
        if child_policy.is_nil() {
            return Ok(IconifyFrameAction::Noop);
        }
        if is_window_frame && child_policy == Value::symbol("iconify-top-level") {
            let root = eval.frame_manager().root_frame_id(fid).unwrap_or(fid);
            return Ok(IconifyFrameAction::Iconify(root));
        }
        if child_policy == Value::symbol("make-invisible") {
            return Ok(IconifyFrameAction::MakeInvisible(fid));
        }
    }

    Ok(if is_window_frame {
        IconifyFrameAction::Iconify(fid)
    } else {
        IconifyFrameAction::Noop
    })
}

fn iconify_frame_in_state(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    fid: FrameId,
) -> Result<(), Flow> {
    match iconify_frame_action(eval, fid)? {
        IconifyFrameAction::Noop => Ok(()),
        IconifyFrameAction::Iconify(target) => {
            set_frame_visibility(eval, target, FrameVisibility::Iconified)
        }
        IconifyFrameAction::MakeInvisible(target) => {
            builtin_make_frame_invisible(eval, &[Value::make_frame(target.0)])?;
            Ok(())
        }
    }
}

/// `(make-frame-invisible &optional FRAME FORCE)` -> nil.
///
/// Mirrors GNU Emacs `Fmake_frame_invisible` (`src/frame.c`): a TTY
/// top-level frame is not made invisible, but a TTY child frame is hidden and
/// selection moves back to the most-recently-used frame with the same root.
#[doc(hidden)]
pub fn builtin_make_frame_invisible(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("make-frame-invisible", &args, 2)?;
    let fid = {
        let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
        resolve_frame_id_in_state(
            frames,
            &mut buffers,
            args.first(),
            crate::emacs_core::window_cmds::FrameDomain::Live,
        )?
    };
    let force = args.get(1).copied().unwrap_or(Value::NIL).is_truthy();
    if !force && !other_frames_in_state(eval, fid, OtherFramePurpose::MakeInvisible) {
        return Err(signal(
            "error",
            vec![Value::string(
                "Attempt to make invisible the sole visible or iconified frame",
            )],
        ));
    }

    let (is_tty_child, is_window_frame) = eval
        .frame_manager()
        .get(fid)
        .map(|frame| {
            (
                frame.effective_window_system().is_none()
                    && frame.parent_frame.as_frame_id().is_some(),
                frame.effective_window_system().is_some(),
            )
        })
        .ok_or_else(|| {
            signal(
                LispCondition::WrongTypeArgument,
                vec![
                    Value::symbol("frame-live-p"),
                    args.first().copied().unwrap_or(Value::NIL),
                ],
            )
        })?;

    if is_tty_child || is_window_frame {
        set_frame_visibility(eval, fid, FrameVisibility::Invisible)?;
        if is_tty_child
            && eval
                .frame_manager()
                .selected_frame()
                .is_some_and(|frame| frame.id == fid)
        {
            let fallback = mru_rooted_frame_in_state(&eval.frame_manager(), fid);
            if fallback != fid {
                if let Some(old_fid) = eval.frame_manager().selected_frame().map(|frame| frame.id) {
                    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
                    remember_selected_window_point_in_state(frames, &mut buffers, old_fid);
                }
                if let Some(new_window) = eval
                    .frame_manager()
                    .get(fallback)
                    .map(|frame| frame.selected_window)
                {
                    let old_window = eval
                        .frame_manager()
                        .selected_frame()
                        .map(|frame| frame.selected_window);
                    eval.gnu_mark_selection(old_window, new_window, true);
                }
                if eval.frame_manager_mut().select_frame(fallback) {
                    if let Some(selected_wid) = eval
                        .frame_manager()
                        .get(fallback)
                        .map(|frame| frame.selected_window)
                    {
                        let _ = eval.frame_manager_mut().note_window_selected(selected_wid);
                    }
                    select_selected_window_buffer(eval, fallback);
                    eval.sync_keyboard_terminal_owner();
                    sync_gui_frame_focus_redirects(eval)?;
                }
            }
        }
    }

    // GNU Fmake_frame_invisible publishes global ALL (frame.c:3586).
    eval.gnu_mark_windows_all();
    eval.invalidate_redisplay();
    Ok(Value::NIL)
}

/// `(make-frame-visible &optional FRAME)` -> frame.
#[doc(hidden)]
pub fn builtin_make_frame_visible(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_max_args("make-frame-visible", &args, 1)?;
    let fid = resolve_frame_id_in_state(
        frames,
        &mut buffers,
        args.first(),
        crate::emacs_core::window_cmds::FrameDomain::Live,
    )?;
    // Ensure the frame exists.
    if eval.frame_manager().get(fid).is_none() {
        return Err(signal("error", vec![Value::string("Frame not found")]));
    }
    set_frame_visibility(eval, fid, FrameVisibility::Visible)?;
    let frame = eval
        .frame_manager()
        .get(fid)
        .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
    Ok(Value::make_frame(frame.id.0))
}

/// `(selected-frame)` -> frame object.
#[doc(hidden)]
pub fn builtin_selected_frame(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    selected_frame_impl(frames, &mut buffers, args)
}

/// `(frame-list)` -> list of frame objects.
#[doc(hidden)]
pub fn builtin_frame_list(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_args("frame-list", &args, 0)?;
    let _ = ensure_selected_frame_id_in_state(frames, &mut buffers);
    let ids: Vec<Value> = frames
        .frame_list()
        .into_iter()
        .map(|fid| Value::make_frame(fid.0))
        .collect();
    Ok(Value::list(ids))
}

/// `(visible-frame-list)` -> list of visible frame objects.
#[doc(hidden)]
pub fn builtin_visible_frame_list(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_args("visible-frame-list", &args, 0)?;
    let _ = ensure_selected_frame_id_in_state(frames, &mut buffers);
    let mut frame_ids = frames.frame_list();
    frame_ids.sort_by_key(|fid| fid.0);
    let visible = frame_ids
        .into_iter()
        .filter(|fid| {
            frames
                .get(*fid)
                .is_some_and(|frame| frame.visibility.is_visible())
        })
        .map(|fid| Value::make_frame(fid.0))
        .collect::<Vec<_>>();
    Ok(Value::list(visible))
}

/// `(frame-char-height &optional FRAME)` -> integer.
///
/// GNU Emacs returns the default character height in pixels for FRAME.
fn live_frame_native_height(frame: &crate::window::Frame) -> i64 {
    if frame_uses_window_system_pixels(frame) {
        // GNU's Gtk+ and NS builds report the native frame without the menu
        // and tool bars (src/frame.c:4401-4418), the same bars `frame-edges`
        // and `frame-outer-height` include.  Neomacs paints those bars inside
        // its own window, so its stored pixel height counts them; subtract
        // the bar band here to expose GNU's native-frame value.  The tab bar
        // stays included, matching `frame-inner-height`'s own subtraction of
        // `tab-bar-height` (lisp/frame.el:1913).
        frame.displayed_surface_regions().native_height() as i64
    } else {
        frame_total_lines(frame)
    }
}

fn live_frame_native_width(frame: &crate::window::Frame) -> i64 {
    if frame_uses_window_system_pixels(frame) {
        frame.displayed_surface_regions().native_width() as i64
    } else {
        frame_total_cols(frame)
    }
}

fn live_frame_text_cols(frame: &crate::window::Frame) -> i64 {
    if frame_uses_window_system_pixels(frame) {
        frame
            .active_pending_gui_resize()
            .map_or_else(|| frame_total_cols(frame), |pending| pending.committed_cols)
    } else {
        frame_total_cols(frame)
    }
}

fn live_frame_text_lines(frame: &crate::window::Frame) -> i64 {
    if frame_uses_window_system_pixels(frame) {
        frame.active_pending_gui_resize().map_or_else(
            || {
                let char_height = frame.char_height.max(1.0);
                ((frame_text_height_pixels(frame) as f32) / char_height)
                    .floor()
                    .max(1.0) as i64
            },
            |pending| pending.committed_lines,
        )
    } else {
        frame_text_lines(frame)
    }
}

fn live_frame_text_width(frames: &FrameManager, fid: FrameId, frame: &crate::window::Frame) -> i64 {
    if frame_uses_window_system_pixels(frame) {
        frame.active_pending_gui_resize().map_or_else(
            || frame_text_width_pixels_in_state(frames, fid) as i64,
            |pending| i64::from(pending.committed_text_width),
        )
    } else {
        frame_text_cols(frame)
    }
}

fn live_frame_text_height(frame: &crate::window::Frame) -> i64 {
    if frame_uses_window_system_pixels(frame) {
        frame.active_pending_gui_resize().map_or_else(
            || frame_text_height_pixels(frame) as i64,
            |pending| i64::from(pending.committed_text_height),
        )
    } else {
        frame_text_lines(frame)
    }
}

/// Snapshot display-layer geometry for a live frame immediately before
/// deletion so `decode_any_frame` geometry accessors report the same values
/// after `delete-frame`, matching GNU `struct frame` field retention.
fn capture_deleted_frame_geometry(
    frames: &FrameManager,
    fid: FrameId,
) -> Option<DeletedFrameGeometry> {
    let frame = frames.get(fid)?;
    Some(DeletedFrameGeometry {
        char_height: frame.char_height as i64,
        char_width: frame.char_width as i64,
        native_width: live_frame_native_width(frame),
        native_height: live_frame_native_height(frame),
        text_cols: live_frame_text_cols(frame),
        text_lines: live_frame_text_lines(frame),
        total_cols: frame_total_cols(frame),
        total_lines: frame_total_lines(frame),
        text_width: live_frame_text_width(frames, fid, frame),
        text_height: live_frame_text_height(frame),
        scroll_bar_width: frame.vertical_scroll_bar_area_width(),
        scroll_bar_height: frame.horizontal_scroll_bar_area_height(),
        fringe_width: frame.total_fringe_width(),
        child_frame_border_width: frame.frame_child_frame_border_width(),
        internal_border_width: frame.internal_border_width(),
        right_divider_width: frame.effective_divider_width(FrameDivider::Right),
        bottom_divider_width: frame.effective_divider_width(FrameDivider::Bottom),
    })
}

/// Delete `fid` while capturing its display-layer geometry snapshot atomically
/// into the immutable [`crate::window::DeletedFrameTombstone`].
pub(crate) fn delete_frame_capturing_geometry(
    frames: &mut FrameManager,
    fid: FrameId,
) -> crate::window::FrameDeletion {
    let geometry = capture_deleted_frame_geometry(frames, fid);
    frames.delete_frame_with_geometry(fid, geometry)
}

#[doc(hidden)]
pub fn builtin_frame_char_height(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_max_args("frame-char-height", &args, 1)?;
    match resolve_any_frame_id_in_state(frames, &mut buffers, args.first())? {
        ResolvedFrame::Live(fid) => {
            let ch = frames.get(fid).map(|f| f.char_height as i64).unwrap_or(16);
            Ok(Value::fixnum(ch))
        }
        ResolvedFrame::Dead(tombstone) => Ok(Value::fixnum(tombstone.geometry().char_height)),
    }
}

/// `(frame-char-width &optional FRAME)` -> integer.
///
/// GNU Emacs returns the default character width in pixels for FRAME.
#[doc(hidden)]
pub fn builtin_frame_char_width(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_max_args("frame-char-width", &args, 1)?;
    match resolve_any_frame_id_in_state(frames, &mut buffers, args.first())? {
        ResolvedFrame::Live(fid) => {
            let cw = frames.get(fid).map(|f| f.char_width as i64).unwrap_or(8);
            Ok(Value::fixnum(cw))
        }
        ResolvedFrame::Dead(tombstone) => Ok(Value::fixnum(tombstone.geometry().char_width)),
    }
}

/// `(frame-native-height &optional FRAME)` -> integer.
#[doc(hidden)]
pub fn builtin_frame_native_height(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("frame-native-height", &args, 1)?;
    let resolved = {
        let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
        resolve_any_frame_id_in_state(frames, &mut buffers, args.first())?
    };
    let fid = match resolved {
        ResolvedFrame::Live(fid) => fid,
        ResolvedFrame::Dead(tombstone) => {
            return Ok(Value::fixnum(tombstone.geometry().native_height));
        }
    };
    eval.sync_pending_resize_events();
    let frame = eval
        .frame_manager()
        .get(fid)
        .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
    Ok(Value::fixnum(live_frame_native_height(frame)))
}

/// `(frame-native-width &optional FRAME)` -> integer.
#[doc(hidden)]
pub fn builtin_frame_native_width(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("frame-native-width", &args, 1)?;
    let resolved = {
        let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
        resolve_any_frame_id_in_state(frames, &mut buffers, args.first())?
    };
    let fid = match resolved {
        ResolvedFrame::Live(fid) => fid,
        ResolvedFrame::Dead(tombstone) => {
            return Ok(Value::fixnum(tombstone.geometry().native_width));
        }
    };
    eval.sync_pending_resize_events();
    let frame = eval
        .frame_manager()
        .get(fid)
        .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
    let uses_window_system_pixels = frame_uses_window_system_pixels(frame);
    if std::env::var("NEOMACS_TRACE_FRAME_GEOMETRY")
        .ok()
        .is_some_and(|value| value == "1")
    {
        tracing::debug!(
            "frame-native-width: fid={:?} selected={:?} size={}x{} uses_pixels={} effective_ws={:?} param_ws={:?}",
            fid,
            eval.frame_manager()
                .selected_frame()
                .map(|selected| selected.id),
            frame.width,
            frame.height,
            uses_window_system_pixels,
            frame.effective_window_system(),
            frame.fixed_parameter(crate::window::FrameQueryParam::WindowSystem)
        );
    }
    Ok(Value::fixnum(live_frame_native_width(frame)))
}

/// `(frame-text-cols &optional FRAME)` -> integer.
#[doc(hidden)]
pub fn builtin_frame_text_cols(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("frame-text-cols", &args, 1)?;
    let resolved = {
        let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
        resolve_any_frame_id_in_state(frames, &mut buffers, args.first())?
    };
    let fid = match resolved {
        ResolvedFrame::Live(fid) => fid,
        ResolvedFrame::Dead(tombstone) => {
            return Ok(Value::fixnum(tombstone.geometry().text_cols));
        }
    };
    eval.sync_pending_resize_events();
    let frame = eval
        .frame_manager()
        .get(fid)
        .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
    Ok(Value::fixnum(live_frame_text_cols(frame)))
}

/// `(frame-text-lines &optional FRAME)` -> integer.
#[doc(hidden)]
pub fn builtin_frame_text_lines(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("frame-text-lines", &args, 1)?;
    let resolved = {
        let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
        resolve_any_frame_id_in_state(frames, &mut buffers, args.first())?
    };
    let fid = match resolved {
        ResolvedFrame::Live(fid) => fid,
        ResolvedFrame::Dead(tombstone) => {
            return Ok(Value::fixnum(tombstone.geometry().text_lines));
        }
    };
    eval.sync_pending_resize_events();
    let frame = eval
        .frame_manager()
        .get(fid)
        .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
    Ok(Value::fixnum(live_frame_text_lines(frame)))
}

/// `(frame-text-width &optional FRAME)` -> integer.
///
/// GNU Emacs returns the text area width in pixels.
#[doc(hidden)]
pub fn builtin_frame_text_width(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("frame-text-width", &args, 1)?;
    let resolved = {
        let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
        resolve_any_frame_id_in_state(frames, &mut buffers, args.first())?
    };
    let fid = match resolved {
        ResolvedFrame::Live(fid) => fid,
        ResolvedFrame::Dead(tombstone) => {
            return Ok(Value::fixnum(tombstone.geometry().text_width));
        }
    };
    eval.sync_pending_resize_events();
    let frames = eval.frame_manager();
    let frame = frames
        .get(fid)
        .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
    Ok(Value::fixnum(live_frame_text_width(&frames, fid, frame)))
}

/// `(frame-text-height &optional FRAME)` -> integer.
///
/// GNU Emacs returns the text area height in pixels.
#[doc(hidden)]
pub fn builtin_frame_text_height(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("frame-text-height", &args, 1)?;
    let resolved = {
        let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
        resolve_any_frame_id_in_state(frames, &mut buffers, args.first())?
    };
    let fid = match resolved {
        ResolvedFrame::Live(fid) => fid,
        ResolvedFrame::Dead(tombstone) => {
            return Ok(Value::fixnum(tombstone.geometry().text_height));
        }
    };
    eval.sync_pending_resize_events();
    let frame = eval
        .frame_manager()
        .get(fid)
        .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
    Ok(Value::fixnum(live_frame_text_height(frame)))
}

/// `(frame-total-cols &optional FRAME)` -> integer.
#[doc(hidden)]
pub fn builtin_frame_total_cols(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("frame-total-cols", &args, 1)?;
    let resolved = {
        let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
        resolve_any_frame_id_in_state(frames, &mut buffers, args.first())?
    };
    let fid = match resolved {
        ResolvedFrame::Live(fid) => fid,
        ResolvedFrame::Dead(tombstone) => {
            return Ok(Value::fixnum(tombstone.geometry().total_cols));
        }
    };
    eval.sync_pending_resize_events();
    let frame = eval
        .frame_manager()
        .get(fid)
        .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
    Ok(Value::fixnum(frame_total_cols(frame)))
}

/// `(frame-total-lines &optional FRAME)` -> integer.
#[doc(hidden)]
pub fn builtin_frame_total_lines(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("frame-total-lines", &args, 1)?;
    let resolved = {
        let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
        resolve_any_frame_id_in_state(frames, &mut buffers, args.first())?
    };
    let fid = match resolved {
        ResolvedFrame::Live(fid) => fid,
        ResolvedFrame::Dead(tombstone) => {
            return Ok(Value::fixnum(tombstone.geometry().total_lines));
        }
    };
    eval.sync_pending_resize_events();
    let frame = eval
        .frame_manager()
        .get(fid)
        .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
    Ok(Value::fixnum(frame_total_lines(frame)))
}

/// `(frame-position &optional FRAME)` -> (X . Y).
#[doc(hidden)]
pub fn builtin_frame_position(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_max_args("frame-position", &args, 1)?;
    let fid = resolve_frame_id_in_state(
        frames,
        &mut buffers,
        args.first(),
        crate::emacs_core::window_cmds::FrameDomain::Live,
    )?;
    let frame = frames
        .get(fid)
        .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
    Ok(Value::cons(
        Value::fixnum(frame.left_pos),
        Value::fixnum(frame.top_pos),
    ))
}

/// Whether an explicit text height adds the tool bar to the host window.
///
/// GTK's inhibit-1 hook adds `FRAME_TOOLBAR_HEIGHT`, which stays 0 until the
/// first item-bearing `update_frame_tool_bar` (gtkutil.c:1181-1182, :6149-6160).
/// `frame-inhibit-implied-resize` is not consulted here. It applies to the
/// later inhibit-2 allocation. On Linux the discriminator is that allocation
/// flag. NS `ns_set_window_size` (nsterm.m:1877-1917) has no attested row in
/// this change, so non-Linux builds keep the tool bar in the explicit request.
fn explicit_outer_includes_tool_bar(
    eval: &neovm_eval::emacs_core::eval::Context,
    fid: FrameId,
) -> Result<bool, Flow> {
    let frame = eval
        .frame_manager()
        .get(fid)
        .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
    #[cfg(target_os = "linux")]
    {
        Ok(matches!(frame.toolkit_tool_bar, ToolkitToolBar::Allocated))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = frame;
        Ok(true)
    }
}

/// First Linux tool-bar allocation for one frame.
///
/// GNU packs the bar in `update_frame_tool_bar` when that frame has items,
/// then runs inhibit 2 (`gtkutil.c:6149-6156`, `frame.c:885-905`). The trigger
/// is this frame's redisplay, not a global `window-setup-hook` flag. An empty
/// item list does not mark the frame allocated. GNU still sets
/// `tool_bar_resized` on that update, including a creation-time update with
/// 0 items (`gtkutil.c:6158-6160`); that creation case is left for a later
/// attested row. The pixel height is stored only when `n_tool_bar_items`
/// is non-zero.
/// Preserving the text grid grows the window by the bar. Preserving the
/// allocation keeps the outer pixels and the text rows shrink inside them.
/// A window that already contains the band is only marked allocated.
///
/// `text_height` is read while the bar is still withheld, so it is already
/// the full grid. The grow passes that height with `include_tool_bar` and
/// does not add `tool_bar_height` a second time.
pub fn note_linux_toolkit_tool_bar_allocation(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    fid: FrameId,
    has_tool_bar_items: bool,
) {
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (eval, fid, has_tool_bar_items);
    }
    #[cfg(target_os = "linux")]
    {
        if !has_tool_bar_items {
            return;
        }
        let Some((omitted, outer_width, outer_height)) =
            eval.frame_manager().get(fid).and_then(|frame| {
                if frame.effective_window_system().is_none()
                    || matches!(frame.toolkit_tool_bar, ToolkitToolBar::Allocated)
                    || frame.tool_bar_height == 0
                {
                    None
                } else {
                    Some((
                        matches!(
                            frame.toolkit_tool_bar,
                            ToolkitToolBar::Unallocated {
                                explicit_size_omitted: true
                            }
                        ),
                        frame.width,
                        frame.height,
                    ))
                }
            })
        else {
            return;
        };
        // The grow keeps the text size the omitted-bar request asked for. That
        // request may still be in flight (an init file's `set-frame-size`
        // before the first redisplay, #864); its target, not the frame's old
        // pixels, is the text size GNU reads here.
        let Some((text_width, text_height)) = eval
            .frame_manager()
            .get(fid)
            .map(|frame| frame_text_pixels_after_sent_resize(frame, false))
        else {
            return;
        };
        tracing::debug!(
            "tool-bar allocation: fid={fid:?} omitted={omitted} text={text_width}x{text_height} \
             outer={outer_width}x{outer_height}"
        );
        let grow = omitted && {
            match tool_bar_lines_policy(eval, fid) {
                Ok(policy) => policy == implied_resize::ResizePolicy::PreserveTextGrid,
                Err(err) => {
                    tracing::warn!("tool-bar allocation policy failed: {err:?}");
                    false
                }
            }
        };
        if let Some(frame) = eval.frame_manager_mut().get_mut(fid) {
            frame.toolkit_tool_bar = ToolkitToolBar::Allocated;
            frame.tool_bar_items_packed = true;
        }
        // GNU `update_frame_tool_bar` (`gtkutil.c:6155`) calls
        // `adjust_frame_size(..., Qtool_bar_lines)` -> `x_set_window_size` ->
        // `xg_frame_set_char_size` (`gtkutil.c:1252`), which calls
        // `SET_FRAME_GARBAGED (f)` so `redisplay_internal` (`xdisp.c:17971`)
        // retries from `retry:` before presenting the frame.
        eval.set_frame_garbaged(fid);
        if grow {
            if let Err(err) =
                super::window_cmds::with_frame_resize_host(eval, |frames, buffers, host| {
                    resize_live_gui_frame(
                        frames,
                        buffers,
                        host,
                        fid,
                        text_width,
                        text_height,
                        false,
                        true,
                    )
                })
            {
                tracing::warn!("tool-bar allocation resize failed: {err:?}");
            }
            return;
        }
        if !omitted {
            return;
        }
        // Inhibit 2 kept the outer window. Reflow so the now-reserved bar
        // eats text rows. This is not a host request: the pixels already
        // match the window that omitted the bar.
        {
            let (frames, buffers) = eval.frame_manager_and_buffer_view_mut();
            if let Some(frame) = frames.get_mut(fid) {
                frame.resize_pixelwise_with_buffer_constraints(&buffers, outer_width, outer_height);
            }
        }
        adjust_frame_glyph_matrices(eval, fid);
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn tool_bar_lines_policy(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    fid: FrameId,
) -> Result<implied_resize::ResizePolicy, Flow> {
    let inhibit = eval.eval_symbol_by_id(intern("frame-inhibit-implied-resize"))?;
    let symbols = eval.symbol_mode();
    let frame = eval
        .frame_manager()
        .get(fid)
        .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
    implied_resize::policy(
        frame,
        inhibit,
        implied_resize_creation_phase(frame),
        implied_resize::ImpliedResizeReason::ToolBarLines,
        implied_resize::ResizeAxis::Vertical,
        symbols,
    )
}

/// True when `frame-inhibit-implied-resize` inhibits an outer-window resize for
/// `tool-bar-lines` on `fid` (`src/nsfns.m:770`, `src/frame.c:200-217`).
#[cfg(target_os = "macos")]
pub fn tool_bar_lines_implied_resize_inhibited(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    fid: FrameId,
) -> bool {
    matches!(
        tool_bar_lines_policy(eval, fid),
        Ok(implied_resize::ResizePolicy::PreserveAllocation)
    )
}

/// `(set-frame-height FRAME HEIGHT &optional PRETEND PIXELWISE)` -> nil.
#[doc(hidden)]
pub fn builtin_set_frame_height(
    ctx: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_min_args("set-frame-height", &args, 2)?;
    expect_max_args("set-frame-height", &args, 4)?;
    let (frames, mut buffers) = ctx.frame_manager_and_buffer_view_mut();
    let fid = resolve_frame_id_in_state(
        frames,
        &mut buffers,
        Some(&args[0]),
        crate::emacs_core::window_cmds::FrameDomain::Live,
    )?;
    let pretend = args.get(2).is_some_and(|v| v.is_truthy());
    let pixelwise = args.get(3).is_some_and(|v| v.is_truthy());
    let old_root_bounds = ctx
        .frame_manager()
        .get(fid)
        .map(|frame| *frame.root_window().bounds());
    let (current_text_width_px, char_height, uses_window_system_pixels) = {
        let frame = &mut ctx
            .frame_manager()
            .get(fid)
            .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
        (
            frame_text_width_pixels_in_state(&ctx.frame_manager(), fid),
            frame.char_height,
            frame_uses_window_system_pixels(frame),
        )
    };
    let requested_height_px = check_frame_pixels(&args[1], pixelwise, char_height)?;
    let text_height_px = clamp_requested_text_height_pixels(ctx, fid, requested_height_px)?;
    if uses_window_system_pixels {
        if ctx.has_frame_host_route() && !pretend {
            let desired_cols = {
                let frame = ctx
                    .frame_manager()
                    .get(fid)
                    .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
                frame_total_cols(frame)
            };
            let desired_total_lines = ((text_height_px as f32) / char_height.max(1.0))
                .ceil()
                .max(1.0) as i64;
            let include_tool_bar = explicit_outer_includes_tool_bar(ctx, fid)?;
            let sent_deadline = sent_resize_deadline(ctx)?;
            ctx.sync_pending_resize_events();
            super::window_cmds::with_frame_resize_host(ctx, |frames, buffers, host| {
                request_live_gui_frame_resize_and_keep_pending(
                    frames,
                    buffers,
                    host,
                    fid,
                    if pixelwise {
                        FrameResizeRequest::TextPixels {
                            width: current_text_width_px,
                            height: text_height_px,
                        }
                    } else {
                        FrameResizeRequest::Cells {
                            cols: desired_cols,
                            total_lines: desired_total_lines,
                        }
                    },
                    include_tool_bar,
                    sent_deadline,
                )
            })?;
            wait_for_live_gui_resize_after_request(ctx, fid)?;
        } else {
            let include_tool_bar = explicit_outer_includes_tool_bar(ctx, fid)?;
            super::window_cmds::with_frame_resize_host(ctx, |frames, buffers, host| {
                request_live_gui_frame_resize(
                    frames,
                    buffers,
                    host,
                    fid,
                    current_text_width_px,
                    text_height_px,
                    pretend,
                    include_tool_bar,
                )
            })?;
        }
    } else if ctx
        .frame_manager()
        .get(fid)
        .is_some_and(|frame| frame.parent_frame.as_frame_id().is_some())
    {
        let cols = {
            let frame = &mut ctx
                .frame_manager()
                .get(fid)
                .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
            frame_total_cols(frame)
        };
        let text_lines = ((text_height_px as f32) / char_height.max(1.0))
            .floor()
            .max(1.0) as i64;
        let frame = &mut ctx
            .frame_manager_mut()
            .get_mut(fid)
            .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
        set_frame_text_size(frame, cols, text_lines);
    } else if ctx
        .frame_manager()
        .get(fid)
        .is_some_and(|frame| frame.displays_chrome)
    {
        let (cols, text_lines) = {
            let frame = ctx
                .frame_manager()
                .get(fid)
                .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
            let cols = (frame.width as f32 / frame.char_width.max(1.0))
                .floor()
                .max(1.0) as i64;
            let text_lines = (text_height_px as f32 / frame.char_height.max(1.0))
                .floor()
                .max(1.0) as i64;
            (cols, text_lines)
        };
        resize_live_top_level_tty_frame(ctx, fid, cols, text_lines, pretend)?;
    } else {
        // Non-displayed (--batch) initial frame: GNU keeps delayed initial
        // width/height parameters unchanged while laying out windows to the
        // requested text size.  Fset_frame_height and Fset_frame_width call
        // adjust_frame_size exactly as Fset_frame_size does (frame.c), so the
        // windows are resized here whatever the redisplay-hook policy, as
        // set-frame-size's batch path already does.
        let frame = ctx
            .frame_manager_mut()
            .get_mut(fid)
            .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
        let cols = (frame.root_window().bounds().width / frame.char_width.max(1.0))
            .floor()
            .max(1.0) as i64;
        let text_lines = (text_height_px as f32 / frame.char_height.max(1.0))
            .floor()
            .max(1.0) as i64;
        frame.set_window_layout_text_size(cols, text_lines);
        sync_batch_non_window_frame_totals(frame, cols, text_lines);
    }
    if ctx
        .frame_manager()
        .get(fid)
        .map(|frame| *frame.root_window().bounds())
        != old_root_bounds
    {
        adjust_frame_glyph_matrices(ctx, fid);
        ctx.gnu_mark_frame_redisplay(fid);
        ctx.gnu_mark_frame_window_change(fid);
        // A child frame's new size reaches the compositor only through the
        // PARENT's published display state, and a parent's redisplay
        // signature does not carry a child's geometry: under the legacy
        // policy the resize would be skipped and the child would keep its
        // old size on screen (the animation fixture's 12s resize never
        // reached the render thread).  Bump the generation as a move does.
        ctx.invalidate_redisplay();
    }
    Ok(Value::NIL)
}

/// `(set-frame-width FRAME WIDTH &optional PRETEND PIXELWISE)` -> nil.
#[doc(hidden)]
pub fn builtin_set_frame_width(
    ctx: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_min_args("set-frame-width", &args, 2)?;
    expect_max_args("set-frame-width", &args, 4)?;
    let (frames, mut buffers) = ctx.frame_manager_and_buffer_view_mut();
    let fid = resolve_frame_id_in_state(
        frames,
        &mut buffers,
        Some(&args[0]),
        crate::emacs_core::window_cmds::FrameDomain::Live,
    )?;
    let pretend = args.get(2).is_some_and(|v| v.is_truthy());
    let pixelwise = args.get(3).is_some_and(|v| v.is_truthy());
    let old_root_bounds = ctx
        .frame_manager()
        .get(fid)
        .map(|frame| *frame.root_window().bounds());
    let (current_text_height_px, char_width, uses_window_system_pixels) = {
        let frame = &mut ctx
            .frame_manager()
            .get(fid)
            .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
        (
            frame_text_height_pixels(frame),
            frame.char_width,
            frame_uses_window_system_pixels(frame),
        )
    };
    let requested_width_px = check_frame_pixels(&args[1], pixelwise, char_width)?;
    let text_width_px = clamp_requested_text_width_pixels(ctx, fid, requested_width_px)?;
    if uses_window_system_pixels {
        if ctx.has_frame_host_route() && !pretend {
            let sent_deadline = sent_resize_deadline(ctx)?;
            ctx.sync_pending_resize_events();
            super::window_cmds::with_frame_resize_host(ctx, |frames, buffers, host| {
                request_live_gui_frame_resize_and_keep_pending(
                    frames,
                    buffers,
                    host,
                    fid,
                    FrameResizeRequest::TextWidth(text_width_px),
                    true,
                    sent_deadline,
                )
            })?;
            wait_for_live_gui_resize_after_request(ctx, fid)?;
        } else {
            super::window_cmds::with_frame_resize_host(ctx, |frames, buffers, host| {
                request_live_gui_frame_resize(
                    frames,
                    buffers,
                    host,
                    fid,
                    text_width_px,
                    current_text_height_px,
                    pretend,
                    true,
                )
            })?;
        }
    } else if ctx
        .frame_manager()
        .get(fid)
        .is_some_and(|frame| frame.parent_frame.as_frame_id().is_some())
    {
        let text_lines = {
            let frame = &mut ctx
                .frame_manager()
                .get(fid)
                .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
            frame_text_lines(frame)
        };
        let cols = ((text_width_px as f32) / char_width.max(1.0))
            .floor()
            .max(1.0) as i64;
        let frame = &mut ctx
            .frame_manager_mut()
            .get_mut(fid)
            .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
        set_frame_text_size(frame, cols, text_lines);
    } else if ctx
        .frame_manager()
        .get(fid)
        .is_some_and(|frame| frame.displays_chrome)
    {
        let (cols, text_lines) = {
            let frame = ctx
                .frame_manager()
                .get(fid)
                .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
            let cols = (text_width_px as f32 / frame.char_width.max(1.0))
                .floor()
                .max(1.0) as i64;
            let text_lines = frame_realized_lines(frame);
            (cols, text_lines)
        };
        resize_live_top_level_tty_frame(ctx, fid, cols, text_lines, pretend)?;
    } else {
        // Non-displayed (--batch) initial frame: GNU keeps delayed initial
        // width/height parameters unchanged while laying out windows to the
        // requested text size.  Fset_frame_height and Fset_frame_width call
        // adjust_frame_size exactly as Fset_frame_size does (frame.c), so the
        // windows are resized here whatever the redisplay-hook policy, as
        // set-frame-size's batch path already does.
        let frame = ctx
            .frame_manager_mut()
            .get_mut(fid)
            .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
        let cols = (text_width_px as f32 / frame.char_width.max(1.0))
            .floor()
            .max(1.0) as i64;
        let mini_height = frame
            .minibuffer_leaf
            .as_ref()
            .map_or(0.0, |mini| mini.bounds().height);
        let text_lines = ((frame.root_window().bounds().height + mini_height)
            / frame.char_height.max(1.0))
        .floor()
        .max(1.0) as i64;
        frame.set_window_layout_text_size(cols, text_lines);
        sync_batch_non_window_frame_totals(frame, cols, text_lines);
    }
    if ctx
        .frame_manager()
        .get(fid)
        .map(|frame| *frame.root_window().bounds())
        != old_root_bounds
    {
        adjust_frame_glyph_matrices(ctx, fid);
        ctx.gnu_mark_frame_redisplay(fid);
        ctx.gnu_mark_frame_window_change(fid);
        // A child frame's new size reaches the compositor only through the
        // PARENT's published display state, and a parent's redisplay
        // signature does not carry a child's geometry: under the legacy
        // policy the resize would be skipped and the child would keep its
        // old size on screen (the animation fixture's 12s resize never
        // reached the render thread).  Bump the generation as a move does.
        ctx.invalidate_redisplay();
    }
    Ok(Value::NIL)
}

/// Resize a live displayed top-level TTY frame (GNU `adjust_frame_size`,
/// `src/frame.c:1045-1101`).
///
/// Updates native frame dimensions (`FRAME_PIXEL_WIDTH`/`HEIGHT`,
/// `FRAME_TOTAL_COLS`/`LINES`, `FRAME_COLS`/`LINES`) and the window tree.
/// When `!pretend`, also updates `frame.tty_device_size` (GNU
/// `FrameCols(tty)`/`FrameRows(tty)`, `src/frame.c:1053,1088`) on the axis
/// or axes that changed; when `pretend` is true, the TTY output device
/// dimensions are preserved.
fn resize_live_top_level_tty_frame(
    ctx: &mut neovm_eval::emacs_core::eval::Context,
    fid: FrameId,
    cols: i64,
    text_lines: i64,
    pretend: bool,
) -> Result<(), Flow> {
    let (frames, buffers) = ctx.frame_manager_and_buffer_view_mut();
    let frame = frames
        .get_mut(fid)
        .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
    let char_w = frame.char_width.max(1.0).round() as u32;
    let char_h = frame.char_height.max(1.0).round() as u32;
    let top_margin = frame.frame_top_margin();
    let new_native_width = (cols.max(1) as u32).saturating_mul(char_w).max(1);
    let new_native_height = ((text_lines.max(1).saturating_add(top_margin)) as u32)
        .saturating_mul(char_h)
        .max(1);
    let old_width = frame.width;
    let old_height = frame.height;
    let prev_tty_device_size = frame.tty_device_size;
    frame.resize_pixelwise_with_buffer_constraints(&buffers, new_native_width, new_native_height);
    if pretend {
        frame.tty_device_size = prev_tty_device_size;
    } else {
        let mut device = prev_tty_device_size.unwrap_or(crate::window::TtyDeviceSize {
            cols: old_width,
            rows: old_height,
        });
        if new_native_width != old_width {
            device.cols = new_native_width;
        }
        if new_native_height != old_height {
            device.rows = new_native_height;
        }
        frame.tty_device_size = Some(device);
    }
    Ok(())
}

/// `(set-frame-size FRAME WIDTH HEIGHT &optional PIXELWISE)` -> nil.
#[doc(hidden)]
pub fn builtin_set_frame_size(
    ctx: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_min_args("set-frame-size", &args, 3)?;
    expect_max_args("set-frame-size", &args, 4)?;
    let (frames, mut buffers) = ctx.frame_manager_and_buffer_view_mut();
    let fid = resolve_frame_id_in_state(
        frames,
        &mut buffers,
        Some(&args[0]),
        crate::emacs_core::window_cmds::FrameDomain::Live,
    )?;
    let pixelwise = args.get(3).is_some_and(|v| v.is_truthy());
    let old_root_bounds = ctx
        .frame_manager()
        .get(fid)
        .map(|frame| *frame.root_window().bounds());
    let (char_width, char_height, uses_window_system_pixels) = {
        let frame = &mut ctx
            .frame_manager()
            .get(fid)
            .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
        (
            frame.char_width,
            frame.char_height,
            frame_uses_window_system_pixels(frame),
        )
    };
    let requested_width_px = check_frame_pixels(&args[1], pixelwise, char_width)?;
    let requested_height_px = check_frame_pixels(&args[2], pixelwise, char_height)?;
    let text_width_px = clamp_requested_text_width_pixels(ctx, fid, requested_width_px)?;
    let text_height_px = clamp_requested_text_height_pixels(ctx, fid, requested_height_px)?;
    tracing::debug!(
        "set-frame-size: fid={:?} pixelwise={} gui={} requested_text={}x{} char={}x{}",
        fid,
        pixelwise,
        uses_window_system_pixels,
        text_width_px,
        text_height_px,
        char_width,
        char_height
    );
    if uses_window_system_pixels {
        let desired_cols = ((text_width_px as f32) / char_width.max(1.0))
            .ceil()
            .max(1.0) as i64;
        let desired_total_lines = ((text_height_px as f32) / char_height.max(1.0))
            .ceil()
            .max(1.0) as i64;
        if ctx.has_frame_host_route() {
            let include_tool_bar = explicit_outer_includes_tool_bar(ctx, fid)?;
            let sent_deadline = sent_resize_deadline(ctx)?;
            ctx.sync_pending_resize_events();
            super::window_cmds::with_frame_resize_host(ctx, |frames, buffers, host| {
                request_live_gui_frame_resize_and_keep_pending(
                    frames,
                    buffers,
                    host,
                    fid,
                    if pixelwise {
                        FrameResizeRequest::TextPixels {
                            width: text_width_px,
                            height: text_height_px,
                        }
                    } else {
                        FrameResizeRequest::Cells {
                            cols: desired_cols,
                            total_lines: desired_total_lines,
                        }
                    },
                    include_tool_bar,
                    sent_deadline,
                )
            })?;
            wait_for_live_gui_resize_after_request(ctx, fid)?;
        } else {
            let include_tool_bar = explicit_outer_includes_tool_bar(ctx, fid)?;
            super::window_cmds::with_frame_resize_host(ctx, |frames, buffers, host| {
                request_live_gui_frame_resize(
                    frames,
                    buffers,
                    host,
                    fid,
                    text_width_px,
                    text_height_px,
                    false,
                    include_tool_bar,
                )
            })?;
        }
    } else if ctx
        .frame_manager()
        .get(fid)
        .is_some_and(|frame| frame.parent_frame.as_frame_id().is_some())
    {
        let cols = ((text_width_px as f32) / char_width.max(1.0))
            .floor()
            .max(1.0) as i64;
        let text_lines = ((text_height_px as f32) / char_height.max(1.0))
            .floor()
            .max(1.0) as i64;
        let frame = &mut ctx
            .frame_manager_mut()
            .get_mut(fid)
            .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
        tracing::debug!(
            "set-frame-size: non-gui fallback fid={:?} cols={} text_lines={}",
            fid,
            cols,
            text_lines
        );
        set_frame_text_size(frame, cols, text_lines);
    } else if ctx
        .frame_manager()
        .get(fid)
        .is_some_and(|frame| frame.displays_chrome)
    {
        // Live displayed top-level TTY frame (GNU `FRAME_TERMCAP_P`):
        // `adjust_frame_size` updates `FRAME_COLS`/`FRAME_LINES`/
        // `FRAME_PIXEL_*`/`FRAME_TOTAL_*`, resizes the window tree, and
        // updates `FrameCols`/`FrameRows` on the TTY device (`pretend = false`,
        // `src/frame.c:1051-1101`).
        let cols = ((text_width_px as f32) / char_width.max(1.0))
            .floor()
            .max(1.0) as i64;
        let text_lines = ((text_height_px as f32) / char_height.max(1.0))
            .floor()
            .max(1.0) as i64;
        tracing::debug!(
            "set-frame-size: live tty fid={:?} cols={} text_lines={}",
            fid,
            cols,
            text_lines
        );
        resize_live_top_level_tty_frame(ctx, fid, cols, text_lines, false)?;
    } else {
        // Non-displayed (--batch) initial frame: GNU's `make_initial_frame`
        // queues a delayed `change_frame_size(80, 25)` that never drains
        // without redisplay, so `frame-width`/`frame-height` keep reporting
        // 80x25 while windows are laid out to the requested text size.
        let cols = ((text_width_px as f32) / char_width.max(1.0))
            .floor()
            .max(1.0) as i64;
        let text_lines = ((text_height_px as f32) / char_height.max(1.0))
            .floor()
            .max(1.0) as i64;
        tracing::debug!(
            "set-frame-size: batch tty fid={:?} cols={} text_lines={}",
            fid,
            cols,
            text_lines
        );
        let target_root_bounds = ctx.frame_manager().get(fid).map(|frame| {
            let cw = frame.char_width.max(1.0);
            let ch = frame.char_height.max(1.0);
            let top_margin = frame.frame_top_margin();
            let minibuffer_lines = i64::from(frame.minibuffer_leaf.is_some());
            let root_lines = (text_lines - minibuffer_lines).max(1);
            neovm_edit::emacs_core::display_metrics::Rect::new(
                0.0,
                top_margin as f32 * ch,
                cols.max(1) as f32 * cw,
                root_lines as f32 * ch,
            )
        });
        // GNU `adjust_frame_size` -> `resize_frame_windows`
        // (`src/window.c:5087-5117`) resizes a combination root window through
        // `window--resize-root-window` + `window--pixel-to-total` on both axes.
        let planned = if let Some(target_bounds) = target_root_bounds {
            super::window_cmds::resize_planner::reconcile_root_window_to_bounds(
                ctx,
                fid,
                target_bounds,
                super::window_cmds::resize_planner::UnchangedAxisPolicy::ResizeBothAxes,
            )?
        } else {
            false
        };
        let frame = ctx
            .frame_manager_mut()
            .get_mut(fid)
            .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
        if planned {
            frame.clear_pending_delayed_size_change();
            frame.reposition_minibuffer_below_root();
        } else {
            frame.set_window_layout_text_size(cols, text_lines);
        }
        sync_batch_non_window_frame_totals(frame, cols, text_lines);
    }
    if ctx
        .frame_manager()
        .get(fid)
        .map(|frame| *frame.root_window().bounds())
        != old_root_bounds
    {
        adjust_frame_glyph_matrices(ctx, fid);
        ctx.gnu_mark_frame_redisplay(fid);
        ctx.gnu_mark_frame_window_change(fid);
        // A child frame's new size reaches the compositor only through the
        // PARENT's published display state, and a parent's redisplay
        // signature does not carry a child's geometry: under the legacy
        // policy the resize would be skipped and the child would keep its
        // old size on screen (the animation fixture's 12s resize never
        // reached the render thread).  Bump the generation as a move does.
        ctx.invalidate_redisplay();
    }
    Ok(Value::NIL)
}

/// Schedule the repaint a frame's changed geometry needs.
///
/// A GUI frame's placement and size only reach the compositor through the
/// next published display state.  A moved frame changes neither its root
/// window nor the parent's redisplay signature; GNU moves the native window
/// inside the same call (`set_frame_offset_hook`, src/frame.c:5366-5369),
/// while Neomacs composites child frames itself, so publishing IS the move.
/// A resized child frame has the same problem: the size lives in the child's
/// geometry, which no parent signature covers.  Both redisplay policies are
/// covered: the per-frame GNU mark (fset_redisplay) and the generation bump
/// the legacy engine's idle-skip test reads.
fn mark_frame_geometry_changed(eval: &mut neovm_eval::emacs_core::eval::Context, frame: FrameId) {
    eval.gnu_mark_frame_redisplay(frame);
    eval.invalidate_redisplay();
}

/// `(set-frame-position FRAME X Y)` -> t.
#[doc(hidden)]
pub fn builtin_set_frame_position(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_args("set-frame-position", &args, 3)?;
    let fid = resolve_frame_id_in_state(
        frames,
        &mut buffers,
        Some(&args[0]),
        crate::emacs_core::window_cmds::FrameDomain::Live,
    )?;
    let frame = frames
        .get(fid)
        .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
    // GNU frame.c: GUI offsets use signed edges; TTY child offsets are literal.
    let origin = if frame_uses_window_system_pixels(frame) {
        FrameCoordinateOrigin::SignedEdges
    } else {
        FrameCoordinateOrigin::Absolute
    };
    let x = FramePositionSpec::from_coordinate(args[1], origin)?;
    let y = FramePositionSpec::from_coordinate(args[2], origin)?;
    let positioned =
        frame.effective_window_system().is_some() || frame.parent_frame.as_frame_id().is_some();
    let moved = positioned && apply_frame_position(frames, fid, Some(x), Some(y));
    if moved {
        mark_frame_geometry_changed(eval, fid);
    }
    move_gui_frame_window(eval, fid, Some(x), Some(y))?;
    Ok(Value::T)
}

/// GNU's `x_set_offset` moves the native window as well as recording
/// `left`/`top`; without this, Lisp saw the new position while the window
/// stayed where it was.
fn move_gui_frame_window(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    fid: FrameId,
    left: Option<FramePositionSpec>,
    top: Option<FramePositionSpec>,
) -> Result<(), Flow> {
    let Some(frame) = eval.frame_manager().get(fid) else {
        return Ok(());
    };
    if frame.effective_window_system().is_none() || frame.parent_frame.as_frame_id().is_some() {
        return Ok(());
    }
    let Some((x, y)) = absolute_window_position(left, top) else {
        return Ok(());
    };
    eval.frame_host(
        neovm_eval::emacs_core::eval::frame_host::FrameHostRequest::Position { frame: fid.0, x, y },
    )?;
    Ok(())
}

/// `(set-frame-size-and-position-pixelwise FRAME WIDTH HEIGHT LEFT TOP &optional GRAVITY)` -> nil.
#[doc(hidden)]
pub fn builtin_set_frame_size_and_position_pixelwise(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_min_args("set-frame-size-and-position-pixelwise", &args, 5)?;
    expect_max_args("set-frame-size-and-position-pixelwise", &args, 6)?;
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    let fid = resolve_frame_id_in_state(
        frames,
        &mut buffers,
        Some(&args[0]),
        crate::emacs_core::window_cmds::FrameDomain::Live,
    )?;
    let left = FramePositionSpec::from_coordinate(args[3], FrameCoordinateOrigin::Absolute)?;
    let top = FramePositionSpec::from_coordinate(args[4], FrameCoordinateOrigin::Absolute)?;
    if let Some(gravity) = args.get(5)
        && gravity.is_truthy()
    {
        let gravity = expect_int(gravity)?;
        if !(0..=10).contains(&gravity) {
            return Err(signal(
                LispCondition::ArgsOutOfRange,
                vec![
                    *args.get(5).expect("gravity"),
                    Value::fixnum(0),
                    Value::fixnum(10),
                ],
            ));
        }
    }

    let uses_window_system_pixels = eval
        .frame_manager()
        .get(fid)
        .is_some_and(frame_uses_window_system_pixels);
    let is_child_frame = eval
        .frame_manager()
        .get(fid)
        .is_some_and(|frame| frame.parent_frame.as_frame_id().is_some());

    // GNU `Fset_frame_size_and_position_pixelwise` (`src/frame.c:4730-4745`):
    // GUI backends with `set_window_size_and_position_hook` (X11/NS/W32)
    // require positive `1..=INT_MAX` width and height via
    // `check_integer_range`; non-window frames delegate to `Fset_frame_size`,
    // which uses `check_frame_pixels` and clamps to minimum window dimensions.
    if uses_window_system_pixels {
        let _ = check_positive_frame_pixels(&args[1])?;
        let _ = check_positive_frame_pixels(&args[2])?;
    }

    builtin_set_frame_size(eval, &[args[0], args[1], args[2], Value::T])?;
    if uses_window_system_pixels || is_child_frame {
        if apply_frame_position(eval.frame_manager_mut(), fid, Some(left), Some(top)) {
            mark_frame_geometry_changed(eval, fid);
        }
        move_gui_frame_window(eval, fid, Some(left), Some(top))?;
    } else {
        let frame = eval
            .frame_manager_mut()
            .get_mut(fid)
            .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
        frame.set_parameter(Value::symbol("left"), args[3]);
        frame.set_parameter(Value::symbol("top"), args[4]);
    }
    Ok(Value::NIL)
}

/// S3b.3 case 3c: open a new TTY host on main's restored Context, install the
/// opened terminal into the World-carried terminal manager, and run any
/// deferred batch redisplay installer.
///
/// Leaves main's dynamic bindings untouched (F9): returns `erase_char` in
/// `OpenTtyMainJobOutcome::Opened` so the requesting thread publishes
/// `tty-erase-char` on its own Context. Allocates `terminal_id` monotonically
/// on main (matching GNU `create_terminal` under the lock, S3b.3 R1) and binds
/// the draft frame to that ID once installed.
#[doc(hidden)]
pub fn open_tty_main_job_on_main(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    frame_id: FrameId,
    device: String,
    terminal_type: String,
) -> Result<neovm_eval::host_effect::contracts::OpenTtyMainJobOutcome, String> {
    if device.is_empty() {
        return Err("Invalid terminal device".to_string());
    }
    if terminal_type.is_empty() {
        return Err("Invalid terminal type".to_string());
    }
    if let Some(terminal_id) = super::terminal::pure::active_tty_terminal_id_by_name(&device) {
        return Ok(
            neovm_eval::host_effect::contracts::OpenTtyMainJobOutcome::ExistingTerminal {
                terminal_id,
            },
        );
    }
    if eval.tty_frame_host_factory.is_none() {
        return Err("TTY frame host unavailable".to_string());
    }
    let terminal_id = super::terminal::pure::allocate_terminal_id();
    let request = super::terminal::pure::TtyFrameOpenRequest::new(
        terminal_id,
        frame_id,
        device,
        terminal_type,
    )?;
    let opened = eval
        .tty_frame_host_factory
        .as_mut()
        .expect("tty_frame_host_factory presence checked above")
        .open_tty(request.clone())?;
    let erase_char = opened.erase_char();
    let size = super::terminal::pure::install_opened_tty(&request, opened)?;
    eval.frame_manager_mut()
        .move_frame_to_terminal(frame_id, terminal_id);
    // GNU `init_tty` (`src/term.c:4789-4793`): "Don't let the initial kboard
    // remain current longer than necessary."  The new terminal's keyboard
    // becomes current while the selected frame stays where it is.
    if super::terminal::pure::live_terminal_output_method_for_id(
        eval.current_kboard().terminal().get(),
    ) == Some(super::terminal::pure::TerminalOutputMethod::Initial)
    {
        eval.set_current_kboard(eval.terminal_kboard(terminal_id));
    }
    // The host is open. Arm batch redisplay only now: doing it at startup
    // built the display runtime (and its font database) for every batch
    // process, including ones that never call make-terminal-frame.
    let deferred_redisplay = eval
        .tty_frame_host_factory
        .as_mut()
        .and_then(|factory| factory.take_deferred_redisplay());
    if let Some(install) = deferred_redisplay {
        install(eval);
    }
    Ok(
        neovm_eval::host_effect::contracts::OpenTtyMainJobOutcome::Opened {
            terminal_id,
            columns: size.columns(),
            rows: size.rows(),
            erase_char,
        },
    )
}

/// Sentinel terminal ID placed on a draft TTY frame before main allocates its
/// real monotonic terminal ID inside `open_tty_main_job_on_main` (S3b.3 R1).
const DRAFT_TERMINAL_ID: u64 = u64::MAX;

/// `(make-terminal-frame PARMS)` -> frame.
#[doc(hidden)]
pub fn builtin_make_terminal_frame(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("make-terminal-frame", &args, 1)?;
    if !args[0].is_nil() && !args[0].is_cons() {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("listp"), args[0]],
        ));
    }
    let parameters = args[0];
    let tty_device = terminal_frame_string_parameter(args[0], "tty")?;
    let tty_type = terminal_frame_string_parameter(args[0], "tty-type")?;

    if let Some(device) = tty_device {
        let terminal_type = tty_type
            .ok_or_else(|| signal("error", vec![Value::string("Invalid terminal type")]))?;
        if let Some(terminal_id) = super::terminal::pure::active_tty_terminal_id_by_name(&device) {
            return make_terminal_frame_on_existing_terminal(eval, args, terminal_id);
        }
        let policy = super::window_cmds::HiddenBufferPolicy::current(eval);
        let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
        let root = super::window_cmds::NewFrameRootBuffer::choose(&mut buffers, policy);
        let frame = make_frame_plain_on_terminal(
            frames,
            &mut buffers,
            args,
            root,
            DRAFT_TERMINAL_ID,
            80,
            25,
        )?;
        let frame_id = FrameId(frame.as_frame_id().expect("make-frame returned a frame"));
        if eval
            .frame_manager()
            .get(frame_id)
            .is_none_or(|frame| frame.terminal_id() != DRAFT_TERMINAL_ID)
        {
            let _ = delete_frame_capturing_geometry(eval.frame_manager_mut(), frame_id);
            return Err(signal(
                "error",
                vec![Value::string(
                    "A terminal child frame cannot use a different terminal than its parent",
                )],
            ));
        }
        if device.is_empty() {
            let _ = delete_frame_capturing_geometry(eval.frame_manager_mut(), frame_id);
            return Err(signal(
                "error",
                vec![Value::string("Invalid terminal device")],
            ));
        }
        if terminal_type.is_empty() {
            let _ = delete_frame_capturing_geometry(eval.frame_manager_mut(), frame_id);
            return Err(signal(
                "error",
                vec![Value::string("Invalid terminal type")],
            ));
        }
        let routed = eval.host_route_tier().is_routed();
        let outcome = if routed {
            // S3b.3 case 3c: open and install the native TTY host on main's
            // restored Context via `MainJobRequest::OpenTty`. Root `parameters`
            // (`args[0]` alist) and `frame` across the worker's park so main's
            // GC cannot collect them while serving the job (S3b.3 §2.5).
            match eval.routed_host_hop(&[parameters, frame][..], |eval| {
                eval.open_tty_via_main_job(frame_id, &device, &terminal_type)
            }) {
                Ok(outcome) => outcome,
                Err(flow) => {
                    let _ = delete_frame_capturing_geometry(eval.frame_manager_mut(), frame_id);
                    // S1 / R1: if main already installed a terminal for
                    // `frame_id` before the worker failed on reply decode or
                    // parked-root retirement, roll back that exact terminal
                    // (closing its fd and restoring raw modes) without touching
                    // any sibling worker's terminal.
                    super::terminal::pure::rollback_opened_tty_for_frame(eval, frame_id);
                    return Err(flow);
                }
            }
        } else {
            open_tty_main_job_on_main(eval, frame_id, device, terminal_type)
        };
        let (terminal_id, size, erase_char) = match outcome {
            Ok(neovm_eval::host_effect::contracts::OpenTtyMainJobOutcome::Opened {
                terminal_id,
                columns,
                rows,
                erase_char,
            }) => match super::terminal::pure::TtyFrameSize::new(columns, rows) {
                Some(size) => (terminal_id, size, erase_char),
                None => {
                    let _ = delete_frame_capturing_geometry(eval.frame_manager_mut(), frame_id);
                    super::terminal::pure::rollback_opened_tty_for_frame(eval, frame_id);
                    return Err(signal(
                        "error",
                        vec![Value::string("Screen size is too small")],
                    ));
                }
            },
            Ok(neovm_eval::host_effect::contracts::OpenTtyMainJobOutcome::ExistingTerminal {
                terminal_id: existing_terminal_id,
            }) => {
                let _ = delete_frame_capturing_geometry(eval.frame_manager_mut(), frame_id);
                return make_terminal_frame_on_existing_terminal(
                    eval,
                    &[parameters],
                    existing_terminal_id,
                );
            }
            Err(message) => {
                let _ = delete_frame_capturing_geometry(eval.frame_manager_mut(), frame_id);
                return Err(signal("error", vec![Value::string(message)]));
            }
        };
        // GNU `init_sys_modes` (`src/sysdep.c:1112-1130`) sets
        // `Vtty_erase_char = Qnil` and returns immediately when
        // `noninteractive` is set; otherwise it publishes the terminal's saved
        // `VERASE` byte so `normal-erase-is-backspace-setup-frame`
        // (`lisp/simple.el`) decides whether Backspace deletes or opens the
        // help prefix. Publishing on the requesting thread preserves main's
        // active dynamic `let` bindings when a worker opens the tty (F9), and
        // replaces whatever startup left when a client attaches to a daemon.
        let erase_value = if eval.noninteractive() {
            Value::NIL
        } else {
            Value::fixnum(i64::from(erase_char))
        };
        eval.set_variable("tty-erase-char", erase_value);
        let (menu, tab) = (
            tty_root_bar_lines(eval, parameters, "menu-bar-lines", "menu-bar-mode"),
            tty_root_bar_lines(eval, parameters, "tab-bar-lines", "tab-bar-mode"),
        );
        let (clamped_cols, clamped_rows) =
            clamped_tty_root_cells(size.columns(), size.rows(), menu, tab);
        let clamped_size = super::terminal::pure::TtyFrameSize::new(clamped_cols, clamped_rows)
            .expect("clamped tty root cells are non-zero");
        let displays_chrome = !eval.noninteractive();
        let (frames, buffers) = eval.frame_manager_and_buffer_view_mut();
        frames.move_frame_to_terminal(frame_id, terminal_id);
        if let Some(frame) = frames.get_mut(frame_id) {
            configure_root_tty_frame_bars_and_viewport(
                frame,
                &buffers,
                parameters,
                clamped_size,
                menu,
                tab,
                displays_chrome,
            );
        }
        // GNU frame.c:1822-1823 initializes basic faces eagerly only outside batch.
        super::xfaces::realization::initialize_new_terminal_frame_faces(
            eval, frame_id, parameters,
        )?;
        return Ok(frame);
    }
    // GNU `Fmake_terminal_frame` -> `init_tty` signals "Unknown terminal type"
    // when the terminal has no type (--batch). Mirror that.
    // A hosted Green worker reaches main's display host over the hop (S3b.1
    // class 3c), so it has a terminal as main does.
    if !eval.has_frame_host_route() && !super::terminal::pure::selected_terminal_is_usable_tty(eval)
    {
        return Err(signal(
            "error",
            vec![Value::string("Unknown terminal type")],
        ));
    }
    let terminal_id = eval
        .frame_manager()
        .selected_frame()
        .map(|frame| frame.terminal_id())
        .unwrap_or(0);
    make_terminal_frame_on_existing_terminal(eval, args, terminal_id)
}

fn make_terminal_frame_on_existing_terminal(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
    terminal_id: u64,
) -> EvalResult {
    let parameters = args.first().copied().unwrap_or(Value::NIL);
    let stored = eval
        .frame_manager()
        .selected_frame()
        .filter(|frame| frame.terminal_id() == terminal_id)
        .map(|frame| (frame.width, frame.height))
        .or_else(|| {
            eval.frame_manager()
                .frame_list()
                .into_iter()
                .filter_map(|frame_id| eval.frame_manager().get(frame_id))
                .find(|frame| {
                    frame.terminal_id() == terminal_id && frame.parent_frame.as_frame_id().is_none()
                })
                .map(|frame| (frame.width, frame.height))
        })
        .unwrap_or((80, 25));
    // GNU sizes a root frame from the terminal, not from the selected frame
    // (`frame.c:1850-1863`). A child keeps its parameter / parent geometry.
    let parent = live_parent_frame_parameter(eval, parameters);
    let (menu, tab) = if parent.is_some() {
        (0, 0)
    } else {
        (
            tty_root_bar_lines(eval, parameters, "menu-bar-lines", "menu-bar-mode"),
            tty_root_bar_lines(eval, parameters, "tab-bar-lines", "tab-bar-mode"),
        )
    };
    let (width, height) = if parent.is_some() {
        (stored.0.max(1), stored.1.max(1))
    } else {
        let (cols, rows) = root_tty_winsize(terminal_id, stored);
        clamped_tty_root_cells(cols, rows, menu, tab)
    };
    let policy = super::window_cmds::HiddenBufferPolicy::current(eval);
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    let root = super::window_cmds::NewFrameRootBuffer::choose(&mut buffers, policy);
    let frame =
        make_frame_plain_on_terminal(frames, &mut buffers, args, root, terminal_id, width, height)?;
    let frame_id = FrameId(frame.as_frame_id().expect("make-frame returned a frame"));
    if eval
        .frame_manager()
        .get(frame_id)
        .is_none_or(|frame| frame.terminal_id() != terminal_id)
    {
        let _ = delete_frame_capturing_geometry(eval.frame_manager_mut(), frame_id);
        return Err(signal(
            "error",
            vec![Value::string(
                "A terminal child frame cannot use a different terminal than its parent",
            )],
        ));
    }
    let displays_chrome = !eval.noninteractive();
    let Some(size) = super::terminal::pure::TtyFrameSize::new(width, height) else {
        let _ = delete_frame_capturing_geometry(eval.frame_manager_mut(), frame_id);
        return Err(signal(
            "error",
            vec![Value::string("Screen size is too small")],
        ));
    };
    let (frames, buffers) = eval.frame_manager_and_buffer_view_mut();
    if let Some(frame) = frames.get_mut(frame_id) {
        configure_root_tty_frame_bars_and_viewport(
            frame,
            &buffers,
            parameters,
            size,
            menu,
            tab,
            displays_chrome,
        );
    }
    super::xfaces::realization::initialize_new_terminal_frame_faces(eval, frame_id, parameters)?;
    Ok(frame)
}

/// Total character cells of a root tty frame after GNU's safe clamp.
///
/// `adjust_frame_size` with inhibit 5 (`frame.c:860-927`) never rejects a
/// zero winsize. The TTY arm of `frame_windows_min_size` (`frame.c:562-570`)
/// floors the text height at menu + tab + mode line + echo area, and
/// `window-safe-min-width` is 2. The returned height is the whole terminal:
/// that text floor plus the top margin. Attested on a 0x0 pty with the menu
/// bar on: `frame-width` 2, `frame-height` 3 (terminal rows 4). An 80x24
/// winsize stays 80 by 24, so `frame-height` is 23.
fn clamped_tty_root_cells(cols: u32, rows: u32, menu: u32, tab: u32) -> (u32, u32) {
    const MIN_COLS: u32 = 2;
    let mode_line = 1u32;
    let echo = 1u32;
    let top = menu.saturating_add(tab);
    let text_floor = top.saturating_add(mode_line).saturating_add(echo);
    let total_floor = text_floor.saturating_add(top);
    (cols.max(MIN_COLS), rows.max(total_floor))
}

fn root_tty_winsize(terminal_id: u64, stored: (u32, u32)) -> (u32, u32) {
    // GNU reads `get_tty_size(fileno(FRAME_TTY(f)->input))` (`frame.c:1861`).
    // `(0, 0)` is that answer. A terminal with no query, no host fd, and no
    // open size has nothing else to read, so the frame cells remain.
    super::terminal::pure::terminal_winsize_cells(terminal_id).unwrap_or(stored)
}

fn tty_root_bar_lines(
    eval: &neovm_eval::emacs_core::eval::Context,
    params: Value,
    parameter: &str,
    mode: &str,
) -> u32 {
    if let Some(lines) = alist_int_parameter(params, parameter) {
        return lines.max(0) as u32;
    }
    u32::from(
        eval.builtin_var_value_by_name(mode)
            .is_some_and(|value| value.is_truthy()),
    )
}

fn alist_int_parameter(params: Value, name: &str) -> Option<i64> {
    let items = neovm_value::value::list_to_vec(&params)?;
    let key = Value::from_sym_id(intern(name));
    for item in items {
        if item.is_cons() && item.cons_car() == key {
            return item.cons_cdr().as_int();
        }
    }
    None
}

fn live_parent_frame_parameter(
    eval: &neovm_eval::emacs_core::eval::Context,
    params: Value,
) -> Option<FrameId> {
    let items = neovm_value::value::list_to_vec(&params)?;
    let key = Value::from_sym_id(intern("parent-frame"));
    for item in items {
        if item.is_cons() && item.cons_car() == key {
            let id = FrameId(item.cons_cdr().as_frame_id()?);
            return eval.frame_manager().get(id).is_some().then_some(id);
        }
    }
    None
}

/// Seed GNU `make_terminal_frame`'s root menu-bar and tab-bar line parameters
/// (`src/frame.c:1602-1613`) and apply the clamped terminal viewport so both
/// new-TTY and existing-TTY root frames reserve the same top margin
/// (`frame-height = total_rows - menu_bar_lines - tab_bar_lines`).
fn configure_root_tty_frame_bars_and_viewport(
    frame: &mut crate::window::Frame,
    buffers: &BufferManager,
    parameters: Value,
    size: super::terminal::pure::TtyFrameSize,
    menu: u32,
    tab: u32,
    displays_chrome: bool,
) {
    if !frame_is_top_level_non_window(frame) {
        return;
    }
    // `make_terminal_frame` seeds the bars from the modes before
    // `adjust_frame_size` (`frame.c:1602-1607`). An explicit alist entry
    // already stored by `make_frame_plain_on_terminal` wins.
    if alist_int_parameter(parameters, "menu-bar-lines").is_none() {
        frame.set_parameter(
            FrameParam::MenuBarLines.symbol(),
            Value::fixnum(i64::from(menu)),
        );
    }
    if alist_int_parameter(parameters, "tab-bar-lines").is_none() {
        frame.set_parameter(
            FrameParam::TabBarLines.symbol(),
            Value::fixnum(i64::from(tab)),
        );
    }
    frame.sync_menu_bar_height_from_parameters();
    frame.sync_tab_bar_height_from_parameters();
    apply_terminal_viewport_to_tty_frame(frame, buffers, size, displays_chrome);
}

/// Apply the physical terminal viewport only to its top-level frame.
///
/// GNU's `change_frame_size` updates the terminal's top frame to the device
/// dimensions.  TTY child frames remain logical subregions with their own
/// explicitly requested geometry; expanding them to the whole device would
/// erase the `left`, `top`, `width`, and `height` contract.
fn apply_terminal_viewport_to_tty_frame(
    frame: &mut crate::window::Frame,
    buffers: &BufferManager,
    size: super::terminal::pure::TtyFrameSize,
    displays_chrome: bool,
) {
    frame.displays_chrome = displays_chrome;
    if frame_is_top_level_non_window(frame) {
        frame.resize_pixelwise_with_buffer_constraints(buffers, size.columns(), size.rows());
    }
}

fn terminal_frame_string_parameter(params: Value, name: &str) -> Result<Option<String>, Flow> {
    let Some(items) = neovm_value::value::list_to_vec(&params) else {
        return Ok(None);
    };
    for item in items {
        if !item.is_cons() || item.cons_car() != Value::from_sym_id(intern(name)) {
            continue;
        }
        let value = item.cons_cdr();
        let Some(string) = value.as_lisp_string() else {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("stringp"), value],
            ));
        };
        return Ok(Some(neovm_value::emacs_char::to_utf8_lossy(
            string.as_bytes(),
        )));
    }
    Ok(None)
}

/// `(delete-frame &optional FRAME FORCE)` -> nil.
#[doc(hidden)]
pub fn builtin_delete_frame(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("delete-frame", &args, 2)?;
    let resolved = {
        let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
        resolve_any_frame_id_in_state(frames, &mut buffers, args.first())?
    };
    let ResolvedFrame::Live(fid) = resolved else {
        return Ok(Value::NIL);
    };
    let force_non_nil = args.get(1).copied().unwrap_or(Value::NIL).is_truthy();
    delete_frame_owned(eval, fid, DeleteFrameMode::Public { force_non_nil })
}

#[doc(hidden)]
pub fn builtin_frame_window_state_change(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("frame-window-state-change", &args, 1)?;
    let fid = resolve_frame_id(
        eval,
        args.first(),
        crate::emacs_core::window_cmds::FrameDomain::Live,
    )?;
    Ok(Value::bool_val(
        eval.frame_manager()
            .get(fid)
            .is_some_and(|frame| frame.window_state_change),
    ))
}

#[doc(hidden)]
pub fn builtin_set_frame_window_state_change(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("set-frame-window-state-change", &args, 2)?;
    let fid = resolve_frame_id(
        eval,
        args.first(),
        crate::emacs_core::window_cmds::FrameDomain::Live,
    )?;
    let state = args.get(1).copied().unwrap_or(Value::NIL).is_truthy();
    let frame = eval.frame_manager_mut().get_mut(fid).ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![
                Value::symbol("frame-live-p"),
                args.first().copied().unwrap_or(Value::NIL),
            ],
        )
    })?;
    frame.window_state_change = state;
    Ok(Value::bool_val(state))
}

#[doc(hidden)]
pub fn builtin_frame_parameter(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_min_args("frame-parameter", &args, 2)?;
    expect_max_args("frame-parameter", &args, 2)?;
    // GNU `Fframe_parameter` (src/frame.c:4177-4184): decode_any_frame first,
    // then CHECK_SYMBOL (parameter), then return nil for dead frames.
    let resolved = resolve_any_frame_id(eval, Some(&args[0]))?;
    if !args[1].is_symbol(eval.symbol_mode()) {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("symbolp"), args[1]],
        ));
    }
    let ResolvedFrame::Live(fid) = resolved else {
        return Ok(Value::NIL);
    };
    // GNU reports the frame's X window ids from C state, not a frame parameter
    // (frame.c `Fframe_parameter` special-cases Qwindow_id / Qouter_window_id).
    // X clients read them to reparent and reference a frame's window, so source
    // them from the GUI host instead of the Lisp-visible parameter alist.
    if let Some(symbol_id) = args[1].as_symbol_id(eval.symbol_mode()) {
        let window_id_symbol = intern("window-id");
        let outer_window_id_symbol = intern("outer-window-id");
        if symbol_id == window_id_symbol || symbol_id == outer_window_id_symbol {
            // Only the canonical interned symbols are GNU's special frame
            // parameters; an uninterned `(make-symbol "window-id")` is an
            // ordinary parameter key and must not read the native XID.
            let ids = eval.native_x11_window_ids_where_hosted(fid)?;
            let value = match (symbol_id, ids) {
                (id, Some((window_id, _))) if id == window_id_symbol => {
                    Value::string(window_id.to_string())
                }
                (id, Some((_, outer_window_id))) if id == outer_window_id_symbol => {
                    let outer =
                        super::display::gui_frame_outer_window_id(eval, fid, outer_window_id);
                    Value::string(outer.to_string())
                }
                _ => Value::NIL,
            };
            return Ok(value);
        }
    }
    let Some(param_key) = FrameParamKey::from_symbol_value(args[1]) else {
        return Ok(Value::NIL);
    };
    let frame = eval
        .frame_manager()
        .get(fid)
        .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;

    Ok(frame_parameter_value(frame, param_key))
}

/// `(frame-parameters &optional FRAME)` -> alist.
#[doc(hidden)]
pub fn builtin_frame_parameters(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let symbol_mode = eval.symbol_mode();
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_max_args("frame-parameters", &args, 1)?;
    let fid = match resolve_any_frame_id_in_state(frames, &mut buffers, args.first())? {
        ResolvedFrame::Live(fid) => fid,
        // GNU `Fframe_parameters` (src/frame.c:4091-4095): dead frame -> nil.
        ResolvedFrame::Dead(_) => return Ok(Value::NIL),
    };
    let frame = frames
        .get(fid)
        .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
    let mut pairs: Vec<Value> = Vec::new();
    // Built-in parameters.
    pairs.push(Value::cons(FrameParam::Name.symbol(), frame.name_value()));
    pairs.push(Value::cons(
        FrameParam::IconName.symbol(),
        frame.icon_name_value(),
    ));
    pairs.push(Value::cons(FrameParam::Title.symbol(), frame.title_value()));
    if frame.effective_window_system().is_some() {
        pairs.push(Value::cons(
            Value::symbol("explicit-name"),
            frame.explicit_name_value(),
        ));
    }
    let width = if frame_uses_window_system_pixels(frame) {
        gui_frame_width_parameter(frame)
    } else if frame_is_top_level_non_window(frame) {
        Value::fixnum(frame.columns() as i64)
    } else {
        frame
            .fixed_parameter(crate::window::FrameQueryParam::Width)
            .unwrap_or(Value::fixnum(frame.columns() as i64))
    };
    let height = if frame_uses_window_system_pixels(frame) {
        gui_frame_height_parameter(frame)
    } else if frame_is_top_level_non_window(frame) {
        tty_frame_height_parameter(frame)
    } else {
        frame
            .fixed_parameter(crate::window::FrameQueryParam::Height)
            .unwrap_or(Value::fixnum(frame.lines() as i64))
    };
    pairs.push(Value::cons(Value::symbol("width"), width));
    pairs.push(Value::cons(Value::symbol("height"), height));
    pairs.push(Value::cons(
        FrameParam::Visibility.symbol(),
        frame.visibility.lisp_value(),
    ));
    if frame.effective_window_system().is_none() {
        pairs.push(Value::cons(FrameParam::Font.symbol(), Value::string("tty")));
    }
    // GNU `Fframe_parameters` (frame.c:4150) stores `modeline' =
    // FRAME_WANTS_MODELINE_P (f).  A normal (non-tooltip, non-minibuffer-only)
    // frame wants a mode line, so this is t.
    pairs.push(Value::cons(Value::symbol("modeline"), Value::T));
    // GNU stores `no-accept-focus' = FRAME_NO_ACCEPT_FOCUS (f) in the tty
    // branch (frame.c:4165).  It defaults to nil.
    if frame.effective_window_system().is_none() {
        pairs.push(Value::cons(
            Value::symbol("no-accept-focus"),
            Value::bool_val(frame.no_accept_focus),
        ));
    }
    // GNU frame.c:4152-4153 — buffer-list and buried-buffer-list are
    // stored as frame parameters.
    {
        let blist: Vec<Value> = frame
            .buffer_list
            .iter()
            .map(|id| Value::make_buffer(*id))
            .collect();
        pairs.push(Value::cons(
            Value::symbol("buffer-list"),
            Value::list(blist),
        ));
    }
    {
        let buried: Vec<Value> = frame
            .buried_buffer_list
            .iter()
            .map(|id| Value::make_buffer(*id))
            .collect();
        pairs.push(Value::cons(
            Value::symbol("buried-buffer-list"),
            Value::list(buried),
        ));
    }
    // User parameters.
    let mut saw_icon_type = false;
    for (k, v) in &frame.parameters {
        if frame.effective_window_system().is_none()
            && k.as_symbol_id(symbol_mode)
                .and_then(FrameParam::from_symbol_id)
                .is_some_and(|param| param == FrameParam::Font)
        {
            continue;
        }
        if k.as_symbol_name(symbol_mode)
            .is_some_and(|name| name == "width" || name == "height" || name == "visibility")
        {
            continue;
        }
        if k.as_symbol_id(symbol_mode)
            .and_then(FrameParam::from_symbol_id)
            == Some(FrameParam::IconType)
        {
            saw_icon_type = true;
        }
        let value = k
            .as_symbol_id(symbol_mode)
            .and_then(FrameParam::from_symbol_id)
            .filter(|param| *param == FrameParam::Font)
            .map_or(*v, |_| super::font::public_frame_font_parameter_value(*v));
        pairs.push(Value::cons(*k, value));
    }
    // A GUI frame that has not stored `icon-type` still reports the platform
    // default, the same value `frame-parameter` reads.
    if !saw_icon_type && frame.effective_window_system().is_some() {
        pairs.push(Value::cons(
            FrameParam::IconType.symbol(),
            icon_type::effective_icon_type(frame),
        ));
    }
    Ok(Value::list(pairs))
}

/// Store `icon-type`, then ask the host. GNU `gui_set_frame_parameters_1`
/// (`src/frame.c`) does not roll the store back when the setter signals.
fn apply_icon_type(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    fid: FrameId,
    new_value: Value,
) -> Result<(), Flow> {
    let old_value = {
        let Some(frame) = eval.frame_manager().get(fid) else {
            return Ok(());
        };
        icon_type::effective_icon_type(frame)
    };
    apply_icon_type_with_old(eval, fid, old_value, new_value)
}

/// Apply an initial `icon-type` supplied to `make-frame` / `x-create-frame`
/// (from explicit parameters or `default-frame-alist`, F3), mirroring GNU
/// `gui_default_parameter` (`src/xfns.c`) running `x_set_icon_type` against
/// the backend default once the frame exists.
pub(crate) fn apply_initial_icon_type(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    fid: FrameId,
) -> Result<(), Flow> {
    let initial_value = {
        let Some(frame) = eval.frame_manager().get(fid) else {
            return Ok(());
        };
        let Some(stored) = frame.known_parameter(FrameParam::IconType) else {
            return Ok(());
        };
        stored
    };
    apply_icon_type_with_old(
        eval,
        fid,
        icon_type::gui_default_icon_value(),
        initial_value,
    )
}

fn apply_icon_type_with_old(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    fid: FrameId,
    old_value: Value,
    new_value: Value,
) -> Result<(), Flow> {
    use neovm_eval::emacs_core::eval::frame_host::set_icon_request;

    let Some(frame) = eval.frame_manager().get(fid) else {
        return Ok(());
    };
    let is_top_level_gui =
        frame.effective_window_system().is_some() && frame.parent_frame.as_frame_id().is_none();
    let decision = icon_type::decide(icon_type::backend_for_frame(frame), old_value, new_value);
    if let Some(frame) = eval.frame_manager_mut().get_mut(fid) {
        frame.set_known_parameter(FrameParam::IconType, decision.stored);
    }
    let icon = match decision.apply {
        icon_type::IconApply::Done(_) if !is_top_level_gui => return Ok(()),
        icon_type::IconApply::Done(None) => return Ok(()),
        icon_type::IconApply::Done(Some(icon)) => icon,
        icon_type::IconApply::NoIconWindow => {
            return Err(signal(
                "error",
                vec![Value::string("No icon window available")],
            ));
        }
        icon_type::IconApply::NotAString => {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("stringp"), new_value],
            ));
        }
    };
    eval.frame_host(set_icon_request(fid, icon))?;
    Ok(())
}

#[doc(hidden)]
pub fn builtin_frame_bottom_divider_width(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("frame-bottom-divider-width", &args, 1)?;
    let resolved = {
        let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
        resolve_any_frame_id_in_state(frames, &mut buffers, args.first())?
    };
    match resolved {
        ResolvedFrame::Live(fid) => {
            let frame = eval
                .frame_manager_mut()
                .get(fid)
                .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
            Ok(Value::fixnum(
                frame.effective_divider_width(FrameDivider::Bottom),
            ))
        }
        ResolvedFrame::Dead(tombstone) => {
            Ok(Value::fixnum(tombstone.geometry().bottom_divider_width))
        }
    }
}

#[doc(hidden)]
pub fn builtin_frame_child_frame_border_width(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("frame-child-frame-border-width", &args, 1)?;
    let resolved = {
        let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
        resolve_any_frame_id_in_state(frames, &mut buffers, args.first())?
    };
    match resolved {
        ResolvedFrame::Live(fid) => {
            let frame = eval
                .frame_manager_mut()
                .get(fid)
                .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
            Ok(Value::fixnum(frame.frame_child_frame_border_width()))
        }
        ResolvedFrame::Dead(tombstone) => {
            Ok(Value::fixnum(tombstone.geometry().child_frame_border_width))
        }
    }
}

#[doc(hidden)]
pub fn builtin_frame_internal_border_width(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("frame-internal-border-width", &args, 1)?;
    let resolved = {
        let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
        resolve_any_frame_id_in_state(frames, &mut buffers, args.first())?
    };
    match resolved {
        ResolvedFrame::Live(fid) => {
            let frame = eval
                .frame_manager_mut()
                .get(fid)
                .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
            Ok(Value::fixnum(frame.internal_border_width()))
        }
        ResolvedFrame::Dead(tombstone) => {
            Ok(Value::fixnum(tombstone.geometry().internal_border_width))
        }
    }
}

#[doc(hidden)]
pub fn builtin_frame_right_divider_width(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("frame-right-divider-width", &args, 1)?;
    let resolved = {
        let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
        resolve_any_frame_id_in_state(frames, &mut buffers, args.first())?
    };
    match resolved {
        ResolvedFrame::Live(fid) => {
            let frame = eval
                .frame_manager_mut()
                .get(fid)
                .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
            Ok(Value::fixnum(
                frame.effective_divider_width(FrameDivider::Right),
            ))
        }
        ResolvedFrame::Dead(tombstone) => {
            Ok(Value::fixnum(tombstone.geometry().right_divider_width))
        }
    }
}

#[doc(hidden)]
pub fn builtin_frame_scale_factor(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("frame-scale-factor", &args, 1)?;
    // GNU opens with `decode_live_frame' (`src/frame.c'), unguarded -- so this
    // is `frame-live-p', not `framep'.  It is the one subr in this file that
    // diverged in that direction; its neighbours really are `decode_any_frame'.
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    let fid = resolve_frame_id_in_state(
        frames,
        &mut buffers,
        args.first(),
        crate::emacs_core::window_cmds::FrameDomain::Live,
    )?;
    let frame = eval
        .frame_manager_mut()
        .get(fid)
        .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
    let scale = if frame.device_scale_factor.is_finite() && frame.device_scale_factor > 0.0 {
        frame.device_scale_factor
    } else {
        1.0
    };
    Ok(Value::make_float(scale))
}

/// Name of a `(fontset-name . font-object)` cons, the form `set-fontset-font`
/// passes to `gui_set_font`. This port has no fontset table, so the caller
/// reports the name as an unknown fontset instead of opening it.
fn fontset_font_object_cons_name(value: &Value) -> Option<String> {
    if !value.is_cons() {
        return None;
    }
    let name = value.cons_car();
    let object = value.cons_cdr();
    if name.is_string() && super::font::is_font_object(&object) {
        super::font::font_value_text(&name)
    } else {
        None
    }
}

/// `(modify-frame-parameters FRAME ALIST)` -> nil.
#[doc(hidden)]
/// GNU `set_frame_cursor_types` ends with `f->cursor_type_changed = true`
/// "to make sure the cursor gets redrawn" (src/xdisp.c:34597-34621). That
/// flag defeats redisplay's shortcuts: the cursor-motion and window-reuse
/// paths are skipped and every window of the frame is redisplayed
/// (xdisp.c:17604, 19879, 21258, 21796). Neomacs's equivalent is a body
/// redisplay of each live window on the frame. Without it the next redisplay
/// found nothing changed and kept the old shape (#882).
fn mark_frame_cursor_type_changed(eval: &mut neovm_eval::emacs_core::eval::Context, fid: FrameId) {
    let windows = eval
        .frame_manager()
        .get(fid)
        .map(|frame| {
            frame
                .window_list()
                .into_iter()
                .chain(frame.minibuffer_window)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    eval.gnu_mark_frame_redisplay(fid);
    for window in windows {
        eval.force_body_redisplay(crate::window::ForcedBodyRedisplay::Window(window));
        eval.gnu_mark_window_redisplay(window);
    }
    eval.invalidate_redisplay();
}

/// Redisplay invalidation required by GNU's frame-parameter handlers
/// (`src/xfns.c:x_frame_parm_handlers`, `src/frame.c:gui_set_*`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FrameParamRedisplayEffect {
    /// GNU's handler does not mark frame redisplay or garbaged (or already
    /// dispatches its own direct host/mode-line side effect).
    None,
    /// GNU's handler marks `fset_redisplay (f)` (or equivalent face/cursor
    /// invalidation without garbaging the frame).
    Redisplay,
    /// GNU's handler calls `SET_FRAME_GARBAGED (f)` or `redraw_frame (f)`
    /// (directly or via `adjust_frame_size`).
    Garbaged,
}

impl FrameParamRedisplayEffect {
    const fn merge(self, other: Self) -> Self {
        match (self, other) {
            (Self::Garbaged, _) | (_, Self::Garbaged) => Self::Garbaged,
            (Self::Redisplay, _) | (_, Self::Redisplay) => Self::Redisplay,
            (Self::None, Self::None) => Self::None,
        }
    }
}

/// Exhaustive mapping from each known frame parameter to the redisplay
/// invalidation GNU Emacs 31.1's `x_frame_parm_handlers` / `gui_set_*`
/// handlers perform (`src/xfns.c`, `src/frame.c`, `src/xterm.c`, `src/nsterm.m`).
fn frame_param_redisplay_effect(
    param: FrameParam,
    changed: bool,
    new_value: Value,
) -> FrameParamRedisplayEffect {
    match param {
        // Unconditional `redraw_frame (f)` / `SET_FRAME_GARBAGED (f)` in GNU:
        // xfns.c:1216,1250,1580,1602,1960,2053,2126; frame.c:5576,6122.
        FrameParam::BackgroundColor
        | FrameParam::ForegroundColor
        | FrameParam::BorderColor
        | FrameParam::ToolBarLines
        | FrameParam::ScrollBarForeground
        | FrameParam::ScrollBarBackground
        | FrameParam::LineSpacing
        | FrameParam::AlphaBackground => FrameParamRedisplayEffect::Garbaged,

        // Change-gated `SET_FRAME_GARBAGED (f)` (directly or via
        // `adjust_frame_size`, frame.c:1117):
        // xfns.c:838,874,1793,1857,1990,2013;
        // frame.c:5722,5817,5841,5870,5884,5948,5968.
        FrameParam::Font
        | FrameParam::ChildFrameBorderWidth
        | FrameParam::InternalBorderWidth
        | FrameParam::RightDividerWidth
        | FrameParam::BottomDividerWidth
        | FrameParam::VerticalScrollBars
        | FrameParam::HorizontalScrollBars
        | FrameParam::TabBarLines
        | FrameParam::LeftFringe
        | FrameParam::RightFringe
        | FrameParam::ToolBarPosition
        | FrameParam::InhibitDoubleBuffering => {
            if changed {
                FrameParamRedisplayEffect::Garbaged
            } else {
                FrameParamRedisplayEffect::None
            }
        }

        // GNU `gui_set_scroll_bar_width` / `gui_set_scroll_bar_height`
        // (frame.c:5974-6041): early-return only on matching fixnum; a nil
        // reset to toolkit default always sets `SET_FRAME_GARBAGED (f)`.
        FrameParam::ScrollBarWidth | FrameParam::ScrollBarHeight => {
            if changed || new_value.is_nil() {
                FrameParamRedisplayEffect::Garbaged
            } else {
                FrameParamRedisplayEffect::None
            }
        }

        // Unconditional `fset_redisplay (f)` / cursor-type invalidation in GNU:
        // xfns.c:1478,1545,1610,1704; xfaces.c:3945; frame.c:5602.
        FrameParam::CursorColor
        | FrameParam::CursorType
        | FrameParam::MenuBarLines
        | FrameParam::MouseColor
        | FrameParam::ScreenGamma => FrameParamRedisplayEffect::Redisplay,

        // Change-gated `face_change = true; windows_or_buffers_changed = 18`
        // (frame.c:5769-5795).
        FrameParam::FontBackend => {
            if changed {
                FrameParamRedisplayEffect::Redisplay
            } else {
                FrameParamRedisplayEffect::None
            }
        }

        // Non-paint / WM-hint / separately dispatched parameters in GNU:
        // frame.c:5494,5847,5889,5903,5909,5915,6126,6140;
        // xfns.c:727,895,954,1019,1051,1084,1614,1646,2309,2374,2437,2494;
        // xterm.c:27859,27871,27893,27928; nsterm.m:2131,2149.
        FrameParam::AutoRaise
        | FrameParam::AutoLower
        | FrameParam::BorderWidth
        | FrameParam::IconName
        | FrameParam::IconType
        | FrameParam::Name
        | FrameParam::Title
        | FrameParam::Unsplittable
        | FrameParam::Visibility
        | FrameParam::WaitForWm
        | FrameParam::Fullscreen
        | FrameParam::Alpha
        | FrameParam::Sticky
        | FrameParam::Undecorated
        | FrameParam::ParentFrame
        | FrameParam::SkipTaskbar
        | FrameParam::NoFocusOnMap
        | FrameParam::NoAcceptFocus
        | FrameParam::ZGroup
        | FrameParam::OverrideRedirect
        | FrameParam::NoSpecialGlyphs
        | FrameParam::BordersRespectAlphaBackground
        | FrameParam::UseFrameSynchronization
        | FrameParam::Shaded
        | FrameParam::NsAppearance
        | FrameParam::NsTransparentTitlebar => FrameParamRedisplayEffect::None,
    }
}

fn apply_frame_param_redisplay_effect(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    fid: FrameId,
    effect: FrameParamRedisplayEffect,
) {
    match effect {
        FrameParamRedisplayEffect::None => {}
        FrameParamRedisplayEffect::Redisplay => {
            eval.gnu_mark_frame_redisplay(fid);
            eval.invalidate_redisplay();
        }
        FrameParamRedisplayEffect::Garbaged => {
            eval.set_frame_garbaged(fid);
        }
    }
}

#[doc(hidden)]
pub fn builtin_modify_frame_parameters(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_min_args("modify-frame-parameters", &args, 2)?;
    expect_max_args("modify-frame-parameters", &args, 2)?;
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    let fid = resolve_frame_id_in_state(
        frames,
        &mut buffers,
        Some(&args[0]),
        crate::emacs_core::window_cmds::FrameDomain::Live,
    )?;
    let alist = args[1];
    // Root `alist` on specpdl for the entire call so internal Rust callers
    // (such as `publish_face_attribute_to_frame_parameter`) and Green worker
    // host hops keep `items`, every `pair_cdr`, `requested_width`, and
    // `requested_height` live across face callbacks, hooks, and GC.
    let root_scope = eval.save_specpdl_roots();
    eval.push_specpdl_root(alist);
    let result = modify_frame_parameters_rooted(eval, fid, alist);
    eval.restore_specpdl_roots(root_scope);
    result
}

/// Valid `tool-bar-position` values accepted for a GUI frame on this target.
///
/// Compiled unconditionally (using `cfg!(target_os = "macos")` instead of
/// `#[cfg(target_os = "macos")]`) so macOS-specific validation is always
/// type-checked and unit-testable on every platform.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ToolBarPositionPolicy {
    /// GNU macOS NS (`src/nsfns.m:774-779`, `ns_set_tool_bar_position`): only
    /// `top` is allowed; any other value signals an error before mutating the
    /// frame parameter or geometry.
    TopOnly,
    /// Current non-macOS Neomacs pass-through (GNU GTK/PGTK validates
    /// `left`/`right`/`top`/`bottom` and non-GTK X11/W32 validates
    /// `top`/`bottom`; this target policy preserves existing non-macOS
    /// behavior without changing it here).
    Unrestricted,
}

impl ToolBarPositionPolicy {
    const fn for_current_target() -> Self {
        if cfg!(target_os = "macos") {
            Self::TopOnly
        } else {
            Self::Unrestricted
        }
    }

    fn validate(
        self,
        eval: &neovm_eval::emacs_core::eval::Context,
        value: Value,
    ) -> Result<(), Flow> {
        match self {
            Self::TopOnly => {
                // GNU `src/nsfns.m:777` checks pointer identity `EQ (arg, Qtop)`,
                // so an uninterned `(make-symbol "top")` must be rejected too.
                if value.as_symbol_id(eval.symbol_mode()) != Some(intern("top")) {
                    return Err(eval.signal_c_error("Tool bar position must be `top'"));
                }
                Ok(())
            }
            Self::Unrestricted => Ok(()),
        }
    }
}

/// Validated GUI `child-frame-border-width` parameter value matching GNU
/// `x_set_child_frame_border_width` (`src/xfns.c:1972-1977`) and
/// `ns_set_child_frame_border_width` (`src/nsfns.m:786-791`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ChildFrameBorderWidthSpec {
    InheritInternalBorder,
    Pixels(i32),
}

impl ChildFrameBorderWidthSpec {
    fn parse(value: Value) -> Result<Self, Flow> {
        if value.is_nil() {
            return Ok(Self::InheritInternalBorder);
        }
        if let Some(px) = value
            .as_int()
            .and_then(|n| i32::try_from(n).ok())
            .filter(|&n| n >= 0)
        {
            return Ok(Self::Pixels(px));
        }
        Err(signal_error_with_arg(
            "Invalid child frame border width",
            value,
        ))
    }
}

fn modify_frame_parameters_rooted(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    fid: FrameId,
    alist: Value,
) -> EvalResult {
    let symbol_mode = eval.symbol_mode();
    let old_root_bounds = eval
        .frame_manager_mut()
        .get(fid)
        .map(|frame| *frame.root_window().bounds());
    let items = neovm_value::value::list_to_vec(&alist).unwrap_or_default();

    if eval.frame_manager().get(fid).is_none() {
        return Err(signal("error", vec![Value::string("Frame not found")]));
    }

    let mut requested_width = None;
    let mut requested_height = None;
    let mut requested_left = None;
    let mut requested_top = None;
    let mut matrix_geometry_changed = false;
    let mut chrome_resize = None;
    let mut fullscreen_changed = false;
    let mut sync_other_non_window_bars = false;
    let mut pending_redisplay_effect = FrameParamRedisplayEffect::None;

    for item in items.into_iter().rev() {
        if item.is_cons() {
            let pair_car = item.cons_car();
            let pair_cdr = item.cons_cdr();
            if let Some(key) = pair_car.as_symbol_id(symbol_mode) {
                let key_name = resolve_sym(key);
                // GNU `src/nsfns.m:774-779` (`ns_set_tool_bar_position`): on
                // macOS NS GUI frames, `tool-bar-position` must be `top`; any
                // other value signals an error before mutating the parameter
                // or frame geometry, respecting `text-quoting-style`.
                if key_name == "tool-bar-position"
                    && eval
                        .frame_manager()
                        .get(fid)
                        .is_some_and(|frame| frame.effective_window_system().is_some())
                {
                    ToolBarPositionPolicy::for_current_target().validate(eval, pair_cdr)?;
                }
                if key_name == "child-frame-border-width"
                    && eval
                        .frame_manager()
                        .get(fid)
                        .is_some_and(|frame| frame.effective_window_system().is_some())
                {
                    let _ = ChildFrameBorderWidthSpec::parse(pair_cdr)?;
                }
                let chrome_change = chrome_resize::ChromeChange::capture(
                    eval,
                    fid,
                    key_name,
                    pair_cdr,
                    chrome_resize.as_ref(),
                )?;
                if matches!(key_name, "tool-bar-lines" | "compact-bar-lines") {
                    sync_other_non_window_bars = true;
                }
                let is_deferred_tty_bar_param =
                    matches!(key_name, "menu-bar-lines" | "tab-bar-lines")
                        && eval.frame_manager().get(fid).is_some_and(|frame| {
                            !frame_uses_window_system_pixels(frame) && frame.displays_chrome
                        });
                if !is_deferred_tty_bar_param
                    && matches!(
                        key_name,
                        "internal-border-width"
                            | "child-frame-border-width"
                            | "right-divider-width"
                            | "bottom-divider-width"
                            | "left-fringe"
                            | "right-fringe"
                            | "vertical-scroll-bars"
                            | "horizontal-scroll-bars"
                            | "scroll-bar-width"
                            | "scroll-bar-height"
                            | "menu-bar-lines"
                            | "tool-bar-lines"
                            | "tab-bar-lines"
                    )
                    && eval
                        .frame_manager()
                        .get(fid)
                        .and_then(|frame| frame.parameter(key_name))
                        != Some(pair_cdr)
                {
                    matrix_geometry_changed = true;
                }
                match key_name {
                    "width" => {
                        if parse_frame_size_param(pair_cdr).is_some()
                            || pair_cdr.as_float().is_some()
                        {
                            requested_width = Some(pair_cdr);
                        }
                        if let Some(size) = parse_frame_size_param(pair_cdr) {
                            let cols = eval
                                .frame_manager()
                                .get(fid)
                                .map(|frame| frame_size_param_to_cells(size, frame.char_width))
                                .unwrap_or(1)
                                .max(1);
                            if let Some(frame) = eval.frame_manager_mut().get_mut(fid) {
                                frame.set_parameter(Value::symbol("width"), Value::fixnum(cols));
                            }
                        }
                    }
                    "height" => {
                        if parse_frame_size_param(pair_cdr).is_some()
                            || pair_cdr.as_float().is_some()
                        {
                            requested_height = Some(pair_cdr);
                        }
                        if let Some(size) = parse_frame_size_param(pair_cdr) {
                            let lines = eval
                                .frame_manager()
                                .get(fid)
                                .map(|frame| frame_size_param_to_cells(size, frame.char_height))
                                .unwrap_or(1)
                                .max(1);
                            if let Some(frame) = eval.frame_manager_mut().get_mut(fid) {
                                frame.set_parameter(Value::symbol("height"), Value::fixnum(lines));
                            }
                        }
                    }
                    "left" => {
                        requested_left = FramePositionSpec::from_lisp(pair_cdr);
                    }
                    "top" => {
                        requested_top = FramePositionSpec::from_lisp(pair_cdr);
                    }
                    "minibuffer" => {
                        super::window_cmds::store_minibuffer_parameter(eval, fid, pair_cdr)?;
                    }
                    "buffer-list" => {
                        let ids = live_frame_buffer_parameter_ids(&eval.edit.buffers, pair_cdr);
                        if let Some(frame) = eval.frame_manager_mut().get_mut(fid) {
                            // GNU `store_frame_param` keeps these in
                            // `struct frame`, not in the generic parameter
                            // alist, and silently drops non-live entries.
                            frame.buffer_list = ids;
                            frame.remove_parameter(Value::symbol("buffer-list"));
                        }
                    }
                    "buried-buffer-list" => {
                        let ids = live_frame_buffer_parameter_ids(&eval.edit.buffers, pair_cdr);
                        if let Some(frame) = eval.frame_manager_mut().get_mut(fid) {
                            frame.buried_buffer_list = ids;
                            frame.remove_parameter(Value::symbol("buried-buffer-list"));
                        }
                    }
                    _ => {
                        let param_key = FrameParamKey::from_symbol_id(key);
                        let neomacs_param =
                            neovm_value::display_vocab::NeomacsFrameParam::from_symbol_id(key);
                        // Compute the redisplay effect BEFORE mutating the frame
                        // or running callbacks/hops: `frame.set_known_parameter`
                        // drops the frame's reference to `old_value`, and
                        // callbacks such as `frame-set-background-mode` can run
                        // GC and reclaim it.
                        let param_redisplay_effect = if let FrameParamKey::Known(param) = param_key
                        {
                            let old_value = eval
                                .frame_manager()
                                .get(fid)
                                .and_then(|frame| frame.known_parameter(param));
                            frame_param_redisplay_effect(
                                param,
                                old_value != Some(pair_cdr),
                                pair_cdr,
                            )
                        } else if let Some(neomacs_param) = neomacs_param {
                            let old_value = eval
                                .frame_manager()
                                .get(fid)
                                .and_then(|frame| frame.neomacs_parameter(neomacs_param));
                            if old_value != Some(pair_cdr) {
                                FrameParamRedisplayEffect::Garbaged
                            } else {
                                FrameParamRedisplayEffect::None
                            }
                        } else {
                            FrameParamRedisplayEffect::None
                        };
                        match param_key {
                            FrameParamKey::Known(
                                param @ (FrameParam::Alpha | FrameParam::AlphaBackground),
                            ) => {
                                let gui = eval
                                    .frame_manager()
                                    .get(fid)
                                    .is_some_and(|frame| frame.effective_window_system().is_some());
                                if let Some(frame) = eval.frame_manager_mut().get_mut(fid) {
                                    frame.set_known_parameter(param, pair_cdr);
                                }
                                if gui {
                                    if param == FrameParam::Alpha {
                                        crate::window::frame_alpha::pair(pair_cdr)?;
                                        sync_gui_frame_alpha(eval, fid)?;
                                    } else {
                                        crate::window::frame_alpha::component(pair_cdr, 1.0)?;
                                    }
                                }
                            }
                            FrameParamKey::Known(FrameParam::FontBackend) => {
                                super::font::set_frame_font_backend(eval, fid, pair_cdr)?;
                            }
                            FrameParamKey::Known(param @ FrameParam::Font) => {
                                let gui = eval
                                    .frame_manager()
                                    .get(fid)
                                    .is_some_and(|frame| frame.effective_window_system().is_some());
                                if !gui {
                                    // A non-graphical frame has no font to open.
                                    // GNU's tty handler only stores the value.
                                    if let Some(frame) = eval.frame_manager_mut().get_mut(fid) {
                                        frame.set_known_parameter(param, pair_cdr);
                                    }
                                } else {
                                    // GNU `gui_set_font' puts the old value back
                                    // before opening, so a failed open leaves the
                                    // previous font in place.
                                    // `frame-notice-user-settings' uses this path
                                    // to apply a `font' installed in
                                    // `default-frame-alist' after the initial
                                    // frame already exists (#639).
                                    let old_value = eval
                                        .frame_manager()
                                        .get(fid)
                                        .and_then(|frame| frame.known_parameter(param))
                                        .unwrap_or(Value::NIL);
                                    if let Some(frame) = eval.frame_manager_mut().get_mut(fid) {
                                        frame.set_known_parameter(param, old_value);
                                    }
                                    // GNU `gui_set_font' (`src/frame.c:5607-5660`)
                                    // opens only a string, a font object, or a
                                    // (fontset-name . font-object) cons. A string
                                    // that names a fontset opens its ASCII font and
                                    // keeps that fontset; the default fontset
                                    // cannot serve as a frame font. The cons arm is
                                    // `set-fontset-font`'s own font change.
                                    let (request, keep_fontset) = if pair_cdr.is_string() {
                                        let name = super::font::font_value_text(&pair_cdr)
                                            .unwrap_or_default();
                                        match super::fontset::query_fontset_ascii(&name) {
                                            Some(fontset)
                                                if fontset.name
                                                    == super::fontset::DEFAULT_FONTSET_NAME =>
                                            {
                                                return Err(signal(
                                                    "error",
                                                    vec![Value::string(
                                                        "The default fontset can't be used for a frame font",
                                                    )],
                                                ));
                                            }
                                            Some(fontset) => match fontset.ascii {
                                                Some(ascii) => {
                                                    (Value::string(ascii), Some(fontset.name))
                                                }
                                                None => {
                                                    return Err(signal(
                                                        "error",
                                                        vec![Value::string(format!(
                                                            "Font `{name}' is not defined"
                                                        ))],
                                                    ));
                                                }
                                            },
                                            None => (pair_cdr, None),
                                        }
                                    } else if super::font::is_font_object(&pair_cdr) {
                                        (pair_cdr, None)
                                    } else if let Some(name) =
                                        fontset_font_object_cons_name(&pair_cdr)
                                    {
                                        match super::fontset::query_fontset_ascii(&name) {
                                            Some(fontset) => {
                                                (pair_cdr.cons_cdr(), Some(fontset.name))
                                            }
                                            None => {
                                                return Err(signal(
                                                    "error",
                                                    vec![Value::string(format!(
                                                        "Unknown fontset: {name}"
                                                    ))],
                                                ));
                                            }
                                        }
                                    } else {
                                        return Err(signal_error_with_arg(
                                            "Invalid font",
                                            pair_cdr,
                                        ));
                                    };
                                    let resolution = super::font::resolve_live_frame_font_request(
                                        eval, fid, &request,
                                    )?;
                                    eval.push_specpdl_root(resolution.font_value);
                                    if pair_cdr.is_string()
                                        && !super::font::is_font_object(&resolution.font_value)
                                    {
                                        let name = super::font::font_value_text(&pair_cdr)
                                            .unwrap_or_default();
                                        return Err(signal(
                                            "error",
                                            vec![Value::string(format!(
                                                "Font `{name}' is not defined"
                                            ))],
                                        ));
                                    }
                                    match keep_fontset.as_deref() {
                                        Some(fontset) => {
                                            super::font::sync_live_frame_font_state_keeping_fontset(
                                                eval,
                                                fid,
                                                &resolution,
                                                fontset,
                                            )?
                                        }
                                        None => super::font::sync_live_frame_font_state(
                                            eval,
                                            fid,
                                            &resolution,
                                        )?,
                                    }
                                    // GNU `gui_set_font' ends in
                                    // `recompute_basic_faces`. Without this the
                                    // frame-local default face keeps the previous
                                    // font.
                                    super::font::seed_live_frame_default_face_from_font(
                                        eval,
                                        fid,
                                        resolution.font_value,
                                    );
                                    if let Some(frame) = eval.frame_manager_mut().get_mut(fid) {
                                        super::font::FrameFontOrigin::FrameParameter(pair_cdr)
                                            .record(frame);
                                    }
                                    adjust_frame_glyph_matrices(eval, fid);
                                }
                            }
                            FrameParamKey::Known(FrameParam::Name) => {
                                if let Some(name) = frame_name_parameter_value(&pair_cdr) {
                                    let is_tty =
                                        eval.frame_manager().get(fid).is_some_and(|frame| {
                                            frame.effective_window_system().is_none()
                                        });
                                    if is_tty {
                                        let _ = eval
                                            .frame_manager_mut()
                                            .set_tty_frame_name_parameter(fid, name);
                                    } else {
                                        // GNU `x_set_name` (src/xfns.c:2309-2350):
                                        // - switching from explicit to implicit (`name = nil`)
                                        //   marks `update_mode_lines` so `frame-title-format`
                                        //   re-evaluates on redisplay;
                                        // - setting an explicit name updates the native title
                                        //   immediately (with `title` still taking precedence).
                                        let mut mark_mode_lines = false;
                                        let mut host_title = None;
                                        if let Some(frame) = eval.frame_manager_mut().get_mut(fid) {
                                            let is_top_level_gui =
                                                frame.effective_window_system().is_some()
                                                    && frame.parent_frame.as_frame_id().is_none();
                                            let was_explicit = frame.explicit_name;
                                            if name.is_nil() {
                                                let current = frame.name_value();
                                                frame.set_generated_name_value(current);
                                                if was_explicit && is_top_level_gui {
                                                    mark_mode_lines = true;
                                                }
                                            } else {
                                                frame.set_name_value(name);
                                                if is_top_level_gui {
                                                    host_title =
                                                        Some(frame.host_title_lisp_string());
                                                }
                                            }
                                        }
                                        if mark_mode_lines {
                                            eval.request_mode_line_update(
                                                neovm_eval::emacs_core::eval::ModeLineUpdateTarget::AllBuffers,
                                            );
                                        }
                                        if let Some(title) = host_title {
                                            eval.frame_host(
                                                neovm_eval::emacs_core::eval::frame_host::set_title_request(
                                                    fid, title,
                                                ),
                                            )?;
                                        }
                                    }
                                }
                            }
                            FrameParamKey::Known(FrameParam::Title) => {
                                if let Some(title) = frame_title_parameter_value(&pair_cdr) {
                                    // GNU `x_set_title` (src/xfns.c:2374-2390):
                                    // push the new title (or fallback name when nil) to the
                                    // native window immediately; when clearing `title` to
                                    // nil with `!explicit_name`, also mark `update_mode_lines`
                                    // so `frame-title-format` re-evaluates on redisplay.
                                    let mut mark_mode_lines = false;
                                    let mut host_title = None;
                                    if let Some(frame) = eval.frame_manager_mut().get_mut(fid)
                                        && frame.title != title
                                    {
                                        let is_top_level_gui =
                                            frame.effective_window_system().is_some()
                                                && frame.parent_frame.as_frame_id().is_none();
                                        frame.title = title;
                                        if is_top_level_gui {
                                            if title.is_nil() && !frame.explicit_name {
                                                mark_mode_lines = true;
                                            }
                                            host_title = Some(frame.host_title_lisp_string());
                                        }
                                    }
                                    if mark_mode_lines {
                                        eval.request_mode_line_update(
                                            neovm_eval::emacs_core::eval::ModeLineUpdateTarget::AllBuffers,
                                        );
                                    }
                                    if let Some(title) = host_title {
                                        eval.frame_host(
                                            neovm_eval::emacs_core::eval::frame_host::set_title_request(
                                                fid, title,
                                            ),
                                        )?;
                                    }
                                }
                            }
                            FrameParamKey::Known(FrameParam::IconName) => {
                                if let Some(icon_name) = frame_icon_name_parameter_value(&pair_cdr)
                                    && let Some(frame) = eval.frame_manager_mut().get_mut(fid)
                                {
                                    frame.icon_name = icon_name;
                                }
                            }
                            FrameParamKey::Known(FrameParam::ParentFrame) => {
                                let parent = if pair_cdr
                                    .as_frame_id()
                                    .map(|id| eval.frame_manager().get(FrameId(id)).is_some())
                                    .unwrap_or(false)
                                {
                                    pair_cdr
                                } else {
                                    Value::NIL
                                };
                                let parent_id = parent.as_frame_id().map(FrameId);
                                let z_order = parent_id
                                    .map(|id| 1 + eval.frame_manager().max_child_z_order(id));
                                if let Some(frame) = eval.frame_manager_mut().get_mut(fid) {
                                    frame.parent_frame = parent;
                                    if let Some(z_order) = z_order {
                                        frame.z_order = z_order;
                                    }
                                    frame.set_known_parameter(FrameParam::ParentFrame, parent);
                                }
                            }
                            FrameParamKey::Known(FrameParam::Visibility) => {
                                if eval.frame_manager().get(fid).is_some_and(|frame| {
                                    frame.effective_window_system().is_some()
                                        || frame.parent_frame.as_frame_id().is_some()
                                }) {
                                    // Route through set_frame_visibility so the
                                    // display runtime is notified — mirrors
                                    // GNU's gui_set_visibility → Fmake_frame_invisible.
                                    match FrameVisibility::from_lisp_value(pair_cdr) {
                                        FrameVisibility::Visible => set_frame_visibility(
                                            eval,
                                            fid,
                                            FrameVisibility::Visible,
                                        )?,
                                        FrameVisibility::Iconified => {
                                            iconify_frame_in_state(eval, fid)?
                                        }
                                        FrameVisibility::Invisible => {
                                            set_frame_visibility(
                                                eval,
                                                fid,
                                                FrameVisibility::Invisible,
                                            )?;
                                            eval.gnu_mark_windows_all();
                                        }
                                    }
                                } else if let Some(frame) = eval.frame_manager_mut().get_mut(fid) {
                                    frame.set_known_parameter(FrameParam::Visibility, pair_cdr);
                                }
                            }
                            FrameParamKey::Known(FrameParam::Undecorated) => {
                                // Store first, apply second: GNU records a frame
                                // parameter whether or not the backend honours it
                                // (`frame_parms[]`, src/frame.c), so `frame-parameter'
                                // reads back what Lisp set even where nothing can act
                                // on it. Storing WITHOUT applying was the whole bug --
                                // `undecorated' round-tripped through Lisp while the
                                // window manager never heard about it (neomacs#197).
                                let undecorated = pair_cdr.is_truthy();
                                if let Some(frame) = eval.frame_manager_mut().get_mut(fid) {
                                    frame.undecorated = undecorated;
                                    frame.set_known_parameter(FrameParam::Undecorated, pair_cdr);
                                }
                                let is_top_level_gui =
                                    eval.frame_manager().get(fid).is_some_and(|frame| {
                                        frame.effective_window_system().is_some()
                                            && frame.parent_frame.as_frame_id().is_none()
                                    });
                                if is_top_level_gui {
                                    eval.frame_host(neovm_eval::emacs_core::eval::frame_host::FrameHostRequest::Undecorated {
                                    frame: fid.0,
                                    undecorated,
                                })?;
                                }
                            }
                            FrameParamKey::Known(FrameParam::NsAppearance) => {
                                if let Some(frame) = eval.frame_manager_mut().get_mut(fid) {
                                    frame.set_known_parameter(FrameParam::NsAppearance, pair_cdr);
                                }
                                let is_top_level_gui =
                                    eval.frame_manager().get(fid).is_some_and(|frame| {
                                        frame.effective_window_system().is_some()
                                            && frame.parent_frame.as_frame_id().is_none()
                                    });
                                if is_top_level_gui {
                                    eval.frame_host(
                                        neovm_eval::emacs_core::eval::frame_host::FrameHostRequest::Appearance {
                                            frame: fid.0,
                                            appearance: native_window_appearance_from_value(
                                                pair_cdr,
                                                symbol_mode,
                                            )
                                            .into(),
                                        },
                                    )?;
                                }
                            }
                            FrameParamKey::Known(FrameParam::NsTransparentTitlebar) => {
                                let transparent = pair_cdr.is_truthy();
                                if let Some(frame) = eval.frame_manager_mut().get_mut(fid) {
                                    frame.set_known_parameter(
                                        FrameParam::NsTransparentTitlebar,
                                        pair_cdr,
                                    );
                                }
                                let is_top_level_gui =
                                    eval.frame_manager().get(fid).is_some_and(|frame| {
                                        frame.effective_window_system().is_some()
                                            && frame.parent_frame.as_frame_id().is_none()
                                    });
                                if is_top_level_gui {
                                    eval.frame_host(
                                        neovm_eval::emacs_core::eval::frame_host::FrameHostRequest::TransparentTitlebar {
                                            frame: fid.0,
                                            transparent,
                                        },
                                    )?;
                                }
                            }
                            FrameParamKey::Known(FrameParam::NoAcceptFocus) => {
                                if let Some(frame) = eval.frame_manager_mut().get_mut(fid) {
                                    frame.no_accept_focus = pair_cdr.is_truthy();
                                    frame.set_known_parameter(FrameParam::NoAcceptFocus, pair_cdr);
                                }
                            }
                            FrameParamKey::Known(FrameParam::Unsplittable) => {
                                if let Some(frame) = eval.frame_manager_mut().get_mut(fid) {
                                    if frame.effective_window_system().is_none()
                                        && frame.parent_frame.is_nil()
                                    {
                                        frame.no_split = false;
                                        frame.set_known_parameter(
                                            FrameParam::Unsplittable,
                                            Value::NIL,
                                        );
                                    } else {
                                        frame.no_split = pair_cdr.is_truthy();
                                        frame.set_known_parameter(
                                            FrameParam::Unsplittable,
                                            pair_cdr,
                                        );
                                    }
                                }
                            }
                            FrameParamKey::Known(FrameParam::Fullscreen) => {
                                let previous = eval.frame_manager().get(fid).and_then(|frame| {
                                    frame.known_parameter(FrameParam::Fullscreen)
                                });
                                let fullscreen = FrameFullscreen::from_symbol_value(&pair_cdr);
                                if let Some(frame) = eval.frame_manager_mut().get_mut(fid) {
                                    frame.set_known_parameter(FrameParam::Fullscreen, pair_cdr);
                                }
                                if let Some(fullscreen) = fullscreen {
                                    let is_top_level_gui =
                                        eval.frame_manager().get(fid).is_some_and(|frame| {
                                            frame.effective_window_system().is_some()
                                                && frame.parent_frame.as_frame_id().is_none()
                                        });
                                    if is_top_level_gui {
                                        eval.sync_pending_resize_events();
                                        eval.frame_host(neovm_eval::emacs_core::eval::frame_host::FrameHostRequest::Fullscreen {
                                            frame: fid.0,
                                            fullscreen: neovm_eval::emacs_core::eval::frame_host::fullscreen_mode(fullscreen),
                                        })?;
                                        if previous != Some(pair_cdr) {
                                            fullscreen_changed = true;
                                        }
                                    }
                                }
                            }
                            FrameParamKey::Known(
                                param @ (FrameParam::ForegroundColor
                                | FrameParam::BackgroundColor
                                | FrameParam::BorderColor
                                | FrameParam::CursorColor
                                | FrameParam::MouseColor),
                            ) => {
                                if let Some(frame) = eval.frame_manager_mut().get_mut(fid) {
                                    frame.set_known_parameter(param, pair_cdr);
                                }
                                super::font::update_face_from_frame_parameter(
                                    eval, fid, param, pair_cdr,
                                )?;
                            }
                            FrameParamKey::Known(FrameParam::CursorType) => {
                                if let Some(frame) = eval.frame_manager_mut().get_mut(fid) {
                                    frame.set_known_parameter(FrameParam::CursorType, pair_cdr);
                                }
                                mark_frame_cursor_type_changed(eval, fid);
                            }
                            FrameParamKey::Known(FrameParam::MenuBarLines)
                                if eval.frame_manager().get(fid).is_some_and(|frame| {
                                    !frame_uses_window_system_pixels(frame) && frame.displays_chrome
                                }) =>
                            {
                                // GNU `set_menu_bar_lines` (`src/frame.c:222-249`):
                                // on TTY frames, child frames force 0 and top-level
                                // frames clamp positive counts to 1 (Bug#77015);
                                // a change queues `change_frame_size(..., delay=true)`
                                // instead of resizing windows synchronously.
                                if let Some(frame) = eval.frame_manager_mut().get_mut(fid) {
                                    let char_height =
                                        (frame.char_height.max(1.0).round() as u32).max(1);
                                    let old_lines = frame.menu_bar_height / char_height;
                                    let new_lines: u32 =
                                        if frame.parent_frame.as_frame_id().is_some() {
                                            0
                                        } else if pair_cdr.as_int().is_some_and(|n| n > 0) {
                                            1
                                        } else {
                                            0
                                        };
                                    frame.set_known_parameter(
                                        FrameParam::MenuBarLines,
                                        Value::fixnum(i64::from(new_lines)),
                                    );
                                    frame.menu_bar_height = new_lines.saturating_mul(char_height);
                                    if new_lines != old_lines {
                                        frame.queue_delayed_size_change(frame.width, frame.height);
                                    }
                                }
                            }
                            FrameParamKey::Known(FrameParam::TabBarLines)
                                if eval.frame_manager().get(fid).is_some_and(|frame| {
                                    !frame_uses_window_system_pixels(frame) && frame.displays_chrome
                                }) =>
                            {
                                // GNU `set_tab_bar_lines` (`src/frame.c:266-282`):
                                // on TTY frames, update `FRAME_TAB_BAR_LINES` /
                                // `FRAME_TAB_BAR_HEIGHT` and queue a delayed resize
                                // via `change_frame_size(..., delay=true)` when the
                                // line count changes.
                                if let Some(frame) = eval.frame_manager_mut().get_mut(fid) {
                                    let minibuf_only = frame.minibuffer_leaf.is_none()
                                        && frame.minibuffer_window.is_some();
                                    if !minibuf_only {
                                        let char_height =
                                            (frame.char_height.max(1.0).round() as u32).max(1);
                                        let old_lines = frame.tab_bar_height / char_height;
                                        let new_lines: u32 = pair_cdr
                                            .as_int()
                                            .filter(|&n| n >= 0 && n <= i64::from(i32::MAX))
                                            .unwrap_or(0)
                                            as u32;
                                        frame.set_known_parameter(
                                            FrameParam::TabBarLines,
                                            Value::fixnum(i64::from(new_lines)),
                                        );
                                        frame.tab_bar_height =
                                            new_lines.saturating_mul(char_height);
                                        if new_lines != old_lines {
                                            frame.queue_delayed_size_change(
                                                frame.width,
                                                frame.height,
                                            );
                                        }
                                    }
                                }
                            }
                            FrameParamKey::Known(FrameParam::IconType) => {
                                apply_icon_type(eval, fid, pair_cdr)?;
                            }
                            key => {
                                if let Some(neomacs_param) = neomacs_param {
                                    crate::window::frame_backdrop_blur::validate_neomacs_frame_param(
                                        neomacs_param,
                                        pair_cdr,
                                    )?;
                                }
                                if let Some(frame) = eval.frame_manager_mut().get_mut(fid) {
                                    frame.set_parameter_key(key, pair_cdr);
                                }
                            }
                        }
                        pending_redisplay_effect =
                            pending_redisplay_effect.merge(param_redisplay_effect);
                    }
                }
                if let Some(change) = chrome_change {
                    chrome_resize = change.apply(eval, fid, chrome_resize)?;
                }
            }
        }
    }
    if let Some(frame) = eval.frame_manager_mut().get_mut(fid) {
        if frame_uses_window_system_pixels(frame) || !frame.displays_chrome {
            frame.sync_tab_bar_height_from_parameters();
            frame.sync_bar_heights_from_parameters();
        } else if sync_other_non_window_bars {
            frame.sync_bar_heights_from_parameters();
        }
    }

    let mut requested_width =
        resolve_frame_size_parameter(&eval.frame_manager(), fid, requested_width, true);
    let mut requested_height =
        resolve_frame_size_parameter(&eval.frame_manager(), fid, requested_height, false);

    // Coalesce chrome changes into the explicit dimensions in this same alist.
    // A font change may already have superseded this queued intent; in that
    // case it owns the latest request and must not be replayed here.
    if let Some(target) =
        chrome_resize.filter(|target| target.is_current(&eval.frame_manager(), fid))
    {
        let request = target.request_with_explicit_dimensions(
            &eval.frame_manager(),
            fid,
            requested_width,
            requested_height,
        )?;
        // A chrome-only target's text height is already net of the bars, so
        // the host add must put the tool bar back. An explicit height in this
        // alist is a user text size and follows the tool-bar inhibition.
        let include_tool_bar = if requested_height.is_some() {
            explicit_outer_includes_tool_bar(eval, fid)?
        } else {
            true
        };
        let sent_deadline = sent_resize_deadline(eval)?;
        eval.sync_pending_resize_events();
        super::window_cmds::with_frame_resize_host(eval, |frames, buffers, host| {
            request_live_gui_frame_resize_and_keep_pending(
                frames,
                buffers,
                host,
                fid,
                request,
                include_tool_bar,
                sent_deadline,
            )
        })?;
        wait_for_live_gui_resize_after_request(eval, fid)?;
        requested_width = None;
        requested_height = None;
    }

    // Position changes do not supersede outstanding size intent. Position is
    // applied below independently of whether a new size was requested.
    if requested_width.is_some() || requested_height.is_some() {
        let uses_window_system_pixels = eval
            .frame_manager()
            .get(fid)
            .is_some_and(frame_uses_window_system_pixels);
        if uses_window_system_pixels {
            let (
                current_cols,
                current_total_lines,
                current_text_width_px,
                current_text_height_px,
                char_width,
                char_height,
            ) = {
                let frame = eval
                    .frame_manager()
                    .get(fid)
                    .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
                (
                    frame_total_cols(frame),
                    frame_total_lines(frame),
                    frame_text_width_pixels_in_state(&eval.frame_manager(), fid),
                    frame_text_height_pixels(frame),
                    frame.char_width,
                    frame.char_height,
                )
            };
            let resize_request = frame_resize_request_from_params(
                requested_width,
                requested_height,
                current_cols,
                current_total_lines,
                current_text_width_px,
                current_text_height_px,
                char_width,
                char_height,
            );
            // GNU `gui_set_frame_parameters` calls `adjust_frame_size` with
            // inhibit 1 (src/frame.c:5307). Inhibit 1 calls
            // `set_window_size_hook` -> `xg_frame_set_char_size` ->
            // `x_wait_for_event (f, ConfigureNotify)` before returning
            // (src/frame.c:976-995, src/gtkutil.c:1262-1275).
            let include_tool_bar = explicit_outer_includes_tool_bar(eval, fid)?;
            if eval.has_frame_host_route() {
                let sent_deadline = sent_resize_deadline(eval)?;
                eval.sync_pending_resize_events();
                super::window_cmds::with_frame_resize_host(eval, |frames, buffers, host| {
                    request_live_gui_frame_resize_and_keep_pending(
                        frames,
                        buffers,
                        host,
                        fid,
                        resize_request,
                        include_tool_bar,
                        sent_deadline,
                    )
                })?;
                wait_for_live_gui_resize_after_request(eval, fid)?;
            } else {
                let (text_width_px, text_height_px) =
                    resize_request.text_pixels(&eval.frame_manager(), fid)?;
                super::window_cmds::with_frame_resize_host(eval, |frames, buffers, host| {
                    resize_live_gui_frame(
                        frames,
                        buffers,
                        host,
                        fid,
                        text_width_px,
                        text_height_px,
                        false,
                        include_tool_bar,
                    )
                })?;
            }
        } else if eval
            .frame_manager()
            .get(fid)
            .is_some_and(|frame| frame.parent_frame.as_frame_id().is_some())
        {
            let (cols, total_lines) = {
                let frame = eval
                    .frame_manager()
                    .get(fid)
                    .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
                (
                    requested_width
                        .map(|size| frame_size_param_to_cells(size, frame.char_width))
                        .unwrap_or_else(|| frame_total_cols(frame)),
                    requested_height
                        .map(|size| frame_size_param_to_cells(size, frame.char_height))
                        .unwrap_or_else(|| frame_total_lines(frame)),
                )
            };
            let frame = eval
                .frame_manager_mut()
                .get_mut(fid)
                .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
            let text_lines = total_lines
                .saturating_sub(i64::from(frame.minibuffer_leaf.is_some()))
                .max(if frame.parent_frame.as_frame_id().is_some() {
                    1
                } else {
                    MIN_FRAME_TEXT_LINES
                });
            set_frame_text_size(frame, cols, text_lines);
        }
    }

    if matrix_geometry_changed
        || eval
            .frame_manager()
            .get(fid)
            .map(|frame| *frame.root_window().bounds())
            != old_root_bounds
    {
        adjust_frame_glyph_matrices(eval, fid);
    }
    if eval
        .frame_manager()
        .get(fid)
        .map(|frame| *frame.root_window().bounds())
        != old_root_bounds
    {
        eval.gnu_mark_frame_redisplay(fid);
        eval.gnu_mark_frame_window_change(fid);
    }
    if apply_frame_position(eval.frame_manager_mut(), fid, requested_left, requested_top) {
        mark_frame_geometry_changed(eval, fid);
    }
    if fullscreen_changed {
        wait_for_live_gui_fullscreen_after_request(eval, fid)?;
    }

    apply_frame_param_redisplay_effect(eval, fid, pending_redisplay_effect);
    move_gui_frame_window(eval, fid, requested_left, requested_top)?;

    Ok(Value::NIL)
}

fn resolve_frame_size_parameter(
    frames: &FrameManager,
    fid: FrameId,
    value: Option<Value>,
    horizontal: bool,
) -> Option<FrameSizeParam> {
    let value = value?;
    if let Some(size) = parse_frame_size_param(value) {
        return Some(size);
    }
    let fraction = value
        .as_float()
        .filter(|value| (0.0..=1.0).contains(value))?;
    let frame = frames.get(fid)?;
    let parent = frames.get(frame.parent_frame.as_frame_id().map(FrameId)?)?;
    let parent_pixels = if horizontal {
        parent.width
    } else {
        parent.native_height_px()
    };
    let non_text_pixels = if horizontal {
        frame_non_text_total_width_pixels_in_state(frames, fid)
    } else {
        frame_non_text_total_height_pixels(frame)
    };
    let outer_pixels = (f64::from(parent_pixels) * fraction) as u32;
    Some(FrameSizeParam::TextPixels(
        outer_pixels.saturating_sub(non_text_pixels).max(1),
    ))
}

/// `(frame-visible-p FRAME)` -> t, `icon`, or nil.
#[doc(hidden)]
pub fn builtin_frame_visible_p(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let frames = &eval.frame_manager();
    expect_args("frame-visible-p", &args, 1)?;
    let val = args.first().unwrap(); // expect_args enforced
    let fid = match val.kind() {
        // No `Fixnum` arm -- see `window_cmds::window_id_from_designator`.
        ValueKind::Veclike(VecLikeType::Frame) => FrameId(val.as_frame_id().unwrap()),
        _ => {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("frame-live-p"), *val],
            ));
        }
    };
    let frame = frames.get(fid).ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("frame-live-p"), args[0]],
        )
    })?;
    Ok(frame.visibility.lisp_value())
}

/// `(framep OBJ)` -> t if OBJ is a frame object or frame id that exists.
#[doc(hidden)]
pub fn builtin_framep(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("framep", &args, 1)?;
    let id = match args[0].kind() {
        // No `Fixnum` arm: GNU's `framep` is a pseudovector tag test, so no
        // integer can name a frame.  Mapping `Fixnum(n) => FrameId(n)` here
        // was dormant only because the batch frame's internal id happens not to
        // be the integer anyone probes with -- hand it an id that DOES match
        // and the predicate answered t.  Same defect `3df6e81a4` removed from
        // the window decoders.
        ValueKind::Veclike(VecLikeType::Frame) => args[0].as_frame_id().unwrap(),
        _ => return Ok(Value::NIL),
    };
    let Some(frame) = eval.frame_manager().get(FrameId(id)) else {
        // A deleted frame is gone from the live map. GNU still answers
        // `framep` from the output method `delete_frame` left in place.
        return Ok(eval
            .frame_manager()
            .deleted_frame_output(FrameId(id))
            .unwrap_or(Value::NIL));
    };
    // GNU `Fframep` (frame.c) returns the frame's intrinsic output method
    // (output_pgtk -> `pgtk`, output_x_window -> `x`, output_termcap /
    // output_initial -> `t`), NOT a frame parameter. Mirror that by reading the
    // frame's effective window system -- the same source redisplay uses -- so a
    // graphic frame is never misreported as a termcap `t` frame merely because
    // its `window-system` *parameter* is unset while the field is set. Reading
    // the parameter alone made `display-graphic-p` (elisp, via
    // `framep-on-display`) return nil for the GUI frame, sending it down the
    // TTY branch of `face-spec-reset-face` (`:family "default" :height 1`).
    Ok(frame.effective_window_system().unwrap_or(Value::T))
}

/// `(frame-live-p OBJ)` -> the `framep` value of a live frame, else nil.
///
/// GNU `Fframe_live_p` (frame.c:334-337) returns `Fframep` when the object
/// is a live frame and nil otherwise. A termcap frame is `t`. A GUI frame
/// is its output-method symbol, the same value `builtin_framep` returns.
#[doc(hidden)]
pub fn builtin_frame_live_p(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let frames = &eval.frame_manager();
    expect_args("frame-live-p", &args, 1)?;
    let id = match args[0].kind() {
        // No `Fixnum` arm: GNU's `framep` is a pseudovector tag test, so no
        // integer can name a frame.  Mapping `Fixnum(n) => FrameId(n)` here
        // was dormant only because the batch frame's internal id happens not to
        // be the integer anyone probes with -- hand it an id that DOES match
        // and the predicate answered t.  Same defect `3df6e81a4` removed from
        // the window decoders.
        ValueKind::Veclike(VecLikeType::Frame) => args[0].as_frame_id().unwrap(),
        _ => return Ok(Value::NIL),
    };
    let Some(frame) = frames.get(FrameId(id)) else {
        return Ok(Value::NIL);
    };
    Ok(frame.effective_window_system().unwrap_or(Value::T))
}

pub(crate) fn live_frame_buffer_parameter_ids(
    buffers: &BufferManager,
    mut value: Value,
) -> Vec<BufferId> {
    let mut ids = Vec::new();
    while value.is_cons() {
        let car = value.cons_car();
        if let Some(id) = car.as_buffer_id()
            && buffers.get(id).is_some()
        {
            ids.push(id);
        }
        value = value.cons_cdr();
    }
    ids
}

/// Read GNU `x-wait-for-event-timeout` (`src/xterm.c:28434-28450`, `:32785-32794`;
/// `src/w32term.c:8270`).
///
/// - When bound to a float `<= 0` or non-finite, returns `Some(Duration::ZERO)`
///   (non-blocking check only).
/// - When bound to a positive float, returns `Some(Duration::from_secs_f64(..))`.
/// - When bound to any non-float (including `nil`), returns `None`: do not wait
///   at all, matching `if (!FLOATP (Vx_wait_for_event_timeout)) return;`.
/// - When unbound (macOS NS: `provide_coupled_vars/mod.rs` marks the variable
///   `.ns_absent()`, while X11 and W32 both define it to `0.1`), GNU's
///   `ns_set_window_size` / `ns_set_window_size_and_position`
///   (`src/nsterm.m:1877-1958`, comment `:1909-1912`) is synchronous with no
///   timeout. Because Neomacs dispatches native window resizes to its render
///   thread, wait for the ack with a 1.0s safety bound (preventing a lost ack
///   from hanging the editor) rather than X11's 0.1s timeout.
fn x_wait_for_event_timeout(
    eval: &neovm_eval::emacs_core::eval::Context,
) -> Option<std::time::Duration> {
    const UNBOUND_SAFETY_BOUND_SECS: f64 = 1.0;
    const MAX_WAIT_SECS: f64 = 86_400.0;
    match eval.builtin_var_value_by_name("x-wait-for-event-timeout") {
        Some(value) => value.as_float().map(|secs| {
            if !secs.is_finite() || secs <= 0.0 {
                std::time::Duration::ZERO
            } else {
                std::time::Duration::from_secs_f64(secs.min(MAX_WAIT_SECS))
            }
        }),
        None => Some(std::time::Duration::from_secs_f64(
            UNBOUND_SAFETY_BOUND_SECS,
        )),
    }
}

pub(crate) fn sent_resize_deadline(
    eval: &mut neovm_eval::emacs_core::eval::Context,
) -> Result<crate::window::SentResizeDeadline, Flow> {
    let timeout = x_wait_for_event_timeout(eval);
    if timeout.is_some_and(|dur| !dur.is_zero()) && eval.opening_gui_frame_pending_where_hosted()? {
        return Ok(crate::window::SentResizeDeadline::PendingOpening);
    }
    Ok(crate::window::SentResizeDeadline::from_timeout(timeout))
}

fn can_wait_for_live_gui_configure(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    fid: FrameId,
) -> Result<bool, Flow> {
    if !eval.has_host_input() {
        return Ok(false);
    }
    if eval.opening_gui_frame_pending_where_hosted()? {
        return Ok(false);
    }
    Ok(eval.frame_manager().get(fid).is_some_and(|frame| {
        frame.visibility.is_visible() && frame.parent_frame.as_frame_id().is_none()
    }))
}

/// Mirror GNU `x_set_window_size` -> `xg_frame_set_char_size` ->
/// `x_wait_for_event (f, ConfigureNotify)` + `do_pending_window_change (false)`
/// (`src/gtkutil.c:1262-1275`, `src/xterm.c:28432-28468`, `:28565-28593`): on a
/// live, visible, top-level GUI frame with an active host input channel (and
/// not still staging the initial window constructor), synchronously wait up to
/// `x-wait-for-event-timeout` for the resize acknowledgement before returning
/// from `set-frame-size`, `set-frame-width`, `set-frame-height`,
/// `set-frame-size-and-position-pixelwise`, `modify-frame-parameters`, or a
/// default-font resize.
pub(crate) fn wait_for_live_gui_resize_after_request(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    fid: FrameId,
) -> Result<(), Flow> {
    let Some(timeout) = x_wait_for_event_timeout(eval) else {
        return Ok(());
    };
    if !can_wait_for_live_gui_configure(eval, fid)? {
        return Ok(());
    }
    if eval.wait_for_initial_window_ready_where_hosted(timeout)?
        == neovm_eval::emacs_core::eval::InitialWindowReadyOutcome::MapTimedOut
    {
        return Ok(());
    }
    // One-time GPU/window startup inside `wait_for_initial_window_ready_where_hosted`
    // can exceed `x-wait-for-event-timeout` (0.1 s). Anchor the configure wait
    // deadline AFTER the renderer is ready to drain `startup_commands`.
    let deadline = std::time::Instant::now() + timeout;
    let waited_request_id = {
        let Some(frame) = eval.frame_manager_mut().get_mut(fid) else {
            return Ok(());
        };
        match frame.pending_gui_resize {
            Some(
                pending @ crate::window::PendingGuiResize {
                    request_id,
                    delivery: crate::window::GuiResizeDelivery::Sent { .. },
                    ..
                },
            ) => {
                frame.pending_gui_resize = Some(
                    pending.with_sent_deadline(crate::window::SentResizeDeadline::Until(deadline)),
                );
                Some(request_id)
            }
            _ => None,
        }
    };
    let Some(waited_request_id) = waited_request_id else {
        return Ok(());
    };
    let mut timed_out = false;
    loop {
        eval.sync_pending_resize_events();
        let still_sent = eval.frame_manager().get(fid).is_some_and(|frame| {
            matches!(
                frame.active_pending_gui_resize(),
                Some(crate::window::PendingGuiResize {
                    delivery: crate::window::GuiResizeDelivery::Sent { .. },
                    ..
                })
            )
        });
        if !still_sent {
            break;
        }
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        if remaining.is_zero() {
            timed_out = true;
            break;
        }
        eval.wait_for_pending_resize_events(remaining);
    }
    eval.sync_pending_resize_events();
    // Once the deadline elapses, retire the timed-out Sent request so a
    // WM-rejected resize (e.g. while fullscreen) does not linger into a
    // subsequent font or chrome change. Prune expired Sent state even if the
    // loop exited via `active_pending_gui_resize()` observing expiry directly.
    if let Some(frame) = eval.frame_manager_mut().get_mut(fid) {
        if timed_out {
            frame.pending_gui_resize = frame
                .pending_gui_resize
                .and_then(|pending| pending.after_request_completion(waited_request_id));
        } else if frame
            .pending_gui_resize
            .is_some_and(crate::window::PendingGuiResize::is_expired)
        {
            frame.pending_gui_resize = None;
        }
    }
    Ok(())
}

/// Mirror GNU `gui_set_fullscreen` (`src/xterm.c:28322`): wait once up to
/// `x-wait-for-event-timeout` for the WM's ConfigureNotify after changing
/// fullscreen state on a live, visible, top-level GUI frame.
fn wait_for_live_gui_fullscreen_after_request(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    fid: FrameId,
) -> Result<(), Flow> {
    let Some(timeout) = x_wait_for_event_timeout(eval) else {
        return Ok(());
    };
    if !can_wait_for_live_gui_configure(eval, fid)? {
        return Ok(());
    }
    if eval.wait_for_initial_window_ready_where_hosted(timeout)?
        == neovm_eval::emacs_core::eval::InitialWindowReadyOutcome::MapTimedOut
    {
        return Ok(());
    }
    if timeout.is_zero() {
        eval.sync_pending_resize_events();
        return Ok(());
    }
    let _ = eval.wait_for_pending_resize_events(timeout);
    eval.sync_pending_resize_events();
    Ok(())
}

pub(crate) fn frame_text_cols(frame: &crate::window::Frame) -> i64 {
    frame_total_cols(frame)
}

pub(crate) fn frame_uses_window_system_pixels(frame: &crate::window::Frame) -> bool {
    frame.effective_window_system().is_some()
}

/// Validated signed text-pixel extent returned by GNU `check_frame_pixels`
/// (`src/frame.c:4546-4561`). Zero and negative values are valid inputs here
/// and are clamped to the frame's minimum inner dimensions by
/// `clamp_requested_text_*_pixels` (GNU `adjust_frame_size`, `src/frame.c:908-927`).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(crate) struct RequestedTextPixels(pub(crate) i32);

/// GNU `check_frame_pixels` (`src/frame.c:4546-4561`): validate that `value`
/// is an integer whose product with `item_size` (or 1 when `pixelwise`) fits
/// in signed 32-bit `int` (`[INT_MIN / item_size, INT_MAX / item_size]`).
pub(crate) fn check_frame_pixels(
    value: &Value,
    pixelwise: bool,
    item_size: f32,
) -> Result<RequestedTextPixels, Flow> {
    if !value.is_integer() {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("integerp"), *value],
        ));
    }
    let unit = if pixelwise {
        1i64
    } else {
        item_size.max(1.0).round() as i64
    };
    let min_arg = i64::from(i32::MIN) / unit;
    let max_arg = i64::from(i32::MAX) / unit;
    let pixels = value
        .as_int()
        .and_then(|size| size.checked_mul(unit))
        .and_then(|pixels| i32::try_from(pixels).ok())
        .ok_or_else(|| {
            signal(
                LispCondition::ArgsOutOfRange,
                vec![*value, Value::fixnum(min_arg), Value::fixnum(max_arg)],
            )
        })?;
    Ok(RequestedTextPixels(pixels))
}

/// GNU `check_integer_range (size, 1, INT_MAX)` used by GUI
/// `Fset_frame_size_and_position_pixelwise` (`src/frame.c:4733-4734`).
fn check_positive_frame_pixels(value: &Value) -> Result<u32, Flow> {
    if !value.is_integer() {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("integerp"), *value],
        ));
    }
    let Some(size) = value.as_int() else {
        return Err(signal(
            LispCondition::ArgsOutOfRange,
            vec![*value, Value::fixnum(1), Value::fixnum(i64::from(i32::MAX))],
        ));
    };
    if size < 1 || size > i64::from(i32::MAX) {
        return Err(signal(
            LispCondition::ArgsOutOfRange,
            vec![*value, Value::fixnum(1), Value::fixnum(i64::from(i32::MAX))],
        ));
    }
    Ok(size as u32)
}

/// GNU `adjust_frame_size` (`src/frame.c:860-861, 910-914`): clamp requested
/// signed text width against `frame-windows-min-size` horizontally.
fn clamp_requested_text_width_pixels(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    fid: FrameId,
    requested: RequestedTextPixels,
) -> Result<u32, Flow> {
    let min_inner_w = i64::from(super::font::frame_minimum_inner_pixels(
        eval,
        fid,
        implied_resize::ResizeAxis::Horizontal,
    )?);
    let frames = eval.frame_manager();
    let frame = frames
        .get(fid)
        .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
    if frame_uses_window_system_pixels(frame) {
        let ibw = frame.internal_border_width().max(0);
        let non_text_w = i64::from(frame_non_text_total_width_pixels_in_state(&frames, fid));
        let new_native_w = (i64::from(requested.0) + non_text_w).max(min_inner_w + 2 * ibw);
        Ok((new_native_w - non_text_w).max(0) as u32)
    } else {
        Ok(i64::from(requested.0).max(min_inner_w).max(1) as u32)
    }
}

/// GNU `adjust_frame_size` (`src/frame.c:862-863, 919-926`): clamp requested
/// signed text height against `frame-windows-min-size` vertically.
fn clamp_requested_text_height_pixels(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    fid: FrameId,
    requested: RequestedTextPixels,
) -> Result<u32, Flow> {
    let min_inner_h = i64::from(super::font::frame_minimum_inner_pixels(
        eval,
        fid,
        implied_resize::ResizeAxis::Vertical,
    )?);
    let frames = eval.frame_manager();
    let frame = frames
        .get(fid)
        .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
    if frame_uses_window_system_pixels(frame) {
        let bottom_divider = frame.effective_divider_width(FrameDivider::Bottom).max(0);
        Ok(i64::from(requested.0)
            .max(min_inner_h - bottom_divider)
            .max(0) as u32)
    } else {
        Ok(i64::from(requested.0).max(min_inner_h).max(1) as u32)
    }
}

#[allow(clippy::too_many_arguments)] // keeps text/pixel geometry inputs explicit at the resize boundary
pub(crate) fn frame_resize_request_from_params(
    width: Option<FrameSizeParam>,
    height: Option<FrameSizeParam>,
    current_cols: i64,
    current_total_lines: i64,
    current_text_width_px: u32,
    current_text_height_px: u32,
    char_width: f32,
    char_height: f32,
) -> FrameResizeRequest {
    let has_text_pixels = width.is_some_and(|size| matches!(size, FrameSizeParam::TextPixels(_)))
        || height.is_some_and(|size| matches!(size, FrameSizeParam::TextPixels(_)));
    if has_text_pixels {
        FrameResizeRequest::TextPixels {
            width: width
                .map(|size| frame_size_param_to_pixels(size, char_width))
                .unwrap_or(current_text_width_px),
            height: height
                .map(|size| frame_size_param_to_pixels(size, char_height))
                .unwrap_or(current_text_height_px),
        }
    } else {
        FrameResizeRequest::Cells {
            cols: width
                .map(|size| frame_size_param_to_cells(size, char_width))
                .unwrap_or(current_cols)
                .max(1),
            total_lines: height
                .map(|size| frame_size_param_to_cells(size, char_height))
                .unwrap_or(current_total_lines)
                .max(1),
        }
    }
}

pub(crate) fn frame_text_lines(frame: &crate::window::Frame) -> i64 {
    frame
        .fixed_parameter(crate::window::FrameQueryParam::TextLines)
        .and_then(|v| v.as_int())
        .unwrap_or_else(|| frame_total_lines(frame))
}

/// Update native/text geometry totals on a non-displayed (`--batch`) frame
/// after `adjust_frame_size` (`src/frame.c:1094-1101`): keeps delayed logical
/// `width`/`height` frame parameters intact while `frame-pixel-width`,
/// `frame-pixel-height`, `frame-text-width`, `frame-text-height`,
/// `frame-total-cols`, and `frame-total-lines` reflect the clamped text size
/// plus `FRAME_MARGIN_HEIGHT`.
fn sync_batch_non_window_frame_totals(
    frame: &mut crate::window::Frame,
    cols: i64,
    text_lines: i64,
) {
    let cols = cols.max(1);
    let text_lines = text_lines.max(1);
    let total_lines = text_lines
        .saturating_add(frame.frame_top_margin())
        .min(i64::from(u32::MAX));
    frame.set_parameter(Value::symbol(FRAME_TOTAL_COLS_PARAM), Value::fixnum(cols));
    frame.set_parameter(
        Value::symbol(FRAME_TOTAL_LINES_PARAM),
        Value::fixnum(total_lines),
    );
    frame.set_parameter(
        Value::symbol(FRAME_TEXT_LINES_PARAM),
        Value::fixnum(text_lines),
    );
}

pub(crate) fn request_live_gui_frame_resize_and_keep_pending(
    frames: &mut FrameManager,
    buffers: &BufferManager,
    host: &mut super::window_cmds::FrameResizeHost<'_>,
    fid: FrameId,
    request: FrameResizeRequest,
    include_tool_bar: bool,
    sent_deadline: crate::window::SentResizeDeadline,
) -> Result<(), Flow> {
    let (text_width_px, text_height_px) = request.text_pixels(frames, fid)?;
    let (total_width_px, total_height_px, title, geometry_hints, visibility, decorated) = {
        let frame = frames
            .get(fid)
            .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
        let non_text_width = frame_non_text_total_width_pixels_in_state(frames, fid);
        let non_text_height = host_outer_non_text_height_pixels(frame, include_tool_bar);
        (
            text_width_px.saturating_add(non_text_width).max(1),
            text_height_px.saturating_add(non_text_height).max(1),
            frame.host_title_lisp_string(),
            frame.gui_geometry_hints(host.grid()),
            frame.visibility,
            frame
                .known_parameter(FrameParam::Undecorated)
                .is_none_or(|value| value.is_nil()),
        )
    };

    let is_child_frame = frames
        .get(fid)
        .is_some_and(|frame| frame.parent_frame.as_frame_id().is_some());
    if is_child_frame || !host.is_present() {
        return request_live_gui_frame_resize(
            frames,
            buffers,
            host,
            fid,
            text_width_px,
            text_height_px,
            false,
            include_tool_bar,
        );
    }

    let (desired_cols, desired_total_lines) = request.logical_size(frames, fid)?;
    let (request_id, previous_pending) = {
        let frame = frames
            .get_mut(fid)
            .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
        note_explicit_tool_bar_omission(frame, include_tool_bar);
        let previous_pending = frame.active_pending_gui_resize();
        let request_id = frame.queue_pending_gui_resize(
            desired_cols,
            desired_total_lines,
            Some((total_width_px, total_height_px, sent_deadline)),
        );
        (request_id, previous_pending)
    };
    if let Err(message) = host.resize(
        neovm_eval::emacs_core::eval::GuiFrameHostRequest {
            resize_request_id: Some(request_id),
            frame_id: fid,
            width: total_width_px,
            height: total_height_px,
            title,
            geometry_hints,
            visibility,
            decorated,
            fullscreen: None,
            // A resize never recreates the native window.
            override_redirect: false,
            background: None,
        },
        Some(previous_pending),
    ) {
        if let Some(frame) = frames.get_mut(fid) {
            frame.pending_gui_resize = previous_pending;
        }
        return Err(signal("error", vec![Value::string(message)]));
    }
    // GNU `adjust_frame_size` (`frame.c:1117`) / `xg_frame_set_char_size`
    // (`gtkutil.c:1252`) marks the frame garbaged so a mid-pass resize
    // triggers `redisplay_internal`'s garbaged-frame retry (`xdisp.c:17971`).
    if let Some(frame) = frames.get_mut(fid) {
        frame.garbaged = true;
    }
    Ok(())
}

/// Single source of truth for frame visibility changes.
///
/// Mirrors GNU Emacs's design where `gui_set_visibility` delegates to
/// `Fmake_frame_invisible` / `Fmake_frame_visible`, ensuring the host
/// notification side effect always fires regardless of the entry point.
///
/// All callers — `iconify-frame`, `make-frame-invisible`,
/// `make-frame-visible`, and `modify-frame-parameters` with `visibility`
/// — must route through this function so the core state and the display host
/// observe one atomic, typed transition.  Host failure leaves the core state
/// unchanged; child frames use their compositor lifecycle while top-level GUI
/// frames receive the complete native-window visibility state.
pub(crate) fn set_frame_visibility(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    fid: FrameId,
    visibility: FrameVisibility,
) -> Result<(), Flow> {
    let (previous, is_gui_frame, is_gui_child_frame) = eval
        .frame_manager()
        .get(fid)
        .map(|frame| {
            let is_gui_frame = frame.effective_window_system().is_some();
            (
                frame.visibility,
                is_gui_frame,
                is_gui_frame && frame.parent_frame.as_frame_id().is_some(),
            )
        })
        .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
    if previous == visibility {
        return Ok(());
    }

    if is_gui_child_frame {
        tracing::info!(
            frame_id = fid.0,
            ?previous,
            ?visibility,
            "child_frame_lifecycle: core_visibility_change"
        );
    }

    if is_gui_child_frame {
        eval.frame_host(if visibility.is_visible() {
            neovm_eval::emacs_core::eval::frame_host::FrameHostRequest::ShowChild { frame: fid.0 }
        } else {
            neovm_eval::emacs_core::eval::frame_host::FrameHostRequest::RemoveChild { frame: fid.0 }
        })?;
    } else if is_gui_frame {
        eval.frame_host(
            neovm_eval::emacs_core::eval::frame_host::FrameHostRequest::Visibility {
                frame: fid.0,
                visibility: neovm_eval::emacs_core::eval::frame_host::visibility_mode(visibility),
            },
        )?;
    }

    if let Some(frame) = eval.frame_manager_mut().get_mut(fid) {
        frame.visibility = visibility;
    }
    if visibility.is_visible() && is_gui_child_frame {
        eval.frame_manager_mut()
            .raise_or_lower_child_frame(fid, true);
    }
    eval.invalidate_redisplay();
    Ok(())
}

pub(crate) fn mru_rooted_frame_in_state(frames: &FrameManager, hidden: FrameId) -> FrameId {
    let root = frames.root_frame_id(hidden).unwrap_or(hidden);
    let mut best: Option<(i64, FrameId)> = None;

    for candidate in
        frames.frames_in_reverse_z_order(root, crate::window::RenderFrameVisibility::VisibleOnly)
    {
        if candidate == hidden {
            continue;
        }
        let Some(frame) = frames.get(candidate) else {
            continue;
        };
        let use_time = frames.window_use_time(frame.selected_window);
        if best.is_none_or(|(best_time, _)| use_time > best_time) {
            best = Some((use_time, candidate));
        }
    }

    best.map(|(_, frame_id)| frame_id).unwrap_or(root)
}

pub(crate) fn frame_title_parameter_value(value: &Value) -> Option<Value> {
    if value.is_nil() {
        Some(Value::NIL)
    } else {
        stringish_value(value)
    }
}

pub(crate) fn frame_icon_name_parameter_value(value: &Value) -> Option<Value> {
    if value.is_nil() {
        Some(Value::NIL)
    } else {
        stringish_value(value)
    }
}

/// `(frame-parameter FRAME PARAMETER)` -> value or nil.
fn tty_frame_height_parameter(frame: &crate::window::Frame) -> Value {
    // GNU `Fframe_parameters` (`src/frame.c:4141-4143`): when a delayed size
    // change is pending (`f->new_size_p && f->new_height >= 0`), report
    // `f->new_height / FRAME_LINE_HEIGHT (f)`; otherwise report committed
    // `FRAME_LINES (f)`.
    if let Some(pending) = frame.pending_delayed_size_change {
        let char_height = frame.char_height.max(1.0);
        Value::fixnum(((pending.height as f32) / char_height).floor().max(1.0) as i64)
    } else {
        Value::fixnum(frame_realized_lines(frame))
    }
}

pub(crate) fn frame_parameter_value(
    frame: &crate::window::Frame,
    param_key: FrameParamKey,
) -> Value {
    match param_key {
        FrameParamKey::Known(FrameParam::Name) => return frame.name_value(),
        FrameParamKey::Known(FrameParam::Title) => return frame.title_value(),
        FrameParamKey::Known(FrameParam::IconName) => return frame.icon_name_value(),
        FrameParamKey::Known(FrameParam::Visibility) => {
            return frame.visibility.lisp_value();
        }
        // GNU's scroll-bar parameter getters report the REALIZED state
        // (x_get_vertical_scroll_bars / x_get_horizontal_scroll_bars,
        // src/frame.c), which is nil on a frame without a window system even
        // after `set-frame-parameter' stored a value. The tty oracle reads
        // this back and requires nil.
        FrameParamKey::Known(FrameParam::VerticalScrollBars | FrameParam::HorizontalScrollBars)
            if frame.effective_window_system().is_none() =>
        {
            return Value::NIL;
        }
        // On a GUI frame GNU answers these four from the frame's realized
        // state rather than from the stored parameter alist:
        // `vertical-scroll-bars' comes from the internal type (left/right/nil)
        // and `horizontal-scroll-bars' is normalized to t/nil
        // (src/frame.c:4191-4198); `scroll-bar-width' and `scroll-bar-height'
        // report the configured thickness, which is the toolkit default (16)
        // when the frame names none and stays non-nil while the bars are
        // switched off (src/frame.c:5437-5456).
        FrameParamKey::Known(FrameParam::VerticalScrollBars) => {
            return crate::window::frame_vertical_scroll_bar_side(frame).unwrap_or(Value::NIL);
        }
        FrameParamKey::Known(FrameParam::HorizontalScrollBars) => {
            return if crate::window::frame_has_horizontal_scroll_bar(frame) {
                Value::T
            } else {
                Value::NIL
            };
        }
        FrameParamKey::Known(FrameParam::ScrollBarWidth)
            if frame.effective_window_system().is_some() =>
        {
            let width = crate::window::frame_config_scroll_bar_width(frame);
            return if width > 0 {
                Value::fixnum(i64::from(width))
            } else {
                Value::NIL
            };
        }
        FrameParamKey::Known(FrameParam::ScrollBarHeight)
            if frame.effective_window_system().is_some() =>
        {
            let height = crate::window::frame_config_scroll_bar_height(frame);
            return if height > 0 {
                Value::fixnum(i64::from(height))
            } else {
                Value::NIL
            };
        }
        FrameParamKey::Known(FrameParam::IconType) => {
            return icon_type::effective_icon_type(frame);
        }
        FrameParamKey::Known(FrameParam::Font) if frame.effective_window_system().is_none() => {
            return Value::string("tty");
        }
        FrameParamKey::Known(FrameParam::Font) => {
            return frame
                .known_parameter(FrameParam::Font)
                .map(super::font::public_frame_font_parameter_value)
                .unwrap_or(Value::NIL);
        }
        FrameParamKey::Known(FrameParam::LineSpacing) => {
            return frame
                .known_parameter(FrameParam::LineSpacing)
                .unwrap_or(Value::fixnum(0));
        }
        FrameParamKey::Known(FrameParam::Unsplittable)
            if frame.effective_window_system().is_none() && frame.parent_frame.is_nil() =>
        {
            return Value::NIL;
        }
        _ => {}
    }

    match param_key.name() {
        "explicit-name" if frame.effective_window_system().is_some() => frame.explicit_name_value(),
        "explicit-name" => Value::NIL,
        // GNU `Fframe_parameters` reports width/height from live frame geometry
        // for top-level non-window frames, even after their parameter alist has
        // stored requested size values.
        "width" if frame_is_top_level_non_window(frame) => Value::fixnum(frame.columns() as i64),
        "height" if frame_is_top_level_non_window(frame) => tty_frame_height_parameter(frame),
        "width" if frame_uses_window_system_pixels(frame) => gui_frame_width_parameter(frame),
        "width" => frame
            .fixed_parameter(crate::window::FrameQueryParam::Width)
            .unwrap_or(Value::fixnum(frame.columns() as i64)),
        "height" if frame_uses_window_system_pixels(frame) => gui_frame_height_parameter(frame),
        "height" => frame
            .fixed_parameter(crate::window::FrameQueryParam::Height)
            .unwrap_or(Value::fixnum(frame.lines() as i64)),
        // GNU frame.c:4117 — buffer-list frame parameter stored
        // directly from f->buffer_list (most-recently-shown first).
        "buffer-list" => {
            let vals: Vec<Value> = frame
                .buffer_list
                .iter()
                .map(|id| Value::make_buffer(*id))
                .collect();
            Value::list(vals)
        }
        // GNU frame.c:4118 — buried-buffer-list frame parameter
        // stored from f->buried_buffer_list (most-recently-buried first).
        "buried-buffer-list" => {
            let vals: Vec<Value> = frame
                .buried_buffer_list
                .iter()
                .map(|id| Value::make_buffer(*id))
                .collect();
            Value::list(vals)
        }
        _ => frame.parameter_key(param_key).unwrap_or(Value::NIL),
    }
}

fn gui_frame_width_parameter(frame: &crate::window::Frame) -> Value {
    // GNU `adjust_frame_size` clears `f->new_size_p = false` (src/frame.c:984),
    // so `Fframe_parameters` reports committed `FRAME_COLS` (src/frame.c:4145-4148)
    // while a resize request is still awaiting ConfigureNotify (attested on GNU
    // 31.1 X11 with `x-wait-for-event-timeout = nil`).
    Value::fixnum(frame.active_pending_gui_resize().map_or_else(
        || {
            ((frame_text_width_pixels(frame) as f32) / frame.char_width.max(1.0))
                .floor()
                .max(1.0) as i64
        },
        |pending| pending.committed_cols,
    ))
}

fn gui_frame_height_parameter(frame: &crate::window::Frame) -> Value {
    // GNU `adjust_frame_size` clears `f->new_size_p = false` (src/frame.c:984),
    // so `Fframe_parameters` reports committed `FRAME_LINES` (src/frame.c:4135-4144)
    // while a resize request is still awaiting ConfigureNotify.
    Value::fixnum(frame.active_pending_gui_resize().map_or_else(
        || {
            ((frame_text_height_pixels(frame) as f32) / frame.char_height.max(1.0))
                .floor()
                .max(1.0) as i64
        },
        |pending| pending.committed_lines,
    ))
}

#[cfg(test)]
mod ns_appearance_tests {
    use super::*;
    use neomacs_display_protocol::NativeWindowAppearance;
    use std::cell::RefCell;
    use std::rc::Rc;

    struct RecordingAppearanceHost {
        appearances: Rc<RefCell<Vec<(FrameId, NativeWindowAppearance)>>>,
        transparents: Rc<RefCell<Vec<(FrameId, bool)>>>,
    }

    impl neovm_eval::emacs_core::eval::DisplayHost for RecordingAppearanceHost {
        fn realize_gui_frame(
            &mut self,
            _request: neovm_eval::emacs_core::eval::GuiFrameHostRequest,
        ) -> Result<(), String> {
            Ok(())
        }

        fn resize_gui_frame(
            &mut self,
            _request: neovm_eval::emacs_core::eval::GuiFrameHostRequest,
        ) -> Result<(), String> {
            Ok(())
        }

        fn set_gui_frame_appearance(
            &mut self,
            frame_id: FrameId,
            appearance: NativeWindowAppearance,
        ) -> Result<(), String> {
            self.appearances.borrow_mut().push((frame_id, appearance));
            Ok(())
        }

        fn set_gui_frame_transparent_titlebar(
            &mut self,
            frame_id: FrameId,
            transparent: bool,
        ) -> Result<(), String> {
            self.transparents.borrow_mut().push((frame_id, transparent));
            Ok(())
        }
    }

    #[test]
    fn native_window_appearance_from_value_matches_gnu_ns_set_appearance_1() {
        let mode = neovm_value::tagged::SymbolMode::Bare;
        assert_eq!(
            native_window_appearance_from_value(Value::symbol("dark"), mode),
            NativeWindowAppearance::Dark
        );
        assert_eq!(
            native_window_appearance_from_value(Value::symbol("light"), mode),
            NativeWindowAppearance::Light
        );
        assert_eq!(
            native_window_appearance_from_value(Value::NIL, mode),
            NativeWindowAppearance::System
        );
        assert_eq!(
            native_window_appearance_from_value(Value::symbol("unknown"), mode),
            NativeWindowAppearance::System
        );
        assert_eq!(
            native_window_appearance_from_value(Value::fixnum(1), mode),
            NativeWindowAppearance::System
        );
        // Uninterned symbols must NOT match `dark` or `light` (GNU uses EQ).
        let mut eval =
            neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
        let eval_mode = eval.symbol_mode();
        let uninterned_dark = eval
            .eval_str(r#"(make-symbol "dark")"#)
            .expect("make-symbol dark");
        let uninterned_light = eval
            .eval_str(r#"(make-symbol "light")"#)
            .expect("make-symbol light");
        assert_eq!(
            native_window_appearance_from_value(uninterned_dark, eval_mode),
            NativeWindowAppearance::System
        );
        assert_eq!(
            native_window_appearance_from_value(uninterned_light, eval_mode),
            NativeWindowAppearance::System
        );
    }

    #[test]
    fn modify_frame_parameters_dispatches_ns_appearance_and_transparent_titlebar() {
        let mut eval =
            neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
        let appearances = Rc::new(RefCell::new(Vec::new()));
        let transparents = Rc::new(RefCell::new(Vec::new()));
        eval.set_display_host(Box::new(RecordingAppearanceHost {
            appearances: Rc::clone(&appearances),
            transparents: Rc::clone(&transparents),
        }));

        let buf = eval.buffer_manager().current_buffer().unwrap().id();
        let fid = eval.frame_manager_mut().create_frame("gui", 800, 600, buf);
        if let Some(frame) = eval.frame_manager_mut().get_mut(fid) {
            frame.set_window_system(Some(Value::symbol("ns")));
        }

        let alist = Value::list(vec![
            Value::cons(Value::symbol("ns-appearance"), Value::symbol("dark")),
            Value::cons(Value::symbol("ns-transparent-titlebar"), Value::T),
        ]);
        builtin_modify_frame_parameters(&mut eval, &[Value::make_frame(fid.0), alist])
            .expect("modify-frame-parameters dark + t");

        assert_eq!(
            *appearances.borrow(),
            vec![(fid, NativeWindowAppearance::Dark)]
        );
        assert_eq!(*transparents.borrow(), vec![(fid, true)]);

        let alist_reset = Value::list(vec![
            Value::cons(Value::symbol("ns-appearance"), Value::NIL),
            Value::cons(Value::symbol("ns-transparent-titlebar"), Value::NIL),
        ]);
        builtin_modify_frame_parameters(&mut eval, &[Value::make_frame(fid.0), alist_reset])
            .expect("modify-frame-parameters nil + nil");

        assert_eq!(
            *appearances.borrow(),
            vec![
                (fid, NativeWindowAppearance::Dark),
                (fid, NativeWindowAppearance::System),
            ]
        );
        assert_eq!(*transparents.borrow(), vec![(fid, true), (fid, false)]);
    }

    #[test]
    fn tool_bar_position_top_only_policy_respects_global_and_buffer_local_text_quoting_style() {
        let mut eval = crate::test_utils::unit_context();

        assert!(
            ToolBarPositionPolicy::TopOnly
                .validate(&eval, Value::symbol("top"))
                .is_ok()
        );
        assert!(
            ToolBarPositionPolicy::Unrestricted
                .validate(&eval, Value::symbol("bottom"))
                .is_ok()
        );

        let extract_msg = |flow: Flow| -> String {
            match flow.into_kind() {
                neovm_value::error::FlowKind::Signal(sig) => {
                    assert_eq!(sig.symbol_name(), "error");
                    assert_eq!(sig.data.len(), 1);
                    sig.data
                        .first()
                        .and_then(|v| v.as_utf8_str())
                        .expect("error message string")
                        .to_string()
                }
                other => panic!("expected signal, got {other:?}"),
            }
        };

        // Uninterned `(make-symbol "top")` must be rejected just like GNU `EQ (arg, Qtop)`.
        let uninterned_top = eval
            .eval_str(r#"(make-symbol "top")"#)
            .expect("make-symbol top");
        assert!(
            ToolBarPositionPolicy::TopOnly
                .validate(&eval, uninterned_top)
                .is_err(),
            "uninterned top must fail under TopOnly (GNU EQ(arg, Qtop))"
        );

        // Default (`curve`): curved quotes.
        eval.set_variable("text-quoting-style", Value::NIL);
        let msg = extract_msg(
            ToolBarPositionPolicy::TopOnly
                .validate(&eval, Value::symbol("bottom"))
                .expect_err("bottom must fail under TopOnly"),
        );
        assert_eq!(msg, "Tool bar position must be \u{2018}top\u{2019}");

        // Global `straight`: straight single quotes.
        eval.set_variable("text-quoting-style", Value::symbol("straight"));
        let msg = extract_msg(
            ToolBarPositionPolicy::TopOnly
                .validate(&eval, Value::symbol("left"))
                .expect_err("left must fail under TopOnly"),
        );
        assert_eq!(msg, "Tool bar position must be 'top'");

        // Buffer-local `grave` overrides global `straight` (the exact bug #1196 fixed).
        eval.eval_str(
            "(progn (make-local-variable 'text-quoting-style) (setq text-quoting-style 'grave))",
        )
        .expect("make text-quoting-style buffer-local");
        let msg = extract_msg(
            ToolBarPositionPolicy::TopOnly
                .validate(&eval, Value::symbol("right"))
                .expect_err("right must fail under TopOnly"),
        );
        assert_eq!(msg, "Tool bar position must be `top'");

        // `CErrorMessage::with_string_arg` requotes only the template, leaving `%s` data verbatim.
        eval.eval_str("(setq text-quoting-style 'curve)")
            .expect("set buffer-local text-quoting-style to curve");
        let msg = extract_msg(eval.signal_c_error(
            neovm_value::errors::CErrorMessage::with_string_arg(
                "Font `%s' is not defined",
                "bad`font'name",
            ),
        ));
        assert_eq!(msg, "Font \u{2018}bad`font'name\u{2019} is not defined");
    }
}
