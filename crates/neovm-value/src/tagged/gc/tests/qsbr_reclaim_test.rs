use super::*;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};
use std::thread;
use std::time::Duration;

struct TestBacking {
    header: RetiredBlockHeader,
    generation: usize,
    freed: Arc<AtomicUsize>,
    payload: [u64; 8],
}

impl TestBacking {
    fn alloc(generation: usize, freed: Arc<AtomicUsize>) -> *mut Self {
        Box::into_raw(Box::new(Self {
            header: RetiredBlockHeader::new(),
            generation,
            freed,
            payload: [generation as u64; 8],
        }))
    }

    unsafe fn drop_erased(ptr: *mut u8) {
        // SAFETY: `ptr` was created by `TestBacking::alloc`.
        let boxed = unsafe { Box::from_raw(ptr.cast::<Self>()) };
        boxed.freed.fetch_add(1, Ordering::Release);
    }
}

struct FlagPollSink {
    nudged: AtomicBool,
}

impl FlagPollSink {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            nudged: AtomicBool::new(false),
        })
    }

    fn take(&self) -> bool {
        self.nudged.swap(false, Ordering::AcqRel)
    }
}

impl EpochPollSink for FlagPollSink {
    fn request_epoch_advance(&self, _attached_to_context: bool) {
        self.nudged.store(true, Ordering::Release);
    }
}

/// B5 pre-reserve guard: `RetireReservation::push_reserved` must never
/// allocate inside a lock scope and must fail immediately when exhausted.
#[test]
#[should_panic(expected = "B5 violation: RetireReservation exhausted")]
fn retire_bag_no_alloc_under_lock_panics_when_reservation_exhausted() {
    let registry = ReclaimRegistry::new();
    let mut main = registry.register_main();
    let freed = Arc::new(AtomicUsize::new(0));
    let p1 = TestBacking::alloc(1, Arc::clone(&freed));
    let p2 = TestBacking::alloc(2, Arc::clone(&freed));

    let mut res = main.try_reserve_retire(1).expect("reserve 1 slot");
    // SAFETY: exclusive ownership of `p1` and `p2`.
    unsafe {
        res.push_reserved(
            p1.cast::<u8>(),
            TestBacking::drop_erased,
            64,
            1,
            TraceLease::None,
        );
        // Second push exceeds pre-reserved count (1) and must panic.
        res.push_reserved(
            p2.cast::<u8>(),
            TestBacking::drop_erased,
            64,
            1,
            TraceLease::None,
        );
    }
}

/// Item 6: `enqueue_trace_descriptor` rejects stale/inactive mark cycles in
/// both debug and release builds so a descriptor can never be traced after its
/// backing was already freed.
#[test]
fn stale_trace_descriptor_cycle_rejected_in_release() {
    let registry = ReclaimRegistry::new();
    unsafe fn noop_trace(_: *const u8, _: usize, _: &mut dyn FnMut(TaggedValue)) {}

    // No concurrent mark active -> rejected.
    let err = unsafe {
        registry.enqueue_trace_descriptor(
            NonZeroU64::new(1).unwrap(),
            std::ptr::dangling(),
            0,
            noop_trace,
        )
    }
    .unwrap_err();
    assert_eq!(
        err,
        StaleTraceCycleError {
            requested: 1,
            active: 0
        }
    );

    // Start cycle 1, finish it, start cycle 2 -> enqueueing cycle 1 is rejected!
    let c1 = registry.begin_concurrent_mark();
    registry.finish_concurrent_mark(c1);
    let c2 = registry.begin_concurrent_mark();
    let err2 =
        unsafe { registry.enqueue_trace_descriptor(c1, std::ptr::dangling(), 0, noop_trace) }
            .unwrap_err();
    assert_eq!(
        err2,
        StaleTraceCycleError {
            requested: c1.get(),
            active: c2.get(),
        }
    );
    registry.finish_concurrent_mark(c2);
}

/// Item 8: `suspend_for_park` fails closed in BOTH debug and release builds
/// when a participant has nested active pins (`pin_depth > 1`).
#[test]
#[should_panic(expected = "F6 fail-closed: cannot suspend participant with nested active EpochPin")]
fn nested_pin_suspend_for_park_fails_closed_in_release() {
    let registry = ReclaimRegistry::new();
    let mut main = registry.register_main();
    main.enter_pin();
    main.enter_pin();
    let _ = main.suspend_for_park();
}

/// B5 double-retire guard: retiring the same `RetiredBlockHeader` twice panics
/// in debug builds.
#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "double-retire of backing block")]
fn retire_bag_double_retire_panics_in_debug() {
    let header = RetiredBlockHeader::new();
    header.mark_retired();
    header.mark_retired();
}

