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
const MEMO_KIND_UNCACHEABLE: u8 = 0;
const MEMO_KIND_CACHED: u8 = 1;

/// Lightweight per-pass direct-mapped memo for [`Context::buffer_display_var_fingerprint`].
///
/// Active ONLY inside a redisplay pass (`DisplayVarFingerprintMemoGuard`,
/// `active_depth > 0`) when no Lisp re-entry is in flight
/// (`lisp_reentry_depth == 0`). Out-of-pass display queries (`vertical-motion`,
/// `posn-*`, `line-move`) always compute a fresh structural walk over the
/// pre-resolved buffer-slot table using [`WordMixer`], so in-place mutations
/// made by JIT-compiled inline stores (`setcar`/`setcdr`/vector `aset`/string
/// `aset`, which skip collection journaling under the default `Observed`
/// journal mode) can never be missed by a stale cross-command memo.
///
/// While a redisplay pass is active, any Lisp re-entry
/// (`Context::with_redisplay_lisp_reentry` at the central eval/apply/funcall
/// doors — including JIT-compiled hooks and `:eval` forms) suspends and
/// invalidates the memo on entry and exit (via a panic-safe `Drop` guard),
/// and Rust-side display-var / char-table / `buffer-swap-text` mutations
/// invalidate via `display_var_change_count`, `char_table_revision`, and
/// explicit [`Self::invalidate`] calls.
///
/// **Parallel / Green VM invariant (latent):** `char_table_revision`
/// (`current_char_table_layout_revision()`) is currently mutator-local. Once
/// parallel/Green execution shares a heap across mutators and permits a
/// foreign mutator to write a char-table concurrently with Main's redisplay
/// pass (outside the World Baton), that revision must be promoted to a
/// World-wide epoch so Main's pass memo cannot miss a foreign char-table
/// mutation.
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
    epoch: AtomicU64,
    display_var_change_count: AtomicU64,
    char_table_revision: AtomicU64,
    slot_epochs: [AtomicU64; DISPLAY_VAR_FINGERPRINT_MEMO_SLOTS],
    slot_buffer_ids: [AtomicU64; DISPLAY_VAR_FINGERPRINT_MEMO_SLOTS],
    slot_hashes: [AtomicU64; DISPLAY_VAR_FINGERPRINT_MEMO_SLOTS],
    slot_kinds: [AtomicU8; DISPLAY_VAR_FINGERPRINT_MEMO_SLOTS],
}

static_assertions::assert_impl_all!(DisplayVarFingerprintMemo: Send, Sync);

impl Default for DisplayVarFingerprintMemo {
    fn default() -> Self {
        Self::new()
    }
}

impl DisplayVarFingerprintMemo {
    pub fn new() -> Self {
        Self {
            active_depth: AtomicU32::new(0),
            lisp_reentry_depth: AtomicU32::new(0),
            epoch: AtomicU64::new(1),
            display_var_change_count: AtomicU64::new(u64::MAX),
            char_table_revision: AtomicU64::new(u64::MAX),
            slot_epochs: std::array::from_fn(|_| AtomicU64::new(0)),
            slot_buffer_ids: std::array::from_fn(|_| AtomicU64::new(0)),
            slot_hashes: std::array::from_fn(|_| AtomicU64::new(0)),
            slot_kinds: std::array::from_fn(|_| AtomicU8::new(MEMO_KIND_UNCACHEABLE)),
        }
    }

    #[inline]
    pub fn invalidate(&self) {
        let next = self.epoch.load(Ordering::Relaxed).wrapping_add(1);
        if next == 0 {
            for slot_epoch in &self.slot_epochs {
                slot_epoch.store(0, Ordering::Relaxed);
            }
            self.epoch.store(1, Ordering::Relaxed);
        } else {
            self.epoch.store(next, Ordering::Relaxed);
        }
    }

    #[inline]
    fn enter(&self, active_flag: &AtomicBool) {
        let prev = self.active_depth.load(Ordering::Relaxed);
        if prev == 0 {
            self.invalidate();
            self.char_table_revision.store(
                current_char_table_layout_revision().raw(),
                Ordering::Relaxed,
            );
            active_flag.store(true, Ordering::Relaxed);
        }
        self.active_depth.store(prev + 1, Ordering::Relaxed);
    }

    #[inline]
    fn exit(&self, active_flag: &AtomicBool) {
        let prev = self.active_depth.load(Ordering::Relaxed);
        if prev == 0 {
            active_flag.store(false, Ordering::Relaxed);
            self.invalidate();
            return;
        }
        let next = prev - 1;
        self.active_depth.store(next, Ordering::Relaxed);
        if next == 0 {
            active_flag.store(false, Ordering::Relaxed);
            self.invalidate();
        }
    }

