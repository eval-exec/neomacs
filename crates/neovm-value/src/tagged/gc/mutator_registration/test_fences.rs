//! Fence delegates that must be written inside the `crate::tagged::gc` module
//! tree because their signatures name crate-visible registry/resume types.
//!
//! The module is `pub(crate)`; `neovm_value::test_support::authority` is the
//! only public re-export path, so a compile-fail fixture that names an
//! original item keeps failing.
//! The module also carries two VIS re-exports (the catalog-waits observer fn
//! and its snapshot type); each public route site has a TEST-SUPPORT-VIS
//! `use` row, and no second fn definition exists.

use super::Mutator;
use super::rendezvous::{RendezvousError, ResumeGcImage};
use crate::tagged::gc::ProofEra;

/// FENCE: hand the sealed legacy-root census out of a proof era before its
/// explicit finish. The re-homed execution fixture re-admits the same World
/// through `ParallelHeapEra::admit_rooted_with`, which requires the ACTUAL
/// census (finishing setup does not authorize fabricating a new one). The
/// `EraCore` field stays private; the in-crate fixture is the only other
/// consumer, and it already uses this exact take.
pub fn take_legacy_roots_for_test<'heap, K: crate::tagged::gc::EraKeeper>(
    era: &mut ProofEra<'heap, K>,
) -> Option<crate::tagged::gc::FrozenLegacyRoots> {
    era.core.legacy_roots.take()
}

/// Deliberate registry poisoning for the re-homed root-slot panic-path test:
/// the test proves that an abandoned era is conservatively retained, so it
/// injects the same poisoned state the production Drop path publishes. The
/// original `Registry::poison` stays `pub(super)`.
#[allow(private_interfaces)]
pub fn poison_registry_for_test<'heap, K: crate::tagged::gc::EraKeeper>(era: &ProofEra<'heap, K>) {
    era.registry().poison();
}

/// REGWAIT-GAP fence: begin the retrying restore image for the re-homed
/// root-slot restore loop. The original stays
/// `pub(in crate::tagged::gc::mutator_registration)`; the caller cannot name
/// the returned image type, only drive it.
#[allow(private_interfaces)]
pub fn begin_restore_retry_for_test<'owner, 'era>(
    owner: &'owner mut Mutator<'era>,
    native: bool,
) -> Result<ResumeGcImage<'owner, 'era>, RendezvousError> {
    owner.begin_restore_retry(native)
}

/// Gate-contention fence: counts the times a gate acquisition found the gate
/// held and then waited for it (`with_stopped_gate`) or retried it (the
/// receipt read after a native publication). A fixture that holds the gate
/// releases it once this count moves, so the row proves the caller met the
/// held gate instead of racing past a timer.
#[cfg(any(test, feature = "test-support"))]
static GATE_CONTENTION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn note_gate_contention() {
    GATE_CONTENTION.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
}

#[cfg(any(test, feature = "test-support"))]
pub fn gate_contention_for_test() -> u64 {
    GATE_CONTENTION.load(std::sync::atomic::Ordering::Acquire)
}

