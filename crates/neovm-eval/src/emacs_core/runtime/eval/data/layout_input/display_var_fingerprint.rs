//! Per-buffer fail-closed structural fingerprint of body-affecting display
//! variables (`#18859`).
//!
//! Layout, query, scroll-coverage, and composition-advance caches need to know
//! whether any display-affecting variable visible in a specific buffer changed
//! without waking unrelated windows on a global counter and without missing
//! in-place mutations (`remove-from-invisibility-spec` via `delete`,
//! `setcar`/`setcdr` on `face-remapping-alist` or `char-property-alias-alist`,
//! `aset` on `buffer-display-table` or `standard-display-table`).
//!
//! [`DisplayVarFingerprint`] hashes the effective per-buffer value of every
//! body-affecting [`WindowLayoutVariable`] with bounded node, depth, and
//! string-byte caps. Cycles, oversized graphs, and unhashable/unknown value
//! kinds fail closed to [`DisplayVarFingerprint::Uncacheable`], which never
//! compares equal to anything (not even itself).
//!
//! Note on collision semantics: `Cached(u64)` is a 64-bit probabilistic
//! fingerprint produced by a per-process randomized folded-multiply word mixer
//! (seeded once per process from `std::collections::hash_map::RandomState`),
//! not an exact structural equality comparison. Two distinct graphs have an
//! astronomically small (~2^-64) hash-collision probability.
//!
//! Note on `composition-function-table` and `glyphless-char-display`:
//! [`DisplayVarBodyFingerprintMode::CharTableIdentityAndTick`] tracks
//! char-table identity and char-table mutations; an in-place `aset` into an
//! inner rule vector or string inside a slot (without mutating the char-table
//! slot itself) is picked up when the row is next re-laid out (GNU reads the
//! live table on redraw; `Faset` on a vector or string sets no redisplay flag,
//! `src/data.c:2635-2685`).
//!
//! For [`RedisplaySignature`]'s idle-skip gate, [`SkipDisplayVarFingerprint`]
//! keeps the reflexive equality contract required by GNU's idle redisplay skip
//! (`xdisp.c:14237-14262`): `Uncacheable` values fall back to a reflexive
//! `(display_var_change_count, body_redisplay, char_table_layout_revision)` tuple
//! instead of permanently disabling idle skipping.

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hash, Hasher};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};

use neovm_edit::buffer::{BufferId, CharPos0};
use neovm_edit::emacs_core::display_metrics::WindowId;
use neovm_value::display_vocab::{DisplayVarBodyFingerprintMode, FrameId, WindowLayoutVariable};
use neovm_value::intern::SymId;
use neovm_value::value::buffer_vocab::{BufferLocalView, BufferSlot};
use neovm_value::value::text_props::BorrowedIntervalPlist;
use neovm_value::value::{Value, ValueKind, VecLikeType};

use super::super::window_state::{
    BodyRedisplayRevision, CharTableLayoutRevision, current_char_table_layout_revision,
};
use crate::emacs_core::eval::Context;

/// Maximum Lisp graph nodes visited while fingerprinting one buffer's
/// body-affecting display variables before failing closed to `Uncacheable`.
/// Sized to keep realistic long image-spec plists in `line-prefix`/`wrap-prefix`
/// (e.g. 256+ plist pairs) cacheable while still bounding walk work and
/// failing closed on oversized or cyclic graphs.
pub const DISPLAY_VAR_FINGERPRINT_MAX_NODES: usize = 4096;

/// Maximum recursion depth while structurally hashing a display variable value.
pub const DISPLAY_VAR_FINGERPRINT_MAX_DEPTH: usize = 16;

/// Maximum total string payload bytes hashed across all display variables for
/// one buffer before failing closed to `Uncacheable`.
pub const DISPLAY_VAR_FINGERPRINT_MAX_STRING_BYTES: usize = 4096;

/// Fail-closed probabilistic structural fingerprint of one buffer's
/// body-affecting display variables (or one window's `display-table`).
///
/// `Cached(u64)` is a 64-bit probabilistic digest, not an exact structural
/// equality witness. `Uncacheable` deliberately violates reflexivity
/// (`Uncacheable != Uncacheable`) so any layout/query/scroll/composition cache
/// key containing an uncacheable fingerprint always misses and recomputes fresh
/// layout.
#[derive(Clone, Copy, Debug)]
pub enum DisplayVarFingerprint {
    Cached(u64),
    Uncacheable,
}

impl PartialEq for DisplayVarFingerprint {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        match (*self, *other) {
            (Self::Cached(lhs), Self::Cached(rhs)) => lhs == rhs,
            _ => false,
        }
    }
}

/// Reflexive display-variable fingerprint used exclusively by
/// [`crate::emacs_core::eval::RedisplaySignature`] to preserve GNU's idle
/// redisplay skip (`xdisp.c:14237-14262`) even when a buffer or window holds
/// an uncacheable display variable (such as a >4 KB `wrap-prefix` or a cyclic
/// container).
///
/// While layout caches continue to use fail-closed [`DisplayVarFingerprint`],
/// the idle skip signature degrades `Uncacheable` to a reflexive tuple of
/// `(display_var_change_count, body_redisplay, char_table_layout_revision)`. Idle
/// `(redisplay)` calls therefore still compare equal and avoid spurious
/// `pre-redisplay-function` / repaint churn, while any display-var write,
/// `let` transition, `force-window-update`, or char-table mutation advances
/// the fallback tuple and triggers redisplay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SkipDisplayVarFingerprint {
    Cached(u64),
    Fallback {
        display_var_change_count: u64,
        body_redisplay: BodyRedisplayRevision,
        char_table_layout_revision: CharTableLayoutRevision,
    },
}

const DISPLAY_VAR_FINGERPRINT_MEMO_SLOTS: usize = 8;
const DISPLAY_VAR_FINGERPRINT_MAX_RECHECK: usize = 8;
const MEMO_KIND_UNCACHEABLE: u8 = 0;
const MEMO_KIND_CACHED: u8 = 1;

/// Lightweight two-tier direct-mapped memo for [`Context::buffer_display_var_fingerprint`].
///
/// - **Tier 1 (pass-only full memo)**: active ONLY inside a redisplay pass
///   (`DisplayVarFingerprintMemoGuard`, `active_depth > 0`) when no Lisp
///   re-entry is in flight (`lisp_reentry_depth == 0`). Returns the full
///   `DisplayVarFingerprint` in O(1) across windows sharing a buffer. Any Lisp
///   re-entry (`Context::with_redisplay_lisp_reentry` at the central
///   eval/apply/funcall doors — including JIT-compiled hooks and `:eval` forms)
///   suspends and invalidates Tier 1 on entry and exit (via a panic-safe `Drop`
///   guard).
/// - **Tier 2 (out-of-pass immutable-prefix + mutable-recheck split)**: valid
///   outside a redisplay pass (`vertical-motion`, `posn-*`, `line-move`), keyed
///   on `(display_var_change_count, char_table_revision, imm_epoch)`. Every
///   non-aliased `WindowLayoutVariable` whose effective value is provably
///   immutable (`None`, `nil`, `t`, fixnum, symbol, unbound, float, bignum,
///   subr) or tracked by `TruthyOnly` / `CharTableIdentityAndTick` is folded
///   once into `slot_imm_hashes` (~67/70 vars in `-Q`). Every variable holding
///   a mutable container (`Cons`, `Vector`, `Record`, `String`, `CharTable`,
///   `SubCharTable`), an unhashable value, or a `defvaralias` is recorded by
///   its `u8` index in `slot_recheck_indices` (no raw `Value` pointers, zero GC
///   rooting hazard) and re-read + structurally walked fresh on EVERY
///   out-of-pass lookup. Therefore JIT-compiled inline stores
///   (`setcar`/`setcdr`/vector `aset`/string `aset`, which skip collection
///   journaling under the default `Observed` journal mode) and writes to
///   non-display alias targets can NEVER read a stale fingerprint. Buffers with
///   more than `DISPLAY_VAR_FINGERPRINT_MAX_RECHECK` (8) mutable/aliased
///   display variables fall back cleanly to the full walk.
///
/// **Parallel / Green VM invariant (latent):** `char_table_revision`
/// (`current_char_table_layout_revision()`) is currently mutator-local. Once
/// parallel/Green execution shares a heap across mutators and permits a
/// foreign mutator to write a char-table concurrently with Main's redisplay
/// pass (outside the World Baton), that revision must be promoted to a
/// World-wide epoch so Main's memo cannot miss a foreign char-table mutation.
///
/// Boxed at the tail of `Context` (with an inline `AtomicBool` fast-path mirror
/// so central Lisp re-entry doors check pass activation with a single relaxed
/// load and zero pointer indirection). Uses `Relaxed` atomics instead of `Cell`
/// so the memo is `Send + Sync` and adds zero `!Sync` auto-trait noise to
/// `Context` (preserving all thread-safety compile-contract goldens).
#[repr(C)]
#[doc(hidden)]
pub struct DisplayVarFingerprintMemo {
    active_depth: AtomicU32,
    lisp_reentry_depth: AtomicU32,
    pass_epoch: AtomicU64,
    imm_epoch: AtomicU64,
    display_var_change_count: AtomicU64,
    char_table_revision: AtomicU64,
    mapped_cons_epoch: AtomicU64,
    slot_epochs: [AtomicU64; DISPLAY_VAR_FINGERPRINT_MEMO_SLOTS],
    slot_buffer_ids: [AtomicU64; DISPLAY_VAR_FINGERPRINT_MEMO_SLOTS],
    slot_buffer_var_epochs: [AtomicU64; DISPLAY_VAR_FINGERPRINT_MEMO_SLOTS],
    slot_hashes: [AtomicU64; DISPLAY_VAR_FINGERPRINT_MEMO_SLOTS],
    slot_kinds: [AtomicU8; DISPLAY_VAR_FINGERPRINT_MEMO_SLOTS],
    slot_imm_epochs: [AtomicU64; DISPLAY_VAR_FINGERPRINT_MEMO_SLOTS],
    slot_imm_buffer_ids: [AtomicU64; DISPLAY_VAR_FINGERPRINT_MEMO_SLOTS],
    slot_imm_buffer_var_epochs: [AtomicU64; DISPLAY_VAR_FINGERPRINT_MEMO_SLOTS],
    slot_imm_hashes: [AtomicU64; DISPLAY_VAR_FINGERPRINT_MEMO_SLOTS],
    slot_imm_rem_nodes: [AtomicU32; DISPLAY_VAR_FINGERPRINT_MEMO_SLOTS],
    slot_recheck_lens: [AtomicU8; DISPLAY_VAR_FINGERPRINT_MEMO_SLOTS],
    slot_recheck_nonlocal_masks: [AtomicU8; DISPLAY_VAR_FINGERPRINT_MEMO_SLOTS],
    slot_recheck_indices:
        [[AtomicU8; DISPLAY_VAR_FINGERPRINT_MAX_RECHECK]; DISPLAY_VAR_FINGERPRINT_MEMO_SLOTS],
    wdt_slot_epochs: [AtomicU64; DISPLAY_VAR_FINGERPRINT_MEMO_SLOTS],
    wdt_slot_window_ids: [AtomicU64; DISPLAY_VAR_FINGERPRINT_MEMO_SLOTS],
    wdt_slot_table_bits: [AtomicU64; DISPLAY_VAR_FINGERPRINT_MEMO_SLOTS],
    wdt_slot_hashes: [AtomicU64; DISPLAY_VAR_FINGERPRINT_MEMO_SLOTS],
    wdt_slot_kinds: [AtomicU8; DISPLAY_VAR_FINGERPRINT_MEMO_SLOTS],
    #[cfg(any(test, feature = "test-support", feature = "redisplay-test-policy"))]
    tier2_hits: AtomicU64,
}

