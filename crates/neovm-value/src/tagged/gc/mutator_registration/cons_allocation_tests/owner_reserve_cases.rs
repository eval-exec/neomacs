//! Cons reserve proofs using the actual stopped World fixtures.
#![cfg(any(test, feature = "test-support"))]

use super::*;
use crate::tagged::gc::CONS_BLOCK_BYTES;
use crate::tagged::gc::alloc_region::owner_era_reserve::tests as reserve_tests;
use crate::tagged::gc::{MeasuredInterval, OwnerAllocRegion, OwnerEraReserve, ReserveError};
use crate::tagged::header::ConsCell;

/// Borrow the current collector designator, restoring and republishing the
/// actual keeper image. Only entry zero is absent during `body`; every stopped
/// peer publication remains intact and no registry/entry lock crosses `body`.
fn with_stopped_legacy_heap<K, R>(
    era: &ParallelHeapEra<'_, K>,
    stopped: &AllStopped<'_>,
    body: impl FnOnce(&mut TaggedHeap) -> R,
) -> R
where
    K: EraKeeper + std::fmt::Debug,
{
    stopped.check_world_roots(era.heap_identity()).unwrap();
    let legacy_entry = {
        let gate = era.core.registry().lock_for_keeper().unwrap();
        Arc::clone(
            gate.entries
                .iter()
                .find(|entry| entry.key.owner == 0)
                .unwrap(),
        )
    };
    let legacy = entry_state(&legacy_entry)
        .unwrap()
        .image
        .take_for(legacy_entry.key.heap, legacy_entry.young)
        .unwrap()
        .unwrap();
    let mut collector = era.core.collector.borrow_mut();
    let heap = collector.as_mut().unwrap().registration_heap_mut();
    // SAFETY: stopped-era test helper restoring `legacy` into its own live
    // `&mut TaggedHeap` before any sweep.
    unsafe { legacy.restore_legacy(heap) }.unwrap();
    let result = body(heap);
    heap.close_alloc_regions();
    // SAFETY: stopped-era test helper refreezing its own live `&mut TaggedHeap`.
    let legacy = unsafe { PublishedGcImage::from_legacy(heap) }.unwrap();
    let mut state = entry_state(&legacy_entry).unwrap();
    // SAFETY: reinstalling the refrozen legacy image for `legacy_entry`.
    unsafe {
        state
            .image
            .install(legacy_entry.key.heap, legacy_entry.young, legacy)
    }
    .unwrap();
    result
}

pub(super) fn owner_cons_reserve_refuses_use_after_heap_drop<K>(
    roots_era: &mut dyn FnMut(&mut dyn for<'e> FnMut(ParallelHeapEra<'e, K>, RootsFixture)),
) where
    K: EraKeeper + std::fmt::Debug,
{
    let mut reserve = OwnerEraReserve::new();
    let mut first_heap = None;
    let mut granted = None;
    roots_era(&mut |era, _inputs| {
        first_heap = Some(era.heap_identity());
        era.start_cons_storage().unwrap();
        let mut stopped = era.stop().unwrap();
        era.return_cons_storage(&stopped).unwrap();
        granted = Some(with_stopped_legacy_heap(&era, &stopped, |heap| {
            reserve.grant_at_stop(&stopped, heap, true, MeasuredInterval::zero())
        }));
        stopped.trace(|_, _| Ok(())).unwrap();
        complete(stopped);
        // A live lease refuses finish so it cannot outlive its era cleanly;
        // dropping the failed era abandons heap A while keeping the book live
        // so the second heap exercises the use-after-heap-drop refusal.
        let failure = era.finish().unwrap_err();
        assert_eq!(failure.reason, RegistrationError::OwnerReserveHeld);
        drop(failure);
    });
    // This call has returned through the core fixture, so A's actual Context
    // has dropped before the second Context/World can be constructed.
    assert!(
        granted.unwrap().is_ok(),
        "the first real heap granted storage"
    );
    assert!(reserve.cons_blocks_held() > 0);
    let mut refused = None;
    roots_era(&mut |era, _inputs| {
        assert_ne!(Some(era.heap_identity()), first_heap);
        era.start_cons_storage().unwrap();
        let mut stopped = era.stop().unwrap();
        era.return_cons_storage(&stopped).unwrap();
        refused = Some(with_stopped_legacy_heap(&era, &stopped, |heap| {
            let mut region = OwnerAllocRegion::new();
            // On the OLD implementation this only installs dangling scalar
            // cursors and charges B. Neither type has a destructor that reads
            // A's storage. Never take, close, refund or return this bad run.
            reserve.carve_cons(heap, &mut region)
        }));
        // Restore B's actual keeper image and finish the epoch before testing
        // the refusal, so even the intended RED follows ordinary teardown.
        stopped.trace(|_, _| Ok(())).unwrap();
        complete(stopped);
        let (collector, keeper) = era.finish().unwrap();
        drop(collector);
        drop(keeper);
    });
    assert_eq!(
        refused.unwrap(),
        Err(ReserveError::WrongHeap),
        "a reserve cannot install a run after its granting heap has dropped"
    );
    // The granting heap is gone. Drop must not follow its ranges. Debug builds
    // are loud about the nonempty book and leave the lease unreclaimed.
    #[cfg(debug_assertions)]
    {
        let dropped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(reserve)));
        assert!(
            dropped.is_err(),
            "dropping a nonempty book is loud in debug"
        );
    }
    #[cfg(not(debug_assertions))]
    drop(reserve);
}

pub(super) fn owner_cons_reserve_grants_only_cons_storage<K>(
    roots_era: &mut dyn FnMut(&mut dyn for<'e> FnMut(ParallelHeapEra<'e, K>, RootsFixture)),
) where
    K: EraKeeper + std::fmt::Debug,
{
    let mut observed = None;
    roots_era(&mut |era, _inputs| {
        era.start_cons_storage().unwrap();
        let mut stopped = era.stop().unwrap();
        era.return_cons_storage(&stopped).unwrap();
        observed = Some(with_stopped_legacy_heap(&era, &stopped, |heap| {
            // gc_object_counts reads the last cold capture. Request and
            // publish through its public interface so both observations
            // describe the actual initialized storage, without running GC.
            let symbols = heap.gc_object_counts().symbols_used;
            heap.request_gc_object_counts();
            heap.publish_gc_object_counts_if_requested(symbols);
            let before = heap.gc_object_counts();
            let mut reserve = OwnerEraReserve::new();
            let granted = reserve.grant_at_stop(&stopped, heap, true, MeasuredInterval::zero());
            heap.request_gc_object_counts();
            heap.publish_gc_object_counts_if_requested(symbols);
            let after = heap.gc_object_counts();
            let returned = reserve.return_unused_before_sweep(&stopped, heap);
            (before, after, granted, returned, reserve.holds_reserve())
        }));
        stopped.trace(|_, _| Ok(())).unwrap();
        complete(stopped);
        let (collector, keeper) = era.finish().unwrap();
        drop(collector);
        drop(keeper);
    });
    let (before, after, granted, returned, held) = observed.unwrap();
    assert!(granted.is_ok(), "the real stopped heap granted its reserve");
    assert_eq!(returned, Ok(()));
    assert!(!held, "return releases the entire real reserve");
    assert_eq!(
        (
            after.floats_used,
            after.vectors_used,
            after.vector_slots_used
        ),
        (
            before.floats_used,
            before.vectors_used,
            before.vector_slots_used
        ),
        "a cons reserve must not allocate float or bignum storage"
    );
}

pub(super) fn owner_cons_reserve_existing_cons_case<K, W>(
    case: ConsAllocationCase,
    roots_era: &mut dyn FnMut(&mut dyn for<'e> FnMut(ParallelHeapEra<'e, K>, RootsFixture)),
    world_roots: W,
) where
    K: EraKeeper + std::fmt::Debug,
    W: Copy
        + for<'k, 's, 'e, 'o> Fn(
            &'k K,
            &'s mut AllStopped<'e>,
            &'o mut Vec<Value>,
        ) -> Result<
            Vec<*mut *mut crate::tagged::header::MarkerObj>,
            RendezvousError,
        >,
{
    if case
        == ConsAllocationCase::OwnerConsReserveAnOldStoreKeepsTheOwnerConsAndTheUnrootedConsIsReclaimed
    {
        owner_cons_reserve_old_store(roots_era, world_roots);
        return;
    }
    if case == ConsAllocationCase::OwnerConsReserveDetachedCarveCloseAndPacingFold {
        roots_era(&mut |era, _inputs| {
            era.start_cons_storage().unwrap();
            let mut owner = activate(era.register(1748, 0).unwrap(), era.heap_identity(), 1748);
            let mut foreign = activate(era.register(1749, 0).unwrap(), era.heap_identity(), 1749);
            owner.enter_native(&[]).unwrap();
            foreign.enter_native(&[]).unwrap();
            let mut stopped = era.stop().unwrap();
            era.return_cons_storage(&stopped).unwrap();
            with_stopped_legacy_heap(&era, &stopped, |heap| {
                reserve_tests::detached_carve_close_and_pacing_fold(
                    &stopped, heap, &owner, &foreign,
                );
            });
            stopped.trace(|_, _| Ok(())).unwrap();
            complete(stopped);
            retire(owner);
            retire(foreign);
            let (collector, keeper) = era.finish().unwrap();
            drop(collector);
            drop(keeper);
        });
        return;
    }
    roots_era(&mut |era, _inputs| {
        era.start_cons_storage().unwrap();
        let mut stopped = era.stop().unwrap();
        era.return_cons_storage(&stopped).unwrap();
        with_stopped_legacy_heap(&era, &stopped, |heap| {
            match case {
            ConsAllocationCase::OwnerConsReserveTwoIdleStopsHoldNoReserve => {
                reserve_tests::two_idle_stops_hold_no_reserve(&stopped, heap)
            }
            ConsAllocationCase::OwnerConsReservePacingChargesCarvedCellsAndSubtractsTheOpenTail => {
                reserve_tests::pacing_charges_carved_cells_and_subtracts_the_open_tail(&stopped, heap)
            }
            ConsAllocationCase::OwnerConsReserveTheCapIsAReserveMiss => {
                reserve_tests::the_cap_is_a_reserve_miss(&stopped, heap)
            }
            ConsAllocationCase::OwnerConsReserveTwoOwnersCarveDisjointRunsWithoutMovingTheHeapWindow => {
                reserve_tests::two_owners_carve_disjoint_runs_without_moving_the_heap_window(
                    &stopped, heap,
                )
            }
            ConsAllocationCase::OwnerConsReserveAMovedBlockTailIsNotRewound => {
                reserve_tests::a_moved_block_tail_is_not_rewound(&stopped, heap)
            }
            _ => unreachable!("not a preserved reserve case"),
        }
        });
        stopped.trace(|_, _| Ok(())).unwrap();
        complete(stopped);
        let (collector, keeper) = era.finish().unwrap();
        drop(collector);
        drop(keeper);
    });
}

fn owner_cons_reserve_old_store<K, W>(
    roots_era: &mut dyn FnMut(&mut dyn for<'e> FnMut(ParallelHeapEra<'e, K>, RootsFixture)),
    world_roots: W,
) where
    K: EraKeeper + std::fmt::Debug,
    W: Copy
        + for<'k, 's, 'e, 'o> Fn(
            &'k K,
            &'s mut AllStopped<'e>,
            &'o mut Vec<Value>,
        ) -> Result<
            Vec<*mut *mut crate::tagged::header::MarkerObj>,
            RendezvousError,
        >,
{
    use std::mem::size_of;

    roots_era(&mut |era, _inputs| {
        era.start_cons_storage().unwrap();
        let mut stopped = era.stop().unwrap();
        era.return_cons_storage(&stopped).unwrap();
        let old = with_stopped_legacy_heap(&era, &stopped, |heap| {
            heap.generational.verify = true;
            heap.partition_dump = false;
            heap.dump_blackened = false;
            heap.gc_threshold = usize::MAX / 4;
            let old = heap.alloc_cons(Value::fixnum(1), Value::NIL);
            heap.close_alloc_regions();
            // SAFETY: the current stopped keeper owns this newly initialized
            // cons and registers its root before the next collection.
            unsafe { SharedRoot::new(heap, old) }
        });
        stopped.trace(|_, _| Ok(())).unwrap();
        era.resume_cons_storage(&stopped).unwrap();
        complete(stopped);

        let mut promoted = false;
        for _ in 0..3 {
            let mut stopped = era.stop().unwrap();
            era.return_cons_storage(&stopped).unwrap();
            era.collect_stopped_minor(&mut stopped, world_roots)
                .unwrap();
            promoted = with_stopped_legacy_heap(&era, &stopped, |heap| {
                let value = old.materialize(heap).unwrap().value();
                heap.cons_age_is_old_for_test(value)
            });
            era.resume_cons_storage(&stopped).unwrap();
            complete(stopped);
            if promoted {
                break;
            }
        }
        assert!(promoted, "the genuine World minors promoted the old cons");

        let mut stopped = era.stop().unwrap();
        era.return_cons_storage(&stopped).unwrap();
        let (kept, control, tail_word) = with_stopped_legacy_heap(&era, &stopped, |heap| {
            let mut a = OwnerEraReserve::new();
            let mut b = OwnerEraReserve::new();
            let mut region_a = OwnerAllocRegion::new();
            let mut region_b = OwnerAllocRegion::new();
            let young = heap
                ._satb_layout_reserve
                .current_young_log_mut()
                .unwrap()
                .blocks()
                .len();
            a.grant_at_stop(&stopped, heap, true, MeasuredInterval::zero())
                .unwrap();
            b.grant_at_stop(&stopped, heap, true, MeasuredInterval::zero())
                .unwrap();
            assert_eq!(
                heap._satb_layout_reserve
                    .current_young_log_mut()
                    .unwrap()
                    .blocks()
                    .len(),
                young + 2
            );
            a.carve_cons(heap, &mut region_a).unwrap();
            b.carve_cons(heap, &mut region_b).unwrap();
            let addr_a = region_a.take_cons_cell().unwrap();
            let addr_b = region_b.take_cons_cell().unwrap();
            let kept_value = reserve_tests::handed_cons(addr_a);
            let control_value = reserve_tests::handed_cons(addr_b);
            a.note_cons_taken(1);
            b.note_cons_taken(1);
            assert!(addr_a.abs_diff(addr_b) >= CONS_BLOCK_BYTES);
            // SAFETY: this is an aligned cell inside A's live block. Only
            // the ownership predicate inspects its tag/address, never payload.
            let tail = unsafe {
                Value::from_cons_ptr((addr_a + size_of::<ConsCell>()) as *const ConsCell)
            };
            assert_eq!(
                a.return_unused_before_sweep(&stopped, heap),
                Err(ReserveError::RegionOpen)
            );
            assert_eq!(
                b.return_unused_before_sweep(&stopped, heap),
                Err(ReserveError::RegionOpen)
            );
            assert!(heap.owns_heap_value_for_test(kept_value));
            assert!(heap.owns_heap_value_for_test(control_value));
            a.close_for_stop(heap, &mut region_a).unwrap();
            b.close_for_stop(heap, &mut region_b).unwrap();
            a.return_unused_before_sweep(&stopped, heap).unwrap();
            b.return_unused_before_sweep(&stopped, heap).unwrap();
            assert!(!a.holds_reserve());
            assert!(!b.holds_reserve());
            assert!(region_a.is_closed());
            assert!(region_b.is_closed());
            assert!(heap.owns_heap_value_for_test(kept_value));
            assert!(heap.owns_heap_value_for_test(control_value));
            assert!(!heap.owns_heap_value_for_test(tail));
            assert_eq!(heap.jit_cons_window_for_test(), (0, 0));
            assert_eq!(heap.jit_float_window_for_test(), (0, 0));
            // SAFETY: both cells are initialized and live on this keeper's
            // heap. Temporary roots cover resume and the owner's store.
            unsafe {
                (
                    SharedRoot::new(heap, kept_value),
                    SharedRoot::new(heap, control_value),
                    tail.bits(),
                )
            }
        });
        stopped.trace(|_, _| Ok(())).unwrap();
        era.resume_cons_storage(&stopped).unwrap();
        complete(stopped);

        let kept_word = kept.parallel_word();
        let control_word = control.parallel_word();
        let mut owner = activate(era.register(1927, 2).unwrap(), era.heap_identity(), 1927);
        with_run(&mut owner, |run| {
            let old_home = run.root_slot(&old).unwrap();
            let kept_home = run.root_slot(&kept).unwrap();
            run.with_slice(|slice| {
                let old = slice.bind(&old_home).unwrap();
                let mut kept = slice.bind(&kept_home).unwrap();
                slice.store_car(&old, &kept).unwrap();
                // The next minor must reach kept only through the old card.
                slice.store_immediate(&mut kept, Value::NIL.bits()).unwrap();
            })
            .unwrap();
        });
        drop(kept);
        drop(control);
        owner.enter_native(std::slice::from_ref(&old)).unwrap();
        let mut stopped = era.stop().unwrap();
        era.return_cons_storage(&stopped).unwrap();
        with_stopped_legacy_heap(&era, &stopped, |heap| {
            let old_value = old.materialize(heap).unwrap().value();
            assert!(heap.owner_card_is_dirty_for_test(old_value));
        });
        era.collect_stopped_minor(&mut stopped, world_roots)
            .unwrap();
        with_stopped_legacy_heap(&era, &stopped, |heap| {
            // SAFETY: these words identify cells of this same heap and are
            // used first as ownership probes. Only the retained kept cell is
            // read through old's initialized, traced field after validation.
            let kept = unsafe { Value::from_bits(kept_word) };
            let control = unsafe { Value::from_bits(control_word) };
            let tail = unsafe { Value::from_bits(tail_word) };
            assert!(heap.owns_heap_value_for_test(kept));
            assert!(!heap.owns_heap_value_for_test(control));
            assert!(!heap.owns_heap_value_for_test(tail));
            let old_value = old.materialize(heap).unwrap().value();
            assert_eq!(old_value.cons_car(), kept);
            assert_eq!(heap.jit_cons_window_for_test(), (0, 0));
            assert_eq!(heap.jit_float_window_for_test(), (0, 0));
        });
        era.resume_cons_storage(&stopped).unwrap();
        complete(stopped);
        owner.leave_native().unwrap();
        // The two persistent execution homes outlive the slice that created
        // them. Their handles are gone, so close that root frame explicitly
        // before retirement publishes its final image.
        with_run(&mut owner, |run| run.clear_root_slots().unwrap());
        retire(owner);
        drop(old);
        // The final minor resumed the catalog so the owner could consume
        // its response and retire. Return that live catalog at one last real
        // stop before asking finish to restore the serial heap.
        let mut stopped = era.stop().unwrap();
        era.return_cons_storage(&stopped).unwrap();
        era.collect_stopped(&mut stopped, world_roots).unwrap();
        complete(stopped);
        let (collector, keeper) = era.finish().unwrap();
        drop(collector);
        drop(keeper);
    });
}

