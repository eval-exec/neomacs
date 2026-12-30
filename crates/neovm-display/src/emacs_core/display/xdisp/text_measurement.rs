//! Displayed text extents through the canonical offscreen row producer.
use super::*;
use crate::emacs_core::display_when::DisplayWhenContextExt;
use crate::window::display::WindowDisplayContextExt;
use crate::window::{WindowDisplaySnapshot, WindowLayoutQueryOutcome, WindowLayoutQueryScope};

/// Named measurement inputs prevent mixing source bounds and fallback units.
#[derive(Clone, Copy)]
pub(super) struct TextMeasurement {
    pub frame: FrameId,
    pub window: crate::window::WindowId,
    pub buffer: BufferId,
    pub range: MeasuredRange,
    pub trim: bool,
    pub cell: TextCellPixels,
    pub edge: Option<RowEdge>,
    pub rewind_edge: Option<RowEdge>,
    pub explicit_x_limit: bool,
    pub(crate) y_limit: Option<f32>,
}

impl TextMeasurement {
    fn fallback(
        self,
        eval: &mut neovm_eval::emacs_core::eval::Context,
    ) -> Result<RegionTextMetrics, Flow> {
        // GNU initializes this iterator under the measured buffer's remapped
        // default face. Keep the canonical frame cell when no remap is active.
        let cell = eval
            .with_display_buffer_current(self.buffer, |eval| {
                super::super::font::resolve_current_buffer_remapped_default_face_font(
                    eval, self.frame,
                )
            })??
            .map_or(self.cell, |font| {
                TextCellPixels::new(
                    font.font.char_width(),
                    font.font.line_height(),
                    font.font.metrics.ascent as f32,
                )
            });
        region_text_metrics_with_display(
            eval,
            self.frame,
            self.window,
            self.buffer,
            self.range,
            self.trim,
            cell,
            self.edge,
            self.rewind_edge,
            self.explicit_x_limit,
            self.y_limit,
        )
    }

