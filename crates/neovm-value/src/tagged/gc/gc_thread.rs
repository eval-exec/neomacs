//! The background GC thread: the marker's shared state, its message protocol with the mutator, the SATB buffer, and the concurrent mark loop it runs (CONCURRENT_GC.md).
//!
//! Moved out of `gc.rs` unchanged; a child module so it keeps the
//! parent's view of its private items (`use super::*`).

use super::mapped_veclike_scan::MappedVeclikeScanItem;
use super::*;

/// Test hold for the concurrent marker.
///
/// Production builds have no fence. A held fence parks the marker on the
/// first line of [`run_concurrent_mark_impl`], before the obarray and vector
/// scans, until the guard restores the previous fence value or the mutator
/// sets the job stop flag. `finish_concurrent_mark` stores stop and then
/// calls [`nudge`], which notifies under this same mutex. The waiter reloads
/// stop while holding the mutex, so the wake cannot be lost and the wait has
/// no timeout.
#[cfg(any(test, feature = "test-support"))]
mod marker_fence {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Condvar, Mutex, PoisonError};

    /// `Open` is the only production-equivalent state. `Held` is the test stall.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum MarkerFence {
        Open,
        Held,
    }

    /// What a guard still owes. Drop restores `Pending`'s previous value.
    enum RestoreDuty {
        Pending(MarkerFence),
        Done,
    }

    /// The fence value and its condvar share this mutex. Every transition
    /// notifies before releasing it.
    static FENCE: Mutex<MarkerFence> = Mutex::new(MarkerFence::Open);
    static WAKE: Condvar = Condvar::new();

    fn lock() -> std::sync::MutexGuard<'static, MarkerFence> {
        FENCE.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Wake a parked marker. The caller stores the job stop flag first, then
    /// takes this lock, so `park` either observes the flag before it waits or
    /// is already waiting when `notify_all` runs.
    pub(super) fn nudge() {
        let guard = lock();
        WAKE.notify_all();
        drop(guard);
    }

    /// Capability that holds the marker. Only [`MarkerFenceGuard::hold`] mints it.
    #[must_use = "dropping the guard releases the marker fence"]
    pub struct MarkerFenceGuard {
        duty: RestoreDuty,
    }

    impl MarkerFenceGuard {
        pub fn hold() -> Self {
            let mut guard = lock();
            let previous = *guard;
            *guard = MarkerFence::Held;
            WAKE.notify_all();
            drop(guard);
            Self {
                duty: RestoreDuty::Pending(previous),
            }
        }

        pub fn release(&mut self) {
            let RestoreDuty::Pending(previous) = self.duty else {
                return;
            };
            let mut guard = lock();
            *guard = previous;
            WAKE.notify_all();
            drop(guard);
            self.duty = RestoreDuty::Done;
        }
    }

    impl Drop for MarkerFenceGuard {
        fn drop(&mut self) {
            self.release();
        }
    }

    pub(super) fn park(stop: &AtomicBool) {
        let mut guard = lock();
        loop {
            match *guard {
                MarkerFence::Open => return,
                MarkerFence::Held if stop.load(Ordering::Acquire) => return,
                MarkerFence::Held => {
                    guard = WAKE.wait(guard).unwrap_or_else(PoisonError::into_inner);
                }
            }
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
pub use marker_fence::{MarkerFence, MarkerFenceGuard};

#[cfg(any(test, feature = "test-support"))]
pub(super) fn nudge_marker_fence() {
    marker_fence::nudge();
}

#[cfg(not(any(test, feature = "test-support")))]
pub(super) fn nudge_marker_fence() {}

// Rendezvous installed only on dedicated test worker threads. Production jobs
// carry no hook state.
#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static CONCURRENT_HASH_BEFORE_CLAIM_HOOK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
    static CONCURRENT_HASH_SCAN_HOOK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
}

#[cfg(any(test, feature = "test-support"))]
fn concurrent_hash_before_claim_hook_for_test() {
    let hook = CONCURRENT_HASH_BEFORE_CLAIM_HOOK.with(|slot| slot.borrow_mut().take());
    if let Some(hook) = hook {
        hook();
    }
}

#[cfg(any(test, feature = "test-support"))]
fn concurrent_hash_scan_hook_for_test() {
    let hook = CONCURRENT_HASH_SCAN_HOOK.with(|slot| slot.borrow_mut().take());
    if let Some(hook) = hook {
        hook();
    }
}

/// A non-blocking concurrent-mark job (Phase 5). Carries everything the GC
/// thread needs WITHOUT a `&mut TaggedHeap` — two threads holding `&mut` to the
/// same heap is UB in Rust's model even with atomic fields. The GC thread reads
/// cons slots and claimable non-cons payloads through immutable ownership and
/// backing snapshots. Unsupported kinds go to `deferred` for termination.
/// It never reads a growable live registry or a mutable hash backing.
pub(super) struct ConcurrentMarkJob {
    /// Root snapshot, moved out of the heap's gray queue at the start handshake.
    pub(super) gray: MarkStack,
    /// CONCURRENT CLAIM DISPATCHER state (the start handshake's page
    /// snapshot, cycle parity, dump span, claim counters) for
    /// `concurrent_try_mark_owned`. Grouped in a sub-struct so the scan
    /// closures below — which mutably borrow `gray` — can borrow it
    /// disjointly. The cons arm reads the dump span and the cons blocks of
    /// the snapshot from here too: a cons in a snapshot block is markable via
    /// block arithmetic; others (mapped/dump, or new blocks) are deferred.
    pub(super) claims: ConcurrentClaimJob,
    /// Overwritten children appended by the mutator's SATB barrier; drained here.
    pub(super) satb: std::sync::Arc<SatbHandoff>,
    /// Set when gray + SATB are drained (tentatively done); polled by the mutator.
    pub(super) done: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Set by the mutator to ask this loop to exit.
    pub(super) stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Task #7 stage 2a (Fix B): idle-nap wakeup latch. The mutator's
    /// `join_concurrent_mark` notifies it after setting `stop`, so the idle
    /// wait below wakes immediately instead of finishing a fixed sleep.
    pub(super) wake: std::sync::Arc<(std::sync::Mutex<()>, std::sync::Condvar)>,
    /// Signalled when the loop exits, so the mutator can take over the gray queue.
    pub(super) exited: std::sync::mpsc::Sender<ConcurrentMarkResult>,
    /// Stage 1b CONCURRENT OBARRAY SCAN: a start-captured snapshot of the obarray's
    /// chunked symbol store. When `Some`, the GC thread scans these symbol cells
    /// ONCE per cycle, feeding each symbol's heap children into `gray` (conses) /
    /// `deferred` (non-cons) like the gray-drain cons branch. Always `Some` for a
    /// concurrent mark — the start handshake captures it.
    pub(super) obarray: Option<crate::symbol::ObarrayScanSnapshot>,
    /// Stage 2 Tier B CONCURRENT VECTOR SCAN: a start-captured snapshot of every
    /// OWNED/Mapped vector backing (base ptr + len). When `Some`, the GC thread
    /// traces these backings ONCE per cycle, feeding each slot's heap children into
    /// `gray` (conses) / `deferred` (non-cons) like the gray-drain cons branch, so
    /// vectors are marked concurrently instead of deferred to the STW termination.
    /// Always `Some` for a concurrent mark — the start handshake captures it.
    pub(super) vectors: Option<crate::tagged::header::VectorScanSnapshot>,
    /// FIRST PARTITION CYCLE: the mapped (pdump) cons ranges, staged by
    /// `begin_collection` and moved here by `launch_concurrent_mark`, as
    /// `(start_addr, len)` pairs. Scanned on the GC thread BEFORE the drain
    /// (same load-bearing order as the obarray/vector snapshots): the ranges
    /// address immutable process-lifetime mappings, the cons slots are the
    /// Phase-1 atomic slots (`load_car`/`load_cdr`), and racing mutator
    /// writes are covered by the SATB barrier exactly as for young conses.
    /// `None` for every later cycle (the image is black; young children come
    /// from the remembered set).
    pub(super) mapped_cons_ranges: Option<Vec<(usize, usize)>>,
    /// FIRST PARTITION CYCLE: stopped-start mapped veclike descriptors.
    /// [`concurrent_trace_mapped_veclike`] reads captured spans and fixed
    /// char-table slots with Acquire; it never rereads a live `LispValueVec`
    /// enum while the mutator promotes its mapped backing. Mappings remain
    /// immutable, owned vectors retire before replacement, and char-table
    /// backings keep fixed lengths. Owned records (which have no retirement
    /// hook) and unported kinds defer to termination's full `mark_value`.
    pub(super) mapped_veclikes: Option<MappedVeclikeScanSnapshot>,
}

/// CONCURRENT CLAIM DISPATCHER (task 01) per-cycle state: everything
/// `concurrent_try_mark_owned` needs to classify + claim a discovered value
/// on the GC thread. All snapshots are captured at the world-stopped start
/// handshake (immutable, read-only on the GC thread — the live registries /
/// bitmaps belong to the mutator) and published through the job's
/// channel happens-before.
pub(super) struct ConcurrentClaimJob {
    /// THIS cycle's young non-cons mark parity, captured at launch. The GC
    /// thread's claims must mark to the CURRENT parity ("marked" ≡ bit
    /// == parity); the heap cannot flip mid-cycle (`begin_collection` is the
    /// only flip point and the next one cannot run before this mark joins),
    /// so the captured value is valid for the job's whole lifetime.
    pub(super) parity: MarkParity,
    /// Enabled major, captured once at the stop-all start handshake.
    /// First-partition jobs also carry true; their non-cons promo addresses
    /// are discarded by the coordinator before legacy permanent promotion.
    pub(super) major: bool,
    /// OWNERSHIP SNAPSHOT (`chunk_map::PageSnapshot`): the cons blocks and
    /// claimable STRING, FLOAT, VECTOR and BYTECODE arena pages that existed
    /// at the world-stopped start handshake (retired pages included — their tenured
    /// objects short-circuit to drop at the arms). A HIT both proves
    /// ownership and classifies the value (a block or page owns its whole
    /// 64 KiB granule and is homogeneous), without reading any header. MISS ⇒
    /// DEFER, which is fail-safe for everything else: blocks and pages
    /// created mid-cycle (their objects are born at the cycle parity, or
    /// allocate-black), mapped (pdump) objects (marked via mutator-only side
    /// tables — claiming their `GcHeader` bit would skip the mapped mark and
    /// the termination's trace, a UAF of their children), and residual `Box`
    /// objects. Either the per-class base sets captured at the handshake or
    /// the chunk map plus the per-class counts then (`NEOVM_GC_CHUNK_MAP`).
    /// See the claim arms for why a page-hit vector may be claimed without
    /// deferring its CURRENT backing, and why a claimed bytecode's children
    /// are gray-pushed by the arm itself.
    pub(super) pages: PageSnapshot,
    /// Dump (pdump mmap) address span. The cons arm skips conses inside
    /// (permanent-black; young children come from the remembered set); the
    /// subr arm defers span-inside veclikes (every MAPPED veclike
    /// registration extends this span, so span-inside covers the whole
    /// mapped-veclike population whose marks live in mutator-only side
    /// tables).
    pub(super) dump_lo: usize,
    pub(super) dump_hi: usize,
    /// Exact disjoint mapped intervals when mapped registrations are
    /// non-contiguous (`None` when `[dump_lo, dump_hi)` is a single contiguous
    /// backing span, avoiding allocation on the production pdump path).
    pub(super) dump_spans: Option<std::sync::Arc<Vec<(usize, usize)>>>,
    /// FIRST PARTITION CYCLE (concurrent bootstrap): span-inside children are
    /// DROPPED at the dispatcher instead of deferred. Sound because the flat
    /// mapped scans (veclike+string children at the start handshake, the
    /// staged cons-range scan on this thread) enumerate EVERY mapped object's
    /// children — no reachability through the image is needed, and the whole
    /// image is blackened wholesale at cycle completion
    /// (`finish_first_partition_cycle`). Load-bearing: with plain deferral
    /// the STW termination's `mark_value` would TRACE THROUGH the
    /// un-blackened image transitively — the whole bootstrap cost moved into
    /// the pause.
    pub(super) drop_dump_children: bool,
    /// CONCURRENT STRING MARKING: count of owned interval-free strings this
    /// cycle's GC thread claimed via `concurrent_try_mark_string` (one per
    /// successful `mark_claim_at`, Relaxed — single writer). Read by
    /// `join_concurrent_mark` (after the exit handshake's happens-before) into
    /// the cycle stats; sizes how much string work left the STW drain.
    pub(super) str_claimed: std::sync::Arc<AtomicUsize>,
    /// CONCURRENT FLOAT CLAIMS: same pattern as `str_claimed` — owned young
    /// page floats claimed this cycle (one per successful `mark_claim_at`).
    pub(super) float_claimed: std::sync::Arc<AtomicUsize>,
    /// CONCURRENT VECTOR-HEADER CLAIMS: same pattern — owned young page
    /// vectors whose header this cycle's GC thread claimed.
    pub(super) vec_claimed: std::sync::Arc<AtomicUsize>,
    /// CONCURRENT BYTECODE CLAIMS: same pattern — owned young page bytecode
    /// this cycle's GC thread claimed (and gray-pushed the children of).
    pub(super) bc_claimed: std::sync::Arc<AtomicUsize>,
    /// SUBR RECOGNIZE-AND-DROP: how many times the GC thread dropped a
    /// leaked-static subr from the defer path this cycle. Counts drop
    /// EVENTS, not unique subrs (dropping is stateless, so a subr
    /// re-discovered through many edges counts once per edge) — a
    /// diagnostic for how much parked-buffer traffic the drop removes.
    pub(super) subr_dropped: std::sync::Arc<AtomicUsize>,
}

impl ConcurrentClaimJob {
    /// The captured collection scope. Generation is tested before mark
    /// parity in every header claim arm.
    #[inline(always)]
    pub(super) const fn scope(&self) -> CollectionScope {
        if self.major {
            CollectionScope::Full
        } else {
            CollectionScope::Young
        }
    }

    /// True iff `addr` belongs to a registered mapped (pdump) region.
    /// Fast-rejects outside `[dump_lo, dump_hi)`, then checks the exact
    /// disjoint spans when registrations are non-contiguous.
    #[inline(always)]
    pub(super) fn is_mapped_addr(&self, addr: usize) -> bool {
        if addr < self.dump_lo || addr >= self.dump_hi {
            return false;
        }
        match self.dump_spans.as_deref() {
            None => true,
            Some(spans) => {
                super::mapped_spans::MappedAddressRanges::contains_in_slice(spans.as_slice(), addr)
            }
        }
    }
}

include!("concurrent_mark_result.rs");

#[cfg(any(test, feature = "test-support"))]
impl ConcurrentMarkResult {
    /// Safe empty result bound to `heap` (contains no deferred words or promo
    /// pointers) for serial test fixtures that exercise completion channels.
    pub(super) fn empty_for_heap(heap: HeapIdentity) -> Self {
        Self {
            heap,
            deferred: Vec::new(),
            promo: Vec::new(),
            symbols: Vec::new(),
        }
    }

    #[cfg(test)]
    pub(super) fn deferred_for_test(&self) -> &[MarkWord] {
        &self.deferred
    }

    pub(super) fn promo_for_test(&self) -> &[usize] {
        &self.promo
    }

    pub(super) fn symbols_for_test(&self) -> &[SymId] {
        &self.symbols
    }
}

/// Enabled-only claim state, boxed together with the original job at launch.
/// The snapshot remains owned until the worker's last read and result handoff.
pub(super) struct EnabledClaims {
    pub(super) leaves: chunk_map::LeafPageSnapshot,
    pub(super) leaf_claimed: Option<std::sync::Arc<AtomicUsize>>,
    pub(super) hashes: Option<std::sync::Arc<concurrent_hash::HashTableScanSnapshot>>,
    pub(super) hash_claimed: Option<std::sync::Arc<AtomicUsize>>,
}

pub(super) struct EnabledConcurrentMarkJob {
    pub(super) job: ConcurrentMarkJob,
    pub(super) claims: EnabledClaims,
}

/// This static policy isolates the original OFF logs and child classifier.
trait WorkerSymbolMarks: Default {
    const ENABLED: bool;
    fn note(&mut self, value: TaggedValue, symbols: &mut Vec<SymId>) -> bool;
}

impl WorkerSymbolMarks for FxHashSet<SymId> {
    const ENABLED: bool = false;
    #[inline]
    fn note(&mut self, value: TaggedValue, symbols: &mut Vec<SymId>) -> bool {
        let crate::tagged::value::ValueKind::Symbol(id) = value.gc_kind() else {
            return false;
        };
        if self.insert(id) {
            symbols.push(id);
        }
        true
    }
}

impl WorkerSymbolMarks for SymbolMarkBits {
    const ENABLED: bool = true;
    #[inline(always)]
    fn note(&mut self, value: TaggedValue, symbols: &mut Vec<SymId>) -> bool {
        // Exclude identities, never mutable intern membership or namesakes.
        if !value.is_bare_symbol() || value.bits() <= TaggedValue::UNBOUND.bits() {
            return false;
        }
        let id = value.xbare_symbol_id();
        if self.insert_if_absent(id) {
            symbols.push(id);
        }
        true
    }
}

/// Job-local logs. No worker writes to collector or mutator symbol state.
#[derive(Default)]
struct WorkerMarkLogs<S: WorkerSymbolMarks = FxHashSet<SymId>> {
    deferred: Vec<MarkWord>,
    promo: Vec<usize>,
    symbols: Vec<SymId>,
    seen_symbols: S,
}

type EnabledWorkerMarkLogs = WorkerMarkLogs<SymbolMarkBits>;

impl<S: WorkerSymbolMarks> WorkerMarkLogs<S> {
    #[inline]
    fn note_symbol(&mut self, value: TaggedValue) -> bool {
        self.seen_symbols.note(value, &mut self.symbols)
    }

    /// Generation bytes do not change until this worker has exited.
    #[inline]
    /// # Safety
    /// `header` must point to a live, initialized GC object header.
    unsafe fn note_promotion<const MAJOR: bool>(&mut self, header: *const GcHeader) {
        if MAJOR && !unsafe { (*header).tenured } {
            self.promo.push(header as usize);
        }
    }

    #[inline(always)]
    fn queue_child<const SYMBOLS: bool>(&mut self, value: TaggedValue, gray: &mut MarkStack) {
        if S::ENABLED {
            if value.is_heap_object() {
                // SAFETY: `value` was discovered on the active heap during
                // this mark cycle and stays live until termination drains `gray`.
                unsafe { gray.push(value) };
            } else if SYMBOLS {
                self.note_symbol(value);
            }
        } else {
            // The original OFF major classifier and queue order.
            if SYMBOLS && self.note_symbol(value) {
                return;
            }
            if value.is_heap_object() {
                // SAFETY: same active-cycle live child contract as above.
                unsafe { gray.push(value) };
            }
        }
    }

    #[inline]
    fn queue_snapshot_child(&mut self, value: TaggedValue, gray: &mut MarkStack) {
        self.queue_child::<true>(value, gray);
    }
}

trait ClaimExtension {
    type Symbols: WorkerSymbolMarks;

    /// # Safety
    /// `ptr` must point to a valid, live [`VecLikeHeader`] whose header and
    /// payload are readable under the concurrent claim protocol of `job`.
    unsafe fn try_mark<const MAJOR: bool>(
        &self,
        ptr: *const VecLikeHeader,
        job: &ConcurrentClaimJob,
        gray: &mut MarkStack,
        logs: &mut WorkerMarkLogs<Self::Symbols>,
    ) -> Option<bool>;
}

struct LegacyClaims;

impl ClaimExtension for LegacyClaims {
    type Symbols = FxHashSet<SymId>;
    #[inline(always)]
    unsafe fn try_mark<const MAJOR: bool>(
        &self,
        _ptr: *const VecLikeHeader,
        _job: &ConcurrentClaimJob,
        _gray: &mut MarkStack,
        _logs: &mut WorkerMarkLogs<Self::Symbols>,
    ) -> Option<bool> {
        None
    }
}

/// A unit of work handed to the GC thread, plus a oneshot done-channel the GC
/// thread signals when finished so the mutator can resume.
///
/// The variant sizes differ (the mark job carries the per-cycle claim
/// snapshots). The original concurrent job stays inline and unchanged; the
/// enabled extension is boxed so it cannot widen the OFF channel payload.
#[allow(clippy::large_enum_variant)]
pub(super) enum GcRequest {
    /// Drain the gray queue (mark to a fixpoint) on the GC thread.
    MarkAll(HeapPtr, std::sync::mpsc::Sender<()>),
    /// Non-blocking concurrent mark (Phase 5): mark conses while the mutator
    /// runs; defer everything else to the termination handshake.
    ConcurrentMark(ConcurrentMarkJob),
    /// Extended ownership and symbol tracing are allocated only when enabled.
    ConcurrentMarkEnabled(Box<EnabledConcurrentMarkJob>),
}

// Ordinary-build worker sizes after moving the shared deferred Arc out of
// the job and adding its owned Vec to the result. The enabled extension stays
// boxed, so it cannot widen the legacy channel payload or its niche choice.
#[cfg(all(target_arch = "x86_64", target_pointer_width = "64"))]
const _: () = {
    assert!(size_of::<PageSnapshot>() == 160);
    assert!(size_of::<ConcurrentClaimJob>() == 232);
    assert!(size_of::<ConcurrentMarkJob>() == 424);
    assert!(size_of::<GcRequest>() == 424);
    assert!(size_of::<WorkerMarkLogs>() == 104);
};

/// The name of every collector thread. Thread names need not be unique: a
/// process with one heap looks as it did with the single process collector,
/// and measurement tools keep matching it. The heap identity lives in the
/// registry and in the `neovm::gc` trace events.
#[doc(hidden)]
pub const COLLECTOR_THREAD_NAME: &str = "neovm-gc";

/// One heap's collector: the request channel of its thread and the thread
/// itself. Each collector serves one heap in FIFO order, so a concurrent job
/// another heap leaves running cannot hold up this heap's requests (two
/// Worlds on one OS thread used to deadlock on the single process
/// collector).
struct Collector {
    requests: std::sync::mpsc::Sender<GcRequest>,
    thread: std::thread::JoinHandle<()>,
}

impl Collector {
    /// Spawn `heap`'s collector. Like the process collector it replaces, it
    /// is spawned by the heap's first GC request, so it inherits that
    /// mutator's CPU affinity mask and default thread settings.
    #[cold]
    #[inline(never)]
    fn spawn(
        heap: HeapIdentity,
        reclaim: std::sync::Arc<super::qsbr_reclaim::ReclaimRegistry>,
    ) -> CollectorStart {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(error) = collector_test_support::injected_start_failure(heap) {
            return CollectorStart::Unavailable(error);
        }
        let (requests, rx) = std::sync::mpsc::channel::<GcRequest>();
        let thread = match std::thread::Builder::new()
            .name(COLLECTOR_THREAD_NAME.to_owned())
            .spawn(move || serve_gc_requests(heap, reclaim, rx))
        {
            Ok(thread) => thread,
            Err(error) => return CollectorStart::Unavailable(error),
        };
        tracing::debug!(target: "neovm::gc", heap = heap.get(), "collector spawned");
        CollectorStart::Thread(Self { requests, thread })
    }
}

/// Resource refusal is recoverable; a collector that started and then died is
/// still an invariant failure handled by the request send below.
enum CollectorStart {
    Thread(Collector),
    Unavailable(std::io::Error),
}

enum CollectorHandle {
    Thread(Collector),
    Inline,
}

enum StartAttempt {
    First,
    Retry,
}

/// Process-wide diagnostic count, not a heap field or a TLS word. Incremented
/// once per refused start, including retries; logging occurs only on transition
/// from an absent handle to Inline.
static COLLECTOR_START_FAILURES: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

pub(crate) fn collector_start_failures() -> u64 {
    COLLECTOR_START_FAILURES.load(std::sync::atomic::Ordering::Relaxed)
}

impl CollectorHandle {
    #[cold]
    fn start(
        heap: HeapIdentity,
        reclaim: std::sync::Arc<super::qsbr_reclaim::ReclaimRegistry>,
        attempt: StartAttempt,
    ) -> Self {
        match Collector::spawn(heap, reclaim) {
            CollectorStart::Thread(collector) => Self::Thread(collector),
            CollectorStart::Unavailable(error) => {
                COLLECTOR_START_FAILURES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                match attempt {
                    StartAttempt::First => {
                        tracing::warn!(target: "neovm::gc", heap = heap.get(), %error,
                            "collector thread unavailable; collecting on the requester");
                    }
                    StartAttempt::Retry => {}
                }
                Self::Inline
            }
        }
    }
}

/// The collector's loop: drain requests until the heap retires (its sender
/// is dropped).
fn serve_gc_requests(
    heap: HeapIdentity,
    reclaim: std::sync::Arc<super::qsbr_reclaim::ReclaimRegistry>,
    rx: std::sync::mpsc::Receiver<GcRequest>,
) {
    while let Ok(req) = rx.recv() {
        run_gc_request(heap, &reclaim, req);
    }
}

/// One implementation of the request protocol for both possible executors.
fn run_gc_request(
    heap: HeapIdentity,
    reclaim: &std::sync::Arc<super::qsbr_reclaim::ReclaimRegistry>,
    req: GcRequest,
) {
    match req {
        GcRequest::MarkAll(heap_ptr, done) => {
            let p = heap_ptr.into_raw();
            // SAFETY: the requester either executes this directly with
            // its exclusive heap loan or blocks on done until the sole
            // worker signals. No other heap access overlaps marking.
            unsafe { (*p).mark_all() };
            let _ = done.send(());
        }
        GcRequest::ConcurrentMark(job) => {
            // SAFETY: `send_to_collector`'s caller contract guarantees `job`
            // came from a world-stopped start handshake on `heap`, whose
            // storage remains retained until join.
            unsafe { run_concurrent_mark_with_reclaim(heap, Some(reclaim), job) };
        }
        GcRequest::ConcurrentMarkEnabled(job) => {
            // SAFETY: same `send_to_collector` caller contract as above.
            unsafe { run_concurrent_mark_enabled_with_reclaim(heap, Some(reclaim), *job) };
        }
    }
}

/// The requester is the cycle's sole marker when no worker can start. Request
/// stop before entry: mandatory scans still run, residual gray is handed off,
/// and the normal loop cannot wait for a stop that only this requester can set.
/// WorkerMarkLogs and snapshots are job-owned; marking needs no collector TLS
/// or dedicated-thread identity. Keep the active SATB window until normal join.
#[cold]
#[inline(never)]
fn run_gc_request_inline(
    heap: HeapIdentity,
    reclaim: &std::sync::Arc<super::qsbr_reclaim::ReclaimRegistry>,
    request: GcRequest,
) {
    let done = match &request {
        GcRequest::MarkAll(_, _) => None,
        GcRequest::ConcurrentMark(job) => Some(prepare_inline_mark(job)),
        GcRequest::ConcurrentMarkEnabled(job) => Some(prepare_inline_mark(&job.job)),
    };
    run_gc_request(heap, reclaim, request);
    if let Some(done) = done {
        // A quantum-stop bypasses the worker's drained store. Its owned result
        // is now queued, so safe-point polling must allow termination to join
        // and trace residual work rather than wait for an absent worker.
        done.store(true, std::sync::atomic::Ordering::Release);
    }
}

fn prepare_inline_mark(job: &ConcurrentMarkJob) -> std::sync::Arc<std::sync::atomic::AtomicBool> {
    job.stop.store(true, std::sync::atomic::Ordering::Release);
    job.done.clone()
}

/// The live collectors, keyed by the heap each serves. Cold: touched once per
/// GC request and at heap teardown, never by allocation. A side table rather
/// than a `TaggedHeap` field, so the allocation fast paths keep their field
/// displacements.
static COLLECTORS: std::sync::Mutex<FxHashMap<HeapIdentity, CollectorHandle>> =
    std::sync::Mutex::new(FxHashMap::with_hasher(rustc_hash::FxBuildHasher));

/// Lock the cold handle registry. A refused start leaves an Inline entry;
/// a poisoned lock remains usable for heap teardown.
fn collectors() -> std::sync::MutexGuard<'static, FxHashMap<HeapIdentity, CollectorHandle>> {
    COLLECTORS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Hand `request` to `heap`'s collector, spawning the collector on the heap's
/// first request and retrying each later request while its handle is Inline.
///
/// # Safety
/// - For `GcRequest::MarkAll(HeapPtr(p), done)`, `p` must point to a valid
///   exclusively borrowed `TaggedHeap` that remains live until `done` signals.
/// - For `GcRequest::ConcurrentMark` / `ConcurrentMarkEnabled`, the job must
///   satisfy [`run_concurrent_mark`]'s / [`run_concurrent_mark_enabled`]'s
///   start-handshake liveness and retention contract.
pub(super) unsafe fn send_to_collector(
    heap: HeapIdentity,
    reclaim: std::sync::Arc<super::qsbr_reclaim::ReclaimRegistry>,
    request: GcRequest,
) {
    {
        use std::collections::hash_map::Entry;
        let mut registry = collectors();
        let handle = match registry.entry(heap) {
            Entry::Vacant(entry) => entry.insert(CollectorHandle::start(
                heap,
                std::sync::Arc::clone(&reclaim),
                StartAttempt::First,
            )),
            Entry::Occupied(entry) => {
                let handle = entry.into_mut();
                if let CollectorHandle::Inline = handle {
                    *handle = CollectorHandle::start(
                        heap,
                        std::sync::Arc::clone(&reclaim),
                        StartAttempt::Retry,
                    );
                }
                handle
            }
        };
        match handle {
            CollectorHandle::Thread(collector) => {
                collector.requests.send(request).unwrap_or_else(|_| {
                    panic!("the neovm-gc thread of heap {} is gone", heap.get())
                });
                return;
            }
            CollectorHandle::Inline => {}
        }
    }
    // No registry lock spans heap marking, callbacks, or completion sends.
    run_gc_request_inline(heap, &reclaim, request);
}

/// Remove `heap`'s collector at heap teardown and close its request channel:
/// the thread exits once its current job returns. `None` when the heap never
/// sent a GC request or only used Inline marking.
pub(super) fn retire_collector(heap: HeapIdentity) -> Option<RetiredCollector> {
    let Collector { requests, thread } = match collectors().remove(&heap)? {
        CollectorHandle::Thread(collector) => collector,
        CollectorHandle::Inline => return None,
    };
    drop(requests);
    Some(RetiredCollector { heap, thread })
}

/// Whether `heap` has a live collector.
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub fn collector_is_registered(heap: HeapIdentity) -> bool {
    matches!(collectors().get(&heap), Some(CollectorHandle::Thread(_)))
}

/// A collector whose heap retired: `join` it, or `detach` it when the heap
/// abandoned a running concurrent job.
#[must_use = "join or detach the retired collector"]
pub(super) struct RetiredCollector {
    heap: HeapIdentity,
    thread: std::thread::JoinHandle<()>,
}

impl RetiredCollector {
    /// Wait for the thread to exit. With no job in flight it is parked in
    /// `recv`, which fails at once now that the channel is closed. A panic
    /// on the collector already failed its heap's request; teardown only
    /// logs it.
    pub(super) fn join(self) {
        if self.thread.join().is_err() {
            tracing::error!(target: "neovm::gc", heap = self.heap.get(), "collector panicked");
        } else {
            tracing::debug!(target: "neovm::gc", heap = self.heap.get(), "collector joined");
        }
    }

    /// Let the thread finish on its own, for a heap that abandoned a running
    /// concurrent job (Drop never waits for a marker). The job exits once it
    /// sees `stop`; then `recv` fails on the closed channel and the thread
    /// ends. What the job may still read is retained by the abandoning heap
    /// (`TaggedHeap::drop`).
    pub(super) fn detach(self) {
        tracing::debug!(target: "neovm::gc", heap = self.heap.get(), "collector detached");
        drop(self.thread);
    }
}

/// Atomically set an OWNED cons cell's mark bit using only its pointer. The mark
/// bitmap lives at `block_base + CONS_MARKS_OFFSET`, derivable from the pointer
/// with no `&TaggedHeap`, so the concurrent GC thread marks conses without an
/// aliasing `&mut`. Returns true if this call set the bit (was unmarked).
///
/// # Safety
/// `ptr` must be a cell-aligned cons in an owned `ConsBlock` (verified by the
/// caller against the start-of-cycle owned-base set). Passing a dump/mapped cons
/// would scribble a mark bit into the wrong region.
#[inline]
pub(super) unsafe fn atomic_mark_owned_cons_ptr(ptr: *const ConsCell) -> bool {
    let addr = ptr as usize;
    let base = addr & !(CONS_BLOCK_ALIGN - 1);
    let index = (addr - base) / size_of::<ConsCell>();
    unsafe { ConsBlockTrailer::from_block_base(base) }.try_mark(index)
}

/// CONCURRENT STRING MARKING: try to mark one discovered string on the GC
/// thread. Returns `true` when fully handled here (claimed now, or already
/// marked); `false` means the caller must park the value in `deferred` for the
/// STW termination exactly as before. Called at all three discovery sinks
/// (gray drain, obarray scan, vector-backing scan).
///
/// OWNERSHIP — THE START-HANDSHAKE PAGE SNAPSHOT (stage 3; replaces
/// float-v1's dump-span test): all owned strings live in STRING ARENA
/// PAGES, and `pages` knows every string page that existed at the
/// world-stopped launch (`PageSnapshot`, published with the job).
/// Snapshot-hit ⇒ this is an owned page string (a 64KB page
/// owns its whole span exclusively, so no mapped or foreign address can mask
/// to a registered base) ⇒ claim-eligible. MISS ⇒ DEFER — fail-safe for
/// every other population: pages created mid-cycle (their strings are
/// born-at-parity and need no claim), mapped (pdump) strings (marked via the
/// SEPARATE `MappedStringObject::marked` side bool that sweep/verify
/// consult — claiming their `GcHeader` bit here would let the termination's
/// `mark_value` skip the mapped mark and the interval trace, a use-after-free
/// of their interval children), and residual `Box` strings (none are
/// allocated anymore; any root-reachable stragglers simply keep deferring —
/// the bounded permanent drain tail measured at the cutover). No alloc-bit
/// or registry read happens here: those live structures belong to the
/// mutator (which allocates into snapshot pages mid-cycle); the snapshot is
/// the GC thread's only ownership authority.
///
/// INTERVALS — the hard boundary: the GC thread reads ONLY the interval
/// pointer WORD (`intervals_ptr`), NEVER the table behind it. The mutator can
/// free the table at any instant via `clear_intervals`, so calling
/// `intervals()` / `is_empty()` / `for_each_root()` here is a use-after-free.
/// Any future "trace small interval trees concurrently" extension needs a
/// retire/snapshot scheme like the Tier B vector backings — do not shortcut.
///
/// The null-check runs BEFORE the claim: claiming an interval-BEARING string
/// and then deferring it would make the termination's `mark_value` see the
/// mark bit and return without tracing the intervals. Staleness is safe both
/// ways: a stale non-null word only defers spuriously; a "stale null" can
/// only follow a real `clear_intervals`, whose SATB barrier (enforced inside
/// the `LispString` mutators) logged the dropped children first.
///
/// SATB ARGUMENT for a table installed AFTER the claim (equivalently: for a
/// string ALLOCATED DURING this mark that gains intervals): claiming, then
/// never re-visiting, is sound because every value the mutator can store
/// into that table was obtained from a snapshot-reachable home (whose
/// reachability the snapshot roots + the deletion barriers preserve: an
/// overwrite of the child's original home logs the pre-image to the SATB
/// buffer before the store) or was allocated black this cycle. Either way
/// the child survives THIS cycle without the claimed string being traced,
/// and the NEXT cycle re-traces the string's intervals against fresh marks.
#[inline]
pub(super) fn concurrent_try_mark_string(
    val: TaggedValue,
    pages: &PageSnapshot,
    parity: MarkParity,
    str_claimed: &AtomicUsize,
) -> bool {
    debug_assert!(val.is_string());
    let Some(ptr) = val.gc_string_ptr() else {
        return false; // malformed value — let the termination's mark_value decide
    };
    if !pages.contains(ChunkClass::String, ptr as usize) {
        return false; // snapshot MISS: mid-cycle page / mapped / residual — defer
    }
    // Owned page string. Read the interval pointer WORD only (see doc above).
    if !unsafe { (*ptr).data.intervals_ptr() }.is_null() {
        return false; // interval-bearing: defer so mark_value traces the children
    }
    // Interval-free owned string: zero Lisp children, so claiming the mark bit
    // IS the complete trace. The claim swaps in the CYCLE parity (carried into
    // the job at launch): a string marked LAST cycle holds the old parity and
    // is correctly claimable again this cycle. A failed claim means someone
    // already marked it at this parity (allocate-black, or an earlier edge
    // this cycle) — equally done, and a lost race leaves bit == parity either
    // way. A TENURED string can arrive here too (e.g. via an obarray symbol
    // cell or root edge): the swap scribbles its frozen bit, which is benign —
    // every tenured reader short-circuits on the `tenured` flag before
    // interpreting the bit, and "handled, no children" is exactly the tenured
    // (permanent-black) semantics for an interval-free string.
    if unsafe { (*ptr).header.mark_claim_at(parity) } {
        str_claimed.fetch_add(1, Ordering::Relaxed);
    }
    true
}

/// Enabled-major string claim: permanent generation first, interval refusal
/// before the claim, and P-all logging only after a successful young claim.
#[inline]
fn concurrent_try_mark_string_major<S: WorkerSymbolMarks>(
    val: TaggedValue,
    job: &ConcurrentClaimJob,
    logs: &mut WorkerMarkLogs<S>,
) -> bool {
    debug_assert!(val.is_string());
    let Some(ptr) = val.gc_string_ptr() else {
        return false;
    };
    if !job.pages.contains(ChunkClass::String, ptr as usize) {
        return false;
    }
    if unsafe { (*ptr).header.black_by_generation(job.scope()) } {
        return true;
    }
    // Read only the atomic pointer word, never the interval table.
    if !unsafe { (*ptr).data.intervals_ptr() }.is_null() {
        return false;
    }
    if unsafe { (*ptr).header.mark_claim_at(job.parity) } {
        job.str_claimed.fetch_add(1, Ordering::Relaxed);
        // SAFETY: `ptr` is a live heap object just claimed by this collector worker.
        unsafe { logs.note_promotion::<true>(ptr.cast()) };
    }
    true
}

/// CONCURRENT CLAIM DISPATCHER (task 01): try to fully handle one discovered
/// non-cons heap value on the GC thread. Returns `true` when handled here
/// (claimed now, or already marked — nothing further owed this cycle);
/// `false` means the caller must park the value in `deferred` for the STW
/// termination exactly as before. Called at all three GC-thread discovery
/// sinks (gray drain, obarray scan, vector-backing scan). `gray` is the GC
/// thread's local worklist: the bytecode arm pushes a newly-claimed
/// object's children there, so the drain traces them to the fixpoint (a
/// mid-drain stop hands residual gray to the termination like `deferred`).
///
/// Per-kind arms are added one commit at a time. Every arm carries its own
/// snapshot-classify + claim step and REFUSES (→ defer, fail-safe) anything
/// not provably its case — a classification MISS must always defer, never
/// "miss ⇒ mapped" (a mid-cycle heap object misclassified as mapped would be
/// a dropped mark = UAF). Arms wired so far:
///
/// - strings: `concurrent_try_mark_string` (owned interval-free pages);
/// - floats: page-snapshot claim (zero Lisp children — `mark_value`'s float
///   arm is mark-only);
/// - subrs: recognize-and-drop (leaked statics — not a claim at all);
/// - vectors: page-snapshot header claim (children covered by the Tier-B
///   backing scan + SATB — see the load-bearing comment at the arm);
/// - bytecode: page-snapshot header claim + GC-thread gray-push of the
///   children (sound only because published bytecode is immutable — see the
///   load-bearing comment at the arm).
///
/// Arm-internal ordering is mandated (H4/H5): any inspection that can still
/// send the value to `deferred` runs BEFORE the claim (a claimed-then-
/// deferred object whose termination trace early-returns on the mark bit
/// would drop its children), and the TENURED check runs before the parity
/// claim (tenured ≡ permanently black; the flag froze at promotion, which
/// only runs world-stopped, so the read is stable on this thread).
/// Alpha-1/2 exponentially-weighted moving average step for the mark-start
/// pacer's per-cycle samples. Seeds directly from the first nonzero sample.
#[inline]
pub(super) fn ewma_half(prev: u64, sample: u64) -> u64 {
    if prev == 0 {
        sample
    } else {
        (prev / 2).saturating_add(sample / 2)
    }
}

// Existing direct claim tests keep their legacy three-argument surface.
#[cfg(any(test, feature = "test-support"))]
#[inline]
pub(super) fn concurrent_try_mark_owned(
    val: TaggedValue,
    job: &ConcurrentClaimJob,
    gray: &mut Vec<TaggedValue>,
) -> bool {
    debug_assert!(!job.major);
    let mut stack = MarkStack::default();
    let handled = concurrent_try_mark_owned_logged::<false>(
        val,
        job,
        &mut stack,
        &mut WorkerMarkLogs::default(),
    );
    // SAFETY: `stack` is function-local and never crossed a thread boundary;
    // every word was pushed from `val` on this thread during this call.
    gray.extend(unsafe { stack.into_values() });
    handled
}

#[cfg(any(test, feature = "test-support"))]
#[inline]
fn concurrent_try_mark_owned_logged<const MAJOR: bool>(
    val: TaggedValue,
    job: &ConcurrentClaimJob,
    gray: &mut MarkStack,
    logs: &mut WorkerMarkLogs,
) -> bool {
    concurrent_try_mark_owned_with_symbols::<MAJOR, MAJOR, LegacyClaims>(
        val,
        job,
        &LegacyClaims,
        gray,
        logs,
    )
}

#[cfg(any(test, feature = "test-support"))]
#[inline]
fn concurrent_try_mark_owned_enabled<const MAJOR: bool>(
    val: TaggedValue,
    job: &ConcurrentClaimJob,
    claims: &EnabledClaims,
    gray: &mut Vec<TaggedValue>,
    logs: &mut EnabledWorkerMarkLogs,
) -> bool {
    let mut stack = MarkStack::default();
    let handled = concurrent_try_mark_owned_with_symbols::<MAJOR, true, EnabledClaims>(
        val, job, claims, &mut stack, logs,
    );
    // SAFETY: `stack` is function-local and never crossed a thread boundary;
    // every word was pushed from `val` on this thread during this call.
    gray.extend(unsafe { stack.into_values() });
    handled
}

#[inline]
fn concurrent_try_mark_owned_with_symbols<
    const MAJOR: bool,
    const SYMBOLS: bool,
    E: ClaimExtension,
>(
    val: TaggedValue,
    job: &ConcurrentClaimJob,
    extension: &E,
    gray: &mut MarkStack,
    logs: &mut WorkerMarkLogs<E::Symbols>,
) -> bool {
    // FIRST PARTITION CYCLE: a child inside the dump span is fully handled
    // (see `ConcurrentClaimJob::drop_dump_children`) — nothing owed.
    if job.drop_dump_children
        && let Some(addr) = TaggedHeap::value_heap_addr(val)
        && job.is_mapped_addr(addr)
    {
        return true;
    }
    if val.is_string() {
        if MAJOR {
            return concurrent_try_mark_string_major(val, job, logs);
        }
        return concurrent_try_mark_string(val, &job.pages, job.parity, &job.str_claimed);
    }
    if val.is_float() {
        // CONCURRENT FLOAT CLAIMS (task 01): a float has ZERO Lisp children
        // (`mark_value`'s float arm is mark-only), so claiming the mark bit
        // IS the complete trace. Ownership via the same start-handshake
        // page-base snapshot discipline as strings — no dereference before
        // the page-base hit proves this is a live float-arena slot.
        let Some(ptr) = val.as_float_ptr() else {
            return false; // malformed value — let the termination decide
        };
        if !job.pages.contains(ChunkClass::Float, ptr as usize) {
            // Snapshot MISS: mid-cycle page (born-at-parity anyway), mapped
            // (pdump) float (marks via the mutator-only side ranges), or a
            // residual Box float — DEFER, fail-safe.
            return false;
        }
        // TENURED short-circuit BEFORE the claim (H5): tenured ≡ permanently
        // black, never re-traced/re-swept — "handled, nothing owed" without
        // touching the frozen mark bit.
        if unsafe {
            (*ptr).header.black_by_generation(if MAJOR {
                CollectionScope::Full
            } else {
                CollectionScope::Young
            })
        } {
            return true;
        }
        // Young owned page float: claim at THIS cycle's parity. A failed
        // claim means it is already black (allocate-black or an earlier edge
        // this cycle) — equally done.
        if unsafe { (*ptr).header.mark_claim_at(job.parity) } {
            job.float_claimed.fetch_add(1, Ordering::Relaxed);
            // SAFETY: `ptr` is a live heap object just claimed by this collector worker.
            unsafe { logs.note_promotion::<MAJOR>(ptr.cast()) };
        }
        return true;
    }
    if val.is_veclike() {
        let Some(ptr) = val.gc_veclike_ptr() else {
            return false; // malformed value — let the termination decide
        };
        let addr = ptr as usize;
        // CONCURRENT VECTOR-HEADER CLAIMS (task 01). Page-base hit FIRST,
        // before any dereference: vector-arena pages are homogeneous
        // `VectorObj` slots, so a hit is simultaneously the ownership proof
        // and the type classification. CLAIM ONLY ON PAGE-HIT: page-resident
        // vectors are exactly the Tier-B-registered population
        // ({page vectors} ⊆ `vector_object_addrs` — the launch-time debug
        // cross-check asserts this inclusion from this arm's perspective),
        // so a claimed vector's backing is in this cycle's Tier-B snapshot
        // and its children trace concurrently. Box-residual/mapped vectors
        // MISS and keep the STW defer path (termination `mark_value` marks
        // them and runs `trace_veclike` on their CURRENT backing).
        //
        // THE LOAD-BEARING SUBTLETY: claiming the header removes the
        // termination's CURRENT-BACKING re-trace backstop — `mark_value`
        // early-returns on the mark bit (`is_marked_at`), so
        // `trace_veclike` never runs for a claimed vector. Its
        // current-backing children are then covered ONLY by
        //   {Tier-B start-snapshot scan of the (possibly retired-on-write)
        //    start backing} + {SATB deletion barrier on every slot/bulk
        //    overwrite} + {allocate-black for mid-cycle values} + {the
        //    termination root reseed} + {the termination INSERTION-COVERAGE
        //    re-trace of every owner mutated this cycle —
        //    `satb_snapshotted_owners` at `join_concurrent_mark`}.
        // The last leg is NOT optional: the SATB deletion barrier preserves
        // only SNAPSHOT-time children, so a pre-existing value INSERTED
        // mid-cycle from a mutator register (root→heap motion; e.g.
        // `set_vector_slot` after the Tier-B scan already ran) has no other
        // covered home once its register/root copies are gone. Before the
        // claims, the STW termination re-traced every deferred vector's
        // CURRENT backing, which silently covered such insertions; the
        // dirty-owner re-trace restores exactly that, scoped to mutated
        // owners. Every write path into a VectorObj backing MUST therefore
        // fire the `mutate.rs` barriers (`set_vector_slot`'s pre-image log +
        // atomic store; `with_vector_data_mut`'s bulk pre-image log +
        // clone-on-write retire) — an unbarriered vector-slot writer would
        // now be a dropped mark (UAF), not just a duplicated trace.
        //
        // Mid-cycle vectors in REUSED SLOTS of snapshotted pages do NOT
        // defer (their page base IS in the snapshot): they are born-at-
        // parity, so `mark_claim_at` returns "already marked" ⇒ handled ⇒
        // their constructor contents are covered by the born-black/SATB
        // argument — they came from snapshot-reachable homes (whose
        // overwrites the deletion barrier logs), are themselves born-black,
        // or were in the world-stopped start root snapshot; post-
        // construction insertions are covered by the dirty-owner re-trace
        // like any other write. The NEXT cycle re-traces against fresh
        // marks. Their backing is absent from this cycle's Tier-B snapshot,
        // which is exactly the allocate-black story vectors already had.
        let base = addr & !(OBJECT_PAGE_ALIGN - 1);
        if job.pages.contains(ChunkClass::Vector, addr) {
            // Page vectors are 64-byte slots; a page-hit veclike value must
            // decode to a slot boundary (page-homogeneity argument above).
            debug_assert_eq!(
                (addr - base) % <VectorObj as PagedObject>::SLOT_BYTES,
                0,
                "page-hit veclike value does not address a vector slot",
            );
            // TENURED short-circuit BEFORE the claim (H5): permanently
            // black, never re-traced; frozen at the world-stopped promotion.
            if unsafe {
                (*ptr).gc.black_by_generation(if MAJOR {
                    CollectionScope::Full
                } else {
                    CollectionScope::Young
                })
            } {
                return true;
            }
            if unsafe { (*ptr).gc.mark_claim_at(job.parity) } {
                job.vec_claimed.fetch_add(1, Ordering::Relaxed);
                // SAFETY: `ptr` is a live heap object just claimed by this collector worker.
                unsafe { logs.note_promotion::<MAJOR>(ptr.cast()) };
            }
            return true;
        }
        // CONCURRENT BYTECODE CLAIMS (task 01, finishing arm). Page-base hit
        // FIRST, before any dereference: bytecode-arena pages are
        // homogeneous 384-byte `ByteCodeObj` slots, so a hit is
        // simultaneously the ownership proof and the type classification
        // (and rules out mapped: a page owns its 64KB span exclusively).
        // MISS ⇒ DEFER, fail-safe: mapped/dump bytecode (side-table marks +
        // termination `trace_veclike`), mid-cycle pages (their bytecode is
        // born-at-parity anyway), and any residual Box bytecode keep the STW
        // path unchanged.
        //
        // THE LOAD-BEARING IMMUTABILITY ARGUMENT: on a fresh claim this arm
        // reads the object's `ByteCodeFunction` fields — `constants:
        // Vec<Value>` / `extra_slots` through plain non-atomic loads on the
        // GC thread. That is sound ONLY because post-publish bytecode
        // immutability is COMPILE-TIME ENFORCED (task 03/3a): the one
        // mutation seam is `#[cfg(test)] with_bytecode_data_mut_for_test`
        // (`mutate.rs` — gated out of production builds, with the
        // hard-invariant doc), `aset` has no ByteCode arm, and the pdump
        // restore (`install_restored_bytecode_data`) initializes a fresh
        // placeholder PRE-PUBLISH, like `alloc_bytecode`'s own constructor
        // write. Pre-publish writes happen-before the world-stopped start
        // handshake that snapshotted the page, which happens-before this
        // job's Arc/channel publication — so every claimable (= unmarked at
        // this parity, i.e. pre-cycle) bytecode's fields are stable and
        // race-free here. Any new mutation path must first add vector-style
        // clone-on-write (see `with_vector_data_mut`) — do NOT just read.
        //
        // COVERAGE ARGUMENT (why a claimed bytecode never being re-traced at
        // the termination drain — `mark_value` early-returns on the mark
        // bit — drops no children):
        //  (a) fresh claim: THIS arm gray-pushes exactly the fields
        //      `trace_veclike`'s ByteCode arm traces (the `aref` slot
        //      objects — code, constants and the reader-installed GNU slot
        //      vector — plus arglist, constants, env, doc_form, interactive,
        //      extra_slots and the Dynamic parameter child; Stack/Named
        //      parameters carry no heap children), and the drain traces them
        //      to the fixpoint (a mid-drain stop hands residual gray to the
        //      termination).
        //  (b) mid-cycle-ALLOCATED bytecode in a NEW page: not in the
        //      snapshot ⇒ deferred ⇒ the termination marks it and traces
        //      its current children in full.
        //  (c) mid-cycle bytecode in a REUSED SLOT of a snapshotted page
        //      (page-hit, born-at-parity ⇒ `mark_claim_at` fails ⇒ handled
        //      WITHOUT a children push — and without reading its fields,
        //      which its constructor may still be racing): its children
        //      were installed PRE-PUBLISH during construction from values
        //      live/reachable at that moment — each child is
        //      snapshot-reachable at its source home (deletions of that
        //      source are SATB-barriered) or born-black this cycle;
        //      register-moved insertions into OTHER owners are covered by
        //      the termination's dirty-owner re-gray
        //      (`satb_snapshotted_owners`). The NEXT cycle re-traces the
        //      bytecode against fresh marks. This is the vector arm's
        //      reused-slot argument verbatim, minus post-publish insertions
        //      into the bytecode itself — immutability rules those out.
        if job.pages.contains(ChunkClass::ByteCode, addr) {
            // Page bytecode is 384-byte slots; a page-hit veclike value
            // must decode to a slot boundary (page-homogeneity argument).
            debug_assert_eq!(
                (addr - base) % <ByteCodeObj as PagedObject>::SLOT_BYTES,
                0,
                "page-hit veclike value does not address a bytecode slot",
            );
            // TENURED short-circuit BEFORE the claim (H5): permanently
            // black, never re-traced/re-swept; frozen bit untouched. Its
            // young children are the promotion-time page-tenured
            // remembered-set scan's job, exactly as on the defer path.
            if unsafe {
                (*ptr).gc.black_by_generation(if MAJOR {
                    CollectionScope::Full
                } else {
                    CollectionScope::Young
                })
            } {
                return true;
            }
            if unsafe { (*ptr).gc.mark_claim_at(job.parity) } {
                job.bc_claimed.fetch_add(1, Ordering::Relaxed);
                // SAFETY: `ptr` is a live heap object just claimed by this collector worker.
                unsafe { logs.note_promotion::<MAJOR>(ptr.cast()) };
                // Fresh claim: gray-push the children (coverage leg (a)).
                // Field reads are race-free per the immutability argument
                // above (a fresh claim proves the object pre-dates the
                // cycle, so construction completed before the snapshot).
                // The `aref` slot objects: the one part of a published
                // bytecode that is written after publication (at most once
                // per word, from nil, by `install_bytecode_slot_object`),
                // hence atomics read with Acquire. An object installed after
                // the snapshot was allocated this cycle (born black) or is a
                // prototype's code string reachable through the prototype;
                // pushing it is harmless either way.
                for child in unsafe { (*(ptr as *const ByteCodeObj)).slot_objects.children() } {
                    logs.queue_child::<SYMBOLS>(child, gray);
                }
                let data = unsafe { &(*(ptr as *const ByteCodeObj)).data };
                // Lazy pdump stubs are confined to the MAPPED image (the
                // arena/descriptor load fallback stays eager): this arm
                // reads fields with plain loads on the GC thread, which a
                // mid-materialize ~350-byte overwrite would tear.
                debug_assert!(
                    !data.is_pdump_stub(),
                    "arena bytecode must never be a lazy pdump stub"
                );
                logs.queue_child::<SYMBOLS>(data.arglist(), gray);
                if let Some(child) = data.params().heap_child() {
                    logs.queue_child::<SYMBOLS>(child, gray);
                }
                for &c in data.constants() {
                    logs.queue_child::<SYMBOLS>(c, gray);
                }
                if let Some(env) = data.env() {
                    logs.queue_child::<SYMBOLS>(env, gray);
                }
                if let Some(doc_form) = data.doc_form {
                    logs.queue_child::<SYMBOLS>(doc_form, gray);
                }
                if let Some(interactive) = data.interactive {
                    logs.queue_child::<SYMBOLS>(interactive, gray);
                }
                for &s in &data.extra_slots {
                    logs.queue_child::<SYMBOLS>(s, gray);
                }
            }
            // Already marked (lost race, earlier edge, or born-at-parity —
            // coverage leg (c)): equally handled, nothing further owed.
            return true;
        }
        // SAFETY: `ptr` was validated as a live heap object owned by this job's heap.
        if let Some(handled) = unsafe { extension.try_mark::<MAJOR>(ptr, job, gray, logs) } {
            return handled;
        }
        // MAPPED (pdump) veclikes mark via the heap's side table
        // (`mapped_veclike_objects[..].marked`), which only the mutator may
        // touch → always DEFER. The range check runs before any header
        // read (the vector page-hit above cannot be a mapped object: a
        // page owns its 64KB span exclusively): every mapped-veclike
        // registration extends the dump span
        // (`register_mapped_veclike_object`), so span-inside covers the
        // entire mapped population. Recognizing a mapped subr as "leaked"
        // (or claiming its header) would leave its side-table mark unset
        // and panic the tricolor/partition verifiers — the mis-claim UAF
        // shape.
        if job.is_mapped_addr(addr) {
            return false;
        }
        // SUBR RECOGNIZE-AND-DROP (task 01 — NOT a claim). SubrObjs are
        // `Box::leak`ed statics (`allocate_static_subr_object`): never
        // page-allocated, never linked into `all_objects`/
        // `non_cons_object_addrs`, never swept — permanently live by
        // construction. The header mark bit of a leaked subr is DEAD STATE
        // nobody reads: `is_value_marked` answers an unconditional `true`
        // for not-owned/not-mapped veclikes, and the termination's
        // `mark_value` is a no-op for them (`owns_veclike_object` false,
        // mapped-lookup miss). Deferring one is pure parked-buffer waste;
        // "handled, nothing owed" is exact. We do NOT write the header —
        // no claim — and a subr has no Lisp children to trace
        // (`trace_veclike`'s Subr arm is empty; `name`/`sym_id` are interner
        // ids, not Values; `update_static_subr_object_entry`'s in-place
        // rewrites touch function/arity metadata only). The `type_tag` read
        // is construction-immutable, same read discipline as the string
        // arm's interval word.
        if unsafe { (*ptr).type_tag } == VecLikeType::Subr {
            job.subr_dropped.fetch_add(1, Ordering::Relaxed);
            return true;
        }
        return false;
    }
    false
}

impl ClaimExtension for EnabledClaims {
    type Symbols = SymbolMarkBits;

    #[inline]
    unsafe fn try_mark<const MAJOR: bool>(
        &self,
        ptr: *const VecLikeHeader,
        job: &ConcurrentClaimJob,
        gray: &mut MarkStack,
        logs: &mut EnabledWorkerMarkLogs,
    ) -> Option<bool> {
        let addr = ptr as usize;
        let base = addr & !(OBJECT_PAGE_ALIGN - 1);
        if let Some(hashes) = &self.hashes {
            // Exact snapshot-map ownership before any Box header read.
            // Ineligible weak/pending, mapped and post-start owners miss this
            // map and remain on the ordinary mutator-side defer path.
            if let Some(entry) = hashes.get(addr) {
                if unsafe { (*ptr).gc.black_by_generation(job.scope()) } {
                    return Some(true);
                }
                #[cfg(any(test, feature = "test-support"))]
                concurrent_hash_before_claim_hook_for_test();
                // Reader admission precedes the header claim. A first writer
                // may defer an unread table, but never an already claimed one.
                let Some(mut reader) = hashes.lock_reader(entry) else {
                    return Some(!entry.is_deferred());
                };
                if unsafe { (*ptr).gc.mark_claim_at(job.parity) } {
                    self.hash_claimed
                        .as_ref()
                        .expect("Tier-H snapshot requires a cycle counter")
                        .fetch_add(1, Ordering::Relaxed);
                    // SAFETY: `ptr` is a live heap object just claimed by this collector worker.
                    unsafe { logs.note_promotion::<MAJOR>(ptr.cast()) };
                    // Complete this snapshot scan even if stop arrives now:
                    // a claimed header cannot be sent back for retracing.
                    #[cfg(any(test, feature = "test-support"))]
                    let mut first_word = true;
                    unsafe {
                        reader.scan(|child| {
                            logs.queue_snapshot_child(child, gray);
                            #[cfg(any(test, feature = "test-support"))]
                            if first_word {
                                first_word = false;
                                concurrent_hash_scan_hook_for_test();
                            }
                        });
                    }
                }
                reader.finish();
                return Some(true);
            }
        }
        {
            // A class page hit is both the ownership and subtype proof.
            // Never inspect a live allocator bitmap or a payload on a miss.
            if let Some(class) = self.leaves.leaf_class(&job.pages, addr) {
                let stride = match class {
                    ChunkClass::Marker => <MarkerObj as PagedObject>::SLOT_BYTES,
                    ChunkClass::Bignum => <BignumObj as PagedObject>::SLOT_BYTES,
                    ChunkClass::SymbolWithPos => <SymbolWithPosObj as PagedObject>::SLOT_BYTES,
                    ChunkClass::BoolVector => <BoolVectorObj as PagedObject>::SLOT_BYTES,
                    _ => unreachable!("leaf snapshot returned a non-leaf class"),
                };
                debug_assert_eq!((addr - base) % stride, 0, "misaligned leaf page value");
                if unsafe { (*ptr).gc.black_by_generation(job.scope()) } {
                    return Some(true);
                }
                if unsafe { (*ptr).gc.mark_claim_at(job.parity) } {
                    self.leaf_claimed
                        .as_ref()
                        .expect("enabled leaf claims require a cycle counter")
                        .fetch_add(1, Ordering::Relaxed);
                    // SAFETY: `ptr` is a live heap object just claimed by this collector worker.
                    unsafe { logs.note_promotion::<MAJOR>(ptr.cast()) };
                    if class == ChunkClass::SymbolWithPos {
                        // These fields have no post-publication setter. A
                        // fresh claim excludes births at this cycle parity:
                        // construction happened before the start handshake
                        // and channel publication. Failed claims never read
                        // payloads, including reused slots born black.
                        let object = ptr as *const SymbolWithPosObj;
                        logs.queue_snapshot_child(unsafe { (*object).sym }, gray);
                        logs.queue_snapshot_child(unsafe { (*object).pos }, gray);
                    }
                    // Marker chains, bignum limb buffers, and bool-vector bit
                    // words are mutable host state with no Lisp children: do
                    // not read any of them here.
                }
                return Some(true);
            }
        }
        None
    }
}

/// The background concurrent-mark loop (Phase 5). Runs on the "neovm-gc" thread
/// with no `&mut TaggedHeap`: it marks conses via atomic block-bitmap ops +
/// atomic car/cdr loads, claims the kinds the claim dispatcher recognizes
/// (`concurrent_try_mark_owned` — e.g. owned interval-free strings, mark-only,
/// zero children) via their atomic header mark bit,
/// and defers every other non-cons (and non-owned conses) to the mutator's
/// stop-the-world termination. Loops draining its local gray queue and the
/// shared SATB buffer until both are empty and the mutator asks it to stop.
/// GC-thread child enumeration for ONE mapped veclike (first partition
/// cycle). Mirrors `trace_veclike`'s atomic reads, routing children like the
/// obarray/cons scans: span-inside children drop (the flat scans cover every
/// mapped object), symbols dedup into `deferred`, young heap values go
/// through the claim dispatcher. Kinds with mutator-only side effects
/// (hash tables) defer the whole OBJECT to the termination.
fn concurrent_trace_mapped_veclike<const MAJOR: bool, const SYMBOLS: bool, E: ClaimExtension>(
    snapshot: &MappedVeclikeScanSnapshot,
    job: &mut ConcurrentMarkJob,
    extension: &E,
    seen_symbols: &mut FxHashSet<usize>,
    logs: &mut WorkerMarkLogs<E::Symbols>,
) {
    let route = |child: TaggedValue,
                 job: &mut ConcurrentMarkJob,
                 seen_symbols: &mut FxHashSet<usize>,
                 logs: &mut WorkerMarkLogs<E::Symbols>| {
        if child.is_cons() {
            let addr = child.gc_cons_ptr() as usize;
            if !job.claims.is_mapped_addr(addr) {
                // SAFETY: `child` was scanned from this active cycle's live snapshot.
                unsafe { job.gray.push(child) };
            }
        } else if child.is_bare_symbol() {
            if SYMBOLS {
                logs.note_symbol(child);
            } else if seen_symbols.insert(child.bits()) {
                // SAFETY: `child` is a bare symbol scanned in this active cycle.
                logs.deferred.push(unsafe { MarkWord::of(child) });
            }
        } else if child.is_heap_object()
            && !concurrent_try_mark_owned_with_symbols::<MAJOR, SYMBOLS, E>(
                child,
                &job.claims,
                extension,
                &mut job.gray,
                logs,
            )
        {
            // SAFETY: `child` stays live through this cycle until termination.
            logs.deferred.push(unsafe { MarkWord::of(child) });
        }
    };
    // SAFETY: stopped-start capture admitted these same-heap initialized
    // spans. The owning job retains the image and every required backing
    // until this worker joins or the heap conservatively abandons storage.
    // Concurrent slot writes follow atomic pointee publication; no mutable
    // storage enum or growable live Vec header is borrowed here.
    unsafe {
        snapshot.scan(|item| match item {
            MappedVeclikeScanItem::Child(value) => route(value, job, seen_symbols, logs),
            MappedVeclikeScanItem::Deferred(owner) => {
                // Direct push bypasses the dispatcher, so its first-cycle
                // dump-child shortcut cannot discard termination-only owners.
                logs.deferred.push(owner);
            }
        })
    };
}

/// Execute a concurrent mark job on the collector worker thread.
///
/// # Safety
/// `job` must have been captured at a world-stopped start handshake for a live
/// heap whose blocks, pages, and snapshots remain retained until join, and all
/// words in `job.gray` and `job.satb` must belong to that heap and stay live
/// through start-of-cycle roots, marks, and barriers.
pub(super) unsafe fn run_concurrent_mark(heap: HeapIdentity, job: ConcurrentMarkJob) {
    // SAFETY: upheld by caller contract.
    unsafe { run_concurrent_mark_with_reclaim(heap, None, job) };
}

pub(super) unsafe fn run_concurrent_mark_with_reclaim(
    heap: HeapIdentity,
    reclaim: Option<&std::sync::Arc<super::qsbr_reclaim::ReclaimRegistry>>,
    job: ConcurrentMarkJob,
) {
    if job.claims.major {
        // SAFETY: upheld by caller contract.
        unsafe {
            run_concurrent_mark_impl::<true, true, LegacyClaims>(heap, reclaim, job, LegacyClaims)
        };
    } else {
        // SAFETY: upheld by caller contract.
        unsafe {
            run_concurrent_mark_impl::<false, false, LegacyClaims>(heap, reclaim, job, LegacyClaims)
        };
    }
}

/// Execute an enabled-mode concurrent mark job on the collector worker thread.
///
/// # Safety
/// Same world-stopped start-handshake liveness and retention contract as
/// [`run_concurrent_mark`], including the enabled leaf/hash snapshots in
/// `job.claims`.
pub(super) unsafe fn run_concurrent_mark_enabled(
    heap: HeapIdentity,
    job: EnabledConcurrentMarkJob,
) {
    // SAFETY: upheld by caller contract.
    unsafe { run_concurrent_mark_enabled_with_reclaim(heap, None, job) };
}

pub(super) unsafe fn run_concurrent_mark_enabled_with_reclaim(
    heap: HeapIdentity,
    reclaim: Option<&std::sync::Arc<super::qsbr_reclaim::ReclaimRegistry>>,
    job: EnabledConcurrentMarkJob,
) {
    // ON requires transitive bare-symbol handoff even in GEN0. This election
    // happens once, outside every classification and child-routing loop.
    if job.job.claims.major {
        // SAFETY: upheld by caller contract.
        unsafe {
            run_concurrent_mark_impl::<true, true, EnabledClaims>(
                heap, reclaim, job.job, job.claims,
            )
        };
    } else {
        // SAFETY: upheld by caller contract.
        unsafe {
            run_concurrent_mark_impl::<false, true, EnabledClaims>(
                heap, reclaim, job.job, job.claims,
            )
        };
    }
}

#[inline(always)]
fn route_snapshot_child<const MAJOR: bool, const SYMBOLS: bool, E: ClaimExtension>(
    child: TaggedValue,
    job: &mut ConcurrentMarkJob,
    extension: &E,
    logs: &mut WorkerMarkLogs<E::Symbols>,
) {
    if <E::Symbols as WorkerSymbolMarks>::ENABLED {
        if child.is_cons() {
            // SAFETY: `child` was scanned from this active cycle's live snapshot.
            unsafe { job.gray.push(child) };
        } else if child.is_heap_object() {
            if !concurrent_try_mark_owned_with_symbols::<MAJOR, SYMBOLS, E>(
                child,
                &job.claims,
                extension,
                &mut job.gray,
                logs,
            ) {
                // SAFETY: `child` stays live through this cycle until termination.
                logs.deferred.push(unsafe { MarkWord::of(child) });
            }
        } else if SYMBOLS {
            logs.note_symbol(child);
        }
    } else {
        // The original OFF snapshot route, including its immediate deferral.
        if SYMBOLS && logs.note_symbol(child) {
            return;
        }
        if child.is_cons() {
            // SAFETY: `child` was scanned from this active cycle's live snapshot.
            unsafe { job.gray.push(child) };
        } else if !concurrent_try_mark_owned_with_symbols::<MAJOR, SYMBOLS, E>(
            child,
            &job.claims,
            extension,
            &mut job.gray,
            logs,
        ) {
            // SAFETY: `child` stays live through this cycle until termination.
            logs.deferred.push(unsafe { MarkWord::of(child) });
        }
    }
}

unsafe fn run_concurrent_mark_impl<const MAJOR: bool, const SYMBOLS: bool, E: ClaimExtension>(
    heap: HeapIdentity,
    reclaim: Option<&std::sync::Arc<super::qsbr_reclaim::ReclaimRegistry>>,
    mut job: ConcurrentMarkJob,
    extension: E,
) {
    // Test fence, before the non-interruptible scans and before the QSBR
    // pin. Stop must wake it: `finish_concurrent_mark` joins this thread.
    #[cfg(any(test, feature = "test-support"))]
    marker_fence::park(&job.stop);
    // Register the concurrent marker with always-on QSBR/epoch reclamation
    // BEFORE its first backing load (R1a / R1b), and pin across snapshot scans
    // and active mark quanta. Dropping `marker_reclaim` before `job.exited.send`
    // unpins and unregisters cleanly before final remark completes.
    let mut marker_reclaim = reclaim.map(|reg| {
        let mut p = reg.register_concurrent_marker();
        p.enter_pin();
        p
    });
    let mut logs = WorkerMarkLogs::<E::Symbols>::default();
    use std::sync::atomic::Ordering;
    // LOAD-BEARING ORDER (task 01, vector-header claims): both start-snapshot
    // scans run TO COMPLETION *before* the stop-interruptible gray drain.
    //
    // The claim arm handles a page vector entirely on this thread, so the
    // termination's `mark_value` never re-traces its CURRENT backing — a
    // claimed vector's children are covered ONLY IF the Tier-B backing scan
    // actually enumerated the snapshot backings this cycle. Under the old
    // defer-everything design the scans could be skipped on an early stop
    // (aggressive pacing joins the mark after a few drain quanta — e.g.
    // gc_threshold=1) because every discovered veclike was re-traced at the
    // STW termination anyway; with claims that safety net is gone, and a
    // skipped scan is a swept-while-live child (the vm_mapatoms SIGSEGV:
    // the compat ObarrayObj living only in a claimed obarray-vector's slot).
    // Scanning first guarantees the enumeration for every cycle that can
    // claim; the added stop latency is the O(entries) scan itself (tens of
    // µs at profiled sizes), comparable to a few drain quanta. The obarray
    // scan is hoisted with it for the same reason: symbol cells can hold
    // claimable values whose children only the scan would surface.
    //
    // Stage 1b CONCURRENT OBARRAY SCAN: scan the start-captured symbol
    // cells ONCE per cycle, feeding each heap child into `gray` (conses) /
    // the claim dispatcher / `deferred`, exactly like the cons-drain branch
    // below; the drain then walks the transitive children to a fixpoint.
    if let Some(snap) = job.obarray.take() {
        // SAFETY: this cycle's sole marker (worker or inline requester) owns
        // the scan; `snap` was captured at its world-stopped start
        // handshake; its chunk + seq pointers address the live, non-moving
        // obarray storage, retained through this job's completion.
        unsafe {
            if SYMBOLS {
                // This API only widens the child filter to include Symbols;
                // promotion still uses the independent MAJOR policy.
                snap.scan_for_major(|child| {
                    route_snapshot_child::<MAJOR, SYMBOLS, E>(
                        child, &mut job, &extension, &mut logs,
                    )
                });
            } else {
                snap.scan(|child| {
                    route_snapshot_child::<MAJOR, SYMBOLS, E>(
                        child, &mut job, &extension, &mut logs,
                    )
                });
            }
        }
    }
    // Stage 2 Tier B CONCURRENT VECTOR SCAN: trace the snapshotted vector
    // backings ONCE per cycle, routing children exactly as above.
    if let Some(snap) = job.vectors.take() {
        // SAFETY: this cycle's sole marker (worker or inline requester) owns
        // the scan; `snap` was captured at its world-stopped start
        // handshake; each entry's base/len addresses a live, immutable backing
        // (Mapped dump or retired-on-write Owned buffer) retained until join.
        unsafe {
            if SYMBOLS {
                snap.scan_for_major(|child| {
                    route_snapshot_child::<MAJOR, SYMBOLS, E>(
                        child, &mut job, &extension, &mut logs,
                    )
                });
            } else {
                snap.scan(|child| {
                    route_snapshot_child::<MAJOR, SYMBOLS, E>(
                        child, &mut job, &extension, &mut logs,
                    )
                });
            }
        }
    }
    // FIRST PARTITION CYCLE: scan stopped-start mapped backing descriptors
    // (see the job-field safety envelope; unsafe mutable backings defer).
    if let Some(snapshot) = job.mapped_veclikes.take() {
        let mut seen_symbols: FxHashSet<usize> = FxHashSet::default();
        concurrent_trace_mapped_veclike::<MAJOR, SYMBOLS, E>(
            &snapshot,
            &mut job,
            &extension,
            &mut seen_symbols,
            &mut logs,
        );
    }
    // FIRST PARTITION CYCLE: flat scan of the mapped cons ranges — the
    // concurrent replacement for `seed_all_mapped_children`'s cons half (the
    // 76%-of-image bulk). Children route exactly like the obarray/vector
    // scans; span-inside children drop at the dispatcher / the drain's cons
    // arm. Runs to completion before the stop-interruptible drain for the
    // same claim-coverage reason as the snapshots above.
    if let Some(ranges) = job.mapped_cons_ranges.take() {
        // Symbols route through `deferred` (mutator-side `mark_symbol`), but
        // undeduplicated the image floods it — nil alone is half the cdrs.
        // The mutator's `marked_symbols` set IS the dedup; mirror it locally.
        let mut seen_symbols: FxHashSet<usize> = FxHashSet::default();
        for (start_addr, len) in ranges {
            let start = start_addr as *const ConsCell;
            for i in 0..len {
                // Safety: the range addresses a live, immutable, process-
                // lifetime pdump mapping; cons slots are atomic (Phase 1).
                let cell = unsafe { start.add(i) };
                let car = unsafe { (*cell).load_car() };
                let cdr = unsafe { (*cell).load_cdr() };
                for child in [car, cdr] {
                    if child.is_cons() {
                        // Most children of image conses are image conses;
                        // dropping them here (the drain arm would skip them
                        // anyway) keeps ~2x the image size out of the queue.
                        let addr = child.gc_cons_ptr() as usize;
                        if !job.claims.is_mapped_addr(addr) {
                            // SAFETY: `child` was scanned from this cycle's live dump conses.
                            unsafe { job.gray.push(child) };
                        }
                    } else if child.is_bare_symbol() {
                        // Deduped symbol hand-off: `mark_symbol` is
                        // mutator-only, and an uninterned dumped symbol is
                        // reachable only through image data, so each UNIQUE
                        // symbol must reach the termination exactly once.
                        if SYMBOLS {
                            logs.note_symbol(child);
                        } else if seen_symbols.insert(child.bits()) {
                            // SAFETY: `child` is a bare symbol scanned in this active cycle.
                            logs.deferred.push(unsafe { MarkWord::of(child) });
                        }
                    } else if child.is_heap_object() {
                        // Same filter as `mark_or_push_child`: immediates
                        // (fixnums, chars) carry nothing to mark — routing
                        // them into `deferred` flooded the first termination
                        // with ~118K no-op entries.
                        if !concurrent_try_mark_owned_with_symbols::<MAJOR, SYMBOLS, E>(
                            child,
                            &job.claims,
                            &extension,
                            &mut job.gray,
                            &mut logs,
                        ) {
                            // SAFETY: `child` stays live through this cycle until termination.
                            logs.deferred.push(unsafe { MarkWord::of(child) });
                        }
                    }
                }
            }
        }
    }
    // Task #7 stage 2a (Fix B): how many gray items are processed between
    // `stop` polls. Small enough that a stop request interrupts a long drain
    // within ~tens of µs; large enough that the Acquire load is amortized to
    // nothing against the per-item marking work.
    pub(super) const STOP_CHECK_QUANTUM: usize = 512;
    let mut since_stop_check = 0usize;
    'mark: loop {
        // Drain the local gray worklist (GC-thread-owned; no sharing).
        // SAFETY: this is the concurrent marker thread inside an active cycle;
        // queued words stay live through start-of-cycle roots, marks, and barriers.
        while let Some(val) = unsafe { job.gray.pop() } {
            // Fix B: react to a stop request at a bounded quantum instead of
            // only between full drains. Any remaining gray work is handed to
            // the mutator below exactly like `deferred`: the termination fold
            // pushes it into the STW gray queue, whose full `mark_value` drain
            // handles every value kind (it already receives non-owned conses
            // and every non-cons via `deferred`), so no marking is lost — the
            // residual work moves to the already-stopped-and-waiting mutator.
            since_stop_check += 1;
            if since_stop_check >= STOP_CHECK_QUANTUM {
                since_stop_check = 0;
                // Refresh marker's QSBR epoch at chunk boundaries so long
                // concurrent marks do not stall byte-only COW reclamation
                // (R1d / R1g: queued `RetireTraceDescriptor`s retain their
                // own cycle-scoped trace leases independently of chunk pins).
                if let Some(p) = marker_reclaim.as_mut() {
                    // SAFETY: chunk boundary between gray-queue pops; no raw
                    // backing pointers are live in marker frames here.
                    let mut safepoint = unsafe {
                        super::qsbr_reclaim::QsbrSafepointScope::assume_no_live_backing_ptrs()
                    };
                    p.refresh_epoch_at_safepoint(&mut safepoint);
                }
                if job.stop.load(Ordering::Acquire) {
                    // SAFETY: `val` was just popped from `job.gray` in this cycle.
                    unsafe { job.gray.push(val) }; // not processed yet — hand it back too
                    break 'mark;
                }
            }
            if !<E::Symbols as WorkerSymbolMarks>::ENABLED && SYMBOLS && logs.note_symbol(val) {
                continue;
            }
            if val.is_cons() {
                let ptr = val.gc_cons_ptr();
                let addr = ptr as usize;
                if job.claims.is_mapped_addr(addr) {
                    continue; // dump cons: permanent black, children via remembered set
                }
                if !job.claims.pages.contains(ChunkClass::Cons, addr) {
                    // Mapped (non-dump) or new-block cons — let the mutator's
                    // termination mark it through the full `mark_value` path.
                    // SAFETY: `val` stays live through this cycle until termination.
                    logs.deferred.push(unsafe { MarkWord::of(val) });
                    continue;
                }
                if unsafe { atomic_mark_owned_cons_ptr(ptr) } {
                    // cdr-chasing loop (GNU `mark_object`): mark a list spine
                    // inline instead of round-tripping every cell through the
                    // gray worklist. Each chased cell counts toward the stop
                    // quantum; on quantum the unmarked tail goes back to gray
                    // so the outer loop's stop check stays bounded.
                    let mut ptr = ptr;
                    loop {
                        let car = unsafe { (*ptr).load_car() };
                        let cdr = unsafe { (*ptr).load_cdr() };
                        logs.queue_child::<SYMBOLS>(car, &mut job.gray);
                        if !cdr.is_cons() {
                            logs.queue_child::<SYMBOLS>(cdr, &mut job.gray);
                            break;
                        }
                        since_stop_check += 1;
                        if since_stop_check >= STOP_CHECK_QUANTUM {
                            // SAFETY: `cdr` is a live child read from an owned cons in this cycle.
                            unsafe { job.gray.push(cdr) };
                            break;
                        }
                        let cptr = cdr.gc_cons_ptr();
                        let caddr = cptr as usize;
                        if job.claims.is_mapped_addr(caddr) {
                            break; // dump cons: permanent black
                        }
                        if !job.claims.pages.contains(ChunkClass::Cons, caddr) {
                            // SAFETY: `cdr` stays live through this cycle until termination.
                            logs.deferred.push(unsafe { MarkWord::of(cdr) });
                            break;
                        }
                        if !unsafe { atomic_mark_owned_cons_ptr(cptr) } {
                            break; // already marked (shared tail)
                        }
                        ptr = cptr;
                    }
                }
            } else if val.is_heap_object() {
                // Claim dispatcher first: the kinds it recognizes (e.g. an
                // owned, interval-free string — mark-only, zero Lisp
                // children; a page bytecode — claim + children gray-pushed
                // right back onto this worklist) are fully handled right
                // here. Everything it refuses — veclikes whose backing the
                // mutator may reallocate, and interval-bearing or mapped
                // strings, which need the mutator's `mark_value` — is
                // deferred to the STW termination.
                if concurrent_try_mark_owned_with_symbols::<MAJOR, SYMBOLS, E>(
                    val,
                    &job.claims,
                    &extension,
                    &mut job.gray,
                    &mut logs,
                ) {
                    continue;
                }
                // SAFETY: `val` stays live through this cycle until termination.
                logs.deferred.push(unsafe { MarkWord::of(val) });
            } else if <E::Symbols as WorkerSymbolMarks>::ENABLED && SYMBOLS {
                logs.note_symbol(val);
            }
        }
        // Drain any queued `RetireTraceDescriptor`s (R1g: Value-bearing COW
        // backings > 256 slots replaced during `ConcurrentRunning`), feeding
        // their children into this cycle's mark worklist and discharging each
        // descriptor's trace lease.
        let drained_descriptors = reclaim.map_or(0, |reg| {
            reg.drain_trace_descriptors(|child| {
                route_snapshot_child::<MAJOR, SYMBOLS, E>(child, &mut job, &extension, &mut logs);
            })
        });
        // Fold the mutator's SATB log (overwritten children) into gray.
        let batch = job.satb.take_all().unwrap();
        if batch.is_empty() && drained_descriptors == 0 {
            // Tentatively drained. Advertise done; exit if the mutator asked.
            // Only this worker writes done during a job. A repeated idle pass
            // can read it without taking ownership of the mutator-polled line.
            if !job.done.load(Ordering::Relaxed) {
                job.done.store(true, Ordering::Release);
            }
            if job.stop.load(Ordering::Acquire) {
                break 'mark;
            }
            // Drop marker's per-chunk QSBR pin while parked idle so reclamation
            // of byte-only backings and discharged entries never waits on idle
            // naps; queued `RetireTraceDescriptor`s retain their trace leases.
            if let Some(p) = marker_reclaim.as_mut() {
                p.exit_pin();
            }
            // Idle wait — short enough to react to new SATB quickly, long
            // enough not to peg a core. Fix B: interruptible — re-check `stop`
            // UNDER the wake lock before waiting: `join_concurrent_mark`
            // stores `stop` first and only then locks+notifies, so either the
            // flag is visible here (skip the wait) or this thread is already
            // waiting when the notify lands — a wakeup cannot be lost. The
            // timeout keeps the old 100us cadence as the SATB pickup backstop
            // (SATB pushes do not notify).
            {
                let (lock, cvar) = &*job.wake;
                let guard = lock.lock().unwrap();
                if !job.stop.load(Ordering::Acquire) {
                    let _ = cvar
                        .wait_timeout(guard, std::time::Duration::from_micros(100))
                        .unwrap();
                }
            }
            if let Some(p) = marker_reclaim.as_mut() {
                p.enter_pin();
            }
        } else {
            if job.done.load(Ordering::Relaxed) {
                job.done.store(false, Ordering::Release);
            }
            for chunk in batch {
                job.gray.extend_words(chunk.into_words());
            }
        }
    }
    // Unpin and unregister the marker's QSBR slot before handing off the
    // completion result to final remark.
    drop(marker_reclaim);
    // Fix B: residual local gray (a mid-drain stop) joins the deferred
    // handoff; the termination fold routes both through the STW `mark_value`
    // drain. Empty on the normal (idle-stop) path.
    if !job.gray.is_empty() {
        logs.deferred.extend(job.gray.drain_words());
    }
    // Every exit, including either stop quantum, retains the owned logs.
    // No heap/snapshot access follows this handoff.
    // SAFETY: `logs.{deferred, promo, symbols}` were accumulated solely by
    // this worker from live start-handshake state of `heap` and stay retained
    // until `heap`'s coordinator joins on `job.exited`.
    let result =
        unsafe { ConcurrentMarkResult::from_parts(heap, logs.deferred, logs.promo, logs.symbols) };
    let _ = job.exited.send(result);
}

