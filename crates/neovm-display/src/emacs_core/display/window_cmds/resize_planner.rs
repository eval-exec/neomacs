//! Unified bridge to `window.el`'s canonical Lisp resize planner
//! (`window--resize-root-window` and `window--pixel-to-total`).
//!
//! GNU Emacs routes combination-window resizes in `resize_frame_windows`
//! (`src/window.c:5087-5117`, used by `set-frame-size` and
//! `set-window-configuration`) and `Fdelete_other_windows_internal`
//! (`src/window.c:3595-3638, 3672-3673`) through `window--resize-root-window`
//! and `window--pixel-to-total`. Keeping one strongly-typed implementation here
//! eliminates duplicate Lisp calls and guarantees every entry point enforces
//! GNU's two-pass restrictions (`Respect` -> `ReasonableMinimums`),
//! `window_resize_check`, and `window_resize_apply` invariants identically.

use crate::window::{DisplayFrameExt, Frame};
use neomacs_display_protocol::types::Px;
use neovm_edit::emacs_core::display_metrics::{Rect, WindowBodyCellSize, WindowId};
use neovm_value::display_vocab::{FrameId, SplitDirection};
use neovm_value::error::{EvalResult, Flow};
use neovm_value::value::Value;

/// Axis for `window--resize-root-window` and `window--pixel-to-total`
/// (`HORFLAG`: `t` for horizontal/width, `nil` for vertical/height).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResizeDimension {
    Width,
    Height,
}

impl ResizeDimension {
    #[inline]
    pub const fn is_horizontal(self) -> bool {
        matches!(self, Self::Width)
    }

    #[inline]
    pub const fn split_direction(self) -> SplitDirection {
        match self {
            Self::Width => SplitDirection::Horizontal,
            Self::Height => SplitDirection::Vertical,
        }
    }

    #[inline]
    pub fn size(self, bounds: Rect) -> Px {
        Px(match self {
            Self::Width => bounds.width,
            Self::Height => bounds.height,
        })
    }

    #[inline]
    pub fn origin(self, bounds: Rect) -> Px {
        Px(match self {
            Self::Width => bounds.x,
            Self::Height => bounds.y,
        })
    }

    pub fn align_root(self, frame: &mut Frame, target: Rect) {
        let top_line = frame.frame_top_margin();
        let mut bounds = *frame.root_window().bounds();
        match self {
            Self::Width => {
                bounds.x = target.x;
                frame.root_window_mut().set_left_col(0);
            }
            Self::Height => {
                bounds.y = target.y;
                frame.root_window_mut().set_top_line(top_line);
            }
        }
        frame.root_window_mut().set_bounds(bounds);
    }
}

impl From<ResizeDimension> for Value {
    fn from(dimension: ResizeDimension) -> Self {
        match dimension {
            ResizeDimension::Width => Self::T,
            ResizeDimension::Height => Self::NIL,
        }
    }
}

/// Second-pass fallback restriction level for `window--resize-root-window`
/// (`IGNORE` argument: `nil` respects fixed/minimum sizes; `t` uses reasonable
/// minimums, `src/window.c:3601-3630, 5099-5115`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResizeRestrictions {
    Respect,
    ReasonableMinimums,
}

impl From<ResizeRestrictions> for Value {
    fn from(restrictions: ResizeRestrictions) -> Self {
        match restrictions {
            ResizeRestrictions::Respect => Self::NIL,
            ResizeRestrictions::ReasonableMinimums => Self::T,
        }
    }
}

/// Outcome of attempting to resize a combination window through
/// `window--resize-root-window`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowResizePlannerOutcome {
    /// `window--resize-root-window` staged a valid geometry and
    /// `window_resize_apply` committed it.
    Applied,
    /// Neither `Respect` nor `ReasonableMinimums` produced a valid staged
    /// geometry (or the window/frame disappeared during the Lisp call).
    Rejected,
    /// `window--resize-root-window` is not loaded yet (bare primitive-only
    /// bootstrap/unit-test context).
    PlannerUnavailable,
}

/// Whether `reconcile_root_window_to_bounds` may skip axes whose root size and
/// origin already match `target`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnchangedAxisPolicy {
    /// Skip axes where size and origin already match `target`
    /// (`set-window-configuration` reconciliation).
    SkipIfUnchanged,
    /// Always run both axes when the root is a combination window
    /// (`set-frame-size` / `adjust_frame_size`).
    ResizeBothAxes,
}

