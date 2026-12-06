//! GEN1 card table (card-mark Stage A, 2026-10-12).
//!
//! One masked byte per 512 bytes of owner address space. A store that may
//! create an old-to-young edge marks the card of its OWNER's start address;
//! the minor collection consults dirty cards. The index wraps at the mask, so
//! two owners 4 GiB apart share a byte: aliasing can only make a card look
//! dirty, never hide an edge. Clean is zero so the table starts as untouched,
//! lazily zero-filled pages.
//!
//! A second level of one byte per 64 KiB chunk (128 cards), right after the
//! cards in the same allocation, is marked with every card and names the
//! chunk's [`ChunkSlot`]. The minor scans the 64 KiB of summaries a word at
//! a time, then visits only the dirty slots and the cons blocks indexed
//! under them: its card work is a fixed table scan plus the dirty chunks,
//! never a walk of the heap's blocks, and the mutator's mark stays two
//! unconditional byte stores.
//!
//! Threading: mutators only ever store [`CARD_DIRTY`] into a byte (idempotent,
//! Relaxed, no read-modify-write); the collector reads and clears bytes only
//! with every mutator stopped.

use std::alloc::{self, Layout};
use std::marker::PhantomData;
use std::mem::size_of;
use std::ptr::NonNull;
use std::rc::Rc;
use std::sync::atomic::{AtomicU8, Ordering};

use rustc_hash::FxHashMap;
use smallvec::SmallVec;

use super::HeapIdentity;
use super::stopped_world_proof::StoppedWorldProof;

/// log2 of the card size: 512 bytes, 32 cons cells.
#[doc(hidden)]
pub const CARD_SHIFT: u32 = 9;
pub(crate) const CARD_BYTES: usize = 1 << CARD_SHIFT;
/// Index bits: 2^23 one-byte cards, an aliasing period of 4 GiB.
pub(crate) const CARD_INDEX_BITS: u32 = 23;
#[doc(hidden)]
pub const CARD_INDEX_MASK: usize = (1 << CARD_INDEX_BITS) - 1;
pub(crate) const CARD_TABLE_BYTES: usize = 1 << CARD_INDEX_BITS;
/// Cons blocks and arena pages are 64 KiB-aligned chunks of 128 cards.
pub(crate) const CHUNK_BYTES: usize = 64 * 1024;
pub(crate) const CHUNK_CARDS: usize = CHUNK_BYTES / CARD_BYTES;
const CHUNK_CARD_WORDS: usize = CHUNK_CARDS / size_of::<u64>();
/// log2 of the cards per chunk: a card index shifted down by this names its
/// chunk's summary byte.
#[doc(hidden)]
pub const CARD_CHUNK_SHIFT: u32 = CHUNK_CARDS.trailing_zeros();
/// The chunk summary bytes start right after the cards.
#[doc(hidden)]
pub const CHUNK_SUMMARY_OFFSET: usize = CARD_TABLE_BYTES;
const CHUNK_SUMMARY_BYTES: usize = CARD_TABLE_BYTES >> CARD_CHUNK_SHIFT;
const _: () = assert!(CHUNK_SUMMARY_BYTES == 1 << u16::BITS);
const _: () = assert!(CHUNK_SUMMARY_OFFSET % 64 == 0);
pub(crate) const CARD_CLEAN: u8 = 0;
#[doc(hidden)]
pub const CARD_DIRTY: u8 = 1;

/// Byte offset, from a `*const TaggedHeap`, of the published card-table base
/// (one unaligned native-endian word in byte Cells after the exclusion words).
#[cfg_attr(not(feature = "jit"), allow(dead_code))]
#[doc(hidden)]
pub const HEAP_JIT_CARD_TABLE: usize = std::mem::offset_of!(super::TaggedHeap, card_table_base_0);

