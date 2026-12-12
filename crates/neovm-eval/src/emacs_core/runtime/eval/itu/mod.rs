//! ITU — Interpreted-Function Tier-Up (`NEOVM_ITU`).
//!
//! Transparently compiles hot interpreted closures (`env == (t)` or `env == nil`)
//! and raw `(lambda ...)` cons-lambdas into hidden, sealed, stack-verified
//! `ByteCodeFunction`s so they execute on Neomacs's Tier-0 bytecode VM and
//! Cranelift JIT while preserving 100% observable GNU Emacs 31.1 compatibility:
//!
//! - Zero observable leaks: `symbol-function`, `byte-code-function-p`, `aref`,
//!   `prin1`, `equal`, and error data (`wrong-number-of-arguments` /
//!   `invalid-function`) continue to see the original interpreted function.
//! - Zero warnings: never invokes `bytecomp.el` or writes `*Compile-Log*`.
//! - Lazy frame reconstruction: `ItuFrameMap` + `ItuActiveFrame` reconstruct
//!   exact GNU 31.1 special-form frames, faulting inlined-primitive frames,
//!   `backtrace--locals`, and `backtrace-eval` environments on demand with zero
//!   `debug-on-error` entry gate.
//! - Live cons-body mutation invalidation (Option A, R3): `setcar`/`setcdr`
//!   invalidate affected cached entries via a 64-bit bloom filter + exact map.

pub(crate) mod cache;
pub(crate) mod eligibility;
pub(crate) mod emit;
pub(crate) mod frame_map;
pub(crate) mod write_state;

#[cfg(any(test, feature = "test-support"))]
pub use write_state::WorldItuSinkStats;
pub(crate) use write_state::WorldItuWriteState;

use super::apply::{FormalArgs, bind_lexical_formals};
use super::{Context, SpecBinding};
use crate::emacs_core::bytecode::value_api::TaggedValueBytecodeExt;
use cache::{CompiledEntry, CompiledInvalidation, ItuCache, ItuKey};
use eligibility::{HYBRID_LOOP_SCAN_CAP, ItuBindingMode, is_empty_lexical_env};
use frame_map::{ItuActiveFrame, ItuBodyResume, ItuFrameMap, ItuInlinedFault};
use neovm_value::error::{EvalResult, LispCondition, signal};
use neovm_value::intern::{SymId, intern};
use neovm_value::tagged::value::TAG_MASK;
use neovm_value::value::Value;
use smallvec::SmallVec;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use write_state::ProtoGenId;

const CAPTURE_ENV_SLOT: u16 = 0;

// ---------------------------------------------------------------------------
// Knobs: NEOVM_ITU and NEOVM_ITU_TRIGGER
// ---------------------------------------------------------------------------

/// Operating mode selected by `NEOVM_ITU` (default: [`ItuMode::Off`] in ITU-2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
pub(crate) enum ItuMode {
    /// ITU disabled; interpreted functions execute on the tree-walker.
    Off = 0,
    /// Analyze, compile, and count hits, but still execute on the tree-walker.
    Stats = 1,
    /// Compile and execute eligible hot interpreted functions via hidden bytecode.
    On = 2,
    /// Execute via hidden bytecode with strict stack-verifier and frame-map
    /// invariant assertions.
    Verify = 3,
}

/// Compilation trigger policy selected by `NEOVM_ITU_TRIGGER` (default: [`ItuTrigger::Hybrid`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
pub(crate) enum ItuTrigger {
    /// Call #2 default; call #1 if bounded pre-scan (`<= 512` cons nodes) finds
    /// a `while` loop head.
    Hybrid = 0,
    /// Compile on call #1 unconditionally.
    Call1 = 1,
    /// Compile on call #2 unconditionally.
    Call2 = 2,
}

const KNOB_UNREAD: u8 = 0xff;
static ITU_MODE: AtomicU8 = AtomicU8::new(KNOB_UNREAD);
static ITU_TRIGGER: AtomicU8 = AtomicU8::new(KNOB_UNREAD);

/// Parse a `NEOVM_ITU` environment variable value. Default is `Off` in ITU-2.
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
pub(crate) fn parse_itu_knob(value: Option<&str>) -> ItuMode {
    let Some(value) = value.map(str::trim) else {
        return ItuMode::Off;
    };
    match value.to_ascii_lowercase().as_str() {
        "" | "0" | "off" | "false" | "no" => ItuMode::Off,
        "stats" => ItuMode::Stats,
        "1" | "on" | "true" | "yes" => ItuMode::On,
        "verify" => ItuMode::Verify,
        other => {
            tracing::warn!(value = other, "NEOVM_ITU: unknown mode, using off");
            ItuMode::Off
        }
    }
}

/// Parse a `NEOVM_ITU_TRIGGER` environment variable value. Default is `Hybrid`.
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
pub(crate) fn parse_itu_trigger_knob(value: Option<&str>) -> ItuTrigger {
    let Some(value) = value.map(str::trim) else {
        return ItuTrigger::Hybrid;
    };
    match value.to_ascii_lowercase().as_str() {
        "" | "hybrid" => ItuTrigger::Hybrid,
        "call1" | "1" => ItuTrigger::Call1,
        "call2" | "2" => ItuTrigger::Call2,
        other => {
            tracing::warn!(
                value = other,
                "NEOVM_ITU_TRIGGER: unknown trigger, using hybrid"
            );
            ItuTrigger::Hybrid
        }
    }
}