#[cfg(any(test, feature = "test-support"))]
std::thread_local! {
    /// One-shot hook for the instant the keeper starts waiting out an owner's
    /// moment on an entry, outside the gate (the reader scans, and the root
    /// reader and image entry locks). A row uses it to have an owner hold its
    /// gate and entry exactly there.
    static OWNER_MOMENT_HOOK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

/// Install the hook on the keeper thread. The next owner-moment wait runs it
/// once, before its first attempt.
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn install_owner_moment_hook_for_test(hook: Box<dyn FnOnce()>) {
    OWNER_MOMENT_HOOK.with(|slot| *slot.borrow_mut() = Some(hook));
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn take_owner_moment_hook_for_test() -> Option<Box<dyn FnOnce()>> {
    OWNER_MOMENT_HOOK.with(|slot| slot.borrow_mut().take())
}

#[cfg(any(test, feature = "test-support"))]
std::thread_local! {
    /// One-shot hook fired in `EraCore::stop_by` immediately after publishing
    /// the stop request and before entering the wait loop, so a test can prove
    /// `stop_by` keeps the registry gate held continuously across request
    /// publication and wait entry (preventing a self-inflicted `Busy` refusal
    /// after `Phase::Stopping` and `POLL_STOP_REQUESTED` are already live).
    static STOP_AFTER_REQUEST_HOOK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn install_stop_after_request_hook_for_test(hook: Box<dyn FnOnce()>) {
    STOP_AFTER_REQUEST_HOOK.with(|slot| *slot.borrow_mut() = Some(hook));
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn take_stop_after_request_hook_for_test() -> Option<Box<dyn FnOnce()>> {
    STOP_AFTER_REQUEST_HOOK.with(|slot| slot.borrow_mut().take())
}

/// One-shot hook for the instant `prepare_restore` holds the registry gate,
/// before the condvar wait. The `Mutator` field stays cfg(test) inside this
/// crate so a test-support build does not put `dyn FnOnce` on `Mutator`.
/// The hook runs as a gate holder: if it blocks on the keeper, a keeper in
/// `with_stopped_gate` waits for it, so a row must not combine the two.
#[cfg(any(test, feature = "test-support"))]
std::thread_local! {
    static RESTORE_GATE_HOOK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

/// Install the hook on this thread. The next non-keeper `prepare_restore`
/// that waits out `Stopping` or `Tracing` runs it while the gate is held.
#[cfg(any(test, feature = "test-support"))]
pub fn install_restore_gate_hook_for_test(hook: Box<dyn FnOnce()>) {
    RESTORE_GATE_HOOK.with(|slot| {
        *slot.borrow_mut() = Some(hook);
    });
}

#[cfg(any(test, feature = "test-support"))]
pub fn take_restore_gate_hook_for_test() -> Option<Box<dyn FnOnce()>> {
    RESTORE_GATE_HOOK.with(|slot| slot.borrow_mut().take())
}

/// Name and public route for the peer-approved MEMQ-TAIL-SHAPES (5) copied
/// catalog-waits observer. `cons_storage` is a private module, so without this
/// re-export the A'-widened items have no cross-crate path. Same items and
/// rows as `tagged::gc::cons_storage::{catalog_waits_for_test,
/// CatalogWaitsSnapshot}` (VIS-VALUE rows); nothing is widened here.
///
/// The re-export is cfg-split because the A' widening only exists in the
/// test-support build: in value's own cfg(test) build both items are still
/// `pub(crate)`, and a `pub use` of them would be E0365. Both arms name the
/// same items, so there is exactly ONE definition of each (no second fn) —
/// peer 23:01Z condition (a) on the catalog route.
#[cfg(feature = "test-support")]
pub use super::super::cons_storage::{CatalogWaitsSnapshot, catalog_waits_for_test};
#[cfg(not(feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) use super::super::cons_storage::{CatalogWaitsSnapshot, catalog_waits_for_test};

/// Peer-signed 18:40Z shape (a): typed scoped seam over the owner-private
/// admission word. Exactly the two states the probe stores.
pub enum AdmissionProbeState {
    InSlice(u32),
    Out,
}

impl AdmissionProbeState {
    fn word(self) -> u64 {
        match self {
            Self::InSlice(epoch) => super::admission::AdmissionWord::in_slice(epoch as u64),
            Self::Out => super::admission::AdmissionWord::OUT,
        }
    }
}

/// Restore-on-drop guard for [`MutatorPermit::hold_admission_for_test`]:
/// stores the PRIOR (quiescent) word back, so the deliberately inconsistent
/// state cannot outlive the tested transition.
#[must_use = "the guard restores the permit's prior admission word on drop"]
pub struct AdmissionProbeGuard<'a> {
    entry: &'a std::sync::Arc<super::MutatorEntry>,
    prior: u64,
}

impl Drop for AdmissionProbeGuard<'_> {
    fn drop(&mut self) {
        self.entry
            .admission
            .store(self.prior, std::sync::atomic::Ordering::Release);
    }
}

impl super::MutatorPermit<'_> {
    /// CAS-install a probe state from the current quiescent OUT word and
    /// return the restore-on-drop guard.
    ///
    /// # Safety
    /// No collector or catalog transition other than the one under test may
    /// observe this permit while the guard lives.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) unsafe fn hold_admission_for_test(
        &self,
        state: AdmissionProbeState,
    ) -> AdmissionProbeGuard<'_> {
        let prior = self
            .entry
            .admission
            .compare_exchange(
                super::admission::AdmissionWord::OUT,
                state.word(),
                std::sync::atomic::Ordering::AcqRel,
                std::sync::atomic::Ordering::Acquire,
            )
            .expect("admission probe requires a quiescent OUT word");
        AdmissionProbeGuard {
            entry: &self.entry,
            prior,
        }
    }
}

// ---------------------------------------------------------------------------
// Peer-signed MEMQ-TAIL-SHAPES (b) + 21:25Z clarification (i): closure-scoped,
// non-swappable collector-table access for the re-homed keeper-table scope
// test. All writes go through the typed authority-word seam below; there is no
// raw word setter.

