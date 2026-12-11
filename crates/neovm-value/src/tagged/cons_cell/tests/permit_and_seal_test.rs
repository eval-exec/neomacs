//! Unit and subprocess death tests for sealed `ConsWritePermit` lifecycle (M4,
//! L-d, L-e), detach/heapless/re-attach coherence (C1), and fail-closed
//! `ForeignHeap` / null-heap aborts while ITU is engaged (C3-3).

use super::ConsCell;
use super::permit::{
    ConsJournalPolicy, ConsWritePermit, arm_post_store_test_panic_hook,
    classify_compiled_unobserved_cons, store_cons_slot,
};
use super::sink::{
    ConsPrepareDecision, ConsSlot, ConsWriteRoute, ConsWriteSink, ConsWriteSinkVtable,
    ConsWriteTicket,
};
use crate::HookInstallStatus;
use crate::tagged::collection_reads::capture;
use crate::tagged::gc::{
    TaggedHeap, clear_tagged_heap_if_installed, set_tagged_heap, with_store_state,
};
use crate::tagged::value::{TAG_CONS, TaggedValue};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

struct RecordingSinkState {
    use_overflow: AtomicBool,
    next_ticket: AtomicU64,
    prepared: AtomicU64,
    premarked: AtomicU64,
    published: AtomicU64,
    cancelled: AtomicU64,
    overflow_bumps: AtomicU64,
    overflow_completions: AtomicU64,
    active_overflow_writers: AtomicUsize,
}

impl RecordingSinkState {
    fn new() -> Box<Self> {
        Box::new(Self {
            use_overflow: AtomicBool::new(false),
            next_ticket: AtomicU64::new(0),
            prepared: AtomicU64::new(0),
            premarked: AtomicU64::new(0),
            published: AtomicU64::new(0),
            cancelled: AtomicU64::new(0),
            overflow_bumps: AtomicU64::new(0),
            overflow_completions: AtomicU64::new(0),
            active_overflow_writers: AtomicUsize::new(0),
        })
    }

    fn make_sink(&self, heap: &TaggedHeap) -> ConsWriteSink {
        ConsWriteSink::new(
            heap.heap_identity(),
            1,
            &RECORDING_SINK_VTABLE,
            NonNull::from(self).cast(),
        )
    }
}

unsafe extern "C" fn rec_prepare(
    ctx: NonNull<()>,
    _cell_addr: usize,
    _slot: ConsSlot,
) -> ConsPrepareDecision {
    let s = unsafe { ctx.cast::<RecordingSinkState>().as_ref() };
    s.prepared.fetch_add(1, Ordering::Relaxed);
    if s.use_overflow.load(Ordering::Acquire) {
        ConsPrepareDecision::Watched(ConsWriteRoute::Overflow)
    } else {
        let t = s.next_ticket.fetch_add(1, Ordering::Relaxed) + 1;
        ConsPrepareDecision::Watched(ConsWriteRoute::Reserved(ConsWriteTicket::from_raw(t)))
    }
}

unsafe extern "C" fn rec_premark(
    ctx: NonNull<()>,
    _cell_addr: usize,
    _slot: ConsSlot,
    _ticket: ConsWriteTicket,
) {
    let s = unsafe { ctx.cast::<RecordingSinkState>().as_ref() };
    s.premarked.fetch_add(1, Ordering::Relaxed);
}

unsafe extern "C" fn rec_publish(
    ctx: NonNull<()>,
    _cell_addr: usize,
    _slot: ConsSlot,
    _ticket: ConsWriteTicket,
) {
    let s = unsafe { ctx.cast::<RecordingSinkState>().as_ref() };
    s.published.fetch_add(1, Ordering::Relaxed);
}

unsafe extern "C" fn rec_cancel(ctx: NonNull<()>, _ticket: ConsWriteTicket) {
    let s = unsafe { ctx.cast::<RecordingSinkState>().as_ref() };
    s.cancelled.fetch_add(1, Ordering::Relaxed);
}

unsafe extern "C" fn rec_bump_overflow(ctx: NonNull<()>, _cell_addr: usize, _slot: ConsSlot) {
    let s = unsafe { ctx.cast::<RecordingSinkState>().as_ref() };
    s.overflow_bumps.fetch_add(1, Ordering::Relaxed);
    s.active_overflow_writers.fetch_add(1, Ordering::AcqRel);
}

