//! Writer-serialized atomic seqlock for per-template `nmjit` loop dispatch.
//!
//! This single production module is compiled into `neovm-value` with `std::sync`
//! AND included directly into `crates/neovm-core/tests/nmjit-publication-loom`
//! with `loom::sync` so Loom verifies the exact production protocol rather than
//! a hand-copied model.

use super::sync::{AtomicU64, Mutex, Ordering};

/// Probe outcome of [`NmjitLoopSlot::probe`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NmjitLoopSlotProbe {
    /// Never classified yet (`meta == 0`).
    Unclassified,
    /// Permanently ineligible (`meta == 1`, absorbing).
    Ineligible,
    /// Published for a different or retired registry epoch, or a writer is
    /// currently updating the slot (`seq` odd). Caller takes the cold path.
    Stale,
    /// Lock-free hit for `expected_epoch`: raw non-zero pointer to the pinned
    /// `NmjitLoopDispatch` owned by the live registry matching `expected_epoch`.
    Compiled(u64),
}

/// Two-word writer-serialized seqlock (`+16 B` inside `RuntimeState`, shared
/// across `make-closure` instances of one template).
///
/// Layout of `meta`:
/// - `0` ([`Self::META_UNCLASSIFIED`]): unclassified.
/// - `1` ([`Self::META_INELIGIBLE`]): permanently ineligible (absorbing;
///   [`Self::publish_with_lock`] returns `false` and never overwrites it).
/// - Bit `0 == 1` (`seq >= 1`): writer holds the process-wide publish mutex
///   and is updating `slot`.
/// - Bit `0 == 0` (`epoch != 0`, `seq >= 1`): committed publication
///   `((epoch as u64) << 32) | (seq << 1)`.
#[derive(Debug)]
pub struct NmjitLoopSlot {
    slot: AtomicU64,
    meta: AtomicU64,
}

impl NmjitLoopSlot {
    pub const META_UNCLASSIFIED: u64 = 0;
    pub const META_INELIGIBLE: u64 = 1;
    const SEQ_MASK: u64 = 0xFFFF_FFFF;

    pub const fn from_raw(slot: AtomicU64, meta: AtomicU64) -> Self {
        Self { slot, meta }
    }

    #[allow(dead_code)] // Used when #[path]-included by crates/neovm-core/tests/nmjit-publication-loom.
    pub fn new() -> Self {
        Self {
            slot: AtomicU64::new(0),
            meta: AtomicU64::new(Self::META_UNCLASSIFIED),
        }
    }

    #[inline]
    pub fn pack_meta(epoch: u32, seq: u32, writing: bool) -> u64 {
        let low = ((u64::from(seq) << 1) | u64::from(writing)) & Self::SEQ_MASK;
        (u64::from(epoch) << 32) | low
    }

    /// Lock-free check for permanently ineligible templates (`meta == 1`),
    /// valid regardless of whether any era has published (`epoch == 0`).
    #[inline(always)]
    pub fn is_ineligible_relaxed(&self) -> bool {
        self.meta.load(Ordering::Relaxed) == Self::META_INELIGIBLE
    }

    /// Lock-free hot probe:
    /// - 1 `Acquire` load for permanently ineligible functions;
    /// - 3 `Acquire` loads (seqlock `meta1 -> slot -> meta2`) for compiled hits;
    /// - zero mutexes, zero atomic RMWs.
    #[inline]
    pub fn probe(&self, expected_epoch: u32) -> NmjitLoopSlotProbe {
        debug_assert!(expected_epoch != 0);
        let meta1 = self.meta.load(Ordering::Acquire);
        if meta1 == Self::META_INELIGIBLE {
            return NmjitLoopSlotProbe::Ineligible;
        }
        if meta1 == Self::META_UNCLASSIFIED {
            return NmjitLoopSlotProbe::Unclassified;
        }
        if (meta1 & 1) != 0 {
            return NmjitLoopSlotProbe::Stale;
        }
        if (meta1 >> 32) as u32 != expected_epoch {
            return NmjitLoopSlotProbe::Stale;
        }
        let ptr = self.slot.load(Ordering::Acquire);
        let meta2 = self.meta.load(Ordering::Acquire);
        if meta1 == meta2 && ptr >= 2 {
            NmjitLoopSlotProbe::Compiled(ptr)
        } else {
            NmjitLoopSlotProbe::Stale
        }
    }

    /// Permanently mark this template ineligible (absorbing).
    /// Transitions `Unclassified -> Ineligible` under `lock` and never clobbers
    /// an already-compiled entry.
    pub fn mark_ineligible_with_lock(&self, lock: &Mutex<()>) {
        if self.meta.load(Ordering::Acquire) == Self::META_INELIGIBLE {
            return;
        }
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        if self.meta.load(Ordering::Acquire) == Self::META_UNCLASSIFIED {
            self.slot.store(Self::META_INELIGIBLE, Ordering::Release);
            self.meta.store(Self::META_INELIGIBLE, Ordering::Release);
        }
    }

