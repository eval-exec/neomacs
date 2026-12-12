//! Special forms: the evaluator's handling of quote, if, cond, let, while, condition-case, catch, unwind-protect and the rest of GNU eval.c's DEFUN special forms.
//!
//! Moved out of `eval/mod.rs` unchanged; a child module of `eval` so it keeps
//! the same view of `Context` and the parent's private items (`use super::*`).

use super::*;

/// Temporary root visibility owned by one mutator during a special form.
///
/// The mutable Context borrow is confined to this scope. Drop applies the same
/// enclosing-sequence retention as the normal return path; it only compacts
/// existing arena entries and does not allocate, run Lisp, or perform I/O.
#[must_use = "dropping the guard restores temporary roots to the enclosing sequence"]
pub(super) struct EvalTempRootsToSequenceGuard<'a> {
    context: &'a mut Context,
    scope: EvalTempRootScopeState,
    _mutator: std::marker::PhantomData<*const ()>,
}

static_assertions::assert_not_impl_any!(EvalTempRootsToSequenceGuard<'static>: Send, Sync);

impl std::fmt::Debug for EvalTempRootsToSequenceGuard<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("EvalTempRootsToSequenceGuard")
            .field("scope", &self.scope)
            .finish()
    }
}

impl<'a> EvalTempRootsToSequenceGuard<'a> {
    #[inline]
    #[doc(hidden)]
    pub fn enter(context: &'a mut Context) -> Self {
        let scope = context.save_eval_temp_roots();
        Self {
            context,
            scope,
            _mutator: std::marker::PhantomData,
        }
    }

    #[inline]
    #[doc(hidden)]
    pub fn context(&mut self) -> &mut Context {
        self.context
    }
}

impl Drop for EvalTempRootsToSequenceGuard<'_> {
    #[inline]
    fn drop(&mut self) {
        // Restoring arena visibility clamps ranges to their current length;
        // Values are Copy and their removal does not execute destructors.
        self.context.restore_eval_temp_roots_to_sequence(self.scope);
    }
}

/// Owns a BC-stack suffix for source carriers across child evaluation.
///
/// Successful atom lookup cannot collect, run Lisp, or park the owner, so it
/// needs no publication. Before the first cons child or atom-error delivery,
/// publish each carrier in a fixed slot; later children update those slots.
/// A child appends above this suffix and retires its own BC frame before
/// returning. Unlike sequence-retained temporaries, these slots therefore
/// always retire together, including for direct public special-form calls.
#[must_use = "source carriers stay rooted until their evaluation returns"]
pub(super) struct EvalCarrierRoots<'a, const N: usize> {
    context: &'a mut Context,
    base: usize,
    published: bool,
    _mutator: std::marker::PhantomData<*const ()>,
}

static_assertions::assert_not_impl_any!(EvalCarrierRoots<'static, 1>: Send, Sync);

impl<'a, const N: usize> EvalCarrierRoots<'a, N> {
    #[inline]
    pub(super) fn enter(context: &'a mut Context) -> Self {
        let base = context.bc_buf.len();
        Self {
            context,
            base,
            published: false,
            _mutator: std::marker::PhantomData,
        }
    }

    #[inline]
    fn publish(&mut self, values: [Value; N]) {
        if self.published {
            for (index, value) in values.into_iter().enumerate() {
                self.context.bc_buf[self.base + index] = value;
            }
        } else {
            debug_assert_eq!(self.context.bc_buf.len(), self.base);
            for value in values {
                self.context.bc_buf.push(value);
            }
            self.published = true;
        }
    }

    #[inline(always)]
    fn eval_child(&mut self, form: Value, carriers: [Value; N]) -> EvalResult {
        crate::emacs_core::subr::leaf::debug_assert_no_leaf_active!("eval");
        match self.context.try_eval_atom_undispatched(form) {
            Some(Ok(value)) => Ok(value),
            Some(Err(flow)) => {
                // Signal hooks and debugger entry may run Lisp and collect.
                self.publish(carriers);
                self.context.dispatch_signal_flow_cold(flow)
            }
            None => {
                self.publish(carriers);
                self.context.eval_cons_dispatch(form)
            }
        }
    }

    #[inline]
    pub(super) fn context(&mut self) -> &mut Context {
        self.context
    }
}

impl<const N: usize> Drop for EvalCarrierRoots<'_, N> {
    #[inline]
    fn drop(&mut self) {
        if self.published {
            // Values are Copy; retirement cannot run Lisp or collect. A
            // contained panic may already have shortened the stack.
            self.context.bc_buf.truncate(self.base);
        } else {
            // No carrier suffix was created. Atom lookup cannot grow the
            // operand stack, and COND's body retires its own child frames.
            debug_assert!(self.context.bc_buf.len() <= self.base);
        }
    }
}

/// The root group owned by one explicit evaluation: a hard boundary for
/// temporary-root visibility.
///
/// A body sequence keeps a returned form's temps visible to the rest of the
/// sequence (Neo's deterministic conservative retention rule; see
/// `Context::restore_eval_temp_roots_to_sequence`), but an explicit
/// evaluation is a frame of its own (GNU `Feval` is such a frame): when
/// `(eval FORM)` returns, the caller's body sequence must not inherit the
/// evaluation's temps or its last call's evaluated arguments.  Drop releases
/// exactly the roots appended since `enter`; the enclosing sequence's older
/// run (at or below the base) is untouched, and its stale
/// `let_floor`/`let_len` are clamped by the next sequence restore.
#[must_use = "dropping the guard releases the evaluation's temporary roots"]
pub(super) struct EvalBoundaryRoots<'a> {
    context: &'a mut Context,
    eval_base: usize,
    call_base: usize,
    _mutator: std::marker::PhantomData<*const ()>,
}

static_assertions::assert_not_impl_any!(EvalBoundaryRoots<'static>: Send, Sync);

impl std::fmt::Debug for EvalBoundaryRoots<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("EvalBoundaryRoots")
            .field("eval_base", &self.eval_base)
            .field("call_base", &self.call_base)
            .finish()
    }
}

impl<'a> EvalBoundaryRoots<'a> {
    #[inline]
    #[doc(hidden)]
    pub fn enter(context: &'a mut Context) -> Self {
        let eval_base = context.eval_temp_roots.len();
        let call_base = context.eval_call_roots.len();
        Self {
            context,
            eval_base,
            call_base,
            _mutator: std::marker::PhantomData,
        }
    }

    #[inline]
    #[doc(hidden)]
    pub fn context(&mut self) -> &mut Context {
        self.context
    }
}

impl Drop for EvalBoundaryRoots<'_> {
    #[inline]
    fn drop(&mut self) {
        // Values are Copy and their removal does not execute destructors.
        self.context.eval_temp_roots.truncate(self.eval_base);
        self.context.eval_call_roots.truncate(self.call_base);
    }
}

impl Context {
    #[doc(hidden)]
    pub fn try_special_form_value_id(&mut self, sym_id: SymId, tail: Value) -> Option<EvalResult> {
        self.try_special_form_with_surface(sym_id, sym_id, tail)
    }

    #[doc(hidden)]
    pub fn try_aliased_special_form_value_id(
        &mut self,
        surface_id: SymId,
        target_id: SymId,
        tail: Value,
    ) -> Option<EvalResult> {
        self.try_special_form_with_surface(surface_id, target_id, tail)
    }

    /// The single special-form dispatch table. `target_id` selects the form
    /// (already resolved through any defalias chain); `surface_id` is the
    /// symbol the source form actually named, threaded into the forms whose
    /// errors report a call name — GNU signals with the surface symbol
    /// object itself, so an uninterned alias keeps its identity. The direct
    /// (non-aliased) path passes the same id for both.
    #[doc(hidden)]
    pub fn try_special_form_with_surface(
        &mut self,
        surface_id: SymId,
        target_id: SymId,
        tail: Value,
    ) -> Option<EvalResult> {
        let saved_depth = self.depth;
        let result = match evaluator_handler(target_id) {
            Some(EvaluatorHandler::SpecialForm(handler)) => {
                Some(self.run_special_form(handler, surface_id, tail))
            }
            Some(EvaluatorHandler::Callable(_)) => None,
            None => match target_id {
                // These evaluator-internal forms have no public subr
                // declaration and are reachable only by their canonical name.
                id if id == lambda_symbol() && surface_id == target_id => {
                    Some(self.sf_lambda_value(tail))
                }
                id if id == byte_code_literal_symbol() && surface_id == target_id => {
                    Some(self.sf_byte_code_literal_value(tail))
                }
                _ => None,
            },
        };
        self.depth = saved_depth;
        result
    }

    /// Run the special form HANDLER on TAIL, reporting SURFACE_ID as the
    /// call name where GNU's does.  Out of line, so the forms LLVM would
    /// inline here stay out of the dispatcher that calls it; the evaluation
    /// depth is restored afterwards, as every special form's own frame
    /// unwinds in GNU.
    ///
    /// Every handler is out of line for the same reason.  Inlining them all
    /// here made this one function 21 KB of code whose executed cache lines
    /// were spread over the whole span (a magit-status edit loop touched 172
    /// I-cache lines across 19 KB, and the callgrind I1 simulation charged
    /// this function 142K misses, the largest evaluator-core owner): a hot
    /// `if` evaluation fetched its own handful of lines from three clusters
    /// separated by other forms' code.  GNU keeps each special form in its
    /// own C function; this dispatch keeps only the handler selection and
    /// the depth save/restore, and each handler's hot and rare paths are
    /// laid out together inside its own function.
    #[inline(never)]
    #[doc(hidden)]
    pub fn run_special_form(
        &mut self,
        handler: SpecialFormHandler,
        surface_id: SymId,
        tail: Value,
    ) -> EvalResult {
        // Public callers need not have an UNEVALLED backtrace frame. Keep
        // their original tail rooted until the selected handler returns.
        let mut roots = EvalCarrierRoots::enter(self);
        roots.publish([tail]);
        roots
            .context()
            .run_special_form_in_frame(handler, surface_id, tail)
    }