    #[inline]
    fn enter_lisp_reentry(&self) {
        let prev = self.lisp_reentry_depth.load(Ordering::Relaxed);
        self.lisp_reentry_depth.store(prev + 1, Ordering::Relaxed);
        if prev == 0 {
            self.invalidate();
        }
    }

    #[inline]
    fn exit_lisp_reentry(&self) {
        let prev = self.lisp_reentry_depth.load(Ordering::Relaxed);
        let next = prev.saturating_sub(1);
        self.lisp_reentry_depth.store(next, Ordering::Relaxed);
        if next == 0 {
            self.invalidate();
        }
    }

    #[inline]
    fn get(
        &self,
        buffer_id: BufferId,
        cur_display_var_change_count: u64,
        cur_char_table_revision: CharTableLayoutRevision,
    ) -> Option<DisplayVarFingerprint> {
        if self.active_depth.load(Ordering::Relaxed) == 0
            || self.lisp_reentry_depth.load(Ordering::Relaxed) != 0
        {
            return None;
        }
        let cur_ct = cur_char_table_revision.raw();
        let epochs_match = self.display_var_change_count.load(Ordering::Relaxed)
            == cur_display_var_change_count
            && self.char_table_revision.load(Ordering::Relaxed) == cur_ct;
        if !epochs_match {
            self.invalidate();
            self.display_var_change_count
                .store(cur_display_var_change_count, Ordering::Relaxed);
            self.char_table_revision.store(cur_ct, Ordering::Relaxed);
            return None;
        }
        let idx = (buffer_id.0 as usize) & (DISPLAY_VAR_FINGERPRINT_MEMO_SLOTS - 1);
        if self.slot_epochs[idx].load(Ordering::Relaxed) == self.epoch.load(Ordering::Relaxed)
            && self.slot_buffer_ids[idx].load(Ordering::Relaxed) == buffer_id.0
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
    fn insert(&self, buffer_id: BufferId, fingerprint: DisplayVarFingerprint) {
        if self.active_depth.load(Ordering::Relaxed) == 0
            || self.lisp_reentry_depth.load(Ordering::Relaxed) != 0
        {
            return;
        }
        let idx = (buffer_id.0 as usize) & (DISPLAY_VAR_FINGERPRINT_MEMO_SLOTS - 1);
        self.slot_buffer_ids[idx].store(buffer_id.0, Ordering::Relaxed);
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
        self.slot_epochs[idx].store(self.epoch.load(Ordering::Relaxed), Ordering::Relaxed);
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

    fn hash_value(&mut self, value: Value, depth: usize) -> Result<(), ()> {
        if depth > DISPLAY_VAR_FINGERPRINT_MAX_DEPTH {
            return Err(());
        }
        self.charge_node()?;

        // Fast-path immediate values (`nil`, `t`, `unbound`, bare symbols,
        // fixnums): their tagged `Value::bits()` uniquely encodes both tag and
        // payload with zero heap indirection or enum decoding.
        if value.is_fixnum()
            || value.is_bare_symbol()
            || value.is_nil()
            || value.is_t()
            || value.is_unbound()
        {
            self.write_tag_u64(0x01, value.bits() as u64);
            return Ok(());
        }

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
                            if self.hash_value(plist, depth + 1).is_err() {
                                failed = true;
                                return false;
                            }
                            true
                        },
                    );
                    if failed { Err(()) } else { Ok(()) }
                }
            }
            ValueKind::Cons => {
                self.write_u8(0x09);
                let mut current = value;
                loop {
                    self.write_u8(0x0A);
                    self.hash_value(current.cons_car(), depth + 1)?;
                    let next = current.cons_cdr();
                    match next.kind() {
                        ValueKind::Nil => {
                            self.write_u8(0x0B);
                            return Ok(());
                        }
                        ValueKind::Cons => {
                            self.charge_node()?;
                            current = next;
                        }
                        _ => {
                            self.write_u8(0x0C);
                            return self.hash_value(next, depth + 1);
                        }
                    }
                }
            }
            ValueKind::Veclike(veclike) => match veclike {
                VecLikeType::Vector => {
                    let items = value.as_vector_data().ok_or(())?;
                    self.write_u8(0x10);
                    items.len().hash(&mut self.hasher);
                    for item in items {
                        self.hash_value(item, depth + 1)?;
                    }
                    Ok(())
                }
                VecLikeType::Record => {
                    let items = value.as_record_data().ok_or(())?;
                    self.write_u8(0x11);
                    items.len().hash(&mut self.hasher);
                    for item in items {
                        self.hash_value(item, depth + 1)?;
                    }
                    Ok(())
                }
                VecLikeType::CharTable => {
                    let table = value.as_char_table_obj().ok_or(())?;
                    self.write_u8(0x12);
                    self.hash_value(table.defalt(), depth + 1)?;
                    self.hash_value(table.parent(), depth + 1)?;
                    self.hash_value(table.purpose(), depth + 1)?;
                    self.hash_value(table.ascii(), depth + 1)?;
                    let extras = table.extras.as_slice();
                    extras.len().hash(&mut self.hasher);
                    for extra in extras {
                        self.hash_value(*extra, depth + 1)?;
                    }
                    let contents = table.contents_values();
                    contents.len().hash(&mut self.hasher);
                    for (idx, slot) in contents.into_iter().enumerate() {
                        if !slot.is_nil() {
                            idx.hash(&mut self.hasher);
                            self.hash_value(slot, depth + 1)?;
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
                            self.hash_value(*slot, depth + 1)?;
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
                    self.hash_value(sym, depth + 1)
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
                | VecLikeType::Sqlite
                | VecLikeType::Lambda
                | VecLikeType::Font
                | VecLikeType::Macro
                | VecLikeType::ByteCode
                | VecLikeType::Timer
                | VecLikeType::SurfaceHandle
                | VecLikeType::VideoHandle => Err(()),
            },
            ValueKind::Unknown => Err(()),
        }
    }
}

