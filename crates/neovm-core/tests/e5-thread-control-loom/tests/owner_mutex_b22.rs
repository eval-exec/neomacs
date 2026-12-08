//! Loom verification for Step 8b-2 (B22) owner-local uncontended mutex
//! protocol (`PVM-ARCHITECTURE.md` r7 §3.1 item 2, §2 mutex edge).
//!
//! Includes the EXACT production `MutexLockState` implementation from
//! `crates/neovm-value/src/heap_types/threading/mutex_protocol.rs` compiled
//! directly against `loom::sync::atomic` (zero `cfg(loom)` in production
//! crates) and composes it with the L1-serialized `Control` wait/wake bridge
//! (`lock_serial_or_mark_waiter`, `unlock_serial`, `unlock_for_wait_serial`,
//! `relock_serial_or_mark_waiter`).
//!
//! Verifies:
//! 1. Mutual exclusion, recursive `depth > 1` lock/unlock (`try_lock_uncontended`
//!    / `try_unlock_uncontended` / `unlock_serial`), and Acquire/Release
//!    happens-before visibility on non-atomic protected data (`UnsafeCell`).
//! 2. Zero lost wakeups across 2-thread and 3-thread contention interleavings.
//! 3. `condition-wait` lifecycle (`unlock_for_wait_serial` + `relock_serial_or_mark_waiter`)
//!    with `depth > 1` restoration, waking mutex waiters on `unlock_for_wait`,
//!    and contending on relock when the notifier still holds the mutex.
//! 4. Negative control (`#[should_panic]`): calling
//!    `unlock_skip_waiters_negative_control` (omitting `WAITERS_BIT` CAS on
//!    final unlock) produces a lost-wakeup counterexample.

mod mutex_atomic {
    pub(crate) use loom::sync::atomic::{AtomicU32, AtomicU64, Ordering};
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecursionDepth(std::num::NonZeroU32);

impl RecursionDepth {
    pub const ONE: Self = Self(std::num::NonZeroU32::MIN);

    pub const fn new(count: u32) -> Option<Self> {
        match std::num::NonZeroU32::new(count) {
            Some(depth) => Some(Self(depth)),
            None => None,
        }
    }

    pub const fn get(self) -> u32 {
        self.0.get()
    }

    pub fn checked_increment(self) -> Option<Self> {
        self.get().checked_add(1).and_then(Self::new)
    }
}

#[allow(dead_code, unexpected_cfgs)]
#[path = "../../../../neovm-value/src/heap_types/threading/mutex_protocol.rs"]
mod mutex_protocol;

use loom::cell::UnsafeCell;
use loom::sync::{Arc, Condvar, Mutex};
use loom::thread;
use mutex_protocol::{MutexLockState, MutexSerialLock, MutexSerialUnlock};

struct HarnessMutex {
    lock: MutexLockState,
    /// Models L1 serial turn / WorldLock serializing slow-path wait registration
    /// against slow-path unlock + wake and condition-variable wait/notify.
    l1_and_control: Mutex<ControlState>,
    mutex_cv: Condvar,
    cond_cv: Condvar,
    /// Non-atomic protected state: Loom's `UnsafeCell` detects any data race if
    /// Acquire/Release happens-before or mutual exclusion is broken.
    protected: UnsafeCell<u64>,
}

struct ControlState {
    mutex_waiters: usize,
    mutex_wake_epoch: u64,
    cond_ready: bool,
    cond_wake_epoch: u64,
}

impl HarnessMutex {
    fn new() -> Self {
        Self {
            lock: MutexLockState::new(),
            l1_and_control: Mutex::new(ControlState {
                mutex_waiters: 0,
                mutex_wake_epoch: 0,
                cond_ready: false,
                cond_wake_epoch: 0,
            }),
            mutex_cv: Condvar::new(),
            cond_cv: Condvar::new(),
            protected: UnsafeCell::new(0),
        }
    }

    /// Full lock: turn-free fast path, else L1-serialized mark-waiter + park.
    fn lock(&self, owner: u64) {
        if self.lock.try_lock_uncontended(owner) {
            return;
        }
        let mut guard = self.l1_and_control.lock().unwrap();
        loop {
            match self.lock.lock_serial_or_mark_waiter(owner) {
                MutexSerialLock::Acquired => return,
                MutexSerialLock::DepthExhausted => panic!("unexpected depth exhaustion"),
                MutexSerialLock::Blocked => {}
            }
            guard.mutex_waiters += 1;
            let seen_epoch = guard.mutex_wake_epoch;
            while guard.mutex_wake_epoch == seen_epoch {
                guard = self.mutex_cv.wait(guard).unwrap();
            }
            guard.mutex_waiters -= 1;
        }
    }