/// Set the thread-local tagged heap pointer from the heap's provenance root.
///
/// `root` must be a copy of the allocation's single root raw pointer (see
/// [`super::AliasableBox`]), not a pointer derived from a `&mut` borrow of the
/// heap. The TLS slot hands the pointer back out to `with_tagged_heap`, so it
/// must remain valid across every other access path the owner takes; a
/// `&mut`-derived tag is popped by the owning `&mut`'s next use (Stacked
/// Borrows) or disabled by it (Tree Borrows).
///
/// All production installers use this form. Root-owning test fixtures use it
/// too; the legacy borrow installer is restricted to test builds.
///
/// # Safety
///
/// `root` is the allocation's [`super::AliasableBox`] root, and the caller
/// is the owner installing or resuming that heap on this thread. The root
/// stays live until it is cleared or replaced: every later `with_tagged_heap`
/// dereferences it. No reference into the heap is live during the call,
/// because mirror refresh forms a `&mut` from the root. Construct, pdump,
/// world activation and resume, the gc-thread fallback, and the facade
/// marker all use this one function. There is no second installer.
#[doc(hidden)]
pub unsafe fn set_tagged_heap_root(root: std::ptr::NonNull<TaggedHeap>) {
    // SAFETY: the caller supplies the live allocation's root pointer.
    if !tagged_heap_is_current(unsafe { root.as_ref() }) {
        super::super::collection_reads::reset_recent_reads_for_heap_installation();
    }
    // Attach before deriving the temporary heap loan used by mirror refresh.
    unsafe { attach_store_protocol(root) };
    TAGGED_HEAP.with(|h| h.set(root.as_ptr()));
    // The mirrors below need a `&mut`. Deriving it from the root (rather than
    // from a caller's borrow) is what leaves the stored root tag intact: a
    // sibling reborrow pops only its predecessor, never the root itself.
    // SAFETY: the root is live and the caller has exclusive access to the
    // heap at installation time; no TLS-derived access is live here.
    unsafe { sync_heap_tls_mirrors(root.as_ptr()) };
}

