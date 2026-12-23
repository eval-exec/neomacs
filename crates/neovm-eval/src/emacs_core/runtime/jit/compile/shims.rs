//! JIT runtime shims: the C-ABI functions compiled code calls (GC save/push/restore, cons, rootwin grow, the general call and apply shims, the eq/symbolp slow paths), the status/counter constants, the deferred-flow stash, panic containment, and the shim address anchor.
//!
//! Moved out of `compile.rs` unchanged; a child module so it keeps the
//! parent's view of its private items (`use super::*`).

use super::*;

/// Snapshot the scratch-root depth so it can be restored after a rooted region.
///
/// `#[unsafe(no_mangle)] pub` (audit #3 / R1c call-bearing): an AOT `.so` that
/// makes a runtime call imports this shim by its BARE name and binds it at
/// `dlopen` against the host's dynamic symbol table (the host/test binary is
/// linked `-rdynamic`). The JIT path is unaffected — it binds shims by ADDRESS
/// through [`register_shims`], so the only effect of `no_mangle` is an exported
/// symbol name. All shims the MIR tier can emit ([`MIR_SHIM_NAMES`]) carry it.
#[unsafe(no_mangle)]
pub(crate) extern "C" fn neovm_jit_gc_save() -> i64 {
    save_scratch_gc_roots() as i64
}

/// Root one live `Value` (by its raw bits) across an upcoming allocation.
///
/// Only heap objects (cons/string/float/veclike incl. bignum) can be collected
/// and need stack rooting; immediates (fixnums, chars, nil/t) are never on the
/// heap, and symbols are kept live by the obarray (always a GC root), not by the
/// operand stack. Skipping those here is correct — `mark_value` would no-op on
/// them anyway — and avoids the thread-local push for the many symbol/fixnum
/// operands the JIT roots before calls. `gc_restore` truncates to the saved
/// depth, so a variable push count is fine.
///
/// # Safety
/// `bits` is a live `Value` word owned by the calling mutator. Rebuilding a
/// value from any other word and reading its header is undefined behavior.
#[unsafe(no_mangle)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) unsafe extern "C" fn neovm_jit_gc_push(bits: i64) {
    let v = unsafe {
        /* SAFETY: JIT constant-pool word */
        Value::from_bits(bits as usize)
    };
    if super::value_needs_jit_gc_root(v) {
        push_scratch_gc_root(v);
    }
}

/// Root a BATCH of `count` live residual `Value`s (raw bits at `ptr[0..count]`)
/// across an upcoming allocation/call — the same heap-only filter as
/// [`neovm_jit_gc_push`], but ONE shim call for the whole residual set instead of
/// N (lever 2). The generated code stores each not-provably-immediate residual
/// into a stack buffer at a STATIC offset (cheap `stack_store`, no per-value shim
/// call) and calls this once; this tight loop re-tests `is_heap_object` and pushes
/// the heap ones. Byte-compile profiles showed `neovm_jit_gc_push` as the #1 hot
/// symbol (7.35%): heap-dense residuals paid a full function call each.
///
/// # Safety
/// `ptr` addresses exactly `count` tagged-bits words the generated code
/// wrote immediately before this call (its residual buffer); `count >= 0`.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn neovm_jit_gc_push_many(ptr: *const i64, count: i64) {
    for i in 0..count {
        // SAFETY: the generated code wrote `count` tagged words at `ptr`.
        let v = unsafe {
            /* SAFETY: JIT constant-pool word */
            Value::from_bits({ *ptr.add(i as usize) } as usize)
        };
        if super::value_needs_jit_gc_root(v) {
            push_scratch_gc_root(v);
        }
    }
}

/// Pop the scratch roots back to a saved depth.
///
/// # Safety
/// `saved` is a depth this thread obtained from [`neovm_jit_gc_save`] and has
/// not already restored past. Every root pushed after that depth belongs to
/// the caller that is now finished with it. A smaller depth drops roots an
/// outer frame still needs, and a later collection can free values the
/// generated code still holds.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn neovm_jit_gc_restore(saved: i64) {
    restore_scratch_gc_roots(saved as usize);
}

/// Allocate `(cons car cdr)`. Roots car+cdr across the allocation itself; the
/// caller roots any *other* live values first.
///
/// # Safety
/// `car` and `cdr` are live `Value` words owned by the calling mutator.
/// Rebuilding a value from any other word and reading its header is
/// undefined behavior.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn neovm_jit_cons(car: i64, cdr: i64) -> i64 {
    // No rooting: `Value::cons` is pure allocation (`alloc_cons` — free-list
    // pop or block bump, allocate-black under a concurrent cycle) and never
    // reaches a GC safe point, so nothing can collect while `car`/`cdr` are
    // in flight. Root snapshots happen only at mutator safe points (the
    // backedge/call shims, which root their live values) — the same invariant
    // that lets jitted code hold values in native slots between polls at all.
    let car = unsafe {
        /* SAFETY: JIT constant-pool word */
        Value::from_bits(car as usize)
    };
    let cdr = unsafe {
        /* SAFETY: JIT constant-pool word */
        Value::from_bits(cdr as usize)
    };
    Value::cons(car, cdr).bits() as i64
}

/// Box an `f64` the compiled code computed in a register into a Lisp float.
///
/// No rooting and no vmctx, for exactly the reason [`neovm_jit_cons`] needs
/// none: `alloc_float` is a pure arena slot write (allocate-black under a
/// concurrent cycle) and never reaches a GC safe point, so nothing can collect
/// while the caller's other values sit in native slots.
#[unsafe(no_mangle)]
pub(crate) extern "C" fn neovm_jit_make_float(value: f64) -> i64 {
    // SAFETY: pure arena slot allocation (`alloc_float_inline`); never
    // collects, sweeps, re-enters `with_tagged_heap`, mints capability tokens,
    // or mutates existing payloads.
    unsafe { neovm_value::tagged::gc::with_tagged_heap(|heap| heap.alloc_float_inline(value)) }
        .bits() as i64
}

/// Cold overflow path of the JIT residual-root window (see
/// `emit_root_window_stores`): grow the ctx root stack to hold `need` slots
/// and republish the ptr/cap mirrors baked field-offset loads read.
/// # Safety
/// The vmctx contract (see `neovm_jit_call`); pure Vec growth — no lisp,
/// no GC, no safe point.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn neovm_jit_rootwin_grow(ctx: *mut u8, need: i64) {
    // SAFETY: see neovm_jit_call's function-level contract.
    // SAFETY (owner chain): Context work here uses this owner or its
    // typed reborrows; no older-raw callback intervenes before its last use
    // (condition b absent).
    let ctx = unsafe { &mut *(ctx as *mut Context) };
    ctx.jit_root_stack_grow(need as usize);
}

/// Cold side of a compiled leaf's entry stack guard (`compile::stack_guard`):
/// the leaf's caller-owned result slot sits below `Context::jit_stack_limit`.
/// Measure the real stack: exhausted, answer null so the leaf returns
/// [`STATUS_STACK_FALLBACK`] and its caller re-runs the call on the Tier-0
/// interpreter; GNU's `Bytecode stack overflow` is raised there, at the
/// bytecode-stack budget's depth, not at this OS stack's depth (GNU keeps
/// its frames on `bc->stack`, src/bytecode.c:337, and its native frames do
/// not grow per Lisp level). Otherwise the limit names another stack segment
/// than the one running (or the slot is not on this stack) and the answer is
/// `ctx` itself, with which the leaf resumes (it parked its other entry
/// parameters in the Context).
///
/// Runs no Lisp and no compiled code: nothing is allocated, and it cannot
/// collect.
///
/// # Safety
/// The vmctx contract (see `neovm_jit_call`).
#[unsafe(no_mangle)]
#[cold]
pub(crate) unsafe extern "C" fn neovm_jit_stack_check(ctx: *mut u8) -> i64 {
    if crate::emacs_core::eval::native_stack::native_stack_exhausted() {
        0
    } else {
        ctx as i64
    }
}

std::thread_local! {
    /// The non-local `Flow` (signal/throw/...) raised inside a runtime call made
    /// by JIT code. The call shim stashes it and returns [`STATUS_SIGNAL`]; the
    /// nearest Rust caller of the compiled function takes it and re-raises.
    /// Thread-local because compiled code and its dispatch run on one thread.
    pub(crate) static PENDING_FLOW: std::cell::RefCell<Option<Flow>> = const { std::cell::RefCell::new(None) };
}

/// Native return code: success, result bits written through `out`.
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) const STATUS_OK: i64 = 1;
/// Native return code: a speculation guard failed before any side effect ran —
/// rerun the body on the Tier-0 interpreter.
pub(crate) const STATUS_DEOPT: i64 = 0;
/// Native return code: a runtime call raised a non-local `Flow`; take it with
/// [`take_pending_flow`] and propagate.
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) const STATUS_SIGNAL: i64 = 2;

/// Native return code: a speculation guard failed at a PRECISE bytecode pc —
/// the live operand stack was spilled into the leaf's deopt buffer and the
/// frame's binds/handlers were left REGISTERED (no frame unwind): the caller
/// resumes the Tier-0 interpreter mid-function via `Vm::run_resumed_frame`.
/// Unlike [`STATUS_DEOPT`], this is sound even after side effects ran.
pub(crate) const STATUS_DEOPT_AT: i64 = 3;
/// Native return code: a compiled leaf's entry stack guard measured the
/// native stack below its red zone. The callee did NOT run; the caller must
/// re-run this call on the Tier-0 interpreter, whose probes grow stacker
/// segments, so the bytecode-stack accounting -- not the OS stack limit --
/// decides where GNU's `Bytecode stack overflow` is raised. Never crosses
/// the leaf entry ABI as a signal: no `Flow` is stashed for it.
pub(crate) const STATUS_STACK_FALLBACK: i64 = 5;

/// Native return code (subr spec shims only, never crosses the leaf entry
/// ABI): the speculated-SUBR site could not run its direct fast path (binding
/// changed / compiler function overrides active / bitwise-eq miss on the
/// `equal-including-properties` shim). NO work was done beyond the quit poll:
/// the generated code branches to its per-site FALLBACK block, which performs
/// the ORIGINAL generic `Op::Call` lowering (arg spill + residual rooting +
/// `neovm_jit_call` on the constant symbol). Salted into the AOT `ABI_TAG`
/// like the other STATUS codes (`aot::compute_abi_tag`), although AOT leaves
/// can never contain subr spec sites (speculation requires `Some(obarray)`;
/// AOT compiles at `None`).
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) const STATUS_NEED_GENERIC: i64 = 4;

/// Test/debug-build counter of speculated direct-call shim entries (evidence
/// that `find_spec_sites` + the spec lowering actually engage). Release unit
/// tests need this too; non-test release builds carry no counter.
///
/// CFG CONTRACT (RELEASE-TEST-SUPPORT-CFG): the reader in
/// `crate::test_support` is compiled whenever `test-support` is on, which a
/// unified release workspace test build enables on this LIB.  The callee
/// gate must therefore include `feature = "test-support"` so the caller's
/// gate stays a subset; never narrow the reader instead.
#[cfg(any(test, debug_assertions, feature = "test-support"))]
pub(crate) static SPEC_CALL_COUNT: AtomicU64 = AtomicU64::new(0);

/// Test/debug-build counter of V3 fast-path engagements: a speculated call that
/// ran the cached callee leaf DIRECTLY (skipping funcall dispatch + the cache
/// hash lookup), as opposed to falling back to `call_for_jit`. Test evidence
/// that the fast path actually fires instead of silently no-op'ing.
#[cfg(any(test, debug_assertions, feature = "test-support"))]
pub(crate) static SPEC_FAST_CALL_COUNT: AtomicU64 = AtomicU64::new(0);

/// Test/debug-build counter of the spec shim's OWN fast path (an armed slot
/// whose leaf takes the call as laid out, entered from the shim's frame):
/// distinct from [`SPEC_FAST_CALL_COUNT`], which the slow half's
/// `call_armed_callee_native` also bumps when it runs a cached leaf.
///
/// CFG CONTRACT (RELEASE-TEST-SUPPORT-CFG): same rule as
/// [`SPEC_CALL_COUNT`] -- the `test_support` reader compiled under
/// `test-support` in a release workspace build must always find this
/// callee; widen the callee, never narrow the reader.
#[cfg(any(test, debug_assertions, feature = "test-support"))]
pub(crate) static SPEC_SHIM_FAST_COUNT: AtomicU64 = AtomicU64::new(0);

/// Debug-build counter of speculated direct-SUBR shim entries (all three
/// shims: general / predicate / equal-including-properties). Test evidence
/// that the subr-kind sites in `find_spec_sites` + their lowering engage.
#[cfg(any(test, debug_assertions, feature = "test-support"))]
pub(crate) static SUBR_SPEC_COUNT: AtomicU64 = AtomicU64::new(0);

