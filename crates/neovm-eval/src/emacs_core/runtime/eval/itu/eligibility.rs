//! Compile-time eligibility analysis and bounded loop pre-scan for ITU.
//!
//! Enforces the "Provably Identical" rule (`ITU-1-DESIGN-r1.md` §3.1): a
//! closure or raw cons-lambda is admitted to ITU compilation **only** when
//! every syntactic, semantic, macro, special-variable, and safety check passes.
//! Any refusal falls through transparently to the tree-walker (`apply_lambda`).

use super::super::Context;
use super::super::cconv_shape::SHAPE_NODE_CAP;
use neovm_value::intern::{SymId, intern, resolve_sym};
use neovm_value::tagged::header::SubrDispatchKind;
use neovm_value::tagged::value::ValueKind;
use neovm_value::value::Value;
use rustc_hash::FxHashSet;

/// Binding discipline of an interpreted function eligible for ITU.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum ItuBindingMode {
    /// Interpreted closure with empty lexical marker `env == (t)`.
    LexicalEmptyEnv,
    /// Interpreted closure that carries live lexical bindings.
    LexicalCaptured,
    /// Interpreted closure with `env == nil`, or raw `(lambda ...)` cons-lambda.
    Dynamic,
}

/// Why an interpreted function was refused ITU compilation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ItuRefusalReason {
    MalformedArglist,
    TooManyParams,
    DuplicateLexicalFormal,
    MalformedBody,
    BodyTooLargeOrCyclic,
    SymbolWithPos,
    EdebugOrDebugCall,
    InterpreterEnvOrEval,
    MacroOrCompilerMacro,
    SpecialFormShadowed,
    UnsupportedSpecialForm,
    DefvarInLexicalBody,
    InnerLexicalClosure,
    CapturedEnvironmentScope,
    LiveSourceNeedsLexicalEnvironment,
    LexicalUnwindProtectCapturesLocal,
    NonSymbolHead,
    MalformedSpecialForm,
    CompilerOverridesActive,
    UnsupportedConditionCaseSuccess,
    StackVerifyFailed,
}

/// Validated formal parameters of an interpreted function.
#[derive(Clone, Debug)]
pub(crate) struct ParsedParams {
    pub(crate) required: Vec<SymId>,
    pub(crate) optional: Vec<SymId>,
    pub(crate) rest: Option<SymId>,
}

impl ParsedParams {
    #[inline]
    pub(crate) fn min_args(&self) -> usize {
        self.required.len()
    }

    #[inline]
    pub(crate) fn nonrest_count(&self) -> usize {
        self.required.len() + self.optional.len()
    }

    #[inline]
    pub(crate) fn max_args(&self) -> Option<usize> {
        if self.rest.is_some() {
            None
        } else {
            Some(self.nonrest_count())
        }
    }

    /// All formal parameter `SymId`s in stack-slot order (`required`, `optional`, `rest`).
    pub(crate) fn all_syms(&self) -> impl Iterator<Item = SymId> + '_ {
        self.required
            .iter()
            .copied()
            .chain(self.optional.iter().copied())
            .chain(self.rest.into_iter())
    }
}

/// Result of a passing eligibility analysis.
#[derive(Clone, Debug)]
pub(crate) struct EligibilityPlan {
    pub(crate) params: ParsedParams,
    /// Every code-structure cons cell visited across `arglist` and `body`
    /// (excluding quoted payload interiors, which are preserved by identity in
    /// the constant pool), registered in `WorldItuWriteState`'s exact watch map.
    pub(crate) source_conses: Vec<Value>,
    /// Forms whose evaluation can edit the source graph or invoke Lisp. An
    /// enclosing source special form must keep its own traversal live too.
    pub(crate) live_source_forms: FxHashSet<usize>,
    /// True if the body contains at least one `unwind-protect` with cleanup forms.
    pub(crate) uses_unwind_protect: bool,
    /// True if any body form is lowered to an inlined primitive opcode (which
    /// relies on unmodified global subr definitions, guarded by `function_epoch`).
    pub(crate) uses_inlined_primitives: bool,
}

/// Bounded pre-scan budget for hybrid tier-up (`NEOVM_ITU_TRIGGER=hybrid`):
/// walk at most 512 cons nodes looking for a `while` loop head.
pub(crate) const HYBRID_LOOP_SCAN_CAP: usize = 512;