const _: () = {
    let offsets = [
        std::mem::offset_of!(super::TaggedHeap, card_table_base_0),
        std::mem::offset_of!(super::TaggedHeap, card_table_base_1),
        std::mem::offset_of!(super::TaggedHeap, card_table_base_2),
        std::mem::offset_of!(super::TaggedHeap, card_table_base_3),
        std::mem::offset_of!(super::TaggedHeap, card_table_base_4),
        std::mem::offset_of!(super::TaggedHeap, card_table_base_5),
        std::mem::offset_of!(super::TaggedHeap, card_table_base_6),
        std::mem::offset_of!(super::TaggedHeap, card_table_base_7),
    ];
    let mut byte = 0;
    while byte < offsets.len() {
        assert!(offsets[byte] == HEAP_JIT_CARD_TABLE + byte);
        byte += 1;
    }
    // The base follows the exclusion words, so no older offset moved.
    assert!(HEAP_JIT_CARD_TABLE == super::HEAP_JIT_EXCLUSION_LO + 40);
};

/// Mark OWNER_ADDR from a card-table base published outside the heap loan.
/// `base == 0` is a generational-off snapshot and does nothing. The two
/// stores match [`CardTable::mark`]: Relaxed, idempotent, no catalog lock.
#[inline(always)]
/// # Safety
/// `base` must be 0 or the base address of a live `CardTable`.
pub(super) unsafe fn mark_published(base: usize, owner_addr: usize) {
    if base == 0 {
        return;
    }
    let index = card_index(owner_addr);
    let summary = CHUNK_SUMMARY_OFFSET + (index >> CARD_CHUNK_SHIFT);
    // SAFETY: `base` is the card table allocated for this heap. Both indexes
    // are masked into that allocation, which outlives every admitted owner.
    unsafe {
        (*(base as *const AtomicU8).add(index)).store(CARD_DIRTY, Ordering::Relaxed);
        (*(base as *const AtomicU8).add(summary)).store(CARD_DIRTY, Ordering::Relaxed);
    }
}

/// The card of an owner address. Total: any address names exactly one card.
#[inline(always)]
pub(crate) const fn card_index(owner_addr: usize) -> usize {
    (owner_addr >> CARD_SHIFT) & CARD_INDEX_MASK
}

/// One chunk summary byte of the table. Chunks 4 GiB apart share a slot,
/// as their cards share bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct ChunkSlot(u16);

impl ChunkSlot {
    /// The slot of the chunk holding OWNER_ADDR.
    #[inline(always)]
    pub(crate) const fn of(owner_addr: usize) -> Self {
        Self((card_index(owner_addr) >> CARD_CHUNK_SHIFT) as u16)
    }

    /// The index of the slot's first card.
    #[inline(always)]
    const fn first_card(self) -> usize {
        (self.0 as usize) << CARD_CHUNK_SHIFT
    }
}

/// Heap-owned zeroed byte table; its address is fixed for the heap's life.
///
/// Mutator-side writes and single-card queries use [`AtomicU8`] (`Relaxed`) so
/// `&CardTable` is `Sync` and data-race-free. Wide non-atomic word scans and
/// clears are exposed ONLY through [`StoppedCardTableView`] (requiring a live
/// [`StoppedWorldProof`] matching `heap_identity`) and
/// [`CardTable::clear_slot_world_stopped`] (requiring `&mut self` plus that
/// same proof).
pub(crate) struct CardTable {
    bytes: NonNull<AtomicU8>,
    heap_identity: HeapIdentity,
}

// SAFETY: the table is a fixed allocation of atomic bytes; every `&self`
// access without a `StoppedWorldProof` goes through `AtomicU8`, and the
// allocation lives until the owning heap drops it. Wide non-atomic reads and
// clears are gated on `&StoppedWorldProof` for `self.heap_identity`, which
// guarantees all mutators are stopped with happens-before synchronization.
unsafe impl Send for CardTable {}
unsafe impl Sync for CardTable {}

