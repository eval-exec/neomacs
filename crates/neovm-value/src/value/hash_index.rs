//! The hash index of a Lisp hash table, and the value-native hashes it files
//! keys under.
//!
//! GNU keeps, per entry, the live key object and the hash computed when the
//! entry was made (`h->hash[i]`, `src/fns.c`), and finds a key by
//! `EQ (key, HASH_KEY (h, i)) || (hash == HASH_HASH (h, i) && cmpfn (...))`
//! (`hash_find_with_hash`). The `equal` hash (`sxhash_obj`) looks at no more
//! than `SXHASH_MAX_DEPTH` levels and `SXHASH_MAX_LEN` elements per level, so
//! both insertion and lookup cost a bounded hash with zero heap allocation,
//! and a hit on the very key object costs no structural comparison at all.
//!
//! This index mirrors GNU directly: every [`IndexEntry`] is a 16-byte `Copy`
//! `{ hash: IndexHash, slot: HashSlot }` pointing into
//! `HashTableStorage::slots`, where `HashTableEntry { key: Value, value: Value }`
//! stores the live key and value objects. No structural [`HashKey`] tree is
//! ever materialized per entry.
//!
//! Each entry stores [`IndexHash`], a bijective SplitMix64 mixing of the
//! insertion-time GNU `emacs_uint` hash ([`RawEmacsHash`]). Mixing gives
//! SwissTable (`hashbrown`) full 64-bit avalanche even for low-entropy GNU
//! hashes (such as `113` for `"a"` or `8` for fixnum `10`), while exact
//! inversion lets `internal--hash-table-buckets` recover the original
//! insertion-time `HASH_HASH(h, i)` even after a key is mutated in place —
//! with zero extra per-entry storage and zero extra work on `puthash`.
use super::*;
use crate::hashtab::{
    emacs_hash_char_array, reduce_emacs_uint_to_hash_hash, sxhash_combine, sxhash_eq_fixnum_uint,
};

/// Stable index into [`HashTableStorage::slots`].
///
/// A dedicated newtype prevents mixing slot indices with hashes, counts, or
/// user-defined hash codes at compile time.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct HashSlot(pub(crate) usize);

impl HashSlot {
    #[inline(always)]
    pub const fn index(self) -> usize {
        self.0
    }
}

/// Unmixed 64-bit GNU `emacs_uint` hash computed at key-insertion time.
///
/// Kept distinct from [`IndexHash`] at the type level so a raw low-entropy
/// GNU hash can never be handed directly to `hashbrown` without mixing, and a
/// mixed table hash can never be passed directly to
/// [`reduce_emacs_uint_to_hash_hash`] without unmixing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RawEmacsHash(u64);

/// Bijective 64-bit hash stored in [`IndexEntry`] and passed to `hashbrown`.
///
/// Produced exclusively by [`RawEmacsHash::mix`] and inverted by
/// [`IndexHash::unmix`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(transparent)]
pub struct IndexHash(u64);

// SplitMix64 finalizer multipliers and their exact modular inverses mod 2^64.
const MIX_M1: u64 = 0xbf58_476d_1ce4_e5b9;
const MIX_M2: u64 = 0x94d0_49bb_1331_11eb;
const MIX_M1_INV: u64 = 0x96de_1b17_3f11_9089;
const MIX_M2_INV: u64 = 0x3196_42b2_d24d_8ec3;

const _: () = {
    assert!(MIX_M1.wrapping_mul(MIX_M1_INV) == 1);
    assert!(MIX_M2.wrapping_mul(MIX_M2_INV) == 1);
};

impl RawEmacsHash {
    #[inline(always)]
    pub(crate) const fn new(raw: u64) -> Self {
        Self(raw)
    }

    /// Mix via SplitMix64's bijective finalizer for SwissTable probing.
    #[inline(always)]
    pub(crate) const fn mix(self) -> IndexHash {
        let mut x = self.0;
        x ^= x >> 30;
        x = x.wrapping_mul(MIX_M1);
        x ^= x >> 27;
        x = x.wrapping_mul(MIX_M2);
        x ^= x >> 31;
        IndexHash(x)
    }