/// Bounded O(<=512) pre-scan: does `body` contain a `while` loop head?
///
/// Ignores quoted data `(quote ...)` and `(function ...)`, handles cycles safely
/// via a bounded node budget (never loops infinitely on cyclic cons lists).
pub(crate) fn body_contains_loop_bounded(body: Value, max_nodes: usize) -> bool {
    let while_sym = intern("while");
    let quote_sym = intern("quote");
    let function_sym = intern("function");
    let mut stack = Vec::with_capacity(32);
    stack.push(body);
    let mut visited = 0usize;
    while let Some(mut cur) = stack.pop() {
        while cur.is_cons() {
            visited += 1;
            if visited > max_nodes {
                return false;
            }
            let head = cur.cons_car();
            let tail = cur.cons_cdr();
            if head.is_cons() {
                let inner_head = head.cons_car();
                if let ValueKind::Symbol(sym) = inner_head.kind() {
                    if sym == while_sym {
                        return true;
                    }
                    if sym != quote_sym && sym != function_sym {
                        stack.push(head.cons_cdr());
                    }
                } else {
                    stack.push(head);
                }
            }
            cur = tail;
        }
    }
    false
}

/// Check whether `env` is the exact empty lexical marker `(t)` produced by
/// `cconv-make-interpreted-closure` / `make-interpreted-closure`.
#[inline]
pub(crate) fn is_empty_lexical_env(env: Value) -> bool {
    env.is_cons() && env.cons_car().is_t() && env.cons_cdr().is_nil()
}

/// Is `sym` a symbol that cannot be bound or `setq`'d (nil, t, keyword, constant)?
pub(crate) fn is_bindable_symbol(ctx: &Context, sym: SymId) -> bool {
    let name = resolve_sym(sym);
    if name == "nil" || name == "t" || name.starts_with(':') {
        return false;
    }
    if ctx.obarray.is_constant_id(sym) {
        return false;
    }
    true
}

/// Parse and validate `arglist`, recording its cons cells into `source_conses`.
pub(crate) fn parse_params(
    ctx: &Context,
    arglist: Value,
    mode: ItuBindingMode,
    source_conses: &mut Vec<Value>,
    visited: &mut FxHashSet<usize>,
) -> Result<ParsedParams, ItuRefusalReason> {
    let optional_sym = intern("&optional");
    let rest_sym = intern("&rest");
    let env_sym = intern("internal-interpreter-environment");

    let mut required = Vec::new();
    let mut optional = Vec::new();
    let mut rest: Option<SymId> = None;
    let mut state = 0u8; // 0 = required, 1 = optional, 2 = expect rest var, 3 = done after rest
    let mut seen_lex = FxHashSet::default();

    let mut cur = arglist;
    while cur.is_cons() {
        let bits = cur.bits();
        if !visited.insert(bits) || visited.len() > SHAPE_NODE_CAP {
            return Err(ItuRefusalReason::BodyTooLargeOrCyclic);
        }
        source_conses.push(cur);
        let item = cur.cons_car();
        if item.is_symbol_with_pos() {
            return Err(ItuRefusalReason::SymbolWithPos);
        }
        let ValueKind::Symbol(sym) = item.kind() else {
            return Err(ItuRefusalReason::MalformedArglist);
        };
        if sym == env_sym {
            return Err(ItuRefusalReason::InterpreterEnvOrEval);
        }
        if sym == optional_sym {
            if state != 0 {
                return Err(ItuRefusalReason::MalformedArglist);
            }
            state = 1;
        } else if sym == rest_sym {
            if state >= 2 {
                return Err(ItuRefusalReason::MalformedArglist);
            }
            state = 2;
        } else {
            if !is_bindable_symbol(ctx, sym) {
                return Err(ItuRefusalReason::MalformedArglist);
            }
            if mode == ItuBindingMode::LexicalEmptyEnv && !seen_lex.insert(sym) {
                return Err(ItuRefusalReason::DuplicateLexicalFormal);
            }
            match state {
                0 => required.push(sym),
                1 => optional.push(sym),
                2 => {
                    rest = Some(sym);
                    state = 3;
                }
                _ => return Err(ItuRefusalReason::MalformedArglist),
            }
        }
        cur = cur.cons_cdr();
    }
    if !cur.is_nil() {
        return Err(ItuRefusalReason::MalformedArglist);
    }
    if state == 2 {
        // Trailing `&rest` without a variable name.
        return Err(ItuRefusalReason::MalformedArglist);
    }
    // GNU ArgTemplate packs `required` in 7 bits (<= 127) and `nonrest` in upper bits.
    if required.len() > 127 || required.len() + optional.len() > 127 {
        return Err(ItuRefusalReason::TooManyParams);
    }
    Ok(ParsedParams {
        required,
        optional,
        rest,
    })
}

