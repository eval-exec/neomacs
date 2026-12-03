//! Dormant unentered export.
//!
//! Pending keeper commits 30–37, which may reshape this type without a
//! compatibility burden. It is not a heap reconstruction and it does not write
//! a phase word. The only mint is [`StopScope::export_unentered`], which
//! consumes that scope and today's [`AllStopped`] proof.

use super::super::RendezvousError;
use super::super::rendezvous::{AllStopped, AllStoppedFailure};
use super::stop_scope::{StopScope, StoppedInterval};
use std::marker::PhantomData;
use std::rc::Rc;

/// Inert reservation for one lexical stop. No collector, loan, or resume API.
#[must_use]
#[doc(hidden)]
pub struct UnenteredReservation<'s, 'era> {
    interval: StoppedInterval<'s, 'era>,
    _thread: PhantomData<Rc<()>>,
}

impl<'s, 'era> UnenteredReservation<'s, 'era> {
    pub(super) fn from_interval(interval: StoppedInterval<'s, 'era>) -> Self {
        Self {
            interval,
            _thread: PhantomData,
        }
    }

    /// Heap identity recorded on the stopped proof. Not a loan of that heap.
    #[doc(hidden)]
    pub fn heap_identity(&self) -> crate::tagged::gc::HeapIdentity {
        self.interval.heap_identity()
    }

    /// Stop epoch recorded on the proof. Not a loan and not a new stop.
    #[doc(hidden)]
    pub fn epoch(&self) -> std::num::NonZeroU64 {
        self.interval.epoch()
    }

    /// Re-check the publication. Not a heap loan and not a phase write.
    #[doc(hidden)]
    pub fn validate_owner(
        &self,
        owner: &super::PublishedOwner,
    ) -> Result<(), super::super::RendezvousError> {
        self.interval.validate_owner(owner)
    }

    /// The serial ring's head under this stop: an owner with its queued
    /// generation, or the Baton group.
    #[doc(hidden)]
    pub fn serial_head(
        &self,
    ) -> Result<Option<super::super::rendezvous::RingClient>, super::super::RendezvousError> {
        self.interval.serial_head()
    }

    /// Serial requests queued or granted under this stop.
    #[doc(hidden)]
    pub fn serial_ring_len(&self) -> Result<usize, super::super::RendezvousError> {
        self.interval.serial_ring_len()
    }

    /// L6.7 K3: grant the serial ring's head inside this stop. The keeper
    /// driver grants between lends; no lend is out while it decides.
    #[doc(hidden)]
    pub fn grant_serial_head(
        &mut self,
        ready: impl FnOnce(super::super::MutatorKey, std::num::NonZeroU64) -> bool,
    ) -> Result<Option<super::super::rendezvous::SerialGrant>, super::super::RendezvousError> {
        self.interval.grant_serial_head(ready)
    }

    /// L6.7b b3: grant a Baton-group head inside this stop, between lends.
    #[doc(hidden)]
    pub fn grant_baton_group(
        &mut self,
    ) -> Result<Option<super::super::rendezvous::SerialGrant>, super::super::RendezvousError> {
        self.interval.grant_baton_group()
    }

    /// Retire a grant issued under this stop, exactly once.
    #[doc(hidden)]
    pub fn retire_serial_grant(
        &mut self,
        grant: super::super::rendezvous::SerialGrant,
    ) -> Result<(), super::super::RendezvousError> {
        self.interval.retire_serial_grant(grant)
    }

    /// [`Self::retire_serial_grant`] installing the owner's give-back roots
    /// first (`AllStopped::retire_serial_grant_with_roots`).
    #[doc(hidden)]
    pub fn retire_serial_grant_with_roots(
        &mut self,
        grant: super::super::rendezvous::SerialGrant,
        roots: &[crate::tagged::transport::SharedRoot],
    ) -> Result<(), super::super::RendezvousError> {
        self.interval.retire_serial_grant_with_roots(grant, roots)
    }

    /// Finish the already-traced epoch. This reservation does not collect,
    /// loan the heap, or hand out the stopped proof.
    #[doc(hidden)]
    pub fn complete_traced(self) -> Result<(), AllStoppedFailure<'era>> {
        self.interval.complete_traced()
    }
}

impl<'s> StopScope<'s> {
    /// Mint the dormant reservation from this scope and the existing stop.
    /// Failure returns both inputs. Nothing here writes the phase word.
    #[doc(hidden)]
    pub fn export_unentered<'era>(
        self,
        stopped: AllStopped<'era>,
    ) -> Result<UnenteredReservation<'s, 'era>, (StopScope<'s>, AllStopped<'era>, RendezvousError)>
    {
        match self.bind(stopped) {
            Ok(interval) => Ok(UnenteredReservation::from_interval(interval)),
            Err(held) => Err(held),
        }
    }
}

static_assertions::assert_not_impl_any!(UnenteredReservation<'static, 'static>: Send, Sync, Clone, Copy);