unsafe extern "C" fn rec_complete_overflow(ctx: NonNull<()>, _cell_addr: usize, _slot: ConsSlot) {
    let s = unsafe { ctx.cast::<RecordingSinkState>().as_ref() };
    s.overflow_completions.fetch_add(1, Ordering::Relaxed);
    s.active_overflow_writers.fetch_sub(1, Ordering::Release);
}

static RECORDING_SINK_VTABLE: ConsWriteSinkVtable = ConsWriteSinkVtable {
    prepare: rec_prepare,
    premark: rec_premark,
    publish: rec_publish,
    cancel: rec_cancel,
    bump_overflow: rec_bump_overflow,
    complete_overflow: rec_complete_overflow,
};

#[test]
fn permit_drop_cancel_publish_and_overflow_completion_semantics() {
    let sink_state = RecordingSinkState::new();
    let mut heap = TaggedHeap::new();
    let sink = sink_state.make_sink(&heap);
    assert_eq!(
        unsafe { heap.install_cons_write_sink(sink) },
        Ok(HookInstallStatus::Installed)
    );
    set_tagged_heap(&mut heap);
    let cell = heap.alloc_cons(TaggedValue::fixnum(1), TaggedValue::fixnum(2));
    unsafe { heap.set_itu_cons_engaged(true) }.expect("engage ITU");

    // 1. M4: Drop in Prepared(Reserved) calls cancel, not premark/publish.
    with_store_state(|store| {
        let permit = ConsWritePermit::prepare_for_unit_test(store, cell, ConsSlot::Car)
            .expect("prepare reserved");
        drop(permit);
    });
    assert_eq!(sink_state.prepared.load(Ordering::Acquire), 1);
    assert_eq!(sink_state.premarked.load(Ordering::Acquire), 0);
    assert_eq!(sink_state.published.load(Ordering::Acquire), 0);
    assert_eq!(sink_state.cancelled.load(Ordering::Acquire), 1);

    // 2. M4: Drop in Premarked(Reserved) (pre-store abort) calls cancel, not publish.
    with_store_state(|store| {
        let mut permit = ConsWritePermit::prepare_for_unit_test(store, cell, ConsSlot::Car)
            .expect("prepare reserved");
        permit.premark_for_unit_test();
        drop(permit);
    });
    assert_eq!(sink_state.premarked.load(Ordering::Acquire), 1);
    assert_eq!(sink_state.published.load(Ordering::Acquire), 0);
    assert_eq!(sink_state.cancelled.load(Ordering::Acquire), 2);

    // 3. L-d: Unwind inside REAL `commit` right after the private Release store
    //    (before `note_mapped_cons_write_post_store`) must observe `WatchedPhase::Stored`
    //    and publish Ready (NOT cancel), proving the phase transition precedes the
    //    post-store hook inside `commit`.
    arm_post_store_test_panic_hook();
    let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        with_store_state(|store| {
            store_cons_slot(
                store,
                cell,
                ConsSlot::Car,
                TaggedValue::fixnum(11),
                ConsJournalPolicy::Record,
            )
            .expect("commit reaches injected post-store panic");
        });
    }));
    assert!(unwound.is_err(), "injected post-store panic must unwind");
    assert_eq!(
        cell.cons_car(),
        TaggedValue::fixnum(11),
        "Release store must have executed before the post-store hook"
    );
    assert_eq!(sink_state.premarked.load(Ordering::Acquire), 2);
    assert_eq!(
        sink_state.published.load(Ordering::Acquire),
        1,
        "L-d: post-store unwind inside real commit must publish Ready"
    );
    assert_eq!(
        sink_state.cancelled.load(Ordering::Acquire),
        2,
        "L-d: post-store unwind inside real commit must NOT cancel"
    );

    // 4. Normal one-shot store_cons_slot on Reserved route commits cleanly.
    with_store_state(|store| {
        store_cons_slot(
            store,
            cell,
            ConsSlot::Car,
            TaggedValue::fixnum(10),
            ConsJournalPolicy::Record,
        )
        .expect("commit reserved");
    });
    assert_eq!(cell.cons_car(), TaggedValue::fixnum(10));
    assert_eq!(sink_state.premarked.load(Ordering::Acquire), 3);
    assert_eq!(sink_state.published.load(Ordering::Acquire), 2);
    assert_eq!(sink_state.cancelled.load(Ordering::Acquire), 2);

    // 5. Switch to Overflow route.
    sink_state.use_overflow.store(true, Ordering::Release);

    // 5a. Prepared(Overflow) Drop before bump_overflow does NOT call complete_overflow.
    with_store_state(|store| {
        let permit = ConsWritePermit::prepare_for_unit_test(store, cell, ConsSlot::Cdr)
            .expect("prepare overflow");
        drop(permit);
    });
    assert_eq!(sink_state.overflow_bumps.load(Ordering::Acquire), 0);
    assert_eq!(sink_state.overflow_completions.load(Ordering::Acquire), 0);
    assert_eq!(
        sink_state.active_overflow_writers.load(Ordering::Acquire),
        0
    );

    // 5b. L-e: Premarked(Overflow) Drop MUST call complete_overflow to close the interval.
    with_store_state(|store| {
        let mut permit = ConsWritePermit::prepare_for_unit_test(store, cell, ConsSlot::Cdr)
            .expect("prepare overflow");
        permit.premark_for_unit_test();
        assert_eq!(
            sink_state.active_overflow_writers.load(Ordering::Acquire),
            1
        );
        drop(permit);
    });
    assert_eq!(sink_state.overflow_bumps.load(Ordering::Acquire), 1);
    assert_eq!(sink_state.overflow_completions.load(Ordering::Acquire), 1);
    assert_eq!(
        sink_state.active_overflow_writers.load(Ordering::Acquire),
        0
    );

    // 5c. L-d/L-e: Post-store unwind inside REAL `commit` on Overflow route must
    //     also close the overflow writer interval via `complete_overflow`.
    arm_post_store_test_panic_hook();
    let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        with_store_state(|store| {
            store_cons_slot(
                store,
                cell,
                ConsSlot::Cdr,
                TaggedValue::fixnum(19),
                ConsJournalPolicy::Record,
            )
            .expect("commit reaches injected post-store panic on overflow");
        });
    }));
    assert!(
        unwound.is_err(),
        "injected overflow post-store panic must unwind"
    );
    assert_eq!(cell.cons_cdr(), TaggedValue::fixnum(19));
    assert_eq!(sink_state.overflow_bumps.load(Ordering::Acquire), 2);
    assert_eq!(sink_state.overflow_completions.load(Ordering::Acquire), 2);
    assert_eq!(
        sink_state.active_overflow_writers.load(Ordering::Acquire),
        0
    );

    // 5d. Normal store_cons_slot on Overflow route commits and closes overflow interval.
    with_store_state(|store| {
        store_cons_slot(
            store,
            cell,
            ConsSlot::Cdr,
            TaggedValue::fixnum(20),
            ConsJournalPolicy::Record,
        )
        .expect("commit overflow");
    });
    assert_eq!(cell.cons_cdr(), TaggedValue::fixnum(20));
    assert_eq!(sink_state.overflow_bumps.load(Ordering::Acquire), 3);
    assert_eq!(sink_state.overflow_completions.load(Ordering::Acquire), 3);
    assert_eq!(
        sink_state.active_overflow_writers.load(Ordering::Acquire),
        0
    );

    unsafe { heap.set_itu_cons_engaged(false) }.expect("disengage ITU");
    unsafe { clear_tagged_heap_if_installed(&heap) };
    drop(heap);
    drop(sink_state);
}

