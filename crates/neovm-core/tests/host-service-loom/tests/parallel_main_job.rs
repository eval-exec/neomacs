//! Abstract protocol model (independent of the production workspace) for
//! Step 11 P4's `Control` parallel `MainJobRequest` state machine
//! (`#21548`, `#21549`, `#22126` H1/H2/M1).
//!
//! ## Scope: what this abstract model covers
//! - `pending_services` FIFO queue, `services[id]` (`ServiceTier::Parallel`,
//!   `ServicePhase::Reserved | Serving`), `physical_main` (`Running |
//!   Receiving | Serving(id)`), `payloads`, `abandoned`, and per-request
//!   lease-retirement accounting (`leases_live`: proves zero leak & zero
//!   double-free across all interleavings).
//! - `Control::yield_peer_ready_at(Main)` seeing queued `Reserved` parallel
//!   `MainJob`s while Main is `Running` (the P4 fix in `green/scheduler.rs`).
//! - `pick_reserved_service` (`Reserved -> Serving`, `physical_main = Serving(id)`),
//!   returning typed `(id, ServiceTier::Parallel)`.
//! - The two-step completion split: `settle_parallel_main_job_outcome` (publishes
//!   settlement and wakes requester — or retires leases immediately if abandoned —
//!   while keeping `services[id]` and `physical_main = Serving(id)`) followed by
//!   `return_from_parallel_main_job` (validates `Serving(id)`, removes
//!   `services[id]`, and restores `physical_main`).
//! - Owner-side `abort_unstarted_parallel_host_request` +
//!   `abandon_claimed_parallel_host_request` racing Main's `Reserved -> Serving`
//!   claim and settlement (M1 / H2 / L-A).
//! - Requester-held Lisp mutex `M` across a closed native `MainJob` vs Main
//!   blocking in `Wait::Mutex(M)`.
//! - Concurrent `Control::close()` racing submit, drain, and wait.
//!
//! ## Out of scope
//! - OS display host / TTY I/O, real GC root leases, and Baton-only
//!   `OwnerStep` / `NativePump` continuations (covered by `protocol.rs`,
//!   `wake.rs`, and the in-process `neovm-eval` / `neovm-display` suites).
//!
//! ## Negative-control non-vacuity (`#22126` H1, `#22269` L-D)
//! Follows `protocol.rs`'s `negative(knobs, expected_witness, scenario)` pattern:
//! each negative control runs the EXACT SAME positive scenario function with
//! one bug knob enabled and asserts the exact invariant-violation witness
//! message via `catch_unwind`. Turning the bug knob off causes the positive
//! scenario to succeed cleanly, so `catch_unwind(...).expect_err(...)` FAILS.
//! Note (`#22269` L-D): NC1 and NC2 are deterministic protocol-contract checks
//! (their knobs short-circuit the check/guard directly), while NC3 and NC4
//! genuinely depend on Loom thread interleavings.

#![forbid(unsafe_code)]

use loom::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use loom::sync::{Arc, Condvar, Mutex};
use loom::thread;
use std::collections::{BTreeMap, VecDeque};

