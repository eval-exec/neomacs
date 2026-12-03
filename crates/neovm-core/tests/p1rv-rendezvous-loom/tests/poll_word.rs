//! Loom model for the per-owner `MutatorEntry::poll_word` (`POLL_STOP_REQUESTED`)
//! stop/resume/poison mirror protocol (`Part A`).
//!
//! Models the exact synchronization between:
//! - keeper `request()` setting `POLL_STOP_REQUESTED` under `gate` AFTER
//!   `request_epoch.store(epoch, Release)` for every `frozen` entry;
//! - owner `Mutator::poll()` fast path loading `poll_word` with `Acquire`,
//!   then verifying under `gate`, acknowledging, restoring, and clearing
//!   `POLL_STOP_REQUESTED` (`AcqRel`) UNDER `gate` before `finish_debt`;
//! - `NativeStopped` sleeping across two epochs and clearing on `leave_native`;
//! - `StartingStopped` promoted at `finish_debt` and frozen by the next stop;
//! - cross-thread `poison_with_gate` raising `POLL_STOP_REQUESTED` on all
//!   entries before publishing `park_poisoned` (`Release`).
#![forbid(unsafe_code)]

mod support;

use loom::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use loom::sync::{Arc, Condvar, Mutex};
use loom::thread;
use support::{check, negative};

