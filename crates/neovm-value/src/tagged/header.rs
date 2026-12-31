//! Heap object headers and layouts for the tagged pointer GC.
//!
//! # Object categories
//!
//! **Cons cells** — no header, just `(car, cdr)` = 16 bytes.
//! GC uses an external mark bitmap in the cons block allocator.
//!
//! **Strings, Floats** — have a `GcHeader` for mark bit and sweep list.
//!
//! **Vectorlike objects** — have a `VecLikeHeader` (extends `GcHeader`)
//! with a `type_tag` field distinguishing vectors, hash tables, lambdas,
//! macros, bytecode, buffers, markers, overlays, records, etc.

use super::value::TaggedValue;
use crate::foreign_bytes::ForeignBytes;
use crate::intern::NameId;
use crate::intern::SymId;
use malachite::integer::Integer;
use neovm_display_identity::{VideoId, WebViewId};
use num_enum::{IntoPrimitive, TryFromPrimitive};
use std::sync::atomic::{AtomicU8, AtomicU64, AtomicUsize, Ordering};

mod atomic_value;
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) use atomic_value::AtomicTaggedValue;
pub(crate) mod module_finalizer;
#[cfg(feature = "sqlite")]
pub(crate) mod sqlite_finalizer;
#[cfg(all(feature = "test-support", feature = "sqlite"))]
pub use sqlite_finalizer::sqlite_obj_finalizer_installed;
mod value_vec;
pub(crate) use value_vec::OwnedValueVec;

// ---------------------------------------------------------------------------
// ConsCell — sealed in private sibling `tagged::cons_cell`, re-exported here
// for source compatibility.
// ---------------------------------------------------------------------------

pub use super::cons_cell::{ConsCdrOrNext, ConsCdrWord, ConsCell, ConsWord};

// ---------------------------------------------------------------------------
// GcHeader — shared header for all non-cons heap objects
// ---------------------------------------------------------------------------

/// GC header prepended to every non-cons heap object.
///
/// Provides mark bit for garbage collection and an intrusive linked list
/// pointer for sweep-phase traversal.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, IntoPrimitive, TryFromPrimitive)]
pub enum HeapObjectKind {
    String = 0,
    Float = 1,
    VecLike = 2,
}

#[repr(C)]
pub struct GcHeader {
    /// The TRI-STATE mark byte (P3.1 C2.2): `0` is unmarked at rest; `1` and
    /// `2` are "marked at [`MarkParity::One`] / [`MarkParity::Two`]". For
    /// YOUNG (not black-by-generation, heap-owned) non-cons objects, "marked
    /// this cycle" ≡ `byte == TaggedHeap::mark_parity`; the heap alternates
    /// its parity at `begin_collection` instead of walking `all_objects` to
    /// clear marks, so a raw nonzero byte alone means nothing — interpret it
    /// via `is_marked_at`/`mark_claim_at` with the owning heap's parity. `0`
    /// reads white under BOTH parities, which is what lets a future old
    /// object rest unmarked across majors of either parity (P3.1 GEN-3) and
    /// what new, mapped and static headers hold. Tenured objects freeze the
    /// byte at promotion and every reader asks
    /// `GcHeader::black_by_generation` first; mapped (pdump) objects mark
    /// via the heap's side tables and never interpret it. Accessed via
    /// relaxed atomics so the concurrent GC thread can claim it while the
    /// mutator allocate-blacks / reads it without a data race.
    pub marked: AtomicU8,
    /// Exact object category for typed sweep/deallocation.
    pub kind: HeapObjectKind,
    /// Tenured: an OLD or PERMANENT heap object (sticky once set). The first
    /// partition cycle tenures every surviving runtime object and makes only
    /// loader-stamped image residents permanent; GEN1 minors add
    /// survival-promoted old objects. A tenured object is black in a minor
    /// but traced and swept by every full collection unless it is permanent.
    /// Whether a collection may skip it is
    /// [`GcHeader::black_by_generation`]'s question, never this byte's
    /// alone; the write barrier asks it directly (a tenured owner needs
    /// remembering). Byte 2, read by compiled code with byte 3 as one `u16`.
    pub tenured: bool,
    /// Remembered: this (tenured) object is already in the heap's dump
    /// remembered set (`TaggedHeap::mapped_remembered`), so a write by it has
    /// nothing left for the partition-only write barrier to record. Set ONLY
    /// by `TaggedHeap::remember_owner`: logged implies membership in a
    /// mutator's R log, the collector's R_seed, or mapped_remembered. In
    /// generational mode it is claimed atomically and reset each cycle.
    /// Never read for mapped objects (they sit in
    /// the barrier window) and always `false` for young ones. Atomic, and a
    /// byte of its own, so the mutator's store cannot race the GC thread's
    /// claim-time `tenured` read. Occupies padding too (byte 3).
    pub remembered: AtomicU8,
    /// Byte 4, reserved for P3.2 L2's `type_tag` (P3.0 §3.1); always 0.
    reserved_type_tag: u8,
    /// Byte 5: object flags ([`HeaderFlags`], P3.0 §3.1's `flags` byte;
    /// P3.2 L2 adds its layout flags here). Written only before the object
    /// is published.
    pub flags: HeaderFlags,
    /// Byte 6: the generation byte ([`GenBits`], P3.0's `gen`). Written only at a
    /// world-stopped promotion, like `tenured`, so the GC thread reads it
    /// without a race.
    pub generation: GenBits,
    /// Byte 7: a sticky collection-read observation, independent of all GC
    /// marks and remembered state. Mutators publish observations with Release
    /// and compiled writers query with Acquire. It remains set while this
    /// object lives; destruction/reinitialization clears it before reuse.
    /// Shared marks do not make the existing mutator-local certificates
    /// coherent with another mutator's concurrent collection mutations.
    ///
    /// The shared byte is a WRITE route: cross-crate test access goes through
    /// `test_support::authority::collection_observed_byte_for_test` (AUTHORITY
    /// row), never a widened field (LEAD 12:3xZ/14:0xZ).
    pub(crate) collection_observed: AtomicU8,
    /// Intrusive linked list of all GC-managed objects (for sweep).
    pub next: *mut GcHeader,
}

/// The flags byte of a [`GcHeader`] (byte 5; P3.0 §3.1).
///
/// - bit 0 `boxed`: a residual `Box` veclike this heap linked
///   (`TaggedHeap::link_veclike`): on no block or page, owned through the
///   heap's `non_cons_object_addrs`. Set once, before publication, and gone
///   with the object. It lets a marker that holds a LIVE object answer
///   "owned boxed object" from the header instead of the addr-set probe; the
///   ownership oracles for arbitrary addresses still ask the set, which is
///   exact even for a dangling one.
/// - bit 1 `image_resident`: the pdump loader reconstructed this heap object
///   from a dump-image row (`TaggedHeap::note_image_object`). The first
///   partition cycle is the only reader: an image resident becomes
///   `permanent`, exactly like the mapped image; every other runtime survivor
///   becomes ordinary tenured old. Mapped image objects never need it (their
///   residency is the mapped side tables), and generated code never reads the
///   byte.
///
/// The pdump image writes this byte as 0; mapped and static headers never
/// have `boxed`.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HeaderFlags(u8);

impl HeaderFlags {
    const BOXED: u8 = 1 << 0;
    const IMAGE_RESIDENT: u8 = 1 << 1;

    /// No flags.
    pub const NONE: Self = Self(0);

    /// Is the object a boxed object linked by its heap?
    #[inline(always)]
    pub fn boxed(self) -> bool {
        self.0 & Self::BOXED != 0
    }

    /// These flags with `boxed` set.
    #[inline]
    pub(crate) fn with_boxed(self) -> Self {
        Self(self.0 | Self::BOXED)
    }

    /// Was this heap object reconstructed from a dump-image row by the pdump
    /// loader? Set once, before the object is published.
    #[inline(always)]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn image_resident(self) -> bool {
        self.0 & Self::IMAGE_RESIDENT != 0
    }

    /// These flags with `image_resident` set.
    #[inline]
    pub(crate) fn with_image_resident(self) -> Self {
        Self(self.0 | Self::IMAGE_RESIDENT)
    }
}

/// A cycle's mark parity: the value a mark byte holds when its object is
/// marked in that cycle ([`GcHeader::marked`]). The heap alternates
/// `One ↔ Two` at every collection start; `0` (neither) is unmarked under
/// both.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, IntoPrimitive)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) enum MarkParity {
    One = 1,
    Two = 2,
}

impl MarkParity {
    /// The next cycle's parity.
    #[inline(always)]
    pub fn flip(self) -> Self {
        match self {
            MarkParity::One => MarkParity::Two,
            MarkParity::Two => MarkParity::One,
        }
    }

    /// The mark byte this parity stores.
    #[inline(always)]
    pub fn byte(self) -> u8 {
        self as u8
    }
}

/// The mark byte of an object marked in no cycle: white under both
/// parities.
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) const UNMARKED_AT_REST: u8 = 0;

/// The generation byte of a [`GcHeader`] (byte 6; P3.0 §3.1, P3.1 §3.2).
///
/// - bit 0 `permanent`: an image resident. Reserved for objects that came
///   from the mapped dump image or that the pdump loader reconstructed from a
///   dump-image row (the loader-stamped [`HeaderFlags::image_resident`] bit).
///   The first partition cycle's promotion (`promote_and_blacken_world_stopped`) makes
///   exactly those permanent, and a [`ImageResident`] proof is required:
///   never traced, never swept, not even by a major. Implies `tenured`.
///   Runtime survivors of that same cycle are only tenured, never permanent.
/// - bit 1: reserved for the age bit of P3.1 C3.3 (age-2 promotion).
///
/// The pdump image writes this byte as 0 and it is never read for mapped
/// objects.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GenBits(u8);

impl GenBits {
    const PERMANENT: u8 = 1 << 0;

    /// No generation bits: a young (or old, not permanent) object.
    pub const NONE: Self = Self(0);

    /// Is the object a permanent image resident?
    #[inline(always)]
    pub fn permanent(self) -> bool {
        self.0 & Self::PERMANENT != 0
    }

    /// These bits with `permanent` set. Private to [`GcHeader::make_permanent`],
    /// which requires an [`ImageResident`] proof, so no runtime promotion path
    /// can reach it.
    #[inline]
    fn with_permanent(self) -> Self {
        Self(self.0 | Self::PERMANENT)
    }
}

/// Proof that a heap object was reconstructed from a dump-image row.
///
/// Minted only from the loader-stamped [`HeaderFlags::image_resident`] bit, and
/// the only argument [`GcHeader::make_permanent`] accepts. GC promotion code
/// cannot obtain one for a runtime allocation, so the permanent generation
/// stays reserved for the dump image.
#[derive(Clone, Copy, Debug)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) struct ImageResident(());

impl ImageResident {
    /// Minted only for a header the pdump loader stamped as an image row.
    #[inline]
    pub(super) fn from_image_row(header: &GcHeader) -> Option<Self> {
        header.flags.image_resident().then_some(Self(()))
    }

    /// Test-only capability for fixtures that need an immortal object.
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    #[inline]
    pub(crate) fn for_test() -> Self {
        Self(())
    }
}

