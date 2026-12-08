//! GEN1 card marking covers conses only: a cons store marks its owner's
//! card, which the stop-all reset cleans with every cons card. Slot owners
//! (vectors, records, Box objects) stay on the remembered set, precisely.

use super::card_table::{CARD_INDEX_MASK, CARD_SHIFT, CardTable, ChunkSlot, card_index};
use super::*;
use crate::heap_types::LispString;
use crate::value::scratch_bridge::{
    push_scratch_gc_root, restore_scratch_gc_roots, save_scratch_gc_roots,
};
use crate::value::{HashTableTest, LispHashTable};
use std::panic::{AssertUnwindSafe, catch_unwind};

struct ScratchRoots(usize);

impl ScratchRoots {
    fn new() -> Self {
        Self(save_scratch_gc_roots())
    }

    fn keep(&self, value: TaggedValue) {
        push_scratch_gc_root(value);
    }
}

impl Drop for ScratchRoots {
    fn drop(&mut self) {
        restore_scratch_gc_roots(self.0);
    }
}

fn verified_heap() -> TaggedHeap {
    let mut heap = TaggedHeap::new();
    // SAFETY: serial fixture heap; the caller holds the only heap view and no
    // collector or compiled leaf runs.
    heap.generational.verify = true;
    heap.partition_dump = false;
    heap.dump_blackened = false;
    // SAFETY: serial fixture; the heap is exclusively borrowed by the test
    // thread and no other mutator or compiled leaf runs across the publication.
    unsafe { heap.publish_barrier_window() };
    heap
}

fn minor(heap: &mut TaggedHeap, roots: &[TaggedValue]) {
    heap.begin_minor_collection_for_test().unwrap();
    for &root in roots {
        heap.seed_root(root);
    }
    heap.complete_minor_collection_for_test();
    heap.finish_incremental_sweep_now_for_test();
}

fn card_addr(owner: TaggedValue) -> usize {
    TaggedHeap::owner_card_addr(owner).expect("heap owner")
}

#[test]
fn card_index_masks_and_aliases_without_losing_marks() {
    let heap = TaggedHeap::new();
    let cards = CardTable::new_for_test(heap.heap_identity());
    let base = 0x7f00_0000_0000usize;
    assert_eq!(card_index(base), card_index(base + (1 << CARD_SHIFT) - 1));
    assert_ne!(card_index(base), card_index(base + (1 << CARD_SHIFT)));
    let alias = base + ((CARD_INDEX_MASK + 1) << CARD_SHIFT);
    assert_eq!(card_index(base), card_index(alias));
    assert!(!cards.is_dirty(base));
    cards.mark(alias);
    assert!(
        cards.is_dirty(base),
        "an alias can only make a card look dirty"
    );
    cards.clear(base);
    assert!(!cards.is_dirty(alias));
}

fn dirty_offsets(cards: &CardTable, stopped: &StoppedWorldProof<'_>, chunk: usize) -> Vec<usize> {
    cards
        .world_stopped_view(stopped)
        .dirty_cards(ChunkSlot::of(chunk))
        .map_or_else(Vec::new, |cards| cards.dirty_offsets().collect())
}

#[test]
fn chunk_walk_sees_every_card_of_its_chunk_only() {
    use super::card_table::{CARD_BYTES, CHUNK_BYTES};
    let mut heap = TaggedHeap::new();
    let cards = CardTable::new_for_test(heap.heap_identity());
    let chunk = 0x7f00_0001_0000usize;
    // SAFETY: serial fixture heap with sole ownership; no other mutator exists.
    unsafe {
        StoppedWorldProof::with_stopped_world(&mut heap, |_heap, stopped| {
            assert!(dirty_offsets(&cards, stopped, chunk).is_empty());
        });
    }
    for offset in [0, CARD_BYTES * 7, CARD_BYTES * 8, CHUNK_BYTES - CARD_BYTES] {
        cards.mark(chunk + offset + 16);
        // SAFETY: serial fixture heap with sole ownership; no other mutator exists.
        unsafe {
            StoppedWorldProof::with_stopped_world(&mut heap, |_heap, stopped| {
                assert_eq!(
                    dirty_offsets(&cards, stopped, chunk),
                    [offset],
                    "offset {offset}"
                );
                assert!(dirty_offsets(&cards, stopped, chunk + CHUNK_BYTES).is_empty());
                assert!(dirty_offsets(&cards, stopped, chunk - CHUNK_BYTES).is_empty());
            });
        }
        cards.clear(chunk + offset);
        // SAFETY: serial fixture heap with sole ownership; no other mutator exists.
        unsafe {
            StoppedWorldProof::with_stopped_world(&mut heap, |_heap, stopped| {
                assert!(dirty_offsets(&cards, stopped, chunk).is_empty());
            });
        }
    }
}

