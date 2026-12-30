//! Tagged pointer `Value` — a single `usize` encoding type + payload.
//!
//! # Tag layout (3 low bits, 8-byte aligned heap pointers)
//!
//! ```text
//! Tag   Type         Payload                         Fast check
//! 000   Symbol       sym_index << 3                  (v & 7) == 0
//! 001   Unused       reserved by GNU Emacs
//! xx10  Fixnum       integer << 2 | 2                 (v & 3) == 2
//! 011   Cons         pointer | 3                     (v & 7) == 3
//! 100   String       pointer | 4                     (v & 7) == 4
//! 101   Vectorlike   pointer | 5                     (v & 7) == 5
//! 111   Float        pointer | 7                     (v & 7) == 7
//! ```
//!
//! Fixnum uses tags 010 and 110 (both have `(v & 3) == 2`), giving
//! 62-bit signed integer range without heap allocation.
//!
//! Special values:
//! - `nil`  = Symbol(0) = `0x0` (intern "nil" as SymId(0))
//! - `t`    = Symbol(1) = `0x8` (intern "t" as SymId(1))
//! - `Qunbound` = noncanonical Symbol(2), matching GNU's symbol sentinel.

use malachite::integer::Integer;
use std::cell::RefCell;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::marker::PhantomData;

use crate::heap_types::LispString;
use crate::intern::{
    SymId, UNBOUND_SYM_ID, canonical_symbol_for_name, resolve_sym_lisp_string, symbol_name_id,
    symbol_registry_epoch_value,
};

/// An integer proven to fit the immediate fixnum payload.
/// This immutable scalar contains no heap state and is safe between mutators.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[doc(hidden)]
pub struct Fixnum(i64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[doc(hidden)]
pub enum FixnumRangeError {
    #[error("integer {0} is outside the fixnum range")]
    OutOfRange(i64),
}

impl TryFrom<i64> for Fixnum {
    type Error = FixnumRangeError;

    #[inline]
    fn try_from(value: i64) -> Result<Self, Self::Error> {
        if (TaggedValue::MOST_NEGATIVE_FIXNUM..=TaggedValue::MOST_POSITIVE_FIXNUM).contains(&value)
        {
            Ok(Self(value))
        } else {
            Err(FixnumRangeError::OutOfRange(value))
        }
    }
}

impl From<Fixnum> for i64 {
    #[inline]
    fn from(value: Fixnum) -> Self {
        value.0
    }
}

impl Fixnum {
    /// Truncating division whose result stays in the immediate domain.
    /// Zero and the sole overflowing pair need Lisp's arithmetic slow path.
    #[inline]
    #[doc(hidden)]
    pub fn checked_div(self, rhs: Self) -> Option<Self> {
        if rhs.0 == 0 || (self.0 == TaggedValue::MOST_NEGATIVE_FIXNUM && rhs.0 == -1) {
            None
        } else {
            // Division cannot increase magnitude, except when negating MIN.
            Some(Self(self.0 / rhs.0))
        }
    }

    /// Interpret GNU's explicit fixnum payload bit pattern as a signed integer.
    /// This operation is for representation-level callers, not Lisp integers.
    #[inline]
    #[doc(hidden)]
    pub const fn from_payload_bits(bits: u64) -> Self {
        Self((bits.wrapping_shl(FIXNUM_SHIFT) as i64) >> FIXNUM_SHIFT)
    }

    #[inline]
    #[doc(hidden)]
    pub fn saturating(value: i64) -> Self {
        Self(value.clamp(
            TaggedValue::MOST_NEGATIVE_FIXNUM,
            TaggedValue::MOST_POSITIVE_FIXNUM,
        ))
    }
}

const _: () = assert!(size_of::<Fixnum>() == size_of::<i64>());
static_assertions::assert_impl_all!(Fixnum: Send, Sync);

use super::header::{
    BignumObj, ConsCell, FloatObj, ModuleFunctionObj, SqliteObj, StringObj, SubrObj,
    SymbolWithPosObj, UserPtrObj, VecLikeHeader, VecLikeType,
};

/// Clear the old subr registry on the tagged heap — no-op now that subrs use
/// the static global table, but kept to avoid breaking pdump callers until
/// the tagged heap's subr fields are fully removed.
#[doc(hidden)]
pub fn reset_current_subrs() {
    // No-op: the old per-heap subr registry is no longer used.
}

// ---------------------------------------------------------------------------
// Tag constants
// ---------------------------------------------------------------------------

#[doc(hidden)]
pub const TAG_BITS: usize = 3;
#[doc(hidden)]
pub const TAG_MASK: usize = 0b111;

// pub(crate) so the JIT backend can lower type predicates against the same tag
// layout instead of hardcoding it.
#[doc(hidden)]
pub const TAG_SYMBOL: usize = 0b000;
#[doc(hidden)]
pub const TAG_CONS: usize = 0b011;
#[doc(hidden)]
pub const TAG_STRING: usize = 0b100;
#[doc(hidden)]
pub const TAG_VECLIKE: usize = 0b101;
#[doc(hidden)]
pub const TAG_FLOAT: usize = 0b111;

// Fixnum uses two tags: 010 and 110. Both have (v & 3) == 2.
// pub(crate) so the JIT backend (emacs_core::jit) lowers fixnum ops against the
// same single source of truth instead of hardcoding the layout.
#[doc(hidden)]
pub const FIXNUM_CHECK_MASK: usize = 0b11;
#[doc(hidden)]
pub const FIXNUM_CHECK_VALUE: usize = 0b10;
#[doc(hidden)]
pub const FIXNUM_SHIFT: u32 = 2; // integer stored in bits 2..63

thread_local! {
    static STATIC_SUBR_OBJECTS: RefCell<Vec<Option<TaggedValue>>> = const { RefCell::new(Vec::new()) };

    /// [`TaggedValue::subr_from_sym_id`] keyed by the symbol it was ASKED
    /// about, short-circuiting the canonicalization — see that function.
    ///
    /// The validating epoch lives INSIDE the cell so a hit costs ONE
    /// thread-local access and one borrow: as two separate thread-locals the
    /// hit was 43 Ir, most of it the second round trip.
    static SUBR_BY_SYM: RefCell<(u64, Vec<Option<TaggedValue>>)> =
        const { RefCell::new((u64::MAX, Vec::new())) };
}

#[cfg(feature = "jit")]
mod subr_entry_sync;
#[cfg(feature = "jit")]
#[doc(hidden)]
pub use subr_entry_sync::with_static_subr_entry_read;
#[cfg(all(feature = "test-support", feature = "jit"))]
#[doc(hidden)]
pub use subr_entry_sync::with_static_subr_entry_write;
/// How a static subr entry registration writes its metadata.
///
/// The upper registration owner decides from its immutable compiler policy
/// whether a writer must take the entry sync lock; this layer owns only the
/// lock. `Direct` is the non-JIT writer and the unselected production path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StaticSubrEntrySync {
    Direct,
    Locked,
}

/// Refresh the real canonical entry specialization in place.
///
/// # Safety
/// Every object in the canonical cache uses exactly this Entry specialization,
/// initialized by the sole guarded factory with the asserted storage Layout.
/// `sync` is the upper registration owner's immutable compiler decision:
/// Locked for selected JIT readers, Direct otherwise. Locked retains the
/// existing RwLock write/try_read Acquire/Release protocol; test writers always
/// select Locked. The upper registration generation is published Release only
/// after refresh, and cached readers validate it with Acquire. No entry view
/// or metadata reference may outlive that selected reader guard.
pub unsafe fn update_static_subr_object_entry<Entry: Copy + 'static>(
    sym_id: SymId,
    function: Option<Entry>,
    min_args: u16,
    max_args: Option<u16>,
    dispatch_kind: super::header::SubrDispatchKind,
    interactivity: super::header::SubrInteractivity,
    sync: StaticSubrEntrySync,
) {
    STATIC_SUBR_OBJECTS.with(|objects| {
        let Some(value) = objects
            .borrow()
            .get(sym_id.0 as usize)
            .and_then(|value| *value)
        else {
            return;
        };
        if value.veclike_type() != Some(VecLikeType::Subr) {
            return;
        }

        let ptr = value.as_veclike_ptr().unwrap() as *mut SubrObj<Entry>;
        // SAFETY: caller binds Entry and canonical layout to the sole factory;
        // the immutable selector below preserves the original exclusion policy.
        let write = || unsafe {
            (*ptr).function = function;
            (*ptr).metadata.min_args = min_args;
            (*ptr).metadata.max_args = max_args;
            (*ptr).metadata.dispatch_kind = dispatch_kind;
            (*ptr).metadata.interactivity = interactivity;
        };
        #[cfg(feature = "jit")]
        if matches!(sync, StaticSubrEntrySync::Locked) {
            subr_entry_sync::with_static_subr_entry_write(write);
            return;
        }
        #[cfg(not(feature = "jit"))]
        let _ = sync;
        // Static subr objects are leaked and never moved. Native subr
        // registration is the single writer for their entry metadata, matching GNU's static
        // `struct Lisp_Subr` initialization model.
        write();
    });
}