/// Which generations a collection traces and sweeps (P3.1 §3.1, §3.5): the
/// argument of THE generation predicate, [`GcHeader::black_by_generation`].
///
/// Legacy cycles and generational minors use [`CollectionScope::Young`]:
/// tenured objects are black. Generational majors use [`CollectionScope::Full`]
/// to trace and reclaim ordinary old objects while permanents stay black.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) enum CollectionScope {
    /// Old and permanent objects are black: legacy cycles and minors.
    Young,
    /// Only permanent objects are black: a major.
    Full,
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RememberedState {
    Unlogged = 0,
    Logged = 1,
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CollectionObservedState {
    Unobserved = 0,
    /// Bit 0: sticky `collection_reads` observation (paired with
    /// `observation_radix` noncons metadata). Compiled string/vector stores
    /// test the whole byte for zero; bit 1 is never set on strings or vectors.
    Observed = 1 << 0,
    /// Bit 1: sticky mark on `BoolVectorObj` / `SubCharTableObj` visited by a
    /// table-level category scan (`char_table_category_bit_runs`). Mutations
    /// to marked objects bump the owning World's `category_watched_tick`.
    CategoryWatched = 1 << 1,
}

// The header byte map (P3.0 §3.1; owner P3.1 C2.1/C2.2). P3.2 fills the
// reserved bytes; compiled code bakes byte 2 (`GC_HEADER_TENURED_OFFSET`,
// with byte 3 as one `u16`).
const _: () = assert!(std::mem::offset_of!(GcHeader, marked) == 0);
const _: () = assert!(std::mem::offset_of!(GcHeader, kind) == 1);
const _: () = assert!(std::mem::offset_of!(GcHeader, tenured) == 2);
const _: () = assert!(std::mem::offset_of!(GcHeader, remembered) == 3);
const _: () = assert!(std::mem::offset_of!(GcHeader, reserved_type_tag) == 4);
const _: () = assert!(std::mem::offset_of!(GcHeader, flags) == 5);
const _: () = assert!(std::mem::offset_of!(GcHeader, generation) == 6);
const _: () = assert!(std::mem::offset_of!(GcHeader, collection_observed) == 7);
const _: () = assert!(std::mem::offset_of!(GcHeader, next) == 8);

/// `tenured` and `remembered` are adjacent bytes: compiled code tests both
/// with one 16-bit load (see [`GcHeader::NEEDS_REMEMBERING_U16`]).
#[cfg_attr(not(feature = "jit"), allow(dead_code))]
#[doc(hidden)]
pub const GC_HEADER_TENURED_OFFSET: usize = std::mem::offset_of!(GcHeader, tenured);
/// The sticky collection observation byte used by compiled string stores.
#[cfg_attr(not(feature = "jit"), allow(dead_code))]
#[doc(hidden)]
pub const GC_HEADER_COLLECTION_OBSERVED_OFFSET: usize =
    std::mem::offset_of!(GcHeader, collection_observed);
const _: () = assert!(std::mem::offset_of!(GcHeader, remembered) == GC_HEADER_TENURED_OFFSET + 1);
const _: () = assert!(std::mem::size_of::<GcHeader>() == 16);

impl GcHeader {
    /// Collector list link. Read only under collector exclusion; the old
    /// generation list uses this accessor so future list representation changes
    /// do not leak through its users.
    #[inline]
    pub(crate) fn gc_link(&self) -> *mut GcHeader {
        self.next
    }

    /// Set a collector list link with every mutator stopped and the collector
    /// joined. Mutators never change links on the ordinary old list.
    #[inline]
    pub(crate) fn set_gc_link_world_stopped(&mut self, next: *mut GcHeader) {
        self.next = next;
    }
    pub fn new(kind: HeapObjectKind) -> Self {
        Self {
            // Unmarked at rest: white under both parities. Heap allocation
            // paths overwrite this at the link seams (born-at-parity); this
            // default is what mapped/static headers keep.
            marked: AtomicU8::new(UNMARKED_AT_REST),
            kind,
            tenured: false,
            remembered: AtomicU8::new(RememberedState::Unlogged as u8),
            reserved_type_tag: 0,
            flags: HeaderFlags::NONE,
            generation: GenBits::NONE,
            collection_observed: AtomicU8::new(CollectionObservedState::Unobserved as u8),
            next: std::ptr::null_mut(),
        }
    }

    /// Publish this object's sticky observation before recording its read.
    ///
    /// The only cross-crate route is the
    /// `test_support::authority::mark_collection_observed` fence (AUTHORITY
    /// row 2); production visibility stays `pub(crate)` with no A-prime.
    #[inline]
    pub(crate) fn mark_collection_observed(&self) -> bool {
        if self.collection_observed() {
            return false;
        }
        (self
            .collection_observed
            .fetch_or(CollectionObservedState::Observed as u8, Ordering::Release)
            & CollectionObservedState::Observed as u8)
            == 0
    }

    #[inline]
    #[doc(hidden)]
    pub fn collection_observed(&self) -> bool {
        (self.collection_observed.load(Ordering::Acquire) & CollectionObservedState::Observed as u8)
            != 0
    }

    /// Sticky-mark a `BoolVectorObj` or `SubCharTableObj` that was visited by
    /// a table-level category scan (`char_table_category_bit_runs`).
    #[inline]
    pub(crate) fn mark_category_watched(&self) {
        if !self.is_category_watched() {
            self.collection_observed.fetch_or(
                CollectionObservedState::CategoryWatched as u8,
                Ordering::Release,
            );
        }
    }

    /// Whether this `BoolVectorObj` or `SubCharTableObj` was read by a
    /// table-level category scan and therefore must bump the owning World's
    /// `category_watched_tick` on mutation.
    ///
    /// Uses `Ordering::Relaxed`: mutations and layout scans are serialized by
    /// the World Baton on the same logical owner, and the sticky bit is only
    /// ever cleared on dead objects during GC reclamation.
    #[inline]
    pub(crate) fn is_category_watched(&self) -> bool {
        (self.collection_observed.load(Ordering::Relaxed)
            & CollectionObservedState::CategoryWatched as u8)
            != 0
    }

    /// Clear a dying object's mark under collector/mutator exclusion. No
    /// observation or collection write to this object may still be in flight.
    ///
    /// The clear is a WRITE: cross-crate test clears go through
    /// `test_support::authority::clear_collection_observed_for_test`
    /// (AUTHORITY row); the method itself stays pub(crate) with no A-prime.
    #[inline]
    pub(crate) fn clear_collection_observed(&self) {
        let cleared = self.collection_observed()
            && crate::tagged::gc::clear_noncons_collection_observed_metadata(
                self as *const Self as usize,
            );
        self.collection_observed
            .store(CollectionObservedState::Unobserved as u8, Ordering::Release);
        if cleared {
            // Clear both representations before publishing reclamation to
            // cold ledgers and clearing the collecting mutator's recent reads,
            // before freeing/reuse.
            crate::tagged::gc::advance_collection_observation_epoch();
        }
    }

    /// A header of `kind` born marked at `parity`.
    #[inline]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn new_marked(kind: HeapObjectKind, parity: MarkParity) -> Self {
        let header = Self::new(kind);
        header.marked.store(parity.byte(), Ordering::Relaxed);
        header
    }

    /// THE generation predicate (P3.1 C2.1): is this object black by its
    /// generation in a collection of `scope` — never traced, never swept, and
    /// its mark never interpreted? Every mark, sweep, verifier, finalizer,
    /// marker and claim reader that short-circuits on a generation asks this,
    /// BEFORE interpreting the mark (a tenured object's mark is frozen).
    /// Permanent implies tenured, so under [`CollectionScope::Young`] this is
    /// exactly the `tenured` byte.
    #[inline(always)]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn black_by_generation(&self, scope: CollectionScope) -> bool {
        match scope {
            CollectionScope::Young => self.tenured,
            CollectionScope::Full => self.generation.permanent(),
        }
    }

    /// Promote to the permanent generation (world stopped): tenured and
    /// permanent. Only an [`ImageResident`] proof may do so; runtime promotion
    /// uses [`GcHeader::promote_to_old_generation`].
    #[inline]
    pub(crate) fn make_permanent(&mut self, _resident: &ImageResident) {
        self.tenured = true;
        self.generation = self.generation.with_permanent();
    }

    /// Promote a runtime survivor to the ordinary-old (tenured) generation
    /// (world stopped): traced by every full collection, swept, and freed when
    /// dead. Never sets the permanent bit.
    #[inline]
    pub(crate) fn promote_to_old_generation(&mut self) {
        self.tenured = true;
    }

    /// The `(tenured, remembered)` byte pair of a header whose owner still
    /// needs the write barrier outside its window — tenured, not yet
    /// remembered — read as one native-endian `u16`.
    #[cfg_attr(not(feature = "jit"), allow(dead_code))]
    #[doc(hidden)]
    pub const NEEDS_REMEMBERING_U16: u16 = u16::from_ne_bytes([1, 0]);

    /// Whether a write by the (non-cons, outside-the-window) owner whose
    /// header is at `header` must reach the heap: it is tenured and the
    /// remembered set has not recorded it yet.
    ///
    /// # Safety
    ///
    /// `header` must point at a live `GcHeader`.
    #[inline(always)]
    pub(crate) unsafe fn needs_remembering(header: *const GcHeader) -> bool {
        unsafe { (*header).tenured && !(*header).is_remembered() }
    }

    #[inline]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn is_remembered(&self) -> bool {
        self.remembered.load(Ordering::Relaxed) == RememberedState::Logged as u8
    }

    /// Claim logging responsibility once across mutators. This flag does
    /// not publish a log: the future stop-all handshake must wait for every
    /// in-flight barrier to append before draining the mutators' logs.
    #[inline]
    pub(crate) fn claim_remembered(&self) -> bool {
        self.remembered
            .compare_exchange(
                RememberedState::Unlogged as u8,
                RememberedState::Logged as u8,
                Ordering::Relaxed,
                Ordering::Relaxed,
            )
            .is_ok()
    }

    /// Read the RAW mark byte (relaxed). Only meaningful compared against
    /// the owning heap's parity — use `is_marked_at` unless you are
    /// asserting the raw byte itself (e.g. "never touched", or frozen).
    #[inline]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn raw_mark(&self) -> u8 {
        self.marked.load(Ordering::Relaxed)
    }

    /// Whether the raw mark byte is set at either parity (not at rest).
    #[inline]
    pub(crate) fn is_marked(&self) -> bool {
        self.raw_mark() != UNMARKED_AT_REST
    }

    /// Store the mark byte (relaxed). Call sites pass the owning heap's
    /// current parity to mark ("this cycle" black), which is also the
    /// correct born-at-parity value at the allocation link seams.
    #[inline]
    pub(crate) fn set_marked(&self, parity: MarkParity) {
        self.marked.store(parity.byte(), Ordering::Relaxed);
    }

    /// Is this young object marked for the cycle whose parity is `parity`?
    #[inline]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn is_marked_at(&self, parity: MarkParity) -> bool {
        self.marked.load(Ordering::Relaxed) == parity.byte()
    }

    /// Atomically CLAIM the mark byte for the cycle whose parity is `parity`:
    /// set it and return `true` iff this call is the one that changed it from
    /// unmarked (`!= parity`: at rest, or the other parity) → marked
    /// (`== parity`). Used by the concurrent GC
    /// thread to mark a heap object exactly once with no `&mut TaggedHeap`, the
    /// non-cons analogue of `atomic_mark_owned_cons_ptr`. `swap` is atomic, so
    /// two threads racing to claim the same object cannot both observe `true`;
    /// a lost race is benign (the object ends up `== parity` either way).
    #[inline]
    pub(crate) fn mark_claim_at(&self, parity: MarkParity) -> bool {
        self.marked.swap(parity.byte(), Ordering::Relaxed) != parity.byte()
    }
}

// ---------------------------------------------------------------------------
// Typed heap objects
// ---------------------------------------------------------------------------

/// Heap-allocated string object.
#[repr(C)]
pub struct StringObj {
    pub header: GcHeader,
    pub data: crate::heap_types::LispString,
}

/// Heap-allocated float object.
#[repr(C)]
pub struct FloatObj {
    pub header: GcHeader,
    pub value: f64,
}

/// Byte offset of [`FloatObj::value`] from the object pointer.
///
/// `pub(crate)` so the JIT lowering unboxes a float against the SAME layout
/// the runtime boxes it with, rather than hardcoding a header size that a
/// change to [`GcHeader`] would silently invalidate.
#[doc(hidden)]
pub const FLOAT_VALUE_OFFSET: i32 = std::mem::offset_of!(FloatObj, value) as i32;

// ---------------------------------------------------------------------------
// Vectorlike — catch-all for complex heap types
// ---------------------------------------------------------------------------

/// Sub-type tag for vectorlike objects.
/// Stored in the `VecLikeHeader`, distinguishes the many heap types
/// that share the GNU `Lisp_Vectorlike` pointer tag.
///
/// Discriminants mirror GNU's `enum pvec_type` for every runtime object that
/// has a GNU counterpart.  Neomacs-only transitional tags live after
/// `PVEC_FONT`; those are explicit compatibility debt, not GNU semantics.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, IntoPrimitive, TryFromPrimitive)]
pub enum VecLikeType {
    Vector = 0,
    /// Arbitrary-precision integer (GNU `PVEC_BIGNUM`).
    Bignum = 2,
    Marker = 3,
    Overlay = 4,
    /// Finalizer object (GNU `PVEC_FINALIZER`).
    Finalizer = 5,
    /// Symbol with source position (GNU `PVEC_SYMBOL_WITH_POS`).
    SymbolWithPos = 6,
    /// User pointer for dynamic module API (GNU `PVEC_USER_PTR`).
    UserPtr = 8,
    /// Asynchronous subprocess / network / pipe / serial connection
    /// (GNU `PVEC_PROCESS`).
    Process = 9,
    Frame = 10,
    Window = 11,
    /// Packed bool-vector (GNU `PVEC_BOOL_VECTOR`): [`BoolVectorObj`].
    BoolVector = 12,
    Buffer = 13,
    HashTable = 14,
    /// Obarray object (GNU `PVEC_OBARRAY`).
    Obarray = 15,
    /// Display terminal object (GNU `PVEC_TERMINAL`).
    Terminal = 16,
    /// Saved window configuration (GNU `PVEC_WINDOW_CONFIGURATION`). Stored with
    /// the same `{header, data}` layout as a record, but a distinct type tag so
    /// it is opaque to the vector/array/sequence predicates (as in GNU).
    WindowConfiguration = 17,
    /// Built-in function (like GNU's PVEC_SUBR).
    Subr = 18,
    /// Embedded widget model object (GNU `PVEC_XWIDGET`).
    Xwidget = 20,
    /// Embedded widget view object (GNU `PVEC_XWIDGET_VIEW`).
    XwidgetView = 21,
    /// Lisp thread object (GNU `PVEC_THREAD`).
    Thread = 22,
    /// Mutex object (GNU `PVEC_MUTEX`).
    Mutex = 23,
    /// Condition-variable object (GNU `PVEC_CONDVAR`).
    CondVar = 24,
    /// Dynamic module function (GNU `PVEC_MODULE_FUNCTION`).
    ModuleFunction = 25,
    /// A native tree-sitter parser (GNU `PVEC_TS_PARSER`). Its private slots
    /// use `RecordObj` storage, with a distinct, Lisp-unforgeable type tag.
    TsParser = 27,
    /// A native tree-sitter node (GNU `PVEC_TS_NODE`). Its private slots use
    /// `RecordObj` storage, with a distinct, Lisp-unforgeable type tag.
    TsNode = 28,
    /// A compiled tree-sitter query (GNU `PVEC_TS_COMPILED_QUERY`). Its private
    /// slots use `RecordObj` storage, with a distinct, Lisp-unforgeable type tag.
    TsCompiledQuery = 29,
    /// SQLite database or statement object (like GNU's PVEC_SQLITE).
    Sqlite = 30,
    /// Lisp closures are GNU `PVEC_CLOSURE`.
    Lambda = 31,
    /// Character table (like GNU's PVEC_CHAR_TABLE).
    CharTable = 32,
    /// Internal sub character table (like GNU's PVEC_SUB_CHAR_TABLE).
    SubCharTable = 33,
    Record = 34,
    /// Opened font object (GNU `PVEC_FONT`). Font specs use `FontSpec` below;
    /// font entities remain tagged vectors until migrated.
    Font = 35,
    Macro = 36,
    ByteCode = 37,
    Timer = 38,
    /// GC-managed shader-surface handle (NeoMacs-only; no GNU counterpart).
    /// Wraps a host-allocated surface id from `neomacs-surface-create`; the
    /// sweep queues the id for a best-effort
    /// `DisplayHost::destroy_shader_surface` when the handle dies.
    SurfaceHandle = 39,
    /// GC-managed video-session handle (NeoMacs-only; no GNU counterpart).
    /// The stable [`VideoId`] names a session across native decoder recovery;
    /// it is deliberately a different identity domain from glyph ids.
    VideoHandle = 40,
    /// Opaque `font-spec` pseudovector (GNU `PVEC_FONT` of length
    /// `FONT_SPEC_MAX = 13`). Uses `RecordObj` fixed 13-slot storage with an
    /// unforgeable type tag so `vectorp`, `recordp`, `arrayp`, and `sequencep`
    /// are all `nil` while `equal`/`sxhash-equal` compare all 13 slots.
    FontSpec = 41,
    /// Opaque `font-entity` pseudovector (GNU `PVEC_FONT` of length
    /// `FONT_ENTITY_MAX = 14`). Uses `FontEntityObj` with 14 fixed GNU slots
    /// (`0..=11` spec properties, `12` extra alist, `13` opened-font cache)
    /// plus typed host identity metadata kept out of Lisp property space.
    FontEntity = 42,
}

impl VecLikeType {}

/// Complete GNU `enum pvec_type` domain (`src/lisp.h`). This records all
/// public GNU pseudovector tag codes even when Neomacs does not yet allocate
/// a corresponding runtime object.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, IntoPrimitive, TryFromPrimitive)]
pub(crate) enum GnuPvecType {
    NormalVector = 0,
    Free = 1,
    Bignum = 2,
    Marker = 3,
    Overlay = 4,
    Finalizer = 5,
    SymbolWithPos = 6,
    MiscPtr = 7,
    UserPtr = 8,
    Process = 9,
    Frame = 10,
    Window = 11,
    BoolVector = 12,
    Buffer = 13,
    HashTable = 14,
    Obarray = 15,
    Terminal = 16,
    WindowConfiguration = 17,
    Subr = 18,
    Other = 19,
    Xwidget = 20,
    XwidgetView = 21,
    Thread = 22,
    Mutex = 23,
    Condvar = 24,
    ModuleFunction = 25,
    NativeCompUnit = 26,
    TsParser = 27,
    TsNode = 28,
    TsCompiledQuery = 29,
    Sqlite = 30,
    Closure = 31,
    CharTable = 32,
    SubCharTable = 33,
    Record = 34,
    Font = 35,
}