#[test]
fn chunk_walk_visits_dirty_cards_in_address_order() {
    use super::card_table::{CARD_BYTES, CHUNK_CARDS};
    let mut heap = TaggedHeap::new();
    let cards = CardTable::new_for_test(heap.heap_identity());
    let chunk = 0x7f00_0002_0000usize;
    let dirty: Vec<usize> = (0..CHUNK_CARDS)
        .filter(|card| card % 3 == 0 || card % 8 == 7)
        .map(|card| card * CARD_BYTES)
        .collect();
    for &offset in dirty.iter().rev() {
        cards.mark(chunk + offset);
    }
    // SAFETY: serial fixture heap with sole ownership; no other mutator exists.
    unsafe {
        StoppedWorldProof::with_stopped_world(&mut heap, |_heap, stopped| {
            assert_eq!(dirty_offsets(&cards, stopped, chunk), dirty);
        });
    }
}

#[derive(Clone, Copy, Debug)]
enum OwnerClass {
    Cons,
    ArenaVector,
    BoxHashTable,
}

fn store_young_child(owner: TaggedValue, class: OwnerClass, child: TaggedValue) {
    match class {
        OwnerClass::Cons => assert!(crate::tagged::mutate::set_cons_car(owner, child)),
        OwnerClass::ArenaVector => {
            assert!(crate::tagged::mutate::set_vector_slot(owner, 0, child))
        }
        OwnerClass::BoxHashTable => {
            crate::tagged::mutate::with_hash_table_mut(owner, |table| {
                table.insert(
                    TaggedValue::T.to_hash_key(&HashTableTest::Eq),
                    TaggedValue::T,
                    child,
                );
            })
            .expect("hash table owner");
        }
    }
}

fn owner_survives_a_minor_through_its_card_or_its_log(class: OwnerClass) {
    let mut heap = verified_heap();
    set_tagged_heap(&mut heap);
    let roots = ScratchRoots::new();
    let owner = match class {
        OwnerClass::Cons => heap.alloc_cons(TaggedValue::NIL, TaggedValue::NIL),
        OwnerClass::ArenaVector => heap.alloc_vector(vec![TaggedValue::NIL]),
        OwnerClass::BoxHashTable => heap.alloc_hash_table(LispHashTable::new(HashTableTest::Eq)),
    };
    roots.keep(owner);
    minor(&mut heap, &[owner]);
    assert!(heap.value_is_old_for_test(owner));
    assert!(!heap.owner_card_is_dirty(card_addr(owner)));

    let child = heap.alloc_string(LispString::from_utf8("card-young-child"));
    store_young_child(owner, class, child);
    // A cons store marks the card alone; slot owners log and mark nothing.
    let carded = matches!(class, OwnerClass::Cons);
    let logged: &[TaggedValue] = if carded { &[] } else { &[owner] };
    assert_eq!(heap.current_mutator_gc().remset, logged, "{class:?}");
    assert_eq!(
        heap.owner_card_is_dirty(card_addr(owner)),
        carded,
        "{class:?}"
    );

    // Verify mode checks every logged owner's card before promotion.
    minor(&mut heap, &[owner]);
    assert!(
        heap.value_is_old_for_test(child),
        "{class:?}: child survived"
    );
    assert!(
        !heap.owner_card_is_dirty(card_addr(owner)),
        "{class:?}: the reset clears the card with the logged bit"
    );
    store_young_child(
        owner,
        class,
        heap.alloc_cons(TaggedValue::T, TaggedValue::NIL),
    );
    assert_eq!(
        heap.owner_card_is_dirty(card_addr(owner)),
        carded,
        "{class:?}: re-marked"
    );
    if !carded {
        assert_eq!(
            heap.current_mutator_gc().remset,
            [owner],
            "{class:?}: re-logged"
        );
    }
}

