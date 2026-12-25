//! One-shot metadata bootstrap and destination-thread owner storage.
use super::super::young_registry::YoungBlockLog;
use super::image::ImageError;
use super::*;

impl From<ImageError> for RegistrationError {
    fn from(error: ImageError) -> Self {
        match error {
            ImageError::Capacity => Self::Capacity,
            ImageError::RegionsOpen => Self::OpenRegion,
            ImageError::OutstandingLoan => Self::OutstandingLoan,
            ImageError::SatbResidual => Self::ResidualSatb,
            ImageError::NonemptyYoung => Self::PendingYoung,
            ImageError::ExecutionRoots => Self::PendingRoots,
            ImageError::Young(error) => error.into(),
            ImageError::DestinationOccupied => Self::Publication,
        }
    }
}

#[must_use = "activate on the destination thread or cancel the unused start"]
pub struct MutatorPermit<'era> {
    pub(super) registry: &'era Registry,
    pub(super) entry: Arc<MutatorEntry>,
    pub(super) root_capacity: usize,
    pub(super) armed: bool,
    pub(super) _unshared: PhantomData<Cell<()>>,
}

impl MutatorPermit<'_> {
    /// Peer-signed MEMQ-TAIL-SHAPES (3): copied cancellation fact.
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn cancelled_start_for_test(&self) -> bool {
        self.entry
            .cancelled_start
            .load(std::sync::atomic::Ordering::Acquire)
    }

    /// Peer-signed MEMQ-TAIL-SHAPES (3): copied entry phase (Copy enum).
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn entry_phase_for_test(&self) -> super::EntryPhase {
        self.entry.state.lock().unwrap().phase
    }
}

impl std::fmt::Debug for MutatorPermit<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("MutatorPermit")
            .field(&self.entry.key)
            .finish()
    }
}

#[must_use = "into_permit() to retry activation; dropping cancels the unused start"]
pub struct MutatorStartFailure<'era> {
    pub reason: RegistrationError,
    permit: MutatorPermit<'era>,
}
impl<'era> MutatorStartFailure<'era> {
    pub fn into_permit(self) -> MutatorPermit<'era> {
        self.permit
    }
}
impl std::fmt::Debug for MutatorStartFailure<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("MutatorStartFailure")
            .field(&self.reason)
            .finish()
    }
}

impl<'era> MutatorPermit<'era> {
    pub fn key(&self) -> MutatorKey {
        self.entry.key
    }

    /// Entry handle for the re-homed lifecycle tests (C4 VIS): the same
    /// `Arc<MutatorEntry>` that `Mutator::entry` already returns publicly, so
    /// a test can observe a forgotten permit's entry through the copied
    /// observers. The entry's fields stay private (N1).
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn entry_for_test(&self) -> Arc<MutatorEntry> {
        Arc::clone(&self.entry)
    }

    #[cold]
    #[inline(never)]
    pub fn activate(
        mut self,
        heap: HeapIdentity,
        owner: u64,
    ) -> Result<Mutator<'era>, MutatorStartFailure<'era>> {
        let result = (|| {
            if heap != self.registry.heap {
                return Err(RegistrationError::WrongHeap);
            }
            if owner != self.entry.key.owner {
                return Err(RegistrationError::WrongOwner);
            }
            {
                let state = self.registry.lock()?;
                self.registry.validate(&state, self.entry.key)?;
            }
            // All confined buffers are created HERE, never on the sender.
            let local = OwnerGcState::new(
                heap,
                self.entry.young,
                self.root_capacity,
                #[cfg(any(test, feature = "test-support", debug_assertions))]
                self.registry.parallel_remembered.clone(),
            )
            .map_err(RegistrationError::from)?;
            let local = Box::new(local);
            let gate = self.registry.lock()?;
            let entry = self.registry.validate(&gate, self.entry.key)?;
            let mut state = entry.state.try_lock().map_err(entry_lock_error)?;
            if state.phase != EntryPhase::Starting || entry.cancelled_start.load(Ordering::Acquire)
            {
                return Err(RegistrationError::StaleRegistration);
            }
            let thread = std::thread::current().id();
            state.owner_thread = Some(thread);
            state.phase = EntryPhase::Running;
            let started_running = gate.rendezvous.phase == super::rendezvous::Phase::Idle;
            state.rendezvous.mode = if started_running {
                super::rendezvous::Mode::Running
            } else {
                super::rendezvous::Mode::StartingStopped
            };
            Ok((local, thread, started_running))
        })();
        match result {
            Ok((local, thread, started_running)) => {
                self.armed = false;
                let mut reclaim = self.registry.reclaim.register_owner(&self.entry);
                if started_running {
                    reclaim.enter_pin();
                }
                Ok(Mutator {
                    registry: self.registry,
                    entry: Arc::clone(&self.entry),
                    local: Some(local),
                    thread,
                    published: None,
                    finished: false,
                    run_admitted: false,
                    young_loan: false,
                    protocol: super::rendezvous::OwnerLocal::default(),
                    reclaim: Some(Box::new(reclaim)),
                    _thread: PhantomData,
                })
            }
            Err(reason) => Err(MutatorStartFailure {
                reason,
                permit: self,
            }),
        }
    }
}
impl Drop for RunAccess<'_, '_> {
    fn drop(&mut self) {
        if self.symbol_loan {
            // A forgotten symbol lease must not clear IN_SLICE and allow ACK.
            // Its word and the retained World stay pinned in a poisoned era.
            self.owner.registry.symbols.poison();
            self.owner.registry.poison();
            return;
        }
        if self
            .owner
            .local
            .as_ref()
            .is_some_and(|local| local.catalog_region.is_some() || !local.numeric.is_closed())
        {
            // No allocator work in Drop. Retain the run obligation and all
            // backing until terminal era cleanup; never ACK an open region.
            // The admission word stays IN_SLICE: a forgotten open region
            // keeps refusing exactly like the retained loan flag did.
            self.owner.registry.poison();
            return;
        }
        self.owner.run_admitted = false;
        self.owner
            .entry
            .admission
            .store(AdmissionWord::OUT, Ordering::Release);
        // Exit half of the admission Dekker pair: an authority scan that
        // read IN_SLICE is SC-before this store in the fence total order,
        // so this load observes the published request and the owner reaches
        // the gated slow path at its slice end, not merely at its next
        // admission attempt. The load is Acquire (never removable).
        fence(Ordering::SeqCst);
        let _stop_observed = self.owner.registry.phase.load();
        if self.owner.registry.park.parked.load(Ordering::SeqCst) != 0 {
            // Loan predicates (entry admission/resume) are evaluated under the
            // gate, and the condvar wait releases exactly that gate, so
            // acquiring it here orders this notify after any in-progress park.
            // Gate holders never wait, so this block is bounded and is reached
            // only while a waiter is parked. On a gate error (poison, or the
            // impossible same-thread re-entry) the bare notify still matches
            // the previous unconditional behaviour.
            if let Ok(gate) = self.owner.registry.lock_blocking() {
                drop(gate);
            }
            self.owner.registry.park.wake.notify_all();
        }
    }
}