    /// Full unlock: turn-free fast path, else L1-serialized `unlock_serial` + wake.
    fn unlock(&self, owner: u64) {
        if self.lock.try_unlock_uncontended(owner, || false) {
            return;
        }
        let mut guard = self.l1_and_control.lock().unwrap();
        match self.lock.unlock_serial(owner) {
            MutexSerialUnlock::StillLocked => {}
            MutexSerialUnlock::Released { had_waiters } => {
                if had_waiters {
                    guard.mutex_wake_epoch += 1;
                    self.mutex_cv.notify_all();
                }
            }
            MutexSerialUnlock::NotOwner => panic!("unlock by non-owner {owner}"),
        }
    }

    /// Full `condition-wait` using production `unlock_for_wait_serial` +
    /// `relock_serial_or_mark_waiter`, mirroring `green/condition_wait.rs`.
    fn condition_wait(&self, owner: u64) -> RecursionDepth {
        let mut guard = self.l1_and_control.lock().unwrap();
        let saved_depth = self
            .lock
            .unlock_for_wait_serial(owner)
            .expect("condition-wait caller must hold mutex");
        // GNU `lisp_mutex_unlock_for_wait` unconditionally broadcasts mutex waiters.
        guard.mutex_wake_epoch += 1;
        self.mutex_cv.notify_all();

        let seen_cond_epoch = guard.cond_wake_epoch;
        while !guard.cond_ready && guard.cond_wake_epoch == seen_cond_epoch {
            guard = self.cond_cv.wait(guard).unwrap();
        }

        // Reacquire the mutex at `saved_depth` (contending via WAITERS_BIT if held).
        loop {
            match self.lock.relock_serial_or_mark_waiter(owner, saved_depth) {
                MutexSerialLock::Acquired => return saved_depth,
                MutexSerialLock::DepthExhausted => panic!("unexpected depth exhaustion on relock"),
                MutexSerialLock::Blocked => {}
            }
            guard.mutex_waiters += 1;
            let seen_epoch = guard.mutex_wake_epoch;
            while guard.mutex_wake_epoch == seen_epoch {
                guard = self.mutex_cv.wait(guard).unwrap();
            }
            guard.mutex_waiters -= 1;
        }
    }