/// Supported special forms in ITU-2.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ItuSpecialForm {
    Progn,
    Prog1,
    Prog2,
    If,
    Cond,
    And,
    Or,
    Let,
    LetStar,
    Setq,
    While,
    Quote,
    Function,
    Catch,
    UnwindProtect,
    ConditionCase,
    SaveExcursion,
    SaveCurrentBuffer,
    SaveRestriction,
}

impl ItuSpecialForm {
    pub(crate) fn from_sym(sym: SymId) -> Option<Self> {
        match resolve_sym(sym) {
            "progn" => Some(Self::Progn),
            "prog1" => Some(Self::Prog1),
            "prog2" => Some(Self::Prog2),
            "if" => Some(Self::If),
            "cond" => Some(Self::Cond),
            "and" => Some(Self::And),
            "or" => Some(Self::Or),
            "let" => Some(Self::Let),
            "let*" => Some(Self::LetStar),
            "setq" => Some(Self::Setq),
            "while" => Some(Self::While),
            "quote" => Some(Self::Quote),
            "function" => Some(Self::Function),
            "catch" => Some(Self::Catch),
            "unwind-protect" => Some(Self::UnwindProtect),
            "condition-case" => Some(Self::ConditionCase),
            "save-excursion" => Some(Self::SaveExcursion),
            "save-current-buffer" => Some(Self::SaveCurrentBuffer),
            "save-restriction" => Some(Self::SaveRestriction),
            _ => None,
        }
    }
}

/// Verify that a special-form symbol still resolves directly to its built-in
/// special form in `ctx.obarray` (not shadowed/advised/redefined).
fn is_unshadowed_special_form(ctx: &Context, sym: SymId) -> bool {
    let Some(func) = ctx.obarray.symbol_function_id(sym) else {
        return false;
    };
    if func.is_nil() {
        return false;
    }
    if let Some(subr_id) = func.as_subr_id() {
        if subr_id != sym {
            return false;
        }
        return ctx.subr_dispatch_kind_or_builtin(subr_id) == SubrDispatchKind::SpecialForm;
    }
    false
}

