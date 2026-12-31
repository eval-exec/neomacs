//! Shared typed-stop display iterator for offscreen measurement and line walks
//! (GNU `src/xdisp.c`: `handle_stop`, `start_display`, `move_it_to`,
//! `window_text_pixel_size`, `Fline_pixel_height`).
//!
//! Instead of duplicating `fontification-functions`, `display` property,
//! overlay-string, `HANDLED_RECOMPUTE_PROPS`, and `invisible` stop handling
//! across every offscreen walker, [`DisplayStopIterator`] emits strongly-typed
//! [`DisplayStop`] items in GNU's `handle_stop` order and shares the driver
//! across `window-text-pixel-size`, `buffer-text-pixel-size`, and non-GUI
//! `line-pixel-height`.

use super::*;
use crate::emacs_core::display_when::DisplayWhenContextExt;
use neovm_value::emacs_char::EmacsChar;

/// GNU `forward_to_next_line_start` (`src/xdisp.c:7668`): maximum number of
/// hidden buffer display elements scanned after line truncation before
/// shortcutting directly to the line-ending newline when no `display`
/// property or overlay lies ahead.
const MAX_NEWLINE_DISTANCE: usize = 500;

/// State machine for GNU `forward_to_next_line_start` (`src/xdisp.c:7693-7770`)
/// after a truncated screen line reaches its right edge.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum TruncatedTailScan {
    /// Row has not reached the truncation edge.
    #[default]
    NotTruncated,
    /// Counting hidden buffer elements past the truncation edge up to
    /// [`MAX_NEWLINE_DISTANCE`] before testing the newline shortcut once.
    Counting(usize),
    /// Shortcut declined because a `display` property or overlay lay ahead on
    /// the line; scan straight through to the newline without re-testing.
    ScanToNewline,
}

/// Which GNU entry point is driving the shared display-stop walk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DisplayStopMode {
    /// GNU `window_text_pixel_size` / `Fbuffer_text_pixel_size`
    /// (`src/xdisp.c:11724-12180`): optionally trims trailing blank lines
    /// (`TO = t`) and treats a newline at `FROM` as starting on the next line.
    WindowTextMeasure { apply_trim: bool },
    /// GNU `Fline_pixel_height` (`src/xdisp.c:1545-1578`): rewinds from `PT`
    /// to the start of `PT`'s screen line and walks only that single display
    /// line, without advancing past a newline at `PT`.
    ScreenLineHeight,
}

/// Typed parameters for a single offscreen display-iterator walk.
#[derive(Clone, Copy, Debug)]
pub(super) struct DisplayWalkRequest {
    pub(super) frame: FrameId,
    pub(super) window: crate::window::WindowId,
    pub(super) buffer_id: BufferId,
    pub(super) range: MeasuredRange,
    pub(super) mode: DisplayStopMode,
    pub(super) cell: TextCellPixels,
    pub(super) edge: Option<RowEdge>,
    pub(super) rewind_edge: Option<RowEdge>,
    pub(super) explicit_x_limit: bool,
    pub(super) y_limit: Option<f32>,
}

/// One typed display-iterator stop produced in GNU `handle_stop` order
/// (`src/xdisp.c:4250-4790`).
pub(super) enum DisplayStop {
    /// A character inside a verified overlay-free, display-free, non-invisible
    /// interval.
    PlainChar {
        pos: usize,
        code: u32,
        multibyte: bool,
    },
    /// A TTY `(left-fringe ...)` / `(right-fringe ...)` spec that advances the
    /// iterator directly to `run_end` without pushing the replaced range
    /// (`src/xdisp.c:6387-6402`).
    TtyFringeDirect {
        pos: usize,
        run_end: usize,
        resolved: ResolvedDisplay,
    },
    /// A replacing `display` spec (text, space, image, slice, etc.).
    DisplayReplacement {
        resolved: ResolvedDisplay,
        at_origin_rewind: bool,
    },
    /// An elided `invisible` run starting at `pos`.
    InvisibleRun {
        pos: usize,
        invisibility: Invisibility,
    },
    /// A visible buffer character at a non-plain stop, carrying any active
    /// `(min-width ...)` display spec.
    BufferChar {
        code: u32,
        multibyte: bool,
        incoming_min_width:
            Option<neovm_eval::emacs_core::eval::data::display_spec::DisplayMinWidthSpec>,
    },
}

