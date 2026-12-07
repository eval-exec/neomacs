//! Preserved cons-reserve behavior, driven by real stopped World fixtures.

use super::*;
use crate::tagged::gc::AllStopped;

fn young_blocks(heap: &mut TaggedHeap) -> usize {
    heap._satb_layout_reserve
        .current_young_log_mut()
        .map(|log| log.blocks().len())
        .unwrap_or(0)
}

pub(in crate::tagged::gc) fn handed_cons(addr: usize) -> TaggedValue {
    use crate::tagged::header::{ConsCdrWord, ConsWord};
    let cell = addr as *mut ConsCell;
    // SAFETY: the caller just took this exclusive cell from a live reserve.
    // Both fields are initialized before publishing or collecting the value.
    unsafe {
        cell.write(ConsCell {
            car: ConsWord::new(TaggedValue::NIL),
            cdr_or_next: ConsCdrWord::new(TaggedValue::NIL),
        });
        TaggedValue::from_cons_ptr(cell)
    }
}

pub(in crate::tagged::gc) fn two_idle_stops_hold_no_reserve(
    stopped: &AllStopped<'_>,
    heap: &mut TaggedHeap,
) {
    let bytes = heap.bytes_since_gc();
    let mut owner = OwnerEraReserve::new();
    owner
        .grant_at_stop(stopped, heap, true, MeasuredInterval::zero())
        .expect("floor grant");
    let block = super::lock_blocks(owner.cons.as_ref().unwrap())[0].block_index;
    let blocks = heap.cons_blocks.len();
    assert_eq!(owner.cons_blocks_held(), 1);
    assert_eq!(heap.bytes_since_gc(), bytes);
    assert_eq!(heap.jit_cons_window_for_test(), (0, 0));
    assert_eq!(heap.jit_float_window_for_test(), (0, 0));
    owner.return_unused_before_sweep(stopped, heap).unwrap();
    assert!(!owner.holds_reserve());
    assert_eq!(heap.bytes_since_gc(), bytes);
    owner
        .grant_at_stop(stopped, heap, true, MeasuredInterval::zero())
        .expect("second floor grant");
    assert_eq!(owner.cons_blocks_held(), 1);
    assert_eq!(
        super::lock_blocks(owner.cons.as_ref().unwrap())[0].block_index,
        block
    );
    assert_eq!(
        heap.cons_blocks.len(),
        blocks,
        "idle grant reuses its block"
    );
    owner.return_unused_before_sweep(stopped, heap).unwrap();
    assert!(!owner.holds_reserve());
    assert_eq!(heap.cons_blocks[block].next_index(), 0);
}

pub(in crate::tagged::gc) fn pacing_charges_carved_cells_and_subtracts_the_open_tail(
    stopped: &AllStopped<'_>,
    heap: &mut TaggedHeap,
) {
    let mut owner = OwnerEraReserve::new();
    let mut region = OwnerAllocRegion::new();
    let bytes = heap.bytes_since_gc();
    let young = young_blocks(heap);
    owner
        .grant_at_stop(stopped, heap, true, MeasuredInterval::zero())
        .unwrap();
    let block = super::lock_blocks(owner.cons.as_ref().unwrap())[0].block_index;
    assert_eq!(heap.bytes_since_gc(), bytes, "reservation is not charged");
    assert_eq!(young_blocks(heap), young + 1);
    owner.carve_cons(heap, &mut region).unwrap();
    assert_eq!(young_blocks(heap), young + 1);
    let cell = size_of::<ConsCell>();
    assert_eq!(heap.bytes_since_gc() - bytes, CONS_REGION_MAX_CELLS * cell);
    assert_eq!(heap.bytes_since_gc() - owner.open_cons_tail_bytes(), bytes);
    for _ in 0..100 {
        handed_cons(region.take_cons_cell().expect("cell"));
    }
    owner.note_cons_taken(100);
    assert_eq!(
        heap.bytes_since_gc() - owner.open_cons_tail_bytes() - bytes,
        100 * cell
    );
    owner.close_for_stop(heap, &mut region).unwrap();
    assert_eq!(heap.bytes_since_gc() - bytes, 100 * cell);
    assert!(region.is_closed());
    owner.return_unused_before_sweep(stopped, heap).unwrap();
    assert!(!owner.holds_reserve());
    assert_eq!(heap.cons_blocks[block].next_index(), 100);
    assert_eq!(heap.jit_cons_window_for_test(), (0, 0));
}