/// Check whether a symbol's function cell is a macro, autoload, special form,
/// or carries a compiler macro / edebug property.
fn classify_call_head(ctx: &Context, sym: SymId) -> Result<CallHeadClass, ItuRefusalReason> {
    let name = resolve_sym(sym);
    if matches!(
        name,
        "edebug-enter" | "edebug-before" | "edebug-after" | "debug"
    ) {
        return Err(ItuRefusalReason::EdebugOrDebugCall);
    }
    if matches!(name, "eval" | "called-interactively-p") {
        return Err(ItuRefusalReason::InterpreterEnvOrEval);
    }
    // `(lambda ...)` is a self-quoting macro in `subr.el` (and handled
    // specially by `eval_sub` in bare contexts without `subr.el`). Never treat
    // it as a plain function call.
    if name == "lambda" {
        return Err(ItuRefusalReason::MacroOrCompilerMacro);
    }
    // Check `edebug-form-spec` / `edebug`? Note: many normal macros have
    // `edebug-form-spec`; we only refuse active instrumentation (`edebug-enter`
    // etc. above, plus runtime `edebug-entered`). Check `compiler-macro`:
    let cm_sym = intern("compiler-macro");
    if ctx
        .obarray
        .get_property_id(sym, cm_sym)
        .is_some_and(|v| !v.is_nil())
    {
        return Err(ItuRefusalReason::MacroOrCompilerMacro);
    }
    // Check `defvar` specifically in lexical bodies (`eval.c:2775-2780`).
    if name == "defvar" {
        return Ok(CallHeadClass::Defvar);
    }

    // Check supported special forms first, verifying they haven't been shadowed.
    if let Some(sf) = ItuSpecialForm::from_sym(sym) {
        if is_unshadowed_special_form(ctx, sym) {
            return Ok(CallHeadClass::SpecialForm(sf));
        }
        return Err(ItuRefusalReason::SpecialFormShadowed);
    }

    // Follow symbol function indirections (bounded) to check for macros,
    // autoloads, or unsupported special forms.
    let mut cur_sym = sym;
    let mut hops = 0usize;
    while hops < 16 {
        hops += 1;
        let Some(fval) = ctx.obarray.symbol_function_id(cur_sym) else {
            // Void function: refuse so the tree-walker signals `void-function`
            // BEFORE evaluating call arguments (GNU `eval.c:2716-2726`).
            return Err(ItuRefusalReason::MacroOrCompilerMacro);
        };
        if fval.is_nil() {
            return Err(ItuRefusalReason::MacroOrCompilerMacro);
        }
        if let ValueKind::Symbol(next) = fval.kind() {
            // Check compiler-macro on alias target too.
            if ctx
                .obarray
                .get_property_id(next, cm_sym)
                .is_some_and(|v| !v.is_nil())
            {
                return Err(ItuRefusalReason::MacroOrCompilerMacro);
            }
            cur_sym = next;
            continue;
        }
        if fval.is_macro() {
            return Err(ItuRefusalReason::MacroOrCompilerMacro);
        }
        if fval.is_cons() {
            let car = fval.cons_car();
            if let ValueKind::Symbol(head_id) = car.kind() {
                let head_name = resolve_sym(head_id);
                if head_name == "macro" || head_name == "autoload" {
                    return Err(ItuRefusalReason::MacroOrCompilerMacro);
                }
            }
            return Ok(CallHeadClass::PlainCall);
        }
        if let Some(subr_id) = fval.as_subr_id() {
            if ctx.subr_dispatch_kind_or_builtin(subr_id) == SubrDispatchKind::SpecialForm {
                return Err(ItuRefusalReason::UnsupportedSpecialForm);
            }
            return Ok(CallHeadClass::PlainCall);
        }
        return Ok(CallHeadClass::PlainCall);
    }
    // Cyclic function alias chain -> let tree-walker signal cyclic-function-indirection.
    Err(ItuRefusalReason::MacroOrCompilerMacro)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CallHeadClass {
    SpecialForm(ItuSpecialForm),
    Defvar,
    PlainCall,
}

/// Check if `sym` is a built-in primitive eligible for inline opcode lowering
/// at `nargs` (and still points directly to its unmodified built-in subr).
pub(crate) fn is_unshadowed_builtin_subr(ctx: &Context, sym: SymId) -> bool {
    let Some(fval) = ctx.obarray.symbol_function_id(sym) else {
        return false;
    };
    fval.as_subr_id() == Some(sym)
}

struct Analyzer<'a> {
    ctx: &'a Context,
    mode: ItuBindingMode,
    visited: FxHashSet<usize>,
    source_conses: Vec<Value>,
    lex_locals: Vec<SymId>,
    live_source_forms: FxHashSet<usize>,
    live_source_effects: usize,
    env_sym: SymId,
    lambda_sym: SymId,
    success_kw: SymId,
    uses_unwind_protect: bool,
    uses_inlined_primitives: bool,
}

impl<'a> Analyzer<'a> {
    fn touch_cons(&mut self, val: Value) -> Result<(), ItuRefusalReason> {
        let bits = val.bits();
        if !self.visited.insert(bits) || self.visited.len() > SHAPE_NODE_CAP {
            return Err(ItuRefusalReason::BodyTooLargeOrCyclic);
        }
        self.source_conses.push(val);
        Ok(())
    }

    /// Scan quoted datum payload for `SymbolWithPos` / oversized structures
    /// WITHOUT registering payload interior cons cells as code watches: the
    /// hidden bytecode constant pool retains the exact `Value` pointer, so
    /// mutating quoted payload cells preserves both literal identity and the
    /// compiled entry (matching GNU Emacs).
    fn scan_quoted_datum(&self, val: Value) -> Result<(), ItuRefusalReason> {
        let mut seen = FxHashSet::default();
        let mut stack = vec![val];
        while let Some(cur) = stack.pop() {
            if cur.is_symbol_with_pos() {
                return Err(ItuRefusalReason::SymbolWithPos);
            }
            if cur.is_cons() {
                if !seen.insert(cur.bits()) {
                    continue;
                }
                if seen.len() > SHAPE_NODE_CAP {
                    return Err(ItuRefusalReason::BodyTooLargeOrCyclic);
                }
                stack.push(cur.cons_cdr());
                stack.push(cur.cons_car());
            }
        }
        Ok(())
    }

