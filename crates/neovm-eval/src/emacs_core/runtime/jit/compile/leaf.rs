//! The compiled-leaf data model: CompileError, the leaf tiers and backings (LeafSidecar, LoadedUnit, LeafBacking, LeafTier), the CompiledLeaf handle and its methods, and NativeRun.
//!
//! Moved out of `compile.rs` unchanged; a child module so it keeps the
//! parent's view of its private items (`use super::*`).

use super::*;
use crate::emacs_core::bytecode::value_api::TaggedValueBytecodeExt;
use std::cell::{Cell, RefCell};

/// Why a bytecode body could not be compiled by this baseline tier.
///
/// Every variant means "stay on the Tier-0 interpreter"; none is fatal.
#[derive(Debug)]
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
pub(crate) enum CompileError {
    /// The function's parameter list is unsupported: `&optional`/`&rest`, or
    /// required params that are dynamically bound (not on the operand stack).
    TakesArguments,
    /// An opcode outside the supported leaf subset (coarse category for logs).
    UnsupportedOp(&'static str),
    /// The body did not end in `Return` (open block / fell off the end).
    NoReturn,
    /// A stack op referenced below the modelled operand stack.
    StackUnderflow,
    /// A `Constant`/`StackRef` operand was out of range for the pool/stack.
    BadOperand,
    /// The body is call-dominated, so native codegen would only add overhead
    /// (per-call operand GC-rooting + a runtime call shim) without an offsetting
    /// win — the baseline tier removes per-op dispatch, not call cost. Measured
    /// net-negative on real workloads; keep it on the interpreter.
    NotProfitable,
    /// The Cranelift backend failed to build or finalize the code.
    Backend(BackendError),
}

impl core::fmt::Display for CompileError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            CompileError::TakesArguments => write!(f, "function takes arguments"),
            CompileError::UnsupportedOp(k) => write!(f, "unsupported opcode: {k}"),
            CompileError::NoReturn => write!(f, "body does not end in Return"),
            CompileError::StackUnderflow => write!(f, "operand stack underflow"),
            CompileError::BadOperand => write!(f, "operand out of range"),
            CompileError::NotProfitable => write!(f, "call-dominated body, not JIT-profitable"),
            CompileError::Backend(e) => write!(f, "backend: {e}"),
        }
    }
}

impl std::error::Error for CompileError {}

/// Per-(thread,leaf) base-pointer block an AOT leaf's code reads to reach its
/// session-specific buffers (R1c-sidecar). Passed as the 4th entry argument.
///
/// ## Why a per-leaf sidecar
/// AOT code lives in a process-shared `.so`, but the buffers it addresses are
/// per-(thread,leaf): each thread rebuilds its OWN reloc `Vec` (against its OWN
/// thread-local heap) and allocates its OWN deopt buffers, all pointing at the
/// SAME code. The JIT bakes those addresses as `iconst` immediates — impossible
/// across sessions/threads in a shared `.so`. Instead AOT code loads each base
/// from THIS struct, whose pointer arrives as a call argument. Because the
/// pointer is a per-frame argument (passed by [`CompiledLeaf::invoke_native`]
/// from `&self`), reentrancy is automatic: leaf A's frame carries A's sidecar,
/// and A calling B does not perturb it.
///
/// ## Move-stability (load-bearing invariant)
/// The pointers address the leaf's SIBLING `Box` fields (`reloc_data`,
/// `deopt_spill`, `deopt_meta`). A `Box`'s heap pointee is move-stable, so they
/// stay valid when the owning `CompiledLeaf` moves into `Rc::new`. They MUST be
/// captured from the FINAL boxes (after the buffers are in place) and NOTHING
/// may reallocate those boxes after the sidecar is filled — the boxes are
/// immutable for the leaf's life (the `Cell`s inside are mutated in place, which
/// does not move the allocation). The sidecar is itself a `Box` (address-stable)
/// so the baked GlobalValue/arg sees one fixed `*const LeafSidecar`.
#[repr(C)]
pub(crate) struct LeafSidecar {
    /// Base of the per-thread reloc `Vec` (`reloc_data.as_ptr()`); heap-`Const`
    /// loads index off it. Null/unused when the leaf has no heap constants.
    pub(crate) reloc_base: *const Value,
    /// Base of the per-thread precise-deopt spill buffer (`deopt_spill.as_ptr()`).
    pub(crate) spill_base: *const core::cell::Cell<i64>,
    /// Address of the `pc` deopt cell (`&deopt_meta.pc`).
    pub(crate) meta_pc: *const core::cell::Cell<i64>,
    /// Address of the `depth` deopt cell.
    pub(crate) meta_depth: *const core::cell::Cell<i64>,
    /// Address of the `handlers` deopt cell.
    pub(crate) meta_handlers: *const core::cell::Cell<i64>,
    /// R2 increment B2: base of the per-(thread,leaf) `SpecSlot` array the AOT
    /// `Op::Call` spec sites index (`spec_slot_base[slot_idx]`). Null when the leaf
    /// has no armed spec site. Built + armed by [`CompiledLeaf::from_aot`].
    pub(crate) spec_slot_base: *const SpecSlot,
    /// R2 increment B2: base of the per-(thread,leaf) `expected` (subr/bytecode
    /// VALUE bits) array, parallel to `spec_slot_base`. The AOT spec sites load
    /// `spec_expected_base[slot_idx]` instead of baking the session-specific bits.
    /// Null when the leaf has no armed spec site.
    pub(crate) spec_expected_base: *const u64,
}

// These pointers name one mutator's relocations and Cell-based deopt scratch.
// Sharing executable pages does not make a sidecar transferable or shareable.
static_assertions::assert_not_impl_any!(LeafSidecar: Send, Sync);

impl LeafSidecar {
    /// Byte offsets of each field, for the AOT lowering's `load(sidecar, off)`.
    /// `#[repr(C)]` fixes the layout so these match the generated loads exactly.
    #[doc(hidden)]
    pub const OFF_RELOC_BASE: i32 = 0;
    #[doc(hidden)]
    pub const OFF_SPILL_BASE: i32 = 8;
    #[doc(hidden)]
    pub const OFF_META_PC: i32 = 16;
    #[doc(hidden)]
    pub const OFF_META_DEPTH: i32 = 24;
    #[doc(hidden)]
    pub const OFF_META_HANDLERS: i32 = 32;
    #[doc(hidden)]
    pub const OFF_SPEC_SLOT_BASE: i32 = 40;
    #[doc(hidden)]
    pub const OFF_SPEC_EXPECTED_BASE: i32 = 48;
}

// Compile-time assertion that the hand-written offsets match the actual layout.
const _: () = {
    assert!(core::mem::size_of::<LeafSidecar>() == 56);
    assert!(core::mem::offset_of!(LeafSidecar, reloc_base) == LeafSidecar::OFF_RELOC_BASE as usize);
    assert!(core::mem::offset_of!(LeafSidecar, spill_base) == LeafSidecar::OFF_SPILL_BASE as usize);
    assert!(core::mem::offset_of!(LeafSidecar, meta_pc) == LeafSidecar::OFF_META_PC as usize);
    assert!(core::mem::offset_of!(LeafSidecar, meta_depth) == LeafSidecar::OFF_META_DEPTH as usize);
    assert!(
        core::mem::offset_of!(LeafSidecar, meta_handlers)
            == LeafSidecar::OFF_META_HANDLERS as usize
    );
    assert!(
        core::mem::offset_of!(LeafSidecar, spec_slot_base)
            == LeafSidecar::OFF_SPEC_SLOT_BASE as usize
    );
    assert!(
        core::mem::offset_of!(LeafSidecar, spec_expected_base)
            == LeafSidecar::OFF_SPEC_EXPECTED_BASE as usize
    );
};

/// A loaded AOT shared object (`.so`), owning its `libloading::Library`.
///
/// The dynamic library is kept mapped (`r-x` by the OS loader) for as long as any
/// cached [`CompiledLeaf`] backed by it is alive — it is NEVER unloaded while
/// cached, since the leaf's `entry` points into the library's code. Shared via
/// `Arc` so several leaves emitted into one unit can share a single `dlopen`.
///
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
pub(crate) struct LoadedUnit {
    /// The open dynamic library. Dropping it `dlclose`s the `.so` and unmaps its
    /// code, so it must outlive every leaf whose `entry` points into it. Read via
    /// [`LoadedUnit::library`] at load (dlsym); held purely to keep the mapping
    /// alive afterwards (the leaf calls `entry` directly).
    pub(crate) lib: libloading::Library,
    /// The unit's exported leaf index (`aot::unit_leaf_index`), looked up once:
    /// `None` inside for a unit that exports none (a single-leaf `.so`).
    index: std::sync::OnceLock<Option<AotUnitIndex>>,
}

/// One row of an AOT unit's exported leaf index (P4.2 A3): a leaf's content
/// hash and the addresses of its entry and descriptor, which the dynamic
/// loader relocated at `dlopen`. Rows are sorted by hash.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct AotIndexRow {
    pub(crate) hash_lo: u64,
    pub(crate) hash_hi: u64,
    pub(crate) entry: *const u8,
    pub(crate) desc: *const u8,
}

/// A unit's leaf index: `len` rows at `rows`, inside the mapped `.so`.
///
/// Not `Copy`/`Clone` and privately constructed so callers can only borrow
/// `&AotUnitIndex` from the owning [`LoadedUnit`], keeping the backing `.so`
/// mapped for every lookup.
pub(crate) struct AotUnitIndex {
    rows: *const AotIndexRow,
    len: usize,
}

// SAFETY: the rows are immutable data of the mapped library, which the owning
// `LoadedUnit` keeps mapped (and callers can only borrow `&AotUnitIndex` from
// `&LoadedUnit`); sharing the addresses is sharing read-only memory.
unsafe impl Send for AotUnitIndex {}
unsafe impl Sync for AotUnitIndex {}

impl AotUnitIndex {
    /// Construct an index over `len` immutable sorted [`AotIndexRow`]s.
    ///
    /// # Safety
    /// `rows` must be valid for reads of `len` contiguous, initialized,
    /// hash-sorted `AotIndexRow` entries inside the owning `LoadedUnit`'s
    /// mapped library for the entire lifetime of that `LoadedUnit`.
    pub(crate) unsafe fn from_raw_parts(rows: *const AotIndexRow, len: usize) -> Self {
        Self { rows, len }
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.len
    }

    /// The (entry, descriptor) of the leaf whose content hash is `hash`.
    #[doc(hidden)]
    pub fn lookup(&self, hash: u128) -> Option<(*const u8, *const u8)> {
        // SAFETY: `from_raw_parts` guarantees `rows`/`len` describe the unit's
        // exported immutable index, alive while the owning `LoadedUnit` is.
        let rows = unsafe { std::slice::from_raw_parts(self.rows, self.len) };
        let key = |row: &AotIndexRow| (u128::from(row.hash_hi) << 64) | u128::from(row.hash_lo);
        let at = rows.binary_search_by_key(&hash, key).ok()?;
        Some((rows[at].entry, rows[at].desc))
    }
}

impl LoadedUnit {
    /// Wrap an already-`dlopen`'d library so leaves can hold it alive.
    #[doc(hidden)]
    pub fn new(lib: libloading::Library) -> Self {
        Self {
            lib,
            index: std::sync::OnceLock::new(),
        }
    }

    /// The unit's leaf index, resolved by `init` on first use and borrowed for
    /// `&self`'s lifetime so the index cannot outlive the mapped library.
    #[doc(hidden)]
    pub(crate) fn index_or_init(
        &self,
        init: impl FnOnce(&libloading::Library) -> Option<AotUnitIndex>,
    ) -> Option<&AotUnitIndex> {
        self.index.get_or_init(|| init(&self.lib)).as_ref()
    }

    /// The open library, for `dlsym`'ing the entry + descriptor (R1c-5). The
    /// returned symbols borrow the library, which the `Arc<LoadedUnit>` keeps
    /// alive for the leaf's lifetime.
    #[doc(hidden)]
    pub fn library(&self) -> &libloading::Library {
        &self.lib
    }
}

impl core::fmt::Debug for LoadedUnit {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("LoadedUnit").finish_non_exhaustive()
    }
}

/// The lambda-list + frame-shape metadata an AOT leaf needs to rebuild a
/// [`CompiledLeaf`] at load (R1c). Recovered from the unit's exported descriptor
/// (`aot::AotDescriptor`) — it is the AOT analogue of the values the JIT lowering
/// computes inline (arity/required/has_rest from the lambda list; has_binds /
/// has_handlers / has_side_effects from the body; max_depth + has_precise_deopt
/// for the deopt-buffer sizing). Carried separately from the reloc recipe so the
/// loader can size the (per-thread) deopt buffers without touching the heap.
#[derive(Debug, Clone)]
pub(crate) struct AotLeafMeta {
    pub arity: usize,
    pub required: usize,
    pub(crate) has_rest: bool,
    pub has_binds: bool,
    pub(crate) has_handlers: bool,
    pub(crate) has_side_effects: bool,
    /// Deepest pre-op operand stack (the framestate a precise guard spills);
    /// sizes `deopt_spill` when `has_precise_deopt`.
    pub max_depth: usize,
    /// Whether the body has precise (post-call) deopt sites — i.e. it bakes the
    /// deopt-buffer addresses, so those buffers must be sized + their bases
    /// load-resolved. The R1c-5 pure subset is always `false` (rerun-from-start
    /// deopt only); call-bearing AOT is a later increment.
    pub(crate) has_precise_deopt: bool,
}

/// Which code producer a [`CompiledLeaf`]'s `entry` pointer lives in — and what
/// must be kept alive for the lifetime of the leaf so the code stays mapped.
///
/// AOT is a fourth code producer, NOT a deopt target: a `CompiledLeaf` is the
/// same handle, the same `entry` ABI, the same `NativeRun` outcomes whether its
/// code came from the JIT (`JITModule`-owned executable memory) or AOT (a loaded
/// `.so`). This enum just records the backing so drop releases the right thing.
/// No catch-all when matching on it — the compiler enforces that a new backing
/// is handled everywhere (the GC-tested completeness rule).
// Both variants own their backing directly so the compiled entry cannot outlive
// its mapped code; another allocation would only narrow this private enum.
#[allow(clippy::large_enum_variant)]
pub(crate) enum LeafBacking {
    /// JIT: the `JITModule` owns the executable memory `entry` points into.
    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    Jit(JITModule),
    /// JIT into the thread's persistent module (`compile::shared`): the code
    /// lives in the thread's code arena, which is never unmapped, so the
    /// leaf holds nothing to keep it mapped.
    Shared,
    /// AOT: a loaded shared object owns the code `entry` points into. `Arc` so
    /// several leaves from one unit share the single mapping; never unloaded
    /// while any backed leaf is cached.
    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    Aot(std::sync::Arc<LoadedUnit>),
}