#[test]
fn old_cons_keeps_a_dirty_card_until_the_reset() {
    owner_survives_a_minor_through_its_card_or_its_log(OwnerClass::Cons);
}

#[test]
fn old_arena_vector_logs_without_a_card() {
    owner_survives_a_minor_through_its_card_or_its_log(OwnerClass::ArenaVector);
}

#[test]
fn old_box_owner_logs_without_a_card() {
    owner_survives_a_minor_through_its_card_or_its_log(OwnerClass::BoxHashTable);
}

#[test]
fn verify_mode_rejects_an_old_cons_edge_with_a_clean_card() {
    let mut heap = verified_heap();
    set_tagged_heap(&mut heap);
    let roots = ScratchRoots::new();
    let owner = heap.alloc_cons(TaggedValue::NIL, TaggedValue::NIL);
    roots.keep(owner);
    minor(&mut heap, &[owner]);
    assert!(heap.value_is_old_for_test(owner));
    let child = heap.alloc_cons(TaggedValue::T, TaggedValue::NIL);
    // The window path remembers an old cons by its card alone; the minor
    // would reach the young child only through that card.
    heap.remember_owner(owner);
    unsafe { (*(owner.xcons_ptr() as *mut ConsCell)).store_car_for_gc_test(child) };
    assert!(heap.current_mutator_gc().remset.is_empty());
    assert!(heap.owner_card_is_dirty_for_test(owner));
    heap.card_table()
        .expect("GEN1 built the table")
        .clear(card_addr(owner));
    heap.begin_minor_collection_for_test().unwrap();
    heap.seed_root(owner);
    // A second root keeps the child marked, so the missed-child check passes
    // and the card check alone must reject the edge the next minor would miss.
    heap.seed_root(child);
    let panic = catch_unwind(AssertUnwindSafe(|| {
        heap.complete_minor_collection_for_test()
    }))
    .expect_err("an old cons edge behind a clean card must fail verification");
    let message = panic
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| panic.downcast_ref::<&str>().copied())
        .unwrap_or("");
    assert!(message.contains("clean card"), "{message}");
}

/// S2: the minor traces old owners through their dirty cards, not the R log.
/// An old neighbour in the same card is scanned even though only its
/// sibling was logged; an old cons on a clean card is not a root.
#[test]
fn minor_traces_every_old_cell_of_a_dirty_card() {
    let mut heap = verified_heap();
    set_tagged_heap(&mut heap);
    let roots = ScratchRoots::new();
    let logged = heap.alloc_cons(TaggedValue::NIL, TaggedValue::NIL);
    let neighbour = heap.alloc_cons(TaggedValue::NIL, TaggedValue::NIL);
    roots.keep(logged);
    roots.keep(neighbour);
    minor(&mut heap, &[logged, neighbour]);
    assert_eq!(
        card_index(card_addr(logged)),
        card_index(card_addr(neighbour))
    );
    assert!(heap.value_is_old_for_test(neighbour));

    let logged_child = heap.alloc_string(LispString::from_utf8("logged-child"));
    store_young_child(logged, OwnerClass::Cons, logged_child);
    // An unbarriered store into the neighbour: only the shared card covers it.
    let hidden_child = heap.alloc_string(LispString::from_utf8("card-only-child"));
    unsafe { (*(neighbour.xcons_ptr() as *mut ConsCell)).store_car_for_gc_test(hidden_child) };
    assert!(
        heap.current_mutator_gc().remset.is_empty(),
        "cons stores only mark"
    );

    // The verifying minor would panic if the neighbour's child were missed.
    minor(&mut heap, &[logged, neighbour]);
    assert!(
        heap.value_is_old_for_test(hidden_child),
        "the dirty card scanned the neighbour"
    );
    assert!(heap.value_is_old_for_test(logged_child));
    assert!(!heap.owner_card_is_dirty(card_addr(logged)));
}

