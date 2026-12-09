//! Loom model (e): `Control::finish` / `finish_era` Main deadlock verdict vs
//! concurrent real wakes (`wake_locked(ThreadKey::Main)`) and fresh Main parks
//! (`Control::transfer`).
//!
//! Verifies the exact invariants introduced for `#22985`:
//! 1. Recording `main_deadlock` in `finish` / `finish_era` sets `main_deadlock`
//!    and wakes ONLY `ThreadKey::Main`, leaving `closing == false` and sibling
//!    blocked threads waiting (never waking/killing them).
//! 2. Any real wake targeting `ThreadKey::Main` (`wake_locked`) clears
//!    `state.main_deadlock = None` under `Control.state` lock, so a concurrent
//!    real wake supersedes a recorded deadlock verdict before Main claims it.
//! 3. Main starting a fresh park (`transfer`) clears any stale `main_deadlock`
//!    so a prior non-claiming wake cannot poison the next park.
//!
//! Mandatory negative controls:
//! - Dropping the `main_deadlock = None` clear in `wake_locked` fails Loom
//!   (`WITNESS:real_wake_misread_as_deadlock`).
//! - Dropping the `main_deadlock = None` clear at fresh park fails Loom
//!   (`WITNESS:stale_verdict_leaked_into_next_park`).
//! - Falling back to the legacy `closing = true` + wake-all shutdown path fails
//!   Loom (`WITNESS:deadlock_leaked_closing_or_woke_sibling`).