impl Drop for MutatorPermit<'_> {
    fn drop(&mut self) {
        if self.armed {
            // A cancelled start never acquired roots or allocation authority.
            // No wait, lock, deregistration or borrowed heap access in Drop.
            self.entry.cancelled_start.store(true, Ordering::Release);
        }
    }
}

#[derive(Clone, Copy)]
struct PublicationBinding {
    epoch: NonZeroU64,
    generation: NonZeroU64,
}

#[must_use = "finish on the original owner; abandonment poisons and retains"]
pub struct Mutator<'era> {
    pub(super) registry: &'era Registry,
    pub(super) entry: Arc<MutatorEntry>,
    pub(super) local: Option<Box<OwnerGcState>>,
    pub(super) thread: ThreadId,
    published: Option<PublicationBinding>,
    pub(super) finished: bool,
    /// Owner-local mirrors of the gated entry state, replacing the fast
    /// path's gate reads. Sound because for a Running entry every mutation
    /// site that moves `EntryPhase`/`Mode` off Running, or flips
    /// `worker_loan`, is owner-thread code; the owner cannot be surprised
    /// by its own entry between two of its own gated calls. A
    /// `mem::forget`ted `RunAccess` leaves `run_admitted` set, so the next
    /// admission refuses with `OutstandingLoan` — the fail-safe shape of
    /// the old `swap(true)` returning true, without the RMW.
    run_admitted: bool,
    young_loan: bool,
    pub(super) protocol: super::rendezvous::OwnerLocal,
    _thread: PhantomData<Rc<()>>,
    /// Per-owner always-on QSBR/epoch reclamation participant and `RetireBag`
    /// (G6, `PVM-ARCHITECTURE.md` r7 §5.5). `None` ONLY while temporarily lent
    /// to this same OS thread's attached `Context` during a serial turn so each
    /// parallel owner thread owns exactly ONE participant across both roles.
    pub(super) reclaim: Option<Box<super::super::qsbr_reclaim::ReclaimParticipant>>,
}
impl std::fmt::Debug for Mutator<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Mutator").field(&self.entry.key).finish()
    }
}

#[must_use = "into_owner() to retry the finish; dropping poisons"]
pub struct MutatorFinishFailure<'era> {
    pub reason: RegistrationError,
    owner: Mutator<'era>,
}
impl<'era> MutatorFinishFailure<'era> {
    /// `finish` consumes the owner, and dropping an unfinished owner poisons
    /// the era. A refusal (a stop in progress, a contended gate) hands the
    /// owner back so the caller can finish it later.
    pub fn into_owner(self) -> Mutator<'era> {
        self.owner
    }
}
impl std::fmt::Debug for MutatorFinishFailure<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("MutatorFinishFailure")
            .field(&self.reason)
            .finish()
    }
}

/// A unique borrow of owner state, not an authority to dereference heap
/// objects. A4/A5 must supply the separate shared-storage/stop protocol.
pub struct RunAccess<'owner, 'era> {
    pub(super) owner: &'owner mut Mutator<'era>,
    pub(super) symbol_loan: bool,
}

/// The owner publication capability is produced before stop-all. Its unique
/// borrow excludes a simultaneous RunAccess; runtime worker loans are checked
/// again before the indivisible ownership transfer.
#[must_use]
pub struct OwnerPublication<'owner, 'era> {
    owner: &'owner mut Mutator<'era>,
    epoch: NonZeroU64,
}

