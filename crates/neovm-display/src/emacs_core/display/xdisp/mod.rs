//! Display engine builtins for the Elisp interpreter.
//!
//! Implements display-related functions from Emacs `xdisp.c`:
//! - `format-mode-line` — format a mode line string
//! - `invisible-p` — check if a position or property is invisible
//! - `line-pixel-height` — get line height in pixels
//! - `window-text-pixel-size` — calculate text pixel dimensions
//! - `pos-visible-in-window-p` — check if position is visible
//! - `move-point-visually` — move point in visual order
//! - `lookup-image-map` — lookup image map coordinates
//! - `current-bidi-paragraph-direction` — get bidi paragraph direction
//! - `move-to-window-line` — move to a specific window line
//! - `tool-bar-height` — get tool bar height
//! - `tab-bar-height` — get tab bar height
//! - `line-number-display-width` — get line number display width
//! - `long-line-optimizations-p` — check if long-line optimizations are enabled
//!
//! Redisplay and formatting controls (read once per process):
//!
//! | Knob | Unset default | Values | Effect |
//! | --- | --- | --- | --- |
//! | `NEOMACS_FONTIFICATION_RAW_BOUNDARY` | `on` | `off`; `on`/`1`/`true`/`yes` | Reuse exact bounded raw fontified scans only when existing category/alias/default absence proofs hold |
//! | `NEOMACS_POSN_BOUNDED_TEXT` | `on` | `off`; `on`/`1`/`true`/`yes` | Bound text copied by approximate window-position fallbacks |
//! | `NEOMACS_MODE_LINE_PROP_BORROW` | `off` | `off`; `on`/`1`/`true`/`yes` | Borrow source string intervals during synchronous mode-line property reads |
//! | `NEOMACS_MODE_LINE_NUMERIC_PADDING` | `on` | `off`; `on`/`1`/`true`/`yes` | Keep numeric-wrapper padding independent of inherited mode-line properties |

mod eval_display_queries;
mod mode_line_append;
mod mode_line_coding;
use crate::window::DisplayFrameExt;
use crate::window::DisplayFrameManagerExt;
use crate::window::geometry::DisplayGeometryExt;
use mode_line_coding::CodingAccess;
#[path = "mode_line_flow.rs"]
pub(crate) mod mode_line_flow_policy;
mod mode_line_output;
mod mode_line_point;
pub(crate) mod mode_line_string;
#[cfg(any(test, feature = "test-support"))]
pub mod mode_line_target;
#[cfg(not(any(test, feature = "test-support")))]
pub(crate) mod mode_line_target;
pub(crate) mod mode_line_walk;
use mode_line_append::{
    AppendAdmission, DecimalDigit, PercentAppendDriver, PercentWidth, TrailingPercent,
    ZeroTerminator,
};
use mode_line_output::{
    ElementAttribution, ModeLineDisplayScope, ModeLineOutputScope, ModeLineStringTarget,
};
use mode_line_target::{
    DisplayTarget, PointFieldPolicy, PropertyApplication, StoredTarget, TargetPolicy,
};
use neovm_edit::emacs_core::display_metrics::{InvisibleRunContext, LineWrap};
use neovm_value::emacs_char::EmacsChar;
use neovm_value::value::text_props::BorrowedIntervalPlist;

#[inline]
pub fn mode_line_flow_enabled() -> bool {
    mode_line_flow_policy::enabled()
}
mod measure_fontification;
mod text_measurement;
use measure_fontification::{AnchoredPositions, MeasureFontification, StopVisit};
use neovm_eval::emacs_core::eval::VariableView;
use text_measurement::TextMeasurement;
mod fontification_boundary;
#[cfg(any(test, feature = "test-support"))]
pub use fontification_boundary::admit;
pub(crate) mod mode_line_gc;
mod mode_line_numeric_padding;
#[cfg(any(test, feature = "test-support"))]
pub(crate) use mode_line_numeric_padding::force_for_test;
mod mode_line_symbols;
use fontification_boundary::{FontificationBoundaryAdmission, FontificationBoundaryMode};
pub(crate) mod motion;

/// Write-capability delegates for the moved upper-layer tests. The originals
/// stay private; the public route is the ownership-crate AUTHORITY fence.
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn prefix_line_and_column_for_test(
    buf: &Buffer,
    accessible: AccessibleEmacsByteRange,
    end_byte: EmacsBytePos,
) -> usize {
    prefix_line_and_column(buf, accessible, end_byte).line
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn next_fontified_property_change_for_test(
    ctx: &mut neovm_eval::emacs_core::eval::Context,
    pos: i64,
    limit: i64,
    mode: FontificationBoundaryMode,
) -> EvalResult {
    next_fontified_property_change(ctx, pos, limit, mode)
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn next_unfontified_position_for_test(
    ctx: &mut neovm_eval::emacs_core::eval::Context,
    pos: i64,
    end: i64,
    mode: FontificationBoundaryMode,
) -> Result<i64, Flow> {
    next_unfontified_position(ctx, pos, end, mode)
}

pub(crate) use super::invisibility::{Invisibility, text_prop_means_invisible};
use crate::window::display::WindowDisplayContextExt;
use crate::window::{
    DisplayRowSnapshot, FrameId, FrameManager, Window, WindowChromeLine, WindowChromePresence,
    WindowDisplaySnapshot, WindowId,
};
#[doc(hidden)]
pub use eval_display_queries::canonical_display_query_hooks;
use neovm_edit::buffer::{
    AccessibleEmacsByteRange, Buffer, BufferId, CharLen, CharPos0, CharRange, DisplayColumn,
    EmacsBytePos, EmacsByteRange, LispCharPos1, TextPropertyTable,
};
use neovm_edit::emacs_core::buffer::resolve_buffer_designator_allow_nil_current_in_manager;
use neovm_edit::emacs_core::display_metrics::MotionEngine;
use neovm_eval::emacs_core::eval::data::display_spec;
use neovm_eval::emacs_core::eval::data::xdisp_column_spec::note_column_spec_consumed;
pub use neovm_eval::emacs_core::eval::data::xdisp_column_spec::{
    column_spec_consumed, reset_column_spec_consumed,
};
use neovm_eval::emacs_core::eval::redisplay_hooks::{
    BufferContext, NamedHookCall, named_hook_value, safe_named_hook, window_buffer_id_in_state,
};
use neovm_eval::emacs_core::hook_runtime;
use neovm_value::error::LispCondition;
use neovm_value::error::{EvalResult, Flow, signal};
use neovm_value::error::{expect_args, expect_args_range};
use neovm_value::intern::WellKnown;
use neovm_value::intern::intern;
use neovm_value::value::*;
use std::num::NonZeroUsize;
use std::ops::ControlFlow;
use strum::{EnumString, IntoStaticStr};

// GNU's `Qfontification_functions`: the redisplay fontification demand probes
// this hook on every pass and previously re-interned the spelling per probe.
static FONTIFICATION_FUNCTIONS: WellKnown = WellKnown::FontificationFunctions;

// GNU's `Qwindow_scroll_functions` (window.c), read by the eager entry and the
// committed-start redisplay seam below.
static WINDOW_SCROLL_FUNCTIONS: WellKnown = WellKnown::WindowScrollFunctions;

/// GNU `run_window_scroll_functions`' body for an already-decoded window Value
/// (src/window.c).  Argument validation belongs to the Lisp entry in commands;
/// the internal resize/set-window-buffer call sites reach this directly with a
/// window they just produced.
///
/// Under the GNU redisplay-hooks policy the hook runs with the eager contract
/// (`run_eager_scroll`); otherwise the legacy body runs with
/// `hook_runtime::run_hook_value` exactly as the Lisp entry did before.
#[doc(hidden)]
pub fn run_window_scroll_functions_for_window(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    window_arg: Value,
) -> EvalResult {
    let window_arg = match window_arg.kind() {
        ValueKind::Nil => super::window_cmds::builtin_selected_window(eval, &[])?,
        _ => window_arg,
    };
    let Some(wid) = window_arg.as_window_id() else {
        return Ok(Value::NIL);
    };
    let window_id = WindowId(wid);
    run_eager_scroll(eval, window_id)
}

/// Explicit/eager run-window-scroll-functions has ordinary hook error and
/// reentry semantics. Only the redisplay committed-start seam is safe-called
/// under the private redisplay guard.
fn run_eager_scroll(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    window: WindowId,
) -> EvalResult {
    let frame = eval
        .frame_manager()
        .find_window_frame_id(window)
        .ok_or_else(|| {
            signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("window-live-p"), Value::make_window(window.0)],
            )
        })?;
    let argument = Value::make_window(window.0);
    let start = super::window_cmds::builtin_window_start(eval, &[argument])?;
    let saved = eval.edit.buffers.current_buffer_id();
    let scope = BufferContext { eval, saved };
    if let Some(buffer) = window_buffer_id_in_state(scope.eval, frame, window) {
        scope.eval.set_current_buffer_unrecorded(buffer)?;
    }
    let symbol = hook_runtime::hook_symbol_by_id(scope.eval, WINDOW_SCROLL_FUNCTIONS.id());
    let value = hook_runtime::hook_value_by_id(scope.eval, symbol).unwrap_or(Value::NIL);
    named_hook_value(
        scope.eval,
        symbol,
        value,
        &[argument, start],
        true,
        NamedHookCall::Ordinary,
    )
}

/// safe_run_hooks_2 at the committed-start seam, without a Lisp-visible
/// inhibit-redisplay binding. The enclosing private transaction owns reentry.
pub(crate) fn run_committed_scroll_functions(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    window: WindowId,
) -> EvalResult {
    let guard = eval.gnu_guard_committed_scroll();
    let eval = &mut *guard.eval;
    let frame = eval
        .frame_manager()
        .find_window_frame_id(window)
        .ok_or_else(|| {
            signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("window-live-p"), Value::make_window(window.0)],
            )
        })?;
    let window_arg = Value::make_window(window.0);
    let start = super::window_cmds::builtin_window_start(eval, &[window_arg])?;
    let saved = eval.edit.buffers.current_buffer_id();
    let scope = BufferContext { eval, saved };
    if let Some(buffer) = window_buffer_id_in_state(scope.eval, frame, window) {
        scope.eval.set_current_buffer_unrecorded(buffer)?;
    }
    let symbol = hook_runtime::hook_symbol_by_id(scope.eval, WINDOW_SCROLL_FUNCTIONS.id());
    safe_named_hook(scope.eval, symbol, &[window_arg, start])
}

/// Stage-4 W5/E13 upper extension trait over the eval-owned type.
#[doc(hidden)]
pub trait XdispContextExt {
    fn redisplay_start_before_point_by_display_rows(
        &mut self,
        buffer_id: BufferId,
        window_id: WindowId,
        point: CharPos0,
        rows: i64,
    ) -> Option<CharPos0>;

    fn redisplay_display_row_offset(
        &mut self,
        buffer_id: BufferId,
        window_id: WindowId,
        origin: CharPos0,
        rows: i64,
    ) -> Option<CharPos0>;

    fn redisplay_display_rows_between_bounded(
        &mut self,
        buffer_id: BufferId,
        window_id: WindowId,
        from: CharPos0,
        target: CharPos0,
        limit: i64,
    ) -> Option<neovm_edit::emacs_core::indent::DisplayRowDistance>;

    fn window_scroll_functions_may_run(&self, window_id: WindowId) -> bool;

    fn run_window_scroll_functions_for_committed_start(
        &mut self,
        window_id: WindowId,
    ) -> EvalResult;
}

/// RAII scope that temporarily makes a displayed window's buffer current for
/// display-row motion scans (mirroring GNU `set_buffer_internal_1 (XBUFFER (w->contents))`
/// in `redisplay_window`, `src/xdisp.c:20532-20535`) and restores the caller's
/// current buffer on drop.
struct DisplayMotionBufferScope<'a> {
    eval: &'a mut neovm_eval::emacs_core::eval::Context,
    saved_buffer_id: Option<BufferId>,
}

impl<'a> DisplayMotionBufferScope<'a> {
    fn enter(
        eval: &'a mut neovm_eval::emacs_core::eval::Context,
        buffer_id: BufferId,
    ) -> Option<Self> {
        let saved_buffer_id = eval.edit.buffers.current_buffer_id();
        if saved_buffer_id != Some(buffer_id)
            && let Err(flow) = eval.set_current_buffer_unrecorded(buffer_id)
        {
            tracing::debug!(
                "display-row viewport placement cannot select the window buffer: {flow:?}"
            );
            if let Some(saved_buffer_id) = saved_buffer_id {
                eval.restore_current_buffer_if_live(saved_buffer_id);
            }
            return None;
        }
        Some(Self {
            eval,
            saved_buffer_id,
        })
    }
}

impl Drop for DisplayMotionBufferScope<'_> {
    fn drop(&mut self) {
        if let Some(saved_buffer_id) = self.saved_buffer_id {
            self.eval.restore_current_buffer_if_live(saved_buffer_id);
        }
    }
}

impl XdispContextExt for neovm_eval::emacs_core::eval::Context {
    /// Choose a redisplay start by moving backward from point in display rows.
    ///
    /// GNU's `recenter:` branch initializes its display iterator at point and
    /// calls `move_it_vertically_backward` (src/xdisp.c:21191-21212).  Keep
    /// that operation behind the core display-motion seam so layout callers
    /// never substitute raw buffer-newline arithmetic for display rows that
    /// can wrap, fold, or be replaced. `None` leaves the caller's semantic
    /// viewport unchanged; a failed motion must never turn into a jump to
    /// `point-min`.
    fn redisplay_start_before_point_by_display_rows(
        &mut self,
        buffer_id: BufferId,
        window_id: WindowId,
        point: CharPos0,
        rows: i64,
    ) -> Option<CharPos0> {
        self.redisplay_display_row_offset(buffer_id, window_id, point, -rows.max(0))
    }

    /// Move forward (`rows > 0`), backward (`rows < 0`), or to the screen-line
    /// start (`rows == 0`) from `origin` in visible display rows.
    fn redisplay_display_row_offset(
        &mut self,
        buffer_id: BufferId,
        window_id: WindowId,
        origin: CharPos0,
        rows: i64,
    ) -> Option<CharPos0> {
        let origin_byte = self
            .edit
            .buffers
            .get(buffer_id)
            .map(|buffer| buffer.char_pos_to_emacs_byte_pos_clamped(origin))?;
        let scope = DisplayMotionBufferScope::enter(self, buffer_id)?;
        let motion = neovm_edit::emacs_core::indent::scan_screen_line_motion_target(
            scope.eval,
            buffer_id,
            origin_byte,
            Some(Value::make_window(window_id.0)),
            rows,
        );
        let target_byte = match motion {
            Ok(motion) => motion.target(),
            Err(flow) => {
                tracing::debug!("display-row viewport placement failed: {flow:?}");
                return None;
            }
        };
        scope
            .eval
            .edit
            .buffers
            .get(buffer_id)
            .map(|buffer| buffer.emacs_byte_pos_to_char_pos_clamped(target_byte))
    }

    /// Count displayed screen rows from `from` forward to `target`, bounded by
    /// `limit` (GNU `try_scrolling` backward branch, `src/xdisp.c:19570-19580`).
    fn redisplay_display_rows_between_bounded(
        &mut self,
        buffer_id: BufferId,
        window_id: WindowId,
        from: CharPos0,
        target: CharPos0,
        limit: i64,
    ) -> Option<neovm_edit::emacs_core::indent::DisplayRowDistance> {
        let (from_byte, target_byte) = self.edit.buffers.get(buffer_id).map(|buffer| {
            (
                buffer.char_pos_to_emacs_byte_pos_clamped(from),
                buffer.char_pos_to_emacs_byte_pos_clamped(target),
            )
        })?;
        let scope = DisplayMotionBufferScope::enter(self, buffer_id)?;
        match neovm_edit::emacs_core::indent::count_screen_lines_between_bounded(
            scope.eval,
            buffer_id,
            from_byte,
            target_byte,
            Some(Value::make_window(window_id.0)),
            limit,
        ) {
            Ok(distance) => Some(distance),
            Err(flow) => {
                tracing::debug!("display-row distance scan failed: {flow:?}");
                None
            }
        }
    }

    /// Whether redisplay of `window_id` can enter Lisp through
    /// `window-scroll-functions`.
    ///
    /// The hook can be buffer-local. Inspect the displayed buffer directly so
    /// layout can distinguish a real suspension point from GNU's nil-hook
    /// fast path without changing the selected window or current buffer.
    fn window_scroll_functions_may_run(&self, window_id: WindowId) -> bool {
        let Some(buffer_id) = self
            .frame_manager()
            .find_window_frame_id(window_id)
            .and_then(|frame_id| self.frame_manager().get(frame_id))
            .and_then(|frame| frame.find_window(window_id))
            .and_then(Window::buffer_id)
        else {
            return false;
        };
        // GNU reads `Vwindow_scroll_functions` after making the displayed
        // buffer current (src/xdisp.c:19239): the C global holds that
        // buffer's local binding AND any live dynamic `let`, so a `let`
        // over a buffer-local nil must still count as a runnable hook.
        // `buffer_local_value_id` is only the displayed buffer's own
        // override; the visible read (`find_symbol_value` order) supplies
        // the let and the default. Either being non-nil answers "may run";
        // a false positive only costs a harmless suspension point, a false
        // negative would silently skip the hook.
        let hook_sym = WINDOW_SCROLL_FUNCTIONS.id();
        let buffer_local = self
            .edit
            .buffers
            .get(buffer_id)
            .and_then(|buffer| buffer.buffer_local_value_id(hook_sym));
        let visible = hook_runtime::hook_value_by_id(self, hook_sym);
        buffer_local.is_some_and(|hook| !hook.is_nil())
            || visible.is_some_and(|hook| !hook.is_nil())
    }

    /// GNU `run_window_scroll_functions` (src/xdisp.c:19222) for a start
    /// redisplay just committed.
    ///
    /// GNU sets `w->start` from the candidate, runs the hook, then re-reads
    /// `w->start` so a hook that moves the start wins. We publish the start
    /// first for the same reason, so the hook's own `set-window-start` is the
    /// value used when the redisplay runtime resumes layout.
    ///
    /// `inhibit-redisplay` is bound like every other Lisp seam redisplay
    /// already runs (`pre-redisplay-function`, the window-change hooks),
    /// because this remains part of the same logical redisplay even though the
    /// physical layout attempt has released its borrow. Errors are demoted,
    /// mirroring GNU's `safe_run_hooks_2`.
    fn run_window_scroll_functions_for_committed_start(
        &mut self,
        window_id: WindowId,
    ) -> EvalResult {
        run_committed_scroll_functions(self, window_id)
    }
}

// The default bodies above are the implementation; this binds them to the
// upper-layer type that owns the state.

// ---------------------------------------------------------------------------
// Argument helpers
// ---------------------------------------------------------------------------

fn expect_integer_or_marker(arg: &Value) -> Result<(), Flow> {
    if arg.is_marker() {
        return Ok(());
    }
    match arg.kind() {
        ValueKind::Fixnum(_) | ValueKind::Veclike(VecLikeType::Bignum) => Ok(()),
        _other => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("integer-or-marker-p"), *arg],
        )),
    }
}

fn integer_or_marker_value_in_buffers(
    buffers: &neovm_edit::buffer::BufferManager,
    arg: Value,
) -> Result<i64, Flow> {
    neovm_edit::emacs_core::position::fix_position_with_buffers(buffers, &arg)
}

fn expect_fixnum_arg(name: &'static str, arg: &Value) -> Result<(), Flow> {
    match arg.kind() {
        ValueKind::Fixnum(_) => Ok(()),
        _other => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol(name), *arg],
        )),
    }
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn validate_window_text_pixel_size_from_arg(from: Value) -> Result<(), Flow> {
    if from.is_nil() || from.is_t() {
        return Ok(());
    }
    if from.is_cons() {
        expect_integer_or_marker(&from.cons_car())?;
        expect_fixnum_arg("fixnump", &from.cons_cdr())?;
        return Ok(());
    }
    expect_integer_or_marker(&from)
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn validate_window_text_pixel_size_to_arg(to: Value) -> Result<(), Flow> {
    if to.is_nil() || to.is_t() {
        return Ok(());
    }
    expect_integer_or_marker(&to)
}

fn emacs_char_count(bytes: &[u8], multibyte: bool) -> usize {
    if multibyte {
        neovm_value::emacs_char::chars_in_multibyte(bytes)
    } else {
        bytes.len()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct LineColumn {
    line: usize,
    column: usize,
}

/// What a measured buffer region occupies on screen.
///
/// The horizontal and vertical extents are LOGICAL PIXELS, not character
/// columns and rows.  `window-text-pixel-size` is a pixel measurement (GNU
/// walks the display iterator, whose `it.pixel_width` and `it.ascent` /
/// `it.descent` are pixels), and a `display` property can carry an element
/// whose size is not a whole number of cells -- an image.  A column count
/// cannot represent a 200-pixel image in a 9-pixel cell at all: that is why
/// the unit is part of the type rather than a multiplier applied by each
/// caller. The canonical producer supplies font-resolved metrics when a
/// frontend is present; the startup/batch scanner uses [`TextCellPixels`].
///
/// `max_width` is the value GNU's `window_text_pixel_size` returns -- `x -
/// start_x` over the walked display lines, which [`MeasuredRange`] defines --
/// and not a raw widest-line measurement.  `height` shares the same origin:
/// both count from FROM's display line, never from the start of FROM's
/// logical line.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct RegionTextMetrics {
    /// Screen lines the region spans.
    pub(crate) lines: usize,
    /// GNU's returned width, in logical pixels.
    pub(crate) max_width: f32,
    /// The region's height in logical pixels: the sum of the lines' own
    /// heights, each of them the tallest thing displayed on that line.
    pub(crate) height: f32,
}

impl RegionTextMetrics {
    pub(crate) const EMPTY: Self = Self {
        lines: 0,
        max_width: 0.0,
        height: 0.0,
    };

    /// The metrics of a region whose iterator landed on an occupied row but
    /// traversed no text: one row of the frame's cell, no width.
    pub(crate) fn empty_row(cell_height: f32) -> Self {
        Self {
            lines: 1,
            max_width: 0.0,
            height: cell_height.max(0.0),
        }
    }
}

/// A frame's character cell, in logical pixels.
///
/// The scanner's text approximation: one column costs exactly `width` pixels
/// and a line's vertical extent starts at the cell's own split.  The split is
/// GNU's `FONT_BASE` / `FONT_DESCENT` for the frame's default font, because a
/// row is as tall as `max (ascent) + max (descent)` over the elements on it
/// (`move_it_in_display_line_to`, src/xdisp.c:11203-11207) and an image with
/// `:ascent 100` rises above the baseline.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct TextCellPixels {
    pub(crate) width: f32,
    pub(crate) height: f32,
    pub(crate) ascent: f32,
}

impl TextCellPixels {
    pub(crate) fn new(width: f32, height: f32, ascent: f32) -> Self {
        let width = if width.is_finite() && width > 0.0 {
            width
        } else {
            1.0
        };
        let height = if height.is_finite() && height > 0.0 {
            height
        } else {
            1.0
        };
        let ascent = if ascent.is_finite() {
            ascent.clamp(0.0, height)
        } else {
            height
        };
        Self {
            width,
            height,
            ascent,
        }
    }

    pub(crate) fn descent(self) -> f32 {
        (self.height - self.ascent).max(0.0)
    }
}

/// One display element's extent in logical pixels: how far it advances the
/// text cursor, and how far it reaches above and below the baseline.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ElementExtent {
    pub(crate) advance: f32,
    pub(crate) ascent: f32,
    pub(crate) descent: f32,
}

/// What a `display` spec contributes to the layout of the run it covers.
///
/// The unit is part of the value because the two cases are NOT interchangeable:
/// a stretch is a whole number of text cells (so a long run stays exact), while
/// an image's advance is an absolute pixel count that has no cell count at all.
#[derive(Clone, Copy, Debug, PartialEq)]
enum DisplayElement {
    /// A `(space ...)` stretch with explicit column advance and vertical metrics.
    StretchCells {
        columns: f32,
        ascent: f32,
        descent: f32,
    },
    /// A `(space :align-to N ...)` stretch resolved against the live row column at
    /// delivery time (after any overlay strings preceding the stretch, matching
    /// GNU `produce_stretch_glyph`).
    AlignToCells {
        target: usize,
        ascent: f32,
        descent: f32,
    },
    /// A `(space :width (PX) ...)` pixel stretch with its own vertical metrics.
    StretchPixels(ElementExtent),
    /// An element (image) with its own pixel metrics.
    Pixels(ElementExtent),
    /// A `(space :align-to (PX) ...)` pixel stretch resolved against the live row
    /// column at delivery time.
    AlignToPixels {
        target: f32,
        ascent: f32,
        descent: f32,
    },
    /// A replacing display string (`STRINGP (value)` in GNU
    /// `handle_single_display_spec`, `src/xdisp.c:6512-6603`).  Rendered into
    /// the same row state without re-entering replacing `display` properties
    /// (`string_from_display_prop_p`, `src/xdisp.c:6338`).
    Text(Value),
    /// A marginal-area replacing spec (`((margin left-margin|right-margin) VALUE)`,
    /// `src/xdisp.c:6477-6562`) whose content produces glyphs in the margin:
    /// advances zero inline width in `TEXT_AREA`, folds one text-cell baseline
    /// split into the row, and blocks later replacing specs.
    MarginBaseline,
    /// A replacing spec that consumes its covered text without advancing
    /// inline width or contributing a baseline split (GNU
    /// `(left-fringe BITMAP [FACE])` / `(right-fringe BITMAP [FACE])`,
    /// `src/xdisp.c:6380-6475` and `32397-32405`, or an empty/all-invisible
    /// marginal-area spec).
    Consumed,
}

/// Outcome of GNU `handle_display_spec` / `handle_single_display_spec`
/// (`src/xdisp.c:5999-6650`) for a single `display` property value.
#[derive(Clone, Copy, Debug, PartialEq)]
struct ResolvedDisplay {
    element: DisplayElement,
    /// True when a `(left-fringe ...)` or `(right-fringe ...)` spec ran on a
    /// non-window-system frame (`!FRAME_WINDOW_P`) in a buffer object
    /// (`src/xdisp.c:6387-6402`), advancing `*position` directly to `run_end`
    /// without calling `push_it` so overlay strings anchored at `scan` are
    /// skipped.  GUI `push_it` behavior (`src/xdisp.c:6447-6470`) keeps
    /// scan-anchored overlay strings and leaves this `false` (source-matched;
    /// UNATTESTED under a live GUI display server).
    tty_fringe_direct_advance: bool,
}

enum DisplayResolution {
    None,
    MinWidth(neovm_eval::emacs_core::eval::data::display_spec::DisplayMinWidthSpec),
    Replaced(ResolvedDisplay),
}

enum DisplayRunResolution {
    None,
    MinWidth(neovm_eval::emacs_core::eval::data::display_spec::DisplayMinWidthSpec),
    Replaced(ResolvedDisplay, usize),
}

enum StringDisplayRunResolution {
    None,
    MinWidth(neovm_eval::emacs_core::eval::data::display_spec::DisplayMinWidthSpec),
    Replaced(DisplayElement, usize),
}

#[derive(Clone, Copy, Debug)]
struct ActiveMeasureMinWidth {
    spec: neovm_eval::emacs_core::eval::data::display_spec::DisplayMinWidthSpec,
    start_x: f32,
}

/// One display line's horizontal extent.
///
/// Text is counted in EXACT columns and multiplied by the cell width once, at
/// the point of use, so a long line cannot accumulate float error the way a
/// running pixel sum would; an element with its own size contributes absolute
/// pixels.  The two are not interchangeable, which is why they are separate
/// fields with a single accessor.
#[derive(Clone, Copy, Debug, Default)]
struct LineAdvance {
    columns: f32,
    pixels: f32,
    /// Set when the line ended at the X-LIMIT edge (GNU
    /// `MOVE_LINE_TRUNCATED`): its width is then exactly that edge.
    truncated_at: Option<f32>,
}

impl LineAdvance {
    fn width(self, cell_width: f32) -> f32 {
        match self.truncated_at {
            Some(edge) => edge,
            None => self.columns * cell_width + self.pixels,
        }
    }

    /// Forget everything the row has advanced so far.
    fn restart(&mut self) {
        *self = Self::default();
    }
}

// Whether the mode-line expansion currently running consumed `%c` / `%C`.
//
// GNU keeps the equivalent as `w->column_number_displayed` and consults it in
// `mode_line_update_needed` (xdisp.c:13831-13837), which sets
// `w->update_mode_line` and so DISQUALIFIES the one-line optimization whenever
// the displayed column has changed. Redisplay needs the same answer, because a
// column is the one point-dependent mode-line construct that a
// same-screen-row precondition does NOT pin: moving point left or right within
// a row changes `%c` while the row is unchanged.
//
fn prefix_line_and_column(
    buf: &Buffer,
    accessible: AccessibleEmacsByteRange,
    end_byte: EmacsBytePos,
) -> LineColumn {
    let origin = accessible.start();
    let end = accessible.clamp(end_byte);
    // Column only needs the current line's prefix: find its start with a
    // backward newline scan (O(column) via memrchr, not O(point)) and count
    // chars over just that span.
    let bol = buf
        .prev_newline_emacs_byte(end, origin)
        .map(|nl| nl.add_len(neovm_edit::buffer::EmacsByteLen::new(1)))
        .unwrap_or(origin);
    // Line number: GNU keeps a base_line_pos/base_line_number anchor so the
    // newline count runs from a recently displayed line, not from the buffer
    // start (xdisp.c:29486-29620) — O(distance moved), not O(point). The
    // anchor (held per buffer) is valid only when no edit landed at or
    // before it since the last accepted redisplay: the unchanged-region
    // accumulator is the BEG_UNCHANGED analog of GNU's
    // BASE_LINE_NUMBER_VALID_P (xdisp.c:19351). An invalid or missing
    // anchor falls back to the full prefix scan (SIMD over the gap buffer).
    let anchor = buf.line_number_anchor().get();
    let anchor_valid = anchor.is_some_and(|anchor| {
        anchor.accessible_start() == origin
            && anchor.line_start() <= end
            && buf.changed_char_range().is_none_or(|(dirty_start, _)| {
                buf.char_pos_to_emacs_byte_pos_clamped(neovm_edit::buffer::CharPos0::new(
                    dirty_start.max(0) as usize,
                )) > anchor.line_start()
            })
    });
    let line = if anchor_valid {
        let anchor = anchor.expect("validated mode-line number anchor");
        anchor.line_number() + buf.count_newlines_emacs_byte(anchor.line_start(), end)
    } else {
        buf.count_newlines_emacs_byte(origin, end) + 1
    };
    // Re-seat the anchor at this line's start whenever it was invalid or
    // point moved far from it (GNU re-seats near the window when the count
    // drifts past a few window heights, xdisp.c:29544-29552).
    const RESEAT_DISTANCE_BYTES: usize = 32 * 1024;
    if !anchor_valid
        || end.get().abs_diff(
            anchor
                .expect("validated mode-line number anchor")
                .line_start()
                .get(),
        ) > RESEAT_DISTANCE_BYTES
    {
        buf.line_number_anchor()
            .set(Some(neovm_edit::buffer::buffer::ModeLineNumberAnchor::new(
                origin, bol, line,
            )));
    }
    let mut tail = Vec::new();
    buf.copy_emacs_byte_range_to(EmacsByteRange::new(bol, end), &mut tail);
    let col = emacs_char_count(&tail, buf.get_multibyte());
    LineColumn { line, column: col }
}

/// Resolve a `(space :align-to SPEC)` / `(space :width SPEC)` value to a count of
/// canonical character columns, mirroring GNU's `calc_pixel_width_or_height`
/// (src/xdisp.c) but in *column* units rather than pixels.  GNU works in pixels
/// where a bare number is multiplied by `FRAME_COLUMN_WIDTH`; since our caller
/// multiplies the final column count by `char_width`, here one number == one
/// column and the window-relative edge keywords resolve to column offsets.
///
/// `align_to` selects the GNU "first pass" semantics where bare window symbols
/// (`left`, `text`, …) stand for the *position* of the element's left edge;
/// when false they stand for their *width*.  Returns the resolved column count
/// (may be 0), or `None` for spec forms we do not model (pixel `(N)` lists,
/// physical units like `in`/`cm`, images, fringe/scroll-bar/right edges that
/// depend on window box geometry we do not track here).
fn calc_space_columns(spec: Value, align_to: bool) -> Option<f64> {
    if spec.is_nil() {
        return Some(0.0);
    }
    // A bare number stands for that many columns (GNU: NUM * FRAME_COLUMN_WIDTH).
    if let Some(n) = spec.as_fixnum() {
        return Some(n as f64);
    }
    if let Some(f) = spec.as_float() {
        return Some(f);
    }
    if let Some(name) = spec.as_bare_symbol_name() {
        // Window-relative edge keywords.  We model the text area as starting at
        // column 0 (we do not subtract the line-number gutter / margins / fringe
        // here — see the function doc TODO).  `left`/`text` => column 0; the
        // others depend on window box geometry we do not have, so bail.
        return match name {
            "left" => Some(0.0),
            // `text` as a *width* is the text-area width, which we do not know;
            // as an align-to *position* it is the left edge of the text area = 0.
            "text" if align_to => Some(0.0),
            _ => None,
        };
    }
    if spec.is_cons() {
        let car = spec.cons_car();
        // `(+ EXPR...)` / `(- EXPR...)`: GNU sums recursively-resolved values.
        if car.is_bare_symbol_named("+") || car.is_bare_symbol_named("-") {
            let minus = car.is_bare_symbol_named("-");
            let mut cdr = spec.cons_cdr();
            let mut acc = 0.0;
            let mut first = true;
            while cdr.is_cons() {
                let part = calc_space_columns(cdr.cons_car(), align_to)?;
                if first {
                    acc = if minus { -part } else { part };
                    first = false;
                } else {
                    acc += part;
                }
                cdr = cdr.cons_cdr();
            }
            if minus {
                acc = -acc;
            }
            return Some(acc);
        }
        // `(NUM)` absolute-pixel and image/slice specs are not modeled here.
        return None;
    }
    None
}

/// Resolve a vertical `(space :height SPEC)` / `(space :ascent SPEC)` expression
/// to pixels, mirroring GNU `calc_pixel_width_or_height` (`src/xdisp.c:30390-30604`)
/// with `width_p = false`.
fn calc_space_height_pixels(spec: Value, cell: TextCellPixels) -> Option<f64> {
    if spec.is_nil() {
        return Some(0.0);
    }
    if let Some(n) = spec.as_fixnum() {
        return Some(n as f64 * f64::from(cell.height));
    }
    if let Some(f) = spec.as_float().filter(|f| f.is_finite()) {
        return Some(f * f64::from(cell.height));
    }
    if let Some(name) = spec.as_bare_symbol_name() {
        return match name {
            "height" => Some(f64::from(cell.height)),
            _ => None,
        };
    }
    if spec.is_cons() {
        let car = spec.cons_car();
        let cdr = spec.cons_cdr();
        if car.is_bare_symbol_named("+") || car.is_bare_symbol_named("-") {
            let minus = car.is_bare_symbol_named("-");
            let mut cur = cdr;
            let mut acc = 0.0;
            let mut first = true;
            while cur.is_cons() {
                let part = calc_space_height_pixels(cur.cons_car(), cell)?;
                if first {
                    acc = if minus { -part } else { part };
                    first = false;
                } else {
                    acc += part;
                }
                cur = cur.cons_cdr();
            }
            if minus {
                acc = -acc;
            }
            return Some(acc);
        }
        let num = car
            .as_fixnum()
            .map(|n| n as f64)
            .or_else(|| car.as_float().filter(|f| f.is_finite()));
        if let Some(num) = num {
            if cdr.is_nil() {
                return Some(num);
            }
            let fact = calc_space_height_pixels(cdr, cell)?;
            return Some(num * fact);
        }
    }
    None
}

/// Resolve vertical `(ascent, descent)` for a `(space ...)` stretch glyph,
/// mirroring GNU `produce_stretch_glyph` (`src/xdisp.c:32922-32956`).
fn calc_space_vertical_metrics(plist: Value, cell: TextCellPixels, is_gui: bool) -> (f32, f32) {
    if !is_gui {
        return (cell.ascent, cell.descent());
    }
    let default_height = cell.height.max(1.0);
    let default_ascent = cell.ascent.max(0.0).min(default_height);
    let mut zero_height_ok = false;
    let mut height = if let Some(prop) =
        neovm_value::plist::plist_get(plist, &Value::symbol(":height"))
        && !prop.is_nil()
        && let Some(pixels) = calc_space_height_pixels(prop, cell)
    {
        zero_height_ok = true;
        (pixels as f32).trunc()
    } else if let Some(prop) =
        neovm_value::plist::plist_get(plist, &Value::symbol(":relative-height"))
        && let Some(factor) = prop
            .as_fixnum()
            .map(|n| n as f64)
            .or_else(|| prop.as_float().filter(|f| f.is_finite()))
            .filter(|f| *f > 0.0)
    {
        (f64::from(default_height) * factor).trunc() as f32
    } else {
        default_height
    };
    if height <= 0.0 && (height < 0.0 || !zero_height_ok) {
        height = 1.0;
    }

    let ascent = if let Some(prop) = neovm_value::plist::plist_get(plist, &Value::symbol(":ascent"))
        && !prop.is_nil()
    {
        if let Some(percent) = prop
            .as_fixnum()
            .map(|n| n as f64)
            .or_else(|| prop.as_float().filter(|f| f.is_finite()))
            .filter(|p| *p > 0.0 && *p <= 100.0)
        {
            (f64::from(height) * percent / 100.0).trunc() as f32
        } else if let Some(pixels) = calc_space_height_pixels(prop, cell) {
            (pixels as f32).trunc().clamp(0.0, height)
        } else {
            (height * default_ascent / default_height).trunc()
        }
    } else {
        (height * default_ascent / default_height).trunc()
    };
    let ascent = ascent.clamp(0.0, height);
    (ascent, (height - ascent).max(0.0))
}

/// Preserve `(space ...)` horizontal and vertical operands when no frontend row
/// producer is available.  Mirrors GNU `produce_stretch_glyph` (`src/xdisp.c:32801-33006`).
fn fallback_space_element(
    eval: &neovm_eval::emacs_core::eval::Context,
    frame: FrameId,
    plist: Value,
) -> Option<DisplayElement> {
    let frame_ref = eval.frame_manager().get(frame)?;
    let is_gui = frame_ref.effective_window_system().is_some();
    let cell = if is_gui {
        TextCellPixels::new(
            frame_ref.char_width,
            frame_ref.char_height,
            frame_ref.font_cell_ascent(),
        )
    } else {
        TextCellPixels::new(1.0, 1.0, 1.0)
    };
    let (ascent, descent) = calc_space_vertical_metrics(plist, cell, is_gui);

    for (keyword, align) in [(":width", false), (":align-to", true)] {
        let Some(spec) = neovm_value::plist::plist_get(plist, &Value::symbol(keyword)) else {
            continue;
        };
        if !spec.is_nil()
            && let Some(columns) = calc_space_columns(spec, align)
        {
            let columns = columns.max(0.0).round() as usize;
            return Some(if align {
                DisplayElement::AlignToCells {
                    target: columns,
                    ascent,
                    descent,
                }
            } else {
                DisplayElement::StretchCells {
                    columns: columns as f32,
                    ascent,
                    descent,
                }
            });
        }
        if spec.is_cons() && spec.cons_cdr().is_nil() {
            let operand = spec.cons_car();
            let pixels = operand
                .as_fixnum()
                .map(|n| n as f64)
                .or_else(|| operand.as_float());
            if let Some(pixels) = pixels.filter(|pixels| pixels.is_finite()) {
                return Some(if align {
                    DisplayElement::AlignToPixels {
                        target: (pixels as f32).trunc(),
                        ascent,
                        descent,
                    }
                } else {
                    DisplayElement::StretchPixels(ElementExtent {
                        advance: (pixels as f32).trunc().max(0.0),
                        ascent,
                        descent,
                    })
                });
            }
        }
    }

    // No explicit `:width` / `:align-to`: if a vertical property is present
    // (e.g. `(space :height (1))`), GNU defaults width to one canonical column
    // (`FRAME_COLUMN_WIDTH`, `src/xdisp.c:32915`).
    let has_vertical_prop = [":height", ":relative-height", ":ascent"]
        .iter()
        .any(|&kw| {
            neovm_value::plist::plist_get(plist, &Value::symbol(kw)).is_some_and(|v| !v.is_nil())
        });
    if has_vertical_prop {
        return Some(DisplayElement::StretchCells {
            columns: 1.0,
            ascent,
            descent,
        });
    }
    None
}

/// Evaluate a GNU `(min-width (WIDTH))` expression into logical pixels for the
/// fallback measurement scanner (`src/xdisp.c:5808-5826`).
fn measure_min_width_target_px(
    eval: &neovm_eval::emacs_core::eval::Context,
    frame: FrameId,
    cell: TextCellPixels,
    expr: Value,
) -> Option<f32> {
    if expr.is_nil() {
        return Some(0.0);
    }
    if let Some(columns) = calc_space_columns(expr, false) {
        return Some((columns as f32) * cell.width);
    }
    if expr.is_cons() && expr.cons_cdr().is_nil() {
        let operand = expr.cons_car();
        let pixels = operand
            .as_fixnum()
            .map(|n| n as f64)
            .or_else(|| operand.as_float())
            .filter(|v| v.is_finite())?;
        let is_gui = eval
            .frame_manager()
            .get(frame)
            .is_some_and(|f| f.effective_window_system().is_some());
        return Some(if is_gui {
            pixels as f32
        } else {
            (pixels as f32) * cell.width
        });
    }
    None
}

/// Extract the non-evaluating `(min-width WIDTH-SPEC)` modifier from a `display`
/// property value (used inside display replacement strings where nested
/// replacements are ignored, matching GNU `xdisp.c:6338`).
fn extract_display_min_width(
    display: Value,
) -> Option<neovm_eval::emacs_core::eval::data::display_spec::DisplayMinWidthSpec> {
    use neovm_eval::emacs_core::eval::data::display_spec::{
        DisplayPropertySpecs, display_min_width_spec,
    };
    use std::ops::ControlFlow;

    let mut found = None;
    DisplayPropertySpecs::of(display).for_each(|spec| {
        if let Some(mw) = display_min_width_spec(spec) {
            found = Some(mw);
        }
        ControlFlow::Continue(())
    });
    found
}

/// Where a measured region's pixel x-axis is anchored.
///
/// GNU's `window_text_pixel_size` does not start measuring at FROM.  It starts
/// the display iterator at FROM, rewinds it to the beginning of FROM's
/// *display line* (`move_it_by_lines (&it, 0)` then `it.current_x = it.hpos =
/// it.wrap_prefix_width = 0`, src/xdisp.c:11833-11899), walks forward to FROM
/// and keeps the x it reached as `start_x`; the width it returns is `x -
/// start_x`.  So the prefix of FROM's display line is inside the measurement:
/// `abcd\n` reports 36 from every one of FROM 1..4, not 36/27/18/9.
///
/// The subtraction is dropped when the walk crosses a display-line boundary
/// (`if (it.current_y > start_y) start_x = 0;`, src/xdisp.c:12004): a region
/// spanning several rows is as wide as its widest row, each measured from that
/// row's own left edge.  Both conventions live here because the scanner has to
/// know where the prefix is while it is walking; a caller that passed only
/// FROM could not tell it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct MeasuredRange {
    /// First byte of FROM's display line: where the walk starts, and what the
    /// returned width subtracts.  GNU rewinds to the *screen* line, so for a
    /// soft-wrapped line this may be earlier than the logical line start; the
    /// scanner re-derives the display-line boundary from [`RowEdge::wrap`] and
    /// discards whatever it measured before reaching [`Self::from`].
    pub(crate) line_start: EmacsBytePos,
    /// GNU's FROM: the position the returned width and height are measured
    /// from.
    pub(crate) from: EmacsBytePos,
    /// GNU's TO, exclusive.
    pub(crate) to: EmacsBytePos,
}

impl MeasuredRange {
    /// A range that starts measuring at `from` -- the convention for callers
    /// with no display line to rewind to (`buffer-text-pixel-size`, whose GNU
    /// implementation measures the accessible portion of the buffer).
    pub(crate) fn starting_at(from: EmacsBytePos, to: EmacsBytePos) -> Self {
        Self {
            line_start: from,
            from,
            to,
        }
    }
}

/// GNU's `it.last_visible_x` together with `it.line_wrap`: the pixel x at
/// which a display row stops, and what the window does there.
///
/// One quantity, not two.  GNU has a single row edge -- X-LIMIT when the
/// caller supplied one, otherwise the window's body width (`it.last_visible_x
/// = it.first_visible_x + body_width`, src/xdisp.c:3507, which an explicit
/// X-LIMIT replaces whole, src/xdisp.c:11924) -- and `line_wrap` alone decides
/// whether the row truncates at it or continues on the next row.
///
/// Keeping the edge and the wrap budget as separate, differently-united
/// quantities is what let two divergences sit here at once: a GUI row had no
/// edge at all, so a truncated long line measured wider than GNU reports; and
/// a terminal row wrapped at a budget the caller's X-LIMIT did not move, so
/// an X-LIMIT narrower than the window truncated where GNU continues.  With
/// one value the two questions cannot be answered from different inputs.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct RowEdge {
    /// The pixel x at which the row stops, measured from the row's left edge.
    pub(crate) x: f32,
    /// What the window does at that x (GNU `it.line_wrap`).
    pub(crate) wrap: LineWrap,
}

impl RowEdge {
    pub(crate) fn new(x: f32, wrap: LineWrap) -> Self {
        Self {
            x: x.max(0.0),
            wrap,
        }
    }

    /// A terminal window's row edge, in the pixel unit the scanner uses.
    ///
    /// GNU reserves the final TTY column: the continuation or truncation glyph
    /// occupies one, so the row stops one column short of the body
    /// (`it->last_visible_x -= it->truncation_pixel_width` /
    /// `continuation_pixel_width`, src/xdisp.c:3508-3516, done "only if the
    /// window has no right fringe", which a terminal never has).  Word
    /// boundary selection remains the display scanner's concern.
    pub(crate) fn tty(body_columns: usize, cell_width: f32, wrap: LineWrap) -> Self {
        let usable = NonZeroUsize::new(body_columns.max(1))
            .expect("positive body width")
            .get()
            .saturating_sub(1)
            .max(1);
        Self::new(usable as f32 * cell_width, wrap)
    }
}

#[cfg(test)]
#[path = "tests/xdisp_row_edge_test.rs"]
mod row_edge_tests;

/// Snapshot of the buffer-local variables that govern GNU `textget`
/// (`lookup_char_property` with `textprop = true`, `src/intervals.c:1708-1742`)
/// and `TEXT_PROP_MEANS_INVISIBLE` during a measurement walk.
///
/// Read once per [`region_text_metrics_with_display`] call and refreshed
/// whenever a `display` `(when FORM . SPEC)` evaluation runs Lisp.  Every
/// interval/string fast path consults this single predicate so `category`,
/// `char-property-alias-alist`, and `default-text-properties` fallbacks are
/// never bypassed.
#[derive(Clone, Copy)]
struct MeasurePropEnv {
    display_sym: Value,
    invisible_sym: Value,
    category_sym: Value,
    invis_spec: Value,
    has_display_alias: bool,
    has_invis_alias: bool,
    has_default_display: bool,
    has_default_invis: bool,
}

impl MeasurePropEnv {
    fn alist_has_non_empty_entry(alist: Value, key: &Value) -> bool {
        let mut tail = alist;
        while tail.is_cons() {
            let entry = tail.cons_car();
            if entry.is_cons() && eq_value(&entry.cons_car(), key) {
                return entry.cons_cdr().is_cons();
            }
            tail = tail.cons_cdr();
        }
        false
    }

    fn read(eval: &neovm_eval::emacs_core::eval::Context, buffer_id: BufferId) -> Self {
        let mut env = Self {
            display_sym: Value::symbol("display"),
            invisible_sym: Value::symbol("invisible"),
            category_sym: Value::symbol("category"),
            invis_spec: Value::NIL,
            has_display_alias: false,
            has_invis_alias: false,
            has_default_display: false,
            has_default_invis: false,
        };
        env.refresh(eval, buffer_id);
        env
    }

    fn refresh(&mut self, eval: &neovm_eval::emacs_core::eval::Context, buffer_id: BufferId) {
        let Some(buf) = eval.edit.buffers.get(buffer_id) else {
            self.invis_spec = Value::NIL;
            self.has_display_alias = false;
            self.has_invis_alias = false;
            self.has_default_display = false;
            self.has_default_invis = false;
            return;
        };
        let vars = eval.variables();
        self.invis_spec = vars
            .value_in_buffer_by_name(Some(buf), "buffer-invisibility-spec")
            .unwrap_or(Value::NIL);
        let alias_alist = vars
            .value_in_buffer_by_name(Some(buf), "char-property-alias-alist")
            .unwrap_or(Value::NIL);
        self.has_display_alias = Self::alist_has_non_empty_entry(alias_alist, &self.display_sym);
        self.has_invis_alias = Self::alist_has_non_empty_entry(alias_alist, &self.invisible_sym);
        let default_props = vars
            .value_in_buffer_by_name(Some(buf), "default-text-properties")
            .unwrap_or(Value::NIL);
        self.has_default_display = default_props.is_cons()
            && neovm_value::plist::plist_get(default_props, &self.display_sym)
                .is_some_and(|v| !v.is_nil());
        self.has_default_invis = default_props.is_cons()
            && neovm_value::plist::plist_get(default_props, &self.invisible_sym)
                .is_some_and(|v| !v.is_nil());
    }

    #[inline]
    fn invis_active(&self) -> bool {
        !self.invis_spec.is_nil()
    }

    /// True when a propertyless string cannot hide any char under `textget`.
    #[inline]
    fn propertyless_string_has_no_invis(&self) -> bool {
        !self.invis_active() || !self.has_default_invis
    }

    /// True when a propertyless string or gap cannot produce `display` or
    /// active `invisible` under `textget`.
    #[inline]
    fn propertyless_has_no_display_or_invis(&self) -> bool {
        !self.has_default_display && (!self.invis_active() || !self.has_default_invis)
    }

    /// True when `table` cannot hide any char under `textget` (`invisible`,
    /// `category`, aliases, and `default-text-properties` all ruled out).
    fn table_has_no_invis(
        &self,
        table: &neovm_value::value::text_props::TextPropertyTable,
    ) -> bool {
        use neovm_value::value::text_props::PropertyNamePresence::DefinitelyAbsent;
        if !self.invis_active() {
            return true;
        }
        if self.has_default_invis || self.has_invis_alias {
            return false;
        }
        table.property_name_presence(self.invisible_sym) == DefinitelyAbsent
            && table.property_name_presence(self.category_sym) == DefinitelyAbsent
    }

    /// True when `table` cannot produce `display` or active `invisible` under
    /// `textget`.
    fn table_has_no_display_or_invis(
        &self,
        table: &neovm_value::value::text_props::TextPropertyTable,
    ) -> bool {
        use neovm_value::value::text_props::PropertyNamePresence::DefinitelyAbsent;
        if self.has_default_display || self.has_display_alias {
            return false;
        }
        if self.invis_active() && (self.has_default_invis || self.has_invis_alias) {
            return false;
        }
        table.property_name_presence(self.display_sym) == DefinitelyAbsent
            && table.property_name_presence(self.category_sym) == DefinitelyAbsent
            && (!self.invis_active()
                || table.property_name_presence(self.invisible_sym) == DefinitelyAbsent)
    }

    /// True when an overlay-free buffer cannot produce `display` or active
    /// `invisible` anywhere under `textget`.
    fn buffer_has_no_display_or_invis(&self, buf: &Buffer) -> bool {
        use neovm_value::value::text_props::PropertyNamePresence::DefinitelyAbsent;
        if !buf.overlays().is_empty() {
            return false;
        }
        if self.has_default_display || self.has_display_alias {
            return false;
        }
        if self.invis_active() && (self.has_default_invis || self.has_invis_alias) {
            return false;
        }
        buf.text_props_property_name_presence(self.display_sym) == DefinitelyAbsent
            && buf.text_props_property_name_presence(self.category_sym) == DefinitelyAbsent
            && (!self.invis_active()
                || buf.text_props_property_name_presence(self.invisible_sym) == DefinitelyAbsent)
    }

    /// True when one interval plist cannot produce `display` or active
    /// `invisible` under `textget`.  Any `category` entry falls back to full
    /// `textget`.
    fn plist_has_no_display_or_invis(&self, plist: Option<BorrowedIntervalPlist<'_>>) -> bool {
        if self.has_default_display || self.has_display_alias {
            return false;
        }
        if self.invis_active() && (self.has_default_invis || self.has_invis_alias) {
            return false;
        }
        let Some(pl) = plist else {
            return true;
        };
        for (key, val) in pl.entries() {
            let Some(val) = val else {
                break;
            };
            if eq_value(&key, &self.category_sym) {
                return false;
            }
            if eq_value(&key, &self.display_sym) && !val.is_nil() {
                return false;
            }
            if self.invis_active() && eq_value(&key, &self.invisible_sym) && !val.is_nil() {
                return false;
            }
        }
        true
    }

    /// True when one interval plist cannot produce active `invisible` under
    /// `textget`.  Any `category` entry falls back to full `textget`.
    fn plist_has_no_invis(&self, plist: Option<BorrowedIntervalPlist<'_>>) -> bool {
        if !self.invis_active() {
            return true;
        }
        if self.has_default_invis || self.has_invis_alias {
            return false;
        }
        let Some(pl) = plist else {
            return true;
        };
        for (key, val) in pl.entries() {
            let Some(val) = val else {
                break;
            };
            if eq_value(&key, &self.category_sym) {
                return false;
            }
            if eq_value(&key, &self.invisible_sym) && !val.is_nil() {
                return false;
            }
        }
        true
    }
}

/// The one display-aware region scanner.
///
/// Scans the buffer's byte range `[from, to)` honoring the `display` text
/// property / overlay at each position, and returns the region's extent in
/// logical pixels.  Every element is measured the way GNU's display iterator
/// measures it:
///
///   * a `(space :align-to N)` / `(space :width N)` spec contributes its real
///     column width (GNU resolves these through `calc_pixel_width_or_height`),
///     instead of being counted as a single character column;
///   * an image spec contributes its own pixel advance and its own baseline
///     split, resolved through the same image catalog redisplay uses
///     (`produce_image_glyph`, src/xdisp.c:32384-32520);
///   * plain text, tabs and newlines contribute one cell column each, exactly
///     as before.
///
/// `apply_trim` requests the GNU `TO == t` trailing-blank-line trimming,
/// applied to the *byte* range before scanning.
///
/// `cell` is the frame's character cell (see [`TextCellPixels`]) and `frame` is
/// the frame the region is measured for: image specs are resolved against it
/// and a terminal frame displays no image at all (GNU `valid_image_p` is false
/// without a window system).  `char_width` selects the per-char column
/// Compute pixel/cell metrics over `range` using GNU display-width column accounting.
///
/// `range` carries GNU's FROM together with the start of FROM's display line,
/// which is where the walk begins and what the returned width subtracts (see
/// [`MeasuredRange`]).  `edge` is GNU's one row edge and what the window does
/// at it; `y_limit` is GNU's Y-LIMIT in PIXELS, and it both stops the walk and
/// clamps the returned height.
#[allow(clippy::too_many_arguments)] // measurement bounds and display policy are independent inputs
/// Pixels of buffer `line-spacing`, matching GNU `init_iterator`
/// (`src/xdisp.c:3336-3363`): a fixnum is pixels, a float is a ratio of the
/// frame line height, and a cons is an above/below pair of the same kind.
fn extra_line_spacing_px(val: &Value, base_line_height: f32) -> f32 {
    let base = base_line_height.max(1.0) as f64;
    if let Some(n) = val.as_fixnum() {
        return if (0..=i32::MAX as i64).contains(&n) {
            n as f32
        } else {
            0.0
        };
    }
    if let Some(f) = val.as_float() {
        return if f.is_finite() && f >= 0.0 {
            (f * base) as f32
        } else {
            0.0
        };
    }
    if val.is_cons() {
        let above = val.cons_car();
        let below = val.cons_cdr();
        if let (Some(a), Some(b)) = (above.as_fixnum(), below.as_fixnum())
            && (0..=i32::MAX as i64).contains(&a)
            && (0..=i32::MAX as i64).contains(&b)
        {
            return a.saturating_add(b) as f32;
        }
        if let (Some(a), Some(b)) = (above.as_float(), below.as_float())
            && a.is_finite()
            && b.is_finite()
            && a >= 0.0
            && b >= 0.0
        {
            return ((a + b) * base) as f32;
        }
    }
    0.0
}

/// Select the active display table for `(window, buffer)` matching GNU
/// `window_display_table` (`src/window.c:2470-2487`):
/// `window-display-table` -> `buffer-display-table` -> `standard-display-table`.
fn active_window_display_table(
    eval: &neovm_eval::emacs_core::eval::Context,
    window: crate::window::WindowId,
    buffer_id: BufferId,
) -> Option<neovm_value::chartab::DisplayTable> {
    let buffer = eval.edit.buffers.get(buffer_id);
    let vars = eval.variables();
    neovm_value::chartab::DisplayTable::select(
        Some(eval.frame_manager().window_display_table(window)),
        vars.value_in_buffer_by_name(buffer, "buffer-display-table"),
        vars.value_in_buffer_by_name(buffer, "standard-display-table"),
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn region_text_metrics_with_display(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    frame: FrameId,
    window: crate::window::WindowId,
    buffer_id: BufferId,
    range: MeasuredRange,
    apply_trim: bool,
    cell: TextCellPixels,
    edge: Option<RowEdge>,
    rewind_edge: Option<RowEdge>,
    explicit_x_limit: bool,
    y_limit: Option<f32>,
) -> Result<RegionTextMetrics, Flow> {
    use crate::emacs_core::display_when::DisplayWhenContextExt;

    if eval.edit.buffers.get(buffer_id).is_none() {
        return Ok(RegionTextMetrics::EMPTY);
    }

    eval.with_display_buffer_current(buffer_id, |eval| -> Result<RegionTextMetrics, Flow> {
        let Some(buf) = eval.edit.buffers.get(buffer_id) else {
            return Ok(RegionTextMetrics::EMPTY);
        };
        // The GNU `TO == t` semantics measure through the line ending the last
        // non-empty line, not through trailing blank lines.  We reuse the existing
        // byte-level trimmer to find the trimmed end, then scan with display props.
        // GNU computes it before `start_display`, so before any hook runs.
        let scan_end = if apply_trim {
            let mut bytes = Vec::new();
            buf.copy_emacs_byte_range_to(EmacsByteRange::new(range.from, range.to), &mut bytes);
            let trimmed_len = trim_window_text_to_non_empty_line_end(&bytes).len();
            EmacsBytePos::new(range.from.get() + trimmed_len)
        } else {
            range.to
        };

        let (Some(starts), Some(to)) = (
            AnchoredPositions::capture(eval, buffer_id, [range.line_start, range.from]),
            AnchoredPositions::capture(eval, buffer_id, [scan_end.max(range.from)]),
        ) else {
            return Ok(RegionTextMetrics::EMPTY);
        };
        let (mut fontification, visit) =
            MeasureFontification::begin(eval, window, buffer_id, range.from)?;
        let range = match visit {
            StopVisit::Quiet => range,
            StopVisit::RanLisp => {
                let (Some([line_start, from]), Some([to])) =
                    (starts.resolve(eval), to.resolve(eval))
                else {
                    return Ok(RegionTextMetrics::EMPTY);
                };
                MeasuredRange {
                    line_start,
                    from,
                    to,
                }
            }
        };
        let scan_end = match visit {
            StopVisit::Quiet => scan_end,
            StopVisit::RanLisp => range.to,
        };
        let Some(buf) = eval.edit.buffers.get(buffer_id) else {
            return Ok(RegionTextMetrics::EMPTY);
        };

        // GNU's `FETCH_BYTE (start_bpos) == '\n'`: a newline at FROM takes no place
        // on display, so the walk pretends to start at the next line's origin.
        let origin_is_newline = buf.emacs_byte_at_pos(range.from) == Some(b'\n');
        // GNU `window_text_pixel_size` (`src/xdisp.c:11867-11912`) rewinds via
        // `move_it_vertically_backward (&it, 0)` + `move_it_by_lines (&it, nlines)`
        // (`src/xdisp.c:11268-11347, 11511-11528`).  When `FROM` is at `BEGV` or
        // mid-line (not immediately after a buffer `\n`), newline-bearing
        // overlay strings and display strings at `FROM` are consumed in that
        // rewound prefix and `it.current_x` is reset to 0 (`src/xdisp.c:11868`);
        // after a buffer `\n`, `move_it_by_lines` lands at `FROM` before entering
        // them.
        let accessible_start = buf.accessible_emacs_byte_region().start();
        let origin_not_after_buffer_newline = range.from <= accessible_start
            || buf.emacs_byte_at_pos(EmacsBytePos::new(range.from.get() - 1)) != Some(b'\n');
        let mut prop_env = MeasurePropEnv::read(eval, buffer_id);
        let spacing_base = cell.height.max(1.0);
        let spacing_value = eval
            .edit
            .buffers
            .get(buffer_id)
            .and_then(|buf| buf.buffer_local_value("line-spacing"))
            .unwrap_or(Value::NIL);
        let display_table = active_window_display_table(eval, window, buffer_id);
        // Mirror GNU `init_iterator` (`src/xdisp.c`): `it->dp` is resolved once
        // from `window_display_table(w)` at iterator setup and never re-queried
        // mid-scan when `display` `when` forms run (though in-place `aset`
        // mutations to the active table remain visible).  Root the captured
        // char-table on `specpdl` so a `when` form that clears
        // `buffer-display-table` and triggers GC cannot collect it under us.
        let display_table_root_scope = display_table.map(|dt| {
            let scope = eval.save_specpdl_roots();
            let val = dt.value();
            if val.is_heap_object() {
                eval.push_specpdl_root(val);
            }
            scope
        });
        let scan_outcome = (|| -> Result<RegionTextMetrics, Flow> {
            let mut state = ScanState::new(
                cell,
                display_table,
                edge,
                rewind_edge,
                explicit_x_limit,
                y_limit,
                range.from,
                origin_is_newline,
                extra_line_spacing_px(&spacing_value, spacing_base),
            );

            // GNU rewinds to the beginning of FROM's display line and walks forward to
            // FROM, so the prefix is walked even when the measured range is empty:
            // FROM == TO still reports the row FROM sits on.
            let mut scan = range.line_start.get().min(range.from.get());
            let mut end = scan_end.get().max(range.from.get());
            // Byte horizon up to which an overlay-free buffer has no `display` /
            // `invisible` (nor `category` / alias / default fallback), turning
            // plain or font-lock-only spans into O(1) / O(intervals) scans instead
            // of per-character property lookups.
            let mut next_prop_check_byte = eval
                .edit
                .buffers
                .get(buffer_id)
                .filter(|buf| prop_env.buffer_has_no_display_or_invis(buf))
                .map_or(0usize, |_| end);
            let mut from_rewind = FromRewindState::None;
            // Set when a non-string replacing display spec followed by a TTY fringe
            // (`((space ...) (left-fringe ...))`) already processed overlay strings
            // anchored at `run_end` before delivering its stretch, so the loop's
            // next iteration at `run_end` (or trailing `end`) skips re-processing
            // those same overlay strings.
            let mut skip_overlay_strings_at_byte: Option<usize> = None;
            while scan < end {
                if from_rewind == FromRewindState::None && state.y_limit_reached() {
                    break;
                }

                // GNU handles `fontified` first at a stop, so the properties
                // read below are the ones the hook left.
                if fontification.is_due(EmacsBytePos::new(scan)) {
                    let here = EmacsBytePos::new(scan);
                    let Some(anchor) = AnchoredPositions::capture(eval, buffer_id, [here]) else {
                        break;
                    };
                    match fontification.visit(eval, here)? {
                        StopVisit::Quiet => {}
                        StopVisit::RanLisp => {
                            let (Some([moved]), Some([moved_end])) =
                                (anchor.resolve(eval), to.resolve(eval))
                            else {
                                break;
                            };
                            scan = moved.get();
                            end = moved_end.get();
                            prop_env.refresh(eval, buffer_id);
                            next_prop_check_byte = 0;
                            if scan >= end {
                                break;
                            }
                        }
                    }
                }

                if scan > range.from.get() {
                    if from_rewind != FromRewindState::None {
                        state.reset_after_from_rewind(true);
                        from_rewind = FromRewindState::None;
                    } else if state.before_origin() {
                        state.reach_origin();
                    }
                }

                // Fast path when `scan` lies inside a verified propertyless /
                // non-display / non-invisible interval of an overlay-free buffer.
                if from_rewind == FromRewindState::None && scan < next_prop_check_byte {
                    if state.before_origin() && scan >= range.from.get() {
                        state.reach_origin();
                    }
                    if state.has_active_min_width() {
                        state.flush_min_width(eval, frame);
                    }
                    let Some(buf) = eval.edit.buffers.get(buffer_id) else {
                        break;
                    };
                    let scan_pos = EmacsBytePos::new(scan);
                    let multibyte = buf.get_multibyte();
                    let Some(code) = buf.char_code_after_emacs_byte_pos(scan_pos) else {
                        break;
                    };
                    let char_len = buf
                        .char_after_emacs_byte_len(scan_pos)
                        .map(|len| len.get().max(1))
                        .unwrap_or(1);
                    state.push_char(code, multibyte);
                    scan += char_len;
                    continue;
                }

                // Advance `next_prop_check_byte` across the whole buffer or current
                // interval when the buffer is overlay-free and `textget` is proven
                // plain for `display` and active `invisible`.
                if from_rewind == FromRewindState::None
                    && let Some(buf) = eval.edit.buffers.get(buffer_id)
                    && buf.overlays().is_empty()
                {
                    let run_end_byte = if prop_env.buffer_has_no_display_or_invis(buf) {
                        end
                    } else {
                        let charpos0 =
                            buf.emacs_byte_pos_to_char_pos_clamped(EmacsBytePos::new(scan));
                        let plain_end =
                            buf.with_interval_plist_run_at_char_pos(charpos0, |plist, _, end| {
                                prop_env.plist_has_no_display_or_invis(plist).then_some(end)
                            });
                        if let Some(end) = plain_end {
                            buf.char_pos_to_emacs_byte_pos_clamped(end).get()
                        } else {
                            0
                        }
                    };
                    if run_end_byte > scan {
                        next_prop_check_byte = run_end_byte;
                        if state.before_origin() && scan >= range.from.get() {
                            state.reach_origin();
                        }
                        if state.has_active_min_width() {
                            state.flush_min_width(eval, frame);
                        }
                        let Some(buf) = eval.edit.buffers.get(buffer_id) else {
                            break;
                        };
                        let scan_pos = EmacsBytePos::new(scan);
                        let multibyte = buf.get_multibyte();
                        let Some(code) = buf.char_code_after_emacs_byte_pos(scan_pos) else {
                            break;
                        };
                        let char_len = buf
                            .char_after_emacs_byte_len(scan_pos)
                            .map(|len| len.get().max(1))
                            .unwrap_or(1);
                        state.push_char(code, multibyte);
                        scan += char_len;
                        continue;
                    }
                }

                let at_origin_rewind = scan == range.from.get() && origin_not_after_buffer_newline;
                let midline_prefix = range.from > range.line_start;

                // When `FROM` is at `line_start` (or immediately after a buffer `\n`),
                // `origin_x` is 0 so single-line overlay strings and `:align-to` specs
                // at `FROM` see their real column from 0.  When `FROM > line_start`
                // (mid-line), keep `before_origin` active across single-line overlay
                // strings at `FROM` so GNU's `move_it_to(&it, start)` folds them into
                // `start_x`.
                if state.before_origin()
                    && scan == range.from.get()
                    && (!at_origin_rewind || !midline_prefix)
                {
                    state.reach_origin();
                }

                // GNU `handle_stop` (`src/xdisp.c:4250-4293`) runs `it_props[]`
                // (`handle_display_prop` BEFORE `handle_invisible_prop`) before
                // loading overlay strings (`get_overlay_strings_1`):
                // - A TTY `(left-fringe ...)` / `(right-fringe ...)` spec advances
                //   `*position` directly to `run_end` without `push_it`
                //   (`src/xdisp.c:6387-6402`), so overlay strings anchored at
                //   `scan` are skipped.  If an earlier non-string spec in the same
                //   list/vector (such as `(space ...)` or `((margin ...) (space ...))`)
                //   already pushed a stretch, `get_overlay_strings_1` loads overlay
                //   strings at `run_end` before the stretch is delivered.
                // - Any other replacing `display` spec pushes its element and
                //   resets `*position = scan`, so overlay strings at `scan` still
                //   run first; if those overlay strings evaluate Lisp `when`, GNU
                //   recomputes `it_props[]` (`HANDLED_RECOMPUTE_PROPS`,
                //   `src/xdisp.c:4291`).
                // - A non-replacing or `(when nil ...)` spec falls through to
                //   `invisible` at the same position (observing any
                //   `default-text-properties` / `buffer-invisibility-spec`
                //   mutations made by its `when` form).
                let (mut display_run, display_ran_lisp) =
                    display_element_run(eval, frame, buffer_id, scan, &mut prop_env, end)?;
                if display_ran_lisp {
                    next_prop_check_byte = 0;
                }

                if let DisplayRunResolution::Replaced(resolved, run_end) = display_run
                    && run_end > scan
                    && resolved.tty_fringe_direct_advance
                {
                    state.flush_min_width(eval, frame);
                    let run_end = run_end.min(end);
                    if resolved.element == DisplayElement::Consumed {
                        state.last_code = None;
                        scan = run_end;
                        continue;
                    }
                    if state.before_origin() && scan >= range.from.get() {
                        state.reach_origin();
                    }
                    if skip_overlay_strings_at_byte != Some(run_end) {
                        if process_overlay_strings_at(
                            eval,
                            frame,
                            buffer_id,
                            run_end,
                            &mut prop_env,
                            at_origin_rewind,
                            &mut from_rewind,
                            &mut state,
                        )? {
                            next_prop_check_byte = 0;
                        }
                        skip_overlay_strings_at_byte = Some(run_end);
                        if from_rewind == FromRewindState::None && state.y_limit_reached() {
                            break;
                        }
                    }
                    state.push_display_element(eval, frame, buffer_id, resolved.element, &prop_env);
                    scan = run_end;
                    continue;
                }

                // GNU's display iterator processes overlay strings anchored at a
                // position *before* the buffer character (or pushed display
                // element) there (see `load_overlay_strings`/`get_overlay_strings`
                // in xdisp.c).  Root any resolved `DisplayElement::Text` across the
                // overlay walk in case an overlay string evaluates Lisp.
                let ov_ran_lisp = if skip_overlay_strings_at_byte == Some(scan) {
                    false
                } else {
                    let text_root_scope = if let DisplayRunResolution::Replaced(
                        ResolvedDisplay {
                            element: DisplayElement::Text(text_val),
                            ..
                        },
                        _,
                    ) = display_run
                        && text_val.is_heap_object()
                        && eval
                            .edit
                            .buffers
                            .get(buffer_id)
                            .is_some_and(|b| !b.overlays().is_empty())
                    {
                        let scope = eval.save_specpdl_roots();
                        eval.push_specpdl_root(text_val);
                        Some(scope)
                    } else {
                        None
                    };
                    let ov_res = process_overlay_strings_at(
                        eval,
                        frame,
                        buffer_id,
                        scan,
                        &mut prop_env,
                        at_origin_rewind,
                        &mut from_rewind,
                        &mut state,
                    );
                    if let Some(scope) = text_root_scope {
                        eval.restore_specpdl_roots(scope);
                    }
                    ov_res?
                };
                if ov_ran_lisp {
                    next_prop_check_byte = 0;
                }
                if from_rewind == FromRewindState::None && state.y_limit_reached() {
                    break;
                }

                if state.before_origin()
                    && scan == range.from.get()
                    && from_rewind == FromRewindState::None
                {
                    state.reach_origin();
                }

                // Mirror GNU `HANDLED_RECOMPUTE_PROPS` (`src/xdisp.c:4291`): if an
                // overlay string at `scan` evaluated Lisp, re-resolve `display` at
                // `scan` in case the overlay's `when` mutated buffer properties.
                if ov_ran_lisp {
                    let (recomputed, recomputed_ran_lisp) =
                        display_element_run(eval, frame, buffer_id, scan, &mut prop_env, end)?;
                    if recomputed_ran_lisp {
                        next_prop_check_byte = 0;
                    }
                    display_run = recomputed;
                }

                let incoming_min_width = match display_run {
                    DisplayRunResolution::Replaced(resolved, run_end) if run_end > scan => {
                        state.flush_min_width(eval, frame);
                        if at_origin_rewind {
                            let is_text = matches!(resolved.element, DisplayElement::Text(_));
                            if is_text {
                                state.start_rewind_probe();
                            }
                            let breaks_before = state.rewind_break_count();
                            state.push_display_element(
                                eval,
                                frame,
                                buffer_id,
                                resolved.element,
                                &prop_env,
                            );
                            let broke = is_text && state.rewind_break_count() > breaks_before;
                            let glyphs_after = state.rewind_glyphs_after_last_break();
                            state.stop_rewind_probe();
                            if broke {
                                if !glyphs_after {
                                    state.reset_after_from_rewind(false);
                                    from_rewind = FromRewindState::None;
                                } else {
                                    from_rewind = FromRewindState::MidDisplayString;
                                }
                            }
                        } else {
                            state.push_display_element(
                                eval,
                                frame,
                                buffer_id,
                                resolved.element,
                                &prop_env,
                            );
                        }
                        scan = run_end.min(end);
                        continue;
                    }
                    DisplayRunResolution::MinWidth(spec) => Some(spec),
                    DisplayRunResolution::None | DisplayRunResolution::Replaced(..) => None,
                };

                // GNU's display iterator elides an `invisible` run
                // (`handle_invisible_prop`, xdisp.c): the covered characters take no
                // columns, and a spec element `(PROP . t)` shows one ellipsis glyph
                // instead.  `org-string-width` depends on this -- a bracketed link's
                // destination is hidden, so a clocktable cell measures the visible
                // description rather than the raw markup -- and so do outlines and
                // folded blocks.
                let invisible_run = if !prop_env.invis_active() {
                    None
                } else {
                    eval.edit.buffers.get(buffer_id).and_then(|buf| {
                        invisible_measure_run(
                            eval,
                            buf,
                            scan,
                            &prop_env.invisible_sym,
                            prop_env.invis_spec,
                            end,
                        )
                    })
                };
                if let Some((invisibility, run_end)) = invisible_run
                    && run_end > scan
                {
                    if from_rewind == FromRewindState::None {
                        if state.before_origin() && scan >= range.from.get() {
                            state.reach_origin();
                        }
                        if invisibility.shows_ellipsis() {
                            state.push_ellipsis();
                        }
                    }
                    state.last_code = None;
                    scan = run_end;
                    continue;
                }

                if from_rewind == FromRewindState::MidOverlayString {
                    // GNU `move_it_by_lines` -> `move_it_to(FROM + 0)` exits
                    // overlay strings and stops at `GET_FROM_BUFFER` at `FROM`,
                    // resetting `it.current_x = 0` (`src/xdisp.c:11526, 11868`).
                    state.reset_after_from_rewind(true);
                    from_rewind = FromRewindState::None;
                }

                state.transition_min_width(eval, frame, incoming_min_width);
                let Some(buf) = eval.edit.buffers.get(buffer_id) else {
                    break;
                };
                let scan_pos = EmacsBytePos::new(scan);
                let multibyte = buf.get_multibyte();
                let Some(code) = buf.char_code_after_emacs_byte_pos(scan_pos) else {
                    break;
                };
                let char_len = buf
                    .char_after_emacs_byte_len(scan_pos)
                    .map(|len| len.get().max(1))
                    .unwrap_or(1);

                state.push_char(code, multibyte);
                scan += char_len;
            }

            // The overlay strings anchored at the scan end (`point-max`) are appended
            // after the last buffer char: the *before-string* of an overlay STARTING at
            // `end` (e.g. the zero-length `vertico--candidates-ov` whose before-string
            // holds the whole candidate list — see vertico.el
            // `(make-overlay (point-max) (point-max) ...)` + `'before-string`), and the
            // *after-string* of an overlay ENDING at `end`.  GNU's display iterator
            // reaches `point-max` and runs `handle_stop` -> `get_overlay_strings` there,
            // laying out both kinds before stopping, so we must too.  The main loop only
            // visits positions `scan < end`, so `end` itself is processed exactly once
            // here with the same full `before = true` collection used in the loop body.
            if !state.y_limit_reached() && fontification.is_due(EmacsBytePos::new(end)) {
                // The iterator loads the element at TO before it stops there.
                if fontification.visit(eval, EmacsBytePos::new(end))? == StopVisit::RanLisp {
                    let Some([moved]) = to.resolve(eval) else {
                        return Ok(RegionTextMetrics::EMPTY);
                    };
                    end = moved.get();
                    prop_env.refresh(eval, buffer_id);
                }
            }
            if !state.y_limit_reached() && skip_overlay_strings_at_byte != Some(end) {
                let at_end_origin_rewind =
                    end == range.from.get() && origin_not_after_buffer_newline;
                if at_end_origin_rewind && state.before_origin() && range.from == range.line_start {
                    state.reach_origin();
                }
                process_overlay_strings_at(
                    eval,
                    frame,
                    buffer_id,
                    end,
                    &mut prop_env,
                    at_end_origin_rewind,
                    &mut from_rewind,
                    &mut state,
                )?;
            }

            // A range that ends where it starts never entered the loop, and one whose
            // last byte is the origin's own character left the origin unreached; both
            // still measure FROM's display line, one of GNU's rewound positions.
            if from_rewind != FromRewindState::None {
                state.reset_after_from_rewind(true);
            } else if state.before_origin() {
                state.reach_origin();
                // GNU `move_it_to` (`src/xdisp.c:11936`) on a non-truncating window
                // wraps past `last_visible_x` before stopping at `end == start`,
                // clearing `start_x = 0` (`(4 . 1)` on `"abcdefghij" FROM=5..6 TO=FROM X-LIMIT=4`),
                // while `truncate-lines = t` stays on row 0 (`(0 . 1)` / `(-1 . 1)`).
                if !origin_is_newline
                    && state
                        .wrapping_edge()
                        .is_some_and(|edge| state.line_width() >= edge)
                {
                    state.crossed_display_line = true;
                }
            }

            if to.last_is_past_buffer_end(eval) {
                state.walk_end = WalkEnd::BufferEnd;
            }
            Ok(state.finish())
        })();
        if let Some(scope) = display_table_root_scope {
            eval.restore_specpdl_roots(scope);
        }
        scan_outcome
    })?
}

/// Lightweight lockstep tracker for GNU's `FROM`-rewind line-break check
/// (`move_it_by_lines (&it, 0)`, `src/xdisp.c:11268-11347, 11867-11868`)
/// during an `at_origin_rewind` overlay-string or `display`-string walk once
/// `ScanState` has passed `reach_origin()` (so its live measurement edge is
/// `measure_edge` and `y_limit` is active).
///
/// Tracks hard newlines and soft-wraps against `rewind_edge` (`body_edge`) in
/// the same single pass as `ScanState` (so Lisp `display`/`when` specs inside
/// the string are evaluated at most once), ignoring `measure_edge` and
/// `y_limit_stop`.
#[derive(Clone, Copy, Debug)]
struct RewindBreakProbe {
    edge: Option<RowEdge>,
    line_x: f32,
    truncated: bool,
    breaks: u64,
    glyphs_after_last_break: bool,
}

impl RewindBreakProbe {
    fn new(edge: Option<RowEdge>, initial_line_x: f32) -> Self {
        Self {
            edge,
            line_x: initial_line_x.max(0.0),
            truncated: false,
            breaks: 0,
            glyphs_after_last_break: false,
        }
    }

    fn wrapping_edge(&self) -> Option<f32> {
        self.edge
            .filter(|edge| !edge.wrap.truncates())
            .map(|edge| edge.x)
    }

    fn truncating_edge(&self) -> Option<f32> {
        self.edge
            .filter(|edge| edge.wrap.truncates())
            .map(|edge| edge.x)
    }

    fn reset_line(&mut self) {
        self.line_x = 0.0;
        self.truncated = false;
        self.glyphs_after_last_break = false;
    }

    fn newline(&mut self) {
        self.breaks += 1;
        self.reset_line();
    }

    fn note_margin_baseline(&mut self) {
        self.glyphs_after_last_break = true;
    }

    fn push_pixels(&mut self, advance: f32) {
        if self.truncated {
            return;
        }
        let advance = advance.max(0.0);
        if let Some(limit) = self.truncating_edge() {
            let room = (limit - self.line_x).max(0.0);
            if room <= 0.0 {
                self.truncated = true;
                return;
            }
            if advance > room {
                self.line_x = limit;
                self.glyphs_after_last_break = true;
                self.truncated = true;
                return;
            }
        }
        if let Some(wrap_at) = self.wrapping_edge()
            && self.line_x + advance > wrap_at
            && self.line_x > 0.0
        {
            self.breaks += 1;
            self.line_x = 0.0;
        }
        self.line_x += advance;
        self.glyphs_after_last_break = true;
        if let Some(limit) = self.truncating_edge()
            && self.line_x >= limit
        {
            self.truncated = true;
        }
    }

    fn advance_columns(&mut self, columns: f32, cell_width: f32) {
        if self.truncated {
            return;
        }
        if let Some(limit) = self.truncating_edge() {
            let room = (limit - self.line_x).max(0.0);
            if columns * cell_width > room {
                self.line_x = limit;
                self.glyphs_after_last_break = true;
                self.truncated = true;
                return;
            }
        }
        let mut remaining = columns;
        while remaining > 0.0 {
            match self.wrapping_edge() {
                Some(wrap_at) if wrap_at > 0.0 => {
                    if self.line_x >= wrap_at {
                        self.breaks += 1;
                        self.line_x = 0.0;
                    }
                    let available = wrap_at - self.line_x;
                    let advanced = (available / cell_width).min(remaining);
                    if advanced <= 0.0 {
                        break;
                    }
                    self.line_x += advanced * cell_width;
                    self.glyphs_after_last_break = true;
                    remaining -= advanced;
                    if remaining > 0.0 {
                        self.breaks += 1;
                        self.line_x = 0.0;
                    }
                }
                _ => {
                    self.line_x += remaining * cell_width;
                    self.glyphs_after_last_break = true;
                    remaining = 0.0;
                }
            }
            if let Some(limit) = self.truncating_edge()
                && self.line_x >= limit
            {
                self.truncated = true;
                break;
            }
        }
    }

    fn align_to_cells(&mut self, target: usize, cell_width: f32) {
        let cols = (self.line_x / cell_width).round().max(0.0) as usize;
        let advance = target.saturating_sub(cols);
        self.advance_columns(advance as f32, cell_width);
    }

    fn align_to_pixels(&mut self, target: f32) {
        let advance = (target - self.line_x).max(0.0);
        self.push_pixels(advance);
    }

    fn push_tab(&mut self, cell_width: f32) {
        if self.truncated {
            return;
        }
        let tab_width = 8.0 * cell_width;
        let next_tab_x = (1.0 + (self.line_x / tab_width).floor()) * tab_width;
        let advance = (next_tab_x - self.line_x).max(0.0);
        self.advance_columns((advance / cell_width).round(), cell_width);
    }
}

/// Mutable accounting state shared between the buffer-text scan and the
/// overlay-string walk in [`region_text_metrics_with_display`].  Tracks the
/// running column on the current line, the widest line seen, the line count,
/// and the row-edge / `y_limit` caps, so overlay strings contribute their
/// columns and embedded newlines exactly like buffer text.
struct ScanState {
    cell: TextCellPixels,
    /// Active GNU display table (`window-display-table` ->
    /// `buffer-display-table` -> `standard-display-table`) for this walk.
    display_table: Option<neovm_value::chartab::DisplayTable>,
    /// GNU's post-rewind measurement row edge (`it.last_visible_x = max_x`,
    /// `src/xdisp.c:11922-11924`, or window body width when `X-LIMIT` is nil).
    /// `None` means an unbounded row, which only `buffer-text-pixel-size`
    /// reaches when the window has no geometry at all.
    measure_edge: Option<RowEdge>,
    /// GNU's `FROM`-rewind row edge: the window's body width installed by
    /// `start_display` -> `init_iterator` (`src/xdisp.c:3507-3518, 11812`)
    /// before `move_it_by_lines (&it, 0)` + `move_it_to (&it, start)`.
    rewind_edge: Option<RowEdge>,
    /// True when the caller supplied a non-nil `X-LIMIT` (GNU `!NILP (x_limit)`,
    /// `src/xdisp.c:11985-11990`), which is the only case where GNU clamps
    /// `widest` to `max_x` before subtracting `start_x`.
    explicit_x_limit: bool,
    /// Lockstep rewind-break probe active only during post-`reach_origin()`
    /// `at_origin_rewind` overlay/display-string walks.
    rewind_probe: Option<RewindBreakProbe>,
    /// GNU's Y-LIMIT in pixels.  It stops the walk at the first row whose
    /// pixel span contains it and clamps the returned height to it.
    y_limit: Option<f32>,
    /// The height to return once the y-limit stopped the walk: the limit
    /// itself.  `Some` means the scan is over.
    y_limit_stop: Option<f32>,
    /// GNU's `start_x`: the x of FROM inside FROM's display line.  Subtracted
    /// from the width unless the walk crossed a display-line boundary.
    origin_x: f32,
    /// Byte position of GNU's FROM, or `None` once the walk has passed it.
    /// Positions before it are FROM's display-line prefix: they build
    /// [`Self::origin_x`] and are otherwise discarded, because GNU resets the
    /// iterator's y there (`it.current_y = start_y;`, src/xdisp.c:11906) and
    /// measures from FROM's row.
    origin_pos: Option<usize>,
    /// Whether the character AT FROM is a newline (GNU's `FETCH_BYTE
    /// (start_bpos) == '\n'`).
    origin_is_newline: bool,
    /// Whether a row break happened after the walk passed FROM.  GNU drops
    /// `start_x` then (`if (it.current_y > start_y) start_x = 0;`,
    /// src/xdisp.c:12004).
    crossed_display_line: bool,
    /// Widest display line so far, in logical pixels.
    max_width: f32,
    /// Sum of the finished lines' heights, in logical pixels.
    height: f32,
    lines: usize,
    line: LineAdvance,
    /// Tallest reach above / below the baseline on the current line, as the
    /// display iterator accumulates them: from ZERO, so a row that produced no
    /// element is zero pixels tall and a row of text is one cell.  GNU reads
    /// `it.max_ascent + it.max_descent`, which starts at 0 at every row break
    /// (`it->max_ascent = it->max_descent = 0;`, src/xdisp.c:11199) and only
    /// grows as `PRODUCE_GLYPHS` runs -- seeding them with the cell's own split
    /// would make an empty row one line tall where GNU reports none.
    line_ascent: f32,
    line_descent: f32,
    /// Buffer `line-spacing` in pixels. GNU adds it inside `gui_produce_glyphs`
    /// (`src/xdisp.c:34348`) once a glyph exists, including when the walk stops
    /// before the newline.
    extra_line_spacing: f32,
    last_code: Option<u32>,
    /// Monotonic count of screen-line breaks (`\n` or soft wrap) taken by this
    /// scan state, used to detect breaks inside overlay/display strings at `FROM`.
    line_breaks: u64,
    /// Whether any visible glyph/stretch/image/margin element has been emitted
    /// since the last screen-line break.  Mirrors GNU's
    /// `!IT_POS_VALID_AFTER_MOVE_P` (`IT_STRING_CHARPOS != 0`) after crossing a
    /// screen-line break inside a string at `FROM`.
    glyphs_after_last_break: bool,
    /// Active GNU `(min-width WIDTH-SPEC)` run (`it->min_width_property` /
    /// `it->min_width_start`, `src/dispextern.h:2920-2921`).
    active_min_width: Option<ActiveMeasureMinWidth>,
    walk_end: WalkEnd,
}

/// Where the walk ran out of text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WalkEnd {
    /// At GNU's TO.
    To,
    /// At ZV with TO still ahead: a hook shrank the buffer.
    BufferEnd,
}

impl ScanState {
    #[allow(clippy::too_many_arguments)]
    fn new(
        cell: TextCellPixels,
        display_table: Option<neovm_value::chartab::DisplayTable>,
        measure_edge: Option<RowEdge>,
        rewind_edge: Option<RowEdge>,
        explicit_x_limit: bool,
        y_limit: Option<f32>,
        origin: EmacsBytePos,
        origin_is_newline: bool,
        extra_line_spacing: f32,
    ) -> Self {
        let cell = TextCellPixels::new(cell.width, cell.height, cell.ascent);
        Self {
            cell,
            display_table,
            measure_edge: measure_edge.filter(|edge| edge.x.is_finite()),
            rewind_edge: rewind_edge.filter(|edge| edge.x.is_finite()),
            explicit_x_limit,
            rewind_probe: None,
            y_limit: y_limit.filter(|limit| limit.is_finite() && *limit >= 0.0),
            y_limit_stop: None,
            origin_x: 0.0,
            origin_pos: Some(origin.get()),
            origin_is_newline,
            crossed_display_line: false,
            max_width: 0.0,
            height: 0.0,
            lines: 1,
            line: LineAdvance::default(),
            line_ascent: 0.0,
            line_descent: 0.0,
            extra_line_spacing: extra_line_spacing.max(0.0),
            last_code: None,
            line_breaks: 0,
            glyphs_after_last_break: false,
            active_min_width: None,
            walk_end: WalkEnd::To,
        }
    }

    fn has_active_min_width(&self) -> bool {
        self.active_min_width.is_some()
    }

    fn transition_min_width(
        &mut self,
        eval: &neovm_eval::emacs_core::eval::Context,
        frame: FrameId,
        incoming: Option<neovm_eval::emacs_core::eval::data::display_spec::DisplayMinWidthSpec>,
    ) {
        if let Some(active) = self.active_min_width
            && incoming != Some(active.spec)
        {
            self.active_min_width = None;
            if let Some(target_px) =
                measure_min_width_target_px(eval, frame, self.cell, active.spec.width_expr())
            {
                let consumed_px = self.line_width() - active.start_x;
                let mut remaining_px = (target_px - consumed_px).trunc();
                if remaining_px > 0.0
                    && self.y_limit_stop.is_none()
                    && self.line.truncated_at.is_none()
                {
                    let is_gui = eval
                        .frame_manager()
                        .get(frame)
                        .is_some_and(|f| f.effective_window_system().is_some());
                    let emit = match self.active_edge() {
                        Some(RowEdge {
                            x,
                            wrap: LineWrap::Truncate,
                        }) => self.line_width() + remaining_px <= x,
                        Some(RowEdge {
                            x,
                            wrap: LineWrap::WindowWrap | LineWrap::WordWrap,
                        }) => {
                            if self.line_width() + remaining_px > x {
                                let gui_adjust = if is_gui { 1.0 } else { 0.0 };
                                remaining_px = (x - self.line_width() - gui_adjust).floor();
                            }
                            remaining_px >= 1.0
                        }
                        None => remaining_px >= 1.0,
                    };
                    if emit && remaining_px >= 1.0 {
                        if let Some(probe) = self.rewind_probe.as_mut() {
                            probe.push_pixels(remaining_px);
                        }
                        self.line.pixels += remaining_px;
                        self.note_text_baseline();
                        self.glyphs_after_last_break = true;
                        self.last_code = None;
                    }
                }
            }
        }
        if self.active_min_width.is_none()
            && let Some(spec) = incoming
        {
            self.active_min_width = Some(ActiveMeasureMinWidth {
                spec,
                start_x: self.line_width(),
            });
        }
    }

    fn flush_min_width(&mut self, eval: &neovm_eval::emacs_core::eval::Context, frame: FrameId) {
        self.transition_min_width(eval, frame, None);
    }

    /// The row edge currently governing wrapping/truncation: `rewind_edge`
    /// (`body_edge`) before reaching `FROM` (`src/xdisp.c:3507, 11867-11912`),
    /// switching to `measure_edge` (`explicit_x_limit.or(body_edge)`) at
    /// `reach_origin()` (`src/xdisp.c:11922-11924`).
    fn active_edge(&self) -> Option<RowEdge> {
        if self.before_origin() {
            self.rewind_edge
        } else {
            self.measure_edge
        }
    }

    fn start_rewind_probe(&mut self) {
        if !self.before_origin() {
            self.rewind_probe = Some(RewindBreakProbe::new(self.rewind_edge, self.line_width()));
        }
    }

    fn stop_rewind_probe(&mut self) {
        self.rewind_probe = None;
    }

    fn rewind_break_count(&self) -> u64 {
        self.rewind_probe
            .map_or(self.line_breaks, |probe| probe.breaks)
    }

    fn rewind_glyphs_after_last_break(&self) -> bool {
        self.rewind_probe
            .map_or(self.glyphs_after_last_break, |probe| {
                probe.glyphs_after_last_break
            })
    }

    /// Whether the walk has passed GNU's FROM yet.
    fn before_origin(&self) -> bool {
        self.origin_pos.is_some()
    }

    /// The walk reached GNU's FROM.  Everything measured so far is FROM's
    /// display-line prefix, which the returned width subtracts and which must
    /// not contribute rows or height.
    ///
    /// The prefix's baseline split is kept, as GNU keeps `it.max_ascent` /
    /// `it.max_descent` across the rewind: a range that ends where it starts
    /// (`FROM` == `TO`) still reports the row it sits on, one cell tall.
    fn reach_origin(&mut self) {
        if !self.before_origin() {
            return;
        }
        // GNU rewinds to the start of FROM's SCREEN line, so a row break that
        // is already due at FROM belongs to the prefix: without this, FROM at
        // the first position of a wrapped row reports the row the prefix had
        // just filled, and counts it in the height.  The break is taken while
        // `before_origin` still holds, so it cannot mark a crossing.
        if let Some(edge) = self.wrapping_edge()
            && self.line_width() >= edge
        {
            self.soft_wrap();
        }
        self.origin_pos = None;
        self.origin_x = self.line_width();
        self.max_width = 0.0;
        self.height = 0.0;
        self.lines = 1;
        self.last_code = None;
        self.glyphs_after_last_break = false;
        // GNU's "If FROM is on a newline, pretend that we start at the
        // beginning of the next line, because the newline takes no place on
        // display" (src/xdisp.c:11920) zeroes the iterator's x for the walk --
        // but not `start_x`, which was read from the iterator just before.
        if self.origin_is_newline {
            self.line.restart();
        }
    }

    /// Apply GNU's post-rewind reset (`window_text_pixel_size`,
    /// `src/xdisp.c:11867-11868`): discard rewound display lines and reset
    /// horizontal advance to `x = 0` (`start_x = 0`), keeping the post-break
    /// baseline split when visible glyphs were consumed after the break.
    fn reset_after_from_rewind(&mut self, keep_baseline: bool) {
        self.origin_pos = None;
        self.origin_x = 0.0;
        self.crossed_display_line = false;
        self.y_limit_stop = None;
        self.max_width = 0.0;
        self.height = 0.0;
        self.lines = 1;
        self.line.restart();
        self.last_code = None;
        self.glyphs_after_last_break = false;
        if let Some(probe) = self.rewind_probe.as_mut() {
            probe.reset_line();
        }
        if !keep_baseline {
            self.line_ascent = 0.0;
            self.line_descent = 0.0;
        }
    }

    /// True once the y-limit stopped the walk; the caller stops scanning.
    fn y_limit_reached(&self) -> bool {
        self.y_limit_stop.is_some()
    }

    fn line_width(&self) -> f32 {
        self.line.width(self.cell.width)
    }

    /// The running row's width in whole text columns, for `(space :align-to N)`
    /// (an absolute target column).  A row carrying an image has no exact
    /// column count; the nearest one keeps the target monotonic.
    fn line_columns(&self) -> usize {
        (self.line_width() / self.cell.width).round().max(0.0) as usize
    }

    fn line_height(&self) -> f32 {
        let body = self.line_ascent + self.line_descent;
        // Spacing is part of a produced glyph (`src/xdisp.c:34348`), not of a
        // row the walk never entered.
        if body > 0.0 {
            body + self.extra_line_spacing
        } else {
            0.0
        }
    }

    /// Whether the current line has reached the row edge, in which case no
    /// further element is produced on it (`MOVE_LINE_TRUNCATED`).
    fn line_at_limit(&self) -> bool {
        self.line.truncated_at.is_some()
            || self
                .active_edge()
                .is_some_and(|edge| edge.wrap.truncates() && self.line_width() >= edge.x)
    }

    /// How much room is left on a truncating row before the edge.
    fn room_to_limit(&self) -> Option<f32> {
        self.active_edge()
            .filter(|edge| edge.wrap.truncates())
            .map(|edge| (edge.x - self.line_width()).max(0.0))
    }

    /// End the row at the edge, as GNU's `MOVE_LINE_TRUNCATED` does.
    fn truncate_at_limit(&mut self) {
        self.line.truncated_at = self.active_edge().map(|edge| edge.x);
    }

    /// One ellipsis glyph for an ellipsis-bearing invisible run.  GNU shows a
    /// single ellipsis for the whole run (`handle_invisible_prop`), and the
    /// display table's default ellipsis is "...", three text cells.
    fn push_ellipsis(&mut self) {
        self.advance_columns(3.0);
    }

    /// Place a `display` spec's element on the current line, each in its own
    /// unit: a stretch counts text cells (so a long line stays exact), an
    /// image counts its own pixels, a display string emits its visible
    /// characters into this row state without re-entering replacing `display`
    /// properties, a glyph-producing margin spec folds the text baseline with
    /// zero inline advance, and a consumed spec (fringe bitmap or empty/hidden
    /// margin spec) advances neither width nor baseline height.
    fn push_display_element(
        &mut self,
        eval: &neovm_eval::emacs_core::eval::Context,
        frame: FrameId,
        buffer_id: BufferId,
        element: DisplayElement,
        prop_env: &MeasurePropEnv,
    ) {
        match element {
            DisplayElement::StretchCells {
                columns,
                ascent,
                descent,
            } => {
                if let Some(probe) = self.rewind_probe.as_mut() {
                    probe.advance_columns(columns, self.cell.width);
                }
                self.advance_stretch_columns_no_probe(columns, ascent, descent);
                if self.y_limit_stop.is_none() {
                    self.last_code = None;
                }
            }
            DisplayElement::AlignToCells {
                target,
                ascent,
                descent,
            } => {
                if let Some(probe) = self.rewind_probe.as_mut() {
                    probe.align_to_cells(target, self.cell.width);
                }
                if self.y_limit_stop.is_none() {
                    let advance = target.saturating_sub(self.line_columns());
                    self.advance_stretch_columns_no_probe(advance as f32, ascent, descent);
                    self.last_code = None;
                }
            }
            DisplayElement::StretchPixels(extent) => {
                if let Some(probe) = self.rewind_probe.as_mut() {
                    probe.push_pixels(extent.advance);
                }
                self.push_stretch_element_no_probe(extent);
                if self.y_limit_stop.is_none() {
                    self.last_code = None;
                }
            }
            DisplayElement::Pixels(extent) => {
                self.push_element(extent);
                if self.y_limit_stop.is_none() {
                    self.last_code = None;
                }
            }
            DisplayElement::AlignToPixels {
                target,
                ascent,
                descent,
            } => {
                if let Some(probe) = self.rewind_probe.as_mut() {
                    probe.align_to_pixels(target);
                }
                if self.y_limit_stop.is_none() {
                    let origin = self.line_columns() as f32 * self.cell.width;
                    self.push_stretch_element_no_probe(ElementExtent {
                        advance: (target - origin).max(0.0),
                        ascent,
                        descent,
                    });
                    self.last_code = None;
                }
            }
            DisplayElement::Text(string) => {
                self.push_display_string(eval, frame, buffer_id, string, prop_env);
            }
            DisplayElement::MarginBaseline => {
                if let Some(probe) = self.rewind_probe.as_mut() {
                    probe.note_margin_baseline();
                }
                if self.y_limit_stop.is_none() {
                    self.note_text_baseline();
                    self.glyphs_after_last_break = true;
                    self.last_code = None;
                }
            }
            DisplayElement::Consumed => {
                if self.y_limit_stop.is_none() {
                    self.last_code = None;
                }
            }
        }
    }

    /// Emit characters of a replacing `display` string into this scan state.
    ///
    /// Mirrors GNU `handle_single_display_spec` (`src/xdisp.c:6563-6603`),
    /// `string_from_display_prop_p` (`src/xdisp.c:6338`), and
    /// `handle_invisible_prop` (`src/xdisp.c:5215-5234`): nested replacing
    /// `display` properties inside the replacement string are ignored, while
    /// `invisible` runs (including `(PROP . t)` ellipses), newlines, tabs,
    /// wrapping/truncation edges, and `y_limit` apply normally.
    fn push_display_string(
        &mut self,
        eval: &neovm_eval::emacs_core::eval::Context,
        frame: FrameId,
        buffer_id: BufferId,
        string: Value,
        prop_env: &MeasurePropEnv,
    ) {
        let Some(s) = string.as_lisp_string() else {
            self.last_code = None;
            return;
        };
        let schars = s.schars();
        if schars == 0 {
            self.last_code = None;
            return;
        }
        let bytes = s.as_bytes();
        let multibyte = s.is_multibyte();
        let prop_table = neovm_value::value::borrow_string_text_properties_table_for_value(string);
        let skip_all_invis = match prop_table {
            None => prop_env.propertyless_string_has_no_invis(),
            Some(table) => prop_env.table_has_no_invis(table),
        };
        let mut next_invis_check_char = if skip_all_invis { schars } else { 0usize };
        let mut char_index = 0usize;
        let mut byte_off = 0usize;
        while char_index < schars && byte_off < bytes.len() {
            if self.y_limit_reached() && self.rewind_probe.is_none() {
                return;
            }
            if char_index >= next_invis_check_char {
                let (interval_end, need_full_lookup) = match prop_table {
                    Some(table) => {
                        let (plist, _, run_end) =
                            table.interval_plist_run_at_char_pos(CharPos0::new(char_index), schars);
                        let run_end = run_end.get().max(char_index + 1);
                        (run_end, !prop_env.plist_has_no_invis(plist))
                    }
                    None => (schars, true),
                };
                if !need_full_lookup {
                    next_invis_check_char = interval_end;
                } else if let Some((invisibility, run_end_char)) = string_invisible_measure_run(
                    eval,
                    buffer_id,
                    string,
                    char_index,
                    &prop_env.invisible_sym,
                    prop_env.invis_spec,
                    schars,
                ) && run_end_char > char_index
                {
                    if invisibility.shows_ellipsis() {
                        self.push_ellipsis();
                    }
                    let mut skip = run_end_char.min(schars) - char_index;
                    while skip > 0 && byte_off < bytes.len() {
                        let len = if multibyte {
                            neovm_value::emacs_char::string_char(&bytes[byte_off..])
                                .1
                                .max(1)
                        } else {
                            1
                        };
                        byte_off += len;
                        char_index += 1;
                        skip -= 1;
                    }
                    self.last_code = None;
                    continue;
                } else {
                    // No Lisp runs inside a display string, so the same plist
                    // throughout `[char_index, interval_end)` stays visible.
                    next_invis_check_char = interval_end;
                }
            }
            let char_min_width = prop_table
                .and_then(|_| {
                    neovm_edit::emacs_core::textprop::builtin_get_text_property_in_state(
                        eval.variables(),
                        &eval.edit.buffers,
                        &[
                            Value::fixnum(char_index as i64),
                            prop_env.display_sym,
                            string,
                        ],
                    )
                    .ok()
                })
                .filter(|v| !v.is_nil())
                .and_then(extract_display_min_width);
            self.transition_min_width(eval, frame, char_min_width);
            let (code, len) = if multibyte {
                let (code, len) = neovm_value::emacs_char::string_char(&bytes[byte_off..]);
                (code.code(), len.max(1))
            } else {
                (bytes[byte_off] as u32, 1)
            };
            self.push_char(code, multibyte);
            byte_off += len;
            char_index += 1;
        }
        // GNU `src/xdisp.c:9216`: flush any still-active min-width run at the
        // end of a pushed display string.
        self.flush_min_width(eval, frame);
    }

    /// Fold an element's reach above and below the baseline into the line.
    fn fold_vertical(&mut self, extent: ElementExtent) {
        self.line_ascent = self.line_ascent.max(extent.ascent.max(0.0));
        self.line_descent = self.line_descent.max(extent.descent.max(0.0));
    }

    /// Place a display element that carries its own PIXEL size -- an image --
    /// on the current line.
    ///
    /// Enforces GNU's two horizontal rules: an element that would start at or
    /// past the X-LIMIT edge is never produced (`move_it_in_display_line_to`
    /// returns `MOVE_LINE_TRUNCATED` before `PRODUCE_GLYPHS`, so it contributes
    /// neither advance nor height), and one that straddles the edge is cropped
    /// to it (`produce_image_glyph`, src/xdisp.c:32500-32514) while still
    /// contributing its height: the row is as tall as what it draws.
    fn push_element(&mut self, extent: ElementExtent) {
        if let Some(probe) = self.rewind_probe.as_mut() {
            probe.push_pixels(extent.advance);
        }
        self.push_element_no_probe(extent);
    }

    fn push_element_no_probe(&mut self, extent: ElementExtent) {
        if self.y_limit_stop.is_some() || self.line.truncated_at.is_some() {
            return;
        }
        if let Some(room) = self.room_to_limit() {
            if room <= 0.0 {
                self.truncate_at_limit();
                return;
            }
            if extent.advance > room {
                self.line.pixels += room;
                self.truncate_at_limit();
                self.fold_vertical(extent);
                return;
            }
        }
        // An element that does not fit the wrap edge moves to the next row
        // before it is produced (GNU wraps in `move_it_in_display_line_to`
        // before `PRODUCE_GLYPHS`).
        if let Some(edge) = self.wrapping_edge()
            && self.line_width() + extent.advance > edge
            && self.line_width() > 0.0
        {
            self.soft_wrap();
            if self.y_limit_stop.is_some() {
                return;
            }
        }
        self.note_text_baseline();
        self.line.pixels += extent.advance.max(0.0);
        self.fold_vertical(extent);
        self.glyphs_after_last_break = true;
        if self.line_at_limit() {
            self.truncate_at_limit();
        }
    }

    /// Place a `(space ...)` pixel stretch using its own vertical metrics
    /// (without folding `FRAME_LINE_HEIGHT`), mirroring GNU `produce_stretch_glyph`.
    fn push_stretch_element_no_probe(&mut self, extent: ElementExtent) {
        if self.y_limit_stop.is_some() || self.line.truncated_at.is_some() {
            return;
        }
        if let Some(room) = self.room_to_limit() {
            if room <= 0.0 {
                self.truncate_at_limit();
                return;
            }
            if extent.advance > room {
                self.line.pixels += room;
                self.truncate_at_limit();
                self.fold_vertical(extent);
                self.glyphs_after_last_break = true;
                return;
            }
        }
        if let Some(edge) = self.wrapping_edge()
            && self.line_width() + extent.advance > edge
            && self.line_width() > 0.0
        {
            self.soft_wrap();
            if self.y_limit_stop.is_some() {
                return;
            }
        }
        self.line.pixels += extent.advance.max(0.0);
        self.fold_vertical(extent);
        self.glyphs_after_last_break = true;
        if self.line_at_limit() {
            self.truncate_at_limit();
        }
    }

    /// Place a `(space ...)` column stretch using its own vertical metrics.
    /// A zero-width stretch (`columns == 0.0`) still folds `(ascent, descent)`
    /// into the row, matching GNU `produce_stretch_glyph` (`src/xdisp.c:32998-33001`).
    fn advance_stretch_columns_no_probe(&mut self, columns: f32, ascent: f32, descent: f32) {
        if self.y_limit_stop.is_some() || self.line.truncated_at.is_some() {
            return;
        }
        let vertical = ElementExtent {
            advance: 0.0,
            ascent,
            descent,
        };
        if columns <= 0.0 {
            self.fold_vertical(vertical);
            self.glyphs_after_last_break = true;
            return;
        }
        if let Some(room) = self.room_to_limit()
            && columns * self.cell.width > room
        {
            self.fold_vertical(vertical);
            self.line.pixels += room;
            self.glyphs_after_last_break = true;
            self.truncate_at_limit();
            return;
        }
        let mut remaining = columns;
        while remaining > 0.0 {
            self.fold_vertical(vertical);
            match self.wrapping_edge() {
                Some(wrap_at) => {
                    if self.line_width() >= wrap_at {
                        self.soft_wrap();
                        if self.y_limit_stop.is_some() {
                            return;
                        }
                        self.fold_vertical(vertical);
                    }
                    let available = wrap_at - self.line_width();
                    let advanced = (available / self.cell.width).min(remaining);
                    self.line.columns += advanced;
                    self.glyphs_after_last_break = true;
                    remaining -= advanced;
                    if remaining > 0.0 {
                        self.soft_wrap();
                        if self.y_limit_stop.is_some() {
                            return;
                        }
                        self.fold_vertical(vertical);
                    }
                }
                None => {
                    self.line.columns += remaining;
                    self.glyphs_after_last_break = true;
                    remaining = 0.0;
                }
            }
            if self.line_at_limit() {
                self.truncate_at_limit();
                break;
            }
        }
    }

    /// The row edge when the window continues past it instead of truncating.
    fn wrapping_edge(&self) -> Option<f32> {
        self.active_edge()
            .filter(|edge| !edge.wrap.truncates())
            .map(|edge| edge.x)
    }

    /// Fold the frame's own character cell into the running row's baseline
    /// split, as producing a text glyph does.
    fn note_text_baseline(&mut self) {
        self.line_ascent = self.line_ascent.max(self.cell.ascent);
        self.line_descent = self.line_descent.max(self.cell.descent());
    }

    /// Advance the running line by `columns` text cells.
    fn advance_columns(&mut self, columns: f32) {
        if let Some(probe) = self.rewind_probe.as_mut() {
            probe.advance_columns(columns, self.cell.width);
        }
        self.advance_columns_no_probe(columns);
    }

    fn advance_columns_no_probe(&mut self, columns: f32) {
        if self.y_limit_stop.is_some() || self.line.truncated_at.is_some() {
            return;
        }
        // A run that straddles the truncation edge is displayed up to the edge,
        // and the row's width is then exactly the edge.
        if let Some(room) = self.room_to_limit()
            && columns * self.cell.width > room
        {
            self.note_text_baseline();
            self.line.pixels += room;
            self.glyphs_after_last_break = true;
            self.truncate_at_limit();
            return;
        }
        let mut remaining = columns;
        // A run of text is split across rows at the wrap edge, which is what
        // the continuation glyph marks.
        while remaining > 0.0 {
            self.note_text_baseline();
            match self.wrapping_edge() {
                Some(wrap_at) => {
                    if self.line_width() >= wrap_at {
                        self.soft_wrap();
                        if self.y_limit_stop.is_some() {
                            return;
                        }
                        self.note_text_baseline();
                    }
                    let available = wrap_at - self.line_width();
                    let advanced = (available / self.cell.width).min(remaining);
                    self.line.columns += advanced;
                    self.glyphs_after_last_break = true;
                    remaining -= advanced;
                    if remaining > 0.0 {
                        self.soft_wrap();
                        if self.y_limit_stop.is_some() {
                            return;
                        }
                        self.note_text_baseline();
                    }
                }
                None => {
                    self.line.columns += remaining;
                    self.glyphs_after_last_break = true;
                    remaining = 0.0;
                }
            }
            if self.line_at_limit() {
                self.truncate_at_limit();
                break;
            }
        }
    }

    /// Finish the current row and start the next one.
    ///
    /// GNU's `move_it_to` stops at the first row whose pixel span CONTAINS
    /// Y-LIMIT, restores the iterator to that row's start -- so the row
    /// contributes no width to `max_current_x` -- and then clamps the height
    /// to the limit (`if (y > max_y) y = max_y`, src/xdisp.c:12012).  A row
    /// that TO is reached inside is not rolled back: reaching TO breaks the
    /// walk before the y test runs.
    ///
    /// Rolling the row back here, at the one place a row can end, is what
    /// keeps the retracted width and the retracted height from disagreeing:
    /// there is no second counter to decrement.
    fn soft_wrap(&mut self) {
        if self.roll_back_if_y_limit_lands_inside() {
            return;
        }
        if !self.before_origin() {
            // The walk from GNU's FROM crossed a display-line boundary, so the
            // returned width is measured from each row's own left edge rather
            // than from FROM.
            self.crossed_display_line = true;
        }
        self.line_breaks += 1;
        self.glyphs_after_last_break = false;
        self.lines += 1;
        self.max_width = self.max_width.max(self.line_width());
        self.height += self.line_height();
        self.line = LineAdvance::default();
        self.line_ascent = 0.0;
        self.line_descent = 0.0;
    }

    /// Retract the current row and stop the walk when Y-LIMIT lands strictly
    /// inside it.  Returns whether the walk stopped.
    ///
    /// Rows before FROM are not walked by GNU at all -- the iterator is
    /// rewound to FROM's display line and reset there -- so a limit that lands
    /// inside one of them must not end the walk.
    fn roll_back_if_y_limit_lands_inside(&mut self) -> bool {
        if self.y_limit_stop.is_some() {
            return true;
        }
        if self.before_origin() {
            return false;
        }
        let Some(limit) = self.y_limit else {
            return false;
        };
        let row_top = self.height;
        if limit >= row_top && limit < row_top + self.line_height() {
            self.y_limit_stop = Some(limit);
            return true;
        }
        false
    }

    /// The x at which the walk entered the current row: `start_x` on FROM's
    /// row, unless FROM is a newline and the walk started over at zero.
    fn row_origin_x(&self) -> f32 {
        if self.crossed_display_line || self.origin_is_newline {
            0.0
        } else {
            self.origin_x
        }
    }

    /// GNU's returned width: the widest display line walked, minus `start_x`
    /// unless the walk crossed a display-line boundary.
    fn measurement_width(&self) -> f32 {
        let widest = if self.y_limit_stop.is_some() && !self.explicit_x_limit {
            // When X-LIMIT is nil, GNU's `move_it_to` (`src/xdisp.c:10982-11028`)
            // calls `move_it_in_display_line_to` with `to_x = 0`, hits
            // `MOVE_X_REACHED`, and restores `it` to `it_backup` (`x = 0`),
            // retracting the row Y-LIMIT landed in. When X-LIMIT is non-nil
            // (`op & MOVE_TO_X`, `to_x = INT_MAX`, `src/xdisp.c:11928-11929`),
            // GNU scans the full row without restoring `it_backup` and records
            // `max_current_x = max(it->current_x, max_current_x)`
            // (`src/xdisp.c:11088`) before stopping.
            self.max_width
        } else if self.walk_end == WalkEnd::BufferEnd && !self.explicit_x_limit {
            // Without X-LIMIT, a walk that meets ZV before TO also goes back to
            // `it_backup`, the origin of the last row (`reached = 7`,
            // src/xdisp.c:11032-11057). The row keeps its height.
            self.max_width.max(self.row_origin_x())
        } else {
            self.max_width.max(self.line_width())
        };
        // GNU clamps `x` to `max_x` (`if (!NILP (x_limit)) if (x > max_x) x = max_x`,
        // src/xdisp.c:11985-11990) BEFORE subtracting `start_x` (src/xdisp.c:12052),
        // which produces `max_x - start_x` (negative) when a truncated line's
        // pre-FROM prefix already exceeded an explicit `X-LIMIT`.
        let widest = if self.explicit_x_limit {
            match self.measure_edge {
                Some(edge) => widest.min(edge.x),
                None => widest,
            }
        } else {
            widest
        };
        let from_origin = if self.crossed_display_line {
            0.0
        } else {
            self.origin_x
        };
        widest - from_origin
    }

    /// End the current line, record its width, and reset for the next line.
    fn newline(&mut self) {
        if let Some(probe) = self.rewind_probe.as_mut() {
            probe.newline();
        }
        if self.y_limit_stop.is_some() {
            return;
        }
        // The newline is a produced element like any other: GNU's iterator
        // produces it, so `it.max_ascent + it.max_descent` holds the font's
        // split by the time the row closes and an empty display line is one
        // cell tall (`abcd\n\nefgh\n` is 60 pixels, not 40), while a row the
        // walk never entered stays zero.
        self.note_text_baseline();
        self.soft_wrap();
    }

    /// Account for one source character `code`, expanding any active display
    /// table glyph vector non-recursively (GNU `DISP_CHAR_VECTOR` /
    /// `next_element_from_display_vector`, `src/xdisp.c:8488-8513, 9258-9345`).
    ///
    /// For unibyte text (`!multibyte`), raw bytes `0x80..=0xff` are promoted
    /// via `BYTE8_TO_CHAR` (`0x3fff80..=0x3fffff`) before display-table lookup
    /// so batch measurement agrees with live layout.
    fn push_char(&mut self, code: u32, multibyte: bool) {
        let lookup_code = if !multibyte && (0x80..=0xff).contains(&code) {
            neovm_value::emacs_char::byte8_to_char(code as u8)
        } else {
            code
        };
        if let Some(vec) = self
            .display_table
            .and_then(|dt| dt.char_vector(i64::from(lookup_code)))
            && let Some(items) = vec.as_vector_data()
        {
            for elem in items.iter() {
                let glyph = neovm_value::chartab::DecodedDisplayGlyph::from_lisp(elem);
                self.push_literal_char(glyph.ch as u32);
            }
            return;
        }
        self.push_literal_char(code);
    }

    /// Account for one literal character `code` (newline, tab, or normal),
    /// tracking it as the last code seen so a trailing newline can be rolled back.
    fn push_literal_char(&mut self, code: u32) {
        if code == '\n' as u32 {
            self.newline();
        } else if code == '\t' as u32 {
            if let Some(probe) = self.rewind_probe.as_mut() {
                probe.push_tab(self.cell.width);
            }
            if self.y_limit_stop.is_none() && self.line.truncated_at.is_none() {
                // GNU's tab stops are pixel multiples of
                // `tab_width * FRAME_COLUMN_WIDTH` from the row's left edge
                // (`gui_produce_glyphs`, src/xdisp.c), so text after an image
                // lands on the stop GNU picks.  A row that is all text keeps
                // whole columns, which is the same stop set.
                let tab_width = 8.0 * self.cell.width;
                let x = self.line_width();
                let next_tab_x = (1.0 + (x / tab_width).floor()) * tab_width;
                let advance = (next_tab_x - x).max(0.0);
                if self.line.pixels == 0.0 {
                    // A text-only row's stops are whole columns; rounding the
                    // division keeps that exact for a fractional cell width.
                    self.advance_columns_no_probe((advance / self.cell.width).round());
                } else {
                    self.push_element_no_probe(ElementExtent {
                        advance,
                        ascent: self.cell.ascent,
                        descent: self.cell.descent(),
                    });
                }
            }
        } else {
            let columns = char::from_u32(code)
                .map(neovm_text::encoding::char_width)
                .unwrap_or(1) as f32;
            self.advance_columns(columns);
        }
        if self.y_limit_stop.is_none() {
            self.last_code = Some(code);
        }
    }

    fn finish(mut self) -> RegionTextMetrics {
        if let Some(limit) = self.y_limit_stop {
            // GNU stopped before producing the row Y-LIMIT landed in, and
            // clamped the height to the limit.
            return RegionTextMetrics {
                lines: self.lines,
                max_width: self.measurement_width(),
                height: limit,
            };
        }
        // A trailing newline does not open a line, and that empty (never
        // displayed) line contributes neither width nor height.  The final row
        // is closed here, where it can still be retracted by Y-LIMIT.
        if self.last_code == Some('\n' as u32) {
            self.lines = self.lines.saturating_sub(1);
        } else if !self.roll_back_if_y_limit_lands_inside() {
            self.height += self.line_height();
        } else {
            let limit = self.y_limit_stop.expect("rollback records the limit");
            return RegionTextMetrics {
                lines: self.lines,
                max_width: self.measurement_width(),
                height: limit,
            };
        }
        RegionTextMetrics {
            lines: self.lines,
            max_width: self.measurement_width(),
            height: self.height,
        }
    }
}

/// Resolve the first replacing element from a `display` property value,
/// mirroring GNU `handle_display_spec` / `handle_single_display_spec`
/// (`src/xdisp.c:5999-6650`).
///
/// Decodes the outer shape via `DisplayPropertySpecs::of` (handling
/// `(disable-eval ...)`, lists of specs, vectors of specs, and single specs),
/// unwraps one `(when FORM . VALUE)` clause per spec (evaluating `FORM` via
/// `DisplayWhenContextExt::display_when_form_holds` unless eval is disabled,
/// in which case only literal `t` holds), and returns the first replacing
/// element modeled by this measurement in GNU spec order:
///   * a display string (`STRINGP (value)`, `src/xdisp.c:6512-6603`) ->
///     [`DisplayElement::Text`]
///   * `((margin left-margin|right-margin|nil) VALUE)` (`src/xdisp.c:6477-6562`)
///     when `VALUE` is a valid replacing spec (string, `(space ...)`, or GUI
///     image): `nil` renders inline in `TEXT_AREA`, while `left-margin` /
///     `right-margin` consume covered text with zero inline width
///     ([`DisplayElement::MarginBaseline`] or [`DisplayElement::Consumed`])
///   * `(left-fringe BITMAP [FACE])` / `(right-fringe BITMAP [FACE])` with
///     `CONSP (XCDR (spec))` (`src/xdisp.c:6380-6475`) -> [`DisplayElement::Consumed`]
///   * `(space ...)` -> [`fallback_space_element`]
///   * `(image ...)` on a window-system frame -> [`DisplayElement::Pixels`]
///
/// Deliberately unmodelled: `(slice ...)`, `(height ...)`, `(raise ...)`,
/// `(space-width ...)`, `(min-width ...)`, `(xwidget ...)`, and the neomacs
/// media heads (`video` / `webkit` / `surface`).
#[allow(clippy::too_many_arguments)]
fn resolve_display_element(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    frame: FrameId,
    buffer_id: BufferId,
    display: Value,
    object: Value,
    position: i64,
    buffer_position: i64,
    prop_env: &mut MeasurePropEnv,
) -> Result<(DisplayResolution, bool), Flow> {
    use crate::emacs_core::display_when::DisplayWhenContextExt;
    use neovm_eval::emacs_core::eval::data::display_spec::{
        DisplayEval, DisplayMarginLocation, DisplayMinWidthSpec, DisplayPropertySpecs,
        DisplaySpecKind, display_margin_spec, display_min_width_spec, display_spec_kind,
        display_spec_when_parts,
    };
    use std::ops::ControlFlow;

    let property = DisplayPropertySpecs::of(display);
    let mut specs = Vec::new();
    property.for_each(|spec| {
        specs.push(spec);
        ControlFlow::Continue(())
    });

    let needs_when_eval = property.eval == DisplayEval::Enabled
        && specs.iter().any(|&spec| {
            display_spec_when_parts(spec)
                .is_some_and(|(form, _)| !form.is_nil() && !eval.symbol_mode().unwrap(form).is_t())
        });
    let may_hop_image = eval.has_image_host_access()
        && specs.iter().any(|&spec| {
            let inner = display_spec_when_parts(spec).map_or(spec, |(_, inner)| inner);
            let target = display_margin_spec(inner).map_or(inner, |margin| margin.content());
            matches!(
                display_spec_kind(target, property.eval),
                DisplaySpecKind::Image
            )
        });

    // Root `display`, `object`, `prop_env.invis_spec`, and every remaining spec
    // whenever either a `when` form or an image `ENCODE_FILE` coding hook may
    // run Lisp (and potentially trigger GC) on a local or routed host.
    let root_scope = if needs_when_eval || may_hop_image {
        let scope = eval.save_specpdl_roots();
        for value in [display, object, prop_env.invis_spec]
            .into_iter()
            .chain(specs.iter().copied())
        {
            if value.is_heap_object() {
                eval.push_specpdl_root(value);
            }
        }
        Some(scope)
    } else {
        None
    };

    let is_buffer_object = object.is_buffer();
    let mut ran_lisp = false;
    let outcome = eval.routed_host_hop(&[] as &[Value], |eval| {
        let mut resolved: Option<DisplayElement> = None;
        let mut min_width: Option<DisplayMinWidthSpec> = None;
        let mut string_from_display_prop = false;
        let mut tty_fringe_direct_advance = false;

        // GNU `handle_display_spec` (`src/xdisp.c:6032-6060`) walks every spec
        // in a buffer property list/vector (breaking early only for string
        // objects, line 6043):
        // - Once a string spec (direct or `((margin ...) STRING)`) runs, GNU
        //   sets `it->string_from_display_prop_p = true` (`src/xdisp.c:6574`),
        //   so line 6338 (`if (it->string_from_display_prop_p) return 0;`)
        //   prevents any later replacing spec (including TTY fringe) from
        //   running.
        // - A `(space ...)` or `((margin ...) (space ...))` spec does NOT set
        //   `string_from_display_prop_p`, so a later TTY `(left-fringe ...)` /
        //   `(right-fringe ...)` in the same list/vector still runs and
        //   advances `*position` directly to `run_end` (`src/xdisp.c:6387-6402`)
        //   while keeping the earlier stretch element.
        // - Other replacing specs only take effect when `display_replaced == 0`
        //   (`src/xdisp.c:6521`).
        for mut spec in specs {
            if let Some((form, inner)) = display_spec_when_parts(spec) {
                if form.is_nil() {
                    continue;
                }
                if !eval.symbol_mode().unwrap(form).is_t() {
                    if property.eval == DisplayEval::Disabled {
                        continue;
                    }
                    if inner.is_heap_object() {
                        eval.push_specpdl_root(inner);
                    }
                    ran_lisp = true;
                    let holds =
                        eval.display_when_form_holds(form, object, position, buffer_position)?;
                    prop_env.refresh(eval, buffer_id);
                    if !holds {
                        continue;
                    }
                }
                spec = inner;
            }

            if string_from_display_prop {
                continue;
            }

            let frame_window_p = eval
                .frame_manager()
                .get(frame)
                .is_some_and(|frame| frame.effective_window_system().is_some());

            match display_spec_kind(spec, property.eval) {
                // GNU `xdisp.c:6380-6475` requires `CONSP (XCDR (spec))`:
                // `(left-fringe)` and `(left-fringe . sym)` leave the covered
                // text intact, while any cons cdr (including `(left-fringe nil)`)
                // consumes the covered text with zero inline width and zero
                // baseline height (`xdisp.c:32397-32405`).  On TTY frames
                // (`!FRAME_WINDOW_P`) in a buffer object, GNU returns directly
                // with `*position = run_end` without `push_it`, even after an
                // earlier non-string replacing spec such as `(space ...)`.
                DisplaySpecKind::LeftFringe | DisplaySpecKind::RightFringe
                    if spec.is_cons() && spec.cons_cdr().is_cons() =>
                {
                    if !frame_window_p && is_buffer_object {
                        tty_fringe_direct_advance = true;
                    }
                    if resolved.is_none() {
                        resolved = Some(DisplayElement::Consumed);
                    }
                }
                // GNU `xdisp.c:6512-6603`: a string replaces the covered text
                // in-place and sets `string_from_display_prop_p = true`.
                DisplaySpecKind::Text if resolved.is_none() => {
                    resolved = Some(DisplayElement::Text(spec));
                    string_from_display_prop = true;
                }
                // GNU `xdisp.c:6477-6562`: strip one `((margin AREA) CONTENT)`
                // prefix.  `AREA == nil` (or omitted) displays `CONTENT` in
                // `TEXT_AREA`; `left-margin` / `right-margin` display valid
                // `CONTENT` in the margin (zero inline width, blocking later
                // replacing specs).  String content also sets
                // `string_from_display_prop_p = true` (`xdisp.c:6574`).
                DisplaySpecKind::Margin if resolved.is_none() => {
                    if let Some(margin) = display_margin_spec(spec) {
                        let content = margin.content();
                        match margin.location() {
                            DisplayMarginLocation::Text => {
                                match display_spec_kind(content, property.eval) {
                                    DisplaySpecKind::Text => {
                                        resolved = Some(DisplayElement::Text(content));
                                        string_from_display_prop = true;
                                    }
                                    DisplaySpecKind::Space => {
                                        if let Some(element) =
                                            fallback_space_element(eval, frame, content.cons_cdr())
                                        {
                                            resolved = Some(element);
                                        }
                                    }
                                    DisplaySpecKind::Image if frame_window_p => {
                                        if let Some(extent) = image_element_extent(
                                            eval,
                                            frame,
                                            buffer_id,
                                            content,
                                            object,
                                            position,
                                            buffer_position,
                                            &mut ran_lisp,
                                            prop_env,
                                        )? {
                                            resolved = Some(DisplayElement::Pixels(extent));
                                        }
                                    }
                                    _ => {}
                                }
                            }
                            DisplayMarginLocation::Left | DisplayMarginLocation::Right => {
                                match display_spec_kind(content, property.eval) {
                                    DisplaySpecKind::Text => {
                                        resolved = Some(
                                            if display_string_produces_glyphs(
                                                eval, buffer_id, content, prop_env,
                                            ) {
                                                DisplayElement::MarginBaseline
                                            } else {
                                                DisplayElement::Consumed
                                            },
                                        );
                                        string_from_display_prop = true;
                                    }
                                    DisplaySpecKind::Space => {
                                        resolved = Some(DisplayElement::MarginBaseline);
                                    }
                                    DisplaySpecKind::Image if frame_window_p => {
                                        if let Some(extent) = image_element_extent(
                                            eval,
                                            frame,
                                            buffer_id,
                                            content,
                                            object,
                                            position,
                                            buffer_position,
                                            &mut ran_lisp,
                                            prop_env,
                                        )? {
                                            resolved =
                                                Some(DisplayElement::Pixels(ElementExtent {
                                                    advance: 0.0,
                                                    ascent: extent.ascent,
                                                    descent: extent.descent,
                                                }));
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                }
                DisplaySpecKind::Space if resolved.is_none() => {
                    if let Some(element) = fallback_space_element(eval, frame, spec.cons_cdr()) {
                        resolved = Some(element);
                    }
                }
                // An image replaces its text only on a frame that can display
                // one: GNU's `valid_image_p` is false without a window system,
                // and the covered characters are then displayed normally.
                DisplaySpecKind::Image if frame_window_p && resolved.is_none() => {
                    if let Some(extent) = image_element_extent(
                        eval,
                        frame,
                        buffer_id,
                        spec,
                        object,
                        position,
                        buffer_position,
                        &mut ran_lisp,
                        prop_env,
                    )? {
                        resolved = Some(DisplayElement::Pixels(extent));
                    }
                }
                DisplaySpecKind::MinWidth => {
                    if let Some(mw) = display_min_width_spec(spec) {
                        min_width = Some(mw);
                    }
                }
                _ => {}
            }

            if !is_buffer_object && resolved.is_some() {
                break;
            }
            if string_from_display_prop && !needs_when_eval {
                break;
            }
        }
        Ok(if let Some(element) = resolved {
            DisplayResolution::Replaced(ResolvedDisplay {
                element,
                tty_fringe_direct_advance,
            })
        } else if let Some(mw) = min_width {
            DisplayResolution::MinWidth(mw)
        } else {
            DisplayResolution::None
        })
    });

    if may_hop_image && eval.host_route_tier().is_routed() {
        prop_env.refresh(eval, buffer_id);
    }
    if let Some(scope) = root_scope {
        eval.restore_specpdl_roots(scope);
    }
    outcome.map(|el| (el, ran_lisp))
}

/// Whether `string` contains any visible glyph (a non-hidden character or an
/// ellipsis-producing invisible run) under `buffer_id`'s
/// `buffer-invisibility-spec`.
fn display_string_produces_glyphs(
    eval: &neovm_eval::emacs_core::eval::Context,
    buffer_id: BufferId,
    string: Value,
    prop_env: &MeasurePropEnv,
) -> bool {
    let Some(s) = string.as_lisp_string() else {
        return false;
    };
    let schars = s.schars();
    if schars == 0 {
        return false;
    }
    let skip_all_invis =
        match neovm_value::value::borrow_string_text_properties_table_for_value(string) {
            None => prop_env.propertyless_string_has_no_invis(),
            Some(table) => prop_env.table_has_no_invis(table),
        };
    if skip_all_invis {
        return true;
    }
    let mut char_index = 0usize;
    while char_index < schars {
        if let Some((invisibility, run_end_char)) = string_invisible_measure_run(
            eval,
            buffer_id,
            string,
            char_index,
            &prop_env.invisible_sym,
            prop_env.invis_spec,
            schars,
        ) && run_end_char > char_index
        {
            if invisibility.shows_ellipsis() {
                return true;
            }
            char_index = run_end_char.min(schars);
            continue;
        }
        return true;
    }
    false
}

/// The extent of the `display` property at buffer byte `pos`, if its value
/// replaces the covered text with an element that has its own size.
///
/// Returns `((resolved, run_end_byte), ran_lisp)`.  Mirrors the `display`-spec
/// branch of GNU's display iterator: the covered run is laid out as ONE element
/// -- a display string, a stretch glyph for `(space ...)`, an image glyph for
/// `(image ...)`, a marginal-area spec, or a consumed zero-width run for
/// `(left-fringe ...)` / `(right-fringe ...)` -- and the iterator jumps to the
/// end of the run.  `(space :align-to ...)` targets are captured symbolically
/// and resolved against live `state.line_columns()` in `push_display_element`.
///
/// Returns `(None, ran_lisp)` when there is no `display` property, or its value
/// is not a spec this measurement models.  `ran_lisp` is true whenever a
/// `(when FORM . SPEC)` clause evaluated Lisp (even if the clause returned nil
/// so the returned element is `None`).  Deliberately unmodelled: `(slice ...)`,
/// `(height ...)`, `(raise ...)`, `(space-width ...)`, `(min-width ...)`,
/// `(xwidget ...)`, and the neomacs media heads (`video` / `webkit` /
/// `surface`), which either modify text geometry or replace text in widgets
/// this fallback does not track.
#[allow(clippy::too_many_arguments)]
fn display_element_run(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    frame: FrameId,
    buffer_id: BufferId,
    pos: usize,
    prop_env: &mut MeasurePropEnv,
    region_end: usize,
) -> Result<(DisplayRunResolution, bool), Flow> {
    let display_sym = prop_env.display_sym;
    let Some((charpos1, display, overlay)) = eval.edit.buffers.get(buffer_id).and_then(|buf| {
        let charpos0 = buf.emacs_byte_pos_to_char_pos_clamped(EmacsBytePos::new(pos));
        let charpos1 = charpos0.get() as i64 + 1;
        // GNU consults overlays and text properties (get_char_property_and_overlay).
        let (display, overlay) =
            neovm_edit::emacs_core::textprop::buffer_overlay_property_at_byte_pos(
                eval.variables(),
                &eval.edit.buffers,
                buf,
                pos,
                display_sym,
                None,
            )
            .map(|(v, ov)| (v, Some(ov)))
            .or_else(|| {
                let v = neovm_edit::emacs_core::textprop::builtin_get_text_property_in_state(
                    eval.variables(),
                    &eval.edit.buffers,
                    &[Value::fixnum(charpos1), display_sym],
                )
                .ok()?;
                if v.is_nil() { None } else { Some((v, None)) }
            })?;
        Some((charpos1, display, overlay))
    }) else {
        return Ok((DisplayRunResolution::None, false));
    };

    let (resolution, ran_lisp) = resolve_display_element(
        eval,
        frame,
        buffer_id,
        display,
        Value::make_buffer(buffer_id),
        charpos1,
        charpos1,
        prop_env,
    )?;
    let resolved = match resolution {
        DisplayResolution::None => return Ok((DisplayRunResolution::None, ran_lisp)),
        DisplayResolution::MinWidth(mw) => {
            return Ok((DisplayRunResolution::MinWidth(mw), ran_lisp));
        }
        DisplayResolution::Replaced(resolved) => resolved,
    };

    let Some(buf) = eval.edit.buffers.get(buffer_id) else {
        return Ok((DisplayRunResolution::None, ran_lisp));
    };
    // End of the run: overlay-end for an overlay `display`, else the
    // text-property range end (GNU `OVERLAY_END` vs `get_property_and_range`).
    let run_end = if let Some(ov) = overlay {
        buf.overlays()
            .overlay_end_emacs_byte_pos(ov)
            .map(|p| p.get())
            .unwrap_or(region_end)
    } else {
        let run_end_char1 =
            neovm_edit::emacs_core::textprop::builtin_next_single_property_change_in_state(
                eval.variables(),
                &eval.edit.buffers,
                &[Value::fixnum(charpos1), display_sym],
            )
            .ok()
            .and_then(|v| match v.kind() {
                ValueKind::Fixnum(n) => Some(n),
                _ => None,
            })
            .unwrap_or_else(|| buf.accessible_char_region().end().get() as i64 + 1);
        buf.char_pos_to_emacs_byte_pos_clamped(CharPos0::new((run_end_char1 - 1).max(0) as usize))
            .get()
    };

    Ok((
        DisplayRunResolution::Replaced(resolved, run_end.min(region_end)),
        ran_lisp,
    ))
}

/// GNU's invisible-run boundary for the measurement walk.
///
/// `handle_invisible_prop` (src/xdisp.c) advances the display iterator over
/// text whose `invisible` property hides it under the buffer's
/// `buffer-invisibility-spec`; the covered characters produce no glyphs, and
/// a `(PROP . t)` element produces one ellipsis glyph instead.  The property
/// resolves like `display_element_run` resolves `display` -- a non-nil
/// overlay property wins, otherwise the text property applies -- and the run
/// ends at the overlay's end or at the next property change.
fn invisible_measure_run(
    eval: &neovm_eval::emacs_core::eval::Context,
    buf: &Buffer,
    pos: usize,
    invisible_sym: &Value,
    invis_spec: Value,
    region_end: usize,
) -> Option<(Invisibility, usize)> {
    let charpos0 = buf.emacs_byte_pos_to_char_pos_clamped(EmacsBytePos::new(pos));
    let charpos1 = charpos0.get() as i64 + 1;
    let mut overlay = None;
    let mut prop = Value::NIL;
    if let Some((value, ov)) = neovm_edit::emacs_core::textprop::buffer_overlay_property_at_byte_pos(
        eval.variables(),
        &eval.edit.buffers,
        buf,
        pos,
        *invisible_sym,
        None,
    ) && !value.is_nil()
    {
        prop = value;
        overlay = Some(ov);
    }
    if overlay.is_none()
        && let Ok(value) = neovm_edit::emacs_core::textprop::builtin_get_text_property_in_state(
            eval.variables(),
            &eval.edit.buffers,
            &[Value::fixnum(charpos1), *invisible_sym],
        )
        && !value.is_nil()
    {
        prop = value;
    }
    if prop.is_nil() {
        return None;
    }
    let invisibility = text_prop_means_invisible(prop, invis_spec);
    if !invisibility.hides_source() {
        return None;
    }
    let run_end = if let Some(ov) = overlay {
        buf.overlays()
            .overlay_end_emacs_byte_pos(ov)
            .map(|p| p.get())
            .unwrap_or(region_end)
    } else {
        let run_end_char1 =
            neovm_edit::emacs_core::textprop::builtin_next_single_property_change_in_state(
                eval.variables(),
                &eval.edit.buffers,
                &[Value::fixnum(charpos1), *invisible_sym],
            )
            .ok()
            .and_then(|v| match v.kind() {
                ValueKind::Fixnum(n) => Some(n),
                _ => None,
            })
            .unwrap_or_else(|| buf.accessible_char_region().end().get() as i64 + 1);
        buf.char_pos_to_emacs_byte_pos_clamped(CharPos0::new((run_end_char1 - 1).max(0) as usize))
            .get()
    };
    Some((invisibility, run_end.min(region_end)))
}

/// String-object analogue of [`invisible_measure_run`]: GNU's
/// `handle_invisible_prop` (`src/xdisp.c:5215-5234`) checks the `invisible`
/// text property of any string being iterated (display strings and overlay
/// strings alike) against the measured buffer's `buffer-invisibility-spec`.
fn string_invisible_measure_run(
    eval: &neovm_eval::emacs_core::eval::Context,
    _buffer_id: BufferId,
    string: Value,
    char_index: usize,
    invisible_sym: &Value,
    invis_spec: Value,
    schars: usize,
) -> Option<(Invisibility, usize)> {
    let prop = neovm_edit::emacs_core::textprop::builtin_get_text_property_in_state(
        eval.variables(),
        &eval.edit.buffers,
        &[Value::fixnum(char_index as i64), *invisible_sym, string],
    )
    .ok()?;
    if prop.is_nil() {
        return None;
    }
    let invisibility = text_prop_means_invisible(prop, invis_spec);
    if !invisibility.hides_source() {
        return None;
    }
    let run_end_char =
        neovm_edit::emacs_core::textprop::builtin_next_single_property_change_in_state(
            eval.variables(),
            &eval.edit.buffers,
            &[Value::fixnum(char_index as i64), *invisible_sym, string],
        )
        .ok()
        .and_then(|v| match v.kind() {
            ValueKind::Fixnum(n) if n >= 0 => Some(n as usize),
            _ => None,
        })
        .unwrap_or(schars)
        .min(schars);
    Some((invisibility, run_end_char))
}

/// The display extent of an image spec, in logical pixels.
///
/// GNU's `produce_image_glyph` + `image_ascent` (src/xdisp.c:32384-32520,
/// src/image.c:1887-1924): the glyph advances by the image's width plus one
/// horizontal margin on each side it reaches, rises `image_ascent` above the
/// baseline and descends by the rest (plus a vertical margin where the image
/// touches the cell's top and bottom).  The size itself comes from the image
/// catalog -- the same lookup redisplay uses -- so a measurement and a
/// redisplay of the same buffer cannot disagree about how big the image is.
#[allow(clippy::too_many_arguments)]
fn image_element_extent(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    frame: FrameId,
    buffer_id: BufferId,
    spec: Value,
    object: Value,
    position: i64,
    buffer_position: i64,
    ran_lisp: &mut bool,
    prop_env: &mut MeasurePropEnv,
) -> Result<Option<ElementExtent>, Flow> {
    // An unhosted approximation never decodes an image and needs no image font.
    if !eval.has_image_host_access() {
        return Ok(None);
    }
    // Both descriptor and source string survive font and image host hops: a
    // routed worker can yield while another owner mutates their text properties.
    let roots = [spec, object];
    eval.routed_host_hop(roots.as_slice(), |eval| {
        let Some(live_frame) = eval.frame_manager().get(frame) else {
            return Ok(None);
        };
        let frame_cell = TextCellPixels::new(
            live_frame.char_width,
            live_frame.char_height,
            live_frame.font_cell_ascent(),
        );
        let environment = super::image_catalog::image_scale_environment(
            live_frame,
            eval.variables(),
            eval.edit.buffers.get(buffer_id),
        );
        let face_view = super::xfaces::FrameFaceView::new(eval, frame, false);
        let default_face = face_view.resolve_default(&crate::face::FaceRemapping::new());
        // Frame colors stay independent of the displaying face across font host hops.
        let frame_colors = (
            default_face
                .foreground
                .map_or(0x000000, crate::face::Color::to_pixel),
            default_face
                .background
                .map_or(0x00ff_ffff, crate::face::Color::to_pixel),
        );
        let face = if object.is_nil() {
            // Explicit default-face measurements use GNU DEFAULT_FACE_ID.
            default_face.clone()
        } else {
            let buffer = eval.edit.buffers.get(buffer_id).ok_or_else(|| {
                signal(
                    "error",
                    vec![Value::string("Image measurement buffer was deleted")],
                )
            })?;
            let source_position = if object.is_buffer() {
                position
            } else {
                buffer_position
            };
            let bytepos =
                buffer.lisp_pos_to_accessible_emacs_byte_pos(LispCharPos1::new(source_position));
            if object.is_buffer() {
                super::font::resolved_face_at_buffer_byte(eval, &face_view, buffer, bytepos)
            } else if object.is_string() {
                super::font::resolved_overlay_string_face_at_buffer_byte(
                    eval,
                    &face_view,
                    buffer,
                    bytepos,
                    object,
                    CharPos0::new(position.max(0) as usize),
                )
            } else {
                return Err(signal(
                    "error",
                    vec![Value::string("Invalid image measurement source")],
                ));
            }
        };
        let colors = (
            face.foreground
                .map_or(0x000000, crate::face::Color::to_pixel),
            face.background
                .map_or(0x00ff_ffff, crate::face::Color::to_pixel),
        );
        let (font, cell) = if face == default_face {
            // The published frame font is already open; no second FontHost hop
            // is needed for an unchanged DEFAULT_FACE_ID (including startup fixtures).
            (
                super::image::image_font_context(eval, live_frame)?,
                frame_cell,
            )
        } else {
            let family = face
                .family_runtime_string_shared()
                .filter(|family| !family.is_empty())
                .unwrap_or_else(neomacs_display_protocol::face::default_font_family);
            let opened = super::font::frame_font_for_request(
                eval,
                frame,
                neovm_eval::emacs_core::eval::FrameFontRequest::from_face(face),
            )?
            .map_err(|message| signal("error", vec![Value::string(message)]))?
            .ok_or_else(|| {
                signal(
                    "error",
                    vec![Value::string("Image display face has no opened font")],
                )
            })?;
            let pixel_size =
                std::num::NonZeroU32::new(opened.font.metrics.pixel_size).ok_or_else(|| {
                    signal(
                        "error",
                        vec![Value::string("Image display font has zero pixel size")],
                    )
                })?;
            let font =
                neomacs_display_protocol::ImageFaceFont::from_opened_pixels(pixel_size, family)
                    .ok_or_else(|| {
                        signal(
                            "error",
                            vec![Value::string("Image display face has no font family")],
                        )
                    })?;
            let cell = TextCellPixels::new(
                opened.font.char_width(),
                opened.font.line_height(),
                opened.font.metrics.ascent as f32,
            );
            (font, cell)
        };
        let platform_colors = eval.live_platform_colors_arc();
        let Some(mut request) = super::image::image_resolve_request_from_spec_with_platform(
            &spec,
            environment,
            colors,
            font,
            &platform_colors,
        ) else {
            return Ok(None);
        };
        request.colors = request
            .colors
            .with_frame_foreground(frame_colors.0)
            .with_frame_background(frame_colors.1);
        if super::image::populate_encoded_image_paths_if_uncached(
            eval,
            &mut request,
            &[spec, object],
        )? {
            *ran_lisp = true;
            prop_env.refresh(eval, buffer_id);
        }
        let limit = environment.size_limit();
        let Some(Some(mut lookup)) = eval.image_host_lookup_catalog(request.clone(), limit)? else {
            return Ok(None);
        };
        // `image_element_extent` serves synchronous measurement queries
        // (`window-text-pixel-size` / `string-pixel-width`). When the catalog
        // only has a cold Pending placeholder, resolve metadata synchronously
        // to match GNU's `lookup_image` (`src/xdisp.c:32444`).
        if matches!(lookup, super::image_catalog::ImageLookup::Pending(_))
            && let Some((resolved, diagnostics)) = eval.image_host_resolve_sync(request, limit)?
        {
            super::image::log_image_diagnostics(eval, diagnostics);
            match resolved {
                super::image_catalog::ImageSyncResolution::Ready(ready) => {
                    lookup = super::image_catalog::ImageLookup::Ready(ready);
                }
                super::image_catalog::ImageSyncResolution::LoadFailed(failed) => {
                    lookup = super::image_catalog::ImageLookup::Failed(failed);
                }
                super::image_catalog::ImageSyncResolution::TimedOut { .. }
                | super::image_catalog::ImageSyncResolution::Unsupported => {}
            }
        }

        if let super::image_catalog::ImageLookup::Failed(failed) = lookup {
            // GNU `lookup_image` (`src/image.c:3573-3614`) sets width/height to the
            // failed placeholder (fixnum :width/:height or 30x30) and skips :margin,
            // :relief, and :ascent (keeping DEFAULT_IMAGE_ASCENT = 50).
            // `produce_image_glyph` (`src/xdisp.c:32444`) guards `== 0` and clamps
            // negative widths to -1 (`src/xdisp.c:32529`); Neomacs's unsigned
            // `ImageLayoutExtent` intentionally returns zero extent for `<= 0`
            // (explicit divergence for negative `:width`/`:height`).
            let Some(extent) = failed.failed_extent().drawable_extent() else {
                return Ok(Some(ElementExtent {
                    advance: 0.0,
                    ascent: 0.0,
                    descent: 0.0,
                }));
            };
            let width = extent.width() as f32;
            let height = extent.height() as f32;
            // GNU `image_ascent` (`src/image.c:1921`) truncates `height * (50 / 100.0)`
            // to `int` (e.g. 31 -> ascent 15, descent 16).
            let ascent = (extent.height() / 2) as f32;
            return Ok(Some(ElementExtent {
                advance: width,
                ascent,
                descent: (height - ascent).max(0.0),
            }));
        }

        let placement = lookup.placement();

        // GNU's glyph arithmetic, for a whole (unsliced) image:
        //   it->pixel_width = img->width + 2 * img->hmargin
        //   it->ascent      = image_ascent (img->height + img->vmargin)
        //   it->descent     = img->height - ascent + 2 * img->vmargin
        // (`produce_image_glyph`, src/xdisp.c:32447-32463; `image_ascent`,
        // src/image.c:1887-1924.)
        let (hmargin, vmargin) = super::image::image_spec_margins(&spec);
        let (hmargin, vmargin) = (hmargin.max(0.0), vmargin.max(0.0));
        let image_width = placement.width().max(1) as f32;
        let image_height = placement.height().max(1) as f32;
        let width = image_width + 2.0 * hmargin;
        let height = image_height + 2.0 * vmargin;
        let ascent = super::image::image_spec_ascent(&spec)
            .resolve(image_height + vmargin, cell.ascent, cell.descent())
            .clamp(0.0, height);
        Ok(Some(ElementExtent {
            advance: width,
            ascent,
            descent: (height - ascent).max(0.0),
        }))
    })
}

/// One overlay string anchored at the scan position, with the metadata GNU's
/// `compare_overlay_entries` needs to interleave it among the other strings.
struct OverlayStringEntry {
    string: Value,
    overlay: Value,
    /// True for an `after-string`, false for a `before-string`.
    after_string_p: bool,
    priority: i64,
}

fn overlay_string_priority(overlay: Value) -> i64 {
    overlay
        .as_overlay_data()
        .and_then(|data| {
            neovm_value::plist::plist_get(data.plist, &Value::symbol("priority"))
                .and_then(|p| p.as_fixnum())
        })
        .unwrap_or(0)
}

/// Rust port of GNU `compare_overlay_entries` (`src/xdisp.c`), mirroring the
/// layout engine's `neovm_bridge::compare_overlay_entries`.  Orders the strings
/// into one visual sequence: different kinds → after-string in front of
/// before-string for *different* overlays but before-string in front of
/// after-string for the *same* overlay; same kind → before-strings sort by
/// increasing priority, after-strings by decreasing priority.
fn compare_overlay_string_entries(
    e1: &OverlayStringEntry,
    e2: &OverlayStringEntry,
) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    if e1.after_string_p != e2.after_string_p {
        if eq_value(&e1.overlay, &e2.overlay) {
            if e1.after_string_p {
                Ordering::Greater
            } else {
                Ordering::Less
            }
        } else if e1.after_string_p {
            Ordering::Less
        } else {
            Ordering::Greater
        }
    } else if e1.priority != e2.priority {
        if e1.after_string_p {
            e2.priority.cmp(&e1.priority)
        } else {
            e1.priority.cmp(&e2.priority)
        }
    } else {
        Ordering::Equal
    }
}

/// Collect the overlay strings anchored at buffer byte `pos`: `before-string`
/// of every overlay *starting* at `pos`, and `after-string` of every overlay
/// *ending* at `pos`.  Mirrors GNU `load_overlay_strings` (which scans overlays
/// starting or ending at the iterator position).  The entries are ordered by
/// `compare_overlay_string_entries`.  When `before` is false, only after-strings
/// are gathered (used at the scan end, where no buffer char follows).
fn collect_overlay_strings_at(buf: &Buffer, pos: usize, before: bool) -> Vec<OverlayStringEntry> {
    let bytepos = EmacsBytePos::new(pos);
    // Overlays starting or ending at `pos` may be zero-length (e.g. the vertico
    // completion overlay at point-max), so scan the [pos-1, pos+1) neighborhood
    // — exactly as the layout bridge's `overlay_strings_at` does — and then
    // filter by exact start/end below.
    let scan_range = EmacsByteRange::new(
        EmacsBytePos::new(pos.saturating_sub(1)),
        EmacsBytePos::new(pos + 1),
    );
    let mut overlay_ids = buf.overlays().overlays_in_emacs_byte_range(scan_range);
    // Deduplicate by object identity (`eq`), not `Value::eq` (Lisp `equal`).
    overlay_ids.sort_by_key(|v| v.bits());
    overlay_ids.dedup_by_key(|v| v.bits());

    let mut entries = Vec::new();
    for oid in overlay_ids {
        let priority = overlay_string_priority(oid);

        if before
            && buf.overlays().overlay_start_emacs_byte_pos(oid) == Some(bytepos)
            && let Some(val) = buf
                .overlays()
                .overlay_get_named(oid, Value::symbol("before-string"))
            && val.is_string()
        {
            entries.push(OverlayStringEntry {
                string: val,
                overlay: oid,
                after_string_p: false,
                priority,
            });
        }

        if buf.overlays().overlay_end_emacs_byte_pos(oid) == Some(bytepos)
            && let Some(val) = buf
                .overlays()
                .overlay_get_named(oid, Value::symbol("after-string"))
            && val.is_string()
        {
            entries.push(OverlayStringEntry {
                string: val,
                overlay: oid,
                after_string_p: true,
                priority,
            });
        }
    }

    // Stable insertion sort by `compare_overlay_string_entries`.  A manual sort
    // is used (not `sort_by`) because the comparator is NOT a total order — a
    // zero-length overlay carrying both a before- and an after-string can form a
    // comparison cycle that GNU's qsort tolerates but Rust's `sort_by` may
    // panic on.  Overlay-string counts at a position are tiny, so O(n^2) is fine.
    for i in 1..entries.len() {
        let mut j = i;
        while j > 0
            && compare_overlay_string_entries(&entries[j], &entries[j - 1])
                == std::cmp::Ordering::Less
        {
            entries.swap(j, j - 1);
            j -= 1;
        }
    }
    entries
}

/// State of GNU's `FROM` rewind (`move_it_by_lines` ->
/// `IT_POS_VALID_AFTER_MOVE_P` -> `move_it_to(FROM + string_from_display_prop_p)`,
/// `src/xdisp.c:10071, 11268-11347, 11511-11528, 11867-11912`) while scanning
/// elements anchored at `FROM`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FromRewindState {
    /// No pending mid-string rewind at `FROM`.
    None,
    /// A screen-line break (newline or soft wrap) landed mid-string inside an
    /// overlay string at `FROM` (`!IT_POS_VALID_AFTER_MOVE_P`,
    /// `string_from_display_prop_p == 0`): consume remaining overlay strings
    /// and any `invisible` or replacing `display` run at `FROM`, then reset to
    /// `x = 0` (keeping post-break baseline) before the first ordinary buffer
    /// character.
    MidOverlayString,
    /// A screen-line break landed mid-string inside a `display` string at
    /// `FROM` (either a buffer/overlay `display` property or a `display`
    /// property inside an overlay string — `!IT_POS_VALID_AFTER_MOVE_P`,
    /// `string_from_display_prop_p == 1`): consume through `FROM` (including
    /// the buffer char/display at `FROM` if still at `FROM`), then reset to
    /// `x = 0` (keeping post-break baseline) once `scan > FROM`.
    MidDisplayString,
}

/// Process the overlay before- and after-strings anchored at buffer byte `pos`,
/// folding each one's laid-out columns (and embedded newlines) into `state`.
/// Returns `true` if any overlay string was walked.
#[allow(clippy::too_many_arguments)]
fn process_overlay_strings_at(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    frame: FrameId,
    buffer_id: BufferId,
    pos: usize,
    prop_env: &mut MeasurePropEnv,
    at_origin_rewind: bool,
    from_rewind: &mut FromRewindState,
    state: &mut ScanState,
) -> Result<bool, Flow> {
    let Some((entries, buf_charpos1)) = eval.edit.buffers.get(buffer_id).and_then(|buf| {
        if buf.overlays().is_empty() {
            return None;
        }
        let entries = collect_overlay_strings_at(buf, pos, true);
        if entries.is_empty() {
            return None;
        }
        let charpos1 = buf
            .emacs_byte_pos_to_char_pos_clamped(EmacsBytePos::new(pos))
            .get() as i64
            + 1;
        Some((entries, charpos1))
    }) else {
        return Ok(false);
    };
    let root_scope = eval.save_specpdl_roots();
    for entry in &entries {
        if entry.string.is_heap_object() {
            eval.push_specpdl_root(entry.string);
        }
    }
    let outcome = (|| -> Result<bool, Flow> {
        for entry in entries {
            // Re-check per entry: at mid-line `FROM`, an earlier overlay string
            // ending in `\n` calls `reset_after_from_rewind(false)` and clears
            // `before_origin()`, switching `active_edge()` to `measure_edge`
            // while `rewind_probe` was still `None` before the loop.
            if at_origin_rewind && state.rewind_probe.is_none() {
                state.start_rewind_probe();
            }
            let breaks_before = state.rewind_break_count();
            let mid_display_break = walk_overlay_string(
                eval,
                frame,
                buffer_id,
                entry.string,
                buf_charpos1,
                prop_env,
                state,
            )?;
            if at_origin_rewind && state.rewind_break_count() > breaks_before {
                if !state.rewind_glyphs_after_last_break() {
                    // The last screen-line break ended right at the end of this
                    // overlay string: `IT_POS_VALID_AFTER_MOVE_P` holds at char 0
                    // of the next overlay string (or buffer `FROM`), so reset now.
                    state.reset_after_from_rewind(false);
                    *from_rewind = FromRewindState::None;
                } else if mid_display_break {
                    *from_rewind = FromRewindState::MidDisplayString;
                } else {
                    *from_rewind = FromRewindState::MidOverlayString;
                }
            }
        }
        Ok(true)
    })();
    if at_origin_rewind {
        state.stop_rewind_probe();
    }
    eval.restore_specpdl_roots(root_scope);
    outcome
}

/// Walk an overlay string character by character, folding it into `state`.
///
/// Returns `true` when the last screen-line break inside this overlay string
/// landed mid-string inside a nested `display` string (`string_from_display_prop_p
/// == 1` in GNU `move_it_by_lines`, `src/xdisp.c:11526`).
///
/// The string carries its OWN `invisible` and `display` text properties: an
/// invisible run is elided (or emits an ellipsis) under the buffer's
/// `buffer-invisibility-spec`, a `(space :align-to N)` / `(space :width N)`
/// advances/jumps the running column exactly like the same spec in buffer text
/// (resolved via the shared [`fallback_space_element`]), a fringe or margin
/// spec consumes the covered string chars with zero inline advance, a display
/// string emits its visible characters, and embedded newlines end the current
/// line (updating the max width) and reset the column to 0 — critical for the
/// multi-line vertico candidate after-string, whose widest line determines the
/// posframe width.  Other chars count as their display width.
#[allow(clippy::too_many_arguments)]
fn walk_overlay_string(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    frame: FrameId,
    buffer_id: BufferId,
    string: Value,
    buf_charpos1: i64,
    prop_env: &mut MeasurePropEnv,
    state: &mut ScanState,
) -> Result<bool, Flow> {
    let Some((schars, byte_len, multibyte)) = string
        .as_lisp_string()
        .map(|s| (s.schars(), s.as_bytes().len(), s.is_multibyte()))
    else {
        return Ok(false);
    };
    if schars == 0 {
        return Ok(false);
    }

    let skip_all_props =
        match neovm_value::value::borrow_string_text_properties_table_for_value(string) {
            None => prop_env.propertyless_has_no_display_or_invis(),
            Some(table) => prop_env.table_has_no_display_or_invis(table),
        };
    let mut next_prop_check_char = if skip_all_props { schars } else { 0usize };
    let mut mid_display_break = false;
    let mut char_index = 0usize; // 0-based char position into the string
    let mut byte_off = 0usize;
    while char_index < schars && byte_off < byte_len {
        if state.y_limit_reached() && state.rewind_probe.is_none() {
            return Ok(mid_display_break);
        }

        if char_index >= next_prop_check_char {
            // Fast O(1)/O(intervals) skip when `textget` is proven plain for
            // `display` and active `invisible` across this string or interval.
            match neovm_value::value::borrow_string_text_properties_table_for_value(string) {
                None => {
                    if prop_env.propertyless_has_no_display_or_invis() {
                        next_prop_check_char = schars;
                    }
                }
                Some(table) => {
                    if prop_env.table_has_no_display_or_invis(table) {
                        next_prop_check_char = schars;
                    } else {
                        let (plist, _, run_end) =
                            table.interval_plist_run_at_char_pos(CharPos0::new(char_index), schars);
                        if prop_env.plist_has_no_display_or_invis(plist) {
                            next_prop_check_char = run_end.get().max(char_index + 1);
                        }
                    }
                }
            }
        }

        let mut incoming_min_width = None;
        if char_index >= next_prop_check_char {
            // GNU `it_props[]` (`src/xdisp.c:1018-1019`) runs `handle_display_prop`
            // BEFORE `handle_invisible_prop` on overlay strings too.  A replacing
            // `display` spec covers its run before `invisible` is consulted, while
            // a non-replacing / `(when nil ...)` spec falls through to `invisible`
            // at the same char position.
            let (display_run, ran_lisp) = string_display_element_run(
                eval,
                frame,
                buffer_id,
                string,
                char_index,
                buf_charpos1,
                prop_env,
            )?;
            if ran_lisp {
                next_prop_check_char = 0;
            }
            match display_run {
                StringDisplayRunResolution::Replaced(element, run_end_char)
                    if run_end_char > char_index =>
                {
                    state.flush_min_width(eval, frame);
                    let is_text = matches!(element, DisplayElement::Text(_));
                    let b_before = state.rewind_break_count();
                    state.push_display_element(eval, frame, buffer_id, element, prop_env);
                    if state.rewind_break_count() > b_before {
                        mid_display_break = is_text && state.rewind_glyphs_after_last_break();
                    }
                    let Some(bytes) = string.as_lisp_string().map(|s| s.as_bytes()) else {
                        return Ok(mid_display_break);
                    };
                    // Skip the covered chars (advance both char and byte cursors).
                    let mut skip = run_end_char.min(schars) - char_index;
                    while skip > 0 && byte_off < bytes.len() {
                        let len = if multibyte {
                            neovm_value::emacs_char::string_char(&bytes[byte_off..])
                                .1
                                .max(1)
                        } else {
                            1
                        };
                        byte_off += len;
                        char_index += 1;
                        skip -= 1;
                    }
                    continue;
                }
                StringDisplayRunResolution::MinWidth(mw) => {
                    incoming_min_width = Some(mw);
                }
                StringDisplayRunResolution::None | StringDisplayRunResolution::Replaced(..) => {}
            }

            if prop_env.invis_active()
                && let Some((invisibility, run_end_char)) = string_invisible_measure_run(
                    eval,
                    buffer_id,
                    string,
                    char_index,
                    &prop_env.invisible_sym,
                    prop_env.invis_spec,
                    schars,
                )
                && run_end_char > char_index
            {
                if invisibility.shows_ellipsis() {
                    let b_before = state.rewind_break_count();
                    state.push_ellipsis();
                    if state.rewind_break_count() > b_before {
                        mid_display_break = false;
                    }
                }
                let Some(bytes) = string.as_lisp_string().map(|s| s.as_bytes()) else {
                    return Ok(mid_display_break);
                };
                let mut skip = run_end_char.min(schars) - char_index;
                while skip > 0 && byte_off < bytes.len() {
                    let len = if multibyte {
                        neovm_value::emacs_char::string_char(&bytes[byte_off..])
                            .1
                            .max(1)
                    } else {
                        1
                    };
                    byte_off += len;
                    char_index += 1;
                    skip -= 1;
                }
                state.last_code = None;
                continue;
            }
        }

        state.transition_min_width(eval, frame, incoming_min_width);
        let Some(bytes) = string.as_lisp_string().map(|s| s.as_bytes()) else {
            return Ok(mid_display_break);
        };
        if byte_off >= bytes.len() {
            break;
        }
        let (code, len) = if multibyte {
            let (code, len) = neovm_value::emacs_char::string_char(&bytes[byte_off..]);
            (code.code(), len.max(1))
        } else {
            (bytes[byte_off] as u32, 1)
        };
        let b_before = state.rewind_break_count();
        state.push_char(code, multibyte);
        if state.rewind_break_count() > b_before {
            mid_display_break = false;
        }
        byte_off += len;
        char_index += 1;
    }
    // GNU `src/xdisp.c:9195`: flush any still-active min-width run at overlay string end.
    state.flush_min_width(eval, frame);
    Ok(mid_display_break)
}

/// String-object analogue of [`display_element_run`]: the element an overlay
/// string's own `display` text property contributes at char position
/// `char_index`, with the position its run ends at and whether a `when` clause
/// evaluated Lisp.
///
/// `(space :align-to ...)` targets resolve lazily against live
/// `state.line_columns()` in `push_display_element`.  `run_end_char` is the
/// next `display`-property change in the string (the end of the covered run),
/// defaulting to the string length.
#[allow(clippy::too_many_arguments)]
fn string_display_element_run(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    frame: FrameId,
    buffer_id: BufferId,
    string: Value,
    char_index: usize,
    buf_charpos1: i64,
    prop_env: &mut MeasurePropEnv,
) -> Result<(StringDisplayRunResolution, bool), Flow> {
    let display_sym = prop_env.display_sym;
    // `get-text-property` on a string takes a 0-based char position.
    let Ok(display) = neovm_edit::emacs_core::textprop::builtin_get_text_property_in_state(
        eval.variables(),
        &eval.edit.buffers,
        &[Value::fixnum(char_index as i64), display_sym, string],
    ) else {
        return Ok((StringDisplayRunResolution::None, false));
    };
    if display.is_nil() {
        return Ok((StringDisplayRunResolution::None, false));
    }

    let (resolution, ran_lisp) = resolve_display_element(
        eval,
        frame,
        buffer_id,
        display,
        string,
        char_index as i64,
        buf_charpos1,
        prop_env,
    )?;
    let resolved = match resolution {
        DisplayResolution::None => return Ok((StringDisplayRunResolution::None, ran_lisp)),
        DisplayResolution::MinWidth(mw) => {
            return Ok((StringDisplayRunResolution::MinWidth(mw), ran_lisp));
        }
        DisplayResolution::Replaced(resolved) => resolved,
    };

    let schars = string.as_lisp_string().map(|s| s.schars()).unwrap_or(0);
    let run_end_char =
        neovm_edit::emacs_core::textprop::builtin_next_single_property_change_in_state(
            eval.variables(),
            &eval.edit.buffers,
            &[Value::fixnum(char_index as i64), display_sym, string],
        )
        .ok()
        .and_then(|v| match v.kind() {
            ValueKind::Fixnum(n) if n >= 0 => Some(n as usize),
            _ => None,
        })
        .unwrap_or(schars)
        .min(schars);

    Ok((
        StringDisplayRunResolution::Replaced(resolved.element, run_end_char),
        ran_lisp,
    ))
}

fn trim_window_text_to_non_empty_line_end(bytes: &[u8]) -> &[u8] {
    let mut last_nonblank = bytes.len();
    while last_nonblank > 0 && matches!(bytes[last_nonblank - 1], b' ' | b'\t' | b'\n' | b'\r') {
        last_nonblank -= 1;
    }
    if last_nonblank == 0 {
        return &bytes[..0];
    }

    let mut end = last_nonblank;
    while end < bytes.len() && matches!(bytes[end], b' ' | b'\t') {
        end += 1;
    }
    if end < bytes.len() && matches!(bytes[end], b'\n' | b'\r') {
        end += 1;
    }
    &bytes[..end]
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, EnumString, IntoStaticStr)]
#[strum(serialize_all = "kebab-case")]
// Variant names intentionally map to the Lisp symbols `mode-line`,
// `header-line`, and `tab-line`.
#[allow(clippy::enum_variant_names)]
enum WindowLineSelector {
    ModeLine,
    HeaderLine,
    TabLine,
}

impl WindowLineSelector {
    fn from_lisp_value(value: Value) -> Option<Self> {
        value
            .as_bare_symbol_name()
            .and_then(|name| name.parse().ok())
    }
}

/// GNU xdisp.c:12012-12048 adds only the requested, actually present bands.
/// Reuse the public height queries' measured chrome/fallback policy rather
/// than assuming each selector means one default-height mode line.
fn window_text_pixel_size_chrome_height(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    frame_id: FrameId,
    window_id: WindowId,
    buffer_id: BufferId,
    mode_lines: Value,
) -> Result<i64, Flow> {
    if mode_lines.is_nil() {
        return Ok(0);
    }
    let all = mode_lines.is_t();
    // GNU tests EQ: uninterned symbols with these names are not selectors.
    let selector = [
        WindowLineSelector::ModeLine,
        WindowLineSelector::HeaderLine,
        WindowLineSelector::TabLine,
    ]
    .into_iter()
    .find(|selector| {
        let name: &'static str = (*selector).into();
        mode_lines == Value::symbol(name)
    });
    if !all && selector.is_none() {
        return Ok(0);
    }
    // Presence is live, even when a prior snapshot still has nonzero heights.
    let presence = {
        let frames = eval.frame_manager();
        let frame = frames
            .get(frame_id)
            .ok_or_else(|| signal("error", vec![Value::string("Frame is not live")]))?;
        let window = frame
            .find_window(window_id)
            .ok_or_else(|| signal("error", vec![Value::string("Window is not live")]))?;
        let buffer = eval
            .edit
            .buffers
            .get(buffer_id)
            .ok_or_else(|| signal("error", vec![Value::string("Window buffer is not live")]))?;
        WindowChromePresence::resolve(
            window,
            buffer,
            frame,
            frames.is_minibuffer_window_id(window_id),
        )
    };
    let window = Value::make_window(window_id.0);
    let mut height = 0;
    for (selected, line) in [
        (WindowLineSelector::TabLine, WindowChromeLine::TabLine),
        (WindowLineSelector::HeaderLine, WindowChromeLine::HeaderLine),
        (WindowLineSelector::ModeLine, WindowChromeLine::ModeLine),
    ] {
        if !(all || selector == Some(selected)) || !presence.contains(line) {
            continue;
        }
        let measured = match selected {
            WindowLineSelector::ModeLine => {
                super::window_cmds::builtin_window_mode_line_height(eval, &[window])?
            }
            WindowLineSelector::HeaderLine => {
                super::window_cmds::builtin_window_header_line_height(eval, &[window])?
            }
            WindowLineSelector::TabLine => {
                super::window_cmds::builtin_window_tab_line_height(eval, &[window])?
            }
        };
        let measured = neovm_value::error::expect_fixnum(&measured)?;
        // A completed absent-band publication may still report zero after
        // the live format was enabled. GNU's text measurement renders that
        // band afresh; it does not reuse the public cached-height answer.
        // Until that measurement is available, preserve the existing default
        // font estimate only for this requested, live-present unmeasured band.
        let measured = if measured == 0 {
            eval.frame_manager()
                .get(frame_id)
                .ok_or_else(|| signal("error", vec![Value::string("Frame is not live")]))?
                .char_height
                .max(1.0) as i64
        } else {
            measured
        };
        height += measured;
    }
    Ok(height)
}

// ---------------------------------------------------------------------------
// Pure builtins
// ---------------------------------------------------------------------------

/// (format-mode-line &optional FORMAT FACE WINDOW BUFFER) -> string
///
/// Batch-compatible behavior: accepts 1..4 args and returns an empty string.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_format_mode_line(args: &[Value]) -> EvalResult {
    expect_args_range("format-mode-line", &args, 1, 4)?;
    if let Some(window) = args.get(2)
        && !window.is_nil()
    {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("windowp"), *window],
        ));
    }
    if let Some(buffer) = args.get(3)
        && !buffer.is_nil()
        && !buffer.is_buffer()
    {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("bufferp"), *buffer],
        ));
    }
    Ok(Value::string(""))
}

/// `(format-mode-line &optional FORMAT FACE WINDOW BUFFER)` evaluator-backed variant.
///
/// Handles string formats with %-construct expansion and list-based format
/// specs by recursively processing elements (symbols, strings, :eval, :propertize,
/// and conditional cons cells).
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
#[cfg(test)]
pub(crate) fn format_mode_line_from_state(
    vars: VariableView<'_>,
    dynamic: &[OrderedRuntimeBindingMap],
    frames: &crate::window::FrameManager,
    buffers: &mut neovm_edit::buffer::BufferManagerMut<'_>,
    processes: &neovm_eval::emacs_core::eval::data::process_state::ProcessManager,
    args: &[Value],
) -> Result<Option<Value>, Flow> {
    expect_args_range("format-mode-line", &args, 1, 4)?;
    validate_optional_window_designator_in_state(
        frames,
        args.get(2),
        crate::emacs_core::window_cmds::WindowDomain::Any,
    )?;
    validate_optional_buffer_designator_in_state(buffers, args.get(3))?;

    let target_buffer = resolve_mode_line_buffer_in_state(frames, args.get(2), args.get(3));
    let saved_buffer = buffers.current_buffer_id();
    if let Some(buffer_id) = target_buffer {
        buffers
            .switch_current_as_for_test(buffer_id, neovm_edit::buffer::BufferRecording::Unrecorded);
    }

    if args[0].is_nil() {
        if let Some(buffer_id) = saved_buffer {
            buffers.switch_current_as_for_test(
                buffer_id,
                neovm_edit::buffer::BufferRecording::Unrecorded,
            );
        }
        return Ok(Some(Value::string("")));
    }

    let format_val = args[0];
    let face_spec = resolve_mode_line_face_spec(
        &args,
        mode_line_window_is_selected(frames, args.get(2)),
        // Split-state test entry. It has no Context, so it cannot read the
        // dynamic `symbols-with-pos-enabled` binding.
        neovm_value::tagged::SymbolMode::Bare,
    );
    let pctx = build_mode_line_percent_context(
        frames,
        &**buffers,
        args.get(2),
        StoredTarget::NoProperties,
    );
    let mut result = ModeLineRendered::default();
    let needs_eval = format_mode_line_recursive_in_state(
        vars,
        dynamic,
        &*buffers,
        processes,
        &pctx,
        &format_val,
        &mut result,
        0,
        false,
    );

    if let Some(buffer_id) = saved_buffer {
        buffers
            .switch_current_as_for_test(buffer_id, neovm_edit::buffer::BufferRecording::Unrecorded);
    }

    if needs_eval {
        Ok(None)
    } else {
        Ok(Some(result.into_value(face_spec)))
    }
}

#[doc(hidden)]
pub fn builtin_format_mode_line_ctx(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    finish_format_mode_line_in_eval(eval, &args)
}

/// Render a mode-line format in GNU's `MODE_LINE_DISPLAY` mode.
///
/// This mirrors GNU's `display_mode_line` (xdisp.c:27911-27935) rather
/// than its `Fformat_mode_line` string API: the walker runs with
/// `mode_line_target = MODE_LINE_DISPLAY`, which makes `%-` expand to
/// dashes that fill the remaining row width (as opposed to the literal
/// `"--"` that string mode returns). The layout engine calls this
/// entry point directly (bypassing the Lisp-facing
/// `format-mode-line` builtin) when it needs a fully rendered TTY/GUI
/// mode-line row.
///
/// Arguments:
///
/// - `eval`: evaluator context (for risky-local lookup and `:eval` evaluation).
/// - `format_val`: the mode-line format expression — the buffer's
///   `mode-line-format` slot value, already resolved.
/// - `window`: target window (for %-spec position info).
/// - `buffer`: target buffer (for buffer-local percent specs).
/// - `target_cols`: the row width in character cells. `%-` fills to this width.
///
/// Returns the rendered string. The compatibility entry defers nonlocal exits
/// to Context's redisplay driver and returns an empty string for this row.
/// Use [`try_format_mode_line_for_display_with_sources`] to handle Flow directly.
pub fn format_mode_line_for_display(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    format_val: Value,
    window: Value,
    buffer: Value,
    target_cols: usize,
) -> Value {
    format_mode_line_for_display_with_sources(eval, format_val, window, buffer, target_cols)
        .into_value()
}

/// [`format_mode_line_for_display`] with GNU's per-glyph Lisp string source
/// identity retained for the layout/input pipeline.
pub fn format_mode_line_for_display_with_sources(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    format_val: Value,
    window: Value,
    buffer: Value,
    target_cols: usize,
) -> ModeLineDisplayOutput {
    format_mode_line_for_display_with_sources_policy(
        eval,
        format_val,
        window,
        buffer,
        target_cols,
        ModeLineEvalPolicy::AllowLisp,
    )
}

/// Callback-inhibited variant of [`format_mode_line_for_display_with_sources`]:
/// formats static strings, symbols, `%` specs, conditionals, and `:propertize`
/// normally, while skipping `(:eval FORM)` (treating it as `nil`) so no Lisp
/// runs during an exhaustion snapshot pass.
pub fn format_mode_line_for_display_with_sources_inhibit_lisp(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    format_val: Value,
    window: Value,
    buffer: Value,
    target_cols: usize,
) -> ModeLineDisplayOutput {
    format_mode_line_for_display_with_sources_policy(
        eval,
        format_val,
        window,
        buffer,
        target_cols,
        ModeLineEvalPolicy::InhibitLisp,
    )
}

fn format_mode_line_for_display_with_sources_policy(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    format_val: Value,
    window: Value,
    buffer: Value,
    target_cols: usize,
    eval_policy: ModeLineEvalPolicy,
) -> ModeLineDisplayOutput {
    if eval.has_mode_line_display_flow() {
        return ModeLineDisplayOutput::from_root_string(Value::string(""));
    }
    // GNU's enclosing window handler covers the safe evaluator's bindings
    // and unwind as well as its body. Register it before dispatch, so an
    // ordinary error cannot reach outer handler-bind callbacks or debugger.
    let condition_stack_base = (eval_policy == ModeLineEvalPolicy::AllowLisp
        && mode_line_flow_policy::enabled())
    .then(|| {
        let base = eval.condition_stack_len();
        eval.push_condition_frame(
            neovm_eval::emacs_core::eval::ConditionFrame::ConditionCase {
                conditions: Value::symbol(WellKnown::Error),
                resume: neovm_eval::emacs_core::eval::ResumeTarget::InterpreterConditionCase {
                    handler_index: 0,
                    condition_stack_base: base,
                },
            },
        );
        base
    });
    let result = {
        let _display_scope = ModeLineDisplayScope::enter(&eval.mode_line_output_owner());
        try_format_mode_line_display_with_policy(
            eval,
            format_val,
            window,
            buffer,
            ModeLineDisplayDestination::Rows {
                columns: DisplayColumn::new(target_cols),
            },
            eval_policy,
        )
    };
    if let Some(base) = condition_stack_base {
        eval.truncate_condition_stack(base);
    }
    match result {
        Ok(output) => output,
        Err(flow) => {
            if eval_policy == ModeLineEvalPolicy::AllowLisp {
                mode_line_flow_policy::handle_display_error(eval, flow);
            }
            ModeLineDisplayOutput::from_root_string(Value::string(""))
        }
    }
}

/// Fallible redisplay seam. Signals in `:eval` are logged and contribute nil;
/// throws and other nonlocal exits return only after all display scopes restore.
/// The compatibility adapter defers these exits to Context's redisplay driver.
pub fn try_format_mode_line_for_display_with_sources(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    format_val: Value,
    window: Value,
    buffer: Value,
    target_cols: usize,
) -> Result<ModeLineDisplayOutput, Flow> {
    let _display_scope = ModeLineDisplayScope::enter(&eval.mode_line_output_owner());
    try_format_mode_line_display_with_policy(
        eval,
        format_val,
        window,
        buffer,
        ModeLineDisplayDestination::Rows {
            columns: DisplayColumn::new(target_cols),
        },
        ModeLineEvalPolicy::AllowLisp,
    )
}

/// Whether a mode/header/tab-line formatter is currently executing Lisp.
/// This is independent of a deferred nonlocal exit from that formatter.
pub fn mode_line_display_active(eval: &neovm_eval::emacs_core::eval::Context) -> bool {
    eval.mode_line_output_owner().display_active()
}

/// Frame-title evaluation uses the same safe evaluator, but unlike actual
/// mode/header/tab lines GNU does not save match data around the title walker.
pub fn try_format_frame_title_for_display(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    format_val: Value,
    window: Value,
    buffer: Value,
    target_cols: usize,
) -> EvalResult {
    if !mode_line_flow_policy::enabled() {
        return Ok(format_mode_line_for_display(
            eval,
            format_val,
            window,
            buffer,
            target_cols,
        ));
    }
    try_format_mode_line_display(
        eval,
        format_val,
        window,
        buffer,
        ModeLineDisplayDestination::FrameTitle {
            frame_columns: DisplayColumn::new(target_cols),
        },
    )
    .map(ModeLineDisplayOutput::into_value)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum ModeLineEvalPolicy {
    #[default]
    AllowLisp,
    InhibitLisp,
}

#[derive(Clone, Copy)]
enum ModeLineDisplayDestination {
    Rows { columns: DisplayColumn },
    FrameTitle { frame_columns: DisplayColumn },
}

struct ModeLineRenderRequest<'input, T: mode_line_walk::WalkPolicy> {
    target: T,
    window: Option<&'input Value>,
    point_selection: mode_line_point::PointSelection,
    format: &'input Value,
    face: ModeLineFaceSpec,
    eval_policy: ModeLineEvalPolicy,
}

#[inline(always)]
fn render_mode_line_target<T: mode_line_walk::WalkPolicy>(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    request: ModeLineRenderRequest<'_, T>,
    selection: Option<&mut mode_line_flow_policy::FormatSelection>,
) -> Result<ModeLineDisplayOutput, Flow> {
    let mut pctx = build_mode_line_percent_context(
        &eval.frame_manager(),
        &eval.edit.buffers,
        request.window,
        request.target,
    );
    pctx.eval_policy = request.eval_policy;
    let (frames, buffers) = eval.frame_manager_and_buffer_view_mut();
    pctx.point
        .enter_context(frames, &buffers, request.point_selection);
    let mut rendered = ModeLineRendered::default();
    let _accumulator_roots = mode_line_gc::ScratchRoots::new();
    mode_line_walk::with_root_scope(eval, |eval| {
        for value in [pctx.frame_name, request.face.face].into_iter().flatten() {
            eval.push_specpdl_root(value);
        }
        format_mode_line_for_target(
            eval,
            &pctx,
            request.format,
            &mut rendered,
            0.into(),
            mode_line_string::Risk::Trusted,
            selection,
        )
        .map(|()| rendered.into_display_output(request.face))
    })
}

#[inline(always)]
fn try_format_mode_line_display(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    format_val: Value,
    window: Value,
    buffer: Value,
    destination: ModeLineDisplayDestination,
) -> Result<ModeLineDisplayOutput, Flow> {
    try_format_mode_line_display_with_policy(
        eval,
        format_val,
        window,
        buffer,
        destination,
        ModeLineEvalPolicy::AllowLisp,
    )
}

#[inline(always)]
fn try_format_mode_line_display_with_policy(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    format_val: Value,
    window: Value,
    buffer: Value,
    destination: ModeLineDisplayDestination,
    eval_policy: ModeLineEvalPolicy,
) -> Result<ModeLineDisplayOutput, Flow> {
    let save_match_data = match destination {
        ModeLineDisplayDestination::Rows { .. } => true,
        ModeLineDisplayDestination::FrameTitle { .. } => false,
    };
    let args = [format_val, Value::NIL, window, buffer];
    validate_optional_window_designator(
        eval,
        args.get(2),
        crate::emacs_core::window_cmds::WindowDomain::Any,
    )?;
    validate_optional_buffer_designator(eval, args.get(3))?;
    let saved_buffer = eval.edit.buffers.current_buffer_id();
    let mut title_selection = if !save_match_data && mode_line_flow_policy::enabled() {
        Some(mode_line_flow_policy::FormatSelection::enter(
            eval,
            Some(&window),
        )?)
    } else {
        None
    };
    let target_buffer = resolve_mode_line_buffer(eval, args.get(2), args.get(3));
    if let Some(buffer_id) = target_buffer {
        if let Err(flow) = eval.set_current_buffer_unrecorded(buffer_id) {
            if let Some(selection) = title_selection {
                selection.restore(eval);
            }
            if let Some(buffer_id) = saved_buffer {
                eval.restore_current_buffer_if_live(buffer_id);
            }
            return Err(flow);
        }
    }
    let saved_match_data =
        (save_match_data && mode_line_flow_policy::enabled()).then(|| eval.match_data.clone());
    let match_roots = mode_line_gc::ScratchRoots::new();
    if let Some(neovm_text::emacs_core::regex::SearchedString::Heap(searched)) = saved_match_data
        .as_ref()
        .and_then(Option::as_ref)
        .and_then(neovm_text::emacs_core::regex::MatchData::searched_string)
    {
        match_roots.pin(*searched);
    }

    // GNU `display_mode_lines` (xdisp.c) makes the window being redisplayed the
    // selected window before walking its mode/tab/header-line format, so that
    // `:eval` forms reading `(selected-window)` — e.g. the default
    // `tab-line-tabs-function` `tab-line-tabs-window-buffers` — operate on this
    // window rather than the globally selected one.  Without it every window's
    // tab line shows the selected window's buffer.
    let saved_window_selection = window.as_window_id().map(|wid| {
        eval.frame_manager_mut()
            .select_window_for_mode_line(WindowId(wid))
    });

    // GNU `display_mode_line` also runs with the buffer point set to the
    // window's `w->pointm`, so point-dependent specs (`%l`, `%c`, `(point)` in
    // `:eval`) reflect THIS window. Do it only for a window that is NOT the
    // originally-selected one: that window's live buffer point is already
    // correct and must not be clobbered. Without this, every window's mode line
    // showed the selected window's line/column (the layout temp-selects each
    // window here, which otherwise fools the "is selected" check).
    let saved_point = window.as_window_id().and_then(|wid| {
        let prev_selected = saved_window_selection
            .and_then(|(_, prev_frame_window)| prev_frame_window)
            .map(|(_, prev_window)| prev_window);
        if prev_selected == Some(WindowId(wid)) {
            return None;
        }
        let frame_id = eval.frame_manager().find_window_frame_id(WindowId(wid))?;
        let window_point = match eval
            .frame_manager()
            .get(frame_id)?
            .find_window(WindowId(wid))?
        {
            crate::window::Window::Leaf { point, .. } => *point,
            _ => return None,
        };
        let buffer_id = eval.edit.buffers.current_buffer_id()?;
        let buffer = eval.edit.buffers.get_mut(buffer_id)?;
        let saved = buffer.point_emacs_byte_pos();
        let target = buffer.char_pos_to_emacs_byte_pos_clamped(window_point.to_char_pos());
        buffer.goto_emacs_byte_pos(target);
        Some((buffer_id, saved))
    });

    let result_value = if format_val.is_nil() {
        Ok(ModeLineDisplayOutput::from_root_string(Value::string("")))
    } else {
        let face_spec = match destination {
            // GNU's redisplay path formats with FACE nil (display_mode_line
            // calls `Fformat_mode_line (format, Qnil, Qnil, Qnil)`,
            // src/xdisp.c:28192), so FACE `t` cannot occur here and the
            // selection answer is irrelevant.
            ModeLineDisplayDestination::Rows { .. } => {
                resolve_mode_line_face_spec(&args, false, eval.symbol_mode())
            }
            ModeLineDisplayDestination::FrameTitle { .. } => ModeLineFaceSpec {
                no_props: true,
                face: None,
            },
        };
        match destination {
            ModeLineDisplayDestination::Rows { columns } => render_mode_line_target(
                eval,
                ModeLineRenderRequest {
                    target: DisplayTarget::new(columns),
                    window: args.get(2),
                    point_selection: mode_line_point::PointSelection::CurrentBuffer,
                    format: &format_val,
                    face: face_spec,
                    eval_policy,
                },
                title_selection.as_mut(),
            ),
            ModeLineDisplayDestination::FrameTitle { frame_columns } => render_mode_line_target(
                eval,
                ModeLineRenderRequest {
                    target: StoredTarget::Title { frame_columns },
                    window: args.get(2),
                    point_selection: mode_line_point::PointSelection::CurrentBuffer,
                    format: &format_val,
                    face: face_spec,
                    eval_policy,
                },
                title_selection.as_mut(),
            ),
        }
    };

    if let Some((buffer_id, saved)) = saved_point
        && let Some(buffer) = eval.edit.buffers.get_mut(buffer_id)
    {
        buffer.goto_emacs_byte_pos(saved);
    }
    if let Some(saved) = saved_window_selection {
        eval.frame_manager_mut()
            .restore_selected_window_for_mode_line(saved);
    }
    if let Some(selection) = title_selection {
        selection.restore(eval);
    }
    if let Some(buffer_id) = saved_buffer {
        eval.restore_current_buffer_if_live(buffer_id);
    }
    if let Some(match_data) = saved_match_data {
        eval.match_data = match_data;
    }
    result_value
}

pub(crate) fn finish_format_mode_line_in_eval(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args_range("format-mode-line", args, 1, 4)?;
    validate_optional_window_designator(
        eval,
        args.get(2),
        crate::emacs_core::window_cmds::WindowDomain::Any,
    )?;
    validate_optional_buffer_designator(eval, args.get(3))?;

    let saved_buffer = eval.edit.buffers.current_buffer_id();
    // GNU compares WINDOW with `selected_window` before Fselect_window moves
    // the selection (src/xdisp.c:29059), so answer that question first.
    let window_is_selected = mode_line_window_is_selected(&eval.frame_manager(), args.get(2));
    let mut selection =
        if mode_line_flow_policy::enabled() && !args[0].is_nil() && !eval.noninteractive() {
            Some(mode_line_flow_policy::FormatSelection::enter(
                eval,
                args.get(2),
            )?)
        } else {
            None
        };
    let result = (|| {
        let target_buffer = resolve_mode_line_buffer(eval, args.get(2), args.get(3));
        if let Some(buffer_id) = target_buffer {
            eval.set_current_buffer_unrecorded(buffer_id)?;
        }
        let result = if args[0].is_nil() || eval.noninteractive() {
            Ok(Value::string(""))
        } else {
            let format_val = args[0];
            let face_spec =
                resolve_mode_line_face_spec(args, window_is_selected, eval.symbol_mode());
            let output_scope = ModeLineOutputScope::enter(eval, args)?;
            let point_selection = if mode_line_flow_policy::enabled() {
                mode_line_point::PointSelection::CurrentBuffer
            } else {
                mode_line_point::PointSelection::WindowSnapshot
            };
            render_mode_line_target(
                eval,
                ModeLineRenderRequest {
                    target: output_scope.target(),
                    window: args.get(2),
                    point_selection,
                    format: &format_val,
                    face: face_spec,
                    eval_policy: ModeLineEvalPolicy::AllowLisp,
                },
                selection.as_mut(),
            )
            .map(ModeLineDisplayOutput::into_value)
        };

        result
    })();
    if let Some(selection) = selection {
        selection.restore(eval);
    }
    if let Some(buffer_id) = saved_buffer {
        eval.restore_current_buffer_if_live(buffer_id);
    }
    result
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn finish_format_mode_line_in_state_with_eval(
    vars: VariableView<'_>,
    dynamic: &[OrderedRuntimeBindingMap],
    frames: &crate::window::FrameManager,
    buffers: &mut neovm_edit::buffer::BufferManagerMut<'_>,
    processes: &neovm_eval::emacs_core::eval::data::process_state::ProcessManager,
    args: &[Value],
    mut eval_form: impl FnMut(&Value, &neovm_edit::buffer::BufferManager) -> Result<Value, Flow>,
) -> EvalResult {
    // The compatibility callback must collect from the same active heap as
    // these split-state Values; the scratch registry carries its identity.
    // Its evaluator owns GNU's inhibit bindings and internal condition
    // barrier; this split seam applies the returned signal/nonlocal policy.
    let roots = mode_line_gc::ScratchRoots::new();
    for &arg in args {
        roots.pin(arg);
    }
    expect_args_range("format-mode-line", args, 1, 4)?;
    validate_optional_window_designator_in_state(
        frames,
        args.get(2),
        crate::emacs_core::window_cmds::WindowDomain::Any,
    )?;
    validate_optional_buffer_designator_in_state(buffers, args.get(3))?;

    let target_buffer = resolve_mode_line_buffer_in_state(frames, args.get(2), args.get(3));
    let saved_buffer = buffers.current_buffer_id();
    if let Some(buffer_id) = target_buffer {
        buffers
            .switch_current_as_for_test(buffer_id, neovm_edit::buffer::BufferRecording::Unrecorded);
    }

    let result = if args[0].is_nil() {
        Ok(Value::string(""))
    } else {
        let format_val = args[0];
        let face_spec = resolve_mode_line_face_spec(
            args,
            mode_line_window_is_selected(frames, args.get(2)),
            // Split-state test entry. It has no Context, so it cannot read the
            // dynamic `symbols-with-pos-enabled` binding.
            neovm_value::tagged::SymbolMode::Bare,
        );
        let pctx = build_mode_line_percent_context(
            frames,
            &**buffers,
            args.get(2),
            StoredTarget::NoProperties,
        );
        if let Some(face) = face_spec.face {
            roots.pin(face);
        }
        for value in [pctx.frame_name].into_iter().flatten() {
            roots.pin(value);
        }
        let mut result = ModeLineRendered::default();
        format_mode_line_recursive_in_state_with_eval_rooted(
            vars,
            dynamic,
            &*buffers,
            processes,
            &pctx,
            &format_val,
            &mut result,
            0,
            false,
            &mut eval_form,
            &roots,
        )
        .map(|()| result.into_value(face_spec))
    };

    if result.is_err() && !mode_line_flow_policy::enabled() {
        // Preserve the legacy callback's error exit while the fix is off.
        return result;
    }
    if let Some(buffer_id) = saved_buffer {
        buffers
            .switch_current_as_for_test(buffer_id, neovm_edit::buffer::BufferRecording::Unrecorded);
    }
    result
}

/// Fixed mode-line identities: GNU DEFSYM ids, constant and lock-free.
/// The enum is safe to share across concurrent mutators; it holds no Lisp
/// values or per-format mutable state, and the ids cannot change.
#[derive(Clone, Copy, Debug, strum::EnumIter)]
enum ModeLineSymbol {
    ModeName,
    DefaultDirectory,
    RiskyLocalVariable,
    InhibitRedisplay,
    InhibitQuit,
    Eval,
}

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
fn risky_local_variable_symbol_id() -> neovm_value::intern::SymId {
    ModeLineSymbol::RiskyLocalVariable.id()
}

impl ModeLineSymbol {
    #[inline]
    fn id(self) -> neovm_value::intern::SymId {
        use neovm_value::intern::WellKnown;

        match self {
            Self::ModeName => {
                static SYMBOL: WellKnown = WellKnown::ModeName;
                SYMBOL.id()
            }
            Self::DefaultDirectory => {
                static SYMBOL: WellKnown = WellKnown::DefaultDirectory;
                SYMBOL.id()
            }
            Self::RiskyLocalVariable => {
                static SYMBOL: WellKnown = WellKnown::RiskyLocalVariable;
                SYMBOL.id()
            }
            Self::InhibitRedisplay => {
                static SYMBOL: WellKnown = WellKnown::InhibitRedisplay;
                SYMBOL.id()
            }
            Self::InhibitQuit => {
                static SYMBOL: WellKnown = WellKnown::InhibitQuit;
                SYMBOL.id()
            }
            Self::Eval => {
                static SYMBOL: WellKnown = WellKnown::Eval;
                SYMBOL.id()
            }
        }
    }
}

/// The existing name-based read, specialized only for closed fixed keys.
/// Keep the buffer-local gate and owner-aware fallback identical to the
/// general helper; a cached identity is not a cached variable value.
#[inline]
fn mode_line_fixed_symbol_value_in_state(
    vars: VariableView<'_>,
    buffers: &neovm_edit::buffer::BufferManager,
    symbol: ModeLineSymbol,
) -> Option<Value> {
    vars.value_in_buffer(buffers.current_buffer(), symbol.id())
}

// Name-based baseline retained for fixed-key equivalence tests.
#[cfg(test)]
pub(crate) fn mode_line_symbol_value_in_state(
    vars: VariableView<'_>,
    _dynamic: &[OrderedRuntimeBindingMap],
    buffers: &neovm_edit::buffer::BufferManager,
    name: &str,
) -> Option<Value> {
    vars.value_in_buffer(buffers.current_buffer(), neovm_value::intern::intern(name))
}

fn mode_line_human_readable_size(mut quotient: usize) -> String {
    const POWER_LETTER: [char; 11] = ['\0', 'k', 'M', 'G', 'T', 'P', 'E', 'Z', 'Y', 'R', 'Q'];

    let mut tenths = None;
    let mut exponent = 0_usize;

    if quotient >= 1000 {
        let mut remainder: usize;
        loop {
            remainder = quotient % 1000;
            quotient /= 1000;
            exponent += 1;
            if quotient < 1000 {
                break;
            }
        }

        if quotient <= 9 {
            let rounded_tenths = remainder / 100;
            if remainder % 100 >= 50 {
                if rounded_tenths < 9 {
                    tenths = Some(rounded_tenths + 1);
                } else {
                    quotient += 1;
                    if quotient < 10 {
                        tenths = Some(0);
                    } else {
                        tenths = None;
                    }
                }
            } else {
                tenths = Some(rounded_tenths);
            }
        } else if remainder >= 500 {
            if quotient < 999 {
                quotient += 1;
            } else {
                quotient = 1;
                exponent += 1;
                tenths = Some(0);
            }
        }
    }

    let mut rendered = quotient.to_string();
    if let Some(tenths) = tenths {
        rendered.push('.');
        rendered.push(char::from(b'0' + tenths as u8));
    }
    let suffix = POWER_LETTER[exponent];
    if suffix != '\0' {
        rendered.push(suffix);
    }
    rendered
}

fn mode_line_process_status_in_state(
    buffers: &neovm_edit::buffer::BufferManager,
    processes: &neovm_eval::emacs_core::eval::data::process_state::ProcessManager,
) -> &'static str {
    let Some(buffer_id) = buffers.current_buffer_id() else {
        return "no process";
    };
    let Some(process_id) = processes.find_by_buffer_id(buffer_id) else {
        return "no process";
    };
    // GNU's `%s` is `Fsymbol_name (Fprocess_status (obj))`
    // (src/xdisp.c:29717-29725), so in GNU it harvests the child status like
    // every other `Fprocess_status` caller.  This frame holds
    // `&ProcessManager`, so it cannot; the hole is enumerated rather than
    // implicit -- see `process::UnrecordedStatusRead`.
    let Some(status) = processes.read_public_status_without_recording(
        neovm_eval::emacs_core::eval::data::process_state::UnrecordedStatusRead::ModeLinePercentS,
        process_id,
    ) else {
        return "no process";
    };
    status.as_bare_symbol_name().unwrap_or("no process")
}

#[cfg(test)]
fn mode_line_symbol_is_risky(obarray: &neovm_value::symbol::Obarray, name: &str) -> bool {
    obarray
        .get_property_id(intern(name), ModeLineSymbol::RiskyLocalVariable.id())
        .is_some_and(|value| !value.is_nil())
}

#[cfg(any(test, feature = "test-support"))]
fn mode_line_conditional_branch(cdr: Value, branch_is_then: bool) -> Option<Value> {
    if !cdr.is_cons() {
        return None;
    }
    if branch_is_then {
        return Some(cdr.cons_car());
    }
    let else_tail = cdr.cons_cdr();
    if else_tail.is_cons() {
        Some(else_tail.cons_car())
    } else {
        None
    }
}

/// Window and frame context for GNU-compatible mode-line percent specs.
///
/// Corresponds to the `struct window *w` and `struct frame *f` parameters
/// in GNU's `decode_mode_spec` (xdisp.c:29083).
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
struct ModeLinePercentContext<T: TargetPolicy = StoredTarget<'static>> {
    /// Identity reuse is scoped to this formatter pass and existing registry epoch.
    dynamic_symbols: std::cell::RefCell<mode_line_symbols::DynamicSymbols>,
    /// Internal zero-based character offset of the first visible character.
    /// Derived from GNU `marker_position(w->start)`, which is Lisp one-based.
    window_start: usize,
    /// Window end position (last visible character position).
    /// In GNU this is `BUF_Z(b) - w->window_end_pos`.
    window_end: usize,
    /// Frame name for `%F`.  GNU: `f->title` then `f->name` then "Emacs".
    frame_name: Option<Value>,
    /// Immutable class of the original format frame, not today's selection.
    /// Coding values themselves are read only at each native `%z`/`%Z` stop.
    coding_frame: mode_line_coding::CodingFrame,
    /// GNU's closed `mode_line_target` state.  This controls the target-specific
    /// `%-` expansion without letting an untyped optional width conflate string
    /// formatting with direct display formatting.
    target: T,
    /// Context walks read live PT and the original window's shared counter;
    /// read-only split entry points retain their isolated native snapshot.
    point: mode_line_point::PointContext,
    /// Whether `(:eval FORM)` executes Lisp or is treated as `nil`.
    eval_policy: ModeLineEvalPolicy,
}

impl Default for ModeLinePercentContext<StoredTarget<'static>> {
    fn default() -> Self {
        Self::new(StoredTarget::NoProperties)
    }
}

impl<T: TargetPolicy> ModeLinePercentContext<T> {
    fn new(target: T) -> Self {
        Self {
            dynamic_symbols: Default::default(),
            window_start: 0,
            window_end: 0,
            frame_name: None,
            coding_frame: mode_line_coding::CodingFrame::WindowSystem,
            target,
            point: mode_line_point::PointContext::default(),
            eval_policy: ModeLineEvalPolicy::AllowLisp,
        }
    }
}

/// Build a `ModeLinePercentContext` from frame/window/buffer state.
fn build_mode_line_percent_context<T: TargetPolicy>(
    frames: &crate::window::FrameManager,
    buffers: &neovm_edit::buffer::BufferManager,
    window_arg: Option<&Value>,
    target: T,
) -> ModeLinePercentContext<T> {
    let mut ctx = ModeLinePercentContext::new(target);

    // --- Frame name (GNU: f->title, f->name, "Emacs") ---
    if let Some(frame) = frames.selected_frame() {
        ctx.coding_frame = mode_line_coding::CodingFrame::from(frame);
        let title = frame.title_value();
        if title.is_string() {
            ctx.frame_name = Some(title);
        } else if frame.explicit_name || frame.effective_window_system().is_none() {
            let name = frame.name_value();
            if name.is_string() {
                ctx.frame_name = Some(name);
            }
        }
    }

    // --- Window start/end (GNU: w->start, BUF_Z(b) - w->window_end_pos) ---
    let resolved_window = resolve_mode_line_window(frames, window_arg);
    let context_buffer = resolved_window
        .and_then(|window| window.buffer_id())
        .and_then(|buffer_id| buffers.get(buffer_id))
        .or_else(|| buffers.current_buffer());
    if let Some(window) = resolved_window {
        if let crate::window::Window::Leaf {
            id,
            window_start,
            point,
            ..
        } = window
        {
            // Window positions are 1-indexed (Elisp convention); convert to
            // 0-indexed to match buffer begv/zv.
            ctx.window_start = window_start.to_char_pos().get();
            if let Some(buf) = context_buffer {
                let buffer_z = LispCharPos1::from_one_based_usize(
                    buf.point_max_char_pos().get().saturating_add(1),
                );
                ctx.window_end = window
                    .window_end_charpos(buffer_z)
                    .unwrap_or(buffer_z)
                    .to_one_based_usize();
                // GNU displays a window's mode line with the buffer point set to
                // that window's `w->pointm`, so `%l`/`%c` reflect THIS window.
                // The selected window's point is the live buffer point; a
                // non-selected window keeps its own stored point.
                let is_selected = frames
                    .selected_frame()
                    .is_some_and(|frame| frame.selected_window == *id);
                let point = if is_selected {
                    buf.point_emacs_byte_pos()
                } else {
                    buf.char_pos_to_emacs_byte_pos_clamped(point.to_char_pos())
                };
                let height = frames
                    .find_window_frame_id(*id)
                    .and_then(|frame_id| frames.get(frame_id))
                    .map(|frame| {
                        usize::try_from(window.total_lines(frame.char_height)).unwrap_or(0)
                    })
                    .unwrap_or(0);
                ctx.point = mode_line_point::PointContext::new(
                    buf,
                    *id,
                    window_start.to_char_pos(),
                    point,
                    height,
                    window.mode_line_base(),
                );
            } else {
                ctx.window_end = ctx.window_start;
            }
        }
    } else if let Some(buf) = context_buffer {
        // Fallback: use buffer positions when no window is available.
        ctx.window_start = 0;
        ctx.window_end = buf.point_max_char_pos().get();
    }

    ctx
}

/// Resolve the WINDOW argument to an actual Window reference.
fn resolve_mode_line_window<'a>(
    frames: &'a crate::window::FrameManager,
    window_arg: Option<&Value>,
) -> Option<&'a crate::window::Window> {
    // Try explicit window argument first.
    if let Some(windowish) = window_arg
        && !windowish.is_nil()
    {
        let wid = if let Some(id) = windowish.as_window_id() {
            Some(crate::window::WindowId(id))
        } else {
            windowish
                .as_fixnum()
                .filter(|&id| id >= 0)
                .map(|id| crate::window::WindowId(id as u64))
        };
        if let Some(wid) = wid {
            for fid in frames.frame_list() {
                if let Some(frame) = frames.get(fid)
                    && let Some(window) = frame.find_window(wid)
                {
                    return Some(window);
                }
            }
        }
    }

    // Fall back to selected window of selected frame.
    if let Some(frame) = frames.selected_frame() {
        let selected = frame.selected_window;
        return frame.find_window(selected);
    }

    None
}

/// Check if a directory path looks like a Tramp remote path.
///
/// Tramp paths match `/METHOD:...` where METHOD is a lowercase alpha string.
#[inline(always)]
fn is_remote_directory(dir: &str) -> bool {
    if !dir.starts_with('/') {
        return false;
    }
    let rest = &dir[1..];
    if let Some(colon_pos) = rest.find(':') {
        colon_pos >= 2 && rest[..colon_pos].bytes().all(|b| b.is_ascii_lowercase())
    } else {
        false
    }
}

fn mode_line_runtime_string(value: &Value) -> Option<String> {
    value
        .as_lisp_string()
        .map(|ls| neovm_value::emacs_char::to_utf8_lossy(ls.as_bytes()))
}

/// Compute GNU `percent99` — percentage capped at 99, rounded up.
fn percent99(n: usize, d: usize) -> usize {
    if d == 0 {
        return 0;
    }
    let pct = (100 * n).div_ceil(d);
    pct.min(99)
}

/// One range of formatted mode-line output that still originates in an exact
/// Lisp string object.
///
/// GNU keeps this association directly in every display glyph's `object` and
/// `charpos` fields.  Neomacs formats chrome before layout, so the formatter
/// returns this compact sidecar for layout to restore that provenance without
/// exposing VM objects through the renderer protocol.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ModeLineDisplaySourceSpan {
    output_start: usize,
    output_end: usize,
    source: Value,
    source_start: usize,
    boundary: ModeLineStringBoundary,
}

/// Property-stop provenance owned by one formatter accumulator. Mutators keep
/// independent accumulators; this metadata is immutable in published output.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ModeLineStringBoundary {
    Literal,
    DecodedPercent,
}

impl ModeLineDisplaySourceSpan {
    fn new(output_start: usize, output_end: usize, source: Value, source_start: usize) -> Self {
        Self {
            output_start,
            output_end,
            source,
            source_start,
            boundary: ModeLineStringBoundary::Literal,
        }
    }

    pub const fn output_start(self) -> usize {
        self.output_start
    }

    pub const fn output_end(self) -> usize {
        self.output_end
    }

    pub const fn source(self) -> Value {
        self.source
    }

    pub const fn source_start(self) -> usize {
        self.source_start
    }

    pub const fn source_position(self, output_position: usize) -> Option<usize> {
        if output_position < self.output_start || output_position >= self.output_end {
            return None;
        }
        Some(
            self.source_start
                .saturating_add(output_position - self.output_start),
        )
    }

    fn shifted_output(self, offset: usize) -> Self {
        Self {
            output_start: self.output_start.saturating_add(offset),
            output_end: self.output_end.saturating_add(offset),
            ..self
        }
    }
}

/// Fully formatted chrome text plus the original string identity of each
/// directly rendered segment.
#[derive(Clone, Debug)]
pub struct ModeLineDisplayOutput {
    value: Value,
    source_spans: Vec<ModeLineDisplaySourceSpan>,
}

impl ModeLineDisplayOutput {
    pub fn from_root_string(value: Value) -> Self {
        let source_spans = value
            .as_lisp_string()
            .map(|string| vec![ModeLineDisplaySourceSpan::new(0, string.schars(), value, 0)])
            .unwrap_or_default();
        Self {
            value,
            source_spans,
        }
    }

    pub const fn value(&self) -> Value {
        self.value
    }

    pub fn into_value(self) -> Value {
        self.value
    }

    pub fn source_spans(&self) -> &[ModeLineDisplaySourceSpan] {
        &self.source_spans
    }
}

/// Read once per process. The production selector is immutable plain data;
/// there is no retained Lisp state or per-mutator cache. A formatter uses a
/// source interval borrow only in its own synchronous, no-Lisp read span.
#[inline]
fn mode_line_prop_borrow_enabled() -> bool {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(enabled) = MODE_LINE_PROP_BORROW_OVERRIDE.with(std::cell::Cell::get) {
        return enabled;
    }
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        matches!(
            std::env::var("NEOMACS_MODE_LINE_PROP_BORROW")
                .ok()
                .map(|value| value.trim().to_ascii_lowercase())
                .as_deref(),
            Some("on" | "1" | "true" | "yes")
        )
    })
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static MODE_LINE_PROP_BORROW_OVERRIDE: std::cell::Cell<Option<bool>> =
        const { std::cell::Cell::new(None) };
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn set_mode_line_prop_borrow_for_test(enabled: Option<bool>) {
    MODE_LINE_PROP_BORROW_OVERRIDE.with(|cell| cell.set(enabled));
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn replace_mode_line_prop_borrow_for_test(enabled: Option<bool>) -> Option<bool> {
    MODE_LINE_PROP_BORROW_OVERRIDE.with(|cell| cell.replace(enabled))
}

/// Read a source's properties at the same point in the formatter walk as the
/// copied baseline. `read` never runs Lisp or keeps an interval-table borrow;
/// later `:eval` elements may therefore mutate the source normally. Appending
/// to the destination still copies the source plists through the existing
/// interval graft, so already-produced output never aliases the source.
#[inline]
fn with_mode_line_string_properties<R>(
    value: Value,
    read: impl FnOnce(&TextPropertyTable) -> R,
) -> Option<R> {
    if mode_line_prop_borrow_enabled() {
        borrow_string_text_properties_table_for_value(value).map(read)
    } else {
        get_string_text_properties_table_for_value(value)
            .as_ref()
            .map(read)
    }
}

/// The product always grafts directly. Unit tests retain the former two-step
/// operation as an explicit reference, absent from production code.
#[cfg(any(test, feature = "test-support"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
enum ModeLineSourceSliceTestMode {
    Production,
    TwoStepReference,
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    // Replace the existing override slot in place; do not add TLS storage.
    static MODE_LINE_PROP_SLICE_OVERRIDE: std::cell::Cell<ModeLineSourceSliceTestMode> =
        const { std::cell::Cell::new(ModeLineSourceSliceTestMode::Production) };
}

#[cfg(test)]
static_assertions::assert_eq_size!(
    std::cell::Cell<ModeLineSourceSliceTestMode>,
    std::cell::Cell<Option<bool>>
);
#[cfg(test)]
static_assertions::const_assert_eq!(
    std::mem::align_of::<std::cell::Cell<ModeLineSourceSliceTestMode>>(),
    std::mem::align_of::<std::cell::Cell<Option<bool>>>()
);

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn replace_mode_line_source_slice_test_mode(
    mode: ModeLineSourceSliceTestMode,
) -> ModeLineSourceSliceTestMode {
    MODE_LINE_PROP_SLICE_OVERRIDE.with(|cell| cell.replace(mode))
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn restore_mode_line_source_slice_test_mode(mode: ModeLineSourceSliceTestMode) {
    // A test guard cannot move to another thread. If that thread's TLS has
    // already retired, there is no live state to restore; Drop must not panic.
    let _ = MODE_LINE_PROP_SLICE_OVERRIDE.try_with(|cell| cell.set(mode));
}

/// Capture the same source range and preserve the existing interval partition,
/// publishing fresh destination roots before any later Lisp callback. The
/// canonical graft performs clipping and the single destination plist copy;
/// neither source descriptors nor borrowed plist spines escape this call.
#[inline]
fn append_mode_line_source_slice(
    target: &mut ModeLineRendered,
    source: &TextPropertyTable,
    range: CharRange,
    offset: CharLen,
) {
    #[cfg(test)]
    match MODE_LINE_PROP_SLICE_OVERRIDE.with(std::cell::Cell::get) {
        ModeLineSourceSliceTestMode::Production => {}
        ModeLineSourceSliceTestMode::TwoStepReference => {
            target.append_properties(&source.slice_char_range(range), offset);
            return;
        }
    }
    if let Some(roots) = &mut target.gc_roots {
        target
            .text_props
            .append_source_slice_at_char_offset_with_roots(source, range, offset, |value| {
                mode_line_gc::pin_accumulator_value(roots, value)
            });
    } else {
        target
            .text_props
            .append_source_slice_at_char_offset(source, range, offset);
    }
}

#[derive(Clone, Default)]
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
struct ModeLineRendered {
    /// Accumulated Emacs character codes (one entry per character). Storing
    /// codes rather than a `String` lets the mode line carry raw eight-bit and
    /// non-Unicode characters byte-faithfully — a Rust `String` cannot hold
    /// them, and the legacy storage-String round-trip that used to bridge the
    /// gap has been retired (issue #131).
    text: Vec<u32>,
    /// GNU string identity: multibyte iff any FORMAT INPUT was multibyte (the
    /// `concat' rule), never derived from the accumulated content.  Deriving
    /// it from the codes instead re-encoded every U+0080..U+00FF character
    /// whose code fits in a byte as a unibyte raw byte, which then displays
    /// as the octal escape `\NNN` -- issue #470's "dot turns into `\267`".
    multibyte: bool,
    text_props: TextPropertyTable,
    source_spans: Vec<ModeLineDisplaySourceSpan>,
    min_width_transitions: Vec<ModeLineMinWidthTransition>,
    /// The enclosing walk owns the scratch-root scope. Mutations publish new
    /// Lisp values there before any later element can evaluate Lisp.
    gc_roots: Option<mode_line_gc::AccumulatorRoots>,
    numeric_padding: mode_line_numeric_padding::PaddingRanges,
}

/// One `display (min-width WIDTH-SPEC)` run in GNU's direct mode-line
/// display stream.  `WIDTH-SPEC` identity is deliberately retained: GNU
/// partitions adjacent runs with `EQ`, not structural equality.
#[derive(Clone, Debug)]
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
struct ModeLineMinWidthRun {
    width_spec: Value,
    columns: usize,
    /// Source interval plist in insertion order (GNU's observable order).
    padding_properties: Vec<(Value, Value)>,
}

#[derive(Clone, Debug)]
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
struct ModeLineMinWidthTransition {
    output_start: usize,
    run: ModeLineMinWidthRun,
}

impl ModeLineMinWidthRun {
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
    fn width_spec(&self) -> Value {
        self.width_spec
    }

    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
    fn columns(&self) -> usize {
        self.columns
    }

    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
    fn padding_properties(&self) -> &[(Value, Value)] {
        &self.padding_properties
    }
}

impl ModeLineMinWidthTransition {
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
    fn output_start(&self) -> usize {
        self.output_start
    }

    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
    fn run(&self) -> &ModeLineMinWidthRun {
        &self.run
    }
}

/// Temporary iterator events owned by the current formatter call, not a cache
/// of Lisp state shared by mutators. Source values retain the existing roots.
enum ModeLineMinWidthEvent {
    Run(ModeLineMinWidthRun),
    StringBoundary(ModeLineDisplaySourceSpan),
}

/// Decode a `LispString` into its sequence of Emacs character codes. Multibyte
/// strings are scanned one Emacs character at a time (eight-bit characters
/// surface as `0x3FFF00+`); a unibyte string's high byte IS a raw byte, so it
/// surfaces as its byte8 character (`0x3FFF00+`), never as a plain Unicode
/// code -- GNU's `BYTE8_TO_CHAR` (src/character.h).  Byte identity then
/// survives any later multibyte promotion, exactly as GNU's `concat` keeps a
/// unibyte operand's raw bytes raw (`str_to_multibyte`).
fn mode_line_string_char_codes(string: &neovm_value::heap_types::LispString) -> Vec<u32> {
    let bytes = string.as_bytes();
    if string.is_multibyte() {
        let mut codes = Vec::new();
        let mut pos = 0;
        while pos < bytes.len() {
            codes.push(neovm_value::emacs_char::string_char_advance(bytes, &mut pos).code());
        }
        codes
    } else {
        bytes
            .iter()
            .map(|&b| neovm_value::emacs_char::unibyte_to_char(b))
            .collect()
    }
}

/// Build the final mode-line `LispString` from accumulated character codes: a
/// multibyte result encodes each code via `char_string` (byte8 characters take
/// GNU's overlong raw-byte form), a unibyte result maps each code straight to
/// a byte -- the low byte of a byte8 code IS its raw byte, so the `as u8` is
/// GNU's `CHAR_TO_BYTE8`.
fn mode_line_lisp_string_from_codes(
    codes: &[u32],
    multibyte: bool,
) -> neovm_value::heap_types::LispString {
    if multibyte {
        let mut bytes = Vec::new();
        for &code in codes {
            let mut buf = [0u8; neovm_value::emacs_char::MAX_MULTIBYTE_LENGTH];
            let len = neovm_value::emacs_char::char_string(code, &mut buf);
            bytes.extend_from_slice(&buf[..len]);
        }
        neovm_value::heap_types::LispString::from_emacs_bytes(bytes)
    } else {
        neovm_value::heap_types::LispString::from_unibyte(codes.iter().map(|&c| c as u8).collect())
    }
}

#[inline]
fn display_char_range(start: usize, end: usize) -> CharRange {
    CharRange::from_start_len(
        CharPos0::new(start),
        CharLen::new(end.saturating_sub(start)),
    )
}

#[derive(Clone, Copy)]
struct ModeLineFaceSpec {
    no_props: bool,
    face: Option<Value>,
}

impl ModeLineRendered {
    #[inline(always)]
    pub(crate) fn root_for_walk(&mut self) {
        if self.gc_roots.is_none() {
            self.gc_roots = Some(mode_line_gc::pin_rendered_scratch(self));
        }
    }

    fn pin_value(&mut self, value: Value) {
        if let Some(roots) = &mut self.gc_roots {
            mode_line_gc::pin_accumulator_value(roots, value);
        }
    }

    fn pin_properties(&mut self) {
        if let Some(roots) = &mut self.gc_roots {
            self.text_props.for_each_root(|value| {
                mode_line_gc::pin_accumulator_value(roots, value);
            });
        }
    }

    fn append_properties(&mut self, other: &TextPropertyTable, offset: CharLen) {
        if let Some(roots) = &mut self.gc_roots {
            self.text_props
                .append_shifted_at_char_offset_with_roots(other, offset, |value| {
                    mode_line_gc::pin_accumulator_value(roots, value)
                });
        } else {
            self.text_props.append_shifted_at_char_offset(other, offset);
        }
    }

    fn plain(text: impl AsRef<str>) -> Self {
        let mut rendered = Self::default();
        rendered.append_plain_utf8(text.as_ref());
        rendered
    }

    /// Native UTF-8 fields have no Lisp-string source or min-width sidecar.
    /// The caller owns the output exclusively; no reference or shared cache
    /// survives the append, and this operation cannot invoke Lisp.
    fn append_plain_utf8(&mut self, text: &str) -> CharRange {
        let start = CharPos0::new(self.char_len());
        self.multibyte |= text.chars().any(|ch| !ch.is_ascii());
        self.text.extend(text.chars().map(u32::from));
        CharRange::new(start, CharPos0::new(self.char_len()))
    }

    fn append_rendered(&mut self, other: &Self) {
        let char_offset = self.char_len();
        self.multibyte |= other.multibyte;
        self.numeric_padding
            .append_shifted(&other.numeric_padding, char_offset);
        self.text.extend_from_slice(&other.text);
        self.append_properties(&other.text_props, CharLen::new(char_offset));
        for span in &other.source_spans {
            self.pin_value(span.source());
        }
        for transition in &other.min_width_transitions {
            self.pin_value(transition.run.width_spec);
            for &(name, value) in &transition.run.padding_properties {
                self.pin_value(name);
                self.pin_value(value);
            }
        }
        self.source_spans.extend(
            other
                .source_spans
                .iter()
                .copied()
                .map(|span| span.shifted_output(char_offset)),
        );
        self.min_width_transitions
            .extend(
                other
                    .min_width_transitions
                    .iter()
                    .cloned()
                    .map(|transition| ModeLineMinWidthTransition {
                        output_start: transition.output_start.saturating_add(char_offset),
                        ..transition
                    }),
            );
    }

    fn record_source_span(
        &mut self,
        output_start: usize,
        output_end: usize,
        source: Value,
        source_start: usize,
    ) {
        if output_start >= output_end || !source.is_string() {
            return;
        }
        if let Some(previous) = self.source_spans.last_mut()
            && previous.source == source
            && previous.boundary == ModeLineStringBoundary::Literal
            && previous.output_end == output_start
            && previous
                .source_start
                .saturating_add(previous.output_end - previous.output_start)
                == source_start
        {
            previous.output_end = output_end;
            return;
        }
        self.pin_value(source);
        self.source_spans.push(ModeLineDisplaySourceSpan::new(
            output_start,
            output_end,
            source,
            source_start,
        ));
    }

    fn append_lisp_string_text(&mut self, string: &neovm_value::heap_types::LispString) {
        self.multibyte |= string.is_multibyte();
        self.text.extend(mode_line_string_char_codes(string));
    }

    pub(crate) fn append_string_value_preserving_props(&mut self, value: &Value) {
        match value.as_lisp_string() {
            Some(string) => {
                let char_offset = self.char_len();
                self.append_lisp_string_text(string);
                self.record_source_span(char_offset, self.char_len(), *value, 0);
                with_mode_line_string_properties(*value, |props| {
                    self.append_properties(props, CharLen::new(char_offset));
                });
            }
            None => {
                let Some(text) = value.as_utf8_str() else {
                    return;
                };
                let char_offset = self.char_len();
                self.multibyte |= text.chars().any(|c| !c.is_ascii());
                self.text.extend(text.chars().map(|c| c as u32));
                self.record_source_span(char_offset, self.char_len(), *value, 0);
            }
        }
    }

    fn append_string_or_char_value_preserving_props(&mut self, value: &Value) {
        if value.is_string() {
            self.append_string_value_preserving_props(value);
        } else if let Some(ch) = value.as_char() {
            self.multibyte |= !ch.is_ascii();
            self.text.push(ch as u32);
        }
    }

    fn append_decoded_string_or_char_value_preserving_props(&mut self, value: &Value) {
        let first_span = self.source_spans.len();
        self.append_string_or_char_value_preserving_props(value);
        // GNU display_string bypasses property stops for a decoded Lisp string
        // (%m). Decoded C strings (%F/%Z) also do not reseat a Lisp-string stop;
        // retain their source identity without inventing such a boundary.
        for span in &mut self.source_spans[first_span..] {
            span.boundary = ModeLineStringBoundary::DecodedPercent;
        }
    }

    fn append_string_char_slice_preserving_props(
        &mut self,
        value: &Value,
        start_char: usize,
        end_char: usize,
    ) {
        if start_char >= end_char {
            return;
        }
        match value.as_lisp_string() {
            Some(string) => {
                let char_offset = self.char_len();
                // GNU `substring' semantics: the slice keeps the SOURCE
                // string's multibyte flag even when the taken range is pure
                // ASCII.
                self.multibyte |= string.is_multibyte();
                self.text.extend(
                    mode_line_string_char_codes(string)
                        .into_iter()
                        .skip(start_char)
                        .take(end_char - start_char),
                );
                self.record_source_span(char_offset, self.char_len(), *value, start_char);
                with_mode_line_string_properties(*value, |props| {
                    append_mode_line_source_slice(
                        self,
                        props,
                        display_char_range(start_char, end_char),
                        CharLen::new(char_offset),
                    );
                });
            }
            None => {
                let Some(text) = value.as_utf8_str() else {
                    return;
                };
                let char_offset = self.char_len();
                self.multibyte |= text.chars().any(|c| !c.is_ascii());
                self.text.extend(
                    text.chars()
                        .skip(start_char)
                        .take(end_char - start_char)
                        .map(|c| c as u32),
                );
                self.record_source_span(char_offset, self.char_len(), *value, start_char);
                if value.is_string() {
                    with_mode_line_string_properties(*value, |props| {
                        append_mode_line_source_slice(
                            self,
                            props,
                            display_char_range(start_char, end_char),
                            CharLen::new(char_offset),
                        );
                    });
                }
            }
        }
    }

    #[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
    fn char_len(&self) -> usize {
        self.text.len()
    }

    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
    fn text(&self) -> &[u32] {
        &self.text
    }

    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
    fn text_props(&self) -> &TextPropertyTable {
        &self.text_props
    }

    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
    fn source_spans(&self) -> &[ModeLineDisplaySourceSpan] {
        &self.source_spans
    }

    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
    fn min_width_transitions(&self) -> &[ModeLineMinWidthTransition] {
        &self.min_width_transitions
    }

    fn slice_chars(&self, precision: usize) -> Self {
        Self {
            gc_roots: None,
            // A truncation, not a re-derivation: keep the source identity,
            // like GNU `substring'.
            multibyte: self.multibyte,
            numeric_padding: self.numeric_padding.clipped(precision),
            text: self.text.iter().take(precision).copied().collect(),
            text_props: self
                .text_props
                .slice_char_range(display_char_range(0, precision)),
            source_spans: self
                .source_spans
                .iter()
                .copied()
                .filter(|span| span.output_start < precision)
                .map(|span| ModeLineDisplaySourceSpan {
                    output_end: span.output_end.min(precision),
                    ..span
                })
                .collect(),
            min_width_transitions: self
                .min_width_transitions
                .iter()
                .filter(|transition| transition.output_start < precision)
                .cloned()
                .collect(),
        }
    }

    fn pad_plain_spaces(&mut self, padding_chars: usize) {
        if padding_chars == 0 {
            return;
        }
        self.text
            .extend(std::iter::repeat_n(' ' as u32, padding_chars));
    }

    fn materialize_display_min_width(&mut self, props: Value) {
        let Some(min_width) = mode_line_display_min_width(props) else {
            return;
        };
        let current_width = self.char_len();
        if current_width < min_width.columns {
            self.pad_plain_spaces(min_width.columns - current_width);
        }
    }

    pub(crate) fn note_display_min_width_transition(&mut self, props: Value) {
        let Some(mut run) = mode_line_display_min_width(props) else {
            return;
        };
        if self.text.is_empty() {
            return;
        }

        if mode_line_numeric_padding::enabled() {
            self.min_width_transitions.clear();
            let text_props = &self.text_props;
            let transitions = &mut self.min_width_transitions;
            let roots = &mut self.gc_roots;
            self.numeric_padding
                .for_each_unmarked_range(self.text.len(), |range| {
                    let mut next_run = run.clone();
                    next_run.padding_properties =
                        text_props.get_properties_ordered_at_char_pos(CharPos0::new(range.start));
                    if let Some(roots) = roots.as_mut() {
                        mode_line_gc::pin_accumulator_value(roots, next_run.width_spec);
                        for &(name, value) in &next_run.padding_properties {
                            mode_line_gc::pin_accumulator_value(roots, name);
                            mode_line_gc::pin_accumulator_value(roots, value);
                        }
                    }
                    transitions.push(ModeLineMinWidthTransition {
                        output_start: range.start,
                        run: next_run,
                    });
                });
            return;
        }

        // The outer :propertize owns the resulting display property over this
        // entire subtree, so any nested min-width markers it overwrote are no
        // longer observable by GNU's iterator.
        self.min_width_transitions.clear();
        run.padding_properties = self
            .text_props
            .get_properties_ordered_at_char_pos(CharPos0::ZERO);
        self.pin_value(run.width_spec);
        for &(name, value) in &run.padding_properties {
            self.pin_value(name);
            self.pin_value(value);
        }
        self.min_width_transitions.push(ModeLineMinWidthTransition {
            output_start: 0,
            run,
        });
    }

    fn apply_propertize_properties<T: TargetPolicy>(&mut self, props: Value, _target: &T) {
        match T::PROPERTY_APPLICATION {
            PropertyApplication::MaterializeThenOverlay => {
                self.materialize_display_min_width(props);
                self.overlay_properties(props);
            }
            PropertyApplication::OverlayThenDisplayWidths => {
                self.overlay_properties(props);
                self.note_display_min_width_transition(props);
            }
        }
    }

    /// Reproduce GNU `display_min_width`: changing min-width identity closes
    /// an active run. With numeric provenance enabled, ordinary Lisp-string
    /// stops follow the source-position/EQ closing rule; decoded percent text,
    /// synthetic numeric padding and end of stream do not invent a stop.
    fn realize_display_min_width_transitions(&mut self) {
        let transitions = std::mem::take(&mut self.min_width_transitions);
        let Some(first) = transitions.first().cloned() else {
            return;
        };

        if mode_line_numeric_padding::enabled() {
            self.realize_display_min_width_string_boundaries(transitions);
            return;
        }

        let mut active = first;
        let mut inserted = 0usize;
        for next in transitions.into_iter().skip(1) {
            if next.run.width_spec.bits() == active.run.width_spec.bits() {
                continue;
            }

            let mut next_start = next.output_start.saturating_add(inserted);
            let run_width = next_start.saturating_sub(active.output_start);
            if run_width < active.run.columns {
                let padding = active.run.columns - run_width;
                self.insert_min_width_padding(next_start, padding, &active.run.padding_properties);
                inserted = inserted.saturating_add(padding);
                next_start = next_start.saturating_add(padding);
            }
            active = ModeLineMinWidthTransition {
                output_start: next_start,
                run: next.run,
            };
        }
    }

    fn realize_display_min_width_string_boundaries(
        &mut self,
        transitions: Vec<ModeLineMinWidthTransition>,
    ) {
        // Source spans identify actual display_string Lisp-string boundaries.
        // Numeric field-width spaces have no source span, so they must keep an
        // inherited min-width run active until the next string is encountered.
        let mut events: Vec<(usize, ModeLineMinWidthEvent)> = transitions
            .into_iter()
            .map(|transition| {
                (
                    transition.output_start,
                    ModeLineMinWidthEvent::Run(transition.run),
                )
            })
            .collect();
        for span in &self.source_spans {
            if span.boundary == ModeLineStringBoundary::DecodedPercent {
                continue;
            }
            let has_min_width = self
                .text_props
                .get_property_at_char_pos(
                    CharPos0::new(span.output_start),
                    Value::symbol("display"),
                )
                .and_then(mode_line_display_spec_min_width)
                .is_some();
            if !has_min_width {
                events.push((
                    span.output_start,
                    ModeLineMinWidthEvent::StringBoundary(*span),
                ));
            }
        }
        events.sort_by_key(|(start, _)| *start);

        let mut active: Option<ModeLineMinWidthTransition> = None;
        let mut inserted = 0usize;
        for (start, event) in events {
            let run = match event {
                ModeLineMinWidthEvent::Run(run) => Some(run),
                ModeLineMinWidthEvent::StringBoundary(span) => {
                    if span.source_start > 0 {
                        let predecessor = with_mode_line_string_properties(span.source, |props| {
                            props.get_property_at_char_pos(
                                CharPos0::new(span.source_start - 1),
                                Value::symbol("display"),
                            )
                        })
                        .flatten()
                        .and_then(mode_line_display_spec_min_width);
                        if !matches!((&active, predecessor), (Some(previous), Some(width))
                            if previous.run.width_spec.bits() == width.width_spec.bits())
                        {
                            continue;
                        }
                    }
                    None
                }
            };
            if let (Some(previous), Some(next)) = (&active, &run)
                && previous.run.width_spec.bits() == next.width_spec.bits()
            {
                continue;
            }
            let mut next_start = start.saturating_add(inserted);
            if let Some(previous) = active.take() {
                let run_width = next_start.saturating_sub(previous.output_start);
                if run_width < previous.run.columns {
                    let padding = previous.run.columns - run_width;
                    self.insert_min_width_padding(
                        next_start,
                        padding,
                        &previous.run.padding_properties,
                    );
                    inserted = inserted.saturating_add(padding);
                    next_start = next_start.saturating_add(padding);
                }
            }
            active = run.map(|run| ModeLineMinWidthTransition {
                output_start: next_start,
                run,
            });
        }
    }

    fn insert_min_width_padding(
        &mut self,
        at: usize,
        columns: usize,
        properties: &[(Value, Value)],
    ) {
        if columns == 0 {
            return;
        }
        let at = at.min(self.text.len());
        self.numeric_padding.insert_unmarked(at, columns);
        self.text
            .splice(at..at, std::iter::repeat_n(' ' as u32, columns));
        self.text_props
            .adjust_for_insert_at_char_pos(CharPos0::new(at), CharLen::new(columns));
        // `put_property_in_char_range` prepends, so reversed source order
        // leaves the synthetic stretch in the source's own order.
        for &(name, value) in properties.iter().rev() {
            // The synthetic stretch inherits appearance, but it is not itself
            // another min-width source run.
            if !name.is_bare_symbol_named("display") {
                self.text_props.put_property_in_char_range(
                    display_char_range(at, at.saturating_add(columns)),
                    name,
                    value,
                );
            }
        }

        let mut shifted = Vec::with_capacity(self.source_spans.len().saturating_add(1));
        for span in std::mem::take(&mut self.source_spans) {
            if span.output_end <= at {
                shifted.push(span);
            } else if span.output_start >= at {
                shifted.push(span.shifted_output(columns));
            } else {
                // Keep the inserted padding synthetic even in the unlikely
                // event that a source span crosses a transition boundary.
                shifted.push(ModeLineDisplaySourceSpan {
                    output_end: at,
                    ..span
                });
                shifted.push(ModeLineDisplaySourceSpan {
                    output_start: at.saturating_add(columns),
                    output_end: span.output_end.saturating_add(columns),
                    source_start: span
                        .source_start
                        .saturating_add(at.saturating_sub(span.output_start)),
                    ..span
                });
            }
        }
        self.source_spans = shifted;
    }

    fn overlay_properties(&mut self, props: Value) {
        if self.text.is_empty() {
            return;
        }
        let Some(items) = list_to_vec(&props) else {
            return;
        };
        for chunk in items.chunks(2) {
            if chunk.len() != 2 {
                continue;
            }
            let end = self.char_len();
            self.numeric_padding.for_each_unmarked_range(end, |range| {
                self.text_props.put_property_in_char_range(
                    display_char_range(range.start, range.end),
                    chunk[0],
                    chunk[1],
                );
            });
        }
        self.pin_properties();
    }

    fn overlay_property_map(&mut self, props: Vec<(Value, Value)>) {
        if self.text.is_empty() || props.is_empty() {
            return;
        }
        overlay_mode_line_property_map(
            &mut self.text_props,
            CharRange::from_start_len(CharPos0::ZERO, CharLen::new(self.text.len())),
            &props,
        );
        self.pin_properties();
    }

    /// Install Fformat_mode_line's FACE argument on every character.
    ///
    /// GNU `store_mode_line_string` (src/xdisp.c:28924-28934 for generated
    /// text, 28945-28971 for captured source strings) starts from the source
    /// plist, takes the string's own `face` when present, appends the FACE
    /// argument to it (`list2 (face, mode_line_string_face)`), and
    /// `plist_put`s the result (28932, 28966).  `plist_put` keeps an
    /// existing key at its source position and appends a new key after the
    /// last complete pair (src/fns.c), so the FACE argument lands LAST --
    /// never first.  A `nil` value is indistinguishable from an absent one
    /// to GNU's `plist_get`, so it is treated as absent here.
    fn apply_default_face(&mut self, face: Value) {
        if self.text.is_empty() {
            return;
        }

        let face_prop = Value::symbol("face");
        let end = self.char_len();
        let intervals = self.text_props.intervals_snapshot();
        let mut cursor = 0;

        for interval in intervals {
            let start = interval.start.min(end);
            let interval_end = interval.end.min(end);

            if cursor < start {
                self.text_props.put_property_appending_new_in_char_range(
                    display_char_range(cursor, start),
                    face_prop,
                    face,
                );
            }

            if start < interval_end {
                let existing = interval
                    .properties
                    .get(&face_prop)
                    .copied()
                    .filter(|existing| !existing.is_nil());
                let merged_face = existing
                    .map(|existing| Value::list(vec![existing, face]))
                    .unwrap_or(face);
                self.text_props.put_property_appending_new_in_char_range(
                    display_char_range(start, interval_end),
                    face_prop,
                    merged_face,
                );
                cursor = interval_end;
            }

            if cursor >= end {
                break;
            }
        }

        if cursor < end {
            self.text_props.put_property_appending_new_in_char_range(
                display_char_range(cursor, end),
                face_prop,
                face,
            );
        }
    }

    fn into_display_output(mut self, face_spec: ModeLineFaceSpec) -> ModeLineDisplayOutput {
        self.realize_display_min_width_transitions();
        // GNU string identity follows the format INPUTS (the `concat' rule:
        // multibyte iff any argument is multibyte), never the content.  The
        // old content heuristic (`any(code > 0xFF)`) re-encoded every
        // U+0080..U+00FF character -- whose code fits in one byte -- as a
        // unibyte raw byte, and a raw byte displays as the octal escape
        // `\NNN' (src/xdisp.c:8649-8662): issue #470's "dot turns into
        // `\267`" between mode-line re-evaluations.
        let multibyte = self.multibyte;
        if face_spec.no_props {
            return ModeLineDisplayOutput {
                value: Value::heap_string(mode_line_lisp_string_from_codes(&self.text, multibyte)),
                source_spans: self.source_spans,
            };
        }
        if let Some(face) = face_spec.face {
            self.apply_default_face(face);
        }
        let value = Value::heap_string(mode_line_lisp_string_from_codes(&self.text, multibyte));
        if value.is_string() {
            set_string_text_properties_table_for_value(value, self.text_props);
        }
        ModeLineDisplayOutput {
            value,
            source_spans: self.source_spans,
        }
    }

    fn into_value(self, face_spec: ModeLineFaceSpec) -> Value {
        self.into_display_output(face_spec).into_value()
    }

    fn apply_element_attribution(&mut self, range: CharRange, attribution: ElementAttribution) {
        if range.is_empty() {
            return;
        }
        attribution.apply_to_table(&mut self.text_props, range);
        self.pin_properties();
    }
}

fn mode_line_display_min_width(props: Value) -> Option<ModeLineMinWidthRun> {
    let items = list_to_vec(&props)?;
    for chunk in items.chunks(2) {
        if chunk.len() != 2 || !chunk[0].is_bare_symbol_named("display") {
            continue;
        }
        if let Some(run) = mode_line_display_spec_min_width(chunk[1]) {
            return Some(run);
        }
    }
    None
}

fn mode_line_display_spec_min_width(value: Value) -> Option<ModeLineMinWidthRun> {
    let spec = neovm_eval::emacs_core::eval::data::display_spec::display_min_width_spec(value)?;
    Some(ModeLineMinWidthRun {
        width_spec: spec.width_spec(),
        columns: mode_line_display_width_chars(spec.width_spec())?,
        padding_properties: Vec::new(),
    })
}

fn mode_line_display_width_chars(value: Value) -> Option<usize> {
    if let Some(width) = value.as_fixnum().filter(|width| *width > 0) {
        return Some(width as usize);
    }
    if let Some(width) = value.as_float().filter(|width| *width > 0.0) {
        return Some(width.ceil() as usize);
    }
    if value.is_cons() {
        return mode_line_display_width_chars(value.cons_car());
    }
    None
}

/// GNU's `no_props` test: an integer FACE means the value string carries no
/// text properties at all (src/xdisp.c:29024, 29087).
fn mode_line_face_suppresses_properties(args: &[Value]) -> bool {
    args.get(1).is_some_and(|face| face.is_fixnum())
}

/// GNU Fformat_mode_line's FACE argument (src/xdisp.c:29044-29062).
///
/// `nil` and the symbol `default` mean the default face and add no `face`
/// property.  `t` means the face the window's mode line currently uses:
/// `mode-line-active` when the WINDOW argument is the selected window and
/// `mode-line-inactive` otherwise.  GNU compares the decoded WINDOW with
/// `selected_window` BEFORE `Fselect_window` moves the selection
/// (src/xdisp.c:29059), which is why the caller passes the answer in rather
/// than re-reading the selection after entering the format walk.
fn qdefault_eq(face: Value, mode: neovm_value::tagged::SymbolMode) -> bool {
    // GNU `Qdefault` (`src/xdisp.c:29046` `EQ (face, Qdefault)`). `default` is a
    // well-known seed, so `WellKnown::id` stays the position-mapped id across a
    // pdump restore (`intern/mod.rs` seed prefix). A `OnceLock` filled before
    // that restore would keep the pre-restore id.
    neovm_value::value::eq_value_swp(
        &face,
        &Value::from_sym_id(WellKnown::Default.id()),
        matches!(mode, neovm_value::tagged::SymbolMode::Positioned),
    )
}

fn resolve_mode_line_face_spec(
    args: &[Value],
    window_is_selected: bool,
    mode: neovm_value::tagged::SymbolMode,
) -> ModeLineFaceSpec {
    let face = args.get(1).copied().unwrap_or(Value::NIL);
    let no_props = mode_line_face_suppresses_properties(args);
    let face = if no_props || face.is_nil() || qdefault_eq(face, mode) {
        None
    } else if face.is_t() {
        Some(Value::symbol(if window_is_selected {
            WellKnown::ModeLineActive
        } else {
            WellKnown::ModeLineInactive
        }))
    } else {
        Some(face)
    };
    ModeLineFaceSpec { no_props, face }
}

/// Whether the mode line's WINDOW argument names the selected window, with
/// GNU's `decode_any_window` default (nil means the selected window).
fn mode_line_window_is_selected(
    frames: &crate::window::FrameManager,
    window_arg: Option<&Value>,
) -> bool {
    let Some(window) = resolve_mode_line_window(frames, window_arg) else {
        return false;
    };
    frames
        .selected_frame()
        .is_some_and(|frame| frame.selected_window == window.id())
}

/// GNU xdisp.c display_mode_element's final field-width padding has no
/// inherited :propertize properties. Percent fields still use the original
/// helper because their store_mode_line_string padding inherits source props.
fn append_mode_line_numeric_segment(
    result: &mut ModeLineRendered,
    rendered: &ModeLineRendered,
    field_width: i64,
    precision: i64,
) {
    if !mode_line_numeric_padding::enabled() {
        append_mode_line_rendered_segment(result, rendered, field_width, precision);
        return;
    }
    let mut segment = if precision > 0 {
        rendered.slice_chars(precision as usize)
    } else {
        rendered.clone()
    };
    let start = segment.char_len();
    if field_width > 0 && (start as i64) < field_width {
        segment.pad_plain_spaces((field_width - start as i64) as usize);
        segment.numeric_padding.mark(start..segment.char_len());
    }
    result.append_rendered(&segment);
}

fn append_mode_line_rendered_segment(
    result: &mut ModeLineRendered,
    rendered: &ModeLineRendered,
    field_width: i64,
    precision: i64,
) {
    let mut segment = if precision > 0 {
        rendered.slice_chars(precision as usize)
    } else {
        rendered.clone()
    };
    let rendered_len = segment.char_len() as i64;
    if field_width > 0 && rendered_len < field_width {
        segment.pad_plain_spaces((field_width - rendered_len) as usize);
    }
    result.append_rendered(&segment);
}

/// Apply the source format's interval plist so the destination ends in the
/// source's own order. `put_property_in_char_range` mirrors GNU
/// `add_properties`, which PREPENDS each new key; feeding the pairs in
/// reverse therefore produces source order in the destination, which is what
/// GNU's format-mode-line pipeline exposes through `object-intervals` /
/// `text-properties-at`. Existing keys keep their position (replace in
/// place).
fn overlay_mode_line_property_map(
    table: &mut TextPropertyTable,
    range: CharRange,
    properties: &[(Value, Value)],
) {
    if range.is_empty() {
        return;
    }
    for &(name, value) in properties.iter().rev() {
        table.put_property_in_char_range(range, name, value);
    }
}

#[cfg(any(test, feature = "test-support"))]
#[derive(Clone, Copy, Debug, Default)]
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
enum ModeLinePlainFieldPath {
    #[default]
    Direct,
    Temporary,
}

// Reuses the existing test-only selector slot; no product TLS or runtime
// measurement selector. The guard restores the previous path on every exit.
#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static MODE_LINE_PLAIN_FIELD_OVERRIDE: std::cell::Cell<ModeLinePlainFieldPath> =
        const { std::cell::Cell::new(ModeLinePlainFieldPath::Direct) };
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn set_mode_line_plain_field_for_test(
    path: ModeLinePlainFieldPath,
) -> ModeLinePlainFieldPath {
    MODE_LINE_PLAIN_FIELD_OVERRIDE.with(|cell| cell.replace(path))
}

#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub(crate)))]
fn append_mode_line_percent_string_spec(
    result: &mut ModeLineRendered,
    spec: &str,
    props_at_percent: &[(Value, Value)],
    field_width: i64,
) {
    #[cfg(any(test, feature = "test-support"))]
    match MODE_LINE_PLAIN_FIELD_OVERRIDE.with(std::cell::Cell::get) {
        ModeLinePlainFieldPath::Direct => {}
        ModeLinePlainFieldPath::Temporary => {
            append_mode_line_percent_segment(
                result,
                ModeLineRendered::plain(spec),
                props_at_percent,
                field_width,
            );
            return;
        }
    }

    let emitted = result.append_plain_utf8(spec);
    // The parser's nonpositive width means no minimum. Convert once at this
    // boundary; every position and length below is measured in characters.
    let minimum = CharLen::new(usize::try_from(field_width).unwrap_or_default());
    let padding = minimum.saturating_sub(emitted.len());
    result.pad_plain_spaces(padding.get());
    let field_len = emitted.len().add_len(padding);
    let mut properties = TextPropertyTable::new();
    overlay_mode_line_property_map(
        &mut properties,
        CharRange::from_start_len(CharPos0::ZERO, field_len),
        props_at_percent,
    );
    // Keep the same local property graft, even for an empty field/map: its
    // mutation/syntax ticks and newly copied plist roots are observable by
    // later formatter elements. Native fields add no source/min-width record.
    result.append_properties(&properties, CharLen::new(emitted.start().get()));
}

fn append_mode_line_percent_segment(
    result: &mut ModeLineRendered,
    mut segment: ModeLineRendered,
    props_at_percent: &[(Value, Value)],
    field_width: i64,
) {
    let rendered_len = segment.char_len() as i64;
    if field_width > 0 && rendered_len < field_width {
        segment.pad_plain_spaces((field_width - rendered_len) as usize);
    }
    // GNU applies the source format string's properties to the entire
    // expanded field, including spaces introduced by `%12b`-style padding.
    // Inner rendered values still do not donate their properties to padding.
    segment.overlay_property_map(props_at_percent.to_vec());
    result.append_rendered(&segment);
}

fn append_mode_line_percent_lisp_text_spec(
    result: &mut ModeLineRendered,
    value: &Value,
    props_at_percent: &[(Value, Value)],
    field_width: i64,
) {
    let mut segment = ModeLineRendered::default();
    segment.append_decoded_string_or_char_value_preserving_props(value);
    append_mode_line_percent_segment(result, segment, props_at_percent, field_width);
}

#[allow(clippy::too_many_arguments)] // split evaluator state avoids aliasing the full Context
#[cfg(any(test, feature = "test-support"))]
fn append_mode_line_string_in_state<T: TargetPolicy>(
    vars: VariableView<'_>,
    dynamic: &[OrderedRuntimeBindingMap],
    buffers: &neovm_edit::buffer::BufferManager,
    processes: &neovm_eval::emacs_core::eval::data::process_state::ProcessManager,
    command_loop_depth: usize,
    pctx: &ModeLinePercentContext<T>,
    result: &mut ModeLineRendered,
    value: &Value,
    literal: bool,
) {
    append_mode_line_string_with_point_access(
        vars,
        CodingAccess::SplitState,
        dynamic,
        buffers,
        processes,
        command_loop_depth,
        pctx,
        result,
        value,
        ModeLineLiteral::from(literal),
        NoModeLineNativeFieldLimit,
        &mut mode_line_point::Access::Snapshot,
    );
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ModeLineLiteral {
    Literal,
    Expand,
}

impl From<bool> for ModeLineLiteral {
    fn from(literal: bool) -> Self {
        if literal { Self::Literal } else { Self::Expand }
    }
}

/// Parsed native percent minimum width, before a stored target applies its
/// character/column budget. Construction preserves the nonnegative i64 domain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
struct ModeLineNativeFieldWidth(i64);

static_assertions::assert_eq_size!(ModeLineNativeFieldWidth, i64);
static_assertions::assert_impl_all!(ModeLineNativeFieldWidth: Copy, Send, Sync);

impl ModeLineNativeFieldWidth {
    const ZERO: Self = Self(0);
    const MAX: Self = Self(i64::MAX);

    fn append_decimal_digit(self, digit: DecimalDigit) -> Self {
        Self(
            self.0
                .saturating_mul(10)
                .saturating_add(i64::from(digit.value())),
        )
    }

    fn is_empty(self) -> bool {
        self == Self::ZERO
    }

    fn exceeds_char_len(self, length: CharLen) -> bool {
        Self::try_from(length).is_ok_and(|length| self.0 > length.0)
    }

    #[cfg(target_pointer_width = "32")]
    fn cap_to_platform_character_domain(self) -> Self {
        Self(self.0.min(i64::from(u32::MAX)))
    }
}

impl From<ModeLineNativeFieldWidth> for i64 {
    fn from(width: ModeLineNativeFieldWidth) -> Self {
        width.0
    }
}

impl TryFrom<ModeLineNativeFieldWidth> for CharLen {
    type Error = std::num::TryFromIntError;

    fn try_from(width: ModeLineNativeFieldWidth) -> Result<Self, Self::Error> {
        usize::try_from(width.0).map(Self::new)
    }
}

impl TryFrom<CharLen> for ModeLineNativeFieldWidth {
    type Error = std::num::TryFromIntError;

    fn try_from(length: CharLen) -> Result<Self, Self::Error> {
        i64::try_from(length.get()).map(Self)
    }
}

trait ModeLineNativeFieldLimit {
    fn cap(&self, field_width: ModeLineNativeFieldWidth) -> ModeLineNativeFieldWidth;

    #[inline(always)]
    fn store_width(&self, field_width: ModeLineNativeFieldWidth) -> ModeLineNativeFieldWidth {
        field_width
    }
}

struct NoModeLineNativeFieldLimit;

impl ModeLineNativeFieldLimit for NoModeLineNativeFieldLimit {
    #[inline(always)]
    fn cap(&self, field_width: ModeLineNativeFieldWidth) -> ModeLineNativeFieldWidth {
        // Retain the character-domain bound on 32-bit targets; 64-bit native
        // output needs no conversion. Stored targets own their CharLen cap.
        #[cfg(target_pointer_width = "32")]
        let field_width = field_width.cap_to_platform_character_domain();
        field_width
    }
}

fn append_mode_line_string_in_eval_with_field_limit<T: TargetPolicy>(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    pctx: &ModeLinePercentContext<T>,
    result: &mut ModeLineRendered,
    value: &Value,
    literal: ModeLineLiteral,
    limit: impl ModeLineNativeFieldLimit,
) {
    let command_loop_depth = eval.recursive_command_loop_depth();
    let (obarray, owner, frames, buffers, processes, coding_systems) = eval.mode_line_inputs_mut();
    let vars = VariableView::new(obarray, owner);
    let mut access = mode_line_point::Access::Live(frames);
    append_mode_line_string_with_point_access(
        vars,
        CodingAccess::Registry(coding_systems),
        &[],
        buffers,
        processes,
        command_loop_depth,
        pctx,
        result,
        value,
        literal,
        limit,
        &mut access,
    );
}

#[allow(clippy::too_many_arguments)]
fn append_mode_line_string_with_point_access<T: TargetPolicy>(
    vars: VariableView<'_>,
    coding: CodingAccess<'_>,
    dynamic: &[OrderedRuntimeBindingMap],
    buffers: &neovm_edit::buffer::BufferManager,
    processes: &neovm_eval::emacs_core::eval::data::process_state::ProcessManager,
    command_loop_depth: usize,
    pctx: &ModeLinePercentContext<T>,
    result: &mut ModeLineRendered,
    value: &Value,
    literal: ModeLineLiteral,
    limit: impl ModeLineNativeFieldLimit,
    point_access: &mut mode_line_point::Access<'_>,
) {
    // `%` is ASCII (0x25), which can never appear as a UTF-8 continuation or
    // lead byte, so scanning the raw bytes detects format specs without a lossy
    // decode and stays byte-faithful for raw-unibyte literal segments.
    let has_percent = if let Some(string) = value.as_lisp_string() {
        string.as_bytes().contains(&b'%')
    } else if let Some(text) = value.as_utf8_str() {
        text.contains('%')
    } else {
        return;
    };
    if literal == ModeLineLiteral::Literal || !has_percent {
        result.append_string_value_preserving_props(value);
    } else {
        expand_mode_line_percent_in_state(
            vars,
            coding,
            dynamic,
            buffers,
            processes,
            command_loop_depth,
            pctx,
            value,
            result,
            point_access,
            limit,
        );
    }
}

/// GNU FOR_EACH_TAIL_SAFE's Brent checkpoints, without signaling or quitting.
/// Evaluator-backed walkers root the checkpoint separately from the current
/// tail so detaching it cannot let collection reuse its address.
struct ModeLineTailCycle {
    checkpoint: usize,
    remaining: usize,
    period: usize,
}

impl ModeLineTailCycle {
    fn new(tail: Value) -> Self {
        Self {
            checkpoint: tail.bits(),
            remaining: 2,
            period: 2,
        }
    }

    fn step(&mut self, tail: Value, mut update_checkpoint: impl FnMut(Value)) -> bool {
        self.remaining -= 1;
        if self.remaining == 0 {
            self.period = self.period.saturating_mul(2);
            self.remaining = self.period;
            self.checkpoint = tail.bits();
            update_checkpoint(tail);
            false
        } else {
            tail.bits() == self.checkpoint
        }
    }
}

/// Recursively process a mode-line format spec, appending output to `result`.
///
/// FORMAT can be:
/// - A string: expand %-constructs (%b, %f, %*, %l, %c, %p, etc.)
/// - A symbol: look up its value, recursively format
/// - A list: process each element in sequence
/// - `(:eval FORM)`: evaluate FORM, use result as format
/// - `(:propertize ELT PROPS...)`: process ELT and apply text properties
/// - A cons `(SYMBOL . REST)`: if SYMBOL's value is non-nil, process REST
fn format_mode_line_for_target<T: mode_line_walk::WalkPolicy>(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    pctx: &ModeLinePercentContext<T>,
    format: &Value,
    result: &mut ModeLineRendered,
    depth: mode_line_string::ElementDepth,
    risk: mode_line_string::Risk,
    selection: Option<&mut mode_line_flow_policy::FormatSelection>,
) -> Result<(), Flow> {
    mode_line_walk::walk(
        eval,
        pctx,
        format,
        result,
        depth,
        T::initial_controls(risk),
        selection,
    )
    .map(|_| ())
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn format_mode_line_for_stored_target(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    pctx: &ModeLinePercentContext,
    format: &Value,
    result: &mut ModeLineRendered,
    depth: mode_line_string::ElementDepth,
    risk: mode_line_string::Risk,
) -> Result<(), Flow> {
    format_mode_line_for_target(eval, pctx, format, result, depth, risk, None)
}

#[allow(dead_code, clippy::too_many_arguments)] // split-state mode-line compatibility seam
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn format_mode_line_recursive_in_state(
    vars: VariableView<'_>,
    dynamic: &[OrderedRuntimeBindingMap],
    buffers: &neovm_edit::buffer::BufferManager,
    processes: &neovm_eval::emacs_core::eval::data::process_state::ProcessManager,
    pctx: &ModeLinePercentContext<StoredTarget<'_>>,
    format: &Value,
    result: &mut ModeLineRendered,
    depth: usize,
    risky: bool,
) -> bool {
    let obarray = vars.obarray();
    if depth > 20 {
        return false;
    }

    match format.kind() {
        ValueKind::Nil => {}

        ValueKind::String => append_mode_line_string_in_state(
            vars, dynamic, buffers, processes, 0, pctx, result, format, false,
        ),

        ValueKind::Fixnum(_) => {}

        _ if format.is_bare_symbol() => {
            // GNU xdisp.c:28438-28468 — symbol branch of display_mode_element.
            // No special case for mode-line-front-space or
            // mode-line-end-spaces; see the note on the equivalent
            // branch in `format_mode_line_recursive`.
            if let Some(symbol) = format
                .as_bare_symbol_id()
                .map(mode_line_symbols::ResolvedModeLineSymbol::from)
                && let Some((symbol, val)) =
                    { symbol.value(vars, buffers).map(|value| (symbol, value)) }
                && !val.is_nil()
            {
                if val.is_string() {
                    append_mode_line_string_in_state(
                        vars, dynamic, buffers, processes, 0, pctx, result, &val, true,
                    );
                } else if format_mode_line_recursive_in_state(
                    vars,
                    dynamic,
                    buffers,
                    processes,
                    pctx,
                    &val,
                    result,
                    depth + 1,
                    risky || !symbol.is_risky(obarray),
                ) {
                    return true;
                }
            }
        }

        _ if format.is_cons() => {
            let car = format.cons_car();
            let cdr = format.cons_cdr();

            if car.is_bare_symbol_named(":eval") {
                if risky {
                    return false;
                }
                return true;
            }

            if car.is_bare_symbol_named(":propertize") {
                if risky {
                    return false;
                }
                if cdr.is_cons() {
                    let elt = cdr.cons_car();
                    let mut nested = ModeLineRendered::default();
                    let needs_eval = format_mode_line_recursive_in_state(
                        vars,
                        dynamic,
                        buffers,
                        processes,
                        pctx,
                        &elt,
                        &mut nested,
                        depth + 1,
                        risky,
                    );
                    nested.apply_propertize_properties(cdr.cons_cdr(), &pctx.target);
                    result.append_rendered(&nested);
                    return needs_eval;
                }
                return false;
            }

            if let Some(lim) = car.as_fixnum() {
                let mut nested = ModeLineRendered::default();
                let needs_eval = format_mode_line_recursive_in_state(
                    vars,
                    dynamic,
                    buffers,
                    processes,
                    pctx,
                    &cdr,
                    &mut nested,
                    depth + 1,
                    risky,
                );
                append_mode_line_numeric_segment(
                    result,
                    &nested,
                    if lim > 0 { lim } else { 0 },
                    if lim < 0 { -lim } else { 0 },
                );
                return needs_eval;
            }

            if car.is_bare_symbol() && !car.is_bare_symbol_named("t") {
                let branch = if car
                    .as_bare_symbol_id()
                    .map(mode_line_symbols::ResolvedModeLineSymbol::from)
                    .and_then(|symbol| symbol.value(vars, buffers))
                    .is_some_and(|value| value.is_truthy())
                {
                    mode_line_conditional_branch(cdr, true)
                } else {
                    mode_line_conditional_branch(cdr, false)
                };
                if let Some(branch) = branch {
                    return format_mode_line_recursive_in_state(
                        vars,
                        dynamic,
                        buffers,
                        processes,
                        pctx,
                        &branch,
                        result,
                        depth + 1,
                        risky,
                    );
                }
                return false;
            }

            let mut tail = *format;
            let mut cycle = ModeLineTailCycle::new(tail);
            while tail.is_cons() {
                let element = tail.cons_car();
                if format_mode_line_recursive_in_state(
                    vars,
                    dynamic,
                    buffers,
                    processes,
                    pctx,
                    &element,
                    result,
                    depth + 1,
                    risky,
                ) {
                    return true;
                }
                tail = tail.cons_cdr();
                if cycle.step(tail, |_| {}) {
                    break;
                }
            }
        }

        _ => {
            result.append_string_value_preserving_props(format);
        }
    }

    false
}

#[allow(clippy::too_many_arguments)] // split-state mode-line compatibility seam
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn format_mode_line_recursive_in_state_with_eval_rooted(
    vars: VariableView<'_>,
    dynamic: &[OrderedRuntimeBindingMap],
    buffers: &neovm_edit::buffer::BufferManager,
    processes: &neovm_eval::emacs_core::eval::data::process_state::ProcessManager,
    pctx: &ModeLinePercentContext<StoredTarget<'_>>,
    format: &Value,
    result: &mut ModeLineRendered,
    depth: usize,
    risky: bool,
    eval_form: &mut impl FnMut(&Value, &neovm_edit::buffer::BufferManager) -> Result<Value, Flow>,
    roots: &mode_line_gc::ScratchRoots,
) -> Result<(), Flow> {
    let obarray = vars.obarray();
    if depth > 20 {
        return Ok(());
    }
    roots.pin(*format);
    result.root_for_walk();

    match format.kind() {
        ValueKind::Nil => {}

        ValueKind::String => append_mode_line_string_in_state(
            vars, dynamic, buffers, processes, 0, pctx, result, format, false,
        ),

        ValueKind::Fixnum(_) => {}

        _ if format.is_bare_symbol() => {
            // GNU xdisp.c:28438-28468 — symbol branch of display_mode_element.
            // No special case for mode-line-front-space or
            // mode-line-end-spaces; they are ordinary symbols whose
            // value must be resolved and recursed on.
            if let Some(symbol) = format
                .as_bare_symbol_id()
                .map(mode_line_symbols::ResolvedModeLineSymbol::from)
                && let Some((symbol, val)) =
                    { symbol.value(vars, buffers).map(|value| (symbol, value)) }
                && !val.is_nil()
            {
                if val.is_string() {
                    append_mode_line_string_in_state(
                        vars, dynamic, buffers, processes, 0, pctx, result, &val, true,
                    );
                } else {
                    format_mode_line_recursive_in_state_with_eval_rooted(
                        vars,
                        dynamic,
                        buffers,
                        processes,
                        pctx,
                        &val,
                        result,
                        depth + 1,
                        risky || !symbol.is_risky(obarray),
                        eval_form,
                        roots,
                    )?;
                }
            }
        }

        _ if format.is_cons() => {
            let car = format.cons_car();
            let cdr = format.cons_cdr();
            roots.pin(car);
            roots.pin(cdr);

            if car.is_bare_symbol_named(":eval") {
                if risky {
                    return Ok(());
                }
                if cdr.is_cons() {
                    let form_val = cdr.cons_car();
                    roots.pin(form_val);
                    let val = mode_line_flow_policy::split_eval_result(
                        &form_val,
                        eval_form(&form_val, buffers),
                    )?;
                    format_mode_line_recursive_in_state_with_eval_rooted(
                        vars,
                        dynamic,
                        buffers,
                        processes,
                        pctx,
                        &val,
                        result,
                        depth + 1,
                        risky,
                        eval_form,
                        roots,
                    )?;
                }
                return Ok(());
            }

            if car.is_bare_symbol_named(":propertize") {
                if risky {
                    return Ok(());
                }
                if cdr.is_cons() {
                    let elt = cdr.cons_car();
                    let mut nested = ModeLineRendered::default();
                    format_mode_line_recursive_in_state_with_eval_rooted(
                        vars,
                        dynamic,
                        buffers,
                        processes,
                        pctx,
                        &elt,
                        &mut nested,
                        depth + 1,
                        risky,
                        eval_form,
                        roots,
                    )?;
                    nested.apply_propertize_properties(cdr.cons_cdr(), &pctx.target);
                    result.append_rendered(&nested);
                }
                return Ok(());
            }

            if let Some(lim) = car.as_fixnum() {
                let mut nested = ModeLineRendered::default();
                format_mode_line_recursive_in_state_with_eval_rooted(
                    vars,
                    dynamic,
                    buffers,
                    processes,
                    pctx,
                    &cdr,
                    &mut nested,
                    depth + 1,
                    risky,
                    eval_form,
                    roots,
                )?;
                append_mode_line_numeric_segment(
                    result,
                    &nested,
                    if lim > 0 { lim } else { 0 },
                    if lim < 0 { -lim } else { 0 },
                );
                return Ok(());
            }

            if car.is_bare_symbol() && !car.is_bare_symbol_named("t") {
                let branch = if car
                    .as_bare_symbol_id()
                    .map(mode_line_symbols::ResolvedModeLineSymbol::from)
                    .and_then(|symbol| symbol.value(vars, buffers))
                    .is_some_and(|value| value.is_truthy())
                {
                    mode_line_conditional_branch(cdr, true)
                } else {
                    mode_line_conditional_branch(cdr, false)
                };
                if let Some(branch) = branch {
                    format_mode_line_recursive_in_state_with_eval_rooted(
                        vars,
                        dynamic,
                        buffers,
                        processes,
                        pctx,
                        &branch,
                        result,
                        depth + 1,
                        risky,
                        eval_form,
                        roots,
                    )?;
                }
                return Ok(());
            }

            let mut tail = *format;
            let tail_root = roots.slot(tail);
            let checkpoint_root = roots.slot(tail);
            let mut cycle = ModeLineTailCycle::new(tail);
            while tail.is_cons() {
                let element = tail.cons_car();
                format_mode_line_recursive_in_state_with_eval_rooted(
                    vars,
                    dynamic,
                    buffers,
                    processes,
                    pctx,
                    &element,
                    result,
                    depth + 1,
                    risky,
                    eval_form,
                    roots,
                )?;
                tail = tail.cons_cdr();
                roots.set(tail_root, tail);
                if cycle.step(tail, |checkpoint| roots.set(checkpoint_root, checkpoint)) {
                    break;
                }
            }
        }

        _ => {
            result.append_string_value_preserving_props(format);
        }
    }

    Ok(())
}

#[derive(Clone, Copy)]
struct ModeLineCommandDepth(usize);
static_assertions::assert_eq_size!(ModeLineCommandDepth, usize);
impl From<usize> for ModeLineCommandDepth {
    fn from(depth: usize) -> Self {
        Self(depth)
    }
}
impl ModeLineCommandDepth {
    fn get(self) -> usize {
        self.0
    }
}

/// Pure native memo owned by one append driver. The driver retains immutable
/// buffer inputs for its whole string, making mutation/callback invalidation
/// impossible. Stored emission constructs a fresh memo within each field's
/// native borrow span and drops it before a callback request is consumed.
#[derive(Default)]
struct NativeSpecCache {
    buf_name: std::cell::OnceCell<String>,
    file_name_storage: std::cell::OnceCell<Option<String>>,
    column_memo: Option<DisplayColumn>,
}

enum GlobalModeRequest<R> {
    Literal,
    Recursive(R),
}
trait NativeGlobalPolicy {
    type Request;
    fn request() -> GlobalModeRequest<Self::Request>;
}
struct LiteralGlobal;
impl NativeGlobalPolicy for LiteralGlobal {
    type Request = std::convert::Infallible;
    fn request() -> GlobalModeRequest<Self::Request> {
        GlobalModeRequest::Literal
    }
}
struct RecursiveGlobal;
impl NativeGlobalPolicy for RecursiveGlobal {
    type Request = ();
    fn request() -> GlobalModeRequest<Self::Request> {
        GlobalModeRequest::Recursive(())
    }
}
enum NativeSpecAction<R> {
    Emitted,
    RecurseGlobal(R),
}

fn append_unknown_mode_line_percent_spec(
    result: &mut ModeLineRendered,
    code: char,
    properties: &[(Value, Value)],
    field_width: ModeLineNativeFieldWidth,
) {
    let mut unknown = String::from("%");
    unknown.push(code);
    append_mode_line_percent_string_spec(result, &unknown, properties, i64::from(field_width));
}

/// A native borrow span contains no callback capability. Mutable frame and
/// memo access cannot escape this per-field decoder call.
struct NativeSpecInputs<'state, 'frame, T: TargetPolicy> {
    vars: VariableView<'state>,
    coding: CodingAccess<'state>,
    dynamic: &'state [OrderedRuntimeBindingMap],
    buffers: &'state neovm_edit::buffer::BufferManager,
    processes: &'state neovm_eval::emacs_core::eval::data::process_state::ProcessManager,
    command_loop_depth: ModeLineCommandDepth,
    pctx: &'state ModeLinePercentContext<T>,
    point_access: &'state mut mode_line_point::Access<'frame>,
    cache: &'state mut NativeSpecCache,
}
struct NativePercentField<'source> {
    value: &'source Value,
    position: CharPos0,
    spec: Option<char>,
    width: ModeLineNativeFieldWidth,
}

// ONE percent-spec dispatch. Stored callbacks occur only after its native
// input borrow span has ended and its non-borrowing action is consumed.
#[inline(always)]
fn decode_one_native_spec<T: TargetPolicy, G: NativeGlobalPolicy>(
    inputs: NativeSpecInputs<'_, '_, T>,
    field: NativePercentField<'_>,
    result: &mut ModeLineRendered,
    limit: &impl ModeLineNativeFieldLimit,
) -> NativeSpecAction<G::Request> {
    let NativeSpecInputs {
        vars,
        coding,
        dynamic,
        buffers,
        processes,
        command_loop_depth,
        pctx,
        point_access,
        cache,
    } = inputs;
    let NativePercentField {
        value,
        position: percent_position,
        spec,
        width: native_width,
    } = field;
    let buf = buffers.current_buffer();
    // GNU decode_mode_spec reads each input in its matching switch arm.
    // This native expansion cannot run Lisp; share repeated name fields only
    // within this string, before the walker can run the next :eval.
    let modified = || buf.is_some_and(|b| b.is_modified());
    let read_only = || {
        buf.is_some_and(|b| {
            neovm_edit::emacs_core::editfns::buffer_read_only_active_in_state(vars, dynamic, b)
        })
    };

    // A native string cannot evaluate Lisp or move point. Columns can share
    // their calculation here. Every %l must still decode and publish its next
    // shared base: reseating can invalidate that base before the next field.
    let mut point_field = |field| -> usize {
        let Some(buffer) = buf else {
            return match field {
                mode_line_point::Field::Line => 1,
                mode_line_point::Field::Column => 0,
            };
        };
        match field {
            mode_line_point::Field::Line => {
                let value = pctx.point.line_and_column(buffer, point_access);
                cache.column_memo = Some(DisplayColumn::new(value.column));
                value.line
            }
            mode_line_point::Field::Column => cache
                .column_memo
                .get_or_insert_with(|| DisplayColumn::new(pctx.point.column(buffer)))
                .get(),
        }
    };

    let decoded_width = limit.cap(native_width);
    let stored_width = limit.store_width(decoded_width);
    let field_width = i64::from(stored_width);
    // Stored %M returns through the match without materializing this map.
    let properties = std::cell::OnceCell::new();
    let props_at_percent = || {
        properties.get_or_init(|| {
            if value.is_string() {
                with_mode_line_string_properties(*value, |table| {
                    table.get_properties_ordered_at_char_pos(percent_position)
                })
                .unwrap_or_default()
            } else {
                Default::default()
            }
        })
    };
    match spec {
        Some('M') => match G::request() {
            GlobalModeRequest::Recursive(request) => {
                return NativeSpecAction::RecurseGlobal(request);
            }
            GlobalModeRequest::Literal => {
                append_unknown_mode_line_percent_spec(result, 'M', props_at_percent(), stored_width)
            }
        },
        Some('b') => {
            append_mode_line_percent_string_spec(
                result,
                cache.buf_name.get_or_init(|| {
                    buf.map(|b| b.name_runtime_string_owned())
                        .unwrap_or_else(|| "*scratch*".to_string())
                }),
                props_at_percent(),
                field_width,
            );
        }
        Some('f') => {
            append_mode_line_percent_string_spec(
                result,
                cache
                    .file_name_storage
                    .get_or_init(|| {
                        buf.and_then(|b| {
                            b.file_name_value()
                                .as_lisp_string()
                                .map(|ls| neovm_value::emacs_char::to_utf8_lossy(ls.as_bytes()))
                        })
                    })
                    .as_deref()
                    .unwrap_or(""),
                props_at_percent(),
                field_width,
            );
        }
        Some('i') => {
            let size = buf
                .map(|buffer| buffer.accessible_char_len().get())
                .unwrap_or(0);
            append_mode_line_percent_string_spec(
                result,
                &size.to_string(),
                props_at_percent(),
                field_width,
            );
        }
        Some('I') => {
            let size = buf
                .map(|buffer| buffer.accessible_char_len().get())
                .unwrap_or(0);
            append_mode_line_percent_string_spec(
                result,
                &mode_line_human_readable_size(size),
                props_at_percent(),
                field_width,
            );
        }
        Some('F') => {
            // GNU xdisp.c:29208 — f->title, f->name, or "Emacs".
            if let Some(frame_name) = pctx.frame_name {
                append_mode_line_percent_lisp_text_spec(
                    result,
                    &frame_name,
                    props_at_percent(),
                    field_width,
                );
            } else {
                append_mode_line_percent_string_spec(
                    result,
                    "Emacs",
                    props_at_percent(),
                    field_width,
                );
            }
        }
        Some('*') => {
            append_mode_line_percent_string_spec(
                result,
                if read_only() {
                    "%"
                } else if modified() {
                    "*"
                } else {
                    "-"
                },
                props_at_percent(),
                field_width,
            );
        }
        Some('+') => {
            append_mode_line_percent_string_spec(
                result,
                if modified() {
                    "*"
                } else if read_only() {
                    "%"
                } else {
                    "-"
                },
                props_at_percent(),
                field_width,
            );
        }
        Some('&') => {
            append_mode_line_percent_string_spec(
                result,
                if modified() { "*" } else { "-" },
                props_at_percent(),
                field_width,
            );
        }
        Some('-') => {
            // GNU xdisp.c:29154-29172 — `%-` dispatch depends on
            // mode_line_target. MODE_LINE_STRING (the default,
            // used by `(format-mode-line FORMAT)`) returns the
            // literal two-dash string "--". MODE_LINE_DISPLAY
            // (used by the redisplay walker) returns
            // `lots_of_dashes` — enough dashes to fill the
            // remaining row width; GNU's caller trims at
            // `it->last_visible_x`.
            //
            // We model this with `pctx.target`: string mode emits "--";
            // display mode emits `columns - current` dashes. The entry
            // point that enables display mode is
            //              `format_mode_line_for_display` below,
            //              used by the layout engine for TTY and
            //              GUI mode-line rendering.
            // `%-` needs to read `result.char_len()` to compute
            // the dash-fill width (in MODE_LINE_DISPLAY mode),
            // but `append_spec` holds a captured mutable borrow
            // on `result`. Drop the closure here by calling
            // `append_mode_line_rendered_segment` directly with
            // the pre-computed dash string.
            let dash_string = pctx
                .target
                .dash_string(CharLen::new(result.char_len()), decoded_width);
            let mut segment = ModeLineRendered::plain(&dash_string);
            segment.overlay_property_map(props_at_percent().to_vec());
            append_mode_line_rendered_segment(result, &segment, field_width, 0);
        }
        Some('%') => {
            append_mode_line_percent_string_spec(result, "%", props_at_percent(), field_width);
        }
        Some('n') => {
            append_mode_line_percent_string_spec(
                result,
                if buf.is_some_and(|b| b.is_narrowed()) {
                    " Narrow"
                } else {
                    ""
                },
                props_at_percent(),
                field_width,
            );
        }
        Some('s') => {
            append_mode_line_percent_string_spec(
                result,
                mode_line_process_status_in_state(buffers, processes),
                props_at_percent(),
                field_width,
            );
        }
        Some('l') => match pctx.target.point_fields() {
            PointFieldPolicy::Suppressed => {
                append_mode_line_percent_string_spec(result, "", props_at_percent(), field_width);
            }
            PointFieldPolicy::Live => {
                append_mode_line_percent_string_spec(
                    result,
                    &point_field(mode_line_point::Field::Line).to_string(),
                    props_at_percent(),
                    field_width,
                );
            }
        },
        Some('c') => match pctx.target.point_fields() {
            PointFieldPolicy::Suppressed => {
                append_mode_line_percent_string_spec(result, "", props_at_percent(), field_width);
            }
            PointFieldPolicy::Live => {
                note_column_spec_consumed();
                append_mode_line_percent_string_spec(
                    result,
                    &point_field(mode_line_point::Field::Column).to_string(),
                    props_at_percent(),
                    field_width,
                );
            }
        },
        Some('C') => {
            match pctx.target.point_fields() {
                PointFieldPolicy::Suppressed => {
                    append_mode_line_percent_string_spec(
                        result,
                        "",
                        props_at_percent(),
                        field_width,
                    );
                }
                PointFieldPolicy::Live => {
                    // GNU: 1-indexed column number at point.
                    note_column_spec_consumed();
                    append_mode_line_percent_string_spec(
                        result,
                        &(point_field(mode_line_point::Field::Column) + 1).to_string(),
                        props_at_percent(),
                        field_width,
                    );
                }
            }
        }
        Some('m') => {
            // GNU: major mode name from buffer-local `mode-name`.
            if let Some(mode_name) =
                mode_line_fixed_symbol_value_in_state(vars, buffers, ModeLineSymbol::ModeName)
                    .filter(|value| value.is_string())
            {
                append_mode_line_percent_lisp_text_spec(
                    result,
                    &mode_name,
                    props_at_percent(),
                    field_width,
                );
            } else {
                append_mode_line_percent_string_spec(result, "", props_at_percent(), field_width);
            }
        }
        Some('p') => {
            // GNU xdisp.c:29406 — percentage of buffer above window top.
            // pos = marker_position(w->start), checks window_end_pos.
            let text = if let Some(b) = buf {
                let pos = pctx.window_start;
                let botpos = pctx.window_end;
                let begv = b.point_min_char_pos().get();
                let zv = b
                    .point_max_char_pos()
                    .get()
                    .max(b.point_min_char_pos().get());
                if botpos >= zv {
                    if pos <= begv {
                        "All".to_owned()
                    } else {
                        "Bottom".to_owned()
                    }
                } else if pos <= begv {
                    "Top".to_owned()
                } else {
                    format!("{}%", percent99(pos - begv, zv - begv))
                }
            } else {
                String::new()
            };
            append_mode_line_percent_string_spec(result, &text, props_at_percent(), field_width);
        }
        Some('P') => {
            // GNU xdisp.c:29425 — percentage of buffer above window bottom.
            let text = if let Some(b) = buf {
                let toppos = pctx.window_start;
                let botpos = pctx.window_end;
                let begv = b.point_min_char_pos().get();
                let zv = b
                    .point_max_char_pos()
                    .get()
                    .max(b.point_min_char_pos().get());
                if botpos >= zv {
                    if toppos <= begv {
                        "All".to_owned()
                    } else {
                        "Bottom".to_owned()
                    }
                } else {
                    let pct = percent99(botpos.saturating_sub(begv), zv.saturating_sub(begv));
                    if toppos <= begv {
                        format!("{}%", pct)
                    } else {
                        format!("Top{}%", pct)
                    }
                }
            } else {
                String::new()
            };
            append_mode_line_percent_string_spec(result, &text, props_at_percent(), field_width);
        }
        Some('o') => {
            // GNU xdisp.c:29386 — degree of travel of window through buffer.
            let text = if let Some(b) = buf {
                let toppos = pctx.window_start;
                let botpos = pctx.window_end;
                let begv = b.point_min_char_pos().get();
                let zv = b
                    .point_max_char_pos()
                    .get()
                    .max(b.point_min_char_pos().get());
                if botpos >= zv {
                    if toppos <= begv {
                        "All".to_owned()
                    } else {
                        "Bottom".to_owned()
                    }
                } else if toppos <= begv {
                    "Top".to_owned()
                } else {
                    let top_dist = toppos - begv;
                    let bot_dist = zv - botpos;
                    format!("{}%", percent99(top_dist, top_dist + bot_dist))
                }
            } else {
                String::new()
            };
            append_mode_line_percent_string_spec(result, &text, props_at_percent(), field_width);
        }
        Some('q') => {
            // GNU xdisp.c:29445 — percentage offsets of top and bottom of window.
            let text = if let Some(b) = buf {
                let toppos = pctx.window_start;
                let botpos = pctx.window_end;
                let begv = b.point_min_char_pos().get();
                let zv = b
                    .point_max_char_pos()
                    .get()
                    .max(b.point_min_char_pos().get());
                if toppos <= begv && botpos >= zv {
                    "All   ".to_owned()
                } else {
                    let range = zv.saturating_sub(begv);
                    let top_pct = if toppos <= begv {
                        0
                    } else {
                        percent99(toppos - begv, range)
                    };
                    let bot_pct = if botpos >= zv {
                        100
                    } else {
                        percent99(botpos.saturating_sub(begv), range)
                    };
                    if top_pct == bot_pct {
                        format!("{}%", top_pct)
                    } else {
                        format!("{}-{}%", top_pct, bot_pct)
                    }
                }
            } else {
                String::new()
            };
            append_mode_line_percent_string_spec(result, &text, props_at_percent(), field_width);
        }
        Some('z') => coding.append_field(
            mode_line_coding::CodingDetail::Mnemonic,
            pctx.coding_frame,
            vars,
            buffers,
            result,
            props_at_percent(),
            stored_width,
        ),
        Some('@') => {
            // GNU xdisp.c:29477 — "@" if default-directory is remote, "-" otherwise.
            let remote = mode_line_fixed_symbol_value_in_state(
                vars,
                buffers,
                ModeLineSymbol::DefaultDirectory,
            )
            .and_then(|v| mode_line_runtime_string(&v))
            .map(|dir| is_remote_directory(&dir))
            .unwrap_or(false);
            append_mode_line_percent_string_spec(
                result,
                if remote { "@" } else { "-" },
                props_at_percent(),
                field_width,
            );
        }
        Some('Z') => coding.append_field(
            mode_line_coding::CodingDetail::WithEndOfLine,
            pctx.coding_frame,
            vars,
            buffers,
            result,
            props_at_percent(),
            stored_width,
        ),
        Some(c @ ('[' | ']')) => {
            let repeated = match (c, command_loop_depth.get()) {
                ('[', depth) if depth > 5 => "[[[... ".to_string(),
                (']', depth) if depth > 5 => " ...]]]".to_string(),
                (bracket, depth) => std::iter::repeat_n(bracket, depth).collect(),
            };
            append_mode_line_percent_string_spec(
                result,
                &repeated,
                props_at_percent(),
                field_width,
            );
        }
        Some('e') => {
            append_mode_line_percent_string_spec(result, "", props_at_percent(), field_width);
        }
        Some(' ') => {
            append_mode_line_percent_string_spec(result, " ", props_at_percent(), field_width);
        }
        Some(c) => {
            append_unknown_mode_line_percent_spec(result, c, props_at_percent(), stored_width)
        }
        None => append_mode_line_percent_string_spec(result, "%", props_at_percent(), field_width),
    }
    NativeSpecAction::Emitted
}

struct NativeAppendDriver<'input, 'dynamic, 'point, T: TargetPolicy, L> {
    vars: VariableView<'input>,
    coding: CodingAccess<'input>,
    dynamic: &'dynamic [OrderedRuntimeBindingMap],
    buffers: &'input neovm_edit::buffer::BufferManager,
    processes: &'input neovm_eval::emacs_core::eval::data::process_state::ProcessManager,
    command_loop_depth: ModeLineCommandDepth,
    pctx: &'input ModeLinePercentContext<T>,
    value: &'input Value,
    result: &'input mut ModeLineRendered,
    point_access: &'input mut mode_line_point::Access<'point>,
    limit: L,
    chars: Vec<char>,
    cache: NativeSpecCache,
}

impl PercentWidth for ModeLineNativeFieldWidth {
    type Error = std::convert::Infallible;
    const ZERO: Self = Self::ZERO;
    fn decimal_digit(self, digit: DecimalDigit) -> Result<Self, Self::Error> {
        Ok(self.append_decimal_digit(digit))
    }
}

impl<T: TargetPolicy, L: ModeLineNativeFieldLimit> PercentAppendDriver
    for NativeAppendDriver<'_, '_, '_, T, L>
{
    type Error = std::convert::Infallible;
    type Width = ModeLineNativeFieldWidth;
    const ZERO: ZeroTerminator = ZeroTerminator::Literal;
    const TRAILING: TrailingPercent = TrailingPercent::Emit;

    fn code_at(&self, position: CharPos0) -> Option<EmacsChar> {
        self.chars
            .get(position.get())
            .copied()
            .map(EmacsChar::from_char)
    }
    fn admit(&mut self) -> Result<AppendAdmission, Self::Error> {
        Ok(AppendAdmission::Continue)
    }
    fn literal(&mut self, range: CharRange) -> Result<(), Self::Error> {
        self.result.append_string_char_slice_preserving_props(
            self.value,
            range.start().get(),
            range.end().get(),
        );
        Ok(())
    }
    fn field(
        &mut self,
        range: CharRange,
        spec: Option<EmacsChar>,
        width: Self::Width,
    ) -> Result<(), Self::Error> {
        match decode_one_native_spec::<T, LiteralGlobal>(
            NativeSpecInputs {
                vars: self.vars,
                coding: self.coding,
                dynamic: self.dynamic,
                buffers: self.buffers,
                processes: self.processes,
                command_loop_depth: self.command_loop_depth,
                pctx: self.pctx,
                point_access: &mut *self.point_access,
                cache: &mut self.cache,
            },
            NativePercentField {
                value: self.value,
                position: range.start(),
                spec: spec.and_then(EmacsChar::as_rust_char),
                width,
            },
            self.result,
            &self.limit,
        ) {
            NativeSpecAction::Emitted => {}
            NativeSpecAction::RecurseGlobal(never) => match never {},
        }
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
fn expand_mode_line_percent_in_state<T: TargetPolicy>(
    vars: VariableView<'_>,
    coding: CodingAccess<'_>,
    dynamic: &[OrderedRuntimeBindingMap],
    buffers: &neovm_edit::buffer::BufferManager,
    processes: &neovm_eval::emacs_core::eval::data::process_state::ProcessManager,
    command_loop_depth: usize,
    pctx: &ModeLinePercentContext<T>,
    value: &Value,
    result: &mut ModeLineRendered,
    point_access: &mut mode_line_point::Access<'_>,
    limit: impl ModeLineNativeFieldLimit,
) {
    let fmt_storage = if let Some(string) = value.as_lisp_string() {
        neovm_value::emacs_char::to_utf8_lossy(string.as_bytes())
    } else if let Some(text) = value.as_utf8_str() {
        text.to_owned()
    } else {
        return;
    };
    let mut driver = NativeAppendDriver {
        vars,
        coding,
        dynamic,
        buffers,
        processes,
        command_loop_depth: command_loop_depth.into(),
        pctx,
        value,
        result,
        point_access,
        limit,
        chars: fmt_storage.chars().collect(),
        cache: NativeSpecCache::default(),
    };
    let result = mode_line_append::append_percent_stops(&mut driver);
    match result {
        Ok(()) => {}
        Err(never) => match never {},
    }
}

/// Whether this invisibility state elides the source in `context`.
fn invisibility_elides_source_for(
    context: InvisibleRunContext,
    invisibility: Invisibility,
) -> bool {
    match (context, invisibility) {
        (_, Invisibility::Visible) => false,
        (_, Invisibility::Hidden)
        | (InvisibleRunContext::DisplayMotion, Invisibility::HiddenWithEllipsis) => true,
        (InvisibleRunContext::ColumnScan, Invisibility::HiddenWithEllipsis) => false,
    }
}

/// Port of GNU `xdisp.c:display_prop_intangible_p`: does this `display` property
/// value *replace* the underlying text (a string, image, space, fringe, …),
/// making the covered buffer positions intangible? Mirrors `handle_display_spec`'s
/// dispatch over a single spec, a list of specs, or a vector of specs.
/// `frame_window_p` is GNU's `FRAME_WINDOW_P`: image- and xwidget-class specs
/// replace text only on a window (GUI) frame, never on a tty.
///
/// Pure over the `Value` (no eval, no host state) so the command loop's
/// `adjust_point_for_property` and the layout engine's classifier can share one
/// decision. `when` forms are resolved structurally rather than evaluated,
/// matching GNU's own `single_display_spec_string_p` shortcut (the text was
/// already displayed, so the condition was non-nil).
pub(crate) fn display_prop_replacing_p(spec: Value, frame_window_p: bool) -> bool {
    let mut replacing = false;
    // The shape decode (single spec / list of specs / vector of specs, minus a
    // `(disable-eval …)` wrapper) lives in ONE place -- see `display_spec`.
    let specs = display_spec::DisplayPropertySpecs::of(spec);
    specs.for_each(|single| {
        if display_single_spec_replacing_p(single, specs.eval, frame_window_p) {
            replacing = true;
            return ControlFlow::Break(());
        }
        ControlFlow::Continue(())
    });
    replacing
}

/// Replacing-determination for a *single* `display` spec, mirroring the
/// `it == NULL` paths of GNU `xdisp.c:handle_single_display_spec`. The head
/// taxonomy comes from [`display_spec::display_spec_kind`], so this reads as the
/// decision alone. `eval` is the policy of the `display` value SPEC belongs to.
fn display_single_spec_replacing_p(
    spec: Value,
    eval: display_spec::DisplayEval,
    frame_window_p: bool,
) -> bool {
    match display_spec::display_spec_kind(spec, eval).replaces_text(frame_window_p) {
        Some(replacing) => replacing,
        // `(when FORM . VALUE)`: a nil FORM disables the spec; otherwise the
        // decision is VALUE's. Resolved structurally rather than evaluated -- see
        // the note on `display_prop_replacing_p`. Under `disable-eval` GNU takes
        // any FORM but `t` as nil without evaluating it (xdisp.c,
        // `handle_single_display_spec`), so only a literal `t` holds there.
        None => match display_spec::display_spec_when_parts(spec) {
            // GNU continues with its SINGLE-spec arms on VALUE -- it does not
            // re-enter `handle_display_spec` -- so `(when t . SPEC)` never treats
            // SPEC as a list of specs.
            Some((form, value)) => {
                let holds = match eval {
                    display_spec::DisplayEval::Enabled => !form.is_nil(),
                    display_spec::DisplayEval::Disabled => form.is_t(),
                };
                holds && display_single_spec_replacing_p(value, eval, frame_window_p)
            }
            // `((margin AREA) VALUE)`: replacing iff VALUE is itself replacing
            // (typically a string). An AREA GNU rejects displays nothing.
            None => display_spec::display_spec_margin_value(spec)
                .is_some_and(|value| display_single_spec_replacing_p(value, eval, frame_window_p)),
        },
    }
}

// Well-known symbol ids for the invisible-property probe, interned once.
//
// GNU holds these as the staticpro'd `Qinvisible` and the DEFVAR_PER_BUFFER
// `buffer-invisibility-spec`. `invisible_status_for_value` runs once per
// display stop of every column/screen-line scan (`indent::display_advance_at`
// and `scan_for_column` both probe through
// `invisible_source_run_end_byte`), so the by-name spellings re-interned both
// names on every probe. Each accessor interns once and caches the `SymId` (a
// plain index GC cannot invalidate), the same pattern as `cached_symbol_id!`
// in `runtime/eval`. Threading: the id resolves once from the process-global
// symbol registry via `OnceLock` and reads lock-free; no Lisp state is cached.

/// GNU's staticpro'd `Qinvisible` symbol id.
#[inline(always)]
fn invisible_prop_sym_id() -> neovm_value::intern::SymId {
    static SYMBOL: std::sync::OnceLock<neovm_value::intern::SymId> = std::sync::OnceLock::new();
    *SYMBOL.get_or_init(|| intern("invisible"))
}

/// GNU's staticpro'd `Qinvisible`.
#[inline(always)]
fn invisible_prop_symbol() -> Value {
    Value::symbol(invisible_prop_sym_id())
}

/// GNU's staticpro'd `Qcategory`.
#[inline(always)]
fn category_prop_symbol() -> Value {
    static SYMBOL: std::sync::OnceLock<neovm_value::intern::SymId> = std::sync::OnceLock::new();
    Value::symbol(*SYMBOL.get_or_init(|| intern("category")))
}

/// `buffer-invisibility-spec` (DEFVAR_PER_BUFFER, src/buffer.c), read through
/// the always-local buffer slot when no Green owner binding overrides it.
#[inline(always)]
fn buffer_invisibility_spec_sym_id() -> neovm_value::intern::SymId {
    static SYMBOL: std::sync::OnceLock<neovm_value::intern::SymId> = std::sync::OnceLock::new();
    *SYMBOL.get_or_init(|| intern("buffer-invisibility-spec"))
}

/// Read a char property through the edit layer for `object` (`nil` = current
/// buffer, or an explicit `Buffer` value). Since callers never pass a window
/// object here, no frame-manager lookup is needed.
#[inline]
fn char_property_in_buffer_object(
    eval: &neovm_eval::emacs_core::eval::Context,
    position: Value,
    prop: Value,
    object: Value,
) -> EvalResult {
    let args = [position, prop, object];
    neovm_edit::emacs_core::textprop::builtin_get_char_property_with_window_lookup(
        eval.variables(),
        &eval.edit.buffers,
        |_| neovm_edit::emacs_core::textprop::WindowBufferLookup::NotAvailable,
        &args,
    )
}

#[inline]
fn read_invisibility_spec(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    buffer_id: Option<BufferId>,
) -> Result<Value, Flow> {
    let sym = buffer_invisibility_spec_sym_id();
    let buf = match buffer_id {
        Some(id) => eval.edit.buffers.get(id),
        None => eval.edit.buffers.current_buffer(),
    };
    if let Some(buf) = buf {
        // `buffer-invisibility-spec` is an always-local `BUFFER_OBJFWD` slot
        // (`BUFFER_SLOT_INVISIBILITY_SPEC`); check only for an active Green
        // owner override before reading the buffer slot directly in O(1).
        let vars = eval.variables();
        if let Some(override_val) = vars.owner_display_binding_in_buffer(Some(buf), sym) {
            if let Some(val) = override_val {
                return Ok(val);
            }
        } else {
            let slot_val = buf.invisibility_spec_slot_value();
            if !slot_val.is_unbound() {
                return Ok(slot_val);
            }
        }
    }
    if let Some(val) = eval.variables().value_in_buffer(buf, sym) {
        return Ok(val);
    }
    eval.eval_symbol_by_id(sym)
}

pub(crate) fn invisible_status_for_value(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    pos_or_prop: Value,
) -> Result<Invisibility, Flow> {
    let invisibility_spec = read_invisibility_spec(eval, None)?;
    let prop = match pos_or_prop.kind() {
        ValueKind::Fixnum(v) if v >= 0 => {
            if let Some(buf) = eval.edit.buffers.current_buffer() {
                let point_min = buf.point_min_lisp_char_pos().as_i64();
                let point_max = buf.point_max_lisp_char_pos().as_i64();
                if !(point_min <= v && v <= point_max) {
                    return Err(signal("args-out-of-range", vec![Value::fixnum(v)]));
                }
                if invisibility_spec.is_nil() {
                    return Ok(Invisibility::Visible);
                }
                let inv_sym = invisible_prop_symbol();
                if neovm_edit::emacs_core::textprop::buffer_has_direct_char_property_path(
                    eval.variables(),
                    buf,
                    inv_sym,
                ) {
                    let char_idx = (v - 1) as usize;
                    if point_min == point_max || char_idx >= buf.total_char_len().get() {
                        return Ok(Invisibility::Visible);
                    }
                    let char_pos = neovm_edit::buffer::CharPos0::new(char_idx);
                    let inv_sym_id = invisible_prop_sym_id();
                    let cat_sym = category_prop_symbol();
                    let obarray = eval.variables().obarray();
                    let found = buf.with_interval_plist_run_at_char_pos(char_pos, |plist, _, _| {
                        let plist = plist?;
                        if let Some(val) = plist.get_eq(inv_sym) {
                            return Some(val);
                        }
                        if let Some(cat) = plist.get_eq(cat_sym)
                            && let Some(cat_id) = cat.as_bare_symbol_id()
                        {
                            return obarray.get_property_id(cat_id, inv_sym_id);
                        }
                        None
                    });
                    return Ok(text_prop_means_invisible(
                        found.unwrap_or(Value::NIL),
                        invisibility_spec,
                    ));
                }
            }
            char_property_in_buffer_object(eval, pos_or_prop, invisible_prop_symbol(), Value::NIL)?
        }
        _ if neovm_edit::emacs_core::marker::is_marker(&pos_or_prop) => {
            char_property_in_buffer_object(eval, pos_or_prop, invisible_prop_symbol(), Value::NIL)?
        }
        _ => pos_or_prop,
    };
    Ok(text_prop_means_invisible(prop, invisibility_spec))
}

pub(crate) fn invisible_source_run_end_byte(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    buffer_id: BufferId,
    byte_pos: usize,
    context: InvisibleRunContext,
) -> Result<Option<usize>, Flow> {
    let byte_pos = EmacsBytePos::new(byte_pos);
    let invisibility_spec = read_invisibility_spec(eval, Some(buffer_id))?;
    if invisibility_spec.is_nil() {
        return Ok(None);
    }
    let inv_sym = invisible_prop_symbol();

    // Fast path when overlays, `char-property-alias-alist`, and
    // `default-text-properties` cannot contribute an `'invisible` value: walk
    // the buffer's interval tree directly in char-position space with a single
    // cursor descent and zero Lisp-position round-trips.
    if let Some(buf) = eval.edit.buffers.get(buffer_id) {
        let zv = buf.accessible_emacs_byte_region().end();
        if byte_pos >= zv {
            return Ok(None);
        }
        if neovm_edit::emacs_core::textprop::buffer_has_direct_char_property_path(
            eval.variables(),
            buf,
            inv_sym,
        ) {
            let start_char = buf.emacs_byte_pos_to_char_pos_clamped(byte_pos);
            let limit_char = buf.emacs_byte_pos_to_char_pos_clamped(zv);
            let inv_sym_id = invisible_prop_sym_id();
            let cat_sym = category_prop_symbol();
            let obarray = eval.variables().obarray();
            let Some(end_char) = buf.run_end_while_property_char_pos(
                start_char,
                limit_char,
                inv_sym,
                cat_sym,
                |cat| {
                    cat.as_bare_symbol_id()
                        .and_then(|cat_id| obarray.get_property_id(cat_id, inv_sym_id))
                },
                |prop| {
                    invisibility_elides_source_for(
                        context,
                        text_prop_means_invisible(prop, invisibility_spec),
                    )
                },
            ) else {
                return Ok(None);
            };
            let end_byte = buf.char_pos_to_emacs_byte_pos_clamped(end_char).min(zv);
            return Ok(Some(end_byte.get()));
        }
    } else {
        return Ok(None);
    }

    let (mut cursor_lisp, zv_byte) = {
        let Some(buf) = eval.edit.buffers.get(buffer_id) else {
            return Ok(None);
        };
        let zv = buf.accessible_emacs_byte_region().end();
        if byte_pos >= zv {
            return Ok(None);
        }
        (
            neovm_edit::emacs_core::textprop::byte_to_elisp_pos(buf, byte_pos),
            zv,
        )
    };

    let buf_val = Value::make_buffer(buffer_id);
    let initial_prop =
        char_property_in_buffer_object(eval, Value::fixnum(cursor_lisp), inv_sym, buf_val)?;
    // This helper answers only the source boundary, never an estimated
    // ellipsis width. The typed context preserves GNU's deliberate distinction
    // between display motion and column scans.
    if !invisibility_elides_source_for(
        context,
        text_prop_means_invisible(initial_prop, invisibility_spec),
    ) {
        return Ok(None);
    }

    // Advance across the entire contiguous elided `invisible` run using
    // `next-single-char-property-change` for `'invisible` (ignoring unrelated
    // properties such as `'face`), coalescing adjacent runs whose distinct
    // `'invisible` values both elide source under `context`.
    loop {
        let next = neovm_edit::emacs_core::textprop::builtin_next_single_char_property_change_in_buffers_with_symbols(
            eval.variables(),
            |_| neovm_edit::emacs_core::textprop::WindowBufferLookup::NotAvailable,
            &eval.edit.buffers,
            &[Value::fixnum(cursor_lisp), inv_sym, buf_val],
            neovm_value::tagged::SymbolMode::Bare,
        )?;
        let (next_lisp, next_byte) = {
            let Some(buf) = eval.edit.buffers.get(buffer_id) else {
                return Ok(None);
            };
            match next.as_fixnum() {
                Some(pos) => (
                    pos,
                    EmacsBytePos::new(neovm_edit::emacs_core::textprop::validate_buffer_point(
                        buf, pos,
                    )?),
                ),
                None => (
                    neovm_edit::emacs_core::textprop::byte_to_elisp_pos(buf, zv_byte),
                    zv_byte,
                ),
            }
        };
        if next_byte >= zv_byte || next_lisp <= cursor_lisp {
            return Ok(Some(next_byte.get()));
        }
        let next_prop =
            char_property_in_buffer_object(eval, Value::fixnum(next_lisp), inv_sym, buf_val)?;
        if !invisibility_elides_source_for(
            context,
            text_prop_means_invisible(next_prop, invisibility_spec),
        ) {
            return Ok(Some(next_byte.get()));
        }
        cursor_lisp = next_lisp;
    }
}

/// (invisible-p POS-OR-PROP) -> boolean
#[doc(hidden)]
pub fn builtin_invisible_p(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("invisible-p", &args, 1)?;
    Ok(invisible_status_for_value(eval, args[0])?.into_lisp())
}

/// (line-pixel-height) -> integer
///
/// GNU `Fline_pixel_height` (xdisp.c) lays out the screen line at point in
/// the selected window and returns its height.  Terminal and batch rows are
/// one line tall, so those frames answer 1.  Packages divide pixel extents by
/// this value to count lines (dashboard's vertical centering does), so a
/// constant 1 on a GUI frame inflated those counts by the font height.
#[doc(hidden)]
pub fn builtin_line_pixel_height(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("line-pixel-height", &args, 0)?;
    Ok(Value::fixnum(
        selected_line_pixel_height(eval)?.unwrap_or(1),
    ))
}

fn selected_line_pixel_height(
    eval: &mut neovm_eval::emacs_core::eval::Context,
) -> Result<Option<i64>, Flow> {
    let Some((fid, wid)) = resolve_live_window_identity(&eval.frame_manager(), None)? else {
        return Ok(None);
    };
    let Some(frame) = eval.frame_manager().get(fid) else {
        return Ok(None);
    };
    if frame.effective_window_system().is_none() {
        return Ok(None);
    }
    let line_height = crate::window::frame_line_height(frame);
    let Some(buffer_id) = frame.find_window(wid).and_then(|window| window.buffer_id()) else {
        return Ok(Some(line_height));
    };
    let Some(pos) = eval
        .edit
        .buffers
        .get(buffer_id)
        .map(|buffer| buffer.point_lisp_char_pos())
    else {
        return Ok(Some(line_height));
    };
    // `goto-char` moves the buffer's point but not the selected window's
    // point marker, which the snapshot freshness token records.  Sync it, as
    // a layout query does, so rows laid out for an older point are rejected.
    if eval
        .frame_manager()
        .selected_frame()
        .is_some_and(|frame| frame.id == fid)
    {
        let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
        crate::emacs_core::window_cmds::remember_selected_window_point_in_state(
            frames,
            &mut buffers,
            fid,
        );
    }
    let row_height = |snapshot: &WindowDisplaySnapshot| {
        let point = snapshot.point_for_buffer_pos(pos)?;
        Some(
            snapshot
                .row_metrics(point.row)
                .map_or(point.height, |row| row.height),
        )
    };
    if let Some(current) = eval.window_display_snapshot_freshness_at_live_point(fid, wid, buffer_id)
    {
        if let Some(snapshot) = eval.fresh_window_display_snapshot_for(fid, wid, &current)
            && let Some(height) = row_height(snapshot)
        {
            return Ok(Some(height));
        }
        if let Some(snapshot) =
            eval.fresh_viewport_or_scroll_carried_snapshot_for_motion(fid, wid, buffer_id, &current)
            && let Some(height) = row_height(&snapshot)
        {
            return Ok(Some(height));
        }
    }
    let measured = motion::screen_line_height_at(eval, fid, wid, buffer_id, pos)?;
    // The frame's line height answers only when no frontend can lay the
    // window out, or when this call runs inside another layout query.
    Ok(Some(measured.unwrap_or(line_height)))
}

/// (window-text-pixel-size &optional WINDOW FROM TO X-LIMIT Y-LIMIT MODE) -> (WIDTH . HEIGHT)
///
/// Batch-compatible behavior returns `(0 . 0)` and enforces argument
/// validation for WINDOW / FROM / TO.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_window_text_pixel_size(args: &[Value]) -> EvalResult {
    expect_args_range("window-text-pixel-size", &args, 0, 7)?;

    if let Some(window) = args.first()
        && !window.is_nil()
    {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("window-live-p"), *window],
        ));
    }
    if let Some(from) = args.get(1) {
        validate_window_text_pixel_size_from_arg(*from)?;
    }
    if let Some(to) = args.get(2) {
        validate_window_text_pixel_size_to_arg(*to)?;
    }

    Ok(Value::cons(Value::fixnum(0), Value::fixnum(0)))
}

fn buffer_lisp_pos_to_emacs_byte_pos_clipped(
    buf: &Buffer,
    pos: i64,
    lower: LispCharPos1,
) -> EmacsBytePos {
    let max = buf.point_max_lisp_char_pos().as_i64();
    let lower = lower.as_i64().clamp(1, max);
    let clipped = pos.clamp(lower, max);
    buf.char_pos_to_emacs_byte_pos_clamped(
        LispCharPos1::from_one_based_usize(
            usize::try_from(clipped).expect("Lisp character position fits usize"),
        )
        .to_char_pos(),
    )
}

fn first_non_empty_line_start_in_region(buf: &Buffer, region: EmacsByteRange) -> EmacsBytePos {
    let mut bytes = Vec::new();
    buf.copy_emacs_byte_range_to(region, &mut bytes);

    let mut offset = 0;
    while offset < bytes.len() && matches!(bytes[offset], b' ' | b'\t' | b'\n' | b'\r') {
        offset += 1;
    }
    while offset > 0 && matches!(bytes[offset - 1], b' ' | b'\t') {
        offset -= 1;
    }
    region
        .start()
        .add_len(neovm_edit::buffer::EmacsByteLen::new(offset))
}

fn window_text_pixel_size_from_pos(
    buffers: &neovm_edit::buffer::BufferManager,
    buf: &Buffer,
    from: Option<&Value>,
) -> Result<(EmacsBytePos, Option<i64>), Flow> {
    let beg = buf.point_min_lisp_char_pos();
    let end = buf.point_max_lisp_char_pos();
    let beg_byte = buf.lisp_pos_to_emacs_byte_pos(beg);
    let end_byte = buf.lisp_pos_to_emacs_byte_pos(end);

    match from {
        None => Ok((beg_byte, None)),
        Some(value) if value.is_nil() => Ok((beg_byte, None)),
        Some(value) if value.is_t() => Ok((
            first_non_empty_line_start_in_region(buf, EmacsByteRange::new(beg_byte, end_byte)),
            None,
        )),
        Some(value) if value.is_cons() => {
            let pos = integer_or_marker_value_in_buffers(buffers, value.cons_car())?;
            let y_offset = value.cons_cdr();
            expect_fixnum_arg("integerp", &y_offset)?;
            let y_offset = y_offset.as_fixnum().expect("validated fixnum");
            Ok((
                buffer_lisp_pos_to_emacs_byte_pos_clipped(buf, pos, beg),
                (y_offset != 0).then_some(y_offset),
            ))
        }
        Some(value) => {
            let pos = integer_or_marker_value_in_buffers(buffers, *value)?;
            Ok((
                buffer_lisp_pos_to_emacs_byte_pos_clipped(buf, pos, beg),
                None,
            ))
        }
    }
}

fn window_text_pixel_size_to_pos(
    buffers: &neovm_edit::buffer::BufferManager,
    buf: &Buffer,
    to: Option<&Value>,
    from_pos: EmacsBytePos,
) -> Result<EmacsBytePos, Flow> {
    let end = buf.point_max_lisp_char_pos();
    let end_byte = buf.lisp_pos_to_emacs_byte_pos(end);
    match to {
        None => Ok(end_byte),
        Some(value) if value.is_nil() || value.is_t() => Ok(end_byte),
        Some(value) => {
            let pos = integer_or_marker_value_in_buffers(buffers, *value)?;
            Ok(buffer_lisp_pos_to_emacs_byte_pos_clipped(
                buf,
                pos,
                LispCharPos1::from_one_based_usize(
                    buf.emacs_byte_pos_to_lisp_char_pos(from_pos)
                        .to_one_based_usize(),
                ),
            ))
        }
    }
}

/// Resolve named `face` text-property runs traversed by
/// `window-text-pixel-size`, returning GNU-compatible log diagnostics for
/// missing faces.
///
/// GNU's measurement uses the normal display iterator, whose
/// `face_at_buffer_position` merges the `face` property once per property run
/// with diagnostics enabled.  Neomacs performs a headless monospace scan in
/// this primitive, so make that otherwise-observable part of face resolution
/// explicit at the same measurement boundary.
fn invalid_named_face_diagnostics_in_buffer_region(
    eval: &neovm_eval::emacs_core::eval::Context,
    frame_id: FrameId,
    buffer_id: BufferId,
    from: EmacsBytePos,
    to: EmacsBytePos,
) -> Vec<String> {
    let Some(buf) = eval.edit.buffers.get(buffer_id) else {
        return Vec::new();
    };
    if from >= to || buf.text_props_is_empty() {
        return Vec::new();
    }
    let face = Value::from_sym_id(neovm_value::intern::WellKnown::Face.id());
    if !buf.text_props_has_property_anywhere(face) {
        return Vec::new();
    }
    let mut pos = buf.emacs_byte_pos_to_char_pos_clamped(from);
    let end = buf.emacs_byte_pos_to_char_pos_clamped(to);
    let mut diagnostics = Vec::new();

    while pos < end {
        let (face_ref, _, run_end) = buf.get_property_run_at_char_pos(pos, face);
        if let Some(face_ref) = face_ref {
            diagnostics.extend(
                super::xfaces::invalid_display_face_references(eval, frame_id, face_ref)
                    .into_iter()
                    .map(|invalid| {
                        format!(
                            "Invalid face reference: {}",
                            neovm_eval::emacs_core::print::print_value(&invalid)
                        )
                    }),
            );
        }

        pos = if run_end > pos {
            run_end.min(end)
        } else {
            CharPos0::new(pos.get().saturating_add(1)).min(end)
        };
    }

    diagnostics
}

/// Resolve a vertical pixel offset from the last live layout.
///
/// GNU moves a display iterator through rows using each row's realized pixel
/// height.  The redisplay snapshot is neomacs's equivalent source of truth;
/// the character-height scanner in `window_text_pixel_offset_target` is only
/// a fallback when the requested motion leaves the cached visible rows.
enum LiveWindowTextPixelOffset {
    Target {
        position: EmacsBytePos,
        occupied: bool,
    },
    ScanLines(i64),
}

fn live_window_text_pixel_offset(
    eval: &neovm_eval::emacs_core::eval::Context,
    frame_id: FrameId,
    window_id: WindowId,
    buffer_id: BufferId,
    from: EmacsBytePos,
    y_offset: i64,
    char_height: f32,
) -> Option<LiveWindowTextPixelOffset> {
    let buffer = eval.edit.buffers.get(buffer_id)?;
    let from = buffer.emacs_byte_pos_to_lisp_char_pos(from);
    let accessible_start = buffer.point_min_lisp_char_pos();
    let accessible_end = buffer.point_max_lisp_char_pos();
    let snapshot = eval.fresh_window_display_snapshot(frame_id, window_id, buffer_id)?;

    let is_text_row = |row: &&DisplayRowSnapshot| {
        row.start_buffer_pos
            .zip(row.end_buffer_pos)
            .is_some_and(|(start, end)| {
                accessible_start <= start && start <= end && end <= accessible_end
            })
    };
    let current_row = snapshot.rows.iter().filter(is_text_row).find(|row| {
        row.start_buffer_pos
            .zip(row.end_buffer_pos)
            .is_some_and(|(start, end)| start <= from && from <= end)
    })?;
    let target_y = current_row.y.saturating_add(y_offset);
    if let Some(target_row) = snapshot
        .rows
        .iter()
        .filter(is_text_row)
        .find(|row| target_y >= row.y && target_y < row.y.saturating_add(row.height.max(1)))
    {
        let target = target_row.start_buffer_pos?;
        let occupied = target < accessible_end
            || target_row.end_x > target_row.start_x
            || target_row.end_col > target_row.start_col;
        return Some(LiveWindowTextPixelOffset::Target {
            position: buffer.lisp_pos_to_emacs_byte_pos(target),
            occupied,
        });
    }

    let char_height = f64::from(char_height.max(1.0));
    if y_offset > 0 {
        let last_row = snapshot.rows.iter().rfind(is_text_row)?;
        let last_bottom = last_row.y.saturating_add(last_row.height.max(1));
        if target_y < last_bottom {
            return None;
        }
        let known_crossings = snapshot
            .rows
            .iter()
            .filter(is_text_row)
            .filter(|row| row.y > current_row.y)
            .count();
        let remaining_pixels = target_y.saturating_sub(last_bottom) as f64;
        let unknown_crossings = (remaining_pixels / char_height).floor() as usize;
        let lines = known_crossings
            .saturating_add(1)
            .saturating_add(unknown_crossings);
        return Some(LiveWindowTextPixelOffset::ScanLines(
            i64::try_from(lines).unwrap_or(i64::MAX),
        ));
    }

    let first_row = snapshot.rows.iter().find(is_text_row)?;
    if target_y >= first_row.y {
        return None;
    }
    let known_crossings = snapshot
        .rows
        .iter()
        .filter(is_text_row)
        .filter(|row| row.y < current_row.y)
        .count();
    let remaining_pixels = first_row.y.saturating_sub(target_y) as f64;
    let unknown_crossings = (remaining_pixels / char_height).ceil() as usize;
    let lines = known_crossings.saturating_add(unknown_crossings);
    Some(LiveWindowTextPixelOffset::ScanLines(
        -i64::try_from(lines).unwrap_or(i64::MAX),
    ))
}

#[allow(clippy::too_many_arguments)]
fn window_text_pixel_offset_target(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    frame_id: FrameId,
    window_id: WindowId,
    buffer_id: BufferId,
    from: EmacsBytePos,
    y_offset: i64,
    char_height: f32,
    max_offset_rows: usize,
) -> Result<(EmacsBytePos, bool), Flow> {
    let lines = match live_window_text_pixel_offset(
        eval,
        frame_id,
        window_id,
        buffer_id,
        from,
        y_offset,
        char_height,
    ) {
        Some(LiveWindowTextPixelOffset::Target { position, occupied }) => {
            return Ok((position, y_offset > 0 && occupied));
        }
        Some(LiveWindowTextPixelOffset::ScanLines(lines)) => lines,
        None => {
            let offset_rows = (y_offset.unsigned_abs() as f64) / f64::from(char_height.max(1.0));
            // GNU's forward pixel motion stays on the current display row
            // until the offset reaches its lower edge. Backward motion instead
            // selects the preceding row for any negative displacement.
            let rows = if y_offset > 0 {
                offset_rows.floor() as usize
            } else {
                offset_rows.ceil() as usize
            }
            .min(max_offset_rows);
            i64::try_from(rows).unwrap_or(i64::MAX) * y_offset.signum()
        }
    };
    let max_lines = i64::try_from(max_offset_rows).unwrap_or(i64::MAX);
    let lines = lines.clamp(-max_lines, max_lines);
    let window = Some(Value::make_window(window_id.0));
    let motion = neovm_edit::emacs_core::indent::scan_screen_line_motion_target(
        eval, buffer_id, from, window, lines,
    )?;
    let target = if lines > 0 && motion.moved() < lines {
        motion.last_occupied_target()
    } else {
        motion.target()
    };
    let occupied = y_offset > 0
        && eval
            .edit
            .buffers
            .get(buffer_id)
            .is_some_and(|buffer| target < buffer.accessible_emacs_byte_region().end());
    Ok((target, occupied))
}

/// `(window-text-pixel-size &optional WINDOW FROM TO X-LIMIT Y-LIMIT MODE)` evaluator-backed variant.
///
/// Computes the region's dimensions in pixels the way GNU's display iterator
/// does: text is approximated by the frame's character cell, and a `display`
/// property that replaces its text -- an image -- contributes its own measured
/// advance and baseline split (see [`region_text_metrics_with_display`]).
#[doc(hidden)]
pub fn builtin_window_text_pixel_size_ctx(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let symbol_mode = eval.symbol_mode();
    expect_args_range("window-text-pixel-size", &args, 0, 7)?;
    let (fid, wid) = resolve_live_window_for_text_pixel_size(&eval.frame_manager(), args.first())?;

    let cell = eval
        .frame_manager()
        .get(fid)
        .map(|frame| {
            TextCellPixels::new(
                frame.char_width,
                frame.char_height,
                frame.font_cell_ascent(),
            )
        })
        .unwrap_or_else(|| TextCellPixels::new(1.0, 1.0, 1.0));
    let char_h = cell.height;
    let Some((buf_id, is_terminal)) = eval.frame_manager().get(fid).and_then(|frame| {
        let window = frame.find_window(wid)?;
        let buf_id = window.buffer_id()?;
        Some((buf_id, frame.effective_window_system().is_none()))
    }) else {
        return Ok(Value::cons(Value::fixnum(0), Value::fixnum(0)));
    };
    // GNU's `it.line_wrap` is resolved once per window+buffer pair and decides
    // what happens at the row edge; it is the only input that does.
    let line_wrap = window_line_wrap(eval, wid, buf_id);
    // GNU `window-text-pixel-size' is
    // (WINDOW &optional FROM TO X-LIMIT Y-LIMIT MODE-LINES IGNORE-LINE-AT-END),
    // so Y-LIMIT is argument 4.  It was never read: the scanner was handed
    // `None` and walked BEGV..ZV however large the buffer was, which is what
    // made `fit-window-to-buffer' -- whose vertical branch passes
    // `(frame-pixel-height frame)' as Y-LIMIT (lisp/window.el) -- scan the
    // whole buffer.  GNU stops after one frame's worth of rows: 2,154ms
    // against its flat 31ms on a 320,000-character buffer.
    //
    // Y-LIMIT is in PIXELS, which is the unit the scanner now works in: GNU
    // stops the walk at the first row whose pixel span contains it and clamps
    // the returned height to it (`if (y > max_y) y = max_y`, src/xdisp.c:12012).
    let y_limit = match args.get(4) {
        Some(value) if !value.is_nil() && !value.is_t() => match value.kind() {
            ValueKind::Fixnum(pixels) if pixels >= 0 => Some(pixels as f32),
            _ => {
                return Err(signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("natnump"), *value],
                ));
            }
        },
        _ => None,
    };
    // X-LIMIT is argument 3, in PIXELS.  GNU has exactly three cases and they
    // are not "some value or none":
    //
    //     if (RANGED_FIXNUMP (0, x_limit, INT_MAX))  max_x = XFIXNUM (x_limit);
    //     else if (!NILP (x_limit))                  max_x = INT_MAX;
    //
    // (src/xdisp.c:11796-11799).  So a fixnum replaces the row edge whole
    // (`it.last_visible_x = max_x`, src/xdisp.c:11924, keeping the window's
    // `line_wrap`); anything else non-nil -- `t` included, and a negative or
    // non-numeric value too -- is unbounded; and nil leaves the edge
    // `init_iterator` set, which is the window's BODY width (`it.last_visible_x
    // = it.first_visible_x + body_width`, src/xdisp.c:3507).  That last case is
    // why a truncated line cannot measure wider than the window; Neomacs applied
    // it to terminal frames only, in COLUMNS, and left a GUI frame's row
    // officially unbounded.
    let explicit_x_limit = match x_limit_arg(args.get(3)) {
        XLimitArg::Body => None,
        XLimitArg::Unbounded => Some(RowEdge::new(i32::MAX as f32, line_wrap)),
        XLimitArg::Pixels(pixels) => Some(RowEdge::new(pixels, line_wrap)),
    };
    let body_edge = eval.frame_manager().get(fid).and_then(|frame| {
        let window = frame.find_window(wid)?;
        window_body_row_edge(
            &eval.frame_manager(),
            fid,
            window,
            is_terminal,
            frame.char_width,
            line_wrap,
        )
    });

    let (initial_from_pos, to_pos, y_offset, max_offset_rows) = {
        let Some(buf) = eval.edit.buffers.get(buf_id) else {
            return Ok(Value::cons(Value::fixnum(0), Value::fixnum(0)));
        };
        let (from_pos, y_offset) =
            window_text_pixel_size_from_pos(&eval.edit.buffers, buf, args.get(1))?;
        let to_pos = window_text_pixel_size_to_pos(&eval.edit.buffers, buf, args.get(2), from_pos)?;
        let accessible = buf.accessible_emacs_byte_region();
        (
            from_pos,
            to_pos,
            y_offset,
            accessible
                .end()
                .get()
                .saturating_sub(accessible.start().get())
                .saturating_add(1),
        )
    };

    // Precision scrolling measures backwards from the current row boundary,
    // excluding that row. Use the same offscreen producer as display motion;
    // multiplying source lines by the default font height loses pixels on
    // every crossing of a mixed-font, raised, wrapped, or overlay row.
    if let Some(offset) = y_offset.filter(|offset| *offset < 0)
        && initial_from_pos == to_pos
        && args.get(3).is_none_or(|v| v.is_nil())
        && args.get(4).is_none_or(|v| v.is_nil())
        && args.get(5).is_none_or(|v| v.is_nil())
        && args.get(6).is_some_and(|v| v.is_truthy())
    {
        let origin = eval
            .edit
            .buffers
            .get(buf_id)
            .expect("resolved buffer")
            .emacs_byte_pos_to_lisp_char_pos(initial_from_pos);
        if let Some(extent) =
            motion::pixels::backward_extent(eval, fid, wid, buf_id, origin, offset)?
        {
            return Ok(Value::list(vec![
                Value::fixnum(extent.width),
                Value::fixnum(extent.height),
                Value::fixnum(extent.start.as_i64()),
            ]));
        }
    }

    // Determine FROM/TO range.
    let (from_pos, offset_landed_on_occupied_row) = if let Some(y_offset) = y_offset {
        window_text_pixel_offset_target(
            eval,
            fid,
            wid,
            buf_id,
            initial_from_pos,
            y_offset,
            char_h,
            max_offset_rows,
        )?
    } else {
        (initial_from_pos, false)
    };
    let reported_start = {
        let Some(buf) = eval.edit.buffers.get(buf_id) else {
            return Ok(Value::cons(Value::fixnum(0), Value::fixnum(0)));
        };
        y_offset.map(|_| Value::fixnum(buf.emacs_byte_pos_to_lisp_char_pos(from_pos).as_i64()))
    };
    // GNU's TO=t means measure through the line ending the last non-empty line,
    // not through trailing blank lines.
    let apply_trim = args
        .get(2)
        .is_some_and(|v| v.is_t() || v.is_symbol_named("t", symbol_mode));

    // Collect first so the immutable buffer borrow ends before `add_to_log`
    // mutates the buffer manager to append to *Messages*.
    let face_diagnostics =
        invalid_named_face_diagnostics_in_buffer_region(eval, fid, buf_id, from_pos, to_pos);
    for diagnostic in face_diagnostics {
        eval.add_to_log(&diagnostic);
    }

    // GNU measures from the beginning of FROM's DISPLAY line, not from FROM:
    // `window_text_pixel_size` rewinds the iterator (`move_it_by_lines (&it,
    // 0)`, then `it.current_x = it.hpos = it.wrap_prefix_width = 0`,
    // src/xdisp.c:11833-11899) and keeps the x it reaches at FROM as `start_x`,
    // returning `x - start_x`.  The prefix of FROM's line is therefore inside
    // the measurement -- which is why `abcd\n` reports 36 from every start
    // position, not 36/27/18/9.
    //
    // A FROM given as `(POS . VOFFSET)` skips the rewind: GNU takes a wholly
    // different branch there, moving the iterator vertically by VOFFSET and
    // leaving `start_x` at the x the offset landed on.
    let measured = {
        let Some(buf) = eval.edit.buffers.get(buf_id) else {
            return Ok(Value::cons(Value::fixnum(0), Value::fixnum(0)));
        };
        let line_start = if y_offset.is_some() {
            from_pos
        } else {
            display_line_start_byte(buf, from_pos)
        };
        MeasuredRange {
            line_start,
            from: from_pos,
            to: to_pos,
        }
    };

    // Measure the region in pixels, honoring `display` text properties: a
    // `(space :align-to N)` stretch, or an image, which contributes its own
    // width and its own baseline split.
    let edge = explicit_x_limit.or(body_edge);
    let mut text_metrics = TextMeasurement {
        frame: fid,
        window: wid,
        buffer: buf_id,
        range: measured,
        trim: apply_trim,
        cell,
        edge,
        rewind_edge: body_edge,
        explicit_x_limit: explicit_x_limit.is_some(),
        y_limit,
    }
    .measure(eval)?;
    if offset_landed_on_occupied_row && from_pos >= to_pos {
        // GNU keeps the adjusted iterator's current row in the vertical
        // extent even when its original, pre-clipped TO is now at or before
        // FROM.  No text width is traversed in that case.
        text_metrics = RegionTextMetrics::empty_row(char_h);
    }

    let width = text_metrics.max_width.ceil() as i64;
    let chrome_height = window_text_pixel_size_chrome_height(
        eval,
        fid,
        wid,
        buf_id,
        args.get(5).copied().unwrap_or(Value::NIL),
    )?;
    let height = text_metrics.height.ceil() as i64 + chrome_height;

    if let Some(reported_start) = reported_start {
        Ok(Value::list(vec![
            Value::fixnum(width),
            Value::fixnum(height),
            reported_start,
        ]))
    } else {
        Ok(Value::cons(Value::fixnum(width), Value::fixnum(height)))
    }
}

/// GNU's three-way X-LIMIT argument (src/xdisp.c:11796-11799).
enum XLimitArg {
    /// nil or omitted: keep `init_iterator`'s edge, the window's body width.
    Body,
    /// `t`, a negative fixnum, or any other non-nil non-fixnum: `max_x =
    /// INT_MAX`, an unbounded row.
    Unbounded,
    /// A non-negative fixnum: the row edge itself.
    Pixels(f32),
}

fn x_limit_arg(value: Option<&Value>) -> XLimitArg {
    match value {
        None => XLimitArg::Body,
        Some(value) if value.is_nil() => XLimitArg::Body,
        Some(value) => match value.as_int().filter(|pixels| *pixels >= 0) {
            Some(pixels) => XLimitArg::Pixels(if pixels > i64::from(i32::MAX) {
                i32::MAX as f32
            } else {
                pixels as f32
            }),
            None => XLimitArg::Unbounded,
        },
    }
}

/// The window's `truncate-lines` / `word-wrap` decision, from a window
/// identity the caller has already decoded.
fn window_line_wrap(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    window_id: crate::window::WindowId,
    buffer_id: BufferId,
) -> LineWrap {
    super::window_cmds::window_line_wrap(
        eval,
        Some(Value::make_window(window_id.0)),
        buffer_id,
        MotionEngine::DisplayIterator,
    )
}

/// GNU's default row edge when X-LIMIT is nil: the window's BODY width.
///
/// `init_iterator` sets `it.last_visible_x = it.first_visible_x +
/// window_box_width (w, TEXT_AREA)` (src/xdisp.c:3507) and then takes the
/// truncation or continuation glyph's width back off for a window with no
/// right fringe (src/xdisp.c:3508-3516) -- which is every terminal window.
/// `window_body_width (w, WINDOW_BODY_IN_PIXELS)` is that same text-area width.
///
/// A terminal window is expressed in columns first, because its pixel geometry
/// is derived from the character grid and GNU's reserve is exactly one column;
/// a window-system window keeps the exact pixel width.
fn window_body_row_edge(
    frames: &FrameManager,
    fid: FrameId,
    window: &crate::window::Window,
    is_terminal: bool,
    char_width: f32,
    line_wrap: LineWrap,
) -> Option<RowEdge> {
    let body_pixels = super::window_cmds::window_body_width_pixels(frames, fid, window);
    if body_pixels <= 0 {
        return None;
    }
    if is_terminal {
        let columns = (body_pixels as f32 / char_width.max(1.0)).floor() as usize;
        return Some(RowEdge::tty(columns, char_width, line_wrap));
    }
    Some(RowEdge::new(body_pixels as f32, line_wrap))
}

/// First byte of the display line that `from` sits on.
///
/// This is the position GNU rewinds to with `move_it_by_lines (&it, 0)`:
/// the beginning of FROM's *screen* line.  For a soft-wrapped line the true
/// screen line starts later than the logical one, so this returns the logical
/// line start and lets the scanner -- which knows [`RowEdge::wrap`] -- discard
/// the rows before FROM.  That is exactly what GNU's `it.current_y = start_y`
/// reset does after its own forward walk (src/xdisp.c:11906).
fn display_line_start_byte(buf: &neovm_edit::buffer::Buffer, from: EmacsBytePos) -> EmacsBytePos {
    let begin = buf.accessible_emacs_byte_region().start().get();
    let mut pos = from.get();
    while pos > begin {
        // Newline bytes cannot occur inside a multi-byte character in emacs
        // byte encoding, so a raw backwards scan is safe.
        if buf.emacs_byte_at_pos(EmacsBytePos::new(pos - 1)) == Some(b'\n') {
            break;
        }
        pos -= 1;
    }
    EmacsBytePos::new(pos)
}

fn resolve_live_window_for_text_pixel_size(
    frames: &FrameManager,
    window: Option<&Value>,
) -> Result<(FrameId, WindowId), Flow> {
    if window.is_none_or(|value| value.is_nil()) {
        let Some(frame) = frames.selected_frame() else {
            return Err(signal("error", vec![Value::string("No selected frame")]));
        };
        return Ok((frame.id, frame.selected_window));
    }

    let value = window.expect("non-nil window argument");
    let wid = value.as_window_id().map(WindowId);
    let Some(wid) = wid else {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("window-live-p"), *value],
        ));
    };
    frames
        .find_window_frame_id(wid)
        .map(|fid| (fid, wid))
        .ok_or_else(|| {
            signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("window-live-p"), *value],
            )
        })
}

/// (pos-visible-in-window-p &optional POS WINDOW PARTIALLY) -> boolean
///
/// Batch-compatible behavior: no window visibility is reported, so this
/// returns nil.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_pos_visible_in_window_p(args: &[Value]) -> EvalResult {
    expect_args_range("pos-visible-in-window-p", &args, 0, 3)?;
    if let Some(window) = args.get(1)
        && !window.is_nil()
    {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("window-live-p"), *window],
        ));
    }
    // POS can be nil (point), t (end of buffer), or an integer/marker.
    if let Some(pos) = args.first()
        && !pos.is_nil()
        && !pos.is_t()
        && !pos.is_bare_symbol_named("t")
    {
        expect_integer_or_marker(pos)?;
    }
    Ok(Value::NIL)
}

/// `(pos-visible-in-window-p &optional POS WINDOW PARTIALLY)` evaluator-backed variant.
///
/// Mirror GNU Emacs using current logical rows, including top/bottom clipping.
/// The last renderer presentation is not authoritative for a live-state query.
#[doc(hidden)]
pub fn builtin_pos_visible_in_window_p_ctx(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let symbol_mode = eval.symbol_mode();
    expect_args_range("pos-visible-in-window-p", &args, 0, 3)?;
    validate_optional_window_designator_in_state(
        &eval.frame_manager(),
        args.get(1),
        crate::emacs_core::window_cmds::WindowDomain::Live,
    )?;
    // GNU `pos_visible_p` (xdisp.c): `if (FRAME_INITIAL_P (frame)) return
    // false;` — nothing is ever visible on the bootstrap/--batch frame, no
    // matter where window-start sits.  It is a frame-kind rule, not a
    // `noninteractive` one: a real (GUI/tty) frame answers geometrically
    // from the CURRENT window-start even before redisplay has run, which is
    // what keeps queued interactive scrolls monotonic.  `window_scroll_*`
    // gate their recenter-around-point on exactly this predicate.
    let on_initial_frame = resolve_live_window_identity(&eval.frame_manager(), args.get(1))?
        .and_then(|(fid, _)| eval.frame_manager().get(fid))
        .is_some_and(|frame| frame.initial);
    if on_initial_frame {
        if let Some(pos) = args.first()
            && !pos.is_nil()
            && !pos.is_t()
            && !pos.is_symbol_named("t", symbol_mode)
        {
            expect_integer_or_marker(pos)?;
        }
        return Ok(Value::NIL);
    }
    // GNU pos_visible_p walks from the LIVE window start, not the renderer's
    // last presentation. A scroll command asks this before redisplay in order
    // to keep point visible; answering from the old presentation creates a
    // circular dependency and makes redisplay undo the scroll.
    if let Some(visibility) = live_position_visibility(eval, args.get(1), args.first())? {
        return Ok(visibility.into_lisp(args.get(2).is_some_and(|value| value.is_truthy())));
    }
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    pos_visible_in_window_p_impl(frames, &mut buffers, args)
}

fn pos_visible_in_window_p_impl(
    frames: &mut crate::window::FrameManager,
    buffers: &mut neovm_edit::buffer::BufferManagerMut<'_>,
    args: &[Value],
) -> EvalResult {
    expect_args_range("pos-visible-in-window-p", args, 0, 3)?;
    validate_optional_window_designator_in_state(
        &*frames,
        args.get(1),
        crate::emacs_core::window_cmds::WindowDomain::Live,
    )?;
    let partially = args.get(2).is_some_and(|v| v.is_truthy());
    let Some(ctx) = resolve_live_window_display_context(frames, buffers, args.get(1))? else {
        return Ok(Value::NIL);
    };
    let Some(pos_lisp) = resolve_pos_visible_target_lisp_pos(&ctx, args.first())? else {
        return Ok(Value::NIL);
    };
    let Some(metrics) = approximate_pos_visible_metrics(&ctx, pos_lisp) else {
        return Ok(Value::NIL);
    };
    if !partially && !metrics.fully_visible {
        return Ok(Value::NIL);
    }
    if !partially {
        return Ok(Value::T);
    }
    let mut out = vec![Value::fixnum(metrics.x), Value::fixnum(metrics.y)];
    if !metrics.fully_visible {
        out.extend([
            Value::fixnum(metrics.rtop),
            Value::fixnum(metrics.rbot),
            Value::fixnum(metrics.row_height),
            Value::fixnum(metrics.vpos),
        ]);
    }
    Ok(Value::list(out))
}

/// `(fringe-bitmaps-at-pos &optional POS WINDOW)`.
///
/// GNU keeps this in `src/fringe.c` (`Ffringe_bitmaps_at_pos`), but it is a
/// pure reader of the window's current matrix, so it lives here beside the
/// other matrix readers (`pos-visible-in-window-p`, `window-line-height`) that
/// share the redisplay-snapshot seam.
///
/// GNU locates the glyph row containing POS via `row_containing_pos` and
/// returns `(LEFT RIGHT OVERLAY)` from that row's three fringe slots, or nil
/// when no row contains POS. A row that carries no bitmaps still answers
/// `(nil nil nil)` — only an off-window POS gives nil.
#[doc(hidden)]
pub fn builtin_fringe_bitmaps_at_pos(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args_range("fringe-bitmaps-at-pos", &args, 0, 2)?;
    let window_arg = args.get(1).copied().unwrap_or(Value::NIL);
    // GNU opens with `w = decode_any_window (window);` (`src/fringe.c`), the
    // WIDEST decoder -- so a non-window signals `windowp`, not `window-live-p`:
    //
    //     (fringe-bitmaps-at-pos nil 'foo)  =>  (wrong-type-argument windowp foo)
    //
    // verified against GNU Emacs 31.1.  An internal or deleted window is
    // accepted by that decode and fails (or, for an internal window, crashes)
    // further in; neomacs rejecting them early is strictly better behaviour
    // and is left alone -- what is fixed here is the PREDICATE, which is
    // observable for every non-window argument.
    validate_optional_window_designator_in_state(
        &eval.frame_manager(),
        args.get(1),
        crate::emacs_core::window_cmds::WindowDomain::Any,
    )?;
    let Some((frame_id, window_id)) =
        resolve_live_window_identity(&eval.frame_manager(), args.get(1))?
    else {
        return Ok(Value::NIL);
    };
    // GNU reports the error against the window OBJECT, not the argument as
    // written, so a nil WINDOW still names the selected window.
    let window_value = if window_arg.is_nil() {
        Value::make_window(window_id.0)
    } else {
        window_arg
    };

    let Some(buffer_id) = eval
        .frame_manager()
        .get(frame_id)
        .and_then(|frame| frame.find_window(window_id))
        .and_then(|window| window.buffer_id())
    else {
        return Ok(Value::NIL);
    };
    let Some((begv, zv, buffer_point)) = eval.edit.buffers.get(buffer_id).map(|buffer| {
        (
            buffer.point_min_lisp_char_pos(),
            buffer.point_max_lisp_char_pos(),
            buffer.point_lisp_char_pos(),
        )
    }) else {
        return Ok(Value::NIL);
    };

    let textpos = match args.first() {
        Some(pos) if !pos.is_nil() => {
            let raw = neovm_edit::emacs_core::buffer::expect_integer_or_marker_in_buffers(
                &eval.edit.buffers,
                pos,
            )?;
            if raw < begv.to_one_based_usize() as i64 || raw > zv.to_one_based_usize() as i64 {
                return Err(signal(
                    LispCondition::ArgsOutOfRange,
                    vec![window_value, *pos],
                ));
            }
            LispCharPos1::from_one_based_usize(raw as usize)
        }
        // GNU: the selected window tracks the live buffer point, any other
        // window its own stored `w->pointm`.
        _ => {
            let is_selected = eval
                .frame_manager()
                .selected_frame()
                .is_some_and(|frame| frame.selected_window == window_id);
            if is_selected {
                buffer_point
            } else {
                eval.frame_manager()
                    .get(frame_id)
                    .and_then(|frame| frame.find_window(window_id))
                    .and_then(|window| match window {
                        crate::window::Window::Leaf { point, .. } => Some(*point),
                        _other => None,
                    })
                    .unwrap_or(begv)
            }
        }
    };

    let Some(fringe) = eval
        .frame_manager()
        .get(frame_id)
        .and_then(|frame| frame.redisplay_snapshot(window_id))
        .and_then(|snapshot| snapshot.fringe_bitmaps_for_buffer_pos(textpos))
    else {
        return Ok(Value::NIL);
    };

    let name = |index: crate::window::FringeBitmapIndex| {
        eval.fringe_bitmap_registry()
            .symbol_for_index(u32::from(index.0))
            .map(Value::from_sym_id)
            .unwrap_or(Value::NIL)
    };
    Ok(Value::list(vec![
        fringe.left.map(name).unwrap_or(Value::NIL),
        fringe.right.map(name).unwrap_or(Value::NIL),
        match fringe.overlay_arrow {
            crate::window::RowOverlayArrowBitmap::Absent => Value::NIL,
            crate::window::RowOverlayArrowBitmap::Unresolved => Value::T,
            crate::window::RowOverlayArrowBitmap::Bitmap(index) => name(index),
        },
    ]))
}

/// `(window-line-height &optional LINE WINDOW)` evaluator-backed variant.
///
/// GNU Emacs returns `(HEIGHT VPOS YPOS OFFBOT)` for a live GUI window.  We
/// approximate this from the current frame/window geometry so commands in
/// `simple.el` can reason about visual line movement without batch fallbacks.
#[doc(hidden)]
pub fn builtin_window_line_height(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args_range("window-line-height", args, 0, 2)?;
    validate_optional_window_designator(
        eval,
        args.get(1),
        crate::emacs_core::window_cmds::WindowDomain::Live,
    )?;
    let noninteractive = eval.noninteractive();
    if !noninteractive {
        let current = resolve_live_window_identity(&eval.frame_manager(), args.get(1))?.and_then(
            |(frame, window)| {
                let buffer = eval
                    .frame_manager()
                    .get(frame)?
                    .find_window(window)?
                    .buffer_id()?;
                eval.gnu_current_matrix_snapshot(frame, window, buffer)
            },
        );
        // GNU refuses an outdated current matrix before inspecting LINE.
        if current.is_none() {
            return Ok(Value::NIL);
        }
    }
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    window_line_height_impl(frames, &mut buffers, noninteractive, args)
}

fn window_line_height_impl(
    frames: &mut crate::window::FrameManager,
    buffers: &mut neovm_edit::buffer::BufferManagerMut<'_>,
    noninteractive: bool,
    args: &[Value],
) -> EvalResult {
    expect_args_range("window-line-height", &args, 0, 2)?;
    validate_optional_window_designator_in_state(
        &*frames,
        args.get(1),
        crate::emacs_core::window_cmds::WindowDomain::Live,
    )?;
    // GNU bails out here, AFTER decoding WINDOW and BEFORE looking at LINE
    // (`src/window.c`):
    //
    //     w = decode_live_window (window);
    //     if (noninteractive || w->pseudo_window_p)
    //       return Qnil;
    //     ...
    //     CHECK_FIXNUM (line);
    //
    // so in batch every call answers nil whatever LINE is -- there is no
    // display matrix to measure, which is exactly what the docstring's "Return
    // nil if window display is not up-to-date" describes.  Falling through to
    // the LINE type-check signalled `integerp` where GNU returns nil.  The
    // ORDER matters: a bad WINDOW must still signal, even though the answer
    // would have been nil anyway.
    if noninteractive {
        return Ok(Value::NIL);
    }
    if let Some((fid, wid)) = resolve_live_window_identity(frames, args.get(1))?
        && let Some(frame) = frames.get(fid)
        && let Some(snapshot) = frame.redisplay_snapshot(wid)
    {
        let line_spec = args.first().copied().unwrap_or(Value::NIL);
        let metrics = if line_spec.is_nil() {
            // GNU reads point's row from the current matrix redisplay just
            // built (`w->cursor.vpos`, window.c:2090-2097). The caller proved
            // that matrix current, so the completed redisplay answers; the
            // renderer's active presentation may still lag it.
            resolve_exact_visible_metrics(
                frames,
                buffers,
                args.get(1),
                None,
                PositionGeometrySource::Redisplay,
            )?
            .and_then(|(_, metrics)| {
                let vpos = snapshot.output_row_for_body_row(metrics.row);
                snapshot
                    .row_metrics(vpos)
                    .map(|row| snapshot_row_line_metrics(row, vpos))
            })
        } else if let Some(selector) = WindowLineSelector::from_lisp_value(line_spec) {
            snapshot_chrome_line_metrics(snapshot, selector)
        } else {
            let line_num = match line_spec.kind() {
                ValueKind::Fixnum(n) => n,
                _other => {
                    return Err(signal(
                        LispCondition::WrongTypeArgument,
                        vec![Value::symbol("integerp"), line_spec],
                    ));
                }
            };
            snapshot_text_line_metrics(snapshot, line_num)
        };
        if let Some(metrics) = metrics {
            return Ok(Value::list(vec![
                Value::fixnum(metrics.height),
                Value::fixnum(metrics.vpos),
                Value::fixnum(metrics.ypos),
                Value::fixnum(metrics.offbot),
            ]));
        }
        return Ok(Value::NIL);
    }
    // No redisplay snapshot means no current matrix, and GNU
    // `Fwindow_line_height` (src/window.c:2048) then answers nothing at all:
    //
    //   /* Fail if current matrix is not up-to-date.  */
    //   if (!w->window_end_valid || windows_or_buffers_changed
    //       || b->clip_changed || b->prevent_redisplay_optimizations_p
    //       || window_outdated (w))
    //     return Qnil;
    //
    // (src/window.c:2082-2089). Its docstring says what the nil is for: "Return
    // nil if window display is not up-to-date. In that case, use
    // `pos-visible-in-window-p' to obtain the information." A geometry
    // approximation offered here would be a number describing no matrix, in
    // place of GNU's refusal -- so the LINE argument is still type-checked, and
    // then nothing is answered.
    //
    // `pos-visible-in-window-p' keeps its approximation on purpose: GNU's
    // `pos_visible_p' does not read the matrix, it runs `move_it_to'. That
    // asymmetry is GNU's own, and it is the one the docstring points at.
    let line_spec = args.first().copied().unwrap_or(Value::NIL);
    if !line_spec.is_nil()
        && WindowLineSelector::from_lisp_value(line_spec).is_none()
        && !matches!(line_spec.kind(), ValueKind::Fixnum(_))
    {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("integerp"), line_spec],
        ));
    }
    Ok(Value::NIL)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VisualStepDirection {
    Left,
    Right,
}

fn visual_row_stops(
    snapshot: &WindowDisplaySnapshot,
    row: i64,
) -> Vec<crate::window::DisplayPointSnapshot> {
    let mut stops: Vec<crate::window::DisplayPointSnapshot> = snapshot
        .iter_row_points(row)
        .filter(|point| {
            matches!(
                point.role,
                crate::window::DisplayPointRole::Glyph
                    | crate::window::DisplayPointRole::InsertionBoundary
                    | crate::window::DisplayPointRole::SyntheticBoundary
            )
        })
        .collect();
    if let Some(metrics) = snapshot.row_metrics(row)
        && let Some(end_point) = snapshot.row_end_point(metrics)
        && !stops.iter().any(|p| p.buffer_pos == end_point.buffer_pos)
    {
        stops.push(end_point);
    }
    stops.sort_by_key(|p| (p.x, p.col, p.buffer_pos));
    stops.dedup_by_key(|p| p.buffer_pos);
    stops
}

/// Step one displayed character in visual order using a fresh rendered
/// `WindowDisplaySnapshot` (mirroring GNU `Fmove_point_visually`'s glyph-matrix
/// path in `src/xdisp.c:27153-27270`). Handles bidi-reordered runs (e.g. an RTL
/// run inside an LTR paragraph) and cross-row visual transitions. Returns `None`
/// when `pt` is not represented in the snapshot or the step leaves the rendered
/// viewport, so callers can fall back to the batch/off-screen path.
fn visual_step_in_snapshot(
    snapshot: &WindowDisplaySnapshot,
    pt: LispCharPos1,
    step: VisualStepDirection,
    paragraph_rtl: bool,
) -> Option<LispCharPos1> {
    if !snapshot.has_points() {
        return None;
    }
    let cur = snapshot.point_for_buffer_pos(pt)?;
    let stops = visual_row_stops(snapshot, cur.row);
    let cur_idx = stops.iter().position(|p| p.buffer_pos == cur.buffer_pos)?;
    match step {
        VisualStepDirection::Right if cur_idx + 1 < stops.len() => {
            return Some(stops[cur_idx + 1].buffer_pos);
        }
        VisualStepDirection::Left if cur_idx > 0 => {
            return Some(stops[cur_idx - 1].buffer_pos);
        }
        _ => {}
    }

    // Reached the visual edge of the current row: step to the adjacent row in
    // visual paragraph progression order (`src/xdisp.c:27225-27270`).
    let row_delta: i64 = match (step, paragraph_rtl) {
        (VisualStepDirection::Right, false) | (VisualStepDirection::Left, true) => 1,
        (VisualStepDirection::Left, false) | (VisualStepDirection::Right, true) => -1,
    };
    let next_row = cur.row + row_delta;
    let next_stops = visual_row_stops(snapshot, next_row);
    match step {
        VisualStepDirection::Right => next_stops
            .iter()
            .find(|p| p.buffer_pos != pt)
            .map(|p| p.buffer_pos),
        VisualStepDirection::Left => next_stops
            .iter()
            .rev()
            .find(|p| p.buffer_pos != pt)
            .map(|p| p.buffer_pos),
    }
}

/// `(move-point-visually DIRECTION)` -> new character position of point.
///
/// Mirrors GNU `Fmove_point_visually` (`src/xdisp.c:27120-27350`):
/// uses the rendered visual glyph order from the selected window's fresh
/// `WindowDisplaySnapshot` when available (handling bidi-reordered runs),
/// and falls back to paragraph-direction logical movement when no fresh
/// display snapshot covers point (e.g. batch mode or off-screen), signaling
/// `beginning-of-buffer` / `end-of-buffer` at accessible bounds.
#[doc(hidden)]
pub fn builtin_move_point_visually(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("move-point-visually", args, 1)?;
    let raw_dir = match args[0].kind() {
        ValueKind::Fixnum(v) => v,
        _other => {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("fixnump"), args[0]],
            ));
        }
    };
    let visual_step = if raw_dir > 0 {
        VisualStepDirection::Right
    } else {
        VisualStepDirection::Left
    };
    let mut dir: i64 = match visual_step {
        VisualStepDirection::Right => 1,
        VisualStepDirection::Left => -1,
    };

    let Some(buf_id) = eval.edit.buffers.current_buffer_id() else {
        return Err(signal(
            LispCondition::ArgsOutOfRange,
            vec![Value::fixnum(raw_dir), Value::fixnum(raw_dir)],
        ));
    };

    // Match GNU `Fmove_point_visually` (`src/xdisp.c:27317-27322`): query
    // `current-bidi-paragraph-direction` on the selected window's buffer (or
    // `left-to-right` if there is none), while moving `PT` in `current_buffer`.
    let selected_target = eval.frame_manager().selected_frame().and_then(|frame| {
        let wid = frame.selected_window;
        let win_buf_id = frame.find_window(wid).and_then(|win| win.buffer_id())?;
        Some((frame.id, wid, win_buf_id))
    });
    let mut paragraph_rtl = false;
    if let Some((_, _, win_buf_id)) = selected_target {
        let paragraph_dir =
            builtin_current_bidi_paragraph_direction(eval, &[Value::make_buffer(win_buf_id)])?;
        if paragraph_dir.as_bare_symbol_name() == Some("right-to-left") {
            paragraph_rtl = true;
            dir = -dir;
        }
    }

    let (pt_char, begv_char, zv_char) = {
        let Some(buf) = eval.edit.buffers.get(buf_id) else {
            return Err(signal(
                LispCondition::ArgsOutOfRange,
                vec![Value::fixnum(raw_dir), Value::fixnum(raw_dir)],
            ));
        };
        (
            buf.point_lisp_char_pos().as_i64(),
            buf.point_min_lisp_char_pos().as_i64(),
            buf.point_max_lisp_char_pos().as_i64(),
        )
    };

    // Prefer the fresh rendered visual glyph order when the selected window is
    // displaying `buf_id`, so RTL runs inside LTR paragraphs (and vice versa)
    // move strictly along displayed screen coordinates. Use the point-insensitive
    // motion snapshot query so consecutive visual moves reuse the still-valid
    // rendered glyph rows even as `point` advances across the line.
    let snapshot_target = if let Some((fid, wid, win_buf_id)) = selected_target
        && win_buf_id == buf_id
        && let Some(current) =
            eval.window_display_snapshot_freshness_at_live_point(fid, wid, buf_id)
        && let Some(snapshot) =
            eval.fresh_viewport_or_scroll_carried_snapshot_for_motion(fid, wid, buf_id, &current)
    {
        visual_step_in_snapshot(
            &snapshot,
            LispCharPos1::new(pt_char),
            visual_step,
            paragraph_rtl,
        )
        .map(LispCharPos1::as_i64)
        .filter(|pos| *pos >= begv_char && *pos <= zv_char)
    } else {
        None
    };

    let target_char = if let Some(pos) = snapshot_target {
        pos
    } else {
        if pt_char <= begv_char && dir < 0 {
            return Err(signal(LispCondition::BeginningOfBuffer, vec![]));
        }
        if pt_char >= zv_char && dir > 0 {
            return Err(signal(LispCondition::EndOfBuffer, vec![]));
        }
        (pt_char + dir).clamp(begv_char, zv_char)
    };

    let target_byte = {
        let buf = eval
            .edit
            .buffers
            .get(buf_id)
            .expect("live buffer checked above");
        buf.lisp_pos_to_emacs_byte_pos(LispCharPos1::new(target_char))
    };
    let _ = eval
        .edit
        .buffers
        .goto_buffer_emacs_byte_pos(buf_id, target_byte);
    if let Some(frame) = eval.frame_manager_mut().selected_frame_mut()
        && let Some(Window::Leaf {
            buffer_id, point, ..
        }) = frame.find_window_mut(frame.selected_window)
        && *buffer_id == buf_id
    {
        *point = LispCharPos1::new(target_char);
    }
    Ok(Value::fixnum(target_char))
}

/// (lookup-image-map MAP X Y) -> symbol or nil
///
/// Lookup an image map at coordinates. Stub implementation
/// returns nil while preserving arity validation.
#[doc(hidden)]
pub fn builtin_lookup_image_map(args: &[Value]) -> EvalResult {
    expect_args("lookup-image-map", &args, 3)?;
    if !args[0].is_nil() {
        expect_fixnum_arg("fixnump", &args[1])?;
        expect_fixnum_arg("fixnump", &args[2])?;
    }
    Ok(Value::NIL)
}

/// (current-bidi-paragraph-direction &optional BUFFER) -> symbol
///
/// Get the bidi paragraph direction. Returns the symbol 'left-to-right.
/// A UTF-8 lead byte / ASCII byte (GNU `CHAR_HEAD_P`): not a `0x80..=0xBF`
/// continuation byte.
fn bidi_is_char_head(byte: u8) -> bool {
    !(0x80..=0xBF).contains(&byte)
}

/// Byte position of the beginning of the line containing `pos`.
fn bidi_line_bol(buf: &Buffer, mut pos: usize, begv: usize) -> usize {
    while pos > begv {
        if buf.emacs_byte_at_pos(EmacsBytePos::new(pos - 1)) == Some(b'\n') {
            break;
        }
        pos -= 1;
    }
    pos
}

/// Byte position of the newline (or ZV) ending the line containing `pos`.
fn bidi_line_eol(buf: &Buffer, mut pos: usize, zv: usize) -> usize {
    while pos < zv {
        if buf.emacs_byte_at_pos(EmacsBytePos::new(pos)) == Some(b'\n') {
            break;
        }
        pos += 1;
    }
    pos
}

/// Whether `[bol, eol)` contains only whitespace — a bidi paragraph separator
/// (the default `bidi-paragraph-separate-re` is an empty/whitespace-only line).
fn bidi_line_blank(buf: &Buffer, bol: usize, eol: usize) -> bool {
    let mut b = bol;
    while b < eol {
        match buf.emacs_byte_at_pos(EmacsBytePos::new(b)) {
            Some(b' ') | Some(b'\t') | Some(0x0c) => b += 1,
            _ => return false,
        }
    }
    true
}

/// Start (byte) of the bidi paragraph containing `point`, mirroring GNU's
/// `bidi_paragraph_init` / `Fcurrent_bidi_paragraph_direction`: from point
/// (stepped back from end of buffer, and off a trailing whitespace-only line),
/// walk back across consecutive non-blank lines to the line after the previous
/// blank line (or BEGV). A single newline does not separate paragraphs.
fn bidi_paragraph_start(buf: &Buffer, point: usize, begv: usize, zv: usize) -> usize {
    let mut pos = point;
    if pos >= zv && pos > begv {
        pos -= 1;
        while pos > begv
            && !bidi_is_char_head(buf.emacs_byte_at_pos(EmacsBytePos::new(pos)).unwrap_or(0))
        {
            pos -= 1;
        }
    }
    let mut start = bidi_line_bol(buf, pos, begv);
    // If point sits on a blank line, use the previous non-blank line's paragraph.
    let eol = bidi_line_eol(buf, start, zv);
    if start > begv && bidi_line_blank(buf, start, eol) {
        while start > begv {
            let prev_bol = bidi_line_bol(buf, start - 1, begv);
            let blank = bidi_line_blank(buf, prev_bol, start - 1);
            start = prev_bol;
            if !blank {
                break;
            }
        }
    }
    // Walk back to the paragraph start over consecutive non-blank lines.
    while start > begv {
        let prev_eol = start - 1;
        let prev_bol = bidi_line_bol(buf, prev_eol, begv);
        if bidi_line_blank(buf, prev_bol, prev_eol) {
            break;
        }
        start = prev_bol;
    }
    start
}

fn bidi_buffer_var(
    ctx: &neovm_eval::emacs_core::eval::Context,
    buf_id: BufferId,
    name: &str,
) -> Value {
    // `bidi-display-reordering` / `bidi-paragraph-direction` are per-buffer slot
    // variables (BUFFER_OBJFWD), so read the slot directly (like indent.rs),
    // falling back to a buffer-local binding then the global value.
    if let Some(buf) = ctx.edit.buffers.get(buf_id) {
        if let Some(info) = neovm_edit::buffer::buffer::lookup_buffer_slot(name) {
            return buf.slots()[info.offset.index()];
        }
        if let Some(value) = buf.get_buffer_local(name) {
            return value;
        }
    }
    ctx.builtin_var_value_by_name(name).unwrap_or(Value::NIL)
}

#[doc(hidden)]
pub fn builtin_current_bidi_paragraph_direction(
    ctx: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let symbol_mode = ctx.symbol_mode();
    expect_args_range("current-bidi-paragraph-direction", &args, 0, 1)?;
    let ltr = Value::symbol("left-to-right");
    let rtl = Value::symbol("right-to-left");

    let buf_id = match args.first() {
        Some(b) if b.is_buffer() => match b.as_buffer_id() {
            Some(id) => id,
            None => return Ok(ltr),
        },
        Some(b) if !b.is_nil() => {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("bufferp"), *b],
            ));
        }
        _ => match ctx.edit.buffers.current_buffer_id() {
            Some(id) => id,
            None => return Ok(ltr),
        },
    };

    // GNU returns left-to-right when reordering is off or the buffer is unibyte.
    let multibyte = ctx
        .edit
        .buffers
        .get(buf_id)
        .map(|b| b.get_multibyte())
        .unwrap_or(false);
    if bidi_buffer_var(ctx, buf_id, "bidi-display-reordering").is_nil() || !multibyte {
        return Ok(ltr);
    }
    // An explicit `bidi-paragraph-direction` wins.
    let para_dir = bidi_buffer_var(ctx, buf_id, "bidi-paragraph-direction");
    if !para_dir.is_nil() {
        return Ok(para_dir);
    }

    // Auto-detect: scan the paragraph at point for the first strong character.
    let (begv, zv, point) = {
        let Some(buf) = ctx.edit.buffers.get(buf_id) else {
            return Ok(ltr);
        };
        let acc = buf.accessible_emacs_byte_region();
        (
            acc.start().get(),
            acc.end().get(),
            buf.point_emacs_byte_pos().get(),
        )
    };
    let para_start = {
        let Some(buf) = ctx.edit.buffers.get(buf_id) else {
            return Ok(ltr);
        };
        bidi_paragraph_start(buf, point, begv, zv)
    };

    let l = intern("L");
    let r = intern("R");
    let al = intern("AL");
    let mut p = para_start;
    let mut at_bol = true;
    while p < zv {
        let (code, len) = {
            let Some(buf) = ctx.edit.buffers.get(buf_id) else {
                break;
            };
            // A blank line after the paragraph start ends the paragraph.
            if at_bol && p > para_start {
                let eol = bidi_line_eol(buf, p, zv);
                if bidi_line_blank(buf, p, eol) {
                    break;
                }
            }
            match buf.char_code_after_emacs_byte_pos(EmacsBytePos::new(p)) {
                Some(c) => {
                    let len = buf
                        .char_after_emacs_byte_len(EmacsBytePos::new(p))
                        .map(|x| x.get().max(1))
                        .unwrap_or(1);
                    (c, len)
                }
                None => break,
            }
        };
        if code != b'\n' as u32 {
            let cls = ctx.funcall_general(
                Value::symbol("get-char-code-property"),
                vec![Value::fixnum(code as i64), Value::symbol("bidi-class")],
            )?;
            match cls.as_symbol_id(symbol_mode) {
                Some(s) if s == l => return Ok(ltr),
                Some(s) if s == r || s == al => return Ok(rtl),
                _ => {}
            }
        }
        at_bol = code == b'\n' as u32;
        p += len;
    }
    Ok(ltr)
}

/// `(bidi-resolved-levels &optional PARAGRAPH-DIRECTION)` -> nil
///
/// Batch compatibility: this currently returns nil and only enforces the
/// `fixnump` argument contract when PARAGRAPH-DIRECTION is non-nil.
#[doc(hidden)]
pub fn builtin_bidi_resolved_levels(args: &[Value]) -> EvalResult {
    expect_args_range("bidi-resolved-levels", &args, 0, 1)?;
    if let Some(direction) = args.first()
        && !direction.is_nil()
    {
        expect_fixnum_arg("fixnump", direction)?;
    }
    Ok(Value::NIL)
}

/// `(bidi-find-overridden-directionality STRING/START END/START STRING/END
/// &optional DIRECTION)` -> nil
///
/// Batch compatibility mirrors oracle argument guards:
/// - when arg3 is a string, this path accepts arg1/arg2 without additional
///   type checks and returns nil;
/// - when arg3 is nil, arg1 and arg2 must satisfy `integer-or-marker-p`.
#[doc(hidden)]
pub fn builtin_bidi_find_overridden_directionality(args: &[Value]) -> EvalResult {
    expect_args_range("bidi-find-overridden-directionality", &args, 3, 4)?;
    let third = &args[2];
    if third.is_nil() {
        expect_integer_or_marker(&args[0])?;
        expect_integer_or_marker(&args[1])?;
        return Ok(Value::NIL);
    }
    if !third.is_string() {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), *third],
        ));
    }
    Ok(Value::NIL)
}

/// `(move-to-window-line ARG)` -> integer
///
/// GNU `Fmove_to_window_line` (src/window.c:7498-7573) is four lines of real
/// work on top of `vertical-motion`, and every one of them is about SCREEN
/// lines:
///
/// ```c
///   else
///     Fgoto_char (w->start);
///   lines = displayed_window_lines (w);
///   if (NILP (arg))
///     XSETFASTINT (arg, lines / 2);
///   else
///     {
///       EMACS_INT iarg = XFIXNUM (Fprefix_numeric_value (arg));
///       if (iarg < 0)
///         iarg = iarg + lines;
///       arg = make_fixnum (iarg);
///     }
///   if (w->vscroll)
///     XSETINT (arg, XFIXNUM (arg) + 1);
///   return Fvertical_motion (arg, window, Qnil);
/// ```
///
/// So the answer is `vertical-motion`'s answer -- the number of screen lines
/// actually moved over, which is SMALLER than ARG when the buffer runs out --
/// and a positive ARG is not clamped to the window at all.  Verified under GNU
/// Emacs 31.0.90 in a 47-line TTY window: over 200 logical lines
/// `(move-to-window-line 100)` answers 100 and lands on line 101, while over a
/// three-line buffer `(move-to-window-line 5)` answers 3 and stops at ZV.
///
/// `displayed_window_lines` (src/window.c:7166-7211) pads the rows it walks
/// with the empty lines below them, so for a window with a uniform line height
/// it is the window's body height in lines; that is what is used here.  A
/// partially visible last line is not modelled.
#[doc(hidden)]
pub fn builtin_move_to_window_line(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("move-to-window-line", &args, 1)?;

    let Some(frame) = eval.frame_manager().selected_frame() else {
        return Err(signal(
            "error",
            vec![Value::string(
                "move-to-window-line called from unrelated buffer",
            )],
        ));
    };
    let wid = frame.selected_window;
    let (window_start, buf_id, vscroll_nonzero) = match frame.find_window(wid) {
        Some(Window::Leaf {
            window_start,
            buffer_id,
            vscroll,
            ..
        }) => (*window_start, *buffer_id, *vscroll != 0),
        _ => {
            return Err(signal(
                "error",
                vec![Value::string("Selected window is not a leaf window")],
            ));
        }
    };
    let Some(current_id) = eval.edit.buffers.current_buffer_id() else {
        return Err(signal("error", vec![Value::string("No current buffer")]));
    };
    // GNU: "This test is needed to make sure PT/PT_BYTE make sense in
    // w->contents when passed below to set_marker_both."
    if current_id != buf_id {
        return Err(signal(
            "error",
            vec![Value::string(
                "move-to-window-line called from unrelated buffer",
            )],
        ));
    }

    // GNU `displayed_window_lines (w)`.
    let window_value = Value::make_window(wid.0);
    let lines = super::window_cmds::builtin_window_body_height(eval, &[window_value, Value::NIL])
        .ok()
        .and_then(|value| value.as_fixnum())
        .unwrap_or(1)
        .max(1);

    let accessible = match eval.edit.buffers.get(buf_id) {
        Some(buf) => buf.accessible_emacs_byte_region(),
        None => return Err(signal("error", vec![Value::string("No buffer")])),
    };
    let start_byte = eval
        .edit
        .buffers
        .get(buf_id)
        .map(|buf| buf.lisp_pos_to_emacs_byte_pos(window_start));

    // GNU: `XFIXNUM (Fprefix_numeric_value (arg))`, so a RAW prefix argument
    // -- `(4)`, `-` -- is a number here, not a type error; the command is
    // `interactive "P"` and GNU never sees a bare integer from the keyboard.
    let mut arg = if args[0].is_nil() {
        lines / 2
    } else {
        let numeric =
            neovm_eval::emacs_core::builtins::misc_pure::builtin_prefix_numeric_value(&[args[0]])?;
        let value = numeric.as_fixnum().unwrap_or(0);
        if value < 0 { value + lines } else { value }
    };

    // GNU: when `w->start' is outside the accessible portion, recenter first;
    // otherwise simply start counting screen lines from `window-start'.
    match start_byte.filter(|byte| accessible.contains(*byte)) {
        Some(byte) => {
            let _ = eval
                .edit
                .buffers
                .goto_buffer_emacs_byte_pos(current_id, byte);
        }
        None => {
            neovm_edit::emacs_core::indent::vertical_motion(eval, &[Value::fixnum(-(lines / 2))])?;
            let point = eval
                .edit
                .buffers
                .get(current_id)
                .map(|buf| buf.emacs_byte_pos_to_lisp_char_pos(buf.point_emacs_byte_pos()));
            if let Some(point) = point {
                super::window_cmds::builtin_set_window_start(
                    eval,
                    &[window_value, Value::fixnum(point.as_i64())],
                )?;
            }
        }
    }

    // GNU: "Skip past a partially visible first line."
    if vscroll_nonzero {
        arg += 1;
    }

    neovm_edit::emacs_core::indent::vertical_motion(eval, &[Value::fixnum(arg), window_value])
}

/// (tool-bar-height &optional FRAME PIXELWISE) -> integer
///
/// Get the height of the tool bar. Returns 0 (no tool bar).
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_tool_bar_height(args: &[Value]) -> EvalResult {
    expect_args_range("tool-bar-height", &args, 0, 2)?;
    // Return 0 (no tool bar)
    Ok(Value::fixnum(0))
}

/// `(tool-bar-height &optional FRAME PIXELWISE)` evaluator-backed variant.
///
/// Accepts nil or any frame designator (`decode_any_frame`) for FRAME.
#[doc(hidden)]
pub fn builtin_tool_bar_height_ctx(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args_range("tool-bar-height", &args, 0, 2)?;
    let resolved = {
        let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
        super::window_cmds::resolve_any_frame_id_in_state(frames, &mut buffers, args.first())?
    };
    let super::window_cmds::ResolvedFrame::Live(fid) = resolved else {
        return Ok(Value::fixnum(0));
    };
    let frame = eval
        .frame_manager()
        .get(fid)
        .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
    let lines = frame
        .frame_parameter_int("tool-bar-lines")
        .unwrap_or(0)
        .max(0);
    if args.get(1).is_some_and(|pixelwise| !pixelwise.is_nil()) {
        Ok(Value::fixnum(frame.tool_bar_height as i64))
    } else {
        Ok(Value::fixnum(lines))
    }
}

/// (tab-bar-height &optional FRAME PIXELWISE) -> integer
///
/// Get the height of the tab bar. Returns 0 (no tab bar).
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_tab_bar_height(args: &[Value]) -> EvalResult {
    expect_args_range("tab-bar-height", &args, 0, 2)?;
    // Return 0 (no tab bar)
    Ok(Value::fixnum(0))
}

/// `(tab-bar-height &optional FRAME PIXELWISE)` evaluator-backed variant.
///
/// Accepts nil or any frame designator (`decode_any_frame`) for FRAME.
#[doc(hidden)]
pub fn builtin_tab_bar_height_ctx(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args_range("tab-bar-height", &args, 0, 2)?;
    let resolved = {
        let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
        super::window_cmds::resolve_any_frame_id_in_state(frames, &mut buffers, args.first())?
    };
    let super::window_cmds::ResolvedFrame::Live(fid) = resolved else {
        return Ok(Value::fixnum(0));
    };
    let frame = eval
        .frame_manager()
        .get(fid)
        .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
    let lines = frame
        .frame_parameter_int("tab-bar-lines")
        .unwrap_or(0)
        .max(0);
    if args.get(1).is_some_and(|pixelwise| !pixelwise.is_nil()) {
        Ok(Value::fixnum(frame.tab_bar_height as i64))
    } else {
        Ok(Value::fixnum(lines))
    }
}

/// (long-line-optimizations-p) -> boolean
///
/// GNU `Flong_line_optimizations_p` (`src/xdisp.c:20387-20394`): non-nil when
/// redisplay found a line longer than `long-line-threshold` in the current
/// buffer, so the long-line display shortcuts and the
/// `fontification-functions` narrowing are in effect.
#[doc(hidden)]
pub fn builtin_long_line_optimizations_p(
    ctx: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("long-line-optimizations-p", &args, 0)?;
    let present = ctx
        .edit
        .buffers
        .current_buffer()
        .is_some_and(|buffer| buffer.long_line_optimizations_p());
    Ok(if present { Value::T } else { Value::NIL })
}

fn validate_optional_window_designator(
    eval: &neovm_eval::emacs_core::eval::Context,
    value: Option<&Value>,
    predicate: crate::emacs_core::window_cmds::WindowDomain,
) -> Result<(), Flow> {
    validate_optional_window_designator_in_state(&eval.frame_manager(), value, predicate)
}

/// Validate an optional WINDOW argument against the GNU decoder the caller
/// names.
///
/// The domain used to arrive as a `&str` that chose only the error TEXT, while
/// the check was always `find_window` -- so asking for `window-live-p` still
/// admitted an internal window and merely misreported the reason on failure.
/// Taking `WindowDomain` makes the predicate and the lookup the same decision.
fn validate_optional_window_designator_in_state(
    frames: &crate::window::FrameManager,
    value: Option<&Value>,
    predicate: crate::emacs_core::window_cmds::WindowDomain,
) -> Result<(), Flow> {
    let Some(windowish) = value else {
        return Ok(());
    };
    if windowish.is_nil() {
        return Ok(());
    }
    let wid = if let Some(id) = windowish.as_window_id() {
        Some(WindowId(id))
    } else {
        windowish
            .as_fixnum()
            .filter(|&id| id >= 0)
            .map(|id| WindowId(id as u64))
    };
    if let Some(wid) = wid
        && crate::emacs_core::window_cmds::WindowDomainFrameOf::frame_of(predicate, frames, wid)
            .is_some()
    {
        return Ok(());
    }
    Err(signal(
        LispCondition::WrongTypeArgument,
        vec![Value::symbol(predicate.predicate()), *windowish],
    ))
}

fn validate_optional_buffer_designator(
    eval: &neovm_eval::emacs_core::eval::Context,
    value: Option<&Value>,
) -> Result<(), Flow> {
    validate_optional_buffer_designator_in_state(&eval.edit.buffers, value)
}

fn validate_optional_buffer_designator_in_state(
    buffers: &neovm_edit::buffer::BufferManager,
    value: Option<&Value>,
) -> Result<(), Flow> {
    let Some(bufferish) = value else {
        return Ok(());
    };
    if bufferish.is_nil() {
        return Ok(());
    }
    if let Some(id) = bufferish.as_buffer_id()
        && buffers.get(id).is_some()
    {
        return Ok(());
    }
    Err(signal(
        LispCondition::WrongTypeArgument,
        vec![Value::symbol("bufferp"), *bufferish],
    ))
}

fn resolve_optional_window_buffer(
    eval: &neovm_eval::emacs_core::eval::Context,
    value: Option<&Value>,
) -> Option<BufferId> {
    resolve_optional_window_buffer_in_state(&eval.frame_manager(), value)
}

fn resolve_optional_window_buffer_in_state(
    frames: &crate::window::FrameManager,
    value: Option<&Value>,
) -> Option<BufferId> {
    // GNU `Fformat_mode_line` (`src/xdisp.c:29029-29033`): `WINDOW` defaults to
    // `selected_window` and omitted `BUFFER` defaults to `w->contents` (the
    // resolved window's buffer, NOT `current_buffer`).
    resolve_mode_line_window(frames, value).and_then(crate::window::Window::buffer_id)
}

fn resolve_mode_line_buffer(
    eval: &neovm_eval::emacs_core::eval::Context,
    window: Option<&Value>,
    buffer: Option<&Value>,
) -> Option<BufferId> {
    if let Some(buf_val) = buffer
        && let Some(id) = buf_val.as_buffer_id()
    {
        return Some(id);
    }
    resolve_optional_window_buffer(eval, window)
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn resolve_mode_line_buffer_in_state(
    frames: &crate::window::FrameManager,
    window: Option<&Value>,
    buffer: Option<&Value>,
) -> Option<BufferId> {
    if let Some(buf_val) = buffer
        && let Some(id) = buf_val.as_buffer_id()
    {
        return Some(id);
    }
    resolve_optional_window_buffer_in_state(frames, window)
}

#[derive(Clone)]
struct ApproxWindowDisplayContext {
    body_height: i64,
    body_lines: i64,
    body_cols: i64,
    char_width: i64,
    char_height: i64,
    window_start: LispCharPos1,
    window_point: LispCharPos1,
    /// The buffer text from char `text_start` (the window start) on -- as much
    /// as the window's rows can show plus slack, or the rest of the buffer
    /// when that is shorter (`ApproxWindowText::bounded`). Copying the whole
    /// buffer made every `posn-at-point` O(Z): the company/corfu cliff.
    text: ApproxWindowText,
    /// The buffer's character count (`Z - 1`).
    total_chars: usize,
    /// The start of the window's last visible line (0-based char index),
    /// found by scanning the buffer's newlines in place, so a line longer
    /// than `text` still resolves exactly.
    last_visible_row_start: usize,
}

/// A window of buffer text, indexed by absolute 0-based char position.
#[derive(Clone)]
struct ApproxWindowText {
    start: usize,
    chars: Vec<char>,
    /// Whether `chars` runs to the end of the buffer.
    reaches_end: bool,
}

impl ApproxWindowText {
    /// The char at absolute position `index`, if this window holds it.
    fn get(&self, index: usize) -> Option<char> {
        index
            .checked_sub(self.start)
            .and_then(|offset| self.chars.get(offset).copied())
    }

    /// One past the last absolute position held.
    fn end(&self) -> usize {
        self.start + self.chars.len()
    }

    /// The first `\n` at or after absolute `from` within this window.
    fn find_newline(&self, from: usize) -> Option<usize> {
        let offset = from.checked_sub(self.start)?;
        self.chars
            .get(offset..)?
            .iter()
            .position(|ch| *ch == '\n')
            .map(|found| from + found)
    }
}

#[derive(Clone, Copy)]
struct ApproxVisibleMetrics {
    x: i64,
    y: i64,
    rtop: i64,
    rbot: i64,
    row_height: i64,
    vpos: i64,
    fully_visible: bool,
}

#[derive(Clone, Copy)]
struct WindowLineMetrics {
    height: i64,
    vpos: i64,
    ypos: i64,
    offbot: i64,
}

fn snapshot_tab_line_row(snapshot: &WindowDisplaySnapshot) -> Option<&DisplayRowSnapshot> {
    (snapshot.tab_line_height > 0)
        .then(|| snapshot.row_metrics(0))
        .flatten()
}

fn snapshot_header_line_row(snapshot: &WindowDisplaySnapshot) -> Option<&DisplayRowSnapshot> {
    if snapshot.header_line_height <= 0 {
        return None;
    }
    let row = i64::from(snapshot.tab_line_height > 0);
    snapshot.row_metrics(row)
}

fn snapshot_mode_line_row(snapshot: &WindowDisplaySnapshot) -> Option<&DisplayRowSnapshot> {
    if snapshot.mode_line_height <= 0 {
        return None;
    }
    snapshot.rows.iter().max_by_key(|row| row.row)
}

fn snapshot_chrome_line_metrics(
    snapshot: &WindowDisplaySnapshot,
    selector: WindowLineSelector,
) -> Option<WindowLineMetrics> {
    let row = match selector {
        WindowLineSelector::TabLine => snapshot_tab_line_row(snapshot)?,
        WindowLineSelector::HeaderLine => snapshot_header_line_row(snapshot)?,
        WindowLineSelector::ModeLine => snapshot_mode_line_row(snapshot)?,
    };
    Some(match selector {
        WindowLineSelector::TabLine | WindowLineSelector::HeaderLine => WindowLineMetrics {
            height: row.height,
            vpos: 0,
            ypos: 0,
            offbot: 0,
        },
        WindowLineSelector::ModeLine => WindowLineMetrics {
            height: row.height,
            vpos: 0,
            ypos: row.y,
            offbot: 0,
        },
    })
}

fn snapshot_text_rows(snapshot: &WindowDisplaySnapshot) -> Vec<&DisplayRowSnapshot> {
    let top_chrome_rows = snapshot.top_chrome_rows();
    let mode_row = snapshot_mode_line_row(snapshot).map(|row| row.row);
    let mut rows = snapshot
        .rows
        .iter()
        .filter(|row| row.row >= top_chrome_rows && Some(row.row) != mode_row)
        .collect::<Vec<_>>();
    rows.sort_by_key(|row| row.row);
    rows
}

/// GNU `Fwindow_line_height`'s `found_row` (window.c:2153-2156): YPOS is the
/// row's `y`, measured from the window top with the tab and header lines
/// included. VPOS is the caller's: the matrix row for LINE nil, the text-row
/// index for an integer LINE.
fn snapshot_row_line_metrics(row: &DisplayRowSnapshot, vpos: i64) -> WindowLineMetrics {
    WindowLineMetrics {
        height: row.height,
        vpos,
        ypos: row.y,
        offbot: 0,
    }
}

fn snapshot_text_line_metrics(
    snapshot: &WindowDisplaySnapshot,
    line_num: i64,
) -> Option<WindowLineMetrics> {
    let rows = snapshot_text_rows(snapshot);
    let idx = if line_num < 0 {
        rows.len() as i64 + line_num
    } else {
        line_num
    };
    if idx < 0 {
        return None;
    }
    rows.get(idx as usize)
        .map(|row| snapshot_row_line_metrics(row, idx))
}

fn resolve_live_window_display_context(
    frames: &crate::window::FrameManager,
    buffers: &neovm_edit::buffer::BufferManager,
    window: Option<&Value>,
) -> Result<Option<ApproxWindowDisplayContext>, Flow> {
    let Some((fid, wid)) = resolve_live_window_identity(frames, window)? else {
        return Ok(None);
    };
    live_window_display_context_for(frames, buffers, fid, wid)
}

/// Build the approximate display context for a window that has ALREADY been
/// resolved.
///
/// Callers that decoded their own argument must use this rather than
/// re-deriving an identity from the raw `Value`: `posn-at-x-y` takes a
/// FRAME-OR-WINDOW, and re-resolving its argument through the window-only rule
/// discarded the frame it had already accepted, so `(posn-at-x-y X Y FRAME)`
/// signalled `window-live-p` against a perfectly live frame.  One argument, one
/// decode.
fn live_window_display_context_for(
    frames: &crate::window::FrameManager,
    buffers: &neovm_edit::buffer::BufferManager,
    fid: FrameId,
    wid: WindowId,
) -> Result<Option<ApproxWindowDisplayContext>, Flow> {
    let Some(frame) = frames.get(fid) else {
        return Ok(None);
    };
    let Some(window_ref) = frame.find_window(wid) else {
        return Ok(None);
    };
    let Some(buffer_id) = window_ref.buffer_id() else {
        return Ok(None);
    };
    let Some(buffer) = buffers.get(buffer_id) else {
        return Ok(None);
    };

    let Window::Leaf {
        bounds,
        window_start,
        point,
        ..
    } = window_ref
    else {
        return Ok(None);
    };

    let char_width = frame.char_width.max(1.0).round() as i64;
    let char_height = frame.char_height.max(1.0).round() as i64;
    let body_top = bounds.y.max(0.0) as i64;
    let body_bottom = (bounds.y + bounds.height).max(0.0) as i64
        - if frame.minibuffer_window == Some(wid) {
            0
        } else {
            char_height
        };
    let body_height = (body_bottom - body_top).max(1);
    let body_lines = ((body_height + char_height - 1) / char_height).max(1);
    let body_cols = ((bounds.width.max(1.0) as i64 + char_width - 1) / char_width).max(1);
    let window_point = if frame.selected_window == wid {
        buffer.point_char_pos().to_lisp()
    } else {
        (*point).max(LispCharPos1::ONE)
    };
    let total_chars = buffer.total_char_len().get();
    let text_start = window_start
        .to_one_based_usize()
        .saturating_sub(1)
        .min(total_chars);
    // Every visual row the approximations count consumes at most
    // `wrap_cols + 1` characters (a wrapped segment or a line and its
    // newline), so this many characters from the window start cover every
    // row the window shows with two rows to spare; see
    // `approximate_point_at_coords` for why the spare rows are needed.
    let wrap_cols = body_cols.saturating_sub(1).max(1) as usize;
    let budget = if bounded_window_text_enabled() {
        (body_lines as usize)
            .saturating_add(2)
            .saturating_mul(wrap_cols + 1)
            .saturating_add(1)
    } else {
        usize::MAX
    };
    let text = approx_window_text(buffer, text_start, text_start.saturating_add(budget));
    let last_visible_row_start = nth_line_start_in_buffer(
        buffer,
        text_start,
        body_lines.saturating_sub(1),
        total_chars,
    );

    Ok(Some(ApproxWindowDisplayContext {
        body_height,
        body_lines,
        body_cols,
        char_width,
        char_height,
        window_start: *window_start,
        window_point,
        text,
        total_chars,
        last_visible_row_start,
    }))
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static REDISPLAY_IDLE_SKIP_OVERRIDE: std::cell::Cell<Option<bool>> =
        const { std::cell::Cell::new(None) };
}

/// Force `NEOMACS_REDISPLAY_IDLE_SKIP` on this thread (tests only).
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn set_redisplay_idle_skip_for_test(enabled: Option<bool>) {
    REDISPLAY_IDLE_SKIP_OVERRIDE.with(|cell| cell.set(enabled));
}

/// `NEOMACS_REDISPLAY_IDLE_SKIP=on` (P3.5 J): `(redisplay t)` also skips the
/// layout when the visible state is unchanged. GNU 31.1 ignores the historical
/// FORCE argument (dispnew.c:Fredisplay); unchanged windows still skip layout.
/// Read once; default on. Explicit off retains forced layout.
pub(crate) fn redisplay_idle_skip_enabled() -> bool {
    // Same rule as the override's own gate (and its authority setter): the
    // moved idle-redisplay tests set it, so the read must exist there too.
    #[cfg(any(test, feature = "test-support"))]
    if let Some(enabled) = REDISPLAY_IDLE_SKIP_OVERRIDE.with(std::cell::Cell::get) {
        return enabled;
    }
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        matches!(
            std::env::var("NEOMACS_REDISPLAY_IDLE_SKIP")
                .ok()
                .map(|value| value.trim().to_ascii_lowercase())
                .as_deref(),
            None | Some("on" | "1" | "true" | "yes")
        )
    })
}

#[cfg(test)]
thread_local! {
    static BOUNDED_WINDOW_TEXT_OVERRIDE: std::cell::Cell<Option<bool>> =
        const { std::cell::Cell::new(None) };
}

/// Force `NEOMACS_POSN_BOUNDED_TEXT` on this thread (tests only).
#[cfg(test)]
pub(crate) fn set_bounded_window_text_for_test(enabled: Option<bool>) {
    BOUNDED_WINDOW_TEXT_OVERRIDE.with(|cell| cell.set(enabled));
}

/// `NEOMACS_POSN_BOUNDED_TEXT=on` (P3.5 H): the approximate window geometry
/// behind `pos-visible-in-window-p` and `posn-at-x-y` when canonical
/// geometry is unavailable reads only the text the window can show.
/// `posn-at-point` and `window-text-pixel-size` use separate exact paths.
/// Off, the fallback copies to the buffer end, O(Z) per call. Read once;
/// unset defaults on; explicit empty/unknown settings retain the old path.
fn bounded_window_text_enabled() -> bool {
    #[cfg(test)]
    if let Some(enabled) = BOUNDED_WINDOW_TEXT_OVERRIDE.with(std::cell::Cell::get) {
        return enabled;
    }
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        parse_bounded_window_text_os_knob(std::env::var_os("NEOMACS_POSN_BOUNDED_TEXT").as_deref())
    })
}

fn parse_bounded_window_text_knob(value: Option<&str>) -> bool {
    match value.map(str::trim) {
        None => true,
        Some(value) => matches!(
            value.to_ascii_lowercase().as_str(),
            "on" | "1" | "true" | "yes"
        ),
    }
}

/// Only an absent setting selects the default. A present non-Unicode value
/// is unknown and keeps the baseline, like any other unrecognized setting.
fn parse_bounded_window_text_os_knob(value: Option<&std::ffi::OsStr>) -> bool {
    match value {
        None => parse_bounded_window_text_knob(None),
        Some(value) => value
            .to_str()
            .is_some_and(|value| parse_bounded_window_text_knob(Some(value))),
    }
}

/// [`live_window_display_context_for`] holding the rest of the buffer from
/// the window start: for a coordinate below every row the window shows.
fn live_window_display_context_with_all_text(
    frames: &crate::window::FrameManager,
    buffers: &neovm_edit::buffer::BufferManager,
    fid: FrameId,
    wid: WindowId,
) -> Result<Option<ApproxWindowDisplayContext>, Flow> {
    let Some(mut ctx) = live_window_display_context_for(frames, buffers, fid, wid)? else {
        return Ok(None);
    };
    let Some(buffer) = frames
        .get(fid)
        .and_then(|frame| frame.find_window(wid))
        .and_then(|window| window.buffer_id())
        .and_then(|buffer_id| buffers.get(buffer_id))
    else {
        return Ok(None);
    };
    ctx.text = approx_window_text(buffer, ctx.text.start, ctx.total_chars);
    Ok(Some(ctx))
}

#[cfg(test)]
thread_local! {
    static APPROX_WINDOW_TEXT_COPIED_CHARS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The buffer's characters in `[start, end)` (0-based, clamped to Z).
fn approx_window_text(
    buffer: &neovm_edit::buffer::Buffer,
    start: usize,
    end: usize,
) -> ApproxWindowText {
    let total_chars = buffer.total_char_len().get();
    let end = end.min(total_chars);
    let start = start.min(end);
    #[cfg(test)]
    APPROX_WINDOW_TEXT_COPIED_CHARS.with(|count| count.set(count.get() + end - start));
    let byte = |char_pos: usize| {
        buffer.char_pos_to_emacs_byte_pos_clamped(neovm_edit::buffer::CharPos0::new(char_pos))
    };
    let chars = buffer
        .buffer_substring_range(neovm_edit::buffer::EmacsByteRange::new(
            byte(start),
            byte(end),
        ))
        .chars()
        .collect();
    ApproxWindowText {
        start,
        chars,
        reaches_end: end == total_chars,
    }
}

/// The char position past the `lines`-th newline at or after `start`, or Z
/// when the buffer has fewer: `nth_visible_row_start_char` over the whole
/// buffer, scanned in place.
fn nth_line_start_in_buffer(
    buffer: &neovm_edit::buffer::Buffer,
    start: usize,
    lines: i64,
    total_chars: usize,
) -> usize {
    let start = start.min(total_chars);
    let Ok(lines) = usize::try_from(lines) else {
        return start;
    };
    if lines == 0 {
        return start;
    }
    let from = buffer.char_pos_to_emacs_byte_pos_clamped(neovm_edit::buffer::CharPos0::new(start));
    let limit =
        buffer.char_pos_to_emacs_byte_pos_clamped(neovm_edit::buffer::CharPos0::new(total_chars));
    let (past, crossed) = buffer.nth_newline_emacs_byte(from, limit, lines);
    if crossed < lines {
        return total_chars;
    }
    buffer.emacs_byte_pos_to_char_pos_clamped(past).get()
}

fn approx_wrap_cols(ctx: &ApproxWindowDisplayContext) -> i64 {
    // GNU TTY redisplay reserves one column for the continuation glyph on
    // wrapped rows, so an 80-column text area displays 79 source characters
    // before wrapping to the next visual row.
    ctx.body_cols.saturating_sub(1).max(1)
}

#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
fn resolve_live_window_identity(
    frames: &crate::window::FrameManager,
    window: Option<&Value>,
) -> Result<Option<(FrameId, WindowId)>, Flow> {
    let Some(windowish) = window else {
        return Ok(frames
            .selected_frame()
            .map(|frame| (frame.id, frame.selected_window)));
    };
    if windowish.is_nil() {
        return Ok(frames
            .selected_frame()
            .map(|frame| (frame.id, frame.selected_window)));
    }
    let wid = if let Some(id) = windowish.as_window_id() {
        WindowId(id)
    } else if let Some(id) = windowish.as_fixnum().filter(|&id| id >= 0) {
        WindowId(id as u64)
    } else {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("window-live-p"), *windowish],
        ));
    };
    for fid in frames.frame_list() {
        if frames
            .get(fid)
            .is_some_and(|frame| frame.find_window(wid).is_some())
        {
            return Ok(Some((fid, wid)));
        }
    }
    Ok(None)
}

fn resolve_pos_visible_target_lisp_pos(
    ctx: &ApproxWindowDisplayContext,
    pos: Option<&Value>,
) -> Result<Option<LispCharPos1>, Flow> {
    resolve_target_position_value(pos, ctx.total_chars, ctx.window_point, || {
        ctx.last_visible_row_start
    })
}

/// Decode only the target position. Exact geometry consumers do not need an
/// approximate text copy, and ordinary point/integer queries need no line scan.
fn resolve_target_position_value(
    pos: Option<&Value>,
    total_chars: usize,
    window_point: LispCharPos1,
    last_visible_row_start: impl FnOnce() -> usize,
) -> Result<Option<LispCharPos1>, Flow> {
    let lisp_pos = match pos {
        Some(value) if value.is_t() || value.is_bare_symbol_named("t") => {
            last_visible_row_start().saturating_add(1)
        }
        Some(value) if !value.is_nil() => {
            expect_integer_or_marker(value)?;
            value.as_int().unwrap_or(0).max(1) as usize
        }
        _ => window_point.to_one_based_usize(),
    };
    Ok(Some(LispCharPos1::from_one_based_usize(
        lisp_pos.min(total_chars.saturating_add(1)),
    )))
}

fn resolve_live_target_position(
    frames: &crate::window::FrameManager,
    buffers: &neovm_edit::buffer::BufferManager,
    fid: FrameId,
    wid: WindowId,
    pos: Option<&Value>,
) -> Result<Option<LispCharPos1>, Flow> {
    let Some(frame) = frames.get(fid) else {
        return Ok(None);
    };
    let Some(window) = frame.find_window(wid) else {
        return Ok(None);
    };
    let Some(buffer) = window.buffer_id().and_then(|id| buffers.get(id)) else {
        return Ok(None);
    };
    let Window::Leaf {
        bounds,
        window_start,
        point,
        ..
    } = window
    else {
        return Ok(None);
    };
    let window_point = if frame.selected_window == wid {
        buffer.point_char_pos().to_lisp()
    } else {
        (*point).max(LispCharPos1::ONE)
    };
    let total_chars = buffer.total_char_len().get();
    resolve_target_position_value(pos, total_chars, window_point, || {
        // Preserve the approximate POS=t convention without materializing text.
        // This scan is lazy: the common point and integer cases are O(1).
        let char_height = frame.char_height.max(1.0).round() as i64;
        let body_top = bounds.y.max(0.0) as i64;
        let body_bottom = (bounds.y + bounds.height).max(0.0) as i64
            - if frame.minibuffer_window == Some(wid) {
                0
            } else {
                char_height
            };
        let body_height = (body_bottom - body_top).max(1);
        let body_lines = ((body_height + char_height - 1) / char_height).max(1);
        let start = window_start
            .to_one_based_usize()
            .saturating_sub(1)
            .min(total_chars);
        nth_line_start_in_buffer(buffer, start, body_lines.saturating_sub(1), total_chars)
    })
}

/// The visual row and column of `lisp_pos` counted from `start_char`.
///
/// When the scan runs past the context's text it has already counted more
/// rows than the window shows (the text covers them all), so the position is
/// reported on the row reached, which every caller treats as not visible.
fn row_col_for_lisp_pos(
    ctx: &ApproxWindowDisplayContext,
    start_char: usize,
    lisp_pos: LispCharPos1,
    wrap_cols: i64,
) -> Option<(i64, i64)> {
    let lisp_pos = usize::try_from(lisp_pos.as_i64().max(1)).ok()?;
    let target = lisp_pos.saturating_sub(1).min(ctx.total_chars);
    let mut row = 0_i64;
    let mut col = 0_i64;
    let wrap_cols = wrap_cols.max(1);
    let mut idx = start_char.min(ctx.total_chars);
    while idx < target {
        let Some(ch) = ctx.text.get(idx) else {
            debug_assert!(row >= ctx.body_lines, "the text covers every visible row");
            return Some((row.max(ctx.body_lines), col));
        };
        if ch == '\n' {
            row += 1;
            col = 0;
        } else {
            col += 1;
            if col >= wrap_cols && idx + 1 < target {
                row += 1;
                col = 0;
            }
        }
        idx += 1;
    }
    Some((row, col))
}

fn approximate_pos_visible_metrics(
    ctx: &ApproxWindowDisplayContext,
    pos_lisp: LispCharPos1,
) -> Option<ApproxVisibleMetrics> {
    if pos_lisp < ctx.window_start {
        return None;
    }
    let start_char = usize::try_from(ctx.window_start.as_i64().max(1))
        .ok()?
        .saturating_sub(1);
    let (row, col) = row_col_for_lisp_pos(ctx, start_char, pos_lisp, approx_wrap_cols(ctx))?;
    if row < 0 || row >= ctx.body_lines {
        return None;
    }
    let row_metrics = window_row_metrics(ctx, row);
    Some(ApproxVisibleMetrics {
        x: col.saturating_mul(ctx.char_width),
        y: row_metrics.ypos,
        rtop: 0,
        rbot: row_metrics.offbot,
        row_height: row_metrics.height,
        vpos: row_metrics.vpos,
        fully_visible: row_metrics.offbot == 0,
    })
}

fn window_row_metrics(ctx: &ApproxWindowDisplayContext, row: i64) -> WindowLineMetrics {
    let ypos = row.saturating_mul(ctx.char_height);
    let row_bottom = (row + 1).saturating_mul(ctx.char_height);
    let offbot = (row_bottom - ctx.body_height).max(0);
    WindowLineMetrics {
        height: (ctx.char_height - offbot).max(1),
        vpos: row,
        ypos,
        offbot,
    }
}

/// A completed logical visibility query. Missing layout is represented by
/// `None` at the query seam, never by `NotVisible`, so an authoritative negative
/// answer cannot fall through to stale presented geometry or an approximation.
enum PositionVisibility {
    NotVisible,
    Fully {
        x: i64,
        y: i64,
    },
    Partially {
        x: i64,
        y: i64,
        top: i64,
        bottom: i64,
        height: i64,
        row: i64,
    },
}

impl PositionVisibility {
    fn into_lisp(self, partially: bool) -> Value {
        match (self, partially) {
            (Self::NotVisible, _) | (Self::Partially { .. }, false) => Value::NIL,
            (Self::Fully { .. }, false) => Value::T,
            (Self::Fully { x, y }, true) => Value::list(vec![Value::fixnum(x), Value::fixnum(y)]),
            (
                Self::Partially {
                    x,
                    y,
                    top,
                    bottom,
                    height,
                    row,
                },
                true,
            ) => Value::list(
                vec![x, y, top, bottom, height, row]
                    .into_iter()
                    .map(Value::fixnum)
                    .collect(),
            ),
        }
    }
}

/// Where GNU `pos_visible_p` (xdisp.c) takes the X of a character displayed
/// from a display vector.  Its walk stops on the vector's LAST glyph, so it
/// re-walks from window start to the previous position and reports the x
/// reached after consuming that character (the "Hack alert" branch).  That
/// re-walk has not produced the line-number glyphs when the previous
/// character starts its row, so the gutter is not in that x, and at a row
/// start it takes the glyph row's x.  `posn-at-point' inherits the result
/// through `posn-at-x-y'.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DisplayVectorRewalk {
    /// The position starts its line or the window: GNU reports the row's x.
    RowStart,
    /// GNU reports the x reached after this previous position.
    AfterPrevious(LispCharPos1),
}

impl DisplayVectorRewalk {
    /// `None` unless POS shows its character through a non-empty display
    /// vector, which is when GNU's walk ends in GET_FROM_DISPLAY_VECTOR:
    /// - an entry of the display table `window_display_table' selects
    ///   (window.c): the window's own table, else `buffer-display-table'
    ///   (its default included), else `standard-display-table', counted
    ///   only when it is a `DISP_TABLE_P' table (disptab.h);
    /// - otherwise a C0 control other than TAB and newline, or DEL, which
    ///   GNU shows as a `^X' or `\\ooo' escape vector.
    /// An EMPTY vector displays nothing, so GNU's walk does not stop on it.
    /// A `display' property on the character, or a `glyphless-char-display'
    /// mapping for it, sends GNU down other branches (handle_stop's string,
    /// image and stretch methods; IT_GLYPHLESS), so neither is a vector here.
    fn for_position(
        eval: &neovm_eval::emacs_core::eval::Context,
        window_id: WindowId,
        buffer_id: neovm_edit::buffer::BufferId,
        window_start: LispCharPos1,
        pos: LispCharPos1,
    ) -> Option<Self> {
        let buffer = eval.edit.buffers.get(buffer_id)?;
        let byte = buffer.lisp_pos_to_emacs_byte_pos(pos);
        let ch = buffer.char_after_emacs_byte_pos(byte)?;
        let after_newline = buffer.char_before_emacs_byte_pos(byte) == Some('\n');
        let vars = eval.variables();
        let table = neovm_value::chartab::DisplayTable::select(
            Some(eval.frame_manager().window_display_table(window_id)),
            vars.value_in_buffer_by_name(Some(buffer), "buffer-display-table"),
            vars.value_in_buffer_by_name(Some(buffer), "standard-display-table"),
        );
        let graphical = eval
            .frame_manager()
            .frame_list()
            .into_iter()
            .filter_map(|fid| eval.frame_manager().get(fid))
            .find(|frame| frame.find_window(window_id).is_some())
            .is_some_and(|frame| frame.effective_window_system().is_some());
        let glyphless = vars
            .value_in_buffer_by_name(Some(buffer), "glyphless-char-display")
            .is_some_and(|table| glyphless_method_p(table, ch, graphical));
        let displayed_by_vector = match table.and_then(|table| table.char_vector(ch as i64)) {
            Some(entry) => entry
                .as_vector_data()
                .is_some_and(|glyphs| !glyphs.is_empty()),
            None => !glyphless && ((ch < ' ' && ch != '\t' && ch != '\n') || ch == '\u{7f}'),
        };
        if !displayed_by_vector {
            return None;
        }
        // `get-char-property' for WINDOW: text property, or an overlay that
        // applies to this window (an overlay's `window' property can limit
        // it to another one).
        let display =
            neovm_edit::emacs_core::textprop::builtin_get_char_property_with_window_lookup(
                eval.variables(),
                &eval.edit.buffers,
                neovm_eval::emacs_core::eval::data::window_state::char_property_window_lookup(
                    Some(&eval.frame_manager()),
                ),
                &[
                    Value::fixnum(pos.as_i64()),
                    Value::symbol("display"),
                    Value::make_window(window_id.0),
                ],
            )
            .is_ok_and(|spec| replacing_display_spec_p(spec, graphical));
        if display {
            return None;
        }
        if pos.as_i64() < 2 || window_start >= pos || after_newline {
            return Some(Self::RowStart);
        }
        Some(Self::AfterPrevious(LispCharPos1::new(pos.as_i64() - 1)))
    }

    /// The x GNU reports, given point's own glyph x, the x where its row's
    /// text starts after the line-number gutter, and the previous
    /// position's display point.  Every x here is in Neomacs's text-area
    /// coordinates, which already carry GNU's hscroll subtraction.
    ///
    /// GNU's re-walk stops after the previous character.  It has produced
    /// the line number only once it has emitted a glyph past the row's
    /// first column.  So the gutter is in the reported x only when the
    /// previous character is a visible glyph past column 0.  In every
    /// other case GNU reports point's own gutter-less x, which is the
    /// previous character's unscrolled end less the hscroll:
    /// - the previous character starts the row;
    /// - it is hidden by the hscroll;
    /// - it straddles the hscroll edge;
    /// - it is under the left-truncation mark;
    /// - point starts its line.
    fn reported_x(
        self,
        glyph_x: i64,
        gutter_x: i64,
        previous_point: impl FnOnce(LispCharPos1) -> Option<PreviousPoint>,
    ) -> i64 {
        // A position the hscroll hides already carries GNU's x: its own
        // unscrolled start less the hscroll, with no gutter.
        if glyph_x < 0 {
            return glyph_x;
        }
        match self {
            Self::RowStart => glyph_x - gutter_x,
            Self::AfterPrevious(previous) => match previous_point(previous) {
                Some(PreviousPoint::Visible { x, width, col }) if col > 0 => x + width,
                Some(PreviousPoint::Visible { .. } | PreviousPoint::Hidden) | None => {
                    glyph_x - gutter_x
                }
            },
        }
    }
}

/// The x where ROW's text starts after the line-number gutter: the first
/// drawn glyph's x less the columns before it.  Cells before the first
/// drawn glyph -- the left-truncation mark and the visible part of a
/// character straddling the hscroll edge -- are whole columns.
fn row_gutter_x(snapshot: &WindowDisplaySnapshot, row: i64, column_width: i64) -> i64 {
    let lnum_cols = snapshot.line_number_cols;
    snapshot
        .iter_row_points(row)
        .filter(|point| point.role.is_position())
        .min_by_key(|point| point.col)
        .map_or(0, |point| {
            point.x - point.col.saturating_sub(lnum_cols) * column_width
        })
}

/// The previous position as `DisplayVectorRewalk::reported_x' needs it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PreviousPoint {
    /// Hidden by the hscroll: no glyph of its own is on the row.
    Hidden,
    /// Drawn on the row at X with WIDTH, in display column COL.
    Visible { x: i64, width: i64, col: i64 },
}

impl PreviousPoint {
    fn from_display_point(point: &crate::window::DisplayPointSnapshot, hidden: bool) -> Self {
        // Hidden is decided from the position's column against the hscroll,
        // not from the marker drawn at the first visible column: that
        // marker may stand on a visible character.
        if hidden || point.x < 0 || !point.role.is_position() {
            Self::Hidden
        } else {
            Self::Visible {
                x: point.x,
                width: point.width,
                col: point.col,
            }
        }
    }
}

/// The display-vector rewalk for POS in WINDOW_ID's buffer, if any.
/// Whether GNU's `lookup_glyphless_char_display' (xdisp.c) gives CH a
/// glyphless method in TABLE: the table needs an extra slot, a (GUI . TTY)
/// entry is split by frame kind, and only a known method or a string
/// counts (`acronym' only as a string); anything else falls back to nil.
fn glyphless_method_p(table: Value, ch: char, graphical: bool) -> bool {
    if !table.is_char_table()
        || table
            .as_char_table_obj()
            .is_none_or(|obj| obj.extras.is_empty())
    {
        return false;
    }
    let Ok(mut method) = neovm_value::chartab::ct_lookup(&table, ch as i64) else {
        return false;
    };
    if method.is_cons() {
        method = if graphical {
            method.cons_car()
        } else {
            method.cons_cdr()
        };
    }
    // `acronym' is a method only as a string (GLYPHLESS_DISPLAY_ACRONYM,
    // xdisp.c); the bare symbol is not one of the accepted methods.
    method.is_string()
        || ["zero-width", "thin-space", "empty-box", "hex-code"]
            .into_iter()
            .any(|name| method == Value::symbol(name))
}

/// Whether a `display' property value REPLACES the text it covers, which
/// sends GNU's iterator to a string, image, stretch or fringe instead of the
/// character.  This follows handle_display_spec and
/// handle_single_display_spec (xdisp.c):
/// - `(disable-eval SPEC)' is SPEC with evaluation off;
/// - a list or vector of specs replaces when one of them does;
/// - `(when FORM . SPEC)' applies SPEC when FORM is `t'.  When FORM is nil,
///   or evaluation is disabled, it does not apply.  A FORM that needs
///   evaluating is NOT evaluated here, so such a spec is treated as not
///   applying; GNU would `dsafe_eval' it;
/// - `(left-fringe ...)' and `(right-fringe ...)' always replace;
/// - `((margin LOCATION) VALUE)' with LOCATION nil, `left-margin' or
///   `right-margin', or a bare VALUE, replaces when VALUE is valid: a
///   string, an image spec on a graphical frame, a `(space ...)' spec, or
///   an `xwidget' spec.
/// `(raise ...)', `(height ...)', `(space-width ...)', `(slice ...)' and
/// the like only modify how the character is drawn.
fn replacing_display_spec_p(spec: Value, graphical: bool) -> bool {
    // `(disable-eval SPEC)' only stops evaluation, and nothing is evaluated
    // here, so it is SPEC.
    let mut spec = spec;
    if spec.is_cons() && spec.cons_car() == Value::symbol("disable-eval") {
        let rest = spec.cons_cdr();
        spec = if rest.is_cons() {
            rest.cons_car()
        } else {
            Value::NIL
        };
    }
    let symbol = |value: Value, name: &'static str| value == Value::symbol(name);
    // handle_display_spec walks SPEC as a list of specs unless its head
    // names a single spec (xdisp.c handle_display_spec): `image',
    // `xwidget', `space', `when', `slice', `space-width', `height', `raise',
    // a `(margin ...)' cons, `left-fringe', `right-fringe', `min-width', or
    // nil.  A string head, as in ("CR" (raise 0.2)), is a list.
    let list_of_specs = |spec: Value| {
        if !spec.is_cons() {
            return false;
        }
        let head = spec.cons_car();
        if head.is_nil() || (head.is_cons() && symbol(head.cons_car(), "margin")) {
            return false;
        }
        ![
            "image",
            "xwidget",
            "space",
            "when",
            "slice",
            "space-width",
            "height",
            "raise",
            "left-fringe",
            "right-fringe",
            "min-width",
        ]
        .into_iter()
        .any(|name| symbol(head, name))
    };
    let single = |spec: Value| -> bool {
        let mut spec = spec;
        if spec.is_cons() && symbol(spec.cons_car(), "when") {
            let rest = spec.cons_cdr();
            if !rest.is_cons() {
                return false;
            }
            let form = rest.cons_car();
            spec = rest.cons_cdr();
            // Only a literal `t' applies without evaluation; see above.
            if !form.is_t() {
                return false;
            }
        }
        if spec.is_cons()
            && (symbol(spec.cons_car(), "left-fringe") || symbol(spec.cons_car(), "right-fringe"))
            && spec.cons_cdr().is_cons()
        {
            return true;
        }
        let mut value = spec;
        if spec.is_cons() && spec.cons_car().is_cons() {
            let head = spec.cons_car();
            if symbol(head.cons_car(), "margin") {
                let location = head.cons_cdr();
                let location = if location.is_cons() {
                    location.cons_car()
                } else {
                    Value::NIL
                };
                if location.is_nil()
                    || symbol(location, "left-margin")
                    || symbol(location, "right-margin")
                {
                    let rest = spec.cons_cdr();
                    value = if rest.is_cons() {
                        rest.cons_car()
                    } else {
                        rest
                    };
                }
            }
        }
        value.is_string()
            || (value.is_cons()
                && ((graphical && symbol(value.cons_car(), "image"))
                    || symbol(value.cons_car(), "space")
                    || symbol(value.cons_car(), "xwidget")))
    };
    if spec.is_nil() {
        return false;
    }
    // A list or vector of specs: GNU walks each element.
    if list_of_specs(spec) {
        let mut rest = spec;
        while rest.is_cons() {
            if single(rest.cons_car()) {
                return true;
            }
            rest = rest.cons_cdr();
        }
        return false;
    }
    if let Some(items) = spec.as_vector_data() {
        return items.iter().any(single);
    }
    single(spec)
}

struct ResolvedPositionVisibility {
    visibility: PositionVisibility,
    computed: Option<std::sync::Arc<WindowDisplaySnapshot>>,
    source: PositionGeometrySource,
}

fn live_position_visibility(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    window: Option<&Value>,
    position: Option<&Value>,
) -> Result<Option<PositionVisibility>, Flow> {
    Ok(
        live_position_visibility_with_snapshot(eval, window, position)?
            .map(|resolved| resolved.visibility),
    )
}

fn live_position_visibility_with_snapshot(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    window: Option<&Value>,
    position: Option<&Value>,
) -> Result<Option<ResolvedPositionVisibility>, Flow> {
    let Some((fid, wid)) = resolve_live_window_identity(&eval.frame_manager(), window)? else {
        return Ok(Some(ResolvedPositionVisibility {
            visibility: PositionVisibility::NotVisible,
            computed: None,
            source: PositionGeometrySource::Redisplay,
        }));
    };
    let frame = eval.frame_manager().get(fid).expect("resolved live frame");
    let Some(Window::Leaf {
        buffer_id,
        window_start,
        point,
        bounds,
        hscroll,
        ..
    }) = frame.find_window(wid)
    else {
        return Ok(Some(ResolvedPositionVisibility {
            visibility: PositionVisibility::NotVisible,
            computed: None,
            source: PositionGeometrySource::Redisplay,
        }));
    };
    let buffer_id = *buffer_id;
    let buffer = eval
        .edit
        .buffers
        .get(buffer_id)
        .expect("live window buffer");
    let start = *window_start;
    let beg = buffer.point_min_lisp_char_pos();
    let end = buffer.point_max_lisp_char_pos();
    let ends_with_newline = beg < end
        && buffer.char_before_emacs_byte_pos(buffer.accessible_emacs_byte_region().end())
            == Some('\n');
    let graphical = frame.effective_window_system().is_some();
    let default_ascent = frame.font_cell_ascent().round() as i64;
    let window_hscroll = *hscroll as i64;
    let fallback_height = bounds.height.round() as i64;
    let last_row = position.is_some_and(|value| value.is_t());
    let pos = if last_row {
        None
    } else if let Some(value) = position.filter(|value| !value.is_nil()) {
        let raw = neovm_edit::emacs_core::buffer::expect_integer_or_marker_in_buffers(
            &eval.edit.buffers,
            value,
        )?;
        if raw < start.as_i64() || raw < beg.as_i64() || raw > end.as_i64() {
            return Ok(Some(ResolvedPositionVisibility {
                visibility: PositionVisibility::NotVisible,
                computed: None,
                source: PositionGeometrySource::Redisplay,
            }));
        }
        Some(LispCharPos1::new(raw))
    } else {
        Some(
            if eval
                .frame_manager()
                .selected_frame()
                .is_some_and(|selected| selected.selected_window == wid)
            {
                buffer.point_lisp_char_pos()
            } else {
                *point
            },
        )
    };
    if start < beg || start > end || pos.is_some_and(|pos| pos < start || pos < beg || pos > end) {
        return Ok(Some(ResolvedPositionVisibility {
            visibility: PositionVisibility::NotVisible,
            computed: None,
            source: PositionGeometrySource::Redisplay,
        }));
    }
    let rewalk =
        pos.and_then(|pos| DisplayVectorRewalk::for_position(eval, wid, buffer_id, start, pos));
    let column_width = frame.char_width.round().max(1.0) as i64;
    let measure = |snapshot: &WindowDisplaySnapshot,
                   publication: Option<&crate::window::geometry::PresentationGeometry>|
     -> Result<PositionVisibility, Flow> {
        let top_chrome = if snapshot.has_materialized_regions() {
            (snapshot.regions.text_body.y - snapshot.regions.outer.y)
                .round()
                .max(0.0) as i64
        } else {
            snapshot.top_chrome_height()
        };
        let body_height = if snapshot.has_materialized_regions() {
            snapshot.regions.text_body.height.round() as i64
        } else {
            fallback_height - snapshot.top_chrome_height() - snapshot.mode_line_height
        };
        if pos.is_none() {
            // GNU `pos_visible_p (w, -1, ...)` (`src/xdisp.c:1773, 2075-2114`):
            // `move_it_to` with `MOVE_TO_Y` stops at whichever comes first:
            //   1. EOB (`IT_EOB`), either at the end of a non-newline-terminated
            //      final row or on the trailing empty row after a final `\n`;
            //   2. the start (`to_x = 0`) of the last visible screen line.
            let last_visible = snapshot.rows.iter().rev().find(|row| {
                row.start_buffer_pos.is_some() && {
                    let (_, row_body_y) = snapshot.text_body_position(row.row, row.y);
                    row_body_y < body_height
                }
            });
            let Some(last_row) = last_visible else {
                return Ok(PositionVisibility::NotVisible);
            };
            let (body_row, last_body_y) = snapshot.text_body_position(last_row.row, last_row.y);
            let hscroll_px = window_hscroll.saturating_mul(column_width);
            if beg == end {
                return Ok(PositionVisibility::Fully {
                    x: -hscroll_px,
                    y: top_chrome + last_body_y.max(0),
                });
            }
            if ends_with_newline && last_row.start_buffer_pos == Some(end) {
                // GNU resets `it.max_ascent = 0` after the final `\n`
                // (`src/xdisp.c:11206`) while leaving `it.ascent` at that `\n`
                // glyph's ascent (0 on TTY, font ascent on GUI), so line 2099
                // reports `current_y + 0 - it.ascent` with `x = -hscroll_px`
                // (before line-number prefix production).
                let ascent = if graphical {
                    snapshot.trailing_newline_ascent.unwrap_or(default_ascent)
                } else {
                    0
                };
                return Ok(PositionVisibility::Fully {
                    x: -hscroll_px,
                    y: top_chrome + last_body_y - ascent,
                });
            }
            let report_x = if !ends_with_newline
                && last_row
                    .end_buffer_pos
                    .is_some_and(|row_end| row_end >= end)
                && let Some(eob_point) = snapshot.point_for_buffer_pos(end)
                && eob_point.row == last_row.row
            {
                eob_point.x
            } else {
                -hscroll_px
            };
            let top = (-last_body_y).max(0);
            let bottom = (last_body_y + last_row.height - body_height).max(0);
            let height = (last_row.height - top - bottom).max(0);
            let window_y = top_chrome + last_body_y.max(0);
            return if height == 0 {
                Ok(PositionVisibility::NotVisible)
            } else if top == 0 && bottom == 0 {
                Ok(PositionVisibility::Fully {
                    x: report_x,
                    y: window_y,
                })
            } else {
                Ok(PositionVisibility::Partially {
                    x: report_x,
                    y: window_y,
                    top,
                    bottom,
                    height,
                    row: body_row,
                })
            };
        }
        let target_pos = pos;
        let point = target_pos.and_then(|pos| snapshot.point_for_buffer_pos(pos));
        let (x, row, body_y, row_height) = if let Some(point) = point {
            // The left-truncation marker standing on a position the hscroll
            // hides is not that position's glyph; answer as hidden so the
            // caller re-walks for the hidden point, as GNU walks every call.
            if point.role == crate::window::DisplayPointRole::OverlaidMarker
                && target_pos.is_some_and(|pos| snapshot.position_hidden_by_hscroll(pos))
            {
                return Ok(PositionVisibility::NotVisible);
            }
            let x = rewalk.map_or(point.x, |rewalk| {
                rewalk.reported_x(
                    point.x,
                    row_gutter_x(snapshot, point.row, column_width),
                    |previous| {
                        let hidden = snapshot.position_hidden_by_hscroll(previous);
                        // Multi-glyph items (`^M`, display-table vectors,
                        // display strings) publish one point per glyph with
                        // the same `buffer_pos`: GNU's re-walk checks whether
                        // `previous` started past column 0 and ends at its
                        // final glyph's right edge.
                        let mut first_on_row: Option<crate::window::DisplayPointSnapshot> = None;
                        let mut last_on_row: Option<crate::window::DisplayPointSnapshot> = None;
                        for candidate in snapshot.iter_row_points(point.row) {
                            if candidate.buffer_pos == previous && candidate.role.is_position() {
                                if first_on_row.is_none() {
                                    first_on_row = Some(candidate.clone());
                                }
                                last_on_row = Some(candidate);
                            }
                        }
                        if let (Some(first), Some(last)) = (first_on_row, last_on_row) {
                            let mut combined = last;
                            combined.col = first.col.saturating_sub(snapshot.line_number_cols);
                            Some(PreviousPoint::from_display_point(&combined, hidden))
                        } else {
                            snapshot.point_for_buffer_pos(previous).map(|mut prev| {
                                prev.col = prev.col.saturating_sub(snapshot.line_number_cols);
                                PreviousPoint::from_display_point(&prev, hidden)
                            })
                        }
                    },
                )
            });
            let (row, body_y) = snapshot.text_body_position(point.row, point.y);
            let row_height = snapshot
                .row_metrics(point.row)
                .map_or(point.height, |row| row.height);
            (x, row, body_y, row_height)
        } else if let (Some(target), Some(publication)) = (target_pos, publication)
            && !snapshot.position_hidden_by_hscroll(target)
        {
            // Presented GUI snapshots can represent a position hidden by
            // invisibility or a replacing display property via `HiddenOnRow`.
            match resolve_presented_buffer_position(publication, wid, target)
                .map_err(geometry_query_flow)?
            {
                PresentedBufferPosition::Visible(presented) => {
                    let body = presented.in_text_body();
                    (
                        body.x().get().round() as i64,
                        presented.row(),
                        body.y().get().round() as i64,
                        presented.height().get().round().max(1.0) as i64,
                    )
                }
                PresentedBufferPosition::NotVisible | PresentedBufferPosition::Unavailable => {
                    return Ok(PositionVisibility::NotVisible);
                }
            }
        } else {
            return Ok(PositionVisibility::NotVisible);
        };
        let top = (-body_y).max(0);
        let bottom = (body_y + row_height - body_height).max(0);
        let height = (row_height - top - bottom).max(0);
        // GNU `pos_visible_p` (`src/xdisp.c:1815-1816, 2063-2065`) reports Y
        // relative to the window's top edge, clamped below `window_top_y =
        // WINDOW_TAB_LINE_HEIGHT + WINDOW_HEADER_LINE_HEIGHT`, so feeding
        // `(X, Y)` directly into `Fposn_at_x_y` lands in the text area rather
        // than on any header-line or tab-line.
        let window_y = top_chrome + body_y.max(0);
        if height == 0 {
            Ok(PositionVisibility::NotVisible)
        } else if top == 0 && bottom == 0 {
            Ok(PositionVisibility::Fully { x, y: window_y })
        } else {
            Ok(PositionVisibility::Partially {
                x,
                y: window_y,
                top,
                bottom,
                height,
                row,
            })
        }
    };
    let fontification_span = pos.map_or(
        crate::window::display::FontificationSpan::EntireSnapshot,
        crate::window::display::FontificationSpan::PrefixThrough,
    );
    let retained_valid = retained_rows_answer_for_live_window(eval, window, fontification_span)?;
    if retained_valid
        && let Some(frame) = eval.frame_manager().get(fid)
        && let Some(snapshot) = frame.redisplay_snapshot(wid)
    {
        let publication = frame
            .effective_window_system()
            .is_some()
            .then(|| frame.completed_presentation_geometry())
            .flatten();
        let visibility = measure(snapshot, publication)?;
        // A position the hscroll hides has no point in the snapshot; GNU
        // still reports it (left of the text area), so re-walk for it below
        // as GNU re-walks for every call.
        let hidden = matches!(visibility, PositionVisibility::NotVisible)
            && pos.is_some_and(|pos| snapshot.position_hidden_by_hscroll(pos));
        if !hidden {
            return Ok(Some(ResolvedPositionVisibility {
                visibility,
                computed: None,
                source: PositionGeometrySource::Redisplay,
            }));
        }
    }
    let scope = pos.map_or(crate::window::WindowLayoutQueryScope::Viewport, |target| {
        crate::window::WindowLayoutQueryScope::Position { target }
    });
    match eval.query_window_layout_scope(fid, wid, scope)? {
        crate::window::WindowLayoutQueryOutcome::Ready(query) => {
            match query.into_geometry_shared() {
                Some(geometry) => {
                    let visibility = measure(&geometry, None)?;
                    Ok(Some(ResolvedPositionVisibility {
                        visibility,
                        computed: Some(geometry),
                        source: PositionGeometrySource::Redisplay,
                    }))
                }
                None => Ok(None),
            }
        }
        crate::window::WindowLayoutQueryOutcome::Unavailable => {
            if !retained_valid
                && let Some(frame) = eval.frame_manager().get(fid)
                && let Some(snapshot) = frame.redisplay_snapshot(wid)
            {
                let publication = frame
                    .effective_window_system()
                    .is_some()
                    .then(|| frame.active_presentation_geometry())
                    .flatten();
                let visibility = measure(snapshot, publication)?;
                return Ok(Some(ResolvedPositionVisibility {
                    visibility,
                    computed: None,
                    source: PositionGeometrySource::Presented,
                }));
            }
            Ok(None)
        }
        crate::window::WindowLayoutQueryOutcome::LayoutBusy => Err(signal(
            LispCondition::Error,
            vec![Value::string(
                "Window layout query reentered an active layout callback",
            )],
        )),
        crate::window::WindowLayoutQueryOutcome::Failed(failure) => Err(signal(
            LispCondition::Error,
            vec![Value::string(failure.message())],
        )),
    }
}

#[derive(Clone, Copy)]
struct ExactVisibleMetrics {
    object_extent: Option<neomacs_display_protocol::posn_object_extent::PosnObjectExtent>,
    point: LispCharPos1,
    x: i64,
    y: i64,
    dx: i64,
    dy: i64,
    width: i64,
    height: i64,
    row: i64,
    col: i64,
    posn_string: Value,
}

impl ExactVisibleMetrics {
    fn object_dimensions(&self) -> (i64, i64) {
        self.object_extent.map_or(
            (self.width, self.height),
            neomacs_display_protocol::posn_object_extent::PosnObjectExtent::dimensions,
        )
    }
}

fn with_tty_posn_extent(
    mut metrics: ExactVisibleMetrics,
    terminal: bool,
    frame: Option<&crate::window::Frame>,
    window: WindowId,
    point: &crate::window::DisplayPointSnapshot,
) -> ExactVisibleMetrics {
    if terminal && {
        #[cfg(any(test, feature = "redisplay-test-policy"))]
        {
            frame.map_or_else(
                crate::window::posn_object_extent_mode,
                crate::window::Frame::posn_object_extent_mode,
            )
        }
        #[cfg(not(any(test, feature = "redisplay-test-policy")))]
        {
            crate::window::posn_object_extent_mode()
        }
    }
    .enabled()
    {
        metrics.object_extent = Some(frame.map_or(
            neomacs_display_protocol::posn_object_extent::PosnObjectExtent::Undrawn,
            |frame| frame.retained_tty_posn_extent(window, point.row, point.col),
        ));
    }
    metrics
}

fn exact_metrics_from_point(
    point: crate::window::geometry::SnapshotPointGeometry,
) -> ExactVisibleMetrics {
    let body_point = point.in_text_body();
    ExactVisibleMetrics {
        object_extent: None,
        point: point.buffer_pos(),
        x: body_point.x().get().round() as i64,
        y: body_point.y().get().round() as i64,
        dx: 0,
        dy: 0,
        width: (point.width().get().round() as i64).max(1),
        height: (point.height().get().round() as i64).max(1),
        row: point.row(),
        col: point.column(),
        posn_string: Value::NIL,
    }
}

fn exact_metrics_from_redisplay_point(
    snapshot: &WindowDisplaySnapshot,
    point: &crate::window::DisplayPointSnapshot,
) -> ExactVisibleMetrics {
    let (body_row, body_y) = snapshot.text_body_position(point.row, point.y);
    ExactVisibleMetrics {
        object_extent: None,
        point: point.buffer_pos,
        x: point.x,
        y: body_y,
        dx: 0,
        dy: 0,
        width: point.width.max(1),
        height: point.height.max(1),
        row: body_row,
        col: point.col,
        posn_string: Value::NIL,
    }
}

/// Numeric source coordinates resolved by the approximate walk, before
/// report-only after-EOL columns or clicked rows. GNU reads the current matrix
/// with iterator hpos/vpos, not the separately reported click geometry.
/// Each query mutator owns these numeric values; copied observations are
/// immutable and contain no shared mutable state or Lisp-state cache.
#[derive(Clone, Copy)]
struct ApproxMatrixPosition {
    row: i64,
    column: i64,
}

/// What `approximate_point_at_coords` found.
enum ApproxPointAtCoords {
    Point(ExactVisibleMetrics, ApproxMatrixPosition),
    /// The coordinates lie below the rows the context's text covers: only the
    /// whole buffer's text answers them (`live_window_display_context_with_all_text`).
    NeedsAllText,
}

fn approximate_point_at_coords(
    ctx: &ApproxWindowDisplayContext,
    x: i64,
    y: i64,
) -> Option<ApproxPointAtCoords> {
    if x < 0 || y < 0 {
        return None;
    }
    let total = ctx.total_chars;
    let start = usize::try_from(ctx.window_start.as_i64().max(1))
        .ok()?
        .saturating_sub(1)
        .min(total);
    let char_width = ctx.char_width.max(1);
    let char_height = ctx.char_height.max(1);
    let query_row = (y / char_height).max(0);
    let query_col = (x / char_width).max(0);
    let wrap_cols = approx_wrap_cols(ctx);

    let mut row = 0_i64;
    let mut line_start = start;
    let matrix_position;
    loop {
        let line_end = match ctx.text.find_newline(line_start) {
            Some(line_end) => line_end,
            None if ctx.text.reaches_end => total,
            None => {
                // This line runs past the text. Its segments that lie wholly
                // inside the text are exact; the text covers two rows more
                // than the window shows, so any row the window shows is one
                // of them.
                let held = ctx.text.end().saturating_sub(line_start);
                let whole_rows = i64::try_from(held).ok()? / wrap_cols;
                if query_row < row + whole_rows {
                    let visual_row = query_row - row;
                    let segment_start = line_start.saturating_add(
                        usize::try_from(visual_row.saturating_mul(wrap_cols)).ok()?,
                    );
                    let chosen_col = query_col.min(wrap_cols);
                    let point = segment_start
                        .saturating_add(usize::try_from(chosen_col).ok()?)
                        .saturating_add(1)
                        .min(total.saturating_add(1));
                    return Some(ApproxPointAtCoords::Point(
                        ExactVisibleMetrics {
                            object_extent: None,
                            point: LispCharPos1::from_one_based_usize(point),
                            x,
                            y,
                            dx: x - chosen_col.saturating_mul(char_width),
                            dy: y - query_row.saturating_mul(char_height),
                            width: 0,
                            height: 0,
                            row: query_row,
                            col: query_col,
                            posn_string: Value::NIL,
                        },
                        ApproxMatrixPosition {
                            row: query_row,
                            column: chosen_col,
                        },
                    ));
                }
                return Some(ApproxPointAtCoords::NeedsAllText);
            }
        };
        let line_len = i64::try_from(line_end.saturating_sub(line_start)).ok()?;
        let visual_rows = ((line_len + wrap_cols - 1) / wrap_cols).max(1);

        if query_row < row + visual_rows {
            let visual_row = query_row - row;
            let segment_start = line_start
                .saturating_add(usize::try_from(visual_row.saturating_mul(wrap_cols)).ok()?);
            let segment_len = i64::try_from(line_end.saturating_sub(segment_start)).ok()?;
            let chosen_col = query_col.min(segment_len.min(wrap_cols));
            let point = segment_start
                .saturating_add(usize::try_from(chosen_col).ok()?)
                .saturating_add(1)
                .min(total.saturating_add(1));

            return Some(ApproxPointAtCoords::Point(
                ExactVisibleMetrics {
                    object_extent: None,
                    point: LispCharPos1::from_one_based_usize(point),
                    x,
                    y,
                    dx: x - chosen_col.saturating_mul(char_width),
                    dy: y - query_row.saturating_mul(char_height),
                    width: 0,
                    height: 0,
                    row: query_row,
                    col: query_col,
                    posn_string: Value::NIL,
                },
                ApproxMatrixPosition {
                    row: query_row,
                    column: chosen_col,
                },
            ));
        }

        if line_end >= total {
            // A click below ZV stops at the final source segment. Keep that
            // numeric matrix row/column separate from main's clicked-row
            // reporting and offset behavior below.
            let final_segment = visual_rows.saturating_sub(1);
            matrix_position = ApproxMatrixPosition {
                row: row.saturating_add(final_segment),
                column: line_len.saturating_sub(final_segment.saturating_mul(wrap_cols)),
            };
            break;
        }
        row += visual_rows;
        line_start = line_end + 1;
    }

    Some(ApproxPointAtCoords::Point(
        ExactVisibleMetrics {
            object_extent: None,
            point: LispCharPos1::from_one_based_usize(total.saturating_add(1)),
            x,
            y,
            dx: x,
            // GNU `buffer_posn_from_coords` (`src/dispnew.c:6347-6348`): a click
            // below ZV stops the iterator at the last line (`matrix_position.row`),
            // so `actual-col-row` carries `matrix_position.row` and `dy` is the
            // vertical offset from that row's top (`y - row * char_height`).
            dy: y - matrix_position.row.saturating_mul(char_height),
            width: 0,
            height: 0,
            row: matrix_position.row,
            col: query_col,
            posn_string: Value::NIL,
        },
        matrix_position,
    ))
}

/// Lisp motion queries use current redisplay rows, recomputed when stale.
/// Native pointer events retain their captured presentation coordinates.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PositionGeometrySource {
    Redisplay,
    Presented,
}

/// Result of asking an immutable GUI presentation for one buffer position.
///
/// A live Emacs window and the renderer's active presentation are updated on
/// different clocks. `Unavailable` therefore means the core window is newer
/// than the active presentation, not that Lisp supplied an invalid window.
/// Keeping that state distinct from `NotVisible` and invalid geometry prevents
/// normal presentation lag from escaping through `pos-visible-in-window-p` as
/// a Lisp error.
enum PresentedBufferPosition {
    Visible(crate::window::geometry::SnapshotPointGeometry),
    NotVisible,
    Unavailable,
}

fn resolve_presented_buffer_position(
    publication: &crate::window::geometry::PresentationGeometry,
    window: WindowId,
    position: LispCharPos1,
) -> Result<PresentedBufferPosition, crate::window::geometry::GeometryQueryError> {
    use crate::window::geometry::GeometryQueryError;

    match publication.resolve(crate::window::geometry::BufferPositionQuery::new(
        publication.presentation(),
        window,
        position,
    )) {
        Ok(point) => Ok(PresentedBufferPosition::Visible(point)),
        Err(GeometryQueryError::PositionNotVisible { .. }) => {
            Ok(PresentedBufferPosition::NotVisible)
        }
        Err(
            GeometryQueryError::NotYetActive { .. }
            | GeometryQueryError::StalePresentation { .. }
            | GeometryQueryError::MissingWindow(_)
            | GeometryQueryError::MissingMaterializedGeometry(_),
        ) => Ok(PresentedBufferPosition::Unavailable),
        Err(
            error @ (GeometryQueryError::CoordinateNotVisible { .. }
            | GeometryQueryError::VisualAnchorUnavailable(_)
            | GeometryQueryError::InvalidGeometry(_)),
        ) => Err(error),
    }
}

/// Whether the retained row map for WINDOW still describes the live window.
///
/// Prefer the canonical freshness comparison used by `vertical-motion`. The
/// point-only exception additionally rejects row inputs whose geometry can
/// depend on point without changing their format or face definitions. This also
/// applies to graphical windows: renderer acknowledgement alone does not make
/// old coordinates suitable for a live Lisp motion query.
fn retained_rows_answer_for_live_window(
    eval: &neovm_eval::emacs_core::eval::Context,
    window: Option<&Value>,
    fontification_span: crate::window::display::FontificationSpan,
) -> Result<bool, Flow> {
    let Some((fid, wid)) = resolve_live_window_identity(&eval.frame_manager(), window)? else {
        return Ok(true);
    };
    let Some(frame) = eval.frame_manager().get(fid) else {
        return Ok(true);
    };
    let Some(buffer_id) = frame.find_window(wid).and_then(|window| window.buffer_id()) else {
        return Ok(true);
    };
    let Some(current) = eval.window_display_snapshot_freshness_at_live_point(fid, wid, buffer_id)
    else {
        return Ok(false);
    };
    if eval
        .fresh_window_display_snapshot_for_span(fid, wid, &current, fontification_span)
        .is_some()
    {
        return Ok(true);
    }
    // Stable format/face definitions do not prove stable geometry after point
    // moves: chrome can evaluate Lisp, and the current line-number face can
    // change row metrics even with absolute numbering.
    if !line_numbers_are_point_independent(eval, fid, buffer_id)
        || !chrome_is_point_independent(eval, fid, wid, buffer_id)
    {
        return Ok(false);
    }
    Ok(eval.retained_position_rows_fresh_ignoring_point_for_span(
        fid,
        wid,
        buffer_id,
        &current,
        fontification_span,
    ))
}

/// Whether line numbering is proven not to change geometry when point moves.
///
/// Absolute numbering still selects `line-number-current-line` for the current
/// row, so moving point can change that row's prefix metrics. GNU's
/// `try_cursor_movement` accepts the shortcut only when the two faces' frame
/// lface definitions are equal, tolerating their default direct `:inherit`
/// relationship (src/xdisp.c:19912-19918); relative and visual numbering are
/// rejected separately because they renumber every row (src/xdisp.c:19908-19911).
fn line_numbers_are_point_independent(
    eval: &neovm_eval::emacs_core::eval::Context,
    frame_id: FrameId,
    buffer_id: neovm_edit::buffer::BufferId,
) -> bool {
    let Some(buffer) = eval.edit.buffers.get(buffer_id) else {
        return true;
    };
    let Some(value) = eval.variable_value_in_buffer(
        Some(buffer),
        neovm_value::intern::intern("display-line-numbers"),
    ) else {
        return true;
    };
    if value.is_nil() {
        return true;
    }
    if matches!(
        value.as_bare_symbol_name().as_deref(),
        Some("relative" | "visual")
    ) {
        return false;
    }
    // Neomacs realizes buffer-local face remappings while also comparing the
    // frame's lface definitions. Equal definitions can therefore still yield
    // different row metrics when either face is remapped in this buffer.
    if line_number_faces_are_remapped(eval, buffer) {
        return false;
    }
    crate::emacs_core::xfaces::lisp_faces_equal_in_frame(
        eval,
        frame_id,
        "line-number",
        "line-number-current-line",
        true,
    )
}

fn line_number_faces_are_remapped(
    eval: &neovm_eval::emacs_core::eval::Context,
    buffer: &Buffer,
) -> bool {
    let Some(value) = eval.variable_value_in_buffer(
        Some(buffer),
        neovm_value::intern::intern("face-remapping-alist"),
    ) else {
        return false;
    };
    if value.is_nil() {
        return false;
    }
    let platform_colors = eval.live_platform_colors_arc();
    let remapping = crate::face::FaceRemapping::from_lisp_with_colors(&value, &platform_colors);
    remapping.get("line-number").is_some() || remapping.get("line-number-current-line").is_some()
}

/// Whether the chrome partition is proven not to change when point moves.
///
/// GNU `pos_visible_p` re-evaluates all three chrome formats and measures
/// their rendered rows on *every* query (src/xdisp.c:1732-1770, 28216-28399),
/// so a `:eval` that reads point is answered from fresh geometry. This port
/// answers from retained rows whose measured chrome heights came from an
/// earlier point. A position query remeasures chrome and retries the body if
/// its partition changes, so point-only reuse requires that no chrome line is
/// present. Presence, not the format value, is the
/// question GNU asks here (`window_wants_mode_line` and friends,
/// src/window.c:6037-6101): a format on a window too short to show it, or on
/// the minibuffer, cannot affect the text area.
///
/// Any present chrome requires the canonical query and its chrome measurement.
/// That is deliberately stronger than scanning
/// the format for `:eval`: chrome percentages and `%M`/`%m` splice arbitrary
/// propertized strings, and a static proof of row height would have to model
/// every display spec and face metric those strings can introduce.
fn chrome_is_point_independent(
    eval: &neovm_eval::emacs_core::eval::Context,
    frame_id: FrameId,
    window_id: WindowId,
    buffer_id: neovm_edit::buffer::BufferId,
) -> bool {
    let (Some(frame), Some(buffer)) = (
        eval.frame_manager().get(frame_id),
        eval.edit.buffers.get(buffer_id),
    ) else {
        return false;
    };
    let Some(window) = frame.find_window(window_id) else {
        return false;
    };
    let presence = WindowChromePresence::resolve(
        window,
        buffer,
        frame,
        eval.frame_manager().is_minibuffer_window_id(window_id),
    );
    ![
        WindowChromeLine::ModeLine,
        WindowChromeLine::HeaderLine,
        WindowChromeLine::TabLine,
    ]
    .into_iter()
    .any(|line| presence.contains(line))
}

fn resolve_exact_visible_metrics(
    frames: &crate::window::FrameManager,
    buffers: &neovm_edit::buffer::BufferManager,
    window: Option<&Value>,
    pos: Option<&Value>,
    source: PositionGeometrySource,
) -> Result<Option<(WindowId, ExactVisibleMetrics)>, Flow> {
    let Some((fid, wid)) = resolve_live_window_identity(frames, window)? else {
        return Ok(None);
    };
    let Some(frame) = frames.get(fid) else {
        return Ok(None);
    };
    let Some(pos_lisp) = resolve_live_target_position(frames, buffers, fid, wid, pos)? else {
        return Ok(None);
    };
    if frame.effective_window_system().is_none() {
        let Some(snapshot) = frame.redisplay_snapshot(wid) else {
            return Ok(None);
        };
        return Ok(snapshot.point_for_buffer_pos(pos_lisp).map(|point| {
            (
                wid,
                with_tty_posn_extent(
                    exact_metrics_from_redisplay_point(snapshot, &point),
                    true,
                    Some(frame),
                    wid,
                    &point,
                ),
            )
        }));
    }
    let publication = match source {
        PositionGeometrySource::Redisplay => frame.completed_presentation_geometry(),
        PositionGeometrySource::Presented => frame.active_presentation_geometry(),
    };
    let Some(publication) = publication else {
        return Ok(None);
    };
    let point = match resolve_presented_buffer_position(publication, wid, pos_lisp)
        .map_err(geometry_query_flow)?
    {
        PresentedBufferPosition::Visible(point) => point,
        PresentedBufferPosition::NotVisible | PresentedBufferPosition::Unavailable => {
            return Ok(None);
        }
    };
    Ok(Some((wid, exact_metrics_from_point(point))))
}

fn geometry_query_flow(error: crate::window::geometry::GeometryQueryError) -> Flow {
    signal(
        LispCondition::Error,
        vec![Value::string(format!(
            "Invalid presented geometry query: {error:?}"
        ))],
    )
}

fn make_text_area_position(window_id: WindowId, metrics: ExactVisibleMetrics) -> Value {
    let (object_width, object_height) = metrics.object_dimensions();
    Value::list(vec![
        Value::make_window(window_id.0),
        Value::fixnum(metrics.point.as_i64()),
        Value::cons(Value::fixnum(metrics.x), Value::fixnum(metrics.y)),
        Value::fixnum(0),
        metrics.posn_string,
        Value::fixnum(metrics.point.as_i64()),
        Value::cons(Value::fixnum(metrics.col), Value::fixnum(metrics.row)),
        Value::NIL,
        Value::cons(Value::fixnum(metrics.dx), Value::fixnum(metrics.dy)),
        Value::cons(Value::fixnum(object_width), Value::fixnum(object_height)),
    ])
}

fn materialize_display_string_posn(
    eval: &neovm_eval::emacs_core::eval::Context,
    snapshot: &WindowDisplaySnapshot,
    output_row: i64,
    x: i64,
    col: i64,
    buffer_pos: LispCharPos1,
) -> Value {
    let Some((root, charpos)) = snapshot
        .display_strings
        .lookup(output_row, x, col, buffer_pos)
    else {
        return Value::NIL;
    };
    let Ok(materialized) = eval.materialize(root) else {
        return Value::NIL;
    };
    Value::cons(materialized.value(), Value::fixnum(i64::from(charpos)))
}

fn validate_posn_pixel_coordinate(value: Value) -> Result<i64, Flow> {
    let coordinate = match value.kind() {
        ValueKind::Fixnum(v) => v,
        _ => {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("fixnump"), value],
            ));
        }
    };
    if coordinate != -1 && coordinate < 0 {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("wholenump"), value],
        ));
    }
    Ok(coordinate)
}

// ---------------------------------------------------------------------------
// Redisplay fontification
// ---------------------------------------------------------------------------

mod fontification_demand;
use fontification_demand::{FontificationDemandObserver, NoFontificationDemand};
pub use fontification_demand::{
    RedisplayFontificationCoverage, RedisplayFontificationDemand, RedisplayFontificationWitness,
};

fn get_fontified_property(ctx: &mut neovm_eval::emacs_core::eval::Context, pos: i64) -> EvalResult {
    neovm_edit::emacs_core::textprop::fontified_property_at_position_in_state(
        ctx.variables(),
        ctx.buffer_manager(),
        LispCharPos1::new(pos),
    )
}

fn next_fontified_property_change(
    ctx: &mut neovm_eval::emacs_core::eval::Context,
    pos: i64,
    limit: i64,
    mode: FontificationBoundaryMode,
) -> EvalResult {
    // Bound the text walk BEFORE visiting its intervals. Computing a full
    // text suffix and only then clipping to an earlier overlay stop repeats
    // that suffix at every overlay endpoint in densely highlighted buffers.
    // The two independent stop sources still select exactly their minimum.
    let limit = ctx
        .edit
        .buffers
        .current_buffer()
        .and_then(|buffer| {
            if buffer.overlays().is_empty() || limit <= pos {
                return None;
            }
            // A callback may have narrowed since the caller captured LIMIT.
            // Endpoints at/past the live end do not introduce a new stop; retain
            // the original limit and canonical argument validation in that case.
            let live_end = buffer.point_max_lisp_char_pos().as_i64();
            if pos < buffer.point_min_lisp_char_pos().as_i64() || pos >= live_end {
                return None;
            }
            let byte_pos = buffer
                .char_pos_to_emacs_byte_pos_clamped_no_alloc(LispCharPos1::new(pos).to_char_pos());
            let byte_end = buffer.char_pos_to_emacs_byte_pos_clamped_no_alloc(
                LispCharPos1::new(limit.min(live_end)).to_char_pos(),
            );
            buffer
                .overlays()
                .next_boundary_after_until_emacs_byte_pos_no_alloc(byte_pos, byte_end)
                .map(|boundary| {
                    buffer
                        .emacs_byte_pos_to_char_pos_clamped_no_alloc(boundary)
                        .to_lisp()
                        .as_i64()
                })
                .filter(|boundary| *boundary < live_end)
        })
        .unwrap_or(limit);
    match fontification_boundary::admit(ctx, pos, limit, mode)? {
        FontificationBoundaryAdmission::Raw(next)
        | FontificationBoundaryAdmission::Resolved(next) => Ok(Value::fixnum(next.as_i64())),
        FontificationBoundaryAdmission::UseGeneric => {
            neovm_edit::emacs_core::textprop::resolved_fontified_property_boundary_in_state(
                ctx.variables(),
                ctx.buffer_manager(),
                LispCharPos1::new(pos),
                LispCharPos1::new(limit),
            )
        }
    }
}

/// Find the next effective nil position without retaining a cursor across
/// Lisp. The common proof seats one bounded interval walk; the fallback
/// resolves values at text/overlay stops, including aliases and categories.
fn next_unfontified_position(
    ctx: &mut neovm_eval::emacs_core::eval::Context,
    mut pos: i64,
    end: i64,
    mode: FontificationBoundaryMode,
) -> Result<i64, Flow> {
    match fontification_boundary::first_unfontified(ctx, pos, end, mode) {
        fontification_boundary::FontificationScanAdmission::Raw(next) => {
            return Ok(next.map_or(end, |next| next.as_i64()));
        }
        fontification_boundary::FontificationScanAdmission::UseGeneric => {}
    }
    while pos < end {
        if get_fontified_property(ctx, pos)?.is_nil() {
            return Ok(pos);
        }
        let next = next_fontified_property_change(ctx, pos, end, mode)?;
        let Some(next) = next.as_int() else {
            return Ok(end);
        };
        pos = if next <= pos { pos + 1 } else { next.min(end) };
    }
    Ok(end)
}

/// GNU `compute_stop_pos` (`src/xdisp.c:4371-4461`) after a fontification
/// callback declined to mark POS fontified: where the display iterator goes
/// next before it re-examines the property handlers.
///
/// The stop is the earlier of:
/// - the automatic-composition delimiter clamp: the first space, TAB,
///   newline, or formfeed in `[POS + TEXT_PROP_DISTANCE_LIMIT,
///   POS + 10 * TEXT_PROP_DISTANCE_LIMIT]` (`src/xdisp.c:4380-4398`);
/// - a change of one of the properties `it_props` tracks (`fontified`,
///   `face`, `display`, `invisible`, `composition`; `src/xdisp.c:1012-1023`)
///   within that limit;
/// - the next overlay boundary.
///
/// Without an interval tree GNU's `validate_interval_range` returns no
/// interval, `compute_stop_pos` leaves `stop_charpos` untouched, and no
/// further fontification stop is reached: the request ends.
///
/// The returned position is always greater than POS, so one request never
/// enters the hook twice at the same position.
fn next_declining_fontification_stop(
    ctx: &neovm_eval::emacs_core::eval::Context,
    buf_id: BufferId,
    pos: i64,
) -> Option<i64> {
    let buffer = ctx.edit.buffers.get(buf_id)?;
    if !buffer.text_props_tree_present() {
        return None;
    }
    // TEXT_PROP_DISTANCE_LIMIT (src/xdisp.c:831).
    const PROP_DISTANCE_LIMIT: i64 = 100;
    let auto_composition = buffer.get_multibyte()
        && ctx
            .visible_variable_value_or_nil("auto-composition-mode")
            .is_truthy()
        && ctx
            .visible_variable_value_or_nil("composition-break-at-point")
            .is_nil();
    let point_max = buffer.point_max_lisp_char_pos().as_i64();
    let mut stop = point_max;
    let arbitrary_limit = pos.saturating_add(PROP_DISTANCE_LIMIT).min(point_max);
    if arbitrary_limit > pos {
        stop = stop.min(arbitrary_limit);
    }
    if auto_composition {
        let scan_from_lisp = pos.saturating_add(PROP_DISTANCE_LIMIT).min(point_max);
        let horizon_lisp = pos.saturating_add(10 * PROP_DISTANCE_LIMIT).min(point_max);
        let scan_from = buffer.char_pos_to_emacs_byte_pos_clamped_no_alloc(
            LispCharPos1::new(scan_from_lisp).to_char_pos(),
        );
        let horizon = buffer.char_pos_to_emacs_byte_pos_clamped_no_alloc(
            LispCharPos1::new(horizon_lisp).to_char_pos(),
        );
        if scan_from < horizon
            && let Some(delimiter) =
                buffer.first_composition_delimiter_emacs_byte(scan_from, horizon)
        {
            let delimiter_lisp = buffer
                .emacs_byte_pos_to_char_pos_clamped_no_alloc(delimiter)
                .to_lisp()
                .as_i64();
            // GNU's `pos--` lands on the delimiter after the advancing fetch;
            // the iterator's next property stop is that character itself.
            if delimiter_lisp > pos {
                stop = stop.max(delimiter_lisp);
            }
        }
    }
    // DIVERGENCE (recorded, no fix in this slice): GNU's no-delimiter branch
    // can reuse a previously computed it->stop_charpos instead of
    // POS + TEXT_PROP_DISTANCE_LIMIT (src/xdisp.c:4407-4409).  This
    // non-iterator path has no retained stop_charpos and keeps the limit.
    // The declining-hook rows that compare stop positions all contain
    // delimiters; the no-delimiter case (a single long line) exposes no
    // position assertion, and this path still never repeats a position.
    if stop <= pos {
        return None;
    }
    let pos_byte =
        buffer.char_pos_to_emacs_byte_pos_clamped_no_alloc(LispCharPos1::new(pos).to_char_pos());
    let stop_byte =
        buffer.char_pos_to_emacs_byte_pos_clamped_no_alloc(LispCharPos1::new(stop).to_char_pos());
    let tracked = [
        Value::symbol("fontified"),
        Value::symbol("face"),
        Value::symbol("display"),
        invisible_prop_symbol(),
        Value::symbol("composition"),
    ];
    for name in tracked {
        if let Some(next) = buffer
            .text_props_next_single_change_after_emacs_byte_pos_bounded(pos_byte, name, stop_byte)
        {
            let next_lisp = buffer
                .emacs_byte_pos_to_char_pos_clamped_no_alloc(next)
                .to_lisp()
                .as_i64();
            if next_lisp > pos && next_lisp < stop {
                stop = next_lisp;
            }
        }
    }
    if let Some(next) = buffer
        .overlays()
        .next_boundary_after_until_emacs_byte_pos_no_alloc(pos_byte, stop_byte)
    {
        let next_lisp = buffer
            .emacs_byte_pos_to_char_pos_clamped_no_alloc(next)
            .to_lisp()
            .as_i64();
        if next_lisp > pos && next_lisp < stop {
            stop = next_lisp;
        }
    }
    Some(stop.max(pos.saturating_add(1)))
}

fn call_fontification_functions_at<O: FontificationDemandObserver>(
    ctx: &mut neovm_eval::emacs_core::eval::Context,
    hook_value: Value,
    pos: i64,
    window_bounds: Option<neovm_eval::emacs_core::eval::long_line::LongLineNarrowingBounds>,
    observer: &mut O,
) -> Result<(), Flow> {
    if hook_value.is_nil() {
        return Ok(());
    }

    let hook_sym = FONTIFICATION_FUNCTIONS.id();
    let roots = ctx.save_specpdl_roots();
    ctx.push_specpdl_root(hook_value);
    let arg = Value::fixnum(pos);
    ctx.push_specpdl_root(arg);

    let binding_count = ctx.specpdl().len();
    if let Err(flow) = ctx.try_specbind_or_unwind_to(binding_count, hook_sym, Value::NIL) {
        ctx.restore_specpdl_roots(roots);
        return Err(flow);
    }

    // GNU runs the fontification functions on a labeled narrowing centred on
    // the redisplayed window's point, falling back to POS only when POS is
    // outside that cached region (`src/xdisp.c:4702-4715`, 8008-8011).
    let narrowed = ctx.enter_long_line_narrowing_for_fontification(
        window_bounds,
        pos,
        "long-line-optimizations-in-fontification-functions",
    );

    // GNU `handle_fontified_prop` (`src/xdisp.c:4722-4753`) walks the live
    // cons list (expanding `t` lazily via `Fdefault_value` and skipping `t`
    // inside the global list) and calls each function with `dsafe_call1`,
    // which binds `inhibit-redisplay`, mutes ordinary signals so later hooks
    // still run, and propagates non-local exits (including `throw` and
    // `top-level` after a nested redisplay) immediately.
    //
    // Pause any enclosing `CollectionReadScope` while running arbitrary
    // `fontification-functions` Lisp (issue #1167): transient cons cells,
    // vectors, and strings created/walked by font-lock or major-mode fontifiers
    // are not layout-query cache dependencies (marked spans trigger a fresh
    // layout retry, and declining spans miss via
    // `snapshot_fontification_status_for_span`), while write journaling stays
    // active so mutations to previously observed collections still invalidate
    // enclosing captures and retained certificates.
    let call_result: EvalResult =
        neovm_value::tagged::collection_reads::with_paused_capture_observations(|| {
            if !hook_value.is_cons()
                || neovm_eval::emacs_core::builtins::value_is_function(ctx, hook_value)
            {
                observer.callback();
                ctx.dsafe_call(false, hook_value, vec![arg])?;
                return Ok(Value::NIL);
            }

            let current_fn_slot = ctx.push_specpdl_root_slot(Value::NIL);
            let mut outer = neovm_eval::emacs_core::eval::LiveTail::raw_cons(ctx, hook_value);
            let mut inner: Option<neovm_eval::emacs_core::eval::LiveTail> = None;

            while let Some(function) = outer.next(ctx)? {
                if function.is_t() {
                    let global_vals = neovm_eval::emacs_core::data::default_value_1(
                        ctx,
                        Value::from_sym_id(hook_sym),
                    )?;
                    let global_tail = match inner.as_mut() {
                        Some(existing) => {
                            existing.reset(ctx, global_vals);
                            existing
                        }
                        None => inner.insert(neovm_eval::emacs_core::eval::LiveTail::raw_cons(
                            ctx,
                            global_vals,
                        )),
                    };
                    while let Some(global_fn) = global_tail.next(ctx)? {
                        if global_fn.is_t() {
                            ctx.maybe_quit()?;
                            continue;
                        }
                        ctx.set_specpdl_root_slot(&current_fn_slot, global_fn);
                        observer.callback();
                        ctx.dsafe_call(false, global_fn, vec![arg])?;
                    }
                } else {
                    ctx.set_specpdl_root_slot(&current_fn_slot, function);
                    observer.callback();
                    ctx.dsafe_call(false, function, vec![arg])?;
                }
            }
            Ok(Value::NIL)
        });

    if let Some(narrowing) = narrowed {
        ctx.exit_long_line_narrowing(narrowing);
    }

    let result = ctx.unbind_to_with_result(binding_count, call_result);
    ctx.restore_specpdl_roots(roots);
    result.map(|_| ())
}

/// Whether a redisplay fontification request changed an unfontified position
/// into a fontified one.
///
/// GNU's `handle_fontified_prop` recomputes iterator properties only for the
/// successful transition. Keeping callback entry separate lets the immutable
/// layout engine retry after a successful callback. A callback that declines
/// to mark the requested position leaves the iterator on GNU's
/// `compute_stop_pos` schedule (`src/xdisp.c:4782-4786`): the hook is entered
/// once at each display stop and never twice at the same position, so a
/// non-fontifying hook cannot turn one redisplay into a per-character Lisp
/// walk.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RedisplayFontificationOutcome {
    /// No fontification callback was entered. Native property inspection alone
    /// cannot invalidate the caller's owned layout inputs.
    #[default]
    Unchanged,
    /// No fontification callback was entered (`PrepassObserveOnly`), but an
    /// unfontified position exists in the range so the post-walk visible
    /// coverage pass must fontify the positions the display walk actually
    /// reaches.
    DeferredToVisibleWalk,
    /// A callback may have run without marking the requested position. This
    /// includes an unsuccessful callback: it still requires fresh validation.
    CallbacksUnchanged,
    Fontified,
}

impl RedisplayFontificationOutcome {
    pub const fn merge(self, other: Self) -> Self {
        match (self, other) {
            (Self::Fontified, _) | (_, Self::Fontified) => Self::Fontified,
            (Self::CallbacksUnchanged, _) | (_, Self::CallbacksUnchanged) => {
                Self::CallbacksUnchanged
            }
            (Self::DeferredToVisibleWalk, _) | (_, Self::DeferredToVisibleWalk) => {
                Self::DeferredToVisibleWalk
            }
            (Self::Unchanged, Self::Unchanged) => Self::Unchanged,
        }
    }

    pub const fn requires_layout_retry(self) -> bool {
        matches!(self, Self::Fontified)
    }

    pub const fn entered_callbacks(self) -> bool {
        matches!(self, Self::CallbacksUnchanged | Self::Fontified)
    }
}

/// Which request drives one [`ensure_fontified_for_redisplay_inner`] walk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RedisplayFontificationRequest {
    /// The pre-walk pass over a speculative span.  A hook that declines ends
    /// the request at that first declined stop: the post-walk coverage pass
    /// owns the visible stops, and the prepass exists only to give a
    /// fontifying hook (jit-lock style) a chance to mark text the walk sees.
    Prepass,
    /// Read-only pre-walk check for synchronous layout queries: proves
    /// already-fontified coverage without invoking `fontification-functions`
    /// over a speculative range, deferring any unfontified text to the
    /// post-walk visible pass so only text the walk actually reaches (bounded
    /// by the window bottom) is fontified.
    PrepassObserveOnly,
    /// The post-walk visible pass.  Follow GNU's `compute_stop_pos` schedule
    /// across the request; its end is the first screen row after the window
    /// end when the caller passes [`ProbeRow::Through`] (GNU
    /// `partial_line_height`, src/xdisp.c:11630-11661), so the stops inside
    /// that probe row are entered and nothing beyond it is.
    VisibleWalk,
}

/// The first screen row after a window's last visible row.
///
/// GNU `partial_line_height` (src/xdisp.c:11630-11661) re-walks to the window
/// bottom and then `move_it_by_lines (&it, 1)` scans this row, so
/// `handle_stop` enters the hook at each of its unfontified stops.  The
/// layout engine supplies the row's exclusive Lisp end on the last visible
/// span only; every other request carries [`ProbeRow::None`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ProbeRow {
    #[default]
    None,
    /// Exclusive Lisp end of the first screen row after the window end.
    Through(i64),
}

/// Fontify a visible buffer region the same way GNU redisplay does from
/// `handle_fontified_prop`.
///
/// The layout engine's window parameters use 0-based character positions.
/// Lisp hooks receive GNU buffer positions, so this function performs the
/// single conversion at the redisplay boundary and keeps the rest of the walk
/// in Lisp character coordinates.
pub fn ensure_fontified_for_redisplay(
    ctx: &mut neovm_eval::emacs_core::eval::Context,
    buf_id: BufferId,
    from_char: i64,
    to_char: i64,
) -> Result<RedisplayFontificationOutcome, Flow> {
    ensure_fontified_for_redisplay_with_mode(
        ctx,
        buf_id,
        from_char,
        to_char,
        fontification_boundary::mode(),
    )
}

/// [`ensure_fontified_for_redisplay`] for a specific window, whose point
/// centres GNU's large narrowing (src/xdisp.c:8008-8011, 4702-4715).
///
/// `window_point` is a 1-based Lisp position.
pub fn ensure_fontified_for_redisplay_for_window(
    ctx: &mut neovm_eval::emacs_core::eval::Context,
    buf_id: BufferId,
    from_char: i64,
    to_char: i64,
    window_point: i64,
) -> Result<RedisplayFontificationOutcome, Flow> {
    ensure_fontified_for_redisplay_inner(
        ctx,
        buf_id,
        from_char,
        to_char,
        fontification_boundary::mode(),
        &mut NoFontificationDemand,
        RedisplayFontificationRequest::VisibleWalk,
        ProbeRow::None,
        Some(window_point),
    )
}

/// Test-support fence route (display upper-layer re-home): the private
/// boundary-mode entry point stays private; this crate-visible wrapper is the
/// only path the signed AUTHORITY delegate uses.
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn ensure_fontified_for_redisplay_with_mode_for_test(
    ctx: &mut neovm_eval::emacs_core::eval::Context,
    buf_id: BufferId,
    from_char: i64,
    to_char: i64,
    mode: FontificationBoundaryMode,
) -> Result<RedisplayFontificationOutcome, Flow> {
    ensure_fontified_for_redisplay_with_mode(ctx, buf_id, from_char, to_char, mode)
}

// Explicit mode keeps tests independent of shared environment/TLS mutation.
fn ensure_fontified_for_redisplay_with_mode(
    ctx: &mut neovm_eval::emacs_core::eval::Context,
    buf_id: BufferId,
    from_char: i64,
    to_char: i64,
    mode: FontificationBoundaryMode,
) -> Result<RedisplayFontificationOutcome, Flow> {
    ensure_fontified_for_redisplay_inner(
        ctx,
        buf_id,
        from_char,
        to_char,
        mode,
        &mut NoFontificationDemand,
        RedisplayFontificationRequest::VisibleWalk,
        ProbeRow::None,
        None,
    )
}

/// Observe the canonical request without changing boundary mode, callbacks or scans.
/// Producer evidence grants no reuse or source-lifetime authority.
pub fn ensure_fontified_for_redisplay_with_demand(
    ctx: &mut neovm_eval::emacs_core::eval::Context,
    buf_id: BufferId,
    from_char: i64,
    to_char: i64,
    demand: &mut RedisplayFontificationDemand,
) -> Result<RedisplayFontificationOutcome, Flow> {
    let result = ensure_fontified_for_redisplay_inner(
        ctx,
        buf_id,
        from_char,
        to_char,
        fontification_boundary::mode(),
        demand,
        RedisplayFontificationRequest::VisibleWalk,
        ProbeRow::None,
        None,
    );
    if result.is_err() {
        demand.abort();
    }
    result
}

/// [`ensure_fontified_for_redisplay_with_demand`] for a specific window;
/// `window_point` is a 1-based Lisp position.
pub fn ensure_fontified_for_redisplay_with_demand_for_window(
    ctx: &mut neovm_eval::emacs_core::eval::Context,
    buf_id: BufferId,
    from_char: i64,
    to_char: i64,
    demand: &mut RedisplayFontificationDemand,
    window_point: i64,
) -> Result<RedisplayFontificationOutcome, Flow> {
    let result = ensure_fontified_for_redisplay_inner(
        ctx,
        buf_id,
        from_char,
        to_char,
        fontification_boundary::mode(),
        demand,
        RedisplayFontificationRequest::VisibleWalk,
        ProbeRow::None,
        Some(window_point),
    );
    if result.is_err() {
        demand.abort();
    }
    result
}

/// [`ensure_fontified_for_redisplay_with_demand_for_window`] with an explicit
/// request kind: [`RedisplayFontificationRequest::Prepass`] for the speculative
/// pre-walk pass, [`RedisplayFontificationRequest::VisibleWalk`] for the
/// post-walk coverage pass.
pub fn ensure_fontified_for_redisplay_with_demand_for_window_request(
    ctx: &mut neovm_eval::emacs_core::eval::Context,
    buf_id: BufferId,
    from_char: i64,
    to_char: i64,
    demand: &mut RedisplayFontificationDemand,
    request: RedisplayFontificationRequest,
    probe: ProbeRow,
    window_point: i64,
) -> Result<RedisplayFontificationOutcome, Flow> {
    let result = ensure_fontified_for_redisplay_inner(
        ctx,
        buf_id,
        from_char,
        to_char,
        fontification_boundary::mode(),
        demand,
        request,
        probe,
        Some(window_point),
    );
    if result.is_err() {
        demand.abort();
    }
    result
}

/// [`ensure_fontified_for_redisplay_for_window`] with an explicit request
/// kind (the no-observer path used when Rows demand is inactive).
pub fn ensure_fontified_for_redisplay_for_window_request(
    ctx: &mut neovm_eval::emacs_core::eval::Context,
    buf_id: BufferId,
    from_char: i64,
    to_char: i64,
    request: RedisplayFontificationRequest,
    probe: ProbeRow,
    window_point: i64,
) -> Result<RedisplayFontificationOutcome, Flow> {
    ensure_fontified_for_redisplay_inner(
        ctx,
        buf_id,
        from_char,
        to_char,
        fontification_boundary::mode(),
        &mut NoFontificationDemand,
        request,
        probe,
        Some(window_point),
    )
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn ensure_fontified_for_redisplay_inner_for_test(
    ctx: &mut neovm_eval::emacs_core::eval::Context,
    buf_id: neovm_edit::buffer::BufferId,
    from_char: i64,
    to_char: i64,
    mode: neovm_edit::emacs_core::textprop::FontificationBoundaryMode,
    observer: &mut fontification_demand::RedisplayFontificationDemand,
) -> Result<RedisplayFontificationOutcome, neovm_value::error::Flow> {
    ensure_fontified_for_redisplay_inner(
        ctx,
        buf_id,
        from_char,
        to_char,
        mode,
        observer,
        RedisplayFontificationRequest::VisibleWalk,
        ProbeRow::None,
        None,
    )
}

fn ensure_fontified_for_redisplay_inner<O: FontificationDemandObserver>(
    ctx: &mut neovm_eval::emacs_core::eval::Context,
    buf_id: BufferId,
    from_char: i64,
    to_char: i64,
    mode: FontificationBoundaryMode,
    observer: &mut O,
    request: RedisplayFontificationRequest,
    probe: ProbeRow,
    window_point: Option<i64>,
) -> Result<RedisplayFontificationOutcome, Flow> {
    // GNU `redisplay_window` (`src/xdisp.c:20646-20663`) refreshes the
    // buffer's long-line flag while displaying it. The fontification narrowing
    // below and `long-line-optimizations-p` read it. The buffer method owns
    // GNU's eight-modification-tick hysteresis.
    ctx.refresh_long_line_optimizations(buf_id);

    // GNU seeds the iterator's large-narrowing cache from `window_point`
    // (`reseat`, src/xdisp.c:8008-8011). The cache is per display walk.
    let window_bounds = window_point.and_then(|point| ctx.long_line_narrowing_bounds(point));

    let Some((point_min, point_max)) = ctx.edit.buffers.get(buf_id).map(|buffer| {
        (
            buffer.point_min_lisp_char_pos().as_i64(),
            buffer.point_max_lisp_char_pos().as_i64(),
        )
    }) else {
        observer.unknown();
        return Ok(RedisplayFontificationOutcome::Unchanged);
    };

    let start = from_char.saturating_add(1).clamp(point_min, point_max);
    // GNU's probe row extends the visible walk through the first screen row
    // after the window end; the schedule below then visits its stops.
    let requested_end = to_char.saturating_add(1);
    let end = match probe {
        ProbeRow::None => requested_end,
        ProbeRow::Through(probe_end) => requested_end.max(probe_end),
    }
    .clamp(start, point_max);
    observer.begin(buf_id, LispCharPos1::new(start), LispCharPos1::new(end));
    // The buffer interval proof does not certify effective overlay precedence.
    if O::ENABLED
        && ctx
            .edit
            .buffers
            .get(buf_id)
            .is_some_and(|buffer| !buffer.overlays().is_empty())
    {
        observer.unknown();
    }
    if start >= end {
        observer.complete();
        return Ok(RedisplayFontificationOutcome::Unchanged);
    }

    let saved_current = ctx.edit.buffers.current_buffer_id();
    if saved_current != Some(buf_id) {
        ctx.set_current_buffer_unrecorded(buf_id)?;
    }

    let result = (|| -> Result<RedisplayFontificationOutcome, Flow> {
        if ctx
            .eval_symbol_by_id(WellKnown::MemoryFull.id())
            .unwrap_or(Value::NIL)
            .is_truthy()
        {
            observer.unknown();
            return Ok(RedisplayFontificationOutcome::Unchanged);
        }

        // GNU `handle_fontified_prop` (`src/xdisp.c:4682`):
        // `!(input_was_pending && redisplay_skip_fontification_on_input)`.
        if ctx.input_was_pending()
            && ctx
                .builtin_var_value_by_name("redisplay-skip-fontification-on-input")
                .is_some_and(|v| v.is_truthy())
        {
            observer.unknown();
            return Ok(RedisplayFontificationOutcome::Unchanged);
        }

        let hook_sym = FONTIFICATION_FUNCTIONS.id();
        let hook_value = hook_runtime::hook_value_by_id(ctx, hook_sym).unwrap_or(Value::NIL);
        if hook_value.is_nil() {
            observer.unknown();
            return Ok(RedisplayFontificationOutcome::Unchanged);
        }

        let mut pos = start;
        let mut iterations = 0usize;
        let mut outcome = RedisplayFontificationOutcome::Unchanged;
        let max_iterations = (end - start).max(1) as usize * 2;

        while pos < end && pos < point_max {
            iterations += 1;
            if iterations > max_iterations {
                tracing::warn!(
                    "redisplay fontification did not converge for buffer {:?}, range {}..{}",
                    buf_id,
                    start,
                    end
                );
                break;
            }

            let next = next_unfontified_position(ctx, pos, end, mode)?;
            if next > pos {
                observer.advance(LispCharPos1::new(pos), LispCharPos1::new(next), true);
                pos = next;
            }
            if pos >= end {
                break;
            }
            observer.unknown();
            if request == RedisplayFontificationRequest::PrepassObserveOnly {
                outcome = outcome.merge(RedisplayFontificationOutcome::DeferredToVisibleWalk);
                break;
            }
            // Mark before entering Lisp, including callbacks which fail,
            // decline to fontify, or remove the current buffer.
            outcome = outcome.merge(RedisplayFontificationOutcome::CallbacksUnchanged);
            call_fontification_functions_at(ctx, hook_value, pos, window_bounds, observer)?;
            if ctx.edit.buffers.current_buffer_id() != Some(buf_id) {
                ctx.restore_current_buffer_if_live(buf_id);
            }
            if ctx.edit.buffers.current_buffer_id() != Some(buf_id) {
                break;
            }

            // GNU recomputes properties only if the hook actually marked the
            // current character fontified; otherwise `handle_fontified_prop`
            // returns HANDLED_NORMALLY and the iterator moves on to its next
            // property stop, where the hook is entered again
            // (src/xdisp.c:4782-4786).  Advance by GNU's `compute_stop_pos`
            // instead of one character, so the call count follows the stops
            // the display actually visits and never repeats a position.
            let after = get_fontified_property(ctx, pos)?;
            if after.is_nil() {
                observer.advance(LispCharPos1::new(pos), LispCharPos1::new(pos + 1), false);
                // The speculative pre-walk pass exists for hooks that MARK
                // text.  A declining hook ends it at the first declined stop;
                // the post-walk visible pass owns GNU's stop schedule.
                if request == RedisplayFontificationRequest::Prepass {
                    break;
                }
                let Some(next) = next_declining_fontification_stop(ctx, buf_id, pos) else {
                    break;
                };
                if next <= pos {
                    break;
                }
                if next <= pos || next >= end {
                    break;
                }
                pos = next;
                continue;
            }
            outcome = RedisplayFontificationOutcome::Fontified;
            // Reacquire restrictions, resolution controls, overlays and the
            // interval tree at this stop. A hook may have changed any later
            // island, so no precomputed future position crosses the callback.
        }

        Ok(outcome)
    })();

    observer.complete();
    if let Some(saved) = saved_current {
        ctx.restore_current_buffer_if_live(saved);
    }

    result
}

fn resolve_posn_at_xy_window(
    frames: &crate::window::FrameManager,
    frame_or_window: Option<&Value>,
) -> Result<Option<(FrameId, WindowId, bool)>, Flow> {
    let Some(frameish) = frame_or_window else {
        return Ok(frames
            .selected_frame()
            .map(|frame| (frame.id, frame.selected_window, true)));
    };
    if frameish.is_nil() {
        return Ok(frames
            .selected_frame()
            .map(|frame| (frame.id, frame.selected_window, true)));
    }
    // GNU dispatches on WINDOWP, not on "is it a frame"
    // (`Fposn_at_x_y`, src/keyboard.c):
    //
    //     if (WINDOWP (frame_or_window))
    //       { struct window *w = decode_live_window (frame_or_window); ... }
    //     CHECK_LIVE_FRAME (frame_or_window);
    //
    // Those two guards agree only for values that are a window or a frame.
    // Anything that is NEITHER -- a symbol, a buffer, a window that has been
    // deleted -- is "not a frame", so guarding on that sent it into the window
    // decoder and it came back reporting `window-live-p` (or `framep`) where
    // GNU reports `frame-live-p`.  An internal window slipped through with no
    // signal at all, which is worse: the caller reads a missing position
    // rather than a type error.
    if frameish.is_window() {
        // WINDOWP: from here GNU runs `decode_live_window`, which is
        // `CHECK_LIVE_WINDOW` -- an internal or deleted window is rejected.
        // `resolve_live_window_identity` cannot stand in for that on its own:
        // it resolves through `find_window`, which matches ANY node of the
        // window tree, so an internal window resolved happily and only turned
        // into nil further down where a leaf was required.  A caller then
        // could not tell a type error from "no position at those coordinates".
        let live = frameish
            .as_window_id()
            .map(crate::window::WindowId)
            .and_then(|wid| frames.find_window_frame_id(wid).map(|fid| (fid, wid)));
        let Some((fid, wid)) = live else {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("window-live-p"), *frameish],
            ));
        };
        return Ok(Some((fid, wid, true)));
    }
    let fid = if let Some(id) = frameish.as_frame_id() {
        FrameId(id)
    } else if let Some(id) = frameish.as_fixnum().filter(|&id| id >= 0) {
        FrameId(id as u64)
    } else {
        // CHECK_LIVE_FRAME: everything that is not a window lands here.
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("frame-live-p"), *frameish],
        ));
    };
    let Some(frame) = frames.get(fid) else {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("frame-live-p"), *frameish],
        ));
    };
    Ok(Some((fid, frame.selected_window, false)))
}

/// `(posn-at-point &optional POS WINDOW)` evaluator-backed variant.
///
/// Follows GNU `Fposn_at_point` (`src/keyboard.c:13059-13102`): ask
/// `pos-visible-in-window-p` for `(X Y [RTOP ...])`, reject `X < -1`
/// (hscrolled out of view; `-1` is permitted for an overflowing R2L newline),
/// adjust negative `Y` by `RTOP` when partially visible, and build the posn
/// through `posn-at-x-y` over the same visibility snapshot so no second layout
/// walk is run.
#[doc(hidden)]
pub fn builtin_posn_at_point(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args_range("posn-at-point", &args, 0, 2)?;
    validate_optional_window_designator_in_state(
        &eval.frame_manager(),
        args.get(1),
        crate::emacs_core::window_cmds::WindowDomain::Live,
    )?;
    let on_initial_frame = resolve_live_window_identity(&eval.frame_manager(), args.get(1))?
        .and_then(|(fid, _)| eval.frame_manager().get(fid))
        .is_some_and(|frame| frame.initial);
    if on_initial_frame {
        let symbol_mode = eval.symbol_mode();
        if let Some(pos) = args.first()
            && !pos.is_nil()
            && !pos.is_t()
            && !pos.is_symbol_named("t", symbol_mode)
        {
            neovm_edit::emacs_core::buffer::expect_integer_or_marker_in_buffers(
                &eval.edit.buffers,
                pos,
            )?;
        }
        return Ok(Value::NIL);
    }
    let Some(resolved) = live_position_visibility_with_snapshot(eval, args.get(1), args.first())?
    else {
        return Ok(Value::NIL);
    };
    let (x, mut y, aux_rtop) = match resolved.visibility {
        PositionVisibility::NotVisible => return Ok(Value::NIL),
        PositionVisibility::Fully { x, y } => (x, y, None),
        PositionVisibility::Partially { x, y, top, .. } => (x, y, Some(top)),
    };
    // Point invisible due to hscrolling? X can be -1 when a newline in an
    // R2L line overflows into the left fringe (`src/keyboard.c:13088-13097`).
    if x < -1 {
        return Ok(Value::NIL);
    }
    if let Some(rtop) = aux_rtop
        && y < 0
    {
        y = y.saturating_add(rtop);
    }
    let window = args.get(1).copied().unwrap_or(Value::NIL);
    posn_at_x_y_impl(
        eval,
        resolved.computed.as_deref(),
        resolved.source,
        &[Value::fixnum(x), Value::fixnum(y), window, Value::NIL],
    )
}

/// `(posn-at-x-y X Y &optional FRAME-OR-WINDOW WHOLE)` evaluator-backed variant.
#[doc(hidden)]
pub fn builtin_posn_at_x_y(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    // GNU's `make_lispy_position` reaches `buffer_posn_from_coords`, which runs
    // the same on-demand walk from `w->start` that `pos_visible_p` does. Give
    // this the same source as `posn-at-point` so the two cannot disagree about
    // a window redisplay has not drawn yet.
    // `posn-at-x-y` takes a FRAME-OR-WINDOW, so it resolves the target through
    // its own designator rule rather than the window-only one.
    let (computed, source) = match resolve_posn_at_xy_window(&eval.frame_manager(), args.get(2))? {
        Some((fid, wid, window_relative_input)) => {
            let scope = match (
                window_relative_input,
                args.get(1).and_then(|value| value.as_fixnum()),
            ) {
                (true, Some(y)) => crate::window::WindowLayoutQueryScope::CoordinateY { y },
                _ => crate::window::WindowLayoutQueryScope::Viewport,
            };
            let computed = compute_live_window_geometry_scope(eval, fid, wid, scope)?;
            let fresh = retained_rows_answer_for_live_window(
                eval,
                Some(&Value::make_window(wid.0)),
                crate::window::display::FontificationSpan::EntireSnapshot,
            )?;
            let source = if computed.is_some() || fresh {
                PositionGeometrySource::Redisplay
            } else {
                PositionGeometrySource::Presented
            };
            (computed, source)
        }
        None => (None, PositionGeometrySource::Presented),
    };
    posn_at_x_y_impl(eval, computed.as_ref(), source, args)
}

/// Run the canonical row producer when the live window has no current rows.
/// This does not publish or activate a presentation. `None` means a fresh
/// redisplay snapshot can answer, the frame is not interactive, or no frontend
/// adapter is installed.
fn compute_live_window_geometry_scope(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    fid: FrameId,
    wid: WindowId,
    scope: crate::window::WindowLayoutQueryScope,
) -> Result<Option<WindowDisplaySnapshot>, Flow> {
    let Some(frame) = eval.frame_manager().get(fid) else {
        return Ok(None);
    };
    // GNU's coordinate queries walk from the live window start even on a
    // graphical frame. Using the renderer's older presentation during queued
    // pixel-scroll commands makes point correction undo part of the gesture.
    //
    // The only gate GNU has here is the initial frame: `pos_visible_p`
    // returns false for FRAME_INITIAL_P (src/xdisp.c:1703) and runs its
    // iterator for every other frame, batch or not.  Ledger 201 also refused
    // batch, taking the `noninteractive` test of `window-end' with UPDATE
    // (src/window.c:1861) and `window-line-height' for a gate of this path;
    // it is not one, and `pos-visible-in-window-p' already walked here in
    // batch while `posn-at-point' answered nil for every position before
    // the first redisplay of a terminal frame made in batch (GNU 31.1:
    // (10 . 10) for column 10).  Both now share this one walk.
    if frame.initial {
        return Ok(None);
    }
    // A populated snapshot that is still FRESH already answered (or correctly
    // said "not visible"); recomputing would only re-derive the same rows.
    //
    // The predicate used to be EMPTINESS, and emptiness is not validity.  A
    // retained row map is expressed in WINDOW-relative columns, so its columns
    // mean nothing without the horizontal origin they were produced at --
    // GNU's `it->first_visible_x`, which `init_iterator` takes from
    // `w->hscroll` (src/xdisp.c:3500).  `set-window-hscroll` after a redisplay
    // therefore leaves a populated snapshot whose origin is no longer the
    // window's, and every coordinate query kept answering from it: measured,
    // GNU 31.0.90 vs this port, 80x24 pty, `truncate-lines' t, a line starting
    // at 202, hscroll set to 100 after a redisplay that auto-hscrolled to 8 --
    // `posn-at-x-y' column 0 answered 210 here where GNU answers 302
    // (`scripts/l216-hscroll-origin-probe.el', PART E).
    //
    // `vertical-motion' had the right predicate all along
    // (`Context::fresh_window_display_snapshot', whose token carries
    // `WindowLayoutInputState::hscroll`), and declined the same snapshot in the
    // same breath; this is the second consumer of one model being taught the
    // first one's validity rule rather than inventing a partial check of its
    // own, which `WindowDisplaySnapshotFreshness`'s own doc forbids.
    //
    // GNU never faces the question because `buffer_posn_from_coords` and
    // `pos_visible_p` re-run the iterator on EVERY call (src/dispnew.c:6277-6286,
    // src/xdisp.c:1772-1774).  Recomputing when the rows are invalid is that
    // behaviour expressed as a cache.
    //
    // One exception: a position the hscroll hides on a visible row has no
    // point in any snapshot redisplay produced (it drew nothing there), yet
    // GNU reports it at its x left of the text area.  That is not a snapshot
    // that answered "not visible"; it is a question only the walk can answer,
    // so it recomputes, as GNU recomputes every time.
    let buffer_id = frame.find_window(wid).and_then(|window| window.buffer_id());
    let hidden_target = match scope {
        crate::window::WindowLayoutQueryScope::Position { target } => Some(target),
        _ => None,
    };
    if buffer_id
        .and_then(|buffer_id| eval.fresh_window_display_snapshot(fid, wid, buffer_id))
        .is_some_and(|snapshot| {
            snapshot.has_points()
                && !hidden_target.is_some_and(|target| {
                    snapshot.point_for_buffer_pos(target).is_none()
                        && snapshot.position_hidden_by_hscroll(target)
                })
        })
    {
        return Ok(None);
    }
    match eval.query_window_layout_scope(fid, wid, scope)? {
        crate::window::WindowLayoutQueryOutcome::Ready(query) => Ok(query.into_geometry()),
        crate::window::WindowLayoutQueryOutcome::Unavailable => Ok(None),
        crate::window::WindowLayoutQueryOutcome::LayoutBusy => Err(signal(
            LispCondition::Error,
            vec![Value::string(
                "Window layout query reentered an active layout callback",
            )],
        )),
        crate::window::WindowLayoutQueryOutcome::Failed(failure) => Err(signal(
            LispCondition::Error,
            vec![Value::string(failure.message())],
        )),
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum PresentedFrameCoordinate {
    Content(neomacs_display_protocol::PresentedFramePoint),
    Expose,
}

fn protocol_geometry_query_error(
    _error: neomacs_display_protocol::GeometryError,
) -> crate::window::geometry::GeometryQueryError {
    crate::window::geometry::GeometryQueryError::InvalidGeometry(
        crate::window::geometry::GeometryError::NonFiniteCoordinate,
    )
}

fn map_live_frame_coordinate_to_presentation(
    frame: &crate::window::Frame,
    publication: &crate::window::geometry::PresentationGeometry,
    x: i64,
    y: i64,
) -> Result<PresentedFrameCoordinate, crate::window::geometry::GeometryQueryError> {
    use neomacs_display_protocol::{
        DeviceScale, GeometryPoint, LogicalPixels, PresentMapping, PresentationExtent,
        RootSurfaceSpace, SurfaceState,
    };

    let raw_point = neomacs_display_protocol::PresentedFramePoint::from_px(x as f32, y as f32)
        .map_err(protocol_geometry_query_error)?;

    // GNU accepts -1 as a sentinel coordinate for an overflowing R2L newline.
    // It belongs to the glyph query convention, not the native surface, so do
    // not classify it as expose.
    if x < 0 || y < 0 {
        return Ok(PresentedFrameCoordinate::Content(raw_point));
    }

    // Older compatibility fixtures have no published frame extent.  Preserve
    // their historical query behavior while every live publication uses the
    // explicit placement constructor and therefore takes the mapping path.
    let Some(content_size) = publication.content_extent() else {
        return Ok(PresentedFrameCoordinate::Content(raw_point));
    };
    let surface = SurfaceState::from_device_size(
        frame.width,
        frame.height,
        DeviceScale::new(1.0).expect("unit device scale is valid"),
    )
    .map_err(protocol_geometry_query_error)?;
    let SurfaceState::Drawable(surface) = surface else {
        return Ok(PresentedFrameCoordinate::Expose);
    };
    let content = PresentationExtent::new(
        neomacs_display_protocol::PresentationId::new(publication.presentation().get()),
        content_size,
    );
    let mapping = PresentMapping::top_left_clip(surface, content);
    let surface_point =
        GeometryPoint::<RootSurfaceSpace, LogicalPixels>::from_px(x as f32, y as f32)
            .map_err(protocol_geometry_query_error)?;
    Ok(match mapping.frame_from_surface(surface_point) {
        Some(point) => PresentedFrameCoordinate::Content(point),
        None => PresentedFrameCoordinate::Expose,
    })
}

/// The click a text-area `posn` is reported for, as distinct from the position
/// the walk resolved it to.
///
/// GNU fills the two coordinate cells of a text-area posn from two different
/// places, and neither is the resolved glyph's own origin:
///
/// * the `(X . Y)` cell is the CLICK, verbatim -- `make_lispy_position` sets
///   `xret = mx - window_box_left (w, TEXT_AREA)` and `yret = wy -
///   WINDOW_TAB_LINE_HEIGHT (w) - WINDOW_HEADER_LINE_HEIGHT (w)`
///   (src/keyboard.c:5882-5883) before any position lookup happens. It matters
///   because `posn-col-row` is DERIVED from it by dividing out the frame's
///   character cell (lisp/subr.el:2053-2090), so this cell is what a caller
///   asking "which screen row did I click" actually reads.
/// * the `(COL . ROW)` cell is the iterator's `it.hpos`/`it.vpos`
///   (src/dispnew.c:6432-6433), after GNU's "Add extra (default width) columns
///   if clicked after EOL": `x1 = max (0, it.current_x + it.pixel_width); if
///   (to_x > x1) it.hpos += (to_x - x1) / WINDOW_FRAME_COLUMN_WIDTH (w)`
///   (src/dispnew.c:6428-6430).
///
/// Answering both from the resolved position is right only while the click
/// lands on a glyph. Past the end of a line -- which is every click in the
/// empty area under a short buffer -- GNU keeps counting columns and this port
/// used to report the last glyph's. Measured, GNU Emacs 31.0.90, 80x24 pty,
/// `"abcdef\nghijkl\n"`: column 40 of row 0 answers `(7 (40 . 0) (40 . 0))`
/// where this port answered `(7 (6 . 0) (6 . 0))`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TextAreaClick {
    /// X relative to the text area's left edge, in the frame's pixel units.
    x: i64,
    /// Y relative to the top of the text area, i.e. below any tab or header
    /// line, in the frame's pixel units.
    y: i64,
    /// GNU's `WINDOW_FRAME_COLUMN_WIDTH`, the unit the after-EOL column count
    /// is measured in. One on a terminal frame, where a "pixel" is a column.
    column_width: i64,
}

impl TextAreaClick {
    fn new(x: i64, y: i64, column_width: i64) -> Self {
        Self {
            x,
            y,
            column_width: column_width.max(1),
        }
    }

    /// Rewrite the two coordinate cells of a resolved posn the way
    /// `make_lispy_position` and `buffer_posn_from_coords` fill them.
    ///
    /// The column comes from [`crate::window::DisplayPointSnapshot::column_for_click`],
    /// which is also what the mouse-event path uses, so the two cannot answer
    /// GNU's one rule differently.
    fn apply(
        self,
        metrics: ExactVisibleMetrics,
        point: &crate::window::DisplayPointSnapshot,
        tty_cell_grid: bool,
    ) -> ExactVisibleMetrics {
        // GNU `buffer_posn_from_coords` (`src/dispnew.c:6347-6348`):
        // `*dx = to_x - it.current_x; *dy = *y - it.current_y;`.
        // On a terminal cell grid (`column_width == 1`), multi-cell glyphs such
        // as TAB emit one 1-column glyph per cell, so a click within the
        // glyph's horizontal span lands on `it.current_x == click_x` (`dx = 0`)
        // while clicks left of the glyph (e.g. in the line-number gutter) or on
        // EOL/EOB boundaries still report `click_x - glyph_x`.
        // GNU `move_it_in_display_line_to` (`src/xdisp.c:10185`) skips
        // `maybe_produce_line_number` when `to_x == it->first_visible_x`
        // (`self.x == 0`), so clicking x=0 of a line-numbered row stops before
        // the gutter with both `dx = 0` and `col = 0`.
        let at_gutter_col0 = self.x == 0 && metrics.x > 0;
        let dx = if at_gutter_col0 {
            0
        } else if tty_cell_grid
            && matches!(
                point.role,
                crate::window::DisplayPointRole::Glyph
                    | crate::window::DisplayPointRole::OverlayString
            )
            && self.x >= metrics.x
            && self.x < metrics.x.saturating_add(point.width.max(1))
        {
            0
        } else {
            self.x.saturating_sub(metrics.x)
        };
        let col = if at_gutter_col0 {
            0
        } else {
            point.column_for_click(self.x, self.column_width)
        };
        ExactVisibleMetrics {
            x: self.x,
            y: self.y,
            dx,
            dy: self.y.saturating_sub(metrics.y),
            col,
            ..metrics
        }
    }

    fn apply_presented(
        self,
        metrics: ExactVisibleMetrics,
        point: crate::window::geometry::SnapshotPointGeometry,
    ) -> ExactVisibleMetrics {
        // GNU `buffer_posn_from_coords` (`src/dispnew.c:6347-6348`) and
        // `move_it_in_display_line_to` (`src/xdisp.c:10185`): when `to_x == 0`
        // (`self.x == 0`) on a line-numbered row, GNU skips
        // `maybe_produce_line_number`, so both `dx` and `col` are 0.
        let at_gutter_col0 = self.x == 0 && metrics.x > 0;
        let dx = if at_gutter_col0 {
            0
        } else {
            self.x.saturating_sub(metrics.x)
        };
        let col = if at_gutter_col0 {
            0
        } else {
            point.column_for_click(self.x, self.column_width)
        };
        ExactVisibleMetrics {
            x: self.x,
            y: self.y,
            dx,
            dy: self.y.saturating_sub(metrics.y),
            col,
            ..metrics
        }
    }

    /// GNU dispnew.c buffer_posn_from_coords records click minus the
    /// iterator's current x/y, before reading current-matrix object extents.
    /// Insertion/synthetic tails retain that canonical iterator origin even
    /// when their physical hit box extends across terminal default fill.
    /// Ordinary glyphs keep their existing path: a tab/wide source rectangle
    /// alone does not record GNU's per-terminal-cell iterator advancement.
    /// This helper owns only numbers/local immutable row state, no Lisp cache.
    fn apply_tty_boundary_offsets(
        self,
        mut metrics: ExactVisibleMetrics,
        snapshot: &WindowDisplaySnapshot,
        point: &crate::window::DisplayPointSnapshot,
        first_visible_x: i64,
    ) -> ExactVisibleMetrics {
        if matches!(
            point.role,
            crate::window::DisplayPointRole::InsertionBoundary
                | crate::window::DisplayPointRole::SyntheticBoundary
        ) {
            let (_, iterator_y) = snapshot.text_body_position(point.row, point.y);
            // An empty hscrolled row has no emitted source glyph to move the
            // physical output pen. GNU's live iterator still measures TO_X
            // from first_visible_x, before its current-matrix extent read.
            // Keep this origin query-local: cursor, columns and visibility
            // continue to use the producer's physical geometry.
            let empty_row = snapshot.row_metrics(point.row).is_some_and(|row| {
                row.start_buffer_pos == Some(point.buffer_pos)
                    && row.end_buffer_pos == Some(point.buffer_pos)
                    && row.start_x == row.end_x
            });
            let iterator_x = if empty_row {
                point.x.saturating_sub(first_visible_x)
            } else {
                point.x
            };
            metrics.dx = self.x.saturating_sub(iterator_x);
            metrics.dy = self.y.saturating_sub(iterator_y);
        }
        metrics
    }

    /// Rewrite a posn this port derived without a display point of its own --
    /// the approximate scanner ledger 201 named as residual 4. Same two cells
    /// and the same rule, with the metrics' own column standing in for the
    /// point's.
    fn apply_to_metrics(self, metrics: ExactVisibleMetrics) -> ExactVisibleMetrics {
        let past_end = self.x.saturating_sub(metrics.x).max(0);
        ExactVisibleMetrics {
            x: self.x,
            y: self.y,
            col: metrics.col.saturating_add(past_end / self.column_width),
            ..metrics
        }
    }
}

/// Build the posn `make_lispy_position` returns for a window part that is not
/// the text area but still carries a buffer position -- the fringes, the
/// margins, the vertical border, the scroll bars and the dividers.
///
/// GNU reaches every one of these through the same `if (!textpos)` block that
/// serves the text area (src/keyboard.c:5975-6000): `posn` is already the
/// part's symbol, so it is not overwritten by the position, but `textpos` is
/// filled from `buffer_posn_from_coords` all the same and lands in the posn's
/// sixth slot. `posn-point` therefore answers a buffer position for a click on
/// a fringe, and `posn-area` answers the fringe.
fn make_window_part_position(
    window_id: WindowId,
    part: crate::window::WindowPart,
    metrics: ExactVisibleMetrics,
) -> Value {
    let Some(area) = part.area_symbol() else {
        return make_text_area_position(window_id, metrics);
    };
    // "For fringes ... X is meaningless": GNU presets `col = 0` for both
    // fringes (src/keyboard.c:5928 and 5937) instead of taking the walk's
    // column.
    let col = match part {
        crate::window::WindowPart::LeftFringe | crate::window::WindowPart::RightFringe => 0,
        _ => metrics.col,
    };
    let (object_width, object_height) = metrics.object_dimensions();
    Value::list(vec![
        Value::make_window(window_id.0),
        Value::symbol(area),
        Value::cons(Value::fixnum(metrics.x), Value::fixnum(metrics.y)),
        Value::fixnum(0),
        Value::NIL,
        Value::fixnum(metrics.point.as_i64()),
        Value::cons(Value::fixnum(col), Value::fixnum(metrics.row)),
        Value::NIL,
        Value::cons(Value::fixnum(metrics.dx), Value::fixnum(metrics.dy)),
        Value::cons(Value::fixnum(object_width), Value::fixnum(object_height)),
    ])
}

/// Build the posn `make_lispy_position` returns for a click on a tab, header or
/// mode line (src/keyboard.c:5888-5905).
///
/// `textpos = -1` there, so the sixth slot is nil and `posn-point` answers
/// nothing: a chrome line owns no buffer position. The reported `(X . Y)` is
/// the WINDOW-relative click, not the text-area-relative one the text branch
/// reports.
fn make_chrome_line_position(
    window_id: WindowId,
    line: crate::window::WindowChromeLine,
    window_x: i64,
    window_y: i64,
    hit: crate::window::ChromeLineHit,
) -> Value {
    Value::list(vec![
        Value::make_window(window_id.0),
        Value::symbol(
            line.part()
                .area_symbol()
                .expect("a chrome line always names an area"),
        ),
        Value::cons(Value::fixnum(window_x), Value::fixnum(window_y)),
        Value::fixnum(0),
        // GNU fills this with `(STRING . CHARPOS)` when the glyph under the
        // click carries a displayed string object; this port's chrome rows
        // publish their extent rather than their individual glyphs, so the
        // slot is nil. Named in ledger 209's residuals.
        Value::NIL,
        Value::NIL,
        Value::cons(Value::fixnum(hit.col), Value::fixnum(hit.row)),
        Value::NIL,
        Value::cons(Value::fixnum(hit.dx), Value::fixnum(hit.dy)),
        Value::cons(Value::fixnum(hit.width), Value::fixnum(hit.height)),
    ])
}

/// GNU's frame branch (src/keyboard.c:6059-6075): no window of the frame owns
/// the coordinate, so the posn names the FRAME and carries the click and
/// nothing else.
///
/// The list is four elements long, which is what makes `posn-actual-col-row`
/// nil (it is `(nth 6 ...)`, lisp/subr.el:2103-2116) while `posn-col-row`
/// still answers, because that one is derived from `posn-x-y`.
fn make_frame_position(frame: &crate::window::Frame, x: i64, y: i64) -> Value {
    let area = frame
        .frame_posn_internal_border_area(x, y)
        .map(Value::symbol)
        .unwrap_or(Value::NIL);
    Value::list(vec![
        Value::make_frame(frame.id.0),
        area,
        Value::cons(Value::fixnum(x), Value::fixnum(y)),
        Value::fixnum(0),
    ])
}

fn posn_at_x_y_impl(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    computed: Option<&WindowDisplaySnapshot>,
    source: PositionGeometrySource,
    args: &[Value],
) -> EvalResult {
    expect_args_range("posn-at-x-y", args, 2, 4)?;
    let x = validate_posn_pixel_coordinate(*args.first().unwrap())?;
    let y = validate_posn_pixel_coordinate(*args.get(1).unwrap())?;
    let whole = args.get(3).is_some_and(|v| v.is_truthy());
    let Some((fid, wid, window_relative_input)) =
        resolve_posn_at_xy_window(eval.frame_manager(), args.get(2))?
    else {
        return Ok(Value::NIL);
    };
    let Some(frame) = eval.frame_manager().get(fid) else {
        return Ok(Value::NIL);
    };
    let Some(window_ref) = frame.find_window(wid) else {
        return Ok(Value::NIL);
    };

    let column_width = frame.char_width.max(1.0).round() as i64;
    let line_height = frame.char_height.max(1.0).round() as i64;

    if computed.is_none() && frame.effective_window_system().is_some() {
        let publication = match source {
            PositionGeometrySource::Redisplay => frame.completed_presentation_geometry(),
            PositionGeometrySource::Presented => frame.active_presentation_geometry(),
        };
        let publication = publication.ok_or_else(|| {
            signal(
                LispCondition::Error,
                vec![Value::string("GUI frame has no presented geometry")],
            )
        })?;
        let (frame_x, frame_y) = if window_relative_input {
            let win_geom = publication
                .resolve(crate::window::geometry::WindowGeometryQuery::new(
                    publication.presentation(),
                    wid,
                ))
                .map_err(geometry_query_flow)?;
            let outer_origin = win_geom.outer_in_frame().origin();
            let body_origin = win_geom.text_body_origin_in_window();
            let left_offset = if whole {
                0
            } else {
                body_origin.x().get().round() as i64
            };
            (
                outer_origin.x().get().round() as i64 + left_offset + x,
                outer_origin.y().get().round() as i64 + y,
            )
        } else {
            let point = match map_live_frame_coordinate_to_presentation(frame, publication, x, y)
                .map_err(geometry_query_flow)?
            {
                PresentedFrameCoordinate::Content(point) => point,
                PresentedFrameCoordinate::Expose => return Ok(Value::NIL),
            };
            (point.x().round() as i64, point.y().round() as i64)
        };

        let Some(hit) = frame.coordinate_hit_with(frame_x, frame_y, None) else {
            return Ok(make_frame_position(frame, frame_x, frame_y));
        };

        return match hit.coordinate {
            crate::window::WindowCoordinate::ChromeLine {
                line,
                window_x,
                window_y,
            } => {
                let unfilled = WindowDisplaySnapshot::default();
                let retained = frame.redisplay_snapshot(hit.window).unwrap_or(&unfilled);
                let window_height = hit.geometry.bottom_y - hit.geometry.top_y;
                let chrome = retained.chrome_line_hit(
                    line,
                    window_x,
                    window_y,
                    window_height,
                    line_height,
                    column_width,
                );
                Ok(make_chrome_line_position(
                    hit.window, line, window_x, window_y, chrome,
                ))
            }
            crate::window::WindowCoordinate::Buffer { part, at, .. } => {
                // Single posn-space table shared with `make_mouse_position`,
                // `make_presented_mouse_position`, and `x-popup-menu`.
                let (report_x, report_y) = part
                    .posn_coordinate(
                        (frame_x as f32, frame_y as f32),
                        hit.geometry.posn_origins(),
                    )
                    .xy();
                let query = crate::window::geometry::WindowCoordinateQuery::in_text_body(
                    publication.presentation(),
                    hit.window,
                    at.text_area_x(),
                    at.window_y(),
                );
                match publication.resolve(query) {
                    Ok(point) => {
                        let click = TextAreaClick::new(report_x, report_y, column_width);
                        let mut metrics =
                            click.apply_presented(exact_metrics_from_point(point), point);
                        if part == crate::window::WindowPart::Text
                            && let Some(snapshot) = match source {
                                PositionGeometrySource::Redisplay => {
                                    frame.redisplay_snapshot(hit.window)
                                }
                                PositionGeometrySource::Presented => frame
                                    .active_window_presentation(hit.window)
                                    .map(|presented| presented.display_snapshot()),
                            }
                        {
                            let output_row = snapshot
                                .body_rows
                                .iter()
                                .find(|row| row.body_row == point.row())
                                .map(|row| row.output_row)
                                .unwrap_or(point.row());
                            metrics.posn_string = materialize_display_string_posn(
                                eval,
                                snapshot,
                                output_row,
                                point.in_text_body().x().get().round() as i64,
                                point.column(),
                                point.buffer_pos(),
                            );
                        }
                        Ok(make_window_part_position(hit.window, part, metrics))
                    }
                    Err(crate::window::geometry::GeometryQueryError::CoordinateNotVisible {
                        ..
                    }) => Ok(Value::NIL),
                    Err(error) => Err(geometry_query_flow(error)),
                }
            }
        };
    }

    // GNU `Fposn_at_x_y` does no geometry of its own: it converts a WINDOW
    // argument into FRAME pixels and hands them to `make_lispy_position`
    // (src/keyboard.c:13036-13052), which asks `window_from_coordinates` which
    // window and which part they land on. The window the caller named is an
    // ORIGIN for the conversion, not the answer -- which is why a Y one row
    // past a window with no mode line answers the minibuffer window below it.
    let (frame_x, frame_y) = if window_relative_input {
        let active_snapshot = computed.or_else(|| frame.redisplay_snapshot(wid));
        if let Some(snapshot) = active_snapshot
            && snapshot.has_materialized_regions()
        {
            let outer = snapshot.regions.outer;
            let left_offset = if whole {
                0
            } else {
                (snapshot.regions.text_body.x - outer.x).round().max(0.0) as i64
            };
            (
                outer.x.round() as i64 + left_offset + x,
                outer.y.round() as i64 + y,
            )
        } else {
            let bounds = *window_ref.bounds();
            let left_offset = if whole {
                0
            } else {
                active_snapshot.map_or(0, |snapshot| snapshot.text_area_left_offset)
            };
            (
                bounds.x.round() as i64 + left_offset + x,
                bounds.y.round() as i64 + y,
            )
        }
    } else {
        (x, y)
    };

    // The recomputed layout, when there is one, is the matrix that will answer
    // a text coordinate, so it is also the one the classification must see.
    let Some(hit) =
        frame.coordinate_hit_with(frame_x, frame_y, computed.map(|snapshot| (wid, snapshot)))
    else {
        return Ok(make_frame_position(frame, frame_x, frame_y));
    };
    if frame.effective_window_system().is_none()
        && let Some((child_id, border_part)) = eval
            .frame_manager()
            .tty_child_frame_border_position(fid, frame_x, frame_y)
    {
        return Ok(Value::list(vec![
            Value::make_frame(child_id.0),
            border_part
                .area_symbol()
                .map(Value::symbol)
                .unwrap_or(Value::NIL),
            Value::cons(Value::fixnum(0), Value::fixnum(0)),
            Value::fixnum(0),
        ]));
    }

    match hit.coordinate {
        crate::window::WindowCoordinate::ChromeLine {
            line,
            window_x,
            window_y,
        } => {
            // `mode_line_string` reads `w->current_matrix` and never re-runs a
            // walk (src/dispnew.c:6444-6519), unlike `buffer_posn_from_coords`
            // which always does. Answer from the RETAINED snapshot even where
            // the text branch below would consult a freshly computed one, or
            // the asymmetry GNU has here would be lost.
            // GNU's rows for a window that has never been redisplayed are
            // allocated but not `enabled_p`, so `mode_line_string` answers
            // column 0 with zero width and height (src/dispnew.c:6497-6502).
            // An empty snapshot is that matrix.
            let unfilled = WindowDisplaySnapshot::default();
            let retained = frame.redisplay_snapshot(hit.window).unwrap_or(&unfilled);
            let window_height = hit.geometry.bottom_y - hit.geometry.top_y;
            let chrome = retained.chrome_line_hit(
                line,
                window_x,
                window_y,
                window_height,
                line_height,
                column_width,
            );
            Ok(make_chrome_line_position(
                hit.window, line, window_x, window_y, chrome,
            ))
        }
        crate::window::WindowCoordinate::Buffer { part, at, .. } => {
            // Single posn-space table shared with `make_mouse_position`,
            // `make_presented_mouse_position`, and `x-popup-menu`.
            let (report_x, report_y) = part
                .posn_coordinate(
                    (frame_x as f32, frame_y as f32),
                    hit.geometry.posn_origins(),
                )
                .xy();
            let snapshot = if hit.window == wid {
                computed.or_else(|| frame.redisplay_snapshot(hit.window))
            } else {
                frame.redisplay_snapshot(hit.window)
            };
            if let Some(snapshot) = snapshot {
                let click = TextAreaClick::new(report_x, report_y, column_width);
                if let Some(point) = snapshot.point_at_coords(at) {
                    let tty_cell_grid =
                        frame.effective_window_system().is_none() && column_width == 1;
                    let mut metrics = click.apply(
                        exact_metrics_from_redisplay_point(snapshot, &point),
                        &point,
                        tty_cell_grid,
                    );
                    if part == crate::window::WindowPart::Text {
                        metrics.posn_string = materialize_display_string_posn(
                            eval,
                            snapshot,
                            point.row,
                            point.x,
                            point.col,
                            point.buffer_pos,
                        );
                    }
                    if part == crate::window::WindowPart::Text
                        && frame.effective_window_system().is_none()
                        && frame.posn_object_extent_mode().enabled()
                    {
                        let first_visible_x = frame.find_window(hit.window).map_or(0, |window| {
                            let at_eob = window
                                .buffer_id()
                                .and_then(|buffer| eval.buffer_manager().get(buffer))
                                .is_some_and(|buffer| {
                                    point.buffer_pos == buffer.point_max_lisp_char_pos()
                                });
                            if at_eob {
                                i64::try_from(window.hscroll())
                                    .unwrap_or(i64::MAX)
                                    .saturating_mul(column_width)
                            } else {
                                0
                            }
                        });
                        metrics = click.apply_tty_boundary_offsets(
                            metrics,
                            snapshot,
                            &point,
                            first_visible_x,
                        );
                        metrics.object_extent =
                            Some(frame.retained_tty_posn_extent(hit.window, point.row, point.col));
                    }
                    return Ok(make_window_part_position(hit.window, part, metrics));
                }
                return Ok(Value::NIL);
            }
            if hit.window != wid {
                // The approximate scanner below is built from the window the
                // CALLER named; there is no snapshot for the one the
                // coordinate resolved to and nothing to approximate it from.
                return Ok(Value::NIL);
            }
            // Use the identity `resolve_posn_at_xy_window` already produced
            // for this call.  Re-resolving `args.get(2)` here would apply the
            // window-only rule to a FRAME-OR-WINDOW argument.
            let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
            let Some(ctx) = live_window_display_context_for(frames, &mut buffers, fid, wid)? else {
                return Ok(Value::NIL);
            };
            let (metrics, matrix_position) =
                match approximate_point_at_coords(&ctx, at.text_area_x(), at.window_y()) {
                    Some(ApproxPointAtCoords::Point(metrics, matrix_position)) => {
                        (metrics, matrix_position)
                    }
                    Some(ApproxPointAtCoords::NeedsAllText) => {
                        let Some(ctx) = live_window_display_context_with_all_text(
                            frames,
                            &mut buffers,
                            fid,
                            wid,
                        )?
                        else {
                            return Ok(Value::NIL);
                        };
                        match approximate_point_at_coords(&ctx, at.text_area_x(), at.window_y()) {
                            Some(ApproxPointAtCoords::Point(metrics, matrix_position)) => {
                                (metrics, matrix_position)
                            }
                            _ => return Ok(Value::NIL),
                        }
                    }
                    None => return Ok(Value::NIL),
                };
            // The fallback reports clicked rows/columns, while GNU reads
            // current-matrix extents at the walk's resolved source coordinates
            // before after-EOL advancement (dispnew.c buffer_posn_from_coords).
            // A cold child can still own an accepted frame-pool slice.
            let matrix_row = matrix_position.row;
            let matrix_column = matrix_position.column;
            let mut metrics =
                TextAreaClick::new(report_x, report_y, column_width).apply_to_metrics(metrics);
            if let Some(frame) = frames.get(fid)
                && part == crate::window::WindowPart::Text
                && frame.effective_window_system().is_none()
                && frame.posn_object_extent_mode().enabled()
            {
                metrics.object_extent =
                    Some(frame.retained_tty_posn_extent(hit.window, matrix_row, matrix_column));
            }
            Ok(make_window_part_position(hit.window, part, metrics))
        }
    }
}

// ---------------------------------------------------------------------------
// Bootstrap variables
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// ---------------------------------------------------------------------------
// Frame snapshot (`neomacs--frame-snapshot`)
// ---------------------------------------------------------------------------
//
// Expose 100% of what redisplay produced — the real `FrameDisplayState` — as
// plain text for agents/tests, per
// docs/plans/2026-07-02-gui-observability-agent-driving-design.md.
//
// The subr lives in the internal `neomacs--` namespace on purpose: GNU's
// equivalent debug subrs (`dump-glyph-matrix` etc., src/xdisp.c) exist only
// under GLYPH_DEBUG, so a GNU-named subr would be an `fboundp` divergence
// against release reference binaries.
//
// neovm-core cannot see the layout engine (dependency direction), so the
// actual layout+serialize step is a frontend-installed callback on the
// evaluator (`Context::frame_snapshot_fn`), exactly like `redisplay_fn`.

pub use neovm_value::display_vocab::{SnapshotFormat, SnapshotRequest, SnapshotTarget};

/// Decode the optional FRAME / FORMAT subr arguments (`rest` starts at the
/// FRAME argument). FRAME: nil = selected frame, t = all visible frames, or
/// a live frame object (a fixnum frame id is also accepted, mirroring
/// `frame_id_from_designator` in font.rs). FORMAT: nil/`text`,
/// `text-faces`, `json`, or `json-geometry`.
fn snapshot_request_from_args(
    eval: &neovm_eval::emacs_core::eval::Context,
    rest: &[Value],
) -> Result<SnapshotRequest, Flow> {
    let symbol_mode = eval.symbol_mode();
    let target = match rest.first() {
        None => SnapshotTarget::Selected,
        Some(value) if value.is_nil() => SnapshotTarget::Selected,
        Some(value) if value.is_t() => SnapshotTarget::All,
        Some(value) => {
            let id = match value.kind() {
                ValueKind::Fixnum(id) if id >= 0 => Some(id as u64),
                ValueKind::Veclike(VecLikeType::Frame) => value.as_frame_id(),
                _ => None,
            };
            let Some(id) = id else {
                return Err(signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("framep"), *value],
                ));
            };
            if eval
                .frame_manager()
                .get(crate::window::FrameId(id))
                .is_none()
            {
                return Err(signal(
                    "error",
                    vec![Value::string(format!("No such live frame: {id}"))],
                ));
            }
            SnapshotTarget::Frame(id)
        }
    };
    let format = match rest.get(1) {
        None => SnapshotFormat::Text,
        Some(value) if value.is_nil() => SnapshotFormat::Text,
        Some(value) => match value.as_symbol_name(symbol_mode) {
            Some("text") => SnapshotFormat::Text,
            Some("text-faces") => SnapshotFormat::TextFaces,
            Some("json") => SnapshotFormat::Json,
            Some("json-geometry") => SnapshotFormat::JsonGeometry,
            Some("display-debug") => SnapshotFormat::DisplayDebug,
            _ => {
                return Err(signal(
                    "error",
                    vec![Value::string(format!(
                        "Invalid frame snapshot format: {value} (use text, text-faces, json, json-geometry or display-debug)"
                    ))],
                ));
            }
        },
    };
    Ok(SnapshotRequest { target, format })
}

/// Force a full redisplay (except for `DisplayDebug`, which inspects the live
/// unhealed state without redisplaying), then run the frontend snapshot hook.
///
/// For layout snapshot formats, redisplay first is essential:
/// `redisplay_with_force` performs the marker/point syncs,
/// `pre-redisplay-function`, and auto-hscroll that layout correctness depends
/// on (GNU `redisplay_internal` preamble). For `DisplayDebug`, forcing a
/// redisplay would heal stale-frame / cursor-lag bugs before capturing them,
/// so it is deliberately skipped. The take/call/reinstall dance mirrors
/// `redisplay_fn` (eval.rs).
fn run_frame_snapshot(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    request: &SnapshotRequest,
) -> Result<String, Flow> {
    if !matches!(request.format, SnapshotFormat::DisplayDebug) {
        eval.redisplay_with_force(true)?;
    }
    let Some(mut hook) = eval.frame_snapshot_fn.take() else {
        return Err(signal(
            "error",
            vec![Value::string(
                "neomacs--frame-snapshot: no display attached (batch mode?)",
            )],
        ));
    };
    let result = hook(eval, request);
    eval.frame_snapshot_fn = Some(hook);
    if let Some(flow) = eval.take_deferred_display_flow() {
        return Err(flow);
    }
    result.map_err(|message| signal("error", vec![Value::string(message)]))
}

/// `(neomacs--frame-snapshot &optional FRAME FORMAT)` — force a redisplay
/// and return what is on screen as a string. See `SnapshotRequest`.
#[doc(hidden)]
pub fn builtin_neomacs_frame_snapshot(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let request = snapshot_request_from_args(eval, &args)?;
    let snapshot = run_frame_snapshot(eval, &request)?;
    Ok(Value::string(snapshot))
}

/// `(neomacs--write-frame-snapshot PATH &optional FRAME FORMAT)` — like
/// `neomacs--frame-snapshot` but write the result to PATH and return t.
#[doc(hidden)]

pub fn builtin_neomacs_write_frame_snapshot(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let Some(path) = args
        .first()
        .and_then(|value| value.as_lisp_string())
        .map(|ls| neovm_value::emacs_char::to_utf8_lossy(ls.as_bytes()))
    else {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![
                Value::symbol("stringp"),
                args.first().copied().unwrap_or(Value::NIL),
            ],
        ));
    };
    let request = snapshot_request_from_args(eval, &args[1..])?;
    let snapshot = run_frame_snapshot(eval, &request)?;
    #[expect(
        clippy::disallowed_methods,
        reason = "Debug frame snapshot written to the path the caller named. It is a one-shot dump, not artifact publication."
    )]
    std::fs::write(&path, snapshot).map_err(|error| {
        signal(
            "error",
            vec![Value::string(format!(
                "Cannot write frame snapshot to {path}: {error}"
            ))],
        )
    })?;
    Ok(Value::T)
}

/// `(neomacs--debug-lose-device)` — hidden debug hook: ask the display to
/// simulate a GPU device loss so the device-loss recovery path (GPU rebuild,
/// media re-resolution, full redisplay) can be exercised against a healthy
/// device. Returns t when a display host received the request, nil in batch
/// mode. NeoMacs extension; never call from production code.
#[doc(hidden)]
pub fn builtin_neomacs_debug_lose_device(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    _args: &[Value],
) -> EvalResult {
    let Some(host) = eval.local_display_host_ref() else {
        return Ok(Value::NIL);
    };
    host.debug_lose_device();
    Ok(Value::T)
}

// Tests
// ---------------------------------------------------------------------------

#[doc(hidden)]
pub fn builtin_buffer_text_pixel_size(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args_range("buffer-text-pixel-size", &args, 0, 4)?;

    // GNU's FIRST statement is `struct window *w = decode_live_window (window);`
    // (`src/xdisp.c`), so WINDOW is decoded before BUFFER-OR-NAME is resolved
    // and an internal or deleted window signals `window-live-p`.  The check
    // here used to be `!window.is_nil() && !window.is_window()` -- a tag test
    // that named `window-live-p` while enforcing `windowp`, so every window
    // object was accepted -- and it ran AFTER the buffer was resolved, so a bad
    // buffer name masked a bad window.
    let window_id = crate::emacs_core::window_cmds::decode_live_window_id(eval, args.get(1))?;

    // GNU `buffer-text-pixel-size` returns PIXELS: the measured column/row counts
    // scaled by the frame's character cell size. On a TTY the cell is 1x1 (so the
    // result equals the cell counts), on a GUI frame it is the real font
    // width/height. This mirrors `window-text-pixel-size` (which already scales by
    // `frame.char_width`). Without it, `string-pixel-width` returns columns, and the
    // mode-line `(space :align-to (- right-margin (string-pixel-width …)))` produced
    // by `mode-line-format-right-align` mis-aligns on GUI frames — the Doom dashboard
    // "DOOM vX" right segment is pushed off-screen.
    let (cell, frame_id) = eval
        .frame_manager()
        .selected_frame()
        .map(|f| {
            (
                TextCellPixels::new(f.char_width, f.char_height, f.font_cell_ascent()),
                f.id,
            )
        })
        .unwrap_or_else(|| (TextCellPixels::new(1.0, 1.0, 1.0), FrameId(0)));

    let buffers = &eval.edit.buffers;

    let buffer_id = if args.is_empty() {
        resolve_buffer_designator_allow_nil_current_in_manager(buffers, &Value::NIL)?
    } else {
        resolve_buffer_designator_allow_nil_current_in_manager(buffers, &args[0])?
    };

    let limit_from_value = |value: &Value| -> Result<Option<usize>, Flow> {
        match value.kind() {
            ValueKind::Nil | ValueKind::T => Ok(None),
            ValueKind::Fixnum(n) if n >= 0 => Ok(Some(n as usize)),
            _ => Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("natnump"), *value],
            )),
        }
    };

    let x_limit = if args.len() > 2 {
        limit_from_value(&args[2])?
    } else {
        None
    };
    let y_limit = if args.len() > 3 {
        limit_from_value(&args[3])?
    } else {
        None
    };

    let Some(buffer_id) = buffer_id else {
        return Ok(Value::cons(Value::fixnum(0), Value::fixnum(0)));
    };

    // Determine the accessible byte range to measure.  An empty buffer yields
    // (0 . 0) just like the previous text-based implementation.
    let range = match buffers.get(buffer_id) {
        Some(buf) => buf.accessible_emacs_byte_range(),
        None => return Ok(Value::cons(Value::fixnum(0), Value::fixnum(0))),
    };
    if range.end().get() <= range.start().get() {
        return Ok(Value::cons(Value::fixnum(0), Value::fixnum(0)));
    }

    // The window's frame supplies the cell, the row edge and `line_wrap`; a
    // window whose frame has gone keeps the selected frame's cell and an
    // unbounded row, which is the best a measurement can say.
    let (fid, is_terminal, char_width) = eval
        .frame_manager()
        .find_window_frame_id(window_id)
        .and_then(|fid| {
            eval.frame_manager().get(fid).map(|frame| {
                (
                    fid,
                    frame.effective_window_system().is_none(),
                    frame.char_width,
                )
            })
        })
        .unwrap_or((frame_id, false, cell.width));
    let line_wrap = window_line_wrap(eval, window_id, buffer_id);

    // Measure the whole buffer in pixels, honoring `display` text properties
    // (e.g. `(space :align-to N)` / `(space :width N)`, or an image), through
    // the same scanner `window-text-pixel-size` uses.  Wide chars contribute
    // their display width, preserving the previous accounting.
    //
    // X-LIMIT and Y-LIMIT have "the same meaning as with
    // `window-text-pixel-size`" (GNU docstring): PIXELS, and GNU's
    // implementation forwards them to the same `window_text_pixel_size`, so
    // X-LIMIT nil means WINDOW's body width here too and the row edge is the
    // window's.  There is no display line to rewind to: the measurement starts
    // at the accessible portion's start.
    let body_edge = eval.frame_manager().get(fid).and_then(|frame| {
        let window = frame.find_window(window_id)?;
        window_body_row_edge(
            &eval.frame_manager(),
            fid,
            window,
            is_terminal,
            char_width,
            line_wrap,
        )
    });
    let edge = match x_limit {
        Some(pixels) => Some(RowEdge::new(pixels as f32, line_wrap)),
        None if args.get(2).is_some_and(|limit| limit.is_t()) => None,
        None => body_edge,
    };
    let metrics = TextMeasurement {
        frame: fid,
        window: window_id,
        buffer: buffer_id,
        range: MeasuredRange::starting_at(range.start(), range.end()),
        trim: false,
        cell,
        edge,
        rewind_edge: body_edge,
        explicit_x_limit: x_limit.is_some(),
        y_limit: y_limit.map(|pixels| pixels as f32),
    }
    .measure(eval)?;

    if metrics.lines == 0 {
        return Ok(Value::cons(Value::fixnum(0), Value::fixnum(0)));
    }
    Ok(Value::cons(
        Value::fixnum(metrics.max_width.ceil() as i64),
        Value::fixnum(metrics.height.ceil() as i64),
    ))
}

#[cfg(test)]
#[path = "tests/xdisp_test.rs"]
mod tests;

#[cfg(test)]
#[path = "tests/mode_line_gc_roots_test.rs"]
mod mode_line_gc_roots;

#[cfg(test)]
#[path = "tests/mode_line_element_attribution_test.rs"]
mod mode_line_element_attribution_tests;

#[cfg(test)]
#[path = "tests/mode_line_multibyte_identity_test.rs"]
mod mode_line_multibyte_identity;

#[cfg(test)]
#[path = "tests/mode_line_incremental_roots_test.rs"]
mod mode_line_incremental_roots;

#[cfg(test)]
#[path = "tests/mode_line_live_spine_test.rs"]
mod mode_line_live_spine;

#[cfg(test)]
#[path = "tests/mode_line_flow_test.rs"]
mod mode_line_flow;

#[cfg(test)]
#[path = "tests/mode_line_fixed_symbols_test.rs"]
mod mode_line_fixed_symbols;