    /// Scan runtime-evaluated code data (such as `unwind-protect` cleanup forms)
    /// for cycles/size/`SymbolWithPos` AND record every cons cell as a watched
    /// code cell so mutating cleanup forms invalidates the compiled entry.
    fn scan_watched_code_datum(&mut self, val: Value) -> Result<(), ItuRefusalReason> {
        if val.is_symbol_with_pos() {
            return Err(ItuRefusalReason::SymbolWithPos);
        }
        if val.is_cons() {
            self.touch_cons(val)?;
            self.scan_watched_code_datum(val.cons_car())?;
            self.scan_watched_code_datum(val.cons_cdr())?;
        }
        Ok(())
    }

    /// Collect list elements of a proper list, touching every spine cons.
    fn collect_proper_list(&mut self, mut list: Value) -> Result<Vec<Value>, ItuRefusalReason> {
        let mut out = Vec::new();
        while list.is_cons() {
            self.touch_cons(list)?;
            out.push(list.cons_car());
            list = list.cons_cdr();
        }
        if !list.is_nil() {
            return Err(ItuRefusalReason::MalformedBody);
        }
        Ok(out)
    }

    fn check_form_list(&mut self, list: Value) -> Result<(), ItuRefusalReason> {
        let forms = self.collect_proper_list(list)?;
        for form in forms {
            self.check_form(form)?;
        }
        Ok(())
    }

    fn check_form(&mut self, form: Value) -> Result<(), ItuRefusalReason> {
        if form.is_symbol_with_pos() {
            return Err(ItuRefusalReason::SymbolWithPos);
        }
        match form.kind() {
            ValueKind::Symbol(sym) => {
                if sym == self.env_sym {
                    return Err(ItuRefusalReason::InterpreterEnvOrEval);
                }
                Ok(())
            }
            ValueKind::Cons => self.check_cons_form(form),
            _ => Ok(()),
        }
    }

    fn check_cons_form(&mut self, form: Value) -> Result<(), ItuRefusalReason> {
        self.touch_cons(form)?;
        let head = form.cons_car();
        let tail = form.cons_cdr();
        if head.is_symbol_with_pos() {
            return Err(ItuRefusalReason::SymbolWithPos);
        }
        let ValueKind::Symbol(head_sym) = head.kind() else {
            return Err(ItuRefusalReason::NonSymbolHead);
        };
        let before = self.live_source_effects;
        match classify_call_head(self.ctx, head_sym)? {
            CallHeadClass::Defvar => {
                if self.mode == ItuBindingMode::LexicalEmptyEnv {
                    return Err(ItuRefusalReason::DefvarInLexicalBody);
                }
                Err(ItuRefusalReason::UnsupportedSpecialForm)
            }
            CallHeadClass::SpecialForm(sf) => {
                if matches!(
                    sf,
                    ItuSpecialForm::ConditionCase | ItuSpecialForm::UnwindProtect
                ) {
                    // Error delivery and unwind handlers can run Lisp after
                    // a fault, while the source still owns later forms.
                    self.live_source_effects += 1;
                }
                self.check_special_form(sf, tail)
            }
            CallHeadClass::PlainCall => {
                let args = self.collect_proper_list(tail)?;
                let inline = super::emit::inlined_op_for(self.ctx, head_sym, args.len());
                if let Some(inline) = &inline {
                    self.uses_inlined_primitives = true;
                    if inline.changes_source() {
                        self.live_source_effects += 1;
                    }
                }
                if inline.is_none() || args.iter().any(|arg| arg.is_cons()) {
                    self.live_source_effects += 1;
                }
                for arg in args {
                    self.check_form(arg)?;
                }
                Ok(())
            }
        }?;
        if self.live_source_effects != before {
            self.live_source_forms.insert(form.bits());
        }
        Ok(())
    }

