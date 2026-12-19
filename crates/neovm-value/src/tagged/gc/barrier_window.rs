//! The write barrier's owner window: the one address range whose owners must
//! leave the inline barrier for its out-of-line part.
//!
//! Every state that makes `record_heap_write` do something is folded into a
//! single `(lo, len)` range over owner addresses:
//!
//! - **ALL** while a concurrent mark runs (the SATB log) or owner tracking is
//!   on (the dirty-owner tables): every heap write is recorded. Also ALL for
//!   the whole life of a heap under the census's remembered-set probe
//!   (`census.rs`), which must see every store.
//! - **The dump span** when only the dump partition is active (the steady
//!   state of a session with a loaded pdump): a write by a mapped owner may
//!   add it to the remembered set.
//! - **EMPTY** otherwise.
//!
//! An owner at address `a` needs the out-of-line barrier iff
//! `a.wrapping_sub(lo) < len`, or it is a non-cons owner that is tenured and
//! not yet remembered (see `barrier_gate`). With generations disabled,
//! a cons outside the window is stored inline. Rust cons stores use a
//! separate protocol mirror, equal to this window with generations disabled
//! and ALL otherwise. Immediate slot stores use the ordinary window instead;
//! other slot stores check block ownership and the age byte inline before
//! marking an old owner's card. Bulk writes retain the outlined filter.
//! GEN1 compiled stores keep the ordinary window and test the age byte
//! inline. GEN0 observed mode widens only the compiled window with the
//! mutator's collection-read envelope; exact object marks filter those hits.
//!
//! The window is PROTOCOL STATE, like `TAGGED_HEAP_CONCURRENT_ACTIVE`: it is
//! recomputed and republished by [`TaggedHeap::publish_barrier_window`] at
//! every writer of one of its inputs (`set_write_tracking_mode`,
//! `extend_dump_span`, `launch_concurrent_mark`, `join_concurrent_mark`), and
//! re-derived whenever a heap is (re)installed on a thread
//! (`set_tagged_heap`). There is no drop guard, for the reason the
//! concurrent flag has none: its true-window spans many mutator frames.

use super::*;

/// Unaligned native-endian protocol words in the heap's trailing byte Cells.
/// No pre-existing JitHeapState field or baked offset is extended here.
#[cfg_attr(not(feature = "jit"), allow(dead_code))]
#[doc(hidden)]
pub const HEAP_JIT_EXCLUSION_LO: usize =
    std::mem::offset_of!(TaggedHeap, compiled_observation_exclusion_00);
#[cfg_attr(not(feature = "jit"), allow(dead_code))]
#[doc(hidden)]
pub const HEAP_JIT_EXCLUSION_LEN: usize = HEAP_JIT_EXCLUSION_LO + size_of::<usize>();
#[cfg_attr(not(feature = "jit"), allow(dead_code))]
#[doc(hidden)]
pub const HEAP_JIT_SINGLE_CONS: usize = HEAP_JIT_EXCLUSION_LO + 2 * size_of::<usize>();
#[cfg_attr(not(feature = "jit"), allow(dead_code))]
#[doc(hidden)]
pub const HEAP_JIT_SLOT_BARRIER_LO: usize = HEAP_JIT_EXCLUSION_LO + 3 * size_of::<usize>();
#[cfg_attr(not(feature = "jit"), allow(dead_code))]
#[doc(hidden)]
pub const HEAP_JIT_SLOT_BARRIER_LEN: usize = HEAP_JIT_EXCLUSION_LO + 4 * size_of::<usize>();

// Each byte is independently within its own UnsafeCell. The executing mutator
// sets them individually; native word loads use the whole heap's provenance.
// Neither publisher nor generated code can observe a partial update because
// there is no concurrent mutator, callback or safepoint during publication.
const _: () = {
    assert!(size_of::<Cell<u8>>() == 1);
    assert!(std::mem::align_of::<Cell<u8>>() == 1);
    assert!(5 * size_of::<usize>() <= 40);
    let offsets = [
        std::mem::offset_of!(TaggedHeap, compiled_observation_exclusion_00),
        std::mem::offset_of!(TaggedHeap, compiled_observation_exclusion_01),
        std::mem::offset_of!(TaggedHeap, compiled_observation_exclusion_02),
        std::mem::offset_of!(TaggedHeap, compiled_observation_exclusion_03),
        std::mem::offset_of!(TaggedHeap, compiled_observation_exclusion_04),
        std::mem::offset_of!(TaggedHeap, compiled_observation_exclusion_05),
        std::mem::offset_of!(TaggedHeap, compiled_observation_exclusion_06),
        std::mem::offset_of!(TaggedHeap, compiled_observation_exclusion_07),
        std::mem::offset_of!(TaggedHeap, compiled_observation_exclusion_08),
        std::mem::offset_of!(TaggedHeap, compiled_observation_exclusion_09),
        std::mem::offset_of!(TaggedHeap, compiled_observation_exclusion_10),
        std::mem::offset_of!(TaggedHeap, compiled_observation_exclusion_11),
        std::mem::offset_of!(TaggedHeap, compiled_observation_exclusion_12),
        std::mem::offset_of!(TaggedHeap, compiled_observation_exclusion_13),
        std::mem::offset_of!(TaggedHeap, compiled_observation_exclusion_14),
        std::mem::offset_of!(TaggedHeap, compiled_observation_exclusion_15),
        std::mem::offset_of!(TaggedHeap, compiled_observation_exclusion_16),
        std::mem::offset_of!(TaggedHeap, compiled_observation_exclusion_17),
        std::mem::offset_of!(TaggedHeap, compiled_observation_exclusion_18),
        std::mem::offset_of!(TaggedHeap, compiled_observation_exclusion_19),
        std::mem::offset_of!(TaggedHeap, compiled_observation_exclusion_20),
        std::mem::offset_of!(TaggedHeap, compiled_observation_exclusion_21),
        std::mem::offset_of!(TaggedHeap, compiled_observation_exclusion_22),
        std::mem::offset_of!(TaggedHeap, compiled_observation_exclusion_23),
        std::mem::offset_of!(TaggedHeap, compiled_observation_exclusion_24),
        std::mem::offset_of!(TaggedHeap, compiled_observation_exclusion_25),
        std::mem::offset_of!(TaggedHeap, compiled_observation_exclusion_26),
        std::mem::offset_of!(TaggedHeap, compiled_observation_exclusion_27),
        std::mem::offset_of!(TaggedHeap, compiled_observation_exclusion_28),
        std::mem::offset_of!(TaggedHeap, compiled_observation_exclusion_29),
        std::mem::offset_of!(TaggedHeap, compiled_observation_exclusion_30),
        std::mem::offset_of!(TaggedHeap, compiled_observation_exclusion_31),
        std::mem::offset_of!(TaggedHeap, compiled_observation_exclusion_32),
        std::mem::offset_of!(TaggedHeap, compiled_observation_exclusion_33),
        std::mem::offset_of!(TaggedHeap, compiled_observation_exclusion_34),
        std::mem::offset_of!(TaggedHeap, compiled_observation_exclusion_35),
        std::mem::offset_of!(TaggedHeap, compiled_observation_exclusion_36),
        std::mem::offset_of!(TaggedHeap, compiled_observation_exclusion_37),
        std::mem::offset_of!(TaggedHeap, compiled_observation_exclusion_38),
        std::mem::offset_of!(TaggedHeap, compiled_observation_exclusion_39),
    ];
    let mut byte = 0;
    while byte < offsets.len() {
        assert!(offsets[byte] == HEAP_JIT_EXCLUSION_LO + byte);
        byte += 1;
    }
    assert!(
        HEAP_JIT_EXCLUSION_LO
            == std::mem::offset_of!(TaggedHeap, vec_scan) + size_of::<knobs::VecScanMode>()
    );
};

