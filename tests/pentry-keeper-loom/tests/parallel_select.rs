//! Loom interleaving models for Task #222 (`Wait::ParallelSelect`):
//! 1. `wake_selects_at` vs `wait_parallel_select`:
//!    - readiness/deadline fires before the owner parks;
//!    - readiness/deadline fires after the owner parks (with concurrent ordinary
//!      `wake_locked` from `thread-signal` proving no early wake);
//!    - readiness/deadline fires while a second owner holds the Baton (proving
//!      Baton-only `select_index`/`select_keys`/`pick` disjointness).
//! 2. `Control::close()` racing a parked `Wait::ParallelSelect` (proving prompt
//!    retire-by-wake under `E6-P4-I2(a)` and zero ordinary Lisp resumption
//!    after close).
//! 3. Falsifiable negative control proving Loom detects a missing close-wake
//!    arm.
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

/// Leaf-lock `OwnerWake` mirroring `green/scheduler/wait_core.rs`:
/// Lock ordering: `ControlState` mutex -> `OwnerWake` mutex (never reversed).
#[derive(Clone)]
struct OwnerWake {
    inner: Arc<(Mutex<bool>, Condvar)>,
}

impl OwnerWake {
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

    fn clear(&self) {
        let (lock, _) = &*self.inner;
        let mut woken = lock.lock().unwrap();
        *woken = false;
    }

    fn try_take(&self) -> bool {
        let (lock, _) = &*self.inner;
        let mut woken = lock.lock().unwrap();
        std::mem::replace(&mut *woken, false)
    }