/// Map a stored knob byte to a mode. `0xff` is unread and never stored.
#[inline(always)]
fn itu_mode_from_stored(val: u8) -> ItuMode {
    match val {
        1 => ItuMode::Stats,
        2 => ItuMode::On,
        3 => ItuMode::Verify,
        _ => ItuMode::Off,
    }
}

/// The stored `NEOVM_ITU` knob.
///
/// The environment read lives in [`process_itu_mode_from_env`]. Leaving
/// `std::env::var` in this function made the shipping build reserve that
/// frame on every call, including after the knob was stored. An interpreted
/// `funcall` then retired the frame on the idle path (`src/eval.c:3194` has
/// no such read). Unset stays [`ItuMode::Off`].
#[inline(always)]
pub(crate) fn process_itu_mode() -> ItuMode {
    let raw = ITU_MODE.load(Ordering::Relaxed);
    if raw == KNOB_UNREAD {
        return process_itu_mode_from_env();
    }
    itu_mode_from_stored(raw)
}

#[cold]
#[inline(never)]
fn process_itu_mode_from_env() -> ItuMode {
    let parsed = parse_itu_knob(std::env::var("NEOVM_ITU").ok().as_deref()) as u8;
    ITU_MODE.store(parsed, Ordering::Relaxed);
    itu_mode_from_stored(parsed)
}

#[inline(always)]
pub(crate) fn process_itu_trigger() -> ItuTrigger {
    let raw = ITU_TRIGGER.load(Ordering::Relaxed);
    if raw == KNOB_UNREAD {
        return process_itu_trigger_from_env();
    }
    itu_trigger_from_stored(raw)
}

/// Map a stored knob byte to a trigger. `0xff` is unread and never stored.
#[inline(always)]
fn itu_trigger_from_stored(val: u8) -> ItuTrigger {
    match val {
        1 => ItuTrigger::Call1,
        2 => ItuTrigger::Call2,
        _ => ItuTrigger::Hybrid,
    }
}

#[cold]
#[inline(never)]
fn process_itu_trigger_from_env() -> ItuTrigger {
    let parsed = parse_itu_trigger_knob(std::env::var("NEOVM_ITU_TRIGGER").ok().as_deref()) as u8;
    ITU_TRIGGER.store(parsed, Ordering::Relaxed);
    itu_trigger_from_stored(parsed)
}

// ---------------------------------------------------------------------------
// Stats and Context-owned state
// ---------------------------------------------------------------------------

/// Runtime statistics for ITU observability and tests.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
pub struct ItuStats {
    pub calls_seen: u64,
    pub compiled: u64,
    pub cache_hits: u64,
    pub cache_misses: u64,
    pub refused: u64,
    pub guard_bypasses: u64,
    pub cons_invalidations: u64,
    pub epoch_invalidations: u64,
    pub evictions: u64,
    pub reconstructed_frames: u64,
    pub statement_resumes: u64,
}

/// `Context`-owned ITU state (stored behind `Box<ItuState>` on `Context`).
pub(crate) struct ItuState {
    pub(crate) cache: ItuCache,
    /// Live activation frames, oldest first.
    ///
    /// Entry and exit are owned by [`Context::with_itu_activation`], which is
    /// the only producer and consumer. Other modules read frames through
    /// [`Self::active_frames`], [`Self::active_frame`] and
    /// [`Self::active_frame_mut`], so a push or pop cannot be added elsewhere.
    active_frames: Vec<ItuActiveFrame>,
    pub(crate) stats: ItuStats,
    /// Cached `SymId` for `edebug-entered` so the runtime guard avoids re-interning.
    edebug_entered_sym: SymId,
    /// Cached `SymId` for `signal-hook-function`.
    signal_hook_sym: SymId,
    /// Cached `SymId` for `debug-on-error`.
    debug_on_error_sym: SymId,
    /// Per-context test override (avoids races across parallel unit tests).
    #[cfg(any(test, feature = "test-support"))]
    mode_override: Option<ItuMode>,
    #[cfg(any(test, feature = "test-support"))]
    trigger_override: Option<ItuTrigger>,
}

impl ItuState {
    pub(crate) fn new() -> Self {
        Self {
            cache: ItuCache::new(),
            active_frames: Vec::new(),
            stats: ItuStats::default(),
            edebug_entered_sym: intern("edebug-entered"),
            signal_hook_sym: intern("signal-hook-function"),
            debug_on_error_sym: intern("debug-on-error"),
            #[cfg(any(test, feature = "test-support"))]
            mode_override: None,
            #[cfg(any(test, feature = "test-support"))]
            trigger_override: None,
        }
    }

    #[inline(always)]
    pub(crate) fn mode(&self) -> ItuMode {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(m) = self.mode_override {
            return m;
        }
        process_itu_mode()
    }