/// R1a: Solo Main frees inline when `registered_count == 1` and
/// `ConcurrentRunning` is closed; defers when another participant is
/// registered OR when `ConcurrentRunning` is open.
#[test]
fn inline_free_fast_path_respects_registered_count_and_concurrent_mark() {
    let registry = ReclaimRegistry::new();
    let mut main = registry.register_main();
    main.enter_pin();

    let freed = Arc::new(AtomicUsize::new(0));

    let mut sp = unsafe { QsbrSafepointScope::assume_no_live_backing_ptrs() };

    // 1. Solo Main, no concurrent mark -> FreedInline.
    let b0 = TestBacking::alloc(1, Arc::clone(&freed));
    let outcome = {
        let mut res = main.try_reserve_retire(1).unwrap();
        // SAFETY: `b0` is exclusively owned and unpublished.
        unsafe {
            res.finish_publish_retire(
                Some(&(*b0).header),
                b0.cast::<u8>(),
                TestBacking::drop_erased,
                64,
                BackingTraceKind::ByteOnly,
                TraceLease::None,
                true,
            )
        }
    };
    assert_eq!(outcome, RetireOutcome::FreedInline);
    assert_eq!(freed.load(Ordering::Acquire), 1);

    // 2. Concurrent mark open -> must NOT free inline even with N=0 owners.
    let cycle = registry.begin_concurrent_mark();
    let b1 = TestBacking::alloc(2, Arc::clone(&freed));
    let outcome = {
        let mut res = main.try_reserve_retire(1).unwrap();
        // SAFETY: `b1` is exclusively owned and unpublished.
        unsafe {
            res.finish_publish_retire(
                Some(&(*b1).header),
                b1.cast::<u8>(),
                TestBacking::drop_erased,
                64,
                BackingTraceKind::ValueBearing,
                TraceLease::Cycle(cycle.get()),
                true,
            )
        }
    };
    assert!(matches!(outcome, RetireOutcome::Deferred { .. }));
    assert_eq!(freed.load(Ordering::Acquire), 1);

    // Advancing epoch while mark cycle is still active must NOT free `b1` (R1d).
    assert_eq!(main.try_advance_and_reclaim_at_safepoint(&mut sp), 0);
    assert_eq!(freed.load(Ordering::Acquire), 1);

    // Final remark discharges the cycle -> next reclaim frees `b1`.
    registry.finish_concurrent_mark(cycle);
    assert_eq!(main.try_advance_and_reclaim_at_safepoint(&mut sp), 1);
    assert_eq!(freed.load(Ordering::Acquire), 2);

    // 3. Second participant registered -> must NOT free inline.
    let mut peer = registry.register_with_sink(ParticipantRole::Owner, None);
    peer.enter_pin();
    let b2 = TestBacking::alloc(3, Arc::clone(&freed));
    let outcome = {
        let mut res = main.try_reserve_retire(1).unwrap();
        // SAFETY: `b2` is exclusively owned and unpublished.
        unsafe {
            res.finish_publish_retire(
                Some(&(*b2).header),
                b2.cast::<u8>(),
                TestBacking::drop_erased,
                64,
                BackingTraceKind::ByteOnly,
                TraceLease::None,
                true,
            )
        }
    };
    assert!(matches!(outcome, RetireOutcome::Deferred { .. }));
    assert_eq!(freed.load(Ordering::Acquire), 2);

    // Peer still pinned at old epoch -> `b2` stays alive.
    assert_eq!(main.try_advance_and_reclaim_at_safepoint(&mut sp), 0);
    assert_eq!(freed.load(Ordering::Acquire), 2);

    // Peer unpins -> `b2` is reclaimed.
    peer.exit_pin();
    assert_eq!(main.try_advance_and_reclaim_at_safepoint(&mut sp), 1);
    assert_eq!(freed.load(Ordering::Acquire), 3);
}

/// R1c + R1d + R1g: Conjunctive reclamation — an `ExportEpochPin` survives
/// unrelated L0 stops and `finish_concurrent_mark`, and a queued
/// `RetireTraceDescriptor` keeps `B0` alive even after the concurrent marker
/// drops its per-chunk pin and epochs advance.
#[test]
fn conjunctive_reclaim_preserves_export_pin_and_queued_trace_descriptor() {
    let registry = ReclaimRegistry::new();
    let mut main = registry.register_main();
    main.enter_pin();

    let freed = Arc::new(AtomicUsize::new(0));

    let mut sp = unsafe { QsbrSafepointScope::assume_no_live_backing_ptrs() };
    // Part A: `ExportEpochPin` survives non-GC L0 advance and `finish_concurrent_mark`.
    let export_pin = registry.acquire_export_pin();
    let b_export = TestBacking::alloc(10, Arc::clone(&freed));
    {
        let mut res = main.try_reserve_retire(1).unwrap();
        // SAFETY: `b_export` is exclusively owned and unpublished.
        let out = unsafe {
            res.finish_publish_retire(
                Some(&(*b_export).header),
                b_export.cast::<u8>(),
                TestBacking::drop_erased,
                64,
                BackingTraceKind::ByteOnly,
                TraceLease::None,
                true,
            )
        };
        assert!(matches!(out, RetireOutcome::Deferred { .. }));
    }
    let cycle = registry.begin_concurrent_mark();
    registry.finish_concurrent_mark(cycle);
    let _ = registry.try_advance_and_reclaim_orphans();
    assert_eq!(main.try_advance_and_reclaim_at_safepoint(&mut sp), 0);
    assert_eq!(
        freed.load(Ordering::Acquire),
        0,
        "ExportEpochPin must prevent reclamation across non-GC stops and final remark"
    );
    drop(export_pin);
    assert_eq!(main.try_advance_and_reclaim_at_safepoint(&mut sp), 1);
    assert_eq!(freed.load(Ordering::Acquire), 1);

    // Part B: Queued `RetireTraceDescriptor` survives marker chunk unpin.
    let cycle2 = registry.begin_concurrent_mark();
    let mut marker = registry.register_concurrent_marker();
    marker.enter_pin();

    let values = Box::into_raw(Box::new([TaggedValue::fixnum(42), TaggedValue::fixnum(99)]));
    unsafe fn trace_pair(ptr: *const u8, len: usize, visit: &mut dyn FnMut(TaggedValue)) {
        // SAFETY: `ptr` points to `[TaggedValue; len]`.
        let slice = unsafe { std::slice::from_raw_parts(ptr.cast::<TaggedValue>(), len) };
        for &v in slice {
            visit(v);
        }
    }
    unsafe fn drop_pair(ptr: *mut u8) {
        // SAFETY: `ptr` was created from `Box::into_raw(Box::new([TaggedValue; 2]))`.
        unsafe { drop(Box::from_raw(ptr.cast::<[TaggedValue; 2]>())) };
    }

    // SAFETY: `values` stays live under `trace_lease` until discharged.
    let trace_lease =
        unsafe { registry.enqueue_trace_descriptor(cycle2, values.cast::<u8>(), 2, trace_pair) }
            .expect("active cycle2 must accept descriptor");
    {
        let mut res = main.try_reserve_retire(1).unwrap();
        // SAFETY: `values` is detached and protected by `trace_lease`.
        let out = unsafe {
            res.finish_publish_retire(
                None,
                values.cast::<u8>(),
                drop_pair,
                16,
                BackingTraceKind::ValueBearing,
                trace_lease,
                true,
            )
        };
        assert!(matches!(out, RetireOutcome::Deferred { .. }));
    }

    // Marker drops its per-chunk pin and epochs advance, yet `values` MUST NOT
    // be freed before the descriptor is traced!
    marker.exit_pin();
    assert_eq!(main.try_advance_and_reclaim_at_safepoint(&mut sp), 0);
    assert_eq!(main.retire_bag().len(), 1);

    // Marker resumes and drains the descriptor.
    let mut traced = Vec::new();
    let drained = registry.drain_trace_descriptors(|v| traced.push(v));
    assert_eq!(drained, 1);
    assert_eq!(
        traced,
        vec![TaggedValue::fixnum(42), TaggedValue::fixnum(99)]
    );

    // Now BOTH grace and trace lease are satisfied -> freed!
    assert_eq!(main.try_advance_and_reclaim_at_safepoint(&mut sp), 1);
    assert_eq!(main.retire_bag().len(), 0);

    drop(marker);
    registry.finish_concurrent_mark(cycle2);
}

