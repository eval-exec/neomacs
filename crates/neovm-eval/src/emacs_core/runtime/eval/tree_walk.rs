//! GNU `eval_sub` and its cons-form dispatch: the tree-walking interpreter's
//! per-form path, moved out of `eval/mod.rs` unchanged so it can be worked on
//! without the parent module's line ceiling.

use super::*;
use crate::emacs_core::bytecode::value_api::TaggedValueBytecodeExt;

/// Fixed subrs evaluate and dispatch every physical GNU slot. Backtraces
/// expose the original raw count; MANY instead exposes the number visited.
#[derive(Clone, Copy)]
enum SubrArgEvaluation {
    FixedSubr { max_args: usize },
    Many,
}

impl SubrArgEvaluation {
    #[inline]
    fn subr(max_args: Option<u16>) -> Self {
        match max_args {
            Some(max) if max <= 8 => Self::FixedSubr {
                max_args: usize::from(max),
            },
            _ => Self::Many,
        }
    }
}

impl Context {
    // STACK PROBES.  `eval_sub` probes the native stack for every cons form
    // (`maybe_grow_eval_stack`, at the depths it samples).  The call sites in
    // `eval_sub_cons_dispatch` run at that same `self.depth` -- argument
    // evaluation is balanced and special forms restore their depth -- so a
    // second probe there would give the same answer and only cost its frame.
    // What they give up is margin: a callee starts with the red zone less the
    // `eval_sub` closure and dispatch frames (under 1 KiB in release, a few
    // KiB unoptimized).  Interpreted bodies still probe here, and byte-code in
    // `Vm::execute_from_stack_args`.

    #[doc(hidden)]
    pub fn eval_lambda_body_value(&mut self, body: Value) -> EvalResult {
        let depth = self.depth;
        if depth < STACK_GROWTH_PROBE_START_DEPTH
            || !depth.is_multiple_of(STACK_GROWTH_PROBE_INTERVAL)
        {
            return self.eval_lambda_body_forms(body);
        }
        self.eval_lambda_body_value_probing(body)
    }