/// An owner-address range tested with one wrapping subtraction and unsigned
/// compare. A compiled observation range may wrap, excluding one empty gap.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[doc(hidden)]
pub struct BarrierWindow {
    lo: usize,
    len: usize,
}

/// Prepared protocol geometry from the executing mutator's existing journal.
/// The optional linear gap contains no locally observed owner and no mapped
/// owner. Its complement may refine the unchanged native wrapping window
/// predicate only when it retains the hull's existing exterior rejection.
/// Contexts and certificates remain mutator-local; shared marks are atomic,
/// while only the installed mutator publishes its JitHeapState Cells.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)]
pub struct CompiledObservationGate {
    pub(crate) observed: [BarrierWindow; 2],
    pub(crate) excluded: Option<BarrierWindow>,
    pub(crate) single_cons: usize,
    pub(crate) slots: [BarrierWindow; 2],
}

impl CompiledObservationGate {
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) const NONE: Self = Self {
        observed: [BarrierWindow::NONE; 2],
        excluded: None,
        single_cons: 0,
        slots: [BarrierWindow::NONE; 2],
    };

    /// VIS row: copied exclusion window for the moved observed-gap tests.
    /// `BarrierWindow` is plain `Copy` data; the field itself stays private.
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn excluded_for_test(&self) -> Option<BarrierWindow> {
        self.excluded
    }

    /// VIS row: copied observed-window pair (plain `Copy` data).
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn observed_for_test(&self) -> [BarrierWindow; 2] {
        self.observed
    }

    /// VIS row: copied exact single-cons exemption address.
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn single_cons_for_test(&self) -> usize {
        self.single_cons
    }

    /// VIS row: copied slot-geometry pair (plain `Copy` data).
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn slots_for_test(&self) -> [BarrierWindow; 2] {
        self.slots
    }
}

impl BarrierWindow {
    /// No owner is covered.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) const NONE: Self = Self { lo: 0, len: 0 };
    /// Every owner is covered (heap addresses are 8-aligned, so the one
    /// address `usize::MAX` this leaves out is never an owner).
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) const ALL: Self = Self {
        lo: 0,
        len: usize::MAX,
    };

    /// The window over `[lo, hi)`; empty when `hi <= lo`.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn span(lo: usize, hi: usize) -> Self {
        if hi <= lo {
            Self::NONE
        } else {
            Self { lo, len: hi - lo }
        }
    }

    /// Preserve the raw native predicate, including a wraparound range.
    pub(crate) const fn from_lo_len(lo: usize, len: usize) -> Self {
        Self { lo, len }
    }

    /// Whether an owner at `addr` must take the out-of-line barrier.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    #[inline(always)]
    pub(crate) fn covers(self, addr: usize) -> bool {
        addr.wrapping_sub(self.lo) < self.len
    }

    /// Whether every address in `other` is already covered by this arc.
    /// Checking lengths first keeps the subtraction below non-wrapping;
    /// the relative start still uses the native wrapping-address geometry.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn contains_window(self, other: Self) -> bool {
        other.len == 0
            || (other.len <= self.len && other.lo.wrapping_sub(self.lo) <= self.len - other.len)
    }

    /// The window's first address (what compiled code subtracts).
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    #[inline(always)]
    pub(crate) const fn lo(&self) -> usize {
        self.lo
    }

    /// The window's length in bytes (what compiled code compares against).
    #[inline(always)]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn len(self) -> usize {
        self.len
    }

    /// Return a window covering every address in `self` AND every address in a
    /// non-wrapping linear span `linear` (`linear.lo + linear.len` does not
    /// overflow).
    pub(crate) fn union_with_linear(self, linear: Self) -> Self {
        if linear.len == 0 || self == Self::ALL || self.contains_window(linear) {
            return self;
        }
        if self.len == 0 || linear.contains_window(self) {
            return linear;
        }
        let Some(linear_hi) = linear.lo.checked_add(linear.len) else {
            return Self::ALL;
        };
        if let Some(self_hi) = self.lo.checked_add(self.len) {
            Self::span(self.lo.min(linear.lo), self_hi.max(linear_hi))
        } else {
            // `self` wraps around 0, excluding the single linear gap
            // `[gap_lo, gap_hi)` where `gap_lo = self.lo.wrapping_add(self.len)`
            // and `gap_hi = self.lo`. Split that gap around `linear` and keep
            // the larger remaining uncovered sub-gap.
            let gap_lo = self.lo.wrapping_add(self.len);
            let gap_hi = self.lo;
            let left_len = linear.lo.saturating_sub(gap_lo);
            let right_len = gap_hi.saturating_sub(linear_hi);
            if left_len == 0 && right_len == 0 {
                Self::ALL
            } else if left_len >= right_len {
                // Remaining empty gap is `[gap_lo, linear.lo)`.
                Self::from_lo_len(linear.lo, gap_lo.wrapping_sub(linear.lo))
            } else {
                // Remaining empty gap is `[linear_hi, gap_hi)`.
                Self::from_lo_len(gap_hi, linear_hi.wrapping_sub(gap_hi))
            }
        }
    }
}

