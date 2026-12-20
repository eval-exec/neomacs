//! R2 red rows: the presentation engine is taken for the whole pass and
//! restored on every exit; `redisplaying_p` is derived from the slot.
//!
//! These rows are written before `with_engine`/`redisplaying_p` exist (red:
//! E0599). The implementation is `EngineSlot::{Idle, InPass}` plus a Drop
//! lease; a second pass while InPass returns early and never overrides the
//! owner marker.

use super::*;

#[test]
fn engine_slot_take_restore_and_redisplaying_p() {
    let runtime = RedisplayRuntime::new_without_font_metrics();
    assert!(
        !runtime.redisplaying_p(),
        "an idle runtime is not redisplaying"
    );

    let observed = runtime.with_engine(|_engine| {
        assert!(
            runtime.redisplaying_p(),
            "the whole-pass lease marks InPass"
        );
        assert!(
            runtime.with_engine(|_| ()).is_none(),
            "a second pass while InPass returns early"
        );
        FrameLayoutAttempt::Aborted
    });
    assert!(matches!(observed, Some(FrameLayoutAttempt::Aborted)));
    assert!(
        !runtime.redisplaying_p(),
        "the lease restored the idle engine"
    );
    assert!(
        runtime.with_engine(|_| ()).is_some(),
        "a later pass succeeds after the restore"
    );
}

#[test]
fn engine_slot_restores_after_panic() {
    let runtime = RedisplayRuntime::new_without_font_metrics();
    let abandoned = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        runtime.with_engine(|_| panic!("abandon the pass"));
    }));
    assert!(abandoned.is_err(), "the fixture pass panics");
    assert!(
        !runtime.redisplaying_p(),
        "an abandoned pass must not leave the slot InPass"
    );
    assert!(
        runtime.with_engine(|_| ()).is_some(),
        "a later pass succeeds after the owner-death-style abandon"
    );
}

/// R4: an owner parked inside a Lisp callback of a reentrant query holds the
/// query engine across the Baton. Another owner's pass that finishes then must
/// not borrow over it; the parked engine takes the new seed on its next use.
#[test]
fn pass_commit_never_borrows_over_a_parked_reentrant_query() {
    let runtime = RedisplayRuntime::new_without_font_metrics();
    let parked_query = runtime
        .acquire_reentrant_query_engine()
        .expect("acquire parked reentrant query lease");
    let parked_gen_before = parked_query.pooled.as_ref().unwrap().seed_generation;

    let committed = runtime.with_engine(|_| ());
    assert!(committed.is_some(), "the pass ran and committed");
    assert!(
        runtime.query_seed_generation.get() > parked_gen_before,
        "commit advances query_seed_generation past the parked lease's generation"
    );

    drop(parked_query);
    assert!(runtime.with_engine(|_| ()).is_some());
    let pool = runtime.reentrant_query_engines.borrow();
    assert_eq!(pool.len(), 1);
    assert_eq!(
        pool[0].seed_generation,
        runtime.query_seed_generation.get(),
        "a later commit synchronizes the recycled engine to the newest seed generation"
    );
}

/// The deferred resync is consumed by the query engine's next use, and multiple
/// concurrent reentrant query leases nest cleanly up to the depth cap without
/// returning Busy (issue #1144).
#[test]
fn a_deferred_query_seed_is_consumed_by_the_next_query() {
    let runtime = RedisplayRuntime::new_without_font_metrics();
    let parked_query = runtime
        .acquire_reentrant_query_engine()
        .expect("first lease");
    assert!(runtime.with_engine(|_| ()).is_some());
    let expected_gen = runtime.query_seed_generation.get();
    drop(parked_query);
    {
        let lease = runtime
            .acquire_reentrant_query_engine()
            .expect("recycled engine is available");
        assert_eq!(
            lease.pooled.as_ref().unwrap().seed_generation,
            expected_gen,
            "the next checkout resynchronized from the committed seed"
        );
    }

    // Multiple concurrent leases nest cleanly up to MAX_ACTIVE_REENTRANT_QUERIES,
    // recycle up to MAX_POOLED_QUERY_ENGINES on Drop, and refuse past the cap.
    let mut leases = Vec::new();
    for depth in 1..=MAX_ACTIVE_REENTRANT_QUERIES {
        leases.push(
            runtime
                .acquire_reentrant_query_engine()
                .unwrap_or_else(|| panic!("expected lease at depth {depth}")),
        );
    }
    assert_eq!(
        runtime.active_reentrant_queries.get(),
        MAX_ACTIVE_REENTRANT_QUERIES
    );
    assert!(
        runtime.acquire_reentrant_query_engine().is_none(),
        "past MAX_ACTIVE_REENTRANT_QUERIES must refuse cleanly"
    );
    drop(leases);
    assert_eq!(runtime.active_reentrant_queries.get(), 0);
    assert_eq!(
        runtime.reentrant_query_engines.borrow().len(),
        MAX_POOLED_QUERY_ENGINES
    );
}

