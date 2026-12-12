//! G6 always-on QSBR/epoch reclamation integration & F6 deadlock rows
//! (`PVM-ARCHITECTURE.md` r7 §5.5, §3.5, §5.4 items 3/5/6).

use crate::emacs_core::eval::parallel_entry::world_seat::ParkedWorldSeat;
use crate::emacs_core::eval::{Context, F6ParkFaultModeForTest, ThreadingMode};
use crate::emacs_core::print::print_value;
use neovm_value::quit::{
    ASYNC_ATTENTION, AsyncSource, any_quit_request_raised, leaf_quit_attention_bits,
};
use neovm_value::tagged::gc::{
    BackingTraceKind, EPOCH_INACTIVE, ParticipantRole, QsbrRetireOutcome, QsbrSafepointScope,
    RetiredBlockHeader, TraceLease,
};
use neovm_value::value::Value;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};
use std::thread;
use std::time::{Duration, Instant};

struct IntegrationBacking {
    header: RetiredBlockHeader,
    freed: Arc<AtomicUsize>,
    _payload: [u64; 8],
}

impl IntegrationBacking {
    fn alloc(freed: Arc<AtomicUsize>) -> *mut Self {
        Box::into_raw(Box::new(Self {
            header: RetiredBlockHeader::new(),
            freed,
            _payload: [0xA5A5_5A5A; 8],
        }))
    }

    unsafe fn drop_erased(ptr: *mut u8) {
        // SAFETY: `ptr` came from `IntegrationBacking::alloc`.
        let boxed = unsafe { Box::from_raw(ptr.cast::<Self>()) };
        boxed.freed.fetch_add(1, Ordering::Release);
    }
}

fn green_context() -> Context {
    let mut ctx =
        Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
    ctx.setup_thread_locals();
    ctx.start_green_threads()
        .expect("start Green threads on Main");
    ctx
}

fn eval_printed(ctx: &mut Context, src: &str) -> String {
    let val = ctx
        .eval_str(src)
        .unwrap_or_else(|err| panic!("eval failed for `{src}`: {err:?}"));
    print_value(&val).into_lisp_text()
}

/// R1a / F5: Main registers its `ReclaimParticipant` from G6 at `Context`
/// creation (before any parallel era or Step 10), starts pinned active, takes
/// the N=0 inline-free fast path, and `AsyncSource::EpochAdvance` never trips
/// `any_quit_request_raised()` or `leaf_quit_attention()`.
#[test]
fn main_registers_reclaim_participant_from_context_creation_before_era() {
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    let reg = Arc::clone(ctx.tagged_heap.reclaim_registry());
    assert_eq!(
        reg.registered_count(),
        1,
        "solo Main Context must register exactly 1 ReclaimParticipant from G6"
    );
    assert_eq!(ctx.reclaim_participant().role(), ParticipantRole::Main);
    assert!(
        !ctx.reclaim_participant().is_inactive(),
        "running Main Context must start pinned"
    );
    assert!(ctx.reclaim_participant().pinned_epoch() >= 1);

    // Solo Main COW retire takes the N=0 inline-free fast path.
    let freed = Arc::new(AtomicUsize::new(0));
    let b0 = IntegrationBacking::alloc(Arc::clone(&freed));
    let outcome = {
        let mut res = ctx.reclaim_participant_mut().try_reserve_retire(1).unwrap();
        // SAFETY: `b0` is exclusively owned and detached.
        unsafe {
            res.finish_publish_retire(
                Some(&(*b0).header),
                b0.cast::<u8>(),
                IntegrationBacking::drop_erased,
                64,
                BackingTraceKind::ByteOnly,
                TraceLease::None,
                true,
            )
        }
    };
    assert_eq!(outcome, QsbrRetireOutcome::FreedInline);
    assert_eq!(freed.load(Ordering::Acquire), 1);

    // `AsyncSource::EpochAdvance` must never trip quit-only or leaf-quit masks.
    ASYNC_ATTENTION.raise(AsyncSource::EpochAdvance);
    assert!(!any_quit_request_raised());
    assert_eq!(leaf_quit_attention_bits(), 0);
    ctx.service_reclaim_epoch_advance();
    assert!(!ASYNC_ATTENTION.is_raised(AsyncSource::EpochAdvance));
}

/// R1f: Raising `POLL_EPOCH_ADVANCE` (`AsyncSource::EpochAdvance`) against a
/// running Main thread causes Main's normal Lisp safepoint (`maybe_quit`) to
/// refresh Main's pinned epoch without quitting, unblocking a concurrent
/// writer's backpressure wait.
#[test]
fn main_poll_epoch_advance_refreshes_pinned_epoch_during_lisp_loop() {
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    let reg = Arc::clone(ctx.tagged_heap.reclaim_registry());
    reg.set_high_water_bytes_for_test(256);

    let start_epoch = ctx.reclaim_participant().pinned_epoch();
    let freed = Arc::new(AtomicUsize::new(0));
    let reg_w = Arc::clone(&reg);
    let freed_w = Arc::clone(&freed);
    let ready = Arc::new(Barrier::new(2));
    let ready_w = Arc::clone(&ready);

    // Background writer retires > high_water_bytes, nudges Main via
    // `AsyncSource::EpochAdvance`, and waits in backpressure until Main's
    // safepoint refreshes Main's epoch.
    let writer = thread::spawn(move || {
        let mut part = reg_w.register_with_sink(ParticipantRole::Owner, None);
        let mut sp = unsafe { QsbrSafepointScope::assume_no_live_backing_ptrs() };
        part.enter_pin();
        ready_w.wait();
        for _ in 0..16 {
            let b = IntegrationBacking::alloc(Arc::clone(&freed_w));
            let mut res = part.try_reserve_retire(1).unwrap();
            // SAFETY: `b` is detached and exclusively owned.
            unsafe {
                let _ = res.finish_publish_retire(
                    Some(&(*b).header),
                    b.cast::<u8>(),
                    IntegrationBacking::drop_erased,
                    64,
                    BackingTraceKind::ByteOnly,
                    TraceLease::None,
                    true,
                );
            }
        }
        assert!(part.retire_bag().exceeds_high_water(256));
        let drained =
            part.backpressure_wait_outside_locks(&mut sp, Some(Duration::from_secs(5)), || false);
        assert!(
            drained,
            "Main's maybe_quit safepoint must honor AsyncSource::EpochAdvance and unblock backpressure"
        );
        part.exit_pin();
    });

    ready.wait();
    // Run a real Lisp loop on Main so `maybe_quit` polls `ASYNC_ATTENTION`
    // while the background writer nudges `AsyncSource::EpochAdvance`.
    let out = eval_printed(
        &mut ctx,
        "(let ((i 0) (acc 0)) (while (< i 40000) (setq acc (+ acc (% i 7))) (setq i (1+ i))) acc)",
    );
    assert_eq!(out, "119995");

    writer.join().unwrap();
    assert!(
        ctx.reclaim_participant().pinned_epoch() > start_epoch,
        "Main's pinned epoch must advance on AsyncSource::EpochAdvance"
    );
    // Final drain after writer unregisters.
    let mut sp = unsafe { QsbrSafepointScope::assume_no_live_backing_ptrs() };
    ctx.reclaim_participant_mut()
        .try_advance_and_reclaim_at_safepoint(&mut sp);
    assert_eq!(freed.load(Ordering::Acquire), 16);
}