    fn wait_until_woken(&self) {
        let (lock, cvar) = &*self.inner;
        let mut woken = lock.lock().unwrap();
        while !*woken {
            woken = cvar.wait(woken).unwrap();
        }
        *woken = false;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Wait {
    ParallelActive,
    ParallelSelect,
    Exited,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OwnerKind {
    Baton,
    Parallel,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BatonWait {
    Runnable,
    Select,
}

struct ControlState {
    parallel_owner: OwnerKind,
    parallel_wait: Wait,
    baton_wait: BatonWait,
    /// Baton-only `select_keys` mirror: tracks which owners are indexed in
    /// `WaitMap::select_keys`. `Wait::ParallelSelect` is non-indexed so every
    /// entry MUST be `OwnerKind::Baton` (never `parallel_owner`).
    baton_select_keys: Vec<OwnerKind>,
    baton_held: bool,
    closing: bool,
}

struct Control {
    state: Mutex<ControlState>,
    wake: OwnerWake,
    allow_close_wake: bool,
}

impl Control {
    fn new(allow_close_wake: bool) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(ControlState {
                parallel_owner: OwnerKind::Parallel,
                parallel_wait: Wait::ParallelActive,
                baton_wait: BatonWait::Runnable,
                baton_select_keys: Vec::new(),
                baton_held: false,
                closing: false,
            }),
            wake: OwnerWake::new(),
            allow_close_wake,
        })
    }

    fn verify_baton_select_disjoint(s: &ControlState) {
        assert!(
            s.baton_select_keys
                .iter()
                .all(|k| *k == OwnerKind::Baton && *k != s.parallel_owner),
            "parallel owner leaked into Baton select_keys: {:?}",
            s.baton_select_keys
        );
    }

    /// Mirrors `WaitMap::index` for a Baton `Wait::Select`.
    fn begin_baton_select(&self) {
        let mut s = self.state.lock().unwrap();
        s.baton_wait = BatonWait::Select;
        if !s.baton_select_keys.contains(&OwnerKind::Baton) {
            s.baton_select_keys.push(OwnerKind::Baton);
        }
        Self::verify_baton_select_disjoint(&s);
    }

    /// Mirrors `Control::begin_parallel_wait(key, Wait::ParallelSelect { .. })`.
    fn begin_parallel_select(&self) {
        let mut s = self.state.lock().unwrap();
        if self.allow_close_wake && s.closing {
            self.wake.wake();
            s.parallel_wait = Wait::ParallelActive;
        } else {
            self.wake.clear();
            s.parallel_wait = Wait::ParallelSelect;
        }
        // Invariant: Wait::ParallelSelect is never indexed in Baton select_keys.
        Self::verify_baton_select_disjoint(&s);
    }

    /// Mirrors `Control::end_parallel_wait(key)`.
    fn end_parallel_wait(&self) {
        let mut s = self.state.lock().unwrap();
        if s.parallel_wait != Wait::Exited {
            s.parallel_wait = Wait::ParallelActive;
        }
    }

    /// Mirrors `Control::wake_locked` for a `Participant::Parallel`.
    fn wake_locked(&self) {
        let mut s = self.state.lock().unwrap();
        match s.parallel_wait {
            Wait::ParallelSelect if self.allow_close_wake && s.closing => {
                s.parallel_wait = Wait::ParallelActive;
                self.wake.wake();
            }
            // Ordinary `thread-signal` (`closing == false`) MUST NOT interrupt
            // `Wait::ParallelSelect` early (`src/thread.c:974-982`).
            Wait::ParallelSelect | Wait::ParallelActive | Wait::Exited => {}
        }
    }

    /// Mirrors `Control::wake_selects_at`: drains Baton `select_keys` first
    /// (verifying every entry is `OwnerKind::Baton`), then wakes
    /// `Wait::ParallelSelect` via `OwnerWake`.
    fn wake_selects_at(&self) {
        let mut s = self.state.lock().unwrap();
        Self::verify_baton_select_disjoint(&s);
        while let Some(kind) = s.baton_select_keys.pop() {
            assert_eq!(kind, OwnerKind::Baton);
            s.baton_wait = BatonWait::Runnable;
        }
        if s.parallel_wait == Wait::ParallelSelect {
            s.parallel_wait = Wait::ParallelActive;
            self.wake.wake();
        }
    }

    /// Mirrors `Control::close()`.
    fn close(&self) {
        let mut s = self.state.lock().unwrap();
        s.closing = true;
        if self.allow_close_wake && s.parallel_wait == Wait::ParallelSelect {
            s.parallel_wait = Wait::ParallelActive;
            self.wake.wake();
        }
    }

    fn is_closing(&self) -> bool {
        self.state.lock().unwrap().closing
    }

    /// Mirrors `Control::wait_parallel_select` (bounded wait modeled with a
    /// cooperative event/close wakeup — no wall-clock sleep under Loom).
    fn wait_parallel_select(&self) {
        loop {
            if self.wake.try_take() || self.is_closing() {
                break;
            }
            {
                let s = self.state.lock().unwrap();
                if s.closing || s.parallel_wait != Wait::ParallelSelect {
                    break;
                }
            }
            self.wake.wait_until_woken();
            break;
        }
        self.end_parallel_wait();
    }
}

/// Model 1a: readiness/deadline (`wake_selects_at`) races against the window
/// between `begin_parallel_select` and `wait_parallel_select` (firing either
/// BEFORE or AFTER the owner blocks in `wait_until_woken`).
#[test]
fn loom_wake_selects_before_and_after_park_never_loses_wake() {
    let mut builder = Builder::new();
    builder.preemption_bound = Some(preemption_bound());
    let runs = StdArc::new(StdAtomicUsize::new(0));
    let runs_c = runs.clone();
    builder.check(move || {
        runs_c.fetch_add(1, StdOrdering::Relaxed);
        let ctl = Control::new(true);
        // Owner publishes `Wait::ParallelSelect` inside its serial turn before
        // releasing the ticket; readiness may fire at ANY point thereafter.
        ctl.begin_parallel_select();

        let ctl_waker = ctl.clone();
        let waker = thread::spawn(move || {
            ctl_waker.wake_selects_at();
        });

        ctl.wait_parallel_select();
        waker.join().unwrap();

        assert_eq!(
            ctl.state.lock().unwrap().parallel_wait,
            Wait::ParallelActive
        );
    });
    println!(
        "PARALLEL_SELECT_LOOM model=wake_before_and_after_park executions={}",
        runs.load(StdOrdering::Relaxed)
    );
}

/// Model 1b: ordinary `wake_locked` (`thread-signal` with `closing == false`)
/// racing a parked `Wait::ParallelSelect` MUST NOT wake it early; only the
/// subsequent `wake_selects_at` wakes the owner.
#[test]
fn loom_ordinary_signal_does_not_wake_parallel_select_early() {
    let mut builder = Builder::new();
    builder.preemption_bound = Some(preemption_bound());
    let runs = StdArc::new(StdAtomicUsize::new(0));
    let runs_c = runs.clone();
    builder.check(move || {
        runs_c.fetch_add(1, StdOrdering::Relaxed);
        let ctl = Control::new(true);
        let select_fired = Arc::new(AtomicBool::new(false));
        ctl.begin_parallel_select();

        let ctl_sig = ctl.clone();
        let signaler = thread::spawn(move || {
            ctl_sig.wake_locked();
        });

        let ctl_sel = ctl.clone();
        let select_fired_c = select_fired.clone();
        let selector = thread::spawn(move || {
            select_fired_c.store(true, Ordering::Release);
            ctl_sel.wake_selects_at();
        });

        ctl.wait_parallel_select();
        // Owner MUST NOT return from `wait_parallel_select` before the select
        // readiness/deadline path actually fired.
        assert!(
            select_fired.load(Ordering::Acquire),
            "ordinary thread-signal woke Wait::ParallelSelect early"
        );
        signaler.join().unwrap();
        selector.join().unwrap();
        assert_eq!(
            ctl.state.lock().unwrap().parallel_wait,
            Wait::ParallelActive
        );
    });
    println!(
        "PARALLEL_SELECT_LOOM model=ordinary_signal_no_early_wake executions={}",
        runs.load(StdOrdering::Relaxed)
    );
}

/// Model 1c: `wake_selects_at` firing while a second owner holds the Baton.
/// Proves Baton's `select_keys` / `pick` remain strictly Baton-only while the
/// parallel owner wakes cleanly without contending on the Baton.
#[test]
fn loom_wake_selects_while_second_owner_holds_baton_stays_disjoint() {
    let mut builder = Builder::new();
    builder.preemption_bound = Some(preemption_bound());
    let runs = StdArc::new(StdAtomicUsize::new(0));
    let runs_c = runs.clone();
    builder.check(move || {
        runs_c.fetch_add(1, StdOrdering::Relaxed);
        let ctl = Control::new(true);
        ctl.begin_parallel_select();

        let ctl_baton = ctl.clone();
        let baton_owner = thread::spawn(move || {
            // A Baton worker is indexed in `baton_select_keys`; the parallel
            // owner MUST stay disjoint from `baton_select_keys` while both wait.
            ctl_baton.begin_baton_select();
            {
                let mut s = ctl_baton.state.lock().unwrap();
                s.baton_held = true;
                Control::verify_baton_select_disjoint(&s);
                assert_eq!(s.baton_select_keys, vec![OwnerKind::Baton]);
            }
            // Baton owner observes I/O readiness while holding the Baton
            // (e.g. `yield_peer_ready_at` / `has_eligible_owner_now`).
            ctl_baton.wake_selects_at();
            {
                let mut s = ctl_baton.state.lock().unwrap();
                assert!(s.baton_held);
                assert_eq!(s.baton_wait, BatonWait::Runnable);
                assert!(s.baton_select_keys.is_empty());
                s.baton_held = false;
            }
        });

        ctl.wait_parallel_select();
        baton_owner.join().unwrap();
        let s = ctl.state.lock().unwrap();
        assert_eq!(s.parallel_wait, Wait::ParallelActive);
        assert!(!s.baton_held);
    });
    println!(
        "PARALLEL_SELECT_LOOM model=wake_while_baton_held executions={}",
        runs.load(StdOrdering::Relaxed)
    );
}

/// Model 2: `Control::close()` racing a parallel owner entering/parked in
/// `Wait::ParallelSelect`. Under EVERY interleaving:
/// - the owner wakes promptly without hanging (`E6-P4-I2(a)`);
/// - once `close()` has run, the owner's post-park shutdown gate
///   (`parallel_park_in_turn`) retires without resuming ordinary Lisp.
#[test]
fn loom_control_close_wakes_parallel_select_and_blocks_lisp_resume() {
    let mut builder = Builder::new();
    builder.preemption_bound = Some(preemption_bound());
    let runs = StdArc::new(StdAtomicUsize::new(0));
    let runs_c = runs.clone();
    builder.check(move || {
        runs_c.fetch_add(1, StdOrdering::Relaxed);
        let ctl = Control::new(true);
        let close_started = Arc::new(AtomicBool::new(false));
        let resumed_lisp_after_close = Arc::new(AtomicBool::new(false));

        let ctl_owner = ctl.clone();
        let close_started_o = close_started.clone();
        let resumed_o = resumed_lisp_after_close.clone();
        let owner = thread::spawn(move || {
            ctl_owner.begin_parallel_select();
            ctl_owner.wait_parallel_select();
            // Mirrors `parallel_park_in_turn`'s post-resume lifecycle check:
            // if `Control::close()` ran, return shutdown signal and NEVER
            // resume ordinary Lisp.
            if ctl_owner.is_closing() {
                ctl_owner.state.lock().unwrap().parallel_wait = Wait::Exited;
                return;
            }
            // Only reachable if `close()` has NOT started yet. Wait: in this
            // model `close()` is the ONLY wake source, so reaching here is
            // impossible once `close()` has started.
            if close_started_o.load(Ordering::Acquire) {
                resumed_o.store(true, Ordering::Release);
            }
        });

        close_started.store(true, Ordering::Release);
        ctl.close();
        owner.join().unwrap();

        assert!(
            !resumed_lisp_after_close.load(Ordering::Acquire),
            "parallel owner resumed ordinary Lisp after Control::close()"
        );
        assert_eq!(ctl.state.lock().unwrap().parallel_wait, Wait::Exited);
    });
    println!(
        "PARALLEL_SELECT_LOOM model=close_races_parallel_select executions={}",
        runs.load(StdOrdering::Relaxed)
    );
}

/// Negative control: omitting the `state.closing` wake arm in `Control::close`
/// / `begin_parallel_select` MUST be caught by Loom as a deadlock.
#[test]
fn negative_missing_close_wake_deadlocks() {
    let result = std::panic::catch_unwind(|| {
        let mut builder = Builder::new();
        builder.preemption_bound = Some(preemption_bound());
        builder.check(|| {
            let ctl = Control::new(false);
            ctl.begin_parallel_select();
            let ctl_close = ctl.clone();
            let closer = thread::spawn(move || {
                ctl_close.close();
            });
            ctl.wait_parallel_select();
            closer.join().unwrap();
        });
    });
    assert!(
        result.is_err(),
        "negative control: missing close-wake arm unexpectedly passed Loom"
    );
    println!("PARALLEL_SELECT_LOOM negative=missing_close_wake outcome=detected");
}

// ============================================================================
// Poller exclusion Loom models (Task #222 bounce #17298 Blockers 1 & 2)
// ============================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PollOwner {
    NativeMain,
    IdleScheduler,
}

