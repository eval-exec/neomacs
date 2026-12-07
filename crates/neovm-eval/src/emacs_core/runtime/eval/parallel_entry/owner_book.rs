//! A parallel owner's allocation book and the closed-book proof every
//! publication of its roots requires (ALLOCATION A1).
//!
//! While detached, a serial owner bump-allocates conses from an
//! [`OwnerAllocRegion`] carved out of its [`OwnerEraReserve`]. Every time the
//! owner publishes its roots (a stop's park, a ticket request, the give-back
//! after a ticket, the final leave, a native `nmjit` extent), the region and
//! its open run must be closed first, so the collector sees no half-handed
//! run and the unhanded tail is refunded.
//!
//! The rule is structural, not a list of call sites to remember:
//! - The only way to walk the owner Context's roots is [`OwnerRoots::new`],
//!   and it takes a [`RegionClosed`].
//! - The only way to get a [`RegionClosed`] is [`OwnerAlloc::close`]. That
//!   closes the region and the reserve's open run, then verifies the minted
//!   [`neovm_value::tagged::gc::ClosedBook`] against the owner's own
//!   `Mutator`.
//! So a new publication point cannot be written without closing first: it
//! has no other way to obtain the owner's roots.

use neovm_value::tagged::gc::{
    ClosedConsReserve, HeapIdentity, Mutator, MutatorKey, OwnerAllocRegion, OwnerEraReserve,
    ReserveError, STOP_FREE_BATCH_CAP, StopFreeRefillOutcome,
};
use neovm_value::tagged::transport::SharedRoot;
use neovm_value::value::Value;

use super::super::Context;

/// The owner half of the reserve seam agreed with gcfix (#19534). A1 owns it;
/// A2b supplies the production per-owner mailbox and the keeper's grant at
/// each all-owner stop, without changing this side.
pub(crate) trait OwnerConsReserveChannel {
    /// The owner's book missed (no reserve, or the reserve is spent): ask for
    /// one at the next stop. CONSES_SINCE_GRANT sizes the request.
    fn demand_cons_reserve(&self, conses_since_grant: u64);

    /// Same demand, also recording whether the owner already holds a live
    /// stop-free lease that a non-collecting stop must reclaim before
    /// re-granting.
    fn demand_cons_reserve_with_lease(&self, conses_since_grant: u64, _holds_live_lease: bool) {
        self.demand_cons_reserve(conses_since_grant);
    }

    /// Whether this channel permits stop-free cons block refills via
    /// `Mutator::try_refill_owner_cons_stop_free`.
    fn allows_stop_free_refill(&self) -> bool {
        false
    }

    /// Record a stop-free refill grant on the channel's era stats without
    /// acquiring any coordinator lock.
    fn note_stop_free_grant(&self) {}

    /// A reserve the keeper granted this owner at a stop, if one is waiting.
    /// Never blocks. Only the book itself can call this (the witness is
    /// private to this module), at its miss and at its close; see
    /// [`Rejoined`].
    fn take_granted_cons_reserve(&self, rejoined: &Rejoined) -> Option<ClosedConsReserve>;

    /// The owner is done with its book (its section ends): the closed book
    /// leaves the owner here. Only a stopped keeper can return its lease to
    /// the heap, so A2b's retire path takes it from here at the next stop.
    fn retire_cons_reserve(&self, closed: ClosedConsReserve);
}

/// Production until A2b, and retained for tests that explicitly verify
/// `NoGrants` behavior: nothing is ever granted, so every owner cons takes
/// the ticket.
pub(crate) struct NoGrants;

#[cfg(test)]
static FORCE_NO_GRANTS_FOR_TEST: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Test-only RAII guard forcing [`NoGrants`] even when a production
/// `OwnerReserveHub` is present.
#[cfg(test)]
pub(crate) struct ForceNoGrantsForTest(());

#[cfg(test)]
impl ForceNoGrantsForTest {
    pub(crate) fn arm() -> Self {
        FORCE_NO_GRANTS_FOR_TEST.store(true, std::sync::atomic::Ordering::SeqCst);
        Self(())
    }
}