/// R1f (owner): Raising `MutatorEntry::POLL_EPOCH_ADVANCE` on a running
/// parallel owner causes its bytecode back-edge poll (`OwnerPollWords::pending`
/// -> `Mutator::poll`) to refresh its pinned epoch without stopping or
/// escaping to a WS ticket.
#[test]
fn owner_poll_epoch_advance_refreshes_pinned_epoch_without_stopping() {
    let mut ctx = green_context();
    let reg = Arc::clone(ctx.tagged_heap.reclaim_registry());
    reg.set_high_water_bytes_for_test(256);

    // Self-contained 0-arg byte-compiled owner-local loop (ZERO `Op::Call`,
    // ZERO WS escape from instruction 0 through `Return`):
    // (lambda () (let ((acc 0) (i 0)) (while (< i 2048000) (setq acc (+ acc (% i 256))) (setq i (1+ i))) acc))
    eval_printed(
        &mut ctx,
        r#"(progn
          (fset 'g6-bc (lambda (arglist bytes consts depth)
                         (make-byte-code arglist (apply #'unibyte-string bytes) consts depth)))
          (fset 'g6-thunk (g6-bc 0 '(192 137 137 194 87 131 19 0 1 1 193 166 92 178 2 84 130 2 0 1 135) [0 256 2048000] 6)))"#,
    );
    ctx.ensure_live_parallel_era().unwrap();

    // Spawn a parallel owner running a long pure-compute loop and keep Main
    // running a background writer thread that retires blocks & nudges the
    // owner via `POLL_EPOCH_ADVANCE` while Main joins!
    let runs_before = super::owner_local::serial_owner_runs_for_test();
    let freed = Arc::new(AtomicUsize::new(0));
    let reg_w = Arc::clone(&reg);
    let freed_w = Arc::clone(&freed);
    let writer_ready = Arc::new(std::sync::Barrier::new(2));
    let writer_ready_w = Arc::clone(&writer_ready);
    let owner_started = Arc::new(AtomicBool::new(false));
    let owner_started_w = Arc::clone(&owner_started);
    let writer_drained = Arc::new(AtomicBool::new(false));
    let writer_drained_w = Arc::clone(&writer_drained);
    let drained_while_owner_alive = Arc::new(AtomicBool::new(false));
    let drained_while_owner_alive_w = Arc::clone(&drained_while_owner_alive);

    let writer = thread::spawn(move || {
        let has_pinned_owner = || {
            reg_w
                .participant_epochs_snapshot()
                .iter()
                .any(|(role, epoch)| *role == ParticipantRole::Owner && *epoch != 0)
        };
        let owner_in_local_vm =
            || super::owner_local::serial_owner_runs_for_test() > runs_before && has_pinned_owner();
        // Signal Main before the parallel thread spawns so OS thread-creation
        // latency cannot let `(g6-loop ...)` finish before we begin polling.
        writer_ready_w.wait();
        // Wait until the parallel `ParticipantRole::Owner` has left its
        // initial WS ticket, completed `enter_running()`, entered owner-local
        // `Vm::for_owner`, and pinned a non-zero epoch (`epoch != 0`).
        let deadline = Instant::now() + Duration::from_secs(5);
        while !owner_in_local_vm() && Instant::now() < deadline {
            thread::yield_now();
        }
        owner_started_w.store(owner_in_local_vm(), Ordering::Release);
        // Register the test writer as `ExportReader` so ONLY the parallel Lisp
        // thread carries `ParticipantRole::Owner`.
        let mut part = reg_w.register_with_sink(ParticipantRole::ExportReader, None);
        let mut sp = unsafe { QsbrSafepointScope::assume_no_live_backing_ptrs() };
        part.enter_pin();
        for _ in 0..24 {
            let b = IntegrationBacking::alloc(Arc::clone(&freed_w));
            let mut res = part.try_reserve_retire(1).unwrap();
            // SAFETY: `b` is detached and exclusively owned.
            unsafe {
                let _ = res.finish_publish_retire(
                    Some(&(*b).header),
                    b.cast::<u8>(),
                    IntegrationBacking::drop_erased,
                    64,
                    BackingTraceKind::ByteOnly,
                    TraceLease::None,
                    true,
                );
            }
        }
        let drained =
            part.backpressure_wait_outside_locks(&mut sp, Some(Duration::from_secs(5)), || false);
        let owner_pinned_at_drain = drained && has_pinned_owner() && reg_w.registered_count() >= 3;
        drained_while_owner_alive_w.store(owner_pinned_at_drain, Ordering::Release);
        writer_drained_w.store(drained, Ordering::Release);
        part.exit_pin();
    });

    writer_ready.wait();
    let res = eval_printed(
        &mut ctx,
        r#"(let ((th (neomacs-make-parallel-thread (symbol-function 'g6-thunk) "g6-owner-poll")))
             (list (thread-join th) (neomacs-thread-parallel-p th)))"#,
    );
    assert_eq!(res, "(261120000 t)");
    // Main is pinned outside `thread-join`; suspend Main's pin while joining
    // the test-only `writer` thread so a broken owner-refresh path fails fast
    // on the positive witnesses below rather than stalling Main for 5s.
    ctx.with_reclaim_suspended_for_os_wait("qsbr_test_writer_join", |_| {
        writer.join().unwrap();
    });
    assert!(
        owner_started.load(Ordering::Acquire),
        "writer must observe a pinned ParticipantRole::Owner inside owner-local VM before retiring"
    );
    assert!(
        writer_drained.load(Ordering::Acquire),
        "running parallel owner must refresh its pinned epoch on MutatorEntry::POLL_EPOCH_ADVANCE and unblock backpressure"
    );
    assert!(
        drained_while_owner_alive.load(Ordering::Acquire),
        "backpressure must drain while the parallel ParticipantRole::Owner is still pinned alive (not only after owner exit)"
    );
    assert!(
        reg.owner_safepoint_refreshes_for_test() > 0,
        "parallel ParticipantRole::Owner must service POLL_EPOCH_ADVANCE via refresh_epoch_at_safepoint (got {})",
        reg.owner_safepoint_refreshes_for_test()
    );
    let mut sp = unsafe { QsbrSafepointScope::assume_no_live_backing_ptrs() };
    ctx.reclaim_participant_mut()
        .try_advance_and_reclaim_at_safepoint(&mut sp);
    assert_eq!(freed.load(Ordering::Acquire), 24);
}