    /// Internal dispatch whose caller already roots the original argument
    /// tail throughout the call. The tree walker supplies its UNEVALLED
    /// frame; the public dispatcher above supplies an owned BC root instead.
    /// In particular, IF and PROG1 may reread TAIL after arbitrary child Lisp.
    #[inline(never)]
    pub(super) fn run_special_form_in_frame(
        &mut self,
        handler: SpecialFormHandler,
        surface_id: SymId,
        tail: Value,
    ) -> EvalResult {
        let saved_depth = self.depth;
        let result = match handler {
            // Quote names the surface symbol only below its minimum of one
            // argument. Extra arguments name `quote` (eval.c:520-521). The
            // other forms in this group report the surface name.
            SpecialFormHandler::Quote => self.sf_quote_value_named(surface_id, tail),
            SpecialFormHandler::Function => self.sf_function_value_named(surface_id, tail),
            SpecialFormHandler::Let => self.sf_let_value_named(surface_id, tail),
            SpecialFormHandler::LetStar => self.sf_let_star_value_named(surface_id, tail),
            SpecialFormHandler::Setq => self.sf_setq_value_named(surface_id, tail),
            SpecialFormHandler::If => self.sf_if_value_named_rooted(surface_id, tail),
            SpecialFormHandler::While => self.sf_while_value_named(surface_id, tail),
            SpecialFormHandler::Prog1 => self.sf_prog1_value_named_rooted(surface_id, tail),
            SpecialFormHandler::Defvar => self.sf_defvar_value_named(surface_id, tail),
            SpecialFormHandler::Defconst => self.sf_defconst_value_named(surface_id, tail),
            SpecialFormHandler::Catch => self.sf_catch_value_named(surface_id, tail),
            SpecialFormHandler::UnwindProtect => {
                self.sf_unwind_protect_value_named(surface_id, tail)
            }
            SpecialFormHandler::ConditionCase => {
                self.sf_condition_case_value_named(surface_id, tail)
            }
            // Forms whose signals never carry a call name.
            SpecialFormHandler::And => self.sf_and_value(tail),
            SpecialFormHandler::Or => self.sf_or_value(tail),
            SpecialFormHandler::Cond => self.sf_cond_value(tail),
            SpecialFormHandler::Progn => self.sf_progn_value(tail),
            SpecialFormHandler::SaveExcursion => self.sf_save_excursion_value(tail),
            SpecialFormHandler::SaveCurrentBuffer => self.sf_save_current_buffer_value(tail),
            SpecialFormHandler::SaveRestriction => self.sf_save_restriction_value(tail),
            SpecialFormHandler::Interactive => Ok(Value::NIL),
        };
        self.depth = saved_depth;
        result
    }