/// Which native store barrier domain is being computed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BarrierWindowDomain {
    /// Cons `setcar`/`setcdr` stores (must also cover exposed text-property
    /// interval plist conses so JIT stores cannot bypass mutation tracking).
    Cons,
    /// Vector/Record `aset` slot stores.
    Slots,
}

impl TaggedHeap {
    /// Collection history is independent of GC barrier eligibility. A native
    /// generational store outside the owner window calls this before writing,
    /// including immediate values and owners already logged for a minor.
    /// Like the interpreter's setter, it journals and observes the projected
    /// owner. This touches only the mutator's Rust bookkeeping: no Lisp
    /// allocation, callback, collection or safe point can run here.
    ///
    /// # Safety
    /// `bits` is a live `Value` word owned by the calling mutator. Rebuilding a
    /// value from any other word and reading its header is undefined behavior.
    #[cfg(feature = "jit")]
    #[doc(hidden)]
    pub unsafe extern "C" fn record_compiled_collection_write(bits: usize) {
        use super::super::collection_reads::{WriteProjection, record_projected_write};
        let owner = unsafe {
            /* SAFETY: value-internal construction from a real Value */
            TaggedValue::from_bits(bits)
        };
        let projection = if owner.is_cons() {
            WriteProjection::Cons
        } else {
            debug_assert!(owner.is_veclike());
            WriteProjection::VecLike
        };
        let projected = record_projected_write(owner, projection);
        debug_assert!(projected);
    }

    /// The window this heap's current state implies (see the module doc).
    pub(crate) fn barrier_window(&self) -> BarrierWindow {
        if self.concurrent_mark_running()
            || self.write_tracking_mode != WriteTrackingMode::Disabled
            || self.census.as_deref().is_some_and(GenCensus::remset_probe)
        {
            BarrierWindow::ALL
        } else if self.partition_dump {
            // `extend_dump_span` sets the partition only with a non-empty
            // span, so `lo < hi` here.
            debug_assert!(self.dump_addr_lo < self.dump_addr_hi);
            BarrierWindow::span(self.dump_addr_lo, self.dump_addr_hi)
        } else {
            BarrierWindow::NONE
        }
    }