use super::AllStopped;
use super::SealedTableAccess;
use crate::tagged::gc::TaggedHeap;
use crate::tagged::value::TaggedValue;
use crate::value::LispHashTable;
use std::sync::atomic::{AtomicU64, Ordering};

/// Typed scoped seam states (peer 21:25Z (i)): exactly the words the
/// keeper-table test stores. `LeakedWriter` is the table_authority::WRITER
/// sentinel the test also stores; `Quiescent` restores the empty word.
pub enum AuthorityProbeState {
    LeakedReader { readers: u32 },
    LeakedWriter,
    Quiescent,
}

impl AuthorityProbeState {
    fn word(self) -> u64 {
        match self {
            Self::LeakedReader { readers } => readers as u64,
            Self::LeakedWriter => super::table_authority::WRITER,
            Self::Quiescent => 0,
        }
    }
}

/// Restore-on-drop guard for [`KeeperTableScope::hold_authority_word_for_test`]:
/// stores the PRIOR word back so the deliberately inconsistent state cannot
/// outlive the tested transition. Private fields; must_use.
#[must_use = "the guard restores the table authority word on drop"]
pub struct AuthorityProbeGuard<'a> {
    word: &'a AtomicU64,
    prior: u64,
}

impl Drop for AuthorityProbeGuard<'_> {
    fn drop(&mut self) {
        self.word.store(self.prior, Ordering::Release);
    }
}

/// Non-swappable borrow newtype over the stopped collector heap. Private
/// `&mut`; NO Deref/DerefMut. Forwards exactly the operations the keeper-table
/// test calls; `enter` records the table for the following operations so the
/// authority-word seam needs no lease argument (peer 21:25Z signature).
pub struct KeeperTableScope<'a, 'era> {
    heap: &'a mut TaggedHeap,
    stopped: &'a AllStopped<'era>,
    table: Option<TaggedValue>,
}

impl<'a, 'era> KeeperTableScope<'a, 'era> {
    /// Copied null check for the installed collector-tables slot.
    pub fn collector_tables_is_null(&self) -> bool {
        self.heap._satb_layout_reserve.collector_tables().is_null()
    }

    /// Validate and record the table the following operations act on.
    pub fn enter(&mut self, table: TaggedValue) -> Result<(), super::RegistrationError> {
        super::KeeperTableMut::enter(self.stopped, table).map(|lease| drop(lease))?;
        self.table = Some(table);
        Ok(())
    }

    /// Copied current authority word of the recorded table.
    ///
    /// `enter` already validated the object. A fresh keeper lease would CAS
    /// the word to WRITER and then report that bit, hiding both a quiescent
    /// word and a probe installed by [`Self::hold_authority_word_for_test`].
    pub fn authority_word(&self) -> u64 {
        let table = self.table.expect("enter a table before reading its word");
        let ptr = table
            .gc_veclike_ptr()
            .expect("rooted table")
            .cast::<crate::tagged::header::HashTableObj>();
        // SAFETY: `enter` validated this rooted hash table. The load does
        // not admit a lease, so a probe word stays observable.
        unsafe { (*ptr).authority.load(Ordering::Acquire) }
    }