/// A fully consumed block stays reserved until the stopped session returns it.
/// The session returns the closed book and then collects. An ordinary
/// collector entry still refuses a live lease at `assert_no_owner_cons_reserves`.
pub(super) fn owner_cons_reserve_session_returns_closed_book_then_collects<K, W>(
    roots_era: &mut dyn FnMut(&mut dyn for<'e> FnMut(ParallelHeapEra<'e, K>, RootsFixture)),
    world_roots: W,
) where
    K: EraKeeper + std::fmt::Debug,
    W: Copy
        + for<'k, 's, 'e, 'o> Fn(
            &'k K,
            &'s mut AllStopped<'e>,
            &'o mut Vec<Value>,
        ) -> Result<
            Vec<*mut *mut crate::tagged::header::MarkerObj>,
            RendezvousError,
        >,
{
    roots_era(&mut |era, _inputs| {
        era.start_cons_storage().unwrap();
        let mut stopped = era.stop().unwrap();
        era.return_cons_storage(&stopped).unwrap();
        let mut reserve = OwnerEraReserve::new();
        with_stopped_legacy_heap(&era, &stopped, |heap| {
            reserve
                .grant_at_stop(&stopped, heap, true, MeasuredInterval::zero())
                .unwrap();
            let mut region = OwnerAllocRegion::new();
            loop {
                match reserve.carve_cons(heap, &mut region) {
                    Ok(()) => {}
                    Err(ReserveError::ReserveMiss) => break,
                    Err(error) => panic!("carve granted block: {error:?}"),
                }
                let mut handed = 0;
                while let Some(cell) = region.take_cons_cell() {
                    reserve_tests::handed_cons(cell);
                    handed += 1;
                }
                reserve.note_cons_taken(handed);
                reserve.close_for_stop(heap, &mut region).unwrap();
            }
            assert!(region.is_closed());
        });
        assert!(
            reserve.holds_reserve(),
            "exhaustion does not return its whole block"
        );
        assert!(
            matches!(
                era.resume_cons_storage(&stopped),
                Err(RegistrationError::OwnerReserveHeld)
            ),
            "catalog refusal must preserve the stop for explicit return and GC retry"
        );
        let world_calls = std::cell::Cell::new(0usize);
        let result = era.collect_stopped(&mut stopped, |keeper, guard, roots| {
            world_calls.set(world_calls.get() + 1);
            world_roots(keeper, guard, roots)
        });
        complete(stopped);
        let (collector, keeper) = era.finish().unwrap();
        drop(collector);
        drop(keeper);
        assert!(
            result.is_ok(),
            "the session returns the reserved block and then collects"
        );
        assert!(!reserve.holds_reserve());
        assert_eq!(
            world_calls.get(),
            1,
            "the session returns the book before the World callback, then collects once"
        );
    });
}

pub(super) fn owner_cons_reserve_refuses_foreign_book_without_mutation<K>(
    roots_era: &mut dyn FnMut(&mut dyn for<'e> FnMut(ParallelHeapEra<'e, K>, RootsFixture)),
) where
    K: EraKeeper + std::fmt::Debug,
{
    use crate::tagged::header::{ConsCdrWord, ConsWord};
    use std::mem::size_of;
    use std::panic::{AssertUnwindSafe, catch_unwind};

    roots_era(&mut |era, _inputs| {
        era.start_cons_storage().unwrap();
        let mut stopped = era.stop().unwrap();
        era.return_cons_storage(&stopped).unwrap();
        let (refused, before, after) = with_stopped_legacy_heap(&era, &stopped, |heap| {
            let mut a = OwnerEraReserve::new();
            let mut b = OwnerEraReserve::new();
            let mut region_a = OwnerAllocRegion::new();
            let mut region_b = OwnerAllocRegion::new();
            a.grant_at_stop(&stopped, heap, true, MeasuredInterval::zero())
                .unwrap();
            b.grant_at_stop(&stopped, heap, true, MeasuredInterval::zero())
                .unwrap();
            a.carve_cons(heap, &mut region_a).unwrap();
            b.carve_cons(heap, &mut region_b).unwrap();
            for (book, region) in [(&mut a, &mut region_a), (&mut b, &mut region_b)] {
                let first = region.take_cons_cell().unwrap();
                book.note_cons_taken(1);
                let cells = 1 + book.open_cons_tail_bytes() / size_of::<ConsCell>();
                // SAFETY: `first` came from this actual exclusive carved run.
                // The book reports its exact remaining tail. Initialize the
                // COMPLETE run without reading stale bytes or advancing those
                // tail cursors. Even the old partial-close cleanup then keeps
                // only initialized cons prefixes. No bit/accounting is changed.
                unsafe {
                    for index in 0..cells {
                        (first as *mut ConsCell).add(index).write(ConsCell {
                            car: ConsWord::new(Value::NIL),
                            cdr_or_next: ConsCdrWord::new(Value::NIL),
                        });
                    }
                }
            }
            let before = (
                region_a.is_closed(),
                region_b.is_closed(),
                a.open_cons_tail_bytes(),
                b.open_cons_tail_bytes(),
                a.cons_blocks_held(),
                b.cons_blocks_held(),
            );
            // Catch inside the restored keeper-image scope so even the old
            // mutation-before-debug-assert path is republished and torn down.
            let outcome = catch_unwind(AssertUnwindSafe(|| b.close_for_stop(heap, &mut region_a)));
            let refused = matches!(outcome, Ok(Err(ReserveError::ForeignBook)));
            let after = (
                region_a.is_closed(),
                region_b.is_closed(),
                a.open_cons_tail_bytes(),
                b.open_cons_tail_bytes(),
                a.cons_blocks_held(),
                b.cons_blocks_held(),
            );
            // On old code A's region is already closed and B lost its open
            // record. Each old close still completes safely; every prefix it
            // retains was initialized above. With refusal, both normal own
            // closes refund their unhanded tails instead.
            a.close_for_stop(heap, &mut region_a).unwrap();
            b.close_for_stop(heap, &mut region_b).unwrap();
            a.return_unused_before_sweep(&stopped, heap).unwrap();
            b.return_unused_before_sweep(&stopped, heap).unwrap();
            (refused, before, after)
        });
        stopped.trace(|_, _| Ok(())).unwrap();
        complete(stopped);
        let (collector, keeper) = era.finish().unwrap();
        drop(collector);
        drop(keeper);
        assert!(refused, "a reserve must refuse a different book's run");
        assert_eq!(
            after, before,
            "refusal must preserve BOTH books and regions"
        );
    });
}

pub(super) fn owner_cons_reserve_refuses_every_foreign_heap_operation<K>(
    roots_era: &mut dyn FnMut(&mut dyn for<'e> FnMut(ParallelHeapEra<'e, K>, RootsFixture)),
    nested_era: &mut dyn FnMut(&mut dyn for<'e> FnMut(ParallelHeapEra<'e, K>, RootsFixture)),
) where
    K: EraKeeper + std::fmt::Debug,
{
    roots_era(&mut |outer, _inputs| {
        outer.start_cons_storage().unwrap();
        let mut outer_stop = outer.stop().unwrap();
        outer.return_cons_storage(&outer_stop).unwrap();
        let mut book = OwnerEraReserve::new();
        with_stopped_legacy_heap(&outer, &outer_stop, |heap| {
            book.grant_at_stop(&outer_stop, heap, true, MeasuredInterval::zero())
                .unwrap();
        });
        let mut observed = None;
        nested_era(&mut |inner, _inputs| {
            assert_ne!(inner.heap_identity(), outer.heap_identity());
            inner.start_cons_storage().unwrap();
            let mut inner_stop = inner.stop().unwrap();
            inner.return_cons_storage(&inner_stop).unwrap();
            observed = Some(with_stopped_legacy_heap(&inner, &inner_stop, |heap| {
                let mut region = OwnerAllocRegion::new();
                let bytes = heap.bytes_since_gc();
                let grant = book.grant_at_stop(&inner_stop, heap, true, MeasuredInterval::zero());
                let returned = book.return_unused_before_sweep(&inner_stop, heap);
                let closed = book.close_for_stop(heap, &mut region);
                // Carve last: under the missing-binding negative control this
                // installs scalar cursors only. Never take/dereference them.
                let carved = book.carve_cons(heap, &mut region);
                (
                    matches!(grant, Err(ReserveError::WrongHeap)),
                    matches!(returned, Err(ReserveError::WrongHeap)),
                    matches!(closed, Err(ReserveError::WrongHeap)),
                    matches!(carved, Err(ReserveError::WrongHeap)),
                    bytes == heap.bytes_since_gc()
                        && region.is_closed()
                        && book.open_cons_tail_bytes() == 0
                        && book.cons_blocks_held() == 1,
                )
            }));
            inner_stop.trace(|_, _| Ok(())).unwrap();
            complete(inner_stop);
            let (collector, keeper) = inner.finish().unwrap();
            drop(collector);
            drop(keeper);
        });
        let observed = observed.unwrap();
        if observed == (true, true, true, true, true) {
            with_stopped_legacy_heap(&outer, &outer_stop, |heap| {
                book.return_unused_before_sweep(&outer_stop, heap).unwrap();
            });
        }
        // A failed negative control must not refund or return a corrupted
        // book. Its outstanding block keeps backing alive through heap Drop.
        outer_stop.trace(|_, _| Ok(())).unwrap();
        complete(outer_stop);
        let (collector, keeper) = outer.finish().unwrap();
        drop(collector);
        drop(keeper);
        assert_eq!(
            observed,
            (true, true, true, true, true),
            "every foreign-heap operation refuses before changing either heap/book"
        );
    });
}

/// Abandoning a nonempty book leaves the lease outstanding. The next
/// `collect_stopped` returns that lease and then collects. An ordinary
/// collector entry still hits `assert_no_owner_cons_reserves`. Dropping the
/// book is loud in debug and does not itself discharge the count.
/// `PanicWhileHolding` is a same-thread `catch_unwind` stand-in for an
/// owner thread that panics.
pub(super) fn owner_cons_reserve_drop_and_forget_keep_collection_excluded<K, W>(
    roots_era: &mut dyn FnMut(&mut dyn for<'e> FnMut(ParallelHeapEra<'e, K>, RootsFixture)),
    world_roots: W,
) where
    K: EraKeeper + std::fmt::Debug,
    W: Copy
        + for<'k, 's, 'e, 'o> Fn(
            &'k K,
            &'s mut AllStopped<'e>,
            &'o mut Vec<Value>,
        ) -> Result<
            Vec<*mut *mut crate::tagged::header::MarkerObj>,
            RendezvousError,
        >,
{
    #[derive(Clone, Copy, Debug)]
    enum Abandon {
        DropActive,
        DropClosed,
        ForgetActive,
        ForgetClosed,
        PanicWhileHolding,
    }
    for abandon in [
        Abandon::DropActive,
        Abandon::DropClosed,
        Abandon::ForgetActive,
        Abandon::ForgetClosed,
        Abandon::PanicWhileHolding,
    ] {
        roots_era(&mut |era, _inputs| {
            era.start_cons_storage().unwrap();
            let mut stopped = era.stop().unwrap();
            era.return_cons_storage(&stopped).unwrap();
            let mut book = OwnerEraReserve::new();
            with_stopped_legacy_heap(&era, &stopped, |heap| {
                book.grant_at_stop(&stopped, heap, true, MeasuredInterval::zero())
                    .unwrap();
            });
            match abandon {
                Abandon::DropActive => {
                    let dropped =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(book)));
                    #[cfg(debug_assertions)]
                    assert!(
                        dropped.is_err(),
                        "{abandon:?}: dropping a nonempty book is loud"
                    );
                    #[cfg(not(debug_assertions))]
                    assert!(
                        dropped.is_ok(),
                        "{abandon:?}: release drop leaves the lease"
                    );
                }
                Abandon::DropClosed => {
                    let dropped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        drop(book.into_closed().unwrap())
                    }));
                    #[cfg(debug_assertions)]
                    assert!(
                        dropped.is_err(),
                        "{abandon:?}: dropping a nonempty book is loud"
                    );
                    #[cfg(not(debug_assertions))]
                    assert!(
                        dropped.is_ok(),
                        "{abandon:?}: release drop leaves the lease"
                    );
                }
                Abandon::ForgetActive => std::mem::forget(book),
                Abandon::ForgetClosed => std::mem::forget(book.into_closed().unwrap()),
                Abandon::PanicWhileHolding => {
                    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        let _hold = book;
                        panic!("owner panicked while holding a cons reserve");
                    }));
                    assert!(
                        panicked.is_err(),
                        "{abandon:?}: the owner panic must surface"
                    );
                }
            }
            assert!(
                matches!(
                    era.resume_cons_storage(&stopped),
                    Err(RegistrationError::OwnerReserveHeld)
                ),
                "catalog admission must not hide the obligation in its detached allocator"
            );
            assert!(
                matches!(era.shutdown_admission_stopped_for_test(&stopped).unwrap(),
                Err(crate::tagged::gc::MarkFinishError::OwnerReserveHeld(heap)) if heap == era.heap_identity())
            );
            let world_calls = std::cell::Cell::new(0);
            assert!(
                era.collect_stopped(&mut stopped, |keeper, guard, roots| {
                    world_calls.set(world_calls.get() + 1);
                    world_roots(keeper, guard, roots)
                })
                .is_ok(),
                "{abandon:?}: the next collection returns the abandoned lease and then collects"
            );
            assert_eq!(world_calls.get(), 1);
            with_stopped_legacy_heap(&era, &stopped, |heap| {
                assert!(
                    !heap.has_owner_cons_reserves(),
                    "{abandon:?}: the lease table discharged the abandoned book"
                );
            });
            complete(stopped);
            assert!(
                era.start_cons_storage().is_ok(),
                "{abandon:?}: admission proceeds once the lease is back"
            );
            let mut stopped = era.stop().unwrap();
            era.return_cons_storage(&stopped).unwrap();
            stopped.trace(|_, _| Ok(())).unwrap();
            complete(stopped);
            let (collector, keeper) = era.finish().unwrap();
            drop(collector);
            drop(keeper);
        });
    }
}

/// L6.5 session row. An admitted era holds a cons reserve and
/// `collect_stopped` runs. The session returns that book and then collects.
/// It does not reach `assert_no_owner_cons_reserves`. An ordinary
/// `TaggedHeap::collect` while a lease is live is
/// [`owner_cons_reserve_ordinary_gc_refuses_a_live_lease`].
pub(super) fn owner_cons_reserve_main_gc_returns_the_book_then_collects<K, W>(
    roots_era: &mut dyn FnMut(&mut dyn for<'e> FnMut(ParallelHeapEra<'e, K>, RootsFixture)),
    world_roots: W,
) where
    K: EraKeeper + std::fmt::Debug,
    W: Copy
        + for<'k, 's, 'e, 'o> Fn(
            &'k K,
            &'s mut AllStopped<'e>,
            &'o mut Vec<Value>,
        ) -> Result<
            Vec<*mut *mut crate::tagged::header::MarkerObj>,
            RendezvousError,
        >,
{
    roots_era(&mut |era, _inputs| {
        era.start_cons_storage().unwrap();
        let mut stopped = era.stop().unwrap();
        era.return_cons_storage(&stopped).unwrap();
        let mut reserve = OwnerEraReserve::new();
        with_stopped_legacy_heap(&era, &stopped, |heap| {
            reserve
                .grant_at_stop(&stopped, heap, true, MeasuredInterval::zero())
                .unwrap();
        });
        assert!(reserve.holds_reserve());
        assert!(
            era.collect_stopped(&mut stopped, world_roots).is_ok(),
            "the session returns the outstanding book and then collects"
        );
        assert!(
            !reserve.holds_reserve(),
            "the keeper return cleared the live book"
        );
        with_stopped_legacy_heap(&era, &stopped, |heap| {
            assert!(
                !heap.has_owner_cons_reserves(),
                "the ordinary entry left no owner cons reserve"
            );
        });
        complete(stopped);
        let (collector, keeper) = era.finish().unwrap();
        drop(collector);
        drop(keeper);
    });
}

fn panic_text(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(text) = payload.downcast_ref::<&str>() {
        (*text).to_string()
    } else if let Some(text) = payload.downcast_ref::<String>() {
        text.clone()
    } else {
        String::from("non-string panic")
    }
}

