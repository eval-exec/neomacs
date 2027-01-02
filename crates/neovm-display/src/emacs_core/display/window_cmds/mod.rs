//! Window, frame, and display-related builtins for the Elisp VM.
//!
//! Bridges the `FrameManager` (in `crate::window`) to Elisp by exposing
//! builtins such as `selected-window`, `split-window-internal`,
//! `selected-frame`, etc.
//! Frames are represented as frame handles. Windows are represented as window
//! handles, while legacy integer designators are still accepted in resolver
//! paths for compatibility.

mod frame_minibuffer;
pub mod resize_planner;
mod split_request;
pub mod unshow;
mod window_cycle;
pub(crate) use frame_minibuffer::{
    FrameMinibuffer, hand_over_default_minibuffer_frame, register_default_minibuffer_frame,
    resolve_gui_frame_minibuffer, store_minibuffer_parameter,
};
pub(crate) use split_request::SiblingResize;

use crate::window::DisplayFrameExt;
use crate::window::DisplayFrameManagerCrateExt;
use crate::window::DisplayFrameManagerExt;
use crate::window::FreshWindowDisplay;
use crate::window::WindowChromeLine;
use crate::window::body::{WindowBodyAxis, WindowBodyCellSize, WindowBodyUnit};

use crate::window::{
    CombinationLimit, CursorTypeSymbol, DeleteResize, ForcedBodyRedisplay, FrameDeletion,
    FrameDeletionSelectionPolicy, FrameDivider, FrameFocusTracking, FrameFullscreen, FrameId,
    FrameManager, FrameParam, FrameParamKey, FrameVisibility, Rect, SelectedFrameAfterDeletion,
    SplitDirection, SplitPlacement, Window, WindowBufferDisplayDefaults, WindowFringeDefaults,
    WindowId, WindowMarginDefaults, WindowMargins, WindowScrollBarDefaults, window_first_child_id,
    window_next_sibling_id, window_parent_id, window_prev_sibling_id,
};
use neomacs_display_protocol::TransitionDirection;
use neovm_edit::buffer::{BufferId, BufferManager, EmacsBytePos, LispCharPos1};
use neovm_edit::emacs_core::display_metrics::{LineWrap, MotionEngine};
use neovm_eval::emacs_core::eval::data::minibuffer::MinibufferManager;
use neovm_eval::emacs_core::eval::data::minibuffer_entry::MinibufferManagerExt;
use neovm_value::error::LispCondition;
use neovm_value::error::{EvalResult, Flow, signal};
pub(crate) use neovm_value::error::{
    expect_args, expect_args_range, expect_fixnum, expect_max_args, expect_min_args,
};
use neovm_value::intern::{SymId, intern, resolve_sym};
use neovm_value::value::{Value, ValueKind, VecLikeType, list_to_vec};
use std::collections::HashSet;
use strum::{EnumString, IntoStaticStr};

pub(crate) mod live_geometry;
pub(crate) use live_geometry::window_body_width_pixels;
pub use live_geometry::window_scroll_bar_box_y_and_height;

use crate::emacs_core::xfaces::realization::XfacesRealizationContextExt;
use crate::window::display::{WindowDisplayContextExt, adjust_frame_glyph_matrices_in_state};

/// Commit GNU's desired-matrix allocation after an explicit frame adjustment.
/// Font openings alone leave this allocation unchanged until such a boundary.
#[doc(hidden)]
pub fn adjust_frame_glyph_matrices(ctx: &neovm_eval::emacs_core::eval::Context, frame_id: FrameId) {
    adjust_frame_glyph_matrices_in_state(ctx.frame_manager(), ctx.buffer_manager(), frame_id);
}

fn navigation_transition_direction(value: Value) -> Result<TransitionDirection, Flow> {
    value
        .as_bare_symbol_name()
        .and_then(|name| name.parse().ok())
        .ok_or_else(|| {
            signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("neomacs--transition-direction-p"), value],
            )
        })
}

fn lisp_char_pos_from_one_based_usize(pos: usize) -> LispCharPos1 {
    LispCharPos1::from_one_based_usize(pos)
}

// Moved down from the evaluator builtins (stage-4 K2 display): this is
// redisplay/window behaviour, not a Lisp-only entry.
#[doc(hidden)]
pub fn builtin_resize_mini_window_internal(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("resize-mini-window-internal", &args, 1)?;
    // GNU spells this `CHECK_LIVE_WINDOW (window)' (`src/window.c'): WINDOW is
    // REQUIRED, so nil is rejected rather than defaulted, and an internal or
    // deleted window signals `window-live-p'.  Testing `as_window_id' instead
    // accepted any window OBJECT and only failed later, when the live-only
    // frame lookup missed, with a plain `error "Window not found"' -- a
    // condition GNU never reaches.
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    let (fid, window_id) = crate::emacs_core::window_cmds::check_window_id_in_state(
        frames,
        &mut buffers,
        &args[0],
        neovm_eval::emacs_core::eval::data::window_state::WindowDomain::Live,
    )?;
    let frame = eval
        .frame_manager_mut()
        .get_mut(fid)
        .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
    if frame.minibuffer_window != Some(window_id) {
        return Err(signal(
            "error",
            vec![Value::string("Not a valid minibuffer window")],
        ));
    }

    let root_height = frame.root_window().bounds().height.max(0.0) as i64;
    let root_new = frame
        .root_window()
        .new_pixel()
        .ok_or_else(|| signal("error", vec![Value::string("Cannot resize mini window")]))?;
    let (mini_height, mini_new) = {
        let mini = frame.minibuffer_leaf.as_ref().ok_or_else(|| {
            signal(
                "error",
                vec![Value::string("Cannot resize a minibuffer-only frame")],
            )
        })?;
        (
            mini.bounds().height.max(0.0) as i64,
            mini.new_pixel()
                .ok_or_else(|| signal("error", vec![Value::string("Cannot resize mini window")]))?,
        )
    };

    let old_total = root_height.saturating_add(mini_height);
    let new_total = root_new.saturating_add(mini_new);
    if !crate::window::window_resize_check(
        frame.tree(),
        frame.tree().root_id(),
        neovm_value::display_vocab::SplitDirection::Vertical,
        neovm_edit::emacs_core::display_metrics::WindowBodyCellSize::new(
            frame.char_width,
            frame.char_height,
        ),
    ) || mini_new <= 0
        || old_total != new_total
    {
        return Err(signal(
            "error",
            vec![Value::string("Cannot resize mini window")],
        ));
    }

    let char_width = frame.char_width;
    let char_height = frame.char_height;
    let root = frame.tree().root_id();
    crate::window::window_resize_apply(frame.tree_mut(), root, false, char_width, char_height);
    let mini = frame
        .minibuffer_leaf
        .as_mut()
        .expect("minibuffer leaf validated before resize mutation");
    let bounds = *mini.bounds();
    mini.set_bounds(neovm_edit::emacs_core::display_metrics::Rect::new(
        bounds.x,
        bounds.y,
        bounds.width,
        mini_new as f32,
    ));
    mini.set_new_pixel(None);
    frame.recalculate_minibuffer_bounds();
    // The successful primitive is the common GNU resize_mini_window_apply
    // seam, including direct window.el calls outside preparatory redisplay.
    eval.gnu_publish_mini_geometry_changed(fid);
    Ok(Value::T)
}
// ---------------------------------------------------------------------------
// The new-size slots (GNU `src/window.c`)
//
// `window-new-pixel`, `window-new-total`, `window-new-normal` and their three
// setters all decode WINDOW with GNU's `decode_valid_window`: a nil or omitted
// WINDOW is the SELECTED window, an internal window is accepted, and anything
// else -- a deleted window included -- signals `window-valid-p`.  Resolving
// through the shared window decoder with the `window-valid-p` predicate *is*
// that contract; a private designator helper used to stand in for it, and
// because it had no nil arm a `(set-window-new-pixel nil SIZE)` silently
// discarded the write that `window.el`'s resize engine depends on.
// ---------------------------------------------------------------------------

/// Validate `split-window-internal`'s OLD argument the way GNU does.
///
/// `Fsplit_window_internal` opens with `decode_valid_window (old)`, so OLD is
/// a `window-valid-p` argument -- an INTERNAL window is accepted, a deleted
/// one is not -- and `CHECK_VALID_WINDOW` names `Qwindow_valid_p`
/// unconditionally (`src/window.h`), for a non-window designator just as much
/// as for a dead window.  Going through the shared decoder with
/// [`WindowDomain::Valid`] *is* that contract; a private helper used to stand
/// in for it and reported `windowp` for anything that was not a window
/// designator, a branch GNU's macro does not have.
///
/// It also fixes the check ORDER: GNU decodes OLD before it `CHECK_FIXNUM`s
/// PIXEL-SIZE, so a call with both arguments wrong must name the window.
pub(crate) fn validate_split_window_target(
    frames: &mut FrameManager,
    buffers: &mut neovm_edit::buffer::BufferManagerMut<'_>,
    window: &Value,
) -> Result<(), Flow> {
    resolve_window_id_with_pred_in_state(frames, buffers, Some(window), WindowDomain::Valid)
        .map(|_| ())
}

/// `(split-window-internal OLD PIXEL-SIZE SIDE NORMAL-SIZE &optional REFER)`
///
/// GNU `src/window.c::Fsplit_window_internal` honors all five
/// arguments. The fourth argument NORMAL-SIZE seeds the new
/// window's `normal_lines`/`normal_cols` slot so future
/// proportional resizes preserve the requested ratio. The fifth
/// argument REFER lets `set-window-configuration` revive a
/// previously-deleted window by id, restoring its parameters,
/// dedication, and history alists.
///
/// Window audit Critical 5 in `drafts/window-system-audit.md`:
/// neomacs accepts both arguments for arity compatibility but
/// drops them on the floor. NORMAL-SIZE is observable as soon as
/// audit Critical 7 lands the per-window normal-size fields; REFER
/// is observable when window.el's `display-buffer` falls back to
/// reviving a deleted window inside `set-window-configuration`.
///
/// Both fixes are deferred until the structural prereqs land
/// (per-window normal_lines/cols storage and a deleted-window
/// revival registry).
#[doc(hidden)]
pub fn builtin_split_window_internal(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args_range("split-window-internal", &args, 4, 5)?;
    // GNU checks OLD before PIXEL-SIZE (`src/window.c`):
    //
    //     struct window *o = decode_valid_window (old);
    //     ...
    //     CHECK_FIXNUM (pixel_size);
    //
    // so when both are wrong it names the window.  Validate OLD through the
    // same resolver the split itself uses, then require the size.
    //
    // PIXEL-SIZE is `CHECK_FIXNUM`ed unconditionally: it is a required
    // argument and `lisp/window.el`'s `split-window` computes a real
    // `new-pixel-size` before calling in.  Exempting nil accepted a call GNU
    // rejects, and let every in-tree caller omit a size without noticing.
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    validate_split_window_target(frames, &mut buffers, &args[0])?;
    let _ = expect_fixnum(&args[1])?;
    // SIDE is deliberately NOT type-checked.  GNU never validates it: it
    // reduces it to `horflag' and a before/after test, both plain `EQ'
    // comparisons against a closed set of symbols (`src/window.c'), so a
    // fixnum or a string SIDE is not an error -- it just means "below".
    // A `symbolp' check here rejected calls GNU accepts.

    // REFER is accepted for arity compatibility and ignored.  NORMAL-SIZE is
    // NOT ignored: GNU stages it as the new window's `new_normal'
    // (`src/window.c:5650') for `window_resize_apply' to commit, and
    // `lisp/window.el' relies on that to give the new window its proportional
    // share -- especially under `window-combination-resize', where every
    // sibling's fraction is restaged too.
    if let Some(refer) = args.get(4) {
        let _ = refer;
    }
    // GNU `Fsplit_window_internal` reads the dynamic variable
    // `window-combination-limit' to decide whether to interpose a new parent
    // window (`src/window.c:5426').  Only the symbol `t' forces one; `lisp/window.el'
    // binds it to t for, among others, a split whose target has a side-window
    // sibling, which is what keeps a frame's main area in its own combination.
    let combination_limit = crate::window::CombinationLimit::from_is_t(
        neovm_eval::emacs_core::builtins::misc_eval::dynamic_or_global_symbol_value(
            eval,
            "window-combination-limit",
        )
        .is_some_and(|value| value.is_t()),
    );
    let sibling_resize = SiblingResize::from(
        neovm_eval::emacs_core::builtins::misc_eval::dynamic_or_global_symbol_value(
            eval,
            "window-combination-resize",
        )
        .unwrap_or(Value::NIL),
    );
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    let result = split_window_internal_impl_in_state_with_normal(
        frames,
        &mut buffers,
        args[0],
        args[1],
        args[2],
        args[3],
        combination_limit,
        sibling_resize,
    )?;
    // GNU adjusts after the staged split sizes and before set_window_buffer's
    // eager scroll hook; this allocation does not depend on hook policy.
    if let Some(window) = result.as_window_id().map(crate::window::WindowId)
        && let Some(frame) = eval.frame_manager().find_window_frame_id(window)
    {
        adjust_frame_glyph_matrices(eval, frame);
    }
    if let Some(window) = result.as_window_id().map(crate::window::WindowId)
        && let Some(frame) = eval.frame_manager().find_window_frame_id(window)
    {
        // No arbitrary Lisp occurs between the structural commit above and
        // these publications. GNU has FRAME_WINDOW_CHANGE already set by
        // window_resize_apply before set_window_buffer's eager scroll hook.
        eval.gnu_mark_frame_redisplay(frame);
        eval.gnu_mark_frame_window_change(frame);
        eval.gnu_mark_window_mode_line(window);
        super::xdisp::run_window_scroll_functions_for_window(eval, result)?;
    }
    // GNU does NOT run `window-configuration-change-hook' eagerly from
    // `split-window-internal'.  It is deferred to `run_window_change_functions'
    // during redisplay (window.c:4308-4312); neomacs mirrors this in
    // `run_redisplay_window_change_hooks'.  Firing it here diverged from GNU in
    // batch (no redisplay), where the hook must not run.
    Ok(result)
}

/// GNU's `decode_live_window` (`src/window.c`): nil is the SELECTED window and
/// everything else must be a LIVE window -- an internal window, a deleted
/// window, a frame and a symbol are all rejected against `window-live-p`.
///
/// This exists as its own decoder rather than going through
/// `validate_optional_window_designator_in_state`, whose `predicate` argument
/// only chooses the error TEXT: its check is `find_window`, which matches any
/// node of the window tree, so asking it for `window-live-p` still accepts an
/// internal window and merely misreports the reason when it fails.
pub(crate) fn decode_live_window_id(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    arg: Option<&Value>,
) -> Result<WindowId, Flow> {
    resolve_window_id_with_pred(eval, arg, WindowDomain::Live).map(|(_frame, window)| window)
}

fn decode_valid_window_id(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    arg: Option<&Value>,
) -> Result<WindowId, Flow> {
    resolve_window_id_with_pred(eval, arg, WindowDomain::Valid).map(|(_frame, window)| window)
}

// ---------------------------------------------------------------------------
// The old-size slots (GNU `src/window.c`)
//
// These used to live in `builtins/stubs.rs` behind `expect_window_live_or_nil`
// / `expect_window_valid_or_nil`, two helpers that differ from each other only
// in the predicate they name -- both merely tag-test `is_window()`.  A helper
// holding no `FrameManager` cannot tell a live window from an internal or a
// deleted one, so all of them accepted every window object and returned a
// value where GNU signals.  Taking `eval` is what makes the check possible;
// the domain then picks both the lookup and the predicate.
//
// The values are still placeholders (`0` / nil) -- see the note on
// `window-lines-pixel-dimensions` below.  What is fixed here is the DECODE.
// ---------------------------------------------------------------------------

/// `(coordinates-in-window-p COORDINATES WINDOW)` -- GNU `src/window.c`
/// (`Fcoordinates_in_window_p` over `coordinates_in_window`).
///
/// COORDINATES are FRAME-relative: the docstring says "distances measured in
/// characters from the upper-left corner of the frame".  The answer is
/// window-relative for the text area, and a SYMBOL naming the part otherwise:
///
///     case ON_TEXT:
///       x -= window_box_left (w, TEXT_AREA);
///       y -= WINDOW_TOP_EDGE_Y (w);
///       return Fcons (...);
///     case ON_MODE_LINE:       return Qmode_line;
///     case ON_VERTICAL_BORDER: return Qvertical_line;
///     case ON_HEADER_LINE:     return Qheader_line;
///     case ON_TAB_LINE:        return Qtab_line;
///
/// This used to test the input against the window's SIZE -- reading it as
/// window-relative -- and return the input cons unchanged, so it answered for
/// the wrong region in every window not at the frame origin, and never named a
/// part at all.
///
/// The parts GNU distinguishes that are NOT modelled here are the ones with no
/// char-cell existence: fringes, margins, scroll bars and dividers.  On a
/// char-cell frame those have zero extent, so the classification below is
/// complete for one; on a GUI frame it is not, and that is the remaining gap.
#[doc(hidden)]
pub fn builtin_coordinates_in_window_p(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("coordinates-in-window-p", &args, 2)?;
    // GNU decodes WINDOW before it `CHECK_CONS`es COORDINATES.
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    let _ = ensure_selected_frame_id_in_state(frames, &mut buffers);
    let live = decode_live_window_in_state(frames, &mut buffers, args.get(1))?;

    if !args[0].is_cons() {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("consp"), args[0]],
        ));
    }
    let number = |value: Value| -> Result<f64, Flow> {
        match value.kind() {
            ValueKind::Fixnum(n) => Ok(n as f64),
            ValueKind::Float => Ok(value.xfloat()),
            _ => Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("numberp"), value],
            )),
        }
    };
    let x = number(args[0].cons_car())?;
    let y = number(args[0].cons_cdr())?;

    // A live window is a valid one; widening is the allowed direction.
    let window: ValidWindow = live.into();
    // GNU works this out in PIXELS.  It converts COORDINATES from canonical
    // character units with `FRAME_PIXEL_X_FROM_CANON_X` /
    // `FRAME_PIXEL_Y_FROM_CANON_Y` and compares against `WINDOW_LEFT_EDGE_X` /
    // `WINDOW_TOP_EDGE_Y`, which are the internal border plus the window's
    // PIXEL edge (`src/window.h:758,797`) -- `pixel_top`, not `top_line`.
    //
    // The two are not the same origin: the frame's top margin sits above the
    // pixel origin but is counted in character rows, so after a split the
    // upper window has `top_line` 1 and `pixel_top` 0.  Measuring from
    // `top_line`, as this did, shifted every answer down one row -- `(0 . 0)`
    // reported nil and `(0 . 11)` reported text where GNU says `mode-line`.
    //
    // Pixels also settle the chrome comparisons below, which come from
    // `chrome_height_pixels` and were being compared against a character-unit
    // `y`: that agrees only while a character cell is one pixel tall, which is
    // true on a terminal and false on a GUI frame.
    let (char_width, char_height) = frames
        .get(window.frame())
        .map(|frame| {
            (
                frame.char_width.max(1.0) as f64,
                frame.char_height.max(1.0) as f64,
            )
        })
        .unwrap_or((1.0, 1.0));
    let w = get_window(frames, window)?;
    let bounds = *w.bounds();
    let (left, top) = (bounds.x as f64, bounds.y as f64);
    let (width, height) = (bounds.width as f64, bounds.height as f64);
    let x = x * char_width;
    let y = y * char_height;

    // ON_NOTHING: outside the window's frame-relative box.
    if x < left || x >= left + width || y < top || y >= top + height {
        return Ok(Value::NIL);
    }

    let chrome = |line| {
        live_geometry::chrome_height_pixels(frames, &buffers, window.frame(), window.window(), line)
    };
    let mode_line = chrome(WindowChromeLine::ModeLine)? as f64;
    let tab_line = chrome(WindowChromeLine::TabLine)? as f64;
    let header_line = chrome(WindowChromeLine::HeaderLine)? as f64;

    // GNU orders these mode-line, then tab-line, then header-line.
    if mode_line > 0.0 && y >= top + height - mode_line {
        return Ok(Value::symbol("mode-line"));
    }
    if tab_line > 0.0 && y < top + tab_line {
        return Ok(Value::symbol("tab-line"));
    }
    if header_line > 0.0 && y < top + tab_line + header_line {
        return Ok(Value::symbol("header-line"));
    }
    // ON_VERTICAL_BORDER: the last column of a window that is not rightmost.
    if let Some(frame) = frames.get(window.frame())
        && !window_is_rightmost(frame, window.window())
        && x >= left + width - char_width
    {
        return Ok(Value::symbol("vertical-line"));
    }

    // ON_TEXT.  GNU returns canonical char units, which on a char-cell frame
    // are whole characters whatever the input was -- `(5.5 . 3.0)` answers
    // `(5 . 3)`.
    Ok(Value::cons(
        Value::fixnum(((x - left) / char_width) as i64),
        Value::fixnum(((y - top) / char_height) as i64),
    ))
}

/// `(window-old-body-pixel-width &optional WINDOW)`; GNU `decode_live_window`.
#[doc(hidden)]
pub fn builtin_window_old_body_pixel_width(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("window-old-body-pixel-width", &args, 1)?;
    let _ = decode_live_window_id(eval, args.first())?;
    Ok(Value::fixnum(0))
}

/// `(window-old-body-pixel-height &optional WINDOW)`; GNU `decode_live_window`.
#[doc(hidden)]
pub fn builtin_window_old_body_pixel_height(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("window-old-body-pixel-height", &args, 1)?;
    let _ = decode_live_window_id(eval, args.first())?;
    Ok(Value::fixnum(0))
}

/// `(window-old-pixel-width &optional WINDOW)`; GNU `decode_valid_window`, so
/// an INTERNAL window is accepted here where the body-pixel pair rejects it.
#[doc(hidden)]
pub fn builtin_window_old_pixel_width(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("window-old-pixel-width", &args, 1)?;
    let _ = decode_valid_window_id(eval, args.first())?;
    Ok(Value::fixnum(0))
}

/// `(window-old-pixel-height &optional WINDOW)`; GNU `decode_valid_window`.
#[doc(hidden)]
pub fn builtin_window_old_pixel_height(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("window-old-pixel-height", &args, 1)?;
    let _ = decode_valid_window_id(eval, args.first())?;
    Ok(Value::fixnum(0))
}

/// `(window-lines-pixel-dimensions &optional WINDOW FIRST LAST BODY INVERSE LEFT)`
/// -- GNU `Fwindow_lines_pixel_dimensions` (src/window.c:2159), over the rows
/// of the window's last redisplay.
///
/// The value is a list of `(X . Y)` conses, one per row, in row order:
///
///   * `X` is the pixel x of the row's right edge -- GNU's `row->pixel_width`,
///     which is `row->x` plus every glyph advance plus the one-cell space
///     `append_space_for_newline` leaves at the end of a line for the cursor
///     (src/xdisp.c:24142, summed by `compute_line_metrics`,
///     src/xdisp.c:24071).  INVERSE reports the distance from that edge back
///     to the window's right edge instead, which is what measuring the empty
///     space beside the text wants.
///   * `Y` is the row's BOTTOM edge, `row->y + row->height`, minus the tab-
///     and header-line heights when BODY is non-nil.
///   * LEFT switches from the whole row to its LEFTMOST glyph, for
///     right-to-left buffers.
///
/// BODY also moves both boundaries: the first row becomes the window's first
/// text row (past the tab and header lines), and `max_y` becomes the text
/// area's bottom rather than the whole window's.
///
/// Rows are reported while `row->y + row->height < max_y`, in the matrix's own
/// order.  A window with no current matrix -- batch, a pseudo window, or one
/// whose redisplay has not run since the last change -- gives nil, GNU's "no
/// information available".
#[doc(hidden)]
pub fn builtin_window_lines_pixel_dimensions(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args_range("window-lines-pixel-dimensions", &args, 0, 6)?;
    // GNU decodes WINDOW before it looks at any other argument, so a dead or
    // internal window signals here whatever the rest of the call says.
    let window_id = decode_live_window_id(eval, args.first())?;
    let body = args.get(3).is_some_and(|value| value.is_truthy());
    let inverse = args.get(4).is_some_and(|value| value.is_truthy());
    let left = args.get(5).is_some_and(|value| value.is_truthy());

    // GNU: `if (noninteractive || w->pseudo_window_p) return Qnil;`
    if eval.noninteractive() {
        return Ok(Value::NIL);
    }
    let Some((fid, buffer_id)) = eval
        .frame_manager()
        .find_window_frame_id(window_id)
        .and_then(|fid| {
            let buffer_id = eval
                .frame_manager()
                .get(fid)?
                .find_window(window_id)?
                .buffer_id()?;
            Some((fid, buffer_id))
        })
    else {
        return Ok(Value::NIL);
    };

    // GNU bails when `!w->window_end_valid || windows_or_buffers_changed ||
    // b->clip_changed || b->prevent_redisplay_optimizations_p ||
    // window_outdated (w)` -- redisplay has not run since the last change.
    // This gate reads acceptance accuracy, not the original row-reuse token.
    let Some(snapshot) = eval.gnu_current_matrix_snapshot(fid, window_id, buffer_id) else {
        return Ok(Value::NIL);
    };
    let Some(frame) = eval.frame_manager().get(fid) else {
        return Ok(Value::NIL);
    };
    let Some(window) = frame.find_window(window_id).cloned() else {
        return Ok(Value::NIL);
    };
    let char_width = frame.char_width.max(1.0).round() as i64;
    let window_pixel_width = window_width_pixels(&window);
    let window_pixel_height = window_height_pixels(&window);
    let body_width = window_body_width_pixels(&eval.frame_manager(), fid, &window);
    // GNU's `window_width`: the whole window, or -- under BODY -- the body
    // width in pixels that INVERSE measures back from.
    let reference_width = if body { body_width } else { window_pixel_width };
    // `window_text_bottom_y (w)`: the top of the mode line.
    let text_bottom = window_pixel_height.saturating_sub(snapshot.mode_line_height.max(0));
    let max_y = if body {
        text_bottom
    } else {
        window_pixel_height
    };
    // GNU's `subtract`: what the returned y is expressed relative to.
    let subtract = if body {
        snapshot.top_chrome_height().max(0)
    } else {
        0
    };

    let mut rows: Vec<crate::window::DisplayRowSnapshot> = snapshot
        .rows
        .iter()
        .filter(|row| row.height > 0 || row.end_x != row.start_x)
        .cloned()
        .collect();
    rows.sort_by(|a, b| a.row.cmp(&b.row));

    let top_chrome_rows = snapshot.top_chrome_rows().max(0);
    let default_first = if body {
        rows.iter()
            .position(|row| row.row >= top_chrome_rows)
            .unwrap_or(0)
    } else {
        0
    };
    let default_last = rows.len().saturating_sub(1);
    // GNU's `check_integer_range (first, 0, matrix->nrows)` admits the
    // one-past-the-end index its default LAST uses.
    let index_range = 0..=rows.len() as i64;
    let start = match args.get(1) {
        Some(value) if !value.is_nil() => check_row_index(value, index_range.clone())?,
        _ => default_first,
    };
    let end = match args.get(2) {
        Some(value) if !value.is_nil() => check_row_index(value, index_range)?,
        _ => default_last,
    };

    let mut out = Vec::new();
    for row in rows
        .iter()
        .skip(start)
        .take(end.saturating_sub(start).saturating_add(1))
    {
        // GNU: `while (row <= end_row && row->enabled_p && row->y +
        // row->height < max_y)`.
        if row.y.saturating_add(row.height) >= max_y {
            break;
        }
        let width = row_pixel_width(row, char_width, body_width);
        let leftmost = if left {
            leftmost_glyph_width(snapshot, row, char_width)
        } else {
            width
        };
        let x = match (left, inverse) {
            (false, false) => width,
            (false, true) => reference_width.saturating_sub(width),
            (true, false) => reference_width.saturating_sub(leftmost),
            (true, true) => leftmost,
        };
        out.push(Value::cons(
            Value::fixnum(x),
            Value::fixnum(row.y.saturating_add(row.height).saturating_sub(subtract)),
        ));
    }
    Ok(Value::list(out))
}

/// GNU's `row->pixel_width`, reconstructed from the row Neomacs rendered.
///
/// A [`crate::window::DisplayRowSnapshot`] publishes the pen at each end of the
/// row (`start_x` / `end_x`), so `end_x - start_x` is the width of the glyphs it
/// drew -- GNU's `row->x + sum (glyphs[i].pixel_width)` without the end-of-line
/// space.  GNU's display engine adds that space unconditionally
/// (`append_space_for_newline`, src/xdisp.c:24142, summed by
/// `compute_line_metrics`, src/xdisp.c:24071), which is why a row of two
/// characters measures 27 and not 18 in a 9-pixel cell.
///
/// The cell is added here only when the row has one to give: it must have
/// stopped short of the body's right edge (a row that reaches the edge was
/// continued or truncated, and a truncated row produces no glyph at all) and
/// must not carry a truncated tail.  Neomacs really draws that cell -- the
/// `cursor_col` of a row whose point is at end of line is the column past its
/// last glyph -- so this reports a cell Neomacs has, not one only GNU has.
fn row_pixel_width(
    row: &crate::window::DisplayRowSnapshot,
    char_width: i64,
    body_width: i64,
) -> i64 {
    let used = row.end_x.saturating_sub(row.start_x).max(0);
    if used >= body_width || row.truncated_end_buffer_pos.is_some() {
        return used;
    }
    used.saturating_add(char_width)
}

/// Width of the row's LEFTMOST glyph, for LEFT.
///
/// GNU reads `row->glyphs[TEXT_AREA][0].pixel_width` -- one glyph, not the
/// row.  A Neomacs row publishes each visible span as a
/// [`crate::window::DisplayPointSnapshot`], so the leftmost span's own width is
/// that glyph's advance.  A row with no published span (an empty line) falls
/// back to one character cell, which is the space GNU's engine appends there.
fn leftmost_glyph_width(
    snapshot: &crate::window::WindowDisplaySnapshot,
    row: &crate::window::DisplayRowSnapshot,
    char_width: i64,
) -> i64 {
    snapshot
        .iter_row_points(row.row)
        .filter(|point| point.width > 0)
        .min_by_key(|point| point.x)
        .map(|point| point.width)
        .unwrap_or(char_width)
}

fn check_row_index(value: &Value, range: std::ops::RangeInclusive<i64>) -> Result<usize, Flow> {
    let Some(index) = value.as_int() else {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("integerp"), *value],
        ));
    };
    if !range.contains(&index) {
        // GNU's `check_integer_range`.
        return Err(signal(
            LispCondition::ArgsOutOfRange,
            vec![
                Value::fixnum(index),
                Value::fixnum(*range.start()),
                Value::fixnum(*range.end()),
            ],
        ));
    }
    Ok(index as usize)
}

/// `(window-new-pixel &optional WINDOW)` -> WINDOW's pending pixel size.
#[doc(hidden)]
pub fn builtin_window_new_pixel(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("window-new-pixel", &args, 1)?;
    let window = decode_valid_window_id(eval, args.first())?;
    Ok(Value::fixnum(
        eval.frame_manager().window_new_pixel(window).unwrap_or(0),
    ))
}

/// `(window-new-total &optional WINDOW)` -> WINDOW's pending total size.
#[doc(hidden)]
pub fn builtin_window_new_total(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("window-new-total", &args, 1)?;
    let window = decode_valid_window_id(eval, args.first())?;
    Ok(Value::fixnum(
        eval.frame_manager().window_new_total(window).unwrap_or(0),
    ))
}

/// `(window-new-normal &optional WINDOW)` -> WINDOW's pending normal size.
#[doc(hidden)]
pub fn builtin_window_new_normal(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("window-new-normal", &args, 1)?;
    let window = decode_valid_window_id(eval, args.first())?;
    Ok(eval.frame_manager().window_new_normal(window))
}

/// `(set-window-new-pixel WINDOW SIZE &optional ADD)` -> the stored size.
///
/// GNU decodes WINDOW before it range-checks SIZE, and returns the slot rather
/// than the argument, so an ADD sum is what comes back.
#[doc(hidden)]
pub fn builtin_set_window_new_pixel(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_min_args("set-window-new-pixel", &args, 2)?;
    expect_max_args("set-window-new-pixel", &args, 3)?;
    let window = decode_valid_window_id(eval, args.first())?;
    let add = args.get(2).is_some_and(|value| value.is_truthy());
    let operation = if add {
        crate::window::WindowPixelOperation::Add(
            neovm_value::tagged::value::Fixnum::try_from(
                eval.frame_manager().window_new_pixel(window).unwrap_or(0),
            )
            .map_err(|error| match error {
                neovm_value::tagged::value::FixnumRangeError::OutOfRange(_) => {
                    signal(LispCondition::OverflowError, vec![])
                }
            })?,
        )
    } else {
        crate::window::WindowPixelOperation::Set
    };
    let (size_min, size_max) = operation.bounds();
    if !args[1].is_integer() {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("integerp"), args[1]],
        ));
    }
    let integer = args[1].as_fixnum().or_else(|| {
        args[1]
            .as_bignum()
            .and_then(|integer| i64::try_from(integer).ok())
    });
    let out_of_range = || {
        signal(
            LispCondition::ArgsOutOfRange,
            vec![
                args[1],
                Value::make_int(size_min),
                Value::make_int(size_max),
            ],
        )
    };
    let integer = integer.ok_or_else(out_of_range)?;
    let size = crate::window::WindowPixelStage::try_from((integer, operation)).map_err(
        |error| match error {
            crate::window::WindowSizeError::OutOfRange => out_of_range(),
        },
    )?;
    Ok(Value::from_fixnum(
        eval.frame_manager_mut()
            .set_window_new_pixel(window, size)
            .into(),
    ))
}

/// `(set-window-new-total WINDOW SIZE &optional ADD)` -> the stored size.
#[doc(hidden)]
pub fn builtin_set_window_new_total(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_min_args("set-window-new-total", &args, 2)?;
    expect_max_args("set-window-new-total", &args, 3)?;
    let window = decode_valid_window_id(eval, args.first())?;
    let size =
        crate::window::WindowTotal::try_from(expect_fixnum(&args[1])?).map_err(
            |error| match error {
                neovm_value::tagged::value::FixnumRangeError::OutOfRange(_) => {
                    signal(LispCondition::OverflowError, vec![])
                }
            },
        )?;
    let update = if args.get(2).is_some_and(|value| value.is_truthy()) {
        crate::window::NewTotalUpdate::Add
    } else {
        crate::window::NewTotalUpdate::Replace
    };
    let stored = eval
        .frame_manager_mut()
        .set_window_new_total(window, size, update)
        .map_err(|error| match error {
            neovm_value::tagged::value::FixnumRangeError::OutOfRange(_) => {
                signal(LispCondition::OverflowError, vec![])
            }
        })?;
    Ok(Value::from_fixnum(stored.into()))
}

/// `(set-window-new-normal WINDOW &optional SIZE)` -> SIZE.
///
/// GNU returns the argument here, not the slot.
#[doc(hidden)]
pub fn builtin_set_window_new_normal(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_min_args("set-window-new-normal", &args, 1)?;
    expect_max_args("set-window-new-normal", &args, 2)?;
    let window = decode_valid_window_id(eval, args.first())?;
    let size = args.get(1).copied().unwrap_or(Value::NIL);
    eval.frame_manager_mut().set_window_new_normal(window, size);
    Ok(size)
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Extract an integer from a Value.
pub(crate) fn expect_int(value: &Value) -> Result<i64, Flow> {
    match value.kind() {
        ValueKind::Fixnum(n) => Ok(n),
        _other => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("integerp"), *value],
        )),
    }
}

/// Extract a numeric value from a Value.
fn expect_number(value: &Value) -> Result<f64, Flow> {
    match value.kind() {
        ValueKind::Fixnum(n) => Ok(n as f64),
        ValueKind::Float => Ok(value.xfloat()),
        _ => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("numberp"), *value],
        )),
    }
}

fn expect_buffer_name_string(value: &Value) -> Result<String, Flow> {
    value
        .as_lisp_string()
        .map(|ls| neovm_value::emacs_char::to_utf8_lossy(ls.as_bytes()))
        .ok_or_else(|| {
            signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("stringp"), *value],
            )
        })
}

/// Decode the optional Lisp unit argument accepted by `window-body-*`.
///
/// This deliberately mirrors GNU `window_body_unit_from_symbol`: `nil` means
/// canonical frame cells, the exact symbol `remap` means buffer-remapped
/// default-face cells, and every other non-nil value means pixels.
fn window_body_unit_from_lisp(value: Option<&Value>) -> WindowBodyUnit {
    match value {
        None => WindowBodyUnit::CanonicalChars,
        Some(value) if value.is_nil() => WindowBodyUnit::CanonicalChars,
        Some(value) if value.is_bare_symbol_named("remap") => WindowBodyUnit::RemappedChars,
        Some(_) => WindowBodyUnit::Pixels,
    }
}

fn find_buffer_by_name_arg(
    buffers: &BufferManager,
    value: &Value,
) -> Result<Option<BufferId>, Flow> {
    let name = expect_buffer_name_string(value)?;
    Ok(buffers.find_buffer_by_name(&name))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, EnumString)]
#[strum(serialize_all = "kebab-case")]
enum AllFramesSymbol {
    Visible,
}

impl AllFramesSymbol {
    fn from_lisp_value(value: Value) -> Option<Self> {
        value.as_bare_symbol_name()?.parse().ok()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum AllFramesScope {
    BaseFrame,
    AllFrames,
    VisibleFrames,
    VisibleOrIconifiedFrames,
    SpecificFrame(FrameId),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, EnumString, IntoStaticStr)]
#[strum(serialize_all = "kebab-case")]
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
pub(crate) enum SplitWindowSide {
    Above,
    Below,
    Left,
    Right,
}

impl SplitWindowSide {
    /// GNU's SIDE decode (`Fsplit_window_internal', `src/window.c') is TOTAL:
    /// it never validates the argument, it just reduces it to two booleans
    /// over a closed set of symbols --
    ///
    ///     bool horflag = EQ (side, Qt) || EQ (side, Qleft) || EQ (side, Qright);
    ///     ...
    ///     if (EQ (side, Qabove) || EQ (side, Qleft))   /* insert before OLD */
    ///
    /// -- so every Lisp value names a side, and anything the grammar does not
    /// recognise (a fixnum, a string, `below', an unrelated symbol) is
    /// horizontal=false, before=false, i.e. `below'.  These four variants are
    /// exactly the product of GNU's two bools, which is why this can return
    /// `Self' rather than `Option<Self>': an `Option' here would invent a
    /// failure mode GNU does not have, and that invented `None' is precisely
    /// what a spurious `symbolp' type-check on SIDE was once built on.
    pub(crate) fn from_side_argument(value: &Value) -> Self {
        if value.is_t() {
            return Self::Right;
        }
        value
            .as_bare_symbol_name()
            .and_then(|name| name.parse().ok())
            .unwrap_or(Self::Below)
    }

    pub(crate) fn is_horizontal(self) -> bool {
        matches!(self, Self::Left | Self::Right)
    }

    #[cfg(test)]
    pub(crate) fn name(self) -> &'static str {
        self.into()
    }
}

fn decode_all_frames_scope(
    frames: &FrameManager,
    value: Option<Value>,
) -> Result<AllFramesScope, Flow> {
    let Some(value) = value else {
        return Ok(AllFramesScope::BaseFrame);
    };
    if value.is_nil() {
        return Ok(AllFramesScope::BaseFrame);
    }
    if value == Value::T {
        return Ok(AllFramesScope::AllFrames);
    }
    if AllFramesSymbol::from_lisp_value(value) == Some(AllFramesSymbol::Visible) {
        return Ok(AllFramesScope::VisibleFrames);
    }
    if value.as_fixnum() == Some(0) {
        return Ok(AllFramesScope::VisibleOrIconifiedFrames);
    }
    if let Some(raw_id) = value.as_frame_id() {
        let frame_id = FrameId(raw_id);
        if frames.get(frame_id).is_none() {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("frame-live-p"), value],
            ));
        }
        return Ok(AllFramesScope::SpecificFrame(frame_id));
    }
    Ok(AllFramesScope::BaseFrame)
}

fn frame_ids_for_all_frames_scope(
    frames: &FrameManager,
    base_fid: FrameId,
    scope: AllFramesScope,
) -> Vec<FrameId> {
    let mut ids = match scope {
        AllFramesScope::BaseFrame => vec![base_fid],
        AllFramesScope::AllFrames => frames.frame_list(),
        AllFramesScope::VisibleFrames => frames
            .frame_list()
            .into_iter()
            .filter(|frame_id| {
                frames
                    .get(*frame_id)
                    .is_some_and(|frame| frame.visibility.is_visible())
            })
            .collect(),
        AllFramesScope::VisibleOrIconifiedFrames => frames
            .frame_list()
            .into_iter()
            .filter(|frame_id| {
                frames
                    .get(*frame_id)
                    .is_some_and(|frame| frame.visibility.is_visible_or_iconified())
            })
            .collect(),
        AllFramesScope::SpecificFrame(frame_id) => vec![frame_id],
    };
    ids.sort_by_key(|frame_id| frame_id.0);
    if let Some(start_pos) = ids.iter().position(|frame_id| *frame_id == base_fid) {
        ids.rotate_left(start_pos);
    }
    ids
}

#[derive(Clone, Debug)]
enum IntegerOrMarkerArg {
    Int(i64),
    Marker { raw: Value, position: Option<i64> },
}

fn parse_integer_or_marker_arg(value: &Value) -> Result<IntegerOrMarkerArg, Flow> {
    match value.kind() {
        ValueKind::Fixnum(n) => Ok(IntegerOrMarkerArg::Int(n)),
        _ if value.is_marker() => {
            let position = neovm_edit::emacs_core::marker::marker_logical_fields(value)
                .and_then(|(_, position, _)| position.map(|pos| pos.as_i64()));
            Ok(IntegerOrMarkerArg::Marker {
                raw: *value,
                position,
            })
        }
        _ => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("integer-or-marker-p"), *value],
        )),
    }
}

fn clamped_window_position_in_state(
    frames: &FrameManager,
    buffers: &BufferManager,
    fid: FrameId,
    wid: WindowId,
    pos: i64,
) -> Option<LispCharPos1> {
    if pos <= 0 {
        return None;
    }
    let requested = pos as usize;
    let Some(Window::Leaf { buffer_id, .. }) =
        frames.get(fid).and_then(|frame| frame.find_window(wid))
    else {
        return Some(LispCharPos1::from_one_based_usize(requested));
    };
    let buffer_end = buffers
        .get(*buffer_id)
        .map(|buf| buf.total_char_len().get().saturating_add(1))
        .unwrap_or(requested);
    Some(LispCharPos1::from_one_based_usize(
        requested.min(buffer_end.max(1)),
    ))
}

/// Extract a number-or-marker argument as f64.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn expect_number_or_marker(value: &Value) -> Result<f64, Flow> {
    match value.kind() {
        ValueKind::Fixnum(n) => Ok(n as f64),
        ValueKind::Float => Ok(value.xfloat()),
        _ => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("number-or-marker-p"), *value],
        )),
    }
}

fn buffer_local_value(buffers: &BufferManager, buffer_id: BufferId, name: &str) -> Value {
    buffers
        .get(buffer_id)
        .and_then(|buffer| buffer.buffer_local_value(name))
        .unwrap_or(Value::NIL)
}

#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
fn window_value(wid: WindowId) -> Value {
    Value::make_window(wid.0)
}

/// GNU's two frame-argument domains, as a closed set.
///
/// The frame decoders differ only in whether a dead frame is admitted, and --
/// like the window ones -- each fixes the predicate its rejection reports.
#[doc(hidden)]
pub use neovm_value::display_vocab::FrameDomain;

pub(crate) use neovm_eval::emacs_core::eval::data::window_state::WindowDomain;

/// Frame lookup stays with the window tree; the domain itself is plain data.
pub(crate) trait WindowDomainFrameOf {
    fn frame_of(self, frames: &FrameManager, window: WindowId) -> Option<FrameId>;
}

impl WindowDomainFrameOf for WindowDomain {
    fn frame_of(self, frames: &FrameManager, window: WindowId) -> Option<FrameId> {
        match self {
            Self::Live => frames.find_window_frame_id(window),
            Self::Valid => frames.find_valid_window_frame_id(window),
            Self::Any => frames.any_window_frame_id(window),
        }
    }
}

fn resolve_window_frame_id_for_pred(
    frames: &FrameManager,
    wid: WindowId,
    pred: WindowDomain,
) -> Option<FrameId> {
    pred.frame_of(frames, wid)
}

/// GNU has no integer windows.  A window is a `Lisp_Window` pseudovector and
/// `WINDOWP` is a tag test (`src/window.h`), so no fixnum can ever name one.
/// Accepting `Fixnum(n) => WindowId(n)` here made every predicate and decoder
/// built on this function accept a raw integer -- and since ids start at 1,
/// small integers named REAL windows: `(windowp 1)` was `t` and
/// `(window-buffer 1)` handed back a live buffer.
pub(crate) fn window_id_from_designator(value: &Value) -> Option<WindowId> {
    match value.kind() {
        ValueKind::Veclike(VecLikeType::Window) => Some(WindowId(value.as_window_id().unwrap())),
        _ => None,
    }
}

/// Resolve an optional window designator.
///
/// - nil/omitted => selected window of selected frame
/// - non-nil invalid designator => `(wrong-type-argument PRED VALUE)`
fn resolve_window_id_with_pred(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    arg: Option<&Value>,
    pred: WindowDomain,
) -> Result<(FrameId, WindowId), Flow> {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    resolve_window_id_with_pred_in_state(frames, &mut buffers, arg, pred)
}

fn resolve_window_id_with_pred_in_state(
    frames: &mut FrameManager,
    buffers: &mut neovm_edit::buffer::BufferManagerMut<'_>,
    arg: Option<&Value>,
    pred: WindowDomain,
) -> Result<(FrameId, WindowId), Flow> {
    if arg.is_none_or(|v| v.is_nil()) {
        let frame_id = ensure_selected_frame_id_in_state(frames, buffers);
        let frame = frames
            .get(frame_id)
            .ok_or_else(|| signal("error", vec![Value::string("No selected frame")]))?;
        return Ok((frame_id, frame.selected_window));
    }
    let val = arg.unwrap(); // None case handled above
    let Some(wid) = window_id_from_designator(val) else {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol(pred.predicate()), *val],
        ));
    };
    if let Some(frame_id) = resolve_window_frame_id_for_pred(frames, wid, pred) {
        Ok((frame_id, wid))
    } else {
        Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol(pred.predicate()), *val],
        ))
    }
}

fn resolve_window_id_in_state(
    frames: &mut FrameManager,
    buffers: &mut neovm_edit::buffer::BufferManagerMut<'_>,
    arg: Option<&Value>,
) -> Result<(FrameId, WindowId), Flow> {
    resolve_window_id_with_pred_in_state(frames, buffers, arg, WindowDomain::Live)
}

fn window_is_rightmost(frame: &crate::window::Frame, window_id: WindowId) -> bool {
    frame
        .find_window(window_id)
        .is_none_or(|window| frame.sides_of(window.bounds()).rightmost)
}

fn window_is_bottommost(frame: &crate::window::Frame, window_id: WindowId) -> bool {
    frame.find_window(window_id).is_none_or(|window| {
        window.bounds().y + window.bounds().height >= frame.height as f32 - 1.0
    })
}

fn resolve_window_object_id_with_pred_in_state(
    frames: &mut FrameManager,
    buffers: &mut neovm_edit::buffer::BufferManagerMut<'_>,
    arg: Option<&Value>,
    pred: WindowDomain,
) -> Result<WindowId, Flow> {
    if arg.is_none_or(|v| v.is_nil()) {
        let (_fid, wid) = resolve_window_id_with_pred_in_state(frames, buffers, None, pred)?;
        return Ok(wid);
    }
    let val = arg.unwrap();
    let Some(wid) = window_id_from_designator(val) else {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol(pred.predicate()), *val],
        ));
    };
    if frames.is_window_object_id(wid) {
        Ok(wid)
    } else {
        Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol(pred.predicate()), *val],
        ))
    }
}

/// Result of GNU `decode_any_frame` / `CHECK_FRAME`: either a live frame
/// still in [`FrameManager::frames`] or a dead frame whose tombstone is still
/// held in [`FrameManager::deleted_frames`].
///
/// Using a closed sum type forces every `decode_any_frame` builtin to handle
/// dead frames explicitly instead of falling through to a live-only lookup.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[doc(hidden)]
pub enum ResolvedFrame {
    Live(FrameId),
    Dead(crate::window::DeletedFrameTombstone),
}

/// Resolve a frame designator under GNU `decode_any_frame` (`CHECK_FRAME`),
/// accepting both live frames and dead frames while rejecting non-frames with
/// `(wrong-type-argument framep ARG)`.
pub(crate) fn resolve_any_frame_id(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    arg: Option<&Value>,
) -> Result<ResolvedFrame, Flow> {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    resolve_any_frame_id_in_state(frames, &mut buffers, arg)
}

#[doc(hidden)]
pub fn resolve_any_frame_id_in_state(
    frames: &mut FrameManager,
    buffers: &mut neovm_edit::buffer::BufferManagerMut<'_>,
    arg: Option<&Value>,
) -> Result<ResolvedFrame, Flow> {
    if arg.is_none_or(|v| v.is_nil()) {
        return Ok(ResolvedFrame::Live(ensure_selected_frame_id_in_state(
            frames, buffers,
        )));
    }
    let val = arg.unwrap();
    match val.kind() {
        ValueKind::Veclike(VecLikeType::Frame) => {
            let fid = FrameId(val.as_frame_id().unwrap());
            if frames.get(fid).is_some() {
                Ok(ResolvedFrame::Live(fid))
            } else if let Some(tombstone) = frames.deleted_frame(fid) {
                Ok(ResolvedFrame::Dead(tombstone))
            } else {
                Err(signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol(FrameDomain::Any.predicate()), *val],
                ))
            }
        }
        _ => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol(FrameDomain::Any.predicate()), *val],
        )),
    }
}

/// Resolve a frame designator, signaling predicate-shaped type errors.
///
/// When ARG is nil/omitted, GNU Emacs resolves against the selected frame.
/// In batch compatibility mode we bootstrap that frame on demand.
pub fn resolve_frame_id(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    arg: Option<&Value>,
    predicate: FrameDomain,
) -> Result<FrameId, Flow> {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    resolve_frame_id_in_state(frames, &mut buffers, arg, predicate)
}

#[doc(hidden)]
pub fn resolve_frame_id_in_state(
    frames: &mut FrameManager,
    buffers: &mut neovm_edit::buffer::BufferManagerMut<'_>,
    arg: Option<&Value>,
    predicate: FrameDomain,
) -> Result<FrameId, Flow> {
    if arg.is_none_or(|v| v.is_nil()) {
        return Ok(ensure_selected_frame_id_in_state(frames, buffers));
    }
    let val = arg.unwrap();
    // No `Fixnum` arm: GNU has no integer frames any more than integer
    // windows -- `framep` is a tag test on a `Lisp_Frame` pseudovector.
    match val.kind() {
        ValueKind::Veclike(VecLikeType::Frame) => {
            let fid = FrameId(val.as_frame_id().unwrap());
            if frames.get(fid).is_some() {
                Ok(fid)
            } else {
                // The argument is already the frame object. Reconstructing it
                // with `make_frame` would hit the missing-registry refusal
                // once that object has been reclaimed.
                Err(signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol(predicate.predicate()), *val],
                ))
            }
        }
        _ => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol(predicate.predicate()), *val],
        )),
    }
}

fn resolve_frame_or_window_frame_id_in_state(
    frames: &mut FrameManager,
    buffers: &mut neovm_edit::buffer::BufferManagerMut<'_>,
    arg: Option<&Value>,
    predicate: FrameDomain,
) -> Result<FrameId, Flow> {
    if arg.is_none_or(|v| v.is_nil()) {
        return Ok(ensure_selected_frame_id_in_state(frames, buffers));
    }
    let val = arg.unwrap();
    match val.kind() {
        ValueKind::Veclike(VecLikeType::Frame) => {
            let fid = FrameId(val.as_frame_id().unwrap());
            if frames.get(fid).is_some() {
                Ok(fid)
            } else {
                Err(signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol(predicate.predicate()), *val],
                ))
            }
        }
        ValueKind::Veclike(VecLikeType::Window) => {
            let raw_id = val.as_window_id().unwrap();
            let wid = WindowId(raw_id);
            if let Some(fid) = frames.find_valid_window_frame_id(wid) {
                return Ok(fid);
            }
            Err(signal(
                LispCondition::WrongTypeArgument,
                vec![
                    Value::symbol(predicate.predicate()),
                    Value::make_window(raw_id),
                ],
            ))
        }
        _ => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol(predicate.predicate()), *val],
        )),
    }
}

/// Helper: get a reference to a leaf window by id.
fn get_leaf(frames: &FrameManager, fid: FrameId, wid: WindowId) -> Result<&Window, Flow> {
    let frame = frames
        .get(fid)
        .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
    frame
        .find_window(wid)
        .ok_or_else(|| signal("error", vec![Value::string("Window not found")]))
}

// ---------------------------------------------------------------------------
// Proof-carrying window tokens
//
// GNU's three window decoders are not interchangeable, and which one a subr
// calls is a contract fixed by its C (`src/window.c`).  Every bug in this
// family so far has been a subr performing a different check from the one it
// names -- a predicate string that drifted from the lookup beside it, or a
// second helper answering the same question differently (which became a
// Lisp-reachable panic in `internal-merge-in-global-face`).
//
// These types make the decode's OUTPUT carry the proof.  The fields are
// private and no constructor is exported, so the only way to hold one is to
// have actually decoded -- an accessor that demands a token therefore cannot be
// reached with an id that skipped the check.  Widening is allowed, because
// GNU's domains nest (live windows are valid, valid windows are windows);
// narrowing is not, because that is the direction that loses a guarantee.
//
//     LiveWindow  ⊂  ValidWindow  ⊂  AnyWindow
//     window-live-p  window-valid-p  windowp
// ---------------------------------------------------------------------------

/// A window that passed GNU's `decode_live_window` (`CHECK_LIVE_WINDOW`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct LiveWindow {
    frame: FrameId,
    window: WindowId,
}

/// A window that passed GNU's `decode_valid_window` (`CHECK_VALID_WINDOW`);
/// an INTERNAL window qualifies, a deleted one does not.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ValidWindow {
    frame: FrameId,
    window: WindowId,
}

/// A window that passed GNU's `decode_any_window` (`CHECK_WINDOW`); a DELETED
/// window qualifies, so this carries no frame -- a deleted window has none.
#[allow(dead_code)] // parity surface: GNU's third decoder domain (lattice above); no subr decodes into it yet
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct AnyWindow {
    window: WindowId,
}

impl ValidWindow {
    pub(crate) fn frame(self) -> FrameId {
        self.frame
    }
    pub(crate) fn window(self) -> WindowId {
        self.window
    }
}

impl AnyWindow {
    #[allow(dead_code)] // parity surface: accessor of the `AnyWindow` token, see above
    pub(crate) fn window(self) -> WindowId {
        self.window
    }
}

impl From<LiveWindow> for ValidWindow {
    /// Every live window is a valid one -- GNU's `WINDOW_LIVE_P` is
    /// `WINDOWP (w) && BUFFERP (w->contents)`, `WINDOW_VALID_P` the weaker
    /// `WINDOWP (w) && !NILP (w->contents)`.
    fn from(w: LiveWindow) -> Self {
        Self {
            frame: w.frame,
            window: w.window,
        }
    }
}

impl From<ValidWindow> for AnyWindow {
    fn from(w: ValidWindow) -> Self {
        Self { window: w.window }
    }
}

impl From<LiveWindow> for AnyWindow {
    fn from(w: LiveWindow) -> Self {
        Self { window: w.window }
    }
}

/// GNU `decode_live_window`: nil is the selected window, everything else must
/// be live.
pub(crate) fn decode_live_window_in_state(
    frames: &mut FrameManager,
    buffers: &mut neovm_edit::buffer::BufferManagerMut<'_>,
    arg: Option<&Value>,
) -> Result<LiveWindow, Flow> {
    let (frame, window) =
        resolve_window_id_with_pred_in_state(frames, buffers, arg, WindowDomain::Live)?;
    Ok(LiveWindow { frame, window })
}

/// GNU's bare `CHECK_VALID_WINDOW (window)` -- no nil defaulting, for the subrs
/// whose C spells the check that way (`window-combination-limit` and its
/// setter).
pub(crate) fn check_valid_window_in_state(
    frames: &mut FrameManager,
    buffers: &mut neovm_edit::buffer::BufferManagerMut<'_>,
    arg: &Value,
) -> Result<ValidWindow, Flow> {
    let (frame, window) = check_window_id_in_state(frames, buffers, arg, WindowDomain::Valid)?;
    Ok(ValidWindow { frame, window })
}

/// GNU `decode_valid_window`: nil is the selected window, an INTERNAL window is
/// accepted, a deleted one is not.
pub(crate) fn decode_valid_window_in_state(
    frames: &mut FrameManager,
    buffers: &mut neovm_edit::buffer::BufferManagerMut<'_>,
    arg: Option<&Value>,
) -> Result<ValidWindow, Flow> {
    let (frame, window) =
        resolve_window_id_with_pred_in_state(frames, buffers, arg, WindowDomain::Valid)?;
    Ok(ValidWindow { frame, window })
}

/// Read a window (leaf or internal, including the root window) out of the
/// tree.
///
/// Takes a [`ValidWindow`] rather than a bare id: reaching a window at all
/// means it passed `decode_valid_window` or stronger, which is exactly GNU's
/// precondition for touching `w->contents`.  Before this the signature was
/// `(frames, FrameId, WindowId)` and any pair of integers would do -- which is
/// how `resize-mini-window-internal` came to accept an internal window by
/// calling `as_window_id()` and skipping the decoders entirely.
fn get_window(frames: &FrameManager, w: ValidWindow) -> Result<&Window, Flow> {
    let frame = frames
        .get(w.frame())
        .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
    // find_window checks root_window tree + minibuffer_leaf
    frame
        .find_window(w.window())
        .ok_or_else(|| signal("error", vec![Value::string("Window not found")]))
}

/// Ensure a selected frame exists and return its id.
///
/// In batch compatibility mode, GNU Emacs still has an initial frame (`F1`).
/// When the evaluator has no frame yet, synthesize one on demand.
#[doc(hidden)]
pub fn ensure_selected_frame_id(eval: &mut neovm_eval::emacs_core::eval::Context) -> FrameId {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    ensure_selected_frame_id_in_state(frames, &mut buffers)
}

#[doc(hidden)]
pub fn ensure_selected_frame_id_in_state(
    frames: &mut FrameManager,
    buffers: &mut neovm_edit::buffer::BufferManagerMut<'_>,
) -> FrameId {
    ensure_selected_frame_id_in_state_with_policy(frames, buffers, true)
}

#[doc(hidden)]
pub fn seed_batch_startup_frame_in_state(
    frames: &mut FrameManager,
    buffers: &mut neovm_edit::buffer::BufferManagerMut<'_>,
) -> FrameId {
    ensure_selected_frame_id_in_state_with_policy(frames, buffers, false)
}

fn ensure_selected_frame_id_in_state_with_policy(
    frames: &mut FrameManager,
    buffers: &mut neovm_edit::buffer::BufferManagerMut<'_>,
    warn_on_create: bool,
) -> FrameId {
    if let Some(fid) = frames.selected_frame().map(|f| f.id) {
        return fid;
    }

    if warn_on_create {
        tracing::warn!(
            "ensure_selected_frame_id_in_state: no selected frame present; synthesizing fallback batch-style frame"
        );
    }

    let buf_id = buffers
        .current_buffer()
        .map(|b| b.id())
        .unwrap_or_else(|| buffers.create_buffer("*scratch*"));
    // GNU batch startup exposes an 80x24 text window plus a 1-line minibuffer.
    // Keep the synthetic startup frame in character-cell units so the GNU
    // `window.el` geometry helpers behave the same way in batch mode.
    //
    // The frame pixel-height must include the minibuffer (24 text + 1 mini = 25)
    // so that `recalculate_minibuffer_bounds()` correctly computes
    // max_root_h = 25 - 1 = 24 instead of clamping the root to 23.
    let fid = frames.create_frame("F1", 80, 25, buf_id);
    let minibuffer_buf_id = buffers.inactive_minibuffer().buffer();
    if let Some(frame) = frames.get_mut(fid) {
        frame.initial = true;
        frame.char_width = 1.0;
        frame.char_height = 1.0;
        frame.font_pixel_size = 1.0;
        frame.set_window_system(None);
        frame.set_initial_default_parameter(Value::symbol("width"), Value::fixnum(80));
        frame.set_initial_default_parameter(Value::symbol("height"), Value::fixnum(25));
        // NO `display-type' and NO `background-mode' here.  This is GNU's
        // `make_initial_frame' (src/frame.c:1423), called from
        // `init_window_once' (src/window.c:9148) BEFORE loadup
        // (src/emacs.c:2006), and it sets neither.  Both are DERIVED, by
        // `frame-set-background-mode' (lisp/frame.el:1526), which C reaches
        // only through `init_faces_initial' (src/dispnew.c:7178) ->
        // `tty-set-up-initial-frame-faces' (lisp/faces.el:2409) from
        // `init_display' (src/dispnew.c:7413-7422) -- after the pdump is
        // loaded, never during loadup.  Measured on GNU 31.0.90, `src/temacs
        // --batch -l loadup': `background-mode=nil display-type=nil'.
        // Seeding them here made `show-paren-match's `((background dark)
        // (min-colors 4))' clause (lisp/faces.el:3161) match its first
        // conjunct during `(load "faces")' and call `display-color-cells',
        // which is `lisp/frame.el:2966' and still void ninety-five files
        // later in GNU.  DIVERGENCES.md 157.
        // The root window covers the 24-line text area (not the minibuffer).
        frame
            .root_window_mut()
            .set_bounds(Rect::new(0.0, 0.0, 80.0, 24.0));
        if let Some(Window::Leaf {
            window_start,
            point,
            ..
        }) = frame.find_window_mut(frame.selected_window)
        {
            *window_start = LispCharPos1::ONE;
            *point = LispCharPos1::ONE;
        }
        {
            let sel = frame.selected_window;
            if let Some(w) = frame.find_window_mut(sel) {
                crate::window::window_markers::attach_window_position_markers(buffers, w);
            }
        }
        if let Some(minibuffer_leaf) = frame.minibuffer_leaf.as_mut() {
            minibuffer_leaf.set_buffer(minibuffer_buf_id);
            minibuffer_leaf.set_bounds(Rect::new(0.0, 24.0, 80.0, 1.0));
            crate::window::window_markers::attach_window_position_markers(buffers, minibuffer_leaf);
        }
        frame.recalculate_minibuffer_bounds();
    }
    fid
}

/// Compute the height of a window in lines.
fn window_height_lines(w: &Window, char_height: f32) -> i64 {
    w.total_lines(char_height)
}

/// Compute the committed width of a window in columns.
fn window_width_cols(w: &Window, char_width: f32) -> i64 {
    w.total_columns(char_width)
}

/// GNU `init_iterator`'s line-wrap decision for one window+buffer pair
/// (src/xdisp.c:3413-3426), as the typed [`LineWrap`] it resolves to.
///
/// Every input is read the way GNU reads it:
///
/// * `truncate-lines` and `word-wrap` are per-buffer slots -- GNU spells them
///   `BVAR (current_buffer, truncate_lines)` / `BVAR (current_buffer,
///   word_wrap)`.
/// * `truncate-partial-width-windows` is a `DEFVAR_LISP`, so `setq-local`
///   localizes the symbol and the C global `Vtruncate_partial_width_windows`
///   always holds the value swapped in for `current_buffer`.  It is therefore
///   a BUFFER-LOCAL-then-global read, not a global one -- GNU's own Lisp
///   predicate says so in as many words:
///
///   ```elisp
///   (defun truncated-partial-width-window-p (&optional window)
///     ...
///     (unless (window-full-width-p window)
///       (let ((t-p-w-w (buffer-local-value 'truncate-partial-width-windows
///                                          (window-buffer window))))
///         (if (integerp t-p-w-w)
///             (< (window-total-width window) t-p-w-w)
///           t-p-w-w))))
///   ```
///   (lisp/window.el:11285-11298).
///
///   `visual-line-mode' depends on exactly that: it does
///   `(setq-local truncate-partial-width-windows nil)` (lisp/simple.el:8716)
///   so a window narrower than the 50-column default still wraps.  Reading the
///   global here instead made every partial-width `visual-line-mode` window
///   report TRUNCATE, which collapses `beginning-of-visual-line` --
///   `(vertical-motion 0)`, lisp/simple.el:8573 -- onto the LOGICAL line start.
/// * A horizontally scrolled window never wraps (`!it->w->hscroll`).
/// * Whether `WORD_WRAP` is on the menu at all is the ENGINE's question, not
///   this window's: `init_iterator` -- and therefore `word-wrap` -- is reached
///   only from the interactive arm of `Fvertical_motion`
///   (src/indent.c:2280-2287).  See [`MotionEngine`].
pub(crate) fn window_line_wrap(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    window: Option<Value>,
    current_buffer_id: BufferId,
    engine: MotionEngine,
) -> LineWrap {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    let _ = ensure_selected_frame_id_in_state(frames, &mut buffers);
    let Ok((fid, wid)) = resolve_window_id_with_pred_in_state(
        frames,
        &mut buffers,
        window.as_ref(),
        crate::emacs_core::window_cmds::WindowDomain::Live,
    ) else {
        return LineWrap::WindowWrap;
    };
    let current_buffer = eval.edit.buffers.get(current_buffer_id);
    let read = |symbol: neovm_value::intern::WellKnown| {
        neovm_edit::emacs_core::indent::dynamic_buffer_or_global_symbol_value_fixed(
            eval.variables(),
            &[],
            current_buffer,
            &symbol,
        )
    };
    // Check `truncate-lines` first (direct buffer slot): when non-nil, we
    // immediately know the row truncates without reading `word-wrap` or
    // checking hscroll/partial-width windows. Under `MotionEngine::ComputeMotion`
    // (`--batch`), `continuation_wrap` always returns `WindowWrap`, so skip the
    // `word-wrap` lookup there too.
    if read(neovm_value::intern::WellKnown::TruncateLines).is_some_and(|value| !value.is_nil()) {
        return LineWrap::Truncate;
    }
    let wrapped = if engine == MotionEngine::ComputeMotion {
        LineWrap::WindowWrap
    } else {
        engine.continuation_wrap(
            read(neovm_value::intern::WellKnown::WordWrap).is_some_and(|value| !value.is_nil()),
        )
    };
    let hscroll_nonzero = eval
        .frame_manager()
        .get(fid)
        .and_then(|frame| frame.find_window(wid))
        .is_some_and(|window| matches!(window, Window::Leaf { hscroll, .. } if *hscroll != 0));
    if hscroll_nonzero {
        return LineWrap::Truncate;
    }

    let root_wid = match eval.frame_manager().get(fid) {
        Some(frame) => frame.root_window().id(),
        None => return wrapped,
    };
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    let window_cols = window_total_width_impl(frames, &mut buffers, &[window_value(wid)])
        .ok()
        .and_then(|value| value.as_fixnum())
        .unwrap_or(0);
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    let root_cols = window_total_width_impl(frames, &mut buffers, &[window_value(root_wid)])
        .ok()
        .and_then(|value| value.as_fixnum())
        .unwrap_or(window_cols);
    if window_cols >= root_cols {
        return wrapped;
    }

    // Re-read through the buffer: `eval.buffers` was borrowed mutably above.
    let current_buffer = eval.edit.buffers.get(current_buffer_id);
    let truncate_partial_width =
        neovm_edit::emacs_core::indent::dynamic_buffer_or_global_symbol_value_fixed(
            eval.variables(),
            &[],
            current_buffer,
            &neovm_value::intern::WellKnown::TruncatePartialWidthWindows,
        );
    // One shared predicate with the edit host's scan_for_column gate
    // (neovm-value::display_vocab): the display and indent layers must not
    // decide partial width differently.
    let partial_width_truncates = neovm_value::display_vocab::partial_width_truncates(
        window_cols,
        root_cols,
        truncate_partial_width,
    );
    if partial_width_truncates {
        LineWrap::Truncate
    } else {
        wrapped
    }
}

fn window_height_pixels(w: &Window) -> i64 {
    w.bounds().height.max(0.0) as i64
}

fn window_width_pixels(w: &Window) -> i64 {
    w.bounds().width.max(0.0) as i64
}

fn is_minibuffer_window(frames: &FrameManager, fid: FrameId, wid: WindowId) -> bool {
    frames
        .get(fid)
        .is_some_and(|frame| frame.minibuffer_window == Some(wid))
}

fn filtered_window_prev_buffers(
    prev_raw: Value,
    discarded_buffers: &[Value],
) -> Result<Vec<Value>, Flow> {
    let prev_entries = list_to_vec(&prev_raw).ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("listp"), prev_raw],
        )
    })?;
    Ok(prev_entries
        .into_iter()
        .filter(|entry| {
            let Some(items) = list_to_vec(entry) else {
                return true;
            };
            !items
                .first()
                .is_some_and(|first| discarded_buffers.contains(first))
        })
        .collect())
}

fn filtered_window_next_buffers(
    next_raw: Value,
    discarded_buffers: &[Value],
) -> Result<Vec<Value>, Flow> {
    let next_entries = list_to_vec(&next_raw).ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("listp"), next_raw],
        )
    })?;
    Ok(next_entries
        .into_iter()
        .filter(|entry| !discarded_buffers.contains(entry))
        .collect())
}

/// Drop DISCARDED_BUFFERS from WINDOW's previous and next buffers (the
/// history half of GNU `window_discard_buffer_from_window`,
/// `src/window.c:3401-3409` with ALL false).
#[doc(hidden)]
pub fn discard_buffers_from_window_history(
    frames: &mut FrameManager,
    wid: WindowId,
    discarded_buffers: &[Value],
) -> Result<(), Flow> {
    let prev = filtered_window_prev_buffers(frames.window_prev_buffers(wid), discarded_buffers)?;
    frames.set_window_prev_buffers(wid, Value::list(prev));
    let next = filtered_window_next_buffers(frames.window_next_buffers(wid), discarded_buffers)?;
    frames.set_window_next_buffers(wid, Value::list(next));
    Ok(())
}

fn should_record_window_history_buffer(
    frames: &FrameManager,
    minibuffers: &MinibufferManager,
    buffers: &BufferManager,
    fid: FrameId,
    wid: WindowId,
    buffer_id: BufferId,
) -> bool {
    if is_minibuffer_window(frames, fid, wid) {
        // GNU `record-window-buffer` (`lisp/window.el:4615-4619`):
        // `(minibufferp buffer t)`.
        return buffers.is_live_minibuffer(buffer_id, minibuffers.innermost_depth());
    }
    buffers
        .get(buffer_id)
        .is_some_and(|buffer| !buffer.name_starts_with_space())
}

pub(crate) use neovm_eval::emacs_core::eval::data::window_state::WindowBufferHistoryChange;

/// Apply the history part of GNU `record-window-buffer` for a window that is
/// about to change buffers.  Both ordinary `set-window-buffer` and window
/// configuration restoration cross this seam.
#[doc(hidden)]
pub fn record_window_buffer_change_history_in_state(
    frames: &mut FrameManager,
    minibuffers: &MinibufferManager,
    buffers: &BufferManager,
    frame_id: FrameId,
    window_id: WindowId,
    change: WindowBufferHistoryChange,
) -> Result<bool, Flow> {
    let outgoing_buffer = Value::make_buffer(change.outgoing_buffer_id);
    let incoming_buffer = Value::make_buffer(change.incoming_buffer_id);
    let history_entry = Value::list(vec![
        outgoing_buffer,
        neovm_edit::emacs_core::marker::make_marker_value(
            Some(change.outgoing_buffer_id),
            Some(change.outgoing_window_start.max(LispCharPos1::ONE)),
            false,
        ),
        neovm_edit::emacs_core::marker::make_marker_value(
            Some(change.outgoing_buffer_id),
            Some(change.outgoing_window_point.max(LispCharPos1::ONE)),
            false,
        ),
    ]);

    // GNU removes both the outgoing buffer (before re-adding it at the front)
    // and the incoming buffer (which is no longer a previous buffer).
    let filtered_prev = filtered_window_prev_buffers(
        frames.window_prev_buffers(window_id),
        &[outgoing_buffer, incoming_buffer],
    )?;
    frames.set_window_next_buffers(window_id, Value::NIL);

    let record_outgoing = should_record_window_history_buffer(
        frames,
        minibuffers,
        buffers,
        frame_id,
        window_id,
        change.outgoing_buffer_id,
    );
    if record_outgoing {
        let mut next_prev = Vec::with_capacity(filtered_prev.len() + 1);
        next_prev.push(history_entry);
        next_prev.extend(filtered_prev);
        frames.set_window_prev_buffers(window_id, Value::list(next_prev));
    } else {
        frames.set_window_prev_buffers(window_id, Value::list(filtered_prev));
    }

    Ok(record_outgoing && !is_minibuffer_window(frames, frame_id, window_id))
}

// ===========================================================================
// Window queries
// ===========================================================================
/// Return the selected window as a typed editor-domain identifier.
pub(crate) fn selected_window_id(
    eval: &mut neovm_eval::emacs_core::eval::Context,
) -> Result<WindowId, Flow> {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    let fid = ensure_selected_frame_id_in_state(frames, &mut buffers);
    frames
        .get(fid)
        .map(|frame| frame.selected_window)
        .ok_or_else(|| signal("error", vec![Value::string("No selected frame")]))
}

/// `(selected-window)` -> window object.
#[doc(hidden)]
pub fn builtin_selected_window(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("selected-window", &args, 0)?;
    Ok(window_value(selected_window_id(eval)?))
}

/// `(old-selected-window)` -> previous selected window.
#[doc(hidden)]
pub fn builtin_old_selected_window(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("old-selected-window", &args, 0)?;
    let fid = ensure_selected_frame_id(eval);
    let selected_wid = eval
        .frame_manager()
        .get(fid)
        .map(|frame| frame.selected_window)
        .ok_or_else(|| signal("error", vec![Value::string("No selected frame")]))?;
    let old_wid = eval
        .frame_manager()
        .old_selected_window()
        .unwrap_or(selected_wid);
    Ok(window_value(old_wid))
}
/// `(frame-selected-window &optional FRAME-OR-WINDOW)` -> selected window of
/// FRAME-OR-WINDOW's frame.
///
/// GNU `Fframe_selected_window` (`src/window.c`) takes FRAME-OR-WINDOW, not a
/// frame: `nil` means the selected frame, a `WINDOW_VALID_P` argument names its
/// own frame, and only anything else is checked with `CHECK_LIVE_FRAME`.
/// `WINDOW_VALID_P` admits INTERNAL windows, which is the arm `window--transpose`
/// (`lisp/window-x.el`) depends on when it asks for the selected window of the
/// parent window it is rotating -- without it `C-x w r <right>`
/// (`window-layout-rotate-clockwise`) died with
/// "Wrong type argument: frame-live-p, #<window N>".
///
/// Resolve through the shared frame-or-window decoder, the same one
/// `frame-root-window` and `frame-first-window` use; this subr was the one
/// member of that family still going through the frame-only decoder.
#[doc(hidden)]
pub fn builtin_frame_selected_window(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_max_args("frame-selected-window", &args, 1)?;
    let fid = resolve_frame_or_window_frame_id_in_state(
        frames,
        &mut buffers,
        args.first(),
        crate::emacs_core::window_cmds::FrameDomain::Live,
    )?;
    let frame = frames
        .get(fid)
        .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
    Ok(window_value(frame.selected_window))
}
/// `(frame-old-selected-window &optional FRAME)` -> the previously
/// selected window of FRAME.
///
/// Mirrors GNU `Fframe_old_selected_window` (`src/frame.c`):
/// returns the value of `frame->old_selected_window`, which is
/// updated by `select-window` / `set-frame-selected-window` /
/// `set-window-configuration` whenever the live `selected_window`
/// changes. Window audit Critical 8 in
/// `drafts/window-system-audit.md`: this builtin used to be a
/// stub returning `nil`, so blink-cursor-mode and other Lisp
/// callers that branch on the previous selection always took the
/// "no previous selection" path.
#[doc(hidden)]
pub fn builtin_frame_old_selected_window(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_max_args("frame-old-selected-window", &args, 1)?;
    let fid = resolve_frame_id_in_state(
        frames,
        &mut buffers,
        args.first(),
        crate::emacs_core::window_cmds::FrameDomain::Live,
    )?;
    let frame = frames
        .get(fid)
        .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
    Ok(frame
        .old_selected_window
        .map(window_value)
        .unwrap_or(Value::NIL))
}

pub(crate) fn frame_root_position(frames: &FrameManager, fid: FrameId) -> (i64, i64) {
    let mut x = 0;
    let mut y = 0;
    let mut current = Some(fid);
    let mut seen = HashSet::new();
    while let Some(frame_id) = current {
        if !seen.insert(frame_id) {
            break;
        }
        let Some(frame) = frames.get(frame_id) else {
            break;
        };
        x += frame.left_pos;
        y += frame.top_pos;
        current = frames.frame_parent_id(frame_id);
    }
    (x, y)
}

fn tty_frame_edges_value(frame: &crate::window::Frame) -> Value {
    Value::list(vec![
        Value::fixnum(frame.left_pos),
        Value::fixnum(frame.top_pos),
        Value::fixnum(frame.left_pos + i64::from(frame.width)),
        Value::fixnum(frame.top_pos + i64::from(frame.height)),
    ])
}

/// `(tty-frame-edges &optional FRAME TYPE)` -> native terminal frame edges.
#[doc(hidden)]
pub fn builtin_tty_frame_edges(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("tty-frame-edges", &args, 2)?;
    let fid = resolve_frame_id(
        eval,
        args.first(),
        crate::emacs_core::window_cmds::FrameDomain::Live,
    )?;
    let frame = eval
        .frame_manager()
        .get(fid)
        .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
    if frame.initial || frame.effective_window_system().is_some() {
        return Ok(Value::NIL);
    }
    Ok(tty_frame_edges_value(frame))
}

/// The `frame_geometry` edges arm for a GUI frame.
///
/// GNU's toolkit-specific `*-frame-edges` functions and toolkit
/// `*-frame-geometry` functions enter the same `frame_geometry`
/// (src/xfns.c:6781-6960); `Fx_frame_edges` passes `Qouter_edges`,
/// `Qnative_edges` or `Qinner_edges` as the attribute (src/xfns.c:7008-7027).
/// Neomacs shares this builder between its toolkit names
/// `neomacs-frame-edges` and `x-frame-edges`, so both report one value.
/// The entry point owns its own arity check; the builder only resolves the
/// live frame and answers the edge list.  The native edges exclude the
/// external menu/tool bar band, which Neomacs draws inside its own window;
/// the inner edges also exclude the internal border and the tab bar.
/// Display-relative origins of a live GUI frame: its client/native surface
/// origin (`native_x`, `native_y`) and its WM outer container origin
/// (`outer_left`, `outer_top`).
///
/// For child frames, both origins equal the root ancestor's live display
/// origin plus all ancestor native-origin offsets (menu/tool/compact bar band,
/// excluding tab bar), OS decoration insets (e.g. macOS titlebar/toolbar), and
/// parent-relative child positions (GNU `src/xfns.c:6814-6900`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct GuiFrameDisplayOrigins {
    native_x: i64,
    native_y: i64,
    outer_left: i64,
    outer_top: i64,
}

fn gui_frame_display_origins(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    fid: FrameId,
) -> Result<GuiFrameDisplayOrigins, Flow> {
    let offset = eval
        .frame_manager()
        .frame_child_offset_in_root(fid)
        .ok_or_else(|| {
            signal(
                "error",
                vec![Value::string("Frame origin unavailable for frame edges")],
            )
        })?;
    if offset.root_id == fid {
        let native_origin = super::display::gui_frame_native_root_position(eval, fid)?;
        let outer_origin = super::display::gui_frame_outer_root_position(eval, fid)?;
        let frame = eval
            .frame_manager()
            .get(fid)
            .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
        let (native_x, native_y) = native_origin
            .map(|(x, y)| (x.round() as i64, y.round() as i64))
            .unwrap_or((frame.left_pos, frame.top_pos));
        let (outer_left, outer_top) = outer_origin
            .map(|(x, y)| (x.round() as i64, y.round() as i64))
            .unwrap_or((native_x, native_y));
        return Ok(GuiFrameDisplayOrigins {
            native_x,
            native_y,
            outer_left,
            outer_top,
        });
    }
    let root_native = super::display::gui_frame_native_root_position(eval, offset.root_id)?;
    let root = eval
        .frame_manager()
        .get(offset.root_id)
        .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
    let root_origin = root_native
        .map(|(x, y)| (x.round() as i64, y.round() as i64))
        .unwrap_or((root.left_pos, root.top_pos));
    let (x, y) = offset.display_origin(root_origin);
    Ok(GuiFrameDisplayOrigins {
        native_x: x,
        native_y: y,
        outer_left: x,
        outer_top: y,
    })
}

pub(crate) fn gui_frame_edges_value(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    frame: Option<&Value>,
    requested: Option<&Value>,
) -> EvalResult {
    let symbol_mode = eval.symbol_mode();
    let fid = resolve_frame_id(
        eval,
        frame,
        crate::emacs_core::window_cmds::FrameDomain::Live,
    )?;
    {
        let frame = eval
            .frame_manager()
            .get(fid)
            .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
        if frame.initial || frame.effective_window_system().is_none() {
            return Ok(Value::NIL);
        }
    }

    let origins = gui_frame_display_origins(eval, fid)?;
    let frame = eval
        .frame_manager()
        .get(fid)
        .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;

    let regions = frame.surface_regions();
    let insets = frame.effective_native_frame_insets();
    let native_x = origins.native_x;
    let native_y = origins.native_y;
    let outer_left = origins.outer_left;
    let outer_top = origins.outer_top;
    let outer_right = outer_left
        .saturating_add(i64::from(insets.left))
        .saturating_add(i64::from(regions.surface_width))
        .saturating_add(i64::from(insets.right));
    let outer_bottom = outer_top
        .saturating_add(i64::from(insets.top))
        .saturating_add(i64::from(regions.surface_height))
        .saturating_add(i64::from(insets.bottom));
    // `FRAME_TOOLBAR_HEIGHT` is 0 until the bar is packed (xfns.c:6884-6886).
    // That reserved height is `regions.external_bars.top`, not stored pixels.
    let external_bar_height = i64::from(regions.external_bars.top);
    let border = i64::from(regions.internal_border_width);
    let native_left = native_x
        .saturating_add(i64::from(insets.left))
        .saturating_add(i64::from(regions.external_bars.left));
    // GNU `src/nsfns.m:3568-3589` (`frame_geometry` on macOS NS):
    // `native_top` excludes only `border + title_height` (keeping the external
    // `NSToolbar` inside `native-edges`), while `inner_top` additionally skips
    // `tool_bar_height + internal_border_width` (+ `tab_bar_height`).
    let native_tool_bar_h = if frame.uses_native_macos_tool_bar() {
        i64::from(insets.tool_bar_height())
    } else {
        0
    };
    let native_top = native_y
        .saturating_add(i64::from(insets.top).saturating_sub(native_tool_bar_h))
        .saturating_add(external_bar_height);
    // Both native endpoints use the native (client-window) origin; a
    // reparenting WM can place the client at an offset inside its container,
    // so mixing the container's right/bottom with the client's left/top
    // would inflate the reported native width/height.
    let native_right = native_left.saturating_add(i64::from(regions.native_width()));
    // `native_top` subtracts a native macOS toolbar height; restore it for the
    // bottom edge so `native-edges` spans the full native frame (GNU
    // `src/nsfns.m:3568-3589`).  Frames without a native toolbar are unchanged.
    let native_bottom = native_top
        .saturating_add(i64::from(regions.native_height()))
        .saturating_add(native_tool_bar_h);

    if requested.is_some_and(|value| value.is_symbol_named("outer-edges", symbol_mode)) {
        return Ok(Value::list(vec![
            Value::fixnum(outer_left),
            Value::fixnum(outer_top),
            Value::fixnum(outer_right),
            Value::fixnum(outer_bottom),
        ]));
    }
    if requested.is_some_and(|value| value.is_symbol_named("inner-edges", symbol_mode)) {
        return Ok(Value::list(vec![
            Value::fixnum(native_left.saturating_add(border)),
            Value::fixnum(
                native_top
                    .saturating_add(native_tool_bar_h)
                    .saturating_add(border)
                    .saturating_add(i64::from(frame.tab_bar_height)),
            ),
            Value::fixnum(native_right.saturating_sub(border)),
            Value::fixnum(native_bottom.saturating_sub(border)),
        ]));
    }

    // `native-edges`, nil, and any other TYPE all mean native edges.
    Ok(Value::list(vec![
        Value::fixnum(native_left),
        Value::fixnum(native_top),
        Value::fixnum(native_right),
        Value::fixnum(native_bottom),
    ]))
}

/// `(neomacs-frame-edges &optional FRAME TYPE)` -> GUI frame edges.
///
/// GNU's Neomacs toolkit arm (`framep-on-display` is `neo`) and the
/// `frame-edges` dispatcher both reach this name (lisp/frame.el:2334-2365).
/// It answers through the shared [`gui_frame_edges_value`] builder, exactly
/// as `x-frame-edges` does.
#[doc(hidden)]
pub fn builtin_neomacs_frame_edges(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("neomacs-frame-edges", &args, 2)?;
    gui_frame_edges_value(eval, args.first(), args.get(1))
}

/// Left and top of a native-edge list.
///
/// `gui_frame_edges_value` answers nil for an initial or tty frame, and a
/// four-element list otherwise. Anything else is not an origin.
fn native_edge_origin(edges: Value) -> Option<(i64, i64)> {
    if !edges.is_cons() {
        return None;
    }
    let left = edges.cons_car().as_fixnum()?;
    let rest = edges.cons_cdr();
    if !rest.is_cons() {
        return None;
    }
    Some((left, rest.cons_car().as_fixnum()?))
}

/// Display origin of `frame`, or of the selected frame when `frame` is omitted.
///
/// A missing or tty frame has no native origin. The pointer read still has to
/// return a cons: GNU's toolkit query returns nil only for an initial or
/// non-window frame (`src/xfns.c:7217-7218`), and the `neo` Lisp arm has no
/// such fallback (`lisp/frame.el:2394-2396`). Callers treat that case as
/// `(0, 0)`.
fn frame_native_origin(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    frame: Option<&Value>,
) -> Result<(i64, i64), Flow> {
    let edges = gui_frame_edges_value(eval, frame, None)?;
    Ok(native_edge_origin(edges).unwrap_or((0, 0)))
}

fn absolute_from_frame_local(origin_x: i64, origin_y: i64, x: i64, y: i64) -> Value {
    Value::cons(
        Value::fixnum(origin_x.saturating_add(x)),
        Value::fixnum(origin_y.saturating_add(y)),
    )
}

/// `(neomacs-mouse-absolute-pixel-position)` -> display coordinates.
///
/// GNU reads the live host pointer in display/screen coordinates
/// (`src/xfns.c:7205-7228`, `src/w32fns.c:9697-9712`, `src/nsfns.m:3726-3743`).
/// When the live display host supports a direct OS pointer query (e.g. macOS
/// `[NSEvent mouseLocation]` relative to `[[window] screen]`), that live query
/// is authoritative — even before the first in-frame motion event or when the
/// pointer moves outside the frame during a drag. When the host does not
/// answer (headless/unit hosts, TTY, or backends without a live query), fall
/// back to the frame-local pointer snapshot plus the same native-edge origin
/// `frame-edges` reports. No sample answers `(0 . 0)`.
/// Shared live-host + snapshot fallback reader for both
/// `neomacs-mouse-absolute-pixel-position` and `x-mouse-absolute-pixel-position`.
pub(crate) fn query_mouse_absolute_pixel_position_for_gui_frame(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    gui_frame_id: Option<FrameId>,
) -> EvalResult {
    if let Some(selected_gui_fid) = gui_frame_id
        && let Some((x, y)) = eval.platform_mouse_absolute_pixel_position(selected_gui_fid)?
    {
        return Ok(Value::cons(Value::fixnum(x), Value::fixnum(y)));
    }
    let Some(state) = eval.command_loop().keyboard.mouse_pixel_position() else {
        return Ok(Value::cons(Value::fixnum(0), Value::fixnum(0)));
    };
    let frame = match state.frame_id {
        Some(frame_id) => match Value::registered_frame(frame_id.0) {
            Some(frame) => Some(frame),
            // The id was reclaimed. Do not borrow another frame's origin.
            None => return Ok(absolute_from_frame_local(0, 0, state.x, state.y)),
        },
        None => None,
    };
    let (origin_x, origin_y) = frame_native_origin(eval, frame.as_ref())?;
    Ok(absolute_from_frame_local(
        origin_x, origin_y, state.x, state.y,
    ))
}

/// Shared snapshot update + live-host warp writer for both
/// `neomacs-set-mouse-absolute-pixel-position` and
/// `x-set-mouse-absolute-pixel-position`.
pub(crate) fn set_mouse_absolute_pixel_position_for_frame(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    frame_id: FrameId,
    is_gui: bool,
    x: i64,
    y: i64,
) -> EvalResult {
    let frame = Value::make_frame(frame_id.0);
    let (origin_x, origin_y) = frame_native_origin(eval, Some(&frame))?;
    eval.command_loop_mut().keyboard.set_mouse_pixel_position(
        Some(frame_id),
        x.saturating_sub(origin_x),
        y.saturating_sub(origin_y),
    );
    if is_gui {
        let _ = eval.platform_set_mouse_absolute_pixel_position(frame_id, x, y)?;
    }
    Ok(Value::NIL)
}

#[doc(hidden)]
pub fn builtin_neomacs_mouse_absolute_pixel_position(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("neomacs-mouse-absolute-pixel-position", args, 0)?;
    let selected_gui_fid = eval.frame_manager().selected_frame().and_then(|frame| {
        (!frame.initial && frame.effective_window_system().is_some()).then_some(frame.id)
    });
    query_mouse_absolute_pixel_position_for_gui_frame(eval, selected_gui_fid)
}

/// `(neomacs-set-mouse-absolute-pixel-position X Y)` -> nil.
///
/// GNU warps the host pointer (`src/xfns.c:7230-7267`, `src/w32fns.c:9714-9739`,
/// `src/nsfns.m:3684-3724`). Updates the frame-local snapshot (display
/// coordinates minus the selected frame's native origin) and asks the live
/// display host to warp the native OS pointer when supported.
#[doc(hidden)]
pub fn builtin_neomacs_set_mouse_absolute_pixel_position(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("neomacs-set-mouse-absolute-pixel-position", args, 2)?;
    let x = expect_fixnum(&args[0])?;
    let y = expect_fixnum(&args[1])?;
    let frame_id = resolve_frame_id(eval, None, FrameDomain::Live)?;
    let is_gui = eval
        .frame_manager()
        .get(frame_id)
        .is_some_and(|frame| !frame.initial && frame.effective_window_system().is_some());
    set_mouse_absolute_pixel_position_for_frame(eval, frame_id, is_gui, x, y)
}

/// Install the live absolute-pointer pair over the eval stubs.
///
/// Called from the frame-edges display step, which both production
/// `register_subrs` and the display unit runtime already run. The Lisp
/// names stay registered in the eval table.
pub(crate) fn install_neomacs_mouse_absolute_pixel_position() {
    neovm_eval::emacs_core::builtins::install_mouse_absolute_pixel_position(
        builtin_neomacs_mouse_absolute_pixel_position,
        builtin_neomacs_set_mouse_absolute_pixel_position,
    );
}

/// Display-owned outer origin for the eval `frame-geometry` builder.
fn frame_geometry_native_origin(
    ctx: &mut neovm_eval::emacs_core::eval::Context,
    fid: FrameId,
) -> Result<Option<(i64, i64)>, Flow> {
    // Share one display-origin calculation with `frame-edges` so root WM
    // container offsets and child-frame parent native-origin offsets stay
    // identical across `frame-geometry` and `frame-edges` (GNU
    // `src/xfns.c:6814-6900`).
    let origins = gui_frame_display_origins(ctx, fid)?;
    Ok(Some((origins.outer_left, origins.outer_top)))
}

/// Publish the native frame-origin query alongside the absolute-pointer pair.
pub(crate) fn install_neomacs_frame_geometry_origin() {
    neovm_eval::emacs_core::builtins::install_frame_geometry_origin(frame_geometry_native_origin);
}

/// `(tty-frame-geometry &optional FRAME)` -> terminal frame geometry alist.
#[doc(hidden)]
pub fn builtin_tty_frame_geometry(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("tty-frame-geometry", &args, 1)?;
    let fid = resolve_frame_id(
        eval,
        args.first(),
        crate::emacs_core::window_cmds::FrameDomain::Live,
    )?;
    let frame = eval
        .frame_manager()
        .get(fid)
        .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
    if frame.initial || frame.effective_window_system().is_some() {
        return Ok(Value::NIL);
    }
    Ok(Value::list(vec![
        Value::cons(
            Value::symbol("outer-position"),
            Value::cons(Value::fixnum(frame.left_pos), Value::fixnum(frame.top_pos)),
        ),
        Value::cons(
            Value::symbol("outer-size"),
            Value::cons(
                Value::fixnum(frame.width.into()),
                Value::fixnum(frame.height.into()),
            ),
        ),
        Value::cons(Value::symbol("outer-border-width"), Value::fixnum(0)),
        Value::cons(Value::symbol("native-edges"), tty_frame_edges_value(frame)),
    ]))
}

/// `(tty-frame-list-z-order &optional FRAME)` -> topmost first.
#[doc(hidden)]
pub fn builtin_tty_frame_list_z_order(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("tty-frame-list-z-order", &args, 1)?;
    let fid = resolve_frame_id(
        eval,
        args.first(),
        crate::emacs_core::window_cmds::FrameDomain::Live,
    )?;
    let mut frames = eval
        .frame_manager()
        .frames_in_reverse_z_order(fid, crate::window::RenderFrameVisibility::VisibleOnly);
    frames.reverse();
    Ok(Value::list(
        frames
            .into_iter()
            .map(|frame_id| Value::make_frame(frame_id.0))
            .collect(),
    ))
}

/// How a platform backend scopes `(frame-list-z-order)` with respect to child
/// frames, matching GNU Emacs 31.1:
/// - **AppKit (`src/nsfns.m:1626-1655`):** `[NSApp orderedWindows]` includes
///   child `NSWindow`s, so top-level queries flatten each root's subtree and
///   frame-scoped queries return all visible descendants.
/// - **X11 (`src/xfns.c:7040-7143`) & Win32 (`src/w32fns.c:9575-9621`):**
///   root queries return only top-level frames, and frame-scoped queries
///   return only direct children of that parent frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FrameZOrderScope {
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    IncludeDescendants,
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    DirectChildrenOnly,
}

impl FrameZOrderScope {
    const fn for_current_platform() -> Self {
        #[cfg(target_os = "macos")]
        {
            Self::IncludeDescendants
        }
        #[cfg(not(target_os = "macos"))]
        {
            Self::DirectChildrenOnly
        }
    }
}

/// Shared implementation for `neomacs-frame-list-z-order`, `ns-frame-list-z-order`,
/// `x-frame-list-z-order`, and `w32-frame-list-z-order`.
///
/// The native platform backend orders top-level windows (macOS AppKit, Linux X11,
/// Windows Win32; Wayland reports `None` -> `nil` matching GNU PGTK). Child frames
/// are drawn inside their root's window, so `FrameManager` orders those.
pub(crate) fn gui_frame_list_z_order(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    ancestor: Option<FrameId>,
    scope: FrameZOrderScope,
) -> EvalResult {
    use crate::window::DisplayFrameManagerExt;
    let topmost_first = if let Some(ancestor) = ancestor {
        let frames = eval.frame_manager();
        match scope {
            FrameZOrderScope::IncludeDescendants => {
                let mut tree = frames.frame_tree_top_to_bottom(ancestor);
                tree.retain(|frame| *frame != ancestor && frames.frame_ancestors_visible_p(*frame));
                tree
            }
            FrameZOrderScope::DirectChildrenOnly => frames.direct_children_top_to_bottom(ancestor),
        }
    } else if eval
        .frame_manager()
        .frames()
        .all(|frame| frame.effective_window_system().is_none())
    {
        // early-init.el runs before the first window can answer the query.
        Vec::new()
    } else {
        let Some(roots) = eval.platform_frame_stacking_order()? else {
            // Wayland does not expose global top-level window Z-order
            // (matching GNU PGTK `lisp/frame.el:2546-2549`).
            return Ok(Value::NIL);
        };
        let frames = eval.frame_manager();
        let mut seen_roots = std::collections::HashSet::new();
        let mut ordered_roots: Vec<FrameId> = Vec::new();
        for root in roots {
            // The native window of a deleted frame, or of a top-level frame
            // that became a child, can still be open. The new root lists
            // such a child.
            if frames
                .get(root)
                .is_some_and(|frame| frame.effective_window_system().is_some())
                && frames.frame_parent_id(root).is_none()
                && seen_roots.insert(root)
            {
                ordered_roots.push(root);
            }
        }
        // Append any live top-level GUI frames omitted from the native reply
        // (for instance, a child frame promoted to top-level by clearing its
        // `parent-frame` parameter or a frame without a realized native window)
        // in deterministic frame-id order so neither they nor their children
        // disappear from the result.
        let mut omitted_roots: Vec<FrameId> = frames
            .frames()
            .filter(|frame| {
                frame.effective_window_system().is_some()
                    && frames.frame_parent_id(frame.id).is_none()
                    && !seen_roots.contains(&frame.id)
            })
            .map(|frame| frame.id)
            .collect();
        omitted_roots.sort_by_key(|frame| frame.0);
        ordered_roots.extend(omitted_roots);
        match scope {
            FrameZOrderScope::IncludeDescendants => {
                let (mut shown, mut hidden): (Vec<FrameId>, Vec<FrameId>) = ordered_roots
                    .into_iter()
                    .flat_map(|root| frames.frame_tree_top_to_bottom(root))
                    .partition(|frame| {
                        frames.frame_parent_id(*frame).is_none()
                            || frames.frame_ancestors_visible_p(*frame)
                    });
                // Native replies end with top-level windows that are not on
                // screen. Hidden children are placed at the end too, in
                // creation order.
                hidden.sort_by_key(|frame| frame.0);
                shown.append(&mut hidden);
                shown
            }
            FrameZOrderScope::DirectChildrenOnly => ordered_roots,
        }
    };
    Ok(Value::list(
        topmost_first
            .into_iter()
            .map(|frame| Value::make_frame(frame.0))
            .collect(),
    ))
}

/// How a backend's `*-frame-restack` reports a request between two live GUI
/// frames that do not share the same parent, matching GNU Emacs 31.1:
/// - **macOS AppKit (`src/nsfns.m:1676-1679`):** returns `nil`.
/// - **X11 (`src/xfns.c:7198-7201`) & Win32 (`src/w32fns.c:9685-9689`):**
///   returns `t` while leaving Z-order unchanged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MismatchedParentRestackOutcome {
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    ReturnNil,
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    ReturnT,
}

impl MismatchedParentRestackOutcome {
    const fn for_current_platform() -> Self {
        #[cfg(target_os = "macos")]
        {
            Self::ReturnNil
        }
        #[cfg(not(target_os = "macos"))]
        {
            Self::ReturnT
        }
    }

    const fn lisp_value(self) -> Value {
        match self {
            Self::ReturnNil => Value::NIL,
            Self::ReturnT => Value::T,
        }
    }
}

/// Restack two already-validated live GUI frames (`frame` above or below
/// `sibling`), routing top-level frames to the native platform host and child
/// frames to `FrameManager`.
pub(crate) fn gui_frame_restack_live(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    frame: FrameId,
    sibling: FrameId,
    above: bool,
    mismatched_parent: MismatchedParentRestackOutcome,
) -> EvalResult {
    use crate::window::DisplayFrameManagerExt;
    let frames = eval.frame_manager();
    let parent = frames.frame_parent_id(frame);
    if parent != frames.frame_parent_id(sibling) {
        return Ok(mismatched_parent.lisp_value());
    }
    if parent.is_none() {
        eval.platform_restack_frame(frame, sibling, above)?;
    } else {
        eval.frame_manager_mut()
            .restack_child_frame(frame, sibling, above);
        eval.invalidate_redisplay();
    }
    Ok(Value::T)
}

/// Shared implementation for `neomacs-frame-restack`, `ns-frame-restack`, and
/// `w32-frame-restack` (GNU `src/nsfns.m:1657`, `src/w32fns.c:9664`).
pub(crate) fn gui_frame_restack(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    name: &'static str,
    args: &[Value],
    mismatched_parent: MismatchedParentRestackOutcome,
) -> EvalResult {
    expect_args_range(name, args, 2, 3)?;
    let domain = crate::emacs_core::window_cmds::FrameDomain::Live;
    let frame = resolve_frame_id(eval, args.first(), domain)?;
    let sibling = resolve_frame_id(eval, args.get(1), domain)?;
    let above = args.get(2).is_some_and(|above| above.is_truthy());

    let frames = eval.frame_manager();
    let has_window = |id| {
        frames
            .get(id)
            .is_some_and(|frame| frame.effective_window_system().is_some())
    };
    if !has_window(frame) || !has_window(sibling) {
        return Err(signal(
            LispCondition::Error,
            vec![Value::string("Cannot restack frames")],
        ));
    }
    gui_frame_restack_live(eval, frame, sibling, above, mismatched_parent)
}

/// `raise-frame` for a live frame (GNU `src/frame.c:3667-3683`).
pub fn raise_frame(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    frame: FrameId,
) -> Result<(), Flow> {
    crate::emacs_core::frame::set_frame_visibility(
        eval,
        frame,
        crate::window::FrameVisibility::Visible,
    )?;
    raise_or_lower_frame(eval, frame, true)
}

/// `lower-frame` for a live frame (GNU `src/frame.c:3686-3699`).
pub fn lower_frame(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    frame: FrameId,
) -> Result<(), Flow> {
    raise_or_lower_frame(eval, frame, false)
}

/// GNU `w32_raise_frame` (`src/w32term.c:7415`) suppresses activation when
/// `w32-grab-focus-on-raise` is nil.
pub(crate) fn top_level_raise_requests_focus(
    accepts_focus: bool,
    w32_grab_focus_on_raise: Option<Value>,
) -> bool {
    accepts_focus && w32_grab_focus_on_raise.is_none_or(|value| value.is_truthy())
}

/// GNU's `frame_raise_lower_hook`. A child frame moves among its siblings on
/// every kind of terminal (`tty_raise_lower_frame`, `src/dispnew.c:3469`), and
/// a top-level frame moves only if it has a window.
fn raise_or_lower_frame(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    id: FrameId,
    raise: bool,
) -> Result<(), Flow> {
    use crate::window::DisplayFrameManagerExt;
    let Some(frame) = eval.frame_manager().get(id) else {
        return Ok(());
    };
    let has_window = frame.effective_window_system().is_some();
    let accepts_focus = !frame.no_accept_focus;
    if let Some(parent) = eval.frame_manager().frame_parent_id(id) {
        let frames = eval.frame_manager_mut();
        // `tty_raise_lower_frame` gives a lowered frame the same z-order as
        // the lowest sibling. A window goes below that sibling.
        let lowest = (has_window && !raise)
            .then(|| frames.direct_children_top_to_bottom(parent).last().copied())
            .flatten();
        match lowest {
            Some(lowest) => frames.restack_child_frame(id, lowest, false),
            None => frames.raise_or_lower_child_frame(id, raise),
        }
        eval.invalidate_redisplay();
        // GNU makes the raised child the key window (`ns_raise_frame`). Here
        // the child is drawn in its root's window, so only the keyboard target
        // inside that window changes.
        #[cfg(target_os = "macos")]
        if raise
            && has_window
            && accepts_focus
            && let Some(root) = eval.frame_manager().root_frame_id(id)
        {
            use neovm_eval::emacs_core::eval::frame_host;
            eval.frame_host(frame_host::FrameHostRequest::Focus {
                target: frame_host::FrameFocusTarget::Child {
                    root_frame: root.0,
                    child_frame: id.0,
                },
                activation: frame_host::FrameFocusActivation::LogicalOnly,
            })?;
        }
        return Ok(());
    }
    if !has_window {
        return Ok(());
    }
    if raise {
        let w32_grab_focus_on_raise = {
            #[cfg(target_os = "windows")]
            {
                neovm_eval::emacs_core::builtins::misc_eval::dynamic_or_global_symbol_value(
                    eval,
                    "w32-grab-focus-on-raise",
                )
            }
            #[cfg(not(target_os = "windows"))]
            {
                None
            }
        };
        let focus = top_level_raise_requests_focus(accepts_focus, w32_grab_focus_on_raise);
        eval.platform_raise_frame(id, focus)
    } else {
        eval.platform_lower_frame(id)
    }
}

/// `(neomacs-frame-list-z-order &optional DISPLAY)` — unified Neomacs `'neo`
/// frame stacking query used by `frame-list-z-order` across macOS, Wayland,
/// and Windows.
pub(crate) fn builtin_neomacs_frame_list_z_order(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("neomacs-frame-list-z-order", args, 1)?;
    let ancestor = args
        .first()
        .and_then(|terminal| terminal.as_frame_id())
        .map(FrameId)
        .filter(|frame| eval.frame_manager().get(*frame).is_some());
    gui_frame_list_z_order(eval, ancestor, FrameZOrderScope::for_current_platform())
}

/// `(neomacs-frame-restack FRAME1 FRAME2 &optional ABOVE)` — unified Neomacs
/// `'neo` frame restack primitive used by `frame-restack` across macOS,
/// Wayland, and Windows.
pub(crate) fn builtin_neomacs_frame_restack(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    gui_frame_restack(
        eval,
        "neomacs-frame-restack",
        args,
        MismatchedParentRestackOutcome::for_current_platform(),
    )
}

/// `(ns-frame-list-z-order &optional TERMINAL)`, GNU `src/nsfns.m:1626`.
#[cfg(target_os = "macos")]
pub(crate) fn builtin_ns_frame_list_z_order(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("ns-frame-list-z-order", args, 1)?;
    let ancestor = args
        .first()
        .and_then(|terminal| terminal.as_frame_id())
        .map(FrameId)
        .filter(|frame| eval.frame_manager().get(*frame).is_some());
    gui_frame_list_z_order(eval, ancestor, FrameZOrderScope::IncludeDescendants)
}

/// `(ns-frame-restack FRAME1 FRAME2 &optional ABOVE)`, GNU `src/nsfns.m:1657`
/// and `restackWindow:above:` (`src/nsterm.m:10084`).
#[cfg(target_os = "macos")]
pub(crate) fn builtin_ns_frame_restack(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    gui_frame_restack(
        eval,
        "ns-frame-restack",
        args,
        MismatchedParentRestackOutcome::ReturnNil,
    )
}

/// `(tty-frame-at X Y)` -> (FRAME CX CY), respecting TTY child-frame z-order.
#[doc(hidden)]
pub fn builtin_tty_frame_at(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("tty-frame-at", &args, 2)?;
    let (Some(x), Some(y)) = (args[0].as_fixnum(), args[1].as_fixnum()) else {
        return Ok(Value::NIL);
    };
    let Some(selected) = eval.frame_manager().selected_frame().map(|frame| frame.id) else {
        return Ok(Value::NIL);
    };
    let mut frames = eval
        .frame_manager()
        .frames_in_reverse_z_order(selected, crate::window::RenderFrameVisibility::VisibleOnly);
    frames.reverse();
    for fid in frames {
        let Some(frame) = eval.frame_manager().get(fid) else {
            continue;
        };
        let (fx, fy) = frame_root_position(&eval.frame_manager(), fid);
        let width = i64::from(frame.width);
        let height = i64::from(frame.height);
        let is_child = frame.parent_frame.as_frame_id().is_some();

        if is_child && !frame.undecorated {
            if fy - 1 <= y && y <= fy + height && (x == fx - 1 || x == fx + width) {
                return Ok(Value::list(vec![
                    Value::make_frame(fid.0),
                    Value::fixnum(x - fx),
                    Value::fixnum(y - fy),
                ]));
            }
            if fx - 1 <= x && x <= fx + width && (y == fy - 1 || y == fy + height) {
                return Ok(Value::list(vec![
                    Value::make_frame(fid.0),
                    Value::fixnum(x - fx),
                    Value::fixnum(y - fy),
                ]));
            }
        }

        if fx <= x && x < fx + width && fy <= y && y < fy + height {
            return Ok(Value::list(vec![
                Value::make_frame(fid.0),
                Value::fixnum(x - fx),
                Value::fixnum(y - fy),
            ]));
        }
    }
    Ok(Value::NIL)
}

/// `(set-frame-selected-window FRAME WINDOW &optional NORECORD)` -> WINDOW.
#[doc(hidden)]
pub fn builtin_set_frame_selected_window(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_min_args("set-frame-selected-window", &args, 2)?;
    expect_max_args("set-frame-selected-window", &args, 3)?;
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    let fid = resolve_frame_id_in_state(
        frames,
        &mut buffers,
        args.first(),
        crate::emacs_core::window_cmds::FrameDomain::Live,
    )?;
    let wid = match window_id_from_designator(&args[1]) {
        Some(wid) => {
            if eval.frame_manager().find_window_frame_id(wid).is_none() {
                return Err(signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("window-live-p"), args[1]],
                ));
            }
            wid
        }
        None => {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("window-live-p"), args[1]],
            ));
        }
    };
    let window_fid = eval
        .frame_manager()
        .find_window_frame_id(wid)
        .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
    if window_fid != fid {
        return Err(signal(
            "error",
            vec![Value::string(
                "In `set-frame-selected-window', WINDOW is not on FRAME",
            )],
        ));
    }
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    let selected_fid = ensure_selected_frame_id_in_state(frames, &mut buffers);
    if fid == selected_fid {
        return match args.get(2) {
            Some(&norecord) => builtin_select_window(eval, &[window_value(wid), norecord]),
            None => builtin_select_window(eval, &[window_value(wid)]),
        };
    }

    let frame = eval
        .frame_manager_mut()
        .get_mut(fid)
        .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
    // GNU `Fset_frame_selected_window` does NOT touch
    // `frame->old_selected_window`. The "old" snapshot is
    // updated only by `window_change_record` (GNU
    // `src/window.c:3954-3990`) at redisplay time. neomacs's
    // analog runs from `frame_window_hook_record_from_live_state`
    // in `builtins/hooks.rs`. Window audit Critical 8.
    frame.selected_window = wid;
    Ok(window_value(wid))
}
/// `(frame-first-window &optional FRAME-OR-WINDOW)` -> first window on frame.
#[doc(hidden)]
pub fn builtin_frame_first_window(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_max_args("frame-first-window", &args, 1)?;
    let fid = resolve_frame_or_window_frame_id_in_state(
        frames,
        &mut buffers,
        args.first(),
        crate::emacs_core::window_cmds::FrameDomain::Live,
    )?;
    let frame = frames
        .get(fid)
        .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
    let first = frame
        .window_list()
        .first()
        .copied()
        .unwrap_or(frame.selected_window);
    Ok(window_value(first))
}
/// `(frame-root-window &optional FRAME-OR-WINDOW)` -> root window on frame.
#[doc(hidden)]
pub fn builtin_frame_root_window(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_max_args("frame-root-window", &args, 1)?;
    let fid = resolve_frame_or_window_frame_id_in_state(
        frames,
        &mut buffers,
        args.first(),
        crate::emacs_core::window_cmds::FrameDomain::Live,
    )?;
    let frame = frames
        .get(fid)
        .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
    Ok(window_value(frame.root_window().id()))
}
/// `(minibuffer-window &optional FRAME)` -> minibuffer window of FRAME.
#[doc(hidden)]
pub fn builtin_minibuffer_window(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_max_args("minibuffer-window", &args, 1)?;
    let fid = resolve_frame_id_in_state(
        frames,
        &mut buffers,
        args.first(),
        crate::emacs_core::window_cmds::FrameDomain::Live,
    )?;
    let frame = frames
        .get(fid)
        .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
    match frame.minibuffer_window {
        Some(wid) => Ok(window_value(wid)),
        None => Ok(Value::NIL),
    }
}
/// `(window-minibuffer-p &optional WINDOW)` -> t when WINDOW is minibuffer.
#[doc(hidden)]
pub fn builtin_window_minibuffer_p(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_max_args("window-minibuffer-p", &args, 1)?;
    let (fid, wid) = resolve_window_id_with_pred_in_state(
        frames,
        &mut buffers,
        args.first(),
        WindowDomain::Valid,
    )?;
    let is_minibuffer = frames
        .get(fid)
        .is_some_and(|frame| frame.minibuffer_window == Some(wid));
    Ok(Value::bool_val(is_minibuffer))
}

/// `(minibuffer-selected-window)` -> selected window active at minibuffer entry.
#[doc(hidden)]
pub fn builtin_minibuffer_selected_window(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("minibuffer-selected-window", &args, 0)?;
    Ok(eval
        .minibuffer_selected_window_id()
        .map(window_value)
        .unwrap_or(Value::NIL))
}

/// `(active-minibuffer-window)` -> nil in batch.
#[doc(hidden)]
pub fn builtin_active_minibuffer_window(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("active-minibuffer-window", &args, 0)?;
    Ok(active_minibuffer_window_id(eval)
        .map(window_value)
        .unwrap_or(Value::NIL))
}

fn active_minibuffer_window_id(eval: &neovm_eval::emacs_core::eval::Context) -> Option<WindowId> {
    eval.active_minibuffer_window_id()
}
/// `(window-frame &optional WINDOW)` -> frame of WINDOW.
#[doc(hidden)]
pub fn builtin_window_frame(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_max_args("window-frame", &args, 1)?;
    // GNU `Fwindow_frame` calls `decode_valid_window` (window.c:342-348).
    // `WINDOW_VALID_P` requires non-nil contents (window.h:1188-1194).
    // `delete_all_child_windows` nils contents (window.c:8136-8153), so a
    // window of a deleted frame signals `window-valid-p`.
    let (fid, _) = resolve_window_id_with_pred_in_state(
        frames,
        &mut buffers,
        args.first(),
        WindowDomain::Valid,
    )?;
    Ok(Value::make_frame(fid.0))
}
/// `(window-buffer &optional WINDOW)` -> buffer object.
#[doc(hidden)]
pub fn builtin_window_buffer(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_max_args("window-buffer", &args, 1)?;
    let resolve_buffer = |frames: &FrameManager, fid: FrameId, wid: WindowId| -> EvalResult {
        let w = get_leaf(frames, fid, wid)?;
        match w.buffer_id() {
            Some(bid) => Ok(Value::make_buffer(bid)),
            None => Ok(Value::NIL),
        }
    };

    if args.first().is_none_or(|v| v.is_nil()) {
        let (fid, wid) = resolve_window_id_with_pred_in_state(
            frames,
            &mut buffers,
            args.first(),
            WindowDomain::Any,
        )?;
        return resolve_buffer(frames, fid, wid);
    }
    let val = args.first().unwrap();
    let Some(wid) = window_id_from_designator(val) else {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("windowp"), *val],
        ));
    };
    if let Some(fid) = frames.find_window_frame_id(wid) {
        return resolve_buffer(frames, fid, wid);
    }
    if frames.is_window_object_id(wid) {
        return Ok(Value::NIL);
    }
    Err(signal(
        LispCondition::WrongTypeArgument,
        vec![Value::symbol("windowp"), *val],
    ))
}
/// `(window-display-table &optional WINDOW)` -> display table or nil.
#[doc(hidden)]
pub fn builtin_window_display_table(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_max_args("window-display-table", &args, 1)?;
    let _ = ensure_selected_frame_id_in_state(frames, &mut buffers);
    let (_fid, wid) = resolve_window_id_with_pred_in_state(
        frames,
        &mut buffers,
        args.first(),
        WindowDomain::Live,
    )?;
    Ok(frames.window_display_table(wid))
}
/// `(set-window-display-table WINDOW TABLE)` -> TABLE.
#[doc(hidden)]
pub fn builtin_set_window_display_table(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_args("set-window-display-table", &args, 2)?;
    let _ = ensure_selected_frame_id_in_state(frames, &mut buffers);
    let (_fid, wid) = resolve_window_id_with_pred_in_state(
        frames,
        &mut buffers,
        args.first(),
        WindowDomain::Live,
    )?;
    let table = args[1];
    frames.set_window_display_table(wid, table);
    Ok(table)
}
/// `(window-cursor-type &optional WINDOW)` -> cursor type object.
#[doc(hidden)]
pub fn builtin_window_cursor_type(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_max_args("window-cursor-type", &args, 1)?;
    let _ = ensure_selected_frame_id_in_state(frames, &mut buffers);
    let (_fid, wid) = resolve_window_id_with_pred_in_state(
        frames,
        &mut buffers,
        args.first(),
        WindowDomain::Live,
    )?;
    Ok(frames.window_cursor_type(wid))
}
/// `(set-window-cursor-type WINDOW TYPE)` -> TYPE.
///
/// Mirrors GNU `src/window.c:8601-8635 (Fset_window_cursor_type)`,
/// which validates TYPE before storing it on the window. The
/// allowed shapes are:
///
///   nil | t | box | hollow | bar | hbar
///   (box . INTEGERP)  (bar . INTEGERP)  (hbar . INTEGERP)
///
/// Anything else triggers `(error "Invalid cursor type")`. Cursor
/// audit Finding 3 in `drafts/cursor-audit.md`: this builtin used
/// to silently accept any value, which made invalid Lisp typos
/// (e.g. a number, a random symbol, a cons with a non-integer
/// width) look correct until the renderer hit them.
#[doc(hidden)]
pub fn builtin_set_window_cursor_type(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_args("set-window-cursor-type", &args, 2)?;
    let _ = ensure_selected_frame_id_in_state(frames, &mut buffers);
    let (_fid, wid) = resolve_window_id_with_pred_in_state(
        frames,
        &mut buffers,
        args.first(),
        WindowDomain::Live,
    )?;
    let cursor_type = args[1];

    if !is_valid_cursor_type(cursor_type) {
        return Err(neovm_value::error::signal(
            "error",
            vec![Value::string("Invalid cursor type")],
        ));
    }

    frames.set_window_cursor_type(wid, cursor_type);
    // GNU window.c:8658 marks even a same-value cursor assignment.
    eval.gnu_mark_window_redisplay(wid);
    Ok(cursor_type)
}

#[doc(hidden)]
pub fn builtin_window_cursor_info(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_max_args("window-cursor-info", &args, 1)?;
    let _ = ensure_selected_frame_id_in_state(frames, &mut buffers);
    let (fid, wid) = resolve_window_id_with_pred_in_state(
        frames,
        &mut buffers,
        args.first(),
        WindowDomain::Live,
    )?;
    let Some(frame) = frames.get(fid) else {
        return Ok(Value::NIL);
    };
    let Some(window) = frame.find_window(wid) else {
        return Ok(Value::NIL);
    };
    let Some(display) = window.display() else {
        return Ok(Value::NIL);
    };
    if !display.phys_cursor_on_p || display.cursor_off_p {
        return Ok(Value::NIL);
    }
    let Some(cursor) = display.phys_cursor.as_ref() else {
        return Ok(Value::NIL);
    };
    Ok(Value::vector(vec![
        frames.window_cursor_type(wid),
        Value::fixnum(cursor.x),
        Value::fixnum(cursor.y),
        Value::fixnum(cursor.width),
        Value::fixnum(cursor.height),
        Value::fixnum(cursor.ascent),
    ]))
}

/// Returns true if VALUE is a legal `cursor-type` per GNU
/// `src/window.c:8616-8626`.
fn is_valid_cursor_type(value: Value) -> bool {
    if value.is_nil() || value == Value::T {
        return true;
    }
    if CursorTypeSymbol::from_symbol_value(&value).is_some() {
        return true;
    }
    if matches!(value.kind(), neovm_value::value::ValueKind::Cons) {
        let head_ok = value
            .cons_car()
            .as_bare_symbol_name()
            .and_then(CursorTypeSymbol::from_symbol_name)
            .is_some_and(CursorTypeSymbol::accepts_width_tail);
        let tail = value.cons_cdr();
        let tail_ok = tail.is_integer();
        return head_ok && tail_ok;
    }
    false
}
/// `(window-parameter WINDOW PARAMETER)` -> window parameter or nil.
#[doc(hidden)]
pub fn builtin_window_parameter(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_args("window-parameter", &args, 2)?;
    let _ = ensure_selected_frame_id_in_state(frames, &mut buffers);
    let wid = resolve_window_object_id_with_pred_in_state(
        frames,
        &mut buffers,
        args.first(),
        WindowDomain::Any,
    )?;
    Ok(frames.window_parameter(wid, &args[1]).unwrap_or(Value::NIL))
}
/// `(set-window-parameter WINDOW PARAMETER VALUE)` -> VALUE.
#[doc(hidden)]
pub fn builtin_set_window_parameter(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let symbol_mode = eval.symbol_mode();
    expect_args("set-window-parameter", &args, 3)?;
    let gnu_filtered_parameter = args[1].as_symbol_id(symbol_mode).is_some_and(|parameter| {
        eval.obarray()
            .get_property_id(parameter, intern(":filtered"))
            == Some(Value::T)
    }) && eval
        .special_variable_value_by_id(intern("window-auto-redraw-on-parameter-change"))
        .is_none_or(|enabled| enabled.is_truthy());
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    let _ = ensure_selected_frame_id_in_state(frames, &mut buffers);
    let wid = resolve_window_object_id_with_pred_in_state(
        frames,
        &mut buffers,
        args.first(),
        WindowDomain::Any,
    )?;
    let value = args[2];
    let redraw_frame = if gnu_filtered_parameter
        && frames.window_parameter(wid, &args[1]).unwrap_or(Value::NIL) != value
    {
        frames.find_window_frame_id(wid).filter(|frame| {
            frames
                .get(*frame)
                .is_some_and(|frame| frame.effective_window_system().is_some())
        })
    } else {
        None
    };
    // This owner runs before setting the alist, as GNU does. No Lisp callback
    // or allocation safepoint occurs while reading the existing parameter.
    if let Some(frame) = redraw_frame {
        crate::emacs_core::dispnew::pure::publish_gnu_frame_redraw(eval, frame);
    }
    eval.frame_manager_mut()
        .set_window_parameter(wid, args[1], value);
    // A window parameter named after one of the chrome formats OVERRIDES the
    // buffer-local value (`eval_status_line_format_value` consults the window
    // parameter first), so setting one changes this window's chrome with none
    // of the buffer-scoped triggers firing. GNU has no such override and so
    // needs no equivalent; here it is a window-scoped dirty event, the same
    // shape as `set-window-start`.
    if let Some(name) = args[1].as_symbol_name(symbol_mode)
        && neovm_edit::buffer::buffer::variable_affects_chrome(name)
    {
        eval.mark_chrome_dirty_window(wid);
    }
    Ok(value)
}
/// `(window-parameters &optional WINDOW)` -> alist of parameters.
#[doc(hidden)]
pub fn builtin_window_parameters(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_max_args("window-parameters", &args, 1)?;
    let _ = ensure_selected_frame_id_in_state(frames, &mut buffers);
    let (_fid, wid) = resolve_window_id_with_pred_in_state(
        frames,
        &mut buffers,
        args.first(),
        WindowDomain::Valid,
    )?;
    Ok(frames.window_parameters_alist(wid))
}
/// `(window-parent &optional WINDOW)` -> parent window or nil.
#[doc(hidden)]
pub fn builtin_window_parent(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_max_args("window-parent", &args, 1)?;
    let _ = ensure_selected_frame_id_in_state(frames, &mut buffers);
    let (fid, wid) = resolve_window_id_with_pred_in_state(
        frames,
        &mut buffers,
        args.first(),
        WindowDomain::Valid,
    )?;
    let Some(frame) = frames.get(fid) else {
        return Err(signal("error", vec![Value::string("Frame not found")]));
    };
    Ok(window_parent_id(frame, wid).map_or(Value::NIL, window_value))
}
/// `(window-top-child &optional WINDOW)` -> top child for vertical combinations.
#[doc(hidden)]
pub fn builtin_window_top_child(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_max_args("window-top-child", &args, 1)?;
    let _ = ensure_selected_frame_id_in_state(frames, &mut buffers);
    let (fid, wid) = resolve_window_id_with_pred_in_state(
        frames,
        &mut buffers,
        args.first(),
        WindowDomain::Valid,
    )?;
    let Some(frame) = frames.get(fid) else {
        return Err(signal("error", vec![Value::string("Frame not found")]));
    };
    Ok(
        window_first_child_id(frame, wid, SplitDirection::Vertical)
            .map_or(Value::NIL, window_value),
    )
}
/// `(window-left-child &optional WINDOW)` -> left child for horizontal combinations.
#[doc(hidden)]
pub fn builtin_window_left_child(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_max_args("window-left-child", &args, 1)?;
    let _ = ensure_selected_frame_id_in_state(frames, &mut buffers);
    let (fid, wid) = resolve_window_id_with_pred_in_state(
        frames,
        &mut buffers,
        args.first(),
        WindowDomain::Valid,
    )?;
    let Some(frame) = frames.get(fid) else {
        return Err(signal("error", vec![Value::string("Frame not found")]));
    };
    Ok(
        window_first_child_id(frame, wid, SplitDirection::Horizontal)
            .map_or(Value::NIL, window_value),
    )
}
/// `(window-next-sibling &optional WINDOW)` -> next sibling or nil.
#[doc(hidden)]
pub fn builtin_window_next_sibling(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_max_args("window-next-sibling", &args, 1)?;
    let _ = ensure_selected_frame_id_in_state(frames, &mut buffers);
    let (fid, wid) = resolve_window_id_with_pred_in_state(
        frames,
        &mut buffers,
        args.first(),
        WindowDomain::Valid,
    )?;
    let Some(frame) = frames.get(fid) else {
        return Err(signal("error", vec![Value::string("Frame not found")]));
    };
    Ok(window_next_sibling_id(frame, wid).map_or(Value::NIL, window_value))
}
/// `(window-prev-sibling &optional WINDOW)` -> previous sibling or nil.
#[doc(hidden)]
pub fn builtin_window_prev_sibling(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_max_args("window-prev-sibling", &args, 1)?;
    let _ = ensure_selected_frame_id_in_state(frames, &mut buffers);
    let (fid, wid) = resolve_window_id_with_pred_in_state(
        frames,
        &mut buffers,
        args.first(),
        WindowDomain::Valid,
    )?;
    let Some(frame) = frames.get(fid) else {
        return Err(signal("error", vec![Value::string("Frame not found")]));
    };
    Ok(window_prev_sibling_id(frame, wid).map_or(Value::NIL, window_value))
}
/// `(window-normal-size &optional WINDOW HORIZONTAL)` -> proportional size.
///
/// Mirrors GNU `src/window.c:973`:
///
///   return NILP (horizontal) ? w->normal_lines : w->normal_cols;
///
/// The persistent `normal_lines` and `normal_cols` slots are
/// stored on `Window::Leaf` / `Window::Internal` (initialized to
/// 1.0, updated by `window-resize-apply` from `new_normal`). See
/// audit Critical 7 in `drafts/window-system-audit.md`.
#[doc(hidden)]
pub fn builtin_window_normal_size(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_max_args("window-normal-size", &args, 2)?;
    let _ = ensure_selected_frame_id_in_state(frames, &mut buffers);
    let (fid, wid) = resolve_window_id_with_pred_in_state(
        frames,
        &mut buffers,
        args.first(),
        WindowDomain::Valid,
    )?;
    let horizontal = args.get(1).is_some_and(|v| v.is_truthy());
    let Some(frame) = frames.get(fid) else {
        return Err(signal("error", vec![Value::string("Frame not found")]));
    };
    let window = frame
        .find_window(wid)
        .ok_or_else(|| signal("error", vec![Value::string("Window not found")]))?;
    Ok(if horizontal {
        window.normal_cols()
    } else {
        window.normal_lines()
    })
}
/// `(window-start &optional WINDOW)` -> integer position.
#[doc(hidden)]
pub fn builtin_window_start(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_max_args("window-start", &args, 1)?;
    let (fid, wid) = resolve_window_id_with_pred_in_state(
        frames,
        &mut buffers,
        args.first(),
        WindowDomain::Live,
    )?;
    let w = get_leaf(frames, fid, wid)?;
    match w {
        Window::Leaf {
            window_start,
            position_markers,
            ..
        } => {
            // GNU `Fwindow_start` (`src/window.c:1927`) returns `Fmarker_position (w->start)`,
            // which is `nil` when `w->start` was unchained by `(set-window-start W nil)`.
            if let Some(markers) = position_markers.attached()
                && markers
                    .start()
                    .root()
                    .as_marker_data()
                    .is_some_and(|data| data.buffer_id().is_none())
            {
                return Ok(Value::NIL);
            }
            Ok(Value::fixnum(window_start.as_i64()))
        }
        _ => Ok(Value::fixnum(0)),
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WindowEndQueryPolicy {
    LastPresented,
    EnsureCurrent,
}

fn current_buffer_z(
    buffers: &BufferManager,
    buffer_id: BufferId,
    fallback: LispCharPos1,
) -> LispCharPos1 {
    buffers
        .get(buffer_id)
        .map(|buffer| {
            LispCharPos1::from_one_based_usize(buffer.point_max_char_pos().get().saturating_add(1))
        })
        .unwrap_or(fallback)
}

/// Resolve GNU `window-end` semantics behind one typed query seam.
///
/// `EnsureCurrent` delegates to the frontend's synchronous layout adapter,
/// which runs the same row producer as redisplay. A missing adapter behaves
/// like GNU's noninteractive/initial-frame case and returns the last recorded
/// value. A busy adapter signals instead of disguising stale state as an
/// updated answer; there is no second approximation algorithm.
fn query_window_end(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    fid: FrameId,
    wid: WindowId,
    policy: WindowEndQueryPolicy,
) -> EvalResult {
    let noninteractive = eval.noninteractive();
    let frame_initial = eval
        .frame_manager()
        .get(fid)
        .is_some_and(|frame| frame.initial);
    let (window_start, buffer_id, window_end) = match get_leaf(&eval.frame_manager(), fid, wid)? {
        Window::Leaf {
            window_start,
            buffer_id,
            window_end,
            ..
        } => (*window_start, *buffer_id, *window_end),
        Window::Internal { .. } => return Ok(Value::NIL),
    };
    let buffer_z = current_buffer_z(&eval.edit.buffers, buffer_id, window_start);
    let stored_end = window_end.charpos_from_z(buffer_z);
    if policy == WindowEndQueryPolicy::LastPresented || noninteractive || frame_initial {
        return Ok(Value::fixnum(stored_end.as_i64()));
    }
    if window_end.is_current()
        && eval
            .gnu_current_matrix_snapshot(fid, wid, buffer_id)
            .is_some()
    {
        // GNU Fwindow_end only constructs a stack-local iterator when the
        // window's accepted end is no longer accurate. The row-production
        // token remains separate and can already be stale after chrome.
        return Ok(Value::fixnum(stored_end.as_i64()));
    }

    match eval.query_window_layout(fid, wid)? {
        crate::window::WindowLayoutQueryOutcome::Ready(query) => {
            return Ok(Value::fixnum(query.end().as_i64()));
        }
        crate::window::WindowLayoutQueryOutcome::Unavailable => {}
        crate::window::WindowLayoutQueryOutcome::LayoutBusy => {
            return Err(signal(
                LispCondition::Error,
                vec![Value::string(
                    "Window layout query reentered an active layout callback",
                )],
            ));
        }
        crate::window::WindowLayoutQueryOutcome::Failed(failure) => {
            return Err(signal(
                LispCondition::Error,
                vec![Value::string(failure.message())],
            ));
        }
    }

    Ok(Value::fixnum(stored_end.as_i64()))
}

/// `(window-end &optional WINDOW UPDATE)` -> integer position.
#[doc(hidden)]
pub fn builtin_window_end(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("window-end", &args, 2)?;
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    let (fid, wid) = resolve_window_id_with_pred_in_state(
        frames,
        &mut buffers,
        args.first(),
        crate::emacs_core::window_cmds::WindowDomain::Live,
    )?;
    let policy = if args.get(1).is_some_and(|arg| !arg.is_nil()) {
        WindowEndQueryPolicy::EnsureCurrent
    } else {
        WindowEndQueryPolicy::LastPresented
    };
    query_window_end(eval, fid, wid, policy)
}
/// `(window-point &optional WINDOW)` -> integer position.
#[doc(hidden)]
pub fn builtin_window_point(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_max_args("window-point", &args, 1)?;
    let (fid, wid) = resolve_window_id_with_pred_in_state(
        frames,
        &mut buffers,
        args.first(),
        WindowDomain::Live,
    )?;
    let w = get_leaf(frames, fid, wid)?;
    match w {
        Window::Leaf {
            buffer_id, point, ..
        } => {
            let selected_live_window = frames
                .selected_frame()
                .is_some_and(|frame| frame.id == fid && frame.selected_window == wid);
            if selected_live_window && let Some(buffer) = buffers.get(*buffer_id) {
                return Ok(Value::fixnum(
                    buffer.point_char_pos().get().saturating_add(1) as i64,
                ));
            }
            Ok(Value::fixnum(point.as_i64()))
        }
        _ => Ok(Value::fixnum(0)),
    }
}
/// `(set-window-start WINDOW POS &optional NOFORCE)` -> POS.
#[doc(hidden)]
pub fn builtin_set_window_start(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_min_args("set-window-start", &args, 2)?;
    expect_max_args("set-window-start", &args, 3)?;
    let chrome_dirty_window;
    let result = {
        let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
        let (fid, wid) = resolve_window_id_with_pred_in_state(
            frames,
            &mut buffers,
            args.first(),
            WindowDomain::Live,
        )?;
        // GNU `Fset_window_start` (`src/window.c:1962-1974`) passes POS to
        // `set_marker_restricted`, which accepts `nil` (unchaining `w->start`)
        // in addition to an integer or marker.
        let pos = if args[1].is_nil() {
            None
        } else {
            Some(parse_integer_or_marker_arg(&args[1])?)
        };
        // GNU Fset_window_start: w->force_start = !NILP (noforce) ? 0 : 1 —
        // an explicit start is honored by the next redisplay (point moves
        // into the window if needed) unless NOFORCE asks for the soft mode.
        let force_start_p = args.get(2).is_none_or(|noforce| noforce.is_nil());
        // GNU `Fset_window_start` calls `wset_update_mode_line (w)`
        // (window.c:1969): a moved window start changes `%p`/`%l`, and it is
        // window-scoped, not buffer-scoped.
        chrome_dirty_window = Some(wid);
        let is_minibuffer = frames
            .get(fid)
            .is_some_and(|frame| frame.minibuffer_window == Some(wid));
        match pos {
            None => {
                if !is_minibuffer
                    && let Some(window) = frames
                        .get_mut(fid)
                        .and_then(|frame| frame.find_window_mut(wid))
                {
                    crate::window::window_markers::clear_window_start_with_marker(
                        &mut buffers,
                        window,
                    );
                    set_window_force_start(window, force_start_p);
                }
                Value::NIL
            }
            Some(IntegerOrMarkerArg::Int(pos)) => {
                if !is_minibuffer
                    && let Some(clamped) =
                        clamped_window_position_in_state(frames, &buffers, fid, wid, pos)
                    && let Some(window) = frames
                        .get_mut(fid)
                        .and_then(|frame| frame.find_window_mut(wid))
                {
                    crate::window::window_markers::set_window_start_with_marker(
                        &mut buffers,
                        window,
                        clamped,
                    );
                    set_window_force_start(window, force_start_p);
                }
                Value::fixnum(pos)
            }
            Some(IntegerOrMarkerArg::Marker { raw, position }) => {
                if !is_minibuffer {
                    let clamped = position.and_then(|pos| {
                        clamped_window_position_in_state(frames, &buffers, fid, wid, pos)
                    });
                    if let Some(window) = frames
                        .get_mut(fid)
                        .and_then(|frame| frame.find_window_mut(wid))
                    {
                        if let Some(clamped) = clamped {
                            crate::window::window_markers::set_window_start_with_marker(
                                &mut buffers,
                                window,
                                clamped,
                            );
                        } else if position.is_none() {
                            crate::window::window_markers::clear_window_start_with_marker(
                                &mut buffers,
                                window,
                            );
                        }
                        set_window_force_start(window, force_start_p);
                    }
                }
                raw
            }
        }
    };
    if let Some(window) = chrome_dirty_window {
        eval.mark_chrome_dirty_window(window);
        eval.gnu_mark_window_mode_line(window);
    }
    Ok(result)
}
fn set_window_force_start(window: &mut Window, force: bool) {
    if let Window::Leaf { force_start, .. } = window {
        *force_start = force;
    }
    // GNU `Fset_window_start` clears `w->window_end_valid` for every call,
    // NOFORCE or not (src/window.c:1970, "Bug#15957"): the recorded end
    // belongs to the rows the previous start produced, and the next
    // redisplay must not take it as evidence about the new start.  With
    // NOFORCE this used to keep the record current, so a start set near
    // EOB from a window that had shown an earlier page was recentered
    // around point instead of being displayed as GNU's "same window start"
    // branch does (src/xdisp.c:20972-21060) when point is visible from it.
    window.invalidate_window_end();
}

/// `(set-window-point WINDOW POS)` -> POS.
#[doc(hidden)]
pub fn builtin_set_window_point(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_args("set-window-point", &args, 2)?;
    let (fid, wid) = resolve_window_id_with_pred_in_state(
        frames,
        &mut buffers,
        args.first(),
        WindowDomain::Live,
    )?;
    let globally_selected = frames.selected_frame().map(|frame| frame.selected_window);
    let pos = parse_integer_or_marker_arg(&args[1])?;
    let is_minibuffer = frames
        .get(fid)
        .is_some_and(|frame| frame.minibuffer_window == Some(wid));
    let result = match pos {
        IntegerOrMarkerArg::Int(pos) => {
            if !is_minibuffer
                && let Some(clamped) =
                    clamped_window_position_in_state(frames, &buffers, fid, wid, pos)
            {
                let selected_live_window = globally_selected == Some(wid);
                let mut buffer_to_move = None;
                if let Some(window) = frames
                    .get_mut(fid)
                    .and_then(|frame| frame.find_window_mut(wid))
                {
                    let buffer_id = window.buffer_id();
                    crate::window::window_markers::set_window_point_with_marker(
                        &mut buffers,
                        window,
                        clamped,
                    );
                    if selected_live_window
                        && let Some(buffer_id) = buffer_id
                        && let Some(buffer) = buffers.get(buffer_id)
                    {
                        buffer_to_move =
                            Some((buffer_id, buffer.lisp_pos_to_emacs_byte_pos(clamped)));
                    }
                }
                if let Some((buffer_id, byte_pos)) = buffer_to_move {
                    let _ = buffers.goto_buffer_emacs_byte_pos(buffer_id, byte_pos);
                }
            }
            Ok(Value::fixnum(pos))
        }
        IntegerOrMarkerArg::Marker { raw, position } => {
            if is_minibuffer {
                return Ok(raw);
            }
            let pos = position.ok_or_else(|| {
                signal(
                    "error",
                    vec![Value::string("Marker does not point anywhere")],
                )
            })?;
            if let Some(clamped) = clamped_window_position_in_state(frames, &buffers, fid, wid, pos)
            {
                let selected_live_window = globally_selected == Some(wid);
                let mut buffer_to_move = None;
                if let Some(window) = frames
                    .get_mut(fid)
                    .and_then(|frame| frame.find_window_mut(wid))
                {
                    let buffer_id = window.buffer_id();
                    crate::window::window_markers::set_window_point_with_marker(
                        &mut buffers,
                        window,
                        clamped,
                    );
                    if selected_live_window
                        && let Some(buffer_id) = buffer_id
                        && let Some(buffer) = buffers.get(buffer_id)
                    {
                        buffer_to_move =
                            Some((buffer_id, buffer.lisp_pos_to_emacs_byte_pos(clamped)));
                    }
                }
                if let Some((buffer_id, byte_pos)) = buffer_to_move {
                    let _ = buffers.goto_buffer_emacs_byte_pos(buffer_id, byte_pos);
                }
                Ok(Value::fixnum(clamped.as_i64()))
            } else {
                Ok(Value::fixnum(1))
            }
        }
    };
    // GNU window.c:1929-1933 publishes only the nonselected marker path.
    if globally_selected != Some(wid) {
        eval.gnu_mark_window_redisplay(wid);
    }
    result
}
/// `(window-use-time &optional WINDOW)` -> integer.
#[doc(hidden)]
pub fn builtin_window_use_time(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_max_args("window-use-time", &args, 1)?;
    let _ = ensure_selected_frame_id_in_state(frames, &mut buffers);
    let (_fid, wid) = resolve_window_id_with_pred_in_state(
        frames,
        &mut buffers,
        args.first(),
        WindowDomain::Live,
    )?;
    Ok(Value::fixnum(frames.window_use_time(wid)))
}
/// `(window-bump-use-time &optional WINDOW)` -> integer or nil.
#[doc(hidden)]
pub fn builtin_window_bump_use_time(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_max_args("window-bump-use-time", &args, 1)?;
    let selected_fid = ensure_selected_frame_id_in_state(frames, &mut buffers);
    let selected_wid = frames
        .get(selected_fid)
        .map(|frame| frame.selected_window)
        .ok_or_else(|| signal("error", vec![Value::string("No selected frame")]))?;
    let target_wid = if args.first().is_none_or(|v| v.is_nil()) {
        selected_wid
    } else {
        let val = args.first().unwrap();
        match val.kind() {
            ValueKind::Veclike(VecLikeType::Window) => {
                let raw_id = val.as_window_id().unwrap();
                let wid = WindowId(raw_id);
                if frames.find_window_frame_id(wid).is_none() {
                    return Err(signal(
                        LispCondition::WrongTypeArgument,
                        vec![Value::symbol("window-live-p"), Value::make_window(raw_id)],
                    ));
                }
                wid
            }
            _ => {
                return Err(signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("window-live-p"), *val],
                ));
            }
        }
    };
    Ok(
        match frames.bump_window_use_time(selected_wid, target_wid) {
            Some(use_time) => Value::fixnum(use_time),
            None => Value::NIL,
        },
    )
}
/// `(window-old-point &optional WINDOW)` -> integer.
#[doc(hidden)]
pub fn builtin_window_old_point(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_max_args("window-old-point", &args, 1)?;
    let _ = ensure_selected_frame_id_in_state(frames, &mut buffers);
    let (fid, wid) = resolve_window_id_with_pred_in_state(
        frames,
        &mut buffers,
        args.first(),
        WindowDomain::Live,
    )?;
    let w = get_leaf(frames, fid, wid)?;
    match w {
        Window::Leaf { old_point, .. } => {
            Ok(Value::fixnum((*old_point).max(LispCharPos1::ONE).as_i64()))
        }
        _ => Ok(Value::fixnum(1)),
    }
}
/// `(window-old-buffer &optional WINDOW)` -> the buffer WINDOW last showed.
///
/// GNU decodes WINDOW with `decode_any_window` -- `CHECK_WINDOW`, the loosest
/// of its three decoders -- so the docstring can say "WINDOW can be any window
/// and defaults to the selected one" (`src/window.c`).  An internal window is
/// an answer (always nil), and so is a window that has since been DELETED;
/// only a non-window signals, and it signals `windowp`, not `window-live-p`.
///
/// The value is still a stub.  GNU answers from `w->old_buffer` and
/// `w->change_stamp`:
///
/// ```c
///   return (NILP (w->old_buffer)                                   ? Qnil
///           : (w->change_stamp != WINDOW_XFRAME (w)->change_stamp) ? Qt
///           : w->old_buffer);
/// ```
///
/// Neomacs keeps the equivalent of `old_buffer` -- `WindowHookSnapshot::buffer_id`
/// in `frame.window_hook_record`, written where GNU runs
/// `run_window_change_functions` -- but has no per-window change stamp to
/// decide the `t` arm, which GNU uses for a window restored from a window
/// configuration.  Wiring that up is tracked as Phase 4 of
/// `drafts/window-system-audit.md`; returning nil is what this build honestly
/// knows, and inventing a `t` here would report a distinction nothing behind
/// it can make.
#[doc(hidden)]
pub fn builtin_window_old_buffer(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_max_args("window-old-buffer", &args, 1)?;
    let _ = ensure_selected_frame_id_in_state(frames, &mut buffers);
    let window = resolve_window_object_id_with_pred_in_state(
        frames,
        &mut buffers,
        args.first(),
        WindowDomain::Any,
    )?;
    Ok(match frames.window_old_buffer(window) {
        crate::window::WindowOldBuffer::NeverRecorded => Value::NIL,
        crate::window::WindowOldBuffer::StaleEpoch => Value::T,
        crate::window::WindowOldBuffer::Recorded(buffer) => buffers
            .get(buffer)
            .map_or(Value::NIL, |_| Value::make_buffer(buffer)),
    })
}
/// `(window-prev-buffers &optional WINDOW)` -> previous buffer list or nil.
#[doc(hidden)]
pub fn builtin_window_prev_buffers(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_max_args("window-prev-buffers", &args, 1)?;
    let _ = ensure_selected_frame_id_in_state(frames, &mut buffers);
    let (_fid, wid) = resolve_window_id_with_pred_in_state(
        frames,
        &mut buffers,
        args.first(),
        WindowDomain::Live,
    )?;
    Ok(frames.window_prev_buffers(wid))
}
/// `(window-next-buffers &optional WINDOW)` -> next buffer list or nil.
#[doc(hidden)]
pub fn builtin_window_next_buffers(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_max_args("window-next-buffers", &args, 1)?;
    let _ = ensure_selected_frame_id_in_state(frames, &mut buffers);
    let (_fid, wid) = resolve_window_id_with_pred_in_state(
        frames,
        &mut buffers,
        args.first(),
        WindowDomain::Live,
    )?;
    Ok(frames.window_next_buffers(wid))
}
/// `(set-window-prev-buffers WINDOW PREV-BUFFERS)` -> PREV-BUFFERS.
#[doc(hidden)]
pub fn builtin_set_window_prev_buffers(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_args("set-window-prev-buffers", &args, 2)?;
    let _ = ensure_selected_frame_id_in_state(frames, &mut buffers);
    let (_fid, wid) = resolve_window_id_with_pred_in_state(
        frames,
        &mut buffers,
        args.first(),
        WindowDomain::Live,
    )?;
    let value = args[1];
    frames.set_window_prev_buffers(wid, value);
    Ok(value)
}
/// `(set-window-next-buffers WINDOW NEXT-BUFFERS)` -> NEXT-BUFFERS.
#[doc(hidden)]
pub fn builtin_set_window_next_buffers(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_args("set-window-next-buffers", &args, 2)?;
    let _ = ensure_selected_frame_id_in_state(frames, &mut buffers);
    let (_fid, wid) = resolve_window_id_with_pred_in_state(
        frames,
        &mut buffers,
        args.first(),
        WindowDomain::Live,
    )?;
    let value = args[1];
    frames.set_window_next_buffers(wid, value);
    Ok(value)
}

/// `(window-discard-buffer-from-window BUFFER WINDOW &optional ALL)` -> nil.
#[doc(hidden)]
pub fn builtin_window_discard_buffer_from_window(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_min_args("window-discard-buffer-from-window", &args, 2)?;
    expect_max_args("window-discard-buffer-from-window", &args, 3)?;
    let buffer_id = match args.first().and_then(|v| v.as_buffer_id()) {
        Some(bid) if buffers.get(bid).is_some() => bid,
        _ => {
            return Err(signal("error", vec![Value::string("Not a live buffer")]));
        }
    };
    let wid = match args.get(1).and_then(window_id_from_designator) {
        Some(wid) if frames.is_live_window_id(wid) => wid,
        _ => return Err(signal("error", vec![Value::string("Not a live window")])),
    };
    discard_buffers_from_window_history(frames, wid, &[Value::make_buffer(buffer_id)])?;
    Ok(Value::NIL)
}

/// `(combine-windows FIRST LAST)` -> nil or a new internal parent window.
///
/// GNU `Fcombine_windows` starts by decoding both arguments with
/// `decode_valid_window`, so nil defaults to the selected window and
/// non-window values signal `window-valid-p`.
#[doc(hidden)]
pub fn builtin_combine_windows(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_args("combine-windows", &args, 2)?;
    let (_first_fid, first_wid) = resolve_window_id_with_pred_in_state(
        frames,
        &mut buffers,
        args.first(),
        WindowDomain::Valid,
    )?;
    let (_last_fid, last_wid) = resolve_window_id_with_pred_in_state(
        frames,
        &mut buffers,
        args.get(1),
        WindowDomain::Valid,
    )?;

    if first_wid == last_wid {
        return Err(signal(
            "error",
            vec![Value::string("Cannot combine a window with itself")],
        ));
    }

    Ok(Value::NIL)
}

/// `(uncombine-window WINDOW)` -> t if WINDOW was flattened, else nil.
///
/// GNU `Funcombine_window` validates with `decode_valid_window` before testing
/// whether WINDOW is an internal combination of the same direction as its
/// parent.
#[doc(hidden)]
pub fn builtin_uncombine_window(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_args("uncombine-window", &args, 1)?;
    let (fid, wid) = resolve_window_id_with_pred_in_state(
        frames,
        &mut buffers,
        args.first(),
        WindowDomain::Valid,
    )?;

    if frames
        .get(fid)
        .is_some_and(|frame| frame.minibuffer_window == Some(wid))
    {
        return Err(signal(
            "error",
            vec![Value::string("Cannot uncombine a mini window")],
        ));
    }

    Ok(Value::NIL)
}

/// `(window-left-column &optional WINDOW)` -> integer.
#[doc(hidden)]
pub fn builtin_window_left_column(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_max_args("window-left-column", &args, 1)?;
    let _ = ensure_selected_frame_id_in_state(frames, &mut buffers);
    let window = decode_valid_window_in_state(frames, &mut buffers, args.first())?;
    let w = get_window(frames, window)?;
    // GNU `Fwindow_left_column` returns `w->left_col` directly. See
    // `Window::left_col`.
    Ok(Value::fixnum(w.left_col()))
}
/// `(window-top-line &optional WINDOW)` -> integer.
#[doc(hidden)]
pub fn builtin_window_top_line(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_max_args("window-top-line", &args, 1)?;
    let _ = ensure_selected_frame_id_in_state(frames, &mut buffers);
    let window = decode_valid_window_in_state(frames, &mut buffers, args.first())?;
    let w = get_window(frames, window)?;
    // GNU `Fwindow_top_line` returns `w->top_line` directly (the stored
    // character-line edge maintained by the resize passes, decoupled from pixel
    // geometry -- it includes FRAME_TOP_MARGIN, which has no pixel height in
    // batch). See `Window::top_line`.
    Ok(Value::fixnum(w.top_line()))
}

fn tty_batch_pixel_left(window: &Window, char_width: f32) -> i64 {
    if char_width > 0.0 {
        (window.bounds().x / char_width) as i64
    } else {
        0
    }
}

fn tty_batch_pixel_top(window: &Window, char_height: f32) -> i64 {
    if char_height > 0.0 {
        (window.bounds().y / char_height) as i64
    } else {
        0
    }
}
/// `(window-pixel-left &optional WINDOW)` -> integer.
///
/// Graphical frames report the stored frame-relative pixel coordinate.  In
/// batch-mode GNU Emacs, this helper reports character-cell units instead.
#[doc(hidden)]
pub fn builtin_window_pixel_left(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_max_args("window-pixel-left", &args, 1)?;
    let window = decode_valid_window_in_state(frames, &mut buffers, args.first())?;
    let w = get_window(frames, window)?;
    let frame = frames.get(window.frame());
    let graphical = frame.is_some_and(|frame| frame.effective_window_system().is_some());
    let cw = frame.map(|frame| frame.char_width).unwrap_or(8.0);
    let left = if graphical {
        // GNU `Fwindow_pixel_left` returns `w->pixel_left` directly, measured
        // from the frame's window area; the internal border is not part of
        // any window's pixel origin (lisp/window.el:3839 `window-edges` adds
        // it separately when it reports body edges).
        let (left_offset, _) = frame.map(window_area_origin_offset).unwrap_or((0, 0));
        (w.bounds().x as i64 - left_offset).max(0)
    } else {
        tty_batch_pixel_left(w, cw)
    };
    Ok(Value::fixnum(left))
}

/// Pixel offset between Neomacs' window-tree origin and GNU's window-area
/// origin for the top-left corner, as `(left, top)`.
///
/// GNU's `w->pixel_top` starts at `FRAME_TOP_MARGIN_HEIGHT` (src/window.c:
/// 5077-5105) and its window tree carries no internal-border offset: the root
/// window's pixel origin is the window area's origin.  Neomacs stores the menu
/// and tool bar band and the internal border inside the window tree so the
/// renderer can paint them, so both are subtracted here.
///
/// Only the menu and tool bar band moves: GNU's Gtk+ and NS builds keep those
/// bars outside the native frame, while the tab bar is part of the window
/// area (and therefore part of `FRAME_TOP_MARGIN_HEIGHT`).
fn window_area_origin_offset(frame: &crate::window::Frame) -> (i64, i64) {
    let regions = frame.displayed_surface_regions();
    let border = i64::from(regions.internal_border_width);
    (
        i64::from(regions.external_bars.left) + border,
        i64::from(regions.external_bars.top) + border,
    )
}

/// `(window-pixel-top &optional WINDOW)` -> integer.
///
/// Graphical frames report the stored frame-relative pixel coordinate.  In
/// batch-mode GNU Emacs, this helper reports character-cell units instead.
#[doc(hidden)]
pub fn builtin_window_pixel_top(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_max_args("window-pixel-top", &args, 1)?;
    let window = decode_valid_window_in_state(frames, &mut buffers, args.first())?;
    let w = get_window(frames, window)?;
    let frame = frames.get(window.frame());
    let graphical = frame.is_some_and(|frame| frame.effective_window_system().is_some());
    let ch = frame.map(|frame| frame.char_height).unwrap_or(16.0);
    let top = if graphical {
        // GNU `Fwindow_pixel_top` returns `w->pixel_top`, relative to the
        // frame's window area: the root starts at `FRAME_TOP_MARGIN_HEIGHT`
        // and every child inherits that origin (src/window.c:5077-5105).  A
        // GTK3 oracle frame reports 0 here with its menu and tool bars on,
        // and a `(cells 1 1)` posframe anchor at top 17 for exactly this
        // reason.
        let (_, top_offset) = frame.map(window_area_origin_offset).unwrap_or((0, 0));
        (w.bounds().y as i64 - top_offset).max(0)
    } else {
        tty_batch_pixel_top(w, ch)
    };
    Ok(Value::fixnum(top))
}
/// `(window-hscroll &optional WINDOW)` -> integer.
#[doc(hidden)]
pub fn builtin_window_hscroll(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_max_args("window-hscroll", &args, 1)?;
    let _ = ensure_selected_frame_id_in_state(frames, &mut buffers);
    let (fid, wid) = resolve_window_id_with_pred_in_state(
        frames,
        &mut buffers,
        args.first(),
        WindowDomain::Live,
    )?;
    let w = get_leaf(frames, fid, wid)?;
    match w {
        Window::Leaf { hscroll, .. } => Ok(Value::fixnum(*hscroll as i64)),
        _ => Ok(Value::fixnum(0)),
    }
}
/// `(set-window-hscroll WINDOW NCOLS)` -> integer.
#[doc(hidden)]
pub fn builtin_set_window_hscroll(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_args("set-window-hscroll", &args, 2)?;
    let (fid, wid) = resolve_window_id_with_pred_in_state(
        frames,
        &mut buffers,
        args.first(),
        WindowDomain::Live,
    )?;
    let cols = expect_fixnum(&args[1])?.max(0) as usize;
    let mut changed = false;
    if let Some(Window::Leaf {
        hscroll,
        suspend_auto_hscroll,
        ..
    }) = frames
        .get_mut(fid)
        .and_then(|frame| frame.find_window_mut(wid))
    {
        changed = *hscroll != cols;
        *hscroll = cols;
        // GNU `set_window_hscroll` (src/window.c:1289) suspends auto hscroll
        // so an explicit set-window-hscroll is not immediately overridden by
        // the auto-hscroll redisplay pass; it is un-suspended once window
        // point explicitly moves (hscroll_window_tree STEP 4).
        *suspend_auto_hscroll = true;
    }
    if changed {
        eval.gnu_mark_window_redisplay(wid);
    }
    Ok(Value::fixnum(cols as i64))
}

fn scroll_prefix_value(value: &Value) -> i64 {
    neovm_value::prefix::prefix_numeric_value(value)
}

fn default_scroll_columns_in_state(frames: &FrameManager, fid: FrameId, wid: WindowId) -> i64 {
    let char_width = frames.get(fid).map(|f| f.char_width).unwrap_or(8.0);
    let window_cols = get_leaf(frames, fid, wid)
        .ok()
        .map(|leaf| {
            if char_width > 0.0 {
                (leaf.bounds().width / char_width).floor() as i64
            } else {
                80
            }
        })
        .unwrap_or(80);
    (window_cols - 2).max(1)
}
/// `(scroll-left &optional SET-MINIMUM ARG)` -> new horizontal scroll amount.
#[doc(hidden)]
pub fn builtin_scroll_left(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_max_args("scroll-left", &args, 2)?;
    let _ = ensure_selected_frame_id_in_state(frames, &mut buffers);
    let (fid, wid) = resolve_window_id_in_state(frames, &mut buffers, None)?;
    let base = frames
        .get(fid)
        .and_then(|frame| frame.find_window(wid))
        .and_then(|window| match window {
            Window::Leaf { hscroll, .. } => Some(*hscroll as i64),
            _ => None,
        })
        .unwrap_or(0);
    let delta = if args.first().is_none_or(|v| v.is_nil()) {
        default_scroll_columns_in_state(frames, fid, wid)
    } else {
        scroll_prefix_value(args.first().unwrap())
    };
    let next = crate::window::HorizontalScroll::saturating(i128::from(base) + i128::from(delta));
    let result = Value::from_fixnum(next.into());
    let next = i64::from(next);
    // GNU `scroll-left` (src/window.c:7113): the optional second argument
    // SET-MINIMUM (non-nil in an interactive call via the `\np` spec) makes
    // the new scroll amount the lower bound for automatic hscrolling.
    let set_minimum = args.get(1).is_some_and(|v| !v.is_nil());
    if let Some(Window::Leaf {
        hscroll,
        min_hscroll,
        suspend_auto_hscroll,
        ..
    }) = frames
        .get_mut(fid)
        .and_then(|frame| frame.find_window_mut(wid))
    {
        *hscroll = next as usize;
        if set_minimum {
            *min_hscroll = *hscroll;
        }
        // GNU suspends auto hscroll after any scroll-left/right so the manual
        // scroll position is honored until window point explicitly moves.
        *suspend_auto_hscroll = true;
    }
    // Both GNU commands use changed-only set_window_hscroll.
    if next != base {
        eval.gnu_mark_window_redisplay(wid);
    }
    Ok(result)
}
/// `(scroll-right &optional SET-MINIMUM ARG)` -> new horizontal scroll amount.
#[doc(hidden)]
pub fn builtin_scroll_right(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_max_args("scroll-right", &args, 2)?;
    let _ = ensure_selected_frame_id_in_state(frames, &mut buffers);
    let (fid, wid) = resolve_window_id_in_state(frames, &mut buffers, None)?;
    let base = frames
        .get(fid)
        .and_then(|frame| frame.find_window(wid))
        .and_then(|window| match window {
            Window::Leaf { hscroll, .. } => Some(*hscroll as i64),
            _ => None,
        })
        .unwrap_or(0);
    let delta = if args.first().is_none_or(|v| v.is_nil()) {
        default_scroll_columns_in_state(frames, fid, wid)
    } else {
        scroll_prefix_value(args.first().unwrap())
    };
    let next = crate::window::HorizontalScroll::saturating(i128::from(base) - i128::from(delta));
    let result = Value::from_fixnum(next.into());
    let next = i64::from(next);
    // GNU `scroll-right` (src/window.c:7139): mirror of scroll-left.
    let set_minimum = args.get(1).is_some_and(|v| !v.is_nil());
    if let Some(Window::Leaf {
        hscroll,
        min_hscroll,
        suspend_auto_hscroll,
        ..
    }) = frames
        .get_mut(fid)
        .and_then(|frame| frame.find_window_mut(wid))
    {
        *hscroll = next as usize;
        if set_minimum {
            *min_hscroll = *hscroll;
        }
        *suspend_auto_hscroll = true;
    }
    // Both GNU commands use changed-only set_window_hscroll.
    if next != base {
        eval.gnu_mark_window_redisplay(wid);
    }
    Ok(result)
}
/// `(window-vscroll &optional WINDOW PIXELWISE)` -> number.
///
/// GNU stores vertical scroll on each window in pixels. Batch-mode windows
/// report zero; GUI windows report either pixels or canonical line units.
#[doc(hidden)]
pub fn builtin_window_vscroll(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_max_args("window-vscroll", &args, 2)?;
    let _ = ensure_selected_frame_id_in_state(frames, &mut buffers);
    let (_fid, wid) = resolve_window_id_with_pred_in_state(
        frames,
        &mut buffers,
        args.first(),
        WindowDomain::Live,
    )?;
    let pixelwise = args.get(1).is_some_and(|v| v.is_truthy());
    Ok(frames
        .window_vscroll(wid, pixelwise)
        .unwrap_or(Value::fixnum(0)))
}
/// `(set-window-vscroll WINDOW VSCROLL &optional PIXELWISE PRESERVE)` -> number.
#[doc(hidden)]
pub fn builtin_set_window_vscroll(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_min_args("set-window-vscroll", &args, 2)?;
    expect_max_args("set-window-vscroll", &args, 4)?;
    let (fid, wid) = resolve_window_id_with_pred_in_state(
        frames,
        &mut buffers,
        args.first(),
        WindowDomain::Live,
    )?;
    let next_vscroll = expect_number(&args[1])?;
    let pixelwise = args.get(2).is_some_and(|v| v.is_truthy());
    let preserve = args.get(3).is_some_and(|v| v.is_truthy());
    let previous = frames.window_vscroll(wid, true);
    let result = frames
        .set_window_vscroll(wid, next_vscroll, pixelwise, preserve)
        .unwrap_or(Value::fixnum(0));
    let next = frames.window_vscroll(wid, true);
    let changed = next != previous;
    // GNU window.c:8967 adjusts only when negative internal vscroll grows.
    if next.and_then(Value::as_int).unwrap_or(0) > previous.and_then(Value::as_int).unwrap_or(0) {
        adjust_frame_glyph_matrices(eval, fid);
    }
    if changed {
        eval.gnu_mark_window_redisplay(wid);
    }
    Ok(result)
}
/// `(set-window-margins WINDOW LEFT-WIDTH &optional RIGHT-WIDTH)` -> changed-p.
#[doc(hidden)]
pub fn builtin_set_window_margins(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_min_args("set-window-margins", &args, 2)?;
    expect_max_args("set-window-margins", &args, 3)?;
    let (fid, wid) = resolve_window_id_with_pred_in_state(
        frames,
        &mut buffers,
        args.first(),
        WindowDomain::Live,
    )?;
    // GNU `Fset_window_margins` calls `set_window_margins` with the raw
    // values; that setter extracts both widths and applies the fit check
    // (`window.c:8438-8464`).
    let right = args.get(2).copied().unwrap_or(Value::NIL);
    if !frames.set_window_margins(wid, &args[1], &right)? {
        return Ok(Value::NIL);
    }
    if let Some(frame) = frames.get_mut(fid) {
        frame.tty_posn_apply_window_adjustment(wid);
    }
    // GNU apply_window_adjustment (window.c:8415-8421).
    adjust_frame_glyph_matrices(eval, fid);
    eval.gnu_mark_window_redisplay(wid);
    Ok(Value::T)
}
/// `(window-margins &optional WINDOW)` -> margins pair or nil.
#[doc(hidden)]
pub fn builtin_window_margins(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_max_args("window-margins", &args, 1)?;
    let (fid, wid) = resolve_window_id_with_pred_in_state(
        frames,
        &mut buffers,
        args.first(),
        WindowDomain::Live,
    )?;
    let w = get_leaf(frames, fid, wid)?;
    let margins = match w {
        Window::Leaf { margins, .. } => *margins,
        _ => WindowMargins::ZERO,
    };
    let left = margins.left();
    let right = margins.right();
    let left_v = if left == 0 {
        Value::NIL
    } else {
        Value::fixnum(left as i64)
    };
    let right_v = if right == 0 {
        Value::NIL
    } else {
        Value::fixnum(right as i64)
    };
    Ok(Value::cons(left_v, right_v))
}
/// `(window-fringes &optional WINDOW)` -> fringe tuple.
#[doc(hidden)]
pub fn builtin_window_fringes(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_max_args("window-fringes", &args, 1)?;
    let (_fid, wid) = resolve_window_id_with_pred_in_state(
        frames,
        &mut buffers,
        args.first(),
        WindowDomain::Live,
    )?;
    let (left, right, outside, persistent) =
        frames.window_fringes(wid).unwrap_or((0, 0, false, false));
    Ok(Value::list(vec![
        Value::fixnum(left),
        Value::fixnum(right),
        if outside { Value::T } else { Value::NIL },
        if persistent { Value::T } else { Value::NIL },
    ]))
}
/// `(set-window-fringes WINDOW LEFT &optional RIGHT OUTSIDE-MARGINS PERSISTENT)` -> nil.
#[doc(hidden)]
pub fn builtin_set_window_fringes(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_min_args("set-window-fringes", &args, 2)?;
    expect_max_args("set-window-fringes", &args, 5)?;
    let (fid, wid) = resolve_window_id_with_pred_in_state(
        frames,
        &mut buffers,
        args.first(),
        WindowDomain::Live,
    )?;
    // GNU `Fset_window_fringes` calls `set_window_fringes` with the RAW
    // arguments; that setter does the TTY return and `extract_dimension`
    // (`window.c:8430-8434, 8533-8560`). An omitted RIGHT stays nil, which
    // means the frame default right width, not a copy of LEFT.
    let right = args.get(2).copied().unwrap_or(Value::NIL);
    let changed = frames.set_window_fringes(
        wid,
        &args[1],
        &right,
        args.get(3).is_some_and(|value| value.is_truthy()),
        args.get(4).is_some_and(|value| value.is_truthy()),
    )?;
    let is_gui = frames
        .find_window_frame_id(wid)
        .and_then(|frame| frames.get(frame))
        .is_some_and(|frame| frame.effective_window_system().is_some());
    // GNU returns the window, and `Fset_window_fringes` adjusts, whenever
    // `set_window_fringes` reports a change (window.c:8566-8606). That flag
    // is not "the effective pixel widths differ": a nil width is the raw
    // sentinel -1, compared with the previous effective width.
    if changed && is_gui {
        adjust_frame_glyph_matrices(eval, fid);
        eval.gnu_mark_windows_all();
        eval.gnu_mark_window_redisplay(wid);
        // GNU `set_window_fringes` (`src/window.c:8566-8569`) sets
        // `windows_or_buffers_changed = 35`, crossing `update_menu_bar`.
        eval.request_menu_bar_rebuild(
            neovm_eval::emacs_core::eval::MenuBarRebuildReason::WindowsOrBuffersChanged,
        );
    }
    Ok(Value::bool_val(changed))
}
/// `(window-scroll-bars &optional WINDOW)` -> scroll-bar tuple.
#[doc(hidden)]
pub fn builtin_window_scroll_bars(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_max_args("window-scroll-bars", &args, 1)?;
    let (_fid, wid) = resolve_window_id_with_pred_in_state(
        frames,
        &mut buffers,
        args.first(),
        WindowDomain::Live,
    )?;
    let (width, columns, vertical_type, height, lines, horizontal_type, persistent) = frames
        .window_scroll_bars(wid)
        .unwrap_or((Value::NIL, 0, Value::T, Value::NIL, 0, Value::T, false));
    Ok(Value::list(vec![
        width,
        Value::fixnum(columns),
        vertical_type,
        height,
        Value::fixnum(lines),
        horizontal_type,
        if persistent { Value::T } else { Value::NIL },
    ]))
}
/// `(set-window-scroll-bars WINDOW &optional WIDTH VERTICAL-TYPE HEIGHT HORIZONTAL-TYPE PERSISTENT)`.
/// Missing type slots are NIL (no bar); T explicitly selects the frame default.
#[doc(hidden)]
pub fn builtin_set_window_scroll_bars(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_min_args("set-window-scroll-bars", &args, 1)?;
    expect_max_args("set-window-scroll-bars", &args, 6)?;
    let (fid, wid) = resolve_window_id_with_pred_in_state(
        frames,
        &mut buffers,
        args.first(),
        WindowDomain::Live,
    )?;
    // GNU `Fset_window_scroll_bars` hands the RAW values to
    // `set_window_scroll_bars`: width is extracted after the TTY return and
    // height only after the vertical axis is stored (`window.c:8745-8781`).
    // Type checks live in the setter so a zero width and a minibuffer can
    // force nil before the type check.
    let width = args.get(1).copied().unwrap_or(Value::NIL);
    let vertical_type = args.get(2).copied().unwrap_or(Value::NIL);
    let height = args.get(3).copied().unwrap_or(Value::NIL);
    let horizontal_type = args.get(4).copied().unwrap_or(Value::NIL);
    let chrome = live_geometry::scroll_bar_fit_chrome(frames, &buffers, fid, wid)?;
    let changed = frames.set_window_scroll_bars(
        wid,
        &width,
        vertical_type,
        &height,
        horizontal_type,
        args.get(5).is_some_and(|value| value.is_truthy()),
        chrome,
    )?;
    let is_gui = frames
        .find_window_frame_id(wid)
        .and_then(|frame| frames.get(frame))
        .is_some_and(|frame| frame.effective_window_system().is_some());
    // GNU `set_window_scroll_bars` (window.c:8821-8865) adjusts when its
    // changed flag is set, including a raw -1 width compared with the
    // current scroll-bar area.
    if changed && is_gui {
        adjust_frame_glyph_matrices(eval, fid);
        eval.gnu_mark_window_redisplay(wid);
    }
    Ok(Value::bool_val(changed))
}

/// `(window-scroll-bar-width &optional WINDOW)` -> integer.
#[doc(hidden)]
pub fn builtin_window_scroll_bar_width(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("window-scroll-bar-width", &args, 1)?;
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    let (_fid, wid) = resolve_window_id_with_pred_in_state(
        frames,
        &mut buffers,
        args.first(),
        WindowDomain::Live,
    )?;
    Ok(Value::fixnum(frames.window_scroll_bar_area_width(wid)))
}

/// `(window-scroll-bar-height &optional WINDOW)` -> integer.
#[doc(hidden)]
pub fn builtin_window_scroll_bar_height(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("window-scroll-bar-height", &args, 1)?;
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    let (_fid, wid) = resolve_window_id_with_pred_in_state(
        frames,
        &mut buffers,
        args.first(),
        WindowDomain::Live,
    )?;
    Ok(Value::fixnum(frames.window_scroll_bar_area_height(wid)))
}
/// `(window-mode-line-height &optional WINDOW)` -> integer.
#[doc(hidden)]
pub fn builtin_window_mode_line_height(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_max_args("window-mode-line-height", &args, 1)?;
    let (fid, wid) = resolve_window_id_with_pred_in_state(
        frames,
        &mut buffers,
        args.first(),
        WindowDomain::Live,
    )?;
    let height = live_geometry::chrome_height_pixels(
        frames,
        &buffers,
        fid,
        wid,
        WindowChromeLine::ModeLine,
    )?;
    Ok(Value::fixnum(height))
}
/// `(window-header-line-height &optional WINDOW)` -> integer.
#[doc(hidden)]
pub fn builtin_window_header_line_height(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_max_args("window-header-line-height", &args, 1)?;
    let (fid, wid) = resolve_window_id_with_pred_in_state(
        frames,
        &mut buffers,
        args.first(),
        WindowDomain::Live,
    )?;
    Ok(Value::fixnum(live_geometry::chrome_height_pixels(
        frames,
        &buffers,
        fid,
        wid,
        WindowChromeLine::HeaderLine,
    )?))
}
/// `(window-tab-line-height &optional WINDOW)` -> integer.
#[doc(hidden)]
pub fn builtin_window_tab_line_height(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_max_args("window-tab-line-height", &args, 1)?;
    let (fid, wid) = resolve_window_id_with_pred_in_state(
        frames,
        &mut buffers,
        args.first(),
        WindowDomain::Live,
    )?;
    Ok(Value::fixnum(live_geometry::chrome_height_pixels(
        frames,
        &buffers,
        fid,
        wid,
        WindowChromeLine::TabLine,
    )?))
}

/// `(window-pixel-height &optional WINDOW)` -> integer.
///
/// In batch-mode GNU Emacs, these "pixel" helpers report character-cell units.
#[doc(hidden)]
pub fn builtin_window_pixel_height(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_max_args("window-pixel-height", &args, 1)?;
    let window = decode_valid_window_in_state(frames, &mut buffers, args.first())?;
    let w = get_window(frames, window)?;
    // GNU `Fwindow_pixel_height` returns `w->pixel_height` directly.  This is
    // synchronous window-layout state and exists before the first redisplay;
    // it is not a query against the last frame presented by the renderer.
    Ok(Value::fixnum(window_height_pixels(w)))
}
/// `(window-pixel-width &optional WINDOW)` -> integer.
///
/// In batch-mode GNU Emacs, these "pixel" helpers report character-cell units.
#[doc(hidden)]
pub fn builtin_window_pixel_width(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_max_args("window-pixel-width", &args, 1)?;
    let window = decode_valid_window_in_state(frames, &mut buffers, args.first())?;
    let w = get_window(frames, window)?;
    // GNU `Fwindow_pixel_width` returns `w->pixel_width` directly.  Keep this
    // public Lisp primitive on the logical-layout side of the geometry seam.
    Ok(Value::fixnum(window_width_pixels(w)))
}
/// `(window-body-height &optional WINDOW PIXELWISE)` -> integer.
///
/// Returns the body height of WINDOW.  PIXELWISE follows GNU's three-state
/// contract: nil uses canonical lines, `remap` uses the buffer-remapped
/// default face, and every other non-nil value uses pixels.
/// Body excludes the window's actual chrome, scroll bar and divider areas.
#[doc(hidden)]
pub fn builtin_window_body_height(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("window-body-height", &args, 2)?;
    let unit = window_body_unit_from_lisp(args.get(1));
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    let (fid, wid) = resolve_window_id_with_pred_in_state(
        frames,
        &mut buffers,
        args.first(),
        crate::emacs_core::window_cmds::WindowDomain::Live,
    )?;
    let remapped = remapped_window_body_cell_size(eval, fid, unit)?;
    window_body_height_for_window(
        &eval.frame_manager(),
        &eval.edit.buffers,
        fid,
        wid,
        unit,
        remapped,
    )
}

fn window_body_height_impl(
    frames: &mut FrameManager,
    buffers: &mut neovm_edit::buffer::BufferManagerMut<'_>,
    args: &[Value],
) -> EvalResult {
    expect_max_args("window-body-height", &args, 2)?;
    let (fid, wid) =
        resolve_window_id_with_pred_in_state(frames, buffers, args.first(), WindowDomain::Live)?;
    let unit = window_body_unit_from_lisp(args.get(1));
    window_body_height_for_window(frames, buffers, fid, wid, unit, None)
}

fn canonical_window_body_cell_size(frames: &FrameManager, fid: FrameId) -> WindowBodyCellSize {
    frames
        .get(fid)
        .map(|frame| WindowBodyCellSize::new(frame.char_width, frame.char_height))
        .unwrap_or_else(|| WindowBodyCellSize::new(8.0, 16.0))
}

fn remapped_window_body_cell_size(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    fid: FrameId,
    unit: WindowBodyUnit,
) -> Result<Option<WindowBodyCellSize>, Flow> {
    if unit != WindowBodyUnit::RemappedChars {
        return Ok(None);
    }
    let Some(font) = super::font::resolve_current_buffer_remapped_default_face_font(eval, fid)?
    else {
        return Ok(None);
    };
    Ok(Some(WindowBodyCellSize::new(
        font.font.char_width(),
        font.font.line_height(),
    )))
}

/// Logical body dimensions for GNU window-change records, without Lisp or
/// display-motion queries. The caller owns its Context exclusively; these
/// borrowed managers contain no new cache or cross-mutator state.
#[doc(hidden)]
pub fn hook_window_body_dimensions(
    frames: &FrameManager,
    buffers: &BufferManager,
    fid: FrameId,
    wid: WindowId,
) -> Result<(i64, i64), Flow> {
    let window = get_leaf(frames, fid, wid)?;
    Ok((
        window_body_width_pixels(frames, fid, window),
        live_geometry::current_body_height_pixels(frames, buffers, fid, wid)?,
    ))
}

fn window_body_height_for_window(
    frames: &FrameManager,
    buffers: &BufferManager,
    fid: FrameId,
    wid: WindowId,
    unit: WindowBodyUnit,
    remapped: Option<WindowBodyCellSize>,
) -> EvalResult {
    let pixels = live_geometry::current_body_height_pixels(frames, buffers, fid, wid)?;
    Ok(Value::fixnum(unit.measure(
        WindowBodyAxis::Height,
        pixels,
        canonical_window_body_cell_size(frames, fid),
        remapped,
    )))
}
/// `(window-body-width &optional WINDOW PIXELWISE)` -> integer.
///
/// Returns the body width of WINDOW.  PIXELWISE follows GNU's three-state
/// contract: nil uses canonical columns, `remap` uses the buffer-remapped
/// default face, and every other non-nil value uses pixels.
#[doc(hidden)]
pub fn builtin_window_body_width(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("window-body-width", &args, 2)?;
    let unit = window_body_unit_from_lisp(args.get(1));
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    let (fid, wid) = resolve_window_id_with_pred_in_state(
        frames,
        &mut buffers,
        args.first(),
        crate::emacs_core::window_cmds::WindowDomain::Live,
    )?;
    let remapped = remapped_window_body_cell_size(eval, fid, unit)?;
    let window = get_leaf(&eval.frame_manager(), fid, wid)?;
    let pixels = window_body_width_pixels(&eval.frame_manager(), fid, window);
    Ok(Value::fixnum(unit.measure(
        WindowBodyAxis::Width,
        pixels,
        canonical_window_body_cell_size(&eval.frame_manager(), fid),
        remapped,
    )))
}
/// `(window-text-height &optional WINDOW PIXELWISE)` -> integer.
#[doc(hidden)]
pub fn builtin_window_text_height(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    eval.sync_pending_resize_events();
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_max_args("window-text-height", &args, 2)?;
    let _ = ensure_selected_frame_id_in_state(frames, &mut buffers);
    let (fid, wid) = resolve_window_id_with_pred_in_state(
        frames,
        &mut buffers,
        args.first(),
        WindowDomain::Live,
    )?;
    let pixelwise = args.get(1).is_some_and(|v| v.is_truthy());
    let body = live_geometry::current_body_height_pixels(frames, &buffers, fid, wid)?;
    if pixelwise {
        Ok(Value::fixnum(body))
    } else {
        let char_height = frames
            .get(fid)
            .map(|frame| frame.char_height.max(1.0))
            .unwrap_or(16.0);
        let height = (body as f32 / char_height).floor() as i64;
        Ok(Value::fixnum(height))
    }
}
/// `(window-text-width &optional WINDOW PIXELWISE)` -> integer.
#[doc(hidden)]
pub fn builtin_window_text_width(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    eval.sync_pending_resize_events();
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_max_args("window-text-width", &args, 2)?;
    let _ = ensure_selected_frame_id_in_state(frames, &mut buffers);
    let (fid, wid) = resolve_window_id_with_pred_in_state(
        frames,
        &mut buffers,
        args.first(),
        WindowDomain::Live,
    )?;
    let w = get_leaf(frames, fid, wid)?;
    let pixelwise = args.get(1).is_some_and(|v| v.is_truthy());
    let width = live_geometry::window_text_width_pixels(frames, fid, w);
    if pixelwise {
        Ok(Value::fixnum(width))
    } else {
        let columns = frames
            .get(fid)
            .map(live_geometry::frame_column_width)
            .unwrap_or(1)
            .max(1);
        Ok(Value::fixnum(width.max(0) / columns))
    }
}
/// `(window-total-height &optional WINDOW ROUND)` -> integer.
///
/// Works for both leaf and internal windows, matching GNU Emacs.
#[doc(hidden)]
pub fn builtin_window_total_height(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    window_total_height_impl(frames, &mut buffers, args)
}

pub(crate) fn window_total_height_impl(
    frames: &mut FrameManager,
    buffers: &mut neovm_edit::buffer::BufferManagerMut<'_>,
    args: &[Value],
) -> EvalResult {
    expect_max_args("window-total-height", args, 2)?;
    let _ = ensure_selected_frame_id_in_state(frames, buffers);
    let window = decode_valid_window_in_state(frames, buffers, args.first())?;
    let w = get_window(frames, window)?;
    let ch = frames
        .get(window.frame())
        .map(|f| f.char_height)
        .unwrap_or(16.0);
    Ok(Value::fixnum(
        match args.get(1).and_then(|value| value.as_bare_symbol_name()) {
            Some("floor") => (w.bounds().height / ch.max(1.0)).floor() as i64,
            Some("ceiling") => (w.bounds().height / ch.max(1.0)).ceil() as i64,
            _ => window_height_lines(w, ch),
        },
    ))
}
/// `(window-total-width &optional WINDOW ROUND)` -> integer.
///
/// Works for both leaf and internal windows, matching GNU Emacs.
#[doc(hidden)]
pub fn builtin_window_total_width(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    window_total_width_impl(frames, &mut buffers, args)
}

pub(crate) fn window_total_width_impl(
    frames: &mut FrameManager,
    buffers: &mut neovm_edit::buffer::BufferManagerMut<'_>,
    args: &[Value],
) -> EvalResult {
    expect_max_args("window-total-width", args, 2)?;
    let _ = ensure_selected_frame_id_in_state(frames, buffers);
    let window = decode_valid_window_in_state(frames, buffers, args.first())?;
    let w = get_window(frames, window)?;
    let cw = frames
        .get(window.frame())
        .map(|f| f.char_width)
        .unwrap_or(8.0);
    Ok(Value::fixnum(
        match args.get(1).and_then(|value| value.as_bare_symbol_name()) {
            Some("floor") => (w.bounds().width / cw.max(1.0)).floor() as i64,
            Some("ceiling") => (w.bounds().width / cw.max(1.0)).ceil() as i64,
            _ => window_width_cols(w, cw),
        },
    ))
}
/// `(window-list &optional FRAME MINIBUF WINDOW)` -> list of window objects.
#[doc(hidden)]
pub fn builtin_window_list(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("window-list", &args, 3)?;
    let innermost_depth = neovm_edit::buffer::MinibufferDepth::new(eval.minibuffers().depth());
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    let selected_fid = ensure_selected_frame_id_in_state(frames, &mut buffers);
    // GNU validates WINDOW before FRAME mismatch checks.
    let requested_start_window = if args.get(2).is_none_or(|v| v.is_nil()) {
        None
    } else {
        let arg = args.get(2).unwrap();
        let Some(wid) = window_id_from_designator(arg) else {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("windowp"), *arg],
            ));
        };
        if let Some(window_fid) = frames.find_window_frame_id(wid) {
            Some((wid, window_fid))
        } else if frames.is_window_object_id(wid) {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("window-live-p"), *arg],
            ));
        } else {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("windowp"), *arg],
            ));
        }
    };
    let fid = if args.first().is_none_or(|v| v.is_nil()) {
        selected_fid
    } else {
        let val = args.first().unwrap();
        match val.kind() {
            // No `Fixnum` arm -- an integer is not a frame; see
            // `frame::builtin_framep`.
            ValueKind::Veclike(VecLikeType::Frame) => {
                let raw_id = val.as_frame_id().unwrap();
                let fid = FrameId(raw_id);
                if frames.get(fid).is_some() {
                    fid
                } else if requested_start_window.is_none()
                    && let Some(tombstone) = frames.deleted_frame(fid)
                {
                    // GNU `Fwindow_list` (src/window.c:3066-3075) reads
                    // `XFRAME(frame)->selected_window` before passing it to
                    // `window_list_1`, which runs `CHECK_LIVE_WINDOW` on the
                    // dead frame's deleted selected window. Use `make_window`
                    // so repeated `(window-list DEAD)` signals preserve GNU
                    // `eq` identity on that single Lisp window object.
                    return Err(signal(
                        LispCondition::WrongTypeArgument,
                        vec![
                            Value::symbol("window-live-p"),
                            Value::make_window(tombstone.selected_window().0),
                        ],
                    ));
                } else {
                    return Err(signal(
                        "error",
                        vec![Value::string("Window is on a different frame")],
                    ));
                }
            }
            _ => {
                return Err(signal(
                    "error",
                    vec![Value::string("Window is on a different frame")],
                ));
            }
        }
    };
    let frame = frames
        .get(fid)
        .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
    let start_wid = if let Some((wid, window_fid)) = requested_start_window {
        if window_fid != fid {
            return Err(signal(
                "error",
                vec![Value::string("Window is on a different frame")],
            ));
        }
        wid
    } else {
        frame.selected_window
    };
    Ok(window_cycle::window_list_for_validated_frame(
        frames,
        &buffers,
        innermost_depth,
        selected_fid,
        fid,
        start_wid,
        args.get(1).copied(),
    ))
}
/// `(window-list-1 &optional WINDOW MINIBUF ALL-FRAMES)` -> list of live windows.
#[doc(hidden)]
pub fn builtin_window_list_1(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("window-list-1", &args, 3)?;
    window_cycle::window_list_1(eval, args)
}

/// `(get-buffer-window &optional BUFFER-OR-NAME ALL-FRAMES)` -> window or nil.
///
/// Search the GNU `ALL-FRAMES` scope for a window showing the requested buffer.
#[doc(hidden)]
pub fn builtin_get_buffer_window(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("get-buffer-window", &args, 2)?;
    let fid = ensure_selected_frame_id(eval);
    let target = match args.first().copied() {
        Some(value) if !value.is_nil() => match value.kind() {
            ValueKind::String => match find_buffer_by_name_arg(&eval.edit.buffers, &value)? {
                Some(id) => id,
                None => return Ok(Value::NIL),
            },
            ValueKind::Veclike(VecLikeType::Buffer) => {
                let bid = value.as_buffer_id().unwrap();
                if eval.edit.buffers.get(bid).is_none() {
                    return Ok(Value::NIL);
                }
                bid
            }
            _ => {
                return Err(signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("stringp"), value],
                ));
            }
        },
        _ => match eval.edit.buffers.current_buffer_id() {
            Some(buffer_id) => buffer_id,
            None => return Ok(Value::NIL),
        },
    };
    let scope = decode_all_frames_scope(&eval.frame_manager(), args.get(1).copied())?;
    for frame_id in frame_ids_for_all_frames_scope(&eval.frame_manager(), fid, scope) {
        let Some(frame) = eval.frame_manager().get(frame_id) else {
            continue;
        };
        // GNU's `window_loop` starts each search at the selected window of
        // its base frame.  Apart from matching its traversal order, this is
        // the public selection policy of `get-buffer-window`: when the same
        // buffer is displayed more than once, the selected window wins.
        let mut window_ids = frame.window_list();
        if let Some(selected_index) = window_ids
            .iter()
            .position(|window_id| *window_id == frame.selected_window)
        {
            window_ids.rotate_left(selected_index);
        }
        for wid in window_ids {
            let matches = frame
                .find_window(wid)
                .and_then(|w| w.buffer_id())
                .is_some_and(|bid| bid == target);
            if matches {
                return Ok(window_value(wid));
            }
        }
    }

    Ok(Value::NIL)
}
/// `(window-dedicated-p &optional WINDOW)` -> t or nil.
#[doc(hidden)]
pub fn builtin_window_dedicated_p(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_max_args("window-dedicated-p", &args, 1)?;
    let (fid, wid) = resolve_window_id_with_pred_in_state(
        frames,
        &mut buffers,
        args.first(),
        WindowDomain::Live,
    )?;
    let w = get_leaf(frames, fid, wid)?;
    match w {
        Window::Leaf { dedicated, .. } => Ok(*dedicated),
        _ => Ok(Value::NIL),
    }
}
/// `(set-window-dedicated-p WINDOW FLAG)` -> FLAG.
#[doc(hidden)]
pub fn builtin_set_window_dedicated_p(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_args("set-window-dedicated-p", &args, 2)?;
    let flag = args[1];
    let (fid, wid) = resolve_window_id_with_pred_in_state(
        frames,
        &mut buffers,
        args.first(),
        WindowDomain::Live,
    )?;
    if let Some(w) = frames.get_mut(fid).and_then(|f| f.find_window_mut(wid))
        && let Window::Leaf { dedicated, .. } = w
    {
        *dedicated = flag;
    }
    Ok(flag)
}
/// `(windowp OBJ)` -> t if OBJ is a window object/designator that exists.
///
/// GNU `src/window.c::Fwindowp` is a pure type check on the
/// Lisp value: `WINDOWP(obj)` checks the tag of the boxed Lisp
/// object and returns immediately. neomacs walks the live frame
/// manager because windows are stored as `WindowId(u64)` rather
/// than as a tagged Lisp value, which means a window object that
/// exists in the obarray but not in any frame's window tree
/// returns `nil` here. Window audit Critical 6 in
/// `drafts/window-system-audit.md` tracks adding a
/// `VecLikeType::Window` so this becomes a tag check.
///
/// The semantic difference is observable in tests that hold a
/// `Value` reference to a window, delete it, and then call
/// `windowp` on the dangling reference. GNU returns `t` (it's
/// still a window value, just not live); neomacs returns `nil`.
/// `window-valid-p` and `window-live-p` correctly already test
/// for liveness, so the divergence is restricted to the
/// "exists at all" boundary that `windowp` is supposed to
/// answer.
#[doc(hidden)]
pub fn builtin_windowp(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let frames = &eval.frame_manager();
    expect_args("windowp", &args, 1)?;
    let wid = match window_id_from_designator(&args[0]) {
        Some(wid) => wid,
        None => return Ok(Value::NIL),
    };
    Ok(Value::bool_val(frames.is_window_object_id(wid)))
}
/// `(window-valid-p OBJ)` -> t if OBJ is a live window.
#[doc(hidden)]
pub fn builtin_window_valid_p(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let frames = &eval.frame_manager();
    expect_args("window-valid-p", &args, 1)?;
    let wid = match window_id_from_designator(&args[0]) {
        Some(wid) => wid,
        None => return Ok(Value::NIL),
    };
    Ok(Value::bool_val(frames.is_valid_window_id(wid)))
}
/// `(window-live-p OBJ)` -> t if OBJ is a live leaf window.
#[doc(hidden)]
pub fn builtin_window_live_p(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let frames = &eval.frame_manager();
    expect_args("window-live-p", &args, 1)?;
    let wid = match window_id_from_designator(&args[0]) {
        Some(wid) => wid,
        None => return Ok(Value::NIL),
    };
    Ok(Value::bool_val(frames.is_live_window_id(wid)))
}
/// `(window-at X Y &optional FRAME)` -> window object or nil.
#[doc(hidden)]
pub fn builtin_window_at(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_min_args("window-at", &args, 2)?;
    expect_max_args("window-at", &args, 3)?;
    // GNU `Fwindow_at` (`src/window.c:1759-1762`) decodes FRAME first, then
    // checks X and Y with `CHECK_INTEGER`.
    let fid = resolve_frame_id_in_state(
        frames,
        &mut buffers,
        args.get(2),
        crate::emacs_core::window_cmds::FrameDomain::Live,
    )?;
    let x = expect_int(&args[0])? as f64;
    let y = expect_int(&args[1])? as f64;
    let frame = frames
        .get(fid)
        .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
    let total_cols = frame_total_cols(frame) as f64;
    let total_lines = frame_total_lines(frame) as f64;
    if x < 0.0 || y < 0.0 || x >= total_cols || y >= total_lines {
        return Ok(Value::NIL);
    }

    let px = (x * frame.char_width as f64) as f32;
    let py = (y * frame.char_height as f64) as f32;
    if let Some(wid) = frame.window_at(px, py) {
        return Ok(window_value(wid));
    }

    if let (Some(minibuffer_wid), Some(minibuffer_leaf)) =
        (frame.minibuffer_window, frame.minibuffer_leaf.as_ref())
        && minibuffer_leaf.bounds().contains(px, py)
    {
        return Ok(window_value(minibuffer_wid));
    }

    Ok(Value::NIL)
}

// ===========================================================================
// Window manipulation
// ===========================================================================

/// Split WINDOW, honoring the NORMAL-SIZE argument from
/// `split-window-internal`.
///
/// Mirrors GNU `src/window.c::Fsplit_window_internal` (lines
/// 5374-5644). The fourth argument NORMAL-SIZE seeds the new
/// sibling's `normal_lines` (vertical split) or `normal_cols`
/// (horizontal split), overriding the auto-computed fraction
/// from the split bounds. Audit Critical 5 in
/// `drafts/window-system-audit.md`.
pub(crate) fn split_window_internal_impl_in_state_with_normal(
    frames: &mut FrameManager,
    buffers: &mut neovm_edit::buffer::BufferManagerMut<'_>,
    window: Value,
    size: Value,
    side: Value,
    normal_size: Value,
    combination_limit: CombinationLimit,
    sibling_resize: SiblingResize,
) -> EvalResult {
    let target = decode_valid_window_in_state(frames, buffers, Some(&window))?;
    let (fid, wid) = (target.frame(), target.window());

    // GNU `Fsplit_window_internal` treats SIDE t as `right`, and every value
    // it does not recognise -- nil, `below', an unrelated symbol, a fixnum,
    // a string -- as the vertical/default side.  The decode is total.
    let side_kind = SplitWindowSide::from_side_argument(&side);
    let direction = if side_kind.is_horizontal() {
        SplitDirection::Horizontal
    } else {
        SplitDirection::Vertical
    };
    let placement = match side_kind {
        SplitWindowSide::Above | SplitWindowSide::Left => SplitPlacement::BeforeTarget,
        SplitWindowSide::Below | SplitWindowSide::Right => SplitPlacement::AfterTarget,
    };

    // Unlike the high-level `split-window` command, GNU's primitive takes
    // a positive new-window pixel size. Validate before mutating either tree.
    let size = expect_fixnum(&size)?;
    if is_minibuffer_window(frames, fid, wid) {
        return Err(signal(
            LispCondition::Error,
            vec![Value::string("Attempt to split minibuffer window")],
        ));
    }
    let frame = frames.get(fid).ok_or_else(|| {
        signal(
            LispCondition::Error,
            vec![Value::string("Cannot split window")],
        )
    })?;
    let request = split_request::SplitRequest::try_from(split_request::SplitRequestInput {
        frame,
        old: wid,
        size,
        direction,
        limit: combination_limit,
        sibling_resize,
    })
    .map_err(|error| {
        // GNU temporarily reduces this staging slot while validating siblings.
        // A rejected plan changes this slot but never changes physical geometry.
        match error {
            split_request::SplitRequestError::NewTooSmall => {}
            split_request::SplitRequestError::OldResizeFailed => {}
            split_request::SplitRequestError::SumDoesNotFit => {}
            split_request::SplitRequestError::ParentResizeFailed { parent, pending } => {
                if let Some(parent) = frames
                    .get_mut(fid)
                    .and_then(|frame| frame.find_window_mut(parent))
                {
                    parent.set_new_pixel(Some(i64::from(pending)));
                }
            }
        }
        signal(LispCondition::Error, vec![Value::string(error.to_string())])
    })?;
    if let Some(frame) = frames.get_mut(fid) {
        request.prepare_tree_split(frame);
    }
    let size_opt = Some(request.size());

    // GNU's `window_point` reads the selected window's live buffer point.  Keep
    // the leaf cache in sync before cloning the window tree so a same-buffer
    // split inherits that effective point, not a stale marker value.
    remember_selected_window_point_in_state(frames, buffers, fid);

    // Use the same buffer as the window being split.
    let buf_id = {
        let w = get_window(frames, target)?;
        if let Some(buffer_id) = w.buffer_id() {
            buffer_id
        } else {
            frames
                .get(fid)
                .and_then(|frame| frame.find_window(frame.selected_window))
                .and_then(Window::buffer_id)
                .unwrap_or(BufferId(0))
        }
    };

    let new_wid = frames
        .split_window_with_combination_limit(
            fid,
            wid,
            direction,
            buf_id,
            size_opt,
            placement,
            combination_limit,
        )
        .ok_or_else(|| signal("error", vec![Value::string("Cannot split window")]))?;

    // GNU `Fsplit_window_internal` finishes by staging the new window's own
    // size and normal size and then committing the whole parent combination
    // (`src/window.c:5636-5672`):
    //
    //     wset_new_pixel (n, pixel_size);
    //     wset_new_normal (n, normal_size);
    //     ...
    //     window_resize_apply (p, horflag);
    //
    // Under `window-combination-resize' the new window's space comes from EVERY
    // sibling, not just the split target, and `window.el' has already staged
    // each sibling's share -- so the primitive must apply that plan instead of
    // computing a layout of its own.
    frames.apply_staged_split_sizes(fid, new_wid, Some(request.size()), normal_size, direction);

    // GNU allocates independent start/point/old-point markers for the new
    // live leaf.  `FrameManager::split_window` intentionally clears marker IDs
    // copied from the old leaf; attach fresh markers before returning the Lisp
    // window object so subsequent buffer edits adjust both windows.
    if let Some(frame) = frames.get_mut(fid)
        && let Some(new_window) = frame.find_window_mut(new_wid)
    {
        crate::window::window_markers::attach_window_position_markers(buffers, new_window);
    }

    Ok(window_value(new_wid))
}
/// `(delete-window-internal WINDOW)` -> nil.
///
/// GNU Emacs exposes this primitive for low-level window internals. For the
/// compatibility surface we mirror the observable error behavior used by the
/// vm-compat coverage corpus.
#[doc(hidden)]
pub fn builtin_delete_window_internal(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_args("delete-window-internal", &args, 1)?;

    let wid = resolve_window_object_id_with_pred_in_state(
        frames,
        &mut buffers,
        args.first(),
        WindowDomain::Any,
    )?;
    if !frames.is_valid_window_id(wid) {
        // GNU Emacs treats deleting an already deleted window object as a no-op.
        return Ok(Value::NIL);
    }

    let fid = frames
        .find_valid_window_frame_id(wid)
        .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;

    let frame = frames
        .get(fid)
        .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
    // GNU's guard is that the window has NO PARENT (`src/window.c`):
    //
    //     parent = w->parent;
    //     if (NILP (parent))
    //       error ("Attempt to delete minibuffer or sole ordinary window");
    //
    // Exactly two windows on a frame are parentless -- the minibuffer and the
    // root -- and the message names both.  Testing `minibuffer ||
    // window_list().len() <= 1` instead came close but not close enough:
    // `window_list` counts LEAVES, so once the frame is split the root is an
    // internal window with two leaves under it, and deleting the ROOT slipped
    // past this to fail later as a plain "Deletion failed".
    if window_parent_id(frame, wid).is_none() {
        return Err(signal(
            "error",
            vec![Value::string(
                "Attempt to delete minibuffer or sole ordinary window",
            )],
        ));
    }

    let old_selected = frame.selected_window;
    let deleted_global_selected = frames.selected_frame().map(|f| f.id) == Some(fid)
        && frame.tree().subtree_ids(wid).contains(&old_selected);

    // GNU `Fdelete_window_internal` commits the sizes `lisp/window.el`'s
    // `delete-window` staged in `new_pixel` (`window_resize_apply`), rather
    // than laying the surviving windows out afresh.  The Lisp layer is what
    // decides which sibling absorbs the deleted window's space.
    // It refuses sizes that do not fill the frame before anything changes.
    let staged_fits = frames.get(fid).is_some_and(|frame| {
        let cells = WindowBodyCellSize::new(frame.char_width, frame.char_height);
        crate::window::staged_deletion_fits(frame.tree(), wid, cells)
    });
    if !staged_fits {
        return Err(signal("error", vec![Value::string("Deletion failed")]));
    }
    unshow::unshow_subtree_buffers(frames, &mut buffers, fid, wid, None);
    if frames.delete_window_with_resize(fid, wid, DeleteResize::ApplyStaged) {
        let new_selected = if deleted_global_selected {
            // GNU `Fdelete_window_internal` (`src/window.c:5810-5825`) calls
            // `Fselect_window (new_selected_window, Qt)` when the globally
            // selected window died: switch `current-buffer` and restore the
            // surviving window's point without recording (`use-time` and
            // `buffer-list` stay untouched; `delete-window` records afterward
            // via `set-frame-selected-window`).
            note_selected_window_buffer_in_state(frames, &mut buffers, fid);
            frames.get(fid).map(|frame| frame.selected_window)
        } else {
            None
        };
        if new_selected.is_some() {
            select_selected_window_buffer(eval, fid);
        }
        if let Some(new_selected) = new_selected {
            eval.gnu_mark_selection(Some(old_selected), new_selected, false);
        }
        adjust_frame_glyph_matrices(eval, fid);
        // GNU `Fdelete_window_internal` sets `FRAME_WINDOW_CHANGE` after the
        // tree mutation (window.c).  `run_window_change_functions` promotes
        // that frame flag to `windows_or_buffers_changed` before
        // `update_menu_bar` (xdisp.c), so deleting Calendar's temporary
        // window rebuilds the menu. This and an ordinary-window buffer swap
        // are separate mutation sites with the same typed GNU
        // `windows_or_buffers_changed` rebuild reason.
        eval.gnu_mark_frame_redisplay(fid);
        eval.gnu_mark_frame_window_change(fid);
        eval.request_menu_bar_rebuild(
            neovm_eval::emacs_core::eval::MenuBarRebuildReason::WindowsOrBuffersChanged,
        );
        Ok(Value::NIL)
    } else {
        Err(signal("error", vec![Value::string("Deletion failed")]))
    }
}
/// `(delete-other-windows-internal &optional WINDOW ROOT)` -> nil.
///
/// Replace ROOT with its descendant WINDOW, defaulting ROOT to WINDOW's frame
/// root.
#[doc(hidden)]
pub fn builtin_delete_other_windows_internal(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("delete-other-windows-internal", &args, 2)?;
    let (fid, keep_wid, root_wid, explicit_root, is_minibuffer, is_ancestor) = {
        let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
        let (fid, keep_wid) = resolve_window_id_with_pred_in_state(
            frames,
            &mut buffers,
            args.first(),
            WindowDomain::Valid,
        )?;
        let (root_wid, explicit_root) = if args.get(1).is_none_or(|root| root.is_nil()) {
            let frame = frames
                .get(fid)
                .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
            (frame.root_window().id(), false)
        } else {
            let root_wid = resolve_window_object_id_with_pred_in_state(
                frames,
                &mut buffers,
                args.get(1),
                crate::emacs_core::window_cmds::WindowDomain::Valid,
            )?;
            if frames.find_valid_window_frame_id(root_wid) != Some(fid) {
                return Err(signal(
                    "error",
                    vec![Value::string(
                        "Specified root is not an ancestor of specified window",
                    )],
                ));
            }
            (root_wid, true)
        };
        let frame = frames
            .get(fid)
            .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
        // GNU `Fdelete_other_windows_internal` (`src/window.c:3504-3515`) walks
        // `window->parent` upward when ROOT is explicitly supplied, so passing
        // `root == window` (or any non-ancestor) signals an error before any
        // no-op or selection check.
        let is_ancestor = if explicit_root {
            let mut cursor = frame.tree().parent_of(keep_wid);
            let mut found = false;
            while let Some(parent_id) = cursor {
                if parent_id == root_wid {
                    found = true;
                    break;
                }
                cursor = frame.tree().parent_of(parent_id);
            }
            found
        } else {
            true
        };
        let is_minibuffer = is_minibuffer_window(frames, fid, keep_wid);
        (
            fid,
            keep_wid,
            root_wid,
            explicit_root,
            is_minibuffer,
            is_ancestor,
        )
    };
    if explicit_root && !is_ancestor {
        return Err(signal(
            "error",
            vec![Value::string(
                "Specified root is not an ancestor of specified window",
            )],
        ));
    }
    if keep_wid == root_wid {
        return Ok(Value::NIL);
    }
    if is_minibuffer {
        return Err(signal(
            "error",
            vec![Value::string("Can't expand minibuffer to full frame")],
        ));
    }

    // GNU `Fdelete_other_windows_internal` (`src/window.c:3526-3573`) ensures
    // the kept window (or a surviving leaf inside a kept internal window) is
    // selected before modifying the tree:
    // - On the selected frame: `Fselect_window (target, Qnil)`, updating
    //   `window-use-time`, `current-buffer`, point, `record_buffer`, chrome
    //   dirty state, and `buffer-list-update-hook`.
    // - On a non-selected frame: `fset_selected_window (f, target)` only,
    //   leaving `selected-frame`, `current-buffer`, and `window-use-time`
    //   untouched.
    // - When WINDOW is internal and the frame's selected window lies outside
    //   WINDOW's subtree, GNU steps backwards with
    //   `Fprevious_window (swindow, Qlambda, Qnil)` until entering WINDOW's
    //   subtree, which lands on WINDOW's last leaf in cyclic pre-order.
    let target_on_selected_frame: Option<WindowId> = {
        let frames = eval.frame_manager_mut();
        let is_selected_frame = frames.selected_frame().map(|f| f.id) == Some(fid);
        if let Some(frame) = frames.get_mut(fid) {
            let current_selected = frame.selected_window;
            let target = if frame
                .find_window(keep_wid)
                .is_some_and(crate::window::Window::is_leaf)
            {
                Some(keep_wid)
            } else if frame
                .tree()
                .subtree_ids(keep_wid)
                .contains(&current_selected)
            {
                Some(current_selected)
            } else {
                frame.tree().leaf_ids_of(keep_wid).last().copied()
            };
            match target {
                Some(target_wid) if target_wid != current_selected => {
                    if is_selected_frame {
                        Some(target_wid)
                    } else {
                        frame.select_window(target_wid);
                        None
                    }
                }
                _ => None,
            }
        } else {
            None
        }
    };
    if let Some(target_wid) = target_on_selected_frame {
        select_window(
            eval,
            target_wid,
            Value::NIL,
            FrameFocusTracking::FollowSelection,
        )?;
    }

    // GNU `Fdelete_other_windows_internal` (`src/window.c:3595-3638`):
    // if WINDOW is an internal (combination) window, resize its children
    // vertically and horizontally through `window--resize-root-window` before
    // replacing ROOT. If resizing fails, fall back to the selected window.
    let mut final_keep_wid = keep_wid;
    let internal_resize_plan = eval.frame_manager().get(fid).and_then(|frame| {
        let keep_win = frame.find_window(keep_wid)?;
        if keep_win.is_leaf() {
            return None;
        }
        let root_win = frame.find_window(root_wid)?;
        Some((
            *root_win.bounds(),
            root_win.left_col(),
            root_win.top_line(),
            *keep_win.bounds(),
            frame.selected_window,
        ))
    });
    if let Some((r_bounds, r_left_col, r_top_line, w_bounds, swindow)) = internal_resize_plan {
        let mut resize_failed = false;
        if let Some(frame) = eval.frame_manager_mut().get_mut(fid)
            && let Some(win) = frame.find_window_mut(keep_wid)
        {
            let mut b = *win.bounds();
            b.y = r_bounds.y;
            win.set_bounds(b);
            win.set_top_line(r_top_line);
        }
        let v_delta = (r_bounds.height - w_bounds.height).round() as i64;
        if resize_planner::resize_window_with_lisp_planner(
            eval,
            fid,
            keep_wid,
            v_delta,
            None,
            resize_planner::ResizeDimension::Height,
        )? == resize_planner::WindowResizePlannerOutcome::Rejected
        {
            resize_failed = true;
        }
        if !resize_failed {
            if let Some(frame) = eval.frame_manager_mut().get_mut(fid)
                && let Some(win) = frame.find_window_mut(keep_wid)
            {
                let mut b = *win.bounds();
                b.x = r_bounds.x;
                win.set_bounds(b);
                win.set_left_col(r_left_col);
            }
            let h_delta = (r_bounds.width - w_bounds.width).round() as i64;
            if resize_planner::resize_window_with_lisp_planner(
                eval,
                fid,
                keep_wid,
                h_delta,
                None,
                resize_planner::ResizeDimension::Width,
            )? == resize_planner::WindowResizePlannerOutcome::Rejected
            {
                resize_failed = true;
            }
        }
        if resize_failed {
            final_keep_wid = swindow;
        }
    }

    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    unshow::unshow_subtree_buffers(frames, &mut buffers, fid, root_wid, Some(final_keep_wid));
    if !frames.keep_only_window_in_subtree(fid, final_keep_wid, root_wid) {
        return Err(signal(
            "error",
            vec![Value::string(
                "Specified root is not an ancestor of specified window",
            )],
        ));
    }
    // GNU `Fdelete_other_windows_internal` (`src/window.c:3672-3673`):
    // assign new total sizes for both axes after replacing ROOT.
    resize_planner::reconcile_frame_pixel_to_total(
        eval,
        fid,
        resize_planner::ResizeDimension::Height,
    )?;
    resize_planner::reconcile_frame_pixel_to_total(
        eval,
        fid,
        resize_planner::ResizeDimension::Width,
    )?;
    adjust_frame_glyph_matrices(eval, fid);
    eval.gnu_mark_frame_redisplay(fid);
    eval.gnu_mark_frame_window_change(fid);
    Ok(Value::NIL)
}
#[doc(hidden)]
pub fn remember_selected_window_point_in_state(
    frames: &mut FrameManager,
    buffers: &mut neovm_edit::buffer::BufferManagerMut<'_>,
    fid: FrameId,
) {
    let Some(frame) = frames.get(fid) else {
        return;
    };
    let selected_wid = frame.selected_window;
    let Some(buffer_id) = frame
        .find_window(selected_wid)
        .and_then(|window| window.buffer_id())
    else {
        return;
    };
    let Some(point) = buffers
        .get(buffer_id)
        .map(|buffer| buffer.point_char_pos().get().saturating_add(1))
    else {
        return;
    };
    if let Some(window) = frames
        .get_mut(fid)
        .and_then(|frame| frame.find_window_mut(selected_wid))
    {
        crate::window::window_markers::set_window_point_with_marker(
            buffers,
            window,
            lisp_char_pos_from_one_based_usize(point),
        );
    }
}

/// GNU `Fselect_window`'s `Fset_buffer (w->contents)` (window.c:536) for
/// FID's selected window, then that window's point. The switch goes through
/// the Context seam, so the host mirrors follow the buffer.
#[doc(hidden)]
pub fn select_selected_window_buffer(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    fid: FrameId,
) {
    let Some((buffer_id, point)) = eval
        .frame_manager()
        .get(fid)
        .and_then(|frame| frame.find_window(frame.selected_window))
        .and_then(|window| match window {
            Window::Leaf {
                buffer_id, point, ..
            } => Some((*buffer_id, *point)),
            Window::Internal { .. } => None,
        })
    else {
        return;
    };
    // GNU `command_loop_1` only realigns `current_buffer` with
    // `selected_window` via `set_buffer_internal`; it does not call
    // `record_buffer`.  Selection/display primitives record explicitly.
    let _ = eval.select_current_buffer(buffer_id, neovm_edit::buffer::BufferRecording::Unrecorded);
    let mut buffers = eval.buffer_manager_view_mut();
    if let Some(buffer) = buffers.get(buffer_id) {
        let byte_pos = buffer.lisp_pos_to_emacs_byte_pos(point);
        let _ = buffers.goto_buffer_emacs_byte_pos(buffer_id, byte_pos);
    }
}

fn selected_window_buffer_state_in_frame(
    frames: &FrameManager,
    fid: FrameId,
) -> Option<(WindowId, BufferId)> {
    let frame = frames.get(fid)?;
    let selected_wid = frame.selected_window;
    let buffer_id = frame.find_window(selected_wid)?.buffer_id()?;
    Some((selected_wid, buffer_id))
}

fn note_selected_window_buffer_in_state(
    frames: &FrameManager,
    buffers: &mut neovm_edit::buffer::BufferManagerMut<'_>,
    fid: FrameId,
) {
    let Some((selected_wid, buffer_id)) = selected_window_buffer_state_in_frame(frames, fid) else {
        return;
    };
    let _ = buffers.set_buffer_last_selected_window(buffer_id, Some(selected_wid));
}

pub(crate) fn update_buffer_display_metadata_in_state(
    buffers: &mut neovm_edit::buffer::BufferManagerMut<'_>,
    buffer_id: BufferId,
    time_output: neovm_value::time_core::LispTimeOutput,
) -> EvalResult {
    let display_time = neovm_value::time_core::current_time_value(time_output);
    let Some(count) = buffers.get(buffer_id).map(|buffer| {
        buffer
            .buffer_local_value("buffer-display-count")
            .and_then(|v| v.as_fixnum())
    }) else {
        return Ok(Value::NIL);
    };
    if let Some(count) = count {
        let _ = buffers.set_buffer_local_property(
            buffer_id,
            "buffer-display-count",
            Value::fixnum(count.saturating_add(1)),
        );
    }
    let _ = buffers.set_buffer_local_property(buffer_id, "buffer-display-time", display_time);
    Ok(Value::NIL)
}

#[doc(hidden)]
pub fn record_buffer_in_state(
    frames: &mut FrameManager,
    buffers: &mut neovm_edit::buffer::BufferManagerMut<'_>,
    buffer_id: BufferId,
    fid: FrameId,
) -> EvalResult {
    // Move to front of global buffer order (Vbuffer_alist equivalent).
    match buffers.note_buffer_display(buffer_id) {
        Some(neovm_edit::buffer::BufferListing::Listed) => {
            // Update frame buffer lists (GNU record_buffer, buffer.c:2224-2226).
            if let Some(frame) = frames.get_mut(fid) {
                frame.buffer_list.retain(|bid| *bid != buffer_id);
                frame.buffer_list.insert(0, buffer_id);
                frame.buried_buffer_list.retain(|bid| *bid != buffer_id);
            }
        }
        // `kill-buffer` took this buffer off the frames' lists and the buffer
        // list before its window repair, and a signal there left it live.
        // GNU's `record_buffer` assumes the buffer is on `Vbuffer_alist`
        // (buffer.c:2212-2221) and crashes on such a buffer, so there is no
        // GNU result to match; Neomacs keeps it off every list, as the kill
        // left it.  A dead buffer is recorded nowhere.
        Some(neovm_edit::buffer::BufferListing::DelistedForKill) | None => {}
    }
    Ok(Value::NIL)
}

/// `(select-window WINDOW &optional NORECORD)` -> WINDOW.
#[doc(hidden)]
pub fn builtin_select_window(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_min_args("select-window", &args, 1)?;
    expect_max_args("select-window", &args, 2)?;
    let wid = match args.first().and_then(window_id_from_designator) {
        Some(wid) => wid,
        None => {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("window-live-p"), args[0]],
            ));
        }
    };
    if eval.frame_manager().is_live_window_id(wid)
        && eval.frame_manager().find_window_frame_id(wid)
            != eval.frame_manager().selected_frame().map(|frame| frame.id)
    {
        eval.fit_mini_window_before_frame_switch()?;
    }
    select_window(
        eval,
        wid,
        args.get(1).copied().unwrap_or(Value::NIL),
        FrameFocusTracking::FollowSelection,
    )
}

/// Commit window/frame/buffer selection together before running Lisp hooks.
/// Frame selection and input-driven frame switches share this transaction.
pub(crate) fn select_window(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    wid: WindowId,
    norecord: Value,
    focus_tracking: FrameFocusTracking,
) -> EvalResult {
    let symbol_mode = eval.symbol_mode();
    // GNU `Fselect_window' does `CHECK_LIVE_WINDOW(window)': an internal
    // (non-leaf) window such as `(window-parent W)' is a valid window but not a
    // *live* one, so selecting it signals `wrong-type-argument window-live-p'.
    if !eval.frame_manager().is_live_window_id(wid) {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("window-live-p"), window_value(wid)],
        ));
    }
    let old_selected = eval
        .frame_manager()
        .selected_frame()
        .map(|frame| frame.selected_window);
    let selection_changed = eval
        .frame_manager()
        .selected_frame()
        .is_none_or(|frame| frame.selected_window != wid);
    if selection_changed {
        // Publish while the old window is still globally selected. GNU
        // window.c:542-553 treats non-nil NORECORD other than this symbol
        // as global SOME without marking either individual window.
        eval.gnu_mark_selection(
            old_selected,
            wid,
            norecord.is_nil() || norecord.is_symbol_named("mark-for-redisplay", symbol_mode),
        );
    }
    let (fid, record_selection, run_buffer_list_hook, frame_changed, reset_input_frame) = {
        let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
        let selected_fid = ensure_selected_frame_id_in_state(frames, &mut buffers);
        // GNU `select_window' derives WINDOW_FRAME and selects that frame when
        // it differs.  Posframe/transient relies on this for child-frame roots.
        let fid = frames.find_window_frame_id(wid).ok_or_else(|| {
            signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("window-live-p"), window_value(wid)],
            )
        })?;
        let record_selection = norecord.is_nil();
        remember_selected_window_point_in_state(frames, &mut buffers, selected_fid);
        {
            let frame = frames
                .get_mut(fid)
                .ok_or_else(|| signal("error", vec![Value::string("No window frame")]))?;
            if !frame.select_window(wid) {
                return Err(signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("window-live-p"), window_value(wid)],
                ));
            }
        }
        let frame_changed = fid != selected_fid;
        let reset_input_frame = frame_changed
            && frames
                .get(fid)
                .is_some_and(|frame| frame.effective_window_system().is_some())
            && !frames.frame_ancestor_p(fid, selected_fid);
        if frame_changed && !frames.select_frame_with_focus_tracking(fid, focus_tracking) {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("window-live-p"), window_value(wid)],
            ));
        }
        if record_selection {
            let _ = frames.note_window_selected(wid);
        }
        note_selected_window_buffer_in_state(frames, &mut buffers, fid);
        // GNU Fselect_window calls record_buffer when NORECORD is nil.
        // record_buffer updates buffer lists and hooks; display count/time are
        // updated by set_window_buffer, not by selecting an already visible
        // window.
        if record_selection
            && let Some(buffer_id) = frames
                .get(fid)
                .and_then(|f| f.find_window(wid))
                .and_then(Window::buffer_id)
        {
            record_buffer_in_state(frames, &mut buffers, buffer_id, fid)?;
        }
        let run_buffer_list_hook = record_selection
            && selected_window_buffer_state_in_frame(frames, fid)
                .is_some_and(|(_, buffer_id)| !buffers.buffer_hooks_inhibited(buffer_id));
        (
            fid,
            record_selection,
            run_buffer_list_hook,
            frame_changed,
            reset_input_frame,
        )
    };
    // The buffer switch and the window's point, through the Context seam.
    // Neither the selected-window note nor record_buffer above reads the
    // current buffer, and no Lisp runs between them and this switch.
    select_selected_window_buffer(eval, fid);
    if frame_changed {
        super::frame::sync_gui_frame_focus_redirects(eval)?;
        eval.sync_keyboard_terminal_owner();
    }
    if selection_changed {
        // GNU window.c marks old/new chrome only for recorded selection or
        // mark-for-redisplay. Temporary hook selection raises SOME through
        // gnu_mark_selection without invalidating retained mode-line output.
        if norecord.is_nil() || norecord.is_symbol_named("mark-for-redisplay", symbol_mode) {
            if let Some(old) = old_selected {
                eval.mark_chrome_dirty_window(old);
            }
            eval.mark_chrome_dirty_window(wid);
        }
        eval.request_menu_bar_rebuild(
            neovm_eval::emacs_core::eval::MenuBarRebuildReason::WindowsOrBuffersChanged,
        );
    }
    if record_selection && run_buffer_list_hook {
        neovm_eval::emacs_core::builtins::run_buffer_list_update_hook(eval)?;
    }
    // GNU select_window crosses frames through Fselect_frame/do_switch_frame.
    // Invalidate its cached input owner for a non-ancestor GUI switch, so a
    // subsequent physical key can reselect its source without a new focus
    // notification. Do not reset TTYs, where post-command selection can loop.
    if reset_input_frame {
        eval.command_loop_mut()
            .keyboard
            .kboard
            .clear_internal_last_event_frame();
    }
    Ok(window_value(wid))
}
/// `(other-window-for-scrolling)` -> window object used for scrolling.
#[doc(hidden)]
pub fn builtin_other_window_for_scrolling(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("other-window-for-scrolling", &args, 0)?;

    let (selected_wid, selected_is_mini) = {
        let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
        let fid = ensure_selected_frame_id_in_state(frames, &mut buffers);
        let frame = frames
            .get(fid)
            .ok_or_else(|| signal("error", vec![Value::string("No selected frame")]))?;
        let sel = frame.selected_window;
        (sel, frame.minibuffer_window == Some(sel))
    };
    let selected_window = window_value(selected_wid);

    // GNU `Fother_window_for_scrolling` (`src/window.c:7067-7098`):
    // 1. In minibuffer with `minibuffer-scroll-window` non-nil.
    // 2. Live buffer in `other-window-scroll-buffer` (via `get-buffer-window`,
    //    falling back to `display-buffer (buf, t, nil)`).
    // 3. Callable `other-window-scroll-default`.
    // 4. Neighboring window via `next-window` on this frame, then visible frames.
    let minibuf_scroll_window = eval.visible_variable_value_or_nil("minibuffer-scroll-window");
    let scroll_buffer = eval.visible_variable_value_or_nil("other-window-scroll-buffer");
    let scroll_buffer_live = scroll_buffer
        .as_buffer_id()
        .is_some_and(|bid| eval.edit.buffers.get(bid).is_some());
    let scroll_default = eval.visible_variable_value_or_nil("other-window-scroll-default");

    let window = if selected_is_mini && !minibuf_scroll_window.is_nil() {
        minibuf_scroll_window
    } else if scroll_buffer_live {
        let existing = builtin_get_buffer_window(eval, &[scroll_buffer, Value::NIL])?;
        if existing.is_nil() {
            eval.apply(
                Value::symbol("display-buffer"),
                vec![scroll_buffer, Value::T, Value::NIL],
            )?
        } else {
            existing
        }
    } else if !scroll_default.is_nil() {
        let root_scope = eval.save_specpdl_roots();
        if scroll_default.is_heap_object() {
            eval.push_specpdl_root(scroll_default);
        }
        let is_fn = eval
            .apply(Value::symbol("functionp"), vec![scroll_default])
            .map(|v| v.is_truthy());
        let resolved = match is_fn {
            Ok(true) => eval.apply(scroll_default, vec![]),
            Ok(false) => {
                let candidate = builtin_next_window(
                    eval,
                    &[selected_window, Value::symbol("lambda"), Value::NIL],
                );
                match candidate {
                    Ok(c) if c.bits() == selected_window.bits() => builtin_next_window(
                        eval,
                        &[c, Value::symbol("lambda"), Value::symbol("visible")],
                    ),
                    other => other,
                }
            }
            Err(flow) => Err(flow),
        };
        eval.restore_specpdl_roots(root_scope);
        resolved?
    } else {
        let candidate = builtin_next_window(
            eval,
            &[selected_window, Value::symbol("lambda"), Value::NIL],
        )?;
        if candidate.bits() == selected_window.bits() {
            builtin_next_window(
                eval,
                &[candidate, Value::symbol("lambda"), Value::symbol("visible")],
            )?
        } else {
            candidate
        }
    };

    // GNU `CHECK_LIVE_WINDOW (window)` (`src/window.c:7092`).
    let is_live_window = window.as_window_id().is_some_and(|wid| {
        let wid = WindowId(wid);
        eval.frame_manager()
            .find_window_frame_id(wid)
            .and_then(|fid| eval.frame_manager().get(fid))
            .and_then(|frame| frame.find_window(wid))
            .is_some_and(Window::is_leaf)
    });
    if !is_live_window {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("window-live-p"), window],
        ));
    }

    // GNU `src/window.c:7094` compares against the LIVE `selected_window`, not
    // the pre-callback snapshot (callbacks like `other-window-scroll-default`
    // or `display-buffer` may change the selected window).
    let live_selected_window = eval
        .frame_manager()
        .selected_frame()
        .map(|f| window_value(f.selected_window))
        .unwrap_or(selected_window);
    if window.bits() == live_selected_window.bits() {
        return Err(signal(
            "error",
            vec![Value::string("There is no other window")],
        ));
    }

    Ok(window)
}
/// `(next-window &optional WINDOW MINIBUF ALL-FRAMES)` -> window object.
#[doc(hidden)]
pub fn builtin_next_window(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("next-window", &args, 3)?;
    window_cycle::cycle_window(eval, args, window_cycle::WindowCycleDirection::Next)
}
/// `(previous-window &optional WINDOW MINIBUF ALL-FRAMES)` -> window object.
#[doc(hidden)]
pub fn builtin_previous_window(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("previous-window", &args, 3)?;
    window_cycle::cycle_window(eval, args, window_cycle::WindowCycleDirection::Previous)
}
/// Redisplay obligations produced by one successful `set-window-buffer`.
///
/// GNU's `set_window_buffer` always calls `wset_update_mode_line`; changing an
/// ordinary window's buffer additionally records `FRAME_WINDOW_CHANGE`, while
/// minibuffer windows are deliberately excluded (window.c).  Keeping those
/// cases as an enum prevents the two effects from being collapsed when the
/// structural mutation is performed through split Rust borrows.  The immediate
/// chrome invalidation is published here; redisplay's window-hook snapshot owns
/// the later ordinary-window change notification.
#[must_use = "a window-buffer transition must publish its redisplay effects"]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum WindowBufferDisplayEffect {
    SameBuffer(crate::window::WindowId),
    MinibufferChanged(crate::window::WindowId),
    OrdinaryWindowChanged(crate::window::WindowId),
}

impl WindowBufferDisplayEffect {
    fn classify(window: crate::window::WindowId, changed: bool, minibuffer_window: bool) -> Self {
        match (changed, minibuffer_window) {
            (false, _) => Self::SameBuffer(window),
            (true, true) => Self::MinibufferChanged(window),
            (true, false) => Self::OrdinaryWindowChanged(window),
        }
    }

    fn window(self) -> crate::window::WindowId {
        match self {
            Self::SameBuffer(window)
            | Self::MinibufferChanged(window)
            | Self::OrdinaryWindowChanged(window) => window,
        }
    }

    fn apply(self, eval: &mut neovm_eval::emacs_core::eval::Context) {
        let window = self.window();
        // `mark_chrome_dirty_window` is GNU's wset_update_mode_line /
        // wset_redisplay pair.  It already crosses the broad menu boundary for
        // every nonselected window, exactly as `wset_redisplay` does.
        eval.mark_chrome_dirty_window(window);
        eval.gnu_mark_window_mode_line(window);

        // Do not promote `OrdinaryWindowChanged` directly to a menu rebuild.
        // GNU records FRAME_WINDOW_CHANGE here, but `prepare_menu_bars` runs
        // before `run_window_change_functions` observes that flag.  Therefore
        // a selected-window switch between equally modified buffers retains
        // the prepared menu (Buffer Menu and Ibuffer rely on this timing).
        // Neomacs' redisplay-owned window-hook snapshot observes the ordinary
        // buffer transition independently; this effect only publishes the
        // immediate wset_update_mode_line / wset_redisplay obligation.
    }
}

/// `(set-window-buffer WINDOW BUFFER-OR-NAME &optional KEEP-MARGINS)` -> nil.
#[doc(hidden)]
pub fn builtin_set_window_buffer(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_min_args("set-window-buffer", &args, 2)?;
    expect_max_args("set-window-buffer", &args, 3)?;
    let record_window_buffer_sym = neovm_value::intern::intern("record-window-buffer");
    let use_lisp_record_window_buffer = eval.should_invoke_preloaded_lisp(record_window_buffer_sym);

    // Phase 1: resolve window and buffer, check dedication, clear weak
    // dedication, and decide whether GNU's `calln (Qrecord_window_buffer,
    // window)` (`src/window.c:4475`) must run before `unshow_buffer`.
    let (fid, wid, buf_id, keep_margins, needs_lisp_record_window_buffer) = {
        let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
        let (fid, wid) = resolve_window_id_in_state(frames, &mut buffers, args.first())?;
        let buf_id = match args[1].kind() {
            ValueKind::Veclike(VecLikeType::Buffer) => {
                let bid = args[1].as_buffer_id().unwrap();
                if buffers.get(bid).is_none() {
                    return Err(signal(
                        "error",
                        vec![Value::string("Attempt to display deleted buffer")],
                    ));
                }
                bid
            }
            ValueKind::String => match find_buffer_by_name_arg(&buffers, &args[1])? {
                Some(id) => id,
                None => {
                    return Err(signal(
                        LispCondition::WrongTypeArgument,
                        vec![Value::symbol("bufferp"), Value::NIL],
                    ));
                }
            },
            _ => {
                return Err(signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("stringp"), args[1]],
                ));
            }
        };

        let keep_margins = args.get(2).is_some_and(|arg| !arg.is_nil());
        let old_state = frames
            .get(fid)
            .and_then(|f| f.find_window(wid))
            .and_then(|window| match window {
                Window::Leaf {
                    buffer_id,
                    dedicated,
                    ..
                } => Some((*buffer_id, *dedicated)),
                _ => None,
            });
        let mut needs_lisp_record = false;
        if let Some((old_buffer_id, dedicated)) = old_state
            && old_buffer_id != buf_id
        {
            if dedicated == Value::T {
                let old_buffer_name = buffers
                    .get(old_buffer_id)
                    .map(|buffer| buffer.name_runtime_string_owned())
                    .unwrap_or_else(|| "*deleted*".to_string());
                return Err(signal(
                    "error",
                    vec![Value::string(format!(
                        "Window is dedicated to ‘{old_buffer_name}’"
                    ))],
                ));
            }
            // GNU `Fset_window_buffer` clears a weak (non-t) dedication
            // BEFORE `record-window-buffer` runs (`src/window.c:4473-4475`).
            if dedicated != Value::NIL
                && let Some(Window::Leaf { dedicated, .. }) = frames
                    .get_mut(fid)
                    .and_then(|frame| frame.find_window_mut(wid))
            {
                *dedicated = Value::NIL;
            }
            needs_lisp_record = use_lisp_record_window_buffer;
        }
        (fid, wid, buf_id, keep_margins, needs_lisp_record)
    };

    if needs_lisp_record_window_buffer {
        // GNU `Fset_window_buffer` (`src/window.c:4475`): invoke Lisp
        // `record-window-buffer` while the window still displays the outgoing
        // buffer, preserving `window-point-insertion-type` and running
        // `buffer-list-update-hook`.
        eval.apply(
            Value::from_sym_id(record_window_buffer_sym),
            vec![window_value(wid)],
        )?;
    }

    let (run_buffer_list_hook, display_effect) = {
        let (frames, mut buffers, minibuffers) =
            eval.frame_manager_buffer_view_and_minibuffers_mut();
        if buffers.get(buf_id).is_none() {
            return Err(signal(
                "error",
                vec![Value::string("Attempt to display deleted buffer")],
            ));
        }
        let _ = ensure_selected_frame_id_in_state(frames, &mut buffers);
        let old_state = frames
            .get(fid)
            .and_then(|f| f.find_window(wid))
            .and_then(|window| match window {
                Window::Leaf {
                    buffer_id,
                    window_start,
                    point,
                    dedicated,
                    ..
                } => Some((*buffer_id, *window_start, *point, *dedicated)),
                _ => None,
            });
        let Some((old_buffer_id, old_window_start, old_point, _dedicated)) = old_state else {
            return Err(signal("error", vec![Value::string("Window is deleted")]));
        };
        let mut run_buffer_list_hook = false;
        unshow::unshow_window_buffer(frames, &mut buffers, wid);
        if old_buffer_id != buf_id {
            if needs_lisp_record_window_buffer {
                // `record-window-buffer` already pushed the outgoing buffer and
                // ran `buffer-list-update-hook`; still discard the incoming
                // buffer from prev/next lists as GNU `set_window_buffer` does.
                discard_buffers_from_window_history(frames, wid, &[Value::make_buffer(buf_id)])?;
            } else {
                run_buffer_list_hook = record_window_buffer_change_history_in_state(
                    frames,
                    minibuffers,
                    &buffers,
                    fid,
                    wid,
                    WindowBufferHistoryChange {
                        outgoing_buffer_id: old_buffer_id,
                        incoming_buffer_id: buf_id,
                        outgoing_window_start: old_window_start,
                        outgoing_window_point: old_point,
                    },
                )?;
            }
        } else {
            discard_buffers_from_window_history(frames, wid, &[Value::make_buffer(buf_id)])?;
        }
        let changed = old_buffer_id != buf_id;
        let minibuffer_window = frames
            .get(fid)
            .is_some_and(|frame| frame.minibuffer_window == Some(wid));
        let display_effect = WindowBufferDisplayEffect::classify(wid, changed, minibuffer_window);
        (run_buffer_list_hook, display_effect)
    };
    if run_buffer_list_hook {
        neovm_eval::emacs_core::builtins::run_buffer_list_update_hook(eval)?;
    }
    let time_output =
        neovm_eval::emacs_core::builtins::misc_eval::lisp_time_output_from_context(eval)?;
    let pending_chrome = {
        let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
        if buffers.get(buf_id).is_none() {
            return Err(signal(
                "error",
                vec![Value::string("Attempt to display deleted buffer")],
            ));
        }
        // GNU reads the buffer-local values in `set_window_buffer` and
        // passes them RAW to the three setters, which extract, validate and
        // store in GNU's order after the buffer is installed
        // (src/window.c:4402-4411). Nothing here may extract or validate.
        let next_margins = (!keep_margins).then(|| WindowMarginDefaults {
            left: buffer_local_value(&buffers, buf_id, "left-margin-width"),
            right: buffer_local_value(&buffers, buf_id, "right-margin-width"),
        });
        let next_fringes = (!keep_margins).then(|| WindowFringeDefaults {
            left_width: buffer_local_value(&buffers, buf_id, "left-fringe-width"),
            right_width: buffer_local_value(&buffers, buf_id, "right-fringe-width"),
            outside_margins: buffer_local_value(&buffers, buf_id, "fringes-outside-margins")
                .is_truthy(),
        });
        let next_scroll_bars = (!keep_margins).then(|| WindowScrollBarDefaults {
            vertical_width: buffer_local_value(&buffers, buf_id, "scroll-bar-width"),
            vertical_type: buffer_local_value(&buffers, buf_id, "vertical-scroll-bar"),
            horizontal_height: buffer_local_value(&buffers, buf_id, "scroll-bar-height"),
            horizontal_type: buffer_local_value(&buffers, buf_id, "horizontal-scroll-bar"),
        });
        let old_state = frames
            .get(fid)
            .and_then(|frame| frame.find_window(wid))
            .and_then(|window| match window {
                Window::Leaf {
                    buffer_id,
                    window_start,
                    point,
                    dedicated,
                    ..
                } => Some((*buffer_id, *window_start, *point, *dedicated)),
                _ => None,
            });
        let selected_window = frames.get(fid).map(|frame| frame.selected_window);
        let same_buffer = old_state.is_some_and(|(old_buffer_id, _, _, _)| old_buffer_id == buf_id);
        let (next_window_start, next_point) = if same_buffer && keep_margins {
            old_state
                .map(|(_, window_start, point, _)| {
                    (
                        window_start.max(LispCharPos1::ONE),
                        point.max(LispCharPos1::ONE),
                    )
                })
                .unwrap_or((LispCharPos1::ONE, LispCharPos1::ONE))
        } else {
            let display = buffers
                .get(buf_id)
                .map(FreshWindowDisplay::of_buffer)
                .unwrap_or(FreshWindowDisplay::at_buffer_start(buf_id));
            (display.window_start(), display.point())
        };
        // GNU `set_window_buffer` order: install, bookkeeping (display
        // count/time, markers, last-selected), then the FALLIBLE chrome
        // setters: fringes, scroll bars, margins LAST (src/window.c:4347-4411).
        // Only a real install yields the token; a vanished window skips the
        // bookkeeping and chrome steps but still runs the call tail below.
        let installed = frames.install_set_window_buffer_state(
            wid,
            buf_id,
            next_window_start,
            next_point,
            same_buffer && keep_margins,
        )?;
        installed
            .map(|installed| {
                frames
                    .complete_set_window_buffer_bookkeeping(
                        installed,
                        selected_window,
                        &mut buffers,
                        time_output,
                    )
                    .map(|bookkept| {
                        (
                            bookkept,
                            WindowBufferDisplayDefaults {
                                margins: next_margins,
                                fringes: next_fringes,
                                scroll_bars: next_scroll_bars,
                            },
                        )
                    })
            })
            .transpose()?
    };
    let mut fringes_changed = false;
    if let Some((bookkept, defaults)) = pending_chrome {
        // GNU `set_window_buffer` marks the window for redisplay and a mode
        // line update BEFORE the fallible chrome setters (`window.c:4385-4386`),
        // so a chrome error cannot skip the mark.
        eval.gnu_mark_window_redisplay(wid);
        eval.mark_chrome_dirty_window(wid);
        let (frames, buffers) = eval.frame_manager_and_buffer_view_mut();
        fringes_changed = frames.apply_set_window_buffer_chrome(bookkept, defaults, &buffers)?;
        // GNU clears current rows even for the same buffer when margins are
        // reset. Adjustment can then repopulate only a changed real allocation;
        // the entire operation precedes eager window-scroll-functions.
        if !keep_margins && let Some(frame) = frames.get_mut(fid) {
            frame.tty_posn_apply_window_adjustment(wid);
        }
    }
    display_effect.apply(eval);
    if fringes_changed {
        // GNU `set_window_buffer` -> `set_window_fringes` (`src/window.c:4402,
        // 8566-8569`) sets `windows_or_buffers_changed = 35` on GUI frames when
        // `!keep_margins_p` and `set_window_fringes` reports a change (including
        // default `nil` = -1 vs non-zero frame fringe), crossing `update_menu_bar`
        // on the next redisplay after `switch-to-buffer`. The crossing is the
        // menu-bar recompute signal; it does not also mark every window for
        // redisplay, which GNU's `set_window_fringes` does for its own sake.
        eval.request_menu_bar_rebuild(
            neovm_eval::emacs_core::eval::MenuBarRebuildReason::WindowsOrBuffersChanged,
        );
    }
    super::xdisp::run_window_scroll_functions_for_window(eval, window_value(wid))?;
    // GNU sets this after the eager scroll callbacks (window.c:4427).
    if matches!(
        display_effect,
        WindowBufferDisplayEffect::OrdinaryWindowChanged(_)
    ) {
        eval.gnu_mark_frame_window_change(fid);
    }
    Ok(Value::NIL)
}

/// Record direction for the next accepted content replacement in WINDOW.
/// Lisp commands own semantic navigation; redisplay consumes this durable,
/// typed intent only after publishing the matching presentation.
#[doc(hidden)]
pub fn builtin_neomacs_record_window_navigation_intent(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_min_args("neomacs--record-window-navigation-intent", &args, 1)?;
    expect_max_args("neomacs--record-window-navigation-intent", &args, 2)?;
    let direction = navigation_transition_direction(args[0])?;
    let (_, window_id) = resolve_window_id_with_pred(eval, args.get(1), WindowDomain::Live)?;
    eval.frame_manager_mut()
        .record_window_navigation_intent(window_id, direction);
    Ok(Value::NIL)
}

/// Record direction for the next accepted frame-content replacement.
#[doc(hidden)]
pub fn builtin_neomacs_record_frame_navigation_intent(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_min_args("neomacs--record-frame-navigation-intent", &args, 1)?;
    expect_max_args("neomacs--record-frame-navigation-intent", &args, 2)?;
    let direction = navigation_transition_direction(args[0])?;
    let frame_id = resolve_frame_id(
        eval,
        args.get(1),
        crate::emacs_core::window_cmds::FrameDomain::Live,
    )?;
    eval.frame_manager_mut()
        .record_frame_navigation_intent(frame_id, direction);
    Ok(Value::NIL)
}

/// The terminal `x-create-frame` creates its frames on.  Neomacs's
/// window-system frames share the initial terminal's id; the minibuffer
/// window check (`src/frame.c:1322-1324`) compares against the same value.
const WINDOW_SYSTEM_FRAME_TERMINAL_ID: u64 = crate::emacs_core::terminal::pure::TERMINAL_ID;
const MIN_FRAME_COLS: i64 = 10;
pub(crate) const MIN_FRAME_TEXT_LINES: i64 = 5;
pub(crate) const FRAME_TEXT_LINES_PARAM: &str = "neovm--frame-text-lines";
pub(crate) const FRAME_TOTAL_COLS_PARAM: &str = "neovm--frame-total-cols";
pub(crate) const FRAME_TOTAL_LINES_PARAM: &str = "neovm--frame-total-lines";

#[derive(Clone, Copy, Debug)]
pub(crate) enum FrameSizeParam {
    Cells(i64),
    TextPixels(u32),
}

impl FrameSizeParam {
    fn is_zero(self) -> bool {
        match self {
            Self::Cells(n) => n == 0,
            Self::TextPixels(px) => px == 0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FrameResizeRequest {
    /// Preserve the current text height exactly, including partial rows.
    TextWidth(u32),
    TextPixels {
        width: u32,
        height: u32,
    },
    Cells {
        cols: i64,
        /// GUI text rows, including the minibuffer, excluding frame chrome.
        total_lines: i64,
    },
}

impl FrameResizeRequest {
    pub(crate) fn text_pixels(
        self,
        frames: &FrameManager,
        fid: FrameId,
    ) -> Result<(u32, u32), Flow> {
        match self {
            Self::TextWidth(width) => {
                let frame = frames
                    .get(fid)
                    .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
                Ok((width.max(1), frame_text_height_pixels(frame)))
            }
            Self::TextPixels { width, height } => Ok((width.max(1), height.max(1))),
            Self::Cells { cols, total_lines } => {
                live_gui_resize_pixels_from_logical_size(frames, fid, cols, total_lines)
            }
        }
    }

    pub(crate) fn logical_size(
        self,
        frames: &FrameManager,
        fid: FrameId,
    ) -> Result<(i64, i64), Flow> {
        let frame = frames
            .get(fid)
            .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
        Ok(match self {
            Self::TextWidth(width) => (
                ((width as f32) / frame.char_width.max(1.0))
                    .floor()
                    .max(1.0) as i64,
                frame_total_lines(frame),
            ),
            Self::Cells { cols, total_lines } => (cols.max(1), total_lines.max(1)),
            Self::TextPixels { width, height } => {
                let char_width = frame.char_width.max(1.0);
                let char_height = frame.char_height.max(1.0);
                (
                    ((width as f32) / char_width).floor().max(1.0) as i64,
                    ((height as f32) / char_height).floor().max(1.0) as i64,
                )
            }
        })
    }
}

pub(crate) fn frame_total_cols(frame: &crate::window::Frame) -> i64 {
    frame
        .fixed_parameter(crate::window::FrameQueryParam::TotalCols)
        .and_then(|v| v.as_int())
        .or_else(|| {
            frame
                .fixed_parameter(crate::window::FrameQueryParam::Width)
                .and_then(|v| v.as_int())
        })
        .unwrap_or(frame.columns() as i64)
}

pub(crate) fn frame_is_top_level_non_window(frame: &crate::window::Frame) -> bool {
    frame.effective_window_system().is_none() && frame.parent_frame.as_frame_id().is_none()
}

/// GNU `Fframe_parameters` reports the `height` parameter of a top-level
/// terminal frame from live geometry as FRAME_LINES (frame.c): the whole
/// terminal minus the realized menu-bar / tab-bar rows (the minibuffer stays
/// INCLUDED). `frame.lines()` is FRAME_TOTAL_LINES (the whole terminal), so
/// subtract the top margin here. Only realized (displayed) chrome reduces the
/// count; a non-displayed frame (--batch) keeps FRAME_LINES == FRAME_TOTAL_LINES,
/// matching the batch geometry the oracle pins (frame-total-lines == frame-height).
pub(crate) fn frame_realized_lines(frame: &crate::window::Frame) -> i64 {
    let total = frame.lines() as i64;
    let top_margin = if frame.displays_chrome {
        frame.frame_top_margin()
    } else {
        0
    };
    (total - top_margin).max(1)
}

pub(crate) fn frame_non_text_total_width_pixels_in_state(
    frames: &FrameManager,
    fid: FrameId,
) -> u32 {
    frames
        .get(fid)
        .map(frame_non_text_total_width_pixels)
        .unwrap_or(0)
}

/// [`Frame::non_text_width`](crate::window::Frame::non_text_width).
fn frame_non_text_total_width_pixels(frame: &crate::window::Frame) -> u32 {
    frame.non_text_width()
}

/// [`Frame::non_text_height`](crate::window::Frame::non_text_height).
pub(crate) fn frame_non_text_total_height_pixels(frame: &crate::window::Frame) -> u32 {
    frame.non_text_height()
}

/// Chrome added above a requested text height when building the host window.
///
/// Menu-bar pixels are this frame's own `menu_bar_height` (a character row).
/// Neomacs does not measure a GTK menu bar. `include_tool_bar` is false only
/// for an explicit text size whose toolkit tool bar is not allocated yet, so
/// the request matches `FRAME_TOOLBAR_HEIGHT` == 0 in `xg_frame_set_char_size`
/// (gtkutil.c:1181-1182).
pub(crate) fn host_outer_non_text_height_pixels(
    frame: &crate::window::Frame,
    include_tool_bar: bool,
) -> u32 {
    // `frame_non_text_total_height_pixels` already uses the reserved height.
    // A caller that includes the bar still adds the stored height when the
    // reserve is 0 (the first allocation grow, and a creation window that
    // passes `include_tool_bar` while the enum is still unallocated). Subtract
    // only a reserve that is actually in the total, so a withheld bar cannot
    // underflow.
    let reserved = frame.reserved_tool_bar_height();
    let mut height = frame_non_text_total_height_pixels(frame);
    if include_tool_bar {
        height = height.saturating_add(frame.tool_bar_height.saturating_sub(reserved));
    } else {
        height = height.saturating_sub(reserved);
    }
    height
}

pub(crate) fn note_explicit_tool_bar_omission(
    frame: &mut crate::window::Frame,
    include_tool_bar: bool,
) {
    #[cfg(target_os = "linux")]
    if !include_tool_bar
        && matches!(
            frame.toolkit_tool_bar,
            crate::window::ToolkitToolBar::Unallocated { .. }
        )
    {
        frame.toolkit_tool_bar = crate::window::ToolkitToolBar::Unallocated {
            explicit_size_omitted: true,
        };
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (frame, include_tool_bar);
    }
}

pub(crate) fn frame_text_width_pixels_in_state(frames: &FrameManager, fid: FrameId) -> u32 {
    frames.get(fid).map(frame_text_width_pixels).unwrap_or(0)
}

/// GNU `FRAME_TEXT_WIDTH`: the frame's current text width.
pub(crate) fn frame_text_width_pixels(frame: &crate::window::Frame) -> u32 {
    frame.pixel_to_text_width(frame.width).max(1)
}

/// GNU `FRAME_TEXT_HEIGHT`: the frame's current text height.
pub(crate) fn frame_text_height_pixels(frame: &crate::window::Frame) -> u32 {
    frame.pixel_to_text_height(frame.height).max(1)
}

/// The text size of FRAME once the host has answered its explicit resize
/// request still in flight, or its current text size when none is.
///
/// GNU reads `FRAME_TEXT_WIDTH` and `FRAME_TEXT_HEIGHT` for an implied resize
/// that keeps the text size (frame.c `adjust_frame_size` with -1 sizes). On a
/// visible frame those already hold the last `set-frame-size`, because
/// `xg_frame_set_char_size` waited for its ConfigureNotify (gtkutil.c:1262-1275).
/// Neomacs sends that request without waiting and keeps the old pixels until
/// the host reports, so the request's own target is the size GNU would read.
/// INCLUDE_TOOL_BAR is the tool-bar inclusion the request was sized with.
#[cfg(target_os = "linux")]
pub(crate) fn frame_text_pixels_after_sent_resize(
    frame: &crate::window::Frame,
    include_tool_bar: bool,
) -> (u32, u32) {
    match frame.active_pending_gui_resize() {
        Some(crate::window::PendingGuiResize {
            delivery: crate::window::GuiResizeDelivery::Sent { width, height, .. },
            ..
        }) => (
            frame.pixel_to_text_width(width).max(1),
            height
                .saturating_sub(host_outer_non_text_height_pixels(frame, include_tool_bar))
                .max(1),
        ),
        Some(crate::window::PendingGuiResize {
            delivery: crate::window::GuiResizeDelivery::Queued,
            ..
        })
        | None => (
            frame_text_width_pixels(frame),
            frame_text_height_pixels(frame),
        ),
    }
}

pub(crate) fn parse_frame_size_param(value: Value) -> Option<FrameSizeParam> {
    if let Some(n) = value.as_int().filter(|n| *n >= 0) {
        return Some(FrameSizeParam::Cells(n));
    }
    if value.is_cons()
        && value
            .cons_car()
            .as_bare_symbol_name()
            .is_some_and(|name| name == "text-pixels")
    {
        return value
            .cons_cdr()
            .as_int()
            .filter(|n| *n >= 0 && *n <= i64::from(u32::MAX))
            .map(|n| FrameSizeParam::TextPixels(n as u32));
    }
    None
}

pub(crate) fn frame_size_param_to_cells(param: FrameSizeParam, item_size: f32) -> i64 {
    match param {
        FrameSizeParam::Cells(n) => n,
        FrameSizeParam::TextPixels(px) => {
            ((px as f32) / item_size.max(1.0)).floor().max(1.0) as i64
        }
    }
}

pub(crate) fn frame_size_param_to_pixels(param: FrameSizeParam, item_size: f32) -> u32 {
    match param {
        FrameSizeParam::Cells(n) => {
            let unit = item_size.max(1.0).round() as i64;
            n.saturating_mul(unit).max(1).min(u32::MAX as i64) as u32
        }
        FrameSizeParam::TextPixels(px) => px.max(1),
    }
}

pub(crate) fn frame_total_lines(frame: &crate::window::Frame) -> i64 {
    frame
        .fixed_parameter(crate::window::FrameQueryParam::TotalLines)
        .and_then(|v| v.as_int())
        .or_else(|| {
            frame
                .fixed_parameter(crate::window::FrameQueryParam::Height)
                .and_then(|v| v.as_int())
        })
        .unwrap_or(frame.lines() as i64)
}

fn clamp_frame_dimension(value: i64, minimum: i64) -> i64 {
    value.max(minimum).min(u32::MAX as i64)
}

pub(crate) fn set_frame_text_size(frame: &mut crate::window::Frame, cols: i64, text_lines: i64) {
    let is_child_frame = frame.parent_frame.as_frame_id().is_some();
    let min_cols = if is_child_frame { 1 } else { MIN_FRAME_COLS };
    let min_text_lines = if is_child_frame {
        1
    } else {
        MIN_FRAME_TEXT_LINES
    };
    let cols = clamp_frame_dimension(cols, min_cols);
    let text_lines = clamp_frame_dimension(text_lines, min_text_lines);
    let minibuffer_lines = i64::from(frame.minibuffer_leaf.is_some());
    let total_lines = text_lines
        .saturating_add(minibuffer_lines)
        .min(u32::MAX as i64);

    frame.set_parameter(Value::symbol("width"), Value::fixnum(cols));
    frame.set_parameter(Value::symbol("height"), Value::fixnum(total_lines));
    frame.set_parameter(
        Value::symbol(FRAME_TEXT_LINES_PARAM),
        Value::fixnum(text_lines),
    );
    if frame.parent_frame.as_frame_id().is_some() {
        let char_width = frame.char_width.max(1.0).round() as u32;
        let char_height = frame.char_height.max(1.0).round() as u32;
        frame.width = (cols as u32).saturating_mul(char_width).max(1);
        frame.height = (total_lines as u32).saturating_mul(char_height).max(1);
        frame.sync_window_area_bounds();
    }
}

fn live_gui_resize_pixels_from_logical_size(
    frames: &FrameManager,
    fid: FrameId,
    desired_cols: i64,
    desired_text_lines: i64,
) -> Result<(u32, u32), Flow> {
    let frame = frames
        .get(fid)
        .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
    let char_width = frame.char_width.max(1.0).round();
    let char_height = frame.char_height.max(1.0).round();
    // GNU set-frame-size/height pass the requested TEXT size to
    // adjust_frame_size (frame.c:4563-4587,4621-4640). The host-request
    // boundary adds frame chrome and borders once; these are not allocation
    // rows from which a menu, toolbar, or tab band should be subtracted.
    let text_height_px = ((desired_text_lines.max(1) as f32) * char_height)
        .round()
        .max(1.0) as u32;
    let text_width_px = ((desired_cols.max(1) as f32) * char_width).round().max(1.0) as u32;
    Ok((text_width_px, text_height_px))
}

/// Where a native GUI frame resize goes (S3b.1 class 2b). Main (or any owner
/// holding the display host) resizes directly. A Green worker in a hosted
/// session defers the request: the resize functions run under a split borrow
/// of the frame model, where the owner cannot park, so the request is sent
/// over the host-service hop after the borrow ends
/// ([`with_frame_resize_host`]). An unhosted owner has no native window.
/// Where a frame resize goes, and the resize grid its WM hints use
/// (`frame-resize-pixelwise`, read once where the evaluator is).
pub(crate) struct FrameResizeHost<'a> {
    route: FrameResizeRoute<'a>,
    grid: crate::window::ResizeGrid,
}

/// The display host a resize reaches: directly, deferred until a worker's
/// frame borrow ends, or none.
pub(crate) enum FrameResizeRoute<'a> {
    Direct(&'a mut (dyn neovm_eval::emacs_core::eval::DisplayHost + 'static)),
    Deferred(&'a mut Vec<DeferredGuiResize>),
    Absent,
}

/// A worker's resize request held until the frame borrow ends, with the
/// pending-resize entry to restore if the host refuses it.
pub(crate) struct DeferredGuiResize {
    request: neovm_eval::emacs_core::eval::GuiFrameHostRequest,
    rollback_pending: Option<Option<crate::window::PendingGuiResize>>,
}

impl<'a> FrameResizeHost<'a> {
    pub(crate) fn new(route: FrameResizeRoute<'a>, grid: crate::window::ResizeGrid) -> Self {
        Self { route, grid }
    }

    /// No host: the model resizes alone.
    pub(crate) fn absent(grid: crate::window::ResizeGrid) -> Self {
        Self::new(FrameResizeRoute::Absent, grid)
    }

    /// The display host as it is: direct or absent, never deferred (frame
    /// creation keeps its own split borrow; worker creation is class 3).
    pub(crate) fn from_display_host(
        display_host: Option<&'a mut (dyn neovm_eval::emacs_core::eval::DisplayHost + 'static)>,
        grid: crate::window::ResizeGrid,
    ) -> Self {
        let route = match display_host {
            Some(host) => FrameResizeRoute::Direct(host),
            None => FrameResizeRoute::Absent,
        };
        Self::new(route, grid)
    }

    /// The grid this resize's WM hints use.
    pub(crate) fn grid(&self) -> crate::window::ResizeGrid {
        self.grid
    }

    pub(crate) fn is_present(&self) -> bool {
        !matches!(self.route, FrameResizeRoute::Absent)
    }

    /// Resize directly, or defer the request. ROLLBACK_PENDING is the
    /// frame's previous pending resize, restored if a deferred request is
    /// refused (a direct caller restores it itself on `Err`).
    pub(crate) fn resize(
        &mut self,
        request: neovm_eval::emacs_core::eval::GuiFrameHostRequest,
        rollback_pending: Option<Option<crate::window::PendingGuiResize>>,
    ) -> Result<(), String> {
        match &mut self.route {
            FrameResizeRoute::Direct(host) => host.resize_gui_frame(request),
            FrameResizeRoute::Deferred(deferred) => {
                deferred.push(DeferredGuiResize {
                    request,
                    rollback_pending,
                });
                Ok(())
            }
            FrameResizeRoute::Absent => Ok(()),
        }
    }
}

/// Run F over the frame model with the resize host this owner has, then send
/// any resize a routed worker deferred. A refused deferred resize restores
/// the frame's previous pending resize and signals `(error MESSAGE)`, as the
/// direct body does.
pub(crate) fn with_frame_resize_host<R>(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    f: impl FnOnce(&mut FrameManager, &BufferManager, &mut FrameResizeHost<'_>) -> Result<R, Flow>,
) -> Result<R, Flow> {
    let routed = eval.host_route_tier().is_routed();
    let grid = eval.resize_grid();
    let mut deferred = Vec::new();
    let value = eval.with_local_display_host_opt(|eval, display_host| {
        let (frames, buffers) = eval.frame_manager_and_buffer_view_mut();
        let route = match display_host {
            Some(host) => FrameResizeRoute::Direct(host),
            None if routed => FrameResizeRoute::Deferred(&mut deferred),
            None => FrameResizeRoute::Absent,
        };
        let mut host = FrameResizeHost::new(route, grid);
        f(frames, &buffers, &mut host)
    })?;
    send_deferred_gui_resizes(eval, deferred)?;
    Ok(value)
}

/// Send a worker's deferred resize requests over the frame hop, restoring a
/// frame's previous pending resize if the host refuses its request.
fn send_deferred_gui_resizes(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    deferred: Vec<DeferredGuiResize>,
) -> Result<(), Flow> {
    for DeferredGuiResize {
        request,
        rollback_pending,
    } in deferred
    {
        let fid = request.frame_id;
        if let Err(flow) = eval.frame_host(
            neovm_eval::emacs_core::eval::frame_host::resize_request(request),
        ) {
            if let Some(previous) = rollback_pending
                && let Some(frame) = eval.frame_manager_mut().get_mut(fid)
            {
                frame.pending_gui_resize = previous;
            }
            return Err(flow);
        }
    }
    Ok(())
}

pub(crate) fn resize_live_gui_frame(
    frames: &mut FrameManager,
    buffers: &BufferManager,
    host: &mut FrameResizeHost<'_>,
    fid: FrameId,
    text_width_px: u32,
    text_height_px: u32,
    pretend: bool,
    include_tool_bar: bool,
) -> Result<(), Flow> {
    let (total_width_px, total_height_px, title, cols, text_lines) = {
        let frame = frames
            .get(fid)
            .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
        let char_width = frame.char_width.max(1.0).round();
        let char_height = frame.char_height.max(1.0).round();
        let cols = ((text_width_px as f32) / char_width).floor().max(1.0) as i64;
        let text_lines = ((text_height_px as f32) / char_height).floor().max(1.0) as i64;
        let non_text_width = frame_non_text_total_width_pixels_in_state(frames, fid);
        let non_text_height = host_outer_non_text_height_pixels(frame, include_tool_bar);
        let title = frame.host_title_lisp_string();
        (
            text_width_px.saturating_add(non_text_width).max(1),
            text_height_px.saturating_add(non_text_height).max(1),
            title,
            cols,
            text_lines,
        )
    };

    {
        let frame = frames
            .get_mut(fid)
            .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
        note_explicit_tool_bar_omission(frame, include_tool_bar);
        frame.clear_pending_gui_resize();
        tracing::debug!(
            "resize_live_gui_frame: fid={:?} pretend={} total={}x{} cols={} text_lines={}",
            fid,
            pretend,
            total_width_px,
            total_height_px,
            cols,
            text_lines
        );
        if pretend {
            set_frame_text_size(frame, cols, text_lines);
        } else {
            frame.resize_pixelwise_with_buffer_constraints(
                buffers,
                total_width_px,
                total_height_px,
            );
            // The pixel resize already stored the lines that fit. When the
            // tool bar sits inside the requested text height, those lines are
            // fewer than `text_lines`; keep them.
            if include_tool_bar {
                frame.set_parameter(
                    Value::symbol(FRAME_TEXT_LINES_PARAM),
                    Value::fixnum(text_lines),
                );
            }
        }
    }

    let is_child_frame = frames
        .get(fid)
        .is_some_and(|frame| frame.parent_frame.as_frame_id().is_some());
    if !pretend || is_child_frame {
        adjust_frame_glyph_matrices_in_state(frames, buffers, fid);
    }
    if !pretend && !is_child_frame && host.is_present() {
        let (geometry_hints, visibility, decorated) = frames
            .get(fid)
            .map(|frame| {
                (
                    frame.gui_geometry_hints(host.grid()),
                    frame.visibility,
                    frame
                        .known_parameter(FrameParam::Undecorated)
                        .is_none_or(|value| value.is_nil()),
                )
            })
            .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
        tracing::debug!(
            "resize_live_gui_frame: notifying host fid={:?} size={}x{} title={:?}",
            fid,
            total_width_px,
            total_height_px,
            title
        );
        host.resize(
            neovm_eval::emacs_core::eval::GuiFrameHostRequest {
                resize_request_id: None,
                frame_id: fid,
                width: total_width_px,
                height: total_height_px,
                title,
                geometry_hints,
                visibility,
                decorated,
                fullscreen: None,
                fullscreen_style: neomacs_display_protocol::NsFullscreenStyle::Native,
                // A resize never recreates the native window.
                override_redirect: false,
                background: None,
            },
            None,
        )
        .map_err(|message| signal("error", vec![Value::string(message)]))?;
    }
    if let Some(frame) = frames.get_mut(fid) {
        frame.garbaged = true;
    }

    Ok(())
}

pub(crate) fn request_live_gui_frame_resize(
    frames: &mut FrameManager,
    buffers: &BufferManager,
    host: &mut FrameResizeHost<'_>,
    fid: FrameId,
    text_width_px: u32,
    text_height_px: u32,
    pretend: bool,
    include_tool_bar: bool,
) -> Result<(), Flow> {
    let (total_width_px, total_height_px, title, cols, text_lines) = {
        let frame = frames
            .get(fid)
            .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
        let char_width = frame.char_width.max(1.0).round();
        let char_height = frame.char_height.max(1.0).round();
        let cols = ((text_width_px as f32) / char_width).floor().max(1.0) as i64;
        let text_lines = ((text_height_px as f32) / char_height).floor().max(1.0) as i64;
        let non_text_width = frame_non_text_total_width_pixels_in_state(frames, fid);
        let non_text_height = host_outer_non_text_height_pixels(frame, include_tool_bar);
        let title = frame.host_title_lisp_string();
        (
            text_width_px.saturating_add(non_text_width).max(1),
            text_height_px.saturating_add(non_text_height).max(1),
            title,
            cols,
            text_lines,
        )
    };

    tracing::debug!(
        "request_live_gui_frame_resize: fid={:?} pretend={} total={}x{} cols={} text_lines={} host={}",
        fid,
        pretend,
        total_width_px,
        total_height_px,
        cols,
        text_lines,
        host.is_present()
    );

    if pretend {
        let frame = frames
            .get_mut(fid)
            .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
        note_explicit_tool_bar_omission(frame, include_tool_bar);
        frame.clear_pending_gui_resize();
        set_frame_text_size(frame, cols, text_lines);
        if frame.parent_frame.as_frame_id().is_some() {
            adjust_frame_glyph_matrices_in_state(frames, buffers, fid);
        }
        if let Some(frame) = frames.get_mut(fid) {
            frame.garbaged = true;
        }
        return Ok(());
    }

    if let Some(frame) = frames.get_mut(fid) {
        note_explicit_tool_bar_omission(frame, include_tool_bar);
        frame.clear_pending_gui_resize();
    }

    let is_child_frame = frames
        .get(fid)
        .is_some_and(|frame| frame.parent_frame.as_frame_id().is_some());
    if !is_child_frame && host.is_present() {
        let (geometry_hints, visibility, decorated) = frames
            .get(fid)
            .map(|frame| {
                (
                    frame.gui_geometry_hints(host.grid()),
                    frame.visibility,
                    frame
                        .known_parameter(FrameParam::Undecorated)
                        .is_none_or(|value| value.is_nil()),
                )
            })
            .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
        host.resize(
            neovm_eval::emacs_core::eval::GuiFrameHostRequest {
                resize_request_id: None,
                frame_id: fid,
                width: total_width_px,
                height: total_height_px,
                title,
                geometry_hints,
                visibility,
                decorated,
                fullscreen: None,
                fullscreen_style: neomacs_display_protocol::NsFullscreenStyle::Native,
                // A resize never recreates the native window.
                override_redirect: false,
                background: None,
            },
            None,
        )
        .map_err(|message| signal("error", vec![Value::string(message)]))?;
        if let Some(frame) = frames.get_mut(fid) {
            frame.garbaged = true;
        }
        return Ok(());
    }

    let frame = frames
        .get_mut(fid)
        .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
    frame.resize_pixelwise_with_buffer_constraints(buffers, total_width_px, total_height_px);
    if include_tool_bar {
        frame.set_parameter(
            Value::symbol(FRAME_TEXT_LINES_PARAM),
            Value::fixnum(text_lines),
        );
    }
    frame.garbaged = true;
    adjust_frame_glyph_matrices_in_state(frames, buffers, fid);
    Ok(())
}

// ===========================================================================
// Scroll / frame visibility command shims
// ===========================================================================

fn scroll_up_batch_error() -> Flow {
    signal(LispCondition::EndOfBuffer, vec![])
}

fn scroll_down_batch_error() -> Flow {
    signal(LispCondition::BeginningOfBuffer, vec![])
}

fn scroll_lines_in_state(
    context_lines: i64,
    frames: &mut FrameManager,
    buffers: &mut neovm_edit::buffer::BufferManagerMut<'_>,
    arg: Option<&Value>,
    direction: i64,
) -> i64 {
    if let Some(v) = arg
        && !v.is_nil()
    {
        if neovm_value::value::eq_value(v, &Value::symbol("-")) {
            let wh = window_body_height_impl(frames, buffers, &[])
                .ok()
                .and_then(|v| v.as_fixnum())
                .unwrap_or(24);
            return -((wh - context_lines).max(1) * direction);
        }
        // Explicit line count / raw prefix arg (GNU `scroll_command`,
        // `src/window.c:7011-7015`: `XFIXNUM (Fprefix_numeric_value (n)) * direction`).
        let n = neovm_value::prefix::prefix_numeric_value(v);
        return n.saturating_mul(direction);
    }
    // nil or absent: full window minus context lines.
    let wh = window_body_height_impl(frames, buffers, &[])
        .ok()
        .and_then(|v| v.as_fixnum())
        .unwrap_or(24);
    (wh - context_lines).max(1) * direction
}
/// Whether `buffer_id` triggers GNU `window_scroll`'s `long_lines_truncated`
/// condition (`src/window.c:6157-6176`).
fn whole_scroll_long_lines_truncated(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    buffer_id: BufferId,
) -> bool {
    use neovm_edit::emacs_core::edit_host::EditHost;
    let Some(buffer) = eval.edit.buffers.get(buffer_id) else {
        return false;
    };
    if !buffer.long_line_optimizations_p() {
        return false;
    }
    buffer.truncate_lines_p() || EditHost::long_line_partial_width_truncation(eval, buffer_id)
}

/// GNU `window_scroll_for_long_lines` (`src/window.c:6242-6315`), reached
/// from `window_scroll` when `whole && long_lines_truncated`
/// (`src/window.c:6157-6182`).  Whole-window scrolls only: nil ARG and `-`
/// (`EQ (n, Qminus)`) are whole, a numeric ARG or uninterned `"-"` is not
/// (`src/window.c:7007-7015`).
///
/// The path is deliberately simplified exactly as GNU's: `n` is multiplied by
/// `max (1, ht - next-screen-context-lines)`, motion goes through `vmotion`
/// (`MotionEngine::ComputeMotion`), and scroll-margin /
/// scroll-preserve-screen-position are not honored. `run_scroll_command`
/// switches to the selected window's buffer (`src/window.c:6992-6997`) and
/// binds `fontification-functions` to `nil` (`src/window.c:6178-6179`) before
/// calling this helper so `pos-visible-in-window-p` never runs fontification
/// callbacks.
fn try_scroll_long_lines(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    arg: Option<&Value>,
    direction: i64,
) -> Result<bool, Flow> {
    let minus = arg.is_some_and(|value| neovm_value::value::eq_value(value, &Value::symbol("-")));
    let whole = match arg {
        None => true,
        Some(value) if value.is_nil() => true,
        Some(_) => minus,
    };
    if !whole {
        return Ok(false);
    }
    let frame = ensure_selected_frame_id(eval);
    let Some(wid) = eval
        .frame_manager()
        .get(frame)
        .map(|frame| frame.selected_window)
    else {
        return Ok(false);
    };
    let Some(buffer_id) = eval
        .frame_manager()
        .get(frame)
        .and_then(|frame| frame.find_window(wid))
        .and_then(|window| window.buffer_id())
    else {
        return Ok(false);
    };
    if !whole_scroll_long_lines_truncated(eval, buffer_id) {
        return Ok(false);
    }

    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    let body_height = window_body_height_impl(frames, &mut buffers, &[])
        .ok()
        .and_then(|value| value.as_fixnum())
        .unwrap_or(1)
        .max(1);
    let next_screen_context_lines = eval
        .builtin_var_value_by_name("next-screen-context-lines")
        .and_then(|value| value.as_fixnum())
        .unwrap_or(2)
        .clamp(0, 1_000_000);
    // GNU `window_scroll_for_long_lines`: n *= max (1, ht - nscls).
    let sign = if minus { -direction } else { direction };
    let lines = sign * (body_height - next_screen_context_lines).max(1);

    let (point, point_lisp, begv, zv) = {
        let Some(buffer) = eval.edit.buffers.get(buffer_id) else {
            return Ok(false);
        };
        let accessible = buffer.accessible_emacs_byte_region();
        (
            accessible.clamp(buffer.point_emacs_byte_pos()),
            buffer.point_lisp_char_pos(),
            accessible.start(),
            accessible.end(),
        )
    };
    // GNU `window_scroll_for_long_lines` starts the motion from the WINDOW
    // START when point is fully visible; otherwise it first brings point
    // inside with `vmotion (PT, -(ht/2))` and starts there
    // (src/window.c:6248-6266).  It never starts from point unconditionally.
    let point_visible = super::xdisp::builtin_pos_visible_in_window_p_ctx(
        eval,
        &[
            Value::fixnum(point_lisp.as_i64()),
            Value::make_window(wid.0),
        ],
    )
    .map(|value| value.is_truthy())
    .unwrap_or(false);
    let base = if point_visible {
        eval.frame_manager()
            .get(frame)
            .and_then(|frame| frame.find_window(wid))
            .and_then(|window| window.window_start())
            .and_then(|start| {
                eval.edit
                    .buffers
                    .get(buffer_id)
                    .map(|buffer| buffer.lisp_pos_to_emacs_byte_pos(start))
            })
            .unwrap_or(point)
    } else {
        neovm_edit::emacs_core::indent::vmotion_target(
            eval,
            buffer_id,
            point,
            None,
            -(body_height / 2),
        )?
        .0
    };
    let lose = lines < 0 && base == begv;
    let (start, _moved) =
        neovm_edit::emacs_core::indent::vmotion_target(eval, buffer_id, base, None, lines)?;
    if lose {
        return Err(scroll_down_batch_error());
    }
    if start >= zv {
        return Err(scroll_up_batch_error());
    }
    // GNU points point at ht/2 from the new start, forward for n > 0.
    let center_lines = if lines > 0 {
        body_height / 2
    } else {
        -(body_height / 2)
    };
    let (center, _) =
        neovm_edit::emacs_core::indent::vmotion_target(eval, buffer_id, start, None, center_lines)?;
    let (start_lisp, point_lisp) = {
        let Some(buffer) = eval.edit.buffers.get(buffer_id) else {
            return Ok(false);
        };
        (
            buffer.emacs_byte_pos_to_lisp_char_pos(start),
            buffer.emacs_byte_pos_to_lisp_char_pos(center),
        )
    };
    crate::window::WindowScrollUpdate {
        frame,
        window: wid,
        buffer: buffer_id,
        start: start_lisp,
        point: point_lisp,
        hidden_top_pixels: 0,
    }
    .commit(eval)?;
    Ok(true)
}

/// Mirror GNU `scroll_command` (`src/window.c:6992-7023`) and `window_scroll`
/// (`src/window.c:6153-6199`):
///
/// 1. Unconditionally switch to the selected window's buffer under an
///    `ExcursionScope` when it differs from the current buffer, restoring the
///    caller's buffer and point on normal return or error.
/// 2. Classify `whole` via GNU's `NILP (n) || EQ (n, Qminus)`
///    (`src/window.c:7007-7015`), never by symbol name.
/// 3. When `whole && (fast-but-imprecise-scrolling || long_lines_truncated)`,
///    bind `fontification-functions` to `nil` on `specpdl` and unwind LIFO
///    before leaving the excursion scope (`src/window.c:6178-6179, 6196`).
fn run_scroll_command(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    arg: Option<Value>,
    direction: i64,
) -> EvalResult {
    let whole = arg
        .as_ref()
        .is_none_or(|v| v.is_nil() || neovm_value::value::eq_value(v, &Value::symbol("-")));
    let selected_buffer = {
        let frame = ensure_selected_frame_id(eval);
        let selected_window = eval
            .frame_manager()
            .get(frame)
            .map(|frame| frame.selected_window);
        if let Some(window) = selected_window {
            // GNU window.c:6163, before Lisp-bearing motion queries.
            eval.gnu_mark_window_redisplay(window);
        }
        selected_window.and_then(|wid| {
            eval.frame_manager()
                .get(frame)
                .and_then(|frame| frame.find_window(wid))
                .and_then(|window| window.buffer_id())
        })
    };
    let run_in_window_buffer = |eval: &mut neovm_eval::emacs_core::eval::Context| -> EvalResult {
        let inhibit_fontification = whole
            && selected_buffer.is_some_and(|buffer_id| {
                eval.builtin_var_value_by_name("fast-but-imprecise-scrolling")
                    .is_some_and(|v| v.is_truthy())
                    || whole_scroll_long_lines_truncated(eval, buffer_id)
            });
        let body = |eval: &mut neovm_eval::emacs_core::eval::Context| -> EvalResult {
            if try_scroll_long_lines(eval, arg.as_ref(), direction)? {
                eval.invalidate_redisplay();
                return Ok(Value::NIL);
            }
            if crate::emacs_core::xdisp::motion::paging::try_scroll(eval, arg.clone(), direction)? {
                eval.invalidate_redisplay();
                return Ok(Value::NIL);
            }
            // Mirror GNU `sanitize_next_screen_context_lines` (`src/window.c:6233-6235`):
            // `clip_to_bounds (0, next_screen_context_lines, 1000000)`.
            let context_lines = eval
                .builtin_var_value_by_name("next-screen-context-lines")
                .and_then(|v| v.as_fixnum())
                .unwrap_or(2)
                .clamp(0, 1_000_000);
            let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
            let lines =
                scroll_lines_in_state(context_lines, frames, &mut buffers, arg.as_ref(), direction);
            let result = scroll_by_screen_lines(eval, lines, whole);
            eval.invalidate_redisplay();
            result
        };
        if inhibit_fontification {
            let count = eval.specpdl().len();
            eval.try_specbind_or_unwind_to(
                count,
                neovm_value::intern::WellKnown::FontificationFunctions.id(),
                Value::NIL,
            )?;
            let result = body(eval);
            eval.unbind_to_with_result(count, result)
        } else {
            body(eval)
        }
    };
    if let Some(buffer_id) = selected_buffer
        && eval.edit.buffers.current_buffer_id() != Some(buffer_id)
    {
        let mut excursion = neovm_eval::emacs_core::eval::ExcursionScope::enter(eval);
        if let Err(flow) = excursion.context().set_current_buffer_unrecorded(buffer_id) {
            return excursion.finish(Err(flow));
        }
        let result = run_in_window_buffer(excursion.context());
        excursion.finish(result)
    } else {
        run_in_window_buffer(eval)
    }
}

/// `(scroll-up &optional ARG)` — scroll text upward (forward in buffer).
///
/// Mirror GNU Emacs Fscroll_up (window.c): move point forward by ARG lines
/// (or a windowful if nil).  Signals end-of-buffer if already at end.
#[doc(hidden)]
pub fn builtin_scroll_up(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("scroll-up", &args, 1)?;
    run_scroll_command(eval, args.first().cloned(), 1)
}
/// `(scroll-down &optional ARG)` — scroll text downward (backward in buffer).
///
/// Mirror GNU Emacs Fscroll_down (window.c): move point backward by ARG lines
/// (or a windowful if nil).  Signals beginning-of-buffer if already at start.
#[doc(hidden)]
pub fn builtin_scroll_down(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("scroll-down", &args, 1)?;
    run_scroll_command(eval, args.first().cloned(), -1)
}

/// Point's location relative to the screen-line viewport used by scrolling.
///
/// This is deliberately independent of [`crate::window::WindowEndState`]: a
/// stale window-end record says only that redisplay has not refreshed a cache;
/// it says nothing about whether point is visible from the current start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use]
enum PointViewportLocation {
    Before,
    Visible,
    After,
}

/// The current viewport expressed in buffer positions.
///
/// `exclusive_end` is the first screen-line start below the viewport.  When it
/// reaches `buffer_end`, the end-of-buffer insertion position remains visible.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use]
struct ScreenLineViewport {
    start: EmacsBytePos,
    exclusive_end: EmacsBytePos,
    buffer_end: EmacsBytePos,
}

impl ScreenLineViewport {
    fn locate(self, point: EmacsBytePos) -> PointViewportLocation {
        if point < self.start {
            PointViewportLocation::Before
        } else if point < self.exclusive_end
            || (self.exclusive_end == self.buffer_end && point <= self.buffer_end)
        {
            PointViewportLocation::Visible
        } else {
            PointViewportLocation::After
        }
    }
}

/// Why a scroll operation chose its starting position.
///
/// Keeping the reason in the type makes the GNU-compatible recovery path an
/// explicit consequence of point visibility, rather than a boolean cache
/// heuristic hidden in the caller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use]
enum ScrollOrigin {
    WindowStart(EmacsBytePos),
    RecoveredAroundPoint(EmacsBytePos),
}

impl ScrollOrigin {
    const fn position(self) -> EmacsBytePos {
        match self {
            Self::WindowStart(position) | Self::RecoveredAroundPoint(position) => position,
        }
    }
}

fn screen_line_viewport(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    buffer_id: BufferId,
    window_id: WindowId,
    start: EmacsBytePos,
    body_height: i64,
    buffer_end: EmacsBytePos,
) -> Result<ScreenLineViewport, Flow> {
    let exclusive_end = neovm_edit::emacs_core::indent::screen_line_motion_target(
        eval,
        buffer_id,
        start,
        Some(Value::make_window(window_id.0)),
        body_height,
    )?
    .0;
    Ok(ScreenLineViewport {
        start,
        exclusive_end,
        buffer_end,
    })
}

fn scroll_origin(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    frame_id: FrameId,
    buffer_id: BufferId,
    window_id: WindowId,
    window_start: EmacsBytePos,
    point: EmacsBytePos,
    body_height: i64,
) -> Result<ScrollOrigin, Flow> {
    // GNU window_scroll_line_based / window_scroll_pixel_based gate the
    // recovery on `Fpos_visible_in_window_p (PT, window)` — a DISPLAY-STATE
    // predicate, not a geometric one: a never-displayed window (every
    // --batch window, a fresh split before redisplay) answers nil, so GNU
    // scrolls from `vertical-motion -(ht/2)` around point even when point
    // lies geometrically inside [start, start + height).  Asking our own
    // `pos-visible-in-window-p` keeps the two in lock-step (it answers nil
    // when noninteractive, matrix-exact or geometric from the CURRENT start
    // otherwise — so queued interactive scrolls still stay monotonic).
    let (window_start_lisp, point_lisp) = match eval.edit.buffers.get(buffer_id) {
        Some(buf) => (
            buf.emacs_byte_pos_to_lisp_char_pos(window_start),
            buf.emacs_byte_pos_to_lisp_char_pos(point),
        ),
        None => return Ok(ScrollOrigin::WindowStart(window_start)),
    };
    if !eval.noninteractive()
        && point == window_start
        && body_height > 0
        && eval
            .window_display_snapshot_freshness(frame_id, window_id, buffer_id)
            .is_some_and(|current| {
                eval.frame_manager().get(frame_id).is_some_and(|frame| {
                    matches!(
                        frame.find_window(window_id),
                        Some(Window::Leaf { vscroll, .. }) if *vscroll == 0
                    ) && frame
                        .shared_redisplay_snapshot(window_id)
                        .and_then(|snap| snap.layout_freshness.clone())
                        .is_some_and(|recorded| recorded.same_scroll_content(&current))
                })
            })
    {
        return Ok(ScrollOrigin::WindowStart(window_start));
    }
    if !eval.noninteractive()
        && crate::emacs_core::xdisp::motion::point_visible_in_fresh_or_carried_viewport(
            eval,
            frame_id,
            window_id,
            buffer_id,
            window_start_lisp,
            point_lisp,
            body_height,
        )
    {
        return Ok(ScrollOrigin::WindowStart(window_start));
    }
    let visible = crate::emacs_core::xdisp::builtin_pos_visible_in_window_p_ctx(
        eval,
        &[
            Value::fixnum(point_lisp.as_i64()),
            Value::make_window(window_id.0),
        ],
    )?
    .is_truthy();
    if visible {
        Ok(ScrollOrigin::WindowStart(window_start))
    } else {
        let recovered = neovm_edit::emacs_core::indent::screen_line_motion_target(
            eval,
            buffer_id,
            point,
            Some(Value::make_window(window_id.0)),
            -(body_height / 2),
        )?
        .0;
        Ok(ScrollOrigin::RecoveredAroundPoint(recovered))
    }
}

fn scroll_by_screen_lines(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    lines: i64,
    whole: bool,
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    let _ = ensure_selected_frame_id_in_state(frames, &mut buffers);
    crate::emacs_core::xdisp::motion::paging::commit_scroll_plan(eval, |eval| {
        plan_scroll_by_screen_lines(eval, lines, whole)
    })?;
    Ok(Value::NIL)
}

fn screen_line_motion_with_goal_column(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    buffer_id: BufferId,
    wid: WindowId,
    origin: EmacsBytePos,
    hpos: i64,
    vpos: i64,
) -> Result<EmacsBytePos, neovm_value::error::Flow> {
    Ok(screen_line_motion_with_goal_column_and_viewport(
        eval, buffer_id, wid, origin, hpos, vpos, None, None,
    )?
    .0)
}

fn screen_line_motion_with_goal_column_and_viewport(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    buffer_id: BufferId,
    wid: WindowId,
    origin: EmacsBytePos,
    hpos: i64,
    vpos: i64,
    carry_min_rows: Option<usize>,
    plan_snapshot: Option<&crate::window::WindowDisplaySnapshot>,
) -> Result<(EmacsBytePos, Option<crate::window::WindowDisplaySnapshot>), neovm_value::error::Flow>
{
    let (origin_lisp, accessible_end) = match eval.edit.buffers.get(buffer_id) {
        Some(buf) => {
            let accessible = buf.accessible_emacs_byte_region();
            let clamped = accessible.clamp(origin);
            (
                buf.emacs_byte_pos_to_lisp_char_pos(clamped),
                buf.emacs_byte_pos_to_lisp_char_pos(accessible.end()),
            )
        }
        None => return Ok((origin, None)),
    };
    // GNU `window_scroll_line_based` passes the saved `hpos` as an integer
    // column through `Fvertical_motion` (`src/window.c:6870-6874`), which
    // converts it with `window_column_x` (src/indent.c:2176-2186) exactly as
    // it converts a Lisp COLS argument.
    let column_width = crate::emacs_core::xdisp::motion::frame_column_width(eval, wid);
    let goal_x = column_width.goal_x(hpos as f64).ok_or_else(|| {
        signal(
            LispCondition::ArgsOutOfRange,
            vec![Value::make_window(wid.0), Value::fixnum(hpos)],
        )
    })?;
    let request = neovm_edit::emacs_core::display_metrics::MotionRequest {
        buffer: buffer_id,
        window: Some(wid),
        origin: origin_lisp,
        rows: vpos,
        goal_x: Some(goal_x),
        start_x: None,
        column_width_px: column_width,
    };
    if let Some(snap) = plan_snapshot
        && let Some(motion) =
            crate::emacs_core::xdisp::motion::resolve_on_snapshot(eval, snap, request)
    {
        let target = eval
            .edit
            .buffers
            .get(buffer_id)
            .map(|buf| buf.lisp_pos_to_emacs_byte_pos(motion.target))
            .unwrap_or(origin);
        return Ok((target, None));
    }
    let min_rows = carry_min_rows.and_then(std::num::NonZeroUsize::new);
    if let Some((motion, snapshot)) =
        crate::emacs_core::xdisp::motion::resolve_with_snapshot_min_rows(eval, request, min_rows)?
    {
        let target = eval
            .edit
            .buffers
            .get(buffer_id)
            .map(|buf| buf.lisp_pos_to_emacs_byte_pos(motion.target))
            .unwrap_or(origin);
        let carried = min_rows.and_then(|min| {
            let snap = snapshot?;
            let starts_at_origin =
                snap.rows.first().and_then(|row| row.start_buffer_pos) == Some(origin_lisp);
            let covers_viewport = snap.rows.len() >= min.get()
                || snap.rows.last().and_then(|row| row.end_buffer_pos) == Some(accessible_end);
            (starts_at_origin && covers_viewport).then_some(snap)
        });
        return Ok((target, carried));
    }
    Ok((
        neovm_edit::emacs_core::indent::screen_line_motion_target(
            eval,
            buffer_id,
            origin,
            Some(Value::make_window(wid.0)),
            vpos,
        )?
        .0,
        None,
    ))
}

fn capture_line_based_scroll_goal(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    fid: FrameId,
    wid: WindowId,
    buffer_id: BufferId,
    window_start: EmacsBytePos,
    pt: EmacsBytePos,
    body_height: i64,
    hscroll: i64,
) -> Result<((i64, i64), Option<crate::window::WindowDisplaySnapshot>), neovm_value::error::Flow> {
    let (start_lisp, pt_lisp, at_physical_line_start) = match eval.edit.buffers.get(buffer_id) {
        Some(buf) => {
            let accessible = buf.accessible_emacs_byte_region();
            let start_lisp = buf.emacs_byte_pos_to_lisp_char_pos(window_start);
            let pt_lisp = buf.emacs_byte_pos_to_lisp_char_pos(pt);
            let bolp = pt <= accessible.start() || buf.is_after_newline(pt);
            (start_lisp, pt_lisp, bolp)
        }
        None => return Ok(((0, 0), None)),
    };
    let snapshot_goal = |snapshot: &crate::window::WindowDisplaySnapshot| -> Option<(i64, i64)> {
        if !snapshot.content_kind.has_points() {
            return None;
        }
        let first_row = snapshot
            .rows
            .iter()
            .filter(|r| r.start_buffer_pos.is_some() && r.end_buffer_pos.is_some())
            .min_by_key(|r| r.row)?;
        let stop = snapshot
            .point_for_buffer_pos(pt_lisp)
            .filter(|p| p.role.is_position())?;
        let vpos = (stop.row - first_row.row).max(0);
        // GNU `window_scroll_line_based` (`src/window.c:6823-6828`) uses
        // `compute_motion`, which advances `hpos` past `before-string` overlays
        // (even at BOL) but does NOT include `line-prefix`.
        let has_overlay_string_at_pt = snapshot.iter_row_points(stop.row).any(|p| {
            p.buffer_pos == pt_lisp && p.role == crate::window::DisplayPointRole::OverlayString
        });
        let hpos = if at_physical_line_start && !has_overlay_string_at_pt {
            0
        } else {
            stop.col
                .saturating_sub(snapshot.line_number_cols)
                .max(0)
                .saturating_add(hscroll)
        };
        Some((hpos, vpos))
    };
    if let Some(current) = eval.window_display_snapshot_freshness_at_live_point(fid, wid, buffer_id)
        && let Some(snapshot) =
            eval.fresh_viewport_or_scroll_carried_snapshot_for_motion(fid, wid, buffer_id, &current)
        && let Some(goal) = snapshot_goal(&snapshot)
    {
        return Ok((goal, None));
    }
    if !eval.noninteractive()
        && let Some(count) = std::num::NonZeroUsize::new(body_height.max(1) as usize)
    {
        match eval.query_window_layout_scope(
            fid,
            wid,
            crate::window::WindowLayoutQueryScope::Rows {
                start: start_lisp,
                count,
            },
        )? {
            crate::window::WindowLayoutQueryOutcome::Ready(query) => {
                if let Some(snapshot) = query.into_geometry()
                    && let Some(goal) = snapshot_goal(&snapshot)
                {
                    return Ok((goal, Some(snapshot)));
                }
            }
            crate::window::WindowLayoutQueryOutcome::Failed(_)
            | crate::window::WindowLayoutQueryOutcome::Unavailable
            | crate::window::WindowLayoutQueryOutcome::LayoutBusy => {}
        }
    }
    let result = neovm_edit::emacs_core::indent::compute_motion(
        eval,
        &[
            Value::fixnum(start_lisp.as_i64()),
            Value::cons(Value::fixnum(0), Value::fixnum(0)),
            Value::fixnum(pt_lisp.as_i64()),
            Value::cons(Value::fixnum(0), Value::fixnum(body_height)),
            Value::NIL,
            Value::cons(Value::fixnum(hscroll), Value::fixnum(0)),
            Value::make_window(wid.0),
        ],
    )?;
    let items = neovm_value::value::list_to_vec(&result).unwrap_or_default();
    let hpos = items
        .get(1)
        .copied()
        .and_then(Value::as_fixnum)
        .unwrap_or(0)
        .saturating_add(hscroll);
    let vpos = items
        .get(2)
        .copied()
        .and_then(Value::as_fixnum)
        .unwrap_or(0)
        .max(0);
    Ok(((hpos, vpos), None))
}

fn plan_scroll_by_screen_lines(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    lines: i64,
    whole: bool,
) -> Result<Option<crate::emacs_core::xdisp::motion::paging::ScrollPlan>, neovm_value::error::Flow>
{
    use crate::emacs_core::xdisp::motion::paging::ScrollPlan;
    use crate::emacs_core::xdisp::motion::policy::{PreservePoint, ScrollGoal, ScrollPolicy};

    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    let (fid, wid) = resolve_window_id_in_state(frames, &mut buffers, None)?;
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    let body_height = window_body_height_impl(frames, &mut buffers, &[])
        .ok()
        .and_then(|v| v.as_fixnum())
        .unwrap_or(24)
        .max(1);
    let (buffer_id, window_point, window_start, hscroll) =
        match get_leaf(&eval.frame_manager(), fid, wid)? {
            Window::Leaf {
                buffer_id,
                point,
                window_start,
                hscroll,
                ..
            } => (*buffer_id, *point, *window_start, *hscroll as i64),
            _ => return Ok(None),
        };
    let Some(buf) = eval.edit.buffers.get(buffer_id) else {
        return Ok(None);
    };
    let accessible = buf.accessible_emacs_byte_region();
    let selected_live_window = eval
        .frame_manager()
        .get(fid)
        .is_some_and(|frame| frame.selected_window == wid);
    let effective_point = if selected_live_window {
        lisp_char_pos_from_one_based_usize(buf.point_char_pos().get().saturating_add(1))
    } else {
        window_point
    };
    let pt = accessible
        .clamp(buf.lisp_pos_to_emacs_byte_pos(effective_point))
        .get();
    let begv = accessible.start().get();
    let zv = accessible.end().get();
    let window_start = accessible.clamp(buf.lisp_pos_to_emacs_byte_pos(window_start));
    let policy = ScrollPolicy::capture(eval);
    let mut plan_snapshot: Option<crate::window::WindowDisplaySnapshot> = None;
    let preserved_goal = if policy.preserve != PreservePoint::KeepVisible {
        let existing = eval.scroll_goal.filter(|goal| {
            policy.continues_scroll
                && goal.frame == fid
                && goal.window == wid
                && goal.buffer == buffer_id
                && goal.y > 0
        });
        let (hpos, vpos) = match existing {
            Some(goal) => (goal.x, goal.y),
            None => {
                let (goal_pos, snap) = capture_line_based_scroll_goal(
                    eval,
                    fid,
                    wid,
                    buffer_id,
                    window_start,
                    EmacsBytePos::new(pt),
                    body_height,
                    hscroll,
                )?;
                plan_snapshot = snap;
                goal_pos
            }
        };
        Some(ScrollGoal {
            frame: fid,
            window: wid,
            buffer: buffer_id,
            x: hpos,
            y: vpos,
        })
    } else {
        None
    };

    let start = if let Some(snap) = plan_snapshot.as_ref()
        && eval
            .frame_manager()
            .get(fid)
            .is_some_and(|frame| frame.shared_redisplay_snapshot(wid).is_some())
        && let Some(buf) = eval.edit.buffers.get(buffer_id)
        && snap
            .point_for_buffer_pos(buf.emacs_byte_pos_to_lisp_char_pos(EmacsBytePos::new(pt)))
            .is_some_and(|p| p.role.is_position())
    {
        window_start.get()
    } else {
        scroll_origin(
            eval,
            fid,
            buffer_id,
            wid,
            window_start,
            EmacsBytePos::new(pt),
            body_height,
        )?
        .position()
        .get()
    };

    let pos;
    let mut backward_snapshot: Option<crate::window::WindowDisplaySnapshot> = None;
    let mut carried_viewport: Option<crate::window::WindowDisplaySnapshot> = None;
    let mut next_point = pt;
    if lines > 0 {
        let forward_from_plan = if let Some(snap) = plan_snapshot.as_ref()
            && start == window_start.get()
        {
            let start_lisp = eval
                .edit
                .buffers
                .get(buffer_id)
                .map(|buf| buf.emacs_byte_pos_to_lisp_char_pos(EmacsBytePos::new(start)));
            start_lisp.and_then(|origin| {
                let motion = crate::emacs_core::xdisp::motion::resolve_on_snapshot(
                    eval,
                    snap,
                    neovm_edit::emacs_core::display_metrics::MotionRequest {
                        buffer: buffer_id,
                        window: Some(wid),
                        origin,
                        rows: lines,
                        goal_x: None,
                        start_x: None,
                        column_width_px: crate::emacs_core::xdisp::motion::frame_column_width(
                            eval, wid,
                        ),
                    },
                )?;
                eval.edit
                    .buffers
                    .get(buffer_id)
                    .map(|buf| buf.lisp_pos_to_emacs_byte_pos(motion.target).get())
            })
        } else {
            None
        };
        pos = match forward_from_plan {
            Some(target) => target,
            None => neovm_edit::emacs_core::indent::screen_line_motion_target(
                eval,
                buffer_id,
                EmacsBytePos::new(start),
                Some(Value::make_window(wid.0)),
                lines,
            )?
            .0
            .get(),
        };
    } else if lines < 0 {
        if start <= begv {
            return Err(scroll_down_batch_error());
        }
        let origin_lisp = eval.edit.buffers.get(buffer_id).map(|buf| {
            let clamped = buf
                .accessible_emacs_byte_region()
                .clamp(EmacsBytePos::new(start));
            buf.emacs_byte_pos_to_lisp_char_pos(clamped)
        });
        let display_resolved = if let Some(origin_lisp) = origin_lisp {
            crate::emacs_core::xdisp::motion::resolve_with_snapshot(
                eval,
                neovm_edit::emacs_core::display_metrics::MotionRequest {
                    buffer: buffer_id,
                    window: Some(wid),
                    origin: origin_lisp,
                    rows: lines,
                    goal_x: None,
                    start_x: None,
                    column_width_px: crate::emacs_core::xdisp::motion::frame_column_width(
                        eval, wid,
                    ),
                },
            )?
        } else {
            None
        };
        if let Some((motion, snap)) = display_resolved {
            backward_snapshot = snap;
            pos = eval
                .edit
                .buffers
                .get(buffer_id)
                .map(|buf| buf.lisp_pos_to_emacs_byte_pos(motion.target).get())
                .unwrap_or(start);
        } else {
            pos = neovm_edit::emacs_core::indent::screen_line_motion_target(
                eval,
                buffer_id,
                EmacsBytePos::new(start),
                Some(Value::make_window(wid.0)),
                lines,
            )?
            .0
            .get();
        }
    } else {
        pos = start;
    }
    // GNU `window_scroll_line_based` (`src/window.c:6862, 6951-6957`):
    // after checking `lose = (n < 0 && start == BEGV)`, any `pos >= ZV`
    // (including `n == 0` in an empty buffer) signals `end-of-buffer`.
    if pos >= zv {
        return Err(scroll_up_batch_error());
    }

    // GNU `window_scroll_line_based` (`src/window.c:6864-6949`):
    let this_scroll_margin = policy.margin_lines(body_height);
    if let Some(goal) = preserved_goal
        && this_scroll_margin == 0
        && (whole || policy.preserve == PreservePoint::Always)
    {
        let carry_min_rows = (lines > 0 && carried_viewport.is_none())
            .then(|| usize::try_from(body_height.max(1)).ok())
            .flatten();
        let (target, carried) = screen_line_motion_with_goal_column_and_viewport(
            eval,
            buffer_id,
            wid,
            EmacsBytePos::new(pos),
            goal.x,
            goal.y,
            carry_min_rows,
            plan_snapshot.as_ref(),
        )?;
        next_point = target.get();
        if carried.is_some() {
            carried_viewport = carried;
        }
    } else if lines > 0 {
        let top_margin = if this_scroll_margin > 0 {
            neovm_edit::emacs_core::indent::screen_line_motion_target(
                eval,
                buffer_id,
                EmacsBytePos::new(pos),
                Some(Value::make_window(wid.0)),
                this_scroll_margin,
            )?
            .0
            .get()
        } else {
            pos
        };
        if top_margin > pt {
            if let Some(goal) = preserved_goal {
                let nlines = goal.y.clamp(
                    this_scroll_margin,
                    (body_height - this_scroll_margin - 1).max(this_scroll_margin),
                );
                let carry_min_rows = carried_viewport
                    .is_none()
                    .then(|| usize::try_from(body_height.max(1)).ok())
                    .flatten();
                let (target, carried) = screen_line_motion_with_goal_column_and_viewport(
                    eval,
                    buffer_id,
                    wid,
                    EmacsBytePos::new(pos),
                    goal.x,
                    nlines,
                    carry_min_rows,
                    plan_snapshot.as_ref(),
                )?;
                next_point = target.get();
                if carried.is_some() {
                    carried_viewport = carried;
                }
            } else {
                next_point = top_margin;
            }
        }
    } else if lines < 0 {
        // GNU window_scroll_line_based: after scrolling backward, a point that
        // fell BELOW the new window (or into the bottom scroll-margin) is pulled
        // up; a point still visible stays put. When the window reaches ZV,
        // `bottom` clamps to ZV so point-max stays visible.
        let visible_height = (body_height - this_scroll_margin).max(1);
        let spliced_viewport = backward_snapshot
            .as_ref()
            .filter(|_| start == window_start.get())
            .and_then(|snap| {
                let buf = eval.edit.buffers.get(buffer_id)?;
                let viewport_start_lisp = buf.emacs_byte_pos_to_lisp_char_pos(window_start);
                let new_start_lisp = buf.emacs_byte_pos_to_lisp_char_pos(EmacsBytePos::new(pos));
                let (end_lisp, last_vis_lisp, carried_snap) =
                    crate::emacs_core::xdisp::motion::resolve_backward_screen_line_viewport_from_snapshot(
                        eval,
                        fid,
                        wid,
                        buffer_id,
                        snap,
                        viewport_start_lisp,
                        new_start_lisp,
                        visible_height,
                        body_height,
                    )?;
                let exclusive_end = buf.lisp_pos_to_emacs_byte_pos(end_lisp);
                let last_visible = last_vis_lisp.map(|p| buf.lisp_pos_to_emacs_byte_pos(p));
                Some((
                    ScreenLineViewport {
                        start: EmacsBytePos::new(pos),
                        exclusive_end,
                        buffer_end: EmacsBytePos::new(zv),
                    },
                    last_visible,
                    carried_snap,
                ))
            });
        let (viewport, cached_last_visible) = match spliced_viewport {
            Some((vp, last_vis, carried_snap)) => {
                carried_viewport = carried_snap;
                (vp, last_vis)
            }
            None => {
                let fallback_resolved = if !eval.noninteractive() {
                    let pos_lisp = eval
                        .edit
                        .buffers
                        .get(buffer_id)
                        .map(|buf| buf.emacs_byte_pos_to_lisp_char_pos(EmacsBytePos::new(pos)));
                    if let Some(pos_lisp) = pos_lisp {
                        crate::emacs_core::xdisp::motion::resolve_with_snapshot(
                            eval,
                            neovm_edit::emacs_core::display_metrics::MotionRequest {
                                buffer: buffer_id,
                                window: Some(wid),
                                origin: pos_lisp,
                                rows: visible_height,
                                goal_x: None,
                                start_x: None,
                                column_width_px:
                                    crate::emacs_core::xdisp::motion::frame_column_width(eval, wid),
                            },
                        )?
                    } else {
                        None
                    }
                } else {
                    None
                };
                if let Some((motion, snap)) = fallback_resolved {
                    let (exclusive_end, last_vis) = match eval.edit.buffers.get(buffer_id) {
                        Some(buf) => {
                            let end = buf.lisp_pos_to_emacs_byte_pos(motion.target);
                            let last_vis = snap.as_ref().and_then(|s| {
                                let mut rows: Vec<_> = s
                                    .rows
                                    .iter()
                                    .filter(|r| {
                                        r.start_buffer_pos.is_some() && r.end_buffer_pos.is_some()
                                    })
                                    .collect();
                                rows.sort_by_key(|r| r.row);
                                let vis_idx = usize::try_from(visible_height.max(1))
                                    .ok()?
                                    .saturating_sub(1);
                                rows.get(vis_idx)
                                    .or_else(|| rows.last())
                                    .and_then(|r| r.start_buffer_pos)
                                    .map(|p| buf.lisp_pos_to_emacs_byte_pos(p))
                            });
                            (end, last_vis)
                        }
                        None => (EmacsBytePos::new(zv), None),
                    };
                    if this_scroll_margin == 0 {
                        carried_viewport = snap;
                    }
                    (
                        ScreenLineViewport {
                            start: EmacsBytePos::new(pos),
                            exclusive_end,
                            buffer_end: EmacsBytePos::new(zv),
                        },
                        last_vis,
                    )
                } else {
                    (
                        screen_line_viewport(
                            eval,
                            buffer_id,
                            wid,
                            EmacsBytePos::new(pos),
                            visible_height,
                            EmacsBytePos::new(zv),
                        )?,
                        None,
                    )
                }
            }
        };
        match viewport.locate(EmacsBytePos::new(pt)) {
            PointViewportLocation::After => {
                if let Some(goal) = preserved_goal {
                    let nlines = goal.y.clamp(
                        this_scroll_margin,
                        (body_height - this_scroll_margin - 1).max(this_scroll_margin),
                    );
                    next_point = screen_line_motion_with_goal_column(
                        eval,
                        buffer_id,
                        wid,
                        EmacsBytePos::new(pos),
                        goal.x,
                        nlines,
                    )?
                    .get();
                } else if let Some(last_vis) = cached_last_visible {
                    next_point = last_vis.get();
                } else {
                    next_point = neovm_edit::emacs_core::indent::screen_line_motion_target(
                        eval,
                        buffer_id,
                        viewport.exclusive_end,
                        Some(Value::make_window(wid.0)),
                        -1,
                    )?
                    .0
                    .get();
                }
            }
            PointViewportLocation::Before | PointViewportLocation::Visible => {}
        }
    }

    let Some(buf) = eval.edit.buffers.get(buffer_id) else {
        return Ok(None);
    };
    let start_lisp = buf.emacs_byte_pos_to_lisp_char_pos(EmacsBytePos::new(pos));
    let point_lisp = buf.emacs_byte_pos_to_lisp_char_pos(EmacsBytePos::new(next_point));
    Ok(Some(ScrollPlan::with_goal_and_carried(
        crate::window::WindowScrollUpdate {
            frame: fid,
            window: wid,
            buffer: buffer_id,
            start: start_lisp,
            point: point_lisp,
            hidden_top_pixels: 0,
        },
        preserved_goal,
        carried_viewport,
    )))
}

/// `(recenter &optional ARG REDISPLAY)` — center point in window.
///
/// Mirror GNU Emacs Frecenter (window.c): adjust window-start so that
/// point appears at the center of the window, or at line ARG from the
/// top (or bottom if ARG is negative).
#[doc(hidden)]
pub fn builtin_recenter(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    use crate::emacs_core::xdisp::motion::recenter::{RecenterTarget, resolve};

    expect_max_args("recenter", &args, 2)?;
    let redraw = RecenterRedraw::from_call(eval, &args);
    let Some(RecenterOrigin {
        frame: fid,
        window: wid,
        buffer: buffer_id,
        point: pt,
        placement,
        canonical_rows: target_line,
    }) = recenter_backward_origin(eval, &args)?
    else {
        return Ok(Value::NIL);
    };

    if redraw == RecenterRedraw::FullFrame {
        // GNU redraws before display motion; a callback/error must already
        // observe the frame/window marks (window.c:7265-7272).
        crate::emacs_core::dispnew::pure::publish_gnu_frame_redraw(eval, fid);
    }

    // GNU Frecenter (src/window.c:7293-7296) uses the display-code path only
    // when the buffer's long-line flag is nil; the fallback at :7420-7437 is
    // line-based: center -> ht/2, negative -> += ht, clip to the scroll
    // margins (computed in `recenter_backward_origin`), then vmotion (PT, -iarg).
    // Point itself is not moved.
    if eval
        .edit
        .buffers
        .get(buffer_id)
        .is_some_and(|buffer| buffer.long_line_optimizations_p())
    {
        let (pos, _) = neovm_edit::emacs_core::indent::vmotion_target(
            eval,
            buffer_id,
            pt,
            None,
            -target_line,
        )?;
        {
            let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
            let Some(buf) = buffers.get(buffer_id) else {
                return Ok(Value::NIL);
            };
            let pos_lisp = buf.emacs_byte_pos_to_lisp_char_pos(pos).as_i64();
            if let Some(clamped) =
                clamped_window_position_in_state(frames, &buffers, fid, wid, pos_lisp)
                && let Some(window) = frames
                    .get_mut(fid)
                    .and_then(|frame| frame.find_window_mut(wid))
            {
                crate::window::window_markers::set_window_start_with_marker(
                    &mut buffers,
                    window,
                    clamped,
                );
                window.invalidate_window_end();
                if let Window::Leaf {
                    vscroll,
                    preserve_vscroll_p,
                    ..
                } = window
                {
                    *vscroll = 0;
                    *preserve_vscroll_p = false;
                }
            }
        }
        eval.gnu_mark_window_redisplay(wid);
        match redraw {
            RecenterRedraw::Window => eval.invalidate_redisplay(),
            RecenterRedraw::FullFrame => {}
        }
        return Ok(Value::NIL);
    }

    // Move back `target_line` SCREEN lines, through the same display-motion
    // seam `vertical-motion` and window scrolling use. GNU's positive-ARG
    // branch runs the display iterator for exactly this --  `start_display`,
    // `move_it_by_lines (&it, 0)` onto the head of point's screen line, then
    // `move_it_by_lines (&it, -nlines)` (src/window.c:7395-7407) -- so
    // invisible text, continuation rows and display properties all count the
    // way redisplay counts them. Walking buffer newlines here instead made a
    // hidden line consume one of the ARG lines and left window-start one line
    // short of GNU's.
    let pos = match resolve(eval, fid, wid, buffer_id, placement)? {
        Some(RecenterTarget::Keep) => return Ok(Value::NIL),
        Some(RecenterTarget::Start(position)) => position,
        None => {
            neovm_edit::emacs_core::indent::screen_line_motion_target(
                eval,
                buffer_id,
                pt,
                None,
                -target_line,
            )?
            .0
        }
    };

    {
        let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
        let Some(buf) = buffers.get(buffer_id) else {
            return Ok(Value::NIL);
        };
        let pos_lisp = buf.emacs_byte_pos_to_lisp_char_pos(pos).as_i64();
        if let Some(clamped) =
            clamped_window_position_in_state(frames, &buffers, fid, wid, pos_lisp)
            && let Some(window) = frames
                .get_mut(fid)
                .and_then(|frame| frame.find_window_mut(wid))
        {
            crate::window::window_markers::set_window_start_with_marker(
                &mut buffers,
                window,
                clamped,
            );
            window.invalidate_window_end();
            if let Window::Leaf {
                vscroll,
                preserve_vscroll_p,
                ..
            } = window
            {
                *vscroll = 0;
                *preserve_vscroll_p = false;
            }
        }
    }

    // GNU window.c:7454 marks even a same-start recenter.
    eval.gnu_mark_window_redisplay(wid);
    match redraw {
        RecenterRedraw::Window => eval.invalidate_redisplay(),
        RecenterRedraw::FullFrame => {}
    }
    Ok(Value::NIL)
}

/// Physical redraw selected by GNU `Frecenter`'s ARG/REDISPLAY/policy gate.
///
/// REDISPLAY alone is not enough: GNU redraws only for a nil ARG, an enabled
/// `recenter-redisplay`, and (for the special `tty` policy) a terminal frame.
/// `recenter-top-bottom`'s first `C-l` supplies exactly that combination.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RecenterRedraw {
    Window,
    FullFrame,
}

impl RecenterRedraw {
    fn from_call(eval: &neovm_eval::emacs_core::eval::Context, args: &[Value]) -> Self {
        let symbol_mode = eval.symbol_mode();
        let centers_without_prefix = args.first().is_none_or(|arg| arg.is_nil());
        let redisplay_requested = args.get(1).is_some_and(|value| value.is_truthy());
        if !centers_without_prefix || !redisplay_requested {
            return Self::Window;
        }

        let policy = eval.visible_variable_value_or_nil("recenter-redisplay");
        if policy.is_nil() {
            return Self::Window;
        }
        if policy.as_symbol_name(symbol_mode) == Some("tty")
            && eval
                .frame_manager()
                .selected_frame()
                .is_none_or(|frame| frame.effective_window_system().is_some())
        {
            return Self::Window;
        }
        Self::FullFrame
    }
}

struct RecenterOrigin {
    frame: FrameId,
    window: WindowId,
    buffer: BufferId,
    point: EmacsBytePos,
    placement: crate::emacs_core::xdisp::motion::recenter::RecenterPlacement,
    canonical_rows: i64,
}

/// Resolve the target window, source point and requested placement before
/// redraw. Canonical rows retain the initial-frame/batch fallback geometry.
/// `Ok(None)` means the selected window is not a leaf.
fn recenter_backward_origin(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> Result<Option<RecenterOrigin>, Flow> {
    use crate::emacs_core::xdisp::motion::recenter::RecenterPlacement;
    let placement = RecenterPlacement::from_argument(args.first());

    // Resolve target window, verify it displays `current-buffer`, and read
    // its canonical body height and point before looking up buffer-local
    // `scroll-margin` / `maximum-scroll-margin` (GNU `Frecenter`,
    // src/window.c:7247-7288).
    let (wh, fid, wid, buffer_id, pt) = {
        let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();

        let wh = window_body_height_impl(frames, &mut buffers, &[])
            .ok()
            .and_then(|v| v.as_fixnum())
            .unwrap_or(24)
            .max(1);

        let _ = ensure_selected_frame_id_in_state(frames, &mut buffers);
        let (fid, wid) = resolve_window_id_in_state(frames, &mut buffers, None)?;
        let (buffer_id, window_point) = match get_leaf(frames, fid, wid)? {
            Window::Leaf {
                buffer_id, point, ..
            } => {
                if buffers.current_buffer_id() != Some(*buffer_id) {
                    return Err(eval.signal_c_error(
                        "`recenter'ing a window that does not display current-buffer",
                    ));
                }
                let point = buffers
                    .get(*buffer_id)
                    .map(|buf| {
                        lisp_char_pos_from_one_based_usize(
                            buf.point_char_pos().get().saturating_add(1),
                        )
                    })
                    .unwrap_or(*point);
                (*buffer_id, point)
            }
            _ => return Ok(None),
        };
        let Some(buf) = buffers.get(buffer_id) else {
            return Ok(None);
        };
        let accessible = buf.accessible_emacs_byte_region();
        let pt = accessible.clamp(buf.lisp_pos_to_emacs_byte_pos(window_point));
        (wh, fid, wid, buffer_id, pt)
    };

    // GNU `Frecenter` (src/window.c:7288, 7396, 7431): clip canonical target
    // line to `[this_scroll_margin, ht - this_scroll_margin - 1]` so point
    // does not land inside either scroll margin (or outside the window).
    let margin = crate::window::ScrollMargin::from_lisp_values(
        eval.visible_variable_value_or_nil("scroll-margin")
            .as_fixnum()
            .unwrap_or(0),
        eval.visible_variable_value_or_nil("maximum-scroll-margin")
            .as_float(),
    )
    .lines(wh);
    let target_line = placement
        .canonical_rows(wh)
        .clamp(margin, (wh - margin - 1).max(margin));

    Ok(Some(RecenterOrigin {
        frame: fid,
        window: wid,
        buffer: buffer_id,
        point: pt,
        placement,
        canonical_rows: target_line,
    }))
}

// ===========================================================================
// Frame operations
// ===========================================================================

#[doc(hidden)]
pub fn selected_frame_impl(
    frames: &mut FrameManager,
    buffers: &mut neovm_edit::buffer::BufferManagerMut<'_>,
    args: &[Value],
) -> EvalResult {
    expect_args("selected-frame", args, 0)?;
    let fid = ensure_selected_frame_id_in_state(frames, buffers);
    Ok(Value::make_frame(fid.0))
}

/// The tty child-frame rule (GNU `make_terminal_frame`, `src/frame.c:1490-1556`):
/// nil or `none` uses the root frame's minibuffer window, and a window must be
/// a live minibuffer window under the same root.
fn resolve_child_shared_minibuffer(
    frames: &FrameManager,
    parent_id: FrameId,
    minibuffer_param: Option<Value>,
) -> Result<FrameMinibuffer, Flow> {
    let Some(minibuffer_param) = minibuffer_param else {
        return Ok(FrameMinibuffer::Own);
    };

    if minibuffer_param.is_nil() || matches!(minibuffer_param.as_bare_symbol_name(), Some("none")) {
        return Ok(frames
            .root_frame_id(parent_id)
            .and_then(|root_id| frames.get(root_id))
            .and_then(|root| root.minibuffer_window)
            .map_or(FrameMinibuffer::Own, FrameMinibuffer::Surrogate));
    }
    if matches!(minibuffer_param.as_bare_symbol_name(), Some("only")) {
        return Ok(FrameMinibuffer::Only);
    }

    let Some(raw_window_id) = minibuffer_param.as_window_id() else {
        return Ok(FrameMinibuffer::Own);
    };
    let window_id = WindowId(raw_window_id);
    let valid_minibuffer = frames
        .find_valid_window_frame_id(window_id)
        .and_then(|frame_id| {
            let owner = frames.get(frame_id)?;
            (owner.minibuffer_window == Some(window_id)
                && frames.root_frame_id(frame_id) == frames.root_frame_id(parent_id))
            .then_some(())
        })
        .is_some();
    if valid_minibuffer {
        Ok(FrameMinibuffer::Surrogate(window_id))
    } else {
        Err(signal(
            "error",
            vec![Value::string(
                "The `minibuffer' parameter does not specify a valid minibuffer window",
            )],
        ))
    }
}

/// Whether a new frame may show a hidden current buffer (one whose name
/// starts with a space): GNU's buffer-local `expose-hidden-buffer`
/// (`src/frame.c:7749-7761`), nil by default.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HiddenBufferPolicy {
    /// nil: show another buffer instead.
    Avoid,
    /// Non-nil: show the hidden buffer.
    Expose,
}

impl HiddenBufferPolicy {
    /// The value of `expose-hidden-buffer` GNU's C code sees: the dynamic
    /// binding visible in the current buffer, never a lexical one.
    pub(crate) fn current(eval: &neovm_eval::emacs_core::eval::Context) -> Self {
        let exposed = eval
            .visible_runtime_variable_value_by_id(intern("expose-hidden-buffer"))
            .ok()
            .flatten()
            .is_some_and(|value| value.is_truthy());
        if exposed { Self::Expose } else { Self::Avoid }
    }
}

/// The buffer GNU `make_frame` shows in a new frame's root window
/// (`src/frame.c:1274-1281`): the current buffer, unless it is hidden and
/// the policy avoids hidden buffers, in which case `other_buffer_safely`'s
/// choice.  Every frame-creation path takes this value, so none can show a
/// hidden buffer by accident.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct NewFrameRootBuffer(BufferId);

impl NewFrameRootBuffer {
    pub(crate) fn choose(
        buffers: &mut neovm_edit::buffer::BufferManagerMut<'_>,
        policy: HiddenBufferPolicy,
    ) -> Self {
        let current = buffers
            .current_buffer()
            .map(|buffer| buffer.id())
            .unwrap_or_else(|| buffers.create_buffer("*scratch*"));
        let hidden = neovm_edit::emacs_core::buffer::is_hidden_buffer(buffers, current);
        Self(match (hidden, policy) {
            (true, HiddenBufferPolicy::Avoid) => {
                neovm_edit::emacs_core::buffer::other_candidate_buffer(buffers, &[current])
                    .unwrap_or_else(|| {
                        buffers
                            .find_buffer_by_name("*scratch*")
                            .unwrap_or_else(|| buffers.create_buffer("*scratch*"))
                    })
            }
            (false, _) | (true, HiddenBufferPolicy::Expose) => current,
        })
    }

    pub(crate) const fn id(self) -> BufferId {
        self.0
    }
}

#[cfg(test)]
pub(crate) fn make_frame_plain(
    frames: &mut FrameManager,
    buffers: &mut neovm_edit::buffer::BufferManagerMut<'_>,
    args: &[Value],
) -> EvalResult {
    let root = NewFrameRootBuffer::choose(buffers, HiddenBufferPolicy::Avoid);
    make_frame_plain_on_terminal(frames, buffers, &args, root, 0, 800, 600)
}

pub(crate) fn make_frame_plain_on_terminal(
    frames: &mut FrameManager,
    buffers: &mut neovm_edit::buffer::BufferManagerMut<'_>,
    args: &[Value],
    root: NewFrameRootBuffer,
    terminal_id: u64,
    default_width: u32,
    default_height: u32,
) -> EvalResult {
    expect_max_args("make-frame", args, 1)?;
    let mut width = default_width;
    let mut height = default_height;
    let mut requested_width = None;
    let mut requested_height = None;
    let mut requested_name = None;
    let mut all_params: Vec<(Value, Value)> = Vec::new();
    let mut parent_frame = Value::NIL;
    let mut left = 0_i64;
    let mut top = 0_i64;
    let mut visibility = None;
    let mut minibuffer_param = None;
    let mut undecorated = false;
    let mut no_accept_focus = false;
    let mut no_split = false;

    // Parse optional alist parameters.
    if let Some(params) = args.first()
        && let Some(items) = neovm_value::value::list_to_vec(params)
    {
        for item in &items {
            if item.is_cons() {
                let pair_car = item.cons_car();
                let pair_cdr = item.cons_cdr();
                if let Some(key) = pair_car.as_bare_symbol_id() {
                    if let Some(neomacs_param) =
                        neovm_value::display_vocab::NeomacsFrameParam::from_symbol_id(key)
                    {
                        crate::window::frame_backdrop_blur::validate_neomacs_frame_param(
                            neomacs_param,
                            pair_cdr,
                        )?;
                    }
                    all_params.push((pair_car, pair_cdr));
                    match resolve_sym(key) {
                        "width" => {
                            if let Some(size) = parse_frame_size_param(pair_cdr) {
                                requested_width = Some(size);
                                width = frame_size_param_to_cells(size, 1.0).max(1) as u32;
                            }
                        }
                        "height" => {
                            if let Some(size) = parse_frame_size_param(pair_cdr) {
                                requested_height = Some(size);
                                height = frame_size_param_to_cells(size, 1.0).max(1) as u32;
                            }
                        }
                        "name" => {
                            if let Some(value) = frame_name_parameter_value(&pair_cdr) {
                                requested_name = (!value.is_nil()).then_some(value);
                            }
                        }
                        "parent-frame" => {
                            if pair_cdr
                                .as_frame_id()
                                .map(|id| frames.get(FrameId(id)).is_some())
                                .unwrap_or(false)
                            {
                                parent_frame = pair_cdr;
                            }
                        }
                        "left" => {
                            if let Some(n) = pair_cdr.as_int() {
                                left = n;
                            }
                        }
                        "top" => {
                            if let Some(n) = pair_cdr.as_int() {
                                top = n;
                            }
                        }
                        "visibility" => {
                            visibility = Some(FrameVisibility::from_lisp_value(pair_cdr))
                        }
                        "minibuffer" => minibuffer_param = Some(pair_cdr),
                        "undecorated" => undecorated = pair_cdr.is_truthy(),
                        "no-accept-focus" => no_accept_focus = pair_cdr.is_truthy(),
                        "unsplittable" => no_split = pair_cdr.is_truthy(),
                        _ => {}
                    }
                }
            }
        }
    }

    // GNU `Fmake_terminal_frame` consumes `frame_next_F_name` for every new
    // terminal frame before applying an optional explicit `name` parameter.
    // Keep that presentation sequence independent of FrameId allocation.
    let generated_name = frames.next_generated_tty_frame_name();
    let explicit_name = requested_name.is_some();
    let name = requested_name.unwrap_or(generated_name);

    let parent_id = parent_frame.as_frame_id().map(FrameId);
    if let Some(parent_id) = parent_id {
        let metrics = frames.get(parent_id).map(|parent| {
            (
                parent.terminal_id(),
                parent.char_width.max(1.0),
                parent.char_height.max(1.0),
                parent.font_pixel_size.max(1.0),
            )
        });
        if let Some((terminal_id, char_width, char_height, font_pixel_size)) = metrics {
            if let Some(size) = requested_width {
                width = frame_size_param_to_cells(size, char_width).max(1) as u32;
            }
            if let Some(size) = requested_height {
                height = frame_size_param_to_cells(size, char_height).max(1) as u32;
            }
            width = width.max(1);
            height = height.max(1);
            let child_minibuffer =
                resolve_child_shared_minibuffer(frames, parent_id, minibuffer_param)?;
            // A minibuffer-only child shows the minibuffer in its root window
            // (GNU `make_minibuffer_frame`); any other shows the current
            // buffer.
            let root_buffer = match child_minibuffer {
                FrameMinibuffer::Only => Some(buffers.inactive_minibuffer().buffer()),
                FrameMinibuffer::Own | FrameMinibuffer::Surrogate(_) => Some(root.id()),
            };
            let display = root_buffer
                .and_then(|id| buffers.get(id))
                .map(FreshWindowDisplay::of_buffer)
                .unwrap_or(FreshWindowDisplay::at_buffer_start(
                    root_buffer.unwrap_or(BufferId(0)),
                ));
            let fid =
                frames.create_frame_value_on_terminal(name, terminal_id, width, height, display);
            let z_order = 1 + frames.max_child_z_order(parent_id);
            let frame = frames
                .get_mut(fid)
                .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
            if explicit_name {
                frame.set_name_value(name);
            } else {
                frame.set_generated_name_value(name);
            }
            frame.parent_frame = parent_frame;
            frame.z_order = z_order;
            frame.left_pos = left;
            frame.top_pos = top;
            frame.width = width;
            frame.height = height;
            frame.char_width = char_width;
            frame.char_height = char_height;
            frame.font_pixel_size = font_pixel_size;
            frame.visibility = visibility.unwrap_or(frame.visibility);
            frame.undecorated = undecorated;
            frame.no_accept_focus = no_accept_focus;
            frame.no_split = no_split;
            match child_minibuffer {
                FrameMinibuffer::Surrogate(shared_minibuffer) => {
                    frame.minibuffer_leaf = None;
                    frame.minibuffer_window = Some(shared_minibuffer);
                }
                FrameMinibuffer::Only => {
                    frame.minibuffer_leaf = None;
                    frame.minibuffer_window = Some(frame.root_window().id());
                    frame.no_split = true;
                }
                FrameMinibuffer::Own => {}
            }
            for (key, value) in all_params {
                if let Some(param_key) = FrameParamKey::from_symbol_value(key) {
                    frame.set_parameter_key(param_key, value);
                } else {
                    frame.set_parameter(key, value);
                }
            }
            frame.set_parameter(Value::symbol("width"), Value::fixnum(i64::from(width)));
            frame.set_parameter(Value::symbol("height"), Value::fixnum(i64::from(height)));
            // GNU stores `t', `only' or the window, not the request.
            frame.set_parameter(
                Value::symbol("minibuffer"),
                child_minibuffer.parameter_value(),
            );
            frame.set_known_parameter(FrameParam::ParentFrame, parent_frame);
            frame.set_parameter(Value::symbol("left"), Value::fixnum(left));
            frame.set_parameter(Value::symbol("top"), Value::fixnum(top));
            frame.sync_tab_bar_height_from_parameters();
            frame.sync_menu_bar_height_from_parameters();
            frame.sync_tool_bar_height_from_parameters();
            frame.sync_window_area_bounds();
            crate::window::window_markers::attach_frame_window_position_markers(buffers, frame);
            tracing::debug!(
                "make_frame_plain: created tty child frame {:?} parent={:?} pos={}x{} size={}x{}",
                fid,
                parent_id,
                left,
                top,
                width,
                height
            );
            return Ok(Value::make_frame(fid.0));
        }
    }

    // Use the current buffer (or BufferId(0) as fallback) for the initial window.
    if let Some(size) = requested_width {
        width = frame_size_param_to_cells(size, 1.0).max(1) as u32;
    }
    if let Some(size) = requested_height {
        height = frame_size_param_to_cells(size, 1.0).max(1) as u32;
    }
    let display = buffers
        .get(root.id())
        .map(FreshWindowDisplay::of_buffer)
        .unwrap_or(FreshWindowDisplay::at_buffer_start(root.id()));
    let minibuffer_buffer = buffers.inactive_minibuffer().buffer();
    let minibuffer_display = buffers
        .get(minibuffer_buffer)
        .map(FreshWindowDisplay::of_buffer)
        .unwrap_or(FreshWindowDisplay::at_buffer_start(minibuffer_buffer));
    let fid = frames.create_frame_value_on_terminal(name, terminal_id, width, height, display);
    if let Some(frame) = frames.get_mut(fid) {
        // This constructor is exclusively for termcap frames.  Their geometry
        // is already expressed in character cells, and GNU initializes both
        // `column_width' and `line_height' to one in `make_frame'.  Keeping the
        // invariant here prevents a TTY created by a GUI daemon from inheriting
        // the GUI Frame defaults (8x16) and laying out only a fraction of its
        // actual columns.
        frame.char_width = 1.0;
        frame.char_height = 1.0;
        if let Some(minibuffer) = frame.minibuffer_leaf.as_mut() {
            // GNU `make_frame` (`src/frame.c:1293-1298`): bind the new frame's
            // mini-window to ` *Minibuf-0*` rather than leaving it on the
            // root window's current buffer (which would double-count `buf_id`
            // in `buffer_window_count`).
            minibuffer.show_fresh(minibuffer_display);
            let bounds = *minibuffer.bounds();
            minibuffer.set_bounds(crate::window::Rect::new(
                bounds.x,
                bounds.y,
                bounds.width,
                1.0,
            ));
        }
        if explicit_name {
            frame.set_name_value(name);
        } else {
            frame.set_generated_name_value(name);
        }
        for (key, value) in all_params {
            frame.set_parameter(key, value);
        }
        frame.set_parameter(Value::symbol("width"), Value::fixnum(i64::from(width)));
        frame.set_parameter(Value::symbol("height"), Value::fixnum(i64::from(height)));
        frame.visibility = visibility.unwrap_or(frame.visibility);
        frame.undecorated = undecorated;
        frame.no_accept_focus = no_accept_focus;
        frame.no_split = no_split;
        frame.sync_tab_bar_height_from_parameters();
        frame.sync_menu_bar_height_from_parameters();
        frame.sync_tool_bar_height_from_parameters();
        frame.sync_window_area_bounds();
        crate::window::window_markers::attach_frame_window_position_markers(buffers, frame);
    }
    tracing::debug!(
        "make_frame_plain: created plain frame {:?} size={}x{} name={}",
        fid,
        width,
        height,
        name.as_lisp_string()
            .map(|ls| neovm_value::emacs_char::to_utf8_lossy(ls.as_bytes()))
            .unwrap_or_default()
    );
    Ok(Value::make_frame(fid.0))
}

#[derive(Default)]
struct ParsedGuiFrameParams {
    name: Option<Value>,
    title: Option<Value>,
    width: Option<FrameSizeParam>,
    height: Option<FrameSizeParam>,
    visibility: Option<FrameVisibility>,
    parent_frame: Option<FrameId>,
    left: Option<super::frame::position::FramePositionSpec>,
    top: Option<super::frame::position::FramePositionSpec>,
    fullscreen: Option<FrameFullscreen>,
    minibuffer: Option<Value>,
    internal_border_width: Option<i64>,
    child_frame_border_width: Option<i64>,
    undecorated: bool,
    no_accept_focus: bool,
    unsplittable: bool,
    all: std::collections::HashMap<SymId, Value>,
}

#[derive(Clone, Copy)]
struct GuiFrameMetrics {
    width_px: u32,
    height_px: u32,
    char_width: f32,
    char_height: f32,
    font_pixel_size: f32,
    minibuffer_height: f32,
    device_scale_factor: f64,
}

pub(crate) fn stringish_value(value: &Value) -> Option<Value> {
    match value.kind() {
        ValueKind::String => Some(*value),
        ValueKind::Symbol(id) => Some(Value::string(resolve_sym(id))),
        _ => None,
    }
}

pub(crate) fn frame_name_parameter_value(value: &Value) -> Option<Value> {
    if value.is_nil() {
        Some(Value::NIL)
    } else {
        stringish_value(value)
    }
}

fn parse_gui_frame_params(value: Option<&Value>) -> ParsedGuiFrameParams {
    let mut parsed = ParsedGuiFrameParams::default();
    let Some(value) = value else {
        return parsed;
    };
    let Some(items) = list_to_vec(value) else {
        return parsed;
    };
    for item in items {
        if !item.is_cons() {
            continue;
        };
        let pair_car = item.cons_car();
        let pair_cdr = item.cons_cdr();
        let Some(key) = pair_car.as_bare_symbol_id() else {
            continue;
        };
        // GNU frame arguments use assq: prepending an entry overrides older
        // entries, including an explicit nil. Typed fields follow that order.
        if parsed.all.contains_key(&key) {
            continue;
        }
        parsed.all.insert(key, pair_cdr);
        match resolve_sym(key) {
            "name" => parsed.name = stringish_value(&pair_cdr),
            "title" => parsed.title = stringish_value(&pair_cdr),
            "width" => {
                parsed.width = parse_frame_size_param(pair_cdr).filter(|size| !size.is_zero());
            }
            "height" => {
                parsed.height = parse_frame_size_param(pair_cdr).filter(|size| !size.is_zero());
            }
            "visibility" => parsed.visibility = Some(FrameVisibility::from_lisp_value(pair_cdr)),
            "parent-frame" => {
                if let Some(id) = pair_cdr.as_frame_id() {
                    parsed.parent_frame = Some(FrameId(id));
                }
            }
            "left" => parsed.left = super::frame::position::FramePositionSpec::from_lisp(pair_cdr),
            "top" => parsed.top = super::frame::position::FramePositionSpec::from_lisp(pair_cdr),
            "fullscreen" => parsed.fullscreen = FrameFullscreen::from_symbol_value(&pair_cdr),
            "minibuffer" => parsed.minibuffer = Some(pair_cdr),
            "internal-border-width" => parsed.internal_border_width = pair_cdr.as_int(),
            "child-frame-border-width" => parsed.child_frame_border_width = pair_cdr.as_int(),
            "undecorated" => parsed.undecorated = pair_cdr.is_truthy(),
            "no-accept-focus" => parsed.no_accept_focus = pair_cdr.is_truthy(),
            "unsplittable" => parsed.unsplittable = pair_cdr.is_truthy(),
            _ => {}
        }
    }
    parsed
}

fn parsed_effective_internal_border_width(
    parsed: &ParsedGuiFrameParams,
    is_child_frame: bool,
) -> u32 {
    if is_child_frame && let Some(width) = parsed.child_frame_border_width {
        return width.max(0) as u32;
    }
    parsed
        .internal_border_width
        .map(|width| width.max(0) as u32)
        .unwrap_or(crate::window::GUI_DEFAULT_INTERNAL_BORDER_WIDTH)
}

fn current_gui_frame_metrics_in_state(frames: &FrameManager) -> GuiFrameMetrics {
    if let Some(frame) = frames.selected_frame() {
        // A frame's minibuffer defaults to a single text line (GNU
        // `make-frame` / `Fframe_char_height`); the layout-engine
        // `resize_mini_window` pass grows it on demand for multi-line
        // messages. Falling back to two lines here seeded every GUI frame
        // with a permanently two-line echo area, since grow-only never
        // shrinks an over-allocated mini-window back down.
        let minibuffer_height = frame
            .minibuffer_leaf
            .as_ref()
            .map(|leaf| leaf.bounds().height.max(frame.char_height).max(1.0))
            .unwrap_or_else(|| frame.char_height.max(1.0));
        return GuiFrameMetrics {
            width_px: frame.width.max(1),
            height_px: frame.height.max(minibuffer_height.ceil() as u32 + 1),
            char_width: frame.char_width.max(1.0),
            char_height: frame.char_height.max(1.0),
            font_pixel_size: frame.font_pixel_size.max(1.0),
            minibuffer_height,
            device_scale_factor: frame.device_scale_factor,
        };
    }
    GuiFrameMetrics {
        width_px: 960,
        height_px: 640,
        char_width: 8.0,
        char_height: 16.0,
        font_pixel_size: 16.0,
        minibuffer_height: 32.0,
        device_scale_factor: 1.0,
    }
}

/// `(x-create-frame PARMS)` -> frame.
///
/// GNU Emacs owns `make-frame` in Lisp and delegates the host-window boundary
/// to the C primitive `x-create-frame`.  NeoVM mirrors that split here:
/// this builtin realizes a fresh Lisp frame object and lets the frontend
/// binary decide whether to adopt the existing primary window or create a
/// new top-level OS window for it.
#[doc(hidden)]
pub fn builtin_x_create_frame(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let symbol_mode = eval.symbol_mode();
    expect_args("x-create-frame", args, 1)?;
    let mut parameters = args[0];
    // GNU gui_display_get_arg resolves frame alist, default-frame-alist,
    // then the display resource. Keep explicit nil distinct from absence.
    let explicit = parse_gui_frame_params(Some(&parameters));
    let defaults_value = eval.eval_symbol_by_id(intern("default-frame-alist")).ok();
    let defaults = parse_gui_frame_params(defaults_value.as_ref());
    let display = explicit
        .all
        .get(&intern("display"))
        .or_else(|| defaults.all.get(&intern("display")))
        .copied();
    // The parsed parameters are read after this check, which hops on a
    // worker (S3b.1 hop-roots): root their lists.
    eval.routed_host_hop(
        &[parameters, defaults_value.unwrap_or(Value::NIL)][..],
        |eval| super::display::ensure_daemon_graphical_connection(eval, display),
    )?;
    // GNU xfns.c supplies mode-derived defaults through gui_default_parameter
    // at creation, never through redisplay. Preserve explicit nil/zero and
    // default-frame-alist overrides. Child/minibuffer-only frames have no bars.
    for (parameter, mode) in [
        (FrameParam::MenuBarLines, "menu-bar-mode"),
        (FrameParam::ToolBarLines, "tool-bar-mode"),
    ] {
        let symbol = parameter.symbol();
        let key = symbol
            .as_symbol_id(symbol_mode)
            .expect("known frame parameter symbol");
        if !explicit.all.contains_key(&key) {
            let value = defaults.all.get(&key).copied().unwrap_or_else(|| {
                let enabled = explicit.parent_frame.is_none()
                    && explicit.minibuffer.or(defaults.minibuffer) != Some(Value::symbol("only"))
                    && eval
                        .builtin_var_value(intern(mode))
                        .is_some_and(|value| value.is_truthy());
                Value::fixnum(i64::from(enabled))
            });
            parameters = Value::cons(Value::cons(symbol, value), parameters);
        }
    }
    // GNU reads these through `gui_display_get_arg`, which falls back to
    // `default-frame-alist` (`src/frame.c:6367-6403`); `minibuffer` included
    // (`src/xfns.c:4980-4982`).
    for name in [
        "alpha",
        "alpha-background",
        "fontsize",
        "minibuffer",
        "ns-appearance",
        "ns-transparent-titlebar",
    ] {
        let key = intern(name);
        if !explicit.all.contains_key(&key)
            && let Some(value) = defaults.all.get(&key)
        {
            parameters = Value::cons(Value::cons(Value::symbol(name), *value), parameters);
        }
    }
    let font_key = intern("font");
    if !explicit.all.contains_key(&font_key) {
        let default_font = defaults.all.get(&font_key).copied();
        let font = if let Some(font) = default_font {
            Some(font)
        } else if super::display::DisplayConnection::is_open(eval) {
            // GNU `x_default_font_parameter` reads the `font` resource of the
            // display the frame opens on (`src/xfns.c`); any open connection
            // serves the same resource database here.
            // `parameters` holds freshly consed defaults across this resource
            // query, which hops on a worker (S3b.1 hop-roots).
            let resource = eval.routed_host_hop(&parameters, |eval| {
                super::display::builtin_x_get_resource(
                    eval,
                    &[Value::string("font"), Value::string("Font")],
                )
            })?;
            (!resource.is_nil()).then_some(resource)
        } else {
            None
        };
        if let Some(font) = font {
            parameters = Value::cons(Value::cons(Value::symbol("font"), font), parameters);
        }
    }
    tracing::debug!(
        "builtin_x_create_frame: syncing pending resize events before frame realization"
    );
    // Existing windows can have queued resize events when Lisp requests
    // another frame. Apply them before inheriting geometry. The opening GUI
    // frame obtains its own font and dimensions from the host below.
    eval.sync_pending_resize_events();
    // `parameters` now holds freshly consed defaults: parse and validate alpha ONCE
    // before hopping to the host, and keep `parameters` rooted across all hops.
    let mut parsed = parse_gui_frame_params(Some(&parameters));
    validate_gui_frame_alpha_params(&parsed)?;
    let (left, top) = (parsed.left, parsed.top);
    // GNU resolves the minibuffer before anything else about the new frame
    // exists (`src/xfns.c:4980-4992`); `make-initial-minibuffer-frame' may
    // create a frame of its own here.
    let minibuffer = eval.routed_host_hop(&parameters, |eval| {
        resolve_gui_frame_minibuffer(
            eval,
            parsed.minibuffer,
            display.unwrap_or(Value::NIL),
            WINDOW_SYSTEM_FRAME_TERMINAL_ID,
        )
    })?;
    let parent_id = parsed
        .parent_frame
        .filter(|parent_id| eval.frame_manager().get(*parent_id).is_some());
    // Reopening a daemon GUI from its retained terminal uses native font
    // defaults even after the one-shot primary window was adopted. Compute this
    // ONCE and arbitrate the opening-frame claim atomically on the host so two
    // concurrent creators can never both claim the opening frame.
    let need_defaults_if_not_claimed = parent_id.is_none()
        && eval
            .frame_manager()
            .selected_frame()
            .is_some_and(|frame| frame.effective_window_system().is_none());
    // GNU's `x-no-window-manager`: create the window override-redirect so a
    // window manager (EXWM) never adopts Neomacs's own frames as clients.
    // Resolved before the borrow split because the flag is Lisp state.
    let override_redirect = eval
        .visible_variable_value_or_nil("x-no-window-manager")
        .is_truthy();
    // Captured AFTER `resolve_gui_frame_minibuffer` so a nested
    // `make-initial-minibuffer-frame` callback under the opposite binding
    // cannot clobber the outer frame's `ns-use-native-fullscreen` preference.
    let fullscreen_style = eval.ns_settings().fullscreen_style();
    // faces.el delays applying the font until after x-create-frame. GNU NS
    // first opens its fixed-pitch family at the requested fontsize, so the
    // delayed :font inherits that height (nsfns.m:1323-1336).
    let needs_ns_font = cfg!(target_os = "macos")
        && !parsed.all.contains_key(&font_key)
        && parsed
            .all
            .contains_key(&crate::window::FrameQueryParam::Fontsize.symbol_id());
    let claim = if parent_id.is_none() || needs_ns_font {
        eval.routed_host_hop(&parameters, |eval| {
            eval.prepare_or_claim_initial_gui_frame_where_hosted(
                parent_id.is_none(),
                need_defaults_if_not_claimed || needs_ns_font,
            )
        })?
    } else {
        neovm_eval::emacs_core::eval::OpeningGuiFrameClaim::NotClaimed {
            defaults: None,
            primary_size: None,
        }
    };
    let (opening_claim, initial_defaults, primary_size) = match claim {
        neovm_eval::emacs_core::eval::OpeningGuiFrameClaim::Claimed {
            token,
            defaults,
            primary_size,
        } => (Some(token), defaults, primary_size),
        neovm_eval::emacs_core::eval::OpeningGuiFrameClaim::NotClaimed {
            defaults,
            primary_size,
        } => (None, defaults, primary_size),
    };
    if needs_ns_font && let Some(defaults) = &initial_defaults {
        let family_spec = super::font::font_spec_for_family(&defaults.font.font.resolved.family);
        parsed.all.insert(font_key, family_spec);
        // Keep the synthetic selector rooted alongside the caller's parameters.
        parameters = Value::cons(Value::cons(Value::symbol("font"), family_spec), parameters);
    }
    // Only an opening or daemon frame adopts the host's window geometry.
    let needs_graphical_face_defaults = opening_claim.is_some() || need_defaults_if_not_claimed;
    let initial_defaults = initial_defaults.filter(|_| needs_graphical_face_defaults);
    let primary_size = primary_size.filter(|_| needs_graphical_face_defaults);
    // GNU registers the port's font drivers and applies `font-backend` while
    // it builds the frame, and unwinds the frame when that signals
    // (`src/xfns.c:5070`, `:5130-5150`).  Resolve it before anything is
    // registered; the commit after creation cannot fail.
    let font_backend_plan =
        match creation_display_identity(eval.frame_manager(), parent_id, initial_defaults.as_ref())
        {
            crate::window::FrameDisplayIdentity::Graphical(identity) => {
                super::font::font_driver_port(identity.backend())
            }
            crate::window::FrameDisplayIdentity::None => None,
        }
        .map(|port| {
            let font_backend_key = intern("font-backend");
            let requested = explicit
                .all
                .get(&font_backend_key)
                .or_else(|| defaults.all.get(&font_backend_key))
                .copied()
                .unwrap_or(Value::NIL);
            super::font::FontBackendPlan::prepare(eval, port, requested)
        })
        .transpose();
    let font_backend_plan = match font_backend_plan {
        Ok(plan) => plan,
        Err(flow) => {
            if let Some(token) = opening_claim {
                let _ = eval.release_opening_gui_frame_claim_where_hosted(token);
            }
            return Err(flow);
        }
    };
    let has_explicit_icon_type = Value::symbol("icon-type")
        .as_bare_symbol_id()
        .is_some_and(|key| parsed.all.contains_key(&key));
    let prepared = PreparedGuiFrameCreation {
        minibuffer,
        parameters,
        parsed,
        opening_claim,
        initial_defaults,
        primary_size,
        override_redirect,
        fullscreen_style,
    };
    let result = if eval.host_route_tier().is_routed() {
        x_create_frame_routed(eval, prepared)
    } else {
        let result = eval.with_local_display_host_opt(|eval, display_host| {
            let policy = HiddenBufferPolicy::current(eval);
            let grid = eval.resize_grid();
            let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
            let root = NewFrameRootBuffer::choose(&mut buffers, policy);
            x_create_frame_impl_prepared(
                frames,
                &mut buffers,
                root,
                grid,
                prepared.minibuffer,
                CreationHost::Direct {
                    host: display_host,
                    opening_claim,
                    initial_defaults: prepared.initial_defaults,
                    primary_size: prepared.primary_size,
                },
                prepared.parameters,
                prepared.parsed,
                prepared.override_redirect,
                prepared.fullscreen_style,
            )
        });
        if result.is_err()
            && let Some(token) = opening_claim
        {
            let _ = eval.release_opening_gui_frame_claim_where_hosted(token);
        }
        result
    };
    eval.sync_keyboard_terminal_owner();
    if let Ok(value) = &result
        && let Some(id) = value.as_frame_id()
    {
        let frame_id = FrameId(id);
        register_default_minibuffer_frame(eval, frame_id);
        if needs_ns_font && let Some(frame) = eval.frame_manager_mut().get_mut(frame_id) {
            // A platform default is not a user-specified font parameter.
            super::font::FrameFontOrigin::DefaultFace.record(frame);
        }
        if let Some(plan) = font_backend_plan
            && let Some(frame) = eval.frame_manager_mut().get_mut(frame_id)
        {
            plan.commit(frame);
        }
        if has_explicit_icon_type {
            super::frame::apply_initial_icon_type(eval, frame_id)?;
        }
        if needs_graphical_face_defaults
            && eval.frame_manager().get(frame_id).is_some_and(|frame| {
                frame.parent_frame.is_nil()
                    && frame
                        .frame_font
                        .is_some_and(|font| super::font::is_font_object(&font))
            })
        {
            // GNU init_frame_faces realizes the newly opened GUI font before
            // faces.el recalculates frame-local definitions. Do not inherit
            // the startup terminal's synthetic "default" family/height here.
            // This seeds only the frame-local face: Lisp's subsequent global
            // merge still applies the user's early-init new-frame overrides.
            super::font::seed_live_frame_default_face_from_frame_font(eval, frame_id);
            eval.initialize_display_faces_for_frame(frame_id);
        }
        // GNU init_frame_faces realizes the default face while x-create-frame
        // builds any graphical frame (xfaces.c:6008-6105): an unspecified
        // foreground/background comes from the frame's foreground-color and
        // background-color parameters. Lisp's x-create-frame-with-faces then
        // recalculates frame-local definitions on top.
        if eval
            .frame_manager()
            .get(frame_id)
            .is_some_and(|frame| frame.effective_window_system().is_some())
        {
            super::xfaces::realize_default_lisp_face_for_frame(eval, frame_id);
        }
        // The frame is already live and realized. Like GNU x_set_frame_alpha,
        // which ignores X errors, a host opacity failure must not turn into a
        // signal that hides the new frame from its caller.
        for (what, sync) in [
            (
                "alpha",
                super::frame::sync_gui_frame_alpha(eval, FrameId(id)),
            ),
            (
                "focus redirects",
                super::frame::sync_gui_frame_focus_redirects(eval),
            ),
            (
                "ns chrome",
                super::frame::sync_gui_frame_ns_chrome(eval, FrameId(id)),
            ),
            (
                // GNU `Fx_create_frame` places the new window with
                // `gui_figure_window_size` (`src/frame.c`).
                "position",
                super::frame::move_gui_frame_window(
                    eval,
                    frame_id,
                    left,
                    top,
                    super::frame::position::OmittedAxisPolicy::DefaultZero,
                )
                .map(|()| Value::NIL),
            ),
        ] {
            if let Err(err) = sync {
                tracing::warn!(
                    frame_id = id,
                    ?err,
                    "x-create-frame: failed to sync GUI frame {what}"
                );
            }
        }
        // Raw x-create-frame callers do not run frame-after-make-frame. A
        // visible first frame is already finalized at this boundary, ONLY by
        // the creator that atomically won the host's opening-frame claim.
        if let Some(token) = opening_claim {
            let grid = eval.resize_grid();
            let request = eval.frame_manager().get(frame_id).and_then(|frame| {
                (frame.parent_frame.is_nil() && frame.visibility.is_visible()).then(|| {
                    neovm_eval::emacs_core::eval::GuiFrameHostRequest::for_frame(frame, grid)
                        .with_fullscreen_style(fullscreen_style)
                })
            });
            if let Some(request) = request {
                let frame_value = *value;
                eval.routed_host_hop(&frame_value, |eval| {
                    eval.finish_gui_frame_creation_with_claim_where_hosted(request, Some(token))
                })?;
            }
        }
    }
    result
}

/// Validate `alpha` and `alpha-background` frame parameters before querying
/// host defaults or allocating a frame, matching GNU `x-create-frame` error
/// ordering.
fn validate_gui_frame_alpha_params(parsed: &ParsedGuiFrameParams) -> Result<(), Flow> {
    for (key, value) in &parsed.all {
        match FrameParamKey::from_symbol_id(*key) {
            FrameParamKey::Known(FrameParam::Alpha) => {
                crate::window::frame_alpha::pair(*value)?;
            }
            FrameParamKey::Known(FrameParam::AlphaBackground) => {
                crate::window::frame_alpha::component(*value, 1.0)?;
            }
            _ => {
                if let Some(neomacs_param) =
                    neovm_value::display_vocab::NeomacsFrameParam::from_symbol_id(*key)
                {
                    crate::window::frame_backdrop_blur::validate_neomacs_frame_param(
                        neomacs_param,
                        *value,
                    )?;
                }
            }
        }
    }
    Ok(())
}

/// Pre-parsed parameters and host-arbitrated opening-frame claim carried from
/// `builtin_x_create_frame` into direct or routed frame creation without
/// re-parsing, re-validating, or re-querying the host.
/// The display a new GUI frame lands on: the opening frame's host defaults,
/// else its parent's display, else the selected frame's.
fn creation_display_identity(
    frames: &FrameManager,
    parent_id: Option<FrameId>,
    initial_defaults: Option<&crate::emacs_core::display_host::InitialGuiFrameDefaults>,
) -> crate::window::FrameDisplayIdentity {
    initial_defaults
        .map(|defaults| crate::window::FrameDisplayIdentity::Graphical(defaults.display.clone()))
        .or_else(|| {
            parent_id
                .and_then(|parent_id| frames.get(parent_id))
                .or_else(|| frames.selected_frame())
                .map(|frame| frame.display_identity().clone())
        })
        .unwrap_or_default()
}

struct PreparedGuiFrameCreation {
    minibuffer: FrameMinibuffer,
    parameters: Value,
    parsed: ParsedGuiFrameParams,
    opening_claim: Option<neovm_eval::emacs_core::eval::OpeningGuiFrameToken>,
    initial_defaults: Option<crate::emacs_core::display_host::InitialGuiFrameDefaults>,
    primary_size: Option<neovm_eval::emacs_core::eval::GuiFrameHostSize>,
    override_redirect: bool,
    fullscreen_style: neomacs_display_protocol::NsFullscreenStyle,
}

/// A hosted Green worker's or parallel owner's `x-create-frame` (S3b.3 class
/// 3b). The frame model is World state and built as main builds it; the host
/// opening-frame claim and initial defaults have already been arbitrated once
/// in `builtin_x_create_frame`, any explicit font is resolved over the font
/// hop before the borrow, and native calls are sent after it over the frame
/// hop: size hints, resizes, then realization (carrying the claim token).
fn x_create_frame_routed(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    prepared: PreparedGuiFrameCreation,
) -> EvalResult {
    use neovm_eval::emacs_core::eval::frame_host;
    let PreparedGuiFrameCreation {
        minibuffer,
        parameters,
        parsed,
        opening_claim,
        initial_defaults,
        primary_size,
        override_redirect,
        fullscreen_style,
    } = prepared;
    let explicit_font_value = parsed.all.get(&intern("font")).copied();
    let explicit_font_result = eval.routed_host_hop(&parameters, |eval| {
        let parent_id = parsed
            .parent_frame
            .filter(|parent_id| eval.frame_manager().get(*parent_id).is_some());
        match explicit_font_value {
            Some(font_value) => {
                let retry_pixels =
                    creation_metrics(&eval.frame_manager(), parent_id, initial_defaults.as_ref())
                        .font_pixel_size;
                let query_frame = parent_id
                    .or_else(|| eval.frame_manager().selected_frame().map(|frame| frame.id))
                    .unwrap_or(FrameId(0));
                Ok(Some(super::font::resolve_new_frame_font_where_hosted(
                    eval,
                    query_frame,
                    &font_value,
                    retry_pixels,
                    parsed
                        .all
                        .get(&crate::window::FrameQueryParam::Fontsize.symbol_id())
                        .copied(),
                )?))
            }
            None => Ok(None),
        }
    });
    let explicit_font = match explicit_font_result {
        Ok(font) => font,
        Err(err) => {
            if let Some(token) = opening_claim {
                let _ = eval.release_opening_gui_frame_claim_where_hosted(token);
            }
            return Err(err);
        }
    };
    let answers = RoutedCreationAnswers {
        opening_claim,
        initial_defaults,
        primary_size,
        explicit_font,
    };
    let mut deferred = DeferredCreation::default();
    // The resolved font is installed by the build; root it until then.
    let font_root = answers
        .explicit_font
        .as_ref()
        .map(|resolution| resolution.font_value)
        .unwrap_or(Value::NIL);
    let frame_result = {
        let saved = neovm_eval::emacs_core::eval::save_scratch_gc_roots();
        neovm_eval::emacs_core::eval::push_scratch_gc_root(font_root);
        let policy = HiddenBufferPolicy::current(eval);
        let grid = eval.resize_grid();
        let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
        let root = NewFrameRootBuffer::choose(&mut buffers, policy);
        let frame = x_create_frame_impl_prepared(
            frames,
            &mut buffers,
            root,
            grid,
            minibuffer,
            CreationHost::Routed {
                answers,
                deferred: &mut deferred,
            },
            parameters,
            parsed,
            override_redirect,
            fullscreen_style,
        );
        neovm_eval::emacs_core::eval::restore_scratch_gc_roots(saved);
        frame
    };
    let frame = match frame_result {
        Ok(frame) => frame,
        Err(err) => {
            if let Some(token) = opening_claim {
                let _ = eval.release_opening_gui_frame_claim_where_hosted(token);
            }
            return Err(err);
        }
    };
    let DeferredCreation {
        geometry_hints,
        resizes,
        realize,
    } = deferred;
    let realize_result = eval.routed_host_hop(&frame, |eval| {
        for (fid, hints) in geometry_hints {
            if let Err(flow) = eval.frame_host(frame_host::geometry_hints_request(fid, hints)) {
                // GNU ignores a failed hint update (x_wm_set_size_hint); so does
                // main's direct path.
                if super::font::flow_is_quit(&flow) {
                    return Err(flow);
                }
                tracing::warn!(?flow, "x-create-frame: failed to send size hints");
            }
        }
        send_deferred_gui_resizes(eval, resizes)?;
        if let Some((request, claim)) = realize {
            eval.frame_host(frame_host::realize_request(request, claim))?;
        }
        Ok(())
    });
    if let Err(err) = realize_result {
        if let Some(token) = opening_claim {
            let _ = eval.release_opening_gui_frame_claim_where_hosted(token);
        }
        return Err(err);
    }
    Ok(frame)
}

/// Create and realize a GUI frame using its parent or native host defaults.
/// Direct unit-test entry point; `builtin_x_create_frame` arbitrates the
/// opening-frame claim and parses parameters once before calling
/// `x_create_frame_impl_prepared`.
#[cfg(test)]
pub(crate) fn x_create_frame_impl(
    frames: &mut FrameManager,
    buffers: &mut neovm_edit::buffer::BufferManagerMut<'_>,
    mut display_host: Option<&mut (dyn neovm_eval::emacs_core::eval::DisplayHost + 'static)>,
    args: &[Value],
    override_redirect: bool,
) -> EvalResult {
    expect_args("x-create-frame", &args, 1)?;
    let parameters = args[0];
    let parsed = parse_gui_frame_params(Some(&parameters));
    validate_gui_frame_alpha_params(&parsed)?;
    // Resolved before the opening-frame claim, as in `builtin_x_create_frame`:
    // an error here has no claim to release.
    let minibuffer = frame_minibuffer::resolve_gui_frame_minibuffer_in_state(
        frames,
        parsed.minibuffer,
        WINDOW_SYSTEM_FRAME_TERMINAL_ID,
    )?;
    let parent_id = parsed
        .parent_frame
        .filter(|parent_id| frames.get(*parent_id).is_some());
    let need_defaults_if_not_claimed = parent_id.is_none()
        && frames
            .selected_frame()
            .is_some_and(|frame| frame.effective_window_system().is_none());
    let (opening_claim, initial_defaults, primary_size) = if parent_id.is_none() {
        match display_host
            .as_mut()
            .map(|host| host.prepare_or_claim_initial_gui_frame(true, need_defaults_if_not_claimed))
            .transpose()
            .map_err(|message| signal("error", vec![Value::string(message)]))?
        {
            Some(neovm_eval::emacs_core::eval::OpeningGuiFrameClaim::Claimed {
                token,
                defaults,
                primary_size,
            }) => (Some(token), defaults, primary_size),
            Some(neovm_eval::emacs_core::eval::OpeningGuiFrameClaim::NotClaimed {
                defaults,
                primary_size,
            }) => (None, defaults, primary_size),
            None => (None, None, None),
        }
    } else {
        (None, None, None)
    };
    let root = NewFrameRootBuffer::choose(buffers, HiddenBufferPolicy::Avoid);
    let result = x_create_frame_impl_prepared(
        frames,
        buffers,
        root,
        crate::window::ResizeGrid::Characters,
        minibuffer,
        CreationHost::Direct {
            host: display_host.as_deref_mut(),
            opening_claim,
            initial_defaults,
            primary_size,
        },
        parameters,
        parsed,
        override_redirect,
        neomacs_display_protocol::NsFullscreenStyle::Native,
    );
    if result.is_err()
        && let Some(token) = opening_claim
        && let Some(host) = display_host.as_mut()
    {
        host.release_opening_gui_frame_claim(token);
    }
    result
}

/// Where `x-create-frame`'s host calls go while the frame model is borrowed.
/// A hosted Green worker (S3b.1 class 3b) cannot hop inside the borrow:
/// its queries are answered before it, and its native calls are deferred
/// and sent over the frame hop after it.
pub(crate) enum CreationHost<'a> {
    Direct {
        host: Option<&'a mut (dyn neovm_eval::emacs_core::eval::DisplayHost + 'static)>,
        opening_claim: Option<neovm_eval::emacs_core::eval::OpeningGuiFrameToken>,
        initial_defaults: Option<crate::emacs_core::display_host::InitialGuiFrameDefaults>,
        primary_size: Option<neovm_eval::emacs_core::eval::GuiFrameHostSize>,
    },
    Routed {
        answers: RoutedCreationAnswers,
        deferred: &'a mut DeferredCreation,
    },
}

/// A worker's host answers, asked before the borrow.
pub(crate) struct RoutedCreationAnswers {
    pub(crate) opening_claim: Option<neovm_eval::emacs_core::eval::OpeningGuiFrameToken>,
    pub(crate) initial_defaults: Option<crate::emacs_core::display_host::InitialGuiFrameDefaults>,
    pub(crate) primary_size: Option<neovm_eval::emacs_core::eval::GuiFrameHostSize>,
    /// The explicit `font` parameter, resolved over the font hop.
    pub(crate) explicit_font: Option<super::font::LiveFrameFontResolution>,
}

/// A worker's native calls, sent in this order after the borrow.
#[derive(Default)]
pub(crate) struct DeferredCreation {
    pub(crate) geometry_hints: Vec<(FrameId, crate::window::GuiFrameGeometryHints)>,
    pub(crate) resizes: Vec<DeferredGuiResize>,
    pub(crate) realize: Option<(
        neovm_eval::emacs_core::eval::GuiFrameHostRequest,
        Option<neovm_eval::emacs_core::eval::OpeningGuiFrameToken>,
    )>,
}

impl CreationHost<'_> {
    fn is_present(&self) -> bool {
        match self {
            Self::Direct { host, .. } => host.is_some(),
            Self::Routed { .. } => true,
        }
    }

    fn opening_claim(&self) -> Option<neovm_eval::emacs_core::eval::OpeningGuiFrameToken> {
        match self {
            Self::Direct { opening_claim, .. } => *opening_claim,
            Self::Routed { answers, .. } => answers.opening_claim,
        }
    }

    /// Take the pre-resolved initial graphical defaults obtained atomically
    /// from `prepare_or_claim_initial_gui_frame`.
    fn take_initial_defaults(
        &mut self,
    ) -> Option<crate::emacs_core::display_host::InitialGuiFrameDefaults> {
        match self {
            Self::Direct {
                initial_defaults, ..
            } => initial_defaults.take(),
            Self::Routed { answers, .. } => answers.initial_defaults.take(),
        }
    }

    fn primary_size(&self) -> Option<neovm_eval::emacs_core::eval::GuiFrameHostSize> {
        let size = match self {
            Self::Direct { primary_size, .. } => *primary_size,
            Self::Routed { answers, .. } => answers.primary_size,
        };
        size.filter(|size| size.width > 0 && size.height > 0)
    }

    fn sync_explicit_font(
        &mut self,
        frames: &mut FrameManager,
        fid: FrameId,
        font_value: Value,
        grid: crate::window::ResizeGrid,
    ) {
        match self {
            Self::Direct { host, .. } => super::font::sync_live_frame_font_parameter_in_state(
                frames,
                host.as_deref_mut(),
                fid,
                font_value,
                // Frame creation opens the initial font before Lisp can
                // evaluate a binding here. The startup default only names
                // CDAC fonts; any later `set-frame-font` or face
                // realization captures the live binding.
                &std::sync::Arc::new(Default::default()),
                grid,
            ),
            Self::Routed { answers, deferred } => {
                if let Some(resolution) = answers.explicit_font.as_ref()
                    && let Some(hints) = super::font::install_live_frame_font_in_state(
                        frames,
                        fid,
                        resolution,
                        super::frame::implied_resize::ResizePolicy::PreserveTextGrid,
                        grid,
                    )
                {
                    deferred.geometry_hints.push((fid, hints));
                }
            }
        }
    }

    fn resize_host(&mut self, grid: crate::window::ResizeGrid) -> FrameResizeHost<'_> {
        match self {
            Self::Direct { host, .. } => {
                FrameResizeHost::from_display_host(host.as_deref_mut(), grid)
            }
            Self::Routed { deferred, .. } => {
                FrameResizeHost::new(FrameResizeRoute::Deferred(&mut deferred.resizes), grid)
            }
        }
    }

    fn realize(
        &mut self,
        request: neovm_eval::emacs_core::eval::GuiFrameHostRequest,
    ) -> Result<(), Flow> {
        match self {
            Self::Direct {
                host,
                opening_claim,
                ..
            } => match host.as_mut() {
                Some(host) => host
                    .realize_gui_frame_with_claim(request, *opening_claim)
                    .map_err(|message| signal("error", vec![Value::string(message)])),
                None => Ok(()),
            },
            Self::Routed { answers, deferred } => {
                deferred.realize = Some((request, answers.opening_claim));
                Ok(())
            }
        }
    }
}

/// A new frame's metrics: the host's defaults when it adopts them, else its
/// parent's, else the current GUI frame's. Shared by the creation and by a
/// worker's explicit-font resolution before it (S3b.1 class 3b).
fn creation_metrics(
    frames: &FrameManager,
    parent_id: Option<FrameId>,
    initial_defaults: Option<&crate::emacs_core::display_host::InitialGuiFrameDefaults>,
) -> GuiFrameMetrics {
    initial_defaults
        .map(|defaults| GuiFrameMetrics {
            width_px: defaults.size.width,
            height_px: defaults.size.height,
            char_width: defaults.font.font.char_width(),
            char_height: defaults.font.font.line_height(),
            font_pixel_size: defaults.font.font.font_size_px(),
            minibuffer_height: defaults.font.font.line_height(),
            device_scale_factor: 1.0,
        })
        .or_else(|| {
            parent_id
                .and_then(|parent_id| frames.get(parent_id))
                .map(|parent| GuiFrameMetrics {
                    width_px: parent.width.max(1),
                    height_px: parent.native_height_px().max(1),
                    char_width: parent.char_width.max(1.0),
                    char_height: parent.char_height.max(1.0),
                    font_pixel_size: parent.font_pixel_size.max(1.0),
                    device_scale_factor: parent.device_scale_factor,
                    minibuffer_height: parent
                        .minibuffer_leaf
                        .as_ref()
                        .map(|leaf| leaf.bounds().height.max(parent.char_height).max(1.0))
                        // A frame's minibuffer defaults to one text line (GNU
                        // `make-frame`); see current_gui_frame_metrics_in_state.
                        .unwrap_or_else(|| parent.char_height.max(1.0)),
                })
        })
        .unwrap_or_else(|| current_gui_frame_metrics_in_state(frames))
}

/// How a newly constructed graphical frame converts its requested text size
/// into its final logical window size once its font and chrome are installed
/// (GNU `gui_figure_window_size`, `src/frame.c:6708`).
#[derive(Clone, Copy, Debug)]
enum CreatedFrameSizeMode {
    /// Opening GUI frame adopting initial host defaults before realization.
    Opening {
        old_text_width: u32,
        old_text_height: u32,
        initial_char_width: f32,
        initial_char_height: f32,
    },
    /// Child frame drawn inside its parent's native window.
    Child,
    /// Subsequent top-level `make-frame` window.
    LaterTopLevel,
}

#[allow(clippy::too_many_arguments)]
fn apply_created_frame_text_size(
    frames: &mut FrameManager,
    buffers: &mut neovm_edit::buffer::BufferManagerMut<'_>,
    host: &mut CreationHost<'_>,
    grid: crate::window::ResizeGrid,
    fid: FrameId,
    requested_width: Option<FrameSizeParam>,
    requested_height: Option<FrameSizeParam>,
    mode: CreatedFrameSizeMode,
) -> Result<(), Flow> {
    match mode {
        CreatedFrameSizeMode::Opening {
            old_text_width,
            old_text_height,
            initial_char_width,
            initial_char_height,
        } => {
            let frame = frames.get(fid).expect("new graphical frame exists");
            let width = requested_width.map_or_else(
                || {
                    if frame.char_width != initial_char_width {
                        ((old_text_width as f32 / initial_char_width)
                            .floor()
                            .max(1.0)
                            * frame.char_width)
                            .round() as u32
                    } else {
                        old_text_width
                    }
                },
                |size| frame_size_param_to_pixels(size, frame.char_width),
            );
            let height = requested_height.map_or_else(
                || {
                    if frame.char_height != initial_char_height {
                        ((old_text_height as f32 / initial_char_height)
                            .floor()
                            .max(1.0)
                            * frame.char_height)
                            .round() as u32
                    } else {
                        old_text_height
                    }
                },
                |size| frame_size_param_to_pixels(size, frame.char_height),
            );
            // No native allocation exists yet. Finish logical geometry against
            // the actual opened font, then publish it in the realization request.
            resize_live_gui_frame(
                frames,
                buffers,
                &mut FrameResizeHost::absent(grid),
                fid,
                width,
                height,
                false,
                true,
            )
        }
        CreatedFrameSizeMode::Child => {
            // Resolve text dimensions after installing effective chrome and the
            // child's opened font. An explicit height omits the tool bar because
            // creation-time updates have no items (`gtkutil.c:1680-1681`).
            let frame = frames.get(fid).expect("new child frame exists");
            let width = requested_width.map_or_else(
                || frame_text_width_pixels_in_state(frames, fid),
                |size| frame_size_param_to_pixels(size, frame.char_width),
            );
            let height = requested_height.map_or_else(
                || frame_text_height_pixels(frame),
                |size| frame_size_param_to_pixels(size, frame.char_height),
            );
            let include_tool_bar = requested_height.is_none();
            resize_live_gui_frame(
                frames,
                buffers,
                &mut host.resize_host(grid),
                fid,
                width,
                height,
                false,
                include_tool_bar,
            )
        }
        CreatedFrameSizeMode::LaterTopLevel => {
            if let Some(size) = requested_width {
                // `width` is the text width. Convert it with the font opened on
                // this frame and add the full non-text chrome directly so narrow
                // frames cannot undercount chrome via `frame_text_width_pixels`'s
                // 1-pixel clamp.
                let frame = frames.get_mut(fid).expect("new graphical frame exists");
                let text_width = frame_size_param_to_pixels(size, frame.char_width);
                frame.width = text_width.saturating_add(frame.non_text_width());
                frame.sync_window_area_bounds();
            }
            if requested_height.is_some() {
                // A later top-level `make-frame` with an explicit height. GNU's
                // creation window adds the menu bar and omits the tool bar because
                // creation-time updates have no items (`gtkutil.c:1680-1681`).
                #[cfg(target_os = "linux")]
                {
                    let frame = frames.get_mut(fid).expect("new graphical frame exists");
                    let menu = frame.menu_bar_height;
                    let tool = frame.tool_bar_height;
                    if menu > 0 || tool > 0 {
                        note_explicit_tool_bar_omission(frame, false);
                        frame.height = frame.height.saturating_add(menu);
                        frame.sync_window_area_bounds();
                    }
                }
            }
            Ok(())
        }
    }
}

fn x_create_frame_impl_prepared(
    frames: &mut FrameManager,
    buffers: &mut neovm_edit::buffer::BufferManagerMut<'_>,
    root: NewFrameRootBuffer,
    grid: crate::window::ResizeGrid,
    minibuffer: FrameMinibuffer,
    mut host: CreationHost<'_>,
    parameters: Value,
    parsed: ParsedGuiFrameParams,
    override_redirect: bool,
    fullscreen_style: neomacs_display_protocol::NsFullscreenStyle,
) -> EvalResult {
    tracing::debug!(
        "x_create_frame_impl: display_host_available={} params={:?}",
        host.is_present(),
        parameters
    );
    let explicit_font_value = Value::symbol("font")
        .as_bare_symbol_id()
        .and_then(|font_key| parsed.all.get(&font_key).copied());
    let explicit_font = explicit_font_value.is_some();
    let parent_id = parsed
        .parent_frame
        .filter(|parent_id| frames.get(*parent_id).is_some());
    let opening_frame_adoption = parent_id.is_none() && host.opening_claim().is_some();
    let initial_defaults = host.take_initial_defaults();
    let parent_frame_value = parent_id
        .map(|parent_id| Value::make_frame(parent_id.0))
        .unwrap_or(Value::NIL);
    let inherited_font_state = if explicit_font {
        None
    } else {
        parent_id
            .and_then(|parent_id| frames.get(parent_id))
            .and_then(|parent| {
                let public_font = parent.known_parameter(FrameParam::Font)?;
                let frame_font = parent.frame_font.filter(super::font::is_font_object)?;
                Some((public_font, frame_font))
            })
    };
    let inherited_display_identity =
        creation_display_identity(frames, parent_id, initial_defaults.as_ref());
    let frame_window_system_symbol = match &inherited_display_identity {
        crate::window::FrameDisplayIdentity::Graphical(identity) => {
            crate::emacs_core::display::window_system_symbol_for_backend(identity.backend())
        }
        crate::window::FrameDisplayIdentity::None => {
            crate::emacs_core::display::gui_window_system_symbol()
        }
    };
    let metrics = creation_metrics(frames, parent_id, initial_defaults.as_ref());
    let host_size = initial_defaults
        .as_ref()
        .map(|defaults| defaults.size)
        .or_else(|| host.primary_size());
    let is_child_frame = parent_id.is_some();
    let internal_border_width = parsed_effective_internal_border_width(&parsed, is_child_frame);
    let width_px = parsed
        .width
        .map(|size| {
            frame_size_param_to_pixels(size, metrics.char_width)
                .saturating_add(2 * internal_border_width)
        })
        .unwrap_or_else(|| {
            if is_child_frame {
                metrics.width_px
            } else {
                host_size.map(|size| size.width).unwrap_or(metrics.width_px)
            }
        });
    let text_height_px = parsed.height.map(|size| {
        frame_size_param_to_pixels(size, metrics.char_height)
            .saturating_add(2 * internal_border_width)
    });
    let height_px = text_height_px.unwrap_or_else(|| {
        if is_child_frame {
            metrics.height_px
        } else {
            host_size
                .map(|size| size.height)
                .unwrap_or(metrics.height_px)
        }
    });
    tracing::debug!(
        "x-create-frame: parsed width={:?} height={:?} host_size={:?} metrics={}x{} char={}x{} mini_h={} -> size={}x{}",
        parsed.width,
        parsed.height,
        host_size,
        metrics.width_px,
        metrics.height_px,
        metrics.char_width,
        metrics.char_height,
        metrics.minibuffer_height,
        width_px,
        height_px
    );
    let explicit_title = parsed.title;
    let host_title = explicit_title
        .and_then(|title| title.as_lisp_string().cloned())
        .or_else(|| parsed.name.and_then(|name| name.as_lisp_string().cloned()))
        .unwrap_or_else(|| neovm_value::heap_types::LispString::from_utf8("Neomacs"));
    // GNU `x-create-frame` (xfns.c:5115-5125): a string `name' parameter is
    // explicit; with none, the frame takes the display's id name and stays
    // implicit, so `frame-title-format' may still rename it.
    let explicit_name = parsed.name.is_some_and(|name| !name.is_nil());
    let name = parsed
        .name
        .filter(|name| !name.is_nil())
        .unwrap_or_else(|| Value::heap_string(host_title.clone()));
    let current_buffer_id = buffers
        .current_buffer()
        .map(|buffer| buffer.id())
        .unwrap_or_else(|| buffers.create_buffer("*scratch*"));
    // Resolved by the caller, where `make-initial-minibuffer-frame' can run
    // (GNU `x-create-frame', `src/xfns.c:4980-4992').
    let child_minibuffer = minibuffer;
    let z_order = parent_id.map(|parent_id| 1 + frames.max_child_z_order(parent_id));
    // GNU `make_frame` and `make_minibuffer_frame` both take the pool's
    // ` *Minibuf-0*`, creating it when the pool is empty.
    let minibuffer_buffer_id = buffers.inactive_minibuffer().buffer();
    // GNU `make_minibuffer_frame` shows the minibuffer in the root window;
    // `make_frame` shows the current buffer there and the minibuffer in the
    // mini-window.  Each goes through `set_window_buffer`.
    let root_buffer_id = match child_minibuffer {
        FrameMinibuffer::Only => minibuffer_buffer_id,
        FrameMinibuffer::Own | FrameMinibuffer::Surrogate(_) => root.id(),
    };
    let fresh = |id: BufferId| {
        buffers
            .get(id)
            .map(FreshWindowDisplay::of_buffer)
            .unwrap_or(FreshWindowDisplay::at_buffer_start(id))
    };
    let minibuffer_display = fresh(minibuffer_buffer_id);
    let fid = frames.create_frame_value_on_terminal(
        name,
        WINDOW_SYSTEM_FRAME_TERMINAL_ID,
        width_px,
        height_px,
        fresh(root_buffer_id),
    );
    {
        let frame = frames
            .get_mut(fid)
            .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
        frame.creation_phase = crate::window::FrameCreationPhase::BeforeMakeFrame;
        if explicit_name {
            frame.set_name_value(name);
        } else {
            frame.set_generated_name_value(name);
        }
        if let Some(title) = explicit_title {
            frame.set_title_value(title);
        } else {
            frame.clear_title();
        }
        frame.width = width_px;
        frame.height = height_px;
        frame.visibility = parsed.visibility.unwrap_or(frame.visibility);
        frame.parent_frame = parent_frame_value;
        if let Some(z_order) = z_order {
            frame.z_order = z_order;
        }
        frame.left_pos = 0;
        frame.top_pos = 0;
        frame.undecorated = parsed.undecorated;
        frame.no_accept_focus = parsed.no_accept_focus;
        frame.no_split = parsed.unsplittable;
        frame.char_width = metrics.char_width;
        frame.char_height = metrics.char_height;
        frame.font_pixel_size = metrics.font_pixel_size;
        frame.device_scale_factor = metrics.device_scale_factor;
        frame.set_window_system(Some(Value::symbol(frame_window_system_symbol)));
        frame.set_display_identity(inherited_display_identity);
        // NO `display-type' and NO `background-mode' here either.  GNU's
        // `x-create-frame' (src/xfns.c:4916) does not set them; its Lisp
        // caller `x-create-frame-with-faces' (lisp/faces.el:2242-2243) does,
        // by running `(frame-set-background-mode frame t)' and then
        // `(face-set-after-frame-default frame parameters)' -- the same pair
        // `tty-set-up-initial-frame-faces' runs for a terminal frame.
        // `frame.el's `make-frame' funcalls `frame-creation-function', which
        // reaches that Lisp, so a frame built through Lisp still gets both.
        // DIVERGENCES.md 157.
        frame.install_gnu_gui_default_parameters();
        if let Some(defaults) = &initial_defaults {
            frame.font_ascent = defaults
                .font
                .font
                .metrics
                .ascent
                .clamp(0, defaults.font.font.metrics.height) as f32;
            let mut face = crate::face::Face::new("default");
            face.height = Some(crate::face::FaceHeight::Absolute(
                defaults.font.height_tenths,
            ));
            let opened = super::font::opened_font_from_resolved_match(
                &face,
                &neovm_eval::emacs_core::eval::ResolvedFontMatch {
                    font: defaults.font.font.clone(),
                    glyph_code: None,
                },
            );
            frame.set_known_parameter(
                FrameParam::Font,
                super::font::public_frame_font_parameter_value(opened),
            );
            // `FRAME_FONT`, not `font-parameter`: no user requested a font.
            frame.frame_font = Some(opened);
        }
        if let Some((public_font, frame_font)) = inherited_font_state {
            frame.set_known_parameter(FrameParam::Font, public_font);
            frame.frame_font = Some(frame_font);
        }
        // GNU reports the name its connection was opened under
        // (`src/frame.c:5477`), not the one the caller asked for.
        let connected_display = frame.display_identity().native_display().is_some();
        let display_param_sym = crate::window::FrameQueryParam::Display.symbol_id();
        for (key, value) in parsed.all {
            if connected_display && key == display_param_sym {
                continue;
            }
            frame.set_parameter_key(FrameParamKey::from_symbol_id(key), value);
        }
        frame.set_known_parameter(FrameParam::ParentFrame, parent_frame_value);
        frame.set_parameter(
            Value::symbol("minibuffer"),
            child_minibuffer.parameter_value(),
        );
        frame.set_parameter(Value::symbol("left"), Value::fixnum(frame.left_pos));
        frame.set_parameter(Value::symbol("top"), Value::fixnum(frame.top_pos));
        match child_minibuffer {
            FrameMinibuffer::Surrogate(shared_minibuffer) => {
                frame.minibuffer_leaf = None;
                frame.minibuffer_window = Some(shared_minibuffer);
                frame.set_parameter(
                    Value::symbol("minibuffer"),
                    Value::make_window(shared_minibuffer.0),
                );
            }
            FrameMinibuffer::Only => {
                frame.minibuffer_leaf = None;
                frame.minibuffer_window = Some(frame.root_window().id());
                frame.no_split = true;
            }
            FrameMinibuffer::Own => {}
        }
        if let Some(minibuffer_leaf) = frame.minibuffer_leaf.as_mut() {
            minibuffer_leaf.show_fresh(minibuffer_display);
            minibuffer_leaf.set_bounds(Rect::new(
                0.0,
                0.0,
                width_px as f32,
                metrics.minibuffer_height.min(height_px as f32),
            ));
        }
        // x-create-frame builds a GUI frame that is shown, so its menu/tab/tool
        // bars occupy window rows (GNU realizes FRAME_TOP_MARGIN only on shown
        // frames). Mark it displaying chrome before the area reflow so the bar
        // rows are reserved above the root window.
        frame.displays_chrome = true;
        frame.sync_tab_bar_height_from_parameters();
        frame.sync_menu_bar_height_from_parameters();
        frame.sync_tool_bar_height_from_parameters();
        frame.sync_window_area_bounds();
        crate::window::window_markers::attach_frame_window_position_markers(buffers, frame);
    }
    let initial_text_size = initial_defaults.as_ref().map(|_| {
        let frame = frames.get(fid).expect("new graphical frame exists");
        (
            frame_text_width_pixels_in_state(frames, fid),
            frame_text_height_pixels(frame),
        )
    });
    if let Some(font_value) = explicit_font_value {
        host.sync_explicit_font(frames, fid, font_value, grid);
        if let Some(frame) = frames.get_mut(fid) {
            // `x_default_font_parameter` sets the `font` it found in PARMS
            // through `gui_default_parameter`, a user parameter.
            super::font::FrameFontOrigin::FrameParameter(font_value).record(frame);
            frame.sync_window_area_bounds();
        }
    }
    let size_mode = if let Some((old_text_width, old_text_height)) = initial_text_size {
        CreatedFrameSizeMode::Opening {
            old_text_width,
            old_text_height,
            initial_char_width: metrics.char_width,
            initial_char_height: metrics.char_height,
        }
    } else if is_child_frame {
        CreatedFrameSizeMode::Child
    } else {
        CreatedFrameSizeMode::LaterTopLevel
    };
    apply_created_frame_text_size(
        frames,
        buffers,
        &mut host,
        grid,
        fid,
        parsed.width,
        parsed.height,
        size_mode,
    )?;
    // Identity, opened default font, chrome and owned mini geometry are final.
    adjust_frame_glyph_matrices_in_state(frames, buffers, fid);
    super::frame::position::apply_frame_position(frames, fid, parsed.left, parsed.top);
    if !is_child_frame && host.is_present() {
        let (width, height, geometry_hints, visibility, decorated, background) = frames
            .get(fid)
            .map(|frame| {
                (
                    frame.width,
                    frame.height,
                    frame.gui_geometry_hints(grid),
                    frame.visibility,
                    frame
                        .known_parameter(FrameParam::Undecorated)
                        .is_none_or(|value| value.is_nil()),
                    neovm_eval::emacs_core::eval::InitialFrameBackground::from_frame(frame),
                )
            })
            .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
        host.realize(neovm_eval::emacs_core::eval::GuiFrameHostRequest {
            resize_request_id: None,
            frame_id: fid,
            width,
            height,
            title: host_title,
            geometry_hints,
            visibility,
            decorated,
            fullscreen: parsed.fullscreen,
            fullscreen_style,
            override_redirect,
            background,
        })?;
    }
    if is_child_frame {
        tracing::info!(
            frame_id = fid.0,
            parent_frame_id = parent_id.map(|parent| parent.0).unwrap_or(0),
            visible = frames
                .get(fid)
                .is_some_and(|frame| frame.visibility.is_visible()),
            width_px,
            height_px,
            left = frames.get(fid).map(|frame| frame.left_pos),
            top = frames.get(fid).map(|frame| frame.top_pos),
            "child_frame_lifecycle: core_created"
        );
    }
    if !is_child_frame && opening_frame_adoption {
        frames.select_frame(fid);
        if let Some(selected_wid) = frames.get(fid).map(|frame| frame.selected_window) {
            let _ = frames.note_window_selected(selected_wid);
        }
        buffers.adopt_current_buffer(current_buffer_id);
    }
    Ok(Value::make_frame(fid.0))
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DeleteFrameMode {
    Public { force_non_nil: bool },
    Noelisp,
}

impl DeleteFrameMode {
    fn runs_hooks_immediately(self) -> bool {
        matches!(self, Self::Public { .. })
    }

    fn force_non_nil(self) -> bool {
        match self {
            Self::Public { force_non_nil } => force_non_nil,
            Self::Noelisp => true,
        }
    }

    fn bypasses_only_frame_check(self) -> bool {
        matches!(self, Self::Noelisp)
    }

    fn allows_terminal_cascade(self) -> bool {
        matches!(self, Self::Public { .. })
    }

    fn surrogate_minibuffer_policy(self) -> SurrogateMinibufferPolicy {
        match self {
            Self::Public { .. } => SurrogateMinibufferPolicy::Refuse,
            Self::Noelisp => SurrogateMinibufferPolicy::DeleteDependentsFirst,
        }
    }
}

/// GNU other_frames distinguishes deleting a frame from merely hiding it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OtherFramePurpose {
    MakeInvisible,
    Delete { force_non_nil: bool },
}

pub(crate) fn other_frames_in_state(
    eval: &neovm_eval::emacs_core::eval::Context,
    target: crate::window::FrameId,
    purpose: OtherFramePurpose,
) -> bool {
    let target_is_terminal = eval
        .frame_manager()
        .get(target)
        .is_some_and(|frame| frame.effective_window_system().is_none());
    eval.frame_manager()
        .frame_list()
        .into_iter()
        .filter(|frame_id| *frame_id != target)
        .filter(|frame_id| eval.frame_manager().frame_parent_id(*frame_id).is_none())
        .any(|frame_id| {
            eval.frame_manager().get(frame_id).is_some_and(|frame| {
                frame.visibility.is_visible_or_iconified()
                    || match purpose {
                        OtherFramePurpose::MakeInvisible => false,
                        OtherFramePurpose::Delete { force_non_nil } => {
                            // GNU frame.c:other_frames permits retiring the
                            // startup terminal for an invisible GUI frame.
                            force_non_nil
                                || (target_is_terminal && frame.effective_window_system().is_some())
                        }
                    }
            })
        })
}

fn direct_child_frame_ids(
    eval: &neovm_eval::emacs_core::eval::Context,
    parent_id: crate::window::FrameId,
) -> Vec<FrameId> {
    eval.frame_manager()
        .frame_list()
        .into_iter()
        .filter(|frame_id| eval.frame_manager().frame_parent_id(*frame_id) == Some(parent_id))
        .collect()
}

/// What `delete-frame` does with the frames that use the deleted frame's
/// minibuffer window (GNU `delete_frame`, `src/frame.c:2683-2699`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SurrogateMinibufferPolicy {
    /// Any FORCE but `noelisp`: signal "Attempt to delete a surrogate
    /// minibuffer frame", even for FORCE `t`.
    Refuse,
    /// `noelisp` (`delete-terminal`, a lost display connection): delete the
    /// dependent frames first.
    DeleteDependentsFirst,
}

/// The child frame that owned a deleted frame's minibuffer window and was
/// unparented instead of deleted.  Only the unparent step makes one, and
/// [`MinibufferChildFrame::settle`] consumes it after the deletion
/// (`src/frame.c:3108-3144`).
#[must_use = "the unparented minibuffer child must be settled after the deletion"]
struct MinibufferChildFrame(FrameId);

/// Release a deleted frame's native window. GNU `delete_frame` runs no QUIT
/// in its native release (frame.c `delete_frame_hook`), and these requests
/// defer cancellation (`FrameHostRequest::defers_cancellation`): a quit or
/// `thread-signal` that reaches a worker's hop never suppresses them; each
/// runs exactly once and the quit/signal is delivered afterward.
fn release_native_frame(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    request: neovm_eval::emacs_core::eval::frame_host::FrameHostRequest,
) -> Result<(), Flow> {
    debug_assert!(request.defers_cancellation());
    eval.frame_host(request).map(|_| ())
}

/// Give the keyboard to the frame that `delete-frame` selects.
///
/// GNU `delete_frame` (`src/frame.c:2811-2822`) does this before it closes the
/// window, and only on macOS. If the key window closes first, AppKit chooses
/// another window, brings it to the front and focuses it.
fn make_replacement_frame_key(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    replacement: crate::window::FrameId,
) -> Result<(), Flow> {
    use neovm_eval::emacs_core::eval::frame_host::{
        FrameFocusActivation, FrameFocusTarget, FrameHostRequest,
    };
    let symbol_mode = eval.symbol_mode();
    let is_cocoa = eval
        .frame_manager()
        .get(replacement)
        .is_some_and(|frame| super::frame::frame_is_cocoa(frame, symbol_mode));
    if !is_cocoa {
        return Ok(());
    }
    let root = eval
        .frame_manager()
        .root_frame_id(replacement)
        .unwrap_or(replacement);
    let target = if root == replacement {
        FrameFocusTarget::TopLevel { frame: root.0 }
    } else {
        FrameFocusTarget::Child {
            root_frame: root.0,
            child_frame: replacement.0,
        }
    };
    release_native_frame(
        eval,
        FrameHostRequest::Focus {
            target,
            activation: FrameFocusActivation::KeyWindowOnly,
        },
    )
}

pub(crate) fn delete_frame_owned(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    fid: crate::window::FrameId,
    mode: DeleteFrameMode,
) -> EvalResult {
    if eval.frame_manager().get(fid).is_none() {
        return Ok(Value::NIL);
    }
    let force_non_nil = mode.force_non_nil();
    if !mode.bypasses_only_frame_check()
        && !other_frames_in_state(eval, fid, OtherFramePurpose::Delete { force_non_nil })
    {
        return Err(signal(
            "error",
            vec![Value::string(if force_non_nil {
                "Attempt to delete the only frame"
            } else {
                "Attempt to delete the sole visible or iconified frame"
            })],
        ));
    }
    if !force_non_nil
        && eval.daemon().is_some()
        && eval
            .frame_manager()
            .get(fid)
            .is_some_and(|frame| frame.initial)
    {
        return Err(signal(
            "error",
            vec![Value::string("Attempt to delete daemon's initial frame")],
        ));
    }
    // GNU `src/frame.c:2633-2644`: a tty frame may not take with it a
    // minibuffer window that a frame outside its own subtree uses.
    if matches!(
        mode,
        DeleteFrameMode::Public {
            force_non_nil: false
        }
    ) && eval
        .frame_manager()
        .get(fid)
        .is_some_and(|frame| frame.effective_window_system().is_none())
        && eval.frame_manager().subtree_strands_a_minibuffer(fid)
    {
        return Err(signal(
            "error",
            vec![Value::string("Cannot delete surrogate minibuffer frame")],
        ));
    }
    // Softly delete the child frames (`src/frame.c:2646-2672`).  A child
    // that owns this frame's minibuffer window is unparented instead, so
    // deleting it cannot trip the surrogate check below; it is dealt with
    // after this frame is gone.
    let mut minibuffer_child = None;
    for child_id in direct_child_frame_ids(eval, fid) {
        if eval.frame_manager().get(child_id).is_none() {
            continue;
        }
        match eval.frame_manager().child_frame_disposal(fid, child_id) {
            crate::window::ChildFrameDisposal::Unparent => {
                super::frame::builtin_modify_frame_parameters(
                    eval,
                    &[
                        Value::make_frame(child_id.0),
                        Value::list(vec![Value::cons(Value::symbol("parent-frame"), Value::NIL)]),
                    ],
                )?;
                minibuffer_child = Some(MinibufferChildFrame(child_id));
            }
            crate::window::ChildFrameDisposal::Delete => {
                let child_mode = if mode == DeleteFrameMode::Noelisp {
                    DeleteFrameMode::Noelisp
                } else {
                    DeleteFrameMode::Public {
                        force_non_nil: false,
                    }
                };
                let _ = delete_frame_owned(eval, child_id, child_mode)?;
            }
        }
    }
    if eval.frame_manager().get(fid).is_none() {
        return Ok(Value::NIL);
    }
    // Is this frame the surrogate minibuffer frame of any other frame
    // (`src/frame.c:2683-2699`)?
    for dependent in eval.frame_manager().minibuffer_dependents(fid) {
        match mode.surrogate_minibuffer_policy() {
            SurrogateMinibufferPolicy::Refuse => {
                return Err(signal(
                    "error",
                    vec![Value::string(
                        "Attempt to delete a surrogate minibuffer frame",
                    )],
                ));
            }
            SurrogateMinibufferPolicy::DeleteDependentsFirst => {
                if eval.frame_manager().get(dependent).is_some() {
                    let _ = delete_frame_owned(eval, dependent, DeleteFrameMode::Noelisp)?;
                }
            }
        }
    }
    if eval.frame_manager().get(fid).is_none() {
        return Ok(Value::NIL);
    }
    let terminal_id = eval
        .frame_manager()
        .get(fid)
        .map(|frame| frame.terminal_id())
        .unwrap_or(crate::emacs_core::terminal::pure::TERMINAL_ID);
    let was_gui_child_frame = eval.frame_manager().get(fid).is_some_and(|frame| {
        frame.effective_window_system().is_some() && frame.parent_frame.as_frame_id().is_some()
    });
    let was_top_level_gui_frame = eval.frame_manager().get(fid).is_some_and(|frame| {
        frame.effective_window_system().is_some() && frame.parent_frame.as_frame_id().is_none()
    });
    let frame_value = Value::make_frame(fid.0);
    if mode.runs_hooks_immediately() {
        let delete_hook = neovm_eval::emacs_core::hook_runtime::hook_symbol_by_name(
            eval,
            "delete-frame-functions",
        );
        let _ = neovm_eval::emacs_core::hook_runtime::safe_run_named_hook(
            eval,
            delete_hook,
            &[frame_value],
        )?;
    } else {
        eval.queue_pending_safe_hook("delete-frame-functions", &[frame_value]);
    }
    if eval.frame_manager().get(fid).is_none() {
        return Ok(Value::NIL);
    }
    let selected_frame_before_delete = eval.frame_manager().selected_frame().map(|frame| frame.id);
    let mut replacement_to_key: Option<FrameId> = None;
    if selected_frame_before_delete == Some(fid) {
        let selection_policy = if eval
            .special_variable_value_by_id(intern("delete-frame-choose-selected"))
            == Some(Value::symbol("mru"))
        {
            FrameDeletionSelectionPolicy::MostRecentlyUsed
        } else {
            FrameDeletionSelectionPolicy::FrameListOrder
        };
        if let Some(replacement) = eval
            .frame_manager()
            .replacement_frame_for_deletion(fid, selection_policy)
        {
            if let Some(new_window) = eval
                .frame_manager()
                .get(replacement)
                .map(|frame| frame.selected_window)
            {
                let old_window = eval
                    .frame_manager()
                    .selected_frame()
                    .map(|frame| frame.selected_window);
                eval.gnu_mark_selection(old_window, new_window, true);
            }
            // GNU `Fselect_window` stores the outgoing window's point first.
            let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
            remember_selected_window_point_in_state(frames, &mut buffers, fid);
            if !frames.select_frame(replacement) {
                return Err(signal(
                    "error",
                    vec![Value::string("Cannot select replacement frame")],
                ));
            }
            if let Some(selected_wid) = eval
                .frame_manager()
                .get(replacement)
                .map(|frame| frame.selected_window)
            {
                let _ = eval.frame_manager_mut().note_window_selected(selected_wid);
            }
            select_selected_window_buffer(eval, replacement);
            replacement_to_key = Some(replacement);
        }
    }
    // Once the frame is deleted the AppKit side may never report a discard
    // for its menu items, so the dispatch table displayed for it goes here.
    eval.drop_native_menu_bar_displayed_dispatch_for_frame(fid);
    // FRAME_VALUE is used by the hooks after these hops, and once the
    // frame is deleted nothing else may hold it: the frame-handle registry
    // is weak (S3b.1 hop-roots).
    eval.routed_host_hop(&frame_value, |eval| {
        if let Some(replacement) = replacement_to_key {
            make_replacement_frame_key(eval, replacement)?;
        }
        // A focus-redirect sync defers quit as the releases below do.
        super::frame::sync_gui_frame_focus_redirects(eval)?;
        // GNU `delete_frame` (src/frame.c:2892): `delete_all_child_windows`.
        let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
        if let Some(root) = frames.get(fid).map(|frame| frame.tree().root_id()) {
            unshow::unshow_subtree_buffers(frames, &mut buffers, fid, root, None);
        }
        match super::frame::delete_frame_capturing_geometry(frames, fid) {
            FrameDeletion::NotFound => {
                return Err(signal("error", vec![Value::string("Cannot delete frame")]));
            }
            FrameDeletion::Deleted {
                selected: SelectedFrameAfterDeletion::Unchanged,
            } => {}
            FrameDeletion::Deleted {
                selected: SelectedFrameAfterDeletion::Replaced(replacement),
            } => {
                select_selected_window_buffer(eval, replacement);
            }
            FrameDeletion::Deleted {
                selected: SelectedFrameAfterDeletion::Cleared,
            } => {}
        }
        // GNU `delete_frame` (src/frame.c:3020-3033): a keyboard left with
        // no frame gives up the input lock.
        if !eval.frame_manager().frame_list().into_iter().any(|frame| {
            eval.frame_manager()
                .get(frame)
                .is_some_and(|frame| frame.terminal_id() == terminal_id)
        }) {
            eval.not_single_kboard_state(eval.terminal_kboard(terminal_id));
        }
        // The frame has left the model: hand its default-minibuffer role over
        // now, before the native releases below can fail.
        hand_over_default_minibuffer_frame(eval, fid, terminal_id);
        // The native window goes where the display host is: main directly, a
        // hosted Green worker over the frame hop (S3b.1 class 3a); without a
        // host there is no native window to release.
        {
            use neovm_eval::emacs_core::eval::frame_host::FrameHostRequest;
            release_native_frame(eval, FrameHostRequest::RetireAlpha { frame: fid.0 })?;
            if was_gui_child_frame {
                tracing::info!(
                    frame_id = fid.0,
                    "child_frame_lifecycle: core_delete_notify_remove"
                );
                release_native_frame(eval, FrameHostRequest::RemoveChild { frame: fid.0 })?;
            } else if was_top_level_gui_frame {
                eval.remove_native_tool_bar_frame(fid.0);
                release_native_frame(eval, FrameHostRequest::Destroy { frame: fid.0 })?;
            }
        }
        Ok(())
    })?;
    let terminal_is_empty = eval
        .frame_manager()
        .frame_list()
        .into_iter()
        .all(|frame_id| {
            eval.frame_manager()
                .get(frame_id)
                .is_none_or(|frame| frame.terminal_id() != terminal_id)
        });
    // The host owns its graphical connection independently of any frame.
    // GNU toolkit backends likewise retain an empty display connection.
    use crate::emacs_core::terminal::pure::TerminalOutputMethod;
    let frame_owns_terminal =
        match crate::emacs_core::terminal::pure::live_terminal_output_method_for_id(terminal_id) {
            Some(TerminalOutputMethod::WindowSystem) => false,
            Some(TerminalOutputMethod::Initial | TerminalOutputMethod::Termcap) | None => true,
        };
    if mode.allows_terminal_cascade()
        && frame_owns_terminal
        && terminal_is_empty
        && !eval.frame_manager().frame_list().is_empty()
        && let Some(terminal) =
            crate::emacs_core::terminal::pure::terminal_handle_value_for_id(terminal_id)
    {
        let _ = crate::emacs_core::terminal::pure::delete_terminal_owned(
            eval,
            crate::emacs_core::terminal::pure::terminal_handle_id(&terminal)
                .expect("live terminal handle id"),
            crate::emacs_core::terminal::pure::DeleteTerminalMode::Public {
                force_non_nil: true,
            },
        )?;
    }
    eval.sync_keyboard_terminal_owner();
    // GNU frame.c:3096 raises update_mode_lines ALL after deleting a
    // non-tooltip frame and before the after-deletion hooks. Neo's window
    // frame manager does not represent tooltip pseudo-frames.
    eval.gnu_mark_mode_lines_all();
    eval.request_global_mode_line_update();
    if mode.runs_hooks_immediately() {
        let after_delete_hook = neovm_eval::emacs_core::hook_runtime::hook_symbol_by_name(
            eval,
            "after-delete-frame-functions",
        );
        let _ = neovm_eval::emacs_core::hook_runtime::safe_run_named_hook(
            eval,
            after_delete_hook,
            &[frame_value],
        )?;
    } else {
        eval.queue_pending_safe_hook("after-delete-frame-functions", &[frame_value]);
    }
    if let Some(child) = minibuffer_child {
        child.settle(eval, mode)?;
    }
    Ok(Value::NIL)
}

impl MinibufferChildFrame {
    /// GNU `src/frame.c:3108-3144`: if another frame still uses this child's
    /// minibuffer it stays and is made visible; otherwise it is deleted too,
    /// when that leaves a frame to show.
    fn settle(
        self,
        eval: &mut neovm_eval::emacs_core::eval::Context,
        mode: DeleteFrameMode,
    ) -> Result<(), Flow> {
        let Self(child) = self;
        let Some(root) = eval
            .frame_manager()
            .get(child)
            .map(|frame| frame.root_window().id())
        else {
            return Ok(());
        };
        let still_serves = eval.frame_manager().frame_list().into_iter().any(|other| {
            other != child
                && eval
                    .frame_manager()
                    .get(other)
                    .is_some_and(|frame| frame.minibuffer_window == Some(root))
        });
        if still_serves {
            let shown = eval
                .frame_manager()
                .get(child)
                .is_some_and(|frame| frame.visibility.is_visible_or_iconified());
            if !shown {
                super::frame::builtin_make_frame_visible(eval, &[Value::make_frame(child.0)])?;
            }
            return Ok(());
        }
        if mode.bypasses_only_frame_check()
            || other_frames_in_state(
                eval,
                child,
                OtherFramePurpose::Delete {
                    force_non_nil: mode.force_non_nil(),
                },
            )
        {
            let _ = delete_frame_owned(eval, child, DeleteFrameMode::Noelisp)?;
        }
        Ok(())
    }
}

#[doc(hidden)]
pub fn builtin_window_bottom_divider_width(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("window-bottom-divider-width", &args, 1)?;
    let (fid, wid) = resolve_window_id_with_pred(eval, args.first(), WindowDomain::Live)?;
    let frame = eval
        .frame_manager()
        .get(fid)
        .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
    let width = if window_is_bottommost(frame, wid) {
        0
    } else {
        frame.effective_divider_width(FrameDivider::Bottom)
    };
    Ok(Value::fixnum(width))
}

#[doc(hidden)]
pub fn builtin_window_right_divider_width(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("window-right-divider-width", &args, 1)?;
    let (fid, wid) = resolve_window_id_with_pred(eval, args.first(), WindowDomain::Live)?;
    let frame = eval
        .frame_manager()
        .get(fid)
        .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
    let width = if window_is_rightmost(frame, wid) {
        0
    } else {
        frame.effective_divider_width(FrameDivider::Right)
    };
    Ok(Value::fixnum(width))
}

// `frame-initial-p` lives in `emacs_core::terminal::pure`, where GNU keeps it
// (src/terminal.c): its argument is a frame OR a terminal, and only the
// terminal module can answer the terminal half.

// ===========================================================================
// Bootstrap variables
// ===========================================================================

/// GNU's bare `CHECK_VALID_WINDOW (window)`, as distinct from
/// `decode_valid_window (window)`: there is NO nil defaulting.
///
/// A subr whose C spells the check this way takes WINDOW as a REQUIRED
/// argument, so nil is not "the selected window" -- it is simply not a valid
/// window, and signals `window-valid-p`.  `window-combination-limit` and its
/// setter are both written that way (`src/window.c`).  Resolving nil to the
/// selected window instead accepted a call GNU rejects, and then failed
/// further in with a plain `error` about internal windows.
pub(crate) fn check_window_id_in_state(
    frames: &mut FrameManager,
    buffers: &mut neovm_edit::buffer::BufferManagerMut<'_>,
    arg: &Value,
    domain: WindowDomain,
) -> Result<(FrameId, WindowId), Flow> {
    if arg.is_nil() {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol(domain.predicate()), *arg],
        ));
    }
    resolve_window_id_with_pred_in_state(frames, buffers, Some(arg), domain)
}

/// `(window-combination-limit WINDOW)` -> nil or t.
///
/// Mirrors GNU Emacs: returns the combination limit of an internal window.
/// Signals an error if WINDOW is a leaf window.
#[doc(hidden)]
pub fn builtin_window_combination_limit(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_args("window-combination-limit", &args, 1)?;
    let _ = ensure_selected_frame_id_in_state(frames, &mut buffers);
    let window = check_valid_window_in_state(frames, &mut buffers, &args[0])?;
    let w = get_window(frames, window)?;
    match w.combination_limit() {
        Some(true) => Ok(Value::T),
        Some(false) => Ok(Value::NIL),
        None => Err(signal(
            "error",
            vec![Value::string(
                "Combination limit is meaningful for internal windows only",
            )],
        )),
    }
}
/// `(set-window-combination-limit WINDOW LIMIT)` -> LIMIT.
///
/// Set the combination limit of an internal window.
/// Signals an error if WINDOW is a leaf window.
#[doc(hidden)]
pub fn builtin_set_window_combination_limit(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_args("set-window-combination-limit", &args, 2)?;
    let _ = ensure_selected_frame_id_in_state(frames, &mut buffers);
    // GNU spells this `CHECK_VALID_WINDOW (window)' too, so nil is rejected
    // rather than standing in for the selected window.
    let (fid, wid) = check_window_id_in_state(frames, &mut buffers, &args[0], WindowDomain::Valid)?;
    let limit = args[1].is_truthy();
    let frame = frames
        .get_mut(fid)
        .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
    let w = frame
        .find_window_mut(wid)
        .ok_or_else(|| signal("error", vec![Value::string("Window not found")]))?;
    if w.is_leaf() {
        return Err(signal(
            "error",
            vec![Value::string(
                "Combination limit is meaningful for internal windows only",
            )],
        ));
    }
    w.set_combination_limit(limit);
    Ok(args[1])
}
/// `(window-resize-apply &optional FRAME HORIZONTAL)` -> t or nil.
///
/// Apply requested pixel size values for the window-tree of FRAME.
/// Mirrors GNU Emacs `Fwindow_resize_apply` in window.c.
#[doc(hidden)]
pub fn builtin_window_resize_apply(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_max_args("window-resize-apply", &args, 2)?;
    let fid = resolve_frame_id_in_state(
        frames,
        &mut buffers,
        args.first(),
        crate::emacs_core::window_cmds::FrameDomain::Live,
    )?;
    let horflag = args.get(1).is_some_and(|v| v.is_truthy());

    let frame = frames
        .get_mut(fid)
        .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;

    let cw = frame.char_width;
    let ch = frame.char_height;

    // Validate: root's new_pixel must match the frame dimension.
    if !crate::window::window_resize_check(
        frame.tree(),
        frame.tree().root_id(),
        if horflag {
            crate::window::SplitDirection::Horizontal
        } else {
            crate::window::SplitDirection::Vertical
        },
        crate::window::body::WindowBodyCellSize::new(cw, ch),
    ) {
        return Ok(Value::NIL);
    }

    // Check root's new_pixel matches frame size.
    let root_new = frame.root_window().new_pixel().unwrap_or_else(|| {
        let b = frame.root_window().bounds();
        if horflag {
            b.width as i64
        } else {
            b.height as i64
        }
    });
    let frame_dim = if horflag {
        frame.root_window().bounds().width as i64
    } else {
        frame.root_window().bounds().height as i64
    };
    if root_new != frame_dim {
        return Ok(Value::NIL);
    }

    // Apply. The recursive walk reads new_pixel directly from each
    // node now (audit Structural 1).
    let root = frame.tree().root_id();
    crate::window::window_resize_apply(frame.tree_mut(), root, horflag, cw, ch);

    // Recalculate minibuffer position after tree resize.
    frame.recalculate_minibuffer_bounds();
    frame.tty_posn_adjust_current_matrices();
    adjust_frame_glyph_matrices(eval, fid);
    // GNU window_resize_apply marks FRAME_WINDOW_CHANGE, and its public
    // pixel primitive additionally calls fset_redisplay (window.c:4994).
    eval.gnu_mark_frame_redisplay(fid);
    eval.gnu_mark_frame_window_change(fid);

    Ok(Value::T)
}
/// `(window-resize-apply-total &optional FRAME HORIZONTAL)` -> t.
///
/// Apply requested total (character-cell) size values for the window-tree of FRAME.
/// Mirrors GNU Emacs `Fwindow_resize_apply_total` in window.c.
#[doc(hidden)]
pub fn builtin_window_resize_apply_total(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    expect_max_args("window-resize-apply-total", &args, 2)?;
    let fid = resolve_frame_id_in_state(
        frames,
        &mut buffers,
        args.first(),
        crate::emacs_core::window_cmds::FrameDomain::Live,
    )?;
    let horflag = args.get(1).is_some_and(|v| v.is_truthy());

    let frame = frames
        .get_mut(fid)
        .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;

    let cw = frame.char_width;
    let ch = frame.char_height;

    // GNU `Fwindow_resize_apply_total` (window.c:5016) roots the character-line
    // geometry at the frame's top margin: `r->left_col = 0; r->top_line =
    // FRAME_TOP_MARGIN(f)`. In batch the margin is a line count with no pixel
    // height, so the root's top_line sits below the menu/tab-bar rows while its
    // pixel top stays 0. The recursive pass then flows the char edges to
    // children.
    let top_margin = frame.frame_top_margin();
    frame.root_window_mut().set_left_col(0);
    frame.root_window_mut().set_top_line(top_margin);
    let root = frame.tree().root_id();
    crate::window::window_resize_apply_total(frame.tree_mut(), root, horflag, cw, ch);

    // GNU updates the minibuffer's character grid only. Its pixel bounds,
    // like the root's, were already installed by the pixel resize pass.
    if frame.minibuffer_window.is_some()
        && let Some(mb) = frame.minibuffer_leaf.as_mut()
    {
        if let Some(total) = mb.new_total() {
            mb.commit_cell_total(horflag, total.max(0));
        }
    }
    if !horflag {
        frame.sync_minibuffer_top_line_after_root_resize();
    }

    Ok(Value::T)
}

// ===========================================================================
// balance-windows
// ===========================================================================

// ===========================================================================
// enlarge-window / shrink-window
// ===========================================================================

// ===========================================================================
// window-tree
// ===========================================================================

// ===========================================================================
// fit-window-to-buffer
// ===========================================================================

/// (force-window-update &optional OBJECT) -> t/nil
///
/// GNU `Fforce_window_update` (`src/window.c:4492`):
///
/// - nil OBJECT: mark every window (`windows_or_buffers_changed`), return t.
/// - a live WINDOW: mark that window's body and its displayed buffer, return t.
/// - a buffer or buffer name: return t iff that live buffer is shown in some
///   window, marking every window displaying it.
/// - anything else (a dead window, an undisplayed or dead buffer, a string
///   naming no buffer, an arbitrary object): return nil without signaling.
///
/// Body invalidation travels through [`ForcedBodyRedisplay`] so it is explicit
/// and typed, and never through the generic redisplay generation: a
/// presentation-only redisplay request must not relayout body text.
///
/// Each successful branch also raises GNU's global `update_mode_lines`
/// trigger through the existing chrome/menu boundary. This does not widen
/// the independently scoped body invalidation.
#[doc(hidden)]
pub fn builtin_force_window_update(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("force-window-update", &args, 1)?;
    let target = if let Some(object) = args.first().filter(|value| !value.is_nil()) {
        if let Some(id) = object.as_window_id() {
            let window = WindowId(id);
            if !eval.frame_manager().is_live_window_id(window) {
                return Ok(Value::NIL);
            }
            ForcedBodyRedisplay::Window(window)
        } else {
            // Unknown names and killed buffers do not signal. GNU's buffer
            // walk requires exact contents on a visible frame and excludes
            // minibuffers; explicit window forcing still accepts a live mini.
            let buffer = match object.kind() {
                ValueKind::Veclike(VecLikeType::Buffer) => object
                    .as_buffer_id()
                    .filter(|id| eval.edit.buffers.get(*id).is_some()),
                ValueKind::String => find_buffer_by_name_arg(&eval.edit.buffers, object)?,
                _ => None,
            };
            let Some(buffer) = buffer else {
                return Ok(Value::NIL);
            };
            let base_frame = ensure_selected_frame_id(eval);
            let displayed = frame_ids_for_all_frames_scope(
                &eval.frame_manager(),
                base_frame,
                AllFramesScope::VisibleFrames,
            )
            .into_iter()
            .filter_map(|id| eval.frame_manager().get(id))
            .any(|frame| {
                frame.window_list().into_iter().any(|window| {
                    frame.find_window(window).and_then(Window::buffer_id) == Some(buffer)
                })
            });
            if !displayed {
                return Ok(Value::NIL);
            }
            ForcedBodyRedisplay::Buffer(buffer)
        }
    } else {
        ForcedBodyRedisplay::AllWindows
    };

    // Explicit forcing always moves the retained-body revision, independently
    // of the optional GNU hook owner. Both policies use this one body request.
    eval.force_body_redisplay(target);
    match target {
        ForcedBodyRedisplay::AllWindows => eval.gnu_mark_windows_all(),
        ForcedBodyRedisplay::Window(window) => eval.gnu_mark_window_redisplay(window),
        ForcedBodyRedisplay::Buffer(buffer) => {
            let mut windows = Vec::new();
            for fid in eval.frame_manager().frame_list() {
                if let Some(frame) = eval.frame_manager().get(fid)
                    && frame.visibility.is_visible()
                {
                    for window in frame.window_list() {
                        if frame.find_window(window).and_then(Window::buffer_id) == Some(buffer) {
                            windows.push(window);
                        }
                    }
                }
            }
            for window in windows {
                eval.gnu_mark_window_redisplay(window);
            }
        }
    }
    eval.request_mode_line_update(neovm_eval::emacs_core::eval::ModeLineUpdateTarget::AllBuffers);
    Ok(Value::T)
}

// ===========================================================================
// Tests
// ===========================================================================
#[cfg(test)]
#[path = "tests/window_cmds_test.rs"]
mod tests;

#[cfg(test)]
#[path = "tests/live_geometry_fit_test.rs"]
mod live_geometry_fit_tests;

#[cfg(test)]
#[path = "tests/architecture_publication_guard_test.rs"]
mod architecture_publication_guard_tests;

#[cfg(test)]
#[path = "tests/deleted_frame_gc_test.rs"]
mod deleted_frame_gc_tests;

#[cfg(test)]
#[path = "tests/selection_chrome_test.rs"]
mod selection_chrome_tests;

#[cfg(test)]
#[path = "tests/terminal_frame_deletion.rs"]
mod terminal_frame_deletion_tests;

#[cfg(test)]
#[path = "tests/neomacs_frame_geometry_test.rs"]
mod neomacs_frame_geometry_tests;

#[cfg(test)]
#[path = "tests/icon_type_host_test.rs"]
mod icon_type_host_tests;
