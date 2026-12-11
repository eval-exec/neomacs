//! Model (e) (MEDIUM 1 / LOW A): Loom concurrency model that drives the
//! `build.rs`-copied product state-machine primitives from
//! `green/scheduler/main_deadlock_core.rs` (`MainDeadlockSlot`,
//! `MainWaitKind`, `classify_exit_no_runnable`) plus three anchored one-edge
//! mutations of that production file for negative controls.
//!
//! Scope note (LOW A(c)): `build.rs` copies and mutates the product
//! `main_deadlock_core.rs` slot/classifier bodies, while the surrounding
//! `Control.state` mutex + waiter-index protocol (`State::wake_main_locked`,
//! exit/park orchestration) is modeled here. The three production call sites
//! (`wake_locked`, `transfer`, `transfer_era_idle_window`) are directly pinned
//! by unit tests in `green_switch_test.rs` and `green_era_switch_test.rs`.
//!
//! 1. `main_deadlock_core.rs` (real):
//!    - `model_e_finish_main_deadlock_wakes_only_main_and_real_wake_races_cleanly`:
//!      Explores concurrent worker exit (`Control::finish` ->
//!      `classify_exit_no_runnable` + `record`) against a concurrent waker
//!      (e.g., parallel owner `condition-notify`) under `Control.state`.
//!      Models ONLY schedules production can reach: once `record` moves Main
//!      from `Deadlockable -> Runnable` and removes Main from the waiter
//!      index, a later notify finds Main absent from the waiter index (no
//!      impossible post-record waiter-index race). Verifies `closing == false`,
//!      sibling `S` stays blocked, and Main observes either a real wake
//!      (if notify beat finish) or `Deadlock` (if finish beat notify).
//!    - `model_e_stale_verdict_cleared_on_main_fresh_park`:
//!      Verifies `MainDeadlockSlot::clear_on_fresh_park()` clears an unclaimed
//!      verdict before Main parks again and receives a worker's `Wake::Resume`.
//!    - `model_e_real_wake_clears_only_deadlockable_wait`:
//!      Verifies LOW 5: `clear_on_real_wake(Runnable | Other)` preserves a
//!      pending verdict while `clear_on_real_wake(Deadlockable)` clears it.
//! 2. Negative controls built from mutated product `main_deadlock_core_*.rs`:
//!    - `negative_model_e_drop_wake_clear_leaves_verdict_pending`
//!    - `negative_model_e_drop_fresh_park_clear_leaks_stale_verdict`
//!    - `negative_model_e_legacy_closing_shutdown_kills_sibling_and_leaks_closing`

use std::sync::Arc as StdArc;
use std::sync::atomic::{AtomicUsize, Ordering as StdOrdering};