    #[inline]
    pub(crate) fn trigger(&self) -> ItuTrigger {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(t) = self.trigger_override {
            return t;
        }
        process_itu_trigger()
    }

    #[inline(always)]
    pub(crate) fn engaged(&self) -> bool {
        self.mode() != ItuMode::Off
    }

    #[inline]
    pub(crate) fn active_frames_is_empty(&self) -> bool {
        self.active_frames.is_empty()
    }

    /// The live activation frames, oldest first, read-only.
    #[inline]
    pub(crate) fn active_frames(&self) -> &[ItuActiveFrame] {
        &self.active_frames
    }

    #[inline]
    pub(crate) fn active_frame(&self, index: usize) -> Option<&ItuActiveFrame> {
        self.active_frames.get(index)
    }

    #[inline]
    pub(crate) fn active_frame_mut(&mut self, index: usize) -> Option<&mut ItuActiveFrame> {
        self.active_frames.get_mut(index)
    }

    /// Drop every activation above `depth`. Panic recovery only.
    ///
    /// A Rust unwind that passed through [`Context::with_itu_activation`]
    /// skipped its pop, so the next Lisp entry would inherit frames owned by
    /// an extent the panic destroyed. The boundary that recovers a contained
    /// panic into Lisp truncates to the depth it recorded in its snapshot:
    /// frames below that boundary belong to scopes the panic did not destroy
    /// (a module called from Lisp inside an activation), and dropping them
    /// would corrupt live owners. Normal execution never needs this: the
    /// scope is the only producer and consumer.
    pub(crate) fn truncate_activation_stack(&mut self, depth: usize) {
        debug_assert!(
            depth <= self.active_frames.len(),
            "recovery depth must not exceed the live activation stack"
        );
        self.active_frames.truncate(depth);
    }

    #[inline]
    pub(crate) fn has_compiled(&self) -> bool {
        self.cache.has_compiled()
    }