    /// `condition-notify` while caller holds the mutex (caller unlocks afterwards,
    /// exercising the contended `relock_serial_or_mark_waiter` path).
    fn condition_notify_while_holding(&self) {
        let mut guard = self.l1_and_control.lock().unwrap();
        guard.cond_ready = true;
        guard.cond_wake_epoch += 1;
        self.cond_cv.notify_all();
    }
}

#[test]
fn b22_two_owners_recursive_depth_mutual_exclusion_and_zero_lost_wakeups() {
    loom::model(|| {
        let m = Arc::new(HarnessMutex::new());
        let m1 = Arc::clone(&m);
        let m2 = Arc::clone(&m);

        let t1 = thread::spawn(move || {
            // Exercise depth 1 -> 2 -> 3 -> 2 -> 1 -> 0 while racing t2.
            m1.lock(1);
            m1.lock(1);
            m1.lock(1);
            m1.protected.with_mut(|p| unsafe { *p += 1 });
            // Nested unlocks must keep exclusion even if WAITERS_BIT is set.
            m1.unlock(1);
            m1.protected.with_mut(|p| unsafe { *p += 2 });
            m1.unlock(1);
            m1.protected.with_mut(|p| unsafe { *p += 4 });
            // Final unlock must observe WAITERS_BIT and wake t2.
            m1.unlock(1);
        });
        let t2 = thread::spawn(move || {
            m2.lock(2);
            m2.lock(2);
            m2.protected.with_mut(|p| unsafe { *p += 10 });
            m2.unlock(2);
            m2.unlock(2);
        });

        t1.join().unwrap();
        t2.join().unwrap();
        let final_val = m.protected.with(|p| unsafe { *p });
        assert_eq!(final_val, 17);
        assert_eq!(m.lock.owner_state_raw_for_test(), 0);
    });
}

#[test]
fn b22_three_threads_contended_broadcast_zero_lost_wakeups() {
    let mut builder = loom::model::Builder::new();
    builder.preemption_bound = Some(2);
    builder.check(|| {
        let m = Arc::new(HarnessMutex::new());
        let m1 = Arc::clone(&m);
        let m2 = Arc::clone(&m);

        let t1 = thread::spawn(move || {
            m1.lock(1);
            m1.protected.with_mut(|p| unsafe { *p += 1 });
            m1.unlock(1);
        });
        let t2 = thread::spawn(move || {
            m2.lock(2);
            m2.protected.with_mut(|p| unsafe { *p += 10 });
            m2.unlock(2);
        });
        // Main (ordinal 0) contends with both parallel owners.
        m.lock(0);
        m.protected.with_mut(|p| unsafe { *p += 100 });
        m.unlock(0);

        t1.join().unwrap();
        t2.join().unwrap();
        let final_val = m.protected.with(|p| unsafe { *p });
        assert_eq!(final_val, 111);
        assert_eq!(m.lock.owner_state_raw_for_test(), 0);
    });
}

#[test]
fn b22_condition_wait_unlock_for_wait_and_relock_preserves_depth_gt_1() {
    let mut builder = loom::model::Builder::new();
    builder.preemption_bound = Some(2);
    builder.check(|| {
        let m = Arc::new(HarnessMutex::new());
        // Thread 1 starts holding the mutex recursively at depth = 2 so
        // Thread 2 deterministically contends with `unlock_for_wait_serial`
        // (and Thread 1 deterministically contends with Thread 2's unlock when
        // running `relock_serial_or_mark_waiter`).
        m.lock(1);
        m.lock(1);
        m.protected.with_mut(|p| unsafe { *p += 1 });

        let m2 = Arc::clone(&m);
        let t2 = thread::spawn(move || {
            m2.lock(2);
            m2.protected.with_mut(|p| unsafe { *p += 10 });
            // Notify BEFORE unlocking so Thread 1's relock can race our unlock
            // and set WAITERS_BIT via `relock_serial_or_mark_waiter`.
            m2.condition_notify_while_holding();
            m2.unlock(2);
        });

        let saved = m.condition_wait(1);
        assert_eq!(saved.get(), 2);
        assert!(m.lock.is_owned_by(1));
        assert_eq!(m.lock.load_owner_and_depth(), Some((1, saved)));
        // Mutate protected state, unwind depth 2 -> 1 (must still hold mutex!),
        // mutate again, then unwind 1 -> 0.
        m.protected.with_mut(|p| unsafe { *p += 100 });
        m.unlock(1);
        assert_eq!(
            m.lock.load_owner_and_depth(),
            Some((1, RecursionDepth::ONE))
        );
        m.protected.with_mut(|p| unsafe { *p += 1000 });
        m.unlock(1);

        t2.join().unwrap();
        let final_val = m.protected.with(|p| unsafe { *p });
        assert_eq!(final_val, 1111);
        assert_eq!(m.lock.owner_state_raw_for_test(), 0);
    });
}

#[test]
#[should_panic(expected = "lost wakeup")]
fn b22_negative_control_skipping_waiters_bit_causes_lost_wakeup() {
    let saw_lost_wakeup = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = std::sync::Arc::clone(&saw_lost_wakeup);
    loom::model(move || {
        let m = Arc::new(HarnessMutex::new());
        // Pre-lock by owner 1 so owner 2 deterministically contends and sets
        // WAITERS_BIT + registers as waiter while owner 1 races buggy unlock.
        m.lock(1);
        let m2 = Arc::clone(&m);
        let t2 = thread::spawn(move || {
            let mut guard = m2.l1_and_control.lock().unwrap();
            if m2.lock.lock_serial_or_mark_waiter(2) == MutexSerialLock::Blocked {
                guard.mutex_waiters += 1;
            }
        });
        assert!(m.lock.unlock_skip_waiters_negative_control(1));
        t2.join().unwrap();
        let guard = m.l1_and_control.lock().unwrap();
        if guard.mutex_waiters > 0
            && guard.mutex_wake_epoch == 0
            && m.lock.owner_state_raw_for_test() == 0
        {
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    });
    assert!(
        !saw_lost_wakeup.load(std::sync::atomic::Ordering::SeqCst),
        "lost wakeup: mutex unlocked while waiter stranded with wake_epoch == 0"
    );
}
