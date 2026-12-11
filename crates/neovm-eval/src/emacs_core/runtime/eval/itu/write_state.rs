//! World-owned ITU cons-write invalidation state and per-heap sink callbacks.
//!
//! Owned directly by `struct World` (declared AFTER `tagged_heap` so
//! `tagged_heap` drops before `WorldItuWriteState`). Every `ConsWriteSinkVtable`
//! hook operates strictly through shared provenance (`&WorldItuWriteState`) with
//! zero allocation, zero blocking locks, zero polls, zero parks, and zero L1.

use neovm_value::tagged::gc::HeapIdentity;
use neovm_value::tagged::mutate::{
    ConsPrepareDecision, ConsSlot, ConsWriteRoute, ConsWriteSink, ConsWriteSinkVtable,
    ConsWriteTicket,
};
use rustc_hash::FxHashMap;
use smallvec::SmallVec;
use std::ptr::{self, NonNull};
use std::sync::atomic::{AtomicPtr, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// Absorbing/lifecycle states of a World-owned ITU prototype generation word.
pub(crate) const PROTO_BUILDING: u8 = 0;
pub(crate) const PROTO_PUBLISHED: u8 = 1;
pub(crate) const PROTO_PENDING: u8 = 2;
pub(crate) const PROTO_ABANDONED: u8 = 3;

/// Fixed-capacity pre-allocated reservation ring inside `WorldItuWriteState`.
pub(crate) const RESERVATION_RING_CAP: usize = 64;

const SLOT_FREE: u8 = 0;
const SLOT_RESERVED: u8 = 1;
const SLOT_PREMARKED: u8 = 2;
const SLOT_READY: u8 = 3;
const SLOT_CANCEL: u8 = 4;

/// Unique prototype generation identifier within one `World`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct ProtoGenId(pub(crate) u64);

/// Handle held by a compiled ITU cache entry referencing its World-owned state.
#[derive(Clone, Debug)]
pub(crate) struct ProtoHandle {
    pub(crate) id: ProtoGenId,
    /// World-owned per-prototype state word (`PROTO_PUBLISHED` -> `PROTO_PENDING`).
    pub(crate) state_word: Arc<AtomicU8>,
    /// World overflow generation Acquire-sampled before watch publication.
    pub(crate) overflow_gen: u64,
    /// Untagged cons cell addresses watched by this prototype.
    pub(crate) watched_addrs: Vec<usize>,
}

/// Snapshot of sink activity counters (for tests and diagnostics).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WorldItuSinkStats {
    pub cons_invalidations: u64,
    pub prepared_reserved: u64,
    pub prepared_overflow: u64,
    pub premarked: u64,
    pub published: u64,
    pub cancelled: u64,
    pub overflow_bumps: u64,
    pub overflow_completions: u64,
    pub overflow_gen: u64,
    pub active_reservations: usize,
    pub active_overflow_writers: usize,
}

