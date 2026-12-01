//! Task #222 regression rows: `sleep-for` / `select-wait` for opt-in parallel
//! owners (`neomacs-make-parallel-thread` in a production parallel era).
//!
//! GNU Emacs has no parallel thread creator, so these rows test Neomacs-internal
//! parallel-owner behavior (preserving GNU's `thread_select` / `post_acquire_global_lock`
//! contract: `thread-signal` does not interrupt `sleep-for` early and is delivered
//! upon reacquiring the turn after the wait).

use crate::emacs_core::eval::green::{ThreadKey, Wait};
use crate::emacs_core::eval::{Context, ThreadingMode};
use crate::emacs_core::print::print_value;
use std::num::NonZeroU64;
use std::time::{Duration, Instant};

fn green_gen1_context() -> Context {
    let mut ctx =
        Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
    // SAFETY: fresh serial test fixture before any concurrent activity.
    unsafe {
        neovm_value::test_support::authority::set_generational_enabled_for_test(
            &mut ctx.tagged_heap,
            true,
        );
    }
    ctx.setup_thread_locals();
    ctx.start_green_threads()
        .expect("start Green threads on Main");
    ctx
}

fn eval_printed(ctx: &mut Context, src: &str) -> String {
    let val = ctx
        .eval_str(src)
        .unwrap_or_else(|err| panic!("eval failed for `{src}`: {err:?}"));
    print_value(&val)
}

/// Row 1: an opt-in parallel owner survives `(sleep-for 0.05)` while Main runs
/// Lisp, spawns a Baton worker, and triggers `(garbage-collect)`; stack-only
/// Lisp roots held across the wait remain intact and `neomacs-thread-parallel-p`
/// stays `t`.
#[test]
fn task222_row1_parallel_owner_sleep_for_succeeds_with_concurrent_progress_and_gc() {
    let mut ctx = green_gen1_context();
    let started = Instant::now();
    let out = eval_printed(
        &mut ctx,
        r#"(progn
             (setq t222-sleeping nil)
             (setq t222-par
                   (neomacs-make-parallel-thread
                    (lambda ()
                      (let ((local-cell (cons (concat "par-" "root") (list 1 2 3))))
                        (setq t222-sleeping t)
                        (sleep-for 0.05)
                        (list (car local-cell) (cdr local-cell))))
                    "t222-row1"))
             (while (null t222-sleeping) (thread-yield))
             (let* ((baton (make-thread (lambda () (+ 10 32)) "t222-baton"))
                    (baton-res (thread-join baton))
                    (_ (garbage-collect))
                    (par-res (thread-join t222-par)))
               (list (neomacs-thread-parallel-p t222-par)
                     (neomacs-thread-parallel-p baton)
                     baton-res
                     par-res)))"#,
    );
    let elapsed = started.elapsed();
    assert_eq!(out, r#"(t nil 42 ("par-root" (1 2 3)))"#);
    assert!(
        elapsed >= Duration::from_millis(35),
        "expected sleep-for 0.05 to actually wait, elapsed={elapsed:?}"
    );
    ctx.green_teardown();
}

