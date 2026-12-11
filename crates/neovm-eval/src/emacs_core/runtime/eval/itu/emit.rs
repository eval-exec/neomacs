//! Direct Rust AST -> sealed, stack-verified `ByteCodeFunction` emitter for ITU-2.
//!
//! Translates an eligible interpreted closure (`env == (t)` or `env == nil`) or
//! raw `(lambda ...)` cons-lambda into a hidden `ByteCodeFunction` plus its
//! [`ItuFrameMap`] side table.
//!
//! Guarantees:
//! - Completely silent: never invokes `bytecomp.el`, never writes `*Compile-Log*`.
//! - Every emitted chunk passes `seal_hand_assembled_ops()` + `is_stack_verified()`
//!   for the unchecked-fetch Tier-0 VM driver. Source-depth checkpoints
//!   currently require that driver.
//! - Records an [`ItuSiteMeta`] at every call and fallible instruction so lazy
//!   frame reconstruction reproduces exact GNU 31.1 backtraces, locals, and
//!   `backtrace-eval` environments without per-form specpdl pushes on the happy path.

use super::super::Context;
use super::eligibility::{
    EligibilityPlan, ItuBindingMode, ItuRefusalReason, ItuSpecialForm, is_unshadowed_builtin_subr,
};
use super::frame_map::{
    ItuEnclosingForm, ItuFrameMap, ItuInlinedCall, ItuSiteMeta, ItuSourceConstant, ItuSourceDepth,
};
use crate::emacs_core::bytecode::ByteCodeFunctionExt as _;
use crate::emacs_core::bytecode::chunk::ByteCodeFunction;
use crate::emacs_core::bytecode::opcode::Op;
use neovm_value::intern::{SymId, intern, resolve_sym};
use neovm_value::tagged::bytecode::function_slots::{ArgTemplate, FunctionParams, StackDepth};
use neovm_value::tagged::value::ValueKind;
use neovm_value::value::Value;
use smallvec::SmallVec;
use std::sync::Arc;

/// Output of compiling one interpreted function.
pub(crate) struct CompiledItu {
    pub(crate) bc: ByteCodeFunction,
    pub(crate) frame_map: Arc<ItuFrameMap>,
}

/// Classification of an inlined primitive instruction.
#[derive(Clone, Debug)]
pub(crate) struct InlinedOpSpec {
    pub(crate) op: Op,
    /// True if Neomacs's VM/signal dispatcher already pushes a physical
    /// `SpecBinding::Backtrace` via `InlineErrorOp` when this op signals.
    pub(crate) vm_pushes_inline_error_bt: bool,
    /// True if this opcode can signal an error (needs a frame-map site).
    pub(crate) fallible: bool,
}

impl InlinedOpSpec {
    pub(super) fn changes_source(&self) -> bool {
        matches!(
            self.op,
            Op::Setcar | Op::Setcdr | Op::Aset | Op::Nreverse | Op::Put | Op::CallBuiltinSym(_, 1)
        )
    }
}

