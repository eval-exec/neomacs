//! Unique keeper admission and epoch-bounded stopped access.

use super::sync::atomic::Ordering;
use std::convert::Infallible;
use std::fmt;
use std::marker::PhantomData;
use std::num::NonZeroU64;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[cfg(any(test, feature = "test-support"))]
use super::super::a8_probes;
use super::super::image::PublishedGcImage;
use super::super::{
    EntryPhase, EraCore, EraKeeper, MutatorEntry, MutatorKey, RegistrationError, Registry,
    RegistryGuard, RegistryState,
};
use super::control::{Mode, Phase, RequestId, RingClient, SerialClient};
use super::{
    RendezvousError, StoppedRootAdmission, entry_state, finish_debt, membership, request_with_gate,
    verify_stopped, wait, wait_timeout,
};
use crate::tagged::gc::scan_contract::ParallelStoppedMutatorsProof;
use crate::tagged::transport::{
    ParallelRootBatchReader, ParallelRootIdentity, PreparedParallelRootBatch, SharedRoot,
};

fn registration_error(error: RegistrationError) -> RendezvousError {
    error.into()
}

fn keeper(registry: &Registry) -> Result<(), RendezvousError> {
    keeper_thread(registry)
}

/// The keeper-thread check, for the rendezvous entry points outside a stop.
pub(super) fn keeper_thread(registry: &Registry) -> Result<(), RendezvousError> {
    if registry.keeper_thread != std::thread::current().id() {
        return Err(RendezvousError::Registration(
            RegistrationError::WrongThread,
        ));
    }
    Ok(())
}

struct CallbackAttempt<'a> {
    registry: &'a Registry,
    finished: bool,
}

impl Drop for CallbackAttempt<'_> {
    fn drop(&mut self) {
        if !self.finished {
            self.registry.poison();
        }
    }
}

#[must_use = "complete the stopped epoch explicitly; abandonment poisons and retains"]
pub struct AllStopped<'era> {
    registry: &'era Registry,
    epoch: NonZeroU64,
    traced: bool,
    finished: bool,
    _thread: PhantomData<Rc<()>>,
}

/// One serial grant issued under a keeper's stop (L6.7 K3). Opaque and
/// keeper-thread confined; `AllStopped::retire_serial_grant` consumes it.
#[must_use = "retire the grant once its ticket has come back"]
#[doc(hidden)]
#[derive(Debug)]
pub struct SerialGrant {
    id: RequestId,
    client: SerialClient,
    _thread: PhantomData<Rc<()>>,
}

static_assertions::assert_not_impl_any!(SerialGrant: Send, Sync, Clone, Copy);

/// Summary of retired symbol-table descriptors reclaimed under one grace stop
/// (E7-P.0 / N5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct SymbolTableGraceReclaim {
    pub reclaimed: usize,
    pub freed_bytes: usize,
}

/// Stop-bound multi-mutator grace receipt (E7-P.0 / N5).
///
/// Minted exclusively from `&mut AllStopped<'era>` on the keeper thread during
/// `Phase::Tracing(epoch)` after verifying that:
/// - the era is not poisoned,
/// - every frozen registered mutator is `Stopped` or `NativeStopped`
///   (`IN_SLICE == 0`, zero live `RunAccess` / `ExecutionActivation`), and
/// - the symbol sidecar is quiescent and not poisoned.
///
/// Cannot be forged, cloned, copied, or sent across threads; borrows the
/// exclusive `AllStopped` stop guard so no mutator can resume while the
/// receipt is live.
#[must_use = "consume the grace receipt during the stop or drop it explicitly"]
#[doc(hidden)]
pub struct EraGraceReceipt<'stop, 'era> {
    registry: &'era Registry,
    epoch: NonZeroU64,
    _stop: PhantomData<&'stop mut AllStopped<'era>>,
    _thread: PhantomData<Rc<()>>,
}

static_assertions::assert_not_impl_any!(EraGraceReceipt<'static, 'static>: Send, Sync, Clone, Copy);

impl<'stop, 'era> EraGraceReceipt<'stop, 'era> {
    /// The stop epoch that established quiescence for this receipt.
    #[inline]
    #[doc(hidden)]
    pub fn epoch(&self) -> NonZeroU64 {
        self.epoch
    }

    /// The heap identity this grace receipt is bound to.
    #[inline]
    #[doc(hidden)]
    pub fn heap_identity(&self) -> crate::tagged::gc::HeapIdentity {
        self.registry.heap
    }

    /// Reclaim all retired symbol-table predecessors (never `current`) for
    /// this era's `PublishedSymbolTables`.
    ///
    /// Refuses `Poisoned` (retaining every published and retired table) or
    /// `Busy` if the symbol sidecar or ledger metadata is unexpectedly held.
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub fn reclaim_symbol_tables(&mut self) -> Result<SymbolTableGraceReclaim, RegistrationError> {
        if self.registry.keeper_thread != std::thread::current().id() {
            return Err(RegistrationError::WrongThread);
        }
        if self.registry.park.poisoned.load(Ordering::Acquire) {
            return Err(RegistrationError::Poisoned);
        }
        self.registry.symbols.ready()?;
        // SAFETY: `self` was minted from `&mut AllStopped<'era>` on the keeper
        // thread during `Phase::Tracing(self.epoch)`, proving every frozen
        // registered mutator is stopped with `IN_SLICE == 0` (zero live
        // `RunAccess`, `ExecutionActivation`, or `PublicationView`) and no
        // mutator can resume while `&mut AllStopped` remains borrowed.
        let report = unsafe { self.registry.symbols.tables.reclaim_retired_after_grace() }
            .map_err(crate::tagged::gc::symbol_table::publication_error)?;
        Ok(SymbolTableGraceReclaim {
            reclaimed: report.reclaimed.get(),
            freed_bytes: report.freed_bytes.get(),
        })
    }
}

