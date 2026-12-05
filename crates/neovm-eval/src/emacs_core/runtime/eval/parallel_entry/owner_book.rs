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
    HeapIdentity, Mutator, MutatorKey, OwnerAllocRegion, OwnerEraReserve, ReserveError,
};
use neovm_value::tagged::transport::SharedRoot;
use neovm_value::value::Value;

use super::super::Context;

/// The owner's allocation book: the region it bumps from and the reserve the
/// region's runs are carved out of. Both are owner-confined (`!Send`).
pub(crate) struct OwnerAlloc {
    region: OwnerAllocRegion,
    reserve: OwnerEraReserve,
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
        Self {
            region: OwnerAllocRegion::new(),
            reserve: OwnerEraReserve::for_registration(key),
        }
    }

    /// Close the region and the reserve's open run (refunding the unhanded
    /// tail), then verify the closed book against OWNER. Idempotent on an
    /// already-closed book.
    pub(crate) fn close(&mut self, owner: &Mutator<'_>) -> Result<RegionClosed, BookCloseError> {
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