/// An admitted era holds a closed cons reserve under the current stop.
/// Resume refuses that lease, so the main thread requests a GC here.
/// The request must return the lease and collect through the stop
/// session. It must not reach `assert_no_owner_cons_reserves`.
pub(super) fn owner_cons_reserve_ordinary_request_routes_through_stop<K, W>(
    roots_era: &mut dyn FnMut(&mut dyn for<'e> FnMut(ParallelHeapEra<'e, K>, RootsFixture)),
    world_roots: W,
) where
    K: EraKeeper + std::fmt::Debug,
    W: Copy
        + for<'k, 's, 'e, 'o> Fn(
            &'k K,
            &'s mut AllStopped<'e>,
            &'o mut Vec<Value>,
        ) -> Result<
            Vec<*mut *mut crate::tagged::header::MarkerObj>,
            RendezvousError,
        >,
{
    roots_era(&mut |era, _inputs| {
        era.start_cons_storage().unwrap();
        let mut stopped = era.stop().unwrap();
        era.return_cons_storage(&stopped).unwrap();
        let mut reserve = OwnerEraReserve::new();
        with_stopped_legacy_heap(&era, &stopped, |heap| {
            reserve
                .grant_at_stop(&stopped, heap, true, MeasuredInterval::zero())
                .unwrap();
        });
        assert!(
            reserve.holds_reserve(),
            "the closed book is still outstanding"
        );
        // Resume reports OwnerReserveHeld for a live lease. That order is
        // the caller's convention: this request does not enforce it.
        // SAFETY: `world_roots` is the core shell's canonical Baton World-root
        // walk for this stopped era.
        let result = unsafe { era.collect_requested(&mut stopped, world_roots) };
        assert!(
            result.is_ok(),
            "the main-thread request routes through the stop session: {result:?}"
        );
        assert!(
            !reserve.holds_reserve(),
            "the session returned the closed lease before collecting"
        );
        complete(stopped);
        let (collector, keeper) = era.finish().unwrap();
        drop(collector);
        drop(keeper);
    });
}

/// A closed live lease makes resume a permanent refusal.
///
/// A second resume stays refused. The lease clears only when the stop
/// session collects, and resume then succeeds. This row was red while
/// resume still reported `Busy`.
pub(super) fn owner_cons_reserve_resume_of_a_live_lease_is_not_busy<K, W>(
    roots_era: &mut dyn FnMut(&mut dyn for<'e> FnMut(ParallelHeapEra<'e, K>, RootsFixture)),
    world_roots: W,
) where
    K: EraKeeper + std::fmt::Debug,
    W: Copy
        + for<'k, 's, 'e, 'o> Fn(
            &'k K,
            &'s mut AllStopped<'e>,
            &'o mut Vec<Value>,
        ) -> Result<
            Vec<*mut *mut crate::tagged::header::MarkerObj>,
            RendezvousError,
        >,
{
    roots_era(&mut |era, _inputs| {
        era.start_cons_storage().unwrap();
        let mut stopped = era.stop().unwrap();
        era.return_cons_storage(&stopped).unwrap();
        let mut reserve = OwnerEraReserve::new();
        with_stopped_legacy_heap(&era, &stopped, |heap| {
            reserve
                .grant_at_stop(&stopped, heap, true, MeasuredInterval::zero())
                .unwrap();
        });
        assert!(
            reserve.holds_reserve(),
            "the closed book is still outstanding"
        );
        let first = era.resume_cons_storage(&stopped);
        assert_eq!(
            first,
            Err(RegistrationError::OwnerReserveHeld),
            "a live lease is permanent, not a transient resume miss"
        );
        assert_eq!(
            RendezvousError::from(first.unwrap_err()),
            RendezvousError::Registration(RegistrationError::OwnerReserveHeld),
            "the rendezvous conversion names the lease and stays off Busy"
        );
        let second = era.resume_cons_storage(&stopped);
        assert_eq!(
            second,
            Err(RegistrationError::OwnerReserveHeld),
            "retrying resume does not clear the lease"
        );
        assert!(
            reserve.holds_reserve(),
            "a refused resume leaves the book outstanding"
        );
        // SAFETY: `world_roots` is the core shell's canonical Baton World-root
        // walk for this stopped era.
        let collected = unsafe { era.collect_requested(&mut stopped, world_roots) };
        assert!(
            collected.is_ok(),
            "the stop session returns the lease: {collected:?}"
        );
        assert!(!reserve.holds_reserve(), "collection cleared the lease");
        era.resume_cons_storage(&stopped).unwrap();
        // Resume detaches the catalog. Finish restores the serial heap only
        // after that catalog is returned.
        era.return_cons_storage(&stopped).unwrap();
        complete(stopped);
        let (collector, keeper) = era.finish().unwrap();
        drop(collector);
        drop(keeper);
    });
}

/// Ordinary `TaggedHeap::collect` while a lease still has an open run.
///
/// The direct entry must refuse and leave the book returnable. The serial
/// mint `StoppedWorldProof::with_stopped_world` refuses first, before any
/// heap state changes: no stopped-world proof exists while a lease is
/// outstanding. Each collector entry keeps its own
/// `assert_no_owner_cons_reserves` backstop for the parallel mint, which
/// admits parked reserves. It must not rewind the block under the open
/// run. A closed book uses `collect_requested`, which enters the stop
/// session. This row is red on 9c6133fae3: the infallible entry returns
/// the lease, `close_for_stop` sticks on `InvalidReserve`, and the owner
/// cursor and the free list hand out the same cell.
pub(super) fn owner_cons_reserve_ordinary_gc_refuses_a_live_lease<K, W>(
    roots_era: &mut dyn FnMut(&mut dyn for<'e> FnMut(ParallelHeapEra<'e, K>, RootsFixture)),
    _world_roots: W,
) where
    K: EraKeeper + std::fmt::Debug,
    W: Copy
        + for<'k, 's, 'e, 'o> Fn(
            &'k K,
            &'s mut AllStopped<'e>,
            &'o mut Vec<Value>,
        ) -> Result<
            Vec<*mut *mut crate::tagged::header::MarkerObj>,
            RendezvousError,
        >,
{
    use crate::tagged::header::{ConsCdrWord, ConsWord};
    use std::mem::size_of;
    use std::panic::{AssertUnwindSafe, catch_unwind};

    roots_era(&mut |era, _inputs| {
        era.start_cons_storage().unwrap();
        let mut stopped = era.stop().unwrap();
        era.return_cons_storage(&stopped).unwrap();
        let refused = with_stopped_legacy_heap(&era, &stopped, |heap| {
            let mut reserve = OwnerEraReserve::new();
            let mut region = OwnerAllocRegion::new();
            reserve
                .grant_at_stop(&stopped, heap, true, MeasuredInterval::zero())
                .unwrap();
            reserve.carve_cons(heap, &mut region).unwrap();
            let handed_addr = region.take_cons_cell().unwrap();
            let handed = reserve_tests::handed_cons(handed_addr);
            reserve.note_cons_taken(1);
            let tail_bytes = reserve.open_cons_tail_bytes();
            assert!(tail_bytes >= size_of::<ConsCell>(), "the run has a tail");
            let tail_addr = handed_addr + size_of::<ConsCell>();
            let tail_cells = tail_bytes / size_of::<ConsCell>();
            // SAFETY: the tail is this run's exclusive unhanded cells. Sweep
            // writes a free link into each unmarked cell.
            unsafe {
                for index in 0..tail_cells {
                    (tail_addr as *mut ConsCell).add(index).write(ConsCell {
                        car: ConsWord::new(Value::NIL),
                        cdr_or_next: ConsCdrWord::new(Value::NIL),
                    });
                }
            }
            let outcome = catch_unwind(AssertUnwindSafe(|| {
                heap.collect_rooted(std::iter::once(handed));
            }));
            match outcome {
                Err(payload) => {
                    // `&payload` is the box. Downcast sees that wrapper, not
                    // the `&str` the assert actually panicked with.
                    let text = panic_text(&*payload);
                    assert!(
                        text.contains(
                            "StoppedWorldProof::with_stopped_world: owner cons reserves are outstanding"
                        ),
                        "ordinary GC refused for another reason: {text}"
                    );
                    assert!(
                        reserve.holds_reserve(),
                        "a refusal must leave the lease in the table"
                    );
                    assert!(
                        region.take_cons_cell() == Some(tail_addr),
                        "a refusal must leave the owner cursor on its tail"
                    );
                    // The probe handed one more cell. Account it, then close.
                    reserve.note_cons_taken(1);
                    reserve.close_for_stop(heap, &mut region).unwrap();
                    reserve.return_unused_before_sweep(&stopped, heap).unwrap();
                    true
                }
                Ok(()) => {
                    let close = reserve.close_for_stop(heap, &mut region);
                    let next = if region.is_closed() {
                        None
                    } else {
                        region.take_cons_cell()
                    };
                    let fresh = heap.alloc_cons(Value::NIL, Value::NIL);
                    let fresh_addr = fresh.as_cons_ptr().map(|cell| cell as usize);
                    panic!(
                        "ordinary GC reclaimed a live open lease: close={close:?} next={next:#x?} fresh={fresh_addr:#x?} tail={tail_addr:#x} holds={}",
                        reserve.holds_reserve()
                    );
                }
            }
        });
        assert!(
            refused,
            "ordinary GC with a live lease must refuse before reclaiming it"
        );
        stopped.trace(|_, _| Ok(())).unwrap();
        complete(stopped);
        let (collector, keeper) = era.finish().unwrap();
        drop(collector);
        drop(keeper);
    });
}

/// A poisoned cons allocator never clears. The session must report that as
/// `Publication`, the non-transient class, so a Busy retry cannot spin.
pub(super) fn owner_cons_reserve_poisoned_allocator_is_publication<K, W>(
    roots_era: &mut dyn FnMut(&mut dyn for<'e> FnMut(ParallelHeapEra<'e, K>, RootsFixture)),
    world_roots: W,
) where
    K: EraKeeper + std::fmt::Debug,
    W: Copy
        + for<'k, 's, 'e, 'o> Fn(
            &'k K,
            &'s mut AllStopped<'e>,
            &'o mut Vec<Value>,
        ) -> Result<
            Vec<*mut *mut crate::tagged::header::MarkerObj>,
            RendezvousError,
        >,
{
    roots_era(&mut |era, _inputs| {
        era.start_cons_storage().unwrap();
        let mut stopped = era.stop().unwrap();
        era.return_cons_storage(&stopped).unwrap();
        let mut reserve = OwnerEraReserve::new();
        with_stopped_legacy_heap(&era, &stopped, |heap| {
            reserve
                .grant_at_stop(&stopped, heap, true, MeasuredInterval::zero())
                .unwrap();
            heap.cons_allocator.poison_storage_for_test();
        });
        let result = era.collect_stopped(&mut stopped, world_roots);
        with_stopped_legacy_heap(&era, &stopped, |heap| {
            heap.cons_allocator.clear_storage_poison_for_test();
            reserve.return_unused_before_sweep(&stopped, heap).unwrap();
        });
        assert_eq!(
            result.err(),
            Some(RendezvousError::Publication),
            "a poisoned allocator is permanent and must not be retried as Busy"
        );
        stopped.trace(|_, _| Ok(())).unwrap();
        complete(stopped);
        let (collector, keeper) = era.finish().unwrap();
        drop(collector);
        drop(keeper);
    });
}

/// A reserved-block count with an empty lease table is what a mid-return
/// unwind leaves behind. The count stands in for that wedge: the return
/// took the table and did not discharge every block. Two stopped
/// collections both report `Publication`, because the next walk still
/// sees an empty table and the count does not clear.
pub(super) fn owner_cons_reserve_leftover_count_is_publication<K, W>(
    roots_era: &mut dyn FnMut(&mut dyn for<'e> FnMut(ParallelHeapEra<'e, K>, RootsFixture)),
    world_roots: W,
) where
    K: EraKeeper + std::fmt::Debug,
    W: Copy
        + for<'k, 's, 'e, 'o> Fn(
            &'k K,
            &'s mut AllStopped<'e>,
            &'o mut Vec<Value>,
        ) -> Result<
            Vec<*mut *mut crate::tagged::header::MarkerObj>,
            RendezvousError,
        >,
{
    roots_era(&mut |era, _inputs| {
        era.start_cons_storage().unwrap();
        let mut stopped = era.stop().unwrap();
        era.return_cons_storage(&stopped).unwrap();
        with_stopped_legacy_heap(&era, &stopped, |heap| {
            assert!(
                !heap.has_owner_cons_reserves(),
                "a fresh stop holds no owner cons count"
            );
            // No lease is inserted. The count alone is the wedge's leftover.
            heap.cons_allocator.credit_owner_reserved_block();
            assert!(
                heap.has_owner_cons_reserves(),
                "the leftover count is visible with an empty lease table"
            );
        });
        assert_eq!(
            era.collect_stopped(&mut stopped, world_roots).err(),
            Some(RendezvousError::Publication),
            "a leftover count is permanent and must not be retried as Busy"
        );
        assert_eq!(
            era.collect_stopped(&mut stopped, world_roots).err(),
            Some(RendezvousError::Publication),
            "a second stop still sees the leftover count"
        );
        with_stopped_legacy_heap(&era, &stopped, |heap| {
            heap.cons_allocator.return_owner_reserved_blocks(1);
            assert!(!heap.has_owner_cons_reserves());
        });
        stopped.trace(|_, _| Ok(())).unwrap();
        complete(stopped);
        let (collector, keeper) = era.finish().unwrap();
        drop(collector);
        drop(keeper);
    });
}

/// The session, not an explicit return, gives a partly carved block back.
/// The rooted handed cell stays, the unhanded tail is rewound, and the next
/// allocation is a different cell.
pub(super) fn owner_cons_reserve_session_return_keeps_handed_cell_and_reclaims_tail<K, W>(
    roots_era: &mut dyn FnMut(&mut dyn for<'e> FnMut(ParallelHeapEra<'e, K>, RootsFixture)),
    world_roots: W,
) where
    K: EraKeeper + std::fmt::Debug,
    W: Copy
        + for<'k, 's, 'e, 'o> Fn(
            &'k K,
            &'s mut AllStopped<'e>,
            &'o mut Vec<Value>,
        ) -> Result<
            Vec<*mut *mut crate::tagged::header::MarkerObj>,
            RendezvousError,
        >,
{
    use crate::tagged::transport::SharedRoot;

    roots_era(&mut |era, _inputs| {
        era.start_cons_storage().unwrap();
        let mut stopped = era.stop().unwrap();
        era.return_cons_storage(&stopped).unwrap();
        // The book must stay alive until the session empties the lease.
        // Dropping it at the end of the heap closure panics in debug while
        // the range is still outstanding.
        let mut reserve = OwnerEraReserve::new();
        let (root, block_index, handed_addr) = with_stopped_legacy_heap(&era, &stopped, |heap| {
            let mut region = OwnerAllocRegion::new();
            reserve
                .grant_at_stop(&stopped, heap, true, MeasuredInterval::zero())
                .unwrap();
            reserve.carve_cons(heap, &mut region).unwrap();
            let handed_addr = region.take_cons_cell().unwrap();
            let handed = reserve_tests::handed_cons(handed_addr);
            // SAFETY: `handed_addr` is the cell just taken from this run.
            unsafe {
                (*(handed_addr as *mut ConsCell)).set_car(Value::fixnum(1701));
            }
            reserve.note_cons_taken(1);
            assert!(reserve.open_cons_tail_bytes() > 0, "a tail remains");
            let block_index = reserve.first_leased_block_for_test();
            reserve.close_for_stop(heap, &mut region).unwrap();
            // The session returns the lease. This row does not.
            // SAFETY: this cell was just taken from this run and written
            // with car 1701. The keeper of this stop registers it before
            // the session collects.
            let root = unsafe { SharedRoot::new(heap, handed) };
            (root, block_index, handed_addr)
        });
        assert!(
            reserve.holds_reserve(),
            "close leaves the lease for the session"
        );
        assert!(
            era.collect_stopped(&mut stopped, world_roots).is_ok(),
            "the session returns the closed lease and then collects"
        );
        assert!(
            !reserve.holds_reserve(),
            "the session emptied the lease before this book drops"
        );
        with_stopped_legacy_heap(&era, &stopped, |heap| {
            let value = root.materialize(heap).unwrap().value();
            assert_eq!(value.cons_car(), Value::fixnum(1701));
            let block = &heap.cons_blocks[block_index];
            assert_eq!(
                block.next_index(),
                1,
                "the unhanded tail was rewound to the handed cell"
            );
            let cell = std::mem::size_of::<ConsCell>();
            let tail_addr = handed_addr + cell;
            // Closing the region ends this block's bump, so the next
            // alloc_cons comes from another block. Reclaim is the cursor
            // sitting on the tail cell, which the sweep does not walk.
            assert_eq!(
                tail_addr,
                block.base_addr() + block.next_index() * cell,
                "the tail cell is the bump cursor and is not in the swept prefix"
            );
            let fresh = heap.alloc_cons(Value::NIL, Value::NIL);
            assert_ne!(
                fresh.as_cons_ptr().map(|cell| cell as usize),
                Some(handed_addr),
                "the next allocation must not hand out the surviving cell"
            );
        });
        complete(stopped);
        let (collector, keeper) = era.finish().unwrap();
        drop(collector);
        drop(keeper);
    });
}

