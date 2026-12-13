//! `gc-elapsed` covers the whole collection. GNU `garbage_collect` adds its
//! entire duration (alloc.c, "Accumulate statistics"). A Neomacs cycle is
//! spread over several safe points (concurrent start, termination, sweep
//! slices), so every call of the cycle must count, not only the last one.

use crate::emacs_core::eval::Context;
use std::time::Duration;

fn gc_elapsed(ev: &Context) -> f64 {
    ev.builtin_var_value_by_name("gc-elapsed")
        .and_then(|value| value.as_number_f64())
        .unwrap_or(0.0)
}

fn gcs_done(ev: &Context) -> i64 {
    ev.builtin_var_value_by_name("gcs-done")
        .and_then(|value| value.as_fixnum())
        .unwrap_or(0)
}

fn unrooted_garbage(ev: &mut Context) {
    // Unrooted non-cons garbage is swept object by object, so the sweep
    // takes many bounded slices (cons blocks with no survivors are released
    // at termination and leave no sweep work). One opening threshold is
    // enough objects for those slices. A larger burst stays in
    // `bytes_since_gc` after the mark pays that threshold, and the next safe
    // point then finishes the sweep instead of slicing it.
    let threshold = ev.tagged_heap.gc_threshold();
    let start = ev.tagged_heap.bytes_since_gc();
    let mut n = 0u64;
    while ev.tagged_heap.bytes_since_gc().saturating_sub(start) < threshold {
        let _ = ev
            .tagged_heap
            .alloc_bignum(malachite::integer::Integer::from(
                (1u128 << 100) + n as u128,
            ));
        n += 1;
        assert!(n < 1_000_000, "one gc threshold of bignums never filled");
    }
}

/// Start a cycle from safe points and stop at the first sweep slice, with the
/// consing counter still under the threshold so each later safe point sweeps
/// exactly one slice.
fn start_sliced_cycle(ev: &mut Context) {
    // Incremental multi-slice sweeps cannot be observed when GC stress forces
    // every safe point to run a synchronous stop-the-world cycle.
    ev.gc_stress = false;
    // A safe point sweeps 8 bignum pages (64 KiB, 1024 slots). The slice
    // that finishes the sweep is not counted, so more than three unfinished
    // slices needs at least five slices: 40 pages, about 2.3 MB. One 4 MB
    // budget covers that and, once the mark pays it, leaves the counter
    // inside the threshold so the sweep slices instead of finishing at once.
    ev.set_gc_threshold(4 * 1024 * 1024);
    // The first cycle is the stop-the-world bootstrap; later cycles mark
    // concurrently and sweep in slices.
    ev.gc_collect_from_current_roots_impl(true);
    for _ in 0..20 {
        unrooted_garbage(ev);
        let mut sweeping = false;
        for _ in 0..20_000 {
            if ev.tagged_heap.sweep_in_progress() {
                sweeping = true;
                break;
            }
            ev.gc_collect_from_current_roots();
            if ev.tagged_heap.mark_in_progress() {
                std::thread::sleep(Duration::from_micros(200));
            }
        }
        assert!(sweeping, "no incremental sweep started");
        if ev.tagged_heap.bytes_since_gc() <= ev.tagged_heap.gc_threshold() {
            return;
        }
        // The mark window consed past the threshold (a busy test runner), so
        // the next safe point would finish the sweep at once. Complete this
        // cycle through the explicit path and try again.
        ev.gc_collect_from_current_roots_impl(true);
    }
    panic!("could not observe a fresh incremental sweep");
}

#[test]
fn gc_elapsed_covers_every_slice_of_an_incremental_cycle() {
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    start_sliced_cycle(&mut ev);
    assert!(
        ev.tagged_heap.cycle_elapsed() > Duration::ZERO,
        "the start and termination calls of the cycle were not counted"
    );
    let done_before = gcs_done(&ev);
    let mut unfinished_slices = 0;
    while ev.tagged_heap.sweep_in_progress() {
        let banked = ev.tagged_heap.cycle_elapsed();
        ev.gc_collect_from_current_roots();
        if !ev.tagged_heap.sweep_in_progress() {
            break;
        }
        unfinished_slices += 1;
        assert!(
            ev.tagged_heap.cycle_elapsed() > banked,
            "sweep slice {unfinished_slices} added no time to the cycle"
        );
        assert_eq!(
            gcs_done(&ev),
            done_before,
            "an unfinished slice completed a cycle"
        );
        assert!(unfinished_slices < 100_000, "the sweep never drained");
    }
    assert!(
        unfinished_slices > 3,
        "the cycle needs more than 3 sweep slices, took {unfinished_slices}"
    );
    assert_eq!(gcs_done(&ev), done_before + 1);
    assert_eq!(
        ev.tagged_heap.cycle_elapsed(),
        Duration::ZERO,
        "a cycle completed by the collector entry leaves no banked time"
    );
}