impl<'owner, 'era> OwnerPublication<'owner, 'era> {
    pub fn publish(self) -> Result<(), RegistrationError> {
        self.owner.publish(self.epoch)
    }
}

impl<'era> Mutator<'era> {
    /// Active cons reserve book identity bound to this registration by the
    /// keeper at grant time, or `0` when no lease is currently held.
    #[inline]
    pub(in crate::tagged::gc) fn active_cons_book_id(&self) -> u64 {
        self.entry.active_cons_book_id.load(Ordering::Acquire)
    }

    pub(super) fn check_thread(&self) -> Result<(), RegistrationError> {
        if self.thread != std::thread::current().id() {
            return Err(RegistrationError::WrongThread);
        }
        if self.registry.park.poisoned.load(Ordering::Acquire) {
            return Err(RegistrationError::Poisoned);
        }
        Ok(())
    }

    pub fn key(&self) -> MutatorKey {
        self.entry.key
    }
    pub fn entry(&self) -> Arc<MutatorEntry> {
        Arc::clone(&self.entry)
    }

    /// Attempt to refill `book` with `1..=want_blocks` whole cons blocks from
    /// this era's stop-free `EraConsBlockPool` without requesting an
    /// `AllStopped` keeper stop.
    ///
    /// Returns:
    /// - `Ok(StopFreeRefillOutcome::Granted { blocks })` when at least one
    ///   block was handed out and bound to `book`; the caller may immediately
    ///   carve a fresh run via `OwnerEraReserve::carve_cons_detached`.
    /// - `Ok(StopFreeRefillOutcome::BudgetExhausted)` when the current GC
    ///   cycle's atomic pacing budget is spent; the caller falls back to the
    ///   stopped refill / collection path.
    /// - `Ok(StopFreeRefillOutcome::Frozen)` when the keeper has frozen the
    ///   pool for `AllStopped` adoption, a stop is pending on this owner, or
    ///   the era is tearing down; the caller falls back to the stopped path.
    #[cold]
    #[inline(never)]
    pub fn try_refill_owner_cons_stop_free(
        &self,
        book: &mut super::super::OwnerEraReserve,
        want_blocks: usize,
    ) -> Result<super::super::StopFreeRefillOutcome, super::super::ReserveError> {
        use super::super::cons_allocator::OwnerConsLease;
        use super::super::era_cons_pool::protocol::HandoutOutcome;
        use super::super::{OwnerEraReserve, ReserveError, StopFreeRefillOutcome};

        if self.thread != std::thread::current().id() {
            return Err(ReserveError::ForeignOwner);
        }
        if self.registry.park.poisoned.load(Ordering::Acquire) {
            return Err(ReserveError::CollectorBusy);
        }
        if !book.owner_matches_key(self.entry.key) {
            return Err(ReserveError::ForeignOwner);
        }
        book.check_heap_identity(self.registry.heap)?;
        const STOP_FREE_FREEZE_POLL_BITS: u64 =
            MutatorEntry::POLL_STOP_REQUESTED | MutatorEntry::POLL_CLOSING;
        if self.poll_word_load() & STOP_FREE_FREEZE_POLL_BITS != 0 {
            return Ok(StopFreeRefillOutcome::Frozen);
        }
        let existing_lease = book.prepare_stop_free_refill()?;
        let book_id = book.identity();
        if let Some(existing_lease) = existing_lease {
            let bound = self.entry.active_cons_book_id.load(Ordering::Acquire);
            if bound != book_id {
                return Err(ReserveError::NotOwnersBook);
            }
            match self
                .registry
                .era_cons_pool
                .try_handout(want_blocks, |metas| {
                    OwnerEraReserve::append_stop_free_ranges_to_lease(&existing_lease, metas);
                    Ok(None)
                }) {
                HandoutOutcome::Granted(metas) => {
                    self.registry
                        .owner_cons_grant_epoch
                        .fetch_add(1, Ordering::Release);
                    book.note_stop_free_append();
                    Ok(StopFreeRefillOutcome::Granted {
                        blocks: metas.len(),
                    })
                }
                HandoutOutcome::BudgetExhausted => Ok(StopFreeRefillOutcome::BudgetExhausted),
                HandoutOutcome::Frozen => Ok(StopFreeRefillOutcome::Frozen),
                HandoutOutcome::CommitRejected => Err(ReserveError::InvalidReserve),
            }
        } else {
            let bound_fresh = match self.entry.active_cons_book_id.compare_exchange(
                0,
                book_id,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => true,
                Err(existing) if existing == book_id => false,
                Err(_) => return Err(ReserveError::NotOwnersBook),
            };
            let registration = self.entry.key.registration();
            let mut created_lease: Option<Arc<OwnerConsLease>> = None;
            let outcome = self
                .registry
                .era_cons_pool
                .try_handout(want_blocks, |metas| {
                    let ranges = metas.iter().map(|meta| meta.into_range()).collect();
                    let lease = Arc::new(OwnerConsLease {
                        owner_key: self.registry.era_cons_pool.mint_owner_cons_key(),
                        registration: Some(registration),
                        open_run: AtomicBool::new(false),
                        returned: AtomicBool::new(false),
                        pending_pacing_conses: AtomicUsize::new(0),
                        blocks: Mutex::new(ranges),
                    });
                    created_lease = Some(Arc::clone(&lease));
                    Ok(Some(lease))
                });
            match outcome {
                HandoutOutcome::Granted(metas) => {
                    let lease = created_lease.expect("stop-free commit created lease");
                    {
                        let mut queue = self
                            .registry
                            .owner_cons_retire
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        queue
                            .leased
                            .entry(registration)
                            .or_default()
                            .push(Arc::downgrade(&lease));
                    }
                    self.registry
                        .owner_cons_grant_epoch
                        .fetch_add(1, Ordering::Release);
                    book.install_stop_free_lease(self.registry.heap, lease);
                    Ok(StopFreeRefillOutcome::Granted {
                        blocks: metas.len(),
                    })
                }
                HandoutOutcome::BudgetExhausted => {
                    if bound_fresh {
                        let _ = self.entry.active_cons_book_id.compare_exchange(
                            book_id,
                            0,
                            Ordering::AcqRel,
                            Ordering::Acquire,
                        );
                    }
                    Ok(StopFreeRefillOutcome::BudgetExhausted)
                }
                HandoutOutcome::Frozen => {
                    if bound_fresh {
                        let _ = self.entry.active_cons_book_id.compare_exchange(
                            book_id,
                            0,
                            Ordering::AcqRel,
                            Ordering::Acquire,
                        );
                    }
                    Ok(StopFreeRefillOutcome::Frozen)
                }
                HandoutOutcome::CommitRejected => {
                    if bound_fresh {
                        let _ = self.entry.active_cons_book_id.compare_exchange(
                            book_id,
                            0,
                            Ordering::AcqRel,
                            Ordering::Acquire,
                        );
                    }
                    Err(ReserveError::InvalidReserve)
                }
            }
        }
    }

