//! B18 regression tests: production `EraGraceReceipt` minting and reclamation
//! on the keeper stop paths (`collect_stopped` and `with_batch`), covering
//! `NmjitCodeRegistry` executable mappings, `PublishedSymbolTables` `NeedGrace`
//! unblocking, active-call `Busy` deferral without poisoning, and fail-closed
//! retention on poison.

use super::keeper_driver::{Driver, DriverEnd, KeeperMsg};
use super::owned_source::{era_fixture, keeper_serve};
use crate::emacs_core::eval::{Context, ThreadingMode};
use crate::emacs_core::jit::parallel::{NmjitRegistryError, ScalarProgram};
use crate::emacs_core::print::print_value;
use crate::emacs_core::threads::with_parallel_admission_enabled_for_test;
use neovm_value::intern::{intern, make_uninterned_symbol};
use neovm_value::symbol::parallel::test_facts::TableLimitProbe;
use neovm_value::tagged::gc::{
    ImmediateResult, InitialInternError, PollOutcome, RegistrationError, RendezvousError,
};
use neovm_value::tagged::transport::SharedRoot;
use neovm_value::value::Value;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::Duration;

fn green_b18_context() -> Context {
    crate::test_utils::init_test_tracing();
    let mut ctx =
        Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
    ctx.setup_thread_locals();
    ctx.gc_collect_exact();
    ctx.start_green_threads()
        .expect("start Green threads on Main");
    ctx
}

fn eval_printed(ctx: &mut Context, code: &str) -> String {
    let val = ctx.eval_str(code).expect("eval_str must succeed");
    print_value(&val).into_lisp_text()
}

fn advance_next_symbol_chunk_gap() {
    let mut id = make_uninterned_symbol("b18-need-grace-gap");
    let target = (u64::from(id.to_raw()) / 4096 + 1) * 4096 + 17;
    while u64::from(id.to_raw()) + 1 < target {
        id = make_uninterned_symbol("b18-need-grace-gap");
    }
}

/// Row 1: Opportunistic grace reclamation on every stopped collection.
/// Retiring `nmjit` leaves inside a live parallel era and invoking
/// `(garbage-collect)` MUST mint an `EraGraceReceipt` on the keeper thread and
/// reclaim all retired leaves while keeping active leaves intact.
#[cfg(feature = "jit")]
#[test]
fn b18_row1_stopped_collection_mints_grace_receipt_and_reclaims_nmjit_leaves() {
    with_parallel_admission_enabled_for_test(|| {
        let mut ctx = green_b18_context();
        ctx.ensure_live_parallel_era()
            .expect("open live parallel era");
        let registry = ctx
            .live_era_nmjit_registry()
            .expect("live era exposes NmjitCodeRegistry");

        let keep_id = registry
            .compile_scalar_for_era_test(ScalarProgram::Constant(ImmediateResult::True))
            .expect("compile active scalar leaf");
        let retire_a = registry
            .compile_scalar_for_era_test(ScalarProgram::Constant(ImmediateResult::Nil))
            .expect("compile scalar leaf A");
        let retire_b = registry
            .compile_scalar_for_era_test(ScalarProgram::Argument)
            .expect("compile scalar leaf B");
        registry.retire(retire_a).expect("retire A");
        registry.retire(retire_b).expect("retire B");

        let before = registry.stats().expect("stats before GC");
        assert_eq!(before.active, 1);
        assert_eq!(before.retired, 2);
        assert!(registry.has_retired());

        // Trigger a real stopped collection in the live era.
        let _ = eval_printed(&mut ctx, "(garbage-collect)");

        let after = registry.stats().expect("stats after GC");
        assert_eq!(
            after.retired, 0,
            "stopped collection must reclaim all retired nmjit leaves"
        );
        assert_eq!(
            after.active, 1,
            "stopped collection must preserve active nmjit leaves"
        );
        assert!(!registry.has_retired());

        let grace = ctx
            .live_era_grace_stats()
            .expect("live era exposes EraGraceStats");
        assert!(
            grace.receipts_minted >= 1,
            "stopped collection must mint at least one EraGraceReceipt"
        );
        assert_eq!(
            grace.nmjit_leaves_reclaimed, 2,
            "stopped collection must record both reclaimed nmjit leaves"
        );

        // Retiring the remaining active leaf works and is reclaimed on teardown/GC.
        registry.retire(keep_id).expect("retire remaining leaf");
        let _ = eval_printed(&mut ctx, "(garbage-collect)");
        assert_eq!(registry.stats().expect("stats").retired, 0);
        assert_eq!(
            ctx.live_era_grace_stats()
                .expect("grace stats")
                .nmjit_leaves_reclaimed,
            3
        );

        ctx.green_teardown();
    });
}