/// Debug-build counter of subr-spec FAST completions: the site was armed and
/// the shim finished the call itself (direct subr dispatch, predicate tag
/// test, or the bitwise-eq hit) — as opposed to bouncing to the generic
/// fallback block. Proves the fast path fires instead of silently bouncing.
#[cfg(any(test, debug_assertions, feature = "test-support"))]
pub(crate) static SUBR_SPEC_FAST_COUNT: AtomicU64 = AtomicU64::new(0);

/// Debug-build counter of armed subr-spec calls that took the slot's cached
/// screened entry (`SpecSlot::cached_subr_entry`) instead of re-reading the
/// static subr object. Proves the cache engages, and its invalidation tests
/// (a re-arm or restamp clears it) can assert the screen ran again.
#[cfg(any(test, debug_assertions, feature = "test-support"))]
pub(crate) static SUBR_SPEC_CACHED_COUNT: AtomicU64 = AtomicU64::new(0);

/// Debug-build counter of subr-spec [`STATUS_NEED_GENERIC`] bounces (binding
/// changed, overrides active, or an eq-shim bitwise miss). Together with
/// [`SUBR_SPEC_FAST_COUNT`] this lets tests prove a site RE-ARMED after an
/// unrelated epoch bump (fast count grows, generic count doesn't).
#[cfg(any(test, debug_assertions, feature = "test-support"))]
pub(crate) static SUBR_SPEC_GENERIC_COUNT: AtomicU64 = AtomicU64::new(0);

/// Debug-build counter of entries to the dedicated `fboundp` shim
/// ([`neovm_jit_fboundp_spec`]). Proves a `PredFboundp` site reaches the
/// 4-argument shim rather than the generic pred shim (both bump
/// [`SUBR_SPEC_COUNT`], so only this can tell them apart).
#[cfg(any(test, debug_assertions, feature = "test-support"))]
pub(crate) static FBOUNDP_SPEC_COUNT: AtomicU64 = AtomicU64::new(0);

/// Debug-build counters for the R2 CallBuiltinSym intrinsic shims (Tier-A read
/// `neovm_jit_cbsym_read` [COMMIT 5] + Tier-B dispatch-skip
/// [`neovm_jit_cbsym_spec`]), mirroring `SUBR_SPEC_{COUNT,FAST,GENERIC}`. COUNT
/// = shim entries; FAST = the
/// shim completed the op itself; GENERIC = a [`STATUS_NEED_GENERIC`] bounce
/// (the fresh static entry is no longer a plain builtin, `current-buffer`'s
/// value was never materialized, or the `NEOVM_JIT_FORCE_CBSYM_GENERIC`
/// harness). Engagement tests read these to prove the fast path fires instead
/// of silently bouncing to the general CBSym lowering.
#[cfg(any(test, debug_assertions, feature = "test-support"))]
pub(crate) static CBSYM_SPEC_COUNT: AtomicU64 = AtomicU64::new(0);
#[cfg(any(test, debug_assertions, feature = "test-support"))]
pub(crate) static CBSYM_SPEC_FAST_COUNT: AtomicU64 = AtomicU64::new(0);
#[cfg(any(test, debug_assertions, feature = "test-support"))]
pub(crate) static CBSYM_SPEC_GENERIC_COUNT: AtomicU64 = AtomicU64::new(0);