impl SerialGrant {
    /// Whom this grant's turn goes to: an owner's ticket or the Baton
    /// group's World turn (L6.7b b3).
    #[doc(hidden)]
    pub fn client(&self) -> SerialClient {
        self.client
    }
}

impl fmt::Debug for AllStopped<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AllStopped")
            .field("heap", &self.registry.heap)
            .field("epoch", &self.epoch)
            .field("traced", &self.traced)
            .finish_non_exhaustive()
    }
}

impl AllStopped<'_> {
    pub(in crate::tagged::gc) fn stopped_heap_identity(&self) -> super::super::HeapIdentity {
        self.registry.heap
    }
}

/// Witness that its holder is inside `AllStopped::trace`, after that call's
/// `validate` and `!traced` checks. Its fields are private to this module and
/// `trace` is its only construction site, so a `ParallelStoppedMutatorsProof`
/// (which consumes one) exists only for a trace callback; `'t` is invariant.
pub(in crate::tagged::gc) struct TraceWitness<'t> {
    heap_identity: super::super::HeapIdentity,
    _trace: PhantomData<fn(&'t ()) -> &'t ()>,
}

impl TraceWitness<'_> {
    pub(in crate::tagged::gc) fn heap_identity(&self) -> super::super::HeapIdentity {
        self.heap_identity
    }
}

#[must_use = "recover the stopped guard or retain the poisoned epoch"]
pub struct AllStoppedFailure<'era> {
    pub reason: RendezvousError,
    stopped: AllStopped<'era>,
}

impl<'era> AllStoppedFailure<'era> {
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn into_stopped(self) -> AllStopped<'era> {
        self.stopped
    }
}

impl fmt::Debug for AllStoppedFailure<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AllStoppedFailure")
            .field("reason", &self.reason)
            .field("epoch", &self.stopped.epoch)
            .finish_non_exhaustive()
    }
}

/// One bounded attempt at the keeper's stop (L6.7 K8).
#[must_use = "a stopped epoch must be completed; a pending one still stands"]
#[derive(Debug)]
pub enum StopAttempt<'era> {
    Stopped(AllStopped<'era>),
    /// The bound passed before every owner stopped.
    Pending(StopPending),
}

/// A stop the owners have not all met yet. The request stands: owners that
/// stopped stay stopped, and the next attempt continues the same epoch.
/// Diagnostic data only; it carries no authority.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StopPending {
    epoch: Option<NonZeroU64>,
    waiting_on: Vec<MutatorKey>,
}

impl StopPending {
    /// The standing epoch, or `None` while the request waits for the last
    /// stop's resumes to drain.
    pub fn epoch(&self) -> Option<NonZeroU64> {
        self.epoch
    }

    /// The owners the attempt was still waiting on.
    pub fn waiting_on(&self) -> &[MutatorKey] {
        &self.waiting_on
    }
}