/// Return the VM opcode for an unshadowed built-in primitive call `(sym arg...)`
/// with exact arity `nargs`.
pub(crate) fn inlined_op_for(ctx: &Context, sym: SymId, nargs: usize) -> Option<InlinedOpSpec> {
    if !is_unshadowed_builtin_subr(ctx, sym) {
        return None;
    }
    let name = resolve_sym(sym);
    let spec = match (name, nargs) {
        // 0-arg buffer primitives (via CallBuiltinSym, fallible? point/point-min/point-max cannot fail)
        ("point", 0) | ("point-min", 0) | ("point-max", 0) => InlinedOpSpec {
            op: Op::CallBuiltinSym(sym, 0),
            vm_pushes_inline_error_bt: false,
            fallible: false,
        },
        ("goto-char", 1) => InlinedOpSpec {
            op: Op::CallBuiltinSym(sym, 1),
            vm_pushes_inline_error_bt: false,
            fallible: true,
        },

        // 1-arg arithmetic & predicates
        ("1+", 1) => InlinedOpSpec {
            op: Op::Add1,
            vm_pushes_inline_error_bt: false,
            fallible: true,
        },
        ("1-", 1) => InlinedOpSpec {
            op: Op::Sub1,
            vm_pushes_inline_error_bt: false,
            fallible: true,
        },
        ("-", 1) => InlinedOpSpec {
            op: Op::Negate,
            vm_pushes_inline_error_bt: false,
            fallible: true,
        },
        ("car", 1) => InlinedOpSpec {
            op: Op::Car,
            vm_pushes_inline_error_bt: true,
            fallible: true,
        },
        ("cdr", 1) => InlinedOpSpec {
            op: Op::Cdr,
            vm_pushes_inline_error_bt: true,
            fallible: true,
        },
        ("car-safe", 1) => InlinedOpSpec {
            op: Op::CarSafe,
            vm_pushes_inline_error_bt: false,
            fallible: false,
        },
        ("cdr-safe", 1) => InlinedOpSpec {
            op: Op::CdrSafe,
            vm_pushes_inline_error_bt: false,
            fallible: false,
        },
        ("null", 1) => InlinedOpSpec {
            op: Op::Null,
            vm_pushes_inline_error_bt: false,
            fallible: false,
        },
        ("not", 1) => InlinedOpSpec {
            op: Op::Not,
            vm_pushes_inline_error_bt: false,
            fallible: false,
        },
        ("consp", 1) => InlinedOpSpec {
            op: Op::Consp,
            vm_pushes_inline_error_bt: false,
            fallible: false,
        },
        ("listp", 1) => InlinedOpSpec {
            op: Op::Listp,
            vm_pushes_inline_error_bt: false,
            fallible: false,
        },
        ("symbolp", 1) => InlinedOpSpec {
            op: Op::Symbolp,
            vm_pushes_inline_error_bt: false,
            fallible: false,
        },
        ("stringp", 1) => InlinedOpSpec {
            op: Op::Stringp,
            vm_pushes_inline_error_bt: false,
            fallible: false,
        },
        ("integerp", 1) => InlinedOpSpec {
            op: Op::Integerp,
            vm_pushes_inline_error_bt: false,
            fallible: false,
        },
        ("numberp", 1) => InlinedOpSpec {
            op: Op::Numberp,
            vm_pushes_inline_error_bt: false,
            fallible: false,
        },
        ("length", 1) => InlinedOpSpec {
            op: Op::Length,
            vm_pushes_inline_error_bt: false,
            fallible: true,
        },
        ("nreverse", 1) => InlinedOpSpec {
            op: Op::Nreverse,
            vm_pushes_inline_error_bt: false,
            fallible: true,
        },
        ("symbol-value", 1) => InlinedOpSpec {
            op: Op::SymbolValue,
            vm_pushes_inline_error_bt: false,
            fallible: true,
        },
        ("symbol-function", 1) => InlinedOpSpec {
            op: Op::SymbolFunction,
            vm_pushes_inline_error_bt: false,
            fallible: true,
        },

        // 2-arg arithmetic, comparisons, list & array ops
        ("+", 2) => InlinedOpSpec {
            op: Op::Add,
            vm_pushes_inline_error_bt: false,
            fallible: true,
        },
        ("-", 2) => InlinedOpSpec {
            op: Op::Sub,
            vm_pushes_inline_error_bt: false,
            fallible: true,
        },
        ("*", 2) => InlinedOpSpec {
            op: Op::Mul,
            vm_pushes_inline_error_bt: false,
            fallible: true,
        },
        ("/", 2) => InlinedOpSpec {
            op: Op::Div,
            vm_pushes_inline_error_bt: false,
            fallible: true,
        },
        ("%", 2) => InlinedOpSpec {
            op: Op::Rem,
            vm_pushes_inline_error_bt: false,
            fallible: true,
        },
        ("=", 2) => InlinedOpSpec {
            op: Op::Eqlsign,
            vm_pushes_inline_error_bt: false,
            fallible: true,
        },
        ("<", 2) => InlinedOpSpec {
            op: Op::Lss,
            vm_pushes_inline_error_bt: false,
            fallible: true,
        },
        (">", 2) => InlinedOpSpec {
            op: Op::Gtr,
            vm_pushes_inline_error_bt: false,
            fallible: true,
        },
        ("<=", 2) => InlinedOpSpec {
            op: Op::Leq,
            vm_pushes_inline_error_bt: false,
            fallible: true,
        },
        (">=", 2) => InlinedOpSpec {
            op: Op::Geq,
            vm_pushes_inline_error_bt: false,
            fallible: true,
        },
        ("max", 2) => InlinedOpSpec {
            op: Op::Max,
            vm_pushes_inline_error_bt: false,
            fallible: true,
        },
        ("min", 2) => InlinedOpSpec {
            op: Op::Min,
            vm_pushes_inline_error_bt: false,
            fallible: true,
        },
        ("eq", 2) => InlinedOpSpec {
            op: Op::Eq,
            vm_pushes_inline_error_bt: false,
            fallible: false,
        },
        ("equal", 2) => InlinedOpSpec {
            op: Op::Equal,
            vm_pushes_inline_error_bt: false,
            fallible: false,
        },
        ("cons", 2) => InlinedOpSpec {
            op: Op::Cons,
            vm_pushes_inline_error_bt: false,
            fallible: false,
        },
        ("nth", 2) => InlinedOpSpec {
            op: Op::Nth,
            vm_pushes_inline_error_bt: true,
            fallible: true,
        },
        ("nthcdr", 2) => InlinedOpSpec {
            op: Op::Nthcdr,
            vm_pushes_inline_error_bt: false,
            fallible: true,
        },
        ("setcar", 2) => InlinedOpSpec {
            op: Op::Setcar,
            vm_pushes_inline_error_bt: true,
            fallible: true,
        },
        ("setcdr", 2) => InlinedOpSpec {
            op: Op::Setcdr,
            vm_pushes_inline_error_bt: true,
            fallible: true,
        },
        ("elt", 2) => InlinedOpSpec {
            op: Op::Elt,
            vm_pushes_inline_error_bt: true,
            fallible: true,
        },
        ("memq", 2) => InlinedOpSpec {
            op: Op::Memq,
            vm_pushes_inline_error_bt: false,
            fallible: true,
        },
        ("assq", 2) => InlinedOpSpec {
            op: Op::Assq,
            vm_pushes_inline_error_bt: false,
            fallible: true,
        },
        ("member", 2) => InlinedOpSpec {
            op: Op::Member,
            vm_pushes_inline_error_bt: false,
            fallible: true,
        },
        ("aref", 2) => InlinedOpSpec {
            op: Op::Aref,
            vm_pushes_inline_error_bt: true,
            fallible: true,
        },
        ("get", 2) => InlinedOpSpec {
            op: Op::Get,
            vm_pushes_inline_error_bt: false,
            fallible: true,
        },
        ("string-equal", 2) => InlinedOpSpec {
            op: Op::StringEqual,
            vm_pushes_inline_error_bt: false,
            fallible: true,
        },
        ("string-lessp", 2) => InlinedOpSpec {
            op: Op::StringLessp,
            vm_pushes_inline_error_bt: false,
            fallible: true,
        },

        // 3-arg ops
        ("aset", 3) => InlinedOpSpec {
            op: Op::Aset,
            vm_pushes_inline_error_bt: true,
            fallible: true,
        },
        ("put", 3) => InlinedOpSpec {
            op: Op::Put,
            vm_pushes_inline_error_bt: false,
            fallible: true,
        },

        _ => return None,
    };
    Some(spec)
}

struct Emitter<'a> {
    ctx: &'a Context,
    plan: &'a EligibilityPlan,
    mode: ItuBindingMode,
    bc: ByteCodeFunction,
    cur_depth: usize,
    max_depth: usize,
    /// Active lexical bindings in stack-slot order (outermost -> innermost).
    lex_env: Vec<(SymId, u16)>,
    /// Active enclosing interpreted forms (outermost -> innermost).
    enclosing: Vec<ItuEnclosingForm>,
    /// Recorded PC -> frame-map site entries.
    sites: Vec<(u32, ItuSiteMeta)>,
    source_depth: usize,
    source_depth_sites: Vec<(u32, ItuSourceDepth)>,
    source_constants: Vec<(u32, ItuSourceConstant)>,
}