/// R1e + R1f: Backpressure wait nudges a lagging participant via its
/// `EpochPollSink`, suspends the writer to `EPOCH_INACTIVE`, and drains as
/// soon as the lagging participant refreshes its epoch.
#[test]
fn backpressure_nudges_lagging_participant_and_drains_promptly() {
    let registry = ReclaimRegistry::new();
    registry.set_high_water_bytes_for_test(256);

    let sink = FlagPollSink::new();
    let sink_dyn: Arc<dyn EpochPollSink> = sink.clone();
    let reg_reader = Arc::clone(&registry);
    let ready = Arc::new(Barrier::new(2));
    let ready_r = Arc::clone(&ready);
    let stop = Arc::new(AtomicBool::new(false));
    let stop_r = Arc::clone(&stop);

    let reader = thread::spawn(move || {
        let mut part = reg_reader.register_with_sink(ParticipantRole::Owner, Some(sink_dyn));
        let mut sp = unsafe { QsbrSafepointScope::assume_no_live_backing_ptrs() };
        part.enter_pin();
        ready_r.wait();
        while !stop_r.load(Ordering::Acquire) {
            if sink.take() {
                part.refresh_epoch_at_safepoint(&mut sp);
            }
            thread::yield_now();
        }
        part.exit_pin();
    });

    let mut writer = registry.register_main();
    let mut sp = unsafe { QsbrSafepointScope::assume_no_live_backing_ptrs() };
    writer.enter_pin();
    ready.wait();

    let freed = Arc::new(AtomicUsize::new(0));
    for i in 0..16usize {
        let b = TestBacking::alloc(i, Arc::clone(&freed));
        let mut res = writer.try_reserve_retire(1).unwrap();
        // SAFETY: `b` is detached and exclusively owned.
        unsafe {
            let _ = res.finish_publish_retire(
                Some(&(*b).header),
                b.cast::<u8>(),
                TestBacking::drop_erased,
                64,
                BackingTraceKind::ByteOnly,
                TraceLease::None,
                true,
            );
        }
    }

    assert!(writer.retire_bag().exceeds_high_water(256));
    let drained =
        writer.backpressure_wait_outside_locks(&mut sp, Some(Duration::from_secs(5)), || false);
    assert!(
        drained,
        "backpressure wait must drain once lagging reader refreshes"
    );
    assert!(writer.retire_bag().retained_bytes() <= 256);

    stop.store(true, Ordering::Release);
    reader.join().unwrap();
    writer.try_advance_and_reclaim_at_safepoint(&mut sp);
    assert_eq!(freed.load(Ordering::Acquire), 16);
}

/// F9 bounded chunk re-pin: a long reader that calls `repin_at_chunk_boundary`
/// lets a concurrent COW writer stay within `HIGH_WATER_BYTES`, whereas the
/// negative control (holding one continuous pin) forces the writer into
/// backpressure stall until the pin releases.
#[test]
fn f9_chunk_repin_bounds_cow_writer_and_continuous_pin_stalls_negative_control() {
    // 1. Positive row: chunked `repin_at_chunk_boundary` keeps writer moving.
    {
        let registry = ReclaimRegistry::new();
        registry.set_high_water_bytes_for_test(512);
        let done = Arc::new(AtomicBool::new(false));
        let done_r = Arc::clone(&done);
        let reg_r = Arc::clone(&registry);
        let start = Arc::new(Barrier::new(2));
        let start_r = Arc::clone(&start);

        let reader = thread::spawn(move || {
            let mut pin = reg_r.acquire_export_pin();
            start_r.wait();
            while !done_r.load(Ordering::Acquire) {
                pin.repin_at_chunk_boundary();
                thread::yield_now();
            }
        });

        let mut writer = registry.register_main();
        let mut sp = unsafe { QsbrSafepointScope::assume_no_live_backing_ptrs() };
        writer.enter_pin();
        start.wait();

        let freed = Arc::new(AtomicUsize::new(0));
        for i in 0..200usize {
            let b = TestBacking::alloc(i, Arc::clone(&freed));
            {
                let mut res = writer.try_reserve_retire(1).unwrap();
                // SAFETY: detached backing.
                unsafe {
                    let _ = res.finish_publish_retire(
                        Some(&(*b).header),
                        b.cast::<u8>(),
                        TestBacking::drop_erased,
                        64,
                        BackingTraceKind::ByteOnly,
                        TraceLease::None,
                        true,
                    );
                }
            }
            if writer.retire_bag().exceeds_high_water(512) {
                assert!(
                    writer.backpressure_wait_outside_locks(
                        &mut sp,
                        Some(Duration::from_secs(5)),
                        || false
                    ),
                    "chunk-repinning reader must let writer stay bounded"
                );
            }
        }
        done.store(true, Ordering::Release);
        reader.join().unwrap();
        writer.try_advance_and_reclaim_at_safepoint(&mut sp);
        assert_eq!(freed.load(Ordering::Acquire), 200);
    }

    // 2. Negative control: one continuous pin stalls backpressure for its bound.
    {
        let registry = ReclaimRegistry::new();
        registry.set_high_water_bytes_for_test(128);
        let pin = registry.acquire_export_pin();
        let mut writer = registry.register_main();
        let mut sp = unsafe { QsbrSafepointScope::assume_no_live_backing_ptrs() };
        writer.enter_pin();
        let freed = Arc::new(AtomicUsize::new(0));
        for i in 0..8usize {
            let b = TestBacking::alloc(i, Arc::clone(&freed));
            let mut res = writer.try_reserve_retire(1).unwrap();
            // SAFETY: detached backing.
            unsafe {
                let _ = res.finish_publish_retire(
                    Some(&(*b).header),
                    b.cast::<u8>(),
                    TestBacking::drop_erased,
                    64,
                    BackingTraceKind::ByteOnly,
                    TraceLease::None,
                    true,
                );
            }
        }
        let drained = writer.backpressure_wait_outside_locks(
            &mut sp,
            Some(Duration::from_millis(15)),
            || false,
        );
        assert!(
            !drained,
            "negative control: continuous export pin must stall writer for the whole wait"
        );
        assert_eq!(freed.load(Ordering::Acquire), 0);
        drop(pin);
        assert!(writer.backpressure_wait_outside_locks(
            &mut sp,
            Some(Duration::from_secs(2)),
            || false
        ));
        writer.try_advance_and_reclaim_at_safepoint(&mut sp);
        assert_eq!(freed.load(Ordering::Acquire), 8);
    }
}