/// Non-escaping, thread-confined, copy-out-only wide view of a [`CardTable`],
/// authorized by a live [`StoppedWorldProof`] for the owning [`TaggedHeap`].
///
/// Two mechanisms together keep plain `&[u64]` reads through this view free of
/// both data races and aliasing UB:
/// - **Other threads:** construction requires `&'a StoppedWorldProof<'stop>`
///   whose `heap_identity()` matches `CardTable::heap_identity`, proving every
///   other thread (mutators, JIT compiled card stores, background workers) is
///   stopped with a happens-before edge from every prior `AtomicU8::store` and
///   cannot write during `'a`.
/// - **Same thread:** this view is `!Send + !Sync + !Clone + !Copy`, keeps its
///   internal slice helpers private and bounded by `&self`, and exposes only
///   pure copy-out methods (`collect_dirty_slots`, `dirty_cards`) that neither
///   return references into the table nor invoke caller callbacks, so no
///   same-thread `mark` / `mark_owner_card` / store can interleave with a live
///   wide slice.
pub(crate) struct StoppedCardTableView<'a> {
    cards: &'a CardTable,
    _not_send_sync: PhantomData<Rc<()>>,
}

static_assertions::assert_not_impl_any!(StoppedCardTableView<'static>: Send, Sync, Clone, Copy);

impl CardTable {
    fn layout() -> Layout {
        Layout::from_size_align(CARD_TABLE_BYTES + CHUNK_SUMMARY_BYTES, 64)
            .expect("card table layout")
    }

    fn alloc_with_identity(heap_identity: HeapIdentity) -> Self {
        let layout = Self::layout();
        // SAFETY: non-zero size; zero is CARD_CLEAN for every byte.
        let raw = unsafe { alloc::alloc_zeroed(layout) };
        let bytes = NonNull::new(raw.cast::<AtomicU8>())
            .unwrap_or_else(|| alloc::handle_alloc_error(layout));
        Self {
            bytes,
            heap_identity,
        }
    }

    /// Construct a card table bound to `heap`'s permanent [`HeapIdentity`].
    /// Requires `generational::CardTableInstallGrant` (constructible only
    /// inside `tagged::gc::generational`) and extracts the identity directly
    /// from `heap`, so no other module can mint a `CardTable` or supply an
    /// arbitrary identity.
    pub(super) fn new_for_heap(
        heap: &super::TaggedHeap,
        _grant: super::generational::CardTableInstallGrant,
    ) -> Self {
        Self::alloc_with_identity(heap.heap_identity())
    }

    /// Test-support constructor for standalone card-table unit tests.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn new_for_test(heap_identity: HeapIdentity) -> Self {
        Self::alloc_with_identity(heap_identity)
    }

    /// The table's fixed address, which compiled cons stores index.
    pub(crate) fn base_addr(&self) -> usize {
        self.bytes.as_ptr() as usize
    }

    const TOTAL_BYTES: usize = CARD_TABLE_BYTES + CHUNK_SUMMARY_BYTES;

    #[inline(always)]
    fn byte(&self, index: usize) -> &AtomicU8 {
        assert!(
            index < Self::TOTAL_BYTES,
            "card table byte index {index} out of bounds ({})",
            Self::TOTAL_BYTES
        );
        // SAFETY: `index < Self::TOTAL_BYTES` is within the live allocation
        // owned by `self`; every `&self` access without a `StoppedWorldProof`
        // uses `AtomicU8`.
        unsafe { &*self.bytes.as_ptr().add(index) }
    }

    #[inline(always)]
    fn summary(&self, slot: ChunkSlot) -> &AtomicU8 {
        self.byte(CHUNK_SUMMARY_OFFSET + slot.0 as usize)
    }

    /// Mark the card of OWNER_ADDR and its chunk's summary. Mutator side:
    /// two Relaxed byte stores.
    #[inline(always)]
    pub(crate) fn mark(&self, owner_addr: usize) {
        self.byte(card_index(owner_addr))
            .store(CARD_DIRTY, Ordering::Relaxed);
        self.summary(ChunkSlot::of(owner_addr))
            .store(CARD_DIRTY, Ordering::Relaxed);
    }

    #[inline]
    pub(crate) fn is_dirty(&self, owner_addr: usize) -> bool {
        self.byte(card_index(owner_addr)).load(Ordering::Relaxed) != CARD_CLEAN
    }

    /// Open a read-only wide-word view of this card table, authorized by a
    /// live [`StoppedWorldProof`] for the owning heap.
    ///
    /// # Panics
    /// Panics if `stopped` belongs to a different [`HeapIdentity`].
    #[inline]
    pub(crate) fn world_stopped_view<'a, 'stop>(
        &'a self,
        stopped: &'a StoppedWorldProof<'stop>,
    ) -> StoppedCardTableView<'a> {
        assert_eq!(
            stopped.heap_identity(),
            self.heap_identity,
            "CardTable::world_stopped_view: StoppedWorldProof belongs to a different TaggedHeap"
        );
        StoppedCardTableView {
            cards: self,
            _not_send_sync: PhantomData,
        }
    }

    /// Clean SLOT's summary and all 128 of its cards with every mutator
    /// stopped. Taking `&mut self` statically excludes any live
    /// [`StoppedCardTableView`] borrow, while `stopped` guarantees all
    /// mutators of this heap are stopped with happens-before synchronization.
    ///
    /// # Panics
    /// Panics if `stopped` belongs to a different [`HeapIdentity`].
    #[inline]
    pub(crate) fn clear_slot_world_stopped(
        &mut self,
        stopped: &StoppedWorldProof<'_>,
        slot: ChunkSlot,
    ) {
        assert_eq!(
            stopped.heap_identity(),
            self.heap_identity,
            "CardTable::clear_slot_world_stopped: StoppedWorldProof belongs to a different TaggedHeap"
        );
        let summary_offset = CHUNK_SUMMARY_OFFSET + slot.0 as usize;
        let first_card = slot.first_card();
        debug_assert!(summary_offset < Self::TOTAL_BYTES);
        debug_assert!(first_card + CHUNK_CARDS <= CARD_TABLE_BYTES);
        // SAFETY:
        // - Both `summary_offset` and `first_card..first_card + CHUNK_CARDS`
        //   lie within the live allocation owned by `self`.
        // - `stopped` (`&StoppedWorldProof` matching `self.heap_identity`) is
        //   the synchronization invariant that excludes every raw-pointer
        //   mutator/JIT alias (`TaggedHeap::card_table_base_0..7`,
        //   `ConsCatalog.card_base`, and Cranelift JIT plain stores in
        //   `emit_card_mark`), establishing a happens-before edge from all
        //   prior card marks and synchronizing-with any mark after the stop
        //   ends.
        // - `&mut self` additionally excludes any live Rust `&CardTable` or
        //   `StoppedCardTableView` borrow on the collector thread.
        unsafe {
            let base = self.bytes.as_ptr().cast::<u8>();
            *base.add(summary_offset) = CARD_CLEAN;
            std::ptr::write_bytes(base.add(first_card), CARD_CLEAN, CHUNK_CARDS);
        }
    }

    /// Clean one card, leaving its chunk summary dirty (tests: the collector
    /// cleans whole chunks).
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn clear(&self, owner_addr: usize) {
        self.byte(card_index(owner_addr))
            .store(CARD_CLEAN, Ordering::Relaxed);
    }
}