impl GnuPvecType {}

use std::sync::OnceLock;

/// Slot storage for vectorlike objects that can either be ordinary Rust-owned
/// storage or a borrowed slice in a mapped pdump image.
pub struct LispValueVec {
    storage: LispValueVecStorage,
}

/// Byte storage that may alias the mapped dump image — the byte twin of
/// [`LispValueVec`]. Both kinds are read-only; every consumer of the
/// wrapped bytes reads through `as_slice`.
pub struct LispByteVec {
    storage: LispByteVecStorage,
}

enum LispByteVecStorage {
    /// Immutable bytes on the Rust heap, SHARED by clones: every
    /// `make-closure` instance of a prototype holds the prototype's
    /// bytecode string, so a clone is a reference-count increment, not a
    /// copy (212K instances per elb-bytecomp row).
    Owned(std::sync::Arc<[u8]>),
    Mapped {
        ptr: *const u8,
        len: usize,
    },
}

// Mapped bytes are read-only through shared references, same contract as
// `LispValueVecStorage`.
unsafe impl Send for LispByteVecStorage {}
unsafe impl Sync for LispByteVecStorage {}

impl LispByteVec {
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn owned_storage_ref_count_for_test(&self) -> Option<usize> {
        match &self.storage {
            LispByteVecStorage::Owned(bytes) => Some(std::sync::Arc::strong_count(bytes)),
            LispByteVecStorage::Mapped { .. } => None,
        }
    }

    pub fn owned(bytes: Vec<u8>) -> Self {
        Self {
            storage: LispByteVecStorage::Owned(bytes.into()),
        }
    }

    /// Owned storage holding a copy of `bytes` — one allocation, where
    /// [`Self::owned`] of a fresh `Vec` would copy twice.
    pub fn copy_from_slice(bytes: &[u8]) -> Self {
        Self {
            storage: LispByteVecStorage::Owned(bytes.into()),
        }
    }

    /// Wrap a byte range that lives in a mapped image.
    ///
    /// # Safety
    ///
    /// `ptr..ptr+len` must stay valid and immutable for the
    /// process lifetime (the mapped dump image satisfies this).
    pub unsafe fn mapped(ptr: *const u8, len: usize) -> Self {
        Self {
            storage: LispByteVecStorage::Mapped { ptr, len },
        }
    }

    pub fn as_slice(&self) -> &[u8] {
        match &self.storage {
            LispByteVecStorage::Owned(bytes) => bytes,
            LispByteVecStorage::Mapped { ptr, len } => unsafe {
                std::slice::from_raw_parts(*ptr, *len)
            },
        }
    }

    pub fn len(&self) -> usize {
        self.as_slice().len()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.as_slice().is_empty()
    }

    /// Bytes owned on the Rust heap (0 for mapped storage) — GC size
    /// accounting. Every holder of shared owned bytes reports their full
    /// length, as it did when each clone was a private copy, so sharing
    /// does not move GC pacing.
    pub(crate) fn owned_bytes(&self) -> usize {
        match &self.storage {
            LispByteVecStorage::Owned(bytes) => bytes.len(),
            LispByteVecStorage::Mapped { .. } => 0,
        }
    }

    /// Whether `self` and `other` read the same owned allocation (tests).
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn shares_storage_with(&self, other: &Self) -> bool {
        match (&self.storage, &other.storage) {
            (LispByteVecStorage::Owned(a), LispByteVecStorage::Owned(b)) => {
                std::sync::Arc::ptr_eq(a, b)
            }
            _ => false,
        }
    }
}

impl std::ops::Deref for LispByteVec {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        self.as_slice()
    }
}

impl Clone for LispByteVec {
    #[inline]
    fn clone(&self) -> Self {
        match &self.storage {
            LispByteVecStorage::Owned(bytes) => Self {
                storage: LispByteVecStorage::Owned(std::sync::Arc::clone(bytes)),
            },
            LispByteVecStorage::Mapped { ptr, len } => Self {
                storage: LispByteVecStorage::Mapped {
                    ptr: *ptr,
                    len: *len,
                },
            },
        }
    }
}

impl std::fmt::Debug for LispByteVec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.as_slice().fmt(f)
    }
}

pub use super::slice_view::{LispValueSlice, LispValueSliceIter};

enum LispValueVecStorage {
    Owned(Vec<AtomicTaggedValue>),
    Mapped {
        ptr: *const AtomicTaggedValue,
        len: usize,
    },
}

// Vector payloads hold Lisp values, so they stay on their mutator thread like
// the values themselves; the collector reads them only through typed scan
// snapshots. Mapped slots are read-only through shared references, and
// mutation paths use `ensure_owned` before exposing `&mut Vec<TaggedValue>`.
static_assertions::assert_not_impl_any!(LispValueVecStorage: Send, Sync);

impl std::fmt::Debug for LispValueVec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.as_value_slice().fmt(f)
    }
}

impl LispValueVec {
    pub fn owned(items: Vec<TaggedValue>) -> Self {
        Self {
            storage: LispValueVecStorage::Owned(value_vec::into_cells(items)),
        }
    }

    /// Build slot storage whose contents live in a mapped pdump image.
    ///
    /// # Safety
    /// `ptr..ptr+len` must remain mapped and immutable for the lifetime of the
    /// returned storage unless a mutation first copies the slots into owned
    /// storage, and `ptr` must carry provenance compatible with shared
    /// [`AtomicTaggedValue`] reads (for example a private `PROT_READ | PROT_WRITE`
    /// pdump mapping or an `[AtomicTaggedValue]` backing, never a `SharedReadOnly`
    /// `&[TaggedValue]` borrow).
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) unsafe fn mapped(ptr: *const AtomicTaggedValue, len: usize) -> Self {
        Self {
            storage: LispValueVecStorage::Mapped { ptr, len },
        }
    }

    /// Build mapped slot storage from a pdump image byte pointer.
    ///
    /// Exists for `neovm-eval`'s pdump loader so [`AtomicTaggedValue`] stays
    /// crate-private (outside `test-support`).
    ///
    /// # Safety
    /// `ptr` must be aligned to `align_of::<AtomicTaggedValue>()` and address
    /// `len` initialized `TaggedValue` words inside a private
    /// `PROT_READ | PROT_WRITE` pdump mapping (carrying shared-read-write
    /// provenance, never a `SharedReadOnly` `&[TaggedValue]` borrow) that
    /// remains mapped and immutable for the lifetime of the returned storage.
    #[doc(hidden)]
    pub unsafe fn mapped_from_pdump_bytes(ptr: *const u8, len: usize) -> Self {
        if len > 0 {
            assert!(
                !ptr.is_null(),
                "pdump mapped slot pointer must be non-null for non-empty span"
            );
            assert_eq!(
                ptr.align_offset(std::mem::align_of::<AtomicTaggedValue>()),
                0,
                "pdump mapped slot pointer must be aligned to AtomicTaggedValue"
            );
        }
        // SAFETY: caller upholds initialization, lifetime, and
        // `PROT_READ | PROT_WRITE` pdump provenance for `len` atomic words, and
        // non-null + alignment were asserted above for `len > 0`.
        unsafe { Self::mapped(ptr.cast::<AtomicTaggedValue>(), len) }
    }

    /// Byte offsets, within a `LispValueVec`, of the element pointer and the
    /// length — when an owned and a mapped vector keep both at the same
    /// offsets, which compiled code then reads directly (`None` otherwise:
    /// the storage enum's layout is the compiler's choice, so it is measured
    /// here rather than assumed).
    #[doc(hidden)]
    pub fn jit_slice_offsets() -> Option<(usize, usize)> {
        static OFFSETS: std::sync::OnceLock<Option<(usize, usize)>> = std::sync::OnceLock::new();
        *OFFSETS.get_or_init(|| {
            const WORD: usize = std::mem::size_of::<usize>();
            let words = std::mem::size_of::<LispValueVec>() / WORD;
            let read = |v: &LispValueVec| -> Vec<usize> {
                let base = v as *const LispValueVec as *const usize;
                // SAFETY: reads `words` whole words inside the value.
                (0..words)
                    .map(|i| unsafe { base.add(i).read_unaligned() })
                    .collect()
            };
            let find = |words: &[usize], want: usize| -> Option<usize> {
                let mut hits = words.iter().enumerate().filter(|&(_, &w)| w == want);
                let (i, _) = hits.next()?;
                hits.next().is_none().then_some(i * WORD)
            };
            let mut items = Vec::with_capacity(7);
            items.extend([TaggedValue::NIL; 3]);
            let owned = LispValueVec::owned(items);
            let owned_words = read(&owned);
            let owned_ptr = find(&owned_words, owned.as_slice().as_ptr() as usize)?;
            let owned_len = find(&owned_words, 3)?;
            let backing = [const { AtomicTaggedValue::new(TaggedValue::T) }; 5];
            // SAFETY: `backing` outlives `mapped`, which is never mutated.
            let mapped = unsafe { LispValueVec::mapped(backing.as_ptr(), 5) };
            let mapped_words = read(&mapped);
            let mapped_ptr = find(&mapped_words, backing.as_ptr() as usize)?;
            let mapped_len = find(&mapped_words, 5)?;
            (owned_ptr == mapped_ptr && owned_len == mapped_len).then_some((owned_ptr, owned_len))
        })
    }

    /// Where, within a `LispValueVec`, compiled code can tell mapped
    /// storage from owned: `(byte offset, word)` such that every `Mapped`
    /// value holds `word` at that offset and no `Owned` value does — the
    /// storage enum's niche discriminant. `None` when no single word
    /// separates them. The enum's layout is the compiler's choice, so it is
    /// measured here rather than assumed: owned storage of several
    /// capacities (empty, exact, spare) against mapped storage of two
    /// different pointers and lengths.
    #[cfg_attr(not(feature = "jit"), allow(dead_code))]
    #[doc(hidden)]
    pub fn jit_owned_probe() -> Option<(usize, usize)> {
        static PROBE: std::sync::OnceLock<Option<(usize, usize)>> = std::sync::OnceLock::new();
        *PROBE.get_or_init(|| {
            const WORD: usize = std::mem::size_of::<usize>();
            let words = std::mem::size_of::<LispValueVec>() / WORD;
            let read = |v: &LispValueVec| -> Vec<usize> {
                let base = v as *const LispValueVec as *const usize;
                // SAFETY: reads `words` whole words inside the value.
                (0..words)
                    .map(|i| unsafe { base.add(i).read_unaligned() })
                    .collect()
            };
            let mut spare = Vec::with_capacity(1000);
            spare.extend([TaggedValue::T; 7]);
            let owned = [
                LispValueVec::owned(Vec::new()),
                LispValueVec::owned(vec![TaggedValue::NIL; 3]),
                LispValueVec::owned(spare),
            ];
            let backing_a = [const { AtomicTaggedValue::new(TaggedValue::T) }; 5];
            let backing_b = [const { AtomicTaggedValue::new(TaggedValue::NIL) }; 2];
            // SAFETY: both backings outlive their views, never mutated.
            let mapped = unsafe {
                [
                    LispValueVec::mapped(backing_a.as_ptr(), 5),
                    LispValueVec::mapped(backing_b.as_ptr(), 2),
                ]
            };
            let owned_words: Vec<Vec<usize>> = owned.iter().map(read).collect();
            let mapped_words: Vec<Vec<usize>> = mapped.iter().map(read).collect();
            let mut hits = (0..words).filter_map(|i| {
                let word = mapped_words[0][i];
                (mapped_words.iter().all(|w| w[i] == word)
                    && owned_words.iter().all(|w| w[i] != word))
                .then_some((i * WORD, word))
            });
            let hit = hits.next()?;
            hits.next().is_none().then_some(hit)
        })
    }

    /// Borrow these slots as an atomic-read [`LispValueSlice`].
    ///
    /// Preserves the `AtomicTaggedValue` cell provenance for both owned and
    /// mapped backings without casting through `&[TaggedValue]`.
    #[inline(always)]
    pub(crate) fn as_value_slice(&self) -> &LispValueSlice {
        match self.storage {
            LispValueVecStorage::Owned(ref items) => {
                LispValueSlice::from_atomic_slice(items.as_slice())
            }
            LispValueVecStorage::Mapped { ptr, len } => {
                if len == 0 {
                    LispValueSlice::empty()
                } else {
                    // SAFETY: `LispValueVec::mapped`'s contract guarantees
                    // `ptr..ptr+len` is valid for shared `AtomicTaggedValue`
                    // reads for `&self`.
                    unsafe { LispValueSlice::from_raw_atomic_parts(ptr, len) }
                }
            }
        }
    }

    pub fn as_slice(&self) -> &[TaggedValue] {
        match self.storage {
            LispValueVecStorage::Owned(ref items) => {
                // SAFETY: cells have the same word layout. This owner-only
                // read view never supplies the concurrent marker's provenance.
                unsafe {
                    &*(items.as_slice() as *const [AtomicTaggedValue] as *const [TaggedValue])
                }
            }
            LispValueVecStorage::Mapped { ptr, len } => {
                if len == 0 {
                    &[]
                } else {
                    // SAFETY: mapped slots are immutable for `&self` and
                    // `AtomicTaggedValue` is `#[repr(transparent)]` over
                    // `TaggedValue`.
                    unsafe { std::slice::from_raw_parts(ptr.cast::<TaggedValue>(), len) }
                }
            }
        }
    }

    /// Exclusive bulk mutation of an uncaptured backing. The barriered bulk
    /// seams retire captured allocations before creating this in-place view.
    #[inline]
    pub fn ensure_owned(&mut self) -> OwnedValueVec<'_> {
        OwnedValueVec::new(self.owned_cells())
    }

    /// Replace the entire backing with a fresh owned allocation in place.
    #[inline]
    pub fn replace_owned(&mut self, items: Vec<TaggedValue>) {
        self.storage = LispValueVecStorage::Owned(value_vec::into_cells(items));
    }

    /// Promote immutable mapped words without borrowing any owned slot uniquely
    /// or materializing `&[TaggedValue]` over mapped `AtomicTaggedValue` slots.
    #[inline]
    fn owned_cells(&mut self) -> &mut Vec<AtomicTaggedValue> {
        match self.storage {
            LispValueVecStorage::Owned(ref mut items) => items,
            LispValueVecStorage::Mapped { .. } => {
                let items = value_vec::into_cells(self.as_value_slice().to_vec());
                self.storage = LispValueVecStorage::Owned(items);
                self.owned_cells()
            }
        }
    }

    pub(crate) fn owned_capacity(&self) -> usize {
        match self.storage {
            LispValueVecStorage::Owned(ref items) => items.capacity(),
            LispValueVecStorage::Mapped { .. } => 0,
        }
    }

    /// Atomic (acquire) load of element `i`, for GC tracing that may run on a
    /// concurrent collector thread while the mutator stores via `store_atomic`
    /// (see the publication-ordering contract on [`load_value_atomic`]).
    /// Returns None for an out-of-bounds index.
    #[inline]
    pub fn load_atomic(&self, i: usize) -> Option<TaggedValue> {
        match &self.storage {
            LispValueVecStorage::Owned(items) => items.get(i).map(AtomicTaggedValue::load_atomic),
            // Mapped image words are immutable, never published in place; read
            // via `as_value_slice` so no `&[TaggedValue]` view is formed.
            LispValueVecStorage::Mapped { .. } => self.as_value_slice().get(i),
        }
    }

    /// Release-publish an existing slot through its actual cell.
    ///
    /// On an `Owned` backing, writes in place through `AtomicTaggedValue`
    /// without forming `&mut Vec<AtomicTaggedValue>`, so any live
    /// `&LispValueSlice` observes the update. On a `Mapped` backing, promotion
    /// allocates a fresh `Owned` `Vec<AtomicTaggedValue>` without mutating the
    /// mapped image, so any previously borrowed `&LispValueSlice` remains a
    /// sound, immutable snapshot of the pre-promotion mapped slots.
    /// Returns false for an out-of-bounds index.
    #[inline]
    pub fn store_atomic(&mut self, i: usize, value: TaggedValue) -> bool {
        if let LispValueVecStorage::Owned(ref items) = self.storage {
            let Some(slot) = items.get(i) else {
                return false;
            };
            slot.store_atomic(value);
            return true;
        }
        let Some(slot) = self.owned_cells().get(i) else {
            return false;
        };
        slot.store_atomic(value);
        true
    }

    /// Acquire owned cells; read immutable mapped words via `as_value_slice`.
    /// Both iterators retain their actual storage's provenance.
    #[inline]
    pub(crate) fn iter_atomic(&self) -> impl Iterator<Item = TaggedValue> + '_ {
        let (owned, mapped) = match &self.storage {
            LispValueVecStorage::Owned(items) => (items.as_slice(), None),
            LispValueVecStorage::Mapped { .. } => (&[][..], Some(self.as_value_slice().iter())),
        };
        owned
            .iter()
            .map(AtomicTaggedValue::load_atomic)
            .chain(mapped.into_iter().flatten())
    }

    /// Stage 2 Tier B CONCURRENT VECTOR SCAN: capture this backing's base pointer,
    /// length, and storage kind for the start-of-cycle [`VectorScanSnapshot`].
    /// The GC reads owned cells atomically and immutable mapped words plainly.
    ///
    /// The base pointer is the backing's contiguous `TaggedValue` array — the `Vec`'s
    /// heap buffer for `Owned`, the immutable mapped span for `Mapped`. It stays
    /// valid for the whole cycle because: a `Mapped` backing addresses the immutable
    /// pdump image; an `Owned` backing is retired (kept alive to join) the instant a
    /// mutation would reallocate/replace it (clone-on-write in `with_vector_data_mut`).
    #[inline]
    pub(crate) fn scan_entry(&self) -> VectorScanEntry {
        match self.storage {
            LispValueVecStorage::Owned(ref items) => VectorScanEntry::Owned {
                base: items.as_ptr(),
                len: items.len(),
            },
            LispValueVecStorage::Mapped { ptr, len } => VectorScanEntry::Mapped {
                base: ptr.cast::<TaggedValue>(),
                len,
            },
        }
    }

    /// Stage 2 Tier B CONCURRENT VECTOR SCAN clone-on-write: whether this backing is
    /// currently `Owned`. Only `Owned` backings need cloning before a concurrent
    /// mutation (a `Mapped` backing reads the immutable dump; `ensure_owned` promotes
    /// it to a fresh `Owned` the GC's snapshot never points at, so no clone needed).
    #[inline]
    #[doc(hidden)]
    pub fn is_owned(&self) -> bool {
        matches!(self.storage, LispValueVecStorage::Owned(_))
    }

    /// Stage 2 Tier B CONCURRENT VECTOR SCAN clone-on-write: replace this `Owned`
    /// backing's `Vec` with a clone and return the ORIGINAL `Vec` so the caller can
    /// retire it (keep it alive + immutable until the GC thread joins). The GC's
    /// snapshot pointer still addresses the returned original; subsequent mutations
    /// touch the fresh clone. Mapped backings return None.
    #[inline]
    pub(crate) fn clone_owned_backing(&mut self) -> Option<Vec<AtomicTaggedValue>> {
        match self.storage {
            LispValueVecStorage::Owned(ref mut items) => {
                let clone = items.clone();
                Some(std::mem::replace(items, clone))
            }
            LispValueVecStorage::Mapped { .. } => None,
        }
    }
}