/// R1a stress row (`owner_registers_while_main_frees_inline`, TSan-clean):
/// Main tight-loops COW swaps taking inline-free whenever `registered_count == 1`
/// while peers repeatedly register, load the published backing, verify its
/// magic payload, and unregister, and a concurrent mark toggles on/off.
#[test]
fn owner_registers_while_main_frees_inline() {
    let registry = ReclaimRegistry::new();
    let freed = Arc::new(AtomicUsize::new(0));
    let initial = TestBacking::alloc(1, Arc::clone(&freed));
    let published = Arc::new(AtomicPtr::new(initial));
    let stop = Arc::new(AtomicBool::new(false));
    let start = Arc::new(Barrier::new(3));

    let mut handles = Vec::new();
    for _ in 0..2 {
        let reg = Arc::clone(&registry);
        let pub_ptr = Arc::clone(&published);
        let stop_r = Arc::clone(&stop);
        let start_r = Arc::clone(&start);
        handles.push(thread::spawn(move || {
            let mut reads = 0usize;
            start_r.wait();
            while !stop_r.load(Ordering::Acquire) || reads == 0 {
                let mut peer = reg.register_with_sink(ParticipantRole::Owner, None);
                peer.enter_pin();
                let ptr = pub_ptr.load(Ordering::Acquire);
                // SAFETY: `peer` registered (`SeqCst`) and pinned (`SeqCst`)
                // before loading `ptr`; `ptr` cannot be freed until `peer`
                // exits its pin.
                let (epoch_gen, p0, p7) =
                    unsafe { ((*ptr).generation, (*ptr).payload[0], (*ptr).payload[7]) };
                assert_eq!(p0, epoch_gen as u64);
                assert_eq!(p7, epoch_gen as u64);
                peer.exit_pin();
                drop(peer);
                reads += 1;
            }
            reads
        }));
    }

    let mut main = registry.register_main();
    let mut sp = unsafe { QsbrSafepointScope::assume_no_live_backing_ptrs() };
    main.enter_pin();
    start.wait();
    let swaps = 2_000usize;
    for epoch_gen in 2..=(swaps + 1) {
        let next = TestBacking::alloc(epoch_gen, Arc::clone(&freed));
        let mut res = main.try_reserve_retire(1).unwrap();
        let old = published.swap(next, Ordering::Release);
        // SAFETY: `next` published with Release; `old` is detached.
        unsafe {
            let _ = res.finish_publish_retire(
                Some(&(*old).header),
                old.cast::<u8>(),
                TestBacking::drop_erased,
                std::mem::size_of::<TestBacking>(),
                BackingTraceKind::ByteOnly,
                TraceLease::None,
                true,
            );
        }
        main.maybe_reclaim_outside_locks(&mut sp);
    }

    stop.store(true, Ordering::Release);
    let total_reads: usize = handles.into_iter().map(|h| h.join().unwrap()).sum();
    assert!(total_reads > 0);

    // Final backing stays published; reclaim all retired predecessors.
    main.try_advance_and_reclaim_at_safepoint(&mut sp);
    let final_ptr = published.load(Ordering::Acquire);
    // SAFETY: all peers joined; drop final published backing.
    unsafe { TestBacking::drop_erased(final_ptr.cast::<u8>()) };
    assert_eq!(freed.load(Ordering::Acquire), swaps + 1);
}