/// Legacy borrow installer for test fixtures awaiting TestHeap migration.
///
/// The stored child pointer cannot survive sibling owner/root accesses, and
/// mirror synchronization can itself invalidate it. New fixtures must own an
/// AliasableBox root and install with `set_tagged_heap_root` (use TestHeap).
/// Restrict this legacy surface to unit-test builds while that inventory is
/// migrated; no production or integration-test caller can use it.
#[cfg(any(test, feature = "test-support"))]
pub fn set_tagged_heap(heap: &mut TaggedHeap) {
    let target = heap as *mut TaggedHeap;
    refuse_if_foreign_heap_installed(target, heap.tagged_heap_identity());
    if !tagged_heap_is_current(heap) {
        super::super::collection_reads::reset_recent_reads_for_heap_installation();
    }
    // Legacy tests retain their existing borrow-derived heap contract.
    unsafe { attach_store_protocol(std::ptr::NonNull::from(&mut *heap)) };
    TAGGED_HEAP.with(|h| h.set(target));
    unsafe { sync_heap_tls_mirrors(target) };
}

/// Refresh the per-heap TLS mirrors after the allocation slot was stored.
unsafe fn sync_heap_tls_mirrors(root: *mut TaggedHeap) {
    // End each heap loan before an observation-owner access can resolve its
    // inline home through the saved allocation root. Never reuse a sibling
    // &mut heap loan across those accesses.
    let (owner, dump) = {
        let heap = unsafe { &*root };
        (
            heap._satb_layout_reserve.observations().clone(),
            heap.collection_dump_window(),
        )
    };
    owner.install(dump);
    let observed = super::super::collection_reads::compiled_observation_gate(dump);
    {
        let heap = unsafe { &mut *root };
        TAGGED_HEAP_ID.with(|identity| identity.set(Some(heap.tagged_heap_identity())));
        TAGGED_HEAP_WRITE_TRACKING_MODE.with(|mode| mode.set(heap.write_tracking_mode()));
        TAGGED_HEAP_PARTITION_ACTIVE.with(|p| p.set(heap.partition_dump));
        TAGGED_HEAP_CONCURRENT_ACTIVE.with(|c| c.set(heap.concurrent_mark_running()));
        TAGGED_HEAP_CONCURRENT_HASH_ACTIVE.with(|active| {
            active.set(
                heap.concurrent_mark_running()
                    && heap.concurrent_claims()
                    && heap.concurrent_hash_snapshot().is_some(),
            );
        });
        TAGGED_HEAP_DUMP_SPAN.with(|s| s.set((heap.dump_addr_lo, heap.dump_addr_hi)));
        let window = heap.barrier_window();
        heap.set_compiled_barrier_window(window, observed);
        TAGGED_HEAP_BARRIER_WINDOW.with(|w| w.set(window));
        TAGGED_HEAP_CONS_BARRIER_WINDOW.with(|w| w.set(heap.cons_barrier_window(window)));
        // This is the legitimate current loan, not the retained sibling root.
        let store = unsafe { heap.store.assume_init_ref() };
        store.publish_windows(heap.cons_barrier_window(window), window);
        store.publish_itu_engaged(heap.is_itu_cons_engaged());
        heap.current_mutator_gc_mut().remembered_cache.fill(0);
    }
    clear_barrier_cache(&TAGGED_HEAP_SATB_CACHE);
}