    fn check_special_form(
        &mut self,
        sf: ItuSpecialForm,
        tail: Value,
    ) -> Result<(), ItuRefusalReason> {
        if self.mode == ItuBindingMode::LexicalCaptured
            && matches!(
                sf,
                ItuSpecialForm::Let
                    | ItuSpecialForm::LetStar
                    | ItuSpecialForm::ConditionCase
                    | ItuSpecialForm::UnwindProtect
            )
        {
            // These forms need to extend the environment carried by the VM
            // or run cleanup code in the correct lexical scope.
            return Err(ItuRefusalReason::CapturedEnvironmentScope);
        }
        match sf {
            ItuSpecialForm::Progn
            | ItuSpecialForm::And
            | ItuSpecialForm::Or
            | ItuSpecialForm::SaveExcursion
            | ItuSpecialForm::SaveCurrentBuffer
            | ItuSpecialForm::SaveRestriction => self.check_form_list(tail),

            ItuSpecialForm::Prog1 => {
                let args = self.collect_proper_list(tail)?;
                if args.is_empty() {
                    return Err(ItuRefusalReason::MalformedSpecialForm);
                }
                for arg in args {
                    self.check_form(arg)?;
                }
                Ok(())
            }

            ItuSpecialForm::Prog2 => {
                let args = self.collect_proper_list(tail)?;
                if args.len() < 2 {
                    return Err(ItuRefusalReason::MalformedSpecialForm);
                }
                for arg in args {
                    self.check_form(arg)?;
                }
                Ok(())
            }

            ItuSpecialForm::If => {
                let args = self.collect_proper_list(tail)?;
                if args.len() < 2 {
                    return Err(ItuRefusalReason::MalformedSpecialForm);
                }
                for arg in args {
                    self.check_form(arg)?;
                }
                Ok(())
            }

            ItuSpecialForm::While => {
                let args = self.collect_proper_list(tail)?;
                if args.is_empty() {
                    return Err(ItuRefusalReason::MalformedSpecialForm);
                }
                for arg in args {
                    self.check_form(arg)?;
                }
                Ok(())
            }

            ItuSpecialForm::Cond => {
                let clauses = self.collect_proper_list(tail)?;
                for clause in clauses {
                    if !clause.is_cons() {
                        return Err(ItuRefusalReason::MalformedSpecialForm);
                    }
                    let forms = self.collect_proper_list(clause)?;
                    for f in forms {
                        self.check_form(f)?;
                    }
                }
                Ok(())
            }

            ItuSpecialForm::Quote => {
                let args = self.collect_proper_list(tail)?;
                if args.len() != 1 {
                    return Err(ItuRefusalReason::MalformedSpecialForm);
                }
                self.scan_quoted_datum(args[0])
            }

            ItuSpecialForm::Function => {
                let args = self.collect_proper_list(tail)?;
                if args.len() != 1 {
                    return Err(ItuRefusalReason::MalformedSpecialForm);
                }
                let target = args[0];
                if target.is_symbol_with_pos() {
                    return Err(ItuRefusalReason::SymbolWithPos);
                }
                match target.kind() {
                    ValueKind::Symbol(_) => Ok(()),
                    ValueKind::Cons if target.cons_car() == Value::from_sym_id(self.lambda_sym) => {
                        if self.mode == ItuBindingMode::LexicalEmptyEnv {
                            // Stack-only lexical bindings need shared cells
                            // before a nested closure can capture them.
                            return Err(ItuRefusalReason::InnerLexicalClosure);
                        }
                        // GNU Ffunction evaluates :documentation and may
                        // call the lexical closure construction hook.
                        self.live_source_effects += 1;
                        self.scan_quoted_datum(target)
                    }
                    _ => Err(ItuRefusalReason::MalformedSpecialForm),
                }
            }

            ItuSpecialForm::Setq => {
                let args = self.collect_proper_list(tail)?;
                if !args.len().is_multiple_of(2) {
                    return Err(ItuRefusalReason::MalformedSpecialForm);
                }
                for pair in args.chunks_exact(2) {
                    let var = pair[0];
                    if var.is_symbol_with_pos() {
                        return Err(ItuRefusalReason::SymbolWithPos);
                    }
                    let ValueKind::Symbol(sym) = var.kind() else {
                        return Err(ItuRefusalReason::MalformedSpecialForm);
                    };
                    if sym == self.env_sym {
                        return Err(ItuRefusalReason::InterpreterEnvOrEval);
                    }
                    if !is_bindable_symbol(self.ctx, sym) {
                        return Err(ItuRefusalReason::MalformedSpecialForm);
                    }
                    self.check_form(pair[1])?;
                    if !self.lex_locals.contains(&sym) || self.ctx.obarray.is_special_id(sym) {
                        // Dynamic writes can run variable watchers. Captured
                        // binding cells can also be shared with source.
                        self.live_source_effects += 1;
                    }
                }
                Ok(())
            }

            ItuSpecialForm::Let => self.check_let(tail, false),
            ItuSpecialForm::LetStar => self.check_let(tail, true),

            ItuSpecialForm::Catch => {
                let args = self.collect_proper_list(tail)?;
                if args.is_empty() {
                    return Err(ItuRefusalReason::MalformedSpecialForm);
                }
                for arg in args {
                    self.check_form(arg)?;
                }
                Ok(())
            }

            ItuSpecialForm::UnwindProtect => {
                let args = self.collect_proper_list(tail)?;
                if args.is_empty() {
                    return Err(ItuRefusalReason::MalformedSpecialForm);
                }
                self.check_form(args[0])?;
                if args.len() > 1 {
                    self.uses_unwind_protect = true;
                    // In lexical mode, `Op::UnwindProtectPop` evaluates raw cleanup
                    // forms with `lexenv = (t)` rather than stack-allocated locals.
                    // Refuse if any cleanup form mentions a currently-in-scope
                    // lexical local variable (ITU-4 will support boxed captures).
                    for &cleanup in &args[1..] {
                        if self.mode == ItuBindingMode::LexicalEmptyEnv
                            && self.form_mentions_any_local(cleanup)?
                        {
                            return Err(ItuRefusalReason::LexicalUnwindProtectCapturesLocal);
                        }
                        self.scan_watched_code_datum(cleanup)?;
                    }
                }
                Ok(())
            }

            ItuSpecialForm::ConditionCase => {
                let args = self.collect_proper_list(tail)?;
                if args.len() < 2 {
                    return Err(ItuRefusalReason::MalformedSpecialForm);
                }
                let var = args[0];
                if var.is_symbol_with_pos() {
                    return Err(ItuRefusalReason::SymbolWithPos);
                }
                let var_sym = if var.is_nil() {
                    None
                } else if let ValueKind::Symbol(sym) = var.kind() {
                    if sym == self.env_sym {
                        return Err(ItuRefusalReason::InterpreterEnvOrEval);
                    }
                    if !is_bindable_symbol(self.ctx, sym) {
                        return Err(ItuRefusalReason::MalformedSpecialForm);
                    }
                    Some(sym)
                } else {
                    return Err(ItuRefusalReason::MalformedSpecialForm);
                };

                self.check_form(args[1])?;

                for &handler in &args[2..] {
                    if !handler.is_cons() {
                        return Err(ItuRefusalReason::MalformedSpecialForm);
                    }
                    let parts = self.collect_proper_list(handler)?;
                    if parts.is_empty() {
                        return Err(ItuRefusalReason::MalformedSpecialForm);
                    }
                    let cond = parts[0];
                    if cond.is_symbol_with_pos() {
                        return Err(ItuRefusalReason::SymbolWithPos);
                    }
                    if cond == Value::from_sym_id(self.success_kw) {
                        return Err(ItuRefusalReason::UnsupportedConditionCaseSuccess);
                    }
                    match cond.kind() {
                        ValueKind::Symbol(_) | ValueKind::T | ValueKind::Nil => {}
                        ValueKind::Cons => {
                            let cond_syms = self.collect_proper_list(cond)?;
                            for cs in cond_syms {
                                if cs.is_symbol_with_pos() {
                                    return Err(ItuRefusalReason::SymbolWithPos);
                                }
                                if !matches!(
                                    cs.kind(),
                                    ValueKind::Symbol(_) | ValueKind::T | ValueKind::Nil
                                ) {
                                    return Err(ItuRefusalReason::MalformedSpecialForm);
                                }
                            }
                        }
                        _ => return Err(ItuRefusalReason::MalformedSpecialForm),
                    }

                    let saved_len = self.lex_locals.len();
                    if let Some(vs) = var_sym
                        && self.mode == ItuBindingMode::LexicalEmptyEnv
                        && !self.ctx.obarray.is_special_id(vs)
                    {
                        self.lex_locals.push(vs);
                    }
                    for &hform in &parts[1..] {
                        self.check_form(hform)?;
                    }
                    self.lex_locals.truncate(saved_len);
                }
                Ok(())
            }
        }
    }