    /// The actual dump span, even while ordinary GC tracking requires ALL.
    /// Observation classification must not use an old TLS protocol mirror.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn collection_dump_window(&self) -> BarrierWindow {
        if self.partition_dump {
            BarrierWindow::span(self.dump_addr_lo, self.dump_addr_hi)
        } else {
            BarrierWindow::NONE
        }
    }

    /// Derive the Rust cons protocol mirror once per publication. This carries
    /// no mutator log or cache; future parallel mutators need the same window
    /// publication handshake as the existing ordinary mirror.
    pub(super) fn cons_barrier_window(&self, _ordinary: BarrierWindow) -> BarrierWindow {
        BarrierWindow::ALL
    }

    /// Raw-place equivalent of [`Self::barrier_window`] for TLS callers that
    /// must not create `&TaggedHeap` over sibling fields (value-gc C4).
    ///
    /// # Safety
    /// `heap` must point to a live `TaggedHeap` installed on the calling
    /// mutator thread.
    unsafe fn barrier_window_from_raw(heap: *const Self) -> BarrierWindow {
        const _: () = assert!(
            size_of::<Option<Box<GenCensus>>>() == size_of::<*const GenCensus>(),
            "Option<Box<GenCensus>> uses the null-pointer niche layout"
        );
        // SAFETY: caller upholds that `heap` is live on this mutator thread;
        // each read projects only the single barrier-input field via `addr_of!`.
        unsafe {
            let concurrent_running = ConcurrentMarkFlag::is_running_from_raw(std::ptr::addr_of!(
                (*heap).concurrent_mark_running
            ));
            let write_tracking = std::ptr::read(std::ptr::addr_of!((*heap).write_tracking_mode));
            let census_raw =
                std::ptr::read(std::ptr::addr_of!((*heap).census).cast::<*const GenCensus>());
            let remset_probe =
                !census_raw.is_null() && GenCensus::remset_probe_from_raw(census_raw);
            if concurrent_running || write_tracking != WriteTrackingMode::Disabled || remset_probe {
                BarrierWindow::ALL
            } else {
                Self::collection_dump_window_from_raw(heap)
            }
        }
    }

    /// Raw-place equivalent of [`Self::collection_dump_window`] for TLS
    /// callers that must not materialize `&TaggedHeap` (value-gc C4).
    ///
    /// # Safety
    /// `heap` must point to a live `TaggedHeap` installed on the calling
    /// mutator thread.
    unsafe fn collection_dump_window_from_raw(heap: *const Self) -> BarrierWindow {
        // SAFETY: caller upholds that `heap` is live on this mutator thread;
        // raw field projections avoid retagging unrelated heap fields.
        unsafe {
            if std::ptr::read(std::ptr::addr_of!((*heap).partition_dump)) {
                let lo = std::ptr::read(std::ptr::addr_of!((*heap).dump_addr_lo));
                let hi = std::ptr::read(std::ptr::addr_of!((*heap).dump_addr_hi));
                BarrierWindow::span(lo, hi)
            } else {
                BarrierWindow::NONE
            }
        }
    }

    /// Raw-place equivalent of [`Self::set_compiled_barrier_window`] for TLS
    /// callers that must not materialize `&TaggedHeap` (value-gc C4).
    ///
    /// # Safety
    /// `heap` must point to a live `TaggedHeap` installed on the calling
    /// mutator thread, with no concurrent reader or writer of its compiled
    /// barrier-window `Cell`s.
    unsafe fn set_compiled_barrier_window_from_raw(
        heap: *const Self,
        ordinary: BarrierWindow,
        gate: CompiledObservationGate,
    ) {
        // SAFETY: caller upholds that `heap` is live on this mutator thread;
        // writing the individual `Cell` fields via `addr_of!` never retags
        // sibling `TaggedHeap` fields.
        unsafe {
            let gap = BarrierWindow::NONE;
            let single: usize = 0;
            let slot_window = Self::compiled_barrier_window_for(
                ordinary,
                CompiledObservationGate {
                    observed: gate.slots,
                    ..CompiledObservationGate::NONE
                },
                false,
                BarrierWindowDomain::Slots,
            );
            let mut bytes = [0; 40];
            bytes[..size_of::<usize>()].copy_from_slice(&gap.lo.to_ne_bytes());
            bytes[size_of::<usize>()..2 * size_of::<usize>()]
                .copy_from_slice(&gap.len.to_ne_bytes());
            bytes[2 * size_of::<usize>()..3 * size_of::<usize>()]
                .copy_from_slice(&single.to_ne_bytes());
            bytes[3 * size_of::<usize>()..4 * size_of::<usize>()]
                .copy_from_slice(&slot_window.lo.to_ne_bytes());
            bytes[4 * size_of::<usize>()..5 * size_of::<usize>()]
                .copy_from_slice(&slot_window.len.to_ne_bytes());
            (*std::ptr::addr_of!((*heap).compiled_observation_exclusion_00)).set(bytes[0]);
            (*std::ptr::addr_of!((*heap).compiled_observation_exclusion_01)).set(bytes[1]);
            (*std::ptr::addr_of!((*heap).compiled_observation_exclusion_02)).set(bytes[2]);
            (*std::ptr::addr_of!((*heap).compiled_observation_exclusion_03)).set(bytes[3]);
            (*std::ptr::addr_of!((*heap).compiled_observation_exclusion_04)).set(bytes[4]);
            (*std::ptr::addr_of!((*heap).compiled_observation_exclusion_05)).set(bytes[5]);
            (*std::ptr::addr_of!((*heap).compiled_observation_exclusion_06)).set(bytes[6]);
            (*std::ptr::addr_of!((*heap).compiled_observation_exclusion_07)).set(bytes[7]);
            (*std::ptr::addr_of!((*heap).compiled_observation_exclusion_08)).set(bytes[8]);
            (*std::ptr::addr_of!((*heap).compiled_observation_exclusion_09)).set(bytes[9]);
            (*std::ptr::addr_of!((*heap).compiled_observation_exclusion_10)).set(bytes[10]);
            (*std::ptr::addr_of!((*heap).compiled_observation_exclusion_11)).set(bytes[11]);
            (*std::ptr::addr_of!((*heap).compiled_observation_exclusion_12)).set(bytes[12]);
            (*std::ptr::addr_of!((*heap).compiled_observation_exclusion_13)).set(bytes[13]);
            (*std::ptr::addr_of!((*heap).compiled_observation_exclusion_14)).set(bytes[14]);
            (*std::ptr::addr_of!((*heap).compiled_observation_exclusion_15)).set(bytes[15]);
            (*std::ptr::addr_of!((*heap).compiled_observation_exclusion_16)).set(bytes[16]);
            (*std::ptr::addr_of!((*heap).compiled_observation_exclusion_17)).set(bytes[17]);
            (*std::ptr::addr_of!((*heap).compiled_observation_exclusion_18)).set(bytes[18]);
            (*std::ptr::addr_of!((*heap).compiled_observation_exclusion_19)).set(bytes[19]);
            (*std::ptr::addr_of!((*heap).compiled_observation_exclusion_20)).set(bytes[20]);
            (*std::ptr::addr_of!((*heap).compiled_observation_exclusion_21)).set(bytes[21]);
            (*std::ptr::addr_of!((*heap).compiled_observation_exclusion_22)).set(bytes[22]);
            (*std::ptr::addr_of!((*heap).compiled_observation_exclusion_23)).set(bytes[23]);
            (*std::ptr::addr_of!((*heap).compiled_observation_exclusion_24)).set(bytes[24]);
            (*std::ptr::addr_of!((*heap).compiled_observation_exclusion_25)).set(bytes[25]);
            (*std::ptr::addr_of!((*heap).compiled_observation_exclusion_26)).set(bytes[26]);
            (*std::ptr::addr_of!((*heap).compiled_observation_exclusion_27)).set(bytes[27]);
            (*std::ptr::addr_of!((*heap).compiled_observation_exclusion_28)).set(bytes[28]);
            (*std::ptr::addr_of!((*heap).compiled_observation_exclusion_29)).set(bytes[29]);
            (*std::ptr::addr_of!((*heap).compiled_observation_exclusion_30)).set(bytes[30]);
            (*std::ptr::addr_of!((*heap).compiled_observation_exclusion_31)).set(bytes[31]);
            (*std::ptr::addr_of!((*heap).compiled_observation_exclusion_32)).set(bytes[32]);
            (*std::ptr::addr_of!((*heap).compiled_observation_exclusion_33)).set(bytes[33]);
            (*std::ptr::addr_of!((*heap).compiled_observation_exclusion_34)).set(bytes[34]);
            (*std::ptr::addr_of!((*heap).compiled_observation_exclusion_35)).set(bytes[35]);
            (*std::ptr::addr_of!((*heap).compiled_observation_exclusion_36)).set(bytes[36]);
            (*std::ptr::addr_of!((*heap).compiled_observation_exclusion_37)).set(bytes[37]);
            (*std::ptr::addr_of!((*heap).compiled_observation_exclusion_38)).set(bytes[38]);
            (*std::ptr::addr_of!((*heap).compiled_observation_exclusion_39)).set(bytes[39]);
            let itu_engaged = Self::itu_cons_engaged_from_raw(heap);
            jit_state::JitHeapState::set_barrier_window_raw(
                std::ptr::addr_of!((*heap).jit),
                Self::compiled_barrier_window_for(
                    ordinary,
                    gate,
                    itu_engaged,
                    BarrierWindowDomain::Cons,
                ),
            );
        }
    }

    /// Native GEN0 and GEN1 stores share the existing window test with
    /// certificate owners. The enclosing span is only a coarse rejection
    /// filter: its outlined setter checks the exact sticky mark before
    /// journaling. GEN1 keeps its remembered-set test after this window.
    pub(super) fn compiled_barrier_window(
        &self,
        ordinary: BarrierWindow,
        gate: CompiledObservationGate,
    ) -> BarrierWindow {
        Self::compiled_barrier_window_for(
            ordinary,
            gate,
            self.is_itu_cons_engaged(),
            BarrierWindowDomain::Cons,
        )
    }

    fn compiled_barrier_window_for(
        ordinary: BarrierWindow,
        gate: CompiledObservationGate,
        itu_engaged: bool,
        domain: BarrierWindowDomain,
    ) -> BarrierWindow {
        if itu_engaged {
            return BarrierWindow::ALL;
        }
        let exposed_plist = match domain {
            BarrierWindowDomain::Cons => super::collection_observed::exposed_plist_barrier_window(),
            BarrierWindowDomain::Slots => BarrierWindow::NONE,
        };
        let [below, above] = gate.observed;
        if below.len == 0 && above.len == 0 {
            return ordinary.union_with_linear(exposed_plist);
        }
        if ordinary == BarrierWindow::ALL {
            return ordinary;
        }
        let hull = if ordinary.len == 0 {
            debug_assert_eq!(above.len, 0, "no dump uses one full observation hull");
            below
        } else {
            let dump_hi = ordinary.lo + ordinary.len;
            if below.len == 0 {
                BarrierWindow::span(ordinary.lo, dump_hi.max(above.lo + above.len))
            } else {
                let below_hi = below.lo + below.len;
                debug_assert!(below_hi <= ordinary.lo);
                if above.len == 0 {
                    // Retain the dump and lower heap observations, but exclude
                    // the growth gap above the last observed heap owner.
                    if below_hi == ordinary.lo {
                        BarrierWindow::span(below.lo, dump_hi)
                    } else {
                        BarrierWindow::from_lo_len(ordinary.lo, below_hi.wrapping_sub(ordinary.lo))
                    }
                } else {
                    debug_assert!(dump_hi <= above.lo);
                    // Both sides contain required owners. Exclude the larger
                    // empty inter-region gap, preserving the growth rejection.
                    let lower_gap = ordinary.lo - below_hi;
                    let upper_gap = above.lo - dump_hi;
                    if lower_gap == 0 && upper_gap == 0 {
                        BarrierWindow::span(below.lo, above.lo + above.len)
                    } else if lower_gap >= upper_gap {
                        BarrierWindow::from_lo_len(ordinary.lo, below_hi.wrapping_sub(ordinary.lo))
                    } else {
                        BarrierWindow::from_lo_len(above.lo, dump_hi.wrapping_sub(above.lo))
                    }
                }
            }
        };
        let hull = if let Some(gap) = gate.excluded {
            debug_assert_ne!(gap.len, 0);
            debug_assert!(ordinary.len == 0 || !gap.covers(ordinary.lo));
            let hi = gap.lo.wrapping_add(gap.len);
            let refined = BarrierWindow::from_lo_len(hi, gap.lo.wrapping_sub(hi));
            // A learned interior hole cannot replace the hull's exterior
            // rejection: its complement would newly admit growth owners of
            // every collection kind. Refine only by extending that existing
            // exclusion, so every previously inline owner remains inline.
            if hull.contains_window(refined) {
                refined
            } else {
                hull
            }
        } else {
            hull
        };
        hull.union_with_linear(exposed_plist)
    }

    /// Publish native predicates under the installed mutator's exclusive
    /// scope. Native execution cannot interleave these stores: there is no
    /// callback or safepoint, and the GC worker never reads this protocol.
    /// Both negative proofs remove owners from the hull, preserving all its
    /// existing rejections. ALL and GEN1 disable them. The slot window uses
    /// only the Vector/Record projections whose native stores depend on it.
    pub(super) fn set_compiled_barrier_window(
        &self,
        ordinary: BarrierWindow,
        gate: CompiledObservationGate,
    ) {
        let gap = BarrierWindow::NONE;
        let single: usize = 0;
        let slot_window = Self::compiled_barrier_window_for(
            ordinary,
            CompiledObservationGate {
                observed: gate.slots,
                ..CompiledObservationGate::NONE
            },
            false,
            BarrierWindowDomain::Slots,
        );
        let mut bytes = [0; 40];
        bytes[..size_of::<usize>()].copy_from_slice(&gap.lo.to_ne_bytes());
        bytes[size_of::<usize>()..2 * size_of::<usize>()].copy_from_slice(&gap.len.to_ne_bytes());
        bytes[2 * size_of::<usize>()..3 * size_of::<usize>()]
            .copy_from_slice(&single.to_ne_bytes());
        bytes[3 * size_of::<usize>()..4 * size_of::<usize>()]
            .copy_from_slice(&slot_window.lo.to_ne_bytes());
        bytes[4 * size_of::<usize>()..5 * size_of::<usize>()]
            .copy_from_slice(&slot_window.len.to_ne_bytes());
        // Safe writes stay within each Cell; no field-derived pointer is used
        // to write across another field's bounds. LLVM may combine adjacent
        // byte stores, but contiguity and mutator exclusion do not rely on it.
        self.compiled_observation_exclusion_00.set(bytes[0]);
        self.compiled_observation_exclusion_01.set(bytes[1]);
        self.compiled_observation_exclusion_02.set(bytes[2]);
        self.compiled_observation_exclusion_03.set(bytes[3]);
        self.compiled_observation_exclusion_04.set(bytes[4]);
        self.compiled_observation_exclusion_05.set(bytes[5]);
        self.compiled_observation_exclusion_06.set(bytes[6]);
        self.compiled_observation_exclusion_07.set(bytes[7]);
        self.compiled_observation_exclusion_08.set(bytes[8]);
        self.compiled_observation_exclusion_09.set(bytes[9]);
        self.compiled_observation_exclusion_10.set(bytes[10]);
        self.compiled_observation_exclusion_11.set(bytes[11]);
        self.compiled_observation_exclusion_12.set(bytes[12]);
        self.compiled_observation_exclusion_13.set(bytes[13]);
        self.compiled_observation_exclusion_14.set(bytes[14]);
        self.compiled_observation_exclusion_15.set(bytes[15]);
        self.compiled_observation_exclusion_16.set(bytes[16]);
        self.compiled_observation_exclusion_17.set(bytes[17]);
        self.compiled_observation_exclusion_18.set(bytes[18]);
        self.compiled_observation_exclusion_19.set(bytes[19]);
        self.compiled_observation_exclusion_20.set(bytes[20]);
        self.compiled_observation_exclusion_21.set(bytes[21]);
        self.compiled_observation_exclusion_22.set(bytes[22]);
        self.compiled_observation_exclusion_23.set(bytes[23]);
        self.compiled_observation_exclusion_24.set(bytes[24]);
        self.compiled_observation_exclusion_25.set(bytes[25]);
        self.compiled_observation_exclusion_26.set(bytes[26]);
        self.compiled_observation_exclusion_27.set(bytes[27]);
        self.compiled_observation_exclusion_28.set(bytes[28]);
        self.compiled_observation_exclusion_29.set(bytes[29]);
        self.compiled_observation_exclusion_30.set(bytes[30]);
        self.compiled_observation_exclusion_31.set(bytes[31]);
        self.compiled_observation_exclusion_32.set(bytes[32]);
        self.compiled_observation_exclusion_33.set(bytes[33]);
        self.compiled_observation_exclusion_34.set(bytes[34]);
        self.compiled_observation_exclusion_35.set(bytes[35]);
        self.compiled_observation_exclusion_36.set(bytes[36]);
        self.compiled_observation_exclusion_37.set(bytes[37]);
        self.compiled_observation_exclusion_38.set(bytes[38]);
        self.compiled_observation_exclusion_39.set(bytes[39]);
        self.jit
            .set_barrier_window(self.compiled_barrier_window(ordinary, gate));
    }

    /// THE publisher of the barrier window: recompute it from this heap's
    /// state and store it where the barriers read it — the thread-local
    /// mirror the Rust stores test and the heap field compiled code tests
    /// (`JitHeapState`). Called at every writer of an input.
    ///
    /// # Safety
    /// The caller must be this heap's executing mutator (its exclusive
    /// borrow), or a collector holding the world's stopped handshake. The
    /// publication writes the heap's protocol Cells and this thread's TLS
    /// mirrors, so a second running mutator or a compiled leaf observing the
    /// window mid-update would take barrier decisions against a window that
    /// does not match the heap state.
    pub(super) unsafe fn publish_barrier_window(&mut self) {
        let window = self.barrier_window();
        self._satb_layout_reserve
            .observations()
            .publish_dump_window(self.collection_dump_window());
        let observed = super::super::collection_reads::compiled_observation_gate_for_world(
            self._satb_layout_reserve.observations(),
            self.collection_dump_window(),
        );
        self.set_compiled_barrier_window(window, observed);
        TAGGED_HEAP_BARRIER_WINDOW.with(|w| w.set(window));
        TAGGED_HEAP_CONS_BARRIER_WINDOW.with(|w| w.set(self.cons_barrier_window(window)));
        // Same publication edge as the cold TLS mirrors. Only the executing
        // World or a collector holding its stopped handshake may write Cells.
        let owner = self._satb_layout_reserve.observations();
        let itu_engaged = self.is_itu_cons_engaged();
        if owner.is_detached() {
            // The detached home is outside this heap loan.
            let store = unsafe { owner.root().as_ref() };
            store.publish_windows(self.cons_barrier_window(window), window);
            store.publish_itu_engaged(itu_engaged);
        } else {
            // Read the initialized tail through this legitimate heap loan.
            let store = unsafe { self.store.assume_init_ref() };
            store.publish_windows(self.cons_barrier_window(window), window);
            store.publish_itu_engaged(itu_engaged);
        }
    }

    /// Test hook: republish the barrier window after a serial fixture mutates
    /// one of its inputs, exactly as the production writers do.
    ///
    /// # Safety
    /// The caller must be this heap's executing mutator (its exclusive
    /// borrow), or a collector holding the world's stopped handshake, and no
    /// other mutator or compiled leaf may run across the publication.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) unsafe fn publish_barrier_window_for_test(&mut self) {
        // SAFETY: the caller upholds the executing-mutator contract above.
        unsafe { self.publish_barrier_window() }
    }

    /// Test hook: arm or disarm the concurrent SATB barrier exactly as
    /// `launch_concurrent_mark` / `join_concurrent_mark` do, without a GC
    /// thread (so nothing drains `satb_shared`). Tests used to flip the heap
    /// flag and its thread-local mirror by hand, which would now leave the
    /// barrier window stale and test the old gate.
    ///
    /// # Safety
    /// No concurrent marker has been launched on this heap and none can run
    /// during the call (serial synthetic fixture only). `on = false` disables
    /// the SATB barrier, so a live marker would miss and free reachable
    /// objects.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) unsafe fn set_concurrent_active_for_test(&mut self, on: bool) {
        self.close_alloc_regions();
        // SAFETY: caller's contract excludes any live concurrent marker.
        unsafe { self.concurrent_mark_running.set(on) };
        TAGGED_HEAP_CONCURRENT_ACTIVE.with(|c| c.set(on));
        if tagged_heap_is_current(self) {
            TAGGED_HEAP_CONCURRENT_HASH_ACTIVE.with(|active| {
                active.set(
                    on && self.concurrent_claims() && self.concurrent_hash_snapshot().is_some(),
                );
            });
        }
        // SAFETY: serial synthetic fixture; the caller's contract above
        // excludes a concurrent marker, so this thread is the only publisher.
        unsafe { self.publish_barrier_window() };
    }
}