/// Row 2: Non-collect stop (`with_batch`) reclaims pending retired `nmjit`
/// leaves without requiring a full GC, and skips minting extra receipts on
/// non-collect stops when zero retired tables/leaves exist.
#[cfg(feature = "jit")]
#[test]
fn b18_row2_non_collect_stop_reclaims_pending_nmjit_and_skips_when_idle() {
    with_parallel_admission_enabled_for_test(|| {
        let mut ctx = green_b18_context();
        ctx.ensure_live_parallel_era()
            .expect("open live parallel era");
        let registry = ctx
            .live_era_nmjit_registry()
            .expect("live era exposes NmjitCodeRegistry");

        let gcs_before = eval_printed(&mut ctx, "gcs-done");
        let idle_before = ctx.live_era_grace_stats().expect("grace stats");
        // Run an opt-in parallel thread (forces non-collect stops on the keeper)
        // with zero retired symbol tables and zero retired nmjit leaves.
        let out = eval_printed(
            &mut ctx,
            r#"(thread-join (neomacs-make-parallel-thread (lambda () (+ 20 22)) "b18-r2-idle"))"#,
        );
        assert_eq!(out, "42");
        let gcs_after = eval_printed(&mut ctx, "gcs-done");
        let idle_after = ctx.live_era_grace_stats().expect("grace stats");
        if gcs_after == gcs_before {
            assert_eq!(
                idle_after.receipts_minted, idle_before.receipts_minted,
                "non-collect stops with zero retired grace work must not mint redundant receipts"
            );
        }

        // Now retire 3 nmjit leaves and run a parallel owner turn (no GC!).
        for _ in 0..3 {
            let id = registry
                .compile_scalar_for_era_test(ScalarProgram::Argument)
                .expect("compile leaf");
            registry.retire(id).expect("retire leaf");
        }
        assert_eq!(registry.stats().expect("stats").retired, 3);

        let gcs_before_reclaim = eval_printed(&mut ctx, "gcs-done");
        let out2 = eval_printed(
            &mut ctx,
            r#"(thread-join (neomacs-make-parallel-thread (lambda () (+ 10 11)) "b18-r2-reclaim"))"#,
        );
        assert_eq!(out2, "21");
        let gcs_after_reclaim = eval_printed(&mut ctx, "gcs-done");
        if std::env::var_os("NEOVM_GC_STRESS").is_none() {
            assert_eq!(
                gcs_after_reclaim, gcs_before_reclaim,
                "Row 2 reclaim check must exercise non-collect with_batch stop, not GC"
            );
        }

        let after_reclaim = registry.stats().expect("stats after non-collect stop");
        assert_eq!(
            after_reclaim.retired, 0,
            "non-collect stop with_batch must reclaim pending retired nmjit leaves"
        );
        let grace_after = ctx.live_era_grace_stats().expect("grace stats");
        assert!(
            grace_after.receipts_minted > idle_after.receipts_minted,
            "non-collect stop with pending grace work must mint EraGraceReceipt"
        );
        assert_eq!(grace_after.nmjit_leaves_reclaimed, 3);

        ctx.green_teardown();
    });
}