use crate::model_with_bound;
use crate::sync::{Arc, Condvar, Mutex};
use loom::thread;
use std::sync::atomic::{AtomicUsize as StdAtomicUsize, Ordering as StdOrdering};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WaitState {
    Runnable,
    Condition,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MainResumeOutcome {
    ResumedNormally,
    DeadlockVerdict,
}

#[derive(Clone, Copy, Debug, Default)]
struct BugKnobs {
    drop_wake_locked_clear: bool,
    drop_fresh_park_clear: bool,
    legacy_closing_shutdown: bool,
}

struct ControlState {
    main_wait: WaitState,
    sibling_wait: WaitState,
    closing: bool,
    main_deadlock: bool,
    main_woken: bool,
    /// Ground-truth ghost flag: a genuine non-deadlock wake (`RealWaker`)
    /// targeted Main before Main claimed its resume.
    real_wake_delivered: bool,
    /// Ground-truth ghost flag: `Exiter` ran `finish` and recorded a deadlock
    /// verdict while Main was still blocked.
    exiter_recorded_deadlock: bool,
}

struct ControlModel {
    state: Mutex<ControlState>,
    main_cv: Condvar,
    knobs: BugKnobs,
}

impl ControlModel {
    fn new(knobs: BugKnobs) -> Self {
        Self {
            state: Mutex::new(ControlState {
                main_wait: WaitState::Condition,
                sibling_wait: WaitState::Condition,
                closing: false,
                main_deadlock: false,
                main_woken: false,
                real_wake_delivered: false,
                exiter_recorded_deadlock: false,
            }),
            main_cv: Condvar::new(),
            knobs,
        }
    }

    /// Mirrors `Control::wake_locked(state, ThreadKey::Main)`.
    fn wake_main_locked(&self, state: &mut ControlState) {
        if !self.knobs.drop_wake_locked_clear {
            state.main_deadlock = false;
        }
        state.main_wait = WaitState::Runnable;
        state.main_woken = true;
    }

    /// Mirrors `Control::record_main_deadlock_locked` in `finish` / `finish_era`.
    fn exiter_finish(&self) {
        let mut state = self.state.lock().unwrap();
        if state.main_wait == WaitState::Condition && !state.closing {
            if self.knobs.legacy_closing_shutdown {
                state.closing = true;
                state.sibling_wait = WaitState::Runnable;
                state.main_wait = WaitState::Runnable;
                state.main_woken = true;
            } else {
                // `record_main_deadlock_locked`: wake ONLY Main, then set verdict.
                self.wake_main_locked(&mut state);
                state.main_deadlock = true;
                state.exiter_recorded_deadlock = true;
            }
            self.main_cv.notify_all();
        }
    }

    /// Mirrors a real wake targeting Main (`thread-signal` / `condition-notify`
    /// -> `Control::wake_locked(state, ThreadKey::Main)`).
    fn real_wake_main(&self) {
        let mut state = self.state.lock().unwrap();
        state.real_wake_delivered = true;
        self.wake_main_locked(&mut state);
        self.main_cv.notify_all();
    }

    /// Mirrors Main receiving `Wake::Resume` and claiming `main_deadlock` via
    /// `Control::claim_main_deadlock` / `take_main_deadlock`.
    fn main_await_and_claim(&self) -> (MainResumeOutcome, bool, bool, bool, WaitState) {
        let mut state = self.state.lock().unwrap();
        while !state.main_woken {
            state = self.main_cv.wait(state).unwrap();
        }
        let outcome = if state.main_deadlock {
            state.main_deadlock = false;
            MainResumeOutcome::DeadlockVerdict
        } else {
            MainResumeOutcome::ResumedNormally
        };
        (
            outcome,
            state.real_wake_delivered,
            state.exiter_recorded_deadlock,
            state.closing,
            state.sibling_wait,
        )
    }

    /// Mirrors Main starting a fresh park in `Control::transfer`: clears any
    /// stale `main_deadlock` left over from a prior non-claiming wake.
    fn main_start_fresh_park(&self) {
        let mut state = self.state.lock().unwrap();
        state.main_wait = WaitState::Condition;
        state.main_woken = false;
        state.real_wake_delivered = false;
        state.exiter_recorded_deadlock = false;
        if !self.knobs.drop_fresh_park_clear {
            state.main_deadlock = false;
        }
    }
}

fn run_real_wake_vs_finish(knobs: BugKnobs) -> (usize, usize, usize, usize) {
    let executions = std::sync::Arc::new(StdAtomicUsize::new(0));
    let real_before_exiter = std::sync::Arc::new(StdAtomicUsize::new(0));
    let real_superseded_verdict = std::sync::Arc::new(StdAtomicUsize::new(0));
    let deadlock_claimed = std::sync::Arc::new(StdAtomicUsize::new(0));

    let e = std::sync::Arc::clone(&executions);
    let rbe = std::sync::Arc::clone(&real_before_exiter);
    let rsv = std::sync::Arc::clone(&real_superseded_verdict);
    let dc = std::sync::Arc::clone(&deadlock_claimed);

    model_with_bound(move || {
        e.fetch_add(1, StdOrdering::Relaxed);
        let control = Arc::new(ControlModel::new(knobs));

        let c_exit = Arc::clone(&control);
        let exiter = thread::spawn(move || c_exit.exiter_finish());

        let c_wake = Arc::clone(&control);
        let waker = thread::spawn(move || c_wake.real_wake_main());

        let (outcome, real_delivered, exiter_recorded, closing, sib_wait) =
            control.main_await_and_claim();

        exiter.join().unwrap();
        waker.join().unwrap();

        assert!(
            !closing && sib_wait == WaitState::Condition,
            "WITNESS:deadlock_leaked_closing_or_woke_sibling"
        );
        if real_delivered {
            assert_eq!(
                outcome,
                MainResumeOutcome::ResumedNormally,
                "WITNESS:real_wake_misread_as_deadlock"
            );
            if exiter_recorded {
                rsv.fetch_add(1, StdOrdering::Relaxed);
            } else {
                rbe.fetch_add(1, StdOrdering::Relaxed);
            }
        } else {
            assert_eq!(
                outcome,
                MainResumeOutcome::DeadlockVerdict,
                "without real wake, Main must claim exiter's deadlock verdict"
            );
            dc.fetch_add(1, StdOrdering::Relaxed);
        }
    });

    (
        executions.load(StdOrdering::Relaxed),
        real_before_exiter.load(StdOrdering::Relaxed),
        real_superseded_verdict.load(StdOrdering::Relaxed),
        deadlock_claimed.load(StdOrdering::Relaxed),
    )
}

fn run_fresh_park_stale_clear(knobs: BugKnobs) {
    model_with_bound(move || {
        let control = Arc::new(ControlModel::new(knobs));
        // Simulate a stale `main_deadlock` left over from a prior park whose
        // wake was not a plain `Wake::Resume` (e.g. a ServiceTurn path).
        {
            let mut state = control.state.lock().unwrap();
            state.main_deadlock = true;
        }
        // Main enters a fresh park (`Control::transfer`), which must clear the
        // stale verdict before a real wake arrives for this new park.
        control.main_start_fresh_park();

        let c_wake = Arc::clone(&control);
        let waker = thread::spawn(move || c_wake.real_wake_main());
        let (outcome, _, _, _, _) = control.main_await_and_claim();
        waker.join().unwrap();

        assert_eq!(
            outcome,
            MainResumeOutcome::ResumedNormally,
            "WITNESS:stale_verdict_leaked_into_next_park"
        );
    });
}

#[test]
fn model_e_finish_main_deadlock_wakes_only_main_and_real_wake_supersedes() {
    let (exec, rbe, rsv, dc) = run_real_wake_vs_finish(BugKnobs::default());
    eprintln!(
        "Model (e) coverage: executions={exec} real_before_exiter={rbe} \
         real_superseded_verdict={rsv} deadlock_claimed={dc}"
    );
    assert!(exec > 1, "Model (e) must explore multiple interleavings");
    assert!(rbe > 0, "Model (e) must explore real wake before exiter");
    assert!(
        rsv > 0,
        "Model (e) must explore real wake superseding recorded main_deadlock"
    );
    assert!(
        dc > 0,
        "Model (e) must explore Main claiming deadlock verdict before real wake"
    );
}

#[test]
fn model_e_stale_verdict_cleared_on_main_fresh_park() {
    run_fresh_park_stale_clear(BugKnobs::default());
}

#[test]
#[should_panic(expected = "WITNESS:real_wake_misread_as_deadlock")]
fn negative_model_e_drop_wake_locked_clear_misreads_real_wake_as_deadlock() {
    let _ = run_real_wake_vs_finish(BugKnobs {
        drop_wake_locked_clear: true,
        ..BugKnobs::default()
    });
}

#[test]
#[should_panic(expected = "WITNESS:stale_verdict_leaked_into_next_park")]
fn negative_model_e_drop_fresh_park_clear_leaks_stale_verdict() {
    // Also drop `wake_locked` clear so only `transfer`'s fresh-park clear is
    // under test here, ensuring a stale verdict cannot survive into a new park.
    run_fresh_park_stale_clear(BugKnobs {
        drop_wake_locked_clear: true,
        drop_fresh_park_clear: true,
        legacy_closing_shutdown: false,
    });
}

#[test]
#[should_panic(expected = "WITNESS:deadlock_leaked_closing_or_woke_sibling")]
fn negative_model_e_legacy_closing_shutdown_kills_sibling_and_leaks_closing() {
    let _ = run_real_wake_vs_finish(BugKnobs {
        legacy_closing_shutdown: true,
        ..BugKnobs::default()
    });
}