#[test]
fn gc_elapsed_publishes_the_banked_time_when_the_cycle_completes() {
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    start_sliced_cycle(&mut ev);
    let elapsed_before = gc_elapsed(&ev);
    let mut banked = ev.tagged_heap.cycle_elapsed();
    while ev.tagged_heap.sweep_in_progress() {
        banked = ev.tagged_heap.cycle_elapsed();
        ev.gc_collect_from_current_roots();
    }
    // The completing call publishes the earlier calls' time plus its own.
    assert!(banked > Duration::ZERO);
    assert!(
        gc_elapsed(&ev) - elapsed_before >= banked.as_secs_f64() * (1.0 - 1e-9),
        "gc-elapsed grew {} s, the cycle's earlier calls took {} s",
        gc_elapsed(&ev) - elapsed_before,
        banked.as_secs_f64()
    );
}

#[test]
fn gc_elapsed_counts_an_in_flight_cycle_drained_by_garbage_collect() {
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    start_sliced_cycle(&mut ev);
    let banked = ev.tagged_heap.cycle_elapsed();
    assert!(banked > Duration::ZERO);
    let done_before = gcs_done(&ev);
    let elapsed_before = gc_elapsed(&ev);
    // Explicit `garbage-collect` drains the cycle in flight, then collects.
    ev.gc_collect_from_current_roots_impl(true);
    assert_eq!(gcs_done(&ev), done_before + 1);
    assert_eq!(ev.tagged_heap.cycle_elapsed(), Duration::ZERO);
    assert!(
        gc_elapsed(&ev) - elapsed_before >= banked.as_secs_f64() * (1.0 - 1e-9),
        "the drained cycle's earlier calls are missing from gc-elapsed"
    );
}

/// Two Contexts of one heap bank into the same cycle. `gc-elapsed` grows by
/// that sum on one publish, and the next cycle's bank starts at zero.
#[test]
fn two_contexts_bank_one_cycle_and_publish_the_sum_once() {
    use crate::emacs_core::eval::ThreadingMode;
    use std::sync::mpsc;

    crate::test_utils::init_test_tracing();
    #[cfg(feature = "jit")]
    crate::emacs_core::jit::force_jit_off_for_test(true);
    let mut main =
        Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
    let before = gc_elapsed(&main);
    main.tagged_heap.bank_cycle_elapsed(Duration::from_secs(1));
    let baton = main.start_green_runtime().expect("start the Green runtime");
    let (to_main, from_worker) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        baton.enter();
        let mut owner = Context::new_green_owner(&baton);
        assert_eq!(
            owner.tagged_heap.cycle_elapsed(),
            Duration::from_secs(1),
            "the further owner does not see the first Context's slice"
        );
        owner.tagged_heap.bank_cycle_elapsed(Duration::from_secs(2));
        let banked = owner.tagged_heap.cycle_elapsed();
        let elapsed = gc_elapsed(&owner);
        let publishes = super::gc_pacing::gc_elapsed_publish_count_for_test();
        owner.retire_green_owner();
        to_main
            .send((baton, banked, elapsed, publishes))
            .expect("send the baton back");
    });
    let (baton, banked, elapsed_on_owner, owner_publishes) =
        from_worker.recv().expect("the baton comes back");
    baton.enter();
    worker.join().expect("the further owner finished");
    assert_eq!(banked, Duration::from_secs(3));
    assert_eq!(
        elapsed_on_owner, before,
        "banking must not publish gc-elapsed"
    );
    assert_eq!(owner_publishes, 0, "the further owner published a cycle");
    assert_eq!(main.tagged_heap.cycle_elapsed(), Duration::from_secs(3));
    let publishes = super::gc_pacing::gc_elapsed_publish_count_for_test();
    main.publish_completed_cycle(Duration::ZERO);
    assert_eq!(
        super::gc_pacing::gc_elapsed_publish_count_for_test(),
        publishes + 1,
        "the shared bank must be published once"
    );
    let after_first = gc_elapsed(&main);
    assert_eq!(after_first, before + 3.0);
    assert_eq!(main.tagged_heap.cycle_elapsed(), Duration::ZERO);
    main.tagged_heap.bank_cycle_elapsed(Duration::from_secs(4));
    assert_eq!(
        main.tagged_heap.cycle_elapsed(),
        Duration::from_secs(4),
        "the next cycle must not keep the published bank"
    );
    main.publish_completed_cycle(Duration::ZERO);
    assert_eq!(
        super::gc_pacing::gc_elapsed_publish_count_for_test(),
        publishes + 2
    );
    assert_eq!(gc_elapsed(&main), after_first + 4.0);
    assert_eq!(main.tagged_heap.cycle_elapsed(), Duration::ZERO);
}