/// Stateful offscreen display-stop iterator mirroring GNU `struct it`'s
/// `handle_stop` pipeline (`fontified` -> `display` -> overlay strings +
/// `HANDLED_RECOMPUTE_PROPS` -> `invisible` -> buffer char).
pub(super) struct DisplayStopIterator {
    frame: FrameId,
    buffer_id: BufferId,
    mode: DisplayStopMode,
    range: MeasuredRange,
    origin_is_newline: bool,
    origin_not_after_buffer_newline: bool,
    to: AnchoredPositions<1>,
    fontification: MeasureFontification,
    prop_env: MeasurePropEnv,
    display_table: Option<neovm_value::chartab::DisplayTable>,
    extra_line_spacing: f32,
    scan: usize,
    end: usize,
    next_prop_check_byte: usize,
    skip_overlay_strings_at_byte: Option<usize>,
    /// State of the hidden-tail scan past a truncated row edge
    /// (`forward_to_next_line_start`, `src/xdisp.c:7693-7770`).
    truncated_tail: TruncatedTailScan,
}

impl DisplayStopIterator {
    /// Prepare the iterator inside an already-selected buffer context, running
    /// GNU's initial `start_display` fontification check at `FROM`.
    fn prepare(
        eval: &mut neovm_eval::emacs_core::eval::Context,
        request: DisplayWalkRequest,
    ) -> Result<Option<Self>, Flow> {
        let Some(buf) = eval.edit.buffers.get(request.buffer_id) else {
            return Ok(None);
        };
        let apply_trim = matches!(
            request.mode,
            DisplayStopMode::WindowTextMeasure { apply_trim: true }
        );
        // The GNU `TO == t` semantics measure through the line ending the last
        // non-empty line, not through trailing blank lines. GNU computes it
        // before `start_display`, so before any hook runs.
        let scan_end = if apply_trim {
            let mut bytes = Vec::new();
            buf.copy_emacs_byte_range_to(
                EmacsByteRange::new(request.range.from, request.range.to),
                &mut bytes,
            );
            let trimmed_len = trim_window_text_to_non_empty_line_end(&bytes).len();
            EmacsBytePos::new(request.range.from.get() + trimmed_len)
        } else {
            request.range.to
        };

        let (Some(starts), Some(to)) = (
            AnchoredPositions::capture(
                eval,
                request.buffer_id,
                [request.range.line_start, request.range.from],
            ),
            AnchoredPositions::capture(eval, request.buffer_id, [scan_end.max(request.range.from)]),
        ) else {
            return Ok(None);
        };

        let (fontification, visit) = MeasureFontification::begin(
            eval,
            request.window,
            request.buffer_id,
            request.range.from,
        )?;
        let range = match visit {
            StopVisit::Quiet => request.range,
            StopVisit::RanLisp => {
                let (Some([line_start, from]), Some([to_pos])) =
                    (starts.resolve(eval), to.resolve(eval))
                else {
                    return Ok(None);
                };
                MeasuredRange {
                    line_start,
                    from,
                    to: to_pos,
                    rewind: request.range.rewind,
                }
            }
        };
        let scan_end = match visit {
            StopVisit::Quiet => scan_end,
            StopVisit::RanLisp => range.to,
        };
        let mut prop_env = MeasurePropEnv::read(eval, request.buffer_id);
        // GNU `Fline_pixel_height` (`src/xdisp.c:1565-1569`) and
        // `window_text_pixel_size` (`src/xdisp.c:11812, 11867`) run
        // `start_display` (initial fontification at `FROM`/`PT`) BEFORE
        // `move_it_by_lines (&it, 0)` -> `back_to_previous_visible_line_start`.
        // Recomputing `line_start` here guarantees `current-buffer` is the
        // window's buffer and reflects any `invisible` or `display` properties
        // added or removed by that hook.
        let (range, scan_end) = if range.rewind == LineStartRewind::VisibleDisplayLine {
            let Some(from_anchor) =
                AnchoredPositions::capture(eval, request.buffer_id, [range.from])
            else {
                return Ok(None);
            };
            let (line_start, rewind_ran_lisp) = visible_display_line_start_byte(
                eval,
                request.frame,
                request.buffer_id,
                range.from,
                &mut prop_env,
            )?;
            let (from, to_pos, scan_end) = if rewind_ran_lisp {
                let (Some([moved_from]), Some([moved_to])) =
                    (from_anchor.resolve(eval), to.resolve(eval))
                else {
                    return Ok(None);
                };
                (moved_from, moved_to, moved_to)
            } else {
                (range.from, range.to, scan_end)
            };
            (
                MeasuredRange {
                    line_start,
                    from,
                    to: to_pos,
                    rewind: LineStartRewind::None,
                },
                scan_end,
            )
        } else {
            (range, scan_end)
        };
        let Some(buf) = eval.edit.buffers.get(request.buffer_id) else {
            return Ok(None);
        };
        // GNU's `FETCH_BYTE (start_bpos) == '\n'` applies to
        // `window_text_pixel_size`, not `Fline_pixel_height`, where a newline
        // at point closes the current screen line.
        let origin_is_newline = matches!(request.mode, DisplayStopMode::WindowTextMeasure { .. })
            && buf.emacs_byte_at_pos(range.from) == Some(b'\n');
        let accessible_start = buf.accessible_emacs_byte_region().start();
        let origin_not_after_buffer_newline = range.from <= accessible_start
            || buf.emacs_byte_at_pos(EmacsBytePos::new(range.from.get() - 1)) != Some(b'\n');
        let spacing_base = request.cell.height.max(1.0);
        let spacing_value = eval
            .edit
            .buffers
            .get(request.buffer_id)
            .and_then(|buf| buf.buffer_local_value("line-spacing"))
            .unwrap_or(Value::NIL);
        let extra_line_spacing = extra_line_spacing_px(&spacing_value, spacing_base);
        let display_table = active_window_display_table(eval, request.window, request.buffer_id);

        let scan = range.line_start.get().min(range.from.get());
        let end = scan_end.get().max(range.from.get());
        let next_prop_check_byte = eval
            .edit
            .buffers
            .get(request.buffer_id)
            .filter(|buf| prop_env.buffer_has_no_display_or_invis(buf))
            .map_or(0usize, |_| end);

        Ok(Some(Self {
            frame: request.frame,
            buffer_id: request.buffer_id,
            mode: request.mode,
            range,
            origin_is_newline,
            origin_not_after_buffer_newline,
            to,
            fontification,
            prop_env,
            display_table,
            extra_line_spacing,
            scan,
            end,
            next_prop_check_byte,
            skip_overlay_strings_at_byte: None,
            truncated_tail: TruncatedTailScan::NotTruncated,
        }))
    }