#[cfg(test)]
impl Drop for ForceNoGrantsForTest {
    fn drop(&mut self) {
        FORCE_NO_GRANTS_FOR_TEST.store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

#[cfg(test)]
pub(crate) fn force_no_grants_for_test_enabled() -> bool {
    FORCE_NO_GRANTS_FOR_TEST.load(std::sync::atomic::Ordering::Acquire)
}

impl OwnerConsReserveChannel for NoGrants {
    fn demand_cons_reserve(&self, _conses_since_grant: u64) {}

    fn take_granted_cons_reserve(&self, _rejoined: &Rejoined) -> Option<ClosedConsReserve> {
        None
    }

    fn retire_cons_reserve(&self, closed: ClosedConsReserve) {
        // No grant ever reached this owner, so the book holds no lease.
        drop(closed);
    }
}

/// Witness that the owner's book is taking a grant at one of its own two
/// rejoin points: a miss (the region ran out, so the book closes and looks
/// for a reserve) and a close (the publication about to happen verifies the
/// book against the owner's registration). Its field is private, so nothing
/// outside this module can build one.
///
/// The book, not the stop sites, decides when to take a grant. A keeper
/// binds the owner's registration to a granted book under `AllStopped`, at
/// ANY stop the owner sits out: a poll park, a ticket request, the
/// give-back window (the owner has given its turn back but not re-entered),
/// a native `nmjit` safepoint, or a collection inside the owner's own
/// ticket. Taking the grant at the return of each of those is a list to
/// keep complete, and a missed entry fails the next close's verify with
/// `NotOwnersBook`. The registration binding is read only by that verify,
/// and the region is used only after a miss, so taking at those two points
/// covers every stop by construction. Both run on the owner's thread after
/// the stop returned, so the grant (bound under `AllStopped`) happens
/// before the take.
#[derive(Debug)]
pub(crate) struct Rejoined(());

static_assertions::assert_not_impl_any!(Rejoined: Clone, Copy, Default);

/// The owner's allocation book: the region it bumps from, the reserve the
/// region's runs are carved out of (both owner-confined, `!Send`), and the
/// channel its grants arrive through.
pub(crate) struct OwnerAlloc {
    region: OwnerAllocRegion,
    reserve: OwnerEraReserve,
    key: MutatorKey,
    channel: Box<dyn OwnerConsReserveChannel>,
    /// Conses handed out since the last grant: the size of the next demand.
    conses_since_grant: u64,
    /// Whether this owner's context allows stop-free refills (disabled when
    /// `Context::gc_stress` is set so stress mode falls back to stopped GCs).
    stop_free_enabled: bool,
    /// Adaptive per-owner stop-free refill batch size (`1 -> 2 -> 4 -> 8`,
    /// capped at `STOP_FREE_BATCH_CAP`), reset to `1` after any collection or
    /// stopped grant.
    stop_free_batch_blocks: usize,
    /// A grant was taken and nothing has been carved from it yet (rows
    /// classify what happens to it: see `test_grants::Arm::uncarvable`).
    #[cfg(test)]
    fresh_grant: bool,
}

/// Evidence that the owner's region and open run were closed, and the closed
/// book verified against the owner's registration, as of this value's
/// creation. Only [`OwnerAlloc::close`] creates one. It carries no borrow, so
/// it can live across a native `nmjit` run (whose safepoints re-borrow the
/// owner's section). Nothing on the paths that hold one allocates on the
/// owner's book: native code never does, and a ticket request or a park
/// publishes immediately.
#[must_use = "a closed-book proof is what a publication of the owner's roots takes"]
#[derive(Debug)]
pub(crate) struct RegionClosed(());

static_assertions::assert_not_impl_any!(RegionClosed: Clone, Copy, Default);

/// Why the owner's book could not be closed for a publication. Every case is
/// a stop-protocol fault: the publication must not happen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BookCloseError {
    /// `close_for_stop_detached` or `ClosedBook::verify` refused.
    Reserve(ReserveError),
    /// A between-tickets close was asked of an owner attached under a
    /// ticket (its book closed at that ticket's request).
    NotLocal,
}

impl OwnerAlloc {
    /// An empty book for the owner registered as KEY. Until a grant arrives
    /// it holds no run, and every close succeeds trivially.
    pub(crate) fn for_owner(key: MutatorKey) -> Self {
        Self::with_channel(key, Box::new(NoGrants))
    }