const POLL_STOP_REQUESTED: u64 = 1 << 0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Idle,
    Stopping(u64),
    Tracing(u64),
    DrainingResumes,
    Poisoned,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    StartingStopped,
    Running,
    Stopped,
    NativeStopped,
    Resuming,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PollOutcome {
    Continue,
    Resumed(u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Error {
    Busy,
    Poisoned,
    Identity,
    Publication,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fault {
    None,
    /// Clear `POLL_STOP_REQUESTED` after releasing the gate (on the wrong side
    /// of `finish_debt`), allowing an unconditional clear to wipe out the next
    /// epoch's stop bit.
    ClearOutsideGate,
    /// Poison the registry without marking `POLL_STOP_REQUESTED` on entries.
    PoisonWithoutPollMark,
}

struct EntryState {
    mode: Mode,
    coverage_epoch: u64,
}

struct GateState {
    phase: Phase,
    epoch: u64,
    frozen: Vec<usize>,
    debt: Vec<usize>,
    entries: Vec<EntryState>,
}

struct PollWordRendezvous {
    gate: Mutex<GateState>,
    wake: Condvar,
    request_epoch: AtomicU64,
    park_poisoned: AtomicBool,
    poll_words: Vec<AtomicU64>,
    fault: Fault,
}

impl PollWordRendezvous {
    fn new(modes: &[Mode], fault: Fault) -> Self {
        let entries = modes
            .iter()
            .map(|&mode| EntryState {
                mode,
                coverage_epoch: 0,
            })
            .collect();
        let poll_words = (0..modes.len()).map(|_| AtomicU64::new(0)).collect();
        Self {
            gate: Mutex::new(GateState {
                phase: Phase::Idle,
                epoch: 0,
                frozen: Vec::new(),
                debt: Vec::new(),
                entries,
            }),
            wake: Condvar::new(),
            request_epoch: AtomicU64::new(0),
            park_poisoned: AtomicBool::new(false),
            poll_words,
            fault,
        }
    }

    fn poll_word_load(&self, owner: usize) -> u64 {
        self.poll_words[owner].load(Ordering::Acquire)
    }

    fn set_stop_requested(&self, owner: usize) {
        self.poll_words[owner].fetch_or(POLL_STOP_REQUESTED, Ordering::Release);
    }

    fn clear_stop_requested(&self, owner: usize) {
        self.poll_words[owner].fetch_and(!POLL_STOP_REQUESTED, Ordering::AcqRel);
    }

    fn request(&self) -> Result<u64, Error> {
        let mut gate = self.gate.lock().unwrap();
        if gate.phase == Phase::Poisoned || self.park_poisoned.load(Ordering::Acquire) {
            return Err(Error::Poisoned);
        }
        match gate.phase {
            Phase::Stopping(ep) | Phase::Tracing(ep) => return Ok(ep),
            Phase::DrainingResumes => return Err(Error::Busy),
            Phase::Idle => {}
            Phase::Poisoned => return Err(Error::Poisoned),
        }
        assert!(gate.debt.is_empty(), "ACTIVE_DEBT_ON_IDLE");
        let epoch = gate.epoch + 1;
        gate.epoch = epoch;
        let GateState {
            frozen, entries, ..
        } = &mut *gate;
        frozen.clear();
        for (idx, entry) in entries.iter_mut().enumerate() {
            if entry.mode != Mode::StartingStopped {
                frozen.push(idx);
                if entry.mode == Mode::NativeStopped {
                    entry.coverage_epoch = epoch;
                }
            }
        }
        gate.phase = Phase::Stopping(epoch);
        self.request_epoch.store(epoch, Ordering::Release);
        for &idx in &gate.frozen {
            self.set_stop_requested(idx);
        }
        self.wake.notify_all();
        Ok(epoch)
    }

    fn wait_all_stopped_and_resume(&self) -> Result<u64, Error> {
        let epoch = self.request()?;
        let mut gate = self.gate.lock().unwrap();
        loop {
            if gate.phase == Phase::Poisoned || self.park_poisoned.load(Ordering::Acquire) {
                return Err(Error::Poisoned);
            }
            // Fail-closed census check (`F4`): no `Running` owner outside `frozen`.
            for (idx, entry) in gate.entries.iter().enumerate() {
                if entry.mode == Mode::Running && !gate.frozen.contains(&idx) {
                    return Err(Error::Identity);
                }
            }
            let all_stopped = gate.frozen.iter().all(|&idx| {
                matches!(
                    gate.entries[idx].mode,
                    Mode::Stopped | Mode::NativeStopped
                )
            });
            if all_stopped {
                gate.phase = Phase::Tracing(epoch);
                break;
            }
            gate = self.wake.wait(gate).unwrap();
        }
        // Trace complete: transition to DrainingResumes (with debt for Stopped
        // owners) or directly to Idle (promoting StartingStopped) if all frozen
        // owners were NativeStopped.
        let GateState {
            frozen,
            debt,
            entries,
            ..
        } = &mut *gate;
        debt.clear();
        for &idx in frozen.iter() {
            if entries[idx].mode == Mode::Stopped {
                debt.push(idx);
            }
        }
        if gate.debt.is_empty() {
            gate.phase = Phase::Idle;
            for entry in &mut gate.entries {
                if entry.mode == Mode::StartingStopped {
                    entry.mode = Mode::Running;
                }
            }
        } else {
            gate.phase = Phase::DrainingResumes;
        }
        self.wake.notify_all();
        Ok(epoch)
    }

    fn wait_until_stop_requested(&self, owner: usize) {
        let mut gate = self.gate.lock().unwrap();
        while self.poll_word_load(owner) & POLL_STOP_REQUESTED == 0
            && gate.phase != Phase::Poisoned
            && !self.park_poisoned.load(Ordering::Acquire)
        {
            gate = self.wake.wait(gate).unwrap();
        }
    }

    fn wait_idle(&self) {
        let mut gate = self.gate.lock().unwrap();
        while !matches!(gate.phase, Phase::Idle | Phase::Poisoned) {
            gate = self.wake.wait(gate).unwrap();
        }
    }

    fn poison_with_gate(&self) {
        let mut gate = self.gate.lock().unwrap();
        gate.phase = Phase::Poisoned;
        if self.fault != Fault::PoisonWithoutPollMark {
            for idx in 0..gate.entries.len() {
                self.set_stop_requested(idx);
            }
        }
        self.park_poisoned.store(true, Ordering::Release);
        self.wake.notify_all();
    }

    fn enter_native(&self, owner: usize) -> Result<(), Error> {
        let mut gate = self.gate.lock().unwrap();
        if gate.phase == Phase::Poisoned || self.park_poisoned.load(Ordering::Acquire) {
            return Err(Error::Poisoned);
        }
        assert_eq!(gate.entries[owner].mode, Mode::Running);
        gate.entries[owner].mode = Mode::NativeStopped;
        gate.entries[owner].coverage_epoch = gate.epoch;
        self.wake.notify_all();
        Ok(())
    }

    fn leave_native(&self, owner: usize) -> Result<u64, Error> {
        let mut gate = self.gate.lock().unwrap();
        loop {
            if gate.phase == Phase::Poisoned || self.park_poisoned.load(Ordering::Acquire) {
                return Err(Error::Poisoned);
            }
            if matches!(gate.phase, Phase::Stopping(_) | Phase::Tracing(_)) {
                gate = self.wake.wait(gate).unwrap();
                continue;
            }
            assert_eq!(gate.entries[owner].mode, Mode::NativeStopped);
            gate.entries[owner].mode = Mode::Running;
            let ep = gate.entries[owner].coverage_epoch;
            self.clear_stop_requested(owner);
            self.wake.notify_all();
            return Ok(ep);
        }
    }

    fn poll(&self, owner: usize) -> Result<PollOutcome, Error> {
        // Fast path: single Acquire load of this owner's per-owner poll_word.
        if self.poll_word_load(owner) & POLL_STOP_REQUESTED == 0 {
            return Ok(PollOutcome::Continue);
        }
        self.poll_slow(owner)
    }

    fn poll_slow(&self, owner: usize) -> Result<PollOutcome, Error> {
        if self.park_poisoned.load(Ordering::Acquire) {
            return Err(Error::Poisoned);
        }
        let mut gate = self.gate.lock().unwrap();
        if gate.phase == Phase::Poisoned || self.park_poisoned.load(Ordering::Acquire) {
            return Err(Error::Poisoned);
        }
        let req = self.request_epoch.load(Ordering::Acquire);
        let is_frozen = gate.frozen.contains(&owner);
        let epoch = match (gate.phase, gate.entries[owner].mode) {
            (Phase::Poisoned, _) => return Err(Error::Poisoned),
            (Phase::Stopping(ep), Mode::Running) => {
                if !is_frozen {
                    return Err(Error::Identity);
                }
                if req != ep {
                    return Err(Error::Publication);
                }
                ep
            }
            (Phase::Tracing(_), Mode::Running) => return Err(Error::Publication),
            (Phase::Idle | Phase::DrainingResumes, Mode::Running) => {
                return Ok(PollOutcome::Continue);
            }
            (
                Phase::Idle | Phase::DrainingResumes | Phase::Stopping(_) | Phase::Tracing(_),
                Mode::StartingStopped,
            ) => return Ok(PollOutcome::Continue),
            (_, Mode::NativeStopped | Mode::Stopped | Mode::Resuming) => return Err(Error::Busy),
        };

        // Acknowledge stop and park until DrainingResumes / Idle / Poisoned.
        gate.entries[owner].mode = Mode::Stopped;
        gate.entries[owner].coverage_epoch = epoch;
        self.wake.notify_all();

        loop {
            if gate.phase == Phase::Poisoned || self.park_poisoned.load(Ordering::Acquire) {
                return Err(Error::Poisoned);
            }
            if matches!(gate.phase, Phase::DrainingResumes | Phase::Idle) {
                break;
            }
            gate = self.wake.wait(gate).unwrap();
        }

        // Restore image and clear POLL_STOP_REQUESTED under the gate BEFORE
        // finish_debt opens Phase::Idle for the next stop epoch.
        gate.entries[owner].mode = Mode::Resuming;
        gate.entries[owner].mode = Mode::Running;
        if self.fault != Fault::ClearOutsideGate {
            self.clear_stop_requested(owner);
        }
        gate.debt.retain(|&idx| idx != owner);
        if gate.debt.is_empty() && gate.phase == Phase::DrainingResumes {
            gate.phase = Phase::Idle;
            for entry in &mut gate.entries {
                if entry.mode == Mode::StartingStopped {
                    entry.mode = Mode::Running;
                }
            }
        }
        self.wake.notify_all();
        drop(gate);

        if self.fault == Fault::ClearOutsideGate {
            // BUG under negative control: clearing unconditionally AFTER
            // releasing the gate can wipe out epoch N+1's STOP bit!
            self.clear_stop_requested(owner);
        }
        Ok(PollOutcome::Resumed(epoch))
    }
}

#[test]
fn request_sets_stop_racing_poll_already_past_load() {
    check(2, || {
        let rv = Arc::new(PollWordRendezvous::new(&[Mode::Running], Fault::None));
        let keeper_rv = rv.clone();
        let keeper = thread::spawn(move || keeper_rv.wait_all_stopped_and_resume().unwrap());

        // Owner polls until it observes and completes epoch 1; the first poll
        // may race before `set_stop_requested`, and a subsequent poll must
        // observe `POLL_STOP_REQUESTED` without losing the stop.
        let resumed = loop {
            match rv.poll(0).unwrap() {
                PollOutcome::Continue => thread::yield_now(),
                PollOutcome::Resumed(ep) => break ep,
            }
        };
        let ep = keeper.join().unwrap();
        assert_eq!(ep, 1);
        assert_eq!(resumed, 1);
        assert_eq!(
            rv.poll_word_load(0) & POLL_STOP_REQUESTED,
            0,
            "clear-on-resume must lower POLL_STOP_REQUESTED"
        );
    });
}

#[test]
fn native_stopped_across_two_epochs_then_leave_native() {
    check(2, || {
        let rv = Arc::new(PollWordRendezvous::new(&[Mode::Running], Fault::None));
        rv.enter_native(0).unwrap();

        // Two stop/trace/resume epochs while owner 0 sleeps in NativeStopped.
        assert_eq!(rv.wait_all_stopped_and_resume().unwrap(), 1);
        assert_eq!(rv.wait_all_stopped_and_resume().unwrap(), 2);
        assert_ne!(
            rv.poll_word_load(0) & POLL_STOP_REQUESTED,
            0,
            "NativeStopped retains STOP bit until leave_native"
        );
        // Polling while NativeStopped in Idle fails closed with Busy (F4 delta 2).
        assert_eq!(rv.poll(0), Err(Error::Busy));

        // leave_native clears STOP bit under the gate and returns coverage_epoch == 2.
        assert_eq!(rv.leave_native(0).unwrap(), 2);
        assert_eq!(rv.poll_word_load(0) & POLL_STOP_REQUESTED, 0);

        // Epoch 3 races owner 0 now Running and must catch it via poll_word.
        let keeper_rv = rv.clone();
        let keeper = thread::spawn(move || keeper_rv.wait_all_stopped_and_resume().unwrap());
        loop {
            match rv.poll(0).unwrap() {
                PollOutcome::Continue => thread::yield_now(),
                PollOutcome::Resumed(ep) => {
                    assert_eq!(ep, 3);
                    break;
                }
            }
        }
        assert_eq!(keeper.join().unwrap(), 3);
        assert_eq!(rv.poll_word_load(0) & POLL_STOP_REQUESTED, 0);
    });
}

#[test]
fn starting_stopped_promoted_then_next_stop() {
    check(3, || {
        let rv = Arc::new(PollWordRendezvous::new(
            &[Mode::Running, Mode::StartingStopped],
            Fault::None,
        ));
        let owner0_rv = rv.clone();
        let owner0 = thread::spawn(move || {
            // Epoch 1: owner 0 polls, parks, restores, and promotes owner 1 at finish_debt.
            let ep1 = match owner0_rv.poll(0).unwrap() {
                PollOutcome::Resumed(ep) => ep,
                PollOutcome::Continue => {
                    owner0_rv.wait_until_stop_requested(0);
                    match owner0_rv.poll(0).unwrap() {
                        PollOutcome::Resumed(ep) => ep,
                        PollOutcome::Continue => panic!("stop lost on owner 0 epoch 1"),
                    }
                }
            };
            assert_eq!(ep1, 1);
            // Epoch 2: owner 0 participates again.
            owner0_rv.wait_until_stop_requested(0);
            match owner0_rv.poll(0).unwrap() {
                PollOutcome::Resumed(ep) => ep,
                PollOutcome::Continue => panic!("stop lost on owner 0 epoch 2"),
            }
        });

        let owner1_rv = rv.clone();
        let owner1 = thread::spawn(move || {
            // During epoch 1 owner 1 is StartingStopped: poll stays Continue
            // until promoted at finish_debt and frozen in epoch 2.
            owner1_rv.wait_until_stop_requested(1);
            match owner1_rv.poll(1).unwrap() {
                PollOutcome::Resumed(ep) => ep,
                PollOutcome::Continue => panic!("stop lost on owner 1 epoch 2"),
            }
        });

        // Epoch 1 freezes only owner 0; owner 1 (StartingStopped) stays clear.
        assert_eq!(rv.wait_all_stopped_and_resume().unwrap(), 1);
        assert_eq!(rv.poll_word_load(1) & POLL_STOP_REQUESTED, 0);
        rv.wait_idle();

        // Owner 1 was promoted to Running at finish_debt; epoch 2 freezes BOTH.
        assert_eq!(rv.wait_all_stopped_and_resume().unwrap(), 2);
        assert_eq!(owner0.join().unwrap(), 2);
        assert_eq!(owner1.join().unwrap(), 2);
        assert_eq!(rv.poll_word_load(0) & POLL_STOP_REQUESTED, 0);
        assert_eq!(rv.poll_word_load(1) & POLL_STOP_REQUESTED, 0);
    });
}

#[test]
fn cross_thread_poison_racing_poll() {
    check(2, || {
        let rv = Arc::new(PollWordRendezvous::new(&[Mode::Running], Fault::None));
        let poisoner_rv = rv.clone();
        let poisoner = thread::spawn(move || poisoner_rv.poison_with_gate());

        loop {
            match rv.poll(0) {
                Ok(PollOutcome::Continue) => thread::yield_now(),
                Err(Error::Poisoned) => break,
                other => panic!("unexpected poll outcome under poison: {other:?}"),
            }
        }
        poisoner.join().unwrap();
        assert_ne!(rv.poll_word_load(0) & POLL_STOP_REQUESTED, 0);
    });
}

#[test]
fn negative_unconditional_clear_outside_gate_loses_next_stop() {
    negative(2, "LOST_STOP_AFTER_WRONG_SIDE_CLEAR", || {
        let rv = Arc::new(PollWordRendezvous::new(
            &[Mode::Running],
            Fault::ClearOutsideGate,
        ));
        let keeper_rv = rv.clone();
        let keeper = thread::spawn(move || {
            assert_eq!(keeper_rv.wait_all_stopped_and_resume().unwrap(), 1);
            // Wait until finish_debt transitions back to Idle, then immediately
            // request epoch 2 while owner 0's wrong-side clear is in flight.
            keeper_rv.wait_idle();
            assert_eq!(keeper_rv.request().unwrap(), 2);
        });

        loop {
            match rv.poll(0).unwrap() {
                PollOutcome::Continue => thread::yield_now(),
                PollOutcome::Resumed(ep) => {
                    assert_eq!(ep, 1);
                    break;
                }
            }
        }
        keeper.join().unwrap();
        // Epoch 2 is now Phase::Stopping(2) with owner 0 frozen. If the
        // wrong-side clear ran after epoch 2's set_stop_requested, owner 0's
        // poll_word is 0 and poll() returns Continue — a LOST STOP.
        if rv.poll_word_load(0) & POLL_STOP_REQUESTED == 0 {
            assert_eq!(rv.poll(0), Ok(PollOutcome::Continue));
            panic!("LOST_STOP_AFTER_WRONG_SIDE_CLEAR");
        }
    });
}

#[test]
fn negative_poison_without_poll_mark_misses_poison_on_poll() {
    negative(2, "MISSED_POISON_ON_POLL_WORD", || {
        let rv = Arc::new(PollWordRendezvous::new(
            &[Mode::Running],
            Fault::PoisonWithoutPollMark,
        ));
        rv.poison_with_gate();
        if rv.poll(0) != Err(Error::Poisoned) {
            panic!("MISSED_POISON_ON_POLL_WORD");
        }
    });
}