/// A captured backing retains the provenance of either actual mutable cells
/// or immutable mapped words. No plain owner read view can create an owned span.
#[derive(Debug)]
pub(crate) enum VectorScanEntry {
    Owned {
        base: *const AtomicTaggedValue,
        len: usize,
    },
    Mapped {
        base: *const TaggedValue,
        len: usize,
    },
}

impl VectorScanEntry {
    pub(crate) fn is_mapped(&self) -> bool {
        matches!(self, Self::Mapped { .. })
    }

    /// Read a captured span without rereading owner metadata.
    ///
    /// # Safety
    /// The initialized span captured at the stopped handshake is retained until
    /// marker join. Owned slots are atomically published; mapped slots are immutable.
    #[inline]
    pub(crate) unsafe fn scan_values(&self, mut visit: impl FnMut(TaggedValue)) {
        match *self {
            Self::Owned { base, len } => {
                for index in 0..len {
                    // SAFETY: the retained span addresses actual cell storage.
                    visit(unsafe { &*base.add(index) }.load_atomic());
                }
            }
            Self::Mapped { base, len } => {
                for index in 0..len {
                    // SAFETY: the retained mapped span is immutable.
                    visit(unsafe { *base.add(index) });
                }
            }
        }
    }
}

/// Start-of-cycle snapshot of every OWNED/Mapped vector backing for the Stage 2 Tier
/// B CONCURRENT VECTOR SCAN. Captured on the heap thread inside
/// `launch_concurrent_mark` (vectors are heap-side, unlike the Context-side obarray):
/// each entry holds a backing's base ptr + len + kind. The GC thread walks each
/// entry's `[0, len)` ONCE per cycle via atomic loads, feeding heap-object children
/// into the gray worklist (conses) / deferred list (non-cons) exactly like the
/// gray-drain cons branch. Mirrors [`ObarrayScanSnapshot`].
///
/// Pointer validity for the whole cycle: a `Mapped` entry addresses the immutable
/// pdump image; an `Owned` entry addresses a `Vec` buffer that the mutator's
/// clone-on-write hook (`with_vector_data_mut`) retires — keeping the original
/// pointer's buffer alive + immutable — on the owner's first bulk mutation this cycle,
/// before any realloc/replace. Vectors allocated mid-cycle are absent (allocate-black).
pub(crate) struct VectorScanSnapshot {
    entries: Vec<VectorScanEntry>,
    heap_identity: usize,
    _exclusive_reader: std::marker::PhantomData<std::cell::Cell<()>>,
}

// SAFETY: construction requires admission to the heap-identified serialized
// writer protocol. Owned backings retire before replacement, and explicit
// finish or heap abandonment retains every backing through the marker's last
// read. The one owning marker reads slots with Acquire; it never mutates them.
unsafe impl Send for VectorScanSnapshot {}
static_assertions::assert_impl_all!(VectorScanSnapshot: Send, std::fmt::Debug);
static_assertions::assert_not_impl_any!(VectorScanSnapshot: Sync);
static_assertions::assert_not_impl_any!(VectorScanEntry: Send, Sync);

impl std::fmt::Debug for VectorScanSnapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VectorScanSnapshot")
            .field("heap_identity", &self.heap_identity)
            .field("entries", &self.entries.len())
            .finish()
    }
}

impl VectorScanSnapshot {
    /// Build an empty snapshot; entries are pushed during the world-stopped capture.
    #[inline]
    pub(crate) fn with_capacity(
        cap: usize,
        world: &crate::tagged::gc::scan_contract::SingleMutatorWorld<'_>,
    ) -> Self {
        Self {
            entries: Vec::with_capacity(cap),
            heap_identity: world.heap_identity(),
            _exclusive_reader: std::marker::PhantomData,
        }
    }

    pub(crate) fn heap_identity(&self) -> usize {
        self.heap_identity
    }

    /// Append a captured backing after admitting its raw provenance.
    ///
    /// # Safety
    /// The entry belongs to this snapshot's admitted heap. Its initialized
    /// backing remains immutable or atomically published and retained until
    /// the marker's last read, through retirement or owner abandonment.
    /// A temporary or foreign heap backing does not satisfy this contract.
    #[inline]
    pub(crate) unsafe fn push(&mut self, entry: VectorScanEntry) {
        self.entries.push(entry);
    }

    /// Number of captured vector backings (diagnostic).
    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    /// Scan every snapshotted vector backing ONCE, on the GC thread, reading each
    /// slot via an atomic load and invoking `push` for each heap-object child. The
    /// caller routes each pushed child to the gray worklist (conses) or the deferred
    /// list (non-cons), exactly like the gray-drain cons branch. Owned cells use
    /// Acquire loads; immutable mapped words use plain loads.
    ///
    /// # Safety
    /// Must run on the cycle's sole marker (collector thread or synchronous
    /// requester fallback) for a snapshot captured at the world-stopped start
    /// handshake of the CURRENTLY-RUNNING concurrent mark; each entry's `base`/`len`
    /// must still address a live, immutable backing (guaranteed: Mapped = immutable
    /// dump; Owned = retired-before-replace by `with_vector_data_mut`).
    pub(crate) unsafe fn scan(&self, push: impl FnMut(TaggedValue)) {
        // SAFETY: the caller supplies this cycle's retained-backing contract.
        unsafe { self.scan_children::<false>(push) };
    }

    /// Same immutable-backing contract as `scan`; major scans also report
    /// symbol ids whose liveness is tracked outside the heap header.
    ///
    /// # Safety
    /// The start snapshot and its retired backings remain live until join.
    pub(crate) unsafe fn scan_for_major(&self, push: impl FnMut(TaggedValue)) {
        // SAFETY: the caller supplies the same retained-backing contract.
        unsafe { self.scan_children::<true>(push) };
    }

    /// # Safety
    /// The admitted cycle retains each backing and its initialized slots until
    /// this reader finishes; publication follows the atomic slot protocol.
    unsafe fn scan_children<const MAJOR: bool>(&self, mut push: impl FnMut(TaggedValue)) {
        for entry in &self.entries {
            // SAFETY: the caller retains this cycle's typed backing spans.
            unsafe {
                entry.scan_values(|child| {
                    if child.is_heap_object()
                        || (MAJOR
                            && matches!(child.kind(), crate::tagged::value::ValueKind::Symbol(_)))
                    {
                        push(child);
                    }
                })
            };
        }
    }
}

impl From<Vec<TaggedValue>> for LispValueVec {
    fn from(value: Vec<TaggedValue>) -> Self {
        Self::owned(value)
    }
}

impl Clone for LispValueVec {
    fn clone(&self) -> Self {
        Self::owned(self.as_value_slice().to_vec())
    }
}

impl std::ops::Deref for LispValueVec {
    type Target = [TaggedValue];

    fn deref(&self) -> &Self::Target {
        self.as_slice()
    }
}

impl std::ops::DerefMut for LispValueVec {
    fn deref_mut(&mut self) -> &mut Self::Target {
        let items = self.owned_cells();
        // SAFETY: this exclusive owner mutation must follow the bulk COW seam
        // if a scan captured the backing. No cell reference escapes this view.
        unsafe { std::slice::from_raw_parts_mut(items.as_mut_ptr().cast(), items.len()) }
    }
}

impl<'a> IntoIterator for &'a LispValueVec {
    type Item = &'a TaggedValue;
    type IntoIter = std::slice::Iter<'a, TaggedValue>;

    fn into_iter(self) -> Self::IntoIter {
        self.as_slice().iter()
    }
}

/// Header for all vectorlike heap objects.
///
/// Extends `GcHeader` with a type tag and a 1-byte atomic flag word (which
/// occupies existing trailing alignment padding, keeping `size_of::<VecLikeHeader>() == 24`).
/// The type-specific data follows this header in memory (accessed via pointer
/// cast to the concrete type).
#[repr(C)]
pub struct VecLikeHeader {
    pub gc: GcHeader,
    pub type_tag: VecLikeType,
    /// Per-veclike atomic flags (e.g., bytecode constants vector tracking).
    /// Zero-initialized in `VecLikeHeader::new` and in zero-filled pdump spans.
    flags: std::sync::atomic::AtomicU8,
}

const _: () = assert!(
    std::mem::size_of::<VecLikeHeader>() == 24,
    "VecLikeHeader flags byte must fit in trailing alignment padding without growing the header",
);

impl VecLikeHeader {
    /// Set on a `VectorObj` installed as a `ByteCodeObj`'s live constants
    /// vector (`ByteCodeSlotObject::Constants`).
    pub const FLAG_BYTECODE_CONSTANTS: u8 = 1 << 0;
    /// Set on a `VectorObj` after a Lisp mutation (`aset`, etc.) modified a
    /// vector marked with `FLAG_BYTECODE_CONSTANTS`.
    const FLAG_MUTATED_BYTECODE_CONSTANTS: u8 = 1 << 1;

    pub fn new(type_tag: VecLikeType) -> Self {
        Self::with_gc(GcHeader::new(HeapObjectKind::VecLike), type_tag)
    }

    pub fn with_gc(gc: GcHeader, type_tag: VecLikeType) -> Self {
        Self {
            gc,
            type_tag,
            flags: std::sync::atomic::AtomicU8::new(0),
        }
    }

    /// Record that this vector is referenced as a byte-code function's live
    /// constants vector.
    #[inline]
    pub fn mark_bytecode_constants(&self) {
        self.flags
            .fetch_or(Self::FLAG_BYTECODE_CONSTANTS, Ordering::Release);
    }

    /// Whether this vector is referenced as a byte-code function's live
    /// constants vector (hot-path relaxed check on vector mutation).
    #[inline(always)]
    pub fn is_bytecode_constants(&self) -> bool {
        self.flags.load(Ordering::Relaxed) & Self::FLAG_BYTECODE_CONSTANTS != 0
    }

    /// Record that a byte-code constants vector was mutated after publication.
    #[inline]
    pub fn mark_mutated_bytecode_constants(&self) {
        self.flags
            .fetch_or(Self::FLAG_MUTATED_BYTECODE_CONSTANTS, Ordering::Release);
    }