    pub(crate) fn with_channel(key: MutatorKey, channel: Box<dyn OwnerConsReserveChannel>) -> Self {
        Self::with_channel_and_stop_free(key, channel, true)
    }

    pub(crate) fn with_channel_and_stop_free(
        key: MutatorKey,
        channel: Box<dyn OwnerConsReserveChannel>,
        stop_free_enabled: bool,
    ) -> Self {
        Self {
            region: OwnerAllocRegion::new(),
            reserve: OwnerEraReserve::for_registration(key),
            key,
            channel,
            conses_since_grant: 0,
            stop_free_enabled,
            stop_free_batch_blocks: 1,
            #[cfg(test)]
            fresh_grant: false,
        }
    }

    /// A new cons `(CAR . CDR)` from the owner's book, or `None`: the caller
    /// then takes the ticket and allocates serially. The miss has already
    /// asked the channel for a reserve.
    #[inline(always)]
    pub(crate) fn alloc_cons(&mut self, car: Value, cdr: Value) -> Option<Value> {
        if let Some(cons) = self.region.alloc_cons(car, cdr) {
            self.conses_since_grant += 1;
            #[cfg(test)]
            test_grants::note_bump(cons);
            return Some(cons);
        }
        self.alloc_cons_after_miss(None, car, cdr)
    }

    /// Same fast bump path, attempting a stop-free `EraConsBlockPool` refill
    /// through `mutator` before falling back to a stopped keeper demand.
    #[inline(always)]
    pub(crate) fn alloc_cons_with_mutator(
        &mut self,
        mutator: &Mutator<'_>,
        car: Value,
        cdr: Value,
    ) -> Option<Value> {
        if let Some(cons) = self.region.alloc_cons(car, cdr) {
            self.conses_since_grant += 1;
            #[cfg(test)]
            test_grants::note_bump(cons);
            return Some(cons);
        }
        self.alloc_cons_after_miss(Some(mutator), car, cdr)
    }

    /// The open run is exhausted or the region is closed: close it (refunding
    /// nothing, or the tail of a run a publication left), carve the next run,
    /// and retry once. On reserve exhaustion, attempt a stop-free pool refill
    /// when permitted; otherwise demand a stopped reserve and return `None`.
    #[cold]
    #[inline(never)]
    fn alloc_cons_after_miss(
        &mut self,
        mutator: Option<&Mutator<'_>>,
        car: Value,
        cdr: Value,
    ) -> Option<Value> {
        self.take_pending_grant();
        let carved = self
            .reserve
            .close_for_stop_detached(&mut self.region)
            .and_then(|_closed| self.reserve.carve_cons_detached(&mut self.region));
        #[cfg(test)]
        if std::mem::take(&mut self.fresh_grant) {
            // A taken grant's first carve: it fails only if a collection
            // returned the lease first (the book then holds nothing), or the
            // book cannot carve a block it holds (a bug).
            test_grants::note_first_carve(carved.is_ok(), self.reserve.holds_reserve());
        }
        if carved.is_ok() {
            let cons = self.region.alloc_cons(car, cdr)?;
            self.conses_since_grant += 1;
            #[cfg(test)]
            test_grants::note_bump(cons);
            return Some(cons);
        }
        if self.stop_free_enabled
            && self.channel.allows_stop_free_refill()
            && let Some(mutator) = mutator
        {
            if !self.reserve.holds_reserve() {
                self.stop_free_batch_blocks = 1;
            }
            let want_blocks = self.stop_free_batch_blocks.clamp(1, STOP_FREE_BATCH_CAP);
            if let Ok(StopFreeRefillOutcome::Granted { .. }) =
                mutator.try_refill_owner_cons_stop_free(&mut self.reserve, want_blocks)
            {
                self.channel.note_stop_free_grant();
                self.stop_free_batch_blocks = self
                    .stop_free_batch_blocks
                    .saturating_mul(2)
                    .min(STOP_FREE_BATCH_CAP);
                if self.reserve.carve_cons_detached(&mut self.region).is_ok() {
                    let cons = self.region.alloc_cons(car, cdr)?;
                    self.conses_since_grant += 1;
                    #[cfg(test)]
                    test_grants::note_bump(cons);
                    return Some(cons);
                }
            }
        }
        self.channel
            .demand_cons_reserve_with_lease(self.conses_since_grant, self.reserve.holds_reserve());
        None
    }