/// Publish the executing mutator's observation envelope before its revision
/// snapshot and object read. This has no allocation, callback or safe point,
/// and does not borrow collection history (its caller may already hold it).
/// Certificates and Context execution remain mutator-local: another Lisp
/// mutator needs shared revision/journal publication, not just this atomic mark.
pub(crate) fn publish_collection_observation_window(observed: CompiledObservationGate) {
    TAGGED_HEAP.with(|slot| {
        let heap = slot.get();
        if heap.is_null() {
            return;
        }
        // SAFETY: installation retains this heap; only its executing mutator
        // publishes JitHeapState/exclusion Cells, and raw field projections
        // avoid creating `&TaggedHeap` over unrelated fields.
        unsafe {
            let ordinary = TaggedHeap::barrier_window_from_raw(heap);
            TaggedHeap::set_compiled_barrier_window_from_raw(heap, ordinary, observed);
        }
    });
}

/// Republish the active mutator heap's JIT cons barrier window after the
/// exposed text-property plist address hull expands.
#[cold]
#[inline(never)]
pub(super) fn publish_exposed_plist_barrier_window() {
    let dump = current_collection_dump_window();
    let observed = super::super::collection_reads::compiled_observation_gate(dump);
    publish_collection_observation_window(observed);
}

/// Cold native refusal refinement. A certificate-free owner outside every
/// ordinary GC obligation can be stored inline after excluding its empty
/// local interval. This performs Rust bookkeeping only: no Lisp allocation,
/// callback, collection or safe point. Another mutator's shared mark alone
/// does not create a dependency in this mutator's private certificate journal.
///
/// # Safety
/// `owner_bits` is a live `Value` word owned by the calling mutator.
/// Rebuilding a value from any other word and reading its header is
/// undefined behavior.
#[cfg(feature = "jit")]
#[cold]
#[inline(never)]
#[doc(hidden)]
pub unsafe extern "C" fn neovm_jit_unobserved_collection_owner(owner_bits: i64) -> i8 {
    use super::super::collection_reads::{CompiledJournalMode, compiled_journal_mode};
    let bits = owner_bits as usize;
    let owner = unsafe {
        /* SAFETY: value-internal construction from a real Value */
        TaggedValue::from_bits(bits)
    };
    if !owner.is_cons() {
        return 0;
    }
    let address = bits & !super::super::value::TAG_MASK;
    // An ordinary obligation cannot be discharged by an observation proof.
    // This mirror is published at every protocol transition and heap install;
    // the installed mutator exclusively owns it, just as in the Rust cons
    // barrier. Returning zero grants no exemption: the caller still executes
    // its setter and SATB barrier. ALL is the common concurrent-mark refusal,
    // so reject it before reading policy or reconstructing the heap window.
    if TAGGED_HEAP_BARRIER_WINDOW.with(|window| window.get().covers(address)) {
        return 0;
    }
    if super::collection_observed::exposed_plist_barrier_window().covers(address) {
        return 0;
    }
    if compiled_journal_mode() != CompiledJournalMode::Observed {
        return 0;
    }
    let eligible = TAGGED_HEAP.with(|slot| {
        let heap = slot.get();
        if heap.is_null() {
            return false;
        }
        // SAFETY: this leaf executes under the installed Context's exclusive
        // mutator scope; raw field projections avoid creating `&TaggedHeap`.
        unsafe {
            // While ITU cons watching is engaged on this heap, every native
            // cons store must stay refused onto the slow shim so the World
            // ConsWriteSink observes every write; never refine or narrow the
            // compiled barrier window away from `BarrierWindow::ALL`.
            if TaggedHeap::itu_cons_engaged_from_raw(heap) {
                return false;
            }
            let ordinary = TaggedHeap::barrier_window_from_raw(heap);
            // GEN1 refines the same hull: its native gate keeps the remembered-set
            // test after the window, so an excluded gap admits no unbarriered store.
            if ordinary.covers(address) {
                return false;
            }
            let dump = TaggedHeap::collection_dump_window_from_raw(heap);
            original_hull_covers_refused_owner(dump, ordinary, address)
        }
    });
    i8::from(eligible && super::super::collection_reads::exclude_unobserved_compiled_cons(bits))
}

