//! GNU Emacs `(min-width (WIDTH))` display-property tracking and stretch resolution.
//!
//! Reference: GNU Emacs 31.1 `src/xdisp.c:display_min_width` (:5773-5875),
//! `handle_display_prop` (:5952-5969), `handle_single_display_spec` (:6264-6278),
//! `set_iterator_to_next` (:9193-9217), and `produce_stretch_glyph` (:32958-32992).
//!
//! All state transitions are encoded as closed types so that:
//! - Run identity is strictly Lisp `EQ` via [`DisplayMinWidthSpec`].
//! - Flush-before-enter ordering is enforced at the type boundary: closing a run
//!   returns an [`ActiveMinWidthRun`] that the caller flushes (advancing `current_x`)
//!   BEFORE calling [`DisplayMinWidthTracker::enter_if_needed`] with the post-flush X.
//! - Whether an item stream owns end-of-stream flushing (nested strings vs buffer vs
//!   single-item external renders) is encoded in [`MinWidthSourceScope`].

use crate::display_item::{
    DisplayItem, DisplayItemKind, DisplayLength, DisplaySourcePosition, DisplayStretch,
    DisplayStretchWidth, RenderFaceRef, SourceSpan,
};
use crate::display_pixel_calc::{PixelCalcContext, calc_pixel_width_or_height};
use crate::display_row::append_context::DisplayRowLineWrap;
use neomacs_display_protocol::frame_glyphs::GlyphRowRole;
use neovm_core::emacs_core::display_spec::DisplayMinWidthSpec;

/// Synthetic source id for padding stretches materialized by `(min-width ...)`.
/// Yields `GlyphProvenance::Mark` so the padding never steals buffer `posn-at-point`
/// or cursor ownership from the element that follows it.
pub(crate) const SYNTHETIC_SOURCE_MIN_WIDTH: u64 = 6;

/// Which `min-width` lifecycle an item source owns inside `DisplayRowRenderer`.
///
/// Prevents a single-item buffer wrapper (`DisplayItemSegmentSource`) from
/// prematurely flushing a buffer `min-width` run at item end, while ensuring
/// nested Lisp strings (overlay strings, display replacement strings, prefixes)
/// flush at string end per GNU `src/xdisp.c:9195, 9216`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MinWidthSourceScope {
    /// Outer walk owns `min-width` across items (e.g. single-item buffer append).
    External,
    /// Complete buffer cursor: flush on transitions, never at bare EOB.
    Buffer,
    /// Lisp string source: flush on transitions, and flush at string end for
    /// text-row nested strings (`role == GlyphRowRole::Text`), not top-level chrome
    /// end-of-stream (`src/xdisp.c:9213`).
    LispString,
    /// The string's producer already padded its `min-width` runs as text, so
    /// the row renderer neither tracks nor flushes them.  The mode-line
    /// formatter is that producer for mode, header and tab lines: GNU keeps a
    /// run open across the `display_string` calls of one `display_mode_element`
    /// walk (`it->min_width_property`, `src/xdisp.c:5773-5875`), and only the
    /// formatter still sees those string boundaries.
    RealizedByProducer,
}

impl MinWidthSourceScope {
    pub(crate) const fn tracks_transitions(self) -> bool {
        match self {
            Self::Buffer | Self::LispString => true,
            Self::External | Self::RealizedByProducer => false,
        }
    }

    pub(crate) const fn flushes_at_source_end(self, role: GlyphRowRole) -> bool {
        match self {
            Self::LispString => matches!(role, GlyphRowRole::Text),
            Self::External | Self::Buffer | Self::RealizedByProducer => false,
        }
    }
}

/// An in-progress GNU `(min-width WIDTH-SPEC)` run (`it->min_width_property` /
/// `it->min_width_start` in `src/dispextern.h:2920-2921`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ActiveMinWidthRun {
    spec: DisplayMinWidthSpec,
    /// Horizontal offset from the row's text-area origin (`current_x - origin_x`)
    /// where this run began.
    start_x_offset_px: f32,
}

/// Target surface coordinate system for evaluating a `min-width` expression.
#[derive(Clone, Copy)]
pub(crate) enum MinWidthEvalSurface<'a> {
    Graphical {
        pixel_calc: &'a PixelCalcContext,
    },
    Terminal {
        pixel_calc: &'a PixelCalcContext,
        char_width_px: f32,
    },
}

/// Result of resolving a completed [`ActiveMinWidthRun`] against the current row pen.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum MinWidthStretchDecision {
    /// No stretch emitted (content already wide enough, truncated past right edge,
    /// or width expression did not evaluate to a positive extent).
    None,
    /// Emit a stretch glyph of `width_px` logical pixels.
    Emit { width_px: f32 },
}