static_assertions::assert_impl_all!(DisplayVarFingerprintMemo: Send, Sync);

impl Default for DisplayVarFingerprintMemo {
    fn default() -> Self {
        Self::new()
    }
}

struct ImmutablePrefixHit {
    state: u64,
    remaining_nodes: usize,
    recheck_len: usize,
    recheck_nonlocal_mask: u8,
    recheck_indices: [u8; DISPLAY_VAR_FINGERPRINT_MAX_RECHECK],
}

impl DisplayVarFingerprintMemo {
    pub fn new() -> Self {
        Self {
            active_depth: AtomicU32::new(0),
            lisp_reentry_depth: AtomicU32::new(0),
            pass_epoch: AtomicU64::new(1),
            imm_epoch: AtomicU64::new(1),
            display_var_change_count: AtomicU64::new(u64::MAX),
            char_table_revision: AtomicU64::new(u64::MAX),
            mapped_cons_epoch: AtomicU64::new(u64::MAX),
            slot_epochs: std::array::from_fn(|_| AtomicU64::new(0)),
            slot_buffer_ids: std::array::from_fn(|_| AtomicU64::new(0)),
            slot_buffer_var_epochs: std::array::from_fn(|_| AtomicU64::new(0)),
            slot_hashes: std::array::from_fn(|_| AtomicU64::new(0)),
            slot_kinds: std::array::from_fn(|_| AtomicU8::new(MEMO_KIND_UNCACHEABLE)),
            slot_imm_epochs: std::array::from_fn(|_| AtomicU64::new(0)),
            slot_imm_buffer_ids: std::array::from_fn(|_| AtomicU64::new(0)),
            slot_imm_buffer_var_epochs: std::array::from_fn(|_| AtomicU64::new(0)),
            slot_imm_hashes: std::array::from_fn(|_| AtomicU64::new(0)),
            slot_imm_rem_nodes: std::array::from_fn(|_| AtomicU32::new(0)),
            slot_recheck_lens: std::array::from_fn(|_| AtomicU8::new(0)),
            slot_recheck_nonlocal_masks: std::array::from_fn(|_| AtomicU8::new(0)),
            slot_recheck_indices: std::array::from_fn(|_| {
                std::array::from_fn(|_| AtomicU8::new(0))
            }),
            wdt_slot_epochs: std::array::from_fn(|_| AtomicU64::new(0)),
            wdt_slot_window_ids: std::array::from_fn(|_| AtomicU64::new(0)),
            wdt_slot_table_bits: std::array::from_fn(|_| AtomicU64::new(0)),
            wdt_slot_hashes: std::array::from_fn(|_| AtomicU64::new(0)),
            wdt_slot_kinds: std::array::from_fn(|_| AtomicU8::new(MEMO_KIND_UNCACHEABLE)),
            #[cfg(any(test, feature = "test-support", feature = "redisplay-test-policy"))]
            tier2_hits: AtomicU64::new(0),
        }
    }

    #[inline]
    fn invalidate_pass(&self) {
        let next = self.pass_epoch.load(Ordering::Relaxed).wrapping_add(1);
        if next == 0 {
            for slot_epoch in &self.slot_epochs {
                slot_epoch.store(0, Ordering::Relaxed);
            }
            for slot_epoch in &self.wdt_slot_epochs {
                slot_epoch.store(0, Ordering::Relaxed);
            }
            self.pass_epoch.store(1, Ordering::Relaxed);
        } else {
            self.pass_epoch.store(next, Ordering::Relaxed);
        }
    }

    #[inline]
    pub fn invalidate_pass_only(&self) {
        self.invalidate_pass();
    }

    #[inline]
    fn invalidate_imm(&self) {
        let next = self.imm_epoch.load(Ordering::Relaxed).wrapping_add(1);
        if next == 0 {
            for slot_epoch in &self.slot_imm_epochs {
                slot_epoch.store(0, Ordering::Relaxed);
            }
            self.imm_epoch.store(1, Ordering::Relaxed);
        } else {
            self.imm_epoch.store(next, Ordering::Relaxed);
        }
    }

    #[inline]
    pub fn invalidate(&self) {
        self.invalidate_pass();
        self.invalidate_imm();
    }

    #[inline]
    fn enter(&self, active_flag: &AtomicBool) {
        let prev = self.active_depth.load(Ordering::Relaxed);
        if prev == 0 {
            self.invalidate_pass();
            active_flag.store(true, Ordering::Relaxed);
        }
        self.active_depth.store(prev + 1, Ordering::Relaxed);
    }

    #[inline]
    fn exit(&self, active_flag: &AtomicBool) {
        let prev = self.active_depth.load(Ordering::Relaxed);
        if prev == 0 {
            active_flag.store(false, Ordering::Relaxed);
            self.invalidate_pass();
            return;
        }
        let next = prev - 1;
        self.active_depth.store(next, Ordering::Relaxed);
        if next == 0 {
            active_flag.store(false, Ordering::Relaxed);
            self.invalidate_pass();
        }
    }

    #[inline]
    fn enter_lisp_reentry(&self) {
        let prev = self.lisp_reentry_depth.load(Ordering::Relaxed);
        self.lisp_reentry_depth.store(prev + 1, Ordering::Relaxed);
        if prev == 0 {
            self.invalidate_pass();
        }
    }

    #[inline]
    fn exit_lisp_reentry(&self) {
        let prev = self.lisp_reentry_depth.load(Ordering::Relaxed);
        let next = prev.saturating_sub(1);
        self.lisp_reentry_depth.store(next, Ordering::Relaxed);
        if next == 0 {
            self.invalidate_pass();
        }
    }

    #[inline]
    fn sync_epochs(
        &self,
        cur_display_var_change_count: u64,
        cur_char_table_revision: CharTableLayoutRevision,
        cur_mapped_cons_epoch: u64,
    ) -> bool {
        let cur_ct = cur_char_table_revision.raw();
        let epochs_match = self.display_var_change_count.load(Ordering::Relaxed)
            == cur_display_var_change_count
            && self.char_table_revision.load(Ordering::Relaxed) == cur_ct
            && self.mapped_cons_epoch.load(Ordering::Relaxed) == cur_mapped_cons_epoch;
        if !epochs_match {
            self.invalidate();
            self.display_var_change_count
                .store(cur_display_var_change_count, Ordering::Relaxed);
            self.char_table_revision.store(cur_ct, Ordering::Relaxed);
            self.mapped_cons_epoch
                .store(cur_mapped_cons_epoch, Ordering::Relaxed);
            return false;
        }
        true
    }