    /// Whether the current walk has reached its stop boundary.
    ///
    /// - `WindowTextMeasure`: stops when `y_limit` lands strictly inside a row.
    /// - `ScreenLineHeight`: stops as soon as point's screen line ends
    ///   (`state.crossed_display_line`), matching GNU `Fline_pixel_height`
    ///   (`line_bottom_y`, `src/xdisp.c:1569-1572`).
    #[inline]
    fn walk_stopped(&self, state: &ScanState, from_rewind: FromRewindState) -> bool {
        if from_rewind != FromRewindState::None {
            return false;
        }
        match self.mode {
            DisplayStopMode::WindowTextMeasure { .. } => state.y_limit_reached(),
            DisplayStopMode::ScreenLineHeight => {
                state.crossed_display_line || state.y_limit_reached()
            }
        }
    }

    /// GNU `forward_to_next_line_start` (`src/xdisp.c:7707-7749`): once
    /// `MAX_NEWLINE_DISTANCE` hidden elements after truncation have been
    /// walked, skip straight to the line-ending newline if no `display`
    /// property or overlay lies ahead on this line.
    fn can_skip_truncated_tail_to_newline(
        &self,
        eval: &neovm_eval::emacs_core::eval::Context,
    ) -> bool {
        use neovm_value::value::text_props::PropertyNamePresence::DefinitelyAbsent;

        if self.prop_env.has_default_display || self.prop_env.has_display_alias {
            return false;
        }
        let Some(buf) = eval.edit.buffers.get(self.buffer_id) else {
            return true;
        };
        let scan_pos = EmacsBytePos::new(self.scan);
        let accessible_end = buf.accessible_emacs_byte_region().end();
        if !buf.overlays().is_empty()
            && (buf
                .overlays()
                .iter_overlays_at_emacs_byte_pos(scan_pos)
                .next()
                .is_some()
                || buf
                    .overlays()
                    .next_boundary_after_emacs_byte_pos(scan_pos)
                    .is_some_and(|boundary| boundary < accessible_end))
        {
            return false;
        }
        if buf.text_props_property_name_presence(self.prop_env.display_sym) == DefinitelyAbsent
            && buf.text_props_property_name_presence(self.prop_env.category_sym) == DefinitelyAbsent
        {
            return true;
        }
        // Locate the next raw newline byte (GNU `find_newline_no_quit`).
        let mut limit_byte = self.scan;
        while limit_byte < self.end {
            if buf.emacs_byte_at_pos(EmacsBytePos::new(limit_byte)) == Some(b'\n') {
                break;
            }
            limit_byte += 1;
        }
        let mut char_pos = buf.emacs_byte_pos_to_char_pos_clamped(scan_pos);
        let limit_char = buf.emacs_byte_pos_to_char_pos_clamped(EmacsBytePos::new(limit_byte));
        while char_pos < limit_char {
            let next_char = buf.with_interval_plist_run_at_char_pos(char_pos, |plist, _, end| {
                let Some(pl) = plist else {
                    return Some(end);
                };
                for (key, val) in pl.entries() {
                    let Some(val) = val else {
                        break;
                    };
                    if eq_value(&key, &self.prop_env.category_sym) {
                        return None;
                    }
                    if eq_value(&key, &self.prop_env.display_sym) && !val.is_nil() {
                        return None;
                    }
                }
                Some(end)
            });
            let Some(next_char) = next_char else {
                return false;
            };
            if next_char <= char_pos {
                return false;
            }
            char_pos = next_char;
        }
        true
    }