/// Clear the carrier's heap-pointer TLS after a retired job (peer review,
/// condition 1: defence in depth).
///
/// The World's heap stays alive; only this OS thread's slot and its hot-path
/// mirrors are reset to their fresh values. The next job's `new_green_owner`
/// installs the heap again, and the debug assertion at job start proves the
/// slot was empty, so a read before that install faults deterministically
/// instead of following a stale but plausible pointer.
///
/// # Safety
///
/// 1. No live active `Context` remains evaluating on this OS thread (owner
///    state and carried World state have already been stowed or retired).
///    Clearing a live `Context`'s slot allows a subsequent constructor or
///    loader to install a foreign heap and turn the cleared `Context` dormant
///    (rt A3).
/// 2. No loan or reference derived from the TLS slot is live on this thread.
/// 3. Store-protocol / deferred-reset lifecycle obligation: unlike
///    [`clear_tagged_heap_if_installed`], this clears only the carrier's
///    heap-pointer slot and hot-path mirrors — it does **not** call
///    `detach_store_protocol()`, `clear_installed_store_heap()`, or
///    `reset_recent_reads_for_heap_installation()`. The caller must ensure
///    carrier stow and deferred `reset_carrier_tls()` uphold those invariants
///    before any subsequent job runs on this carrier.
#[doc(hidden)]
pub unsafe fn clear_carrier_heap_tls() {
    TAGGED_HEAP.with(|slot| slot.set(std::ptr::null_mut()));
    TAGGED_HEAP_ID.with(|slot| slot.set(None));
    TAGGED_HEAP_WRITE_TRACKING_MODE.with(|slot| slot.set(WriteTrackingMode::Disabled));
    TAGGED_HEAP_PARTITION_ACTIVE.with(|slot| slot.set(false));
    TAGGED_HEAP_CONCURRENT_ACTIVE.with(|slot| slot.set(false));
    TAGGED_HEAP_CONCURRENT_HASH_ACTIVE.with(|slot| slot.set(false));
    TAGGED_HEAP_DUMP_SPAN.with(|slot| slot.set((usize::MAX, 0)));
    TAGGED_HEAP_BARRIER_WINDOW.with(|slot| slot.set(BarrierWindow::NONE));
    TAGGED_HEAP_CONS_BARRIER_WINDOW.with(|slot| slot.set(BarrierWindow::NONE));
    clear_barrier_cache(&TAGGED_HEAP_SATB_CACHE);
}

