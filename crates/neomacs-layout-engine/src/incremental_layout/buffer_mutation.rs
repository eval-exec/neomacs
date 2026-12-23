//! Unified buffer-mutation witness shared by incremental layout replays and
//! published-snapshot reuse queries.
//!
//! Every reuse path that relies on a buffer's incremental damage accumulators
//! (`changed_char_range`, `effective_dirty_char_start`, `gnu_beg_unchanged`)
//! must first prove that those accumulators are still anchored to the exact
//! baseline snapped when a [`RetainedWindowMatrix`] was committed, and then
//! fold EVERY mutation bound (tracked edits, direct interval-tree property
//! writes, and GNU `BEG_UNCHANGED` property-boundary `- 1` accounting per
//! `src/textprop.c:87`).
//!
//! Keeping both the lifetime-bound proof token ([`RetainedDamageBaselineProof`])
//! and the classification ([`RetainedBufferMutationRelation`]) in one module
//! makes it unrepresentable at compile time to query a dirty bound for a
//! different buffer, retain a proof across `&mut Buffer` mutations, forget
//! `unchanged_text_props_mutation_tick`, or omit folding `gnu_beg_unchanged()`.

use super::RetainedWindowMatrix;
use neovm_core::buffer::{Buffer, position::LispCharPos1};

/// Lifetime-bound proof that a live [`Buffer`]'s damage accumulators are still
/// anchored to the baseline snapped when a [`RetainedWindowMatrix`] for the
/// same buffer was committed: `buffer_id`, `unchanged_modified_tick`, and
/// `unchanged_text_props_mutation_tick` all match.
///
/// Constructible only via [`RetainedWindowMatrix::prove_damage_baseline`].
/// Borrowing `&'a Buffer` prevents passing a different buffer to bound queries
/// or holding the proof across a `&mut Buffer` edit.
#[derive(Clone, Copy)]
pub(crate) struct RetainedDamageBaselineProof<'a> {
    buffer: &'a Buffer,
}

impl std::fmt::Debug for RetainedDamageBaselineProof<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RetainedDamageBaselineProof")
            .field("buffer_id", &self.buffer.id())
            .finish()
    }
}

impl<'a> RetainedDamageBaselineProof<'a> {
    /// Conservative 0-based char position at or after which every tracked edit,
    /// property write, direct interval-tree mutation, and GNU `BEG_UNCHANGED`
    /// mutation (`prop_beg_unchanged - 1`, `src/textprop.c:87`) since this
    /// matrix was committed lies.
    ///
    /// Returns `None` when no live dirty bound is recorded (fail closed).
    pub(crate) fn live_dirty_char_start_0(self) -> Option<i64> {
        let mut dirty_start_0 = self.buffer.effective_dirty_char_start()?;
        if let Some(beg) = self.buffer.gnu_beg_unchanged() {
            dirty_start_0 = dirty_start_0.min(beg);
        }
        Some(dirty_start_0)
    }

    /// Same lower bound as [`Self::live_dirty_char_start_0`], converted to a
    /// 1-based [`LispCharPos1`].
    pub(crate) fn live_dirty_lisp_pos(self) -> Option<LispCharPos1> {
        let dirty_start_0 = self.live_dirty_char_start_0()?;
        Some(LispCharPos1::from_one_based_usize(
            usize::try_from(dirty_start_0).ok()?.checked_add(1)?,
        ))
    }

    /// Conservative 0-based char lower bound combining a pre-fontification
    /// dirty start (and optional pre-fontification `gnu_beg_unchanged`
    /// snapshot) with [`Self::live_dirty_char_start_0`] (which already covers
    /// `changed_char_range`, `effective_dirty_char_start`, and live
    /// `gnu_beg_unchanged`).
    pub(crate) fn combined_dirty_char_start_0(
        self,
        pre_fontify_dirty_start: i64,
        pre_fontify_gnu_beg_unchanged: Option<i64>,
    ) -> i64 {
        let mut dirty_start = pre_fontify_dirty_start;
        if let Some(live_start) = self.live_dirty_char_start_0() {
            dirty_start = dirty_start.min(live_start);
        }
        if let Some(beg) = pre_fontify_gnu_beg_unchanged {
            dirty_start = dirty_start.min(beg);
        }
        dirty_start
    }
}

/// Canonical relationship between a committed [`RetainedWindowMatrix`] and a
/// live [`Buffer`]'s text and text-property mutation ticks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RetainedBufferMutationRelation {
    /// Buffer characters, tracked text properties, and direct interval-tree
    /// text-property mutations are completely unchanged since publication.
    Unchanged,
    /// Buffer characters or text properties mutated since publication, AND the
    /// damage baseline proof holds so every mutation is bounded at or after
    /// `dirty_start` (folding `effective_dirty_char_start()` with
    /// `gnu_beg_unchanged()`).
    TrackedDirty { dirty_start: LispCharPos1 },
}

impl RetainedWindowMatrix {
    /// True iff `buffer` is the same buffer and its character, tracked-property,
    /// and direct interval-tree text-property mutation ticks all still match
    /// this committed matrix.
    pub(crate) fn buffer_ticks_unchanged(&self, buffer: &Buffer) -> bool {
        self.key.buffer_id == buffer.id().0
            && self.key.chars_modified_tick == buffer.chars_modified_tick()
            && self.key.props_modified_tick == buffer.props_modified_tick()
            && self.text_props_mutation_tick == Some(buffer.text_props_mutation_tick())
    }

    /// Prove that `buffer` is the same buffer and its damage accumulators are
    /// still anchored to this matrix's committed baseline.
    pub(crate) fn prove_damage_baseline<'a>(
        &self,
        buffer: &'a Buffer,
    ) -> Option<RetainedDamageBaselineProof<'a>> {
        if self.key.buffer_id != buffer.id().0
            || self.unchanged_modified_tick != Some(buffer.unchanged_modified_tick())
            || self.text_props_mutation_tick != Some(buffer.unchanged_text_props_mutation_tick())
        {
            return None;
        }
        Some(RetainedDamageBaselineProof { buffer })
    }

    /// Classify `buffer`'s text/property mutations relative to this committed
    /// matrix. Returns `None` (fail closed) whenever `buffer` differs or
    /// mutations occurred whose damage baseline was reset or whose earliest
    /// dirty position cannot be proven.
    pub(crate) fn classify_buffer_mutation(
        &self,
        buffer: &Buffer,
    ) -> Option<RetainedBufferMutationRelation> {
        if self.buffer_ticks_unchanged(buffer) {
            return Some(RetainedBufferMutationRelation::Unchanged);
        }
        let baseline = self.prove_damage_baseline(buffer)?;
        let dirty_start = baseline.live_dirty_lisp_pos()?;
        Some(RetainedBufferMutationRelation::TrackedDirty { dirty_start })
    }
}