    #[inline]
    fn get_pass(
        &self,
        buffer_id: BufferId,
        buffer_var_epoch: u64,
    ) -> Option<DisplayVarFingerprint> {
        if self.active_depth.load(Ordering::Relaxed) == 0
            || self.lisp_reentry_depth.load(Ordering::Relaxed) != 0
        {
            return None;
        }
        let idx = (buffer_id.0 as usize) & (DISPLAY_VAR_FINGERPRINT_MEMO_SLOTS - 1);
        if self.slot_epochs[idx].load(Ordering::Relaxed) == self.pass_epoch.load(Ordering::Relaxed)
            && self.slot_buffer_ids[idx].load(Ordering::Relaxed) == buffer_id.0
            && self.slot_buffer_var_epochs[idx].load(Ordering::Relaxed) == buffer_var_epoch
        {
            if self.slot_kinds[idx].load(Ordering::Relaxed) == MEMO_KIND_CACHED {
                Some(DisplayVarFingerprint::Cached(
                    self.slot_hashes[idx].load(Ordering::Relaxed),
                ))
            } else {
                Some(DisplayVarFingerprint::Uncacheable)
            }
        } else {
            None
        }
    }

    #[inline]
    fn insert_pass(
        &self,
        buffer_id: BufferId,
        buffer_var_epoch: u64,
        fingerprint: DisplayVarFingerprint,
    ) {
        if self.active_depth.load(Ordering::Relaxed) == 0
            || self.lisp_reentry_depth.load(Ordering::Relaxed) != 0
        {
            return;
        }
        let idx = (buffer_id.0 as usize) & (DISPLAY_VAR_FINGERPRINT_MEMO_SLOTS - 1);
        self.slot_buffer_ids[idx].store(buffer_id.0, Ordering::Relaxed);
        self.slot_buffer_var_epochs[idx].store(buffer_var_epoch, Ordering::Relaxed);
        match fingerprint {
            DisplayVarFingerprint::Cached(hash) => {
                self.slot_hashes[idx].store(hash, Ordering::Relaxed);
                self.slot_kinds[idx].store(MEMO_KIND_CACHED, Ordering::Relaxed);
            }
            DisplayVarFingerprint::Uncacheable => {
                self.slot_hashes[idx].store(0, Ordering::Relaxed);
                self.slot_kinds[idx].store(MEMO_KIND_UNCACHEABLE, Ordering::Relaxed);
            }
        }
        self.slot_epochs[idx].store(self.pass_epoch.load(Ordering::Relaxed), Ordering::Relaxed);
    }

    #[inline]
    fn get_window_display_table_pass(
        &self,
        window_id: WindowId,
        table_bits: u64,
    ) -> Option<DisplayVarFingerprint> {
        if self.active_depth.load(Ordering::Relaxed) == 0
            || self.lisp_reentry_depth.load(Ordering::Relaxed) != 0
        {
            return None;
        }
        let idx = (window_id.0 as usize) & (DISPLAY_VAR_FINGERPRINT_MEMO_SLOTS - 1);
        if self.wdt_slot_epochs[idx].load(Ordering::Relaxed)
            == self.pass_epoch.load(Ordering::Relaxed)
            && self.wdt_slot_window_ids[idx].load(Ordering::Relaxed) == window_id.0
            && self.wdt_slot_table_bits[idx].load(Ordering::Relaxed) == table_bits
        {
            if self.wdt_slot_kinds[idx].load(Ordering::Relaxed) == MEMO_KIND_CACHED {
                Some(DisplayVarFingerprint::Cached(
                    self.wdt_slot_hashes[idx].load(Ordering::Relaxed),
                ))
            } else {
                Some(DisplayVarFingerprint::Uncacheable)
            }
        } else {
            None
        }
    }

    #[inline]
    fn insert_window_display_table_pass(
        &self,
        window_id: WindowId,
        table_bits: u64,
        fingerprint: DisplayVarFingerprint,
    ) {
        if self.active_depth.load(Ordering::Relaxed) == 0
            || self.lisp_reentry_depth.load(Ordering::Relaxed) != 0
        {
            return;
        }
        let idx = (window_id.0 as usize) & (DISPLAY_VAR_FINGERPRINT_MEMO_SLOTS - 1);
        self.wdt_slot_window_ids[idx].store(window_id.0, Ordering::Relaxed);
        self.wdt_slot_table_bits[idx].store(table_bits, Ordering::Relaxed);
        match fingerprint {
            DisplayVarFingerprint::Cached(hash) => {
                self.wdt_slot_hashes[idx].store(hash, Ordering::Relaxed);
                self.wdt_slot_kinds[idx].store(MEMO_KIND_CACHED, Ordering::Relaxed);
            }
            DisplayVarFingerprint::Uncacheable => {
                self.wdt_slot_hashes[idx].store(0, Ordering::Relaxed);
                self.wdt_slot_kinds[idx].store(MEMO_KIND_UNCACHEABLE, Ordering::Relaxed);
            }
        }
        self.wdt_slot_epochs[idx].store(self.pass_epoch.load(Ordering::Relaxed), Ordering::Relaxed);
    }

    #[inline]
    fn get_immutable_prefix(
        &self,
        buffer_id: BufferId,
        buffer_var_epoch: u64,
    ) -> Option<ImmutablePrefixHit> {
        let idx = (buffer_id.0 as usize) & (DISPLAY_VAR_FINGERPRINT_MEMO_SLOTS - 1);
        if self.slot_imm_epochs[idx].load(Ordering::Relaxed)
            != self.imm_epoch.load(Ordering::Relaxed)
            || self.slot_imm_buffer_ids[idx].load(Ordering::Relaxed) != buffer_id.0
            || self.slot_imm_buffer_var_epochs[idx].load(Ordering::Relaxed) != buffer_var_epoch
        {
            return None;
        }
        let recheck_len = self.slot_recheck_lens[idx].load(Ordering::Relaxed) as usize;
        if recheck_len > DISPLAY_VAR_FINGERPRINT_MAX_RECHECK {
            return None;
        }
        let mut recheck_indices = [0u8; DISPLAY_VAR_FINGERPRINT_MAX_RECHECK];
        for i in 0..recheck_len {
            recheck_indices[i] = self.slot_recheck_indices[idx][i].load(Ordering::Relaxed);
        }
        Some(ImmutablePrefixHit {
            state: self.slot_imm_hashes[idx].load(Ordering::Relaxed),
            remaining_nodes: self.slot_imm_rem_nodes[idx].load(Ordering::Relaxed) as usize,
            recheck_len,
            recheck_nonlocal_mask: self.slot_recheck_nonlocal_masks[idx].load(Ordering::Relaxed),
            recheck_indices,
        })
    }

    #[inline]
    fn insert_immutable_prefix(
        &self,
        buffer_id: BufferId,
        buffer_var_epoch: u64,
        state: u64,
        remaining_nodes: usize,
        recheck_indices: &[u8],
        recheck_nonlocal_mask: u8,
    ) {
        if recheck_indices.len() > DISPLAY_VAR_FINGERPRINT_MAX_RECHECK {
            return;
        }
        let idx = (buffer_id.0 as usize) & (DISPLAY_VAR_FINGERPRINT_MEMO_SLOTS - 1);
        self.slot_imm_buffer_ids[idx].store(buffer_id.0, Ordering::Relaxed);
        self.slot_imm_buffer_var_epochs[idx].store(buffer_var_epoch, Ordering::Relaxed);
        self.slot_imm_hashes[idx].store(state, Ordering::Relaxed);
        self.slot_imm_rem_nodes[idx].store(remaining_nodes as u32, Ordering::Relaxed);
        self.slot_recheck_lens[idx].store(recheck_indices.len() as u8, Ordering::Relaxed);
        self.slot_recheck_nonlocal_masks[idx].store(recheck_nonlocal_mask, Ordering::Relaxed);
        for (i, &entry_idx) in recheck_indices.iter().enumerate() {
            self.slot_recheck_indices[idx][i].store(entry_idx, Ordering::Relaxed);
        }
        self.slot_imm_epochs[idx].store(self.imm_epoch.load(Ordering::Relaxed), Ordering::Relaxed);
    }
}

struct ResolvedBodyFingerprintEntry {
    sym_id: SymId,
    slot: Option<BufferSlot>,
    mode: DisplayVarBodyFingerprintMode,
}

#[inline]
fn resolved_body_fingerprint_entries() -> &'static [ResolvedBodyFingerprintEntry] {
    static RESOLVED: OnceLock<Box<[ResolvedBodyFingerprintEntry]>> = OnceLock::new();
    RESOLVED
        .get_or_init(|| {
            WindowLayoutVariable::body_fingerprint_entries()
                .iter()
                .map(|&(sym_id, mode)| ResolvedBodyFingerprintEntry {
                    sym_id,
                    slot: neovm_edit::buffer::buffer::lookup_buffer_slot_by_sym_id(sym_id)
                        .map(|info| info.offset),
                    mode,
                })
                .collect::<Vec<_>>()
                .into_boxed_slice()
        })
        .as_ref()
}