impl<'a> StoppedCardTableView<'a> {
    /// All 8,192 summary words (64 KiB, 64-byte aligned). Byte `k` of word `w`
    /// in little-endian order is summary slot `8 * w + k`.
    ///
    /// Private and tied to `&self` (never `'a`): only copy-out methods on
    /// `StoppedCardTableView` may read through this slice, so no same-thread
    /// card mark can execute while the shared slice is live.
    #[inline(always)]
    fn summary_words(&self) -> &[u64] {
        const SUMMARY_WORDS: usize = CHUNK_SUMMARY_BYTES / size_of::<u64>();
        // SAFETY:
        // - `self.cards.bytes` is 64-byte aligned with length `TOTAL_BYTES`,
        //   and `CHUNK_SUMMARY_OFFSET` is 64-byte aligned (compile-time
        //   asserted), so `bytes + CHUNK_SUMMARY_OFFSET` is aligned for `u64`
        //   and covers `SUMMARY_WORDS` initialized `u64` words.
        // - Construction of `StoppedCardTableView` required a live
        //   `&'a StoppedWorldProof` for `self.cards.heap_identity`, excluding
        //   all other threads' mutator/JIT writes with happens-before
        //   synchronization.
        // - This helper is private and only called inside pure copy-out
        //   methods that neither invoke callbacks nor mark cards, excluding
        //   same-thread writes while the slice is live.
        unsafe {
            std::slice::from_raw_parts(
                self.cards
                    .bytes
                    .as_ptr()
                    .cast_const()
                    .add(CHUNK_SUMMARY_OFFSET)
                    .cast::<u64>(),
                SUMMARY_WORDS,
            )
        }
    }