// Copied read observers for the re-homed eval tests (P1-CLASSES-ALL-CRATES
// C4/N2: the counters stay private; only the value copies out).
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
pub(crate) fn spec_call_count_for_test() -> u64 {
    SPEC_CALL_COUNT.load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
pub(crate) fn spec_fast_call_count_for_test() -> u64 {
    SPEC_FAST_CALL_COUNT.load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
pub(crate) fn spec_shim_fast_count_for_test() -> u64 {
    SPEC_SHIM_FAST_COUNT.load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
pub(crate) fn subr_spec_count_for_test() -> u64 {
    SUBR_SPEC_COUNT.load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
pub(crate) fn subr_spec_fast_count_for_test() -> u64 {
    SUBR_SPEC_FAST_COUNT.load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
pub(crate) fn subr_spec_generic_count_for_test() -> u64 {
    SUBR_SPEC_GENERIC_COUNT.load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
pub(crate) fn cbsym_spec_count_for_test() -> u64 {
    CBSYM_SPEC_COUNT.load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
pub(crate) fn cbsym_spec_fast_count_for_test() -> u64 {
    CBSYM_SPEC_FAST_COUNT.load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
pub(crate) fn cbsym_spec_generic_count_for_test() -> u64 {
    CBSYM_SPEC_GENERIC_COUNT.load(std::sync::atomic::Ordering::Relaxed)
}

/// Take the `Flow` stashed by a shim that returned [`STATUS_SIGNAL`].
///
/// A panic contained at a shim boundary ([`jit_shim_contain!`]) wins over a
/// flow the shim body had already stashed before panicking: the panic
/// interrupted that flow's protocol midway, so reporting the panic is the
/// honest outcome. (Contrast the module ABI's first-exit-wins, which follows
/// GNU's pending-exit register semantics; `PENDING_FLOW` is a single-slot
/// handoff consumed by the very next dispatch step, not a module-visible
/// register.) The Lisp-heap allocation for the panic-message string happens
/// HERE — the two consumers run at allocation-safe points (see
/// [`PENDING_SHIM_PANIC`]) — never in a shim's catch handler.
///
/// Panic-wins drops ANY stashed flow, including a `Flow::ThreadBlocked`
/// (the cooperative thread-yield handoff): the panicked extent can no
/// longer complete the yield protocol its shim had begun, so the blocked
/// thread's re-dispatch is abandoned along with the rest of that extent and
/// the panic error is what propagates. Accepted, documented trade-off.
#[inline(never)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn take_pending_flow() -> Option<Flow> {
    let flow = PENDING_FLOW.with(|p| p.borrow_mut().take());
    match PENDING_SHIM_PANIC.with(|p| p.borrow_mut().take()) {
        Some(message) => Some(signal("error", vec![Value::string(&message)])),
        None => flow,
    }
}

pub(crate) fn stash_pending_flow(flow: Flow) {
    PENDING_FLOW.with(|p| *p.borrow_mut() = Some(flow));
}

// ---------------------------------------------------------------------------
// Panic containment at the JIT shim boundary.
//
// Every shim here is `extern "C"` and is called from Cranelift frames with no
// landing pads: a panic that escapes a shim body aborts the process ("panic
// in a function that cannot unwind"). The 21 shims whose return ABI has a
// signal channel — a `STATUS_*` code, `neovm_jit_match_handler`'s `-1`
// rethrow ordinal, `neovm_jit_switch`'s [`JIT_SWITCH_STALE`], or a body the
// generated code follows with an unconditional signal-exit branch
// (`neovm_jit_throw`, `neovm_jit_switch_stale`) — contain panics via
// [`jit_shim_contain!`]: the panic becomes a pending
// `Signal(error, "neomacs internal error: …")` and the shim returns its
// signal sentinel, so the EXISTING plumbing takes over (generated code
// branches to its signal exit or handler match, the leaf returns
// STATUS_SIGNAL, the dispatcher takes the flow and propagates a normal Lisp
// error — condition-case-able, editor keeps running).
//
// The wrapper itself is a bare `catch_unwind`: shims are the JIT's hot path
// (the per-backedge quit poll runs once per 255 loop iterations, `varref` on
// every dynamic read), so the happy path carries ZERO containment cost — no
// snapshot, no root bookkeeping, nothing before the catch besides the body.
// Restoration is instead anchored at LEAF ENTRY: `invoke_native` records the
// evaluator bases once per native call ([`JitLeafBases`]), and a contained
// panic is healed against them downstream, at the two points that see it —
// `neovm_jit_match_handler` entry (leaf-local condition-case) and the
// leaf-exit path in `invoke_native`. Leaf-entry bases are exact there
// because every healed field is balanced across each shim call the leaf
// makes; the residue a panic leaves is precisely "above the bases". See
// `Context::restore_jit_shim_boundary` for the field-by-field story.
//
// The other 19 shims (`gc_save`/`gc_push`/`gc_restore`, `cons`, `list`, the
// pure predicate slow paths, `varbind`/`unbind`, the specpdl/handler-frame
// pushes and `pop_handler`) have NO signal channel: generated code consumes
// their return value or assumes the state transition happened,
// unconditionally. "Containing" a panic there would mean returning garbage
// and letting native code keep executing against half-applied state — e.g. a
// fabricated `gc_save` depth would make the paired `gc_restore` truncate
// LIVE scratch roots (use-after-free under exact GC). Strictly worse than
// the abort, so they stay unwrapped: a panic there keeps today's behavior
// (abort at the `extern "C"` boundary).
// ---------------------------------------------------------------------------

/// One word of native-extent state in [`CURRENT_LEAF_BASES`].
///
/// `0` is outside native code. `1` ([`Self::LIVE_NO_BASES`]) means native
/// code is on the stack and no framed snapshot is published. Any other value
/// is an aligned pointer to a live [`JitLeafBases`]. The tag uses the
/// alignment niche, so the cell stays one `usize`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(transparent)]
pub(crate) struct NativeExtent(usize);

impl NativeExtent {
    pub(crate) const OUTSIDE: Self = Self(0);
    /// Native code is live and no framed bases are published.
    pub(crate) const LIVE_NO_BASES: Self = Self(1);

    /// A framed snapshot. The pointer is non-null and aligned, so it is
    /// distinct from [`Self::OUTSIDE`] and [`Self::LIVE_NO_BASES`].
    ///
    /// # Safety
    /// `ptr` must be aligned (`addr & 1 == 0`) and point to a live
    /// [`JitLeafBases`] for as long as the resulting `NativeExtent` is
    /// published in `CURRENT_LEAF_BASES`.
    pub(crate) unsafe fn framed(ptr: std::ptr::NonNull<JitLeafBases>) -> Self {
        let addr = ptr.as_ptr() as usize;
        debug_assert_ne!(addr, 0);
        debug_assert_eq!(addr & 1, 0);
        Self(addr)
    }

    pub(crate) fn is_outside(self) -> bool {
        self.0 == 0
    }

    pub(crate) fn is_inside(self) -> bool {
        self.0 != 0
    }

    /// The framed snapshot, or `None` for outside and for the live tag.
    /// Those two states are not pointers and must not be dereferenced.
    pub(crate) fn bases(self) -> Option<std::ptr::NonNull<JitLeafBases>> {
        if self.0 & 1 == 0 && self.0 != 0 {
            // SAFETY: `framed` stores only a non-null aligned `JitLeafBases`
            // address. `0` and `1` are excluded above.
            Some(unsafe { std::ptr::NonNull::new_unchecked(self.0 as *mut JitLeafBases) })
        } else {
            None
        }
    }
}

/// RAII guard restoring `CURRENT_LEAF_BASES` after an unframed armed leaf call.
pub(crate) struct ArmedExtentGuard {
    saved: Option<NativeExtent>,
}

impl Drop for ArmedExtentGuard {
    #[inline(always)]
    fn drop(&mut self) {
        if let Some(saved) = self.saved {
            CURRENT_LEAF_BASES.with(|slot| slot.set(saved));
        }
    }
}

/// RAII guard restoring `CURRENT_LEAF_BASES` after a framed native leaf call.
pub(crate) struct PublishedExtentGuard {
    outer: NativeExtent,
}

impl Drop for PublishedExtentGuard {
    #[inline(always)]
    fn drop(&mut self) {
        CURRENT_LEAF_BASES.with(|slot| slot.set(self.outer));
    }
}

/// Whether this thread is currently inside a native JIT extent.
#[inline(always)]
pub(crate) fn is_inside_native_extent() -> bool {
    CURRENT_LEAF_BASES.with(|slot| slot.get().is_inside())
}

/// Mark this thread inside native code (`LIVE_NO_BASES`) when currently
/// outside, restoring on drop without hiding an enclosing framed snapshot.
#[inline(always)]
pub(crate) fn enter_armed_live_extent() -> ArmedExtentGuard {
    CURRENT_LEAF_BASES.with(|slot| {
        let current = slot.get();
        if current.is_outside() {
            slot.set(NativeExtent::LIVE_NO_BASES);
            ArmedExtentGuard {
                saved: Some(current),
            }
        } else {
            ArmedExtentGuard { saved: None }
        }
    })
}

/// Publish a frame-resident [`JitLeafBases`] snapshot (or `LIVE_NO_BASES` when
/// `None`) for the lifetime of the returned guard.
///
/// # Safety
/// When `ptr` is `Some(p)`, `p` must remain valid and live until the returned
/// [`PublishedExtentGuard`] is dropped (including on unwind).
#[inline(always)]
pub(crate) unsafe fn publish_leaf_bases(
    ptr: Option<std::ptr::NonNull<JitLeafBases>>,
) -> PublishedExtentGuard {
    let next = match ptr {
        // SAFETY: caller guarantees `p` remains live until the guard drops.
        Some(p) => unsafe { NativeExtent::framed(p) },
        None => NativeExtent::LIVE_NO_BASES,
    };
    let outer = CURRENT_LEAF_BASES.with(|slot| slot.replace(next));
    PublishedExtentGuard { outer }
}

/// Reset `CURRENT_LEAF_BASES` to `OUTSIDE` (test teardown helper).
#[cfg(test)]
pub(crate) fn clear_current_leaf_bases() {
    CURRENT_LEAF_BASES.with(|slot| slot.set(NativeExtent::OUTSIDE));
}

std::thread_local! {
    /// Message of a panic contained at a shim boundary, pending
    /// materialization into a `Flow` by [`take_pending_flow`]. A Rust
    /// `String`, never a Lisp value: several shims are called with the
    /// generated code's residual operand stack UNROOTED
    /// ([`neovm_jit_pred_spec`] & friends), so the catch handler must not
    /// allocate on the Lisp heap — an allocation-triggered GC could sweep
    /// values a leaf-local handler is about to resume with. The two pending-
    /// flow consumers run at allocation-safe points instead:
    /// [`neovm_jit_match_handler`]'s entry take (the generated code rooted
    /// its live values before the call) and the dispatcher's
    /// `finish_native_run` (the leaf has exited; its residual stack is
    /// discarded).
    ///
    /// While set, it doubles as the "panicked-extent residue pending" marker
    /// the two healing points test ([`shim_panic_pending`]): set at
    /// containment, consumed by the take — which both healing points run
    /// strictly before.
    pub(crate) static PENDING_SHIM_PANIC: std::cell::RefCell<Option<String>> =
        const { std::cell::RefCell::new(None) };

    /// Evaluator bases of the innermost native leaf currently executing,
    /// recorded by `invoke_native` once per native call and stack-restored
    /// around it (nested dispatch replaces and restores, so this always
    /// names the innermost leaf). Read only by the contained-panic healing
    /// points; `None` outside any native extent.
    ///
    /// One word. Null is outside native code. `1` (`LIVE_NO_BASES`) means
    /// native code is live and no framed snapshot is published (the
    /// outermost `run_armed_leaf` mark, and a null-vmctx framed call). Any
    /// other value is an aligned pointer to a `JitLeafBases` in
    /// `invoke_native_frame`'s stack. The cell stays one `usize`: the
    /// framed pointer uses the alignment niche, so the tag does not grow it.
    ///
    /// SAFETY (pointee liveness): a framed pointer is published before the
    /// native entry call and restored by a Drop guard when
    /// `invoke_native_frame` returns, including on unwind, so it only names
    /// a frame that is still live. The cold tail is inside that window.
    /// Readers that need a snapshot match [`NativeExtent::bases`] and do
    /// not dereference the tag. A nested framed call replaces this word
    /// and its own guard restores it. `run_armed_leaf` publishes the tag
    /// only when the word is outside, so a raw callee does not hide the
    /// enclosing framed pointer.
    static CURRENT_LEAF_BASES: std::cell::Cell<NativeExtent> =
        const { std::cell::Cell::new(NativeExtent::OUTSIDE) };

    /// Scratch-GC-root depth a contained panic left dead pushes above (the
    /// panicked extent's skipped pops — including the shim body's own).
    /// Separate from [`PENDING_SHIM_PANIC`] because it must SURVIVE the
    /// flow's consumption: when a leaf-local handler catches the contained
    /// panic, the leaf resumes and only its eventual EXIT (possibly
    /// `STATUS_OK`, much later) can sweep the residue — the match path may
    /// not touch the root stack while the dispatch block's live roots sit
    /// on top. A leaf exit sweeps and clears it only when the floor is at
    /// or above its own entry depth (`floor >= bases.roots`); a floor below
    /// belongs to an outer leaf's residue and is left for that leaf's exit.
    pub(crate) static PENDING_ROOT_SWEEP_FLOOR: std::cell::Cell<Option<usize>> =
        const { std::cell::Cell::new(None) };
}

/// Leaf-entry restoration bases. Recorded once per native call by
/// `invoke_native`; the unit of restoration for a contained shim panic is
/// the whole leaf, so leaf entry is the one coherent base point. The
/// scratch-GC-root depth rides inside the snapshot
/// ([`ModuleBoundarySnapshot::scratch_gc_roots_len`]); here it is only the
/// FLOOR for the deferred pending-root sweep — `restore_jit_shim_boundary`
/// never truncates roots itself (the sweep owns that lifecycle).
#[derive(Clone, Copy)]
pub(crate) struct JitLeafBases {
    pub(crate) snap: ModuleBoundarySnapshot,
}

impl JitLeafBases {
    /// Leaf-entry scratch-root depth (the pending-sweep floor).
    #[doc(hidden)]
    pub fn roots(&self) -> usize {
        self.snap.scratch_gc_roots_len()
    }
}

const _: () = {
    assert!(std::mem::size_of::<NativeExtent>() == std::mem::size_of::<usize>());
    assert!(std::mem::align_of::<JitLeafBases>() >= 2);
};

/// Whether a shim panic was contained and its residue not yet healed/taken.
pub(crate) fn shim_panic_pending() -> bool {
    PENDING_SHIM_PANIC.with(|p| p.borrow().is_some())
}

/// Handle a panic caught inside a wrapped shim body: probe, arm, stash.
/// Returns the payload back (`Err`) when the panic must NOT be contained —
/// the caller `resume_unwind`s it, which aborts at the `extern "C"` shim,
/// exactly the pre-containment behavior for that class.
///
/// The unrecoverable probe is the module boundary's
/// (`Context::module_panic_recovery_blocked`: the `gc_driver_active` flag +
/// GC lock poison). The ctx-less wrapped shims
/// (`builtin_slice`/`throw`/`switch_stale`) have no Context to read the
/// driver flag through; they probe the lock-poison half via the
/// thread-local heap — same probe, partially applied.
///
/// Deliberately does NO state restoration (it runs off the recorded bases at
/// the healing points instead — see the section comment): this keeps the
/// wrapper's happy path free of per-call snapshot work. It never runs lisp
/// and never allocates on the Lisp heap.
/// # Safety
/// `ctx` must be null or point to the dormant owner-thread [`Context`] for the
/// active JIT shim invocation.
#[cold]
#[inline(never)]
pub(crate) unsafe fn contain_jit_shim_panic(
    ctx: *mut u8,
    payload: Box<dyn std::any::Any + Send>,
) -> Result<(), Box<dyn std::any::Any + Send>> {
    let blocked = if ctx.is_null() {
        // SAFETY: read-only GC lock-poison probe; never collects, re-enters
        // `with_tagged_heap`, mints capability tokens, or mutates payloads.
        unsafe { neovm_value::tagged::gc::with_tagged_heap(|h| h.gc_locks_poisoned()) }
    } else {
        // SAFETY: seam-provided dormant Context (the shim's own vmctx
        // contract); the probe only reads two flags.
        // SAFETY (owner chain): this typed owner is not used after the raw
        // fallback/continuation; its last access ends first (condition c absent).
        unsafe { (*(ctx as *const Context)).module_panic_recovery_blocked() }
    };
    if blocked {
        eprintln!(
            "neomacs: refusing to contain a JIT-shim panic (GC state suspect): {}",
            panic_message(&*payload)
        );
        return Err(payload);
    }
    // Arm the root sweep for the leaf exit: the panicked extent's skipped
    // pops all sit at or above the innermost leaf's entry depth. Outside
    // and the live tag have no framed pointer, so there is no entry floor
    // to sweep against. That is the same skip an outermost raw call had
    // when the cell was empty.
    if let Some(bases_ptr) = CURRENT_LEAF_BASES.with(|b| b.get().bases()) {
        // SAFETY: `bases()` is `None` for outside and for the live tag. A
        // `Some` pointer is published for the dynamic extent of the innermost
        // `invoke_native_frame`, whose frame owns the pointee.
        let bases = unsafe { *bases_ptr.as_ptr() };
        PENDING_ROOT_SWEEP_FLOOR.with(|f| {
            let floor = f.get().map_or(bases.roots(), |cur| cur.min(bases.roots()));
            f.set(Some(floor));
        });
    }
    PENDING_SHIM_PANIC.with(|p| {
        *p.borrow_mut() = Some(format!(
            "neomacs internal error: {}",
            panic_message(&*payload)
        ));
    });
    Ok(())
}

/// Heal the panicked extent's evaluator residue before the match shim
/// matches: truncate against the leaf-entry bases, keeping the leaf's own
/// `ours` condition frames (they sit directly on the entry base — callees
/// pop their own frames on every non-panic exit, so only the panicked
/// extent's leaked frames are above them). Must run BEFORE
/// [`take_pending_flow`] materializes the panic: signal dispatch scans the
/// condition stack for the innermost match, and a leaked dead frame could
/// otherwise be selected. Scratch roots are deliberately untouched — the
/// dispatch block's live roots are on top (see the floor doc).
#[cold]
pub(crate) fn heal_shim_panic_residue_before_match(ctx: &mut Context, ours: usize) {
    let Some(bases_ptr) = CURRENT_LEAF_BASES.with(|b| b.get().bases()) else {
        return;
    };
    // SAFETY: as `contain_jit_shim_panic` — only a framed pointer, still owned
    // by the innermost `invoke_native_frame`. The live tag is not a pointer.
    // The match shim runs inside that extent.
    let bases = unsafe { *bases_ptr.as_ptr() };
    ctx.restore_jit_shim_boundary(&bases.snap, bases.snap.condition_len() + ours);
}

/// Wrap a signal-channel shim body: `catch_unwind` around `$body`; a caught
/// panic is contained per [`contain_jit_shim_panic`] and the shim returns
/// `$sentinel` (its ABI's signal-path value), or is re-raised (abort at the
/// `extern "C"` boundary) when GC state is suspect. Mid-body `return`s keep
/// their exact semantics — they return from the closure. The `no_ctx` arm is
/// for the shims whose bodies cannot reach the Context.
///
/// The happy path is the bare catch: no snapshot, no root bookkeeping —
/// shims are the JIT's hot path, and all restoration state lives in the
/// per-native-call [`JitLeafBases`] instead.
///
/// `AssertUnwindSafe`: the downstream healing against the leaf-entry bases
/// plus the deferred specpdl unwind are what make the crossing state
/// coherent; a contained panic never resumes the broken computation (the
/// sentinel routes generated code to its signal exit).
macro_rules! jit_shim_contain {
    // The shims whose bodies record native backtrace frames over their
    // caller's call-args slot (`push_backtrace_frame_from_native_args`, via
    // `call_fixed_builtin_from_native`, `run_leaf_native_to_native` or
    // `call_apply_native`): a panic that unwinds through such a pusher
    // leaves its frame on the specpdl, and the slot dies when the caller leaf
    // exits. Detach it here, while the slot is still live (the shim's JIT
    // caller is still on the stack; Rust panics cannot cross JIT frames).
    // Literal-`detach` arm first for the same reason as `no_ctx`.
    (detach $args_ptr:expr, $ctx:expr, $sentinel:expr, $body:expr) => {{
        let ctx_raw: *mut u8 = $ctx;
        let args_raw: *const i64 = $args_ptr;
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| $body)) {
            Ok(v) => v,
            // SAFETY: `ctx_raw` is either null or the calling JIT shim's live `Context` pointer.
            Err(payload) => match unsafe { contain_jit_shim_panic(ctx_raw, payload) } {
                Ok(()) => {
                    // SAFETY: the seam-provided dormant Context (the shim's
                    // vmctx contract), and `args_raw` is the shim's own
                    // call-args slot, live until it returns.
                    unsafe {
                        // SAFETY (owner chain): Context work here uses this owner or its
                        // typed reborrows; no older-raw callback intervenes before its last use
                        // (condition b absent).
                        (*(ctx_raw as *mut crate::emacs_core::eval::Context))
                            .detach_native_frames_into(args_raw)
                    };
                    $sentinel
                }
                Err(payload) => std::panic::resume_unwind(payload),
            },
        }
    }};
    // Literal-`no_ctx` arm FIRST: `no_ctx` would also parse as an `expr`, so
    // ordering is what keeps it from being captured by the ctx arm below.
    (no_ctx, $sentinel:expr, $body:expr) => {{
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| $body)) {
            Ok(v) => v,
            // SAFETY: `ctx_raw` is either null or the calling JIT shim's live `Context` pointer.
            Err(payload) => match unsafe { contain_jit_shim_panic(core::ptr::null_mut(), payload) }
            {
                Ok(()) => $sentinel,
                Err(payload) => std::panic::resume_unwind(payload),
            },
        }
    }};
    ($ctx:expr, $sentinel:expr, $body:expr) => {{
        let ctx_raw: *mut u8 = $ctx;
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| $body)) {
            Ok(v) => v,
            // SAFETY: `ctx_raw` is either null or the calling JIT shim's live `Context` pointer.
            Err(payload) => match unsafe { contain_jit_shim_panic(ctx_raw, payload) } {
                Ok(()) => $sentinel,
                Err(payload) => std::panic::resume_unwind(payload),
            },
        }
    }};
}

/// Re-export the textual macro on a path so `compile.rs` (the parent) and the
/// sibling child modules can call it; `macro_rules!` is otherwise visible only
/// below its definition and to descendants.
pub(crate) use jit_shim_contain;

/// Call a function from JIT code with the interpreter's `Op::Call` semantics
/// (quit poll, writeback, depth guard — see `Vm::call_for_jit`). Reads `nargs`
/// argument words from `args_ptr`; on success writes the result bits through
/// `out` and returns [`STATUS_OK`]; on a non-local exit stashes the `Flow` and
/// returns [`STATUS_SIGNAL`].
///
/// SAFETY contract with the generated code and the dispatch seam:
/// - `ctx` is the `*mut Context` the seam passed into this invocation of the
///   compiled function. The seam's `&mut Context` is dormant for the entire
///   native call (it is not touched until the compiled function returns), the
///   elisp mutator is single-threaded, and the pointer round-trips through
///   native code — so reconstructing `&mut Context` here does not create a
///   *used* aliasing `&mut`.
/// - `args_ptr` points at `nargs` valid argument words (a JIT stack slot).
/// - The generated code rooted every *other* live `Value` of its frame before
///   this call; the callee + args are rooted here, so a GC inside the callee
///   traces everything that survives the call.
/// # Safety
/// `ctx` is the live owner `Context` the JIT frame was entered with and stays valid for
/// the whole call.
/// `args_ptr` points to readable words owned by the caller for the duration of the call.
/// `out` points to a writable `i64` slot owned by the calling frame.
/// The call comes from generated code holding the frame, or from a Rust
/// caller that upholds this contract.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn neovm_jit_call(
    ctx: *mut u8,
    func_bits: i64,
    args_ptr: *const i64,
    nargs: i64,
    out: *mut i64,
) -> i64 {
    let func_val = unsafe {
        /* SAFETY: JIT constant-pool word */
        Value::from_bits(func_bits as usize)
    };
    let nargs = nargs as usize;
    // NATIVE-TO-NATIVE: handle both direct bytecode/closure values AND runtime
    // bare symbols whose function cell currently holds a bytecode object (e.g.
    // `(funcall (avl-tree--cmpfun tree) ...)` calling `'org-element--cache-compare`).
    //
    // Mirror `neovm_jit_call_spec`: frameless `RawMemory` leaves run outside
    // `jit_shim_contain!`, and `EntryShape::Framed` leaves run through the
    // contained `dispatch::call_spec_framed_run`, with unrolled optional-arg
    // padding for short calls (`!has_rest && nargs < arity <= FAST_PATH_MAX_ARITY`).
    // Backtrace frames always record `bt_fun` (`func_val`, i.e. the symbol when
    // invoked by symbol, matching GNU `Ffuncall`).
    let ctx_ref = unsafe { &mut *(ctx as *mut Context) };
    let (callee_val, bt_fun) = if func_val.is_bytecode() {
        (func_val, func_val)
    } else if let Some(sym_id) = func_val.as_bare_symbol_id()
        && !ctx_ref.compiler_function_overrides_active()
        && let Some(bound) = ctx_ref.obarray.symbol_function_id(sym_id)
        && bound.is_bytecode()
    {
        (bound, func_val)
    } else {
        // SAFETY: `ctx` is live, `args_ptr` addresses `nargs` tagged words, and `out` is writable.
        return unsafe { neovm_jit_call_general(ctx, func_val, args_ptr, nargs, out) };
    };
    let next_depth = ctx_ref.depth + 1;
    if ctx_ref.maybe_quit_hot_ok()
        && !ctx_ref.debug_on_next_call_is_armed()
        && ctx_ref.depth < ctx_ref.max_depth
        && (next_depth < crate::emacs_core::bytecode::vm::VM_STACK_GROWTH_PROBE_START_DEPTH
            || !next_depth
                .is_multiple_of(crate::emacs_core::bytecode::vm::VM_STACK_GROWTH_PROBE_INTERVAL))
        && !callee_val.bytecode_constants_mutated()
        && let Some(bc) = callee_val.bytecode_data_if_materialized()
        && let Some(leaf_ptr) = crate::emacs_core::jit::cache::armed_leaf_for_native_call(bc, nargs)
    {
        // SAFETY: `armed_leaf_for_native_call` returns a live/retired leaf
        // armed under the current `leaf_slot_epoch`.
        let leaf = unsafe { &*leaf_ptr };
        let short_opt_ok = !leaf.has_rest
            && nargs <= leaf.arity
            && (nargs == leaf.arity || leaf.arity <= FAST_PATH_MAX_ARITY);
        if leaf.frame_bytes != 0 && short_opt_ok {
            let mut padded = core::mem::MaybeUninit::<[i64; FAST_PATH_MAX_ARITY]>::uninit();
            let frame_args: *const i64 = if nargs == leaf.arity {
                args_ptr
            } else {
                let buf = padded.as_mut_ptr() as *mut i64;
                // SAFETY: `nargs < leaf.arity <= FAST_PATH_MAX_ARITY`.
                unsafe {
                    let nil = Value::NIL.bits() as i64;
                    match (nargs, leaf.arity - nargs) {
                        (1, 1) => {
                            *buf = *args_ptr;
                            *buf.add(1) = nil;
                        }
                        (2, 1) => {
                            *buf = *args_ptr;
                            *buf.add(1) = *args_ptr.add(1);
                            *buf.add(2) = nil;
                        }
                        (1, 2) => {
                            *buf = *args_ptr;
                            *buf.add(1) = nil;
                            *buf.add(2) = nil;
                        }
                        (0, 1) => {
                            *buf = nil;
                        }
                        _ => {
                            for i in 0..nargs {
                                *buf.add(i) = *args_ptr.add(i);
                            }
                            for i in nargs..leaf.arity {
                                *buf.add(i) = nil;
                            }
                        }
                    }
                }
                buf as *const i64
            };
            if leaf.entry_shape == EntryShape::RawMemory
                && leaf.pure_nargs_mask.contains(nargs)
                && ctx_ref
                    .bytecode_stack_position
                    .checked_add(leaf.frame_bytes)
                    .is_some_and(|pos| {
                        pos <= crate::emacs_core::bytecode::vm::BC_STACK_POSITION_LIMIT
                    })
            {
                let mut bits: i64 = 0;
                // SAFETY: pure-for-`nargs` frameless memory-ABI leaf; zero side
                // effects can precede a non-OK return.
                let status = unsafe {
                    leaf.entry_call_raw_memory(
                        std::ptr::from_mut(ctx_ref).cast::<u8>(),
                        bc.jit_constant_base(),
                        frame_args,
                        &mut bits,
                    )
                };
                if status == STATUS_OK {
                    #[cfg(any(test, debug_assertions, feature = "test-support"))]
                    crate::emacs_core::jit::cache::NATIVE_OK_COUNT.fetch_add(1, Ordering::Relaxed);
                    // SAFETY: `out` is the generated code's result stack slot.
                    unsafe { *out = bits };
                    return STATUS_OK;
                }
                return if bt_fun.bits() == callee_val.bits() {
                    unsafe {
                        neovm_jit_call_bytecode_leaf_contained(
                            ctx, callee_val, leaf_ptr, args_ptr, nargs, out,
                        )
                    }
                } else {
                    unsafe { neovm_jit_call_general(ctx, func_val, args_ptr, nargs, out) }
                };
            }
            if matches!(leaf.entry_shape, EntryShape::RawMemory | EntryShape::Framed)
                && let Some(saved_budget) =
                    crate::emacs_core::bytecode::vm::charge_bytecode_frame_bytes(
                        ctx_ref,
                        leaf.frame_bytes,
                    )
            {
                let bt_count = ctx_ref.specpdl.len();
                // SAFETY: `args_ptr` addresses `nargs` live tagged words for
                // the call, and the backtrace frame roots `bt_fun` and args.
                unsafe {
                    ctx_ref.push_backtrace_frame_from_native_args(bt_fun, args_ptr, nargs);
                }
                ctx_ref.depth += 1;
                let run = if leaf.entry_shape == EntryShape::RawMemory {
                    let mut bits: i64 = 0;
                    // SAFETY: `frame_args` addresses `leaf.arity` live words of a
                    // frameless memory-ABI leaf; `ctx_ref` is the dormant Context.
                    let status = unsafe {
                        leaf.entry_call_raw_memory(
                            std::ptr::from_mut(ctx_ref).cast::<u8>(),
                            bc.jit_constant_base(),
                            frame_args,
                            &mut bits,
                        )
                    };
                    if status == STATUS_OK {
                        #[cfg(any(test, debug_assertions, feature = "test-support"))]
                        crate::emacs_core::jit::cache::NATIVE_OK_COUNT
                            .fetch_add(1, Ordering::Relaxed);
                        if ctx_ref.pop_native_backtrace_frame(bt_count) {
                            ctx_ref.depth -= 1;
                            crate::emacs_core::bytecode::vm::release_bytecode_frame(
                                ctx_ref,
                                saved_budget,
                            );
                            // SAFETY: `out` is the generated code's result stack slot.
                            unsafe { *out = bits };
                            return STATUS_OK;
                        }
                        dispatch::FastRun::Done(unsafe {
                            /* SAFETY: JIT constant-pool word */
                            Value::from_bits(bits as usize)
                        })
                    } else {
                        dispatch::FastRun::Raw(status)
                    }
                } else {
                    let key = bc.jit_constant_base() as usize as u64 | SpecSlot::KEY_FRAMED;
                    // SAFETY: `ctx_ref` is dormant, `leaf` is pinned, `frame_args` has `leaf.arity` words.
                    match unsafe {
                        dispatch::call_spec_framed_run(
                            std::ptr::from_mut(ctx_ref).cast::<u8>(),
                            leaf,
                            key,
                            frame_args,
                        )
                    } {
                        NativeRun::Ok(bits) => {
                            #[cfg(any(test, debug_assertions, feature = "test-support"))]
                            crate::emacs_core::jit::cache::NATIVE_OK_COUNT
                                .fetch_add(1, Ordering::Relaxed);
                            if ctx_ref.pop_native_backtrace_frame(bt_count) {
                                ctx_ref.depth -= 1;
                                crate::emacs_core::bytecode::vm::release_bytecode_frame(
                                    ctx_ref,
                                    saved_budget,
                                );
                                // SAFETY: `out` is the generated code's result stack slot.
                                unsafe { *out = bits as i64 };
                                return STATUS_OK;
                            }
                            dispatch::FastRun::Done(unsafe {
                                /* SAFETY: JIT constant-pool word */
                                Value::from_bits(bits)
                            })
                        }
                        NativeRun::Signal if shim_panic_pending() => {
                            // SAFETY: `args_ptr` is the caller's live call-args slot.
                            unsafe { ctx_ref.detach_native_frames_into(args_ptr) };
                            crate::emacs_core::bytecode::vm::release_bytecode_frame(
                                ctx_ref,
                                saved_budget,
                            );
                            return STATUS_SIGNAL;
                        }
                        other => dispatch::FastRun::Framed(other),
                    }
                };
                // SAFETY: `ctx`, `callee_val`, `leaf`, `args_ptr[..nargs]`, and `out`
                // uphold `call_spec_finish`'s live native activation contract.
                return unsafe {
                    dispatch::call_spec_finish(
                        ctx,
                        callee_val,
                        leaf,
                        args_ptr,
                        nargs,
                        out,
                        bt_count,
                        run,
                        saved_budget,
                    )
                };
            }
        }
        if bt_fun.bits() == callee_val.bits() {
            // SAFETY: `callee_val` was materialized and `leaf_ptr` was armed above.
            return unsafe {
                neovm_jit_call_bytecode_leaf_contained(
                    ctx, callee_val, leaf_ptr, args_ptr, nargs, out,
                )
            };
        }
        return unsafe { neovm_jit_call_general(ctx, func_val, args_ptr, nargs, out) };
    }
    if bt_fun.bits() == callee_val.bits() {
        // SAFETY: `ctx` is live, `args_ptr` addresses `nargs` tagged words, `out` is writable.
        return unsafe { neovm_jit_call_bytecode_slow(ctx, func_val, args_ptr, nargs, out) };
    }
    // SAFETY: `ctx` is live, `args_ptr` addresses `nargs` tagged words, and `out` is writable.
    unsafe { neovm_jit_call_general(ctx, func_val, args_ptr, nargs, out) }
}