    /// Advance the iterator by one typed stop, or return `Ok(None)` when the
    /// walk reaches `end` or its vertical stop boundary.
    fn next_stop(
        &mut self,
        eval: &mut neovm_eval::emacs_core::eval::Context,
        state: &mut ScanState,
        from_rewind: &mut FromRewindState,
    ) -> Result<Option<DisplayStop>, Flow> {
        if self.scan >= self.end {
            return Ok(None);
        }
        if self.walk_stopped(state, *from_rewind) {
            return Ok(None);
        }
        if self.mode == DisplayStopMode::ScreenLineHeight
            && *from_rewind == FromRewindState::None
            && state.line_at_limit()
        {
            match self.truncated_tail {
                TruncatedTailScan::NotTruncated => {
                    self.truncated_tail = TruncatedTailScan::Counting(1);
                }
                TruncatedTailScan::Counting(count) if count < MAX_NEWLINE_DISTANCE => {
                    self.truncated_tail = TruncatedTailScan::Counting(count + 1);
                }
                TruncatedTailScan::Counting(_) => {
                    if self.can_skip_truncated_tail_to_newline(eval) {
                        state.crossed_display_line = true;
                        return Ok(None);
                    }
                    self.truncated_tail = TruncatedTailScan::ScanToNewline;
                }
                TruncatedTailScan::ScanToNewline => {}
            }
        } else {
            self.truncated_tail = TruncatedTailScan::NotTruncated;
        }

        // GNU handles `fontified` first at a stop, so the properties read
        // below are the ones the hook left.
        if self.fontification.is_due(EmacsBytePos::new(self.scan)) {
            let here = EmacsBytePos::new(self.scan);
            let Some(anchor) = AnchoredPositions::capture(eval, self.buffer_id, [here]) else {
                return Ok(None);
            };
            match self.fontification.visit(eval, here)? {
                StopVisit::Quiet => {}
                StopVisit::RanLisp => {
                    let (Some([moved]), Some([moved_end])) =
                        (anchor.resolve(eval), self.to.resolve(eval))
                    else {
                        return Ok(None);
                    };
                    self.scan = moved.get();
                    self.end = moved_end.get();
                    self.prop_env.refresh(eval, self.buffer_id);
                    self.next_prop_check_byte = 0;
                    if self.scan >= self.end {
                        return Ok(None);
                    }
                }
            }
        }

        if self.scan > self.range.from.get() {
            if *from_rewind != FromRewindState::None {
                state.reset_after_from_rewind(true);
                *from_rewind = FromRewindState::None;
            } else if state.before_origin() {
                state.reach_origin();
            }
        }

        // Fast path when `scan` lies inside a verified plain interval of an
        // overlay-free buffer.
        if *from_rewind == FromRewindState::None && self.scan < self.next_prop_check_byte {
            return Ok(self.take_plain_char(eval));
        }

        // Advance `next_prop_check_byte` across the whole buffer or current
        // interval when the buffer is overlay-free and `textget` is proven
        // plain for `display` and active `invisible`.
        if *from_rewind == FromRewindState::None
            && let Some(buf) = eval.edit.buffers.get(self.buffer_id)
            && buf.overlays().is_empty()
        {
            let run_end_byte = if self.prop_env.buffer_has_no_display_or_invis(buf) {
                self.end
            } else {
                let charpos0 = buf.emacs_byte_pos_to_char_pos_clamped(EmacsBytePos::new(self.scan));
                let plain_end =
                    buf.with_interval_plist_run_at_char_pos(charpos0, |plist, _, end| {
                        self.prop_env
                            .plist_has_no_display_or_invis(plist)
                            .then_some(end)
                    });
                if let Some(end) = plain_end {
                    buf.char_pos_to_emacs_byte_pos_clamped(end).get()
                } else {
                    0
                }
            };
            if run_end_byte > self.scan {
                self.next_prop_check_byte = run_end_byte;
                return Ok(self.take_plain_char(eval));
            }
        }

        let pos = self.scan;
        let at_origin_rewind = pos == self.range.from.get() && self.origin_not_after_buffer_newline;
        let midline_prefix = self.range.from > self.range.line_start;

        if state.before_origin()
            && pos == self.range.from.get()
            && (!at_origin_rewind || !midline_prefix)
        {
            state.reach_origin();
        }

        // GNU `handle_stop` (`src/xdisp.c:4250-4293`) runs `handle_display_prop`
        // before loading overlay strings (`get_overlay_strings_1`), then
        // recomputes `display` on `HANDLED_RECOMPUTE_PROPS` if an overlay string
        // ran Lisp.
        let (mut display_run, display_ran_lisp) = display_element_run(
            eval,
            self.frame,
            self.buffer_id,
            pos,
            &mut self.prop_env,
            self.end,
        )?;
        if display_ran_lisp {
            self.next_prop_check_byte = 0;
        }

        if let DisplayRunResolution::Replaced(resolved, run_end) = display_run
            && run_end > pos
            && resolved.tty_fringe_direct_advance
        {
            let run_end = run_end.min(self.end);
            self.scan = run_end;
            return Ok(Some(DisplayStop::TtyFringeDirect {
                pos,
                run_end,
                resolved,
            }));
        }

        let ov_ran_lisp = if self.skip_overlay_strings_at_byte == Some(pos) {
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
                    .get(self.buffer_id)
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
                self.frame,
                self.buffer_id,
                pos,
                &mut self.prop_env,
                at_origin_rewind,
                from_rewind,
                state,
            );
            if let Some(scope) = text_root_scope {
                eval.restore_specpdl_roots(scope);
            }
            ov_res?
        };
        if ov_ran_lisp {
            self.next_prop_check_byte = 0;
        }
        if self.walk_stopped(state, *from_rewind) {
            return Ok(None);
        }