#[test]
fn c1_detach_intervening_store_without_heap_and_reattach_still_notifies_sink() {
    let sink_state = RecordingSinkState::new();
    let mut heap = TaggedHeap::new();
    let sink = sink_state.make_sink(&heap);
    assert_eq!(
        unsafe { heap.install_cons_write_sink(sink) },
        Ok(HookInstallStatus::Installed)
    );
    set_tagged_heap(&mut heap);
    let cell = heap.alloc_cons(TaggedValue::fixnum(1), TaggedValue::fixnum(2));
    unsafe { heap.set_itu_cons_engaged(true) }.expect("engage ITU");

    // Detach this heap from TLS and run an intervening heapless `with_store_state`
    // (which routes through `store_without_heap` and clears the fallback
    // `StoreWindows::itu_engaged` hint to 0).
    unsafe { clear_tagged_heap_if_installed(&heap) };
    with_store_state(|store| {
        assert!(store.heap.get().is_null());
        assert_eq!(store.windows.itu_engaged.get(), 0);
    });

    // Re-attach the engaged heap and verify a watched `setcar` still notifies.
    set_tagged_heap(&mut heap);
    with_store_state(|store| {
        assert_eq!(store.windows.itu_engaged.get(), 1);
        store_cons_slot(
            store,
            cell,
            ConsSlot::Car,
            TaggedValue::fixnum(77),
            ConsJournalPolicy::Record,
        )
        .expect("re-attached store");
    });
    assert_eq!(cell.cons_car(), TaggedValue::fixnum(77));
    assert_eq!(sink_state.prepared.load(Ordering::Acquire), 1);
    assert_eq!(sink_state.premarked.load(Ordering::Acquire), 1);
    assert_eq!(sink_state.published.load(Ordering::Acquire), 1);

    // Even if the per-store hint were artificially zeroed while ENGAGED_ITU_HEAPS > 0,
    // `prepare_in_store_slow` reads authoritative `TaggedHeap::itu_engaged` via raw
    // place and still notifies the sink.
    with_store_state(|store| {
        store.publish_itu_engaged(false);
        store_cons_slot(
            store,
            cell,
            ConsSlot::Cdr,
            TaggedValue::fixnum(88),
            ConsJournalPolicy::Record,
        )
        .expect("authoritative slow-path store");
    });
    assert_eq!(cell.cons_cdr(), TaggedValue::fixnum(88));
    assert_eq!(sink_state.prepared.load(Ordering::Acquire), 2);
    assert_eq!(sink_state.premarked.load(Ordering::Acquire), 2);
    assert_eq!(sink_state.published.load(Ordering::Acquire), 2);

    unsafe { heap.set_itu_cons_engaged(false) }.expect("disengage ITU");
    unsafe { clear_tagged_heap_if_installed(&heap) };
    drop(heap);
    drop(sink_state);
}