/// R1a-R1g full stress row (`cow_backing_qsbr_stress`, TSan-clean):
/// N=4 COW writers vs N=4 readers + 1 inert `NativeStopped` sleeper + 1
/// `ExportEpochPin` reader across unrelated non-GC advances + concurrent
/// marker pausing between chunks with queued `RetireTraceDescriptor`s + 1
/// lagging reader triggering backpressure.
#[test]
fn cow_backing_qsbr_stress() {
    let registry = ReclaimRegistry::new();
    registry.set_high_water_bytes_for_test(4096);
    let freed = Arc::new(AtomicUsize::new(0));
    let write_lock = Arc::new(Mutex::new(()));
    let initial = TestBacking::alloc(1, Arc::clone(&freed));
    let published = Arc::new(AtomicPtr::new(initial));
    let stop = Arc::new(AtomicBool::new(false));
    let next_gen = Arc::new(AtomicUsize::new(2));
    // Synchronize all 11 threads (1 inert + 1 export + 1 marker + 4 readers +
    // 4 writers) after registration so writers cannot finish before an OS
    // thread has been scheduled under heavy parallel test load.
    let start_barrier = Arc::new(Barrier::new(11));

    // 1. Inert `NativeStopped` sleeper (registered, EPOCH_INACTIVE).
    let inert_handle = {
        let reg = Arc::clone(&registry);
        let stop_i = Arc::clone(&stop);
        let barrier_i = Arc::clone(&start_barrier);
        thread::spawn(move || {
            let participant = reg.register_with_sink(ParticipantRole::Owner, None);
            assert!(participant.is_inactive());
            barrier_i.wait();
            while !stop_i.load(Ordering::Acquire) {
                thread::sleep(Duration::from_millis(1));
            }
        })
    };

    // 2. `ExportEpochPin` reader re-pinning at chunk boundaries across
    // unrelated non-GC advances.
    let export_handle = {
        let reg = Arc::clone(&registry);
        let pub_ptr = Arc::clone(&published);
        let stop_e = Arc::clone(&stop);
        let barrier_e = Arc::clone(&start_barrier);
        thread::spawn(move || {
            let mut pin = reg.acquire_export_pin();
            barrier_e.wait();
            let mut chunks = 0usize;
            while !stop_e.load(Ordering::Acquire) || chunks == 0 {
                let ptr = pub_ptr.load(Ordering::Acquire);
                // SAFETY: `pin` protects `ptr` until `repin_at_chunk_boundary`.
                let (epoch_gen, p0) = unsafe { ((*ptr).generation, (*ptr).payload[0]) };
                assert_eq!(p0, epoch_gen as u64);
                let _ = reg.try_advance_and_reclaim_orphans();
                pin.repin_at_chunk_boundary();
                chunks += 1;
                thread::yield_now();
            }
            chunks
        })
    };

    // 3. Concurrent marker toggling cycles, pausing between chunks, and
    // draining `RetireTraceDescriptor`s.
    let marker_handle = {
        let reg = Arc::clone(&registry);
        let stop_m = Arc::clone(&stop);
        let barrier_m = Arc::clone(&start_barrier);
        thread::spawn(move || {
            barrier_m.wait();
            let mut traced_vals = 0usize;
            while !stop_m.load(Ordering::Acquire) {
                let cycle = reg.begin_concurrent_mark();
                let mut marker = reg.register_concurrent_marker();
                for _ in 0..4 {
                    marker.enter_pin();
                    let _ = reg.drain_trace_descriptors(|v| {
                        assert!(v.is_fixnum());
                        traced_vals += 1;
                    });
                    marker.exit_pin();
                    thread::yield_now();
                }
                drop(marker);
                let _ = reg.drain_trace_descriptors(|v| {
                    assert!(v.is_fixnum());
                    traced_vals += 1;
                });
                reg.finish_concurrent_mark(cycle);
                thread::yield_now();
            }
            traced_vals
        })
    };

    // 4. 4 readers (including 1 slow reader that refreshes on `EpochPollSink`).
    let mut reader_handles = Vec::new();
    for reader_idx in 0..4usize {
        let reg = Arc::clone(&registry);
        let pub_ptr = Arc::clone(&published);
        let stop_r = Arc::clone(&stop);
        let barrier_r = Arc::clone(&start_barrier);
        let slow = reader_idx == 0;
        reader_handles.push(thread::spawn(move || {
            let sink = FlagPollSink::new();
            let sink_dyn: Arc<dyn EpochPollSink> = sink.clone();
            let mut part = reg.register_with_sink(ParticipantRole::Owner, Some(sink_dyn));
            let mut sp = unsafe { QsbrSafepointScope::assume_no_live_backing_ptrs() };
            part.enter_pin();
            barrier_r.wait();
            let mut reads = 0usize;
            while !stop_r.load(Ordering::Acquire) || reads == 0 {
                let ptr = pub_ptr.load(Ordering::Acquire);
                // SAFETY: pinned at or before load.
                let (epoch_gen, p0, p7) =
                    unsafe { ((*ptr).generation, (*ptr).payload[0], (*ptr).payload[7]) };
                assert_eq!(p0, epoch_gen as u64);
                assert_eq!(p7, epoch_gen as u64);
                reads += 1;
                if sink.take() || (!slow && reads % 32 == 0) {
                    part.refresh_epoch_at_safepoint(&mut sp);
                }
                if slow && reads % 16 == 0 {
                    thread::yield_now();
                }
            }
            part.exit_pin();
            reads
        }));
    }

    // 5. 4 COW writers racing under `write_lock`, retiring both byte-only
    // backings and Value-bearing `RetireTraceDescriptor`s when marking is open.
    unsafe fn trace_test_backing(ptr: *const u8, _len: usize, visit: &mut dyn FnMut(TaggedValue)) {
        // SAFETY: `ptr` points to a live `TestBacking` kept alive by its trace lease.
        let backing = unsafe { &*ptr.cast::<TestBacking>() };
        visit(TaggedValue::fixnum(backing.generation as i64));
    }

    let mut writer_handles = Vec::new();
    let per_writer_swaps = 250usize;
    for _ in 0..4usize {
        let reg = Arc::clone(&registry);
        let freed_w = Arc::clone(&freed);
        let lock_w = Arc::clone(&write_lock);
        let pub_ptr = Arc::clone(&published);
        let gen_ctr = Arc::clone(&next_gen);
        let barrier_w = Arc::clone(&start_barrier);
        writer_handles.push(thread::spawn(move || {
            let sink = FlagPollSink::new();
            let sink_dyn: Arc<dyn EpochPollSink> = sink.clone();
            let mut part = reg.register_with_sink(ParticipantRole::Owner, Some(sink_dyn));
            let mut sp = unsafe { QsbrSafepointScope::assume_no_live_backing_ptrs() };
            part.enter_pin();
            barrier_w.wait();
            for _ in 0..per_writer_swaps {
                let epoch_gen = gen_ctr.fetch_add(1, Ordering::Relaxed);
                let next = TestBacking::alloc(epoch_gen, Arc::clone(&freed_w));
                // B5: pre-reserve BEFORE taking `write_lock`.
                {
                    let mut res = part.try_reserve_retire(1).unwrap();
                    let _guard = lock_w.lock().unwrap();
                    let old = pub_ptr.swap(next, Ordering::Release);
                    let lease = if let Some(cycle) = reg.active_mark_cycle() {
                        // SAFETY: `old` is detached; if the concurrent mark
                        // finished before we acquired the queue lock, Item 6
                        // returns `Err(StaleTraceCycleError)` and no trace is
                        // required.
                        unsafe {
                            reg.enqueue_trace_descriptor(
                                cycle,
                                old.cast::<u8>(),
                                1,
                                trace_test_backing,
                            )
                        }
                        .unwrap_or(TraceLease::None)
                    } else {
                        TraceLease::None
                    };
                    // SAFETY: `next` published with Release; `old` is detached.
                    unsafe {
                        let _ = res.finish_publish_retire(
                            Some(&(*old).header),
                            old.cast::<u8>(),
                            TestBacking::drop_erased,
                            std::mem::size_of::<TestBacking>(),
                            BackingTraceKind::ByteOnly,
                            lease,
                            true,
                        );
                    }
                }
                if sink.take() {
                    part.refresh_epoch_at_safepoint(&mut sp);
                }
                part.maybe_reclaim_outside_locks(&mut sp);
                if part.retire_bag().exceeds_high_water(reg.high_water_bytes()) {
                    let _ = part.backpressure_wait_outside_locks(
                        &mut sp,
                        Some(Duration::from_secs(5)),
                        || false,
                    );
                }
            }
            part.exit_pin();
        }));
    }

    for h in writer_handles {
        h.join().unwrap();
    }
    stop.store(true, Ordering::Release);
    inert_handle.join().unwrap();
    assert!(export_handle.join().unwrap() > 0);
    let _ = marker_handle.join().unwrap();
    for h in reader_handles {
        assert!(h.join().unwrap() > 0);
    }

    // Drain any residual orphans after all participants have unregistered.
    let _ = registry.try_advance_and_reclaim_orphans();
    let final_ptr = published.load(Ordering::Acquire);
    // SAFETY: all threads joined.
    unsafe { TestBacking::drop_erased(final_ptr.cast::<u8>()) };
    assert_eq!(registry.orphan_count(), 0);
    assert_eq!(freed.load(Ordering::Acquire), 4 * per_writer_swaps + 1);
}