type JobId = u64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ServiceTier {
    Parallel,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ServicePhase {
    Reserved,
    Serving,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ServiceMeta {
    tier: ServiceTier,
    phase: ServicePhase,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PhysicalMain {
    Running,
    Receiving,
    Serving(JobId),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Settlement {
    Reply,
    HostClosed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AbortOutcome {
    Aborted,
    AlreadyClaimed,
}

#[derive(Clone, Copy, Debug, Default)]
struct BugKnobs {
    /// NC1: `yield_peer_ready_at(Main)` ignores queued `Reserved` parallel
    /// `MainJob`s while Main is `Running`.
    yield_ignores_main_job_while_running: bool,
    /// NC2: `MainJob` body violates Condition 4 and attempts to lock Lisp
    /// mutex `M` held by the parallel requester.
    main_job_acquires_lisp_mutex: bool,
    /// NC3: `Control::close()` forgets to settle queued parallel `MainJob`s.
    close_forgets_parallel_main_job: bool,
    /// NC4 (M1): `abort_unstarted` deletes `services[id]` + payload regardless
    /// of `ServicePhase`, and `execute_restored_main_job` decides Parallel vs
    /// Baton by payload presence (falling through to Baton `fatal_service`).
    m1_abort_ignores_phase_and_falls_back_to_baton: bool,
}

struct ControlModelState {
    physical_main: PhysicalMain,
    closing: bool,
    pending_services: VecDeque<JobId>,
    services: BTreeMap<JobId, ServiceMeta>,
    payloads: BTreeMap<JobId, ()>,
    settlements: BTreeMap<JobId, Settlement>,
    abandoned: BTreeMap<JobId, ()>,
    /// Tracks live per-request root lease count (`1` while live, removed on
    /// single retirement) so Model 4 proves zero leak and zero double-free.
    leases_live: BTreeMap<JobId, usize>,
    lisp_mutex_held_by_parallel: bool,
    main_job_runs: usize,
    /// Set by Main/driver ONLY after no producer can ever settle `id` again,
    /// turning stranding into an immediate deterministic assertion witness
    /// instead of a Loom generator `SIGABRT`.
    no_more_producers: bool,
    knobs: BugKnobs,
}

struct ControlModel {
    state: Mutex<ControlModelState>,
    main_cv: Condvar,
    owner_wake: Condvar,
}

impl ControlModel {
    fn new(knobs: BugKnobs) -> Self {
        Self {
            state: Mutex::new(ControlModelState {
                physical_main: PhysicalMain::Running,
                closing: false,
                pending_services: VecDeque::new(),
                services: BTreeMap::new(),
                payloads: BTreeMap::new(),
                settlements: BTreeMap::new(),
                abandoned: BTreeMap::new(),
                leases_live: BTreeMap::new(),
                lisp_mutex_held_by_parallel: false,
                main_job_runs: 0,
                no_more_producers: false,
                knobs,
            }),
            main_cv: Condvar::new(),
            owner_wake: Condvar::new(),
        }
    }

    /// `submit_parallel_host_request`: registers `ServiceMeta { tier: Parallel,
    /// phase: Reserved }`, stores payload, enqueues into `pending_services`, and
    /// nudges Main.
    fn submit_parallel_main_job(&self, id: JobId) -> Result<(), Settlement> {
        let mut s = self.state.lock().unwrap();
        if s.closing {
            return Err(Settlement::HostClosed);
        }
        s.services.insert(
            id,
            ServiceMeta {
                tier: ServiceTier::Parallel,
                phase: ServicePhase::Reserved,
            },
        );
        s.payloads.insert(id, ());
        s.leases_live.insert(id, 1);
        s.pending_services.push_back(id);
        self.main_cv.notify_all();
        Ok(())
    }

    /// `abort_unstarted_parallel_host_request` (`#22126` M1): refuses
    /// `AlreadyClaimed` once Main has moved `services[id]` out of `Reserved`.
    fn abort_unstarted_parallel_host_request(&self, id: JobId) -> AbortOutcome {
        let mut s = self.state.lock().unwrap();
        if !s.knobs.m1_abort_ignores_phase_and_falls_back_to_baton
            && s.services
                .get(&id)
                .is_some_and(|meta| meta.phase != ServicePhase::Reserved)
        {
            return AbortOutcome::AlreadyClaimed;
        }
        s.pending_services.retain(|k| *k != id);
        s.services.remove(&id);
        s.payloads.remove(&id);
        s.settlements.remove(&id);
        let prev = s.leases_live.remove(&id);
        if !s.knobs.m1_abort_ignores_phase_and_falls_back_to_baton {
            assert_eq!(
                prev,
                Some(1),
                "abort_unstarted must retire live lease exactly once"
            );
        }
        AbortOutcome::Aborted
    }

    /// `abandon_claimed_parallel_host_request` (`#22269` H2 / L-A): when
    /// `PreDetach` fails after Main claimed `id`, either retire an
    /// already-published settlement immediately or record `id` in `abandoned`
    /// (only while `services[id]` is still live) so Main retires the lease and
    /// writes zero reply to the abandoned owner.
    fn abandon_claimed_parallel_host_request(&self, id: JobId) {
        let mut s = self.state.lock().unwrap();
        if s.settlements.remove(&id).is_some() {
            s.abandoned.remove(&id);
            let prev = s.leases_live.remove(&id);
            assert_eq!(
                prev,
                Some(1),
                "abandon_claimed after settle must retire live lease exactly once (no double-free)"
            );
        } else if s.services.contains_key(&id) {
            s.abandoned.insert(id, ());
        } else {
            s.abandoned.remove(&id);
        }
    }

    /// `wait_parallel_host_settlement`: waits until `settlements[id]` appears
    /// (or `closing` settles `HostClosed` in the non-buggy model). Panics with
    /// an explicit stranding witness if all producers exited without settling.
    fn wait_parallel_settlement(&self, id: JobId, stranding_witness: &'static str) -> Settlement {
        let mut s = self.state.lock().unwrap();
        loop {
            if let Some(st) = s.settlements.get(&id).copied() {
                return st;
            }
            if s.closing && !s.knobs.close_forgets_parallel_main_job {
                s.pending_services.retain(|k| *k != id);
                s.services.remove(&id);
                s.payloads.remove(&id);
                s.settlements.entry(id).or_insert(Settlement::HostClosed);
                return Settlement::HostClosed;
            }
            if s.no_more_producers {
                panic!("{stranding_witness}");
            }
            s = self.owner_wake.wait(s).unwrap();
        }
    }

    fn mark_no_more_producers(&self) {
        let mut s = self.state.lock().unwrap();
        s.no_more_producers = true;
        self.owner_wake.notify_all();
    }

    /// `Control::yield_peer_ready_at(ThreadKey::Main)` (`green/scheduler.rs`):
    /// true when queued native work (`Reserved` `MainJob`) is ready.
    fn yield_peer_ready_main(&self) -> bool {
        let s = self.state.lock().unwrap();
        if s.knobs.yield_ignores_main_job_while_running && s.physical_main == PhysicalMain::Running
        {
            return false;
        }
        s.pending_services.iter().any(|id| {
            s.services
                .get(id)
                .is_some_and(|m| m.phase == ServicePhase::Reserved)
        })
    }

    /// `pick_reserved_service_with_filter`: transitions `Reserved -> Serving`,
    /// sets `physical_main = Serving(id)`, and returns typed `(id, ServiceTier)`.
    fn pick_reserved_service(&self) -> Option<(JobId, ServiceTier)> {
        let mut s = self.state.lock().unwrap();
        if s.closing {
            return None;
        }
        while let Some(id) = s.pending_services.pop_front() {
            if let Some(meta) = s.services.get_mut(&id)
                && meta.phase == ServicePhase::Reserved
            {
                meta.phase = ServicePhase::Serving;
                let tier = meta.tier;
                s.physical_main = PhysicalMain::Serving(id);
                return Some((id, tier));
            }
        }
        None
    }

    /// `execute_restored_main_job` + `settle_parallel_main_job_outcome` +
    /// `return_from_parallel_main_job` (faithful two-step settle/return split).
    fn execute_settle_and_return(&self, id: JobId, tier: ServiceTier) {
        // Step 1: take payload under Control lock.
        let (has_payload, bug_m1, bug_mutex) = {
            let mut s = self.state.lock().unwrap();
            let has_payload = s.payloads.remove(&id).is_some();
            (
                has_payload,
                s.knobs.m1_abort_ignores_phase_and_falls_back_to_baton,
                s.knobs.main_job_acquires_lisp_mutex,
            )
        };
        if !has_payload {
            if bug_m1 {
                panic!("M1: fatal_service — Baton fallback on missing parallel payload");
            }
            let _ = tier;
        }

        // Step 2: execute closed native body (Condition 4: zero Lisp mutex).
        // Under NC2 (`bug_mutex`), attempting to acquire Lisp mutex `M` while
        // the parked parallel requester holds `M` is an AB-BA deadlock cycle!
        if bug_mutex {
            let s = self.state.lock().unwrap();
            if s.lisp_mutex_held_by_parallel {
                panic!(
                    "NC2: AB-BA deadlock — MainJob tried to acquire Lisp mutex M held by parked requester"
                );
            }
        }

        // Step 3: `settle_parallel_main_job_outcome` — publishes settlement and
        // wakes requester while KEEPING `services[id]` and
        // `physical_main = Serving(id)` intact until Step 4!
        {
            let mut s = self.state.lock().unwrap();
            let outcome = if !has_payload || s.closing {
                Settlement::HostClosed
            } else {
                s.main_job_runs += 1;
                Settlement::Reply
            };
            if s.abandoned.remove(&id).is_some() {
                // Abandoned claimed request: Main retires the lease once and
                // publishes NO settlement to the requester (`#22269` H2).
                let prev = s.leases_live.remove(&id);
                assert_eq!(
                    prev,
                    Some(1),
                    "Main settle of abandoned request must retire live lease exactly once"
                );
            } else {
                s.settlements.entry(id).or_insert(outcome);
                self.owner_wake.notify_all();
            }
        }

        // Step 4: `return_from_parallel_main_job` — validates `Serving(id)`,
        // removes `services[id]`, and restores `physical_main`.
        {
            let mut s = self.state.lock().unwrap();
            assert_eq!(s.physical_main, PhysicalMain::Serving(id));
            if !s.closing {
                assert!(
                    s.services
                        .get(&id)
                        .is_some_and(|m| m.phase == ServicePhase::Serving),
                    "M1: fatal_service — services[id] deleted during Serving"
                );
            }
            s.services.remove(&id);
            s.physical_main = PhysicalMain::Running;
        }
    }

    /// `Control::close()` racing with parallel `MainJob` submit / drain / wait.
    /// Mirrors `scheduler.rs`: sets `closing = true` and settles queued
    /// parallel requests without clobbering `physical_main = Serving(id)`.
    fn close(&self) {
        let mut s = self.state.lock().unwrap();
        s.closing = true;
        s.abandoned.clear();
        if !s.knobs.close_forgets_parallel_main_job {
            let pending: Vec<JobId> = s.payloads.keys().copied().collect();
            s.payloads.clear();
            for id in pending {
                s.pending_services.retain(|k| *k != id);
                if s.services
                    .get(&id)
                    .is_some_and(|m| m.phase == ServicePhase::Reserved)
                {
                    s.services.remove(&id);
                }
                s.settlements.entry(id).or_insert(Settlement::HostClosed);
            }
        }
        self.main_cv.notify_all();
        self.owner_wake.notify_all();
    }
}

/// Shared negative-control harness (matches `protocol.rs`'s `negative` pattern):
/// runs the exact positive scenario with one bug knob set and verifies the exact
/// invariant-violation witness message.
fn assert_negative(knobs: BugKnobs, expected_witness: &'static str, scenario: fn(BugKnobs)) {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        scenario(knobs);
    }));
    let panic = result.expect_err("bug knob did not produce its required counterexample");
    let message = panic
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| panic.downcast_ref::<&str>().copied())
        .expect("non-string model failure");
    assert!(
        message.contains(expected_witness),
        "wrong witness: expected {expected_witness:?}, observed {message:?}"
    );
}

/// Shared body for Model 1 and NC1: Main is `Running`, checks
/// `yield_peer_ready_main()` at its `thread-yield` boundary, and drains
/// `Reserved` parallel `MainJob`s via pick -> execute -> settle -> return.
fn run_model1_main_running_yield_drain(knobs: BugKnobs) {
    loom::model(move || {
        let model = Arc::new(ControlModel::new(knobs));
        let done = Arc::new(AtomicBool::new(false));

        let m_par = Arc::clone(&model);
        let d_par = Arc::clone(&done);
        let par = thread::spawn(move || {
            m_par.submit_parallel_main_job(1).expect("open");
            let st = m_par.wait_parallel_settlement(
                1,
                "NC1: requester stranded because yield_peer_ready_at(Main) ignored Reserved MainJob",
            );
            assert_eq!(st, Settlement::Reply);
            d_par.store(true, Ordering::Release);
            let _g = m_par.state.lock().unwrap();
            m_par.main_cv.notify_all();
        });

        // Main waits until the parallel owner has enqueued its MainJob, then
        // enters `Running` and runs its `yield_peer_ready_at(Main)` check.
        {
            let mut s = model.state.lock().unwrap();
            while s.pending_services.is_empty() && !s.settlements.contains_key(&1) {
                s.physical_main = PhysicalMain::Receiving;
                s = model.main_cv.wait(s).unwrap();
            }
            s.physical_main = PhysicalMain::Running;
        }
        if model.yield_peer_ready_main()
            && let Some((id, tier)) = model.pick_reserved_service()
        {
            model.execute_settle_and_return(id, tier);
        }
        model.mark_no_more_producers();

        par.join().unwrap();
        assert!(done.load(Ordering::Acquire));
        assert_eq!(model.state.lock().unwrap().main_job_runs, 1);
    });
}

/// Shared body for Model 2 and NC2: Parallel requester holds Lisp mutex `M`,
/// submits a `MainJob`, waits for settlement, then unlocks `M`; Main blocks on
/// `Wait::Mutex(M)`, waking on `Wake::MainJob` to execute the job and re-parking
/// until `M` is unlocked.
fn run_model2_requester_held_lisp_mutex(knobs: BugKnobs) {
    loom::model(move || {
        let model = Arc::new(ControlModel::new(knobs));
        {
            let mut s = model.state.lock().unwrap();
            s.lisp_mutex_held_by_parallel = true;
        }

        let m_par = Arc::clone(&model);
        let par = thread::spawn(move || {
            m_par.submit_parallel_main_job(1).expect("open");
            let st = m_par.wait_parallel_settlement(1, "Model 2 unexpected stranding");
            assert_eq!(st, Settlement::Reply);
            let mut s = m_par.state.lock().unwrap();
            s.lisp_mutex_held_by_parallel = false;
            m_par.main_cv.notify_all();
        });

        loop {
            if let Some((id, tier)) = model.pick_reserved_service() {
                model.execute_settle_and_return(id, tier);
                continue;
            }
            let mut s = model.state.lock().unwrap();
            if !s.lisp_mutex_held_by_parallel || s.closing {
                s.physical_main = PhysicalMain::Running;
                break;
            }
            if !s.pending_services.is_empty() {
                continue;
            }
            s.physical_main = PhysicalMain::Receiving;
            let _ = model.main_cv.wait(s).unwrap();
        }

        par.join().unwrap();
        assert_eq!(model.state.lock().unwrap().main_job_runs, 1);
    });
}

/// Shared body for Model 3 and NC3: Parallel `MainJob` submit/wait races with
/// Main drain AND concurrent `Control::close()`.
fn run_model3_race_drain_and_close(knobs: BugKnobs) {
    loom::model(move || {
        let model = Arc::new(ControlModel::new(knobs));
        let settled = Arc::new(AtomicUsize::new(0));

        let m_par = Arc::clone(&model);
        let s_par = Arc::clone(&settled);
        let par = thread::spawn(move || {
            let st = match m_par.submit_parallel_main_job(1) {
                Ok(()) => m_par.wait_parallel_settlement(
                    1,
                    "NC3: requester stranded after Control::close() omitted parallel MainJob settlement",
                ),
                Err(st) => st,
            };
            s_par.store(
                match st {
                    Settlement::Reply => 1,
                    Settlement::HostClosed => 2,
                },
                Ordering::Release,
            );
        });

        let m_close = Arc::clone(&model);
        let closer = thread::spawn(move || {
            m_close.close();
        });

        if let Some((id, tier)) = model.pick_reserved_service() {
            model.execute_settle_and_return(id, tier);
        }

        closer.join().unwrap();
        model.mark_no_more_producers();
        par.join().unwrap();

        let runs = model.state.lock().unwrap().main_job_runs;
        match settled.load(Ordering::Acquire) {
            1 => assert_eq!(runs, 1, "Reply implies MainJob body ran exactly once"),
            2 => assert_eq!(runs, 0, "HostClosed implies MainJob body never ran"),
            other => panic!("unexpected settlement code {other}"),
        }
    });
}

/// Shared body for Model 4 and NC4 (M1 + H2 abandon path): Parallel owner
/// submits `MainJob`, then encounters a `PreDetach` park failure and calls
/// `abort_unstarted_parallel_host_request` (and on `AlreadyClaimed`,
/// `abandon_claimed_parallel_host_request`, returning without waiting — exactly
/// matching production `switch.rs`) concurrently with Main's
/// `pick_reserved_service` (`Reserved -> Serving`) + `execute_settle_and_return`.
fn run_model4_m1_abort_race(knobs: BugKnobs) {
    loom::model(move || {
        let model = Arc::new(ControlModel::new(knobs));

        let m_par = Arc::clone(&model);
        let par = thread::spawn(move || {
            m_par.submit_parallel_main_job(1).expect("open");
            match m_par.abort_unstarted_parallel_host_request(1) {
                AbortOutcome::Aborted => {}
                AbortOutcome::AlreadyClaimed => {
                    // Production path: requester cannot detach to wait, so it
                    // abandons and returns without waiting; Main finishes on
                    // `ServiceTier::Parallel` and retires the lease once.
                    m_par.abandon_claimed_parallel_host_request(1);
                }
            }
        });

        if let Some((id, tier)) = model.pick_reserved_service() {
            model.execute_settle_and_return(id, tier);
        }

        par.join().unwrap();
        let s = model.state.lock().unwrap();
        assert!(s.main_job_runs <= 1, "MainJob must run at most once");
        assert!(s.services.is_empty(), "services must be empty after drain");
        assert!(
            s.abandoned.is_empty(),
            "L-A: abandoned map must have no stale entries after drain"
        );
        assert!(
            s.settlements.is_empty(),
            "H2: abandoned request must leave zero unread settlement"
        );
        assert!(
            s.leases_live.is_empty(),
            "H2: per-request lease must be retired strictly once (zero leak)"
        );
    });
}

/// Model 1 (positive): `yield_peer_ready_at(Main)` sees queued `Reserved`
/// parallel `MainJob` while Main is `Running` and drains strictly once.
#[test]
fn model1_yield_peer_ready_drains_parallel_main_job_while_main_running() {
    run_model1_main_running_yield_drain(BugKnobs::default());
}

/// Model 2 (positive): Parallel requester holding Lisp mutex `M` submits closed
/// native `MainJob` while Main blocks on `Wait::Mutex(M)`; zero deadlock.
#[test]
fn model2_requester_held_lisp_mutex_never_deadlocks() {
    run_model2_requester_held_lisp_mutex(BugKnobs::default());
}

/// Model 3 (positive): Parallel `MainJob` racing Main drain and `Control::close()`
/// always settles strictly once (zero stranding).
#[test]
fn model3_racing_main_drain_and_control_close_never_strands() {
    run_model3_race_drain_and_close(BugKnobs::default());
}

/// Model 4 (positive, M1): Concurrent `abort_unstarted_parallel_host_request`
/// racing Main's `Reserved -> Serving` pick refuses `AlreadyClaimed` and never
/// triggers a Baton `fatal_service` fallback.
#[test]
fn model4_m1_abort_unstarted_racing_main_claim_never_aborts() {
    run_model4_m1_abort_race(BugKnobs::default());
}

/// Negative control 1 (H1 non-vacuous): runs the EXACT Model 1 body with
/// `yield_ignores_main_job_while_running = true` and catches the exact witness.
#[test]
fn negative_control_1_yield_peer_ready_ignoring_main_job_is_rejected() {
    assert_negative(
        BugKnobs {
            yield_ignores_main_job_while_running: true,
            ..BugKnobs::default()
        },
        "NC1: requester stranded",
        run_model1_main_running_yield_drain,
    );
}

/// Negative control 2 (H1/H2 non-vacuous): runs the EXACT Model 2 body with
/// `main_job_acquires_lisp_mutex = true` and catches the exact AB-BA cycle.
#[test]
fn negative_control_2_main_job_acquiring_lisp_mutex_is_rejected() {
    assert_negative(
        BugKnobs {
            main_job_acquires_lisp_mutex: true,
            ..BugKnobs::default()
        },
        "NC2: AB-BA deadlock",
        run_model2_requester_held_lisp_mutex,
    );
}

/// Negative control 3 (H1 non-vacuous): runs the EXACT Model 3 body with
/// `close_forgets_parallel_main_job = true` and catches the exact stranding witness.
#[test]
fn negative_control_3_close_forgetting_parallel_main_job_is_rejected() {
    assert_negative(
        BugKnobs {
            close_forgets_parallel_main_job: true,
            ..BugKnobs::default()
        },
        "NC3: requester stranded",
        run_model3_race_drain_and_close,
    );
}

/// Negative control 4 (H1/M1 non-vacuous): runs the EXACT Model 4 body with
/// `m1_abort_ignores_phase_and_falls_back_to_baton = true` and catches M1's
/// exact `fatal_service` witness.
#[test]
fn negative_control_4_m1_unscoped_abort_is_rejected() {
    assert_negative(
        BugKnobs {
            m1_abort_ignores_phase_and_falls_back_to_baton: true,
            ..BugKnobs::default()
        },
        "M1: fatal_service",
        run_model4_m1_abort_race,
    );
}

#[path = "between_commands_drain.rs"]
mod between_commands_drain;