const DEATH_ENV: &str = "NEOVM_CONS_WRITE_DEATH_CHILD";

#[cfg(unix)]
fn assert_child_aborted_sigabrt(test_name: &str, mode: &str, expected_stderr: &str) {
    use std::os::unix::process::ExitStatusExt;
    let exe = std::env::current_exe().expect("locate current test executable");
    let output = std::process::Command::new(exe)
        .arg("--exact")
        .arg(test_name)
        .arg("--nocapture")
        .env(DEATH_ENV, mode)
        .output()
        .expect("spawn death-test child");
    assert!(
        !output.status.success(),
        "expected SIGABRT termination, got success: {output:?}"
    );
    assert_eq!(
        output.status.signal(),
        Some(6),
        "expected SIGABRT (6), got status {:?}, stderr={:?}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(expected_stderr),
        "expected stderr containing {expected_stderr:?}, got {stderr:?}"
    );
}

#[test]
#[cfg(unix)]
fn c3_3_death_test_foreign_heap_cons_write_aborts_sigabrt_uncatchable() {
    if std::env::var(DEATH_ENV).as_deref() == Ok("foreign_heap") {
        let sink_state = RecordingSinkState::new();
        let mut heap = TaggedHeap::new();
        let sink = sink_state.make_sink(&heap);
        assert_eq!(
            unsafe { heap.install_cons_write_sink(sink) },
            Ok(HookInstallStatus::Installed)
        );
        set_tagged_heap(&mut heap);
        unsafe { heap.set_itu_cons_engaged(true) }.expect("engage ITU");

        // Allocate a synthetic ConsCell outside `heap`'s owned blocks.
        let synthetic =
            Box::into_raw(Box::new(std::mem::MaybeUninit::<ConsCell>::uninit())).cast::<ConsCell>();
        unsafe {
            ConsCell::init_fresh_cons_for_test(synthetic, TaggedValue::NIL, TaggedValue::NIL);
        }
        let foreign_cons = unsafe { TaggedValue::from_bits((synthetic as usize) | TAG_CONS) };

        // Must abort via `std::process::abort()` and NEVER be caught by `catch_unwind`.
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            with_store_state(|store| {
                let _ = store_cons_slot(
                    store,
                    foreign_cons,
                    ConsSlot::Car,
                    TaggedValue::T,
                    ConsJournalPolicy::Record,
                );
            });
        }));
        std::process::exit(42);
    }

    assert_child_aborted_sigabrt(
        "tagged::cons_cell::permit_and_seal_test::c3_3_death_test_foreign_heap_cons_write_aborts_sigabrt_uncatchable",
        "foreign_heap",
        "foreign-heap cons store",
    );
}