    fn check_let(&mut self, tail: Value, is_star: bool) -> Result<(), ItuRefusalReason> {
        let args = self.collect_proper_list(tail)?;
        if args.is_empty() {
            return Err(ItuRefusalReason::MalformedSpecialForm);
        }
        let bindings = self.collect_proper_list(args[0])?;
        let saved_len = self.lex_locals.len();
        let mut deferred_lex = Vec::new();
        for binding in bindings {
            if binding.is_symbol_with_pos() {
                return Err(ItuRefusalReason::SymbolWithPos);
            }
            let (sym, init) = match binding.kind() {
                ValueKind::Symbol(sym) => (sym, None),
                ValueKind::Cons => {
                    let parts = self.collect_proper_list(binding)?;
                    if parts.is_empty() || parts.len() > 2 {
                        return Err(ItuRefusalReason::MalformedSpecialForm);
                    }
                    if parts[0].is_symbol_with_pos() {
                        return Err(ItuRefusalReason::SymbolWithPos);
                    }
                    let ValueKind::Symbol(sym) = parts[0].kind() else {
                        return Err(ItuRefusalReason::MalformedSpecialForm);
                    };
                    (sym, parts.get(1).copied())
                }
                _ => return Err(ItuRefusalReason::MalformedSpecialForm),
            };
            if sym == self.env_sym {
                return Err(ItuRefusalReason::InterpreterEnvOrEval);
            }
            if !is_bindable_symbol(self.ctx, sym) {
                return Err(ItuRefusalReason::MalformedSpecialForm);
            }
            if let Some(init_form) = init {
                self.check_form(init_form)?;
            }
            if self.mode == ItuBindingMode::LexicalEmptyEnv && !self.ctx.obarray.is_special_id(sym)
            {
                if is_star {
                    self.lex_locals.push(sym);
                } else {
                    deferred_lex.push(sym);
                }
            } else {
                // specbind and unbinding both run variable watchers.
                self.live_source_effects += 1;
            }
        }
        if !is_star {
            self.lex_locals.extend(deferred_lex);
        }
        for &body_form in &args[1..] {
            self.check_form(body_form)?;
        }
        self.lex_locals.truncate(saved_len);
        Ok(())
    }