// ---------------------------------------------------------------------------
// TaggedValue — the core type
// ---------------------------------------------------------------------------

/// A Lisp value encoded as a tagged pointer in a single machine word.
///
/// This is `Copy` and `Eq` — can be freely duplicated and compared.
/// Heap access is via direct pointer dereference (no ObjId indirection).
///
/// A raw value is confined to the mutator thread that holds it: it stays
/// valid only while that mutator keeps it reachable, so it is `!Send` and
/// `!Sync`. Values leave a mutator as an
/// [`ImmediateValue`](crate::tagged::transport::ImmediateValue) or a rooted
/// [`SharedRoot`](crate::tagged::transport::SharedRoot); the collector carries
/// its own work words. The marker is zero-sized, so a value is still exactly
/// one machine word with the same layout and code.
#[derive(Clone, Copy)]
#[repr(transparent)]
pub struct TaggedValue(pub(crate) usize, ThreadConfined);

/// Zero-sized marker that makes a raw value `!Send` and `!Sync`.
type ThreadConfined = PhantomData<*const ()>;

static_assertions::assert_not_impl_any!(TaggedValue: Send, Sync);
static_assertions::assert_eq_size!(TaggedValue, usize);
static_assertions::assert_eq_align!(TaggedValue, usize);
static_assertions::const_assert_eq!(std::mem::offset_of!(TaggedValue, 0), 0);
static_assertions::assert_eq_size!(Option<TaggedValue>, [usize; 2]);

/// Raw word order (no Lisp meaning), for ordered containers keyed by values.
impl PartialOrd for TaggedValue {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for TaggedValue {
    #[inline]
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.0.cmp(&other.0)
    }
}

/// `PartialEq` uses structural comparison (`equal`), matching the behavior
/// of the old `Value` enum. This allows `assert_eq!` in tests to work
/// naturally.  For Emacs `eq` (pointer identity), use `eq_value()` or
/// `a.bits() == b.bits()`.
///
/// A list spine is walked in a loop, so its length does not count toward
/// the depth cap. Car nesting past 200 returns false and does not signal.
/// Lisp `equal` (`try_equal_value_swp`) signals "Stack overflow in equal"
/// for that case.
///
/// NOTE: This is `equal`-style structural equality. Code that needs Lisp
/// hash-table semantics for a specific test (`eq`, `eql`, or `equal`) should
/// convert through `HashKey` with the selected `HashTableTest`.
impl PartialEq for TaggedValue {
    fn eq(&self, other: &Self) -> bool {
        if self.0 == other.0 {
            return true;
        }
        crate::value::equal_value(self, other, 0)
    }
}

impl Eq for TaggedValue {}

impl Hash for TaggedValue {
    /// The bounded hash an `equal` table files this object under.
    ///
    /// Equal values hash alike, including circular lists whose cycle shapes
    /// differ. Unequal values may collide. This is not the stored structural
    /// [`crate::value::HashKey`].
    fn hash<H: Hasher>(&self, state: &mut H) {
        crate::value::equal_value_hash(*self).hash(state);
    }
}

/// Cold static allocation policy. A factory is never stored or passed at runtime.
///
/// # Safety
/// Exactly one production implementation supplies the upper native entry ABI.
/// Every result is the correctly named, fully initialized, permanently live
/// canonical Subr allocation with the asserted lower storage Layout. It is never
/// a managed/mapped allocation or another entry specialization.
pub unsafe trait CanonicalSubrFactory {
    fn allocate(sym_id: SymId) -> TaggedValue;
}

fn canonical_subr_object<F: CanonicalSubrFactory>(sym_id: SymId) -> TaggedValue {
    STATIC_SUBR_OBJECTS.with(|objects| {
        let idx = sym_id.0 as usize;
        if let Some(value) = objects.borrow().get(idx).and_then(|value| *value) {
            return value;
        }

        let value = F::allocate(sym_id);
        let mut objects = objects.borrow_mut();
        if objects.len() <= idx {
            objects.resize_with(idx + 1, || None);
        }
        if let Some(existing) = objects[idx] {
            existing
        } else {
            objects[idx] = Some(value);
            value
        }
    })
}

/// Mint the canonical subr object of every symbol in IDS on this thread now,
/// so a snapshot of the table is complete (a Green Lisp thread installs it;
/// minting lazily on two threads would give one primitive two objects).
/// Through `subr_from_sym_id`, so `canonical_subr_object` keeps its one
/// caller and stays inlined there.
pub fn mint_static_subr_objects<F: CanonicalSubrFactory>(ids: impl IntoIterator<Item = SymId>) {
    for id in ids {
        let _ = TaggedValue::subr_from_sym_id::<F>(id);
    }
}

/// This thread's canonical subr objects (leaked, never collected).
#[doc(hidden)]
pub fn snapshot_static_subr_objects() -> Vec<Option<TaggedValue>> {
    STATIC_SUBR_OBJECTS.with(|objects| objects.borrow().clone())
}

/// Install OBJECTS as this thread's canonical subr objects.
#[doc(hidden)]
pub fn install_static_subr_objects(objects: Vec<Option<TaggedValue>>) {
    STATIC_SUBR_OBJECTS.with(|table| *table.borrow_mut() = objects);
}

// ---------------------------------------------------------------------------
// Constructors
// ---------------------------------------------------------------------------

impl TaggedValue {
    // -- Special values --

    /// The nil value. `nil = Symbol(0) = 0`.
    pub const NIL: Self = Self(0, PhantomData);

    /// The t (true) value. `t = Symbol(1) = 0x8`.
    pub const T: Self = Self(1 << TAG_BITS, PhantomData);

    /// The `Qunbound` sentinel. GNU represents this as a real symbol
    /// object, not as an immediate tag. Neomacs mirrors that shape with
    /// a noncanonical process-global symbol named `unbound`.
    ///
    /// Variable reads signal `void-variable` or treat this as "absent".
    /// GNU's `backtrace--locals` deliberately exposes the actual symbol
    /// when reporting a currently void binding; retain its symbol identity.
    pub const UNBOUND: Self = Self(
        (UNBOUND_SYM_ID.0 as usize) << TAG_BITS | TAG_SYMBOL,
        PhantomData,
    );

    /// Non-Lisp sentinel bit pattern for [`Self::DEAD`].
    ///
    /// Uses the unused non-Lisp `0b001` tag with bits `3..5 = 0b11` (outside
    /// `BacktraceArgs`'s valid descriptor kinds `0..=2` and distinct from JIT
    /// `VALUE_SHIM_SIGNAL = 0b0001` and `LEAF_NEED_GENERIC = 0b1001`) and
    /// upper payload `0xDEAD`. Cross-crate compile-time assertions in
    /// `neovm-eval` enumerate every JIT and backtrace sentinel encoding by
    /// name to prove disjointness.
    const DEAD_BITS: usize = (0xDEAD_usize << 5) | (0b11 << TAG_BITS) | 0b001;

    /// GNU's `dead_object ()` (`src/lisp.h:1353-1357`): "Return a Lisp_Object
    /// value that does not correspond to any object. This can make some Lisp
    /// objects on free lists recognizable in O(1)."
    ///
    /// It exists because the free list is threaded through the dead cells
    /// themselves (`ConsCell::link_free_list`, matching GNU `sweep_conses`), so
    /// a reclaimed cell's slots still decode as ordinary Lisp values. `nil` in
    /// the car is indistinguishable from a real `nil`; `DEAD` is
    /// distinguishable from every live value, which is the whole point.
    ///
    /// Unlike GNU (which spells `dead_object` as a null `Lisp_String` pointer),
    /// Neomacs places `DEAD` in the unused non-Lisp `0b001` tag space with
    /// distinct upper bits and keeps it crate-private so it never satisfies
    /// `is_string()` or `is_heap_object()`, making a null string pointer
    /// unrepresentable in safe Rust. External callers observe it only via
    /// [`Self::is_dead`].
    pub(crate) const DEAD: Self = Self(Self::DEAD_BITS, PhantomData);