/// F6 Row 1 (positive + negative control): Main parked in real `(thread-join ...)`
/// (`green_park_impl`) MUST transition to `EPOCH_INACTIVE (0)` so an owner
/// hitting COW `RetireBag` backpressure completes without deadlock and with
/// bounded retained bytes.
///
/// Negative control (`SkipSuspendForDeadlockProbe`): keeping Main pinned across
/// `green_park_impl` deterministically stalls the owner's backpressure wait for
/// its full watchdog budget.
#[test]
fn f6_main_thread_join_vs_owner_cow_backpressure_and_negative_control() {
    use crate::emacs_core::eval::host_input::HostInputReceiver;
    use crate::emacs_core::eval::keyboard::{InputEvent, KeyEvent};
    use crate::emacs_core::subr::{NativeFn, SubrArity, SubrSpec};

    fn await_host_input(ctx: &mut Context, _args: Vec<Value>) -> neovm_value::error::EvalResult {
        loop {
            if ctx.wait_for_next_host_input_event(Duration::from_secs(5), true)? {
                return Ok(Value::symbol("joined"));
            }
        }
    }

    struct WakeOnDrop(crossbeam_channel::Sender<InputEvent>);
    impl Drop for WakeOnDrop {
        fn drop(&mut self) {
            let _ = self.0.send(InputEvent::key_press(KeyEvent::char('q')));
        }
    }

    // 1. Positive row: Main transitions to EPOCH_INACTIVE inside `thread-join`
    // (`green_park_impl`), so the concurrent COW writer completes promptly
    // with bounded `RetireBag` bytes. The joined child blocks in
    // `wait_for_next_host_input_event` until `cow_writer` explicitly releases
    // it after draining backpressure (deterministic owner-releases-Main;
    // zero wall-clock sleep).
    {
        let mut ctx =
            Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
        ctx.register_subr(SubrSpec::new(
            "f6-test-await-host-input",
            NativeFn::ContextVec(await_host_input),
            SubrArity::new(0, Some(0)),
        ));
        ctx.setup_thread_locals();
        ctx.start_green_threads()
            .expect("start Green threads on Main");
        let (tx, rx) = crossbeam_channel::unbounded();
        ctx.attach_input_receiver(HostInputReceiver::from_receiver(rx));
        let reg = Arc::clone(ctx.tagged_heap.reclaim_registry());
        reg.set_high_water_bytes_for_test(256);

        let freed = Arc::new(AtomicUsize::new(0));
        let done_cow = Arc::new(AtomicBool::new(false));
        let done_cow_t = Arc::clone(&done_cow);
        let reg_w = Arc::clone(&reg);
        let freed_w = Arc::clone(&freed);

        let cow_writer = thread::spawn(move || {
            let _wake = WakeOnDrop(tx);
            // Wait until Main parks in `thread-join` (`EPOCH_INACTIVE`).
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                if reg_w
                    .participant_epochs_snapshot()
                    .iter()
                    .any(|(role, ep)| *role == ParticipantRole::Main && *ep == EPOCH_INACTIVE)
                {
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "HangCap exceeded waiting for Main to enter EPOCH_INACTIVE in thread-join"
                );
                thread::yield_now();
            }
            let mut part = reg_w.register_with_sink(ParticipantRole::Owner, None);
            let mut sp = unsafe { QsbrSafepointScope::assume_no_live_backing_ptrs() };
            part.enter_pin();
            let mut peak_bytes = 0usize;
            for _ in 0..80 {
                let b = IntegrationBacking::alloc(Arc::clone(&freed_w));
                {
                    let mut res = part.try_reserve_retire(1).unwrap();
                    // SAFETY: `b` is detached and exclusively owned.
                    unsafe {
                        let _ = res.finish_publish_retire(
                            Some(&(*b).header),
                            b.cast::<u8>(),
                            IntegrationBacking::drop_erased,
                            64,
                            BackingTraceKind::ByteOnly,
                            TraceLease::None,
                            true,
                        );
                    }
                }
                peak_bytes = peak_bytes.max(part.retire_bag().retained_bytes());
                if part.retire_bag().exceeds_high_water(256) {
                    assert!(
                        part.backpressure_wait_outside_locks(
                            &mut sp,
                            Some(Duration::from_secs(5)),
                            || false,
                        ),
                        "F6 positive row: owner COW backpressure must NOT deadlock while Main is parked in thread-join"
                    );
                }
            }
            assert!(
                peak_bytes <= 512,
                "RetireBag retained bytes must stay bounded near high_water_bytes (peak={peak_bytes})"
            );
            part.exit_pin();
            done_cow_t.store(true, Ordering::Release);
            // `_wake` drops here and delivers the key event that unblocks the
            // child thread, ending Main's `thread-join`.
        });

        let out = eval_printed(
            &mut ctx,
            "(let ((th (make-thread (lambda () (f6-test-await-host-input))))) (thread-join th))",
        );
        assert_eq!(out, "joined");
        cow_writer.join().unwrap();
        assert!(done_cow.load(Ordering::Acquire));
        let mut sp = unsafe { QsbrSafepointScope::assume_no_live_backing_ptrs() };
        ctx.reclaim_participant_mut()
            .try_advance_and_reclaim_at_safepoint(&mut sp);
        assert_eq!(freed.load(Ordering::Acquire), 80);
    }

    // 2. Negative control (deterministic stall): omitting Main's EPOCH_INACTIVE
    // transition across `green_park_impl` deterministically stalls the writer's
    // backpressure wait for the full timeout budget while Main is parked in
    // `thread-join`.
    {
        let mut ctx =
            Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
        ctx.register_subr(SubrSpec::new(
            "f6-test-await-host-input",
            NativeFn::ContextVec(await_host_input),
            SubrArity::new(0, Some(0)),
        ));
        ctx.setup_thread_locals();
        ctx.start_green_threads()
            .expect("start Green threads on Main");
        let (tx, rx) = crossbeam_channel::unbounded();
        ctx.attach_input_receiver(HostInputReceiver::from_receiver(rx));
        let reg = Arc::clone(ctx.tagged_heap.reclaim_registry());
        reg.set_high_water_bytes_for_test(256);

        let freed = Arc::new(AtomicUsize::new(0));
        let stalled = Arc::new(AtomicBool::new(false));
        let stalled_w = Arc::clone(&stalled);
        let reg_w = Arc::clone(&reg);
        let freed_w = Arc::clone(&freed);

        let skip_before = reg.f6_fault_skip_count_for_test();
        ctx.set_f6_park_fault_mode_for_test(F6ParkFaultModeForTest::SkipSuspendForDeadlockProbe);
        let cow_writer = thread::spawn(move || {
            let _wake = WakeOnDrop(tx);
            // Condition-poll until Main reaches `green_park_impl` and skips
            // its suspend transition under `SkipSuspendForDeadlockProbe`
            // (zero fixed sleep; fails immediately if HangCap expires).
            let deadline = Instant::now() + Duration::from_secs(5);
            while reg_w.f6_fault_skip_count_for_test() == skip_before {
                assert!(
                    Instant::now() < deadline,
                    "HangCap exceeded waiting for Main to reach faulted thread-join park"
                );
                thread::yield_now();
            }
            let mut part = reg_w.register_with_sink(ParticipantRole::Owner, None);
            let mut sp = unsafe { QsbrSafepointScope::assume_no_live_backing_ptrs() };
            part.enter_pin();
            for _ in 0..16 {
                let b = IntegrationBacking::alloc(Arc::clone(&freed_w));
                let mut res = part.try_reserve_retire(1).unwrap();
                // SAFETY: `b` is detached and exclusively owned.
                unsafe {
                    let _ = res.finish_publish_retire(
                        Some(&(*b).header),
                        b.cast::<u8>(),
                        IntegrationBacking::drop_erased,
                        64,
                        BackingTraceKind::ByteOnly,
                        TraceLease::None,
                        true,
                    );
                }
            }
            let drained = part.backpressure_wait_outside_locks(
                &mut sp,
                Some(Duration::from_millis(40)),
                || false,
            );
            stalled_w.store(!drained, Ordering::Release);
            part.exit_pin();
        });

        let out = eval_printed(
            &mut ctx,
            "(let ((th (make-thread (lambda () (f6-test-await-host-input))))) (thread-join th))",
        );
        assert_eq!(out, "joined");
        cow_writer.join().unwrap();
        assert!(
            stalled.load(Ordering::Acquire),
            "F6 negative control: keeping Main pinned across thread-join must deterministically stall backpressure"
        );
        ctx.set_f6_park_fault_mode_for_test(F6ParkFaultModeForTest::Normal);
        let mut sp = unsafe { QsbrSafepointScope::assume_no_live_backing_ptrs() };
        ctx.reclaim_participant_mut()
            .try_advance_and_reclaim_at_safepoint(&mut sp);
        assert_eq!(freed.load(Ordering::Acquire), 16);
    }
}

