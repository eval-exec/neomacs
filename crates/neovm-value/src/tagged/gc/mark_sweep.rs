//! Stop-the-world collection: begin_collection, dump promotion and blackening, root seeding of mapped children, and the mark-sweep cycle.
//!
//! Moved out of `gc.rs` unchanged; a child module so it keeps the
//! parent's view of its private items (`use super::*`).

use super::*;

/// Weak-table entries the weak pass's fixpoint has examined, summed over
/// every table and round (test-only cost probe).
#[cfg(any(test, feature = "test-support"))]
pub(super) static WEAK_ENTRY_VISITS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// Where [`TaggedHeap::for_each_veclike_child`] sends children: one at a
/// time, or a run at once, which a vector collects with one reservation.
pub(super) trait ChildSink {
    fn child(&mut self, value: TaggedValue);
    #[inline(always)]
    fn is_done(&self) -> bool {
        false
    }
    #[inline]
    fn children(&mut self, values: impl IntoIterator<Item = TaggedValue>) {
        if self.is_done() {
            return;
        }
        for value in values {
            self.child(value);
            if self.is_done() {
                break;
            }
        }
    }
}

/// Short-circuiting child sink for permanent-owner promotion scans: stops
/// traversing a veclike as soon as the first collectible child is observed.
struct FindCollectibleChild<'a> {
    heap: &'a TaggedHeap,
    single_mapped: Option<(usize, usize)>,
    canonical_batch: Option<&'a crate::intern::CanonicalBatchSnapshot>,
    found: bool,
}

impl ChildSink for FindCollectibleChild<'_> {
    #[inline(always)]
    fn child(&mut self, value: TaggedValue) {
        if !self.found
            && self.heap.permanent_child_needs_trace_with_span(
                value,
                self.single_mapped,
                self.canonical_batch,
            )
        {
            self.found = true;
        }
    }

    #[inline(always)]
    fn is_done(&self) -> bool {
        self.found
    }
}

impl ChildSink for Vec<TaggedValue> {
    fn child(&mut self, value: TaggedValue) {
        self.push(value);
    }
    fn children(&mut self, values: impl IntoIterator<Item = TaggedValue>) {
        self.extend(values);
    }
}

/// A closure as a [`ChildSink`].
pub(super) struct VisitChild<F>(pub(super) F);

impl<F: FnMut(TaggedValue)> ChildSink for VisitChild<F> {
    fn child(&mut self, value: TaggedValue) {
        (self.0)(value);
    }
}

impl TaggedHeap {
    /// Run a full mark-sweep garbage collection.
    ///
    /// `roots` must yield every reachable `TaggedValue`.
    ///
    /// # Safety
    ///
    /// The caller has exclusive use of this heap: no alias from
    /// `with_tagged_heap` or a mutation guard is live, and `roots` names
    /// every value that must survive. Safe code collects through
    /// `Context::gc_collect_exact`, which holds `&mut Context`. That safe
    /// entry is sound only after Phase 1 stops handing out `&'static`
    /// payload borrows. Until then a Rust local can keep a freed object.
    pub unsafe fn collect(
        &mut self,
        stopped: &StoppedWorldProof<'_>,
        roots: impl Iterator<Item = TaggedValue>,
    ) {
        stopped.assert_stopped(self, "collect");
        // SAFETY: `collect` forwards the caller's stopped-world proof, exclusive heap, and roots.
        unsafe { self.collect_exact(stopped, roots) }
    }

    /// Run a full mark-sweep collection using only the explicit roots provided.
    ///
    /// # Safety
    ///
    /// Same contract as [`Self::collect`].
    pub unsafe fn collect_exact(
        &mut self,
        stopped: &StoppedWorldProof<'_>,
        roots: impl Iterator<Item = TaggedValue>,
    ) {
        stopped.assert_stopped(self, "collect_exact");
        // SAFETY: the caller of this unsafe entry supplied the stopped-world
        // proof, roots, and exclusive heap. `seed_root` does not free; the two
        // sweep entries do.
        unsafe {
            self.begin_stw_collection(stopped);
            for root in roots {
                self.seed_root(root);
            }
            self.complete_collection(stopped);
        }
    }

    /// Test-support collection. Production code uses [`Self::collect_exact`].
    ///
    /// Compiled only on the test-support surface, so a production build has
    /// no safe path to `collect`. This wrapper is deliberately unsound: it
    /// does not protect an unrooted `&'static` borrow the test still holds.
    #[cfg(any(test, feature = "test-support"))]
    pub fn collect_rooted(&mut self, roots: impl Iterator<Item = TaggedValue>) {
        // SAFETY: test-only wrapper; caller owns `&mut self` in a serial test
        // harness with no concurrent marker. Deliberately does not guard
        // unrooted `&'static` test borrows.
        unsafe {
            StoppedWorldProof::with_stopped_world(self, |heap, stopped| {
                heap.collect_exact(stopped, roots)
            })
        }
    }

    /// Test-only sweep entries. Same deliberate unsoundness as [`Self::collect_rooted`].
    #[cfg(any(test, feature = "test-support"))]
    pub fn begin_stw_collection_for_test(&mut self) {
        // SAFETY: test-only serial harness entry; see `collect_rooted`.
        unsafe {
            StoppedWorldProof::with_stopped_world(self, |heap, stopped| {
                heap.begin_stw_collection(stopped)
            })
        }
    }

    /// Test-only. Does not protect an unrooted borrow.
    #[cfg(any(test, feature = "test-support"))]
    pub fn complete_collection_for_test(&mut self) {
        // SAFETY: test-only serial harness entry; see `collect_rooted`.
        unsafe {
            StoppedWorldProof::with_stopped_world(self, |heap, stopped| {
                heap.complete_collection(stopped)
            })
        }
    }

    /// Test-only. Does not protect an unrooted borrow.
    #[cfg(any(test, feature = "test-support"))]
    pub fn begin_minor_collection_for_test(
        &mut self,
    ) -> Result<(), super::generational::MinorCollectionAdmissionError> {
        // Check admission BEFORE minting `StoppedWorldProof`, so tests probing
        // minor refusal while a concurrent marker is running observe
        // `Err(CollectorBusy)` without minting a stopped-world proof under a
        // live concurrent marker.
        self.check_minor_admission()?;
        // SAFETY: test-only serial harness entry; `check_minor_admission`
        // above proved collector quiescence (`!concurrent_mark_running()`).
        // See `collect_rooted`.
        unsafe {
            StoppedWorldProof::with_stopped_world(self, |heap, stopped| {
                heap.begin_minor_collection(stopped)
            })
        }
    }

    /// Test-only. Does not protect an unrooted borrow.
    #[cfg(any(test, feature = "test-support"))]
    pub fn complete_minor_collection_for_test(&mut self) {
        // SAFETY: test-only serial harness entry; see `collect_rooted`.
        unsafe {
            StoppedWorldProof::with_stopped_world(self, |heap, stopped| {
                heap.complete_minor_collection(stopped)
            })
        }
    }

    /// Test-only. Does not protect an unrooted borrow.
    #[cfg(any(test, feature = "test-support"))]
    pub fn incremental_finish_for_test(&mut self, bytes_before: usize, pause: std::time::Instant) {
        // SAFETY: test-only serial harness entry; see `collect_rooted`.
        unsafe {
            StoppedWorldProof::with_stopped_world(self, |heap, stopped| {
                heap.incremental_finish(stopped, bytes_before, pause)
            })
        }
    }

    /// Test-only. Does not protect an unrooted borrow.
    #[cfg(any(test, feature = "test-support"))]
    pub fn incremental_sweep_slice_for_test(&mut self, budget: usize) -> bool {
        // SAFETY: test-only serial harness entry; see `collect_rooted`.
        unsafe {
            StoppedWorldProof::with_stopped_world(self, |heap, stopped| {
                heap.incremental_sweep_slice(stopped, budget)
            })
        }
    }

    /// Test-only. Does not protect an unrooted borrow.
    #[cfg(any(test, feature = "test-support"))]
    pub fn finish_incremental_sweep_now_for_test(&mut self) {
        // SAFETY: test-only serial harness entry; see `collect_rooted`.
        unsafe {
            StoppedWorldProof::with_stopped_world(self, |heap, stopped| {
                heap.finish_incremental_sweep_now(stopped)
            })
        }
    }

    /// Test-only. Same serial-harness contract as the sweep wrapper above.
    #[cfg(any(test, feature = "test-support"))]
    pub fn finish_first_partition_cycle_for_test(&mut self) {
        // SAFETY: test-only serial harness entry; see `collect_rooted`.
        unsafe {
            StoppedWorldProof::with_stopped_world(self, |heap, stopped| {
                heap.finish_first_partition_cycle(stopped)
            })
        }
    }

    /// Test-only helper for `#![deny(unsafe_code)]` unit tests inside `tagged::gc`.
    #[cfg(test)]
    pub(super) fn finalize_collection_for_test(
        &mut self,
        mark_us: u64,
        bytes_before: usize,
        t0: std::time::Instant,
    ) {
        // SAFETY: test-only serial harness entry; see `collect_rooted`.
        unsafe {
            StoppedWorldProof::with_stopped_world(self, |heap, stopped| {
                heap.finalize_collection(stopped, mark_us, bytes_before, t0)
            })
        }
    }