    /// Fold to GNU's 32-bit `hash_hash_t` (`HASH_HASH(h, i)`).
    #[inline(always)]
    pub(crate) fn to_diagnostic_u32(self) -> u32 {
        reduce_emacs_uint_to_hash_hash(self.0)
    }
}

impl IndexHash {
    #[inline(always)]
    pub(crate) const fn raw_u64(self) -> u64 {
        self.0
    }

    /// Invert [`RawEmacsHash::mix`] back to the exact insertion-time GNU
    /// `emacs_uint` hash.
    #[inline(always)]
    pub(crate) const fn unmix(self) -> RawEmacsHash {
        let mut x = self.0;
        x ^= (x >> 31) ^ (x >> 62);
        x = x.wrapping_mul(MIX_M2_INV);
        x ^= (x >> 27) ^ (x >> 54);
        x = x.wrapping_mul(MIX_M1_INV);
        x ^= (x >> 30) ^ (x >> 60);
        RawEmacsHash(x)
    }
}

const _: () = {
    assert!(RawEmacsHash::new(0).mix().unmix().0 == 0);
    assert!(RawEmacsHash::new(113).mix().unmix().0 == 113);
    assert!(RawEmacsHash::new(u64::MAX).mix().unmix().0 == u64::MAX);
};

/// GNU `SXHASH_MAX_DEPTH` (src/fns.c): the deepest level `sxhash_obj`
/// examines.
const SXHASH_MAX_DEPTH: u32 = 3;
/// GNU `SXHASH_MAX_LEN` (src/fns.c): elements of a list or vector hashed per
/// level.
const SXHASH_MAX_LEN: usize = 7;

/// Pure constant tags for closure types in `equal` tables: reading a
/// byte-code object's slots would materialize a lazy dump stub, and an
/// interpreted closure's parameter list is parsed on first use.
const BYTECODE_EQUAL_HASH_TAG: u64 = 0x4259_5445;
const LAMBDA_EQUAL_HASH_TAG: u64 = 0x4c41_4d42;

/// One entry of a table's hash index (16 bytes, `Copy`, zero heap allocations).
#[derive(Clone, Copy, Debug)]
pub(super) struct IndexEntry {
    /// The key's bijectively-mixed GNU hash, computed once when the entry was
    /// made (GNU `h->hash[i]`): a resize never re-hashes, and a key mutated
    /// after insertion stays where it was filed and retains its insertion-time
    /// diagnostic hash.
    pub(super) hash: IndexHash,
    /// The entry's slot in the storage's slot vector.
    pub(super) slot: HashSlot,
}

static_assertions::assert_eq_size!(IndexEntry, [usize; 2]);

/// The index of a Lisp hash table: stored hash -> slot.
#[derive(Clone, Debug, Default)]
pub(super) struct HashIndex {
    table: hashbrown::HashTable<IndexEntry>,
}

impl HashIndex {
    pub(super) fn with_capacity(capacity: usize) -> Self {
        Self {
            table: hashbrown::HashTable::with_capacity(capacity),
        }
    }

    pub(super) fn try_with_capacity(capacity: usize) -> Result<Self, crate::error::Flow> {
        let mut index = Self::default();
        index
            .table
            .try_reserve(capacity, |entry| entry.hash.raw_u64())
            .map_err(|_| crate::alloc::memory_exhausted())?;
        Ok(index)
    }

    #[inline]
    pub(super) fn len(&self) -> usize {
        self.table.len()
    }

    #[inline]
    pub(super) fn is_empty(&self) -> bool {
        self.table.is_empty()
    }

    pub(super) fn capacity(&self) -> usize {
        self.table.capacity()
    }

    // Expose the index-only loan to the caller's capacity comparison, while
    // retaining hashbrown's usable-capacity changes when tombstones clear.
    #[inline]
    pub(super) fn clear(&mut self) {
        self.table.clear();
    }

