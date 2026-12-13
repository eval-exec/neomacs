//! GNU `eval_sub` and its cons-form dispatch: the tree-walking interpreter's
//! per-form path, moved out of `eval/mod.rs` unchanged so it can be worked on
//! without the parent module's line ceiling.

use super::apply::SavedContinuationRoot;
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

/// Witness that entering one cons form via `eval_sub` has no observable
/// pre-dispatch side effects: no quit, no depth overflow or floor raise, no
/// stack probe, no armed `debug-on-next-call`, and no GC collection.
///
/// Only [`Context::cons_entry_is_idle`] can mint this token. Every fast path
/// that bypasses `eval_sub` for a cons form must obtain it (directly or via
/// [`Context::try_eval_idle_primitive_quote`]), sharing the same entry checks
/// as [`Context::eval_cons_dispatch`], [`Context::maybe_quit`], and
/// [`Context::gc_safe_point_exact_should_collect`].
#[must_use]
#[derive(Clone, Copy)]
pub(super) struct IdleConsEntry(());

/// A body sequence's non-publishing prefix answer.
enum BodySequenceShortcut {
    /// The body is one atom and its lookup succeeded with no quit polls, or
    /// every form is a fixnum: the value needs no published continuation.
    Value(Value),
    /// One atom whose quit polls or error must run after the walk publishes
    /// the continuation. Re-running the lookup would repeat the cadence.
    Pending(AfterPureLookup<EvalResult>),
    /// Some form can run Lisp: take the publishing walk.
    Walk,
}