    /// [`Self::eval_lambda_body_value`] at a depth that probes the native
    /// stack, where it may grow.
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub fn eval_lambda_body_value_probing(&mut self, body: Value) -> EvalResult {
        super::native_stack::maybe_grow_tracking_jit_limit(
            self,
            Context::jit_stack_limit_mut,
            Context::native_stack_probe_mut,
            EVAL_STACK_RED_ZONE,
            EVAL_STACK_SEGMENT,
            |ctx| ctx.eval_lambda_body_forms(body),
        )
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn eval_lambda_body_forms(&mut self, body: Value) -> EvalResult {
        // GNU `funcall_lambda` evaluates the body with `Fprogn`
        // (eval.c:3448-3455, 433-446): the body is a sequence owner, the
        // rest is read BEFORE the form runs, and the saved continuation is a
        // Lisp_Object in the C frame that stays visible to GC while the form
        // runs.  The traced slot is that visibility for a precise GC; an
        // improper tail ends the loop without a signal.
        let temp_scope = self.save_sequence_temp_roots();
        let continuation = self.push_saved_continuation(body);
        let result = (|| {
            let mut cursor = body;
            let mut last = Value::NIL;
            while cursor.is_cons() {
                let form = cursor.cons_car();
                let rest = cursor.cons_cdr();
                self.set_saved_continuation(continuation, rest);
                cursor = rest;
                match self.eval_sub(form).kinded() {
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

    /// Evaluate a runtime Value form, matching GNU Emacs's `eval_sub` in eval.c.
    ///
    /// Dispatch order (matching GNU eval.c:2585-2766):
    /// 1. Symbol → lexenv lookup or symbol-value
    /// 2. Non-cons → self-evaluating (return as-is)
    /// 3. Cons → special form / macro / function call
    #[inline(never)]
    pub fn eval_sub(&mut self, form: Value) -> EvalResult {
        debug_assert!(
            !self.quit_requested.is_idle_in_read_char(),
            "eval_sub entered while Main is marked idle in read_char (#18052 S4)"
        );
        debug_assert!(
            !self.is_native_main_job_forbidding_lisp(),
            "production NativeMainJob must never evaluate Lisp (#21549 Condition 4)"
        );
        crate::emacs_core::subr::leaf::debug_assert_no_leaf_active!("eval");
        match self.try_eval_atom_undispatched(form) {
            Some(result) => self.dispatch_signal_result_if_needed(result),
            None => self.eval_cons_dispatch(form),
        }
    }

    /// Shared NO_GC/NO_LISP/NO_PARK atom lookup, without signal delivery.
    /// GNU eval.c:2585-2599 checks symbols/lexical bindings before self-eval;
    /// data.c:1645-1661 constructs the unbound-variable signal after lookup.
    /// Cons forms refuse before symbol projection. SymbolMode::unwrap never
    /// turns a cons into another kind, so the common cons path skips it.
    #[inline(always)]
    pub(super) fn try_eval_atom_undispatched(&self, form: Value) -> Option<EvalResult> {
        if form.is_cons() {
            return None;
        }
        if form.is_nil() {
            return Some(Ok(self.eval_nil_constant_fast()));
        }
        #[cfg(debug_assertions)]
        let collections_before_lookup = self.tagged_heap.gc_collections();
        let form_unwrapped = self.unwrap_symbol(form);
        // Enabled positioned wrappers project to bare symbols; disabled
        // wrappers remain self-evaluating objects. No callback changes the
        // policy between this projection and the symbol test.
        let result = Some(match form_unwrapped.as_bare_symbol_id() {
            Some(sym_id) => self.eval_symbol_by_id(sym_id),
            None => Ok(form_unwrapped),
        });
        #[cfg(debug_assertions)]
        debug_assert_eq!(
            self.tagged_heap.gc_collections(),
            collections_before_lookup,
            "atom lookup must not collect before its traversal cursor is rooted",
        );
        result
    }

    /// Keep the source cursor local across successful atom evaluation. The
    /// lookup contract above excludes every collection/owner-park boundary.
    /// Before arbitrary Lisp or error delivery, publish CURRENT for a fixed
    /// subr or the already-frozen NEXT for MANY/Lambda, as the caller supplies.
    #[inline(always)]
    fn eval_call_arg(&mut self, form: Value, cursor_slot: usize, cursor: Value) -> EvalResult {
        crate::emacs_core::subr::leaf::debug_assert_no_leaf_active!("eval");
        match self.try_eval_atom_undispatched(form) {
            Some(Ok(value)) => Ok(value),
            Some(Err(flow)) => {
                // GNU eval.c:1965-1975 runs the signal hook before handling.
                // Hook/debugger Lisp can mutate source and collect even though
                // the variable lookup itself did neither.
                self.bc_buf[cursor_slot] = cursor;
                self.dispatch_signal_flow_cold(flow)
            }
            None => {
                self.bc_buf[cursor_slot] = cursor;
                self.eval_cons_dispatch(form)
            }
        }
    }

    /// The cons-form entry: GNU `eval_sub`'s depth count and the depth-sampled
    /// stack probe around the one cons dispatcher.
    #[inline(always)]
    #[doc(hidden)]
    pub fn eval_cons_dispatch(&mut self, form: Value) -> EvalResult {
        self.enter_interpreted_eval_depth()?;

        // The depth-sampled stack probe is the rare arm; the wrapper it
        // enters measures the remaining stack and adapts its reserve to the
        // stack consumed since the previous sample.
        let depth = self.depth;
        let result = if depth < STACK_GROWTH_PROBE_START_DEPTH
            || !depth.is_multiple_of(STACK_GROWTH_PROBE_INTERVAL)
        {
            self.eval_cons_form(form)
        } else {
            self.eval_cons_form_probing(form)
        };
        self.depth -= 1;
        result
    }

    /// [`Self::eval_cons_form`] at a depth that probes the native stack, where
    /// it may grow.
    #[inline(never)]
    #[doc(hidden)]
    pub fn eval_cons_form_probing(&mut self, form: Value) -> EvalResult {
        super::native_stack::maybe_grow_tracking_jit_limit(
            self,
            Context::jit_stack_limit_mut,
            Context::native_stack_probe_mut,
            EVAL_STACK_RED_ZONE,
            EVAL_STACK_SEGMENT,
            |ctx| ctx.eval_cons_form(form),
        )
    }

    /// GNU `maybe_gc` inside `eval_sub`, with FORM rooted for the collection
    /// (GNU's conservative scan sees it on the C stack).  Out of line so the
    /// per-form path carries only the predicate.
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub fn collect_at_eval_safe_point(&mut self, form: Value) -> Result<(), Flow> {
        let specpdl_root_scope = self.save_specpdl_roots();
        self.push_specpdl_root(form);
        let result = self.gc_collect_from_current_roots_flow();
        self.restore_specpdl_roots(specpdl_root_scope);
        result
    }

    /// GNU's `max_lisp_eval_depth` -- the `DEFVAR_INT` cell (`src/eval.c:4405`)
    /// that `eval_sub` dereferences on every entry (`src/eval.c:2585`).
    ///
    /// `self.max_depth` is this port's cache of that cell, kept fresh on write
    /// by [`Self::sync_cached_runtime_binding_by_id`]. A cache has no swap-in,
    /// though, so it is only GNU's cell while nothing has localised the name;
    /// `lisp/eshell/esh-mode.el` localises it deliberately. When the symbol IS
    /// localized the read names the buffer, exactly as GNU's swapped-in cell
    /// does (ledger 196). The gate is one `Vec` index and one flag byte, on a
    /// path that then dispatches a whole form.
    #[inline]
    #[doc(hidden)]
    pub fn current_max_lisp_eval_depth(&self) -> Option<i64> {
        if !self.obarray.is_localized(max_lisp_eval_depth_symbol()) {
            return None;
        }
        self.variables()
            .value_in_buffer_by_name(self.edit.buffers.current_buffer(), "max-lisp-eval-depth")
            .and_then(|value| value.as_fixnum())
    }

    /// GNU `eval_sub` (`src/eval.c:2585`): `lisp_eval_depth++` and one
    /// compare against `max_lisp_eval_depth` on the common path; the
    /// localized cell, the cache refresh and the signal are the cold tail.
    #[inline(always)]
    #[doc(hidden)]
    pub fn enter_interpreted_eval_depth(&mut self) -> Result<(), Flow> {
        self.depth += 1;
        // `max_lisp_eval_depth_localized` stands in for the per-call symbol
        // lookup: it is set the one time the variable is made buffer-local.
        if self.depth <= self.max_depth && !self.obarray.max_lisp_eval_depth_localized() {
            return Ok(());
        }
        self.enter_interpreted_eval_depth_slow()
    }

    /// The tail of [`Self::enter_interpreted_eval_depth`]: `depth` is already
    /// counted; decide against the localized or refreshed limit, undoing the
    /// count when the nesting signal fires.
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub fn enter_interpreted_eval_depth_slow(&mut self) -> Result<(), Flow> {
        if let Some(raw_limit) = self.current_max_lisp_eval_depth() {
            // GNU raises a limit below 100 before it signals
            // (`src/eval.c:2604-2608`) so a handler has room to run, and the
            // raise is visible through the variable afterwards.  Mirror that
            // cell write through the current (buffer-local) binding.
            if self.depth as i64 > raw_limit.max(100) {
                let overflow_depth = self.depth as i64;
                return Err(self.finish_lisp_depth_overflow(signal(
                    "excessive-lisp-nesting",
                    vec![Value::fixnum(overflow_depth)],
                )));
            }
            if raw_limit < 100 && self.depth as i64 > raw_limit {
                self.raise_lisp_eval_depth_floor();
            }
            return Ok(());
        }
        // Refresh the cached limit by SYMBOL, not by name: `symbol_value`
        // interns its `&str` on every call, and this runs whenever the depth
        // passes the cached limit -- which is every entry once Lisp raises
        // `max-lisp-eval-depth`, not the rare event the shape suggests.
        if self.depth > self.max_depth
            && let Some(v) = self.builtin_var_value(max_lisp_eval_depth_symbol())
            && let Some(n) = v.as_fixnum()
        {
            let new_max = n.max(100) as usize;
            if new_max != self.max_depth {
                self.max_depth = new_max;
            }
            if n < 100 {
                // Same GNU cell write for the global/dynamic binding.
                self.raise_lisp_eval_depth_floor();
            }
        }
        if self.depth > self.max_depth {
            let overflow_depth = self.depth as i64;
            return Err(self.finish_lisp_depth_overflow(signal(
                "excessive-lisp-nesting",
                vec![Value::fixnum(overflow_depth)],
            )));
        }
        Ok(())
    }

    /// GNU's `if (max_lisp_eval_depth < 100) max_lisp_eval_depth = 100;`
    /// (`src/eval.c:2604-2608`) writes the `DEFVAR_INT` cell, so the raised
    /// value stays visible through the variable's current binding after a
    /// failed nesting attempt.  The cell can never be a constant, so a
    /// rejected write can only mean the surrounding unwind is already in
    /// progress; the nesting signal then reports the failure as GNU does.
    ///
    /// The condition must read the cell, not the evaluator caches:
    /// `sync_cached_runtime_binding_by_id` clamps `max_depth` to 100
    /// (`src/eval.c:2604`), so a binding of 99 leaves the cache at 100 and
    /// the cache cannot tell that the variable still holds 99.
    ///
    /// Cold and out of line on purpose: the callers sit inside
    /// `#[inline(always)]` depth checks on the call paths, and inlining this
    /// binding lookup would move run_loop's frame size and register pressure.
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub fn raise_lisp_eval_depth_floor(&mut self) {
        let current = if self.obarray.is_localized(max_lisp_eval_depth_symbol()) {
            self.variables()
                .value_in_buffer_by_name(self.edit.buffers.current_buffer(), "max-lisp-eval-depth")
                .and_then(|value| value.as_fixnum())
        } else {
            self.builtin_var_value(max_lisp_eval_depth_symbol())
                .and_then(|value| value.as_fixnum())
        };
        if current.is_some_and(|limit| limit < 100) {
            let _ = self
                .try_set_runtime_binding_by_id(max_lisp_eval_depth_symbol(), Value::fixnum(100));
        }
    }

    /// Frames GNU's `lisp_eval_depth` has left before `max-lisp-eval-depth`
    /// (the current binding, floor 100 as `signal_or_quit`'s raise would make
    /// it): the owner-local VM's frame budget (phase 4). Its frames stand
    /// where a `Bcall` would have incremented the counter, so the VM caps
    /// its arena depth here and escapes at the limit, and the serial side
    /// signals `excessive-lisp-nesting` with GNU's datum.
    #[doc(hidden)]
    pub fn lisp_eval_depth_room(&mut self) -> usize {
        let limit = match self.current_max_lisp_eval_depth() {
            Some(raw) => raw.max(100),
            None => match self
                .builtin_var_value(max_lisp_eval_depth_symbol())
                .and_then(|value| value.as_fixnum())
            {
                Some(n) => {
                    let n = n.max(100);
                    self.max_depth = n as usize;
                    n
                }
                None => self.max_depth as i64,
            },
        };
        usize::try_from(limit)
            .unwrap_or(0)
            .saturating_sub(self.depth)
    }

    /// Run `f` with `lisp_eval_depth` raised by `extra`: the owner-local VM
    /// frames below an escape (phase 4), which the serial side's `funcall`
    /// then counts from, so a nested `excessive-lisp-nesting` carries the
    /// depth GNU's `Bcall` chain would have reached.
    #[doc(hidden)]
    pub fn with_lisp_eval_depth_offset<R>(
        &mut self,
        extra: usize,
        f: impl FnOnce(&mut Self) -> R,
    ) -> R {
        self.depth += extra;
        let result = f(self);
        self.depth -= extra;
        result
    }

    /// GNU `eval_sub`'s cons path in one frame: quit/GC, the backtrace frame,
    /// the debug-on-next-call arm, one head classification and one match.
    ///
    /// Everything below the literal test follows GNU's dispatch order
    /// (eval.c:2585-2766).  The full resolution (overrides, aliases,
    /// autoloads, aliased special forms, macros, callable validation and the
    /// generic call) lives out of line in [`Self::eval_cons_slow`]: it is the
    /// rare arm, and the hot dispatcher should not carry its body.
    #[doc(hidden)]
    pub fn eval_cons_form(&mut self, form: Value) -> EvalResult {
        // GNU eval.c:2600-2602: `maybe_quit` and `maybe_gc` run before the
        // frame is recorded, exactly at the point `eval_sub` runs them.
        self.maybe_quit_before_gc()?;
        if self.gc_safe_point_exact_should_collect() {
            self.collect_at_eval_safe_point(form)?;
        }

        // GNU eval.c:2583-2585 records an UNEVALLED backtrace frame on every
        // `eval_sub` cons-form evaluation.  The frame starts in UNEVALLED
        // shape holding the surface function symbol and the raw argument-form
        // cons list, then transitions to EVALD in place via
        // `set_backtrace_args` once arguments have been evaluated
        // (eval.c:2638, 2660, 3299).  Special forms leave the frame UNEVALLED
        // throughout.
        let original_fun = self.unwrap_symbol(form.cons_car());
        let original_args = form.cons_cdr();
        let outer_bt_count = self.specpdl.len();
        let stack_base = self.bc_buf.len();
        self.push_unevalled_form_frame(original_fun, original_args);
        // GNU eval.c:2601-2602, immediately after `record_in_backtrace` and
        // before any dispatch: `if (debug_on_next_call) do_debug_on_call (Qt,
        // count)`.  Taking the arm IS the disarm (see `debug_on_call`), and
        // the same call flags this frame's `debug_on_exit`.  A failing arm
        // still retires the frame through the one exit below.
        if let Some(arm) = self.take_debug_on_call_arm(DebugOnCallCode::EvalForm)
            && let Err(flow) = self.do_debug_on_call(arm)
        {
            let result = self.dispatch_signal_result_if_needed(Err(flow));
            return self.retire_cons_frame(outer_bt_count, stack_base, result);
        }

        // GNU eval.c:2604-2605: read the function cell once, then classify it
        // once.  Everything the head decides -- whether it is an
        // evaluator-internal literal form, what its function cell holds, and
        // what dispatch does with that cell -- depends only on the symbol and
        // the function epoch, so the epoch cache answers the repeat
        // evaluations (a form is evaluated 32.5 times on average on
        // magit-status).  `symbol_mode` is read here, after the debug arm, at
        // the same point the dispatcher always read it.
        let symbol_mode = self.symbol_mode();
        let dispatch_result: EvalResult = 'dispatch: {
            let sym_id = original_fun.as_symbol_id(symbol_mode);
            // The cache is bypassed entirely while compiler function
            // overrides are active, exactly as the direct resolution below
            // was.
            let overrides_active = self.compiler_function_overrides_active();
            let head: Option<FormHead> = match sym_id {
                Some(sym_id) if !overrides_active => {
                    let epoch = self.obarray.function_epoch();
                    Some(match self.form_head_cache.find(sym_id, epoch) {
                        Some(head) => head,
                        None => {
                            let func = self.obarray.symbol_function_id(sym_id);
                            let head = FormHead::classify(sym_id, func);
                            self.form_head_cache.push(sym_id, epoch, head);
                            head
                        }
                    })
                }
                _ => None,
            };

            // Keep only evaluator-internal literal forms on the
            // pre-resolution fast path.  GNU decides public special-form
            // dispatch from the function cell's UNEVALLED subr, so
            // user-visible special forms flow through the resolved subr
            // surface below.  With overrides active there is no cached head,
            // so the two literal heads are tested directly.
            if let Some(sym_id) = sym_id
                && head.map_or_else(
                    || sym_id == lambda_symbol() || sym_id == byte_code_literal_symbol(),
                    |head| head.literal_head,
                )
                && let Some(result) = self.try_special_form_value_id(sym_id, original_args)
            {
                break 'dispatch result;
            }

            let prefetched_cell = head.and_then(|head| head.func);
            if let Some(head_sym) = sym_id
                && let Some(head) = head
                && let Some(func) = head.func
            {
                match head.dispatch {
                    EvalDispatch::Special(kind) => {
                        // GNU eval.c:2624: `list_length (args_left)` runs for
                        // every SUBRP, UNEVALLED ones included, before the
                        // dispatch.  The frame stays UNEVALLED
                        // (eval.c:2618-2619).
                        if list_length(&original_args).is_none() {
                            break 'dispatch Err(self.listp_error(original_args));
                        }
                        break 'dispatch self.run_special_form_in_frame(
                            kind.0,
                            head_sym,
                            original_args,
                        );
                    }
                    EvalDispatch::Call(CallTarget::Primitive(call)) => {
                        // GNU eval.c:2606-2614: the arity check against the
                        // raw argument count, signalling with the surface
                        // symbol, before any argument is evaluated.
                        let numargs = match list_length(&original_args) {
                            Some(n) => n,
                            None => break 'dispatch Err(self.listp_error(original_args)),
                        };
                        if numargs < call.min_args as usize
                            || call.max_args.is_some_and(|m| numargs > m as usize)
                        {
                            break 'dispatch Err(signal(
                                LispCondition::WrongNumberOfArguments,
                                vec![original_fun, Value::fixnum(numargs as i64)],
                            ));
                        }
                        // The builtin histogram counted each interpreted call
                        // of a `&rest` builtin when the slow path resolved it.
                        #[cfg(feature = "vm-profile")]
                        if let Some(id) = func.as_subr_id() {
                            crate::emacs_core::bytecode::vm::vm_profile::bump_subr(id);
                        }
                        let first_arg = self.bc_buf.len() + 1;
                        let nargs = match self.eval_subr_call_args_onto_stack_counted(
                            original_args,
                            numargs,
                            SubrArgEvaluation::subr(call.max_args),
                            outer_bt_count,
                        ) {
                            Ok(nargs) => nargs,
                            Err(flow) => break 'dispatch Err(flow),
                        };
                        break 'dispatch self.dispatch_subr_fn_from_bc_stack(
                            call.function,
                            first_arg,
                            nargs,
                        );
                    }
                    EvalDispatch::Call(CallTarget::Bytecode) => {
                        // Byte-code keeps its order: the dump stub is
                        // materialized before any argument is evaluated, and
                        // at dispatch rather than at classification.
                        let Some(bc_data) = func.get_bytecode_data() else {
                            break 'dispatch self.eval_cons_slow(
                                original_fun,
                                original_args,
                                outer_bt_count,
                                symbol_mode,
                                sym_id,
                                prefetched_cell,
                            );
                        };
                        let nargs = match self.value_list_len_or_error(original_args) {
                            Ok(nargs) => nargs,
                            Err(flow) => break 'dispatch Err(flow),
                        };
                        if let Err(flow) = self.eval_lambda_call_args_onto_stack(
                            func,
                            original_args,
                            nargs,
                            outer_bt_count,
                        ) {
                            break 'dispatch Err(flow);
                        }
                        let first_arg = self.bc_buf.len() - nargs;
                        break 'dispatch self
                            .execute_bytecode_call_from_stack(bc_data, first_arg, nargs, func);
                    }
                    EvalDispatch::Call(CallTarget::InterpretedClosure) => {
                        let nargs = match self.value_list_len_or_error(original_args) {
                            Ok(nargs) => nargs,
                            Err(flow) => break 'dispatch Err(flow),
                        };
                        if let Err(flow) = self.eval_lambda_call_args_onto_stack(
                            func,
                            original_args,
                            nargs,
                            outer_bt_count,
                        ) {
                            break 'dispatch Err(flow);
                        }
                        // What the full resolution reaches for a `Lambda`
                        // cell: `funcall_general_untraced`'s Lambda arm is
                        // `apply_lambda`, with no frame of its own and no
                        // debug-on-call.
                        let first_arg = self.bc_buf.len() - nargs;
                        break 'dispatch self.apply_closure_from_bc_stack(func, first_arg, nargs);
                    }
                    _ => {}
                }
            }

            self.eval_cons_slow(
                original_fun,
                original_args,
                outer_bt_count,
                symbol_mode,
                sym_id,
                prefetched_cell,
            )
        };
        let result = self.dispatch_signal_result_if_needed(dispatch_result);
        self.retire_cons_frame(outer_bt_count, stack_base, result)
    }