    pub(super) fn reserve(&mut self, additional: usize) {
        self.table.reserve(additional, |entry| entry.hash.raw_u64());
    }

    pub(super) fn iter(&self) -> hashbrown::hash_table::Iter<'_, IndexEntry> {
        self.table.iter()
    }

    /// The entry filed under `hash` that `is_match` accepts.
    #[inline(always)]
    pub(super) fn find(
        &self,
        hash: IndexHash,
        is_match: impl FnMut(&IndexEntry) -> bool,
    ) -> Option<&IndexEntry> {
        self.table.find(hash.raw_u64(), is_match)
    }

    /// Unlink and return the entry filed under `hash` that `is_match`
    /// accepts.
    pub(super) fn remove_matching(
        &mut self,
        hash: IndexHash,
        is_match: impl FnMut(&IndexEntry) -> bool,
    ) -> Option<IndexEntry> {
        match self.table.find_entry(hash.raw_u64(), is_match) {
            Ok(entry) => Some(entry.remove().0),
            Err(_) => None,
        }
    }

    /// File a NEW entry; the caller has established that no entry matches.
    pub(super) fn insert_new(&mut self, hash: IndexHash, slot: HashSlot) {
        self.insert_new_with_growth(hash, slot, &mut |_| {});
    }

    /// Only an absent-key insertion can grow the index. Keep its capacity
    /// observation out of overwrites, and let hashbrown decide whether a
    /// tombstone can be reused instead of forcing an eager reserve.
    /// The shared generic body lets the unmetered reporter erase accounting,
    /// and keeps insertion and its capacity observations visible together.
    #[inline]
    pub(super) fn insert_new_with_growth(
        &mut self,
        hash: IndexHash,
        slot: HashSlot,
        report: &mut impl FnMut(usize),
    ) {
        let before = self.table.capacity();
        self.table
            .insert_unique(hash.raw_u64(), IndexEntry { hash, slot }, |entry| {
                entry.hash.raw_u64()
            });
        let after = self.table.capacity();
        // Byte scaling is needed only when usable capacity increases. This
        // includes tombstone reuse: capacity is items plus growth_left, so
        // testing only whether the table was full would lose existing charges.
        if after > before {
            let before_bytes = before.saturating_mul(size_of::<IndexEntry>());
            let after_bytes = after.saturating_mul(size_of::<IndexEntry>());
            let grown = after_bytes.saturating_sub(before_bytes);
            if grown != 0 {
                report(grown);
            }
        }
    }

    /// Keep the entries `keep` accepts, in iteration order.
    pub(super) fn retain(&mut self, keep: impl FnMut(&mut IndexEntry) -> bool) {
        self.table.retain(keep);
    }

    /// Unlink the entry pointing to `slot` regardless of what hash it was filed
    /// under (fallback for user-defined tables hydrated under a different hash).
    pub(super) fn remove_slot_linear(&mut self, slot: HashSlot) -> bool {
        let mut removed = false;
        self.table.retain(|entry| {
            if !removed && entry.slot == slot {
                removed = true;
                false
            } else {
                true
            }
        });
        removed
    }
}

/// Strip `symbol-with-pos` wrapper to its bare symbol when present, matching
/// GNU `maybe_remove_pos_from_symbol` so hashes never depend on the dynamic
/// value of `symbols-with-pos-enabled`.
#[inline(always)]
fn strip_symbol_pos(value: Value) -> Value {
    if value.is_symbol_with_pos() {
        value.as_symbol_with_pos_sym().unwrap_or(value)
    } else {
        value
    }
}

/// Hash a bignum by sign and machine limbs with zero heap allocation, matching
/// GNU `sxhash_bignum` (src/fns.c).
#[inline]
fn raw_bignum_hash(value: Value) -> u64 {
    if let Some(bignum) = value.as_bignum() {
        let mut hash: u64 = if *bignum < 0 { 1 } else { 0 };
        for limb in bignum.unsigned_abs_ref().limbs() {
            hash = sxhash_combine(hash, limb);
        }
        hash
    } else {
        value.bits() as u64
    }
}