    const _DEAD_BITS_DISJOINT: () = {
        let tag = Self::DEAD_BITS & TAG_MASK;
        assert!(Self::DEAD_BITS != 0);
        assert!(Self::DEAD_BITS != 0b0001);
        assert!(Self::DEAD_BITS != 0b1001);
        assert!((Self::DEAD_BITS >> TAG_BITS) & 0b11 == 0b11);
        assert!(tag & FIXNUM_CHECK_MASK != FIXNUM_CHECK_VALUE);
        assert!(tag != TAG_SYMBOL && tag != TAG_CONS && tag != TAG_STRING);
        assert!(tag != TAG_VECLIKE && tag != TAG_FLOAT);
    };

    /// GNU `deadp` (`src/alloc.c:425-429`) — is this the free-list poison?
    #[inline]
    pub const fn is_dead(self) -> bool {
        self.0 == Self::DEAD.0
    }

    /// Raw bit pattern of [`Self::DEAD`], exposed only as an untyped `usize` so
    /// cross-crate ABI assertions and JIT tests can prove disjointness from
    /// non-Lisp sentinel encodings without letting external safe code construct
    /// `DEAD` directly.
    #[doc(hidden)]
    #[inline]
    pub const fn dead_sentinel_bits() -> usize {
        Self::DEAD_BITS
    }

    /// Non-Lisp sentinel bit pattern for [`Self::HASH_UNUSED`] (GNU's
    /// `HASH_UNUSED_ENTRY_KEY` / `INVALID_LISP_VALUE`, `src/lisp.h:2651-2654`).
    ///
    /// Placed in the unused non-Lisp `0b001` tag space with bits `3..5 = 0b11`
    /// (disjoint from [`Self::DEAD`], `BacktraceArgs` kinds `0..=2`, JIT
    /// `VALUE_SHIM_SIGNAL = 0b0001`, `LEAF_NEED_GENERIC = 0b1001`, and every
    /// valid Lisp value — including [`Self::UNBOUND`], which `backtrace--locals`
    /// can expose to Lisp). Kept crate-private so no Lisp key can ever collide
    /// with a vacant [`crate::value::HashTableSlot`].
    const HASH_UNUSED_BITS: usize = (0x4855_usize << 5) | (0b11 << TAG_BITS) | 0b001;

    pub(crate) const HASH_UNUSED: Self = Self(Self::HASH_UNUSED_BITS, PhantomData);

    const _HASH_UNUSED_BITS_DISJOINT: () = {
        let tag = Self::HASH_UNUSED_BITS & TAG_MASK;
        assert!(Self::HASH_UNUSED_BITS != 0);
        assert!(Self::HASH_UNUSED_BITS != 0b0001);
        assert!(Self::HASH_UNUSED_BITS != 0b1001);
        assert!(Self::HASH_UNUSED_BITS != Self::DEAD_BITS);
        assert!(Self::HASH_UNUSED_BITS != Self::UNBOUND.0);
        assert!((Self::HASH_UNUSED_BITS >> TAG_BITS) & 0b11 == 0b11);
        assert!(tag & FIXNUM_CHECK_MASK != FIXNUM_CHECK_VALUE);
        assert!(tag != TAG_SYMBOL && tag != TAG_CONS && tag != TAG_STRING);
        assert!(tag != TAG_VECLIKE && tag != TAG_FLOAT);
    };

    /// Whether this word is the crate-private vacant hash-slot sentinel.
    #[inline(always)]
    pub(crate) const fn is_hash_unused(self) -> bool {
        self.0 == Self::HASH_UNUSED.0
    }

    // -- Fixnum --

    /// Create a Lisp integer, promoting computed values outside the fixnum range.
    /// Proven immediate values may use `from_fixnum` to avoid another range check.
    #[inline(always)]
    pub fn fixnum(n: i64) -> Self {
        match Fixnum::try_from(n) {
            Ok(value) => Self::from_fixnum(value),
            Err(FixnumRangeError::OutOfRange(_)) => Self::make_int(n),
        }
    }

    /// Encode a validated immediate integer without an additional range check.
    #[inline]
    #[doc(hidden)]
    pub fn from_fixnum(value: Fixnum) -> Self {
        Self(
            ((value.0 as usize) << FIXNUM_SHIFT) | FIXNUM_CHECK_VALUE,
            PhantomData,
        )
    }

    /// Maximum fixnum value (62-bit signed).
    pub const MOST_POSITIVE_FIXNUM: i64 = (1_i64 << (64 - FIXNUM_SHIFT - 1)) - 1;
    /// Minimum fixnum value (62-bit signed).
    pub const MOST_NEGATIVE_FIXNUM: i64 = -(1_i64 << (64 - FIXNUM_SHIFT - 1));

    // -- Symbol --

    /// Create a symbol value from a SymId.
    #[inline]
    pub fn from_sym_id(id: SymId) -> Self {
        Self((id.0 as usize) << TAG_BITS | TAG_SYMBOL, PhantomData)
    }

    // -- Cons --

    /// Create a cons value from a pointer to a ConsCell.
    ///
    /// # Safety
    /// `cell` must be a valid, 8-byte-aligned pointer to a live `ConsCell`.
    #[inline(always)]
    pub unsafe fn from_cons_ptr(cell: *const ConsCell) -> Self {
        debug_assert!(!cell.is_null());
        debug_assert!(cell as usize & TAG_MASK == 0, "ConsCell not aligned");
        Self(cell as usize | TAG_CONS, PhantomData)
    }

    // -- String --

    /// Create a string value from a pointer to a StringObj.
    ///
    /// # Safety
    /// `obj` must be a valid, 8-byte-aligned pointer to a live `StringObj`.
    #[inline]
    pub unsafe fn from_string_ptr(obj: *const StringObj) -> Self {
        debug_assert!(!obj.is_null());
        debug_assert!(obj as usize & TAG_MASK == 0, "StringObj not aligned");
        Self(obj as usize | TAG_STRING, PhantomData)
    }

    // -- Float --

    /// Create a float value from a pointer to a FloatObj.
    ///
    /// # Safety
    /// `obj` must be a valid, 8-byte-aligned pointer to a live `FloatObj`.
    #[inline]
    pub unsafe fn from_float_ptr(obj: *const FloatObj) -> Self {
        debug_assert!(!obj.is_null());
        debug_assert!(obj as usize & TAG_MASK == 0, "FloatObj not aligned");
        Self(obj as usize | TAG_FLOAT, PhantomData)
    }

    // -- Vectorlike --

    /// Create a vectorlike value from a pointer to a VecLikeHeader.
    ///
    /// # Safety
    /// `obj` must be a valid, 8-byte-aligned pointer to a live veclike object.
    #[inline]
    pub unsafe fn from_veclike_ptr(obj: *const VecLikeHeader) -> Self {
        debug_assert!(!obj.is_null());
        debug_assert!(obj as usize & TAG_MASK == 0, "VecLikeHeader not aligned");
        Self(obj as usize | TAG_VECLIKE, PhantomData)
    }

    // -- GNU Lisp object constructors --

    /// Create a char value. In GNU Emacs, characters ARE integers (fixnums).
    /// `?A` is just the integer 65.
    #[inline]
    pub fn char(c: char) -> Self {
        Self::fixnum(c as i64)
    }

    /// Create a keyword value from a SymId.
    /// In GNU Emacs, keywords are ordinary symbols with `:` prefix names.
    #[inline]
    pub fn from_kw_id(id: SymId) -> Self {
        Self::from_sym_id(id)
    }

    /// Create a subr value from a SymId.
    ///
    /// GNU Emacs represents subrs as `PVEC_SUBR` vectorlike objects, not as
    /// immediate values. Neomacs keeps the Rust entry point in the global subr
    /// table, while this value is the Lisp-visible `#<subr NAME>` object.
    #[inline]
    /// The canonical subr object for `sym_id`.
    ///
    /// Memoized by the ASKED-ABOUT symbol, not just the canonical one. The
    /// canonicalization behind it — `symbol_name_id` then
    /// `canonical_symbol_for_name` — is two interner lookups, and this runs on
    /// every arithmetic opcode the VM dispatches: on `nbody` it was 115
    /// Ir/call over 1.74M calls, 8% of the row, to re-derive an answer that
    /// changes only when a symbol is uninterned or renamed.
    ///
    /// Soundness: the memo holds static subr objects, which are leaked and
    /// never moved, so the VALUE can never go stale; only the name -> canonical
    /// mapping can, and that bumps `symbol_registry_epoch`, which is exactly
    /// what the memo validates against.
    pub fn subr_from_sym_id<F: CanonicalSubrFactory>(sym_id: crate::intern::SymId) -> Self {
        let idx = sym_id.0 as usize;
        let epoch = symbol_registry_epoch_value();
        let hit = SUBR_BY_SYM.with(|cache| {
            let mut cache = cache.borrow_mut();
            if cache.0 != epoch {
                // The name -> canonical mapping moved; everything memoized
                // under the old one has to be re-derived.
                cache.0 = epoch;
                cache.1.clear();
                return None;
            }
            cache.1.get(idx).copied().flatten()
        });
        if let Some(value) = hit {
            return value;
        }
        let canonical = canonical_symbol_for_name(symbol_name_id(sym_id)).unwrap_or(sym_id);
        let value = canonical_subr_object::<F>(canonical);
        SUBR_BY_SYM.with(|cache| {
            let mut cache = cache.borrow_mut();
            if cache.1.len() <= idx {
                cache.1.resize_with(idx + 1, || None);
            }
            cache.1[idx] = Some(value);
        });
        value
    }