    /// A rejoin point (see [`Rejoined`]): install a reserve the keeper
    /// granted since the book last looked. The stop that granted it returned
    /// every owner lease first, so the previous reserve is no longer live. A
    /// reserve bound to another registration, or a grant while the previous
    /// one is still live, is a protocol fault: fail closed.
    fn take_pending_grant(&mut self) {
        let Some(granted) = self.channel.take_granted_cons_reserve(&Rejoined(())) else {
            return;
        };
        assert_eq!(
            granted.registration(),
            Some(self.key.registration()),
            "neovm internal error: a cons reserve granted to another owner reached this one"
        );
        // Drop a lease the stop returned externally, so the book is empty.
        let _ = self.reserve.close_for_stop_detached(&mut self.region);
        assert!(
            !self.reserve.holds_reserve(),
            "neovm internal error: a cons reserve was granted while this owner's previous one is live"
        );
        self.reserve = granted.into_active();
        self.conses_since_grant = 0;
        self.stop_free_batch_blocks = 1;
        #[cfg(test)]
        {
            self.fresh_grant = true;
        }
    }

    /// Close the region and the reserve's open run (refunding the unhanded
    /// tail), then verify the closed book against OWNER. Idempotent on an
    /// already-closed book. A grant bound at a stop since the book last
    /// looked is installed first: the verify checks the book against that
    /// binding.
    pub(crate) fn close(&mut self, owner: &Mutator<'_>) -> Result<RegionClosed, BookCloseError> {
        self.take_pending_grant();
        let closed = self
            .reserve
            .close_for_stop_detached(&mut self.region)
            .map_err(BookCloseError::Reserve)?;
        closed
            .verify(owner, &self.reserve, &self.region)
            .map_err(BookCloseError::Reserve)?;
        Ok(RegionClosed(()))
    }
}

#[cfg(test)]
impl OwnerAlloc {
    /// The owner's section reports where the owner is (see
    /// [`test_grants::Spot`]).
    pub(crate) fn note_spot_for_test(&self, spot: test_grants::Spot) {
        test_grants::note_spot(self.key.registration().get(), spot);
    }

    /// Whether a grant waits in this owner's test mailbox.
    pub(crate) fn grant_waiting_for_test(&self) -> bool {
        test_grants::grant_waiting(self.key.registration().get())
    }