pub(in crate::tagged::gc) fn the_cap_is_a_reserve_miss(
    stopped: &AllStopped<'_>,
    heap: &mut TaggedHeap,
) {
    let mut owner = OwnerEraReserve::new();
    assert_eq!(uncapped_units(100_000, CONS_BLOCK_SIZE as u64), 53);
    assert!(53 <= OWNER_RESERVE_CAP);
    assert_eq!(
        reserve_block_misses(1_000_000, CONS_BLOCK_SIZE as u64, 1),
        263
    );
    assert_eq!(reserve_block_misses(100_000, CONS_BLOCK_SIZE as u64, 53), 0);
    let disclosure = disclose_refill_passes(26, 0);
    assert_eq!(disclosure.first_pass_misses, 26);
    assert_eq!(disclosure.counted_pass_misses, 0);
    assert_ne!(
        disclosure.counted_pass_misses,
        disclosure.first_pass_misses + disclosure.counted_pass_misses
    );
    let interval = MeasuredInterval {
        conses: (OWNER_RESERVE_CAP as u64 + 1) * CONS_BLOCK_SIZE as u64,
    };
    let blocks = heap.cons_blocks.len();
    assert_eq!(
        owner.grant_at_stop(stopped, heap, false, interval),
        Err(ReserveError::RegionOpen)
    );
    assert_eq!(heap.cons_blocks.len(), blocks);
    let outcome = owner.grant_at_stop(stopped, heap, true, interval).unwrap();
    assert!(outcome.reserve_miss);
    assert_eq!(outcome.cons_blocks, OWNER_RESERVE_CAP);
    assert_eq!(owner.cons_blocks_held(), OWNER_RESERVE_CAP);
    owner.return_unused_before_sweep(stopped, heap).unwrap();
    assert!(!owner.holds_reserve());
}

pub(in crate::tagged::gc) fn two_owners_carve_disjoint_runs_without_moving_the_heap_window(
    stopped: &AllStopped<'_>,
    heap: &mut TaggedHeap,
) {
    let mut a = OwnerEraReserve::new();
    let mut b = OwnerEraReserve::new();
    let mut region_a = OwnerAllocRegion::new();
    let mut region_b = OwnerAllocRegion::new();
    a.grant_at_stop(stopped, heap, true, MeasuredInterval::zero())
        .unwrap();
    b.grant_at_stop(stopped, heap, true, MeasuredInterval::zero())
        .unwrap();
    a.carve_cons(heap, &mut region_a).unwrap();
    b.carve_cons(heap, &mut region_b).unwrap();
    let cell_a = region_a.take_cons_cell().unwrap();
    let cell_b = region_b.take_cons_cell().unwrap();
    handed_cons(cell_a);
    handed_cons(cell_b);
    assert!(cell_a.abs_diff(cell_b) >= CONS_BLOCK_BYTES);
    assert_eq!(heap.jit_cons_window_for_test(), (0, 0));
    assert_eq!(heap.jit_float_window_for_test(), (0, 0));
    let blocks = heap.cons_blocks.len();
    loop {
        while let Some(cell) = region_a.take_cons_cell() {
            handed_cons(cell);
        }
        a.close_for_stop(heap, &mut region_a).unwrap();
        match a.carve_cons(heap, &mut region_a) {
            Ok(()) => {}
            Err(ReserveError::ReserveMiss) => break,
            Err(error) => panic!("carve: {error:?}"),
        }
    }
    assert_eq!(heap.cons_blocks.len(), blocks);
    assert_eq!(
        a.carve_cons(heap, &mut region_a),
        Err(ReserveError::ReserveMiss)
    );
    b.close_for_stop(heap, &mut region_b).unwrap();
    a.return_unused_before_sweep(stopped, heap).unwrap();
    b.return_unused_before_sweep(stopped, heap).unwrap();
}

pub(in crate::tagged::gc) fn a_moved_block_tail_is_not_rewound(
    stopped: &AllStopped<'_>,
    heap: &mut TaggedHeap,
) {
    let mut owner = OwnerEraReserve::new();
    owner
        .grant_at_stop(stopped, heap, true, MeasuredInterval::zero())
        .unwrap();
    let block = super::lock_blocks(owner.cons.as_ref().unwrap())[0].block_index;
    // Model an extended tail, preserving the original release refusal check.
    let _ = heap.cons_blocks[block].reserve_tail(CONS_BLOCK_SIZE);
    super::lock_blocks(owner.cons.as_ref().unwrap())[0].limit = CONS_BLOCK_SIZE - 1;
    owner.return_unused_before_sweep(stopped, heap).unwrap();
    assert_eq!(heap.cons_blocks[block].next_index(), CONS_BLOCK_SIZE);
}

