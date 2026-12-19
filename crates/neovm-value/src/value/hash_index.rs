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
//! `{ hash: u64, slot: HashSlot }` pointing into `HashTableStorage::slots`,
//! where `HashTableEntry { key: Value, value: Value }` stores the live key and
//! value objects. No structural [`HashKey`] tree is ever materialized per
//! entry.
use super::*;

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

/// GNU `SXHASH_MAX_DEPTH` (src/fns.c): the deepest level `sxhash_obj`
/// examines.
const SXHASH_MAX_DEPTH: u32 = 3;
/// GNU `SXHASH_MAX_LEN` (src/fns.c): elements of a list or vector hashed per
/// level.
const SXHASH_MAX_LEN: usize = 7;

/// Hash-stream tags for value-native hashing.
#[derive(Clone, Copy)]
#[repr(u8)]
enum EqualHashTag {
    Nil = 0,
    True = 1,
    Fixnum = 2,
    Float = 3,
    Symbol = 5,
    Identity = 10,
    Bignum = 11,
    List = 12,
    Vector = 13,
    Marker = 18,
    Overlay = 19,
    ByteCode = 22,
    String = 23,
    Record = 24,
    CharTable = 25,
    SubCharTable = 26,
    Lambda = 27,
    /// A node past [`SXHASH_MAX_DEPTH`], which GNU folds in as 0.
    Beyond = 28,
    BoolVector = 29,
}

impl EqualHashTag {
    #[inline(always)]
    fn write(self, hasher: &mut FxHasher) {
        (self as u8).hash(hasher);
    }
}

