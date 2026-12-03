//! Cold predicate-gate ownership, including event-driven terminal poison.
use super::*;
use std::ops::{Deref, DerefMut};

static NEXT_GATE_THREAD: AtomicU64 = AtomicU64::new(1);
thread_local! {
    // No destructor or recycled OS identifier: zero always means unowned.
    static GATE_THREAD: u64 = issue_generation(&NEXT_GATE_THREAD)
        .expect("registry gate thread identity exhausted").get();
}
fn current_thread() -> u64 {
    GATE_THREAD.with(|thread| *thread)
}

/// The owner tag describes only a held real mutex, never substitutes for it.
/// Clearing precedes unlock; reacquisition restores it before inspecting state.
///
/// Every release path also publishes the phase word computed from the final
/// gated state (`Release`, still under the mutex), so a mutation of the
/// rendezvous phase or the catalog-transition flag can never become
/// invisible to the lock-free admission polls: there is exactly one
/// publication point per release, not one per mutation site.
pub(super) struct RegistryGuard<'a> {
    registry: &'a Registry,
    guard: Option<MutexGuard<'a, RegistryState>>,
}
impl<'a> RegistryGuard<'a> {
    fn new(registry: &'a Registry, guard: MutexGuard<'a, RegistryState>) -> Self {
        registry
            .gate
            .gate_owner
            .store(current_thread(), Ordering::Release);
        Self {
            registry,
            guard: Some(guard),
        }
    }
    fn take_for_wait(mut self) -> MutexGuard<'a, RegistryState> {
        if let Some(state) = self.guard.as_ref() {
            if self.registry.park.poisoned.load(Ordering::Acquire) {
                mark_all_entries_stop_requested(state);
            }
            self.registry.phase.publish(state);
        }
        self.registry.gate.gate_owner.store(0, Ordering::Release);
        self.guard.take().expect("live registry guard")
    }
}
impl Deref for RegistryGuard<'_> {
    type Target = RegistryState;
    fn deref(&self) -> &Self::Target {
        self.guard.as_deref().expect("live registry guard")
    }
}
impl DerefMut for RegistryGuard<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.guard.as_deref_mut().expect("live registry guard")
    }
}
impl Drop for RegistryGuard<'_> {
    fn drop(&mut self) {
        if let Some(state) = self.guard.take() {
            if self.registry.park.poisoned.load(Ordering::Acquire) {
                mark_all_entries_stop_requested(&state);
            }
            self.registry.phase.publish(&state);
            self.registry.gate.gate_owner.store(0, Ordering::Release);
            drop(state);
        }
    }
}

pub(super) fn mark_all_entries_stop_requested(state: &RegistryState) {
    for entry in state.entries.iter().skip(1) {
        entry.set_stop_requested();
    }
}

/// Counts threads inside a predicate-wait episode. A run-slice drop reads it
/// to decide whether the wake condvar can hold a waiter at all: the ticket is
/// taken before an episode's first predicate check and held across the whole
/// loop, so a waiter can only park while its ticket keeps the count nonzero.
pub(super) struct ParkTicket<'a> {
    registry: &'a Registry,
}