    /// Retire the cons form's frame: record the call's arguments as the
    /// sequence's temporary roots (`record_sequence_call_roots`), pop the
    /// frame (`unbind_to`), and drop the function and arguments the call
    /// parked on the operand stack (`eval_sub_cons_dispatch`) -- reading the
    /// frame once.  The common shape, the form's own `Backtrace` alone above
    /// COUNT with no debug-on-exit and arguments that are either unevaluated
    /// or an operand-stack span (neither owns an out-of-line copy), is
    /// exactly those three steps' trivial arms; every other shape takes them
    /// as they are.
    #[inline(always)]
    #[doc(hidden)]
    pub fn retire_cons_frame(
        &mut self,
        count: usize,
        stack_base: usize,
        result: EvalResult,
    ) -> EvalResult {
        if self.specpdl.len() == count + 1
            && let Some(SpecBinding::Backtrace {
                args,
                debug_on_exit: false,
                ..
            }) = self.specpdl.last()
        {
            let args = *args;
            let span = args.as_bc_stack_span();
            if span.is_some() || args.is_unevalled() {
                if let Some(span) = span
                    && let Some(&frame) = self.sequence_temp_root_frames.last()
                {
                    let start = span.start();
                    let end = start.saturating_add(span.len());
                    self.publish_bc_span_call_roots(frame.call_base, start, end);
                }
                // SAFETY: the top entry is a `Backtrace` without
                // debug-on-exit whose arguments own no
                // `backtrace_args_stack` slot -- `unbind_to`'s trivial pop,
                // whose release step has nothing to release here.
                unsafe { self.specpdl.set_len(count) };
                self.bc_buf.truncate(stack_base);
                return result;
            }
        }
        self.retire_cons_frame_slow(count, stack_base, result)
    }