/// Keep geometry reconstruction out of the ordinary ALL refusal's frame.
/// The installed mutator retains this heap, and no callback or safepoint
/// separates the original eligibility check, this query and the store.
#[cfg(feature = "jit")]
#[cold]
#[inline(never)]
fn original_hull_covers_refused_owner(
    dump: BarrierWindow,
    ordinary: BarrierWindow,
    address: usize,
) -> bool {
    // A refused store already outside the original hull gains nothing
    // from refinement. Do not let that exterior gap occupy the single
    // useful interior slot. This is a cold native refusal; publication
    // contains no callback or safepoint before the subsequent store.
    let mut observed = super::super::collection_reads::compiled_observation_gate(dump);
    observed.excluded = None;
    TaggedHeap::compiled_barrier_window_for(ordinary, observed, false, BarrierWindowDomain::Cons)
        .covers(address)
}

/// Classify this mutator's observations against the currently installed
/// heap's real dump span. No journal borrow, callback or safe point occurs.
pub(crate) fn current_collection_dump_window() -> BarrierWindow {
    TAGGED_HEAP.with(|slot| {
        let heap = slot.get();
        if heap.is_null() {
            BarrierWindow::NONE
        } else {
            // SAFETY: exclusive Context installation retains this heap for
            // its executing mutator; raw field projections read only the dump
            // bounds without creating `&TaggedHeap`.
            unsafe { TaggedHeap::collection_dump_window_from_raw(heap) }
        }
    })
}