/// Whether this carrier may start a Lisp job with its current heap slot
/// (job-prologue and park-reset debug assertion).
///
/// The slot must be empty: a stale World heap from the previous owner is the
/// use-after-free the carrier reset exists to prevent. Test builds add one
/// harness exception: reading lazily initialized TLS while no heap is
/// installed allocates the per-thread test fallback heap, and that heap is
/// not a stale owner heap. The strict release behaviour stays "null only".
///
/// Unconditional so the `debug_assert!` that calls it also type-checks in a
/// release build (the macro compiles its expression there and only folds the
/// check away).
#[inline(always)]
#[doc(hidden)]
pub fn carrier_heap_is_acceptable_for_job_start() -> bool {
    let ptr = TAGGED_HEAP.with(|slot| slot.get());
    if ptr.is_null() {
        return true;
    }
    #[cfg(any(
        any(test, feature = "test-support"),
        feature = "test-thread-fallback-heap"
    ))]
    {
        // Only an ARMED fallback is acceptable: an unarmed process keeps the
        // production rule even when the feature is compiled in.
        if !test_fallback_enabled() {
            return false;
        }
        TEST_FALLBACK_TAGGED_HEAP.with(|fb| {
            fb.borrow()
                .as_ref()
                .is_some_and(|leak| leak.get().root().as_ptr() == ptr)
        })
    }
    #[cfg(not(any(
        any(test, feature = "test-support"),
        feature = "test-thread-fallback-heap"
    )))]
    {
        false
    }
}

/// Uninstall `heap` from this thread's allocation slot, if it is the heap
/// currently installed there.
///
/// `set_tagged_heap` stores a RAW pointer with no lifetime relationship to the
/// storage it names, so whoever owns that storage must uninstall it before
/// freeing it. Leaving a stale pointer behind is not merely untidy: the next
/// `with_tagged_heap` sees a non-null slot, skips the fallback path, and
/// allocates into freed memory — the object it hands back is already a
/// use-after-free, and the next heap to reuse that storage turns its header
/// into garbage.
///
/// Shared identity-checked TLS match predicate used by both foreign-heap
/// refusal and conditional TLS clearing so install and uninstall cannot drift.
///
/// When `expected_id` is `Some(id)`, both the raw pointer and `TAGGED_HEAP_ID`
/// must match (preventing same-address ABA reuse via `std::mem::replace` or
/// free/realloc). When `None`, matches by raw pointer alone without
/// dereferencing the heap (used by `clear_tagged_heap_root_if_installed` while
/// an exclusive collector loan is held).
#[inline]
fn slot_matches_heap(
    current: *mut TaggedHeap,
    target: *const TaggedHeap,
    expected_id: Option<usize>,
) -> bool {
    if current != (target as *mut TaggedHeap) {
        return false;
    }
    match expected_id {
        Some(id) => TAGGED_HEAP_ID
            .try_with(|slot| slot.get() == Some(id))
            .unwrap_or(false),
        None => true,
    }
}

/// The pointer and heap-identity (`TAGGED_HEAP_ID`) check makes this safe to
/// call unconditionally from a drop hook: an owner whose heap was already
/// displaced by a later `set_tagged_heap` (or a same-address `mem::replace`d
/// heap with a different identity) leaves the installed heap alone.
///
/// # Safety
///
/// 1. `heap` is the caller's own heap, on its owning thread.
/// 2. The owner becomes dormant: until its heap is reinstalled through the
///    refusing predicate (or dropped), no evaluation, allocation, collection,
///    or non-reactivating `Context` entry may run against the cleared heap.
/// 3. No loan or reference derived from the TLS slot is live.
#[doc(hidden)]
pub unsafe fn clear_tagged_heap_if_installed(heap: &TaggedHeap) {
    heap.detach_store_protocol();
    // SAFETY: caller upholds `clear_tagged_heap_root_matching`'s contract,
    // `detach_store_protocol()` detached `heap`'s store protocol above, and
    // passing `Some(heap.tagged_heap_identity())` prevents a same-address heap
    // with a different identity from clearing another live heap's TLS slot.
    unsafe {
        clear_tagged_heap_root_matching(
            std::ptr::NonNull::from(heap),
            Some(heap.tagged_heap_identity()),
        );
    }
}

