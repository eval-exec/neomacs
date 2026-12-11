//! Abstract Loom model for Step 11 P3 Condition 4 + M5/M6:
//! `Control::pending_host_service_fast` flag-vs-enqueue ordering and
//! `queued_native_work` / `main_job_dispatch_eligible` synchronization between
//! parallel owners and Main's `BetweenCommands` / `IdleWindow::BetweenCommands`
//! drain (`between_commands.rs` + `green/scheduler.rs`).
//!
//! ## Production logic modeled (abstractly, independent of workspace crates)
//! - `ServiceKind::{NativeHost, MainJob}`
//! - `ServicePhase::{Reserved, Serving, ServingAfterWait, PendingNative, RealWait,
//!   ModalRealWait, Reacquiring, Continuing, Resuming, Ended}`
//! - `NativeAcquire::{Pump, Service(u64)}` (`pending_acquires` + `pending_services`)
//! - `pending_native(&state)` (matching `scheduler.rs:6472-6517`: checks all
//!   service kinds for `PendingNative | RealWait`, unconditional `Ended`, and
//!   `Continuing | Resuming` with `owner_ended == true` abstracting
//!   `waits.get(&metadata.requester) == Some(&Wait::Exited)`)
//! - `main_job_dispatch_eligible(&state)` (blocking `MainJob` while any
//!   `NativeHost` is in `Serving | ServingAfterWait | ModalRealWait | Reacquiring`
//!   or any other `MainJob` is active)
//! - `queued_native_work(&state)` (including M6 empty-queue fast return)
//! - `sync_pending_host_service(&state)` under the `Control::state` mutex
//!   (modeling `ControlStateGuard::drop` / `into_raw_synced`)
//! - `has_pending_host_service()` (`Acquire` load) shared by `between_commands.rs`
//!   and `IdleWindow::BetweenCommands`
//!
//! ## What this model abstracts
//! - Abstracts away `Control`'s full `WaitMap`, `TurnRight` linear tokens, and
//!   real OS wall-clock `100 µs` `Condvar::wait_timeout` intervals (modeled as a
//!   deadlock-free bounded poll tick helper so Loom explores all interleavings
//!   deterministically without wall-clock sleeps).
//!
//! ## Positive models
//! - `m1_native_host_and_pump_acquire_sync_under_lock`: verifies a concurrent
//!   `NativeHost` enqueue + `NativeAcquire::Pump` nudge never drifts from
//!   `queued_native_work(&state)` under the lock and wakes Main's
//!   `IdleWindow::BetweenCommands` directly via `metadata_changed.notify_all()`
//!   with zero poll-fallback ticks.
//! - `m2_main_job_eligibility_across_modal_wait_release`: verifies that while a
//!   `NativeHost` call is in `ModalRealWait`, enqueueing a `MainJob` keeps
//!   `has_pending_host_service() == false` (`main_job_dispatch_eligible == false`),
//!   and once `ModalRealWait` finishes, `sync_pending_host_service` flips
//!   `has_pending_host_service() == true` under the lock and wakes Main to drain
//!   the queued `MainJob` with zero drift and zero poll-fallback ticks.
//! - `m3_owner_ended_pump_acquire_wakes_between_commands`: exercises the
//!   `ContinuationProgress::OwnerEnded` arms (`Continuing`/`Resuming` with
//!   `owner_ended == true` and unconditional `Ended`) with a queued
//!   `NativeAcquire::Pump`, verifying `sync_pending_host_service` flips under
//!   the lock and wakes Main with zero drift and zero poll-fallback ticks.
//!
//! ## Negative controls (interleaving-sensitive, deadlock-free)
//! - `nc1_flag_published_after_unlock_drifts_under_lock`: publishes
//!   `pending_host_service_fast` outside the mutex; Loom catches the schedule
//!   where Main holds the lock and observes `has_pending_host_service() !=
//!   (queued_native_work(&state) == NativeWork::Ready)`.
//! - `nc2_omit_metadata_notify_requires_bounded_poll_fallback`: omits
//!   `metadata_changed.notify_all()` on enqueue while running production's
//!   bounded poll-fallback loop (deadlock-free across every Loom schedule);
//!   Loom catches the schedule where Main entered `IdleWindow::BetweenCommands`
//!   before enqueue and had to rely on a bounded poll fallback tick.

use loom::sync::atomic::{AtomicBool, Ordering};
use loom::sync::{Arc, Condvar, Mutex};
use loom::thread;
use std::collections::{BTreeMap, VecDeque};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ServiceKind {
    NativeHost,
    MainJob,
}