    // ---------------------------------------------------------------------------
    // Tag checks — all compile to a single AND + CMP
    // ---------------------------------------------------------------------------

    /// Raw tag (low 3 bits).
    #[inline(always)]
    pub fn tag(self) -> usize {
        self.0 & TAG_MASK
    }

    /// Raw bits (for hashing, pointer identity, etc.).
    #[inline(always)]
    pub fn bits(self) -> usize {
        self.0
    }

    /// Test-support [`HeapWord`] proof for this value's raw word.
    ///
    /// Only this crate can mint a `HeapWord`, so the ownership probe stays a
    /// safe function even though it rebuilds a `TaggedValue` internally.
    ///
    /// [`HeapWord`]: crate::tagged::gc::HeapWord
    #[cfg(any(test, feature = "test-support"))]
    #[inline(always)]
    pub fn heap_word_for_test(self) -> crate::tagged::gc::HeapWord {
        crate::tagged::gc::HeapWord::new(self.0)
    }

    /// Reconstruct a value from its raw tagged bits (the inverse of [`bits`]).
    ///
    /// `pub(crate)` and unchecked: the caller must supply bits that originated
    /// from a real `Value` (e.g. the baseline JIT, which only ever returns a
    /// constant-pool entry, nil/t, or a freshly tagged fixnum).
    ///
    /// [`bits`]: Self::bits
    #[inline(always)]
    #[doc(hidden)]
    pub const unsafe fn from_bits(bits: usize) -> Self {
        Self(bits, PhantomData)
    }

    #[inline(always)]
    pub fn is_nil(self) -> bool {
        self.0 == 0
    }

    /// Check for `t` (the canonical true value).
    #[inline(always)]
    pub fn is_t(self) -> bool {
        self.0 == Self::T.0
    }

    #[inline(always)]
    pub fn is_fixnum(self) -> bool {
        self.0 & FIXNUM_CHECK_MASK == FIXNUM_CHECK_VALUE
    }

    /// Whether a raw tagged word carries the fixnum tag bits.
    #[inline(always)]
    pub const fn bits_are_fixnum(bits: usize) -> bool {
        bits & FIXNUM_CHECK_MASK == FIXNUM_CHECK_VALUE
    }

    /// Decode an immediate tagged word (`nil`, `t`, or a fixnum) without
    /// ever constructing a heap pointer from arbitrary bits.
    #[inline]
    pub const fn try_immediate_from_bits(bits: usize) -> Option<Self> {
        if bits == Self::NIL.0 {
            Some(Self::NIL)
        } else if bits == Self::T.0 {
            Some(Self::T)
        } else if Self::bits_are_fixnum(bits) {
            Some(Self(bits, PhantomData))
        } else {
            None
        }
    }

    /// Check if this value is a symbol.
    /// In GNU Emacs, keywords are symbols (interned with `:` prefix).
    /// Check if this value is a symbol. Keywords are symbols (name starts
    /// with `:`). nil and t are also symbols.
    #[inline(always)]
    pub fn is_bare_symbol(self) -> bool {
        self.0 & TAG_MASK == TAG_SYMBOL
    }

    #[inline(always)]
    pub fn is_cons(self) -> bool {
        self.0 & TAG_MASK == TAG_CONS
    }

    #[inline(always)]
    pub fn is_string(self) -> bool {
        self.0 & TAG_MASK == TAG_STRING
    }

    #[inline(always)]
    pub fn is_float(self) -> bool {
        self.0 & TAG_MASK == TAG_FLOAT
    }

    #[inline(always)]
    pub fn is_veclike(self) -> bool {
        self.0 & TAG_MASK == TAG_VECLIKE
    }

    /// True if this is the `Qunbound` sentinel.
    ///
    /// `Qunbound` marks a "no value" state for symbol value cells
    /// and buffer-local alist entries. Seeing it in an ordinary
    /// read path means the caller should signal `void-variable`
    /// or treat the binding as absent. Mirrors GNU's `BASE_EQ (x,
    /// Qunbound)` checks throughout `data.c`.
    #[inline]
    pub fn is_unbound(self) -> bool {
        self.0 == Self::UNBOUND.0
    }

    /// In GNU Emacs, characters are integers. `characterp` checks if the
    /// integer is in the valid Unicode codepoint range (0..=0x3FFFFF in GNU,
    /// 0..=0x10FFFF for valid Unicode).
    #[inline]
    pub fn is_char(self) -> bool {
        if let Some(n) = self.as_fixnum() {
            (0..=0x3F_FFFF).contains(&n) // GNU MAX_CHAR
        } else {
            false
        }
    }

    /// In GNU Emacs, keywords are symbols whose name starts with `:`.
    #[inline]
    pub fn is_bare_keyword(self) -> bool {
        self.as_bare_symbol_id()
            .is_some_and(crate::intern::is_keyword_id)
    }

    /// Subrs are PVEC_SUBR-like vectorlike objects, matching GNU Emacs.
    #[inline(always)]
    pub fn is_subr(self) -> bool {
        self.veclike_type() == Some(super::header::VecLikeType::Subr)
    }

    /// Bignums are PVEC_BIGNUM veclike heap objects (mirrors GNU `BIGNUMP`).
    #[inline(always)]
    pub fn is_bignum(self) -> bool {
        self.veclike_type() == Some(super::header::VecLikeType::Bignum)
    }