use crate::model_with_bound;
use crate::sync::{Arc, Mutex, PoisonError, mpsc};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Wait {
    Runnable,
    Condition,
    Exited,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Verdict {
    Blocked,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MainResume {
    RealWake,
    Deadlock,
    Shutdown,
}

macro_rules! define_model_e {
    ($mod_name:ident, $product_file:literal) => {
        #[allow(dead_code)]
        mod $mod_name {
            use super::*;

            #[allow(dead_code)]
            mod core {
                include!(concat!(env!("OUT_DIR"), "/", $product_file));
            }
            use core::{
                ExitNoRunnableAction, MainDeadlockSlot, MainWaitKind, classify_exit_no_runnable,
            };

            fn wait_kind(wait: Wait) -> MainWaitKind {
                match wait {
                    Wait::Runnable => MainWaitKind::Runnable,
                    Wait::Condition => MainWaitKind::Deadlockable,
                    Wait::Exited => MainWaitKind::Other,
                }
            }

            struct State {
                closing: bool,
                main_wait: Wait,
                /// Waiter index membership for `Condition`: mirrors production
                /// `set_wait` removing Main from waiter indexes as soon as
                /// Main transitions out of `Wait::Condition`.
                main_in_cv_index: bool,
                sibling_wait: Wait,
                worker_wait: Wait,
                main_deadlock: MainDeadlockSlot<Verdict>,
                main_tx: Option<mpsc::Sender<()>>,
            }

            impl State {
                fn set_main_wait(&mut self, wait: Wait) {
                    self.main_wait = wait;
                    self.main_in_cv_index = wait == Wait::Condition;
                }

                /// Mirrors `Control::wake_locked(state, ThreadKey::Main)`.
                fn wake_main_locked(&mut self) -> bool {
                    if self.main_wait == Wait::Condition {
                        self.main_deadlock
                            .clear_on_real_wake(wait_kind(self.main_wait));
                        self.set_main_wait(Wait::Runnable);
                        true
                    } else {
                        false
                    }
                }
            }

            /// Concurrent worker exit (`Control::finish`) vs concurrent
            /// `condition-notify` targeting Main under `Control.state`,
            /// driving real `classify_exit_no_runnable` + `MainDeadlockSlot`.
            pub(super) fn run_finish_vs_notify() -> (usize, usize, usize) {
                let executions = StdArc::new(AtomicUsize::new(0));
                let deadlock_branch = StdArc::new(AtomicUsize::new(0));
                let real_wake_branch = StdArc::new(AtomicUsize::new(0));

                let e_c = StdArc::clone(&executions);
                let d_c = StdArc::clone(&deadlock_branch);
                let r_c = StdArc::clone(&real_wake_branch);

                model_with_bound(move || {
                    e_c.fetch_add(1, StdOrdering::Relaxed);
                    let (main_tx, main_rx) = mpsc::channel();
                    let state = Arc::new(Mutex::new(State {
                        closing: false,
                        main_wait: Wait::Condition,
                        main_in_cv_index: true,
                        sibling_wait: Wait::Condition,
                        worker_wait: Wait::Runnable,
                        main_deadlock: MainDeadlockSlot::new(),
                        main_tx: Some(main_tx),
                    }));

                    // Thread 1: exiting worker running `Control::finish`.
                    let s_exit = Arc::clone(&state);
                    let t_exit = loom::thread::spawn(move || {
                        let tx = {
                            let mut s = s_exit.lock().unwrap_or_else(PoisonError::into_inner);
                            s.worker_wait = Wait::Exited;
                            // If a real waker already moved Main to Runnable,
                            // pick Main normally with no deadlock verdict.
                            if s.main_wait == Wait::Runnable {
                                s.main_tx.take()
                            } else {
                                match classify_exit_no_runnable(
                                    s.closing,
                                    false,
                                    Some(wait_kind(s.main_wait)),
                                ) {
                                    ExitNoRunnableAction::DeliverMainDeadlock => {
                                        s.wake_main_locked();
                                        s.main_deadlock.record(Verdict::Blocked);
                                        s.main_tx.take()
                                    }
                                    ExitNoRunnableAction::ShutdownAll => {
                                        s.closing = true;
                                        s.set_main_wait(Wait::Runnable);
                                        s.sibling_wait = Wait::Runnable;
                                        s.main_tx.take()
                                    }
                                }
                            }
                        };
                        if let Some(tx) = tx {
                            let _ = tx.send(());
                        }
                    });

                    // Thread 2: concurrent `condition-notify` (e.g., parallel
                    // owner waking Main from the condition waiter index).
                    // Mirrors real `Control`: if Main was already removed from
                    // the waiter index by `finish`'s `record`, this notify is
                    // a no-op rather than an impossible post-record wake.
                    let s_wake = Arc::clone(&state);
                    let t_wake = loom::thread::spawn(move || {
                        let mut s = s_wake.lock().unwrap_or_else(PoisonError::into_inner);
                        if s.main_in_cv_index {
                            s.wake_main_locked();
                        }
                    });

                    main_rx.recv().expect("Main must receive Wake::Resume");
                    let (resume, closing, sibling_wait) = {
                        let mut s = state.lock().unwrap_or_else(PoisonError::into_inner);
                        let res = if s.closing {
                            MainResume::Shutdown
                        } else if s.main_deadlock.take().is_some() {
                            MainResume::Deadlock
                        } else {
                            MainResume::RealWake
                        };
                        (res, s.closing, s.sibling_wait)
                    };

                    t_exit.join().unwrap();
                    t_wake.join().unwrap();

                    assert!(
                        !closing,
                        "deadlock verdict must NOT set closing=true (would leak shutdown to later make-thread)"
                    );
                    assert_eq!(
                        sibling_wait,
                        Wait::Condition,
                        "sibling blocked thread must remain waiting in Wait::Condition"
                    );
                    match resume {
                        MainResume::Deadlock => {
                            d_c.fetch_add(1, StdOrdering::Relaxed);
                        }
                        MainResume::RealWake => {
                            r_c.fetch_add(1, StdOrdering::Relaxed);
                        }
                        MainResume::Shutdown => {
                            panic!("Main must never observe legacy Shutdown");
                        }
                    }
                });

                (
                    executions.load(StdOrdering::Relaxed),
                    deadlock_branch.load(StdOrdering::Relaxed),
                    real_wake_branch.load(StdOrdering::Relaxed),
                )
            }

            /// Stale unclaimed verdict must be cleared when Main starts a fresh
            /// park (`Control::transfer` -> `clear_on_fresh_park()`), so a
            /// worker finishing while Main is `Runnable` returns `RealWake`
            /// instead of falsely triggering `Deadlock`.
            pub(super) fn run_fresh_park_clear() -> usize {
                let executions = StdArc::new(AtomicUsize::new(0));
                let e_c = StdArc::clone(&executions);

                model_with_bound(move || {
                    e_c.fetch_add(1, StdOrdering::Relaxed);
                    let (main_tx, main_rx) = mpsc::channel();
                    let mut initial_slot = MainDeadlockSlot::new();
                    initial_slot.record(Verdict::Blocked);
                    let state = Arc::new(Mutex::new(State {
                        closing: false,
                        main_wait: Wait::Runnable,
                        main_in_cv_index: false,
                        sibling_wait: Wait::Condition,
                        worker_wait: Wait::Runnable,
                        main_deadlock: initial_slot,
                        main_tx: Some(main_tx),
                    }));

                    // Main enters `Control::transfer` for a fresh yield/park:
                    // clears stale `main_deadlock` under `Control.state`, then
                    // hands turn to ready worker W.
                    {
                        let mut s = state.lock().unwrap_or_else(PoisonError::into_inner);
                        s.set_main_wait(Wait::Runnable);
                        s.main_deadlock.clear_on_fresh_park();
                    }

                    // Worker W runs and exits while Main is already Runnable
                    // (zero `wake_locked(Main)` calls), handing `Wake::Resume`
                    // directly back to Main.
                    let s_worker = Arc::clone(&state);
                    let t_worker = loom::thread::spawn(move || {
                        let tx = {
                            let mut s = s_worker.lock().unwrap_or_else(PoisonError::into_inner);
                            s.worker_wait = Wait::Exited;
                            s.main_tx.take()
                        };
                        if let Some(tx) = tx {
                            let _ = tx.send(());
                        }
                    });

                    main_rx.recv().expect("Main receives worker's Wake::Resume");
                    let leaked = {
                        let mut s = state.lock().unwrap_or_else(PoisonError::into_inner);
                        s.main_deadlock.take()
                    };
                    t_worker.join().unwrap();

                    assert!(
                        leaked.is_none(),
                        "stale unclaimed main_deadlock leaked across Main's fresh park!"
                    );
                });

                executions.load(StdOrdering::Relaxed)
            }

            /// LOW 5 + `clear_on_real_wake`: a no-op wake on `Runnable` /
            /// `Other` preserves `MainDeadlockSlot`, whereas a real
            /// `Deadlockable -> Runnable` wake clears it.
            pub(super) fn run_real_wake_clear() {
                model_with_bound(move || {
                    let state = Arc::new(Mutex::new(MainDeadlockSlot::<Verdict>::new()));
                    {
                        let mut s = state.lock().unwrap_or_else(PoisonError::into_inner);
                        s.record(Verdict::Blocked);
                        s.clear_on_real_wake(MainWaitKind::Runnable);
                        assert!(
                            s.is_pending(),
                            "LOW 5: no-op wake on Runnable must preserve pending verdict"
                        );
                        s.clear_on_real_wake(MainWaitKind::Other);
                        assert!(
                            s.is_pending(),
                            "LOW 5: wake on Other (Select/Native) must preserve pending verdict"
                        );
                    }
                    let s_waker = Arc::clone(&state);
                    let t_waker = loom::thread::spawn(move || {
                        let mut s = s_waker.lock().unwrap_or_else(PoisonError::into_inner);
                        s.clear_on_real_wake(MainWaitKind::Deadlockable);
                    });
                    t_waker.join().unwrap();
                    let remaining = state
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .take();
                    assert!(
                        remaining.is_none(),
                        "real Deadlockable -> Runnable wake must clear pending main_deadlock!"
                    );
                });
            }
        }
    };
}

define_model_e!(real_core, "main_deadlock_core.rs");
define_model_e!(
    drop_wake_clear_core,
    "main_deadlock_core_drop_wake_clear.rs"
);
define_model_e!(
    drop_fresh_park_clear_core,
    "main_deadlock_core_drop_fresh_park_clear.rs"
);
define_model_e!(
    always_shutdown_core,
    "main_deadlock_core_always_shutdown.rs"
);

#[test]
fn model_e_finish_main_deadlock_wakes_only_main_and_real_wake_races_cleanly() {
    let (exec, deadlock, real_wake) = real_core::run_finish_vs_notify();
    eprintln!(
        "Model (e1) real main_deadlock_core coverage: executions={exec} deadlock={deadlock} real_wake={real_wake}"
    );
    assert!(exec > 1, "Model (e1) must explore multiple schedules");
    assert!(
        deadlock > 0,
        "Model (e1) must explore finish-before-notify deadlock branch"
    );
    assert!(
        real_wake > 0,
        "Model (e1) must explore notify-before-finish real-wake branch"
    );
}

#[test]
fn model_e_stale_verdict_cleared_on_main_fresh_park() {
    let exec = real_core::run_fresh_park_clear();
    assert!(exec >= 1);
}

#[test]
fn model_e_real_wake_clears_only_deadlockable_wait() {
    real_core::run_real_wake_clear();
}

#[test]
#[should_panic(expected = "real Deadlockable -> Runnable wake must clear pending main_deadlock")]
fn negative_model_e_drop_wake_clear_leaves_verdict_pending() {
    drop_wake_clear_core::run_real_wake_clear();
}

#[test]
#[should_panic(expected = "stale unclaimed main_deadlock leaked across Main's fresh park")]
fn negative_model_e_drop_fresh_park_clear_leaks_stale_verdict() {
    let _ = drop_fresh_park_clear_core::run_fresh_park_clear();
}

#[test]
#[should_panic(expected = "deadlock verdict must NOT set closing=true")]
fn negative_model_e_legacy_closing_shutdown_kills_sibling_and_leaks_closing() {
    let _ = always_shutdown_core::run_finish_vs_notify();
}