/// S2: the old-bitmap word selection reads each card's own half of its
/// word. Only the cells of odd 32-cell cards (plus the last allocated cell)
/// stay old, so a card reading its neighbour's half finds no old cell there
/// and the verifying minor loses their young children.
#[test]
fn minor_reaches_young_children_of_every_card_of_a_block() {
    let mut heap = verified_heap();
    set_tagged_heap(&mut heap);
    let roots = ScratchRoots::new();
    let cells: Vec<TaggedValue> = (0..150)
        .map(|_| heap.alloc_cons(TaggedValue::NIL, TaggedValue::NIL))
        .collect();
    let owners: Vec<TaggedValue> = cells
        .iter()
        .copied()
        .filter(|&cell| {
            let index = ConsBlock::index_of_ptr(cell.xcons_ptr());
            (index / 32) % 2 == 1 || cell.bits() == cells[149].bits()
        })
        .collect();
    assert!(owners.len() > 32);
    for &owner in &owners {
        roots.keep(owner);
    }
    minor(&mut heap, &owners);
    let children: Vec<TaggedValue> = owners
        .iter()
        .map(|&owner| {
            let child = heap.alloc_cons(TaggedValue::T, TaggedValue::NIL);
            store_young_child(owner, OwnerClass::Cons, child);
            child
        })
        .collect();
    minor(&mut heap, &owners);
    for (i, &child) in children.iter().enumerate() {
        assert!(heap.value_is_old_for_test(child), "owner {i}");
    }
}

/// The dirty-card cons walk skips children that are old cells of the same
/// block (list spines) without pushing them; anything else is pushed.
#[test]
fn same_block_old_cells_are_skipped_children() {
    let mut heap = verified_heap();
    set_tagged_heap(&mut heap);
    let roots = ScratchRoots::new();
    let old = heap.alloc_cons(TaggedValue::NIL, TaggedValue::NIL);
    roots.keep(old);
    minor(&mut heap, &[old]);
    let young = heap.alloc_cons(TaggedValue::NIL, TaggedValue::NIL);
    let float = heap.alloc_float(2.5);
    let block = |cell: TaggedValue| {
        let base = ConsBlock::block_base_for_ptr(cell.xcons_ptr());
        heap.cons_blocks
            .iter()
            .find(|block| block.base_addr() == base)
            .expect("owned cell")
    };
    assert!(block(old).holds_old_cell(old));
    assert!(!block(young).holds_old_cell(young));
    assert!(!block(old).holds_old_cell(TaggedValue::fixnum(7)));
    assert!(!block(old).holds_old_cell(float));
}

/// A mark dirties its card and its chunk's summary; the summary scan finds
/// exactly the dirty chunks, and a cleaned slot is clean again.
#[test]
fn summary_scan_finds_exactly_the_dirty_chunks() {
    use super::card_table::{CARD_BYTES, CHUNK_BYTES};
    let mut heap = TaggedHeap::new();
    let mut cards = CardTable::new_for_test(heap.heap_identity());
    let chunk = 0x7f00_0000_0000usize;
    let neighbour = chunk + CHUNK_BYTES;
    let far = chunk + 4093 * CHUNK_BYTES;
    // SAFETY: serial fixture heap with sole ownership; no other mutator exists.
    unsafe {
        StoppedWorldProof::with_stopped_world(&mut heap, |_heap, stopped| {
            assert!(cards.world_stopped_view(stopped).dirty_slots().is_empty());
        });
    }
    cards.mark(chunk + 5 * CARD_BYTES);
    cards.mark(chunk + 9 * CARD_BYTES);
    cards.mark(far + 3 * CARD_BYTES);
    let mut expected = vec![ChunkSlot::of(chunk), ChunkSlot::of(far)];
    expected.sort();
    // SAFETY: serial fixture heap with sole ownership; no other mutator exists.
    unsafe {
        StoppedWorldProof::with_stopped_world(&mut heap, |_heap, stopped| {
            assert_eq!(
                dirty_offsets(&cards, stopped, chunk),
                [5 * CARD_BYTES, 9 * CARD_BYTES]
            );
            assert!(
                dirty_offsets(&cards, stopped, neighbour).is_empty(),
                "one slot per chunk"
            );
            assert_eq!(cards.world_stopped_view(stopped).dirty_slots(), expected);
            cards.clear_slot_world_stopped(stopped, ChunkSlot::of(chunk));
            assert!(dirty_offsets(&cards, stopped, chunk).is_empty());
            assert!(!cards.is_dirty(chunk + 5 * CARD_BYTES));
            assert_eq!(
                cards.world_stopped_view(stopped).dirty_slots(),
                [ChunkSlot::of(far)]
            );
        });
    }
}