impl core::fmt::Debug for LeafBacking {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            LeafBacking::Jit(_) => f.write_str("LeafBacking::Jit"),
            LeafBacking::Shared => f.write_str("LeafBacking::Shared"),
            LeafBacking::Aot(_) => f.write_str("LeafBacking::Aot"),
        }
    }
}

/// A compiled leaf function taking a fixed number of arguments.
///
/// Owns its [`LeafBacking`] (a JIT `JITModule` or a loaded AOT `.so`), which keeps
/// the code `entry` points into mapped for the lifetime of this handle. The raw
/// entry pointer makes this neither `Send` nor `Sync`, which is correct — the
/// code is tied to its owning backing.
/// Which compilation tier produced a leaf. Phase-0 observability for the
/// mid-end campaign: tier selection happens inside
/// `compile_bytecode_function_inner` and was previously recorded nowhere —
/// residency was visible only through the entry symbol name in external
/// profilers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LeafTier {
    Baseline,
    Mir,
    Aot,
}

impl LeafTier {
    #[doc(hidden)]
    pub fn name(self) -> &'static str {
        match self {
            LeafTier::Baseline => "baseline",
            LeafTier::Mir => "mir",
            LeafTier::Aot => "aot",
        }
    }
}

/// Per-leaf observability counters, kept in release builds.
///
/// Boxed in [`CompiledLeaf`] so the leaf carries one pointer, moving its hot
/// fields as little as possible, and so `entries` has a stable address the
/// generated prologue can bake (see [`Self::entry_counter`]). Every other
/// counter is written only on a cold exit (a precise deopt, a
/// rerun-from-start, a signal), on the owning thread (`CompiledLeaf` is
/// `!Send`), so plain `Cell`s suffice and no hot path pays anything.
pub(crate) struct LeafObs {
    /// Test-only compilation receipts. Never addressed by native code or present in shipping.
    #[cfg(test)]
    pub(crate) store_receipts: Option<super::heap_inline::TestStoreReceipts>,
    /// The `compiled_id` this leaf was cached under; 0 = built outside the
    /// cache (tests, the AOT emit path).
    pub(crate) id: u64,
    /// The loop header an OSR leaf enters at; `None` for a whole-function leaf.
    pub(crate) osr_pc: Option<u32>,
    /// The entry name it was declared under (`lisp:<fn>#<id>:<tier>`) when
    /// naming was on at compile time; `None` = the legacy static name.
    pub(crate) label: Option<Box<str>>,
    /// Whether the generated prologue counts entries into `entries` (only
    /// when entry counting was on at compile time; the default code carries
    /// no counter at all).
    pub(crate) entry_counted: bool,
    /// Native entries, every path (interpreter seam, armed direct entry, spec
    /// fast path, native-to-native, OSR transfer), including runs that later
    /// deopt. Written by the generated code through `Cell::as_ptr`.
    pub(crate) entries: Cell<u64>,
    /// Precise deopts (`STATUS_DEOPT_AT`) — every one runs
    /// [`CompiledLeaf::deopt_at_outcome`].
    pub(crate) deopt_at: Cell<u64>,
    /// Chain deopts, written only by the owning mutator on cold readback.
    pub(crate) chain_deopts: Cell<u64>,
    /// `(innermost source id, pc, count)`; bounded, contains no Lisp values.
    chain_pcs: RefCell<SmallVec<[(u64, u32, u64); 4]>>,
    /// Rerun-from-start deopts (`STATUS_DEOPT`).
    pub(crate) deopt_rerun: Cell<u64>,
    /// Native runs that exited with `STATUS_SIGNAL`.
    pub(crate) signals: Cell<u64>,
    /// Precise-deopt resume pcs with counts, at most [`Self::MAX_DEOPT_PCS`]
    /// distinct ones.
    deopt_pcs: RefCell<SmallVec<[(u32, u64); 4]>>,
    /// Deopts eligible for reoptimization, keyed by the physical guard pc.
    /// Kept apart from the census so semantic exits neither count toward a
    /// site's limit nor consume its bounded PC slots. Like the other counters,
    /// these belong to one mutator's `!Send`/`!Sync` leaf; different mutators
    /// keep separate leaves, so these Rust-only counters are never shared.
    reopt_pcs: RefCell<SmallVec<[(u32, u64); 4]>>,
    /// Eligible deopts beyond the first [`Self::MAX_DEOPT_PCS`] policy PCs.
    reopt_pc_overflow: Cell<u64>,
    /// The compile stall that produced this leaf, in µs (0 = built outside
    /// the cache seams). With `entries`, it says which compiles never paid
    /// back.
    pub(crate) compile_us: Cell<u32>,
    /// Why the MIR tier did or did not take this leaf's body
    /// (`stats::verdict`), recorded only under a report knob; `None` = no
    /// knob, or a compile that never reached the MIR tier (OSR, AOT).
    pub(crate) mir_verdict: Option<Box<str>>,
    /// Precise deopts at a pc beyond the first [`Self::MAX_DEOPT_PCS`].
    deopt_pc_overflow: Cell<u64>,
    /// The tier spine's countdown and request state
    /// ([`crate::emacs_core::jit::tier2`]); unprofiled unless a T1 compile
    /// ran under `NEOVM_JIT_TIER2`. Its `budget` cell's address is baked
    /// into a profiling leaf's code, like `entries`.
    pub(crate) t2: crate::emacs_core::jit::tier2::T2Cells,
    /// CPU time the compile consumed on its mutator thread, in µs (0 = built
    /// outside the cache seams, or the thread CPU clock was unavailable).
    /// `compile_us` is wall time and includes descheduling, so the T2
    /// compile-budget estimate reads this first and falls back to `compile_us`
    /// only when it is 0.
    pub(crate) compile_cpu_us: Cell<u32>,
}

impl LeafObs {
    #[doc(hidden)]
    pub const MAX_DEOPT_PCS: usize = 8;

    #[doc(hidden)]
    pub fn new(entry_counted: bool) -> Box<Self> {
        Box::new(LeafObs {
            #[cfg(test)]
            store_receipts: None,
            id: 0,
            osr_pc: None,
            label: None,
            entry_counted,
            entries: Cell::new(0),
            deopt_at: Cell::new(0),
            chain_deopts: Cell::new(0),
            chain_pcs: RefCell::new(SmallVec::new()),
            deopt_rerun: Cell::new(0),
            signals: Cell::new(0),
            deopt_pcs: RefCell::new(SmallVec::new()),
            deopt_pc_overflow: Cell::new(0),
            reopt_pcs: RefCell::new(SmallVec::new()),
            reopt_pc_overflow: Cell::new(0),
            compile_us: Cell::new(0),
            mir_verdict: None,
            t2: crate::emacs_core::jit::tier2::T2Cells::unprofiled(),
            compile_cpu_us: Cell::new(0),
        })
    }

    /// The cells the generated code of this leaf writes (see
    /// [`LeafEmit`]). Taken after every field the code bakes is final.
    #[doc(hidden)]
    pub fn emit(&self) -> LeafEmit<'_> {
        LeafEmit {
            #[cfg(test)]
            store_receipts: self.store_receipts.as_ref(),
            entry_counter: self.entry_counter(),
            poll_counter: self.entry_counted.then_some(&self.t2.polls),
            t2: crate::emacs_core::jit::tier2::T2Emit::of(self),
            release_epoch: None,
        }
    }

    /// Record the compile stall that produced this leaf.
    #[doc(hidden)]
    pub fn note_compile_time(&self, elapsed: std::time::Duration) {
        self.compile_us
            .set(u32::try_from(elapsed.as_micros()).unwrap_or(u32::MAX));
    }

    /// Record the CPU time that produced this leaf (see `compile_cpu_us`).
    #[doc(hidden)]
    pub fn note_compile_cpu_time(&self, cpu: std::time::Duration) {
        self.compile_cpu_us
            .set(u32::try_from(cpu.as_micros()).unwrap_or(u32::MAX));
    }

    /// The cell the generated prologue increments, when this leaf was
    /// compiled with entry counting (the address is baked, so the leaf must
    /// keep this `Box` for its whole life — it does).
    #[doc(hidden)]
    pub fn entry_counter(&self) -> Option<&Cell<u64>> {
        self.entry_counted.then_some(&self.entries)
    }

    /// Count a precise deopt resuming at `pc`. Only called from the already
    /// cold [`CompiledLeaf::deopt_at_outcome`].
    #[inline]
    #[doc(hidden)]
    pub fn note_deopt_at(&self, pc: u32) {
        self.deopt_at.set(self.deopt_at.get() + 1);
        let mut pcs = self.deopt_pcs.borrow_mut();
        if let Some(slot) = pcs.iter_mut().find(|(p, _)| *p == pc) {
            slot.1 += 1;
        } else if pcs.len() < Self::MAX_DEOPT_PCS {
            pcs.push((pc, 1));
        } else {
            self.deopt_pc_overflow.set(self.deopt_pc_overflow.get() + 1);
        }
    }

    /// Precise deopts counted at resume `pc` so far, the one being handled
    /// included. Census only: reoptimization counts eligible causes separately.
    /// A pc past the first [`Self::MAX_DEOPT_PCS`] shares the overflow count.
    #[cfg(test)]
    #[doc(hidden)]
    pub fn deopt_count_at(&self, pc: u32) -> u64 {
        match self.deopt_pcs.borrow().iter().find(|(p, _)| *p == pc) {
            Some(&(_, n)) => n,
            None => self.deopt_pc_overflow.get(),
        }
    }

    /// Count a cause eligible for reoptimization at its physical guard pc.
    /// Called after classification by the cold hook, never by emitted code.
    #[doc(hidden)]
    pub fn note_reopt_deopt_at(&self, pc: u32) {
        let mut pcs = self.reopt_pcs.borrow_mut();
        if let Some(slot) = pcs.iter_mut().find(|(p, _)| *p == pc) {
            slot.1 += 1;
        } else if pcs.len() < Self::MAX_DEOPT_PCS {
            pcs.push((pc, 1));
        } else {
            self.reopt_pc_overflow.set(self.reopt_pc_overflow.get() + 1);
        }
    }

    /// Eligible deopts at this physical guard pc, including the current one.
    /// PCs beyond the bounded policy table share only eligible overflow counts.
    #[doc(hidden)]
    pub fn reopt_deopt_count_at(&self, pc: u32) -> u64 {
        match self.reopt_pcs.borrow().iter().find(|(p, _)| *p == pc) {
            Some(&(_, n)) => n,
            None => self.reopt_pc_overflow.get(),
        }
    }

    /// Chain census uses the inner source's pc, while this leaf remains the
    /// physical activation. No Lisp allocation or safepoint occurs here.
    #[doc(hidden)]
    pub fn note_chain_deopt(&self, source: u64, pc: u32) {
        self.chain_deopts.set(self.chain_deopts.get() + 1);
        let mut pcs = self.chain_pcs.borrow_mut();
        if let Some(slot) = pcs.iter_mut().find(|(s, p, _)| *s == source && *p == pc) {
            slot.2 += 1;
        } else if pcs.len() < Self::MAX_DEOPT_PCS {
            pcs.push((source, pc, 1));
        }
    }

    /// Count a rerun-from-start deopt.
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub fn note_deopt_rerun(&self) {
        self.deopt_rerun.set(self.deopt_rerun.get() + 1);
    }

    /// Count a native run that exited with a signal.
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub fn note_signal(&self) {
        self.signals.set(self.signals.get() + 1);
    }

    /// A report-time copy of the counters.
    #[doc(hidden)]
    pub fn snapshot(&self) -> LeafObsSnapshot {
        let mut deopt_pcs: Vec<(u32, u64)> = self.deopt_pcs.borrow().iter().copied().collect();
        deopt_pcs.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        LeafObsSnapshot {
            id: self.id,
            osr_pc: self.osr_pc,
            entry_counted: self.entry_counted,
            entries: self.entries.get(),
            deopt_at: self.deopt_at.get(),
            chain_deopts: self.chain_deopts.get(),
            chain_pcs: self.chain_pcs.borrow().iter().copied().collect(),
            deopt_rerun: self.deopt_rerun.get(),
            signals: self.signals.get(),
            deopt_pcs,
            deopt_pc_overflow: self.deopt_pc_overflow.get(),
            compile_us: self.compile_us.get(),
            mir_verdict: self.mir_verdict.clone(),
            t2: self.t2.snapshot(),
        }
    }
}

/// What a JIT leaf's generated code bakes from its compilation: the cells it
/// writes into its [`LeafObs`] — the prologue's entry counter, the back-edge
/// poll's tick counter (both only when entry counting was on at compile time)
/// and a profiling leaf's countdown (`NEOVM_JIT_TIER2`) — plus the canonical
/// function epoch the green-guard return-side revalidation compares against.
/// AOT leaves bake none of these ([`Self::NONE`]).
#[derive(Clone, Copy, Debug)]
pub(crate) struct LeafEmit<'a> {
    #[cfg(test)]
    pub(crate) store_receipts: Option<&'a super::heap_inline::TestStoreReceipts>,
    pub(crate) entry_counter: Option<&'a Cell<u64>>,
    pub(crate) poll_counter: Option<&'a Cell<u64>>,
    pub(crate) t2: Option<crate::emacs_core::jit::tier2::T2Emit>,
    /// The epoch the leaf's inline dependencies were admitted at; `None` when
    /// the leaf has none, so every release-point check emits nothing.
    pub(crate) release_epoch: Option<u64>,
}