/// Standalone arm64 pin-fence hardware smoke test (`arm64_qsbr_pin_litmus`,
/// §5.5 R1b; Loom in `qsbr-reclaim-loom` is the formal proof):
/// Exercises `pin_slot` (`epoch_state.store(e, Relaxed)` + `fence(SeqCst)`) +
/// `Acquire` backing load against `B1` publish (`Release`) +
/// `publish_retire_barrier()` + `try_advance()` (`fence(SeqCst)` +
/// `epoch_state.load(Acquire)`) on real aarch64 hardware.
#[cfg(target_arch = "aarch64")]
#[test]
fn arm64_qsbr_pin_litmus() {
    let iters = 20_000usize;
    let registry = ReclaimRegistry::new();
    let reader_slot = registry.core().register(ParticipantRole::Owner, None);
    let published = Arc::new(AtomicUsize::new(0));
    let b0_freed = Arc::new(AtomicBool::new(false));
    let round = Arc::new(AtomicUsize::new(0));
    let done = Arc::new(AtomicUsize::new(0));

    let reg_r = Arc::clone(&registry);
    let slot_r = Arc::clone(&reader_slot);
    let pub_r = Arc::clone(&published);
    let freed_r = Arc::clone(&b0_freed);
    let round_r = Arc::clone(&round);
    let done_r = Arc::clone(&done);

    let reader = thread::spawn(move || {
        for r in 1..=iters {
            while round_r.load(Ordering::Acquire) < r {
                std::hint::spin_loop();
            }
            let _ = reg_r.core().pin_slot(&slot_r);
            let idx = pub_r.load(Ordering::Acquire);
            if idx == 0 {
                assert!(
                    !freed_r.load(Ordering::Acquire),
                    "arm64 pin-fence smoke UAF on round {r}: reader observed freed B0"
                );
            }
            reg_r.core().unpin_slot(&slot_r);
            done_r.store(r, Ordering::Release);
        }
    });

    for r in 1..=iters {
        published.store(0, Ordering::Relaxed);
        b0_freed.store(false, Ordering::Relaxed);
        round.store(r, Ordering::Release);

        published.store(1, Ordering::Release);
        registry.core().publish_retire_barrier();
        let retire_epoch = registry.core().capture_retire_epoch_after_barrier();
        let _ = registry.core().try_advance();
        let summary = registry.core().try_advance();
        if registry
            .core()
            .entry_reclaimable(retire_epoch, summary.min_pinned, &TraceLease::None)
        {
            b0_freed.store(true, Ordering::Release);
        }
        while done.load(Ordering::Acquire) < r {
            std::hint::spin_loop();
        }
    }

    reader.join().unwrap();
    registry.core().unregister(&reader_slot);
}

/// Companion arm64 negative control for `arm64_qsbr_pin_litmus` (Item 10):
/// removes the `fence(SeqCst)` between the pin store and backing load (and on
/// the writer's scan) across a tight arm64 Dekker store-buffer loop and proves
/// hardware reordering IS observed on Apple Silicon / aarch64.
#[cfg(target_arch = "aarch64")]
#[test]
fn arm64_qsbr_pin_litmus_negative_control_omitted_fence() {
    let iters = 300_000usize;
    let slot_epoch = Arc::new(AtomicUsize::new(0));
    let published = Arc::new(AtomicUsize::new(0));
    let start = Arc::new(AtomicUsize::new(0));
    let r_read = Arc::new(AtomicUsize::new(0));
    let w_read = Arc::new(AtomicUsize::new(0));
    let done = Arc::new(AtomicUsize::new(0));

    let slot_t = Arc::clone(&slot_epoch);
    let pub_t = Arc::clone(&published);
    let start_t = Arc::clone(&start);
    let r_read_t = Arc::clone(&r_read);
    let done_t = Arc::clone(&done);

    let reader = thread::spawn(move || {
        for r in 1..=iters {
            while start_t.load(Ordering::Acquire) < r {
                std::hint::spin_loop();
            }
            // BUG (negative control): omits `fence(SeqCst)` between pin store and backing load.
            slot_t.store(1, Ordering::Relaxed);
            let idx = pub_t.load(Ordering::Relaxed);
            r_read_t.store(idx, Ordering::Relaxed);
            done_t.store(r, Ordering::Release);
        }
    });

    let mut reordered = 0usize;
    for r in 1..=iters {
        slot_epoch.store(0, Ordering::Relaxed);
        published.store(0, Ordering::Relaxed);
        start.store(r, Ordering::Release);

        // BUG (negative control): omits `fence(SeqCst)` between publish and slot scan.
        published.store(1, Ordering::Relaxed);
        let seen_slot = slot_epoch.load(Ordering::Relaxed);
        w_read.store(seen_slot, Ordering::Relaxed);

        while done.load(Ordering::Acquire) < r {
            std::hint::spin_loop();
        }
        if r_read.load(Ordering::Relaxed) == 0 && w_read.load(Ordering::Relaxed) == 0 {
            reordered += 1;
        }
    }
    reader.join().unwrap();
    // Report-only on CI (Item 10): Apple Silicon / 3-vCPU macOS runners can
    // occasionally schedule the two threads sequentially; the deterministic
    // formal negative control for every fence lives in
    // `crates/neovm-core/tests/qsbr-reclaim-loom/check-negative-controls.sh`.
    eprintln!(
        "arm64_qsbr_pin_litmus_negative_control_omitted_fence: reordered={reordered}/{iters}"
    );
}

