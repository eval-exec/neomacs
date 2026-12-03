//! U3.5 leaf claims, ownership refusals, parity/promotion and symbol handoff.
#![cfg(all(
    any(test, feature = "test-support"),
    not(feature = "gc-memory-telemetry")
))]

use super::*;
use crate::heap_types::LispMarker;
use crate::intern::make_uninterned_symbol;
use crate::tagged::header::ImageResident;
use std::sync::Arc;

/// Adapters the core shell installs for the edit marker chain. This module
/// does not name the edit crate.
#[derive(Clone, Copy)]
struct LeafHost {
    new_marker_state: fn() -> *mut (),
    marker_splice: unsafe fn(*mut (), *mut MarkerObj),
    marker_head: unsafe fn(*mut ()) -> *mut *mut MarkerObj,
    marker_walk: unsafe fn(*mut ()) -> Vec<*mut MarkerObj>,
    marker_drop: unsafe fn(*mut ()),
}

std::thread_local! {
    static LEAF_HOST: std::cell::Cell<Option<LeafHost>> = const { std::cell::Cell::new(None) };
}

fn leaf_host() -> LeafHost {
    LEAF_HOST.with(|cell| {
        cell.get()
            .expect("leaf-claim host is installed by the core shell")
    })
}

/// Marker-chain view the shell's edit adapters back. This mirrors the
/// historical `BufferText` call surface used by the fixture.
struct MarkerText {
    state: *mut (),
}

impl MarkerText {
    fn new() -> Self {
        Self {
            state: (leaf_host().new_marker_state)(),
        }
    }

    fn chain_splice_at_head(&self, pointer: *mut MarkerObj) {
        // SAFETY: the shell's splice adapter upholds the edit fence contract.
        unsafe { (leaf_host().marker_splice)(self.state, pointer) }
    }

    unsafe fn markers_head_slot_raw(&self) -> *mut *mut MarkerObj {
        // SAFETY: the caller holds the same exclusive serial fixture as the
        // original `BufferText::markers_head_slot_raw` call.
        unsafe { (leaf_host().marker_head)(self.state) }
    }

    fn chain_walk_collect(&self) -> Vec<*mut MarkerObj> {
        // SAFETY: the shell walks the chain the splice adapter installed.
        unsafe { (leaf_host().marker_walk)(self.state) }
    }
}

impl Drop for MarkerText {
    fn drop(&mut self) {
        // SAFETY: `state` is the shell's box, dropped once with the text.
        unsafe { (leaf_host().marker_drop)(self.state) }
    }
}

/// One row per former value lib-test.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ConcurrentLeafClaimCase {
    ConcurrentLeafClaimsOffKeepsTheOriginalDeferPathAndAllocatesNoCounter,
    ConcurrentLeafClaimsObeyGenerationParityAndOnceOnlyPromotion,
    ConcurrentLeafClaimsRefusePostStartPagesWithoutTouchingTheHeader,
    ConcurrentLeafClaimsKeepMappedAndResidualBoxSymbolPositionsDeferred,
    ConcurrentLeafSymbolPositionsRouteBothFieldsAndSkipBornBlackPayloads,
    ConcurrentLeafClaimsPreserveWeakSymbolLivenessAndReclaimDeadObjects,
    ConcurrentLeafClaimsDoNotReadMarkerChainPayloads,
    ConcurrentLeafClaimRmwHasOneWinnerAcrossThreads,
    ConcurrentLeafClaimsLostWorkerResultFailsClosedWithGenerationsOff,
}

impl ConcurrentLeafClaimCase {
    pub const ALL: &'static [Self] = &[
        Self::ConcurrentLeafClaimsOffKeepsTheOriginalDeferPathAndAllocatesNoCounter,
        Self::ConcurrentLeafClaimsObeyGenerationParityAndOnceOnlyPromotion,
        Self::ConcurrentLeafClaimsRefusePostStartPagesWithoutTouchingTheHeader,
        Self::ConcurrentLeafClaimsKeepMappedAndResidualBoxSymbolPositionsDeferred,
        Self::ConcurrentLeafSymbolPositionsRouteBothFieldsAndSkipBornBlackPayloads,
        Self::ConcurrentLeafClaimsPreserveWeakSymbolLivenessAndReclaimDeadObjects,
        Self::ConcurrentLeafClaimsDoNotReadMarkerChainPayloads,
        Self::ConcurrentLeafClaimRmwHasOneWinnerAcrossThreads,
        Self::ConcurrentLeafClaimsLostWorkerResultFailsClosedWithGenerationsOff,
    ];
}