impl LeafEmit<'_> {
    /// No counter, no countdown, no baked epoch (AOT code).
    #[doc(hidden)]
    pub const NONE: LeafEmit<'static> = LeafEmit {
        #[cfg(test)]
        store_receipts: None,
        entry_counter: None,
        poll_counter: None,
        t2: None,
        release_epoch: None,
    };

    /// Attach the green-guard epoch: the leaf's inline dependencies were
    /// admitted at `epoch` (`None` = no dependencies, no checks emitted).
    #[doc(hidden)]
    pub fn with_release_epoch(mut self, epoch: Option<u64>) -> Self {
        self.release_epoch = epoch;
        self
    }

    /// What the back-edge poll block writes.
    #[doc(hidden)]
    pub fn poll(&self) -> super::t2_profile::PollEmit {
        super::t2_profile::PollEmit {
            count: self.poll_counter.map(|c| c.as_ptr() as usize),
            t2: self.t2,
        }
    }
}

/// A copy of one leaf's [`LeafObs`] counters.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct LeafObsSnapshot {
    pub(crate) id: u64,
    pub(crate) osr_pc: Option<u32>,
    pub(crate) entry_counted: bool,
    pub(crate) entries: u64,
    pub(crate) deopt_at: u64,
    pub(crate) chain_deopts: u64,
    pub(crate) chain_pcs: Vec<(u64, u32, u64)>,
    pub(crate) deopt_rerun: u64,
    pub(crate) signals: u64,
    /// `(pc, count)`, most frequent first.
    pub(crate) deopt_pcs: Vec<(u32, u64)>,
    pub(crate) deopt_pc_overflow: u64,
    pub(crate) compile_us: u32,
    pub(crate) mir_verdict: Option<Box<str>>,
    pub(crate) t2: crate::emacs_core::jit::tier2::T2Snapshot,
}

/// Summed counters of leaves a cache dropped (a heap-swap `clear`, an OSR
/// eviction), so the exit totals still include them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct LeafTotals {
    pub(crate) leaves: u64,
    pub(crate) entries: u64,
    pub(crate) deopt_at: u64,
    pub(crate) deopt_rerun: u64,
    pub(crate) signals: u64,
}

impl LeafTotals {
    /// Add one leaf's counters.
    #[doc(hidden)]
    pub fn add(&mut self, s: &LeafObsSnapshot) {
        self.leaves += 1;
        self.entries += s.entries;
        self.deopt_at += s.deopt_at;
        self.deopt_rerun += s.deopt_rerun;
        self.signals += s.signals;
    }
}

/// Bitmask of argument counts (`0..=7`) for which a frameless, non-`&rest`,
/// lexical [`CompiledLeaf`] is proven observation-free along every reachable
/// bytecode path: strictly forward control flow (no back-edges or quit/GC
/// polls), no calls, no allocations, no dynamic bindings or handlers, no
/// variable reads/writes, and no native signals (`car`/`cdr` deopt on
/// non-cons).
///
/// For any `nargs` in this mask, `neovm_jit_call_spec` and `neovm_jit_call`
/// can invoke the raw leaf without pushing/popping a backtrace frame, bumping
/// `ctx.depth`, or writing/restoring `ctx.bytecode_stack_position` (after
/// verifying the single budget inequality), falling back to the full slow path
/// on any non-OK status (sound because zero side effects can precede it).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct PureNargsMask(u8);

impl PureNargsMask {
    pub(crate) const EMPTY: Self = Self(0);

    #[inline(always)]
    pub(crate) fn contains(self, nargs: usize) -> bool {
        nargs < 8 && (self.0 & (1u8 << nargs)) != 0
    }

    pub(crate) fn compute(
        f: &crate::emacs_core::bytecode::ByteCodeFunction,
        leaf: &CompiledLeaf,
    ) -> Self {
        use crate::emacs_core::bytecode::ByteCodeFunctionExt;
        use crate::emacs_core::bytecode::opcode::Op;
        use crate::emacs_core::jit::RuntimeStateTieringExt;

        if !matches!(
            leaf.entry_shape,
            EntryShape::RawMemory | EntryShape::RawRegister
        ) || leaf.has_binds
            || leaf.has_handlers
            || leaf.has_rest
            || leaf.has_side_effects
            || leaf.frame_bytes == 0
            || !f.lexical()
            || f.env().is_some()
            || leaf.arity > super::FAST_PATH_MAX_ARITY
            || leaf.arity > 7
        {
            return Self::EMPTY;
        }
        let ops = f.executable_ops();
        if ops.is_empty() || ops.len() > 64 {
            return Self::EMPTY;
        }
        let constants = f.constants();
        let patched_prefix = f.jit_runtime().patched_prefix();

        #[derive(Clone, Copy, PartialEq, Eq)]
        enum SlotVal {
            Unknown,
            KnownNil,
        }

        #[deny(clippy::wildcard_enum_match_arm)]
        fn op_is_pure(op: &Op) -> bool {
            match op {
                Op::Constant(_)
                | Op::Nil
                | Op::True
                | Op::Pop
                | Op::Dup
                | Op::StackRef(_)
                | Op::StackSet(_)
                | Op::DiscardN(_)
                | Op::Goto(_)
                | Op::GotoIfNil(_)
                | Op::GotoIfNotNil(_)
                | Op::GotoIfNilElsePop(_)
                | Op::GotoIfNotNilElsePop(_)
                | Op::Return
                | Op::Null
                | Op::Not
                | Op::Consp
                | Op::Listp
                | Op::Symbolp
                | Op::Stringp
                | Op::Integerp
                | Op::Numberp
                | Op::Eq
                | Op::Car
                | Op::Cdr
                | Op::CarSafe
                | Op::CdrSafe => true,
                Op::Add
                | Op::Sub
                | Op::Mul
                | Op::Div
                | Op::Rem
                | Op::Add1
                | Op::Sub1
                | Op::Negate
                | Op::Eqlsign
                | Op::Lss
                | Op::Gtr
                | Op::Leq
                | Op::Geq
                | Op::Max
                | Op::Min
                | Op::VarRef(..)
                | Op::VarSet(..)
                | Op::VarBind(..)
                | Op::Unbind(..)
                | Op::Call(..)
                | Op::Apply(..)
                | Op::Switch
                | Op::Cons
                | Op::List(..)
                | Op::Length
                | Op::Nth
                | Op::Nthcdr
                | Op::Setcar
                | Op::Setcdr
                | Op::Elt
                | Op::Nconc
                | Op::Nreverse
                | Op::Member
                | Op::Memq
                | Op::Assq
                | Op::Equal
                | Op::Concat(..)
                | Op::Substring
                | Op::StringEqual
                | Op::StringLessp
                | Op::Aref
                | Op::Aset
                | Op::SymbolValue
                | Op::SymbolFunction
                | Op::Set
                | Op::Fset
                | Op::Get
                | Op::Put
                | Op::PushConditionCase(..)
                | Op::PushConditionCaseRaw(..)
                | Op::PushCatch(..)
                | Op::PopHandler
                | Op::UnwindProtectPop
                | Op::Throw
                | Op::SaveCurrentBuffer
                | Op::SaveExcursion
                | Op::SaveRestriction
                | Op::SaveWindowExcursion
                | Op::MakeClosure(..)
                | Op::CallBuiltin(..)
                | Op::CallBuiltinSym(..)
                | Op::TrapOutOfRangeConstant(..) => false,
            }
        }

        let mut mask = 0u8;
        for nargs in leaf.required..=leaf.arity {
            let mut states: Vec<Option<Vec<SlotVal>>> = vec![None; ops.len()];
            let mut init = Vec::with_capacity(leaf.arity);
            init.resize(nargs, SlotVal::Unknown);
            init.resize(leaf.arity, SlotVal::KnownNil);
            states[0] = Some(init);
            let mut work = vec![0usize];
            let mut pure = true;

            let flow = |target: usize,
                        incoming: &[SlotVal],
                        states: &mut [Option<Vec<SlotVal>>],
                        work: &mut Vec<usize>|
             -> bool {
                if target >= states.len() {
                    return false;
                }
                match &mut states[target] {
                    None => {
                        states[target] = Some(incoming.to_vec());
                        work.push(target);
                        true
                    }
                    Some(existing) => {
                        if existing.len() != incoming.len() {
                            return false;
                        }
                        let mut changed = false;
                        for (e, &inc) in existing.iter_mut().zip(incoming.iter()) {
                            if *e == SlotVal::KnownNil && inc != SlotVal::KnownNil {
                                *e = SlotVal::Unknown;
                                changed = true;
                            }
                        }
                        if changed {
                            work.push(target);
                        }
                        true
                    }
                }
            };

            while let Some(pc) = work.pop() {
                let op = &ops[pc];
                if !op_is_pure(op) {
                    pure = false;
                    break;
                }
                let mut stack = states[pc].clone().expect("queued pc has state");
                let check_forward = |t: u32| -> Option<usize> {
                    let t = t as usize;
                    (t > pc && t < ops.len()).then_some(t)
                };
                match *op {
                    Op::Constant(idx) => {
                        let slot = if (idx as usize) >= patched_prefix
                            && constants.get(idx as usize).is_some_and(|v| v.is_nil())
                        {
                            SlotVal::KnownNil
                        } else {
                            SlotVal::Unknown
                        };
                        stack.push(slot);
                        if !flow(pc + 1, &stack, &mut states, &mut work) {
                            pure = false;
                            break;
                        }
                    }
                    Op::Nil => {
                        stack.push(SlotVal::KnownNil);
                        if !flow(pc + 1, &stack, &mut states, &mut work) {
                            pure = false;
                            break;
                        }
                    }
                    Op::True => {
                        stack.push(SlotVal::Unknown);
                        if !flow(pc + 1, &stack, &mut states, &mut work) {
                            pure = false;
                            break;
                        }
                    }
                    Op::Pop => {
                        if stack.pop().is_none() || !flow(pc + 1, &stack, &mut states, &mut work) {
                            pure = false;
                            break;
                        }
                    }
                    Op::Dup => {
                        let Some(&top) = stack.last() else {
                            pure = false;
                            break;
                        };
                        stack.push(top);
                        if !flow(pc + 1, &stack, &mut states, &mut work) {
                            pure = false;
                            break;
                        }
                    }
                    Op::StackRef(n) => {
                        let Some(idx) = stack.len().checked_sub(n as usize + 1) else {
                            pure = false;
                            break;
                        };
                        let val = stack[idx];
                        stack.push(val);
                        if !flow(pc + 1, &stack, &mut states, &mut work) {
                            pure = false;
                            break;
                        }
                    }
                    Op::StackSet(n) => {
                        let Some(top) = stack.pop() else {
                            pure = false;
                            break;
                        };
                        if n > 0 {
                            let Some(idx) = stack.len().checked_sub(n as usize) else {
                                pure = false;
                                break;
                            };
                            stack[idx] = top;
                        }
                        if !flow(pc + 1, &stack, &mut states, &mut work) {
                            pure = false;
                            break;
                        }
                    }
                    Op::DiscardN(raw) => {
                        let n = (raw & 0x7f) as usize;
                        let keep_top = (raw & 0x80) != 0;
                        if keep_top {
                            let Some(top) = stack.pop() else {
                                pure = false;
                                break;
                            };
                            if stack.len() < n {
                                pure = false;
                                break;
                            }
                            stack.truncate(stack.len() - n);
                            stack.push(top);
                        } else {
                            if stack.len() < n {
                                pure = false;
                                break;
                            }
                            stack.truncate(stack.len() - n);
                        }
                        if !flow(pc + 1, &stack, &mut states, &mut work) {
                            pure = false;
                            break;
                        }
                    }
                    Op::Null
                    | Op::Not
                    | Op::Consp
                    | Op::Listp
                    | Op::Symbolp
                    | Op::Stringp
                    | Op::Integerp
                    | Op::Numberp
                    | Op::Car
                    | Op::Cdr
                    | Op::CarSafe
                    | Op::CdrSafe => {
                        if stack.pop().is_none() {
                            pure = false;
                            break;
                        }
                        stack.push(SlotVal::Unknown);
                        if !flow(pc + 1, &stack, &mut states, &mut work) {
                            pure = false;
                            break;
                        }
                    }
                    Op::Eq => {
                        if stack.len() < 2 {
                            pure = false;
                            break;
                        }
                        stack.truncate(stack.len() - 2);
                        stack.push(SlotVal::Unknown);
                        if !flow(pc + 1, &stack, &mut states, &mut work) {
                            pure = false;
                            break;
                        }
                    }
                    Op::Goto(t) => {
                        let Some(target) = check_forward(t) else {
                            pure = false;
                            break;
                        };
                        if !flow(target, &stack, &mut states, &mut work) {
                            pure = false;
                            break;
                        }
                    }
                    Op::GotoIfNil(t) => {
                        let Some(target) = check_forward(t) else {
                            pure = false;
                            break;
                        };
                        let Some(cond) = stack.pop() else {
                            pure = false;
                            break;
                        };
                        if !flow(target, &stack, &mut states, &mut work) {
                            pure = false;
                            break;
                        }
                        if cond != SlotVal::KnownNil
                            && !flow(pc + 1, &stack, &mut states, &mut work)
                        {
                            pure = false;
                            break;
                        }
                    }
                    Op::GotoIfNotNil(t) => {
                        let Some(target) = check_forward(t) else {
                            pure = false;
                            break;
                        };
                        let Some(cond) = stack.pop() else {
                            pure = false;
                            break;
                        };
                        if !flow(pc + 1, &stack, &mut states, &mut work) {
                            pure = false;
                            break;
                        }
                        if cond != SlotVal::KnownNil
                            && !flow(target, &stack, &mut states, &mut work)
                        {
                            pure = false;
                            break;
                        }
                    }
                    Op::GotoIfNilElsePop(t) => {
                        let Some(target) = check_forward(t) else {
                            pure = false;
                            break;
                        };
                        let Some(&cond) = stack.last() else {
                            pure = false;
                            break;
                        };
                        if !flow(target, &stack, &mut states, &mut work) {
                            pure = false;
                            break;
                        }
                        if cond != SlotVal::KnownNil {
                            stack.pop();
                            if !flow(pc + 1, &stack, &mut states, &mut work) {
                                pure = false;
                                break;
                            }
                        }
                    }
                    Op::GotoIfNotNilElsePop(t) => {
                        let Some(target) = check_forward(t) else {
                            pure = false;
                            break;
                        };
                        let Some(&cond) = stack.last() else {
                            pure = false;
                            break;
                        };
                        if cond != SlotVal::KnownNil
                            && !flow(target, &stack, &mut states, &mut work)
                        {
                            pure = false;
                            break;
                        }
                        stack.pop();
                        if !flow(pc + 1, &stack, &mut states, &mut work) {
                            pure = false;
                            break;
                        }
                    }
                    Op::Return => {
                        if stack.is_empty() {
                            pure = false;
                            break;
                        }
                    }
                    _ => {
                        pure = false;
                        break;
                    }
                }
            }
            if pure {
                mask |= 1u8 << nargs;
            }
        }
        Self(mask)
    }
}