/// GNU `sxhash_bool_vector` (src/fns.c:5462): the size, then the first
/// [`SXHASH_MAX_LEN`] data words. The trailing bits are zero, so `equal`
/// bool-vectors hash alike.
#[inline]
fn raw_bool_vector_hash(nbits: usize, words: &[u64]) -> u64 {
    let mut hash = nbits as u64;
    for &word in words.iter().take(SXHASH_MAX_LEN) {
        hash = sxhash_combine(hash, word);
    }
    hash
}

/// The hash an `eq` table files `value` under (zero allocation, invariant
/// under `symbols-with-pos-enabled`, invertible to GNU `HASH_HASH`).
#[inline(always)]
pub(crate) fn eq_value_hash(value: Value) -> IndexHash {
    let raw = match value.kind() {
        ValueKind::Fixnum(n) => sxhash_eq_fixnum_uint(n as u64),
        _ => strip_symbol_pos(value).bits() as u64,
    };
    RawEmacsHash::new(raw).mix()
}

/// The hash an `eql` table files `value` under (zero allocation, invariant
/// under `symbols-with-pos-enabled`, invertible to GNU `HASH_HASH`).
#[inline(always)]
pub(crate) fn eql_value_hash(value: Value) -> IndexHash {
    let raw = match value.kind() {
        ValueKind::Fixnum(n) => sxhash_eq_fixnum_uint(n as u64),
        ValueKind::Float => value.xfloat().to_bits(),
        ValueKind::Veclike(VecLikeType::Bignum) => raw_bignum_hash(value),
        _ => strip_symbol_pos(value).bits() as u64,
    };
    RawEmacsHash::new(raw).mix()
}

/// The hash a table with built-in test `test` files `value` under.
///
/// Always O(1) bounded and allocation-free, and independent of the dynamic
/// `symbols-with-pos-enabled` flag.
#[inline(always)]
pub(crate) fn value_hash_for_test(value: Value, test: HashTableTest) -> IndexHash {
    match test {
        HashTableTest::Eq => eq_value_hash(value),
        HashTableTest::Eql => eql_value_hash(value),
        HashTableTest::Equal => equal_value_hash(value),
    }
}

/// Whether `wanted` matches `stored` under `Eq` or `Eql`, honoring
/// `symbols-with-pos-enabled`.
#[inline(always)]
pub(crate) fn identity_value_matches(
    wanted: Value,
    stored: Value,
    test: HashTableTest,
    symbols_with_pos_enabled: bool,
) -> bool {
    if wanted.bits() == stored.bits() {
        return true;
    }
    if symbols_with_pos_enabled && (wanted.is_symbol_with_pos() || stored.is_symbol_with_pos()) {
        return strip_symbol_pos(wanted).bits() == strip_symbol_pos(stored).bits();
    }
    if matches!(test, HashTableTest::Eql) {
        if wanted.is_float() && stored.is_float() {
            return wanted.xfloat().to_bits() == stored.xfloat().to_bits();
        }
        if let (Some(a), Some(b)) = (wanted.as_bignum(), stored.as_bignum()) {
            return a == b;
        }
    }
    false
}