pub(in crate::tagged::gc) fn detached_carve_close_and_pacing_fold(
    stopped: &AllStopped<'_>,
    heap: &mut TaggedHeap,
    mutator: &Mutator<'_>,
    foreign_mutator: &Mutator<'_>,
) {
    let owner_key = mutator.key();
    let foreign_key = foreign_mutator.key();
    let owner_reg = owner_key.registration();
    let mut owner = OwnerEraReserve::for_registration(owner_key);
    let mut region = OwnerAllocRegion::new();
    let mut foreign = OwnerAllocRegion::new();
    let bytes = heap.bytes_since_gc();
    let cons_slot = MemoryUseCountSlot::ConsCells.index();
    let cons_before = heap.memory_use_counts_snapshot()[cons_slot];
    let allocated_before = heap.allocated_count();
    let cell = size_of::<ConsCell>();

    // Plain unregistered `grant_at_stop` MUST refuse a registered book so
    // retire never misses an unattributed lease.
    assert_eq!(
        owner.grant_at_stop(stopped, heap, true, MeasuredInterval::zero()),
        Err(ReserveError::InvalidReserve)
    );
    // Granting under a different owner's key MUST refuse with `ForeignOwner`.
    assert_eq!(
        owner.grant_at_stop_for_registration(
            stopped,
            heap,
            true,
            MeasuredInterval::zero(),
            foreign_key,
        ),
        Err(ReserveError::ForeignOwner)
    );

    owner
        .grant_at_stop_for_registration(stopped, heap, true, MeasuredInterval::zero(), owner_key)
        .unwrap();
    let block = super::lock_blocks(owner.cons.as_ref().unwrap())[0].block_index;
    assert_eq!(heap.bytes_since_gc(), bytes);

    // Run 1: carve detached without touching TaggedHeap pacing counters.
    owner.carve_cons_detached(&mut region).unwrap();
    assert_eq!(heap.bytes_since_gc(), bytes);
    assert_eq!(heap.allocated_count(), allocated_before);
    assert_eq!(heap.memory_use_counts_snapshot()[cons_slot], cons_before);
    assert_eq!(owner.open_cons_tail_bytes(), 0);
    assert_eq!(
        owner.carve_cons_detached(&mut region),
        Err(ReserveError::RegionOpen)
    );

    // RED row: while `owner`'s granted book is OPEN, minting a second empty
    // book for the SAME `owner_key` MUST fail `verify` with `NotOwnersBook`
    // (and cannot be granted a second lease either).
    let mut second_book = OwnerEraReserve::for_registration(owner_key);
    let mut second_region = OwnerAllocRegion::new();
    let second_token = second_book
        .close_for_stop_detached(&mut second_region)
        .expect("second empty book mints token before verify");
    assert_eq!(
        second_token.verify(mutator, &second_book, &second_region),
        Err(ReserveError::NotOwnersBook)
    );
    assert_eq!(
        second_book.grant_at_stop_for_registration(
            stopped,
            heap,
            true,
            MeasuredInterval::zero(),
            owner_key,
        ),
        Err(ReserveError::NotOwnersBook)
    );

    // Hand out 100 of 128 cells.
    for _ in 0..100 {
        handed_cons(region.take_cons_cell().expect("cell"));
    }

    // Foreign region refusal must leave both reserve and region untouched.
    assert_eq!(
        owner
            .close_for_stop_detached(&mut foreign)
            .expect_err("foreign region refused"),
        ReserveError::ForeignBook
    );
    assert!(!region.is_closed());

    // Close run 1 detached: rewinds unhanded 28 cells and mints bound ClosedBook,
    // without touching TaggedHeap counters until AllStopped return.
    let closed1: ClosedBook = owner.close_for_stop_detached(&mut region).unwrap();
    assert_eq!(closed1.registration(), owner_reg);
    assert_eq!(closed1.book_id(), owner.identity());
    assert_eq!(closed1.generation(), owner.close_generation());
    assert_eq!(closed1.region_id(), region.identity());
    assert_eq!(closed1.verify(mutator, &owner, &region), Ok(()));
    // Even while `owner`'s granted book is CLOSED, the second empty book for
    // `owner_key` MUST STILL be refused with `NotOwnersBook`.
    assert_eq!(
        second_token.verify(mutator, &second_book, &second_region),
        Err(ReserveError::NotOwnersBook)
    );
    assert_eq!(
        closed1.verify(foreign_mutator, &owner, &region),
        Err(ReserveError::ForeignOwner)
    );
    assert_eq!(
        closed1.verify(mutator, &owner, &foreign),
        Err(ReserveError::ForeignBook)
    );
    assert_eq!(
        closed1.refund().cons,
        ConsTailRefund::Rewind {
            block,
            first: super::lock_blocks(owner.cons.as_ref().unwrap())[0].origin + 100 * cell,
            cells: CONS_REGION_MAX_CELLS - 100,
        }
    );
    assert!(region.is_closed());
    assert_eq!(heap.bytes_since_gc(), bytes);
    assert_eq!(heap.allocated_count(), allocated_before);
    assert_eq!(heap.memory_use_counts_snapshot()[cons_slot], cons_before);

    // A ClosedBook minted by another owner's reserve must fail verify with ForeignOwner.
    let mut foreign_book = OwnerEraReserve::for_registration(foreign_key);
    let mut foreign_region = OwnerAllocRegion::new();
    let foreign_token = foreign_book
        .close_for_stop_detached(&mut foreign_region)
        .unwrap();
    assert_eq!(
        foreign_token.verify(mutator, &owner, &region),
        Err(ReserveError::ForeignOwner)
    );

    // Run 2: carving invalidates `closed1` immediately (close -> carve -> publish
    // with stale token MUST fail verify).
    owner.carve_cons_detached(&mut region).unwrap();
    assert_eq!(
        closed1.verify(mutator, &owner, &region),
        Err(ReserveError::StaleClosedBook)
    );
    let mut run2 = 0usize;
    while let Some(addr) = region.take_cons_cell() {
        handed_cons(addr);
        run2 += 1;
    }
    assert_eq!(run2, CONS_REGION_MAX_CELLS);
    let closed2: ClosedBook = owner.close_for_stop_detached(&mut region).unwrap();
    assert_eq!(closed2.refund().cons, ConsTailRefund::None);
    assert_eq!(closed2.verify(mutator, &owner, &region), Ok(()));
    assert_eq!(
        closed1.verify(mutator, &owner, &region),
        Err(ReserveError::StaleClosedBook)
    );
    assert!(region.is_closed());
    assert_eq!(heap.bytes_since_gc(), bytes);

    // Round-trip through ClosedConsReserve preserves registration, identity,
    // generation, and pending pacing charge.
    let expected_id = owner.identity();
    let expected_gen = owner.close_generation();
    let mut owner = owner.into_closed().unwrap().into_active();
    assert_eq!(owner.registration(), Some(owner_reg));
    assert_eq!(owner.identity(), expected_id);
    assert_eq!(owner.close_generation(), expected_gen);
    assert_eq!(closed2.verify(mutator, &owner, &region), Ok(()));
    owner.return_unused_before_sweep(stopped, heap).unwrap();
    assert_eq!(
        closed2.verify(mutator, &owner, &region),
        Err(ReserveError::StaleClosedBook)
    );
    assert!(!owner.holds_reserve());
    // Once the granted book has been returned (active_cons_book_id cleared to
    // 0), an ungranted Q1 empty registered book verifies cleanly for `mutator`.
    assert_eq!(
        second_token.verify(mutator, &second_book, &second_region),
        Ok(())
    );
    let total_handed = 100 + CONS_REGION_MAX_CELLS;
    assert_eq!(heap.cons_blocks[block].next_index(), total_handed);
    assert_eq!(heap.bytes_since_gc() - bytes, total_handed * cell);
    assert_eq!(heap.allocated_count() - allocated_before, total_handed);
    assert_eq!(
        heap.memory_use_counts_snapshot()[cons_slot] - cons_before,
        total_handed as u64
    );

    // Second return is idempotent and must not double-charge.
    owner.return_unused_before_sweep(stopped, heap).unwrap();
    assert_eq!(heap.bytes_since_gc() - bytes, total_handed * cell);
    assert_eq!(heap.allocated_count() - allocated_before, total_handed);
    assert_eq!(
        heap.memory_use_counts_snapshot()[cons_slot] - cons_before,
        total_handed as u64
    );
    assert_eq!(heap.jit_cons_window_for_test(), (0, 0));
}