#[cfg(test)]
impl TaggedHeap {
    /// Read the current synthetic fixture's words without consuming them.
    pub(super) fn satb_words_for_test(&self) -> Vec<super::mark_word::MarkWord> {
        let mut words = self.satb_handoff.snapshot_words_for_test().unwrap();
        for mutator in self.mutator_satb_states() {
            words.extend_from_slice(mutator.satb.words_for_test());
        }
        words
    }
}

/// Copied remembered-set predicates. The sets stay private.
#[cfg(any(test, feature = "test-support"))]
impl TaggedHeap {
    /// The owner's remembered fact lives in the persistent set
    /// (`mapped_remembered`, or its GEN1 mutator staging `r_mapped_seen`).
    /// Only a mapped address or a permanent (image-resident) owner enters it.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn is_persistently_remembered_for_test(&self, owner: TaggedValue) -> bool {
        self.mapped_remembered.contains(&owner.bits())
            || self
                .mutators()
                .any(|mutator| mutator.r_mapped_seen.contains(&owner.bits()))
    }

    /// The owner was claimed into a mutator remembered log (`remset`, drained
    /// into `r_seed` at a collection boundary). Ordinary old owners are
    /// remembered only this way.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn is_claimed_remembered_for_test(&self, owner: TaggedValue) -> bool {
        self.generational
            .r_seed
            .iter()
            .any(|value| value.bits() == owner.bits())
            || self.mutators().any(|mutator| {
                mutator
                    .remset
                    .iter()
                    .any(|value| value.bits() == owner.bits())
            })
    }
}