/// F6 Row 1 assert negative control: omitting Main's `EPOCH_INACTIVE`
/// transition in `green_park_impl` panics immediately on the central F6
/// `assert!` in both debug and release builds.
#[test]
#[should_panic(expected = "F6 invariant violated at green_park_impl")]
fn f6_main_thread_join_debug_assert_catches_pinned_park() {
    // Wrap in `ManuallyDrop` so unwinding out of `green_park_impl` after
    // `seat.receiver.take()` does not run `Context::drop` -> `green_teardown()`
    // (which aborts when `seat.receiver` is `None`).
    let mut ctx = std::mem::ManuallyDrop::new(green_context());
    eval_printed(&mut ctx, "(setq g6-f6-th (make-thread (lambda () 'ok)))");
    ctx.set_f6_park_fault_mode_for_test(F6ParkFaultModeForTest::SkipSuspendAssert);
    let _ = eval_printed(&mut ctx, "(thread-join g6-f6-th)");
}

/// F6 Row 2 (positive + negative control): Owner COW backpressure inside a
/// pre-8c WS arm while Main is stopped (`ParkedWorldSeat::park_seated` stop
/// acknowledgement).
///
/// Positive row: Main transitions to `EPOCH_INACTIVE (0)` when parking its
/// `WorldSeat` for the pre-8c WS ticket stop, so the owner running the WS arm
/// completes > `HIGH_WATER_BYTES` COW retires with bounded RSS and zero
/// deadlock.
/// Negative control: keeping Main pinned across `ParkedWorldSeat::park_seated`
/// deterministically stalls the owner's backpressure wait!
#[test]
fn f6_owner_cow_backpressure_inside_ws_arm_while_main_stopped_and_negative_control() {
    // 1. Positive row.
    {
        let mut main = green_context();
        let reg = Arc::clone(main.tagged_heap.reclaim_registry());
        reg.set_high_water_bytes_for_test(256);

        // SAFETY: `main` is a seated Green Context and remains dormant until
        // `retire_parked_for_teardown_for_test` below.
        let parked_seat = unsafe { ParkedWorldSeat::park_seated(&mut main) }
            .expect("park Main's WorldSeat for pre-8c WS ticket stop");
        assert!(
            main.reclaim_participant().is_inactive(),
            "F6 invariant: Main must be EPOCH_INACTIVE (0) across pre-8c WS ticket stop"
        );

        let freed = Arc::new(AtomicUsize::new(0));
        let mut ws_owner = reg.register_with_sink(ParticipantRole::Owner, None);
        let mut sp = unsafe { QsbrSafepointScope::assume_no_live_backing_ptrs() };
        ws_owner.enter_pin();
        for _ in 0..80 {
            let b = IntegrationBacking::alloc(Arc::clone(&freed));
            {
                let mut res = ws_owner.try_reserve_retire(1).unwrap();
                // SAFETY: `b` is detached and exclusively owned.
                unsafe {
                    let _ = res.finish_publish_retire(
                        Some(&(*b).header),
                        b.cast::<u8>(),
                        IntegrationBacking::drop_erased,
                        64,
                        BackingTraceKind::ByteOnly,
                        TraceLease::None,
                        true,
                    );
                }
            }
            if ws_owner.retire_bag().exceeds_high_water(256) {
                assert!(
                    ws_owner.backpressure_wait_outside_locks(
                        &mut sp,
                        Some(Duration::from_secs(5)),
                        || false
                    ),
                    "F6 Row 2 positive: WS-arm owner must reclaim while Main is stopped in EPOCH_INACTIVE"
                );
            }
        }
        ws_owner.exit_pin();
        drop(ws_owner);
        let _ = reg.try_advance_and_reclaim_orphans();
        assert_eq!(freed.load(Ordering::Acquire), 80);

        // SAFETY: test teardown for dormant parked seat.
        unsafe { parked_seat.retire_parked_for_teardown_for_test(&mut main) };
    }

    // 2. Negative control: Main stays pinned across pre-8c WS ticket stop ->
    // WS-arm owner deterministically stalls for the full timeout budget.
    {
        let mut main = green_context();
        let reg = Arc::clone(main.tagged_heap.reclaim_registry());
        reg.set_high_water_bytes_for_test(256);

        main.set_f6_park_fault_mode_for_test(F6ParkFaultModeForTest::SkipSuspendForDeadlockProbe);
        // SAFETY: `main` stays dormant until teardown below.
        let parked_seat = unsafe { ParkedWorldSeat::park_seated(&mut main) }
            .expect("park Main's WorldSeat under negative-control fault");
        assert!(
            !main.reclaim_participant().is_inactive(),
            "negative control expects Main to remain pinned"
        );

        let freed = Arc::new(AtomicUsize::new(0));
        let mut ws_owner = reg.register_with_sink(ParticipantRole::Owner, None);
        let mut sp = unsafe { QsbrSafepointScope::assume_no_live_backing_ptrs() };
        ws_owner.enter_pin();
        for _ in 0..16 {
            let b = IntegrationBacking::alloc(Arc::clone(&freed));
            let mut res = ws_owner.try_reserve_retire(1).unwrap();
            // SAFETY: `b` is detached and exclusively owned.
            unsafe {
                let _ = res.finish_publish_retire(
                    Some(&(*b).header),
                    b.cast::<u8>(),
                    IntegrationBacking::drop_erased,
                    64,
                    BackingTraceKind::ByteOnly,
                    TraceLease::None,
                    true,
                );
            }
        }
        let drained = ws_owner.backpressure_wait_outside_locks(
            &mut sp,
            Some(Duration::from_millis(30)),
            || false,
        );
        assert!(
            !drained,
            "F6 Row 2 negative control: keeping Main pinned across pre-8c WS ticket stop must stall backpressure"
        );
        assert_eq!(freed.load(Ordering::Acquire), 0);
        ws_owner.exit_pin();
        drop(ws_owner);
        main.set_f6_park_fault_mode_for_test(F6ParkFaultModeForTest::Normal);
        // SAFETY: teardown dormant parked seat.
        unsafe { parked_seat.retire_parked_for_teardown_for_test(&mut main) };
        let _ = main.reclaim_participant_mut().suspend_for_park();
        let _ = reg.try_advance_and_reclaim_orphans();
        assert_eq!(freed.load(Ordering::Acquire), 16);
    }
}