    #[cold]
    #[doc(hidden)]
    pub fn listp_error(&self, value: Value) -> Flow {
        // list_length's Option cannot distinguish dotted from circular.
        // GNU list_length (fns.c:107-118) signals with the detected tail;
        // this error classifier must use the same terminating traversal.
        match crate::emacs_core::builtins::proper_list_length_or_signal(value) {
            Err(error) => error,
            Ok(_) => signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("listp"), Value::NIL],
            ),
        }
    }

    #[doc(hidden)]
    pub fn value_list_len_or_error(&self, list: Value) -> Result<usize, Flow> {
        list_length(&list).ok_or_else(|| self.listp_error(list))
    }

    #[doc(hidden)]
    pub fn one_unevalled_arg(&self, name: SymId, tail: Value) -> Result<Value, Flow> {
        let mut cursor = tail;
        if !cursor.is_cons() {
            return if cursor.is_nil() {
                Err(signal(
                    LispCondition::WrongNumberOfArguments,
                    vec![Value::from_sym_id(name), Value::fixnum(0)],
                ))
            } else {
                Err(self.listp_error(tail))
            };
        }
        let arg = cursor.cons_car();
        cursor = cursor.cons_cdr();
        if !cursor.is_nil() {
            return Err(signal(
                LispCondition::WrongNumberOfArguments,
                vec![
                    Value::from_sym_id(name),
                    Value::fixnum(self.value_list_len_or_error(tail)? as i64),
                ],
            ));
        }
        Ok(arg)
    }

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    #[doc(hidden)]
    pub fn sf_quote_value(&mut self, tail: Value) -> EvalResult {
        self.sf_quote_value_named(quote_symbol(), tail)
    }

    #[inline(never)]
    #[doc(hidden)]
    pub fn sf_quote_value_named(&mut self, call_name: SymId, tail: Value) -> EvalResult {
        // eval.c:2645-2649 signals the surface symbol when the count is below
        // the subr minimum. Quote's minimum is 1, so `(cf-qa)` names cf-qa.
        // A longer list reaches Fquote, which signals Qquote (eval.c:520-521),
        // so `(cf-qa a b)` names quote. A dotted tail stays on the listp path.
        if tail.is_nil() {
            return Err(signal(
                LispCondition::WrongNumberOfArguments,
                vec![Value::from_sym_id(call_name), Value::fixnum(0)],
            ));
        }
        self.one_unevalled_arg(quote_symbol(), tail)
    }

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    #[doc(hidden)]
    pub fn sf_function_value(&mut self, tail: Value) -> EvalResult {
        self.sf_function_value_named(function_symbol(), tail)
    }

    #[inline(never)]
    #[doc(hidden)]
    pub fn sf_function_value_named(&mut self, call_name: SymId, tail: Value) -> EvalResult {
        let arg = self.one_unevalled_arg(call_name, tail)?;
        if cons_head_symbol_id(&arg, self.symbol_mode()) == Some(lambda_symbol()) {
            return self.instantiate_callable_cons_form(arg);
        }
        Ok(arg)
    }

    #[doc(hidden)]
    pub fn sf_lambda_value(&mut self, tail: Value) -> EvalResult {
        self.instantiate_callable_cons_form(Value::cons(Value::from_sym_id(lambda_symbol()), tail))
    }

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    #[doc(hidden)]
    pub fn sf_let_value(&mut self, tail: Value) -> EvalResult {
        self.sf_let_value_named(let_symbol(), tail)
    }

    #[inline(never)]
    #[doc(hidden)]
    pub fn sf_let_value_named(&mut self, call_name: SymId, tail: Value) -> EvalResult {
        if tail.is_nil() {
            return Err(signal(
                LispCondition::WrongNumberOfArguments,
                vec![Value::from_sym_id(call_name), Value::fixnum(0)],
            ));
        }
        if !tail.is_cons() {
            return Err(self.listp_error(tail));
        }

        let varlist = tail.cons_car();
        // GNU Flet (eval.c:1151) validates the spine before any binding.
        let varlist_len = self.value_list_len_or_error(varlist)?;
        // The evaluated init values, rooted on the operand stack like GNU's
        // `temps[]` until every init form has run; every exit truncates it
        // back.
        let mut roots = EvalTempRootsToSequenceGuard::enter(self);
        let context = roots.context();
        let bindings_slot = context.push_eval_temp_root_slot(varlist);
        let temps_base = context.bc_buf.len();
        let mut bindings = varlist;

        // GNU Flet (eval.c:1154-1165) evaluates every initializer before
        // checking any binder. Keep each value rooted until the second pass.
        context.push_eval_temp_root(tail);
        for _ in 0..varlist_len {
            if !bindings.is_cons() {
                break;
            }
            let binding = bindings.cons_car();
            bindings = bindings.cons_cdr();
            context.set_eval_temp_root_slot(bindings_slot, bindings);
            let value = if binding.is_symbol(context.symbol_mode()) {
                Value::NIL
            } else if binding.is_cons() {
                let mut value_tail = binding.cons_cdr();
                if value_tail.is_nil() {
                    Value::NIL
                } else if value_tail.is_cons() {
                    let init_form = value_tail.cons_car();
                    value_tail = value_tail.cons_cdr();
                    if !value_tail.is_nil() {
                        context.bc_buf.truncate(temps_base);
                        return Err(signal_error_with_arg(
                            "`let' bindings can have only one value-form",
                            binding,
                        ));
                    }
                    match context.eval_sub(init_form) {
                        Ok(value) => value,
                        Err(err) => {
                            context.bc_buf.truncate(temps_base);
                            return Err(err);
                        }
                    }
                } else {
                    context.bc_buf.truncate(temps_base);
                    return Err(context.listp_error(binding));
                }
            } else {
                context.bc_buf.truncate(temps_base);
                return Err(context.listp_error(binding));
            };
            context.bc_buf.push(value);
        }

        // GNU Flet (eval.c:1171-1195) revisits the LIVE binding list.
        // Each dynamic bind runs its watcher before the next binder is read.
        // Lexical pairs accumulate locally until pass 2 finishes, so a watcher
        // still sees the outer lexical environment during those bindings.
        let nvars = context.bc_buf.len() - temps_base;
        let lexenv_at_entry = context.lexenv;
        let specpdl_count = context.specpdl.len();
        let mut new_lexenv = lexenv_at_entry;
        let mut lexenv_slot: Option<usize> = None;
        let bind_result: Result<(), Flow> = (|| {
            bindings = tail.cons_car();
            for index in 0..nvars {
                if !bindings.is_cons() {
                    break;
                }
                let binding = bindings.cons_car();
                // This pointer is frozen before specbind invokes any watcher.
                bindings = bindings.cons_cdr();
                context.set_eval_temp_root_slot(bindings_slot, bindings);
                let symbol = if binding.is_symbol(context.symbol_mode()) {
                    binding
                } else if binding.is_cons() {
                    binding.cons_car()
                } else {
                    return Err(context.listp_error(binding));
                };
                let symbol = context.unwrap_symbol(symbol);
                let Some(id) = symbol.as_bare_symbol_id() else {
                    return Err(signal(
                        LispCondition::WrongTypeArgument,
                        vec![Value::symbol("symbolp"), symbol],
                    ));
                };
                let value = context.bc_buf[temps_base + index];
                // GNU `specbind` (`src/eval.c`) takes the PLAINVAL arm before
                // `do_specbind` ever looks at `trapped_write`. A plain
                // untrapped cell is not `SYMBOL_NOWRITE`, so the
                // setting-constant check is unreachable for it. NoWrite
                // (nil, t, a keyword) refuses the swap and still hits it.
                let lexical = lexenv_is_active(new_lexenv)
                    && !context.obarray.is_special_id(id)
                    && !context.lexenv_declares_special_cached_in(context.lexenv, id);
                if !lexical && context.specbind_plain_untrapped_fast(id, value) {
                    continue;
                }
                if let Some(name) = let_constant_error_name(&context.obarray, id, value) {
                    return Err(signal(
                        LispCondition::SettingConstant,
                        vec![Value::from_sym_id(intern(name.as_ref()))],
                    ));
                }
                if lexical {
                    let pair = Value::make_cons(Value::from_sym_id(id), value);
                    new_lexenv = Value::make_cons(pair, new_lexenv);
                    // make_cons cannot collect or run Lisp, including region
                    // refill. Root the detached staging only across a later
                    // dynamic bind, the pass-2 seam that can call watchers.
                } else if new_lexenv.bits() != context.lexenv.bits() {
                    let slot = match lexenv_slot {
                        Some(slot) => {
                            context.set_eval_temp_root_slot(slot, new_lexenv);
                            slot
                        }
                        None => {
                            let slot = context.push_eval_temp_root_slot(new_lexenv);
                            lexenv_slot = Some(slot);
                            slot
                        }
                    };
                    let result = context.try_specbind(id, value);
                    // Children can leave retained roots after this slot. Clear
                    // only our value; the enclosing sequence guard owns its
                    // index and lifetime. Clear before propagating an error:
                    // abandoned staged pairs need not survive unlet watchers,
                    // whose initializer values remain rooted on bc_buf.
                    context.set_eval_temp_root_slot(slot, Value::NIL);
                    result?;
                } else {
                    context.try_specbind(id, value)?;
                }
            }
            // GNU eval.c:1192 uses BASE_EQ, not structural list equality.
            if new_lexenv.bits() != context.lexenv.bits() {
                let old_lexenv = context.lexenv;
                context.push_specpdl_with(|| SpecBinding::LexicalEnv { old_lexenv });
                context.lexenv = new_lexenv;
            }
            Ok(())
        })();
        if let Err(flow) = bind_result {
            // GNU's temps[] stays rooted while already-installed dynamic
            // bindings unwind and their unlet watchers run.
            let result = context.unbind_to_with_result(specpdl_count, Err(flow));
            context.bc_buf.truncate(temps_base);
            return result;
        }

        // The init values leave the operand stack after binding watchers.
        // GNU Flet keeps its evaluated `temps[]`
        // (eval.c:1151-1186, SAFE_ALLOCA_LISP) live for the whole body
        // independently of the lexenv binding: `(setq obj nil)` in the body
        // drops the binding's reference but not the temp, so a weak table
        // keyed on the value must still see it.  The operand-stack slice is
        // exactly that temps array at this point, so take the whole span as
        // ONE contiguous root run -- one reserve and one copy per `let`,
        // never a root push per binding.  The enclosing
        // `EvalTempRootsToSequenceGuard` owns the run; its sequence restore
        // decides how long it stays visible. During pass 2 the same values
        // remained on bc_buf across watcher calls and collections.
        let temps = temps_base..context.bc_buf.len();
        let (bc_buf, eval_temp_roots) = (&context.bc_buf, &mut context.eval_temp_roots);
        eval_temp_roots.extend_from_slice(&bc_buf[temps]);
        context.bc_buf.truncate(temps_base);

        // GNU Flet (eval.c:1196) loads the body after all initializers and
        // binding watchers, from the already-rooted args carrier.
        let result = context.sf_progn_value(tail.cons_cdr());
        // A let with only lexical bindings leaves exactly its `LexicalEnv`
        // entry, retired inline; dynamic bindings take the general unwinder.
        context.unbind_lexenv_frame(specpdl_count, result)
    }

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    #[doc(hidden)]
    pub fn sf_let_star_value(&mut self, tail: Value) -> EvalResult {
        self.sf_let_star_value_named(let_star_symbol(), tail)
    }

    #[inline(never)]
    #[doc(hidden)]
    pub fn sf_let_star_value_named(&mut self, call_name: SymId, tail: Value) -> EvalResult {
        if tail.is_nil() {
            return Err(signal(
                LispCondition::WrongNumberOfArguments,
                vec![Value::from_sym_id(call_name), Value::fixnum(0)],
            ));
        }
        if !tail.is_cons() {
            return Err(self.listp_error(tail));
        }

        let varlist = tail.cons_car();
        let use_lexical = self.lexical_binding();
        let specpdl_count = self.specpdl.len();
        // GNU FletX saves this environment only when its first lexical
        // binding is installed, after any preceding dynamic bindings.
        let lexenv_at_entry = self.lexenv;

        let mut roots = EvalTempRootsToSequenceGuard::enter(self);
        let context = roots.context();
        let tail_slot = context.push_eval_temp_root_slot(tail);
        let val_temp_slot = context.push_eval_temp_root_slot(Value::NIL);
        let var_temp_slot = context.push_eval_temp_root_slot(Value::NIL);
        let tortoise_slot = context.push_eval_temp_root_slot(varlist);
        let bindings_slot = context.push_eval_temp_root_slot(varlist);
        let init_result: Result<(), Flow> = (|| {
            let mut bindings = varlist;
            let mut cycle = crate::emacs_core::builtins::GnuTailCycle::new(varlist);
            while bindings.is_cons() {
                context.set_eval_temp_root_slot(bindings_slot, bindings);
                let binding = bindings.cons_car();
                let (symbol, value) = if binding.is_symbol(context.symbol_mode()) {
                    (binding, Value::NIL)
                } else if binding.is_cons() {
                    let symbol = binding.cons_car();
                    context.set_eval_temp_root_slot(var_temp_slot, symbol);
                    let mut value_tail = binding.cons_cdr();
                    let value = if value_tail.is_nil() {
                        Value::NIL
                    } else if value_tail.is_cons() {
                        let init_form = value_tail.cons_car();
                        value_tail = value_tail.cons_cdr();
                        if !value_tail.is_nil() {
                            return Err(signal_error_with_arg(
                                "`let' bindings can have only one value-form",
                                binding,
                            ));
                        }
                        context.eval_sub(init_form)?
                    } else {
                        return Err(context.listp_error(binding));
                    };
                    (symbol, value)
                } else {
                    // GNU takes `(car elt)`, so a non-list element signals
                    // `(wrong-type-argument listp ELT)`.
                    return Err(signal(
                        LispCondition::WrongTypeArgument,
                        vec![Value::symbol("listp"), binding],
                    ));
                };
                // GNU Flet_star (eval.c:1104-1108) normalizes after eval.
                let symbol = context.unwrap_symbol(symbol);
                let Some(id) = symbol.as_bare_symbol_id() else {
                    return Err(signal(
                        LispCondition::WrongTypeArgument,
                        vec![Value::symbol("symbolp"), symbol],
                    ));
                };
                context.set_eval_temp_root_slot(val_temp_slot, value);

                // Same PLAINVAL shortcut as `let`: the swap refuses NoWrite,
                // so a constant still reaches `let_constant_error_name`.
                let lexical = use_lexical
                    && !context.obarray.is_special_id(id)
                    && !context.lexenv_declares_special_cached_in(context.lexenv, id);
                if !lexical && context.specbind_plain_untrapped_fast(id, value) {
                    bindings = bindings.cons_cdr();
                    cycle.check(bindings)?;
                    context.set_eval_temp_root_slot(tortoise_slot, cycle.tortoise());
                    continue;
                }
                if let Some(name) = let_constant_error_name(&context.obarray, id, value) {
                    return Err(signal(
                        LispCondition::SettingConstant,
                        vec![Value::from_sym_id(intern((&name).as_ref()))],
                    ));
                }
                if lexical {
                    // Matches GNU Flet_star (eval.c:1113-1120):
                    // Direct cons onto Vinternal_interpreter_environment.
                    // The first lexical binding saves the entry env;
                    // unbind_to restores it in GNU's specpdl order.
                    let binding = Value::make_cons(Value::from_sym_id(id), value);
                    let new_lexenv = Value::make_cons(binding, context.lexenv);
                    // GNU eval.c:1116 saves only the unchanged entry env.
                    if context.lexenv.bits() == lexenv_at_entry.bits() {
                        context.push_specpdl_with(|| SpecBinding::LexicalEnv {
                            old_lexenv: lexenv_at_entry,
                        });
                    }
                    context.lexenv = new_lexenv;
                } else {
                    context.try_specbind(id, value)?;
                }
                bindings = bindings.cons_cdr();
                cycle.check(bindings)?;
                context.set_eval_temp_root_slot(tortoise_slot, cycle.tortoise());
            }
            if !bindings.is_nil() {
                // GNU FletX (eval.c:1127) passes XCAR(args) to CHECK_LIST_END
                // here, after initializers and binding watchers. Its error
                // datum is live even though traversal began at VARLIST.
                return Err(signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("listp"), tail.cons_car()],
                ));
            }
            Ok(())
        })();
        if let Err(error) = init_result {
            let result = context.unbind_to_with_result(specpdl_count, Err(error));
            context.set_eval_temp_root_slot(tail_slot, Value::NIL);
            return result;
        }

        // GNU FletX (eval.c:1129) reads XCDR(args) only after bindings.
        let result = context.sf_progn_value(tail.cons_cdr());
        let result = context.unbind_plain_suffix_or_full(specpdl_count, result);
        context.set_eval_temp_root_slot(tail_slot, Value::NIL);
        result
    }

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    #[doc(hidden)]
    pub fn sf_setq_value(&mut self, tail: Value) -> EvalResult {
        self.sf_setq_value_named(setq_symbol(), tail)
    }

    #[inline(never)]
    #[doc(hidden)]
    pub fn sf_setq_value_named(&mut self, call_name: SymId, tail: Value) -> EvalResult {
        if tail.is_nil() {
            return Ok(Value::NIL);
        }
        let mut cursor = tail;
        let mut last = Value::NIL;
        let mut nargs: usize = 0;
        while cursor.is_cons() {
            let symbol = cursor.cons_car();
            cursor = cursor.cons_cdr();
            nargs += 1;
            if cursor.is_nil() {
                return Err(signal(
                    LispCondition::WrongNumberOfArguments,
                    vec![Value::from_sym_id(call_name), Value::fixnum(nargs as i64)],
                ));
            }
            if !cursor.is_cons() {
                return Err(self.listp_error(tail));
            }
            let value_form = cursor.cons_car();
            cursor = cursor.cons_cdr();
            nargs += 1;
            // GNU Fsetq (eval.c:491-502) evaluates before SYMBOLP/Fset.
            // A positioned operand can be detached by the RHS before GC.
            let root_scope = (!symbol.is_bare_symbol()).then(|| self.save_eval_temp_roots());
            if root_scope.is_some() {
                self.push_eval_temp_root(symbol);
            }
            let value = self.eval_sub(value_form);
            if let Some(scope) = root_scope {
                self.restore_eval_temp_roots_to_sequence(scope);
            }
            let value = value?;
            let symbol = self.unwrap_symbol(symbol);
            let Some(sym_id) = symbol.as_bare_symbol_id() else {
                return Err(signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("symbolp"), symbol],
                ));
            };
            // Debug probe for multibyte assignments to default-directory.
            // Kept at debug level so it doesn't pollute normal error
            // output (Doom always fires this with pure-ASCII paths that
            // happen to carry the multibyte flag from string decoding).
            if sym_id == default_directory_symbol()
                && value.is_string()
                && value.string_is_multibyte()
            {
                tracing::debug!(
                    "SETQ default-directory to MULTIBYTE string: {:?}",
                    value
                        .as_lisp_string()
                        .map(|ls| neovm_value::emacs_char::to_utf8_lossy(ls.as_bytes()))
                        .unwrap_or_default(),
                );
            }
            // GNU Fsetq's one assignment protocol (eval.c:491-502): mutate
            // the exact lexical binding first, otherwise take the runtime
            // variable model. This is `assign_setq_by_id` inlined at its
            // hot caller -- the lexical stage is the common case, so the
            // call boundary was pure overhead on every pair.
            if !self.try_assign_lexical_binding_by_id(sym_id, value) {
                self.assign_setq_dynamic_by_id(sym_id, value)?;
            }
            last = value;
        }
        if !cursor.is_nil() {
            return Err(self.listp_error(tail));
        }
        Ok(last)
    }

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    #[doc(hidden)]
    pub fn sf_if_value(&mut self, tail: Value) -> EvalResult {
        self.sf_if_value_named(if_symbol(), tail)
    }

    #[inline(never)]
    #[doc(hidden)]
    pub fn sf_if_value_named(&mut self, call_name: SymId, tail: Value) -> EvalResult {
        let mut roots = EvalCarrierRoots::enter(self);
        roots.publish([tail]);
        roots.context().sf_if_value_named_rooted(call_name, tail)
    }

    /// TAIL is already rooted by the dispatcher or direct-call wrapper.
    #[inline(never)]
    fn sf_if_value_named_rooted(&mut self, call_name: SymId, tail: Value) -> EvalResult {
        if tail.is_nil() {
            return Err(signal(
                LispCondition::WrongNumberOfArguments,
                vec![Value::from_sym_id(call_name), Value::fixnum(0)],
            ));
        }
        if !tail.is_cons() {
            return Err(self.listp_error(tail));
        }
        let cond_form = tail.cons_car();
        let mut rest = tail.cons_cdr();
        if rest.is_nil() {
            return Err(signal(
                LispCondition::WrongNumberOfArguments,
                vec![Value::from_sym_id(call_name), Value::fixnum(1)],
            ));
        }
        if !rest.is_cons() {
            return Err(self.listp_error(tail));
        }
        let truthy = self.eval_sub(cond_form)?.is_truthy();
        // GNU Fif (eval.c:396-400) reads the branch carrier only AFTER COND.
        // Fcar/Fcdr accept nil, and signal on a newly introduced atom.
        rest = tail.cons_cdr();
        let branch = if rest.is_nil() {
            Value::NIL
        } else if rest.is_cons() {
            if truthy {
                rest.cons_car()
            } else {
                rest.cons_cdr()
            }
        } else {
            return Err(self.listp_error(rest));
        };
        if truthy {
            self.eval_sub(branch)
        } else {
            self.sf_progn_value(branch)
        }
    }

    #[inline(never)]
    #[doc(hidden)]
    pub fn sf_and_value(&mut self, tail: Value) -> EvalResult {
        let mut roots = EvalCarrierRoots::enter(self);
        let mut cursor = tail;
        let mut last = Value::T;
        while cursor.is_cons() {
            let form = cursor.cons_car();
            // GNU Fand (eval.c:376-378) freezes the next pointer before eval.
            // Root it independently: FORM may splice it out and collect.
            cursor = cursor.cons_cdr();
            last = roots.eval_child(form, [cursor])?;
            if last.is_nil() {
                return Ok(Value::NIL);
            }
        }
        Ok(last)
    }

    #[inline(never)]
    #[doc(hidden)]
    pub fn sf_or_value(&mut self, tail: Value) -> EvalResult {
        let mut roots = EvalCarrierRoots::enter(self);
        let mut cursor = tail;
        while cursor.is_cons() {
            let form = cursor.cons_car();
            // GNU For (eval.c:355-357) has the same frozen-next rule as and.
            cursor = cursor.cons_cdr();
            let value = roots.eval_child(form, [cursor])?;
            if value.is_truthy() {
                return Ok(value);
            }
        }
        Ok(Value::NIL)
    }

    #[inline(never)]
    #[doc(hidden)]
    pub fn sf_cond_value(&mut self, tail: Value) -> EvalResult {
        let mut roots = EvalCarrierRoots::enter(self);
        let mut clauses = tail;
        while clauses.is_cons() {
            let clause = clauses.cons_car();
            if clause.is_nil() {
                clauses = clauses.cons_cdr();
                continue;
            }
            if !clause.is_cons() {
                return Err(signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("listp"), clause],
                ));
            }
            let test_value = roots.eval_child(clause.cons_car(), [clauses, clause])?;
            // GNU Fcond (eval.c:419-427) freezes CLAUSE, but reads both its
            // body and the next clause-list tail after evaluating the test.
            if test_value.is_truthy() {
                let body = clause.cons_cdr();
                return if body.is_nil() {
                    Ok(test_value)
                } else {
                    // No source carrier is read after the body returns;
                    // PROGN owns its own body continuation roots.
                    roots.context().sf_progn_value(body)
                };
            }
            clauses = clauses.cons_cdr();
        }
        Ok(Value::NIL)
    }

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    #[doc(hidden)]
    pub fn sf_while_value(&mut self, tail: Value) -> EvalResult {
        self.sf_while_value_named(while_symbol(), tail)
    }

    #[inline(never)]
    #[doc(hidden)]
    pub fn sf_while_value_named(&mut self, call_name: SymId, tail: Value) -> EvalResult {
        if tail.is_nil() {
            return Err(signal(
                LispCondition::WrongNumberOfArguments,
                vec![Value::from_sym_id(call_name), Value::fixnum(0)],
            ));
        }
        if !tail.is_cons() {
            return Err(self.listp_error(tail));
        }
        let test_form = tail.cons_car();
        let body = tail.cons_cdr();
        let mut iters: u64 = 0;
        loop {
            let test_value = match self.eval_sub(test_form) {
                Ok(value) => value,
                Err(flow) => {
                    return crate::emacs_core::threads::blocked_while_result(
                        call_name,
                        tail,
                        Err(flow),
                    );
                }
            };
            if test_value.is_nil() {
                return Ok(Value::NIL);
            }
            if let Err(flow) = self.sf_progn_value(body) {
                return crate::emacs_core::threads::blocked_while_result(
                    call_name,
                    tail,
                    Err(flow),
                );
            }
            iters += 1;
            if iters == 1_000_000 {
                let cond_str = super::super::print::diagnostic_repr(&test_form).to_string();
                tracing::warn!(
                    "while loop exceeded 1M iterations, cond: {}",
                    &cond_str[..cond_str.len().min(300)]
                );
            }
            self.maybe_quit()?;
        }
    }

    #[inline(never)]
    #[doc(hidden)]
    pub fn sf_progn_value(&mut self, forms: Value) -> EvalResult {
        // `(progn 1 2)` is the progn microbenchmark. `eval_sub` of a
        // non-cons returns it and does not quit (`src/eval.c:2597-2598`),
        // so a body of only fixnums never runs Lisp, collects, or enters
        // the debugger. Publishing the continuation is unobservable there.
        // Any other form, including one that mutates the list, takes the
        // full walk below, which still reads each cdr first.
        if let Some(value) = Self::progn_only_fixnums(forms) {
            return Ok(value);
        }
        let temp_scope = self.save_sequence_temp_roots();
        // GNU Fprogn's `body` local lives in the C frame and stays scanned
        // for the whole iteration; the traced slot is that visibility for a
        // precise GC, updated before every evaluation that may run Lisp,
        // collect, or enter the debugger.
        let continuation = self.push_saved_continuation(forms);
        let result = (|| {
            let mut cursor = forms;
            let mut last = Value::NIL;
            while cursor.is_cons() {
                // GNU Fprogn (eval.c:433-446) reads the rest of the list
                // BEFORE evaluating the form: a form that mutates its own
                // containing list cannot skip its later siblings.  An
                // improper final tail just ends the loop; GNU does not
                // validate it.
                let form = cursor.cons_car();
                let rest = cursor.cons_cdr();
                cursor = rest;
                // A successful atom lookup does not run Lisp, collect, or
                // park. Publish before a cons or a signal: either can run
                // Lisp. The cons arm enters `eval_cons_dispatch` directly so
                // the one tag test replaces `eval_sub`'s test.
                match self
                    .eval_sequence_owner_form(form, continuation, rest)
                    .kinded()
                {
                    Ok(value) => last = value,
                    Err(FlowKind::ThreadBlocked(blocked)) => {
                        let remaining_forms = crate::emacs_core::threads::chain_sim_blocked_forms(
                            blocked.remaining_forms,
                            rest,
                        );
                        return Err(Flow::thread_blocked(blocked.blocker, remaining_forms));
                    }
                    Err(flow) => return Err(Flow::from_kind(flow)),
                }
            }
            Ok(last)
        })();
        self.restore_sequence_temp_roots(temp_scope);
        result
    }

    /// The value of a progn body whose every form is a fixnum.
    ///
    /// An improper tail ends the walk, matching `Fprogn`. `None` means some
    /// form can run Lisp, so the caller must take the publishing walk.
    fn progn_only_fixnums(forms: Value) -> Option<Value> {
        let mut cursor = forms;
        let mut last = Value::NIL;
        while cursor.is_cons() {
            let form = cursor.cons_car();
            if !form.is_fixnum() {
                return None;
            }
            last = form;
            cursor = cursor.cons_cdr();
        }
        Some(last)
    }

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    #[doc(hidden)]
    pub fn sf_prog1_value(&mut self, tail: Value) -> EvalResult {
        self.sf_prog1_value_named(prog1_symbol(), tail)
    }

    #[inline(never)]
    #[doc(hidden)]
    pub fn sf_prog1_value_named(&mut self, call_name: SymId, tail: Value) -> EvalResult {
        let mut roots = EvalCarrierRoots::enter(self);
        roots.publish([tail]);
        roots.context().sf_prog1_value_named_rooted(call_name, tail)
    }

    /// TAIL is already rooted by the dispatcher or direct-call wrapper.
    #[inline(never)]
    fn sf_prog1_value_named_rooted(&mut self, call_name: SymId, tail: Value) -> EvalResult {
        if tail.is_nil() {
            return Err(signal(
                LispCondition::WrongNumberOfArguments,
                vec![Value::from_sym_id(call_name), Value::fixnum(0)],
            ));
        }
        if !tail.is_cons() {
            return Err(self.listp_error(tail));
        }
        let first_form = tail.cons_car();
        let first = self.eval_sub(first_form)?;
        // GNU Fprog1 (eval.c:465-466) reads the body after FIRST.
        let rest = tail.cons_cdr();
        let specpdl_root_scope = self.save_specpdl_roots();
        self.push_specpdl_root(first);
        let result = self.sf_progn_value(rest);
        self.restore_specpdl_roots(specpdl_root_scope);
        result?;
        Ok(first)
    }

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    #[doc(hidden)]
    pub fn sf_defvar_value(&mut self, tail: Value) -> EvalResult {
        self.sf_defvar_value_named(defvar_symbol(), tail)
    }

    #[inline(never)]
    #[doc(hidden)]
    pub fn sf_defvar_value_named(&mut self, call_name: SymId, tail: Value) -> EvalResult {
        if tail.is_nil() {
            return Err(signal(
                LispCondition::WrongNumberOfArguments,
                vec![Value::from_sym_id(call_name), Value::fixnum(0)],
            ));
        }
        if !tail.is_cons() {
            return Err(self.listp_error(tail));
        }

        let symbol = self.unwrap_symbol(tail.cons_car());
        let Some(sym_id) = symbol.as_bare_symbol_id() else {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("symbolp"), symbol],
            ));
        };
        let mut rest = tail.cons_cdr();

        if rest.is_nil() {
            if self.lexical_binding()
                && !self.lexenv.is_nil()
                && !self.obarray.is_special_id(sym_id)
            {
                self.lexenv = Value::cons(Value::from_sym_id(sym_id), self.lexenv);
            }
            return Ok(Value::from_sym_id(sym_id));
        }
        if !rest.is_cons() {
            return Err(self.listp_error(tail));
        }
        let init_form = rest.cons_car();
        rest = rest.cons_cdr();
        let documentation = if rest.is_nil() {
            Value::NIL
        } else if rest.is_cons() {
            let doc = rest.cons_car();
            rest = rest.cons_cdr();
            if !rest.is_nil() {
                return Err(signal("error", vec![Value::string("Too many arguments")]));
            }
            doc
        } else {
            return Err(self.listp_error(tail));
        };

        let mut define_args = vec![symbol];
        if !documentation.is_nil() {
            define_args.push(documentation);
        }
        super::super::builtins::symbols::builtin_internal_define_uninitialized_variable(
            self,
            define_args,
        )?;

        let was_bound = default_toplevel_value_in_state(
            &self.obarray,
            self.specpdl.as_slice(),
            Some(&self.edit.buffers.buffer_defaults),
            sym_id,
        )
        .is_some()
            || self.obarray.is_constant_id(sym_id);
        if !was_bound {
            let value = self.eval_sub(init_form)?;
            set_default_toplevel_value(self, vec![symbol, value])?;
        }

        Ok(Value::from_sym_id(sym_id))
    }

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    #[doc(hidden)]
    pub fn sf_defconst_value(&mut self, tail: Value) -> EvalResult {
        self.sf_defconst_value_named(defconst_symbol(), tail)
    }

    #[inline(never)]
    #[doc(hidden)]
    pub fn sf_defconst_value_named(&mut self, call_name: SymId, tail: Value) -> EvalResult {
        if tail.is_nil() {
            return Err(signal(
                LispCondition::WrongNumberOfArguments,
                vec![Value::from_sym_id(call_name), Value::fixnum(0)],
            ));
        }
        if !tail.is_cons() {
            return Err(self.listp_error(tail));
        }
        let symbol = self.unwrap_symbol(tail.cons_car());
        let Some(sym_id) = symbol.as_bare_symbol_id() else {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("symbolp"), symbol],
            ));
        };
        let mut rest = tail.cons_cdr();
        if rest.is_nil() {
            return Err(signal(
                LispCondition::WrongNumberOfArguments,
                vec![Value::from_sym_id(call_name), Value::fixnum(1)],
            ));
        }
        if !rest.is_cons() {
            return Err(self.listp_error(tail));
        }
        let init_form = rest.cons_car();
        rest = rest.cons_cdr();
        let documentation = if rest.is_nil() {
            Value::NIL
        } else if rest.is_cons() {
            let doc = rest.cons_car();
            rest = rest.cons_cdr();
            if !rest.is_nil() {
                return Err(signal("error", vec![Value::string("Too many arguments")]));
            }
            doc
        } else {
            return Err(self.listp_error(tail));
        };

        let mut define_args = vec![symbol];
        if !documentation.is_nil() {
            define_args.push(documentation);
        }
        super::super::builtins::symbols::builtin_internal_define_uninitialized_variable(
            self,
            define_args,
        )?;

        let value = self.eval_sub(init_form)?;
        super::super::data::set_default(self, vec![symbol, value])?;
        self.obarray.make_special_id(sym_id);
        self.obarray
            .put_property_id(sym_id, intern("risky-local-variable"), Value::T)?;
        Ok(Value::from_sym_id(sym_id))
    }

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    #[doc(hidden)]
    pub fn sf_catch_value(&mut self, tail: Value) -> EvalResult {
        self.sf_catch_value_named(catch_symbol(), tail)
    }

    #[inline(never)]
    #[doc(hidden)]
    pub fn sf_catch_value_named(&mut self, call_name: SymId, tail: Value) -> EvalResult {
        if tail.is_nil() {
            return Err(signal(
                LispCondition::WrongNumberOfArguments,
                vec![Value::from_sym_id(call_name), Value::fixnum(0)],
            ));
        }
        if !tail.is_cons() {
            return Err(self.listp_error(tail));
        }
        // `Fcatch` evaluates its tag with `eval_sub` and its body with `Fprogn`
        // (`src/eval.c:1362-1363`). When the tag is a primitive `(quote ARG)`
        // and cons entry is idle, `try_eval_idle_primitive_quote` skips the
        // unevalled quote frame (popped before `Fprogn` in GNU). An `fset`
        // quote, pending quit, armed debugger, depth signal, or GC stays on
        // `eval_sub`. Fixnum-only bodies stay fast in `sf_progn_value`.
        let tag_form = tail.cons_car();
        let tag = match self.try_eval_idle_primitive_quote(tag_form) {
            Some(quoted) => quoted,
            None => self.eval_sub(tag_form)?,
        };
        self.push_condition_frame(ConditionFrame::Catch {
            tag,
            resume: ResumeTarget::InterpreterCatch,
        });
        let specpdl_count = self.specpdl.len();
        let result = match self.sf_progn_value(tail.cons_cdr()).kinded() {
            Ok(value) => Ok(value),
            Err(FlowKind::Signal(sig)) => match self.dispatch_signal_if_needed(sig) {
                Ok(dispatched) => Err(Flow::signal_boxed(dispatched)),
                Err(ref flow)
                    if let Some(thrown) = flow.as_throw()
                        && thrown.matches_tag(tag) =>
                {
                    Ok(thrown.value)
                }
                Err(flow) => Err(flow),
            },
            Err(FlowKind::Throw(ref thrown)) if thrown.matches_tag(tag) => Ok(thrown.value),
            Err(flow) => Err(Flow::from_kind(flow)),
        };
        self.pop_condition_frame();
        // Catching moves the value out of pinned ThrowData. Carry it through
        // all cleanup so it stays rooted and a cleanup nonlocal exit can
        // replace it, matching GNU's `unbind_to (count, value)`.
        self.unbind_to_with_result(specpdl_count, result)
    }

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    #[doc(hidden)]
    pub fn sf_unwind_protect_value(&mut self, tail: Value) -> EvalResult {
        self.sf_unwind_protect_value_named(unwind_protect_symbol(), tail)
    }

    #[inline(never)]
    #[doc(hidden)]
    pub fn sf_unwind_protect_value_named(&mut self, call_name: SymId, tail: Value) -> EvalResult {
        // GNU eval.c:1461 declares `unwind-protect` with min_args=1.
        // The generic arity check in GNU `eval_sub` (eval.c:2612) runs
        // for every SUBRP including UNEVALLED. Neomacs skips that check
        // for special forms (dispatch_kind != SpecialForm at
        // eval.rs:6599) so each special form validates itself -- see
        // `sf_condition_case_value_named`.
        let nargs = self.value_list_len_or_error(tail)?;
        if nargs < 1 {
            return Err(signal(
                LispCondition::WrongNumberOfArguments,
                vec![Value::from_sym_id(call_name), Value::fixnum(nargs as i64)],
            ));
        }
        let body = tail.cons_car();
        let cleanup_forms = tail.cons_cdr();
        let specpdl_count = self.specpdl.len();
        let lexenv = self.lexenv;
        self.push_specpdl_with(|| SpecBinding::UnwindProtect {
            forms: cleanup_forms,
            lexenv,
            eval_depth: None,
        });
        let result = self.eval_sub(body);
        self.unbind_to_with_result(specpdl_count, result)
    }

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    #[doc(hidden)]
    pub fn sf_condition_case_value(&mut self, tail: Value) -> EvalResult {
        self.sf_condition_case_value_named(condition_case_symbol(), tail)
    }

    #[inline(never)]
    #[doc(hidden)]
    pub fn sf_condition_case_value_named(&mut self, call_name: SymId, tail: Value) -> EvalResult {
        let symbol_mode = self.symbol_mode();
        let nargs = self.value_list_len_or_error(tail)?;
        if nargs < 2 {
            return Err(signal(
                LispCondition::WrongNumberOfArguments,
                vec![Value::from_sym_id(call_name), Value::fixnum(nargs as i64)],
            ));
        }
        let var = self.unwrap_symbol(tail.cons_car());
        let Some(var_id) = var.as_symbol_id(symbol_mode) else {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("symbolp"), var],
            ));
        };
        let rest = tail.cons_cdr();
        if !rest.is_cons() {
            return Err(self.listp_error(tail));
        }
        let body = rest.cons_car();
        let handlers = rest.cons_cdr();

        let mut handlers_vec = Vec::new();
        let mut success_handler_idx: Option<usize> = None;
        let mut cursor = handlers;
        while cursor.is_cons() {
            let handler = cursor.cons_car();
            let handler_index = handlers_vec.len();
            handlers_vec.push(handler);
            cursor = cursor.cons_cdr();
            if handler.is_nil() {
                continue;
            }
            if !handler.is_cons() {
                return Err(signal(
                    "error",
                    vec![Value::string(format!(
                        "Invalid condition handler: {}",
                        super::super::print::print_value(&handler).as_lisp_text()
                    ))],
                ));
            }
            let head = handler.cons_car();
            if !(head.is_symbol(symbol_mode) || head.is_cons()) {
                return Err(signal(
                    "error",
                    vec![Value::string(format!(
                        "Invalid condition handler: {}",
                        super::super::print::print_value(&handler).as_lisp_text()
                    ))],
                ));
            }
            let head_unwrapped = self.unwrap_symbol(head);
            if head_unwrapped.is_symbol_named(":success", symbol_mode) {
                success_handler_idx = Some(handler_index);
            }
        }
        if !cursor.is_nil() {
            return Err(self.listp_error(handlers));
        }

        self.run_condition_case_body(var, var_id, &handlers_vec, success_handler_idx, |ctx| {
            ctx.eval_sub(body)
        })
    }

    #[doc(hidden)]
    pub fn run_condition_case_body(
        &mut self,
        var: Value,
        var_id: SymId,
        handlers_vec: &[Value],
        success_handler_idx: Option<usize>,
        eval_body: impl FnOnce(&mut Self) -> EvalResult,
    ) -> EvalResult {
        let condition_stack_base = self.condition_stack_len();
        for (idx, handler) in handlers_vec.iter().enumerate().rev() {
            if success_handler_idx == Some(idx) || handler.is_nil() {
                continue;
            }
            if !handler.is_cons() {
                continue;
            }
            let conditions = handler.cons_car();
            self.push_condition_frame(ConditionFrame::ConditionCase {
                conditions,
                resume: ResumeTarget::InterpreterConditionCase {
                    handler_index: idx,
                    condition_stack_base,
                },
            });
        }

        match eval_body(self).kinded() {
            Ok(value) => {
                self.truncate_condition_stack(condition_stack_base);
                if let Some(idx) = success_handler_idx {
                    let handler = handlers_vec[idx];
                    let bind_var = !var.is_nil();
                    // GNU eval.c:1676-1685 extends the lexical environment
                    // directly for VAR, even when a special declaration would
                    // make an ordinary let binding dynamic. Both handler kinds
                    // use this same rule.
                    let use_lexical_binding = bind_var && self.lexical_binding();
                    let specpdl_count = self.specpdl.len();
                    if use_lexical_binding {
                        let old_lexenv = self.lexenv;
                        self.push_specpdl_with(|| SpecBinding::LexicalEnv { old_lexenv });
                        let binding = Value::make_cons(Value::from_sym_id(var_id), value);
                        self.lexenv = Value::make_cons(binding, self.lexenv);
                    } else if bind_var && let Err(flow) = self.try_specbind(var_id, value) {
                        return self.unbind_to_with_result(specpdl_count, Err(flow));
                    }
                    let result = self.sf_progn_value(handler.cons_cdr());
                    return self.unbind_to_with_result(specpdl_count, result);
                }
                Ok(value)
            }
            Err(FlowKind::Signal(sig)) => {
                let sig = match self.dispatch_signal_if_needed(sig) {
                    Ok(dispatched) => dispatched,
                    Err(flow) => {
                        self.truncate_condition_stack(condition_stack_base);
                        return Err(flow);
                    }
                };
                self.truncate_condition_stack(condition_stack_base);
                if let Some(ResumeTarget::InterpreterConditionCase {
                    handler_index,
                    condition_stack_base: selected_stack_base,
                }) = sig.selected_resume().clone()
                    && selected_stack_base == condition_stack_base
                {
                    let handler = handlers_vec[handler_index];
                    let bind_var = !var.is_nil();
                    let binding_value = make_signal_binding_value(&sig);
                    // GNU binds a handler VAR lexically regardless of global
                    // or local special declarations (eval.c:1676-1685).
                    let use_lexical_binding = bind_var && self.lexical_binding();

                    let specpdl_count = self.specpdl.len();
                    if use_lexical_binding {
                        // Match GNU: specbind the lexenv, then cons the
                        // binding directly.
                        let old_lexenv = self.lexenv;
                        self.push_specpdl_with(|| SpecBinding::LexicalEnv { old_lexenv });
                        let binding = Value::make_cons(Value::from_sym_id(var_id), binding_value);
                        self.lexenv = Value::make_cons(binding, self.lexenv);
                    } else if bind_var && let Err(flow) = self.try_specbind(var_id, binding_value) {
                        return self.unbind_to_with_result(specpdl_count, Err(flow));
                    }
                    let result = self.sf_progn_value(handler.cons_cdr());
                    return self.unbind_to_with_result(specpdl_count, result);
                }
                Err(Flow::signal_boxed(sig))
            }
            Err(FlowKind::ThreadBlocked(blocked)) => {
                self.truncate_condition_stack(condition_stack_base);
                // The blocking call is the whole body when nothing follows it,
                // so `remaining_forms` is nil. GNU still raises into these
                // handlers at the next reacquire (src/thread.c:141-154). Save
                // them either way. A non-nil list is the forms inside this
                // `condition-case`, or an inner continuation; resume enters
                // only this outermost wrapper.
                Err(Flow::thread_blocked(
                    blocked.blocker,
                    crate::emacs_core::threads::make_thread_condition_case_continuation(
                        var,
                        blocked.remaining_forms,
                        Value::list(handlers_vec.to_vec()),
                        self.lexenv,
                    ),
                ))
            }
            // A shutdown is not a condition: condition-case cannot handle it,
            // matching GNU, where Fkill_emacs exits and no handler ever runs.
            Err(flow @ (FlowKind::Throw(_) | FlowKind::Shutdown(_))) => {
                self.truncate_condition_stack(condition_stack_base);
                Err(Flow::from_kind(flow))
            }
        }
    }

    #[doc(hidden)]
    pub fn resume_thread_condition_case_continuation(
        &mut self,
        var: Value,
        body: Value,
        handlers: Value,
        lexenv: Value,
    ) -> EvalResult {
        let symbol_mode = self.symbol_mode();
        let Some(var_id) = var.as_symbol_id(symbol_mode) else {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("symbolp"), var],
            ));
        };
        let Some(handlers_vec) = list_to_vec(&handlers) else {
            return Err(self.listp_error(handlers));
        };
        let success_handler_idx = handlers_vec.iter().position(|handler| {
            handler.is_cons()
                && self
                    .unwrap_symbol(handler.cons_car())
                    .is_symbol_named(":success", symbol_mode)
        });

        let specpdl_count = self.specpdl.len();
        let old_lexenv = self.lexenv;
        self.push_specpdl_with(|| SpecBinding::LexicalEnv { old_lexenv });
        self.lexenv = lexenv;
        let thread_id = self.threads.current_thread_id();
        let pending = self.threads.take_pending_thread_signal(thread_id);
        let result =
            self.run_condition_case_body(var, var_id, &handlers_vec, success_handler_idx, |ctx| {
                if let Some(flow) = pending {
                    Err(flow)
                } else {
                    ctx.sf_progn_value(body)
                }
            });
        self.unbind_to_with_result(specpdl_count, result)
    }

    #[inline(never)]
    #[doc(hidden)]
    pub fn sf_save_excursion_value(&mut self, tail: Value) -> EvalResult {
        let mut scope = ExcursionScope::enter(self);
        let result = scope.context().sf_progn_value(tail);
        scope.finish(result)
    }

    #[inline(never)]
    #[doc(hidden)]
    pub fn sf_save_current_buffer_value(&mut self, tail: Value) -> EvalResult {
        let mut scope = CurrentBufferScope::enter(self);
        let result = scope.context().sf_progn_value(tail);
        scope.finish(result)
    }

    #[inline(never)]
    #[doc(hidden)]
    pub fn sf_save_restriction_value(&mut self, tail: Value) -> EvalResult {
        let mut scope = RestrictionScope::enter(self);
        let result = scope.context().sf_progn_value(tail);
        scope.finish(result)
    }

    #[doc(hidden)]
    pub fn validate_throw(&self, flow: Flow) -> Flow {
        match flow.kind() {
            FlowRef::Throw(thrown) => {
                if self
                    .matching_catch_resume_with_symbols(&thrown.tag, thrown.symbol_mode())
                    .is_some()
                {
                    flow
                } else {
                    signal(LispCondition::NoCatch, vec![thrown.tag, thrown.value])
                }
            }
            _ => flow,
        }
    }

    #[doc(hidden)]
    pub fn sf_byte_code_literal_value(&mut self, tail: Value) -> EvalResult {
        let vector = self.one_unevalled_arg(byte_code_literal_symbol(), tail)?;
        let Some(items) = vector.as_vector_data() else {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("vectorp"), vector],
            ));
        };

        if items.len() < 4 {
            return Ok(vector);
        }

        let items = items.to_vec();
        crate::emacs_core::builtins::make_byte_code_from_slots(&items)
    }

    #[doc(hidden)]
    pub fn defalias_value(&mut self, sym: Value, def: Value) -> EvalResult {
        let plan =
            builtins::plan_defalias_in_obarray(self.obarray(), &[sym, def], self.symbol_mode())?;
        let builtins::DefaliasPlan { action, result, .. } = plan;
        self.record_load_history_entry(LoadHistoryEntry::function(result, def, self.symbol_mode()));
        self.record_defalias_function_history(result);
        match action {
            builtins::DefaliasAction::SetFunction { symbol, definition } => {
                self.note_macro_expansion_mutation();
                let prev_fn = self.obarray.symbol_function_id(symbol);
                if let Some(prev_fn) = prev_fn
                    && prev_fn != definition
                {
                    self.retire_nmjit_for_fn(prev_fn);
                }
                self.obarray.set_symbol_function_id_for(
                    symbol,
                    definition,
                    neovm_value::symbol::FunctionEpochBump::Defalias,
                );
                crate::emacs_core::eval::keymap_lookup::note_keymap_autoload_function_mutation(
                    &self.obarray,
                    prev_fn,
                    Some(definition),
                    self.symbol_mode(),
                );
            }
            builtins::DefaliasAction::CallHook {
                hook,
                symbol_value,
                definition,
            } => {
                let sym_id = symbol_value.as_symbol_id(self.symbol_mode());
                let prev_fn = sym_id.and_then(|s| self.obarray.symbol_function_id(s));
                self.apply(hook, vec![symbol_value, definition])?;
                let new_fn = sym_id.and_then(|s| self.obarray.symbol_function_id(s));
                if let (Some(_s), Some(old)) = (sym_id, prev_fn)
                    && new_fn != Some(old)
                {
                    self.retire_nmjit_for_fn(old);
                }
                crate::emacs_core::eval::keymap_lookup::note_keymap_autoload_function_mutation(
                    &self.obarray,
                    prev_fn,
                    new_fn,
                    self.symbol_mode(),
                );
            }
        }
        let symbol_mode = self.symbol_mode();
        if let Some(symbol) = result.as_symbol_id(symbol_mode) {
            let definition = self
                .obarray
                .symbol_function_id(symbol)
                .unwrap_or(Value::NIL);
            crate::emacs_core::eval::interactive_registry::sync_interactive_registry_for_symbol_definition(
                &mut self.interactive,
                symbol,
                definition,
                symbol_mode,
            );
        }
        Ok(result)
    }

    /// GNU `defalias` records a `function-history' entry whenever a symbol
    /// that already has a function definition is redefined (`olddef' is
    /// non-nil; src/data.c:983-991).  This drives, among other things, the
    /// `Properties:' line of `apropos' output, so the property must exist on
    /// multiply-defined symbols (e.g. a C/preloaded builtin later redefined
    /// when its `.el' loads).  Must run *before* the new definition is
    /// installed, so the previous definition is still readable.
    #[doc(hidden)]
    pub fn record_defalias_function_history(&mut self, result: Value) {
        let symbol_mode = self.symbol_mode();
        if let Some(symbol) = result.as_symbol_id(symbol_mode) {
            let olddef = self
                .obarray
                .symbol_function_id(symbol)
                .unwrap_or(Value::NIL);
            if !olddef.is_nil() {
                self.add_to_function_history(symbol, olddef);
            }
        }
    }

    /// Port of GNU `add_to_function_history` (`src/data.c:933-968`): push
    /// `(FILE OLDDEF . PAST)` onto SYMBOL's `function-history' property, where
    /// FILE is the file currently being loaded (the trailing string element of
    /// `current-load-list', or nil).  If the property already has a record for
    /// FILE, the stale record is removed first so the history reflects only one
    /// entry per file (so an unload reverts cleanly).
    #[doc(hidden)]
    pub fn add_to_function_history(&mut self, symbol: SymId, olddef: Value) {
        let history_prop = intern("function-history");
        let past = self
            .obarray
            .get_property_id(symbol, history_prop)
            .unwrap_or(Value::NIL);

        // FILE = trailing string element of current-load-list (GNU walks the
        // list looking for an entry whose cdr is nil and car is a string).
        let mut file = Value::NIL;
        let mut tail = self.visible_variable_value_or_nil("current-load-list");
        while tail.is_cons() {
            if tail.cons_cdr().is_nil() && tail.cons_car().is_string() {
                file = tail.cons_car();
            }
            tail = tail.cons_cdr();
        }

        // `(plist-member PAST FILE 'equal)` — find the existing record for FILE.
        if let Some(tem) = Self::plist_member_equal(past, file) {
            if tem == past {
                // New def from the same file as the last change: nothing to do.
                return;
            }
            // Remove the previous info for this file by splicing it out:
            // prev = nthcdr(len(past) - len(tem) - 2, past); (setcdr prev (cdr tem)).
            let past_len = Self::list_length(past);
            let tem_len = Self::list_length(tem);
            let tempos = past_len - tem_len;
            if tempos >= 2 {
                let mut prev = past;
                for _ in 0..(tempos - 2) {
                    prev = prev.cons_cdr();
                }
                if prev.is_cons() {
                    prev.set_cdr(tem.cons_cdr());
                }
            }
        }

        let roots = self.save_specpdl_roots();
        self.push_specpdl_root(past);
        self.push_specpdl_root(olddef);
        let new_history = Value::cons(file, Value::cons(olddef, past));
        self.push_specpdl_root(new_history);
        let _ = self
            .obarray
            .put_property_id(symbol, history_prop, new_history);
        self.restore_specpdl_roots(roots);
    }

    /// `(plist-member PLIST KEY 'equal)` restricted to the key positions
    /// (even indices), returning the tail starting at the matching key.
    #[doc(hidden)]
    pub fn plist_member_equal(plist: Value, key: Value) -> Option<Value> {
        let mut tail = plist;
        while tail.is_cons() {
            if equal_value(&tail.cons_car(), &key, 0) {
                return Some(tail);
            }
            // Advance two cells (key, value).
            let cdr = tail.cons_cdr();
            if !cdr.is_cons() {
                break;
            }
            tail = cdr.cons_cdr();
        }
        None
    }

    #[doc(hidden)]
    pub fn list_length(list: Value) -> i64 {
        let mut n = 0;
        let mut tail = list;
        while tail.is_cons() {
            n += 1;
            tail = tail.cons_cdr();
        }
        n
    }

    #[doc(hidden)]
    pub fn current_load_list_is_file_context(current_load_list: Value) -> bool {
        let mut tail = current_load_list;
        while tail.is_cons() {
            if tail.cons_cdr().is_nil() && tail.cons_car().is_string() {
                return true;
            }
            tail = tail.cons_cdr();
        }
        false
    }

    #[doc(hidden)]
    pub fn record_load_history_entry(&mut self, entry: LoadHistoryEntry) {
        // GNU `defalias` omits autoload definitions while constructing a dump:
        // those entries are bootstrap implementation detail and otherwise add
        // substantial dead weight to the persisted load history.  Runtime
        // package autoload files have dump-mode=nil and remain observable.
        if entry.is_autoload_definition()
            && self.visible_variable_value_or_nil("dump-mode").is_truthy()
        {
            return;
        }
        let dedup = entry.should_deduplicate();
        let entry = entry.into_lisp_value();
        let current_load_list = self.visible_variable_value_or_nil("current-load-list");
        // GNU Frequire (fns.c) computes `from_file = load_in_progress` first
        // and only falls back to walking Vcurrent_load_list for the last
        // string element when no load is running (eval-buffer of a file).
        // During a load, `load-in-progress` is specbound t exactly while
        // `current-load-list` is bound to (filename), so the truthy check is
        // an O(1) equivalent of the walk. Without it, every recorded entry
        // re-walked the whole accumulated list — O(n^2) across a file with n
        // definitions (measured ~20% of the load of an 8000-form autoload
        // file, GNU LOADHIST_ATTACH is an unconditional O(1) prepend).
        let in_file_context = self
            .visible_variable_value_or_nil("load-in-progress")
            .is_truthy()
            || Self::current_load_list_is_file_context(current_load_list);
        if !in_file_context {
            return;
        }

        if dedup {
            let mut cursor = current_load_list;
            while cursor.is_cons() {
                if equal_value(&cursor.cons_car(), &entry, 0) {
                    return;
                }
                cursor = cursor.cons_cdr();
            }
        }

        let roots = self.save_specpdl_roots();
        self.push_specpdl_root(current_load_list);
        self.push_specpdl_root(entry);
        self.set_variable("current-load-list", Value::cons(entry, current_load_list));
        self.restore_specpdl_roots(roots);
    }

    #[tracing::instrument(level = "info", skip(self, subfeatures))]
    #[doc(hidden)]
    pub fn provide_value(&mut self, feature: Value, subfeatures: Option<Value>) -> EvalResult {
        self.note_macro_expansion_mutation();
        let mode = self.symbol_mode();
        let features = &mut self.features;
        let owner = &mut self.owner;
        // SAFETY: provide_value_in_state only publishes feature values and
        // properties. Its Lisp after-load hooks run below, after this loan;
        // no canonical function/debugger metadata or storage identity changes.
        unsafe {
            self.obarray.with_legacy_value_write(|obarray| {
                let mut vars = VariableStore::new(obarray, Some(owner));
                provide_value_in_state(&mut vars, features, feature, subfeatures, mode)
            })
        }?;
        self.record_load_history_entry(LoadHistoryEntry::ProvidedFeature(feature));
        // GNU Emacs Fprovide (fns.c): after adding the feature, run any
        // load-hooks registered in `after-load-alist`.
        //   tem = Fassq(feature, Vafter_load_alist);
        //   if (CONSP(tem))  Fmapc(Qfuncall, XCDR(tem));
        //
        // GNU Emacs Fprovide: (mapc #'funcall (cdr (assq feature after-load-alist)))
        // Does NOT clear load-file-name — the delayed-func from eval-after-load
        // defers to after-load-functions when load-file-name is set, and
        // do-after-load-evaluation fires those hooks after the file finishes loading.
        self.run_after_load_hooks_for_feature(feature)?;
        Ok(feature)
    }

    /// Run `after-load-alist` callbacks for FEATURE, mirroring GNU's
    /// `Fprovide` behavior: `(mapc #'funcall (cdr (assq feature after-load-alist)))`.
    #[doc(hidden)]
    pub fn run_after_load_hooks_for_feature(&mut self, feature: Value) -> Result<(), Flow> {
        let after_load_alist = self
            .builtin_var_value_by_name("after-load-alist")
            .unwrap_or(Value::NIL);
        if after_load_alist.is_nil() {
            return Ok(());
        }
        // Walk after-load-alist looking for an entry whose car `eq` FEATURE.
        let entry = {
            let mut cursor = after_load_alist;
            let mut found = Value::NIL;
            while cursor.is_cons() {
                let pair_car = cursor.cons_car();
                let pair_cdr = cursor.cons_cdr();
                if pair_car.is_cons() {
                    let inner_pair_car = pair_car.cons_car();
                    if eq_value_swp(&inner_pair_car, &feature, self.symbols_with_pos_enabled) {
                        found = pair_car;
                        break;
                    }
                }
                cursor = pair_cdr;
            }
            found
        };
        if entry.is_nil() {
            return Ok(());
        }
        // entry is (FEATURE callback1 callback2 ...).
        // Call funcall on each callback in the cdr.
        // A callback can delete this entry from after-load-alist (its only
        // root) and trigger GC; root the entry for the walk, plus the moving
        // cursor in an updatable slot so even a mid-chain setcdr cannot free
        // the remainder we still read (marking is transitive from the
        // cursor, matching GNU's conservatively scanned tail local).
        let root_scope = self.save_specpdl_roots();
        self.push_specpdl_root(entry);
        let cursor_slot = self.push_specpdl_root_slot(Value::NIL);
        let callbacks = entry.cons_cdr();
        let mut cursor = callbacks;
        let result = loop {
            if !cursor.is_cons() {
                break Ok(());
            }
            self.set_specpdl_root_slot(&cursor_slot, cursor);
            let pair_car = cursor.cons_car();
            let pair_cdr = cursor.cons_cdr();
            let callback = pair_car;
            if let Err(err) = self.apply(callback, vec![]) {
                break Err(err);
            }
            cursor = pair_cdr;
        };
        self.restore_specpdl_roots(root_scope);
        result
    }

    /// GNU `Frequire`. The body runs under the World turn (B9 Part 2): it
    /// pushes the World-wide `require_stack` and loads.
    #[doc(hidden)]
    pub fn require_value(
        &mut self,
        feature: Value,
        filename: Option<Value>,
        noerror: Option<Value>,
    ) -> EvalResult {
        self.with_load_turn(|eval, turn| eval.require_in_turn(turn, feature, filename, noerror))
    }

    #[tracing::instrument(name = "require_value", level = "info", skip(self, turn), err(Debug))]
    fn require_in_turn(
        &mut self,
        turn: super::LoadTurn<'_>,
        feature: Value,
        filename: Option<Value>,
        noerror: Option<Value>,
    ) -> EvalResult {
        let feature_name = super::super::builtins::symbols::symbol_id(&feature, self.symbol_mode())
            .map(|sid| resolve_sym(sid).to_string());
        let filename_str = filename.as_ref().and_then(|v| {
            v.as_lisp_string()
                .map(|ls| neovm_value::emacs_char::to_utf8_lossy(ls.as_bytes()))
        });
        let symbol_mode = self.symbol_mode();
        match plan_require_in_state(
            VariableView::new(&self.obarray, &self.owner),
            self.edit.buffers.current_buffer(),
            &mut self.features,
            &*self.require_stack,
            feature,
            filename,
            noerror,
            symbol_mode,
        ) {
            Err(e) => {
                let rendered = crate::emacs_core::print::diagnostic_flow(&e);
                tracing::error!(
                    feature = ?feature_name,
                    filename = ?filename_str,
                    "require plan failed: {}", rendered
                );
                return Err(e);
            }
            Ok(plan) => {
                self.record_load_history_entry(LoadHistoryEntry::RequiredFeature(feature));
                match plan {
                    RequirePlan::Return(value) => Ok(value),
                    RequirePlan::Load {
                        sym_id,
                        name,
                        requested,
                        found,
                        path,
                        missing_file,
                    } => {
                        // The nesting entry rides the specpdl (GNU fns.c
                        // Frequire: record_unwind_protect (require_unwind,
                        // ...)), so a panic contained at a module/JIT
                        // boundary inside the load pops it via the boundary
                        // unwind instead of leaking a spurious "Recursive
                        // require" entry.
                        let spec_entry = self.specpdl.len();
                        let saved = (*self.require_stack).clone();
                        self.push_specpdl_with(|| SpecBinding::RequireStack { saved });
                        self.require_stack.push(sym_id);
                        let result =
                            super::super::autoload::with_implicit_load_state(self, |eval| {
                                // GNU's `Frequire` calls `Fload` with the
                                // bare feature name, so the loader sees a
                                // REQUESTED name distinct from what `openp`
                                // found (`src/fns.c`).  Passing only the
                                // resolved path collapsed the two and made
                                // `load-history`/`preloaded-file-list` record
                                // an absolute path under `purify-flag`, where
                                // GNU records "rx"/"rx.elc".
                                super::super::load::load_file_with_requested_and_found_options(
                                    eval,
                                    turn,
                                    &path,
                                    &requested,
                                    &found,
                                    super::super::load::LoadOptions::implicit_dependency(
                                        missing_file,
                                    ),
                                )
                                .map_err(neovm_value::error::flow_from_eval_error)?;
                                eval.refresh_features_from_variable();
                                finish_require_in_state(&eval.features, sym_id, &name, Some(&path))
                                    .map(|_| feature)
                            });
                        let result = self.unbind_to_with_result(spec_entry, result);
                        if let Err(ref e) = result
                            && !self.flow_has_active_handler(e)
                        {
                            let noerror_val =
                                noerror.as_ref().map(|v| !v.is_nil()).unwrap_or(false);
                            let path_str = path.display().to_string();
                            let rendered = crate::emacs_core::print::diagnostic_flow(e);
                            tracing::error!(
                                feature_name = ?feature_name,
                                path = %path_str,
                                noerror = noerror_val,
                                "require failed: {}", rendered
                            );
                        }
                        result
                    }
                }
            }
        }
    }

    #[doc(hidden)]
    pub fn flow_has_active_handler(&self, flow: &Flow) -> bool {
        match flow.kind() {
            FlowRef::Signal(sig) => self.has_active_condition_handler_for_signal(sig),
            FlowRef::Throw(thrown) => self
                .matching_catch_resume_with_symbols(&thrown.tag, thrown.symbol_mode())
                .is_some(),
            // Nothing handles a shutdown; it unwinds to the process boundary.
            FlowRef::ThreadBlocked(_) | FlowRef::Shutdown(_) => false,
        }
    }
}
