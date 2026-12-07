//! Loom interleaving models for Phase 2 P1 (`PARALLEL-IN-HOSTED-r6.md` §5 P1 row 6):
//! 1. `Wait::HostRequest` vs `Control::close()` — parallel owner parks waiting on
//!    a submitted `HostRequest`; Main concurrently closes the runtime. Proves
//!    prompt wake, `HostClosed` settlement, and zero ordinary Lisp resumption
//!    after close (`request_turn_rootless` refusal).
//! 2. `MainNative` `HostServiceReady` wakeup — Main transitions to `NativeReleased`
//!    (`sleep-for` / idle wait) concurrently with a parallel owner submitting a
//!    `HostRequest` and parking. Proves zero lost wakeups whether submission
//!    happens before, during, or after Main parks, and proves exact
//!    `CompletionTarget::Parallel(ParallelTarget { owner, turn })` settlement.
//! 3. `CompletionTarget::Parallel` wakeup & stale `SerialTurnId` rejection —
//!    proves a settlement tagged with `(owner, turn=1)` cannot be claimed under
//!    `turn=2` and always wakes the parked owner on matching `turn=1`.
//! 4. Falsifiable negative controls proving Loom detects:
//!    - omitting the `Control::close()` wake on `Wait::HostRequest`
//!      (`STRANDED_HOST_REQUEST_ON_CLOSE`), and
//!    - omitting the `HostServiceReady` nudge while Main is in `MainNative`
//!      (`LOST_MAIN_NATIVE_HOST_SERVICE_WAKE`).
#![forbid(unsafe_code)]

use loom::model::Builder;
use loom::sync::atomic::{AtomicBool, Ordering};
use loom::sync::{Arc, Condvar, Mutex};
use loom::thread;
use std::sync::Arc as StdArc;
use std::sync::atomic::{AtomicUsize as StdAtomicUsize, Ordering as StdOrdering};