/// The hash an `equal` table files `value` under: GNU `sxhash_obj`
/// (src/fns.c), bounded to [`SXHASH_MAX_DEPTH`] levels and
/// [`SXHASH_MAX_LEN`] elements per level, hashing the object in place with
/// zero heap allocation and bijectively mixed for `hashbrown`.
///
/// Two `equal` objects always hash alike -- every arm hashes only what
/// `equal` compares, or less -- and a position-carrying symbol hashes as its
/// bare symbol, so the hash does not depend on `symbols-with-pos-enabled`.
#[inline]
pub(crate) fn equal_value_hash(value: Value) -> IndexHash {
    // A symbol, fixnum, float, or string -- what most `equal` tables are keyed
    // by -- takes the flat leaf path without entering the recursive walker.
    let raw = match value.kind() {
        ValueKind::Fixnum(n) => n as u64,
        ValueKind::Float => value.xfloat().to_bits(),
        ValueKind::String => value.as_lisp_string().map_or_else(
            || value.bits() as u64,
            |s| emacs_hash_char_array(s.as_bytes()),
        ),
        ValueKind::Cons | ValueKind::Veclike(_) => raw_equal_hash_obj(value, 0),
        _ => value.bits() as u64,
    };
    RawEmacsHash::new(raw).mix()
}

/// Hash a packed bool-vector's `(nbits, words)` identically to
/// [`equal_value_hash`] without allocating a heap `BoolVectorObj`.
#[inline]
pub(crate) fn equal_bool_vector_hash(nbits: usize, words: &[u64]) -> IndexHash {
    RawEmacsHash::new(raw_bool_vector_hash(nbits, words)).mix()
}

/// Recursive bounded `equal` hash mirroring GNU `sxhash_obj` (src/fns.c).
///
/// Using GNU's exact `sxhash_combine` fold (`rotl(4) + y`) lets `IndexEntry`
/// stay 16 bytes (`[usize; 2]`) with zero extra storage while
/// `internal--hash-table-buckets` recovers the exact insertion-time
/// `HASH_HASH(h, i)` via `IndexHash::unmix`. Adversarial linear combinations
/// such as `[i, 16*(N-i)]` collide here just as they do in GNU Emacs 31.1
/// (measured at N=200/1000: ~25x quadratic scaling in both GNU 31.1 and
/// Neomacs, whereas typical structured vectors `[i, 31*i]` scale linearly);
/// accepting GNU's collision class avoids growing every `IndexEntry` by 50%.
fn raw_equal_hash_obj(value: Value, depth: u32) -> u64 {
    if depth > SXHASH_MAX_DEPTH {
        return 0;
    }
    match value.kind() {
        ValueKind::Fixnum(n) => n as u64,
        ValueKind::Float => value.xfloat().to_bits(),
        ValueKind::String => value.as_lisp_string().map_or_else(
            || value.bits() as u64,
            |s| emacs_hash_char_array(s.as_bytes()),
        ),
        ValueKind::Cons => {
            // GNU `sxhash_list`: the first SXHASH_MAX_LEN elements one level
            // down, then whatever tail is left, also one level down.
            let mut hash = 0_u64;
            let mut list = value;
            if depth < SXHASH_MAX_DEPTH {
                let mut taken = 0;
                while taken < SXHASH_MAX_LEN && list.is_cons() {
                    hash = sxhash_combine(hash, raw_equal_hash_obj(list.cons_car(), depth + 1));
                    list = list.cons_cdr();
                    taken += 1;
                }
            }
            if !list.is_nil() {
                hash = sxhash_combine(hash, raw_equal_hash_obj(list, depth + 1));
            }
            hash
        }
        ValueKind::Veclike(kind) => match kind {
            VecLikeType::Vector
            | VecLikeType::Record
            | VecLikeType::FontSpec
            | VecLikeType::FontEntity
            | VecLikeType::TsNode
            | VecLikeType::CharTable => {
                let Some(view) = StructuralPseudovectorView::from_value(&value, kind) else {
                    return value.bits() as u64;
                };
                // GNU `sxhash_vector`: seeded with the size, then the first
                // SXHASH_MAX_LEN slots one level down.
                let mut hash = view.len() as u64;
                for index in 0..view.len().min(SXHASH_MAX_LEN) {
                    hash = sxhash_combine(hash, raw_equal_hash_obj(view.slot(index), depth + 1));
                }
                hash
            }
            // GNU hashes every sub-char-table alike (42): it is not worth
            // looking into.
            VecLikeType::SubCharTable => 42,
            VecLikeType::SymbolWithPos => match value.as_symbol_with_pos_sym() {
                Some(symbol) => raw_equal_hash_obj(symbol, depth),
                None => value.bits() as u64,
            },
            VecLikeType::Bignum => raw_bignum_hash(value),
            VecLikeType::BoolVector => match value.as_bool_vector_obj() {
                Some(bv) => raw_bool_vector_hash(bv.nbits, bv.words()),
                None => value.bits() as u64,
            },
            VecLikeType::Marker => {
                // `equal` compares the buffer and, in a buffer, the position.
                match super::marker_equal_logical_fields(&value) {
                    Some((buffer, bytepos)) => sxhash_combine(buffer.unwrap_or(0), bytepos as u64),
                    None => value.bits() as u64,
                }
            }
            // GNU `sxhash_overlay` (src/fns.c) folds in both endpoints and the
            // plist. `OverlayData::current_range()` reads live buffer intervals
            // when attached and falls back to the overlay's own `(start, end)`
            // fields (already populated during pdump reconstruction), so this
            // is safe during hydration and preserves insertion-time endpoints
            // for `internal--hash-table-buckets` even after `move-overlay`.
            VecLikeType::Overlay => match value.as_overlay_data() {
                Some(overlay) => {
                    let (start, end) = overlay.current_range();
                    let mut hash = start as u64;
                    hash = sxhash_combine(hash, end as u64);
                    sxhash_combine(hash, raw_equal_hash_obj(overlay.plist, depth))
                }
                None => value.bits() as u64,
            },
            // Closures hash structurally from their read-only fields, matching
            // GNU `sxhash_obj` -> `sxhash_vector` (`src/fns.c:5520-5531`) so
            // distinct equal-keyed closures distribute across buckets in O(1)
            // without materializing lazy pdump stubs or parsing `parsed_params`.
            VecLikeType::ByteCode => raw_bytecode_equal_hash(value, depth),
            VecLikeType::Lambda => raw_lambda_equal_hash(value, depth),
            // Everything else is `equal` only when `eq`.
            _ => value.bits() as u64,
        },
        // nil, t, symbols, subrs: identity bits (exact GNU XHASH semantics).
        _ => value.bits() as u64,
    }
}