/// Chunks 4 GiB apart share a slot, so the slot index keeps every block
/// of a slot: the minor scans the shared cards against each of them.
#[test]
fn aliased_chunks_share_a_slot_and_both_are_indexed() {
    use super::card_table::{CARD_INDEX_MASK, CARD_SHIFT, CHUNK_BYTES, CardSlots};
    let mut heap = TaggedHeap::new();
    let chunk = 0x7f00_0000_0000usize;
    let alias = chunk + ((CARD_INDEX_MASK + 1) << CARD_SHIFT);
    assert_eq!(ChunkSlot::of(chunk), ChunkSlot::of(alias));
    let mut slots = CardSlots::default();
    slots.insert_block(chunk);
    slots.insert_block(alias);
    slots.insert_block(chunk + CHUNK_BYTES);
    assert_eq!(slots.blocks(ChunkSlot::of(chunk)), [chunk, alias]);
    slots.rebuild([alias]);
    assert_eq!(slots.blocks(ChunkSlot::of(chunk)), [alias]);
    assert!(slots.blocks(ChunkSlot::of(chunk + CHUNK_BYTES)).is_empty());
    let cards = CardTable::new_for_test(heap.heap_identity());
    cards.mark(alias + 16);
    cards.mark(chunk + CHUNK_BYTES);
    // SAFETY: serial fixture heap with sole ownership; no other mutator exists.
    unsafe {
        StoppedWorldProof::with_stopped_world(&mut heap, |_heap, stopped| {
            let view = cards.world_stopped_view(stopped);
            slots.scan(&view);
        });
    }
    assert_eq!(
        slots.dirty(),
        [ChunkSlot::of(chunk), ChunkSlot::of(chunk + CHUNK_BYTES)]
    );
    assert_eq!(slots.take_dirty().len(), 2);
    assert!(slots.dirty().is_empty());
}

/// Concurrent `&CardTable` access (`mark` + `is_dirty`) stays data-race-free
/// under `Sync`; wide non-atomic reads/clears are no longer reachable without
/// `&StoppedWorldProof`.
#[test]
fn concurrent_mark_with_is_dirty_is_data_race_free() {
    use super::card_table::{CARD_BYTES, CHUNK_BYTES};
    use std::sync::{Arc, Barrier};

    let heap = TaggedHeap::new();
    let cards = Arc::new(CardTable::new_for_test(heap.heap_identity()));
    let chunk = 0x7f00_0000_0000usize;
    let start = Arc::new(Barrier::new(2));

    let writer_iters = if cfg!(miri) { 8 } else { 64 };
    let reader_iters = if cfg!(miri) { 8 } else { 64 };

    let writer = {
        let cards = Arc::clone(&cards);
        let start = Arc::clone(&start);
        std::thread::spawn(move || {
            start.wait();
            for iter in 0..writer_iters {
                cards.mark(chunk + (iter % 8) * CARD_BYTES);
                cards.mark(chunk + CHUNK_BYTES + (iter % 4) * CARD_BYTES);
            }
        })
    };

    start.wait();
    for iter in 0..reader_iters {
        let _ = cards.is_dirty(chunk + (iter % 8) * CARD_BYTES);
        let _ = cards.is_dirty(chunk + CHUNK_BYTES + (iter % 4) * CARD_BYTES);
    }
    writer.join().expect("card writer thread");
}