    /// Get a borrowed reference to the underlying `malachite::Integer`.
    /// Returns `None` if this value isn't a bignum.
    ///
    /// # Safety / lifetime
    /// The returned reference is `'static` because callers can't easily
    /// thread a heap lifetime through `Value`. The pointer is only
    /// valid for as long as the underlying heap object is alive — the
    /// caller must avoid GC across the borrow. This matches the
    /// existing `as_str` / `xfloat` pattern.
    #[inline]
    pub fn as_bignum(self) -> Option<&'static Integer> {
        if self.is_bignum() {
            let ptr = (self.0 & !TAG_MASK) as *const BignumObj;
            // Safety: tag check ensures this is a BignumObj allocated
            // through `alloc_bignum`, which puts a `VecLikeHeader` at
            // offset 0 followed by `value: Integer`.
            Some(unsafe { &(*ptr).value })
        } else {
            None
        }
    }

    /// If this is a symbol-with-pos, return a reference to the object.
    pub fn as_symbol_with_pos(&self) -> Option<&SymbolWithPosObj> {
        // One observed projection retains the first-read revision for both
        // header and payload; no callback or write separates these reads.
        let header = self.as_veclike_ptr()?;
        if unsafe { (*header).type_tag } == VecLikeType::SymbolWithPos {
            Some(unsafe { &*(header as *const SymbolWithPosObj) })
        } else {
            None
        }
    }

    /// If this is an SQLite object, return a reference to the object.
    pub fn as_sqlite(&self) -> Option<&SqliteObj> {
        if self.veclike_type() == Some(VecLikeType::Sqlite) {
            Some(unsafe { &*(self.as_veclike_ptr()? as *const SqliteObj) })
        } else {
            None
        }
    }

    /// If this is a user-pointer object, return a reference to the object.
    pub fn as_user_ptr(&self) -> Option<&UserPtrObj> {
        if self.veclike_type() == Some(VecLikeType::UserPtr) {
            Some(unsafe { &*(self.as_veclike_ptr()? as *const UserPtrObj) })
        } else {
            None
        }
    }

    /// If this is a module-function object, return a reference to the object.
    pub fn as_module_function(&self) -> Option<&ModuleFunctionObj> {
        if self.veclike_type() == Some(VecLikeType::ModuleFunction) {
            Some(unsafe { &*(self.as_veclike_ptr()? as *const ModuleFunctionObj) })
        } else {
            None
        }
    }

    /// If this is a symbol-with-pos, return the bare symbol Value.
    pub fn as_symbol_with_pos_sym(&self) -> Option<TaggedValue> {
        self.as_symbol_with_pos().map(|swp| swp.sym)
    }

    /// Same capture precondition as [`Self::cons_car_unobserved`]. A pure
    /// scan can unwrap positioned symbols without another scope check.
    #[inline(always)]
    #[doc(hidden)]
    pub fn as_symbol_with_pos_sym_unobserved(self) -> Option<TaggedValue> {
        if !self.is_veclike() {
            return None;
        }
        let ptr = (self.0 & !TAG_MASK) as *const VecLikeHeader;
        if unsafe { (*ptr).type_tag } != VecLikeType::SymbolWithPos {
            return None;
        }
        Some(unsafe { (*(ptr as *const SymbolWithPosObj)).sym })
    }

    /// If this is a symbol-with-pos, return the position as i64.
    pub fn as_symbol_with_pos_pos(&self) -> Option<i64> {
        self.as_symbol_with_pos()
            .and_then(|swp| swp.pos.as_fixnum())
    }

    /// True if this value holds a heap pointer (needs GC tracing).
    #[inline]
    pub fn is_heap_object(self) -> bool {
        matches!(self.tag(), TAG_CONS | TAG_STRING | TAG_FLOAT | TAG_VECLIKE)
    }

    /// Check if this value is a list (nil or cons).
    #[inline]
    pub fn is_list(self) -> bool {
        self.is_nil() || self.is_cons()
    }

    // ---------------------------------------------------------------------------
    // Extractors
    // ---------------------------------------------------------------------------

    /// Extract fixnum value. Returns None if not a fixnum.
    #[inline]
    pub fn as_fixnum(self) -> Option<i64> {
        if self.is_fixnum() {
            Some((self.0 as i64) >> FIXNUM_SHIFT)
        } else {
            None
        }
    }

    /// The fixnum payload as a [`Fixnum`]: decoding never leaves the fixnum
    /// range, so callers need no further range check.
    #[inline]
    #[doc(hidden)]
    pub fn as_fixnum_value(self) -> Option<Fixnum> {
        self.as_fixnum().map(Fixnum)
    }

    /// Extract fixnum value without tag check. Caller must ensure `is_fixnum()`.
    #[inline(always)]
    pub fn xfixnum(self) -> i64 {
        debug_assert!(self.is_fixnum());
        (self.0 as i64) >> FIXNUM_SHIFT
    }

    /// Extract SymId for a symbol (including keywords, which are symbols
    /// Extract SymId for a symbol (including keywords). Returns None if not a symbol.
    #[inline(always)]
    pub fn as_bare_symbol_id(self) -> Option<SymId> {
        if self.0 & TAG_MASK == TAG_SYMBOL {
            Some(SymId((self.0 >> TAG_BITS) as u32))
        } else {
            None
        }
    }

    /// Extract SymId without tag check. Caller must ensure `is_bare_symbol()`.
    #[inline(always)]
    pub fn xbare_symbol_id(self) -> SymId {
        debug_assert!(self.is_bare_symbol());
        SymId((self.0 >> TAG_BITS) as u32)
    }

    /// Extract char. Characters are fixnums in the valid codepoint range.
    /// Returns None if not a character (not fixnum or out of range).
    #[inline]
    pub fn as_char(self) -> Option<char> {
        if let Some(n) = self.as_fixnum() {
            if (0..=0x3F_FFFF).contains(&n) {
                // GNU Emacs allows codepoints up to MAX_CHAR (0x3FFFFF)
                // which includes non-Unicode internal chars. For Rust char,
                // we can only convert valid Unicode codepoints.
                char::from_u32(n as u32)
            } else {
                None
            }
        } else {
            None
        }
    }

    /// Extract keyword SymId. Returns None if not a keyword.
    /// Keywords are symbols with `:` prefix, so this extracts the symbol id.
    #[inline]
    pub fn as_bare_keyword_id(self) -> Option<SymId> {
        if self.is_bare_keyword() {
            self.as_bare_symbol_id()
        } else {
            None
        }
    }

    /// Extract the canonical public symbol id for a subr.
    #[inline(always)]
    pub fn as_subr_id(self) -> Option<SymId> {
        let header = self.as_veclike_ptr()?;
        if unsafe { (*header).type_tag } == VecLikeType::Subr {
            let ptr = header as *const super::header::SubrMetadata;
            Some(unsafe { (*ptr).sym_id })
        } else {
            None
        }
    }

    /// Read GNU's intrinsic primitive-command state from the subr object.
    #[inline(always)]
    pub fn subr_interactivity(self) -> Option<super::header::SubrInteractivity> {
        let header = self.as_veclike_ptr()?;
        if unsafe { (*header).type_tag } != VecLikeType::Subr {
            return None;
        }
        let ptr = header as *const super::header::SubrMetadata;
        Some(unsafe { (*ptr).interactivity })
    }

    // -- Heap pointer extractors --

    /// Extract raw cons cell pointer. Returns None if not a cons.
    #[inline(always)]
    pub fn as_cons_ptr(self) -> Option<*const ConsCell> {
        if self.is_cons() {
            super::collection_reads::observe(self);
            Some((self.0 & !TAG_MASK) as *const ConsCell)
        } else {
            None
        }
    }

    /// Tag failure shared by the cons accessors. Cold and never-inlined so a
    /// site that does not fold keeps a compare and one call. `track_caller`
    /// reports the accessor.
    #[cold]
    #[inline(never)]
    #[track_caller]
    fn cons_accessor_requires_a_cons() -> ! {
        panic!("cons accessor requires a cons");
    }

    /// Extract raw cons cell pointer. Panics if this is not a cons.
    ///
    /// A caller that has already tested [`Self::is_cons`] does not pay for
    /// this check: it is the same tag compare, and the dominating branch
    /// deletes it.
    #[inline(always)]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn xcons_ptr(self) -> *const ConsCell {
        if !self.is_cons() {
            Self::cons_accessor_requires_a_cons();
        }
        super::collection_reads::observe(self);
        (self.0 & !TAG_MASK) as *const ConsCell
    }

    /// Extract raw string object pointer.
    ///
    /// Returns `None` when this is not a string, or if an unsafe caller forged
    /// a null pointer with `TAG_STRING`.
    #[inline(always)]
    pub fn as_string_ptr(self) -> Option<*const StringObj> {
        if !self.is_string() {
            return None;
        }
        let ptr = (self.0 & !TAG_MASK) as *const StringObj;
        if ptr.is_null() {
            return None;
        }
        super::collection_reads::observe(self);
        Some(ptr)
    }

    /// Extract raw float object pointer. Returns None if not a float.
    #[inline(always)]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn as_float_ptr(self) -> Option<*const FloatObj> {
        if self.is_float() {
            Some((self.0 & !TAG_MASK) as *const FloatObj)
        } else {
            None
        }
    }

    /// Extract raw veclike header pointer. Returns None if not veclike.
    #[inline(always)]
    pub fn as_veclike_ptr(self) -> Option<*const VecLikeHeader> {
        if self.is_veclike() {
            super::collection_reads::observe(self);
            Some((self.0 & !TAG_MASK) as *const VecLikeHeader)
        } else {
            None
        }
    }

    /// Extract raw heap pointer (any heap type). Returns None if immediate.
    #[inline]
    pub fn heap_ptr(self) -> Option<*const u8> {
        if self.is_heap_object() {
            super::collection_reads::observe(self);
            Some((self.0 & !TAG_MASK) as *const u8)
        } else {
            None
        }
    }

    // ---------------------------------------------------------------------------
    // Cons accessors (direct pointer deref, no heap indirection)
    // ---------------------------------------------------------------------------

    /// Get the car of a cons cell. Panics if not a cons.
    #[inline(always)]
    pub fn cons_car(self) -> Self {
        let car = unsafe { (*self.xcons_ptr()).car() };
        debug_assert!(
            !car.is_dead(),
            "C1 violation: cons_car read a swept/DEAD cons cell"
        );
        car
    }

    /// Get the cdr of a cons cell. Panics if not a cons.
    #[inline(always)]
    pub fn cons_cdr(self) -> Self {
        // SAFETY: `self.xcons_ptr()` proved a live cons cell.
        unsafe {
            let cell = &*self.xcons_ptr();
            debug_assert!(
                !cell.car().is_dead(),
                "C1 violation: cons_cdr read a swept/DEAD cons cell"
            );
            cell.cdr()
        }
    }

    /// Atomic (`Acquire`) read of a cons cell's `car` field for turn-free
    /// `ConsFieldRead` primitives (PARALLEL-IN-HOSTED-r6 §7 A1). Pairs with
    /// `store_cons_slot`'s `Release` atomic store.
    #[inline(always)]
    #[doc(hidden)]
    pub fn cons_car_atomic(self) -> Self {
        // SAFETY: `self.xcons_ptr()` proved a live cons cell.
        let car = unsafe { (*self.xcons_ptr()).load_car_atomic() };
        debug_assert!(
            !car.is_dead(),
            "C1 violation: cons_car_atomic read a swept/DEAD cons cell"
        );
        car
    }

    /// Atomic (`Acquire`) read of a cons cell's `cdr` field for turn-free
    /// `ConsFieldRead` primitives (PARALLEL-IN-HOSTED-r6 §7 A1). Pairs with
    /// `store_cons_slot`'s `Release` atomic store.
    #[inline(always)]
    #[doc(hidden)]
    pub fn cons_cdr_atomic(self) -> Self {
        // SAFETY: `self.xcons_ptr()` proved a live cons cell.
        unsafe {
            let cell = &*self.xcons_ptr();
            debug_assert!(
                !cell.load_car_relaxed().is_dead(),
                "C1 violation: cons_cdr_atomic read a swept/DEAD cons cell"
            );
            cell.load_cdr()
        }
    }

    /// Read only after the caller has established that no capture is active
    /// on this mutator. This state must hold at every unobserved read; a
    /// synchronous nested callback may run captures if it restores that state
    /// before traversal resumes. Other mutators' captures observe their own
    /// reads and do not require this mutator to record dependencies.
    #[inline(always)]
    #[doc(hidden)]
    pub fn cons_car_unobserved(self) -> Self {
        // Same tag compare as the caller's `is_cons` test. On that path the
        // branch deletes; a bare call panics instead of reading a wild word.
        if !self.is_cons() {
            Self::cons_accessor_requires_a_cons();
        }
        // An admitted cons has exact tag TAG_CONS. Subtracting it
        // recovers the same aligned base and permits a field displacement.
        let car = unsafe { (*(self.0.wrapping_sub(TAG_CONS) as *const ConsCell)).car() };
        debug_assert!(
            !car.is_dead(),
            "C1 violation: cons_car_unobserved read a swept/DEAD cons cell"
        );
        car
    }

    /// Same capture precondition as [`Self::cons_car_unobserved`].
    #[inline(always)]
    #[doc(hidden)]
    pub fn cons_cdr_unobserved(self) -> Self {
        // Same tag compare as the caller's `is_cons` test. On that path the
        // branch deletes; a bare call panics instead of reading a wild word.
        if !self.is_cons() {
            Self::cons_accessor_requires_a_cons();
        }
        // An admitted cons has exact tag TAG_CONS. Subtracting it
        // recovers the same aligned base and permits a field displacement.
        // SAFETY: `is_cons()` proved TAG_CONS on an admitted live cons cell.
        unsafe {
            let cell = &*(self.0.wrapping_sub(TAG_CONS) as *const ConsCell);
            debug_assert!(
                !cell.car().is_dead(),
                "C1 violation: cons_cdr_unobserved read a swept/DEAD cons cell"
            );
            cell.cdr()
        }
    }

    /// Car of a cons the caller has already proved.
    ///
    /// # Safety
    ///
    /// `self.is_cons()` is true and the cell is live. This does not test the
    /// tag. It observes the cell, same as [`Self::cons_car`].
    #[inline(always)]
    pub unsafe fn cons_car_unchecked(self) -> Self {
        debug_assert!(self.is_cons());
        super::collection_reads::observe(self);
        let car = unsafe { (*((self.0 & !TAG_MASK) as *const ConsCell)).car() };
        debug_assert!(
            !car.is_dead(),
            "C1 violation: cons_car_unchecked read a swept/DEAD cons cell"
        );
        car
    }

    /// Cdr of a cons the caller has already proved.
    ///
    /// # Safety
    ///
    /// Same as [`Self::cons_car_unchecked`].
    #[inline(always)]
    pub unsafe fn cons_cdr_unchecked(self) -> Self {
        debug_assert!(self.is_cons());
        super::collection_reads::observe(self);
        // SAFETY: caller upholds `self.is_cons()` and live cell contract.
        unsafe {
            let cell = &*((self.0 & !TAG_MASK) as *const ConsCell);
            debug_assert!(
                !cell.car().is_dead(),
                "C1 violation: cons_cdr_unchecked read a swept/DEAD cons cell"
            );
            cell.cdr()
        }
    }

    /// Unobserved car of a cons the caller has already proved.
    ///
    /// # Safety
    ///
    /// `self.is_cons()` is true and the cell is live. This does not test the
    /// tag and does not observe the cell, same as [`Self::cons_car_unobserved`].
    /// The caller also upholds that function's capture precondition.
    #[inline(always)]
    pub unsafe fn cons_car_unobserved_unchecked(self) -> Self {
        debug_assert!(self.is_cons());
        let car = unsafe { (*(self.0.wrapping_sub(TAG_CONS) as *const ConsCell)).car() };
        debug_assert!(
            !car.is_dead(),
            "C1 violation: cons_car_unobserved_unchecked read a swept/DEAD cons cell"
        );
        car
    }

    /// Unobserved cdr of a cons the caller has already proved.
    ///
    /// # Safety
    ///
    /// Same as [`Self::cons_car_unobserved_unchecked`].
    #[inline(always)]
    pub unsafe fn cons_cdr_unobserved_unchecked(self) -> Self {
        debug_assert!(self.is_cons());
        // SAFETY: caller upholds `self.is_cons()` and live cell contract.
        unsafe {
            let cell = &*(self.0.wrapping_sub(TAG_CONS) as *const ConsCell);
            debug_assert!(
                !cell.car().is_dead(),
                "C1 violation: cons_cdr_unobserved_unchecked read a swept/DEAD cons cell"
            );
            cell.cdr()
        }
    }

    /// Set the car of a cons cell. Panics if not a cons.
    #[inline(always)]
    pub fn set_car(self, val: Self) {
        assert!(crate::tagged::mutate::set_cons_car(self, val));
    }

    /// Set the cdr of a cons cell. Panics if not a cons.
    #[inline(always)]
    pub fn set_cdr(self, val: Self) {
        assert!(crate::tagged::mutate::set_cons_cdr(self, val));
    }

    /// [`Self::set_car`] issued by `TextPropertyTable` on its own interval
    /// plist: the store does not advance the exposed-plist mutation epoch.
    #[inline(always)]
    pub(crate) fn set_car_from_text_property_table(self, val: Self) {
        assert!(crate::tagged::mutate::set_text_property_plist_slot(
            self,
            crate::tagged::mutate::ConsSlot::Car,
            val
        ));
    }

    /// [`Self::set_cdr`] issued by `TextPropertyTable` on its own interval
    /// plist: the store does not advance the exposed-plist mutation epoch.
    #[inline(always)]
    pub(crate) fn set_cdr_from_text_property_table(self, val: Self) {
        assert!(crate::tagged::mutate::set_text_property_plist_slot(
            self,
            crate::tagged::mutate::ConsSlot::Cdr,
            val
        ));
    }

    // ---------------------------------------------------------------------------
    // Float accessor
    // ---------------------------------------------------------------------------

    /// Get the f64 value of a float. Panics if not a float.
    #[inline(always)]
    pub fn xfloat(self) -> f64 {
        debug_assert!(self.is_float());
        unsafe { (*(self.as_float_ptr().unwrap())).value }
    }

    // ---------------------------------------------------------------------------
    // Veclike accessors
    // ---------------------------------------------------------------------------

    /// Get the veclike sub-type. Returns None if not veclike.
    #[inline(always)]
    pub fn veclike_type(self) -> Option<VecLikeType> {
        if self.is_veclike() {
            Some(unsafe { (*self.as_veclike_ptr().unwrap()).type_tag })
        } else {
            None
        }
    }

    // ---------------------------------------------------------------------------
    // Type dispatch enum (for exhaustive matching)
    // ---------------------------------------------------------------------------

    /// Decode into a `ValueKind` enum for exhaustive pattern matching.
    /// This provides Rust `match` ergonomics without the old `Value` enum.
    #[inline(always)]
    pub fn kind(self) -> ValueKind {
        match self.tag() {
            TAG_SYMBOL => {
                if self.is_nil() {
                    ValueKind::Nil
                } else if self.is_t() {
                    ValueKind::T
                } else if self.is_unbound() {
                    ValueKind::Unbound
                } else {
                    ValueKind::Symbol(self.xbare_symbol_id())
                }
            }
            _ if self.is_fixnum() => ValueKind::Fixnum(self.xfixnum()),
            TAG_CONS => ValueKind::Cons,
            TAG_VECLIKE => {
                ValueKind::Veclike(unsafe { (*self.as_veclike_ptr().unwrap()).type_tag })
            }
            TAG_STRING => ValueKind::String,
            TAG_FLOAT => ValueKind::Float,
            _ => ValueKind::Unknown,
        }
    }
}