/// Uninstall by address alone, without creating a heap reference. Admission
/// may hold an exclusive collector loan while clearing its root-derived TLS
/// alias; even a shared reference from that root would invalidate the loan.
/// This compares pointers and resets TLS mirrors, never dereferencing `root`.
///
/// # Safety
///
/// Same contract as [`clear_tagged_heap_if_installed`] (caller's own heap on
/// its owning thread, owner dormant until reinstalled through the refusing
/// predicate, no loan or reference derived from the TLS slot is live), plus
/// the store protocol for `root` must already be detached.
#[doc(hidden)]
pub unsafe fn clear_tagged_heap_root_if_installed(root: std::ptr::NonNull<TaggedHeap>) {
    // SAFETY: caller upholds the address-only uninstall contract above.
    unsafe { clear_tagged_heap_root_matching(root, None) };
}

unsafe fn clear_tagged_heap_root_matching(
    root: std::ptr::NonNull<TaggedHeap>,
    expected_id: Option<usize>,
) {
    let owned = root.as_ptr();
    let _ = TAGGED_HEAP.try_with(|h| {
        if slot_matches_heap(h.get(), owned, expected_id) {
            super::super::collection_reads::clear_installed_store_heap(owned);
            super::super::collection_reads::reset_recent_reads_for_heap_installation();
            h.set(std::ptr::null_mut());
            let _ = TAGGED_HEAP_ID.try_with(|identity| identity.set(None));
            let _ = TAGGED_HEAP_WRITE_TRACKING_MODE
                .try_with(|mode| mode.set(WriteTrackingMode::Disabled));
            let _ = TAGGED_HEAP_PARTITION_ACTIVE.try_with(|p| p.set(false));
            let _ = TAGGED_HEAP_CONCURRENT_ACTIVE.try_with(|c| c.set(false));
            let _ = TAGGED_HEAP_CONCURRENT_HASH_ACTIVE.try_with(|active| active.set(false));
            let _ = TAGGED_HEAP_DUMP_SPAN.try_with(|s| s.set((usize::MAX, 0)));
            let _ = TAGGED_HEAP_BARRIER_WINDOW.try_with(|w| w.set(BarrierWindow::NONE));
            let _ = TAGGED_HEAP_CONS_BARRIER_WINDOW.try_with(|w| w.set(BarrierWindow::NONE));
            let _ = TAGGED_HEAP_SATB_CACHE.try_with(|slots| {
                for slot in slots {
                    slot.set(0);
                }
            });
        }
    });
}

// SAFETY: caller supplies the allocation's stable provenance root, with no
// temporary heap reference retained across the protocol transfer.
unsafe fn attach_store_protocol(root: std::ptr::NonNull<TaggedHeap>) {
    let owner = unsafe { root.as_ref() }
        ._satb_layout_reserve
        .observations()
        .clone();
    let destination = unsafe { std::ptr::addr_of_mut!((*root.as_ptr()).store).cast() };
    unsafe { owner.attach(root, std::ptr::NonNull::new_unchecked(destination)) };
}

impl TaggedHeap {
    /// Whether any `CollectionReads` observation certificate (memo or pinned)
    /// or active capture is currently live against this heap's canonical
    /// `ObservationWorld`.
    #[cold]
    pub fn has_live_observation_certificates(&self) -> bool {
        self._satb_layout_reserve
            .existing_observations()
            .is_some_and(|owner| owner.has_live_certificates())
    }

    /// Whether any non-memo (`CertificateHolder::Pinned`) `CollectionReads`
    /// certificate or active capture is currently live against this heap's
    /// canonical `ObservationWorld`.
    #[cold]
    pub fn has_live_pinned_observation_certificates(&self) -> bool {
        self._satb_layout_reserve
            .existing_observations()
            .is_some_and(|owner| owner.has_live_pinned_certificates())
    }

    /// Breakdown of live `CollectionReads` certificates by holder class against
    /// this heap's canonical `ObservationWorld` for post-release structural
    /// diagnostics.
    #[cold]
    pub fn live_observation_certificate_holders(
        &self,
    ) -> crate::tagged::collection_reads::LiveCertificateHolders {
        self._satb_layout_reserve
            .existing_observations()
            .map_or_else(
                crate::tagged::collection_reads::LiveCertificateHolders::default,
                |owner| owner.live_certificate_holders(),
            )
    }

    /// Called through a legitimate loan before collector admission or Drop.
    /// Displaced heaps also retire their inline home before storage is freed.
    pub(super) fn detach_store_protocol(&self) {
        let Some(owner) = self._satb_layout_reserve.existing_observations() else {
            return;
        };
        // SAFETY: this loan addresses the current (possibly moved) heap.
        // An unattached heap does not read its uninitialized tail.
        unsafe { owner.detach(self.store.as_ptr()) };
    }

    /// Pair a temporary quiescent loan with restoration only when its serial
    /// allocation slot is still installed. Era admission clears that slot and
    /// deliberately stays detached until ordinary owner activation resumes.
    pub(super) fn restore_store_after_quiescent_loan(&mut self) {
        let root = TAGGED_HEAP.with(Cell::get);
        if !std::ptr::eq(root, self) {
            return;
        }
        let Some(owner) = self._satb_layout_reserve.existing_observations().cloned() else {
            return;
        };
        let window = self.barrier_window();
        let cons = self.cons_barrier_window(window);
        // SAFETY: root is the installed allocation provenance root; writing
        // uses this legitimate exclusive loan. The saved root is not read.
        unsafe {
            let destination = std::ptr::addr_of_mut!((*root).store).cast();
            owner.attach_via(
                std::ptr::NonNull::new_unchecked(root),
                self.store.as_mut_ptr(),
                std::ptr::NonNull::new_unchecked(destination),
            );
            let store = self.store.assume_init_ref();
            store.publish_windows(cons, window);
            store.publish_itu_engaged(self.is_itu_cons_engaged());
        }
    }

    /// Stable World-owned store protocol, retained by this heap's registry.
    /// Obtained on construction/activation, never selected from another World.
    pub(crate) fn store_state_root(
        &self,
    ) -> std::ptr::NonNull<super::super::collection_reads::StoreState> {
        self._satb_layout_reserve.observations().root()
    }
}

/// True when this thread has a tagged heap installed for allocation.
pub fn tagged_heap_is_installed() -> bool {
    TAGGED_HEAP.with(|h| !h.get().is_null())
}

/// Check the allocation view without reading the installed heap. A Context
/// moved to another thread may have left an inactive raw pointer here.
#[inline(always)]
#[doc(hidden)]
pub fn tagged_heap_is_current(heap: &TaggedHeap) -> bool {
    TAGGED_HEAP.with(|h| std::ptr::eq(h.get(), heap))
        && TAGGED_HEAP_ID.with(|identity| identity.get() == Some(heap.tagged_heap_identity()))
}

/// Entry guard of a `StoppedWorldProof` mint, held for the whole proof body.
///
/// - Refuses a mint inside a live `with_*_mut` mutation closure (GEN-5): the
///   closure holds a borrow into heap storage that a collector entry may move
///   or free.
/// - While held, the thread's TLS heap slot is null if it named this heap, so
///   a `with_tagged_heap` re-entry inside the body cannot mint a second
///   `&mut TaggedHeap` aliasing the body's borrow (production builds panic on
///   a null slot). The slot is restored on drop, including on unwind.
#[must_use = "the stopped-world entry guard must live for the proof body"]
pub(super) struct StoppedWorldEntry {
    suspended: Option<*mut TaggedHeap>,
}

impl StoppedWorldEntry {
    pub(super) fn enter(heap: &TaggedHeap) -> Self {
        crate::tagged::mutate::assert_no_heap_mut_closure();
        let suspended = tagged_heap_is_current(heap)
            .then(|| TAGGED_HEAP.with(|slot| slot.replace(std::ptr::null_mut())));
        Self { suspended }
    }
}

impl Drop for StoppedWorldEntry {
    fn drop(&mut self) {
        if let Some(ptr) = self.suspended {
            TAGGED_HEAP.with(|slot| slot.set(ptr));
        }
    }
}

/// Return the current thread's tagged heap identity, if one is installed.
///
/// This is used only for runtime side tables that must avoid retaining Lisp
/// objects from a different evaluator heap. GNU keeps those object references
/// inside ordinary GC-managed structures; the heap identity preserves that
/// ownership boundary for Neomacs side tables.
#[doc(hidden)]
pub fn current_tagged_heap_identity() -> Option<usize> {
    TAGGED_HEAP_ID.with(Cell::get)
}

/// Whether the heap installed on this thread is running a concurrent mark.
pub(crate) fn current_heap_concurrent_mark_active() -> bool {
    TAGGED_HEAP_CONCURRENT_ACTIVE
        .try_with(Cell::get)
        .unwrap_or(false)
}

/// Whether the allocation slot currently names the armed per-thread test
/// fallback heap, not a Context.
///
/// `Context::new` may replace that harness heap. It is not another live
/// Context. Production builds, and an unarmed test process, always answer
/// false: any installed pointer is then a real heap.
#[doc(hidden)]
pub fn installed_slot_is_armed_test_fallback() -> bool {
    #[cfg(any(
        any(test, feature = "test-support"),
        feature = "test-thread-fallback-heap"
    ))]
    {
        if !test_fallback_enabled() {
            return false;
        }
        let ptr = TAGGED_HEAP.with(|slot| slot.get());
        if ptr.is_null() {
            return false;
        }
        TEST_FALLBACK_TAGGED_HEAP.with(|fb| {
            fb.borrow()
                .as_ref()
                .is_some_and(|leak| leak.get().root().as_ptr() == ptr)
        })
    }
    #[cfg(not(any(
        any(test, feature = "test-support"),
        feature = "test-thread-fallback-heap"
    )))]
    {
        false
    }
}

/// Cold refusal when a caller tries to install a live heap over another live
/// heap on the same thread (rt A3).
///
/// No Lisp allocation: static string only.
#[cold]
#[inline(never)]
fn refuse_foreign_heap_install() -> ! {
    panic!(
        "dormant Context: a Context heap cannot be installed while another heap is installed on this thread"
    );
}

/// Refuse with a cold panic if a real (non-test-fallback) heap is already
/// installed on this thread.
#[doc(hidden)]
pub fn refuse_if_live_heap_installed() {
    if tagged_heap_is_installed() && !installed_slot_is_armed_test_fallback() {
        refuse_foreign_heap_install();
    }
}

/// Refuse if TLS already names a different live heap (by address or identity)
/// that is not the armed test-fallback heap.
///
/// Checking both raw pointer equality and `TAGGED_HEAP_ID` closes address-reuse
/// bypasses (such as `std::mem::replace` on a `TaggedHeap` at the same stack
/// slot while the previous heap remains live).
#[inline]
fn refuse_if_foreign_heap_installed(target: *const TaggedHeap, target_id: usize) {
    let current = TAGGED_HEAP.with(|slot| slot.get());
    let same_heap = slot_matches_heap(current, target, Some(target_id));
    if !current.is_null() && !same_heap && !installed_slot_is_armed_test_fallback() {
        refuse_foreign_heap_install();
    }
}

/// Install `root` if the slot is empty, already names `root` (same address and
/// heap identity), or holds the armed test-fallback heap; otherwise refuse with
/// a cold panic.
///
/// # Safety
///
/// Same contract as [`set_tagged_heap_root`].
#[doc(hidden)]
pub unsafe fn install_tagged_heap_root_refusing_foreign(root: std::ptr::NonNull<TaggedHeap>) {
    // SAFETY: caller upholds `set_tagged_heap_root`'s contract (`root` is a
    // live `TaggedHeap` allocation root with no conflicting mutable borrow).
    let target_id = unsafe { (*root.as_ptr()).tagged_heap_identity() };
    refuse_if_foreign_heap_installed(root.as_ptr(), target_id);
    // SAFETY: caller upholds `set_tagged_heap_root`'s contract.
    unsafe { set_tagged_heap_root(root) };
}

/// Save the installed heap, install `root`, and restore the saved slot on drop.
///
/// This is the only overwrite of a live slot besides `set_tagged_heap_root`
/// itself. `Context::new` refuses that overwrite. Tests that intentionally
/// nest a bare heap (no second Context) go through this scope. The scope does
/// not borrow a Context; [`NestedTaggedHeapInstall`] tied to a Context is the
/// eval crate's wrapper.
///
/// Drop restores only when the slot still names the heap this scope installed.
/// A later installer keeps its slot.
#[cfg(any(test, feature = "test-support"))]
#[must_use]
pub struct NestedTaggedHeapInstall<'a> {
    previous: Option<std::ptr::NonNull<TaggedHeap>>,
    installed: std::ptr::NonNull<TaggedHeap>,
    active: bool,
    _borrow: std::marker::PhantomData<&'a mut ()>,
    _not_send: std::marker::PhantomData<std::rc::Rc<()>>,
}

#[cfg(any(test, feature = "test-support"))]
impl NestedTaggedHeapInstall<'static> {
    /// Install `root` with no Context borrow. Drop restores the previous slot.
    ///
    /// # Safety
    ///
    /// Same requirements as [`NestedTaggedHeapInstall::install`]: `root` must
    /// be a live [`super::AliasableBox`] root owned until this scope ends or
    /// drops, no references into `root` may be live during installation, and
    /// any displaced previous root must stay live with no live references into
    /// it when this scope ends or drops.
    pub unsafe fn install_bare(root: std::ptr::NonNull<TaggedHeap>) -> Self {
        // SAFETY: caller upholds `NestedTaggedHeapInstall::install`'s contract.
        unsafe { Self::install(root) }
    }
}

#[cfg(any(test, feature = "test-support"))]
impl<'a> NestedTaggedHeapInstall<'a> {
    /// Install `root`, saving any previously installed root to restore on drop.
    ///
    /// # Safety
    ///
    /// `root` must be a live [`super::AliasableBox`] root owned on this thread
    /// until [`Self::end`] or [`Drop::drop`] completes. Forgetting the scope
    /// (`std::mem::forget`) extends that liveness obligation indefinitely. No
    /// reference into `root` may be live during this call (mirror refresh
    /// forms `&mut`). Any displaced previous root must remain live until this
    /// scope ends or drops, with no reference into it live during restoration.
    pub unsafe fn install(root: std::ptr::NonNull<TaggedHeap>) -> Self {
        let previous = TAGGED_HEAP.with(|slot| std::ptr::NonNull::new(slot.get()));
        // SAFETY: caller guarantees `root` is a live AliasableBox root with no
        // live references into it during installation.
        unsafe { set_tagged_heap_root(root) };
        Self {
            previous,
            installed: root,
            active: true,
            _borrow: std::marker::PhantomData,
            _not_send: std::marker::PhantomData,
        }
    }

    /// `true` when this scope replaced an empty slot, so Drop clears rather
    /// than reinstalling a previous root.
    pub fn replaced_empty_slot(&self) -> bool {
        self.previous.is_none()
    }

    /// Restore the saved slot if this scope's heap is still installed.
    pub fn end(&mut self) {
        if !self.active {
            return;
        }
        self.active = false;
        let current = TAGGED_HEAP.with(|slot| slot.get());
        if current != self.installed.as_ptr() {
            return;
        }
        match self.previous {
            Some(previous) => {
                // SAFETY: `previous` was the live root displaced by `install`,
                // and the caller guarantees it remains live until `end` with
                // no live references into it during restoration.
                unsafe { set_tagged_heap_root(previous) };
            }
            None => {
                // `install` attached the store protocol. The address-only
                // clear asserts that detach already happened, because an
                // exclusive collector loan cannot form a heap reference.
                // This scope holds no loan, so detach through the live heap.
                // SAFETY: the caller keeps `installed` allocated until `end`.
                // TestHeapScope ends the nest before retiring the heap.
                // `install_bare` callers drop the nest while the box lives.
                unsafe { clear_tagged_heap_if_installed(self.installed.as_ref()) };
            }
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Drop for NestedTaggedHeapInstall<'_> {
    fn drop(&mut self) {
        self.end();
    }
}

/// Access the thread-local tagged heap.
///
/// # Safety
///
/// - No other `&mut TaggedHeap` (including an enclosing `with_tagged_heap`
///   call or a live `&mut WorldView<TaggedHeap>`) may be active on this thread
///   for the duration of `f`.
/// - `f` must not mint a [`super::HeapRef`] or [`super::HeapMut`] (which would
///   bypass `Context` / `WorldView` borrow checking) and must not trigger
///   collection or sweep.
///
/// In a cfg(test) build, or after the dedicated test-thread-fallback-heap
/// build used by the core tests' no-Context fixtures has been ARMED for this
/// process (see `enable_test_thread_fallback`), auto-creates a fallback heap
/// if none is set.  Every other build, and an unarmed test process, panics if
/// no heap is set: the fallback must not disable the tripwire for crates that
/// never had it.
#[inline]
pub unsafe fn with_tagged_heap<R>(f: impl FnOnce(&mut TaggedHeap) -> R) -> R {
    TAGGED_HEAP.with(|h| {
        let ptr = h.get();
        if !ptr.is_null() {
            return f(unsafe { &mut *ptr });
        }
        #[cfg(any(
            any(test, feature = "test-support"),
            feature = "test-thread-fallback-heap"
        ))]
        {
            // The feature only makes the fallback available; it is created
            // only after this process's test tree armed it (see
            // `enable_test_thread_fallback`).  A unified workspace build
            // compiles the feature for every dependent, and a crate that
            // never arms it must keep the production panic.
            if !test_fallback_enabled() {
                panic!("no TaggedHeap set for this thread; a test tree must arm it: test_utils::init_test_tracing / unit_harness at fixture entry");
            }
            TEST_FALLBACK_TAGGED_HEAP.with(|fb| {
                // Copy the root out first: holding the `RefCell` borrow across
                // `f` would both block reentrancy and hand out a `&mut` with a
                // shorter provenance than the slot needs.
                let root = {
                    let mut borrow = fb.borrow_mut();
                    if borrow.is_none() {
                        *borrow = Some(crate::thread_exit_leak::ThreadExitLeak::new(
                            AliasableBox::new(TaggedHeap::new()),
                        ));
                    }
                    borrow.as_mut().unwrap().get_mut().root()
                };
                // SAFETY: the thread's fallback slot owns this AliasableBox root
                // for the thread's life (ThreadExitLeak). It is created on the
                // first call only. No heap reference is live here.
                unsafe { set_tagged_heap_root(root) };
                f(unsafe { &mut *root.as_ptr() })
            })
        }
        #[cfg(not(any(
            any(test, feature = "test-support"),
            feature = "test-thread-fallback-heap"
        )))]
        {
            panic!("no TaggedHeap set for this thread; a test tree must arm it: test_utils::init_test_tracing / unit_harness at fixture entry");
        }
    })
}

/// Return a raw pointer to the currently installed heap's inline `StoreState`,
/// or null if no heap is installed on this thread. Used by `set_cons_car` /
/// `set_cons_cdr` so their hot paths inline without a closure call frame.
#[inline(always)]
pub(in crate::tagged) fn current_heap_store_state_ptr()
-> *const super::super::collection_reads::StoreState {
    let heap = TAGGED_HEAP.with(Cell::get);
    if heap.is_null() {
        std::ptr::null()
    } else {
        // SAFETY: installation initializes the inline protocol before publishing
        // TLS. No callback or safepoint changes installation during a slot store.
        unsafe { std::ptr::addr_of!((*heap).store).cast() }
    }
}