    /// Whether this byte-code constants vector was mutated after publication
    /// (JIT must decline compiled execution and let Tier-0 read the live vector).
    #[inline(always)]
    pub fn has_mutated_bytecode_constants(&self) -> bool {
        self.flags.load(Ordering::Acquire) & Self::FLAG_MUTATED_BYTECODE_CONSTANTS != 0
    }
}

// -- Concrete vectorlike types --

/// Heap-allocated vector (dynamic array of Values).
#[repr(C)]
pub struct VectorObj {
    pub header: VecLikeHeader,
    pub data: LispValueVec,
}

/// Number of slots in GNU's top-level char-table contents vector.
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) const CHAR_TABLE_TOP_SLOTS: usize = 64;

/// Heap-allocated character table.
///
/// Mirrors GNU Emacs's `struct Lisp_Char_Table`: default, parent, purpose,
/// ASCII cache, 64 top-level contents slots, then extra slots.
///
/// All five `AtomicTaggedValue` fields stay unconditionally `pub(crate)` so
/// out-of-crate code cannot call `AtomicTaggedValue::store_atomic` directly
/// and bypass `with_char_table_mut`'s SATB pre-barrier during concurrent
/// marking; external readers use the by-value getters below, and pdump
/// serialization uses the `CHAR_TABLE_*_OFFSET` byte-offset constants.
#[repr(C)]
pub struct CharTableObj {
    pub header: VecLikeHeader,
    pub(crate) defalt: AtomicTaggedValue,
    pub(crate) parent: AtomicTaggedValue,
    pub(crate) purpose: AtomicTaggedValue,
    pub(crate) ascii: AtomicTaggedValue,
    pub(crate) contents: [AtomicTaggedValue; CHAR_TABLE_TOP_SLOTS],
    pub extras: LispValueVec,
}

#[doc(hidden)]
pub const CHAR_TABLE_DEFALT_OFFSET: usize = std::mem::offset_of!(CharTableObj, defalt);
#[doc(hidden)]
pub const CHAR_TABLE_PARENT_OFFSET: usize = std::mem::offset_of!(CharTableObj, parent);
#[doc(hidden)]
pub const CHAR_TABLE_PURPOSE_OFFSET: usize = std::mem::offset_of!(CharTableObj, purpose);
#[doc(hidden)]
pub const CHAR_TABLE_ASCII_OFFSET: usize = std::mem::offset_of!(CharTableObj, ascii);
#[doc(hidden)]
pub const CHAR_TABLE_CONTENTS_OFFSET: usize = std::mem::offset_of!(CharTableObj, contents);

impl CharTableObj {
    /// Read the char-table's default value (plain owner read).
    #[inline]
    pub fn defalt(&self) -> TaggedValue {
        self.defalt.get()
    }

    /// Read the char-table's parent table (plain owner read).
    #[inline]
    pub fn parent(&self) -> TaggedValue {
        self.parent.get()
    }

    /// Read the char-table's purpose symbol (plain owner read).
    #[inline]
    pub fn purpose(&self) -> TaggedValue {
        self.purpose.get()
    }

    /// Read the char-table's ASCII cache slot (plain owner read).
    #[inline]
    pub fn ascii(&self) -> TaggedValue {
        self.ascii.get()
    }

    /// Read one top-level contents slot by index (`0..CHAR_TABLE_TOP_SLOTS`).
    #[inline]
    pub fn content(&self, index: usize) -> Option<TaggedValue> {
        self.contents.get(index).map(AtomicTaggedValue::get)
    }

    /// Number of fixed inline top-level contents slots (`CHAR_TABLE_TOP_SLOTS`).
    #[inline]
    pub const fn contents_len(&self) -> usize {
        CHAR_TABLE_TOP_SLOTS
    }

    /// Copy all `CHAR_TABLE_TOP_SLOTS` top-level contents slots by value.
    #[inline]
    pub fn contents_values(&self) -> [TaggedValue; CHAR_TABLE_TOP_SLOTS] {
        self.contents.each_ref().map(AtomicTaggedValue::get)
    }

    /// Test-only constructor for synthetic mapped-image fixtures (`chartable_contract_test`).
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn new_for_test(
        defalt: TaggedValue,
        parent: TaggedValue,
        purpose: TaggedValue,
        ascii: TaggedValue,
        contents: [TaggedValue; CHAR_TABLE_TOP_SLOTS],
        extras: LispValueVec,
    ) -> Self {
        Self {
            header: VecLikeHeader::new(VecLikeType::CharTable),
            defalt: AtomicTaggedValue::new(defalt),
            parent: AtomicTaggedValue::new(parent),
            purpose: AtomicTaggedValue::new(purpose),
            ascii: AtomicTaggedValue::new(ascii),
            contents: contents.map(AtomicTaggedValue::new),
            extras,
        }
    }

    /// Test-only exclusive pre-registration ASCII slot initializer (`chartable_contract_test`).
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn set_ascii_for_test(&mut self, value: TaggedValue) {
        self.ascii.store_atomic(value);
    }
}

/// Compile-time visibility contracts for `AtomicTaggedValue`, `LispValueVec::mapped`,
/// `LispBufferLocalValue::where_buf`, and all five `CharTableObj` inline slot fields
/// (compiled without `test-support`, so production privacy is verified directly).
///
/// 1. `AtomicTaggedValue` is crate-private (`E0603`):
/// ```compile_fail,E0603
/// let _ = std::mem::size_of::<neovm_value::tagged::header::AtomicTaggedValue>();
/// ```
///
/// 2. `LispValueVec::mapped` is crate-private (`E0624`):
/// ```compile_fail,E0624
/// use neovm_value::tagged::header::LispValueVec;
/// let p: *const u8 = std::ptr::NonNull::dangling().as_ptr();
/// let _ = unsafe { LispValueVec::mapped(p.cast(), 0) };
/// ```
///
/// 3. `LispBufferLocalValue::where_buf` is crate-private (`E0616`):
/// ```compile_fail,E0616
/// use neovm_value::symbol::LispBufferLocalValue;
/// use neovm_value::value::Value;
/// fn bypass(blv: &LispBufferLocalValue) {
///     blv.where_buf.store_atomic(Value::NIL);
/// }
/// ```
///
/// 4. `CharTableObj::defalt` is crate-private (`E0616`):
/// ```compile_fail,E0616
/// use neovm_value::value::Value;
/// fn bypass(table: Value) {
///     table.as_char_table_obj().unwrap().defalt.store_atomic(Value::T);
/// }
/// ```
///
/// 5. `CharTableObj::parent` is crate-private (`E0616`):
/// ```compile_fail,E0616
/// use neovm_value::value::Value;
/// fn bypass(table: Value) {
///     table.as_char_table_obj().unwrap().parent.store_atomic(Value::T);
/// }
/// ```
///
/// 6. `CharTableObj::purpose` is crate-private (`E0616`):
/// ```compile_fail,E0616
/// use neovm_value::value::Value;
/// fn bypass(table: Value) {
///     table.as_char_table_obj().unwrap().purpose.store_atomic(Value::T);
/// }
/// ```
///
/// 7. `CharTableObj::ascii` is crate-private (`E0616`):
/// ```compile_fail,E0616
/// use neovm_value::value::Value;
/// fn bypass(table: Value) {
///     table.as_char_table_obj().unwrap().ascii.store_atomic(Value::T);
/// }
/// ```
///
/// 8. `CharTableObj::contents` is crate-private (`E0616`):
/// ```compile_fail,E0616
/// use neovm_value::value::Value;
/// fn bypass(table: Value) {
///     table.as_char_table_obj().unwrap().contents[0].store_atomic(Value::T);
/// }
/// ```
#[cfg(doctest)]
pub(crate) struct AtomicTaggedValueVisibilityCompileContract;

/// Heap-allocated sub character table.
///
/// Mirrors GNU Emacs's `struct Lisp_Sub_Char_Table`: depth, minimum
/// character, and a depth-dependent contents vector.
#[repr(C)]
pub struct SubCharTableObj {
    pub header: VecLikeHeader,
    pub depth: i32,
    pub min_char: i32,
    pub contents: LispValueVec,
}

/// Heap-allocated display terminal object.
///
/// GNU exposes terminals as `PVEC_TERMINAL` pseudovectors. Neomacs stores the
/// mutable terminal state in `TerminalManager`; the Lisp object carries only the
/// stable terminal id and the GNU-compatible vec-like tag.
#[repr(C)]
pub(crate) struct TerminalObj {
    pub header: VecLikeHeader,
    pub id: u64,
}

/// Heap-allocated hash table.
///
/// `authority` and `test_depth` are table-level metadata, not payload.
/// An edit that replaces `table` must leave both of them in place: the
/// writer bit and the user-test nesting count belong to this object.
#[repr(C)]
pub struct HashTableObj {
    pub header: VecLikeHeader,
    pub table: crate::value::LispHashTable,
    /// Proof 2 sealed authority. Bit 63 is the WRITER hold; the low 47 bits
    /// count sealed readers. Zero on every fresh object. Only the sealed
    /// lease types change it.
    pub(crate) authority: AtomicU64,
    /// User-test nesting count. Zero means no owner is inside a user test
    /// or hash function on this table. Every in-flight activation counts.
    pub test_depth: AtomicU8,
}

impl HashTableObj {
    /// A new object. The payload may be a clone; the word and the depth
    /// always start at zero, so a copy never inherits another object's
    /// in-flight writer, readers, or user-test count.
    pub fn new(table: crate::value::LispHashTable) -> Self {
        Self {
            header: VecLikeHeader::new(VecLikeType::HashTable),
            table,
            authority: AtomicU64::new(0),
            test_depth: AtomicU8::new(0),
        }
    }

    /// Relaxed load of the sealed authority word.
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn authority_word(&self) -> u64 {
        self.authority.load(Ordering::Relaxed)
    }
}

/// Heap-allocated obarray.
///
/// Mirrors GNU Emacs's `struct Lisp_Obarray`: a vectorlike object with
/// bucket storage and a symbol count.  Legacy vector obarrays are still
/// accepted by `check_obarray` compatibility code.
#[repr(C)]
pub struct ObarrayObj {
    pub header: VecLikeHeader,
    pub buckets: LispValueVec,
    pub count: u32,
}

/// Heap-allocated lambda (interpreted closure).
///
/// Matches GNU Emacs's PVEC_CLOSURE: a plain vector of Lisp_Object slots.
/// The GC traces ALL slots uniformly — no type-specific tracing needed.
///
/// Slot layout (GNU Emacs compatible):
///   [0] CLOSURE_ARGLIST    — parameter list (e.g., (x y &optional z))
///   [1] CLOSURE_CODE       — body forms as Lisp list (interpreted) or bytecode
///   [2] CLOSURE_CONSTANTS  — lexical environment (interpreted) or constants vector
///   [3] CLOSURE_STACK_DEPTH — nil for interpreted, fixnum for bytecode
///   [4] CLOSURE_DOC_STRING — docstring or doc-form
///   [5] CLOSURE_INTERACTIVE — interactive spec
///   [6..] extra slots for oclosures
#[repr(C)]
pub struct LambdaObj {
    pub header: VecLikeHeader,
    /// All closure data as GC-managed Value slots.
    pub data: LispValueVec,
    /// Parsed lambda params cached from slot 0 for fast calls/arity checks.
    pub parsed_params: OnceLock<crate::value::LambdaParams>,
}

/// Closure slot indices matching GNU Emacs (lisp.h).
pub const CLOSURE_ARGLIST: usize = 0;
pub const CLOSURE_CODE: usize = 1;
pub const CLOSURE_CONSTANTS: usize = 2;
pub const CLOSURE_STACK_DEPTH: usize = 3;
pub const CLOSURE_DOC_STRING: usize = 4;
pub const CLOSURE_INTERACTIVE: usize = 5;
/// Minimum number of slots in a closure vector.
pub const CLOSURE_MIN_SLOTS: usize = 6;

/// Heap-allocated macro — same layout as Lambda but with VecLikeType::Macro.
#[repr(C)]
pub struct MacroObj {
    pub header: VecLikeHeader,
    pub data: LispValueVec,
    /// Parsed lambda params cached from slot 0 for fast calls/arity checks.
    pub parsed_params: OnceLock<crate::value::LambdaParams>,
}

/// Heap-allocated bytecode function.
#[repr(C)]
pub struct ByteCodeObj {
    pub header: VecLikeHeader,
    pub data: crate::tagged::bytecode::chunk::ByteCodeFunction,
    /// The Lisp objects GNU keeps in closure slots 1 and 2, handed out by
    /// `aref` (see [`ByteCodeSlotObjects`]). Outside `data` on purpose: a
    /// lazy pdump stub is materialized by overwriting `data`, and these
    /// words belong to the object's identity, not to its function.
    pub slot_objects: ByteCodeSlotObjects,
}

/// A GNU closure slot whose Lisp object identity `aref` (and for `Constants`,
/// live execution) preserves across reads and `make-closure` clones.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ByteCodeSlotObject {
    /// `CLOSURE_CODE` (slot 1): the unibyte byte-code string. GNU's
    /// `make-closure` copies it into every instance, so an instance and its
    /// prototype share one string.
    Code,
    /// `CLOSURE_CONSTANTS` (slot 2) of a GNU-compiled function: the live
    /// constants vector. Each `make-closure` instance has its own; mutations
    /// via `aset` are observed by subsequent calls.
    Constants,
    /// `CLOSURE_DOC_STRING` (slot 4) when it is a Lisp string: one heap string
    /// object per function, shared by `make-closure` instances with their
    /// prototype (GNU `src/alloc.c:3569-3604`).
    DocString,
}

/// Where a byte-code function's observable closure slots come from.
///
/// `Native` derives every slot from the immutable `ByteCodeFunction` fields.
/// `Materialized` is the GNU slot vector the reader's substitution walk
/// installed once it had to store a slot back; every Lisp-visible reader
/// (`aref`, documentation, interactive-form, the printer) must use it, or
/// `aref` and those readers would disagree about the same slot.
///
/// Keeping the choice typed lets a later execution-pool unification
/// (N-822-EXEC-POOL, the deferred P3.2 L4b) collapse both sources into one.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ClosureSlotSource {
    Native,
    Materialized(TaggedValue),
}

/// The Lisp-identity objects `aref` returns for a byte-code closure's code
/// string, live constants vector, and docstring string
/// (`(eq (aref f 2) (aref f 2))`, `(eq (aref f 4) (aref f 4))`).
///
/// When `constants` is installed (non-nil `Vector`), it is the authoritative
/// live constants vector for interpreter execution, `make-closure`, `equal`,
/// and `sxhash-equal` (GNU `src/alloc.c:3569-3604`, `src/bytecode.c:504`),
/// while `ByteCodeFunction::constants` remains immutable for concurrent GC.
///
/// Each word starts as `nil` (all zero bits, so a zero-filled pdump span and
/// a fresh arena slot both read as empty) and is written at most once, by
/// the mutator, through `mutate::install_bytecode_slot_object` (which runs
/// the write barrier first) or by a constructor before the object is
/// published. The concurrent GC thread reads them with the atomic loads
/// below, so the words are atomics rather than plain values.
#[repr(C)]
pub struct ByteCodeSlotObjects {
    code: AtomicUsize,
    constants: AtomicUsize,
    doc_string: AtomicUsize,
    /// A full GNU closure-slot vector, installed lazily by the reader's
    /// `lread--substitute-object-in-subtree` walk the first time it stores a
    /// slot back.  `nil` means "derive every slot from `data`".  Once
    /// installed it is the observable slot source for EVERY index, so the
    /// walk can write slots GNU stores with `ASET` without mutating the
    /// immutable execution data.  See `mutate::install_bytecode_slots_vector`.
    slots: AtomicUsize,
}