impl ActiveMinWidthRun {
    #[cfg(test)]
    pub(crate) const fn spec(self) -> DisplayMinWidthSpec {
        self.spec
    }

    /// Resolve the padding stretch for this completed run, mirroring GNU
    /// `display_min_width` (`src/xdisp.c:5803-5834`) and `produce_stretch_glyph`
    /// (`src/xdisp.c:32958-32968`).
    ///
    /// `current_x_offset_px` and `max_x_offset_px` are measured from the row's
    /// text-area origin (`x - origin_x`).
    pub(crate) fn resolve_stretch(
        self,
        surface: MinWidthEvalSurface<'_>,
        current_x_offset_px: f32,
        max_x_offset_px: f32,
        line_wrap: DisplayRowLineWrap,
    ) -> MinWidthStretchDecision {
        let width_expr = self.spec.width_expr();
        match surface {
            MinWidthEvalSurface::Graphical { pixel_calc } => {
                let Some(target_px) =
                    calc_pixel_width_or_height(pixel_calc, &width_expr, true, None)
                else {
                    return MinWidthStretchDecision::None;
                };
                if !target_px.is_finite() {
                    return MinWidthStretchDecision::None;
                }
                let consumed_px = f64::from(current_x_offset_px - self.start_x_offset_px);
                let mut remaining_px = (target_px - consumed_px).trunc();
                if remaining_px <= 0.0 {
                    return MinWidthStretchDecision::None;
                }
                let current_x = f64::from(current_x_offset_px);
                let max_x = f64::from(max_x_offset_px);
                match line_wrap {
                    DisplayRowLineWrap::Truncate => {
                        // GNU `xdisp.c:5816-5818`: suppress stretch entirely if it
                        // would extend beyond `last_visible_x` on a truncating line.
                        if current_x + remaining_px > max_x {
                            return MinWidthStretchDecision::None;
                        }
                    }
                    DisplayRowLineWrap::WindowWrap | DisplayRowLineWrap::WordWrap => {
                        // GNU `xdisp.c:32958-32967`: clamp wrapped-row stretch to
                        // `last_visible_x - current_x - 1` on GUI frames.
                        if current_x + remaining_px > max_x {
                            remaining_px = (max_x - current_x - 1.0).floor();
                        }
                    }
                }
                if remaining_px >= 1.0 && remaining_px.is_finite() {
                    MinWidthStretchDecision::Emit {
                        width_px: remaining_px as f32,
                    }
                } else {
                    MinWidthStretchDecision::None
                }
            }
            MinWidthEvalSurface::Terminal {
                pixel_calc,
                char_width_px,
            } => {
                let cw = f64::from(char_width_px.max(1.0));
                let tty_calc = terminal_column_pixel_calc(pixel_calc, cw);
                let Some(target_cols) =
                    calc_pixel_width_or_height(&tty_calc, &width_expr, true, None)
                else {
                    return MinWidthStretchDecision::None;
                };
                if !target_cols.is_finite() {
                    return MinWidthStretchDecision::None;
                }
                let consumed_cols = f64::from(current_x_offset_px - self.start_x_offset_px) / cw;
                let mut remaining_cols = (target_cols - consumed_cols).trunc();
                if remaining_cols <= 0.0 {
                    return MinWidthStretchDecision::None;
                }
                let current_cols = f64::from(current_x_offset_px) / cw;
                let max_cols = f64::from(max_x_offset_px) / cw;
                match line_wrap {
                    DisplayRowLineWrap::Truncate => {
                        if current_cols + remaining_cols > max_cols {
                            return MinWidthStretchDecision::None;
                        }
                    }
                    DisplayRowLineWrap::WindowWrap | DisplayRowLineWrap::WordWrap => {
                        // GNU `xdisp.c:32958-32966`: exact clamp to `last_visible_x - current_x`
                        // on TTY frames (`FRAME_WINDOW_P == false`).
                        if current_cols + remaining_cols > max_cols {
                            remaining_cols = (max_cols - current_cols).floor();
                        }
                    }
                }
                if remaining_cols >= 1.0 && remaining_cols.is_finite() {
                    MinWidthStretchDecision::Emit {
                        width_px: (remaining_cols * cw) as f32,
                    }
                } else {
                    MinWidthStretchDecision::None
                }
            }
        }
    }
}

