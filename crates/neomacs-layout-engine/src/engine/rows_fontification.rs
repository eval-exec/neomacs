//! Demand observation for one synchronous Rows producer. This grants no hit.
//!
//! The ledger is confined to the owning serialized mutator's stack. It never
//! retains a Context, a Lisp value, a source snapshot, or a collector root.
use super::{LayoutEngine, LayoutPurpose};
use neovm_core::window::DisplayFrameExt;
use neovm_core::window::DisplayFrameManagerExt;
use neovm_core::{
    buffer::{BufferId, CharLen, CharPos0, CharRange},
    emacs_core::{
        Context,
        xdisp::{
            self, ProbeRow, RedisplayFontificationDemand, RedisplayFontificationOutcome,
            RedisplayFontificationRequest,
        },
    },
    window::{FrameId, WindowDisplaySnapshot, WindowId, WindowLayoutQueryScope},
};

#[derive(Default)]
pub(super) enum RowsFontificationDemand {
    #[default]
    Inactive,
    Observing {
        window: WindowId,
        source: BufferId,
        attempt: Attempt,
        demand: RedisplayFontificationDemand,
    },
}

#[derive(Default)]
pub(super) enum Attempt {
    #[default]
    NotStarted,
    Started,
}

impl RowsFontificationDemand {
    pub(super) fn for_purpose(ctx: &Context, frame: FrameId, purpose: LayoutPurpose) -> Self {
        let LayoutPurpose::SynchronousQuery {
            window_id,
            scope: WindowLayoutQueryScope::Rows { .. } | WindowLayoutQueryScope::RowGeometry { .. },
        } = purpose
        else {
            return Self::Inactive;
        };
        let Some(source) = ctx
            .frame_manager()
            .get(frame)
            .and_then(|frame| frame.find_window(window_id))
            .and_then(|window| window.buffer_id())
        else {
            return Self::Inactive;
        };
        Self::Observing {
            window: window_id,
            source,
            attempt: Attempt::NotStarted,
            demand: RedisplayFontificationDemand::new(),
        }
    }

    /// A retry is not a completed single-source observation. Continue the
    /// canonical walk, but never publish its combined provisional footprint.
    pub(super) fn begin_leaf(&mut self, window_id: WindowId, buffer: BufferId) {
        if let Self::Observing {
            window,
            source,
            attempt,
            demand,
        } = self
        {
            if *window != window_id || *source != buffer || matches!(attempt, Attempt::Started) {
                demand.abort();
            }
            *attempt = Attempt::Started;
        }
    }

    pub(super) fn ensure(
        &mut self,
        ctx: &mut Context,
        source: BufferId,
        from: i64,
        to: i64,
        window_point: i64,
        request: RedisplayFontificationRequest,
        probe: ProbeRow,
    ) -> RedisplayFontificationOutcome {
        let Self::Observing { demand, .. } = self else {
            return LayoutEngine::ensure_fontified_rust(
                ctx,
                source,
                from,
                to,
                request,
                probe,
                window_point,
            );
        };
        match xdisp::ensure_fontified_for_redisplay_with_demand_for_window_request(
            ctx,
            source,
            from,
            to,
            demand,
            request,
            probe,
            window_point,
        ) {
            Ok(outcome) => outcome,
            Err(flow) => {
                // Non-local exit (throw / top-level from GNU `dsafe_call1`):
                // defer to the enclosing redisplay transaction or synchronous
                // layout query so the frame walk unwinds immediately.
                ctx.defer_redisplay_hook_flow(flow);
                RedisplayFontificationOutcome::CallbacksUnchanged
            }
        }
    }

    pub(super) fn finish_if_final(
        &mut self,
        ctx: &Context,
        snapshot: Option<&WindowDisplaySnapshot>,
        final_pass: bool,
    ) -> Option<xdisp::RedisplayFontificationWitness> {
        if !final_pass {
            return None;
        }
        std::mem::take(self).finish(ctx, snapshot)
    }

