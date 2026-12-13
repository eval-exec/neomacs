//! Fontification coverage discovered by an immutable display walk.
//!
//! GNU's display iterator invokes `handle_fontified_prop` at the buffer
//! positions it actually visits.  Neomacs snapshots buffer state before its
//! row walk, so Lisp cannot run from inside that immutable walk.  This module
//! preserves GNU's semantic boundary in two phases: the provisional walk
//! records the positions it visibly reached, then a typed sparse plan requests
//! fontification only for uncovered positions and the engine retries with a
//! fresh snapshot.

mod fontify_coverage;

use crate::neovm_bridge::LayoutBufferView;
use neovm_core::buffer::{CharLen, CharPos0};
use neovm_core::emacs_core::Value;
use neovm_core::window::WindowDisplaySnapshot;

/// One half-open 0-based buffer span reached by the display walk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct VisibleFontificationSpan {
    start: CharPos0,
    end: CharPos0,
}
impl VisibleFontificationSpan {
    const fn single_char(start: CharPos0) -> Self {
        Self {
            start,
            end: start.add_len(CharLen::new(1)),
        }
    }

    pub(crate) const fn start(self) -> i64 {
        self.start.get() as i64
    }

    pub(crate) const fn end(self) -> i64 {
        self.end.get() as i64
    }

    fn include(&mut self, charpos: CharPos0) -> bool {
        if charpos > self.end {
            return false;
        }
        self.end = self.end.max(charpos.add_len(CharLen::new(1)));
        true
    }
}

/// Sparse visible positions that the speculative contiguous pre-pass did not
/// cover.  Hidden buffer gaps remain gaps instead of becoming one potentially
/// enormous fontification request.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct VisibleFontificationPlan {
    spans: Vec<VisibleFontificationSpan>,
}

impl VisibleFontificationPlan {
    pub(crate) fn spans(&self) -> impl Iterator<Item = VisibleFontificationSpan> + '_ {
        self.spans.iter().copied()
    }

    fn push_range(&mut self, start: CharPos0, end: CharPos0) {
        if end <= start {
            return;
        }
        if let Some(last) = self.spans.last_mut()
            && start <= last.end
        {
            last.end = last.end.max(end);
            return;
        }
        self.spans.push(VisibleFontificationSpan { start, end });
    }

    fn push(&mut self, charpos: CharPos0) {
        if self
            .spans
            .last_mut()
            .is_some_and(|span| span.include(charpos))
        {
            return;
        }
        self.spans
            .push(VisibleFontificationSpan::single_char(charpos));
    }
}

/// Whether the provisional row walk found unfontified visible positions.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum VisibleFontificationCoverage {
    Complete,
    Requires(VisibleFontificationPlan),
}

/// Admission belongs only to this immutable inspection, never a retained owner
/// or cross-mutator cache. Synthetic/eager callers keep the original iterator.
#[derive(Clone, Copy, Debug)]
enum InspectionAdmission {
    Eager,
    EditSyncAttempt,
    CompletedWalk,
}

impl VisibleFontificationCoverage {
    /// Existing eager consumer: always follows the original inspector.
    #[cfg(test)]
    #[inline]
    pub(crate) fn inspect<B: LayoutBufferView + ?Sized>(
        buffer: &B,
        snapshot: &WindowDisplaySnapshot,
        contiguous_prepass_end: CharPos0,
    ) -> Self {
        Self::inspect_with_admission(
            buffer,
            snapshot,
            contiguous_prepass_end,
            InspectionAdmission::Eager,
        )
    }

    /// Inspect a completed full/cursor/scroll walk after the engine has checked
    /// its buffer-body/chrome freshness and topology. The numeric exclusion is
    /// independent of which producer completed; it proves only that the old
    /// iterator would issue no property query. It does not certify a snapshot
    /// for publication or authorize reuse of synthetic/unknown point storage.
    #[inline]
    pub(crate) fn inspect_completed<B: LayoutBufferView + ?Sized>(
        buffer: &B,
        snapshot: &WindowDisplaySnapshot,
        contiguous_prepass_end: CharPos0,
    ) -> Self {
        Self::inspect_with_admission(
            buffer,
            snapshot,
            contiguous_prepass_end,
            InspectionAdmission::CompletedWalk,
        )
    }

    /// One immutable admitted edit-Sync attempt. This flag is captured after
    /// conditional-display refusal and before the attempt consumes its plan.
    /// A canonical retry may still finish this admitted attempt; it is not a
    /// completed-Sync witness or a new restriction on legacy Snapshot callers.
    /// This borrow retains no proof/cache/owner beyond the current call.
    #[inline]
    pub(crate) fn inspect_for_edit_sync<B: LayoutBufferView + ?Sized>(
        buffer: &B,
        snapshot: &WindowDisplaySnapshot,
        contiguous_prepass_end: CharPos0,
        admitted_edit_sync_attempt: bool,
    ) -> Self {
        Self::inspect_with_admission(
            buffer,
            snapshot,
            contiguous_prepass_end,
            if admitted_edit_sync_attempt {
                InspectionAdmission::EditSyncAttempt
            } else {
                InspectionAdmission::Eager
            },
        )
    }