        if state.before_origin()
            && pos == self.range.from.get()
            && *from_rewind == FromRewindState::None
        {
            state.reach_origin();
        }

        // Mirror GNU `HANDLED_RECOMPUTE_PROPS` (`src/xdisp.c:4291`).
        if ov_ran_lisp {
            let (recomputed, recomputed_ran_lisp) = display_element_run(
                eval,
                self.frame,
                self.buffer_id,
                pos,
                &mut self.prop_env,
                self.end,
            )?;
            if recomputed_ran_lisp {
                self.next_prop_check_byte = 0;
            }
            display_run = recomputed;
        }

        let incoming_min_width = match display_run {
            DisplayRunResolution::Replaced(resolved, run_end) if run_end > pos => {
                let run_end = run_end.min(self.end);
                self.scan = run_end;
                return Ok(Some(DisplayStop::DisplayReplacement {
                    resolved,
                    at_origin_rewind,
                }));
            }
            DisplayRunResolution::MinWidth(spec) => Some(spec),
            DisplayRunResolution::None | DisplayRunResolution::Replaced(..) => None,
        };

        let invisible_run = if !self.prop_env.invis_active() {
            None
        } else {
            eval.edit.buffers.get(self.buffer_id).and_then(|buf| {
                invisible_measure_run(
                    eval,
                    buf,
                    pos,
                    &self.prop_env.invisible_sym,
                    self.prop_env.invis_spec,
                    self.end,
                )
            })
        };
        if let Some((invisibility, run_end)) = invisible_run
            && run_end > pos
        {
            self.scan = run_end;
            return Ok(Some(DisplayStop::InvisibleRun { pos, invisibility }));
        }

        let Some((code, multibyte, char_len)) = self.decode_char_at(eval, pos) else {
            return Ok(None);
        };
        self.scan = pos + char_len;
        Ok(Some(DisplayStop::BufferChar {
            code,
            multibyte,
            incoming_min_width,
        }))
    }

    fn take_plain_char(
        &mut self,
        eval: &neovm_eval::emacs_core::eval::Context,
    ) -> Option<DisplayStop> {
        let pos = self.scan;
        let (code, multibyte, char_len) = self.decode_char_at(eval, pos)?;
        self.scan = pos + char_len;
        Some(DisplayStop::PlainChar {
            pos,
            code,
            multibyte,
        })
    }

    fn decode_char_at(
        &self,
        eval: &neovm_eval::emacs_core::eval::Context,
        pos: usize,
    ) -> Option<(u32, bool, usize)> {
        let buf = eval.edit.buffers.get(self.buffer_id)?;
        let scan_pos = EmacsBytePos::new(pos);
        let multibyte = buf.get_multibyte();
        let code = buf
            .char_after_emacs_byte_pos(scan_pos)
            .map(EmacsChar::code)?;
        let char_len = buf
            .char_after_emacs_byte_len(scan_pos)
            .map(|len| len.get().max(1))
            .unwrap_or(1);
        Some((code, multibyte, char_len))
    }

    /// Process GNU's end-of-walk stop (trailing fontification at `TO`,
    /// overlay strings anchored at `end`, and `WalkEnd::BufferEnd`).
    fn finish(
        mut self,
        eval: &mut neovm_eval::emacs_core::eval::Context,
        mut state: ScanState,
        from_rewind: &mut FromRewindState,
    ) -> Result<RegionTextMetrics, Flow> {
        let stopped = self.walk_stopped(&state, *from_rewind);
        if !stopped
            && self.fontification.is_due(EmacsBytePos::new(self.end))
            && self
                .fontification
                .visit(eval, EmacsBytePos::new(self.end))?
                == StopVisit::RanLisp
        {
            let Some([moved]) = self.to.resolve(eval) else {
                return Ok(RegionTextMetrics::EMPTY);
            };
            self.end = moved.get();
            self.prop_env.refresh(eval, self.buffer_id);
        }
        if !stopped && self.skip_overlay_strings_at_byte != Some(self.end) {
            let at_end_origin_rewind =
                self.end == self.range.from.get() && self.origin_not_after_buffer_newline;
            if at_end_origin_rewind
                && state.before_origin()
                && self.range.from == self.range.line_start
            {
                state.reach_origin();
            }
            process_overlay_strings_at(
                eval,
                self.frame,
                self.buffer_id,
                self.end,
                &mut self.prop_env,
                at_end_origin_rewind,
                from_rewind,
                &mut state,
            )?;
        }

        if *from_rewind != FromRewindState::None {
            state.reset_after_from_rewind(true);
        } else if state.before_origin() {
            state.reach_origin();
            if !self.origin_is_newline
                && state
                    .wrapping_edge()
                    .is_some_and(|edge| state.line_width() >= edge)
            {
                state.crossed_display_line = true;
            }
        }

        if self.to.last_is_past_buffer_end(eval) {
            state.walk_end = WalkEnd::BufferEnd;
        }
        Ok(state.finish())
    }
}