impl<K: EraKeeper> EraCore<'_, K> {
    /// The registry gate's holder, for a contention diagnostic.
    pub(crate) fn gate_holder(&self) -> Option<NonZeroU64> {
        self.registry().gate_holder()
    }

    pub(crate) fn try_stop(&self) -> Result<Option<AllStopped<'_>>, RendezvousError> {
        let registry = self.registry();
        keeper(registry)?;
        let mut gate = registry.lock().map_err(registration_error)?;
        gate.rendezvous.live()?;
        let epoch = match gate.rendezvous.phase {
            Phase::Stopping(epoch) => epoch,
            Phase::Tracing(_) => return Err(RendezvousError::Busy),
            _ => return Ok(None),
        };
        let owners = membership(&gate)?;
        if !gate.rendezvous.ready(&owners)? {
            return Ok(None);
        }
        // State::ready checks modes only. The sealed constructor additionally
        // requires every actual root/image/loan/epoch witness to match.
        verify_stopped(registry, &gate)?;
        gate.rendezvous.begin_trace(epoch, &owners)?;
        Ok(Some(AllStopped {
            registry,
            epoch,
            traced: false,
            finished: false,
            _thread: PhantomData,
        }))
    }

    /// [`Self::stop`] bounded by BUDGET (L6.7 K8). When the bound passes
    /// first, the attempt is pending and the request stands: the owners that
    /// stopped stay stopped, and the next attempt continues the same epoch.
    ///
    /// Returns `Err(RendezvousError::Busy)` both on transient registry-gate or
    /// peer-entry mutex contention (for example, a concurrent owner entering
    /// `wait_request`, `acknowledge`, or `begin_restore_retry`) and on keeper
    /// self-wait (`Phase::Tracing`, a frozen owner bound to the keeper thread
    /// in `Running` or `Publishing`, or `Phase::DrainingResumes` debt owned by
    /// the keeper thread). Because this call is non-consuming, callers with
    /// concurrent owners retry `Busy` and may inspect [`Self::gate_holder`] to
    /// distinguish transient contention from self-wait.
    pub(crate) fn stop_within(&self, budget: Duration) -> Result<StopAttempt<'_>, RendezvousError> {
        Ok(match self.stop_by(&Until(Instant::now() + budget))? {
            Ok(stopped) => StopAttempt::Stopped(stopped),
            Err(((), pending)) => StopAttempt::Pending(pending),
        })
    }

    /// Stop every registered owner and return the exclusive [`AllStopped`]
    /// guard.
    ///
    /// Returns `Err(RendezvousError::Busy)` both on transient registry-gate or
    /// peer-entry mutex contention (when another thread briefly holds the
    /// non-blocking `Registry::lock` gate or an entry mutex, e.g. an active
    /// owner entering `wait_request`, `acknowledge`, or `begin_restore_retry`)
    /// and on keeper self-wait (`Phase::Tracing`, a frozen owner bound to the
    /// keeper thread in `Running` or `Publishing`, or `Phase::DrainingResumes`
    /// debt owned by the keeper thread). Because `stop` is non-consuming,
    /// concurrent callers retry `Busy` (inspecting [`Self::gate_holder`] to
    /// distinguish brief contention from self-wait).
    pub(crate) fn stop(&self) -> Result<AllStopped<'_>, RendezvousError> {
        match self.stop_by(&Unbounded)? {
            Ok(stopped) => Ok(stopped),
            Err((never, _)) => match never {},
        }
    }

    fn stop_by<B: StopBound>(
        &self,
        bound: &B,
    ) -> Result<Result<AllStopped<'_>, (B::Expired, StopPending)>, RendezvousError> {
        let registry = self.registry();
        keeper(registry)?;
        let _park = registry.park_ticket();
        // Hold the canonical gate continuously from request publication into
        // the wait loop so `bound.wait` is the first release point after
        // `Phase::Stopping` and `POLL_STOP_REQUESTED` become visible. Dropping
        // and re-locking the gate in between allowed an awakened polling owner
        // to grab the gate first and make `stop_by` return `Busy` after
        // already parking that owner in `Phase::Stopping`.
        let mut gate = registry.lock().map_err(registration_error)?;
        request_with_gate(registry, &mut gate)?;
        #[cfg(any(test, feature = "test-support"))]
        if let Some(hook) = super::super::test_fences::take_stop_after_request_hook_for_test() {
            hook();
        }
        loop {
            gate.rendezvous.live()?;
            if registry.park.poisoned.load(Ordering::Acquire) {
                return Err(RendezvousError::Poisoned);
            }
            match gate.rendezvous.phase {
                Phase::Idle => {
                    // The shared request helper also publishes the Release
                    // epoch and rebinds NativeStopped coverage. Never bypass it,
                    // and keep `gate` held across the re-request so no awakened
                    // owner can preempt the wait loop.
                    request_with_gate(registry, &mut gate)?;
                    continue;
                }
                Phase::Stopping(epoch) => {
                    let owners = membership(&gate)?;
                    if gate.rendezvous.ready(&owners)? {
                        verify_stopped(registry, &gate)?;
                        gate.rendezvous.begin_trace(epoch, &owners)?;
                        return Ok(Ok(AllStopped {
                            registry,
                            epoch,
                            traced: false,
                            finished: false,
                            _thread: PhantomData,
                        }));
                    }
                }
                // A single keeper cannot wait for its own outstanding guard.
                Phase::Tracing(_) => return Err(RendezvousError::Busy),
                Phase::DrainingResumes => {}
                Phase::Poisoned => return Err(RendezvousError::Poisoned),
            }
            for key in &gate.rendezvous.frozen {
                let entry = registry.validate(&gate, *key)?;
                let state = entry_state(&entry)?;
                if state.owner_thread == Some(registry.keeper_thread)
                    && matches!(
                        state.rendezvous.mode,
                        super::Mode::Running | super::Mode::Publishing
                    )
                {
                    return Err(RendezvousError::Busy);
                }
            }
            if gate.rendezvous.phase == Phase::DrainingResumes {
                for key in &gate.rendezvous.debt {
                    let entry = registry.validate(&gate, *key)?;
                    if entry_state(&entry)?.owner_thread == Some(registry.keeper_thread) {
                        return Err(RendezvousError::Busy);
                    }
                }
            }
            if let Some(expired) = bound.expired() {
                return Ok(Err((expired, pending(&gate)?)));
            }
            // Event-driven wait atomically releases this predicate mutex.
            // Poison uses that same gate; a wake supplies no stop authority.
            gate = bound.wait(registry, gate)?;
        }
    }
}

/// How long one stop attempt waits for its owners.
trait StopBound {
    /// What the attempt yields when the bound passes first.
    type Expired;
    fn expired(&self) -> Option<Self::Expired>;
    fn wait<'a>(
        &self,
        registry: &'a Registry,
        gate: RegistryGuard<'a>,
    ) -> Result<RegistryGuard<'a>, RendezvousError>;
}

/// [`EraCore::stop`]: wait as long as the owners take.
struct Unbounded;

impl StopBound for Unbounded {
    type Expired = Infallible;

    fn expired(&self) -> Option<Infallible> {
        None
    }

    fn wait<'a>(
        &self,
        registry: &'a Registry,
        gate: RegistryGuard<'a>,
    ) -> Result<RegistryGuard<'a>, RendezvousError> {
        wait(registry, gate)
    }
}

/// [`EraCore::stop_within`]: give up waiting at the deadline.
struct Until(Instant);

impl StopBound for Until {
    type Expired = ();

    fn expired(&self) -> Option<()> {
        (Instant::now() >= self.0).then_some(())
    }

    fn wait<'a>(
        &self,
        registry: &'a Registry,
        gate: RegistryGuard<'a>,
    ) -> Result<RegistryGuard<'a>, RendezvousError> {
        wait_timeout(
            registry,
            gate,
            self.0.saturating_duration_since(Instant::now()),
        )
    }
}