/// Row 3: 500 `nmjit` leaf compile+retire cycles in a live era stay bounded
/// and reclaim every single retired mapping across multiple live stops.
#[cfg(feature = "jit")]
#[test]
fn b18_row3_500_nmjit_leaf_retirements_reclaimed_across_live_stops() {
    with_parallel_admission_enabled_for_test(|| {
        let mut ctx = green_b18_context();
        ctx.ensure_live_parallel_era()
            .expect("open live parallel era");
        let registry = ctx
            .live_era_nmjit_registry()
            .expect("live era exposes NmjitCodeRegistry");

        const TOTAL: usize = 500;
        const BATCH: usize = 100;
        for round in 0..(TOTAL / BATCH) {
            for i in 0..BATCH {
                let program = if (round + i) % 2 == 0 {
                    ScalarProgram::Argument
                } else {
                    ScalarProgram::Constant(ImmediateResult::True)
                };
                let id = registry
                    .compile_scalar_for_era_test(program)
                    .expect("compile scalar leaf");
                registry.retire(id).expect("retire scalar leaf");
            }
            let _ = eval_printed(&mut ctx, "(garbage-collect)");
            let stats = registry.stats().expect("stats after round GC");
            assert_eq!(
                stats.retired, 0,
                "round {round} must drain all retired nmjit mappings"
            );
        }

        let grace = ctx.live_era_grace_stats().expect("grace stats");
        assert_eq!(
            grace.nmjit_leaves_reclaimed, TOTAL as u64,
            "all 500 retired nmjit leaves must be reclaimed via EraGraceReceipt"
        );
        assert!(grace.receipts_minted >= (TOTAL / BATCH) as u64);

        ctx.green_teardown();
    });
}

/// Row 4: When `NmjitCodeRegistry` has an active call (`active_calls > 0`),
/// the keeper's grace pass observes `Busy`, defers reclamation WITHOUT
/// poisoning the era or failing the collection, and reclaims on the next stop
/// once the active call exits.
#[cfg(feature = "jit")]
#[test]
fn b18_row4_active_call_busy_defers_reclaim_without_poison_and_next_stop_drains() {
    with_parallel_admission_enabled_for_test(|| {
        let mut ctx = green_b18_context();
        ctx.ensure_live_parallel_era()
            .expect("open live parallel era");
        let registry = ctx
            .live_era_nmjit_registry()
            .expect("live era exposes NmjitCodeRegistry");

        let id = registry
            .compile_scalar_for_era_test(ScalarProgram::Argument)
            .expect("compile leaf");
        registry.retire(id).expect("retire leaf");

        // Pin the retired code id on a stopped stack across a real stopped
        // collection: must record a Busy deferral, keep the retired mapping
        // alive, and NOT poison the era (`JIT-MODERN-r1` D2 stack-scan liveness).
        registry.pin_stack_liveness_for_test(id, || {
            let _ = eval_printed(&mut ctx, "(garbage-collect)");
        });

        let during = registry.stats().expect("stats after Busy deferral");
        assert_eq!(
            during.retired, 1,
            "retired leaf must remain retained while live on a stopped stack"
        );
        let grace_busy = ctx.live_era_grace_stats().expect("grace stats");
        assert!(
            grace_busy.busy_deferrals >= 1,
            "stack-pinned retired entry must increment busy_deferrals without poisoning"
        );
        assert_eq!(grace_busy.nmjit_leaves_reclaimed, 0);

        // Once the active call ended, the next stop drains the deferred leaf.
        let _ = eval_printed(&mut ctx, "(garbage-collect)");
        assert_eq!(registry.stats().expect("stats after retry").retired, 0);
        assert_eq!(
            ctx.live_era_grace_stats()
                .expect("grace stats")
                .nmjit_leaves_reclaimed,
            1
        );

        ctx.green_teardown();
    });
}