/// Compiled code together with one mutator's relocation and deopt storage.
///
/// The owning cache and its Rc leases remain on that mutator thread. Sharing
/// immutable executable code requires a separate code owner; it cannot share
/// this handle's Cell/RefCell scratch or its per-mutator sidecar.
pub struct CompiledLeaf {
    /// The tier that produced this leaf (see [`LeafTier`]).
    pub(crate) tier: LeafTier,
    /// The register allocator that built it: a `Fast` leaf re-tiers to `Full`
    /// once hot (`cache::try_run_compiled`); AOT leaves are always `Full`.
    pub(crate) regalloc: super::lowering::RegallocChoice,
    /// Compiled with the profitability gate bypassed (a deferred call-heavy
    /// body that proved hot): a recompile of this id keeps the bypass, or a
    /// stale-inline rebuild would meet the gate again and be deferred anew.
    pub(crate) profit_gate_bypassed: bool,
    /// The body has more calls than arithmetic (`compile::body_is_call_heavy`):
    /// compiled with the fast allocator and never re-tiered (see
    /// `lowering::choose_regalloc`).
    pub(crate) call_heavy: bool,
    /// Cranelift IR instructions the body lowered to (diagnostics: the IR
    /// expansion per bytecode op is what the compile cost tracks).
    pub(crate) clif_insts: u32,
    /// Cranelift IR blocks the body lowered to.
    pub(crate) clif_blocks: u32,
    /// Number of fixed slots the native code reads from the args pointer at
    /// entry: `nonrest` parameters (required + optional, nil-padded) plus one
    /// slot for the `&rest` list when present. [`call`](Self::call) normalizes
    /// an incoming argument list to exactly this many slots, mirroring the
    /// interpreter's `run_frame` frame seeding.
    pub(crate) arity: usize,
    /// Bytes one call of this leaf occupies on GNU's bytecode stack:
    /// `bytecode_frame_bytes` of the function's `max_stack`, stamped when
    /// the leaf is built from that function. `0` means the leaf was not
    /// built from a bytecode function; a charge site must not treat that as
    /// an empty frame. SpecSlot stays 32 bytes; this is not a slot field.
    /// A redefinition compiles a new leaf, and re-arm stores that pointer.
    pub(crate) frame_bytes: usize,
    /// Number of required parameters (lower bound of an acceptable call).
    pub(crate) required: usize,
    /// Whether the last native slot is a `&rest` list.
    pub(crate) has_rest: bool,
    /// Bitmask of `nargs` (`0..=7`) for which this frameless leaf is proven
    /// observation-free (pure, forward-only, allocation-free, call-free).
    pub(crate) pure_nargs_mask: PureNargsMask,
    /// Whether the body needs its own specpdl and bind-stack entry floor:
    /// dynamic bindings/saved state, or a v2 inline activation that can
    /// materialize an eager mapping frame. Set before ABI/shape selection.
    /// [`call`](Self::call) restores the floor on normal/signal exits and
    /// transfers it on precise deopt, requiring a non-null vmctx.
    /// Threading: an immutable compile-time fact of this mutator-owned leaf.
    pub(crate) has_binds: bool,
    /// Precise-deopt spill buffer: a failing guard writes the live operand
    /// stack here (raw tagged bits) before returning [`STATUS_DEOPT_AT`].
    /// Untraced by design — consumed immediately after the native call
    /// returns, with no allocation in between.
    pub(crate) deopt_spill: Box<[core::cell::Cell<i64>]>,
    /// Precise-deopt pc/depth/handler-count cells (see [`DeoptCells`]).
    pub(crate) deopt_meta: Box<DeoptCells>,
    /// Immutable, pointer-free chain metadata. Callee indices refer into
    /// `reloc_data`, which the existing cached/retired leaf root walk traces.
    /// Threading: initialized before publication; readback and buffers remain
    /// owned by the leaf's mutator. Empty until an opt-in producer is added.
    pub(crate) chains: Box<[super::super::vframe::DeoptChain]>,
    /// Per-site direct-call speculation state ([`SpecSlot`]): armed epoch +
    /// lazily-cached callee leaf pointer. Generated code holds raw pointers
    /// into this Box (stable: boxed slice, owned here, code only runs under a
    /// live Rc of this leaf).
    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    pub(crate) spec_slots: Box<[SpecSlot]>,
    /// What each of `spec_slots` holds ([`SpecSlotKind`]), parallel to it.
    /// Only a [`SpecSlotKind::Bytecode`] slot ever caches a callee LEAF in
    /// its `leaf` word, so only those are ever cleared by a walk
    /// ([`Self::bytecode_spec_slots`]); the words of other kinds are not
    /// leaf pointers and must be left alone.
    pub(crate) spec_slot_kinds: Box<[SpecSlotKind]>,
    /// The source states this leaf's code bakes an address inside (P2.1
    /// C3/C5): its own source's call-site table (a recording site's
    /// pointer) and each speculated closure source. Holding them keeps
    /// those addresses valid, and a source address unique, while the code
    /// can run. Holds no `Value`; empty unless `NEOVM_JIT_FEEDBACK` records.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "held for the baked addresses, never read")
    )]
    pub(crate) feedback_holds: Box<[std::sync::Arc<crate::emacs_core::jit::RuntimeState>]>,
    /// R2 increment B2 (AOT only): the per-site `expected` (subr/bytecode VALUE
    /// bits) array parallel to `spec_slots`, one entry per `Op::Call` spec site in
    /// slot order. AOT code loads `spec_expected_base[slot_idx]` from the sidecar
    /// instead of baking the session-specific bits; the loader ([`from_aot`]) fills
    /// it from the LIVE cell at load. Empty for JIT leaves (they bake `expected` as
    /// an `iconst`) and for AOT leaves with no armed spec site. Address-stable (a
    /// boxed slice, the sidecar's `spec_expected_base` points into it).
    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    pub(crate) spec_expected: Box<[u64]>,
    /// Whether the body registers handler frames (`condition-case`/`catch`).
    /// When set, [`call`](Self::call) truncates `ctx.condition_stack` back to
    /// the entry depth on every exit (before the specpdl unwind, exactly like
    /// `cleanup_bytecode_frame` — no stale frame may be matchable while unbind
    /// cleanups run lisp) and requires a non-null vmctx.
    pub(crate) has_handlers: bool,
    /// Whether the body reads the heap through its vmctx at an inline heap
    /// site (`compile::heap_inline`): such a leaf must never be entered with
    /// a null vmctx, which only the test adapter [`Self::call_for_test`]
    /// passes.
    pub(crate) needs_vmctx: bool,
    /// If this leaf INLINED a callee, the obarray `function_epoch` armed at compile
    /// time. The dispatch (try_run_compiled / resolve_compiled_leaf_ptr) recompiles
    /// the leaf when the epoch moves — so redefining any inlined callee re-JITs and
    /// no stale inline ever runs. `None` = no inlining (never epoch-checked).
    pub(crate) inline_epoch: Option<u64>,
    /// Whether this leaf executes a SIDE EFFECT (a call) that may precede a deopt.
    /// Such a body must NEVER rerun-from-start (STATUS_DEOPT) — only precise
    /// STATUS_DEOPT_AT resume is sound, because a rerun would re-execute the side
    /// effect. Set only by the MIR tier's calls-slice (the baseline is all-precise:
    /// every guard is STATUS_DEOPT_AT, so it never reruns after a call). Guards the
    /// null-vmctx degradation in `invoke_native` (the HOLE-3 refuse-to-rerun).
    pub(crate) has_side_effects: bool,
    /// SymIds of the callees this leaf INLINED — its precise dependency set. If any
    /// is redefined, this leaf must re-JIT; the dispatch evicts it eagerly via the
    /// INLINE_DEPS reverse map (cache.rs), and the coarse inline_epoch backstop
    /// catches it lazily regardless. Empty unless the leaf inlined something.
    /// Deliberately WIDER than the release-revalidation scope
    /// (`compile::body_bakes_redefinable_definition` → `RtCtx::release_epoch`):
    /// a fused mapping site is a cache-eviction dependency, but an in-flight
    /// map activation is GNU-exact with a call-free callback by admission,
    /// so HOF-only leaves arm no epoch.
    pub(crate) inline_deps: Box<[neovm_value::intern::SymId]>,
    /// R1a: per-leaf heap-constant relocation vector. Generated code loads each
    /// heap-object constant from `reloc_data[idx]` through a baked base pointer
    /// instead of baking the tagged heap pointer as an immediate — so the code
    /// normally holds no heap pointer (GC-traceable here, AOT-portable). A JIT
    /// inline switch may rematerialize its nonmoving static table in cold code;
    /// this vector still roots it, as it roots the directly addressed epoch.
    /// AOT always retains slot loads. Fixnums + non-heap
    /// immediates (nil/t) stay baked. Traced as a GC root while the leaf is cached.
    pub(crate) reloc_data: Box<[Value]>,
    /// R1c-sidecar: per-(thread,leaf) base-pointer block the AOT code reads to
    /// reach `reloc_data`/`deopt_spill`/`deopt_meta` (its pointer is passed as the
    /// 4th entry arg). `Some` for AOT leaves (built by [`from_aot`]); `None` for
    /// JIT leaves (their code bakes the bases as `iconst`, ignoring the 4th arg).
    /// A `Box` so its address is stable and its raw-pointer fields stay valid
    /// after the `CompiledLeaf` moves into the cache `Rc` (see [`LeafSidecar`]).
    pub(crate) sidecar: Option<Box<LeafSidecar>>,
    /// Number of leading constant slots this leaf loads THROUGH THE EXECUTING
    /// CALLEE (the 4th entry param carries `callee.constants.as_ptr()`) instead
    /// of baking: the source's `make-closure` patched prefix at compile time
    /// (`RuntimeState::patched_prefix`). 0 for a plain function, whose 4th
    /// param the JIT ignores. AOT leaves are never built for a patched source.
    pub(crate) dynamic_prefix: u32,
    /// Release-build deopt/signal counters (see [`LeafObs`]).
    pub(crate) obs: Box<LeafObs>,
    /// The `ReoptLevel` this leaf was compiled under (stamped by the cache;
    /// `Speculative` for leaves built outside it).
    pub(crate) compiled_level: crate::emacs_core::jit::ReoptLevel,
    /// Set once the cache RETIRED this leaf (`DenseCache::remove`, an OSR
    /// leaf dropped by an invalidation): it is no longer the leaf any cache
    /// entry names, but it stays allocated — a spec slot or an outer native
    /// frame may still reach it — and its reloc constants stay rooted
    /// (`cache::collect_jit_reloc_gc_roots` walks the retired list).
    /// Never cleared: a retired leaf is never cached again.
    pub(crate) retired: Cell<bool>,
    /// T1 retained by a feedback upgrade, including its reloc/feedback roots.
    /// Only this leaf's owning mutator reads/writes it; backend workers never
    /// receive the leaf. A T1' upgrade retires T1 instead of retaining it.
    pub(crate) tier1_fallback: RefCell<Option<std::rc::Rc<CompiledLeaf>>>,
    /// The entry's shape ([`LeafAbi`]): how every Rust caller passes the
    /// arguments and takes the answer. AOT and OSR leaves are always
    /// [`LeafAbi::Memory`], and so is every body with a frame of its own
    /// (`LeafAbi::for_build`): a framed entry is always a memory entry.
    pub(crate) abi: LeafAbi,
    /// How a native-to-native caller enters this body ([`EntryShape`]),
    /// decided once from `abi` and the frame facts when the leaf is built.
    pub(crate) entry_shape: EntryShape,
    /// A Rust caller's way into the register entry, for the entry's arity
    /// (`reg_abi::register_thunk_for`); never called on a memory-ABI leaf.
    pub(crate) register_thunk: super::reg_abi::RegisterThunk,
    // Field order matters for drop: `entry` points into `_backing`'s memory (the
    // JITModule's executable pages or the loaded `.so`'s code); keep `_backing`
    // alive — and dropped AFTER `entry` — as long as the handle exists.
    pub(crate) entry: *const u8,
    pub(crate) _backing: LeafBacking,
}

static_assertions::assert_not_impl_any!(CompiledLeaf: Send, Sync);

/// Owner observer for the live-frame pin. Records a last-owner drop while
/// native code is still on this thread. The counter is the assertion; this
/// destructor does not catch or raise a panic.
#[cfg(test)]
impl Drop for CompiledLeaf {
    fn drop(&mut self) {
        super::super::cache::note_compiled_leaf_drop_for_test();
    }
}

/// How a native-to-native caller that owns the frame bookkeeping (the spec
/// shim, `cache::run_resolved_leaf_native`) enters a leaf: one byte decided
/// when the leaf is built, so the hot memory-ABI entry is one compare, and
/// no caller matches on the ABI per call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum EntryShape {
    /// Frameless ([`CompiledLeaf::direct_call_eligible`]) with the memory
    /// ABI: the raw entry, called in line
    /// ([`CompiledLeaf::entry_call_raw_memory`]).
    RawMemory = 0,
    /// Frameless with the register ABI: the raw entry, called out of line
    /// ([`CompiledLeaf::entry_call_raw_register`]).
    RawRegister = 1,
    /// Binding/inline activation floors, handler frames or an AOT sidecar:
    /// run under its own `invoke_native` frame. Always the memory ABI (`LeafAbi::for_build`).
    Framed = 2,
}