/// The shared store entry: one const-initialized heap TLS load, then inline
/// scalar fields at fixed offsets. A null installation is supported by native
/// symbol stores and admission tests; its outlined path never installs a heap.
#[inline(always)]
#[doc(hidden)]
pub fn with_store_state<R>(f: impl FnOnce(&super::super::collection_reads::StoreState) -> R) -> R {
    let heap = TAGGED_HEAP.with(Cell::get);
    if heap.is_null() {
        return store_without_heap(f);
    }
    // SAFETY: installation initializes the inline protocol before publishing
    // TLS. No callback or safepoint changes installation during a slot store.
    f(unsafe { &*std::ptr::addr_of!((*heap).store).cast() })
}

#[cold]
#[inline(never)]
fn store_without_heap<R>(f: impl FnOnce(&super::super::collection_reads::StoreState) -> R) -> R {
    super::super::collection_reads::with_store(|store| {
        // An uninstalled heap has no GC barrier. Cold publication to a parked
        // heap can refresh its saved windows; the null entry still must not
        // infer a live GEN1 heap from such a cons-window mirror.
        store.heap.set(std::ptr::null_mut());
        store.publish_windows(BarrierWindow::NONE, BarrierWindow::NONE);
        store.publish_itu_engaged(false);
        f(store)
    })
}

/// Central mutation hook for bulk writes to the tagged heap.
///
/// `#[inline(always)]`, like the whole inline half of the barrier: this is
/// inlined into every heap store (`set_cons_car`, `set_vector_slot`, ...),
/// and when the barrier's outlined rejects lived inline it grew past LLVM's
/// threshold and every `setcar` made a call (elb inclist +9% instructions).
/// The `HeapWriteRecord` is built only on the cold path, never before the
/// gate.
#[inline(always)]
pub fn note_heap_write(owner: TaggedValue, kind: HeapWriteKind) {
    if barrier_gate(owner) {
        if owner.is_cons() {
            note_cons_write_slow(owner, kind, None, None);
        } else {
            note_heap_write_slow(owner, kind, None, None);
        }
    }
}

#[inline(always)]
pub(crate) fn note_heap_slot_write_in_store(
    store: &super::super::collection_reads::StoreState,
    owner: TaggedValue,
    kind: HeapWriteKind,
    slot: usize,
    value: TaggedValue,
) -> bool {
    if owner.is_cons() {
        let addr = owner.bits() & !crate::tagged::value::TAG_MASK;
        // The precomputed mirror comes first: in GEN0 it equals the real
        // window, so a miss is exactly pre-b125's plain store and the hot
        // path pays one address test. In GEN1 the mirror is ALL, so every
        // cons store enters the filter below — where main called the cons
        // slow path unconditionally.
        if !store.windows.cons_window.get().covers(addr) {
            return false;
        }
        // A real-window hit takes the full barrier in both generations: an
        // immediate overwrite still needs its preimage during SATB. GEN0's
        // mirror equals the real window, so a GEN0 owner admitted above
        // always hits here; only GEN1 can miss.
        if store.windows.window.get().covers(addr) {
            note_heap_write_slow(owner, kind, Some(slot), Some(value));
            return true;
        }
        // The missed real window and ALL mirror prove an installed GEN1
        // heap (a GEN0 mirror would have hit above). Uninstall clears both
        // mirrors. No allocation, callback or safe point can change the
        // installation. An immediate creates no old-to-young edge, so only
        // a pointer value reaches the owner check below.
        if value.is_fixnum() {
            return false;
        }
        // Only the zero-old-count certificate stays inline: the old-owner
        // tail is outlined, because every inline store site carrying it
        // grew past the setters' outline thresholds and absorbed the whole
        // barrier instead (b122: specbind_cached +133 instructions, setcdr
        // call sites inlined away). Young-block stores — the hot
        // generational case — still return without any call.
        let ptr = store.heap.get();
        // SAFETY: the protocol proof above establishes a live installed
        // heap, borrowed only for non-allocating atomic metadata accesses.
        let heap = unsafe { &*ptr };
        if !heap.region_book.no_old_cons_block_contains(addr) {
            generation_only_old_cons_store(heap, owner, addr);
        }
        return false;
    }
    if owner.is_heap_object()
        && (store
            .windows
            .window
            .get()
            .covers(owner.bits() & !crate::tagged::value::TAG_MASK)
            || unsafe {
                GcHeader::needs_remembering(
                    (owner.bits() & !crate::tagged::value::TAG_MASK) as *const GcHeader,
                )
            })
    {
        let addr = owner.bits() & !crate::tagged::value::TAG_MASK;
        // Preserve GEN0's persistent owner bookkeeping. GEN0's mirror equals
        // the real window, so its length is never ALL: one length test and
        // the admitted GEN0 store reaches the full barrier, as before b125.
        // An ALL mirror proves GEN1 installed, where an immediate outside
        // the real window creates no old-to-young edge and needs no
        // bookkeeping; real-window writes retain it.
        if store.windows.cons_window.get().len() == usize::MAX {
            if value.is_fixnum() && !store.windows.window.get().covers(addr) {
                return false;
            }
        }
        note_heap_write_slow(owner, kind, Some(slot), Some(value));
    }
    false
}

/// Old-owner tail of the generation-only cons store: prove ownership, read
/// the age byte, mark the owner's card. Outlined from every store site —
/// reached only when GEN1 is installed and the canonical zero-old-count
/// certificate failed, so the owner's block may hold old cells. Scalar
/// arguments travel in registers; nothing here constructs a record.
#[cold]
#[inline(never)]
fn generation_only_old_cons_store(heap: &TaggedHeap, owner: TaggedValue, addr: usize) {
    if generation_only_cons_is_old(heap, owner) {
        heap.mark_owner_card(addr);
    }
}

/// Bulk stores and non-cons slot stores retain the legacy window/header
/// gate. Cons slot stores take their mirror-first path above instead.
#[inline(always)]
fn barrier_gate(owner: TaggedValue) -> bool {
    if !owner.is_heap_object() {
        return false;
    }
    let addr = owner.bits() & !crate::tagged::value::TAG_MASK;
    let window = if owner.is_cons() {
        TAGGED_HEAP_CONS_BARRIER_WINDOW.with(|w| w.get())
    } else {
        TAGGED_HEAP_BARRIER_WINDOW.with(|w| w.get())
    };
    if window.covers(addr) {
        return true;
    }
    // SAFETY: a non-cons heap value points at a live GcHeader-prefixed
    // object. Promotion is stop-the-world; remember_owner claims the logged
    // byte atomically. Cons owners never read a header.
    !owner.is_cons() && unsafe { GcHeader::needs_remembering(addr as *const GcHeader) }
}

/// Test an owned cons's atomic age byte after the real window refused it.
/// Slot stores already require a live, well-formed ConsCell: they dereference
/// this same owner immediately after the barrier. Foreign conses are valid
/// inputs, so ownership must still precede every trailer access. This query
/// does not record a Lisp read; setters own that policy. No arm safepoints.
#[inline(always)]
fn generation_only_cons_is_old(heap: &TaggedHeap, owner: TaggedValue) -> bool {
    let addr = owner.bits() & !crate::tagged::value::TAG_MASK;
    // Reuse the canonical allocator's zero-old-count certificate from the
    // current grant. Its young-work flag alone is insufficient: mixed blocks
    // contain old owners too. All collector entries close this certificate
    // before changing ages/counts, even when survivors remain young. No
    // owner memory, registry or allocator mutex is read on this fast path.
    if heap.region_book.no_old_cons_block_contains(addr) {
        return false;
    }
    let cur = heap.jit.cons_cur();
    let ptr = addr as *const ConsCell;
    let base = ConsBlock::block_base_for_ptr(ptr);
    // An open region's cursor belongs to a live owned block, even when it
    // equals its limit (the payload ends before the block boundary). Every
    // collector entry closes regions before releasing storage. This proves
    // ownership, not youth: old cells can share the region's block.
    if cur == 0 || ConsBlock::block_base_for_ptr(cur as *const ConsCell) != base {
        let owned = match heap.chunk_map.as_ref() {
            Some(map) => map.get(ptr as usize).is(ChunkClass::Cons),
            // SAFETY: `ptr` was decoded from a live `TaggedValue` cons cell
            // owned by this mutator; this leaf cannot safepoint.
            None => return unsafe { generation_only_registered_cons_is_old(heap, ptr) },
        };
        if !owned {
            return false;
        }
    }
    // A live cell in this owned block necessarily has payload-cell geometry.
    // Foreign eight-aligned cells fail ownership above, before any trailer read.
    #[cfg(debug_assertions)]
    debug_assert!(generation_only_cons_cell_offset(addr).is_some());
    // SAFETY: ownership plus the slot store's live ConsCell contract proves
    // the payload index. Release and promotion require mutator exclusion,
    // and this leaf has no safe point.
    let trailer = unsafe { ConsBlockTrailer::from_block_base(base) };
    trailer.age_is_old((addr & (CONS_BLOCK_ALIGN - 1)) / size_of::<ConsCell>())
}

/// Debug/test witness for the owned slot-store input invariant.
#[cfg(any(debug_assertions, any(test, feature = "test-support")))]
#[inline(always)]
fn generation_only_cons_cell_offset(addr: usize) -> Option<usize> {
    let offset = addr & (CONS_BLOCK_ALIGN - 1);
    if offset < CONS_CELLS_BYTES && offset & (size_of::<ConsCell>() - 1) == 0 {
        Some(offset)
    } else {
        None
    }
}

/// Keep registry lookup temporaries inside the map-off fallback. Carrying
/// its base and index across `contains_key` otherwise adds callee-saved
/// registers to every setter, including the GEN0 immediate fast path.
///
/// # Safety
/// If `ptr` falls inside a cons block registered in `heap`, it must point to a
/// live, properly aligned [`ConsCell`] payload slot and no concurrent GC
/// release or promotion may race with this call.
#[cold]
#[inline(never)]
unsafe fn generation_only_registered_cons_is_old(heap: &TaggedHeap, ptr: *const ConsCell) -> bool {
    let base = ConsBlock::block_base_for_ptr(ptr);
    if !heap.cons_block_index_by_base.contains_key(&base) {
        return false;
    }
    let addr = ptr as usize;
    #[cfg(debug_assertions)]
    debug_assert!(generation_only_cons_cell_offset(addr).is_some());
    // SAFETY: the registry proves ownership; the caller's live ConsCell input
    // proves payload geometry. This leaf cannot safepoint.
    let trailer = unsafe { ConsBlockTrailer::from_block_base(base) };
    trailer.age_is_old((addr & (CONS_BLOCK_ALIGN - 1)) / size_of::<ConsCell>())
}

/// Dispatch cons writes admitted by the protocol mirror. A real-window hit
/// retains the full barrier, including immediate-overwrite preimage capture.
/// Otherwise admission proves GEN1: its mirror is ALL, whereas GEN0's mirror
/// equals the real window. A generation-only store marks its owner's card
/// and stops there, before constructing a record or reading census,
/// tracking or concurrent state.
#[cold]
#[inline(never)]
fn note_cons_write_slow(
    owner: TaggedValue,
    kind: HeapWriteKind,
    slot: Option<usize>,
    value: Option<TaggedValue>,
) {
    let addr = owner.bits() & !crate::tagged::value::TAG_MASK;
    if !TAGGED_HEAP_BARRIER_WINDOW.with(|w| w.get().covers(addr)) {
        // GEN1 outside the window: an old owner marks its card, as compiled
        // stores do, with one Relaxed byte store. Characters share fixnum
        // encoding and create no edge; a symbol's liveness rides on the card
        // like any heap value.
        if !value.is_some_and(TaggedValue::is_fixnum) {
            // SAFETY: generational card-marking barrier; checks cons trailer
            // age and marks a card byte only — never collects, re-enters
            // `with_tagged_heap`, mints HeapRef/HeapMut, or mutates payloads.
            unsafe {
                with_tagged_heap(|heap| {
                    if heap
                        .old_cons_trailer(owner)
                        .is_some_and(|(trailer, index)| trailer.age_is_old(index))
                    {
                        heap.mark_owner_card(addr);
                    }
                })
            };
        }
        return;
    }
    note_heap_write_slow(owner, kind, slot, value);
}

/// 2048-bit (2-hash) Bloom filter of mapped (pdump) cons-cell addresses folded
/// into `DisplayVarFingerprintMemo`'s Tier 2 immutable prefix.
///
/// Every mapped cons write — interpreted, bytecode, or JIT inline (even for
/// fixnum values) — is unconditionally covered by `barrier_window()`
/// (`BarrierWindow::span(dump_addr_lo, dump_addr_hi)` or `BarrierWindow::ALL`)
/// and therefore enters `finish_cons_store_in_store` with `hit_real_window == true`.
///
/// Memory ordering (Dekker store-load fence pair, sound under concurrent
/// mutators and TSan):
/// - Writer (`finish_cons_store_in_store` -> `note_mapped_cons_write_post_store`):
///   1. Executes `store_cons_slot`'s private atomic `Release` store.
///   2. Executes `fence(SeqCst)`.
///   3. Loads both Bloom slots (`Relaxed`, ordered after `fence(SeqCst)`).
///   4. If both bits are set, bumps `DISPLAY_WATCHED_MAPPED_CONS_EPOCH` with `Release`.
/// - Reader (`buffer_display_var_fingerprint_inner` -> `watch_mapped_display_cons_addr`):
///   1. Loads `e0 = display_watched_mapped_cons_epoch()` with `Acquire`.
///   2. Inserts both Bloom bits into `DISPLAY_WATCHED_MAPPED_CONS_BLOOM`, then
///      executes `fence(SeqCst)` BEFORE reading `car`/`cdr`.
///   3. Re-checks `display_watched_mapped_cons_epoch() == e0` (`Acquire`)
///      before publishing into Tier 2.
///
/// In the `SeqCst` total order between the two fences:
/// - If Reader's fence precedes Writer's fence, Writer sees both Bloom bits set
///   and bumps the epoch with `Release`, so Reader either refuses to cache (`e1 != e0`)
///   or the next lookup observes the bumped epoch.
/// - If Writer's fence precedes Reader's fence, Writer's store precedes Reader's
///   load of `car`/`cdr`, so Reader observes the newly stored value.
static DISPLAY_WATCHED_MAPPED_CONS_BLOOM: [std::sync::atomic::AtomicU64; 32] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 32];

/// Monotonic epoch bumped (post-store, `Release`) whenever a `setcar`/`setcdr`
/// mutates a mapped cons cell whose address matches both probes in
/// `DISPLAY_WATCHED_MAPPED_CONS_BLOOM`.
static DISPLAY_WATCHED_MAPPED_CONS_EPOCH: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

#[inline(always)]
fn mapped_display_cons_bloom_probes(addr: usize) -> ((usize, u64), (usize, u64)) {
    let shifted = addr >> 4;
    let h1 = shifted.wrapping_mul(0x9e37_79b9_7f4a_7c15usize);
    let h2 = shifted.wrapping_mul(0xbf58_476d_1ce4_e5b9usize);
    let p1 = ((h1 >> 53) & 31, 1u64 << ((h1 >> 47) & 63));
    let p2 = ((h2 >> 53) & 31, 1u64 << ((h2 >> 47) & 63));
    (p1, p2)
}

/// Register a mapped (pdump) cons-cell address so any subsequent `setcar` or
/// `setcdr` on that cell bumps [`display_watched_mapped_cons_epoch`].
///
/// Executes a `SeqCst` fence before returning so the caller's subsequent reads
/// of the cons cell's `car`/`cdr` are ordered against a concurrent mutator's
/// post-store `SeqCst` fence in [`note_mapped_cons_write_post_store`].
#[inline(always)]
pub fn watch_mapped_display_cons_addr(addr: usize) {
    let ((idx1, bit1), (idx2, bit2)) = mapped_display_cons_bloom_probes(addr);
    if (DISPLAY_WATCHED_MAPPED_CONS_BLOOM[idx1].load(std::sync::atomic::Ordering::Relaxed) & bit1)
        == 0
    {
        DISPLAY_WATCHED_MAPPED_CONS_BLOOM[idx1]
            .fetch_or(bit1, std::sync::atomic::Ordering::Relaxed);
    }
    if (DISPLAY_WATCHED_MAPPED_CONS_BLOOM[idx2].load(std::sync::atomic::Ordering::Relaxed) & bit2)
        == 0
    {
        DISPLAY_WATCHED_MAPPED_CONS_BLOOM[idx2]
            .fetch_or(bit2, std::sync::atomic::Ordering::Relaxed);
    }
    std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);
}

/// Current epoch of in-place mutations to watched mapped display-var conses.
#[inline(always)]
pub fn display_watched_mapped_cons_epoch() -> u64 {
    DISPLAY_WATCHED_MAPPED_CONS_EPOCH.load(std::sync::atomic::Ordering::Acquire)
}

/// Post-store notification for real-window (including mapped pdump) cons
/// mutations. Must run AFTER `store_cons_slot`'s atomic `Release` store so a concurrent
/// reader observing the bumped epoch via `Acquire` is guaranteed to observe the
/// newly stored value.
#[cold]
#[inline(never)]
pub(crate) fn note_mapped_cons_write_post_store(owner: TaggedValue) {
    std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);
    let addr = owner.bits() & !crate::tagged::value::TAG_MASK;
    let ((idx1, bit1), (idx2, bit2)) = mapped_display_cons_bloom_probes(addr);
    if (DISPLAY_WATCHED_MAPPED_CONS_BLOOM[idx1].load(std::sync::atomic::Ordering::Relaxed) & bit1)
        != 0
        && (DISPLAY_WATCHED_MAPPED_CONS_BLOOM[idx2].load(std::sync::atomic::Ordering::Relaxed)
            & bit2)
            != 0
    {
        DISPLAY_WATCHED_MAPPED_CONS_EPOCH.fetch_add(1, std::sync::atomic::Ordering::Release);
    }
}

/// Thread-local count of `note_heap_write_slow` invocations (for tests verifying
/// that JIT inline cons stores take the mapped-span slow barrier path).
#[cfg(any(test, feature = "test-support"))]
pub fn barrier_slow_calls_for_test() -> usize {
    BARRIER_SLOW_CALLS.with(Cell::get)
}

/// The barrier's outlined part: build the record and ask the heap.
#[cold]
#[inline(never)]
fn note_heap_write_slow(
    owner: TaggedValue,
    kind: HeapWriteKind,
    slot: Option<usize>,
    value: Option<TaggedValue>,
) {
    #[cfg(any(test, feature = "test-support"))]
    BARRIER_SLOW_CALLS.with(|calls| calls.set(calls.get() + 1));
    let record = HeapWriteRecord {
        owner,
        kind,
        slot,
        value,
    };
    if census_remset_probe_on() {
        // SAFETY: updates barrier census telemetry only; never collects,
        // re-enters `with_tagged_heap`, mints capability tokens, or mutates
        // Lisp object payloads.
        unsafe { with_tagged_heap(|heap| heap.census_note_write(record)) };
    }
    let disabled =
        TAGGED_HEAP_WRITE_TRACKING_MODE.with(|mode| mode.get()) == WriteTrackingMode::Disabled;
    let concurrent = TAGGED_HEAP_CONCURRENT_ACTIVE.with(|c| c.get());
    if barrier_needs_heap(record, disabled, concurrent) {
        // SAFETY: records write-barrier / SATB metadata only; never collects,
        // re-enters `with_tagged_heap`, mints capability tokens, or mutates
        // Lisp object payloads.
        unsafe { with_tagged_heap(|heap| heap.record_heap_write(record)) };
    }
}