/// The value of a body whose every form is a fixnum.
///
/// A fixnum is self-evaluating under either symbol mode
/// (`SymbolMode::unwrap` returns it unchanged), and `eval_sub` of a non-cons
/// returns before quit, the depth count and GC (`src/eval.c:2597-2598`), so
/// publishing the continuation is unobservable. An improper tail ends the
/// walk, matching `Fprogn`. `None` means some form can run Lisp, so the
/// caller must take the publishing walk.
fn body_only_fixnums(forms: Value) -> Option<Value> {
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

/// Owns one source cons call's backtrace entry and operand stack segment.
/// A frame stays on the thread which entered it, including when operand
/// evaluation parks that thread.
#[must_use = "a live source frame must retire through SourceConsFrame::finish"]
struct SourceConsFrame {
    binding_base: usize,
    operand_base: usize,
    retired: bool,
    _thread: std::marker::PhantomData<*mut ()>,
}

impl SourceConsFrame {
    #[inline(always)]
    fn begin(ctx: &mut Context, function: Value, forms: Value) -> Self {
        let binding_base = ctx.specpdl.len();
        let operand_base = ctx.bc_buf.len();
        ctx.push_unevalled_form_frame(function, forms);
        Self {
            binding_base,
            operand_base,
            retired: false,
            _thread: std::marker::PhantomData,
        }
    }

    #[inline(always)]
    fn promote(&mut self, ctx: &mut Context, first_arg: usize, count: usize) {
        ctx.set_backtrace_args_evalled_bc_span(self.binding_base, first_arg, count);
    }

    #[inline(always)]
    fn finish(mut self, ctx: &mut Context, result: EvalResult) -> EvalResult {
        // A signal can run the debugger while this frame is still visible.
        let result = ctx.dispatch_signal_result_if_needed(result);
        let result = ctx.retire_cons_frame(self.binding_base, self.operand_base, result);
        self.retired = true;
        result
    }
}

impl Drop for SourceConsFrame {
    #[cold]
    fn drop(&mut self) {
        if self.retired || std::thread::panicking() {
            return;
        }
        #[cfg(debug_assertions)]
        panic!("source cons frame dropped before retirement");
        #[cfg(not(debug_assertions))]
        std::process::abort();
    }
}

/// A source call's continuation at an operand boundary. The evaluated prefix
/// occupies the operand stack from `first_arg` to its current end. Nested
/// evaluations append and retire their own spans above it. The only cell read
/// by the next step is `next`, even when Lisp changed how it is reached.
struct SourceCallOperands {
    next: Value,
    first_arg: usize,
    root_slot: Option<usize>,
}

struct EvaluatedSourceArgs {
    first_arg: usize,
    nargs: usize,
}

impl SourceCallOperands {
    #[inline(always)]
    fn new(ctx: &mut Context, args: Value, heap_callee: Option<Value>) -> Self {
        let base = ctx.bc_buf.len();
        let root_slot = match heap_callee {
            Some(callee) => {
                // Root the already resolved callee across operand evaluation.
                // Delay inserting the cursor slot until the first potentially
                // collecting operation so all-atom calls keep [FUNC, args].
                ctx.bc_buf.push(callee);
                None
            }
            None => {
                // The caller owns the resolved, permanent native entry.
                ctx.bc_buf.push(args);
                Some(base)
            }
        };
        Self {
            next: args,
            first_arg: base + 1,
            root_slot,
        }
    }

    #[inline(always)]
    fn root_cursor(&mut self, ctx: &mut Context, cursor: Value) {
        if let Some(slot) = self.root_slot {
            ctx.bc_buf[slot] = cursor;
        } else {
            // The current call has published no evaluated backtrace span.
            // Insert before FUNC, leaving every older span unchanged.
            let slot = self.first_arg - 1;
            ctx.bc_buf.insert(slot, cursor);
            self.root_slot = Some(slot);
            self.first_arg += 1;
        }
    }

    #[inline(always)]
    fn evaluate(&mut self, ctx: &mut Context, form: Value, cursor: Value) -> EvalResult {
        crate::emacs_core::subr::leaf::debug_assert_no_leaf_active!("eval");
        match ctx.try_eval_atom_undispatched(form) {
            Some(AfterPureLookup::Ready(Ok(value))) => Ok(value),
            Some(looked) => {
                // The quit slow path and the signal hook can run Lisp.
                self.root_cursor(ctx, cursor);
                looked.finish_after_roots(ctx)
            }
            None => {
                self.root_cursor(ctx, cursor);
                ctx.eval_cons_dispatch(form)
            }
        }
    }

    /// GNU's fixed subr reads the current cell's CDR after evaluating its CAR.
    #[inline(always)]
    fn evaluate_live_cons(&mut self, ctx: &mut Context) -> Result<(), Flow> {
        let current = self.next;
        let value = self.evaluate(ctx, current.cons_car(), current)?;
        ctx.bc_buf.push(value);
        self.next = current.cons_cdr();
        Ok(())
    }

    /// GNU's MANY and lambda paths freeze the current CDR before evaluating
    /// its CAR. The next cell's CAR is live when the next step starts.
    #[inline(always)]
    fn evaluate_frozen(&mut self, ctx: &mut Context) -> Result<(), Flow> {
        let current = self.next;
        let (form, next) = if current.is_cons() {
            (current.cons_car(), current.cons_cdr())
        } else if current.is_nil() {
            (Value::NIL, Value::NIL)
        } else {
            return Err(ctx.listp_error(current));
        };
        let value = self.evaluate(ctx, form, next)?;
        ctx.bc_buf.push(value);
        self.next = next;
        Ok(())
    }

    #[inline(always)]
    fn finish(
        self,
        ctx: &mut Context,
        frame: &mut SourceConsFrame,
        original_count: Option<usize>,
    ) -> EvaluatedSourceArgs {
        if let Some(slot) = self.root_slot {
            ctx.bc_buf[slot] = Value::NIL;
        }
        let nargs = ctx.bc_buf.len() - self.first_arg;
        frame.promote(ctx, self.first_arg, original_count.unwrap_or(nargs));
        EvaluatedSourceArgs {
            first_arg: self.first_arg,
            nargs,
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
        self.eval_body_sequence(body)
    }

    /// Evaluate a progn or lambda body (`GNU Fprogn`): the shared
    /// non-publishing prefixes, then the publishing walk.
    #[inline(always)]
    pub(super) fn eval_body_sequence(&mut self, body: Value) -> EvalResult {
        match self.body_sequence_shortcut(body) {
            BodySequenceShortcut::Value(value) => Ok(value),
            BodySequenceShortcut::Pending(looked) => {
                self.eval_body_sequence_walk(body, Some(looked))
            }
            BodySequenceShortcut::Walk => self.eval_body_sequence_walk(body, None),
        }
    }

    /// The non-publishing prefixes shared by `Fprogn` and a lambda body.
    ///
    /// GNU evaluates both with `Fprogn` (`src/eval.c:433-446`): a one-element
    /// body is `eval_sub` of its atom (2587-2598), and a fixnum atom cannot
    /// quit, collect or run Lisp. The atom's lookup may still quit through
    /// the lexical `Fassq` cadence, so its precomputed flow is carried to the
    /// publishing walk instead of being re-looked-up there.
    #[inline(always)]
    fn body_sequence_shortcut(&mut self, body: Value) -> BodySequenceShortcut {
        if body.is_cons() && body.cons_cdr().is_nil() {
            let form = body.cons_car();
            if !form.is_cons() {
                self.debug_assert_eval_entry();
                match self.try_eval_atom_undispatched(form) {
                    Some(AfterPureLookup::Ready(Ok(value))) => {
                        return BodySequenceShortcut::Value(value);
                    }
                    Some(looked) => {
                        return BodySequenceShortcut::Pending(looked);
                    }
                    None => {}
                }
            }
        }
        if let Some(value) = body_only_fixnums(body) {
            return BodySequenceShortcut::Value(value);
        }
        BodySequenceShortcut::Walk
    }

    /// `Fprogn`'s publishing walk. `first` is the shortcut's already-computed
    /// atom error for the first form: publish the continuation, then dispatch
    /// that same flow. Re-running the lookup would repeat its quit cadence.
    #[inline(never)]
    fn eval_body_sequence_walk(
        &mut self,
        body: Value,
        first: Option<AfterPureLookup<EvalResult>>,
    ) -> EvalResult {
        // GNU `funcall_lambda` evaluates the body with `Fprogn`
        // (eval.c:3448-3455, 433-446): the body is a sequence owner, the rest
        // is read BEFORE the form runs, and the saved continuation is a
        // Lisp_Object in the C frame that stays visible to GC while the form
        // runs. The traced slot is that visibility for a precise GC; an
        // improper tail ends the loop without a signal.
        let temp_scope = self.save_sequence_temp_roots();
        let continuation = self.push_saved_continuation(body);
        let mut first = first;
        let result = (|| {
            let mut cursor = body;
            let mut last = Value::NIL;
            while cursor.is_cons() {
                let form = cursor.cons_car();
                let rest = cursor.cons_cdr();
                cursor = rest;
                // The cons arm does not call `eval_sub`: that call repeated
                // the tag test the shortcut had already performed.
                let eval = if let Some(looked) = first.take() {
                    self.set_saved_continuation(continuation, rest);
                    looked.finish_after_roots(self)
                } else {
                    self.eval_sequence_owner_form(form, continuation, rest)
                };
                match eval.kinded() {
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

    /// One form of a progn or lambda body.
    ///
    /// A cons pays one tag test and then [`Self::eval_cons_dispatch`], which
    /// is the work `eval_sub` does after its own tag test. Calling `eval_sub`
    /// as well repeated that test on every body form. Symbol lookup stays in
    /// [`Self::eval_sequence_atom`] so its registers are not live on the cons
    /// path. A fixnum is self-evaluating under either symbol mode
    /// (`SymbolMode::unwrap` returns it unchanged), and that arm stays here
    /// because the progn microbenchmark is fixnums. Nil and symbols publish
    /// before a signal: nil's lexical binding and a void variable can run
    /// Lisp. A successful lookup does not publish.
    #[inline(always)]
    pub(super) fn eval_sequence_owner_form(
        &mut self,
        form: Value,
        continuation: SavedContinuationRoot,
        rest: Value,
    ) -> EvalResult {
        if form.is_cons() {
            self.debug_assert_eval_entry();
            self.set_saved_continuation(continuation, rest);
            return self.eval_cons_dispatch(form);
        }
        if form.is_fixnum() {
            return Ok(form);
        }
        self.eval_sequence_atom(form, continuation, rest)
    }

    /// Nil, symbols, and other non-cons forms of a sequence. Out of line so
    /// the cons path does not allocate registers for symbol projection.
    #[cold]
    #[inline(never)]
    fn eval_sequence_atom(
        &mut self,
        form: Value,
        continuation: SavedContinuationRoot,
        rest: Value,
    ) -> EvalResult {
        // Same entry checks as `eval_sub`. A successful lookup below does not
        // publish; a signal and the defensive cons arm do, before Lisp runs.
        self.debug_assert_eval_entry();
        match self.try_eval_atom_undispatched(form) {
            Some(AfterPureLookup::Ready(Ok(value))) => Ok(value),
            Some(looked) => {
                self.set_saved_continuation(continuation, rest);
                looked.finish_after_roots(self)
            }
            None => {
                self.set_saved_continuation(continuation, rest);
                self.eval_cons_dispatch(form)
            }
        }
    }

    /// Evaluate a runtime Value form, matching GNU Emacs's `eval_sub` in eval.c.
    ///
    /// Dispatch order (matching GNU eval.c:2585-2766):
    /// 1. Symbol → lexenv lookup or symbol-value
    /// 2. Non-cons → self-evaluating (return as-is)
    /// 3. Cons → special form / macro / function call
    #[inline(never)]
    pub fn eval_sub(&mut self, form: Value) -> EvalResult {
        self.debug_assert_eval_entry();
        match self.try_eval_atom_undispatched(form) {
            Some(looked) => looked.finish_after_roots(self),
            None => self.eval_cons_dispatch(form),
        }
    }

    /// Shared atom lookup, without signal delivery and without quit polls.
    ///
    /// GNU eval.c:2585-2599 checks symbols/lexical bindings before self-eval;
    /// data.c:1645-1661 constructs the unbound-variable signal after lookup.
    /// The lookup does not collect, run Lisp, or park. GNU's `Fassq` quit
    /// count is `PollDue<_, PureSpan>` when it is non-zero: the caller
    /// publishes its roots, then `resume` runs the polls, then dispatches.
    /// Cons forms refuse before symbol projection. SymbolMode::unwrap never
    /// turns a cons into another kind, so the common cons path skips it.
    #[inline(always)]
    pub(super) fn try_eval_atom_undispatched(
        &mut self,
        form: Value,
    ) -> Option<AfterPureLookup<EvalResult>> {
        if form.is_cons() {
            return None;
        }
        if form.is_nil() {
            let (value, polls) = self.eval_nil_constant_fast_with_polls();
            return Some(AfterPureLookup::from_atom_lookup(
                Ok(value),
                polls,
                neovm_value::intern::NIL_SYM_ID,
            ));
        }
        #[cfg(debug_assertions)]
        let collections_before_lookup = self.tagged_heap.gc_collections();
        let form_unwrapped = self.unwrap_symbol(form);
        // Enabled positioned wrappers project to bare symbols; disabled
        // wrappers remain self-evaluating objects. No callback changes the
        // policy between this projection and the symbol test.
        let result = Some(match form_unwrapped.as_bare_symbol_id() {
            Some(sym_id) => self.eval_symbol_with_quit(sym_id),
            None => AfterPureLookup::Ready(Ok(form_unwrapped)),
        });
        #[cfg(debug_assertions)]
        debug_assert_eq!(
            self.tagged_heap.gc_collections(),
            collections_before_lookup,
            "atom lookup must not collect before its traversal cursor is rooted",
        );
        result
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
        let result = if self.depth_is_stack_probe_sample(depth) {
            self.eval_cons_form_probing(form)
        } else {
            self.eval_cons_form(form)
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
        if self.cached_lisp_depth_allows(self.depth) {
            return Ok(());
        }
        self.enter_interpreted_eval_depth_slow()
    }

    /// `lisp_eval_depth` against the cached limit. A localized
    /// `max-lisp-eval-depth` is never this arm (`src/eval.c:2604`).
    #[inline(always)]
    fn cached_lisp_depth_allows(&self, depth: usize) -> bool {
        depth <= self.max_depth && !self.obarray.max_lisp_eval_depth_localized()
    }

    /// The depth-sampled native-stack probe (`eval_cons_dispatch`).
    #[inline(always)]
    fn depth_is_stack_probe_sample(&self, depth: usize) -> bool {
        depth >= STACK_GROWTH_PROBE_START_DEPTH && depth.is_multiple_of(STACK_GROWTH_PROBE_INTERVAL)
    }

    /// Mint an [`IdleConsEntry`] witness when a cons entry would not quit,
    /// signal on depth, probe the native stack, enter the debugger, or collect.
    ///
    /// [`Self::eval_cons_dispatch`] uses [`Self::depth_is_stack_probe_sample`]
    /// and [`Self::cached_lisp_depth_allows`]. [`Self::maybe_quit`] uses
    /// [`Self::maybe_quit_hot_ok`]. The GC safe point uses
    /// [`Self::gc_hot_collect_is_idle`]. Fast paths that skip `eval_sub` for a
    /// quoted form go through [`Self::try_eval_idle_primitive_quote`]. Nothing
    /// here is catch-specific.
    #[inline(always)]
    pub(super) fn cons_entry_is_idle(&self) -> Option<IdleConsEntry> {
        let next_depth = self.depth.checked_add(1)?;
        if self.cached_lisp_depth_allows(next_depth)
            && !self.depth_is_stack_probe_sample(next_depth)
            && self.maybe_quit_hot_ok()
            && !self.debug_on_next_call_is_armed()
            && self.cons_gc_entry_cannot_collect()
        {
            Some(IdleConsEntry(()))
        } else {
            None
        }
    }

    /// The three `eval_sub` prologue asserts, shared with the sequence walk.
    #[inline(always)]
    fn debug_assert_eval_entry(&self) {
        debug_assert!(
            !self.quit_requested.is_idle_in_read_char(),
            "eval_sub entered while Main is marked idle in read_char (#18052 S4)"
        );
        debug_assert!(
            !self.is_native_main_job_forbidding_lisp(),
            "production NativeMainJob must never evaluate Lisp (#21549 Condition 4)"
        );
        crate::emacs_core::subr::leaf::debug_assert_no_leaf_active!("eval");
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

    #[inline(always)]
    fn source_form_head(&mut self, sym_id: SymId) -> FormHead {
        if self.compiler_function_overrides_active() {
            return FormHead::with_overrides(sym_id);
        }
        let epoch = self.obarray.function_epoch();
        match self.form_head_cache.find(sym_id, epoch) {
            Some(head) => head,
            None => self.classify_source_form_head(sym_id, epoch),
        }
    }

    #[cold]
    #[inline(never)]
    fn classify_source_form_head(&mut self, sym_id: SymId, epoch: u64) -> FormHead {
        let func = self.obarray.symbol_function_id(sym_id);
        let head = FormHead::classify(sym_id, func);
        self.form_head_cache.push(sym_id, epoch, head);
        head
    }

    /// Evaluate a primitive `(quote ARG)` without recording a cons frame when
    /// cons entry is idle.
    ///
    /// Couples [`Self::primitive_quote_argument`] with [`Self::cons_entry_is_idle`]
    /// so no fast path outside `tree_walk.rs` can read a quoted argument without
    /// holding an [`IdleConsEntry`] witness.
    #[inline(always)]
    pub(super) fn try_eval_idle_primitive_quote(&mut self, form: Value) -> Option<Value> {
        let quoted = self.primitive_quote_argument(form)?;
        let _idle: IdleConsEntry = self.cons_entry_is_idle()?;
        Some(quoted)
    }

    /// The single argument of a primitive `(quote ARG)`, or `None` when the
    /// form must go through `eval_sub`.
    ///
    /// GNU evaluates `(quote ARG)` by quitting, maybe collecting, counting
    /// `lisp_eval_depth`, recording an UNEVALLED frame and calling `Fquote`,
    /// which returns `XCAR` (`src/eval.c:2600-2652`, `src/eval.c:520-522`).
    /// An `fset` or `defalias` of `quote` is not this shape:
    /// [`FormHead::classify`] yields `Special` only when the function cell is
    /// still that symbol's own special form. A bare symbol-id check would
    /// ignore the cell. Zero arguments, extra arguments and a dotted tail
    /// stay off this path so the error name and the `listp` signal stay on
    /// `Fquote` and `list_length`.
    #[inline(always)]
    fn primitive_quote_argument(&mut self, form: Value) -> Option<Value> {
        if !form.is_cons() {
            return None;
        }
        let args = form.cons_cdr();
        // One proper argument. `(quote)`, `(quote a b)` and `(quote a . b)`
        // are not this shape.
        if !args.is_cons() || !args.cons_cdr().is_nil() {
            return None;
        }
        let fun = self.unwrap_symbol(form.cons_car());
        let sym_id = fun.as_symbol_id(self.symbol_mode())?;
        match self.source_form_head(sym_id) {
            FormHead::Special(SpecialFormHandler::Quote) => Some(args.cons_car()),
            _ => None,
        }
    }

    #[cold]
    #[inline(never)]
    fn fixed_source_arity_error(&self, function: Value, forms: Value) -> Flow {
        match self.value_list_len_or_error(forms) {
            Ok(count) => signal(
                LispCondition::WrongNumberOfArguments,
                vec![function, Value::fixnum(count as i64)],
            ),
            Err(flow) => flow,
        }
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
        // The poll dispatches the quit before returning, so a hook sees
        // the caller's bindings rather than the bindings left after unwind.
        self.maybe_quit_before_gc()?;
        if self.gc_safe_point_exact_should_collect() {
            self.collect_at_eval_safe_point(form)?;
        }

        // GNU eval.c:2612-2618 records an UNEVALLED backtrace frame on every
        // `eval_sub` cons-form evaluation.  The frame starts in UNEVALLED
        // shape holding the surface function symbol and the raw argument-form
        // cons list, then transitions to EVALD in place via
        // `set_backtrace_args` once arguments have been evaluated
        // (eval.c:2638, 2660, 3299).  Special forms leave the frame UNEVALLED
        // throughout.
        let original_fun = self.unwrap_symbol(form.cons_car());
        let original_args = form.cons_cdr();
        let mut frame = SourceConsFrame::begin(self, original_fun, original_args);
        let dispatch_result: EvalResult = 'dispatch: {
            // The call debugger sees the UNEVALLED frame. Its hook may
            // change the function cell before this invocation resolves it.
            if let Some(arm) = self.take_debug_on_call_arm(DebugOnCallCode::EvalForm)
                && let Err(flow) = self.do_debug_on_call(arm)
            {
                break 'dispatch Err(flow);
            }
            let symbol_mode = self.symbol_mode();
            let Some(sym_id) = original_fun.as_symbol_id(symbol_mode) else {
                break 'dispatch self.eval_cons_slow(
                    original_fun,
                    original_args,
                    &mut frame,
                    symbol_mode,
                    None,
                    None,
                );
            };
            let prefetched_cell = match self.source_form_head(sym_id) {
                FormHead::Literal(cell) => {
                    if let Some(result) = self.try_special_form_value_id(sym_id, original_args) {
                        break 'dispatch result;
                    }
                    cell
                }
                FormHead::Special(handler) => {
                    // GNU eval.c:2624: `list_length (args_left)` runs for
                    // every SUBRP, UNEVALLED ones included, before the
                    // dispatch.  The frame stays UNEVALLED
                    // (eval.c:2618-2619).
                    if list_length(&original_args).is_none() {
                        break 'dispatch Err(self.listp_error(original_args));
                    }
                    break 'dispatch self.run_special_form_in_frame(handler, sym_id, original_args);
                }
                FormHead::Nullary(call) => {
                    if !original_args.is_nil() {
                        break 'dispatch Err(
                            self.fixed_source_arity_error(original_fun, original_args)
                        );
                    }
                    #[cfg(feature = "vm-profile")]
                    crate::emacs_core::bytecode::vm::vm_profile::bump_subr(call.target);
                    // There are neither operands to stage nor optional slots
                    // to pad. The debugger still sees an evaluated frame.
                    let first_arg = self.bc_buf.len();
                    frame.promote(self, first_arg, 0);
                    break 'dispatch (call.function)(self);
                }
                FormHead::Unary(call) => {
                    if !original_args.is_cons() || !original_args.cons_cdr().is_nil() {
                        break 'dispatch Err(
                            self.fixed_source_arity_error(original_fun, original_args)
                        );
                    }
                    #[cfg(feature = "vm-profile")]
                    crate::emacs_core::bytecode::vm::vm_profile::bump_subr(call.target);
                    let evaluated = match self.eval_subr_call_args_onto_stack_counted(
                        original_args,
                        1,
                        SubrArgEvaluation::FixedSubr { max_args: 1 },
                        &mut frame,
                    ) {
                        Ok(evaluated) => evaluated,
                        Err(flow) => break 'dispatch Err(flow),
                    };
                    let value = self.bc_buf[evaluated.first_arg];
                    break 'dispatch (call.function)(self, value);
                }
                FormHead::Primitive(call) => {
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
                    crate::emacs_core::bytecode::vm::vm_profile::bump_subr(call.target);
                    let EvaluatedSourceArgs { first_arg, nargs } = match self
                        .eval_subr_call_args_onto_stack_counted(
                            original_args,
                            numargs,
                            SubrArgEvaluation::subr(call.max_args),
                            &mut frame,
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
                FormHead::Bytecode(func) => {
                    // Byte-code keeps its order: the dump stub is
                    // materialized before any argument is evaluated, and
                    // at dispatch rather than at classification.
                    let Some(bc_data) = func.get_bytecode_data() else {
                        break 'dispatch self.eval_cons_slow(
                            original_fun,
                            original_args,
                            &mut frame,
                            symbol_mode,
                            Some(sym_id),
                            Some(func),
                        );
                    };
                    let nargs = match self.value_list_len_or_error(original_args) {
                        Ok(nargs) => nargs,
                        Err(flow) => break 'dispatch Err(flow),
                    };
                    let EvaluatedSourceArgs { first_arg, nargs } = match self
                        .eval_lambda_call_args_onto_stack(func, original_args, nargs, &mut frame)
                    {
                        Ok(args) => args,
                        Err(flow) => break 'dispatch Err(flow),
                    };
                    break 'dispatch self
                        .execute_bytecode_call_from_stack(bc_data, first_arg, nargs, func);
                }
                FormHead::InterpretedClosure(func) => {
                    let nargs = match self.value_list_len_or_error(original_args) {
                        Ok(nargs) => nargs,
                        Err(flow) => break 'dispatch Err(flow),
                    };
                    let EvaluatedSourceArgs { first_arg, nargs } = match self
                        .eval_lambda_call_args_onto_stack(func, original_args, nargs, &mut frame)
                    {
                        Ok(args) => args,
                        Err(flow) => break 'dispatch Err(flow),
                    };
                    // What the full resolution reaches for a `Lambda`
                    // cell: `funcall_general_untraced`'s Lambda arm is
                    // `apply_lambda`, with no frame of its own and no
                    // debug-on-call.
                    break 'dispatch self.apply_closure_from_bc_stack(func, first_arg, nargs);
                }
                FormHead::Resolve(cell) => cell,
            };

            self.eval_cons_slow(
                original_fun,
                original_args,
                &mut frame,
                symbol_mode,
                Some(sym_id),
                prefetched_cell,
            )
        };
        frame.finish(self, dispatch_result)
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
    fn retire_cons_frame(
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
            let can_pop = if args.is_unevalled() {
                true
            } else if let Some(span) = args.as_bc_stack_span() {
                if let Some(frame) = self.sequence_temp_root_frames.last() {
                    let start = span.start();
                    let end = start.saturating_add(span.len());
                    self.publish_bc_span_call_roots(frame.call_base, start, end);
                }
                true
            } else {
                false
            };
            if can_pop {
                // SAFETY: this is the top Backtrace with no exit debugger and no
                // owned argument slot. Unbinding it has no further work.
                unsafe { self.specpdl.set_len(count) };
                self.bc_buf.truncate(stack_base);
                return result;
            }
        }
        self.retire_cons_frame_slow(count, stack_base, result)
    }

    #[inline(never)]
    fn retire_cons_frame_slow(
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

    #[inline]
    fn eval_lambda_call_args_onto_stack(
        &mut self,
        func: Value,
        original_args: Value,
        numargs: usize,
        frame: &mut SourceConsFrame,
    ) -> Result<EvaluatedSourceArgs, Flow> {
        let mut operands = SourceCallOperands::new(self, original_args, Some(func));
        // GNU apply_lambda freezes NEXT before each child and keeps the
        // original count. A shortened list supplies forms NIL.
        for _ in 0..numargs {
            operands.evaluate_frozen(self)?;
        }
        Ok(operands.finish(self, frame, Some(numargs)))
    }

    #[inline(always)]
    fn eval_subr_call_args_onto_stack_counted(
        &mut self,
        original_args: Value,
        numargs: usize,
        evaluation: SubrArgEvaluation,
        frame: &mut SourceConsFrame,
    ) -> Result<EvaluatedSourceArgs, Flow> {
        match evaluation {
            SubrArgEvaluation::FixedSubr { max_args: 1 } if numargs == 1 => {
                // The original spine was already checked and no Lisp has
                // run since then. The single current argument is a cons.
                let mut operands = SourceCallOperands::new(self, original_args, None);
                operands.evaluate_live_cons(self)?;
                Ok(operands.finish(self, frame, Some(numargs)))
            }
            SubrArgEvaluation::FixedSubr { max_args } => {
                self.eval_fixed_subr_call_args_onto_stack(original_args, numargs, max_args, frame)
            }
            SubrArgEvaluation::Many => {
                self.eval_many_subr_call_args_onto_stack(original_args, numargs, frame)
            }
        }
    }

    #[inline(never)]
    fn eval_fixed_subr_call_args_onto_stack(
        &mut self,
        original_args: Value,
        numargs: usize,
        max_args: usize,
        frame: &mut SourceConsFrame,
    ) -> Result<EvaluatedSourceArgs, Flow> {
        let mut operands = SourceCallOperands::new(self, original_args, None);
        for _ in 0..max_args {
            if operands.next.is_cons() {
                operands.evaluate_live_cons(self)?;
            } else if operands.next.is_nil() {
                // GNU evals NIL for every omitted fixed slot, including any
                // lexical or dynamic binding. This path cannot collect, run
                // Lisp, park, or signal, so one lookup supplies the suffix.
                let padding = self.eval_nil_constant_fast();
                self.bc_buf.resize(operands.first_arg + max_args, padding);
                break;
            } else {
                return Err(self.listp_error(operands.next));
            }
        }
        Ok(operands.finish(self, frame, Some(numargs)))
    }

    #[inline(always)]
    fn eval_many_subr_call_args_onto_stack(
        &mut self,
        original_args: Value,
        numargs: usize,
        frame: &mut SourceConsFrame,
    ) -> Result<EvaluatedSourceArgs, Flow> {
        let mut operands = SourceCallOperands::new(self, original_args, None);
        for _ in 0..numargs {
            if !operands.next.is_cons() {
                break;
            }
            operands.evaluate_frozen(self)?;
        }
        Ok(operands.finish(self, frame, None))
    }

    /// The full resolution of a head the cached classification declined to
    /// decide.  Verbatim the old dispatcher tail: overrides, symbol/cons
    /// indirection, autoloads, aliased special forms, macros, the direct subr
    /// entry, callable validation and the generic call.  Out of line: this is
    /// the cold arm, and the hot dispatcher should not carry its body in its
    /// instruction footprint.
    #[inline(never)]
    fn eval_cons_slow(
        &mut self,
        original_fun: Value,
        original_args: Value,
        frame: &mut SourceConsFrame,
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
        let EvaluatedSourceArgs { first_arg, nargs } = match direct_subr_entry {
            Some((_, entry, _)) => self.eval_subr_call_args_onto_stack_counted(
                original_args,
                numargs,
                SubrArgEvaluation::subr(entry.max_args),
                frame,
            )?,
            None => self.eval_lambda_call_args_onto_stack(func, original_args, numargs, frame)?,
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