/// Contained entry for an already-armed bytecode leaf declined by
/// [`neovm_jit_call`]'s uncontained `RawMemory` fast path (framed leaves,
/// `&optional`/`&rest` marshaling, register-ABI leaves, unstamped or
/// over-budget frames).
///
/// # Safety
/// `func_val` must be a materialized bytecode value, `leaf_ptr` must be a live
/// leaf armed for `func_val`, and `ctx`/`args_ptr`/`out` must satisfy
/// [`neovm_jit_call`]'s contract.
#[inline(never)]
unsafe fn neovm_jit_call_bytecode_leaf_contained(
    ctx: *mut u8,
    func_val: Value,
    leaf_ptr: *const CompiledLeaf,
    args_ptr: *const i64,
    nargs: usize,
    out: *mut i64,
) -> i64 {
    jit_shim_contain!(detach args_ptr, ctx, STATUS_SIGNAL, {
        {
            // SAFETY: seam-provided dormant Context (fn-level contract).
            let ctx_ref = unsafe { &mut *(ctx as *mut Context) };
            // SAFETY: caller materialized `func_val` and resolved `leaf_ptr`.
            let bc = unsafe { func_val.bytecode_data_materialized_by_caller() };
            let leaf = unsafe { &*leaf_ptr };
            if let Some(outcome) = unsafe {
                Vm::run_leaf_native_to_native(
                    ctx_ref,
                    func_val,
                    func_val,
                    bc,
                    leaf,
                    args_ptr,
                    nargs,
                    crate::emacs_core::bytecode::vm::CalleeFrameArgs::CallerSlot,
                )
            } {
                // SAFETY: `out` is the calling JIT frame's writable `i64` result slot.
                return unsafe { native_call_status(outcome, out) };
            }
        }
        // SAFETY: `ctx`, `args_ptr[..nargs]`, and `out` satisfy `neovm_jit_call`'s contract.
        unsafe { neovm_jit_call_stack_fallback(ctx, func_val, args_ptr, nargs, out) }
    })
}