impl<'a> Emitter<'a> {
    fn new(
        ctx: &'a Context,
        plan: &'a EligibilityPlan,
        mode: ItuBindingMode,
        bc: ByteCodeFunction,
        entry_depth: usize,
    ) -> Self {
        Self {
            ctx,
            plan,
            mode,
            bc,
            cur_depth: entry_depth,
            max_depth: entry_depth,
            lex_env: Vec::new(),
            enclosing: Vec::new(),
            sites: Vec::new(),
            source_depth: 0,
            source_depth_sites: Vec::new(),
            source_constants: Vec::new(),
        }
    }

    #[inline]
    fn adjust_depth(&mut self, delta: isize) {
        let next = self.cur_depth as isize + delta;
        debug_assert!(next >= 0, "ITU emitter stack underflow");
        self.cur_depth = next as usize;
        if self.cur_depth > self.max_depth {
            self.max_depth = self.cur_depth;
        }
    }

    #[inline]
    fn emit_op(&mut self, op: Op, delta: isize) -> u32 {
        let pc = self.bc.current_offset();
        self.bc.emit(op);
        self.adjust_depth(delta);
        pc
    }

    /// Record a frame-map site at the upcoming instruction offset `self.bc.current_offset()`.
    fn record_site(&mut self, inlined_call: Option<ItuInlinedCall>) {
        let pc = self.bc.current_offset();
        let meta = ItuSiteMeta {
            enclosing: self.enclosing.iter().cloned().collect(),
            lex_slots: self.lex_env.iter().copied().collect(),
            inlined_call,
        };
        self.sites.push((pc, meta));
    }

    fn emit_source_depth(&mut self, event: ItuSourceDepth) {
        // Give the event its own PC. A backedge can reenter the condition of
        // a while without recharging the already active while form.
        let next = self.bc.current_offset() + 1;
        let pc = self.emit_op(Op::Goto(next), 0);
        self.source_depth_sites.push((pc, event));
    }

    fn emit_const(&mut self, val: Value) {
        if val.is_nil() {
            self.emit_op(Op::Nil, 1);
        } else if val.is_t() {
            self.emit_op(Op::True, 1);
        } else {
            let idx = self.bc.add_constant(val);
            self.emit_op(Op::Constant(idx), 1);
        }
    }

    fn add_sym_const(&mut self, sym: SymId) -> u16 {
        self.bc.add_constant(Value::from_sym_id(sym))
    }

    /// Look up `sym` in the active lexical environment (innermost wins).
    fn lookup_lex(&self, sym: SymId) -> Option<u16> {
        if self.mode != ItuBindingMode::LexicalEmptyEnv {
            return None;
        }
        self.lex_env
            .iter()
            .rev()
            .find(|&&(s, _)| s == sym)
            .map(|&(_, slot)| slot)
    }

    fn emit_stack_ref(&mut self, slot: u16) -> Result<(), ItuRefusalReason> {
        let offset = self
            .cur_depth
            .checked_sub(1 + usize::from(slot))
            .ok_or(ItuRefusalReason::StackVerifyFailed)?;
        let offset_u16 = u16::try_from(offset).map_err(|_| ItuRefusalReason::StackVerifyFailed)?;
        self.emit_op(Op::StackRef(offset_u16), 1);
        Ok(())
    }

    fn emit_stack_set(&mut self, slot: u16) -> Result<(), ItuRefusalReason> {
        let offset = self
            .cur_depth
            .checked_sub(1 + usize::from(slot))
            .ok_or(ItuRefusalReason::StackVerifyFailed)?;
        let offset_u16 = u16::try_from(offset).map_err(|_| ItuRefusalReason::StackVerifyFailed)?;
        self.emit_op(Op::StackSet(offset_u16), -1);
        Ok(())
    }

    /// The first hidden argument is the actual alist used by the tree walker.
    /// Look it up at the access site so code running earlier in the body can
    /// change which cell owns this name without changing the prototype.
    fn emit_capture_lookup(&mut self, sym: SymId) -> Result<u32, ItuRefusalReason> {
        self.emit_const(Value::from_sym_id(sym));
        self.emit_stack_ref(super::CAPTURE_ENV_SLOT)?;
        self.record_site(None);
        self.emit_op(Op::Assq, -1);
        self.emit_op(Op::Dup, 1);
        Ok(self.emit_op(Op::GotoIfNil(0), -1))
    }

    fn emit_capture_ref(&mut self, sym: SymId) -> Result<(), ItuRefusalReason> {
        let missing = self.emit_capture_lookup(sym)?;
        self.emit_op(Op::Cdr, 0);
        let done = self.emit_op(Op::Goto(0), 0);

        self.bc.patch_jump(missing, self.bc.current_offset());
        self.emit_op(Op::Pop, -1);
        let idx = self.add_sym_const(sym);
        self.record_site(None);
        self.emit_op(Op::VarRef(idx), 1);
        self.bc.patch_jump(done, self.bc.current_offset());
        Ok(())
    }

    fn emit_capture_set(&mut self, sym: SymId) -> Result<(), ItuRefusalReason> {
        let missing = self.emit_capture_lookup(sym)?;
        let branch_depth = self.cur_depth;
        // Keep the RHS below the binding until Setcdr has consumed both
        // operands. The calling Setq already retains the final result.
        self.emit_op(Op::StackRef(1), 1);
        self.emit_op(Op::Setcdr, -1);
        self.emit_op(Op::Pop, -1);
        self.emit_op(Op::Pop, -1);
        let done = self.emit_op(Op::Goto(0), 0);

        self.bc.patch_jump(missing, self.bc.current_offset());
        self.cur_depth = branch_depth;
        self.emit_op(Op::Pop, -1);
        let idx = self.add_sym_const(sym);
        self.record_site(None);
        self.emit_op(Op::VarSet(idx), -1);
        self.bc.patch_jump(done, self.bc.current_offset());
        Ok(())
    }

