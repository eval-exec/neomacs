//! Keeper-only full collection over owned publications. No heap loan escapes.
use super::super::cons_allocator::{CapturedParallelYoung, ParallelYoungLogs};
use super::super::generational::{
    GenerationCycle, MinorCollectionAdmissionError, ParallelMinorAdmissionError,
};
use super::super::young_registry::YoungBlockLog;
use super::super::*;
use super::image::{CollectionHistory, CollectionWork, ResponsePacing};
use super::rendezvous::entry_state;
use super::*;
use crate::tagged::header::HashTableObj;

#[cfg(all(
    any(test, feature = "test-support"),
    not(feature = "gc-memory-telemetry")
))]
#[path = "weak_policy_tests.rs"]
mod weak_policy_tests;
#[cfg(all(
    any(test, feature = "test-support"),
    not(feature = "gc-memory-telemetry")
))]
pub(crate) use weak_policy_tests::{WeakPolicyCase, WeakPolicyHost, run_weak_policy_case};

#[cfg(all(
    any(test, feature = "test-support"),
    not(feature = "gc-memory-telemetry")
))]
#[path = "stopped_adapter_fixture_tests.rs"]
mod stopped_adapter_fixture_tests;
#[cfg(all(
    any(test, feature = "test-support"),
    not(feature = "gc-memory-telemetry")
))]
pub use stopped_adapter_fixture_tests::{
    StoppedAdapterEphemeronFixture, StoppedAdapterResourceFixture,
    assert_stopped_adapter_ephemerons, assert_stopped_adapter_resources,
    prepare_stopped_adapter_ephemerons, prepare_stopped_adapter_resources,
};

#[cfg(all(test, not(feature = "gc-memory-telemetry")))]
mod threading_payload_tests {
    //! Narrow stopped-collector test access, with no dependency on World code.
    //! Real-World integration proofs are registered by the runtime thread suite.

    use super::{AllStopped, RendezvousError};
    use crate::tagged::header::VecLikeHeader;
    use crate::tagged::value::TaggedValue;