/// F6 Row 2 assert negative control: omitting Main's `EPOCH_INACTIVE`
/// transition in `ParkedWorldSeat::park_seated_inner` panics immediately on
/// the central F6 `assert!` in both debug and release builds.
#[test]
#[should_panic(expected = "F6 invariant violated at ParkedWorldSeat::park_seated_inner")]
fn f6_ws_ticket_stop_debug_assert_catches_pinned_park() {
    // Wrap in `ManuallyDrop` so unwinding after the intentional fault-injected
    // panic does not run `Context::drop` -> `green_teardown::carrier_drain`
    // while `SkipSuspendAssert` is still armed on `main`.
    let mut main = std::mem::ManuallyDrop::new(green_context());
    main.set_f6_park_fault_mode_for_test(F6ParkFaultModeForTest::SkipSuspendAssert);
    // SAFETY: triggers the F6 assert before returning.
    let _ = unsafe { ParkedWorldSeat::park_seated(&mut main) };
}

/// §5.4 item 3/5/6 + §3.5: Real `TaggedHeap` concurrent mark drains a queued
/// `RetireTraceDescriptor` and discharges its trace lease at final remark,
/// while an active `ExportEpochPin` continues protecting its retired backing
/// across final remark until the export pin is dropped.
#[test]
fn real_tagged_heap_concurrent_mark_discharges_trace_descriptor_and_respects_export_pin() {
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    let reg = Arc::clone(ctx.tagged_heap.reclaim_registry());

    // Bootstrap STW GC first, then allocate a Lisp cons reachable through the
    // queued `RetireTraceDescriptor`.
    ctx.gc_collect_exact();
    let secret = ctx.eval_str("(cons 'g6-traced 777)").unwrap();
    let backing_vals = Box::into_raw(Box::new([secret]));
    let freed_trace = Arc::new(AtomicUsize::new(0));
    let freed_export = Arc::new(AtomicUsize::new(0));

    struct TracePair {
        vals: *mut [Value; 1],
        freed: Arc<AtomicUsize>,
    }
    let trace_box = Box::into_raw(Box::new(TracePair {
        vals: backing_vals,
        freed: Arc::clone(&freed_trace),
    }));
    unsafe fn trace_one(ptr: *const u8, _len: usize, visit: &mut dyn FnMut(Value)) {
        // SAFETY: `ptr` points to a live `TracePair` protected by its `TraceLease`.
        let pair = unsafe { &*ptr.cast::<TracePair>() };
        // SAFETY: `pair.vals` is alive until `drop_one` runs after discharge.
        let v = unsafe { (*pair.vals)[0] };
        visit(v);
    }
    unsafe fn drop_one(ptr: *mut u8) {
        // SAFETY: `ptr` came from `Box::into_raw(Box::new(TracePair { .. }))`.
        let pair = unsafe { Box::from_raw(ptr.cast::<TracePair>()) };
        unsafe { drop(Box::from_raw(pair.vals)) };
        pair.freed.fetch_add(1, Ordering::Release);
    }

    let export_pin = reg.acquire_export_pin();

    let cycle = reg.begin_concurrent_mark();
    // SAFETY: `trace_box` stays alive until `lease` is discharged.
    let lease =
        unsafe { reg.enqueue_trace_descriptor(cycle, trace_box.cast::<u8>(), 1, trace_one) }
            .expect("active concurrent mark must accept descriptor");
    let export_backing = IntegrationBacking::alloc(Arc::clone(&freed_export));
    {
        let mut res = ctx.reclaim_participant_mut().try_reserve_retire(2).unwrap();
        // SAFETY: detached backings.
        unsafe {
            let _ = res.finish_publish_retire(
                None,
                trace_box.cast::<u8>(),
                drop_one,
                64,
                BackingTraceKind::ValueBearing,
                lease,
                true,
            );
            let _ = res.finish_publish_retire(
                Some(&(*export_backing).header),
                export_backing.cast::<u8>(),
                IntegrationBacking::drop_erased,
                64,
                BackingTraceKind::ByteOnly,
                TraceLease::None,
                true,
            );
        }
    }

    // Draining trace descriptors visits `secret`, then final remark finishes
    // `cycle` — yet `export_pin` STILL protects `export_backing` AND `trace_box`
    // (because `export_pin` pins the reader epoch)!
    let mut visited = Vec::new();
    assert_eq!(reg.drain_trace_descriptors(|v| visited.push(v)), 1);
    assert_eq!(visited.len(), 1);
    assert_eq!(
        print_value(&visited[0]).into_lisp_text(),
        "(g6-traced . 777)"
    );

    let mut sp = unsafe { QsbrSafepointScope::assume_no_live_backing_ptrs() };
    reg.finish_concurrent_mark(cycle);
    ctx.reclaim_participant_mut()
        .try_advance_and_reclaim_at_safepoint(&mut sp);
    assert_eq!(
        freed_export.load(Ordering::Acquire),
        0,
        "ExportEpochPin must survive finish_concurrent_mark"
    );
    assert_eq!(
        freed_trace.load(Ordering::Acquire),
        0,
        "ExportEpochPin still pins reader epoch for trace_box"
    );

    // Dropping `export_pin` releases reader grace -> both backings free cleanly.
    drop(export_pin);
    ctx.reclaim_participant_mut()
        .try_advance_and_reclaim_at_safepoint(&mut sp);
    assert_eq!(freed_export.load(Ordering::Acquire), 1);
    assert_eq!(freed_trace.load(Ordering::Acquire), 1);
}