struct WakeMeta {
    poll_owner: Option<PollOwner>,
    backend_polling: bool,
    backend_poll_contended: bool,
    idle_epoch: usize,
    active_poller_users: usize,
}

/// Loom mirror of `ControlWake`'s `NativePollLease` / `BackendPollGuard`
/// exclusion and `WorldTurn` lock-order interaction.
struct PollerExclusionModel {
    world_turn: Mutex<()>,
    meta: Mutex<WakeMeta>,
    changed: Condvar,
    allow_contended_nudge: bool,
}

impl PollerExclusionModel {
    fn new(allow_contended_nudge: bool) -> Arc<Self> {
        Arc::new(Self {
            world_turn: Mutex::new(()),
            meta: Mutex::new(WakeMeta {
                poll_owner: None,
                backend_polling: false,
                backend_poll_contended: false,
                idle_epoch: 0,
                active_poller_users: 0,
            }),
            changed: Condvar::new(),
            allow_contended_nudge,
        })
    }

    fn arm_idle(&self) -> usize {
        self.meta.lock().unwrap().idle_epoch
    }

    fn try_native_poll(&self, owner: PollOwner) -> bool {
        let mut m = self.meta.lock().unwrap();
        if m.poll_owner.is_some() {
            return false;
        }
        if m.backend_polling {
            if owner == PollOwner::IdleScheduler {
                m.backend_poll_contended = true;
            }
            return false;
        }
        m.poll_owner = Some(owner);
        m.active_poller_users += 1;
        assert_eq!(
            m.active_poller_users, 1,
            "concurrent access to shared OS poller"
        );
        true
    }