    /// Discard `n` slots directly below TOS while keeping TOS.
    fn emit_discard_keep_tos(&mut self, mut n: usize) {
        while n > 0 {
            let chunk = n.min(127);
            self.emit_op(Op::DiscardN(0x80 | (chunk as u8)), -(chunk as isize));
            n -= chunk;
        }
    }

    /// Discard `n` top-of-stack slots without preserving TOS.
    fn emit_discard_plain(&mut self, mut n: usize) {
        while n > 0 {
            let chunk = n.min(127);
            self.emit_op(Op::DiscardN(chunk as u8), -(chunk as isize));
            n -= chunk;
        }
    }

    fn emit_unbind(&mut self, mut n: usize) {
        while n > 0 {
            let chunk = n.min(u16::MAX as usize);
            self.emit_op(Op::Unbind(chunk as u16), 0);
            n -= chunk;
        }
    }

    fn emit_progn_slice(&mut self, forms: &[Value]) -> Result<(), ItuRefusalReason> {
        if forms.is_empty() {
            self.emit_op(Op::Nil, 1);
            return Ok(());
        }
        for (i, &form) in forms.iter().enumerate() {
            self.emit_form(form)?;
            if i + 1 < forms.len() {
                self.emit_op(Op::Pop, -1);
            }
        }
        Ok(())
    }

    fn emit_function_body(
        &mut self,
        mut body: Value,
        resumable: bool,
    ) -> Result<Vec<(u32, u16)>, ItuRefusalReason> {
        if !resumable {
            let forms = Self::collect_list(body);
            if forms[..forms.len().saturating_sub(1)]
                .iter()
                .any(|form| self.plan.live_source_forms.contains(&form.bits()))
            {
                self.emit_source_constant(body, ItuSourceConstant::EvalBody)?;
            } else {
                self.emit_progn_slice(&forms)?;
            }
            return Ok(Vec::new());
        }
        let mut resumes = Vec::new();
        if body.is_nil() {
            self.emit_op(Op::Nil, 1);
        }
        while body.is_cons() {
            let form = body.cons_car();
            body = body.cons_cdr();
            self.emit_form(form)?;
            if body.is_cons() {
                // Fprogn captures this pointer before executing the current
                // form. The constant roots it if that form unlinks it.
                let tail = self.bc.add_constant(body);
                let boundary = self.emit_op(Op::Pop, -1);
                resumes.push((boundary, tail));
            }
        }
        Ok(resumes)
    }

    fn collect_list(mut list: Value) -> Vec<Value> {
        let mut out = Vec::new();
        while list.is_cons() {
            out.push(list.cons_car());
            list = list.cons_cdr();
        }
        out
    }

    fn emit_form(&mut self, form: Value) -> Result<(), ItuRefusalReason> {
        match form.kind() {
            // GNU eval_sub checks lexical bindings even for t and nil.
            ValueKind::Nil if self.mode == ItuBindingMode::LexicalCaptured => {
                self.emit_capture_ref(super::super::nil_symbol())
            }
            ValueKind::T if self.mode == ItuBindingMode::LexicalCaptured => {
                self.emit_capture_ref(super::super::t_symbol())
            }
            ValueKind::Nil => {
                self.emit_op(Op::Nil, 1);
                Ok(())
            }
            ValueKind::T => {
                self.emit_op(Op::True, 1);
                Ok(())
            }
            ValueKind::Symbol(sym) => {
                if self.mode == ItuBindingMode::LexicalCaptured {
                    return self.emit_capture_ref(sym);
                }
                let name = resolve_sym(sym);
                if name.starts_with(':') {
                    self.emit_const(form);
                    return Ok(());
                }
                if let Some(slot) = self.lookup_lex(sym) {
                    self.emit_stack_ref(slot)
                } else {
                    let idx = self.add_sym_const(sym);
                    self.record_site(None);
                    self.emit_op(Op::VarRef(idx), 1);
                    Ok(())
                }
            }
            ValueKind::Cons => {
                let ValueKind::Symbol(head) = form.cons_car().kind() else {
                    return Err(ItuRefusalReason::NonSymbolHead);
                };
                let tail = form.cons_cdr();
                let special = ItuSpecialForm::from_sym(head);
                if self.plan.live_source_forms.contains(&form.bits())
                    || self.mode == ItuBindingMode::LexicalCaptured
                        && matches!(
                            special,
                            Some(
                                ItuSpecialForm::Let
                                    | ItuSpecialForm::LetStar
                                    | ItuSpecialForm::ConditionCase
                                    | ItuSpecialForm::UnwindProtect
                            )
                        )
                {
                    return self.emit_source_constant(form, ItuSourceConstant::EvalForm);
                }
                let inline = if special.is_none() {
                    let args = Self::collect_list(tail);
                    // Only atom operands can lower here. Successful atom
                    // evaluation cannot enter Lisp between operands.
                    let Some(spec) = inlined_op_for(self.ctx, head, args.len())
                        .filter(|_| args.iter().all(|arg| !arg.is_cons()))
                    else {
                        return self.emit_source_constant(form, ItuSourceConstant::EvalForm);
                    };
                    Some((args, spec))
                } else {
                    None
                };
                let parent = self.source_depth;
                self.record_site(None);
                self.emit_source_depth(ItuSourceDepth::Enter { parent });
                self.source_depth += 1;
                if let Some(special) = special {
                    self.emit_special_form(head, special, tail)?;
                } else if let Some((args, spec)) = inline {
                    self.emit_inline_call(head, tail, &args, spec)?;
                }
                self.source_depth = parent;
                self.emit_source_depth(ItuSourceDepth::Restore { depth: parent });
                Ok(())
            }
            _ => {
                self.emit_const(form);
                Ok(())
            }
        }
    }

    fn emit_source_constant(
        &mut self,
        source: Value,
        operation: ItuSourceConstant,
    ) -> Result<(), ItuRefusalReason> {
        if !self.lex_env.is_empty() {
            // A replacement operand may use setq or capture a binding. Retry
            // with real interpreter cells, never a snapshot of VM locals.
            return Err(ItuRefusalReason::LiveSourceNeedsLexicalEnvironment);
        }
        self.record_site(None);
        self.source_constants
            .push((self.bc.current_offset(), operation));
        self.emit_const(source);
        Ok(())
    }