    #[inline(never)]
    #[doc(hidden)]
    pub fn retire_cons_frame_slow(
        &mut self,
        count: usize,
        stack_base: usize,
        result: EvalResult,
    ) -> EvalResult {
        self.record_sequence_call_roots(count);
        let result = self.unbind_to_with_result(count, result);
        self.bc_buf.truncate(stack_base);
        result
    }

    /// Cached closure/bytecode targets and resolved non-subr calls already
    /// validated the original count before argument 0. Evaluate exactly that
    /// many forms with next frozen before each child, then promote the owned
    /// backtrace frame only on success. Callers know the fixed prefix layout;
    /// returning only unit avoids materializing position metadata on the stack.
    /// Publish the frozen next cursor before the first potentially collecting
    /// child. Earlier successful atoms could neither mutate source nor publish
    /// an evaluated backtrace span, so only this call's FUNC and argument
    /// prefix move. Every older operand-stack span ends at or below BASE.
    #[inline(always)]
    fn publish_lambda_arg_cursor(&mut self, published: &mut bool, base: usize, cursor: Value) {
        if *published {
            self.bc_buf[base] = cursor;
        } else {
            self.bc_buf.insert(base, cursor);
            *published = true;
        }
    }

    #[inline]
    fn eval_lambda_call_args_onto_stack(
        &mut self,
        func: Value,
        original_args: Value,
        numargs: usize,
        outer_bt_count: usize,
    ) -> Result<(), Flow> {
        let stack_base = self.bc_buf.len();
        // The owning UNEVALLED frame roots original_args. Keep the resolved
        // FUNC separately: a child may replace the function cell and collect.
        // All-atom calls need no detached source cursor and keep [FUNC,args].
        self.bc_buf.push(func);
        let mut cursor_published = false;
        let mut cursor = original_args;
        // GNU apply_lambda (eval.c:3323-3330) freezes NEXT before each child,
        // keeps the original count and NIL-pads a shortened argument list.
        for _ in 0..numargs {
            crate::emacs_core::subr::leaf::debug_assert_no_leaf_active!("eval");
            let (arg_form, next) = if cursor.is_cons() {
                (cursor.cons_car(), cursor.cons_cdr())
            } else if cursor.is_nil() {
                (Value::NIL, Value::NIL)
            } else {
                return Err(self.listp_error(cursor));
            };
            cursor = next;
            let arg_val = match self.try_eval_atom_undispatched(arg_form) {
                Some(Ok(value)) => value,
                Some(Err(flow)) => {
                    self.publish_lambda_arg_cursor(&mut cursor_published, stack_base, cursor);
                    self.dispatch_signal_flow_cold(flow)?
                }
                None => {
                    self.publish_lambda_arg_cursor(&mut cursor_published, stack_base, cursor);
                    self.eval_cons_dispatch(arg_form)?
                }
            };
            self.bc_buf.push(arg_val);
        }
        if cursor_published {
            self.bc_buf[stack_base] = Value::NIL;
        }
        // A first collecting child inserted NEXT before FUNC. Derive this
        // span only after that optional insertion; FUNC stays first_arg-1.
        let first_arg = self.bc_buf.len() - numargs;
        self.set_backtrace_args_evalled_bc_span(outer_bt_count, first_arg, numargs);
        Ok(())
    }