#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ServicePhase {
    Reserved,
    Serving,
    ServingAfterWait,
    PendingNative,
    RealWait,
    ModalRealWait,
    Reacquiring,
    Continuing,
    Resuming,
    Ended,
}

#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NativeAcquire {
    Pump,
    Service(u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NativeWork {
    Ready,
    Idle,
}

#[derive(Clone, Copy, Debug)]
struct ServiceMetadata {
    kind: ServiceKind,
    phase: ServicePhase,
    /// Abstracts `waits.get(&metadata.requester) == Some(&Wait::Exited)` for
    /// `Continuing | Resuming` in `Control::continuation_progress`.
    owner_ended: bool,
}

#[derive(Clone, Copy, Debug, Default)]
struct BugKnobs {
    /// Bug 1: publish `pending_host_service_fast` AFTER dropping `state` lock.
    publish_flag_after_unlock: bool,
    /// Bug 2: omit `metadata_changed.notify_all()` after enqueueing a service.
    omit_metadata_notify: bool,
}

#[derive(Default)]
struct ControlState {
    services: BTreeMap<u64, ServiceMetadata>,
    pending_services: VecDeque<u64>,
    pending_acquires: VecDeque<NativeAcquire>,
    main_in_idle_window: bool,
    metadata_epoch: u64,
    poll_fallback_ticks: usize,
    drained_main_jobs: usize,
    drained_native_hosts: usize,
    drained_pump_acquires: usize,
    done: bool,
}

impl ControlState {
    /// Models `Control::continuation_progress == ContinuationProgress::OwnerEnded`
    /// in `scheduler.rs:6472-6503`: `Ended` is unconditionally `OwnerEnded`,
    /// `Continuing | Resuming` check `owner_ended` (abstracting
    /// `waits.get(&metadata.requester) == Some(&Wait::Exited)`), and all other
    /// phases return `false`.
    fn continuation_owner_ended(metadata: &ServiceMetadata) -> bool {
        match metadata.phase {
            ServicePhase::Ended => true,
            ServicePhase::Continuing | ServicePhase::Resuming => metadata.owner_ended,
            ServicePhase::Reserved
            | ServicePhase::Serving
            | ServicePhase::ServingAfterWait
            | ServicePhase::PendingNative
            | ServicePhase::RealWait
            | ServicePhase::ModalRealWait
            | ServicePhase::Reacquiring => false,
        }
    }

    /// Models `Control::pending_native` in `scheduler.rs:6472-6517`: checks all
    /// service kinds for `PendingNative | RealWait` or
    /// `ContinuationProgress::OwnerEnded`.
    fn pending_native(&self) -> NativeWork {
        if self.services.values().any(|m| {
            matches!(m.phase, ServicePhase::PendingNative | ServicePhase::RealWait)
                || Self::continuation_owner_ended(m)
        }) {
            NativeWork::Ready
        } else {
            NativeWork::Idle
        }
    }

    /// Models `Control::main_job_dispatch_eligible` in `scheduler.rs`.
    fn main_job_dispatch_eligible(&self) -> bool {
        !self.services.values().any(|metadata| match metadata.kind {
            ServiceKind::NativeHost => matches!(
                metadata.phase,
                ServicePhase::Serving
                    | ServicePhase::ServingAfterWait
                    | ServicePhase::ModalRealWait
                    | ServicePhase::Reacquiring
            ),
            ServiceKind::MainJob => metadata.phase != ServicePhase::Reserved,
        })
    }

    /// Models `Control::queued_native_work` in `scheduler.rs`
    /// (including M6 empty-queue fast return).
    fn queued_native_work(&self) -> NativeWork {
        if self.pending_acquires.is_empty() && self.pending_services.is_empty() {
            return NativeWork::Idle;
        }
        let main_job_eligible = self.main_job_dispatch_eligible();
        let has_acquire = self.pending_acquires.iter().any(|acquire| match acquire {
            NativeAcquire::Pump => self.pending_native() == NativeWork::Ready,
            NativeAcquire::Service(key) => self
                .services
                .get(key)
                .is_some_and(|m| m.phase == ServicePhase::Reacquiring),
        });
        let has_service = self.pending_services.iter().any(|key| {
            self.services
                .get(key)
                .is_some_and(|metadata| match metadata.phase {
                    ServicePhase::Reserved => {
                        metadata.kind == ServiceKind::NativeHost || main_job_eligible
                    }
                    ServicePhase::Resuming | ServicePhase::Ended => true,
                    ServicePhase::Serving
                    | ServicePhase::PendingNative
                    | ServicePhase::RealWait
                    | ServicePhase::ModalRealWait
                    | ServicePhase::Reacquiring
                    | ServicePhase::ServingAfterWait
                    | ServicePhase::Continuing => false,
                })
        });
        if has_acquire || has_service {
            NativeWork::Ready
        } else {
            NativeWork::Idle
        }
    }
}

struct ControlModel {
    state: Mutex<ControlState>,
    metadata_changed: Condvar,
    pending_host_service_fast: AtomicBool,
    knobs: BugKnobs,
}

impl ControlModel {
    fn new(knobs: BugKnobs) -> Self {
        Self {
            state: Mutex::new(ControlState::default()),
            metadata_changed: Condvar::new(),
            pending_host_service_fast: AtomicBool::new(false),
            knobs,
        }
    }

    /// Mirrors `Control::sync_pending_host_service(&state)` inside
    /// `ControlStateGuard::drop` / `into_raw_synced`.
    fn sync_pending_host_service(&self, state: &ControlState) {
        let pending = state.queued_native_work() == NativeWork::Ready;
        if self.pending_host_service_fast.load(Ordering::Relaxed) != pending {
            self.pending_host_service_fast
                .store(pending, Ordering::Release);
        }
    }

    /// Single helper mirroring `Control::has_pending_host_service()`.
    fn has_pending_host_service(&self) -> bool {
        self.pending_host_service_fast.load(Ordering::Acquire)
    }

    fn notify_metadata(&self) {
        {
            let mut state = self.state.lock().unwrap();
            state.metadata_epoch += 1;
        }
        self.metadata_changed.notify_all();
    }

    fn submit_service(&self, key: u64, kind: ServiceKind) {
        let desired_after_unlock;
        {
            let mut state = self.state.lock().unwrap();
            state.services.insert(
                key,
                ServiceMetadata {
                    kind,
                    phase: ServicePhase::Reserved,
                    owner_ended: false,
                },
            );
            state.pending_services.push_back(key);
            desired_after_unlock = state.queued_native_work() == NativeWork::Ready;
            if !self.knobs.publish_flag_after_unlock {
                self.sync_pending_host_service(&state);
            }
        }
        if self.knobs.publish_flag_after_unlock {
            self.pending_host_service_fast
                .store(desired_after_unlock, Ordering::Release);
        }
        if !self.knobs.omit_metadata_notify {
            self.notify_metadata();
        }
    }

    fn drain_one_eligible_locked(&self, state: &mut ControlState) -> bool {
        let allow_main_job = state.main_job_dispatch_eligible();
        let mut deferred = VecDeque::new();
        let mut drained = false;
        while let Some(key) = state.pending_services.pop_front() {
            let eligible = state.services.get(&key).is_some_and(|m| match m.phase {
                ServicePhase::Reserved => m.kind == ServiceKind::NativeHost || allow_main_job,
                ServicePhase::Resuming | ServicePhase::Ended => true,
                _ => false,
            });
            if eligible && !drained {
                if let Some(meta) = state.services.remove(&key) {
                    match meta.kind {
                        ServiceKind::NativeHost => state.drained_native_hosts += 1,
                        ServiceKind::MainJob => state.drained_main_jobs += 1,
                    }
                    drained = true;
                }
            } else {
                deferred.push_back(key);
            }
        }
        state.pending_services = deferred;
        if !drained {
            if let Some(pos) = state.pending_acquires.iter().position(|acq| match acq {
                NativeAcquire::Pump => state.pending_native() == NativeWork::Ready,
                NativeAcquire::Service(k) => state
                    .services
                    .get(k)
                    .is_some_and(|m| m.phase == ServicePhase::Reacquiring),
            }) {
                if matches!(state.pending_acquires.remove(pos), Some(NativeAcquire::Pump)) {
                    state.drained_pump_acquires += 1;
                }
                drained = true;
            }
        }
        if drained {
            self.sync_pending_host_service(state);
        }
        drained
    }

    /// Main runs `between_commands` fast check, then enters
    /// `IdleWindow::BetweenCommands` until target services/pumps complete.
    fn main_between_commands_until(&self, expect_native: usize, expect_main_job: usize) {
        self.main_between_commands_until_counts(expect_native, expect_main_job, 0);
    }

    fn main_between_commands_until_counts(
        &self,
        expect_native: usize,
        expect_main_job: usize,
        expect_pump: usize,
    ) {
        // 1. Lock-free fast probe (`between_commands.rs`).
        if self.has_pending_host_service() {
            let mut state = self.state.lock().unwrap();
            assert_eq!(
                self.has_pending_host_service(),
                state.queued_native_work() == NativeWork::Ready,
                "WITNESS:flag_drifted_under_lock"
            );
            while self.drain_one_eligible_locked(&mut state) {}
        }

        // 2. `IdleWindow::BetweenCommands` loop (`scheduler.rs`).
        let mut state = self.state.lock().unwrap();
        loop {
            assert_eq!(
                self.has_pending_host_service(),
                state.queued_native_work() == NativeWork::Ready,
                "WITNESS:flag_drifted_under_lock"
            );
            while self.drain_one_eligible_locked(&mut state) {}
            if state.drained_native_hosts >= expect_native
                && state.drained_main_jobs >= expect_main_job
                && state.drained_pump_acquires >= expect_pump
            {
                state.main_in_idle_window = false;
                state.done = true;
                self.metadata_changed.notify_all();
                return;
            }
            state.main_in_idle_window = true;
            let seen_epoch = state.metadata_epoch;
            if self.knobs.omit_metadata_notify {
                // Production's bounded 100 us `wait_timeout` fallback: drop
                // lock, yield to let the producer run, re-lock, and count a
                // fallback tick if `metadata_epoch` did not advance while work
                // became ready. Deadlock-free across every Loom schedule.
                drop(state);
                thread::yield_now();
                state = self.state.lock().unwrap();
                if state.metadata_epoch == seen_epoch
                    && state.queued_native_work() == NativeWork::Ready
                {
                    state.poll_fallback_ticks += 1;
                }
            } else {
                while state.metadata_epoch == seen_epoch
                    && state.queued_native_work() != NativeWork::Ready
                {
                    state = self.metadata_changed.wait(state).unwrap();
                }
            }
        }
    }
}

#[test]
fn m1_native_host_and_pump_acquire_sync_under_lock() {
    loom::model(|| {
        let control = Arc::new(ControlModel::new(BugKnobs::default()));
        // Also seed a `PendingNative` service so `NativeAcquire::Pump` is real work.
        {
            let mut state = control.state.lock().unwrap();
            state.services.insert(
                10,
                ServiceMetadata {
                    kind: ServiceKind::NativeHost,
                    phase: ServicePhase::PendingNative,
                    owner_ended: false,
                },
            );
            control.sync_pending_host_service(&state);
            assert!(
                !control.has_pending_host_service(),
                "PendingNative alone without pending_acquires::Pump is idle"
            );
        }

        let owner_control = Arc::clone(&control);
        let owner = thread::spawn(move || {
            owner_control.submit_service(1, ServiceKind::NativeHost);
            {
                let mut state = owner_control.state.lock().unwrap();
                state.pending_acquires.push_back(NativeAcquire::Pump);
                owner_control.sync_pending_host_service(&state);
            }
            owner_control.notify_metadata();
        });

        control.main_between_commands_until(1, 0);
        owner.join().unwrap();

        let state = control.state.lock().unwrap();
        assert_eq!(state.drained_native_hosts, 1);
        assert_eq!(state.poll_fallback_ticks, 0);
    });
}

#[test]
fn m2_main_job_eligibility_across_modal_wait_release() {
    loom::model(|| {
        let control = Arc::new(ControlModel::new(BugKnobs::default()));
        // Seed an active `NativeHost` in `ModalRealWait`, which makes
        // `main_job_dispatch_eligible == false`.
        {
            let mut state = control.state.lock().unwrap();
            state.services.insert(
                99,
                ServiceMetadata {
                    kind: ServiceKind::NativeHost,
                    phase: ServicePhase::ModalRealWait,
                    owner_ended: false,
                },
            );
            control.sync_pending_host_service(&state);
            assert!(!control.has_pending_host_service());
        }

        let job_control = Arc::clone(&control);
        let job_owner = thread::spawn(move || {
            job_control.submit_service(2, ServiceKind::MainJob);
        });

        let modal_control = Arc::clone(&control);
        let modal_releaser = thread::spawn(move || {
            // Release `ModalRealWait` -> `Continuing`: `main_job_dispatch_eligible`
            // flips to `true`, so `sync_pending_host_service` publishes `true`
            // under the lock if the `MainJob` is already queued.
            {
                let mut state = modal_control.state.lock().unwrap();
                state.services.get_mut(&99).unwrap().phase = ServicePhase::Continuing;
                modal_control.sync_pending_host_service(&state);
            }
            modal_control.notify_metadata();
        });

        control.main_between_commands_until(0, 1);
        job_owner.join().unwrap();
        modal_releaser.join().unwrap();

        let state = control.state.lock().unwrap();
        assert_eq!(state.drained_main_jobs, 1);
        assert_eq!(state.poll_fallback_ticks, 0);
        assert!(
            !control.has_pending_host_service(),
            "flag clears after draining MainJob"
        );
    });
}

#[test]
fn m3_owner_ended_pump_acquire_wakes_between_commands() {
    // First confirm every `ContinuationProgress::OwnerEnded` arm matches
    // `scheduler.rs:6472-6517`: `Ended` unconditionally, and `Continuing` /
    // `Resuming` only when `owner_ended == true`.
    for (phase, owner_ended, expect_ready) in [
        (ServicePhase::Continuing, false, false),
        (ServicePhase::Continuing, true, true),
        (ServicePhase::Resuming, false, false),
        (ServicePhase::Resuming, true, true),
        (ServicePhase::Ended, false, true),
    ] {
        let mut st = ControlState::default();
        st.services.insert(
            7,
            ServiceMetadata {
                kind: ServiceKind::MainJob,
                phase,
                owner_ended,
            },
        );
        st.pending_acquires.push_back(NativeAcquire::Pump);
        assert_eq!(
            st.pending_native() == NativeWork::Ready,
            expect_ready,
            "pending_native mismatch for phase={phase:?} owner_ended={owner_ended}"
        );
        assert_eq!(
            st.queued_native_work() == NativeWork::Ready,
            expect_ready,
            "queued_native_work mismatch for phase={phase:?} owner_ended={owner_ended}"
        );
    }

    // Concurrent Loom schedule: a `MainJob` in `Resuming` with a queued
    // `NativeAcquire::Pump` is idle until its requester exits (`owner_ended = true`),
    // at which point `sync_pending_host_service` publishes `true` under the lock
    // and wakes Main's `IdleWindow::BetweenCommands` to drain the pump acquire.
    loom::model(|| {
        let control = Arc::new(ControlModel::new(BugKnobs::default()));
        {
            let mut state = control.state.lock().unwrap();
            state.services.insert(
                42,
                ServiceMetadata {
                    kind: ServiceKind::MainJob,
                    phase: ServicePhase::Resuming,
                    owner_ended: false,
                },
            );
            state.pending_acquires.push_back(NativeAcquire::Pump);
            control.sync_pending_host_service(&state);
            assert!(
                !control.has_pending_host_service(),
                "Resuming with live owner must not mark NativeAcquire::Pump ready"
            );
        }

        let owner_control = Arc::clone(&control);
        let owner = thread::spawn(move || {
            {
                let mut state = owner_control.state.lock().unwrap();
                state.services.get_mut(&42).unwrap().owner_ended = true;
                owner_control.sync_pending_host_service(&state);
            }
            owner_control.notify_metadata();
        });

        control.main_between_commands_until_counts(0, 0, 1);
        owner.join().unwrap();

        let state = control.state.lock().unwrap();
        assert_eq!(state.drained_pump_acquires, 1);
        assert_eq!(state.poll_fallback_ticks, 0);
        assert!(
            !control.has_pending_host_service(),
            "flag clears after draining NativeAcquire::Pump"
        );
    });
}

#[test]
#[should_panic(expected = "WITNESS:flag_drifted_under_lock")]
fn nc1_flag_published_after_unlock_drifts_under_lock() {
    loom::model(|| {
        let control = Arc::new(ControlModel::new(BugKnobs {
            publish_flag_after_unlock: true,
            omit_metadata_notify: false,
        }));
        let owner_control = Arc::clone(&control);
        let owner = thread::spawn(move || {
            owner_control.submit_service(1, ServiceKind::NativeHost);
        });
        control.main_between_commands_until(1, 0);
        owner.join().unwrap();
    });
}

#[test]
#[should_panic(expected = "WITNESS:poll_fallback_needed_without_metadata_notify")]
fn nc2_omit_metadata_notify_requires_bounded_poll_fallback() {
    loom::model(|| {
        let control = Arc::new(ControlModel::new(BugKnobs {
            publish_flag_after_unlock: false,
            omit_metadata_notify: true,
        }));
        let owner_control = Arc::clone(&control);
        let owner = thread::spawn(move || {
            owner_control.submit_service(1, ServiceKind::MainJob);
        });
        control.main_between_commands_until(0, 1);
        owner.join().unwrap();

        let state = control.state.lock().unwrap();
        assert_eq!(
            state.poll_fallback_ticks, 0,
            "WITNESS:poll_fallback_needed_without_metadata_notify"
        );
    });
}