/// One abandoned registration is reclaimed at `retire_rooted`. A second
/// registration's closed lease stays in the table and in the count. The
/// full-table walk still returns that survivor afterwards.
pub(super) fn owner_cons_reserve_retire_rooted_reclaims_one_registration<K>(
    roots_era: &mut dyn FnMut(&mut dyn for<'e> FnMut(ParallelHeapEra<'e, K>, RootsFixture)),
) where
    K: EraKeeper + std::fmt::Debug,
{
    roots_era(&mut |era, _inputs| {
        era.start_cons_storage().unwrap();
        let mut owner_a = activate(era.register(1741, 0).unwrap(), era.heap_identity(), 1741);
        let mut owner_b = activate(era.register(1742, 0).unwrap(), era.heap_identity(), 1742);
        let key_a = owner_a.key();
        let key_b = owner_b.key();
        assert_ne!(key_a.registration, key_b.registration);
        owner_a.enter_native(&[]).unwrap();
        owner_b.enter_native(&[]).unwrap();
        let mut stopped = era.stop().unwrap();
        era.return_cons_storage(&stopped).unwrap();
        let (block_a, block_b) = with_stopped_legacy_heap(&era, &stopped, |heap| {
            let mut book_a = OwnerEraReserve::for_registration(key_a);
            let mut book_b = OwnerEraReserve::for_registration(key_b);
            book_a
                .grant_at_stop_for_registration(
                    &stopped,
                    heap,
                    true,
                    MeasuredInterval::zero(),
                    key_a,
                )
                .unwrap();
            book_b
                .grant_at_stop_for_registration(
                    &stopped,
                    heap,
                    true,
                    MeasuredInterval::zero(),
                    key_b,
                )
                .unwrap();
            assert_eq!(heap.cons_allocator.owner_reserved_blocks(), 2);
            let block_a = book_a.first_leased_block_for_test();
            let block_b = book_b.first_leased_block_for_test();
            assert_ne!(block_a, block_b);
            let closed_a = book_a.into_closed().unwrap();
            let closed_b = book_b.into_closed().unwrap();
            std::mem::forget(closed_a);
            std::mem::forget(closed_b);
            (block_a, block_b)
        });
        stopped.trace(|_, _| Ok(())).unwrap();
        complete(stopped);
        retire(owner_a);
        era.core.reclaim_retired_owner_cons().unwrap();
        {
            let mut collector = era.core.collector.borrow_mut();
            let heap = collector.as_mut().unwrap().registration_heap_mut();
            let registrations = heap.cons_allocator.owner_cons_registrations_for_test();
            assert_eq!(
                (
                    heap.cons_allocator.owner_reserved_blocks(),
                    registrations,
                    heap.cons_blocks[block_a].next_index(),
                    heap.cons_blocks[block_b].next_index(),
                ),
                (
                    1,
                    vec![Some(key_b.registration())],
                    0,
                    crate::tagged::gc::CONS_BLOCK_SIZE,
                ),
                "retire_rooted reclaims only the retiring registration"
            );
            heap.return_leased_owner_cons_reserves();
            assert!(
                !heap.has_owner_cons_reserves(),
                "the full-table walk still returns the lease that did not retire"
            );
        }
        retire(owner_b);
        let (collector, keeper) = era.finish().unwrap();
        drop(collector);
        drop(keeper);
    });
}

/// C-R1 queue hygiene: retiring an owner that never held a lease (or already
/// returned its lease explicitly) must not enqueue an entry, and a full stop
/// walk drains any queued retired registrations once all leases are returned.
pub(super) fn owner_cons_reserve_retire_queue_hygiene_skips_unleased_and_drains_at_stop<K, W>(
    roots_era: &mut dyn FnMut(&mut dyn for<'e> FnMut(ParallelHeapEra<'e, K>, RootsFixture)),
    world_roots: W,
) where
    K: EraKeeper + std::fmt::Debug,
    W: Copy
        + for<'k, 's, 'e, 'o> Fn(
            &'k K,
            &'s mut AllStopped<'e>,
            &'o mut Vec<Value>,
        ) -> Result<
            Vec<*mut *mut crate::tagged::header::MarkerObj>,
            RendezvousError,
        >,
{
    roots_era(&mut |era, _inputs| {
        era.start_cons_storage().unwrap();
        let mut unleased = activate(era.register(1751, 0).unwrap(), era.heap_identity(), 1751);
        unleased.enter_native(&[]).unwrap();
        retire(unleased);
        assert_eq!(
            era.core.retired_owner_cons_len_for_test(),
            0,
            "retiring an owner without a lease must not grow the retired queue"
        );

        let mut returned_owner =
            activate(era.register(1752, 0).unwrap(), era.heap_identity(), 1752);
        let mut abandoned_owner =
            activate(era.register(1753, 0).unwrap(), era.heap_identity(), 1753);
        let key_returned = returned_owner.key();
        let key_abandoned = abandoned_owner.key();
        returned_owner.enter_native(&[]).unwrap();
        abandoned_owner.enter_native(&[]).unwrap();
        let mut stopped = era.stop().unwrap();
        era.return_cons_storage(&stopped).unwrap();
        with_stopped_legacy_heap(&era, &stopped, |heap| {
            let mut book_returned = OwnerEraReserve::for_registration(key_returned);
            let mut book_abandoned = OwnerEraReserve::for_registration(key_abandoned);
            book_returned
                .grant_at_stop_for_registration(
                    &stopped,
                    heap,
                    true,
                    MeasuredInterval::zero(),
                    key_returned,
                )
                .unwrap();
            book_abandoned
                .grant_at_stop_for_registration(
                    &stopped,
                    heap,
                    true,
                    MeasuredInterval::zero(),
                    key_abandoned,
                )
                .unwrap();
            book_returned
                .return_unused_before_sweep(&stopped, heap)
                .unwrap();
            std::mem::forget(book_abandoned.into_closed().unwrap());
        });
        stopped.trace(|_, _| Ok(())).unwrap();
        complete(stopped);

        retire(returned_owner);
        assert_eq!(
            era.core.retired_owner_cons_len_for_test(),
            0,
            "retiring an owner whose lease was already returned must not enqueue"
        );

        retire(abandoned_owner);
        assert_eq!(
            era.core.retired_owner_cons_len_for_test(),
            1,
            "retiring an owner with an abandoned lease queues its registration"
        );

        // Skip `reclaim_retired_owner_cons`; the full stop walk returns the
        // lease and must also drain the retired queue.
        let mut stopped = era.stop().unwrap();
        era.collect_stopped(&mut stopped, world_roots).unwrap();
        assert_eq!(
            era.core.retired_owner_cons_len_for_test(),
            0,
            "the full stop walk must drain retired registrations once leases clear"
        );
        with_stopped_legacy_heap(&era, &stopped, |heap| {
            assert!(!heap.has_owner_cons_reserves());
        });
        complete(stopped);
        let (collector, keeper) = era.finish().unwrap();
        drop(collector);
        drop(keeper);
    });
}

/// C-R2: `retire_rooted` must refuse an open owner-cons book with
/// `OpenRegion`. Once closed, retiring reclaims only the unhanded tail after
/// handed cells, leaving the rooted cell alive across GC and another
/// registration's lease untouched.
pub(super) fn owner_cons_reserve_retire_requires_closed_book_and_reclaims_carved_tail<K, W>(
    roots_era: &mut dyn FnMut(&mut dyn for<'e> FnMut(ParallelHeapEra<'e, K>, RootsFixture)),
    world_roots: W,
) where
    K: EraKeeper + std::fmt::Debug,
    W: Copy
        + for<'k, 's, 'e, 'o> Fn(
            &'k K,
            &'s mut AllStopped<'e>,
            &'o mut Vec<Value>,
        ) -> Result<
            Vec<*mut *mut crate::tagged::header::MarkerObj>,
            RendezvousError,
        >,
{
    use crate::tagged::transport::SharedRoot;

    roots_era(&mut |era, _inputs| {
        era.start_cons_storage().unwrap();
        let mut owner_a = activate(era.register(1761, 0).unwrap(), era.heap_identity(), 1761);
        let mut owner_b = activate(era.register(1762, 0).unwrap(), era.heap_identity(), 1762);
        let key_a = owner_a.key();
        let key_b = owner_b.key();
        owner_a.enter_native(&[]).unwrap();
        owner_b.enter_native(&[]).unwrap();

        let mut stopped = era.stop().unwrap();
        era.return_cons_storage(&stopped).unwrap();
        let mut book_a = OwnerEraReserve::for_registration(key_a);
        let mut region_a = OwnerAllocRegion::new();
        let (root, block_a, block_b, handed_addr) =
            with_stopped_legacy_heap(&era, &stopped, |heap| {
                let mut book_b = OwnerEraReserve::for_registration(key_b);
                book_a
                    .grant_at_stop_for_registration(
                        &stopped,
                        heap,
                        true,
                        MeasuredInterval::zero(),
                        key_a,
                    )
                    .unwrap();
                book_b
                    .grant_at_stop_for_registration(
                        &stopped,
                        heap,
                        true,
                        MeasuredInterval::zero(),
                        key_b,
                    )
                    .unwrap();
                book_a.carve_cons(heap, &mut region_a).unwrap();
                let handed_addr = region_a.take_cons_cell().unwrap();
                let handed = reserve_tests::handed_cons(handed_addr);
                // SAFETY: `handed_addr` is the cell just handed out from this run.
                unsafe {
                    (*(handed_addr as *mut ConsCell)).set_car(Value::fixnum(1761));
                }
                book_a.note_cons_taken(1);
                assert!(
                    book_a.open_cons_tail_bytes() > 0,
                    "an unhanded tail remains"
                );
                let block_a = book_a.first_leased_block_for_test();
                let block_b = book_b.first_leased_block_for_test();
                std::mem::forget(book_b.into_closed().unwrap());
                // SAFETY: `handed` is an initialized cons cell owned by this stopped
                // heap; registering its root keeps it alive across the later GC.
                let root = unsafe { SharedRoot::new(heap, handed) };
                (root, block_a, block_b, handed_addr)
            });
        stopped.trace(|_, _| Ok(())).unwrap();
        complete(stopped);

        // Retiring while `book_a` still has an open carved run must refuse.
        let failure = match owner_a.retire_rooted(&[]) {
            Err(failure) => failure,
            Ok(()) => panic!("retire_rooted must refuse an open owner-cons book"),
        };
        assert_eq!(
            failure.reason,
            RendezvousError::Registration(RegistrationError::OpenRegion),
            "retire_rooted with an open cons book must report OpenRegion"
        );
        assert_eq!(
            era.core.retired_owner_cons_len_for_test(),
            0,
            "a refused retire must not queue the registration"
        );
        let owner_a = failure.into_owner();

        // Close the book, abandon the closed reserve, and retire normally.
        let mut stopped = era.stop().unwrap();
        with_stopped_legacy_heap(&era, &stopped, |heap| {
            book_a.close_for_stop(heap, &mut region_a).unwrap();
        });
        std::mem::forget(book_a.into_closed().unwrap());
        stopped.trace(|_, _| Ok(())).unwrap();
        complete(stopped);

        retire(owner_a);
        era.core.reclaim_retired_owner_cons().unwrap();
        {
            let mut collector = era.core.collector.borrow_mut();
            let heap = collector.as_mut().unwrap().registration_heap_mut();
            assert_eq!(
                (
                    heap.cons_allocator.owner_reserved_blocks(),
                    heap.cons_allocator.owner_cons_registrations_for_test(),
                    heap.cons_blocks[block_a].next_index(),
                    heap.cons_blocks[block_b].next_index(),
                ),
                (
                    1,
                    vec![Some(key_b.registration())],
                    1,
                    crate::tagged::gc::CONS_BLOCK_SIZE,
                ),
                "retire reclaim must rewind A's tail to the handed cell and keep B"
            );
        }

        // Collect at a stop (which also returns B's lease) and confirm the
        // handed cell from A's retired block survived GC.
        let mut stopped = era.stop().unwrap();
        era.collect_stopped(&mut stopped, world_roots).unwrap();
        with_stopped_legacy_heap(&era, &stopped, |heap| {
            let value = root.materialize(heap).unwrap().value();
            assert_eq!(value.cons_car(), Value::fixnum(1761));
            assert_eq!(heap.cons_blocks[block_a].next_index(), 1);
            let fresh = heap.alloc_cons(Value::NIL, Value::NIL);
            assert_ne!(
                fresh.as_cons_ptr().map(|cell| cell as usize),
                Some(handed_addr),
                "the surviving cell from the retired block must not be reallocated"
            );
        });
        complete(stopped);
        retire(owner_b);
        let (collector, keeper) = era.finish().unwrap();
        drop(collector);
        drop(keeper);
    });
}

/// C-R4: `finish`/`prepare_finish` must refuse while any owner-cons lease is
/// live so a lease cannot outlive its era and match a reused registration id.
pub(super) fn owner_cons_reserve_finish_refuses_live_lease_until_reclaimed<K>(
    roots_era: &mut dyn FnMut(&mut dyn for<'e> FnMut(ParallelHeapEra<'e, K>, RootsFixture)),
) where
    K: EraKeeper + std::fmt::Debug,
{
    roots_era(&mut |era, _inputs| {
        era.start_cons_storage().unwrap();
        let mut owner = activate(era.register(1771, 0).unwrap(), era.heap_identity(), 1771);
        let owner_key = owner.key();
        owner.enter_native(&[]).unwrap();
        let mut stopped = era.stop().unwrap();
        era.return_cons_storage(&stopped).unwrap();
        with_stopped_legacy_heap(&era, &stopped, |heap| {
            let mut book = OwnerEraReserve::for_registration(owner_key);
            book.grant_at_stop_for_registration(
                &stopped,
                heap,
                true,
                MeasuredInterval::zero(),
                owner_key,
            )
            .unwrap();
            std::mem::forget(book.into_closed().unwrap());
        });
        stopped.trace(|_, _| Ok(())).unwrap();
        complete(stopped);
        retire(owner);

        let era = match era.finish() {
            Err(failure) => {
                assert_eq!(
                    failure.reason,
                    RegistrationError::OwnerReserveHeld,
                    "finish with a live owner-cons lease must report OwnerReserveHeld"
                );
                failure.into_era()
            }
            Ok((collector, keeper)) => {
                drop(collector);
                drop(keeper);
                panic!("finish must refuse while an owner-cons lease is still live");
            }
        };

        era.core.reclaim_retired_owner_cons().unwrap();
        let (collector, keeper) = era.finish().unwrap();
        drop(collector);
        drop(keeper);
    });
}

/// LOW row: `reclaim_retired_owner_cons` returns `Busy` and re-queues pending
/// registrations both when the collector cell is borrowed and when it is `None`.
pub(super) fn owner_cons_reserve_reclaim_busy_requeues_for_later_apply<K>(
    roots_era: &mut dyn FnMut(&mut dyn for<'e> FnMut(ParallelHeapEra<'e, K>, RootsFixture)),
) where
    K: EraKeeper + std::fmt::Debug,
{
    roots_era(&mut |era, _inputs| {
        era.start_cons_storage().unwrap();
        let mut owner = activate(era.register(1781, 0).unwrap(), era.heap_identity(), 1781);
        let owner_key = owner.key();
        owner.enter_native(&[]).unwrap();
        let mut stopped = era.stop().unwrap();
        era.return_cons_storage(&stopped).unwrap();
        let block_a = with_stopped_legacy_heap(&era, &stopped, |heap| {
            let mut book = OwnerEraReserve::for_registration(owner_key);
            book.grant_at_stop_for_registration(
                &stopped,
                heap,
                true,
                MeasuredInterval::zero(),
                owner_key,
            )
            .unwrap();
            let block_a = book.first_leased_block_for_test();
            std::mem::forget(book.into_closed().unwrap());
            block_a
        });
        stopped.trace(|_, _| Ok(())).unwrap();
        complete(stopped);
        retire(owner);
        assert_eq!(era.core.retired_owner_cons_len_for_test(), 1);

        // Path 1: collector cell is borrowed.
        {
            let _borrowed = era.core.collector.borrow();
            assert_eq!(
                era.core.reclaim_retired_owner_cons(),
                Err(RegistrationError::Busy),
                "a borrowed collector must return Busy and re-queue"
            );
        }
        assert_eq!(era.core.retired_owner_cons_len_for_test(), 1);

        // Path 2: collector option is None.
        let parked = era.core.collector.borrow_mut().take().unwrap();
        let none_result = era.core.reclaim_retired_owner_cons();
        *era.core.collector.borrow_mut() = Some(parked);
        assert_eq!(
            none_result,
            Err(RegistrationError::Busy),
            "an absent collector must return Busy and re-queue"
        );
        assert_eq!(era.core.retired_owner_cons_len_for_test(), 1);

        // Once the collector is available, the re-queued registration reclaims.
        era.core.reclaim_retired_owner_cons().unwrap();
        assert_eq!(era.core.retired_owner_cons_len_for_test(), 0);
        {
            let mut collector = era.core.collector.borrow_mut();
            let heap = collector.as_mut().unwrap().registration_heap_mut();
            assert!(!heap.has_owner_cons_reserves());
            assert_eq!(heap.cons_blocks[block_a].next_index(), 0);
        }
        let (collector, keeper) = era.finish().unwrap();
        drop(collector);
        drop(keeper);
    });
}