    fn drop_native_poll(&self, owner: PollOwner) {
        {
            let mut m = self.meta.lock().unwrap();
            assert_eq!(m.poll_owner, Some(owner));
            m.active_poller_users -= 1;
            m.poll_owner = None;
        }
        self.changed.notify_all();
    }

    fn try_acquire_backend_poll(&self) -> bool {
        let mut m = self.meta.lock().unwrap();
        if m.poll_owner.is_some() || m.backend_polling {
            return false;
        }
        m.backend_polling = true;
        m.active_poller_users += 1;
        assert_eq!(
            m.active_poller_users, 1,
            "concurrent access to shared OS poller"
        );
        true
    }

    fn drop_backend_poll(&self) {
        {
            let mut m = self.meta.lock().unwrap();
            assert!(m.backend_polling);
            m.active_poller_users -= 1;
            m.backend_polling = false;
            if std::mem::take(&mut m.backend_poll_contended) && self.allow_contended_nudge {
                // Mirrors single-lock `Drop for BackendPollGuard` publishing
                // `ControlNudge::SchedulerReady` to `IdleScheduler`.
                m.idle_epoch += 1;
            }
        }
        self.changed.notify_all();
    }
}

/// Model 3 (Blocker 1 AB-BA regression): Main acquires `NativePollLease(NativeMain)`,
/// releases `WorldTurn`, waits, and reacquires `WorldTurn` WHILE STILL holding
/// `NativePollLease(NativeMain)` (`BlockingNativeWait::execute` -> `reacquire()`),
/// racing against Parallel owner P holding `WorldTurn` and calling
/// `try_acquire_backend_poll()` (non-blocking — falls back to bounded sleep /
/// nonblocking poll when busy). Proves ZERO AB-BA deadlock and ZERO concurrent
/// poller access across every interleaving.
#[test]
fn loom_backend_poll_vs_native_main_reacquire_no_ab_ba_deadlock() {
    let mut builder = Builder::new();
    builder.preemption_bound = Some(preemption_bound());
    let runs = StdArc::new(StdAtomicUsize::new(0));
    let runs_c = runs.clone();
    builder.check(move || {
        runs_c.fetch_add(1, StdOrdering::Relaxed);
        let model = PollerExclusionModel::new(true);

        // Main starts holding `WorldTurn`, acquires `NativePollLease(NativeMain)`,
        // releases `WorldTurn`, simulates OS wait, reacquires `WorldTurn` while
        // STILL holding `NativePollLease(NativeMain)`, then drops both.
        let model_p = model.clone();
        let par = thread::spawn(move || {
            let _wt = model_p.world_turn.lock().unwrap();
            if model_p.try_acquire_backend_poll() {
                // Exclusive poller access while holding `BackendPollGuard`.
                assert_eq!(model_p.meta.lock().unwrap().active_poller_users, 1);
                model_p.drop_backend_poll();
            }
            // If `try_acquire_backend_poll()` returned `false`, P never blocks
            // on `NativePollLease` — it releases `WorldTurn` cleanly!
        });

        let wt = model.world_turn.lock().unwrap();
        let leased = model.try_native_poll(PollOwner::NativeMain);
        drop(wt); // `BlockingNativeWait::execute` releases `WorldTurn` while leased!
        if leased {
            // Reacquire `WorldTurn` BEFORE dropping `NativePollLease` (exact
            // production order in `native_wait.rs:208`).
            let _wt2 = model.world_turn.lock().unwrap();
            model.drop_native_poll(PollOwner::NativeMain);
        }

        par.join().unwrap();
        let m = model.meta.lock().unwrap();
        assert_eq!(m.active_poller_users, 0);
        assert!(m.poll_owner.is_none());
        assert!(!m.backend_polling);
    });
    println!(
        "PARALLEL_SELECT_LOOM model=backend_poll_vs_native_main_reacquire executions={}",
        runs.load(StdOrdering::Relaxed)
    );
}