/// Code representation hashed by [`raw_bytecode_hash_from_fields`].
enum ByteCodeEqualHashCode<'a> {
    GnuBytes(&'a [u8]),
    Ops(&'a [crate::tagged::bytecode::opcode::Op]),
}

fn raw_bytecode_code_hash(code: ByteCodeEqualHashCode<'_>) -> u64 {
    match code {
        ByteCodeEqualHashCode::GnuBytes(bytes) => sxhash_combine(1, emacs_hash_char_array(bytes)),
        ByteCodeEqualHashCode::Ops(ops) => {
            use std::collections::hash_map::DefaultHasher;
            use std::hash::{Hash, Hasher};
            let mut hasher = DefaultHasher::new();
            ops.len().hash(&mut hasher);
            if ops.len() <= SXHASH_MAX_LEN {
                for op in ops {
                    op.hash(&mut hasher);
                }
            } else {
                // Bounded O(1) sample (at most `SXHASH_MAX_LEN` ops): hash both
                // prefix and tail so closures sharing a common prologue still
                // distribute while large decoded bodies stay O(1) to hash.
                let prefix = SXHASH_MAX_LEN / 2;
                let suffix = SXHASH_MAX_LEN - prefix;
                for op in &ops[..prefix] {
                    op.hash(&mut hasher);
                }
                for op in &ops[ops.len() - suffix..] {
                    op.hash(&mut hasher);
                }
            }
            sxhash_combine(0, hasher.finish())
        }
    }
}

/// Shared structural hash for both a lazy pdump `ByteCodeObj` stub and its
/// materialized `ByteCodeFunction` twin.
///
/// Only hashes fields that are both compared by `bytecode_slots_equal` AND
/// identical between a lazy stub's `BytecodeExtras` and its materialized twin
/// (notably omitting `arglist`, which a stub may synthesize on materialization
/// when `BC_FLAG_HAS_ARGLIST` is clear).
#[allow(clippy::too_many_arguments)]
fn raw_bytecode_hash_from_fields(
    observable_slot_count: usize,
    code: ByteCodeEqualHashCode<'_>,
    constants_len: usize,
    mut constants: impl Iterator<Item = Value>,
    env: Option<Value>,
    max_stack: u64,
    extra_slots_len: usize,
    mut extra_slots: impl Iterator<Item = Value>,
    depth: u32,
) -> u64 {
    let mut hash = sxhash_combine(BYTECODE_EQUAL_HASH_TAG, observable_slot_count as u64);
    hash = sxhash_combine(hash, raw_bytecode_code_hash(code));
    let mut const_hash = constants_len as u64;
    for constant in constants.by_ref().take(SXHASH_MAX_LEN) {
        const_hash = sxhash_combine(const_hash, raw_equal_hash_obj(constant, depth + 2));
    }
    hash = sxhash_combine(hash, const_hash);
    let env_hash = match env {
        Some(v) => sxhash_combine(1, raw_equal_hash_obj(v, depth + 1)),
        None => 0,
    };
    hash = sxhash_combine(hash, env_hash);
    hash = sxhash_combine(hash, max_stack);
    let mut extra_hash = extra_slots_len as u64;
    for extra in extra_slots.by_ref().take(SXHASH_MAX_LEN) {
        extra_hash = sxhash_combine(extra_hash, raw_equal_hash_obj(extra, depth + 1));
    }
    sxhash_combine(hash, extra_hash)
}

fn raw_bytecode_equal_hash(value: Value, depth: u32) -> u64 {
    let Some(header) = value.as_veclike_ptr() else {
        return BYTECODE_EQUAL_HASH_TAG;
    };
    let obj = header as *const crate::tagged::header::ByteCodeObj;
    // SAFETY: `value` is a live `VecLikeType::ByteCode` object; we read only
    // immutable structural metadata (never materializing a lazy pdump stub).
    let data = unsafe { &(*obj).data };
    if data.is_pdump_stub() {
        let Some(view) = (unsafe {
            crate::tagged::pdump_image::stub_bytecode_hash_view(obj, data.closure_slot_count)
        }) else {
            return BYTECODE_EQUAL_HASH_TAG;
        };
        let code = match view.gnu_bytes {
            Some(bytes) => ByteCodeEqualHashCode::GnuBytes(bytes),
            None => ByteCodeEqualHashCode::Ops(&[]),
        };
        let live_constants = unsafe { (*obj).slot_objects.live_constants_vector() };
        if let Some(ref vec_val) = live_constants
            && let Some(live) = vec_val.as_vector_data()
        {
            return raw_bytecode_hash_from_fields(
                view.observable_slot_count,
                code,
                live.len(),
                live.iter(),
                view.env,
                view.max_stack,
                view.extra_slots_len,
                (0..view.extra_slots_len).map(|i| view.extra_slot_at(i)),
                depth,
            );
        }
        return raw_bytecode_hash_from_fields(
            view.observable_slot_count,
            code,
            view.constants_len,
            (0..view.constants_len).map(|i| view.constant_at(i)),
            view.env,
            view.max_stack,
            view.extra_slots_len,
            (0..view.extra_slots_len).map(|i| view.extra_slot_at(i)),
            depth,
        );
    }
    let code = match data.gnu_bytecode_bytes() {
        Some(bytes) => ByteCodeEqualHashCode::GnuBytes(bytes.as_slice()),
        None => ByteCodeEqualHashCode::Ops(data.ops()),
    };
    let live_constants = unsafe { (*obj).slot_objects.live_constants_vector() };
    if let Some(ref vec_val) = live_constants
        && let Some(live) = vec_val.as_vector_data()
    {
        return raw_bytecode_hash_from_fields(
            data.observable_closure_slot_count(),
            code,
            live.len(),
            live.iter(),
            data.env(),
            data.max_stack().0 as u64,
            data.extra_slots.len(),
            data.extra_slots.iter().copied(),
            depth,
        );
    }
    let constants = data.constants();
    raw_bytecode_hash_from_fields(
        data.observable_closure_slot_count(),
        code,
        constants.len(),
        constants.iter().copied(),
        data.env(),
        data.max_stack().0 as u64,
        data.extra_slots.len(),
        data.extra_slots.iter().copied(),
        depth,
    )
}

/// Structural hash for interpreted `VecLikeType::Lambda` closures, reading
/// `LambdaObj::data` directly without touching `parsed_params`.
///
/// Mirrors `try_closure_equal` (`value/mod.rs`), hashing only the four slots it
/// compares (`CLOSURE_ARGLIST`, `CLOSURE_CODE`, `CLOSURE_CONSTANTS` with
/// absent == `nil`, and `CLOSURE_DOC_STRING` with absent == `nil`).
fn raw_lambda_equal_hash(value: Value, depth: u32) -> u64 {
    let Some(slots) = value.closure_slots() else {
        return LAMBDA_EQUAL_HASH_TAG;
    };
    let arglist = slots
        .get(crate::tagged::header::CLOSURE_ARGLIST)
        .unwrap_or(Value::NIL);
    let body = slots
        .get(crate::tagged::header::CLOSURE_CODE)
        .unwrap_or(Value::NIL);
    let env = slots
        .get(crate::tagged::header::CLOSURE_CONSTANTS)
        .unwrap_or(Value::NIL);
    let doc = slots
        .get(crate::tagged::header::CLOSURE_DOC_STRING)
        .unwrap_or(Value::NIL);

    let mut hash = sxhash_combine(
        LAMBDA_EQUAL_HASH_TAG,
        raw_equal_hash_obj(arglist, depth + 1),
    );
    hash = sxhash_combine(hash, raw_equal_hash_obj(body, depth + 1));
    hash = sxhash_combine(hash, raw_equal_hash_obj(env, depth + 1));
    sxhash_combine(hash, raw_equal_hash_obj(doc, depth + 1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tagged::bytecode::opcode::Op;

    #[test]
    fn bytecode_ops_code_hash_is_bounded_and_deterministic() {
        let mut base: Vec<Op> = (0..64u16).map(Op::Constant).collect();
        let identical = base.clone();
        assert_eq!(
            raw_bytecode_code_hash(ByteCodeEqualHashCode::Ops(&base)),
            raw_bytecode_code_hash(ByteCodeEqualHashCode::Ops(&identical)),
        );

        let mut diff_middle = base.clone();
        diff_middle[32] = Op::Nil;
        assert_eq!(
            raw_bytecode_code_hash(ByteCodeEqualHashCode::Ops(&base)),
            raw_bytecode_code_hash(ByteCodeEqualHashCode::Ops(&diff_middle)),
            "sampling must stay O(1) bounded to SXHASH_MAX_LEN prefix+tail ops",
        );

        let mut diff_prefix = base.clone();
        diff_prefix[0] = Op::True;
        assert_ne!(
            raw_bytecode_code_hash(ByteCodeEqualHashCode::Ops(&base)),
            raw_bytecode_code_hash(ByteCodeEqualHashCode::Ops(&diff_prefix)),
        );

        let mut diff_suffix = base.clone();
        *diff_suffix.last_mut().unwrap() = Op::Pop;
        assert_ne!(
            raw_bytecode_code_hash(ByteCodeEqualHashCode::Ops(&base)),
            raw_bytecode_code_hash(ByteCodeEqualHashCode::Ops(&diff_suffix)),
        );

        base.push(Op::Dup);
        assert_ne!(
            raw_bytecode_code_hash(ByteCodeEqualHashCode::Ops(&base)),
            raw_bytecode_code_hash(ByteCodeEqualHashCode::Ops(&identical)),
        );
    }
}