#[test]
fn completing_an_in_flight_sliced_cycle_does_not_allocate_a_stray_float() {
    use neovm_value::tagged::gc::MemoryUseCountSlot;

    let mut ev = Context::new(crate::test_utils::unit_runtime());
    start_sliced_cycle(&mut ev);
    let elapsed_val_before = ev
        .builtin_var_value_by_name("gc-elapsed")
        .expect("gc-elapsed is bound");
    let elapsed_before = elapsed_val_before
        .as_float()
        .expect("gc-elapsed starts as a float");
    let floats_before =
        ev.tagged_heap.memory_use_counts_snapshot()[MemoryUseCountSlot::Floats.index()];
    let done_before = gcs_done(&ev);

    while ev.tagged_heap.sweep_in_progress() {
        ev.gc_collect_from_current_roots();
    }

    assert_eq!(gcs_done(&ev), done_before + 1);
    let floats_after =
        ev.tagged_heap.memory_use_counts_snapshot()[MemoryUseCountSlot::Floats.index()];
    assert_eq!(
        floats_after - floats_before,
        0,
        "completing a cycle already in flight must not allocate a fresh gc-elapsed float in memory-use-counts"
    );
    let elapsed_val_after = ev
        .builtin_var_value_by_name("gc-elapsed")
        .expect("gc-elapsed remains bound");
    let elapsed_after = elapsed_val_after
        .as_float()
        .expect("gc-elapsed remains a float");
    assert!(
        elapsed_after > elapsed_before,
        "gc-elapsed must advance when the cycle completes ({elapsed_after} <= {elapsed_before})"
    );
    assert_eq!(
        elapsed_val_before.as_float(),
        Some(elapsed_before),
        "previously captured gc-elapsed float must remain immutable"
    );
    assert_ne!(
        elapsed_val_before, elapsed_val_after,
        "published gc-elapsed must be a distinct float object from the prior value"
    );
}

#[test]
fn explicit_garbage_collect_matches_gnu_gc_elapsed_float_allocation_contract() {
    use neovm_value::tagged::gc::MemoryUseCountSlot;

    let mut ev = Context::new(crate::test_utils::unit_runtime());
    // Normal float `gc-elapsed`: explicit GC allocates 1 float (GNU src/alloc.c:5968-5974).
    let floats_before =
        ev.tagged_heap.memory_use_counts_snapshot()[MemoryUseCountSlot::Floats.index()];
    let _ = ev.gc_collect_from_current_roots_impl(true);
    let floats_after =
        ev.tagged_heap.memory_use_counts_snapshot()[MemoryUseCountSlot::Floats.index()];
    assert_eq!(
        floats_after - floats_before,
        1,
        "explicit garbage-collect with float gc-elapsed allocates 1 float as in GNU"
    );

    // Non-float `gc-elapsed`: GNU `if (FLOATP (Vgc_elapsed))` leaves it alone and allocates 0 floats.
    ev.set_variable("gc-elapsed", neovm_value::value::Value::NIL);
    let floats_before_nil =
        ev.tagged_heap.memory_use_counts_snapshot()[MemoryUseCountSlot::Floats.index()];
    let _ = ev.gc_collect_from_current_roots_impl(true);
    let floats_after_nil =
        ev.tagged_heap.memory_use_counts_snapshot()[MemoryUseCountSlot::Floats.index()];
    assert_eq!(
        floats_after_nil - floats_before_nil,
        0,
        "explicit garbage-collect with nil gc-elapsed must not allocate a float"
    );
    assert!(
        ev.builtin_var_value_by_name("gc-elapsed")
            .is_some_and(|v| v.is_nil()),
        "non-float gc-elapsed must remain untouched as in GNU"
    );
}

/// Start a fresh sliced cycle from an already-bootstrapped Context without
/// running a second explicit GC first, so callers can measure exact float and
/// `gcs-done` deltas from before the split cycle starts.
fn start_sliced_cycle_from_idle(ev: &mut Context) {
    ev.gc_stress = false;
    unrooted_garbage(ev);
    let mut sweeping = false;
    for _ in 0..20_000 {
        if ev.tagged_heap.sweep_in_progress() {
            sweeping = true;
            break;
        }
        ev.gc_collect_from_current_roots();
        if ev.tagged_heap.mark_in_progress() {
            std::thread::sleep(Duration::from_micros(200));
        }
    }
    assert!(sweeping, "expected an in-flight sliced cycle");
}