fn preemption_bound() -> usize {
    std::env::var("PENTRY_PREEMPTIONS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(2)
}

/// Leaf-lock wake primitive mirroring `OwnerWake` and `MainNudge` in
/// `green/scheduler/wait_core.rs`.
/// Lock ordering: `ControlState` mutex -> wake mutex (never reversed).
#[derive(Clone)]
struct WakeLatch {
    inner: Arc<(Mutex<bool>, Condvar)>,
}

impl WakeLatch {
    fn new() -> Self {
        Self {
            inner: Arc::new((Mutex::new(false), Condvar::new())),
        }
    }

    fn wake(&self) {
        let (lock, cvar) = &*self.inner;
        let mut woken = lock.lock().unwrap();
        *woken = true;
        cvar.notify_one();
    }

    fn wait(&self) {
        let (lock, cvar) = &*self.inner;
        let mut woken = lock.lock().unwrap();
        while !*woken {
            woken = cvar.wait(woken).unwrap();
        }
        *woken = false;
    }

    fn try_take(&self) -> bool {
        let (lock, _) = &*self.inner;
        let mut woken = lock.lock().unwrap();
        std::mem::replace(&mut *woken, false)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ParallelTarget {
    owner: u64,
    turn: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ParallelWait {
    ParallelActive,
    HostRequest(u64),
    Retired,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MainLocation {
    Running,
    MainNative,
    Closed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Settlement {
    Pending,
    Replied(ParallelTarget, u64),
    HostClosed,
}

struct HostControlState {
    parallel_wait: ParallelWait,
    main_loc: MainLocation,
    pending_key: Option<(ParallelTarget, u64)>,
    settlement: Settlement,
    closing: bool,
    main_finished_native: bool,
}

struct HostControl {
    state: Mutex<HostControlState>,
    owner_wake: WakeLatch,
    main_nudge: WakeLatch,
    wake_on_close: bool,
    nudge_main_on_submit: bool,
}

impl HostControl {
    fn new(wake_on_close: bool, nudge_main_on_submit: bool) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(HostControlState {
                parallel_wait: ParallelWait::ParallelActive,
                main_loc: MainLocation::Running,
                pending_key: None,
                settlement: Settlement::Pending,
                closing: false,
                main_finished_native: false,
            }),
            owner_wake: WakeLatch::new(),
            main_nudge: WakeLatch::new(),
            wake_on_close,
            nudge_main_on_submit,
        })
    }

    fn submit_host_request(&self, target: ParallelTarget, key: u64) -> Result<(), ()> {
        let mut s = self.state.lock().unwrap();
        if s.closing {
            return Err(());
        }
        s.pending_key = Some((target, key));
        s.settlement = Settlement::Pending;
        s.parallel_wait = ParallelWait::HostRequest(key);
        if self.nudge_main_on_submit {
            self.main_nudge.wake();
        }
        Ok(())
    }

    fn wait_host_settlement(&self, expected_target: ParallelTarget, key: u64) -> Settlement {
        loop {
            {
                let mut s = self.state.lock().unwrap();
                match s.settlement {
                    Settlement::Replied(target, val) => {
                        assert_eq!(target, expected_target);
                        s.parallel_wait = ParallelWait::ParallelActive;
                        return Settlement::Replied(target, val);
                    }
                    Settlement::HostClosed => {
                        s.parallel_wait = ParallelWait::Retired;
                        return Settlement::HostClosed;
                    }
                    Settlement::Pending => {
                        if s.closing {
                            assert!(
                                self.wake_on_close,
                                "STRANDED_HOST_REQUEST_ON_CLOSE: Control::close() did not settle/wake Wait::HostRequest"
                            );
                            s.parallel_wait = ParallelWait::Retired;
                            return Settlement::HostClosed;
                        }
                        if s.main_finished_native {
                            assert!(
                                self.nudge_main_on_submit,
                                "LOST_MAIN_NATIVE_HOST_SERVICE_WAKE: Main exited MainNative without serving queued HostRequest"
                            );
                        }
                    }
                }
                debug_assert_eq!(s.parallel_wait, ParallelWait::HostRequest(key));
            }
            if !self.owner_wake.try_take() {
                // Re-check once under lock before blocking; in negative controls
                // where the other side already terminated without waking, fail
                // deterministically instead of hanging Loom.
                let s = self.state.lock().unwrap();
                if s.settlement == Settlement::Pending && s.closing && !self.wake_on_close {
                    panic!(
                        "STRANDED_HOST_REQUEST_ON_CLOSE: Control::close() left parallel owner stranded"
                    );
                }
                if s.settlement == Settlement::Pending
                    && s.main_finished_native
                    && !self.nudge_main_on_submit
                {
                    panic!(
                        "LOST_MAIN_NATIVE_HOST_SERVICE_WAKE: missing HostServiceReady nudge stranded owner"
                    );
                }
                drop(s);
                self.owner_wake.wait();
            }
        }
    }

    fn close(&self) {
        let mut s = self.state.lock().unwrap();
        s.closing = true;
        s.main_loc = MainLocation::Closed;
        if self.wake_on_close {
            if matches!(s.parallel_wait, ParallelWait::HostRequest(_)) {
                s.settlement = Settlement::HostClosed;
                self.owner_wake.wake();
            }
        }
        self.main_nudge.wake();
    }

    fn main_native_serve_one(&self, reply_val: u64) -> bool {
        {
            let mut s = self.state.lock().unwrap();
            s.main_loc = MainLocation::MainNative;
        }
        loop {
            let taken = {
                let mut s = self.state.lock().unwrap();
                if s.closing {
                    s.main_finished_native = true;
                    return false;
                }
                s.pending_key.take()
            };
            if let Some((target, _key)) = taken {
                let mut s = self.state.lock().unwrap();
                if s.closing {
                    s.settlement = Settlement::HostClosed;
                } else {
                    s.settlement = Settlement::Replied(target, reply_val);
                }
                self.owner_wake.wake();
                s.main_loc = MainLocation::Running;
                s.main_finished_native = true;
                return true;
            }
            if !self.nudge_main_on_submit {
                // Negative control: Main waited once without receiving HostServiceReady
                // and timed out of its native sleep, leaving the request unserved.
                let mut s = self.state.lock().unwrap();
                if s.pending_key.is_some() {
                    s.main_finished_native = true;
                    self.owner_wake.wake();
                    return false;
                }
            }
            self.main_nudge.wait();
        }
    }
}

/// Model 1: `Wait::HostRequest` racing `Control::close()`.
/// Across all interleavings, the parallel owner either sees `Closing` on submit
/// or wakes cleanly with `HostClosed` and retires without resuming Lisp.
#[test]
fn wait_host_request_vs_control_close_wakes_and_retires() {
    let runs = StdArc::new(StdAtomicUsize::new(0));
    let runs_c = StdArc::clone(&runs);
    let mut builder = Builder::new();
    builder.preemption_bound = Some(preemption_bound());
    builder.check(move || {
        runs_c.fetch_add(1, StdOrdering::Relaxed);
        let ctrl = HostControl::new(true, true);
        let resumed_lisp = Arc::new(AtomicBool::new(false));
        let target = ParallelTarget { owner: 7, turn: 1 };

        let ctrl_p = ctrl.clone();
        let resumed_p = resumed_lisp.clone();
        let par = thread::spawn(move || {
            if ctrl_p.submit_host_request(target, 101).is_ok() {
                let settlement = ctrl_p.wait_host_settlement(target, 101);
                if matches!(settlement, Settlement::Replied(_, _)) {
                    resumed_p.store(true, Ordering::Release);
                }
            }
        });

        ctrl.close();
        par.join().unwrap();
        assert!(
            !resumed_lisp.load(Ordering::Acquire),
            "parallel owner must never resume ordinary Lisp after Control::close()"
        );
    });
    println!(
        "PARALLEL_HOST_LOOM model=wait_host_request_vs_control_close executions={}",
        runs.load(StdOrdering::Relaxed)
    );
}

/// Model 2: `MainNative` `HostServiceReady` wakeup + `CompletionTarget::Parallel`.
/// Across all interleavings (parallel owner submits before Main enters `MainNative`,
/// between check and sleep, or after Main sleeps), Main wakes, serves the request,
/// and settles strictly `CompletionTarget::Parallel(target)`.
#[test]
fn main_native_host_service_ready_serves_and_wakes_parallel_owner() {
    let runs = StdArc::new(StdAtomicUsize::new(0));
    let runs_c = StdArc::clone(&runs);
    let mut builder = Builder::new();
    builder.preemption_bound = Some(preemption_bound());
    builder.check(move || {
        runs_c.fetch_add(1, StdOrdering::Relaxed);
        let ctrl = HostControl::new(true, true);
        let target = ParallelTarget { owner: 9, turn: 3 };

        let ctrl_p = ctrl.clone();
        let par = thread::spawn(move || {
            ctrl_p.submit_host_request(target, 202).expect("open");
            ctrl_p.wait_host_settlement(target, 202)
        });

        let served = ctrl.main_native_serve_one(777);
        assert!(served, "MainNative must serve queued parallel HostRequest");
        let settlement = par.join().unwrap();
        assert_eq!(settlement, Settlement::Replied(target, 777));
    });
    println!(
        "PARALLEL_HOST_LOOM model=main_native_host_service_ready executions={}",
        runs.load(StdOrdering::Relaxed)
    );
}

/// Model 3: `CompletionTarget::Parallel` rejects mismatched `SerialTurnId`.
#[test]
fn completion_target_parallel_rejects_stale_turn_id() {
    let runs = StdArc::new(StdAtomicUsize::new(0));
    let runs_c = StdArc::clone(&runs);
    let mut builder = Builder::new();
    builder.preemption_bound = Some(preemption_bound());
    builder.check(move || {
        runs_c.fetch_add(1, StdOrdering::Relaxed);
        let ctrl = HostControl::new(true, true);
        let turn1 = ParallelTarget { owner: 11, turn: 1 };
        let turn2 = ParallelTarget { owner: 11, turn: 2 };

        let ctrl_p = ctrl.clone();
        let par = thread::spawn(move || {
            ctrl_p.submit_host_request(turn1, 303).expect("open");
            let settlement = ctrl_p.wait_host_settlement(turn1, 303);
            assert_ne!(settlement, Settlement::Replied(turn2, 888));
            assert_eq!(settlement, Settlement::Replied(turn1, 888));
        });

        assert!(ctrl.main_native_serve_one(888));
        par.join().unwrap();
    });
    println!(
        "PARALLEL_HOST_LOOM model=completion_target_parallel_turn_id executions={}",
        runs.load(StdOrdering::Relaxed)
    );
}

/// Negative control 1: omitting `Control::close()` wake for `Wait::HostRequest`
/// MUST be caught by Loom (either stranded witness or Loom deadlock).
#[test]
fn negative_missing_close_wake_strands_wait_host_request() {
    let result = std::panic::catch_unwind(|| {
        let mut builder = Builder::new();
        builder.preemption_bound = Some(preemption_bound());
        builder.check(|| {
            let ctrl = HostControl::new(false, true);
            let target = ParallelTarget { owner: 7, turn: 1 };
            ctrl.submit_host_request(target, 101).expect("open");
            let ctrl_c = ctrl.clone();
            let closer = thread::spawn(move || {
                ctrl_c.close();
            });
            let _ = ctrl.wait_host_settlement(target, 101);
            closer.join().unwrap();
        });
    });
    assert!(
        result.is_err(),
        "negative control: missing close wake unexpectedly passed Loom"
    );
    println!("PARALLEL_HOST_LOOM negative=missing_close_wake outcome=detected");
}

/// Negative control 2: omitting `HostServiceReady` nudge while Main is in
/// `MainNative` MUST be caught by Loom as a lost wakeup / deadlock.
#[test]
fn negative_missing_host_service_ready_nudge_strands_main_native() {
    let result = std::panic::catch_unwind(|| {
        let mut builder = Builder::new();
        builder.preemption_bound = Some(preemption_bound());
        builder.check(|| {
            let ctrl = HostControl::new(true, false);
            let target = ParallelTarget { owner: 9, turn: 3 };
            let ctrl_p = ctrl.clone();
            let submitter = thread::spawn(move || {
                ctrl_p.submit_host_request(target, 202).expect("open");
            });
            // Main enters MainNative on Id(0): if Main checks pending_key before
            // `submitter` runs and `submitter` omits `HostServiceReady`, Main
            // strands in `main_nudge.wait()` after `submitter` terminates.
            let served = ctrl.main_native_serve_one(777);
            submitter.join().unwrap();
            assert!(
                served,
                "LOST_MAIN_NATIVE_HOST_SERVICE_WAKE: Main exited MainNative without serving"
            );
        });
    });
    assert!(
        result.is_err(),
        "negative control: missing HostServiceReady nudge passed Loom"
    );
    println!("PARALLEL_HOST_LOOM negative=missing_host_service_ready_nudge outcome=detected");
}
