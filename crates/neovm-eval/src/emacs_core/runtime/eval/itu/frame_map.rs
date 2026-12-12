//! Lazy frame reconstruction metadata for ITU (Interpreted-Function Tier-Up).
//!
//! When an interpreted closure or raw cons-lambda is transparently compiled to a
//! hidden `ByteCodeFunction`, the happy path pays zero per-form specpdl pushes.
//! Instead, `emit.rs` records a compact immutable [`ItuFrameMap`] mapping each
//! bytecode PC that can call Lisp or signal an error to:
//!
//! - the chain of enclosing interpreted forms (`let`, `if`, `while`, outer call
//!   argument-evaluation frames, etc.), outermost to innermost;
//! - the active lexical `(SymId, stack_slot)` bindings visible at that PC; and
//! - any inlined primitive call `(SymId, arity, pushes_inline_error_bt)` whose
//!   evaluated arguments sit on `bc_buf` if that instruction faults.
//!
//! When Lisp inspects the call stack (`backtrace-frame--internal`, `mapbacktrace`,
//! `backtrace-frames`, `backtrace--locals`, `backtrace-eval`, `backtrace-debug`,
//! debugger, or ERT failure backtraces), `misc/mod.rs` reconstructs the exact
//! GNU 31.1 frame sequence lazily from `ctx.itu.active_frames` + live `bc_buf`
//! slots.

use neovm_value::intern::SymId;
use neovm_value::value::Value;
use smallvec::SmallVec;
use std::sync::Arc;

/// One enclosing interpreted form active at a bytecode PC.
///
/// Mirrors the `SpecBinding::Backtrace` entry with `nargs = UNEVALLED` that
/// GNU `eval_sub` pushes for special forms (`let`, `if`, `while`, ...) and for
/// outer function calls while evaluating their argument subforms.
#[derive(Clone, Debug)]
pub(crate) struct ItuEnclosingForm {
    /// Head symbol of the enclosing form (e.g. `let`, `if`, `while`, `+`).
    pub(crate) head: SymId,
    /// Raw tagged `Value` bits of the unevaluated argument tail `(cdr form)`.
    ///
    /// GC-safety: the hidden bytecode's constants root this argument spine.
    /// Source mutation can detach it from the owning interpreted body.
    pub(crate) raw_args_bits: usize,
    /// Whether this form introduces lexical bindings in its body (`let`, `let*`,
    /// or a `condition-case` handler with a non-nil error variable).
    ///
    /// GNU `backtrace--locals` reports lexical locals only on frames that pushed
    /// a `SpecBinding::LexicalEnv` between this frame and the next inner frame.
    pub(crate) binds_locals: bool,
    /// Number of entries in `ItuSiteMeta::lex_slots` visible *before* this form
    /// bound its own locals (used by `backtrace-eval` at this frame).
    pub(crate) locals_before_count: u16,
    /// Number of entries in `ItuSiteMeta::lex_slots` visible *inside* this
    /// form's body (used by `backtrace--locals` on this frame).
    pub(crate) locals_inside_count: u16,
}

impl ItuEnclosingForm {
    #[inline]
    pub(crate) fn raw_args(&self) -> Value {
        // SAFETY: `raw_args_bits` came from a rooted Lisp `Value` inside the
        // compiled function's body, which remains rooted for the entire lifetime
        // of the cached `ItuFrameMap` and any active call.
        unsafe { Value::from_bits(self.raw_args_bits) }
    }
}

/// Metadata for an inlined primitive opcode (e.g., `Op::Add` for `(+ a b)`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ItuInlinedCall {
    /// Primitive symbol (e.g., `+`, `car`, `aref`).
    pub(crate) sym: SymId,
    /// Number of evaluated operands consumed by this opcode.
    pub(crate) arity: u8,
    /// True if Neomacs's VM/signal dispatcher already pushes a physical
    /// `SpecBinding::Backtrace` frame for this op via `InlineErrorOp`
    /// (`Car`, `Cdr`, `Nth`, `Elt`, `Setcar`, `Setcdr`, `Aref`, `Aset`).
    /// When true, lazy reconstruction must NOT synthesize a duplicate frame.
    pub(crate) vm_pushes_inline_error_bt: bool,
}