struct RedisplayLispReentryGuard<'a>(&'a mut Context);

impl Drop for RedisplayLispReentryGuard<'_> {
    #[inline]
    fn drop(&mut self) {
        self.0.display_var_fingerprint_memo.exit_lisp_reentry();
    }
}

/// RAII scope guard that activates [`DisplayVarFingerprintMemo`] for the
/// duration of a redisplay signature capture or redisplay pass.
#[doc(hidden)]
pub struct DisplayVarFingerprintMemoGuard<'a> {
    memo: &'a DisplayVarFingerprintMemo,
    active_flag: &'a AtomicBool,
}

impl Drop for DisplayVarFingerprintMemoGuard<'_> {
    #[inline]
    fn drop(&mut self) {
        self.memo.exit(self.active_flag);
    }
}

#[inline]
fn fingerprint_hash_seed() -> u64 {
    static SEED: OnceLock<u64> = OnceLock::new();
    *SEED.get_or_init(|| {
        let mut h = RandomState::new().build_hasher();
        h.write_u64(0x9e37_79b9_7f4a_7c15);
        h.finish() | 1
    })
}

/// Fast per-process-randomized 64-bit folded-multiply word mixer (`wyhash` /
/// `foldhash` style). Keeps each word mix to a single 128-bit multiply-xor-fold
/// (~4 instructions inline) with zero byte-buffering state machine overhead.
struct WordMixer {
    state: u64,
}

impl WordMixer {
    const K1: u64 = 0x2d35_8dcc_aa6c_78a5;
    const K2: u64 = 0x8bb8_4b93_962e_acc9;
    const K3: u64 = 0xa076_1d64_78bd_642f;

    #[inline(always)]
    fn new() -> Self {
        Self {
            state: fingerprint_hash_seed(),
        }
    }

    #[inline(always)]
    fn fold_mul(a: u64, b: u64) -> u64 {
        let wide = (a as u128).wrapping_mul(b as u128);
        (wide as u64) ^ ((wide >> 64) as u64)
    }

    #[inline(always)]
    fn mix_u64(&mut self, word: u64) {
        self.state = Self::fold_mul(self.state ^ word, Self::K1);
    }

    #[inline(always)]
    fn mix_u64_k2(&mut self, word: u64) {
        self.state = Self::fold_mul(self.state ^ word, Self::K2);
    }

    #[inline(always)]
    fn mix_u64_k3(&mut self, word: u64) {
        self.state = Self::fold_mul(self.state ^ word, Self::K3);
    }

    #[inline(always)]
    fn mix_tag_u64(&mut self, tag: u8, word: u64) {
        self.state = Self::fold_mul(self.state ^ (tag as u64), Self::K2);
        self.state = Self::fold_mul(self.state ^ word, Self::K1);
    }

    #[inline]
    fn mix_bytes(&mut self, bytes: &[u8]) {
        self.mix_u64(bytes.len() as u64);
        let mut chunks = bytes.chunks_exact(8);
        for chunk in &mut chunks {
            let word = u64::from_le_bytes([
                chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
            ]);
            self.mix_u64(word);
        }
        let rem = chunks.remainder();
        if !rem.is_empty() {
            let mut tail = [0u8; 8];
            tail[..rem.len()].copy_from_slice(rem);
            self.mix_u64(u64::from_le_bytes(tail));
        }
    }

    #[inline(always)]
    fn finish(self) -> u64 {
        Self::fold_mul(self.state, Self::K2)
    }
}

impl Hasher for WordMixer {
    #[inline]
    fn finish(&self) -> u64 {
        Self::fold_mul(self.state, Self::K2)
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        self.mix_bytes(bytes);
    }

    #[inline(always)]
    fn write_u8(&mut self, i: u8) {
        self.mix_u64(i as u64);
    }

    #[inline(always)]
    fn write_u32(&mut self, i: u32) {
        self.mix_u64(i as u64);
    }

    #[inline(always)]
    fn write_u64(&mut self, i: u64) {
        self.mix_u64(i);
    }

    #[inline(always)]
    fn write_usize(&mut self, i: usize) {
        self.mix_u64(i as u64);
    }

    #[inline(always)]
    fn write_i64(&mut self, i: i64) {
        self.mix_u64(i as u64);
    }
}

struct StructuralHasher {
    hasher: WordMixer,
    remaining_nodes: usize,
    remaining_string_bytes: usize,
}

impl StructuralHasher {
    #[inline]
    fn new() -> Self {
        Self {
            hasher: WordMixer::new(),
            remaining_nodes: DISPLAY_VAR_FINGERPRINT_MAX_NODES,
            remaining_string_bytes: DISPLAY_VAR_FINGERPRINT_MAX_STRING_BYTES,
        }
    }

    #[inline(always)]
    fn from_state(state: u64, remaining_nodes: usize) -> Self {
        Self {
            hasher: WordMixer { state },
            remaining_nodes,
            remaining_string_bytes: DISPLAY_VAR_FINGERPRINT_MAX_STRING_BYTES,
        }
    }

    #[inline(always)]
    fn state(&self) -> u64 {
        self.hasher.state
    }

    #[inline(always)]
    fn is_fast_immediate(value: Value) -> bool {
        value.is_fixnum()
            || value.is_bare_symbol()
            || value.is_nil()
            || value.is_t()
            || value.is_unbound()
    }

    #[inline(always)]
    fn charge_node(&mut self) -> Result<(), ()> {
        if self.remaining_nodes == 0 {
            return Err(());
        }
        self.remaining_nodes -= 1;
        Ok(())
    }

    #[inline(always)]
    fn charge_string_bytes(&mut self, len: usize) -> Result<(), ()> {
        if len > self.remaining_string_bytes {
            return Err(());
        }
        self.remaining_string_bytes -= len;
        Ok(())
    }

    #[inline(always)]
    fn write_u8(&mut self, tag: u8) {
        self.hasher.mix_u64(tag as u64);
    }

    #[inline(always)]
    fn write_tag_u64(&mut self, tag: u8, word: u64) {
        self.hasher.mix_tag_u64(tag, word);
    }

    #[inline(always)]
    fn finish(self) -> u64 {
        self.hasher.finish()
    }

    #[inline]
    fn hash_value<const OBSERVE: bool>(&mut self, value: Value, depth: usize) -> Result<(), ()> {
        if depth > DISPLAY_VAR_FINGERPRINT_MAX_DEPTH {
            return Err(());
        }
        self.charge_node()?;

        // Fast-path immediate values (`nil`, `t`, `unbound`, bare symbols,
        // fixnums): their tagged `Value::bits()` uniquely encodes both tag and
        // payload with zero heap indirection or enum decoding.
        if Self::is_fast_immediate(value) {
            self.write_tag_u64(0x01, value.bits() as u64);
            return Ok(());
        }

        // Fast-path cons chains/alists (e.g. `fringe-cursor-alist`,
        // `fringe-indicator-alist`, `buffer-invisibility-spec`) without
        // decoding `ValueKind` or recursing on immediate cars/cdrs.
        if value.is_cons() {
            return self.hash_cons::<OBSERVE>(value, depth);
        }

        self.hash_value_non_cons_slow::<OBSERVE>(value, depth)
    }