    /// Test/test-support helper starting a major cycle directly. Production
    /// callers go through `begin_stw_collection` or `raw_concurrent_begin`
    /// with a [`StoppedWorldProof`].
    ///
    /// # Safety
    /// The heap must be exclusively borrowed and quiescent: the call asserts
    /// that no concurrent marker is running and starts a major cycle.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) unsafe fn begin_collection(&mut self) {
        // Refuse before changing the cycle. The delegated entry also serves
        // direct STW and minor callers, so it needs its own guard below.
        self.assert_no_owner_cons_reserves();
        assert!(
            !self.has_unfinished_concurrent_mark(),
            "begin_collection requires an explicit successful marker finish"
        );
        self.generational.cycle = generational::GenerationCycle::Major;
        // SAFETY: caller holds exclusive quiescent `&mut self` in a test
        // harness with no concurrent marker running.
        unsafe {
            StoppedWorldProof::with_stopped_world(self, |heap, stopped| {
                heap.begin_collection_with(stopped, false)
            })
        };
    }

    /// [`Self::begin_collection`], told whether the stop-the-world entry
    /// (`begin_stw_collection`) called it: only that entry pre-marks the
    /// image for a first partition cycle (`premark_mapped_image`).
    pub(super) fn begin_collection_with(
        &mut self,
        stopped: &StoppedWorldProof<'_>,
        stw_entry: bool,
    ) {
        stopped.assert_stopped(self, "begin_collection_with");
        self.assert_no_owner_cons_reserves();
        assert!(
            !self.has_unfinished_concurrent_mark(),
            "collection requires an explicit successful marker finish"
        );
        crate::tagged::mutate::assert_no_heap_mut_closure();
        // SAFETY: collection entry has the sole stopped owner, no worker,
        // callbacks, or allocation safepoint. Residual words must survive a
        // failed entry for diagnosis; begin never clears a SATB buffer.
        let mut world = unsafe { scan_contract::SingleMutatorWorld::from_heap(self) };
        world
            .begin_satb_cycle()
            .expect("collection cannot discard residual SATB work");
        drop(world);
        if stw_entry {
            self.generational.cycle = generational::GenerationCycle::Major;
        }
        self.generational.major_in_progress = !self.is_minor_collection();
        self.generational.promo.clear();
        if self.generational.major_in_progress {
            self.reset_generational_remembered_world_stopped(stopped);
        }
        for mutator in self.mutators_mut() {
            debug_assert!(mutator.black_cons_region_start.is_none());
            debug_assert!(mutator.black_float_region_start.is_none());
            debug_assert!(mutator.black_born.is_empty());
            debug_assert!(mutator.black_born_regions.is_empty());
            debug_assert!(mutator.major_symbol_preimages.is_empty());
            debug_assert!(mutator.major_cons_writes.is_empty());
        }
        if std::env::var("NEOVM_GC_TRACE").as_deref() == Ok("1") {
            tracing::info!(target: "neovm::gc", kind = if self.is_minor_collection() { "minor" } else { "major" },
                cycle = self.gc_collections + 1, "generation_cycle_begin");
        }
        // (Pre-mark verification removed — unmarked objects may have stale data
        //  that will be swept. Only post-mark verification is meaningful.)

        // A mark must never start while a deferred sweep is still draining: the
        // sweep reads the mark bits the parity flip below would re-interpret.
        // The driver finishes any in-flight sweep before getting here
        // (`gc_collect_from_current_roots` checks `sweep_in_progress` on every
        // path). HARD assert (not debug): under parity marks, flipping while
        // the detached sweep list is still draining would make every dead
        // object read as marked — the remainder of the sweep would relink
        // garbage as survivors (a leak), and a later cycle could trace through
        // their stale children (worse).
        assert!(
            !self.sweep_in_progress,
            "begin_collection while a deferred sweep is in progress"
        );
        // The context-root seed runs after this entry and overwrites the zero.
        // A collection that never seeds must not reprint the previous cycle.
        self.note_context_seed_us(0);
        // YOUNG NON-CONS PARITY FLIP (task #7 stage 2b): this single store
        // un-marks the entire young non-cons generation — everything the last
        // cycle marked has bit == old parity, which the new parity reads as
        // unmarked. It replaces the O(objects) `all_objects` pointer-chase
        // clear walk that measured ~98% of the clear phase. The flip lives in
        // `begin_collection` ONLY (`concurrent_begin` delegates here; no other
        // entry point may flip).
        // A region never outlives the phase it was granted in (I1): close
        // before the flip that ends it.
        self.close_alloc_regions();
        #[cfg(feature = "gc-memory-telemetry")]
        memory_telemetry::observe(self, memory_telemetry::Phase::CollectionBegin { stw_entry });
        self.mark_parity = self.mark_parity.flip();
        self.image_premarked = false;

        let clear_t0 = std::time::Instant::now();
        // The first partition cycle runs a NORMAL full collection (so it traces
        // everything and frees load transients); promotion + blackening happen
        // at the end of that cycle (`complete_collection`). Only once
        // `dump_blackened` is set do the partitioned skips apply.
        let partitioned = self.partition_dump && self.dump_blackened;

        // -- Clear marks (heap cons) --
        if self.is_minor_collection() {
            for base in self.cons_allocator.mark_work_snapshot() {
                let index = self.cons_block_index_by_base[&base.addr()];
                self.cons_blocks[index].clear_marks();
            }
        } else {
            for block in &mut self.cons_blocks {
                block.clear_marks();
            }
        }
        let clear_cons_done = std::time::Instant::now();
        // -- Mapped (pdump) marks: permanent black region when partitioned --
        if !partitioned {
            for range in &mut self.mapped_cons_ranges {
                range.clear_marks();
            }
            for range in &mut self.mapped_float_ranges {
                range.clear_marks();
            }
            for object in &mut self.mapped_veclike_objects {
                object.set_marked(false);
            }
            for object in &mut self.mapped_string_objects {
                object.set_marked(false);
            }
        }
        let clear_mapped_done = std::time::Instant::now();
        // -- YOUNG non-cons (heap) marks: NO WALK. The parity flip at the top
        //    of this fn already un-marked the whole young `all_objects` list
        //    in O(1). The tenured old generation lives on a separate list
        //    (`tenured_objects`) whose frozen bits are never interpreted —
        //    tenured readers short-circuit on the `tenured` flag, so it stays
        //    permanently black. Before the first-cycle promotion every object
        //    is still on `all_objects` with bit == false, and the first flip
        //    (parity false -> true) reads the full preloaded world as
        //    unmarked, so that one cycle traces everything. --

        // Task #7 stage 2a/2b: the clear split (cons bitmap memset / mapped
        // resets / young non-cons segment) sized the parity mark-bit design;
        // the non-cons segment is now the flip (~0), kept as the regression
        // gauge for the removed pointer-chase walk.
        let clear_end = std::time::Instant::now();
        self.last_clear_cons_us = (clear_cons_done - clear_t0).as_micros() as u64;
        self.last_clear_mapped_us = (clear_mapped_done - clear_cons_done).as_micros() as u64;
        self.last_clear_noncons_us = (clear_end - clear_mapped_done).as_micros() as u64;
        self.last_clear_us = (clear_end - clear_t0).as_micros() as u64;

        // -- Seed gray queue from roots --
        self.gray_queue.clear();
        self.marked_symbols.clear();
        self.symbol_reclaim.begin_cycle();
        self.weak_hash_tables.clear();
        self.weak_hash_tables_set.clear();
        self.mark_cons_block_cache = None;
        // New mark cycle: the per-cycle SATB pre-image dedup set must start empty
        // so each owner's full pre-image is snapshotted once for THIS cycle's
        // start-of-cycle reachability (a carried-over entry would wrongly suppress
        // the snapshot of an owner whose children differ this cycle).
        clear_barrier_cache(&TAGGED_HEAP_SATB_CACHE);
        for mutator in self.mutators_mut() {
            mutator.remembered_cache.fill(0);
        }
        // CONCURRENT STRING MARKING: same per-cycle reset for the enforced
        // in-mutator string interval pre-image dedup (`note_string_interval_preimage`).
        // Stage 2 Tier B CONCURRENT VECTOR SCAN: the per-cycle clone-on-write dedup
        // set must start empty so each vector owner is cloned+retired at most once
        // per cycle (a carried-over entry would wrongly suppress this cycle's clone).
        self.concurrent_cloned_vectors.clear();
        // OWNER-TRACKING REMEMBERED-SET PRECURSOR (`dirty_owners` /
        // `dirty_owner_bits` / `dirty_writes`): clear it HERE, at the START of the
        // cycle, on the same per-cycle lifecycle as the SATB dedup sets above —
        // NOT at end-of-collection. A carried-over entry is not merely wasteful;
        // it is an ABA hazard. An owner address recorded before this cycle can be
        // FREED by this cycle's sweep and its slot handed to a NEW same-class
        // object by the arena; the stale `dirty_owner_bits` entry would then dedup
        // (suppress) the new object's barriered write — a missed remembered-write.
        // Clearing at begin makes the tables hold only writes made SINCE this
        // cycle started, so no entry outlives the object it names into a
        // sweep+reuse. This is the exact ABA-safety argument the SATB sets rely
        // on (per-cycle; no free during mark; cleared at begin). These optional
        // observation tables are separate from generational remembered sets;
        // their readers are tests and introspection.
        self.clear_dirty_owners();
        self.clear_dirty_writes();
        self.seed_internal_runtime_roots();
        if self.is_minor_collection() {
            self.seed_generational_remembered(stopped);
        }
        if partitioned && !self.is_minor_collection() {
            // Re-scan dumped/tenured objects mutated to point at young heap
            // objects: those children must be kept live even though the dump and
            // the tenured old generation are black.
            self.seed_mapped_remembered();
        } else if self.partition_dump && !partitioned {
            if self.first_cycle_concurrent {
                // Concurrent first cycle: string intervals seed here
                // (handshake); veclike headers and cons ranges are STAGED
                // for the GC thread (`launch_concurrent_mark` moves them
                // into the job).
                self.seed_mapped_string_children();
                let mapped_veclikes = {
                    // SAFETY: this stopped start owns the heap's only writer,
                    // including its TLS aliases. No Lisp callback or safepoint
                    // intervenes before launch; the cycle retains captured
                    // mappings, fixed char-table spans and retired vectors.
                    let world = unsafe { scan_contract::SingleMutatorWorld::from_heap(self) };
                    // SAFETY: this heap's mapped registry supplies live headers
                    // and immutable mappings. Owned vector buffers retire before
                    // replacement; char-table writers preserve fixed lengths.
                    // Mutable owned record buffers are deferred by capture.
                    unsafe {
                        MappedVeclikeScanSnapshot::capture(
                            &world,
                            world
                                .heap()
                                .mapped_veclike_objects
                                .iter()
                                .map(MappedVecLikeObject::header),
                        )
                    }
                };
                self.staged_mapped_veclikes = Some(mapped_veclikes);
                self.staged_mapped_cons_scan = Some(
                    self.mapped_cons_ranges
                        .iter()
                        .map(|range| (range.start() as usize, range.len()))
                        .collect(),
                );
            } else {
                // First partition cycle, STW (explicit garbage-collect /
                // dump-less bootstrap): keep every dump-referenced heap
                // object alive so none is swept and left dangling when the
                // image is blackened at the end of this cycle.
                if stw_entry {
                    self.premark_mapped_image();
                }
                self.seed_all_mapped_children();
            }
        }
    }

    /// Run once at the END of the first partition cycle (after a full
    /// trace+sweep): classify every survivor, blacken the mapped dump image,
    /// and build the initial remembered set.
    ///
    /// Only loader-stamped image residents become permanent (the mapped
    /// image's equivalent for heap-reconstructed rows); every other survivor
    /// is a runtime object and is tenured old (GEN1) or left young (GEN0), so
    /// full collections keep tracing it and the sweep can free it when dead.
    pub(super) fn promote_and_blacken_world_stopped(&mut self, stopped: &StoppedWorldProof<'_>) {
        // An open region's reserved slots would be classified (and its full
        // pages retired) as survivors.
        self.close_alloc_regions();
        self.join_old_boxes_for_partition_world_stopped(stopped);
        // 1. Classify every surviving heap object. The first partition cycle
        //    ran a full trace+sweep, so everything still in `all_objects` is
        //    alive. An image resident (the pdump loader stamped it when it
        //    reconstructed a dump row) becomes permanent — immortal exactly
        //    like the mapped image. Any other survivor is a runtime object:
        //    GEN1 tenures it as ordinary old generation (traced by every full
        //    collection, swept, freed when dead); GEN0 has no minor
        //    collections, so it stays in the ordinary young set and every
        //    full collection traces and sweeps it. Neither path ever sets the
        //    permanent bit, and no reader freezes their mark against a later
        //    parity: only the permanent generation is skipped.
        let _young_head: *mut GcHeader = std::ptr::null_mut();
        let mut obj = self.all_objects;
        while !obj.is_null() {
            // SAFETY: the sweep completed, so every node is a live
            // initialized owner on this heap's young list. `next` is read
            // before any relink below rewrites it.
            unsafe {
                let next = (*obj).next;
                match ImageResident::from_image_row(&*obj) {
                    Some(resident) => {
                        (*obj).make_permanent(&resident);
                        // Only tables the main mark will never visit enter the
                        // always-swept registry. Collectible runtime tables stay
                        // out: their ephemeron registration happens when the
                        // mark actually reaches them.
                        if (*obj).kind == HeapObjectKind::VecLike {
                            // SAFETY: `obj` is a live vec-like header in this
                            // heap's promotion walk.
                            self.register_always_swept_weak_header(obj.cast::<VecLikeHeader>());
                        }
                        // Publish each proven image resident directly into
                        // the canonical list. A second head-only splice would
                        // sever the other residents before their edge scan.
                        (*obj).next = self.tenured_objects;
                        self.tenured_objects = obj;
                    }
                    None => {
                        (*obj).promote_to_old_generation();
                        self.link_old_object_world_stopped(stopped, obj);
                    }
                }
                obj = next;
            }
        }
        // Image residents and runtime survivors are already linked to their
        // canonical permanent/ordinary-old lists.
        self.all_objects = std::ptr::null_mut();
        // 1b. PROMOTION PAGE WALK (stage 3): page objects are on no intrusive
        //     list. Classify every ALLOCATED slot (the sweep has already run,
        //     so allocated ≡ survivor) exactly like the list above: an image
        //     resident becomes permanent, a runtime slot is tenured (GEN1) or
        //     left young (GEN0). The per-object header REMAINS the sole
        //     mark-path authority — no page-level flag is consulted by any
        //     mark path. No weak-table registration is needed here (the paged
        //     classes are Float/String/Vector; hash tables stay Box and ride
        //     the list above). A page is retired only when it is FULL and
        //     every allocated slot is a permanent image resident: those slots
        //     can never die, so the sweep may skip the page whole while it
        //     stays in the page-base registry (the ownership oracle keeps
        //     answering "owned" — see C1 on the arena doc). Full pages that
        //     contain any runtime survivor stay sweepable: their dead slots
        //     must be freed later.
        self.promote_arena_pages();
        // 2. Blacken the mapped image.
        self.mark_mapped_image_side_tables();
        // Mapped (pdump) weak hash tables become permanent-black here too (the
        // preloaded image ships several, e.g. `print-number-table` helpers and
        // internal caches). Like tenured weak tables, they would never be
        // re-traced and their entries would be pinned forever; register them so
        // `mark_and_sweep_weak_tables` re-evaluates them every GC.
        let mapped_headers: Vec<*mut VecLikeHeader> = self
            .mapped_veclike_objects
            .iter()
            .map(|object| object.header())
            .collect();
        for header in mapped_headers {
            // SAFETY: every header is a complete live mapped veclike for the
            // dump's lifetime; non-hash-table and strong tables are ignored.
            unsafe {
                self.register_always_swept_weak_header(header);
            }
        }
        // 3. Remember every permanent/mapped/tenured owner that points at a
        //    collectible heap object so a minor re-traces it: permanents and
        //    mapped image objects never trace, and ordinary-old owners are
        //    black during a minor. After promotion the collectible children
        //    are young heap conses and (GEN1) the newly tenured runtime
        //    graph, so this scan retains exactly the edges a minor would
        //    otherwise miss. It covers page-tenured owners too — see the
        //    page walk inside `scan_permanents_for_young_children`.
        self.scan_permanents_for_young_children();
        self.clear_black_births_world_stopped(stopped);
    }

    /// Stage-3 promotion page walk (see the call site in
    /// `promote_and_blacken_world_stopped` for the full rationale). One-shot: runs only at
    /// the single promotion of the first partition cycle.
    pub(super) fn promote_arena_pages(&mut self) {
        // A retired page's slots are all permanent image residents, so the
        // gate is per page: FULL occupancy and no runtime survivor.
        fn walk_one<T: PagedObject>(arena: &mut ObjectArena<T>) {
            for page in &mut arena.pages {
                let mut all_resident = true;
                for word_index in 0..ObjectPage::<T>::ALLOC_WORDS {
                    let mut bits = page.alloc_bits()[word_index];
                    while bits != 0 {
                        let bit = bits.trailing_zeros() as usize;
                        bits &= bits - 1;
                        let index = word_index * usize::BITS as usize + bit;
                        let slot = page.slot_ptr(index) as *mut GcHeader;
                        // Allocated ⇒ survivor of the just-completed sweep.
                        // Plain stores: promotion is STW.
                        // SAFETY: the slot's allocation bit is set, so its
                        // header is initialized storage this stopped heap owns.
                        match ImageResident::from_image_row(unsafe { &*slot }) {
                            Some(resident) => unsafe { (*slot).make_permanent(&resident) },
                            None => {
                                all_resident = false;
                                unsafe { (*slot).promote_to_old_generation() };
                            }
                        }
                    }
                }
                // RETIREMENT: FULL pages whose every slot is an immortal
                // image resident. Such a page can never free a slot again;
                // any page with a runtime survivor stays sweepable so its
                // dead slots are reclaimed. A full page has an empty free
                // list and is off the partial chain by construction.
                if all_resident && page.allocated() == ObjectPage::<T>::SLOTS {
                    page.retire_full();
                }
            }
        }
        walk_one(&mut self.float_arena);
        walk_one(&mut self.string_arena);
        walk_one(&mut self.vector_arena);
        walk_one(&mut self.bytecode_arena);
        walk_one(&mut self.lambda_arena);
        walk_one(&mut self.macro_arena);
        walk_one(&mut self.record_arena);
        walk_one(&mut self.symbol_with_pos_arena);
        walk_one(&mut self.marker_arena);
        walk_one(&mut self.bignum_arena);
        walk_one(&mut self.bool_vector_arena);
    }

    /// Scan every permanent object (mapped dump + tenured old gen) for edges to
    /// young heap objects and add such permanents to the remembered set. Used
    /// at promotion and re-buildable on demand; the result is seeded each cycle.
    pub(super) fn scan_permanents_for_young_children(&mut self) {
        let single_mapped = self.mapped_spans.single_span();
        let owners_to_remember = {
            let batch = crate::intern::CanonicalBatchSnapshot::try_begin();
            let scanned =
                self.collect_mapped_owners_with_collectible_children(single_mapped, batch.as_ref());
            if let Some(ref snapshot) = batch
                && !snapshot.is_consistent()
            {
                // A concurrent symbol publication overlapped the speculative
                // batch read; re-scan with per-symbol checked reads.
                self.collect_mapped_owners_with_collectible_children(single_mapped, None)
            } else {
                scanned
            }
        };
        for owner in owners_to_remember {
            self.remember_owner(owner);
        }
        // -- tenured heap objects (old generation) --
        let tenured: Vec<*mut GcHeader> = {
            let mut out = Vec::new();
            let mut obj = self.tenured_objects;
            while !obj.is_null() {
                unsafe {
                    out.push(obj);
                    obj = (*obj).next;
                }
            }
            let mut old = self.generational.old_objects;
            while !old.is_null() {
                out.push(old);
                old = unsafe { (*old).gc_link() };
            }
            out
        };
        for header in tenured {
            // SAFETY: object header was walked from `self`'s live arena/boxed partition during world-stopped GC.
            unsafe {
                self.remember_tenured_owner_if_collectible_children_with_span(header, single_mapped)
            };
        }
        // -- PAGE-TENURED objects (stage 3): the arenas' tenured slots are on
        //    no intrusive list, so the walk above never sees them. They MUST
        //    be scanned here: heap CONSES never tenure, so a page-tenured
        //    vector whose element (or string whose interval plist) references
        //    a cons has a YOUNG child RIGHT AT promotion — the design note
        //    "page-tenured objects have no young children at promotion" is
        //    false for exactly this cons-child case, and skipping the walk
        //    would sweep such a cons on the next cycle while its
        //    permanently-black owner (never re-traced) still points at it: a
        //    UAF (regression-tested by
        //    tenured_page_vector_keeps_young_cons_child_alive). ONGOING
        //    (post-promotion) edges are separately caught by the write
        //    barrier: `value_is_tenured` answers through the page-span
        //    oracle — retired pages included — so `record_heap_write` keeps
        //    remembering mutated page-tenured owners. --
        for header in self.collect_tenured_page_slot_headers() {
            // SAFETY: `collect_tenured_page_slot_headers` returns live allocated page slots.
            unsafe {
                self.remember_tenured_owner_if_collectible_children_with_span(header, single_mapped)
            };
        }
    }

    fn collect_mapped_owners_with_collectible_children(
        &self,
        single_mapped: Option<(usize, usize)>,
        canonical_batch: Option<&crate::intern::CanonicalBatchSnapshot>,
    ) -> Vec<TaggedValue> {
        let mut owners_to_remember: Vec<TaggedValue> = Vec::new();
        // -- mapped vectorlike --
        for object in &self.mapped_veclike_objects {
            let ptr = object.header();
            // SAFETY: object header was walked from `self`'s live mapped partition during world-stopped GC.
            if unsafe {
                self.veclike_has_young_child_with_span(ptr, single_mapped, canonical_batch)
            } {
                owners_to_remember
                    .push(unsafe { TaggedValue::from_veclike_ptr(ptr as *const VecLikeHeader) });
            }
        }
        // -- mapped conses --
        for range in &self.mapped_cons_ranges {
            let start = range.start();
            let len = range.len();
            for i in 0..len {
                let cell = unsafe { start.add(i) };
                let car = unsafe { (*cell).load_car() };
                let cdr = unsafe { (*cell).load_cdr() };
                if self.permanent_child_needs_trace_with_span(car, single_mapped, canonical_batch)
                    || self.permanent_child_needs_trace_with_span(
                        cdr,
                        single_mapped,
                        canonical_batch,
                    )
                {
                    owners_to_remember.push(unsafe { TaggedValue::from_cons_ptr(cell) });
                }
            }
        }
        // -- mapped strings (text-prop intervals) --
        for object in &self.mapped_string_objects {
            let ptr = object.ptr();
            let intervals = unsafe { (*ptr).data.intervals() };
            if !intervals.is_empty() {
                let mut has_collectible = false;
                intervals.for_each_root(|root| {
                    if !has_collectible
                        && self.permanent_child_needs_trace_with_span(
                            root,
                            single_mapped,
                            canonical_batch,
                        )
                    {
                        has_collectible = true;
                    }
                });
                if has_collectible {
                    owners_to_remember.push(unsafe { TaggedValue::from_string_ptr(ptr) });
                }
            }
        }
        owners_to_remember
    }

    /// Insert a tenured (list or page) owner into the remembered set if any
    /// of its direct heap children is collectible — young (a heap cons) or,
    /// for an immutable permanent, any non-permanent heap object. Floats have
    /// no children.
    ///
    /// Both permanent and ordinary-old tenured owners need this: a permanent
    /// (or mapped) owner never traces again, and an ordinary-old owner is
    /// black during a minor (GEN1), so a missed edge would let the sweep free
    /// a live child.
    ///
    /// # Safety
    /// `header` must point to a live, initialized GC object owned by this heap
    /// while the mutator world is stopped for collector inspection.
    unsafe fn remember_tenured_owner_if_collectible_children_with_span(
        &mut self,
        header: *mut GcHeader,
        single_mapped: Option<(usize, usize)>,
    ) {
        let kind = unsafe { (*header).kind };
        let has_collectible = match kind {
            // SAFETY: caller guarantees `header` points to a live tenured `GcHeader` owned by `self`.
            HeapObjectKind::VecLike => unsafe {
                self.veclike_has_young_child_with_span(
                    header as *mut VecLikeHeader,
                    single_mapped,
                    None,
                )
            },
            // SAFETY: caller guarantees `header` points to a live tenured `GcHeader` owned by `self`.
            HeapObjectKind::String => {
                let intervals = unsafe { (*(header as *const StringObj)).data.intervals() };
                if intervals.is_empty() {
                    false
                } else {
                    let mut found = false;
                    intervals.for_each_root(|root| {
                        if !found
                            && self.permanent_child_needs_trace_with_span(root, single_mapped, None)
                        {
                            found = true;
                        }
                    });
                    found
                }
            }
            HeapObjectKind::Float => false,
        };
        if has_collectible {
            let value = match kind {
                HeapObjectKind::VecLike => unsafe {
                    TaggedValue::from_veclike_ptr(header as *const VecLikeHeader)
                },
                HeapObjectKind::String => unsafe {
                    TaggedValue::from_string_ptr(header as *mut StringObj)
                },
                HeapObjectKind::Float => return,
            };
            self.remember_owner(value);
        }
    }

    /// Whether a direct child of the veclike at `ptr` is YOUNG
    /// ([`Self::is_heap_young`]). Visits the children in place and
    /// short-circuits on the first collectible child.
    ///
    /// # Safety
    /// `ptr` must point to a live, initialized veclike object whose payload is
    /// readable under collector exclusivity.
    unsafe fn veclike_has_young_child_with_span(
        &self,
        ptr: *mut VecLikeHeader,
        single_mapped: Option<(usize, usize)>,
        canonical_batch: Option<&crate::intern::CanonicalBatchSnapshot>,
    ) -> bool {
        let mut sink = FindCollectibleChild {
            heap: self,
            single_mapped,
            canonical_batch,
            found: false,
        };
        // SAFETY: caller guarantees `ptr` points to a live `VecLikeHeader` owned by `self`.
        unsafe {
            Self::for_each_veclike_child(self.collector_tables(), ptr, &mut sink);
        }
        sink.found
    }

    /// Cold first-partition scan: permanent owners never trace again, so
    /// preserve their edges to all collectible generations and symbol ids.
    #[inline(always)]
    fn permanent_child_needs_trace_with_span(
        &self,
        value: TaggedValue,
        single_mapped: Option<(usize, usize)>,
        canonical_batch: Option<&crate::intern::CanonicalBatchSnapshot>,
    ) -> bool {
        if let crate::tagged::value::ValueKind::Symbol(id) = value.gc_kind() {
            if let Some(batch) = canonical_batch
                && let Some(is_canonical) = batch.is_canonical_speculative(id)
            {
                return !is_canonical;
            }
            return !crate::intern::is_canonical_id_for_gc(id);
        }
        let Some(addr) = Self::value_heap_addr(value) else {
            return false;
        };
        if let Some((lo, hi)) = single_mapped {
            if addr >= lo && addr < hi {
                return false;
            }
        } else if self.is_mapped_addr(addr) {
            return false;
        }
        if value.is_cons() {
            return self.old_cons_trailer(value).is_some();
        }
        // Every non-cons heap-tagged value points at a `GcHeader`-prefixed
        // object (arena, boxed, or leaked static; mapped objects were excluded
        // above). Checking the permanent bit straight from the header skips
        // the 8-probe ownership oracle for every permanent tenured child.
        if unsafe { (*(addr as *const GcHeader)).generation.permanent() } {
            return false;
        }
        self.owns_heap_value_object(value, addr)
    }

    /// True if `value` is a tenured (old-gen) heap non-cons object.
    ///
    /// Gates on OWNERSHIP first, so the page-span oracle must keep answering
    /// "owned" for RETIRED pages (C1): a retired-page tenured object that
    /// answered not-owned here would read as neither mapped nor tenured, the
    /// write barrier (`record_heap_write`) would skip its first
    /// post-retirement tenured→young edge, the child would never be re-seeded
    /// (`seed_mapped_remembered`) and would be swept while live.
    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn value_is_tenured(&self, value: TaggedValue) -> bool {
        if value.is_cons() {
            return false;
        }
        let Some(addr) = Self::value_heap_addr(value) else {
            return false;
        };
        // Every non-cons heap-tagged value points at a `GcHeader`-prefixed
        // object (arena, boxed, leaked static, or mapped), so the bit is read
        // straight from the header: the ownership oracle it replaced on the
        // write-barrier path was eight hash probes (seven arena page maps and
        // the boxed-object set) per tracked write, ~170 Ir on the org op.
        // Mapped objects are excluded by the barrier's `owner_is_mapped`
        // check before this runs; anything else the oracle would have
        // rejected (a leaked static) carries `tenured == false` anyway.
        let tenured = unsafe { (*(addr as *const GcHeader)).tenured };
        debug_assert!(
            !tenured || self.owns_heap_value_object(value, addr),
            "a tenured header outside the owned heap: {value:?}"
        );
        tenured
    }

    /// Mark every mapped (image) object in the side tables before the
    /// stop-the-world first partition cycle's flat seed
    /// ([`Self::seed_all_mapped_children`]), which pushes the heap children
    /// of every mapped object whether or not the roots reach it. The mark
    /// then finds an image object already marked when a root or a child
    /// reaches it, instead of tracing it again: the first cycle traced each
    /// reached image veclike twice and walked the image's cons spines twice.
    ///
    /// Only for the stop-the-world entry. In the armed CONCURRENT first
    /// cycle the GC thread defers the veclike kinds it cannot trace
    /// (byte-code, lambdas, hash tables, ...) and the termination traces
    /// their children only while the side bit is clear, so a pre-mark there
    /// would sweep those children.
    fn premark_mapped_image(&mut self) {
        self.mark_mapped_image_side_tables();
        self.image_premarked = true;
    }

    /// Set the side-table mark of every mapped object.
    fn mark_mapped_image_side_tables(&mut self) {
        for range in &mut self.mapped_cons_ranges {
            range.mark_all();
        }
        for range in &mut self.mapped_float_ranges {
            range.mark_all();
        }
        for object in &mut self.mapped_veclike_objects {
            object.set_marked(true);
        }
        for object in &mut self.mapped_string_objects {
            object.set_marked(true);
        }
    }

    /// First-cycle only: seed the heap children of EVERY mapped object so they
    /// survive the cycle's sweep. Dumped objects are never freed, so a heap
    /// object referenced only by an (otherwise unreachable) dumped object must
    /// still be kept — otherwise it would be swept and the dumped object would
    /// be left holding a dangling pointer once the image is blackened.
    pub(super) fn seed_all_mapped_children(&mut self) {
        self.seed_mapped_veclike_and_string_children();
        let cons_ranges: Vec<(*mut ConsCell, usize)> = self
            .mapped_cons_ranges
            .iter()
            .map(|range| (range.start(), range.len()))
            .collect();
        for (start, len) in cons_ranges {
            for i in 0..len {
                let cell = unsafe { start.add(i) };
                let car = unsafe { (*cell).load_car() };
                let cdr = unsafe { (*cell).load_cdr() };
                self.seed_image_child(car, "first-cycle-mapped-cons-car");
                self.seed_image_child(cdr, "first-cycle-mapped-cons-cdr");
            }
        }
    }

    /// The veclike + string-interval half of [`Self::seed_all_mapped_children`]
    /// (STW path).
    pub(super) fn seed_mapped_veclike_and_string_children(&mut self) {
        let veclike: Vec<*mut VecLikeHeader> = self
            .mapped_veclike_objects
            .iter()
            .map(MappedVecLikeObject::header)
            .collect();
        for ptr in veclike {
            #[cfg(any(test, feature = "test-support"))]
            {
                self.mapped_veclike_traces += 1;
            }
            let pushed_from = self.gray_queue.len();
            unsafe { self.trace_veclike(ptr) };
            if self.image_premarked {
                self.drop_image_values_from_gray_queue(pushed_from);
            }
        }
        self.seed_mapped_string_children();
    }

    /// [`Self::mark_or_push_child`] for a child of an image object in the
    /// flat seed. While the image is pre-marked (`premark_mapped_image`), a
    /// child inside the image needs no push: it is already marked, so popping
    /// it would do nothing, and this same walk seeds its own heap children.
    /// The first cycle's mark used to pop ~145K such conses from the image's
    /// list spines alone.
    #[inline]
    fn seed_image_child(&mut self, val: TaggedValue, origin: &str) {
        if self.image_premarked && val.is_heap_object() && self.owner_is_mapped(val) {
            return;
        }
        self.mark_or_push_child(val, origin);
    }

    /// Drop the values inside the image from `gray_queue[from..]`, keeping
    /// the order of the rest: what `trace_veclike` pushed for one image
    /// object, filtered as [`Self::seed_image_child`] filters. Only while the
    /// image is pre-marked.
    fn drop_image_values_from_gray_queue(&mut self, from: usize) {
        debug_assert!(self.image_premarked);
        let mut kept = from;
        for read in from..self.gray_queue.len() {
            let value = self.gray_queue[read];
            if !self.owner_is_mapped(value) {
                self.gray_queue[kept] = value;
                kept += 1;
            }
        }
        self.gray_queue.truncate(kept);
    }

    /// String-interval children only: interval trees carry no concurrent-read
    /// guarantee, so the concurrent first cycle keeps THIS part in the start
    /// handshake while staging veclikes (atomic-read slots) and cons ranges
    /// for the GC thread.
    pub(super) fn seed_mapped_string_children(&mut self) {
        let strings: Vec<*mut StringObj> = self
            .mapped_string_objects
            .iter()
            .map(MappedStringObject::ptr)
            .collect();
        for ptr in strings {
            let mut roots: Vec<TaggedValue> = Vec::new();
            let intervals = unsafe { (*ptr).data.intervals() };
            if !intervals.is_empty() {
                intervals.for_each_root(|root| roots.push(root));
            }
            for root in roots {
                self.seed_image_child(root, "first-cycle-mapped-string-interval");
            }
        }
    }

    /// Seed the gray queue with the heap children of every dumped object that
    /// has been mutated since load (the dump remembered set). Because the dump
    /// is black, `mark_value` would otherwise never re-trace these, so we
    /// enqueue their children directly. Mapped children are already black and
    /// are skipped when popped; only heap children get marked.
    pub(super) fn seed_mapped_remembered(&mut self) {
        // Handshake instrumentation: owners re-scanned + wall cost, routed to
        // the start/termination slot by the caller. The remembered set is
        // append-only (never cleared), so this count is the monotonic-growth
        // probe as well.
        let seed_t0 = std::time::Instant::now();
        self.last_remembered_seed_roots = self.mapped_remembered.len();
        self.handshake.probe_mapped_remembered = self.mapped_remembered.len();
        if self.mapped_remembered.is_empty() {
            self.last_remembered_seed_us = 0;
            return;
        }
        // Walk the set in place (taken out for the borrow, not copied); an
        // owner inserted meanwhile would be merged back.
        let owners = std::mem::take(&mut self.mapped_remembered);
        for &bits in &owners {
            self.push_value_children_to_gray(
                unsafe {
                    /* SAFETY: value-internal construction from a real Value */
                    TaggedValue::from_bits(bits)
                },
                "remembered-dump-child",
            );
        }
        let inserted = std::mem::replace(&mut self.mapped_remembered, owners);
        self.mapped_remembered.extend(inserted);
        self.last_remembered_seed_us = seed_t0.elapsed().as_micros() as u64;
    }

    /// Push every heap child of `owner` onto the gray queue (re-trace its
    /// outgoing references). Unlike `mark_value`, this does NOT consult the
    /// owner's own mark bit, so it re-examines an already-black owner's slots —
    /// exactly what the incremental-update barrier and the dump remembered set
    /// both need. Mirrors `trace_veclike`/cons/string child enumeration.
    pub(super) fn push_value_children_to_gray(&mut self, owner: TaggedValue, origin: &'static str) {
        if owner.is_cons() {
            let ptr = owner.gc_cons_ptr();
            let car = unsafe { (*ptr).load_car() };
            let cdr = unsafe { (*ptr).load_cdr() };
            self.mark_or_push_child(car, origin);
            self.mark_or_push_child(cdr, origin);
        } else if owner.is_veclike() {
            if let Some(ptr) = owner.gc_veclike_ptr() {
                // A dumped/tenured WEAK hash table is permanent-black, so the main
                // mark never re-runs `trace_veclike` on it and it would otherwise
                // never re-register for the weak sweep. Register it here (the
                // remembered-set / SATB / permanent scan is the ONLY path that
                // reaches such a table) and push only its NON-weak children
                // (custom test/hash closures) strongly. Its weak keys/values are
                // deliberately NOT traced here — `mark_and_sweep_weak_tables`
                // (which runs at every mark termination, before
                // `verify_dump_partition`) decides per-entry survival against the
                // current marks and physically removes the dead entries, so the
                // verifier never sees an unmarked weak child. This mirrors GNU's
                // `mark_object` PVEC_HASH_TABLE (alloc.c): weak tables register
                // themselves and do NOT mark their contents.
                // SAFETY: `ptr` was decoded from a live `VecLike` `TaggedValue` during marking.
                if let Some(weak_children) = unsafe { self.register_weak_hash_table_for_sweep(ptr) }
                {
                    for child in weak_children {
                        self.mark_or_push_child(child, origin);
                    }
                } else {
                    // STRONG enumeration for every other veclike (and non-weak
                    // hash tables): the remembered-set / SATB paths and the
                    // dump-partition verifier require every heap child of a
                    // permanent owner to be marked, or it is swept while still
                    // referenced (UAF).
                    // SAFETY: `ptr` was decoded from a live `VecLike` `TaggedValue` during marking.
                    unsafe {
                        Self::for_each_veclike_child(
                            self.collector_tables(),
                            ptr as *mut VecLikeHeader,
                            &mut VisitChild(|child| {
                                self.mark_or_push_child(child, origin);
                            }),
                        );
                    }
                }
            }
        } else if owner.is_string()
            && let Some(ptr) = owner.gc_string_ptr()
        {
            let intervals = unsafe { (*ptr).data.intervals() };
            if !intervals.is_empty() {
                intervals.for_each_root(|root| {
                    self.mark_or_push_child(root, origin);
                });
            }
        }
        // Floats have no heap children.
    }

    /// Is `value` currently marked? Covers heap and mapped objects of every
    /// category. Read by the weak-table sweep (`mark_and_sweep_weak_tables`)
    /// and by the dump-partition and tricolor verifiers.
    ///
    /// An object in the mapped image counts as marked throughout the
    /// CONCURRENT first partition cycle. That cycle never side-marks in-span
    /// objects -- the GC thread drops in-span children, and only termination
    /// roots or deferred unported kinds reach the rest -- so their side bits
    /// read "unmarked" at termination, and the weak sweep removed entries
    /// whose weak side was live image data reachable only through, say, a
    /// symbol's value cell (GNU keeps them). Image objects are never freed,
    /// and `promote_and_blacken_world_stopped` marks every one of them at the end of this
    /// same cycle, which is what every later cycle reads; this answers the
    /// same way one cycle earlier. The stop-the-world first cycle reads the
    /// side bits, which its pre-mark (`premark_mapped_image`) has set for
    /// the whole image: the same answer again.
    pub(super) fn is_value_marked(&self, value: TaggedValue) -> bool {
        if let crate::tagged::value::ValueKind::Symbol(id) = value.gc_kind() {
            // Skipping old owners removes their historical symbol-mark
            // repair. Symbol ids have no generation byte, so retain them
            // conservatively on minors; current full cycles still mark them.
            return self.is_minor_collection()
                || crate::intern::is_canonical_id_for_gc(id)
                || self.marked_symbols.contains(id);
        }
        let image_live = self.partition_dump && !self.dump_blackened && self.first_cycle_concurrent;
        if value.is_cons() {
            let ptr = value.gc_cons_ptr();
            if ConsBlock::ptr_is_cell_aligned(ptr) {
                let base = ConsBlock::block_base_for_ptr(ptr);
                let found = match self.chunk_map.as_ref() {
                    Some(map) => {
                        let entry = map.get(ptr as usize);
                        entry.is(ChunkClass::Cons).then(|| entry.index())
                    }
                    None => self.cons_block_index_by_base.get(&base).copied(),
                };
                if let Some(idx) = found {
                    let block = &self.cons_blocks[idx];
                    return (self.is_minor_collection()
                        && block.trailer().is_old(ConsBlock::index_of_ptr(ptr)))
                        || block.is_marked_ptr(ptr);
                }
            }
            return self
                .mapped_cons_ranges
                .iter()
                .find(|range| range.contains_ptr(ptr))
                .map(|range| image_live || range.is_marked_ptr(ptr))
                .unwrap_or(false);
        }
        let Some(addr) = Self::value_heap_addr(value) else {
            return true;
        };
        if self.owns_heap_value_object(value, addr) {
            // Heap-owned non-cons: every such object starts with a `GcHeader`
            // (`StringObj`/`FloatObj` headers and `VecLikeHeader.gc` are all
            // at offset 0). TENURED SHORT-CIRCUIT before the bit read:
            // `promote_and_blacken_world_stopped` never removes tenured objects from
            // `non_cons_object_addrs`, and a tenured bit froze at promotion,
            // so interpreting it against the current parity would read
            // "unmarked" on every other cycle — spurious partition/tricolor
            // verifier panics and needless old-gen concern. Tenured ≡ marked.
            let header = addr as *const GcHeader;
            if unsafe { (*header).black_by_generation(self.collection_scope()) } {
                return true;
            }
            return unsafe { (*header).is_marked_at(self.mark_parity) };
        }
        // A non-cons object that is neither heap-owned nor mapped is a static,
        // never-swept runtime object (e.g. a `Subr`) — permanently live, so
        // treat it as marked (`unwrap_or(true)`). This relies on the dump
        // partition keeping every dump-referenced heap object live, so a
        // not-owned/not-mapped pointer is never a dangling reference.
        if value.is_string() {
            return self
                .mapped_string_index_by_addr
                .get(&addr)
                .map(|&i| image_live || self.mapped_string_objects[i].is_marked())
                .unwrap_or(true);
        }
        if value.is_float() {
            let ptr = addr as *const FloatObj;
            return self
                .mapped_float_ranges
                .iter()
                .find(|range| range.contains_ptr(ptr))
                .map(|range| image_live || range.is_marked_ptr(ptr))
                .unwrap_or(true);
        }
        if value.is_veclike() {
            return self
                .mapped_veclike_index_by_addr
                .get(&addr)
                .map(|&i| image_live || self.mapped_veclike_objects[i].is_marked())
                .unwrap_or(true);
        }
        true
    }

    /// Verify mapped/permanent owners and ordinary-old cons, Box and arena
    /// owners. Used by VERIFY_PARTITION and independently at each verified
    /// minor's termination, before promotion or sweep. Every direct child
    /// must be live according to this cycle's mark/generation predicate.
    /// All mutators are stopped: these temporary Rust Value containers cannot
    /// reach a Lisp allocation or safepoint while enumerating their children.
    /// Bare-symbol side-table liveness and runtime roots need separate tests.
    #[cold]
    #[inline(never)]
    pub(super) fn verify_dump_partition(&mut self) {
        debug_assert!(!self.alloc_regions_open(), "verifier with an open region");
        let mut violations: std::collections::BTreeMap<String, usize> =
            std::collections::BTreeMap::new();
        let mut sample: Option<usize> = None;
        let mut record = |owner: &str, child: TaggedValue| {
            let child_kind = if child.is_cons() {
                "cons".to_string()
            } else if child.is_string() {
                "string".to_string()
            } else if child.is_float() {
                "float".to_string()
            } else if child.is_veclike() {
                format!("{:?}", child.gc_veclike_type())
            } else {
                "other".to_string()
            };
            *violations
                .entry(format!("{owner} -> {child_kind}"))
                .or_insert(0) += 1;
            sample.get_or_insert(child.0);
        };

        // Mapped veclike objects (char-tables etc.), grouped by owner type.
        let veclike: Vec<(*mut VecLikeHeader, VecLikeType)> = self
            .mapped_veclike_objects
            .iter()
            .map(|o| (o.header(), unsafe { (*o.header()).type_tag }))
            .collect();
        for (ptr, ty) in veclike {
            let owner = format!("{ty:?}");
            // SAFETY: object header was walked from `self`'s live arena/boxed partition during world-stopped GC.
            for child in unsafe { self.collect_veclike_children(ptr) } {
                if child.is_heap_object() && !self.is_value_marked(child) {
                    record(&owner, child);
                }
            }
        }
        // Mapped conses.
        let cons_ranges: Vec<(*mut ConsCell, usize)> = self
            .mapped_cons_ranges
            .iter()
            .map(|range| (range.start(), range.len()))
            .collect();
        for (start, len) in cons_ranges {
            for i in 0..len {
                let cell = unsafe { start.add(i) };
                for child in [unsafe { (*cell).load_car() }, unsafe { (*cell).load_cdr() }] {
                    if child.is_heap_object() && !self.is_value_marked(child) {
                        record("Cons", child);
                    }
                }
            }
        }
        // Mapped strings (text-property intervals).
        let strings: Vec<*mut StringObj> = self
            .mapped_string_objects
            .iter()
            .map(MappedStringObject::ptr)
            .collect();
        for ptr in strings {
            let mut roots: Vec<TaggedValue> = Vec::new();
            let intervals = unsafe { (*ptr).data.intervals() };
            if !intervals.is_empty() {
                intervals.for_each_root(|root| roots.push(root));
            }
            for child in roots {
                if child.is_heap_object() && !self.is_value_marked(child) {
                    record("String", child);
                }
            }
        }
        // Tenured heap objects (old generation): their direct heap children
        // must also be marked, or a survival-promoted permanent mutated to
        // point at a young object would free it.
        let tenured: Vec<*mut GcHeader> = {
            let mut out = Vec::new();
            let mut obj = self.tenured_objects;
            while !obj.is_null() {
                unsafe {
                    out.push(obj);
                    obj = (*obj).next;
                }
            }
            let mut old = self.generational.old_objects;
            while !old.is_null() {
                out.push(old);
                old = unsafe { (*old).gc_link() };
            }
            out
        };
        for header in tenured {
            if !unsafe {
                (*header).black_by_generation(self.collection_scope())
                    || (*header).is_marked_at(self.mark_parity)
            } {
                continue;
            }
            let kind = unsafe { (*header).kind };
            let owner = if kind == HeapObjectKind::VecLike {
                format!("tenured:{:?}@{header:p}", unsafe {
                    (*(header as *const VecLikeHeader)).type_tag
                })
            } else {
                format!("tenured:{kind:?}@{header:p}")
            };
            // SAFETY: object header was walked from `self`'s live arena/boxed partition during world-stopped GC.
            let children: Vec<TaggedValue> = unsafe { self.heap_object_children(header) };
            for child in children {
                if child.is_heap_object() && !self.is_value_marked(child) {
                    record(&owner, child);
                }
            }
        }
        // TENURED PAGE SLOTS (stage 3): page-tenured strings/vectors are on
        // NO intrusive list — without this walk they would be INVISIBLE to
        // this detector and a missed tenured→young barrier edge on them
        // would pass verification straight into a UAF. Allocated-bit-first;
        // clear-bit slot bytes are garbage.
        for header in self.collect_tenured_page_slot_headers() {
            if !unsafe {
                (*header).black_by_generation(self.collection_scope())
                    || (*header).is_marked_at(self.mark_parity)
            } {
                continue;
            }
            let kind = unsafe { (*header).kind };
            let owner = if kind == HeapObjectKind::VecLike {
                format!("tenured-page:{:?}@{header:p}", unsafe {
                    (*(header as *const VecLikeHeader)).type_tag
                })
            } else {
                format!("tenured-page:{kind:?}@{header:p}")
            };
            // SAFETY: object header was walked from `self`'s live arena/boxed partition during world-stopped GC.
            for child in unsafe { self.heap_object_children(header) } {
                if child.is_heap_object() && !self.is_value_marked(child) {
                    record(&owner, child);
                }
            }
        }

        // Ordinary old conses are black during a minor even when their mark
        // bit is clear. Include their children here so partition verification
        // catches a missed old-to-young edge before the young child is freed.
        for block in &self.cons_blocks {
            for i in 0..block.next_index() {
                if !block.trailer().is_old(i)
                    || (!self.is_minor_collection() && !block.trailer().is_marked(i))
                {
                    continue;
                }
                let cell = unsafe { block.cells_ptr().add(i) };
                for child in [unsafe { (*cell).load_car() }, unsafe { (*cell).load_cdr() }] {
                    if child.is_heap_object() && !self.is_value_marked(child) {
                        record("old:Cons", child);
                    }
                }
            }
        }

        if !violations.is_empty() {
            let total: usize = violations.values().sum();
            tracing::error!(total, "DUMP_PARTITION_VIOLATIONS");
            for (k, n) in &violations {
                tracing::error!(count = n, edge = %k, "DUMP_PARTITION_VIOLATION");
            }
            panic!(
                "dump-partition verification: {total} unmarked heap children of mapped, permanent or old objects \
                 (sample value={:#x}, edges={violations:?}) — write barrier missed an owner mutation (UAF risk). \
                 See DUMP_PARTITION_VIOLATIONS above.",
                sample.unwrap_or(0)
            );
        }
    }

    /// Verification gate for incremental marking (env `NEOVM_GC_VERIFY_PARTITION`,
    /// incremental builds). Complements `verify_dump_partition`, which covers
    /// mapped + tenured owners: this checks the remaining black objects —
    /// YOUNG non-cons (`all_objects`) and every marked heap CONS — for the
    /// strong tri-color invariant (no black object points to a white object).
    /// A violation means the incremental-update barrier missed a black->white
    /// edge created by the mutator during marking (a UAF about to happen).
    /// Panics on the first batch of violations. Expensive; verification only.
    pub(super) fn verify_incremental_tricolor(&mut self) {
        debug_assert!(!self.alloc_regions_open(), "verifier with an open region");
        let mut violations: std::collections::BTreeMap<String, usize> =
            std::collections::BTreeMap::new();
        let mut sample: Option<usize> = None;

        // -- Young non-cons objects that are marked (black). `all_objects` is
        //    young-only (tenured objects live on `tenured_objects`), so the
        //    parity interpretation applies to every node. --
        let young: Vec<*mut GcHeader> = {
            let mut out = Vec::new();
            let parity = self.mark_parity;
            let mut obj = self.all_objects;
            while !obj.is_null() {
                unsafe {
                    if (*obj).is_marked_at(parity) {
                        out.push(obj);
                    }
                    obj = (*obj).next;
                }
            }
            out
        };
        for header in young {
            let kind = unsafe { (*header).kind };
            // SAFETY: object header was walked from `self`'s live arena/boxed partition during world-stopped GC.
            let children: Vec<TaggedValue> = unsafe { self.heap_object_children(header) };
            let owner = format!("young:{kind:?}");
            for child in children {
                if child.is_heap_object() && !self.is_value_marked(child) {
                    *violations.entry(owner.clone()).or_insert(0) += 1;
                    sample.get_or_insert(child.0);
                }
            }
        }

        // -- YOUNG PAGE SLOTS that are marked (black), stage 3: page
        //    strings/vectors/floats are on NO intrusive list — without this
        //    walk a black page string/vector pointing at a white object would
        //    be INVISIBLE to this detector (a live hole in the black→white
        //    scan). Allocated-bit-first; tenured slots are covered by
        //    `verify_dump_partition`'s tenured-page walk. --
        for header in self.collect_young_marked_page_slot_headers() {
            let kind = unsafe { (*header).kind };
            let owner = format!("young-page:{kind:?}");
            // SAFETY: object header was walked from `self`'s live arena/boxed partition during world-stopped GC.
            for child in unsafe { self.heap_object_children(header) } {
                if child.is_heap_object() && !self.is_value_marked(child) {
                    *violations.entry(owner.clone()).or_insert(0) += 1;
                    sample.get_or_insert(child.0);
                }
            }
        }

        // -- Every marked heap cons cell: car/cdr must be marked. --
        let blocks: Vec<(*mut ConsCell, usize)> = self
            .cons_blocks
            .iter()
            .map(|b| (b.cells_ptr(), b.next_index()))
            .collect();
        for (cells, count) in blocks {
            for i in 0..count {
                let cell = unsafe { cells.add(i) };
                if !self.is_value_marked(unsafe { TaggedValue::from_cons_ptr(cell) }) {
                    continue;
                }
                for child in [unsafe { (*cell).load_car() }, unsafe { (*cell).load_cdr() }] {
                    if child.is_heap_object() && !self.is_value_marked(child) {
                        *violations.entry("young:Cons".to_string()).or_insert(0) += 1;
                        sample.get_or_insert(child.0);
                    }
                }
            }
        }

        if !violations.is_empty() {
            let total: usize = violations.values().sum();
            eprintln!("INCREMENTAL_TRICOLOR_VIOLATIONS total={total}");
            for (k, n) in &violations {
                eprintln!("  {n:>6}  {k}");
            }
            panic!(
                "incremental tri-color verification: {total} black->white edges \
                 (sample value={:#x}) — the incremental-update barrier missed a mutation \
                 (UAF risk). See INCREMENTAL_TRICOLOR_VIOLATIONS above.",
                sample.unwrap_or(0)
            );
        }
    }

    /// Direct heap children of any owned non-cons object by header, for the
    /// verifiers and the promotion-time permanents scan: veclike slots,
    /// string text-property interval roots, floats none.
    ///
    /// # Safety
    /// `header` must point to a live, initialized GC object owned by this heap
    /// whose payload is readable without concurrent mutation.
    pub(super) unsafe fn heap_object_children(&self, header: *mut GcHeader) -> Vec<TaggedValue> {
        match unsafe { (*header).kind } {
            // SAFETY: caller guarantees `ptr` points to a live `VecLikeHeader` owned by `self`.
            HeapObjectKind::VecLike => unsafe {
                self.collect_veclike_children(header as *mut VecLikeHeader)
            },
            HeapObjectKind::String => {
                let mut roots = Vec::new();
                let intervals = unsafe { (*(header as *const StringObj)).data.intervals() };
                if !intervals.is_empty() {
                    intervals.for_each_root(|root| roots.push(root));
                }
                roots
            }
            HeapObjectKind::Float => Vec::new(),
        }
    }

    /// Every allocated page slot (all class arenas) whose header is
    /// TENURED, as `GcHeader` pointers. Allocated-bit-first walk.
    pub(super) fn collect_tenured_page_slot_headers(&self) -> Vec<*mut GcHeader> {
        let mut out: Vec<*mut GcHeader> = Vec::new();
        let mut push = |header: *mut GcHeader| {
            if unsafe { (*header).tenured } {
                out.push(header);
            }
        };
        for slot in self.float_arena.collect_allocated_slots() {
            push(slot as *mut GcHeader);
        }
        for slot in self.string_arena.collect_allocated_slots() {
            push(slot as *mut GcHeader);
        }
        for slot in self.vector_arena.collect_allocated_slots() {
            push(slot as *mut GcHeader);
        }
        for slot in self.bytecode_arena.collect_allocated_slots() {
            push(slot as *mut GcHeader);
        }
        for slot in self.lambda_arena.collect_allocated_slots() {
            push(slot as *mut GcHeader);
        }
        for slot in self.macro_arena.collect_allocated_slots() {
            push(slot as *mut GcHeader);
        }
        for slot in self.record_arena.collect_allocated_slots() {
            push(slot as *mut GcHeader);
        }
        for slot in self.symbol_with_pos_arena.collect_allocated_slots() {
            push(slot as *mut GcHeader);
        }
        for slot in self.marker_arena.collect_allocated_slots() {
            push(slot as *mut GcHeader);
        }
        for slot in self.bignum_arena.collect_allocated_slots() {
            push(slot as *mut GcHeader);
        }
        for slot in self.bool_vector_arena.collect_allocated_slots() {
            push(slot as *mut GcHeader);
        }
        out
    }

    /// Every allocated page slot (all class arenas) that is YOUNG and
    /// MARKED at the current parity (black), as `GcHeader` pointers.
    pub(super) fn collect_young_marked_page_slot_headers(&self) -> Vec<*mut GcHeader> {
        let parity = self.mark_parity;
        let scope = self.collection_scope();
        let mut out: Vec<*mut GcHeader> = Vec::new();
        let mut push = |header: *mut GcHeader| unsafe {
            if !(*header).black_by_generation(scope) && (*header).is_marked_at(parity) {
                out.push(header);
            }
        };
        for slot in self.float_arena.collect_allocated_slots() {
            push(slot as *mut GcHeader);
        }
        for slot in self.string_arena.collect_allocated_slots() {
            push(slot as *mut GcHeader);
        }
        for slot in self.vector_arena.collect_allocated_slots() {
            push(slot as *mut GcHeader);
        }
        for slot in self.bytecode_arena.collect_allocated_slots() {
            push(slot as *mut GcHeader);
        }
        for slot in self.lambda_arena.collect_allocated_slots() {
            push(slot as *mut GcHeader);
        }
        for slot in self.macro_arena.collect_allocated_slots() {
            push(slot as *mut GcHeader);
        }
        for slot in self.record_arena.collect_allocated_slots() {
            push(slot as *mut GcHeader);
        }
        for slot in self.symbol_with_pos_arena.collect_allocated_slots() {
            push(slot as *mut GcHeader);
        }
        for slot in self.marker_arena.collect_allocated_slots() {
            push(slot as *mut GcHeader);
        }
        for slot in self.bignum_arena.collect_allocated_slots() {
            push(slot as *mut GcHeader);
        }
        for slot in self.bool_vector_arena.collect_allocated_slots() {
            push(slot as *mut GcHeader);
        }
        out
    }

    /// If `ptr` is a WEAK hash table, register it for this cycle's weak sweep
    /// (deduplicated) and return its NON-weak children — the custom test/hash
    /// closures from `define-hash-table-test`, which must be traced strongly so
    /// they outlive the table. Returns `None` for non-weak tables and every
    /// other veclike, signalling the caller to fall back to the normal strong
    /// child enumeration.
    ///
    /// This is the bridge that lets a dumped/tenured weak table — which the main
    /// mark never re-touches because it is permanent-black — still be swept every
    /// full collection, matching GNU (whose non-generational mark re-encounters
    /// every live weak table every GC and rebuilds `weak_hash_tables`).
    /// # Safety
    /// `ptr` must point to a live, initialized veclike object and the heap must
    /// be exclusively owned for marking.
    pub(super) unsafe fn register_weak_hash_table_for_sweep(
        &mut self,
        ptr: *const VecLikeHeader,
    ) -> Option<Vec<TaggedValue>> {
        let ht_ptr = ptr as *mut HashTableObj;
        // SAFETY: caller verified `ptr` is a live veclike; the heap is owned
        // exclusively during marking. Reading the immutable weakness / closure
        // fields is race-free.
        let (is_weak, user_cmp, user_hash) = unsafe {
            if (*ptr).type_tag != VecLikeType::HashTable {
                return None;
            }
            self.collector_tables().inspect(ht_ptr, |ht| {
                (
                    ht.weakness.is_some(),
                    ht.user_cmp_function(),
                    ht.user_hash_function(),
                )
            })
        };
        if !is_weak {
            return None;
        }
        if self.weak_hash_tables_set.insert(ht_ptr) {
            self.weak_hash_tables.push(ht_ptr);
        }
        let mut nonweak = Vec::new();
        if let Some(f) = user_cmp {
            nonweak.push(f);
        }
        if let Some(f) = user_hash {
            nonweak.push(f);
        }
        Some(nonweak)
    }

    /// Direct children of a mapped vectorlike object (read-only) for the verifier.
    ///
    /// `test-support` publishes this read so a core test can check the same
    /// edge the collector walks. Product builds keep it `pub(super)`.
    ///
    /// # Safety
    /// `ptr` must point to a live, initialized veclike object whose slots are
    /// readable without concurrent mutation.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(super) unsafe fn collect_veclike_children(
        &self,
        ptr: *mut VecLikeHeader,
    ) -> Vec<TaggedValue> {
        let mut out = Vec::new();
        // SAFETY: forwarded from caller.
        unsafe { Self::for_each_veclike_child(self.collector_tables(), ptr, &mut out) };
        out
    }

    /// Visit the direct children [`Self::collect_veclike_children`] lists,
    /// without collecting them: the remembered-set rescan and the SATB log
    /// visit ~80K children twice per cycle, and building a vector per owner
    /// cost more than the visits (jemalloc growth was most of it).
    ///
    /// # Safety
    /// `ptr` must point to a live, initialized veclike object matching its
    /// `type_tag`, and `tables` must remain valid for inspecting hash tables
    /// during the visit.
    pub(super) unsafe fn for_each_veclike_child(
        tables: collector_tables::CollectorTables,
        ptr: *mut VecLikeHeader,
        sink: &mut impl ChildSink,
    ) {
        unsafe {
            match (*ptr).type_tag {
                VecLikeType::Vector => {
                    sink.children((*(ptr as *const VectorObj)).data.iter().copied());
                }
                VecLikeType::Record
                | VecLikeType::WindowConfiguration
                | VecLikeType::TsParser
                | VecLikeType::TsNode
                | VecLikeType::TsCompiledQuery
                | VecLikeType::FontSpec => {
                    sink.children((*(ptr as *const RecordObj)).data.iter().copied());
                }
                VecLikeType::Font => {
                    let font = &(*(ptr as *const FontObj)).data;
                    sink.children(font.fields.iter().copied());
                    sink.children([font.extra.get()]);
                }
                VecLikeType::FontEntity => {
                    let entity = &(*(ptr as *const FontEntityObj)).data;
                    sink.children(entity.slots.iter().copied());
                }
                VecLikeType::CharTable => {
                    let o = &*(ptr as *const CharTableObj);
                    sink.children([
                        o.defalt.get(),
                        o.parent.get(),
                        o.purpose.get(),
                        o.ascii.get(),
                    ]);
                    sink.children(o.contents.iter().map(AtomicTaggedValue::get));
                    sink.children(o.extras.iter().copied());
                }
                VecLikeType::SubCharTable => {
                    sink.children((*(ptr as *const SubCharTableObj)).contents.iter().copied());
                }
                VecLikeType::Obarray => {
                    sink.children((*(ptr as *const ObarrayObj)).buckets.iter().copied());
                }
                VecLikeType::Lambda | VecLikeType::Macro => {
                    sink.children((*(ptr as *const LambdaObj)).data.iter().copied());
                }
                VecLikeType::HashTable => {
                    tables.inspect(ptr.cast(), |ht| {
                        if let Some(pending) = ht.data.pending_entries() {
                            // Un-hydrated dump table (see `trace_veclike`).
                            for (key, value) in pending {
                                if sink.is_done() {
                                    return;
                                }
                                sink.child(*value);
                                if sink.is_done() {
                                    return;
                                }
                                sink.child(*key);
                            }
                        }
                        sink.children(ht.data.values().copied());
                        sink.children(ht.key_snapshots().copied());
                        // Custom test/hash closures (`define-hash-table-test`) live
                        // ONLY in these fields and are traced by `trace_veclike`; keep
                        // the two enumerations in sync so the remembered/SATB strong-
                        // trace (which uses this) and the dump-partition verifier both
                        // cover them — otherwise a dumped/tenured custom-test table's
                        // closures are swept while the table still calls them (UAF).
                        if let Some(f) = ht.user_cmp_function() {
                            sink.child(f);
                        }
                        if let Some(f) = ht.user_hash_function() {
                            sink.child(f);
                        }
                    });
                }
                VecLikeType::ByteCode => {
                    let obj = ptr as *const ByteCodeObj;
                    // Stub or not: the `aref` slot objects live outside
                    // `data` (see the marking arm).
                    sink.children((*obj).slot_objects.children());
                    let data = &(*obj).data;
                    // LAZY STUB LEG — keep in lockstep with the marking arm
                    // below: a stub's vectors are empty, its children live
                    // only in the PATCHED image regions. Walk those without
                    // materializing or allocating (GC context). On a stub,
                    // closure_slot_count carries the extras length.
                    if data.is_pdump_stub() {
                        crate::tagged::pdump_image::for_each_stub_bytecode_child(
                            obj,
                            data.closure_slot_count,
                            |child| sink.child(child),
                        );
                        return;
                    }
                    sink.child(data.arglist());
                    if let Some(child) = data.params().heap_child() {
                        sink.child(child);
                    }
                    sink.children(data.constants().iter().copied());
                    if let Some(env) = data.env() {
                        sink.child(env);
                    }
                    if let Some(doc_form) = data.doc_form {
                        sink.child(doc_form);
                    }
                    if let Some(interactive) = data.interactive {
                        sink.child(interactive);
                    }
                    sink.children(data.extra_slots.iter().copied());
                }
                VecLikeType::Overlay => {
                    sink.child((*(ptr as *const OverlayObj)).data.plist);
                }
                VecLikeType::SymbolWithPos => {
                    let o = &*(ptr as *const SymbolWithPosObj);
                    sink.children([o.sym, o.pos]);
                }
                VecLikeType::Finalizer => {
                    sink.child((*(ptr as *const FinalizerObj)).function);
                }
                VecLikeType::ModuleFunction => {
                    let o = &*(ptr as *const ModuleFunctionObj);
                    sink.children([o.documentation, o.interactive_form]);
                }
                VecLikeType::Xwidget => {
                    let o = &*(ptr as *const XwidgetObj);
                    sink.children([o.plist, o.type_, o.buffer, o.title, o.script_callbacks]);
                }
                VecLikeType::XwidgetView => {
                    let o = &*(ptr as *const XwidgetViewObj);
                    sink.children([o.model, o.window]);
                }
                VecLikeType::Thread => {
                    (*(ptr as *const ThreadObj))
                        .payload
                        .visit_children(&mut |child| sink.child(child));
                }
                VecLikeType::Mutex => {
                    (*(ptr as *const MutexObj))
                        .payload
                        .visit_children(&mut |child| sink.child(child));
                }
                VecLikeType::CondVar => {
                    (*(ptr as *const CondVarObj))
                        .payload
                        .visit_children(&mut |child| sink.child(child));
                }
                // Buffer/Window/Frame/Timer/Process/Terminal/Marker/Subr/
                // Bignum/BoolVector/Sqlite/UserPtr/SurfaceHandle/VideoHandle
                // have no Value children to trace (mirrors trace_veclike).
                VecLikeType::BoolVector
                | VecLikeType::Buffer
                | VecLikeType::Window
                | VecLikeType::Frame
                | VecLikeType::Timer
                | VecLikeType::Process
                | VecLikeType::Terminal
                | VecLikeType::Marker
                | VecLikeType::Subr
                | VecLikeType::Bignum
                | VecLikeType::Sqlite
                | VecLikeType::UserPtr
                | VecLikeType::SurfaceHandle
                | VecLikeType::VideoHandle => {}
            }
        }
    }

    #[doc(hidden)]
    pub fn seed_root(&mut self, root: TaggedValue) {
        self.seed_root_with_origin(root, "explicit-root");
    }

    #[doc(hidden)]
    pub fn seed_root_with_origin(&mut self, root: TaggedValue, origin: &str) {
        if let crate::tagged::value::ValueKind::Symbol(id) = root.gc_kind() {
            self.mark_symbol(id);
            return;
        }
        if !root.is_heap_object() {
            return;
        }
        // Stage 0: in the blackened dump partition, a root that points into the
        // dump image is already permanent-black (never cleared or swept), so it
        // needs no marking; any young child it gained through mutation is covered
        // by the dump remembered set (`seed_mapped_remembered`). Skipping these
        // avoids pushing+draining the ~450k interned-symbol value/function/plist
        // cells that still point at dumped objects on every root handshake — the
        // dominant cost of the start + termination pauses. The same holds in a
        // stop-the-world first cycle that pre-marked the image: the flat seed
        // has pushed the heap children of every image object.
        if (self.dump_blackened || self.image_premarked) && self.owner_is_mapped(root) {
            return;
        }
        self.push_gray(root, origin);
    }

    pub(super) fn seed_internal_runtime_roots(&mut self) {
        let seed_t0 = std::time::Instant::now();
        // Static subr objects are leaked process/thread runtime objects, matching
        // GNU's static `Lisp_Subr` storage. They are not swept by this heap.
        let roots: Vec<(TaggedValue, &'static str)> = self
            .buffer_registry
            .iter()
            .enumerate()
            .filter(|(idx, _)| {
                self.ephemeron_records.killed_buffer_ephemerons.is_empty()
                    || !self
                        .ephemeron_records
                        .killed_buffer_ephemerons
                        .contains_key(&crate::value::buffer_vocab::BufferId(*idx as u64))
            })
            .filter_map(|(_, value)| value.map(|value| (value, "buffer-registry")))
            .chain(
                self.window_registry
                    .iter()
                    .filter(|(id, _)| {
                        self.ephemeron_records.deleted_window_ephemerons.is_empty()
                            || !self
                                .ephemeron_records
                                .deleted_window_ephemerons
                                .contains_key(*id)
                    })
                    .map(|(_, value)| (*value, "window-registry")),
            )
            .chain(
                self.frame_registry
                    .iter()
                    .filter(|(id, _)| {
                        self.ephemeron_records.deleted_frame_ephemerons.is_empty()
                            || !self
                                .ephemeron_records
                                .deleted_frame_ephemerons
                                .contains_key(*id)
                    })
                    .map(|(_, value)| (*value, "frame-registry")),
            )
            .chain(
                self.timer_registry
                    .values()
                    .map(|value| (*value, "timer-registry")),
            )
            .chain(
                self.process_registry
                    .iter()
                    .filter(|(id, _)| {
                        !self
                            .ephemeron_records
                            .retired_process_ephemerons
                            .contains_key(id)
                    })
                    .map(|(_, value)| (*value, "process-registry")),
            )
            .chain(
                self.canonical_empty_strings
                    .values()
                    .map(|value| (value, "canonical-empty-string")),
            )
            // Doomed finalizer functions not yet run must survive any cycle
            // that starts before the evaluator drains them (e.g. one queued
            // during a finalizer run, or an explicit GC before the drain).
            .chain(
                self.doomed_finalizer_functions
                    .iter()
                    .map(|value| (*value, "doomed-finalizer-function")),
            )
            .chain(
                self.published_payload_roots
                    .values()
                    .flatten()
                    .flatten()
                    .copied()
                    .map(|value| (value, "published-payload-root")),
            )
            .chain(
                self.cycle_time_bank
                    .pending_gc_elapsed_float_value()
                    .map(|value| (value, "pending-gc-elapsed-float")),
            )
            .collect();

        // Handshake instrumentation: enumeration volume + wall cost, routed to
        // the start/termination slot by the caller (`concurrent_begin` /
        // `reseed_runtime_and_remembered_roots`).
        self.last_runtime_seed_roots = roots.len();
        for (value, origin) in roots {
            self.mark_or_push_child(value, origin);
        }
        self.last_runtime_seed_us = seed_t0.elapsed().as_micros() as u64;
    }

    /// # Safety
    ///
    /// Sweeps and frees unmarked objects. The caller supplies a live
    /// [`StoppedWorldProof`] bound to this heap, has finished marking, and
    /// holds the only live heap borrow. No pointer the sweep can free is live
    /// across the call.
    #[doc(hidden)]
    pub unsafe fn complete_collection(&mut self, stopped: &StoppedWorldProof<'_>) {
        stopped.assert_stopped(self, "complete_collection");
        self.assert_no_owner_cons_reserves();
        assert!(
            !self.has_unfinished_concurrent_mark(),
            "sweeping requires an explicit successful marker finish"
        );
        // Collector code never sees an open allocation region
        // (`alloc_region.rs`, invariant I2).
        self.close_alloc_regions();
        let bytes_before = self.live_bytes;
        let t0 = std::time::Instant::now();

        // -- Mark phase: drain the gray queue on the GC thread. This is the STW
        //    full/bootstrap path (first cycle, no-dump heaps, explicit
        //    garbage-collect); the mutator blocks until the GC thread finishes,
        //    so heap access is exclusive (no concurrency hazard here). --
        let mark_t0 = std::time::Instant::now();
        self.mark_all_on_gc_thread();
        // Ephemeron fixpoint, doomed finalizers, weak sweep, and the three
        // explicit reclaims. The order lives in one method so the incremental
        // termination cannot drop the reclaims.
        let _ = self.finish_stopped_mark_adapters();
        let mark_us = mark_t0.elapsed().as_micros() as u64;

        // The mark has drained and the sweep has not started: the one moment
        // where "marked" and "owned" must agree. A marked object that no arena
        // or intrusive list owns is a root that pointed at freed memory.
        #[cfg(debug_assertions)]
        if verify_marked_objects_enabled() {
            let problems = self.verify_marked_objects_owned();
            assert_eq!(
                problems, 0,
                "post-mark ownership verification found {problems} problem(s):                  a root pointed at memory no arena owns (see the GC VERIFY                  lines above)"
            );
        }

        self.finalize_collection(stopped, mark_us, bytes_before, t0);
    }

    /// Same as [`Self::is_value_marked`], consulting `reclaim_lock` for
    /// symbol canonicality so weak-table mark/sweep never re-locks the symbol
    /// registry while `finish_stopped_mark_adapters` holds the write guard.
    #[inline]
    fn is_value_marked_with_reclaim(
        &self,
        reclaim_lock: &crate::intern::SymbolReclaimLock,
        value: TaggedValue,
    ) -> bool {
        if let crate::tagged::value::ValueKind::Symbol(id) = value.gc_kind() {
            return self.is_minor_collection()
                || reclaim_lock.is_canonical_id(id)
                || self.marked_symbols.contains(id);
        }
        self.is_value_marked(value)
    }

    /// Post-mark adapters shared by `complete_collection` and
    /// `incremental_finish`.
    ///
    /// The order is fixed: ephemeron fixpoint, doomed finalizers, fixpoint,
    /// weak sweep, the uninterned-symbol condemnation (which reads the final
    /// symbol marks under the already-held `SymbolReclaimLock`), then the
    /// explicit reclaims. This method is the only caller of those steps,
    /// except the era path's test permit, which still calls
    /// `mark_and_sweep_weak_tables` by itself.
    ///
    /// Does not run `mark_all_on_gc_thread` or `finalize_collection`. Does
    /// not run queued Lisp finalizers or host destroy. Empty explicit maps
    /// reclaim nothing.
    ///
    /// Returns the microseconds spent in the finalizer scan and the weak
    /// sweep, so incremental termination can keep its handshake split. The
    /// ephemeron fixpoints and the reclaims sit outside those two timers.
    pub(super) fn finish_stopped_mark_adapters(&mut self) -> (u64, u64) {
        assert!(
            !self.has_unfinished_concurrent_mark(),
            "finish_stopped_mark_adapters cannot run while a concurrent mark is unfinished"
        );
        // Decide symbol-reclaim contention ONCE before ephemerons, finalizers,
        // and weak tables run. When `try_write()` contends (or on minor / first
        // partition cycles), `reclaim_lock` is `KeepAll`, so every collectable
        // symbol cell and `HeapOnly` name string of this heap is marked inside
        // the ordinary fixpoint BEFORE weak sweep — guaranteeing no weak table
        // is ever marked after `mark_and_sweep_weak_tables`.
        let mut reclaim_lock = crate::intern::SymbolReclaimLock::acquire_for_gc(
            !(self.is_minor_collection() || self.is_partition_first_cycle()),
        );
        self.mark_pending_pinned_symbols_for_cycle(&reclaim_lock);
        self.mark_reached_ephemeron_records_to_fixpoint(&reclaim_lock);
        // Queue doomed finalizers before the weak sweep (GNU
        // `queue_doomed_finalizers` runs before
        // `mark_and_sweep_weak_table_contents` in `garbage_collect`): their
        // functions are re-marked so both the weak sweep and the object sweep
        // see them as live.
        let finalizer_t0 = std::time::Instant::now();
        self.mark_and_queue_doomed_finalizers();
        let finalizer_us = finalizer_t0.elapsed().as_micros() as u64;
        self.mark_reached_ephemeron_records_to_fixpoint(&reclaim_lock);
        // Resolve weak hash tables now that the main mark has drained. Both
        // the sync and incremental paths converge here with the mutator
        // stopped, so this is single-threaded.
        let weak_t0 = std::time::Instant::now();
        self.mark_and_sweep_weak_tables(&reclaim_lock);
        let weak_us = weak_t0.elapsed().as_micros() as u64;
        self.condemn_unreached_uninterned_symbols(&mut reclaim_lock);
        drop(reclaim_lock);
        debug_assert!(
            self.weak_hash_tables.is_empty(),
            "finish_stopped_mark_adapters must leave weak_hash_tables empty"
        );
        self.reclaim_unreached_retired_processes();
        self.reclaim_unreached_killed_buffers();
        self.reclaim_unreached_deleted_frames();
        self.reclaim_unreached_deleted_windows();
        (finalizer_us, weak_us)
    }

    /// Queue the functions of finalizer objects this cycle found unreachable —
    /// GNU `queue_doomed_finalizers` + `mark_finalizers` (alloc.c). Runs only
    /// from `finish_stopped_mark_adapters`, after the main mark drains and
    /// before the weak sweep. A doomed finalizer leaves the registry and is
    /// swept normally; only its `function` is queued, re-marked transitively
    /// (same marking helpers as the weak-table fixpoint) so the imminent sweep
    /// keeps everything it needs. Still-marked finalizers stay registered.
    /// The queued functions are not called here.
    fn mark_and_queue_doomed_finalizers(&mut self) {
        if self.finalizer_registry.is_empty() {
            return;
        }
        let registry = std::mem::take(&mut self.finalizer_registry);
        let mut doomed = Vec::new();
        for ptr in registry {
            // SAFETY: registered at allocation; every sweep that could free an
            // unmarked finalizer is preceded by this scan, which removes it
            // from the registry first, so `ptr` is live. The world is stopped
            // and marking has drained, so the mark bit is final.
            //
            // The registry can hold TENURED finalizers (promoted at the first
            // partition cycle, never swept): their frozen bit must not be
            // interpreted against the current parity — a tenured finalizer is
            // permanently live, never doomed.
            if unsafe {
                (*ptr)
                    .header
                    .gc
                    .black_by_generation(self.collection_scope())
                    || (*ptr).header.gc.is_marked_at(self.mark_parity)
            } {
                self.finalizer_registry.push(ptr);
            } else {
                doomed.push(unsafe { (*ptr).function });
            }
        }
        if doomed.is_empty() {
            return;
        }
        for function in doomed.iter().copied() {
            self.mark_or_push_child(function, "doomed-finalizer-function");
        }
        self.mark_all();
        self.symbol_reclaim.invalidate_heap_only_scan();
        self.doomed_finalizer_functions.extend(doomed);
    }

    /// Take every function queued by the doomed-finalizer scans so far. The
    /// evaluator's cycle-completed block calls each with zero args, errors
    /// ignored (GNU `run_finalizers`). Taking the whole batch means a
    /// finalizer created — and doomed — during a finalizer run lands in a
    /// later batch, run after a later cycle.
    pub fn take_doomed_finalizer_functions(&mut self) -> Vec<TaggedValue> {
        std::mem::take(&mut self.doomed_finalizer_functions)
    }

    /// Put functions taken by [`Self::take_doomed_finalizer_functions`] back
    /// at the FRONT of the queue after a non-local exit stopped the batch.
    /// GNU `run_finalizers` unchains one finalizer at a time, so the ones a
    /// throw did not reach stay on `doomed_finalizers` for a later
    /// collection; functions a nested collection queued during the run follow
    /// them. The queue is an internal runtime root, so requeueing here roots
    /// every returned function for the next cycle.
    pub fn requeue_doomed_finalizer_functions(
        &mut self,
        functions: impl IntoIterator<Item = TaggedValue>,
    ) {
        let mut requeued: Vec<TaggedValue> = functions.into_iter().collect();
        requeued.append(&mut self.doomed_finalizer_functions);
        self.doomed_finalizer_functions = requeued;
    }

    /// Number of live finalizer objects still registered. `dump-emacs-portable`
    /// consults this after its pre-dump collection: the portable dump cannot
    /// represent finalizer objects (the writer arms refuse them), so a
    /// non-empty registry means the dump must be refused with an elisp error
    /// before writing starts. Registry emptiness is a sound precondition for
    /// the writer: every finalizer the dump walk could reach is live
    /// (registered at allocation, deregistered only when doomed — at which
    /// point it is unreachable and swept within the same completed cycle).
    #[doc(hidden)]
    pub fn live_finalizer_count(&self) -> usize {
        self.finalizer_registry.len()
    }

    /// True when doomed finalizer functions are queued but have not yet run.
    /// Empty whenever `gc_collect_exact` returns (its cycle-completed block
    /// drains and runs the whole batch); `dump-emacs-portable` asserts this
    /// before writing so a dumped image can never silently lose pending runs.
    #[doc(hidden)]
    pub fn has_pending_doomed_finalizers(&self) -> bool {
        !self.doomed_finalizer_functions.is_empty()
    }

    /// Register a weak hash table that the main mark will never visit: an
    /// image-permanent or mapped pdump table. Such a table must be re-evaluated
    /// every full GC because it can hold a live key or value whose other side
    /// is collectible.
    ///
    /// Collectible runtime tables are deliberately excluded: weak tables are
    /// ephemerons, so only a REACHABLE table may mark its entries. They enter
    /// `weak_hash_tables` when the mark reaches them through `trace_veclike`
    /// or a remembered-seed scan, never as unconditional GC roots.
    ///
    /// # Safety
    /// `header` must point at a live, initialized vec-like object retained for
    /// the lifetime of this heap.
    unsafe fn register_always_swept_weak_header(&mut self, header: *mut VecLikeHeader) {
        // SAFETY: caller guarantees `header` is live and initialized.
        unsafe {
            if (*header).type_tag != VecLikeType::HashTable {
                return;
            }
            let ht_ptr = header as *mut HashTableObj;
            if !self
                .collector_tables()
                .inspect(ht_ptr, |ht| ht.weakness.is_some())
            {
                return;
            }
            if self.always_swept_weak_tables_set.insert(ht_ptr) {
                self.always_swept_weak_tables.push(ht_ptr);
            }
        }
    }

    /// Resolve the weak hash tables discovered during this cycle's mark — GNU
    /// `mark_and_sweep_weak_table_contents` (alloc.c) + `sweep_weak_table`
    /// (fns.c). Runs at the stop-the-world `complete_collection` after the main
    /// mark drains. First a fixpoint marks the key/value of every entry that
    /// survives per its table's weakness — iterate to stability because a value
    /// in one weak table may be a key in another — then non-surviving entries
    /// are removed.
    fn mark_and_sweep_weak_tables(&mut self, reclaim_lock: &crate::intern::SymbolReclaimLock) {
        // Seed the always-swept registry: ONLY image-permanent and mapped weak
        // tables live there, because the main mark never visits those and so
        // they cannot register themselves through `trace_veclike`. Collectible
        // weak tables are ephemerons and must join `weak_hash_tables` only when
        // the mark actually reaches them; seeding a dead collectible table
        // here would let it retain values and even resurrect itself.
        //
        // A minor seeds none of them. Every minor survivor is promoted, so an
        // old table can gain a young key or value only through a store, and
        // the store logs the table (`remember_owner`); the remembered seed
        // then registered it above. At the end of the first partition cycle,
        // `scan_permanents_for_young_children` remembers every tenured table
        // that holds a collectible child, so the next minor registers those
        // the same way. An unwritten old table holds only old, permanent or
        // immediate children, all black by generation here
        // (`is_value_marked`): each entry survives and marks nothing, so
        // scanning it cannot change the result.
        if !self.is_minor_collection() {
            for &tptr in &self.always_swept_weak_tables {
                if self.weak_hash_tables_set.insert(tptr) {
                    self.weak_hash_tables.push(tptr);
                }
            }
        }

        self.mark_reached_ephemeron_records_to_fixpoint(reclaim_lock);

        if self.weak_hash_tables.is_empty() {
            return;
        }

        // -- Mark phase: keep marking surviving entries until nothing changes. --
        // Entries are read straight from each table's slots (weak tables are
        // hydrated at load, so none is pending): snapshotting them into a
        // vector, re-hashing every key to find its snapshot, cost ~1.8M
        // instructions a cycle on elb nbody (GNU: 16K).
        loop {
            let mut marked = false;
            // `mark_or_push_child` only queues, so the list cannot change
            // under this pass; `mark_all` below may register more tables.
            for i in 0..self.weak_hash_tables.len() {
                let tptr = self.weak_hash_tables[i];
                // SAFETY: `tptr` was recorded this cycle from a live veclike; the
                // heap is exclusively owned here (mutator stopped), and nothing
                // below mutates the table.
                let tables = self.collector_tables();
                unsafe {
                    tables.inspect(tptr, |ht| {
                        let weakness = ht.weakness;
                        // `KeyAndValue` (`:weakness t`) retains an entry only
                        // when BOTH key and value are already marked, so it can
                        // never mark a newly reachable object during the
                        // fixpoint loop; it only needs the sweep pass below.
                        match weakness {
                            None | Some(HashTableWeakness::KeyAndValue) => return,
                            Some(
                                HashTableWeakness::Key
                                | HashTableWeakness::Value
                                | HashTableWeakness::KeyOrValue,
                            ) => {}
                        }
                        for entry in ht.data.entries_in_slot_order() {
                            #[cfg(any(test, feature = "test-support"))]
                            WEAK_ENTRY_VISITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            let (key, value) = (entry.key, entry.value);
                            let key_survives = self.is_value_marked_with_reclaim(reclaim_lock, key);
                            let value_survives =
                                self.is_value_marked_with_reclaim(reclaim_lock, value);
                            if Self::keep_weak_entry(weakness, key_survives, value_survives) {
                                if !key_survives {
                                    self.mark_or_push_child(key, "weak-hash-key");
                                    marked = true;
                                }
                                if !value_survives {
                                    self.mark_or_push_child(value, "weak-hash-value");
                                    marked = true;
                                }
                            }
                        }
                    })
                };
            }
            marked |= self.mark_reached_retired_processes();
            marked |= self.mark_reached_killed_buffers();
            marked |= self.mark_reached_deleted_frames();
            marked |= self.mark_reached_deleted_windows();
            marked |= self.mark_reached_collectable_symbol_cells(reclaim_lock.keep_all());
            // Drain whatever those surviving entries reached so newly marked
            // `HeapOnly` symbols are visible before scanning their names.
            if marked {
                self.mark_all();
                self.symbol_reclaim.invalidate_heap_only_scan();
            }
            if self.mark_reached_heap_only_symbol_names(reclaim_lock) {
                self.mark_all();
                marked = true;
            }
            if !marked {
                break;
            }
        }

        // -- Sweep phase: drop entries that did not survive. --
        let tables = std::mem::take(&mut self.weak_hash_tables);
        self.weak_hash_tables_set.clear();
        for tptr in tables {
            // SAFETY: as above; exclusive heap access. Mirrors `builtin_remhash`'s
            // removal, in the same order.
            let tables = self.collector_tables();
            unsafe {
                tables.edit(tptr, |ht| {
                    let weakness = ht.weakness;
                    ht.data.retain_entries(|key, value| {
                        Self::keep_weak_entry(
                            weakness,
                            self.is_value_marked_with_reclaim(reclaim_lock, key),
                            self.is_value_marked_with_reclaim(reclaim_lock, value),
                        )
                    });
                })
            };
        }
    }

    /// Mark retired-process, killed-buffer, deleted-frame, and deleted-window
    /// fields to one joint fixpoint. A field of any kind can reach the key
    /// object of another, so all ephemeron sets are drained together
    /// rather than one after another.
    fn mark_reached_ephemeron_records_to_fixpoint(
        &mut self,
        reclaim_lock: &crate::intern::SymbolReclaimLock,
    ) {
        loop {
            let processes = self.mark_reached_retired_processes();
            let buffers = self.mark_reached_killed_buffers();
            let frames = self.mark_reached_deleted_frames();
            let windows = self.mark_reached_deleted_windows();
            let symbol_cells = self.mark_reached_collectable_symbol_cells(reclaim_lock.keep_all());
            let ephemerons = processes || buffers || frames || windows || symbol_cells;
            if ephemerons {
                self.mark_all();
                self.symbol_reclaim.invalidate_heap_only_scan();
            }
            let symbol_names = self.mark_reached_heap_only_symbol_names(reclaim_lock);
            if symbol_names {
                self.mark_all();
            }
            if !(ephemerons || symbol_names) {
                break;
            }
        }
    }

    /// Mark fields of retired processes whose process objects were reached.
    /// Returns true when it adds work to the gray queue; the caller drains and
    /// repeats so chains of retired processes reach a fixpoint.
    fn mark_reached_retired_processes(&mut self) -> bool {
        let reached: Vec<_> = self
            .ephemeron_records
            .retired_process_ephemerons
            .keys()
            .copied()
            .filter(|id| {
                self.process_registry
                    .get(id)
                    .is_some_and(|value| self.is_value_marked(*value))
            })
            .collect();
        for id in &reached {
            let fields = self
                .ephemeron_records
                .retired_process_ephemerons
                .remove(id)
                .unwrap_or_default();
            for field in fields {
                self.mark_or_push_child(field, "retired-process-field");
            }
        }
        !reached.is_empty()
    }

    /// Drop registry roots for retired processes that no other root reached.
    fn reclaim_unreached_retired_processes(&mut self) {
        let unreached = std::mem::take(&mut self.ephemeron_records.retired_process_ephemerons);
        for id in unreached.into_keys() {
            self.process_registry.remove(&id);
            self.ephemeron_records.reclaimed_process_ids.push(id);
        }
    }

    /// Mark fields of killed buffers whose buffer objects were reached.
    /// Returns true when it adds work to the gray queue; the caller drains and
    /// repeats so chains of killed buffers reach a fixpoint.
    fn mark_reached_killed_buffers(&mut self) -> bool {
        let reached: Vec<_> = self
            .ephemeron_records
            .killed_buffer_ephemerons
            .keys()
            .copied()
            .filter(|id| {
                self.buffer_value(*id)
                    .is_some_and(|value| self.is_value_marked(value))
            })
            .collect();
        for id in &reached {
            let fields = self
                .ephemeron_records
                .killed_buffer_ephemerons
                .remove(id)
                .unwrap_or_default();
            for field in fields {
                self.mark_or_push_child(field, "killed-buffer-field");
            }
        }
        !reached.is_empty()
    }

    /// Drop registry roots for killed buffers that no other root reached.
    fn reclaim_unreached_killed_buffers(&mut self) {
        let unreached = std::mem::take(&mut self.ephemeron_records.killed_buffer_ephemerons);
        for id in unreached.into_keys() {
            if let Some(slot) = self.buffer_registry.get_mut(id.0 as usize) {
                *slot = None;
            }
            self.ephemeron_records.reclaimed_buffer_ids.push(id);
        }
    }

    /// Mark fields of deleted frames whose frame objects were reached.
    /// Returns true when it adds work to the gray queue; the caller drains and
    /// repeats so a chain that alternates kinds reaches one fixpoint.
    fn mark_reached_deleted_frames(&mut self) -> bool {
        let reached: Vec<_> = self
            .ephemeron_records
            .deleted_frame_ephemerons
            .keys()
            .copied()
            .filter(|id| {
                self.frame_value(*id)
                    .is_some_and(|value| self.is_value_marked(value))
            })
            .collect();
        for id in &reached {
            let fields = self
                .ephemeron_records
                .deleted_frame_ephemerons
                .remove(id)
                .unwrap_or_default();
            for field in fields {
                self.mark_or_push_child(field, "deleted-frame-field");
            }
        }
        !reached.is_empty()
    }

    /// Drop registry roots for deleted frames that no other root reached.
    fn reclaim_unreached_deleted_frames(&mut self) {
        let unreached = std::mem::take(&mut self.ephemeron_records.deleted_frame_ephemerons);
        for id in unreached.into_keys() {
            self.frame_registry.remove(&id);
            self.ephemeron_records.reclaimed_frame_ids.push(id);
        }
    }

    /// Mark fields of deleted windows (of deleted frames) whose window objects
    /// were reached. Returns true when it adds work to the gray queue; the
    /// caller drains and repeats so a chain that alternates kinds (e.g. window
    /// -> owning deleted frame -> selected window) reaches one fixpoint.
    fn mark_reached_deleted_windows(&mut self) -> bool {
        let reached: Vec<_> = self
            .ephemeron_records
            .deleted_window_ephemerons
            .keys()
            .copied()
            .filter(|id| {
                self.window_value(*id)
                    .is_some_and(|value| self.is_value_marked(value))
            })
            .collect();
        for id in &reached {
            let fields = self
                .ephemeron_records
                .deleted_window_ephemerons
                .remove(id)
                .unwrap_or_default();
            for field in fields {
                self.mark_or_push_child(field, "deleted-window-field");
            }
        }
        !reached.is_empty()
    }

    /// Drop registry roots for deleted windows that no other root reached.
    fn reclaim_unreached_deleted_windows(&mut self) {
        let unreached = std::mem::take(&mut self.ephemeron_records.deleted_window_ephemerons);
        for id in unreached.into_keys() {
            self.window_registry.remove(&id);
            self.ephemeron_records.reclaimed_window_ids.push(id);
        }
    }

    /// GNU `keep_entry_p` (fns.c): does a weak-table entry survive, given whether
    /// its key and value are independently reachable?
    pub(super) fn keep_weak_entry(
        weakness: Option<HashTableWeakness>,
        strong_key: bool,
        strong_value: bool,
    ) -> bool {
        match weakness {
            None => true,
            Some(HashTableWeakness::Key) => strong_key,
            Some(HashTableWeakness::Value) => strong_value,
            Some(HashTableWeakness::KeyOrValue) => strong_key || strong_value,
            Some(HashTableWeakness::KeyAndValue) => strong_key && strong_value,
        }
    }

    /// Post-mark portion of a collection: verify, sweep, promote, account, and
    /// clear the remembered/dirty bookkeeping. Shared by the stop-the-world
    /// `complete_collection` and the incremental mark-termination path. By the
    /// time this runs the gray queue is fully drained (marking is complete) and
    /// the marker chain heads are installed.
    pub(super) fn finalize_collection(
        &mut self,
        stopped: &StoppedWorldProof<'_>,
        mark_us: u64,
        bytes_before: usize,
        t0: std::time::Instant,
    ) {
        stopped.assert_stopped(self, "finalize_collection");
        self.assert_no_owner_cons_reserves();
        assert!(
            !self.has_unfinished_concurrent_mark(),
            "finalize_collection cannot sweep while a concurrent mark is unfinished"
        );
        // The generation census reads the final marks before the sweep (no-op
        // unless `NEOVM_GC_CENSUS`).
        if self.census.is_some() {
            self.census_at_termination(CensusCycleKind::StopTheWorld, 0);
        }
        // Dump-partition safety gate: prove no live heap object reachable only
        // through a dumped object was left unmarked (i.e. the write barrier's
        // remembered set is complete). Off unless explicitly verifying.
        if self.partition_dump
            && self.dump_blackened
            && std::env::var("NEOVM_GC_VERIFY_PARTITION").as_deref() == Ok("1")
        {
            // The generational minor's promotion boundary below performs
            // this complete walk. Nothing can publish a new edge between
            // here and that boundary; avoid walking the same graph twice.
            if !self.generational.verify || !self.is_minor_collection() {
                self.verify_dump_partition();
            }
            // Incremental marking adds young-black->young-white as a possible
            // failure mode (a missed write-barrier owner). Check it too.
            self.verify_incremental_tricolor();
        }

        let sweep_t0 = std::time::Instant::now();

        // Unchain dead markers BEFORE `sweep_objects` frees them; the
        // chain would otherwise hold dangling pointers after the sweep.
        // Mirrors GNU `sweep_buffer → unchain_dead_markers` (`alloc.c`).
        // Reading `header.gc.marked` is sound here because the
        // allocation is still live until `sweep_objects` runs below.
        #[cfg(feature = "gc-memory-telemetry")]
        memory_telemetry::observe(self, memory_telemetry::Phase::FinalMark);
        self.promote_survivors_world_stopped(stopped);
        self.unchain_dead_markers();
        self.reset_generational_remembered_world_stopped(stopped);

        // -- Sweep phase --
        let cons_live_bytes = self.sweep_cons();
        if self.generational.major_in_progress {
            self.begin_old_sweep_world_stopped(stopped);
            self.sweep_old_objects_slice(stopped, usize::MAX);
        }
        let object_live_bytes = self.sweep_objects(stopped);
        // Object arena pages: the intrusive-list sweep above never sees page
        // floats/strings/vectors; their page sweeps are the second half of
        // the eager sweep. Survivor bytes are VARIABLE-size
        // (`object_bytes_from_header`) and feed this recompute site exactly
        // like the list survivors' — `live_bytes` drives the adaptive pacer
        // (`effective_gc_threshold_bytes`), so an undercount here means
        // overtriggering.
        let (page_live_bytes, _page_freed) = self.sweep_arena_pages_ranges(ArenaSweepRanges {
            float: PageRange::all(self.float_arena.pages.len()),
            string: PageRange::all(self.string_arena.pages.len()),
            vector: PageRange::all(self.vector_arena.pages.len()),
            bytecode: PageRange::all(self.bytecode_arena.pages.len()),
            lambda: PageRange::all(self.lambda_arena.pages.len()),
            macro_: PageRange::all(self.macro_arena.pages.len()),
            record: PageRange::all(self.record_arena.pages.len()),
            symbol_with_pos: PageRange::all(self.symbol_with_pos_arena.pages.len()),
            marker: PageRange::all(self.marker_arena.pages.len()),
            bignum: PageRange::all(self.bignum_arena.pages.len()),
            bool_vector: PageRange::all(self.bool_vector_arena.pages.len()),
        });
        // `sweep_cons` above already released the blocks with no survivors,
        // in its own pass, the way GNU's `sweep_conses` does.
        let _released_object_pages = self.release_empty_object_pages();
        if self.generational.major_in_progress {
            self.recompute_old_bytes_world_stopped(stopped);
        }
        self.live_bytes = cons_live_bytes
            .saturating_add(object_live_bytes)
            .saturating_add(page_live_bytes)
            .saturating_add(self.old_noncons_bytes())
            .saturating_add(self.image_hash_table_storage_bytes());
        self.reset_bytes_since_gc();
        self.trace_region_stats();
        // Pacer: a stop-the-world cycle has no concurrent mark window; drop
        // any stale stamp so the next concurrent cycle measures cleanly.
        self.pace_mark_start = None;
        self.forced_termination_pending = false;

        // End of the first partition cycle: every survivor is a permanent.
        // Promote them to the tenured old generation and blacken the dump so
        // all later cycles skip both regions.
        if self.partition_dump && !self.dump_blackened {
            self.promote_and_blacken_world_stopped(stopped);
            self.dump_blackened = true;
            self.recompute_old_bytes_world_stopped(stopped);
        }
        self.finish_generation_pacing();
        self.generational.major_in_progress = false;
        self.first_cycle_concurrent = false;
        self.staged_mapped_cons_scan = None;
        self.staged_mapped_veclikes = None;
        self.image_premarked = false;

        let sweep_us = sweep_t0.elapsed().as_micros() as u64;
        // Eager STW sweep cost feeds the same lifetime total as the deferred
        // slices, so the two sweep paths are comparable.
        self.sweep_lifetime_us += sweep_us;
        let elapsed = t0.elapsed();
        self.gc_collections += 1;
        self.gc_total_elapsed_us += elapsed.as_micros() as u64;
        #[cfg(feature = "gc-memory-telemetry")]
        memory_telemetry::observe(self, memory_telemetry::Phase::SweepComplete);

        // Phase split + dump-partition opportunity sizing. `mapped_marked` is
        // the immutable pdump (mapped) objects re-traced this cycle — the work
        // a "dump as permanent tenured region" partition would eliminate —
        // versus the mutable heap (`cons_live` + `heap_noncons`).
        let (mapped_total, mapped_marked) = self.mapped_object_stats();
        // Batch/headless runs don't install the tracing subscriber, so mirror
        // the phase split to stderr when `NEOVM_GC_TRACE=1` for profiling.
        if std::env::var("NEOVM_GC_TRACE").as_deref() == Ok("1") {
            // Per-class dump composition: sizes the first-cycle-concurrent
            // work split (conses scan on the GC thread; veclikes/strings are
            // handshake-side until their concurrent-read safety is proven).
            let dump_cons: usize = self
                .mapped_cons_ranges
                .iter()
                .map(MappedConsRange::len)
                .sum();
            let dump_float: usize = self
                .mapped_float_ranges
                .iter()
                .map(MappedFloatRange::len)
                .sum();
            eprintln!(
                "{}",
                super::incremental::format_eager_gc_trace_line(
                    self.gc_collections,
                    elapsed.as_micros() as f64 / 1000.0,
                    self.last_clear_us,
                    mark_us,
                    sweep_us,
                    self.cons_live_count,
                    self.non_cons_object_addrs.len(),
                    mapped_marked,
                    mapped_total,
                    dump_cons,
                    self.mapped_veclike_objects.len(),
                    self.mapped_string_objects.len(),
                    dump_float,
                    self.dirty_owners.len(),
                    self.live_bytes,
                    self.context_seed_us(),
                )
            );
        }
        tracing::debug!(
            "gc#{} {:.2}ms [clear={}us mark={}us sweep={}us] {} → {} bytes ({:+.1}%), \
             cons_live={}, heap_noncons={}, dump_marked={}/{}, dirty_owners={}, threshold={}",
            self.gc_collections,
            elapsed.as_micros() as f64 / 1000.0,
            self.last_clear_us,
            mark_us,
            sweep_us,
            bytes_before,
            self.live_bytes,
            if bytes_before > 0 {
                (self.live_bytes as f64 - bytes_before as f64) / bytes_before as f64 * 100.0
            } else {
                0.0
            },
            self.cons_live_count,
            self.non_cons_object_addrs.len(),
            mapped_marked,
            mapped_total,
            self.dirty_owners.len(),
            self.gc_threshold,
        );

        // Owner-tracking remembered-set precursor: NOT cleared here. Its
        // per-cycle lifecycle is clear-at-BEGIN (`begin_collection`), aligned with
        // the SATB dedup sets, so a freed owner's address cannot linger across a
        // sweep+arena-reuse into a stale dedup (the dirty_owners ABA). Clearing at
        // end would restore that hazard for any consumer that keeps the tables
        // live through the sweep.

        // A full STW cycle has completed: the heap now has consistent live
        // accounting and an empty gray queue, the baseline the concurrent
        // collector starts from. Dump-less heaps run concurrent marking from
        // the next safe-point collection on (`should_run_concurrent`).
        self.bootstrap_collected = true;
        if has_collection_observations() {
            // Reclamation already published its epoch after clearing marks.
            // Narrow this mutator's native envelope before stores can resume.
            // SAFETY: the collector holds the stopped-world handshake at the
            // end of this full cycle; no mutator or compiled leaf runs.
            unsafe { self.publish_barrier_window() };
        }
    }

    /// Drain the gray queue, marking and tracing all reachable objects.
    pub(super) fn mark_all(&mut self) {
        if self.is_minor_collection() {
            self.mark_all_in_generation::<true>();
        } else {
            self.mark_all_in_generation::<false>();
        }
    }

    // The collection kind cannot change while a gray queue drains. Hoist its
    // old-cons decision out of every object and every cons-spine iteration.
    fn mark_all_in_generation<const MINOR: bool>(&mut self) {
        while let Some(val) = self.gray_queue.pop() {
            self.mark_value::<MINOR>(val);
        }
    }

    /// Drain the gray queue on the background GC thread (Phase 4). The mutator
    /// blocks on the done-channel until the GC thread finishes, so heap access
    /// is exclusive (no concurrency hazard yet). This proves the thread +
    /// heap-sharing + handshake; the pause is not yet reduced. Phase 5 removes
    /// the block so marking actually overlaps mutator execution.
    pub(super) fn mark_all_on_gc_thread(&mut self) {
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let ptr = self as *mut TaggedHeap;
        // SAFETY: `self` is exclusively borrowed and this call blocks on
        // `done_rx` until the collector finishes `mark_all()`.
        unsafe {
            let heap_ptr = HeapPtr::new(ptr);
            send_to_collector(
                self.identity,
                std::sync::Arc::clone(&self.reclaim),
                GcRequest::MarkAll(heap_ptr, done_tx),
            );
        }
        // Block until the GC thread has finished marking on the shared heap.
        done_rx.recv().expect("neovm-gc thread did not respond");
    }
}

