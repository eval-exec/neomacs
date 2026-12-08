//! Exact atomic ownership & recursion-depth protocol for [`MutexPayload`]
//! (`PVM-ARCHITECTURE.md` r7 §3.1 item 2, §2 mutex edge).
//!
//! Kept free of `neovm-value`-specific types so the standalone Loom harness
//! (`crates/neovm-core/tests/e5-thread-control-loom/tests/owner_mutex_b22.rs`)
//! compiles and exhaustively verifies this exact production file under
//! `loom::sync::atomic` with zero `cfg(loom)` in production crates.

use super::RecursionDepth;
use super::mutex_atomic::{AtomicU32, AtomicU64, Ordering};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum MutexSerialLock {
    Acquired,
    Blocked,
    DepthExhausted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum MutexSerialUnlock {
    StillLocked,
    Released { had_waiters: bool },
    NotOwner,
}

/// Atomic ownership word + recursive lock depth embedded inside `MutexPayload`.
///
/// Layout of `owner_state`:
/// - Bit 0 (`WAITERS_BIT = 1`): set when a contended thread is about to park
///   or is parked on `Wait::Mutex(id)` in `Control`.
/// - Bits `1..=63`: `0` when unlocked, `(owner_ordinal + 1) << 1` when owned
///   by thread `owner_ordinal`.
///
/// Acquiring from unlocked uses `Acquire`; final release uses `Release`,
/// establishing the §2 mutex happens-before edge for both Main and parallel
/// owners without `&mut MutexPayload` aliasing.
#[derive(Debug)]
pub(crate) struct MutexLockState {
    owner_state: AtomicU64,
    depth: AtomicU32,
}

impl MutexLockState {
    pub(crate) const WAITERS_BIT: u64 = 1;

    pub(crate) fn new() -> Self {
        Self {
            owner_state: AtomicU64::new(0),
            depth: AtomicU32::new(0),
        }
    }

    #[inline(always)]
    const fn encode_owner(owner_ordinal: u64) -> Option<u64> {
        match owner_ordinal.checked_add(1) {
            Some(encoded) if encoded <= (u64::MAX >> 1) => Some(encoded << 1),
            _ => None,
        }
    }

    #[inline]
    pub(crate) fn load_owner_and_depth(&self) -> Option<(u64, RecursionDepth)> {
        let raw = self.owner_state.load(Ordering::Acquire);
        let owner_bits = raw >> 1;
        if owner_bits == 0 {
            return None;
        }
        let depth =
            RecursionDepth::new(self.depth.load(Ordering::Relaxed)).unwrap_or(RecursionDepth::ONE);
        Some((owner_bits - 1, depth))
    }

    #[inline]
    pub(crate) fn is_owned_by(&self, owner_ordinal: u64) -> bool {
        let Some(tag) = Self::encode_owner(owner_ordinal) else {
            return false;
        };
        (self.owner_state.load(Ordering::Acquire) & !Self::WAITERS_BIT) == tag
    }

    /// Turn-free uncontended lock fast path (`PVM-ARCHITECTURE.md` r7 §3.1
    /// item 2, B22): acquires an unlocked uncontended mutex or increments
    /// recursive depth when already owned by `owner_ordinal`.
    ///
    /// Returns `false` on contention, `WAITERS_BIT` on an unlocked word,
    /// recursive depth overflow (`u32::MAX`), or unencodable ordinal so the
    /// caller escapes to the serial `Control` path.
    #[inline(always)]
    pub(crate) fn try_lock_uncontended(&self, owner_ordinal: u64) -> bool {
        let Some(tag) = Self::encode_owner(owner_ordinal) else {
            return false;
        };
        match self
            .owner_state
            .compare_exchange(0, tag, Ordering::Acquire, Ordering::Relaxed)
        {
            Ok(_) => {
                self.depth.store(1, Ordering::Relaxed);
                true
            }
            Err(cur) if (cur & !Self::WAITERS_BIT) == tag => {
                let d = self.depth.load(Ordering::Relaxed);
                let Some(next) = d.checked_add(1) else {
                    return false;
                };
                self.depth.store(next, Ordering::Relaxed);
                true
            }
            Err(_) => false,
        }
    }

    /// Turn-free uncontended unlock fast path (`PVM-ARCHITECTURE.md` r7 §3.1
    /// item 2, B22; GNU `lisp_mutex_unlock` + `mutex_unlock_callback`,
    /// `src/thread.c:259-271, 372-379`):
    /// - Nested recursive unlock (`depth > 1`) decrements depth with no RMW
    ///   and does NOT check pending signals (matching GNU `thread.c:264-265`).
    /// - Final unlock (`depth == 1`) checks `WAITERS_BIT` and `signal_pending`
    ///   before releasing via `CAS(tag -> 0, Release)`. If a waiter set
    ///   `WAITERS_BIT` or a `thread-signal`/quit is pending, returns `false`
    ///   WITHOUT releasing so the caller takes the serial path to release,
    ///   wake waiters, and deliver the pending signal.
    #[inline(always)]
    pub(crate) fn try_unlock_uncontended(
        &self,
        owner_ordinal: u64,
        signal_pending: impl FnOnce() -> bool,
    ) -> bool {
        let Some(tag) = Self::encode_owner(owner_ordinal) else {
            return false;
        };
        let raw = self.owner_state.load(Ordering::Relaxed);
        if (raw & !Self::WAITERS_BIT) != tag {
            return false;
        }
        let d = self.depth.load(Ordering::Relaxed);
        if d > 1 {
            self.depth.store(d - 1, Ordering::Relaxed);
            return true;
        }
        if d != 1 || (raw & Self::WAITERS_BIT) != 0 || signal_pending() {
            return false;
        }
        self.owner_state
            .compare_exchange(tag, 0, Ordering::Release, Ordering::Relaxed)
            .is_ok()
    }

    /// Serial/contended lock path (`ThreadManager::mutex_lock`): acquires if
    /// unlocked or already owned by `owner_ordinal`; otherwise atomically sets
    /// `WAITERS_BIT` on the live owner word before returning `Blocked` so the
    /// holder cannot take the turn-free unlock path without waking waiters.
    pub(crate) fn lock_serial_or_mark_waiter(&self, owner_ordinal: u64) -> MutexSerialLock {
        let Some(tag) = Self::encode_owner(owner_ordinal) else {
            return MutexSerialLock::Blocked;
        };
        loop {
            let cur = self.owner_state.load(Ordering::Acquire);
            let owner_part = cur & !Self::WAITERS_BIT;
            if owner_part == 0 {
                let next = tag | (cur & Self::WAITERS_BIT);
                if self
                    .owner_state
                    .compare_exchange_weak(cur, next, Ordering::Acquire, Ordering::Relaxed)
                    .is_ok()
                {
                    self.depth.store(1, Ordering::Relaxed);
                    return MutexSerialLock::Acquired;
                }
            } else if owner_part == tag {
                let d = self.depth.load(Ordering::Relaxed);
                let Some(next) = d.checked_add(1) else {
                    return MutexSerialLock::DepthExhausted;
                };
                self.depth.store(next, Ordering::Relaxed);
                return MutexSerialLock::Acquired;
            } else {
                if (cur & Self::WAITERS_BIT) == 0
                    && self
                        .owner_state
                        .compare_exchange_weak(
                            cur,
                            cur | Self::WAITERS_BIT,
                            Ordering::AcqRel,
                            Ordering::Relaxed,
                        )
                        .is_err()
                {
                    continue;
                }
                return MutexSerialLock::Blocked;
            }
        }
    }

    /// Serial relock after `condition-wait` (`ThreadManager::mutex_relock_after_wait`):
    /// acquires from unlocked restoring `depth`, or marks `WAITERS_BIT` and
    /// returns `Blocked`.
    pub(crate) fn relock_serial_or_mark_waiter(
        &self,
        owner_ordinal: u64,
        depth: RecursionDepth,
    ) -> MutexSerialLock {
        let Some(tag) = Self::encode_owner(owner_ordinal) else {
            return MutexSerialLock::Blocked;
        };
        loop {
            let cur = self.owner_state.load(Ordering::Acquire);
            let owner_part = cur & !Self::WAITERS_BIT;
            if owner_part == 0 {
                let next = tag | (cur & Self::WAITERS_BIT);
                if self
                    .owner_state
                    .compare_exchange_weak(cur, next, Ordering::Acquire, Ordering::Relaxed)
                    .is_ok()
                {
                    self.depth.store(depth.get(), Ordering::Relaxed);
                    return MutexSerialLock::Acquired;
                }
            } else {
                if (cur & Self::WAITERS_BIT) == 0
                    && self
                        .owner_state
                        .compare_exchange_weak(
                            cur,
                            cur | Self::WAITERS_BIT,
                            Ordering::AcqRel,
                            Ordering::Relaxed,
                        )
                        .is_err()
                {
                    continue;
                }
                return MutexSerialLock::Blocked;
            }
        }
    }

    /// Serial unlock (`ThreadManager::mutex_unlock`): decrements depth or
    /// releases ownership with `Release` ordering, clearing `WAITERS_BIT` and
    /// reporting whether waiters were marked.
    pub(crate) fn unlock_serial(&self, owner_ordinal: u64) -> MutexSerialUnlock {
        let Some(tag) = Self::encode_owner(owner_ordinal) else {
            return MutexSerialUnlock::NotOwner;
        };
        let raw = self.owner_state.load(Ordering::Relaxed);
        if (raw & !Self::WAITERS_BIT) != tag {
            return MutexSerialUnlock::NotOwner;
        }
        let d = self.depth.load(Ordering::Relaxed);
        if d > 1 {
            self.depth.store(d - 1, Ordering::Relaxed);
            return MutexSerialUnlock::StillLocked;
        }
        let prev = self.owner_state.swap(0, Ordering::Release);
        MutexSerialUnlock::Released {
            had_waiters: (prev & Self::WAITERS_BIT) != 0,
        }
    }

    /// Serial release for `condition-wait` (`ThreadManager::mutex_unlock_for_wait`):
    /// clears ownership regardless of recursion depth and returns the prior depth.
    pub(crate) fn unlock_for_wait_serial(&self, owner_ordinal: u64) -> Option<RecursionDepth> {
        let tag = Self::encode_owner(owner_ordinal)?;
        let raw = self.owner_state.load(Ordering::Relaxed);
        if (raw & !Self::WAITERS_BIT) != tag {
            return None;
        }
        let d = RecursionDepth::new(self.depth.load(Ordering::Relaxed))?;
        self.owner_state.swap(0, Ordering::Release);
        Some(d)
    }

    /// Test-only helper to pre-seed recursive lock depth (e.g. `u32::MAX`) for
    /// deterministic recursion-depth-overflow tests.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn set_depth_for_test(&self, depth: u32) {
        self.depth.store(depth, Ordering::Relaxed);
    }

    /// Test-only raw word reader for Loom postcondition checks.
    #[cfg(any(test, feature = "test-support"))]
    #[allow(dead_code)]
    pub(crate) fn owner_state_raw_for_test(&self) -> u64 {
        self.owner_state.load(Ordering::Acquire)
    }

    /// Test-only negative control: blindly releases ownership via `store(0)`
    /// without checking `WAITERS_BIT`, proving why `try_unlock_uncontended`'s
    /// `CAS(tag -> 0)` is required to prevent lost wakeups.
    #[cfg(any(test, feature = "test-support"))]
    #[allow(dead_code)]
    pub(crate) fn unlock_skip_waiters_negative_control(&self, owner_ordinal: u64) -> bool {
        let Some(tag) = Self::encode_owner(owner_ordinal) else {
            return false;
        };
        let raw = self.owner_state.load(Ordering::Relaxed);
        if (raw & !Self::WAITERS_BIT) != tag {
            return false;
        }
        let d = self.depth.load(Ordering::Relaxed);
        if d > 1 {
            self.depth.store(d - 1, Ordering::Relaxed);
            return true;
        }
        self.owner_state.store(0, Ordering::Release);
        true
    }
}