    /// Whether the give-back hold may end early: an armed row's window
    /// grant has been bound (see [`test_grants::give_back_hold_done`]).
    pub(crate) fn give_back_hold_done_for_test(&self) -> bool {
        test_grants::give_back_hold_done(self.key.registration().get())
    }
}

/// `test-support` builds (other crates' tests) keep the give-back hold, but
/// nothing outside neovm-eval's cfg(test) rows can arm it, and they have no
/// test mailbox: the hold, when armed, runs its full length.
#[cfg(all(feature = "test-support", not(test)))]
impl OwnerAlloc {
    pub(crate) fn give_back_hold_done_for_test(&self) -> bool {
        false
    }
}

impl Drop for OwnerAlloc {
    /// The owner's section ends: close the book and hand it to the channel,
    /// exactly once, whether or not it holds a reserve. Only a stopped keeper
    /// can return a lease, so a live one must not be dropped here. The
    /// retire is also where the channel drains a grant bound after the
    /// book's last take (a stop on the exit path) and forgets the owner, so
    /// it runs for a book that never held a reserve too.
    fn drop(&mut self) {
        let _ = self.reserve.close_for_stop_detached(&mut self.region);
        let book = std::mem::replace(
            &mut self.reserve,
            OwnerEraReserve::for_registration(self.key),
        );
        match book.into_closed() {
            Ok(closed) => self.channel.retire_cons_reserve(closed),
            Err((error, book)) => {
                // The book was just closed, so this cannot happen; keep the
                // lease rather than drop it (the era's finish reports it).
                debug_assert!(false, "a closed owner book refused into_closed: {error:?}");
                std::mem::forget(book);
            }
        }
    }
}

/// The owner Context's roots, plus any values it carries in Rust locals,
/// as shared roots of its heap. Only constructible with a [`RegionClosed`].
#[must_use]
pub(crate) struct OwnerRoots(Vec<SharedRoot>);

impl OwnerRoots {
    /// Every word of the Context's `trace_private_roots`, then CARRIED.
    pub(crate) fn new(
        ctx: &Context,
        heap: HeapIdentity,
        carried: &[Value],
        _closed: &RegionClosed,
    ) -> Self {
        let mut values = Vec::new();
        ctx.trace_private_roots(&mut values);
        values.extend_from_slice(carried);
        Self(
            values
                .into_iter()
                // SAFETY: `SharedRoot::in_heap_identity` requires a mutator of
                // `heap` and a live value whose traced objects belong to that
                // heap. The owner is that mutator; its Context holds every
                // traced value, and every carried value was produced under a
                // ticket of this owner or read from its rooted state, until
                // the publication completes.
                .map(|value| unsafe { SharedRoot::in_heap_identity(heap, value) })
                .collect(),
        )
    }

    pub(crate) fn as_slice(&self) -> &[SharedRoot] {
        &self.0
    }

    pub(crate) fn into_vec(self) -> Vec<SharedRoot> {
        self.0
    }
}

/// Test-only grants (ALLOCATION A1): a per-owner mailbox the keeper fills at
/// its stops through `grant_owner_cons_reserves_stopped`, standing in for
/// A2b's production mailbox. Rows arm it with [`test_grants::Arm`].
#[cfg(test)]
pub(crate) mod test_grants {
    use super::{ClosedConsReserve, MutatorKey, OwnerConsReserveChannel, Rejoined};
    use crate::emacs_core::eval::world::Baton;
    use neovm_value::tagged::gc::{AllStopped, MeasuredInterval, ParallelHeapEra};
    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};

    struct Mailbox {
        key: MutatorKey,
        /// The owner's book missed (or it was just created): grant at the next
        /// stop that can.
        wants: bool,
        granted: Option<ClosedConsReserve>,
        /// Where the owner last said it was (see [`Spot`]).
        spot: Spot,
    }

    /// Where an owner is, as its section reports it, for rows that place a
    /// grant at one point of the owner's protocol.
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub(crate) enum Spot {
        /// Between tickets, running or parked at a poll.
        Running,
        /// Its turn given back, not yet re-entered (`detach_and_give_back`
        /// between `give_back` and `enter_running`).
        GiveBackWindow,
        /// The leave closed its book for the last time; it waits for its
        /// final ticket.
        Exiting,
    }

    impl Spot {
        const fn bits(self) -> u8 {
            match self {
                Spot::Running => 1,
                Spot::GiveBackWindow => 2,
                Spot::Exiting => 3,
            }
        }
    }