    fn emit_inline_call(
        &mut self,
        head: SymId,
        tail: Value,
        args: &[Value],
        spec: InlinedOpSpec,
    ) -> Result<(), ItuRefusalReason> {
        self.push_simple_enclosing(head, tail);
        for &arg in args {
            self.emit_form(arg)?;
        }
        self.enclosing.pop();
        if spec.fallible {
            self.record_site(Some(ItuInlinedCall {
                sym: head,
                arity: args.len() as u8,
                vm_pushes_inline_error_bt: spec.vm_pushes_inline_error_bt,
            }));
        }
        self.emit_op(spec.op, 1 - args.len() as isize);
        Ok(())
    }

    fn push_simple_enclosing(&mut self, head: SymId, tail: Value) {
        self.bc.add_constant(tail);
        let count = self.lex_env.len() as u16;
        self.enclosing.push(ItuEnclosingForm {
            head,
            raw_args_bits: tail.bits(),
            binds_locals: false,
            locals_before_count: count,
            locals_inside_count: count,
        });
    }

    fn emit_special_form(
        &mut self,
        head_sym: SymId,
        sf: ItuSpecialForm,
        tail: Value,
    ) -> Result<(), ItuRefusalReason> {
        match sf {
            ItuSpecialForm::Quote => {
                let datum = tail.cons_car();
                self.emit_const(datum);
                Ok(())
            }

            ItuSpecialForm::Function => {
                // Lambda-valued forms enter the live source evaluator.
                self.emit_const(tail.cons_car());
                Ok(())
            }

            ItuSpecialForm::Progn => {
                let forms = Self::collect_list(tail);
                self.push_simple_enclosing(head_sym, tail);
                self.emit_progn_slice(&forms)?;
                self.enclosing.pop();
                Ok(())
            }

            ItuSpecialForm::Prog1 => {
                let forms = Self::collect_list(tail);
                self.push_simple_enclosing(head_sym, tail);
                self.emit_form(forms[0])?;
                for &f in &forms[1..] {
                    self.emit_form(f)?;
                    self.emit_op(Op::Pop, -1);
                }
                self.enclosing.pop();
                Ok(())
            }

            ItuSpecialForm::Prog2 => {
                let forms = Self::collect_list(tail);
                self.push_simple_enclosing(head_sym, tail);
                self.emit_form(forms[0])?;
                self.emit_op(Op::Pop, -1);
                self.emit_form(forms[1])?;
                for &f in &forms[2..] {
                    self.emit_form(f)?;
                    self.emit_op(Op::Pop, -1);
                }
                self.enclosing.pop();
                Ok(())
            }

            ItuSpecialForm::If => {
                let forms = Self::collect_list(tail);
                self.push_simple_enclosing(head_sym, tail);
                self.emit_form(forms[0])?;
                let j_else = self.emit_op(Op::GotoIfNil(0), -1);
                let depth_after_cond = self.cur_depth;
                self.emit_form(forms[1])?;
                let j_end = self.emit_op(Op::Goto(0), 0);
                let else_pc = self.bc.current_offset();
                self.bc.patch_jump(j_else, else_pc);
                self.cur_depth = depth_after_cond;
                self.emit_progn_slice(&forms[2..])?;
                let end_pc = self.bc.current_offset();
                self.bc.patch_jump(j_end, end_pc);
                self.enclosing.pop();
                Ok(())
            }

            ItuSpecialForm::Cond => {
                let clauses = Self::collect_list(tail);
                if clauses.is_empty() {
                    self.emit_op(Op::Nil, 1);
                    return Ok(());
                }
                self.push_simple_enclosing(head_sym, tail);
                let base_depth = self.cur_depth;
                let mut end_jumps = Vec::with_capacity(clauses.len());
                for clause in clauses {
                    let parts = Self::collect_list(clause);
                    self.cur_depth = base_depth;
                    self.emit_form(parts[0])?;
                    if parts.len() == 1 {
                        // Single-element clause `(TEST)`: keep non-nil TEST value.
                        let j = self.emit_op(Op::GotoIfNotNilElsePop(0), -1);
                        end_jumps.push(j);
                    } else {
                        let j_next = self.emit_op(Op::GotoIfNil(0), -1);
                        self.emit_progn_slice(&parts[1..])?;
                        let j_end = self.emit_op(Op::Goto(0), 0);
                        end_jumps.push(j_end);
                        let next_pc = self.bc.current_offset();
                        self.bc.patch_jump(j_next, next_pc);
                    }
                }
                self.cur_depth = base_depth;
                self.emit_op(Op::Nil, 1);
                let end_pc = self.bc.current_offset();
                for j in end_jumps {
                    self.bc.patch_jump(j, end_pc);
                }
                self.enclosing.pop();
                Ok(())
            }

            ItuSpecialForm::And => {
                let forms = Self::collect_list(tail);
                if forms.is_empty() {
                    self.emit_op(Op::True, 1);
                    return Ok(());
                }
                self.push_simple_enclosing(head_sym, tail);
                let mut end_jumps = Vec::with_capacity(forms.len().saturating_sub(1));
                for &f in &forms[..forms.len() - 1] {
                    self.emit_form(f)?;
                    let j = self.emit_op(Op::GotoIfNilElsePop(0), -1);
                    end_jumps.push(j);
                }
                self.emit_form(*forms.last().unwrap())?;
                let end_pc = self.bc.current_offset();
                for j in end_jumps {
                    self.bc.patch_jump(j, end_pc);
                }
                self.enclosing.pop();
                Ok(())
            }

            ItuSpecialForm::Or => {
                let forms = Self::collect_list(tail);
                if forms.is_empty() {
                    self.emit_op(Op::Nil, 1);
                    return Ok(());
                }
                self.push_simple_enclosing(head_sym, tail);
                let mut end_jumps = Vec::with_capacity(forms.len().saturating_sub(1));
                for &f in &forms[..forms.len() - 1] {
                    self.emit_form(f)?;
                    let j = self.emit_op(Op::GotoIfNotNilElsePop(0), -1);
                    end_jumps.push(j);
                }
                self.emit_form(*forms.last().unwrap())?;
                let end_pc = self.bc.current_offset();
                for j in end_jumps {
                    self.bc.patch_jump(j, end_pc);
                }
                self.enclosing.pop();
                Ok(())
            }

            ItuSpecialForm::While => {
                let forms = Self::collect_list(tail);
                self.push_simple_enclosing(head_sym, tail);
                let loop_pc = self.bc.current_offset();
                self.emit_form(forms[0])?;
                let j_end = self.emit_op(Op::GotoIfNil(0), -1);
                for &f in &forms[1..] {
                    self.emit_form(f)?;
                    self.emit_op(Op::Pop, -1);
                }
                self.emit_op(Op::Goto(loop_pc), 0);
                let end_pc = self.bc.current_offset();
                self.bc.patch_jump(j_end, end_pc);
                self.emit_op(Op::Nil, 1);
                self.enclosing.pop();
                Ok(())
            }

            ItuSpecialForm::Setq => {
                let args = Self::collect_list(tail);
                if args.is_empty() {
                    self.emit_op(Op::Nil, 1);
                    return Ok(());
                }
                self.push_simple_enclosing(head_sym, tail);
                let num_pairs = args.len() / 2;
                for (i, pair) in args.chunks_exact(2).enumerate() {
                    let ValueKind::Symbol(sym) = pair[0].kind() else {
                        return Err(ItuRefusalReason::MalformedSpecialForm);
                    };
                    let is_last = i + 1 == num_pairs;
                    self.emit_form(pair[1])?;
                    if is_last {
                        self.emit_op(Op::Dup, 1);
                    }
                    if let Some(slot) = self.lookup_lex(sym) {
                        self.emit_stack_set(slot)?;
                    } else if self.mode == ItuBindingMode::LexicalCaptured {
                        self.emit_capture_set(sym)?;
                    } else {
                        let idx = self.add_sym_const(sym);
                        self.record_site(None);
                        self.emit_op(Op::VarSet(idx), -1);
                    }
                }
                self.enclosing.pop();
                Ok(())
            }

            ItuSpecialForm::Let => self.emit_let(head_sym, tail, false),
            ItuSpecialForm::LetStar => self.emit_let(head_sym, tail, true),

            ItuSpecialForm::Catch => {
                let forms = Self::collect_list(tail);
                self.push_simple_enclosing(head_sym, tail);
                self.emit_form(forms[0])?;
                let j_after = self.emit_op(Op::PushCatch(0), -1);
                self.emit_progn_slice(&forms[1..])?;
                self.emit_op(Op::PopHandler, 0);
                let after_pc = self.bc.current_offset();
                self.bc.patch_jump(j_after, after_pc);
                self.enclosing.pop();
                Ok(())
            }

            ItuSpecialForm::UnwindProtect => {
                let forms = Self::collect_list(tail);
                self.push_simple_enclosing(head_sym, tail);
                let cleanup_list = tail.cons_cdr();
                if cleanup_list.is_nil() {
                    self.emit_form(forms[0])?;
                } else {
                    self.emit_const(cleanup_list);
                    self.emit_op(Op::UnwindProtectPop, -1);
                    self.emit_form(forms[0])?;
                    self.emit_unbind(1);
                }
                self.enclosing.pop();
                Ok(())
            }

            ItuSpecialForm::SaveExcursion => {
                let forms = Self::collect_list(tail);
                self.push_simple_enclosing(head_sym, tail);
                self.emit_op(Op::SaveExcursion, 0);
                self.emit_progn_slice(&forms)?;
                self.emit_unbind(1);
                self.enclosing.pop();
                Ok(())
            }

            ItuSpecialForm::SaveCurrentBuffer => {
                let forms = Self::collect_list(tail);
                self.push_simple_enclosing(head_sym, tail);
                self.emit_op(Op::SaveCurrentBuffer, 0);
                self.emit_progn_slice(&forms)?;
                self.emit_unbind(1);
                self.enclosing.pop();
                Ok(())
            }

            ItuSpecialForm::SaveRestriction => {
                let forms = Self::collect_list(tail);
                self.push_simple_enclosing(head_sym, tail);
                self.emit_op(Op::SaveRestriction, 0);
                self.emit_progn_slice(&forms)?;
                self.emit_unbind(1);
                self.enclosing.pop();
                Ok(())
            }

            ItuSpecialForm::ConditionCase => self.emit_condition_case(head_sym, tail),
        }
    }