// ---------------------------------------------------------------------------
// Backward-compatible API (matches old Value enum methods)
// ---------------------------------------------------------------------------

impl TaggedValue {
    // -- Compat constructors that allocate on the thread-local heap --

    /// Create a keyword by interning a name string.
    pub fn keyword_by_name(s: impl AsRef<str>) -> Self {
        Self::from_kw_id(crate::intern::intern(s.as_ref()))
    }

    /// `Value::t()` — compat alias for `Value::T`.
    pub fn t() -> Self {
        Self::T
    }

    /// `Value::bool(b)` — convert bool to nil/t.
    pub fn bool_val(b: bool) -> Self {
        if b { Self::T } else { Self::NIL }
    }

    // -- Compat predicates --

    /// True if this value is "truthy" (not nil).
    #[inline(always)]
    pub fn is_truthy(self) -> bool {
        !self.is_nil()
    }

    /// True for integers — both fixnums and bignums (matches GNU `INTEGERP`).
    /// Characters are also integers in GNU Emacs, and since chars are encoded
    /// as fixnums, they fall through the fixnum branch.
    #[inline(always)]
    pub fn is_integer(self) -> bool {
        self.is_fixnum() || self.is_bignum()
    }

    /// True for any number (fixnum, bignum, or float). Mirrors GNU `NUMBERP`.
    #[inline]
    pub fn is_number(self) -> bool {
        self.is_fixnum() || self.is_bignum() || self.is_float()
    }