    /// Only an absent frontend permits the startup/batch cell approximation.
    pub(super) fn measure(
        mut self,
        eval: &mut neovm_eval::emacs_core::eval::Context,
    ) -> Result<RegionTextMetrics, Flow> {
        if self.y_limit == Some(0.0) {
            return Ok(RegionTextMetrics::EMPTY);
        }
        if matches!(
            eval.window_layout_query_adapter(),
            neovm_eval::emacs_core::eval::data::window_layout_query::WindowLayoutQueryAdapter::Unavailable
        ) {
            return self.fallback(eval);
        }
        if self.range.rewind == LineStartRewind::VisibleDisplayLine {
            let resolved_range = eval.with_display_buffer_current(
                self.buffer,
                |eval| -> Result<Option<MeasuredRange>, Flow> {
                    // GNU fixes the `TO = t` trimmed endpoint before
                    // `start_display` runs `fontification-functions`
                    // (`src/xdisp.c:11780-11812`), matching `DisplayStopIterator::prepare`.
                    let initial_to = if self.trim {
                        let Some(buf) = eval.edit.buffers.get(self.buffer) else {
                            return Ok(None);
                        };
                        let mut bytes = Vec::new();
                        buf.copy_emacs_byte_range_to(
                            EmacsByteRange::new(self.range.from, self.range.to),
                            &mut bytes,
                        );
                        let trimmed_len = trim_window_text_to_non_empty_line_end(&bytes).len();
                        EmacsBytePos::new(self.range.from.get() + trimmed_len)
                    } else {
                        self.range.to
                    };
                    let Some(anchors) = AnchoredPositions::capture(
                        eval,
                        self.buffer,
                        [self.range.from, initial_to.max(self.range.from)],
                    ) else {
                        return Ok(None);
                    };
                    // GNU `window_text_pixel_size` (`src/xdisp.c:11812, 11867`)
                    // runs `start_display` fontification at `FROM` BEFORE
                    // `move_it_by_lines (&it, 0)` -> `back_to_previous_visible_line_start`.
                    let (_, fontify_visit) = MeasureFontification::begin(
                        eval,
                        self.window,
                        self.buffer,
                        self.range.from,
                    )?;
                    let (from_after_fontify, to_after_fontify) = match fontify_visit {
                        StopVisit::Quiet => (self.range.from, initial_to),
                        StopVisit::RanLisp => {
                            let Some([moved_from, moved_to]) = anchors.resolve(eval) else {
                                return Ok(None);
                            };
                            (moved_from, moved_to)
                        }
                    };
                    let mut prop_env = MeasurePropEnv::read(eval, self.buffer);
                    let (line_start, ran_lisp) = display_iterator::visible_display_line_start_byte(
                        eval,
                        self.frame,
                        self.buffer,
                        from_after_fontify,
                        &mut prop_env,
                    )?;
                    let (from, to) = if ran_lisp {
                        let Some([moved_from, moved_to]) = anchors.resolve(eval) else {
                            return Ok(None);
                        };
                        (moved_from, moved_to)
                    } else {
                        (from_after_fontify, to_after_fontify)
                    };
                    Ok(Some(MeasuredRange {
                        line_start,
                        from,
                        to,
                        rewind: LineStartRewind::None,
                    }))
                },
            )??;
            let Some(resolved_range) = resolved_range else {
                return Ok(RegionTextMetrics::EMPTY);
            };
            self.range = resolved_range;
            self.trim = false;
        }
        let Self {
            frame,
            window,
            buffer,
            range,
            trim,
            cell,
            edge,
            rewind_edge,
            explicit_x_limit,
            y_limit,
            ..
        } = self;
        let source = eval
            .edit
            .buffers
            .get(buffer)
            .expect("resolved measurement buffer");
        let end_byte = if trim {
            let mut bytes = Vec::new();
            source.copy_emacs_byte_range_to(EmacsByteRange::new(range.from, range.to), &mut bytes);
            EmacsBytePos::new(
                range.from.get() + trim_window_text_to_non_empty_line_end(&bytes).len(),
            )
        } else {
            range.to
        };
        let start = source.emacs_byte_pos_to_lisp_char_pos(range.line_start);
        let from = source.emacs_byte_pos_to_lisp_char_pos(range.from);
        let end = source.emacs_byte_pos_to_lisp_char_pos(end_byte);
        // GNU `window_text_pixel_size` returns `(0 . 0)` when FROM == TO at the
        // first position of the display line and the iterator produces no
        // glyph, so `max_ascent` and `max_descent` stay 0 (`src/xdisp.c:12005`;
        // both are cleared at each row break, `src/xdisp.c:11206`, and again
        // when a line starts, `src/xdisp.c:3936`). An overlay before-string or
        // after-string anchored at that position is still produced. On the
        // attested 31.1 tty an empty buffer with before-string "AB\nCD" is
        // `(0 . 1)` and "XX" is `(2 . 1)`; "AB\n" stays `(0 . 0)` because the
        // row after the newline has no glyph. The same strings as after-strings
        // match. A buffer character is not required.
        let overlay_glyphs_at_from = !source.overlays().is_empty()
            && !collect_overlay_strings_at(source, range.from.get(), true).is_empty();
        if from == end && from == start && !overlay_glyphs_at_from {
            return Ok(RegionTextMetrics::EMPTY);
        }
        let measure_width = edge.map(|edge| edge.x.ceil().max(0.0) as usize);
        let rewind_width = rewind_edge.map(|edge| edge.x.ceil().max(0.0) as usize);

        // When explicit `X-LIMIT` differs from `body_edge` and overlay strings
        // anchor directly at `FROM`, delegate to `region_text_metrics_with_display`
        // so `RewindBreakProbe` handles single-pass `FROM`-rewind without
        // double-counting overlay strings across a split `TextExtent` walk.
        if edge != rewind_edge && overlay_glyphs_at_from {
            return self.fallback(eval);
        }

        let finalize = |rows: usize,
                        mut width: i64,
                        height: i64,
                        origin_x: i64,
                        origin_is_newline: bool,
                        crossed_display_line: bool| {
            // GNU clamps `x` to `max_x` (`if (!NILP (x_limit)) if (x > max_x) x = max_x`,
            // src/xdisp.c:11985-11990) BEFORE subtracting `start_x` (src/xdisp.c:12052).
            if explicit_x_limit && let Some(edge) = edge {
                width = width.min(edge.x.ceil() as i64);
            }
            if !crossed_display_line && rows <= 1 && !(origin_is_newline && end > from) {
                width -= origin_x;
            }
            let height = y_limit.map_or(height as f32, |limit| (height as f32).min(limit));
            RegionTextMetrics {
                lines: rows,
                max_width: width as f32,
                height,
            }
        };

        // When `FROM` is mid-line and `measure_edge != rewind_edge`, mirror GNU
        // `window_text_pixel_size` (`src/xdisp.c:3507, 11867-11924`): rewind and
        // advance to `FROM` under `rewind_edge` (`body_edge`) first, then install
        // `measure_edge` (`X-LIMIT`) for `[FROM, TO)`.
        if from > start && edge != rewind_edge {
            let prefix_end =
                neovm_edit::buffer::LispCharPos1::new(from.as_i64().saturating_add(1)).min(end);
            let prefix = eval.query_window_layout_scope(
                frame,
                window,
                WindowLayoutQueryScope::TextExtent {
                    buffer,
                    start,
                    end: prefix_end,
                    width: rewind_width,
                    height: None,
                },
            )?;
            let Some(prefix_snapshot) = query_geometry(prefix)? else {
                return self.fallback(eval);
            };
            let origin = prefix_snapshot.point_for_buffer_pos(from);
            let origin_row = origin.as_ref().map_or(0, |point| point.row);
            let origin_x = origin.as_ref().map_or(0, |point| point.x);
            let origin_row_snapshot = prefix_snapshot
                .rows
                .iter()
                .find(|row| row.row == origin_row);
            let origin_row_height =
                origin_row_snapshot.map_or(cell.height.ceil().max(1.0) as i64, |row| row.height);
            let screen_line_start = origin_row_snapshot
                .and_then(|row| row.start_buffer_pos)
                .unwrap_or(start)
                .min(from);
            let source = eval.edit.buffers.get(buffer).ok_or_else(|| {
                signal(
                    "error",
                    vec![Value::string("Measurement buffer was deleted")],
                )
            })?;
            let origin_is_newline = source
                .char_code_after_emacs_byte_pos(source.lisp_pos_to_emacs_byte_pos(from))
                == Some('\n' as u32);

            // N1 / R3-1: Mirror GNU `src/xdisp.c:11920` (`if (FETCH_BYTE (start_bpos) == '\n')
            // it.current_x = 0`): when `FROM` is a plain (or non-replacing) newline,
            // advance past `\n` to `from + 1` instead of re-wrapping the prefix under
            // `measure_width`; when `FROM` carries a replacing `display` property
            // (e.g. a display string or `(space ...)`), keep `FROM` in the walk
            // starting at `x = 0` so the replacement is measured under `measure_width`.
            if origin_is_newline {
                if from >= end {
                    return Ok(finalize(1, 0, origin_row_height, origin_x, false, false));
                }
                let replaced_newline =
                    origin_has_replacing_display(eval, frame, buffer, from, range.from.get());
                let (tail_start, mut rows, mut height) = if replaced_newline {
                    (from, 0usize, 0i64)
                } else {
                    let after_nl =
                        neovm_edit::buffer::LispCharPos1::new(from.as_i64().saturating_add(1));
                    if after_nl >= end {
                        return Ok(finalize(1, 0, origin_row_height, origin_x, true, true));
                    }
                    (after_nl, 1usize, origin_row_height)
                };
                let tail_query = eval.query_window_layout_scope(
                    frame,
                    window,
                    WindowLayoutQueryScope::TextExtent {
                        buffer,
                        start: tail_start,
                        end,
                        width: measure_width,
                        height: y_limit.and_then(|limit| {
                            std::num::NonZeroUsize::new(limit.ceil().max(1.0) as usize)
                        }),
                    },
                )?;
                let Some(tail_snapshot) = query_geometry(tail_query)? else {
                    return self.fallback(eval);
                };
                let source = eval.edit.buffers.get(buffer).ok_or_else(|| {
                    signal(
                        "error",
                        vec![Value::string("Measurement buffer was deleted")],
                    )
                })?;
                let mut width = 0i64;
                for row in &tail_snapshot.rows {
                    if row.start_buffer_pos == Some(end)
                        && end > tail_start
                        && source.char_before_emacs_byte_pos(source.lisp_pos_to_emacs_byte_pos(end))
                            == Some('\n')
                    {
                        break;
                    }
                    rows += 1;
                    height += row.height;
                    width = width.max(row.end_x);
                }
                let crossed = !replaced_newline || rows > 1;
                return Ok(finalize(
                    rows.max(1),
                    width,
                    height.max(origin_row_height),
                    origin_x,
                    true,
                    crossed,
                ));
            }

            if let Some(measure_edge) = edge
                && (origin_x as f32) >= measure_edge.x
            {
                if from >= end {
                    // N3: On a non-truncating window with `origin_x >= edge.x`,
                    // GNU `move_it_to` wraps past `last_visible_x` before stopping
                    // at `end == start`, clearing `start_x = 0` (`(4 . 1)`), while
                    // `truncate-lines = t` stays on row 0 (`(0 . 1)` / `(-1 . 1)`).
                    let crossed = !measure_edge.wrap.truncates();
                    return Ok(finalize(
                        1,
                        origin_x,
                        origin_row_height,
                        origin_x,
                        false,
                        crossed,
                    ));
                }
                if y_limit.is_some_and(|limit| limit < origin_row_height as f32) {
                    return Ok(RegionTextMetrics {
                        lines: 1,
                        max_width: 0.0,
                        height: y_limit.unwrap_or(0.0),
                    });
                }
                let tail_start = if measure_edge.wrap.truncates() {
                    let mut bytes = Vec::new();
                    source.copy_emacs_byte_range_to(
                        EmacsByteRange::new(range.from, end_byte),
                        &mut bytes,
                    );
                    match bytes.iter().position(|&b| b == b'\n') {
                        Some(offset) => {
                            let after_nl = EmacsBytePos::new(range.from.get() + offset + 1);
                            source.emacs_byte_pos_to_lisp_char_pos(after_nl)
                        }
                        None => {
                            return Ok(finalize(
                                1,
                                origin_x,
                                origin_row_height,
                                origin_x,
                                false,
                                false,
                            ));
                        }
                    }
                } else {
                    from
                };

                if tail_start >= end {
                    return Ok(finalize(
                        1,
                        origin_x,
                        origin_row_height,
                        origin_x,
                        false,
                        true,
                    ));
                }
                if let Some(limit) = y_limit
                    && limit <= origin_row_height as f32
                {
                    return Ok(finalize(
                        2,
                        origin_x,
                        origin_row_height,
                        origin_x,
                        false,
                        true,
                    ));
                }
                let remaining_height = y_limit.and_then(|limit| {
                    std::num::NonZeroUsize::new(
                        (limit - origin_row_height as f32).ceil().max(1.0) as usize
                    )
                });
                let tail_query = eval.query_window_layout_scope(
                    frame,
                    window,
                    WindowLayoutQueryScope::TextExtent {
                        buffer,
                        start: tail_start,
                        end,
                        width: measure_width,
                        height: remaining_height,
                    },
                )?;
                let Some(tail_snapshot) = query_geometry(tail_query)? else {
                    return self.fallback(eval);
                };
                let source = eval.edit.buffers.get(buffer).ok_or_else(|| {
                    signal(
                        "error",
                        vec![Value::string("Measurement buffer was deleted")],
                    )
                })?;
                let mut rows = 1usize;
                let mut width = origin_x;
                let mut height = origin_row_height;
                for row in &tail_snapshot.rows {
                    if row.start_buffer_pos == Some(end)
                        && end > tail_start
                        && source.char_before_emacs_byte_pos(source.lisp_pos_to_emacs_byte_pos(end))
                            == Some('\n')
                    {
                        break;
                    }
                    rows += 1;
                    height += row.height;
                    width = width.max(row.end_x);
                }
                return Ok(finalize(rows, width, height, origin_x, false, true));
            }

            // `origin_x < measure_edge.x` (or unbounded `edge`): `FROM`'s screen
            // line already starts at `screen_line_start` without wrapping again
            // before `FROM`, so run the measurement query from
            // `screen_line_start` under `measure_width`.
            let query = eval.query_window_layout_scope(
                frame,
                window,
                WindowLayoutQueryScope::TextExtent {
                    buffer,
                    start: screen_line_start,
                    end,
                    width: measure_width,
                    height: y_limit.and_then(|limit| {
                        std::num::NonZeroUsize::new(limit.ceil().max(1.0) as usize)
                    }),
                },
            )?;
            let Some(snapshot) = query_geometry(query)? else {
                return self.fallback(eval);
            };
            let origin = snapshot.point_for_buffer_pos(from);
            let origin_row = origin.as_ref().map_or(0, |point| point.row);
            let origin_x = origin.as_ref().map_or(origin_x, |point| point.x);
            let source = eval.edit.buffers.get(buffer).ok_or_else(|| {
                signal(
                    "error",
                    vec![Value::string("Measurement buffer was deleted")],
                )
            })?;
            let mut rows = 0usize;
            let mut width = 0i64;
            let mut height = 0i64;
            for row in snapshot.rows.iter().filter(|row| row.row >= origin_row) {
                if row.start_buffer_pos == Some(end)
                    && end > from
                    && source.char_before_emacs_byte_pos(source.lisp_pos_to_emacs_byte_pos(end))
                        == Some('\n')
                {
                    break;
                }
                rows += 1;
                height += row.height;
                width = width.max(row.end_x);
            }
            return Ok(finalize(rows, width, height, origin_x, false, false));
        }

        // The vertical budget begins at FROM's display row, after its wrapped
        // prefix. Include its first element so a wrap boundary is not mistaken
        // for the preceding row's artificial end-of-source insertion slot.
        let prefix_height = if y_limit.is_some() && from > start {
            let prefix = eval.query_window_layout_scope(
                frame,
                window,
                WindowLayoutQueryScope::TextExtent {
                    buffer,
                    start,
                    end: neovm_edit::buffer::LispCharPos1::new(from.as_i64().saturating_add(1))
                        .min(end),
                    width: measure_width,
                    height: None,
                },
            )?;
            let Some(snapshot) = query_geometry(prefix)? else {
                return self.fallback(eval);
            };
            snapshot
                .point_for_buffer_pos(from)
                .and_then(|origin| Some(origin.y.saturating_sub(snapshot.rows.first()?.y).max(0)))
                .unwrap_or(0)
        } else {
            0
        };
        let height_limit = y_limit.and_then(|limit| {
            std::num::NonZeroUsize::new(
                (limit.ceil().max(1.0) as usize).saturating_add(prefix_height as usize),
            )
        });
        // When measuring from the walk's own start with no overlay touching
        // `from` (which could push `from` onto a later row via a multi-line
        // `before-string`), `origin_row` is guaranteed to be 0 and we need only
        // row geometry (`height`, `end_x`, `start_buffer_pos`) — matching GNU
        // `window_text_pixel_size`'s `it.glyph_row = NULL`.
        let rows_only_extent = from == start
            && end > from
            && eval.edit.buffers.get(buffer).is_some_and(|buf| {
                let overlays = buf.overlays();
                if overlays.is_empty() {
                    return true;
                }
                if overlays.len() > 32 {
                    return false;
                }
                let from_byte = buf.lisp_pos_to_emacs_byte_pos(from);
                overlays
                    .overlays_in_gnu_lists_order()
                    .into_iter()
                    .all(|ov| {
                        let Some(ov_start) = overlays.overlay_start_emacs_byte_pos(ov) else {
                            return false;
                        };
                        let Some(ov_end) = overlays.overlay_end_emacs_byte_pos(ov) else {
                            return false;
                        };
                        ov_end < from_byte || ov_start > from_byte
                    })
            });
        let query_scope = if rows_only_extent {
            WindowLayoutQueryScope::TextExtentGeometry {
                buffer,
                start,
                end,
                width: measure_width,
                height: height_limit,
            }
        } else {
            WindowLayoutQueryScope::TextExtent {
                buffer,
                start,
                end,
                width: measure_width,
                height: height_limit,
            }
        };
        let query = eval.query_window_layout_scope(frame, window, query_scope)?;
        let Some(snapshot) = query_geometry(query)? else {
            return self.fallback(eval);
        };
        let (origin_row, origin_x) = if rows_only_extent {
            (0, 0)
        } else {
            let origin = snapshot.point_for_buffer_pos(from);
            let origin_row = origin.as_ref().map_or(0, |point| point.row);
            // When `FROM` is at the walk start (BOL), GNU's `window_text_pixel_size`
            // starts at `x = 0` BEFORE any `before-string` overlay or `line-prefix`
            // at `FROM`, so those leading glyphs are included in the measured width
            // (while `point_for_buffer_pos(from).x` sits after them).
            let origin_x = if from == start && end > from {
                0
            } else {
                origin.as_ref().map_or(0, |point| point.x)
            };
            (origin_row, origin_x)
        };
        let source = eval.edit.buffers.get(buffer).ok_or_else(|| {
            signal(
                "error",
                vec![Value::string("Measurement buffer was deleted")],
            )
        })?;
        let origin_is_newline = source
            .char_code_after_emacs_byte_pos(source.lisp_pos_to_emacs_byte_pos(from))
            == Some('\n' as u32);
        let mut rows = 0;
        let mut width = 0i64;
        let mut height = 0i64;
        for row in snapshot.rows.iter().filter(|row| row.row >= origin_row) {
            // A trailing newline does not contribute the empty EOB row.
            if row.start_buffer_pos == Some(end)
                && end > from
                && source.char_before_emacs_byte_pos(source.lisp_pos_to_emacs_byte_pos(end))
                    == Some('\n')
            {
                break;
            }
            rows += 1;
            height += row.height;
            // Source bounds constrain shaping before production. The row's
            // advance includes overlay strings, without counting insertion slots.
            // GNU resets current_x at a newline FROM, while preserving the
            // row's vertical extent and any display strings at that anchor.
            let row_width = if origin_is_newline && row.row == origin_row {
                row.end_x.saturating_sub(origin_x)
            } else {
                row.end_x
            };
            width = width.max(row_width);
        }
        Ok(finalize(
            rows,
            width,
            height,
            origin_x,
            origin_is_newline,
            false,
        ))
    }
}