/// Contained slow path for a bytecode value when [`neovm_jit_call`] did not
/// resolve an armed leaf on the uncontained fast path (unarmed, quit pending,
/// debugger armed, depth overflow, stack probe due, or unmaterialized stub).
///
/// # Safety
/// Same contract as [`neovm_jit_call`].
#[inline(never)]
unsafe fn neovm_jit_call_bytecode_slow(
    ctx: *mut u8,
    func_val: Value,
    args_ptr: *const i64,
    nargs: usize,
    out: *mut i64,
) -> i64 {
    jit_shim_contain!(detach args_ptr, ctx, STATUS_SIGNAL, {
        {
            // SAFETY: seam-provided dormant Context (fn-level contract).
            let ctx_ref = unsafe { &mut *(ctx as *mut Context) };
            if ctx_ref.maybe_quit_hot_ok()
                // SAFETY: `args_ptr` addresses `nargs` live tagged words.
                && let Some(outcome) = unsafe {
                    Vm::call_armed_bytecode_value_native(ctx_ref, func_val, args_ptr, nargs)
                }
            {
                // SAFETY: `out` is the calling JIT frame's writable `i64` result slot.
                return unsafe { native_call_status(outcome, out) };
            }
        }
        // SAFETY: `ctx`, `args_ptr[..nargs]`, and `out` satisfy `neovm_jit_call`'s contract.
        unsafe { neovm_jit_call_stack_fallback(ctx, func_val, args_ptr, nargs, out) }
    })
}

/// Deliver a native-to-native call's outcome to the generated code.
///
/// # Safety
/// `out` must point to a writable `i64` result slot owned by the caller.
#[inline(always)]
unsafe fn native_call_status(
    outcome: crate::emacs_core::jit::cache::NativeCallOutcome,
    out: *mut i64,
) -> i64 {
    use crate::emacs_core::jit::cache::NativeCallOutcome;
    match outcome {
        NativeCallOutcome::Value(value) => {
            // SAFETY: `out` is the generated code's result slot.
            unsafe { *out = value.bits() as i64 };
            STATUS_OK
        }
        NativeCallOutcome::FlowStashed => STATUS_SIGNAL,
        // `run_leaf_native_to_native` resolves its own Fallback through the
        // interpreter rerun.
        NativeCallOutcome::Fallback => {
            unreachable!("Fallback outcome at the generic call shim")
        }
    }
}

/// [`neovm_jit_call`] for every non-bytecode callee, under its own panic
/// containment so [`neovm_jit_call`] can tail-call it directly.
///
/// # Safety
/// Same contract as [`neovm_jit_call`]: `ctx` is the live dormant owner
/// [`Context`], `args_ptr` addresses `nargs` readable tagged words, and `out`
/// points to a writable `i64` result slot.
#[inline(never)]
unsafe fn neovm_jit_call_general(
    ctx: *mut u8,
    func_val: Value,
    args_ptr: *const i64,
    nargs: usize,
    out: *mut i64,
) -> i64 {
    jit_shim_contain!(detach args_ptr, ctx, STATUS_SIGNAL, {
        {
            // SAFETY: seam-provided dormant Context (fn-level contract).
            // SAFETY (owner chain): this typed owner is not used after the raw
            // fallback/continuation; its last access ends first (condition c absent).
            let ctx_ref = unsafe { &mut *(ctx as *mut Context) };
            if ctx_ref.maybe_quit_hot_ok() {
                // `(apply F ...)` into a compiled F, also without leaving native
                // code.
                if nargs >= 2
                    && func_val.as_bare_symbol_id() == Some(Vm::apply_builtin_id())
                    && let Some(outcome) =
                        // SAFETY: `out` is the calling JIT frame's writable `i64` result slot.
                        unsafe { Vm::call_apply_native(ctx_ref, func_val, args_ptr, nargs) }
                {
                    // SAFETY: `out` is the calling JIT frame's writable `i64` result slot.
                    return unsafe { native_call_status(outcome, out) };
                }
                if let Some(sym_id) = func_val.as_bare_symbol_id()
                    && !ctx_ref.debug_on_next_call_is_armed()
                {
                    use crate::emacs_core::bytecode::vm::JitBareSymbolTarget;
                    match Vm::resolve_bare_symbol_for_jit(ctx_ref, sym_id) {
                        JitBareSymbolTarget::ByteCode(callee) => {
                            // Dynamic symbol-to-bytecode call (e.g. `(funcall cmpfun ...)`
                            // where `cmpfun` is a symbol naming a compiled function): enter
                            // the armed leaf directly from `args_ptr` without staging onto
                            // `bc_buf`, scratch rooting, `Vm` construction, or a second
                            // argument copy in `dispatch_bytecode_call_from_stack`.
                            // SAFETY: `args_ptr` addresses `nargs` live tagged words for
                            // the call, and `callee` stays rooted via `sym_id`'s function
                            // cell + `cache::pin_redefined_function`.
                            if let Some(outcome) = unsafe {
                                Vm::call_armed_symbol_bytecode_native(
                                    ctx_ref, func_val, callee, args_ptr, nargs,
                                )
                            } {
                                // SAFETY: `out` is the calling JIT frame's writable `i64` result slot.
                                return unsafe { native_call_status(outcome, out) };
                            }
                        }
                        JitBareSymbolTarget::Builtin(callee) => {
                            // `screen_fixed_builtin` handles live `SubrObj` cells
                            // (the common case for installed builtins). Static-table
                            // builtins resolve to a bare-symbol `raw_value()` and
                            // screen out to the staged `call_resolved_builtin_symbol_for_jit`
                            // path below.
                            if let Some(entry) =
                                dispatch::screen_fixed_builtin(callee.raw_value(), nargs)
                            {
                                // Direct fixed-arity builtin call straight from `args_ptr`,
                                // skipping `bc_buf` staging/truncation.
                                // SAFETY: `entry` was screened against the live subr for
                                // `nargs`, and `args_ptr` addresses `nargs` live tagged words.
                                let res = unsafe {
                                    dispatch::run_screened_fixed_builtin(
                                        ctx_ref, sym_id, entry, args_ptr, nargs,
                                    )
                                };
                                // SAFETY: `out` is the calling JIT frame's writable `i64` result slot.
                                return unsafe { jit_call_status(res, out) };
                            }
                            let args_start = ctx_ref.bc_buf.len();
                            // SAFETY: generated code stored `nargs` words at args_ptr, and
                            // `Value` is that word.
                            ctx_ref.bc_buf.extend_from_slice(unsafe {
                                core::slice::from_raw_parts(args_ptr as *const Value, nargs)
                            });
                            // SAFETY: this shim just staged `nargs` words at `bc_buf[args_start..]`.
                            let res = unsafe {
                                Vm::call_resolved_builtin_symbol_for_jit(
                                    ctx_ref, func_val, args_start, nargs, callee,
                                )
                            };
                            ctx_ref.bc_buf.truncate(args_start);
                            // SAFETY: `out` is the calling JIT frame's writable `i64` result slot.
                            return unsafe { jit_call_status(res, out) };
                        }
                        JitBareSymbolTarget::Generic => {}
                    }
                }
                let args_start = ctx_ref.bc_buf.len();
                // SAFETY: generated code stored `nargs` words at args_ptr, and
                // `Value` is that word.
                ctx_ref.bc_buf.extend_from_slice(unsafe {
                    core::slice::from_raw_parts(args_ptr as *const Value, nargs)
                });
                // `maybe_quit_hot_ok` above tested exactly `maybe_quit`'s
                // fast-path condition (the same loads, the asynchronous word
                // included) and nothing between here and there can set any of
                // them on this thread, so the generic path does not poll a
                // second time.
                let saved = save_scratch_gc_roots();
                // The callee is not on bc_buf, so it needs an explicit scratch
                // root across the call (which may GC); the arguments are
                // already rooted on bc_buf.
                push_scratch_gc_root(func_val);
                let mut vm = Vm::from_context(ctx_ref);
                let res = /* SAFETY: this shim just staged nargs words at bc_buf[args_start..]. */ unsafe { vm.call_for_jit_stack(func_val, args_start, nargs) };
                vm.bc_buf_truncate(args_start);
                restore_scratch_gc_roots(saved);
                return unsafe { jit_call_status(res, out) };
            }
        }
        // SAFETY: `ctx`, `args_ptr[..nargs]`, and `out` satisfy `neovm_jit_call`'s contract.
        unsafe { neovm_jit_call_stack_fallback(ctx, func_val, args_ptr, nargs, out) }
    })
}

/// Full stack-staged fallback inside an enclosing `jit_shim_contain!` frame:
/// runs `maybe_quit()` and dispatches through `Vm::call_for_jit_stack`.
///
/// # Safety
/// Same contract as [`neovm_jit_call`]; caller must already be inside a
/// `jit_shim_contain!` frame.
#[inline(never)]
unsafe fn neovm_jit_call_stack_fallback(
    ctx: *mut u8,
    func_val: Value,
    args_ptr: *const i64,
    nargs: usize,
    out: *mut i64,
) -> i64 {
    let saved = save_scratch_gc_roots();
    // The callee is not on bc_buf, so it needs an explicit scratch root across
    // the call (which may GC); the arguments go straight onto the GC-traced
    // bc_buf below, so they are rooted there — no LispArgVec, no per-arg root.
    push_scratch_gc_root(func_val);
    // SAFETY: see the function-level contract — seam-provided, dormant, single
    // mutator thread.
    // SAFETY (owner chain): Context work here uses this owner or its
    // typed reborrows; no older-raw callback intervenes before its last use
    // (condition b absent).
    let ctx = unsafe { &mut *(ctx as *mut Context) };
    let status = match ctx.maybe_quit() {
        Err(flow) => {
            stash_pending_flow(flow);
            STATUS_SIGNAL
        }
        Ok(()) => {
            // Push the native call-args slot straight onto bc_buf (GC-traced,
            // so the args are rooted across the call); the fast subr path reads
            // them in place. Truncate back afterwards.
            let args_start = ctx.bc_buf.len();
            // SAFETY: the generated code stored exactly `nargs` argument
            // words at `args_ptr` (its call-args slot) immediately before
            // this call, and `Value` is that word.
            ctx.bc_buf.extend_from_slice(unsafe {
                core::slice::from_raw_parts(args_ptr as *const Value, nargs)
            });
            let mut vm = Vm::from_context(ctx);
            let res = /* SAFETY: this shim just staged nargs words at bc_buf[args_start..]. */ unsafe { vm.call_for_jit_stack(func_val, args_start, nargs) };
            vm.bc_buf_truncate(args_start);
            unsafe { jit_call_status(res, out) }
        }
    };
    restore_scratch_gc_roots(saved);
    status
}

/// Deliver a call shim's result to the generated code: the value bits through
/// its result slot, or the `Flow` stashed for the seam to re-raise.
///
/// # Safety
/// `out` must point to a writable `i64` result slot valid for the duration of
/// the call.
#[inline]
unsafe fn jit_call_status(res: Result<Value, Flow>, out: *mut i64) -> i64 {
    match res {
        Ok(value) => {
            unsafe { *out = value.bits() as i64 };
            STATUS_OK
        }
        Err(flow) => {
            stash_pending_flow(flow);
            STATUS_SIGNAL
        }
    }
}