#[test]
fn draining_an_in_flight_sliced_cycle_via_explicit_gc_charges_one_float_per_gc() {
    use neovm_value::tagged::gc::MemoryUseCountSlot;

    let mut ev = Context::new(crate::test_utils::unit_runtime());
    ev.set_gc_threshold(256 * 1024);
    // Finish the stop-the-world bootstrap cycle so the next cycle is split.
    let _ = ev.gc_collect_from_current_roots_impl(true);

    let floats_before =
        ev.tagged_heap.memory_use_counts_snapshot()[MemoryUseCountSlot::Floats.index()];
    let done_before = gcs_done(&ev);
    let elapsed_before = ev
        .builtin_var_value_by_name("gc-elapsed")
        .expect("gc-elapsed is bound");

    // Cross the threshold with bignums (0 user floats) to start a split cycle,
    // then force an explicit `(garbage-collect)` before the split cycle finishes.
    start_sliced_cycle_from_idle(&mut ev);
    assert_eq!(
        gcs_done(&ev),
        done_before,
        "split cycle must still be in flight before explicit garbage-collect"
    );
    let _ = ev.gc_collect_from_current_roots_impl(true);

    let floats_after =
        ev.tagged_heap.memory_use_counts_snapshot()[MemoryUseCountSlot::Floats.index()];
    let gcs_delta = (gcs_done(&ev) - done_before) as u64;
    assert_eq!(
        gcs_delta, 1,
        "drained split cycle + explicit GC counts as 1 GC"
    );
    assert_eq!(
        floats_after - floats_before,
        gcs_delta,
        "GC floats charged ({}) must equal gcs-done delta ({gcs_delta})",
        floats_after - floats_before
    );
    let elapsed_after = ev
        .builtin_var_value_by_name("gc-elapsed")
        .expect("gc-elapsed remains bound");
    assert_ne!(
        elapsed_before, elapsed_after,
        "published gc-elapsed must be a fresh float object"
    );
    assert!(
        elapsed_after.as_float().expect("gc-elapsed is float")
            >= elapsed_before
                .as_float()
                .expect("prior gc-elapsed is float"),
        "gc-elapsed must be non-decreasing"
    );
}

#[test]
fn sliced_cycle_with_nil_gc_elapsed_charges_zero_floats_across_start_and_drain() {
    use neovm_value::tagged::gc::MemoryUseCountSlot;

    // Case 1: `gc-elapsed` is nil before the split cycle starts, then drained
    // by explicit `(garbage-collect)` — zero GC floats charged in total.
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    ev.set_gc_threshold(256 * 1024);
    let _ = ev.gc_collect_from_current_roots_impl(true);
    ev.set_variable("gc-elapsed", neovm_value::value::Value::NIL);

    let floats_before =
        ev.tagged_heap.memory_use_counts_snapshot()[MemoryUseCountSlot::Floats.index()];
    let done_before = gcs_done(&ev);
    start_sliced_cycle_from_idle(&mut ev);
    let _ = ev.gc_collect_from_current_roots_impl(true);
    let floats_after =
        ev.tagged_heap.memory_use_counts_snapshot()[MemoryUseCountSlot::Floats.index()];
    assert_eq!(gcs_done(&ev), done_before + 1);
    assert_eq!(
        floats_after - floats_before,
        0,
        "split cycle + explicit GC with nil gc-elapsed must charge 0 floats in total"
    );
    assert!(
        ev.builtin_var_value_by_name("gc-elapsed")
            .is_some_and(|v| v.is_nil()),
        "nil gc-elapsed must stay nil"
    );

    // Case 2: split cycle starts while `gc-elapsed` is a float, then
    // `gc-elapsed` is rebound to nil before completion — completing/draining
    // discards the reserved slot and allocates 0 additional floats while nil.
    ev.set_variable("gc-elapsed", neovm_value::value::Value::make_float(0.0));
    start_sliced_cycle_from_idle(&mut ev);
    ev.set_variable("gc-elapsed", neovm_value::value::Value::NIL);
    let floats_after_rebind =
        ev.tagged_heap.memory_use_counts_snapshot()[MemoryUseCountSlot::Floats.index()];
    let _ = ev.gc_collect_from_current_roots_impl(true);
    let floats_after_discard =
        ev.tagged_heap.memory_use_counts_snapshot()[MemoryUseCountSlot::Floats.index()];
    assert_eq!(
        floats_after_discard - floats_after_rebind,
        0,
        "discarding a reserved slot after gc-elapsed is rebound to nil must charge 0 floats"
    );
    assert!(
        ev.builtin_var_value_by_name("gc-elapsed")
            .is_some_and(|v| v.is_nil()),
        "nil gc-elapsed must stay nil after discard"
    );
}