    #[inline(never)]
    fn hash_value_non_cons_slow<const OBSERVE: bool>(
        &mut self,
        value: Value,
        depth: usize,
    ) -> Result<(), ()> {
        match value.kind() {
            ValueKind::Nil
            | ValueKind::T
            | ValueKind::Fixnum(_)
            | ValueKind::Symbol(_)
            | ValueKind::Unbound => {
                self.write_tag_u64(0x01, value.bits() as u64);
                Ok(())
            }
            ValueKind::Float => {
                let bits = value.as_number_f64().ok_or(())?.to_bits();
                self.write_tag_u64(0x04, bits);
                Ok(())
            }
            ValueKind::Subr(sym_id) => {
                self.write_tag_u64(0x06, sym_id.to_raw() as u64);
                Ok(())
            }
            ValueKind::String => {
                let string = value.as_lisp_string().ok_or(())?;
                let bytes = string.as_bytes();
                self.charge_string_bytes(bytes.len())?;
                self.write_u8(0x08);
                string.is_multibyte().hash(&mut self.hasher);
                bytes.len().hash(&mut self.hasher);
                self.hasher.write(bytes);

                let intervals = string.intervals();
                if intervals.is_empty() {
                    self.write_u8(0x00);
                    Ok(())
                } else {
                    self.write_u8(0x01);
                    intervals.mutation_tick().hash(&mut self.hasher);
                    let mut failed = false;
                    intervals.for_each_interval_from_char_pos(
                        CharPos0::new(0),
                        |start, end, plist| {
                            if self.charge_node().is_err() {
                                failed = true;
                                return false;
                            }
                            start.hash(&mut self.hasher);
                            end.hash(&mut self.hasher);
                            if self
                                .hash_interval_plist::<OBSERVE>(plist, depth + 1)
                                .is_err()
                            {
                                failed = true;
                                return false;
                            }
                            true
                        },
                    );
                    if failed { Err(()) } else { Ok(()) }
                }
            }
            ValueKind::Cons => self.hash_cons::<OBSERVE>(value, depth),
            ValueKind::Veclike(veclike) => match veclike {
                VecLikeType::Vector => {
                    let items = value.as_vector_data().ok_or(())?;
                    self.write_u8(0x10);
                    items.len().hash(&mut self.hasher);
                    for item in items {
                        self.hash_value::<OBSERVE>(item, depth + 1)?;
                    }
                    Ok(())
                }
                VecLikeType::Record => {
                    let items = value.as_record_data().ok_or(())?;
                    self.write_u8(0x11);
                    items.len().hash(&mut self.hasher);
                    for item in items {
                        self.hash_value::<OBSERVE>(item, depth + 1)?;
                    }
                    Ok(())
                }
                VecLikeType::CharTable => {
                    let table = value.as_char_table_obj().ok_or(())?;
                    self.write_u8(0x12);
                    self.hash_value::<OBSERVE>(table.defalt(), depth + 1)?;
                    self.hash_value::<OBSERVE>(table.parent(), depth + 1)?;
                    self.hash_value::<OBSERVE>(table.purpose(), depth + 1)?;
                    self.hash_value::<OBSERVE>(table.ascii(), depth + 1)?;
                    let extras = table.extras.as_slice();
                    extras.len().hash(&mut self.hasher);
                    for extra in extras {
                        self.hash_value::<OBSERVE>(*extra, depth + 1)?;
                    }
                    let contents_len = table.contents_len();
                    contents_len.hash(&mut self.hasher);
                    for idx in 0..contents_len {
                        if let Some(slot) = table.content(idx)
                            && !slot.is_nil()
                        {
                            idx.hash(&mut self.hasher);
                            self.hash_value::<OBSERVE>(slot, depth + 1)?;
                        }
                    }
                    self.write_u8(0xFF);
                    Ok(())
                }
                VecLikeType::SubCharTable => {
                    let sub = value.as_sub_char_table_obj().ok_or(())?;
                    self.write_u8(0x13);
                    sub.depth.hash(&mut self.hasher);
                    sub.min_char.hash(&mut self.hasher);
                    let contents = sub.contents.as_slice();
                    contents.len().hash(&mut self.hasher);
                    for (idx, slot) in contents.iter().enumerate() {
                        if !slot.is_nil() {
                            idx.hash(&mut self.hasher);
                            self.hash_value::<OBSERVE>(*slot, depth + 1)?;
                        }
                    }
                    self.write_u8(0xFF);
                    Ok(())
                }
                VecLikeType::Bignum => {
                    let big = value.as_bignum().ok_or(())?;
                    self.write_u8(0x14);
                    big.hash(&mut self.hasher);
                    Ok(())
                }
                VecLikeType::Subr => {
                    let sym_id = value.as_subr_id().ok_or(())?;
                    self.write_u8(0x15);
                    sym_id.to_raw().hash(&mut self.hasher);
                    Ok(())
                }
                VecLikeType::SymbolWithPos => {
                    let sym = value.as_symbol_with_pos_sym_unobserved().ok_or(())?;
                    let pos = value.as_symbol_with_pos_pos().ok_or(())?;
                    self.write_u8(0x16);
                    pos.hash(&mut self.hasher);
                    self.hash_value::<OBSERVE>(sym, depth + 1)
                }
                // Mutable, stateful, opaque, or callable objects fail closed so
                // internal mutations can never masquerade as unchanged layout.
                VecLikeType::Marker
                | VecLikeType::Overlay
                | VecLikeType::Finalizer
                | VecLikeType::UserPtr
                | VecLikeType::Process
                | VecLikeType::Frame
                | VecLikeType::Window
                | VecLikeType::BoolVector
                | VecLikeType::Buffer
                | VecLikeType::HashTable
                | VecLikeType::Obarray
                | VecLikeType::Terminal
                | VecLikeType::WindowConfiguration
                | VecLikeType::Xwidget
                | VecLikeType::XwidgetView
                | VecLikeType::Thread
                | VecLikeType::Mutex
                | VecLikeType::CondVar
                | VecLikeType::ModuleFunction
                | VecLikeType::TsNode
                | VecLikeType::TsParser
                | VecLikeType::TsCompiledQuery
                | VecLikeType::Sqlite
                | VecLikeType::Lambda
                | VecLikeType::Font
                | VecLikeType::FontSpec
                | VecLikeType::FontEntity
                | VecLikeType::Macro
                | VecLikeType::ByteCode
                | VecLikeType::Timer
                | VecLikeType::SurfaceHandle
                | VecLikeType::VideoHandle => Err(()),
            },
            ValueKind::Unknown => Err(()),
        }
    }

    #[inline(always)]
    fn read_cons_car<const OBSERVE: bool>(cell: Value) -> Value {
        if OBSERVE {
            cell.cons_car()
        } else {
            // SAFETY: callers only invoke `hash_cons` after proving `cell.is_cons()`,
            // and `OBSERVE == false` only runs after checking `!reads_need_observation()`.
            unsafe { cell.cons_car_unobserved_unchecked() }
        }
    }

    #[inline(always)]
    fn read_cons_cdr<const OBSERVE: bool>(cell: Value) -> Value {
        if OBSERVE {
            cell.cons_cdr()
        } else {
            // SAFETY: callers only invoke `hash_cons` after proving `cell.is_cons()`,
            // and `OBSERVE == false` only runs after checking `!reads_need_observation()`.
            unsafe { cell.cons_cdr_unobserved_unchecked() }
        }
    }

    #[inline]
    fn hash_cons<const OBSERVE: bool>(&mut self, value: Value, depth: usize) -> Result<(), ()> {
        let next_depth = depth + 1;
        if next_depth > DISPLAY_VAR_FINGERPRINT_MAX_DEPTH {
            return Err(());
        }
        self.write_u8(0x09);
        let mut current = value;
        loop {
            let car = Self::read_cons_car::<OBSERVE>(current);
            self.hash_cons_car::<OBSERVE>(car, next_depth)?;
            let next = Self::read_cons_cdr::<OBSERVE>(current);
            if next.is_cons() {
                self.charge_node()?;
                current = next;
                continue;
            }
            return self.hash_cons_tail::<OBSERVE>(next, next_depth);
        }
    }

    fn hash_interval_plist<const OBSERVE: bool>(
        &mut self,
        plist: BorrowedIntervalPlist<'_>,
        depth: usize,
    ) -> Result<(), ()> {
        if let Some(atom) = plist.atom() {
            return self.hash_value::<OBSERVE>(atom, depth);
        }
        let next_depth = depth + 1;
        if next_depth > DISPLAY_VAR_FINGERPRINT_MAX_DEPTH {
            return Err(());
        }
        self.charge_node()?;
        self.write_u8(0x09);
        // The shared node budget limits even a cyclic live spine.
        for (car, tail) in plist.spine_cells() {
            self.hash_cons_car::<OBSERVE>(car, next_depth)?;
            if let Some(tail) = tail {
                return self.hash_cons_tail::<OBSERVE>(tail, next_depth);
            }
            self.charge_node()?;
        }
        Err(())
    }

    #[inline(always)]
    fn hash_cons_car<const OBSERVE: bool>(&mut self, car: Value, depth: usize) -> Result<(), ()> {
        if Self::is_fast_immediate(car) {
            self.charge_node()?;
            self.hasher.mix_u64_k2(car.bits() as u64);
            Ok(())
        } else if car.is_cons() {
            self.charge_node()?;
            self.write_u8(0x0A);
            self.hash_cons::<OBSERVE>(car, depth)
        } else {
            self.write_u8(0x0A);
            self.hash_value::<OBSERVE>(car, depth)
        }
    }

    #[inline(always)]
    fn hash_cons_tail<const OBSERVE: bool>(&mut self, tail: Value, depth: usize) -> Result<(), ()> {
        if tail.is_nil() {
            self.write_u8(0x0B);
            Ok(())
        } else if Self::is_fast_immediate(tail) {
            self.charge_node()?;
            self.hasher.mix_u64_k3(tail.bits() as u64);
            Ok(())
        } else {
            self.write_u8(0x0C);
            self.hash_value::<OBSERVE>(tail, depth)
        }
    }
}