    fn emit_let(
        &mut self,
        head_sym: SymId,
        tail: Value,
        is_star: bool,
    ) -> Result<(), ItuRefusalReason> {
        let forms = Self::collect_list(tail);
        let bindings = Self::collect_list(forms[0]);
        let body = &forms[1..];
        let locals_before = self.lex_env.len() as u16;

        // Parse binding specs `(sym, init_opt)`.
        let mut parsed: Vec<(SymId, Option<Value>)> = Vec::with_capacity(bindings.len());
        for b in bindings {
            match b.kind() {
                ValueKind::Symbol(sym) => parsed.push((sym, None)),
                ValueKind::Cons => {
                    let parts = Self::collect_list(b);
                    let ValueKind::Symbol(sym) = parts[0].kind() else {
                        return Err(ItuRefusalReason::MalformedSpecialForm);
                    };
                    parsed.push((sym, parts.get(1).copied()));
                }
                _ => return Err(ItuRefusalReason::MalformedSpecialForm),
            }
        }

        // Push enclosing form for init evaluation (binds_locals = false while
        // evaluating inits; flipped to true with updated locals_inside_count
        // once the bindings are active for the body).
        let enc_idx = self.enclosing.len();
        self.bc.add_constant(tail);
        self.enclosing.push(ItuEnclosingForm {
            head: head_sym,
            raw_args_bits: tail.bits(),
            binds_locals: false,
            locals_before_count: locals_before,
            locals_inside_count: locals_before,
        });

        let saved_lex_len = self.lex_env.len();
        let mut special_binds = 0usize;
        let mut stack_slots_pushed = 0usize;

        if !is_star {
            // `let`: evaluate all init forms in the outer scope first.
            let base_slot = self.cur_depth;
            for &(_, init_opt) in &parsed {
                if let Some(init) = init_opt {
                    self.emit_form(init)?;
                } else {
                    self.emit_op(Op::Nil, 1);
                }
            }
            if self.mode == ItuBindingMode::Dynamic {
                // Bind strictly left-to-right (preserving GNU duplicate-var order),
                // then discard the temporary init slots.
                for (i, &(sym, _)) in parsed.iter().enumerate() {
                    let slot = u16::try_from(base_slot + i)
                        .map_err(|_| ItuRefusalReason::StackVerifyFailed)?;
                    self.emit_stack_ref(slot)?;
                    let idx = self.add_sym_const(sym);
                    self.emit_op(Op::VarBind(idx), -1);
                    special_binds += 1;
                }
                self.emit_discard_plain(parsed.len());
            } else {
                // Lexical `let`: keep evaluated slots on stack; bind special vars
                // dynamically and register non-special vars in `lex_env`.
                stack_slots_pushed = parsed.len();
                let mut new_lex = Vec::new();
                for (i, &(sym, _)) in parsed.iter().enumerate() {
                    let slot = u16::try_from(base_slot + i)
                        .map_err(|_| ItuRefusalReason::StackVerifyFailed)?;
                    if self.ctx.obarray.is_special_id(sym) {
                        self.emit_stack_ref(slot)?;
                        let idx = self.add_sym_const(sym);
                        self.emit_op(Op::VarBind(idx), -1);
                        special_binds += 1;
                    } else {
                        new_lex.push((sym, slot));
                    }
                }
                self.lex_env.extend(new_lex);
            }
        } else {
            // `let*`: evaluate and bind sequentially left-to-right.
            for &(sym, init_opt) in &parsed {
                if let Some(init) = init_opt {
                    self.emit_form(init)?;
                } else {
                    self.emit_op(Op::Nil, 1);
                }
                if self.mode == ItuBindingMode::Dynamic || self.ctx.obarray.is_special_id(sym) {
                    let idx = self.add_sym_const(sym);
                    self.emit_op(Op::VarBind(idx), -1);
                    special_binds += 1;
                } else {
                    let slot = u16::try_from(self.cur_depth - 1)
                        .map_err(|_| ItuRefusalReason::StackVerifyFailed)?;
                    self.lex_env.push((sym, slot));
                    stack_slots_pushed += 1;
                    // Update enclosing form's inside count so subsequent init
                    // expressions see already-bound `let*` locals in backtraces!
                    self.enclosing[enc_idx].binds_locals = true;
                    self.enclosing[enc_idx].locals_inside_count = self.lex_env.len() as u16;
                }
            }
        }

        let locals_inside = self.lex_env.len() as u16;
        if locals_inside > locals_before {
            self.enclosing[enc_idx].binds_locals = true;
            self.enclosing[enc_idx].locals_inside_count = locals_inside;
        }

        self.emit_progn_slice(body)?;

        if special_binds > 0 {
            self.emit_unbind(special_binds);
        }
        if stack_slots_pushed > 0 {
            self.emit_discard_keep_tos(stack_slots_pushed);
        }

        self.lex_env.truncate(saved_lex_len);
        self.enclosing.pop();
        Ok(())
    }