    /// The cached primitive and resolved direct-subr arms already captured the
    /// native function/ID and arity. Canonical subrs are permanent allocations
    /// (CanonicalSubrFactory); neither dispatcher reads FUNC after argument 0.
    /// Reuse the old function slot for the source cursor, then clear it before
    /// dispatch, whose operands are only the explicit argument span.
    ///
    /// Both argument helpers run inside eval_cons_form's stack_base scope.
    /// GC traces all bc_buf slots; children append after our fixed cursor slot,
    /// and retire_cons_frame truncates our whole span on success and error.
    /// Only the lambda helper needs FUNC at first_arg - 1 across the call.
    /// Success records the backtrace span here and returns only dispatch nargs;
    /// fixed subrs keep their distinct original backtrace count inside the helper.
    #[inline(always)]
    fn eval_subr_call_args_onto_stack_counted(
        &mut self,
        original_args: Value,
        numargs: usize,
        evaluation: SubrArgEvaluation,
        outer_bt_count: usize,
    ) -> Result<usize, Flow> {
        match evaluation {
            SubrArgEvaluation::FixedSubr { max_args: 1 } if numargs == 1 => {
                // The caller validated one source argument before entering this
                // helper, with no intervening Lisp. ORIGINAL_ARGS is a cons, and
                // its tag cannot change while the argument mutates its contents.
                let cursor_slot = self.bc_buf.len();
                self.bc_buf.push(original_args);
                let first_arg = cursor_slot + 1;
                let arg_form = original_args.cons_car();
                let arg_val = self.eval_call_arg(arg_form, cursor_slot, original_args)?;
                self.bc_buf.push(arg_val);
                // Keep the live post-evaluation CDR projection (GNU eval.c:2689),
                // including collection observation, although no later slot uses it.
                let _ = original_args.cons_cdr();
                self.bc_buf[cursor_slot] = Value::NIL;
                // A full one-slot call cannot gain another dispatched optional.
                self.set_backtrace_args_evalled_bc_span(outer_bt_count, first_arg, 1);
                Ok(1)
            }
            SubrArgEvaluation::FixedSubr { max_args } => self.eval_fixed_subr_call_args_onto_stack(
                original_args,
                numargs,
                max_args,
                outer_bt_count,
            ),
            SubrArgEvaluation::Many => {
                self.eval_many_subr_call_args_onto_stack(original_args, numargs, outer_bt_count)
            }
        }
    }