    /// Inspect the recorded table through the installed collector-tables
    /// bridge. The callback cannot leak a payload reference.
    ///
    /// # Safety
    /// The table must be a live rooted hash table of this stopped heap and the
    /// stopped-tables installation (this scope) must remain live.
    pub unsafe fn inspect(&self, f: impl for<'table> FnOnce(&'table LispHashTable)) {
        let table = self.table.expect("enter a table before inspecting it");
        let ptr = table
            .gc_veclike_ptr()
            .expect("rooted table")
            .cast_mut()
            .cast();
        // SAFETY: caller contract; the scope keeps the installation live.
        unsafe { self.heap.collector_tables().inspect(ptr, f) }
    }

    /// Typed scoped authority-word seam (peer 21:25Z (i); &self receiver per
    /// peer 22:30Z): CAS-installs from the quiescent word and a restore-on-drop
    /// guard puts the prior word back. The guard borrows the scope immutably,
    /// so the caller may make &self reads (notably [`Self::inspect`]) while the
    /// probe word is installed; `enter` still needs &mut self and is excluded
    /// by the borrow for the guard's lifetime.
    ///
    /// # Safety
    /// No collector or reader other than the one under test observes the table
    /// while the guard lives.
    pub unsafe fn hold_authority_word_for_test(
        &self,
        state: AuthorityProbeState,
    ) -> AuthorityProbeGuard<'_> {
        let table = self.table.expect("enter a table before holding its word");
        let lease = super::KeeperTableMut::enter(self.stopped, table).expect("keeper lease");
        let word: *const AtomicU64 = lease.authority_word();
        // The lease's own WRITER would make the probe CAS fail. Drop it
        // first: `writer_exit` restores the quiescent word, then the CAS
        // installs the probe.
        drop(lease);
        // SAFETY: the rooted table of the stopped heap outlives the scope;
        // the returned guard is tied to &self, so only further &self reads on
        // this scope (not enter) can run while the probe word is installed.
        let word: &AtomicU64 = unsafe { &*word };
        let prior = word
            .compare_exchange(0, state.word(), Ordering::AcqRel, Ordering::Acquire)
            .expect("authority word must be quiescent");
        AuthorityProbeGuard { word, prior }
    }

    /// Typed nested-install probe (peer 22:30Z (ii)): while this scope's
    /// stopped-tables installation is live, attempt a second installation over
    /// the same heap. The refusal is returned as a copied result so the
    /// caller's assertion stays `matches!(.., Err(RendezvousError::Busy))`.
    /// No state changes on refusal.
    pub fn try_nested_install_for_test(&mut self) -> Result<(), super::RendezvousError> {
        super::super::collector_tables::with_stopped_tables(self.heap, self.stopped, |_| ())
    }
}

/// Peer-signed shape (b): closure-scoped stopped-tables installation. The
/// AllStopped must come from a real stop or an unsafe mint (the caller's
/// contract); the installation is cleared on return and on unwind.
///
/// # Safety
/// `stopped` must be a real stop of `era` (or an unsafe fence mint), the body
/// must not resume owners, and no other collector-table installation may be
/// live.
pub unsafe fn with_stopped_tables_for_test<'a, 'era, R, K: crate::tagged::gc::EraKeeper>(
    era: &'a ProofEra<'_, K>,
    stopped: &'a AllStopped<'era>,
    body: impl FnOnce(&mut KeeperTableScope<'_, 'era>) -> R,
) -> R {
    let mut slot = era.core.collector.try_borrow_mut().expect("live collector");
    let heap = slot
        .as_mut()
        .expect("live collector")
        .registration_heap_mut();
    assert!(
        heap._satb_layout_reserve.collector_tables().is_null(),
        "collector tables already installed"
    );
    let result = super::super::collector_tables::with_stopped_tables(heap, stopped, |heap| {
        body(&mut KeeperTableScope {
            heap,
            stopped,
            table: None,
        })
    })
    .expect("stopped-tables install");
    assert!(
        heap._satb_layout_reserve.collector_tables().is_null(),
        "collector tables leaked past the scope"
    );
    result
}

/// FENCE (peer-signed A composite; peer #1482 condition 3 audit): hand the
/// body a run admitted by `Mutator::run_access_after_resume_drain`. The
/// registry field, park ticket, predicate gate and resume wait stay inside
/// that cold API. The caller sees only `RunAccess`. Body, panic and
/// cons-region close ordering stay here; a close error is never a reason to
/// repeat the body.
pub fn with_registry_admission_gate_for_test<'era, R>(
    owner: &mut super::Mutator<'era>,
    mut body: impl FnMut(
        &mut crate::tagged::gc::mutator_registration::RunAccess<'_, 'era>,
    ) -> Result<R, String>,
) -> Result<R, String> {
    fn failure(payload: Box<dyn std::any::Any + Send>) -> String {
        payload
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| payload.downcast_ref::<&str>().map(|text| text.to_string()))
            .unwrap_or_else(|| "non-string cohort assertion".into())
    }

    let mut run = owner
        .run_access_after_resume_drain()
        .map_err(|error| format!("cohort run admission: {error:?}"))?;
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| body(&mut run)));
    // A close error is terminal evidence, never a reason to repeat the body or
    // the close. Normal local-region closure requires no registry mutex.
    let closed = run.close_cons_region();
    drop(run);
    let result = match result {
        Ok(result) => result,
        Err(payload) => Err(failure(payload)),
    };
    match closed {
        Ok(()) => result,
        Err(error) => Err(match result {
            Ok(_) => format!("cohort close: {error:?}"),
            Err(body) => format!("cohort close: {error:?}; body={body}"),
        }),
    }
}