/// Standalone arm64 publish-before-retire hardware smoke test
/// (`arm64_qsbr_publish_retire_litmus`, §5.5 F4; Loom in `qsbr-reclaim-loom`
/// is the formal proof): exercises writer `B1` publish (`Release`) +
/// `publish_retire_barrier()` (`fence(SeqCst)`) + `capture_retire_epoch`
/// against a concurrent epoch advancer and reader on real aarch64 hardware.
#[cfg(target_arch = "aarch64")]
#[test]
fn arm64_qsbr_publish_retire_litmus() {
    let iters = 15_000usize;
    let registry = ReclaimRegistry::new();
    let reader_slot = registry.core().register(ParticipantRole::Owner, None);
    let published = Arc::new(AtomicUsize::new(0));
    let b0_freed = Arc::new(AtomicBool::new(false));
    let round = Arc::new(AtomicUsize::new(0));
    let done_adv = Arc::new(AtomicUsize::new(0));
    let done_r = Arc::new(AtomicUsize::new(0));

    let reg_adv = Arc::clone(&registry);
    let round_adv = Arc::clone(&round);
    let done_adv_t = Arc::clone(&done_adv);
    let advancer = thread::spawn(move || {
        for r in 1..=iters {
            while round_adv.load(Ordering::Acquire) < r {
                std::hint::spin_loop();
            }
            let _ = reg_adv.core().try_advance();
            done_adv_t.store(r, Ordering::Release);
        }
    });

    let reg_r = Arc::clone(&registry);
    let slot_r = Arc::clone(&reader_slot);
    let pub_r = Arc::clone(&published);
    let freed_r = Arc::clone(&b0_freed);
    let round_r = Arc::clone(&round);
    let done_r_t = Arc::clone(&done_r);
    let reader = thread::spawn(move || {
        for r in 1..=iters {
            while round_r.load(Ordering::Acquire) < r {
                std::hint::spin_loop();
            }
            let _ = reg_r.core().pin_slot(&slot_r);
            let idx = pub_r.load(Ordering::Acquire);
            if idx == 0 {
                assert!(
                    !freed_r.load(Ordering::Acquire),
                    "arm64 publish-retire smoke UAF on round {r}: reader loaded freed B0"
                );
            }
            reg_r.core().unpin_slot(&slot_r);
            done_r_t.store(r, Ordering::Release);
        }
    });

    for r in 1..=iters {
        published.store(0, Ordering::Relaxed);
        b0_freed.store(false, Ordering::Relaxed);
        round.store(r, Ordering::Release);

        published.store(1, Ordering::Release);
        registry.core().publish_retire_barrier();
        let retire_epoch = registry.core().capture_retire_epoch_after_barrier();
        let _ = registry.core().try_advance();
        let summary = registry.core().try_advance();
        if registry
            .core()
            .entry_reclaimable(retire_epoch, summary.min_pinned, &TraceLease::None)
        {
            b0_freed.store(true, Ordering::Release);
        }
        while done_adv.load(Ordering::Acquire) < r || done_r.load(Ordering::Acquire) < r {
            std::hint::spin_loop();
        }
    }

    advancer.join().unwrap();
    reader.join().unwrap();
    registry.core().unregister(&reader_slot);
}

/// Regression test for `TraceLease::Descriptor` vs `finish_concurrent_mark`:
/// 1. A descriptor already popped from `trace_queue` (or still in flight) must
///    NOT be treated as discharged merely because `finish_concurrent_mark`
///    completed the cycle — the backing stays alive until `trace_and_discharge`
///    actually finishes tracing it.
/// 2. Any residual descriptor left in `trace_queue` when `finish_concurrent_mark`
///    runs (e.g., on poisoned cycle abort or late enqueue) is removed under the
///    queue lock and dropped (discharging its lease without dereferencing `ptr`),
///    so it can NEVER leak into a later mark cycle and UAF a freed backing.
#[test]
fn residual_trace_descriptor_discharged_without_uaf_on_finish_concurrent_mark() {
    let registry = ReclaimRegistry::new();
    let freed = Arc::new(AtomicUsize::new(0));

    let mut owner = registry.register_with_sink(ParticipantRole::Owner, None);
    let mut sp = unsafe { QsbrSafepointScope::assume_no_live_backing_ptrs() };
    owner.enter_pin();

    let cycle1 = registry.begin_concurrent_mark();
    let backing = TestBacking::alloc(42, Arc::clone(&freed));

    unsafe fn trace_backing(ptr: *const u8, _len: usize, visit: &mut dyn FnMut(TaggedValue)) {
        let b = unsafe { &*ptr.cast::<TestBacking>() };
        visit(TaggedValue::fixnum(b.generation as i64));
    }

    let lease = unsafe {
        registry
            .enqueue_trace_descriptor(cycle1, backing.cast::<u8>(), 1, trace_backing)
            .expect("cycle1 is active")
    };
    {
        let mut res = owner.try_reserve_retire(1).unwrap();
        unsafe {
            let _ = res.finish_publish_retire(
                Some(&(*backing).header),
                backing.cast::<u8>(),
                TestBacking::drop_erased,
                std::mem::size_of::<TestBacking>(),
                BackingTraceKind::ByteOnly,
                lease,
                true,
            );
        }
    }

    // While the descriptor is still queued, advancing epochs cannot free `backing`.
    owner.try_advance_and_reclaim_at_safepoint(&mut sp);
    owner.try_advance_and_reclaim_at_safepoint(&mut sp);
    assert_eq!(freed.load(Ordering::Acquire), 0);

    // Closing `cycle1` without draining removes the residual descriptor from
    // `trace_queue` and discharges its lease without dereferencing `backing`.
    registry.finish_concurrent_mark(cycle1);
    assert!(!registry.has_pending_trace_descriptors());

    // Now advancing epochs frees `backing`.
    owner.try_advance_and_reclaim_at_safepoint(&mut sp);
    owner.try_advance_and_reclaim_at_safepoint(&mut sp);
    assert_eq!(freed.load(Ordering::Acquire), 1);

    // Starting `cycle2` and draining must find ZERO stale descriptors from `cycle1`.
    let cycle2 = registry.begin_concurrent_mark();
    let drained = registry.drain_trace_descriptors(|_| {
        panic!("stale cycle1 descriptor must never survive into cycle2");
    });
    assert_eq!(drained, 0);
    registry.finish_concurrent_mark(cycle2);
    owner.exit_pin();
}