/// R4 review N7: which refusals count as "display busy" for the watching
/// thread: a borrow conflict counts; an InPass slot counts only when another
/// OS thread owns the pass (the same thread's nested attempt is not busy).
/// R5: refusals are recorded only inside a watch, and the entry goes when the
/// watch ends, so the table holds nothing for threads not mid-call.
#[test]
fn take_engine_counts_only_foreign_holders_inside_a_watch() {
    let runtime = RedisplayRuntime::new_without_font_metrics();
    // Outside any watch: a refusal leaves no entry behind.
    {
        let _held = runtime.engine.borrow_mut();
        assert!(runtime.take_engine().is_none());
    }
    assert_eq!(runtime.busy_watch_entries(), 0, "no watch, no entry");

    // Borrow conflict inside a watch: counts.
    {
        let watch = runtime.begin_busy_watch();
        {
            let _held = runtime.engine.borrow_mut();
            assert!(runtime.take_engine().is_none());
        }
        assert!(watch.saw_refusal(), "a borrow conflict counts");
    }
    assert_eq!(
        runtime.busy_watch_entries(),
        0,
        "the entry went with the watch"
    );

    // InPass owned by this thread: a nested attempt, not busy.
    {
        let watch = runtime.begin_busy_watch();
        let nested = runtime.with_engine(|_| runtime.take_engine().is_none());
        assert_eq!(nested, Some(true));
        assert!(
            !watch.saw_refusal(),
            "the same thread's nested attempt does not count"
        );
    }

    // InPass owned by another thread: busy for this one.
    *runtime.engine.borrow_mut() = EngineSlot::InPass {
        owner: std::thread::spawn(|| std::thread::current().id())
            .join()
            .unwrap(),
        nested_depth: 0,
    };
    {
        let watch = runtime.begin_busy_watch();
        assert!(runtime.take_engine().is_none());
        assert!(watch.saw_refusal(), "another thread's pass counts");
    }
    assert_eq!(runtime.busy_watch_entries(), 0);
    *runtime.engine.borrow_mut() =
        EngineSlot::Idle(Box::new(LayoutEngine::new_without_font_metrics()));
}

#[test]
fn release_observation_certificates_preserves_reentrant_query_engine_and_reports_busy() {
    use neovm_core::emacs_core::eval::DisplayAuthorityCertificateReleaseError;

    let runtime = RedisplayRuntime::new_without_font_metrics();
    {
        let _warm = runtime
            .acquire_reentrant_query_engine()
            .expect("warm one pooled reentrant query engine");
    }

    // M1: releasing certificates keeps the pre-warmed reentrant query engine alive.
    runtime
        .release_observation_certificates()
        .expect("idle runtime releases certificates cleanly");
    assert_eq!(
        runtime.reentrant_query_engines.borrow().len(),
        1,
        "M1: release_observation_certificates must NOT drop pooled reentrant query engines"
    );

    // M2: InPass returns an explicit EngineBusy error (never silently skipped).
    let in_pass_err = runtime
        .with_engine(|_| runtime.release_observation_certificates())
        .expect("with_engine ran");
    assert_eq!(
        in_pass_err,
        Err(DisplayAuthorityCertificateReleaseError::EngineBusy)
    );

    // M2: active leased query engine returns ReentrantQueryEngineBusy.
    {
        let _held = runtime
            .acquire_reentrant_query_engine()
            .expect("lease query engine");
        assert_eq!(
            runtime.release_observation_certificates(),
            Err(DisplayAuthorityCertificateReleaseError::ReentrantQueryEngineBusy)
        );
    }
}