/// Row 5: Production `KeeperEra` + `Driver::run` unblocks `PublishedSymbolTables`
/// `NeedGrace` under a tight byte cap (`TableLimitProbe::Bytes`) and keeps
/// retired symbol tables strictly bounded across repeated growth rounds.
#[test]
fn b18_row5_keeper_driver_unblocks_published_symbol_table_need_grace_and_bounds_growth() {
    static NEXT_SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = NEXT_SEQ.fetch_add(1, Ordering::Relaxed);

    let mut source = era_fixture::ready();
    let names: Vec<String> = (0..6)
        .map(|i| format!("b18-driver-need-grace-{seq}-{i}"))
        .collect();
    let sym_ids: Vec<_> = (0..names.len())
        .map(|i| {
            let holder = intern(&format!("b18-driver-holder-{seq}-{i}"));
            source
                .obarray
                .set_symbol_value_id(holder, Value::string(names[i].as_str()));
            holder
        })
        .collect();
    let private = Value::string("b18-r5-private-root");
    source.lexenv = private;
    // SAFETY: sole mutator on `source.tagged_heap` before transfer; immediates
    // require no heap backing and `inputs` drops before era finish.
    let inputs = unsafe {
        [
            SharedRoot::new(&source.tagged_heap, Value::NIL),
            SharedRoot::new(&source.tagged_heap, Value::fixnum(19)),
        ]
    };
    let closed = era_fixture::close(source);
    let (shell, start) = closed.prepare_era().expect("prepare era start");

    let (summary_tx, summary_rx) = mpsc::channel();
    let service = std::thread::spawn(move || {
        let (returned_end, ()) = keeper_serve(start, |keeper| {
            let _panic_guard = era_fixture::KeeperPanicGuard { keeper };
            let inner_era = keeper.inner_era_for_test();
            let handles: Vec<_> = sym_ids
                .iter()
                .map(|&id| {
                    inner_era
                        .admit_plain_symbol(id)
                        .expect("admit holder symbol")
                })
                .collect();

            let heap = keeper.heap_identity();
            let permit = keeper.register(1, 4).expect("register owner");
            let (inbox_tx, inbox_rx) = mpsc::channel::<KeeperMsg>();
            let mut driver =
                Driver::new(keeper, inbox_rx).with_stop_bound(Duration::from_millis(100));
            let (grants_tx, _grants_rx) = mpsc::sync_channel(1);
            driver.enroll(1, permit.key(), grants_tx);

            let inputs_ref = &inputs;
            let handles_ref = &handles;
            let owner_inbox = inbox_tx.clone();

            let (retired_before_grace, retired_after_grace, retired_after_retry) =
                std::thread::scope(|scope| {
                    let worker = scope.spawn(move || {
                        let mut owner = era_fixture::activate(permit, heap, 1);

                        // Phase A: trigger 3 chunk-boundary symbol-table growths,
                        // then arm the tight byte cap (`TableLimitProbe::Bytes`)
                        // and confirm the 4th growth refuses `Capacity` (`NeedGrace`).
                        let retired_before = {
                            let mut run = owner.run_access().expect("run_access");
                            let mut name = run.root_slot(&inputs_ref[0]).expect("name slot");
                            let mut dst = run.root_slot(&inputs_ref[1]).expect("dst slot");
                            for handle in &handles_ref[0..3] {
                                advance_next_symbol_chunk_gap();
                                run.sym_value_into(handle, &mut name).expect("load name");
                                run.initial_intern_into(&name, &mut dst)
                                    .expect("pre-cap intern growth");
                            }
                            let census = run.symbol_table_census_for_test().expect("census");
                            assert!(
                                census.retired() >= 3,
                                "expected >= 3 retired tables before grace"
                            );
                            run.override_symbol_table_limits_for_test(TableLimitProbe::Bytes)
                                .expect("arm tight byte cap");
                            advance_next_symbol_chunk_gap();
                            run.sym_value_into(&handles_ref[3], &mut name)
                                .expect("load 4th name");
                            assert_eq!(
                                run.initial_intern_into(&name, &mut dst),
                                Err(InitialInternError::Authority(RegistrationError::Capacity)),
                                "4th growth under tight byte cap must refuse NeedGrace (Capacity)"
                            );
                            drop(name);
                            drop(dst);
                            run.clear_root_slots().expect("clear slots");
                            census.retired()
                        };

                        // Phase B: request a production keeper stop via `KeeperMsg::Collect`
                        // (ring-empty grace/collect pass) and wait at `Mutator::poll`
                        // until the keeper's stop completes.
                        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
                        owner_inbox
                            .send(KeeperMsg::Collect {
                                reply: Some(reply_tx),
                            })
                            .expect("send Collect");
                        loop {
                            match owner.poll(|| Ok(Vec::new())).expect("poll") {
                                PollOutcome::Continue => std::thread::yield_now(),
                                PollOutcome::Resumed { .. } => break,
                            }
                        }
                        reply_rx
                            .recv()
                            .expect("collect reply channel")
                            .expect("collect stop succeeded");

                        // Phase C: WITHOUT relaxing `TableLimitProbe::Bytes`, verify
                        // all retired tables were reclaimed by the production keeper
                        // and retrying the exact 4th growth now succeeds!
                        let (retired_after, retired_retry) = {
                            let mut run = loop {
                                match owner.run_access() {
                                    Ok(run) => break run,
                                    Err(RegistrationError::Busy) => std::thread::yield_now(),
                                    Err(err) => panic!("post-grace run_access: {err:?}"),
                                }
                            };
                            let after = run.symbol_table_census_for_test().expect("after census");
                            assert_eq!(
                                after.retired(),
                                0,
                                "production keeper stop must reclaim all retired symbol tables"
                            );
                            let mut name = run.root_slot(&inputs_ref[0]).expect("name slot");
                            let mut dst = run.root_slot(&inputs_ref[1]).expect("dst slot");
                            run.sym_value_into(&handles_ref[3], &mut name)
                                .expect("load 4th name");
                            run.initial_intern_into(&name, &mut dst)
                                .expect("4th growth must succeed under same byte cap after grace");
                            let after_retry = run
                                .symbol_table_census_for_test()
                                .expect("after retry census");
                            run.override_symbol_table_limits_for_test(TableLimitProbe::Production)
                                .expect("restore production limits");
                            drop(name);
                            drop(dst);
                            run.clear_root_slots().expect("clear slots");
                            (after.retired(), after_retry.retired())
                        };

                        owner.retire_rooted(&[]).expect("retire owner");
                        let _ = owner_inbox.send(KeeperMsg::Exit { owner: 1 });
                        (retired_before, retired_after, retired_retry)
                    });

                    drop(inbox_tx);
                    assert_eq!(driver.run(), DriverEnd::Drained);
                    worker.join().expect("worker joined cleanly")
                });

            drop(inputs);
            summary_tx
                .send((
                    retired_before_grace,
                    retired_after_grace,
                    retired_after_retry,
                    keeper.grace_stats().snapshot(),
                ))
                .expect("send summary");
        })
        .expect("keeper_serve succeeded");
        returned_end
    });

    let returned_end = service.join().expect("keeper service joined");
    let returned = shell
        .accept_return(returned_end)
        .expect("accept returned era");
    era_fixture::finish_fixture(returned, private);

    let (retired_before, retired_after, retired_retry, grace) =
        summary_rx.recv().expect("receive summary");
    assert!(retired_before >= 3);
    assert_eq!(retired_after, 0);
    assert!(retired_retry >= 1);
    assert!(
        grace.receipts_minted >= 1,
        "production Driver must mint EraGraceReceipt"
    );
    assert!(
        grace.symbol_tables_reclaimed >= 3,
        "production Driver must reclaim >= 3 retired symbol tables"
    );
    assert!(
        grace.symbol_table_bytes_freed > 0,
        "production Driver must report freed symbol-table bytes"
    );
}