/// LOW row: when the cons allocator is poisoned, `reclaim_retired_owner_cons`
/// leaves the lease intact and re-queues the registration; clearing poison
/// lets a subsequent reclaim discharge it.
pub(super) fn owner_cons_reserve_reclaim_poisoned_allocator_requeues<K>(
    roots_era: &mut dyn FnMut(&mut dyn for<'e> FnMut(ParallelHeapEra<'e, K>, RootsFixture)),
) where
    K: EraKeeper + std::fmt::Debug,
{
    roots_era(&mut |era, _inputs| {
        era.start_cons_storage().unwrap();
        let mut owner = activate(era.register(1782, 0).unwrap(), era.heap_identity(), 1782);
        let owner_key = owner.key();
        owner.enter_native(&[]).unwrap();
        let mut stopped = era.stop().unwrap();
        era.return_cons_storage(&stopped).unwrap();
        let block_a = with_stopped_legacy_heap(&era, &stopped, |heap| {
            let mut book = OwnerEraReserve::for_registration(owner_key);
            book.grant_at_stop_for_registration(
                &stopped,
                heap,
                true,
                MeasuredInterval::zero(),
                owner_key,
            )
            .unwrap();
            let block_a = book.first_leased_block_for_test();
            std::mem::forget(book.into_closed().unwrap());
            block_a
        });
        stopped.trace(|_, _| Ok(())).unwrap();
        complete(stopped);
        retire(owner);

        {
            let mut collector = era.core.collector.borrow_mut();
            collector
                .as_mut()
                .unwrap()
                .registration_heap_mut()
                .cons_allocator
                .poison_storage_for_test();
        }
        era.core.reclaim_retired_owner_cons().unwrap();
        assert_eq!(
            era.core.retired_owner_cons_len_for_test(),
            1,
            "poisoned allocator must re-queue the registration"
        );
        {
            let mut collector = era.core.collector.borrow_mut();
            let heap = collector.as_mut().unwrap().registration_heap_mut();
            assert_eq!(heap.cons_allocator.owner_reserved_blocks(), 1);
            assert_eq!(
                heap.cons_blocks[block_a].next_index(),
                crate::tagged::gc::CONS_BLOCK_SIZE
            );
            heap.cons_allocator.clear_storage_poison_for_test();
        }

        era.core.reclaim_retired_owner_cons().unwrap();
        assert_eq!(era.core.retired_owner_cons_len_for_test(), 0);
        {
            let mut collector = era.core.collector.borrow_mut();
            let heap = collector.as_mut().unwrap().registration_heap_mut();
            assert!(!heap.has_owner_cons_reserves());
            assert_eq!(heap.cons_blocks[block_a].next_index(), 0);
        }
        let (collector, keeper) = era.finish().unwrap();
        drop(collector);
        drop(keeper);
    });
}

/// LOW row: calling reclaim with a non-keeper thread identity returns
/// `WrongThread` without draining the queue or touching the lease.
pub(super) fn owner_cons_reserve_reclaim_refuses_wrong_thread<K>(
    roots_era: &mut dyn FnMut(&mut dyn for<'e> FnMut(ParallelHeapEra<'e, K>, RootsFixture)),
) where
    K: EraKeeper + std::fmt::Debug,
{
    roots_era(&mut |era, _inputs| {
        era.start_cons_storage().unwrap();
        let mut owner = activate(era.register(1783, 0).unwrap(), era.heap_identity(), 1783);
        let owner_key = owner.key();
        owner.enter_native(&[]).unwrap();
        let mut stopped = era.stop().unwrap();
        era.return_cons_storage(&stopped).unwrap();
        let block_a = with_stopped_legacy_heap(&era, &stopped, |heap| {
            let mut book = OwnerEraReserve::for_registration(owner_key);
            book.grant_at_stop_for_registration(
                &stopped,
                heap,
                true,
                MeasuredInterval::zero(),
                owner_key,
            )
            .unwrap();
            let block_a = book.first_leased_block_for_test();
            std::mem::forget(book.into_closed().unwrap());
            block_a
        });
        stopped.trace(|_, _| Ok(())).unwrap();
        complete(stopped);
        retire(owner);

        let other_thread = std::thread::spawn(|| std::thread::current().id())
            .join()
            .unwrap();
        assert_ne!(other_thread, std::thread::current().id());
        assert_eq!(
            era.core.reclaim_retired_owner_cons_as(other_thread),
            Err(RegistrationError::WrongThread),
            "a non-keeper thread id must be refused with WrongThread"
        );
        assert_eq!(
            era.core.retired_owner_cons_len_for_test(),
            1,
            "WrongThread must leave the retired queue intact"
        );
        {
            let mut collector = era.core.collector.borrow_mut();
            let heap = collector.as_mut().unwrap().registration_heap_mut();
            assert_eq!(heap.cons_allocator.owner_reserved_blocks(), 1);
            assert_eq!(
                heap.cons_blocks[block_a].next_index(),
                crate::tagged::gc::CONS_BLOCK_SIZE
            );
        }

        era.core.reclaim_retired_owner_cons().unwrap();
        assert_eq!(era.core.retired_owner_cons_len_for_test(), 0);
        let (collector, keeper) = era.finish().unwrap();
        drop(collector);
        drop(keeper);
    });
}

pub(super) fn owner_cons_reserve_detached_exhaustion_and_keeper_return_folds_pacing<K, W>(
    roots_era: &mut dyn FnMut(&mut dyn for<'e> FnMut(ParallelHeapEra<'e, K>, RootsFixture)),
    world_roots: W,
) where
    K: EraKeeper + std::fmt::Debug,
    W: Copy
        + for<'k, 's, 'e, 'o> Fn(
            &'k K,
            &'s mut AllStopped<'e>,
            &'o mut Vec<Value>,
        ) -> Result<
            Vec<*mut *mut crate::tagged::header::MarkerObj>,
            RendezvousError,
        >,
{
    use crate::tagged::gc::{CONS_BLOCK_SIZE, ClosedBook, MemoryUseCountSlot};

    roots_era(&mut |era, _inputs| {
        era.start_cons_storage().unwrap();
        let mut owner = activate(era.register(1784, 0).unwrap(), era.heap_identity(), 1784);
        let mut other = activate(era.register(1785, 0).unwrap(), era.heap_identity(), 1785);
        let owner_key = owner.key();
        let other_key = other.key();
        owner.enter_native(&[]).unwrap();
        other.enter_native(&[]).unwrap();
        let mut stopped = era.stop().unwrap();
        era.return_cons_storage(&stopped).unwrap();
        let cons_slot = MemoryUseCountSlot::ConsCells.index();
        let mut reserve = OwnerEraReserve::for_registration(owner_key);
        let cons_before = with_stopped_legacy_heap(&era, &stopped, |heap| {
            let before = heap.memory_use_counts_snapshot()[cons_slot];
            // 1. Grant 1 block for detached exhaustion.
            reserve
                .grant_at_stop_for_registration(
                    &stopped,
                    heap,
                    true,
                    MeasuredInterval::zero(),
                    owner_key,
                )
                .unwrap();

            // 2. Verify attached carve refuses detached close without mutating.
            let mut attached = OwnerEraReserve::for_registration(other_key);
            let mut attached_region = OwnerAllocRegion::new();
            attached
                .grant_at_stop_for_registration(
                    &stopped,
                    heap,
                    true,
                    MeasuredInterval::zero(),
                    other_key,
                )
                .unwrap();
            attached.carve_cons(heap, &mut attached_region).unwrap();
            assert_eq!(
                attached
                    .close_for_stop_detached(&mut attached_region)
                    .expect_err("attached carve must refuse detached close"),
                ReserveError::InvalidReserve
            );
            assert!(!attached_region.is_closed());
            attached.close_for_stop(heap, &mut attached_region).unwrap();
            attached.return_unused_before_sweep(&stopped, heap).unwrap();
            assert_eq!(heap.memory_use_counts_snapshot()[cons_slot], before);
            before
        });

        // Exhaust the entire granted block while detached (no &mut TaggedHeap).
        let mut region = OwnerAllocRegion::new();
        let mut handed_total = 0usize;
        loop {
            match reserve.carve_cons_detached(&mut region) {
                Ok(()) => {}
                Err(ReserveError::ReserveMiss) => break,
                Err(error) => panic!("detached carve: {error:?}"),
            }
            while let Some(cell) = region.take_cons_cell() {
                reserve_tests::handed_cons(cell);
                handed_total += 1;
            }
            let _closed: ClosedBook = reserve.close_for_stop_detached(&mut region).unwrap();
        }
        assert_eq!(handed_total, CONS_BLOCK_SIZE);
        assert!(region.is_closed());
        assert!(reserve.holds_reserve());

        // Let the keeper stop collection return the lease via
        // `return_leased_owner_cons_reserves()` and fold pending pacing before
        // `restore_legacy_for_collection` (no DestinationOccupied).
        era.collect_stopped(&mut stopped, |keeper, guard, roots| {
            world_roots(keeper, guard, roots)
        })
        .expect("keeper return + collection must fold detached pacing cleanly");
        assert!(!reserve.holds_reserve());

        // Subsequent explicit return on the already-returned book is a no-op
        // and must not double-charge.
        with_stopped_legacy_heap(&era, &stopped, |heap| {
            let after_collect = heap.memory_use_counts_snapshot()[cons_slot];
            assert_eq!(after_collect - cons_before, CONS_BLOCK_SIZE as u64);
            reserve.return_unused_before_sweep(&stopped, heap).unwrap();
            assert_eq!(heap.memory_use_counts_snapshot()[cons_slot], after_collect);
        });

        complete(stopped);
        retire(owner);
        retire(other);
        let (mut collector, keeper) = era.finish().unwrap();
        let after_finish = collector
            .registration_heap_mut()
            .memory_use_counts_snapshot()[cons_slot];
        assert_eq!(after_finish - cons_before, CONS_BLOCK_SIZE as u64);
        drop(collector);
        drop(keeper);
    });
}

/// SHOULD-FIX 3 backstop row: if an owner reaches a stop with a detached run
/// still open (`OwnerConsLease::open_run == true`), `collect_stopped` MUST
/// refuse with `RendezvousError::Publication` without rewinding `carve_at`,
/// sweeping live cells, or wedging the subsequent close and collection.
pub(super) fn owner_cons_reserve_open_detached_run_refuses_collection_with_publication<K, W>(
    roots_era: &mut dyn FnMut(&mut dyn for<'e> FnMut(ParallelHeapEra<'e, K>, RootsFixture)),
    world_roots: W,
) where
    K: EraKeeper + std::fmt::Debug,
    W: Copy
        + for<'k, 's, 'e, 'o> Fn(
            &'k K,
            &'s mut AllStopped<'e>,
            &'o mut Vec<Value>,
        ) -> Result<
            Vec<*mut *mut crate::tagged::header::MarkerObj>,
            RendezvousError,
        >,
{
    use crate::tagged::gc::{CONS_BLOCK_SIZE, ClosedBook, MemoryUseCountSlot};

    roots_era(&mut |era, _inputs| {
        era.start_cons_storage().unwrap();
        let mut owner = activate(era.register(1786, 0).unwrap(), era.heap_identity(), 1786);
        let owner_key = owner.key();
        owner.enter_native(&[]).unwrap();
        let mut stopped = era.stop().unwrap();
        era.return_cons_storage(&stopped).unwrap();
        let cons_slot = MemoryUseCountSlot::ConsCells.index();
        let mut reserve = OwnerEraReserve::for_registration(owner_key);
        let (cons_before, block_idx) = with_stopped_legacy_heap(&era, &stopped, |heap| {
            let before = heap.memory_use_counts_snapshot()[cons_slot];
            reserve
                .grant_at_stop_for_registration(
                    &stopped,
                    heap,
                    true,
                    MeasuredInterval::zero(),
                    owner_key,
                )
                .unwrap();
            let block_idx = reserve.first_leased_block_for_test();
            (before, block_idx)
        });

        let mut region = OwnerAllocRegion::new();
        reserve.carve_cons_detached(&mut region).unwrap();
        let mut live_addrs = Vec::new();
        for _ in 0..25 {
            let addr = region.take_cons_cell().expect("detached cons cell");
            reserve_tests::handed_cons(addr);
            live_addrs.push(addr);
        }
        assert!(!region.is_closed());

        // Collection while a detached run is still open MUST refuse with
        // Publication and leave the block tail and lease table intact.
        assert_eq!(
            era.collect_stopped(&mut stopped, |keeper, guard, roots| {
                world_roots(keeper, guard, roots)
            }),
            Err(RendezvousError::Publication),
            "collection must refuse with Publication while any lease has open_run set"
        );
        assert!(reserve.holds_reserve());
        assert!(!region.is_closed());
        with_stopped_legacy_heap(&era, &stopped, |heap| {
            assert_eq!(
                heap.cons_blocks[block_idx].next_index(),
                CONS_BLOCK_SIZE,
                "refused collection must not rewind an open detached block"
            );
            assert_eq!(
                heap.memory_use_counts_snapshot()[cons_slot],
                cons_before,
                "refused collection must not fold pacing while run is still open"
            );
        });

        // The still-open region remains valid (not wedged): hand out 5 more
        // cells, close detached, verify ClosedBook, and collect cleanly.
        for _ in 0..5 {
            let addr = region
                .take_cons_cell()
                .expect("detached cons cell after refusal");
            assert!(
                !live_addrs.contains(&addr),
                "refused collection must never cause cell double-use"
            );
            reserve_tests::handed_cons(addr);
            live_addrs.push(addr);
        }
        let closed: ClosedBook = reserve.close_for_stop_detached(&mut region).unwrap();
        assert_eq!(closed.verify(&owner, &reserve, &region), Ok(()));
        assert!(region.is_closed());

        era.collect_stopped(&mut stopped, |keeper, guard, roots| {
            world_roots(keeper, guard, roots)
        })
        .expect("collection must succeed once detached run is closed");
        assert!(!reserve.holds_reserve());

        with_stopped_legacy_heap(&era, &stopped, |heap| {
            assert_eq!(
                heap.memory_use_counts_snapshot()[cons_slot] - cons_before,
                30,
                "post-close collection must fold exact 30 handed cells once"
            );
        });

        complete(stopped);
        retire(owner);
        let (collector, keeper) = era.finish().unwrap();
        drop(collector);
        drop(keeper);
    });
}

/// Multithreaded stop/grant/carve-detached/close/collect protocol row (run
/// under ThreadSanitizer on treeroot): a worker thread carves and closes
/// detached runs concurrently with keeper stop/grant/collect rounds.
pub(super) fn owner_cons_reserve_detached_multithreaded_carve_stop_grant_protocol<K, W>(
    roots_era: &mut dyn FnMut(&mut dyn for<'e> FnMut(ParallelHeapEra<'e, K>, RootsFixture)),
    world_roots: W,
) where
    K: EraKeeper + std::fmt::Debug,
    W: Copy
        + for<'k, 's, 'e, 'o> Fn(
            &'k K,
            &'s mut AllStopped<'e>,
            &'o mut Vec<Value>,
        ) -> Result<
            Vec<*mut *mut crate::tagged::header::MarkerObj>,
            RendezvousError,
        >,
{
    use crate::tagged::gc::{ClosedBook, ClosedConsReserve, MemoryUseCountSlot};

    const ROUNDS: usize = 2;
    const RUN1_CELLS: usize = 50;
    const RUN2_CELLS: usize = 30;
    const PER_ROUND: usize = RUN1_CELLS + RUN2_CELLS;

    roots_era(&mut |era, _inputs| {
        era.start_cons_storage().unwrap();
        let permit = era.register(1790, 0).unwrap();
        let owner_key = permit.key();
        let heap_id = era.heap_identity();
        let cons_slot = MemoryUseCountSlot::ConsCells.index();

        let (grant_tx, grant_rx) = mpsc::channel::<ClosedConsReserve>();
        let (done_tx, done_rx) = mpsc::channel::<(usize, ClosedConsReserve)>();

        // Grant round 0 before activating the worker mutator so the worker has
        // its initial detached reserve immediately upon entering the loop.
        let mut stopped0 = era.stop().unwrap();
        era.return_cons_storage(&stopped0).unwrap();
        let (cons_before, round0_grant) = with_stopped_legacy_heap(&era, &stopped0, |heap| {
            let before = heap.memory_use_counts_snapshot()[cons_slot];
            let mut book = OwnerEraReserve::for_registration(owner_key);
            book.grant_at_stop_for_registration(
                &stopped0,
                heap,
                true,
                MeasuredInterval::zero(),
                owner_key,
            )
            .unwrap();
            (before, book.into_closed().unwrap())
        });
        stopped0.trace(|_, _| Ok(())).unwrap();
        complete(stopped0);
        grant_tx.send(round0_grant).unwrap();

        thread::scope(|scope| {
            let _abort = PoisonOnUnwind(era.registry());
            scope.spawn(move || {
                let mut owner = super::contended::activate(permit, heap_id, 1790);
                let mut region = OwnerAllocRegion::new();
                for round in 0..ROUNDS {
                    let closed_reserve = receive(&grant_rx);
                    let mut reserve = closed_reserve.into_active();
                    let mut handed = 0usize;

                    // Carve run 1 detached concurrently on worker thread.
                    reserve.carve_cons_detached(&mut region).unwrap();
                    for _ in 0..RUN1_CELLS {
                        let cell = region.take_cons_cell().expect("worker run1 cell");
                        reserve_tests::handed_cons(cell);
                        handed += 1;
                    }
                    let closed1: ClosedBook = reserve.close_for_stop_detached(&mut region).unwrap();
                    assert_eq!(closed1.verify(&owner, &reserve, &region), Ok(()));

                    // Carve run 2 detached; verify stale closed1 is rejected.
                    reserve.carve_cons_detached(&mut region).unwrap();
                    assert_eq!(
                        closed1.verify(&owner, &reserve, &region),
                        Err(ReserveError::StaleClosedBook)
                    );
                    for _ in 0..RUN2_CELLS {
                        let cell = region.take_cons_cell().expect("worker run2 cell");
                        reserve_tests::handed_cons(cell);
                        handed += 1;
                    }
                    let closed2: ClosedBook = reserve.close_for_stop_detached(&mut region).unwrap();
                    assert_eq!(closed2.verify(&owner, &reserve, &region), Ok(()));
                    assert!(region.is_closed());
                    assert_eq!(handed, PER_ROUND);

                    let closed_reserve = reserve.into_closed().unwrap();
                    done_tx.send((round, closed_reserve)).unwrap();

                    // Park at keeper stop barrier, let keeper collect and fold pacing.
                    let epoch = super::contended::retry(|| owner.wait_request());
                    super::contended::retry(|| owner.acknowledge(epoch, &[]));
                    super::contended::apply(owner.begin_restore_retry(false).unwrap());
                }
                super::contended::retire(owner);
            });

            for round in 0..ROUNDS {
                let (got_round, returned_book) = receive(&done_rx);
                assert_eq!(got_round, round);

                // Stop worker, collect (returning the lease + folding pending pacing).
                // `era.stop()` uses the non-blocking registry gate and intentionally
                // refuses `Busy` while the worker briefly holds the gate in
                // `wait_request`/`acknowledge`/`begin_restore_retry`; retry as
                // concurrent schedules (and production `Driver::take_stop`) do.
                let mut stopped = super::contended::retry(|| era.stop());
                era.collect_stopped(&mut stopped, |keeper, guard, roots| {
                    world_roots(keeper, guard, roots)
                })
                .expect("keeper collect_stopped folds multithreaded detached pacing");
                let mut active = returned_book.into_active();
                assert!(!active.holds_reserve());
                let next_grant = with_stopped_legacy_heap(&era, &stopped, |heap| {
                    let expected = ((round + 1) * PER_ROUND) as u64;
                    assert_eq!(
                        heap.memory_use_counts_snapshot()[cons_slot] - cons_before,
                        expected,
                        "round {round} must fold exact detached cons cells"
                    );
                    active.return_unused_before_sweep(&stopped, heap).unwrap();
                    if round + 1 < ROUNDS {
                        let mut next_book = OwnerEraReserve::for_registration(owner_key);
                        next_book
                            .grant_at_stop_for_registration(
                                &stopped,
                                heap,
                                true,
                                MeasuredInterval::zero(),
                                owner_key,
                            )
                            .unwrap();
                        Some(next_book.into_closed().unwrap())
                    } else {
                        None
                    }
                });
                if let Some(grant) = next_grant {
                    grant_tx.send(grant).unwrap();
                }
                super::contended::complete(stopped);
            }
            drop(grant_tx);
        });

        let (mut collector, keeper) = era.finish().unwrap();
        let after_finish = collector
            .registration_heap_mut()
            .memory_use_counts_snapshot()[cons_slot];
        assert_eq!(after_finish - cons_before, (ROUNDS * PER_ROUND) as u64);
        drop(collector);
        drop(keeper);
    });
}