    /// True if this value is a vector (veclike with Vector type tag).
    #[inline]
    pub fn is_vector(self) -> bool {
        self.veclike_type() == Some(VecLikeType::Vector)
    }

    /// True if this value is a char-table (GNU PVEC_CHAR_TABLE shape).
    #[inline]
    pub fn is_char_table(self) -> bool {
        self.veclike_type() == Some(VecLikeType::CharTable)
    }

    /// True if this value is a sub-char-table (GNU PVEC_SUB_CHAR_TABLE shape).
    #[inline]
    pub(crate) fn is_sub_char_table(self) -> bool {
        self.veclike_type() == Some(VecLikeType::SubCharTable)
    }

    /// True if this value is a record (veclike with Record type tag).
    #[inline]
    pub fn is_record(self) -> bool {
        self.veclike_type() == Some(VecLikeType::Record)
    }

    /// True if this value is an opened font pseudovector.
    #[inline]
    pub fn is_font_object(self) -> bool {
        self.veclike_type() == Some(VecLikeType::Font)
    }

    /// True if this value is an opaque `font-spec` pseudovector.
    #[inline]
    pub fn is_font_spec(self) -> bool {
        self.veclike_type() == Some(VecLikeType::FontSpec)
    }

    /// True if this value is an opaque `font-entity` pseudovector.
    #[inline]
    pub fn is_font_entity(self) -> bool {
        self.veclike_type() == Some(VecLikeType::FontEntity)
    }

    /// True if this value is a window configuration (veclike with the
    /// WindowConfiguration type tag). Opaque to vector/array/sequence predicates.
    #[inline]
    pub fn is_window_configuration(self) -> bool {
        self.veclike_type() == Some(VecLikeType::WindowConfiguration)
    }

    /// True if this value is a hash table.
    #[inline]
    pub fn is_hash_table(self) -> bool {
        self.veclike_type() == Some(VecLikeType::HashTable)
    }

    /// True if this value is a GNU-shaped obarray object.
    #[inline]
    pub fn is_obarray(self) -> bool {
        self.veclike_type() == Some(VecLikeType::Obarray)
    }

    /// True if this value is a symbol-with-pos pseudo-vector.
    #[inline]
    pub fn is_symbol_with_pos(self) -> bool {
        self.veclike_type() == Some(VecLikeType::SymbolWithPos)
    }

    /// True if this is an SQLite database or statement object.
    #[inline]
    pub fn is_sqlite(self) -> bool {
        self.veclike_type() == Some(VecLikeType::Sqlite)
    }

    /// True if this is a user-pointer object (PVEC_USER_PTR).
    #[inline]
    pub fn is_user_ptr(self) -> bool {
        self.veclike_type() == Some(VecLikeType::UserPtr)
    }

    /// True if this is a module-function object (PVEC_MODULE_FUNCTION).
    #[inline]
    pub fn is_module_function(self) -> bool {
        self.veclike_type() == Some(VecLikeType::ModuleFunction)
    }

    /// True if this value is callable (lambda, macro, bytecode, subr, module-function).
    #[inline]
    pub fn is_function(self) -> bool {
        self.is_subr()
            || matches!(
                self.veclike_type(),
                Some(VecLikeType::Lambda | VecLikeType::ByteCode | VecLikeType::ModuleFunction)
            )
    }

    /// Human-readable type name.
    pub fn type_name(self) -> &'static str {
        match self.kind() {
            ValueKind::Nil => "nil",
            ValueKind::T => "symbol",
            ValueKind::Fixnum(_) => "integer",
            ValueKind::Symbol(_) => "symbol",
            ValueKind::Cons => "cons",
            ValueKind::String => "string",
            ValueKind::Float => "float",
            ValueKind::Subr(_) => "subr",
            ValueKind::Veclike(ty) => match ty {
                VecLikeType::Subr => "subr",
                VecLikeType::Xwidget => "xwidget",
                VecLikeType::XwidgetView => "xwidget-view",
                VecLikeType::Vector => "vector",
                VecLikeType::HashTable => "hash-table",
                VecLikeType::Lambda => "closure",
                VecLikeType::Macro => "macro",
                VecLikeType::ByteCode => "byte-code",
                VecLikeType::Record => "record",
                VecLikeType::Font => "font-object",
                VecLikeType::WindowConfiguration => "window-configuration",
                VecLikeType::Overlay => "overlay",
                VecLikeType::Marker => "marker",
                VecLikeType::Buffer => "buffer",
                VecLikeType::Window => "window",
                VecLikeType::Frame => "frame",
                VecLikeType::Timer => "timer",
                VecLikeType::Process => "process",
                VecLikeType::Terminal => "terminal",
                // GNU Emacs reports both fixnums and bignums as
                // "integer" via `Ftype_of` / `Fcl_type_of`.
                VecLikeType::Bignum => "integer",
                VecLikeType::SymbolWithPos => "symbol-with-pos",
                VecLikeType::Finalizer => "finalizer",
                VecLikeType::BoolVector => "bool-vector",
                VecLikeType::Sqlite => "sqlite",
                VecLikeType::Thread => "thread",
                VecLikeType::Mutex => "mutex",
                VecLikeType::CondVar => "condvar",
                VecLikeType::UserPtr => "user-ptr",
                VecLikeType::ModuleFunction => "module-function",
                VecLikeType::TsParser => "treesit-parser",
                VecLikeType::TsNode => "treesit-node",
                VecLikeType::TsCompiledQuery => "treesit-compiled-query",
                VecLikeType::FontSpec => "font-spec",
                VecLikeType::FontEntity => "font-entity",
                VecLikeType::CharTable => "char-table",
                VecLikeType::SubCharTable => "sub-char-table",
                VecLikeType::Obarray => "obarray",
                VecLikeType::SurfaceHandle => "neomacs-surface",
                VecLikeType::VideoHandle => "neomacs-video",
            },
            ValueKind::Unbound => "unbound",
            ValueKind::Unknown => "unknown",
        }
    }

    // -- Numeric extraction --

    /// Extract integer value (alias for as_fixnum).
    #[inline]
    pub fn as_int(self) -> Option<i64> {
        self.as_fixnum()
    }

    /// Extract float value. Returns None if not a float.
    #[inline]
    pub fn as_float(self) -> Option<f64> {
        if self.is_float() {
            Some(self.xfloat())
        } else {
            None
        }
    }

    /// Extract numeric value as f64 (works for both fixnum and float).
    #[inline]
    pub fn as_number_f64(self) -> Option<f64> {
        if let Some(n) = self.as_fixnum() {
            Some(n as f64)
        } else {
            self.as_float()
        }
    }

    // -- String extraction --

    /// Get the string content as UTF-8 `&str`. Returns `None` if not a string
    /// **or** if the bytes are not valid UTF-8 (e.g. raw-byte Emacs encoding).
    ///
    /// Prefer `as_bytes()` / `equal_value` for byte-level equality — two
    /// different non-UTF-8 strings both return `None`, so comparing
    /// `as_utf8_str()` values with `==` will silently treat them as equal.
    pub fn as_utf8_str(self) -> Option<&'static str> {
        let Some(ptr) = self.as_string_ptr() else {
            return None;
        };
        // Safety: `as_string_ptr` refused non-strings and null pointers.
        // The string object is alive (caller must ensure no GC).
        // Lifetime is extended to 'static — same pattern as old Value::as_str.
        unsafe {
            let header = &(*ptr).header;
            if !matches!(header.kind, super::header::HeapObjectKind::String) {
                panic!(
                    "BUG: StringObj header.kind = {:?} (expected String) — \
                         possible use-after-free. Tagged value = {:#x}, ptr = {:?}",
                    header.kind, self.0, ptr,
                );
            }
            // The kind check above cannot see a slot reclaimed and handed
            // back to the SAME class arena, which is the common case for
            // strings. GNU's free marker can (DIVERGENCES.md 163):
            // `sweep_strings` nulls `s->u.s.data` "so that we know it's
            // free" (src/alloc.c:1878-1882).
            if (*ptr).data.is_reclaimed() {
                panic!(
                    "use-after-free: borrowed a string object the collector has \
                         reclaimed (StringObj at {ptr:?} carries GNU sweep_strings' \
                         null-data free marker). Tagged value = {:#x}. See \
                         `Value::as_lisp_string` and DIVERGENCES.md 163.",
                    self.0,
                );
            }
            (*ptr).data.as_utf8_str()
        }
    }

    /// Get symbol name. Returns None if not a symbol.
    /// For keywords (which are symbols in GNU Emacs), returns the keyword name
    /// (e.g., ":foo").
    pub fn as_bare_symbol_name(self) -> Option<&'static str> {
        self.as_bare_symbol_lisp_string()
            .and_then(LispString::as_utf8_str)
    }

    /// Get the exact Lisp-string storage for a symbol name.
    pub fn as_bare_symbol_lisp_string(self) -> Option<&'static LispString> {
        self.as_bare_symbol_id().map(resolve_sym_lisp_string)
    }

    /// Check if this symbol has the given name.
    ///
    /// Byte equality, not `as_symbol_name` — `name` is valid UTF-8, so
    /// equal bytes imply the symbol's name is too, and the old
    /// validate-then-compare paid a `from_utf8` walk per call (face
    /// attribute merging asks `is_bare_symbol_named("unspecified")` per
    /// attribute per face).
    pub fn is_bare_symbol_named(self, name: &str) -> bool {
        self.as_bare_symbol_lisp_string()
            .is_some_and(|s| s.as_bytes() == name.as_bytes())
    }
}