/// Returns `true` iff `value` is a provably immutable leaf value that cannot
/// be mutated in place by any Lisp primitive or JIT inline store.
#[inline]
fn is_provably_immutable_value(value: Value) -> bool {
    if StructuralHasher::is_fast_immediate(value) {
        return true;
    }
    match value.kind() {
        ValueKind::Nil
        | ValueKind::T
        | ValueKind::Fixnum(_)
        | ValueKind::Symbol(_)
        | ValueKind::Unbound
        | ValueKind::Float
        | ValueKind::Subr(_) => true,
        ValueKind::Veclike(veclike) => match veclike {
            VecLikeType::Bignum | VecLikeType::Subr => true,
            VecLikeType::Vector
            | VecLikeType::Record
            | VecLikeType::CharTable
            | VecLikeType::SubCharTable
            | VecLikeType::SymbolWithPos
            | VecLikeType::Marker
            | VecLikeType::Overlay
            | VecLikeType::Finalizer
            | VecLikeType::UserPtr
            | VecLikeType::Process
            | VecLikeType::Frame
            | VecLikeType::Window
            | VecLikeType::BoolVector
            | VecLikeType::Buffer
            | VecLikeType::HashTable
            | VecLikeType::Obarray
            | VecLikeType::Terminal
            | VecLikeType::WindowConfiguration
            | VecLikeType::Xwidget
            | VecLikeType::XwidgetView
            | VecLikeType::Thread
            | VecLikeType::Mutex
            | VecLikeType::CondVar
            | VecLikeType::ModuleFunction
            | VecLikeType::TsNode
            | VecLikeType::TsParser
            | VecLikeType::TsCompiledQuery
            | VecLikeType::Sqlite
            | VecLikeType::Lambda
            | VecLikeType::Font
            | VecLikeType::FontSpec
            | VecLikeType::FontEntity
            | VecLikeType::Macro
            | VecLikeType::ByteCode
            | VecLikeType::Timer
            | VecLikeType::SurfaceHandle
            | VecLikeType::VideoHandle => false,
        },
        ValueKind::String | ValueKind::Cons | ValueKind::Unknown => false,
    }
}

#[inline]
fn is_tier2_immutable_entry(mode: DisplayVarBodyFingerprintMode, value: Option<Value>) -> bool {
    match mode {
        DisplayVarBodyFingerprintMode::Excluded
        | DisplayVarBodyFingerprintMode::TruthyOnly
        | DisplayVarBodyFingerprintMode::CharTableIdentityAndTick => true,
        DisplayVarBodyFingerprintMode::StructuralValue => {
            value.is_none_or(is_provably_immutable_value)
        }
    }
}

#[inline]
fn hash_body_entry<const OBSERVE: bool>(
    hasher: &mut StructuralHasher,
    mode: DisplayVarBodyFingerprintMode,
    value: Option<Value>,
    cur_char_table_revision: CharTableLayoutRevision,
) -> bool {
    match mode {
        DisplayVarBodyFingerprintMode::Excluded => true,
        DisplayVarBodyFingerprintMode::TruthyOnly => {
            let tag = match value {
                None => 0u8,
                Some(v) if v.is_nil() => 1u8,
                Some(_) => 2u8,
            };
            hasher.write_u8(tag);
            true
        }
        DisplayVarBodyFingerprintMode::StructuralValue => match value {
            None => {
                hasher.write_u8(0x00);
                true
            }
            Some(v) => {
                hasher.write_u8(0x01);
                hasher.hash_value::<OBSERVE>(v, 0).is_ok()
            }
        },
        DisplayVarBodyFingerprintMode::CharTableIdentityAndTick => match value {
            None => {
                hasher.write_u8(0x00);
                true
            }
            Some(v) if v.is_nil() => {
                hasher.write_u8(0x01);
                true
            }
            Some(v) => {
                hasher.write_u8(0x02);
                v.bits().hash(&mut hasher.hasher);
                cur_char_table_revision.hash(&mut hasher.hasher);
                true
            }
        },
    }
}

/// Fingerprint a single Lisp value under the bounded structural hasher.
///
/// Exposed for unit testing of cap, cycle, and unknown-kind fail-closed
/// behavior.
#[doc(hidden)]
pub fn fingerprint_display_var_value(value: Value) -> DisplayVarFingerprint {
    let mut hasher = StructuralHasher::new();
    let ok = if neovm_value::tagged::collection_reads::reads_need_observation() {
        hasher.hash_value::<true>(value, 0).is_ok()
    } else {
        hasher.hash_value::<false>(value, 0).is_ok()
    };
    if ok {
        DisplayVarFingerprint::Cached(hasher.finish())
    } else {
        DisplayVarFingerprint::Uncacheable
    }
}