/// Whether a body makes dynamic bindings or saves state its frame exit
/// restores (`CompiledLeaf::has_binds`).
pub(crate) fn body_has_binds(ops: &[Op]) -> bool {
    ops.iter().any(|o| {
        matches!(
            o,
            Op::VarBind(_)
                | Op::Unbind(_)
                | Op::SaveCurrentBuffer
                | Op::SaveExcursion
                | Op::SaveRestriction
                | Op::UnwindProtectPop
        )
    })
}

/// Whether a body registers handler frames (`CompiledLeaf::has_handlers`).
pub(crate) fn body_has_handlers(ops: &[Op]) -> bool {
    ops.iter().any(|o| {
        matches!(
            o,
            Op::PushConditionCase(_) | Op::PushConditionCaseRaw(_) | Op::PushCatch(_)
        )
    })
}

impl EntryShape {
    /// The shape of a leaf with `abi` and these frame facts.
    #[doc(hidden)]
    pub fn of(abi: LeafAbi, has_binds: bool, has_handlers: bool, has_sidecar: bool) -> Self {
        let framed = has_binds || has_handlers || has_sidecar;
        match abi {
            LeafAbi::Memory if framed => EntryShape::Framed,
            LeafAbi::Memory => EntryShape::RawMemory,
            LeafAbi::Register { .. } => {
                assert!(!framed, "a framed body keeps the memory ABI");
                EntryShape::RawRegister
            }
        }
    }
}

impl core::fmt::Debug for CompiledLeaf {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        // `JITModule` is not `Debug`; show only the entry pointer + arity.
        f.debug_struct("CompiledLeaf")
            .field("arity", &self.arity)
            .field("entry", &self.entry)
            .finish_non_exhaustive()
    }
}

/// Outcome of executing a compiled function.
#[derive(Debug, PartialEq, Eq)]
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
pub(crate) enum NativeRun {
    /// Native code produced a result (the raw tagged [`Value`] bits).
    Ok(usize),
    /// A speculation guard failed. The poisoning analysis guarantees no side
    /// effect (no runtime call) ran before any guard, so the caller can safely
    /// rerun the body on the Tier-0 interpreter. (Also the null-vmctx mapping
    /// of a precise deopt: shim-free bodies are side-effect-free by
    /// construction, so rerun-from-start stays sound for them.)
    Deopt,
    /// A guard failed at a precise bytecode pc with the live operand stack
    /// and frame state captured — resume the Tier-0 interpreter MID-FUNCTION
    /// via `Vm::run_resumed_frame`. Boxed: the payload is exceptional-path
    /// only, and carrying it inline made every hot `Ok` return move an
    /// ~88-byte enum through three call boundaries.
    DeoptAt(Box<DeoptResume>),
    /// A runtime call inside the body raised a non-local `Flow` (signal/throw);
    /// take it with [`take_pending_flow`] and propagate it.
    Signal,
}

/// Payload of [`NativeRun::DeoptAt`]. The native call performed NO frame
/// unwind: `binds` (pre-push specpdl depths, this frame's JIT bind-stack
/// segment) and the `handlers` condition frames remain registered and
/// their ownership transfers to the resumed frame, which unwinds to
/// `spec_base`/`cond_base` (the native frame's entry bases) on exit.
#[derive(Debug, PartialEq, Eq)]
pub struct DeoptResume {
    pub pc: usize,
    pub stack: Vec<Value>,
    pub handlers: usize,
    pub binds: Vec<usize>,
    pub spec_base: usize,
    pub(crate) cond_base: usize,
    /// The cause the cold block stored in [`DeoptCells::reason`], if any
    /// (the deopt hook classifies from the op otherwise).
    pub(crate) cause: Option<crate::emacs_core::jit::reopt::DeoptCause>,
    /// The inlined-frame chain the cold block stored in
    /// [`DeoptCells::chain`]; `None` for a single-frame deopt.
    pub(crate) chain: Option<u32>,
    /// Per-mutator owned readback; seed every frame before any Lisp safepoint.
    pub(crate) inlined: Option<Box<super::super::vframe::InlinedResume>>,
}

const _: () = {
    // The hot-path contract this Box exists for: a NativeRun return must
    // stay two words.
    assert!(std::mem::size_of::<NativeRun>() <= 16);
};

impl CompiledLeaf {
    /// The number of fixed slots the native code reads (see the field doc).
    pub fn arity(&self) -> usize {
        self.arity
    }

    /// The tier that produced this leaf (see [`LeafTier`]).
    #[doc(hidden)]
    pub(crate) fn tier(&self) -> LeafTier {
        self.tier
    }

    /// The obarray `function_epoch` this leaf's inlining was armed at (`None` if it
    /// inlined nothing). The dispatch recompiles when the live epoch differs.
    #[doc(hidden)]
    pub fn inline_epoch(&self) -> Option<u64> {
        self.inline_epoch
    }

    /// The heap-object constants this leaf loads through its reloc vector (R1a).
    /// GC-traced as roots while the leaf is cached so the values stay live
    /// independent of the source function (mandatory once an AOT leaf outlives it).
    #[doc(hidden)]
    pub fn reloc_values(&self) -> &[Value] {
        &self.reloc_data
    }