    // Omitted slots are evaluated as NIL, but a live CDR splice made by an
    // earlier argument can supply a later physical slot (GNU eval.c:2686-2689).
    #[inline(never)]
    fn eval_fixed_subr_call_args_onto_stack(
        &mut self,
        original_args: Value,
        numargs: usize,
        max_args: usize,
        outer_bt_count: usize,
    ) -> Result<usize, Flow> {
        let cursor_slot = self.bc_buf.len();
        self.bc_buf.push(original_args);
        let first_arg = cursor_slot + 1;
        let mut cursor = original_args;
        // The resolved entry fixes physical width before argument zero.
        // Its callee receives every slot, including NIL suffixes and any
        // live argument forms spliced in during earlier evaluation.
        for _ in 0..max_args {
            if cursor.is_cons() {
                let arg_form = cursor.cons_car();
                let arg_val = self.eval_call_arg(arg_form, cursor_slot, cursor)?;
                self.bc_buf.push(arg_val);
                // CURRENT remains a cons across child evaluation. Its contents
                // can change, so read the observed CDR only AFTER the child.
                cursor = cursor.cons_cdr();
            } else if cursor.is_nil() {
                // GNU eval.c:2686-2689 evaluates omitted fixed-subr slots as
                // `eval_sub(Qnil)`, consulting the lexical environment first
                // (so a crafted `((nil . val))` binding applies to every
                // omitted slot) before reading dynamic `nil`. While GNU treats
                // canonical `nil` as a constant, `eval_nil_constant_fast` checks
                // `LexenvConstant::Nil`'s dedicated unevictable cache slot
                // (`slot 14`) inline and then reads `NIL_SYM_ID`'s plain cell
                // directly so Neomacs's preserved dynamic `(lambda (nil) nil)`
                // shadowing stays intact without entering `eval_symbol_by_id`
                // or `find_symbol_value_by_id`, and cannot collect, run Lisp,
                // park, or signal.
                let padding = self.eval_nil_constant_fast();
                self.bc_buf.resize(first_arg + max_args, padding);
                break;
            } else {
                return Err(self.listp_error(cursor));
            }
        }
        // Errors leave the cursor for the owning caller's frame retirement.
        self.bc_buf[cursor_slot] = Value::NIL;
        self.set_backtrace_args_evalled_bc_span(outer_bt_count, first_arg, numargs);
        Ok(max_args)
    }

    // MANY uses its actual visited count for both dispatch and backtrace.
    #[inline(always)]
    fn eval_many_subr_call_args_onto_stack(
        &mut self,
        original_args: Value,
        numargs: usize,
        outer_bt_count: usize,
    ) -> Result<usize, Flow> {
        let cursor_slot = self.bc_buf.len();
        self.bc_buf.push(original_args);
        let first_arg = cursor_slot + 1;
        let mut cursor = original_args;
        // MANY eval.c:2664-2669 freezes next BEFORE child eval and
        // stops at a noncons or the original argument-count bound.
        for _ in 0..numargs {
            if !cursor.is_cons() {
                break;
            }
            let arg_form = cursor.cons_car();
            cursor = cursor.cons_cdr();
            let arg_val = self.eval_call_arg(arg_form, cursor_slot, cursor)?;
            self.bc_buf.push(arg_val);
        }
        let evaluated_nargs = self.bc_buf.len() - first_arg;
        // Errors leave the cursor for the owning caller's frame retirement.
        self.bc_buf[cursor_slot] = Value::NIL;
        self.set_backtrace_args_evalled_bc_span(outer_bt_count, first_arg, evaluated_nargs);
        Ok(evaluated_nargs)
    }