#[test]
fn same_thread_nested_engine_lease_reuses_pool_and_preserves_outer_in_pass() {
    use neovm_core::emacs_core::eval::RedisplayPassReentry;

    let runtime = RedisplayRuntime::new_without_font_metrics();
    let watch = runtime.begin_busy_watch();

    let outer = runtime.with_engine(|_| {
        // Un-released same-thread re-entry stays blocked (PrimaryOnly).
        assert!(
            runtime
                .take_engine_with_reentry(RedisplayPassReentry::PrimaryOnly)
                .is_none()
        );

        // Authorized same-thread nested pass acquires a nested engine, supports
        // multi-level nesting, and recycles cleanly on normal return and panic.
        let inner = runtime.with_engine_with_reentry(
            RedisplayPassReentry::AllowSameThreadNested,
            |_nested_1| {
                let inner_2 = runtime.with_engine_with_reentry(
                    RedisplayPassReentry::AllowSameThreadNested,
                    |_nested_2| (42usize, EnginePublishOutcome::SeedAndStats),
                );
                assert_eq!(inner_2, Some(42));
                // Panic inside a nested lease must restore nested_depth cleanly
                // without disturbing the outer InPass slot.
                let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let _ = runtime.with_engine_with_reentry(
                        RedisplayPassReentry::AllowSameThreadNested,
                        |_| -> ((), EnginePublishOutcome) { panic!("nested pass unwind") },
                    );
                }));
                assert!(panicked.is_err());
                assert!(runtime.redisplaying_p());
                (7usize, EnginePublishOutcome::SeedAndStats)
            },
        );
        assert_eq!(inner, Some(7));
        assert!(runtime.redisplaying_p());
        assert!(
            !runtime.nested_engines.borrow().is_empty(),
            "recycled nested engine stays pooled for subsequent keystrokes"
        );
        assert!(
            runtime.nested_engines.borrow().len() <= MAX_POOLED_NESTED_ENGINES,
            "nested engine pool stays bounded"
        );
    });
    assert!(outer.is_some());
    assert!(!watch.saw_refusal());
    assert!(!runtime.redisplaying_p());

    // Same-thread synchronous query borrow: PrimaryOnly is refused (Busy),
    // while AllowSameThreadNested succeeds without recording a refusal.
    {
        let _slot = runtime.engine.borrow_mut();
        let _query_owner = QueryOwnerGuard::enter(&runtime);
        let q_watch = runtime.begin_busy_watch();
        assert!(
            runtime
                .take_engine_with_reentry(RedisplayPassReentry::PrimaryOnly)
                .is_none()
        );
        assert!(q_watch.saw_refusal());

        let nested_watch = runtime.begin_busy_watch();
        assert!(
            runtime
                .take_engine_with_reentry(RedisplayPassReentry::AllowSameThreadNested)
                .is_some()
        );
        assert!(!nested_watch.saw_refusal());
    }

    // Foreign-thread InPass is STILL refused even with AllowSameThreadNested.
    *runtime.engine.borrow_mut() = EngineSlot::InPass {
        owner: std::thread::spawn(|| std::thread::current().id())
            .join()
            .unwrap(),
        nested_depth: 0,
    };
    {
        let foreign_watch = runtime.begin_busy_watch();
        assert!(
            runtime
                .take_engine_with_reentry(RedisplayPassReentry::AllowSameThreadNested)
                .is_none()
        );
        assert!(foreign_watch.saw_refusal());
    }
    *runtime.engine.borrow_mut() =
        EngineSlot::Idle(Box::new(LayoutEngine::new_without_font_metrics()));
}

#[test]
fn aborted_outer_pass_preserves_nested_query_seed_and_query_stats_stay_consistent() {
    use neovm_core::emacs_core::eval::RedisplayPassReentry;

    let runtime = RedisplayRuntime::new_without_font_metrics();
    {
        let _warm = runtime
            .acquire_reentrant_query_engine()
            .expect("warm pooled query engine");
    }

    // Outer primary pass is interrupted and returns `StatsOnly` (Aborted),
    // while an intervening nested pass commits `SeedAndStats` while the
    // reentrant query engine is parked. Dropping the parked query lease
    // before the outer pass finishes verifies that the aborted outer pass
    // neither overwrites `query_seed` nor resets `query_seed_generation`
    // with its own stale seed, while still recording layout stats.
    let mut parked_gen = 0;
    let outer = runtime.with_engine_with_reentry(RedisplayPassReentry::PrimaryOnly, |_| {
        let parked_query = runtime
            .acquire_reentrant_query_engine()
            .expect("parked query lease");
        parked_gen = parked_query.pooled.as_ref().unwrap().seed_generation;
        let nested = runtime.with_engine_with_reentry(
            RedisplayPassReentry::AllowSameThreadNested,
            |_nested_engine| ((), EnginePublishOutcome::SeedAndStats),
        );
        assert!(nested.is_some());
        assert!(
            runtime.query_seed_generation.get() > parked_gen,
            "nested SeedAndStats commit must advance query_seed_generation past the parked lease"
        );
        drop(parked_query);
        ((), EnginePublishOutcome::StatsOnly)
    });
    assert!(outer.is_some());
    assert!(
        runtime.reentrant_query_engines.borrow()[0].seed_generation
            < runtime.query_seed_generation.get(),
        "aborted outer pass (StatsOnly) must not overwrite or resync over the nested pass's newer query seed"
    );
    assert!(
        runtime.primary_query_seed_stale.get(),
        "nested SeedAndStats commit followed by aborted outer StatsOnly must mark primary engine stale for subsequent idle queries"
    );
    // Synchronizing the idle primary engine clears `primary_query_seed_stale`
    // (as `query_window_with_policy` does on its idle fast path).
    if runtime.primary_query_seed_stale.replace(false) {
        if let EngineSlot::Idle(engine) = &mut *runtime.engine.borrow_mut() {
            engine.synchronize_window_layout_query_seed(runtime.query_seed.borrow().clone());
        }
    }
    assert!(!runtime.primary_query_seed_stale.get());

    // When a nested presentation completes while a synchronous query holds the
    // primary engine, `last_layout_stats()` must report the same published
    // statistics both during and after the query borrow.
    let expected_stats = neomacs_layout_engine::incremental_layout::LayoutStats {
        full_windows: 3,
        ..Default::default()
    };
    {
        let _slot = runtime.engine.borrow_mut();
        let _query_owner = QueryOwnerGuard::enter(&runtime);
        *runtime.last_layout_stats.borrow_mut() = Some(expected_stats.clone());
        assert_eq!(runtime.last_layout_stats().full_windows, 3);
    }
    assert_eq!(
        runtime.last_layout_stats().full_windows,
        3,
        "releasing the primary query borrow must not revert last_layout_stats to the primary engine"
    );
}