/// What a pending stop still waits on: the frozen owners that have not
/// stopped, or, while the request is queued behind the last stop's resumes,
/// the owners that still owe one.
fn pending(gate: &RegistryState) -> Result<StopPending, RendezvousError> {
    Ok(match gate.rendezvous.phase {
        Phase::Stopping(epoch) => {
            let owners = membership(gate)?;
            let waiting_on = gate
                .rendezvous
                .frozen
                .iter()
                .copied()
                .filter(|key| {
                    owners.iter().any(|(owner, mode)| {
                        owner == key && !matches!(mode, Mode::Stopped | Mode::NativeStopped)
                    })
                })
                .collect();
            StopPending {
                epoch: Some(epoch),
                waiting_on,
            }
        }
        _ => StopPending {
            epoch: None,
            waiting_on: gate.rendezvous.debt.clone(),
        },
    })
}

impl<'era> AllStopped<'era> {
    pub fn symbols(&mut self) -> Result<super::super::KeeperSymbols<'_>, RendezvousError> {
        let registry = self.registry;
        super::super::symbol_authority::KeeperSymbols::mint(self, registry)
    }

    /// Mint a stop-bound multi-mutator grace receipt (E7-P.0 / N5).
    ///
    /// Exclusively borrows `&mut self` so the stopped epoch cannot complete
    /// while the receipt is live. Refuses on wrong thread, poison, broken stop
    /// census, or outstanding symbol-authority loan.
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub fn mint_grace_receipt(&mut self) -> Result<EraGraceReceipt<'_, 'era>, RendezvousError> {
        keeper(self.registry)?;
        let gate = self
            .registry
            .lock_for_keeper()
            .map_err(registration_error)?;
        self.validate(&gate)?;
        if gate.rendezvous.ring_head_granted.is_some() {
            return Err(RendezvousError::Publication);
        }
        self.registry.symbols.ready()?;
        drop(gate);
        Ok(EraGraceReceipt {
            registry: self.registry,
            epoch: self.epoch,
            _stop: PhantomData,
            _thread: PhantomData,
        })
    }
    #[doc(hidden)]
    pub fn check_world_roots(
        &self,
        heap: super::super::HeapIdentity,
    ) -> Result<(), RendezvousError> {
        keeper(self.registry)?;
        if self.registry.heap != heap {
            return Err(RendezvousError::Identity);
        }
        let gate = self
            .registry
            .lock_for_keeper()
            .map_err(registration_error)?;
        self.validate(&gate)
    }

    /// The metadata census under this stop. The borrow keeps `trace`,
    /// `complete` and `bind` from running while the census holds the gate;
    /// the era's own `stopped_summaries` refuses the keeper during a stop.
    pub fn summaries(&mut self) -> Result<super::super::StoppedSummaries<'_>, RegistrationError> {
        if keeper(self.registry).is_err() {
            return Err(RegistrationError::WrongThread);
        }
        super::super::StoppedSummaries::under_stop(self.registry)
    }

    pub(in crate::tagged::gc) fn gate_is_held_by_current_thread(&self) -> bool {
        self.registry.gate_is_held_by_current_thread()
    }

    pub(in crate::tagged::gc) fn check_owner_cons_book_bindable(
        &self,
        owner: super::super::MutatorKey,
        book_id: u64,
    ) -> Result<(), crate::tagged::gc::ReserveError> {
        self.registry.check_owner_cons_book_bindable(owner, book_id)
    }

    pub(in crate::tagged::gc) fn bind_owner_cons_book(
        &self,
        owner: super::super::MutatorKey,
        book_id: u64,
    ) -> Result<(), crate::tagged::gc::ReserveError> {
        self.registry.bind_owner_cons_book(owner, book_id)
    }

    pub(in crate::tagged::gc) fn clear_owner_cons_book(
        &self,
        registration: NonZeroU64,
        book_id: u64,
    ) -> Result<(), crate::tagged::gc::ReserveError> {
        self.registry.clear_owner_cons_book(registration, book_id)
    }

    pub(in crate::tagged::gc) fn clear_all_owner_cons_books(&self) -> Result<(), RendezvousError> {
        self.registry.clear_all_owner_cons_books()
    }

    pub(in crate::tagged::gc) fn note_owner_cons_lease_grant(
        &self,
        registration: NonZeroU64,
        lease: std::sync::Weak<crate::tagged::gc::cons_allocator::OwnerConsLease>,
    ) -> Result<(), crate::tagged::gc::ReserveError> {
        self.registry
            .note_owner_cons_lease_grant(registration, lease)
    }

    pub(in crate::tagged::gc) fn note_owner_cons_lease_returned(
        &self,
        registration: NonZeroU64,
        owner_key: u64,
    ) {
        self.registry
            .note_owner_cons_lease_returned(registration, owner_key);
    }

    /// Cold look at the gate this stop already holds. The body cannot finish
    /// the epoch or take a heap loan. The keeper-thread check is the same
    /// predicate `stop` used to mint this guard.
    ///
    /// The keeper holds no other guard here, and no gate holder waits on the
    /// keeper: every wait under the gate is the condvar wait that releases
    /// it, and the one blocking lock taken under the gate (the cons catalog,
    /// in `Mutator::publish`) is taken only while Idle, by holders that never
    /// take the gate. So this waits out a brief holder (an owner's refused
    /// restore or publish attempt) instead of failing `Busy`: the callers
    /// bind a stop, or validate a receipt they consume, and a transient
    /// refusal would drop either. The test-only restore hooks are the
    /// exception; see `Hooks`.
    pub(in crate::tagged::gc::mutator_registration) fn with_stopped_gate<R>(
        &self,
        body: impl FnOnce(&Registry, &RegistryState) -> Result<R, RendezvousError>,
    ) -> Result<R, RendezvousError> {
        keeper(self.registry)?;
        let gate = self
            .registry
            .lock_for_keeper()
            .map_err(registration_error)?;
        self.validate(&gate)?;
        body(self.registry, &gate)
    }

    pub(in crate::tagged::gc::mutator_registration) fn matches_registry(
        &self,
        registry: &Registry,
    ) -> bool {
        std::ptr::eq(self.registry, registry)
    }

    pub fn epoch(&self) -> NonZeroU64 {
        self.epoch
    }

    pub(in crate::tagged::gc::mutator_registration) fn is_traced(&self) -> bool {
        self.traced
    }

    pub(in crate::tagged::gc::mutator_registration) fn heap_identity(
        &self,
    ) -> crate::tagged::gc::HeapIdentity {
        self.registry.heap
    }

    fn validate(&self, gate: &RegistryState) -> Result<(), RendezvousError> {
        if self.registry.park.poisoned.load(Ordering::Acquire) {
            return Err(RendezvousError::Poisoned);
        }
        if gate.rendezvous.phase != Phase::Tracing(self.epoch) {
            return Err(RendezvousError::Publication);
        }
        // `Busy` from verify_stopped means "not stopped yet", which `stop`
        // waits on. Under this stop its predicates (admissions quiescent, no
        // resume debt, every frozen owner stopped) and its entry locks (owners
        // take entries only under the gate the keeper holds) cannot fail, so
        // a failure is a broken census: the same refusal as the wrong phase,
        // never a `Busy` a retrying keeper would spin on.
        verify_stopped(self.registry, gate).map_err(|error| match error {
            RendezvousError::Busy => RendezvousError::Publication,
            other => other,
        })
    }

    #[doc(hidden)]
    pub fn trace<R>(
        &mut self,
        body: impl for<'stop> FnOnce(
            &'stop AllStopped<'era>,
            &'stop ParallelStoppedMutatorsProof<'stop>,
        ) -> Result<R, RendezvousError>,
    ) -> Result<R, RendezvousError> {
        if self.traced {
            return Err(RendezvousError::Publication);
        }
        {
            let gate = self
                .registry
                .lock_for_keeper()
                .map_err(registration_error)?;
            self.validate(&gate)?;
        }
        // A callback may have already changed the image. Error or unwind is
        // terminal; retry must not refold a partially visited image.
        let mut attempt = CallbackAttempt {
            registry: self.registry,
            finished: false,
        };
        let result = {
            let proof = ParallelStoppedMutatorsProof::from_trace(TraceWitness {
                heap_identity: self.stopped_heap_identity(),
                _trace: PhantomData,
            });
            body(self, &proof)?
        };
        if self.registry.park.poisoned.load(Ordering::Acquire) {
            return Err(RendezvousError::Poisoned);
        }
        self.traced = true;
        attempt.finished = true;
        Ok(result)
    }

    /// The keeper's stop with nothing to collect (L6.7): run the trace step
    /// with an empty visit, so serial turns can be granted. The stopped-proof
    /// type stays crate-private.
    #[doc(hidden)]
    pub fn trace_serial(&mut self) -> Result<(), RendezvousError> {
        self.trace(|_stopped, _proof| Ok(()))
    }

    /// L6.7 K3: grant an owner head inside this stop. Only the keeper, only
    /// after `trace`, and only for this stop's epoch. One turn is out at a
    /// time and an unready head is never skipped. `ready` sees the head's
    /// owner key and the publication generation it was queued under. It runs
    /// under the registry gate, so it must not call back into the gate: a
    /// refused re-entry would read as an unready head. The `&mut` borrow
    /// keeps `trace` and `complete` out while the grant is decided, and
    /// `complete` refuses while the grant is out.
    #[doc(hidden)]
    pub fn grant_serial_head(
        &mut self,
        ready: impl FnOnce(MutatorKey, NonZeroU64) -> bool,
    ) -> Result<Option<SerialGrant>, RendezvousError> {
        self.grant_head(|client| match client {
            RingClient::Owner { key, generation } => ready(key, generation),
            // The group's turn is `grant_baton_group`'s: an owner grant
            // leaves a group head in place, as it leaves an unready head.
            RingClient::BatonGroup => false,
        })
    }

    /// L6.7b b3: grant a Baton-group head inside this stop, under the same
    /// rules as an owner's grant (keeper only, after `trace`, this stop's
    /// epoch, one turn out). The group has no owner image, so nothing beyond
    /// the stop is checked. An owner head stays in place.
    #[doc(hidden)]
    pub fn grant_baton_group(&mut self) -> Result<Option<SerialGrant>, RendezvousError> {
        self.grant_head(|client| client == RingClient::BatonGroup)
    }

    fn grant_head(
        &mut self,
        ready: impl FnOnce(RingClient) -> bool,
    ) -> Result<Option<SerialGrant>, RendezvousError> {
        keeper(self.registry)?;
        // `stop` already moved the ring's phase to Tracing, so the ring
        // cannot tell a traced stop from an untraced one: this proof can.
        if !self.traced {
            return Err(RendezvousError::Publication);
        }
        let mut gate = self
            .registry
            .lock_for_keeper()
            .map_err(registration_error)?;
        self.validate(&gate)?;
        let mut client = None;
        let granted = gate.rendezvous.grant_head_in_stop(self.epoch, |entry| {
            client = Some(entry.client().serial_client());
            ready(entry.client())
        })?;
        Ok(granted.zip(client).map(|(id, client)| SerialGrant {
            id,
            client,
            _thread: PhantomData,
        }))
    }

    /// The ring head's client: an owner with the publication generation it
    /// was queued under, so the keeper can check that owner's receipt before
    /// granting, or the Baton group, whose turn the keeper routes to the
    /// group (L6.7b b3).
    #[doc(hidden)]
    pub fn serial_head(&self) -> Result<Option<RingClient>, RendezvousError> {
        self.with_stopped_gate(|_registry, gate| {
            Ok(gate
                .rendezvous
                .ring_head_entry()
                .map(|entry| entry.client()))
        })
    }

    /// Serial requests queued or granted under this stop. The keeper's batch
    /// bound (L6.7 K4) is this length when the stop began.
    #[doc(hidden)]
    pub fn serial_ring_len(&self) -> Result<usize, RendezvousError> {
        self.with_stopped_gate(|_registry, gate| Ok(gate.rendezvous.ring_len()))
    }

    /// Retire a grant after its ticket came back. Consuming the grant makes
    /// the retire exactly once by construction.
    #[doc(hidden)]
    pub fn retire_serial_grant(&mut self, grant: SerialGrant) -> Result<(), RendezvousError> {
        keeper(self.registry)?;
        let mut gate = self
            .registry
            .lock_for_keeper()
            .map_err(registration_error)?;
        gate.rendezvous.retire_serial(grant.id)
    }

    /// [`Self::retire_serial_grant`] for an OWNER whose ticket came back
    /// carrying its roots as of the give-back: install ROOTS as the owner's
    /// published root set and retire the grant under the same gate hold.
    ///
    /// Why: an owner that gives its ticket back is `NativeStopped` from the
    /// give-back until it leaves native, and the image it is covered by is the
    /// one it published with its REQUEST, before the ticket's work ran. A
    /// collection this stop runs in that window (a `(garbage-collect)` pending
    /// on Main is served exactly there) read that stale set, so every fresh
    /// value of the ticket was swept and its slot reused (the parallel-owner
    /// float and cons rows in `parallel_entry/tests/owner_local_test.rs`).
    ///
    /// Keeper thread only, during `Phase::Tracing(self.epoch)`. The owner is
    /// `NativeStopped`, published, with an image installed and no reader on
    /// its roots. Its image is untouched: it ran on the World's heap under the
    /// ticket, not on its `MutatorLocal`. Only the root publication is
    /// replaced; the superseded one is retained and retired at the end of this
    /// stop by `retire_superseded_roots`. Two gate holds with the root-table
    /// work unlocked between them (the root-table lock never nests under the
    /// gate). `publication_generation` and `epoch` advance; `image_epoch` does
    /// not (`prepare_restore` and `ResumeGcImage::try_apply` check it against
    /// the image, which did not change). A Baton group has no owner entry and
    /// keeps [`Self::retire_serial_grant`].
    pub fn retire_serial_grant_with_roots(
        &mut self,
        grant: SerialGrant,
        roots: &[SharedRoot],
    ) -> Result<(), RendezvousError> {
        keeper(self.registry)?;
        let SerialClient::Owner(key) = grant.client() else {
            return Err(RendezvousError::Identity);
        };
        if roots
            .iter()
            .any(|root| root.heap_identity() != self.registry.heap)
        {
            return Err(RendezvousError::Identity);
        }
        let (entry, next_generation, epoch) = {
            let gate = self
                .registry
                .lock_for_keeper()
                .map_err(registration_error)?;
            self.validate(&gate)?;
            if !gate.rendezvous.frozen.contains(&key) {
                return Err(RendezvousError::Identity);
            }
            if !gate
                .rendezvous
                .serial_ring
                .iter()
                .any(|entry| entry.id() == grant.id)
            {
                return Err(RendezvousError::Identity);
            }
            let entry = self
                .registry
                .validate(&gate, key)
                .map_err(registration_error)?;
            let mut e = entry_state(&entry)?;
            if e.phase != EntryPhase::Published
                || e.rendezvous.mode != Mode::NativeStopped
                || e.rendezvous.retiring
                || e.image.is_none()
                || e.readers != 0
            {
                return Err(RendezvousError::Publication);
            }
            if e.run_loan || e.worker_loan || entry.admitted() {
                return Err(RendezvousError::Loan);
            }
            e.retained_roots
                .try_reserve(1)
                .map_err(|_| RendezvousError::Capacity)?;
            let next_generation = e
                .publication_generation
                .checked_add(1)
                .and_then(NonZeroU64::new)
                .ok_or(RendezvousError::Generation)?;
            drop(e);
            (entry, next_generation, self.epoch.get())
        };
        let identity = ParallelRootIdentity::new(key, next_generation, epoch);
        let retention = self
            .registry
            .root_epoch
            .retain()
            .map_err(|_| RendezvousError::Generation)?;
        let prepared = PreparedParallelRootBatch::reserve(identity, retention, roots.len())?;
        let witness = super::OwnerRootAdmission::keeper_witness(identity, roots);
        let publication = match prepared.publish(&witness) {
            Ok(lease) => lease,
            Err(failure) => {
                let (_, error) = failure.into_parts();
                self.registry.poison();
                return Err(error.into());
            }
        };
        let mut gate = match self.registry.lock_for_keeper().map_err(registration_error) {
            Ok(gate) => gate,
            Err(error) => {
                std::mem::forget(publication);
                self.registry.poison();
                return Err(error);
            }
        };
        let committed = (|| {
            self.validate(&gate)?;
            if !gate.rendezvous.frozen.contains(&key)
                || !gate
                    .rendezvous
                    .serial_ring
                    .iter()
                    .any(|entry| entry.id() == grant.id)
            {
                return Err(RendezvousError::Identity);
            }
            let e = entry_state(&entry)?;
            if e.phase != EntryPhase::Published
                || e.rendezvous.mode != Mode::NativeStopped
                || e.rendezvous.retiring
                || e.image.is_none()
                || e.readers != 0
                || e.publication_generation.checked_add(1) != Some(next_generation.get())
            {
                return Err(RendezvousError::Publication);
            }
            if e.run_loan || e.worker_loan || entry.admitted() {
                return Err(RendezvousError::Loan);
            }
            Ok(e)
        })();
        let mut e = match committed {
            Ok(e) => e,
            Err(error) => {
                drop(gate);
                std::mem::forget(publication);
                self.registry.poison();
                return Err(error);
            }
        };
        if let Some(old) = e.roots.replace(publication) {
            e.retained_roots.push(old);
        }
        e.publication_generation = next_generation.get();
        e.epoch = epoch;
        drop(e);
        gate.rendezvous.retire_serial(grant.id)
    }

    fn entry(&self, key: MutatorKey) -> Result<Arc<MutatorEntry>, RendezvousError> {
        keeper(self.registry)?;
        let gate = self
            .registry
            .lock_for_keeper()
            .map_err(registration_error)?;
        self.validate(&gate)?;
        if key.owner != 0 && !gate.rendezvous.frozen.contains(&key) {
            return Err(RendezvousError::Identity);
        }
        self.registry
            .validate(&gate, key)
            .map_err(registration_error)
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn with_root_reader<R>(
        &self,
        key: MutatorKey,
        body: impl for<'read> FnOnce(ParallelRootBatchReader<'read>) -> R,
    ) -> Result<R, RendezvousError> {
        let entry = self.entry(key)?;
        // No registry gate survives entry lookup. Root-table acquisition and
        // user code must never run while a control predicate mutex is held.
        let state = super::keeper_hold(&entry)?;
        let roots = state.roots.as_ref().ok_or(RendezvousError::Publication)?;
        let admission = StoppedRootAdmission {
            identity: roots.identity(),
            epoch: self.epoch.get(),
            _stop: PhantomData,
            _thread: PhantomData,
        };
        let reader = roots.reader(&admission).map_err(RendezvousError::from)?;
        let mut attempt = CallbackAttempt {
            registry: self.registry,
            finished: false,
        };
        let result = body(reader);
        attempt.finished = true;
        if self.registry.park.poisoned.load(Ordering::Acquire) {
            return Err(RendezvousError::Poisoned);
        }
        Ok(result)
    }

    pub(in crate::tagged::gc) fn with_owner_image<R>(
        &self,
        key: MutatorKey,
        body: impl FnOnce(&PublishedGcImage) -> R,
    ) -> Result<R, RendezvousError> {
        let entry = self.entry(key)?;
        let state = super::keeper_hold(&entry)?;
        let image = state
            .image
            .as_ref_for(self.registry.heap, entry.young)
            .map_err(|_| RendezvousError::Identity)?
            .ok_or(RendezvousError::Publication)?;
        let mut attempt = CallbackAttempt {
            registry: self.registry,
            finished: false,
        };
        let result = body(image);
        attempt.finished = true;
        if self.registry.park.poisoned.load(Ordering::Acquire) {
            return Err(RendezvousError::Poisoned);
        }
        Ok(result)
    }

    /// Test-only: mutable access to a stopped owner's published image for
    /// in-place fixture seeding/consumption. Takes the verified image out,
    /// runs `body`, and re-installs via `EntryImageSlot::install` (checking
    /// identity again on reinstall so even a test callback cannot swap in a
    /// foreign image).
    ///
    /// # Safety
    /// `body` must not replace or swap the `PublishedGcImage` (or alter its
    /// heap/registration identity).
    #[cfg(any(test, feature = "test-support"))]
    pub(in crate::tagged::gc) unsafe fn with_owner_image_mut_for_test<R>(
        &self,
        key: MutatorKey,
        body: impl FnOnce(&mut PublishedGcImage) -> R,
    ) -> Result<R, RendezvousError> {
        let entry = self.entry(key)?;
        let mut state = super::keeper_hold(&entry)?;
        let mut image = state
            .image
            .take_for(self.registry.heap, entry.young)
            .map_err(|_| RendezvousError::Identity)?
            .ok_or(RendezvousError::Publication)?;
        let mut attempt = CallbackAttempt {
            registry: self.registry,
            finished: false,
        };
        let result = body(&mut image);
        attempt.finished = true;
        // SAFETY: reinstalling the exact verified image taken from `entry` above.
        if let Err(failure) = unsafe { state.image.install(self.registry.heap, entry.young, image) }
        {
            std::mem::forget(failure.image);
            self.registry.poison();
            return Err(RendezvousError::Identity);
        }
        if self.registry.park.poisoned.load(Ordering::Acquire) {
            return Err(RendezvousError::Poisoned);
        }
        Ok(result)
    }

    /// Test-only: consume a known immediate synthetic remembered marker on a
    /// stopped owner's image without exposing `&mut PublishedGcImage`.
    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn consume_synthetic_remembered_for_test(
        &self,
        key: MutatorKey,
        expected: crate::tagged::gc::mark_word::MarkWord,
    ) -> Result<usize, RendezvousError> {
        // SAFETY: only calls `consume_synthetic_remembered_for_test` in place;
        // never replaces or swaps the `PublishedGcImage`.
        unsafe {
            self.with_owner_image_mut_for_test(key, |image| {
                image
                    .consume_synthetic_remembered_for_test(expected)
                    .unwrap()
            })
        }
    }

    /// Copied owner-work census. Root words are bits; other items keep their Debug text.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn owner_work_census_for_test(
        &self,
        key: MutatorKey,
    ) -> Result<(Vec<usize>, Vec<String>), RendezvousError> {
        self.with_owner_image_for_test(key, |image| {
            let mut roots = Vec::new();
            let mut other = Vec::new();
            image.visit_work(|work| match work {
                super::super::image::PublishedGcWork::Root(bits) => roots.push(bits),
                other_work => other.push(format!("{other_work:?}")),
            });
            (roots, other)
        })
    }

    /// VIS row: shared-borrow stopped-owner image observation for the re-homed
    /// root-slot tests. The mutable image never leaves the crate.
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    #[doc(hidden)]
    pub(in crate::tagged::gc) fn with_owner_image_for_test<R>(
        &self,
        key: MutatorKey,
        body: impl FnOnce(&PublishedGcImage) -> R,
    ) -> Result<R, RendezvousError> {
        let entry = self.entry(key)?;
        let state = super::keeper_hold(&entry)?;
        let image = state
            .image
            .as_ref_for(self.registry.heap, entry.young)
            .map_err(|_| RendezvousError::Identity)?
            .ok_or(RendezvousError::Publication)?;
        let mut attempt = CallbackAttempt {
            registry: self.registry,
            finished: false,
        };
        let result = body(image);
        attempt.finished = true;
        if self.registry.park.poisoned.load(Ordering::Acquire) {
            return Err(RendezvousError::Poisoned);
        }
        Ok(result)
    }

    /// `complete` consumes the stop, and its only failure exit drops it,
    /// which poisons the era. So a brief holder must not become a failure
    /// here. The gate is the keeper's waiting acquisition. The reader scan
    /// stays outside the gate (root-table locks never overlap it), and an
    /// owner holds its entry only for a moment under the gate, so a `Busy`
    /// in the scan is retried: nothing has changed yet.
    fn prepare_complete(&mut self) -> Result<(), RendezvousError> {
        if !self.traced {
            return Err(RendezvousError::Publication);
        }
        let entries = {
            let gate = self
                .registry
                .lock_for_keeper()
                .map_err(registration_error)?;
            self.validate(&gate)?;
            let mut entries = Vec::new();
            entries
                .try_reserve_exact(gate.entries.len())
                .map_err(|_| RendezvousError::Capacity)?;
            entries.extend(gate.entries.iter().cloned());
            entries
        };
        super::readers_finished_waiting(&entries)?;
        // Every retained batch has no reader left: retire the superseded ones
        // now, before the gate, where the root-table locks are free to take.
        super::retire_superseded_roots(&entries)?;
        // With the gate held, no owner holds an entry lock (owners take them
        // only under the gate), so the entry locks below cannot meet `Busy`,
        // the failure that poisons once the control commit has opened.
        let mut gate = self
            .registry
            .lock_for_keeper()
            .map_err(registration_error)?;
        self.validate(&gate)?;
        let owners = membership(&gate)?;
        // This may still refuse capacity/counter exhaustion. Do not move or
        // update an owner's image before the last fallible control preflight.
        gate.rendezvous.complete(self.epoch, &owners)?;
        let completion = (|| {
            for key in &gate.rendezvous.frozen {
                let entry = self
                    .registry
                    .validate(&gate, *key)
                    .map_err(registration_error)?;
                entry_state(&entry)?.rendezvous.image_epoch = self.epoch.get();
            }
            self.registry
                .completed_epoch
                .store(self.epoch.get(), Ordering::Release);
            finish_debt(self.registry, &mut gate)
        })();
        if completion.is_err() {
            // The control commit already opened DrainingResumes. An unexpected
            // lock/census failure must become terminal before releasing its
            // predicate mutex; no owner may observe a partial image update.
            gate.rendezvous.poison();
            self.registry.poison_with_gate(&gate);
        }
        #[cfg(any(test, feature = "test-support"))]
        if completion.is_ok() {
            a8_probes::mark(a8_probes::KEEPER_COMPLETED, gate.rendezvous.completed, 0);
        }
        if completion.is_ok() {
            self.registry.era_cons_pool.unfreeze_after_stop();
        }
        self.registry.park.wake.notify_all();
        completion
    }

    pub fn complete(mut self) -> Result<(), AllStoppedFailure<'era>> {
        match self.prepare_complete() {
            Ok(()) => {
                self.finished = true;
                Ok(())
            }
            Err(reason) => Err(AllStoppedFailure {
                reason,
                stopped: self,
            }),
        }
    }
}