/// Model 4 (Blocker 2 fallback liveness): `IdleScheduler` calls
/// `try_native_poll(IdleScheduler)` racing against a parallel owner's
/// `BackendPollGuard`. Proves:
/// - `NativePollLease` and `BackendPollGuard` NEVER overlap;
/// - if `IdleScheduler` hits `NativePollBusy` and enters `registration.wait`
///   condvar fallback, `Drop for BackendPollGuard` publishes `SchedulerReady`
///   (`idle_epoch` bumps), waking `IdleScheduler` immediately so it loops and
///   acquires `NativePollLease` without stranding for its whole deadline.
#[test]
fn loom_backend_poll_contention_wakes_idle_fallback_and_reacquires_poller() {
    let mut builder = Builder::new();
    builder.preemption_bound = Some(preemption_bound());
    let runs = StdArc::new(StdAtomicUsize::new(0));
    let runs_c = runs.clone();
    builder.check(move || {
        runs_c.fetch_add(1, StdOrdering::Relaxed);
        let model = PollerExclusionModel::new(true);

        let model_p = model.clone();
        let par = thread::spawn(move || {
            if model_p.try_acquire_backend_poll() {
                assert_eq!(model_p.meta.lock().unwrap().active_poller_users, 1);
                model_p.drop_backend_poll();
            }
        });

        // `IdleScheduler` loop mirroring `wait_while_era_idle` + `wait_registered`:
        // arm -> try_native_poll -> if busy, wait on `changed` until `idle_epoch`
        // advances (`SchedulerReady`), then loop and acquire `NativePollLease`.
        let mut acquired = false;
        while !acquired {
            let armed_epoch = model.arm_idle();
            if model.try_native_poll(PollOwner::IdleScheduler) {
                assert_eq!(model.meta.lock().unwrap().active_poller_users, 1);
                model.drop_native_poll(PollOwner::IdleScheduler);
                acquired = true;
            } else {
                // `registration.wait`: must observe `idle_epoch != armed_epoch`
                // once `BackendPollGuard` drops (zero stranded fallback wait!).
                let mut m = model.meta.lock().unwrap();
                while m.idle_epoch == armed_epoch {
                    assert!(
                        m.backend_polling,
                        "STRANDED_IDLE_FALLBACK: BackendPollGuard dropped without bumping idle_epoch"
                    );
                    m = model.changed.wait(m).unwrap();
                }
            }
        }

        par.join().unwrap();
        let m = model.meta.lock().unwrap();
        assert_eq!(m.active_poller_users, 0);
        assert!(m.poll_owner.is_none());
        assert!(!m.backend_polling);
    });
    println!(
        "PARALLEL_SELECT_LOOM model=backend_poll_contention_wakes_idle_fallback executions={}",
        runs.load(StdOrdering::Relaxed)
    );
}