    /// Always-on QSBR/epoch reclamation participant owned by this mutator (G6).
    #[inline]
    pub fn reclaim(&self) -> &super::super::qsbr_reclaim::ReclaimParticipant {
        self.reclaim
            .as_deref()
            .expect("Mutator ReclaimParticipant is lent to Context during serial turn")
    }

    /// Mutable access to this mutator's QSBR/epoch participant and `RetireBag`
    /// (G6).
    #[inline]
    pub fn reclaim_mut(&mut self) -> &mut super::super::qsbr_reclaim::ReclaimParticipant {
        self.reclaim
            .as_deref_mut()
            .expect("Mutator ReclaimParticipant is lent to Context during serial turn")
    }

    /// True iff this `Mutator`'s single `ReclaimParticipant` is currently lent
    /// to an attached serial `Context` (Item 4 / N6).
    #[inline]
    pub fn reclaim_is_lent(&self) -> bool {
        self.reclaim.is_none()
    }

    /// Temporarily lend this owner thread's single `ReclaimParticipant` to its
    /// attached `Context` during a serial turn so the OS thread never creates
    /// a second participant (Item 4).
    #[inline]
    pub fn take_reclaim_for_serial_turn(
        &mut self,
    ) -> Option<Box<super::super::qsbr_reclaim::ReclaimParticipant>> {
        self.reclaim.take()
    }

    /// Return this owner thread's single `ReclaimParticipant` from its
    /// `Context` when the serial turn detaches (Item 4).
    #[inline]
    pub fn restore_reclaim_from_serial_turn(
        &mut self,
        participant: Box<super::super::qsbr_reclaim::ReclaimParticipant>,
    ) {
        debug_assert!(
            self.reclaim.is_none(),
            "Mutator already holds its ReclaimParticipant"
        );
        self.reclaim = Some(participant);
    }

    /// Centrally ensure this owner's QSBR participant is pinned whenever it
    /// enters or observes `Mode::Running` (including promotion from
    /// `Mode::StartingStopped` via keeper's `finish_debt`, Item 2).
    ///
    /// Fails closed (N6) if the participant is currently lent/missing when an
    /// owner enters parallel `Mode::Running` (`run_access`, `try_apply`,
    /// `wait_started`).
    #[inline]
    pub(super) fn ensure_reclaim_pinned_for_running(&mut self) {
        let reclaim = self.reclaim.as_deref_mut().expect(
            "G6 N6 invariant violated: Mutator entered Mode::Running while its ReclaimParticipant is lent/missing",
        );
        reclaim.ensure_pinned();
    }

    /// Heap's always-on QSBR/epoch reclamation registry (G6).
    #[inline]
    pub fn reclaim_registry(&self) -> &Arc<super::super::qsbr_reclaim::ReclaimRegistry> {
        &self.registry.reclaim
    }
    /// Read-only raw pointer to this owner's cacheline-isolated safepoint poll
    /// word (`*const u64`, never `&AtomicU64`).
    ///
    /// # Validity & Ordering
    /// - Pointee lives inside `Arc<MutatorEntry>`, held alive by `self` for
    ///   `'era` (or any cloned `Arc<MutatorEntry>`).
    /// - Rust callers (including the owner-local bytecode interpreter's STOP
    ///   poll) MUST read via [`Self::poll_word_load`] or
    ///   `AtomicU64::from_ptr(ptr.cast_mut()).load(Ordering::Acquire)` — never
    ///   a plain Rust read or `read_volatile`.
    /// - JIT machine code may plain-load the aligned 64-bit word and branch on
    ///   nonzero to the synchronizing slow path.
    #[inline(always)]
    pub fn poll_word_ptr(&self) -> *const u64 {
        self.entry.poll_word_ptr()
    }