/// Fingerprint a single Lisp value under the bounded structural hasher.
///
/// Exposed for unit testing of cap, cycle, and unknown-kind fail-closed
/// behavior.
#[doc(hidden)]
pub fn fingerprint_display_var_value(value: Value) -> DisplayVarFingerprint {
    let mut hasher = StructuralHasher::new();
    match hasher.hash_value(value, 0) {
        Ok(()) => DisplayVarFingerprint::Cached(hasher.finish()),
        Err(()) => DisplayVarFingerprint::Uncacheable,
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

    /// Invalidate any cached per-pass buffer display-variable fingerprints.
    ///
    /// Called on every display-var mutation, `invalidate_redisplay()`, and
    /// automatically on every Lisp re-entry while a redisplay pass is active.
    #[inline]
    #[doc(hidden)]
    pub fn invalidate_display_var_fingerprint_memo(&self) {
        self.display_var_fingerprint_memo.invalidate();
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
        let cur_char_table_revision = current_char_table_layout_revision();
        let memo_active = self
            .display_var_fingerprint_memo_active
            .load(Ordering::Relaxed);
        if memo_active
            && let Some(cached) = self.display_var_fingerprint_memo.get(
                buffer_id,
                self.display_var_change_count,
                cur_char_table_revision,
            )
        {
            return cached;
        }
        let Some(buffer) = self.edit.buffers.get(buffer_id) else {
            return DisplayVarFingerprint::Uncacheable;
        };
        let mut hasher = StructuralHasher::new();
        for entry in resolved_body_fingerprint_entries() {
            let value = match entry.slot {
                Some(slot) => Some(buffer.slot_value(slot)),
                None => self.unslotted_variable_value(Some(buffer), entry.sym_id),
            };
            match entry.mode {
                DisplayVarBodyFingerprintMode::Excluded => {}
                DisplayVarBodyFingerprintMode::TruthyOnly => {
                    let tag = match value {
                        None => 0u8,
                        Some(v) if v.is_nil() => 1u8,
                        Some(_) => 2u8,
                    };
                    hasher.write_u8(tag);
                }
                DisplayVarBodyFingerprintMode::StructuralValue => match value {
                    None => hasher.write_u8(0x00),
                    Some(v) => {
                        hasher.write_u8(0x01);
                        if hasher.hash_value(v, 0).is_err() {
                            if memo_active {
                                self.display_var_fingerprint_memo
                                    .insert(buffer_id, DisplayVarFingerprint::Uncacheable);
                            }
                            return DisplayVarFingerprint::Uncacheable;
                        }
                    }
                },
                DisplayVarBodyFingerprintMode::CharTableIdentityAndTick => match value {
                    None => hasher.write_u8(0x00),
                    Some(v) if v.is_nil() => hasher.write_u8(0x01),
                    Some(v) => {
                        hasher.write_u8(0x02);
                        v.bits().hash(&mut hasher.hasher);
                        cur_char_table_revision.hash(&mut hasher.hasher);
                    }
                },
            }
        }
        let fingerprint = DisplayVarFingerprint::Cached(hasher.finish());
        if memo_active {
            self.display_var_fingerprint_memo
                .insert(buffer_id, fingerprint);
        }
        fingerprint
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
        if display.display_table.is_nil() {
            return DisplayVarFingerprint::Cached(0);
        }
        fingerprint_display_var_value(display.display_table)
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
        if display.display_table.is_nil() {
            return DisplayVarFingerprint::Cached(0);
        }
        fingerprint_display_var_value(display.display_table)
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