    /// Permanently mark a retired/chronically-deopting template ineligible
    /// (absorbing) from ANY state using the seqlock write protocol (`R6`).
    pub fn force_mark_ineligible_with_lock(&self, lock: &Mutex<()>) {
        if self.meta.load(Ordering::Acquire) == Self::META_INELIGIBLE {
            return;
        }
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let cur = self.meta.load(Ordering::Acquire);
        if cur == Self::META_INELIGIBLE {
            return;
        }
        let cur_seq = ((cur & Self::SEQ_MASK) >> 1) as u32;
        let next_seq = (cur_seq.wrapping_add(1) & 0x7FFF_FFFF).max(1);
        let cur_epoch = (cur >> 32) as u32;
        self.meta.store(
            Self::pack_meta(cur_epoch, next_seq, true),
            Ordering::Release,
        );
        self.slot.store(Self::META_INELIGIBLE, Ordering::Release);
        self.meta.store(Self::META_INELIGIBLE, Ordering::Release);
    }

    /// Publish `(ptr, epoch)` into this template's dispatch slot under `lock`.
    ///
    /// Returns `false` without mutating the slot if the template is already
    /// marked permanently ineligible or if `ptr < 2` / `epoch == 0`.
    pub fn publish_with_lock(&self, lock: &Mutex<()>, ptr: u64, epoch: u32) -> bool {
        self.publish_with_lock_if(lock, ptr, epoch, || true)
    }

    /// [`Self::publish_with_lock`], publishing only when `still_valid` holds
    /// under `lock`: a check that must not race the writers that invalidate
    /// this slot under the same lock (a `patched_prefix` widening, `R7`).
    pub fn publish_with_lock_if(
        &self,
        lock: &Mutex<()>,
        ptr: u64,
        epoch: u32,
        still_valid: impl FnOnce() -> bool,
    ) -> bool {
        if ptr < 2 || epoch == 0 {
            return false;
        }
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        if !still_valid() {
            return false;
        }
        let cur = self.meta.load(Ordering::Acquire);
        if cur == Self::META_INELIGIBLE {
            return false;
        }
        let cur_seq = ((cur & Self::SEQ_MASK) >> 1) as u32;
        let next_seq = (cur_seq.wrapping_add(1) & 0x7FFF_FFFF).max(1);
        // Step 1: announce in-progress write (odd bit = 1) BEFORE mutating slot.
        let writing_meta = Self::pack_meta(epoch, next_seq, true);
        self.meta.store(writing_meta, Ordering::Release);
        // Step 2: write payload pointer.
        self.slot.store(ptr, Ordering::Release);
        // Step 3: commit even sequence + epoch AFTER payload store.
        let committed_meta = Self::pack_meta(epoch, next_seq, false);
        self.meta.store(committed_meta, Ordering::Release);
        true
    }

    /// Clear a retired publication back to an empty (`epoch = 0`) state when
    /// `slot` still points at `expected_ptr` (e.g. on `fset`/`defalias` or LRU
    /// eviction). Keeps the monotonic sequence counter advancing (`epoch = 0,
    /// seq = next_seq`) instead of resetting to `0` so a reader paused across
    /// `retire` + same-epoch `publish` never sees an ABA `meta2 == meta1` match
    /// on the retired pointer. Never clears [`Self::META_INELIGIBLE`].
    pub fn clear_for_retire_with_lock(&self, lock: &Mutex<()>, expected_ptr: u64) -> bool {
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let cur = self.meta.load(Ordering::Acquire);
        if cur == Self::META_INELIGIBLE || cur == Self::META_UNCLASSIFIED {
            return false;
        }
        if self.slot.load(Ordering::Acquire) != expected_ptr {
            return false;
        }
        let cur_seq = ((cur & Self::SEQ_MASK) >> 1) as u32;
        let next_seq = (cur_seq.wrapping_add(1) & 0x7FFF_FFFF).max(1);
        let cur_epoch = (cur >> 32) as u32;
        self.meta.store(
            Self::pack_meta(cur_epoch, next_seq, true),
            Ordering::Release,
        );
        self.slot.store(0, Ordering::Release);
        // Commit `epoch = 0` with the advanced sequence number so every
        // `probe(expected_epoch != 0)` observes `Stale` and no future publish
        // can reuse the retired `meta` value.
        self.meta
            .store(Self::pack_meta(0, next_seq, false), Ordering::Release);
        true
    }

    /// Invalidate any published dispatch slot (e.g., when `note_patched_prefix`
    /// widens the per-closure constant prefix after an `nmjit` leaf was
    /// compiled under a narrower prefix). Never clears [`Self::META_INELIGIBLE`]
    /// so permanent negative caching stays absorbing (`S2`).
    pub fn invalidate_any_with_lock(&self, lock: &Mutex<()>) -> bool {
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let cur = self.meta.load(Ordering::Acquire);
        if cur == Self::META_UNCLASSIFIED || cur == Self::META_INELIGIBLE {
            return false;
        }
        let cur_seq = ((cur & Self::SEQ_MASK) >> 1) as u32;
        let next_seq = (cur_seq.wrapping_add(1) & 0x7FFF_FFFF).max(1);
        let cur_epoch = (cur >> 32) as u32;
        self.meta.store(
            Self::pack_meta(cur_epoch, next_seq, true),
            Ordering::Release,
        );
        self.slot.store(0, Ordering::Release);
        self.meta
            .store(Self::pack_meta(0, next_seq, false), Ordering::Release);
        true
    }
}