    /// Acquire load of this owner's safepoint poll word
    /// ([`MutatorEntry::POLL_STOP_REQUESTED`]).
    #[inline(always)]
    pub fn poll_word_load(&self) -> u64 {
        self.entry.poll_word_load()
    }

    /// Retain the era's facade-mark exclusion epoch so a parallel owner
    /// parking its serial turn for a keeper collection can publish its
    /// private roots in the heap's transport root table (L6.7c (c)).
    #[cold]
    #[doc(hidden)]
    pub fn parallel_epoch_retention(
        &self,
    ) -> Result<super::super::FacadeEpochRetention, super::super::FacadeMarkExclusionError> {
        self.registry.root_epoch.retain()
    }

    /// Same admission word `MutatorEntry::admitted` reads. The entry stays private.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn entry_admitted_for_test(&self) -> bool {
        self.entry.admitted()
    }

    /// Copied symbol-sidecar readiness. The sidecar stays private.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn symbols_ready_for_test(&self) -> Result<(), RegistrationError> {
        self.registry.symbols.ready()
    }

    /// Copied owner admission word. The atomic stays private.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn admission_word_for_test(&self) -> u64 {
        self.entry.admission.load(Ordering::Acquire)
    }

    /// Copied registry phase word.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn phase_word_for_test(&self) -> u64 {
        self.registry.phase.load()
    }

    /// Whether the owner admission word is the OUT sentinel.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn admission_is_out_for_test(&self) -> bool {
        self.admission_word_for_test() == AdmissionWord::OUT
    }

    /// Lock-free slice admission (the safepoint poll): zero RMWs on shared
    /// lines — one plain store to the owner-private admission word, one
    /// full fence, one plain load of the read-mostly phase word.
    ///
    /// The gated entry/rendezvous checks the old gate-held path performed
    /// are carried by the owner-local mirrors (`finished`, `published`,
    /// `run_admitted`, `young_loan`) plus the phase word. A refusal after
    /// the fence backs out to the caller's gated slow path, which is the
    /// same place the old `Busy` landed; `check_thread` on the retry then
    /// distinguishes poison.
    pub fn run_access(&mut self) -> Result<RunAccess<'_, 'era>, RegistrationError> {
        self.check_thread()?;
        if self.finished || self.published.is_some() || self.protocol.stopped {
            return Err(RegistrationError::Busy);
        }
        if self.run_admitted || self.young_loan {
            return Err(RegistrationError::OutstandingLoan);
        }
        let snapshot = self.registry.phase.load();
        if !PhaseLine::admissible(snapshot) {
            return Err(self.admission_backout());
        }
        self.entry.admission.store(
            AdmissionWord::in_slice(PhaseLine::epoch(snapshot)),
            Ordering::Release,
        );
        fence(Ordering::SeqCst);
        let phase = self.registry.phase.load();
        if !PhaseLine::admissible(phase) {
            return Err(self.admission_backout());
        }
        // Centrally pin QSBR before handing out `RunAccess` so an owner
        // promoted from `Mode::StartingStopped` to `Mode::Running` by the
        // keeper's `finish_debt` can never execute unpinned (Item 2).
        self.ensure_reclaim_pinned_for_running();
        self.run_admitted = true;
        Ok(RunAccess {
            owner: self,
            symbol_loan: false,
        })
    }

    /// Cold backout: clear the admission word and report the gated refusal.
    /// Never inline — it must not inflate the admitted fast path.
    #[cold]
    #[inline(never)]
    fn admission_backout(&self) -> RegistrationError {
        #[cfg(any(test, feature = "test-support"))]
        a8_probes::mark(a8_probes::ADMISSION_BACKOUT, 0, self.entry.key.owner);
        self.entry
            .admission
            .store(AdmissionWord::OUT, Ordering::Release);
        RegistrationError::Busy
    }

    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn begin_publication(
        &mut self,
        epoch: NonZeroU64,
    ) -> Result<OwnerPublication<'_, 'era>, RegistrationError> {
        self.check_thread()?;
        if self.published.is_some() {
            return Err(RegistrationError::Busy);
        }
        Ok(OwnerPublication { owner: self, epoch })
    }

    fn publish(&mut self, epoch: NonZeroU64) -> Result<(), RegistrationError> {
        self.check_thread()?;
        let gate = self.registry.lock()?;
        let entry = self.registry.validate(&gate, self.entry.key)?;
        let mut state = entry.state.try_lock().map_err(entry_lock_error)?;
        if self.protocol.participating
            || gate.rendezvous.phase != super::rendezvous::Phase::Idle
            || state.rendezvous.mode != super::rendezvous::Mode::Running
        {
            return Err(RegistrationError::Busy);
        }
        if self.entry.admitted() {
            return Err(RegistrationError::OutstandingLoan);
        }

        if state.phase != EntryPhase::Running || self.published.is_some() {
            return Err(RegistrationError::Busy);
        }
        if state.worker_loan
            || state.run_loan
            || self
                .local
                .as_ref()
                .is_some_and(|local| local.user_test_holds.load(Ordering::Relaxed) > 0)
        {
            return Err(RegistrationError::OutstandingLoan);
        }
        if epoch.get() <= state.epoch {
            return Err(RegistrationError::Publication);
        }
        let next = state
            .publication_generation
            .checked_add(1)
            .and_then(NonZeroU64::new)
            .ok_or(RegistrationError::Exhausted)?;
        // Every fallible identity/loan/phase check precedes moving any log.
        // Held cons tails publish back to the catalog before the image does.
        self.publish_cons_tails()?;
        // SAFETY: `check_thread()` pinned this call to the owning mutator
        // thread, `publish_cons_tails()` closed all held cons tails, and all
        // words in `self.local` belong to this live era's heap.
        let image = unsafe {
            self.local
                .as_mut()
                .expect("owner shells remain local")
                .publish()?
        };
        // SAFETY: `image` was just published from `self.local`, which belongs
        // to `(self.entry.key.heap, self.entry.young)` in this live era.
        unsafe {
            state
                .image
                .install(self.entry.key.heap, self.entry.young, image)
        }
        .map_err(|failure| {
            std::mem::forget(failure.image);
            RegistrationError::from(failure.error)
        })?;
        state.publication_generation = next.get();
        state.epoch = epoch.get();
        state.phase = EntryPhase::Published;
        self.published = Some(PublicationBinding {
            epoch,
            generation: next,
        });
        Ok(())
    }

    /// Metadata-only image restoration. It grants no heap or collection
    /// authority; A4 must add its matching resume capability at integration.
    pub(crate) fn restore(&mut self, epoch: NonZeroU64) -> Result<(), RegistrationError> {
        self.check_thread()?;
        let binding = self.published.ok_or(RegistrationError::Publication)?;
        if binding.epoch != epoch {
            return Err(RegistrationError::Publication);
        }
        let gate = self.registry.lock()?;
        let entry = self.registry.validate(&gate, self.entry.key)?;
        let mut state = entry.state.try_lock().map_err(entry_lock_error)?;
        if self.protocol.participating || gate.rendezvous.phase != super::rendezvous::Phase::Idle {
            return Err(RegistrationError::Busy);
        }

        if state.phase != EntryPhase::Published
            || state.epoch != epoch.get()
            || state.publication_generation != binding.generation.get()
        {
            return Err(RegistrationError::Publication);
        }
        if state.readers != 0 || state.worker_loan {
            return Err(RegistrationError::OutstandingLoan);
        }
        let image = state
            .image
            .take_for(self.entry.key.heap, self.entry.young)
            .map_err(RegistrationError::from)?
            .ok_or(RegistrationError::Publication)?;
        // SAFETY: `check_thread()` pinned this call to the owning mutator
        // thread, `state.phase == Published`, `binding.epoch` matched, and
        // `readers == 0` / `!worker_loan` ensure the image belongs to this
        // live era and no sweep has reclaimed its words.
        if let Err(failure) = unsafe { self.local.as_mut().expect("local shells").restore(image) } {
            let reason = failure.error.into();
            // SAFETY: returning the untouched image just taken from this entry
            // after a failed restore.
            if let Err(reinstall) = unsafe {
                state
                    .image
                    .install(self.entry.key.heap, self.entry.young, failure.image)
            } {
                std::mem::forget(reinstall.image);
            }
            return Err(reason);
        }
        state.phase = EntryPhase::Running;
        self.published = None;
        Ok(())
    }

    pub fn finish(mut self, epoch: NonZeroU64) -> Result<(), MutatorFinishFailure<'era>> {
        let result = (|| {
            self.check_thread()?;
            if self
                .local
                .as_ref()
                .is_some_and(|local| local.user_test_holds.load(Ordering::Relaxed) > 0)
            {
                return Err(RegistrationError::OutstandingLoan);
            }
            if self.published.is_none() {
                self.publish(epoch)?;
            }
            let binding = self.published.ok_or(RegistrationError::Publication)?;
            if binding.epoch != epoch {
                return Err(RegistrationError::Publication);
            }
            let gate = self.registry.lock()?;
            let entry = self.registry.validate(&gate, self.entry.key)?;
            let mut state = entry.state.try_lock().map_err(entry_lock_error)?;
            if state.phase != EntryPhase::Published || state.worker_loan || state.run_loan {
                return Err(RegistrationError::OutstandingLoan);
            }
            state.phase = EntryPhase::Retiring;
            Ok(())
        })();
        match result {
            Ok(()) => {
                self.finished = true;
                Ok(())
            }
            Err(reason) => Err(MutatorFinishFailure {
                reason,
                owner: self,
            }),
        }
    }

    pub(crate) fn take_young_loan(&mut self) -> Result<YoungWorkerLoan<'era>, RegistrationError> {
        self.check_thread()?;
        let gate = self.registry.lock()?;
        let entry = self.registry.validate(&gate, self.entry.key)?;
        let mut state = entry.state.try_lock().map_err(entry_lock_error)?;
        if state.phase != EntryPhase::Running
            || state.worker_loan
            || state.run_loan
            || self.entry.admitted()
        {
            return Err(RegistrationError::OutstandingLoan);
        }
        if state.rendezvous.mode != super::rendezvous::Mode::Running
            || matches!(
                gate.rendezvous.phase,
                super::rendezvous::Phase::Stopping(_) | super::rendezvous::Phase::Tracing(_)
            )
        {
            return Err(RegistrationError::Busy);
        }
        let log = self
            .local
            .as_mut()
            .expect("local owner")
            .cold
            .young
            .take_owner_payload()?;
        state.worker_loan = true;
        self.young_loan = true;
        Ok(YoungWorkerLoan {
            registry: self.registry,
            key: self.entry.key,
            log: Some(log),
            _unshared: PhantomData,
        })
    }

    pub(crate) fn return_young_loan(
        &mut self,
        mut loan: YoungWorkerLoan<'era>,
    ) -> Result<(), YoungLoanFailure<'era>> {
        let result = (|| {
            self.check_thread()?;
            if !std::ptr::eq(self.registry, loan.registry) || self.entry.key.heap != loan.key.heap {
                return Err(RegistrationError::WrongHeap);
            }
            if self.entry.key.owner != loan.key.owner {
                return Err(RegistrationError::WrongOwner);
            }
            if self.entry.key != loan.key {
                return Err(RegistrationError::StaleRegistration);
            }
            let gate = self.registry.lock()?;
            let entry = self.registry.validate(&gate, self.entry.key)?;
            let mut state = entry.state.try_lock().map_err(entry_lock_error)?;
            if !state.worker_loan || state.phase != EntryPhase::Running {
                return Err(RegistrationError::OutstandingLoan);
            }
            let log = loan.log.take().ok_or(RegistrationError::OutstandingLoan)?;
            if let Err((error, log)) = self
                .local
                .as_mut()
                .expect("local owner")
                .cold
                .young
                .restore_owner_payload(log)
            {
                loan.log = Some(log);
                return Err(error.into());
            }
            state.worker_loan = false;
            self.young_loan = false;
            Ok(())
        })();
        match result {
            Ok(()) => Ok(()),
            Err(reason) => Err(YoungLoanFailure { reason, loan }),
        }
    }
}