impl Registry {
    pub(super) fn park_ticket(&self) -> ParkTicket<'_> {
        self.park.parked.fetch_add(1, Ordering::SeqCst);
        ParkTicket { registry: self }
    }
}
impl Drop for ParkTicket<'_> {
    fn drop(&mut self) {
        self.registry.park.parked.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Registry {
    pub(super) fn gate_is_held_by_current_thread(&self) -> bool {
        self.gate.gate_owner.load(Ordering::Acquire) == current_thread()
    }

    /// The gate's tag for the thread holding it now, if any. A diagnostic
    /// read with no authority; it may be stale when the caller looks.
    pub(super) fn gate_holder(&self) -> Option<std::num::NonZeroU64> {
        std::num::NonZeroU64::new(self.gate.gate_owner.load(Ordering::Acquire))
    }

    /// Real failed acquisition of the predicate mutex. Fixtures use this to
    /// prove a waiter is about to park; it is not a sleep or a `Busy` guess.
    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn predicate_mutex_would_block(&self) -> bool {
        matches!(
            self.gate.state.try_lock(),
            Err(std::sync::TryLockError::WouldBlock)
        )
    }

    /// Internal stopped image prepare/commit or owner resume-drain admission.
    /// Never wait while retaining a gate, entry/root-table/allocator guard,
    /// or a callback into owner code.
    pub(super) fn lock_blocking(&self) -> Result<RegistryGuard<'_>, RegistrationError> {
        if self.park.poisoned.load(Ordering::Acquire) {
            return Err(RegistrationError::Poisoned);
        }
        if self.gate.gate_owner.load(Ordering::Acquire) == current_thread() {
            return Err(RegistrationError::Busy);
        }
        match self.gate.state.lock() {
            Ok(guard) => {
                let guard = RegistryGuard::new(self, guard);
                if self.park.poisoned.load(Ordering::Acquire) {
                    Err(RegistrationError::Poisoned)
                } else {
                    Ok(guard)
                }
            }
            Err(error) => {
                let guard = RegistryGuard::new(self, error.into_inner());
                self.poison_with_gate(&guard);
                Err(RegistrationError::Poisoned)
            }
        }
    }

    /// The stopped keeper's acquisition. At its call sites the keeper holds
    /// no other guard, and no gate holder waits on the keeper (every wait
    /// under the gate is the condvar wait that releases it), so this waits
    /// out a brief holder instead of refusing `Busy`. Its callers consume a
    /// stop or a receipt, and a transient refusal would drop it.
    /// Same-thread re-entry still refuses `Busy`.
    pub(super) fn lock_for_keeper(&self) -> Result<RegistryGuard<'_>, RegistrationError> {
        match self.lock() {
            Err(RegistrationError::Busy) => {
                #[cfg(any(test, feature = "test-support"))]
                super::test_fences::note_gate_contention();
                self.lock_blocking()
            }
            acquired => acquired,
        }
    }

    pub(super) fn lock(&self) -> Result<RegistryGuard<'_>, RegistrationError> {
        if self.park.poisoned.load(Ordering::Acquire) {
            return Err(RegistrationError::Poisoned);
        }
        match self.gate.state.try_lock() {
            Ok(guard) => {
                let guard = RegistryGuard::new(self, guard);
                if self.park.poisoned.load(Ordering::Acquire) {
                    Err(RegistrationError::Poisoned)
                } else {
                    Ok(guard)
                }
            }
            Err(std::sync::TryLockError::WouldBlock) => Err(RegistrationError::Busy),
            Err(std::sync::TryLockError::Poisoned(error)) => {
                // Install ownership BEFORE poison, avoiding recursive locking
                // while a recovered PoisonError still owns the real mutex.
                let guard = RegistryGuard::new(self, error.into_inner());
                self.poison_with_gate(&guard);
                Err(RegistrationError::Poisoned)
            }
        }
    }

    /// Poison the registry while already holding the canonical gate mutex,
    /// raising [`MutatorEntry::POLL_STOP_REQUESTED`] on every peer entry BEFORE
    /// publishing `park.poisoned = true` and waking parked waiters.
    pub(super) fn poison_with_gate(&self, state: &RegistryState) {
        mark_all_entries_stop_requested(state);
        self.publish_poison();
    }

    pub(super) fn poison(&self) {
        if self.gate.gate_owner.load(Ordering::Acquire) == current_thread() {
            self.publish_poison();
        } else {
            // No publication, collector callback or join holds the control
            // gate. Entry locks use try_lock, so they cannot reverse this edge.
            let guard = self
                .gate
                .state
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let guard = RegistryGuard::new(self, guard);
            self.poison_with_gate(&guard);
        }
    }
    fn publish_poison(&self) {
        self.park.poisoned.store(true, Ordering::Release);
        self.park.wake.notify_all();
    }

    pub(super) fn wait<'a>(
        &'a self,
        guard: RegistryGuard<'a>,
    ) -> Result<RegistryGuard<'a>, RegistrationError> {
        debug_assert!(std::ptr::eq(self, guard.registry));
        // Includes same-thread poison after the caller's predicate check. An
        // external poisoner must obtain the mutex, so it cannot notify in the
        // following check->atomic-release/wait gap.
        if self.park.poisoned.load(Ordering::Acquire) {
            return Err(RegistrationError::Poisoned);
        }
        match self.park.wake.wait(guard.take_for_wait()) {
            Ok(guard) => {
                let guard = RegistryGuard::new(self, guard);
                if self.park.poisoned.load(Ordering::Acquire) {
                    Err(RegistrationError::Poisoned)
                } else {
                    Ok(guard)
                }
            }
            Err(error) => {
                let guard = RegistryGuard::new(self, error.into_inner());
                self.poison_with_gate(&guard);
                Err(RegistrationError::Poisoned)
            }
        }
    }

    /// Same wake as [`Self::wait`]. A timeout returns the guard so the caller
    /// can recheck its predicate; it does not poison. The keeper's bounded
    /// stop (L6.7 K8) waits here, and test rows use it to bound a parked
    /// owner. Owners still park on [`Self::wait`].
    pub(super) fn wait_timeout<'a>(
        &'a self,
        guard: RegistryGuard<'a>,
        timeout: std::time::Duration,
    ) -> Result<RegistryGuard<'a>, RegistrationError> {
        debug_assert!(std::ptr::eq(self, guard.registry));
        if self.park.poisoned.load(Ordering::Acquire) {
            return Err(RegistrationError::Poisoned);
        }
        match self.park.wake.wait_timeout(guard.take_for_wait(), timeout) {
            Ok((guard, _)) => {
                let guard = RegistryGuard::new(self, guard);
                if self.park.poisoned.load(Ordering::Acquire) {
                    Err(RegistrationError::Poisoned)
                } else {
                    Ok(guard)
                }
            }
            Err(error) => {
                let (guard, _timed) = error.into_inner();
                let guard = RegistryGuard::new(self, guard);
                self.poison_with_gate(&guard);
                Err(RegistrationError::Poisoned)
            }
        }
    }
}
