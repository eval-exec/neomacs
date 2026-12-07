//! Per-pass redisplay records owned by the whole-pass layout lease.
//!
//! These are semantic output of one pass, read once at commit, and never
//! cross-owner state: the presentation pass owns the engine by value for its
//! whole extent, so the records live beside that engine and are reset at the
//! start of each pass. They used to be thread-local, which made a second
//! owner's committed read depend on the OS thread that ran the pass. Diagnostic
//! counters (the mode/header/tab eval counts) intentionally stay per-thread
//! and are not part of this struct.

use crate::display_row::measured_state::WindowChromeKind;
use crate::display_status_line::ChromeGenerationRecord;
use crate::incremental_layout::chrome_memo::ChromeRowFingerprint;
use rustc_hash::{FxHashMap, FxHashSet};
use std::sync::Arc;

/// Records produced by one presentation pass, read at its commit.
#[derive(Default)]
pub(crate) struct PassRecords {
    chrome_generation: FxHashMap<i64, ChromeGenerationRecord>,
    /// Windows laid out on the accepted attempt that did not run any chrome
    /// format evaluator (all chrome formats inactive, or degenerate
    /// `text_width <= 0`). Kept separate from `chrome_generation` so
    /// `last_pass_generated_chrome_for` still reports only actual status-line
    /// generation while frame commit acknowledges `chrome_dirty` per GNU
    /// `mark_window_display_accurate_1` (`src/xdisp.c:18013-18024, 18371`).
    zero_chrome_acknowledged: FxHashSet<i64>,
    fingerprints: FxHashMap<i64, Vec<ChromeRowFingerprint>>,
}

impl PassRecords {
    pub(crate) fn reset_chrome_generation(&mut self) {
        self.chrome_generation.clear();
        self.zero_chrome_acknowledged.clear();
    }

    /// Clear every per-attempt record before starting a fresh layout attempt
    /// so discarded retries never leak fingerprints or chrome acknowledgments
    /// into the accepted commit.
    pub(crate) fn reset_attempt_records(&mut self) {
        self.fingerprints.clear();
        self.zero_chrome_acknowledged.clear();
    }

    /// Record that `window_id`'s chrome generated this layout, and whether it
    /// displayed a `%c`/`%C` column. All three chrome formats generate
    /// together, so OR the column flag.
    pub(crate) fn record_chrome_generated(&mut self, window_id: i64, uses_column: bool) {
        let entry = self.chrome_generation.entry(window_id).or_default();
        entry.uses_column |= uses_column;
    }

    /// Record that `window_id` completed chrome layout with zero chrome rows
    /// while `chrome_dirty` was pending, so commit clears its dirty flag.
    pub(crate) fn record_zero_chrome_acknowledged(&mut self, window_id: i64) {
        self.zero_chrome_acknowledged.insert(window_id);
    }

    /// The windows whose chrome was generated this layout, with what they
    /// established. Read once at layout commit.
    pub(crate) fn chrome_generation(&self) -> Vec<(i64, ChromeGenerationRecord)> {
        self.chrome_generation
            .iter()
            .map(|(window_id, record)| (*window_id, *record))
            .collect()
    }

    /// The zero-chrome windows whose pending `chrome_dirty` flag was serviced
    /// on the accepted attempt.
    pub(crate) fn zero_chrome_acknowledged(&self) -> Vec<i64> {
        self.zero_chrome_acknowledged.iter().copied().collect()
    }

    /// Whether `window_id` generated chrome during the last layout pass.
    pub(crate) fn generated_chrome_for(&self, window_id: i64) -> bool {
        self.chrome_generation.contains_key(&window_id)
    }

    /// Record the fingerprint `window_id`'s `kind` row was rendered from, or
    /// that it had none (`None`: the row cannot be memoized).
    pub(crate) fn record_fingerprint(
        &mut self,
        window_id: i64,
        kind: WindowChromeKind,
        fingerprint: Option<ChromeRowFingerprint>,
    ) {
        let rows = self.fingerprints.entry(window_id).or_default();
        rows.retain(|row| row.kind() != kind);
        if let Some(fingerprint) = fingerprint {
            rows.push(fingerprint);
        }
    }

    /// The fingerprints `window_id`'s chrome was rendered from this layout.
    pub(crate) fn recorded_fingerprints(
        &self,
        window_id: i64,
    ) -> Option<Arc<[ChromeRowFingerprint]>> {
        self.fingerprints
            .get(&window_id)
            .filter(|rows| !rows.is_empty())
            .map(|rows| Arc::from(rows.as_slice()))
    }
}