fn terminal_column_pixel_calc(
    pixel_calc: &PixelCalcContext,
    char_width_px: f64,
) -> PixelCalcContext {
    let cw = char_width_px.max(1.0);
    PixelCalcContext {
        frame_column_width: 1.0,
        frame_line_height: 1.0,
        frame_res_x: pixel_calc.frame_res_x,
        frame_res_y: pixel_calc.frame_res_y,
        face_font_height: 1.0,
        face_font_width: 1.0,
        text_area_left: pixel_calc.text_area_left / cw,
        text_area_right: pixel_calc.text_area_right / cw,
        text_area_width: pixel_calc.text_area_width / cw,
        left_margin_left: pixel_calc.left_margin_left / cw,
        left_margin_width: pixel_calc.left_margin_width / cw,
        right_margin_left: pixel_calc.right_margin_left / cw,
        right_margin_width: pixel_calc.right_margin_width / cw,
        left_fringe_width: pixel_calc.left_fringe_width / cw,
        right_fringe_width: pixel_calc.right_fringe_width / cw,
        fringes_outside_margins: pixel_calc.fringes_outside_margins,
        scroll_bar_width: pixel_calc.scroll_bar_width / cw,
        scroll_bar_on_left: pixel_calc.scroll_bar_on_left,
        line_number_pixel_width: pixel_calc.line_number_pixel_width / cw,
        symbol_values: pixel_calc.symbol_values.clone(),
        image_sizes: Default::default(),
    }
}

/// Construct the canonical synthetic stretch [`DisplayItem`] for a `min-width` pad.
pub(crate) fn build_min_width_stretch_item(width_px: f32, face: RenderFaceRef) -> DisplayItem {
    let pos = DisplaySourcePosition::synthetic(SYNTHETIC_SOURCE_MIN_WIDTH, 0);
    DisplayItem::new(
        SourceSpan::new(pos.clone(), pos),
        face,
        DisplayItemKind::Stretch(DisplayStretch {
            width: DisplayStretchWidth::Length(DisplayLength::Pixels(width_px)),
            height: None,
            ascent: None,
        }),
    )
}

/// Tracks the currently active GNU `min-width` run across a display walk.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct DisplayMinWidthTracker {
    active: Option<ActiveMinWidthRun>,
}

impl DisplayMinWidthTracker {
    pub(crate) const fn is_active(&self) -> bool {
        self.active.is_some()
    }

    /// Step 1 before rendering an element: if an active run is closed by
    /// `incoming` (`None` or a non-`EQ` [`DisplayMinWidthSpec`]), take it so
    /// the caller can emit its padding stretch BEFORE rendering the element.
    pub(crate) fn take_closed_run(
        &mut self,
        incoming: Option<DisplayMinWidthSpec>,
    ) -> Option<ActiveMinWidthRun> {
        match (self.active, incoming) {
            (Some(active), Some(next)) if active.spec == next => None,
            (Some(active), _) => {
                self.active = None;
                Some(active)
            }
            (None, _) => None,
        }
    }

    /// Step 2 after flushing any closed run (with the post-flush row X offset):
    /// enter a new `min-width` run if `incoming` is `Some` and none is active.
    pub(crate) fn enter_if_needed(
        &mut self,
        incoming: Option<DisplayMinWidthSpec>,
        x_offset_px: f32,
    ) {
        if self.active.is_none()
            && let Some(spec) = incoming
        {
            self.active = Some(ActiveMinWidthRun {
                spec,
                start_x_offset_px: x_offset_px,
            });
        }
    }

    /// Flush any active run at a string boundary (`src/xdisp.c:9195, 9216`).
    pub(crate) fn take_active(&mut self) -> Option<ActiveMinWidthRun> {
        self.active.take()
    }