/// Marker-chain maintenance between the mark phase and the sweep.
/// Moved out of `gc.rs` with the rest of the mark/sweep cycle: the chain
/// splice must run while every allocation is still readable, which is the
/// ordering this module owns (`chain_splice_at_head`/`unchain` are also the
/// only writers of the `chained` bit).
impl TaggedHeap {
    /// Walk each installed buffer-chain head slot and splice out markers
    /// whose GC mark bit is clear. Runs between `mark_all` and
    /// `sweep_objects` so reading `header.gc.marked` is sound (the
    /// allocation is still live). Mirrors GNU Emacs `sweep_buffer →
    /// unchain_dead_markers` (alloc.c).
    pub(super) fn unchain_dead_markers(&mut self) {
        // Take the slot list out so we don't alias self while iterating.
        let slots = std::mem::take(&mut self.marker_chain_head_slots);
        let parity = self.mark_parity;
        let scope = self.collection_scope();
        let mut unchained_any = false;
        for slot in slots {
            unsafe {
                let mut prev: *mut MarkerObj = std::ptr::null_mut();
                let mut curr = *slot;
                while !curr.is_null() {
                    let next = (*curr).data.next_marker_ptr();
                    // Buffer marker chains can hold TENURED markers (promoted
                    // at the first partition cycle): their bit froze at
                    // promotion and must not be interpreted against the
                    // current parity — tenured ≡ permanently live.
                    //
                    // A marker in the mapped image (a dumped marker Lisp
                    // later pointed into a buffer, e.g. `view-lossage`'s
                    // `help-window-point-marker`) is permanently live too:
                    // image objects are never freed, and their header bit
                    // keeps the value the loader wrote, which reads as dead
                    // at every other parity. Its mark lives in the side
                    // table, not the header -- reading the header spliced it
                    // out of the chain at the first GC, after which it no
                    // longer moved with insertions and deletions. Keeping an
                    // unreachable image marker chained costs one node and
                    // cannot dangle.
                    let addr = curr as usize;
                    if self.is_mapped_addr(addr)
                        || (*curr).header.gc.black_by_generation(scope)
                        || (*curr).header.gc.is_marked_at(parity)
                    {
                        // Live — advance prev
                        prev = curr;
                    } else {
                        // Dead — splice out. The generic `sweep_objects`
                        // pass frees the allocation.
                        if prev.is_null() {
                            *slot = next;
                        } else {
                            (*prev).data.set_next_marker(next);
                        }
                        (*curr).data.set_next_marker(std::ptr::null_mut());
                        (*curr).data.set_chained(false);
                        unchained_any = true;
                    }
                    curr = next;
                }
            }
        }
        if unchained_any {
            super::bump_marker_unchain_epoch();
        }
    }
}

/// The header's generation byte, collection-scope predicate and first-partition promotion.
#[cfg(test)]
#[path = "tests/generation_test.rs"]
mod generation_tests;

#[cfg(test)]
#[path = "tests/permanent_box_chain_test.rs"]
mod permanent_box_chain_tests;

/// The serial stop and the stopped major yield one queued doomed finalizer
/// function through the same runtime-root seed.
#[cfg(test)]
#[path = "tests/doomed_finalizer_seed_test.rs"]
mod doomed_finalizer_seed_tests;

/// The serial stop keeps each weak-table weakness, including the cross-table
/// fixpoint, through the collection it already runs.
#[cfg(test)]
#[path = "tests/weak_sweep_pin_test.rs"]
mod weak_sweep_pin_tests;