/// Exercises the exact production world-stopped card protocol across two stop
/// rounds under Miri (Stacked Borrows + Tree Borrows + data-race detector) and
/// TSan:
///   mutator `AtomicU8::store(Relaxed)` via `mark_published`
///   -> stop-protocol happens-before (`Barrier`)
///   -> collector `StoppedWorldProof` -> `StoppedCardTableView` wide `&[u64]`
///      summary scan + `dirty_cards` -> `clear_slot_world_stopped` (`write_bytes`)
///   -> resume happens-before (`Barrier`)
///   -> mutator marks the SAME cards again -> second stop wide scan + clear.
#[test]
fn world_stopped_wide_scan_dirty_cards_and_clear_after_mutator_marks() {
    use super::card_table::{CARD_BYTES, CHUNK_BYTES, mark_published};
    use std::sync::{Arc, Barrier};

    let mut heap = TaggedHeap::new();
    let base = heap
        .card_table()
        .expect("TaggedHeap installs CardTable")
        .base_addr();
    let chunk0 = 0x7f00_0000_0000usize;
    let chunk1 = chunk0 + CHUNK_BYTES;
    let slot0 = ChunkSlot::of(chunk0);
    let slot1 = ChunkSlot::of(chunk1);

    let stop_enter = Arc::new(Barrier::new(2));
    let stop_exit = Arc::new(Barrier::new(2));

    let mutator = {
        let stop_enter = Arc::clone(&stop_enter);
        let stop_exit = Arc::clone(&stop_exit);
        std::thread::spawn(move || {
            // Round 1: mark cards in chunk0 and chunk1 through the published
            // barrier base (the exact mutator path).
            // SAFETY: `base` is `heap`'s live `CardTable` for the whole test.
            unsafe {
                mark_published(base, chunk0 + 2 * CARD_BYTES + 16);
                mark_published(base, chunk0 + 19 * CARD_BYTES);
                mark_published(base, chunk1 + 7 * CARD_BYTES);
            }
            stop_enter.wait();
            stop_exit.wait();

            // Round 2: re-mark one of the exact cards just cleared by
            // `clear_slot_world_stopped` (`write_bytes`) to prove zero
            // provenance or mixed-size atomic UB across cycles.
            // SAFETY: `base` is `heap`'s live `CardTable` for the whole test.
            unsafe {
                mark_published(base, chunk0 + 2 * CARD_BYTES + 16);
                mark_published(base, chunk0 + 127 * CARD_BYTES);
            }
            stop_enter.wait();
            stop_exit.wait();
        })
    };

    // Round 1 world-stopped scan, dirty_cards, and clear.
    stop_enter.wait();
    // SAFETY: mutator is parked at `stop_enter` (happens-before established by
    // the barrier) until `stop_exit.wait()`.
    unsafe {
        StoppedWorldProof::with_stopped_world(&mut heap, |heap, stopped| {
            let mut dirty_slots = Vec::new();
            {
                let view = heap.card_table().unwrap().world_stopped_view(stopped);
                if cfg!(miri) {
                    view.collect_dirty_slots_in_lines(0..2, &mut dirty_slots);
                } else {
                    view.collect_dirty_slots(&mut dirty_slots);
                }
                assert_eq!(dirty_slots, [slot0, slot1]);
                let offs0: Vec<_> = view
                    .dirty_cards(slot0)
                    .expect("slot0 dirty")
                    .dirty_offsets()
                    .collect();
                assert_eq!(offs0, [2 * CARD_BYTES, 19 * CARD_BYTES]);
                let offs1: Vec<_> = view
                    .dirty_cards(slot1)
                    .expect("slot1 dirty")
                    .dirty_offsets()
                    .collect();
                assert_eq!(offs1, [7 * CARD_BYTES]);
            }
            let cards = heap.card_table_mut().unwrap();
            cards.clear_slot_world_stopped(stopped, slot0);
            cards.clear_slot_world_stopped(stopped, slot1);
            let mut after = Vec::new();
            let view = heap.card_table().unwrap().world_stopped_view(stopped);
            if cfg!(miri) {
                view.collect_dirty_slots_in_lines(0..2, &mut after);
            } else {
                view.collect_dirty_slots(&mut after);
            }
            assert!(after.is_empty());
        });
    }
    stop_exit.wait();

    // Round 2 world-stopped scan, dirty_cards, and clear on the same cards.
    stop_enter.wait();
    // SAFETY: mutator is parked at `stop_enter` until `stop_exit.wait()`.
    unsafe {
        StoppedWorldProof::with_stopped_world(&mut heap, |heap, stopped| {
            let mut dirty_slots = Vec::new();
            {
                let view = heap.card_table().unwrap().world_stopped_view(stopped);
                if cfg!(miri) {
                    view.collect_dirty_slots_in_lines(0..2, &mut dirty_slots);
                } else {
                    view.collect_dirty_slots(&mut dirty_slots);
                }
                assert_eq!(dirty_slots, [slot0]);
                let offs0: Vec<_> = view
                    .dirty_cards(slot0)
                    .expect("slot0 re-dirtied")
                    .dirty_offsets()
                    .collect();
                assert_eq!(offs0, [2 * CARD_BYTES, 127 * CARD_BYTES]);
                assert!(view.dirty_cards(slot1).is_none());
            }
            heap.card_table_mut()
                .unwrap()
                .clear_slot_world_stopped(stopped, slot0);
        });
    }
    stop_exit.wait();

    mutator.join().expect("mutator thread");
}