/// Negative control for Model 4: omitting the `backend_poll_contended` nudge
/// on `Drop for BackendPollGuard` MUST be caught by Loom with the named
/// `STRANDED_IDLE_FALLBACK` witness.
#[test]
fn negative_missing_backend_poll_contended_nudge_strands_idle_fallback() {
    let result = std::panic::catch_unwind(|| {
        let mut builder = Builder::new();
        builder.preemption_bound = Some(preemption_bound());
        builder.check(|| {
            let model = PollerExclusionModel::new(false);
            let model_p = model.clone();
            let par = thread::spawn(move || {
                if model_p.try_acquire_backend_poll() {
                    model_p.drop_backend_poll();
                }
            });
            let mut acquired = false;
            while !acquired {
                let armed_epoch = model.arm_idle();
                if model.try_native_poll(PollOwner::IdleScheduler) {
                    model.drop_native_poll(PollOwner::IdleScheduler);
                    acquired = true;
                } else {
                    let mut m = model.meta.lock().unwrap();
                    while m.idle_epoch == armed_epoch {
                        assert!(
                            m.backend_polling,
                            "STRANDED_IDLE_FALLBACK: BackendPollGuard dropped without bumping idle_epoch"
                        );
                        m = model.changed.wait(m).unwrap();
                    }
                }
            }
            par.join().unwrap();
        });
    });
    let err = result.expect_err(
        "negative control: missing backend_poll_contended nudge unexpectedly passed Loom",
    );
    let msg = err
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| err.downcast_ref::<&str>().copied())
        .unwrap_or("");
    assert!(
        msg.contains("STRANDED_IDLE_FALLBACK"),
        "expected STRANDED_IDLE_FALLBACK witness, got: {msg}"
    );
    println!("PARALLEL_SELECT_LOOM negative=missing_backend_poll_contended_nudge outcome=detected");
}