#[test]
#[cfg(unix)]
fn c3_3_death_test_null_heap_cons_write_while_engaged_aborts_sigabrt_uncatchable() {
    if std::env::var(DEATH_ENV).as_deref() == Ok("null_heap_engaged") {
        let sink_state = RecordingSinkState::new();
        let mut heap = TaggedHeap::new();
        let sink = sink_state.make_sink(&heap);
        assert_eq!(
            unsafe { heap.install_cons_write_sink(sink) },
            Ok(HookInstallStatus::Installed)
        );
        set_tagged_heap(&mut heap);
        let cell = heap.alloc_cons(TaggedValue::NIL, TaggedValue::NIL);
        unsafe { heap.set_itu_cons_engaged(true) }.expect("engage ITU");

        // Detach the heap while ENGAGED_ITU_HEAPS > 0, then attempt a live cons
        // store through the null-heap `store_without_heap` path.
        unsafe { clear_tagged_heap_if_installed(&heap) };
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            with_store_state(|store| {
                let _ = store_cons_slot(
                    store,
                    cell,
                    ConsSlot::Car,
                    TaggedValue::T,
                    ConsJournalPolicy::Record,
                );
            });
        }));
        std::process::exit(42);
    }

    assert_child_aborted_sigabrt(
        "tagged::cons_cell::permit_and_seal_test::c3_3_death_test_null_heap_cons_write_while_engaged_aborts_sigabrt_uncatchable",
        "null_heap_engaged",
        "live cons store on null heap",
    );
}

#[test]
fn m1_c2_mismatched_unobserved_cons_proof_falls_back_to_record() {
    let mut heap = TaggedHeap::new();
    set_tagged_heap(&mut heap);
    let cons_a = heap.alloc_cons(TaggedValue::fixnum(1), TaggedValue::NIL);
    let cons_b = heap.alloc_cons(TaggedValue::fixnum(2), TaggedValue::NIL);

    // Observe `cons_b` inside a collection-reads capture so any write to `cons_b`
    // MUST invalidate the certificate; `cons_a` stays unobserved.
    let (_, cert) = capture(|| cons_b.cons_car());
    let cert = cert.expect("capture on cons_b is coherent");
    assert!(cert.unchanged());

    // Mint an `UnobservedConsProof` for `cons_a`, then attempt to pass it to
    // `store_cons_slot` targeting `cons_b`. C2 release check MUST reject the
    // mismatch and fall back to `record_projected_write_in_store` for `cons_b`.
    with_store_state(|store| {
        let proof_for_a = classify_compiled_unobserved_cons(store, cons_a)
            .expect("cons_a is unobserved and yields a proof");
        store_cons_slot(
            store,
            cons_b,
            ConsSlot::Car,
            TaggedValue::fixnum(99),
            ConsJournalPolicy::CompiledUnobserved(proof_for_a),
        )
        .expect("store on cons_b succeeds");
    });
    assert_eq!(cons_b.cons_car(), TaggedValue::fixnum(99));
    assert!(
        !cert.unchanged(),
        "M-1/C2: mismatched proof for cons_a MUST NOT skip journaling observed cons_b"
    );
    unsafe { clear_tagged_heap_if_installed(&heap) };
}