/// A `StoppedWorldProof` from one `TaggedHeap` cannot authorize wide reads or
/// clears on a different heap's `CardTable`.
#[test]
fn world_stopped_view_and_clear_reject_foreign_heap_proof() {
    let heap_a = TaggedHeap::new();
    let mut heap_b = TaggedHeap::new();
    let mut cards_a = CardTable::new_for_test(heap_a.heap_identity());
    let slot = ChunkSlot::of(0x7f00_0000_0000usize);

    // SAFETY: serial fixture heap with sole ownership.
    unsafe {
        StoppedWorldProof::with_stopped_world(&mut heap_b, |_heap_b, stopped_b| {
            assert!(
                catch_unwind(AssertUnwindSafe(|| {
                    let _ = cards_a.world_stopped_view(stopped_b);
                }))
                .is_err(),
                "world_stopped_view must reject a foreign StoppedWorldProof"
            );
            assert!(
                catch_unwind(AssertUnwindSafe(|| {
                    cards_a.clear_slot_world_stopped(stopped_b, slot);
                }))
                .is_err(),
                "clear_slot_world_stopped must reject a foreign StoppedWorldProof"
            );
        });
    }
}

#[test]
fn collect_dirty_slots_in_lines_panics_on_out_of_bounds_line_range() {
    let mut heap = TaggedHeap::new();
    let cards = CardTable::new_for_test(heap.heap_identity());
    // `CHUNK_SUMMARY_BYTES == 1 << u16::BITS` (asserted in `card_table.rs`), 64 bytes/line.
    let total_lines = (1usize << u16::BITS) / 64;
    // SAFETY: serial fixture heap with sole ownership.
    unsafe {
        StoppedWorldProof::with_stopped_world(&mut heap, |_heap, stopped| {
            let view = cards.world_stopped_view(stopped);
            assert!(
                catch_unwind(AssertUnwindSafe(|| {
                    let mut out = Vec::new();
                    view.collect_dirty_slots_in_lines(0..total_lines + 1, &mut out);
                }))
                .is_err(),
                "collect_dirty_slots_in_lines past end must panic"
            );
            assert!(
                catch_unwind(AssertUnwindSafe(|| {
                    let mut out = Vec::new();
                    view.collect_dirty_slots_in_lines(total_lines..total_lines + 1, &mut out);
                }))
                .is_err(),
                "collect_dirty_slots_in_lines starting at total_lines must panic"
            );
        });
    }
}