    static ENABLED: AtomicBool = AtomicBool::new(false);
    /// The keeper hook grants only while this is set (see
    /// [`Arm::stop_granting`]).
    static GRANTING: AtomicBool = AtomicBool::new(false);
    /// 0, or the [`Spot::bits`] of the only spot the keeper hook grants at
    /// (see [`Arm::grant_only_at`]).
    static ONLY_AT: AtomicU8 = AtomicU8::new(0);
    /// Grants bound while the owner was in its give-back window.
    static WINDOW_GRANTS: AtomicU64 = AtomicU64::new(0);
    /// Conses any armed owner's book handed out.
    static BOOK_BUMPS: AtomicU64 = AtomicU64::new(0);
    /// Grants an armed owner's book took out of its mailbox.
    static TAKEN: AtomicU64 = AtomicU64::new(0);
    /// Taken grants whose first carve failed because a collection had
    /// returned the lease first (a stimulus outcome).
    static RETURNED_BEFORE_USE: AtomicU64 = AtomicU64::new(0);
    /// Taken grants whose first carve failed while the book still held the
    /// lease (a fresh one-block grant always has a run: a bug).
    static UNCARVABLE: AtomicU64 = AtomicU64::new(0);
    /// While set, the bits of every cons a book hands out (see
    /// [`Arm::record_bumps`]).
    static RECORDING: AtomicBool = AtomicBool::new(false);
    static BUMPED: Mutex<Vec<u64>> = Mutex::new(Vec::new());
    static MAILBOXES: Mutex<Option<HashMap<u64, Mailbox>>> = Mutex::new(None);
    static GRANTS: AtomicU64 = AtomicU64::new(0);
    /// Books owners handed back at the end of their sections. Their leases
    /// stay in the heap's table until a collection returns them; the row
    /// collects before teardown, and disarming forgets these handles.
    static RETIRED: Mutex<Vec<ClosedConsReserve>> = Mutex::new(Vec::new());

    fn with_mailboxes<R>(f: impl FnOnce(&mut HashMap<u64, Mailbox>) -> R) -> R {
        let mut guard = MAILBOXES
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        f(guard.get_or_insert_with(HashMap::new))
    }

    /// While armed, every new owner gets a test mailbox, and keeper stops
    /// grant reserves to owners that want one. Disarming forgets any reserve
    /// still waiting in a mailbox (the era is torn down with the row).
    pub(crate) struct Arm(());

    impl Arm {
        pub(crate) fn arm() -> Self {
            GRANTS.store(0, Ordering::Relaxed);
            ONLY_AT.store(0, Ordering::Release);
            WINDOW_GRANTS.store(0, Ordering::Relaxed);
            BOOK_BUMPS.store(0, Ordering::Relaxed);
            TAKEN.store(0, Ordering::Relaxed);
            RETURNED_BEFORE_USE.store(0, Ordering::Relaxed);
            UNCARVABLE.store(0, Ordering::Relaxed);
            RECORDING.store(false, Ordering::Release);
            BUMPED
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clear();
            ENABLED.store(true, Ordering::Release);
            GRANTING.store(true, Ordering::Release);
            Self(())
        }

        /// Grant only to owners at SPOT, so a row places the grant at one
        /// point of the owner's protocol instead of waiting for the timing:
        /// - [`Spot::GiveBackWindow`]: after a give-back's close, before the
        ///   owner re-enters (only the next miss or close can take it);
        /// - [`Spot::Exiting`]: after the leave's last close, while the owner
        ///   waits for its final ticket (no take can reach it; only the
        ///   retire).
        pub(crate) fn grant_only_at(&self, spot: Spot) {
            ONLY_AT.store(spot.bits(), Ordering::Release);
        }

        /// Grants bound while the owner was in its give-back window.
        pub(crate) fn window_grants(&self) -> u64 {
            WINDOW_GRANTS.load(Ordering::Relaxed)
        }

        /// Whether some armed owner is at SPOT now.
        pub(crate) fn owner_at(&self, spot: Spot) -> bool {
            with_mailboxes(|boxes| boxes.values().any(|mailbox| mailbox.spot == spot))
        }

        /// Let the next owner's give-back hold wait for its own window grant
        /// (rows that place one grant per owner, one owner after another).
        pub(crate) fn rearm_window(&self) {
            WINDOW_GRANTS.store(0, Ordering::Relaxed);
        }

        /// Grants the armed owners' books took (at a miss or a close).
        pub(crate) fn taken(&self) -> u64 {
            TAKEN.load(Ordering::Relaxed)
        }

        /// Taken grants a collection returned before the book carved them.
        pub(crate) fn returned_before_use(&self) -> u64 {
            RETURNED_BEFORE_USE.load(Ordering::Relaxed)
        }