/// Dispatcher for the core shell: the caller supplies the edit marker-chain
/// adapters; the bodies and their assertions stay here.
pub(crate) fn run_concurrent_leaf_claim_test(
    case: ConcurrentLeafClaimCase,
    new_marker_state: fn() -> *mut (),
    marker_splice: unsafe fn(*mut (), *mut MarkerObj),
    marker_head: unsafe fn(*mut ()) -> *mut *mut MarkerObj,
    marker_walk: unsafe fn(*mut ()) -> Vec<*mut MarkerObj>,
    marker_drop: unsafe fn(*mut ()),
) {
    LEAF_HOST.with(|cell| {
        cell.set(Some(LeafHost {
            new_marker_state,
            marker_splice,
            marker_head,
            marker_walk,
            marker_drop,
        }))
    });
    match case {
        ConcurrentLeafClaimCase::ConcurrentLeafClaimsOffKeepsTheOriginalDeferPathAndAllocatesNoCounter => {
            concurrent_leaf_claims_off_keeps_the_original_defer_path_and_allocates_no_counter();
        }
        ConcurrentLeafClaimCase::ConcurrentLeafClaimsObeyGenerationParityAndOnceOnlyPromotion => {
            concurrent_leaf_claims_obey_generation_parity_and_once_only_promotion();
        }
        ConcurrentLeafClaimCase::ConcurrentLeafClaimsRefusePostStartPagesWithoutTouchingTheHeader => {
            concurrent_leaf_claims_refuse_post_start_pages_without_touching_the_header();
        }
        ConcurrentLeafClaimCase::ConcurrentLeafClaimsKeepMappedAndResidualBoxSymbolPositionsDeferred => {
            concurrent_leaf_claims_keep_mapped_and_residual_box_symbol_positions_deferred();
        }
        ConcurrentLeafClaimCase::ConcurrentLeafSymbolPositionsRouteBothFieldsAndSkipBornBlackPayloads => {
            concurrent_leaf_symbol_positions_route_both_fields_and_skip_born_black_payloads();
        }
        ConcurrentLeafClaimCase::ConcurrentLeafClaimsPreserveWeakSymbolLivenessAndReclaimDeadObjects => {
            concurrent_leaf_claims_preserve_weak_symbol_liveness_and_reclaim_dead_objects();
        }
        ConcurrentLeafClaimCase::ConcurrentLeafClaimsDoNotReadMarkerChainPayloads => {
            concurrent_leaf_claims_do_not_read_marker_chain_payloads();
        }
        ConcurrentLeafClaimCase::ConcurrentLeafClaimRmwHasOneWinnerAcrossThreads => {
            concurrent_leaf_claim_rmw_has_one_winner_across_threads();
        }
        ConcurrentLeafClaimCase::ConcurrentLeafClaimsLostWorkerResultFailsClosedWithGenerationsOff => {
            concurrent_leaf_claims_lost_worker_result_fails_closed_with_generations_off();
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Leaf {
    Marker,
    Bignum,
    SymbolWithPos,
    BoolVector,
}

impl Leaf {
    const ALL: [Self; 4] = [
        Self::Marker,
        Self::Bignum,
        Self::SymbolWithPos,
        Self::BoolVector,
    ];

    fn class(self) -> ChunkClass {
        match self {
            Self::Marker => ChunkClass::Marker,
            Self::Bignum => ChunkClass::Bignum,
            Self::SymbolWithPos => ChunkClass::SymbolWithPos,
            Self::BoolVector => ChunkClass::BoolVector,
        }
    }

    fn allocate(self, heap: &mut TestHeap) -> TaggedValue {
        match self {
            Self::Marker => heap.alloc_marker(marker()),
            Self::Bignum => heap.alloc_bignum(Integer::from(1u64 << 62)),
            Self::SymbolWithPos => {
                heap.alloc_symbol_with_pos(TaggedValue::T, TaggedValue::fixnum(3))
            }
            Self::BoolVector => heap.alloc_bool_vector(128, vec![0x0123_4567, 0x89ab_cdef]),
        }
    }

    fn page_count(self, heap: &TestHeap) -> usize {
        match self {
            Self::Marker => heap.marker_arena.pages.len(),
            Self::Bignum => heap.bignum_arena.pages.len(),
            Self::SymbolWithPos => heap.symbol_with_pos_arena.pages.len(),
            Self::BoolVector => heap.bool_vector_arena.pages.len(),
        }
    }
}

fn marker() -> LispMarker {
    LispMarker::new(
        crate::heap_types::MarkerBuffer::DETACHED,
        crate::value::positions::CharPos0::new(0),
        crate::heap_types::byte_positions::EmacsBytePos::new(0),
        false,
        true,
    )
}

fn heap(enabled: bool, chunk_map: bool, _generational: bool) -> TestHeap {
    knobs::set_concurrent_claims_for_test(Some(enabled));
    knobs::set_chunk_map_for_test(Some(chunk_map));
    let mut heap = TestHeap::new();
    knobs::set_concurrent_claims_for_test(None);
    knobs::set_chunk_map_for_test(None);
    heap.install();
    heap
}

fn header(value: TaggedValue) -> *mut GcHeader {
    value.as_veclike_ptr().unwrap().cast_mut().cast()
}

struct LeafClaimFixture {
    base: ConcurrentClaimJob,
    enabled: Option<EnabledClaims>,
}

impl std::ops::Deref for LeafClaimFixture {
    type Target = ConcurrentClaimJob;
    fn deref(&self) -> &Self::Target {
        &self.base
    }
}

impl std::ops::DerefMut for LeafClaimFixture {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.base
    }
}

impl LeafClaimFixture {
    fn leaf_class(&self, addr: usize) -> Option<ChunkClass> {
        self.enabled
            .as_ref()
            .and_then(|claims| claims.leaves.leaf_class(&self.base.pages, addr))
    }
}

fn job(heap: &mut TestHeap, major: bool) -> LeafClaimFixture {
    heap.close_alloc_regions();
    let mut pages = heap.page_snapshot_for_mark();
    let enabled = heap.concurrent_claims().then(|| EnabledClaims {
        leaves: heap.leaf_page_snapshot_for_mark(&mut pages),
        hashes: None,
        hash_claimed: None,
        leaf_claimed: Some(Arc::new(AtomicUsize::new(0))),
    });
    LeafClaimFixture {
        base: ConcurrentClaimJob {
            parity: heap.mark_parity.flip(),
            major,
            pages,
            dump_lo: heap.dump_addr_lo,
            dump_hi: heap.dump_addr_hi,
            dump_spans: heap.mapped_spans.concurrent_snapshot(),
            drop_dump_children: false,
            str_claimed: Arc::new(AtomicUsize::new(0)),
            float_claimed: Arc::new(AtomicUsize::new(0)),
            vec_claimed: Arc::new(AtomicUsize::new(0)),
            bc_claimed: Arc::new(AtomicUsize::new(0)),
            subr_dropped: Arc::new(AtomicUsize::new(0)),
        },
        enabled,
    }
}

fn claim(
    value: TaggedValue,
    job: &LeafClaimFixture,
    gray: &mut Vec<TaggedValue>,
    logs: &mut EnabledWorkerMarkLogs,
) -> bool {
    if let Some(enabled) = &job.enabled {
        if job.major {
            concurrent_try_mark_owned_enabled::<true>(value, &job.base, enabled, gray, logs)
        } else {
            concurrent_try_mark_owned_enabled::<false>(value, &job.base, enabled, gray, logs)
        }
    } else {
        let mut legacy = WorkerMarkLogs::default();
        let mut stack = MarkStack::default();
        let handled = if job.major {
            concurrent_try_mark_owned_logged::<true>(value, &job.base, &mut stack, &mut legacy)
        } else {
            concurrent_try_mark_owned_logged::<false>(value, &job.base, &mut stack, &mut legacy)
        };
        // SAFETY: synchronous test helper on the owning thread before sweep.
        gray.extend(unsafe { stack.into_values() });
        logs.promo.extend(legacy.promo);
        logs.symbols.extend(legacy.symbols);
        handled
    }
}

fn concurrent_leaf_claims_off_keeps_the_original_defer_path_and_allocates_no_counter() {
    for chunk_map in [false, true] {
        let mut heap = heap(false, chunk_map, false);
        assert!(!heap.concurrent_claims());
        assert!(heap.concurrent_leaf_claimed().is_none());
        assert_eq!(heap.last_concurrent_claim_counts(), (0, 0));
        let values: Vec<_> = Leaf::ALL.map(|kind| kind.allocate(&mut heap)).into();
        let job = job(&mut heap, false);
        for (kind, value) in Leaf::ALL.into_iter().zip(values) {
            let before = unsafe { (*header(value)).raw_mark() };
            assert!(!job.pages.contains(kind.class(), header(value) as usize));
            assert_eq!(job.leaf_class(header(value) as usize), None);
            assert!(!claim(
                value,
                &job,
                &mut Vec::new(),
                &mut EnabledWorkerMarkLogs::default()
            ));
            assert_eq!(unsafe { (*header(value)).raw_mark() }, before);
        }
    }
}

fn concurrent_leaf_claims_obey_generation_parity_and_once_only_promotion() {
    for chunk_map in [false, true] {
        for major in [false, true] {
            for kind in Leaf::ALL {
                for age in 0..3 {
                    let mut heap = heap(true, chunk_map, major);
                    let value = kind.allocate(&mut heap);
                    unsafe {
                        if age == 1 {
                            (*header(value)).tenured = true;
                        } else if age == 2 {
                            (*header(value)).make_permanent(&ImageResident::for_test());
                        }
                    }
                    for parity in [heap.mark_parity, heap.mark_parity.flip()] {
                        let mut job = job(&mut heap, major);
                        job.parity = parity;
                        unsafe { (*header(value)).set_marked(parity.flip()) };
                        let before = unsafe { (*header(value)).raw_mark() };
                        let expected = usize::from(age == 0 || (major && age == 1));
                        let mut gray = Vec::new();
                        let mut logs = EnabledWorkerMarkLogs::default();
                        assert!(claim(value, &job, &mut gray, &mut logs), "{kind:?}");
                        assert!(claim(value, &job, &mut gray, &mut logs), "{kind:?}");
                        assert_eq!(
                            job.enabled
                                .as_ref()
                                .unwrap()
                                .leaf_claimed
                                .as_ref()
                                .unwrap()
                                .load(Ordering::Relaxed),
                            expected
                        );
                        assert!(gray.is_empty());
                        assert!(logs.symbols.is_empty());
                        if major && age == 0 {
                            assert_eq!(logs.promo, [header(value) as usize]);
                        } else {
                            assert!(logs.promo.is_empty());
                        }
                        if expected == 1 {
                            assert!(unsafe { (*header(value)).is_marked_at(parity) });
                        } else {
                            assert_eq!(unsafe { (*header(value)).raw_mark() }, before);
                        }
                    }
                }
            }
        }
    }
}

fn concurrent_leaf_claims_refuse_post_start_pages_without_touching_the_header() {
    for chunk_map in [false, true] {
        for kind in Leaf::ALL {
            let mut heap = heap(true, chunk_map, false);
            let old = kind.allocate(&mut heap);
            let job = job(&mut heap, false);
            let pages = kind.page_count(&heap);
            let mut fresh = old;
            while kind.page_count(&heap) == pages {
                fresh = kind.allocate(&mut heap);
            }
            assert_eq!(job.leaf_class(header(old) as usize), Some(kind.class()));
            assert_eq!(job.leaf_class(header(fresh) as usize), None);
            assert_eq!(job.leaf_class(header(old) as usize), Some(kind.class()));
            assert_eq!(job.leaf_class(header(fresh) as usize), None);
            let before = unsafe { (*header(fresh)).raw_mark() };
            let mut logs = EnabledWorkerMarkLogs::default();
            assert!(!claim(fresh, &job, &mut Vec::new(), &mut logs));
            assert_eq!(unsafe { (*header(fresh)).raw_mark() }, before);
            assert!(logs.promo.is_empty());
            assert_eq!(
                job.enabled
                    .as_ref()
                    .unwrap()
                    .leaf_claimed
                    .as_ref()
                    .unwrap()
                    .load(Ordering::Relaxed),
                0
            );
        }
    }
}

fn concurrent_leaf_claims_keep_mapped_and_residual_box_symbol_positions_deferred() {
    for mapped in [false, true] {
        let mut heap = heap(true, true, false);
        let object = Box::into_raw(Box::new(SymbolWithPosObj {
            header: VecLikeHeader::new(VecLikeType::SymbolWithPos),
            sym: TaggedValue::T,
            pos: TaggedValue::fixnum(7),
        }));
        if mapped {
            // Image storage must outlive the heap; this test leaks one small
            // object just like FakeImage's process-lifetime mapped fixtures.
            unsafe {
                heap.register_mapped_veclike_object(object.cast(), size_of::<SymbolWithPosObj>())
            };
        } else {
            unsafe { heap.link_veclike(object.cast()) };
        }
        let value = unsafe { TaggedValue::from_veclike_ptr(object.cast()) };
        let job = job(&mut heap, false);
        let before = unsafe { (*header(value)).raw_mark() };
        let mut logs = EnabledWorkerMarkLogs::default();
        assert!(!claim(value, &job, &mut Vec::new(), &mut logs));
        assert_eq!(unsafe { (*header(value)).raw_mark() }, before);
        assert!(logs.symbols.is_empty());
        assert_eq!(
            job.enabled
                .as_ref()
                .unwrap()
                .leaf_claimed
                .as_ref()
                .unwrap()
                .load(Ordering::Relaxed),
            0
        );
    }
}

fn concurrent_leaf_symbol_positions_route_both_fields_and_skip_born_black_payloads() {
    for major in [false, true] {
        let mut heap = heap(true, true, major);
        let symbol = TaggedValue::from_sym_id(make_uninterned_symbol("u35-leaf-symbol"));
        let child = heap.alloc_cons(TaggedValue::fixnum(31), TaggedValue::NIL);
        // The ordinary constructor accepts two Values. Use a heap value in
        // pos here to prove both trace slots follow the mutator tracer.
        let value = heap.alloc_symbol_with_pos(symbol, child);
        let job = job(&mut heap, major);
        let mut gray = Vec::new();
        let mut logs = EnabledWorkerMarkLogs::default();
        unsafe { (*header(value)).set_marked(job.parity) };
        assert!(claim(value, &job, &mut gray, &mut logs));
        assert!(gray.is_empty());
        assert!(logs.symbols.is_empty());
        assert_eq!(
            job.enabled
                .as_ref()
                .unwrap()
                .leaf_claimed
                .as_ref()
                .unwrap()
                .load(Ordering::Relaxed),
            0
        );
        unsafe { (*header(value)).set_marked(job.parity.flip()) };
        assert!(claim(value, &job, &mut gray, &mut logs));
        assert!(claim(value, &job, &mut gray, &mut logs));
        assert_eq!(gray, [child]);
        let crate::tagged::value::ValueKind::Symbol(id) = symbol.kind() else {
            unreachable!()
        };
        assert_eq!(logs.symbols, [id]);
    }
}

fn concurrent_cycle(heap: &mut TestHeap, roots: &[TaggedValue]) {
    heap.concurrent_begin();
    for &root in roots {
        heap.seed_root(root);
    }
    heap.launch_concurrent_mark();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !heap.concurrent_mark_done() {
        assert!(
            std::time::Instant::now() < deadline,
            "leaf worker did not finish"
        );
        std::thread::yield_now();
    }
    heap.join_concurrent_mark();
    heap.reseed_runtime_and_remembered_roots();
    for &root in roots {
        heap.seed_root(root);
    }
    heap.incremental_drain_all();
    let live_bytes = heap.live_bytes();
    heap.incremental_finish_for_test(live_bytes, std::time::Instant::now());
    heap.finish_incremental_sweep_now_for_test();
}

fn concurrent_leaf_claims_preserve_weak_symbol_liveness_and_reclaim_dead_objects() {
    use crate::value::{HashTableTest, LispHashTable};
    for generational in [true] {
        for chunk_map in [false, true] {
            let mut heap = heap(true, chunk_map, generational);
            let key = TaggedValue::from_sym_id(make_uninterned_symbol("u35-leaf-weak-key"));
            let position = heap.alloc_symbol_with_pos(key, TaggedValue::fixnum(3));
            let marker = Leaf::Marker.allocate(&mut heap);
            let bignum = Leaf::Bignum.allocate(&mut heap);
            let dead: Vec<_> = Leaf::ALL.map(|kind| kind.allocate(&mut heap)).into();
            let mut table = LispHashTable::new(HashTableTest::Eq);
            table.weakness = Some(crate::value::HashTableWeakness::Key);
            table.insert(
                key.to_hash_key(&HashTableTest::Eq),
                key,
                TaggedValue::fixnum(53),
            );
            let weak = heap.alloc_hash_table(table);
            let roots = [position, marker, bignum, weak];
            for _ in 0..2 {
                concurrent_cycle(&mut heap, &roots);
                assert_eq!(heap.last_concurrent_claim_counts().0, 3);
                assert!(heap.is_value_marked(key));
                assert_eq!(weak.as_hash_table().unwrap().data.len(), 1);
                for value in [position, marker, bignum] {
                    assert!(heap.owns_heap_value_for_test(value));
                    if generational {
                        assert!(heap.value_is_old_for_test(value));
                    }
                }
            }
            for value in dead {
                assert!(!heap.owns_heap_value_for_test(value));
            }
            concurrent_cycle(&mut heap, &[weak]);
            assert_eq!(weak.as_hash_table().unwrap().data.len(), 0);
            for value in [position, marker, bignum] {
                assert!(!heap.owns_heap_value_for_test(value));
            }
        }
    }
}

fn concurrent_leaf_claims_do_not_read_marker_chain_payloads() {
    for generational in [true] {
        let mut heap = heap(true, true, generational);
        let text = MarkerText::new();
        let live = Leaf::Marker.allocate(&mut heap);
        let dead = Leaf::Marker.allocate(&mut heap);
        let live_ptr = live
            .as_veclike_ptr()
            .unwrap()
            .cast_mut()
            .cast::<MarkerObj>();
        let dead_ptr = dead
            .as_veclike_ptr()
            .unwrap()
            .cast_mut()
            .cast::<MarkerObj>();
        text.chain_splice_at_head(live_ptr);
        text.chain_splice_at_head(dead_ptr);
        unsafe { heap.set_marker_chain_head_slots(vec![text.markers_head_slot_raw()]) };
        concurrent_cycle(&mut heap, &[live]);
        assert_eq!(heap.last_concurrent_claim_counts().0, 1);
        assert_eq!(text.chain_walk_collect(), [live_ptr]);
        assert!(!heap.marker_arena.owns(dead_ptr.cast()));
    }
}

fn concurrent_leaf_claim_rmw_has_one_winner_across_threads() {
    let mut heap = heap(true, true, true);
    let value = Leaf::Marker.allocate(&mut heap);
    // SAFETY: `value` lives on `heap`, which stays alive until the scoped worker joins.
    let value_word = unsafe { MarkWord::of(value) };
    let job = job(&mut heap, true);
    let promotions = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..8)
            .map(|_| {
                let job = &job;
                scope.spawn(move || {
                    let mut logs = EnabledWorkerMarkLogs::default();
                    // SAFETY: this scoped collector fixture retains the heap
                    // and admitted job through every worker, with no payload
                    // mutation, collection or reclamation during the claims.
                    assert!(claim(
                        unsafe { value_word.value() },
                        job,
                        &mut Vec::new(),
                        &mut logs
                    ));
                    logs.promo.len()
                })
            })
            .collect();
        workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .sum::<usize>()
    });
    assert_eq!(promotions, 1);
    assert_eq!(
        job.enabled
            .as_ref()
            .unwrap()
            .leaf_claimed
            .as_ref()
            .unwrap()
            .load(Ordering::Relaxed),
        1
    );
}

fn concurrent_leaf_claims_lost_worker_result_fails_closed_with_generations_off() {
    let mut heap = heap(true, true, false);
    let (sender, receiver) = std::sync::mpsc::channel::<ConcurrentMarkResult>();
    drop(sender);
    // Model an exited worker that lost its child/symbol result. No real
    // worker is using this heap, and no marking or sweep may follow the loss.
    let heap_id = heap.heap_identity();
    // SAFETY: synthetic serial fixture modeling a disconnected worker.
    unsafe {
        heap.concurrent_mark_running.set(true);
        heap.gc_exited.install_for_heap(heap_id, receiver);
    }
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        heap.join_concurrent_mark();
    }));
    // SAFETY: serial fixture teardown; no real worker exists.
    unsafe {
        heap.concurrent_mark_running.set(false);
        heap.gc_exited.clear_sentinel_for_test(heap_id);
    }
    heap.install();
    assert!(result.is_err());
    assert!(!heap.sweep_in_progress);
}