#[test]
fn m1_cross_world_unengaged_heap_succeeds_while_peer_heap_engaged() {
    use std::sync::{Arc, Barrier};

    let engaged = Arc::new(Barrier::new(2));
    let done = Arc::new(Barrier::new(2));
    let e2 = Arc::clone(&engaged);
    let d2 = Arc::clone(&done);

    let peer = std::thread::spawn(move || {
        let mut heap_b = TaggedHeap::new();
        set_tagged_heap(&mut heap_b);
        let cell_b = heap_b.alloc_cons(TaggedValue::fixnum(10), TaggedValue::NIL);
        e2.wait();
        assert!(!heap_b.is_itu_cons_engaged());
        // Heap A is engaged in this process (`ENGAGED_ITU_HEAPS > 0`), while
        // Heap B is NOT engaged; writing Heap B's own cons must succeed cleanly.
        with_store_state(|store| {
            store_cons_slot(
                store,
                cell_b,
                ConsSlot::Car,
                TaggedValue::fixnum(42),
                ConsJournalPolicy::Record,
            )
            .expect("unengaged Heap B writes its own cons");
        });
        assert_eq!(cell_b.cons_car(), TaggedValue::fixnum(42));
        d2.wait();
        unsafe { clear_tagged_heap_if_installed(&heap_b) };
    });

    let sink_state = RecordingSinkState::new();
    let mut heap_a = TaggedHeap::new();
    let sink = sink_state.make_sink(&heap_a);
    assert_eq!(
        unsafe { heap_a.install_cons_write_sink(sink) },
        Ok(HookInstallStatus::Installed)
    );
    set_tagged_heap(&mut heap_a);
    let _cell_a = heap_a.alloc_cons(TaggedValue::fixnum(1), TaggedValue::NIL);
    unsafe { heap_a.set_itu_cons_engaged(true) }.expect("engage Heap A");
    engaged.wait();

    done.wait();
    assert_eq!(
        sink_state.prepared.load(Ordering::Acquire),
        0,
        "unengaged Heap B store must never notify Heap A's sink"
    );
    peer.join().expect("Heap B thread succeeded");
    unsafe { heap_a.set_itu_cons_engaged(false) }.expect("disengage Heap A");
    unsafe { clear_tagged_heap_if_installed(&heap_a) };
    drop(heap_a);
    drop(sink_state);
}

#[test]
#[cfg(unix)]
fn m1_c3_death_test_unengaged_heap_writing_engaged_peer_cons_aborts_sigabrt() {
    if std::env::var(DEATH_ENV).as_deref() == Ok("cross_world_unengaged_foreign") {
        use std::sync::mpsc;

        // Thread A owns and engages Heap A (`ENGAGED_ITU_HEAPS == 1`) and sends
        // one of Heap A's cons words to Thread B, keeping Heap A alive.
        let (tx_bits, rx_bits) = mpsc::channel::<usize>();
        let (_tx_hold, rx_hold) = mpsc::channel::<()>();
        std::thread::spawn(move || {
            let sink_state = RecordingSinkState::new();
            let mut heap_a = TaggedHeap::new();
            let sink = sink_state.make_sink(&heap_a);
            assert_eq!(
                unsafe { heap_a.install_cons_write_sink(sink) },
                Ok(HookInstallStatus::Installed)
            );
            set_tagged_heap(&mut heap_a);
            let cell_a = heap_a.alloc_cons(TaggedValue::fixnum(1), TaggedValue::NIL);
            unsafe { heap_a.set_itu_cons_engaged(true) }.expect("engage Heap A");
            tx_bits.send(cell_a.bits()).expect("send cell_a bits");
            let _ = rx_hold.recv();
        });

        let foreign_bits = rx_bits.recv().expect("receive cell_a bits");
        let foreign_cons = unsafe { TaggedValue::from_bits(foreign_bits) };

        // Thread B has Heap B installed and NOT engaged (`is_itu_cons_engaged() == false`),
        // yet ENGAGED_ITU_HEAPS > 0 forces affinity verification and SIGABRT on ForeignHeap.
        let mut heap_b = TaggedHeap::new();
        set_tagged_heap(&mut heap_b);
        assert!(!heap_b.is_itu_cons_engaged());
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            with_store_state(|store| {
                let _ = store_cons_slot(
                    store,
                    foreign_cons,
                    ConsSlot::Car,
                    TaggedValue::T,
                    ConsJournalPolicy::Record,
                );
            });
        }));
        std::process::exit(42);
    }

    assert_child_aborted_sigabrt(
        "tagged::cons_cell::permit_and_seal_test::m1_c3_death_test_unengaged_heap_writing_engaged_peer_cons_aborts_sigabrt",
        "cross_world_unengaged_foreign",
        "foreign-heap cons store",
    );
}