        /// Taken grants the book held but could not carve: must stay 0.
        pub(crate) fn uncarvable(&self) -> u64 {
            UNCARVABLE.load(Ordering::Relaxed)
        }

        /// Conses the armed owners' books handed out.
        pub(crate) fn book_bumps(&self) -> u64 {
            BOOK_BUMPS.load(Ordering::Relaxed)
        }

        /// Record every cons the books hand out from now on, so a row can ask
        /// whether a given cell came from a book.
        pub(crate) fn record_bumps(&self) {
            RECORDING.store(true, Ordering::Release);
        }

        /// Whether CONS was handed out by an owner's book while recording.
        pub(crate) fn bumped(&self, cons: super::Value) -> bool {
            let bits = cons.bits() as u64;
            BUMPED
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .contains(&bits)
        }

        /// Grants still waiting in a registered mailbox.
        pub(crate) fn waiting_grants(&self) -> usize {
            with_mailboxes(|boxes| {
                boxes
                    .values()
                    .filter(|mailbox| mailbox.granted.is_some())
                    .count()
            })
        }

        /// Stop granting, so a row's final collection returns every lease
        /// without granting new ones to owners still tearing down.
        pub(crate) fn stop_granting(&self) {
            GRANTING.store(false, Ordering::Release);
        }

        /// Reserves granted since arming.
        pub(crate) fn grants(&self) -> u64 {
            GRANTS.load(Ordering::Relaxed)
        }

        /// Mailboxes still registered: an owner's book unregisters its own
        /// when it retires.
        pub(crate) fn live_mailboxes(&self) -> usize {
            with_mailboxes(|boxes| boxes.len())
        }

        /// Reserves handed back through `retire_cons_reserve`: retired books
        /// and grants drained from a mailbox at retirement.
        pub(crate) fn retired(&self) -> usize {
            RETIRED
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .len()
        }
    }

    impl Drop for Arm {
        fn drop(&mut self) {
            ENABLED.store(false, Ordering::Release);
            GRANTING.store(false, Ordering::Release);
            for retired in RETIRED
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .drain(..)
            {
                std::mem::forget(retired);
            }
            if let Some(boxes) = MAILBOXES
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take()
            {
                for (_, mailbox) in boxes {
                    if let Some(reserve) = mailbox.granted {
                        std::mem::forget(reserve);
                    }
                }
            }
        }
    }

    pub(crate) fn enabled() -> bool {
        ENABLED.load(Ordering::Acquire)
    }