    fn emit_condition_case(
        &mut self,
        head_sym: SymId,
        tail: Value,
    ) -> Result<(), ItuRefusalReason> {
        let forms = Self::collect_list(tail);
        let var = forms[0];
        let body = forms[1];
        let handlers = &forms[2..];

        let var_sym = if var.is_nil() {
            None
        } else if let ValueKind::Symbol(sym) = var.kind() {
            Some(sym)
        } else {
            return Err(ItuRefusalReason::MalformedSpecialForm);
        };

        let locals_before = self.lex_env.len() as u16;
        let enc_idx = self.enclosing.len();
        self.bc.add_constant(tail);
        self.enclosing.push(ItuEnclosingForm {
            head: head_sym,
            raw_args_bits: tail.bits(),
            binds_locals: false,
            locals_before_count: locals_before,
            locals_inside_count: locals_before,
        });

        if handlers.is_empty() {
            self.emit_form(body)?;
            self.enclosing.pop();
            return Ok(());
        }

        let k = handlers.len();
        let base_depth = self.cur_depth;
        let mut patch_pcs = vec![0u32; k];

        // Push handlers outer-to-inner so clause 0 is innermost on `condition_stack`
        // and checked first by `dispatch_signal`, matching GNU clause precedence.
        for i in (0..k).rev() {
            let cond = handlers[i].cons_car();
            self.emit_const(cond);
            patch_pcs[i] = self.emit_op(Op::PushConditionCaseRaw(0), -1);
        }

        // Protected body form.
        self.emit_form(body)?;

        // Normal completion: pop all K handlers and jump to end.
        for _ in 0..k {
            self.emit_op(Op::PopHandler, 0);
        }
        let mut done_jumps = Vec::with_capacity(k);
        done_jumps.push(self.emit_op(Op::Goto(0), 0));

        // Emit each handler clause.
        for (i, &handler) in handlers.iter().enumerate() {
            let handler_pc = self.bc.current_offset();
            self.bc.patch_jump(patch_pcs[i], handler_pc);
            self.emit_source_depth(ItuSourceDepth::Restore {
                depth: self.source_depth,
            });
            // Signal delivery leaves the error `(SYM . DATA)` on top of `base_depth`.
            self.cur_depth = base_depth + 1;
            if self.cur_depth > self.max_depth {
                self.max_depth = self.cur_depth;
            }

            // Pop the remaining outer handlers `i+1..k` so signals inside this
            // handler are never caught by sibling clauses of the same condition-case.
            for _ in (i + 1)..k {
                self.emit_op(Op::PopHandler, 0);
            }

            let hforms = Self::collect_list(handler.cons_cdr());
            let saved_lex_len = self.lex_env.len();
            match var_sym {
                None => {
                    self.emit_op(Op::Pop, -1);
                    self.emit_progn_slice(&hforms)?;
                }
                Some(sym)
                    if self.mode == ItuBindingMode::Dynamic
                        || self.ctx.obarray.is_special_id(sym) =>
                {
                    let idx = self.add_sym_const(sym);
                    self.emit_op(Op::VarBind(idx), -1);
                    self.emit_progn_slice(&hforms)?;
                    self.emit_unbind(1);
                }
                Some(sym) => {
                    let slot = u16::try_from(self.cur_depth - 1)
                        .map_err(|_| ItuRefusalReason::StackVerifyFailed)?;
                    self.lex_env.push((sym, slot));
                    self.enclosing[enc_idx].binds_locals = true;
                    self.enclosing[enc_idx].locals_inside_count = self.lex_env.len() as u16;
                    self.emit_progn_slice(&hforms)?;
                    self.emit_discard_keep_tos(1);
                    self.lex_env.truncate(saved_lex_len);
                    self.enclosing[enc_idx].binds_locals = false;
                    self.enclosing[enc_idx].locals_inside_count = locals_before;
                }
            }

            if i + 1 < k {
                done_jumps.push(self.emit_op(Op::Goto(0), 0));
            }
        }

        let end_pc = self.bc.current_offset();
        for j in done_jumps {
            self.bc.patch_jump(j, end_pc);
        }
        self.cur_depth = base_depth + 1;
        self.enclosing.pop();
        Ok(())
    }
}