    /// Construct a `CompiledLeaf` from a LOADED AOT unit (R1c-5).
    ///
    /// `entry` is the `dlsym`'d native entry pointing into `backing`'s `.so`
    /// (which the leaf keeps mapped via the `Arc<LoadedUnit>`); `meta` carries
    /// the lambda-list + frame flags + deopt sizing recovered from the unit's
    /// descriptor; `reloc_data` is the FRESH reloc-const vector rebuilt against
    /// the live heap (R1c-3) — already allocated-black + the caller's to root
    /// (R1c-8, via the COMPILED-walking `collect_jit_reloc_gc_roots`). The deopt
    /// buffers are allocated here, per-thread (the spec's per-thread-sidecar
    /// invariant), sized by `meta.max_depth`.
    ///
    /// SAFETY: `entry` must be the real native entry for this leaf's ABI inside
    /// `backing`'s loaded library, and `backing` must outlive every call — both
    /// guaranteed by the loader (`aot::try_load_leaf`), which verifies the
    /// ABI_TAG and dlsym's `entry` out of the same unit it stores in `backing`.
    ///
    /// R2 increment B2 — `spec_sites` (from the descriptor's spec-section, in slot
    /// order) is RE-CLASSIFIED against `obarray` (the LIVE cell at load): a site is
    /// ARMED only when re-running the same classification (`get_bytecode_data` for
    /// Bytecode, else `subr_spec_kind`) on the live binding yields the SAME
    /// discriminant baked into the code (`site.kind_disc`); otherwise it is left
    /// DISARMED (`SPEC_EPOCH_DISARMED`), so the shims' baked-kind fast paths never
    /// run against a re-aliased callee. `expected` comes from the live cell (never
    /// encoded); redefinition is handled at run time by the per-site epoch guard
    /// exactly like a fresh JIT compile. A `None` obarray (test/testkit load) leaves
    /// every site DISARMED.
    #[doc(hidden)]
    pub(crate) unsafe fn from_aot(
        entry: *const u8,
        backing: std::sync::Arc<LoadedUnit>,
        meta: AotLeafMeta,
        reloc_data: Box<[Value]>,
        spec_sites: &[super::super::aot::AotSpecSite],
        obarray: Option<&Obarray>,
    ) -> Self {
        let deopt_spill: Box<[core::cell::Cell<i64>]> = if meta.has_precise_deopt {
            (0..meta.max_depth)
                .map(|_| core::cell::Cell::new(0))
                .collect()
        } else {
            Box::from([])
        };
        let deopt_meta = Box::new(DeoptCells::new());
        // RE-CLASSIFY each `Op::Call` spec site against the LIVE obarray cell and
        // ARM (epoch = live function_epoch, expected = live cell bits) ONLY when the
        // live re-classification matches the baked discriminant; else DISARM. This
        // is the cross-session-soundness crux — a callee re-aliased to a different
        // kind (e.g. `recordp` rebound off `PredRecordp`) DISARMS rather than running
        // the wrong baked op. Built BEFORE the sidecar so the bases point at the
        // FINAL boxes (move-stable, like reloc_data / deopt_spill).
        let n_spec = spec_sites.len();
        let mut spec_slots_vec: Vec<SpecSlot> = Vec::with_capacity(n_spec);
        let mut spec_expected_vec: Vec<u64> = Vec::with_capacity(n_spec);
        for site in spec_sites {
            let (epoch, expected, armed_sym) = 'arm: {
                // No live obarray (test/testkit) → can't re-classify → DISARM.
                let Some(ob) = obarray else {
                    break 'arm (SPEC_EPOCH_DISARMED, 0, None);
                };
                // Recover the callee SymId from the leaf's OWN reloc vector (the same
                // symbol the code loads via `materialize_op_sym_id`).
                let Some(sym_id) = reloc_data
                    .get(site.callee_reloc_idx as usize)
                    .and_then(|v| v.as_bare_symbol_id())
                else {
                    break 'arm (SPEC_EPOCH_DISARMED, 0, None);
                };
                // The LIVE binding at load. A now-unbound symbol → DISARM.
                let Some(cell) = ob.symbol_function_id(sym_id) else {
                    break 'arm (SPEC_EPOCH_DISARMED, 0, None);
                };
                // RE-CLASSIFY exactly as `find_spec_sites` did (Bytecode fast-path,
                // else the fixed-arity/Many subr classifier at the SAME nargs).
                let live_disc = if cell.is_bytecode() {
                    SpecCalleeKind::Bytecode.to_spec_disc()
                } else {
                    subr_spec_kind(cell, sym_id, site.nargs as usize).and_then(|k| k.to_spec_disc())
                };
                // ARM only on an EXACT discriminant match (never "builtin+arity").
                if live_disc == Some(site.kind_disc) {
                    (ob.function_epoch(), cell.bits() as u64, Some(sym_id))
                } else {
                    (SPEC_EPOCH_DISARMED, 0, None)
                }
            };
            // Build the slot through the SAME constructor the JIT builder uses
            // (`SpecSlot::for_site`): a loader-ARMED
            // `SubrGeneral` site gets its binding words (`bind_subr`: the
            // expected subr in `leaf`, the site symbol in `direct_consts`)
            // exactly like a JIT-compiled site. That word pair is the in-band
            // `SpecSlotKind::Subr` witness (`holds_subr_binding`) the
            // screened-entry cache's write asserts and the Bcall trampoline's
            // re-arm reads; before this, an AOT-armed subr site had an empty
            // slot and `neovm_jit_call_subr_spec`'s first fast call wrote the
            // cache onto a slot with no binding words (the cross-session
            // `recordp`/`consp` selftest's `cache on a subr site's slot`).
            // A disarmed site (or a kind without binding words) starts empty
            // as before: SPEC_EPOCH_DISARMED never re-arms, and nothing that
            // needs the binding words can reach it.
            let slot = match (SpecCalleeKind::from_spec_disc(site.kind_disc), armed_sym) {
                (Some(kind), Some(sym)) => SpecSlot::for_site(kind, epoch, sym.to_raw(), expected),
                _ => SpecSlot::at_epoch(epoch),
            };
            spec_slots_vec.push(slot);
            spec_expected_vec.push(expected);
        }
        let spec_slots: Box<[SpecSlot]> = spec_slots_vec.into_boxed_slice();
        let spec_expected: Box<[u64]> = spec_expected_vec.into_boxed_slice();
        // A disc no kind carries leaves the slot disarmed above; a subr
        // slot kind keeps it out of the leaf walks.
        let spec_slot_kinds: Box<[SpecSlotKind]> = spec_sites
            .iter()
            .map(|site| {
                SpecCalleeKind::from_spec_disc(site.kind_disc)
                    .map_or(SpecSlotKind::Subr, SpecCalleeKind::slot_kind)
            })
            .collect();
        // Build the sidecar from the FINAL boxes (move-stability: a Box's heap
        // pointee does not move when the owning CompiledLeaf moves into Rc::new,
        // and these boxes are never reallocated for the leaf's life — only the
        // Cells inside are mutated in place). The AOT code reads its bases from
        // here via the 4th entry arg. `reloc_base` is null when there are no heap
        // consts (empty box); the lowering only emits a reloc load when the body
        // has a heap Const, so a null base is never dereferenced. The two spec
        // bases are null when the leaf has no armed spec site (empty box); the
        // lowering only emits a spec-array load at an `Op::Call` spec site.
        let sidecar = Box::new(LeafSidecar {
            reloc_base: if reloc_data.is_empty() {
                core::ptr::null()
            } else {
                reloc_data.as_ptr()
            },
            spill_base: deopt_spill.as_ptr(),
            meta_pc: &deopt_meta.pc as *const core::cell::Cell<i64>,
            meta_depth: &deopt_meta.depth as *const core::cell::Cell<i64>,
            meta_handlers: &deopt_meta.handlers as *const core::cell::Cell<i64>,
            spec_slot_base: if spec_slots.is_empty() {
                core::ptr::null()
            } else {
                spec_slots.as_ptr()
            },
            spec_expected_base: if spec_expected.is_empty() {
                core::ptr::null()
            } else {
                spec_expected.as_ptr()
            },
        });
        CompiledLeaf {
            tier: LeafTier::Aot,
            regalloc: super::lowering::RegallocChoice::Full,
            profit_gate_bypassed: false,
            call_heavy: false,
            clif_insts: 0,
            clif_blocks: 0,
            arity: meta.arity,
            frame_bytes: 0,
            required: meta.required,
            has_rest: meta.has_rest,
            pure_nargs_mask: PureNargsMask::EMPTY,
            has_binds: meta.has_binds,
            has_handlers: meta.has_handlers,
            // AOT code never inlines heap sites (their offsets are JIT-only).
            needs_vmctx: false,
            // AOT leaves never inline (no epoch staleness; never re-JIT'd).
            inline_epoch: None,
            has_side_effects: meta.has_side_effects,
            inline_deps: Box::from([]),
            spec_slots,
            spec_expected,
            deopt_spill,
            deopt_meta,
            chains: Box::from([]),
            reloc_data,
            sidecar: Some(sidecar),
            dynamic_prefix: 0,
            // AOT code never carries the entry counter.
            obs: LeafObs::new(false),
            compiled_level: crate::emacs_core::jit::ReoptLevel::Speculative,
            retired: Cell::new(false),
            tier1_fallback: RefCell::new(None),
            spec_slot_kinds,
            feedback_holds: Box::from([]),
            abi: LeafAbi::Memory,
            // The sidecar makes every AOT leaf framed.
            entry_shape: EntryShape::Framed,
            register_thunk: super::reg_abi::register_thunk_for(LeafAbi::Memory),
            entry,
            _backing: LeafBacking::Aot(backing),
        }
    }

    /// The SymIds of the callees this leaf inlined (its precise dependency set).
    #[doc(hidden)]
    pub fn inline_deps(&self) -> &[neovm_value::intern::SymId] {
        &self.inline_deps
    }

    /// Clear each of this leaf's BYTECODE-kind spec slots whose cached callee
    /// leaf is `dead`; returns how many. A slot cleared while a call through
    /// it is in flight is harmless: the shim already loaded the pointer and
    /// `dead` stays allocated (retired). The next call re-resolves the callee
    /// through the cache (`call_spec_slow`). Slots of other kinds are skipped:
    /// their words are not leaf pointers (see `spec_slot_kinds`).
    #[doc(hidden)]
    pub fn unlink_spec_slots_to(&self, dead: *const CompiledLeaf) -> usize {
        let mut cleared = 0;
        for slot in self.bytecode_spec_slots() {
            if slot.leaf_ptr() == dead {
                slot.clear_leaf();
                cleared += 1;
            }
        }
        // A closure source slot's direct entry into the dead leaf.
        for slot in self.source_spec_slots() {
            if slot.leaf_ptr() == dead {
                slot.clear_source();
                cleared += 1;
            }
        }
        cleared
    }

    /// Clear every armed bytecode and source spec slot in this leaf (invoked on
    /// the cold bytecode-constants-mutation invalidation path so neither named
    /// nor source direct-call slots can jump into stale baked constants).
    #[cold]
    pub fn clear_all_spec_slots(&self) {
        for slot in self.bytecode_spec_slots() {
            slot.clear_leaf();
        }
        for slot in self.source_spec_slots() {
            slot.clear_source();
        }
    }

    /// Whether this leaf's code is backed by a loaded AOT `.so` (vs the JIT's
    /// `JITModule`). Test/diagnostic aid for proving the AOT cache path engaged.
    #[doc(hidden)]
    pub fn is_aot_backed(&self) -> bool {
        matches!(self._backing, LeafBacking::Aot(_))
    }

    /// Whether a call with `n` arguments is valid for this function's lambda
    /// list — the same predicate the interpreter's `run_frame` arity check
    /// applies before signaling `wrong-number-of-arguments`.
    #[inline(always)]
    pub fn accepts(&self, n: usize) -> bool {
        let nonrest = self.arity - usize::from(self.has_rest);
        self.required <= n && (self.has_rest || n <= nonrest)
    }

    /// Execute the compiled function with `args` (which must satisfy
    /// [`accepts`](Self::accepts)).
    ///
    /// The argument list is normalized to the native frame exactly as the
    /// interpreter's `run_frame` seeds it: missing `&optional` slots are
    /// nil-padded, and with `&rest` the surplus arguments become a fresh list in
    /// the final slot (allocated here, before entering native code; the caller's
    /// rooting of `args` covers the elements, as it does for `run_frame`).
    ///
    /// `vmctx` is the `*mut Context` runtime-call shims re-enter through. It may
    /// be null **only** when the body performs no runtime re-entry (it contains
    /// no `Call`); allocation (`cons`) uses the thread-local heap and tolerates
    /// a null vmctx too.
    /// # Safety
    /// `vmctx` must be null (only for bodies performing no runtime re-entry)
    /// or point to the dormant owner-thread [`Context`] alive for the call.
    #[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
    pub(crate) unsafe fn call(&self, vmctx: *mut u8, args: &[Value]) -> NativeRun {
        // SAFETY: caller guarantees `vmctx`, `args`/`args_ptr`, and `consts` satisfy this leaf's native ABI contract.
        unsafe { self.call_consts(vmctx, core::ptr::null(), args) }
    }

    /// [`call`](Self::call) with the executing callee's constant base
    /// (`callee.constants.as_ptr()`), REQUIRED when `dynamic_prefix > 0`:
    /// the leaf loads the `make-closure`-patched slots through it. Null is
    /// accepted only for an unpatched leaf (the JIT ignores the param then).
    ///
    /// # Safety
    /// `vmctx` must satisfy [`Self::call`], and `consts` must be null (for
    /// unpatched leaves) or point to the executing callee's constant table.
    #[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
    pub(crate) unsafe fn call_consts(
        &self,
        vmctx: *mut u8,
        consts: *const Value,
        args: &[Value],
    ) -> NativeRun {
        debug_assert!(self.accepts(args.len()), "compiled call arity mismatch");
        // Copy the argument bits into a contiguous i64 buffer for the native
        // ABI (no heap alloc for the common <= 8 args). A `Value` is an opaque
        // tagged word here; its `usize` bits ride unchanged in an `i64` slot.
        let nonrest = self.arity - usize::from(self.has_rest);
        let mut arg_bits: SmallVec<[i64; 8]> =
            args.iter().take(nonrest).map(|v| v.bits() as i64).collect();
        // Nil-pad missing &optional parameters.
        while arg_bits.len() < nonrest {
            arg_bits.push(Value::NIL.bits() as i64);
        }
        if self.has_rest {
            let rest = if args.len() > nonrest {
                Value::list_from_slice(&args[nonrest..])
            } else {
                Value::NIL
            };
            arg_bits.push(rest.bits() as i64);
        }
        // SAFETY: caller guarantees `vmctx`, `args`/`args_ptr`, and `consts` satisfy this leaf's native ABI contract.
        unsafe { self.invoke_native(vmctx, arg_bits.as_ptr(), consts) }
    }

    /// Whether a call with `nargs` arguments needs NO argument normalization
    /// (no `&optional` nil-padding, no `&rest` list construction) — the
    /// native-to-native pre-marshaled fast path applies only then.
    #[doc(hidden)]
    pub fn is_pure_passthrough(&self, nargs: usize) -> bool {
        !self.has_rest && nargs == self.arity
    }

    /// Whether the body may run WITHOUT its own [`invoke_native`] frame,
    /// called directly from the caller leaf's extent: it needs no binding or
    /// inline activation floor and no handler frames (nothing for the
    /// wrapper's parity unwinds to restore) and reads no sidecar (JIT leaf). Such a body
    /// behaves exactly like any runtime shim the caller invokes: a contained
    /// panic in ITS shims heals against the caller's published leaf bases —
    /// the caller's extent — which is correct because with no handler frames
    /// nothing inside it can catch, so every non-OK exit leaves the caller
    /// too. The pending-root-sweep floor is likewise swept at the caller's
    /// exit (the callee's entry floor is >= the caller's).
    #[doc(hidden)]
    pub fn direct_call_eligible(&self) -> bool {
        !self.has_binds && !self.has_handlers && self.sidecar.is_none()
    }

    /// Raw native entry invocation for a frameless memory-ABI body
    /// ([`EntryShape::RawMemory`]): no bases snapshot, no
    /// `CURRENT_LEAF_BASES` publish, no bind/handler frame bookkeeping — the
    /// caller owns all of that (its own `invoke_native` published its bases;
    /// this callee runs inside that extent). An outermost call through
    /// `run_armed_leaf` publishes the live tag around this entry when the
    /// cell is outside; this entry still does not. The caller must route non-OK
    /// statuses through the same machinery `invoke_native` would (see
    /// `run_resolved_leaf_native`). `consts` is the executing callee's
    /// constant base (see [`call_consts`](Self::call_consts)).
    ///
    /// In line in its callers (the spec shim's fast path and
    /// `run_resolved_leaf_native`): out of line it cost every native call a
    /// frame of its own. The register-ABI twin is
    /// [`Self::entry_call_raw_register`]; the callers choose by a test they
    /// make anyway ([`EntryShape`], the spec slot's key flags).
    ///
    /// SAFETY: same contract as [`Self::call_premarshaled_consts`] — `args_ptr`
    /// addresses `self.arity` live tagged words, `vmctx` is the dormant
    /// seam Context.
    #[inline(always)]
    #[doc(hidden)]
    pub unsafe fn entry_call_raw_memory(
        &self,
        vmctx: *mut u8,
        consts: *const Value,
        args_ptr: *const i64,
        out: &mut i64,
    ) -> i64 {
        debug_assert_eq!(self.entry_shape, EntryShape::RawMemory);
        // Raw entries bypass invoke_native_frame. Test witnesses still need
        // their exact native extent, including optimized test binaries: a
        // release workspace test build compiles this LIB without `cfg(test)`
        // but with `test-support`, so that feature must keep the guard (the
        // cache-side counter and its reader use the same gate; see the CFG
        // CONTRACT at `jit::cache::NATIVE_DEPTH`).
        #[cfg(any(test, debug_assertions, feature = "test-support"))]
        let _native_depth = super::super::cache::NativeDepthGuard::enter();
        debug_assert!(
            self.dynamic_prefix == 0 || !consts.is_null(),
            "a dynamic-prefix leaf needs the callee's constant base"
        );
        // SAFETY: `entry` is finalized native code with the 4-param entry ABI
        // (see `invoke_native`); a JIT leaf reads the 4th param only as its
        // callee constant base, and only when it has a dynamic prefix.
        unsafe {
            let f: extern "C" fn(*mut u8, *const i64, *mut i64, *const LeafSidecar) -> i64 =
                core::mem::transmute(self.entry);
            f(
                vmctx,
                args_ptr,
                out as *mut i64,
                consts as *const LeafSidecar,
            )
        }
    }

    /// [`Self::entry_call_raw_memory`] for a frameless register-ABI body
    /// ([`EntryShape::RawRegister`]): the arguments go in registers and the
    /// answer comes back in two, `aux` being the constant base (with or
    /// without the spec slot's key flags: the thunk strips them). One
    /// indirect call through the arity's thunk, chosen when the leaf was
    /// built, which tail-calls the body.
    ///
    /// SAFETY: as [`Self::entry_call_raw_memory`].
    #[inline(always)]
    #[doc(hidden)]
    pub(crate) unsafe fn entry_call_raw_register(
        &self,
        vmctx: *mut u8,
        consts: *const Value,
        args_ptr: *const i64,
    ) -> super::reg_abi::NativeRet {
        debug_assert_eq!(self.entry_shape, EntryShape::RawRegister);
        // Raw entries bypass invoke_native_frame. Test witnesses still need
        // their exact native extent, including optimized test binaries: a
        // release workspace test build compiles this LIB without `cfg(test)`
        // but with `test-support`, so that feature must keep the guard (the
        // cache-side counter and its reader use the same gate; see the CFG
        // CONTRACT at `jit::cache::NATIVE_DEPTH`).
        #[cfg(any(test, debug_assertions, feature = "test-support"))]
        let _native_depth = super::super::cache::NativeDepthGuard::enter();
        // SAFETY: the thunk of the entry's arity, and `args_ptr` addresses
        // that many words (the contract above).
        unsafe { (self.register_thunk)(self.entry, vmctx, consts.cast(), args_ptr) }
    }

    /// The raw entry of a frameless body of either ABI
    /// ([`Self::direct_call_eligible`]), for the tests: the result bits
    /// through `out`, the status returned.
    ///
    /// SAFETY: as [`Self::entry_call_raw_memory`].
    /// Crate-private under test-support so a core build can reach it through
    /// the authority fence. `EntryShape` stays pub(crate).
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub(crate) unsafe fn entry_call_raw_consts(
        &self,
        vmctx: *mut u8,
        consts: *const Value,
        args_ptr: *const i64,
        out: &mut i64,
    ) -> i64 {
        match self.entry_shape {
            // SAFETY: the caller's contract.
            EntryShape::RawMemory => unsafe {
                self.entry_call_raw_memory(vmctx, consts, args_ptr, out)
            },
            EntryShape::RawRegister => {
                // SAFETY: the caller's contract.
                let ret = unsafe { self.entry_call_raw_register(vmctx, consts, args_ptr) };
                *out = ret.value;
                ret.status
            }
            EntryShape::Framed => unreachable!("a framed body has no raw entry"),
        }
    }

    /// Rerun-from-start soundness assert for a direct-call STATUS_DEOPT (the
    /// same defensive rule `invoke_native` applies).
    #[doc(hidden)]
    pub fn assert_rerunnable(&self) {
        assert!(
            !self.has_side_effects,
            "side-effecting JIT leaf must use precise deopt, not rerun-from-start"
        );
    }

    /// [`call_premarshaled_consts`](Self::call_premarshaled_consts) for an
    /// unpatched leaf (null constant base); only the JIT tests call it.
    /// # Safety
    /// `vmctx` must point to the dormant owner-thread [`Context`], and
    /// `args_ptr` must address `self.arity` valid tagged words.
    #[cfg(test)]
    #[doc(hidden)]
    pub(crate) unsafe fn call_premarshaled(
        &self,
        vmctx: *mut u8,
        args_ptr: *const i64,
    ) -> NativeRun {
        debug_assert!(!vmctx.is_null(), "native-to-native requires a Context");
        // SAFETY: caller guarantees `vmctx`, `args`/`args_ptr`, and `consts` satisfy this leaf's native ABI contract.
        unsafe { self.invoke_native(vmctx, args_ptr, core::ptr::null()) }
    }

    /// Native-to-native fast path: invoke the body with `args_ptr` addressing
    /// EXACTLY `self.arity` pre-marshaled argument words (the caller's native
    /// call-args slot) and `consts` the executing callee's constant base (see
    /// [`call_consts`](Self::call_consts)). Valid only when
    /// [`is_pure_passthrough`](Self::is_pure_passthrough)
    /// holds for the call's argument count — no nil-pad / rest-list step. Skips
    /// the `LispArgVec` build and the `arg_bits` re-marshal that [`call`](Self::call)
    /// pays, which is the per-call cost that dominates call-heavy compiled code.
    ///
    /// # Safety
    /// `vmctx` must point to the dormant owner-thread [`Context`], `consts`
    /// must point to the callee's constant table when `dynamic_prefix > 0`, and
    /// `args_ptr` must address `self.arity` valid tagged words that stay live
    /// until the native entry reads them.
    ///
    /// For a FRAMED body ([`EntryShape::Framed`]: the spec shim's and
    /// `run_resolved_leaf_native`'s framed halves), which always has the
    /// memory ABI (`LeafAbi::for_build`), so it runs the memory entry with no
    /// ABI test.
    #[doc(hidden)]
    pub(crate) unsafe fn call_premarshaled_consts(
        &self,
        vmctx: *mut u8,
        consts: *const Value,
        args_ptr: *const i64,
    ) -> NativeRun {
        debug_assert!(!vmctx.is_null(), "native-to-native requires a Context");
        debug_assert_eq!(self.entry_shape, EntryShape::Framed);
        // SAFETY: caller guarantees `vmctx`, `args`/`args_ptr`, and `consts` satisfy this leaf's native ABI contract.
        unsafe { self.invoke_native_frame::<false, false>(vmctx, args_ptr, consts, None) }
    }

    /// The post-marshaling tail shared by [`call`](Self::call) and
    /// [`call_premarshaled_consts`](Self::call_premarshaled_consts): invoke the native entry
    /// with `args_ptr` (exactly `self.arity` words) and handle the `STATUS_*`
    /// outcome — precise-deopt capture (no frame unwind, ownership transfers to
    /// the resumed interpreter frame) or the `cleanup_bytecode_frame`-parity
    /// frame unwind on a normal/signal exit.
    ///
    /// The entry's ABI picks the specialization; the framed callers, whose
    /// bodies always have the memory ABI, skip the test
    /// ([`call_premarshaled_consts`](Self::call_premarshaled_consts)).
    ///
    /// # Safety
    /// `vmctx`, `args_ptr`, and `consts` must satisfy [`Self::invoke_native_frame`].
    #[inline(always)]
    #[doc(hidden)]
    pub(crate) unsafe fn invoke_native(
        &self,
        vmctx: *mut u8,
        args_ptr: *const i64,
        consts: *const Value,
    ) -> NativeRun {
        match self.abi {
            // SAFETY: caller guarantees `vmctx`, `args`/`args_ptr`, and `consts` satisfy this leaf's native ABI contract.
            LeafAbi::Memory => unsafe {
                self.invoke_native_frame::<false, false>(vmctx, args_ptr, consts, None)
            },
            // SAFETY: caller guarantees `vmctx`, `args`/`args_ptr`, and `consts` satisfy this leaf's native ABI contract.
            LeafAbi::Register { .. } => unsafe {
                self.invoke_native_frame::<false, true>(vmctx, args_ptr, consts, None)
            },
        }
    }

    /// Enter at an OSR header with an interpreter-owned binding segment already
    /// appended to `jit_bind_stack`. The suspended VM retains final frame cleanup;
    /// native exit cleans only to the transfer's specpdl depth. Precise deopt
    /// returns the evolved segment without unwinding it.
    ///
    /// # Safety
    /// `vmctx`, `args_ptr`, and `consts` must satisfy [`Self::invoke_native_frame`].
    #[inline]
    #[doc(hidden)]
    pub(crate) unsafe fn invoke_osr(
        &self,
        vmctx: *mut u8,
        args_ptr: *const i64,
        consts: *const Value,
        bind_frame: Option<(usize, usize)>,
    ) -> NativeRun {
        // An OSR entry always has the memory ABI (`LeafAbi::for_build`).
        // SAFETY: caller guarantees `vmctx`, `args`/`args_ptr`, and `consts` satisfy this leaf's native ABI contract.
        unsafe { self.invoke_native_frame::<true, false>(vmctx, args_ptr, consts, bind_frame) }
    }

    // Separate specializations keep OSR frame selection out of ordinary native
    // calls. Only the cold OSR entry supplies a borrowed binding segment.
    // `REGISTER` is the entry's ABI, fixed per specialization so a memory
    // entry makes no ABI test.
    /// # Safety
    /// `vmctx` must be null (only for bodies needing no Context) or point to the
    /// dormant owner-thread [`Context`], `args_ptr` must address `self.arity`
    /// valid tagged words, and `consts` must be valid when `dynamic_prefix > 0`.
    #[doc(hidden)]
    pub(crate) unsafe fn invoke_native_frame<const OSR: bool, const REGISTER: bool>(
        &self,
        vmctx: *mut u8,
        args_ptr: *const i64,
        consts: *const Value,
        osr_bind_frame: Option<(usize, usize)>,
    ) -> NativeRun {
        debug_assert_eq!(
            matches!(self.abi, LeafAbi::Register { .. }),
            REGISTER,
            "the specialization is the entry's ABI"
        );
        debug_assert!(
            self.dynamic_prefix == 0 || !consts.is_null(),
            "a dynamic-prefix leaf needs the callee's constant base"
        );
        let mut out: i64 = 0;
        // SAFETY: `entry` is finalized native code with ABI
        // `extern "C" fn(vmctx: *mut u8, args: *const i64, out: *mut i64) -> i64`
        // (built in `lower_leaf`): it reads `self.arity` words from `args`,
        // writes the result bits through `out` and returns STATUS_OK, or returns
        // STATUS_DEOPT/STATUS_SIGNAL without touching `out`. `_module` keeps the
        // code mapped for `&self`; `arg_bits` and `out` outlive the call; for
        // arity 0 `args` is never read; `vmctx` is only dereferenced inside the
        // call shim under its own documented contract.
        // Frame-unwind bookkeeping for dynamic bindings: record the entry
        // specpdl depth and this frame's bind-stack segment base, and restore
        // both on normal/signal exit. Precise deopt instead returns the live
        // segment without unwinding. OSR supplies the segment base from BEFORE
        // borrowing interpreter bindings, retaining the transfer's specpdl depth
        // as the cleanup limit; the suspended VM owns final frame cleanup.
        let bind_frame = if OSR {
            osr_bind_frame
        } else if self.has_binds {
            debug_assert!(!vmctx.is_null(), "binding bodies require a Context");
            // SAFETY: the vmctx contract (dormant seam-provided Context); only
            // a length read here.
            let spec_base = unsafe { (*(vmctx as *const Context)).specpdl.len() };
            let stack_base = unsafe { (*(vmctx as *const Context)).jit_bind_stack.len() };
            Some((spec_base, stack_base))
        } else {
            None
        };
        debug_assert!(
            !(self.needs_vmctx && vmctx.is_null()),
            "a body with inline heap sites reads the heap through its vmctx"
        );
        // One heap: inline sites allocate into and test the barrier window of
        // the vmctx's heap, while the shims they fall back to use the
        // thread's installed one.
        #[cfg(debug_assertions)]
        if self.needs_vmctx && !vmctx.is_null() {
            // SAFETY: the vmctx contract (a live Context); an identity read.
            let heap = unsafe {
                (*(vmctx as *const Context))
                    .tagged_heap
                    .tagged_heap_identity()
            };
            debug_assert_eq!(
                neovm_value::tagged::gc::current_tagged_heap_identity(),
                Some(heap),
                "a leaf with inline heap sites entered with a Context whose heap is not \
                 the installed one"
            );
        }
        let cond_base = if self.has_handlers {
            debug_assert!(!vmctx.is_null(), "handler bodies require a Context");
            // SAFETY: as above — only a length read.
            Some(unsafe { (*(vmctx as *const Context)).condition_stack_len() })
        } else {
            None
        };
        // Leaf-entry bases for contained-shim-panic healing: recorded once
        // per native call (length/scalar reads) and published until this
        // function returns, including the cold tail and unwind. The healing
        // points — the match shim and the exit path below — restore against
        // THIS leaf's entry. Nested dispatch replaces the word through its
        // own `invoke_native_frame` and that guard restores this frame. A
        // Lisp unwind form that calls another leaf takes that path. A
        // callee's contained panic never reaches us as a panic (its
        // dispatcher materializes it into an ordinary `Err(Flow)`).
        // A null vmctx has no snapshot; the publish below records the live
        // tag, not outside.
        let bases = if vmctx.is_null() {
            None
        } else {
            // SAFETY: as above — length/scalar reads only.
            Some(JitLeafBases {
                snap: unsafe { (*(vmctx as *const Context)).module_boundary_snapshot() },
            })
        };
        // `bases` is declared first so `_published` drops while the
        // frame-resident snapshot is still alive. Only this site maps a
        // missing pointer to the live tag. `NativeExtent::bases` still
        // returns `None` for that tag.
        let bases_ptr = bases.as_ref().map(std::ptr::NonNull::from);
        // SAFETY: `bases` lives on this frame and outlives `_published` (even on unwind).
        let _published = unsafe { super::shims::publish_leaf_bases(bases_ptr) };
        // R1c-sidecar: the unified 4-param entry ABI. AOT code reads its
        // per-thread bases from `sidecar`; JIT code declares the param but never
        // reads it (its bases are baked `iconst`s), so `null` is safe for JIT.
        // Passing the leaf's OWN sidecar from `&self` makes the base resolution
        // per-frame → reentrancy-safe (a nested call carries the callee's sidecar,
        // not this one).
        // 4th entry param: the AOT sidecar, or — for a JIT leaf — the executing
        // callee's constant base (read only by a dynamic-prefix leaf).
        let sidecar = match &self.sidecar {
            Some(b) => {
                super::super::aot::retier::entry(&self.obs);
                &**b as *const LeafSidecar
            }
            None => consts as *const LeafSidecar,
        };
        // Test/debug counter. A production release reads the cell in
        // `native_depth` and does not emit this symbol.
        #[cfg(any(test, debug_assertions, feature = "test-support"))]
        let _native_depth = super::super::cache::NativeDepthGuard::enter();
        let mut status = if REGISTER {
            // SAFETY: a JIT leaf (no sidecar), so `sidecar` is the callee
            // constant base, the register ABI's `aux`; the thunk is the
            // entry's arity's, and `args_ptr` addresses that many words.
            let ret = unsafe { (self.register_thunk)(self.entry, vmctx, sidecar.cast(), args_ptr) };
            out = ret.value;
            ret.status
        } else {
            unsafe {
                let f: extern "C" fn(*mut u8, *const i64, *mut i64, *const LeafSidecar) -> i64 =
                    core::mem::transmute(self.entry);
                f(vmctx, args_ptr, &mut out as *mut i64, sidecar)
            }
        };
        // Sentinel discipline: a contained panic always routes the generated
        // code to its signal path, so the marker can only be live here on a
        // STATUS_SIGNAL exit (on the match path the take already consumed it).
        debug_assert!(
            status == STATUS_SIGNAL || !shim_panic_pending(),
            "contained shim panic must exit its leaf via STATUS_SIGNAL"
        );
        // Sweep the scratch-root residue of a contained panic once the leaf
        // whose extent held it exits (any exit — a leaf-locally caught panic
        // leaves via STATUS_OK much later). A floor below our entry is an
        // outer leaf's residue: leave it set for that leaf's own exit.
        // The early sweep stays. The cold tail and `deopt_at_outcome` can
        // raise a new floor, so the same condition runs again before those
        // returns.
        fn sweep_pending_root_floor(bases: &Option<JitLeafBases>) {
            if let Some(b) = bases
                && let Some(floor) = PENDING_ROOT_SWEEP_FLOOR.with(|f| f.get())
                && floor >= b.roots()
            {
                restore_scratch_gc_roots(b.roots());
                PENDING_ROOT_SWEEP_FLOOR.with(|f| f.set(None));
            }
        }
        sweep_pending_root_floor(&bases);
        if status == STATUS_DEOPT_AT {
            // SAFETY: caller guarantees `vmctx`, `args`/`args_ptr`, and `consts` satisfy this leaf's native ABI contract.
            let outcome = unsafe { self.deopt_at_outcome(vmctx, bind_frame, cond_base) };
            if matches!(outcome, NativeRun::Signal)
                && let Some(bases) = &bases
            {
                // Invalid metadata has already unwound physical bindings.
                // A HOF producer also owns an eager map depth and root frame;
                // restore those against this activation's entry snapshot.
                unsafe {
                    (*(vmctx as *mut Context))
                        .restore_jit_shim_boundary(&bases.snap, bases.snap.condition_len());
                }
            }
            sweep_pending_root_floor(&bases);
            return outcome;
        }
        // A body that made dynamic bindings has normally unbound every one
        // of them itself (`Op::Unbind` before its return), so its frame exit
        // has nothing to do: GNU's exec_byte_code returns straight through
        // `unbind_to (count)` with `count == SPECPDL_INDEX ()`.  Only a
        // signal, a handler frame, or bindings still standing take the
        // out-of-line exit.
        let bind_frame_clean = match bind_frame {
            None => true,
            // SAFETY: `has_binds` leaves run with a live Context; length
            // reads only.
            Some((spec_base, stack_base)) => unsafe {
                let ctx = &*(vmctx as *const Context);
                ctx.specpdl.len() == spec_base && ctx.jit_bind_stack.len() == stack_base
            },
        };
        if status == STATUS_OK && bind_frame_clean {
            // The balanced OK exit of a handler-bearing body is the whole of
            // `cold_frame_exit`'s work for that exit: no panic is parked (a
            // contained panic leaves via STATUS_SIGNAL), no binding stands,
            // and the condition-frame truncation is the parity step --
            // `cleanup_bytecode_frame` truncates to the entry depth whether
            // the body popped its frames or a caught signal jumped over
            // them. Inline: the outlined exit cost every `condition-case`
            // body ~40 instructions of frame setup to do this one truncate.
            if let Some(base) = cond_base {
                // SAFETY: the native call has returned; the seam's &mut
                // Context is still dormant (we are inside its extent).
                unsafe { (*(vmctx as *mut Context)).truncate_condition_stack(base) };
            }
        } else if status == STATUS_SIGNAL || cond_base.is_some() || !bind_frame_clean {
            // Everything below the fast path is a no-op unless a signal is
            // pending or this leaf registered frames — outlined so the hot
            // OK-exit stops paying their register spills.
            // SAFETY: caller guarantees `vmctx`, `args`/`args_ptr`, and `consts` satisfy this leaf's native ABI contract.
            status = unsafe {
                self.cold_frame_exit(vmctx, status, out, bind_frame, cond_base, bases.as_ref())
            };
        }
        sweep_pending_root_floor(&bases);
        match status {
            STATUS_OK => NativeRun::Ok(out as usize),
            STATUS_SIGNAL => NativeRun::Signal,
            // The entry stack guard fired before the body ran: no side effect
            // and no frame of this body exists, so rerun-from-start is sound
            // even for a side-effecting body -- the `_` arm's defensive assert
            // below does not apply. The caller re-runs the callee on the
            // Tier-0 interpreter, whose probes grow stacker segments; the
            // bytecode-stack accounting then raises GNU's error at GNU's
            // depth, whatever the OS stack limit. This is the guarded way into
            // a framed (call_spec_framed_run / call_premarshaled) leaf; a raw
            // direct entry handles the same status in `direct_call_cold`.
            STATUS_STACK_FALLBACK => {
                self.obs.note_deopt_rerun();
                NativeRun::Deopt
            }
            _ => {
                self.obs.note_deopt_rerun();
                // STATUS_DEOPT = rerun-from-start. A side-effecting body must never
                // reach here: the calls-slice routes EVERY guard in a call-bearing
                // body to precise STATUS_DEOPT_AT (the all-precise rule that closes
                // the loop-back-edge double-side-effect hole). Defensive assert.
                assert!(
                    !self.has_side_effects,
                    "side-effecting JIT leaf must use precise deopt, not rerun-from-start"
                );
                NativeRun::Deopt
            }
        }
    }

    /// Precise-deopt outcome construction — cold by definition (a failed
    /// speculation guard), outlined so `invoke_native`'s hot exit carries
    /// none of its Vec/TLS frame weight.
    /// # Safety
    /// `vmctx` must be null or point to the dormant owner-thread [`Context`]
    /// whose deopt spill slots were just populated by this leaf's exit.
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub(crate) unsafe fn deopt_at_outcome(
        &self,
        vmctx: *mut u8,
        bind_frame: Option<(usize, usize)>,
        cond_base: Option<usize>,
    ) -> NativeRun {
        // The one chokepoint every precise deopt passes (wrapped, framed,
        // OSR and direct runs alike), so each is counted exactly once.
        self.obs.note_deopt_at(self.deopt_meta.pc.get() as u32);
        // Every precise deopt consumes (and resets) the reason and chain
        // cells, the rerun mapping below included (`DeoptCells`).
        let (cause, chain) = self.deopt_meta.take_reason_and_chain();
        {
            // Precise deopt: NO frame unwind — the resumed interpreter frame
            // takes ownership of the registered binds/handlers and unwinds to
            // the entry bases itself on every exit. With a null vmctx (shim-
            // free test bodies — side-effect-free by construction) fall back
            // to the legacy rerun-from-start mapping.
            if vmctx.is_null() {
                // HOLE-3 refuse-to-rerun: a side-effecting body must NEVER degrade
                // to rerun-from-start — the call's side effect would re-execute.
                // The calls-slice's capability tests use a REAL Context, so this
                // never fires there; it bars any future shim-free (call_for_test)
                // path from silently double-executing a side effect.
                assert!(
                    !self.has_side_effects,
                    "side-effecting JIT leaf cannot rerun from start with a null vmctx"
                );
                return NativeRun::Deopt;
            }
            let pc = self.deopt_meta.pc.get() as usize;
            let depth = self.deopt_meta.depth.get() as usize;
            let handlers = self.deopt_meta.handlers.get() as usize;
            // No allocation happens between the native spill write and this
            // read; the caller seeds the values into the GC-traced bc_buf
            // before any elisp can run.
            let stack: Vec<Value> = (0..depth)
                .map(|j| {
                    let bits = self.deopt_spill[j].get();
                    // The cold deopt block boxes every unboxed float before
                    // it spills: its tag word is never a Value.
                    debug_assert_ne!(
                        bits,
                        super::lowering::UNBOXED_FLOAT_TAG_WORD,
                        "an unboxed-float tag word reached a deopt framestate"
                    );
                    unsafe {
                        /* SAFETY: JIT constant-pool word */
                        Value::from_bits(bits as usize)
                    }
                })
                .collect();
            let binds: Vec<usize> = match bind_frame {
                Some((_, stack_base)) => unsafe {
                    (*(vmctx as *mut Context))
                        .jit_bind_stack
                        .split_off(stack_base)
                },
                None => Vec::new(),
            };
            // SAFETY: dormant seam Context; length reads only.
            let spec_base = match bind_frame {
                Some((spec_base, _)) => spec_base,
                None => unsafe { (*(vmctx as *const Context)).specpdl.len() },
            };
            let cond_base = match cond_base {
                Some(base) => base,
                None => unsafe { (*(vmctx as *const Context)).condition_stack_len() },
            };
            if let Some(site) = chain {
                let ctx = unsafe { &mut *(vmctx as *mut Context) };
                let readback = if handlers != 0 {
                    Err(super::super::vframe::ChainReadError::ActiveHandlers)
                } else {
                    self.chains
                        .get(site as usize)
                        .ok_or(super::super::vframe::ChainReadError::MissingSite)
                        .and_then(|meta| {
                            meta.readback(&stack, &binds, &self.reloc_data, ctx, spec_base, pc)
                        })
                };
                return match readback {
                    Ok(readback) => {
                        let (source, inner_pc) = readback
                            .inlined
                            .frames
                            .last()
                            .map(|frame| {
                                (
                                    frame
                                        .function
                                        .get_bytecode_data()
                                        .expect("validated")
                                        .source_id(),
                                    frame.pc as u32,
                                )
                            })
                            .unwrap_or((self.obs.id, readback.pc as u32));
                        self.obs.note_chain_deopt(source, inner_pc);
                        NativeRun::DeoptAt(Box::new(DeoptResume {
                            pc: readback.pc,
                            stack: readback.stack,
                            handlers: 0,
                            binds: readback.binds,
                            spec_base,
                            cond_base,
                            cause,
                            chain,
                            inlined: Some(Box::new(readback.inlined)),
                        }))
                    }
                    Err(error) => {
                        tracing::error!(target: "neovm::jit::deopt", ?error,
                            "invalid or unsupported deopt chain metadata");
                        let result =
                            ctx.dispatch_signal_flow_cold(signal("invalid-byte-code", Vec::new()));
                        ctx.truncate_condition_stack(cond_base);
                        let flow = ctx
                            .unbind_to_with_result(spec_base, result)
                            .expect_err("invalid chain must signal");
                        stash_pending_flow(flow);
                        self.obs.note_signal();
                        NativeRun::Signal
                    }
                };
            }
            NativeRun::DeoptAt(Box::new(DeoptResume {
                pc,
                stack,
                handlers,
                binds,
                spec_base,
                cond_base,
                cause,
                chain,
                inlined: None,
            }))
        }
    }

    /// Signal / frame-registered exit path of [`Self::invoke_native`],
    /// outlined (see the call site). Ordinary signals run GNU's signal-time
    /// observers before retiring this frame's handlers and dynamic bindings
    /// (`src/eval.c:1966-2059`). Contained panics retain their separate healing
    /// and parking protocol across Lisp unwind cleanups.
    /// # Safety
    /// `vmctx` must point to the dormant owner-thread [`Context`], and when
    /// `status == STATUS_OK`, `out` must hold the valid tagged bits of the
    /// leaf's return `Value`.
    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)] // mirrors invoke_native's locals
    #[doc(hidden)]
    pub(crate) unsafe fn cold_frame_exit(
        &self,
        vmctx: *mut u8,
        status: i64,
        out: i64,
        bind_frame: Option<(usize, usize)>,
        cond_base: Option<usize>,
        bases: Option<&JitLeafBases>,
    ) -> i64 {
        // Every framed STATUS_SIGNAL exit comes through here; count the
        // incoming status only (an OK exit whose cleanup signals is not a
        // signal of this leaf's code).
        if status == STATUS_SIGNAL {
            self.obs.note_signal();
        }
        let mut effective_status = status;
        // A contained shim panic exiting this leaf (no leaf-local handler
        // matched it): heal the panicked extent's evaluator residue against
        // the leaf-entry bases BEFORE the parity unwinds below run lisp
        // (unwind-protect cleanups must not see leaked frames/drifted
        // depths). The condition floor is the entry length — the leaf is
        // dead, its own frames go too (subsuming the `cond_base` truncate
        // below for this path).
        //
        // The pending panic is PARKED (taken into a local) across those
        // parity unwinds: the leaked unwind-protect cleanups they run are
        // arbitrary lisp, possibly compiled — with the marker still set, an
        // inner leaf's `take_pending_flow` would deliver THIS panic to an
        // unrelated inner handler, discard that leaf's real flow, and leave
        // the outer dispatcher's take empty (an `.expect` panic inside
        // recovery). Any flow the panicked body stashed before panicking is
        // dropped now — the panic-wins rule applied eagerly, so both slots
        // are clean for the cleanups' own stash/take cycles. Re-stashed
        // after the unwinds; a cleanup's own contained panic is overwritten
        // then, like any second error raised while unwinding (the module
        // restore documents the same policy for cleanup signals).
        let parked_panic = if status == STATUS_SIGNAL {
            PENDING_SHIM_PANIC.with(|p| p.borrow_mut().take())
        } else {
            None
        };
        if parked_panic.is_some() {
            PENDING_FLOW.with(|p| p.borrow_mut().take());
            if let Some(b) = bases {
                // SAFETY: the native call has returned; truncations/scalar
                // writes only.
                unsafe {
                    (*(vmctx as *mut Context))
                        .restore_jit_shim_boundary(&b.snap, b.snap.condition_len());
                }
            }
        } else if status == STATUS_SIGNAL {
            // GNU signal_or_quit calls the hook, handler-bind callbacks and
            // debugger with the signalling frame's dynamic extent still live.
            // Remove the pending flow while callbacks run: nested native calls
            // use the same pending slot. Publish their winning nonlocal exit
            // before this frame starts unwinding.
            let flow =
                take_pending_flow().expect("STATUS_SIGNAL frame exit must carry a pending flow");
            // SAFETY: native code has returned and this seam still owns the
            // dormant Context. Its bindings, handlers and argument roots live.
            let flow = unsafe { (*(vmctx as *mut Context)).dispatch_signal_flow_cold(flow) }
                .expect_err("dispatching a nonlocal exit cannot return a value");
            stash_pending_flow(flow);
        }
        // cleanup_bytecode_frame parity, same order: condition frames first
        // (the specpdl unwind below can run unwind-protect cleanups — lisp
        // that must not be able to match a stale frame of this dead body),
        // then the dynamic-binding unwind. On a deopt both are exactly what
        // makes the interpreter rerun sound: the rerun re-registers them.
        if let Some(base) = cond_base {
            // SAFETY: the native call has returned; the seam's &mut Context is
            // still dormant (we are inside its dynamic extent).
            unsafe { (*(vmctx as *mut Context)).truncate_condition_stack(base) };
        }
        if let Some((spec_base, stack_base)) = bind_frame {
            unsafe {
                (*(vmctx as *mut Context))
                    .jit_bind_stack
                    .truncate(stack_base)
            };
            if parked_panic.is_some() {
                // Panic is already the winning module-boundary outcome. Drain
                // every binding, but do not let cleanup Lisp replace it.
                unsafe { (*(vmctx as *mut Context)).unbind_to(spec_base) };
            } else {
                // Take any pending nonlocal exit out of TLS while cleanup Lisp
                // runs (nested compiled calls use the same slot), carry it—or
                // the successful return value—through the shared unwinder, and
                // publish the final winning cleanup flow back to the dispatcher.
                let result = match status {
                    STATUS_OK => Ok(unsafe {
                        /* SAFETY: JIT constant-pool word */
                        Value::from_bits(out as usize)
                    }),
                    STATUS_SIGNAL => Err(take_pending_flow()
                        .expect("STATUS_SIGNAL frame exit must carry a pending flow")),
                    _ => Ok(Value::NIL),
                };
                let result =
                    unsafe { (*(vmctx as *mut Context)).unbind_to_with_result(spec_base, result) };
                if let Err(flow) = result {
                    stash_pending_flow(flow);
                    effective_status = STATUS_SIGNAL;
                }
            }
        }
        // Un-park the contained panic for the dispatcher's take, now that
        // the parity unwinds (and any nested leaf dispatch they ran) are
        // done with the pending slots.
        if let Some(msg) = parked_panic {
            PENDING_SHIM_PANIC.with(|p| *p.borrow_mut() = Some(msg));
        }
        effective_status
    }

    /// Test-only adapter: run with a null vmctx (valid because the test bodies
    /// using it perform no runtime re-entry through `Call`) and map the outcome
    /// to the legacy Option shape (`Ok -> Some(bits)`, `Deopt -> None`).
    /// A `Signal` panics — no shim-free test body can produce one.
    #[cfg(test)]
    #[doc(hidden)]
    pub fn call_for_test(&self, args: &[Value]) -> Option<usize> {
        assert!(
            !self.needs_vmctx,
            "a body with inline heap sites reads its vmctx: run it on a real Context"
        );
        // SAFETY: test helper invokes a self-contained leaf that does not dereference `vmctx`.
        match unsafe { self.call(core::ptr::null_mut(), args) } {
            NativeRun::Ok(bits) => Some(bits),
            NativeRun::Deopt | NativeRun::DeoptAt(_) => None,
            NativeRun::Signal => panic!("unexpected STATUS_SIGNAL from a test body"),
        }
    }
}

#[cfg(test)]
mod aot_unit_index_soundness_tests {
    use super::*;

    // JIT B5: `AotUnitIndex` must not be `Copy`/`Clone` so callers can only
    // borrow `&AotUnitIndex` tied to `&LoadedUnit`'s lifetime.
    static_assertions::assert_not_impl_any!(AotUnitIndex: Copy, Clone);

    #[test]
    #[deny(unused_unsafe)]
    fn aot_unit_index_from_raw_parts_requires_unsafe() {
        // SAFETY: empty slice with aligned dangling pointer is valid for len 0.
        let index =
            unsafe { AotUnitIndex::from_raw_parts(std::ptr::NonNull::dangling().as_ptr(), 0) };
        assert_eq!(index.lookup(0), None);
    }
}