    #[inline]
    fn inspect_with_admission<B: LayoutBufferView + ?Sized>(
        buffer: &B,
        snapshot: &WindowDisplaySnapshot,
        contiguous_prepass_end: CharPos0,
        admission: InspectionAdmission,
    ) -> Self {
        let accessible_end = buffer.layout_point_max_char_pos();
        let fontified = Value::symbol(&crate::fixed_symbols::FONTIFIED_PROPERTY);
        let mut plan = VisibleFontificationPlan { spans: Vec::new() };

        // Preserve the original prologue and its one captured accessible bound.
        // Refusal or OFF runs the complete original global point iterator below.
        if !matches!(admission, InspectionAdmission::Eager)
            && fontify_coverage::enabled()
            && fontify_coverage::excludes_every_query(
                snapshot,
                contiguous_prepass_end,
                accessible_end,
            )
        {
            #[cfg(test)]
            crate::incremental_layout::edit_sync::fontify_coverage_test_support::note_shortcut();
            return Self::Complete;
        }

        #[cfg(test)]
        let admitted_edit_sync_attempt = matches!(admission, InspectionAdmission::EditSyncAttempt);
        #[cfg(test)]
        crate::incremental_layout::edit_sync::fontify_coverage_test_support::note_iterator(
            admitted_edit_sync_attempt,
        );
        if !snapshot.content_kind.has_points() {
            for row in &snapshot.rows {
                let (Some(start), Some(end)) = (row.start_buffer_pos, row.end_buffer_pos) else {
                    continue;
                };
                let row_start = CharPos0::new(start.as_i64().saturating_sub(1) as usize)
                    .max(contiguous_prepass_end);
                let row_end = CharPos0::new(end.as_i64().saturating_sub(1) as usize);
                if row_start >= accessible_end || row_end < row_start {
                    continue;
                }
                let stop_char = row_end.min(CharPos0::new(accessible_end.get().saturating_sub(1)));
                let mut pos = row_start;
                while pos <= stop_char {
                    let bytepos = buffer.layout_char_pos_to_emacs_byte_pos(pos);
                    let already_fontified = buffer
                        .layout_text_prop_at_emacs_byte_pos(bytepos, fontified)
                        .is_some_and(|value| !value.is_nil());
                    let next_char = buffer
                        .layout_next_text_prop_boundary_after_emacs_byte_pos(bytepos)
                        .map(|b| buffer.layout_emacs_byte_pos_to_char_pos(b))
                        .unwrap_or(accessible_end)
                        .min(CharPos0::new(stop_char.get().saturating_add(1)));
                    let run_end = next_char.max(CharPos0::new(pos.get().saturating_add(1)));
                    if !already_fontified {
                        plan.push_range(pos, run_end);
                    }
                    pos = run_end;
                }
            }
        } else if snapshot.invisible_entry_starts.is_empty() {
            for point in snapshot.iter_points() {
                #[cfg(test)]
                crate::incremental_layout::edit_sync::fontify_coverage_test_support::note_point(
                    admitted_edit_sync_attempt,
                );
                let charpos = CharPos0::new(point.buffer_pos.as_i64().saturating_sub(1) as usize);
                if charpos < contiguous_prepass_end || charpos >= accessible_end {
                    continue;
                }
                #[cfg(test)]
                crate::incremental_layout::edit_sync::fontify_coverage_test_support::note_query(
                    admitted_edit_sync_attempt,
                );
                let bytepos = buffer.layout_char_pos_to_emacs_byte_pos(charpos);
                let already_fontified = buffer
                    .layout_text_prop_at_emacs_byte_pos(bytepos, fontified)
                    .is_some_and(|value| !value.is_nil());
                if !already_fontified {
                    plan.push(charpos);
                }
            }
        } else {
            // Merge drawn points with the entry charpos of each skipped
            // contiguous invisible span in ascending buffer order so
            // `fontification-functions` runs at the first char of an
            // unfontified invisible run before the run is skipped, matching
            // GNU `it_props` (`src/xdisp.c:1012-1022`: `handle_fontified_prop`
            // precedes `handle_invisible_prop`).
            let mut invisible_entries: Vec<CharPos0> = snapshot
                .invisible_entry_starts
                .iter()
                .filter_map(|pos| {
                    let charpos = CharPos0::new(pos.as_i64().saturating_sub(1) as usize);
                    (charpos >= contiguous_prepass_end && charpos < accessible_end)
                        .then_some(charpos)
                })
                .collect();
            invisible_entries.sort_unstable();
            invisible_entries.dedup();
            let mut inv_idx = 0usize;
            let mut inspect_char = |charpos: CharPos0| {
                #[cfg(test)]
                crate::incremental_layout::edit_sync::fontify_coverage_test_support::note_query(
                    admitted_edit_sync_attempt,
                );
                let bytepos = buffer.layout_char_pos_to_emacs_byte_pos(charpos);
                let already_fontified = buffer
                    .layout_text_prop_at_emacs_byte_pos(bytepos, fontified)
                    .is_some_and(|value| !value.is_nil());
                if !already_fontified {
                    plan.push(charpos);
                }
            };
            for point in snapshot.iter_points() {
                #[cfg(test)]
                crate::incremental_layout::edit_sync::fontify_coverage_test_support::note_point(
                    admitted_edit_sync_attempt,
                );
                let charpos = CharPos0::new(point.buffer_pos.as_i64().saturating_sub(1) as usize);
                if charpos < contiguous_prepass_end || charpos >= accessible_end {
                    continue;
                }
                while inv_idx < invisible_entries.len() && invisible_entries[inv_idx] <= charpos {
                    let inv_pos = invisible_entries[inv_idx];
                    inv_idx += 1;
                    if inv_pos < charpos {
                        inspect_char(inv_pos);
                    }
                }
                inspect_char(charpos);
            }
            while inv_idx < invisible_entries.len() {
                inspect_char(invisible_entries[inv_idx]);
                inv_idx += 1;
            }
        }

        if plan.spans.is_empty() {
            Self::Complete
        } else {
            Self::Requires(plan)
        }
    }
}
