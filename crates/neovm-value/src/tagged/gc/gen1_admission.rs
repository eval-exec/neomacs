//! Value-layer capability wrapping an exclusively held, quiescent collector loan.
//!
//! Runtime scheduling/backing authorities are checked separately by their
//! owning layer after this capability is constructed.
use super::QuiescentCollector;

/// Owning the actual exclusive loan prevents concurrent collector mutation for
/// this lifetime.
#[must_use = "consume this capability into checked production admission"]
pub struct Gen1Admission<'heap> {
    collector: QuiescentCollector<'heap>,
}
impl std::fmt::Debug for Gen1Admission<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Gen1Admission")
            .field("heap", &self.collector.heap_identity())
            .finish_non_exhaustive()
    }
}
impl<'heap> Gen1Admission<'heap> {
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub fn check(collector: QuiescentCollector<'heap>) -> Self {
        Self { collector }
    }

    pub(in crate::tagged::gc) fn collector_mut(&mut self) -> &mut QuiescentCollector<'heap> {
        &mut self.collector
    }

    /// Read-only preflight proving the exclusively held, drained GEN1 heap
    /// satisfies the same stopped-collection payload support check
    /// (`collection::supported`) that `EraCore::admit_rooted` enforces on the
    /// keeper thread.
    ///
    /// Running this check before transferring the World baton into a keeper
    /// thread keeps unsupported heaps (e.g. `Sqlite`, unhydrated/unregistered
    /// weak hash tables, or `gc-memory-telemetry` builds) cleanly
    /// rollback-capable without poisoning a `PreparedHeapTransfer`.
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub fn preflight_era_supported(&mut self) -> Result<(), super::RendezvousError> {
        super::mutator_registration::preflight_era_supported(self.collector.registration_heap_mut())
    }

    /// Retract this heap's observation owner. The caller passes the receipt to
    /// `prepare_detached` after its own frames that still need the owner.
    #[doc(hidden)]
    pub fn detach_source_observations(
        &mut self,
    ) -> Result<
        crate::tagged::collection_reads::SourceObservationsDetached,
        crate::tagged::collection_reads::SourceObservationError,
    > {
        self.collector.detach_source_observations()
    }

    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn install_canonical_source_observations(&mut self) {
        self.collector.install_canonical_source_observations();
    }

    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn leak_canonical_source_observation_owner(&mut self) {
        self.collector.leak_canonical_source_observation_owner();
    }

    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn validate_source_observation_export(
        &mut self,
    ) -> Result<(), crate::tagged::collection_reads::SourceObservationError> {
        self.collector.validate_source_observation_export()
    }

    #[inline]
    #[doc(hidden)]
    pub fn heap_identity(&self) -> super::HeapIdentity {
        self.collector.heap_identity()
    }

    /// Hand the exclusive loan back to the caller. The reference-free
    /// transfer's destination callback returns this loan so the transfer can
    /// check it is the same allocation. There is no second constructor.
    #[doc(hidden)]
    pub fn into_collector(self) -> QuiescentCollector<'heap> {
        self.collector
    }
}

static_assertions::assert_not_impl_any!(Gen1Admission<'static>: Send, Sync, Clone, Copy);