/// Copied owner-GC census for the re-homed root-slot tests. Every field is a
/// copy; the owner state and the root bank stay internal.
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnerGcSnapshot {
    pub allocated_count: usize,
    pub bytes_since_gc: usize,
    pub memory_use_counts: [u64; crate::tagged::gc::MEMORY_USE_COUNT_LEN],
    pub root_words: Vec<usize>,
    pub root_capacity: usize,
    pub root_slot_generation: u64,
}

impl RunAccess<'_, '_> {
    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn state(&mut self) -> &mut OwnerGcState {
        self.owner.local.as_mut().expect("resident owner state")
    }

    /// Copied hot-byte charge. Absent when this owner has no resident state.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn hot_bytes_since_gc_for_test(&self) -> Option<usize> {
        self.owner
            .local
            .as_ref()
            .map(|local| local.hot.bytes_since_gc)
    }

    /// Name through a retained descriptor while the matching cell reader is held.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn symbol_table_name_at_for_test(
        &mut self,
        address: usize,
        handle: &SymbolHandle,
        id: crate::intern::SymId,
    ) -> crate::intern::NameId {
        // Copy the era registry handle first. The cell reader then borrows this
        // access mutably, and the name read uses the copied handle.
        let registry = self.owner.registry;
        let _reader = self.symbol_ref(handle).expect("matching cell reader");
        registry
            .symbols
            .tables
            .retained_name_at_for_test(address, id.to_raw() as usize)
    }

    /// Name through a retained descriptor after poison. Does not take a reader.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn retained_symbol_name_for_test(
        &self,
        address: usize,
        id: crate::intern::SymId,
    ) -> crate::intern::NameId {
        self.owner
            .registry
            .symbols
            .tables
            .retained_name_at_for_test(address, id.to_raw() as usize)
    }

    /// VIS row: copied owner-GC census for the re-homed root-slot tests.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn owner_gc_snapshot_for_test(&mut self) -> OwnerGcSnapshot {
        let state = self.state();
        OwnerGcSnapshot {
            allocated_count: state.hot.allocated_count,
            bytes_since_gc: state.hot.bytes_since_gc,
            memory_use_counts: state.hot.memory_use_counts,
            root_words: state.root_words_bits(),
            root_capacity: state.root_scratch_capacity(),
            root_slot_generation: state.root_slot_generation,
        }
    }

    /// Fence hook (AUTHORITY row): exhausts the owner's root-slot generation
    /// to force the overflow refusal path. There is deliberately no general
    /// generation setter; the state field itself stays private.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub(crate) fn exhaust_root_slot_generation_for_test(&mut self) {
        self.state().root_slot_generation = u64::MAX;
    }

    /// Value-FENCE hook (class C3): assertion-only plant of a non-heap scalar
    /// into this owner's root scratch slot. Callers go through
    /// `neovm_value::test_support::authority::plant_scalar_root_for_test`.
    ///
    /// # Safety
    /// `value` must be a non-heap scalar (immediate or bare symbol), `root`
    /// must name one of this owner's rooted slots, and the owner must be
    /// exclusively borrowed by `self`.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub(crate) unsafe fn plant_scalar_root_for_test(
        &mut self,
        root: &OwnerRootSlot<'_>,
        value: crate::tagged::value::TaggedValue,
    ) {
        assert!(
            !value.is_heap_object(),
            "plant_scalar_root_for_test requires a non-heap scalar value"
        );
        // SAFETY: `value` is asserted non-heap and caller upholds slot
        // ownership under this exclusive `RunAccess`.
        unsafe {
            self.owner
                .local
                .as_mut()
                .unwrap()
                .set_root_slot(root.index, value)
                .expect("valid root slot index");
        }
    }

    /// Era follow-up row (peer 10:5xZ item 3): copied owner region-statistics
    /// snapshot. The owner state itself stays internal.
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    #[doc(hidden)]
    pub(crate) fn region_stats_for_test(&mut self) -> super::super::alloc_region::RegionStats {
        self.state().region_stats
    }

    /// Era follow-up row: copied root-bank shape `(len, capacity)`. The bank
    /// itself stays internal; callers cannot push, clear or borrow it.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn root_bank_for_test(&mut self) -> (usize, usize) {
        let state = self.state();
        (state.root_scratch_len(), state.root_scratch_capacity())
    }

    /// Era follow-up row: copied owner allocation count. The owner GC state
    /// itself stays internal.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn allocated_count_for_test(&mut self) -> usize {
        self.state().hot.allocated_count
    }

    /// Value-FENCE hook (class C3): seed one rooted mark word into this
    /// owner's root scratch. Callers go through
    /// `neovm_value::test_support::authority::push_root_scratch_for_test`.
    ///
    /// # Safety
    /// The caller is the owner thread of this exclusive run access, no
    /// collection or GC transition runs concurrently, and every seeded value
    /// is a same-heap immediate (or remains reachable from the world roots).
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub(crate) unsafe fn push_root_scratch_for_test(
        &mut self,
        value: crate::tagged::value::TaggedValue,
    ) {
        // SAFETY: upheld by caller contract.
        unsafe { self.state().push_root_slot(value) };
    }

    /// Value-FENCE hook (class C3): seed the generation-pacing promoted
    /// counter. Callers go through
    /// `neovm_value::test_support::authority::set_promoted_since_major_for_test`.
    ///
    /// # Safety
    /// Same owner-exclusive serial-fixture contract as
    /// [`Self::push_root_scratch_for_test`].
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub(crate) unsafe fn set_promoted_since_major_for_test(&mut self, promoted: usize) {
        self.state().hot.pacing.promoted_since_major = promoted;
    }

    /// Value-FENCE hook (class C3): seed one remembered-set entry. Callers go
    /// through `neovm_value::test_support::authority::push_remset_for_test`.
    ///
    /// # Safety
    /// Same owner-exclusive serial-fixture contract as
    /// [`Self::push_root_scratch_for_test`]; the seeded value must be a
    /// same-heap immediate.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub(crate) unsafe fn push_remset_for_test(&mut self, value: crate::tagged::value::TaggedValue) {
        self.state().hot.remset.push(value);
    }
}