/// Frame reconstruction snapshot recorded at a single bytecode PC.
#[derive(Clone, Debug)]
pub(crate) struct ItuSiteMeta {
    /// Enclosing interpreted forms active at this PC, ordered outermost -> innermost.
    pub(crate) enclosing: SmallVec<[ItuEnclosingForm; 4]>,
    /// Active lexical bindings at this PC, ordered outermost -> innermost.
    /// Each pair is `(symbol_id, frame_relative_bc_buf_slot)`.
    pub(crate) lex_slots: SmallVec<[(SymId, u16); 6]>,
    /// Present when this PC is an inlined primitive instruction that can fault.
    pub(crate) inlined_call: Option<ItuInlinedCall>,
}

/// Immutable per-compiled-function map from bytecode PC to [`ItuSiteMeta`].
///
/// Shared via `Arc` between `ItuCache` and any live [`ItuActiveFrame`].
#[derive(Clone, Debug)]
pub(crate) struct ItuFrameMap {
    /// Number of leading `lex_slots` entries that belong to the function's own
    /// formal parameters (reported by `backtrace--locals` on the function frame).
    pub(crate) formal_lex_slots: SmallVec<[(SymId, u16); 4]>,
    /// Sorted by bytecode PC for O(log N) lookup.
    pub(crate) sites: Vec<(u32, ItuSiteMeta)>,
    /// At a completed top-level form, the constant containing its already
    /// captured next body cell. Entries are emitted in PC order.
    pub(crate) statement_resumes: Vec<(u32, u16)>,
    /// Hidden VM instruction PCs that change interpreted evaluation depth.
    pub(crate) source_depth: Vec<(u32, ItuSourceDepth)>,
    /// Hidden constant instructions interpreted as live source operations.
    source_constants: Vec<(u32, ItuSourceConstant)>,
    pub(crate) binding_mode: super::eligibility::ItuBindingMode,
    pub(crate) dynamic_formals: SmallVec<[SymId; 4]>,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum ItuSourceConstant {
    EvalForm,
    EvalBody,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum ItuSourceDepth {
    Enter { parent: usize },
    Restore { depth: usize },
}

impl ItuFrameMap {
    pub(crate) fn new(
        formal_lex_slots: SmallVec<[(SymId, u16); 4]>,
        mut sites: Vec<(u32, ItuSiteMeta)>,
        statement_resumes: Vec<(u32, u16)>,
        source_depth: Vec<(u32, ItuSourceDepth)>,
        source_constants: Vec<(u32, ItuSourceConstant)>,
        binding_mode: super::eligibility::ItuBindingMode,
        dynamic_formals: SmallVec<[SymId; 4]>,
    ) -> Self {
        sites.sort_unstable_by_key(|(pc, _)| *pc);
        sites.dedup_by_key(|(pc, _)| *pc);
        Self {
            formal_lex_slots,
            sites,
            statement_resumes,
            source_depth,
            source_constants,
            binding_mode,
            dynamic_formals,
        }
    }

    /// Look up reconstruction metadata for bytecode instruction index `pc`.
    #[inline]
    pub(crate) fn site_at(&self, pc: usize) -> Option<&ItuSiteMeta> {
        let key = u32::try_from(pc).ok()?;
        let idx = self.sites.binary_search_by_key(&key, |(p, _)| *p).ok()?;
        Some(&self.sites[idx].1)
    }

    pub(crate) fn statement_resume_at(&self, pc: usize) -> Option<u16> {
        let pc = u32::try_from(pc).ok()?;
        let idx = self
            .statement_resumes
            .binary_search_by_key(&pc, |&(offset, _)| offset)
            .ok()?;
        Some(self.statement_resumes[idx].1)
    }

    pub(crate) fn source_depth_at(&self, pc: usize) -> Option<ItuSourceDepth> {
        let pc = u32::try_from(pc).ok()?;
        let idx = self
            .source_depth
            .binary_search_by_key(&pc, |&(offset, _)| offset)
            .ok()?;
        Some(self.source_depth[idx].1)
    }

    pub(crate) fn evaluates_source_constants(&self) -> bool {
        !self.source_constants.is_empty()
    }

    pub(crate) fn has_source_operations(&self) -> bool {
        !self.source_depth.is_empty() || self.evaluates_source_constants()
    }

    pub(crate) fn source_constant_at(&self, pc: usize) -> Option<ItuSourceConstant> {
        let pc = u32::try_from(pc).ok()?;
        let idx = self
            .source_constants
            .binary_search_by_key(&pc, |&(offset, _)| offset)
            .ok()?;
        Some(self.source_constants[idx].1)
    }

    /// Assert structural invariants of this frame map against `ops_len` and
    /// `max_stack` (used in `NEOVM_ITU=verify` and unit tests).
    pub(crate) fn verify_invariants(&self, ops_len: usize, max_stack: usize) -> bool {
        for &(_, slot) in &self.formal_lex_slots {
            if usize::from(slot) >= max_stack {
                return false;
            }
        }
        let mut prev_pc: Option<u32> = None;
        for (pc, site) in &self.sites {
            if prev_pc.is_some_and(|p| p >= *pc) {
                return false;
            }
            prev_pc = Some(*pc);
            if (*pc as usize) >= ops_len {
                return false;
            }
            for &(_, slot) in &site.lex_slots {
                if usize::from(slot) >= max_stack {
                    return false;
                }
            }
            for enc in &site.enclosing {
                if usize::from(enc.locals_before_count) > site.lex_slots.len()
                    || usize::from(enc.locals_inside_count) > site.lex_slots.len()
                {
                    return false;
                }
            }
        }
        self.statement_resumes
            .iter()
            .all(|&(pc, _)| (pc as usize) < ops_len)
            && self
                .source_depth
                .iter()
                .all(|&(pc, _)| (pc as usize) < ops_len)
            && self
                .source_depth
                .is_sorted_by(|left, right| left.0 < right.0)
            && self
                .source_constants
                .iter()
                .all(|&(pc, _)| (pc as usize) < ops_len)
            && self
                .source_constants
                .is_sorted_by(|left, right| left.0 < right.0)
    }
}

/// Captured operand values when an inlined primitive op faults on the cold path.
#[derive(Clone, Debug)]
pub(crate) struct ItuInlinedFault {
    pub(crate) sym: SymId,
    pub(crate) args: SmallVec<[Value; 3]>,
}

/// Live activation record for an executing ITU hidden bytecode function.
///
/// Pushed on entry to the hidden `ByteCodeFunction` and popped unconditionally
/// on exit. Never read on the happy path; inspected only when Lisp walks
/// backtraces or enters a signal hook / debugger.
#[derive(Clone, Debug)]
pub(crate) struct ItuActiveFrame {
    /// Specpdl index of the physical `SpecBinding::Backtrace*` entry for the
    /// interpreted function itself (pushed by `funcall`/`eval_sub_cons`/`Op::Call`
    /// with the original interpreted function value).
    pub(crate) owner_specpdl_index: usize,
    /// `specpdl.len()` immediately before entering the hidden bytecode frame.
    pub(crate) entry_specpdl_len: usize,
    /// Cache key of this ITU entry (so backtrace observation can mark the entry
    /// to stay on Tier-0 VM if needed).
    pub(crate) cache_key: super::cache::ItuKey,
    /// Raw tagged bits of the hidden `ByteCodeFunction` `Value` for matching
    /// `Vm::run_frame` / `Vm::run_resumed_frame`.
    pub(crate) hidden_bc_bits: usize,
    /// `frame_base` in `ctx.bc_buf` while running on Tier-0 VM (including after
    /// Cranelift JIT precise deopt via `Vm::run_resumed_frame`). `None` while
    /// executing inside a native JIT leaf.
    pub(crate) bc_frame_base: Option<usize>,
    /// Latest bytecode PC recorded at `Op::Call`, `Op::CallBuiltinSym`, or a
    /// cold signal / quit site.
    pub(crate) active_pc: Option<usize>,
    /// Caller depth before this hidden frame evaluates its first source form.
    pub(crate) entry_depth: usize,
    /// Present when an inlined primitive op faulted and did not push its own
    /// physical `InlineErrorOp` backtrace frame.
    pub(crate) inlined_fault: Option<ItuInlinedFault>,
    /// Immutable frame map shared with `ItuCache`.
    pub(crate) frame_map: Arc<ItuFrameMap>,
    /// True for lexical closures, false for dynamic closures / cons-lambdas.
    pub(crate) lexical: bool,
    pub(crate) body_resume: Option<ItuBodyResume>,
    /// Per-virtual-frame `debug_on_exit` flags set via `backtrace-debug`.
    pub(crate) virtual_debug_on_exit: SmallVec<[bool; 4]>,
}

#[derive(Clone, Debug)]
pub(crate) struct ItuBodyResume {
    pub(crate) proto_id: super::write_state::ProtoGenId,
    pub(crate) lexical_env: Value,
    pub(crate) pending_tail: Option<Value>,
}

impl ItuActiveFrame {
    fn captured_env(&self, bc_buf: &[Value]) -> Option<Value> {
        if self.frame_map.binding_mode != super::eligibility::ItuBindingMode::LexicalCaptured {
            return None;
        }
        self.read_lex_slot(bc_buf, super::CAPTURE_ENV_SLOT)
    }

    /// Read a lexical local's live value from `bc_buf`, if this activation is
    /// currently backed by a VM frame.
    #[inline]
    pub(crate) fn read_lex_slot(&self, bc_buf: &[Value], slot: u16) -> Option<Value> {
        let base = self.bc_frame_base?;
        bc_buf.get(base.checked_add(usize::from(slot))?).copied()
    }

    /// Build a Lisp lexical environment alist for the first `count` entries
    /// in `slots` (innermost first), with the live capture environment as
    /// its tail when present.
    pub(crate) fn build_lexenv_alist(
        &self,
        bc_buf: &[Value],
        slots: &[(SymId, u16)],
        count: usize,
    ) -> Value {
        let mut env = self
            .captured_env(bc_buf)
            .unwrap_or_else(|| Value::cons(Value::T, Value::NIL));
        let limit = count.min(slots.len());
        for &(sym, slot) in &slots[..limit] {
            if let Some(val) = self.read_lex_slot(bc_buf, slot) {
                env = Value::cons(Value::cons(Value::from_sym_id(sym), val), env);
            }
        }
        env
    }

    /// Build the `(sym . val)` alist returned by `backtrace--locals`
    /// (outermost first, matching `misc/mod.rs:725-735` & GNU 31.1).
    pub(crate) fn build_locals_alist(
        &self,
        bc_buf: &[Value],
        slots: &[(SymId, u16)],
        count: usize,
    ) -> Value {
        let mut result = Value::NIL;
        let limit = count.min(slots.len());
        for &(sym, slot) in slots[..limit].iter().rev() {
            if let Some(val) = self.read_lex_slot(bc_buf, slot) {
                result = Value::cons(Value::cons(Value::from_sym_id(sym), val), result);
            }
        }
        let mut captured = self.captured_env(bc_buf).unwrap_or(Value::NIL);
        while captured.is_cons() {
            let binding = captured.cons_car();
            if binding.is_cons() {
                let snapshot = Value::cons(binding.cons_car(), binding.cons_cdr());
                result = Value::cons(snapshot, result);
            }
            captured = captured.cons_cdr();
        }
        result
    }

    /// Reconstruct the virtual backtrace frames belonging to this activation at
    /// its current `active_pc`, ordered **outermost -> innermost**.
    pub(crate) fn current_site(&self) -> Option<&ItuSiteMeta> {
        let pc = self.active_pc?;
        self.frame_map.site_at(pc)
    }

    /// Number of virtual frames currently expanded for this activation.
    pub(crate) fn virtual_frame_count(&self) -> usize {
        let enc_len = self.current_site().map_or(0, |s| s.enclosing.len());
        let fault_len = usize::from(self.inlined_fault.is_some());
        enc_len + fault_len
    }

    /// Trace GC roots held inside this active frame (the faulting operand values).
    pub(crate) fn trace_roots(&self, visit: &mut dyn FnMut(Value)) {
        if let Some(resume) = &self.body_resume {
            visit(resume.lexical_env);
            if let Some(tail) = resume.pending_tail {
                visit(tail);
            }
        }
        if let Some(fault) = &self.inlined_fault {
            for &arg in &fault.args {
                visit(arg);
            }
        }
    }
}
