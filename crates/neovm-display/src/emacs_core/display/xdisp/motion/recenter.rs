//! Recenter placement retains its units until the canonical row producer can
//! resolve it. GNU window.c:7309-7389 measures bottom placement in pixels.

use super::*;
use neovm_edit::buffer::EmacsBytePos;
use std::num::{NonZeroU64, NonZeroUsize};

#[derive(Clone, Copy, Debug)]
pub(crate) enum RecenterPlacement {
    Center,
    FromTop(i64),
    FromBottom(NonZeroU64),
}

impl RecenterPlacement {
    pub(crate) fn from_argument(argument: Option<&Value>) -> Self {
        match argument.copied().and_then(Value::as_fixnum) {
            Some(lines) if lines >= 0 => Self::FromTop(lines),
            Some(lines) => {
                Self::FromBottom(NonZeroU64::new(lines.unsigned_abs()).expect("negative row count"))
            }
            None => Self::Center,
        }
    }

    /// GNU's initial-frame/batch path uses canonical screen-line counts.
    pub(crate) fn canonical_rows(self, height: i64) -> i64 {
        match self {
            Self::Center => height / 2,
            Self::FromTop(lines) => lines,
            Self::FromBottom(lines) => height.saturating_sub_unsigned(lines.get()).max(0),
        }
    }
}

pub(crate) enum RecenterTarget {
    Keep,
    Start(EmacsBytePos),
}

fn failure(message: &str) -> Flow {
    signal(LispCondition::Error, vec![Value::string(message)])
}

/// None retains the canonical engine when no graphical row producer exists.
pub(crate) fn resolve(
    eval: &mut Context,
    frame: FrameId,
    window: WindowId,
    buffer: BufferId,
    placement: RecenterPlacement,
) -> Result<Option<RecenterTarget>, Flow> {
    if matches!(placement, RecenterPlacement::FromTop(_))
        || eval.noninteractive()
        || eval
            .frame_manager()
            .get(frame)
            .is_none_or(|frame| frame.initial || frame.effective_window_system().is_none())
    {
        return Ok(None);
    }
    paging::measure_stable_plan(
        eval,
        paging::MeasurementTarget::Fixed {
            frame,
            window,
            buffer,
        },
        |eval| measure(eval, frame, window, buffer, placement),
    )
}