    /// Clear without emitting (e.g. on reseat).
    pub(crate) fn reset(&mut self) {
        self.active = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use neovm_core::emacs_core::Value;
    use neovm_core::emacs_core::display_spec::display_min_width_spec;

    fn make_spec(width_expr: Value) -> DisplayMinWidthSpec {
        let spec = Value::list(vec![
            Value::symbol("min-width"),
            Value::list(vec![width_expr]),
        ]);
        display_min_width_spec(spec).expect("valid min-width spec")
    }

    fn gui_ctx(char_width: f32, text_width: f32) -> PixelCalcContext {
        PixelCalcContext::for_chrome_row(
            text_width,
            char_width,
            16.0,
            std::collections::HashMap::new(),
        )
    }

    #[test]
    fn tracker_merges_eq_runs_and_flushes_distinct_runs_at_post_flush_x() {
        let _eval = neovm_core::emacs_core::eval_hook_installers::new_context();
        let mut tracker = DisplayMinWidthTracker::default();
        let spec_a = make_spec(Value::fixnum(10));
        let spec_b = make_spec(Value::fixnum(10));

        assert_eq!(tracker.take_closed_run(Some(spec_a)), None);
        tracker.enter_if_needed(Some(spec_a), 0.0);
        // Same EQ spec keeps the run open.
        assert_eq!(tracker.take_closed_run(Some(spec_a)), None);
        tracker.enter_if_needed(Some(spec_a), 8.0);
        // Distinct cons with same numeric value closes spec_a.
        let closed = tracker
            .take_closed_run(Some(spec_b))
            .expect("distinct spec closes prior run");
        assert_eq!(closed.spec(), spec_a);
        assert_eq!(closed.start_x_offset_px, 0.0);
        // Caller flushes to x=80, then enters spec_b at x=80.
        tracker.enter_if_needed(Some(spec_b), 80.0);
        let closed_b = tracker.take_closed_run(None).expect("None closes spec_b");
        assert_eq!(closed_b.spec(), spec_b);
        assert_eq!(closed_b.start_x_offset_px, 80.0);
    }

    #[test]
    fn resolve_stretch_handles_gui_columns_pixels_truncate_and_wrap() {
        let _eval = neovm_core::emacs_core::eval_hook_installers::new_context();
        let ctx = gui_ctx(7.0, 560.0);
        let surface = MinWidthEvalSurface::Graphical { pixel_calc: &ctx };

        // Column spec: 40 cols * 7 px = 280 px; 1 char consumed (7 px) -> 273 px stretch.
        let col_run = ActiveMinWidthRun {
            spec: make_spec(Value::fixnum(40)),
            start_x_offset_px: 0.0,
        };
        assert_eq!(
            col_run.resolve_stretch(surface, 7.0, 560.0, DisplayRowLineWrap::WindowWrap),
            MinWidthStretchDecision::Emit { width_px: 273.0 }
        );

        // Pixel spec: ((16)) -> 16 px; 8 px consumed -> 8 px stretch.
        let px_run = ActiveMinWidthRun {
            spec: make_spec(Value::list(vec![Value::fixnum(16)])),
            start_x_offset_px: 0.0,
        };
        assert_eq!(
            px_run.resolve_stretch(surface, 8.0, 560.0, DisplayRowLineWrap::WindowWrap),
            MinWidthStretchDecision::Emit { width_px: 8.0 }
        );

        // Already wider than target -> no shrink.
        assert_eq!(
            px_run.resolve_stretch(surface, 24.0, 560.0, DisplayRowLineWrap::WindowWrap),
            MinWidthStretchDecision::None
        );

        // Truncate mode exceeding right edge -> suppressed completely.
        let huge_run = ActiveMinWidthRun {
            spec: make_spec(Value::fixnum(100)),
            start_x_offset_px: 0.0,
        };
        assert_eq!(
            huge_run.resolve_stretch(surface, 7.0, 140.0, DisplayRowLineWrap::Truncate),
            MinWidthStretchDecision::None
        );

        // Wrap mode exceeding right edge -> clamped to max_x - current_x - 1 on GUI.
        assert_eq!(
            huge_run.resolve_stretch(surface, 7.0, 140.0, DisplayRowLineWrap::WindowWrap),
            MinWidthStretchDecision::Emit { width_px: 132.0 }
        );
    }

    #[test]
    fn resolve_stretch_handles_tty_columns_pixels_truncate_and_wrap() {
        let _eval = neovm_core::emacs_core::eval_hook_installers::new_context();
        let ctx = gui_ctx(8.0, 160.0); // 20 cols at 8px/col logical cell
        let surface = MinWidthEvalSurface::Terminal {
            pixel_calc: &ctx,
            char_width_px: 8.0,
        };

        // Pixel form ((20)) on TTY evaluates to 20 columns (matching GNU oracle).
        let px_tty = ActiveMinWidthRun {
            spec: make_spec(Value::list(vec![Value::fixnum(20)])),
            start_x_offset_px: 0.0,
        };
        assert_eq!(
            px_tty.resolve_stretch(surface, 8.0, 320.0, DisplayRowLineWrap::WindowWrap),
            MinWidthStretchDecision::Emit { width_px: 152.0 } // 19 cols * 8 px
        );

        // Truncate exceeding 20 cols -> suppressed.
        let wide_tty = ActiveMinWidthRun {
            spec: make_spec(Value::fixnum(30)),
            start_x_offset_px: 0.0,
        };
        assert_eq!(
            wide_tty.resolve_stretch(surface, 8.0, 160.0, DisplayRowLineWrap::Truncate),
            MinWidthStretchDecision::None
        );

        // Wrap exceeding 20 cols -> clamped to exact 19 remaining cols (152 px).
        assert_eq!(
            wide_tty.resolve_stretch(surface, 8.0, 160.0, DisplayRowLineWrap::WindowWrap),
            MinWidthStretchDecision::Emit { width_px: 152.0 }
        );
    }
}