/// Hooks needed by the relocated core observed-gap tests (A' VIS rows):
/// available in the test-support dependency build as well as unit tests.
#[cfg(any(test, feature = "test-support"))]
impl TaggedHeap {
    /// Synthetic no-worker fixtures only: publish the current owner's partial
    /// through the ordinary owner API, then consume the published handoff.
    /// This hook never bypasses the production stopped-world partial-drain key.
    ///
    /// # Safety
    /// No concurrent marker has been launched on this heap and none can run
    /// during the call; the published SATB handoff belongs to this serial
    /// synthetic fixture and is consumed exactly once.
    pub(crate) unsafe fn take_satb_shared_for_test(&mut self) -> Vec<TaggedValue> {
        let (mutator, handoff) = self.satb_parts();
        mutator.satb.publish_partial(handoff).unwrap();
        handoff
            .take_all()
            .unwrap()
            .into_iter()
            .flat_map(satb::SatbChunk::into_words)
            // SAFETY: caller contract guarantees no concurrent marker is
            // running and this thread owns the serial fixture heap.
            .map(|word| unsafe { word.value() })
            .collect()
    }

    /// Test hook: the window compiled code tests (`JitHeapState`).
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn jit_barrier_window_for_test(&self) -> BarrierWindow {
        self.jit.barrier_window()
    }
}

#[cfg(any(test, feature = "test-support"))]
impl TaggedHeap {
    /// Test hook: has the dump image been blackened by the first partition cycle?
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn dump_blackened_for_test(&self) -> bool {
        self.dump_blackened
    }

    /// Test hook: persistent dump remembered-set membership (the `mapped_remembered`
    /// plane only, without the GEN1 mutator staging set).
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn mapped_remembered_contains_for_test(&self, bits: usize) -> bool {
        self.mapped_remembered.contains(&bits)
    }

    /// Test hook: is the uninterned symbol id marked in this heap?
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn marked_symbols_contains_for_test(&self, id: crate::intern::SymId) -> bool {
        self.marked_symbols.contains(id)
    }

    /// Test hook: is this owner queued for remembered-child tracing?
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn is_remembered_for_test(&self, owner: TaggedValue) -> bool {
        self.mapped_remembered.contains(&owner.bits())
            || self
                .generational
                .r_seed
                .iter()
                .any(|value| value.bits() == owner.bits())
            || self.mutators().any(|mutator| {
                mutator
                    .remset
                    .iter()
                    .any(|value| value.bits() == owner.bits())
                    || mutator.r_mapped_seen.contains(&owner.bits())
            })
    }
}

/// The barrier window this thread's stores currently test.
#[cfg(test)]
#[cfg(test)]
pub(crate) fn published_barrier_window() -> BarrierWindow {
    TAGGED_HEAP_BARRIER_WINDOW.with(|w| w.get())
}

/// The protocol window Rust cons stores currently test.
#[cfg(test)]
pub(crate) fn published_cons_barrier_window() -> BarrierWindow {
    TAGGED_HEAP_CONS_BARRIER_WINDOW.with(|w| w.get())
}