    /// Conservative check: does `form` mention any symbol currently in
    /// `self.lex_locals` (or `internal-interpreter-environment`)?
    fn form_mentions_any_local(&self, form: Value) -> Result<bool, ItuRefusalReason> {
        let mut stack = vec![form];
        let mut seen = FxHashSet::default();
        while let Some(v) = stack.pop() {
            if v.is_symbol_with_pos() {
                return Err(ItuRefusalReason::SymbolWithPos);
            }
            match v.kind() {
                ValueKind::Symbol(sym) => {
                    if sym == self.env_sym {
                        return Err(ItuRefusalReason::InterpreterEnvOrEval);
                    }
                    if self.lex_locals.contains(&sym) {
                        return Ok(true);
                    }
                }
                ValueKind::Cons => {
                    if !seen.insert(v.bits()) || seen.len() > SHAPE_NODE_CAP {
                        return Err(ItuRefusalReason::BodyTooLargeOrCyclic);
                    }
                    stack.push(v.cons_cdr());
                    stack.push(v.cons_car());
                }
                _ => {}
            }
        }
        Ok(false)
    }
}

/// Analyze `(arglist, body)` in `mode` against the live `Context`.
pub(crate) fn analyze_function(
    ctx: &Context,
    arglist: Value,
    body: Value,
    mode: ItuBindingMode,
) -> Result<EligibilityPlan, ItuRefusalReason> {
    if ctx.compiler_function_overrides_active() {
        return Err(ItuRefusalReason::CompilerOverridesActive);
    }
    if ctx.symbols_with_pos_enabled {
        return Err(ItuRefusalReason::SymbolWithPos);
    }

    let mut visited = FxHashSet::default();
    let mut source_conses = Vec::new();
    let params = parse_params(ctx, arglist, mode, &mut source_conses, &mut visited)?;

    let lex_locals = if mode == ItuBindingMode::LexicalEmptyEnv {
        params.all_syms().collect()
    } else {
        Vec::new()
    };

    let mut analyzer = Analyzer {
        ctx,
        mode,
        visited,
        source_conses,
        lex_locals,
        live_source_forms: FxHashSet::default(),
        live_source_effects: 0,
        env_sym: intern("internal-interpreter-environment"),
        lambda_sym: intern("lambda"),
        success_kw: intern(":success"),
        uses_unwind_protect: false,
        uses_inlined_primitives: false,
    };

    analyzer.check_form_list(body)?;

    Ok(EligibilityPlan {
        params,
        source_conses: analyzer.source_conses,
        live_source_forms: analyzer.live_source_forms,
        uses_unwind_protect: analyzer.uses_unwind_protect,
        uses_inlined_primitives: analyzer.uses_inlined_primitives,
    })
}