    /// The 16 card words (128 card bytes, 64-byte aligned) of `slot`.
    ///
    /// Private and tied to `&self` (never `'a`); see `summary_words`.
    #[inline(always)]
    fn card_words(&self, slot: ChunkSlot) -> &[u64; CHUNK_CARD_WORDS] {
        let first_card = slot.first_card();
        debug_assert!(first_card + CHUNK_CARDS <= CARD_TABLE_BYTES);
        // SAFETY: `first_card` is a multiple of `CHUNK_CARDS` (128), so
        // `bytes + first_card` is 64-byte aligned and in bounds for
        // `[u64; CHUNK_CARD_WORDS]`; cross-thread and same-thread exclusion as
        // in `summary_words`.
        unsafe {
            &*self
                .cards
                .bytes
                .as_ptr()
                .cast_const()
                .add(first_card)
                .cast::<[u64; CHUNK_CARD_WORDS]>()
        }
    }

    /// The 128 card bytes of SLOT, or `None` when every one is clean, packed
    /// into sixteen little-endian words.
    #[inline]
    pub(crate) fn dirty_cards(&self, slot: ChunkSlot) -> Option<ChunkCards> {
        let raw = *self.card_words(slot);
        let mut packed = [0u64; CHUNK_CARD_WORDS];
        let mut any = 0u64;
        for (dst, word) in packed.iter_mut().zip(raw) {
            let le = u64::from_le(word);
            *dst = le;
            any |= le;
        }
        if any == 0 {
            return None;
        }
        Some(ChunkCards(packed))
    }

    /// Append every slot whose summary is dirty to OUT, in slot order. The
    /// 64 KiB of summaries are scanned a 64-byte cache line (eight `u64`
    /// words) at a time under the world-stopped proof.
    pub(crate) fn collect_dirty_slots(&self, out: &mut Vec<ChunkSlot>) {
        self.collect_dirty_slots_in_lines(0..CHUNK_SUMMARY_BYTES / 64, out);
    }

    /// Scan summary cache lines `lines` (each 64 summary bytes = 8 `u64`
    /// words). Factored out so Miri can exercise the exact production wide
    /// summary-scan loop on a bounded line range.
    pub(super) fn collect_dirty_slots_in_lines(
        &self,
        lines: std::ops::Range<usize>,
        out: &mut Vec<ChunkSlot>,
    ) {
        const WORD_BYTES: usize = size_of::<u64>();
        const LINE_WORDS: usize = 8;
        const LINE_BYTES: usize = LINE_WORDS * WORD_BYTES;
        let summary = self.summary_words();
        let total_lines = summary.len() / LINE_WORDS;
        assert!(
            lines.end <= total_lines,
            "summary line range {lines:?} exceeds {total_lines}"
        );
        let slice = &summary[lines.start * LINE_WORDS..lines.end * LINE_WORDS];
        for (rel_idx, chunk) in slice.chunks_exact(LINE_WORDS).enumerate() {
            // Unrolled 64-byte cache-line OR-reduction: LLVM lowers this to
            // wide vector loads + OR/PTEST with zero branches on clean lines.
            let line: &[u64; LINE_WORDS] = chunk.try_into().expect("chunks_exact(8)");
            let any = (line[0] | line[1])
                | (line[2] | line[3])
                | (line[4] | line[5])
                | (line[6] | line[7]);
            if any != 0 {
                push_dirty_line_slots(line, (lines.start + rel_idx) * LINE_BYTES, out);
            }
        }
    }