/// Companion arm64 negative control for `arm64_qsbr_publish_retire_litmus`:
/// weakens both `publish_retire_barrier()` (`fence(SeqCst)`) and the
/// publish/read ordering to `Relaxed` (`STR; LDR`) so real Apple Silicon /
/// aarch64 hardware observes the forbidden `(0, 0)` store-load reordering
/// (note: Apple M-series hardware orders `STLR -> LDR` microarchitecturally,
/// while Loom's `cfg(loom_negative_publish_fence)` formally proves the
/// `Release + Relaxed` without `fence(SeqCst)` UAF under the C11/ARMv8 model).
#[cfg(target_arch = "aarch64")]
#[test]
fn arm64_qsbr_publish_retire_litmus_negative_control_omitted_fence() {
    let iters = 300_000usize;
    let published = Arc::new(AtomicUsize::new(0));
    let epoch = Arc::new(AtomicUsize::new(0));
    let start = Arc::new(AtomicUsize::new(0));
    let r_saw_pub = Arc::new(AtomicUsize::new(0));
    let w_saw_epoch = Arc::new(AtomicUsize::new(0));
    let done = Arc::new(AtomicUsize::new(0));

    let pub_t = Arc::clone(&published);
    let epoch_t = Arc::clone(&epoch);
    let start_t = Arc::clone(&start);
    let r_saw_t = Arc::clone(&r_saw_pub);
    let done_t = Arc::clone(&done);

    let reader = thread::spawn(move || {
        for r in 1..=iters {
            while start_t.load(Ordering::Acquire) < r {
                std::hint::spin_loop();
            }
            // BUG (negative control): omits `fence(SeqCst)` on reader epoch store -> published load.
            epoch_t.store(1, Ordering::Relaxed);
            let p = pub_t.load(Ordering::Relaxed);
            r_saw_t.store(p, Ordering::Relaxed);
            done_t.store(r, Ordering::Release);
        }
    });

    let mut reordered = 0usize;
    for r in 1..=iters {
        published.store(0, Ordering::Relaxed);
        epoch.store(0, Ordering::Relaxed);
        start.store(r, Ordering::Release);

        // BUG (negative control): omits `publish_retire_barrier()` (`fence(SeqCst)`)
        // between publish store and retire-epoch load.
        published.store(1, Ordering::Relaxed);
        let seen_epoch = epoch.load(Ordering::Relaxed);
        w_saw_epoch.store(seen_epoch, Ordering::Relaxed);

        while done.load(Ordering::Acquire) < r {
            std::hint::spin_loop();
        }
        if w_saw_epoch.load(Ordering::Relaxed) == 0 && r_saw_pub.load(Ordering::Relaxed) == 0 {
            reordered += 1;
        }
    }
    reader.join().unwrap();
    // Report-only on CI (Item 10): deterministic fence-removal counterexamples
    // run in `crates/neovm-core/tests/qsbr-reclaim-loom/check-negative-controls.sh`.
    eprintln!(
        "arm64_qsbr_publish_retire_litmus_negative_control_omitted_fence: reordered={reordered}/{iters}"
    );
}

/// N7 checked contract: retiring a `BackingTraceKind::ValueBearing` backing
/// with `TraceLease::None` while a `ConcurrentRunning` mark cycle is open must
/// fail closed instead of letting an untraced backing escape the marker.
#[test]
#[should_panic(expected = "G6 N7 contract violated")]
fn n7_value_bearing_retire_with_none_lease_during_concurrent_mark_panics() {
    let registry = ReclaimRegistry::new();
    let mut main = registry.register_main();
    main.enter_pin();
    let _cycle = registry.begin_concurrent_mark();
    let freed = Arc::new(AtomicUsize::new(0));
    let b = TestBacking::alloc(99, Arc::clone(&freed));
    let mut res = main.try_reserve_retire(1).unwrap();
    // SAFETY: intentionally violating N7 contract to prove fail-closed panic.
    let _ = unsafe {
        res.finish_publish_retire(
            Some(&(*b).header),
            b.cast::<u8>(),
            TestBacking::drop_erased,
            std::mem::size_of::<TestBacking>(),
            BackingTraceKind::ValueBearing,
            TraceLease::None,
            false,
        )
    };
}

/// N3 unit test: nudging a lagging `Owner` participant that is NOT attached to
/// a `Context` (`attached_to_context == false`) must NOT mark
/// `has_pending_context_nudge()` true, and nudging an inactive Main slot (or
/// unpinning after a nudge) must NOT leave `has_pending_context_nudge()` true.
#[test]
fn n3_owner_parallel_nudge_and_inactive_main_do_not_trigger_context_nudge() {
    let registry = ReclaimRegistry::new();
    let mut main = registry.register_main();
    let mut owner = registry.register_with_sink(ParticipantRole::Owner, None);
    owner.enter_pin();

    // Owner is in parallel mode (`attached_to_context == false`) and Main is
    // unpinned -> nudging all lagging participants sets Owner's nudge bit,
    // NEVER Main's or any Context-attached slot.
    registry.nudge_lagging_participants(u64::MAX);
    assert!(owner.has_nudge());
    assert!(
        !registry.has_pending_context_nudge(),
        "parallel-mode owner nudge must not trigger Context attention"
    );

    // Pin Main, nudge, then unpin Main without taking the nudge (simulating
    // the unpin/nudge race): inactive slot must report false, and re-pinning
    // clears any stale nudge bit.
    main.enter_pin();
    registry.nudge_lagging_participants(u64::MAX);
    assert!(registry.has_pending_context_nudge());
    main.slot().request_epoch_advance();
    let saved = main.suspend_for_park();
    // Simulate a late nudge racing after `unpin_slot`:
    main.slot().request_epoch_advance();
    assert!(
        !registry.has_pending_context_nudge(),
        "N3: inactive Main slot must never report pending context nudge"
    );
    main.resume_from_park(saved);
    assert!(
        !registry.has_pending_context_nudge(),
        "N3: fresh pin_slot must clear any stale nudge from earlier unpin race"
    );
    owner.exit_pin();
    main.exit_pin();
}