/// Call `window--pixel-to-total` on `frame_id` for `dimension`
/// (`src/window.c:3672-3673, 5104, 5114`), when loaded.
pub fn reconcile_frame_pixel_to_total(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    frame_id: FrameId,
    dimension: ResizeDimension,
) -> EvalResult {
    let sym = neovm_value::intern::intern("window--pixel-to-total");
    if eval.should_invoke_preloaded_lisp(sym) {
        eval.funcall_general(
            Value::from_sym_id(sym),
            vec![Value::make_frame(frame_id.0), Value::from(dimension)],
        )?;
    }
    Ok(Value::NIL)
}

/// Run GNU's two-pass `resize_root_window` -> `window_resize_check` ->
/// `window_resize_apply` cycle for `window_id` along `dimension`.
pub fn resize_window_with_lisp_planner(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    frame_id: FrameId,
    window_id: WindowId,
    delta_px: i64,
    expected_new_pixel: Option<i64>,
    dimension: ResizeDimension,
) -> Result<WindowResizePlannerOutcome, Flow> {
    let sym = neovm_value::intern::intern("window--resize-root-window");
    if !eval.should_invoke_preloaded_lisp(sym) {
        return Ok(WindowResizePlannerOutcome::PlannerUnavailable);
    }

    for restrictions in [
        ResizeRestrictions::Respect,
        ResizeRestrictions::ReasonableMinimums,
    ] {
        eval.funcall_general(
            Value::from_sym_id(sym),
            vec![
                Value::make_window(window_id.0),
                Value::fixnum(delta_px),
                Value::from(dimension),
                Value::from(restrictions),
                Value::T,
            ],
        )?;
        let Some(frame) = eval.frame_manager_mut().get_mut(frame_id) else {
            return Ok(WindowResizePlannerOutcome::Rejected);
        };
        let Some(window) = frame.find_window(window_id) else {
            return Ok(WindowResizePlannerOutcome::Rejected);
        };
        if let Some(expected) = expected_new_pixel
            && window.new_pixel() != Some(expected)
        {
            continue;
        }
        if crate::window::window_resize_check(
            frame.tree(),
            window_id,
            dimension.split_direction(),
            WindowBodyCellSize::new(frame.char_width, frame.char_height),
        ) {
            let (cw, ch) = (frame.char_width, frame.char_height);
            crate::window::window_resize_apply(
                frame.tree_mut(),
                window_id,
                dimension.is_horizontal(),
                cw,
                ch,
            );
            return Ok(WindowResizePlannerOutcome::Applied);
        }
    }

    Ok(WindowResizePlannerOutcome::Rejected)
}

/// Reconcile a combination root window on `frame_id` to `target` bounds using
/// GNU `resize_frame_windows` (`src/window.c:5087-5117`).
///
/// Returns `Ok(true)` if the Lisp planner ran on a combination root window, or
/// `Ok(false)` if the root is a leaf or `window--resize-root-window` is not
/// loaded yet (caller should apply native geometry).
pub fn reconcile_root_window_to_bounds(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    frame_id: FrameId,
    target: Rect,
    unchanged_policy: UnchangedAxisPolicy,
) -> Result<bool, Flow> {
    let Some(root) = eval.frame_manager().get(frame_id).and_then(|frame| {
        (!frame.root_window().children().is_empty()).then(|| frame.root_window().id())
    }) else {
        return Ok(false);
    };
    if !eval.should_invoke_preloaded_lisp(neovm_value::intern::intern("window--resize-root-window"))
    {
        return Ok(false);
    }

    for dimension in [ResizeDimension::Width, ResizeDimension::Height] {
        let Some(frame) = eval.frame_manager_mut().get_mut(frame_id) else {
            return Ok(true);
        };
        if frame.root_window().id() != root {
            return Ok(true);
        }
        let previous = *frame.root_window().bounds();
        if unchanged_policy == UnchangedAxisPolicy::SkipIfUnchanged
            && dimension.size(previous) == dimension.size(target)
            && dimension.origin(previous) == dimension.origin(target)
        {
            continue;
        }
        dimension.align_root(frame, target);
        let desired = dimension.size(target);
        let delta_px = (desired.get() - dimension.size(previous).get()).round() as i64;
        let outcome = resize_window_with_lisp_planner(
            eval,
            frame_id,
            root,
            delta_px,
            Some(desired.get().round() as i64),
            dimension,
        )?;
        if outcome == WindowResizePlannerOutcome::Applied {
            reconcile_frame_pixel_to_total(eval, frame_id, dimension)?;
        }
    }

    if let Some(frame) = eval.frame_manager_mut().get_mut(frame_id)
        && frame.root_window().id() == root
    {
        frame.recalculate_minibuffer_bounds();
        frame.sync_minibuffer_top_line_after_root_resize();
        frame.tty_posn_adjust_current_matrices();
    }
    Ok(true)
}