#[inline]
fn bloom_mask(cell_addr: usize) -> u64 {
    let h = (cell_addr as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    let b1 = (h >> 58) & 63;
    let b2 = (h >> 52) & 63;
    (1u64 << b1) | (1u64 << b2)
}

/// Immutable read-only watch table published atomically to sink callbacks.
struct WatchSnapshot {
    cons_map: FxHashMap<usize, SmallVec<[Arc<AtomicU8>; 2]>>,
}

struct ReservationSlot {
    state: AtomicU8,
    ticket_id: AtomicU64,
    cell_addr: AtomicUsize,
    slot_kind: AtomicU8,
}

impl ReservationSlot {
    const fn new() -> Self {
        Self {
            state: AtomicU8::new(SLOT_FREE),
            ticket_id: AtomicU64::new(0),
            cell_addr: AtomicUsize::new(0),
            slot_kind: AtomicU8::new(0),
        }
    }
}

#[derive(Default)]
struct WorldWatchRegistry {
    next_proto_id: u64,
    protos: FxHashMap<ProtoGenId, (Arc<AtomicU8>, Vec<usize>)>,
    cons_subscribers: FxHashMap<usize, SmallVec<[ProtoGenId; 2]>>,
    retired_snapshots: Vec<*mut WatchSnapshot>,
}

// SAFETY: `retired_snapshots` holds owned `Box::into_raw` pointers to immutable
// `WatchSnapshot`s freed exclusively under the registry mutex or `Drop`.
unsafe impl Send for WorldWatchRegistry {}

/// World-scoped ITU cons-write invalidation state.
///
/// Declared after `tagged_heap` in `struct World` so `TaggedHeap` drops before
/// `WorldItuWriteState` and every bound sink pointer stays valid for the full
/// heap lifetime.
pub(crate) struct WorldItuWriteState {
    /// 64-bit bloom filter over all currently watched untagged cons addresses.
    cons_bloom: AtomicU64,
    /// Immutable published watch table read by sink callbacks (null when empty).
    active_snapshot: AtomicPtr<WatchSnapshot>,
    /// World overflow generation (saturating CAS loop at `u64::MAX`, never wraps).
    overflow_gen: AtomicU64,
    /// Active writers currently between `bump_overflow` and `complete_overflow`.
    active_overflow_writers: AtomicUsize,
    /// Active writers currently holding a `Reserved(ticket)` slot.
    active_reservations: AtomicUsize,
    /// Debug-only active hook depth asserting `retire_snapshot_locked` never
    /// overlaps an in-flight sink callback under the serial ITU-3 thread fence.
    #[cfg(debug_assertions)]
    active_hook_depth: AtomicUsize,
    /// Monotonic ticket sequence for non-zero opaque `ConsWriteTicket` values.
    ticket_seq: AtomicU64,
    /// Ring cursor for claiming free reservation slots.
    slot_cursor: AtomicUsize,
    /// Fixed-capacity pre-allocated reservation ring (zero heap alloc in hooks).
    slots: [ReservationSlot; RESERVATION_RING_CAP],
    /// Atomic observability counters.
    cons_invalidations: AtomicU64,
    prepared_reserved: AtomicU64,
    prepared_overflow: AtomicU64,
    premarked: AtomicU64,
    published: AtomicU64,
    cancelled: AtomicU64,
    overflow_bumps: AtomicU64,
    overflow_completions: AtomicU64,
    /// Mutable watch registration tables (NEVER locked by sink callbacks).
    registry: Mutex<WorldWatchRegistry>,
}

static_assertions::assert_impl_all!(WorldItuWriteState: Send, Sync);

impl WorldItuWriteState {
    pub(crate) fn new() -> Self {
        Self {
            cons_bloom: AtomicU64::new(0),
            active_snapshot: AtomicPtr::new(ptr::null_mut()),
            overflow_gen: AtomicU64::new(0),
            active_overflow_writers: AtomicUsize::new(0),
            active_reservations: AtomicUsize::new(0),
            #[cfg(debug_assertions)]
            active_hook_depth: AtomicUsize::new(0),
            ticket_seq: AtomicU64::new(0),
            slot_cursor: AtomicUsize::new(0),
            slots: std::array::from_fn(|_| ReservationSlot::new()),
            cons_invalidations: AtomicU64::new(0),
            prepared_reserved: AtomicU64::new(0),
            prepared_overflow: AtomicU64::new(0),
            premarked: AtomicU64::new(0),
            published: AtomicU64::new(0),
            cancelled: AtomicU64::new(0),
            overflow_bumps: AtomicU64::new(0),
            overflow_completions: AtomicU64::new(0),
            registry: Mutex::new(WorldWatchRegistry::default()),
        }
    }

    /// Construct the inert `ConsWriteSink` pointing at this stable heap-allocated
    /// `WorldItuWriteState`. Must be called on the final `Box<WorldItuWriteState>`
    /// allocation installed into `struct World`.
    pub(crate) fn make_sink(
        &self,
        heap_identity: HeapIdentity,
        world_generation: u64,
    ) -> ConsWriteSink {
        ConsWriteSink::new(
            heap_identity,
            world_generation,
            &WORLD_ITU_CONS_WRITE_VTABLE,
            NonNull::from(self).cast(),
        )
    }

    /// Current World overflow generation (`Acquire`).
    #[inline]
    pub(crate) fn overflow_gen(&self) -> u64 {
        self.overflow_gen.load(Ordering::Acquire)
    }

    /// Total number of prototype cons invalidations triggered by this World's sink.
    #[inline]
    pub(crate) fn cons_invalidations(&self) -> u64 {
        self.cons_invalidations.load(Ordering::Acquire)
    }

    /// Whether a previously registered prototype has been invalidated by a live
    /// cons store or an overflow event (O(1), two atomic loads).
    #[inline]
    pub(crate) fn is_proto_invalidated(&self, handle: &ProtoHandle) -> bool {
        let state = handle.state_word.load(Ordering::Acquire);
        if state == PROTO_PENDING || state == PROTO_ABANDONED {
            return true;
        }
        let cur_overflow = self.overflow_gen.load(Ordering::Acquire);
        cur_overflow == u64::MAX || cur_overflow != handle.overflow_gen
    }

    /// Register exact untagged code-cons watches for a newly compiled prototype
    /// and publish its immutable watch snapshot.
    pub(crate) fn register_proto(&self, watched_addrs: Vec<usize>) -> ProtoHandle {
        let mut reg = self
            .registry
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let overflow_gen = self.overflow_gen.load(Ordering::Acquire);
        reg.next_proto_id = reg.next_proto_id.wrapping_add(1).max(1);
        let id = ProtoGenId(reg.next_proto_id);
        let state_word = Arc::new(AtomicU8::new(PROTO_BUILDING));

        let mut deduped = watched_addrs;
        deduped.sort_unstable();
        deduped.dedup();
        for &addr in &deduped {
            let owners = reg.cons_subscribers.entry(addr).or_default();
            if !owners.contains(&id) {
                owners.push(id);
            }
        }
        reg.protos
            .insert(id, (Arc::clone(&state_word), deduped.clone()));
        self.publish_snapshot_locked(&mut reg);
        // Transition Building -> Published only after the snapshot & bloom are live.
        let _ = state_word.compare_exchange(
            PROTO_BUILDING,
            PROTO_PUBLISHED,
            Ordering::Release,
            Ordering::Acquire,
        );
        ProtoHandle {
            id,
            state_word,
            overflow_gen,
            watched_addrs: deduped,
        }
    }

    /// Unregister all watches owned by `id` and republish the watch snapshot.
    pub(crate) fn unregister_proto(&self, id: ProtoGenId) {
        let mut reg = self
            .registry
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let Some((_, addrs)) = reg.protos.remove(&id) else {
            return;
        };
        for addr in addrs {
            if let Some(owners) = reg.cons_subscribers.get_mut(&addr) {
                owners.retain(|owner| *owner != id);
                if owners.is_empty() {
                    reg.cons_subscribers.remove(&addr);
                }
            }
        }
        self.publish_snapshot_locked(&mut reg);
    }

    /// Remove every registered watch and republish an empty watch snapshot.
    pub(crate) fn clear_all_watches(&self) {
        let mut reg = self
            .registry
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        reg.protos.clear();
        reg.cons_subscribers.clear();
        self.publish_snapshot_locked(&mut reg);
    }

    /// Whether zero watches are currently registered in this World.
    pub(crate) fn has_no_watches(&self) -> bool {
        self.cons_bloom.load(Ordering::Acquire) == 0
            && self.active_snapshot.load(Ordering::Acquire).is_null()
    }

    /// Snapshot of sink observability counters.
    pub fn stats_snapshot(&self) -> WorldItuSinkStats {
        WorldItuSinkStats {
            cons_invalidations: self.cons_invalidations.load(Ordering::Acquire),
            prepared_reserved: self.prepared_reserved.load(Ordering::Acquire),
            prepared_overflow: self.prepared_overflow.load(Ordering::Acquire),
            premarked: self.premarked.load(Ordering::Acquire),
            published: self.published.load(Ordering::Acquire),
            cancelled: self.cancelled.load(Ordering::Acquire),
            overflow_bumps: self.overflow_bumps.load(Ordering::Acquire),
            overflow_completions: self.overflow_completions.load(Ordering::Acquire),
            overflow_gen: self.overflow_gen.load(Ordering::Acquire),
            active_reservations: self.active_reservations.load(Ordering::Acquire),
            active_overflow_writers: self.active_overflow_writers.load(Ordering::Acquire),
        }
    }

    /// Reset observability counters (used by test cache resets).
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn reset_stats_for_test(&self) {
        self.cons_invalidations.store(0, Ordering::Release);
        self.prepared_reserved.store(0, Ordering::Release);
        self.prepared_overflow.store(0, Ordering::Release);
        self.premarked.store(0, Ordering::Release);
        self.published.store(0, Ordering::Release);
        self.cancelled.store(0, Ordering::Release);
        self.overflow_bumps.store(0, Ordering::Release);
        self.overflow_completions.store(0, Ordering::Release);
    }

    fn publish_snapshot_locked(&self, reg: &mut WorldWatchRegistry) {
        if reg.cons_subscribers.is_empty() {
            // Clear bloom first so readers observe empty before snapshot goes null.
            self.cons_bloom.store(0, Ordering::Release);
            let old = self.active_snapshot.swap(ptr::null_mut(), Ordering::AcqRel);
            // SAFETY: `old` was installed by `publish_snapshot_locked` from
            // `Box::into_raw`, and `registry` mutex serializes snapshot retirement.
            unsafe { self.retire_snapshot_locked(reg, old) };
            return;
        }
        let mut bloom = 0u64;
        let mut cons_map: FxHashMap<usize, SmallVec<[Arc<AtomicU8>; 2]>> =
            FxHashMap::with_capacity_and_hasher(reg.cons_subscribers.len(), Default::default());
        for (&addr, proto_ids) in &reg.cons_subscribers {
            bloom |= bloom_mask(addr);
            let mut words = SmallVec::with_capacity(proto_ids.len());
            for id in proto_ids {
                if let Some((word, _)) = reg.protos.get(id) {
                    words.push(Arc::clone(word));
                }
            }
            if !words.is_empty() {
                cons_map.insert(addr, words);
            }
        }
        let new_ptr = Box::into_raw(Box::new(WatchSnapshot { cons_map }));
        // Publish snapshot BEFORE raising bloom bits so any reader observing a
        // set bloom bit sees a snapshot containing the watch.
        let old = self.active_snapshot.swap(new_ptr, Ordering::AcqRel);
        self.cons_bloom.store(bloom, Ordering::Release);
        // SAFETY: `old` was installed by `publish_snapshot_locked` from
        // `Box::into_raw`, and `registry` mutex serializes snapshot retirement.
        unsafe { self.retire_snapshot_locked(reg, old) };
    }

    /// Retire a previously published `WatchSnapshot` pointer.
    ///
    /// # Safety
    /// - `old` must either be null or a unique pointer previously returned by
    ///   `Box::into_raw(Box::new(WatchSnapshot { .. }))` and atomically swapped
    ///   out of `self.active_snapshot`.
    /// - Under serial ITU-3, the thread fence guarantees no concurrent hook
    ///   invocation is reading `old` while `publish_snapshot_locked` runs
    ///   (parallel ITU-3 replaces this with G6 QSBR before lifting the fence).
    unsafe fn retire_snapshot_locked(&self, reg: &mut WorldWatchRegistry, old: *mut WatchSnapshot) {
        if old.is_null() {
            return;
        }
        #[cfg(debug_assertions)]
        debug_assert_eq!(
            self.active_hook_depth.load(Ordering::Acquire),
            0,
            "WatchSnapshot retirement overlapped an active sink hook"
        );
        if self.active_reservations.load(Ordering::Acquire) == 0
            && self.active_overflow_writers.load(Ordering::Acquire) == 0
        {
            // SAFETY: caller upholds `old` came from `Box::into_raw` and no
            // permit or concurrent hook can dereference it under the serial fence.
            unsafe { drop(Box::from_raw(old)) };
            for stale in reg.retired_snapshots.drain(..) {
                unsafe { drop(Box::from_raw(stale)) };
            }
        } else {
            reg.retired_snapshots.push(old);
        }
    }

    #[inline]
    fn is_watched_cell(&self, cell_addr: usize) -> bool {
        #[cfg(debug_assertions)]
        struct HookDepthGuard<'a>(&'a AtomicUsize);
        #[cfg(debug_assertions)]
        impl Drop for HookDepthGuard<'_> {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::Release);
            }
        }
        #[cfg(debug_assertions)]
        let _guard = {
            self.active_hook_depth.fetch_add(1, Ordering::AcqRel);
            HookDepthGuard(&self.active_hook_depth)
        };
        let bloom = self.cons_bloom.load(Ordering::Acquire);
        if bloom == 0 {
            return false;
        }
        let mask = bloom_mask(cell_addr);
        if (bloom & mask) != mask {
            return false;
        }
        let snap = self.active_snapshot.load(Ordering::Acquire);
        if snap.is_null() {
            return false;
        }
        // SAFETY: `snap` is an immutable `WatchSnapshot` live for the duration
        // of this non-polling hook call under serial World turn.
        unsafe { (*snap).cons_map.contains_key(&cell_addr) }
    }

    #[inline]
    fn premark_cell_subscribers(&self, cell_addr: usize) {
        #[cfg(debug_assertions)]
        struct HookDepthGuard<'a>(&'a AtomicUsize);
        #[cfg(debug_assertions)]
        impl Drop for HookDepthGuard<'_> {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::Release);
            }
        }
        #[cfg(debug_assertions)]
        let _guard = {
            self.active_hook_depth.fetch_add(1, Ordering::AcqRel);
            HookDepthGuard(&self.active_hook_depth)
        };
        let snap = self.active_snapshot.load(Ordering::Acquire);
        if snap.is_null() {
            return;
        }
        // SAFETY: immutable `WatchSnapshot` live during this hook.
        if let Some(words) = unsafe { (*snap).cons_map.get(&cell_addr) } {
            for word in words {
                if word.swap(PROTO_PENDING, Ordering::Release) != PROTO_PENDING {
                    self.cons_invalidations.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn set_overflow_gen_for_test(&self, value: u64) {
        self.overflow_gen.store(value, Ordering::Release);
    }

    pub(super) fn hook_prepare(&self, cell_addr: usize, slot: ConsSlot) -> ConsPrepareDecision {
        if !self.is_watched_cell(cell_addr) {
            return ConsPrepareDecision::Unwatched;
        }
        let start = self.slot_cursor.fetch_add(1, Ordering::Relaxed);
        let slot_tag = match slot {
            ConsSlot::Car => 0u8,
            ConsSlot::Cdr => 1u8,
        };
        for offset in 0..RESERVATION_RING_CAP {
            let idx = (start.wrapping_add(offset)) % RESERVATION_RING_CAP;
            let entry = &self.slots[idx];
            if entry
                .state
                .compare_exchange(
                    SLOT_FREE,
                    SLOT_RESERVED,
                    Ordering::AcqRel,
                    Ordering::Relaxed,
                )
                .is_ok()
            {
                let seq = self.ticket_seq.fetch_add(1, Ordering::Relaxed) + 1;
                let raw_ticket = (seq << 8) | (idx as u64);
                entry.ticket_id.store(raw_ticket, Ordering::Relaxed);
                entry.cell_addr.store(cell_addr, Ordering::Relaxed);
                entry.slot_kind.store(slot_tag, Ordering::Relaxed);
                self.active_reservations.fetch_add(1, Ordering::AcqRel);
                self.prepared_reserved.fetch_add(1, Ordering::Relaxed);
                return ConsPrepareDecision::Watched(ConsWriteRoute::Reserved(
                    ConsWriteTicket::from_raw(raw_ticket),
                ));
            }
        }
        self.prepared_overflow.fetch_add(1, Ordering::Relaxed);
        ConsPrepareDecision::Watched(ConsWriteRoute::Overflow)
    }

    pub(super) fn hook_premark(&self, cell_addr: usize, _slot: ConsSlot, ticket: ConsWriteTicket) {
        let idx = (ticket.into_raw() & 0xff) as usize;
        if idx < RESERVATION_RING_CAP {
            let entry = &self.slots[idx];
            debug_assert_eq!(entry.ticket_id.load(Ordering::Relaxed), ticket.into_raw());
            entry.state.store(SLOT_PREMARKED, Ordering::Release);
        }
        self.premark_cell_subscribers(cell_addr);
        self.premarked.fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn hook_publish(&self, _cell_addr: usize, _slot: ConsSlot, ticket: ConsWriteTicket) {
        let idx = (ticket.into_raw() & 0xff) as usize;
        if idx < RESERVATION_RING_CAP {
            let entry = &self.slots[idx];
            debug_assert_eq!(entry.ticket_id.load(Ordering::Relaxed), ticket.into_raw());
            entry.state.store(SLOT_READY, Ordering::Release);
            // Serial ITU-3: immediately recycle the completed slot after recording
            // publication so long serial runs never spuriously overflow the ring.
            entry.state.store(SLOT_FREE, Ordering::Release);
        }
        self.published.fetch_add(1, Ordering::Relaxed);
        self.active_reservations.fetch_sub(1, Ordering::Release);
    }

    pub(super) fn hook_cancel(&self, ticket: ConsWriteTicket) {
        let idx = (ticket.into_raw() & 0xff) as usize;
        if idx < RESERVATION_RING_CAP {
            let entry = &self.slots[idx];
            debug_assert_eq!(entry.ticket_id.load(Ordering::Relaxed), ticket.into_raw());
            entry.state.store(SLOT_CANCEL, Ordering::Release);
            entry.state.store(SLOT_FREE, Ordering::Release);
        }
        self.cancelled.fetch_add(1, Ordering::Relaxed);
        self.active_reservations.fetch_sub(1, Ordering::Release);
    }

    pub(super) fn hook_bump_overflow(&self, cell_addr: usize, _slot: ConsSlot) {
        // AM2 r6 N6: saturating CAS loop at `u64::MAX` (never wrapping `fetch_add`).
        let _ = self
            .overflow_gen
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |cur| {
                Some(cur.saturating_add(1))
            });
        self.active_overflow_writers.fetch_add(1, Ordering::AcqRel);
        self.premark_cell_subscribers(cell_addr);
        self.overflow_bumps.fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn hook_complete_overflow(&self, _cell_addr: usize, _slot: ConsSlot) {
        self.overflow_completions.fetch_add(1, Ordering::Relaxed);
        self.active_overflow_writers.fetch_sub(1, Ordering::Release);
    }
}

impl Drop for WorldItuWriteState {
    fn drop(&mut self) {
        self.cons_bloom.store(0, Ordering::Release);
        let active = self.active_snapshot.swap(ptr::null_mut(), Ordering::AcqRel);
        if !active.is_null() {
            // SAFETY: `active` came from `Box::into_raw` and `TaggedHeap` has
            // already dropped before `WorldItuWriteState`.
            unsafe { drop(Box::from_raw(active)) };
        }
        let reg = self
            .registry
            .get_mut()
            .unwrap_or_else(|poison| poison.into_inner());
        for stale in reg.retired_snapshots.drain(..) {
            unsafe { drop(Box::from_raw(stale)) };
        }
    }
}

unsafe extern "C" fn vtable_prepare(
    ctx: NonNull<()>,
    cell_addr: usize,
    slot: ConsSlot,
) -> ConsPrepareDecision {
    // SAFETY: `ctx` is the stable `Box<WorldItuWriteState>` owned by `World`
    // and outliving `World.tagged_heap`.
    let state = unsafe { ctx.cast::<WorldItuWriteState>().as_ref() };
    state.hook_prepare(cell_addr, slot)
}

unsafe extern "C" fn vtable_premark(
    ctx: NonNull<()>,
    cell_addr: usize,
    slot: ConsSlot,
    ticket: ConsWriteTicket,
) {
    let state = unsafe { ctx.cast::<WorldItuWriteState>().as_ref() };
    state.hook_premark(cell_addr, slot, ticket);
}

unsafe extern "C" fn vtable_publish(
    ctx: NonNull<()>,
    cell_addr: usize,
    slot: ConsSlot,
    ticket: ConsWriteTicket,
) {
    let state = unsafe { ctx.cast::<WorldItuWriteState>().as_ref() };
    state.hook_publish(cell_addr, slot, ticket);
}

unsafe extern "C" fn vtable_cancel(ctx: NonNull<()>, ticket: ConsWriteTicket) {
    let state = unsafe { ctx.cast::<WorldItuWriteState>().as_ref() };
    state.hook_cancel(ticket);
}

unsafe extern "C" fn vtable_bump_overflow(ctx: NonNull<()>, cell_addr: usize, slot: ConsSlot) {
    let state = unsafe { ctx.cast::<WorldItuWriteState>().as_ref() };
    state.hook_bump_overflow(cell_addr, slot);
}

unsafe extern "C" fn vtable_complete_overflow(ctx: NonNull<()>, cell_addr: usize, slot: ConsSlot) {
    let state = unsafe { ctx.cast::<WorldItuWriteState>().as_ref() };
    state.hook_complete_overflow(cell_addr, slot);
}

static WORLD_ITU_CONS_WRITE_VTABLE: ConsWriteSinkVtable = ConsWriteSinkVtable {
    prepare: vtable_prepare,
    premark: vtable_premark,
    publish: vtable_publish,
    cancel: vtable_cancel,
    bump_overflow: vtable_bump_overflow,
    complete_overflow: vtable_complete_overflow,
};