/// Whether a write that passed the flag test must reach `record_heap_write`.
#[inline(always)]
pub(super) fn barrier_needs_heap(
    record: HeapWriteRecord,
    disabled: bool,
    concurrent: bool,
) -> bool {
    let bits = record.owner.bits();
    if disabled && !concurrent {
        // The Rust cons mirror is ALL; compiled cons stores arrive through the
        // real window or their inline bitmap. Reject irrelevant writes before
        // claiming the owner.
        let check_gen = |heap: &mut TaggedHeap| {
            // Characters have fixnum encoding. Symbols (including nil/t) and
            // all pointer/handle tags remain conservative: symbols have GC
            // side-table liveness, and SymbolWithPos is a traced heap object.
            if record.value.is_some_and(TaggedValue::is_fixnum) {
                return false;
            }
            if heap.owner_is_mapped(record.owner) {
                !heap
                    .current_mutator_gc()
                    .r_mapped_seen
                    .contains(&record.owner.bits())
            } else if record.owner.is_cons() {
                heap.old_cons_trailer(record.owner)
                    .is_some_and(|(trailer, index)| trailer.age_is_old(index))
            } else {
                TaggedHeap::value_heap_addr(record.owner).is_some_and(|addr| {
                    // SAFETY: `record.owner` is a live non-cons heap object
                    // whose address begins with its initialized `GcHeader`.
                    unsafe { GcHeader::needs_remembering(addr as *const GcHeader) }
                })
            }
        };
        // SAFETY: read-only generational barrier filter; never collects,
        // re-enters `with_tagged_heap`, mints capability tokens, or mutates
        // Lisp object payloads.
        return unsafe { with_tagged_heap(check_gen) };
    } else if disabled
        && !record.owner.is_cons()
        && TAGGED_HEAP_SATB_CACHE.with(|slots| slots[barrier_cache_slot(bits)].get()) == bits
    {
        // Concurrent mark, owner tracking off: this owner's pre-image is
        // already logged this cycle (see `TAGGED_HEAP_SATB_CACHE`).
        return false;
    }
    true
}

/// SATB deletion barrier for ROOT-slot overwrites — specifically a symbol's
/// value / function / plist cell. A symbol `TaggedValue` is a `SymId`, not a heap
/// pointer, so symbol-cell writes are ROOT writes that bypass `note_heap_write`
/// (which gates on `owner.is_heap_object()`). Without logging them, the
/// concurrent mark must re-scan the whole obarray at termination to catch any
/// object that became reachable only through a symbol cell.
///
/// Call with the OLD value of the cell BEFORE the store (Yuasa snapshot-at-the-
/// beginning: the value being deleted from the root must be retained for this
/// cycle). No-ops outside a concurrent mark — a single thread-local load + branch,
/// no heap touch — and for non-heap pre-images (fixnum / UNBOUND / nil /
/// symbol-id), so cold-path callers pay essentially nothing when GC is idle.
/// Feed live mutator stack roots to an active concurrent mark (see
/// [`TaggedHeap::feed_satb_roots`]). No-op (one thread-local load) when no
/// concurrent mark is running.
#[inline]
#[doc(hidden)]
pub fn feed_concurrent_roots(values: &[TaggedValue]) {
    if values.is_empty() || !TAGGED_HEAP_CONCURRENT_ACTIVE.with(|c| c.get()) {
        return;
    }
    // SAFETY: pushes root words into the SATB buffer only; never collects,
    // re-enters `with_tagged_heap`, mints capability tokens, or mutates
    // Lisp object payloads.
    unsafe { with_tagged_heap(|heap| heap.feed_satb_roots(values)) };
}

#[inline]
#[doc(hidden)]
pub fn note_root_overwrite(pre_image: TaggedValue) {
    if !pre_image.is_heap_object()
        && !matches!(
            pre_image.gc_kind(),
            crate::tagged::value::ValueKind::Symbol(_)
        )
    {
        return;
    }
    if !TAGGED_HEAP_CONCURRENT_ACTIVE.with(|c| c.get()) {
        return;
    }
    // SAFETY: logs a single SATB pre-image word only; never collects,
    // re-enters `with_tagged_heap`, mints capability tokens, or mutates
    // Lisp object payloads.
    unsafe { with_tagged_heap(|heap| heap.note_root_overwrite_value(pre_image)) };
}

/// [`note_root_overwrite`] for a caller that has just read
/// [`concurrent_mark_active`] and found it true, so the thread-local gate is
/// not read a second time.
#[inline]
pub(crate) fn note_root_overwrite_while_marking(pre_image: TaggedValue) {
    if !pre_image.is_heap_object()
        && !matches!(
            pre_image.gc_kind(),
            crate::tagged::value::ValueKind::Symbol(_)
        )
    {
        return;
    }
    // SAFETY: logs a single SATB pre-image word only; never collects,
    // re-enters `with_tagged_heap`, mints capability tokens, or mutates
    // Lisp object payloads.
    unsafe { with_tagged_heap(|heap| heap.note_root_overwrite_value(pre_image)) };
}

/// Whether a concurrent mark is active on this (mutator) thread — the gate the
/// Stage 1b symbol-cell seqlock uses to bracket value-cell ARM changes only
/// while the GC thread might be scanning the obarray. A thread-local load;
/// false (zero cost) off the concurrent path.
#[inline]
#[doc(hidden)]
pub fn concurrent_mark_active() -> bool {
    TAGGED_HEAP_CONCURRENT_ACTIVE.with(|c| c.get())
}

/// The installed mutator has an active Tier-H snapshot. Claims-OFF and
/// stopped-world mutations reject with one TLS load, without touching a heap.
#[inline(always)]
#[doc(hidden)]
pub fn concurrent_hash_mutation_active() -> bool {
    TAGGED_HEAP_CONCURRENT_HASH_ACTIVE.with(|active| active.get())
}

/// SATB pre-image sink for STRING interval-table mutations, called from inside
/// the `LispString` interval mutators themselves (`ensure_intervals` /
/// `clear_intervals` in heap_types.rs) so the barrier is enforced at the only
/// mutation choke points — no call site, wrapper or raw, can drop a string's
/// interval children unlogged while the concurrent GC thread may have claimed
/// the string as interval-free. Logs the table's current child VALUES (not an
/// owner) to the shared SATB buffer, deduped once per string address per cycle
/// (`satb_string_preimage_addrs`, cleared at `begin_collection`): the first
/// pre-image is a superset of the start-of-cycle children — the same argument
/// as `push_value_children_to_satb`'s owner dedup. The caller has
/// already checked `concurrent_mark_active()`.
pub(crate) fn note_string_interval_preimage(
    string_addr: usize,
    table: &crate::value::text_props::TextPropertyTable,
) {
    // SAFETY: records string interval pre-image roots in the SATB buffer only;
    // never collects, re-enters `with_tagged_heap`, mints capability tokens,
    // or mutates any Lisp object payload.
    unsafe {
        with_tagged_heap(|heap| {
            if !heap
                .current_mutator_satb_mut()
                .satb_string_preimage_addrs
                .insert(string_addr)
            {
                return; // this string's full pre-image was already logged this cycle
            }
            let major = heap.generational.major_in_progress;
            let (mutator, handoff) = heap.satb_parts();
            table.for_each_root(|value| {
                if value.is_heap_object()
                    || (major
                        && matches!(value.gc_kind(), crate::tagged::value::ValueKind::Symbol(_)))
                {
                    // SAFETY: `value` is a live interval root on this heap
                    // during its active concurrent mark cycle.
                    mutator.satb.push(value, handoff);
                }
            });
        })
    };
}

#[cfg(test)]
#[path = "tests/canonical_cons_block_barrier_test.rs"]
mod canonical_cons_block_barrier_tests;

#[cfg(test)]
#[path = "tests/cons_payload_alignment_test.rs"]
mod cons_payload_alignment_tests;

#[cfg(test)]
#[path = "tests/inline_cons_owner_test.rs"]
mod inline_cons_owner_tests;

#[cfg(test)]
#[path = "tests/inline_slot_barrier_test.rs"]
mod inline_slot_barrier_tests;

#[cfg(test)]
#[path = "tests/foreign_cons_footer_test.rs"]
mod foreign_cons_footer_tests;

#[cfg(test)]
#[path = "tests/cons_real_window_first_test.rs"]
mod cons_real_window_first_tests;

#[cfg(test)]
#[path = "tests/once_survived_young_cons_test.rs"]
mod once_survived_young_cons_tests;

#[cfg(test)]
#[path = "tests/concurrent_major_worker_test.rs"]
mod concurrent_major_worker_tests;

#[cfg(all(
    any(test, feature = "test-support"),
    not(feature = "gc-memory-telemetry")
))]
#[path = "tests/chartable_concurrent_write_test.rs"]
mod chartable_concurrent_write_tests;
#[cfg(all(
    any(test, feature = "test-support"),
    not(feature = "gc-memory-telemetry")
))]
pub(crate) use chartable_concurrent_write_tests::{
    ChartableConcurrentWriteCase, run_chartable_concurrent_write_test,
};

#[cfg(all(
    any(test, feature = "test-support"),
    not(feature = "gc-memory-telemetry")
))]
#[path = "tests/concurrent_leaf_claim_tests.rs"]
mod concurrent_leaf_claim_tests;
#[cfg(all(
    any(test, feature = "test-support"),
    not(feature = "gc-memory-telemetry")
))]
pub(crate) use concurrent_leaf_claim_tests::{
    ConcurrentLeafClaimCase, run_concurrent_leaf_claim_test,
};

#[cfg(any(test, feature = "test-support"))]
#[path = "tests/concurrent_hash_worker_tests.rs"]
pub(crate) mod concurrent_hash_worker_tests;

#[cfg(test)]
mod worker_symbol_classification_tests {
    use super::*;
    use crate::heap_types::LispString;
    use crate::intern::{intern, make_uninterned_symbol};

    #[test]
    fn worker_symbol_classification_preserves_namesakes_and_deduplicates_ids() {
        let mut heap = TaggedHeap::new();
        let heap_values = [
            heap.alloc_cons(TaggedValue::NIL, TaggedValue::T),
            heap.alloc_vector(vec![TaggedValue::fixnum(7)]),
            heap.alloc_string(LispString::from_utf8("worker symbol classifier")),
            heap.alloc_float(4.25),
        ];
        let ignored = [
            TaggedValue::NIL,
            TaggedValue::T,
            TaggedValue::UNBOUND,
            TaggedValue::fixnum(0),
            TaggedValue::fixnum(-1),
            heap_values[0],
            heap_values[1],
            heap_values[2],
            heap_values[3],
        ];
        let mut logs = EnabledWorkerMarkLogs::default();
        for value in ignored {
            assert!(!logs.note_symbol(value), "unexpected side mark: {value:?}");
        }
        assert!(logs.symbols.is_empty());

        let ids = [
            intern("u35-worker-symbol-classification"),
            make_uninterned_symbol("u35-worker-symbol-classification"),
            make_uninterned_symbol("nil"),
            make_uninterned_symbol("t"),
            make_uninterned_symbol("unbound"),
        ];
        assert_ne!(ids[0], ids[1], "same name does not imply same identity");
        for _ in 0..2 {
            for id in ids {
                let value = TaggedValue::from_sym_id(id);
                assert!(matches!(
                    value.kind(),
                    crate::tagged::value::ValueKind::Symbol(_)
                ));
                assert!(logs.note_symbol(value));
            }
        }
        assert_eq!(logs.symbols, ids);
        assert_eq!(logs.seen_symbols.count(), ids.len());

        let mut gray = MarkStack::default();
        for value in ignored {
            logs.queue_child::<true>(value, &mut gray);
        }
        assert_eq!(
            // SAFETY: unit test owns these values on this thread.
            unsafe { gray.into_values() },
            heap_values,
            "only real heap objects join gray"
        );
        assert_eq!(logs.symbols, ids);

        let mut legacy: WorkerMarkLogs = WorkerMarkLogs::default();
        let mut legacy_gray = MarkStack::default();
        for value in ignored {
            legacy.queue_child::<false>(value, &mut legacy_gray);
        }
        for id in ids {
            legacy.queue_child::<false>(TaggedValue::from_sym_id(id), &mut legacy_gray);
        }
        // SAFETY: unit test owns these values on this thread.
        assert_eq!(unsafe { legacy_gray.into_values() }, heap_values);
        assert!(legacy.symbols.is_empty());
        assert_eq!(legacy.seen_symbols.len(), 0);

        // A fresh worker/cycle has its own bits. Snapshot routing preserves
        // first-encounter order and deduplication even after repeated symbols.
        let mut next_cycle = EnabledWorkerMarkLogs::default();
        let mut snapshot_gray = MarkStack::default();
        for value in ignored {
            next_cycle.queue_snapshot_child(value, &mut snapshot_gray);
        }
        for _ in 0..3 {
            for id in ids.into_iter().rev() {
                next_cycle.queue_snapshot_child(TaggedValue::from_sym_id(id), &mut snapshot_gray);
            }
        }
        // SAFETY: unit test owns these values on this thread.
        assert_eq!(unsafe { snapshot_gray.into_values() }, heap_values);
        assert_eq!(
            next_cycle.symbols,
            ids.into_iter().rev().collect::<Vec<_>>()
        );
        assert_eq!(next_cycle.seen_symbols.count(), ids.len());
    }
}

/// Deferred carrier reset: verify mutation extents ended before resetting
/// the GC's per-thread helper state.
#[doc(hidden)]
pub fn reset_carrier_tls() {
    crate::tagged::mutate::reset_carrier_tls();
    cold_gc::reset_carrier_tls();
}

/// Debug-only carrier TLS fingerprint: the heap slot and its mirrors, then
/// the cold-GC helper state.
#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn carrier_tls_fingerprint(h: &mut u64) {
    crate::tls_fingerprint::mix(h, TAGGED_HEAP.with(|slot| slot.get() as usize as u64));
    crate::tls_fingerprint::mix(h, TAGGED_HEAP_ID.with(|slot| slot.get().is_some() as u64));
    crate::tls_fingerprint::mix(
        h,
        TAGGED_HEAP_WRITE_TRACKING_MODE.with(|slot| slot.get() as u64),
    );
    crate::tls_fingerprint::mix(
        h,
        TAGGED_HEAP_PARTITION_ACTIVE.with(|slot| slot.get() as u64),
    );
    crate::tls_fingerprint::mix(
        h,
        TAGGED_HEAP_CONCURRENT_ACTIVE.with(|slot| slot.get() as u64),
    );
    crate::tls_fingerprint::mix(
        h,
        TAGGED_HEAP_CONCURRENT_HASH_ACTIVE.with(|slot| slot.get() as u64),
    );
    crate::tls_fingerprint::mix(
        h,
        TAGGED_HEAP_DUMP_SPAN.with(|slot| {
            let (lo, hi) = slot.get();
            (lo as u64) ^ ((hi as u64) << 1)
        }),
    );
    crate::tls_fingerprint::mix(
        h,
        TAGGED_HEAP_BARRIER_WINDOW.with(|slot| (slot.get() == BarrierWindow::NONE) as u64),
    );
    crate::tls_fingerprint::mix(
        h,
        TAGGED_HEAP_CONS_BARRIER_WINDOW.with(|slot| (slot.get() == BarrierWindow::NONE) as u64),
    );
    crate::tls_fingerprint::mix(
        h,
        TAGGED_HEAP_SATB_CACHE.with(|cells| {
            cells
                .iter()
                .map(|c| c.get() as u64)
                .fold(0u64, |a, b| a.wrapping_add(b))
        }),
    );
    cold_gc::carrier_tls_fingerprint(h);
}

// The start-failure injection its call site needs exists in a `test-support`
// dependency build too, so the helper module is gated with that call site.
#[cfg(any(test, feature = "test-support"))]
#[path = "tests/collector_test_support.rs"]
mod collector_test_support;

#[cfg(test)]
#[path = "tests/collector_start_test.rs"]
mod collector_start_tests;

#[cfg(test)]
pub(crate) mod b13_test_hooks {
    use super::*;
    pub(crate) fn note_heap_slot_write(
        owner: TaggedValue,
        kind: HeapWriteKind,
        slot: usize,
        value: TaggedValue,
    ) {
        with_store_state(|store| {
            let _ = note_heap_slot_write_in_store(store, owner, kind, slot, value);
        });
    }
}

#[cfg(test)]
mod mapped_display_cons_ordering_tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    #[repr(C, align(16))]
    struct AlignedCons(ConsCell);

    /// Concurrent TSan stress test for the Dekker `SeqCst` fence pair and
    /// post-store `Release`/`Acquire` epoch protocol between a writer running
    /// `store_cons_slot` + `note_mapped_cons_write_post_store` and a reader
    /// running `display_watched_mapped_cons_epoch` + `watch_mapped_display_cons_addr`
    /// + `ConsCell::load_cdr` + epoch re-check.
    #[test]
    fn mapped_display_cons_post_store_epoch_never_caches_stale_value() {
        const ITERS: i64 = 4_000;
        let cell = Box::new(AlignedCons(ConsCell::new_unattached_for_test(
            TaggedValue::NIL,
            TaggedValue::fixnum(0),
        )));
        let raw_ptr = Box::into_raw(cell) as usize;
        assert_eq!(raw_ptr & crate::tagged::value::TAG_MASK, 0);
        let done = Arc::new(AtomicBool::new(false));
        let done_writer = Arc::clone(&done);
        let published_val = Arc::new(AtomicU64::new(0));
        let published_writer = Arc::clone(&published_val);

        let writer = std::thread::spawn(move || {
            // SAFETY: `raw_ptr` is 16-byte aligned (`AlignedCons` starts with
            // `ConsCell` at offset 0) and lives until after both threads join.
            let owner = unsafe { TaggedValue::from_bits(raw_ptr | crate::tagged::value::TAG_CONS) };
            for i in 1..=ITERS {
                // SAFETY: `raw_ptr` points to the live boxed `ConsCell` and
                // `store_cdr_for_gc_test` uses atomic Release ordering.
                unsafe {
                    (*(raw_ptr as *const ConsCell)).store_cdr_for_gc_test(TaggedValue::fixnum(i))
                };
                note_mapped_cons_write_post_store(owner);
                published_writer.store(i as u64, Ordering::Release);
            }
            done_writer.store(true, Ordering::Release);
        });

        let mut cached_epoch = 0u64;
        let mut cached_val = -1i64;
        while !done.load(Ordering::Acquire) {
            let e0 = display_watched_mapped_cons_epoch();
            let min_visible = published_val.load(Ordering::Acquire) as i64;
            watch_mapped_display_cons_addr(raw_ptr);
            // SAFETY: `raw_ptr` points to the live boxed `ConsCell` and
            // `load_cdr` reads atomically with Acquire ordering.
            let observed = unsafe { (*(raw_ptr as *const ConsCell)).load_cdr() }
                .as_fixnum()
                .expect("fixnum cdr");
            let e1 = display_watched_mapped_cons_epoch();
            assert!(
                observed >= min_visible,
                "reader observed stale value {observed} after writer completed post-store publish {min_visible}"
            );
            if e0 == e1 {
                cached_epoch = e0;
                cached_val = observed;
            }
        }
        writer.join().expect("writer thread joined");

        // After the writer finishes all stores and post-store epoch bumps, a
        // cached entry holding anything older than `ITERS` MUST have an epoch
        // strictly behind the current epoch (never a stale Tier 2 hit).
        let final_epoch = display_watched_mapped_cons_epoch();
        if cached_val >= 0 && cached_val < ITERS {
            assert!(
                final_epoch > cached_epoch,
                "stale cached value {cached_val} (< {ITERS}) must be invalidated by epoch ({cached_epoch} vs {final_epoch})"
            );
        }

        // SAFETY: both threads have joined; reclaim the boxed `AlignedCons`.
        let _ = unsafe { Box::from_raw(raw_ptr as *mut AlignedCons) };
    }
}