/// Drive [`DisplayStopIterator`] across `request` and accumulate
/// [`RegionTextMetrics`].
pub(super) fn walk_display_region(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    request: DisplayWalkRequest,
) -> Result<RegionTextMetrics, Flow> {
    if eval.edit.buffers.get(request.buffer_id).is_none() {
        return Ok(RegionTextMetrics::EMPTY);
    }

    eval.with_display_buffer_current(
        request.buffer_id,
        |eval| -> Result<RegionTextMetrics, Flow> {
            let Some(mut iter) = DisplayStopIterator::prepare(eval, request)? else {
                return Ok(RegionTextMetrics::EMPTY);
            };

            // Mirror GNU `init_iterator`: `it->dp` is resolved once at iterator
            // setup and rooted on `specpdl` so Lisp called during the walk cannot
            // collect it under us.
            let display_table_root_scope = iter.display_table.map(|dt| {
                let scope = eval.save_specpdl_roots();
                let val = dt.value();
                if val.is_heap_object() {
                    eval.push_specpdl_root(val);
                }
                scope
            });

            let scan_outcome = (|| -> Result<RegionTextMetrics, Flow> {
                let mut state = ScanState::new(
                    request.cell,
                    iter.display_table,
                    request.edge,
                    request.rewind_edge,
                    request.explicit_x_limit,
                    request.y_limit,
                    iter.range.from,
                    iter.origin_is_newline,
                    iter.extra_line_spacing,
                );
                let mut from_rewind = FromRewindState::None;

                while let Some(stop) = iter.next_stop(eval, &mut state, &mut from_rewind)? {
                    match stop {
                        DisplayStop::PlainChar {
                            pos,
                            code,
                            multibyte,
                        } => {
                            if state.before_origin() && pos >= iter.range.from.get() {
                                state.reach_origin();
                            }
                            if state.has_active_min_width() {
                                state.flush_min_width(eval, request.frame);
                            }
                            state.push_char(code, multibyte);
                        }
                        DisplayStop::TtyFringeDirect {
                            pos,
                            run_end,
                            resolved,
                        } => {
                            state.flush_min_width(eval, request.frame);
                            if resolved.element == DisplayElement::Consumed {
                                state.last_code = None;
                                continue;
                            }
                            if state.before_origin() && pos >= iter.range.from.get() {
                                state.reach_origin();
                            }
                            let at_origin_rewind = pos == iter.range.from.get()
                                && iter.origin_not_after_buffer_newline;
                            if iter.skip_overlay_strings_at_byte != Some(run_end) {
                                if process_overlay_strings_at(
                                    eval,
                                    request.frame,
                                    request.buffer_id,
                                    run_end,
                                    &mut iter.prop_env,
                                    at_origin_rewind,
                                    &mut from_rewind,
                                    &mut state,
                                )? {
                                    iter.next_prop_check_byte = 0;
                                }
                                iter.skip_overlay_strings_at_byte = Some(run_end);
                                if iter.walk_stopped(&state, from_rewind) {
                                    break;
                                }
                            }
                            state.push_display_element(
                                eval,
                                request.frame,
                                request.buffer_id,
                                resolved.element,
                                &iter.prop_env,
                            );
                        }
                        DisplayStop::DisplayReplacement {
                            resolved,
                            at_origin_rewind,
                        } => {
                            state.flush_min_width(eval, request.frame);
                            if at_origin_rewind {
                                let is_text = matches!(resolved.element, DisplayElement::Text(_));
                                if is_text {
                                    state.start_rewind_probe();
                                }
                                let breaks_before = state.rewind_break_count();
                                state.push_display_element(
                                    eval,
                                    request.frame,
                                    request.buffer_id,
                                    resolved.element,
                                    &iter.prop_env,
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
                                    request.frame,
                                    request.buffer_id,
                                    resolved.element,
                                    &iter.prop_env,
                                );
                            }
                        }
                        DisplayStop::InvisibleRun { pos, invisibility } => {
                            if from_rewind == FromRewindState::None {
                                if state.before_origin() && pos >= iter.range.from.get() {
                                    state.reach_origin();
                                }
                                if invisibility.shows_ellipsis() {
                                    state.push_ellipsis();
                                }
                            }
                            state.last_code = None;
                        }
                        DisplayStop::BufferChar {
                            code,
                            multibyte,
                            incoming_min_width,
                        } => {
                            if from_rewind == FromRewindState::MidOverlayString {
                                state.reset_after_from_rewind(true);
                                from_rewind = FromRewindState::None;
                            }
                            state.transition_min_width(eval, request.frame, incoming_min_width);
                            state.push_char(code, multibyte);
                        }
                    }
                }

                iter.finish(eval, state, &mut from_rewind)
            })();

            if let Some(scope) = display_table_root_scope {
                eval.restore_specpdl_roots(scope);
            }
            scan_outcome
        },
    )?
}