impl ByteCodeSlotObjects {
    /// All slots empty (`nil`).
    pub const EMPTY: Self = Self {
        code: AtomicUsize::new(0),
        constants: AtomicUsize::new(0),
        doc_string: AtomicUsize::new(0),
        slots: AtomicUsize::new(0),
    };

    /// A constructor's value: `code` and `doc_string` already known (a
    /// `make-closure` instance shares its prototype's slot-1 code string and
    /// slot-4 docstring object), `constants` still empty.
    pub(crate) fn with_shared_slots(code: TaggedValue, doc_string: TaggedValue) -> Self {
        Self {
            code: AtomicUsize::new(code.0),
            constants: AtomicUsize::new(0),
            doc_string: AtomicUsize::new(doc_string.0),
            slots: AtomicUsize::new(0),
        }
    }

    #[inline(always)]
    fn word(&self, slot: ByteCodeSlotObject) -> &AtomicUsize {
        match slot {
            ByteCodeSlotObject::Code => &self.code,
            ByteCodeSlotObject::Constants => &self.constants,
            ByteCodeSlotObject::DocString => &self.doc_string,
        }
    }

    /// The object installed for `slot`, or `nil` if none is yet. Acquire,
    /// so a GC-thread reader observes the installed object's header (see
    /// [`load_value_atomic`]).
    #[inline(always)]
    pub fn get(&self, slot: ByteCodeSlotObject) -> TaggedValue {
        unsafe {
            /* SAFETY: value-internal construction from a real Value */
            TaggedValue::from_bits(self.word(slot).load(Ordering::Acquire))
        }
    }

    /// The installed live constants vector if one exists and is a `Vector`.
    #[inline(always)]
    pub fn live_constants_vector(&self) -> Option<TaggedValue> {
        let constants = self.get(ByteCodeSlotObject::Constants);
        if !constants.is_nil() && constants.veclike_type() == Some(VecLikeType::Vector) {
            return Some(constants);
        }
        let slots = self.slots_vector();
        if !slots.is_nil()
            && let Some(slot_const) = slots
                .as_vector_data()
                .and_then(|v| v.get(CLOSURE_CONSTANTS))
            && slot_const.veclike_type() == Some(VecLikeType::Vector)
        {
            return Some(slot_const);
        }
        None
    }

    /// Whether an installed live constants vector has been mutated since
    /// publication (one Acquire load == 0 on the fast unmaterialized path).
    #[inline(always)]
    pub fn has_mutated_constants(&self) -> bool {
        let raw = self.constants.load(Ordering::Acquire);
        if raw != 0 {
            let val = unsafe { TaggedValue::from_bits(raw) };
            if let Some(header) = val.as_veclike_ptr()
                && unsafe { (*header).type_tag == VecLikeType::Vector }
                && unsafe { (*header).has_mutated_bytecode_constants() }
            {
                return true;
            }
        }
        let slots_raw = self.slots.load(Ordering::Acquire);
        if slots_raw != 0 {
            // A reader-substituted closure slot vector may hold a substituted
            // constants vector in slot 2; interpret rather than bake stale data.
            return true;
        }
        false
    }

    /// Byte offset of `slot`'s word in this struct (the pdump bakes a
    /// relocated value word there).
    pub const fn word_offset(slot: ByteCodeSlotObject) -> usize {
        match slot {
            ByteCodeSlotObject::Code => std::mem::offset_of!(Self, code),
            ByteCodeSlotObject::Constants => std::mem::offset_of!(Self, constants),
            ByteCodeSlotObject::DocString => std::mem::offset_of!(Self, doc_string),
        }
    }

    /// The installed GNU closure-slot vector, or `nil`.
    #[inline(always)]
    pub fn slots_vector(&self) -> TaggedValue {
        unsafe {
            /* SAFETY: value-internal construction from a real Value */
            TaggedValue::from_bits(self.slots.load(Ordering::Acquire))
        }
    }

    /// Which source Lisp-visible readers must use for this closure.
    #[inline(always)]
    pub fn slot_source(&self) -> ClosureSlotSource {
        let slots = self.slots_vector();
        if slots.is_nil() {
            ClosureSlotSource::Native
        } else {
            ClosureSlotSource::Materialized(slots)
        }
    }

    /// Install the GNU closure-slot vector (one-time, from `nil`).  Only
    /// `mutate::install_bytecode_slots_vector` (after the write barrier) and
    /// the pdump loader (before publication) call this.
    #[inline]
    #[doc(hidden)]
    pub fn set_slots_vector(&self, object: TaggedValue) {
        self.slots.store(object.0, Ordering::Release);
    }

    /// Every Lisp word this array owns, for the GC's child walks.
    #[inline]
    pub(crate) fn children(&self) -> [TaggedValue; 4] {
        [
            self.get(ByteCodeSlotObject::Code),
            self.get(ByteCodeSlotObject::Constants),
            self.get(ByteCodeSlotObject::DocString),
            self.slots_vector(),
        ]
    }

    /// Store `object` for `slot`. Only `mutate::install_bytecode_slot_object`
    /// (after the write barrier) and the pdump loader (before publication)
    /// call this.
    #[inline]
    #[doc(hidden)]
    pub fn set(&self, slot: ByteCodeSlotObject, object: TaggedValue) {
        self.word(slot).store(object.0, Ordering::Release);
    }
}

/// Heap-allocated record (like vector with a type tag in slot 0).
#[repr(C)]
pub struct RecordObj {
    pub header: VecLikeHeader,
    pub data: LispValueVec,
}

/// Native metrics stored by an opened `PVEC_FONT` object.
///
/// These are named fields rather than private Lisp-vector positions because
/// GNU's `struct font` owns them as native state and `query-font` reads that
/// state directly.  Keeping the representation typed prevents unrelated Lisp
/// vector layout changes from corrupting font metrics.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FontObjectMetrics {
    pub pixel_size: i64,
    pub height: i64,
    pub max_width: i64,
    pub ascent: i64,
    pub descent: i64,
    pub space_width: i64,
    pub average_width: i64,
}

/// Native payload of an opened font object.
///
/// The structural properties (`fields`, `metrics`, `render_pixel_size`,
/// `capability`, `identity`) are immutable after construction, so the derived
/// `gstring_identity` fingerprint is computed lazily at most once and reused
/// across all `gstring_shape_cache` lookups for this font.
///
/// `extra` mirrors GNU Emacs's `FONT_EXTRA_INDEX` alist for arbitrary Lisp
/// properties attached via `font-put` (such as `'hebrew-precomposed` in
/// `lisp/language/hebrew.el`). It stays crate-private so all writes go through
/// `mutate::set_font_extra` with the GC write barrier.
#[derive(Clone, Debug)]
pub struct FontObjectData {
    /// Lisp-visible fixed font properties (`:font-object`, keyword/value pairs).
    pub fields: LispValueVec,
    /// Mutable Lisp extra-property alist (`FONT_EXTRA_INDEX`, `((KEY . VAL) ...)`).
    pub(crate) extra: AtomicTaggedValue,
    /// GNU `struct font` state; `pixel_size` is the driver's
    /// `font->pixel_size`, which a driver may report differently from the
    /// strike it rendered (w32font repeats a non-positive request).
    pub metrics: FontObjectMetrics,
    /// The strike the host opened, which glyph measurement and shaping use.
    pub render_pixel_size: std::num::NonZeroU32,
    /// Immutable OpenType GSUB/GPOS capability snapshot, materialized into a
    /// fresh Lisp cons tree on demand (`font-info`, `query-font`, `font-get :otf`)
    /// so caller mutations cannot corrupt the font object.
    pub capability: Option<std::sync::Arc<neovm_display_identity::font::FontOtfCapability>>,
    /// Exact backend identity retained from realization.  This is deliberately
    /// not reduced to file/index: native selectors and variation coordinates
    /// are required to reopen the same font instance.
    pub identity: neovm_display_identity::font::ResolvedFontIdentity,
    /// Lazily cached shaped-gstring cache identity for this immutable font
    /// object. Kept private so callers cannot construct a mismatched cache.
    gstring_identity: std::sync::OnceLock<Option<crate::display_vocab::SharedGstringFontIdentity>>,
}

impl FontObjectData {
    /// Construct an opened-font payload with an empty extra-property alist and
    /// an uninitialized lazy gstring identity cache.
    pub fn new(
        fields: LispValueVec,
        metrics: FontObjectMetrics,
        render_pixel_size: std::num::NonZeroU32,
        capability: Option<std::sync::Arc<neovm_display_identity::font::FontOtfCapability>>,
        identity: neovm_display_identity::font::ResolvedFontIdentity,
    ) -> Self {
        Self {
            fields,
            extra: AtomicTaggedValue::new(TaggedValue::NIL),
            metrics,
            render_pixel_size,
            capability,
            identity,
            gstring_identity: std::sync::OnceLock::new(),
        }
    }

    /// Read the Lisp extra-property alist (`FONT_EXTRA_INDEX`).
    #[inline]
    pub fn extra(&self) -> TaggedValue {
        self.extra.get()
    }

    /// Return the cached [`SharedGstringFontIdentity`] for this font object,
    /// computing and caching it on first access.
    #[inline]
    pub fn gstring_identity(&self) -> Option<crate::display_vocab::SharedGstringFontIdentity> {
        self.gstring_identity
            .get_or_init(|| {
                crate::display_vocab::GstringFontIdentity::from_font_data(self)
                    .map(crate::display_vocab::SharedGstringFontIdentity::new)
            })
            .clone()
    }
}

/// Heap-allocated opened-font pseudovector (`PVEC_FONT`).
#[repr(C)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) struct FontObj {
    pub header: VecLikeHeader,
    pub data: FontObjectData,
}

/// Host identity metadata attached to an opaque `font-entity` pseudovector.
/// Kept outside the 14 GNU Lisp slots so internal bookkeeping cannot leak into
/// Lisp `font-get`, `print`, or `FONT_EXTRA_INDEX`.
#[derive(Debug, Default)]
pub struct FontEntityInternal {
    /// Session-local host catalog handle (`0` = absent / cleared by pdump reload),
    /// stored atomically so a reloaded entity can lazily re-resolve and cache its
    /// fresh session handle without mutating any Lisp slot.
    handle: std::sync::atomic::AtomicU32,
    /// Underlying font file path if known by the host.
    pub file: Option<crate::heap_types::LispString>,
    /// PostScript name if known by the host.
    pub postscript_name: Option<crate::heap_types::LispString>,
}

impl Clone for FontEntityInternal {
    fn clone(&self) -> Self {
        Self::new(
            self.handle(),
            self.file.clone(),
            self.postscript_name.clone(),
        )
    }
}

impl PartialEq for FontEntityInternal {
    fn eq(&self, other: &Self) -> bool {
        self.handle() == other.handle()
            && self.file == other.file
            && self.postscript_name == other.postscript_name
    }
}

impl Eq for FontEntityInternal {}

impl FontEntityInternal {
    /// Construct typed host metadata for a `font-entity`.
    pub fn new(
        handle: Option<crate::display_vocab::FontEntityHandle>,
        file: Option<crate::heap_types::LispString>,
        postscript_name: Option<crate::heap_types::LispString>,
    ) -> Self {
        Self {
            handle: std::sync::atomic::AtomicU32::new(handle.map_or(0, |h| h.get())),
            file,
            postscript_name,
        }
    }

    /// Return the session-local host handle if bound in this session.
    #[inline]
    pub fn handle(&self) -> Option<crate::display_vocab::FontEntityHandle> {
        crate::display_vocab::FontEntityHandle::new(
            self.handle.load(std::sync::atomic::Ordering::Acquire),
        )
    }

    /// Cache a newly resolved session-local host handle on this entity.
    #[inline]
    pub fn set_handle(&self, handle: crate::display_vocab::FontEntityHandle) {
        self.handle
            .store(handle.get(), std::sync::atomic::Ordering::Release);
    }
}

/// Payload for an opaque `font-entity` pseudovector (`PVEC_FONT`,
/// `FONT_ENTITY_MAX = 14`).
#[derive(Clone, Debug)]
pub struct FontEntityData {
    /// Fixed 14 GNU `FONT_ENTITY_MAX` Lisp slots (`0..=11` fixed spec slots,
    /// `12` = `FONT_EXTRA_INDEX`, `13` = `FONT_OBJLIST_INDEX`).
    pub slots: LispValueVec,
    /// Typed host identity metadata (never exposed as Lisp font properties).
    pub internal: FontEntityInternal,
}

impl FontEntityData {
    /// Construct a `font-entity` payload from 14 fixed slots and typed host metadata.
    pub fn new(
        slots: [TaggedValue; crate::display_vocab::FontEntitySlot::COUNT],
        internal: FontEntityInternal,
    ) -> Self {
        Self {
            slots: LispValueVec::owned(slots.into()),
            internal,
        }
    }

    /// Construct an empty `font-entity` payload (14 `nil` slots, empty metadata).
    pub fn empty() -> Self {
        Self::new(
            [TaggedValue::NIL; crate::display_vocab::FontEntitySlot::COUNT],
            FontEntityInternal::default(),
        )
    }
}

/// Heap-allocated `font-entity` pseudovector (`PVEC_FONT`).
#[repr(C)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) struct FontEntityObj {
    pub header: VecLikeHeader,
    pub data: FontEntityData,
}

/// Heap-allocated overlay.
#[repr(C)]
pub struct OverlayObj {
    pub header: VecLikeHeader,
    pub data: crate::heap_types::OverlayData,
}

/// Heap-allocated marker.
#[repr(C)]
pub struct MarkerObj {
    pub header: VecLikeHeader,
    pub data: crate::heap_types::LispMarker,
}

/// Heap-allocated buffer reference (wraps a BufferId).
#[repr(C)]
pub(crate) struct BufferObj {
    pub header: VecLikeHeader,
    pub id: crate::value::buffer_vocab::BufferId,
}

/// Heap-allocated window reference (wraps a u64 id).
#[repr(C)]
pub(crate) struct WindowObj {
    pub header: VecLikeHeader,
    pub id: u64,
}