/// Row 6: On a poisoned era, `reclaim_grace_stopped` / `mint_grace_receipt`
/// fails closed and retains all retired `nmjit` mappings without freeing them.
#[cfg(feature = "jit")]
#[test]
fn b18_row6_poisoned_era_retains_retired_nmjit_mappings() {
    let source = era_fixture::ready();
    let closed = era_fixture::close(source);
    let (_shell, start) = closed.prepare_era().expect("prepare era start");

    let outcome = std::thread::spawn(move || {
        keeper_serve(start, |keeper| {
            let registry = keeper.nmjit_registry();
            let id = registry
                .compile_scalar_for_era_test(ScalarProgram::Argument)
                .expect("compile leaf");
            registry.retire(id).expect("retire leaf");
            assert_eq!(registry.stats().expect("stats").retired, 1);

            keeper.poison_for_test();
            assert_eq!(
                keeper.inner_era_for_test().stop().err(),
                Some(RendezvousError::Poisoned)
            );
            // Retired mapping remains safely retained and is NOT freed after poison.
            assert_eq!(
                registry.retained_counts_ignoring_poison_for_test(),
                (0, 1),
                "poisoned era must retain retired nmjit mappings"
            );
            assert_eq!(keeper.grace_stats().snapshot().receipts_minted, 0);
            // Also verify direct NmjitCodeRegistry poison fails closed on reclaim.
            registry.poison_for_test();
            assert!(matches!(
                registry.stats(),
                Err(NmjitRegistryError::Poisoned)
            ));
            assert_eq!(registry.retained_counts_ignoring_poison_for_test(), (0, 1));
        })
        .is_err()
    })
    .join()
    .expect("poisoned keeper thread joined cleanly");
    // Poisoned era finishes with Err(Scoped(Poisoned)) cleanly (no panic/abort).
    assert!(outcome);
}