/// One entry of a table's hash index (16 bytes, `Copy`, zero heap allocations).
#[derive(Clone, Copy, Debug)]
pub(super) struct IndexEntry {
    /// The key's hash, computed once when the entry was made (GNU
    /// `h->hash[i]`): a resize never re-hashes, and a key mutated after
    /// insertion stays where it was filed.
    pub(super) hash: u64,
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
            .try_reserve(capacity, |entry| entry.hash)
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
        self.table.reserve(additional, |entry| entry.hash);
    }

    pub(super) fn iter(&self) -> hashbrown::hash_table::Iter<'_, IndexEntry> {
        self.table.iter()
    }

    /// The entry filed under `hash` that `is_match` accepts.
    #[inline(always)]
    pub(super) fn find(
        &self,
        hash: u64,
        is_match: impl FnMut(&IndexEntry) -> bool,
    ) -> Option<&IndexEntry> {
        self.table.find(hash, is_match)
    }

    /// Unlink and return the entry filed under `hash` that `is_match`
    /// accepts.
    pub(super) fn remove_matching(
        &mut self,
        hash: u64,
        is_match: impl FnMut(&IndexEntry) -> bool,
    ) -> Option<IndexEntry> {
        match self.table.find_entry(hash, is_match) {
            Ok(entry) => Some(entry.remove().0),
            Err(_) => None,
        }
    }

    /// File a NEW entry; the caller has established that no entry matches.
    pub(super) fn insert_new(&mut self, hash: u64, slot: HashSlot) {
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
        hash: u64,
        slot: HashSlot,
        report: &mut impl FnMut(usize),
    ) {
        let before = self.table.capacity();
        self.table
            .insert_unique(hash, IndexEntry { hash, slot }, |entry| entry.hash);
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

/// Hash a bignum by sign and machine limbs with zero heap allocation.
#[inline]
fn write_bignum_hash(value: Value, hasher: &mut FxHasher) {
    if let Some(bignum) = value.as_bignum() {
        EqualHashTag::Bignum.write(hasher);
        (*bignum < 0).hash(hasher);
        for limb in bignum.unsigned_abs_ref().limbs() {
            limb.hash(hasher);
        }
    } else {
        EqualHashTag::Identity.write(hasher);
        value.bits().hash(hasher);
    }
}

/// The stream [`equal_value_hash`] writes for a packed bool-vector: GNU
/// `sxhash_bool_vector` (src/fns.c), the size and then the first
/// [`SXHASH_MAX_LEN`] words. The trailing bits are zero, so `equal`
/// bool-vectors hash alike.
fn write_packed_bool_vector(hasher: &mut FxHasher, nbits: usize, words: &[u64]) {
    EqualHashTag::BoolVector.write(hasher);
    nbits.hash(hasher);
    for word in words.iter().take(SXHASH_MAX_LEN) {
        word.hash(hasher);
    }
}

/// Write the hash stream for any non-cons, non-veclike leaf value.
#[inline(always)]
fn write_leaf_value(value: Value, test: HashTableTest, hasher: &mut FxHasher) {
    match value.kind() {
        ValueKind::Nil => EqualHashTag::Nil.write(hasher),
        ValueKind::T => EqualHashTag::True.write(hasher),
        ValueKind::Fixnum(n) => {
            EqualHashTag::Fixnum.write(hasher);
            n.hash(hasher);
        }
        ValueKind::Symbol(id) => {
            EqualHashTag::Symbol.write(hasher);
            id.hash(hasher);
        }
        ValueKind::Float => match test {
            HashTableTest::Eq => {
                EqualHashTag::Identity.write(hasher);
                value.bits().hash(hasher);
            }
            HashTableTest::Eql | HashTableTest::Equal => {
                EqualHashTag::Float.write(hasher);
                value.xfloat().to_bits().hash(hasher);
            }
        },
        ValueKind::String => match test {
            HashTableTest::Equal => {
                if let Some(string) = value.as_lisp_string() {
                    EqualHashTag::String.write(hasher);
                    hash_char_array(string.as_bytes(), hasher);
                    string.schars().hash(hasher);
                } else {
                    EqualHashTag::Identity.write(hasher);
                    value.bits().hash(hasher);
                }
            }
            HashTableTest::Eq | HashTableTest::Eql => {
                EqualHashTag::Identity.write(hasher);
                value.bits().hash(hasher);
            }
        },
        _ => {
            EqualHashTag::Identity.write(hasher);
            value.bits().hash(hasher);
        }
    }
}

/// The hash an `eq` table files `value` under (zero allocation, invariant
/// under `symbols-with-pos-enabled`).
#[inline(always)]
pub(crate) fn eq_value_hash(value: Value) -> u64 {
    let key = strip_symbol_pos(value);
    let mut hasher = FxHasher::default();
    key.bits().hash(&mut hasher);
    hasher.finish()
}

/// The hash an `eql` table files `value` under (zero allocation, invariant
/// under `symbols-with-pos-enabled`).
#[inline(always)]
pub(crate) fn eql_value_hash(value: Value) -> u64 {
    let mut hasher = FxHasher::default();
    match value.kind() {
        ValueKind::Float => {
            EqualHashTag::Float.write(&mut hasher);
            value.xfloat().to_bits().hash(&mut hasher);
            hasher.finish()
        }
        ValueKind::Veclike(VecLikeType::Bignum) => {
            write_bignum_hash(value, &mut hasher);
            hasher.finish()
        }
        ValueKind::Veclike(VecLikeType::SymbolWithPos) => {
            let key = strip_symbol_pos(value);
            key.bits().hash(&mut hasher);
            hasher.finish()
        }
        _ => {
            value.bits().hash(&mut hasher);
            hasher.finish()
        }
    }
}

/// The hash a table with built-in test `test` files `value` under.
///
/// Always O(1) bounded and allocation-free, and independent of the dynamic
/// `symbols-with-pos-enabled` flag.
#[inline(always)]
pub(crate) fn value_hash_for_test(value: Value, test: HashTableTest) -> u64 {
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
/// zero heap allocation.
///
/// Two `equal` objects always hash alike -- every arm hashes only what
/// `equal` compares, or less -- and a position-carrying symbol hashes as its
/// bare symbol, so the hash does not depend on `symbols-with-pos-enabled`.
#[inline]
pub(crate) fn equal_value_hash(value: Value) -> u64 {
    // A symbol, fixnum or string -- what most `equal` tables are keyed by --
    // is one leaf write, without the walker's call.
    if !value.is_cons() && !value.is_veclike() {
        let mut hasher = FxHasher::default();
        write_leaf_value(value, HashTableTest::Equal, &mut hasher);
        return hasher.finish();
    }
    equal_hash_obj(value, 0, FxHasher::default()).finish()
}

/// Hash a packed bool-vector's `(nbits, words)` identically to
/// [`equal_value_hash`] without allocating a heap `BoolVectorObj`.
#[inline]
pub(crate) fn equal_bool_vector_hash(nbits: usize, words: &[u64]) -> u64 {
    let mut hasher = FxHasher::default();
    write_packed_bool_vector(&mut hasher, nbits, words);
    hasher.finish()
}

fn equal_hash_obj(value: Value, depth: u32, mut hasher: FxHasher) -> FxHasher {
    if depth > SXHASH_MAX_DEPTH {
        EqualHashTag::Beyond.write(&mut hasher);
        return hasher;
    }
    let identity = |mut hasher: FxHasher| {
        EqualHashTag::Identity.write(&mut hasher);
        value.bits().hash(&mut hasher);
        hasher
    };
    match value.kind() {
        ValueKind::Cons => {
            EqualHashTag::List.write(&mut hasher);
            // GNU `sxhash_list`: the first SXHASH_MAX_LEN elements one level
            // down, then whatever tail is left, also one level down.
            let mut list = value;
            if depth < SXHASH_MAX_DEPTH {
                let mut taken = 0;
                while taken < SXHASH_MAX_LEN && list.is_cons() {
                    hasher = equal_hash_obj(list.cons_car(), depth + 1, hasher);
                    list = list.cons_cdr();
                    taken += 1;
                }
            }
            if !list.is_nil() {
                hasher = equal_hash_obj(list, depth + 1, hasher);
            }
            hasher
        }
        ValueKind::Veclike(kind) => match kind {
            VecLikeType::Vector
            | VecLikeType::Record
            | VecLikeType::TsNode
            | VecLikeType::CharTable => {
                let Some(view) = StructuralPseudovectorView::from_value(&value, kind) else {
                    return identity(hasher);
                };
                let tag = match kind {
                    VecLikeType::Vector => EqualHashTag::Vector,
                    // Preserve the old slot hash for native node wrappers;
                    // equality still distinguishes their intrinsic type.
                    VecLikeType::Record | VecLikeType::TsNode => EqualHashTag::Record,
                    _ => EqualHashTag::CharTable,
                };
                // GNU `sxhash_vector`: seeded with the size, then the first
                // SXHASH_MAX_LEN slots one level down.
                tag.write(&mut hasher);
                view.len().hash(&mut hasher);
                for index in 0..view.len().min(SXHASH_MAX_LEN) {
                    hasher = equal_hash_obj(view.slot(index), depth + 1, hasher);
                }
                hasher
            }
            // GNU hashes every sub-char-table alike (42): it is not worth
            // looking into.
            VecLikeType::SubCharTable => {
                EqualHashTag::SubCharTable.write(&mut hasher);
                hasher
            }
            VecLikeType::SymbolWithPos => match value.as_symbol_with_pos_sym() {
                Some(symbol) => equal_hash_obj(symbol, depth, hasher),
                None => identity(hasher),
            },
            VecLikeType::Bignum => {
                write_bignum_hash(value, &mut hasher);
                hasher
            }
            VecLikeType::BoolVector => match value.as_bool_vector_obj() {
                Some(bv) => {
                    write_packed_bool_vector(&mut hasher, bv.nbits, bv.words());
                    hasher
                }
                None => identity(hasher),
            },
            VecLikeType::Marker => {
                // `equal` compares the buffer and, in a buffer, the position.
                match super::marker_equal_logical_fields(&value) {
                    Some((buffer, bytepos)) => {
                        EqualHashTag::Marker.write(&mut hasher);
                        (buffer, bytepos).hash(&mut hasher);
                        hasher
                    }
                    None => identity(hasher),
                }
            }
            // GNU folds in the overlay's start and end too. Those live in
            // the buffer's overlay tree, which a table hydrated from a dump
            // may be filed before the buffers are restored; the plist alone
            // keeps the hash a pure function of the object.
            VecLikeType::Overlay => match value.as_overlay_data() {
                Some(overlay) => {
                    EqualHashTag::Overlay.write(&mut hasher);
                    equal_hash_obj(overlay.plist, depth, hasher)
                }
                None => identity(hasher),
            },
            // Closures hash by kind alone. Reading a byte-code object's
            // slots would materialize a lazy dump stub, and an interpreted
            // closure's parameter list is parsed on first use -- hashing
            // must not change the object it hashes, least of all while a
            // dump is being loaded.
            VecLikeType::ByteCode => {
                EqualHashTag::ByteCode.write(&mut hasher);
                hasher
            }
            VecLikeType::Lambda => {
                EqualHashTag::Lambda.write(&mut hasher);
                hasher
            }
            // Everything else is `equal` only when `eq`.
            _ => identity(hasher),
        },
        // nil, t, fixnums, symbols, floats, strings, subrs: the leaf key's
        // own stream.
        _ => {
            write_leaf_value(value, HashTableTest::Equal, &mut hasher);
            hasher
        }
    }
}