/// Heap-allocated process reference (wraps a ProcessId).
///
/// Mirrors `WindowObj`/`FrameObj`/`TimerObj`: the heap object holds only a
/// numeric manager key, no Lisp Values, so GC tracing is a no-op.
#[repr(C)]
pub(crate) struct ProcessObj {
    pub header: VecLikeHeader,
    pub id: crate::heap_types::ProcessId,
}

/// Heap-allocated frame reference (wraps a u64 id).
#[repr(C)]
pub(crate) struct FrameObj {
    pub header: VecLikeHeader,
    pub id: u64,
}

/// Heap-allocated timer reference (wraps a u64 id).
#[repr(C)]
pub(crate) struct TimerObj {
    pub header: VecLikeHeader,
    pub id: u64,
}

/// Heap-allocated shader-surface handle (wraps a host surface id).
///
/// NeoMacs-only pseudovector returned by `neomacs-surface-create`. Unlike
/// xwidgets (kept alive by `internal_xwidget_list`), surface handles are NOT
/// registry-rooted: when Lisp drops the last reference, the GC sweep pushes
/// `surface_id` onto the heap's pending-destroy list, which the evaluator
/// drains after the collection completes by queuing
/// `DisplayHost::destroy_shader_surface` (best-effort). No Lisp children.
#[repr(C)]
pub(crate) struct SurfaceObj {
    pub header: VecLikeHeader,
    pub(crate) surface_id: u32,
}

/// Storage for [`BoolVectorObj`]'s packed bit words.
///
/// Bool-vectors of at most 128 bits (`<= 2` words — including every 128-bit
/// GNU category set) live inline inside the 64-byte arena slot with zero
/// secondary heap allocation. Larger bool-vectors spill their exact word slice
/// onto the Rust heap.
pub(crate) enum BoolVectorStorage {
    Inline([u64; BoolVectorObj::INLINE_WORDS]),
    Spill(Box<[u64]>),
}

/// Payload-only mutable view handed to [`crate::tagged::mutate::with_bool_vector_mut`].
///
/// Mirrors [`crate::tagged::mutate::with_marker_data_mut`]: exposes read-only
/// `nbits` and exclusive mutable access strictly to `storage` without forming
/// `&mut BoolVectorObj` over `header`, so a concurrent GC-thread leaf claim
/// (`GcHeader::mark_claim_at` swapping `header.gc.marked`) never aliases a
/// `&mut` over the header under Stacked Borrows or Tree Borrows, and callers
/// cannot mutate `nbits` out of sync with `storage`.
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) struct BoolVectorMut<'a> {
    nbits: usize,
    storage: &'a mut BoolVectorStorage,
}

impl<'a> BoolVectorMut<'a> {
    #[inline]
    pub(crate) fn new(nbits: usize, storage: &'a mut BoolVectorStorage) -> Self {
        Self { nbits, storage }
    }

    /// Number of bits in this bool-vector (read-only).
    #[inline]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn nbits(&self) -> usize {
        self.nbits
    }

    /// The storage words, for in-place updates. Callers keep the trailing
    /// bits zero ([`Self::clear_trailing_bits`] restores it).
    #[inline]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn words_mut(&mut self) -> &mut [u64] {
        let nwords = BoolVectorObj::words_for(self.nbits);
        match self.storage {
            BoolVectorStorage::Inline(words) => &mut words[..nwords],
            BoolVectorStorage::Spill(words) => words,
        }
    }

    /// Re-establish the trailing-bits-zero invariant.
    #[inline]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn clear_trailing_bits(&mut self) {
        let mask = BoolVectorObj::last_word_mask(self.nbits);
        if let Some(last) = self.words_mut().last_mut() {
            *last &= mask;
        }
    }

    /// Set bit `index` (`index < nbits`) to `bit`.
    #[inline]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn set(&mut self, index: usize, bit: bool) {
        debug_assert!(index < self.nbits);
        let word = &mut self.words_mut()[index / BoolVectorObj::WORD_BITS];
        let mask = 1u64 << (index % BoolVectorObj::WORD_BITS);
        if bit {
            *word |= mask;
        } else {
            *word &= !mask;
        }
    }
}

/// Heap-allocated bool-vector: GNU `struct Lisp_Bool_Vector` (`lisp.h`).
///
/// `nbits` bits packed into `⌈nbits/64⌉` words. Bit `i` is bit `i % 64` of
/// word `i / 64`, which on a little-endian host is GNU's byte order (bit
/// `i` in byte `i / 8` at bit `i % 8`); byte-oriented code (the printer and
/// the reader) goes through [`BoolVectorObj::byte`] so the printed form never
/// depends on the host. Invariant: the bits past `nbits` in the last word
/// are zero, so word operations and `equal` may read whole words.
///
/// No Lisp children: the collector claims the header and nothing else, and
/// a bit store needs no write barrier. The words are mutated in place by the
/// mutator only (`aset`, `fillarray`, the destination of the bool-vector
/// set operations); the GC thread never reads them.
#[repr(C)]
pub struct BoolVectorObj {
    pub header: VecLikeHeader,
    /// GNU `size`: the number of bits.
    pub nbits: usize,
    pub(crate) storage: BoolVectorStorage,
}

impl BoolVectorObj {
    /// Bits per storage word.
    pub(crate) const WORD_BITS: usize = u64::BITS as usize;

    /// Words stored inline inside the 64-byte arena slot (128 bits = 2 words).
    pub(crate) const INLINE_WORDS: usize = 2;

    /// Maximum bit length stored inline without a secondary heap allocation.
    #[cfg(test)]
    pub(crate) const INLINE_BITS: usize = Self::INLINE_WORDS * Self::WORD_BITS;

    /// The number of words `nbits` bits occupy.
    #[inline]
    pub const fn words_for(nbits: usize) -> usize {
        nbits.div_ceil(Self::WORD_BITS)
    }

    /// The mask of the valid bits of the last word (all ones when `nbits`
    /// is a multiple of the word size).
    #[inline]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) const fn last_word_mask(nbits: usize) -> u64 {
        match nbits % Self::WORD_BITS {
            0 => u64::MAX,
            rem => (1u64 << rem) - 1,
        }
    }

    /// A bool-vector of `nbits` bits from `words`, which must hold exactly
    /// [`Self::words_for`]`(nbits)` words; bits past `nbits` are cleared.
    pub fn new(nbits: usize, words: Vec<u64>) -> Self {
        Self::new_with_header(VecLikeHeader::new(VecLikeType::BoolVector), nbits, words)
    }

    #[inline]
    fn inline_storage(nbits: usize, words: &[u64]) -> BoolVectorStorage {
        let mut inline = [0u64; Self::INLINE_WORDS];
        let nwords = words.len();
        inline[..nwords].copy_from_slice(words);
        if nwords > 0 {
            inline[nwords - 1] &= Self::last_word_mask(nbits);
        }
        BoolVectorStorage::Inline(inline)
    }

    #[inline]
    fn spill_storage(nbits: usize, mut boxed: Box<[u64]>) -> BoolVectorStorage {
        if let Some(last) = boxed.last_mut() {
            *last &= Self::last_word_mask(nbits);
        }
        BoolVectorStorage::Spill(boxed)
    }

    #[inline]
    fn build_with_header(header: VecLikeHeader, nbits: usize, storage: BoolVectorStorage) -> Self {
        Self {
            header,
            nbits,
            storage,
        }
    }

    /// Construct a bool-vector with a pre-built header (used by arena slot
    /// initialization to write header + payload in one store sequence).
    #[inline]
    pub(crate) fn new_with_header(header: VecLikeHeader, nbits: usize, words: Vec<u64>) -> Self {
        let nwords = Self::words_for(nbits);
        assert_eq!(
            words.len(),
            nwords,
            "bool-vector word count does not match its bit count"
        );
        let storage = if nwords <= Self::INLINE_WORDS {
            Self::inline_storage(nbits, &words)
        } else {
            Self::spill_storage(nbits, words.into_boxed_slice())
        };
        Self::build_with_header(header, nbits, storage)
    }

    /// Construct a bool-vector directly from a borrowed word slice with a
    /// pre-built header, avoiding any temporary `Vec<u64>` when `nbits <= 128`.
    #[inline]
    pub(crate) fn from_slice_with_header(
        header: VecLikeHeader,
        nbits: usize,
        words: &[u64],
    ) -> Self {
        let nwords = Self::words_for(nbits);
        assert_eq!(
            words.len(),
            nwords,
            "bool-vector word count does not match its bit count"
        );
        let storage = if nwords <= Self::INLINE_WORDS {
            Self::inline_storage(nbits, words)
        } else {
            Self::spill_storage(nbits, words.into())
        };
        Self::build_with_header(header, nbits, storage)
    }

    /// Whether the bit words are stored inline in this object (`nbits <= 128`).
    #[cfg(test)]
    #[inline]
    pub(crate) fn is_inline(&self) -> bool {
        matches!(self.storage, BoolVectorStorage::Inline(_))
    }

    /// Bytes of external heap backing owned by this bool-vector (`0` when
    /// stored inline, `words.len() * 8` when spilled).
    #[inline]
    pub(crate) fn spill_bytes(&self) -> usize {
        match &self.storage {
            BoolVectorStorage::Inline(_) => 0,
            BoolVectorStorage::Spill(words) => size_of_val(&**words),
        }
    }

    /// The storage words (trailing bits zero).
    #[inline]
    pub fn words(&self) -> &[u64] {
        match &self.storage {
            BoolVectorStorage::Inline(words) => &words[..Self::words_for(self.nbits)],
            BoolVectorStorage::Spill(words) => words,
        }
    }

    /// Bit `index` (`index < nbits`).
    #[inline]
    pub fn get(&self, index: usize) -> bool {
        debug_assert!(index < self.nbits);
        self.words()[index / Self::WORD_BITS] >> (index % Self::WORD_BITS) & 1 != 0
    }

    /// Set bit `index` (`index < nbits`) to `bit`.
    #[inline]
    pub fn set(&mut self, index: usize, bit: bool) {
        BoolVectorMut::new(self.nbits, &mut self.storage).set(index, bit);
    }

    /// GNU's byte `index` of the bit data (bits `8*index .. 8*index+8`,
    /// least significant first): the host-independent view the printer
    /// and `sxhash` use.
    #[inline]
    pub fn byte(&self, index: usize) -> u8 {
        (self.words()[index / 8] >> ((index % 8) * 8)) as u8
    }
}

/// A thread owns its state independently of the live-thread registry.
#[repr(C)]
#[doc(hidden)]
pub struct ThreadObj {
    pub(crate) header: VecLikeHeader,
    pub(crate) payload: crate::heap_types::threading::ThreadPayload,
}

impl ThreadObj {
    pub(crate) fn new(payload: crate::heap_types::threading::ThreadPayload) -> Self {
        Self {
            header: VecLikeHeader::new(VecLikeType::Thread),
            payload,
        }
    }

    pub(crate) fn owned_bytes(&self) -> usize {
        size_of::<Self>().saturating_add(self.payload.backing_bytes())
    }
}

/// A mutex owns its name and recursive native ownership state.
#[repr(C)]
#[doc(hidden)]
pub struct MutexObj {
    pub(crate) header: VecLikeHeader,
    pub(crate) payload: crate::heap_types::threading::MutexPayload,
}

impl MutexObj {
    pub(crate) fn new(payload: crate::heap_types::threading::MutexPayload) -> Self {
        Self {
            header: VecLikeHeader::new(VecLikeType::Mutex),
            payload,
        }
    }

    pub(crate) fn owned_bytes(&self) -> usize {
        size_of::<Self>().saturating_add(self.payload.backing_bytes())
    }
}

/// A condition owns an ordinary traced edge to its associated mutex.
#[repr(C)]
#[doc(hidden)]
pub struct CondVarObj {
    pub(crate) header: VecLikeHeader,
    pub(crate) payload: crate::heap_types::threading::CondVarPayload,
}

impl CondVarObj {
    pub(crate) fn new(payload: crate::heap_types::threading::CondVarPayload) -> Self {
        Self {
            header: VecLikeHeader::new(VecLikeType::CondVar),
            payload,
        }
    }

    pub(crate) fn owned_bytes(&self) -> usize {
        size_of::<Self>().saturating_add(self.payload.backing_bytes())
    }
}

/// Heap-allocated handle for one host-owned video session.
#[repr(C)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) struct VideoObj {
    pub header: VecLikeHeader,
    pub video_id: VideoId,
}

/// Heap-allocated xwidget model object.
///
/// Mirrors GNU `struct xwidget`: Lisp-traced fields come first
/// (`plist`, `type`, `buffer`, `title`, `script_callbacks`), followed by
/// native geometry/lifetime fields.
#[repr(C)]
pub struct XwidgetObj {
    pub header: VecLikeHeader,
    pub plist: TaggedValue,
    pub type_: TaggedValue,
    pub buffer: TaggedValue,
    pub title: TaggedValue,
    pub(crate) script_callbacks: TaggedValue,
    pub height: i32,
    pub width: i32,
    pub xwidget_id: u32,
    /// Browser identity explicitly associated with this GNU xwidget model.
    pub webview_id: WebViewId,
    /// GNU stores `kill_without_query`; query-on-exit returns nil when this is
    /// true and t otherwise.
    pub kill_without_query: bool,
}

/// Heap-allocated xwidget view object.
///
/// GNU's public view object keeps the model and window as Lisp references.
/// Native window-system payload is owned by frontend/backends, not by this VM
/// object.
#[repr(C)]
pub struct XwidgetViewObj {
    pub header: VecLikeHeader,
    pub model: TaggedValue,
    pub window: TaggedValue,
    pub x: i32,
    pub y: i32,
    pub clip_right: i32,
    pub clip_bottom: i32,
    pub clip_top: i32,
    pub clip_left: i32,
    pub(crate) redisplayed: bool,
    pub(crate) hidden: bool,
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq, IntoPrimitive, TryFromPrimitive)]
pub enum SubrDispatchKind {
    Builtin,
    ContextCallable,
    SpecialForm,
}

/// Whether a primitive function has a GNU `Lisp_Subr::intspec`.
///
/// This is intrinsic function-object metadata, not a property of the symbol
/// whose function cell happens to reference the object.  Keeping the state as
/// a closed enum makes a newly constructed or refreshed [`SubrObj`] choose its
/// command classification explicitly.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SubrInteractivity {
    NonInteractive,
    Interactive,
}

impl SubrInteractivity {
    #[inline(always)]
    pub fn is_interactive(self) -> bool {
        matches!(self, Self::Interactive)
    }
}

impl From<bool> for SubrInteractivity {
    fn from(interactive: bool) -> Self {
        if interactive {
            Self::Interactive
        } else {
            Self::NonInteractive
        }
    }
}