    /// Every slot whose summary is dirty, in slot order.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn dirty_slots(&self) -> Vec<ChunkSlot> {
        let mut slots = Vec::new();
        self.collect_dirty_slots(&mut slots);
        slots
    }
}

/// Outlined dirty-line extraction so the hot 64 KiB summary scan loop stays
/// branchless and free of `Vec::push` register pressure on clean lines.
#[cold]
#[inline(never)]
fn push_dirty_line_slots(line: &[u64; 8], line_base: usize, out: &mut Vec<ChunkSlot>) {
    const WORD_BYTES: usize = size_of::<u64>();
    for (word_idx, &raw_word) in line.iter().enumerate() {
        let mut bytes = u64::from_le(raw_word);
        while bytes != 0 {
            let byte = bytes.trailing_zeros() as usize / 8;
            bytes &= !(0xff << (byte * 8));
            out.push(ChunkSlot((line_base + word_idx * WORD_BYTES + byte) as u16));
        }
    }
}

/// A copy of one chunk's card bytes with at least one dirty card.
#[derive(Clone, Copy)]
pub(crate) struct ChunkCards([u64; CHUNK_CARD_WORDS]);

impl ChunkCards {
    /// The byte offset from the chunk base of every dirty card, in address
    /// order; clean words are skipped eight cards at a time.
    #[inline]
    pub(crate) fn dirty_offsets(self) -> impl Iterator<Item = usize> {
        self.0
            .into_iter()
            .enumerate()
            .flat_map(|(word_index, mut bytes)| {
                // Byte k of the word is card 8 * word_index + k in memory order.
                std::iter::from_fn(move || {
                    if bytes == 0 {
                        return None;
                    }
                    let byte = bytes.trailing_zeros() as usize / 8;
                    bytes &= !(0xff << (byte * 8));
                    Some((word_index * size_of::<u64>() + byte) << CARD_SHIFT)
                })
            })
    }
}

/// The collector's index of chunk slots: which cons blocks share each one,
/// and the slots found dirty by the last scan.
#[derive(Default)]
pub(crate) struct CardSlots {
    blocks: FxHashMap<ChunkSlot, SmallVec<[usize; 1]>>,
    /// Sorted and duplicate-free.
    dirty: Vec<ChunkSlot>,
}

impl CardSlots {
    /// Cold catalog shell validation; no installed blocks or dirty work.
    #[cold]
    pub(in crate::tagged::gc) fn is_empty(&self) -> bool {
        self.blocks.is_empty() && self.dirty.is_empty()
    }

    /// Register the cons block at BASE under its slot.
    pub(crate) fn insert_block(&mut self, base: usize) {
        self.blocks
            .entry(ChunkSlot::of(base))
            .or_default()
            .push(base);
    }

    /// Re-register exactly BASES, after blocks were released.
    pub(crate) fn rebuild(&mut self, bases: impl IntoIterator<Item = usize>) {
        self.blocks.clear();
        for base in bases {
            self.insert_block(base);
        }
    }

    /// The bases of the cons blocks whose chunk uses SLOT.
    pub(crate) fn blocks(&self, slot: ChunkSlot) -> &[usize] {
        self.blocks.get(&slot).map_or(&[], |bases| bases.as_slice())
    }

    /// Replace `dirty` with the slots CARDS reports dirty now, under a live
    /// world-stopped card-table view.
    pub(crate) fn scan(&mut self, cards: &StoppedCardTableView<'_>) {
        self.dirty.clear();
        cards.collect_dirty_slots(&mut self.dirty);
    }

    pub(crate) fn dirty(&self) -> &[ChunkSlot] {
        &self.dirty
    }

    /// Hand the dirty slots to the caller, which cleans them.
    pub(crate) fn take_dirty(&mut self) -> Vec<ChunkSlot> {
        std::mem::take(&mut self.dirty)
    }
}

impl Drop for CardTable {
    fn drop(&mut self) {
        // SAFETY: allocated in `new` with the same layout.
        unsafe { alloc::dealloc(self.bytes.as_ptr().cast(), Self::layout()) };
    }
}