fn measure(
    eval: &mut Context,
    frame: FrameId,
    window: WindowId,
    buffer: BufferId,
    placement: RecenterPlacement,
) -> Result<Option<RecenterTarget>, Flow> {
    let Some(source) = eval.edit.buffers.get(buffer) else {
        return Err(failure("Recenter buffer was deleted"));
    };
    // GNU's selected window uses the buffer's live point. Once a callback
    // deselects this captured target, its independent window point takes over.
    let selected = eval
        .frame_manager()
        .selected_frame()
        .is_some_and(|selected| selected.id == frame && selected.selected_window == window);
    let origin = if selected {
        source.emacs_byte_pos_to_lisp_char_pos(source.point_emacs_byte_pos())
    } else {
        match eval
            .frame_manager()
            .get(frame)
            .and_then(|frame| frame.find_window(window))
        {
            Some(crate::window::Window::Leaf { point, .. }) => *point,
            _ => return Err(failure("Recenter window was deleted")),
        }
    };
    let accessible = source.accessible_char_region();
    let origin = origin.clamp(accessible.start_lisp(), accessible.end_lisp());
    let body_height = crate::emacs_core::window_cmds::builtin_window_body_height(
        eval,
        &[Value::make_window(window.0), Value::T],
    )?
    .as_fixnum()
    .unwrap_or(0);
    let line_height = measurement::default_line_height_px(eval, frame) as i64;
    let canonical_height = (body_height / line_height).max(1);
    let margin = policy::ScrollPolicy::capture_for_buffer(eval, buffer)
        .margin_pixels(body_height, line_height)
        / line_height;
    let rows_below = match placement {
        RecenterPlacement::Center => None,
        RecenterPlacement::FromBottom(rows) => Some(rows.get().clamp(
            (margin + 1) as u64,
            (canonical_height - margin).max(margin + 1) as u64,
        ) as usize),
        RecenterPlacement::FromTop(_) => return Ok(None),
    };
    let estimated_above_px = match rows_below {
        None => (body_height / 2).max(line_height) as u64,
        Some(below) => body_height
            .saturating_sub((below as i64).saturating_mul(line_height))
            .max(line_height) as u64,
    };
    let Some((mut start, mut backtrack_lines, line_h)) = measurement::backtrack_for_pixel_delta(
        eval,
        frame,
        window,
        buffer,
        origin,
        estimated_above_px,
        64,
    ) else {
        return Ok(None);
    };
    let below_px = (rows_below.unwrap_or(0) as u64)
        .saturating_add(2)
        .saturating_mul(line_h);
    let initial_height = (backtrack_lines as u64)
        .saturating_mul(line_h)
        .saturating_add(below_px)
        .max(line_h.saturating_mul(4))
        .min((usize::MAX / 2) as u64);
    let mut budget_height = usize::try_from(initial_height.max(1)).unwrap_or(usize::MAX / 2);
    let mut progress_guard = super::MeasurementProgressGuard::new();
    loop {
        let budget = NonZeroUsize::new(budget_height).expect("nonzero pixel budget");
        let Some(snapshot) = (if rows_below.is_none() {
            measurement::query_pixels_geometry_until(
                eval, frame, window, buffer, start, budget, origin,
            )?
        } else {
            measurement::query_pixels_geometry(eval, frame, window, buffer, start, budget)?
        }) else {
            return Ok(None);
        };
        let source = eval
            .edit
            .buffers
            .get(buffer)
            .ok_or_else(|| failure("Recenter buffer was deleted"))?;
        let accessible = source.accessible_char_region();
        let rows = snapshot_text_rows(&snapshot);
        if rows.is_empty() {
            return Err(failure("Recenter measurement has no source rows"));
        }
        let stamp = super::MeasurementProgressStamp::from_rows(start, &rows);
        let progress = progress_guard.observe(stamp);
        let measured_height = rows.first().zip(rows.last()).map_or(0u64, |(first, last)| {
            last.y
                .saturating_add(last.height)
                .saturating_sub(first.y)
                .max(0) as u64
        });
        if let Some(anchor) = rows
            .iter()
            .position(|row| row.start_buffer_pos == Some(origin))
            .or_else(|| {
                snapshot_row_index_for_pos_or_truncated_line(&rows, origin, accessible.end_lisp())
            })
        {
            let budget = if let Some(below) = rows_below {
                let available = rows.len() - anchor;
                let at_end = rows
                    .last()
                    .is_some_and(|row| row.reaches_accessible_end(accessible.end_lisp()));
                if below > available
                    && !at_end
                    && (progress == super::MeasurementProgress::Advanced
                        || measured_height >= budget_height as u64)
                {
                    budget_height = expand_pixel_budget(budget_height, measured_height, line_h)?;
                    continue;
                }
                let last = rows.at(anchor + below.min(available) - 1);
                let missing = below.saturating_sub(available) as i64;
                // GNU first checks whether the complete advances leave any
                // room above point. Only then is the final row's extra
                // spacing ignored by the backward overshoot correction.
                let reserved = last
                    .y
                    .saturating_sub(rows[anchor].y)
                    .saturating_add(last.height)
                    .saturating_add(
                        missing.saturating_mul(line_height.saturating_add(last.extra_line_spacing)),
                    );
                let remaining = body_height.saturating_sub(reserved);
                if remaining <= 0 {
                    return Ok(Some(RecenterTarget::Keep));
                }
                remaining.saturating_add(last.extra_line_spacing)
            } else {
                body_height / 2
            };
            let goal = rows[anchor].y.saturating_sub(budget);
            if goal >= rows[0].y || start == accessible.start_lisp() {
                let target = if rows_below.is_some() {
                    // A row before the goal would leave point partially
                    // visible. GNU corrects that overshoot by moving forward.
                    rows.slice(..=anchor)
                        .iter()
                        .position(|row| row.y >= goal)
                        .unwrap_or(0)
                } else {
                    let row_refs: Vec<&crate::window::DisplayRowSnapshot> = rows.iter().collect();
                    center_recenter_target_row(&row_refs, anchor, body_height, line_height)
                };
                let position = source
                    .lisp_pos_to_emacs_byte_pos(rows[target].start_buffer_pos.expect("source row"));
                return Ok(Some(RecenterTarget::Start(position)));
            }
            // Grow backtracking geometrically in lockstep with `budget_height`
            // so recenter across many tiny/collapsed lines reaches `BEGV` in
            // `O(log N)` iterations without overflowing `budget_height`.
            let extra_lines = backtrack_lines.max(1);
            start = measurement::backtrack(source, start, extra_lines);
            backtrack_lines = backtrack_lines.saturating_add(extra_lines);
        } else if stamp.last_end() == Some(accessible.end_lisp())
            || (progress == super::MeasurementProgress::Stalled
                && measured_height < budget_height as u64)
        {
            return Err(failure("Recenter point is outside measured coverage"));
        }
        budget_height = expand_pixel_budget(budget_height, measured_height, line_h)?;
    }
}

/// GNU `move_it_vertically_backward` (`src/xdisp.c:11265-11433`) for center
/// recenter (`Frecenter`, `src/window.c:7309`).
fn center_recenter_target_row(
    rows: &[&crate::window::DisplayRowSnapshot],
    anchor: usize,
    body_height: i64,
    default_line_height: i64,
) -> usize {
    crate::window::geometry::move_it_vertically_backward_row_index(
        rows,
        anchor,
        body_height / 2,
        body_height,
        default_line_height,
    )
}

fn expand_pixel_budget(budget: usize, measured_height: u64, line_h: u64) -> Result<usize, Flow> {
    let floor_next = usize::try_from(measured_height.saturating_add(line_h))
        .ok()
        .unwrap_or(usize::MAX);
    budget
        .checked_mul(2)
        .map(|doubled| doubled.max(floor_next))
        .ok_or_else(|| failure("Recenter measurement exceeds the pixel address space"))
}