    /// The full resolution of a head the cached classification declined to
    /// decide.  Verbatim the old dispatcher tail: overrides, symbol/cons
    /// indirection, autoloads, aliased special forms, macros, the direct subr
    /// entry, callable validation and the generic call.  Out of line: this is
    /// the cold arm, and the hot dispatcher should not carry its body in its
    /// instruction footprint.
    #[inline(never)]
    #[doc(hidden)]
    pub fn eval_cons_slow(
        &mut self,
        original_fun: Value,
        original_args: Value,
        outer_bt_count: usize,
        symbol_mode: neovm_value::tagged::SymbolMode,
        sym_id: Option<SymId>,
        prefetched_cell: Option<Value>,
    ) -> EvalResult {
        // Resolve function value
        let func = if let Some(sym_id) = sym_id {
            if let Some(override_func) = self
                .compiler_function_overrides_active()
                .then(|| {
                    compiler_function_override_in_obarray(self.variables(), sym_id, symbol_mode)
                })
                .flatten()
            {
                override_func
            } else {
                match prefetched_cell.or_else(|| self.obarray.symbol_function_id(sym_id)) {
                    Some(f) => {
                        let mut f = f;
                        // Follow symbol indirection (GNU eval.c:2604)
                        if let Some(alias_id) = f.as_symbol_id(symbol_mode)
                            && let Some(resolved) = self.obarray.indirect_function_id(alias_id)
                        {
                            f = resolved;
                        }
                        loop {
                            if !super::super::autoload::is_autoload_value(&f, symbol_mode) {
                                break f;
                            }

                            match self.load_named_autoload_call_step(sym_id, f)? {
                                NamedAutoloadCallStep::RetrySymbol { autoload_form } => {
                                    // GNU `eval_sub` jumps back to named
                                    // function resolution after each autoload
                                    // hop.  The returned form is the current
                                    // indirect function cell for that symbol.
                                    f = autoload_form;
                                }
                                NamedAutoloadCallStep::DispatchFunction { function } => {
                                    break function;
                                }
                                NamedAutoloadCallStep::Void => {
                                    return Err(signal(
                                        LispCondition::VoidFunction,
                                        vec![original_fun],
                                    ));
                                }
                            }
                        }
                    }
                    _ => {
                        return Err(signal(
                            LispCondition::VoidFunction,
                            vec![Value::from_sym_id(sym_id)],
                        ));
                    }
                }
            }
        } else {
            // GNU eval_sub runs every non-symbol function position through
            // Ffunction(list1(fun)).  `function` only transforms literal
            // `(lambda ...)` forms; byte-code objects, subrs, and malformed
            // values are quoted through to the normal callable validation
            // below.
            if original_fun.is_cons()
                && cons_head_symbol_id(&original_fun, symbol_mode) == Some(lambda_symbol())
            {
                self.instantiate_callable_cons_form(original_fun)?
            } else {
                original_fun
            }
        };

        if let Some(surface_sym_id) = sym_id
            && let Some(target_sym_id) = func.as_subr_id()
            && self.subr_is_special_form_id(target_sym_id)
        {
            // GNU eval.c:2624 runs `list_length (args_left)` for *every*
            // SUBRP `fun` — including UNEVALLED special forms — BEFORE
            // dispatching to the special-form C function. `list_length`
            // ends in `CHECK_LIST_END`, so an improper top-level argument
            // list (e.g. `(progn a . b)`, `(if t a . b)`, `(when t . b)`)
            // signals `(wrong-type-argument listp BAD-CDR)` up front,
            // *before* any body form is evaluated. Neo otherwise validated
            // lazily and evaluated the first element first (wrong error /
            // no error). Match GNU: validate the arg-list structure here.
            if list_length(&original_args).is_none() {
                return Err(self.listp_error(original_args));
            }
            // The outer eval_sub_cons UNEVALLED frame (pushed by the
            // wrapper) already records the surface function and raw
            // argument forms. Special forms leave the frame UNEVALLED
            // throughout (no `set_backtrace_args_evalled` call),
            // matching GNU eval.c:2618-2619.
            let result = if surface_sym_id == target_sym_id {
                self.try_special_form_value_id(surface_sym_id, original_args)
            } else {
                self.try_aliased_special_form_value_id(surface_sym_id, target_sym_id, original_args)
            };
            if let Some(result) = result {
                return result;
            }
        }

        // Check for macro (GNU eval.c:2730-2755)
        if func.is_macro() {
            // GNU expands a macro via `apply1 (Fcdr (fun), original_args)`
            // (eval.c:2766), and `apply1` -> `Fapply` -> `list_length`
            // (eval.c:3065/fns.c:115) validates the argument-list structure
            // up front. An improper macro-call tail (e.g. `(when t . b)`)
            // therefore signals `(wrong-type-argument listp BAD-CDR)` rather
            // than silently dropping the bad cdr. `value_list_to_values`
            // walks lazily and would otherwise swallow the improper tail.
            if list_length(&original_args).is_none() {
                return Err(self.listp_error(original_args));
            }
            let arg_values = value_list_to_values(&original_args);
            let bt_count = self.specpdl.len();
            self.push_backtrace_frame(original_fun, &arg_values);
            let expanded = self.with_macro_expansion_scope(|eval| {
                eval.apply_lambda(CallableRoot::Specpdl, func, arg_values)
            });
            let expanded = self.unbind_to_with_result(bt_count, expanded);
            let expanded = expanded?;
            let expanded_root_count = self.specpdl.len();
            self.push_specpdl_root(expanded);
            let result = self.eval_sub(expanded);
            return self.unbind_to_with_result(expanded_root_count, result);
        }
        if cons_head_symbol_id(&func, symbol_mode) == Some(macro_symbol()) {
            // Cons-cell macro: (macro . fn) — GNU eval.c:2730
            // Same up-front `apply1`/`list_length` validation as the
            // `func.is_macro()` branch above (GNU eval.c:2766).
            if list_length(&original_args).is_none() {
                return Err(self.listp_error(original_args));
            }
            let macro_fn = func.cons_cdr();
            let arg_values = value_list_to_values(&original_args);
            let bt_count = self.specpdl.len();
            self.push_backtrace_frame(original_fun, &arg_values);
            let expanded = self.with_macro_expansion_scope(|eval| eval.apply(macro_fn, arg_values));
            let expanded = self.unbind_to_with_result(bt_count, expanded);
            let expanded = expanded?;
            let expanded_root_count = self.specpdl.len();
            self.push_specpdl_root(expanded);
            let result = self.eval_sub(expanded);
            return self.unbind_to_with_result(expanded_root_count, result);
        }

        // GNU eval.c:2606-2614: for SUBRP `fun`, check arity
        // against the raw `original_args` count BEFORE any arg
        // evaluation, and on mismatch signal
        // `(wrong-number-of-arguments original_fun numargs)` where
        // `original_fun` is the XCAR of the form (the surface
        // symbol, not the resolved subr value). This is how GNU
        // gets `(wrong-number-of-arguments car 0)` for a direct
        // `(car)` call -- the arity check runs inline in eval_sub
        // and never reaches `funcall_subr` which would have emitted
        // `#<subr car>` via `XSETSUBR`.
        //
        // For non-subrs (closures, bytecode, lambdas, cons forms)
        // the dispatch falls through to the normal apply path,
        // which signals with `fun` itself -- also matching GNU
        // funcall_lambda and funcall_subr.
        // GNU keeps the resolved XSUBR in `fun` across argument
        // evaluation and calls it directly. Preserve the SubrEntry we
        // resolved for the direct eval_sub arity check instead of
        // looking it up again after evaluating args.
        let direct_subr_entry = if let Some((sym_id, entry)) = subr_entry_from_value(func) {
            if entry.dispatch_kind != SubrDispatchKind::SpecialForm {
                let numargs = match list_length(&original_args) {
                    Some(n) => n,
                    None => return Err(self.listp_error(original_args)),
                };
                let min = entry.min_args as usize;
                let max_ok = match entry.max_args {
                    Some(m) => numargs <= m as usize,
                    None => true, // &rest / MANY
                };
                if numargs < min || !max_ok {
                    return Err(signal(
                        LispCondition::WrongNumberOfArguments,
                        vec![original_fun, Value::fixnum(numargs as i64)],
                    ));
                }
                Some((sym_id, entry, numargs))
            } else {
                None
            }
        } else {
            None
        };

        // GNU eval.c:2716-2726: when `fun` is not a subr, closure,
        // bytecode, or cons-shaped lambda/autoload/macro, signal
        // `(invalid-function original_fun)` with the SURFACE
        // symbol. Verified against emacs 31.0.50:
        //   (fset 'vm-fsetint 1)
        //   (condition-case e (vm-fsetint) (error e))
        //     → (invalid-function vm-fsetint)
        //
        // The check runs inline in eval_sub so the dispatcher
        // `funcall_general` never sees the invalid value and
        // never emits the resolved fncell contents as signal data.
        if !self.function_value_is_callable(&func) {
            if func.is_nil() {
                return Err(signal(LispCondition::VoidFunction, vec![original_fun]));
            }
            return Err(signal(LispCondition::InvalidFunction, vec![original_fun]));
        }

        // Regular function call: evaluate args, promote the outer
        // UNEVALLED frame to EVALD in place, then dispatch directly.
        // Matches GNU `eval_sub` non-UNEVALLED SUBRP path
        // (eval.c:2631-2640) and CLOSUREP → apply_lambda
        // (eval.c:2715, 3292-3300) which both mutate the outer
        // record_in_backtrace entry via `set_backtrace_args`.
        //
        // The operand stack roots evaluated arguments and heap lambda FUNC
        // across child evaluation and the call. Direct subrs need only their
        // captured native entry/ID; the helper roots the live source cursor in
        // their former FUNC slot. The outer eval_cons_form frame owns these
        // slots until retire_cons_frame unwinds and truncates its stack_base.
        // GNU uses SAFE_ALLOCA_LISP for evaluated arguments here. Keep the
        // common arities inline instead of allocating a heap Vec per call.
        // GNU validates the argument-list structure UP FRONT, before
        // evaluating any argument: the subr path runs a single
        // `list_length (args_left)` (eval.c:2624) and `apply_lambda` runs
        // `list_length (args)` (eval.c:3302). Both end in `CHECK_LIST_END`,
        // so an improper arg list (e.g. `((lambda (a &rest b) b) x . y)`)
        // signals `(wrong-type-argument listp BAD-CDR)` *before* `x` is ever
        // evaluated. Neo previously evaluated args lazily and only checked
        // the tail afterwards, leaking a void-variable error for `x` first.
        // Subrs already walked the spine once for the arity check above
        // (`direct_subr_entry` is only Some when that walk returned a
        // length), so re-walking here would make the spine cost 3x per
        // interpreted subr call where GNU pays 1x + the eval walk. Only
        // the closure/bytecode/lambda paths still need the up-front walk.
        // GNU eval.c:2640-2680 evaluates the arguments into a C array
        // (`argvals`, or `vals` from SAFE_ALLOCA) and records that array as
        // the frame's EVALD args before the call.  The port's array is the VM
        // operand stack: the precise root walk traces it in full, so a push
        // roots an argument -- no specpdl entry per argument -- and
        // `eval_sub_cons` truncates the stack back once the frame is gone.
        // Heap lambda callees also keep FUNC below the arguments. Direct
        // subrs use the permanently live object's captured entry/ID instead.
        let numargs = match direct_subr_entry {
            Some((_, _, count)) => count,
            None => self.value_list_len_or_error(original_args)?,
        };
        let (first_arg, nargs) = match direct_subr_entry {
            Some((_, entry, _)) => {
                // The helper dispatches full physical width while retaining
                // the original numargs in this call's backtrace frame.
                let first_arg = self.bc_buf.len() + 1;
                let nargs = self.eval_subr_call_args_onto_stack_counted(
                    original_args,
                    numargs,
                    SubrArgEvaluation::subr(entry.max_args),
                    outer_bt_count,
                )?;
                (first_arg, nargs)
            }
            None => {
                self.eval_lambda_call_args_onto_stack(
                    func,
                    original_args,
                    numargs,
                    outer_bt_count,
                )?;
                (self.bc_buf.len() - numargs, numargs)
            }
        };

        if let Some((sym_id, entry, _)) = direct_subr_entry
            && Self::subr_entry_uses_fixed_value_call(entry)
        {
            return self
                .dispatch_subr_entry_from_bc_stack(entry, first_arg, nargs)
                .unwrap_or_else(|| {
                    Err(signal(
                        LispCondition::VoidFunction,
                        vec![Value::from_sym_id(sym_id)],
                    ))
                });
        }

        if let Some((sym_id, entry, _)) = direct_subr_entry {
            let args = LispArgVec::from_slice(&self.bc_buf[first_arg..first_arg + nargs]);
            if entry.dispatch_kind == SubrDispatchKind::ContextCallable {
                return self.apply_evaluator_callable_by_id(sym_id, &args);
            }
            // Value first: `unwrap_or_else` moved the whole result.
            return match self.dispatch_subr_entry_unchecked(entry, &args) {
                Some(Ok(value)) => Ok(value),
                Some(Err(flow)) => Err(flow),
                None => Err(signal(
                    LispCondition::VoidFunction,
                    vec![Value::from_sym_id(sym_id)],
                )),
            };
        }

        // A byte-code callee takes its arguments where they lie, through the
        // same stack path as a `Bcall` (leaf slot and tiered plan included);
        // the frame recorded above is its backtrace frame, as GNU's
        // `apply_lambda` adds none of its own.
        if let Some(bc_data) = func.get_bytecode_data() {
            return self.execute_bytecode_call_from_stack(bc_data, first_arg, nargs, func);
        }

        let args = LispArgVec::from_slice(&self.bc_buf[first_arg..first_arg + nargs]);
        self.funcall_general_untraced(func, args)
    }
}
