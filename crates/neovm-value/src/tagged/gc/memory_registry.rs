//! TaggedHeap memory accounting and object-registry surface.
//!
//! Moved out of `tagged/gc.rs` unchanged; a child module of `gc` so it keeps
//! the same view of `TaggedHeap` and the parent's private items
//! (`use super::*`). These are the public/pub(crate) memory-use counters,
//! allocation-byte counters, object-registry registrations and dirty-owner
//! accessors that pushed the root file over its layout ceiling.

use super::*;

/// Reclaimed ids across all four manager-backed ephemeron domains from one
/// completed major collection, taken atomically so callers cannot drift.
#[doc(hidden)]
#[derive(Default)]
pub struct ReclaimedEphemeronIds {
    pub frames: Vec<u64>,
    pub windows: Vec<u64>,
    pub processes: Vec<crate::heap_types::ProcessId>,
    pub buffers: Vec<crate::value::buffer_vocab::BufferId>,
}

impl TaggedHeap {
    #[inline]
    pub(crate) fn add_memory_use_count(&mut self, slot: MemoryUseCountSlot, delta: u64) {
        let index = slot.index();
        let counts = &mut self.current_mutator_gc_mut().memory_use_counts;
        counts[index] = counts[index].wrapping_add(delta);
    }

    /// Zero the three fields `charge_conses` writes onto the post-image shell.
    ///
    /// Between collections those facts live in the published image.
    /// `restore_legacy` returns `ImageError::DestinationOccupied` when
    /// `allocated_count`, the cons `memory_use_counts` slot, or
    /// `bytes_since_gc` is nonzero. This does not bank the bytes, and it
    /// leaves `cons_live_count` and the cons block in place.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn clear_inter_collection_cons_charge_for_test(&mut self) {
        let state = self.current_mutator_gc_mut();
        state.allocated_count = 0;
        state.memory_use_counts[MemoryUseCountSlot::ConsCells.index()] = 0;
        state.bytes_since_gc = 0;
    }

    /// The Lisp-visible allocation counts (`memory-use-counts`), exact: one
    /// per object handed out, the open allocation regions' unused cells
    /// excluded (they were charged when the region was granted).
    #[inline]
    #[doc(hidden)]
    pub fn memory_use_counts_snapshot(&self) -> [u64; MEMORY_USE_COUNT_LEN] {
        let delta = self.allocation_region_deltas();
        self.mutators()
            .map(|state| state.exact_memory_use_counts(delta))
            .fold([0; MEMORY_USE_COUNT_LEN], |mut total, counts| {
                for (sum, count) in total.iter_mut().zip(counts) {
                    *sum = sum.wrapping_add(count);
                }
                total
            })
    }

    /// Bytes allocated since the last collection, as CHARGED: an open
    /// allocation region counts whole. Never below the exact count, and a
    /// region is never granted past the threshold
    /// (`TaggedHeap::region_budget`), so the pacing gates that read this
    /// collect when they did before — at most one region early, never late.
    #[inline(always)]
    pub fn bytes_since_gc(&self) -> usize {
        self.mutators().map(|state| state.bytes_since_gc).sum()
    }

    /// Bytes allocated since the last collection, exact (GNU's `since_gc`):
    /// the open allocation regions' unused cells excluded. What
    /// `garbage-collect-maybe`'s FACTOR test and the memory profiler read.
    #[inline]
    pub fn bytes_since_gc_exact(&self) -> usize {
        let delta = self.allocation_region_deltas();
        self.mutators()
            .map(|state| state.exact_bytes_since_gc(delta))
            .sum()
    }

    /// The one place `bytes_since_gc` returns to zero.
    ///
    /// It banks what is being cleared, so that [`Self::total_allocated_bytes`]
    /// stays exact without the allocation path counting it a second time.
    /// Every collector site resets through here for that reason.
    #[doc(hidden)]
    pub fn reset_bytes_since_gc(&mut self) {
        // Close first, so what is banked is exactly what was handed out.
        self.close_alloc_regions();
        for state in self.mutators_mut() {
            state.bytes_banked_at_resets = state
                .bytes_banked_at_resets
                .saturating_add(state.bytes_since_gc as u64);
            state.bytes_since_gc = 0;
        }
        if let Some(shared) = &self.era_pool_shared {
            shared.store_budget_and_advance_generation(self.gc_threshold);
        }
    }

    /// Last-sweep runtime-owned heap census used by gc-cons-percentage.
    /// Image object storage is excluded, but separately owned hash backing
    /// counts (GNU alloc.c total_hash_table_bytes). External symbol cells
    /// are added by the evaluator's percentage census.
    pub fn live_bytes(&self) -> usize {
        self.live_bytes
    }

    pub fn buffer_value(&self, id: crate::value::buffer_vocab::BufferId) -> Option<TaggedValue> {
        self.buffer_registry.get(id.0 as usize).copied().flatten()
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn register_buffer_value(
        &mut self,
        id: crate::value::buffer_vocab::BufferId,
        value: TaggedValue,
    ) {
        let idx = id.0 as usize;
        if self.buffer_registry.len() <= idx {
            self.buffer_registry.resize(idx + 1, None);
        }
        self.buffer_registry[idx] = Some(value);
    }

    /// Arm killed-buffer fields as ephemerons for the next full collection.
    #[doc(hidden)]
    pub fn arm_killed_buffer_ephemerons(
        &mut self,
        killed: Vec<(crate::value::buffer_vocab::BufferId, Vec<TaggedValue>)>,
    ) {
        self.ephemeron_records.killed_buffer_ephemerons = killed.into_iter().collect();
    }

    /// Append `fields` into `slot` without adding duplicate bit patterns so
    /// retried refreshes stay bounded and idempotent while preserving the
    /// arm-time SATB preimage union.
    fn union_ephemeron_fields(slot: &mut Vec<TaggedValue>, fields: Vec<TaggedValue>) {
        for value in fields {
            let bits = value.bits();
            if !slot.iter().any(|existing| existing.bits() == bits) {
                slot.push(value);
            }
        }
    }

    /// Union the termination's current fields into a killed buffer's armed
    /// ephemeron snapshot (SATB preimage union, matching
    /// [`Self::refresh_retired_process_ephemeron`]).
    #[doc(hidden)]
    pub fn refresh_killed_buffer_ephemeron(
        &mut self,
        id: crate::value::buffer_vocab::BufferId,
        fields: Vec<TaggedValue>,
    ) {
        if let Some(slot) = self.ephemeron_records.killed_buffer_ephemerons.get_mut(&id) {
            Self::union_ephemeron_fields(slot, fields);
        }
    }

    /// Take the buffer ids reclaimed by the last full collection.
    #[doc(hidden)]
    pub fn take_reclaimed_buffer_ids(&mut self) -> Vec<crate::value::buffer_vocab::BufferId> {
        std::mem::take(&mut self.ephemeron_records.reclaimed_buffer_ids)
    }

    pub(crate) fn window_value(&self, id: u64) -> Option<TaggedValue> {
        self.window_registry.get(&id).copied()
    }

    pub(crate) fn register_window_value(&mut self, id: u64, value: TaggedValue) {
        self.window_registry.insert(id, value);
    }

    pub(crate) fn frame_value(&self, id: u64) -> Option<TaggedValue> {
        self.frame_registry.get(&id).copied()
    }

    pub(crate) fn register_frame_value(&mut self, id: u64, value: TaggedValue) {
        self.frame_registry.insert(id, value);
    }

    pub(crate) fn timer_value(&self, id: u64) -> Option<TaggedValue> {
        self.timer_registry.get(&id).copied()
    }

    pub(crate) fn register_timer_value(&mut self, id: u64, value: TaggedValue) {
        self.timer_registry.insert(id, value);
    }

    pub(crate) fn process_value(&self, id: crate::heap_types::ProcessId) -> Option<TaggedValue> {
        self.process_registry.get(&id).copied()
    }

    pub(crate) fn register_process_value(
        &mut self,
        id: crate::heap_types::ProcessId,
        value: TaggedValue,
    ) {
        self.process_registry.insert(id, value);
    }

    /// Arm retired process fields as ephemerons for the next full collection.
    #[doc(hidden)]
    pub fn arm_retired_process_ephemerons(
        &mut self,
        retired: Vec<(crate::heap_types::ProcessId, Vec<TaggedValue>)>,
    ) {
        self.ephemeron_records.retired_process_ephemerons = retired.into_iter().collect();
    }

    #[doc(hidden)]
    /// Union the termination's current fields into the retired record's
    /// ephemeron snapshot. The arm-time fields are the record's SATB
    /// preimage: `set-process-*` writes happen Rust-side, so they have no
    /// deletion barrier. Adding, never replacing, keeps every snapshot edge
    /// live until the next collection's own reachability decision.
    pub fn refresh_retired_process_ephemeron(
        &mut self,
        id: crate::heap_types::ProcessId,
        fields: Vec<TaggedValue>,
    ) {
        if let Some(slot) = self
            .ephemeron_records
            .retired_process_ephemerons
            .get_mut(&id)
        {
            Self::union_ephemeron_fields(slot, fields);
        }
    }

    /// Take the process ids reclaimed by the last full collection.
    #[doc(hidden)]
    pub fn take_reclaimed_process_ids(&mut self) -> Vec<crate::heap_types::ProcessId> {
        std::mem::take(&mut self.ephemeron_records.reclaimed_process_ids)
    }

    /// Return the registered window object for `id`, if materialized.
    #[doc(hidden)]
    pub fn registered_window_value(&self, id: u64) -> Option<TaggedValue> {
        self.window_value(id)
    }

    /// Return the registered frame object for `id`, if still present.
    #[doc(hidden)]
    pub fn registered_frame_value(&self, id: u64) -> Option<TaggedValue> {
        self.frame_value(id)
    }

    /// Arm deleted-frame fields as ephemerons for the next full collection.
    #[doc(hidden)]
    pub fn arm_deleted_frame_ephemerons(&mut self, deleted: Vec<(u64, Vec<TaggedValue>)>) {
        self.ephemeron_records.deleted_frame_ephemerons = deleted.into_iter().collect();
    }

    /// Union the termination's current fields into a deleted frame's armed
    /// ephemeron snapshot (SATB preimage union).
    #[doc(hidden)]
    pub fn refresh_deleted_frame_ephemeron(&mut self, id: u64, fields: Vec<TaggedValue>) {
        if let Some(slot) = self.ephemeron_records.deleted_frame_ephemerons.get_mut(&id) {
            Self::union_ephemeron_fields(slot, fields);
        }
    }

    /// Take the frame ids reclaimed by the last full collection.
    #[doc(hidden)]
    pub fn take_reclaimed_frame_ids(&mut self) -> Vec<u64> {
        std::mem::take(&mut self.ephemeron_records.reclaimed_frame_ids)
    }

    /// Arm deleted-window fields (for windows of deleted frames) as ephemerons
    /// for the next full collection.
    #[doc(hidden)]
    pub fn arm_deleted_window_ephemerons(&mut self, deleted: Vec<(u64, Vec<TaggedValue>)>) {
        self.ephemeron_records.deleted_window_ephemerons = deleted.into_iter().collect();
    }

    /// Union the termination's current fields into a deleted window's armed
    /// ephemeron snapshot (SATB preimage union, preserving any
    /// `set-window-parameter` mutations made during concurrent mark).
    #[doc(hidden)]
    pub fn refresh_deleted_window_ephemeron(&mut self, id: u64, fields: Vec<TaggedValue>) {
        if let Some(slot) = self
            .ephemeron_records
            .deleted_window_ephemerons
            .get_mut(&id)
        {
            Self::union_ephemeron_fields(slot, fields);
        }
    }

    /// Take the window ids reclaimed by the last full collection.
    #[doc(hidden)]
    pub fn take_reclaimed_window_ids(&mut self) -> Vec<u64> {
        std::mem::take(&mut self.ephemeron_records.reclaimed_window_ids)
    }

    /// Take all four reclaimed-ephemeron id lists atomically so no caller can
    /// settle a subset and leave stale ids behind.
    #[doc(hidden)]
    pub fn take_reclaimed_ephemeron_ids(&mut self) -> ReclaimedEphemeronIds {
        ReclaimedEphemeronIds {
            frames: self.take_reclaimed_frame_ids(),
            windows: self.take_reclaimed_window_ids(),
            processes: self.take_reclaimed_process_ids(),
            buffers: self.take_reclaimed_buffer_ids(),
        }
    }

    /// Drop an uncommitted explicit or automatic ephemeron arm.
    ///
    /// A collection that panics or abandons before its settlement commits must
    /// not leave killed buffers, retired processes, deleted frames, or deleted
    /// windows unrooted, and must not leave reclaimed ids for a later cycle to
    /// apply. Registry entries are left as they are. One function clears every
    /// kind so the disarms cannot drift.
    #[doc(hidden)]
    pub fn abandon_explicit_ephemerons(&mut self) {
        self.ephemeron_records.retired_process_ephemerons.clear();
        self.ephemeron_records.reclaimed_process_ids.clear();
        self.ephemeron_records.killed_buffer_ephemerons.clear();
        self.ephemeron_records.reclaimed_buffer_ids.clear();
        self.ephemeron_records.deleted_frame_ephemerons.clear();
        self.ephemeron_records.reclaimed_frame_ids.clear();
        self.ephemeron_records.deleted_window_ephemerons.clear();
        self.ephemeron_records.reclaimed_window_ids.clear();
    }

    /// True when no explicit or automatic ephemeron map or reclaimed-id list
    /// is armed. A pure reader: it writes nothing.
    #[doc(hidden)]
    pub fn explicit_ephemeron_arm_is_clear(&self) -> bool {
        let records = &self.ephemeron_records;
        records.retired_process_ephemerons.is_empty()
            && records.reclaimed_process_ids.is_empty()
            && records.killed_buffer_ephemerons.is_empty()
            && records.reclaimed_buffer_ids.is_empty()
            && records.deleted_frame_ephemerons.is_empty()
            && records.reclaimed_frame_ids.is_empty()
            && records.deleted_window_ephemerons.is_empty()
            && records.reclaimed_window_ids.is_empty()
    }

    /// Add one Context's slice to this heap's cycle bank.
    #[doc(hidden)]
    pub fn bank_cycle_elapsed(&mut self, slice: std::time::Duration) {
        self.cycle_time_bank.bank(slice);
    }

    /// Take the bank. The caller publishes it; the next cycle starts at zero.
    #[doc(hidden)]
    pub fn take_cycle_elapsed(&mut self) -> std::time::Duration {
        self.cycle_time_bank.take()
    }

    /// Time banked for the cycle in progress.
    #[doc(hidden)]
    pub fn cycle_elapsed(&self) -> std::time::Duration {
        self.cycle_time_bank.peek()
    }

    /// Reserve an unexposed `FloatObj` for the `gc-elapsed` publication of a
    /// split (concurrent or incremental-sweep) GC cycle that just started.
    ///
    /// Charging the float at cycle start matches GNU Emacs's synchronous
    /// `garbage_collect` (`src/alloc.c:5968-5974`), so completing an in-flight
    /// cycle at a later safepoint inside an unrelated Lisp loop does not
    /// inject a timing-dependent `+1` into `(memory-use-counts)`.
    #[doc(hidden)]
    pub fn reserve_gc_elapsed_float(&mut self) {
        let ptr = self.take_float_slot();
        // SAFETY: `take_float_slot()` returns a reserved, header-initialized
        // non-null slot from this heap's non-moving `float_arena`.
        #[cfg(any(test, feature = "test-support"))]
        unsafe {
            alloc_probe::record(ptr as *const GcHeader, self.non_cons_object_addrs.len())
        };
        let ptr = std::ptr::NonNull::new(ptr).expect("float arena slot must be non-null");
        self.cycle_time_bank.set_pending_gc_elapsed_float(ptr);
    }

    /// Populate and return the reserved `gc-elapsed` float for a completing
    /// split cycle, or allocate a fresh float when completing a synchronous
    /// cycle that did not reserve one in advance.
    #[doc(hidden)]
    pub fn finish_or_alloc_gc_elapsed_float(&mut self, value: f64) -> TaggedValue {
        if let Some(ptr) = self.cycle_time_bank.take_pending_gc_elapsed_float() {
            // SAFETY: `ptr` came from `self.take_float_slot()` on this heap's
            // non-moving `float_arena`, was born marked at the active cycle's
            // parity and rooted in `seed_internal_runtime_roots` until taken
            // here, and has never been exposed to Lisp or any other thread.
            // `FloatObj` holds no GC child pointers, so writing `.value` needs
            // no write barrier.
            unsafe {
                std::ptr::addr_of_mut!((*ptr.as_ptr()).value).write(value);
                TaggedValue::from_float_ptr(ptr.as_ptr())
            }
        } else {
            self.alloc_float(value)
        }
    }

    /// Drop any reserved `gc-elapsed` float without publishing it.
    #[doc(hidden)]
    pub fn discard_reserved_gc_elapsed_float(&mut self) {
        self.cycle_time_bank.discard_pending_gc_elapsed_float();
    }

    /// Wall microseconds of the context-root seed that just ran.
    ///
    /// One store per collection. The clock is the seed's existing total,
    /// not a per-root sample.
    #[doc(hidden)]
    pub fn note_context_seed_us(&mut self, us: u64) {
        self.cycle_time_bank.note_context_seed(us);
    }

    /// Context-root seed of the collection now marking. Eager trace lines
    /// read this. Zero until that seed runs.
    #[doc(hidden)]
    pub fn context_seed_us(&self) -> u64 {
        self.cycle_time_bank.context_seed_us()
    }

    /// Keep the context-root seed with the deferred sweep it belongs to.
    pub(super) fn snapshot_context_seed_for_sweep(&mut self) {
        self.cycle_time_bank.snapshot_context_seed();
    }

    /// Context-root seed frozen when the deferred sweep was armed.
    pub(super) fn sweep_context_seed_us(&self) -> u64 {
        self.cycle_time_bank.sweep_context_seed_us()
    }

    /// Register cons cells whose storage is owned by the loaded pdump image.
    ///
    /// # Safety
    /// `start..start+len` must remain mapped and writable for the lifetime of
    /// this heap.  The range must contain aligned `ConsCell` objects.
    #[doc(hidden)]
    pub unsafe fn register_mapped_cons_range(&mut self, start: *mut ConsCell, len: usize) {
        if len == 0 {
            return;
        }
        debug_assert_eq!(start as usize % std::mem::align_of::<ConsCell>(), 0);
        self.extend_dump_span(start as usize, len.saturating_mul(size_of::<ConsCell>()));
        // SAFETY: caller's `register_mapped_cons_range` safety contract guarantees
        // `start..start+len` holds aligned, live `ConsCell`s for the heap's lifetime.
        self.mapped_cons_ranges
            .push(unsafe { MappedConsRange::new(start, len) });
        let state = self.current_mutator_gc_mut();
        state.allocated_count = state.allocated_count.saturating_add(len);
    }

    /// Register float objects whose storage is owned by the loaded pdump image.
    ///
    /// # Safety
    /// `start..start+len` must remain mapped and writable for the lifetime of
    /// this heap.  The range must contain aligned `FloatObj` objects.
    #[doc(hidden)]
    pub unsafe fn register_mapped_float_range(&mut self, start: *mut FloatObj, len: usize) {
        if len == 0 {
            return;
        }
        debug_assert_eq!(start as usize % std::mem::align_of::<FloatObj>(), 0);
        self.extend_dump_span(start as usize, len.saturating_mul(size_of::<FloatObj>()));
        // SAFETY: caller's `register_mapped_float_range` safety contract guarantees
        // `start..start+len` holds aligned, live `FloatObj`s for the heap's lifetime.
        self.mapped_float_ranges
            .push(unsafe { MappedFloatRange::new(start, len) });
        let state = self.current_mutator_gc_mut();
        state.allocated_count = state.allocated_count.saturating_add(len);
    }

    /// Register a vectorlike object whose storage is owned by the loaded pdump image.
    ///
    /// # Safety
    /// `header` must point at a complete, aligned vectorlike object that remains
    /// mapped and writable for the lifetime of this heap.
    /// Pre-size the mapped-object registries for a load about to register
    /// `veclikes` + `strings` objects (a 12K-entry FxHashMap grown by
    /// rehashing costs several M Ir across a pdump load).
    pub fn reserve_mapped_object_capacity(&mut self, veclikes: usize, strings: usize) {
        self.mapped_veclike_objects.reserve(veclikes);
        self.mapped_veclike_index_by_addr.reserve(veclikes);
        self.mapped_string_objects.reserve(strings);
        self.mapped_string_index_by_addr.reserve(strings);
    }

    #[doc(hidden)]
    pub unsafe fn register_mapped_veclike_object(
        &mut self,
        header: *mut VecLikeHeader,
        byte_len: usize,
    ) {
        if byte_len == 0 {
            return;
        }
        debug_assert_eq!(header as usize % std::mem::align_of::<VecLikeHeader>(), 0);
        self.extend_dump_span(header as usize, byte_len);
        let index = self.mapped_veclike_objects.len();
        let prev = self
            .mapped_veclike_index_by_addr
            .insert(header as usize, index);
        debug_assert!(prev.is_none(), "mapped vectorlike object registered twice");
        // SAFETY: caller's `register_mapped_veclike_object` safety contract
        // guarantees `header` is a complete, aligned, live veclike for the heap's lifetime.
        self.mapped_veclike_objects
            .push(unsafe { MappedVecLikeObject::new(header, byte_len) });
        // SAFETY: this loader registration proves the complete mapped header
        // remains live until heap teardown.
        unsafe { self.register_image_hash_table(header) };
        // B14a: if a mapped weak hash table is registered after the dump is
        // already blackened (`dump_blackened`), register it unconditionally in
        // `always_swept_weak_tables_set` so `supported()` and
        // `mark_and_sweep_weak_tables()` never miss it.
        if self.dump_blackened && unsafe { (*header).type_tag } == VecLikeType::HashTable {
            let ht_ptr = header as *mut HashTableObj;
            // SAFETY: sole serial loader owns the heap here and `header` is a
            // complete live `HashTableObj` for the dump's lifetime.
            let is_weak = unsafe {
                self.collector_tables()
                    .inspect(ht_ptr, |ht| ht.weakness.is_some())
            };
            if is_weak && self.always_swept_weak_tables_set.insert(ht_ptr) {
                self.always_swept_weak_tables.push(ht_ptr);
            }
        }
        let state = self.current_mutator_gc_mut();
        state.allocated_count = state.allocated_count.saturating_add(1);
    }

    /// Register a string object whose storage is owned by the loaded pdump image.
    ///
    /// # Safety
    /// `ptr` must point at a complete, aligned string object that remains
    /// mapped and writable for the lifetime of this heap.
    #[doc(hidden)]
    pub unsafe fn register_mapped_string_object(&mut self, ptr: *mut StringObj, byte_len: usize) {
        if byte_len == 0 {
            return;
        }
        debug_assert_eq!(ptr as usize % std::mem::align_of::<StringObj>(), 0);
        self.extend_dump_span(ptr as usize, byte_len);
        let index = self.mapped_string_objects.len();
        let prev = self.mapped_string_index_by_addr.insert(ptr as usize, index);
        debug_assert!(prev.is_none(), "mapped string object registered twice");
        // SAFETY: caller's `register_mapped_string_object` safety contract
        // guarantees `ptr` is a complete, aligned, live `StringObj` for the heap's lifetime.
        self.mapped_string_objects
            .push(unsafe { MappedStringObject::new(ptr, byte_len) });
        let state = self.current_mutator_gc_mut();
        state.allocated_count = state.allocated_count.saturating_add(1);

        let string = unsafe { &(*ptr).data };
        if string.sbytes() == 0 {
            let value = unsafe { TaggedValue::from_string_ptr(ptr) };
            self.canonical_empty_strings
                .install_mapped(string.storage_kind(), value);
        }
    }

    /// Register a contiguous, image-owned mapped heap backing `[start, start + len_bytes)`.
    ///
    /// Calling this for a single contiguous pdump `MappedHeapView` collapses all
    /// mapped objects inside that backing into one exact span with zero gaps, so
    /// `owner_is_mapped` stays O(1) without hash lookups or binary searches.
    ///
    /// # Safety
    /// `[start, start + len_bytes)` must be exclusively owned by the loaded
    /// pdump image for the entire lifetime of this heap; no heap-owned object
    /// (`Box`, arena page, or cons block) may ever reside in this range.
    #[doc(hidden)]
    pub unsafe fn register_mapped_image_backing(&mut self, start: *const u8, len_bytes: usize) {
        if len_bytes == 0 {
            return;
        }
        self.extend_dump_span(start as usize, len_bytes);
    }

    /// Stamp VALUE, a heap object the pdump loader reconstructed from a
    /// dump-image row, as an image resident.
    ///
    /// The first partition cycle's promotion makes exactly these objects
    /// permanent; every other survivor is tenured only. Mapped image objects
    /// need no stamp (their residency is the mapped mark side tables), and
    /// conses have no header: both are ignored, as is anything this heap does
    /// not own.
    ///
    /// The loader calls this once per reconstructed image row before the
    /// image is published, so the byte is written before any mutator or
    /// collector can observe the object.
    #[doc(hidden)]
    pub fn note_image_object(&mut self, value: TaggedValue) -> ImageStamp {
        if value.is_cons() {
            return ImageStamp::NotStamped;
        }
        let Some(addr) = Self::value_heap_addr(value) else {
            return ImageStamp::NotStamped;
        };
        if self.owner_is_mapped(value) || !self.owns_heap_value_object(value, addr) {
            return ImageStamp::NotStamped;
        }
        // SAFETY: the ownership oracle just proved this is a live initialized
        // non-cons heap object, and the loader runs single-threaded before the
        // image is published, so no mark or mutator reads the byte.
        unsafe {
            let header = &mut *(addr as *mut GcHeader);
            let veclike = header.kind == HeapObjectKind::VecLike;
            header.flags = header.flags.with_image_resident();
            if veclike {
                self.register_image_hash_table(addr as *const VecLikeHeader);
            }
        }
        ImageStamp::Stamped
    }

    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn is_dirty_owner(&self, owner: TaggedValue) -> bool {
        self.dirty_owner_bits.contains(&owner.bits())
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn clear_dirty_owners(&mut self) {
        self.dirty_owners.clear();
        self.dirty_owner_bits.clear();
    }

    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn dirty_writes(&self) -> &[HeapWriteRecord] {
        &self.dirty_writes
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn clear_dirty_writes(&mut self) {
        self.dirty_writes.clear();
    }

    /// Snapshot allocator-backed GC page occupancy and the directly-owned
    /// payload capacities of live objects. This does not attempt to reproduce
    /// process RSS: symbol registries, evaluator stacks, display caches,
    /// allocator metadata, and nested hash-key allocations live outside this
    /// accounting and are intentionally exposed as the RSS remainder.
    #[doc(hidden)]
    pub fn layout_stats(&self) -> HeapLayoutStats {
        // The free-list walk below would miss an open region's cells and
        // `cons_live_count` would count them: callers close first.
        debug_assert!(
            !self.alloc_regions_open(),
            "layout_stats with an open allocation region"
        );
        let mut free_cells_by_block = vec![0usize; self.cons_blocks.len()];
        let bumped_cons_slots: usize = self
            .cons_blocks
            .iter()
            .map(|block| block.next_index())
            .sum();
        let mut free_count = 0usize;
        for (base, count) in self.cons_allocator.free_counts() {
            if let Some(&block_index) = self.cons_block_index_by_base.get(&base.addr()) {
                free_cells_by_block[block_index] = count;
            }
            free_count += count;
        }
        debug_assert!(free_count <= bumped_cons_slots);

        let mut cons = ConsLayoutStats {
            pages: self.cons_blocks.len(),
            page_bytes: CONS_BLOCK_BYTES,
            capacity_slots: self.cons_blocks.len().saturating_mul(CONS_BLOCK_SIZE),
            bumped_slots: bumped_cons_slots,
            live_slots: bumped_cons_slots.saturating_sub(free_count),
            reclaimed_slots: free_count,
            never_used_slots: self
                .cons_blocks
                .len()
                .saturating_mul(CONS_BLOCK_SIZE)
                .saturating_sub(bumped_cons_slots),
            ..ConsLayoutStats::default()
        };
        for (block, reclaimed) in self.cons_blocks.iter().zip(free_cells_by_block) {
            let live = (block.next_index()).saturating_sub(reclaimed);
            if live == 0 {
                cons.empty_pages += 1;
            } else if live == CONS_BLOCK_SIZE {
                cons.full_pages += 1;
            } else {
                cons.partial_pages += 1;
            }
        }
        cons.occupied_bytes = cons.live_slots.saturating_mul(size_of::<ConsCell>());
        debug_assert_eq!(cons.live_slots, self.cons_live_count);

        let arenas = vec![
            self.float_arena.layout_stats(|_| PayloadLayout::default()),
            self.string_arena
                .layout_stats(|object| Self::string_payload_layout(&object.data)),
            self.vector_arena
                .layout_stats(|object| Self::value_vec_payload_layout(&object.data)),
            self.bytecode_arena
                .layout_stats(Self::bytecode_payload_layout),
            self.lambda_arena.layout_stats(|object| {
                Self::closure_payload_layout(&object.data, object.parsed_params.get())
            }),
            self.macro_arena.layout_stats(|object| {
                Self::closure_payload_layout(&object.data, object.parsed_params.get())
            }),
            self.record_arena
                .layout_stats(|object| Self::value_vec_payload_layout(&object.data)),
            self.symbol_with_pos_arena
                .layout_stats(|_| PayloadLayout::default()),
            self.marker_arena.layout_stats(|_| PayloadLayout::default()),
            self.bignum_arena
                .layout_stats(|object| Self::bignum_payload_layout(&object.value)),
            self.bool_vector_arena
                .layout_stats(Self::bool_vector_payload_layout),
        ];

        let mapped_conses = self
            .mapped_cons_ranges
            .iter()
            .map(MappedConsRange::len)
            .sum();
        let mapped_floats = self
            .mapped_float_ranges
            .iter()
            .map(MappedFloatRange::len)
            .sum();
        let mut mapped = MappedLayoutStats {
            conses: mapped_conses,
            floats: mapped_floats,
            strings: self.mapped_string_objects.len(),
            veclikes: self.mapped_veclike_objects.len(),
            object_image_bytes: mapped_conses
                .saturating_mul(size_of::<ConsCell>())
                .saturating_add(mapped_floats.saturating_mul(size_of::<FloatObj>()))
                .saturating_add(
                    self.mapped_string_objects
                        .iter()
                        .map(MappedStringObject::byte_len)
                        .sum::<usize>(),
                )
                .saturating_add(
                    self.mapped_veclike_objects
                        .iter()
                        .map(MappedVecLikeObject::byte_len)
                        .sum::<usize>(),
                ),
            ..MappedLayoutStats::default()
        };
        for object in &self.mapped_string_objects {
            let payload = unsafe { Self::string_payload_layout(&(*object.ptr()).data) };
            if payload.owned {
                mapped.copied_string_payloads += 1;
                mapped.copied_string_capacity_bytes = mapped
                    .copied_string_capacity_bytes
                    .saturating_add(payload.capacity_bytes);
            }
        }
        for object in &self.mapped_veclike_objects {
            // SAFETY: `object.header()` is a live mapped `VecLikeHeader` registered in `self`.
            let payload = unsafe { Self::veclike_payload_layout(object.header()) };
            if payload.owned {
                mapped.copied_veclike_payloads += 1;
                mapped.copied_veclike_capacity_bytes = mapped
                    .copied_veclike_capacity_bytes
                    .saturating_add(payload.capacity_bytes);
            }
        }

        let mut boxed = Vec::new();
        // SAFETY: `self.all_objects` and `self.tenured_objects` are live intrusive boxed lists owned by `self`.
        unsafe {
            self.note_boxed_list_layout(self.all_objects, &mut boxed);
            self.note_boxed_list_layout(self.tenured_objects, &mut boxed);
            self.note_boxed_list_layout(self.generational.old_objects, &mut boxed);
            self.note_boxed_list_layout(self.generational.old_sweep_pending, &mut boxed);
        }
        boxed.sort_by_key(|layout| std::cmp::Reverse(layout.known_bytes));

        let page_backing_bytes = cons
            .pages
            .saturating_mul(cons.page_bytes)
            .saturating_add(arenas.iter().map(|arena| arena.page_bytes).sum::<usize>());
        let known_payload_capacity_bytes = arenas
            .iter()
            .map(|arena| arena.payload_capacity_bytes)
            .sum::<usize>()
            .saturating_add(mapped.copied_string_capacity_bytes)
            .saturating_add(mapped.copied_veclike_capacity_bytes);

        HeapLayoutStats {
            allocated_objects: self.mutators().map(|state| state.allocated_count).sum(),
            // Pacing excludes the immortal image; this diagnostic retains its
            // mapped object storage as well as subsequent runtime allocation.
            // Full owned backing/payload capacities are reported separately.
            managed_live_bytes: self
                .live_bytes
                .saturating_add(mapped.object_image_bytes)
                .saturating_add(self.bytes_since_gc()),
            page_backing_bytes,
            known_payload_capacity_bytes,
            cons,
            arenas,
            mapped,
            boxed,
        }
    }
}

#[cfg(test)]
pub(crate) mod b13_test_hooks {
    use super::*;
    impl TaggedHeap {
        pub(crate) fn dirty_owner_count(&self) -> usize {
            self.dirty_owners.len()
        }

        pub(crate) fn dirty_write_count(&self) -> usize {
            self.dirty_writes.len()
        }
    }
}

/// Retired-process, killed-buffer, deleted-frame, and deleted-window records
/// armed as ephemerons for the next explicit full collection, keyed on the
/// process, buffer, frame, or window object, plus the ids that collection did
/// not reach.
///
/// There is no durable set of reclaimed frame ids. Frame creation mints the
/// object, and a later missing `frame_registry` entry means reclaimed or
/// never created.
#[derive(Default)]
pub(crate) struct EphemeronRecords {
    /// Retired process fields armed for the next stop-the-world full cycle.
    pub(crate) retired_process_ephemerons:
        FxHashMap<crate::heap_types::ProcessId, Vec<TaggedValue>>,
    /// Process ids whose ephemeron keys were unreachable in the last full cycle.
    pub(crate) reclaimed_process_ids: Vec<crate::heap_types::ProcessId>,
    /// Killed-buffer fields armed for the next stop-the-world full cycle.
    pub(crate) killed_buffer_ephemerons:
        FxHashMap<crate::value::buffer_vocab::BufferId, Vec<TaggedValue>>,
    /// Buffer ids whose ephemeron keys were unreachable in the last full cycle.
    pub(crate) reclaimed_buffer_ids: Vec<crate::value::buffer_vocab::BufferId>,
    /// Deleted-frame fields armed for the next stop-the-world full cycle.
    pub(crate) deleted_frame_ephemerons: FxHashMap<u64, Vec<TaggedValue>>,
    /// Frame ids whose ephemeron keys were unreachable in the last full cycle.
    pub(crate) reclaimed_frame_ids: Vec<u64>,
    /// Deleted-window fields (for windows of deleted frames) armed for the next
    /// stop-the-world full cycle.
    pub(crate) deleted_window_ephemerons: FxHashMap<u64, Vec<TaggedValue>>,
    /// Window ids whose ephemeron keys were unreachable in the last full cycle.
    pub(crate) reclaimed_window_ids: Vec<u64>,
}

#[cfg(test)]
#[path = "tests/ephemeron_cross_kind_test.rs"]
mod ephemeron_cross_kind_tests;