// ---------------------------------------------------------------------------
// ValueKind — exhaustive dispatch enum
// ---------------------------------------------------------------------------

/// GNU's `symbols-with-pos-enabled` policy, supplied by the owning Context.
///
/// This is a per-operation capability, not shared or cached Lisp state. Each
/// mutator supplies its own Context's policy; physical heap/reader operations
/// use the explicitly bare accessors instead.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SymbolMode {
    Bare,
    Positioned,
}

impl From<bool> for SymbolMode {
    fn from(enabled: bool) -> Self {
        if enabled {
            Self::Positioned
        } else {
            Self::Bare
        }
    }
}

impl SymbolMode {
    /// Mirror `maybe_remove_pos_from_symbol` without changing other values.
    #[inline]
    pub fn unwrap(self, value: TaggedValue) -> TaggedValue {
        if value.is_bare_symbol() || self == Self::Bare {
            value
        } else {
            value.as_symbol_with_pos_sym().unwrap_or(value)
        }
    }
}

impl TaggedValue {
    /// GNU SYMBOLP/XSYMBOL projection. The bare tag wins before the policy
    /// test; positioned heap data is observed only in enabled mode.
    #[inline]
    pub fn as_symbol_id(self, mode: SymbolMode) -> Option<SymId> {
        if let Some(id) = self.as_bare_symbol_id() {
            return Some(id);
        }
        match mode {
            SymbolMode::Bare => None,
            SymbolMode::Positioned => self
                .as_symbol_with_pos_sym()
                .and_then(TaggedValue::as_bare_symbol_id),
        }
    }

    #[inline]
    pub fn is_symbol(self, mode: SymbolMode) -> bool {
        // GNU SYMBOLP tests the wrapper tag; XSYMBOL alone projects its
        // payload. Keep the common bare tag ahead of the policy test.
        if self.is_bare_symbol() {
            return true;
        }
        match mode {
            SymbolMode::Bare => false,
            SymbolMode::Positioned => self.is_symbol_with_pos(),
        }
    }

    pub fn as_symbol_lisp_string(self, mode: SymbolMode) -> Option<&'static LispString> {
        self.as_symbol_id(mode).map(resolve_sym_lisp_string)
    }

    pub fn as_symbol_name(self, mode: SymbolMode) -> Option<&'static str> {
        self.as_symbol_lisp_string(mode)
            .and_then(LispString::as_utf8_str)
    }

    pub fn is_symbol_named(self, name: &str, mode: SymbolMode) -> bool {
        self.as_symbol_lisp_string(mode)
            .is_some_and(|s| s.as_bytes() == name.as_bytes())
    }

    #[inline]
    pub fn is_keyword(self, mode: SymbolMode) -> bool {
        self.as_symbol_id(mode)
            .is_some_and(crate::intern::is_keyword_id)
    }

    #[inline]
    pub fn as_keyword_id(self, mode: SymbolMode) -> Option<SymId> {
        self.as_symbol_id(mode)
            .filter(|id| crate::intern::is_keyword_id(*id))
    }
}

/// Decoded value kind for `match` ergonomics.
/// Use `value.kind()` to get this.
#[derive(Debug, Clone, Copy)]
pub enum ValueKind {
    Nil,
    T,
    /// Integer (fixnum). In GNU Emacs, characters are also integers.
    Fixnum(i64),
    /// Symbol (including keywords — they're symbols with `:` prefix names).
    Symbol(SymId),
    Cons,
    String,
    Float,
    // NOTE: No Char variant. Characters are Fixnum in GNU Emacs.
    // NOTE: No Keyword variant. Keywords are Symbol in GNU Emacs.
    /// Legacy decoded subr variant. GNU-shaped runtime subrs are
    /// `Veclike(VecLikeType::Subr)`.
    Subr(SymId),
    Veclike(VecLikeType),
    /// The `Qunbound` sentinel. Never reached by ordinary Lisp
    /// reads — a caller that dispatches on this should signal
    /// `void-variable` or treat the binding as absent.
    Unbound,
    Unknown,
}

// ---------------------------------------------------------------------------
// Debug / Display
// ---------------------------------------------------------------------------

impl fmt::Debug for TaggedValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.kind() {
            ValueKind::Nil => write!(f, "nil"),
            ValueKind::T => write!(f, "t"),
            ValueKind::Fixnum(n) => write!(f, "{}", n),
            ValueKind::Symbol(id) => write!(f, "Symbol({:?})", id),
            ValueKind::Cons => write!(f, "Cons@{:#x}", self.0 & !TAG_MASK),
            ValueKind::String => write!(f, "String@{:#x}", self.0 & !TAG_MASK),
            ValueKind::Float => {
                write!(f, "Float({})", self.xfloat())
            }
            ValueKind::Subr(sym_id) => write!(f, "Subr({:?})", sym_id),
            ValueKind::Veclike(ty) => write!(f, "{:?}@{:#x}", ty, self.0 & !TAG_MASK),
            ValueKind::Unbound => write!(f, "#<unbound>"),
            ValueKind::Unknown => write!(f, "Unknown({:#x})", self.0),
        }
    }
}

#[cfg(test)]
#[path = "value/tests/fixnum_boundary.rs"]
mod fixnum_boundary_tests;

#[cfg(test)]
#[path = "value/tests/cons_accessor_contract.rs"]
mod cons_accessor_contract;

#[cfg(test)]
#[path = "value/tests/dead_string_tag.rs"]
mod dead_string_tag;

/// Carrier park: drop subr-object caches (they hold heap Values).
#[doc(hidden)]
pub fn reset_carrier_tls() {
    STATIC_SUBR_OBJECTS.with(|table| table.borrow_mut().clear());
    SUBR_BY_SYM.with(|table| *table.borrow_mut() = (u64::MAX, Vec::new()));
}

/// Defense-in-depth check used by same-World fast reattach: true only when the
/// carrier's immutable startup subr-object table is still populated.
#[doc(hidden)]
pub fn has_static_subr_objects() -> bool {
    STATIC_SUBR_OBJECTS.with(|table| !table.borrow().is_empty())
}

/// Debug-only carrier TLS fingerprint for this module's classified records.
#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn carrier_tls_fingerprint(h: &mut u64) {
    crate::tls_fingerprint::mix(
        h,
        STATIC_SUBR_OBJECTS.with(|slot| slot.borrow().len() as u64),
    );
    crate::tls_fingerprint::mix_debug(h, SUBR_BY_SYM.with(|slot| format!("{:?}", slot.borrow())));
}