    pub(super) fn finish(
        self,
        ctx: &Context,
        snapshot: Option<&WindowDisplaySnapshot>,
    ) -> Option<xdisp::RedisplayFontificationWitness> {
        if let Self::Observing {
            window,
            source,
            demand,
            ..
        } = self
        {
            let witness = match demand.finish() {
                xdisp::RedisplayFontificationWitness::NoDemand(coverage) => {
                    // Complete sparse inspection means no callback was needed,
                    // not that its already-fontified stops entered the demand
                    // ledger. Require positive coverage of the actual emitted
                    // source footprint before naming the whole Rows producer.
                    let covered = match (ctx.buffer_manager().get(source), snapshot) {
                        (Some(buffer), Some(snapshot)) if snapshot.window_id == window => {
                            let begv = buffer.point_min_char_pos();
                            let zv = buffer.point_max_char_pos();
                            let mut visited_source = false;
                            let all_covered = if snapshot.content_kind.has_points() {
                                snapshot.iter_points().all(|point| {
                                    let Some(charpos) = point
                                        .buffer_pos
                                        .as_i64()
                                        .checked_sub(1)
                                        .and_then(|position| usize::try_from(position).ok())
                                        .map(CharPos0::new)
                                    else {
                                        return false;
                                    };
                                    if charpos == zv {
                                        // EOB is an insertion stop, not source text.
                                        return true;
                                    }
                                    if charpos < begv || charpos > zv {
                                        return false;
                                    }
                                    visited_source = true;
                                    coverage.covers(
                                        source,
                                        CharRange::from_start_len(charpos, CharLen::new(1)),
                                    )
                                })
                            } else {
                                snapshot.rows.iter().all(|row| {
                                    let (Some(start), Some(end)) =
                                        (row.start_buffer_pos, row.end_buffer_pos)
                                    else {
                                        return true;
                                    };
                                    let Some(start) = start
                                        .as_i64()
                                        .checked_sub(1)
                                        .and_then(|p| usize::try_from(p).ok())
                                        .map(CharPos0::new)
                                    else {
                                        return false;
                                    };
                                    let Some(end) = end
                                        .as_i64()
                                        .checked_sub(1)
                                        .and_then(|p| usize::try_from(p).ok())
                                        .map(CharPos0::new)
                                    else {
                                        return false;
                                    };
                                    if start == zv && end == zv {
                                        return true;
                                    }
                                    if start < begv || end > zv || end < start {
                                        return false;
                                    }
                                    let exclusive_end = end.min(zv);
                                    let span_len = if exclusive_end < zv {
                                        exclusive_end.get().saturating_sub(start.get()) + 1
                                    } else {
                                        exclusive_end.get().saturating_sub(start.get())
                                    };
                                    if span_len == 0 {
                                        return true;
                                    }
                                    visited_source = true;
                                    coverage.covers(
                                        source,
                                        CharRange::from_start_len(start, CharLen::new(span_len)),
                                    )
                                })
                            };
                            all_covered && visited_source
                        }
                        _ => false,
                    };
                    if covered {
                        xdisp::RedisplayFontificationWitness::NoDemand(coverage)
                    } else {
                        xdisp::RedisplayFontificationWitness::Unknown
                    }
                }
                witness @ (xdisp::RedisplayFontificationWitness::CallbacksRan
                | xdisp::RedisplayFontificationWitness::Unknown
                | xdisp::RedisplayFontificationWitness::Aborted) => witness,
            };
            tracing::trace!(target: "neomacs_layout_engine::query_cache", ?witness,
                "canonical Rows fontification demand; no hit admission");
            // Stage 1 observes only. No query cache lookup consumes a witness.
            Some(witness)
        } else {
            None
        }
    }
}

#[cfg(test)]
#[path = "rows_fontification_test.rs"]
mod tests;