/// `apply` a function from JIT code with the interpreter's `Op::Apply`
/// semantics (quit poll first, last argument spread as a list, writeback, NO
/// nesting-depth guard — see `Vm::apply_for_jit`). Same SAFETY contract as
/// [`neovm_jit_call`].
/// # Safety
/// `ctx` is the live owner `Context` the JIT frame was entered with and stays valid for
/// the whole call.
/// `args_ptr` points to readable words owned by the caller for the duration of the call.
/// `out` points to a writable `i64` slot owned by the calling frame.
/// The call comes from generated code holding the frame, or from a Rust
/// caller that upholds this contract.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn neovm_jit_apply(
    ctx: *mut u8,
    func_bits: i64,
    args_ptr: *const i64,
    nargs: i64,
    out: *mut i64,
) -> i64 {
    jit_shim_contain!(ctx, STATUS_SIGNAL, {
        let func_val = unsafe {
            /* SAFETY: JIT constant-pool word */
            Value::from_bits(func_bits as usize)
        };
        let nargs = nargs as usize;
        let saved = save_scratch_gc_roots();
        push_scratch_gc_root(func_val);
        let mut args = LispArgVec::new();
        for i in 0..nargs {
            // SAFETY: the generated code stored exactly `nargs` argument words at
            // `args_ptr` (its call-args stack slot) immediately before this call.
            let v = unsafe {
                /* SAFETY: JIT constant-pool word */
                Value::from_bits({ *args_ptr.add(i) } as usize)
            };
            push_scratch_gc_root(v);
            args.push(v);
        }
        // SAFETY: see neovm_jit_call's function-level contract.
        // SAFETY (owner chain): Context work here uses this owner or its
        // typed reborrows; no older-raw callback intervenes before its last use
        // (condition b absent).
        let ctx = unsafe { &mut *(ctx as *mut Context) };
        let status = match ctx.maybe_quit() {
            Err(flow) => {
                stash_pending_flow(flow);
                STATUS_SIGNAL
            }
            Ok(()) => {
                let mut vm = Vm::from_context(ctx);
                match vm.apply_for_jit(func_val, args) {
                    Ok(value) => {
                        // SAFETY: `out` is the generated code's result stack slot.
                        unsafe { *out = value.bits() as i64 };
                        STATUS_OK
                    }
                    Err(flow) => {
                        stash_pending_flow(flow);
                        STATUS_SIGNAL
                    }
                }
            }
        };
        restore_scratch_gc_roots(saved);
        status
    })
}

/// THE runtime-shim table: every `#[unsafe(no_mangle)] extern "C"` shim
/// generated code may call, paired with its address. It serves two jobs that
/// used to be three drifting copies:
///
/// 1. `#[used]` DCE anchor. These functions are referenced only by ADDRESS
///    (`builder.symbol`) from the JIT and by NAME (undefined import) from an
///    AOT `.so` — neither is a static call the linker sees, so
///    `--gc-sections` could drop them and `-rdynamic` would then have nothing
///    to export. Holding their addresses here pins them.
/// 2. The JIT module's symbol table, via [`register_shims`]. Before this
///    table the JIT builder hand-listed 27 of the 44 shims; the other 17
///    resolved only through cranelift-jit's `dlsym` fallback — which works in
///    the exported `neomacs` binary and FAILS in a unit-test binary
///    ("can't resolve symbol neovm_jit_make_float"). That is why the float
///    lowering had never been exercised by a unit test.
///
/// The NAME list an AOT `.so` may import stays in `shim_names.rs` (it is
/// `include!`d by two build scripts, which cannot see this table);
/// `shim_table_tests` pins the two sets equal.
///
/// Fn-pointer addresses live in a `Sync` newtype so they can sit in a
/// `static` (raw pointers aren't `Sync`).
#[repr(transparent)]
pub(crate) struct ShimAddr(*const ());
// SAFETY: `ShimAddr` holds a code address that is never dereferenced or mutated
// through this static — it is link-time anchoring metadata only, sound to share.
unsafe impl Sync for ShimAddr {}

#[used]
pub(crate) static JIT_SHIM_TABLE: &[(&str, ShimAddr)] = &[
    (
        "neovm_jit_unobserved_collection_owner",
        ShimAddr(neovm_value::tagged::gc::neovm_jit_unobserved_collection_owner as *const ()),
    ),
    (
        "neovm_jit_string_collection_write",
        ShimAddr(super::collection_journal::neovm_jit_string_collection_write as *const ()),
    ),
    (
        "neovm_jit_hof_length",
        ShimAddr(super::hof_runtime::neovm_jit_hof_length as *const ()),
    ),
    (
        "neovm_jit_hof_start",
        ShimAddr(super::hof_runtime::neovm_jit_hof_start as *const ()),
    ),
    (
        "neovm_jit_hof_store",
        ShimAddr(super::hof_runtime::neovm_jit_hof_store as *const ()),
    ),
    (
        "neovm_jit_hof_cursor",
        ShimAddr(super::hof_runtime::neovm_jit_hof_cursor as *const ()),
    ),
    (
        "neovm_jit_hof_finish",
        ShimAddr(super::hof_runtime::neovm_jit_hof_finish as *const ()),
    ),
    (
        "neovm_jit_hof_abort",
        ShimAddr(super::hof_runtime::neovm_jit_hof_abort as *const ()),
    ),
    ("neovm_jit_apply", ShimAddr(neovm_jit_apply as *const ())),
    ("neovm_jit_aref", ShimAddr(neovm_jit_aref as *const ())),
    ("neovm_jit_aset", ShimAddr(neovm_jit_aset as *const ())),
    ("neovm_jit_assq", ShimAddr(neovm_jit_assq as *const ())),
    ("neovm_jit_memq", ShimAddr(neovm_jit_memq as *const ())),
    ("neovm_jit_setcar", ShimAddr(neovm_jit_setcar as *const ())),
    ("neovm_jit_setcdr", ShimAddr(neovm_jit_setcdr as *const ())),
    (
        "neovm_jit_arith_generic",
        ShimAddr(neovm_jit_arith_generic as *const ()),
    ),
    (
        "neovm_jit_arith_spec",
        ShimAddr(neovm_jit_arith_spec as *const ()),
    ),
    (
        "neovm_jit_backedge",
        ShimAddr(neovm_jit_backedge as *const ()),
    ),
    (
        "neovm_jit_builtin1",
        ShimAddr(neovm_jit_builtin1 as *const ()),
    ),
    (
        "neovm_jit_builtin2",
        ShimAddr(neovm_jit_builtin2 as *const ()),
    ),
    (
        "neovm_jit_builtin3",
        ShimAddr(neovm_jit_builtin3 as *const ()),
    ),
    (
        "neovm_jit_builtin_slice",
        ShimAddr(neovm_jit_builtin_slice as *const ()),
    ),
    ("neovm_jit_call", ShimAddr(neovm_jit_call as *const ())),
    (
        "neovm_jit_call_spec",
        ShimAddr(neovm_jit_call_spec as *const ()),
    ),
    (
        "neovm_jit_call_subr_spec",
        ShimAddr(neovm_jit_call_subr_spec as *const ()),
    ),
    (
        "neovm_jit_cbsym_read",
        ShimAddr(neovm_jit_cbsym_read as *const ()),
    ),
    (
        "neovm_jit_cbsym_move",
        ShimAddr(neovm_jit_cbsym_move as *const ()),
    ),
    (
        "neovm_jit_cbsym_spec",
        ShimAddr(neovm_jit_cbsym_spec as *const ()),
    ),
    ("neovm_jit_cons", ShimAddr(neovm_jit_cons as *const ())),
    (
        "neovm_jit_make_float",
        ShimAddr(neovm_jit_make_float as *const ()),
    ),
    (
        "neovm_jit_eq_incl_props_spec",
        ShimAddr(neovm_jit_eq_incl_props_spec as *const ()),
    ),
    (
        "neovm_jit_fboundp_spec",
        ShimAddr(neovm_jit_fboundp_spec as *const ()),
    ),
    (
        "neovm_jit_eq_slow",
        ShimAddr(neovm_jit_eq_slow as *const ()),
    ),
    (
        "neovm_jit_gc_push",
        ShimAddr(neovm_jit_gc_push as *const ()),
    ),
    (
        "neovm_jit_gc_push_many",
        ShimAddr(neovm_jit_gc_push_many as *const ()),
    ),
    (
        "neovm_jit_gc_restore",
        ShimAddr(neovm_jit_gc_restore as *const ()),
    ),
    (
        "neovm_jit_gc_save",
        ShimAddr(neovm_jit_gc_save as *const ()),
    ),
    (
        "neovm_jit_rootwin_grow",
        ShimAddr(neovm_jit_rootwin_grow as *const ()),
    ),
    (
        "neovm_jit_integerp_slow",
        ShimAddr(neovm_jit_integerp_slow as *const ()),
    ),
    ("neovm_jit_list", ShimAddr(neovm_jit_list as *const ())),
    (
        "neovm_jit_match_handler",
        ShimAddr(neovm_jit_match_handler as *const ()),
    ),
    (
        "neovm_jit_named_builtin",
        ShimAddr(neovm_jit_named_builtin as *const ()),
    ),
    (
        "neovm_jit_numberp_slow",
        ShimAddr(neovm_jit_numberp_slow as *const ()),
    ),
    (
        "neovm_jit_pop_handler",
        ShimAddr(neovm_jit_pop_handler as *const ()),
    ),
    (
        "neovm_jit_pred_spec",
        ShimAddr(neovm_jit_pred_spec as *const ()),
    ),
    (
        "neovm_jit_push_catch",
        ShimAddr(neovm_jit_push_catch as *const ()),
    ),
    (
        "neovm_jit_push_cc",
        ShimAddr(neovm_jit_push_cc as *const ()),
    ),
    (
        "neovm_jit_push_cc_raw",
        ShimAddr(neovm_jit_push_cc_raw as *const ()),
    ),
    (
        "neovm_jit_save_current_buffer",
        ShimAddr(neovm_jit_save_current_buffer as *const ()),
    ),
    (
        "neovm_jit_save_excursion",
        ShimAddr(neovm_jit_save_excursion as *const ()),
    ),
    (
        "neovm_jit_save_restriction",
        ShimAddr(neovm_jit_save_restriction as *const ()),
    ),
    (
        "neovm_jit_save_window_excursion",
        ShimAddr(neovm_jit_save_window_excursion as *const ()),
    ),
    ("neovm_jit_switch", ShimAddr(neovm_jit_switch as *const ())),
    (
        "neovm_jit_switch_stale",
        ShimAddr(neovm_jit_switch_stale as *const ()),
    ),
    (
        "neovm_jit_stack_check",
        ShimAddr(neovm_jit_stack_check as *const ()),
    ),
    (
        "neovm_jit_symbolp_slow",
        ShimAddr(neovm_jit_symbolp_slow as *const ()),
    ),
    ("neovm_jit_throw", ShimAddr(neovm_jit_throw as *const ())),
    (
        "neovm_jit_throw_with_symbols",
        ShimAddr(neovm_jit_throw_with_symbols as *const ()),
    ),
    ("neovm_jit_unbind", ShimAddr(neovm_jit_unbind as *const ())),
    (
        "neovm_jit_unwind_protect",
        ShimAddr(neovm_jit_unwind_protect as *const ()),
    ),
    (
        "neovm_jit_varbind",
        ShimAddr(neovm_jit_varbind as *const ()),
    ),
    ("neovm_jit_varref", ShimAddr(neovm_jit_varref as *const ())),
    ("neovm_jit_varset", ShimAddr(neovm_jit_varset as *const ())),
    (
        "neovm_jit_tier_request",
        ShimAddr(super::super::tier2::neovm_jit_tier_request as *const ()),
    ),
    (
        "neovm_jit_t2_call_prof",
        ShimAddr(super::t2_profile::neovm_jit_t2_call_prof as *const ()),
    ),
    (
        "neovm_jit_t2_call_subr_prof",
        ShimAddr(super::t2_profile::neovm_jit_t2_call_subr_prof as *const ()),
    ),
    (
        "neovm_jit_t2_call_feedback_prof",
        ShimAddr(super::t2_profile::neovm_jit_t2_call_feedback_prof as *const ()),
    ),
    (
        "neovm_jit_t2_call_feedback_census",
        ShimAddr(super::t2_profile::neovm_jit_t2_call_feedback_census as *const ()),
    ),
    (
        "neovm_jit_t2_call_use_prof",
        ShimAddr(super::t2_profile::neovm_jit_t2_call_use_prof as *const ()),
    ),
    (
        "neovm_jit_t2_apply_use_prof",
        ShimAddr(super::t2_profile::neovm_jit_t2_apply_use_prof as *const ()),
    ),
    (
        "neovm_jit_t2_record_call_use_target",
        ShimAddr(super::t2_profile::neovm_jit_t2_record_call_use_target as *const ()),
    ),
    (
        "neovm_jit_direct_slow",
        ShimAddr(super::direct_call::neovm_jit_direct_slow as *const ()),
    ),
    (
        "neovm_jit_call_census",
        ShimAddr(super::call_census::neovm_jit_call_census as *const ()),
    ),
    (
        "neovm_jit_call_spec_census",
        ShimAddr(super::dispatch::neovm_jit_call_spec_census as *const ()),
    ),
    (
        "neovm_jit_direct_framed",
        ShimAddr(super::direct_call::neovm_jit_direct_framed as *const ()),
    ),
    (
        "neovm_jit_t2_record_array_use",
        ShimAddr(neovm_jit_t2_record_array_use as *const ()),
    ),
    (
        "neovm_jit_sqrt_binding_valid",
        ShimAddr(neovm_jit_sqrt_binding_valid as *const ()),
    ),
    (
        "neovm_jit_aset_collection",
        ShimAddr(neovm_jit_aset_collection as *const ()),
    ),
    (
        "neovm_jit_varset_collection",
        ShimAddr(neovm_jit_varset_collection as *const ()),
    ),
    (
        "neovm_jit_varbind_collection",
        ShimAddr(neovm_jit_varbind_collection as *const ()),
    ),
    (
        "neovm_jit_unbind_collection",
        ShimAddr(neovm_jit_unbind_collection as *const ()),
    ),
    (
        "neovm_jit_setcar_collection",
        ShimAddr(neovm_jit_setcar_collection as *const ()),
    ),
    (
        "neovm_jit_setcdr_collection",
        ShimAddr(neovm_jit_setcdr_collection as *const ()),
    ),
];