/// Row 2: `thread-signal` sent while a parallel owner is inside `(sleep-for ...)`
/// must NOT interrupt the sleep early (`src/thread.c:974-982`), and MUST be
/// delivered upon resuming from the sleep (`src/thread.c:141-154`).
#[test]
fn task222_row2_thread_signal_during_parallel_sleep_for_delivers_after_deadline() {
    let mut ctx = green_gen1_context();
    let started = Instant::now();
    let out = eval_printed(
        &mut ctx,
        r#"(progn
             (setq t222-r2-ready nil
                   t222-r2-par-res nil)
             (setq t222-r2-par
                   (neomacs-make-parallel-thread
                    (lambda ()
                      (setq t222-r2-ready t)
                      (setq t222-r2-par-res
                            (condition-case err
                                (progn
                                  (sleep-for 0.08)
                                  'no-signal)
                              (error (list 'caught err)))))
                    "t222-row2"))
             (while (null t222-r2-ready) (thread-yield))
             (thread-signal t222-r2-par 'error '("sig-during-sleep"))
             (let ((join-res (condition-case err
                                 (list 'joined (thread-join t222-r2-par))
                               (error (list 'join-signal err)))))
               (list (neomacs-thread-parallel-p t222-r2-par)
                     t222-r2-par-res
                     join-res)))"#,
    );
    let elapsed = started.elapsed();
    assert_eq!(
        out,
        r#"(t (caught (error "sig-during-sleep")) (join-signal (error "sig-during-sleep")))"#
    );
    assert!(
        elapsed >= Duration::from_millis(60),
        "thread-signal must not interrupt sleep-for early, elapsed={elapsed:?}"
    );
    ctx.green_teardown();
}

/// Row 3: `green_teardown()` (`Control::close()`) must wake a parallel owner
/// parked in a long `(sleep-for 30)` immediately rather than waiting out the
/// 30s deadline (`E6-P4-I2(a)` retire-by-wake).
#[test]
fn task222_row3_green_teardown_wakes_sleeping_parallel_owner_promptly() {
    let mut ctx = green_gen1_context();
    let ready = eval_printed(
        &mut ctx,
        r#"(progn
             (setq t222-r3-ready nil)
             (setq t222-r3-par
                   (neomacs-make-parallel-thread
                    (lambda ()
                      (setq t222-r3-ready t)
                      (sleep-for 30)
                      'done)
                    "t222-row3"))
             (while (null t222-r3-ready) (thread-yield))
             (neomacs-thread-parallel-p t222-r3-par))"#,
    );
    assert_eq!(ready, "t");
    // Deterministically wait until the parallel owner is parked in
    // `Wait::ParallelSelect` (and still live, not prematurely terminated).
    let control = ctx.green_control();
    let park_deadline = Instant::now() + Duration::from_secs(2);
    while !control.parallel_select_state_for_test().0 {
        assert!(
            Instant::now() < park_deadline,
            "parallel owner never entered Wait::ParallelSelect for (sleep-for 30)"
        );
        std::thread::yield_now();
    }
    assert_eq!(
        eval_printed(&mut ctx, "(thread-live-p t222-r3-par)"),
        "t",
        "parallel owner must remain live while parked in (sleep-for 30)"
    );
    let teardown_started = Instant::now();
    ctx.green_teardown();
    let teardown_elapsed = teardown_started.elapsed();
    assert!(
        teardown_elapsed < Duration::from_secs(2),
        "green_teardown hung on sleeping parallel owner: elapsed={teardown_elapsed:?}"
    );
    assert!(!control.era_is_open());
    assert_eq!(control.live_parallel_participant_count(), 0);
}

/// Row 4: zero-timeout `(sleep-for 0)` (which takes the `SelectTurn::Block`
/// branch) succeeds without falling through to Sim or `sim_release_point`, and
/// Main blocked in `(thread-join par)` while `par` sleeps in `(sleep-for 0.05)`
/// must NOT trigger false D8 deadlock.
#[test]
fn task222_row4_parallel_sleep_for_zero_and_main_join_no_false_deadlock() {
    let mut ctx = green_gen1_context();
    let out = eval_printed(
        &mut ctx,
        r#"(let ((th (neomacs-make-parallel-thread
                      (lambda ()
                        (sleep-for 0)
                        (sleep-for 0.05)
                        'ok)
                      "t222-row4")))
             (list (neomacs-thread-parallel-p th)
                   (thread-join th)))"#,
    );
    assert_eq!(out, "(t ok)");
    ctx.green_teardown();
}

/// Deterministic unit row (a): an ordinary `Control::wake` (`thread-signal`
/// wake with `closing == false`) does NOT wake a parked `Wait::ParallelSelect`,
/// and `Wait::ParallelSelect` remains strictly disjoint from Baton's
/// `WaitMap::select_index` / `select_keys` / `peers()`.
#[test]
fn task222_det_a_ordinary_wake_does_not_wake_parallel_select_and_stays_baton_disjoint() {
    let mut ctx = green_gen1_context();
    let control = ctx.green_control();
    let par_key = ThreadKey::Worker(NonZeroU64::new(901).unwrap());
    let (owner_wake, _signal_hint) = control.register_parallel(par_key);
    let now = Instant::now();
    let far = now + Duration::from_secs(60);

    control.begin_parallel_wait(par_key, Wait::ParallelSelect { wait_end: far });
    assert_eq!(
        control.wait_of(par_key),
        Some(Wait::ParallelSelect { wait_end: far })
    );
    let (baton_select_len, waits_ok) = control.baton_select_index_health_for_test();
    assert_eq!(
        baton_select_len, 0,
        "Wait::ParallelSelect must stay disjoint from Baton select_index/select_keys"
    );
    assert!(waits_ok, "WaitMap::verify must stay healthy");
    assert_eq!(control.parallel_select_state_for_test(), (true, Some(far)));
    assert!(
        !control.main_sees_baton_sleeping_peer_for_test(now),
        "Baton peers() must not observe parallel select deadlines"
    );

    // Ordinary wake (`closing == false`, as sent by `thread-signal`): must NOT
    // interrupt `Wait::ParallelSelect` early (`src/thread.c:974-982`).
    control.wake(par_key);
    assert_eq!(
        control.wait_of(par_key),
        Some(Wait::ParallelSelect { wait_end: far })
    );
    assert!(
        !owner_wake.is_pending(),
        "ordinary wake must not ring OwnerWake for Wait::ParallelSelect"
    );

    control.unregister_parallel(par_key);
    ctx.green_teardown();
}

/// Deterministic unit row (b): `Control::close()` wakes a parked
/// `Wait::ParallelSelect` immediately (`E6-P4-I2(a)` retire-by-wake), and a
/// `begin_parallel_wait(Wait::ParallelSelect)` arriving after `close()` wakes
/// immediately without parking.
#[test]
fn task222_det_b_control_close_wakes_parked_parallel_select_immediately() {
    let mut ctx = green_gen1_context();
    let control = ctx.green_control();
    let par_key = ThreadKey::Worker(NonZeroU64::new(902).unwrap());
    let (owner_wake, _signal_hint) = control.register_parallel(par_key);
    let far = Instant::now() + Duration::from_secs(60);

    control.begin_parallel_wait(par_key, Wait::ParallelSelect { wait_end: far });
    assert!(!owner_wake.is_pending());

    control.close();
    assert_eq!(control.wait_of(par_key), Some(Wait::ParallelActive));
    assert!(
        owner_wake.try_take(),
        "Control::close() must ring OwnerWake for parked Wait::ParallelSelect"
    );

    // Racing late entry after `close()` must also wake immediately.
    control.begin_parallel_wait(par_key, Wait::ParallelSelect { wait_end: far });
    assert_eq!(control.wait_of(par_key), Some(Wait::ParallelActive));
    assert!(
        owner_wake.try_take(),
        "begin_parallel_wait(Wait::ParallelSelect) after close() must wake immediately"
    );

    control.unregister_parallel(par_key);
    ctx.green_teardown();
}

/// Deterministic unit row (c): `Control::all_parallel_deadlock_parked_locked`
/// ignores `Wait::ParallelSelect` (treats it as a live progress source, so no
/// false D8 "All threads are blocked" deadlock can fire while a parallel owner
/// is sleeping or selecting).
#[test]
fn task222_det_c_deadlock_check_ignores_parallel_select() {
    let mut ctx = green_gen1_context();
    let control = ctx.green_control();
    let par_key = ThreadKey::Worker(NonZeroU64::new(903).unwrap());
    let (_owner_wake, _signal_hint) = control.register_parallel(par_key);
    let far = Instant::now() + Duration::from_secs(60);

    control.begin_parallel_wait(par_key, Wait::ParallelSelect { wait_end: far });
    assert!(
        !control.all_parallel_deadlock_parked_for_test(),
        "Wait::ParallelSelect must not count as deadlock-parked"
    );

    // Contrast: switching the same owner to a real deadlock wait (`Wait::Join`)
    // makes `all_parallel_deadlock_parked_locked` return `true`.
    control.begin_parallel_wait(par_key, Wait::Join(ThreadKey::Main));
    assert!(
        control.all_parallel_deadlock_parked_for_test(),
        "Wait::Join on live Main must count as deadlock-parked"
    );

    control.unregister_parallel(par_key);
    ctx.green_teardown();
}

/// Deterministic unit row (d): both zero-timeout AND `switch_refusal`
/// (`gc_inhibit_depth > 0`, triggered via `define-hash-table-test`'s
/// `with_user_test_guard`) inside an admitted parallel owner take
/// `SelectTurn::Block` cleanly without falling into `sim_release_point` or Sim
/// `Flow::thread_blocked`.
#[test]
fn task222_det_d_zero_timeout_and_switch_refusal_never_hit_sim_release_point() {
    let mut ctx = green_gen1_context();
    let out = eval_printed(
        &mut ctx,
        r#"(progn
             (define-hash-table-test 't222-det-d-test
               (lambda (a b)
                 ;; Runs with `gc_inhibit_depth > 0` (`switch_refusal` active):
                 ;; must return `SelectTurn::Block` and NOT hit `sim_release_point`.
                 (sleep-for 0.005)
                 (equal a b))
               #'sxhash-equal)
             (let ((th (neomacs-make-parallel-thread
                        (lambda ()
                          (let ((ht (make-hash-table :test 't222-det-d-test)))
                            (puthash 'k1 77 ht)
                            ;; Zero-timeout path:
                            (sleep-for 0)
                            ;; `switch_refusal` path inside hash callback:
                            (list (gethash 'k1 ht) 'ok)))
                        "t222-det-d")))
               (list (neomacs-thread-parallel-p th)
                     (thread-join th))))"#,
    );
    assert_eq!(out, "(t (77 ok))");
    ctx.green_teardown();
}

/// Deterministic unit row (e): `ControlWake`'s `BackendPollGuard` and
/// `NativePollLease` (`IdleScheduler` / `NativeMain`) are strictly mutually
/// exclusive so a parallel owner calling `wait_for_events` can never enter
/// `epoll_wait` / `Poller::wait` concurrently with `wait_while_era_idle` and
/// steal `EPOLLONESHOT` `timer_fd` / `ControlWake` reader events.
#[test]
fn task222_det_e_backend_poll_guard_mutually_excludes_native_poll_lease() {
    use crate::host_effect::wake::{
        ControlDestination, ControlNudge, ControlWake, ControlWakeOutcome, NativePollOwner,
    };

    let (wake, publisher) = ControlWake::paired();

    // 1. While `IdleScheduler` or `NativeMain` holds `NativePollLease`,
    //    `try_acquire_backend_poll` refuses cleanly without blocking (no AB-BA
    //    deadlock with `NativeMain` reacquiring `WorldTurn`).
    for owner in [NativePollOwner::IdleScheduler, NativePollOwner::NativeMain] {
        let lease = wake
            .try_native_poll(owner)
            .expect("native owner acquires sole NativePollLease");
        assert!(
            wake.try_acquire_backend_poll().is_none(),
            "backend poll must not overlap NativePollLease({owner:?})"
        );
        drop(lease);
    }

    // 2. While `BackendPollGuard` is held, `try_native_poll(IdleScheduler)`
    //    refuses cleanly and records contention so `IdleScheduler` falls back
    //    to `registration.wait(deadline)`. Dropping `BackendPollGuard` then
    //    publishes `ControlNudge::SchedulerReady` to wake `IdleScheduler` out
    //    of condvar fallback so it immediately re-acquires the OS poller.
    let reg = wake
        .arm(ControlDestination::IdleScheduler)
        .expect("arm idle scheduler");
    let guard = wake
        .try_acquire_backend_poll()
        .expect("backend poll acquires guard once leases drop");
    assert!(
        wake.try_native_poll(NativePollOwner::IdleScheduler)
            .is_err(),
        "NativePollLease must not overlap BackendPollGuard"
    );
    assert!(
        reg.poll().is_none(),
        "no nudge before BackendPollGuard drops"
    );
    drop(guard);
    assert_eq!(
        reg.poll(),
        Some(ControlWakeOutcome::ControlReady(
            ControlNudge::SchedulerReady
        )),
        "dropping a contended BackendPollGuard must publish SchedulerReady to wake IdleScheduler"
    );

    // 3. Uncontended `BackendPollGuard` drop does NOT publish a spurious nudge.
    let reg2 = wake
        .arm(ControlDestination::IdleScheduler)
        .expect("re-arm idle scheduler");
    let guard2 = wake
        .try_acquire_backend_poll()
        .expect("uncontended backend poll acquires guard");
    drop(guard2);
    assert!(
        reg2.poll().is_none(),
        "uncontended BackendPollGuard drop must not publish a spurious nudge"
    );

    // 4. Contended `BackendPollGuard` drop MUST NOT downgrade a stronger
    //    already-pending nudge (e.g. `HostClosing`) to `SchedulerReady`.
    let reg3 = wake
        .arm(ControlDestination::IdleScheduler)
        .expect("arm idle scheduler for stronger-nudge check");
    let guard3 = wake
        .try_acquire_backend_poll()
        .expect("acquire backend poll guard");
    assert!(
        wake.try_native_poll(NativePollOwner::IdleScheduler)
            .is_err(),
        "record contention while BackendPollGuard is held"
    );
    let _ = publisher.nudge(ControlDestination::IdleScheduler, ControlNudge::HostClosing);
    drop(guard3);
    assert_eq!(
        reg3.poll(),
        Some(ControlWakeOutcome::ControlReady(ControlNudge::HostClosing)),
        "BackendPollGuard drop must preserve stronger pending nudge without downgrading to SchedulerReady"
    );
}