/// Row 7: Production `KeeperEra` + `Driver::run` sustains 10 consecutive
/// symbol-table chunk-growth rounds under one fixed tight `TableLimitProbe::Bytes`
/// cap (never relaxed after proving `NeedGrace` refusal before grace),
/// proving `0` unrecovered `NeedGrace` errors, `retired == 0` after every stop,
/// and `retained_bytes` staying bounded to the single active table.
#[test]
fn b18_row7_multi_round_symbol_table_growth_bounded_on_production_driver() {
    static NEXT_SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = NEXT_SEQ.fetch_add(1, Ordering::Relaxed);
    const ROUNDS: usize = 10;

    let mut source = era_fixture::ready();
    let names: Vec<String> = (0..(ROUNDS + 6))
        .map(|i| format!("b18-driver-bounded-{seq}-{i}"))
        .collect();
    let sym_ids: Vec<_> = (0..names.len())
        .map(|i| {
            let holder = intern(&format!("b18-driver-bounded-holder-{seq}-{i}"));
            source
                .obarray
                .set_symbol_value_id(holder, Value::string(names[i].as_str()));
            holder
        })
        .collect();
    let private = Value::string("b18-r7-private-root");
    source.lexenv = private;
    // SAFETY: sole mutator on `source.tagged_heap` before transfer; immediates
    // require no heap backing and `inputs` drops before era finish.
    let inputs = unsafe {
        [
            SharedRoot::new(&source.tagged_heap, Value::NIL),
            SharedRoot::new(&source.tagged_heap, Value::fixnum(23)),
        ]
    };
    let closed = era_fixture::close(source);
    let (shell, start) = closed.prepare_era().expect("prepare era start");

    let (summary_tx, summary_rx) = mpsc::channel();
    let service = std::thread::spawn(move || {
        let (returned_end, ()) = keeper_serve(start, |keeper| {
            let _panic_guard = era_fixture::KeeperPanicGuard { keeper };
            let inner_era = keeper.inner_era_for_test();
            let handles: Vec<_> = sym_ids
                .iter()
                .map(|&id| {
                    inner_era
                        .admit_plain_symbol(id)
                        .expect("admit holder symbol")
                })
                .collect();

            let heap = keeper.heap_identity();
            let permit = keeper.register(1, 4).expect("register owner");
            let (inbox_tx, inbox_rx) = mpsc::channel::<KeeperMsg>();
            let mut driver =
                Driver::new(keeper, inbox_rx).with_stop_bound(Duration::from_millis(100));
            let (grants_tx, _grants_rx) = mpsc::sync_channel(1);
            driver.enroll(1, permit.key(), grants_tx);

            let inputs_ref = &inputs;
            let handles_ref = &handles;
            let owner_inbox = inbox_tx.clone();

            let max_retired_after_stop = std::thread::scope(|scope| {
                let worker = scope.spawn(move || {
                    let mut owner = era_fixture::activate(permit, heap, 1);

                    // Seed 4 retired predecessors, arm `TableLimitProbe::Bytes`
                    // ONCE (fixed cap = 5 tables worth of bytes, never relaxed),
                    // and confirm a 5th growth refuses `NeedGrace` before grace.
                    {
                        let mut run = owner.run_access().expect("initial run_access");
                        let mut name = run.root_slot(&inputs_ref[0]).expect("name slot");
                        let mut dst = run.root_slot(&inputs_ref[1]).expect("dst slot");
                        for seed in 0..4 {
                            advance_next_symbol_chunk_gap();
                            run.sym_value_into(&handles_ref[seed], &mut name)
                                .expect("load seed name");
                            run.initial_intern_into(&name, &mut dst)
                                .expect("seed growth");
                        }
                        run.override_symbol_table_limits_for_test(TableLimitProbe::Bytes)
                            .expect("arm tight byte cap");
                        advance_next_symbol_chunk_gap();
                        run.sym_value_into(&handles_ref[4], &mut name)
                            .expect("load blocked name");
                        assert_eq!(
                            run.initial_intern_into(&name, &mut dst),
                            Err(InitialInternError::Authority(RegistrationError::Capacity)),
                            "without grace reclamation, tight byte cap must refuse NeedGrace"
                        );
                        drop(name);
                        drop(dst);
                        run.clear_root_slots().expect("clear slots");
                    }

                    // Drive ROUNDS consecutive growth+grace cycles: after each
                    // production `Driver` stop, `retired` drops to 0, freeing
                    // headroom so the next growth succeeds with zero unrecovered
                    // `NeedGrace` errors.
                    let mut max_after_stop = 0usize;
                    for round in 0..ROUNDS {
                        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
                        owner_inbox
                            .send(KeeperMsg::Collect {
                                reply: Some(reply_tx),
                            })
                            .expect("send Collect");
                        loop {
                            match owner.poll(|| Ok(Vec::new())).expect("poll") {
                                PollOutcome::Continue => std::thread::yield_now(),
                                PollOutcome::Resumed { .. } => break,
                            }
                        }
                        reply_rx
                            .recv()
                            .expect("collect reply channel")
                            .expect("collect stop succeeded");

                        let mut run = loop {
                            match owner.run_access() {
                                Ok(run) => break run,
                                Err(RegistrationError::Busy) => std::thread::yield_now(),
                                Err(err) => panic!("round {round} run_access: {err:?}"),
                            }
                        };
                        let census_after_stop =
                            run.symbol_table_census_for_test().expect("census");
                        max_after_stop = max_after_stop.max(census_after_stop.retired());
                        assert_eq!(
                            census_after_stop.retired(),
                            0,
                            "round {round} stop must reclaim retired symbol tables before next growth"
                        );

                        let mut name = run.root_slot(&inputs_ref[0]).expect("name slot");
                        let mut dst = run.root_slot(&inputs_ref[1]).expect("dst slot");
                        advance_next_symbol_chunk_gap();
                        run.sym_value_into(&handles_ref[round + 4], &mut name)
                            .expect("load round name");
                        run.initial_intern_into(&name, &mut dst).unwrap_or_else(|e| {
                            panic!("round {round} growth must succeed after grace: {e:?}")
                        });
                        drop(name);
                        drop(dst);
                        run.clear_root_slots().expect("clear slots");
                    }

                    // Final stop drains the last retired table and restores limits.
                    let (reply_tx, reply_rx) = mpsc::sync_channel(1);
                    owner_inbox
                        .send(KeeperMsg::Collect {
                            reply: Some(reply_tx),
                        })
                        .expect("send final Collect");
                    loop {
                        match owner.poll(|| Ok(Vec::new())).expect("poll") {
                            PollOutcome::Continue => std::thread::yield_now(),
                            PollOutcome::Resumed { .. } => break,
                        }
                    }
                    reply_rx
                        .recv()
                        .expect("final reply channel")
                        .expect("final stop succeeded");

                    {
                        let run = loop {
                            match owner.run_access() {
                                Ok(run) => break run,
                                Err(RegistrationError::Busy) => std::thread::yield_now(),
                                Err(err) => panic!("final run_access: {err:?}"),
                            }
                        };
                        assert_eq!(run.symbol_table_census_for_test().expect("final").retired(), 0);
                        run.override_symbol_table_limits_for_test(TableLimitProbe::Production)
                            .expect("restore production limits");
                    }

                    owner.retire_rooted(&[]).expect("retire owner");
                    let _ = owner_inbox.send(KeeperMsg::Exit { owner: 1 });
                    max_after_stop
                });

                drop(inbox_tx);
                assert_eq!(driver.run(), DriverEnd::Drained);
                worker.join().expect("worker joined cleanly")
            });

            drop(inputs);
            summary_tx
                .send((max_retired_after_stop, keeper.grace_stats().snapshot()))
                .expect("send summary");
        })
        .expect("keeper_serve succeeded");
        returned_end
    });

    let returned_end = service.join().expect("keeper service joined");
    let returned = shell
        .accept_return(returned_end)
        .expect("accept returned era");
    era_fixture::finish_fixture(returned, private);

    let (max_after_stop, grace) = summary_rx.recv().expect("receive summary");
    assert_eq!(max_after_stop, 0);
    assert!(
        grace.receipts_minted >= (ROUNDS + 1) as u64,
        "expected >= {} receipts, got {}",
        ROUNDS + 1,
        grace.receipts_minted
    );
    assert!(
        grace.symbol_tables_reclaimed >= (ROUNDS + 4) as u64,
        "expected >= {} reclaimed symbol tables, got {}",
        ROUNDS + 4,
        grace.symbol_tables_reclaimed
    );
    assert!(grace.symbol_table_bytes_freed > 0);
}