/// Find the start of an active `composition` text-property span covering both
/// `nl_pos` and `pos` (GNU `find_composition (IT_CHARPOS (*it), -1, &beg, ...)`,
/// `src/xdisp.c:7846-7848`).
fn composition_span_start_covering_newline(
    buf: &neovm_edit::buffer::Buffer,
    pos: EmacsBytePos,
    nl_pos: EmacsBytePos,
    begin: EmacsBytePos,
) -> Option<EmacsBytePos> {
    use neovm_value::value::text_props::PropertyNamePresence::DefinitelyAbsent;

    let composition_sym = Value::symbol("composition");
    if buf.text_props_property_name_presence(composition_sym) == DefinitelyAbsent {
        return None;
    }
    let accessible_end = buf.accessible_emacs_byte_region().end();
    if pos >= accessible_end {
        return None;
    }
    let prop_at = |byte_pos: EmacsBytePos| -> Option<Value> {
        let char_pos = buf.emacs_byte_pos_to_char_pos_clamped(byte_pos);
        buf.with_interval_plist_run_at_char_pos(char_pos, |plist, _, _| {
            let pl = plist?;
            for (key, val) in pl.entries() {
                let val = val?;
                if eq_value(&key, &composition_sym) && !val.is_nil() {
                    return Some(val);
                }
            }
            None
        })
    };
    let at_pos = prop_at(pos)?;
    let at_nl = prop_at(nl_pos)?;
    if !eq_value(&at_pos, &at_nl) {
        return None;
    }
    let start = buf
        .text_props_previous_single_change_before_emacs_byte_pos(nl_pos, composition_sym)
        .unwrap_or(begin)
        .max(begin);
    Some(start.min(nl_pos))
}

/// Start byte of the winning `display` overlay or contiguous text-property
/// run covering `nl_pos`, matching GNU `OVERLAY_START (overlay)` vs
/// `get_property_and_range (pos, Qdisplay, ...)` (`src/xdisp.c:7859-7864`).
fn display_property_span_start_at_byte(
    eval: &neovm_eval::emacs_core::eval::Context,
    buf: &neovm_edit::buffer::Buffer,
    nl_pos: EmacsBytePos,
    display_sym: Value,
) -> Option<EmacsBytePos> {
    if let Some((_, ov)) = neovm_edit::emacs_core::textprop::buffer_overlay_property_at_byte_pos(
        eval.variables(),
        &eval.edit.buffers,
        buf,
        nl_pos.get(),
        display_sym,
        None,
    ) {
        return buf.overlays().overlay_start_emacs_byte_pos(ov);
    }
    buf.text_props_previous_single_change_before_emacs_byte_pos(nl_pos, display_sym)
}