    #[cfg(any(test, feature = "test-support"))]
    impl TaggedValue {
        /// Preserve the collector projection inside a stopped graph check. The
        /// caller checks exact heap membership before dereferencing the raw pointer;
        /// this accessor does not publish through serial observation/TLS machinery.
        pub(crate) fn gc_veclike_ptr_for_stopped_threading_test(
            self,
            _stopped: &AllStopped<'_>,
        ) -> Option<*const VecLikeHeader> {
            self.gc_veclike_ptr()
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    impl AllStopped<'_> {
        /// Acknowledge the no-collection result after the GEN0 minor refusal.
        /// The callback neither inspects the heap nor changes liveness.
        pub(crate) fn acknowledge_refused_minor_for_threading_test(
            &mut self,
        ) -> Result<(), RendezvousError> {
            self.trace(|_, _| Ok(()))
        }
    }
}

pub type CollectionError = RendezvousError;

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum MinorCollectionError {
    #[error(transparent)]
    Collection(#[from] CollectionError),
}

static_assertions::assert_impl_all!(MinorCollectionError: Send, Sync, Copy);

fn minor_admission(error: ParallelMinorAdmissionError) -> CollectionError {
    match error {
        ParallelMinorAdmissionError::Admission(MinorCollectionAdmissionError::CollectorBusy) => {
            RendezvousError::Busy
        }
        ParallelMinorAdmissionError::Capture(error) => error.into(),
    }
}

enum YoungCapture {
    Major,
    Minor(CapturedParallelYoung),
}

impl From<YoungRegistryError> for RendezvousError {
    fn from(error: YoungRegistryError) -> Self {
        RegistrationError::from(error).into()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CollectionReport {
    pub epoch: u64,
    pub major: bool,
    pub roots: usize,
    pub frozen_owners: usize,
    /// Frozen owner root words the keeper actually seeded before the mark.
    ///
    /// This isolates the joined-scan contribution from legacy, World, image
    /// and shared-root transport sources in `roots`, and it is counted at the
    /// seed site (not at the read site), so a two-owner join can assert that
    /// BOTH batches were seeded even when a dropped `SharedRoot` would
    /// otherwise keep an object alive for one collection.
    pub frozen_root_words: usize,
    pub cycle: usize,
    /// Last completed runtime-owned heap census, excluding image object
    /// storage while retaining separately owned hash backing.
    pub live_bytes: usize,
    /// Post-sweep global charged live balance, retained canonically in owner 0.
    pub allocated_count: usize,
    pub(crate) memory_use_counts: [u64; MEMORY_USE_COUNT_LEN],
    pub(crate) total_allocated_bytes: u64,
}

#[cfg(feature = "test-support")]
impl CollectionReport {
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn frozen_owners(&self) -> usize {
        self.frozen_owners
    }
}

/// Whether `supported_at` is running during era admission (where an in-flight
/// hash-table custom `:test` callback or authority borrow is transient and
/// retryable) or during an active stop in `collect_stopped_kind` (where all
/// mutators are already stopped and `b14a2` guarantees `test_depth == 0` and
/// `authority == 0`, so any non-zero value cannot clear by retrying).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::tagged::gc) enum SupportedPhase {
    Admission,
    Stopped,
}

pub(in crate::tagged::gc) fn supported(heap: &TaggedHeap) -> Result<(), CollectionError> {
    supported_at(heap, SupportedPhase::Admission)
}

pub(in crate::tagged::gc) fn supported_at(
    heap: &TaggedHeap,
    phase: SupportedPhase,
) -> Result<(), CollectionError> {
    // B14c: `gc-memory-telemetry` builds are now admitted directly;
    // `StoppedCollectorJob::run` installs a RAII `StoppedTelemetryGuard`
    // aggregating all peer `PublishedGcImage` + `CollectionWork` buffers so
    // `memory_inventory::snapshot` produces a complete all-owner inventory at
    // every stopped phase (zero partial data).
    //
    // The stopped major runs `finish_stopped_mark_adapters` before the sweep
    // (E3 slice 1), so a nonempty finalizer registry, doomed batch, weak-table
    // list, always-swept list, or pending surface/video drain no longer makes
    // the heap uncollectible: F, W, the three reclaims, and the record-only
    // resource arms all run inside the stop.
    let inspect = |header: *const GcHeader| -> Result<(), CollectionError> {
        // SAFETY: admission or AllStopped retains initialized catalog storage;
        // no mutator/worker, callback, or collection overlaps this preflight.
        unsafe {
            if (*header).kind != HeapObjectKind::VecLike {
                return Ok(());
            }
            let ptr = header.cast::<VecLikeHeader>();
            match (*ptr).type_tag {
                // E3.2 + B14b: the stopped sweep detaches a user-ptr,
                // module-function, or sqlite payload into the pending-native
                // batch instead of invoking its finalizer under the stopped
                // heap loan; the stopped completion drains it on the keeper
                // thread after the loan and before owners resume (the
                // completed-cycle block is the serial backstop). SQLite
                // handles live in the process-shared, World-tagged
                // `SQLITE_REGISTRY` so keeper-thread deferred drop reclaims
                // unreachable handles cleanly without touching TLS (deliberate
                // GNU 31.1 divergence: `src/sqlite.c:229,255` assigns
                // `sqlite_free`, while `src/alloc.c:3228` is a no-op leak).
                VecLikeType::UserPtr | VecLikeType::ModuleFunction | VecLikeType::Sqlite => Ok(()),
                VecLikeType::HashTable => {
                    // Admission has exclusive serial authority; a stopped job
                    // installs its real AllStopped before reaching this visit.
                    // A weak table is swept by `mark_and_sweep_weak_tables`
                    // inside the stopped major (E3 slice 1) and stopped minor,
                    // mutating only the heap-owned hydrated entry index via
                    // `CollectorTables::edit` -> `KeeperTableMut::edit_storage`
                    // (the same in-place storage write `pdump/convert.rs`
                    // `hydrate_parked_weak_tables` performs at load; the
                    // stopped collector never frees, relocates, or reallocates
                    // a permanent or mapped shell).
                    //
                    // Structural eligibility stays strict: unhydrated storage
                    // (`pending_entries().is_some()`), an active user-test
                    // (`depth != 0`), or an active authority word
                    // (`authority != 0`) are always refused.
                    //
                    // Pre- vs post-partition registration proof: once a table
                    // is permanently black (`header.generation.permanent()`, or
                    // a mapped table after `promote_and_blacken_world_stopped` set
                    // `partition_dump && dump_blackened`), the main mark skips
                    // it, so `mark_and_sweep_weak_tables` reaches it on a
                    // stopped major iff it is registered in
                    // `always_swept_weak_tables_set`
                    // (`mark_sweep.rs:510-523,567-596`). Before partition
                    // (`!permanently_black`), normal `mark_all()` and
                    // `seed_all_mapped_children()` trace it into
                    // `weak_hash_tables`.
                    //
                    // Depth and the authority word are object metadata. Read
                    // them before inspect: a stopped visit's keeper lease
                    // CASes the word to WRITER, so an in-callback load would
                    // see the lease's own bit.
                    let object = ptr.cast::<HashTableObj>();
                    let (depth, authority) = (
                        (*object).test_depth.load(Ordering::Acquire),
                        (*object).authority.load(Ordering::Acquire),
                    );
                    let (weakness, pending_clear) = heap.collector_tables().inspect(
                        ptr.cast_mut().cast(),
                        |ht| (ht.weakness, ht.data.pending_entries().is_none()),
                    );
                    let permanently_black = (*header).generation.permanent()
                        || (!(*header).flags.boxed() && heap.partition_dump && heap.dump_blackened);
                    let registered_if_permanent = !permanently_black
                        || heap
                            .always_swept_weak_tables_set
                            .contains(&object.cast_mut());
                    if weakness.is_some() {
                        // B14a residual (Lead Condition 4): weak tables are
                        // hydrated at pdump load and permanent/post-partition
                        // weak tables are registered in
                        // `always_swept_weak_tables_set` at promotion/load.
                        // Violating either is a structural collector invariant
                        // failure (`Poisoned`), never a user-reachable refusal.
                        if !pending_clear || !registered_if_permanent {
                            tracing::error!(
                                ?weakness,
                                pending_clear,
                                permanently_black,
                                registered_if_permanent,
                                "B14a structural weak-hash invariant violated"
                            );
                            return Err(RendezvousError::Poisoned);
                        }
                        // Active custom `:test` callback (`depth != 0`) or
                        // table authority borrow (`authority != 0`):
                        // - At `Admission` (e.g. mid-command opt-in called
                        //   inside a custom `:test`), this is transient ->
                        //   `RendezvousError::Busy` so the caller retries once
                        //   the callback unwinds instead of latching permanent
                        //   `Refused`.
                        // - At `Stopped` (`collect_stopped_kind`), all mutators
                        //   are already stopped (`b14a2` forbids parking with
                        //   `test_depth > 0`), so retrying cannot clear it ->
                        //   non-retryable `RendezvousError::Publication`.
                        if depth != 0 || authority != 0 {
                            tracing::debug!(
                                ?phase,
                                ?weakness,
                                depth,
                                authority,
                                "weak hash table busy during preflight"
                            );
                            return match phase {
                                SupportedPhase::Admission => Err(RendezvousError::Busy),
                                SupportedPhase::Stopped => Err(RendezvousError::Publication),
                            };
                        }
                    }
                    Ok(())
                }
                // These own mutable Lisp edges, not just native identities.
                // The keeper job retains its real AllStopped scope across
                // full/minor tracing and sweep; both child dispatches use
                // the concrete payload's exhaustive visit_children schema.
                VecLikeType::Thread | VecLikeType::Mutex | VecLikeType::CondVar => Ok(()),
                // Every admitted non-threading kind is named so a new tag
                // requires an explicit stopped-collection policy decision.
                VecLikeType::Vector
                | VecLikeType::Bignum
                | VecLikeType::Marker
                | VecLikeType::Overlay
                | VecLikeType::SymbolWithPos
                | VecLikeType::Process
                | VecLikeType::Frame
                | VecLikeType::Window
                | VecLikeType::BoolVector
                | VecLikeType::Buffer
                | VecLikeType::Obarray
                | VecLikeType::Terminal
                | VecLikeType::WindowConfiguration
                | VecLikeType::TsNode
                | VecLikeType::Subr
                | VecLikeType::Xwidget
                | VecLikeType::XwidgetView
                | VecLikeType::Lambda
                | VecLikeType::CharTable
                | VecLikeType::SubCharTable
                | VecLikeType::Record
                | VecLikeType::Font
                | VecLikeType::Macro
                | VecLikeType::ByteCode
                | VecLikeType::Timer
                // E3 slice 1: the stopped major queues a finalizer's function
                // (F) and records a dead surface/video handle's id for the
                // post-stop drain; the sweep itself only drops the shell or
                // records the id. No native callback runs inside the stop.
                | VecLikeType::Finalizer
                | VecLikeType::SurfaceHandle
                | VecLikeType::VideoHandle => Ok(()),
            }
        }
    };
    for &address in &heap.non_cons_object_addrs {
        inspect(address as *const GcHeader)?;
    }
    for item in &heap.mapped_veclike_objects {
        inspect(item.header().cast::<GcHeader>())?;
    }
    Ok(())
}

/// Test-support entry to the stopped admission preflight without constructing
/// a full owner protocol. The accessor stays crate-private; the value-crate
/// collection tests exercise the same `supported` path the keeper uses.
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub(super) fn supported_for_test(heap: &TaggedHeap) -> Result<(), CollectionError> {
    supported(heap)
}

fn map_supported_to_registration(error: CollectionError) -> RegistrationError {
    match error {
        RendezvousError::Busy => RegistrationError::Busy,
        RendezvousError::Poisoned => RegistrationError::Poisoned,
        RendezvousError::Registration(reg) => reg,
        RendezvousError::Identity
        | RendezvousError::Loan
        | RendezvousError::Publication
        | RendezvousError::Generation
        | RendezvousError::Readers
        | RendezvousError::Capacity
        | RendezvousError::Root => RegistrationError::Publication,
    }
}

impl<'heap, K: EraKeeper> EraCore<'heap, K> {
    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn admit_rooted_with_weak_tables_for_test<
        A: construction::CoreAdmission<'heap, K>,
    >(
        admission: A,
        roots: FrozenLegacyRoots,
        tables: &[TaggedValue],
        prepare: impl FnOnce(
            &K,
        ) -> Result<
            (
                super::super::FacadeEpochRetention,
                symbol_authority::SymbolBacking,
            ),
            RegistrationError,
        >,
    ) -> Result<(Self, A::Evidence), EraAdmissionFailure<'heap, K>> {
        let (mut checked, witness) = admission.into_checked();
        let (collector, keeper) = checked.parts_mut();
        let permission = if roots.heap_identity() != collector.heap_identity() {
            Err(RegistrationError::WrongHeap)
        } else {
            WeakSweepPermit::mint(collector.registration_heap_mut(), keeper, tables).and_then(
                |permit| {
                    supported_at(collector.registration_heap_mut(), SupportedPhase::Admission)
                        .map(|()| permit)
                        .map_err(map_supported_to_registration)
                },
            )
        };
        let permit = match permission {
            Ok(permit) => permit,
            Err(reason) => return Err(checked.refuse(reason)),
        };
        let (mut era, witness) = Self::admit_checked(
            checked,
            witness,
            prepare,
            #[cfg(any(test, feature = "test-support"))]
            InitialTablePreparation::Actual,
        )?;
        era.weak_sweep = Some(permit.bind(era.registry.as_ref().expect("new era registry")));
        era.legacy_roots = Some(roots);
        Ok((era, witness))
    }

    fn weak_sweep_permit(&self) -> Option<&WeakSweepPermit> {
        #[cfg(any(test, feature = "test-support"))]
        {
            self.weak_sweep.as_ref()
        }
        #[cfg(not(any(test, feature = "test-support")))]
        {
            None
        }
    }

    #[cold]
    pub(super) fn admit_rooted<A: construction::CoreAdmission<'heap, K>>(
        admission: A,
        roots: FrozenLegacyRoots,
        prepare: impl FnOnce(
            &K,
        ) -> Result<
            (
                super::super::FacadeEpochRetention,
                symbol_authority::SymbolBacking,
            ),
            RegistrationError,
        >,
    ) -> Result<(Self, A::Evidence), EraAdmissionFailure<'heap, K>> {
        let (mut checked, witness) = admission.into_checked();
        let (collector, _) = checked.parts_mut();
        let validation = if roots.heap_identity() != collector.heap_identity() {
            Err(RegistrationError::WrongHeap)
        } else {
            supported_at(collector.registration_heap_mut(), SupportedPhase::Admission)
                .map_err(map_supported_to_registration)
        };
        if let Err(reason) = validation {
            return Err(checked.refuse(reason));
        }
        let (mut era, witness) = Self::admit_checked(
            checked,
            witness,
            prepare,
            #[cfg(any(test, feature = "test-support"))]
            InitialTablePreparation::Actual,
        )?;
        era.legacy_roots = Some(roots);
        Ok((era, witness))
    }