impl Drop for Mutator<'_> {
    fn drop(&mut self) {
        if !self.finished {
            self.registry.poison();
            if let Some(local) = self.local.take() {
                // Owner-confined storage stays on its original thread.
                std::mem::forget(local);
            }
        }
    }
}

/// Transfer only the payload, never the owner's SATB buffer or hot state.
/// A lost worker poisons instead of returning or losing its canonical log.
pub struct YoungWorkerLoan<'era> {
    registry: &'era Registry,
    key: MutatorKey,
    log: Option<YoungBlockLog>,
    _unshared: PhantomData<Cell<()>>,
}
pub(crate) struct YoungLoanFailure<'era> {
    pub(crate) reason: RegistrationError,
    pub(crate) loan: YoungWorkerLoan<'era>,
}
impl<'era> YoungLoanFailure<'era> {
    pub(crate) fn into_loan(self) -> YoungWorkerLoan<'era> {
        self.loan
    }
}
impl std::fmt::Debug for YoungLoanFailure<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("YoungLoanFailure")
            .field(&self.reason)
            .finish()
    }
}
impl Drop for YoungWorkerLoan<'_> {
    fn drop(&mut self) {
        if let Some(log) = self.log.take() {
            self.registry.poison();
            std::mem::forget(log);
        }
    }
}

static_assertions::assert_impl_all!(MutatorPermit<'static>: Send);
static_assertions::assert_not_impl_any!(MutatorPermit<'static>: Sync, Clone, Copy);
static_assertions::assert_not_impl_any!(Mutator<'static>: Send, Sync, Clone, Copy);
static_assertions::assert_not_impl_any!(OwnerPublication<'static, 'static>: Send, Sync, Clone, Copy);
static_assertions::assert_not_impl_any!(RunAccess<'static, 'static>: Send, Sync, Clone, Copy);
static_assertions::assert_impl_all!(YoungWorkerLoan<'static>: Send);
static_assertions::assert_not_impl_any!(YoungWorkerLoan<'static>: Sync, Clone, Copy);

impl<'era> Mutator<'era> {
    /// Hold the A8 probe suppressor across `body`. `Suppression` stays
    /// crate-private; dropping it restores the previous recording scope.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn with_a8_probes_suppressed_for_test<R>(body: impl FnOnce() -> R) -> R {
        let _guard = super::a8_probes::suppress();
        body()
    }
}