/// Regression test: a `StartingStopped` owner promoted to `Running` must pin
/// Running): an owner registered/activated during an active stop begins in
/// `Mode::StartingStopped` (unpinned). Once the keeper finishes the stop
/// (`finish_debt` promotes it to `Mode::Running`) and the owner wakes from
/// `wait_started()`, its QSBR slot MUST be pinned so a backing `B0` it reads
/// cannot be freed under it when Main retires `B0` and advances epochs twice.
#[test]
fn starting_stopped_owner_promoted_to_running_pins_before_reading_retired_backing() {
    use super::owned_source::era_fixture::{
        activate, close, finish_fixture, keeper_serve, ready, retire,
    };
    use std::sync::atomic::AtomicU64;

    const LIVE_MAGIC: u64 = 0xCAFE_BABE_1234_5678;
    const POISON_MAGIC: u64 = 0xDEAD_BEEF_DEAD_BEEF;

    struct PoisonBacking {
        header: RetiredBlockHeader,
        magic: Arc<AtomicU64>,
    }
    impl PoisonBacking {
        unsafe fn poison_and_drop(ptr: *mut u8) {
            let boxed = unsafe { Box::from_raw(ptr.cast::<Self>()) };
            boxed.magic.store(POISON_MAGIC, Ordering::Release);
        }
    }

    let mut source = ready();
    let private = Value::string("starting-stopped-reclaim");
    source.lexenv = private;
    // Note: `source` is parked on the caller thread (`close(source)` suspends
    // its heap), so suspend `source`'s own Main reclaim pin while the keeper
    // runs the era so only `owner2` holds back `min_pinned`!
    let saved_source_pin = source.suspend_reclaim_for_park();
    let (shell, start) = close(source).prepare_era().unwrap();

    let service = thread::spawn(move || {
        keeper_serve(start, |keeper| {
            let era = keeper.inner_era_for_test();
            let heap_id = era.heap_identity();
            let reclaim = Arc::clone(era.reclaim_registry());
            let permit1 = era.register(911, 1).expect("register owner1");
            let permit2 = era.register(912, 1).expect("register owner2");

            let (o1_ready_tx, o1_ready_rx) = std::sync::mpsc::channel();
            let (o1_done_tx, o1_done_rx) = std::sync::mpsc::channel();
            let (o2_activated_tx, o2_activated_rx) = std::sync::mpsc::channel();
            let (o2_started_tx, o2_started_rx) = std::sync::mpsc::channel();
            let (o2_check_tx, o2_check_rx) = std::sync::mpsc::channel();

            let b0_magic = Arc::new(AtomicU64::new(LIVE_MAGIC));
            let b0_magic_o2 = Arc::clone(&b0_magic);
            let saw_uaf = Arc::new(AtomicBool::new(false));
            let saw_uaf_o2 = Arc::clone(&saw_uaf);

            thread::scope(|scope| {
                let t1 = scope.spawn(move || {
                    let mut o1 = activate(permit1, heap_id, 911);
                    o1.enter_native(&[]).expect("o1 enter_native");
                    let _ = o1_ready_tx.send(());
                    let _ = o1_done_rx.recv_timeout(Duration::from_secs(10));
                    o1.leave_native().expect("o1 leave_native");
                    retire(o1);
                });

                o1_ready_rx.recv_timeout(Duration::from_secs(10)).unwrap();
                // Keeper stops the era (`Phase::Tracing`) with owner1 frozen.
                let mut stopped = era.stop().expect("era.stop()");

                // Owner 2 activates DURING the stop -> `Mode::StartingStopped`.
                let t2 = scope.spawn(move || {
                    let mut o2 = activate(permit2, heap_id, 912);
                    let _ = o2_activated_tx.send(());
                    // Wait until keeper finishes the stop (`finish_debt` -> `Mode::Running`)
                    // and obtain `RunAccess` (which succeeds as soon as the stop ends!).
                    let deadline = Instant::now() + Duration::from_secs(10);
                    loop {
                        match o2.run_access() {
                            Ok(_slice) => {
                                // Owner 2 is now Running and holds a raw reference to B0!
                                assert_eq!(b0_magic_o2.load(Ordering::Acquire), LIVE_MAGIC);
                                let _ = o2_started_tx.send(());
                                let _ = o2_check_rx.recv_timeout(Duration::from_secs(10));
                                if b0_magic_o2.load(Ordering::Acquire) != LIVE_MAGIC {
                                    saw_uaf_o2.store(true, Ordering::Release);
                                }
                                break;
                            }
                            Err(_) => {
                                assert!(
                                    Instant::now() < deadline,
                                    "timed out waiting for o2.run_access()"
                                );
                                thread::yield_now();
                            }
                        }
                    }
                    retire(o2);
                });

                o2_activated_rx
                    .recv_timeout(Duration::from_secs(10))
                    .unwrap();
                // Trace & complete the stop -> `finish_debt` promotes owner2 to `Mode::Running`.
                stopped.trace(|_, _| Ok(())).expect("stopped.trace()");
                let _ = stopped.complete().expect("stopped.complete()");

                // Wait until owner2 entered `RunAccess` (Mode::Running) and loaded B0.
                o2_started_rx.recv_timeout(Duration::from_secs(10)).unwrap();

                // Main/writer publishes B1, retires B0, unpins itself, and advances
                // epochs twice. Only owner2 is Running!
                let mut writer = reclaim.register_with_sink(ParticipantRole::Owner, None);
                let mut sp = unsafe { QsbrSafepointScope::assume_no_live_backing_ptrs() };
                writer.enter_pin();
                let b0 = Box::into_raw(Box::new(PoisonBacking {
                    header: RetiredBlockHeader::new(),
                    magic: Arc::clone(&b0_magic),
                }));
                let outcome = {
                    let mut res = writer.try_reserve_retire(1).unwrap();
                    unsafe {
                        res.finish_publish_retire(
                            Some(&(*b0).header),
                            b0.cast::<u8>(),
                            PoisonBacking::poison_and_drop,
                            std::mem::size_of::<PoisonBacking>(),
                            BackingTraceKind::ByteOnly,
                            TraceLease::None,
                            false,
                        )
                    }
                };
                assert!(matches!(outcome, QsbrRetireOutcome::Deferred { .. }));
                let saved = writer.suspend_for_park();
                let _ = writer.try_advance_and_reclaim_at_safepoint(&mut sp);
                let _ = writer.try_advance_and_reclaim_at_safepoint(&mut sp);
                let _ = reclaim.try_advance_and_reclaim_orphans();
                let _ = reclaim.try_advance_and_reclaim_orphans();

                // Tell owner2 to check B0, and let both threads finish cleanly BEFORE
                // asserting so `thread::scope` never deadlocks on unwind!
                let _ = o2_check_tx.send(());
                t2.join().unwrap();

                let _ = o1_done_tx.send(());
                t1.join().unwrap();

                // Now owner2 retired -> advancing drains B0 cleanly!
                let _ = writer.try_advance_and_reclaim_at_safepoint(&mut sp);
                let _ = writer.try_advance_and_reclaim_at_safepoint(&mut sp);
                writer.resume_from_park(saved);
                drop(writer);
                assert!(
                    !saw_uaf.load(Ordering::Acquire),
                    "UAF: StartingStopped owner promoted to Running ran unpinned and B0 was freed under it!"
                );
                assert_eq!(b0_magic.load(Ordering::Acquire), POISON_MAGIC);
            });
        })
        .map(|(end, ())| end)
        .map_err(|f| f.notice())
    });

    let end = service
        .join()
        .unwrap_or_else(|p| std::panic::resume_unwind(p))
        .expect("era finish");
    let returned = shell.accept_return(end).unwrap();
    let _ = saved_source_pin;
    finish_fixture(returned, private);
}