    fn check_collection(&self, stopped: &AllStopped<'_>) -> Result<(), CollectionError> {
        if !stopped.matches_registry(self.registry()) {
            return Err(RendezvousError::Identity);
        }
        stopped.check_world_roots(self.heap_identity())?;
        if self.legacy_roots.is_none() {
            return Err(RendezvousError::Publication);
        }
        Ok(())
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn with_stopped_heap_for_test<R>(
        &self,
        stopped: &AllStopped<'_>,
        body: impl for<'h> FnOnce(&'h TaggedHeap) -> R,
    ) -> Result<R, CollectionError> {
        self.check_collection(stopped)?;
        let mut collector = self
            .collector
            .try_borrow_mut()
            .map_err(|_| RendezvousError::Busy)?;
        Ok(body(
            collector
                .as_mut()
                .ok_or(RendezvousError::Publication)?
                .registration_heap_mut(),
        ))
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn charge_serial_bytes_for_test(
        &self,
        stopped: &AllStopped<'_>,
        bytes: usize,
    ) -> Result<(), CollectionError> {
        self.check_collection(stopped)?;
        let mut collector = self
            .collector
            .try_borrow_mut()
            .map_err(|_| RendezvousError::Busy)?;
        let heap = collector
            .as_mut()
            .ok_or(RendezvousError::Publication)?
            .registration_heap_mut();
        let state = heap.current_mutator_gc_mut();
        state.bytes_since_gc = state.bytes_since_gc.saturating_add(bytes);
        Ok(())
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn set_gc_threshold_for_test(
        &self,
        stopped: &AllStopped<'_>,
        threshold: usize,
    ) -> Result<(), CollectionError> {
        self.check_collection(stopped)?;
        let mut collector = self
            .collector
            .try_borrow_mut()
            .map_err(|_| RendezvousError::Busy)?;
        collector
            .as_mut()
            .ok_or(RendezvousError::Publication)?
            .registration_heap_mut()
            .set_gc_threshold(threshold);
        Ok(())
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn gc_threshold_for_test(
        &self,
        stopped: &AllStopped<'_>,
    ) -> Result<usize, CollectionError> {
        self.with_stopped_heap_for_test(stopped, |heap| heap.gc_threshold())
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn gc_collections_for_test(
        &self,
        stopped: &AllStopped<'_>,
    ) -> Result<usize, CollectionError> {
        self.with_stopped_heap_for_test(stopped, |heap| heap.gc_collections())
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn owns_heap_word_for_test(
        &self,
        stopped: &AllStopped<'_>,
        proof: super::HeapWord,
    ) -> Result<bool, CollectionError> {
        self.with_stopped_heap_for_test(stopped, |heap| {
            // SAFETY: a `HeapWord` is minted only in this crate from a live
            // `TaggedValue`, so its bits are a valid value; the ownership probe
            // compares heap ranges and never dereferences outside them.
            heap.owns_heap_value_for_test(unsafe { TaggedValue::from_bits(proof.bits()) })
        })
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn alloc_serial_cons_for_test(
        &self,
        stopped: &AllStopped<'_>,
    ) -> Result<super::HeapWord, CollectionError> {
        self.check_collection(stopped)?;
        let mut collector = self
            .collector
            .try_borrow_mut()
            .map_err(|_| RendezvousError::Busy)?;
        let heap = collector
            .as_mut()
            .ok_or(RendezvousError::Publication)?
            .registration_heap_mut();
        let cons = heap.alloc_cons(TaggedValue::fixnum(1), TaggedValue::fixnum(2));
        heap.close_alloc_regions();
        Ok(super::HeapWord::new(cons.bits()))
    }

    /// Grant closed cons reserves for a batch of registered owners during a
    /// single [`AllStopped`] stop.
    ///
    /// Restores the legacy GC image once (folding any live serial-turn /
    /// `WorldTurn` GC facts and resident young-log blocks accrued directly on
    /// `heap` while entry 0 was frozen, via
    /// [`PublishedGcImage::restore_legacy_for_collection`]), attempts a
    /// registration-bound grant for each `(owner, interval)` in input order,
    /// closes serial allocation regions, and refreezes the legacy image before
    /// returning.
    ///
    /// Why folding instead of `restore_legacy`: `restore_legacy` refuses with
    /// `ImageError::DestinationOccupied` (`RegistrationError::Publication`)
    /// whenever `heap` carries non-empty live serial facts or resident young
    /// blocks, because overwriting them would drop accrued GC accounting /
    /// barrier state and orphan the resident shell's `pending_mutators` slot.
    /// Using `restore_legacy_for_collection` preserves that invariant on both
    /// post-GC stops (empty-destination fast path -> `restore_legacy`) and
    /// non-collecting stops (exact same preflight + young-shell merge +
    /// `Facts::take`/`merge_into_heap` fold as `collect_stopped_kind`).
    ///
    /// Refusals for individual owners (e.g. `ForeignOwner`, `NotOwnersBook`,
    /// `CollectorBusy`, `Capacity`) are returned per-entry as
    /// `Err(ReserveError)` without aborting remaining owners or breaching the
    /// stop; only era-level infrastructure failures (wrong stop, collector
    /// borrow/publication failure, legacy image restore/refreeze failure)
    /// return `Err(CollectionError)`.
    #[cold]
    pub(super) fn grant_owner_cons_reserves_stopped(
        &self,
        stopped: &AllStopped<'_>,
        requests: &[(MutatorKey, super::super::MeasuredInterval)],
    ) -> Result<
        Vec<(
            MutatorKey,
            Result<super::super::ClosedConsReserve, super::super::ReserveError>,
        )>,
        CollectionError,
    > {
        self.check_collection(stopped)?;
        if requests.is_empty() {
            return Ok(Vec::new());
        }
        // Check collector quiescence BEFORE taking or folding the frozen
        // legacy image (matching `owner_era_reserve::grant_cons_at_stop` and
        // `CollectorQuiescence::check`, while still permitting other owners'
        // stopped reserves). If an incremental/concurrent major mark or sweep
        // is live, refusing here with `Busy` guarantees no serial facts
        // (`black_born`, `major_cons_writes`, `satb_snapshotted_owners`,
        // `string_preimage_addrs`, pacing) are moved into entry 0 before the
        // grant is refused.
        {
            let mut collector = self
                .collector
                .try_borrow_mut()
                .map_err(|_| RendezvousError::Busy)?;
            let heap = collector
                .as_mut()
                .ok_or(RendezvousError::Publication)?
                .registration_heap_mut();
            if heap.has_unfinished_concurrent_mark()
                || heap.mark_in_progress
                || heap.sweep_in_progress
                || heap.generational.major_in_progress
                || !heap.gray_queue.is_empty()
                || heap.pending_obarray_scan.is_some()
                || heap.staged_mapped_cons_scan.is_some()
                || heap.staged_mapped_veclikes.is_some()
                || heap.cons_allocator.is_poisoned()
            {
                return Err(RendezvousError::Busy);
            }
        }
        let all_entries: Vec<_> = {
            let gate = self.registry().lock_for_keeper()?;
            gate.entries.iter().map(Arc::clone).collect()
        };
        let legacy_entry = all_entries
            .iter()
            .find(|entry| entry.key.owner == 0)
            .cloned()
            .ok_or(RendezvousError::Publication)?;
        let legacy = entry_state(&legacy_entry)?
            .image
            .take_for(legacy_entry.key.heap, legacy_entry.young)
            .map_err(|_| RendezvousError::Identity)?
            .ok_or(RendezvousError::Publication)?;
        let mut collector = match self.collector.try_borrow_mut() {
            Ok(guard) => guard,
            Err(_) => {
                reinstall_legacy_or_poison(self.registry(), &legacy_entry, legacy);
                return Err(RendezvousError::Busy);
            }
        };
        let Some(active_collector) = collector.as_mut() else {
            drop(collector);
            reinstall_legacy_or_poison(self.registry(), &legacy_entry, legacy);
            return Err(RendezvousError::Publication);
        };
        let heap = active_collector.registration_heap_mut();
        self.adopt_pending_owner_cons_blocks_stopped(heap);
        let young_shell_empty = heap
            .current_mutator_satb()
            .young
            .resident()
            .is_ok_and(|shell| shell.blocks().is_empty() && shell.pending_index().is_none());
        let restore_result = if young_shell_empty {
            // Fast path: resident young shell is empty, so
            // `merge_legacy_young_shell` will not run or move any peer entry
            // in `pending_mutators`. `restore_legacy_for_collection` still
            // folds any accrued scalar/barrier serial facts (or takes the
            // empty-destination `restore_legacy` path).
            //
            // SAFETY: world-stopped keeper holds `AllStopped` and exclusive
            // `&mut TaggedHeap` on the collector thread; `legacy` belongs to this era.
            unsafe { legacy.restore_legacy_for_collection(heap, |_moved_id| None) }
        } else {
            // Lock non-legacy peer entries in `gate.entries` order (matching
            // `ImageSession::take`) solely for narrow `young_mut_for` repair
            // when `merge_legacy_young_shell` swap-removes a peer in
            // `pending_mutators`. All peer locks are dropped before
            // `book.grant_at_stop_for_registration`, which re-acquires
            // `registry.gate` during owner-book binding.
            let mut peer_guards = Vec::with_capacity(all_entries.len().saturating_sub(1));
            let mut lock_error = None;
            for entry in &all_entries {
                if entry.key.owner == 0 {
                    continue;
                }
                match entry_state(entry) {
                    Ok(guard) => peer_guards.push((entry, guard)),
                    Err(err) => {
                        lock_error = Some(err);
                        break;
                    }
                }
            }
            if let Some(err) = lock_error {
                drop(peer_guards);
                reinstall_legacy_or_poison(self.registry(), &legacy_entry, legacy);
                return Err(err.into());
            }
            let peer_slice = &mut peer_guards[..];
            // SAFETY: world-stopped keeper holds `AllStopped` and exclusive
            // `&mut TaggedHeap` on the collector thread; `legacy` belongs to this era.
            let result = unsafe {
                legacy.restore_legacy_for_collection(heap, move |moved_id| {
                    peer_slice
                        .iter_mut()
                        .find(|(entry, _)| entry.young == moved_id)
                        .and_then(|(entry, state)| {
                            state
                                .image
                                .young_mut_for(entry.key.heap, entry.young)
                                .ok()
                                .flatten()
                        })
                })
            };
            drop(peer_guards);
            result
        };
        if let Err(failure) = restore_result {
            reinstall_legacy_or_poison(self.registry(), &legacy_entry, failure.image);
            return Err(RegistrationError::from(failure.error).into());
        }
        if heap.flush_pending_young_cons_bases().is_err() {
            self.registry().poison();
            return Err(RendezvousError::Publication);
        }
        let mut outcomes = Vec::with_capacity(requests.len());
        for &(key, interval) in requests {
            let mut book = super::super::OwnerEraReserve::for_registration(key);
            let outcome =
                match book.grant_at_stop_for_registration(stopped, heap, true, interval, key) {
                    Ok(_) => match book.into_closed() {
                        Ok(closed) => Ok(closed),
                        Err((err, mut active)) => {
                            let _ = active.return_unused_before_sweep(stopped, heap);
                            Err(err)
                        }
                    },
                    Err(err) => Err(err),
                };
            outcomes.push((key, outcome));
        }
        heap.close_alloc_regions();
        // SAFETY: world-stopped keeper holds exclusive `&mut TaggedHeap`
        // authority with closed allocation regions on this live era's heap.
        let refrozen = match unsafe { PublishedGcImage::from_legacy(heap) } {
            Ok(image) => image,
            Err(err) => {
                for (_, outcome) in outcomes {
                    if let Ok(closed) = outcome {
                        let mut active = closed.into_active();
                        let _ = active.return_unused_before_sweep(stopped, heap);
                    }
                }
                self.registry().poison();
                return Err(RegistrationError::from(err).into());
            }
        };
        let mut state = match legacy_entry.state.lock() {
            Ok(state) => state,
            Err(_) => {
                self.registry().poison();
                // Poison-only: era is permanently unusable, so retaining any
                // debug/test-support `TrackedRememberedSet` counts is benign.
                std::mem::forget(refrozen);
                for (_, outcome) in outcomes {
                    if let Ok(closed) = outcome {
                        let mut active = closed.into_active();
                        let _ = active.return_unused_before_sweep(stopped, heap);
                    }
                }
                return Err(RendezvousError::Poisoned);
            }
        };
        debug_assert!(state.image.is_none());
        // SAFETY: `refrozen` was just produced by `PublishedGcImage::from_legacy(heap)`
        // for `legacy_entry`'s `(heap, young)` identity during this stop.
        if let Err(failure) = unsafe {
            state
                .image
                .install(legacy_entry.key.heap, legacy_entry.young, refrozen)
        } {
            self.registry().poison();
            // Poison-only: era is permanently unusable, so retaining any
            // debug/test-support `TrackedRememberedSet` counts is benign.
            std::mem::forget(failure.image);
            drop(state);
            for (_, outcome) in outcomes {
                if let Ok(closed) = outcome {
                    let mut active = closed.into_active();
                    let _ = active.return_unused_before_sweep(stopped, heap);
                }
            }
            return Err(RegistrationError::from(failure.error).into());
        }
        Ok(outcomes)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn grant_closed_owner_cons_lease_for_test(
        &self,
        stopped: &AllStopped<'_>,
        key: MutatorKey,
    ) -> Result<(), CollectionError> {
        let outcomes = self.grant_owner_cons_reserves_stopped(
            stopped,
            &[(key, super::super::MeasuredInterval::zero())],
        )?;
        let (_, outcome) = outcomes
            .into_iter()
            .next()
            .ok_or(RendezvousError::Publication)?;
        let closed = outcome.map_err(|_| RendezvousError::Publication)?;
        std::mem::forget(closed);
        Ok(())
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn poison_cons_allocator_for_test(
        &self,
        stopped: &AllStopped<'_>,
    ) -> Result<(), CollectionError> {
        self.check_collection(stopped)?;
        let mut collector = self
            .collector
            .try_borrow_mut()
            .map_err(|_| RendezvousError::Busy)?;
        collector
            .as_mut()
            .ok_or(RendezvousError::Publication)?
            .registration_heap_mut()
            .cons_allocator
            .poison_storage_for_test();
        Ok(())
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn has_owner_cons_reserves_for_test(
        &self,
        stopped: &AllStopped<'_>,
    ) -> Result<bool, CollectionError> {
        let heap_held =
            self.with_stopped_heap_for_test(stopped, |heap| heap.has_owner_cons_reserves())?;
        Ok(heap_held || self.registry().era_cons_pool.has_pending())
    }

    /// Freeze `era_cons_pool` for this `AllStopped` boundary (idempotent if
    /// already frozen during the same stop) and adopt every pending stop-free
    /// `ConsBlock` and `OwnerConsLease` into `TaggedHeap` storage.
    #[cold]
    pub(super) fn adopt_pending_owner_cons_blocks_stopped(&self, heap: &mut TaggedHeap) {
        let batch = self.registry().era_cons_pool.begin_stop_adoption();
        if !batch.is_empty() {
            heap.adopt_stop_free_cons_blocks(batch.blocks, batch.leases);
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn shutdown_admission_stopped_for_test(
        &self,
        stopped: &AllStopped<'_>,
    ) -> Result<Result<(), MarkFinishError>, RendezvousError> {
        self.check_collection(stopped)?;
        let mut collector = self
            .collector
            .try_borrow_mut()
            .map_err(|_| RendezvousError::Busy)?;
        Ok(collector
            .as_mut()
            .ok_or(RendezvousError::Publication)?
            .registration_heap_mut()
            .shutdown_admission())
    }

    /// Whether the stopped era's aggregate allocation debt has reached the
    /// heap's GC threshold (`bytes_since_gc >= gc_threshold`).
    ///
    /// Reads the stopped census through `AllStopped::summaries` (F1
    /// `lock_for_keeper`, never transient gate `Busy`), drops that gate guard
    /// before borrowing `self.collector`, and adds both the keeper heap's own
    /// `bytes_since_gc()` (serial-turn allocation debt) and
    /// `heap.pending_owner_cons_pacing_bytes()` (un-folded detached owner-cons
    /// debt, `O(active_leases)` walk read only at this collect decision, never
    /// per allocation; folded exactly once on lease return). Does not call
    /// `stopped.trace`, so the caller can follow a `true` result with
    /// `collect_requested` on the same `AllStopped`.
    #[cold]
    pub(super) fn should_collect_stopped(
        &self,
        stopped: &mut AllStopped<'_>,
    ) -> Result<bool, RendezvousError> {
        self.check_collection(stopped)?;
        let published_bytes = {
            let summaries = stopped.summaries()?;
            summaries.census()?.bytes_since_gc
        };
        let mut collector = self
            .collector
            .try_borrow_mut()
            .map_err(|_| RendezvousError::Busy)?;
        let heap = collector
            .as_mut()
            .ok_or(RendezvousError::Publication)?
            .registration_heap_mut();
        self.adopt_pending_owner_cons_blocks_stopped(heap);
        let bytes_since_gc = published_bytes
            .saturating_add(heap.bytes_since_gc())
            .saturating_add(heap.pending_owner_cons_pacing_bytes());
        let should_collect = bytes_since_gc >= heap.gc_threshold();
        if !should_collect {
            // If stop-free pacing budget was exhausted early because peers
            // still held uncarved cells in live leases, restore the remaining
            // handed-out headroom so peers keep refilling stop-free until
            // actual allocation debt reaches `gc_threshold`.
            let remaining = heap.gc_threshold().saturating_sub(bytes_since_gc);
            self.registry()
                .era_cons_pool
                .refresh_budget_while_frozen(remaining);
        }
        Ok(should_collect)
    }

    /// Stop-session entry for a main-thread GC request.
    ///
    /// The caller is expected to collect, or to return the book, before
    /// `resume_cons_storage` while a lease is live. This function does not
    /// check that order. Resume reports `RegistrationError::OwnerReserveHeld`
    /// until a collection or an explicit return. That error is not `Busy`.
    ///
    /// `gc_safe_point` does not call this. It collects the serial `Context`
    /// heap through `begin_stw_collection` and has no `AllStopped`. Production
    /// owner-cons grants enter only through `grant_owner_cons_reserves_stopped`
    /// while a parallel era is open; an active era excludes direct serial
    /// `gc_safe_point` collection until the era finishes and returns all leases.
    ///
    /// The body enters the stop session, which adopts any pending stop-free
    /// pool blocks/leases and returns every leased book before any collector
    /// entry. A direct `TaggedHeap::collect` still hits the
    /// `has_owner_cons_reserves()` backstop, including while an owner run or
    /// unadopted stop-free lease is open.
    #[cold]
    pub(super) fn collect_requested(
        &self,
        stopped: &mut AllStopped<'_>,
        roots: impl FnOnce(
            &K,
            &mut AllStopped<'_>,
            &mut Vec<TaggedValue>,
        )
            -> Result<Vec<*mut *mut crate::tagged::header::MarkerObj>, RendezvousError>,
    ) -> Result<CollectionReport, CollectionError> {
        // The lease return stays inside `collect_stopped_kind`, before the
        // registry gate. This request does not walk the table itself.
        self.collect_stopped(stopped, roots)
    }

    #[cold]
    pub(super) fn collect_stopped(
        &self,
        stopped: &mut AllStopped<'_>,
        roots: impl FnOnce(
            &K,
            &mut AllStopped<'_>,
            &mut Vec<TaggedValue>,
        )
            -> Result<Vec<*mut *mut crate::tagged::header::MarkerObj>, RendezvousError>,
    ) -> Result<CollectionReport, CollectionError> {
        self.collect_stopped_kind(stopped, GenerationCycle::Major, roots)
    }

    /// A genuine all-owner minor, with the same checked current root census,
    /// image transfer, eager promotion/sweep and response restoration as full.
    /// GEN0 refusal happens before entering the terminal trace callback.
    #[cold]
    pub(super) fn collect_stopped_minor(
        &self,
        stopped: &mut AllStopped<'_>,
        roots: impl FnOnce(
            &K,
            &mut AllStopped<'_>,
            &mut Vec<TaggedValue>,
        )
            -> Result<Vec<*mut *mut crate::tagged::header::MarkerObj>, RendezvousError>,
    ) -> Result<CollectionReport, MinorCollectionError> {
        self.check_collection(stopped)?;
        if stopped.is_traced() {
            return Err(RendezvousError::Publication.into());
        }
        {
            let mut slot = self
                .collector
                .try_borrow_mut()
                .map_err(|_| RendezvousError::Busy)?;
            let heap = slot
                .as_mut()
                .ok_or(RendezvousError::Publication)?
                .registration_heap_mut();
            match heap.check_minor_admission() {
                Ok(()) => {}
                Err(MinorCollectionAdmissionError::CollectorBusy) => {
                    return Err(RendezvousError::Busy.into());
                }
            }
        }
        self.collect_stopped_kind(stopped, GenerationCycle::Minor, roots)
            .map_err(MinorCollectionError::Collection)
    }

    #[cold]
    fn collect_stopped_kind(
        &self,
        stopped: &mut AllStopped<'_>,
        kind: GenerationCycle,
        collect_world: impl FnOnce(
            &K,
            &mut AllStopped<'_>,
            &mut Vec<TaggedValue>,
        ) -> Result<
            Vec<*mut *mut crate::tagged::header::MarkerObj>,
            RendezvousError,
        >,
    ) -> Result<CollectionReport, CollectionError> {
        self.check_collection(stopped)?;
        // Refuse an already-traced stop before returning owner-cons leases,
        // draining retired queues, finishing root readers, or running the
        // World-root walk (lead #13986 N3).
        if stopped.is_traced() {
            return Err(RendezvousError::Publication);
        }
        // Return every leased book before root readers, World callbacks, or
        // image transfer. A poisoned allocator or a mid-return unwind leaves
        // `has_owner_cons_reserves()` permanently true (both report
        // `Publication`). An owner reaching a stop with an open detached run
        // (`any_owner_cons_lease_open_run()`) also reports `Publication`, but
        // leaves the lease table and block tails untouched so it is
        // recoverable once that owner closes its run. The retryable `Busy` is
        // only the collector lock miss above.
        {
            let mut collector = self
                .collector
                .try_borrow_mut()
                .map_err(|_| RendezvousError::Busy)?;
            let heap = collector
                .as_mut()
                .ok_or(RendezvousError::Publication)?
                .registration_heap_mut();
            self.adopt_pending_owner_cons_blocks_stopped(heap);
            heap.return_leased_owner_cons_reserves();
            if heap.has_owner_cons_reserves() {
                return Err(RendezvousError::Publication);
            }
            stopped.clear_all_owner_cons_books()?;
            self.registry().drain_retired_owner_cons_after_full_walk();
        }
        let registry = self.registry();
        let (keys, entries) = {
            let gate = registry.lock_for_keeper()?;
            (gate.rendezvous.frozen.clone(), gate.entries.clone())
        };
        // Refuse a retained/abandoned reader BEFORE any mark or image mutation.
        // Root-table locks never overlap the control gate or the collector job.
        super::rendezvous::readers_finished_waiting(&entries)?;
        let mut words = Vec::new();
        for key in &keys {
            stopped.with_root_reader(*key, |reader| {
                reader.append_words(&mut words);
                reader.finish()
            })??;
        }
        let mut roots = Vec::new();
        stopped.symbols()?.append_function_roots(&mut roots)?;
        stopped.symbols()?.append_name_roots(&mut roots)?;
        self.legacy_roots
            .as_ref()
            .ok_or(RendezvousError::Publication)?
            .append_words(&mut roots);
        let heads = collect_world(
            self.keeper.as_ref().ok_or(RendezvousError::Publication)?,
            stopped,
            &mut roots,
        )?;
        {
            let mut collector = self
                .collector
                .try_borrow_mut()
                .map_err(|_| RendezvousError::Busy)?;
            let heap = collector
                .as_mut()
                .ok_or(RendezvousError::Publication)?
                .registration_heap_mut();
            // Preserve the preflight-before-image-transfer boundary. This
            // short stop scope uses the same real guard as the full job below.
            if let Some(permit) = self.weak_sweep_permit() {
                permit.validate_stopped(
                    heap,
                    stopped,
                    self.registry.as_ref().expect("live era registry"),
                )?;
            }
            collector_tables::with_stopped_tables(heap, stopped, |heap| {
                supported_at(heap, SupportedPhase::Stopped)
            })??;
            facade_mark::CollectorQuiescence::check(heap).map_err(|_| RendezvousError::Busy)?;
            crate::tagged::transport::collect_shared_root_gc_roots(heap, &mut roots);
        }
        let root_count = roots.len() + words.len();
        #[cfg(any(test, feature = "test-support"))]
        super::a8_probes::mark(super::a8_probes::ROOT_CENSUS_DONE, stopped.epoch().get(), 0);
        let traced = stopped.trace(|guard, proof| {
            let mut slot = self
                .collector
                .try_borrow_mut()
                .map_err(|_| RendezvousError::Busy)?;
            let collector = slot.as_mut().ok_or(RendezvousError::Publication)?;
            // Validate stop authority while every publication is still in its
            // registry entry. ImageSession::take temporarily removes those
            // images, so a fresh verify_stopped after that transfer must fail.
            // Retain this actual guard through the job and image restoration.
            collector_tables::with_stopped_tables_for_trace(
                collector.registration_heap_mut(),
                guard,
                |heap| {
                    let job = StoppedCollectorJob::new(heap, proof, guard, registry, kind)?;
                    let mut images = ImageSession::take(registry, &entries, &keys)?;
                    let report =
                        job.run(&mut images, roots, words, heads, root_count, keys.len())?;
                    // Restore publications before releasing the table bridge.
                    images.restore()?;
                    Ok(report)
                },
            )?
        });
        #[cfg(any(test, feature = "test-support"))]
        super::a8_probes::mark(super::a8_probes::MARK_SWEEP_DONE, stopped.epoch().get(), 0);
        // E3.2: the stopped sweep deferred native finalizers; run them now,
        // after the heap loan and image restoration and before this call can
        // return to the owner/Baton side (owners are still stopped). This also
        // clears the deferral mode on the error paths.
        let drained = self.drain_stopped_native_batch();
        let report = traced?;
        drained?;
        // Refresh the stop-free pacing budget for the new GC cycle while the
        // pool stays frozen until `AllStopped::prepare_complete` wakes owners.
        {
            let mut collector = self
                .collector
                .try_borrow_mut()
                .map_err(|_| RendezvousError::Busy)?;
            let heap = collector
                .as_mut()
                .ok_or(RendezvousError::Publication)?
                .registration_heap_mut();
            let refreshed = super::super::era_cons_pool::compute_stop_free_budget_bytes(heap);
            self.registry()
                .era_cons_pool
                .refresh_budget_while_frozen(refreshed);
        }
        Ok(report)
    }

    /// Drain the batch a stopped job detached, on the caller's thread, once
    /// the stopped heap loan has ended. The batch's mode is cleared by the
    /// drain, so a later serial collection reclaims native payloads inline.
    #[cold]
    fn drain_stopped_native_batch(&self) -> Result<usize, RendezvousError> {
        let mut collector = self
            .collector
            .try_borrow_mut()
            .map_err(|_| RendezvousError::Busy)?;
        let heap = collector
            .as_mut()
            .ok_or(RendezvousError::Publication)?
            .registration_heap_mut();
        Ok(heap.drain_pending_native_destroys())
    }
}

/// Reinstall the frozen legacy image into `legacy_entry`, never silently
/// dropping it on lock contention/poison or `install` refusal.
///
/// Called only after all peer entry guards have been dropped (so no other
/// entry mutex or `registry.gate` is held). On mutex poison or install
/// failure, poisons `registry` and forgets the image so frozen remset /
/// young-log data is never dropped while the era remains usable.
#[cold]
fn reinstall_legacy_or_poison(
    registry: &Registry,
    legacy_entry: &MutatorEntry,
    image: PublishedGcImage,
) {
    let mut state = match legacy_entry.state.lock() {
        Ok(guard) => guard,
        Err(_) => {
            registry.poison();
            // Poison-only: retaining `TrackedRememberedSet` counts is benign.
            std::mem::forget(image);
            return;
        }
    };
    // SAFETY: returning the frozen legacy image belonging to `legacy_entry`'s
    // `(heap, young)` identity during this stop.
    if let Err(reinstall) = unsafe {
        state
            .image
            .install(legacy_entry.key.heap, legacy_entry.young, image)
    } {
        registry.poison();
        // Poison-only: retaining `TrackedRememberedSet` counts is benign.
        std::mem::forget(reinstall.image);
    }
}

/// RAII guard clearing `TaggedHeap::stopped_telemetry_overlay` unconditionally
/// on exit (including early `?` or unwind) before `ImageSession::restore`.
#[cfg(feature = "gc-memory-telemetry")]
struct StoppedTelemetryGuard<'h>(&'h mut TaggedHeap);

#[cfg(feature = "gc-memory-telemetry")]
impl Drop for StoppedTelemetryGuard<'_> {
    fn drop(&mut self) {
        self.0.stopped_telemetry_overlay = None;
    }
}

/// The unique stopped heap reborrow and its nonforgeable epoch authority.
/// No Deref, raw designator, Send/Sync, cloning, or escaping callback exists.
struct StoppedCollectorJob<'heap, 'stop, 'era> {
    heap: &'heap mut TaggedHeap,
    _proof: &'stop scan_contract::ParallelStoppedMutatorsProof<'stop>,
    _stopped: &'stop AllStopped<'era>,
    epoch: u64,
    kind: GenerationCycle,
}
impl<'heap, 'stop, 'era> StoppedCollectorJob<'heap, 'stop, 'era> {
    fn new(
        heap: &'heap mut TaggedHeap,
        proof: &'stop scan_contract::ParallelStoppedMutatorsProof<'stop>,
        stopped: &'stop AllStopped<'era>,
        registry: &Registry,
        kind: GenerationCycle,
    ) -> Result<Self, CollectionError> {
        if !stopped.matches_registry(registry) || heap.heap_identity() != registry.heap {
            return Err(RendezvousError::Identity);
        }
        if registry.keeper_thread != std::thread::current().id() {
            return Err(RegistrationError::WrongThread.into());
        }
        Ok(Self {
            heap,
            _proof: proof,
            _stopped: stopped,
            epoch: stopped.epoch().get(),
            kind,
        })
    }
    fn run(
        self,
        images: &mut ImageSession<'_>,
        roots: Vec<TaggedValue>,
        words: Vec<usize>,
        heads: Vec<*mut *mut MarkerObj>,
        root_count: usize,
        frozen_owners: usize,
    ) -> Result<CollectionReport, CollectionError> {
        let epoch = self.epoch;
        let heap = self.heap;
        images.work = images
            .images
            .iter_mut()
            .map(|(_, image)| {
                image
                    .as_mut()
                    .expect("exported image")
                    .take_collection_work()
            })
            .collect();
        // Recover the serial owner's original young payload before any
        // legacy collector method asks its inline registry to resolve it,
        // folding any live serial-turn GC facts accrued directly on `heap`.
        let legacy = images.images[0].1.take().expect("frozen serial image");
        let peers = &mut images.images[1..];
        // SAFETY: world-stopped collection holds `AllStopped` and exclusive
        // `&mut TaggedHeap` before sweep; `legacy` belongs to this live era.
        if let Err(failure) = unsafe {
            legacy.restore_legacy_for_collection(heap, move |moved_id| {
                peers
                    .iter_mut()
                    .find(|(entry, _)| entry.young == moved_id)
                    .and_then(|(_, image)| image.as_mut())
                    .map(PublishedGcImage::young_mut)
            })
        } {
            images.images[0].1 = Some(failure.image);
            return Err(RegistrationError::from(failure.error).into());
        }
        if heap.flush_pending_young_cons_bases().is_err() {
            return Err(RendezvousError::Publication);
        }
        let history = CollectionHistory::save(heap);
        for (_, image) in &images.images[1..] {
            image
                .as_ref()
                .expect("published peer")
                .add_collection_scalars(heap);
        }
        let captured = capture_young(heap, images, self.kind)?;
        for item in &images.work {
            heap.mapped_remembered.extend(item.mapped.iter().copied());
        }
        let bytes_before = heap.live_bytes();
        let started = std::time::Instant::now();
        // B14c: under `gc-memory-telemetry`, install a RAII-scoped overlay of
        // peer `PublishedGcImage` (`images[1..]`) and drained `CollectionWork`
        // (`work[0..]`) buffer capacities so every stopped `observe()` call
        // emits a complete all-owner inventory, and clear unconditionally on
        // drop (including early `?` or unwind) before `images.restore()`.
        let frozen_root_words = {
            #[cfg(feature = "gc-memory-telemetry")]
            let mut telemetry_guard = {
                heap.stopped_telemetry_overlay = Some(images.telemetry_buffers());
                StoppedTelemetryGuard(heap)
            };
            #[cfg(feature = "gc-memory-telemetry")]
            let heap: &mut TaggedHeap = telemetry_guard.0;
            // Safe mint: the authority is the borrowed `ParallelStoppedMutatorsProof`
            // (from `AllStopped`, held by `AllStopped::trace` across this job); the
            // constructor checks its identity against `heap` and refuses an
            // unfinished concurrent mark. `collect_stopped_kind` already refused a
            // busy heap through `CollectorQuiescence::check`.
            super::super::StoppedWorldProof::with_all_stopped(
                heap,
                self._proof,
                |heap, stopped_proof| {
                    match captured {
                        // SAFETY: the stopped job holds the heap loan; no marker is
                        // running (admission refused a busy heap, the mint checked).
                        YoungCapture::Major => unsafe { heap.begin_stw_collection(stopped_proof) },
                        YoungCapture::Minor(capture) => heap
                            .begin_parallel_minor_collection(stopped_proof, capture, self._proof)
                            .map_err(minor_admission)?,
                    }
                    // SAFETY: the matching Baton produced stable frozen World slots;
                    // all buffer/owner borrows ended before the complete stopped job.
                    unsafe {
                        heap.set_marker_chain_head_slots(heads);
                    }
                    for root in roots {
                        heap.seed_root(root);
                    }
                    // Count at the seed site: this is the number of frozen owner root
                    // words the collector actually seeds, not merely the number it read.
                    let mut frozen_root_words = 0usize;
                    for word in words {
                        heap.seed_root(unsafe {
                            /* SAFETY: value-internal construction from a real Value */
                            TaggedValue::from_bits(word)
                        });
                        frozen_root_words += 1;
                    }
                    for item in &mut images.work {
                        heap.trace_collection_work_world_stopped(stopped_proof, item);
                        #[cfg(any(test, feature = "test-support", debug_assertions))]
                        item.clear_tracked_remset();
                    }
                    // Refresh overlay after tracing `images.work` so FinalMark and
                    // SweepComplete reflect exact post-trace work/peer capacities.
                    #[cfg(feature = "gc-memory-telemetry")]
                    {
                        heap.stopped_telemetry_overlay = Some(images.telemetry_buffers());
                    }
                    // E3.2: the stopped job must not run a native finalizer or SQLite
                    // teardown while it holds the stopped heap loan. The sweep detaches
                    // such payloads into the heap's pending-native batch; the stopped
                    // completion drains it after the loan and before owners resume (the
                    // evaluator's completed-cycle block is the serial backstop).
                    heap.begin_native_deferral();
                    match self.kind {
                        GenerationCycle::Major => {
                            // This scoped keeper job never sends/clones a live heap borrow.
                            // Existing worker MarkAll remains exclusively on its serial path.
                            let mark_started = std::time::Instant::now();
                            heap.mark_all();
                            // E3 slice 1: the same post-mark adapters the serial stop and
                            // incremental termination run. Ephemeron fixpoint, F, fixpoint,
                            // W, then the three explicit reclaims, all before the sweep.
                            // The test `WeakSweepPermit` no longer gates this call, because
                            // admission already accepted the registries this job must
                            // finish. `finish_stopped_mark_adapters` is the one production
                            // order (see the architecture guard).
                            let _ = heap.finish_stopped_mark_adapters();
                            // The weak fixpoint consumes every table it registered; the
                            // serial stop relies on the same post-condition. A leftover
                            // list would mean the sweep never reached fixpoint.
                            debug_assert!(
                                heap.weak_hash_tables.is_empty(),
                                "the stopped weak sweep must consume every registered weak table"
                            );
                            heap.finalize_collection(
                                stopped_proof,
                                mark_started.elapsed().as_micros() as u64,
                                bytes_before,
                                started,
                            );
                        }
                        GenerationCycle::Minor => {
                            // SAFETY: this stopped job owns the minor cycle it just began.
                            unsafe {
                                heap.complete_minor_collection(stopped_proof);
                                heap.finish_incremental_sweep_now(stopped_proof);
                            }
                        }
                    }
                    Ok::<usize, RendezvousError>(frozen_root_words)
                },
            )?
        };
        facade_mark::CollectorQuiescence::check(heap).map_err(|_| RendezvousError::Publication)?;
        let allocated_count = heap.current_mutator_gc().allocated_count;
        let memory_use_counts = heap.memory_use_counts_snapshot();
        let total_allocated_bytes = heap.total_allocated_bytes();
        history.restore(heap);
        let response_pacing = ResponsePacing::Reset;
        // SAFETY: world-stopped collection just finished on `heap` with
        // exclusive `&mut TaggedHeap` authority and closed regions.
        images.images[0].1 =
            Some(unsafe { PublishedGcImage::from_legacy(heap) }.map_err(RegistrationError::from)?);
        for (_, image) in &mut images.images[1..] {
            image
                .as_mut()
                .expect("published peer")
                .finish_collection_response(response_pacing);
        }
        let image_words: usize = images
            .work
            .iter()
            .map(|work| {
                work.roots.len()
                    + work.remembered.len()
                    + work.cons_writes.len()
                    + work.mapped.len()
                    + work.written_owners.len()
            })
            .sum();
        let report = CollectionReport {
            epoch,
            major: match self.kind {
                GenerationCycle::Major => true,
                GenerationCycle::Minor => false,
            },
            roots: root_count + image_words,
            frozen_owners,
            frozen_root_words,
            cycle: heap.gc_collections(),
            live_bytes: heap.live_bytes(),
            allocated_count,
            memory_use_counts,
            total_allocated_bytes,
        };
        Ok(report)
    }
}
static_assertions::assert_not_impl_any!(StoppedCollectorJob<'static, 'static, 'static>: Send, Sync, Clone, Copy);

struct ImageSession<'a> {
    registry: &'a Registry,
    images: Vec<(Arc<MutatorEntry>, Option<PublishedGcImage>)>,
    work: Vec<CollectionWork>,
    restored: bool,
}
impl<'a> ImageSession<'a> {
    /// Collect complete peer-owner (`images[1..]`) and drained cycle-work
    /// (`work[0..]`) private buffer inventories for B14c stopped telemetry.
    #[cfg(feature = "gc-memory-telemetry")]
    fn telemetry_buffers(&self) -> Vec<super::super::memory_inventory::BufferInventory> {
        let mut out = Vec::new();
        for (_, image) in &self.images[1..] {
            if let Some(image) = image.as_ref() {
                image.append_peer_telemetry_buffers(&mut out);
            }
        }
        for work in &self.work {
            work.append_telemetry_buffers(&mut out);
        }
        out
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn hold_for_test(
        registry: &'a Registry,
        stopped: &AllStopped<'_>,
        run: impl FnOnce(),
    ) -> Result<(), CollectionError> {
        let (entries, frozen) = {
            let gate = registry.lock_blocking()?;
            let _ = stopped.epoch();
            (gate.entries.clone(), gate.rendezvous.frozen.clone())
        };
        let mut session = Self::take(registry, &entries, &frozen)?;
        run();
        session.restore()
    }

    fn take(
        registry: &'a Registry,
        entries: &[Arc<MutatorEntry>],
        frozen: &[MutatorKey],
    ) -> Result<Self, CollectionError> {
        let gate = registry.lock_blocking()?;
        let selected: Vec<_> = entries
            .iter()
            .filter(|entry| entry.key.owner == 0 || frozen.contains(&entry.key))
            .cloned()
            .collect();
        let mut guards = Vec::new();
        for entry in &selected {
            let state = entry_state(entry)?;
            if entry.key.heap != registry.heap {
                return Err(RendezvousError::Identity);
            }
            match state.image.as_ref_for(registry.heap, entry.young) {
                Ok(Some(_)) => {}
                Ok(None) => return Err(RendezvousError::Publication),
                Err(_) => return Err(RendezvousError::Identity),
            }
            guards.push(state);
        }
        let mut images = Vec::with_capacity(selected.len());
        for (entry, state) in selected.iter().zip(&mut guards) {
            let image = state
                .image
                .take_for(registry.heap, entry.young)
                .map_err(|_| RendezvousError::Identity)?;
            images.push((Arc::clone(entry), image));
        }
        drop(guards);
        drop(gate);
        Ok(Self {
            registry,
            images,
            work: Vec::new(),
            restored: false,
        })
    }
    fn restore(&mut self) -> Result<(), CollectionError> {
        // The complete collector job owns no control, entry, allocator or
        // root-table lock here. Public requesters may briefly hold the gate;
        // that ordinary contention cannot invalidate a completed collection.
        let _gate = self.registry.lock_blocking()?;
        let entries: Vec<_> = self
            .images
            .iter()
            .map(|(entry, _)| Arc::clone(entry))
            .collect();
        let mut guards = Vec::new();
        for (entry, (_, image)) in entries.iter().zip(&self.images) {
            let state = entry_state(entry)?;
            if state.image.is_some() || image.is_none() {
                return Err(RendezvousError::Publication);
            }
            guards.push(state);
        }
        for (state, (entry, image)) in guards.iter_mut().zip(&mut self.images) {
            let taken = image.take().expect("image preflighted above");
            // SAFETY: `ImageSession::take` extracted this image from `entry` in
            // this same world-stopped collection epoch for `(entry.key.heap, entry.young)`.
            if let Err(failure) = unsafe { state.image.install(entry.key.heap, entry.young, taken) }
            {
                *image = Some(failure.image);
                return Err(RegistrationError::from(failure.error).into());
            }
        }
        self.restored = true;
        Ok(())
    }
}
#[cfg(any(test, feature = "test-support"))]
pub(super) fn hold_collection_images_for_test(
    registry: &Registry,
    stopped: &AllStopped<'_>,
    run: impl FnOnce(),
) -> Result<(), CollectionError> {
    ImageSession::hold_for_test(registry, stopped, run)
}

impl Drop for ImageSession<'_> {
    fn drop(&mut self) {
        if !self.restored {
            self.registry.poison();
            // Poison-only: era is permanently unusable, so retaining any
            // debug/test-support `TrackedRememberedSet` counts inside these
            // forgotten images and work batches is benign.
            for (_, image) in &mut self.images {
                if let Some(image) = image.take() {
                    std::mem::forget(image);
                }
            }
            std::mem::forget(std::mem::take(&mut self.work));
        }
    }
}

struct YoungImages<'a> {
    heap: HeapIdentity,
    ids: Vec<YoungRegistrationId>,
    legacy: &'a mut YoungBlockLog,
    peers: &'a mut [(Arc<MutatorEntry>, Option<PublishedGcImage>)],
}
impl ParallelYoungLogs for YoungImages<'_> {
    fn heap_identity(&self) -> HeapIdentity {
        self.heap
    }
    fn registrations(&self) -> &[YoungRegistrationId] {
        &self.ids
    }
    fn resolve_mut(
        &mut self,
        id: YoungRegistrationId,
    ) -> Result<&mut YoungBlockLog, YoungRegistryError> {
        if id.heap_identity() != self.heap {
            return Err(YoungRegistryError::WrongHeap);
        }
        if self.legacy.id() == id {
            return Ok(self.legacy);
        }
        self.peers
            .iter_mut()
            .find(|(entry, _)| entry.young == id)
            .and_then(|(_, image)| image.as_mut())
            .map(|image| image.young_mut())
            .ok_or(YoungRegistryError::UnknownRegistration)
    }
}

fn capture_young(
    heap: &mut TaggedHeap,
    images: &mut ImageSession<'_>,
    kind: GenerationCycle,
) -> Result<YoungCapture, CollectionError> {
    let ids = images.images.iter().map(|(entry, _)| entry.young).collect();
    capture_young_with_peers(heap, ids, &mut images.images[1..], kind)
}

fn capture_young_with_peers(
    heap: &mut TaggedHeap,
    ids: Vec<YoungRegistrationId>,
    peers: &mut [(Arc<MutatorEntry>, Option<PublishedGcImage>)],
    kind: GenerationCycle,
) -> Result<YoungCapture, CollectionError> {
    let identity = heap.heap_identity();
    let heap = &mut *heap;
    // SAFETY: AllStopped and the unique collector RefCell loan exclude every
    // allocator/worker access; the split covers disjoint fields only.
    let mut stopped = unsafe { heap.cons_allocator.stopped_world() };
    let legacy = heap._satb_layout_reserve.current_young_log_mut()?;
    let mut logs = YoungImages {
        heap: identity,
        ids,
        legacy,
        peers,
    };
    match kind {
        GenerationCycle::Major => {
            stopped.capture_parallel_major(&mut logs)?;
            Ok(YoungCapture::Major)
        }
        GenerationCycle::Minor => Ok(YoungCapture::Minor(
            stopped.capture_parallel_minor(&mut logs)?,
        )),
    }
}

impl TaggedHeap {
    /// Trace one stopped collector job's queued work. Runs inside the job's
    /// `StoppedWorldProof::with_all_stopped` closure, before its sweep.
    fn trace_collection_work_world_stopped(
        &mut self,
        stopped: &super::super::StoppedWorldProof<'_>,
        work: &CollectionWork,
    ) {
        for word in work
            .roots
            .iter()
            .chain(&work.remembered)
            .chain(&work.cons_writes)
        {
            // SAFETY: world-stopped collector holds `&mut TaggedHeap` before sweep;
            // all queued owner words stay live for this cycle.
            self.seed_root(unsafe { word.value() });
        }
        for word in &work.remembered {
            // SAFETY: same world-stopped collector authority before sweep; the
            // pending remembered owner remains retained until this stopped cycle
            // consumes its claim.
            let owner = unsafe { word.value() };
            unsafe { self.clear_remembered_header_world_stopped(stopped, owner) };
        }
        for word in work.remembered.iter().chain(&work.cons_writes) {
            // SAFETY: same world-stopped collector authority before sweep.
            self.push_value_children_to_gray(unsafe { word.value() }, "parallel-written-owner");
        }
        for &bits in work.mapped.iter().chain(&work.written_owners) {
            self.push_value_children_to_gray(
                unsafe {
                    /* SAFETY: value-internal construction from a real Value */
                    TaggedValue::from_bits(bits)
                },
                "parallel-owner-children",
            );
        }
        for &id in &work.symbols {
            self.mark_symbol(id);
        }
        for &address in &work.black_headers {
            let header = address as *mut GcHeader;
            // SAFETY: the typed birth log retains initialized owned storage until
            // this complete stopped mark/sweep. Never decode an address as a word.
            let owner = unsafe {
                match (*header).kind {
                    HeapObjectKind::String => TaggedValue::from_string_ptr(header.cast()),
                    HeapObjectKind::Float => TaggedValue::from_float_ptr(header.cast()),
                    HeapObjectKind::VecLike => TaggedValue::from_veclike_ptr(header.cast()),
                }
            };
            self.seed_root(owner);
        }
        for region in &work.black_regions {
            for owner in region.cons_owners() {
                self.seed_root(owner);
            }
            for header in region.float_headers() {
                // SAFETY: the closed descriptor covers initialized float slots.
                self.seed_root(unsafe { TaggedValue::from_float_ptr(header.cast()) });
            }
        }
    }
}

#[cfg(test)]
mod post_swap_tests {
    use super::*;
    use crate::tagged::gc::mutator_registration::entry_image::EntryImageSlot;
    use crate::tagged::gc::mutator_registration::image::OwnerGcState;
    use std::num::NonZeroU64;
    use std::sync::atomic::{AtomicBool, AtomicU64};

    fn synthetic_entry(
        heap: HeapIdentity,
        young: YoungRegistrationId,
        owner: u64,
    ) -> Arc<MutatorEntry> {
        let key = MutatorKey {
            heap,
            world: heap,
            owner,
            registration: NonZeroU64::new(owner + 1).expect("nonzero"),
            generation: NonZeroU64::new(owner + 1).expect("nonzero"),
        };
        Arc::new(MutatorEntry {
            key,
            young,
            cancelled_start: AtomicBool::new(false),
            admission: AtomicU64::new(AdmissionWord::OUT),
            poll_word: PollWordLine::new(),
            keeper_held: AtomicBool::new(false),
            active_cons_book_id: AtomicU64::new(0),
            state: Mutex::new(EntryState {
                phase: EntryPhase::Published,
                owner_thread: Some(std::thread::current().id()),
                publication_generation: 1,
                epoch: 1,
                image: EntryImageSlot::empty(),
                run_loan: false,
                worker_loan: false,
                readers: 0,
                rendezvous: super::super::rendezvous::control::OwnerState::new(
                    super::super::rendezvous::Mode::Stopped,
                ),
                roots: None,
                retained_roots: Vec::new(),
            }),
        })
    }

    #[test]
    fn capture_young_rejects_mismatched_young_log_id() {
        let mut heap_a = TaggedHeap::new();
        let heap_b = TaggedHeap::new();
        let id_a = heap_a.heap_identity();
        let id_b = heap_b.heap_identity();
        let legacy_a = heap_a
            ._satb_layout_reserve
            .current_young_log_mut()
            .expect("legacy log")
            .id();
        let peer_young_a = YoungRegistrationId::issue_parallel(id_a).unwrap();
        let other_young_a = YoungRegistrationId::issue_parallel(id_a).unwrap();
        let foreign_young_b = YoungRegistrationId::issue_parallel(id_b).unwrap();

        let entry_a = synthetic_entry(id_a, peer_young_a, 1);

        // 1. Cross-heap image placed under `entry_a` (wrong heap & wrong log ID).
        let mut foreign_owner = OwnerGcState::new(
            id_b,
            foreign_young_b,
            0,
            heap_b._satb_layout_reserve.parallel_remembered_tracker(),
        )
        .unwrap();
        // SAFETY: fresh empty owner in unit test.
        let foreign_image = unsafe { foreign_owner.publish() }.unwrap();
        let mut peers = vec![(Arc::clone(&entry_a), Some(foreign_image))];
        let err = capture_young_with_peers(
            &mut heap_a,
            vec![legacy_a, peer_young_a],
            &mut peers,
            GenerationCycle::Major,
        )
        .err()
        .expect("capture_young must reject cross-heap young log ID");
        assert_eq!(err, RendezvousError::Loan);

        // 2. Same-heap image from a different registration placed under `entry_a`.
        let mut other_owner = OwnerGcState::new(
            id_a,
            other_young_a,
            0,
            heap_a._satb_layout_reserve.parallel_remembered_tracker(),
        )
        .unwrap();
        // SAFETY: fresh empty owner in unit test.
        let other_image = unsafe { other_owner.publish() }.unwrap();
        let mut peers = vec![(Arc::clone(&entry_a), Some(other_image))];
        let err = capture_young_with_peers(
            &mut heap_a,
            vec![legacy_a, peer_young_a],
            &mut peers,
            GenerationCycle::Major,
        )
        .err()
        .expect("capture_young must reject same-heap mismatched young log ID");
        assert_eq!(err, RendezvousError::Loan);

        // 3. Matching registration ID succeeds on the same heap.
        let mut matching_owner = OwnerGcState::new(
            id_a,
            peer_young_a,
            0,
            heap_a._satb_layout_reserve.parallel_remembered_tracker(),
        )
        .unwrap();
        // SAFETY: fresh empty owner in unit test.
        let matching_image = unsafe { matching_owner.publish() }.unwrap();
        let mut peers = vec![(entry_a, Some(matching_image))];
        assert!(
            capture_young_with_peers(
                &mut heap_a,
                vec![legacy_a, peer_young_a],
                &mut peers,
                GenerationCycle::Major,
            )
            .is_ok()
        );
    }

    #[test]
    fn b14a_supported_at_classifies_transient_busy_vs_stopped_vs_structural_poisoned() {
        use crate::tagged::header::{HashTableObj, ImageResident};
        use crate::value::{HashTableTest, HashTableWeakness, LispHashTable};

        let mut heap = TaggedHeap::new();
        let table = heap.alloc_hash_table(LispHashTable::new_with_options(
            HashTableTest::Eq,
            4,
            Some(HashTableWeakness::Key),
            1.5,
            0.8125,
        ));
        let ptr = table
            .as_veclike_ptr()
            .unwrap()
            .cast::<HashTableObj>()
            .cast_mut();

        assert_eq!(supported_at(&heap, SupportedPhase::Admission), Ok(()));
        assert_eq!(supported_at(&heap, SupportedPhase::Stopped), Ok(()));

        // Transient test_depth / authority holds: Busy at Admission, non-retryable
        // Publication at Stopped (all mutators already stopped).
        // SAFETY: sole owner of `heap` and rooted `ptr` in unit test.
        unsafe {
            (*ptr).test_depth.store(1, Ordering::Release);
            assert_eq!(
                supported_at(&heap, SupportedPhase::Admission),
                Err(RendezvousError::Busy)
            );
            assert_eq!(
                supported_at(&heap, SupportedPhase::Stopped),
                Err(RendezvousError::Publication)
            );
            (*ptr).test_depth.store(0, Ordering::Release);

            (*ptr).authority.store(1, Ordering::Release);
            assert_eq!(
                supported_at(&heap, SupportedPhase::Admission),
                Err(RendezvousError::Busy)
            );
            assert_eq!(
                supported_at(&heap, SupportedPhase::Stopped),
                Err(RendezvousError::Publication)
            );
            (*ptr).authority.store(0, Ordering::Release);

            // Structural invariant violation (unhydrated weak table) -> Poisoned.
            (*ptr).table.set_pending_dump_entries(Vec::new());
            assert_eq!(
                supported_at(&heap, SupportedPhase::Admission),
                Err(RendezvousError::Poisoned)
            );
            (*ptr).table.hydrate_pending();

            // Structural invariant violation (unregistered permanent weak table) -> Poisoned.
            let saved_gen = (*ptr).header.gc.generation;
            let saved_tenured = (*ptr).header.gc.tenured;
            (*ptr).header.gc.make_permanent(&ImageResident::for_test());
            assert_eq!(
                supported_at(&heap, SupportedPhase::Admission),
                Err(RendezvousError::Poisoned)
            );
            (*ptr).header.gc.generation = saved_gen;
            (*ptr).header.gc.tenured = saved_tenured;
        }
        assert_eq!(supported_at(&heap, SupportedPhase::Admission), Ok(()));
    }

    #[cfg(feature = "gc-memory-telemetry")]
    #[test]
    fn b14c_telemetry_overlay_includes_peer_and_work_buffers_and_clears_cleanly() {
        use crate::tagged::gc::memory_inventory;

        let mut heap = TaggedHeap::new();
        let id = heap.heap_identity();
        let peer_young = YoungRegistrationId::issue_parallel(id).unwrap();
        let mut peer_owner = OwnerGcState::new(
            id,
            peer_young,
            4,
            heap._satb_layout_reserve.parallel_remembered_tracker(),
        )
        .unwrap();
        peer_owner.push_immediate_root_slot_for_test(TaggedValue::fixnum(99));
        // SAFETY: unit test owns `peer_owner` with closed regions and immediate root.
        let mut peer_image = unsafe { peer_owner.publish() }.unwrap();
        let work = peer_image.take_collection_work();

        let mut overlay = Vec::new();
        peer_image.append_peer_telemetry_buffers(&mut overlay);
        work.append_telemetry_buffers(&mut overlay);
        heap.stopped_telemetry_overlay = Some(overlay);

        let inv_with_overlay = memory_inventory::snapshot(&heap, false);
        for required_name in [
            "parallel-owner-remset",
            "parallel-owner-mapped-remset",
            "parallel-owner-birth-headers",
            "parallel-owner-birth-regions",
            "parallel-owner-symbol-preimages",
            "parallel-owner-major-cons-writes",
            "parallel-owner-satb-snapshotted-owners",
            "parallel-owner-satb-string-preimages",
            "parallel-owner-roots",
            "parallel-owner-young-blocks",
            "stopped-work-roots",
            "stopped-work-remembered",
            "stopped-work-mapped",
            "stopped-work-birth-headers",
            "stopped-work-birth-regions",
            "stopped-work-symbol-preimages",
            "stopped-work-cons-writes",
            "stopped-work-written-owners",
        ] {
            assert!(
                inv_with_overlay
                    .buffers
                    .iter()
                    .any(|b| b.name == required_name),
                "B14c overlay missing buffer {required_name}"
            );
        }
        let work_roots = inv_with_overlay
            .buffers
            .iter()
            .find(|b| b.name == "stopped-work-roots")
            .unwrap();
        assert_eq!(work_roots.elements, 1);
        assert!(work_roots.capacity_bytes >= std::mem::size_of::<MarkWord>());

        heap.stopped_telemetry_overlay = None;
        let inv_cleared = memory_inventory::snapshot(&heap, false);
        assert!(
            inv_cleared.buffers.iter().all(|b| {
                !b.name.starts_with("parallel-owner-") && !b.name.starts_with("stopped-work-")
            }),
            "clearing overlay must leave zero stopped-only buffer entries"
        );
    }
}