/// Cross-era forge regression (N1): `next_registration` starts at `2` in every
/// registry, so an empty book minted for registration `2` in era `E1` MUST NOT
/// verify against registration `2` in a later era `E2` (even when `E2`'s owner
/// has `active_cons_book_id == 0`), and MUST NOT be granted under `E2`'s key.
pub(super) fn owner_cons_reserve_cross_era_same_registration_empty_book_refuses_verify<K>(
    roots_era: &mut dyn FnMut(&mut dyn for<'e> FnMut(ParallelHeapEra<'e, K>, RootsFixture)),
) where
    K: EraKeeper + std::fmt::Debug,
{
    let mut carried: Option<(OwnerEraReserve, std::num::NonZeroU64)> = None;
    roots_era(&mut |era, _fixture| {
        let owner_e1 = activate(era.register(1801, 0).unwrap(), era.heap_identity(), 1801);
        let reg_e1 = owner_e1.key().registration();
        let book_e1 = OwnerEraReserve::for_registration(owner_e1.key());
        carried = Some((book_e1, reg_e1));
        retire(owner_e1);
        let (collector, keeper) = era.finish().unwrap();
        drop(collector);
        drop(keeper);
    });
    let (mut book_e1, reg_e1) = carried.expect("era 1 minted empty book");

    roots_era(&mut |era, _fixture| {
        let mut owner_e2 = activate(era.register(1801, 0).unwrap(), era.heap_identity(), 1801);
        assert_eq!(
            owner_e2.key().registration(),
            reg_e1,
            "second era reuses the same numeric registration ID"
        );
        assert_eq!(owner_e2.active_cons_book_id(), 0);

        let mut region = OwnerAllocRegion::new();
        let closed_e1 = book_e1
            .close_for_stop_detached(&mut region)
            .expect("empty E1 book closes with closed region");
        assert_eq!(
            closed_e1.verify(&owner_e2, &book_e1, &region),
            Err(ReserveError::ForeignOwner),
            "empty book from E1 must refuse verify against E2 owner with same numeric registration"
        );

        owner_e2.enter_native(&[]).unwrap();
        let mut stopped = era.stop().unwrap();
        with_stopped_legacy_heap(&era, &stopped, |heap| {
            assert_eq!(
                book_e1.grant_at_stop_for_registration(
                    &stopped,
                    heap,
                    true,
                    MeasuredInterval::zero(),
                    owner_e2.key(),
                ),
                Err(ReserveError::ForeignOwner),
                "empty book from E1 must refuse grant under E2 owner's MutatorKey"
            );
        });
        stopped.trace(|_, _| Ok(())).unwrap();
        complete(stopped);

        let mut book_e2 = OwnerEraReserve::for_registration(owner_e2.key());
        let closed_e2 = book_e2
            .close_for_stop_detached(&mut region)
            .expect("fresh E2 empty book closes cleanly");
        assert_eq!(closed_e2.verify(&owner_e2, &book_e2, &region), Ok(()));

        retire(owner_e2);
        let (collector, keeper) = era.finish().unwrap();
        drop(collector);
        drop(keeper);
    });
}

/// Full-walk keeper return regression (N2): when `collect_stopped` returns all
/// leased reserves via `return_leased_owner_cons_reserves()` without touching
/// `&mut OwnerEraReserve`, a `ClosedBook` minted BEFORE that stop MUST fail
/// verification with `ReserveError::StaleClosedBook` afterward (never passing
/// with a stale non-empty refund), while a fresh post-stop close verifies `Ok`.
pub(super) fn owner_cons_reserve_keeper_full_walk_return_invalidates_pre_stop_closed_book<K, W>(
    roots_era: &mut dyn FnMut(&mut dyn for<'e> FnMut(ParallelHeapEra<'e, K>, RootsFixture)),
    world_roots: W,
) where
    K: EraKeeper + std::fmt::Debug,
    W: Copy
        + for<'k, 's, 'e, 'o> Fn(
            &'k K,
            &'s mut AllStopped<'e>,
            &'o mut Vec<Value>,
        ) -> Result<
            Vec<*mut *mut crate::tagged::header::MarkerObj>,
            RendezvousError,
        >,
{
    roots_era(&mut |era, _fixture| {
        let mut owner = activate(era.register(1802, 0).unwrap(), era.heap_identity(), 1802);
        let owner_key = owner.key();
        let mut book = OwnerEraReserve::for_registration(owner_key);
        let mut region = OwnerAllocRegion::new();

        owner.enter_native(&[]).unwrap();
        let mut stopped = era.stop().unwrap();
        with_stopped_legacy_heap(&era, &stopped, |heap| {
            book.grant_at_stop_for_registration(
                &stopped,
                heap,
                true,
                MeasuredInterval::zero(),
                owner_key,
            )
            .unwrap();
        });
        stopped.trace(|_, _| Ok(())).unwrap();
        complete(stopped);

        book.carve_cons_detached(&mut region).unwrap();
        for _ in 0..5 {
            let cell = region.take_cons_cell().expect("carved cell");
            reserve_tests::handed_cons(cell);
        }
        let closed_pre = book
            .close_for_stop_detached(&mut region)
            .expect("pre-stop detached close");
        assert!(
            matches!(
                closed_pre.refund().cons,
                crate::tagged::gc::ConsTailRefund::Rewind { cells, .. } if cells > 0
            ),
            "pre-stop ClosedBook carries non-empty refund: {:?}",
            closed_pre.refund()
        );
        assert_eq!(closed_pre.verify(&owner, &book, &region), Ok(()));

        // Keeper full-walk return during `collect_stopped` returns the lease
        // without touching `&mut book`.
        let mut stopped = era.stop().unwrap();
        era.collect_stopped(&mut stopped, world_roots)
            .expect("collect_stopped returns closed detached lease");
        complete(stopped);

        assert!(!book.holds_reserve());
        assert_eq!(
            closed_pre.verify(&owner, &book, &region),
            Err(ReserveError::StaleClosedBook),
            "pre-stop ClosedBook must be rejected as stale after keeper full-walk return"
        );

        let closed_post = book
            .close_for_stop_detached(&mut region)
            .expect("fresh post-stop close detaches returned lease");
        assert_eq!(
            closed_post.refund().cons,
            crate::tagged::gc::ConsTailRefund::None
        );
        assert_eq!(
            closed_pre.verify(&owner, &book, &region),
            Err(ReserveError::StaleClosedBook)
        );
        assert_eq!(closed_post.verify(&owner, &book, &region), Ok(()));

        retire(owner);
        let (collector, keeper) = era.finish().unwrap();
        drop(collector);
        drop(keeper);
    });
}

/// Production batch grant (`ParallelHeapEra::grant_owner_cons_reserves_stopped`)
/// returns per-owner outcomes in input order without silent skips or breaching
/// the stop, exposes `ClosedConsReserve::{owner_key, registration}` for A1's
/// full `MutatorKey` assertion, and supports per-owner retire reclaim via
/// `ParallelHeapEra::reclaim_retired_owner_cons` without a full GC stop.
pub(super) fn owner_cons_reserve_batch_grant_per_owner_outcomes_and_retire_reclaim<K, W>(
    roots_era: &mut dyn FnMut(&mut dyn for<'e> FnMut(ParallelHeapEra<'e, K>, RootsFixture)),
    world_roots: W,
) where
    K: EraKeeper + std::fmt::Debug,
    W: Copy
        + for<'k, 's, 'e, 'o> Fn(
            &'k K,
            &'s mut AllStopped<'e>,
            &'o mut Vec<Value>,
        ) -> Result<
            Vec<*mut *mut crate::tagged::header::MarkerObj>,
            RendezvousError,
        >,
{
    let mut foreign_key_slot = None;
    roots_era(&mut |era, _fixture| {
        let foreign_owner = activate(era.register(1900, 0).unwrap(), era.heap_identity(), 1900);
        foreign_key_slot = Some(foreign_owner.key());
        retire(foreign_owner);
        let (collector, keeper) = era.finish().unwrap();
        drop(collector);
        drop(keeper);
    });
    let foreign_key = foreign_key_slot.expect("foreign key from prior era");

    roots_era(&mut |era, _fixture| {
        let mut owner_a = activate(era.register(1901, 0).unwrap(), era.heap_identity(), 1901);
        let mut owner_b = activate(era.register(1902, 0).unwrap(), era.heap_identity(), 1902);
        let key_a = owner_a.key();
        let key_b = owner_b.key();

        owner_a.enter_native(&[]).unwrap();
        owner_b.enter_native(&[]).unwrap();
        let mut stopped = era.stop().unwrap();

        // Empty batch succeeds without touching the legacy image.
        let empty = era
            .grant_owner_cons_reserves_stopped(&stopped, &[])
            .expect("empty batch grant");
        assert!(empty.is_empty());

        // Mixed batch: valid A, foreign key, duplicate A (already bound by entry
        // 0), valid B. Refusals are reported per-owner in order; valid B still
        // succeeds in the same stop.
        let requests = [
            (key_a, MeasuredInterval::zero()),
            (foreign_key, MeasuredInterval::zero()),
            (key_a, MeasuredInterval::zero()),
            (key_b, MeasuredInterval::zero()),
        ];
        let outcomes = era
            .grant_owner_cons_reserves_stopped(&stopped, &requests)
            .expect("batch grant must not fail the stop on per-owner refusals");
        assert_eq!(outcomes.len(), 4);

        let mut iter = outcomes.into_iter();
        let (out_k0, out_r0) = iter.next().unwrap();
        let (out_k1, out_r1) = iter.next().unwrap();
        let (out_k2, out_r2) = iter.next().unwrap();
        let (out_k3, out_r3) = iter.next().unwrap();

        assert_eq!(out_k0, key_a);
        let closed_a = out_r0.expect("owner A grant");
        assert_eq!(closed_a.owner_key(), Some(key_a));
        assert_eq!(closed_a.registration(), Some(key_a.registration()));

        assert_eq!(out_k1, foreign_key);
        assert_eq!(out_r1.unwrap_err(), ReserveError::ForeignOwner);

        assert_eq!(out_k2, key_a);
        assert_eq!(out_r2.unwrap_err(), ReserveError::NotOwnersBook);

        assert_eq!(out_k3, key_b);
        let closed_b = out_r3.expect("owner B grant");
        assert_eq!(closed_b.owner_key(), Some(key_b));
        assert_eq!(closed_b.registration(), Some(key_b.registration()));

        stopped.trace(|_, _| Ok(())).unwrap();
        complete(stopped);

        let mut book_a = closed_a.into_active();
        let mut book_b = closed_b.into_active();
        let mut region_a = OwnerAllocRegion::new();
        let mut region_b = OwnerAllocRegion::new();

        book_a.carve_cons_detached(&mut region_a).unwrap();
        for _ in 0..7 {
            reserve_tests::handed_cons(region_a.take_cons_cell().expect("cell A"));
        }
        let token_a = book_a.close_for_stop_detached(&mut region_a).unwrap();
        assert_eq!(token_a.verify(&owner_a, &book_a, &region_a), Ok(()));

        book_b.carve_cons_detached(&mut region_b).unwrap();
        for _ in 0..9 {
            reserve_tests::handed_cons(region_b.take_cons_cell().expect("cell B"));
        }
        let token_b = book_b.close_for_stop_detached(&mut region_b).unwrap();
        assert_eq!(token_b.verify(&owner_b, &book_b, &region_b), Ok(()));

        // Retire owner A and reclaim its closed lease through the public
        // ParallelHeapEra::reclaim_retired_owner_cons without a full GC stop.
        retire(owner_a);
        era.reclaim_retired_owner_cons()
            .expect("public retire reclaim");
        assert!(!book_a.holds_reserve());
        drop(book_a);
        assert!(book_b.holds_reserve());

        // Owner B's lease remains live until returned by collect_stopped.
        let mut stopped = era.stop().unwrap();
        assert!(era.has_owner_cons_reserves_for_test(&stopped).unwrap());
        era.collect_stopped(&mut stopped, world_roots)
            .expect("collect_stopped returns owner B lease");
        assert!(!era.has_owner_cons_reserves_for_test(&stopped).unwrap());
        complete(stopped);

        assert!(!book_b.holds_reserve());
        drop(book_b);
        retire(owner_b);
        let (collector, keeper) = era.finish().unwrap();
        drop(collector);
        drop(keeper);
    });
}

/// RED row (young-log refusal fail-closed): when canonical young-log recording
/// refuses inside `note_cons_block` (both on a fresh cons block and when
/// reusing an empty block), `grant_at_stop_for_registration` returns
/// `Err(ReserveError::CollectorBusy)` instead of panicking, rewinds the block
/// tail to 0, records no lease, credits no `owner_reserved_blocks`, and leaves
/// `active_cons_book_id == 0`.
pub(super) fn owner_cons_reserve_young_log_refusal_rewinds_tail_and_records_no_lease<K>(
    roots_era: &mut dyn FnMut(&mut dyn for<'e> FnMut(ParallelHeapEra<'e, K>, RootsFixture)),
) where
    K: EraKeeper + std::fmt::Debug,
{
    roots_era(&mut |era, _fixture| {
        let mut owner = activate(era.register(1903, 0).unwrap(), era.heap_identity(), 1903);
        let owner_key = owner.key();
        let mut book = OwnerEraReserve::for_registration(owner_key);

        owner.enter_native(&[]).unwrap();
        let mut stopped = era.stop().unwrap();
        with_stopped_legacy_heap(&era, &stopped, |heap| {
            // Ensure every existing block has a non-zero tail so the first
            // attempt exercises the fresh-block mint path.
            let _ = heap.alloc_cons(Value::fixnum(1), Value::fixnum(2));
            heap.close_alloc_regions();
            let blocks_before_fresh = heap.cons_blocks.len();

            let proof = crate::tagged::gc::scan_contract::StoppedMutatorsProof::for_test();
            let young_id = heap._satb_layout_reserve.current_young_id();
            let loan = heap
                ._satb_layout_reserve
                .take_young_loan(young_id, &proof)
                .expect("loan legacy young log to force note_cons_block refusal");

            // Attempt 1: fresh-block branch of mint_cons_block.
            let err1 = book
                .grant_at_stop_for_registration(
                    &stopped,
                    heap,
                    true,
                    MeasuredInterval {
                        conses: (crate::tagged::gc::CONS_BLOCK_SIZE as u64) * 2,
                    },
                    owner_key,
                )
                .expect_err("loaned young log must fail closed with CollectorBusy");
            assert_eq!(err1, ReserveError::CollectorBusy);
            assert!(!book.holds_reserve());
            assert!(!heap.has_owner_cons_reserves());
            assert_eq!(owner.active_cons_book_id(), 0);
            assert_eq!(heap.cons_blocks.len(), blocks_before_fresh + 1);
            let fresh_idx = blocks_before_fresh;
            assert_eq!(
                heap.cons_blocks[fresh_idx].next_index(),
                0,
                "fresh cons block tail must be rewound to 0 on young-log refusal"
            );

            // Attempt 2: existing-empty-block branch of mint_cons_block (reuses
            // `fresh_idx` whose tail is now 0).
            let err2 = book
                .grant_at_stop_for_registration(
                    &stopped,
                    heap,
                    true,
                    MeasuredInterval::zero(),
                    owner_key,
                )
                .expect_err("loaned young log on empty block must fail closed with CollectorBusy");
            assert_eq!(err2, ReserveError::CollectorBusy);
            assert!(!book.holds_reserve());
            assert!(!heap.has_owner_cons_reserves());
            assert_eq!(owner.active_cons_book_id(), 0);
            assert_eq!(
                heap.cons_blocks.len(),
                blocks_before_fresh + 1,
                "empty block branch must not allocate an extra block"
            );
            assert_eq!(
                heap.cons_blocks[fresh_idx].next_index(),
                0,
                "existing empty block tail must be rewound to 0 on young-log refusal"
            );

            // Return the young-log loan; subsequent grant reuses `fresh_idx`
            // and succeeds cleanly.
            heap._satb_layout_reserve
                .return_young_loan(loan, &proof)
                .expect("return legacy young log loan");
            book.grant_at_stop_for_registration(
                &stopped,
                heap,
                true,
                MeasuredInterval::zero(),
                owner_key,
            )
            .expect("grant succeeds once young log is resident");
            assert!(book.holds_reserve());
            assert!(heap.has_owner_cons_reserves());
            assert_eq!(book.first_leased_block_for_test(), fresh_idx);
            book.return_unused_before_sweep(&stopped, heap).unwrap();
            assert!(!book.holds_reserve());
            assert!(!heap.has_owner_cons_reserves());
            assert_eq!(owner.active_cons_book_id(), 0);
        });
        stopped.trace(|_, _| Ok(())).unwrap();
        complete(stopped);

        retire(owner);
        let (collector, keeper) = era.finish().unwrap();
        drop(collector);
        drop(keeper);
    });
}