/// Register every shim in [`JIT_SHIM_TABLE`] with a JIT module builder. Both
/// tiers' builders call this, so a shim that exists is a shim the JIT can
/// resolve — in the production binary and in a test binary alike.
pub(crate) fn register_shims(builder: &mut cranelift_jit::JITBuilder) {
    for (name, addr) in JIT_SHIM_TABLE {
        builder.symbol(*name, addr.0 as *const u8);
    }
}

#[cfg(test)]
#[path = "shims/tests/shim_table_test.rs"]
mod shim_table_tests;

#[cfg(test)]
#[path = "shims/tests/collection_store_imports.rs"]
mod collection_store_import_tests;

#[cfg(test)]
thread_local! {
    /// Test hook: calls that reached `neovm_jit_eq_slow` — generated code
    /// calls it only when an operand is a veclike (the inline prefilter).
    pub(crate) static EQ_SLOW_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Test hook: calls that reached `neovm_jit_symbolp_slow` — generated
    /// code calls it only for a veclike operand (the inline prefilter).
    pub(crate) static SYMBOLP_SLOW_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Slow path for `eq` when the raw bits differ: only `symbols-with-pos` can
/// still make two differing values `eq`. Read-only on the Context; never
/// allocates, GCs, or signals — a plain value-returning helper.
///
/// Generated code calls this only when at least one operand carries the
/// veclike tag (a symbol-with-pos is a veclike); AOT objects built before
/// that prefilter call it for every mismatch, which answers the same.
///
/// # Safety
/// Same vmctx contract as [`neovm_jit_call`], but only a shared read.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn neovm_jit_eq_slow(ctx: *mut u8, a: i64, b: i64) -> i64 {
    #[cfg(test)]
    EQ_SLOW_CALLS.with(|c| c.set(c.get() + 1));
    let a = unsafe {
        /* SAFETY: JIT constant-pool word */
        Value::from_bits(a as usize)
    };
    let b = unsafe {
        /* SAFETY: JIT constant-pool word */
        Value::from_bits(b as usize)
    };
    // SAFETY: seam-provided dormant Context; read-only access.
    // SAFETY (owner chain): Context work here uses this owner or its
    // typed reborrows; no older-raw callback intervenes before its last use
    // (condition b absent).
    let ctx = unsafe { &*(ctx as *const Context) };
    let eq = ctx.symbols_with_pos_enabled && neovm_value::value::eq_value_swp(&a, &b, true);
    // The inline prefilter's premise: two differing values neither of which
    // is a veclike are never `eq`, whatever `symbols-with-pos-enabled` says.
    debug_assert!(
        !eq || a.bits() == b.bits() || a.is_veclike() || b.is_veclike(),
        "differing non-veclike values came out eq: the JIT prefilter is unsound"
    );
    (if eq {
        Value::T.bits()
    } else {
        Value::NIL.bits()
    }) as i64
}

/// Slow path for `symbolp` when the value's tag is not Symbol: only a
/// symbol-with-pos (a veclike) can still count, and only while
/// `symbols-with-pos-enabled`. Read-only; never allocates, GCs, or signals.
///
/// # Safety
/// Same read-only vmctx contract as [`neovm_jit_eq_slow`].
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn neovm_jit_symbolp_slow(ctx: *mut u8, v: i64) -> i64 {
    #[cfg(test)]
    SYMBOLP_SLOW_CALLS.with(|c| c.set(c.get() + 1));
    let v = unsafe {
        /* SAFETY: JIT constant-pool word */
        Value::from_bits(v as usize)
    };
    // SAFETY: seam-provided dormant Context; read-only access.
    // SAFETY (owner chain): Context work here uses this owner or its
    // typed reborrows; no older-raw callback intervenes before its last use
    // (condition b absent).
    let ctx = unsafe { &*(ctx as *const Context) };
    let is_sym = ctx.symbols_with_pos_enabled && v.is_symbol_with_pos();
    (if is_sym {
        Value::T.bits()
    } else {
        Value::NIL.bits()
    }) as i64
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    /// Test hook: calls that reached `neovm_jit_varref` instead of the inline
    /// plain-cell read. The feature arm is what a core test build sees;
    /// production without test-support does not store the census.
    pub(crate) static VARREF_SHIM_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Test hooks: calls that reached `neovm_jit_varset`, `_varbind` and
    /// `_unbind` instead of an inline variable op (`inline_vars`).
    pub(crate) static VARSET_SHIM_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(crate) static VARBIND_SHIM_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(crate) static UNBIND_SHIM_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Copied var-shim census. The counters stay in this module.
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn var_shim_calls() -> (usize, usize, usize, usize) {
    (
        VARREF_SHIM_CALLS.with(std::cell::Cell::get),
        VARSET_SHIM_CALLS.with(std::cell::Cell::get),
        VARBIND_SHIM_CALLS.with(std::cell::Cell::get),
        UNBIND_SHIM_CALLS.with(std::cell::Cell::get),
    )
}

/// Read a variable from JIT code (`Op::VarRef` semantics via
/// `Vm::varref_for_jit`). Writes the value through `out` and returns
/// [`STATUS_OK`], or stashes the `Flow` (e.g. `void-variable`) and returns
/// [`STATUS_SIGNAL`]. SAFETY: same vmctx contract as [`neovm_jit_call`].
/// # Safety
/// `ctx` is the live owner `Context` the JIT frame was entered with and stays valid for
/// the whole call.
/// `out` points to a writable `i64` slot owned by the calling frame.
/// The call comes from generated code holding the frame, or from a Rust
/// caller that upholds this contract.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn neovm_jit_varref(ctx: *mut u8, sym: i64, out: *mut i64) -> i64 {
    #[cfg(any(test, feature = "test-support"))]
    VARREF_SHIM_CALLS.with(|c| c.set(c.get() + 1));
    jit_shim_contain!(ctx, STATUS_SIGNAL, {
        use neovm_value::intern::SymId;
        // SAFETY: see neovm_jit_call's function-level contract.
        // SAFETY (owner chain): Context work here uses this owner or its
        // typed reborrows; no older-raw callback intervenes before its last use
        // (condition b absent).
        let ctx = unsafe { &mut *(ctx as *mut Context) };
        // SAFETY: round-trip of interned ids stored in shim descriptors (peer seal N8).
        let sym_id = unsafe { SymId::from_raw(sym as u32) };
        // The interpreter's `fast_path_var_ref` first branch, without a Vm:
        // a plain, bound, non-nil value is the answer (28K reads per org
        // font-lock op paid a Vm construction and two frames for it). nil
        // (a possible dedicated buffer-local), unbound, forwarded and
        // buffer-local symbols keep the full path below.
        if let Some(val) = ctx
            .obarray
            .get_by_id(sym_id)
            .and_then(|symbol| symbol.plain_value())
        {
            if !val.is_unbound() && !val.is_nil() {
                // SAFETY: `out` is the generated code's result stack slot.
                unsafe { *out = val.bits() as i64 };
                return STATUS_OK;
            }
        }
        // A buffer-local variable whose BLV cache is loaded for this buffer,
        // a forwarder, a per-buffer slot: still no Vm (P1.4 A1).
        if let Some(value) = ctx.read_var_cached(sym_id) {
            // SAFETY: `out` is the generated code's result stack slot.
            unsafe { *out = value.bits() as i64 };
            return STATUS_OK;
        }
        let mut vm = Vm::from_context(ctx);
        match vm.varref_for_jit(sym_id) {
            Ok(value) => {
                // SAFETY: `out` is the generated code's result stack slot.
                unsafe { *out = value.bits() as i64 };
                STATUS_OK
            }
            Err(flow) => {
                stash_pending_flow(flow);
                STATUS_SIGNAL
            }
        }
    })
}

/// Assign a variable from JIT code (`Op::VarSet` semantics via
/// `Vm::varset_for_jit`; may run variable watchers — arbitrary lisp). Roots the
/// value across the assignment. SAFETY: same vmctx contract as
/// [`neovm_jit_call`].
/// # Safety
/// `ctx` is the live owner `Context` the JIT frame was entered with and stays valid for
/// the whole call.
/// The call comes from generated code holding the frame, or from a Rust
/// caller that upholds this contract.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn neovm_jit_varset_collection(
    ctx: *mut u8,
    sym: i64,
    val: i64,
) -> i64 {
    #[cfg(any(test, feature = "test-support"))]
    VARSET_SHIM_CALLS.with(|c| c.set(c.get() + 1));
    jit_shim_contain!(ctx, STATUS_SIGNAL, {
        use neovm_value::intern::SymId;
        let value = unsafe {
            /* SAFETY: JIT constant-pool word */
            Value::from_bits(val as usize)
        };
        {
            // SAFETY: see neovm_jit_call's function-level contract.
            // SAFETY (owner chain): this typed owner is not used after the raw
            // fallback/continuation; its last access ends first (condition c absent).
            let ctx = unsafe { &mut *(ctx as *mut Context) };
            // A plain cell: one store, no safe point, so no scratch roots and
            // no `Vm` (see `Context::try_set_plain_variable`); likewise a
            // cached buffer-local or forwarded store (P1.4 A2).
            // SAFETY: round-trip of interned ids stored in shim descriptors (peer seal N8).
            if ctx.try_set_plain_variable(unsafe { SymId::from_raw(sym as u32) }, value)
                // SAFETY: round-trip of interned ids stored in shim descriptors (peer seal N8).
                || ctx.try_set_var_cached_compiled(unsafe { SymId::from_raw(sym as u32) }, value)
            {
                return STATUS_OK;
            }
        }
        let saved = save_scratch_gc_roots();
        push_scratch_gc_root(value);
        // SAFETY: see neovm_jit_call's function-level contract.
        // SAFETY (owner chain): Context work here uses this owner or its
        // typed reborrows; no older-raw callback intervenes before its last use
        // (condition b absent).
        let ctx = unsafe { &mut *(ctx as *mut Context) };
        let mut vm = Vm::from_context(ctx);
        // SAFETY: round-trip of interned ids stored in shim descriptors (peer seal N8).
        let status = match vm.varset_for_jit(unsafe { SymId::from_raw(sym as u32) }, value) {
            Ok(()) => STATUS_OK,
            Err(flow) => {
                stash_pending_flow(flow);
                STATUS_SIGNAL
            }
        };
        restore_scratch_gc_roots(saved);
        status
    })
}

// The original host entry remains the direct knob-off call path. The
// collection-aware export is selected during lowering, never by this body.
/// # Safety
/// `ctx` is the live owner `Context` the JIT frame was entered with and stays valid for
/// the whole call.
/// The call comes from generated code holding the frame, or from a Rust
/// caller that upholds this contract.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn neovm_jit_varset(ctx: *mut u8, sym: i64, val: i64) -> i64 {
    #[cfg(any(test, feature = "test-support"))]
    VARSET_SHIM_CALLS.with(|c| c.set(c.get() + 1));
    jit_shim_contain!(ctx, STATUS_SIGNAL, {
        use neovm_value::intern::SymId;
        let value = unsafe {
            /* SAFETY: JIT constant-pool word */
            Value::from_bits(val as usize)
        };
        {
            // SAFETY: see neovm_jit_call's function-level contract.
            // SAFETY (owner chain): this typed owner is not used after the raw
            // fallback/continuation; its last access ends first (condition c absent).
            let ctx = unsafe { &mut *(ctx as *mut Context) };
            // A plain cell: one store, no safe point, so no scratch roots and
            // no `Vm` (see `Context::try_set_plain_variable`); likewise a
            // cached buffer-local or forwarded store (P1.4 A2).
            // SAFETY: round-trip of interned ids stored in shim descriptors (peer seal N8).
            if ctx.try_set_plain_variable(unsafe { SymId::from_raw(sym as u32) }, value)
                // SAFETY: round-trip of interned ids stored in shim descriptors (peer seal N8).
                || ctx.try_set_var_cached(unsafe { SymId::from_raw(sym as u32) }, value)
            {
                return STATUS_OK;
            }
        }
        let saved = save_scratch_gc_roots();
        push_scratch_gc_root(value);
        // SAFETY: see neovm_jit_call's function-level contract.
        // SAFETY (owner chain): Context work here uses this owner or its
        // typed reborrows; no older-raw callback intervenes before its last use
        // (condition b absent).
        let ctx = unsafe { &mut *(ctx as *mut Context) };
        let mut vm = Vm::from_context(ctx);
        // SAFETY: round-trip of interned ids stored in shim descriptors (peer seal N8).
        let status = match vm.varset_for_jit(unsafe { SymId::from_raw(sym as u32) }, value) {
            Ok(()) => STATUS_OK,
            Err(flow) => {
                stash_pending_flow(flow);
                STATUS_SIGNAL
            }
        };
        restore_scratch_gc_roots(saved);
        status
    })
}