/// Compile an already-analyzed interpreted function into a sealed,
/// stack-verified hidden `ByteCodeFunction` plus its [`ItuFrameMap`].
pub(crate) fn compile_interpreted_function(
    ctx: &Context,
    arglist: Value,
    body: Value,
    mode: ItuBindingMode,
    plan: &EligibilityPlan,
    verify_strict: bool,
) -> Result<CompiledItu, ItuRefusalReason> {
    let params = &plan.params;
    let (bc_params, entry_depth, lexical) = match mode {
        ItuBindingMode::LexicalEmptyEnv => {
            let req = params.required.len();
            let nonrest = params.nonrest_count();
            let has_rest = params.rest.is_some();
            let raw = (req as i64) | (if has_rest { 128 } else { 0 }) | ((nonrest as i64) << 8);
            let entry = nonrest + usize::from(has_rest);
            (FunctionParams::Stack(ArgTemplate::from(raw)), entry, true)
        }
        ItuBindingMode::LexicalCaptured => {
            // A single required slot contains the interpreted lexical alist.
            let one_argument = 1 | (1 << 8);
            (
                FunctionParams::Stack(ArgTemplate::from(one_argument)),
                1,
                true,
            )
        }
        ItuBindingMode::Dynamic => {
            let fp = FunctionParams::try_from(arglist)
                .map_err(|_| ItuRefusalReason::MalformedArglist)?;
            (fp, 0, false)
        }
    };

    let mut bc = ByteCodeFunction::new(bc_params);
    bc.set_lexical(lexical);

    let mut emitter = Emitter::new(ctx, plan, mode, bc, entry_depth);
    let mut formal_lex_slots: SmallVec<[(SymId, u16); 4]> = SmallVec::new();

    if mode == ItuBindingMode::LexicalEmptyEnv {
        // GNU funcall_lambda adds every formal to a non-nil lexical environment.
        for (slot_idx, sym) in params.all_syms().enumerate() {
            let slot = u16::try_from(slot_idx).map_err(|_| ItuRefusalReason::StackVerifyFailed)?;
            emitter.lex_env.push((sym, slot));
            formal_lex_slots.push((sym, slot));
        }
    }

    // Resume requires an interpreter environment with all the live formals.
    // Captured calls already carry that environment in their hidden slot.
    let resumable = !plan.uses_unwind_protect
        && match mode {
            ItuBindingMode::LexicalEmptyEnv => entry_depth == 0,
            ItuBindingMode::LexicalCaptured => true,
            ItuBindingMode::Dynamic => false,
        };
    let statement_resumes = match emitter.emit_function_body(body, resumable) {
        Err(ItuRefusalReason::LiveSourceNeedsLexicalEnvironment)
            if mode == ItuBindingMode::LexicalEmptyEnv =>
        {
            return compile_interpreted_function(
                ctx,
                arglist,
                body,
                ItuBindingMode::LexicalCaptured,
                plan,
                verify_strict,
            );
        }
        result => result?,
    };

    emitter.emit_op(Op::Return, -1);

    // Reserve at least 1 stack slot (plus max_depth) so `verify_stack_effects`
    // and `Vm::run_frame` always have sufficient headroom.
    let max_stack = emitter.max_depth.max(entry_depth).max(1);
    let stack_depth =
        StackDepth::try_from(max_stack).map_err(|_| ItuRefusalReason::StackVerifyFailed)?;
    emitter.bc.set_max_stack(stack_depth);
    emitter.bc.seal_hand_assembled_ops();

    if !emitter.bc.stack_verified() {
        debug_assert!(
            !verify_strict,
            "ITU emitter produced bytecode that failed verify_stack_effects"
        );
        return Err(ItuRefusalReason::StackVerifyFailed);
    }

    let dynamic_formals = if mode == ItuBindingMode::Dynamic {
        params.all_syms().collect()
    } else {
        SmallVec::new()
    };
    let frame_map = Arc::new(ItuFrameMap::new(
        formal_lex_slots,
        emitter.sites,
        statement_resumes,
        emitter.source_depth_sites,
        emitter.source_constants,
        mode,
        dynamic_formals,
    ));
    if verify_strict {
        let ok = frame_map.verify_invariants(
            emitter.bc.executable_ops().len(),
            emitter.bc.max_stack().get(),
        );
        debug_assert!(ok, "ITU ItuFrameMap invariants failed");
        if !ok {
            return Err(ItuRefusalReason::StackVerifyFailed);
        }
    }

    // Touch `intern` import usage cleanly if needed.
    let _ = intern;

    Ok(CompiledItu {
        bc: emitter.bc,
        frame_map,
    })
}