#[repr(C)]
pub struct SubrMetadata {
    pub(super) header: VecLikeHeader,
    /// The canonical symbol identity for this primitive function.
    pub(super) sym_id: SymId,
    /// The runtime-local name atom for the subr's public name.
    pub(super) name: NameId,
    /// Minimum number of arguments.
    pub(super) min_args: u16,
    /// Maximum number of arguments (None = unlimited/&rest).
    pub(super) max_args: Option<u16>,
    /// How the evaluator should dispatch this public subr surface.
    pub(super) dispatch_kind: SubrDispatchKind,
    /// GNU `Lisp_Subr::intspec.string` presence, used directly by `commandp`.
    pub(super) interactivity: SubrInteractivity,
}

impl SubrMetadata {
    pub const FIELD_OFFSETS: [usize; 7] = [
        std::mem::offset_of!(Self, header),
        std::mem::offset_of!(Self, sym_id),
        std::mem::offset_of!(Self, name),
        std::mem::offset_of!(Self, min_args),
        std::mem::offset_of!(Self, max_args),
        std::mem::offset_of!(Self, dispatch_kind),
        std::mem::offset_of!(Self, interactivity),
    ];
    /// Pure metadata, not authorization to install or invoke a native entry.
    pub fn new(
        sym_id: SymId,
        name: NameId,
        min_args: u16,
        max_args: Option<u16>,
        dispatch_kind: SubrDispatchKind,
        interactivity: SubrInteractivity,
    ) -> Self {
        Self {
            header: VecLikeHeader::new(VecLikeType::Subr),
            sym_id,
            name,
            min_args,
            max_args,
            dispatch_kind,
            interactivity,
        }
    }
    #[inline(always)]
    pub fn header(&self) -> &VecLikeHeader {
        &self.header
    }
    #[inline(always)]
    pub fn symbol_id(&self) -> SymId {
        self.sym_id
    }
    #[inline(always)]
    pub fn name_id(&self) -> NameId {
        self.name
    }
    #[inline(always)]
    pub fn min_args(&self) -> u16 {
        self.min_args
    }
    #[inline(always)]
    pub fn max_args(&self) -> Option<u16> {
        self.max_args
    }
    #[inline(always)]
    pub fn dispatch_kind(&self) -> SubrDispatchKind {
        self.dispatch_kind
    }
    #[inline(always)]
    pub fn interactivity(&self) -> SubrInteractivity {
        self.interactivity
    }
}

/// Storage for the single upper-selected entry ABI. The collector sees only
/// the actual first metadata subobject, never an invented entry specialization.
#[repr(C)]
pub struct SubrObj<Entry: Copy + 'static> {
    pub(super) metadata: SubrMetadata,
    pub(super) function: Option<Entry>,
}
impl<Entry: Copy + 'static> SubrObj<Entry> {
    pub const METADATA_OFFSET: usize = std::mem::offset_of!(Self, metadata);
    pub const FUNCTION_OFFSET: usize = std::mem::offset_of!(Self, function);
    /// # Safety
    /// The caller is the canonical upper constructor for the sole native entry
    /// specialization. Its metadata names the actual registered/catalog entry
    /// (or the exact pre-install fallback); the initialized payload is Copy,
    /// static, and has the exact size/alignment/offsets of SubrStorageLayout.
    /// Entry refresh obeys the existing selected reader/writer lock and native
    /// registration publication protocol. No competing registration write may
    /// overlap initialization. The tagged object must not outlive its allocation.
    pub unsafe fn new_unchecked(metadata: SubrMetadata, function: Option<Entry>) -> Self {
        Self { metadata, function }
    }
    #[inline(always)]
    pub fn metadata(&self) -> &SubrMetadata {
        &self.metadata
    }
    #[inline(always)]
    pub fn function(&self) -> Option<Entry> {
        self.function
    }
    /// Borrow the native entry without copying its discriminant or payload.
    #[inline(always)]
    pub fn function_ref(&self) -> &Option<Entry> {
        &self.function
    }
}

/// Non-instantiated description of the native allocation footprint.
/// No object is ever cast to this type, and its opaque tail is never read.
#[repr(C)]
pub struct SubrStorageLayout {
    metadata: SubrMetadata,
    entry_abi_words: [usize; 2],
}
impl SubrStorageLayout {
    pub const METADATA_OFFSET: usize = std::mem::offset_of!(Self, metadata);
    pub const ENTRY_OFFSET: usize = std::mem::offset_of!(Self, entry_abi_words);
    pub const fn layout() -> std::alloc::Layout {
        std::alloc::Layout::new::<Self>()
    }
    /// # Safety
    /// The pointer is the unique, detached, heap-owned allocation created with
    /// the asserted canonical subr Layout, not a leaked static or mapped object.
    /// Its fully initialized metadata and Copy entry require no destructor.
    pub(crate) unsafe fn deallocate(ptr: *mut VecLikeHeader) {
        // SAFETY: the owning sweep establishes exclusivity and the allocation
        // layout/no-drop construction invariant; no entry bytes are inspected.
        unsafe {
            std::alloc::dealloc(ptr.cast::<u8>(), Self::layout());
        }
    }
}

/// Heap-allocated arbitrary-precision integer (mirrors GNU
/// `struct Lisp_Bignum` in `src/bignum.h`).
///
/// GNU stores an `mpz_t` directly inside the struct. NeoMacs wraps
/// `malachite::Integer`, a pure-Rust bignum derived from GMP/FLINT
/// algorithms. The GC has no Lisp_Object children to trace — the only
/// owned resource is the `Integer`'s internal limb buffer, which is
/// freed when `Drop` runs in `free_gc_object`.
#[repr(C)]
pub(crate) struct BignumObj {
    pub header: VecLikeHeader,
    pub value: Integer,
}

/// A symbol annotated with its source byte offset.
/// Mirrors GNU `struct Lisp_Symbol_With_Pos` (`lisp.h:958`).
/// Both fields are `TaggedValue` (GC-traced), matching GNU's LISPSIZE=2.
#[repr(C)]
pub struct SymbolWithPosObj {
    pub header: VecLikeHeader,
    /// The bare symbol. Must always be a plain symbol (TAG_SYMBOL).
    pub sym: TaggedValue,
    /// Source byte offset. Must always be a fixnum.
    pub pos: TaggedValue,
}

/// Heap-allocated finalizer object.
///
/// Mirrors GNU `struct Lisp_Finalizer` (`lisp.h`): one traced Lisp slot, the
/// zero-argument `function` to run once the finalizer object itself becomes
/// unreachable. GNU's intrusive prev/next registration list is replaced by
/// the heap-side `finalizer_registry`; mark termination scans it, queues the
/// functions of unmarked finalizers, and re-marks them so they survive the
/// sweep until they have run (errors ignored).
#[repr(C)]
pub(crate) struct FinalizerObj {
    pub header: VecLikeHeader,
    /// Called with zero args after the GC cycle that finds this object
    /// unreachable. Immutable after allocation.
    pub function: TaggedValue,
}

/// Typed construction descriptor for a [`SqliteObj`], mirroring GNU
/// `struct Lisp_Sqlite` (`src/lisp.h`) so database objects never carry a
/// statement pointer.
#[derive(Debug)]
pub enum SqliteObjKind {
    Database {
        db_ptr: usize,
        name: ForeignBytes,
    },
    Statement {
        db_ptr: usize,
        stmt_ptr: usize,
        name: ForeignBytes,
    },
}

/// Heap-allocated SQLite database or statement object.
///
/// The native SQLite resources are owned by the sqlite module's runtime maps;
/// this object is the opaque Lisp identity and carries the handle key, the
/// database/statement discriminator, and the GNU `src/print.c:2110-2124` print
/// metadata (`db`, optional `stmt`, and `name`), mirroring GNU's single
/// `PVEC_SQLITE` tag.
#[repr(C)]
pub struct SqliteObj {
    pub header: VecLikeHeader,
    pub is_statement: bool,
    pub id: i64,
    /// Native `sqlite3 *` address while open, or `0` after `sqlite-close` /
    /// `sqlite-finalize`, matching GNU `XSQLITE(obj)->db`.
    pub db_ptr: AtomicUsize,
    /// Native `sqlite3_stmt *` address for statement objects (`0` for database
    /// objects), preserved after `sqlite-finalize` just like GNU
    /// `XSQLITE(obj)->stmt`.
    pub stmt_ptr: AtomicUsize,
    /// Database name (`:memory:<N>` or expanded file path), matching GNU
    /// `XSQLITE(obj)->name`.
    pub name: ForeignBytes,
}

impl SqliteObj {
    /// Construct a new [`SqliteObj`] from its handle ID and typed kind.
    pub fn new(id: i64, kind: SqliteObjKind) -> Self {
        match kind {
            SqliteObjKind::Database { db_ptr, name } => Self {
                header: VecLikeHeader::new(VecLikeType::Sqlite),
                is_statement: false,
                id,
                db_ptr: AtomicUsize::new(db_ptr),
                stmt_ptr: AtomicUsize::new(0),
                name,
            },
            SqliteObjKind::Statement {
                db_ptr,
                stmt_ptr,
                name,
            } => Self {
                header: VecLikeHeader::new(VecLikeType::Sqlite),
                is_statement: true,
                id,
                db_ptr: AtomicUsize::new(db_ptr),
                stmt_ptr: AtomicUsize::new(stmt_ptr),
                name,
            },
        }
    }

    /// Clear the live `db` pointer when the database is closed or the
    /// statement is finalized, matching GNU `XSQLITE(obj)->db = NULL`.
    pub fn clear_db_ptr(&self) {
        self.db_ptr.store(0, Ordering::Release);
    }

    /// Load the current `db` pointer address (`0` when closed/finalized).
    pub fn db_ptr(&self) -> usize {
        self.db_ptr.load(Ordering::Acquire)
    }

    /// Load the statement pointer address (`0` for database objects).
    pub fn stmt_ptr(&self) -> usize {
        self.stmt_ptr.load(Ordering::Acquire)
    }

    /// Bytes held by the owned `name` allocation.
    pub(crate) fn name_storage_bytes(&self) -> usize {
        self.name.as_bytes().len()
    }

    /// Total owned heap bytes for GC allocation and survivor accounting.
    pub(crate) fn owned_bytes(&self) -> usize {
        std::mem::size_of::<Self>().saturating_add(self.name_storage_bytes())
    }
}

/// Heap-allocated user pointer for dynamic module API.
///
/// Mirrors GNU `struct Lisp_User_Ptr` (`emacs-module.c`).
/// Carries a raw C `void *` pointer plus an optional finalizer.
/// The GC never traces the raw pointer — it calls the finalizer on sweep.
///
/// The finalizer function pointer signature follows GNU Emacs:
/// `void (*fin)(void *ptr)`.
///
/// # Safety
///
/// A registered callback must accept its paired live native payload and obey
/// GNU's module finalizer contract: it cannot interact with Emacs, including
/// through a saved `emacs_env`, Lisp allocation, heap TLS, or evaluator reentry.
/// It must return normally. This applies to both user-pointer and function
/// finalizers. See `docs/lispref/internals.texi`, "Module Function Finalizers",
/// and the module API's prohibition on interaction during garbage collection.
pub(crate) type EmacsFinalizer = Option<unsafe extern "C" fn(*mut std::ffi::c_void)>;

#[repr(C)]
pub struct UserPtrObj {
    pub header: VecLikeHeader,
    /// The raw C pointer owned by the module.
    pub ptr: *mut std::ffi::c_void,
    /// Optional finalizer invoked when the user-ptr is garbage-collected.
    pub finalizer: EmacsFinalizer,
    /// Execution thread affinity for invoking `finalizer`.
    pub thread_affinity: ModuleThreadAffinity,
}

/// Heap-allocated module function for dynamic module API.
///
/// Execution thread affinity for a dynamic module and its functions.
///
/// Most dynamic modules (vterm, sqlite, libgit2, tree-sitter) are pure CPU/IO
/// libraries and run directly on the evaluator thread with zero cross-thread
/// overhead. On macOS GUI sessions, dynamic modules that link main-thread-only
/// Apple UI frameworks (AppKit, WebKit, Cocoa, etc.) run on OS Thread 0 via a
/// cooperative bidirectional trampoline so `Context` and GC remain pinned to
/// the evaluator thread while AppKit/WebKit assertions are satisfied.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ModuleThreadAffinity {
    /// Run directly on the evaluator thread (zero IPC overhead).
    #[default]
    EvaluatorThread = 0,
    /// Run on the OS GUI main thread via the cooperative bidirectional
    /// trampoline whenever a [`MainThreadExecutor`] is attached.
    MainThreadCooperative = 1,
}

/// Mirrors GNU `struct Lisp_Module_Function` (`emacs-module.c`).
/// Stores the C function pointer, closure data, optional finalizer,
/// arity metadata, execution affinity, and Lisp-visible doc/interactive slots.
#[repr(C)]
pub struct ModuleFunctionObj {
    pub header: VecLikeHeader,
    /// Minimum number of required arguments.
    pub min_arity: isize,
    /// Maximum number of arguments (-2 = GNU `emacs_variadic_function`).
    pub max_arity: isize,
    /// The raw C function pointer (emacs_function from emacs-module.h).
    ///
    /// Signature: `emacs_value (*)(emacs_env *env, ptrdiff_t nargs,
    ///                              emacs_value *args, void *data)`.
    pub subr: *const std::ffi::c_void,
    /// User-supplied closure data pointer.
    pub data: *mut std::ffi::c_void,
    /// Optional finalizer invoked when the module-function is GC'd.
    pub finalizer: EmacsFinalizer,
    /// Docstring (Lisp string value).
    pub(crate) documentation: TaggedValue,
    /// Interactive form (Lisp value).
    pub interactive_form: TaggedValue,
    /// Thread affinity inherited from the dynamic module that created this function.
    /// Governs where `subr` executes.
    pub thread_affinity: ModuleThreadAffinity,
    /// Thread affinity for `finalizer`. Initialized to `thread_affinity` and
    /// updated independently by `set_function_finalizer` so attaching a
    /// finalizer from another module never changes where `subr` executes.
    pub finalizer_affinity: ModuleThreadAffinity,
}

impl ModuleFunctionObj {
    /// Return the docstring stored on this module function (a Lisp string or
    /// `nil`), mirroring GNU `module_function_documentation`
    /// (`emacs-module.c:1332`).
    #[inline]
    pub fn documentation(&self) -> TaggedValue {
        self.documentation
    }
}

#[cfg(all(test, feature = "sqlite"))]
#[path = "header/tests/sqlite_finalizer_test.rs"]
mod sqlite_finalizer_tests;
#[cfg(test)]
#[path = "header/tests/header_test.rs"]
mod tests;

impl CondVarObj {
    #[inline]
    #[doc(hidden)]
    pub fn payload(&self) -> &crate::heap_types::threading::CondVarPayload {
        &self.payload
    }
}

impl MutexObj {
    #[inline]
    #[doc(hidden)]
    pub fn payload(&self) -> &crate::heap_types::threading::MutexPayload {
        &self.payload
    }
}

impl ThreadObj {
    #[inline]
    #[doc(hidden)]
    pub fn payload(&self) -> &crate::heap_types::threading::ThreadPayload {
        &self.payload
    }
}