/// FENCE (re-homed execution fixtures): construct a HOF singleton on the
/// calling owner. The constructor reserves root homes and cons storage, so
/// it is a WRITE; the original `HofSingleton::new` stays `pub(crate)`.
pub fn hof_singleton_new_for_test<'era>(
    run: &mut crate::tagged::gc::mutator_registration::RunAccess<'_, 'era>,
    element: crate::tagged::gc::mutator_registration::ImmediateResult,
) -> Result<
    crate::tagged::gc::mutator_registration::HofSingleton<'era>,
    crate::tagged::gc::mutator_registration::RegistrationError,
> {
    crate::tagged::gc::mutator_registration::HofSingleton::new(run, element)
}

/// FENCE (re-homed execution fixtures): construct the resident HOF scratch
/// homes. Root allocation is a WRITE; the original stays `pub(crate)`.
pub fn hof_scratch_new_for_test<'era>(
    run: &mut crate::tagged::gc::mutator_registration::RunAccess<'_, 'era>,
) -> Result<
    crate::tagged::gc::mutator_registration::HofScratch<'era>,
    crate::tagged::gc::mutator_registration::HofError,
> {
    crate::tagged::gc::mutator_registration::HofScratch::new(run)
}

/// FENCE (re-homed execution fixture): prepare the canonical HOF builtin
/// under the era's checked function-write authority. The preparation takes
/// the exclusive admission writer, so the original `pub(crate)` era method
/// stays crate-private and this fence is the cross-crate route.
pub fn era_prepare_hof_builtin_for_test<'heap, K: crate::tagged::gc::EraKeeper>(
    era: &crate::tagged::gc::ParallelHeapEra<'heap, K>,
    operation: crate::tagged::gc::HofOperation,
    key: &crate::tagged::gc::mutator_registration::SymbolHandle,
) -> Result<
    crate::tagged::gc::PreparedHofBuiltin,
    crate::tagged::gc::mutator_registration::FunctionError,
> {
    era.prepare_hof_builtin(operation, key)
}

/// FENCE (re-homed execution fixture): prepare a unary function symbol under
/// the same checked write authority. The original stays `pub(crate)`.
pub fn era_prepare_unary_function_symbol_for_test<'heap, K: crate::tagged::gc::EraKeeper>(
    era: &crate::tagged::gc::ParallelHeapEra<'heap, K>,
    key: &crate::tagged::gc::mutator_registration::SymbolHandle,
) -> Result<
    crate::tagged::gc::PreparedUnaryFunction,
    crate::tagged::gc::mutator_registration::FunctionError,
> {
    era.prepare_unary_function_symbol(key)
}

/// FENCE (copied read; peer #1482 condition 3 audit): the retained
/// registry's published-table shape and statistics for the re-homed
/// execution fixtures. Only Copy scalars cross; the registry, the sidecar,
/// the publication view and the backing table stay internal. The stats
/// snapshot keeps its historical expect point and message.
pub fn registry_publication_facts_for_test<'heap, K: crate::tagged::gc::EraKeeper>(
    era: &crate::tagged::gc::ParallelHeapEra<'heap, K>,
) -> (
    crate::tagged::gc::symbol_table::SymbolSlotCount,
    crate::tagged::gc::symbol_table::SymbolChunkCount,
    crate::tagged::gc::symbol_table::SymbolChunkSlots,
    crate::tagged::gc::symbol_table::publication::TableStatistics,
) {
    let registry = era.core.registry();
    let tables = &registry.symbols.tables;
    let view = tables.view();
    let table = view.table();
    (
        table.slots(),
        table.chunk_count(),
        table.chunk_slots(),
        tables
            .stats()
            .expect("publication initial table statistics"),
    )
}

/// FENCE (copied read): the registry-side address word of the published
/// table's first chunk, captured by the fixture at prepare time. No chunk,
/// pointer descriptor or table crosses; `None` means no first chunk.
pub fn registry_first_chunk_word_for_test<'heap, K: crate::tagged::gc::EraKeeper>(
    era: &crate::tagged::gc::ParallelHeapEra<'heap, K>,
) -> Option<usize> {
    let registry = era.core.registry();
    registry
        .symbols
        .tables
        .view()
        .table()
        .chunk(0.into())
        .map(|chunk| chunk.as_ptr().addr())
}

/// Counter reset for the A8 driver (peer MEMQ-TAIL-SHAPES (5)): a write, so
/// an unsafe fence.
///
/// # Safety
/// The caller has exclusive use of the profiling counters (serial probe); no
/// other thread records or reads them concurrently.
pub unsafe fn reset_catalog_waits_for_test() {
    // SAFETY: caller contract.
    unsafe { super::super::cons_storage::reset_catalog_waits_for_test() }
}