/// Dynamically bind a variable (`Op::VarBind` semantics: GNU `Bvarbind`,
/// `specbind(sym, POP)`). Records the pre-bind specpdl depth for the matching
/// `unbind`, or stashes the predicate signal and returns [`STATUS_SIGNAL`].
/// # Safety
/// Same vmctx contract as [`neovm_jit_call`].
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn neovm_jit_varbind_collection(
    ctx: *mut u8,
    sym: i64,
    val: i64,
) -> i64 {
    #[cfg(any(test, feature = "test-support"))]
    VARBIND_SHIM_CALLS.with(|c| c.set(c.get() + 1));
    jit_shim_contain!(ctx, STATUS_SIGNAL, {
        use neovm_value::intern::SymId;
        let value = unsafe {
            /* SAFETY: JIT constant-pool word */
            Value::from_bits(val as usize)
        };
        // SAFETY: see neovm_jit_call's function-level contract.
        // SAFETY (owner chain): Context work here uses this owner or its
        // typed reborrows; no older-raw callback intervenes before its last use
        // (condition b absent).
        let ctx = unsafe { &mut *(ctx as *mut Context) };
        let bind_depth = ctx.specpdl.len();
        // GNU `specbind`'s plain arm first: one swap and a specpdl push, no
        // Lisp and no safe point, so `value` needs no scratch root (the cell
        // holds it from the swap on). Rooting it and going through the
        // general `try_specbind` cost more than the bind itself on a source
        // load, where nearly every `let` is of a plain global.
        // Likewise a cached buffer-local or forwarded bind (P1.4 A3).
        // SAFETY: round-trip of interned ids stored in shim descriptors (peer seal N8).
        if ctx.specbind_plain_untrapped_fast(unsafe { SymId::from_raw(sym as u32) }, value)
            // SAFETY: round-trip of interned ids stored in shim descriptors (peer seal N8).
            || ctx.specbind_cached_compiled(unsafe { SymId::from_raw(sym as u32) }, value)
        {
            ctx.jit_bind_stack.push(bind_depth);
            return STATUS_OK;
        }
        let saved = save_scratch_gc_roots();
        push_scratch_gc_root(value);
        // Both tiers refused: the general `specbind`, without retrying them.
        // SAFETY: round-trip of interned ids stored in shim descriptors (peer seal N8).
        let status = match ctx.specbind_uncached(unsafe { SymId::from_raw(sym as u32) }, value) {
            Ok(()) => {
                ctx.jit_bind_stack.push(bind_depth);
                STATUS_OK
            }
            Err(flow) => {
                stash_pending_flow(flow);
                STATUS_SIGNAL
            }
        };
        restore_scratch_gc_roots(saved);
        status
    })
}

// The original host entry remains the direct knob-off call path. The
// collection-aware export is selected during lowering, never by this body.
/// # Safety
/// `ctx` is the live owner `Context` the JIT frame was entered with and stays valid for
/// the whole call.
/// The call comes from generated code holding the frame, or from a Rust
/// caller that upholds this contract.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn neovm_jit_varbind(ctx: *mut u8, sym: i64, val: i64) -> i64 {
    #[cfg(any(test, feature = "test-support"))]
    VARBIND_SHIM_CALLS.with(|c| c.set(c.get() + 1));
    jit_shim_contain!(ctx, STATUS_SIGNAL, {
        use neovm_value::intern::SymId;
        let value = unsafe {
            /* SAFETY: JIT constant-pool word */
            Value::from_bits(val as usize)
        };
        // SAFETY: see neovm_jit_call's function-level contract.
        // SAFETY (owner chain): Context work here uses this owner or its
        // typed reborrows; no older-raw callback intervenes before its last use
        // (condition b absent).
        let ctx = unsafe { &mut *(ctx as *mut Context) };
        let bind_depth = ctx.specpdl.len();
        // GNU `specbind`'s plain arm first: one swap and a specpdl push, no
        // Lisp and no safe point, so `value` needs no scratch root (the cell
        // holds it from the swap on). Rooting it and going through the
        // general `try_specbind` cost more than the bind itself on a source
        // load, where nearly every `let` is of a plain global.
        // Likewise a cached buffer-local or forwarded bind (P1.4 A3).
        // SAFETY: round-trip of interned ids stored in shim descriptors (peer seal N8).
        if ctx.specbind_plain_untrapped_fast(unsafe { SymId::from_raw(sym as u32) }, value)
            // SAFETY: round-trip of interned ids stored in shim descriptors (peer seal N8).
            || ctx.specbind_cached(unsafe { SymId::from_raw(sym as u32) }, value)
        {
            ctx.jit_bind_stack.push(bind_depth);
            return STATUS_OK;
        }
        let saved = save_scratch_gc_roots();
        push_scratch_gc_root(value);
        // Both tiers refused: the general `specbind`, without retrying them.
        // SAFETY: round-trip of interned ids stored in shim descriptors (peer seal N8).
        let status = match ctx.specbind_uncached(unsafe { SymId::from_raw(sym as u32) }, value) {
            Ok(()) => {
                ctx.jit_bind_stack.push(bind_depth);
                STATUS_OK
            }
            Err(flow) => {
                stash_pending_flow(flow);
                STATUS_SIGNAL
            }
        };
        restore_scratch_gc_roots(saved);
        status
    })
}

/// Unbind the `n` most recent JIT-made dynamic bindings (`Op::Unbind`
/// semantics). The static bind-depth analysis guarantees `n` never exceeds this
/// frame's outstanding binds; the `min` is defensive only.
/// Returns `STATUS_SIGNAL` with the cleanup flow stashed when unwinding exits
/// nonlocally. SAFETY: same vmctx contract as [`neovm_jit_call`].
/// # Safety
/// `ctx` is the live owner `Context` the JIT frame was entered with and stays valid for
/// the whole call.
/// The call comes from generated code holding the frame, or from a Rust
/// caller that upholds this contract.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn neovm_jit_unbind_collection(ctx: *mut u8, n: i64) -> i64 {
    #[cfg(any(test, feature = "test-support"))]
    UNBIND_SHIM_CALLS.with(|c| c.set(c.get() + 1));
    // SAFETY: see neovm_jit_call's function-level contract.
    // SAFETY (owner chain): Context work here uses this owner or its
    // typed reborrows; no older-raw callback intervenes before its last use
    // (condition b absent).
    let ctx = unsafe { &mut *(ctx as *mut Context) };
    let target = {
        let s = &mut ctx.jit_bind_stack;
        let take = (n as usize).min(s.len());
        if take == 0 {
            None
        } else {
            let target = s[s.len() - take];
            let new_len = s.len() - take;
            s.truncate(new_len);
            Some(target)
        }
    };
    let Some(target) = target else {
        return STATUS_OK;
    };
    // GNU `unbind_to`'s common case, top-down: a `let` of a plain untrapped
    // cell is one store, the lexical environment a `let` saved is one
    // store. Pop those first; only what is left -- a watched or buffer-local
    // `let`, an `unwind-protect`, a frame with `debug-on-exit` -- takes the
    // general unwinder with its quit-flag bracket and debugger check. The
    // general path did this same pop, after ~80 instructions of its own on
    // every unbind of a source load's `let`s.
    ctx.pop_compiled_specpdl_suffix(target);
    if ctx.specpdl.len() <= target {
        return STATUS_OK;
    }
    match ctx.unbind_to_with_result(target, Ok(Value::NIL)) {
        Ok(_) => STATUS_OK,
        Err(flow) => {
            stash_pending_flow(flow);
            STATUS_SIGNAL
        }
    }
}

// The original host entry remains the direct knob-off call path. The
// collection-aware export is selected during lowering, never by this body.
/// # Safety
/// `ctx` is the live owner `Context` the JIT frame was entered with and stays valid for
/// the whole call.
/// The call comes from generated code holding the frame, or from a Rust
/// caller that upholds this contract.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn neovm_jit_unbind(ctx: *mut u8, n: i64) -> i64 {
    #[cfg(any(test, feature = "test-support"))]
    UNBIND_SHIM_CALLS.with(|c| c.set(c.get() + 1));
    // SAFETY: see neovm_jit_call's function-level contract.
    // SAFETY (owner chain): Context work here uses this owner or its
    // typed reborrows; no older-raw callback intervenes before its last use
    // (condition b absent).
    let ctx = unsafe { &mut *(ctx as *mut Context) };
    let target = {
        let s = &mut ctx.jit_bind_stack;
        let take = (n as usize).min(s.len());
        if take == 0 {
            None
        } else {
            let target = s[s.len() - take];
            let new_len = s.len() - take;
            s.truncate(new_len);
            Some(target)
        }
    };
    let Some(target) = target else {
        return STATUS_OK;
    };
    // GNU `unbind_to`'s common case, top-down: a `let` of a plain untrapped
    // cell is one store, the lexical environment a `let` saved is one
    // store. Pop those first; only what is left -- a watched or buffer-local
    // `let`, an `unwind-protect`, a frame with `debug-on-exit` -- takes the
    // general unwinder with its quit-flag bracket and debugger check. The
    // general path did this same pop, after ~80 instructions of its own on
    // every unbind of a source load's `let`s.
    ctx.pop_simple_specpdl_suffix(target);
    if ctx.specpdl.len() <= target {
        return STATUS_OK;
    }
    match ctx.unbind_to_with_result(target, Ok(Value::NIL)) {
        Ok(_) => STATUS_OK,
        Err(flow) => {
            stash_pending_flow(flow);
            STATUS_SIGNAL
        }
    }
}

// Selected array observer; no change to main exports or registration order.
pub(crate) use super::array_profile::neovm_jit_t2_record_array_use;
pub(crate) use super::sqrt_binding::neovm_jit_sqrt_binding_valid;

/// Carrier park: drop shim scratch and pending panic state.
///
/// Defense-in-depth: never clear `CURRENT_LEAF_BASES` or shim scratch while
/// a live legacy JIT frame or native extent still sits on this carrier stack.
pub(crate) fn reset_carrier_tls() {
    if crate::emacs_core::jit::cache::native_depth() != 0 || is_inside_native_extent() {
        tracing::error!(
            "jit::compile::shims::reset_carrier_tls refused reset while inside a native JIT frame/extent"
        );
        return;
    }
    PENDING_FLOW.with(|slot| *slot.borrow_mut() = None);
    PENDING_SHIM_PANIC.with(|slot| *slot.borrow_mut() = None);
    CURRENT_LEAF_BASES.with(|slot| slot.set(NativeExtent::OUTSIDE));
    PENDING_ROOT_SWEEP_FLOOR.with(|slot| slot.set(None));
}

/// Debug-only carrier TLS fingerprint for this module's classified records.
#[cfg(debug_assertions)]
pub(crate) fn carrier_tls_fingerprint(h: &mut u64) {
    neovm_value::tls_fingerprint::mix(
        h,
        CURRENT_LEAF_BASES.with(|slot| u64::from(slot.get().is_inside())),
    );
    neovm_value::tls_fingerprint::mix(h, PENDING_FLOW.with(|slot| slot.borrow().is_some() as u64));
    neovm_value::tls_fingerprint::mix(
        h,
        PENDING_ROOT_SWEEP_FLOOR.with(|slot| slot.get().is_some() as u64),
    );
    neovm_value::tls_fingerprint::mix(
        h,
        PENDING_SHIM_PANIC.with(|slot| slot.borrow().is_some() as u64),
    );
}

#[cfg(test)]
mod native_extent_soundness_tests {
    use super::*;

    /// JIT B6: constructing a pointer-carrying `NativeExtent::framed` must
    /// require `unsafe`.
    #[test]
    #[deny(unused_unsafe)]
    fn native_extent_framed_requires_unsafe() {
        let ptr = std::ptr::NonNull::<JitLeafBases>::dangling();
        // SAFETY: test only inspects `bases()` equality and never dereferences `ptr`.
        let extent = unsafe { NativeExtent::framed(ptr) };
        assert_eq!(extent.bases(), Some(ptr));
        assert!(extent.is_inside());
    }
}