/// Rewind to the start of the visible screen line containing `from`,
/// stepping past consecutive invisible, composed, and `display`-replaced
/// newlines just like GNU `back_to_previous_visible_line_start`
/// (`src/xdisp.c:7808-7878`).
///
/// Checking a `display` property on a preceding newline may evaluate Lisp
/// (such as a `(when ...)` spec), so this anchors progress across Lisp calls
/// and reports whether Lisp ran.
pub(super) fn visible_display_line_start_byte(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    frame: FrameId,
    buffer_id: BufferId,
    from: EmacsBytePos,
    prop_env: &mut MeasurePropEnv,
) -> Result<(EmacsBytePos, bool), Flow> {
    let mut ran_lisp = false;
    let mut pos = {
        let Some(buf) = eval.edit.buffers.get(buffer_id) else {
            return Ok((from, false));
        };
        display_line_start_byte(buf, from)
    };
    loop {
        let nl_byte = {
            let Some(buf) = eval.edit.buffers.get(buffer_id) else {
                return Ok((pos, ran_lisp));
            };
            let begin = buf.accessible_emacs_byte_region().start();
            if pos <= begin {
                return Ok((begin, ran_lisp));
            }
            let nl_byte = pos.get() - 1;
            let nl_pos = EmacsBytePos::new(nl_byte);
            if prop_env.invis_active()
                && invisible_measure_run(
                    eval,
                    buf,
                    nl_byte,
                    &prop_env.invisible_sym,
                    prop_env.invis_spec,
                    nl_byte + 1,
                )
                .is_some()
            {
                pos = display_line_start_byte(buf, nl_pos);
                continue;
            }
            if let Some(comp_start) =
                composition_span_start_covering_newline(buf, pos, nl_pos, begin)
            {
                pos = display_line_start_byte(buf, comp_start);
                continue;
            }
            if prop_env.buffer_has_no_display(buf) {
                return Ok((pos, ran_lisp));
            }
            nl_byte
        };

        let Some(anchor) =
            AnchoredPositions::capture(eval, buffer_id, [EmacsBytePos::new(nl_byte)])
        else {
            return Ok((pos, ran_lisp));
        };
        let (display_res, step_ran_lisp) =
            display_element_run(eval, frame, buffer_id, nl_byte, prop_env, nl_byte + 1)?;
        if step_ran_lisp {
            ran_lisp = true;
            prop_env.refresh(eval, buffer_id);
        }
        let DisplayRunResolution::Replaced(_, _) = display_res else {
            if step_ran_lisp
                && let Some([moved_nl]) = anchor.resolve(eval)
                && let Some(buf) = eval.edit.buffers.get(buffer_id)
            {
                let end = buf.accessible_emacs_byte_region().end();
                let after_nl = EmacsBytePos::new(moved_nl.get().saturating_add(1)).min(end);
                return Ok((display_line_start_byte(buf, after_nl), ran_lisp));
            }
            return Ok((pos, ran_lisp));
        };

        let Some([resolved_nl]) = anchor.resolve(eval) else {
            return Ok((pos, ran_lisp));
        };
        let Some(next_pos) = eval.edit.buffers.get(buffer_id).map(|buf| {
            let cur_begin = buf.accessible_emacs_byte_region().start();
            let nl_pos = resolved_nl.max(cur_begin);
            let beg = display_property_span_start_at_byte(eval, buf, nl_pos, prop_env.display_sym)
                .unwrap_or(nl_pos)
                .max(cur_begin);
            let step_target = beg.min(nl_pos);
            display_line_start_byte(buf, step_target)
        }) else {
            return Ok((pos, ran_lisp));
        };
        if next_pos >= pos {
            return Ok((pos, ran_lisp));
        }
        pos = next_pos;
    }
}

/// Walk the selected window's current screen line on a non-GUI (batch/TTY)
/// frame using [`DisplayStopIterator`], matching GNU `Fline_pixel_height`
/// (`src/xdisp.c:1545-1578`).
///
/// Running through the shared display iterator ensures `fontification-functions`
/// and `display` `(when ...)` specs execute at `PT` and across `PT`'s screen
/// line before returning `1`.
pub(super) fn walk_non_gui_line_pixel_height(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    frame: FrameId,
    window: crate::window::WindowId,
    buffer_id: BufferId,
) -> Result<i64, Flow> {
    let cell = eval
        .frame_manager()
        .get(frame)
        .map(|f| TextCellPixels::new(f.char_width, f.char_height, f.font_cell_ascent()))
        .unwrap_or_else(|| TextCellPixels::new(1.0, 1.0, 1.0));
    let line_wrap = window_line_wrap(eval, window, buffer_id);
    let body_edge = eval.frame_manager().get(frame).and_then(|f| {
        let win = f.find_window(window)?;
        window_body_row_edge(
            eval.frame_manager(),
            frame,
            win,
            true,
            f.char_width,
            line_wrap,
        )
    });
    let Some(range) = eval.edit.buffers.get(buffer_id).map(|buf| {
        let from = buf.point_emacs_byte_pos();
        let to = buf.accessible_emacs_byte_region().end();
        MeasuredRange {
            line_start: from,
            from,
            to,
            rewind: LineStartRewind::VisibleDisplayLine,
        }
    }) else {
        return Ok(1);
    };

    let _ = walk_display_region(
        eval,
        DisplayWalkRequest {
            frame,
            window,
            buffer_id,
            range,
            mode: DisplayStopMode::ScreenLineHeight,
            cell,
            edge: body_edge,
            rewind_edge: body_edge,
            explicit_x_limit: false,
            y_limit: None,
        },
    )?;
    Ok(1)
}