    pub(crate) fn trace_roots(&self, visit: &mut dyn FnMut(Value)) {
        self.cache.trace_roots(visit);
        for frame in &self.active_frames {
            frame.trace_roots(visit);
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn set_mode_override(&mut self, mode: Option<ItuMode>) {
        self.mode_override = mode;
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn set_trigger_override(&mut self, trigger: Option<ItuTrigger>) {
        self.trigger_override = trigger;
    }

    /// Attach a VM `frame_base` to the matching top `ItuActiveFrame`.
    /// Called on `Vm::run_frame` and `Vm::run_resumed_frame` ONLY when
    /// `!self.active_frames.is_empty()`.
    #[inline]
    pub(crate) fn vm_enter_frame(&mut self, func_value: Value, frame_base: usize) {
        let bits = func_value.bits();
        for frame in self.active_frames.iter_mut().rev() {
            if frame.hidden_bc_bits == bits && frame.bc_frame_base.is_none() {
                frame.bc_frame_base = Some(frame_base);
                return;
            }
        }
    }

    /// Record the active call-site PC for the matching ITU frame before an
    /// `Op::Call` or `Op::CallBuiltinSym` executes.
    #[inline]
    pub(crate) fn vm_note_call_pc(&mut self, frame_base: usize, call_pc: usize) {
        if let Some(frame) = self
            .active_frames
            .iter_mut()
            .rev()
            .find(|f| f.bc_frame_base == Some(frame_base))
        {
            frame.active_pc = Some(call_pc);
            frame.inlined_fault = None;
        }
    }

    pub(crate) fn vm_source_depth(
        &self,
        frame_base: usize,
        func_value: Value,
    ) -> Option<(usize, Arc<ItuFrameMap>)> {
        self.active_frames
            .iter()
            .rev()
            .find(|frame| {
                frame.bc_frame_base == Some(frame_base)
                    && frame.hidden_bc_bits == func_value.bits()
                    && frame.frame_map.has_source_operations()
            })
            .map(|frame| (frame.entry_depth, Arc::clone(&frame.frame_map)))
    }

    /// Record an arithmetic slow-path fault candidate right before
    /// `call_arith_builtin_on_context` (which invokes `dispatch_signal_flow_cold`
    /// directly on error before returning to `resume_flow_out_of_line`).
    #[inline]
    pub(crate) fn vm_note_arith_slow_site(
        &mut self,
        bc_buf: &[Value],
        frame_base: usize,
        pc: usize,
        args_start: usize,
        nargs: usize,
    ) {
        if let Some(frame) = self
            .active_frames
            .iter_mut()
            .rev()
            .find(|f| f.bc_frame_base == Some(frame_base))
        {
            frame.active_pc = Some(pc);
            if let Some(site) = frame.frame_map.site_at(pc)
                && let Some(inlined) = site.inlined_call
                && !inlined.vm_pushes_inline_error_bt
                && args_start + nargs <= bc_buf.len()
            {
                let mut args: SmallVec<[Value; 3]> = SmallVec::new();
                args.extend_from_slice(&bc_buf[args_start..args_start + nargs]);
                frame.inlined_fault = Some(ItuInlinedFault {
                    sym: inlined.sym,
                    args,
                });
            }
        }
    }

    /// Clear any transient `inlined_fault` after an arithmetic slow path
    /// succeeded or a handler caught a signal.
    #[inline]
    pub(crate) fn vm_clear_inlined_fault(&mut self, frame_base: usize) {
        if let Some(frame) = self
            .active_frames
            .iter_mut()
            .rev()
            .find(|f| f.bc_frame_base == Some(frame_base))
        {
            frame.inlined_fault = None;
        }
    }

    /// Record the faulting VM PC and (when needed) inlined primitive operands
    /// on the cold `resume_flow_out_of_line` path BEFORE `dispatch_signal_if_needed`.
    #[cold]
    #[inline(never)]
    pub(crate) fn vm_note_cold_fault(
        &mut self,
        bc_buf: &[Value],
        frame_base: usize,
        fault_pc: usize,
    ) {
        let Some(frame) = self
            .active_frames
            .iter_mut()
            .rev()
            .find(|f| f.bc_frame_base == Some(frame_base))
        else {
            return;
        };
        frame.active_pc = Some(fault_pc);
        // Preserve an already-captured arith slow-path fault if present at this PC.
        if frame.inlined_fault.is_some() {
            return;
        }
        if let Some(site) = frame.frame_map.site_at(fault_pc)
            && let Some(inlined) = site.inlined_call
            && !inlined.vm_pushes_inline_error_bt
        {
            let arity = usize::from(inlined.arity);
            if arity <= bc_buf.len().saturating_sub(frame_base) {
                let start = bc_buf.len() - arity;
                let mut args: SmallVec<[Value; 3]> = SmallVec::new();
                args.extend_from_slice(&bc_buf[start..]);
                frame.inlined_fault = Some(ItuInlinedFault {
                    sym: inlined.sym,
                    args,
                });
            }
        }
    }

    /// Whether the innermost currently executing bytecode/JIT frame belongs to
    /// an ITU-compiled interpreted function (used to emit GNU's interpreted
    /// `excessive-lisp-nesting` signal instead of bytecode's `error` string).
    #[inline]
    pub(crate) fn is_current_frame_itu(&self, bc_frames: &[super::BcFrame]) -> bool {
        let Some(top_itu) = self.active_frames.last() else {
            return false;
        };
        match (top_itu.bc_frame_base, bc_frames.last()) {
            (Some(itu_base), Some(top_bc)) => itu_base == top_bc.base,
            (None, _) => true,
            (Some(_), None) => false,
        }
    }

    /// Called by backtrace walkers when they observe active ITU frames: marks
    /// those entries so future invocations stay on Tier-0 VM (preserving exact
    /// PC & lexical slots across repeated calls).
    pub(crate) fn note_backtrace_observed(&mut self) {
        self.stats.reconstructed_frames += 1;
        for frame in &self.active_frames {
            self.cache.pin_vm(&frame.cache_key);
        }
    }
}

// ---------------------------------------------------------------------------
// Context integration methods
// ---------------------------------------------------------------------------

impl Context {
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn set_itu_mode_for_test(&mut self, mode: Option<ItuMode>) {
        self.itu.set_mode_override(mode);
    }

    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn set_itu_trigger_for_test(&mut self, trigger: Option<ItuTrigger>) {
        self.itu.set_trigger_override(trigger);
    }

    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn itu_stats_for_test(&self) -> ItuStats {
        let mut stats = self.itu.stats;
        stats.cons_invalidations = self.obarray.itu_write_state().cons_invalidations();
        stats
    }

    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn itu_sink_stats_for_test(&self) -> WorldItuSinkStats {
        self.obarray.itu_write_state().stats_snapshot()
    }

    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn itu_compiled_count_for_test(&self) -> usize {
        self.itu
            .cache
            .live_compiled_count(self.obarray.itu_write_state())
    }

    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn clear_itu_cache_for_test(&mut self) {
        let world_itu = self.obarray.itu_write_state();
        self.itu.cache.clear(world_itu);
        world_itu.reset_stats_for_test();
        self.itu.stats = ItuStats::default();
        if self.itu.active_frames_is_empty() {
            // SAFETY: exclusive World-turn authority; zero watches remain.
            let _ = unsafe { self.tagged_heap.set_itu_cons_engaged(false) };
        }
    }

    /// Runtime entry guards (§3.2). Note: intentionally does NOT gate on
    /// `debug-on-error` (lazy frame reconstruction handles error backtraces).
    #[inline]
    fn itu_runtime_inhibited(&mut self) -> bool {
        if self.debug_on_next_call_is_armed() {
            return true;
        }
        if self.symbols_with_pos_enabled || self.compiler_function_overrides_active() {
            return true;
        }
        if self.green_threads_running() {
            return true;
        }
        let edebug_sym = self.itu.edebug_entered_sym;
        if let Some(val) = self.builtin_var_value(edebug_sym)
            && !val.is_nil()
        {
            return true;
        }
        false
    }

    fn itu_formal_bindings_may_reenter(&self, frame_map: &ItuFrameMap) -> bool {
        // A dynamic specbind can run a watcher before operand zero. Enter
        // through the source interpreter if it can change the active body.
        frame_map.dynamic_formals.iter().any(|&symbol| {
            self.obarray
                .indirect_variable_id(symbol)
                .is_none_or(|target| self.watchers.has_watchers(target))
        })
    }

    /// Whether active signal/debugger hooks warrant running the hidden bytecode
    /// on Tier-0 VM (so every `Op::Call` and faulting op preserves exact PC &
    /// `bc_buf` slots) instead of an opaque native JIT leaf.
    #[inline]
    fn itu_prefer_vm_for_introspection(&self, pin_vm: bool) -> bool {
        if pin_vm {
            return true;
        }
        if let Some(val) = self.builtin_var_value(self.itu.debug_on_error_sym)
            && !val.is_nil()
        {
            return true;
        }
        if let Some(val) = self.builtin_var_value(self.itu.signal_hook_sym)
            && !val.is_nil()
        {
            return true;
        }
        false
    }

    /// Locate the physical `SpecBinding::Backtrace*` index of the currently
    /// executing interpreted function call on `self.specpdl`.
    #[inline]
    fn current_backtrace_specpdl_index(&self) -> Option<usize> {
        for idx in (0..self.specpdl.len()).rev() {
            if matches!(
                self.specpdl[idx],
                SpecBinding::Backtrace { .. }
                    | SpecBinding::Backtrace1 { .. }
                    | SpecBinding::Backtrace2 { .. }
                    | SpecBinding::BacktraceNative { .. }
            ) {
                return Some(idx);
            }
        }
        None
    }

    /// Attempt to serve an interpreted closure / raw cons-lambda invocation
    /// through ITU. Returns `Some(result)` if ITU handled the call, or `None`
    /// to fall through transparently to the tree-walker.
    pub(crate) fn itu_try_call_lambda(
        &mut self,
        func_value: Value,
        arglist: Value,
        body: Value,
        env: Option<Value>,
        args: &[Value],
    ) -> Option<EvalResult> {
        if !self.itu.engaged() {
            return None;
        }
        self.itu_dispatch_core(func_value, arglist, body, env, ItuCallArgs::Slice(args))
    }

    /// Attempt to serve an interpreted closure call whose arguments sit on
    /// `self.bc_buf[first_arg..first_arg + nargs]`.
    pub(crate) fn itu_try_call_from_bc_stack(
        &mut self,
        func_value: Value,
        arglist: Value,
        body: Value,
        env: Value,
        first_arg: usize,
        nargs: usize,
    ) -> Option<EvalResult> {
        if !self.itu.engaged() {
            return None;
        }
        self.itu_dispatch_core(
            func_value,
            arglist,
            body,
            Some(env),
            ItuCallArgs::BcStack { first_arg, nargs },
        )
    }

    fn itu_dispatch_core(
        &mut self,
        func_value: Value,
        arglist: Value,
        body: Value,
        env: Option<Value>,
        call_args: ItuCallArgs<'_>,
    ) -> Option<EvalResult> {
        let (binding_mode, captured) = match env {
            None => (ItuBindingMode::Dynamic, None),
            Some(env) if is_empty_lexical_env(env) => (
                ItuBindingMode::LexicalEmptyEnv,
                Some(ItuCapturedCall { arglist, env }),
            ),
            Some(env) if env.is_cons() => (
                ItuBindingMode::LexicalCaptured,
                Some(ItuCapturedCall { arglist, env }),
            ),
            Some(_) => return None,
        };
        let itu_mode = self.itu.mode();
        self.itu.stats.calls_seen += 1;

        if self.itu_runtime_inhibited() {
            self.itu.stats.guard_bypasses += 1;
            return None;
        }

        let key = ItuKey {
            body_bits: body.bits(),
            arglist_bits: arglist.bits(),
            mode: binding_mode,
        };
        let function_epoch = self.obarray.function_epoch();
        let special_var_epoch = self.obarray.special_var_epoch();
        let gc_collections = crate::emacs_core::gc_stats::snapshot().collections;

        // 1. Fast path: compiled cache hit.
        let world_itu = self.obarray.itu_write_state();
        match self
            .itu
            .cache
            .get_compiled_mut(world_itu, &key, function_epoch, special_var_epoch)
        {
            Ok(Some(entry)) => {
                self.itu.stats.cache_hits += 1;
                if itu_mode == ItuMode::Stats {
                    return None;
                }
                let hidden_bc = entry.hidden_bc_value;
                let min_args = entry.min_args;
                let max_args = entry.max_args;
                let uses_unwind_protect = entry.uses_unwind_protect;
                let pin_vm = entry.pin_vm;
                let proto_id = entry.proto.id;
                let frame_map = Arc::clone(&entry.frame_map);
                if self.itu_formal_bindings_may_reenter(&frame_map) {
                    self.itu.stats.guard_bypasses += 1;
                    return None;
                }
                return Some(self.itu_execute_hidden(
                    func_value,
                    key,
                    captured,
                    hidden_bc,
                    min_args,
                    max_args,
                    uses_unwind_protect,
                    pin_vm,
                    proto_id,
                    frame_map,
                    call_args,
                ));
            }
            Err(CompiledInvalidation::Epoch) => {
                self.itu.stats.epoch_invalidations += 1;
            }
            Err(CompiledInvalidation::Cons) => {
                // WorldItuWriteState::premark already incremented the World
                // cons_invalidations counter when the live mutation fired.
            }
            Ok(None) => {}
        }

        self.itu.stats.cache_misses += 1;

        // 2. Cached refusal check.
        if self
            .itu
            .cache
            .get_refused(&key, function_epoch, special_var_epoch, gc_collections)
            .is_some()
        {
            return None;
        }

        // 3. Trigger policy (`hybrid` / `call1` / `call2`).
        let heat = self.itu.cache.bump_heat(key);
        let should_compile = match self.itu.trigger() {
            ItuTrigger::Call1 => true,
            ItuTrigger::Call2 => heat >= 2,
            ItuTrigger::Hybrid => {
                heat >= 2 || eligibility::body_contains_loop_bounded(body, HYBRID_LOOP_SCAN_CAP)
            }
        };
        if !should_compile {
            return None;
        }

        // 4. Compile-time eligibility analysis + AST -> hidden ByteCodeFunction emission.
        let verify_strict = itu_mode == ItuMode::Verify;
        let plan = match eligibility::analyze_function(self, arglist, body, binding_mode) {
            Ok(plan) => plan,
            Err(reason) => {
                self.itu.stats.refused += 1;
                self.itu.cache.insert_refused(
                    key,
                    reason,
                    function_epoch,
                    special_var_epoch,
                    gc_collections,
                );
                return None;
            }
        };

        let compiled = match emit::compile_interpreted_function(
            self,
            arglist,
            body,
            binding_mode,
            &plan,
            verify_strict,
        ) {
            Ok(c) => c,
            Err(reason) => {
                self.itu.stats.refused += 1;
                self.itu.cache.insert_refused(
                    key,
                    reason,
                    function_epoch,
                    special_var_epoch,
                    gc_collections,
                );
                return None;
            }
        };

        // Verify every watched code cons cell belongs to this World's heap
        // (AM2 §2 / L6) before engaging or publishing watches.
        let mut watched_addrs = Vec::with_capacity(plan.source_conses.len());
        for &cons in &plan.source_conses {
            if self.tagged_heap.verify_cons_affinity(cons).is_err() {
                self.itu.stats.refused += 1;
                return None;
            }
            watched_addrs.push(cons.bits() & !TAG_MASK);
        }

        // Engage per-heap ITU cons-write tracking (updating ENGAGED_ITU_HEAPS,
        // StoreWindows.itu_engaged, and the compiled-only BarrierWindow::ALL)
        // strictly BEFORE the first watch becomes observable in WorldItuWriteState.
        if !self.tagged_heap.is_itu_cons_engaged() {
            // SAFETY: `Context` holds exclusive World-turn authority over
            // `self.tagged_heap`, and `World.itu_write_state` outlives `tagged_heap`.
            if unsafe { self.tagged_heap.set_itu_cons_engaged(true) }.is_err() {
                self.itu.stats.refused += 1;
                return None;
            }
        }

        let hidden_bc = Value::make_bytecode(compiled.bc);
        let min_args = plan.params.min_args();
        let max_args = plan.params.max_args();
        let uses_unwind_protect = plan.uses_unwind_protect;
        let frame_map = compiled.frame_map;

        let world_itu = self.obarray.itu_write_state();
        let proto = world_itu.register_proto(watched_addrs);
        let proto_id = proto.id;

        let entry = CompiledEntry {
            hidden_bc_value: hidden_bc,
            body_root: body,
            arglist_root: arglist,
            min_args,
            max_args,
            uses_unwind_protect,
            uses_inlined_primitives: plan.uses_inlined_primitives,
            function_epoch,
            special_var_epoch,
            frame_map: Arc::clone(&frame_map),
            proto,
            pin_vm: false,
            last_used: 0,
        };
        let evicted = self.itu.cache.insert_compiled(world_itu, key, entry);
        self.itu.stats.compiled += 1;
        if evicted {
            self.itu.stats.evictions += 1;
        }

        if itu_mode == ItuMode::Stats {
            return None;
        }
        if self.itu_formal_bindings_may_reenter(&frame_map) {
            self.itu.stats.guard_bypasses += 1;
            return None;
        }

        Some(self.itu_execute_hidden(
            func_value,
            key,
            captured,
            hidden_bc,
            min_args,
            max_args,
            uses_unwind_protect,
            false,
            proto_id,
            frame_map,
            call_args,
        ))
    }

    #[allow(clippy::too_many_arguments)]
    fn itu_execute_hidden(
        &mut self,
        func_value: Value,
        key: ItuKey,
        captured: Option<ItuCapturedCall>,
        hidden_bc: Value,
        min_args: usize,
        max_args: Option<usize>,
        uses_unwind_protect: bool,
        pin_vm: bool,
        proto_id: ProtoGenId,
        frame_map: Arc<ItuFrameMap>,
        call_args: ItuCallArgs<'_>,
    ) -> EvalResult {
        let nargs = call_args.len();
        // Pre-check arity using the ORIGINAL interpreted function value so
        // `wrong-number-of-arguments` carries the exact GNU datum, never the
        // hidden ByteCodeFunction (§2.4).
        if nargs < min_args || max_args.is_some_and(|max| nargs > max) {
            return Err(signal(
                LispCondition::WrongNumberOfArguments,
                vec![func_value, Value::fixnum(nargs as i64)],
            ));
        }

        let captured_env = if frame_map.binding_mode == ItuBindingMode::LexicalCaptured {
            let captured = captured.as_ref().expect("lexical closure environment");
            let args = match &call_args {
                ItuCallArgs::Slice(args) => FormalArgs::Slice(args),
                ItuCallArgs::BcStack { first_arg, nargs } => FormalArgs::BcStack {
                    first_arg: *first_arg,
                    nargs: *nargs,
                },
            };
            Some(bind_lexical_formals(
                captured.env,
                func_value,
                captured.arglist,
                args,
                self,
            )?)
        } else {
            None
        };
        let captured_arg = captured_env.map(|env| [env]);
        let call_args = match &captured_arg {
            Some(args) => ItuCallArgs::Slice(args),
            None => call_args,
        };

        let new_lexenv = match frame_map.binding_mode {
            ItuBindingMode::Dynamic => Some(Value::NIL),
            ItuBindingMode::LexicalEmptyEnv
                if uses_unwind_protect || frame_map.evaluates_source_constants() =>
            {
                captured.as_ref().map(|captured| captured.env)
            }
            ItuBindingMode::LexicalEmptyEnv => None,
            ItuBindingMode::LexicalCaptured => captured_env,
        };
        let lexenv_specpdl_base = new_lexenv.map(|new_lexenv| {
            let base = self.specpdl.len();
            let old_lexenv = std::mem::replace(&mut self.lexenv, new_lexenv);
            self.push_specpdl_with(|| SpecBinding::LexicalEnv { old_lexenv });
            base
        });

        let owner_specpdl_index = self
            .current_backtrace_specpdl_index()
            .unwrap_or_else(|| self.specpdl.len().saturating_sub(1));
        let entry_specpdl_len = self.specpdl.len();
        let body_resume = if frame_map.statement_resumes.is_empty() {
            None
        } else {
            use neovm_value::tagged::header::CLOSURE_CONSTANTS;
            let lexical_env = captured_env.or_else(|| {
                func_value
                    .closure_slots()
                    .and_then(|slots| slots.get(CLOSURE_CONSTANTS))
            });
            lexical_env.map(|lexical_env| ItuBodyResume {
                proto_id,
                lexical_env,
                pending_tail: None,
            })
        };
        let entry_depth = self.depth;
        let tracks_source_depth = frame_map.has_source_operations();
        let prefer_vm = self.itu_prefer_vm_for_introspection(
            pin_vm || body_resume.is_some() || tracks_source_depth,
        );

        // The activation is live only inside this scope. `with_itu_activation`
        // pushes the frame, runs the closure, and pops exactly once on every
        // exit path inside it, so an early return cannot leave the stack
        // unbalanced.
        let (result, activation) = self.with_itu_activation(
            ItuActiveFrame {
                owner_specpdl_index,
                entry_specpdl_len,
                cache_key: key,
                hidden_bc_bits: hidden_bc.bits(),
                bc_frame_base: None,
                active_pc: None,
                entry_depth,
                inlined_fault: None,
                frame_map,
                lexical: key.mode != ItuBindingMode::Dynamic,
                body_resume,
                virtual_debug_on_exit: SmallVec::new(),
            },
            |ctx| {
                let Some(bc_data) = hidden_bc.get_bytecode_data() else {
                    return Err(signal(LispCondition::InvalidFunction, vec![func_value]));
                };
                // SAFETY: `hidden_bc` is strongly GC-rooted in
                // `self.itu.cache` (and copied onto `bc_frames` during VM
                // execution / scratch root during JIT).
                let bc_ptr = bc_data as *const crate::emacs_core::bytecode::ByteCodeFunction;

                let result = match call_args {
                    ItuCallArgs::Slice(slice) => {
                        let arg_vec = super::LispArgVec::from_slice(slice);
                        if prefer_vm {
                            let mut vm = crate::emacs_core::bytecode::Vm::from_context(ctx);
                            // SAFETY: `hidden_bc` is rooted for the duration of
                            // the call.
                            vm.execute_with_func_value(unsafe { &*bc_ptr }, arg_vec, hidden_bc)
                        } else {
                            // SAFETY: `hidden_bc` is rooted for the duration of
                            // the call.
                            ctx.execute_bytecode_call(unsafe { &*bc_ptr }, arg_vec, hidden_bc)
                        }
                    }
                    ItuCallArgs::BcStack { first_arg, nargs } => {
                        if prefer_vm {
                            let mut vm = crate::emacs_core::bytecode::Vm::from_context(ctx);
                            // SAFETY: `hidden_bc` is rooted; args sit at
                            // bc_buf[first_arg..first_arg+nargs].
                            vm.execute_from_stack_args(
                                unsafe { &*bc_ptr },
                                first_arg,
                                nargs,
                                hidden_bc,
                            )
                        } else {
                            let arg_vec = super::LispArgVec::from_slice(
                                &ctx.bc_buf[first_arg..first_arg + nargs],
                            );
                            // SAFETY: `hidden_bc` is rooted for the duration of
                            // the call.
                            ctx.execute_bytecode_call(unsafe { &*bc_ptr }, arg_vec, hidden_bc)
                        }
                    }
                };

                if tracks_source_depth {
                    ctx.depth = entry_depth;
                }
                result
            },
        );

        let resume = activation.body_resume;
        let result = if let Some(resume) = resume
            && let Some(tail) = resume.pending_tail
        {
            result.and_then(|_| {
                self.itu.stats.statement_resumes += 1;
                let root = self.specpdl.len();
                self.push_specpdl_with(|| SpecBinding::GcRoot { value: tail });
                // A source handoff can prepend a local declaration to the
                // installed lexical environment before this boundary.
                let lexical_env = if lexenv_specpdl_base.is_some() {
                    self.lexenv
                } else {
                    resume.lexical_env
                };
                let result = self.run_lexical_closure_body(lexical_env, tail);
                self.unbind_to_with_result(root, result)
            })
        } else {
            result
        };

        if let Some(base) = lexenv_specpdl_base {
            self.unbind_to_with_result(base, result)
        } else {
            result
        }
    }

    /// Run `body` with exactly one live ITU activation frame.
    ///
    /// The frame is pushed before `body` and popped after it returns, on every
    /// exit path inside the closure. The frame is returned so the caller can
    /// honor its `body_resume`; the assertion pins the one-frame extent, so
    /// the return is not an `Option`.
    ///
    /// This scope is the guard a `Drop` type cannot be: `body` executes the
    /// nested VM through `&mut Context`, so safe Rust cannot also hand it a
    /// guard holding `&mut self.itu`. `active_frames` is private to this
    /// module and this function holds its only push and pop, so no other path
    /// can enter or leave an activation unpaired.
    ///
    /// A Rust panic that unwinds through `body` skips the pop. The boundary
    /// that recovers a contained panic into Lisp calls
    /// [`ItuState::truncate_activation_stack`], which drops the dead frames.
    fn with_itu_activation<R>(
        &mut self,
        frame: ItuActiveFrame,
        body: impl FnOnce(&mut Self) -> R,
    ) -> (R, ItuActiveFrame) {
        let outer = self.itu.active_frames.len();
        self.itu.active_frames.push(frame);
        let result = body(self);
        // Our frame is at `outer`; a balanced nested scope returns before
        // this, so the split holds exactly it.
        let mut tail = self.itu.active_frames.split_off(outer);
        debug_assert_eq!(
            tail.len(),
            1,
            "an ITU activation body must return with exactly its own frame live"
        );
        let frame = tail.remove(0);
        (result, frame)
    }

    /// Request a tree-walker continuation after a completed source statement.
    /// The VM returns normally so its frame is retired before evaluation resumes.
    pub(crate) fn itu_request_statement_resume(
        &mut self,
        frame_base: usize,
        pc: usize,
        constants: &[Value],
    ) -> bool {
        let Some(frame) = self.itu.active_frames.last_mut() else {
            return false;
        };
        if frame.bc_frame_base != Some(frame_base) {
            return false;
        }
        let Some(resume) = frame.body_resume.as_mut() else {
            return false;
        };
        let Some(index) = frame.frame_map.statement_resume_at(pc) else {
            return false;
        };
        // A preceding form can arm the debugger for the next source form.
        // Resuming in eval_sub preserves its unevaluated-call debugger entry.
        if !self.obarray.debug_on_next_call_armed_fast()
            && !self.itu.cache.active_proto_invalidated(
                self.obarray.itu_write_state(),
                &frame.cache_key,
                resume.proto_id,
                self.obarray.function_epoch(),
                self.obarray.special_var_epoch(),
            )
        {
            return false;
        }
        resume.pending_tail = constants.get(usize::from(index)).copied();
        resume.pending_tail.is_some()
    }
}

impl frame_map::ItuSourceConstant {
    pub(crate) fn evaluate(self, ctx: &mut Context, value: Value) -> EvalResult {
        match self {
            Self::EvalForm => ctx.eval_sub(value),
            Self::EvalBody => ctx.eval_lambda_body_value(value),
        }
    }
}

struct ItuCapturedCall {
    arglist: Value,
    env: Value,
}

enum ItuCallArgs<'a> {
    Slice(&'a [Value]),
    BcStack { first_arg: usize, nargs: usize },
}

impl ItuCallArgs<'_> {
    #[inline]
    fn len(&self) -> usize {
        match *self {
            Self::Slice(s) => s.len(),
            Self::BcStack { nargs, .. } => nargs,
        }
    }
}

#[cfg(test)]
#[path = "tests/itu_test.rs"]
mod tests;

#[cfg(test)]
#[path = "tests/macro_body_test.rs"]
mod macro_body_tests;