/// RED row (pacing visibility + fold-exactly-once): detached consing past
/// `gc_threshold()` makes `ParallelHeapEra::should_collect_stopped` return
/// `Ok(true)` without touching `TaggedHeap` per allocation, and the subsequent
/// `collect_stopped` folds `pending_pacing_conses` into `memory_use_counts`
/// and `bytes_since_gc` exactly once.
pub(super) fn owner_cons_reserve_detached_pacing_triggers_should_collect_and_folds_once<K, W>(
    roots_era: &mut dyn FnMut(&mut dyn for<'e> FnMut(ParallelHeapEra<'e, K>, RootsFixture)),
    world_roots: W,
) where
    K: EraKeeper + std::fmt::Debug,
    W: Copy
        + for<'k, 's, 'e, 'o> Fn(
            &'k K,
            &'s mut AllStopped<'e>,
            &'o mut Vec<Value>,
        ) -> Result<
            Vec<*mut *mut crate::tagged::header::MarkerObj>,
            RendezvousError,
        >,
{
    roots_era(&mut |era, _fixture| {
        let mut owner = activate(era.register(1904, 0).unwrap(), era.heap_identity(), 1904);
        let owner_key = owner.key();
        let cons_size = std::mem::size_of::<crate::tagged::header::ConsCell>();
        let cons_slot = crate::tagged::gc::MemoryUseCountSlot::ConsCells.index();

        owner.enter_native(&[]).unwrap();
        let mut stopped = era.stop().unwrap();

        let (bytes_before, cons_before) = with_stopped_legacy_heap(&era, &stopped, |heap| {
            (
                heap.bytes_since_gc(),
                heap.memory_use_counts_snapshot()[cons_slot],
            )
        });
        // Set threshold 32 cons cells above current debt so reserving blocks
        // does not trigger GC, but 40 detached conses crosses the threshold.
        let threshold = bytes_before + 32 * cons_size;
        era.set_gc_threshold_for_test(&stopped, threshold).unwrap();

        let outcomes = era
            .grant_owner_cons_reserves_stopped(&stopped, &[(owner_key, MeasuredInterval::zero())])
            .expect("batch grant for pacing row");
        let closed = outcomes.into_iter().next().unwrap().1.expect("owner grant");

        assert_eq!(
            era.should_collect_stopped(&mut stopped),
            Ok(false),
            "granting a reserve must not charge pacing before cells are handed out"
        );
        stopped.trace(|_, _| Ok(())).unwrap();
        complete(stopped);

        let mut book = closed.into_active();
        let mut region = OwnerAllocRegion::new();
        book.carve_cons_detached(&mut region).unwrap();
        const HANDED: usize = 40;
        for _ in 0..HANDED {
            reserve_tests::handed_cons(region.take_cons_cell().expect("detached cell"));
        }
        let token = book.close_for_stop_detached(&mut region).unwrap();
        assert_eq!(token.verify(&owner, &book, &region), Ok(()));

        // Next stop: detached pacing debt alone crosses `threshold`.
        let mut stopped = era.stop().unwrap();
        let pending_before = with_stopped_legacy_heap(&era, &stopped, |heap| {
            heap.pending_owner_cons_pacing_bytes()
        });
        assert_eq!(pending_before, HANDED * cons_size);
        assert_eq!(
            era.should_collect_stopped(&mut stopped),
            Ok(true),
            "detached consing past gc_threshold must trigger should_collect_stopped"
        );

        era.collect_stopped(&mut stopped, world_roots)
            .expect("collect_stopped folds pending pacing once and collects");
        let (pending_after, cons_after) = with_stopped_legacy_heap(&era, &stopped, |heap| {
            (
                heap.pending_owner_cons_pacing_bytes(),
                heap.memory_use_counts_snapshot()[cons_slot],
            )
        });
        assert_eq!(pending_after, 0);
        assert_eq!(
            cons_after - cons_before,
            HANDED as u64,
            "detached cons count must be folded into memory_use_counts exactly once"
        );
        complete(stopped);

        // Fresh post-stop close detaches the returned lease and must NOT
        // double-fold pacing on the next stop.
        let _ = book.close_for_stop_detached(&mut region).unwrap();
        let mut stopped = era.stop().unwrap();
        assert_eq!(era.should_collect_stopped(&mut stopped), Ok(false));
        let cons_after_second_stop = with_stopped_legacy_heap(&era, &stopped, |heap| {
            heap.memory_use_counts_snapshot()[cons_slot]
        });
        assert_eq!(
            cons_after_second_stop - cons_before,
            HANDED as u64,
            "second stop must not double-charge already-folded detached pacing"
        );
        stopped.trace(|_, _| Ok(())).unwrap();
        complete(stopped);

        drop(book);
        retire(owner);
        let (collector, keeper) = era.finish().unwrap();
        drop(collector);
        drop(keeper);
    });
}

/// Non-collecting `grant_owner_cons_reserves_stopped` must fold accrued
/// serial/World-turn facts (`bytes_since_gc`, `allocated_count`, resident
/// young-block shell, and peer `pending_mutators` swap-remove repair) via
/// `restore_legacy_for_collection` rather than failing with
/// `DestinationOccupied` (`RegistrationError::Publication`) or dropping
/// accrued pacing/young-block state.
pub(super) fn owner_cons_reserve_batch_grant_folds_accrued_serial_facts_and_young_shell<K, W>(
    roots_era: &mut dyn FnMut(&mut dyn for<'e> FnMut(ParallelHeapEra<'e, K>, RootsFixture)),
    world_roots: W,
) where
    K: EraKeeper + std::fmt::Debug,
    W: Copy
        + for<'k, 's, 'e, 'o> Fn(
            &'k K,
            &'s mut AllStopped<'e>,
            &'o mut Vec<Value>,
        ) -> Result<
            Vec<*mut *mut crate::tagged::header::MarkerObj>,
            RendezvousError,
        >,
{
    roots_era(&mut |era, _fixture| {
        let mut owner_a = activate(era.register(1911, 4).unwrap(), era.heap_identity(), 1911);
        let mut owner_b = activate(era.register(1912, 4).unwrap(), era.heap_identity(), 1912);
        let key_a = owner_a.key();
        let key_b = owner_b.key();

        // Step 1: Give frozen `legacy` (entry 0) a pending young block by
        // granting `owner_b` a reserve at a clean stop (note_carve records into
        // `legacy.young`).
        owner_a.enter_native(&[]).unwrap();
        owner_b.enter_native(&[]).unwrap();
        let mut stopped = era.stop().unwrap();
        let outcomes = era
            .grant_owner_cons_reserves_stopped(&stopped, &[(key_b, MeasuredInterval::zero())])
            .expect("initial clean-stop grant for owner_b");
        let closed_b = outcomes.into_iter().next().unwrap().1.expect("grant B");
        let bytes_after_initial = stopped
            .summaries()
            .unwrap()
            .census()
            .unwrap()
            .bytes_since_gc;
        stopped.trace(|_, _| Ok(())).unwrap();
        complete(stopped);

        owner_a.leave_native().unwrap();
        owner_b.leave_native().unwrap();

        // Step 2: Re-stop without collecting, accrue real serial/World facts
        // directly onto `heap` while entry 0 stays frozen:
        // - allocate a cons on `heap` (populates `heap`'s resident young shell,
        //   bumps `bytes_since_gc` and `allocated_count`), then close regions;
        // - charge additional distinguishable `bytes_since_gc`;
        // - also install a fresh pending young block on frozen peer `owner_b`
        //   so `pending_mutators` holds `[legacy, shell, owner_b]` and folding
        //   the shell swap-removes `owner_b` (requiring `resolve_peer`).
        owner_a.enter_native(&[]).unwrap();
        owner_b.enter_native(&[]).unwrap();
        let mut stopped = era.stop().unwrap();

        let extra_bytes: usize = 4096;
        let (serial_cons_val, serial_cons_bytes, shell_pending_before) = {
            let mut collector = era.core.collector.borrow_mut();
            let heap = collector.as_mut().unwrap().registration_heap_mut();
            let before_bytes = heap.bytes_since_gc();
            let cell = heap.alloc_cons(Value::fixnum(42), Value::fixnum(99));
            heap.close_alloc_regions();
            let after_bytes = heap.bytes_since_gc();
            assert!(
                after_bytes > before_bytes,
                "serial alloc_cons must accrue bytes_since_gc directly on heap"
            );
            let shell_has_pending = heap
                .current_mutator_satb()
                .young
                .resident()
                .is_ok_and(|shell| !shell.blocks().is_empty() && shell.pending_index().is_some());
            assert!(
                shell_has_pending,
                "serial alloc_cons must populate heap's resident young shell"
            );
            // Also register a young block on frozen peer `owner_b` AFTER the
            // resident shell so `owner_b` sits at the tail of `pending_mutators`
            // and gets swap-moved when the shell is merged into `legacy`.
            let peer_entry = {
                let gate = era.core.registry().lock_for_keeper().unwrap();
                std::sync::Arc::clone(
                    gate.entries
                        .iter()
                        .find(|entry| entry.key == key_b)
                        .expect("owner_b entry"),
                )
            };
            let mut peer_state = peer_entry.state.lock().unwrap();
            let peer_young = peer_state
                .image
                .young_mut_for(peer_entry.key.heap, peer_entry.young)
                .unwrap()
                .expect("owner_b published image");
            let mut peer_block = crate::tagged::gc::ConsBlock::new();
            let _ = peer_block.reserve_tail(1);
            let peer_base = crate::tagged::gc::cons_allocator::ConsBlockBase::of(&peer_block);
            heap.cons_allocator.register(&peer_block);
            heap.cons_blocks.push(peer_block);
            heap.cons_allocator
                .note_carve(peer_base, peer_young)
                .expect("record peer young block at pending_mutators tail");
            assert!(peer_young.pending_index().is_some());
            (cell, after_bytes - before_bytes, shell_has_pending)
        };
        assert!(shell_pending_before);
        era.charge_serial_bytes_for_test(&stopped, extra_bytes)
            .unwrap();

        // Step 3: Non-collecting grant for `owner_a` MUST fold the accrued
        // serial facts + resident young shell + repair `owner_b`'s swapped
        // `pending_index`, instead of refusing with `Publication`.
        let outcomes = era
            .grant_owner_cons_reserves_stopped(&stopped, &[(key_a, MeasuredInterval::zero())])
            .expect("non-collecting batch grant must fold accrued serial facts");
        let closed_a = outcomes.into_iter().next().unwrap().1.expect("grant A");

        // Verify exact pacing preservation: frozen legacy image must carry
        // `bytes_after_initial + serial_cons_bytes + extra_bytes` with zero
        // lost bytes and zero double-counting, and `heap` must be clean.
        let bytes_after_grant = stopped
            .summaries()
            .unwrap()
            .census()
            .unwrap()
            .bytes_since_gc;
        assert_eq!(
            bytes_after_grant,
            bytes_after_initial + serial_cons_bytes + extra_bytes,
            "grant fold must preserve accrued serial bytes_since_gc without loss or double-count"
        );
        {
            let mut collector = era.core.collector.borrow_mut();
            let heap = collector.as_mut().unwrap().registration_heap_mut();
            assert_eq!(
                heap.bytes_since_gc(),
                0,
                "folded serial bytes must live in frozen legacy image, not remain duplicated on heap"
            );
            let shell_empty = heap
                .current_mutator_satb()
                .young
                .resident()
                .is_ok_and(|shell| shell.blocks().is_empty() && shell.pending_index().is_none());
            assert!(
                shell_empty,
                "resident young shell must be empty after fold and refreeze"
            );
        }

        stopped.trace(|_, _| Ok(())).unwrap();
        complete(stopped);

        owner_a.leave_native().unwrap();
        owner_b.leave_native().unwrap();

        // Step 4: Carve detached cons from `closed_a`, root both the detached
        // cons and the earlier accrued serial cons across a full stopped GC,
        // and verify both survive and young-registry invariants hold.
        let mut book_a = closed_a.into_active();
        let mut region_a = OwnerAllocRegion::new();
        book_a.carve_cons_detached(&mut region_a).unwrap();
        let detached_cons = region_a
            .alloc_cons(Value::fixnum(11), Value::fixnum(22))
            .expect("detached cons from granted book A");
        let closed_book = book_a.close_for_stop_detached(&mut region_a).unwrap();
        closed_book.verify(&owner_a, &book_a, &region_a).unwrap();

        let serial_root =
            unsafe { SharedRoot::in_heap_identity(era.heap_identity(), serial_cons_val) };
        let detached_root =
            unsafe { SharedRoot::in_heap_identity(era.heap_identity(), detached_cons) };
        owner_a.enter_native(&[serial_root, detached_root]).unwrap();
        owner_b.enter_native(&[]).unwrap();
        let mut stopped = era.stop().unwrap();
        era.collect_stopped(&mut stopped, world_roots)
            .expect("subsequent full collection must succeed with repaired young logs");
        era.with_stopped_heap_for_test(&stopped, |_heap| {
            assert!(serial_cons_val.is_cons());
            assert!(detached_cons.is_cons());
            assert_eq!(serial_cons_val.cons_car(), Value::fixnum(42));
            assert_eq!(serial_cons_val.cons_cdr(), Value::fixnum(99));
            assert_eq!(detached_cons.cons_car(), Value::fixnum(11));
            assert_eq!(detached_cons.cons_cdr(), Value::fixnum(22));
        })
        .unwrap();
        complete(stopped);

        owner_a.leave_native().unwrap();
        owner_b.leave_native().unwrap();
        drop(book_a);
        drop(closed_b);
        retire(owner_a);
        retire(owner_b);
        let (collector, keeper) = era.finish().unwrap();
        drop(collector);
        drop(keeper);
    });
}

/// Typed teardown (`OwnerReservesDrained` + `finish_drained`):
/// 1. Refuses `drain_owner_cons_reserves_for_finish` with `OwnerReserveHeld`
///    while any unretired owner holds a lease.
/// 2. Reclaims closed reserves submitted directly via `retired` (covering a
///    panicking owner unwinding through `OwnerAlloc::drop` without reaching
///    `retire_rooted`) and mints `OwnerReservesDrained` once zero leases remain.
/// 3. Rejects a stale proof if a subsequent grant increments
///    `owner_cons_grant_epoch` (`OwnerReserveHeld`), and rejects a proof minted
///    from a different era (`WrongHeap`).
/// 4. Succeeds with a fresh proof on `finish_drained` without any trailing GC.
pub(super) fn owner_cons_reserve_drain_for_finish_reclaims_closed_and_rejects_live_or_stale_proof<
    K,