    /// A taken grant's first carve: CARVED, and whether the book still
    /// HOLDS its lease.
    pub(crate) fn note_first_carve(carved: bool, holds: bool) {
        if !enabled() || carved {
            return;
        }
        if holds {
            UNCARVABLE.fetch_add(1, Ordering::Relaxed);
        } else {
            RETURNED_BEFORE_USE.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// A book handed out CONS.
    pub(crate) fn note_bump(cons: super::Value) {
        if !enabled() {
            return;
        }
        BOOK_BUMPS.fetch_add(1, Ordering::Relaxed);
        if RECORDING.load(Ordering::Acquire) {
            BUMPED
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(cons.bits() as u64);
        }
    }

    /// Whether a grant waits in REGISTRATION's mailbox.
    pub(crate) fn grant_waiting(registration: u64) -> bool {
        enabled()
            && with_mailboxes(|boxes| {
                boxes
                    .get(&registration)
                    .is_some_and(|mailbox| mailbox.granted.is_some())
            })
    }

    /// The give-back hold of an armed row ends once a window grant has been
    /// bound: this owner's (it waits in the mailbox) or any earlier one (a
    /// later give-back does not hold again). Unarmed rows hold their full
    /// length.
    pub(crate) fn give_back_hold_done(registration: u64) -> bool {
        enabled() && (grant_waiting(registration) || WINDOW_GRANTS.load(Ordering::Relaxed) > 0)
    }

    /// The owner registered as REGISTRATION is now at SPOT.
    pub(crate) fn note_spot(registration: u64, spot: Spot) {
        if !enabled() {
            return;
        }
        with_mailboxes(|boxes| {
            if let Some(mailbox) = boxes.get_mut(&registration) {
                mailbox.spot = spot;
            }
        });
    }

    /// Whether the row grants only at [`Spot::Exiting`]: the leaving owner
    /// then waits, polling, until a grant is bound on its exit path.
    pub(crate) fn exit_handshake_armed() -> bool {
        enabled() && ONLY_AT.load(Ordering::Acquire) == Spot::Exiting.bits()
    }

    /// The channel for a new owner while armed: its mailbox starts wanting a
    /// reserve, so the first stop grants one.
    pub(crate) fn channel_for(key: MutatorKey) -> Box<dyn OwnerConsReserveChannel> {
        let registration = key.registration().get();
        with_mailboxes(|boxes| {
            boxes.insert(
                registration,
                Mailbox {
                    key,
                    wants: true,
                    granted: None,
                    spot: Spot::Running,
                },
            );
        });
        Box::new(MailboxForTest { registration })
    }

    struct MailboxForTest {
        registration: u64,
    }

    impl OwnerConsReserveChannel for MailboxForTest {
        fn demand_cons_reserve(&self, _conses_since_grant: u64) {
            with_mailboxes(|boxes| {
                if let Some(mailbox) = boxes.get_mut(&self.registration) {
                    mailbox.wants = true;
                }
            });
        }

        fn take_granted_cons_reserve(&self, _rejoined: &Rejoined) -> Option<ClosedConsReserve> {
            let taken = with_mailboxes(|boxes| {
                boxes
                    .get_mut(&self.registration)
                    .and_then(|mailbox| mailbox.granted.take())
            });
            if taken.is_some() {
                TAKEN.fetch_add(1, Ordering::Relaxed);
            }
            taken
        }

        fn retire_cons_reserve(&self, closed: ClosedConsReserve) {
            RETIRED
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(closed);
            // A grant that arrived after the owner's last rejoin leaves with it.
            with_mailboxes(|boxes| {
                if let Some(granted) = boxes
                    .get_mut(&self.registration)
                    .and_then(|mailbox| mailbox.granted.take())
                {
                    RETIRED
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push(granted);
                }
                boxes.remove(&self.registration);
            });
        }
    }

    /// The keeper's hook at a collecting stop (after the collection returned
    /// every owner lease): one block for every armed owner that wants a
    /// reserve and has none waiting. A refused grant stays wanted for the
    /// next collecting stop. At a ticket-lending batch stop the batch grant
    /// refuses (`Registration(Publication)`), so the hook runs only here;
    /// where A2b's production grant runs is gcfix's call.
    pub(crate) fn grant_pending(era: &ParallelHeapEra<'_, Baton>, stopped: &AllStopped<'_>) {
        if !enabled() || !GRANTING.load(Ordering::Acquire) {
            return;
        }
        let requests: Vec<_> = with_mailboxes(|boxes| {
            boxes
                .values()
                .filter(|mailbox| mailbox.wants && mailbox.granted.is_none())
                .filter(|mailbox| match ONLY_AT.load(Ordering::Acquire) {
                    0 => true,
                    only => mailbox.spot.bits() == only,
                })
                .map(|mailbox| (mailbox.key, MeasuredInterval::zero()))
                .collect()
        });
        if requests.is_empty() {
            return;
        }
        let Ok(outcomes) = era.grant_owner_cons_reserves_stopped(stopped, &requests) else {
            return;
        };
        with_mailboxes(|boxes| {
            for (key, outcome) in outcomes {
                let Ok(reserve) = outcome else { continue };
                match boxes.get_mut(&key.registration().get()) {
                    Some(mailbox) => {
                        mailbox.granted = Some(reserve);
                        mailbox.wants = false;
                        GRANTS.fetch_add(1, Ordering::Relaxed);
                        if mailbox.spot == Spot::GiveBackWindow {
                            WINDOW_GRANTS.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    None => std::mem::forget(reserve),
                }
            }
        });
    }
}