/// Item 4 regression:
/// 1. A parked Green Baton worker unregisters its QSBR participant while
///    parked so solo Main stays at `registered_count == 1` and takes inline free.
/// 2. A running parallel owner registers ONE participant total across both
///    its `Mutator` and its serial `Context` (never 2!).
/// 3. Per-participant nudge bits prevent one `Context` servicing
///    `AsyncSource::EpochAdvance` from starving another nudged participant.
#[test]
fn item4_single_participant_per_thread_and_parked_baton_keeps_registered_count_one() {
    let mut ctx = green_context();
    let reg = Arc::clone(ctx.tagged_heap.reclaim_registry());
    assert_eq!(reg.registered_count(), 1);

    // 1. Spawn a Green Baton worker that blocks on a mutex Main holds -> worker
    // parks inside `green_park_impl`, which unregisters its QSBR participant so
    // solo Main STILL has `registered_count == 1` and takes inline free!
    eval_printed(
        &mut ctx,
        "(progn
           (setq g6-item4-mx (make-mutex \"g6-item4\"))
           (mutex-lock g6-item4-mx)
           (setq g6-item4-baton (make-thread (lambda ()
                                               (mutex-lock g6-item4-mx)
                                               (mutex-unlock g6-item4-mx)
                                               'baton-done)))
           (thread-yield))",
    );
    assert_eq!(
        reg.registered_count(),
        1,
        "parked Green Baton worker must not inflate registered_count above 1"
    );
    let freed = Arc::new(AtomicUsize::new(0));
    let b0 = IntegrationBacking::alloc(Arc::clone(&freed));
    let outcome = {
        let mut res = ctx.reclaim_participant_mut().try_reserve_retire(1).unwrap();
        unsafe {
            res.finish_publish_retire(
                Some(&(*b0).header),
                b0.cast::<u8>(),
                IntegrationBacking::drop_erased,
                64,
                BackingTraceKind::ByteOnly,
                TraceLease::None,
                true,
            )
        }
    };
    assert_eq!(
        outcome,
        QsbrRetireOutcome::FreedInline,
        "solo Main must still take inline-free while a Baton worker is parked"
    );
    assert_eq!(freed.load(Ordering::Acquire), 1);

    // Unblock and join the Baton worker.
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(progn (mutex-unlock g6-item4-mx) (thread-join g6-item4-baton))"
        ),
        "baton-done"
    );
    assert_eq!(reg.registered_count(), 1);

    // 2. Spawn 1 parallel owner running a loop while Main checks `registered_count`:
    // Main (1) + 1 parallel owner (1) == 2 (NEVER 3!).
    eval_printed(
        &mut ctx,
        r#"(progn
             (fset 'g6-bc4 (lambda (arglist bytes consts depth)
                             (make-byte-code arglist (apply #'unibyte-string bytes) consts depth)))
             (fset 'g6-spin4 (g6-bc4 257 '(192 137 137 3 87 131 19 0 1 1 193 166 92 178 2 84 130 2 0 1 135) [0 256] 6)))"#,
    );
    let reg_obs = Arc::clone(&reg);
    let max_seen = Arc::new(AtomicUsize::new(0));
    let max_seen_bg = Arc::clone(&max_seen);
    let stop_obs = Arc::new(AtomicBool::new(false));
    let stop_obs_bg = Arc::clone(&stop_obs);
    let observer = thread::spawn(move || {
        while !stop_obs_bg.load(Ordering::Acquire) {
            let c = reg_obs.registered_count();
            max_seen_bg.fetch_max(c, Ordering::AcqRel);
            thread::yield_now();
        }
    });
    let res = eval_printed(
        &mut ctx,
        r#"(let ((th (neomacs-make-parallel-thread (lambda () (g6-spin4 300000)) "g6-item4-par")))
             (thread-join th))"#,
    );
    // sum_{i=0..299999} (i % 256) = 1171 * 32640 + (223 * 224 / 2) = 38246416.
    assert_eq!(res, "38246416");
    stop_obs.store(true, Ordering::Release);
    observer.join().unwrap();
    assert!(
        max_seen.load(Ordering::Acquire) <= 2,
        "Main + 1 parallel owner must register at most 2 participants total (saw {})",
        max_seen.load(Ordering::Acquire)
    );
    assert_eq!(reg.registered_count(), 1);

    // 3. Per-participant nudge bit: nudging Main + a second participant raises
    // `AsyncSource::EpochAdvance`; Main servicing its own nudge clears only
    // Main's bit and re-raises `AsyncSource::EpochAdvance` because the peer's
    // nudge bit is still set!
    let mut peer = reg.register_main();
    peer.enter_pin();
    reg.nudge_lagging_participants(u64::MAX);
    assert!(ASYNC_ATTENTION.is_raised(AsyncSource::EpochAdvance));
    ctx.service_reclaim_epoch_advance();
    assert!(
        ASYNC_ATTENTION.is_raised(AsyncSource::EpochAdvance),
        "AsyncSource::EpochAdvance must remain raised while peer participant still has an unserviced nudge"
    );
    let mut sp = unsafe { QsbrSafepointScope::assume_no_live_backing_ptrs() };
    peer.refresh_epoch_at_safepoint(&mut sp);
    let _ = peer.take_nudge();
    ctx.service_reclaim_epoch_advance();
    assert!(!ASYNC_ATTENTION.is_raised(AsyncSource::EpochAdvance));
    drop(peer);
}

/// G6 B.1 regression: real parallel owner fresh-turn (`live_admission.rs`)
/// and mid-turn escape (`owner_local.rs`) reattaches MUST lend & pin the
/// thread's `ReclaimParticipant` BEFORE `reattach_serial_owner` unstows World
/// state, switches buffers, resumes JIT pins, or retires parked
/// `RootBatchLease`s — verified under concurrent backing retirement and epoch
/// advancement.
#[test]
fn b1_parallel_owner_fresh_and_mid_turn_reattach_always_pinned() {
    let mut ctx = green_context();
    let reg = Arc::clone(ctx.tagged_heap.reclaim_registry());
    let freed = Arc::new(AtomicUsize::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let reg_bg = Arc::clone(&reg);
    let freed_bg = Arc::clone(&freed);
    let stop_bg = Arc::clone(&stop);

    // Background writer continuously retires blocks and advances epochs while
    // the parallel owner enters fresh turns and repeatedly escapes owner-local
    // into mid-turn reattach (`owner_local.rs`).
    let advancer = thread::spawn(move || {
        let mut p = reg_bg.register_with_sink(ParticipantRole::Owner, None);
        let mut sp = unsafe { QsbrSafepointScope::assume_no_live_backing_ptrs() };
        let mut retired = 0usize;
        while !stop_bg.load(Ordering::Acquire) {
            p.enter_pin();
            let b = IntegrationBacking::alloc(Arc::clone(&freed_bg));
            if let Ok(mut res) = p.try_reserve_retire(1) {
                // SAFETY: `b` is detached and exclusively owned.
                unsafe {
                    let _ = res.finish_publish_retire(
                        Some(&(*b).header),
                        b.cast::<u8>(),
                        IntegrationBacking::drop_erased,
                        64,
                        BackingTraceKind::ByteOnly,
                        TraceLease::None,
                        false,
                    );
                }
                retired += 1;
            }
            p.exit_pin();
            p.try_advance_and_reclaim_at_safepoint(&mut sp);
            thread::yield_now();
        }
        retired
    });

    // Bytecode loop that runs owner-local compute AND triggers serial escapes
    // (global `setq` / `cons` / `symbol-value`), exercising BOTH
    // `live_admission` fresh-turn reattach and `owner_local` mid-turn reattach.
    eval_printed(
        &mut ctx,
        r#"(progn
             (setq g6-b1-acc 0)
             (fset 'g6-b1-bc (lambda (arglist bytes consts depth)
                               (make-byte-code arglist (apply #'unibyte-string bytes) consts depth)))
             (fset 'g6-b1-spin (g6-b1-bc 257 '(192 137 137 3 87 131 19 0 1 1 193 166 92 178 2 84 130 2 0 1 135) [0 64] 6)))"#,
    );
    let out = eval_printed(
        &mut ctx,
        r#"(let ((th (neomacs-make-parallel-thread
                       (lambda ()
                         (let ((k 0) (tot 0))
                           (while (< k 12)
                             (setq tot (+ tot (g6-b1-spin 2000)))
                             (setq g6-b1-acc (+ g6-b1-acc 1))
                             (setq k (+ k 1)))
                           (list g6-b1-acc tot)))
                       "g6-b1-par")))
             (thread-join th))"#,
    );
    stop.store(true, Ordering::Release);
    let retired = advancer.join().unwrap();
    // Refresh Main's epoch so orphans retired by `advancer` at newer epochs
    // become strictly older than `min_pinned` and reclaim cleanly.
    let mut sp = unsafe { QsbrSafepointScope::assume_no_live_backing_ptrs() };
    let _ = ctx
        .reclaim_participant_mut()
        .try_advance_and_reclaim_at_safepoint(&mut sp);
    let _ = reg.try_advance_and_reclaim_orphans();
    // sum_{i=0..1999} (i % 64) = 31 * 2016 + 120 = 62616; 12 * 62616 = 751392.
    assert_eq!(out, "(12 751392)");
    assert_eq!(
        freed.load(Ordering::Acquire),
        retired,
        "all retired backings must reclaim cleanly after parallel owner completes"
    );
}

/// G6 B.1 fail-closed regression: `assert_reclaim_pinned_for_heap_access` MUST
/// panic fail-closed (not silently no-op!) if a `Context` has
/// `reclaim_participant == None`.
#[test]
fn b1_assert_reclaim_pinned_for_heap_access_fails_closed_when_none() {
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    let saved = ctx
        .take_reclaim_participant()
        .expect("fresh Context starts with Main ReclaimParticipant");
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        ctx.assert_reclaim_pinned_for_heap_access("b1_unit_probe");
    }));
    ctx.install_reclaim_participant(saved);
    let err = result.expect_err("None ReclaimParticipant must fail closed on heap access check");
    let msg = err
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| err.downcast_ref::<&str>().copied())
        .unwrap_or("");
    assert!(
        msg.contains("G6 N1/B.1 invariant violated"),
        "expected B.1 fail-closed panic message, got: {msg}"
    );
}