/// Adapter absence is distinct from a failed canonical query.
///
/// A measurement that reenters an active layout query is *not* an error:
/// GNU's `buffer-text-pixel-size` is its own `display_string` walk and does
/// not consult the redisplay transaction at all. When the frame's engine is
/// owned by a redisplay callback (`(:eval (mode--line-format-right-align))`
/// measures `string-pixel-width` while the mode line is being laid out),
/// serve the measurement from the same display-aware scan used when no
/// frontend exists instead of failing redisplay (issue #715).
pub(super) fn position_has_replacing_display(
    eval: &neovm_eval::emacs_core::eval::Context,
    frame: FrameId,
    buffer: BufferId,
    from: neovm_edit::buffer::LispCharPos1,
    from_byte: usize,
) -> bool {
    origin_has_replacing_display(eval, frame, buffer, from, from_byte)
}

fn origin_has_replacing_display(
    eval: &neovm_eval::emacs_core::eval::Context,
    frame: FrameId,
    buffer: BufferId,
    from: neovm_edit::buffer::LispCharPos1,
    from_byte: usize,
) -> bool {
    let Some(source) = eval.edit.buffers.get(buffer) else {
        return false;
    };
    let display_sym = Value::symbol("display");
    let display = neovm_edit::emacs_core::textprop::buffer_overlay_property_at_byte_pos(
        eval.variables(),
        &eval.edit.buffers,
        source,
        from_byte,
        display_sym,
        None,
    )
    .map(|(v, _)| v)
    .or_else(|| {
        let v = neovm_edit::emacs_core::textprop::builtin_get_text_property_in_state(
            eval.variables(),
            &eval.edit.buffers,
            &[
                Value::fixnum(from.as_i64()),
                display_sym,
                Value::make_buffer(buffer),
            ],
        )
        .ok()?;
        if v.is_nil() { None } else { Some(v) }
    });
    let Some(display) = display else {
        return false;
    };
    let frame_window_p = eval
        .frame_manager()
        .get(frame)
        .is_some_and(|frame| frame.effective_window_system().is_some());
    display_prop_replacing_p(display, frame_window_p)
}

fn query_geometry(
    outcome: WindowLayoutQueryOutcome,
) -> Result<Option<std::sync::Arc<WindowDisplaySnapshot>>, Flow> {
    match outcome {
        WindowLayoutQueryOutcome::Unavailable | WindowLayoutQueryOutcome::LayoutBusy => Ok(None),
        WindowLayoutQueryOutcome::Failed(error) => {
            Err(signal("error", vec![Value::string(error.message())]))
        }
        WindowLayoutQueryOutcome::Ready(query) => {
            query.into_geometry_shared().map(Some).ok_or_else(|| {
                signal(
                    "error",
                    vec![Value::string("Text measurement produced no geometry")],
                )
            })
        }
    }
}