>(
    roots_era: &mut dyn FnMut(&mut dyn for<'e> FnMut(ParallelHeapEra<'e, K>, RootsFixture)),
) where
    K: EraKeeper + std::fmt::Debug,
{
    let mut foreign_proof = None;
    roots_era(&mut |era, _fixture| {
        let proof = era
            .drain_owner_cons_reserves_for_finish(std::iter::empty())
            .expect("empty era mints OwnerReservesDrained");
        foreign_proof = Some(proof);
        let (collector, keeper) = era.finish().unwrap();
        drop(collector);
        drop(keeper);
    });
    let mut foreign_proof = Some(foreign_proof.expect("minted proof from first era"));

    roots_era(&mut |era, _fixture| {
        let mut owner_a = activate(era.register(1921, 0).unwrap(), era.heap_identity(), 1921);
        let mut owner_b = activate(era.register(1922, 0).unwrap(), era.heap_identity(), 1922);
        let key_a = owner_a.key();
        let key_b = owner_b.key();

        // Grant both owners at a non-collecting stop.
        owner_a.enter_native(&[]).unwrap();
        owner_b.enter_native(&[]).unwrap();
        let mut stopped = era.stop().unwrap();
        let outcomes = era
            .grant_owner_cons_reserves_stopped(
                &stopped,
                &[
                    (key_a, MeasuredInterval::zero()),
                    (key_b, MeasuredInterval::zero()),
                ],
            )
            .expect("batch grant A and B");
        let mut iter = outcomes.into_iter();
        let closed_a = iter.next().unwrap().1.expect("grant A");
        let closed_b = iter.next().unwrap().1.expect("grant B");
        stopped.trace(|_, _| Ok(())).unwrap();
        complete(stopped);
        owner_a.leave_native().unwrap();
        owner_b.leave_native().unwrap();

        // 1. Empty drain refuses while A and B hold live leases.
        assert_eq!(
            era.drain_owner_cons_reserves_for_finish(std::iter::empty())
                .unwrap_err(),
            RegistrationError::OwnerReserveHeld
        );

        // 2. Submitting A's closed reserve (even BEFORE `retire(owner_a)`,
        //    matching `OwnerAlloc::drop` on panic unwind) reclaims A's lease
        //    and still refuses while B holds a lease.
        assert_eq!(
            era.drain_owner_cons_reserves_for_finish(std::iter::once(closed_a))
                .unwrap_err(),
            RegistrationError::OwnerReserveHeld
        );

        // 3. Submitting B's closed reserve reclaims B's lease and mints a
        //    valid `OwnerReservesDrained` proof (no GC required).
        let stale_proof = era
            .drain_owner_cons_reserves_for_finish(std::iter::once(closed_b))
            .expect("all retired reserves reclaimed -> proof minted");

        // 4. A subsequent grant invalidates `stale_proof` via `grant_epoch`.
        owner_a.enter_native(&[]).unwrap();
        owner_b.enter_native(&[]).unwrap();
        let mut stopped = era.stop().unwrap();
        let outcomes = era
            .grant_owner_cons_reserves_stopped(&stopped, &[(key_a, MeasuredInterval::zero())])
            .expect("second grant for A");
        let closed_a2 = outcomes.into_iter().next().unwrap().1.expect("grant A2");
        stopped.trace(|_, _| Ok(())).unwrap();
        complete(stopped);
        owner_a.leave_native().unwrap();
        owner_b.leave_native().unwrap();

        retire(owner_a);
        retire(owner_b);

        // Reclaim `closed_a2` via `reclaim_retired_owner_cons` so the heap
        // holds zero reserves, proving `grant_epoch` itself blocks `stale_proof`.
        era.reclaim_retired_owner_cons().unwrap();
        drop(closed_a2);

        let era = match era.finish_drained(stale_proof) {
            Ok(_) => panic!("stale OwnerReservesDrained proof must be refused"),
            Err(failure) => {
                assert_eq!(failure.reason(), RegistrationError::OwnerReserveHeld);
                failure.into_era()
            }
        };

        // 5. Foreign-era proof is rejected with `WrongHeap`.
        let era = match era.finish_drained(foreign_proof.take().expect("foreign proof")) {
            Ok(_) => panic!("foreign-era OwnerReservesDrained proof must be refused"),
            Err(failure) => {
                assert_eq!(failure.reason(), RegistrationError::WrongHeap);
                failure.into_era()
            }
        };

        // 6. Fresh proof finishes the era cleanly.
        let fresh_proof = era
            .drain_owner_cons_reserves_for_finish(std::iter::empty())
            .expect("fresh OwnerReservesDrained proof");
        let (collector, keeper) = era
            .finish_drained(fresh_proof)
            .expect("finish_drained succeeds with fresh proof");
        drop(collector);
        drop(keeper);
    });
}

/// Quiescence-before-fold ordering in `grant_owner_cons_reserves_stopped`:
/// when an incremental / major mark is live on `heap`,
/// `grant_owner_cons_reserves_stopped` MUST refuse with `RendezvousError::Busy`
/// BEFORE taking or folding the frozen legacy image so live collector facts
/// (`major_cons_writes`, `black_born`, `bytes_since_gc`, resident young shell)
/// remain intact on `heap` instead of being moved into entry 0.
pub(super) fn owner_cons_reserve_batch_grant_refuses_busy_before_fold_when_incremental_active<K>(
    roots_era: &mut dyn FnMut(&mut dyn for<'e> FnMut(ParallelHeapEra<'e, K>, RootsFixture)),
) where
    K: EraKeeper + std::fmt::Debug,
{
    roots_era(&mut |era, _fixture| {
        let mut owner_a = activate(era.register(1931, 0).unwrap(), era.heap_identity(), 1931);
        let key_a = owner_a.key();

        owner_a.enter_native(&[]).unwrap();
        let mut stopped = era.stop().unwrap();
        let legacy_bytes_before = stopped
            .summaries()
            .unwrap()
            .census()
            .unwrap()
            .bytes_since_gc;

        // Accrue live serial facts and arm a live incremental major state on `heap`.
        let heap_bytes_before = {
            let mut collector = era.core.collector.borrow_mut();
            let heap = collector.as_mut().unwrap().registration_heap_mut();
            let cell = heap.alloc_cons(Value::fixnum(7), Value::fixnum(8));
            heap.close_alloc_regions();
            heap.current_mutator_gc_mut().major_cons_writes.push(cell);
            heap.mark_in_progress = true;
            heap.generational.major_in_progress = true;
            let bytes = heap.bytes_since_gc();
            assert!(bytes > 0, "serial cons must accrue bytes_since_gc on heap");
            bytes
        };

        // Must refuse with `Busy` BEFORE folding any fact out of `heap`.
        let err = era
            .grant_owner_cons_reserves_stopped(&stopped, &[(key_a, MeasuredInterval::zero())])
            .expect_err("live incremental major must refuse batch grant with Busy");
        assert_eq!(err, RendezvousError::Busy);

        // Verify ZERO facts moved from `heap` into frozen entry 0.
        assert_eq!(
            stopped
                .summaries()
                .unwrap()
                .census()
                .unwrap()
                .bytes_since_gc,
            legacy_bytes_before,
            "frozen legacy image must be untouched after Busy refusal"
        );
        assert!(
            !era.has_owner_cons_reserves_for_test(&stopped).unwrap(),
            "Busy refusal must grant zero owner reserves"
        );
        {
            let mut collector = era.core.collector.borrow_mut();
            let heap = collector.as_mut().unwrap().registration_heap_mut();
            assert_eq!(
                heap.bytes_since_gc(),
                heap_bytes_before,
                "heap.bytes_since_gc must remain intact on heap after Busy refusal"
            );
            assert_eq!(
                heap.current_mutator_gc().major_cons_writes.len(),
                1,
                "major_cons_writes must remain intact on heap after Busy refusal"
            );
            assert!(
                heap.current_mutator_satb()
                    .young
                    .resident()
                    .is_ok_and(|shell| !shell.blocks().is_empty()),
                "resident young shell must remain intact on heap after Busy refusal"
            );

            // Disarm incremental state so the subsequent grant folds cleanly.
            heap.mark_in_progress = false;
            heap.generational.major_in_progress = false;
            heap.current_mutator_gc_mut().major_cons_writes.clear();
        }

        let outcomes = era
            .grant_owner_cons_reserves_stopped(&stopped, &[(key_a, MeasuredInterval::zero())])
            .expect("grant succeeds once collector is quiescent");
        let closed_a = outcomes.into_iter().next().unwrap().1.expect("grant A");
        assert_eq!(
            stopped
                .summaries()
                .unwrap()
                .census()
                .unwrap()
                .bytes_since_gc,
            legacy_bytes_before + heap_bytes_before,
            "quiescent grant folds accrued heap bytes into frozen legacy image"
        );
        stopped.trace(|_, _| Ok(())).unwrap();
        complete(stopped);

        owner_a.leave_native().unwrap();
        retire(owner_a);
        let drained = era
            .drain_owner_cons_reserves_for_finish(std::iter::once(closed_a))
            .expect("drain retired reserve");
        let (collector, keeper) = era.finish_drained(drained).unwrap();
        drop(collector);
        drop(keeper);
    });
}

/// Deterministic regression for remembered-set membership across non-collecting
/// owner cons reserve grants (`PublishedGcImage::from_legacy`) and parallel
/// `TableMut::edit`:
/// 1. Path A (non-collecting grant fold): a tenured owner written on `heap`
///    (`Logged` in `heap.mutator_gc.remset`) is frozen into entry 0 by
///    `grant_owner_cons_reserves_stopped`, then written again before any GC
///    with a fresh young child. Remembered-set membership must hold across the
///    second write, and the subsequent stopped minor collection must retain
///    the young child, clear the owner's remembered claim, and drain the
///    parallel tracker back to empty.
/// 2. Path C (parallel `TableMut::edit`): a parallel owner claims a tenured
///    boxed `HashTable` into its own `OwnerGcState::hot.remset`, then a serial
///    write checks membership on that same table before any GC, and a stopped
///    minor collection retains the young child and clears the claim.
pub(super) fn owner_cons_reserve_grant_preserves_remembered_membership_across_serial_and_table_writes<
    K,
    W,
>(
    roots_era: &mut dyn FnMut(&mut dyn for<'e> FnMut(ParallelHeapEra<'e, K>, RootsFixture)),
    world_roots: W,
) where
    K: EraKeeper + std::fmt::Debug,
    W: Copy
        + for<'k, 's, 'e, 'o> Fn(
            &'k K,
            &'s mut AllStopped<'e>,
            &'o mut Vec<Value>,
        ) -> Result<
            Vec<*mut *mut crate::tagged::header::MarkerObj>,
            RendezvousError,
        >,
{
    use crate::tagged::gc::mutator_registration::TableMut;
    use crate::value::{HashTableTest, LispHashTable};

    roots_era(&mut |era, _fixture| {
        let mut owner_a = activate(era.register(1931, 4).unwrap(), era.heap_identity(), 1931);
        let key_a = owner_a.key();

        // Allocate a vector (for Path A) and a boxed hash table (for Path C)
        // and promote both to the old generation via a real stopped minor GC.
        owner_a.enter_native(&[]).unwrap();
        let mut stopped = era.stop().unwrap();
        let (vec_owner, table_owner) = {
            let mut collector = era.core.collector.borrow_mut();
            let heap = collector.as_mut().unwrap().registration_heap_mut();
            let v = heap.alloc_vector(vec![Value::NIL]);
            let t = heap.alloc_hash_table(LispHashTable::new(HashTableTest::Eq));
            heap.close_alloc_regions();
            (v, t)
        };
        let vec_root = unsafe { SharedRoot::in_heap_identity(era.heap_identity(), vec_owner) };
        let table_root = unsafe { SharedRoot::in_heap_identity(era.heap_identity(), table_owner) };
        stopped.trace(|_, _| Ok(())).unwrap();
        complete(stopped);

        owner_a.leave_native().unwrap();
        owner_a.enter_native(&[vec_root, table_root]).unwrap();
        let mut stopped = era.stop().unwrap();
        era.collect_stopped_minor(&mut stopped, world_roots)
            .expect("initial minor promotes vector and hash table to old generation");
        {
            let mut collector = era.core.collector.borrow_mut();
            let heap = collector.as_mut().unwrap().registration_heap_mut();
            assert!(heap.value_is_old_for_test(vec_owner));
            assert!(heap.value_is_old_for_test(table_owner));
            assert!(heap._satb_layout_reserve.parallel_remembered_is_empty());
        }
        complete(stopped);
        owner_a.leave_native().unwrap();

        // --- Path A: Write #1 -> non-collecting grant (from_legacy) -> Write #2 ---
        let vec_root_a = unsafe { SharedRoot::in_heap_identity(era.heap_identity(), vec_owner) };
        let table_root_a =
            unsafe { SharedRoot::in_heap_identity(era.heap_identity(), table_owner) };
        owner_a.enter_native(&[vec_root_a, table_root_a]).unwrap();
        let mut stopped = era.stop().unwrap();
        let young_child_a = {
            let mut collector = era.core.collector.borrow_mut();
            let heap = collector.as_mut().unwrap().registration_heap_mut();
            let first_young = heap.alloc_cons(Value::fixnum(101), Value::fixnum(102));
            heap.remember_owner(vec_owner);
            heap.assert_remembered_membership_for_test(vec_owner);
            assert_eq!(heap.current_mutator_gc().remset, [vec_owner]);
            heap.close_alloc_regions();
            first_young
        };

        // Non-collecting grant folds and refreezes entry 0 (`PublishedGcImage::from_legacy`),
        // moving `vec_owner` out of `heap.mutator_gc.remset` into entry 0's frozen image.
        let outcomes = era
            .grant_owner_cons_reserves_stopped(&stopped, &[(key_a, MeasuredInterval::zero())])
            .expect("non-collecting grant must fold remembered owner into frozen entry 0");
        let closed_a = outcomes.into_iter().next().unwrap().1.expect("grant A");

        // Write #2 before any GC: attach a fresh young child to `vec_owner` and
        // check remembered-set membership (this panicked at generational.rs:226/235
        // before parallel-era remembered-set tracking).
        let young_child_a2 = {
            let mut collector = era.core.collector.borrow_mut();
            let heap = collector.as_mut().unwrap().registration_heap_mut();
            assert!(heap.current_mutator_gc().remset.is_empty());
            heap.assert_remembered_membership_for_test(vec_owner);
            let second_young = heap.alloc_cons(Value::fixnum(201), Value::fixnum(202));
            // Store directly into the tenured vector slot without rooting `second_young`:
            // only entry 0's frozen remset keeps `second_young` alive across the minor GC.
            unsafe {
                let ptr = vec_owner
                    .gc_veclike_ptr()
                    .expect("vector pointer")
                    .cast_mut()
                    .cast::<crate::tagged::header::VectorObj>();
                (&mut *ptr).data[0] = second_young;
            }
            heap.remember_owner(vec_owner);
            heap.assert_remembered_membership_for_test(vec_owner);
            heap.close_alloc_regions();
            let _ = young_child_a;
            second_young
        };
        stopped.trace(|_, _| Ok(())).unwrap();
        complete(stopped);
        owner_a.leave_native().unwrap();

        // --- Path C: parallel `TableMut::edit` claims `table_owner` into owner A's remset ---
        let table_key = Value::fixnum(777);
        let mut book_a = closed_a.into_active();
        let young_table_val = {
            let mut region_a = OwnerAllocRegion::new();
            book_a.carve_cons_detached(&mut region_a).unwrap();
            let v = region_a
                .alloc_cons(Value::fixnum(301), Value::fixnum(302))
                .expect("detached young cons for table value");
            let closed_after = book_a.close_for_stop_detached(&mut region_a).unwrap();
            closed_after.verify(&owner_a, &book_a, &region_a).unwrap();
            contended::with_run(&mut owner_a, |access| {
                let mut lease = TableMut::enter(access, table_owner).expect("enter TableMut");
                lease.edit(|ht| {
                    let key = table_key.to_hash_key(&HashTableTest::Eq);
                    ht.data.insert(key, table_key, v);
                });
                // Second edit on the already-Logged table exercises the pre-CAS
                // record -> CAS-false -> undo_last path (no leaked count).
                lease.edit(|ht| {
                    let key = Value::fixnum(778).to_hash_key(&HashTableTest::Eq);
                    ht.data.insert(key, Value::fixnum(778), Value::fixnum(1));
                });
            });
            v
        };

        // Re-stop without collecting yet: `table_owner` is claimed Logged in
        // owner A's published remset (not `heap.mutator_gc.remset`), and
        // `vec_owner` is still claimed Logged in entry 0's frozen remset.
        let vec_root2 = unsafe { SharedRoot::in_heap_identity(era.heap_identity(), vec_owner) };
        let table_root2 = unsafe { SharedRoot::in_heap_identity(era.heap_identity(), table_owner) };
        owner_a.enter_native(&[vec_root2, table_root2]).unwrap();
        let mut stopped = era.stop().unwrap();
        {
            let mut collector = era.core.collector.borrow_mut();
            let heap = collector.as_mut().unwrap().registration_heap_mut();
            heap.assert_remembered_membership_for_test(vec_owner);
            heap.assert_remembered_membership_for_test(table_owner);
            heap.remember_owner(table_owner);
            heap.assert_remembered_membership_for_test(table_owner);
        }

        // Return owner A's closed cons lease at this stop so minor admission
        // sees zero live owner cons reserves, then run a real stopped minor
        // collection: both `young_child_a2` (via entry 0's frozen remset) and
        // `young_table_val` (via owner A's published remset) must be promoted
        // and survive, both remembered claims must be cleared, and the parallel
        // remembered tracker must drain back to empty.
        era.reclaim_owner_cons_registrations_stopped(&stopped, &[key_a.registration()])
            .expect("reclaim owner A closed cons lease before minor");
        era.collect_stopped_minor(&mut stopped, world_roots)
            .expect("stopped minor must trace both entry-0 and peer remembered sets");
        {
            let mut collector = era.core.collector.borrow_mut();
            let heap = collector.as_mut().unwrap().registration_heap_mut();
            assert!(
                heap._satb_layout_reserve.parallel_remembered_is_empty(),
                "parallel remembered tracker must be empty after stopped collection"
            );
            // Check block registration + live/old trailer bitmaps BEFORE
            // dereferencing either cons cell (so a regression that swept a
            // child fails cleanly instead of reading freed memory).
            for (label, cell, expected_car, expected_cdr) in [
                ("entry-0 frozen remset child", young_child_a2, 201, 202),
                ("peer TableMut remset child", young_table_val, 301, 302),
            ] {
                let (trailer, idx) = heap
                    .old_cons_trailer(cell)
                    .unwrap_or_else(|| panic!("{label} block was swept"));
                assert!(
                    trailer.is_live_generational(idx),
                    "{label} was swept instead of surviving minor GC"
                );
                assert!(
                    trailer.is_old(idx),
                    "{label} was not promoted to the old generation"
                );
                assert_eq!(cell.cons_car(), Value::fixnum(expected_car));
                assert_eq!(cell.cons_cdr(), Value::fixnum(expected_cdr));
            }
            heap.assert_remembered_membership_for_test(vec_owner);
            heap.assert_remembered_membership_for_test(table_owner);
        }
        complete(stopped);

        owner_a.leave_native().unwrap();
        drop(book_a);
        retire(owner_a);
        let (mut collector, keeper) = era.finish().unwrap();
        assert!(
            collector
                .registration_heap_mut()
                ._satb_layout_reserve
                .parallel_remembered_is_empty(),
            "parallel remembered tracker must be empty after era finish"
        );
        drop(collector);
        drop(keeper);
    });
}
