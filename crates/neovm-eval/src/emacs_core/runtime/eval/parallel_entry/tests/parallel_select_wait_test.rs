//! Task #222 regression rows: `sleep-for` / `select-wait` for opt-in parallel
//! owners (`neomacs-make-parallel-thread` in a production parallel era).
//!
//! GNU Emacs has no parallel thread creator, so these rows test Neomacs-internal
//! parallel-owner behavior (preserving GNU's `thread_select` / `post_acquire_global_lock`
//! contract: `thread-signal` does not interrupt `sleep-for` early and is delivered
//! upon reacquiring the turn after the wait).

use crate::emacs_core::eval::green::{SelectClaimRelease, ThreadKey, Wait};
use crate::emacs_core::eval::{Context, ThreadingMode};
use crate::emacs_core::print::print_value;
use std::num::NonZeroU64;
use std::time::{Duration, Instant};

fn green_gen1_context() -> Context {
    let mut ctx =
        Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
    // SAFETY: fresh serial test fixture before any concurrent activity.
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

// =============================================================================
// Step 11 Slice 2 (P2b): Per-fd `waiting_thread` sieve (`FdWaitTable`),
// deletion of unconditional `wake_parallel_selects_locked(..., true)`,
// keyboard arbitration, `LOCAL-ISSUES L907`, and §3.2 `C-g` wakeup.
// =============================================================================

/// P2b Row 4(a): Main-locked process burst causes `wake_count == 0` on parked
/// `Wait::ParallelSelect` (unconditional broadcast is deleted).
#[test]
fn p2b_row4a_main_locked_process_burst_zero_wakes_on_parked_parallel_select() {
    use crate::emacs_core::eval::green::{
        FdKey, FdOwnerLock, ProcessSelectInterest, WaiterInterest,
    };
    use crate::emacs_core::eval::green_select::SelectWakeActivity;

    let mut ctx = green_gen1_context();
    let control = ctx.green_control();
    let w1 = ThreadKey::Worker(NonZeroU64::new(911).unwrap());
    let (wake_w1, _hint) = control.register_parallel(w1);
    let now = Instant::now();
    let far = now + Duration::from_secs(60);
    let proc_id = 7001u64;

    let claim = control.begin_parallel_select_wait(
        w1,
        far,
        WaiterInterest {
            processes: ProcessSelectInterest::Any,
            keyboard: None,
            is_read_char: false,
        },
        &[(proc_id, FdOwnerLock::Thread(ThreadKey::Main.id()))],
    );
    assert!(!claim.already_ready);
    assert_eq!(claim.claimed_count, 0);
    control.reset_parallel_select_wake_counts_for_test();

    // Burst of 64 readiness events on the Main-locked process through BOTH
    // `wake_selects_for_activity` and direct `fd_wait_notify_fd_ready`.
    let burst = SelectWakeActivity::Ready {
        processes: vec![proc_id],
        keyboard_or_notify: false,
        os_signal: false,
    };
    for _ in 0..64 {
        control.wake_selects_for_activity_for_test(now, &burst);
        let target = control.fd_wait_notify_fd_ready(FdKey::Process(proc_id));
        assert_ne!(target, Some(w1));
    }

    assert_eq!(
        control.parallel_select_wake_count_for_test(w1),
        0,
        "Main-locked process burst must cause 0 wakes on parked Wait::ParallelSelect"
    );
    assert!(!wake_w1.is_pending());
    assert_eq!(
        control.wait_of(w1),
        Some(Wait::ParallelSelect { wait_end: far })
    );

    control.unregister_parallel(w1);
    ctx.green_teardown();
}

/// P2b Row 4(b): Unlocked process fd wakes ONLY its single `waiting_thread`
/// (zero broadcast storm across N=4 parked parallel owners), and hands off
/// cleanly when the first waiter exits.
#[test]
fn p2b_row4b_unlocked_process_burst_wakes_strictly_single_waiting_thread() {
    use crate::emacs_core::eval::green::{
        FdKey, FdOwnerLock, ProcessSelectInterest, WaiterInterest,
    };
    use crate::emacs_core::eval::green_select::SelectWakeActivity;

    let mut ctx = green_gen1_context();
    let control = ctx.green_control();
    let now = Instant::now();
    let far = now + Duration::from_secs(60);
    let proc_id = 7002u64;
    let workers: Vec<(ThreadKey, _)> = (921u64..=924)
        .map(|id| {
            let k = ThreadKey::Worker(NonZeroU64::new(id).unwrap());
            let (wake, _hint) = control.register_parallel(k);
            (k, wake)
        })
        .collect();

    let interest = WaiterInterest {
        processes: ProcessSelectInterest::Any,
        keyboard: None,
        is_read_char: false,
    };
    for (idx, (k, _)) in workers.iter().enumerate() {
        let c = control.begin_parallel_select_wait(
            *k,
            far,
            interest,
            &[(proc_id, FdOwnerLock::Unlocked)],
        );
        assert!(!c.already_ready);
        if idx == 0 {
            assert_eq!(
                c.claimed_count, 1,
                "first waiter claims unlocked process fd"
            );
        } else {
            assert_eq!(
                c.claimed_count, 0,
                "subsequent waiters must not steal waiting_thread"
            );
        }
    }
    assert_eq!(
        control
            .fd_wait_entry_for_test(FdKey::Process(proc_id))
            .and_then(|e| e.waiting_thread),
        Some(workers[0].0.id())
    );
    control.reset_parallel_select_wake_counts_for_test();

    // Burst on unlocked `proc_id`: strictly `workers[0]` wakes (`workers[1..4]` stay 0!).
    let burst = SelectWakeActivity::Ready {
        processes: vec![proc_id],
        keyboard_or_notify: false,
        os_signal: false,
    };
    for _ in 0..8 {
        control.wake_selects_for_activity_for_test(now, &burst);
    }
    assert_eq!(control.parallel_select_wake_count_for_test(workers[0].0), 1);
    assert!(workers[0].1.try_take());
    for (k, wake) in &workers[1..] {
        assert_eq!(
            control.parallel_select_wake_count_for_test(*k),
            0,
            "sibling {k:?} must receive 0 wakes (zero broadcast storm)"
        );
        assert!(!wake.is_pending());
        assert_eq!(
            control.wait_of(*k),
            Some(Wait::ParallelSelect { wait_end: far })
        );
    }

    // When `workers[0]` exits select, attested GNU 31.1 `clear_waiting_thread_info()`
    // clears `waiting_thread` to `None` without handing off or waking
    // `workers[1]` early; a readiness burst arriving while `workers[1..4]` are
    // still in their old parked wait (whose masks excluded `proc_id`) latches
    // `ready_pending` + `scheduler_withheld` with 0 wakes (attested R1A).
    // When `workers[1]` enters a fresh select wait, it claims `proc_id`,
    // observes `already_ready == true`, and wakes (0 wakes on `workers[2..4]`).
    control.end_parallel_wait(workers[0].0, SelectClaimRelease::AtSelectExit);
    assert_eq!(
        control
            .fd_wait_entry_for_test(FdKey::Process(proc_id))
            .and_then(|e| e.waiting_thread),
        None
    );
    assert_eq!(control.parallel_select_wake_count_for_test(workers[1].0), 0);
    control.wake_selects_for_activity_for_test(now, &burst);
    let after_burst = control
        .fd_wait_entry_for_test(FdKey::Process(proc_id))
        .unwrap();
    assert_eq!(after_burst.waiting_thread, None);
    assert!(after_burst.ready_pending && after_burst.scheduler_withheld);
    for (k, _) in &workers[1..] {
        assert_eq!(
            control.parallel_select_wake_count_for_test(*k),
            0,
            "R1: already-parked sibling {k:?} must receive 0 wakes on unclaimed fd burst"
        );
    }
    let w1_fresh = control.begin_parallel_select_wait(workers[1].0, far, interest, &[]);
    assert!(
        w1_fresh.already_ready,
        "fresh wait by workers[1] must consume latched ready_pending"
    );
    assert_eq!(
        control
            .fd_wait_entry_for_test(FdKey::Process(proc_id))
            .and_then(|e| e.waiting_thread),
        Some(workers[1].0.id())
    );
    assert!(workers[1].1.try_take());
    for (k, _) in &workers[2..] {
        assert_eq!(control.parallel_select_wake_count_for_test(*k), 0);
    }

    for (k, _) in workers {
        control.unregister_parallel(k);
    }
    ctx.green_teardown();
}

/// P2b Row 4(c): Keyboard fd arbitration — Main in `read_char` holds
/// `FdKey::Keyboard(term_id)`; parallel owner calling `sit-for` /
/// `accept-process-output` cannot steal it and receives 0 keyboard wakes; once
/// Main releases `FdKey::Keyboard(term_id)`, the parallel owner can claim it.
#[test]
fn p2b_row4c_keyboard_arbitration_main_read_char_blocks_parallel_theft() {
    use crate::emacs_core::eval::green::{ProcessSelectInterest, WaiterInterest};
    use crate::emacs_core::eval::green_select::SelectWakeActivity;

    let mut ctx = green_gen1_context();
    let control = ctx.green_control();
    let now = Instant::now();
    let far = now + Duration::from_secs(60);
    let term_id = ctx.active_keyboard_terminal_id();

    let w_sit = ThreadKey::Worker(NonZeroU64::new(931).unwrap());
    let w_acc = ThreadKey::Worker(NonZeroU64::new(932).unwrap());
    let (wake_sit, _) = control.register_parallel(w_sit);
    let (wake_acc, _) = control.register_parallel(w_acc);

    // Main enters `read_char` holding `FdKey::Keyboard(term_id)`.
    let main_claim = control.claim_fd_wait(
        ThreadKey::Main,
        WaiterInterest {
            processes: ProcessSelectInterest::Any,
            keyboard: Some(term_id),
            is_read_char: true,
        },
        &[],
    );
    assert!(main_claim.kbd_is_ours);
    assert_eq!(
        control.fd_wait_keyboard_waiting_thread(term_id),
        Some(ThreadKey::Main)
    );

    // Parallel owner `w_sit` enters `sit-for` (requests keyboard) and `w_acc`
    // enters `accept-process-output` (no keyboard). Neither may steal Main's keyboard.
    let sit_claim = control.begin_parallel_select_wait(
        w_sit,
        far,
        WaiterInterest {
            processes: ProcessSelectInterest::Any,
            keyboard: Some(term_id),
            is_read_char: false,
        },
        &[],
    );
    assert!(!sit_claim.kbd_is_ours);
    assert!(control.fd_wait_kbd_is_held_by_other(w_sit, term_id));
    assert!(!control.fd_wait_kbd_is_owned_by(w_sit, term_id));

    let acc_claim = control.begin_parallel_select_wait(
        w_acc,
        far,
        WaiterInterest {
            processes: ProcessSelectInterest::Any,
            keyboard: None,
            is_read_char: false,
        },
        &[],
    );
    assert!(!acc_claim.kbd_is_ours);
    assert_eq!(
        control.fd_wait_keyboard_waiting_thread(term_id),
        Some(ThreadKey::Main)
    );

    // Keyboard readiness arrives: neither parallel owner wakes.
    control.reset_parallel_select_wake_counts_for_test();
    let kbd_activity = SelectWakeActivity::Ready {
        processes: Vec::new(),
        keyboard_or_notify: true,
        os_signal: false,
    };
    control.wake_selects_for_activity_for_test(now, &kbd_activity);
    assert_eq!(control.parallel_select_wake_count_for_test(w_sit), 0);
    assert_eq!(control.parallel_select_wake_count_for_test(w_acc), 0);
    assert!(!wake_sit.is_pending());
    assert!(!wake_acc.is_pending());

    // Once Main leaves `read_char`, `release_fd_wait(Main)` clears
    // `FdKey::Keyboard(term_id)` to `None` without handing off or waking
    // `w_sit` early (keeping `ready_pending` latched). Keyboard readiness
    // while `w_sit` is still in its old parked wait (which did not claim
    // keyboard) ALSO keeps both `w_sit` and `w_acc` at 0 wakes (R1). When
    // `w_sit` enters a fresh select wait, `w_sit` claims `FdKey::Keyboard(term_id)`
    // (`kbd_is_ours == true`, `already_ready == true`) and wakes (0 wakes on `w_acc`).
    control.release_fd_wait(ThreadKey::Main);
    assert_eq!(control.fd_wait_keyboard_waiting_thread(term_id), None);
    assert!(!wake_sit.is_pending());
    assert_eq!(control.parallel_select_wake_count_for_test(w_sit), 0);
    control.wake_selects_for_activity_for_test(now, &kbd_activity);
    assert_eq!(control.fd_wait_keyboard_waiting_thread(term_id), None);
    assert_eq!(control.parallel_select_wake_count_for_test(w_sit), 0);
    assert_eq!(control.parallel_select_wake_count_for_test(w_acc), 0);
    assert!(!wake_sit.is_pending());
    assert!(!wake_acc.is_pending());

    let sit_fresh = control.begin_parallel_select_wait(
        w_sit,
        far,
        WaiterInterest {
            processes: ProcessSelectInterest::Any,
            keyboard: Some(term_id),
            is_read_char: false,
        },
        &[],
    );
    assert!(sit_fresh.kbd_is_ours);
    assert!(sit_fresh.already_ready);
    assert_eq!(
        control.fd_wait_keyboard_waiting_thread(term_id),
        Some(w_sit)
    );
    assert!(wake_sit.try_take());
    assert_eq!(control.parallel_select_wake_count_for_test(w_acc), 0);

    control.unregister_parallel(w_sit);
    control.unregister_parallel(w_acc);
    ctx.green_teardown();
}

/// P2b Row 4(d) (attested GNU 31.1 R1B1 + R1B2, `src/process.c:1450-1484`):
/// `set-process-thread` updates ONLY `owner_lock` without waking already-parked
/// waiters or evicting an existing `waiting_thread` holder; the newly-admitted
/// thread claims the process on its next select entry (never broadcasting `All`).
#[test]
fn p2b_row4d_set_process_thread_wakes_strictly_new_owner_no_broadcast() {
    use crate::emacs_core::eval::green::{
        FdKey, FdOwnerLock, ProcessSelectInterest, WaiterInterest,
    };

    let mut ctx = green_gen1_context();
    let control = ctx.green_control();
    let far = Instant::now() + Duration::from_secs(60);
    let p1 = 7004u64;
    let p2 = 7005u64;

    let w1 = ThreadKey::Worker(NonZeroU64::new(941).unwrap());
    let w2 = ThreadKey::Worker(NonZeroU64::new(942).unwrap());
    let w3 = ThreadKey::Worker(NonZeroU64::new(943).unwrap());
    let (wake_w1, _) = control.register_parallel(w1);
    let (wake_w2, _) = control.register_parallel(w2);
    let (wake_w3, _) = control.register_parallel(w3);

    let interest = WaiterInterest {
        processes: ProcessSelectInterest::Any,
        keyboard: None,
        is_read_char: false,
    };
    let locks = [
        (p1, FdOwnerLock::Thread(ThreadKey::Main.id())),
        (p2, FdOwnerLock::Thread(ThreadKey::Main.id())),
    ];
    for w in [w1, w2, w3] {
        let c = control.begin_parallel_select_wait(w, far, interest, &locks);
        assert!(!c.already_ready);
        assert_eq!(c.claimed_count, 0);
    }
    control.reset_parallel_select_wake_counts_for_test();

    // 1. Transfer `p1` to `w1` while all three are already parked (R1B1):
    //    NONE of them wakes early; `w1` claims `p1` on its next select entry.
    control.fd_wait_set_process_lock(p1, FdOwnerLock::Thread(w1.id()));
    assert_eq!(control.parallel_select_wake_count_for_test(w1), 0);
    assert_eq!(control.parallel_select_wake_count_for_test(w2), 0);
    assert_eq!(control.parallel_select_wake_count_for_test(w3), 0);
    assert!(!wake_w1.is_pending() && !wake_w2.is_pending() && !wake_w3.is_pending());
    assert_eq!(
        control
            .fd_wait_entry_for_test(FdKey::Process(p1))
            .unwrap()
            .waiting_thread,
        None
    );

    // `w1` enters a fresh wait and claims `p1`; `w2` cannot claim `p1`.
    let c_w2 = control.begin_parallel_select_wait(w2, far, interest, &[]);
    assert_eq!(c_w2.claimed_count, 0);
    let c_w1 = control.begin_parallel_select_wait(w1, far, interest, &[]);
    assert_eq!(c_w1.claimed_count, 1);
    assert_eq!(
        control
            .fd_wait_entry_for_test(FdKey::Process(p1))
            .unwrap()
            .waiting_thread,
        Some(w1.id())
    );

    // 2. Move `p1` lock AWAY from already-parked holder `w1` (R1B2):
    //    must NOT evict `w1`'s `waiting_thread`, and readiness still wakes `w1`.
    control.fd_wait_set_process_lock(p1, FdOwnerLock::Thread(ThreadKey::Main.id()));
    assert_eq!(
        control
            .fd_wait_entry_for_test(FdKey::Process(p1))
            .unwrap()
            .waiting_thread,
        Some(w1.id()),
        "R1B2: set-process-thread must NOT evict an already-parked holder"
    );
    assert_eq!(
        control.fd_wait_notify_fd_ready(FdKey::Process(p1)),
        Some(w1),
        "R1B2: readiness on already-claimed p1 must still wake holder w1"
    );
    assert!(wake_w1.try_take());

    // 3. Unlock `p2` to `Unlocked`: wakes NEITHER already-parked `w2` nor `w3`;
    //    fresh wait by `w2` claims `p2` (never broadcasting All).
    control.end_parallel_wait(w1, SelectClaimRelease::AtSelectExit);
    control.fd_wait_set_process_lock(p2, FdOwnerLock::Unlocked);
    assert_eq!(control.parallel_select_wake_count_for_test(w2), 0);
    assert_eq!(control.parallel_select_wake_count_for_test(w3), 0);
    let _ = control.fd_wait_notify_fd_ready(FdKey::Process(p2));
    assert_eq!(control.parallel_select_wake_count_for_test(w2), 0);
    assert_eq!(control.parallel_select_wake_count_for_test(w3), 0);
    let w2_fresh = control.begin_parallel_select_wait(w2, far, interest, &[]);
    assert!(w2_fresh.already_ready);
    assert_eq!(
        control
            .fd_wait_entry_for_test(FdKey::Process(p2))
            .unwrap()
            .waiting_thread,
        Some(w2.id())
    );
    assert!(wake_w2.try_take());
    assert!(!wake_w3.is_pending());

    control.unregister_parallel(w1);
    control.unregister_parallel(w2);
    control.unregister_parallel(w3);
    ctx.green_teardown();
}

/// P2b Row 4(e) (attested GNU 31.1 R1C, `update_processes_for_thread_death`,
/// `src/process.c:969-989`): Thread death clears the dying thread's claims and
/// unlocks its processes WITHOUT waking already-parked siblings; a fresh wait
/// by `w2` then claims `p1` and consumes any latched readiness.
#[test]
fn p2b_row4e_thread_death_unlocks_and_wakes_parked_parallel_owner() {
    use crate::emacs_core::eval::green::{
        FdKey, FdOwnerLock, ProcessSelectInterest, WaiterInterest,
    };

    let mut ctx = green_gen1_context();
    let control = ctx.green_control();
    let far = Instant::now() + Duration::from_secs(60);
    let p1 = 7006u64;

    let dying = ThreadKey::Worker(NonZeroU64::new(951).unwrap());
    let w2 = ThreadKey::Worker(NonZeroU64::new(952).unwrap());
    let w3 = ThreadKey::Worker(NonZeroU64::new(953).unwrap());
    let (_wake_dying, _) = control.register_parallel(dying);
    let (wake_w2, _) = control.register_parallel(w2);
    let (wake_w3, _) = control.register_parallel(w3);

    let interest = WaiterInterest {
        processes: ProcessSelectInterest::Any,
        keyboard: None,
        is_read_char: false,
    };
    let _ = control.begin_parallel_select_wait(
        dying,
        far,
        interest,
        &[(p1, FdOwnerLock::Thread(dying.id()))],
    );
    let _ = control.begin_parallel_select_wait(w2, far, interest, &[]);
    let _ = control.begin_parallel_select_wait(w3, far, interest, &[]);
    control.reset_parallel_select_wake_counts_for_test();

    control.fd_wait_release_dying_thread(dying.id(), &[p1]);
    assert_eq!(control.parallel_select_wake_count_for_test(w2), 0);
    assert_eq!(control.parallel_select_wake_count_for_test(w3), 0);
    assert!(!wake_w2.is_pending() && !wake_w3.is_pending());
    let entry = control.fd_wait_entry_for_test(FdKey::Process(p1)).unwrap();
    assert_eq!(entry.owner_lock, FdOwnerLock::Unlocked);
    assert_eq!(entry.waiting_thread, None);

    // Readiness arriving while unclaimed latches+withholds without waking old waits.
    assert_eq!(control.fd_wait_notify_fd_ready(FdKey::Process(p1)), None);
    assert_eq!(control.parallel_select_wake_count_for_test(w2), 0);
    assert_eq!(control.parallel_select_wake_count_for_test(w3), 0);

    // Fresh wait by `w2` claims `p1`, consumes the latch, and wakes `w2`.
    let w2_fresh = control.begin_parallel_select_wait(w2, far, interest, &[]);
    assert!(w2_fresh.already_ready);
    assert_eq!(
        control
            .fd_wait_entry_for_test(FdKey::Process(p1))
            .unwrap()
            .waiting_thread,
        Some(w2.id())
    );
    assert!(wake_w2.try_take());
    assert!(!wake_w3.is_pending());

    control.unregister_parallel(dying);
    control.unregister_parallel(w2);
    control.unregister_parallel(w3);
    ctx.green_teardown();
}

/// P2b Row 4(f): Readiness racing the registration window via
/// `set_before_fd_wait_register_hook_for_test` causes zero lost wakeups.
#[test]
fn p2b_row4f_readiness_racing_registration_window_zero_lost_wakeups() {
    use crate::emacs_core::eval::green::{
        FdKey, FdOwnerLock, ProcessSelectInterest, WaiterInterest,
    };

    let mut ctx = green_gen1_context();
    let control = ctx.green_control();
    let far = Instant::now() + Duration::from_secs(60);
    let p1 = 7007u64;

    let w1 = ThreadKey::Worker(NonZeroU64::new(961).unwrap());
    let (wake_w1, _) = control.register_parallel(w1);

    // Register `p1` as a live process (production registers on creation), then
    // arm the forced-window hook right before `claim_for_waiter` publishes
    // `waiting_thread`: fire readiness on `p1` inside the window.
    control.fd_wait_sync_process_lock(p1, FdOwnerLock::Unlocked);
    let control_for_hook = std::sync::Arc::clone(&control);
    control.set_before_fd_wait_register_hook_for_test(Some(Box::new(move || {
        let target = control_for_hook.fd_wait_notify_fd_ready(FdKey::Process(p1));
        assert_eq!(
            target, None,
            "before registration, no waiter is registered yet so readiness latches"
        );
    })));

    let outcome = control.begin_parallel_select_wait(
        w1,
        far,
        WaiterInterest {
            processes: ProcessSelectInterest::Any,
            keyboard: None,
            is_read_char: false,
        },
        &[(p1, FdOwnerLock::Unlocked)],
    );
    assert!(
        outcome.already_ready,
        "claim-before-poll must observe latched readiness from the registration race window"
    );
    assert_eq!(control.wait_of(w1), Some(Wait::ParallelActive));
    assert!(
        wake_w1.try_take(),
        "OwnerWake must be armed immediately so wait_parallel_select never loses the wakeup"
    );

    control.unregister_parallel(w1);
    ctx.green_teardown();
}

/// LOCAL-ISSUES L907: `Control::wake_select_owner` (called by
/// `sieve_locked_readiness`) must wake `Wait::ParallelSelect` as well as
/// Baton `Wait::Select`.
#[test]
fn p2b_l907_wake_select_owner_wakes_parallel_select() {
    let mut ctx = green_gen1_context();
    let control = ctx.green_control();
    let w1 = ThreadKey::Worker(NonZeroU64::new(971).unwrap());
    let (wake_w1, _) = control.register_parallel(w1);
    let far = Instant::now() + Duration::from_secs(60);

    control.begin_parallel_wait(w1, Wait::ParallelSelect { wait_end: far });
    control.reset_parallel_select_wake_counts_for_test();

    control.wake_select_owner(w1);
    assert_eq!(control.wait_of(w1), Some(Wait::ParallelActive));
    assert_eq!(control.parallel_select_wake_count_for_test(w1), 1);
    assert!(wake_w1.try_take());

    control.unregister_parallel(w1);
    ctx.green_teardown();
}

/// P2b §3.2: When Main is idle in `read_char` and `QuitRequest::request()`
/// fires, `Control` immediately wakes parked `Wait::ParallelSelect` owners AND
/// cancels pre-dispatch cancellable `Wait::HostRequest` requests; when Main
/// actively owns keyboard `C-g`, parked parallel owners are NOT woken.
#[test]
fn p2b_s32_cg_wakes_parked_parallel_select_when_main_idle_and_ignores_when_main_owns() {
    let mut ctx = green_gen1_context();
    let control = ctx.green_control();
    let w1 = ThreadKey::Worker(NonZeroU64::new(981).unwrap());
    let (wake_w1, _) = control.register_parallel(w1);
    let far = Instant::now() + Duration::from_secs(60);

    // 1. While Main actively owns keyboard C-g (not idle in read_char),
    //    `quit_requested.request()` must NOT wake parked `Wait::ParallelSelect`.
    control.begin_parallel_wait(w1, Wait::ParallelSelect { wait_end: far });
    control.reset_parallel_select_wake_counts_for_test();
    assert!(control.main_owns_keyboard_quit());
    ctx.quit_requested.request();
    assert_eq!(
        control.parallel_select_wake_count_for_test(w1),
        0,
        "C-g while Main owns keyboard quit must not wake parked parallel owner"
    );
    assert!(!wake_w1.is_pending());
    ctx.quit_requested.clear();

    // 2. While Main is idle in `read_char`, `quit_requested.request()` MUST
    //    immediately wake parked `Wait::ParallelSelect`.
    let prev_idle = ctx.set_read_char_idle_state(true);
    assert!(!control.main_owns_keyboard_quit());
    ctx.quit_requested.request();
    assert_eq!(
        control.parallel_select_wake_count_for_test(w1),
        1,
        "C-g while Main is idle in read_char must wake parked Wait::ParallelSelect immediately"
    );
    assert_eq!(control.wait_of(w1), Some(Wait::ParallelActive));
    assert!(wake_w1.try_take());
    ctx.quit_requested.clear();
    ctx.set_read_char_idle_state(prev_idle);

    control.unregister_parallel(w1);
    ctx.green_teardown();
}

/// P2b §3.2 live end-to-end row: a real `neomacs-make-parallel-thread` parked
/// in `(sleep-for 30)` wakes promptly (< 2s) and catches `(quit)` when `C-g`
/// arrives while Main is idle in `read_char`.
#[test]
fn p2b_s32_live_cg_interrupts_parallel_sleep_for_while_main_idle() {
    let mut ctx = green_gen1_context();
    let ready = eval_printed(
        &mut ctx,
        r#"(progn
             (setq p2b-s32-sleeping nil
                   p2b-s32-result nil)
             (setq p2b-s32-par
                   (neomacs-make-parallel-thread
                    (lambda ()
                      (setq p2b-s32-sleeping t)
                      (setq p2b-s32-result
                            (condition-case nil
                                (progn
                                  (sleep-for 30)
                                  'slept-full)
                              (quit 'caught-quit))))
                    "p2b-s32-par"))
             (while (null p2b-s32-sleeping) (thread-yield))
             (neomacs-thread-parallel-p p2b-s32-par))"#,
    );
    assert_eq!(ready, "t");

    let control = ctx.green_control();
    let park_deadline = Instant::now() + Duration::from_secs(2);
    while !control.parallel_select_state_for_test().0 {
        assert!(
            Instant::now() < park_deadline,
            "parallel owner never entered Wait::ParallelSelect for (sleep-for 30)"
        );
        std::thread::yield_now();
    }

    // Fire `C-g` from another OS thread deterministically once Main parks in
    // `(thread-join p2b-s32-par)` (`!control.main_owns_keyboard_quit()`) while
    // `p2b-s32-par` is still parked in `Wait::ParallelSelect`.
    let control_bg = std::sync::Arc::clone(&control);
    let quit_bg = ctx.quit_requested.clone();
    let sender = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(2);
        while control_bg.main_owns_keyboard_quit() {
            assert!(
                Instant::now() < deadline,
                "Main never entered thread-join wait"
            );
            std::thread::yield_now();
        }
        quit_bg.request();
    });

    let started = Instant::now();
    let joined = eval_printed(
        &mut ctx,
        r#"(progn
             (thread-join p2b-s32-par)
             p2b-s32-result)"#,
    );
    let elapsed = started.elapsed();
    sender.join().expect("C-g sender thread");
    ctx.quit_requested.clear();

    assert_eq!(joined, "caught-quit");
    assert!(
        elapsed < Duration::from_secs(2),
        "C-g must wake parked parallel (sleep-for 30) promptly, elapsed={elapsed:?}"
    );
    ctx.green_teardown();
}

/// Ruling 1 & 7: `notify_fd_ready` must never create `FdWaitTable` entries for
/// unknown/removed pids, and `remove_process` clears all entries back to 0.
#[test]
fn p2b_r1_unknown_pid_never_leaks_and_remove_clears_entries() {
    use crate::emacs_core::eval::green::{FdKey, FdOwnerLock};

    let mut ctx = green_gen1_context();
    let control = ctx.green_control();
    let baseline = control.fd_wait_process_entry_count_for_test();

    // Unknown pids must never allocate entries in `FdWaitTable`.
    for pid in 90_000..90_100u64 {
        assert_eq!(control.fd_wait_notify_fd_ready(FdKey::Process(pid)), None);
    }
    assert_eq!(control.fd_wait_process_entry_count_for_test(), baseline);

    // Syncing 1000 processes and removing them returns table size to baseline.
    for pid in 50_000..51_000u64 {
        control.fd_wait_sync_process_lock(pid, FdOwnerLock::Unlocked);
    }
    assert_eq!(
        control.fd_wait_process_entry_count_for_test(),
        baseline + 1000
    );
    for pid in 50_000..51_000u64 {
        control.fd_wait_remove_process(pid);
        // Post-removal readiness must never resurrect the entry.
        assert_eq!(control.fd_wait_notify_fd_ready(FdKey::Process(pid)), None);
    }
    assert_eq!(control.fd_wait_process_entry_count_for_test(), baseline);
    ctx.green_teardown();
}

/// Ruling 5: Main claiming `FdKey::Keyboard(term)` preempts a non-Main
/// `sit-for` holder so a background worker looping on `sit-for` can never hold
/// keyboard ownership away from Main.
#[test]
fn p2b_r5_main_keyboard_preempts_worker_sit_for_claim() {
    use crate::emacs_core::eval::green::{ProcessSelectInterest, WaiterInterest};

    let mut ctx = green_gen1_context();
    let control = ctx.green_control();
    let far = Instant::now() + Duration::from_secs(60);
    let term_id = ctx.active_keyboard_terminal_id();

    let w1 = ThreadKey::Worker(NonZeroU64::new(981).unwrap());
    let (_wake_w1, _) = control.register_parallel(w1);

    let sit_for_interest = WaiterInterest {
        processes: ProcessSelectInterest::Any,
        keyboard: Some(term_id),
        is_read_char: false,
    };
    let worker_claim = control.begin_parallel_select_wait(w1, far, sit_for_interest, &[]);
    assert!(worker_claim.kbd_is_ours);
    assert_eq!(control.fd_wait_keyboard_waiting_thread(term_id), Some(w1));

    // Main entering `read_char` (or any keyboard wait) must immediately preempt
    // the non-Main `sit-for` worker's keyboard claim.
    let main_claim = control.claim_fd_wait(
        ThreadKey::Main,
        WaiterInterest {
            processes: ProcessSelectInterest::Any,
            keyboard: Some(term_id),
            is_read_char: true,
        },
        &[],
    );
    assert!(main_claim.kbd_is_ours);
    assert_eq!(
        control.fd_wait_keyboard_waiting_thread(term_id),
        Some(ThreadKey::Main)
    );

    control.release_fd_wait(ThreadKey::Main);
    control.unregister_parallel(w1);
    ctx.green_teardown();
}

/// Ruling 7 & Low (targeted control nudges): `SelectWakeActivity::ControlWake`
/// (`HostAttached` / `HostServiceReady` / `MainMailboxReady`) must NOT wake
/// unrelated parked `Wait::ParallelSelect` waiters, while
/// `SelectWakeActivity::Fallback` (cancellation / closure / poller error) MUST
/// wake all registered `Wait::ParallelSelect` waiters so they never sleep on a
/// ~365-day fallback deadline.
#[test]
fn p2b_r7_control_or_fallback_wakes_registered_parallel_waiters() {
    use crate::emacs_core::eval::green::{ProcessSelectInterest, WaiterInterest};
    use crate::emacs_core::eval::green_select::SelectWakeActivity;

    let mut ctx = green_gen1_context();
    let control = ctx.green_control();
    let far = Instant::now() + Duration::from_secs(365 * 86_400);

    let w1 = ThreadKey::Worker(NonZeroU64::new(982).unwrap());
    let (wake_w1, _) = control.register_parallel(w1);
    let _ = control.begin_parallel_select_wait(
        w1,
        far,
        WaiterInterest {
            processes: ProcessSelectInterest::Any,
            keyboard: None,
            is_read_char: false,
        },
        &[],
    );
    assert_eq!(
        control.wait_of(w1),
        Some(Wait::ParallelSelect { wait_end: far })
    );

    // Targeted control nudges wake ONLY the scheduler loop, never unrelated
    // FdWaitTable selectors.
    control.wake_selects_for_activity_for_test(Instant::now(), &SelectWakeActivity::ControlWake);
    assert_eq!(
        control.wait_of(w1),
        Some(Wait::ParallelSelect { wait_end: far }),
        "ControlWake must not broadcast-wake parked ParallelSelect waiters"
    );
    assert!(!wake_w1.try_take());

    // Genuine fallback (cancellation/closure/poller error) wakes all registered
    // waiters immediately.
    control.wake_selects_for_activity_for_test(Instant::now(), &SelectWakeActivity::Fallback);
    assert_eq!(control.wait_of(w1), Some(Wait::ParallelActive));
    assert!(wake_w1.try_take());

    control.unregister_parallel(w1);
    ctx.green_teardown();
}

/// Ruling 8 & D4 (`#21990`):
/// (a) Nested `claim_for_waiter` by the same thread `w1` keeps `w1`'s own
///     still-admitted `waiting_thread` claims instead of handing them off to
///     sibling `w2` (matching GNU `compute_input_wait_mask`, `src/process.c:597-603`).
/// (b) When `w1` exits a wait (`release_fd_wait`, matching attested GNU Emacs
///     31.1 `clear_waiting_thread_info()`, `src/process.c:682-692`), ALL of
///     `w1`'s claims clear to `None` without handing off to or waking parked
///     sibling `w2`, while preserving `ready_pending` and `scheduler_withheld`
///     so the next wait that claims the fd consumes the latch and re-arms it.
#[test]
fn p2b_r8_reentrant_claim_delivers_sibling_handoff_wakeups() {
    use crate::emacs_core::eval::green::{
        FdKey, FdOwnerLock, ProcessSelectInterest, WaiterInterest,
    };

    let mut ctx = green_gen1_context();
    let control = ctx.green_control();
    let far = Instant::now() + Duration::from_secs(60);
    let p1 = 7088u64;
    let p2 = 7089u64;
    control.fd_wait_sync_process_lock(p1, FdOwnerLock::Unlocked);
    control.fd_wait_sync_process_lock(p2, FdOwnerLock::Unlocked);

    let w1 = ThreadKey::Worker(NonZeroU64::new(983).unwrap());
    let w2 = ThreadKey::Worker(NonZeroU64::new(984).unwrap());
    let (_wake_w1, _) = control.register_parallel(w1);
    let (wake_w2, _) = control.register_parallel(w2);

    let any_interest = WaiterInterest {
        processes: ProcessSelectInterest::Any,
        keyboard: None,
        is_read_char: false,
    };

    // W1 claims `p1` and `p2`, then W2 parks interested in `Any` (claims neither).
    let _ = control.begin_parallel_select_wait(w1, far, any_interest, &[]);
    let _ = control.begin_parallel_select_wait(w2, far, any_interest, &[]);
    assert_eq!(
        control
            .fd_wait_entry_for_test(FdKey::Process(p1))
            .unwrap()
            .waiting_thread,
        Some(w1.id())
    );
    assert_eq!(
        control
            .fd_wait_entry_for_test(FdKey::Process(p2))
            .unwrap()
            .waiting_thread,
        Some(w1.id())
    );
    assert_eq!(
        control.wait_of(w2),
        Some(Wait::ParallelSelect { wait_end: far })
    );

    // Part (a) — D4: Nested `claim_fd_wait` by W1 (e.g. a process filter
    // calling `accept-process-output` while W1 already holds `p1`/`p2`) MUST
    // keep W1's own `waiting_thread` claims and NOT hand them off to W2.
    let nested = control.claim_fd_wait(w1, any_interest, &[]);
    assert_eq!(nested.claimed_count, 2);
    assert_eq!(
        control
            .fd_wait_entry_for_test(FdKey::Process(p1))
            .unwrap()
            .waiting_thread,
        Some(w1.id()),
        "D4: nested wait by W1 must retain W1's own waiting_thread on p1"
    );
    assert_eq!(
        control
            .fd_wait_entry_for_test(FdKey::Process(p2))
            .unwrap()
            .waiting_thread,
        Some(w1.id()),
        "D4: nested wait by W1 must retain W1's own waiting_thread on p2"
    );
    assert_eq!(
        control.wait_of(w2),
        Some(Wait::ParallelSelect { wait_end: far }),
        "W2 must remain parked when W1 retains its claims"
    );
    assert!(!wake_w2.try_take());

    // Part (b1) — D4 / B2 (`#22312`, `#22368`, attested GNU Emacs 31.1
    // `src/process.c:5265-5268, 5372, 682-692`): `p1` has `ready_pending`
    // latched while W1 holds it. W1 enters a nested wait targeting `p2` with
    // `just_this_one = true`, and then narrows to `sleep_only()`:
    //   1. WHILE the nested wait is active, `compute_*_wait_mask` / JTO
    //      `FD_SET` never clears existing `waiting_thread` claims, so `p1`
    //      stays claimed by W1 and W2 stays parked & unwoken;
    //   2. on EXIT of the nested wait (`release_fd_wait(w1)` -> GNU
    //      `clear_waiting_thread_info`), ALL of W1's claims (`p1` and `p2`)
    //      clear to `None` WITHOUT handing off to or waking parked W2, while
    //      preserving `ready_pending` and `scheduler_withheld` on `p1`;
    //   3. a subsequent outer `release_fd_wait(w1)` is a clean idempotent
    //      no-op, and when W1's outer wait loops to its next iteration
    //      (`begin_parallel_select_wait`), W1 re-claims `p1` and `p2`,
    //      consumes `p1`'s `ready_pending` latch (`already_ready == true`),
    //      and clears `scheduler_withheld`!
    control.fd_wait_withhold_claimed_process(p1);
    assert!(
        control
            .fd_wait_entry_for_test(FdKey::Process(p1))
            .unwrap()
            .ready_pending,
        "ready_pending must be latched on p1 before nested wait"
    );
    assert_eq!(
        control.wait_of(w2),
        Some(Wait::ParallelSelect { wait_end: far }),
        "W2 must still be parked before W1 enters nested wait"
    );
    assert!(!wake_w2.try_take());

    // Enter nested wait with narrowed just-this-one target `p2`.
    let jto_p2 = WaiterInterest {
        processes: ProcessSelectInterest::Target {
            target: p2,
            just_this_one: true,
        },
        keyboard: None,
        is_read_char: false,
    };
    let _ = control.claim_fd_wait(w1, jto_p2, &[]);
    assert_eq!(
        control
            .fd_wait_entry_for_test(FdKey::Process(p1))
            .unwrap()
            .waiting_thread,
        Some(w1.id()),
        "D4: nested JTO wait targeting p2 must keep W1's outer claim on p1 while active"
    );
    assert_eq!(
        control.wait_of(w2),
        Some(Wait::ParallelSelect { wait_end: far }),
        "D4: W2 must stay parked during W1's nested JTO wait"
    );
    assert!(!wake_w2.try_take());

    // Narrow to `sleep_only()` — outer claim `p1` still stays on W1 while active.
    let _ = control.claim_fd_wait(w1, WaiterInterest::sleep_only(), &[]);
    assert_eq!(
        control
            .fd_wait_entry_for_test(FdKey::Process(p1))
            .unwrap()
            .waiting_thread,
        Some(w1.id()),
        "D4: nested sleep_only wait must keep W1's outer claim on p1 while active"
    );
    assert_eq!(
        control.wait_of(w2),
        Some(Wait::ParallelSelect { wait_end: far }),
        "D4: W2 must stay parked during W1's nested sleep_only wait"
    );
    assert!(!wake_w2.try_take());

    // Exit the nested wait: GNU `clear_waiting_thread_info()` clears ALL of
    // W1's claims (`p1` and `p2`) to `None`, keeps parked W2 asleep, and
    // preserves `ready_pending` + `scheduler_withheld` on `p1`.
    control.release_fd_wait(w1);
    let p1_cleared = control.fd_wait_entry_for_test(FdKey::Process(p1)).unwrap();
    assert_eq!(
        p1_cleared.waiting_thread, None,
        "B2 GNU clear_waiting_thread_info: exiting nested wait must clear W1's claim on p1 to None"
    );
    assert!(
        p1_cleared.ready_pending && p1_cleared.scheduler_withheld,
        "B2: clear-only release must preserve ready_pending and scheduler_withheld on p1"
    );
    assert_eq!(
        control
            .fd_wait_entry_for_test(FdKey::Process(p2))
            .unwrap()
            .waiting_thread,
        None,
    );
    assert_eq!(
        control.wait_of(w2),
        Some(Wait::ParallelSelect { wait_end: far }),
        "B2: parked sibling W2 must stay asleep on W1's wait exit"
    );
    assert!(
        !wake_w2.try_take(),
        "B2: W2's OwnerWake must NOT be signaled on W1's wait exit"
    );

    // Calling `release_fd_wait(w1)` again when the enclosing outer wait exits
    // without re-claiming is an idempotent no-op.
    control.release_fd_wait(w1);
    assert_eq!(
        control
            .fd_wait_entry_for_test(FdKey::Process(p1))
            .unwrap()
            .waiting_thread,
        None,
    );

    // W1's outer wait loops to its next iteration (`begin_parallel_select_wait`):
    // it re-claims `p1` and `p2`, consumes `p1`'s `ready_pending` latch
    // (`already_ready == true`), and clears `scheduler_withheld`!
    let reclaimed = control.begin_parallel_select_wait(w1, far, any_interest, &[]);
    assert_eq!(reclaimed.claimed_count, 2);
    assert!(
        reclaimed.already_ready,
        "B2: outer wait re-claim must observe latched ready_pending on p1"
    );
    let p1_reclaimed = control.fd_wait_entry_for_test(FdKey::Process(p1)).unwrap();
    assert_eq!(p1_reclaimed.waiting_thread, Some(w1.id()));
    assert!(!p1_reclaimed.ready_pending && !p1_reclaimed.scheduler_withheld);

    // Part (b2) — `release_fd_wait(w1)` with latched `ready_pending` on `p2`
    // clears `p2` to `None` while keeping `w2` parked; a fresh wait by `w2`
    // (or `w1`) then claims `p2` with `already_ready == true` and clears
    // `scheduler_withheld`.
    control.fd_wait_withhold_claimed_process(p2);
    assert!(
        control
            .fd_wait_entry_for_test(FdKey::Process(p2))
            .unwrap()
            .ready_pending
    );
    assert_eq!(
        control.wait_of(w2),
        Some(Wait::ParallelSelect { wait_end: far })
    );
    assert!(!wake_w2.try_take());
    control.release_fd_wait(w1);
    let p2_cleared = control.fd_wait_entry_for_test(FdKey::Process(p2)).unwrap();
    assert_eq!(p2_cleared.waiting_thread, None);
    assert!(p2_cleared.ready_pending && p2_cleared.scheduler_withheld);
    assert_eq!(
        control.wait_of(w2),
        Some(Wait::ParallelSelect { wait_end: far }),
        "B2: release_fd_wait must NOT wake already-parked sibling W2"
    );
    assert!(!wake_w2.try_take());
    let w2_fresh = control.begin_parallel_select_wait(w2, far, any_interest, &[]);
    assert!(w2_fresh.already_ready);
    assert_eq!(
        control
            .fd_wait_entry_for_test(FdKey::Process(p2))
            .unwrap()
            .waiting_thread,
        Some(w2.id())
    );
    assert!(
        !control
            .fd_wait_entry_for_test(FdKey::Process(p2))
            .unwrap()
            .scheduler_withheld
    );
    assert!(wake_w2.try_take());
    control.release_fd_wait(w2);

    control.unregister_parallel(w1);
    control.unregister_parallel(w2);
    ctx.green_teardown();
}

/// R1 (`#21990`): Calling `fd_wait_set_process_lock` (`set-process-thread`) on
/// a deleted/removed process must NOT recreate a leaked `FdWaitTable` entry.
#[test]
fn p2b_r1_deleted_process_set_process_lock_does_not_leak_entry() {
    use crate::emacs_core::eval::green::{FdKey, FdOwnerLock};

    let mut ctx = green_gen1_context();
    let control = ctx.green_control();
    let baseline = control.fd_wait_process_entry_count_for_test();
    let pid = 7099u64;

    control.fd_wait_sync_process_lock(pid, FdOwnerLock::Thread(0));
    assert_eq!(control.fd_wait_process_entry_count_for_test(), baseline + 1);

    control.fd_wait_remove_process(pid);
    assert_eq!(control.fd_wait_process_entry_count_for_test(), baseline);
    assert!(
        control
            .fd_wait_entry_for_test(FdKey::Process(pid))
            .is_none()
    );

    // Simulate `(set-process-thread deleted-proc ...)` after deactivation.
    control.fd_wait_set_process_lock(pid, FdOwnerLock::Thread(42));
    control.fd_wait_set_process_lock(pid, FdOwnerLock::Unlocked);
    assert_eq!(
        control.fd_wait_process_entry_count_for_test(),
        baseline,
        "set_process_lock on removed process must not recreate FdWaitTable entry"
    );
    assert!(
        control
            .fd_wait_entry_for_test(FdKey::Process(pid))
            .is_none()
    );

    ctx.green_teardown();
}

/// D1 & D3 (`#21990`):
/// (a) D1: `SchedulerWithholdTable::withhold_processes` deletes writable-only
///     and read+write descriptors from the OS poller (preventing `:nowait`
///     connect `EPOLLOUT` busy-spins) and `rearm_processes` restores them.
/// (b) D3: Per-pid monotonic sequence survives `unregister_fd` / `register_fd`
///     (e.g. socket replacement / TLS upgrade): `withhold(10)` -> `unregister`
///     -> `rearm(11)` -> `register(new_fd)` -> late stale `withhold(10)` MUST
///     be discarded so `new_fd` stays armed and wakes `poller.wait`, and
///     `remove_process(pid)` clears the per-pid sequence cleanly.
#[cfg(unix)]
#[test]
fn p2b_d1_d3_withhold_writable_and_reregister_stale_seq_never_strands_fd() {
    use crate::emacs_core::eval::data::process_state::SchedulerWithholdTable;
    use std::io::Write;
    use std::os::fd::AsRawFd;

    let poller = polling::Poller::new().expect("create poller");
    let table = SchedulerWithholdTable::new();
    let pid = 8123u64;

    // Part (a) — D1: writable-only fd (like a `:nowait` connecting socket) is
    // immediately writable on a fresh pipe writer; withholding MUST delete it
    // so `poller.wait` returns 0 events, and re-arming MUST restore it.
    let (_r_w, w_w) = os_pipe::pipe().expect("pipe for writable test");
    let w_raw = w_w.as_raw_fd();
    let write_ev = polling::Event::writable(pid as usize);
    unsafe {
        poller
            .add_with_mode(&w_w, write_ev, polling::PollMode::Level)
            .expect("add writable fd");
    }
    table.register_fd(pid, w_raw, write_ev, polling::PollMode::Level);

    let mut events = polling::Events::new();
    poller
        .wait(&mut events, Some(Duration::from_millis(50)))
        .expect("initial writable wait");
    assert!(
        events.iter().any(|e| e.key == pid as usize && e.writable),
        "fresh pipe writer must be immediately writable before withhold"
    );

    table.withhold_processes(&poller, &[(pid, 1)]);
    assert!(table.is_fd_withheld_for_test(pid, w_raw));
    events.clear();
    poller
        .wait(&mut events, Some(Duration::from_millis(20)))
        .expect("withheld writable wait");
    assert!(
        events.is_empty(),
        "D1: withheld writable fd must NOT fire EPOLLOUT (got {} events)",
        events.len()
    );

    table.rearm_processes(&poller, &[(pid, 2)]);
    assert!(!table.is_fd_withheld_for_test(pid, w_raw));
    events.clear();
    poller
        .wait(&mut events, Some(Duration::from_millis(50)))
        .expect("rearmed writable wait");
    assert!(
        events.iter().any(|e| e.key == pid as usize && e.writable),
        "D1: re-armed writable fd must resume reporting writable readiness"
    );
    table.unregister_fd(pid, w_raw);
    let _ = poller.delete(&w_w);

    // Part (b) — D3: per-pid monotonic seq survives unregister_fd / register_fd.
    let pid2 = 8124u64;
    let (r1, _w1) = os_pipe::pipe().expect("pipe 1");
    let (r2, mut w2) = os_pipe::pipe().expect("pipe 2");
    let r1_raw = r1.as_raw_fd();
    let r2_raw = r2.as_raw_fd();
    let ev2 = polling::Event::all(pid2 as usize);

    unsafe {
        poller
            .add_with_mode(&r1, ev2, polling::PollMode::Level)
            .expect("add r1");
    }
    table.register_fd(pid2, r1_raw, ev2, polling::PollMode::Level);
    table.withhold_processes(&poller, &[(pid2, 10)]);
    assert!(table.is_fd_withheld_for_test(pid2, r1_raw));
    assert_eq!(table.pid_seq_for_test(pid2), Some(10));

    // Unregister old fd; pid_seq must survive!
    table.unregister_fd(pid2, r1_raw);
    let _ = poller.delete(&r1);
    assert_eq!(table.pid_seq_for_test(pid2), Some(10));

    // Newer re-arm (seq 11) arrives while fd is temporarily unregistered;
    // pid_seq MUST still advance to 11.
    table.rearm_processes(&poller, &[(pid2, 11)]);
    assert_eq!(table.pid_seq_for_test(pid2), Some(11));

    // Replacement fd is registered.
    unsafe {
        poller
            .add_with_mode(&r2, ev2, polling::PollMode::Level)
            .expect("add r2");
    }
    table.register_fd(pid2, r2_raw, ev2, polling::PollMode::Level);

    // Late stale withhold (seq 10 <= 11) arrives AFTER replacement registration!
    table.withhold_processes(&poller, &[(pid2, 10)]);
    assert!(
        !table.is_fd_withheld_for_test(pid2, r2_raw),
        "D3: stale withhold(10) after rearm(11) + register_fd must be discarded"
    );

    // Confirm replacement fd is live in poller and wakes immediately on data.
    w2.write_all(b"x").expect("write to r2");
    events.clear();
    poller
        .wait(&mut events, Some(Duration::from_millis(50)))
        .expect("wait on r2");
    assert!(
        events.iter().any(|e| e.key == pid2 as usize && e.readable),
        "D3: replacement fd must remain armed and deliver readability"
    );

    // Cleanup via `remove_process` must clear `pid_seq` too, and late
    // withhold/re-arm calls for the removed pid must NOT resurrect `pid_seq` (N1).
    table.unregister_fd(pid2, r2_raw);
    let _ = poller.delete(&r2);
    table.remove_process(pid2);
    assert_eq!(table.pid_seq_for_test(pid2), None);
    table.withhold_processes(&poller, &[(pid2, 99)]);
    table.rearm_processes(&poller, &[(pid2, 100)]);
    assert_eq!(
        table.pid_seq_for_test(pid2),
        None,
        "N1: late withhold/rearm after remove_process must not leak a dead pid_seq entry"
    );
}

/// Ruling 10: `Context::is_main_owner()` uses a typed `ContextRole` fixed at
/// construction rather than mutable World-shared `ThreadManager` state.
#[test]
fn p2b_r10_context_role_fixed_at_construction_independent_of_thread_manager() {
    let mut ctx = green_gen1_context();
    assert!(ctx.is_main_owner());
    let fake_id = ctx.threads.create_thread(
        neovm_value::value::Value::NIL,
        crate::emacs_core::threads::ThreadName::UNNAMED,
    );
    assert_ne!(fake_id, 0);

    // Mutating World-shared `threads.enter_thread(fake_id)` on Main's Context
    // must NOT flip Main's fixed `ContextRole::Main` classification.
    ctx.threads.enter_thread(fake_id);
    assert!(
        ctx.is_main_owner(),
        "Main Context must remain ContextRole::Main regardless of ThreadManager::current_thread_id"
    );
    ctx.threads.enter_thread(0);
    ctx.green_teardown();
}

/// N3, N4, LOW-2 & r8 (`#22070`, `#22312`):
/// - N3: `notify_fd_ready_with` MUST NOT wake a holder whose current registered
///   interest excludes the ready fd (e.g. nested JTO wait targeting `p2` while
///   holding `p1` from an outer wait). Instead it keeps the claim on `w1`,
///   latches `ready_pending = true`, and withholds `p1` on the OS poller.
/// - N4: Detach-refusal rollback or non-select `Mutex`/`Join` waits inside a
///   filter (`end_parallel_wait(w1, SelectClaimRelease::AtWaitExit)`) transition
///   `w1` to `Wait::ParallelActive` WITHOUT releasing `w1`'s `FdWaitTable` claims.
/// - LOW-2: While `w1` is `Wait::ParallelActive` (not parked in select) and has
///   not exited its wait, readiness on `p2` latches + withholds without a no-op
///   wake on `w1`.
/// - r9/B2 (attested GNU 31.1 `clear_waiting_thread_info`, `src/process.c:
///   5265-5268, 5372, 682-692`): exiting ANY wait (`release_fd_wait(w1)`)
///   clears ALL of `w1`'s claims (`p1` and `p2`) to `None` without handing off
///   to or waking parked sibling `w2`, preserving `ready_pending` and
///   `scheduler_withheld` until the next claiming wait re-claims and re-arms.
#[test]
fn p2b_n3_n4_nested_wait_withholds_unwanted_held_fd_and_release_clears_all_claims() {
    use crate::emacs_core::eval::green::{
        FdKey, FdOwnerLock, ProcessSelectInterest, WaiterInterest,
    };

    let mut ctx = green_gen1_context();
    let control = ctx.green_control();
    let far = Instant::now() + Duration::from_secs(60);
    let p1 = 7201u64;
    let p2 = 7202u64;
    control.fd_wait_sync_process_lock(p1, FdOwnerLock::Unlocked);
    control.fd_wait_sync_process_lock(p2, FdOwnerLock::Unlocked);

    let w1 = ThreadKey::Worker(NonZeroU64::new(991).unwrap());
    let w2 = ThreadKey::Worker(NonZeroU64::new(992).unwrap());
    let (wake_w1, _) = control.register_parallel(w1);
    let (wake_w2, _) = control.register_parallel(w2);

    let any_interest = WaiterInterest {
        processes: ProcessSelectInterest::Any,
        keyboard: None,
        is_read_char: false,
    };

    // Outer wait on W1 claims p1 & p2; sibling W2 parks in Any.
    let _ = control.begin_parallel_select_wait(w1, far, any_interest, &[]);
    let _ = control.begin_parallel_select_wait(w2, far, any_interest, &[]);
    assert_eq!(
        control
            .fd_wait_entry_for_test(FdKey::Process(p1))
            .unwrap()
            .waiting_thread,
        Some(w1.id())
    );

    // W1 enters a nested JTO wait targeting p2 only.
    let jto_p2 = WaiterInterest {
        processes: ProcessSelectInterest::Target {
            target: p2,
            just_this_one: true,
        },
        keyboard: None,
        is_read_char: false,
    };
    let _ = control.begin_parallel_select_wait(w1, far, jto_p2, &[]);
    assert_eq!(
        control.wait_of(w1),
        Some(Wait::ParallelSelect { wait_end: far })
    );
    let _ = wake_w1.try_take();

    // N3: `p1` becomes readable while W1 is in nested JTO wait for `p2`.
    // `wake_selects_for_activity` MUST NOT wake W1 (or W2), MUST keep `p1`
    // claimed by W1, MUST latch `ready_pending = true`, and MUST mark
    // `scheduler_withheld = true` so the OS poller does not spin!
    control.wake_selects_for_activity_for_test(
        Instant::now(),
        &crate::emacs_core::eval::green_select::SelectWakeActivity::Ready {
            processes: vec![p1],
            keyboard_or_notify: false,
            os_signal: false,
        },
    );
    let p1_entry = control.fd_wait_entry_for_test(FdKey::Process(p1)).unwrap();
    assert_eq!(
        p1_entry.waiting_thread,
        Some(w1.id()),
        "N3: p1 must stay claimed by W1 during nested JTO wait on p2"
    );
    assert!(
        p1_entry.ready_pending,
        "N3: p1 must latch ready_pending when held by W1 outside current nested interest"
    );
    assert!(
        p1_entry.scheduler_withheld,
        "N3: p1 must be withheld on OS poller during nested wait to prevent spin"
    );
    assert_eq!(
        control.wait_of(w1),
        Some(Wait::ParallelSelect { wait_end: far }),
        "N3: W1 must NOT be woken by p1 while nested wait targets only p2"
    );
    assert!(!wake_w1.try_take(), "N3: W1 OwnerWake must stay quiet");
    assert_eq!(
        control.wait_of(w2),
        Some(Wait::ParallelSelect { wait_end: far }),
        "N3: sibling W2 must stay parked"
    );
    assert!(!wake_w2.try_take(), "N3: W2 OwnerWake must stay quiet");

    // N4: Detach-refusal rollback (`end_parallel_wait(w1, AtWaitExit)`) for
    // `SelectClaimRelease::AtWaitExit` or a non-select `Mutex`/`Join` wait
    // inside a filter resets `Wait::ParallelActive` WITHOUT releasing W1's claims!
    control.end_parallel_wait(w1, SelectClaimRelease::AtWaitExit);
    assert_eq!(control.wait_of(w1), Some(Wait::ParallelActive));
    assert_eq!(
        control
            .fd_wait_entry_for_test(FdKey::Process(p1))
            .unwrap()
            .waiting_thread,
        Some(w1.id()),
        "N4: end_parallel_wait(w1, AtWaitExit) must keep W1's claim on p1"
    );
    assert!(!wake_w2.try_take());

    // LOW-2: while W1 is `Wait::ParallelActive` (before any wait exits),
    // readiness on `p2` MUST latch + withhold instead of doing a no-op wake on
    // W1 (which would spin the idle scheduler while W2 is parked).
    control.wake_selects_for_activity_for_test(
        Instant::now(),
        &crate::emacs_core::eval::green_select::SelectWakeActivity::Ready {
            processes: vec![p2],
            keyboard_or_notify: false,
            os_signal: false,
        },
    );
    let p2_while_active = control.fd_wait_entry_for_test(FdKey::Process(p2)).unwrap();
    assert_eq!(p2_while_active.waiting_thread, Some(w1.id()));
    assert!(
        p2_while_active.ready_pending,
        "LOW-2: readiness while holder is not parked in select must latch ready_pending"
    );
    assert!(
        p2_while_active.scheduler_withheld,
        "LOW-2: readiness while holder is not parked in select must withhold fd on OS poller"
    );
    assert!(
        !wake_w1.try_take(),
        "LOW-2: non-parked holder must not get a no-op wake"
    );
    assert!(!wake_w2.try_take(), "LOW-2: sibling W2 must stay parked");

    // r9/B2 (attested GNU 31.1 `clear_waiting_thread_info`): exiting the nested
    // wait (`release_fd_wait(w1)`) clears BOTH `p1` and `p2` to `None` without
    // waking parked W2, keeping `ready_pending` + `scheduler_withheld` intact
    // (zero spin while unclaimed); W1's outer re-claim then consumes the
    // latches and re-arms both fds!
    control.release_fd_wait(w1);
    let p1_after = control.fd_wait_entry_for_test(FdKey::Process(p1)).unwrap();
    let p2_after = control.fd_wait_entry_for_test(FdKey::Process(p2)).unwrap();
    assert_eq!(p1_after.waiting_thread, None);
    assert_eq!(p2_after.waiting_thread, None);
    assert!(p1_after.ready_pending && p1_after.scheduler_withheld);
    assert!(p2_after.ready_pending && p2_after.scheduler_withheld);
    assert_eq!(
        control.wait_of(w2),
        Some(Wait::ParallelSelect { wait_end: far })
    );
    assert!(!wake_w2.try_take());

    let w1_reclaim = control.begin_parallel_select_wait(w1, far, any_interest, &[]);
    assert!(w1_reclaim.already_ready);
    assert_eq!(w1_reclaim.claimed_count, 2);
    let p1_reclaimed = control.fd_wait_entry_for_test(FdKey::Process(p1)).unwrap();
    let p2_reclaimed = control.fd_wait_entry_for_test(FdKey::Process(p2)).unwrap();
    assert_eq!(p1_reclaimed.waiting_thread, Some(w1.id()));
    assert_eq!(p2_reclaimed.waiting_thread, Some(w1.id()));
    assert!(!p1_reclaimed.ready_pending && !p1_reclaimed.scheduler_withheld);
    assert!(!p2_reclaimed.ready_pending && !p2_reclaimed.scheduler_withheld);
    assert!(wake_w1.try_take());

    control.release_fd_wait(w1);
    control.release_fd_wait(w2);
    control.unregister_parallel(w1);
    control.unregister_parallel(w2);
    ctx.green_teardown();
}

/// P2b r9 (`#22312`, `#22368`): `FdWaitTable::release_waiter` mirrors attested
/// GNU Emacs 31.1 `clear_waiting_thread_info()` (`src/process.c:5265-5268,
/// 5372, 682-692`): one release on nested wait exit clears ALL claims
/// accumulated across outer and nested waits to `None` without handing off to
/// sibling `w2` and keeps `ready_pending` + `scheduler_withheld` intact; a
/// second release is an idempotent no-op; the next claiming wait re-claims,
/// consumes `already_ready`, and emits `rearm_pids` for withheld `p1`.
#[test]
fn p2b_r8_release_waiter_clears_all_outer_and_inner_claims_and_is_idempotent() {
    use crate::emacs_core::eval::green::fd_wait_table::FdWaitTable;
    use crate::emacs_core::eval::green::{
        FdKey, FdOwnerLock, ProcessSelectInterest, WaiterInterest,
    };

    let mut table = FdWaitTable::new();
    let w1 = 101u64;
    let w2 = 102u64;
    let p1 = 501u64;
    let p2 = 502u64;
    let any = WaiterInterest {
        processes: ProcessSelectInterest::Any,
        keyboard: None,
        is_read_char: false,
    };

    table.sync_process_lock(p1, FdOwnerLock::Unlocked);
    table.sync_process_lock(p2, FdOwnerLock::Unlocked);

    // W1 claims p1 in outer wait, then claims p2 in nested wait;
    // W2 is registered on Any (must NOT receive handoff on W1's release).
    let _ = table.claim_for_waiter(w1, any, &[(p1, FdOwnerLock::Unlocked)]);
    let _ = table.claim_for_waiter(
        w1,
        WaiterInterest {
            processes: ProcessSelectInterest::Target {
                target: p2,
                just_this_one: false,
            },
            keyboard: None,
            is_read_char: false,
        },
        &[],
    );
    let _ = table.claim_for_waiter(w2, any, &[]);
    // Latch + withhold p1 while W1 is not parked in select (LOW-2 rule).
    let _ = table.notify_fd_ready_with(FdKey::Process(p1), |w| w != w1);
    assert!(table.entry(FdKey::Process(p1)).unwrap().ready_pending);
    assert!(table.entry(FdKey::Process(p1)).unwrap().scheduler_withheld);

    // Single release on nested wait exit clears BOTH p1 and p2 to `None`
    // without handing off to W2, preserving p1's latch and withhold flag.
    table.release_waiter(w1);
    let p1_after = table.entry(FdKey::Process(p1)).unwrap();
    let p2_after = table.entry(FdKey::Process(p2)).unwrap();
    assert_eq!(p1_after.waiting_thread, None);
    assert_eq!(p2_after.waiting_thread, None);
    assert!(p1_after.ready_pending && p1_after.scheduler_withheld);

    // Second release (when enclosing outer wait later exits without re-claiming)
    // is an idempotent no-op.
    table.release_waiter(w1);
    assert_eq!(
        table.entry(FdKey::Process(p1)).unwrap().waiting_thread,
        None
    );

    // Next claiming wait (W1's enclosing outer wait re-scanning) claims p1 & p2,
    // observes `already_ready == true`, and returns p1 in `rearm_pids`.
    let reclaimed = table.claim_for_waiter(w1, any, &[]);
    assert!(reclaimed.outcome.already_ready);
    assert!(
        reclaimed.rearm_pids.iter().any(|(pid, _)| *pid == p1),
        "r9: outer wait re-claim must re-arm withheld outer fd p1"
    );
    assert_eq!(
        table.entry(FdKey::Process(p1)).unwrap().waiting_thread,
        Some(w1)
    );
    assert_eq!(
        table.entry(FdKey::Process(p2)).unwrap().waiting_thread,
        Some(w1)
    );
}

/// P2b r7 (`#22272` LOW-A):
/// 1. When a Baton waiter claims `p1` (`claim_fd_wait`), readiness arrives and
///    latches+withholds `p1` BEFORE `Control::transfer(Wait::Select)`,
///    `Control::transfer` MUST atomically consume `ready_pending` under the
///    same `Control.state` lock and return `Wake::Turn` immediately instead of
///    parking on a withheld fd.
/// 2. While a waiter holds a native Block-mode guard (`enter_fd_wait_block_mode`),
///    `waiter_parked_in_select` treats it as parked so readiness does NOT
///    withhold its own fd.
#[test]
fn p2b_r7_lowa_baton_transfer_consumes_latched_ready_atomically_and_block_mode_counts_as_parked() {
    use crate::emacs_core::eval::green::{
        FdKey, FdOwnerLock, ProcessSelectInterest, WaiterInterest,
    };

    let mut ctx = green_gen1_context();
    let control = ctx.green_control();
    let p1 = 7911u64;
    let p2 = 7912u64;
    control.fd_wait_sync_process_lock(p1, FdOwnerLock::Unlocked);
    control.fd_wait_sync_process_lock(p2, FdOwnerLock::Unlocked);

    let any = WaiterInterest {
        processes: ProcessSelectInterest::Any,
        keyboard: None,
        is_read_char: false,
    };

    // Part 1: Baton claim -> readiness latches+withholds while Main is still
    // Runnable -> Control::transfer(Wait::Select) consumes latch atomically!
    let claim = control.claim_fd_wait(ThreadKey::Main, any, &[]);
    assert!(!claim.already_ready);
    assert_eq!(
        control.fd_wait_notify_fd_ready(FdKey::Process(p1)),
        None,
        "LOW-2: Main not yet in Wait::Select so readiness latches and withholds p1"
    );
    let latched = control.fd_wait_entry_for_test(FdKey::Process(p1)).unwrap();
    assert!(latched.ready_pending);
    assert!(latched.scheduler_withheld);

    let baton = ctx
        .green_seat()
        .and_then(|s| s.take_baton())
        .expect("Main holds Baton");
    let far = Instant::now() + Duration::from_secs(60);
    let baton = control.transfer_expect_resume_for_test(
        ThreadKey::Main,
        Wait::Select { wait_end: far },
        baton,
    );
    ctx.green_seat().expect("Main seated").install_baton(baton);
    let after_transfer = control.fd_wait_entry_for_test(FdKey::Process(p1)).unwrap();
    assert!(
        !after_transfer.ready_pending,
        "LOW-A: transfer(Wait::Select) must clear consumed ready_pending"
    );
    assert!(
        !after_transfer.scheduler_withheld,
        "LOW-A: transfer(Wait::Select) must re-arm withheld p1"
    );

    // Part 2: Block-mode native wait (`enter_fd_wait_block_mode`) counts as
    // parked in `waiter_parked_in_select` so a dispatcher never withholds p2.
    control.enter_fd_wait_block_mode(ThreadKey::Main);
    assert_eq!(
        control.fd_wait_notify_fd_ready(FdKey::Process(p2)),
        Some(ThreadKey::Main),
        "LOW-A: Block-mode waiter must be recognized as parked"
    );
    assert!(
        !control
            .fd_wait_entry_for_test(FdKey::Process(p2))
            .unwrap()
            .scheduler_withheld
    );
    control.leave_fd_wait_block_mode(ThreadKey::Main);

    control.release_fd_wait(ThreadKey::Main);
    ctx.green_teardown();
}

/// P2b r10 (`#22368`, `#22418` B1 + B2 + R1): `release_waiter`,
/// `set_process_lock`, and unclaimed `notify_fd_ready_with` MUST NEVER transfer
/// `waiting_thread` to or wake any third-party waiter (parked or unparked),
/// preserving `ready_pending` + `scheduler_withheld` untouched; moving a
/// process's lock away from an already-claimed holder does NOT evict it (R1B2).
#[test]
fn p2b_r7_lowb_handoff_to_unparked_recipient_preserves_ready_pending_latch() {
    use crate::emacs_core::eval::green::fd_wait_table::FdWaitTable;
    use crate::emacs_core::eval::green::{
        FdKey, FdOwnerLock, ProcessSelectInterest, WaiterInterest,
    };

    let mut table = FdWaitTable::new();
    let w1 = 10u64;
    let w2 = 20u64;
    let term = 1u64;
    let p1 = 777u64;
    let p2 = 778u64;
    let kbd_interest = WaiterInterest {
        processes: ProcessSelectInterest::Any,
        keyboard: Some(term),
        is_read_char: false,
    };

    // 1. Release on Keyboard(term): W1 holds Keyboard(term) with latched
    //    `ready_pending = true`; W2 is registered for Keyboard(term).
    //    `release_waiter(w1)` MUST leave `waiting_thread == None` and KEEP
    //    `ready_pending = true`.
    let _ = table.claim_for_waiter(w1, kbd_interest, &[]);
    let _ = table.claim_for_waiter(w2, kbd_interest, &[]);
    let _ = table.notify_fd_ready_with(FdKey::Keyboard(term), |_| false);
    assert!(table.entry(FdKey::Keyboard(term)).unwrap().ready_pending);

    table.release_waiter(w1);
    let kbd_entry = table.entry(FdKey::Keyboard(term)).unwrap();
    assert_eq!(
        kbd_entry.waiting_thread, None,
        "B1/B2: release_waiter must clear waiting_thread to None and never hand off"
    );
    assert!(
        kbd_entry.ready_pending,
        "B1/B2: keyboard ready_pending latch MUST survive release_waiter"
    );

    // 2. `set_process_lock` unlocking p1 while W2 is registered leaves
    //    `waiting_thread == None` and keeps `ready_pending` + `scheduler_withheld`.
    table.sync_process_lock(p1, FdOwnerLock::Thread(w1));
    let _ = table.notify_fd_ready_with(FdKey::Process(p1), |_| false);
    assert!(table.entry(FdKey::Process(p1)).unwrap().ready_pending);
    assert!(table.entry(FdKey::Process(p1)).unwrap().scheduler_withheld);
    table.set_process_lock(p1, FdOwnerLock::Unlocked);
    let p1_entry = table.entry(FdKey::Process(p1)).unwrap();
    assert_eq!(
        p1_entry.waiting_thread, None,
        "R1B1: set_process_lock must NOT transfer waiting_thread to W2"
    );
    assert!(p1_entry.ready_pending);
    assert!(p1_entry.scheduler_withheld);

    // 3. `notify_fd_ready_with` on unclaimed p1 while W2 is parked (`|_| true`)
    //    MUST NOT hand off p1 to W2 or wake W2 (R1A): latches + withholds only.
    let res = table.notify_fd_ready_with(FdKey::Process(p1), |_| true);
    assert!(
        res.waiters_to_wake.is_empty(),
        "R1A: notify_fd_ready_with on unclaimed fd must not wake parked W2"
    );
    assert!(res.withhold_seq.is_some());
    assert_eq!(
        table.entry(FdKey::Process(p1)).unwrap().waiting_thread,
        None
    );

    // 4. `set_process_lock` moving p2's lock away from existing holder W1 does
    //    NOT evict W1's claim (R1B2).
    let _ = table.claim_for_waiter(w1, kbd_interest, &[(p2, FdOwnerLock::Thread(w1))]);
    assert_eq!(
        table.entry(FdKey::Process(p2)).unwrap().waiting_thread,
        Some(w1)
    );
    table.set_process_lock(p2, FdOwnerLock::Thread(w2));
    assert_eq!(
        table.entry(FdKey::Process(p2)).unwrap().waiting_thread,
        Some(w1),
        "R1B2: set_process_lock must NOT evict existing holder W1"
    );
}

/// P2b r9 N5 (`#22368`): `WaitReadingDepthGuard` restores
/// `Context::wait_reading_process_output_depth` via `Drop` across panic unwinds.
#[test]
fn p2b_r9_n5_wait_reading_depth_guard_decrements_on_panic_unwind() {
    let mut ctx = green_gen1_context();
    assert_eq!(ctx.wait_reading_process_output_depth, 0);

    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut outer = ctx.enter_wait_reading_process_output_depth();
        assert_eq!(outer.context_mut().wait_reading_process_output_depth, 1);
        let mut inner = outer
            .context_mut()
            .enter_wait_reading_process_output_depth();
        assert_eq!(inner.context_mut().wait_reading_process_output_depth, 2);
        panic!("simulated unwind inside nested wait");
    }));
    assert!(caught.is_err());
    assert_eq!(
        ctx.wait_reading_process_output_depth, 0,
        "N5: WaitReadingDepthGuard Drop must restore depth to 0 across panic unwind"
    );
    ctx.green_teardown();
}