impl Context {
    /// Activate the per-pass [`DisplayVarFingerprintMemo`] for the lifetime of
    /// the returned guard. Nested guards share the active memo and clear it on
    /// outermost entry and exit.
    #[inline]
    #[doc(hidden)]
    pub fn enter_display_var_fingerprint_memo(&self) -> DisplayVarFingerprintMemoGuard<'_> {
        self.display_var_fingerprint_memo
            .enter(&self.display_var_fingerprint_memo_active);
        DisplayVarFingerprintMemoGuard {
            memo: &self.display_var_fingerprint_memo,
            active_flag: &self.display_var_fingerprint_memo_active,
        }
    }

    #[inline]
    pub(crate) fn enter_display_var_fingerprint_memo_raw(&self) {
        self.display_var_fingerprint_memo
            .enter(&self.display_var_fingerprint_memo_active);
    }

    #[inline]
    pub(crate) fn exit_display_var_fingerprint_memo_raw(&self) {
        self.display_var_fingerprint_memo
            .exit(&self.display_var_fingerprint_memo_active);
    }

    /// Invalidate both Tier 1 (per-pass) and Tier 2 (immutable-prefix) memos.
    ///
    /// Called on display-var writes, `defvaralias` / `make-variable-buffer-local`
    /// transitions, owner switches, and thread-local `Context` installs.
    #[inline]
    #[doc(hidden)]
    pub fn invalidate_display_var_fingerprint_memo(&self) {
        self.display_var_fingerprint_memo.invalidate();
    }

    /// Invalidate ONLY the Tier 1 per-pass memo while keeping Tier 2's
    /// incremental immutable-prefix cache warm across non-display edits,
    /// overlay mutations, and redisplay invalidations.
    #[inline]
    #[doc(hidden)]
    pub fn invalidate_display_var_fingerprint_pass_memo(&self) {
        self.display_var_fingerprint_memo.invalidate_pass_only();
    }

    /// Inspect the cached Tier 2 `recheck_len` for `buffer_id`, or `None` if
    /// Tier 2 does not currently hold a valid entry for `buffer_id`.
    #[cfg(any(test, feature = "test-support", feature = "redisplay-test-policy"))]
    #[doc(hidden)]
    pub fn display_var_fingerprint_tier2_recheck_len_for_test(
        &self,
        buffer_id: BufferId,
    ) -> Option<usize> {
        let buffer = self.edit.buffers.get(buffer_id)?;
        let hit = self
            .display_var_fingerprint_memo
            .get_immutable_prefix(buffer_id, buffer.display_var_write_epoch())?;
        Some(hit.recheck_len)
    }

    /// Whether `value` is a mapped (pdump) cons cell on this Context's heap.
    #[cfg(any(test, feature = "test-support", feature = "redisplay-test-policy"))]
    #[doc(hidden)]
    pub fn is_mapped_cons_value_for_test(&self, value: Value) -> bool {
        self.tagged_heap.is_mapped_cons_value(value)
    }

    /// Whether the named symbol's function cell is a JIT-compiled bytecode
    /// function.
    #[cfg(any(test, feature = "test-support", feature = "redisplay-test-policy"))]
    #[doc(hidden)]
    pub fn jit_function_compiled_for_test(&self, name: &str) -> bool {
        #[cfg(feature = "jit")]
        {
            use crate::emacs_core::bytecode::value_api::TaggedValueBytecodeExt;
            use crate::emacs_core::jit::RuntimeStateTieringExt;
            let Some(func) = self.obarray.symbol_function(name) else {
                return false;
            };
            let Some(bc) = func.get_bytecode_data() else {
                return false;
            };
            crate::emacs_core::bytecode::ByteCodeFunctionExt::jit_runtime(bc)
                .compiled_id()
                .is_some()
        }
        #[cfg(not(feature = "jit"))]
        {
            let _ = name;
            false
        }
    }

    /// Process-wide count of JIT inline heap stores emitted in debug builds.
    #[cfg(all(
        feature = "jit",
        debug_assertions,
        any(test, feature = "test-support", feature = "redisplay-test-policy")
    ))]
    #[doc(hidden)]
    pub fn jit_inline_heap_stores_emitted_for_test() -> usize {
        crate::emacs_core::jit::compile::heap_inline::INLINE_HEAP_STORES_EMITTED
            .load(Ordering::Relaxed)
    }

    /// Number of Tier 2 immutable-prefix memo hits observed on this Context.
    #[cfg(any(test, feature = "test-support", feature = "redisplay-test-policy"))]
    #[doc(hidden)]
    pub fn display_var_fingerprint_tier2_hits_for_test(&self) -> u64 {
        self.display_var_fingerprint_memo
            .tier2_hits
            .load(Ordering::Relaxed)
    }

    /// Run `f` while structurally suspending and invalidating the per-pass
    /// display-variable fingerprint memo if a redisplay pass is active.
    ///
    /// Outside a redisplay pass this compiles down to a single relaxed load and
    /// branch on `display_var_fingerprint_memo_active == false` with zero
    /// pointer indirection.
    #[inline(always)]
    pub(crate) fn with_redisplay_lisp_reentry<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        if !self
            .display_var_fingerprint_memo_active
            .load(Ordering::Relaxed)
        {
            return f(self);
        }
        self.with_redisplay_lisp_reentry_slow(f)
    }

    #[cold]
    #[inline(never)]
    fn with_redisplay_lisp_reentry_slow<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        self.display_var_fingerprint_memo.enter_lisp_reentry();
        let guard = RedisplayLispReentryGuard(self);
        f(guard.0)
    }

    /// Compute the fail-closed structural fingerprint of every body-affecting
    /// [`WindowLayoutVariable`] visible in `buffer_id`.
    ///
    /// Returns [`DisplayVarFingerprint::Uncacheable`] when `buffer_id` is
    /// missing or when any participating display variable exceeds the bounded
    /// structural hash caps, contains a cycle, or holds an unhashable value
    /// kind.
    pub fn buffer_display_var_fingerprint(&self, buffer_id: BufferId) -> DisplayVarFingerprint {
        if neovm_value::tagged::collection_reads::reads_need_observation() {
            self.buffer_display_var_fingerprint_inner::<true>(buffer_id)
        } else {
            self.buffer_display_var_fingerprint_inner::<false>(buffer_id)
        }
    }

    /// Returns `true` iff `value` is a finite cons graph (within depth/node
    /// caps) whose every cons cell lives in the mapped pdump image (so every
    /// `setcar`/`setcdr` — including JIT inline stores — passes through
    /// `note_heap_write_slow`) and whose every non-cons leaf is provably
    /// immutable.
    ///
    /// Registers each visited mapped cons cell in the mapped-cons display watch
    /// Bloom filter so any future mutation bumps
    /// `display_watched_mapped_cons_epoch()`.
    fn is_mapped_display_cons_graph<const OBSERVE: bool>(&self, value: Value) -> bool {
        let mut rem_nodes = DISPLAY_VAR_FINGERPRINT_MAX_NODES;
        self.is_mapped_display_cons_graph_inner::<OBSERVE>(value, 0, &mut rem_nodes)
    }

    fn is_mapped_display_cons_graph_inner<const OBSERVE: bool>(
        &self,
        value: Value,
        depth: usize,
        rem_nodes: &mut usize,
    ) -> bool {
        if depth > DISPLAY_VAR_FINGERPRINT_MAX_DEPTH || *rem_nodes == 0 {
            return false;
        }
        let mut current = value;
        loop {
            if *rem_nodes == 0 || !self.tagged_heap.is_mapped_cons_value(current) {
                return false;
            }
            *rem_nodes -= 1;
            neovm_value::tagged::gc::watch_mapped_display_cons_addr(
                current.bits() & !neovm_value::tagged::value::TAG_MASK,
            );
            let car = StructuralHasher::read_cons_car::<OBSERVE>(current);
            if !is_provably_immutable_value(car) {
                if !car.is_cons()
                    || !self.is_mapped_display_cons_graph_inner::<OBSERVE>(
                        car,
                        depth + 1,
                        rem_nodes,
                    )
                {
                    return false;
                }
            }
            let next = StructuralHasher::read_cons_cdr::<OBSERVE>(current);
            if next.is_nil() {
                return true;
            }
            if next.is_cons() {
                current = next;
                continue;
            }
            return is_provably_immutable_value(next);
        }
    }

    fn buffer_display_var_fingerprint_inner<const OBSERVE: bool>(
        &self,
        buffer_id: BufferId,
    ) -> DisplayVarFingerprint {
        let cur_char_table_revision = current_char_table_layout_revision();
        let cur_mapped_cons_epoch = neovm_value::tagged::gc::display_watched_mapped_cons_epoch();
        let epochs_valid = self.display_var_fingerprint_memo.sync_epochs(
            self.display_var_change_count,
            cur_char_table_revision,
            cur_mapped_cons_epoch,
        );
        let Some(buffer) = self.edit.buffers.get(buffer_id) else {
            return DisplayVarFingerprint::Uncacheable;
        };
        let buffer_var_epoch = buffer.display_var_write_epoch();
        let memo_active = self
            .display_var_fingerprint_memo_active
            .load(Ordering::Relaxed);
        if epochs_valid
            && memo_active
            && let Some(cached) = self
                .display_var_fingerprint_memo
                .get_pass(buffer_id, buffer_var_epoch)
        {
            return cached;
        }
        let entries = resolved_body_fingerprint_entries();

        // Tier 2 fast path: reuse the cached immutable-prefix digest and
        // re-read + structurally walk ONLY the buffer's mutable/aliased vars.
        if epochs_valid
            && let Some(hit) = self
                .display_var_fingerprint_memo
                .get_immutable_prefix(buffer_id, buffer_var_epoch)
        {
            #[cfg(any(test, feature = "test-support", feature = "redisplay-test-policy"))]
            self.display_var_fingerprint_memo
                .tier2_hits
                .fetch_add(1, Ordering::Relaxed);
            let mut hasher = StructuralHasher::from_state(hit.state, hit.remaining_nodes);
            hasher.write_u8(hit.recheck_len as u8);
            let mut failed = false;
            if hit.recheck_len != 0 {
                for (recheck_pos, &entry_idx) in
                    hit.recheck_indices[..hit.recheck_len].iter().enumerate()
                {
                    let entry = &entries[entry_idx as usize];
                    let value = match entry.slot {
                        Some(slot) => Some(buffer.slot_value(slot)),
                        None if (hit.recheck_nonlocal_mask & (1u8 << recheck_pos)) != 0 => {
                            let owner = &self.owner;
                            self.obarray
                                .value_with(entry.sym_id, move |obarray, id, projection| {
                                    crate::emacs_core::eval::variable_access::VariableView::new(
                                        obarray, owner,
                                    )
                                    .owner_void_value_in_buffer_projected(
                                        Some(buffer),
                                        id,
                                        projection,
                                    )
                                })
                        }
                        None => self.unslotted_variable_value(Some(buffer), entry.sym_id),
                    };
                    hasher.write_u8(entry_idx);
                    if !hash_body_entry::<OBSERVE>(
                        &mut hasher,
                        entry.mode,
                        value,
                        cur_char_table_revision,
                    ) {
                        failed = true;
                        break;
                    }
                }
            }
            let fingerprint = if failed {
                DisplayVarFingerprint::Uncacheable
            } else {
                DisplayVarFingerprint::Cached(hasher.finish())
            };
            #[cfg(debug_assertions)]
            {
                let expected = self.compute_buffer_display_var_fingerprint_full::<OBSERVE>(
                    buffer,
                    buffer_id,
                    buffer_var_epoch,
                    entries,
                    cur_char_table_revision,
                    cur_mapped_cons_epoch,
                    false,
                );
                let matches = match (fingerprint, expected) {
                    (DisplayVarFingerprint::Cached(a), DisplayVarFingerprint::Cached(b)) => a == b,
                    (DisplayVarFingerprint::Uncacheable, DisplayVarFingerprint::Uncacheable) => {
                        true
                    }
                    _ => false,
                };
                debug_assert!(
                    matches,
                    "DisplayVarFingerprint Tier 2 memo hit diverged from full walk for {buffer_id:?}: memo={fingerprint:?} full={expected:?}"
                );
            }
            if memo_active {
                self.display_var_fingerprint_memo.insert_pass(
                    buffer_id,
                    buffer_var_epoch,
                    fingerprint,
                );
            }
            return fingerprint;
        }

        let fingerprint = self.compute_buffer_display_var_fingerprint_full::<OBSERVE>(
            buffer,
            buffer_id,
            buffer_var_epoch,
            entries,
            cur_char_table_revision,
            cur_mapped_cons_epoch,
            true,
        );
        if memo_active {
            self.display_var_fingerprint_memo
                .insert_pass(buffer_id, buffer_var_epoch, fingerprint);
        }
        fingerprint
    }

    fn compute_buffer_display_var_fingerprint_full<const OBSERVE: bool>(
        &self,
        buffer: &neovm_edit::buffer::Buffer,
        buffer_id: BufferId,
        buffer_var_epoch: u64,
        entries: &[ResolvedBodyFingerprintEntry],
        cur_char_table_revision: CharTableLayoutRevision,
        cur_mapped_cons_epoch: u64,
        populate_tier2: bool,
    ) -> DisplayVarFingerprint {
        // Full walk (Tier 2 miss or debug cross-check): Phase A hashes every
        // non-aliased provably immutable / tick-tracked variable and records
        // mutable/aliased indices; Phase B walks those mutable/aliased
        // variables on top of Phase A's state so miss and Tier 2 hit produce
        // identical digests.
        let mut hasher = StructuralHasher::new();
        let mut recheck_buf = [0u8; DISPLAY_VAR_FINGERPRINT_MAX_RECHECK];
        let mut recheck_len = 0usize;
        let mut recheck_nonlocal_mask = 0u8;
        let mut overflow_indices: Vec<u8> = Vec::new();
        debug_assert!(entries.len() < u8::MAX as usize);
        for (idx, entry) in entries.iter().enumerate() {
            let (value, is_nonlocal_unslotted) = match entry.slot {
                Some(slot) => (Some(buffer.slot_value(slot)), false),
                None => {
                    let is_localized = self.obarray.is_localized(entry.sym_id);
                    if let Some(local_binding) = buffer.local_binding(entry.sym_id, is_localized) {
                        (local_binding.as_value(), false)
                    } else {
                        let owner = &self.owner;
                        let val = self.obarray.value_with(
                            entry.sym_id,
                            move |obarray, id, projection| {
                                crate::emacs_core::eval::variable_access::VariableView::new(
                                    obarray, owner,
                                )
                                .owner_void_value_in_buffer_projected(Some(buffer), id, projection)
                            },
                        );
                        (val, true)
                    }
                }
            };
            let is_alias = self.obarray.is_alias_id(entry.sym_id);
            let tier2_immutable = !is_alias
                && (is_tier2_immutable_entry(entry.mode, value)
                    || (entry.mode == DisplayVarBodyFingerprintMode::StructuralValue
                        && value.is_some_and(|v| {
                            v.is_cons() && self.is_mapped_display_cons_graph::<OBSERVE>(v)
                        })));
            if tier2_immutable {
                hasher.write_u8(idx as u8);
                if !hash_body_entry::<OBSERVE>(
                    &mut hasher,
                    entry.mode,
                    value,
                    cur_char_table_revision,
                ) {
                    return DisplayVarFingerprint::Uncacheable;
                }
            } else if recheck_len < DISPLAY_VAR_FINGERPRINT_MAX_RECHECK {
                if !is_alias && is_nonlocal_unslotted {
                    recheck_nonlocal_mask |= 1u8 << recheck_len;
                }
                recheck_buf[recheck_len] = idx as u8;
                recheck_len += 1;
            } else {
                overflow_indices.push(idx as u8);
            }
        }
        if populate_tier2
            && overflow_indices.is_empty()
            && neovm_value::tagged::gc::display_watched_mapped_cons_epoch() == cur_mapped_cons_epoch
        {
            self.display_var_fingerprint_memo.insert_immutable_prefix(
                buffer_id,
                buffer_var_epoch,
                hasher.state(),
                hasher.remaining_nodes,
                &recheck_buf[..recheck_len],
                recheck_nonlocal_mask,
            );
        }
        hasher.write_u8((recheck_len + overflow_indices.len()) as u8);
        for &entry_idx in recheck_buf[..recheck_len]
            .iter()
            .chain(overflow_indices.iter())
        {
            let entry = &entries[entry_idx as usize];
            let value = match entry.slot {
                Some(slot) => Some(buffer.slot_value(slot)),
                None => self.unslotted_variable_value(Some(buffer), entry.sym_id),
            };
            hasher.write_u8(entry_idx);
            if !hash_body_entry::<OBSERVE>(&mut hasher, entry.mode, value, cur_char_table_revision)
            {
                return DisplayVarFingerprint::Uncacheable;
            }
        }
        DisplayVarFingerprint::Cached(hasher.finish())
    }

    /// Compute the reflexive idle-skip fingerprint for `buffer_id` shown in
    /// `window_id` (used exclusively by [`crate::emacs_core::eval::RedisplaySignature`]).
    pub fn buffer_skip_display_var_fingerprint(
        &self,
        window_id: WindowId,
        buffer_id: BufferId,
    ) -> SkipDisplayVarFingerprint {
        match self.buffer_display_var_fingerprint(buffer_id) {
            DisplayVarFingerprint::Cached(hash) => SkipDisplayVarFingerprint::Cached(hash),
            DisplayVarFingerprint::Uncacheable => SkipDisplayVarFingerprint::Fallback {
                display_var_change_count: self.display_var_change_count,
                body_redisplay: self.body_redisplay_revision(window_id, buffer_id),
                char_table_layout_revision: current_char_table_layout_revision(),
            },
        }
    }

    #[inline]
    pub(crate) fn window_display_table_fingerprint_for_value(
        &self,
        window_id: WindowId,
        display_table: Value,
    ) -> DisplayVarFingerprint {
        if display_table.is_nil() {
            return DisplayVarFingerprint::Cached(0);
        }
        let table_bits = display_table.bits() as u64;
        let memo_active = self
            .display_var_fingerprint_memo_active
            .load(Ordering::Relaxed);
        if memo_active
            && let Some(cached) = self
                .display_var_fingerprint_memo
                .get_window_display_table_pass(window_id, table_bits)
        {
            return cached;
        }
        let fingerprint = fingerprint_display_var_value(display_table);
        if memo_active {
            self.display_var_fingerprint_memo
                .insert_window_display_table_pass(window_id, table_bits, fingerprint);
        }
        fingerprint
    }

    /// Compute the fail-closed structural fingerprint of a buffer's effective
    /// `face-remapping-alist`, mirroring `resolve_single_layout_var`'s
    /// precedence (owner display binding -> ungated `Buffer::buffer_local_value_id`
    /// -> `value_in_buffer`) so both Lisp `make-local-variable`/`setq`,
    /// direct `Buffer::set_buffer_local`, and in-place `setcar`/`setcdr`
    /// mutations are detected without retaining raw unrooted `Value` bits.
    pub fn buffer_face_remapping_alist_fingerprint(
        &self,
        buffer_id: BufferId,
    ) -> DisplayVarFingerprint {
        let Some(buffer) = self.edit.buffers.get(buffer_id) else {
            return DisplayVarFingerprint::Uncacheable;
        };
        let sym_id = WindowLayoutVariable::FaceRemappingAlist.sym_id();
        let vars = self.variables();
        let value = vars
            .owner_display_binding_in_buffer(Some(buffer), sym_id)
            .unwrap_or_else(|| {
                buffer
                    .buffer_local_value_id(sym_id)
                    .or_else(|| vars.value_in_buffer(Some(buffer), sym_id))
            })
            .unwrap_or(Value::NIL);
        if value.is_nil() {
            return DisplayVarFingerprint::Cached(0);
        }
        fingerprint_display_var_value(value)
    }

    /// Compute the fail-closed structural fingerprint of a window's local
    /// `display-table` (`set-window-display-table`), catching both table
    /// replacement and in-place `aset` mutations (including inner glyph vectors).
    pub fn window_display_table_fingerprint(
        &self,
        frame_id: FrameId,
        window_id: WindowId,
    ) -> DisplayVarFingerprint {
        let Some(display) = self
            .frames
            .get(frame_id)
            .and_then(|frame| frame.find_window(window_id))
            .and_then(|window| window.display())
        else {
            return DisplayVarFingerprint::Uncacheable;
        };
        self.window_display_table_fingerprint_for_value(window_id, display.display_table)
    }

    /// Frame-agnostic counterpart of [`Self::window_display_table_fingerprint`]
    /// for callers that hold only a [`WindowId`].
    pub fn window_display_table_fingerprint_by_window(
        &self,
        window_id: WindowId,
    ) -> DisplayVarFingerprint {
        let Some(display) = self
            .frames
            .lookup_window(window_id)
            .and_then(|window| window.display())
        else {
            return DisplayVarFingerprint::Uncacheable;
        };
        self.window_display_table_fingerprint_for_value(window_id, display.display_table)
    }

    /// Compute the reflexive idle-skip fingerprint of a window's local
    /// `display-table` for [`crate::emacs_core::eval::RedisplaySignature`],
    /// using an already-resolved `display_table` value.
    #[inline]
    pub(crate) fn window_skip_display_table_fingerprint_for_value(
        &self,
        window_id: WindowId,
        buffer_id: BufferId,
        display_table: Option<Value>,
    ) -> SkipDisplayVarFingerprint {
        let fp = match display_table {
            Some(table) => self.window_display_table_fingerprint_for_value(window_id, table),
            None => DisplayVarFingerprint::Uncacheable,
        };
        match fp {
            DisplayVarFingerprint::Cached(hash) => SkipDisplayVarFingerprint::Cached(hash),
            DisplayVarFingerprint::Uncacheable => SkipDisplayVarFingerprint::Fallback {
                display_var_change_count: self.display_var_change_count,
                body_redisplay: self.body_redisplay_revision(window_id, buffer_id),
                char_table_layout_revision: current_char_table_layout_revision(),
            },
        }
    }

    /// Compute the reflexive idle-skip fingerprint of a window's local
    /// `display-table` for [`crate::emacs_core::eval::RedisplaySignature`].
    pub fn window_skip_display_table_fingerprint(
        &self,
        frame_id: FrameId,
        window_id: WindowId,
        buffer_id: BufferId,
    ) -> SkipDisplayVarFingerprint {
        match self.window_display_table_fingerprint(frame_id, window_id) {
            DisplayVarFingerprint::Cached(hash) => SkipDisplayVarFingerprint::Cached(hash),
            DisplayVarFingerprint::Uncacheable => SkipDisplayVarFingerprint::Fallback {
                display_var_change_count: self.display_var_change_count,
                body_redisplay: self.body_redisplay_revision(window_id, buffer_id),
                char_table_layout_revision: current_char_table_layout_revision(),
            },
        }
    }
}

#[cfg(test)]
#[path = "display_var_fingerprint_test.rs"]
mod tests;