impl Drop for AllStopped<'_> {
    fn drop(&mut self) {
        if !self.finished {
            self.registry.poison();
            self.registry.park.wake.notify_all();
        }
    }
}

/// Test-only: temporarily detach `entry`'s verified image for `body` and
/// unconditionally reinstall that exact image afterward, so callers cannot pass
/// an arbitrary `PublishedGcImage` into the reinstall path.
#[cfg(any(test, feature = "test-support"))]
pub(super) fn with_missing_image_for_test<R>(
    entry: &std::sync::Arc<MutatorEntry>,
    body: impl FnOnce() -> R,
) -> R {
    let saved_image = entry
        .state
        .lock()
        .unwrap()
        .image
        .take_for(entry.key.heap, entry.young)
        .unwrap()
        .unwrap();
    let result = body();
    // SAFETY: reinstalling the exact verified image just taken from `entry`.
    unsafe {
        entry
            .state
            .lock()
            .unwrap()
            .image
            .install(entry.key.heap, entry.young, saved_image)
    }
    .unwrap();
    result
}

static_assertions::assert_not_impl_any!(AllStopped<'static>: Send, Sync, Clone, Copy);
static_assertions::assert_not_impl_any!(AllStoppedFailure<'static>: Send, Sync, Clone, Copy);
