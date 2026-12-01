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
use rustc_hash::FxHashMap;
use std::sync::Arc;

/// Records produced by one presentation pass, read at its commit.
#[derive(Default)]
pub(crate) struct PassRecords {
    chrome_generation: FxHashMap<i64, ChromeGenerationRecord>,
    fingerprints: FxHashMap<i64, Vec<ChromeRowFingerprint>>,
}

impl PassRecords {
    pub(crate) fn reset_chrome_generation(&mut self) {
        self.chrome_generation.clear();
    }

    pub(crate) fn reset_fingerprints(&mut self) {
        self.fingerprints.clear();
    }

    /// Record that `window_id`'s chrome generated this layout, and whether it
    /// displayed a `%c`/`%C` column. All three chrome formats generate
    /// together, so OR the column flag.
    pub(crate) fn record_chrome_generated(&mut self, window_id: i64, uses_column: bool) {
        let entry = self.chrome_generation.entry(window_id).or_default();
        entry.uses_column |= uses_column;
    }

    /// The windows whose chrome was generated this layout, with what they
    /// established. Read once at layout commit.
    pub(crate) fn chrome_generation(&self) -> Vec<(i64, ChromeGenerationRecord)> {
        self.chrome_generation
            .iter()
            .map(|(window_id, record)| (*window_id, *record))
            .collect()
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
