//! Function application: closures, arity checks, argument binding, and the funcall/apply paths (GNU eval.c funcall_lambda / apply_lambda).
//!
//! Moved out of `eval/mod.rs` unchanged; a child module of `eval` so it keeps
//! the same view of `Context` and the parent's private items (`use super::*`).

use super::*;
#[cfg(feature = "jit")]
use crate::emacs_core::bytecode::ByteCodeFunctionExt;
use crate::emacs_core::bytecode::value_api::TaggedValueBytecodeExt;
use crate::emacs_core::eval::subr_abi::SubrValueExt;
use crate::emacs_core::jit::RuntimeStateTieringExt;

/// GNU `safe_funcall` (`eval.c:3229-3242`) vs `dsafe__call` (`xdisp.c:3113-3142`).
#[derive(Clone, Copy)]
enum SafeCallPolicy {
    /// `safe_funcall`: bind `inhibit-redisplay`, catch signals with `Qt`, no
    /// `inhibit-quit`, no `redisplay_counter` abort.
    Safe,
    /// `dsafe__call`: bind `inhibit-redisplay` (and `inhibit-quit` when
    /// requested), catch signals with `Qt`, and throw `top-level` if
    /// `redisplay_counter` changed during the call.
    DisplaySafe { inhibit_quit: bool },
}
/// The GC root that keeps an interpreted callable alive for one
/// [`Context::apply_lambda`] call.
#[derive(Clone, Copy)]
pub(crate) enum CallableRoot<'a> {
    /// No traced carrier holds the callable: `apply_lambda` pushes a
    /// specpdl `GcRoot` for the closure, its body and its environment.
    Specpdl,
    /// The caller witnessed the callable in a GC-traced carrier that
    /// outlives the call, so no specpdl root is pushed.
    Witnessed(RootedCallable<'a>),
}

/// Zero-sized proof that a callable is held by a GC-traced carrier for the
/// whole call: the caller's `bc_buf` operand span, or the specpdl
/// `Backtrace` entry recorded for this call.
///
/// Constructible only through the carrier-named constructors below. A
/// borrowed lifetime cannot express the invariant: the witness has to
/// survive into `&mut Context` dispatch, so it borrows nothing. The
/// constructors verify the carrier in debug builds and compile away in
/// release; the type makes every call site state which carrier roots its
/// callable, and an unrooted site must spell out [`CallableRoot::Specpdl`].
#[derive(Clone, Copy)]
pub(crate) struct RootedCallable<'a> {
    _scope: std::marker::PhantomData<&'a ()>,
}

impl<'a> RootedCallable<'a> {
    /// `ctx.bc_buf[func_slot]` holds `function` inside the caller's live
    /// span; the "bc" root group traces every slot for the whole call.
    #[inline(always)]
    #[doc(hidden)]
    pub fn from_bc_span(ctx: &Context, func_slot: usize, function: Value) -> Self {
        debug_assert_eq!(
            ctx.bc_buf.get(func_slot).map(|value| value.bits()),
            Some(function.bits()),
            "the witnessed bc_buf slot must hold the callable"
        );
        Self {
            _scope: std::marker::PhantomData,
        }
    }

    /// The specpdl `Backtrace` entry at `base` records `function`; the
    /// "specpdl" root group traces it until the call's token is popped.
    #[inline(always)]
    #[doc(hidden)]
    pub fn from_backtrace(ctx: &Context, base: usize, function: Value) -> Self {
        debug_assert!(
            matches!(
                ctx.specpdl.get(base),
                Some(
                    SpecBinding::Backtrace { function: recorded, .. }
                        | SpecBinding::Backtrace1 { function: recorded, .. }
                        | SpecBinding::Backtrace2 { function: recorded, .. }
                        | SpecBinding::BacktraceNative { function: recorded, .. }
                ) if recorded.bits() == function.bits()
            ),
            "the witnessed specpdl entry must hold the callable"
        );
        Self {
            _scope: std::marker::PhantomData,
        }
    }
}

cached_symbol_id!(optional_arg_symbol, "&optional");
cached_symbol_id!(rest_arg_symbol, "&rest");

/// One traced slot holding a body sequence's rest across one form's
/// evaluation: GNU Fprogn's `body` local (eval.c:433-446), which lives in
/// the C frame and stays conservatively scanned while the form runs.
///
/// Constructible only by [`Context::push_saved_continuation`], and its slot
/// index is private, so no other code can re-point an arbitrary arena entry.
/// The token is valid only inside the sequence temp-root scope that created
/// it; that scope's restore releases the slot on success, error and
/// thread-block returns. It must not outlive that scope or move to another
/// Context.
#[derive(Clone, Copy, Debug)]
pub(super) struct SavedContinuationRoot {
    slot: usize,
}

impl SavedContinuationRoot {
    #[inline]
    #[doc(hidden)]
    pub fn new(slot: usize) -> Self {
        Self { slot }
    }

    #[inline]
    #[doc(hidden)]
    pub fn slot(self) -> usize {
        self.slot
    }
}

/// Restore only this synchronous callback's failed native activation. Its
/// saved prefix belongs to the current mutator thread's existing scratch roots;
/// no root snapshot crosses threads. Keep the TLS address and borrow machinery
/// out of the successful callback's live state across the native entry.
#[cfg(feature = "jit")]
#[cold]
#[inline(never)]
fn restore_failed_callback_roots(saved_len: usize) {
    restore_scratch_gc_roots(saved_len);
}

#[cfg(all(test, feature = "jit"))]
static TEST_NMJIT_POLL_RELOC_FUNC: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

#[cfg(all(test, feature = "jit"))]
static TEST_NMJIT_POLL_RELOC_ARG0: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

#[cfg(all(test, feature = "jit"))]
static TEST_NMJIT_FORCE_CALL_ERROR_AFTER: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

#[cfg(all(test, feature = "jit"))]
static TEST_NMJIT_FORCE_GC_BEFORE_CALL: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

#[cfg(all(test, feature = "jit"))]
static TEST_MAIN_NMJIT_ENTERED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Outcome of a Main-thread `nmjit` OSR attempt (`Slice 3.3b`).
#[cfg(feature = "jit")]
pub(crate) enum NmjitOsrMainRun {
    /// Background compilation is in flight (or just enqueued); keep interpreting
    /// and retry on a later back-edge wrap.
    Pending,
    /// OSR did not transfer (ineligible, prologue guard rejected before any
    /// loop iteration, or era closed); latch `osr_tried` and stay interpreted.
    NoTransfer,
    /// Native OSR completed the bytecode frame and produced its return value.
    Returned(Value),
    /// Native OSR exited via a Lisp signal/throw/quit flow (propagated directly
    /// with zero legacy TLS stash).
    Flow(Flow),
    /// Native OSR deopted mid-body with an exact frame-ful bytecode state.
    DeoptAt {
        pc: usize,
        operands: Vec<Value>,
        handler_depth: usize,
        retry_allowed: bool,
    },
}

#[cfg(feature = "jit")]
enum NmjitMainRunResult {
    Returned(Value),
    Flow(Flow),
    DeoptAt {
        pc: usize,
        operands: Vec<Value>,
        handler_depth: usize,
    },
    NonLocalFlowAt {
        operands: Vec<Value>,
        handler_depth: usize,
        flow: Flow,
    },
    EntryFallback,
    /// Cold `maybe_quit()` ran Lisp before native entry pinned an anchor; the
    /// previously-probed `dispatch` may have been retired and reclaimed, so we
    /// never dereference it. Callers fall back cleanly with GC-relocated args
    /// (and OSR allows retrying on a later back-edge wrap).
    RetryAfterQuit,
}

impl Context {
    #[cfg(all(test, feature = "jit"))]
    pub(crate) fn arm_nmjit_poll_relocate_and_deopt_for_test(new_func: Value, new_arg0: Value) {
        TEST_NMJIT_POLL_RELOC_FUNC.store(new_func.bits(), std::sync::atomic::Ordering::Release);
        TEST_NMJIT_POLL_RELOC_ARG0.store(new_arg0.bits(), std::sync::atomic::Ordering::Release);
    }

    /// Arm a one-shot test fault that makes the `nth` `on_call` transition
    /// return `NmjitCallStatus::Error` without setting `poll_flow` (`S3`
    /// fail-closed regression test: verifies side effects never re-run).
    #[cfg(all(test, feature = "jit"))]
    pub(crate) fn arm_nmjit_force_call_error_after_for_test(calls_before_error: usize) {
        TEST_NMJIT_FORCE_CALL_ERROR_AFTER
            .store(calls_before_error, std::sync::atomic::Ordering::Release);
    }

    /// Arm `count` full GC cycles inside `on_call`'s `maybe_quit()`-before-callee
    /// window (after staging `callee`/`args` onto `bc_buf`, before `ctx.apply`),
    /// testing `S2` rooting in the exact pre-`push_backtrace_frame` window.
    #[cfg(all(test, feature = "jit"))]
    pub(crate) fn arm_nmjit_force_gc_before_call_for_test(count: usize) {
        TEST_NMJIT_FORCE_GC_BEFORE_CALL.store(count, std::sync::atomic::Ordering::Release);
    }

    /// Monotonic count of Main-thread compiled `nmjit` native dispatches
    /// entered (incremented with `Release` immediately before entering native
    /// code, after pre-entry `maybe_quit()` has passed). Lets concurrency
    /// tests synchronize cross-thread signals deterministically without sleeps.
    #[cfg(all(test, feature = "jit"))]
    pub(crate) fn main_nmjit_entered_for_test() -> u64 {
        TEST_MAIN_NMJIT_ENTERED.load(std::sync::atomic::Ordering::Acquire)
    }
    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    #[doc(hidden)]
    pub fn make_interpreted_closure_with_expr_runtime_hook(
        &mut self,
        params_value: Value,
        body_value: Value,
        env_value: Value,
        docstring_value: Value,
        iform_value: Value,
    ) -> EvalResult {
        let root_scope = self.save_specpdl_roots();
        self.push_specpdl_root(params_value);
        self.push_specpdl_root(body_value);
        self.push_specpdl_root(env_value);
        self.push_specpdl_root(docstring_value);
        self.push_specpdl_root(iform_value);

        if !env_value.is_nil() {
            let closure_hook = self.visible_variable_value_or_nil_by_id(
                internal_make_interpreted_closure_function_symbol(),
            );
            if !closure_hook.is_nil() {
                self.push_specpdl_root(closure_hook);
                let result = self.apply(
                    closure_hook,
                    vec![
                        params_value,
                        body_value,
                        env_value,
                        docstring_value,
                        iform_value,
                    ],
                );
                self.restore_specpdl_roots(root_scope);
                return result;
            }
        }

        let result = builtins::symbols::make_interpreted_closure_from_parts(
            &params_value,
            &body_value,
            &env_value,
            Some(&docstring_value),
            Some(&iform_value),
        );
        self.restore_specpdl_roots(root_scope);
        result
    }

    #[doc(hidden)]
    pub fn make_interpreted_closure_with_value_runtime_hook(
        &mut self,
        source_function: Value,
        params_value: Value,
        body_value: Value,
        env_value: Value,
        docstring_value: Value,
        iform_value: Value,
    ) -> EvalResult {
        let root_scope = self.save_specpdl_roots();
        self.push_specpdl_root(source_function);
        self.push_specpdl_root(params_value);
        self.push_specpdl_root(body_value);
        self.push_specpdl_root(env_value);
        self.push_specpdl_root(docstring_value);
        self.push_specpdl_root(iform_value);

        if !env_value.is_nil() {
            let closure_hook = self.visible_variable_value_or_nil_by_id(
                internal_make_interpreted_closure_function_symbol(),
            );
            if !closure_hook.is_nil() {
                self.push_specpdl_root(closure_hook);
                let result = if self.cconv_filter_call_applies(closure_hook) {
                    self.cconv_filter_call(
                        closure_hook,
                        params_value,
                        body_value,
                        env_value,
                        docstring_value,
                        iform_value,
                    )
                } else {
                    self.apply(
                        closure_hook,
                        vec![
                            params_value,
                            body_value,
                            env_value,
                            docstring_value,
                            iform_value,
                        ],
                    )
                };
                self.restore_specpdl_roots(root_scope);
                return result;
            }
        }

        let result = builtins::symbols::make_interpreted_closure_from_parts(
            &params_value,
            &body_value,
            &env_value,
            Some(&docstring_value),
            Some(&iform_value),
        );
        self.restore_specpdl_roots(root_scope);
        result
    }

    #[doc(hidden)]
    pub fn eval_dynamic_documentation_value(
        &mut self,
        value: Value,
    ) -> Result<Option<Value>, Flow> {
        let symbol_mode = self.symbol_mode();
        if !value.is_cons()
            || value.cons_car().as_symbol_name(symbol_mode) != Some(":documentation")
        {
            return Ok(None);
        }

        let tail = value.cons_cdr();
        if tail.is_nil() {
            return Ok(Some(Value::NIL));
        }
        if !tail.is_cons() {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("listp"), value],
            ));
        }

        self.eval_value(&tail.cons_car()).map(Some)
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn push_backtrace_frame(&mut self, function: Value, args: &[Value]) {
        // Each arm builds its entry in the specpdl slot itself
        // (`push_specpdl_with`): `Vec::push` copied it there from a stack
        // temporary, a store-forwarding stall on every callback frame.
        match args {
            [arg] => {
                let arg = *arg;
                self.push_specpdl_with(|| SpecBinding::Backtrace1 {
                    function,
                    arg,
                    debug_on_exit: false,
                });
            }
            [arg0, arg1] => {
                let (arg0, arg1) = (*arg0, *arg1);
                self.push_specpdl_with(|| SpecBinding::Backtrace2 {
                    function,
                    arg0,
                    arg1,
                });
            }
            _ => {
                let args = self.backtrace_args_from_slice(args);
                self.push_specpdl_with(|| SpecBinding::Backtrace {
                    function,
                    args,
                    debug_on_exit: false,
                });
            }
        }
    }

    /// Backtrace push for a native (JIT) caller: args live in the generated
    /// code's call-args slot. Reads them in place — the common 1-2 arity
    /// cases go straight into the compact specpdl forms with no intermediate
    /// collection (the SmallVec built merely to pass `&[Value]` was a
    /// measured ~30 Ir/call tax on native-to-native recursion).
    ///
    /// Inlined into the JIT call shims: out of line, the call and its
    /// prologue were a third of its ~30 instructions (GNU's
    /// `record_in_backtrace` is a handful of stores).
    ///
    /// # Safety
    /// `args_ptr` must address `nargs` valid tagged words, alive for the
    /// duration of this call (the caller's call-args slot).
    #[inline(always)]
    #[doc(hidden)]
    pub unsafe fn push_backtrace_frame_from_native_args(
        &mut self,
        function: Value,
        args_ptr: *const i64,
        nargs: usize,
    ) {
        // Reserve BEFORE constructing the entry, and write within each arm.
        // Joining the variants into a local before reserving made LLVM build
        // a 32-byte stack temporary even with ptr::write below. Its wide copy
        // loads stalled on the preceding narrow stores in native call shims.
        // A full specpdl takes the whole push out of line, so no argument of
        // this one has to survive a call on the way to the write.
        let len = self.specpdl.len();
        if len == self.specpdl.capacity() {
            // SAFETY: forwarded from this function's contract.
            return unsafe {
                self.push_backtrace_frame_from_native_args_grow(function, args_ptr, nargs)
            };
        }
        // SAFETY: the slot at `len` is uninitialised spare capacity (checked
        // above), written before the length grows to cover it. The caller's
        // native argument buffer remains valid throughout the frame's life.
        unsafe {
            let slot = self.specpdl.as_mut_ptr().add(len);
            let read = |i: usize| unsafe {
                /* SAFETY: real Value word */
                Value::from_bits(*args_ptr.add(i) as usize)
            };
            match nargs {
                1 => slot.write(SpecBinding::Backtrace1 {
                    function,
                    arg: read(0),
                    debug_on_exit: false,
                }),
                // LLVM merges these two reads into one 16-byte load, which
                // cannot forward from the caller's two 8-byte argument stores
                // (one store-forwarding block per call; 102M on listlen-tc).
                // Both known fixes were measured and REJECTED (2026-09-24):
                // volatile reads (+0.85% instructions and no cycle win on
                // listlen-tc, whose calls are bound by deep-stack cache
                // misses) and recording arity 2 as `BacktraceNative` (LLVM
                // tail-merged the arms: +1.7 instructions on every
                // one-argument call). Either edit also shifted this shim's
                // code layout enough to cost fibn's recursive calls ~12% in
                // cycles at identical instruction counts, so leave the arm
                // byte-for-byte alone unless a change is measured in cycles.
                2 => slot.write(SpecBinding::Backtrace2 {
                    function,
                    arg0: read(0),
                    arg1: read(1),
                }),
                // The other arities retain a pointer into the caller's
                // frame, which remains readable by backtrace and GC walks.
                _ => slot.write(SpecBinding::BacktraceNative {
                    function,
                    args_ptr,
                    nargs: nargs as u32,
                }),
            }
            self.specpdl.set_len(len + 1);
        }
    }

    /// [`Self::push_backtrace_frame_from_native_args`] on a full specpdl:
    /// grow it, then push. The whole push is out of line so that on the hot
    /// path nothing is live across a call before the entry is written: a
    /// speculated call's frame word, its symbol, is dead after the push, and
    /// keeping it across an inline `reserve` cost the spec shim a register
    /// move on every call.
    ///
    /// # Safety
    /// As [`Self::push_backtrace_frame_from_native_args`].
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub unsafe fn push_backtrace_frame_from_native_args_grow(
        &mut self,
        function: Value,
        args_ptr: *const i64,
        nargs: usize,
    ) {
        self.specpdl.reserve(1);
        // SAFETY: forwarded; the push now finds spare capacity.
        unsafe { self.push_backtrace_frame_from_native_args(function, args_ptr, nargs) }
    }

    /// Make every `BacktraceNative` entry that reads the argument slot at
    /// ARGS_PTR self-contained, while that slot is still live.
    ///
    /// Called only on contained-panic paths, where the entry would otherwise
    /// outlive the slot: a pusher that returns to its JIT caller with the
    /// panic marker set leaves its frame for the caller leaf's healing exit,
    /// and the caller's call-args slot dies when that leaf exits -- before the
    /// deferred unwind that retires the frame, while a GC (the panic
    /// message's allocation, an `unwind-protect` cleanup) or `backtrace` can
    /// still read through the pointer. GNU never has this state:
    /// `unwind_to_catch` unbinds before it longjmps (eval.c:1449, :1461).
    ///
    /// One or two arguments keep their exact values in the compact shapes.
    /// Any other count keeps the function (the frame still counts, and roots
    /// its function) and drops the words: the owned side stack is no home,
    /// because the caller leaf's heal truncates it to the leaf's entry
    /// length (`restore_jit_shim_boundary`). Panic recovery only.
    ///
    /// # Safety
    /// ARGS_PTR's words must still be readable (the frame that owns the slot
    /// is live), for as many words as any matching entry records.
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub unsafe fn detach_native_frames_into(&mut self, args_ptr: *const i64) {
        for index in (0..self.specpdl.len()).rev() {
            let SpecBinding::BacktraceNative {
                function,
                args_ptr: frame_args,
                nargs,
            } = self.specpdl[index]
            else {
                continue;
            };
            if frame_args != args_ptr {
                continue;
            }
            // SAFETY: the slot is live (this function's contract) and holds
            // the `nargs` words the entry recorded.
            let read = |i: usize| unsafe {
                /* SAFETY: real Value word */
                Value::from_bits(unsafe { *frame_args.add(i) } as usize)
            };
            self.specpdl[index] = match NativeFrameArity::of(nargs) {
                NativeFrameArity::One => SpecBinding::Backtrace1 {
                    function,
                    arg: read(0),
                    debug_on_exit: false,
                },
                NativeFrameArity::Two => SpecBinding::Backtrace2 {
                    function,
                    arg0: read(0),
                    arg1: read(1),
                },
                NativeFrameArity::Zero | NativeFrameArity::Many => SpecBinding::Backtrace {
                    function,
                    args: BacktraceArgs::evaluated0(),
                    debug_on_exit: false,
                },
            };
            tracing::debug!(
                target: "neovm::backtrace",
                nargs,
                "contained panic: native frame detached from its argument slot"
            );
        }
    }

    /// A native pusher's contained-panic exit: pop its own frame when it is
    /// still the balanced top, and otherwise detach whatever entries still
    /// read the caller's slot at ARGS_PTR, which dies when the caller leaf
    /// exits (see [`Self::detach_native_frames_into`]).
    ///
    /// # Safety
    /// As [`Self::detach_native_frames_into`].
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub unsafe fn pop_or_detach_native_frame(&mut self, count: usize, args_ptr: *const i64) {
        if !self.pop_native_backtrace_frame(count) {
            // SAFETY: forwarded from the caller.
            unsafe { self.detach_native_frames_into(args_ptr) };
        }
    }

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    #[doc(hidden)]
    pub fn push_backtrace_frame_owned(&mut self, function: Value, args: LispArgVec) {
        match args.as_slice() {
            [arg] => {
                self.specpdl.push(SpecBinding::Backtrace1 {
                    function,
                    arg: *arg,
                    debug_on_exit: false,
                });
                return;
            }
            [arg0, arg1] => {
                self.specpdl.push(SpecBinding::Backtrace2 {
                    function,
                    arg0: *arg0,
                    arg1: *arg1,
                });
                return;
            }
            _ => {}
        }
        let args = self.backtrace_args_from_owned(args);
        self.specpdl.push(SpecBinding::Backtrace {
            function,
            args,
            debug_on_exit: false,
        });
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn push_backtrace_frame_from_bc_stack(
        &mut self,
        function: Value,
        args_start: usize,
        nargs: usize,
    ) -> BytecodeBacktraceFrame {
        debug_assert!(
            args_start
                .checked_add(nargs)
                .is_some_and(|end| end <= self.bc_buf.len()),
            "bytecode backtrace arguments must be a live caller-stack span"
        );
        // The oversized span takes its own cold push, so this arm's token is
        // the bare base: no ownership flag is merged in on every `Bcall`.
        let Some(span) = BytecodeBacktraceSpan::try_new(args_start, nargs) else {
            return self.push_oversized_backtrace_frame_from_bc_stack(function, args_start, nargs);
        };
        let base = self.specpdl.len();
        // As for native frames, reserve before constructing the entry. A
        // Vec::push kept a temporary whose wide copy stalled on its narrow
        // field stores in the resolved-builtin call path.
        if base == self.specpdl.capacity() {
            self.specpdl.reserve(1);
        }
        // SAFETY: the reserved slot is uninitialised spare capacity. Write
        // the complete entry before publishing it through the vector length.
        // The descriptor retains indices into bc_buf, so growing specpdl
        // cannot invalidate the argument span; no Lisp or GC runs here.
        unsafe {
            self.specpdl
                .as_mut_ptr()
                .add(base)
                .write(SpecBinding::Backtrace {
                    function,
                    args: BacktraceArgs::evaluated_bc_stack(span),
                    debug_on_exit: false,
                });
            self.specpdl.set_len(base + 1);
        }
        BytecodeBacktraceFrame::new(base, false)
    }

    /// [`Self::push_backtrace_frame_from_bc_stack`] for a span too large for
    /// the compact descriptor: the arguments are copied out, and the token
    /// records that the frame owns that copy.
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub fn push_oversized_backtrace_frame_from_bc_stack(
        &mut self,
        function: Value,
        args_start: usize,
        nargs: usize,
    ) -> BytecodeBacktraceFrame {
        let base = self.specpdl.len();
        let args = self.backtrace_args_from_oversized_bc_stack(args_start, nargs);
        self.specpdl.push(SpecBinding::Backtrace {
            function,
            args,
            debug_on_exit: false,
        });
        BytecodeBacktraceFrame::new(base, true)
    }

    /// Semantic fallback for a bytecode stack span too large for the compact
    /// descriptor. Keep it out of the ordinary Bcall instruction stream: a
    /// packed span covers every normally allocatable frame, while this path
    /// must retain behavior rather than impose a representation limit.
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub fn backtrace_args_from_oversized_bc_stack(
        &mut self,
        args_start: usize,
        nargs: usize,
    ) -> BacktraceArgs {
        let values = LispArgVec::from_slice(&self.bc_buf[args_start..args_start + nargs]);
        BacktraceArgs::evaluated(self.store_backtrace_args(values))
    }

    /// Push a backtrace frame for a special-form call (`nargs == UNEVALLED`
    /// in GNU eval.c:2585). `original_args` is the cons list of un-evaluated
    /// argument forms — XCDR of the original form. The walker emits
    /// `(nil FUNC FORMS FLAGS)` for these frames.
    #[cfg(test)]
    #[doc(hidden)]
    pub fn push_unevalled_backtrace_frame(&mut self, function: Value, original_args: Value) {
        self.specpdl.push(SpecBinding::Backtrace {
            function,
            args: BacktraceArgs::unevalled(original_args),
            debug_on_exit: false,
        });
    }

    /// [`Self::push_unevalled_backtrace_frame`] for the cons form `eval_sub`
    /// is evaluating (GNU `record_in_backtrace`): its argument forms are a
    /// cons's cdr, so the reserved-tag check is debug-only.
    ///
    /// Written into its final slot like [`Self::record_save_excursion`]:
    /// `Vec::push` built a wide stack temporary for the entry and copied it,
    /// which stalls on the narrow stores every cons form pays.
    #[inline(always)]
    #[doc(hidden)]
    pub fn push_unevalled_form_frame(&mut self, function: Value, original_args: Value) {
        let count = self.specpdl.len();
        self.specpdl.reserve(1);
        self.specpdl.spare_capacity_mut()[0].write(SpecBinding::Backtrace {
            function,
            args: BacktraceArgs::unevalled_form_args(original_args),
            debug_on_exit: false,
        });
        // SAFETY: reserve ensured a spare slot and write initialized it above.
        // Publishing the length makes the entry visible to the root walk;
        // reserving Rust memory and writing the entry cannot run Lisp or GC.
        unsafe { self.specpdl.set_len(count + 1) };
    }

    #[inline]
    #[doc(hidden)]
    pub fn store_backtrace_args(&mut self, args: LispArgVec) -> usize {
        let index = self.backtrace_args_stack.len();
        self.backtrace_args_stack.push(args);
        index
    }

    #[inline]
    #[doc(hidden)]
    pub fn backtrace_args_from_slice(&mut self, args: &[Value]) -> BacktraceArgs {
        match args {
            [] => BacktraceArgs::evaluated0(),
            _ => BacktraceArgs::evaluated(self.store_backtrace_args(LispArgVec::from_slice(args))),
        }
    }

    #[inline]
    #[doc(hidden)]
    pub fn backtrace_args_from_owned(&mut self, args: LispArgVec) -> BacktraceArgs {
        if args.is_empty() {
            BacktraceArgs::evaluated0()
        } else {
            BacktraceArgs::evaluated(self.store_backtrace_args(args))
        }
    }

    /// Keep deferred-cleanup backtraces independent of the argument stores
    /// a contained-panic recovery is about to retire. GNU's backtrace walk
    /// reports the original evaluated values (eval.c:4026-4031), not whatever
    /// later calls happen to write into the same indexed slots.
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub fn retain_backtrace_args_for_recovery(
        &mut self,
        retained_bc_len: usize,
        retained_args_len: usize,
    ) {
        struct RetainedFrame {
            index: usize,
            function: Value,
            args: LispArgVec,
            debug_on_exit: bool,
        }
        let mut retained = Vec::new();
        for (index, entry) in self.specpdl.iter().enumerate() {
            let SpecBinding::Backtrace {
                function,
                args,
                debug_on_exit,
            } = entry
            else {
                continue;
            };
            let loses_storage = match args.view() {
                BacktraceArgsView::Unevalled(_) | BacktraceArgsView::Evaluated0 => false,
                BacktraceArgsView::Evaluated(index) => index >= retained_args_len,
                BacktraceArgsView::EvaluatedBcStack(span) => {
                    span.start().saturating_add(span.len()) > retained_bc_len
                }
            };
            if loses_storage {
                retained.push(RetainedFrame {
                    index,
                    function: *function,
                    args: self.backtrace_args_values(args),
                    debug_on_exit: *debug_on_exit,
                });
            }
        }
        // Only Rust allocation occurs while these temporary copies are not
        // traced: no Lisp allocation, collection or safepoint is permitted.
        // Read every old descriptor before truncation, then republish in
        // specpdl order so owned vectors still unwind in LIFO order.
        self.backtrace_args_stack.truncate(retained_args_len);
        for frame in retained {
            self.specpdl[frame.index] = match frame.args.as_slice() {
                [arg] => SpecBinding::Backtrace1 {
                    function: frame.function,
                    arg: *arg,
                    debug_on_exit: frame.debug_on_exit,
                },
                [arg0, arg1] if !frame.debug_on_exit => SpecBinding::Backtrace2 {
                    function: frame.function,
                    arg0: *arg0,
                    arg1: *arg1,
                },
                _ => SpecBinding::Backtrace {
                    function: frame.function,
                    args: self.backtrace_args_from_owned(frame.args),
                    debug_on_exit: frame.debug_on_exit,
                },
            };
        }
    }

    #[cfg(test)]
    #[doc(hidden)]
    pub fn evaluated_backtrace_from_slice(
        &mut self,
        function: Value,
        debug_on_exit: bool,
        args: &[Value],
    ) -> SpecBinding {
        match args {
            [arg] => SpecBinding::Backtrace1 {
                function,
                arg: *arg,
                debug_on_exit,
            },
            [arg0, arg1] if !debug_on_exit => SpecBinding::Backtrace2 {
                function,
                arg0: *arg0,
                arg1: *arg1,
            },
            _ => SpecBinding::Backtrace {
                function,
                args: self.backtrace_args_from_slice(args),
                debug_on_exit,
            },
        }
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn release_backtrace_args(&mut self, args: &BacktraceArgs) {
        let Some(index) = args.owned_index() else {
            return;
        };
        self.release_owned_backtrace_args(index);
    }

    #[inline(never)]
    #[doc(hidden)]
    pub fn release_owned_backtrace_args(&mut self, index: usize) {
        if index >= self.backtrace_args_stack.len() {
            // A boundary may already have retired this slot. JIT recovery
            // normally retains surviving frames' values in new owned slots
            // before retiring the old argument stores.
            return;
        }
        debug_assert_eq!(
            index + 1,
            self.backtrace_args_stack.len(),
            "backtrace args stack should unwind in LIFO order"
        );
        if index + 1 == self.backtrace_args_stack.len() {
            self.backtrace_args_stack.pop();
        } else {
            self.backtrace_args_stack[index].clear();
        }
    }

    /// Test-only: observed depth of the backtrace args stack (containment
    /// regression tests assert deferred unwind returns it to its base).
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn backtrace_args_stack_len_for_test(&self) -> usize {
        self.backtrace_args_stack.len()
    }

    #[doc(hidden)]
    pub fn backtrace_args_values(&self, args: &BacktraceArgs) -> LispArgVec {
        match args.view() {
            BacktraceArgsView::Unevalled(value) => smallvec::smallvec![value],
            BacktraceArgsView::Evaluated0 => LispArgVec::new(),
            BacktraceArgsView::Evaluated(index) => self
                .backtrace_args_stack
                .get(index)
                .cloned()
                .unwrap_or_default(),
            BacktraceArgsView::EvaluatedBcStack(span) => {
                let start = span.start();
                let len = span.len();
                let end = start.saturating_add(len);
                if end <= self.bc_buf.len() {
                    LispArgVec::from_slice(&self.bc_buf[start..end])
                } else {
                    LispArgVec::new()
                }
            }
        }
    }

    /// The function of the innermost backtrace frame within `max_scan`
    /// specpdl entries of the top — GNU `record_in_backtrace`'s FUNCTION, as
    /// called (a symbol for `(foo ...)`). Read-only and cold: copies no
    /// arguments (the JIT names a leaf it is about to compile with this).
    #[cfg(feature = "jit")]
    #[doc(hidden)]
    pub fn innermost_backtrace_function(&self, max_scan: usize) -> Option<Value> {
        self.specpdl
            .iter()
            .rev()
            .take(max_scan)
            .find_map(SpecBinding::backtrace_function)
    }

    /// The function of the innermost backtrace frame within `max_scan`
    /// specpdl entries of the top for which `keep` holds: the caller a
    /// mapping builtin credits, skipping the builtin's own frame. `None` when
    /// that frame is still evaluating its arguments (GNU's UNEVALLED frame of
    /// an interpreted call): the mapping then ran in an argument of the call,
    /// not in the function's body. Read-only and cold.
    #[cfg(feature = "jit")]
    #[doc(hidden)]
    pub fn innermost_backtrace_function_where(
        &self,
        max_scan: usize,
        keep: impl Fn(Value) -> bool,
    ) -> Option<Value> {
        self.specpdl
            .iter()
            .rev()
            .take(max_scan)
            .filter_map(|entry| {
                let function = entry.backtrace_function()?;
                let unevalled = matches!(
                    entry,
                    SpecBinding::Backtrace { args, .. } if args.is_unevalled()
                );
                Some((function, unevalled))
            })
            .find(|&(function, _)| keep(function))
            .and_then(|(function, unevalled)| (!unevalled).then_some(function))
    }

    /// Copy the logical GNU backtrace fields from any compact physical frame.
    /// Backtrace inspection is cold; centralizing the representation split
    /// keeps callers exhaustive without putting a larger enum in the hot
    /// specpdl entry itself.
    #[doc(hidden)]
    pub fn backtrace_entry_values(
        &self,
        entry: &SpecBinding,
    ) -> Option<(Value, LispArgVec, bool, bool)> {
        match entry {
            SpecBinding::Backtrace {
                function,
                args,
                debug_on_exit,
            } => Some((
                *function,
                self.backtrace_args_values(args),
                *debug_on_exit,
                args.is_unevalled(),
            )),
            SpecBinding::Backtrace1 {
                function,
                arg,
                debug_on_exit,
            } => Some((*function, smallvec::smallvec![*arg], *debug_on_exit, false)),
            SpecBinding::Backtrace2 {
                function,
                arg0,
                arg1,
            } => Some((*function, smallvec::smallvec![*arg0, *arg1], false, false)),
            SpecBinding::BacktraceNative {
                function,
                args_ptr,
                nargs,
            } => {
                // SAFETY: variant contract — the caller's call-args slot
                // outlives this entry.
                let args = (0..*nargs as usize)
                    .map(|i| unsafe {
                        /* SAFETY: real Value word */
                        Value::from_bits(unsafe { *args_ptr.add(i) } as usize)
                    })
                    .collect();
                Some((*function, args, false, false))
            }
            _ => None,
        }
    }

    /// True when the specpdl entry at `index` is a backtrace frame at all --
    /// GNU's `eassert (pdl->kind == SPECPDL_BACKTRACE)`
    /// (`src/eval.c:146, 154`, `src/lisp.h:3736`).
    #[doc(hidden)]
    pub fn specpdl_entry_is_backtrace(&self, index: usize) -> bool {
        matches!(
            self.specpdl.get(index),
            Some(
                SpecBinding::Backtrace { .. }
                    | SpecBinding::Backtrace1 { .. }
                    | SpecBinding::Backtrace2 { .. }
                    | SpecBinding::BacktraceNative { .. }
            )
        )
    }

    /// GNU `Fdefvaralias`'s specpdl scan (`src/eval.c:702-711`): is SYMBOL
    /// dynamically rebound anywhere on the current binding stack?
    ///
    /// GNU walks from `specpdl_ptr` down to `specpdl` -- the *whole* stack, not
    /// the current frame -- and compares with `EQ`, so no alias resolution
    /// happens: the question is about this exact symbol.  A binding that has
    /// already been unwound is gone from the stack and therefore not found,
    /// which is the difference between rows 1 and 2 of `tmp/l183-p6.el`.
    #[doc(hidden)]
    pub fn symbol_is_let_bound(&self, symbol: SymId) -> bool {
        self.specpdl
            .iter()
            .rev()
            .any(|entry| entry.let_bound_symbol() == Some(symbol))
            || self.owner_binds(symbol)
    }

    /// Re-anchor the backtrace frame at `index`, which compiled code pushed
    /// for an inlined call, onto the caller's operand stack that a chain
    /// resume has just seeded at `bc_buf[args_start..args_start + nargs]`
    /// (`Vm::run_resumed_chain`).
    ///
    /// A `BacktraceNative` entry reads its arguments through the physical
    /// leaf's call-args slot, which died when the leaf returned its deopt
    /// status; it becomes the bytecode-stack shape a Tier-0 `Bcall` pushes
    /// (`push_backtrace_frame_from_bc_stack`), naming the same function. A
    /// bytecode-stack entry gets the new span and keeps its `debug_on_exit`
    /// bit. `Backtrace1`, `Backtrace2` and an owned `Backtrace` already hold
    /// their argument values and stay as they are: the frame's function, its
    /// arguments and its flag are what a reader sees, and none changes.
    ///
    /// Returns whether `index` holds a backtrace frame at all; anything else
    /// means the deopt metadata named the wrong entry.
    #[cfg_attr(not(test), allow(dead_code))] // until the JIT reads deopt chains back
    #[doc(hidden)]
    pub fn rebind_resumed_backtrace_frame(
        &mut self,
        index: usize,
        args_start: usize,
        nargs: usize,
    ) -> bool {
        debug_assert!(
            args_start
                .checked_add(nargs)
                .is_some_and(|end| end <= self.bc_buf.len()),
            "a resumed frame's arguments must be a live caller-stack span"
        );
        let Some(span) = BytecodeBacktraceSpan::try_new(args_start, nargs) else {
            // An `Op::Call` takes at most u16::MAX arguments, which the span
            // always holds; keep whatever self-contained shape is there.
            return self.specpdl_entry_is_backtrace(index);
        };
        match self.specpdl.get_mut(index) {
            Some(entry @ SpecBinding::BacktraceNative { .. }) => {
                let SpecBinding::BacktraceNative { function, .. } = *entry else {
                    unreachable!("matched just above")
                };
                *entry = SpecBinding::Backtrace {
                    function,
                    args: BacktraceArgs::evaluated_bc_stack(span),
                    debug_on_exit: false,
                };
                true
            }
            Some(SpecBinding::Backtrace { args, .. }) => {
                if args.as_bc_stack_span().is_some() {
                    *args = BacktraceArgs::evaluated_bc_stack(span);
                }
                true
            }
            Some(SpecBinding::Backtrace1 { .. } | SpecBinding::Backtrace2 { .. }) => true,
            _ => false,
        }
    }

    /// GNU `backtrace_debug_on_exit` (`src/lisp.h:3733-3738`) for the frame at
    /// `index`, answering `false` for anything that is not a backtrace frame so
    /// that a caller unbinding a plain `let` region asks the question safely.
    #[doc(hidden)]
    pub fn backtrace_frame_wants_debug_on_exit(&self, index: usize) -> bool {
        match self.specpdl.get(index) {
            Some(SpecBinding::Backtrace { debug_on_exit, .. })
            | Some(SpecBinding::Backtrace1 { debug_on_exit, .. }) => *debug_on_exit,
            // Structurally false, by the variants' own contract.
            Some(SpecBinding::Backtrace2 { .. } | SpecBinding::BacktraceNative { .. }) => false,
            _ => false,
        }
    }

    /// GNU `set_backtrace_debug_on_exit` (`src/eval.c:151-156`).
    ///
    /// GNU's `bt` struct always has the bit (`src/lisp.h:3628`); this port's
    /// specpdl entry does not, because [`SpecBinding::Backtrace2`] and
    /// [`SpecBinding::BacktraceNative`] drop it to stay inside the hot entry's
    /// size budget and are documented as "structurally false".  Setting the
    /// flag on one of those therefore *promotes* the frame to the owned
    /// [`SpecBinding::Backtrace`] shape rather than silently losing the
    /// debugger entry -- the promotion is the payment for the size win, and it
    /// is on a cold path by construction (nothing but a debugger sets this).
    ///
    /// Returns whether a backtrace frame was found, mirroring GNU's
    /// `if (backtrace_p (pdl))` guard in `Fbacktrace_debug` (`src/eval.c:4025`).
    #[doc(hidden)]
    pub fn set_backtrace_debug_on_exit(&mut self, index: usize, flag: bool) -> bool {
        match self.specpdl.get_mut(index) {
            Some(SpecBinding::Backtrace { debug_on_exit, .. })
            | Some(SpecBinding::Backtrace1 { debug_on_exit, .. }) => {
                *debug_on_exit = flag;
                true
            }
            Some(SpecBinding::Backtrace2 { .. } | SpecBinding::BacktraceNative { .. }) => {
                if !flag {
                    // Already false by the variant's contract; nothing to do,
                    // and in particular nothing to promote.
                    return true;
                }
                self.promote_backtrace_frame_for_debug_on_exit(index);
                true
            }
            _ => false,
        }
    }

    /// Rewrite the compact frame at `index` into the owned
    /// [`SpecBinding::Backtrace`] shape with `debug_on_exit` set.
    ///
    /// The one subtlety is `backtrace_args_stack`: its slots are pushed in
    /// specpdl order and released LIFO (`release_backtrace_args` asserts
    /// exactly that), so a promotion in the middle of the stack has to
    /// *insert* at the position this frame's slot would have occupied and shift
    /// the frames above it, not push on top.  For the entry-debugger path the
    /// frame is always the specpdl top and the insert degenerates to a push.
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub fn promote_backtrace_frame_for_debug_on_exit(&mut self, index: usize) {
        let (function, values) = match &self.specpdl[index] {
            SpecBinding::Backtrace2 {
                function,
                arg0,
                arg1,
            } => (*function, smallvec::smallvec![*arg0, *arg1]),
            SpecBinding::BacktraceNative {
                function,
                args_ptr,
                nargs,
            } => {
                let (function, args_ptr, nargs) = (*function, *args_ptr, *nargs as usize);
                // SAFETY: variant contract -- the native caller's call-args
                // slot outlives this entry, and the entry is live here.
                let values = (0..nargs)
                    .map(|i| unsafe {
                        /* SAFETY: real Value word */
                        Value::from_bits(unsafe { *args_ptr.add(i) } as usize)
                    })
                    .collect::<LispArgVec>();
                (function, values)
            }
            _ => return,
        };

        // The slot's position: the first owned slot belonging to a frame ABOVE
        // this one, or the top of the stack when there is none.
        let mut insert_at = self.backtrace_args_stack.len();
        for binding in &self.specpdl[index + 1..] {
            if let SpecBinding::Backtrace { args, .. } = binding
                && let Some(owned) = args.owned_index()
            {
                insert_at = insert_at.min(owned);
            }
        }
        self.backtrace_args_stack.insert(insert_at, values);
        for binding in self.specpdl[index + 1..].iter_mut() {
            if let SpecBinding::Backtrace { args, .. } = binding
                && let Some(owned) = args.owned_index()
                && owned >= insert_at
            {
                *args = BacktraceArgs::evaluated(owned + 1);
            }
        }
        self.specpdl[index] = SpecBinding::Backtrace {
            function,
            args: BacktraceArgs::evaluated(insert_at),
            debug_on_exit: true,
        };
    }

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    #[doc(hidden)]
    pub fn backtrace_args_len(&self, args: &BacktraceArgs) -> usize {
        match args.view() {
            BacktraceArgsView::Unevalled(_) => 1,
            BacktraceArgsView::Evaluated0 => 0,
            BacktraceArgsView::Evaluated(index) => self
                .backtrace_args_stack
                .get(index)
                .map_or(0, |args| args.len()),
            BacktraceArgsView::EvaluatedBcStack(span) => span.len(),
        }
    }

    #[doc(hidden)]
    pub fn trace_backtrace_args(&self, args: &BacktraceArgs, visit: &mut dyn FnMut(Value)) {
        match args.view() {
            BacktraceArgsView::Unevalled(value) => visit(value),
            BacktraceArgsView::Evaluated0 => {}
            BacktraceArgsView::Evaluated(index) => {
                if let Some(args) = self.backtrace_args_stack.get(index) {
                    for arg in args.iter().copied() {
                        visit(arg);
                    }
                }
            }
            BacktraceArgsView::EvaluatedBcStack(span) => {
                let start = span.start();
                let end = start.saturating_add(span.len());
                if end <= self.bc_buf.len() {
                    for arg in self.bc_buf[start..end].iter().copied() {
                        visit(arg);
                    }
                }
            }
        }
    }

    /// Promote the UNEVALLED backtrace frame at `specpdl[count]` to the
    /// EVALD shape in place. Mirrors GNU `set_backtrace_args`
    /// (eval.c:144-156) called at eval.c:2638, 2660, 3299 after
    /// argument evaluation completes.
    ///
    /// `count` is the `specpdl.len()` observed *before* the outer
    /// `push_unevalled_backtrace_frame` — the same value a caller
    /// would pass to `unbind_to`.
    ///
    /// Panics if the slot is not an UNEVALLED backtrace frame. Callers
    /// must keep the invariant that every `set_backtrace_args_evalled`
    /// matches exactly one prior `push_unevalled_backtrace_frame`.
    ///
    /// Production callers promote over the VM operand stack through
    /// `set_backtrace_args_evalled_bc_span`; only the unit test exercises
    /// this slice-argument form.
    #[cfg(test)]
    #[doc(hidden)]
    pub fn set_backtrace_args_evalled(&mut self, count: usize, evaluated: &[Value]) {
        let (function, debug_on_exit) = match self.specpdl.get(count) {
            Some(SpecBinding::Backtrace {
                function,
                args,
                debug_on_exit,
            }) if args.is_unevalled() => (*function, *debug_on_exit),
            other => panic!(
                "set_backtrace_args_evalled: expected UNEVALLED Backtrace at specpdl[{count}], got {other:?}"
            ),
        };
        let replacement = self.evaluated_backtrace_from_slice(function, debug_on_exit, evaluated);
        self.specpdl[count] = replacement;
    }

    /// GNU `set_backtrace_args` (`src/eval.c:2660`) for arguments the
    /// interpreter evaluated onto the VM operand stack: the UNEVALLED frame
    /// at COUNT becomes EVALD over that span.  Only a span too large to
    /// encode is copied out, as for a bytecode caller.
    /// GNU `set_backtrace_args` (eval.c:147-148): the args word of the
    /// UNEVALLED frame at COUNT, stored in place.  `function` and
    /// `debug_on_exit` are never rewritten, so a `debug_on_exit` that
    /// `do_debug_on_call` or `backtrace-debug` set while the arguments were
    /// evaluated survives.  The whole-entry rewrite this replaced re-read both,
    /// rebuilt the entry and ran drop glue on the old one, out of line, on
    /// every evaluated call.
    #[inline(always)]
    #[doc(hidden)]
    pub fn set_backtrace_args_evalled_bc_span(
        &mut self,
        count: usize,
        args_start: usize,
        nargs: usize,
    ) {
        debug_assert!(args_start + nargs <= self.bc_buf.len());
        if let Some(span) = BytecodeBacktraceSpan::try_new(args_start, nargs)
            && let Some(SpecBinding::Backtrace { args, .. }) = self.specpdl.get_mut(count)
            && args.is_unevalled()
        {
            *args = BacktraceArgs::evaluated_bc_stack(span);
            return;
        }
        self.set_backtrace_args_evalled_bc_span_slow(count, args_start, nargs);
    }

    /// The oversized span, or a broken invariant.  The frame is checked
    /// before the oversized arguments are copied, so the panic leaves no
    /// orphan `backtrace_args_stack` entry behind.
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub fn set_backtrace_args_evalled_bc_span_slow(
        &mut self,
        count: usize,
        args_start: usize,
        nargs: usize,
    ) {
        if !matches!(
            self.specpdl.get(count),
            Some(SpecBinding::Backtrace { args, .. }) if args.is_unevalled()
        ) {
            let other = self.specpdl.get(count);
            panic!(
                "set_backtrace_args_evalled_bc_span: expected UNEVALLED Backtrace at specpdl[{count}], got {other:?}"
            );
        }
        let new_args = match BytecodeBacktraceSpan::try_new(args_start, nargs) {
            Some(span) => BacktraceArgs::evaluated_bc_stack(span),
            None => self.backtrace_args_from_oversized_bc_stack(args_start, nargs),
        };
        // The oversized copy touches only `backtrace_args_stack` and `bc_buf`.
        let Some(SpecBinding::Backtrace { args, .. }) = self.specpdl.get_mut(count) else {
            unreachable!("the frame was checked above and nothing popped it");
        };
        *args = new_args;
    }

    #[doc(hidden)]
    pub fn save_specpdl_roots(&self) -> SpecpdlRootScopeState {
        SpecpdlRootScopeState {
            saved_len: self.specpdl.len(),
        }
    }

    #[doc(hidden)]
    pub fn record_native_unwind(&mut self, action: NativeUnwindAction) -> NativeUnwindToken {
        let index = self.specpdl.len();
        self.push_specpdl_with(|| SpecBinding::NativeUnwind { action });
        NativeUnwindToken { index }
    }

    #[doc(hidden)]
    pub fn native_unwind_action_mut(
        &mut self,
        token: NativeUnwindToken,
    ) -> Option<&mut NativeUnwindAction> {
        match self.specpdl.get_mut(token.index) {
            Some(SpecBinding::NativeUnwind { action }) => Some(action),
            _ => None,
        }
    }

    #[doc(hidden)]
    pub fn push_specpdl_root(&mut self, value: Value) {
        self.push_specpdl_with(|| SpecBinding::GcRoot { value });
    }

    /// Push a GcRoot whose value can be UPDATED in place: one reusable root
    /// for traversals that must keep a moving cursor (list tail, hook chain
    /// cons) alive across per-element Lisp callbacks. A single slot per
    /// traversal — per-entry root pushes multiply root-seed work into every
    /// collection, which exact-GC stress mode turns into minutes.
    #[doc(hidden)]
    pub fn push_specpdl_root_slot(&mut self, value: Value) -> SpecpdlRootSlot {
        let index = self.specpdl.len();
        self.push_specpdl_with(|| SpecBinding::GcRoot { value });
        SpecpdlRootSlot { index }
    }

    /// Re-point an updatable root slot at a new value. The slot must still
    /// be live (not unwound); the debug assert catches misuse.
    #[doc(hidden)]
    pub fn set_specpdl_root_slot(&mut self, slot: &SpecpdlRootSlot, value: Value) {
        match self.specpdl.get_mut(slot.index) {
            Some(SpecBinding::GcRoot { value: slot_value }) => *slot_value = value,
            other => {
                debug_assert!(false, "specpdl root slot unwound or replaced: {other:?}");
            }
        }
    }

    #[doc(hidden)]
    pub fn save_eval_temp_roots(&self) -> EvalTempRootScopeState {
        EvalTempRootScopeState {
            saved_len: self.eval_temp_roots.len(),
        }
    }

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    #[doc(hidden)]
    pub fn restore_eval_temp_roots(&mut self, scope: EvalTempRootScopeState) {
        self.eval_temp_roots.truncate(scope.saved_len);
    }

    /// A special form returned: its temps stay visible to the rest of the
    /// body sequence, and the retained run of the PREVIOUS such form in this
    /// sequence stops being rooted.  This visibility is Neo's own
    /// deterministic, conservative rule for temporary roots: the enclosing
    /// body sequence owns a returned form's temps until the sequence ends
    /// (an explicit evaluation ends its run earlier, see
    /// `EvalBoundaryRoots`).  It is a rule we chose, not an emulation of any
    /// particular GNU stack-slot state; GNU documents no weak-entry
    /// collection timing.
    ///
    /// The retained run is compacted down onto the dead one when the two are
    /// adjacent.  When something live sits between them -- an enclosing
    /// `let*`'s value slot, whose index was handed out and must stay valid --
    /// the dead run is blanked in place instead: same un-rooting, stable
    /// indices.
    #[doc(hidden)]
    pub fn restore_eval_temp_roots_to_sequence(&mut self, scope: EvalTempRootScopeState) {
        let current_len = self.eval_temp_roots.len();
        let base = scope.saved_len.min(current_len);
        let keep = current_len - base;
        let Some(&frame) = self.sequence_temp_root_frames.last() else {
            // No body sequence owns a run past this form: its scope is over.
            // GNU drops the range here (SAFE_ALLOCA_LISP in Flet,
            // exec_byte_code's stack discipline), so retaining it would keep
            // the form's values alive past their binding scope.
            self.eval_temp_roots.truncate(base);
            return;
        };
        if base < frame.eval_base {
            // The run starts below the enclosing sequence frame: no frame
            // bookkeeping can ever retire it, so end its scope here.
            self.eval_temp_roots.truncate(base);
            return;
        }
        // Clamp against a boundary restore that truncated below the run.
        let mut dst = base;
        let old_lo = frame.let_floor.min(current_len);
        let old_hi = (frame.let_floor + frame.let_len)
            .min(current_len)
            .max(old_lo);
        if base == old_hi {
            dst = old_lo;
            if dst != base && keep > 0 {
                self.eval_temp_roots.copy_within(base..current_len, dst);
            }
        } else {
            for root in &mut self.eval_temp_roots[old_lo..old_hi] {
                *root = Value::NIL;
            }
        }
        let frame = self
            .sequence_temp_root_frames
            .last_mut()
            .expect("frame observed above");
        frame.let_floor = dst;
        frame.let_len = keep;
        self.eval_temp_roots.truncate(dst + keep);
    }

    #[doc(hidden)]
    pub fn push_eval_temp_root(&mut self, value: Value) {
        self.eval_temp_roots.push(value);
    }

    #[doc(hidden)]
    pub fn push_eval_temp_root_slot(&mut self, value: Value) -> usize {
        let slot = self.eval_temp_roots.len();
        self.eval_temp_roots.push(value);
        slot
    }

    /// Publish a body sequence's prefetched continuation into its traced
    /// root slot. The slot is created and updated by the body loop, whose
    /// enclosing sequence scope releases it on every exit.
    #[inline]
    #[doc(hidden)]
    pub fn set_saved_continuation(&mut self, root: SavedContinuationRoot, value: Value) {
        self.set_eval_temp_root_slot(root.slot(), value);
    }

    /// Take a traced slot for the rest of a body sequence across one form's
    /// evaluation: GNU Fprogn's `body` local (eval.c:433-446), a Lisp_Object
    /// in the C frame that the conservative stack scan keeps visible while a
    /// form runs. Neo's GC is precise, so the same visibility has to be an
    /// explicit root. Call only inside a sequence temp-root scope
    /// ([`Self::push_saved_continuation`] is paired with
    /// `save_sequence_temp_roots`); that scope's restore releases the slot on
    /// success, error and thread-block returns.
    #[inline]
    #[doc(hidden)]
    pub fn push_saved_continuation(&mut self, value: Value) -> SavedContinuationRoot {
        SavedContinuationRoot::new(self.push_eval_temp_root_slot(value))
    }

    #[doc(hidden)]
    pub fn set_eval_temp_root_slot(&mut self, slot: usize, value: Value) {
        // `eval_temp_roots` is a pure stack now, so a slot stays valid until
        // its own scope closes -- except after a contained panic, whose
        // boundary restore truncates below live slots on purpose.
        if let Some(root) = self.eval_temp_roots.get_mut(slot) {
            *root = value;
        }
    }

    #[doc(hidden)]
    pub fn save_sequence_temp_roots(&mut self) -> SequenceTempRootScopeState {
        let eval_base = self.eval_temp_roots.len();
        let call_base = self.eval_call_roots.len();
        self.sequence_temp_root_frames.push(SequenceTempRootFrame {
            eval_base,
            let_floor: eval_base,
            let_len: 0,
            call_base,
        });
        SequenceTempRootScopeState {
            eval_base,
            call_base,
        }
    }

    #[doc(hidden)]
    pub fn restore_sequence_temp_roots(&mut self, scope: SequenceTempRootScopeState) {
        let frame = self
            .sequence_temp_root_frames
            .pop()
            .expect("sequence temp root restore without matching save");
        debug_assert_eq!(frame.eval_base, scope.eval_base);
        debug_assert_eq!(frame.call_base, scope.call_base);
        self.eval_temp_roots.truncate(scope.eval_base);
        self.eval_call_roots.truncate(scope.call_base);
    }

    /// GNU's `eval_sub` leaves the call it just finished with its evaluated
    /// argument array still in its own C frame (`argvals`/`vals`), and the
    /// surrounding `Fprogn` keeps seeing it until the next call overwrites
    /// it.  Mirror that by replacing this sequence frame's run in
    /// `eval_call_roots` with the finished call's arguments: one truncate
    /// and one copy, where this used to materialize a vector per form and
    /// rebuild a shared root array.
    ///
    /// The copy out of `bc_buf` is load-bearing: `eval_sub_cons` truncates
    /// the operand stack a few lines later, so a span into it would go dead
    /// immediately (see the weak-hash-table regressions).
    /// Publish a finished call's evaluated arguments as this sequence
    /// frame's root run: the same values `record_sequence_call_roots` keeps
    /// visible, written with one reserve and one bulk copy.  The generic
    /// `extend_from_slice` path dominated the per-call cost of the residue
    /// copy (it goes through `Vec::append_elements` for one or two words).
    #[inline]
    #[doc(hidden)]
    pub fn publish_bc_span_call_roots(&mut self, base: usize, start: usize, end: usize) {
        self.eval_call_roots.truncate(base);
        if start > end || end > self.bc_buf.len() {
            return;
        }
        let len = end - start;
        self.eval_call_roots.reserve(len);
        // SAFETY: the two runs are distinct allocations; `reserve` guarantees
        // `len` spare slots; Value is Copy so no destructor runs; the length
        // is published only after the copy, and nothing between the reserve
        // and the publication can run Lisp or collect.
        unsafe {
            let dst = self
                .eval_call_roots
                .as_mut_ptr()
                .add(self.eval_call_roots.len());
            std::ptr::copy_nonoverlapping(self.bc_buf.as_ptr().add(start), dst, len);
            let old = self.eval_call_roots.len();
            self.eval_call_roots.set_len(old + len);
        }
    }

    #[inline]
    #[doc(hidden)]
    pub fn record_sequence_call_roots(&mut self, count: usize) {
        let Some(&frame) = self.sequence_temp_root_frames.last() else {
            return;
        };
        let base = frame.call_base;
        let ctx = &mut *self;
        let Some(entry) = ctx.specpdl.get(count) else {
            return;
        };
        let SpecBinding::Backtrace { args, .. } = entry else {
            return ctx.record_sequence_call_roots_slow(count, base);
        };
        match args.view() {
            // A special form contributes nothing, leaving the previous run
            // in place: today's `if unevalled { return }`.
            BacktraceArgsView::Unevalled(_) => (),
            BacktraceArgsView::Evaluated0 => ctx.eval_call_roots.truncate(base),
            BacktraceArgsView::EvaluatedBcStack(span) => {
                let start = span.start();
                let end = start.saturating_add(span.len());
                ctx.publish_bc_span_call_roots(base, start, end);
            }
            BacktraceArgsView::Evaluated(_) => ctx.record_sequence_call_roots_slow(count, base),
        }
    }

    /// The shapes that do not address the operand stack: an owned argument
    /// vector, or a compact one- or two-argument frame.
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub fn record_sequence_call_roots_slow(&mut self, count: usize, base: usize) {
        let Some(entry) = self.specpdl.get(count) else {
            return;
        };
        let Some((_, values, _, unevalled)) = self.backtrace_entry_values(entry) else {
            return;
        };
        if unevalled {
            return;
        }
        self.eval_call_roots.truncate(base);
        self.eval_call_roots.extend(values.iter().copied());
    }

    #[inline(never)]
    #[doc(hidden)]
    pub fn record_save_excursion(&mut self) -> Option<usize> {
        let buffer_id = self.edit.buffers.current_buffer_id()?;
        let marker = neovm_edit::emacs_core::marker::make_registered_point_marker(
            &mut self.edit.buffers,
            buffer_id,
        )
        .expect("the current buffer is live, so its point marker registers");
        let saved_window = super::ExcursionWindow::capture(&self.frames, buffer_id);
        let count = self.specpdl.len();
        // Reserve before constructing the entry so it is written directly
        // into its final slot. Vec::push built a 32-byte stack temporary;
        // copying it with wide loads stalled on the preceding narrow stores.
        self.specpdl.reserve(1);
        self.specpdl.spare_capacity_mut()[0].write(SpecBinding::SaveExcursion {
            _saved_buffer_id: buffer_id,
            saved_window,
            marker,
        });
        // SAFETY: reserve ensured a spare slot and write initialized it above.
        // Publishing the length makes its marker visible to the root walk;
        // neither reserving Rust memory nor writing the entry can run Lisp GC.
        unsafe { self.specpdl.set_len(count + 1) };
        Some(count)
    }

    #[doc(hidden)]
    pub fn restore_specpdl_roots(&mut self, scope: SpecpdlRootScopeState) {
        if self.specpdl.len() <= scope.saved_len {
            return;
        }
        if self.specpdl[scope.saved_len..]
            .iter()
            .all(|binding| matches!(binding, SpecBinding::GcRoot { .. }))
        {
            self.specpdl.truncate(scope.saved_len);
            return;
        }

        // GNU's specpdl is unwound in place by moving the stack pointer.
        // Keep Neomacs' extra GC-root entries just as cheap: remove root-only
        // sentinels from the active suffix without allocating a temporary tail.
        let mut index = 0usize;
        self.specpdl.retain(|binding| {
            let keep = index < scope.saved_len || !matches!(binding, SpecBinding::GcRoot { .. });
            index += 1;
            keep
        });
    }
    #[doc(hidden)]
    pub fn push_vm_root_frame(&mut self) {
        self.vm_root_frames.push(VmRootFrame::new());
    }

    #[doc(hidden)]
    pub fn pop_vm_root_frame(&mut self) {
        self.vm_root_frames.pop();
    }

    #[doc(hidden)]
    pub fn push_vm_frame_root(&mut self, value: Value) {
        self.vm_root_frames
            .last_mut()
            .expect("VM root frame missing")
            .roots
            .push(value);
    }

    #[doc(hidden)]
    pub fn push_vm_frame_root_slot(&mut self, value: Value) -> usize {
        let roots = &mut self
            .vm_root_frames
            .last_mut()
            .expect("VM root frame missing")
            .roots;
        let slot = roots.len();
        roots.push(value);
        slot
    }

    /// Reserve `count` nil root slots in one step, returning the first.
    /// For a builtin that fills a known number of results in place (GNU
    /// `Fmapcar`'s `SAFE_ALLOCA` array): each result is a slot write, rooted
    /// across every callback, with no push per element.
    #[inline(never)]
    #[doc(hidden)]
    pub fn reserve_vm_frame_root_slots(&mut self, count: usize) -> usize {
        let roots = &mut self
            .vm_root_frames
            .last_mut()
            .expect("VM root frame missing")
            .roots;
        let base = roots.len();
        roots.resize(base + count, Value::NIL);
        base
    }

    /// The root slots `base..base + count` reserved by
    /// [`Self::reserve_vm_frame_root_slots`].
    #[inline(always)]
    #[doc(hidden)]
    pub fn vm_frame_root_slots(&self, base: usize, count: usize) -> &[Value] {
        &self
            .vm_root_frames
            .last()
            .expect("VM root frame missing")
            .roots[base..base + count]
    }

    /// Inspect a root span during cold metadata validation. The borrowed
    /// frame belongs only to this mutator; a missing frame or invalid range
    /// is rejected without panicking or introducing a Lisp safepoint.
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub fn vm_frame_root_slots_checked(&self, base: usize, count: usize) -> Option<&[Value]> {
        let end = base.checked_add(count)?;
        self.vm_root_frames.last()?.roots.get(base..end)
    }

    #[doc(hidden)]
    pub fn set_vm_frame_root_slot(&mut self, slot: usize, value: Value) {
        self.vm_root_frames
            .last_mut()
            .expect("VM root frame missing")
            .roots[slot] = value;
    }

    #[doc(hidden)]
    pub fn push_eval_result_roots(&mut self, result: &EvalResult) {
        match result.kinded_ref() {
            Ok(value) => self.push_vm_frame_root(*value),
            Err(FlowRef::Signal(sig)) => {
                for value in sig.data.iter().copied() {
                    self.push_vm_frame_root(value);
                }
                if let Some(raw_data) = sig.raw_data {
                    self.push_vm_frame_root(raw_data);
                }
            }
            Err(FlowRef::Throw(thrown)) => {
                self.push_vm_frame_root(thrown.tag);
                self.push_vm_frame_root(thrown.value);
            }
            Err(FlowRef::ThreadBlocked(blocked)) => {
                self.push_vm_frame_root(blocked.blocker);
                self.push_vm_frame_root(blocked.remaining_forms);
            }
            // No Lisp values to root.
            Err(FlowRef::Shutdown(_)) => {}
        }
    }

    #[doc(hidden)]
    pub fn save_vm_roots(&mut self) -> VmRootScopeState {
        let pushed_vm_root_frame = self.vm_root_frames.is_empty();
        if pushed_vm_root_frame {
            self.push_vm_root_frame();
        }
        VmRootScopeState {
            pushed_vm_root_frame,
            saved_vm_root_frame_len: self.vm_root_frames.last().map(|frame| frame.roots.len()),
        }
    }

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    #[doc(hidden)]
    pub fn save_vm_frame_roots(&self) -> usize {
        self.vm_root_frames
            .last()
            .expect("VM root frame missing")
            .roots
            .len()
    }

    #[doc(hidden)]
    pub fn restore_vm_frame_roots(&mut self, saved_len: usize) {
        self.vm_root_frames
            .last_mut()
            .expect("VM root frame missing")
            .roots
            .truncate(saved_len);
    }

    #[doc(hidden)]
    pub fn restore_vm_roots(&mut self, scope: VmRootScopeState) {
        if let Some(saved_len) = scope.saved_vm_root_frame_len {
            self.restore_vm_frame_roots(saved_len);
        }
        if scope.pushed_vm_root_frame {
            self.pop_vm_root_frame();
        }
    }

    /// `unbind_to` for exactly one `LexicalEnv` entry above COUNT: GNU's
    /// `specpdl_ptr--` and one store. No backtrace frame means no
    /// debug-on-exit, and no Lisp runs, so the quit-flag bracket has nothing
    /// to do. Anything else takes the general unwinder.
    #[inline(always)]
    #[doc(hidden)]
    pub fn unbind_lexenv_frame(&mut self, count: usize, result: EvalResult) -> EvalResult {
        if self.specpdl.len() == count + 1
            && let Some(SpecBinding::LexicalEnv { old_lexenv }) = self.specpdl.last()
        {
            let old_lexenv = *old_lexenv;
            // GNU stays inside `Flet` for the whole wait (eval.c:1151). The
            // Ok return only tests `is_err`. The thread-id check and the
            // closure capture are in the cold helper, so this fast path does
            // not call them.
            let result = if result.is_err() {
                self.capture_blocked_lexenv_continuation(result)
            } else {
                result
            };
            self.lexenv = old_lexenv;
            // SAFETY: a `LexicalEnv` entry owns nothing (see
            // `pop_simple_specpdl_suffix`'s LexicalEnv arm, which retires it
            // the same way).
            unsafe { self.specpdl.set_len(count) };
            return result;
        }
        self.unbind_to_with_result(count, result)
    }

    /// Close a simulated worker's blocked forms over the lexenv this frame
    /// is about to pop. A bare closure or a condition-case marker already
    /// names its own environment; a plain form list does not. Main and green
    /// threads return the error unchanged.
    #[cold]
    #[inline(never)]
    fn capture_blocked_lexenv_continuation(&mut self, result: EvalResult) -> EvalResult {
        if self.threads.current_thread_id() == 0 || self.green_threads_running() {
            return result;
        }
        match result.kinded() {
            Err(FlowKind::ThreadBlocked(blocked))
                if !blocked.remaining_forms.is_nil()
                    && crate::emacs_core::threads::thread_condition_case_continuation_parts(
                        blocked.remaining_forms,
                    )
                    .is_none()
                    && blocked
                        .remaining_forms
                        .closure_slot(neovm_value::tagged::header::CLOSURE_ARGLIST)
                        .is_none() =>
            {
                match builtins::symbols::make_interpreted_closure_from_parts(
                    &Value::NIL,
                    &blocked.remaining_forms,
                    &self.lexenv,
                    None,
                    None,
                ) {
                    Ok(resume_function) => {
                        let call = Value::cons(
                            Value::symbol("funcall"),
                            Value::cons(resume_function, Value::NIL),
                        );
                        Err(Flow::thread_blocked(
                            blocked.blocker,
                            Value::cons(call, Value::NIL),
                        ))
                    }
                    Err(flow) => Err(flow),
                }
            }
            other => other.map_err(Flow::from_kind),
        }
    }

    /// GNU's post-call order for a frame [`Self::push_backtrace_frame`]
    /// recorded (eval.c:3206-3215): the signal hook on a signal, the exit
    /// debugger if the frame is flagged, then `specpdl_ptr--`.
    ///
    /// The balanced successful return moves only the `Value`. Passing the
    /// 16-byte `EvalResult` whole through the pop made LLVM copy it with a
    /// wide load over the callee's narrow tag and value stores, which cannot
    /// store-forward (one stall per `mapc` callback in `apply1`).
    #[inline(always)]
    #[doc(hidden)]
    pub fn finish_traced_call(&mut self, count: usize, result: EvalResult) -> EvalResult {
        match result {
            Ok(value) if self.try_unbind_trivial_to(count) => Ok(value),
            result => self.finish_traced_call_slow(count, result),
        }
    }

    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub fn finish_traced_call_slow(&mut self, count: usize, result: EvalResult) -> EvalResult {
        let result = self.dispatch_signal_result_if_needed(result);
        self.unbind_to_with_result(count, result)
    }

    /// The inline half of [`Self::unbind_to_with_result`]: nothing above
    /// COUNT, or one trivially discardable entry (released and popped).
    /// Returns false, having changed nothing, for every other shape. A copy
    /// rather than a shared helper on purpose: `unbind_to_with_result` is
    /// inlined at hundreds of sites and its size is load-bearing (see the
    /// measured dead end there). `finish_traced_call_agrees_with_unbind`
    /// pins the two against each other.
    #[inline(always)]
    #[doc(hidden)]
    pub fn try_unbind_trivial_to(&mut self, count: usize) -> bool {
        let specpdl_len = self.specpdl.len();
        if specpdl_len == count {
            return true;
        }
        if specpdl_len != count + 1 {
            return false;
        }
        let Some(trivial_pop) = self.specpdl.last().and_then(trivial_spec_binding_pop) else {
            return false;
        };
        if let TrivialSpecBindingPop::BacktraceArgs(args) = trivial_pop {
            self.release_backtrace_args(&args);
        }
        // SAFETY: as in `unbind_to_with_result` -- `trivial_spec_binding_pop`
        // proves the top entry owns no Rust payload beyond the released
        // `BacktraceArgs`.
        unsafe { self.specpdl.set_len(count) };
        true
    }

    /// GNU `unbind_to` (`src/eval.c:3907`) carrying RESULT.
    ///
    /// The two shapes every Lisp call pops -- nothing above COUNT, or one
    /// trivially discardable frame -- stay inline; everything else is the
    /// out-of-line [`Self::unbind_to_with_result_slow`], so the sites that
    /// pop a backtrace frame do not carry the general unwinder's register
    /// traffic.
    #[inline]
    #[doc(hidden)]
    pub fn unbind_to_with_result(&mut self, count: usize, result: EvalResult) -> EvalResult {
        let specpdl_len = self.specpdl.len();
        if specpdl_len == count {
            return result;
        }
        if specpdl_len == count + 1 {
            let trivial_pop = self.specpdl.last().and_then(trivial_spec_binding_pop);
            if let Some(trivial_pop) = trivial_pop {
                if let TrivialSpecBindingPop::BacktraceArgs(args) = trivial_pop {
                    self.release_backtrace_args(&args);
                }
                // SAFETY: `trivial_spec_binding_pop` is the closed proof that
                // the top variant has no owned Rust payload. Its only copied
                // cleanup state is `BacktraceArgs`, which was released above.
                // This is GNU's common `specpdl_ptr--` without routing every
                // call through `SpecBinding`'s whole-enum drop glue.
                unsafe { self.specpdl.set_len(count) };
                return result;
            }
        }
        // MEASURED DEAD END (2026-09-11): admitting a whole trivial SUFFIX
        // here, not just one entry, does nothing. The suffixes that reach the
        // general path hold a `SpecBinding::Let`, which is not a trivial pop --
        // so the wider screen found nothing, ran on all 8.2M unwinds of a
        // rust-lsp-typing capture, and grew this function past the inliner's
        // threshold: +248M Ir (+0.96%). The cost is in `Let` restores, not in
        // reaching them.
        self.unbind_to_with_result_slow(count, result)
    }

    #[inline(never)]
    #[doc(hidden)]
    pub fn unbind_to_with_result_slow(&mut self, count: usize, result: EvalResult) -> EvalResult {
        // A simulated worker's blocking wait keeps the Lisp stack. GNU parks
        // the thread inside `lisp_mutex_lock_for_thread` / `thread_select`
        // and runs `unwind-protect` and `let` only when the wait returns
        // (eval.c `unbind_to`). The inline fast path above is unchanged: a
        // single trivial frame may still pop. Main-thread `ThreadBlocked`
        // (a deadlock report) still unwinds.
        //
        // Every non-trivial `let` reaches this out-of-line function. The Ok
        // path pays only the `Result` discriminant. The thread-id read and
        // the green-mode read stay on the cold `ThreadBlocked` arm.
        if let Err(flow) = result.as_ref() {
            if flow.is_thread_blocked()
                && self.threads.current_thread_id() != 0
                && !self.green_threads_running()
            {
                return result;
            }
        }
        // GNU's six `if (backtrace_debug_on_exit (...)) val = call_debugger
        // (list2 (Qexit, val));` sites, as one.  Reaching here means the suffix
        // is not all-trivial, and `trivial_spec_binding_pop` treats exactly the
        // `debug_on_exit: true` frames as non-trivial -- so no fast path above
        // can have skipped a flagged frame, and this is the only place one can
        // be popped.  GNU runs the debugger BEFORE `specpdl_ptr--` so the frame
        // is still in the backtrace it shows.
        let result = self.run_debug_on_exit(count, result);
        if self.specpdl.len() <= count {
            // The debugger's own Lisp unwound past this region (a `throw` out
            // of `debug` reaches `top-level`); there is nothing left to pop.
            return result;
        }

        // GNU's `unbind_to` loop, one `do_one_unbind` per entry from the top,
        // under GNU's own quit-flag bracket: a plain untrapped `let` is one
        // `SET_SYMBOL_VAL`, a backtrace frame is a pointer move.  No Lisp can
        // run on these, so RESULT needs no root.  The first entry that needs
        // more (a buffer-local or forwarded `let`, a watched symbol, an
        // `unwind-protect`, ...) hands the remaining suffix -- in the same
        // top-down order -- to the general unwinder.
        if !self.quit_flag_value().is_nil() {
            return self.unbind_suffix_suspending_quit(count, result);
        }
        // No quit pending: GNU's bracket saves and puts back nil, so there is
        // nothing to suspend, root or restore.
        self.unbind_suffix_to(count, result)
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn unbind_suffix_to(&mut self, count: usize, result: EvalResult) -> EvalResult {
        self.unbind_suffix_to_reporting_cleanup_exit(count, result)
            .0
    }

    fn unbind_suffix_to_reporting_cleanup_exit(
        &mut self,
        count: usize,
        result: EvalResult,
    ) -> (EvalResult, bool) {
        self.pop_simple_specpdl_suffix(count);
        if self.specpdl.len() > count {
            self.drain_unwind_to_reporting_cleanup_exit(count, result)
        } else {
            (result, false)
        }
    }

    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub fn unbind_suffix_suspending_quit(
        &mut self,
        count: usize,
        result: EvalResult,
    ) -> EvalResult {
        let mut quit_scope = super::specpdl::UnwindQuitScope::enter(self);
        let (result, cleanup_exited_nonlocally) = quit_scope
            .context()
            .unbind_suffix_to_reporting_cleanup_exit(count, result);
        quit_scope.finish_with_outcome(result, !cleanup_exited_nonlocally)
    }

    /// Pop entries from the top of the specpdl down toward COUNT while each
    /// is a GNU `do_one_unbind` arm with no Lisp behind it: a `let` of a
    /// plain, untrapped cell (restored with one store), the lexical
    /// environment a `let` saved, or a frame [`trivial_spec_binding_pop`]
    /// admits.  Stops at the first entry that is neither.
    ///
    /// The cached unbind arms (P1.4 A4) add a `Let` of a forwarder holding
    /// its own value, a `LetLocal` whose buffer's BLV cache still holds the
    /// binding, and a buffer-local `LetDefault`; see `eval/var_fast.rs`.
    ///
    /// CONTRACT: no arm here may allocate, run Lisp, or push a specpdl
    /// entry.  `unbind_to_with_result_slow` holds RESULT and the saved quit
    /// flag in unrooted locals across this call, precisely because every arm
    /// is a store; `drain_unwind_to` is the path that roots them.  The symbol's shape is read when the entry is popped, not
    /// when it was pushed: a watcher added or a local made inside the `let`
    /// body sends that entry to the general path, as in GNU.
    #[inline(always)]
    #[doc(hidden)]
    pub fn pop_simple_specpdl_suffix(&mut self, count: usize) {
        use neovm_value::symbol::{SymbolRedirect, SymbolTrappedWrite};
        while self.specpdl.len() > count {
            let Some(top) = self.specpdl.last() else {
                break;
            };
            match top {
                SpecBinding::Let {
                    display_dirty_on_unwind,
                    sym_id,
                    old_value,
                } => {
                    let (display_dirty_on_unwind, sym_id, old_value) =
                        (*display_dirty_on_unwind, *sym_id, *old_value);
                    // GNU `do_one_unbind`'s SPECPDL_LET arm: decide and store
                    // on one slot.  The entry owns nothing (const-asserted
                    // beside `trivial_spec_binding_pop`), so retiring it is
                    // GNU's `--specpdl_ptr`, not a 32-byte move plus drop
                    // glue.  The old value reaches the cell before the entry
                    // stops rooting it, and nothing between can collect.
                    if self
                        .obarray
                        .swap_plain_untrapped_value_id(sym_id, old_value.as_plain())
                        .is_some()
                    {
                        debug_assert!(
                            !display_dirty_on_unwind,
                            "display-affecting symbols must refuse swap_plain_untrapped_value_id"
                        );
                        // SAFETY: the top entry is this `Let`; see above.
                        unsafe { self.specpdl.set_len(self.specpdl.len() - 1) };
                        continue;
                    }
                    let Some(sym) = self.obarray.get_by_id(sym_id) else {
                        break;
                    };
                    if sym.redirect() != SymbolRedirect::Plainval
                        || sym.trapped_write() != SymbolTrappedWrite::Untrapped
                    {
                        // A forwarder holding its own value: the typed store
                        // (P1.4 A4).
                        if self.pop_forwarded_let_cached(sym_id, old_value) {
                            debug_assert!(
                                !display_dirty_on_unwind,
                                "display-affecting symbols must refuse pop_forwarded_let_cached"
                            );
                            continue;
                        }
                        break;
                    }
                    self.specpdl.pop();
                    // `UNBOUND` stored to a plain cell is `makunbound`. The
                    // cell was plain one check ago and nothing ran since.
                    let restored = self
                        .obarray
                        .store_plain_value_id(sym_id, old_value.as_plain());
                    debug_assert!(restored.is_ok(), "the cell left the plain arm unseen");
                    if self.runtime_binding_has_projection(sym_id) {
                        self.publish_projected_binding_write(
                            sym_id,
                            old_value.get().unwrap_or(Value::NIL),
                        );
                    }
                    if display_dirty_on_unwind {
                        self.mark_redisplay_dirty_if_display_var_resolved(sym_id);
                    }
                }
                // A buffer-local binding whose buffer's BLV cache still holds
                // it, and a buffer-local default: one cons store (P1.4 A4).
                SpecBinding::LetLocal {
                    display_dirty_on_unwind,
                    sym_id,
                    old_value,
                    buffer_id,
                } => {
                    let (display_dirty_on_unwind, sym_id, old_value, buffer_id) =
                        (*display_dirty_on_unwind, *sym_id, *old_value, *buffer_id);
                    if self.pop_let_local_cached(sym_id, old_value, buffer_id) {
                        debug_assert!(
                            !display_dirty_on_unwind,
                            "display-affecting symbols must refuse pop_let_local_cached"
                        );
                        continue;
                    }
                    break;
                }
                SpecBinding::LetDefault {
                    display_dirty_on_unwind,
                    sym_id,
                    old_value,
                    ..
                } => {
                    let (display_dirty_on_unwind, sym_id, old_value) =
                        (*display_dirty_on_unwind, *sym_id, *old_value);
                    if self.pop_let_default_cached(sym_id, old_value) {
                        debug_assert!(
                            !display_dirty_on_unwind,
                            "display-affecting symbols must refuse pop_let_default_cached"
                        );
                        continue;
                    }
                    break;
                }
                // GNU's `unbind_to` for the
                // `specbind (Qinternal_interpreter_environment, ...)` a
                // lexically-bound `let` makes: one store.  Without this arm
                // the fast pop stops here, because `sf_let` pushes it at the
                // BOTTOM of the suffix, under every root and dynamic
                // binding.
                SpecBinding::LexicalEnv { old_lexenv } => {
                    let old_lexenv = *old_lexenv;
                    let top_idx = self.specpdl.len() - 1;
                    self.lexenv = old_lexenv;
                    debug_assert_eq!(
                        self.specpdl.len(),
                        top_idx + 1,
                        "a fast restore must not push a specbinding"
                    );
                    // SAFETY: the entry is a plain `Value`, which owns
                    // nothing (const-asserted beside `trivial_spec_binding_pop`).
                    unsafe { self.specpdl.set_len(top_idx) };
                }
                SpecBinding::SaveCurrentBuffer { buffer_id }
                    if self.edit.buffers.current_buffer_id() == Some(*buffer_id) =>
                {
                    // GNU set_buffer_internal_1 returns immediately when this
                    // buffer is still current (buffer.c:2333-2334). There is
                    // no callback, allocation or runtime synchronization to
                    // protect, so retain RESULT without opening a root frame.
                    // SAFETY: this variant owns only a BufferId, whose lack
                    // of drop glue is const-asserted beside the trivial pops.
                    unsafe { self.specpdl.set_len(self.specpdl.len() - 1) };
                }
                SpecBinding::SaveExcursion {
                    marker,
                    saved_window,
                    ..
                } => {
                    let (marker, saved_window) = (*marker, *saved_window);
                    match self.restore_excursion_in_current_buffer(marker, saved_window) {
                        super::specpdl::ExcursionStorageRestore::Completed => {
                            // SAFETY: restoration completed while the original
                            // entry still rooted MARKER. All three payload
                            // types are const-asserted to have no drop glue.
                            unsafe { self.specpdl.set_len(self.specpdl.len() - 1) };
                        }
                        super::specpdl::ExcursionStorageRestore::NeedsRuntime => break,
                    }
                }
                other => match trivial_spec_binding_pop(other) {
                    Some(TrivialSpecBindingPop::BacktraceArgs(args)) => {
                        self.release_backtrace_args(&args);
                        // SAFETY: as in the inline fast path -- the closed
                        // proof says the entry owns nothing else.
                        unsafe { self.specpdl.set_len(self.specpdl.len() - 1) };
                    }
                    Some(TrivialSpecBindingPop::NoOwnedArgs) => {
                        // SAFETY: same proof; nothing owned at all.
                        unsafe { self.specpdl.set_len(self.specpdl.len() - 1) };
                    }
                    None => break,
                },
            }
        }
    }

    /// Drain every specbinding down to COUNT while carrying RESULT through
    /// arbitrary Lisp cleanup.
    ///
    /// Each failed cleanup has already popped its own entry. Keep unwinding so
    /// lower bindings cannot leak; if another cleanup exits nonlocally, that
    /// later/lower flow supersedes the earlier one just as it does in GNU.
    #[inline(never)]
    #[doc(hidden)]
    pub fn drain_unwind_to(&mut self, count: usize, result: EvalResult) -> EvalResult {
        self.drain_unwind_to_reporting_cleanup_exit(count, result).0
    }

    fn drain_unwind_to_reporting_cleanup_exit(
        &mut self,
        count: usize,
        result: EvalResult,
    ) -> (EvalResult, bool) {
        // GNU eval.c `unbind_to(count, value)` carries VALUE through cleanup.
        // In Rust the value is not on the C stack/register root set, so keep
        // all heap payloads rooted while unwind-protect/watchers may allocate.
        let mut roots = super::specpdl::UnwindVmRootsScope::enter(self);
        let context = roots.context();
        context.push_eval_result_roots(&result);
        let mut cleanup_error = None;
        while context.specpdl.len() > count {
            match context.unbind_to_result(count) {
                Ok(()) => break,
                Err(flow) => {
                    let rooted_error: EvalResult = Err(flow);
                    context.push_eval_result_roots(&rooted_error);
                    cleanup_error = rooted_error.err();
                    // A cleanup nonlocal exit has already popped its own
                    // specbinding. Continue toward COUNT so lower dynamic
                    // bindings are not leaked. A lower cleanup flow replaces
                    // this one, matching GNU's nested nonlocal unwinding.
                }
            }
        }
        roots.finish();
        if let Some(flow) = cleanup_error {
            return (Err(flow), true);
        }
        (result, false)
    }

    /// Execute BODY and unwind every typed/Lisp cleanup it registers, even
    /// when BODY returns early with `?`.
    ///
    /// This is the native-runtime equivalent of GNU's
    /// `record_unwind_protect` + `unbind_to`: callers put the fallible body in
    /// the closure, so Rust control flow cannot bypass the cleanup boundary.
    #[doc(hidden)]
    pub fn with_unwind_scope(&mut self, body: impl FnOnce(&mut Self) -> EvalResult) -> EvalResult {
        let count = self.specpdl.len();
        let result = body(self);
        self.drain_unwind_to(count, result)
    }

    #[inline]
    /// Grow the JIT residual-root window stack to hold at least `need` slots
    /// and republish the pointer/capacity mirrors generated code reads. Called
    /// from the cold grow shim only; new slots are NIL so every slot below
    /// `len` is always a valid traced Value.
    #[doc(hidden)]
    pub fn jit_root_stack_grow(&mut self, need: usize) {
        let new_len = need.max(64).next_power_of_two();
        self.jit_root_stack.resize(new_len, Value::NIL);
        self.jit_root_stack_ptr = self.jit_root_stack.as_mut_ptr();
        self.jit_root_stack_cap = new_len;
    }

    /// GNU `specpdl_ptr--` for the JIT native-call exit (`src/eval.c:3216`):
    /// pop the call's own backtrace frame without touching the result value
    /// at all.  Returns false when the stack is not in the balanced
    /// single-frame state (nested imbalance, debug residue) — the caller
    /// then takes the general
    /// [`Self::pop_bytecode_backtrace_frame_with_result`] path.
    ///
    /// GNU's pop does not care how many arguments the frame recorded, and
    /// neither does this one: it accepts exactly the three unflagged shapes
    /// `push_backtrace_frame_from_native_args` writes -- `Backtrace1` for one
    /// argument, `Backtrace2` for two, `BacktraceNative` for any other count
    /// -- and checks for them directly, which is GNU's
    /// `backtrace_debug_on_exit (pdl)` test before `specpdl_ptr--`
    /// (bytecode.c:826-829) rather than a classification of every entry kind.
    /// Each of the three owns no heap payload (a subset of what
    /// [`trivial_spec_binding_pop`] admits as `NoOwnedArgs`, pinned by
    /// `native_backtrace_pop_accepts_exactly_the_shapes_it_pushes`).  Anything
    /// else on top -- a frame the debugger flagged (a `Backtrace1` with its
    /// bit set, or a frame promoted to the owned shape), or an entry a callee
    /// left behind -- keeps the general path, which is the only place
    /// `run_debug_on_exit` runs.
    ///
    /// The tag test is NOT a mere debugging assertion, so it cannot move
    /// under `debug_assertions`: `backtrace-debug` (a Lisp-reachable builtin,
    /// `src/eval.c:4025`) can flag or promote the frame the shim pushed while
    /// the callee runs, and GNU's exit-debugger check would then fire on this
    /// pop (`bytecode.c:826-829`); an entry a callee left standing has the
    /// same status.  What the release body does is already GNU's shape: one
    /// length compare, one unsigned range compare over the two flagless
    /// shapes (`Backtrace2`/`BacktraceNative`, consecutive discriminants),
    /// the flag byte test only for `Backtrace1`, and the length store that is
    /// `specpdl_ptr--`.
    ///
    /// `#[inline(always)]`: the two call sites that pay it (the spec shim
    /// 2.27M times and the generic call shim 0.21M times per elb-bytecomp run)
    /// were spending ~5 Ir of call/argument setup around a 12-instruction
    /// body, and the body needs nothing the callers do not already hold.
    #[inline(always)]
    #[doc(hidden)]
    pub fn pop_native_backtrace_frame(&mut self, count: usize) -> bool {
        if self.specpdl.len() != count + 1 {
            return false;
        }
        // SAFETY: len == count + 1, so `count` is in bounds.
        let top = unsafe { self.specpdl.get_unchecked(count) };
        if !matches!(
            top,
            SpecBinding::Backtrace1 {
                debug_on_exit: false,
                ..
            } | SpecBinding::Backtrace2 { .. }
                | SpecBinding::BacktraceNative { .. }
        ) {
            return false;
        }
        // SAFETY: none of the three shapes owns a heap payload (see above),
        // so the length store alone is the pointer-decrement pop and no drop
        // glue needs to run.
        unsafe { self.specpdl.set_len(count) };
        true
    }

    /// GNU `Breturn`'s `specpdl_ptr--` after `exec_byte_code`: the frame a
    /// bytecode call pushed is the one trivially discardable entry on top of
    /// COUNT, which is exactly the inline fast path of
    /// [`Self::unbind_to_with_result`]; anything else (a flagged frame, a
    /// binding the callee left) takes its general path.
    #[inline(always)]
    #[doc(hidden)]
    pub fn pop_bytecode_backtrace_frame_with_result(
        &mut self,
        count: usize,
        result: EvalResult,
    ) -> EvalResult {
        self.unbind_to_with_result(count, result)
    }

    #[inline]
    #[doc(hidden)]
    pub fn pop_bytecode_backtrace_token_with_result(
        &mut self,
        frame: BytecodeBacktraceFrame,
        result: EvalResult,
    ) -> EvalResult {
        self.pop_bytecode_backtrace_frame_with_result(frame.base(), result)
    }

    /// Pop a bytecode backtrace frame after its callee returned. When the frame
    /// is still the specpdl top and owes no debugger exit — every balanced
    /// builtin return — this is the same `set_len` pop the fast arithmetic path
    /// uses; otherwise (a callee that left bindings, or a signal a handler has
    /// already unwound past the frame) the general unwind-to-base path runs.
    #[inline]
    #[doc(hidden)]
    pub fn pop_bytecode_backtrace_token_fast_or_slow(
        &mut self,
        frame: BytecodeBacktraceFrame,
        result: EvalResult,
    ) -> EvalResult {
        if self.specpdl.len() == frame.base() + 1
            && !self.backtrace_frame_wants_debug_on_exit(frame.base())
        {
            self.pop_fast_bytecode_backtrace_frame_unchecked(frame);
            return result;
        }
        self.pop_bytecode_backtrace_frame_with_result(frame.base(), result)
    }

    /// GNU's post-call order for a builtin whose frame
    /// [`Self::push_backtrace_frame_from_bc_stack`] recorded (`Bcall` on a
    /// subr, `funcall_subr`): the signal hook on a signal, the exit debugger
    /// if the frame is flagged, then `specpdl_ptr--`. The token-frame twin of
    /// [`Self::finish_traced_call`].
    ///
    /// The balanced successful return moves only the `Value`: passing the
    /// 16-byte `EvalResult` whole through the pop made LLVM copy it with a
    /// wide load over the builtin's narrow tag and value stores, which cannot
    /// store-forward. The fast condition is exactly that of
    /// [`Self::pop_bytecode_backtrace_token_fast_or_slow`]; everything else
    /// (a signal, a flagged frame, a callee that left bindings) takes the
    /// cold helper, which runs the same two steps as before.
    #[inline(always)]
    #[doc(hidden)]
    pub fn finish_traced_builtin_call(
        &mut self,
        frame: BytecodeBacktraceFrame,
        result: EvalResult,
    ) -> EvalResult {
        match result {
            Ok(value)
                if self.specpdl.len() == frame.base() + 1
                    && !self.backtrace_frame_wants_debug_on_exit(frame.base()) =>
            {
                self.pop_fast_bytecode_backtrace_frame_unchecked(frame);
                Ok(value)
            }
            result => self.finish_traced_builtin_call_slow(frame, result),
        }
    }

    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub fn finish_traced_builtin_call_slow(
        &mut self,
        frame: BytecodeBacktraceFrame,
        result: EvalResult,
    ) -> EvalResult {
        let result = self.dispatch_signal_result_if_needed(result);
        self.pop_bytecode_backtrace_token_fast_or_slow(frame, result)
    }

    /// GNU `Breturn`: `if (backtrace_debug_on_exit (pdl)) val = call_debugger
    /// (list2 (Qexit, val));` and only then `specpdl_ptr--`
    /// (`src/bytecode.c:825-828`).
    ///
    /// The pop cannot run the debugger itself -- it is a bare length store with
    /// no result to replace -- so it REFUSES instead, handing the token back so
    /// the caller can take [`Self::pop_bytecode_backtrace_token_with_result`],
    /// which does. That makes "popped a frame that owed a debugger entry"
    /// unconstructible through this API rather than merely unreached.
    ///
    /// Ledger 172 §7 argued no flagged frame could reach the fast pops, and
    /// that was measured false: `backtrace-debug` flags an arbitrary live frame
    /// by index, including a byte-compiled caller already routed to the fast
    /// return.  Measured, `-Q --batch`, `tmp/l183-p10.el` -- a `byte-compile`d
    /// function whose callee runs `(backtrace-debug 1 t)` calls the debugger
    /// once in GNU and called it zero times here, while the interpreted twin
    /// agreed in both editors.
    #[inline(always)]
    #[doc(hidden)]
    pub fn pop_fast_bytecode_backtrace_frame(
        &mut self,
        frame: BytecodeBacktraceFrame,
    ) -> FastBytecodePop {
        if self.backtrace_frame_wants_debug_on_exit(frame.base()) {
            return FastBytecodePop::OwesDebugOnExit(frame);
        }
        self.pop_fast_bytecode_backtrace_frame_unchecked(frame);
        FastBytecodePop::Popped
    }

    /// [`Self::pop_fast_bytecode_backtrace_frame`] without its
    /// `backtrace_debug_on_exit` test.
    ///
    /// The single caller is the iterative driver's `Breturn`, whose eligibility
    /// gate has already asked the question about this exact specpdl index --
    /// `cleanup.specpdl_base - 1` -- three lines earlier and routed a flagged
    /// frame to the generic unwind.  Asking twice on the hottest return path in
    /// the interpreter buys nothing; asking NOWHERE is the bug this entry
    /// fixes, which is why the proof is named at the call site.
    #[inline(always)]
    #[doc(hidden)]
    pub fn pop_fast_bytecode_backtrace_frame_unchecked(&mut self, frame: BytecodeBacktraceFrame) {
        debug_assert!(
            !self.backtrace_frame_wants_debug_on_exit(frame.base()),
            "the unchecked bytecode pop was handed a frame owing a debugger entry"
        );
        let frame_word = frame.0;
        debug_assert_eq!(
            self.specpdl.len(),
            frame.base() + 1,
            "fast bytecode pop requires its frame to remain the specpdl top"
        );
        debug_assert!(matches!(
            self.specpdl.last(),
            Some(SpecBinding::Backtrace {
                args,
                debug_on_exit: false,
                ..
            }) if args.is_bytecode_storage()
        ));
        let count = if frame_word & BytecodeBacktraceFrame::OWNED_ARGS_FLAG == 0 {
            // The ordinary token is exactly its base: no mask or descriptor
            // decode on GNU's Breturn-shaped hot path.
            frame_word
        } else {
            self.release_oversized_bytecode_backtrace_frame(frame_word)
        };

        // SAFETY: `BytecodeBacktraceFrame` is private and non-Copy. It is
        // constructed immediately after pushing this Backtrace variant, or
        // rebuilt by `reclaim_from_frame` from a callee frame whose
        // `specpdl_base` was checked at install (`park_in_frame`) to be that
        // push's base + 1 -- the same entry. The interpreter driver consumes
        // it only after the nested call restored the exact specpdl depth;
        // debug builds verify that protocol above.
        // Backtrace's fields (`Value`,
        // `BacktraceArgs`, bool) need no drop, so reducing the length is GNU's
        // `specpdl_ptr--` without leaking an owned Rust payload. Any path that
        // can leave another binding or debug-on-exit state uses the exhaustive
        // `pop_bytecode_backtrace_frame_with_result`/`unbind_to` path instead.
        unsafe { self.specpdl.set_len(count) };
    }

    /// Release the semantic fallback for a bytecode argument span that could
    /// not fit the compact descriptor. Keeping both the descriptor decode and
    /// side-stack maintenance here leaves the ordinary return as one predicted
    /// branch plus the `specpdl` pointer decrement.
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub fn release_oversized_bytecode_backtrace_frame(&mut self, frame_word: usize) -> usize {
        let count = frame_word & BytecodeBacktraceFrame::BASE_MASK;
        let args = match self.specpdl.get(count) {
            Some(SpecBinding::Backtrace {
                args,
                debug_on_exit: false,
                ..
            }) => *args,
            _ => panic!("oversized bytecode pop requires its own non-debug backtrace frame"),
        };
        let index = args
            .owned_index()
            .expect("oversized bytecode backtrace must own an argument slot");
        self.release_owned_backtrace_args(index);
        count
    }

    #[inline(never)]
    #[doc(hidden)]
    pub fn apply_internal(
        &mut self,
        function: Value,
        args: LispArgVec,
        record_backtrace: bool,
    ) -> EvalResult {
        debug_assert!(
            !self.is_native_main_job_forbidding_lisp(),
            "production NativeMainJob must never invoke Lisp functions (#21549 Condition 4)"
        );
        crate::emacs_core::subr::leaf::debug_assert_no_leaf_active!("apply");
        self.maybe_quit_before_gc()?;
        self.enter_interpreted_eval_depth()?;
        let bt_count = self.specpdl.len();
        let call_root = if record_backtrace {
            self.push_backtrace_frame(function, &args);
            // The entry at BT_COUNT records FUNCTION for the whole call and
            // the specpdl walk traces it, so a lambda callee needs no root.
            CallableRoot::Witnessed(RootedCallable::from_backtrace(self, bt_count, function))
        } else {
            CallableRoot::Specpdl
        };
        let result = {
            if self.gc_safe_point_exact_should_collect()
                && let Err(flow) = self.gc_collect_from_current_roots_flow()
            {
                self.depth -= 1;
                return self.finish_traced_call(bt_count, Err(flow));
            }
            // GNU Ffuncall eval.c:3185-3190 in order: record_in_backtrace,
            // maybe_gc, then `if (debug_on_next_call) do_debug_on_call
            // (Qlambda, count)`.  Only when a frame was recorded -- GNU's
            // Ffuncall always records one, and `record_backtrace: false` is
            // this port's marker for a caller that already did.
            let armed = if record_backtrace {
                self.take_debug_on_call_arm(DebugOnCallCode::Funcall)
            } else {
                None
            };
            let entered = match armed {
                Some(arm) => self.do_debug_on_call(arm),
                None => Ok(()),
            };
            // GNU does not probe stack space for every funcall. Keep growth
            // checks at the function-application boundary, but only on coarse
            // depth intervals so normal startup is not dominated by TLS lookups
            // in stacker::maybe_grow.
            match entered {
                Err(flow) => Err(flow),
                Ok(()) => self.maybe_grow_eval_stack(|ctx| {
                    ctx.funcall_general_with_root(call_root, function, args)
                }),
            }
        };
        self.depth -= 1;
        self.finish_traced_call(bt_count, result)
    }

    /// Apply a function value to evaluated arguments. A symbol naming
    /// byte-code (`(apply 'f args)`, `apply1` of `#'f`) is called through
    /// its function cell by [`Self::apply_named_bytecode`].
    #[doc(hidden)]
    pub fn apply<A>(&mut self, function: Value, args: A) -> EvalResult
    where
        A: Into<LispArgVec>,
    {
        self.with_redisplay_lisp_reentry(|ctx| ctx.apply_no_reentry_guard(function, args))
    }

    #[inline]
    pub(crate) fn apply_no_reentry_guard<A>(&mut self, function: Value, args: A) -> EvalResult
    where
        A: Into<LispArgVec>,
    {
        debug_assert!(
            !self.quit_requested.is_idle_in_read_char(),
            "apply entered while Main is marked idle in read_char (#18052 S4)"
        );
        let args = args.into();
        if self.named_bytecode_cell(function).is_some() {
            return self.apply_named_bytecode(function, args);
        }
        self.apply_internal(function, args, true)
    }

    /// Call Lisp while suppressing signaled conditions, matching GNU Emacs's
    /// `safe_funcall` (`src/eval.c`).  GNU uses this at diagnostic and display
    /// boundaries where a broken callback must not recursively replace the
    /// operation that is already handling an error.  `throw` and suspended
    /// thread flow remain nonlocal exits; `internal_condition_case_n` does not
    /// catch them in GNU either.
    ///
    /// `nil` is deliberately both the error sentinel and a valid callback
    /// result.  Callers that need a fallback use it in either case, exactly as
    /// GNU's `safe_calln` callers do.
    /// GNU `safe_funcall` (`src/eval.c:3229-3242`): bind `inhibit-redisplay`
    /// to `t`, install a catch-all `Qt` condition handler muting signals to
    /// `nil`, and restore bindings on exit. Does NOT abort on a nested
    /// `redisplay_counter` change (GNU reserves that for `dsafe__call` and
    /// `call_debugger`).
    #[doc(hidden)]
    pub fn safe_funcall<A>(&mut self, function: Value, args: A) -> EvalResult
    where
        A: Into<LispArgVec>,
    {
        self.with_redisplay_lisp_reentry(|ctx| {
            ctx.safe_call_with_policy(SafeCallPolicy::Safe, function, args)
        })
    }

    /// GNU `dsafe__call` / `dsafe_calln` / `dsafe_call1`
    /// (`src/xdisp.c:3113-3167`): bind `inhibit-redisplay` to `t` (and
    /// `inhibit-quit` to `t` when `inhibit_quit` is true), install a catch-all
    /// `Qt` condition handler muting signals to `nil`, and if `redisplay_counter`
    /// changed during the call (unconditionally, as in `src/xdisp.c:3127-3136`),
    /// abort the interrupted outer redisplay to `top-level` before restoring
    /// bindings.
    #[doc(hidden)]
    pub fn dsafe_call<A>(&mut self, inhibit_quit: bool, function: Value, args: A) -> EvalResult
    where
        A: Into<LispArgVec>,
    {
        self.with_redisplay_lisp_reentry(|ctx| {
            ctx.safe_call_with_policy(SafeCallPolicy::DisplaySafe { inhibit_quit }, function, args)
        })
    }

    fn safe_call_with_policy<A>(
        &mut self,
        policy: SafeCallPolicy,
        function: Value,
        args: A,
    ) -> EvalResult
    where
        A: Into<LispArgVec>,
    {
        // GNU `dsafe__call` (`src/xdisp.c:3118-3119`): short-circuit to `nil`
        // before binding when `inhibit-eval-during-redisplay` is non-nil.
        static INHIBIT_EVAL_DURING_REDISPLAY: neovm_value::intern::WellKnown =
            neovm_value::intern::WellKnown::InhibitEvalDuringRedisplay;
        if matches!(policy, SafeCallPolicy::DisplaySafe { .. })
            && self
                .visible_variable_value_or_nil_by_id(INHIBIT_EVAL_DURING_REDISPLAY.id())
                .is_truthy()
        {
            return Ok(Value::NIL);
        }
        let specpdl_count = self.specpdl.len();
        self.try_specbind_or_unwind_to(specpdl_count, intern("inhibit-redisplay"), Value::T)?;
        let redisplay_counter_before = match policy {
            SafeCallPolicy::Safe => None,
            SafeCallPolicy::DisplaySafe { inhibit_quit } => {
                if inhibit_quit {
                    self.try_specbind_or_unwind_to(
                        specpdl_count,
                        intern("inhibit-quit"),
                        Value::T,
                    )?;
                }
                // GNU `dsafe__call` (`src/xdisp.c:3127`) captures
                // `redisplay_counter` unconditionally (not gated on
                // `redisplaying_p`).
                Some(self.gnu_redisplay_counter())
            }
        };
        let condition_stack_base = self.condition_stack_len();
        let resume = ResumeTarget::SafeFuncall {
            condition_stack_base,
        };
        // GNU internal_condition_case_n installs Qt on the handler stack
        // (eval.c:1782, 3239; xdisp.c:3130). This stops the search before outer
        // handler-bind handlers and suppresses the ordinary signal debugger.
        // The callback still observes its caller's inhibit-debugger binding,
        // and GNU's debug-on-signal override remains effective (eval.c:2044).
        // The barrier is owned by this Context's mutator, as is condition_stack;
        // no Lisp state is shared with another concurrently executing Context.
        self.push_condition_frame(ConditionFrame::ConditionCase {
            conditions: Value::T,
            resume: resume.clone(),
        });
        let result = self.apply_no_reentry_guard(function, args);
        let result = self.dispatch_signal_result_if_needed(result);
        self.truncate_condition_stack(condition_stack_base);
        let result = match result.kinded() {
            Err(FlowKind::Signal(flow)) if flow.selected_resume().as_ref() == Some(&resume) => {
                match policy {
                    SafeCallPolicy::Safe => tracing::debug!(?flow, "error muted by safe_funcall"),
                    SafeCallPolicy::DisplaySafe { .. } => {
                        tracing::debug!(?flow, "error muted by dsafe_call");
                    }
                }
                Ok(Value::NIL)
            }
            other => other.map_err(Flow::from_kind),
        };
        // GNU `dsafe__call` (`src/xdisp.c:3132-3136`): if a nested redisplay
        // happened while this display-safe callback ran (e.g. via
        // `recursive-edit` or `call_debugger`), abort the interrupted outer
        // redisplay to `top-level` before restoring bindings.
        let result = if result.is_ok()
            && redisplay_counter_before.is_some_and(|before| self.gnu_redisplay_counter() != before)
        {
            Err(Flow::throw_with_symbols(
                Value::symbol("top-level"),
                Value::NIL,
                self.symbol_mode(),
            ))
        } else {
            result
        };
        // GNU removes the condition handler before the callback's error is
        // muted and before safe_funcall / dsafe__call restores its bindings
        // (eval.c:1787-1788, 1794, 3241; xdisp.c:3138). Errors from this
        // restoration escape.
        self.unbind_to_with_result(specpdl_count, result)
    }

    /// GNU `menu_item_eval_property` (`src/keyboard.c:8873-8884`): evaluate
    /// a dynamic menu-item property with `inhibit-redisplay` bound and
    /// `error` (and its subclasses) caught to nil. GNU wraps the evaluation
    /// in `internal_condition_case_1 (..., Qerror, ...)`, so `quit`, and
    /// throws with a matching outer catch, remain nonlocal. Unlike
    /// [`Self::safe_funcall`] this must not swallow quit.
    #[doc(hidden)]
    pub fn eval_menu_item_property<A>(&mut self, function: Value, args: A) -> EvalResult
    where
        A: Into<LispArgVec>,
    {
        let specpdl_count = self.specpdl.len();
        self.try_specbind_or_unwind_to(specpdl_count, intern("inhibit-redisplay"), Value::T)?;
        let condition_stack_base = self.condition_stack_len();
        let resume = ResumeTarget::MenuItemProperty {
            condition_stack_base,
        };
        self.push_condition_frame(ConditionFrame::ConditionCase {
            // `error` is the root of every ordinary error condition; quit's
            // error-conditions are `(quit)`, so it does not match.
            conditions: Value::symbol(intern("error")),
            resume: resume.clone(),
        });
        let result = self.apply(function, args);
        let result = self.dispatch_signal_result_if_needed(result);
        self.truncate_condition_stack(condition_stack_base);
        let result = match result.kinded() {
            Err(FlowKind::Signal(flow)) if flow.selected_resume().as_ref() == Some(&resume) => {
                tracing::debug!(?flow, "menu-item property error muted");
                Ok(Value::NIL)
            }
            other => other.map_err(Flow::from_kind),
        };
        // GNU removes the condition handler before muting the error and
        // before restoring inhibit-redisplay, matching safe_funcall.
        self.unbind_to_with_result(specpdl_count, result)
    }

    /// Apply from GNU's Lisp-visible `apply` / `funcall` subrs.
    ///
    /// GNU bytecode `Bcall` increments the same `lisp_eval_depth` counter
    /// before dispatching. If the callee is Lisp-visible `apply` or
    /// `funcall`, GNU then enters `Ffuncall`, whose depth guard observes the
    /// active `Bcall`. Neomacs mirrors that by using the single shared
    /// `Context::depth` counter for both interpreter and bytecode call sites.
    #[doc(hidden)]
    pub fn apply_from_lisp_funcall<A>(&mut self, function: Value, args: A) -> EvalResult
    where
        A: Into<LispArgVec>,
    {
        self.apply(function, args)
    }

    #[inline]
    #[doc(hidden)]
    pub fn apply0(&mut self, function: Value) -> EvalResult {
        self.apply(function, LispArgVec::new())
    }

    #[inline]
    #[doc(hidden)]
    pub fn apply2(&mut self, function: Value, arg0: Value, arg1: Value) -> EvalResult {
        let mut args = LispArgVec::new();
        args.push(arg0);
        args.push(arg1);
        self.apply(function, args)
    }

    #[doc(hidden)]
    pub fn apply_untraced<A>(&mut self, function: Value, args: A) -> EvalResult
    where
        A: Into<LispArgVec>,
    {
        debug_assert!(
            !self.quit_requested.is_idle_in_read_char(),
            "apply_untraced entered while Main is marked idle in read_char (#18052 S4)"
        );
        self.apply_internal(function, args.into(), false)
    }

    /// Apply FUNC to ARGS, but record FRAME_FUNCTION (not FUNC) in the
    /// runtime backtrace frame. Used by `eval_sub_cons` when the form
    /// dispatches through a symbol: the symbol is what GNU stores in
    /// specpdl (and what `backtrace-frame` returns), while the
    /// resolved function cell is what actually runs.
    ///
    /// Mirrors GNU's `eval_sub` SYMBOLP arm at `eval.c:2600-2625`,
    /// where `original_fun` (the symbol) is the value written into the
    /// specpdl entry via `record_in_backtrace (original_fun, args, ...)`.
    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    #[doc(hidden)]
    pub fn apply_with_frame_function(
        &mut self,
        frame_function: Value,
        func: Value,
        args: impl Into<LispArgVec>,
    ) -> EvalResult {
        let args = args.into();
        let bt_count = self.specpdl.len();
        self.push_backtrace_frame(frame_function, &args);
        let result = self.maybe_gc_and_quit().and_then(|_| {
            self.maybe_grow_eval_stack(|ctx| ctx.funcall_general_untraced(func, args))
        });
        self.finish_traced_call(bt_count, result)
    }

    /// Unified function dispatch — matches GNU Emacs's funcall_general.
    /// Called by both the tree-walking interpreter (via apply) and the
    /// bytecode VM (via Vm::call_function).
    #[doc(hidden)]
    pub fn funcall_general<A>(&mut self, function: Value, args: A) -> EvalResult
    where
        A: Into<LispArgVec>,
    {
        self.with_redisplay_lisp_reentry(|ctx| ctx.funcall_general_inner(function, args))
    }

    fn funcall_general_inner<A>(&mut self, function: Value, args: A) -> EvalResult
    where
        A: Into<LispArgVec>,
    {
        debug_assert!(
            !self.quit_requested.is_idle_in_read_char(),
            "funcall_general entered while Main is marked idle in read_char (#18052 S4)"
        );
        crate::emacs_core::subr::leaf::debug_assert_no_leaf_active!("funcall");
        let args = args.into();
        let bt_count = self.specpdl.len();
        self.push_backtrace_frame(function, &args);
        // Same GNU Ffuncall arm site as `apply_internal` (eval.c:3189-3190):
        // this entry records its own backtrace frame, so it is a funcall in
        // GNU's sense and must be armable.
        let result = match self.take_debug_on_call_arm(DebugOnCallCode::Funcall) {
            Some(arm) => self
                .do_debug_on_call(arm)
                .and_then(|()| self.funcall_general_untraced(function, args)),
            None => self.funcall_general_untraced(function, args),
        };
        self.finish_traced_call(bt_count, result)
    }

    /// Execute a bytecode function through the JIT tier-up seam. This is THE
    /// dispatch point for every bytecode call: `funcall_general_untraced`
    /// (interpreter / funcall / apply) AND the VM's own bytecode→bytecode
    /// fast paths (`Vm::call_function_untraced_owned`) route here, so a
    /// function called only from compiled code accumulates heat and tiers up
    /// exactly like one called through funcall/eval. (Previously only the
    /// funcall path consulted the plan, so in fully byte-compiled code —
    /// where calls flow through the VM's Op::Call — the JIT never engaged
    /// at all.)
    ///
    /// The `match` over the dispatch plan is intentionally exhaustive: once
    /// a compiled tier exists it MUST be handled here, enforced by the
    /// compiler. Behind the `jit` feature; the default build is unchanged.
    /// Slice 3.1: attempt to run an eligible looping bytecode function natively
    /// via `nmjit` on Main under `NmjitExecutionWitness::BatonWorldTurn` when a
    /// live parallel era is open (`legacy_jit_withdrawn() == true`).
    ///
    /// Returns `Some(Ok(val))` when the compiled kernel completed natively, or
    /// `None` on ineligibility, pending quit/interrupt, or deopt (falling back
    /// seamlessly to the Tier-0 bytecode interpreter).
    /// Lock-free inline probe for Slice 3.1 `nmjit` on Main (`Item 3(a)`).
    ///
    /// Reads `self.cached_nmjit_era` directly by shared reference (ZERO
    /// `RefCell::borrow`, ZERO `Arc::clone`, ZERO `Arc::drop`). Ineligible
    /// callees return `None` in ONE `Acquire` load without staging arguments or
    /// calling out of line.
    /// Per-callee check (`S1` / `S2`) verifying `'sqrt` still resolves to the
    /// primitive `sqrt` subr with no compiler overrides or `debug-on-next-call`.
    /// Check whether every pure primitive subr in `mask` (a bitmask of
    /// `PURE_SUBR_BIT_*`) still resolves to its canonical built-in subr, with no
    /// compiler function overrides and no `debug-on-next-call` armed.
    ///
    /// Unrelated `fset`/`defun`/`defalias`/`advice-add` mutations leave this
    /// returning `true` without invalidating compiled leaves.
    #[cfg(feature = "jit")]
    #[inline(always)]
    fn pure_subrs_active(&self, mask: u16) -> bool {
        use crate::emacs_core::jit::parallel::{
            PURE_SUBR_BIT_BYTE_CODE_FUNCTION_P, PURE_SUBR_BIT_CL_TYPE_OF, PURE_SUBR_BIT_FBOUNDP,
            PURE_SUBR_BIT_GETHASH, PURE_SUBR_BIT_PLIST_GET, PURE_SUBR_BIT_RECORDP,
            PURE_SUBR_BIT_SQRT, PURE_SUBR_BIT_SYMBOL_WITH_POS_P, PURE_SUBR_BIT_TYPE_OF,
            PURE_SUBR_BIT_VECTORP,
        };
        const _: () = {
            assert!(PURE_SUBR_BIT_SQRT == 1 << 0);
            assert!(PURE_SUBR_BIT_RECORDP == 1 << 1);
            assert!(PURE_SUBR_BIT_TYPE_OF == 1 << 2);
            assert!(PURE_SUBR_BIT_SYMBOL_WITH_POS_P == 1 << 3);
            assert!(PURE_SUBR_BIT_FBOUNDP == 1 << 4);
            assert!(PURE_SUBR_BIT_PLIST_GET == 1 << 5);
            assert!(PURE_SUBR_BIT_VECTORP == 1 << 6);
            assert!(PURE_SUBR_BIT_BYTE_CODE_FUNCTION_P == 1 << 7);
            assert!(PURE_SUBR_BIT_GETHASH == 1 << 8);
            assert!(PURE_SUBR_BIT_CL_TYPE_OF == 1 << 9);
        };
        if mask == 0 {
            return true;
        }
        if self.compiler_function_overrides_active() || self.obarray.debug_on_next_call_armed_fast()
        {
            return false;
        }
        static PURE_SUBR_SYMS: std::sync::OnceLock<[neovm_value::intern::SymId; 10]> =
            std::sync::OnceLock::new();
        let syms = PURE_SUBR_SYMS.get_or_init(|| {
            [
                neovm_value::intern::intern("sqrt"),
                neovm_value::intern::intern("recordp"),
                neovm_value::intern::intern("type-of"),
                neovm_value::intern::intern("symbol-with-pos-p"),
                neovm_value::intern::intern("fboundp"),
                neovm_value::intern::intern("plist-get"),
                neovm_value::intern::intern("vectorp"),
                neovm_value::intern::intern("byte-code-function-p"),
                neovm_value::intern::intern("gethash"),
                neovm_value::intern::intern("cl-type-of"),
            ]
        });
        if let Some(cache) = self.cached_nmjit_era.as_deref() {
            let fn_epoch = self.obarray.canonical_function_epoch();
            if cache
                .pure_subr_cached_fn_epoch
                .load(std::sync::atomic::Ordering::Relaxed)
                == fn_epoch
            {
                let active = cache
                    .pure_subr_cached_active_mask
                    .load(std::sync::atomic::Ordering::Relaxed);
                return (active & mask) == mask;
            }
            let mut active = 0u16;
            for (bit, &id) in syms.iter().enumerate() {
                if self
                    .obarray
                    .symbol_function_id(id)
                    .and_then(|v| v.as_subr_id())
                    == Some(id)
                {
                    active |= 1u16 << bit;
                }
            }
            cache
                .pure_subr_cached_active_mask
                .store(active, std::sync::atomic::Ordering::Relaxed);
            cache
                .pure_subr_cached_fn_epoch
                .store(fn_epoch, std::sync::atomic::Ordering::Relaxed);
            return (active & mask) == mask;
        }
        let mut rem = mask;
        while rem != 0 {
            let bit = rem.trailing_zeros() as usize;
            rem &= rem - 1;
            let id = syms[bit];
            if self
                .obarray
                .symbol_function_id(id)
                .and_then(|v| v.as_subr_id())
                != Some(id)
            {
                return false;
            }
        }
        true
    }

    /// Compute the active Main-thread inline-cache epoch for `OwnerRuntimeV2::main_ic_epoch`.
    ///
    /// Returns `0` (disabling all `NmjitCallSiteSlot` fast paths) when debug hooks,
    /// compiler overrides, quit/attention, depth/stack headroom, or registry dispatch
    /// epoch forbid unguarded IC dispatch. Otherwise encodes `(gc_collections, dispatch_epoch)`
    /// with upper 32 bits in `1..=0x8000_0000` (never `0` and never `IC_EPOCH_EMPTY = 1`).
    #[cfg(feature = "jit")]
    #[inline(always)]
    fn nmjit_main_ic_epoch(
        &self,
        reg: &crate::emacs_core::jit::parallel::NmjitCodeRegistry,
    ) -> u64 {
        #[cfg(test)]
        if TEST_NMJIT_FORCE_GC_BEFORE_CALL.load(std::sync::atomic::Ordering::Relaxed) != 0 {
            return 0;
        }
        if self.compiler_function_overrides_active()
            || self.obarray.debug_on_next_call_armed_fast()
            || !self.maybe_quit_hot_ok()
            || self.depth.saturating_add(4) > self.max_depth
            || super::super::bytecode::vm::charge_frame_position(self.bytecode_stack_position, 256)
                .is_none()
        {
            return 0;
        }
        let de = reg.dispatch_epoch();
        if de == 0 {
            return 0;
        }
        let gc = ((self.tagged_heap.gc_collections() as u64) & 0x7FFF_FFFF) + 1;
        (gc << 32) | (de as u64)
    }

    /// Cold open-era Bcall tier probe (`S4`) for
    /// `Vm::resolve_interpreter_stack_call_target`. Kept out of line so
    /// `run_loop` pays only the inline 1-byte `LazyGnuCode::nmjit_ssa_memo`
    /// check for non-candidates.
    #[cfg(feature = "jit")]
    #[cold]
    #[inline(never)]
    pub(crate) fn probe_nmjit_bcall_tier(
        &self,
        bc_data: &super::super::bytecode::ByteCodeFunction,
    ) -> crate::emacs_core::jit::parallel::NmjitBcallProbe {
        use crate::emacs_core::jit::parallel::NmjitBcallProbe;
        if !super::parallel_entry::owner_local::nmjit_enabled() {
            bc_data.mark_nmjit_ssa_ineligible_memo();
            return NmjitBcallProbe::Ineligible;
        }
        let Some(era) = self.cached_nmjit_era.as_deref() else {
            return NmjitBcallProbe::Ineligible;
        };
        era.registry.probe_bcall_tier(bc_data)
    }

    #[cfg(feature = "jit")]
    #[inline(always)]
    fn probe_nmjit_on_main(
        &self,
        bc_data: &super::super::bytecode::ByteCodeFunction,
    ) -> Option<crate::emacs_core::jit::parallel::NmjitLoopDispatch> {
        if !super::parallel_entry::owner_local::nmjit_enabled()
            || bc_data.is_nmjit_ssa_ineligible_fast()
        {
            return None;
        }
        let registry = &self.cached_nmjit_era.as_deref()?.registry;
        // The worker compares the canonical clock, so record the canonical
        // clock here too: Main's admission-header copy lags a redefinition
        // an owner makes under its ticket, and a lagging enqueue epoch would
        // discard every background compile until the header refreshes.
        let fn_epoch_guard = Some((
            self.obarray.function_epoch_word_ptr() as usize,
            self.obarray.canonical_function_epoch(),
        ));
        registry
            .lookup_or_compile_loop_fast_on_main(bc_data, fn_epoch_guard)
            .ok()
            .flatten()
    }

    /// Execute an already-probed Slice 3.1 `nmjit` dispatch handle on Main
    /// under `NmjitExecutionWitness::BatonWorldTurn`.
    ///
    /// Polls the unified 64-bit `ASYNC_ATTENTION.main_poll_word_ptr()` (one
    /// load covering `C-g` / triple-`C-g`, `ProfilerTick`, handled `OsSignal`,
    /// `SIGTERM` -> `kill-emacs`, and open-era `RingWaiter` / closing), or a
    /// static always-nonzero word while `throw-on-input` is bound
    /// (`while-no-input`) so circular lists interrupt identically to GNU.
    /// Execute a compiled Main-thread `nmjit` dispatch (either function entry
    /// or Main-side OSR, `Slice 3.1`–`Slice 3.3b`).
    ///
    /// Caller owns `bytecode_stack_position` charging (`run_nmjit_dispatch_on_main`
    /// charges for a fresh call; `run_nmjit_osr_on_main` reuses the active
    /// interpreter frame's charge).
    #[cfg(feature = "jit")]
    #[inline(never)]
    fn execute_nmjit_main_dispatch(
        &mut self,
        dispatch: crate::emacs_core::jit::parallel::NmjitLoopDispatch,
        bc_data: &super::super::bytecode::ByteCodeFunction,
        args: &mut [Value],
        func_value: &mut Value,
        is_osr: bool,
        bind_stack: &mut super::super::bytecode::vm::BindStack,
    ) -> NmjitMainRunResult {
        // Single `Arc::clone` keeps `registry`, `turn_stats`, `ring_waiter`,
        // and the pre-pinned `main_anchor_head` alive across any era change.
        let Some(era_cache) = self.cached_nmjit_era.as_ref().map(std::sync::Arc::clone) else {
            return NmjitMainRunResult::EntryFallback;
        };
        self.execute_nmjit_main_dispatch_with_era(
            &era_cache, dispatch, bc_data, args, func_value, is_osr, bind_stack,
        )
    }

    #[cfg(feature = "jit")]
    #[inline(never)]
    fn execute_nmjit_main_dispatch_with_era(
        &mut self,
        era_cache: &std::sync::Arc<super::NmjitMainEraCache>,
        dispatch: crate::emacs_core::jit::parallel::NmjitLoopDispatch,
        bc_data: &super::super::bytecode::ByteCodeFunction,
        args: &mut [Value],
        func_value: &mut Value,
        is_osr: bool,
        bind_stack: &mut super::super::bytecode::vm::BindStack,
    ) -> NmjitMainRunResult {
        use super::parallel_entry::driver_core::RingWaiter;
        use crate::emacs_core::jit::parallel::{
            DeoptReason, DirectCallResolve, DirectCallSpec, MAX_DIRECT_CALL_SLOTS, NmjitCallStatus,
            NmjitCodeRegistry, NmjitDeoptOut, NmjitDirectCallEntry, NmjitExecutionWitness,
            NmjitLeafId, NmjitLoopExit, NmjitPollContext, NmjitPollStatus, NmjitRunOutcome,
            OwnerRuntimeV2, WorldBases, itu_invalidation_seq, resolve_deopt_frames_with_float_box,
        };
        /// Lock-free RAII guard publishing Main's current `NativeFrameAnchor`
        /// head into `NmjitMainEraCache::main_anchor_head` (pre-pinned ONCE in
        /// `registry.pinned_anchors` on era creation) across `on_poll`/`on_call`/
        /// `on_resume_callee_deopt`. Nested `nmjit` frames link their anchors
        /// onto `main_anchor_head`, so GC root tracing and stop-time code
        /// liveness walk the entire Main native stack with ZERO mutex locks (`F1`).
        struct MainAnchorPublishGuard<'a> {
            head: &'a std::sync::atomic::AtomicUsize,
            prev: usize,
        }
        impl<'a> MainAnchorPublishGuard<'a> {
            #[inline(always)]
            fn publish(head: &'a std::sync::atomic::AtomicUsize, cur: usize) -> Self {
                let prev = head.swap(cur, std::sync::atomic::Ordering::Release);
                Self { head, prev }
            }
        }
        impl Drop for MainAnchorPublishGuard<'_> {
            #[inline(always)]
            fn drop(&mut self) {
                self.head
                    .store(self.prev, std::sync::atomic::Ordering::Release);
            }
        }
        #[derive(Clone, Copy, PartialEq, Eq)]
        struct DirectCallCacheKey {
            fn_epoch: u64,
            dispatch_epoch: u32,
            gc_collections: usize,
            depth: usize,
            max_depth: usize,
            bc_stack_pos: usize,
            flags: u8,
        }
        impl DirectCallCacheKey {
            #[inline(always)]
            fn capture(ctx: &Context, reg: &NmjitCodeRegistry) -> Self {
                let flags = u8::from(ctx.compiler_function_overrides_active())
                    | (u8::from(ctx.obarray.debug_on_next_call_armed_fast()) << 1)
                    | (u8::from(ctx.maybe_quit_hot_ok()) << 2);
                Self {
                    fn_epoch: ctx.obarray.canonical_function_epoch(),
                    dispatch_epoch: reg.dispatch_epoch(),
                    gc_collections: ctx.tagged_heap.gc_collections(),
                    depth: ctx.depth,
                    max_depth: ctx.max_depth,
                    bc_stack_pos: ctx.bytecode_stack_position,
                    flags,
                }
            }
        }
        // Static always-nonzero poll word used only while `throw-on-input` is
        // bound (`while-no-input`) so compiled loop safepoints invoke
        // `ctx.maybe_quit()` -> `poll_pending_input_for_throw_on_input()` at
        // the interpreter's 256-iteration cadence (`N4`).
        static ALWAYS_POLL_ONE: u64 = 1;

        // Per-callee inlined pure-subr guard (`S1` + eval-depth/debugger parity):
        // check BEFORE rooting `bc_buf` or entering native code. Unrelated
        // `fset`/`defun`/`defalias`/`advice-add` leave `pure_subrs_active`
        // true; only redefining/advising an inlined subr, arming
        // `debug-on-next-call`, or reaching `max-lisp-eval-depth` (where GNU's
        // subr call increments `lisp_eval_depth`) falls back to the bytecode VM.
        let pure_mask = dispatch.inlined_pure_subrs();
        if pure_mask != 0 && (!self.pure_subrs_active(pure_mask) || self.depth >= self.max_depth) {
            return NmjitMainRunResult::EntryFallback;
        }
        let registry: &NmjitCodeRegistry = &era_cache.registry;
        let turn_stats = &era_cache.turn_stats;
        // Cold `maybe_quit()` safety boundary: `maybe_quit()` can invoke
        // arbitrary Lisp (e.g. signal handlers or hooks) that may call
        // `defalias` + `(garbage-collect)` and reclaim `dispatch` BEFORE
        // native code pins its `NativeFrameAnchor`. Root `*func_value` and
        // `args` in `bc_buf` across `maybe_quit()`, write back any GC-moved
        // values, then verify `dispatch.id()` is still active in `registry`
        // (and pure-subr guards still hold) before dereferencing `dispatch`
        // (preserving `while-no-input` native execution while closing the UAF
        // window completely).
        let bc_data = if !self.maybe_quit_hot_ok() {
            let q_base = self.bc_buf.len();
            self.bc_buf.push(*func_value);
            self.bc_buf.extend_from_slice(args);
            let q_res = self.maybe_quit();
            *func_value = self.bc_buf[q_base];
            args.copy_from_slice(&self.bc_buf[q_base + 1..q_base + 1 + args.len()]);
            self.bc_buf.truncate(q_base);
            if let Err(flow) = q_res {
                return NmjitMainRunResult::Flow(flow);
            }
            if !registry.is_leaf_active(dispatch.id())
                || (pure_mask != 0
                    && (!self.pure_subrs_active(pure_mask) || self.depth >= self.max_depth))
            {
                return NmjitMainRunResult::RetryAfterQuit;
            }
            func_value.get_bytecode_data().unwrap_or(bc_data)
        } else {
            bc_data
        };
        let _witness = NmjitExecutionWitness::BatonWorldTurn;
        let poll_word_ptr = if self.throw_on_input_bound() || !self.maybe_quit_hot_ok() {
            std::ptr::from_ref(&ALWAYS_POLL_ONE)
        } else {
            neovm_value::quit::ASYNC_ATTENTION.main_poll_word_ptr()
        };
        let world_bases = WorldBases::new(
            self.obarray.function_epoch_word_ptr(),
            itu_invalidation_seq(),
        );
        let mut deopt_out_buf = std::mem::MaybeUninit::<NmjitDeoptOut>::uninit();
        let deopt_out_ptr = NmjitDeoptOut::init_header(&mut deopt_out_buf);
        let depth_limit = u32::try_from(self.lisp_eval_depth_room()).unwrap_or(u32::MAX);
        let mut rt = OwnerRuntimeV2::new_with_deopt_ptr(
            poll_word_ptr,
            &world_bases,
            registry,
            deopt_out_ptr,
            depth_limit,
        );
        // SAFETY: `bind_stack` lives for this entire activation and is accessed
        // synchronously on Main only inside `nmjit_varbind`/`nmjit_unbind`/`nmjit_save_*`.
        unsafe { rt.set_bind_stack(std::ptr::from_mut(bind_stack)) };
        rt.native_depth = 1;
        // Link this activation's native frame anchor chain onto any enclosing
        // Main `nmjit` activation so GC / code-liveness walks the entire stack
        // from `era_cache.main_anchor_head` with zero mutex locks.
        rt.last_native_frame.store(
            era_cache
                .main_anchor_head
                .load(std::sync::atomic::Ordering::Relaxed),
            std::sync::atomic::Ordering::Relaxed,
        );

        // Root `func_value`, `args`, and any `DirectCall` callee functions in
        // `Context::bc_buf` for the duration of the native call so any GC
        // triggered during `on_poll` / `on_call` keeps them alive AND updates
        // them in place on moving GC (`R5` / `Slice 3.2c`).
        let saved_bc_buf = self.bc_buf.len();
        self.bc_buf.push(*func_value);
        self.bc_buf.extend_from_slice(args);

        // SAFETY: `dispatch` came from `registry` in this live era, keeping its
        // pinned `DirectCallSpec` slice valid for the entire native call.
        let direct_specs: &[DirectCallSpec] = if dispatch.has_direct_calls() {
            unsafe { dispatch.direct_call_specs() }
        } else {
            &[]
        };
        let direct_roots_base = self.bc_buf.len();
        if !direct_specs.is_empty() {
            self.bc_buf
                .resize(direct_roots_base + direct_specs.len(), Value::NIL);
        }
        // Skip 256-byte zero-initialization on kernels without `DirectCall`
        // slots (`S4`): initialize only `&mut direct_entries[..direct_specs.len()]`
        // when `direct_specs` is non-empty.
        let mut direct_entries =
            std::mem::MaybeUninit::<[NmjitDirectCallEntry; MAX_DIRECT_CALL_SLOTS]>::uninit();

        // `resolve` (#45 step 1): at a native entry a bound callee that is not
        // compiled yet may be compiled (or queued) once as a `DirectCall`-only
        // leaf (`CompileAtEntry`); inside a transition's
        // `refresh_after_transition` only installed leaves are bound
        // (`BindOnly`).
        let populate_direct_calls =
            |ctx: &mut Context,
             reg: &NmjitCodeRegistry,
             specs: &[DirectCallSpec],
             entries: &mut [std::mem::MaybeUninit<NmjitDirectCallEntry>],
             resolve: DirectCallResolve| {
                if specs.is_empty() {
                    return;
                }
                if ctx.compiler_function_overrides_active()
                    || ctx.obarray.debug_on_next_call_armed_fast()
                    || !ctx.maybe_quit_hot_ok()
                    || ctx.depth.saturating_add(2) > ctx.max_depth
                {
                    for (i, entry) in entries[..specs.len()].iter_mut().enumerate() {
                        entry.write(NmjitDirectCallEntry::EMPTY);
                        ctx.bc_buf[direct_roots_base + i] = Value::NIL;
                    }
                    return;
                }
                for (i, spec) in specs.iter().enumerate() {
                    let mut resolved = NmjitDirectCallEntry::EMPTY;
                    let mut rooted = Value::NIL;
                    if let neovm_value::symbol::FunctionCellSnapshot::Bound(callee_val) =
                        ctx.obarray.function_cell_snapshot(spec.sym_id)
                        && callee_val.veclike_type() == Some(VecLikeType::ByteCode)
                        && let Some(callee_bc) = callee_val.get_bytecode_data()
                        && let Some(cd) = match reg.probe_compiled_dispatch_lockfree(callee_bc) {
                            Some(cd) => Some(cd),
                            None => reg.resolve_direct_call_target(callee_bc, resolve),
                        }
                        && (cd.is_direct_call_leaf()
                            || (cd.is_speculative_direct_call_leaf()
                                && !cd.is_speculative_dc_disabled()))
                        && (cd.inlined_pure_subrs() == 0
                            || ctx.pure_subrs_active(cd.inlined_pure_subrs()))
                        && (spec.nargs as usize) >= cd.nargs()
                        && (spec.nargs as usize) <= cd.max_args()
                        && callee_bc.constants().len() >= cd.min_constants_len()
                        && super::super::bytecode::vm::charge_frame_position(
                            ctx.bytecode_stack_position,
                            callee_bc.max_stack().get(),
                        )
                        .is_some()
                    {
                        rooted = callee_val;
                        resolved = NmjitDirectCallEntry {
                            entry: cd.entry_addr(),
                            func_bits: callee_val.bits() as u64,
                            consts_ptr: callee_bc.constants().as_ptr().cast::<u64>(),
                            leaf_id: cd.id().get(),
                        };
                    }
                    ctx.bc_buf[direct_roots_base + i] = rooted;
                    entries[i].write(resolved);
                }
            };

        let direct_entries_uninit_ptr: *mut std::mem::MaybeUninit<NmjitDirectCallEntry> =
            direct_entries.as_mut_ptr().cast();
        let direct_entries_ptr: *mut NmjitDirectCallEntry = direct_entries.as_mut_ptr().cast();
        let last_direct_key: std::cell::Cell<Option<DirectCallCacheKey>> =
            std::cell::Cell::new(None);
        if !direct_specs.is_empty() {
            // SAFETY: `direct_specs.len() <= MAX_DIRECT_CALL_SLOTS`; `populate_direct_calls`
            // initializes every slot in `0..direct_specs.len()`.
            let uninit_slice = unsafe {
                std::slice::from_raw_parts_mut(direct_entries_uninit_ptr, direct_specs.len())
            };
            populate_direct_calls(
                self,
                &registry,
                direct_specs,
                uninit_slice,
                DirectCallResolve::CompileAtEntry,
            );
            last_direct_key.set(Some(DirectCallCacheKey::capture(self, &registry)));
            // SAFETY: `direct_entries[..direct_specs.len()]` was just initialized
            // and stays pinned on this stack frame for the entire native call.
            let init_slice =
                unsafe { std::slice::from_raw_parts(direct_entries_ptr, direct_specs.len()) };
            unsafe { rt.set_direct_calls(init_slice) };
        }

        let refresh_after_transition =
            |ctx: &mut Context, reg: &NmjitCodeRegistry, rt_ref: &mut OwnerRuntimeV2| {
                // Refresh caller's constants pointer from GC-rooted `bc_buf[saved_bc_buf]`
                // so moving GC never leaves a stale `callee_constants_ptr` in native code.
                if let Some(cur_bc) = ctx.bc_buf[saved_bc_buf].get_bytecode_data() {
                    rt_ref.callee_constants_ptr = cur_bc.constants().as_ptr().cast::<u64>();
                }
                // `B1`: If Lisp set `quit-flag` or bound `throw-on-input` inside
                // a callee, `ctx.attention` is armed while `ASYNC_ATTENTION` is
                // still 0. Force the next native poll slow AND clear direct-call
                // slots so the very next call/back-edge honors `maybe_quit()`.
                rt_ref.poll_word_ptr = if ctx.throw_on_input_bound() || !ctx.maybe_quit_hot_ok() {
                    std::ptr::from_ref(&ALWAYS_POLL_ONE)
                } else {
                    neovm_value::quit::ASYNC_ATTENTION.main_poll_word_ptr()
                };
                if !direct_specs.is_empty() {
                    let cur_key = DirectCallCacheKey::capture(ctx, reg);
                    if last_direct_key.get() != Some(cur_key) {
                        // SAFETY: native code is suspended inside this synchronous
                        // callback on Main, so `direct_entries` has exclusive access.
                        let entries = unsafe {
                            std::slice::from_raw_parts_mut(
                                direct_entries_uninit_ptr,
                                direct_specs.len(),
                            )
                        };
                        populate_direct_calls(
                            ctx,
                            reg,
                            direct_specs,
                            entries,
                            DirectCallResolve::BindOnly,
                        );
                        last_direct_key.set(Some(cur_key));
                    }
                }
                // SAFETY: Main exclusively holds `BatonWorldTurn`.
                unsafe {
                    rt_ref.set_world_heap(std::ptr::from_mut(&mut *ctx.tagged_heap));
                    rt_ref.set_world_ctx(std::ptr::from_mut(ctx));
                }
                rt_ref.set_itu_has_compiled(ctx.itu.has_compiled());
                rt_ref.set_symbols_with_pos_enabled(ctx.symbols_with_pos_enabled);
                rt_ref.set_pure_subr_guard_ok(
                    pure_mask == 0
                        || (ctx.pure_subrs_active(pure_mask) && ctx.depth < ctx.max_depth),
                );
                rt_ref.main_ic_epoch = ctx.nmjit_main_ic_epoch(reg);
            };

        let registry_ref = registry;
        let turn_stats_ref = &**turn_stats;
        let anchor_head_ref = &*era_cache.main_anchor_head;
        let ctx_ptr: *mut Context = std::ptr::from_mut(self);
        // SAFETY: Main exclusively holds `BatonWorldTurn` and `ctx_ptr` is the
        // sole provenance for `Context` across the native call; cleared before
        // `bc_buf.truncate` below.
        unsafe {
            rt.set_world_heap(std::ptr::from_mut(&mut *(*ctx_ptr).tagged_heap));
            rt.set_world_ctx(ctx_ptr);
        }
        rt.set_itu_has_compiled(unsafe { (*ctx_ptr).itu.has_compiled() });
        rt.set_symbols_with_pos_enabled(unsafe { (*ctx_ptr).symbols_with_pos_enabled });
        rt.set_pure_subr_guard_ok(true);
        rt.main_ic_epoch = unsafe { (*ctx_ptr).nmjit_main_ic_epoch(registry_ref) };
        let transition_state: std::cell::RefCell<(Option<Flow>, u64, bool)> =
            std::cell::RefCell::new((None, 0, false));
        let mut on_poll = |rt_ref: &mut OwnerRuntimeV2, _ret_pc: usize| -> NmjitPollStatus {
            {
                let mut st = transition_state.borrow_mut();
                st.1 = st.1.saturating_add(1);
            }
            turn_stats_ref
                .nmjit_poll_hits
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);

            // SAFETY: `on_poll` executes synchronously on Main while
            // `run_nmjit_dispatch_on_main` holds exclusive `&mut self` and no
            // other reference to `Context` exists during the native call.
            let ctx = unsafe { &mut *ctx_ptr };
            rt_ref.clear_world_heap();
            let _anchor_pub = MainAnchorPublishGuard::publish(
                anchor_head_ref,
                rt_ref
                    .last_native_frame
                    .load(std::sync::atomic::Ordering::Relaxed),
            );
            // 1. Honor C-g / triple-C-g / `ProfilerTick` / handled `OsSignal` /
            //    `SIGTERM` (`kill-emacs`) / `throw-on-input` via canonical
            //    `maybe_quit()` (GNU `src/bytecode.c:864`). Continues natively
            //    on `Ok(())` (e.g., profiler sample tick or inhibited C-g).
            if let Err(flow) = ctx.maybe_quit() {
                transition_state.borrow_mut().0 = Some(flow);
                refresh_after_transition(ctx, registry_ref, rt_ref);
                return NmjitPollStatus::Deopt;
            }
            // If `maybe_quit_slow -> drain_pending_os_signals` (e.g. `SIGUSR1`
            // with `debug-on-event = 'sigusr1`) cleared `ASYNC_ATTENTION::OsSignal`
            // and armed `ctx.quit_flag = t` (in `ctx.attention`), consume that
            // newly armed quit immediately instead of resuming with
            // `ASYNC_ATTENTION == 0` (`F3`).
            if !ctx.maybe_quit_hot_ok()
                && let Err(flow) = ctx.maybe_quit()
            {
                transition_state.borrow_mut().0 = Some(flow);
                refresh_after_transition(ctx, registry_ref, rt_ref);
                return NmjitPollStatus::Deopt;
            }
            if let Some(w) = era_cache.ring_waiter.as_deref() {
                let bits = w.load_bits();
                if bits & RingWaiter::CLOSING_BIT != 0 {
                    refresh_after_transition(ctx, registry_ref, rt_ref);
                    return NmjitPollStatus::Deopt;
                }
                if bits & RingWaiter::RING_WAITER_BIT != 0 {
                    // Yield Main's Baton turn promptly so waiting parallel
                    // owners / keeper collections never stall behind Main's
                    // compiled loop (`S1`). `_anchor_pub` keeps Main's compiled
                    // code and native `UserStackMap` roots live across ALL
                    // stops while Main is parked (`F1`).
                    if let Err(flow) = ctx.green_yield() {
                        transition_state.borrow_mut().0 = Some(flow);
                        refresh_after_transition(ctx, registry_ref, rt_ref);
                        return NmjitPollStatus::Deopt;
                    }
                }
            }
            // Re-validate inlined pure subrs after ANY poll (`S2`): another
            // thread running during `green_yield()` (or Lisp inside
            // `maybe_quit_slow`) may have redefined an inlined subr or armed
            // `debug-on-next-call`.
            if pure_mask != 0 && (!ctx.pure_subrs_active(pure_mask) || ctx.depth >= ctx.max_depth) {
                refresh_after_transition(ctx, registry_ref, rt_ref);
                return NmjitPollStatus::Deopt;
            }
            #[cfg(test)]
            {
                let reloc_fn =
                    TEST_NMJIT_POLL_RELOC_FUNC.swap(0, std::sync::atomic::Ordering::AcqRel);
                let reloc_arg0 =
                    TEST_NMJIT_POLL_RELOC_ARG0.swap(0, std::sync::atomic::Ordering::AcqRel);
                if reloc_fn != 0 || reloc_arg0 != 0 {
                    ctx.gc_collect_exact();
                    if reloc_fn != 0 {
                        // SAFETY: test passes a valid live `Value` bit pattern.
                        ctx.bc_buf[saved_bc_buf] = unsafe { Value::from_bits(reloc_fn) };
                    }
                    if reloc_arg0 != 0 && saved_bc_buf + 1 < ctx.bc_buf.len() {
                        // SAFETY: test passes a valid live `Value` bit pattern.
                        ctx.bc_buf[saved_bc_buf + 1] = unsafe { Value::from_bits(reloc_arg0) };
                    }
                    refresh_after_transition(ctx, registry_ref, rt_ref);
                    return NmjitPollStatus::Deopt;
                }
            }
            refresh_after_transition(ctx, registry_ref, rt_ref);
            NmjitPollStatus::Continue
        };
        let mut on_call = |rt_ref: &mut OwnerRuntimeV2,
                           _ret_pc: usize,
                           callee: Value,
                           call_args_slice: &[Value],
                           out_result: &mut Value|
         -> NmjitCallStatus {
            // #45 step 1 (A): native code stores `slot_idx + 1` on a bound
            // `DirectCall` leaf's `Fallback` edge right before this general
            // call; take it first, so no later path in this activation sees
            // it. Each activation has its own `OwnerRuntimeV2`, and a nested
            // call inside `ctx.apply` runs on a fresh one, so the slot read
            // here can only be this call's.
            let fallback_slot = std::mem::replace(&mut rt_ref.direct_fallback_slot, 0);
            let call_kind = std::mem::replace(&mut rt_ref.call_is_direct_builtin, 0);
            let is_direct_builtin =
                call_kind == crate::emacs_core::jit::parallel::CALL_KIND_DIRECT_BUILTIN;
            let is_apply_call = call_kind == crate::emacs_core::jit::parallel::CALL_KIND_APPLY;
            let is_unbind_call = call_kind == crate::emacs_core::jit::parallel::CALL_KIND_UNBIND;
            let is_varbind_call = call_kind == crate::emacs_core::jit::parallel::CALL_KIND_VARBIND;
            let is_varset_call = call_kind == crate::emacs_core::jit::parallel::CALL_KIND_VARSET;
            let ic_slot_ptr =
                std::mem::replace(&mut rt_ref.call_site_slot_ptr, std::ptr::null_mut());
            transition_state.borrow_mut().2 = true;
            turn_stats_ref
                .nmjit_call_transitions
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            #[cfg(test)]
            {
                let rem =
                    TEST_NMJIT_FORCE_CALL_ERROR_AFTER.load(std::sync::atomic::Ordering::Acquire);
                if rem > 0 {
                    if rem == 1 {
                        TEST_NMJIT_FORCE_CALL_ERROR_AFTER
                            .store(0, std::sync::atomic::Ordering::Release);
                        return NmjitCallStatus::Error;
                    }
                    let _ = TEST_NMJIT_FORCE_CALL_ERROR_AFTER.compare_exchange(
                        rem,
                        rem - 1,
                        std::sync::atomic::Ordering::AcqRel,
                        std::sync::atomic::Ordering::Relaxed,
                    );
                }
            }
            // SAFETY: synchronous Main callback; exclusive `&mut Context`.
            let ctx = unsafe { &mut *ctx_ptr };
            // Fast path for compiled poll-free, call-free leaf callees:
            // skips `bc_buf`, `LispArgVec`, `ctx.apply`, `MainAnchorPublishGuard`,
            // and `refresh_after_transition` completely because a `DirectCall`
            // leaf never triggers GC, yields, or mutates function epochs.
            if fallback_slot == 0
                && call_kind == crate::emacs_core::jit::parallel::CALL_KIND_NORMAL
                && !ctx.compiler_function_overrides_active()
                && !ctx.obarray.debug_on_next_call_armed_fast()
                && ctx.maybe_quit_hot_ok()
                && ctx.depth < ctx.max_depth
                && let Some(callee_val) = if callee.veclike_type() == Some(VecLikeType::ByteCode) {
                    Some(callee)
                } else {
                    callee
                        .as_bare_symbol_id()
                        .and_then(|sym_id| ctx.obarray.symbol_function_id(sym_id))
                        .filter(|v| v.veclike_type() == Some(VecLikeType::ByteCode))
                }
                && let Some(callee_bc) = callee_val.get_bytecode_data()
                && let Some(cd) = registry_ref.probe_compiled_dispatch_lockfree(callee_bc)
                && (cd.is_direct_call_leaf()
                    || (cd.is_speculative_direct_call_leaf() && !cd.is_speculative_dc_disabled()))
                && (cd.inlined_pure_subrs() == 0
                    || (ctx.pure_subrs_active(cd.inlined_pure_subrs())
                        && ctx.depth + 1 < ctx.max_depth))
                && call_args_slice.len() >= cd.nargs()
                && call_args_slice.len() <= cd.max_args()
                && callee_bc.constants().len() >= cd.min_constants_len()
                && let Some(saved_bc_stack) = super::super::bytecode::vm::charge_bytecode_frame(
                    ctx,
                    callee_bc.max_stack().get(),
                )
            {
                let saved_callee = rt_ref.callee_func;
                let saved_consts = rt_ref.callee_constants_ptr;
                let saved_deopt_out = rt_ref.deopt_out;
                let mut leaf_deopt_buf = std::mem::MaybeUninit::<NmjitDeoptOut>::uninit();
                rt_ref.deopt_out = NmjitDeoptOut::init_header(&mut leaf_deopt_buf);
                rt_ref.set_callee(callee_val, callee_bc.constants().as_slice());
                let mut leaf_out_bits: usize = Value::NIL.bits();
                let saved_in_dc = rt_ref.in_direct_call_leaf;
                rt_ref.in_direct_call_leaf = 1;
                let leaf_status = unsafe {
                    cd.invoke_leaf_raw(
                        rt_ref,
                        call_args_slice.as_ptr().cast::<usize>(),
                        call_args_slice.len(),
                        &mut leaf_out_bits,
                    )
                };
                rt_ref.in_direct_call_leaf = saved_in_dc;
                rt_ref.callee_func = saved_callee;
                rt_ref.callee_constants_ptr = saved_consts;
                rt_ref.deopt_out = saved_deopt_out;
                ctx.bytecode_stack_position = saved_bc_stack;
                match NmjitLoopExit::checked(leaf_status) {
                    Some(NmjitLoopExit::Returned) => {
                        turn_stats_ref
                            .nmjit_dispatches
                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        *out_result = unsafe { Value::from_bits(leaf_out_bits) };
                        return NmjitCallStatus::Ok;
                    }
                    Some(NmjitLoopExit::ReturnedF64) => {
                        turn_stats_ref
                            .nmjit_dispatches
                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        *out_result = Value::make_float(f64::from_bits(leaf_out_bits as u64));
                        return NmjitCallStatus::Ok;
                    }
                    Some(NmjitLoopExit::Deopt)
                        if {
                            let (did, rsn) = unsafe { NmjitDeoptOut::read_header(&leaf_deopt_buf) };
                            did != 0 && rsn != DeoptReason::Fallback as u32
                        } =>
                    {
                        let leaf_deopt =
                            unsafe { NmjitDeoptOut::assume_init_after_deopt(&mut leaf_deopt_buf) };
                        // Mid-body leaf deopt after potential mutation: resume
                        // at exact deopt PC without re-running pc 0.
                        rt_ref.clear_world_heap();
                        let _anchor_pub = MainAnchorPublishGuard::publish(
                            anchor_head_ref,
                            rt_ref
                                .last_native_frame
                                .load(std::sync::atomic::Ordering::Relaxed),
                        );
                        let resume_base = ctx.bc_buf.len();
                        ctx.bc_buf.push(callee_val);
                        ctx.bc_buf.extend_from_slice(call_args_slice);
                        let res = if cd.supports_mid_body_deopt()
                            && let Some(desc) =
                                registry_ref.deopt_desc_for_leaf(cd.id(), leaf_deopt.deopt_id)
                            && desc.resumable
                            && !desc.frames.is_empty()
                            && let Ok(frames) = unsafe {
                                resolve_deopt_frames_with_float_box(
                                    &desc,
                                    0,
                                    leaf_deopt,
                                    callee_val,
                                    |f| Ok(Value::make_float(f)),
                                )
                            }
                            && frames.len() == 1
                        {
                            let callee_val = ctx.bc_buf[resume_base];
                            let callee_bc = callee_val.get_bytecode_data().unwrap_or(callee_bc);
                            if leaf_deopt.reason == DeoptReason::DirectCallSpeculation as u32 {
                                registry_ref.record_speculative_dc_miss(cd.id());
                            } else {
                                let _ =
                                    registry_ref.record_deopt_and_maybe_retire(cd.id(), callee_bc);
                            }
                            let frame = &frames[0];
                            let bt_count = ctx.specpdl.len();
                            let rooted_args =
                                LispArgVec::from_slice(&ctx.bc_buf[resume_base + 1..]);
                            ctx.push_backtrace_frame(callee, &rooted_args);
                            ctx.depth += 1;
                            let specpdl_base = ctx.specpdl.len();
                            let condition_stack_base = ctx.condition_stack.len();
                            let resumed = {
                                let mut vm = super::super::bytecode::Vm::from_context(ctx);
                                vm.run_resumed_frame_latched(
                                    callee_bc,
                                    callee_val,
                                    frame.bytecode_pc,
                                    &frame.operands,
                                    frame.handler_depth as usize,
                                    &[],
                                    specpdl_base,
                                    condition_stack_base,
                                    true,
                                )
                            };
                            ctx.depth -= 1;
                            ctx.finish_traced_call(bt_count, resumed)
                        } else {
                            Err(signal(
                                "error",
                                vec![Value::string(
                                    "nmjit: mid-body leaf callee deopt resume unavailable",
                                )],
                            ))
                        };
                        ctx.bc_buf.truncate(resume_base);
                        refresh_after_transition(ctx, registry_ref, rt_ref);
                        return match res {
                            Ok(val) => {
                                *out_result = val;
                                NmjitCallStatus::Ok
                            }
                            Err(flow) => {
                                transition_state.borrow_mut().0 = Some(flow);
                                NmjitCallStatus::Signal
                            }
                        };
                    }
                    _ => {
                        // Pure pc-0 deopt (zero side effects): fall through to
                        // general `ctx.apply` path below.
                    }
                }
            }
            rt_ref.clear_world_heap();
            let _anchor_pub = MainAnchorPublishGuard::publish(
                anchor_head_ref,
                rt_ref
                    .last_native_frame
                    .load(std::sync::atomic::Ordering::Relaxed),
            );
            // Charge the site's bound leaf for its `Fallback`: only a
            // `DirectCall`-only leaf (#45 step 1) retires this way; a loop
            // leaf bound as a `DirectCall` keeps the interpreter-entry rule,
            // which does not count `Fallback`.
            if fallback_slot > MAX_DIRECT_CALL_SLOTS as u64 {
                let ic_slot = unsafe {
                    &*(fallback_slot as usize
                        as *const crate::emacs_core::jit::parallel::NmjitCallSiteSlot)
                };
                if ic_slot.ic_epoch == rt_ref.main_ic_epoch
                    && let Some(nz) = std::num::NonZeroU64::new(ic_slot.leaf_id)
                    && let Some(callee_bc) =
                        unsafe { Value::from_bits(ic_slot.callee_bits as usize) }
                            .get_bytecode_data()
                {
                    let _ = registry_ref
                        .record_direct_call_fallback(NmjitLeafId::from_non_zero(nz), callee_bc);
                }
            } else if let Some(slot_idx) = usize::try_from(fallback_slot)
                .ok()
                .and_then(|slot| slot.checked_sub(1))
                && slot_idx < direct_specs.len()
            {
                // SAFETY: native code is suspended inside this synchronous
                // callback; `direct_entries[..direct_specs.len()]` is
                // initialized and `slot_idx` is in range.
                let entry = unsafe { *direct_entries_ptr.add(slot_idx) };
                if let Some(nz) = std::num::NonZeroU64::new(entry.leaf_id)
                    && let Some(callee_bc) =
                        ctx.bc_buf[direct_roots_base + slot_idx].get_bytecode_data()
                {
                    let _ = registry_ref
                        .record_direct_call_fallback(NmjitLeafId::from_non_zero(nz), callee_bc);
                }
            }

            // `S2`: Root `callee` and `call_args_slice` in `ctx.bc_buf` BEFORE
            // `maybe_quit()` / depth / `ctx.apply` (which can trigger GC before
            // `push_backtrace_frame` runs).
            let nargs = call_args_slice.len();
            let call_roots_base = ctx.bc_buf.len();
            ctx.bc_buf.push(callee);
            ctx.bc_buf.extend_from_slice(call_args_slice);
            let res = if is_unbind_call {
                let count = ctx.bc_buf[call_roots_base].as_fixnum().unwrap_or(0) as usize;
                let bs_ptr = rt_ref.bind_stack_ptr;
                if count == 0 {
                    Ok(Value::NIL)
                } else if bs_ptr.is_null() {
                    Err(signal(
                        "error",
                        vec![Value::string("nmjit: missing bind_stack for unbind")],
                    ))
                } else {
                    let bs =
                        unsafe { &mut *bs_ptr.cast::<super::super::bytecode::vm::BindStack>() };
                    if let Some((keep, target)) = bs.peek_target(count, ctx.specpdl.len()) {
                        bs.truncate(keep);
                        ctx.unbind_to_with_result(target, Ok(Value::NIL))
                    } else {
                        Err(signal(
                            "error",
                            vec![Value::string("nmjit: unbalanced bind_stack unbind")],
                        ))
                    }
                }
            } else if is_varbind_call {
                let sym_val = ctx.bc_buf[call_roots_base];
                let val = ctx.bc_buf[call_roots_base + 1];
                let bs_ptr = rt_ref.bind_stack_ptr;
                if let Some(sym_id) = sym_val.as_bare_symbol_id().or_else(|| {
                    sym_val
                        .as_symbol_with_pos_sym()
                        .and_then(|s| s.as_bare_symbol_id())
                }) && !bs_ptr.is_null()
                {
                    let bind_depth = ctx.specpdl.len();
                    match ctx.specbind_uncached(sym_id, val) {
                        Ok(()) => {
                            let bs = unsafe {
                                &mut *bs_ptr.cast::<super::super::bytecode::vm::BindStack>()
                            };
                            bs.push(bind_depth);
                            Ok(Value::NIL)
                        }
                        Err(flow) => Err(flow),
                    }
                } else {
                    Err(signal(
                        "error",
                        vec![Value::string("nmjit: invalid varbind")],
                    ))
                }
            } else if is_varset_call {
                let sym_val = ctx.bc_buf[call_roots_base];
                let val = ctx.bc_buf[call_roots_base + 1];
                if let Some(sym_id) = sym_val.as_bare_symbol_id().or_else(|| {
                    sym_val
                        .as_symbol_with_pos_sym()
                        .and_then(|s| s.as_bare_symbol_id())
                }) {
                    let mut vm = super::super::bytecode::Vm::from_context(ctx);
                    vm.varset_for_jit(sym_id, val).map(|()| val)
                } else {
                    Err(signal(
                        "error",
                        vec![Value::string("nmjit: invalid varset")],
                    ))
                }
            } else if is_apply_call {
                let rooted_callee = ctx.bc_buf[call_roots_base];
                let mut vm = super::super::bytecode::Vm::from_context(ctx);
                vm.apply_from_stack_for_jit(rooted_callee, call_roots_base + 1, nargs)
            } else if is_direct_builtin {
                let rooted_callee = ctx.bc_buf[call_roots_base];
                if let Some(sym) = rooted_callee.as_bare_symbol_id().or_else(|| {
                    rooted_callee
                        .as_symbol_with_pos_sym()
                        .and_then(|s| s.as_bare_symbol_id())
                }) {
                    let mut vm = super::super::bytecode::Vm::from_context(ctx);
                    // SAFETY: `ctx.bc_buf[call_roots_base + 1..call_roots_base + 1 + nargs]`
                    // was just staged above and stays rooted for the entire call.
                    unsafe { vm.callbuiltinsym_from_stack_for_jit(sym, call_roots_base + 1, nargs) }
                } else {
                    let call_args = LispArgVec::from_slice(&ctx.bc_buf[call_roots_base + 1..]);
                    ctx.apply(rooted_callee, call_args)
                }
            } else {
                // `B1`: GNU `src/bytecode.c:781` runs `maybe_quit()` before EVERY
                // `Bcall`.
                if !ctx.maybe_quit_hot_ok()
                    && let Err(flow) = ctx.maybe_quit()
                {
                    ctx.bc_buf.truncate(call_roots_base);
                    transition_state.borrow_mut().0 = Some(flow);
                    refresh_after_transition(ctx, registry_ref, rt_ref);
                    return NmjitCallStatus::Signal;
                }
                #[cfg(test)]
                if TEST_NMJIT_FORCE_GC_BEFORE_CALL
                    .fetch_update(
                        std::sync::atomic::Ordering::AcqRel,
                        std::sync::atomic::Ordering::Acquire,
                        |n| n.checked_sub(1),
                    )
                    .is_ok()
                {
                    ctx.gc_collect();
                }
                // `S1`: GNU `src/bytecode.c:783-788` signals
                // `(error "Lisp nesting exceeds ‘max-lisp-eval-depth’")` on Bcall
                // depth overflow (NOT `(excessive-lisp-nesting N)` from
                // `enter_interpreted_eval_depth`).
                if ctx.depth + 1 > ctx.max_depth {
                    let mut vm = super::super::bytecode::Vm::from_context(ctx);
                    if let Err(flow) = vm.enter_published_bytecode_call_depth() {
                        ctx.bc_buf.truncate(call_roots_base);
                        transition_state.borrow_mut().0 = Some(flow);
                        refresh_after_transition(ctx, registry_ref, rt_ref);
                        return NmjitCallStatus::Signal;
                    }
                    vm.leave_bytecode_call_depth();
                }
                // Re-read GC-rooted (potentially moved during `maybe_quit`) callee
                // and arguments from `ctx.bc_buf`.
                let rooted_callee = ctx.bc_buf[call_roots_base];
                let cur_ic_epoch = rt_ref.main_ic_epoch;
                let cur_fn_epoch = ctx.obarray.canonical_function_epoch();
                let ic_hit_target = if fallback_slot == 0
                    && !ic_slot_ptr.is_null()
                    && cur_ic_epoch != 0
                    && !ctx.obarray.debug_on_next_call_armed_fast()
                    && !ctx.compiler_function_overrides_active()
                {
                    let slot = unsafe { &*ic_slot_ptr };
                    if slot.ic_epoch == cur_ic_epoch
                        && slot.fn_epoch == cur_fn_epoch
                        && (slot.kind == crate::emacs_core::jit::parallel::IC_KIND_SUBR
                            || slot.kind == crate::emacs_core::jit::parallel::IC_KIND_NONLEAF_BC)
                    {
                        Some(unsafe { Value::from_bits(slot.callee_bits as usize) })
                    } else {
                        None
                    }
                } else {
                    None
                };
                let fast_target = if ic_hit_target.is_some() {
                    ic_hit_target
                } else if !ctx.obarray.debug_on_next_call_armed_fast()
                    && !ctx.compiler_function_overrides_active()
                {
                    if matches!(
                        rooted_callee.kind(),
                        ValueKind::Subr(_)
                            | ValueKind::Veclike(VecLikeType::Subr | VecLikeType::ByteCode)
                    ) {
                        Some(rooted_callee)
                    } else {
                        rooted_callee
                            .as_bare_symbol_id()
                            .and_then(|sym_id| ctx.obarray.symbol_function_id(sym_id))
                    }
                } else {
                    None
                };
                if let Some(cell) = fast_target
                    && matches!(
                        cell.kind(),
                        ValueKind::Subr(_) | ValueKind::Veclike(VecLikeType::Subr)
                    )
                    && let Some(resolved) =
                        super::super::bytecode::vm::ResolvedBuiltinCallee::from_subr_value(cell)
                {
                    if ic_hit_target.is_none()
                        && fallback_slot == 0
                        && !ic_slot_ptr.is_null()
                        && cur_ic_epoch != 0
                        && ctx.nmjit_main_ic_epoch(registry_ref) == cur_ic_epoch
                    {
                        let slot = unsafe { &mut *ic_slot_ptr };
                        slot.fn_epoch = cur_fn_epoch;
                        slot.entry = 0;
                        slot.callee_bits = cell.bits() as u64;
                        slot.consts_ptr = std::ptr::null();
                        slot.leaf_id = 0;
                        slot.max_stack = 0;
                        slot.pure_mask = 0;
                        slot.supports_mid_body_deopt = 0;
                        slot.is_speculative_leaf = 0;
                        slot.kind = crate::emacs_core::jit::parallel::IC_KIND_SUBR;
                        slot.ic_epoch = cur_ic_epoch;
                    }
                    // Fast Sub-case 3: direct Rust built-in subr dispatch on
                    // the staged `bc_buf` span (zero `LispArgVec`, zero `ctx.apply`).
                    // SAFETY: `bc_buf[call_roots_base + 1..call_roots_base + 1 + nargs]`
                    // is staged and rooted for the duration of the call.
                    unsafe {
                        super::super::bytecode::Vm::call_resolved_builtin_symbol_for_jit(
                            ctx,
                            rooted_callee,
                            call_roots_base + 1,
                            nargs,
                            resolved,
                        )
                    }
                } else if nargs <= 16
                    && let Some(callee_val) = fast_target
                    && callee_val.veclike_type() == Some(VecLikeType::ByteCode)
                    && let Some(callee_bc) = callee_val.get_bytecode_data()
                    && let Some(cd) = registry_ref.probe_compiled_dispatch_lockfree(callee_bc)
                    && nargs >= cd.nargs()
                    && nargs <= cd.max_args()
                    && callee_bc.constants().len() >= cd.min_constants_len()
                    && (cd.inlined_pure_subrs() == 0
                        || (ctx.pure_subrs_active(cd.inlined_pure_subrs())
                            && ctx.depth + 1 < ctx.max_depth))
                    && let Some(saved_bc_stack) = super::super::bytecode::vm::charge_bytecode_frame(
                        ctx,
                        callee_bc.max_stack().get(),
                    )
                {
                    if ic_hit_target.is_none()
                        && fallback_slot == 0
                        && !ic_slot_ptr.is_null()
                        && cur_ic_epoch != 0
                        && callee_bc.max_stack().get() <= usize::from(u16::MAX)
                        && ctx.nmjit_main_ic_epoch(registry_ref) == cur_ic_epoch
                    {
                        let slot = unsafe { &mut *ic_slot_ptr };
                        if (slot.flags & crate::emacs_core::jit::parallel::IC_FLAG_DYNAMIC_CALLEE)
                            == 0
                            || rooted_callee.veclike_type() == Some(VecLikeType::ByteCode)
                        {
                            slot.fn_epoch = cur_fn_epoch;
                            slot.entry = cd.entry_addr();
                            slot.callee_bits = callee_val.bits() as u64;
                            slot.consts_ptr = callee_bc.constants().as_ptr().cast::<u64>();
                            slot.leaf_id = cd.id().get();
                            slot.max_stack = callee_bc.max_stack().get() as u16;
                            slot.pure_mask = cd.inlined_pure_subrs();
                            slot.supports_mid_body_deopt = u8::from(cd.supports_mid_body_deopt());
                            slot.is_speculative_leaf =
                                u8::from(cd.is_speculative_direct_call_leaf());
                            slot.kind = crate::emacs_core::jit::parallel::IC_KIND_NONLEAF_BC;
                            slot.ic_epoch = cur_ic_epoch;
                        }
                    }
                    // Fast Sub-case 2: direct native-to-native `nmjit` call.
                    let mut local_args = [Value::NIL; 16];
                    local_args[..nargs].copy_from_slice(
                        &ctx.bc_buf[call_roots_base + 1..call_roots_base + 1 + nargs],
                    );
                    let bt = ctx.push_backtrace_frame_from_bc_stack(
                        rooted_callee,
                        call_roots_base + 1,
                        nargs,
                    );
                    ctx.depth += 1;
                    let mut callee_func_val = callee_val;
                    let call_res = if (!cd.has_direct_calls() || era_cache.ring_waiter.is_none())
                        && ctx.maybe_quit_hot_ok()
                    {
                        if let Some(res) = ctx.run_nmjit_fast_on_main(
                            cd,
                            callee_bc,
                            &mut local_args[..nargs],
                            &mut callee_func_val,
                        ) {
                            res
                        } else {
                            ctx.bytecode_stack_position = saved_bc_stack;
                            let callee_bc =
                                callee_func_val.get_bytecode_data().unwrap_or(callee_bc);
                            let fallback_args = LispArgVec::from_slice(
                                &ctx.bc_buf[call_roots_base + 1..call_roots_base + 1 + nargs],
                            );
                            let mut vm = super::super::bytecode::Vm::from_context(ctx);
                            vm.execute_with_func_value(callee_bc, fallback_args, callee_func_val)
                        }
                    } else {
                        let entry_specpdl_base = ctx.specpdl.len();
                        let entry_condition_stack_base = ctx.condition_stack.len();
                        let mut child_bind_stack = super::super::bytecode::vm::BindStack::new();
                        let run_res = ctx.execute_nmjit_main_dispatch_with_era(
                            era_cache,
                            cd,
                            callee_bc,
                            &mut local_args[..nargs],
                            &mut callee_func_val,
                            false,
                            &mut child_bind_stack,
                        );
                        match run_res {
                            NmjitMainRunResult::Returned(val) => {
                                ctx.condition_stack.truncate(entry_condition_stack_base);
                                if ctx.specpdl.len() > entry_specpdl_base {
                                    ctx.unbind_to_with_result(entry_specpdl_base, Ok(val))
                                } else {
                                    Ok(val)
                                }
                            }
                            NmjitMainRunResult::Flow(flow) => {
                                ctx.condition_stack.truncate(entry_condition_stack_base);
                                if ctx.specpdl.len() > entry_specpdl_base {
                                    ctx.unbind_to_with_result(entry_specpdl_base, Err(flow))
                                } else {
                                    Err(flow)
                                }
                            }
                            NmjitMainRunResult::DeoptAt {
                                pc,
                                operands,
                                handler_depth,
                            } => {
                                let callee_bc =
                                    callee_func_val.get_bytecode_data().unwrap_or(callee_bc);
                                let mut vm = super::super::bytecode::Vm::from_context(ctx);
                                vm.run_resumed_frame_latched(
                                    callee_bc,
                                    callee_func_val,
                                    pc,
                                    &operands,
                                    handler_depth,
                                    child_bind_stack.as_slice(),
                                    entry_specpdl_base,
                                    entry_condition_stack_base,
                                    true,
                                )
                            }
                            NmjitMainRunResult::NonLocalFlowAt {
                                operands,
                                handler_depth,
                                flow,
                            } => {
                                let callee_bc =
                                    callee_func_val.get_bytecode_data().unwrap_or(callee_bc);
                                let mut vm = super::super::bytecode::Vm::from_context(ctx);
                                vm.resume_nonlocal_from_native_deopt(
                                    callee_bc,
                                    callee_func_val,
                                    &operands,
                                    handler_depth,
                                    child_bind_stack.as_slice(),
                                    entry_specpdl_base,
                                    entry_condition_stack_base,
                                    flow,
                                )
                            }
                            NmjitMainRunResult::EntryFallback
                            | NmjitMainRunResult::RetryAfterQuit => {
                                ctx.condition_stack.truncate(entry_condition_stack_base);
                                ctx.bytecode_stack_position = saved_bc_stack;
                                let callee_bc =
                                    callee_func_val.get_bytecode_data().unwrap_or(callee_bc);
                                let fallback_args = LispArgVec::from_slice(
                                    &ctx.bc_buf[call_roots_base + 1..call_roots_base + 1 + nargs],
                                );
                                let mut vm = super::super::bytecode::Vm::from_context(ctx);
                                vm.execute_with_func_value(
                                    callee_bc,
                                    fallback_args,
                                    callee_func_val,
                                )
                            }
                        }
                    };
                    ctx.bytecode_stack_position = saved_bc_stack;
                    ctx.depth -= 1;
                    ctx.finish_traced_builtin_call(bt, call_res)
                } else {
                    let call_args = LispArgVec::from_slice(&ctx.bc_buf[call_roots_base + 1..]);
                    ctx.apply(rooted_callee, call_args)
                }
            };
            ctx.bc_buf.truncate(call_roots_base);
            refresh_after_transition(ctx, registry_ref, rt_ref);
            match res {
                Ok(val) => {
                    *out_result = val;
                    NmjitCallStatus::Ok
                }
                Err(flow) => {
                    transition_state.borrow_mut().0 = Some(flow);
                    NmjitCallStatus::Signal
                }
            }
        };
        let mut on_resume_callee_deopt = |rt_ref: &mut OwnerRuntimeV2,
                                          _ret_pc: usize,
                                          slot_idx: usize,
                                          call_args_slice: &[Value],
                                          callee_deopt_out: &NmjitDeoptOut,
                                          out_result: &mut Value|
         -> NmjitCallStatus {
            transition_state.borrow_mut().2 = true;
            // SAFETY: synchronous Main callback; exclusive `&mut Context`.
            let ctx = unsafe { &mut *ctx_ptr };
            rt_ref.clear_world_heap();
            let _anchor_pub = MainAnchorPublishGuard::publish(
                anchor_head_ref,
                rt_ref
                    .last_native_frame
                    .load(std::sync::atomic::Ordering::Relaxed),
            );
            let is_ic_slot = slot_idx >= MAX_DIRECT_CALL_SLOTS;
            if !is_ic_slot && slot_idx >= direct_specs.len() {
                transition_state.borrow_mut().0 = Some(signal(
                    "error",
                    vec![Value::string(
                        "nmjit: direct-call slot out of bounds on callee deopt resume",
                    )],
                ));
                refresh_after_transition(ctx, registry_ref, rt_ref);
                return NmjitCallStatus::Error;
            }
            // `S2`: Root `callee_func_val` (for IC slots) and `call_args_slice`
            // in `ctx.bc_buf` BEFORE `resolve_deopt_frames_with_float_box`
            // (which may allocate/GC).
            let resume_roots_base = ctx.bc_buf.len();
            let (leaf_id_raw, callee_func_root_idx, callee_sym_id, args_start_idx) = if is_ic_slot {
                let ic_slot = unsafe {
                    &*(slot_idx as *const crate::emacs_core::jit::parallel::NmjitCallSiteSlot)
                };
                let callee_val = unsafe { Value::from_bits(ic_slot.callee_bits as usize) };
                ctx.bc_buf.push(callee_val);
                ctx.bc_buf.extend_from_slice(call_args_slice);
                (
                    ic_slot.leaf_id,
                    resume_roots_base,
                    ic_slot.sym_id,
                    resume_roots_base + 1,
                )
            } else {
                ctx.bc_buf.extend_from_slice(call_args_slice);
                // SAFETY: native code is suspended, reading `direct_entries[slot_idx]`.
                let leaf_id_raw = unsafe { (*direct_entries_ptr.add(slot_idx)).leaf_id };
                (
                    leaf_id_raw,
                    direct_roots_base + slot_idx,
                    direct_specs[slot_idx].sym_id,
                    resume_roots_base,
                )
            };
            let callee_func_val = ctx.bc_buf[callee_func_root_idx];
            let res = if let Some(nz) = std::num::NonZeroU64::new(leaf_id_raw)
                && let Some(callee_bc) = callee_func_val.get_bytecode_data()
                && let Some(desc) = registry_ref
                    .deopt_desc_for_leaf(NmjitLeafId::from_non_zero(nz), callee_deopt_out.deopt_id)
                && desc.resumable
                && !desc.frames.is_empty()
                && let Ok(frames) = unsafe {
                    resolve_deopt_frames_with_float_box(
                        &desc,
                        0,
                        callee_deopt_out,
                        callee_func_val,
                        |f| Ok(Value::make_float(f)),
                    )
                }
                && frames.len() == 1
            {
                // Re-read post-GC rooted callee + args after float boxing.
                let callee_func_val = ctx.bc_buf[callee_func_root_idx];
                let callee_bc = callee_func_val.get_bytecode_data().unwrap_or(callee_bc);
                let leaf_id = NmjitLeafId::from_non_zero(nz);
                if callee_deopt_out.reason == DeoptReason::DirectCallSpeculation as u32 {
                    registry_ref.record_speculative_dc_miss(leaf_id);
                } else {
                    let _ = registry_ref.record_deopt_and_maybe_retire(leaf_id, callee_bc);
                }
                let frame = &frames[0];
                let bt_count = ctx.specpdl.len();
                let callee_sym = Value::from_sym_id(callee_sym_id);
                let rooted_args = LispArgVec::from_slice(&ctx.bc_buf[args_start_idx..]);
                ctx.push_backtrace_frame(callee_sym, &rooted_args);
                ctx.depth += 1;
                let specpdl_base = ctx.specpdl.len();
                let condition_stack_base = ctx.condition_stack.len();
                let resumed = {
                    let mut vm = super::super::bytecode::Vm::from_context(ctx);
                    vm.run_resumed_frame_latched(
                        callee_bc,
                        callee_func_val,
                        frame.bytecode_pc,
                        &frame.operands,
                        frame.handler_depth as usize,
                        &[],
                        specpdl_base,
                        condition_stack_base,
                        true,
                    )
                };
                ctx.depth -= 1;
                ctx.finish_traced_call(bt_count, resumed)
            } else {
                // `S3`: `on_resume_callee_deopt` runs ONLY after a mid-body
                // callee deopt (`deopt_id != 0 && reason != Fallback`) where
                // the callee may already have mutated Lisp state. NEVER re-run
                // the callee from pc 0 via `ctx.apply`; fail closed instead.
                Err(signal(
                    "error",
                    vec![Value::string(
                        "nmjit: mid-body callee deopt resume unavailable",
                    )],
                ))
            };
            ctx.bc_buf.truncate(resume_roots_base);
            refresh_after_transition(ctx, registry_ref, rt_ref);
            match res {
                Ok(val) => {
                    *out_result = val;
                    NmjitCallStatus::Ok
                }
                Err(flow) => {
                    transition_state.borrow_mut().0 = Some(flow);
                    NmjitCallStatus::Signal
                }
            }
        };
        let mut poll_ctx = NmjitPollContext {
            on_poll: &mut on_poll,
            on_call: Some(&mut on_call),
            on_resume_callee_deopt: Some(&mut on_resume_callee_deopt),
            last_error: None,
        };
        rt.poll_ctx = std::ptr::from_mut(&mut poll_ctx).cast::<()>();

        // Publish OSR transfer visibility BEFORE entering native code so any
        // concurrent Lisp callback (`on_poll -> green_yield` or `on_call`)
        // observes the live OSR frame in `neomacs-parallel-stats`; rolled back
        // below if the prologue rejects (`OsrEntryRejected`), dispatch errs, or
        // an entry/header guard deopts before any loop progress occurs.
        if is_osr {
            turn_stats
                .nmjit_osr_transfers
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            turn_stats
                .nmjit_dispatches
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }

        #[cfg(test)]
        TEST_MAIN_NMJIT_ENTERED.fetch_add(1, std::sync::atomic::Ordering::Release);

        // SAFETY: `dispatch` came from `registry` in the live open era, Main
        // holds `BatonWorldTurn`, `rt` + `poll_ctx` + `world_bases` stay pinned
        // for the entire call, and `func_value`/`args` are rooted in `bc_buf`.
        let outcome = unsafe {
            registry.run_loop_dispatch_outcome(
                dispatch,
                &mut rt,
                *func_value,
                bc_data.constants().as_slice(),
                args,
            )
        };
        rt.poll_ctx = std::ptr::null_mut();
        rt.clear_world_heap();
        let direct_call_executed = rt.direct_call_executed != 0;
        let osr_progress = rt.osr_progress != 0;
        drop(poll_ctx);
        let _ = (on_resume_callee_deopt, on_call, on_poll);
        drop(rt);
        let (poll_flow, local_poll_hits, transition_call_occurred) = transition_state.into_inner();
        let any_call_occurred = transition_call_occurred || direct_call_executed;
        // Write back GC-traced (potentially relocated) copies of `func_value`
        // and `args` BEFORE truncating `bc_buf` whenever a poll, transition
        // call, or deopt occurred so any pc-0 fallback rerun or mid-body
        // resume after a moving GC sees live post-GC words (`R5` / `S5`).
        if local_poll_hits > 0
            || transition_call_occurred
            || matches!(outcome, Ok(NmjitRunOutcome::Deopt))
        {
            *func_value = self.bc_buf[saved_bc_buf];
            args.copy_from_slice(&self.bc_buf[saved_bc_buf + 1..saved_bc_buf + 1 + args.len()]);
        }
        self.bc_buf.truncate(saved_bc_buf);
        let bc_data = func_value.get_bytecode_data().unwrap_or(bc_data);

        let rollback_osr_witness = || {
            turn_stats
                .nmjit_osr_transfers
                .fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
            turn_stats
                .nmjit_dispatches
                .fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
        };
        if is_osr {
            // Roll back `:nmjit-osr-transfers` unless native OSR actually
            // completed (`Returned`/`ReturnedF64`), made in-body native
            // progress (`osr_progress`: reached a back-edge `Poll` or
            // completed a vector mutation), observed a safepoint poll, or
            // executed a Lisp call. Entry-block or iteration-0 header-guard
            // deopts never fire the witness vacuously.
            let osr_executed = match outcome {
                Ok(NmjitRunOutcome::Returned(_) | NmjitRunOutcome::ReturnedF64(_)) => true,
                Ok(NmjitRunOutcome::Deopt) => {
                    let (_, deopt_reason) = unsafe { NmjitDeoptOut::read_header(&deopt_out_buf) };
                    deopt_reason != DeoptReason::OsrEntryRejected as u32
                        && (osr_progress || local_poll_hits > 0 || any_call_occurred)
                }
                Ok(NmjitRunOutcome::Signal | NmjitRunOutcome::Error) => {
                    osr_progress || local_poll_hits > 0 || any_call_occurred || poll_flow.is_some()
                }
                Err(_) => false,
            };
            if !osr_executed {
                rollback_osr_witness();
            }
        } else if matches!(
            outcome,
            Ok(NmjitRunOutcome::Returned(_) | NmjitRunOutcome::ReturnedF64(_))
        ) || local_poll_hits > 0
        {
            turn_stats
                .nmjit_dispatches
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        if let Some(flow) = poll_flow {
            if matches!(outcome, Ok(NmjitRunOutcome::Deopt)) {
                let deopt_out =
                    unsafe { NmjitDeoptOut::assume_init_after_deopt(&mut deopt_out_buf) };
                if dispatch.supports_mid_body_deopt()
                    && deopt_out.deopt_id != 0
                    && deopt_out.reason != DeoptReason::Fallback as u32
                    && let Some(desc) =
                        registry.deopt_desc_for_leaf(dispatch.id(), deopt_out.deopt_id)
                    && desc.resumable
                    && !desc.frames.is_empty()
                    && let Ok(mut frames) = unsafe {
                        resolve_deopt_frames_with_float_box(&desc, 0, deopt_out, *func_value, |f| {
                            Ok(Value::make_float(f))
                        })
                    }
                    && frames.len() == 1
                    && frames[0].handler_depth > 0
                {
                    let frame = frames.remove(0);
                    return NmjitMainRunResult::NonLocalFlowAt {
                        operands: frame.operands,
                        handler_depth: frame.handler_depth as usize,
                        flow,
                    };
                }
            }
            return NmjitMainRunResult::Flow(flow);
        }
        match outcome {
            Ok(NmjitRunOutcome::Returned(result)) => NmjitMainRunResult::Returned(result),
            Ok(NmjitRunOutcome::ReturnedF64(f)) => {
                NmjitMainRunResult::Returned(Value::make_float(f))
            }
            Ok(NmjitRunOutcome::Deopt) => {
                let deopt_out =
                    unsafe { NmjitDeoptOut::assume_init_after_deopt(&mut deopt_out_buf) };
                if is_osr && deopt_out.reason == DeoptReason::OsrEntryRejected as u32 {
                    // OSR prologue rejected before executing any loop
                    // instruction (zero side effects).
                    return NmjitMainRunResult::EntryFallback;
                }
                // Count only real runtime deopts (excluding `InterruptOrClosing`,
                // `Fallback`/arity fallbacks, and `NonLocalControl`) toward
                // per-source retirement and negative caching (`R6` / `S4`).
                if deopt_out.reason != DeoptReason::InterruptOrClosing as u32
                    && deopt_out.reason != DeoptReason::Fallback as u32
                    && deopt_out.reason != DeoptReason::NonLocalControl as u32
                {
                    let _ = registry.record_deopt_and_maybe_retire(dispatch.id(), bc_data);
                }
                // Positive mid-body `DeoptDesc` resumption gate (`Slice 3.2a` / `R1`):
                // resume ONLY when the descriptor explicitly carries a real
                // verified mid-body frame (`desc.resumable && !desc.frames.is_empty()`).
                if dispatch.supports_mid_body_deopt()
                    && deopt_out.deopt_id != 0
                    && deopt_out.reason != DeoptReason::Fallback as u32
                    && let Some(desc) =
                        registry.deopt_desc_for_leaf(dispatch.id(), deopt_out.deopt_id)
                    && desc.resumable
                    && !desc.frames.is_empty()
                {
                    // SAFETY: `deopt_out` was populated by the just-returned
                    // `nmjit` frame; Main holds BatonWorldTurn and may box any
                    // `UnboxedF64SpillSlot` via `Value::make_float`.
                    if let Ok(mut frames) = unsafe {
                        resolve_deopt_frames_with_float_box(&desc, 0, deopt_out, *func_value, |f| {
                            Ok(Value::make_float(f))
                        })
                    } && frames.len() == 1
                    {
                        let frame = frames.remove(0);
                        return NmjitMainRunResult::DeoptAt {
                            pc: frame.bytecode_pc,
                            operands: frame.operands,
                            handler_depth: frame.handler_depth as usize,
                        };
                    }
                }
                if is_osr {
                    // Hard invariant (`Slice 3.3b`): every OSR in-body deopt
                    // MUST carry a resumable frame; never silently fall back
                    // and re-execute loop iterations.
                    debug_assert!(
                        false,
                        "nmjit OSR in-body deopt without resumable frame (deopt_id={}, reason={})",
                        deopt_out.deopt_id, deopt_out.reason
                    );
                    return NmjitMainRunResult::Flow(signal(
                        "error",
                        vec![Value::string(
                            "nmjit: OSR mid-body deopt resume unavailable",
                        )],
                    ));
                }
                // `S3`: If any Lisp call already ran during this native frame,
                // never fall back to pc 0 and re-execute side effects; fail
                // closed if mid-body resume could not reconstruct the frame.
                if any_call_occurred {
                    return NmjitMainRunResult::Flow(signal(
                        "error",
                        vec![Value::string(
                            "nmjit: mid-body deopt resume unavailable after call",
                        )],
                    ));
                }
                // Pure pc-0 deopt (Slice 3.1 `N3`, prologue arity fallback, or
                // frameless fallback): caller restores stack charge and re-runs
                // from pc 0.
                NmjitMainRunResult::EntryFallback
            }
            Ok(NmjitRunOutcome::Error | NmjitRunOutcome::Signal) | Err(_) => {
                // `S3`: Never map an `Error`/`Signal` native exit to fallback
                // (which would silently re-run from pc 0 after side effects);
                // always fail closed.
                NmjitMainRunResult::Flow(signal(
                    "error",
                    vec![Value::string("nmjit: unrecoverable native execution error")],
                ))
            }
        }
    }

    /// Zero-lock, zero-`Arc`, zero-`bc_buf` fast entry on Main for compiled
    /// poll-free, call-free `nmjit` leaves (`dispatch.is_direct_call_leaf()`).
    ///
    /// Because a `DirectCall` leaf contains no polls, no general Lisp calls,
    /// and no GC safepoints, neither GC nor code reclamation can run during
    /// `invoke_leaf_raw`. On the rare `Deopt` exit, mid-body resumable deopts
    /// reconstruct the bytecode frame and resume via `run_resumed_frame_latched`,
    /// preserving exact mutation/side-effect semantics.
    #[cfg(feature = "jit")]
    #[inline]
    fn run_nmjit_leaf_fast_on_main(
        &mut self,
        dispatch: crate::emacs_core::jit::parallel::NmjitLoopDispatch,
        bc_data: &super::super::bytecode::ByteCodeFunction,
        args: &mut [Value],
        func_value: &mut Value,
    ) -> Option<EvalResult> {
        use crate::emacs_core::jit::parallel::{
            DeoptReason, NmjitCodeRegistry, NmjitDeoptOut, NmjitLoopExit, OwnerRuntimeV2,
            WorldBases, itu_invalidation_seq, resolve_deopt_frames_with_float_box,
        };
        let pure_mask = dispatch.inlined_pure_subrs();
        if pure_mask != 0 && (!self.pure_subrs_active(pure_mask) || self.depth >= self.max_depth) {
            return None;
        }
        let constants = bc_data.constants().as_slice();
        if args.len() < dispatch.nargs()
            || args.len() > dispatch.max_args()
            || constants.len() < dispatch.min_constants_len()
        {
            return None;
        }
        let world_bases = WorldBases::new(
            self.obarray.function_epoch_word_ptr(),
            itu_invalidation_seq(),
        );
        let mut deopt_out_buf = std::mem::MaybeUninit::<NmjitDeoptOut>::uninit();
        let deopt_out_ptr = NmjitDeoptOut::init_header(&mut deopt_out_buf);
        let itu_has_compiled = self.itu.has_compiled();
        let symbols_with_pos_enabled = self.symbols_with_pos_enabled;
        let ctx_ptr: *mut Context = std::ptr::from_mut(self);
        // SAFETY: Main holds `BatonWorldTurn`; derive `registry_ptr` and
        // `tagged_heap` from `ctx_ptr` so no overlapping `&Context` exists
        // while native code holds `world_ctx = ctx_ptr`.
        let registry_ptr: *const NmjitCodeRegistry = unsafe {
            let Some(era_cache) = (*ctx_ptr).cached_nmjit_era.as_deref() else {
                return None;
            };
            std::ptr::from_ref(&*era_cache.registry)
        };
        let mut rt = OwnerRuntimeV2::new_with_deopt_ptr(
            neovm_value::quit::ASYNC_ATTENTION.main_poll_word_ptr(),
            &world_bases,
            unsafe { &*registry_ptr },
            deopt_out_ptr,
            u32::MAX,
        );
        rt.native_depth = 1;
        rt.set_callee(*func_value, constants);
        rt.set_itu_has_compiled(itu_has_compiled);
        rt.set_symbols_with_pos_enabled(symbols_with_pos_enabled);
        rt.set_pure_subr_guard_ok(true);
        unsafe {
            rt.set_world_heap(std::ptr::from_mut(&mut *(*ctx_ptr).tagged_heap));
            rt.set_world_ctx(ctx_ptr);
        }
        #[cfg(test)]
        TEST_MAIN_NMJIT_ENTERED.fetch_add(1, std::sync::atomic::Ordering::Release);
        let mut out_bits: usize = Value::NIL.bits();
        // SAFETY: `dispatch` is a poll-free, call-free leaf from this live
        // registry; no GC or era close can occur during execution.
        let status = unsafe {
            dispatch.invoke_leaf_raw(
                &mut rt,
                args.as_ptr().cast::<usize>(),
                args.len(),
                &mut out_bits,
            )
        };
        rt.clear_world_heap();
        drop(rt);
        match NmjitLoopExit::checked(status) {
            Some(NmjitLoopExit::Returned) => {
                if let Some(era) = self.cached_nmjit_era.as_deref()
                    && era.ring_waiter.is_some()
                {
                    era.turn_stats
                        .nmjit_dispatches
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
                // SAFETY: compiled kernel wrote a valid tagged `Value` word.
                Some(Ok(unsafe { Value::from_bits(out_bits) }))
            }
            Some(NmjitLoopExit::ReturnedF64) => {
                if let Some(era) = self.cached_nmjit_era.as_deref()
                    && era.ring_waiter.is_some()
                {
                    era.turn_stats
                        .nmjit_dispatches
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
                Some(Ok(Value::make_float(f64::from_bits(out_bits as u64))))
            }
            Some(NmjitLoopExit::Deopt) => {
                let deopt_out =
                    unsafe { NmjitDeoptOut::assume_init_after_deopt(&mut deopt_out_buf) };
                let registry = self
                    .cached_nmjit_era
                    .as_deref()
                    .map(|e| std::sync::Arc::clone(&e.registry));
                if let Some(reg) = registry.as_deref() {
                    if deopt_out.reason != DeoptReason::InterruptOrClosing as u32
                        && deopt_out.reason != DeoptReason::Fallback as u32
                    {
                        let _ = reg.record_deopt_and_maybe_retire(dispatch.id(), bc_data);
                    }
                    if dispatch.supports_mid_body_deopt()
                        && deopt_out.deopt_id != 0
                        && deopt_out.reason != DeoptReason::Fallback as u32
                        && let Some(desc) =
                            reg.deopt_desc_for_leaf(dispatch.id(), deopt_out.deopt_id)
                        && desc.resumable
                        && !desc.frames.is_empty()
                        && let Ok(mut frames) = unsafe {
                            resolve_deopt_frames_with_float_box(
                                &desc,
                                0,
                                deopt_out,
                                *func_value,
                                |f| Ok(Value::make_float(f)),
                            )
                        }
                        && frames.len() == 1
                    {
                        let frame = frames.remove(0);
                        let specpdl_base = self.specpdl.len();
                        let condition_stack_base = self.condition_stack.len();
                        let mut vm = super::super::bytecode::Vm::from_context(self);
                        return Some(vm.run_resumed_frame_latched(
                            bc_data,
                            *func_value,
                            frame.bytecode_pc,
                            &frame.operands,
                            frame.handler_depth as usize,
                            &[],
                            specpdl_base,
                            condition_stack_base,
                            true,
                        ));
                    }
                }
                None
            }
            Some(NmjitLoopExit::Error | NmjitLoopExit::Signal) | None => Some(Err(signal(
                "error",
                vec![Value::string("nmjit: unrecoverable native execution error")],
            ))),
        }
    }

    /// Persistent-runtime fast entry on Main for compiled `nmjit` functions
    /// without `DirectCall` tables (`!dispatch.has_direct_calls()`).
    ///
    /// Reuses `NmjitMainEraCache::main_fast_rt` in place (zero per-call
    /// `OwnerRuntimeV2::new`, `WorldBases::new`, `NmjitPollContext`, closure
    /// captures, `RefCell`, or `MainAnchorPublishGuard` on native-to-native
    /// calls).
    #[cfg(feature = "jit")]
    #[inline]
    fn run_nmjit_fast_on_main(
        &mut self,
        dispatch: crate::emacs_core::jit::parallel::NmjitLoopDispatch,
        bc_data: &super::super::bytecode::ByteCodeFunction,
        args: &mut [Value],
        func_value: &mut Value,
    ) -> Option<EvalResult> {
        use crate::emacs_core::jit::parallel::{
            DeoptReason, NmjitDeoptOut, NmjitLoopExit, resolve_deopt_frames_with_float_box,
        };
        static ALWAYS_POLL_ONE: u64 = 1;

        let pure_mask = dispatch.inlined_pure_subrs();
        if pure_mask != 0 && (!self.pure_subrs_active(pure_mask) || self.depth >= self.max_depth) {
            return None;
        }
        let constants = bc_data.constants().as_slice();
        if args.len() < dispatch.nargs()
            || args.len() > dispatch.max_args()
            || constants.len() < dispatch.min_constants_len()
        {
            return None;
        }
        let Some(era_arc) = self.cached_nmjit_era.as_ref() else {
            return None;
        };
        let era_cache_ptr: *const super::NmjitMainEraCache = std::sync::Arc::as_ptr(era_arc);
        let (rt_ptr, bases_ptr, state_ptr) = unsafe { (*era_cache_ptr).main_fast_rt.parts_ptr() };
        // Only take an `Arc::clone` on the outermost `run_nmjit_fast_on_main`
        // activation (`state.era_cache_ptr.is_null()`): nested calls are
        // already kept alive by the outermost guard (even across recursive
        // edit), eliminating per-call atomic refcount traffic.
        let _outer_era_guard = if unsafe { (*state_ptr).era_cache_ptr.is_null() } {
            Some(std::sync::Arc::clone(era_arc))
        } else {
            None
        };
        let era_cache = unsafe { &*era_cache_ptr };
        unsafe {
            if (*bases_ptr).function_epoch_ptr.is_null() {
                (*bases_ptr).function_epoch_ptr = self.obarray.function_epoch_word_ptr();
            }
        }
        let func_root_slot = self.bc_buf.len();
        self.bc_buf.push(*func_value);

        let entry_specpdl_base = self.specpdl.len();
        let entry_condition_stack_base = self.condition_stack.len();
        let mut bind_stack = super::super::bytecode::vm::BindStack::new();
        let mut deopt_out_buf = std::mem::MaybeUninit::<NmjitDeoptOut>::uninit();
        let deopt_out_ptr = NmjitDeoptOut::init_header(&mut deopt_out_buf);
        let poll_word_ptr = if self.throw_on_input_bound() {
            std::ptr::from_ref(&ALWAYS_POLL_ONE)
        } else {
            neovm_value::quit::ASYNC_ATTENTION.main_poll_word_ptr()
        };
        let itu_has_compiled = self.itu.has_compiled();
        let symbols_with_pos_enabled = self.symbols_with_pos_enabled;
        let init_ic_epoch = self.nmjit_main_ic_epoch(&era_cache.registry);
        let ctx_ptr: *mut Context = std::ptr::from_mut(self);

        let (
            prev_callee_func,
            prev_callee_consts,
            prev_deopt_out,
            prev_bind_stack,
            prev_poll_word,
            prev_world_heap,
            prev_world_ctx,
            prev_last_anchor,
            prev_ic_epoch,
            prev_dc_exec,
            prev_func_root_slot,
            prev_pure_mask,
            prev_era_cache_ptr,
            seq_before,
            polls_before,
        ) = unsafe {
            let rt = &mut *rt_ptr;
            let state = &mut *state_ptr;
            let saved = (
                rt.callee_func,
                rt.callee_constants_ptr,
                rt.deopt_out,
                rt.bind_stack_ptr,
                rt.poll_word_ptr,
                rt.world_heap,
                rt.world_ctx,
                rt.last_native_frame
                    .load(std::sync::atomic::Ordering::Relaxed),
                rt.main_ic_epoch,
                rt.direct_call_executed,
                state.func_root_slot,
                state.pure_mask,
                state.era_cache_ptr,
                state.transition_seq,
                state.poll_hits,
            );
            rt.callee_func = func_value.bits() as u64;
            rt.callee_constants_ptr = constants.as_ptr().cast::<u64>();
            rt.deopt_out = deopt_out_ptr;
            rt.bind_stack_ptr = std::ptr::from_mut(&mut bind_stack).cast::<()>();
            rt.poll_word_ptr = poll_word_ptr;
            rt.itu_has_compiled = u8::from(itu_has_compiled);
            rt.symbols_with_pos_enabled = u8::from(symbols_with_pos_enabled);
            rt.pure_subr_guard_ok = 1;
            rt.direct_calls_ptr = std::ptr::null();
            rt.direct_calls_len = 0;
            rt.direct_call_executed = 0;
            rt.call_site_slot_ptr = std::ptr::null_mut();
            rt.main_ic_epoch = init_ic_epoch;
            rt.last_native_frame.store(
                era_cache
                    .main_anchor_head
                    .load(std::sync::atomic::Ordering::Relaxed),
                std::sync::atomic::Ordering::Relaxed,
            );
            rt.set_world_heap(std::ptr::from_mut(&mut *(*ctx_ptr).tagged_heap));
            rt.set_world_ctx(ctx_ptr);
            state.func_root_slot = func_root_slot;
            state.pure_mask = pure_mask;
            state.era_cache_ptr = std::ptr::from_ref(&*era_cache).cast::<()>();
            saved
        };

        #[cfg(test)]
        TEST_MAIN_NMJIT_ENTERED.fetch_add(1, std::sync::atomic::Ordering::Release);

        let mut out_bits: usize = Value::NIL.bits();
        let status = unsafe {
            dispatch.invoke_leaf_raw(
                &mut *rt_ptr,
                args.as_ptr().cast::<usize>(),
                args.len(),
                &mut out_bits,
            )
        };

        let (any_transition, did_direct_call, any_poll, pending_flow) = unsafe {
            let rt = &mut *rt_ptr;
            let state = &mut *state_ptr;
            let child_dc_exec = rt.direct_call_executed != 0;
            rt.callee_func = prev_callee_func;
            rt.callee_constants_ptr = prev_callee_consts;
            rt.deopt_out = prev_deopt_out;
            rt.bind_stack_ptr = prev_bind_stack;
            rt.poll_word_ptr = prev_poll_word;
            rt.world_heap = prev_world_heap;
            rt.world_ctx = prev_world_ctx;
            rt.main_ic_epoch = prev_ic_epoch;
            rt.direct_call_executed = prev_dc_exec | u64::from(child_dc_exec);
            rt.call_site_slot_ptr = std::ptr::null_mut();
            rt.last_native_frame
                .store(prev_last_anchor, std::sync::atomic::Ordering::Relaxed);
            state.func_root_slot = prev_func_root_slot;
            state.pure_mask = prev_pure_mask;
            state.era_cache_ptr = prev_era_cache_ptr;
            (
                state.transition_seq != seq_before,
                child_dc_exec,
                state.poll_hits != polls_before,
                state.pending_flow.take(),
            )
        };

        if any_transition || status == NmjitLoopExit::Deopt as i32 {
            *func_value = self.bc_buf[func_root_slot];
        }
        self.bc_buf.truncate(func_root_slot);

        if status == NmjitLoopExit::Returned as i32 && pending_flow.is_none() {
            if era_cache.ring_waiter.is_some() {
                era_cache
                    .turn_stats
                    .nmjit_dispatches
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            self.condition_stack.truncate(entry_condition_stack_base);
            let val = unsafe { Value::from_bits(out_bits) };
            return if self.specpdl.len() > entry_specpdl_base {
                Some(self.unbind_to_with_result(entry_specpdl_base, Ok(val)))
            } else {
                Some(Ok(val))
            };
        }

        if (any_poll || status == NmjitLoopExit::ReturnedF64 as i32)
            && era_cache.ring_waiter.is_some()
        {
            era_cache
                .turn_stats
                .nmjit_dispatches
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        if let Some(flow) = pending_flow {
            if status == NmjitLoopExit::Deopt as i32
                && self.condition_stack.len() > entry_condition_stack_base
            {
                let deopt_out =
                    unsafe { NmjitDeoptOut::assume_init_after_deopt(&mut deopt_out_buf) };
                let bc_data = func_value.get_bytecode_data().unwrap_or(bc_data);
                if dispatch.supports_mid_body_deopt()
                    && deopt_out.deopt_id != 0
                    && deopt_out.reason != DeoptReason::Fallback as u32
                    && let Some(desc) = era_cache
                        .registry
                        .deopt_desc_for_leaf(dispatch.id(), deopt_out.deopt_id)
                    && desc.resumable
                    && !desc.frames.is_empty()
                    && let Ok(mut frames) = unsafe {
                        resolve_deopt_frames_with_float_box(&desc, 0, deopt_out, *func_value, |f| {
                            Ok(Value::make_float(f))
                        })
                    }
                    && frames.len() == 1
                    && frames[0].handler_depth > 0
                {
                    let frame = frames.remove(0);
                    let mut vm = super::super::bytecode::Vm::from_context(self);
                    return Some(vm.resume_nonlocal_from_native_deopt(
                        bc_data,
                        *func_value,
                        &frame.operands,
                        frame.handler_depth as usize,
                        bind_stack.as_slice(),
                        entry_specpdl_base,
                        entry_condition_stack_base,
                        flow,
                    ));
                }
            }
            self.condition_stack.truncate(entry_condition_stack_base);
            return if self.specpdl.len() > entry_specpdl_base {
                Some(self.unbind_to_with_result(entry_specpdl_base, Err(flow)))
            } else {
                Some(Err(flow))
            };
        }
        match NmjitLoopExit::checked(status) {
            Some(NmjitLoopExit::ReturnedF64) => {
                self.condition_stack.truncate(entry_condition_stack_base);
                let val = Value::make_float(f64::from_bits(out_bits as u64));
                if self.specpdl.len() > entry_specpdl_base {
                    Some(self.unbind_to_with_result(entry_specpdl_base, Ok(val)))
                } else {
                    Some(Ok(val))
                }
            }
            Some(NmjitLoopExit::Deopt) => {
                let deopt_out =
                    unsafe { NmjitDeoptOut::assume_init_after_deopt(&mut deopt_out_buf) };
                let bc_data = func_value.get_bytecode_data().unwrap_or(bc_data);
                if deopt_out.reason != DeoptReason::InterruptOrClosing as u32
                    && deopt_out.reason != DeoptReason::Fallback as u32
                    && deopt_out.reason != DeoptReason::NonLocalControl as u32
                {
                    let _ = era_cache
                        .registry
                        .record_deopt_and_maybe_retire(dispatch.id(), bc_data);
                }
                if dispatch.supports_mid_body_deopt()
                    && deopt_out.deopt_id != 0
                    && deopt_out.reason != DeoptReason::Fallback as u32
                    && let Some(desc) = era_cache
                        .registry
                        .deopt_desc_for_leaf(dispatch.id(), deopt_out.deopt_id)
                    && desc.resumable
                    && !desc.frames.is_empty()
                    && let Ok(mut frames) = unsafe {
                        resolve_deopt_frames_with_float_box(&desc, 0, deopt_out, *func_value, |f| {
                            Ok(Value::make_float(f))
                        })
                    }
                    && frames.len() == 1
                {
                    let frame = frames.remove(0);
                    let mut vm = super::super::bytecode::Vm::from_context(self);
                    return Some(vm.run_resumed_frame_latched(
                        bc_data,
                        *func_value,
                        frame.bytecode_pc,
                        &frame.operands,
                        frame.handler_depth as usize,
                        bind_stack.as_slice(),
                        entry_specpdl_base,
                        entry_condition_stack_base,
                        true,
                    ));
                }
                self.condition_stack.truncate(entry_condition_stack_base);
                if any_transition || did_direct_call {
                    let err = signal(
                        "error",
                        vec![Value::string(
                            "nmjit: mid-body deopt resume unavailable after call",
                        )],
                    );
                    return if self.specpdl.len() > entry_specpdl_base {
                        Some(self.unbind_to_with_result(entry_specpdl_base, Err(err)))
                    } else {
                        Some(Err(err))
                    };
                }
                None
            }
            Some(NmjitLoopExit::Returned) => unreachable!(),
            Some(NmjitLoopExit::Error | NmjitLoopExit::Signal) | None => {
                self.condition_stack.truncate(entry_condition_stack_base);
                let err = signal(
                    "error",
                    vec![Value::string("nmjit: unrecoverable native execution error")],
                );
                if self.specpdl.len() > entry_specpdl_base {
                    Some(self.unbind_to_with_result(entry_specpdl_base, Err(err)))
                } else {
                    Some(Err(err))
                }
            }
        }
    }

    /// Direct static Main-thread safepoint poll handler for persistent
    /// `MainNmjitRuntimeBox` frames (zero closure / `NmjitPollContext`).
    ///
    /// # Safety
    /// Invoked synchronously from `nmjit_poll_slow_rust` on Main while
    /// `rt_ref.world_ctx` points to the exclusively borrowed `Context` and
    /// `rt_ref.poll_ctx` points to `MainNmjitFastState`.
    #[cfg(feature = "jit")]
    pub(crate) unsafe fn nmjit_main_fast_on_poll(
        rt_ref: &mut crate::emacs_core::jit::parallel::OwnerRuntimeV2,
        _ret_pc: usize,
    ) -> crate::emacs_core::jit::parallel::NmjitPollStatus {
        use super::parallel_entry::driver_core::RingWaiter;
        use crate::emacs_core::jit::parallel::{MainNmjitFastState, NmjitPollStatus};
        static ALWAYS_POLL_ONE: u64 = 1;

        struct AnchorPub<'a> {
            head: &'a std::sync::atomic::AtomicUsize,
            prev: usize,
        }
        impl Drop for AnchorPub<'_> {
            #[inline(always)]
            fn drop(&mut self) {
                self.head
                    .store(self.prev, std::sync::atomic::Ordering::Release);
            }
        }

        let state = unsafe { &mut *rt_ref.poll_ctx.cast::<MainNmjitFastState>() };
        state.transition_seq = state.transition_seq.saturating_add(1);
        state.poll_hits = state.poll_hits.saturating_add(1);
        let era_cache = unsafe { &*state.era_cache_ptr.cast::<super::NmjitMainEraCache>() };
        era_cache
            .turn_stats
            .nmjit_poll_hits
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);

        let ctx_ptr = rt_ref.world_ctx;
        let ctx = unsafe { &mut *ctx_ptr };
        let saved_gc = ctx.tagged_heap.gc_collections();
        rt_ref.clear_world_heap();
        let prev_anchor = era_cache
            .main_anchor_head
            .load(std::sync::atomic::Ordering::Relaxed);
        era_cache.main_anchor_head.store(
            rt_ref
                .last_native_frame
                .load(std::sync::atomic::Ordering::Relaxed),
            std::sync::atomic::Ordering::Release,
        );
        let _anchor_pub = AnchorPub {
            head: &era_cache.main_anchor_head,
            prev: prev_anchor,
        };

        let mut status = NmjitPollStatus::Continue;
        if let Err(flow) = ctx.maybe_quit() {
            state.pending_flow = Some(flow);
            status = NmjitPollStatus::Deopt;
        } else if !ctx.maybe_quit_hot_ok()
            && let Err(flow) = ctx.maybe_quit()
        {
            state.pending_flow = Some(flow);
            status = NmjitPollStatus::Deopt;
        } else if let Some(w) = era_cache.ring_waiter.as_deref() {
            let bits = w.load_bits();
            if bits & RingWaiter::CLOSING_BIT != 0 {
                status = NmjitPollStatus::Deopt;
            } else if bits & RingWaiter::RING_WAITER_BIT != 0
                && let Err(flow) = ctx.green_yield()
            {
                state.pending_flow = Some(flow);
                status = NmjitPollStatus::Deopt;
            }
        }
        if matches!(status, NmjitPollStatus::Continue)
            && state.pure_mask != 0
            && (!ctx.pure_subrs_active(state.pure_mask) || ctx.depth >= ctx.max_depth)
        {
            status = NmjitPollStatus::Deopt;
        }

        if ctx.tagged_heap.gc_collections() != saved_gc
            && let Some(cur_bc) = ctx.bc_buf[state.func_root_slot].get_bytecode_data()
        {
            rt_ref.callee_constants_ptr = cur_bc.constants().as_ptr().cast::<u64>();
        }
        rt_ref.poll_word_ptr = if ctx.throw_on_input_bound() || !ctx.maybe_quit_hot_ok() {
            std::ptr::from_ref(&ALWAYS_POLL_ONE)
        } else {
            neovm_value::quit::ASYNC_ATTENTION.main_poll_word_ptr()
        };
        rt_ref.set_itu_has_compiled(ctx.itu.has_compiled());
        rt_ref.set_symbols_with_pos_enabled(ctx.symbols_with_pos_enabled);
        rt_ref.set_pure_subr_guard_ok(
            state.pure_mask == 0
                || (ctx.pure_subrs_active(state.pure_mask) && ctx.depth < ctx.max_depth),
        );
        rt_ref.main_ic_epoch = ctx.nmjit_main_ic_epoch(&era_cache.registry);
        unsafe {
            rt_ref.set_world_heap(std::ptr::from_mut(&mut *(*ctx_ptr).tagged_heap));
            rt_ref.set_world_ctx(ctx_ptr);
        }
        status
    }

    /// Screen a live `#<subr>` value for direct fixed-arity (`SubrFn::A0..A5`)
    /// `nmjit` IC dispatch without consulting legacy `jit::compile`.
    #[cfg(feature = "jit")]
    #[inline]
    fn screen_fixed_builtin_for_nmjit(target: Value, nargs: usize) -> Option<(usize, u16)> {
        use super::subr_abi::{SubrFn, SubrObj};
        let ptr = target.as_veclike_ptr()?;
        // SAFETY: `target` is a live tagged veclike; `type_tag` checked before casting.
        let subr = unsafe {
            if (*ptr).type_tag != VecLikeType::Subr {
                return None;
            }
            &*(ptr as *const SubrObj)
        };
        if subr.metadata().dispatch_kind() != SubrDispatchKind::Builtin
            || nargs < usize::from(subr.metadata().min_args())
            || subr
                .metadata()
                .max_args()
                .is_some_and(|max| nargs > usize::from(max))
        {
            return None;
        }
        let (fn_ptr, slots) = match subr.function()? {
            SubrFn::A0(f) => (f as usize, 0u16),
            SubrFn::A1(f) => (f as usize, 1u16),
            SubrFn::A2(f) => (f as usize, 2u16),
            SubrFn::A3(f) => (f as usize, 3u16),
            SubrFn::A4(f) => (f as usize, 4u16),
            SubrFn::A5(f) => (f as usize, 5u16),
            _ => return None,
        };
        if nargs > usize::from(slots) {
            return None;
        }
        Some((fn_ptr, slots))
    }

    /// Screen a direct `Op::CallBuiltinSym` / `Op::CallBuiltin` canonical symbol
    /// for fixed-arity (`SubrFn::A0..A5`) `nmjit` IC dispatch.
    #[cfg(feature = "jit")]
    #[inline]
    fn screen_direct_builtin_for_nmjit(id: SymId, nargs: usize) -> Option<(usize, u16)> {
        use super::subr_abi::SubrFn;
        if super::super::bytecode::Vm::vm_special_builtin_ids().contains(&id) {
            return None;
        }
        let entry = lookup_global_subr_entry(id)?;
        if entry.dispatch_kind != SubrDispatchKind::Builtin
            || nargs < usize::from(entry.min_args)
            || entry.max_args.is_some_and(|max| nargs > usize::from(max))
        {
            return None;
        }
        let (fn_ptr, slots) = match entry.function? {
            SubrFn::A0(f) => (f as usize, 0u16),
            SubrFn::A1(f) => (f as usize, 1u16),
            SubrFn::A2(f) => (f as usize, 2u16),
            SubrFn::A3(f) => (f as usize, 3u16),
            SubrFn::A4(f) => (f as usize, 4u16),
            SubrFn::A5(f) => (f as usize, 5u16),
            _ => return None,
        };
        if nargs > usize::from(slots) {
            return None;
        }
        Some((fn_ptr, slots))
    }

    /// Invoke a screened fixed-arity (`SubrFn::A0..A5`) builtin directly from a
    /// native argument buffer, filling omitted optionals with `Value::NIL`.
    ///
    /// # Safety
    /// `(fn_ptr, slots)` must have been produced by
    /// `screen_fixed_builtin_for_nmjit` or `screen_direct_builtin_for_nmjit`
    /// under the current `function_epoch`, and `args_ptr[..nargs]` must hold
    /// readable live tagged words.
    #[cfg(feature = "jit")]
    #[inline(always)]
    unsafe fn invoke_screened_fixed_builtin_for_nmjit(
        ctx: &mut Context,
        fn_ptr: usize,
        slots: u16,
        args_ptr: *const i64,
        nargs: usize,
    ) -> EvalResult {
        #[repr(C)]
        union ScreenedFn {
            addr: usize,
            a0: fn(&mut Context) -> EvalResult,
            a1: fn(&mut Context, Value) -> EvalResult,
            a2: fn(&mut Context, Value, Value) -> EvalResult,
            a3: fn(&mut Context, Value, Value, Value) -> EvalResult,
            a4: fn(&mut Context, Value, Value, Value, Value) -> EvalResult,
            a5: fn(&mut Context, Value, Value, Value, Value, Value) -> EvalResult,
        }
        let arg = |i: usize| -> Value {
            if i < nargs {
                unsafe { Value::from_bits(*args_ptr.add(i) as usize) }
            } else {
                Value::NIL
            }
        };
        let fns = ScreenedFn { addr: fn_ptr };
        unsafe {
            match slots {
                0 => (fns.a0)(ctx),
                1 => (fns.a1)(ctx, arg(0)),
                2 => (fns.a2)(ctx, arg(0), arg(1)),
                3 => (fns.a3)(ctx, arg(0), arg(1), arg(2)),
                4 => (fns.a4)(ctx, arg(0), arg(1), arg(2), arg(3)),
                5 => (fns.a5)(ctx, arg(0), arg(1), arg(2), arg(3), arg(4)),
                _ => unreachable!("screened fixed builtins only cover A0..A5"),
            }
        }
    }

    /// Direct static Main-thread general-call handler for persistent
    /// `MainNmjitRuntimeBox` frames (zero closure / `NmjitPollContext`, and
    /// zero `OwnerRuntimeV2::new` / `Arc::clone` / `MainAnchorPublishGuard` on
    /// native-to-native calls).
    ///
    /// # Safety
    /// Invoked synchronously from `nmjit_call_general_rust` on Main while
    /// `rt_ref.world_ctx` points to the exclusively borrowed `Context` and
    /// `rt_ref.poll_ctx` points to `MainNmjitFastState`.
    #[cfg(feature = "jit")]
    pub(crate) unsafe fn nmjit_main_fast_on_call(
        rt_ref: &mut crate::emacs_core::jit::parallel::OwnerRuntimeV2,
        _ret_pc: usize,
        callee: Value,
        call_args_slice: &[Value],
        out_result: &mut Value,
    ) -> crate::emacs_core::jit::parallel::NmjitCallStatus {
        use crate::emacs_core::jit::parallel::{
            DeoptReason, MainNmjitFastState, NmjitCallStatus, NmjitDeoptOut, NmjitLoopExit,
            resolve_deopt_frames_with_float_box,
        };
        static ALWAYS_POLL_ONE: u64 = 1;

        struct AnchorPub<'a> {
            head: &'a std::sync::atomic::AtomicUsize,
            prev: usize,
        }
        impl Drop for AnchorPub<'_> {
            #[inline(always)]
            fn drop(&mut self) {
                self.head
                    .store(self.prev, std::sync::atomic::Ordering::Release);
            }
        }

        let fallback_slot = std::mem::replace(&mut rt_ref.direct_fallback_slot, 0);
        let call_kind = std::mem::replace(&mut rt_ref.call_is_direct_builtin, 0);
        let is_direct_builtin =
            call_kind == crate::emacs_core::jit::parallel::CALL_KIND_DIRECT_BUILTIN;
        let is_apply_call = call_kind == crate::emacs_core::jit::parallel::CALL_KIND_APPLY;
        let is_unbind_call = call_kind == crate::emacs_core::jit::parallel::CALL_KIND_UNBIND;
        let is_varbind_call = call_kind == crate::emacs_core::jit::parallel::CALL_KIND_VARBIND;
        let is_varset_call = call_kind == crate::emacs_core::jit::parallel::CALL_KIND_VARSET;
        let ic_slot_ptr = std::mem::replace(&mut rt_ref.call_site_slot_ptr, std::ptr::null_mut());
        let state_ptr = rt_ref.poll_ctx.cast::<MainNmjitFastState>();
        let state = unsafe { &mut *state_ptr };
        state.transition_seq = state.transition_seq.saturating_add(1);
        let era_cache = unsafe { &*state.era_cache_ptr.cast::<super::NmjitMainEraCache>() };
        if era_cache.ring_waiter.is_some() {
            era_cache
                .turn_stats
                .nmjit_call_transitions
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }

        #[cfg(test)]
        {
            let rem = TEST_NMJIT_FORCE_CALL_ERROR_AFTER.load(std::sync::atomic::Ordering::Acquire);
            if rem > 0 {
                if rem == 1 {
                    TEST_NMJIT_FORCE_CALL_ERROR_AFTER
                        .store(0, std::sync::atomic::Ordering::Release);
                    return NmjitCallStatus::Error;
                }
                let _ = TEST_NMJIT_FORCE_CALL_ERROR_AFTER.compare_exchange(
                    rem,
                    rem - 1,
                    std::sync::atomic::Ordering::AcqRel,
                    std::sync::atomic::Ordering::Relaxed,
                );
            }
        }

        let ctx_ptr = rt_ref.world_ctx;
        let ctx = unsafe { &mut *ctx_ptr };
        let nargs = call_args_slice.len();
        let registry_ref = &*era_cache.registry;

        // Fast Sub-cases 1 & 2: compiled `nmjit` callee (`ByteCode` directly or
        // via symbol function cell) without `DirectCall` tables — reuses
        // `rt_ref` directly with zero `OwnerRuntimeV2::new`, zero `Arc::clone`,
        // zero `LispArgVec`, and zero `MainAnchorPublishGuard`.
        #[cfg(test)]
        let force_gc_pending =
            TEST_NMJIT_FORCE_GC_BEFORE_CALL.load(std::sync::atomic::Ordering::Relaxed) != 0;
        #[cfg(not(test))]
        let force_gc_pending = false;

        // Fast IC hit path (`IC_KIND_DIRECT_BUILTIN_FIXED` / `IC_KIND_SUBR_FIXED` /
        // `IC_KIND_NONLEAF_BC` / `IC_KIND_LEAF` / `IC_KIND_SUBR`) skipping
        // `Obarray::symbol_function_id`, `NmjitLoopSlot::probe`, `bc_buf` staging,
        // `LOCK XCHG` anchor swaps, and redundant post-call `rt_ref` rebuilds.
        let cur_ic_epoch = rt_ref.main_ic_epoch;
        let mut ic_subr_hit: Option<Value> = None;
        if fallback_slot == 0 && !force_gc_pending && !ic_slot_ptr.is_null() && cur_ic_epoch != 0 {
            let cur_fn_epoch = ctx.obarray.canonical_function_epoch();
            let slot = unsafe { &*ic_slot_ptr };
            if call_kind == crate::emacs_core::jit::parallel::CALL_KIND_DIRECT_BUILTIN
                && slot.ic_epoch == cur_ic_epoch
                && slot.fn_epoch == cur_fn_epoch
                && slot.kind == crate::emacs_core::jit::parallel::IC_KIND_DIRECT_BUILTIN_FIXED
            {
                let saved_gc = ctx.tagged_heap.gc_collections();
                let seq_after = state.transition_seq;
                rt_ref.clear_world_heap();
                let prev_anchor = era_cache
                    .main_anchor_head
                    .load(std::sync::atomic::Ordering::Relaxed);
                era_cache.main_anchor_head.store(
                    rt_ref
                        .last_native_frame
                        .load(std::sync::atomic::Ordering::Relaxed),
                    std::sync::atomic::Ordering::Release,
                );
                let _anchor_pub = AnchorPub {
                    head: &era_cache.main_anchor_head,
                    prev: prev_anchor,
                };
                // Only root args on `bc_buf` when an arg is a heap object or symbol;
                // immediate-only calls (`goto-char`, `forward-line`, `delete-region`,
                // `char-after`, etc.) skip `bc_buf` staging completely.
                let needs_arg_root = nargs > 0
                    && call_args_slice
                        .iter()
                        .any(|v| v.is_heap_object() || v.as_bare_symbol_id().is_some());
                let saved_bc_len = if needs_arg_root {
                    let base = ctx.bc_buf.len();
                    ctx.bc_buf.extend_from_slice(call_args_slice);
                    base
                } else {
                    usize::MAX
                };
                let raw_res = unsafe {
                    Self::invoke_screened_fixed_builtin_for_nmjit(
                        ctx,
                        slot.entry,
                        slot.max_stack,
                        call_args_slice.as_ptr().cast::<i64>(),
                        nargs,
                    )
                };
                if saved_bc_len != usize::MAX {
                    ctx.bc_buf.truncate(saved_bc_len);
                }
                if let Ok(val) = raw_res
                    && ctx.maybe_quit_hot_ok()
                {
                    drop(_anchor_pub);
                    unsafe {
                        rt_ref.set_world_heap(std::ptr::from_mut(&mut *(*ctx_ptr).tagged_heap));
                        rt_ref.set_world_ctx(ctx_ptr);
                    }
                    if ctx.tagged_heap.gc_collections() == saved_gc
                        && ctx.obarray.canonical_function_epoch() == cur_fn_epoch
                        && unsafe { (*state_ptr).transition_seq } == seq_after
                        && !ctx.throw_on_input_bound()
                        && !ctx.obarray.debug_on_next_call_armed_fast()
                        && !ctx.compiler_function_overrides_active()
                        && ctx.itu.has_compiled() == (rt_ref.itu_has_compiled != 0)
                        && ctx.symbols_with_pos_enabled == (rt_ref.symbols_with_pos_enabled != 0)
                    {
                        *out_result = val;
                        return NmjitCallStatus::Ok;
                    }
                    let state = unsafe { &mut *state_ptr };
                    if ctx.tagged_heap.gc_collections() != saved_gc
                        && let Some(cur_bc) = ctx.bc_buf[state.func_root_slot].get_bytecode_data()
                    {
                        rt_ref.callee_constants_ptr = cur_bc.constants().as_ptr().cast::<u64>();
                    }
                    rt_ref.poll_word_ptr = if ctx.throw_on_input_bound() || !ctx.maybe_quit_hot_ok()
                    {
                        std::ptr::from_ref(&ALWAYS_POLL_ONE)
                    } else {
                        neovm_value::quit::ASYNC_ATTENTION.main_poll_word_ptr()
                    };
                    rt_ref.set_itu_has_compiled(ctx.itu.has_compiled());
                    rt_ref.set_symbols_with_pos_enabled(ctx.symbols_with_pos_enabled);
                    rt_ref.set_pure_subr_guard_ok(
                        state.pure_mask == 0
                            || (ctx.pure_subrs_active(state.pure_mask)
                                && ctx.depth < ctx.max_depth),
                    );
                    rt_ref.main_ic_epoch = ctx.nmjit_main_ic_epoch(registry_ref);
                    *out_result = val;
                    return NmjitCallStatus::Ok;
                }
                let final_res = match raw_res {
                    Ok(val) => match ctx.maybe_quit() {
                        Ok(()) => Ok(val),
                        Err(flow) => Err(flow),
                    },
                    Err(flow) => {
                        let flow = ctx.validate_throw(flow);
                        ctx.dispatch_signal_flow_cold(flow)
                    }
                };
                drop(_anchor_pub);
                let state = unsafe { &mut *state_ptr };
                if ctx.tagged_heap.gc_collections() != saved_gc
                    && let Some(cur_bc) = ctx.bc_buf[state.func_root_slot].get_bytecode_data()
                {
                    rt_ref.callee_constants_ptr = cur_bc.constants().as_ptr().cast::<u64>();
                }
                rt_ref.poll_word_ptr = if ctx.throw_on_input_bound() || !ctx.maybe_quit_hot_ok() {
                    std::ptr::from_ref(&ALWAYS_POLL_ONE)
                } else {
                    neovm_value::quit::ASYNC_ATTENTION.main_poll_word_ptr()
                };
                rt_ref.set_itu_has_compiled(ctx.itu.has_compiled());
                rt_ref.set_symbols_with_pos_enabled(ctx.symbols_with_pos_enabled);
                rt_ref.set_pure_subr_guard_ok(
                    state.pure_mask == 0
                        || (ctx.pure_subrs_active(state.pure_mask) && ctx.depth < ctx.max_depth),
                );
                rt_ref.main_ic_epoch = ctx.nmjit_main_ic_epoch(registry_ref);
                unsafe {
                    rt_ref.set_world_heap(std::ptr::from_mut(&mut *(*ctx_ptr).tagged_heap));
                    rt_ref.set_world_ctx(ctx_ptr);
                }
                return match final_res {
                    Ok(val) => {
                        *out_result = val;
                        NmjitCallStatus::Ok
                    }
                    Err(flow) => {
                        state.pending_flow = Some(flow);
                        NmjitCallStatus::Signal
                    }
                };
            }
            if call_kind == crate::emacs_core::jit::parallel::CALL_KIND_NORMAL
                && slot.ic_epoch == cur_ic_epoch
                && slot.fn_epoch == cur_fn_epoch
                && ((slot.flags & crate::emacs_core::jit::parallel::IC_FLAG_DYNAMIC_CALLEE) == 0
                    || slot.callee_bits == callee.bits() as u64)
            {
                if slot.kind == crate::emacs_core::jit::parallel::IC_KIND_SUBR_FIXED
                    && ctx.maybe_quit_hot_ok()
                {
                    let saved_gc = ctx.tagged_heap.gc_collections();
                    let seq_after = state.transition_seq;
                    rt_ref.clear_world_heap();
                    let prev_anchor = era_cache
                        .main_anchor_head
                        .load(std::sync::atomic::Ordering::Relaxed);
                    era_cache.main_anchor_head.store(
                        rt_ref
                            .last_native_frame
                            .load(std::sync::atomic::Ordering::Relaxed),
                        std::sync::atomic::Ordering::Release,
                    );
                    let _anchor_pub = AnchorPub {
                        head: &era_cache.main_anchor_head,
                        prev: prev_anchor,
                    };
                    let bt_count = ctx.specpdl.len();
                    unsafe {
                        ctx.push_backtrace_frame_from_native_args(
                            callee,
                            call_args_slice.as_ptr().cast::<i64>(),
                            nargs,
                        );
                    }
                    ctx.depth += 1;
                    let raw_res = if ctx.depth > ctx.max_depth {
                        if let Err(flow) =
                            super::super::bytecode::Vm::from_context(ctx).bytecode_depth_exceeded()
                        {
                            let flow = ctx
                                .pop_bytecode_backtrace_frame_with_result(bt_count, Err(flow))
                                .expect_err("rejected callee has no cleanup");
                            let err = ctx.finish_lisp_depth_overflow(flow);
                            ctx.depth -= 1;
                            drop(_anchor_pub);
                            let state = unsafe { &mut *state_ptr };
                            rt_ref.main_ic_epoch = ctx.nmjit_main_ic_epoch(registry_ref);
                            unsafe {
                                rt_ref.set_world_heap(std::ptr::from_mut(
                                    &mut *(*ctx_ptr).tagged_heap,
                                ));
                                rt_ref.set_world_ctx(ctx_ptr);
                            }
                            state.pending_flow = Some(err);
                            return NmjitCallStatus::Signal;
                        }
                        unsafe {
                            Self::invoke_screened_fixed_builtin_for_nmjit(
                                ctx,
                                slot.entry,
                                slot.max_stack,
                                call_args_slice.as_ptr().cast::<i64>(),
                                nargs,
                            )
                        }
                    } else {
                        unsafe {
                            Self::invoke_screened_fixed_builtin_for_nmjit(
                                ctx,
                                slot.entry,
                                slot.max_stack,
                                call_args_slice.as_ptr().cast::<i64>(),
                                nargs,
                            )
                        }
                    };
                    ctx.depth -= 1;
                    if let Ok(val) = raw_res
                        && ctx.pop_native_backtrace_frame(bt_count)
                    {
                        drop(_anchor_pub);
                        unsafe {
                            rt_ref.set_world_heap(std::ptr::from_mut(&mut *(*ctx_ptr).tagged_heap));
                            rt_ref.set_world_ctx(ctx_ptr);
                        }
                        if ctx.tagged_heap.gc_collections() == saved_gc
                            && ctx.obarray.canonical_function_epoch() == cur_fn_epoch
                            && unsafe { (*state_ptr).transition_seq } == seq_after
                            && ctx.maybe_quit_hot_ok()
                            && !ctx.throw_on_input_bound()
                            && !ctx.obarray.debug_on_next_call_armed_fast()
                            && !ctx.compiler_function_overrides_active()
                            && ctx.itu.has_compiled() == (rt_ref.itu_has_compiled != 0)
                            && ctx.symbols_with_pos_enabled
                                == (rt_ref.symbols_with_pos_enabled != 0)
                        {
                            *out_result = val;
                            return NmjitCallStatus::Ok;
                        }
                        let state = unsafe { &mut *state_ptr };
                        if ctx.tagged_heap.gc_collections() != saved_gc
                            && let Some(cur_bc) =
                                ctx.bc_buf[state.func_root_slot].get_bytecode_data()
                        {
                            rt_ref.callee_constants_ptr = cur_bc.constants().as_ptr().cast::<u64>();
                        }
                        rt_ref.poll_word_ptr =
                            if ctx.throw_on_input_bound() || !ctx.maybe_quit_hot_ok() {
                                std::ptr::from_ref(&ALWAYS_POLL_ONE)
                            } else {
                                neovm_value::quit::ASYNC_ATTENTION.main_poll_word_ptr()
                            };
                        rt_ref.set_itu_has_compiled(ctx.itu.has_compiled());
                        rt_ref.set_symbols_with_pos_enabled(ctx.symbols_with_pos_enabled);
                        rt_ref.set_pure_subr_guard_ok(
                            state.pure_mask == 0
                                || (ctx.pure_subrs_active(state.pure_mask)
                                    && ctx.depth < ctx.max_depth),
                        );
                        rt_ref.main_ic_epoch = ctx.nmjit_main_ic_epoch(registry_ref);
                        *out_result = val;
                        return NmjitCallStatus::Ok;
                    }
                    let res = ctx.dispatch_signal_result_if_needed(raw_res);
                    let final_res = ctx.pop_bytecode_backtrace_frame_with_result(bt_count, res);
                    drop(_anchor_pub);
                    let state = unsafe { &mut *state_ptr };
                    if ctx.tagged_heap.gc_collections() != saved_gc
                        && let Some(cur_bc) = ctx.bc_buf[state.func_root_slot].get_bytecode_data()
                    {
                        rt_ref.callee_constants_ptr = cur_bc.constants().as_ptr().cast::<u64>();
                    }
                    rt_ref.poll_word_ptr = if ctx.throw_on_input_bound() || !ctx.maybe_quit_hot_ok()
                    {
                        std::ptr::from_ref(&ALWAYS_POLL_ONE)
                    } else {
                        neovm_value::quit::ASYNC_ATTENTION.main_poll_word_ptr()
                    };
                    rt_ref.set_itu_has_compiled(ctx.itu.has_compiled());
                    rt_ref.set_symbols_with_pos_enabled(ctx.symbols_with_pos_enabled);
                    rt_ref.set_pure_subr_guard_ok(
                        state.pure_mask == 0
                            || (ctx.pure_subrs_active(state.pure_mask)
                                && ctx.depth < ctx.max_depth),
                    );
                    rt_ref.main_ic_epoch = ctx.nmjit_main_ic_epoch(registry_ref);
                    unsafe {
                        rt_ref.set_world_heap(std::ptr::from_mut(&mut *(*ctx_ptr).tagged_heap));
                        rt_ref.set_world_ctx(ctx_ptr);
                    }
                    return match final_res {
                        Ok(val) => {
                            *out_result = val;
                            NmjitCallStatus::Ok
                        }
                        Err(flow) => {
                            state.pending_flow = Some(flow);
                            NmjitCallStatus::Signal
                        }
                    };
                } else if slot.kind == crate::emacs_core::jit::parallel::IC_KIND_NONLEAF_BC
                    && let Some(saved_bc_stack) = super::super::bytecode::vm::charge_bytecode_frame(
                        ctx,
                        usize::from(slot.max_stack),
                    )
                {
                    let callee_val = unsafe { Value::from_bits(slot.callee_bits as usize) };
                    let saved_gc = ctx.tagged_heap.gc_collections();
                    let call_roots_base = ctx.bc_buf.len();
                    ctx.bc_buf.push(callee_val);
                    ctx.bc_buf.extend_from_slice(call_args_slice);
                    let bt =
                        ctx.push_backtrace_frame_from_bc_stack(callee, call_roots_base + 1, nargs);
                    ctx.depth += 1;
                    let entry_specpdl_base = ctx.specpdl.len();
                    let entry_condition_stack_base = ctx.condition_stack.len();
                    let mut child_bind_stack = super::super::bytecode::vm::BindStack::new();
                    let mut child_deopt_buf = std::mem::MaybeUninit::<NmjitDeoptOut>::uninit();
                    let child_deopt_ptr = NmjitDeoptOut::init_header(&mut child_deopt_buf);
                    let child_ic_epoch = if ctx.depth.saturating_add(4) > ctx.max_depth
                        || super::super::bytecode::vm::charge_frame_position(
                            ctx.bytecode_stack_position,
                            256,
                        )
                        .is_none()
                    {
                        0
                    } else {
                        cur_ic_epoch
                    };

                    let (
                        saved_callee,
                        saved_consts,
                        saved_deopt_out,
                        saved_bind_stack,
                        saved_dc_exec,
                        saved_func_slot,
                        saved_pure_mask,
                        child_seq_before,
                    ) = unsafe {
                        let st = &mut *state_ptr;
                        let saved = (
                            rt_ref.callee_func,
                            rt_ref.callee_constants_ptr,
                            rt_ref.deopt_out,
                            rt_ref.bind_stack_ptr,
                            rt_ref.direct_call_executed,
                            st.func_root_slot,
                            st.pure_mask,
                            st.transition_seq,
                        );
                        rt_ref.callee_func = slot.callee_bits;
                        rt_ref.callee_constants_ptr = slot.consts_ptr;
                        rt_ref.deopt_out = child_deopt_ptr;
                        rt_ref.bind_stack_ptr =
                            std::ptr::from_mut(&mut child_bind_stack).cast::<()>();
                        rt_ref.pure_subr_guard_ok = 1;
                        rt_ref.direct_call_executed = 0;
                        rt_ref.main_ic_epoch = child_ic_epoch;
                        st.func_root_slot = call_roots_base;
                        st.pure_mask = slot.pure_mask;
                        saved
                    };

                    let mut child_out_bits: usize = Value::NIL.bits();
                    let child_status = unsafe {
                        slot.invoke_entry_raw(
                            rt_ref,
                            call_args_slice.as_ptr().cast::<usize>(),
                            nargs,
                            &mut child_out_bits,
                        )
                    };

                    let (child_did_transition, child_did_dc_exec, child_pending_flow) = unsafe {
                        let st = &mut *state_ptr;
                        let dc = rt_ref.direct_call_executed != 0;
                        rt_ref.callee_func = saved_callee;
                        rt_ref.callee_constants_ptr = saved_consts;
                        rt_ref.deopt_out = saved_deopt_out;
                        rt_ref.bind_stack_ptr = saved_bind_stack;
                        rt_ref.direct_call_executed = saved_dc_exec | u64::from(dc);
                        st.func_root_slot = saved_func_slot;
                        st.pure_mask = saved_pure_mask;
                        (
                            st.transition_seq != child_seq_before,
                            dc,
                            st.pending_flow.take(),
                        )
                    };

                    ctx.bytecode_stack_position = saved_bc_stack;
                    ctx.depth -= 1;

                    if child_status == NmjitLoopExit::Returned as i32
                        && child_pending_flow.is_none()
                        && ctx.specpdl.len() == bt.base() + 1
                        && ctx.condition_stack.len() == entry_condition_stack_base
                        && !ctx.backtrace_frame_wants_debug_on_exit(bt.base())
                    {
                        if era_cache.ring_waiter.is_some() {
                            era_cache
                                .turn_stats
                                .nmjit_dispatches
                                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        }
                        ctx.pop_fast_bytecode_backtrace_frame_unchecked(bt);
                        ctx.bc_buf.truncate(call_roots_base);
                        if child_did_transition {
                            if ctx.tagged_heap.gc_collections() != saved_gc
                                && let Some(cur_bc) =
                                    ctx.bc_buf[saved_func_slot].get_bytecode_data()
                            {
                                rt_ref.callee_constants_ptr =
                                    cur_bc.constants().as_ptr().cast::<u64>();
                            }
                            if saved_pure_mask != 0 {
                                rt_ref.set_pure_subr_guard_ok(
                                    ctx.pure_subrs_active(saved_pure_mask)
                                        && ctx.depth < ctx.max_depth,
                                );
                            }
                            rt_ref.main_ic_epoch = ctx.nmjit_main_ic_epoch(registry_ref);
                        } else {
                            rt_ref.main_ic_epoch = cur_ic_epoch;
                        }
                        *out_result = unsafe { Value::from_bits(child_out_bits) };
                        return NmjitCallStatus::Ok;
                    }

                    // Cold child exit (ReturnedF64, specpdl unwind, Flow, Deopt, debug-on-exit).
                    let slot_leaf_id = slot.leaf_id;
                    let slot_mid_body = slot.supports_mid_body_deopt != 0;
                    rt_ref.clear_world_heap();
                    let prev_anchor = era_cache.main_anchor_head.swap(
                        rt_ref
                            .last_native_frame
                            .load(std::sync::atomic::Ordering::Relaxed),
                        std::sync::atomic::Ordering::Release,
                    );
                    let _anchor_pub = AnchorPub {
                        head: &era_cache.main_anchor_head,
                        prev: prev_anchor,
                    };
                    let child_res: EvalResult = if let Some(flow) = child_pending_flow {
                        let mut flow_opt = Some(flow);
                        let handled = if child_status == NmjitLoopExit::Deopt as i32
                            && ctx.condition_stack.len() > entry_condition_stack_base
                        {
                            let child_deopt = unsafe {
                                NmjitDeoptOut::assume_init_after_deopt(&mut child_deopt_buf)
                            };
                            let rooted_callee_val = ctx.bc_buf[call_roots_base];
                            if slot_mid_body
                                && child_deopt.deopt_id != 0
                                && child_deopt.reason != DeoptReason::Fallback as u32
                                && let Some(rooted_callee_bc) =
                                    rooted_callee_val.get_bytecode_data()
                                && let Some(nz) = std::num::NonZeroU64::new(slot_leaf_id)
                                && let Some(desc) = registry_ref.deopt_desc_for_leaf(
                                    crate::emacs_core::jit::parallel::NmjitLeafId::from_non_zero(
                                        nz,
                                    ),
                                    child_deopt.deopt_id,
                                )
                                && desc.resumable
                                && !desc.frames.is_empty()
                                && let Ok(mut frames) = unsafe {
                                    resolve_deopt_frames_with_float_box(
                                        &desc,
                                        0,
                                        child_deopt,
                                        rooted_callee_val,
                                        |f| Ok(Value::make_float(f)),
                                    )
                                }
                                && frames.len() == 1
                                && frames[0].handler_depth > 0
                            {
                                let frame = frames.remove(0);
                                ctx.depth += 1;
                                let mut vm = super::super::bytecode::Vm::from_context(ctx);
                                let resumed = vm.resume_nonlocal_from_native_deopt(
                                    rooted_callee_bc,
                                    rooted_callee_val,
                                    &frame.operands,
                                    frame.handler_depth as usize,
                                    child_bind_stack.as_slice(),
                                    entry_specpdl_base,
                                    entry_condition_stack_base,
                                    flow_opt.take().unwrap(),
                                );
                                ctx.depth -= 1;
                                Some(resumed)
                            } else {
                                None
                            }
                        } else {
                            None
                        };
                        if let Some(resumed) = handled {
                            resumed
                        } else {
                            let flow = flow_opt.unwrap();
                            ctx.condition_stack.truncate(entry_condition_stack_base);
                            if ctx.specpdl.len() > entry_specpdl_base {
                                ctx.unbind_to_with_result(entry_specpdl_base, Err(flow))
                            } else {
                                Err(flow)
                            }
                        }
                    } else {
                        match NmjitLoopExit::checked(child_status) {
                            Some(NmjitLoopExit::Returned) => {
                                ctx.condition_stack.truncate(entry_condition_stack_base);
                                let val = unsafe { Value::from_bits(child_out_bits) };
                                if ctx.specpdl.len() > entry_specpdl_base {
                                    ctx.unbind_to_with_result(entry_specpdl_base, Ok(val))
                                } else {
                                    Ok(val)
                                }
                            }
                            Some(NmjitLoopExit::ReturnedF64) => {
                                ctx.condition_stack.truncate(entry_condition_stack_base);
                                let val = Value::make_float(f64::from_bits(child_out_bits as u64));
                                if ctx.specpdl.len() > entry_specpdl_base {
                                    ctx.unbind_to_with_result(entry_specpdl_base, Ok(val))
                                } else {
                                    Ok(val)
                                }
                            }
                            Some(NmjitLoopExit::Deopt) => {
                                let child_deopt = unsafe {
                                    NmjitDeoptOut::assume_init_after_deopt(&mut child_deopt_buf)
                                };
                                let rooted_callee_val = ctx.bc_buf[call_roots_base];
                                if let Some(rooted_callee_bc) =
                                    rooted_callee_val.get_bytecode_data()
                                    && let Some(nz) = std::num::NonZeroU64::new(slot_leaf_id)
                                {
                                    let leaf_id = crate::emacs_core::jit::parallel::NmjitLeafId::from_non_zero(nz);
                                    if child_deopt.reason != DeoptReason::InterruptOrClosing as u32
                                        && child_deopt.reason != DeoptReason::Fallback as u32
                                        && child_deopt.reason != DeoptReason::NonLocalControl as u32
                                    {
                                        let _ = registry_ref.record_deopt_and_maybe_retire(
                                            leaf_id,
                                            rooted_callee_bc,
                                        );
                                    }
                                    if slot_mid_body
                                        && child_deopt.deopt_id != 0
                                        && child_deopt.reason != DeoptReason::Fallback as u32
                                        && let Some(desc) = registry_ref
                                            .deopt_desc_for_leaf(leaf_id, child_deopt.deopt_id)
                                        && desc.resumable
                                        && !desc.frames.is_empty()
                                        && let Ok(mut frames) = unsafe {
                                            resolve_deopt_frames_with_float_box(
                                                &desc,
                                                0,
                                                child_deopt,
                                                rooted_callee_val,
                                                |f| Ok(Value::make_float(f)),
                                            )
                                        }
                                        && frames.len() == 1
                                    {
                                        let frame = frames.remove(0);
                                        ctx.depth += 1;
                                        let mut vm = super::super::bytecode::Vm::from_context(ctx);
                                        let resumed = vm.run_resumed_frame_latched(
                                            rooted_callee_bc,
                                            rooted_callee_val,
                                            frame.bytecode_pc,
                                            &frame.operands,
                                            frame.handler_depth as usize,
                                            child_bind_stack.as_slice(),
                                            entry_specpdl_base,
                                            entry_condition_stack_base,
                                            true,
                                        );
                                        ctx.depth -= 1;
                                        resumed
                                    } else if child_did_transition || child_did_dc_exec {
                                        ctx.condition_stack.truncate(entry_condition_stack_base);
                                        let err = signal(
                                            "error",
                                            vec![Value::string(
                                                "nmjit: mid-body deopt resume unavailable after call",
                                            )],
                                        );
                                        if ctx.specpdl.len() > entry_specpdl_base {
                                            ctx.unbind_to_with_result(entry_specpdl_base, Err(err))
                                        } else {
                                            Err(err)
                                        }
                                    } else {
                                        ctx.condition_stack.truncate(entry_condition_stack_base);
                                        ctx.depth += 1;
                                        let fallback_args = LispArgVec::from_slice(
                                            &ctx.bc_buf
                                                [call_roots_base + 1..call_roots_base + 1 + nargs],
                                        );
                                        let mut vm = super::super::bytecode::Vm::from_context(ctx);
                                        let res = vm.execute_with_func_value(
                                            rooted_callee_bc,
                                            fallback_args,
                                            rooted_callee_val,
                                        );
                                        ctx.depth -= 1;
                                        res
                                    }
                                } else {
                                    ctx.condition_stack.truncate(entry_condition_stack_base);
                                    Err(signal(
                                        "error",
                                        vec![Value::string("nmjit: invalid IC non-leaf deopt")],
                                    ))
                                }
                            }
                            Some(NmjitLoopExit::Error | NmjitLoopExit::Signal) | None => {
                                ctx.condition_stack.truncate(entry_condition_stack_base);
                                let err = signal(
                                    "error",
                                    vec![Value::string(
                                        "nmjit: unrecoverable native execution error",
                                    )],
                                );
                                if ctx.specpdl.len() > entry_specpdl_base {
                                    ctx.unbind_to_with_result(entry_specpdl_base, Err(err))
                                } else {
                                    Err(err)
                                }
                            }
                        }
                    };
                    let final_res = ctx.finish_traced_builtin_call(bt, child_res);
                    ctx.bc_buf.truncate(call_roots_base);
                    if ctx.tagged_heap.gc_collections() != saved_gc
                        && let Some(cur_bc) = ctx.bc_buf[saved_func_slot].get_bytecode_data()
                    {
                        rt_ref.callee_constants_ptr = cur_bc.constants().as_ptr().cast::<u64>();
                    }
                    rt_ref.poll_word_ptr = if ctx.throw_on_input_bound() || !ctx.maybe_quit_hot_ok()
                    {
                        std::ptr::from_ref(&ALWAYS_POLL_ONE)
                    } else {
                        neovm_value::quit::ASYNC_ATTENTION.main_poll_word_ptr()
                    };
                    rt_ref.set_itu_has_compiled(ctx.itu.has_compiled());
                    rt_ref.set_symbols_with_pos_enabled(ctx.symbols_with_pos_enabled);
                    rt_ref.set_pure_subr_guard_ok(
                        saved_pure_mask == 0
                            || (ctx.pure_subrs_active(saved_pure_mask)
                                && ctx.depth < ctx.max_depth),
                    );
                    rt_ref.main_ic_epoch = ctx.nmjit_main_ic_epoch(registry_ref);
                    unsafe {
                        rt_ref.set_world_heap(std::ptr::from_mut(&mut *(*ctx_ptr).tagged_heap));
                        rt_ref.set_world_ctx(ctx_ptr);
                    }
                    return match final_res {
                        Ok(val) => {
                            *out_result = val;
                            NmjitCallStatus::Ok
                        }
                        Err(flow) => {
                            unsafe { (*state_ptr).pending_flow = Some(flow) };
                            NmjitCallStatus::Signal
                        }
                    };
                } else if slot.kind == crate::emacs_core::jit::parallel::IC_KIND_LEAF {
                    // Fast leaf IC hit for large call-heavy functions (`> 8` IC
                    // sites) that pass `slot_ptr` instead of expanding inline
                    // `call_indirect` blocks.
                    let saved_callee = rt_ref.callee_func;
                    let saved_consts = rt_ref.callee_constants_ptr;
                    let saved_deopt_out = rt_ref.deopt_out;
                    let saved_in_dc = rt_ref.in_direct_call_leaf;
                    let saved_pure_ok = rt_ref.pure_subr_guard_ok;
                    let mut leaf_deopt_buf = std::mem::MaybeUninit::<NmjitDeoptOut>::uninit();
                    rt_ref.deopt_out = NmjitDeoptOut::init_header(&mut leaf_deopt_buf);
                    rt_ref.callee_func = slot.callee_bits;
                    rt_ref.callee_constants_ptr = slot.consts_ptr;
                    rt_ref.pure_subr_guard_ok = 1;
                    rt_ref.in_direct_call_leaf = 1;
                    let mut leaf_out_bits: usize = Value::NIL.bits();
                    let leaf_status = unsafe {
                        slot.invoke_entry_raw(
                            rt_ref,
                            call_args_slice.as_ptr().cast::<usize>(),
                            nargs,
                            &mut leaf_out_bits,
                        )
                    };
                    rt_ref.in_direct_call_leaf = saved_in_dc;
                    rt_ref.pure_subr_guard_ok = saved_pure_ok;
                    rt_ref.callee_func = saved_callee;
                    rt_ref.callee_constants_ptr = saved_consts;
                    rt_ref.deopt_out = saved_deopt_out;
                    if leaf_status == NmjitLoopExit::Returned as i32 {
                        if era_cache.ring_waiter.is_some() {
                            era_cache
                                .turn_stats
                                .nmjit_dispatches
                                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        }
                        *out_result = unsafe { Value::from_bits(leaf_out_bits) };
                        return NmjitCallStatus::Ok;
                    }
                    if leaf_status == NmjitLoopExit::ReturnedF64 as i32 {
                        if era_cache.ring_waiter.is_some() {
                            era_cache
                                .turn_stats
                                .nmjit_dispatches
                                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        }
                        *out_result = Value::make_float(f64::from_bits(leaf_out_bits as u64));
                        return NmjitCallStatus::Ok;
                    }
                    if leaf_status == NmjitLoopExit::Deopt as i32 && {
                        let (did, rsn) = unsafe { NmjitDeoptOut::read_header(&leaf_deopt_buf) };
                        did != 0 && rsn != DeoptReason::Fallback as u32
                    } {
                        let leaf_deopt =
                            unsafe { NmjitDeoptOut::assume_init_after_deopt(&mut leaf_deopt_buf) };
                        return unsafe {
                            Self::nmjit_main_fast_on_resume_callee_deopt(
                                rt_ref,
                                _ret_pc,
                                ic_slot_ptr as usize,
                                call_args_slice,
                                leaf_deopt,
                                out_result,
                            )
                        };
                    }
                } else if slot.kind == crate::emacs_core::jit::parallel::IC_KIND_SUBR {
                    ic_subr_hit = Some(unsafe { Value::from_bits(slot.callee_bits as usize) });
                }
            }
        }

        if ic_subr_hit.is_none()
            && fallback_slot == 0
            && call_kind == crate::emacs_core::jit::parallel::CALL_KIND_NORMAL
            && !force_gc_pending
            && !ctx.compiler_function_overrides_active()
            && !ctx.obarray.debug_on_next_call_armed_fast()
            && ctx.maybe_quit_hot_ok()
            && ctx.depth < ctx.max_depth
            && let Some(callee_val) = if callee.veclike_type() == Some(VecLikeType::ByteCode) {
                Some(callee)
            } else {
                callee
                    .as_bare_symbol_id()
                    .and_then(|sym_id| ctx.obarray.symbol_function_id(sym_id))
                    .filter(|v| v.veclike_type() == Some(VecLikeType::ByteCode))
            }
            && let Some(callee_bc) = callee_val.get_bytecode_data()
            && let Some(cd) = registry_ref.probe_compiled_dispatch_lockfree(callee_bc)
            && (!cd.has_direct_calls() || era_cache.ring_waiter.is_none())
            && (cd.inlined_pure_subrs() == 0
                || (ctx.pure_subrs_active(cd.inlined_pure_subrs())
                    && ctx.depth + 1 < ctx.max_depth))
            && nargs >= cd.nargs()
            && nargs <= cd.max_args()
            && callee_bc.constants().len() >= cd.min_constants_len()
            && let Some(saved_bc_stack) =
                super::super::bytecode::vm::charge_bytecode_frame(ctx, callee_bc.max_stack().get())
        {
            if cd.is_direct_call_leaf()
                || (cd.is_speculative_direct_call_leaf() && !cd.is_speculative_dc_disabled())
            {
                // Populate `NmjitCallSiteSlot` with `IC_KIND_LEAF` so future calls
                // at this site invoke the leaf natively via `call_indirect`.
                if !ic_slot_ptr.is_null() && cur_ic_epoch != 0 && callee_bc.max_stack().get() <= 256
                {
                    let slot = unsafe { &mut *ic_slot_ptr };
                    if (slot.flags & crate::emacs_core::jit::parallel::IC_FLAG_DYNAMIC_CALLEE) == 0
                        || callee.veclike_type() == Some(VecLikeType::ByteCode)
                    {
                        slot.fn_epoch = ctx.obarray.canonical_function_epoch();
                        slot.entry = cd.entry_addr();
                        slot.callee_bits = callee_val.bits() as u64;
                        slot.consts_ptr = callee_bc.constants().as_ptr().cast::<u64>();
                        slot.leaf_id = cd.id().get();
                        slot.max_stack = callee_bc.max_stack().get() as u16;
                        slot.pure_mask = cd.inlined_pure_subrs();
                        slot.supports_mid_body_deopt = u8::from(cd.supports_mid_body_deopt());
                        slot.is_speculative_leaf = u8::from(cd.is_speculative_direct_call_leaf());
                        slot.kind = crate::emacs_core::jit::parallel::IC_KIND_LEAF;
                        slot.ic_epoch = cur_ic_epoch;
                    }
                }
                // Fast Sub-case 1: poll-free, call-free (or speculative) leaf callee.
                let saved_callee = rt_ref.callee_func;
                let saved_consts = rt_ref.callee_constants_ptr;
                let saved_deopt_out = rt_ref.deopt_out;
                let saved_in_dc = rt_ref.in_direct_call_leaf;
                let mut leaf_deopt_buf = std::mem::MaybeUninit::<NmjitDeoptOut>::uninit();
                rt_ref.deopt_out = NmjitDeoptOut::init_header(&mut leaf_deopt_buf);
                rt_ref.set_callee(callee_val, callee_bc.constants().as_slice());
                rt_ref.in_direct_call_leaf = 1;
                let mut leaf_out_bits: usize = Value::NIL.bits();
                let leaf_status = unsafe {
                    cd.invoke_leaf_raw(
                        rt_ref,
                        call_args_slice.as_ptr().cast::<usize>(),
                        nargs,
                        &mut leaf_out_bits,
                    )
                };
                rt_ref.in_direct_call_leaf = saved_in_dc;
                rt_ref.callee_func = saved_callee;
                rt_ref.callee_constants_ptr = saved_consts;
                rt_ref.deopt_out = saved_deopt_out;
                ctx.bytecode_stack_position = saved_bc_stack;
                if leaf_status == NmjitLoopExit::Returned as i32 {
                    if era_cache.ring_waiter.is_some() {
                        era_cache
                            .turn_stats
                            .nmjit_dispatches
                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                    *out_result = unsafe { Value::from_bits(leaf_out_bits) };
                    return NmjitCallStatus::Ok;
                }
                if leaf_status == NmjitLoopExit::ReturnedF64 as i32 {
                    if era_cache.ring_waiter.is_some() {
                        era_cache
                            .turn_stats
                            .nmjit_dispatches
                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                    *out_result = Value::make_float(f64::from_bits(leaf_out_bits as u64));
                    return NmjitCallStatus::Ok;
                }
                if leaf_status == NmjitLoopExit::Deopt as i32 && {
                    let (did, rsn) = unsafe { NmjitDeoptOut::read_header(&leaf_deopt_buf) };
                    did != 0 && rsn != DeoptReason::Fallback as u32
                } {
                    let saved_gc = ctx.tagged_heap.gc_collections();
                    let leaf_deopt =
                        unsafe { NmjitDeoptOut::assume_init_after_deopt(&mut leaf_deopt_buf) };
                    rt_ref.clear_world_heap();
                    let prev_anchor = era_cache.main_anchor_head.swap(
                        rt_ref
                            .last_native_frame
                            .load(std::sync::atomic::Ordering::Relaxed),
                        std::sync::atomic::Ordering::Release,
                    );
                    let _anchor_pub = AnchorPub {
                        head: &era_cache.main_anchor_head,
                        prev: prev_anchor,
                    };
                    let resume_base = ctx.bc_buf.len();
                    ctx.bc_buf.push(callee_val);
                    ctx.bc_buf.extend_from_slice(call_args_slice);
                    let res = if cd.supports_mid_body_deopt()
                        && let Some(desc) =
                            registry_ref.deopt_desc_for_leaf(cd.id(), leaf_deopt.deopt_id)
                        && desc.resumable
                        && !desc.frames.is_empty()
                        && let Ok(frames) = unsafe {
                            resolve_deopt_frames_with_float_box(
                                &desc,
                                0,
                                leaf_deopt,
                                callee_val,
                                |f| Ok(Value::make_float(f)),
                            )
                        }
                        && frames.len() == 1
                    {
                        let callee_val = ctx.bc_buf[resume_base];
                        let callee_bc = callee_val.get_bytecode_data().unwrap_or(callee_bc);
                        if leaf_deopt.reason == DeoptReason::DirectCallSpeculation as u32 {
                            registry_ref.record_speculative_dc_miss(cd.id());
                        } else {
                            let _ = registry_ref.record_deopt_and_maybe_retire(cd.id(), callee_bc);
                        }
                        let frame = &frames[0];
                        let bt =
                            ctx.push_backtrace_frame_from_bc_stack(callee, resume_base + 1, nargs);
                        ctx.depth += 1;
                        let specpdl_base = ctx.specpdl.len();
                        let condition_stack_base = ctx.condition_stack.len();
                        let resumed = {
                            let mut vm = super::super::bytecode::Vm::from_context(ctx);
                            vm.run_resumed_frame_latched(
                                callee_bc,
                                callee_val,
                                frame.bytecode_pc,
                                &frame.operands,
                                frame.handler_depth as usize,
                                &[],
                                specpdl_base,
                                condition_stack_base,
                                true,
                            )
                        };
                        ctx.depth -= 1;
                        ctx.finish_traced_builtin_call(bt, resumed)
                    } else {
                        Err(signal(
                            "error",
                            vec![Value::string(
                                "nmjit: mid-body leaf callee deopt resume unavailable",
                            )],
                        ))
                    };
                    ctx.bc_buf.truncate(resume_base);
                    let state = unsafe { &mut *state_ptr };
                    if ctx.tagged_heap.gc_collections() != saved_gc
                        && let Some(cur_bc) = ctx.bc_buf[state.func_root_slot].get_bytecode_data()
                    {
                        rt_ref.callee_constants_ptr = cur_bc.constants().as_ptr().cast::<u64>();
                    }
                    rt_ref.poll_word_ptr = if ctx.throw_on_input_bound() || !ctx.maybe_quit_hot_ok()
                    {
                        std::ptr::from_ref(&ALWAYS_POLL_ONE)
                    } else {
                        neovm_value::quit::ASYNC_ATTENTION.main_poll_word_ptr()
                    };
                    rt_ref.set_itu_has_compiled(ctx.itu.has_compiled());
                    rt_ref.set_symbols_with_pos_enabled(ctx.symbols_with_pos_enabled);
                    rt_ref.set_pure_subr_guard_ok(
                        state.pure_mask == 0
                            || (ctx.pure_subrs_active(state.pure_mask)
                                && ctx.depth < ctx.max_depth),
                    );
                    rt_ref.main_ic_epoch = ctx.nmjit_main_ic_epoch(registry_ref);
                    unsafe {
                        rt_ref.set_world_heap(std::ptr::from_mut(&mut *(*ctx_ptr).tagged_heap));
                        rt_ref.set_world_ctx(ctx_ptr);
                    }
                    return match res {
                        Ok(val) => {
                            *out_result = val;
                            NmjitCallStatus::Ok
                        }
                        Err(flow) => {
                            state.pending_flow = Some(flow);
                            NmjitCallStatus::Signal
                        }
                    };
                }
                // Pure pc-0 deopt: fall through to general path below.
            } else {
                // Populate `NmjitCallSiteSlot` with `IC_KIND_NONLEAF_BC` so future
                // calls at this site skip `Obarray` + `NmjitLoopSlot::probe`.
                if !ic_slot_ptr.is_null()
                    && cur_ic_epoch != 0
                    && callee_bc.max_stack().get() <= usize::from(u16::MAX)
                {
                    let slot = unsafe { &mut *ic_slot_ptr };
                    if (slot.flags & crate::emacs_core::jit::parallel::IC_FLAG_DYNAMIC_CALLEE) == 0
                        || callee.veclike_type() == Some(VecLikeType::ByteCode)
                    {
                        slot.fn_epoch = ctx.obarray.canonical_function_epoch();
                        slot.entry = cd.entry_addr();
                        slot.callee_bits = callee_val.bits() as u64;
                        slot.consts_ptr = callee_bc.constants().as_ptr().cast::<u64>();
                        slot.leaf_id = cd.id().get();
                        slot.max_stack = callee_bc.max_stack().get() as u16;
                        slot.pure_mask = cd.inlined_pure_subrs();
                        slot.supports_mid_body_deopt = u8::from(cd.supports_mid_body_deopt());
                        slot.is_speculative_leaf = u8::from(cd.is_speculative_direct_call_leaf());
                        slot.kind = crate::emacs_core::jit::parallel::IC_KIND_NONLEAF_BC;
                        slot.ic_epoch = cur_ic_epoch;
                    }
                }
                // Fast Sub-case 2: compiled non-leaf `nmjit` callee reusing
                // `rt_ref` in place!
                let saved_gc = ctx.tagged_heap.gc_collections();
                let call_roots_base = ctx.bc_buf.len();
                ctx.bc_buf.push(callee_val);
                ctx.bc_buf.extend_from_slice(call_args_slice);
                let bt = ctx.push_backtrace_frame_from_bc_stack(callee, call_roots_base + 1, nargs);
                ctx.depth += 1;
                let entry_specpdl_base = ctx.specpdl.len();
                let entry_condition_stack_base = ctx.condition_stack.len();
                let mut child_bind_stack = super::super::bytecode::vm::BindStack::new();
                let mut child_deopt_buf = std::mem::MaybeUninit::<NmjitDeoptOut>::uninit();
                let child_deopt_ptr = NmjitDeoptOut::init_header(&mut child_deopt_buf);
                let child_ic_epoch = if cur_ic_epoch == 0
                    || ctx.depth.saturating_add(4) > ctx.max_depth
                    || super::super::bytecode::vm::charge_frame_position(
                        ctx.bytecode_stack_position,
                        256,
                    )
                    .is_none()
                {
                    0
                } else {
                    cur_ic_epoch
                };

                let (
                    saved_callee,
                    saved_consts,
                    saved_deopt_out,
                    saved_bind_stack,
                    saved_dc_exec,
                    saved_func_slot,
                    saved_pure_mask,
                    child_seq_before,
                ) = unsafe {
                    let st = &mut *state_ptr;
                    let saved = (
                        rt_ref.callee_func,
                        rt_ref.callee_constants_ptr,
                        rt_ref.deopt_out,
                        rt_ref.bind_stack_ptr,
                        rt_ref.direct_call_executed,
                        st.func_root_slot,
                        st.pure_mask,
                        st.transition_seq,
                    );
                    rt_ref.callee_func = callee_val.bits() as u64;
                    rt_ref.callee_constants_ptr = callee_bc.constants().as_ptr().cast::<u64>();
                    rt_ref.deopt_out = child_deopt_ptr;
                    rt_ref.bind_stack_ptr = std::ptr::from_mut(&mut child_bind_stack).cast::<()>();
                    rt_ref.pure_subr_guard_ok = 1;
                    rt_ref.direct_call_executed = 0;
                    rt_ref.main_ic_epoch = child_ic_epoch;
                    st.func_root_slot = call_roots_base;
                    st.pure_mask = cd.inlined_pure_subrs();
                    saved
                };

                let mut child_out_bits: usize = Value::NIL.bits();
                let child_status = unsafe {
                    cd.invoke_leaf_raw(
                        rt_ref,
                        call_args_slice.as_ptr().cast::<usize>(),
                        nargs,
                        &mut child_out_bits,
                    )
                };

                let (child_did_transition, child_did_dc_exec, child_pending_flow) = unsafe {
                    let st = &mut *state_ptr;
                    let dc = rt_ref.direct_call_executed != 0;
                    rt_ref.callee_func = saved_callee;
                    rt_ref.callee_constants_ptr = saved_consts;
                    rt_ref.deopt_out = saved_deopt_out;
                    rt_ref.bind_stack_ptr = saved_bind_stack;
                    rt_ref.direct_call_executed = saved_dc_exec | u64::from(dc);
                    st.func_root_slot = saved_func_slot;
                    st.pure_mask = saved_pure_mask;
                    (
                        st.transition_seq != child_seq_before,
                        dc,
                        st.pending_flow.take(),
                    )
                };

                ctx.bytecode_stack_position = saved_bc_stack;
                ctx.depth -= 1;

                // Ultra-fast clean return path (no pending flow, no lingering
                // specpdl bindings, no debug-on-exit).
                if child_status == NmjitLoopExit::Returned as i32
                    && child_pending_flow.is_none()
                    && ctx.specpdl.len() == bt.base() + 1
                    && ctx.condition_stack.len() == entry_condition_stack_base
                    && !ctx.backtrace_frame_wants_debug_on_exit(bt.base())
                {
                    if era_cache.ring_waiter.is_some() {
                        era_cache
                            .turn_stats
                            .nmjit_dispatches
                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                    ctx.pop_fast_bytecode_backtrace_frame_unchecked(bt);
                    ctx.bc_buf.truncate(call_roots_base);
                    if child_did_transition {
                        if ctx.tagged_heap.gc_collections() != saved_gc
                            && let Some(cur_bc) = ctx.bc_buf[saved_func_slot].get_bytecode_data()
                        {
                            rt_ref.callee_constants_ptr = cur_bc.constants().as_ptr().cast::<u64>();
                        }
                        if saved_pure_mask != 0 {
                            rt_ref.set_pure_subr_guard_ok(
                                ctx.pure_subrs_active(saved_pure_mask) && ctx.depth < ctx.max_depth,
                            );
                        }
                        rt_ref.main_ic_epoch = ctx.nmjit_main_ic_epoch(registry_ref);
                    } else {
                        rt_ref.main_ic_epoch = cur_ic_epoch;
                    }
                    *out_result = unsafe { Value::from_bits(child_out_bits) };
                    return NmjitCallStatus::Ok;
                }

                // Cold child exit: ReturnedF64, specpdl unwind, Flow, Deopt, or
                // debug-on-exit.
                rt_ref.clear_world_heap();
                let prev_anchor = era_cache.main_anchor_head.swap(
                    rt_ref
                        .last_native_frame
                        .load(std::sync::atomic::Ordering::Relaxed),
                    std::sync::atomic::Ordering::Release,
                );
                let _anchor_pub = AnchorPub {
                    head: &era_cache.main_anchor_head,
                    prev: prev_anchor,
                };
                let child_res: EvalResult = if let Some(flow) = child_pending_flow {
                    let mut flow_opt = Some(flow);
                    let handled = if child_status == NmjitLoopExit::Deopt as i32
                        && ctx.condition_stack.len() > entry_condition_stack_base
                    {
                        let child_deopt =
                            unsafe { NmjitDeoptOut::assume_init_after_deopt(&mut child_deopt_buf) };
                        let rooted_callee_val = ctx.bc_buf[call_roots_base];
                        let rooted_callee_bc =
                            rooted_callee_val.get_bytecode_data().unwrap_or(callee_bc);
                        if cd.supports_mid_body_deopt()
                            && child_deopt.deopt_id != 0
                            && child_deopt.reason != DeoptReason::Fallback as u32
                            && let Some(desc) =
                                registry_ref.deopt_desc_for_leaf(cd.id(), child_deopt.deopt_id)
                            && desc.resumable
                            && !desc.frames.is_empty()
                            && let Ok(mut frames) = unsafe {
                                resolve_deopt_frames_with_float_box(
                                    &desc,
                                    0,
                                    child_deopt,
                                    rooted_callee_val,
                                    |f| Ok(Value::make_float(f)),
                                )
                            }
                            && frames.len() == 1
                            && frames[0].handler_depth > 0
                        {
                            let frame = frames.remove(0);
                            ctx.depth += 1;
                            let mut vm = super::super::bytecode::Vm::from_context(ctx);
                            let resumed = vm.resume_nonlocal_from_native_deopt(
                                rooted_callee_bc,
                                rooted_callee_val,
                                &frame.operands,
                                frame.handler_depth as usize,
                                child_bind_stack.as_slice(),
                                entry_specpdl_base,
                                entry_condition_stack_base,
                                flow_opt.take().unwrap(),
                            );
                            ctx.depth -= 1;
                            Some(resumed)
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    if let Some(resumed) = handled {
                        resumed
                    } else {
                        let flow = flow_opt.unwrap();
                        ctx.condition_stack.truncate(entry_condition_stack_base);
                        if ctx.specpdl.len() > entry_specpdl_base {
                            ctx.unbind_to_with_result(entry_specpdl_base, Err(flow))
                        } else {
                            Err(flow)
                        }
                    }
                } else {
                    match NmjitLoopExit::checked(child_status) {
                        Some(NmjitLoopExit::Returned) => {
                            ctx.condition_stack.truncate(entry_condition_stack_base);
                            era_cache
                                .turn_stats
                                .nmjit_dispatches
                                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            let val = unsafe { Value::from_bits(child_out_bits) };
                            if ctx.specpdl.len() > entry_specpdl_base {
                                ctx.unbind_to_with_result(entry_specpdl_base, Ok(val))
                            } else {
                                Ok(val)
                            }
                        }
                        Some(NmjitLoopExit::ReturnedF64) => {
                            ctx.condition_stack.truncate(entry_condition_stack_base);
                            era_cache
                                .turn_stats
                                .nmjit_dispatches
                                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            let val = Value::make_float(f64::from_bits(child_out_bits as u64));
                            if ctx.specpdl.len() > entry_specpdl_base {
                                ctx.unbind_to_with_result(entry_specpdl_base, Ok(val))
                            } else {
                                Ok(val)
                            }
                        }
                        Some(NmjitLoopExit::Deopt) => {
                            let child_deopt = unsafe {
                                NmjitDeoptOut::assume_init_after_deopt(&mut child_deopt_buf)
                            };
                            let rooted_callee_val = ctx.bc_buf[call_roots_base];
                            let rooted_callee_bc =
                                rooted_callee_val.get_bytecode_data().unwrap_or(callee_bc);
                            if child_deopt.reason != DeoptReason::InterruptOrClosing as u32
                                && child_deopt.reason != DeoptReason::Fallback as u32
                                && child_deopt.reason != DeoptReason::NonLocalControl as u32
                            {
                                let _ = registry_ref
                                    .record_deopt_and_maybe_retire(cd.id(), rooted_callee_bc);
                            }
                            if cd.supports_mid_body_deopt()
                                && child_deopt.deopt_id != 0
                                && child_deopt.reason != DeoptReason::Fallback as u32
                                && let Some(desc) =
                                    registry_ref.deopt_desc_for_leaf(cd.id(), child_deopt.deopt_id)
                                && desc.resumable
                                && !desc.frames.is_empty()
                                && let Ok(mut frames) = unsafe {
                                    resolve_deopt_frames_with_float_box(
                                        &desc,
                                        0,
                                        child_deopt,
                                        rooted_callee_val,
                                        |f| Ok(Value::make_float(f)),
                                    )
                                }
                                && frames.len() == 1
                            {
                                let frame = frames.remove(0);
                                ctx.depth += 1;
                                let mut vm = super::super::bytecode::Vm::from_context(ctx);
                                let resumed = vm.run_resumed_frame_latched(
                                    rooted_callee_bc,
                                    rooted_callee_val,
                                    frame.bytecode_pc,
                                    &frame.operands,
                                    frame.handler_depth as usize,
                                    child_bind_stack.as_slice(),
                                    entry_specpdl_base,
                                    entry_condition_stack_base,
                                    true,
                                );
                                ctx.depth -= 1;
                                resumed
                            } else if child_did_transition || child_did_dc_exec {
                                ctx.condition_stack.truncate(entry_condition_stack_base);
                                let err = signal(
                                    "error",
                                    vec![Value::string(
                                        "nmjit: mid-body deopt resume unavailable after call",
                                    )],
                                );
                                if ctx.specpdl.len() > entry_specpdl_base {
                                    ctx.unbind_to_with_result(entry_specpdl_base, Err(err))
                                } else {
                                    Err(err)
                                }
                            } else {
                                ctx.condition_stack.truncate(entry_condition_stack_base);
                                // Pure pc-0 fallback: execute interpreted inside
                                // this already-open backtrace frame.
                                ctx.depth += 1;
                                let fallback_args = LispArgVec::from_slice(
                                    &ctx.bc_buf[call_roots_base + 1..call_roots_base + 1 + nargs],
                                );
                                let mut vm = super::super::bytecode::Vm::from_context(ctx);
                                let res = vm.execute_with_func_value(
                                    rooted_callee_bc,
                                    fallback_args,
                                    rooted_callee_val,
                                );
                                ctx.depth -= 1;
                                res
                            }
                        }
                        Some(NmjitLoopExit::Error | NmjitLoopExit::Signal) | None => {
                            ctx.condition_stack.truncate(entry_condition_stack_base);
                            let err = signal(
                                "error",
                                vec![Value::string("nmjit: unrecoverable native execution error")],
                            );
                            if ctx.specpdl.len() > entry_specpdl_base {
                                ctx.unbind_to_with_result(entry_specpdl_base, Err(err))
                            } else {
                                Err(err)
                            }
                        }
                    }
                };
                let final_res = ctx.finish_traced_builtin_call(bt, child_res);
                ctx.bc_buf.truncate(call_roots_base);
                if ctx.tagged_heap.gc_collections() != saved_gc
                    && let Some(cur_bc) = ctx.bc_buf[saved_func_slot].get_bytecode_data()
                {
                    rt_ref.callee_constants_ptr = cur_bc.constants().as_ptr().cast::<u64>();
                }
                rt_ref.poll_word_ptr = if ctx.throw_on_input_bound() || !ctx.maybe_quit_hot_ok() {
                    std::ptr::from_ref(&ALWAYS_POLL_ONE)
                } else {
                    neovm_value::quit::ASYNC_ATTENTION.main_poll_word_ptr()
                };
                rt_ref.set_itu_has_compiled(ctx.itu.has_compiled());
                rt_ref.set_symbols_with_pos_enabled(ctx.symbols_with_pos_enabled);
                rt_ref.set_pure_subr_guard_ok(
                    saved_pure_mask == 0
                        || (ctx.pure_subrs_active(saved_pure_mask) && ctx.depth < ctx.max_depth),
                );
                rt_ref.main_ic_epoch = ctx.nmjit_main_ic_epoch(registry_ref);
                unsafe {
                    rt_ref.set_world_heap(std::ptr::from_mut(&mut *(*ctx_ptr).tagged_heap));
                    rt_ref.set_world_ctx(ctx_ptr);
                }
                return match final_res {
                    Ok(val) => {
                        *out_result = val;
                        NmjitCallStatus::Ok
                    }
                    Err(flow) => {
                        unsafe { (*state_ptr).pending_flow = Some(flow) };
                        NmjitCallStatus::Signal
                    }
                };
            }
        }

        // Fast Sub-case 3 (`Subr` / `CallBuiltinSym`) + general `ctx.apply`:
        if fallback_slot > crate::emacs_core::jit::parallel::MAX_DIRECT_CALL_SLOTS as u64 {
            let ic_slot = unsafe {
                &*(fallback_slot as usize
                    as *const crate::emacs_core::jit::parallel::NmjitCallSiteSlot)
            };
            if ic_slot.ic_epoch == cur_ic_epoch
                && let Some(nz) = std::num::NonZeroU64::new(ic_slot.leaf_id)
                && let Some(callee_bc) =
                    unsafe { Value::from_bits(ic_slot.callee_bits as usize) }.get_bytecode_data()
            {
                let _ = registry_ref.record_direct_call_fallback(
                    crate::emacs_core::jit::parallel::NmjitLeafId::from_non_zero(nz),
                    callee_bc,
                );
            }
        }
        let saved_gc = ctx.tagged_heap.gc_collections();
        rt_ref.clear_world_heap();
        let prev_anchor = era_cache
            .main_anchor_head
            .load(std::sync::atomic::Ordering::Relaxed);
        era_cache.main_anchor_head.store(
            rt_ref
                .last_native_frame
                .load(std::sync::atomic::Ordering::Relaxed),
            std::sync::atomic::Ordering::Release,
        );
        let _anchor_pub = AnchorPub {
            head: &era_cache.main_anchor_head,
            prev: prev_anchor,
        };
        let call_roots_base = ctx.bc_buf.len();
        ctx.bc_buf.push(callee);
        ctx.bc_buf.extend_from_slice(call_args_slice);

        let res = if is_unbind_call {
            let count = ctx.bc_buf[call_roots_base].as_fixnum().unwrap_or(0) as usize;
            let bs_ptr = rt_ref.bind_stack_ptr;
            if count == 0 {
                Ok(Value::NIL)
            } else if bs_ptr.is_null() {
                Err(signal(
                    "error",
                    vec![Value::string("nmjit: missing bind_stack for unbind")],
                ))
            } else {
                let bs = unsafe { &mut *bs_ptr.cast::<super::super::bytecode::vm::BindStack>() };
                if let Some((keep, target)) = bs.peek_target(count, ctx.specpdl.len()) {
                    bs.truncate(keep);
                    ctx.unbind_to_with_result(target, Ok(Value::NIL))
                } else {
                    Err(signal(
                        "error",
                        vec![Value::string("nmjit: unbalanced bind_stack unbind")],
                    ))
                }
            }
        } else if is_varbind_call {
            let sym_val = ctx.bc_buf[call_roots_base];
            let val = ctx.bc_buf[call_roots_base + 1];
            let bs_ptr = rt_ref.bind_stack_ptr;
            if let Some(sym_id) = sym_val.as_bare_symbol_id().or_else(|| {
                sym_val
                    .as_symbol_with_pos_sym()
                    .and_then(|s| s.as_bare_symbol_id())
            }) && !bs_ptr.is_null()
            {
                let bind_depth = ctx.specpdl.len();
                match ctx.specbind_uncached(sym_id, val) {
                    Ok(()) => {
                        let bs =
                            unsafe { &mut *bs_ptr.cast::<super::super::bytecode::vm::BindStack>() };
                        bs.push(bind_depth);
                        Ok(Value::NIL)
                    }
                    Err(flow) => Err(flow),
                }
            } else {
                Err(signal(
                    "error",
                    vec![Value::string("nmjit: invalid varbind")],
                ))
            }
        } else if is_varset_call {
            let sym_val = ctx.bc_buf[call_roots_base];
            let val = ctx.bc_buf[call_roots_base + 1];
            if let Some(sym_id) = sym_val.as_bare_symbol_id().or_else(|| {
                sym_val
                    .as_symbol_with_pos_sym()
                    .and_then(|s| s.as_bare_symbol_id())
            }) {
                let mut vm = super::super::bytecode::Vm::from_context(ctx);
                vm.varset_for_jit(sym_id, val).map(|()| val)
            } else {
                Err(signal(
                    "error",
                    vec![Value::string("nmjit: invalid varset")],
                ))
            }
        } else if is_apply_call {
            let rooted_callee = ctx.bc_buf[call_roots_base];
            let mut vm = super::super::bytecode::Vm::from_context(ctx);
            vm.apply_from_stack_for_jit(rooted_callee, call_roots_base + 1, nargs)
        } else if is_direct_builtin {
            let rooted_callee = ctx.bc_buf[call_roots_base];
            if let Some(sym) = rooted_callee.as_bare_symbol_id().or_else(|| {
                rooted_callee
                    .as_symbol_with_pos_sym()
                    .and_then(|s| s.as_bare_symbol_id())
            }) {
                if fallback_slot == 0
                    && !ic_slot_ptr.is_null()
                    && cur_ic_epoch != 0
                    && let Some((fn_ptr, slots)) = Self::screen_direct_builtin_for_nmjit(sym, nargs)
                    && ctx.nmjit_main_ic_epoch(registry_ref) == cur_ic_epoch
                {
                    let slot = unsafe { &mut *ic_slot_ptr };
                    slot.fn_epoch = ctx.obarray.canonical_function_epoch();
                    slot.entry = fn_ptr;
                    slot.callee_bits = rooted_callee.bits() as u64;
                    slot.consts_ptr = std::ptr::null();
                    slot.leaf_id = 0;
                    slot.max_stack = slots;
                    slot.pure_mask = 0;
                    slot.supports_mid_body_deopt = 0;
                    slot.is_speculative_leaf = 0;
                    slot.kind = crate::emacs_core::jit::parallel::IC_KIND_DIRECT_BUILTIN_FIXED;
                    slot.ic_epoch = cur_ic_epoch;
                }
                let mut vm = super::super::bytecode::Vm::from_context(ctx);
                unsafe { vm.callbuiltinsym_from_stack_for_jit(sym, call_roots_base + 1, nargs) }
            } else {
                let call_args = LispArgVec::from_slice(&ctx.bc_buf[call_roots_base + 1..]);
                ctx.apply(rooted_callee, call_args)
            }
        } else {
            let mut pre_err: Option<Flow> = None;
            if !ctx.maybe_quit_hot_ok()
                && let Err(flow) = ctx.maybe_quit()
            {
                pre_err = Some(flow);
            }
            #[cfg(test)]
            if pre_err.is_none()
                && TEST_NMJIT_FORCE_GC_BEFORE_CALL
                    .fetch_update(
                        std::sync::atomic::Ordering::AcqRel,
                        std::sync::atomic::Ordering::Acquire,
                        |n| n.checked_sub(1),
                    )
                    .is_ok()
            {
                ctx.gc_collect();
            }
            if pre_err.is_none() && ctx.depth + 1 > ctx.max_depth {
                let mut vm = super::super::bytecode::Vm::from_context(ctx);
                if let Err(flow) = vm.enter_published_bytecode_call_depth() {
                    pre_err = Some(flow);
                } else {
                    vm.leave_bytecode_call_depth();
                }
            }
            if let Some(flow) = pre_err {
                Err(flow)
            } else {
                let rooted_callee = ctx.bc_buf[call_roots_base];
                let fast_subr = if let Some(cached_subr) = ic_subr_hit
                    && ctx.tagged_heap.gc_collections() == saved_gc
                {
                    super::super::bytecode::vm::ResolvedBuiltinCallee::from_subr_value(cached_subr)
                } else if !ctx.obarray.debug_on_next_call_armed_fast()
                    && !ctx.compiler_function_overrides_active()
                {
                    let cell = if matches!(
                        rooted_callee.kind(),
                        ValueKind::Subr(_) | ValueKind::Veclike(VecLikeType::Subr)
                    ) {
                        Some(rooted_callee)
                    } else {
                        rooted_callee
                            .as_bare_symbol_id()
                            .and_then(|sym_id| ctx.obarray.symbol_function_id(sym_id))
                            .filter(|c| {
                                matches!(
                                    c.kind(),
                                    ValueKind::Subr(_) | ValueKind::Veclike(VecLikeType::Subr)
                                )
                            })
                    };
                    if let Some(subr_cell) = cell
                        && fallback_slot == 0
                        && !ic_slot_ptr.is_null()
                        && cur_ic_epoch != 0
                        && ctx.nmjit_main_ic_epoch(registry_ref) == cur_ic_epoch
                    {
                        let slot = unsafe { &mut *ic_slot_ptr };
                        let can_populate = (slot.flags
                            & crate::emacs_core::jit::parallel::IC_FLAG_DYNAMIC_CALLEE)
                            == 0
                            || matches!(
                                rooted_callee.kind(),
                                ValueKind::Subr(_) | ValueKind::Veclike(VecLikeType::Subr)
                            );
                        if can_populate {
                            slot.fn_epoch = ctx.obarray.canonical_function_epoch();
                            slot.callee_bits = subr_cell.bits() as u64;
                            slot.consts_ptr = std::ptr::null();
                            slot.leaf_id = 0;
                            slot.pure_mask = 0;
                            slot.supports_mid_body_deopt = 0;
                            slot.is_speculative_leaf = 0;
                            if let Some((fn_ptr, slots)) =
                                Self::screen_fixed_builtin_for_nmjit(subr_cell, nargs)
                            {
                                slot.entry = fn_ptr;
                                slot.max_stack = slots;
                                slot.kind = crate::emacs_core::jit::parallel::IC_KIND_SUBR_FIXED;
                            } else {
                                slot.entry = 0;
                                slot.max_stack = 0;
                                slot.kind = crate::emacs_core::jit::parallel::IC_KIND_SUBR;
                            }
                            slot.ic_epoch = cur_ic_epoch;
                        }
                    }
                    cell.and_then(
                        super::super::bytecode::vm::ResolvedBuiltinCallee::from_subr_value,
                    )
                } else {
                    None
                };
                if let Some(resolved) = fast_subr {
                    unsafe {
                        super::super::bytecode::Vm::call_resolved_builtin_symbol_for_jit(
                            ctx,
                            rooted_callee,
                            call_roots_base + 1,
                            nargs,
                            resolved,
                        )
                    }
                } else {
                    let call_args = LispArgVec::from_slice(&ctx.bc_buf[call_roots_base + 1..]);
                    ctx.apply(rooted_callee, call_args)
                }
            }
        };

        ctx.bc_buf.truncate(call_roots_base);
        let state = unsafe { &mut *state_ptr };
        if ctx.tagged_heap.gc_collections() != saved_gc
            && let Some(cur_bc) = ctx.bc_buf[state.func_root_slot].get_bytecode_data()
        {
            rt_ref.callee_constants_ptr = cur_bc.constants().as_ptr().cast::<u64>();
        }
        rt_ref.poll_word_ptr = if ctx.throw_on_input_bound() || !ctx.maybe_quit_hot_ok() {
            std::ptr::from_ref(&ALWAYS_POLL_ONE)
        } else {
            neovm_value::quit::ASYNC_ATTENTION.main_poll_word_ptr()
        };
        rt_ref.set_itu_has_compiled(ctx.itu.has_compiled());
        rt_ref.set_symbols_with_pos_enabled(ctx.symbols_with_pos_enabled);
        rt_ref.set_pure_subr_guard_ok(
            state.pure_mask == 0
                || (ctx.pure_subrs_active(state.pure_mask) && ctx.depth < ctx.max_depth),
        );
        rt_ref.main_ic_epoch = ctx.nmjit_main_ic_epoch(registry_ref);
        unsafe {
            rt_ref.set_world_heap(std::ptr::from_mut(&mut *(*ctx_ptr).tagged_heap));
            rt_ref.set_world_ctx(ctx_ptr);
        }
        match res {
            Ok(val) => {
                *out_result = val;
                NmjitCallStatus::Ok
            }
            Err(flow) => {
                state.pending_flow = Some(flow);
                NmjitCallStatus::Signal
            }
        }
    }

    /// Direct static Main-thread mid-body callee-deopt resume handler for
    /// persistent `MainNmjitRuntimeBox` frames invoking `IC_KIND_LEAF` targets.
    ///
    /// # Safety
    /// Invoked synchronously from `nmjit_resume_callee_deopt_rust` on Main while
    /// `rt_ref.world_ctx` points to the exclusively borrowed `Context` and
    /// `rt_ref.poll_ctx` points to `MainNmjitFastState`.
    #[cfg(feature = "jit")]
    pub(crate) unsafe fn nmjit_main_fast_on_resume_callee_deopt(
        rt_ref: &mut crate::emacs_core::jit::parallel::OwnerRuntimeV2,
        _ret_pc: usize,
        slot_idx: usize,
        call_args_slice: &[Value],
        callee_deopt_out: &crate::emacs_core::jit::parallel::NmjitDeoptOut,
        out_result: &mut Value,
    ) -> crate::emacs_core::jit::parallel::NmjitCallStatus {
        use crate::emacs_core::jit::parallel::{
            DeoptReason, MAX_DIRECT_CALL_SLOTS, MainNmjitFastState, NmjitCallSiteSlot,
            NmjitCallStatus, NmjitLeafId, resolve_deopt_frames_with_float_box,
        };
        static ALWAYS_POLL_ONE: u64 = 1;

        struct AnchorPub<'a> {
            head: &'a std::sync::atomic::AtomicUsize,
            prev: usize,
        }
        impl Drop for AnchorPub<'_> {
            #[inline(always)]
            fn drop(&mut self) {
                self.head
                    .store(self.prev, std::sync::atomic::Ordering::Release);
            }
        }

        let state_ptr = rt_ref.poll_ctx.cast::<MainNmjitFastState>();
        let state = unsafe { &mut *state_ptr };
        state.transition_seq = state.transition_seq.saturating_add(1);
        let era_cache = unsafe { &*state.era_cache_ptr.cast::<super::NmjitMainEraCache>() };
        let registry_ref = &*era_cache.registry;
        let ctx_ptr = rt_ref.world_ctx;
        let ctx = unsafe { &mut *ctx_ptr };
        let saved_gc = ctx.tagged_heap.gc_collections();

        rt_ref.clear_world_heap();
        let prev_anchor = era_cache.main_anchor_head.swap(
            rt_ref
                .last_native_frame
                .load(std::sync::atomic::Ordering::Relaxed),
            std::sync::atomic::Ordering::Release,
        );
        let _anchor_pub = AnchorPub {
            head: &era_cache.main_anchor_head,
            prev: prev_anchor,
        };

        let res = if slot_idx >= MAX_DIRECT_CALL_SLOTS {
            let ic_slot = unsafe { &*(slot_idx as *const NmjitCallSiteSlot) };
            let callee_val = unsafe { Value::from_bits(ic_slot.callee_bits as usize) };
            let leaf_id_raw = ic_slot.leaf_id;
            let callee_sym = Value::from_sym_id(ic_slot.sym_id);
            let resume_roots_base = ctx.bc_buf.len();
            ctx.bc_buf.push(callee_val);
            ctx.bc_buf.extend_from_slice(call_args_slice);
            let inner = if let Some(nz) = std::num::NonZeroU64::new(leaf_id_raw)
                && let Some(callee_bc) = ctx.bc_buf[resume_roots_base].get_bytecode_data()
                && let Some(desc) = registry_ref
                    .deopt_desc_for_leaf(NmjitLeafId::from_non_zero(nz), callee_deopt_out.deopt_id)
                && desc.resumable
                && !desc.frames.is_empty()
                && let Ok(frames) = unsafe {
                    resolve_deopt_frames_with_float_box(
                        &desc,
                        0,
                        callee_deopt_out,
                        ctx.bc_buf[resume_roots_base],
                        |f| Ok(Value::make_float(f)),
                    )
                }
                && frames.len() == 1
            {
                let callee_func_val = ctx.bc_buf[resume_roots_base];
                let callee_bc = callee_func_val.get_bytecode_data().unwrap_or(callee_bc);
                let leaf_id = NmjitLeafId::from_non_zero(nz);
                if callee_deopt_out.reason == DeoptReason::DirectCallSpeculation as u32 {
                    registry_ref.record_speculative_dc_miss(leaf_id);
                } else {
                    let _ = registry_ref.record_deopt_and_maybe_retire(leaf_id, callee_bc);
                }
                let frame = &frames[0];
                let nargs = call_args_slice.len();
                let bt = ctx.push_backtrace_frame_from_bc_stack(
                    callee_sym,
                    resume_roots_base + 1,
                    nargs,
                );
                ctx.depth += 1;
                let specpdl_base = ctx.specpdl.len();
                let condition_stack_base = ctx.condition_stack.len();
                let resumed = {
                    let mut vm = super::super::bytecode::Vm::from_context(ctx);
                    vm.run_resumed_frame_latched(
                        callee_bc,
                        callee_func_val,
                        frame.bytecode_pc,
                        &frame.operands,
                        frame.handler_depth as usize,
                        &[],
                        specpdl_base,
                        condition_stack_base,
                        true,
                    )
                };
                ctx.depth -= 1;
                ctx.finish_traced_builtin_call(bt, resumed)
            } else {
                Err(signal(
                    "error",
                    vec![Value::string(
                        "nmjit: mid-body IC leaf callee deopt resume unavailable",
                    )],
                ))
            };
            ctx.bc_buf.truncate(resume_roots_base);
            inner
        } else {
            Err(signal(
                "error",
                vec![Value::string(
                    "nmjit: unexpected non-IC slot in main fast callee deopt resume",
                )],
            ))
        };

        let state = unsafe { &mut *state_ptr };
        if ctx.tagged_heap.gc_collections() != saved_gc
            && let Some(cur_bc) = ctx.bc_buf[state.func_root_slot].get_bytecode_data()
        {
            rt_ref.callee_constants_ptr = cur_bc.constants().as_ptr().cast::<u64>();
        }
        rt_ref.poll_word_ptr = if ctx.throw_on_input_bound() || !ctx.maybe_quit_hot_ok() {
            std::ptr::from_ref(&ALWAYS_POLL_ONE)
        } else {
            neovm_value::quit::ASYNC_ATTENTION.main_poll_word_ptr()
        };
        rt_ref.set_itu_has_compiled(ctx.itu.has_compiled());
        rt_ref.set_symbols_with_pos_enabled(ctx.symbols_with_pos_enabled);
        rt_ref.set_pure_subr_guard_ok(
            state.pure_mask == 0
                || (ctx.pure_subrs_active(state.pure_mask) && ctx.depth < ctx.max_depth),
        );
        rt_ref.main_ic_epoch = ctx.nmjit_main_ic_epoch(registry_ref);
        unsafe {
            rt_ref.set_world_heap(std::ptr::from_mut(&mut *(*ctx_ptr).tagged_heap));
            rt_ref.set_world_ctx(ctx_ptr);
        }
        match res {
            Ok(val) => {
                *out_result = val;
                NmjitCallStatus::Ok
            }
            Err(flow) => {
                state.pending_flow = Some(flow);
                NmjitCallStatus::Signal
            }
        }
    }

    #[cfg(feature = "jit")]
    #[inline(never)]
    fn run_nmjit_dispatch_on_main(
        &mut self,
        dispatch: crate::emacs_core::jit::parallel::NmjitLoopDispatch,
        bc_data: &super::super::bytecode::ByteCodeFunction,
        args: &mut [Value],
        func_value: &mut Value,
    ) -> Option<EvalResult> {
        // Charge the bytecode frame stack budget identically to `Vm::execute`
        // so deep recursion hits GNU's `"Bytecode stack overflow"` before
        // entering native code or resuming mid-body (`R7`).
        let Some(saved_bc_stack_pos) =
            super::super::bytecode::vm::charge_bytecode_frame(self, bc_data.max_stack().get())
        else {
            return Some(Err(signal(
                "error",
                vec![Value::string("Bytecode stack overflow")],
            )));
        };
        if dispatch.is_direct_call_leaf() && self.maybe_quit_hot_ok() {
            let out = self.run_nmjit_leaf_fast_on_main(dispatch, bc_data, args, func_value);
            self.bytecode_stack_position = saved_bc_stack_pos;
            return out;
        }
        #[cfg(test)]
        let test_poll_reloc_active =
            TEST_NMJIT_POLL_RELOC_FUNC.load(std::sync::atomic::Ordering::Relaxed) != 0
                || TEST_NMJIT_POLL_RELOC_ARG0.load(std::sync::atomic::Ordering::Relaxed) != 0;
        #[cfg(not(test))]
        let test_poll_reloc_active = false;
        if (!dispatch.has_direct_calls()
            || self
                .cached_nmjit_era
                .as_deref()
                .is_some_and(|e| e.ring_waiter.is_none()))
            && !test_poll_reloc_active
            && self.maybe_quit_hot_ok()
        {
            let out = self.run_nmjit_fast_on_main(dispatch, bc_data, args, func_value);
            self.bytecode_stack_position = saved_bc_stack_pos;
            return out;
        }
        let entry_specpdl_base = self.specpdl.len();
        let entry_condition_stack_base = self.condition_stack.len();
        let mut bind_stack = super::super::bytecode::vm::BindStack::new();
        let result = self.execute_nmjit_main_dispatch(
            dispatch,
            bc_data,
            args,
            func_value,
            false,
            &mut bind_stack,
        );
        let out = match result {
            NmjitMainRunResult::Returned(val) => {
                self.condition_stack.truncate(entry_condition_stack_base);
                if self.specpdl.len() > entry_specpdl_base {
                    Some(self.unbind_to_with_result(entry_specpdl_base, Ok(val)))
                } else {
                    Some(Ok(val))
                }
            }
            NmjitMainRunResult::Flow(flow) => {
                self.condition_stack.truncate(entry_condition_stack_base);
                if self.specpdl.len() > entry_specpdl_base {
                    Some(self.unbind_to_with_result(entry_specpdl_base, Err(flow)))
                } else {
                    Some(Err(flow))
                }
            }
            NmjitMainRunResult::DeoptAt {
                pc,
                operands,
                handler_depth,
            } => {
                let bc_data = func_value.get_bytecode_data().unwrap_or(bc_data);
                let mut vm = super::super::bytecode::Vm::from_context(self);
                let resumed = vm.run_resumed_frame_latched(
                    bc_data,
                    *func_value,
                    pc,
                    &operands,
                    handler_depth,
                    bind_stack.as_slice(),
                    entry_specpdl_base,
                    entry_condition_stack_base,
                    true,
                );
                Some(resumed)
            }
            NmjitMainRunResult::NonLocalFlowAt {
                operands,
                handler_depth,
                flow,
            } => {
                let bc_data = func_value.get_bytecode_data().unwrap_or(bc_data);
                let mut vm = super::super::bytecode::Vm::from_context(self);
                let resumed = vm.resume_nonlocal_from_native_deopt(
                    bc_data,
                    *func_value,
                    &operands,
                    handler_depth,
                    bind_stack.as_slice(),
                    entry_specpdl_base,
                    entry_condition_stack_base,
                    flow,
                );
                Some(resumed)
            }
            NmjitMainRunResult::EntryFallback | NmjitMainRunResult::RetryAfterQuit => {
                self.condition_stack.truncate(entry_condition_stack_base);
                None
            }
        };
        self.bytecode_stack_position = saved_bc_stack_pos;
        out
    }

    /// Look up or compile and run a Main-side `nmjit` OSR entry at loop header
    /// `(target_pc, self.bc_buf.len() - frame_base)` (`Slice 3.3b`).
    ///
    /// Probes the OSR registry BEFORE copying `bc_buf[frame_base..]` so
    /// `Pending`/`Ineligible` back-edge wraps perform zero heap allocation.
    /// Called ONLY from Main's `Vm::nmjit_osr_transfer` (`!OWNER`).
    #[cfg(feature = "jit")]
    #[cold]
    #[inline(never)]
    pub(crate) fn run_nmjit_osr_on_main(
        &mut self,
        bc_data: &super::super::bytecode::ByteCodeFunction,
        target_pc: usize,
        frame_base: usize,
        func_value: &mut Value,
        bind_stack: &mut super::super::bytecode::vm::BindStack,
    ) -> NmjitOsrMainRun {
        use crate::emacs_core::jit::parallel::NmjitOsrProbe;

        let Some(registry) = self
            .cached_nmjit_era
            .as_deref()
            .map(|era| std::sync::Arc::clone(&era.registry))
        else {
            return NmjitOsrMainRun::NoTransfer;
        };
        let snapshot_len = self.bc_buf.len().saturating_sub(frame_base);
        // Canonical clock, as for the loop guard (`probe_nmjit_on_main`).
        let enqueued_function_epoch = Some((
            self.obarray.function_epoch_word_ptr() as usize,
            self.obarray.canonical_function_epoch(),
        ));
        let dispatch = match registry.lookup_or_compile_osr_on_main(
            bc_data,
            target_pc,
            snapshot_len,
            enqueued_function_epoch,
        ) {
            Ok(NmjitOsrProbe::Compiled(d)) => d,
            Ok(NmjitOsrProbe::Pending) => return NmjitOsrMainRun::Pending,
            Ok(NmjitOsrProbe::Ineligible) | Err(_) => return NmjitOsrMainRun::NoTransfer,
        };
        if snapshot_len != dispatch.nargs()
            || bc_data.constants().len() < dispatch.min_constants_len()
        {
            return NmjitOsrMainRun::NoTransfer;
        }
        let entry_specpdl_base = self.specpdl.len();
        let entry_condition_stack_base = self.condition_stack.len();
        let mut snapshot: Vec<Value> = self.bc_buf[frame_base..].to_vec();
        match self.execute_nmjit_main_dispatch(
            dispatch,
            bc_data,
            &mut snapshot,
            func_value,
            true,
            bind_stack,
        ) {
            NmjitMainRunResult::Returned(val) => {
                self.condition_stack.truncate(entry_condition_stack_base);
                NmjitOsrMainRun::Returned(val)
            }
            NmjitMainRunResult::Flow(flow) => {
                self.condition_stack.truncate(entry_condition_stack_base);
                NmjitOsrMainRun::Flow(flow)
            }
            NmjitMainRunResult::RetryAfterQuit => {
                self.condition_stack.truncate(entry_condition_stack_base);
                NmjitOsrMainRun::Pending
            }
            NmjitMainRunResult::EntryFallback => {
                self.condition_stack.truncate(entry_condition_stack_base);
                NmjitOsrMainRun::NoTransfer
            }
            NmjitMainRunResult::DeoptAt {
                pc,
                operands,
                handler_depth,
            } => {
                let bc_data = func_value.get_bytecode_data().unwrap_or(bc_data);
                let retry_allowed = !registry.is_osr_entry_cached(bc_data, target_pc, snapshot_len);
                NmjitOsrMainRun::DeoptAt {
                    pc,
                    operands,
                    handler_depth,
                    retry_allowed,
                }
            }
            NmjitMainRunResult::NonLocalFlowAt {
                operands,
                handler_depth,
                flow,
            } => {
                let bc_data = func_value.get_bytecode_data().unwrap_or(bc_data);
                let mut vm = super::super::bytecode::Vm::from_context(self);
                match vm.resume_nonlocal_from_native_deopt(
                    bc_data,
                    *func_value,
                    &operands,
                    handler_depth,
                    bind_stack.as_slice(),
                    entry_specpdl_base,
                    entry_condition_stack_base,
                    flow,
                ) {
                    Ok(val) => NmjitOsrMainRun::Returned(val),
                    Err(flow) => NmjitOsrMainRun::Flow(flow),
                }
            }
        }
    }

    #[inline(never)]
    #[doc(hidden)]
    pub fn execute_bytecode_call(
        &mut self,
        bc_data: &super::super::bytecode::ByteCodeFunction,
        args: LispArgVec,
        func_value: Value,
    ) -> EvalResult {
        #[cfg(feature = "jit")]
        {
            let mut args = args;
            let mut func_value = func_value;
            if self.legacy_jit_withdrawn() {
                let mut bc_data = bc_data;
                if let Some(dispatch) = self.probe_nmjit_on_main(bc_data) {
                    if let Some(res) = self.run_nmjit_dispatch_on_main(
                        dispatch,
                        bc_data,
                        &mut args,
                        &mut func_value,
                    ) {
                        return res;
                    }
                    bc_data = func_value.get_bytecode_data().unwrap_or(bc_data);
                }
                let mut vm = super::super::bytecode::Vm::from_context(self);
                return vm.execute_with_func_value(bc_data, args, func_value);
            }
            use crate::emacs_core::jit::cache;
            // Direct entry, as in `dispatch_bytecode_call_from_stack`: an armed
            // slot means this function already tiered up, so the heat
            // dispatcher's threshold/deferral/cap math, the compiled-cache
            // probe inside `try_run_compiled` and `call_consts`' second
            // marshal are all redundant — premarshal once and enter the leaf.
            //
            // This entry is every call that does NOT come off the operand
            // stack: `funcall`/`apply`, and every Rust builtin that calls back
            // into Lisp (`mapcar`, `mapc`, `sort`, process filters, hooks). It
            // had no armed path at all, so a closure called a million times
            // from `mapc` re-ran `dispatch_sized` + the cache probe on every
            // one of them.
            let nargs = args.len();
            if let Some((leaf, nonrest, has_rest)) =
                cache::armed_leaf_for_stack_call(bc_data, nargs)
            {
                crate::emacs_core::jit::stats::record_dispatch(true);
                let ctx_ptr = self as *mut Context;
                let saved_roots = save_scratch_gc_roots();
                push_scratch_gc_root(func_value);
                // `args` is rooted by the caller that built it (the same
                // contract `call_consts` documents), so the elements stay live
                // across the call.
                let native = if !has_rest && nargs == nonrest {
                    // PURE PASS-THROUGH. `Value` is `#[repr(transparent)]` over
                    // `usize`, so a `LispArgVec` IS a contiguous array of
                    // tagged words in exactly the leaf's ABI order — there is
                    // nothing to marshal. Unlike the operand-stack twin, where
                    // the premarshal exists because a nested call's shim can
                    // reallocate `bc_buf` under a pointer into it, this vector
                    // is a local that nothing appends to for the duration of
                    // the call.
                    // SAFETY: `ctx_ptr` is the live `Context`, `leaf` is pinned by the cache/slot, and `bits` holds rooted argument words matching the leaf arity.
                    unsafe {
                        cache::run_armed_leaf(
                            ctx_ptr,
                            bc_data,
                            func_value,
                            leaf,
                            args.as_ptr().cast::<i64>(),
                        )
                    }
                } else {
                    // Normalize to the leaf's ABI exactly as `call_consts`
                    // does: nil-padded for omitted `&optional`, the tail
                    // consed into the `&rest` slot.
                    let nil = neovm_value::value::Value::NIL.bits() as i64;
                    let fixed = nargs.min(nonrest);
                    let mut bits: smallvec::SmallVec<[i64; 8]> = args[..fixed]
                        .iter()
                        .map(|v| v.bits() as i64)
                        .chain(std::iter::repeat_n(nil, nonrest - fixed))
                        .collect();
                    if has_rest {
                        let rest = if nargs > nonrest {
                            self.tagged_heap.list_from_slice(&args[nonrest..nargs])
                        } else {
                            neovm_value::value::Value::NIL
                        };
                        bits.push(rest.bits() as i64);
                    }
                    // SAFETY: `ctx_ptr` is the live `Context`, `leaf` is pinned by the cache/slot, and `bits` holds rooted argument words matching the leaf arity.
                    unsafe {
                        cache::run_armed_leaf(ctx_ptr, bc_data, func_value, leaf, bits.as_ptr())
                    }
                };
                restore_scratch_gc_roots(saved_roots);
                return match native {
                    Ok(Some(b)) => Ok(unsafe {
                        /* SAFETY: real Value word */
                        neovm_value::value::Value::from_bits(b)
                    }),
                    Ok(None) => {
                        crate::emacs_core::jit::note_seam_interp_fallback();
                        let mut vm = super::super::bytecode::Vm::from_context(self);
                        vm.execute_with_func_value(bc_data, args, func_value)
                    }
                    Err(flow) => Err(flow),
                };
            }
            self.execute_bytecode_call_dispatched(bc_data, args, func_value)
        }
        #[cfg(not(feature = "jit"))]
        {
            let mut vm = super::super::bytecode::Vm::from_context(self);
            vm.execute_with_func_value(bc_data, args, func_value)
        }
    }

    /// The tier dispatch of [`Self::execute_bytecode_call`] for a call that did
    /// not take the armed direct entry: interpret, or tier up and run the leaf.
    #[cfg(feature = "jit")]
    #[inline(always)]
    #[doc(hidden)]
    pub fn execute_bytecode_call_dispatched(
        &mut self,
        bc_data: &super::super::bytecode::ByteCodeFunction,
        mut args: LispArgVec,
        mut func_value: Value,
    ) -> EvalResult {
        if self.legacy_jit_withdrawn() {
            let mut bc_data = bc_data;
            if let Some(dispatch) = self.probe_nmjit_on_main(bc_data) {
                if let Some(res) =
                    self.run_nmjit_dispatch_on_main(dispatch, bc_data, &mut args, &mut func_value)
                {
                    return res;
                }
                bc_data = func_value.get_bytecode_data().unwrap_or(bc_data);
            }
            let mut vm = super::super::bytecode::Vm::from_context(self);
            return vm.execute_with_func_value(bc_data, args, func_value);
        }
        use crate::emacs_core::jit::{Plan, cache};
        match bc_data
            .jit_runtime()
            .dispatch_sized(bc_data.executable_ops().len())
        {
            Plan::Interpret => {
                let mut vm = super::super::bytecode::Vm::from_context(self);
                vm.execute_with_func_value(bc_data, args, func_value)
            }
            Plan::Compiled => {
                // Run native code when the body is compilable and the
                // call is valid (arity is checked inside
                // try_run_compiled). Ok(None) — non-compilable body, a
                // deopt (sound to rerun: guards never follow a call),
                // or an arity mismatch — falls back to the Tier-0
                // interpreter; Err propagates a Flow raised by a
                // runtime call inside native code.
                //
                // Root the executing function for the duration: native
                // code references its constants by raw bits, and a
                // runtime call inside (Call/cons) may trigger GC.
                let saved_roots = save_scratch_gc_roots();
                push_scratch_gc_root(func_value);
                let ctx_ptr = self as *mut Context;
                // SAFETY: `ctx_ptr` is this live `Context`; the call runs in
                // this thread under the dormant-Context contract.
                let native = unsafe {
                    crate::emacs_core::jit::try_run_compiled(ctx_ptr, bc_data, func_value, &args)
                };
                // Arm the direct entry once its leaf actually ran, so the
                // next call of this arity skips the dispatcher and the
                // cache probe above — the same hand-off
                // `dispatch_bytecode_call_from_stack` makes.
                if matches!(native, Ok(Some(_))) {
                    // SAFETY: `ctx_ptr` is the live `Context` for this bytecode call and `bc_data` is rooted for the duration of arming.
                    unsafe { cache::arm_leaf_slot(ctx_ptr, bc_data) };
                }
                restore_scratch_gc_roots(saved_roots);
                match native {
                    Ok(Some(bits)) => Ok(unsafe {
                        /* SAFETY: real Value word */
                        neovm_value::value::Value::from_bits(bits)
                    }),
                    Ok(None) => {
                        crate::emacs_core::jit::note_seam_interp_fallback();
                        let mut vm = super::super::bytecode::Vm::from_context(self);
                        vm.execute_with_func_value(bc_data, args, func_value)
                    }
                    Err(flow) => Err(flow),
                }
            }
        }
    }

    /// `(funcall FUNCTION ARG0)` from Rust -- every builtin that calls back
    /// into Lisp with one argument (`mapc`, `mapcar`, `mapcan`, `mapconcat`,
    /// ...). For a byte-code FUNCTION this is [`Self::apply_internal`] and
    /// [`Self::execute_bytecode_call`] folded into one frame over a one-word
    /// argument: the general path built a `LispArgVec` and moved it by value
    /// through three frames (`apply_internal` -> `funcall_general_untraced` ->
    /// `execute_bytecode_call`), which with their prologues was most of the
    /// ~450 instructions `mapc` spent per element around a ~100-instruction
    /// compiled closure (GNU `Ffuncall` -> `funcall_lambda`: ~150).
    ///
    /// The steps and their order are `apply_internal`'s with
    /// `record_backtrace`: quit, depth, backtrace frame, GC safe point,
    /// debug-on-next-call, stack growth, then the call, signal dispatch and
    /// the unwind to the frame.
    #[inline(never)]
    #[doc(hidden)]
    pub fn apply1(&mut self, function: Value, arg0: Value) -> EvalResult {
        self.with_redisplay_lisp_reentry(|ctx| ctx.apply1_no_reentry_guard(function, arg0))
    }

    #[inline(never)]
    pub(crate) fn apply1_no_reentry_guard(&mut self, function: Value, arg0: Value) -> EvalResult {
        debug_assert!(
            !self.quit_requested.is_idle_in_read_char(),
            "apply1 entered while Main is marked idle in read_char (#18052 S4)"
        );
        #[cfg(feature = "jit")]
        if function.veclike_type() == Some(VecLikeType::ByteCode) {
            return self.apply1_bytecode::<true>(function, arg0);
        }
        let mut args = LispArgVec::new();
        args.push(arg0);
        self.apply_no_reentry_guard(function, args)
    }

    /// The byte-code in DESIGNATOR's function cell, when DESIGNATOR is a
    /// canonical bare symbol and no compiler override can shadow that cell:
    /// exactly the case where the generic named call resolves DESIGNATOR to
    /// the cell's value and dispatches it as byte-code. Every other cell
    /// (alias, autoload, macro, void, subr, closure) answers `None`.
    #[inline]
    pub(crate) fn named_bytecode_cell(&self, designator: Value) -> Option<Value> {
        let ValueKind::Symbol(sym_id) = designator.kind() else {
            return None;
        };
        if self.compiler_function_overrides_active()
            || !super::builtins::is_canonical_symbol_id(sym_id)
        {
            return None;
        }
        match self.obarray.function_cell_snapshot(sym_id) {
            neovm_value::symbol::FunctionCellSnapshot::Bound(function)
                if function.veclike_type() == Some(VecLikeType::ByteCode) =>
            {
                Some(function)
            }
            _ => None,
        }
    }

    /// `(funcall DESIGNATOR ARGS...)` for a symbol whose function cell holds
    /// byte-code (`(mapcar #'f l)`, `(apply 'f args)`, a hook function): GNU
    /// `Ffuncall` -> `funcall_general`, one load of the function cell, then
    /// the call. [`Self::apply_internal`]'s prologue in its order, with a
    /// backtrace frame naming DESIGNATOR; then the cell, read after that
    /// prologue as GNU reads it (the debugger and `post-gc-hook` run inside
    /// it and may redefine DESIGNATOR), is entered directly. The generic
    /// path re-resolved the name on every call (canonical check, named-call
    /// cache probe, autoload test, callability snapshot) and dispatched on
    /// the value's kind a second time. A cell that is no longer byte-code
    /// takes that generic path.
    #[inline(never)]
    pub(crate) fn apply_named_bytecode(
        &mut self,
        designator: Value,
        args: LispArgVec,
    ) -> EvalResult {
        self.apply_named_bytecode_inner(designator, args)
    }

    fn apply_named_bytecode_inner(&mut self, designator: Value, args: LispArgVec) -> EvalResult {
        debug_assert!(
            !self.is_native_main_job_forbidding_lisp(),
            "production NativeMainJob must never invoke Lisp functions (#21549 Condition 4)"
        );
        crate::emacs_core::subr::leaf::debug_assert_no_leaf_active!("apply");
        self.maybe_quit_before_gc()?;
        self.enter_interpreted_eval_depth()?;
        let bt_count = self.specpdl.len();
        self.push_backtrace_frame(designator, &args);
        let result = {
            if self.gc_safe_point_exact_should_collect()
                && let Err(flow) = self.gc_collect_from_current_roots_flow()
            {
                self.depth -= 1;
                return self.finish_traced_call(bt_count, Err(flow));
            }
            let entered = match self.take_debug_on_call_arm(DebugOnCallCode::Funcall) {
                Some(arm) => self.do_debug_on_call(arm),
                None => Ok(()),
            };
            match entered {
                Err(flow) => Err(flow),
                Ok(()) => self.maybe_grow_eval_stack(|ctx| {
                    match ctx.named_bytecode_cell(designator) {
                        // As `funcall_general_untraced`: fetched after the
                        // safe point (it may materialize a dump stub).
                        Some(function) => {
                            let bc_data = function.get_bytecode_data().unwrap();
                            ctx.execute_bytecode_call(bc_data, args, function)
                        }
                        None => ctx.funcall_general_untraced(designator, args),
                    }
                }),
            }
        };
        self.depth -= 1;
        self.finish_traced_call(bt_count, result)
    }

    /// For a mapping builtin's callback: when FUNCTION is a canonical symbol
    /// naming its own builtin subr -- the `#'car` shape, nearly every
    /// `mapcar` callback -- that subr, plus the function epoch it stays valid
    /// for. `None` for everything else, which keeps the generic funcall path
    /// (autoloads, special forms, evaluator callables, lambdas, bytecode,
    /// compiler overrides).
    #[inline(never)]
    #[doc(hidden)]
    pub fn resolve_mapped_subr_callee(&mut self, function: Value) -> Option<(Value, u64)> {
        let symbol_mode = self.symbol_mode();
        let sym_id = function.as_symbol_id(symbol_mode)?;
        if self.compiler_function_overrides_active()
            || !super::builtins::is_canonical_symbol_id(sym_id)
        {
            return None;
        }
        let NamedCallTarget::Subr(subr) = self.resolve_named_call_target_by_id(sym_id) else {
            return None;
        };
        let (_, entry) = subr_entry_from_value(subr)?;
        (entry.dispatch_kind == SubrDispatchKind::Builtin)
            .then(|| (subr, self.dispatch_projection().function_epoch()))
    }

    /// `apply1` of DESIGNATOR, a symbol [`Self::resolve_mapped_subr_callee`]
    /// resolved to SUBR at function epoch EPOCH: GNU `Ffuncall`'s protocol
    /// exactly as [`Self::apply_internal`] runs it -- quit check, depth, a
    /// backtrace frame naming the symbol, the GC safe point, debug-on-call,
    /// the stack probe -- around a direct call of the subr, without
    /// re-resolving the name on every element (canonical check, call-cache
    /// probe, target match). The resolution is tested after that prologue,
    /// where GNU reads the function cell: `post-gc-hook` and the debugger
    /// run inside it and may redefine DESIGNATOR.
    #[doc(hidden)]
    pub fn apply1_resolved_subr(
        &mut self,
        designator: Value,
        subr: Value,
        epoch: u64,
        arg0: Value,
    ) -> EvalResult {
        self.maybe_quit_before_gc()?;
        self.enter_interpreted_eval_depth()?;
        let bt_count = self.specpdl.len();
        self.push_backtrace_frame(designator, std::slice::from_ref(&arg0));
        let result = {
            if self.gc_safe_point_exact_should_collect()
                && let Err(flow) = self.gc_collect_from_current_roots_flow()
            {
                self.depth -= 1;
                return self.finish_traced_call(bt_count, Err(flow));
            }
            let entered = match self.take_debug_on_call_arm(DebugOnCallCode::Funcall) {
                Some(arm) => self.do_debug_on_call(arm),
                None => Ok(()),
            };
            match entered {
                Err(flow) => Err(flow),
                Ok(()) => self.maybe_grow_eval_stack(|ctx| {
                    let args = [arg0];
                    if ctx.dispatch_projection().function_epoch() != epoch
                        || ctx.compiler_function_overrides_active()
                    {
                        return ctx
                            .funcall_general_untraced(designator, LispArgVec::from_slice(&args));
                    }
                    // Re-read per call: registration may rewrite a subr's
                    // entry in place.
                    let Some((subr_sym, entry)) = subr_entry_from_value(subr) else {
                        return Err(signal(LispCondition::InvalidFunction, vec![designator]));
                    };
                    ctx.apply_subr_object_with_entry(subr_sym, subr, &args, entry)
                }),
            }
        };
        self.depth -= 1;
        self.finish_traced_call(bt_count, result)
    }

    /// [`Self::apply1_resolved_subr`] for a two-argument call: `sort`'s
    /// predicate, which a sort asks for O(n log n) times under one symbol.
    #[doc(hidden)]
    pub fn apply2_resolved_subr(
        &mut self,
        designator: Value,
        subr: Value,
        epoch: u64,
        arg0: Value,
        arg1: Value,
    ) -> EvalResult {
        self.maybe_quit_before_gc()?;
        self.enter_interpreted_eval_depth()?;
        let bt_count = self.specpdl.len();
        self.push_backtrace_frame(designator, &[arg0, arg1]);
        let result = {
            if self.gc_safe_point_exact_should_collect()
                && let Err(flow) = self.gc_collect_from_current_roots_flow()
            {
                self.depth -= 1;
                return self.finish_traced_call(bt_count, Err(flow));
            }
            let entered = match self.take_debug_on_call_arm(DebugOnCallCode::Funcall) {
                Some(arm) => self.do_debug_on_call(arm),
                None => Ok(()),
            };
            match entered {
                Err(flow) => Err(flow),
                Ok(()) => self.maybe_grow_eval_stack(|ctx| {
                    // A plain array, handed down as a slice: a by-value
                    // `LispArgVec` was copied 16 bytes wide over these two
                    // 8-byte stores (a store-forward block per call).
                    let args = [arg0, arg1];
                    if ctx.dispatch_projection().function_epoch() != epoch
                        || ctx.compiler_function_overrides_active()
                    {
                        return ctx
                            .funcall_general_untraced(designator, LispArgVec::from_slice(&args));
                    }
                    // Re-read per call: registration may rewrite a subr's
                    // entry in place.
                    let Some((subr_sym, entry)) = subr_entry_from_value(subr) else {
                        return Err(signal(LispCondition::InvalidFunction, vec![designator]));
                    };
                    ctx.apply_subr_object_with_entry(subr_sym, subr, &args, entry)
                }),
            }
        };
        self.depth -= 1;
        self.finish_traced_call(bt_count, result)
    }

    /// Called only by a mapping callee resolved while this mutator had no
    /// capture. Private synchronous scopes restore that state after every
    /// prologue hook and callback; other mutators keep their own observations.
    #[cfg(feature = "jit")]
    #[inline(always)]
    #[doc(hidden)]
    pub fn apply1_bytecode_unobserved(&mut self, function: Value, arg0: Value) -> EvalResult {
        debug_assert!(!neovm_value::tagged::collection_reads::is_active());
        self.apply1_bytecode::<false>(function, arg0)
    }

    #[cfg(feature = "jit")]
    #[doc(hidden)]
    pub fn apply1_bytecode<const OBSERVED: bool>(
        &mut self,
        function: Value,
        arg0: Value,
    ) -> EvalResult {
        if !self.attention_clear(super::AttentionMask::CALLBACK_ENTRY) {
            self.apply1_bytecode_entry_slow(function)?;
        }
        self.enter_interpreted_eval_depth()?;
        let bt_count = self.specpdl.len();
        self.push_backtrace_frame(function, std::slice::from_ref(&arg0));
        let result = {
            if self.gc_safe_point_exact_should_collect()
                && let Err(flow) = self.gc_collect_from_current_roots_flow()
            {
                self.depth -= 1;
                return self.finish_traced_call(bt_count, Err(flow));
            }
            let entered = match self.take_debug_on_call_arm(DebugOnCallCode::Funcall) {
                Some(arm) => self.do_debug_on_call(arm),
                None => Ok(()),
            };
            match entered {
                Err(flow) => Err(flow),
                // `maybe_grow_eval_stack`'s test, made here so the common
                // depth calls the leaf directly: through the stack-growth
                // closure, which LLVM kept out of line, every call from a
                // mapping builtin paid its frame (elb map-closure: 5M calls).
                Ok(())
                    if self.depth < STACK_GROWTH_PROBE_START_DEPTH
                        || !self.depth.is_multiple_of(STACK_GROWTH_PROBE_INTERVAL) =>
                {
                    // As `funcall_general_untraced`: fetched after the safe
                    // point (it may materialize a dump stub).
                    let bc_data = if OBSERVED {
                        function.get_bytecode_data()
                    } else {
                        function.get_bytecode_data_unobserved()
                    }
                    .unwrap();
                    self.execute_bytecode_call_1(bc_data, arg0, function)
                }
                Ok(()) => self.apply1_bytecode_probing_stack::<OBSERVED>(function, arg0),
            }
        };
        self.depth -= 1;
        self.finish_traced_call(bt_count, result)
    }

    /// Census and quit share the callback's existing attention test. Keep
    /// the diagnostic call edge out of the hot body: even a disabled census
    /// used to add ten instructions per mapped callback through spills.
    #[cfg(feature = "jit")]
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub fn apply1_bytecode_entry_slow(&mut self, function: Value) -> Result<(), Flow> {
        crate::emacs_core::jit::stats::inline_census::note_callback(function);
        self.maybe_quit_before_gc()
    }

    /// [`Self::apply1_bytecode`]'s call at a depth that probes the native
    /// stack, where it may grow.
    #[cfg(feature = "jit")]
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub fn apply1_bytecode_probing_stack<const OBSERVED: bool>(
        &mut self,
        function: Value,
        arg0: Value,
    ) -> EvalResult {
        self.maybe_grow_eval_stack(|ctx| {
            let bc_data = if OBSERVED {
                function.get_bytecode_data()
            } else {
                function.get_bytecode_data_unobserved()
            }
            .unwrap();
            ctx.execute_bytecode_call_1(bc_data, arg0, function)
        })
    }

    /// [`Self::execute_bytecode_call`] for one argument held in a local: the
    /// armed entry reads it in place (the backtrace frame roots it), and a
    /// leaf taking `&optional`/`&rest` gets it marshaled exactly as there.
    #[cfg(feature = "jit")]
    #[inline(always)]
    #[doc(hidden)]
    pub fn execute_bytecode_call_1(
        &mut self,
        bc_data: &super::super::bytecode::ByteCodeFunction,
        mut arg0: Value,
        mut func_value: Value,
    ) -> EvalResult {
        if self.legacy_jit_withdrawn() {
            let mut bc_data = bc_data;
            if let Some(dispatch) = self.probe_nmjit_on_main(bc_data) {
                let mut one = [arg0];
                if let Some(res) =
                    self.run_nmjit_dispatch_on_main(dispatch, bc_data, &mut one, &mut func_value)
                {
                    return res;
                }
                arg0 = one[0];
                bc_data = func_value.get_bytecode_data().unwrap_or(bc_data);
            }
            let mut args = LispArgVec::new();
            args.push(arg0);
            let mut vm = super::super::bytecode::Vm::from_context(self);
            return vm.execute_with_func_value(bc_data, args, func_value);
        }
        use crate::emacs_core::jit::cache;
        if let Some((leaf, nonrest, has_rest)) = cache::armed_leaf_for_stack_call(bc_data, 1) {
            crate::emacs_core::jit::stats::record_dispatch(true);
            let ctx_ptr = self as *mut Context;
            // No scratch root for the callee or the argument: the caller's
            // backtrace frame, pushed just before, roots both. The depth is
            // for the error path (below).
            let saved_roots = save_scratch_gc_roots();
            let native = if !has_rest && nonrest == 1 {
                // `Value` is `#[repr(transparent)]` over a word: the local IS
                // a one-element argument array in the leaf's ABI.
                // SAFETY: `ctx_ptr` is the live `Context`, `leaf` is pinned by the cache/slot, and `bits` holds rooted argument words matching the leaf arity.
                unsafe {
                    cache::run_armed_leaf(
                        ctx_ptr,
                        bc_data,
                        func_value,
                        leaf,
                        std::ptr::from_ref(&arg0).cast::<i64>(),
                    )
                }
            } else {
                let nil = Value::NIL.bits() as i64;
                let fixed = nonrest.min(1);
                let mut bits: smallvec::SmallVec<[i64; 8]> = std::iter::once(arg0.bits() as i64)
                    .take(fixed)
                    .chain(std::iter::repeat_n(nil, nonrest - fixed))
                    .collect();
                if has_rest {
                    let rest = if nonrest == 0 {
                        self.tagged_heap
                            .list_from_slice(std::slice::from_ref(&arg0))
                    } else {
                        Value::NIL
                    };
                    bits.push(rest.bits() as i64);
                }
                // SAFETY: `ctx_ptr` is the live `Context`, `leaf` is pinned by the cache/slot, and `bits` holds rooted argument words matching the leaf arity.
                unsafe { cache::run_armed_leaf(ctx_ptr, bc_data, func_value, leaf, bits.as_ptr()) }
            };
            return match native {
                Ok(Some(b)) => Ok(unsafe {
                    /* SAFETY: real Value word */
                    Value::from_bits(b)
                }),
                Ok(None) => {
                    crate::emacs_core::jit::note_seam_interp_fallback();
                    let mut args = LispArgVec::new();
                    args.push(arg0);
                    let mut vm = super::super::bytecode::Vm::from_context(self);
                    vm.execute_with_func_value(bc_data, args, func_value)
                }
                Err(flow) => {
                    // A shim panic contained in a direct-call leaf that
                    // published no leaf bases arms no root sweep; its dead
                    // scratch-root pushes end here, as the scope did.
                    restore_failed_callback_roots(saved_roots);
                    Err(flow)
                }
            };
        }
        let mut args = LispArgVec::new();
        args.push(arg0);
        self.execute_bytecode_call_dispatched(bc_data, args, func_value)
    }

    /// A direct bytecode callback with two arguments, using `apply_internal`'s
    /// quit, depth, frame, collection, debugger and unwind protocol. The local
    /// argument array is passed directly to an armed leaf; it is never moved
    /// through the generic by-value `LispArgVec` dispatch chain.
    #[cfg(feature = "jit")]
    #[inline]
    #[doc(hidden)]
    pub fn apply2_bytecode(&mut self, function: Value, arg0: Value, arg1: Value) -> EvalResult {
        self.apply2_bytecode_impl::<true>(function, arg0, arg1)
    }

    /// As the one-argument mapping entry, selected only while this mutator
    /// has no capture. Synchronous hooks restore their own capture scopes
    /// before returning; the selection carries no state between mutators.
    #[cfg(feature = "jit")]
    #[inline]
    #[doc(hidden)]
    pub fn apply2_bytecode_unobserved(
        &mut self,
        function: Value,
        arg0: Value,
        arg1: Value,
    ) -> EvalResult {
        debug_assert!(!neovm_value::tagged::collection_reads::is_active());
        self.apply2_bytecode_impl::<false>(function, arg0, arg1)
    }

    #[cfg(feature = "jit")]
    #[inline]
    #[doc(hidden)]
    pub fn apply2_bytecode_impl<const OBSERVED: bool>(
        &mut self,
        function: Value,
        arg0: Value,
        arg1: Value,
    ) -> EvalResult {
        if !self.attention_clear(super::AttentionMask::CALLBACK_ENTRY) {
            self.apply1_bytecode_entry_slow(function)?;
        }
        self.enter_interpreted_eval_depth()?;
        let bt_count = self.specpdl.len();
        let args = [arg0, arg1];
        self.push_backtrace_frame(function, &args);
        let result = {
            if self.gc_safe_point_exact_should_collect()
                && let Err(flow) = self.gc_collect_from_current_roots_flow()
            {
                self.depth -= 1;
                return self.finish_traced_call(bt_count, Err(flow));
            }
            let entered = match self.take_debug_on_call_arm(DebugOnCallCode::Funcall) {
                Some(arm) => self.do_debug_on_call(arm),
                None => Ok(()),
            };
            match entered {
                Err(flow) => Err(flow),
                Ok(())
                    if self.depth < STACK_GROWTH_PROBE_START_DEPTH
                        || !self.depth.is_multiple_of(STACK_GROWTH_PROBE_INTERVAL) =>
                {
                    let bc_data = if OBSERVED {
                        function.get_bytecode_data()
                    } else {
                        function.get_bytecode_data_unobserved()
                    }
                    .expect("a selected bytecode callback");
                    self.execute_bytecode_call_2(bc_data, &args, function)
                }
                Ok(()) => self.apply2_bytecode_probing_stack::<OBSERVED>(function, &args),
            }
        };
        self.depth -= 1;
        self.finish_traced_call(bt_count, result)
    }

    #[cfg(feature = "jit")]
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub fn apply2_bytecode_probing_stack<const OBSERVED: bool>(
        &mut self,
        function: Value,
        args: &[Value; 2],
    ) -> EvalResult {
        self.maybe_grow_eval_stack(|ctx| {
            let bc_data = if OBSERVED {
                function.get_bytecode_data()
            } else {
                function.get_bytecode_data_unobserved()
            }
            .expect("a selected bytecode callback");
            ctx.execute_bytecode_call_2(bc_data, args, function)
        })
    }

    /// A two-word argument array owned by the calling callback activation.
    /// The caller roots FUNCTION and both arguments for the entire call,
    /// through its backtrace frame or an enclosing root scope. As with
    /// `execute_bytecode_call_1`, normalize optional/rest slots only when the
    /// armed leaf needs them, and retain the ordinary dispatcher for cold,
    /// invalid-arity and non-compilable bodies.
    #[cfg(feature = "jit")]
    #[inline(always)]
    #[doc(hidden)]
    pub fn execute_bytecode_call_2(
        &mut self,
        bc_data: &super::super::bytecode::ByteCodeFunction,
        args: &[Value; 2],
        mut function: Value,
    ) -> EvalResult {
        if self.legacy_jit_withdrawn() {
            let mut bc_data = bc_data;
            let mut two = *args;
            if let Some(dispatch) = self.probe_nmjit_on_main(bc_data) {
                if let Some(res) =
                    self.run_nmjit_dispatch_on_main(dispatch, bc_data, &mut two, &mut function)
                {
                    return res;
                }
                bc_data = function.get_bytecode_data().unwrap_or(bc_data);
            }
            let mut vm = super::super::bytecode::Vm::from_context(self);
            return vm.execute_with_func_value(bc_data, LispArgVec::from_slice(&two), function);
        }
        use crate::emacs_core::jit::cache;
        if let Some((leaf, nonrest, has_rest)) = cache::armed_leaf_for_stack_call(bc_data, 2) {
            crate::emacs_core::jit::stats::record_dispatch(true);
            let ctx_ptr = self as *mut Context;
            let saved_roots = save_scratch_gc_roots();
            let native = if !has_rest && nonrest == 2 {
                // SAFETY: `ctx_ptr` is the live `Context`, `leaf` is pinned by the cache/slot, and `bits` holds rooted argument words matching the leaf arity.
                unsafe {
                    cache::run_armed_leaf(
                        ctx_ptr,
                        bc_data,
                        function,
                        leaf,
                        args.as_ptr().cast::<i64>(),
                    )
                }
            } else {
                let fixed = nonrest.min(2);
                let nil = Value::NIL.bits() as i64;
                let mut bits: smallvec::SmallVec<[i64; 8]> = args[..fixed]
                    .iter()
                    .map(|value| value.bits() as i64)
                    .chain(std::iter::repeat_n(nil, nonrest - fixed))
                    .collect();
                if has_rest {
                    let rest = if nonrest < 2 {
                        self.tagged_heap.list_from_slice(&args[nonrest..])
                    } else {
                        Value::NIL
                    };
                    bits.push(rest.bits() as i64);
                }
                // SAFETY: `ctx_ptr` is the live `Context`, `leaf` is pinned by the cache/slot, and `bits` holds rooted argument words matching the leaf arity.
                unsafe { cache::run_armed_leaf(ctx_ptr, bc_data, function, leaf, bits.as_ptr()) }
            };
            return match native {
                Ok(Some(bits)) => Ok(unsafe {
                    /* SAFETY: real Value word */
                    Value::from_bits(bits)
                }),
                Ok(None) => {
                    crate::emacs_core::jit::note_seam_interp_fallback();
                    let mut vm = super::super::bytecode::Vm::from_context(self);
                    vm.execute_with_func_value(bc_data, LispArgVec::from_slice(args), function)
                }
                Err(flow) => {
                    restore_failed_callback_roots(saved_roots);
                    Err(flow)
                }
            };
        }
        self.execute_bytecode_call_dispatched(bc_data, LispArgVec::from_slice(args), function)
    }

    /// [`Context::execute_bytecode_call`] for arguments that already live on
    /// the GC-traced `bc_buf` at `[args_start, args_start + nargs)` — the
    /// VM's hot bytecode→bytecode path. The interpreter tier runs directly
    /// from the stack span (no `LispArgVec`); the compiled tier materializes
    /// one owned copy for `try_run_compiled` (native code may hold `args_ptr`
    /// across `bc_buf` reallocations, so it must not point into the Vec),
    /// which is amortized by the native run it precedes.
    #[doc(hidden)]
    pub fn execute_bytecode_call_from_stack(
        &mut self,
        bc_data: &super::super::bytecode::ByteCodeFunction,
        args_start: usize,
        nargs: usize,
        mut func_value: Value,
    ) -> EvalResult {
        match self.dispatch_bytecode_call_from_stack(bc_data, args_start, nargs, &mut func_value) {
            BytecodeStackCallDispatch::Interpret => {
                let mut vm = super::super::bytecode::Vm::from_context(self);
                vm.execute_from_stack_args(bc_data, args_start, nargs, func_value)
            }
            BytecodeStackCallDispatch::InterpretRelocated => {
                let bc_data = func_value.get_bytecode_data().unwrap_or(bc_data);
                let mut vm = super::super::bytecode::Vm::from_context(self);
                vm.execute_from_stack_args(bc_data, args_start, nargs, func_value)
            }
            BytecodeStackCallDispatch::Complete(result) => result,
        }
    }

    /// Consult the tier dispatcher once without recursively entering Tier 0.
    ///
    /// This is the typed seam used by the bytecode interpreter's iterative
    /// `Bcall` transition.  `Interpret` means the caller must install a Tier-0
    /// frame (using the GC-updated `*func_value`); `Complete` means native code
    /// either returned or raised a flow.
    #[inline(never)]
    #[doc(hidden)]
    pub fn dispatch_bytecode_call_from_stack(
        &mut self,
        bc_data: &super::super::bytecode::ByteCodeFunction,
        args_start: usize,
        nargs: usize,
        func_value: &mut Value,
    ) -> BytecodeStackCallDispatch {
        #[cfg(feature = "jit")]
        {
            if self.legacy_jit_withdrawn() {
                if nargs <= 16
                    && let Some(dispatch) = self.probe_nmjit_on_main(bc_data)
                {
                    let mut staged = [Value::NIL; 16];
                    staged[..nargs].copy_from_slice(&self.bc_buf[args_start..args_start + nargs]);
                    let res = self.run_nmjit_dispatch_on_main(
                        dispatch,
                        bc_data,
                        &mut staged[..nargs],
                        func_value,
                    );
                    if let Some(res) = res {
                        return BytecodeStackCallDispatch::Complete(res);
                    }
                    self.bc_buf[args_start..args_start + nargs].copy_from_slice(&staged[..nargs]);
                    return BytecodeStackCallDispatch::InterpretRelocated;
                }
                return BytecodeStackCallDispatch::Interpret;
            }
            let func_value = *func_value;
            use crate::emacs_core::jit::{Plan, cache};
            let ctx_ptr = self as *mut Context;
            // Direct entry first (slice C1): an armed slot means this function
            // already tiered up, so the heat dispatcher's threshold/deferral/cap
            // math is redundant — the slot check advances the heat itself. The
            // args go straight from the operand stack into the leaf's
            // premarshaled ABI: nil-padded for omitted optionals, the tail
            // consed into the `&rest` list.
            if let Some((leaf, nonrest, has_rest)) =
                cache::armed_leaf_for_stack_call(bc_data, nargs)
            {
                crate::emacs_core::jit::stats::record_dispatch(true);
                let saved_roots = save_scratch_gc_roots();
                push_scratch_gc_root(func_value);
                let nil = Value::NIL.bits() as i64;
                let fixed = nargs.min(nonrest);
                // Fill the leaf ABI slots directly: the common arities need
                // no growable vector, and the fallback keeps larger formal
                // lists working.
                let slot_count = nonrest + usize::from(has_rest);
                let mut stack_bits = [0i64; 9];
                let mut heap_bits: smallvec::SmallVec<[i64; 8]>;
                let bits: &mut [i64] = if slot_count <= stack_bits.len() {
                    &mut stack_bits[..slot_count]
                } else {
                    heap_bits = std::iter::repeat_n(0i64, slot_count).collect();
                    &mut heap_bits[..]
                };
                for (slot, value) in bits[..fixed]
                    .iter_mut()
                    .zip(&self.bc_buf[args_start..args_start + fixed])
                {
                    *slot = value.bits() as i64;
                }
                bits[fixed..nonrest].fill(nil);
                if has_rest {
                    // Consed after the fixed slots are read; nothing allocates
                    // between here and the leaf's prologue, which roots it (the
                    // operand-stack args stay rooted on bc_buf meanwhile).
                    let rest = if nargs > nonrest {
                        self.tagged_heap
                            .list_from_slice(&self.bc_buf[args_start + nonrest..args_start + nargs])
                    } else {
                        Value::NIL
                    };
                    bits[nonrest] = rest.bits() as i64;
                }
                // SAFETY: `ctx_ptr` is the live `Context`, `leaf` is pinned by the cache/slot, and `bits` holds rooted argument words matching the leaf arity.
                let native = unsafe {
                    cache::run_armed_leaf(ctx_ptr, bc_data, func_value, leaf, bits.as_ptr())
                };
                restore_scratch_gc_roots(saved_roots);
                return Self::stack_call_dispatch_from_native(native);
            }
            match bc_data
                .jit_runtime()
                .dispatch_sized(bc_data.executable_ops().len())
            {
                Plan::Interpret => BytecodeStackCallDispatch::Interpret,
                Plan::Compiled => {
                    // Tier-up entry: compiles / loads AOT / defers / re-tiers,
                    // and arms the slot once its leaf ran.
                    let saved_roots = save_scratch_gc_roots();
                    push_scratch_gc_root(func_value);
                    let args = LispArgVec::from_slice(&self.bc_buf[args_start..args_start + nargs]);
                    // SAFETY: `ctx_ptr` is this live `Context`; the call runs
                    // in this thread under the dormant-Context contract.
                    let native = unsafe {
                        crate::emacs_core::jit::try_run_compiled(
                            ctx_ptr, bc_data, func_value, &args,
                        )
                    };
                    if matches!(native, Ok(Some(_))) {
                        // SAFETY: `ctx_ptr` is the live `Context` for this bytecode call and `bc_data` is rooted for the duration of arming.
                        unsafe { cache::arm_leaf_slot(ctx_ptr, bc_data) };
                    }
                    restore_scratch_gc_roots(saved_roots);
                    Self::stack_call_dispatch_from_native(native)
                }
            }
        }
        #[cfg(not(feature = "jit"))]
        {
            let _ = (bc_data, args_start, nargs, func_value);
            BytecodeStackCallDispatch::Interpret
        }
    }

    /// `Ok(Some(bits))` = the leaf produced a value; `Ok(None)` = run the
    /// bytecode in the interpreter instead; `Err` = a non-local exit.
    #[cfg(feature = "jit")]
    #[inline]
    #[doc(hidden)]
    pub fn stack_call_dispatch_from_native(
        native: Result<Option<usize>, Flow>,
    ) -> BytecodeStackCallDispatch {
        match native {
            Ok(Some(bits)) => BytecodeStackCallDispatch::Complete(Ok(unsafe {
                /* SAFETY: real Value word */
                neovm_value::value::Value::from_bits(bits)
            })),
            Ok(None) => {
                crate::emacs_core::jit::note_seam_interp_fallback();
                BytecodeStackCallDispatch::Interpret
            }
            Err(flow) => BytecodeStackCallDispatch::Complete(Err(flow)),
        }
    }

    #[doc(hidden)]
    pub fn funcall_general_untraced(
        &mut self,
        function: Value,
        args: impl Into<LispArgVec>,
    ) -> EvalResult {
        self.funcall_general_with_root(CallableRoot::Specpdl, function, args)
    }

    /// [`Self::funcall_general_untraced`] for a callable the caller holds in
    /// a GC-traced carrier; lambda, macro and cons-lambda callees skip the
    /// specpdl `GcRoot` and run through [`Self::apply_lambda`].
    #[doc(hidden)]
    pub fn funcall_general_with_root(
        &mut self,
        root: CallableRoot<'_>,
        function: Value,
        args: impl Into<LispArgVec>,
    ) -> EvalResult {
        let args = args.into();
        self.funcall_general_with_root_inner(root, function, args)
    }

    fn funcall_general_with_root_inner(
        &mut self,
        root: CallableRoot<'_>,
        function: Value,
        args: LispArgVec,
    ) -> EvalResult {
        match function.kind() {
            ValueKind::Veclike(VecLikeType::ByteCode) => {
                // get_bytecode_data returns a reference into the GC-managed
                // ByteCodeObj.  GNU's bytecode interpreter executes from the
                // function struct in place, never copying.  Don't clone here
                // either — bytecode functions can have thousands of ops, and
                // cloning per call dominated debug-build batch-byte-compile
                // runtime.
                let bc_data = function.get_bytecode_data().unwrap();
                self.execute_bytecode_call(bc_data, args, function)
            }
            ValueKind::Veclike(VecLikeType::Lambda) => self.apply_lambda(root, function, args),
            ValueKind::Veclike(VecLikeType::Macro) => self.apply_lambda(root, function, args),
            ValueKind::Subr(_) => self.apply_subr_object(function, args, true),
            ValueKind::Veclike(VecLikeType::Subr) => self.apply_subr_object(function, args, true),
            ValueKind::Veclike(VecLikeType::ModuleFunction) => {
                self.apply_module_function(function, args)
            }
            ValueKind::Symbol(id) => self.apply_symbol_callable_untraced(id, args, true),
            ValueKind::T => self.apply_symbol_callable_untraced(intern("t"), args, true),
            ValueKind::Nil => Err(signal(
                LispCondition::VoidFunction,
                vec![Value::symbol("nil")],
            )),
            _ if function.is_symbol_with_pos() => {
                // GNU eval.c:3153 projects symbols only under live SYMBOLP policy.
                // Preserve the original function operand when the wrapper is disabled.
                let Some(symbol) = function.as_symbol_id(self.symbol_mode()) else {
                    return Err(signal(LispCondition::InvalidFunction, vec![function]));
                };
                // A named function cell can stop owning this wrapper during
                // autoload or Lisp execution. Retain original_fun until any
                // replacement signal has pinned its payload.
                let root_scope = self.save_specpdl_roots();
                self.push_specpdl_root(function);
                let canonical = Value::from_sym_id(symbol);
                // Resolution failures name GNU original_fun. Snapshot before
                // execution: a valid callee can redefine its own cell and then
                // deliberately signal either of these conditions.
                let callable_before = if canonical.is_t() || canonical.is_nil() {
                    // The shared classifier treats these as constants, while
                    // enabled nonnil wrappers enter GNU's function-cell lookup.
                    Some(
                        self.obarray
                            .symbol_function_id(symbol)
                            .is_some_and(|cell| self.function_value_is_callable(&cell)),
                    )
                } else {
                    self.callable_before_call_snapshot(&canonical)
                };
                // This wrapper is physically nonnil even when XSYMBOL is nil.
                // Keep the bare Nil arm's void-function behavior separate.
                let result = self.apply_symbol_callable_untraced(symbol, args, true);
                let result = match result.kinded_ref() {
                    Err(FlowRef::Signal(sig))
                        if (sig.symbol == invalid_function_symbol()
                            || sig.symbol == intern("void-function"))
                            && !sig.data.first().is_some_and(|operand| operand.is_subr())
                            && !callable_before
                                .unwrap_or_else(|| self.function_value_is_callable(&canonical)) =>
                    {
                        let condition = if sig.symbol == invalid_function_symbol() {
                            LispCondition::InvalidFunction
                        } else {
                            LispCondition::VoidFunction
                        };
                        Err(signal(condition, vec![function]))
                    }
                    _ => result,
                };
                self.restore_specpdl_roots(root_scope);
                result
            }
            ValueKind::Cons => {
                if super::super::autoload::is_autoload_value(&function, self.symbol_mode()) {
                    Err(signal(
                        LispCondition::WrongTypeArgument,
                        vec![Value::symbol("symbolp"), function],
                    ))
                } else if cons_head_symbol_id(&function, self.symbol_mode())
                    == Some(lambda_symbol())
                {
                    self.apply_lambda(root, function, args)
                } else {
                    Err(signal(LispCondition::InvalidFunction, vec![function]))
                }
            }
            _ => Err(signal(LispCondition::InvalidFunction, vec![function])),
        }
    }

    /// Convert a `(lambda ...)` or `(closure ...)` cons cell into a
    /// `Value::Lambda`.  This mirrors GNU Emacs's `funcall_lambda` which
    /// handles both forms.  Used by both the interpreter and the bytecode VM.
    #[doc(hidden)]
    pub fn instantiate_callable_cons_form(&mut self, function: Value) -> EvalResult {
        let symbol_mode = self.symbol_mode();
        if !function.is_cons() {
            return Err(signal(LispCondition::InvalidFunction, vec![function]));
        }
        if list_length(&function).is_none() {
            return Err(signal(LispCondition::InvalidFunction, vec![function]));
        }

        // Unwrap symbol-with-pos on the car so (lambda ...) / (closure ...)
        // forms with position-wrapped heads are recognized.
        let head_val = self.unwrap_symbol(function.cons_car());
        let Some(head_id) = head_val.as_symbol_id(symbol_mode) else {
            return Err(signal(LispCondition::InvalidFunction, vec![function]));
        };
        let mut tail = function.cons_cdr();

        let (env_value, params_value, is_lambda) = if head_id == lambda_symbol() {
            if !tail.is_cons() {
                return Err(signal(LispCondition::InvalidFunction, vec![function]));
            }
            let params_value = tail.cons_car();
            tail = tail.cons_cdr();
            // Mirrors GNU eval_sub lambda handling: a lambda gets
            // a lexical closure env only when
            // Vinternal_interpreter_environment is non-nil (i.e.
            // lexical mode is active). We use self.lexenv as the
            // single source of truth, matching GNU.
            let env_value = if !self.lexenv.is_nil() {
                self.lexenv
            } else {
                Value::NIL
            };
            (env_value, params_value, true)
        } else if head_id == closure_symbol() {
            if !tail.is_cons() {
                return Err(signal(LispCondition::InvalidFunction, vec![function]));
            }
            let env_value = tail.cons_car();
            tail = tail.cons_cdr();
            if !tail.is_cons() {
                return Err(signal(LispCondition::InvalidFunction, vec![function]));
            }
            let params_value = tail.cons_car();
            tail = tail.cons_cdr();
            (env_value, params_value, false)
        } else {
            return Err(signal(LispCondition::InvalidFunction, vec![function]));
        };

        let specpdl_root_scope = self.save_specpdl_roots();
        self.push_specpdl_root(function);

        let docstring_value = if tail.is_cons() {
            let value = tail.cons_car();
            let rest = tail.cons_cdr();
            if value.is_string() && !rest.is_nil() {
                tail = rest;
                value
            } else {
                Value::NIL
            }
        } else {
            Value::NIL
        };

        let mut doc_form_value = Value::NIL;
        if tail.is_cons() {
            let item = tail.cons_car();
            if let Some(doc_form) = self.eval_dynamic_documentation_value(item)? {
                doc_form_value = doc_form;
                tail = tail.cons_cdr();
            }
        }

        while tail.is_cons() {
            let item = tail.cons_car();
            if !item.is_cons()
                || item.cons_car().as_symbol_id(symbol_mode) != Some(declare_symbol())
                || list_length(&item).is_none()
            {
                break;
            }
            tail = tail.cons_cdr();
        }

        let iform_value = if tail.is_cons() {
            let item = tail.cons_car();
            if item.is_cons()
                && item.cons_car().as_symbol_id(symbol_mode) == Some(interactive_symbol_id())
            {
                tail = tail.cons_cdr();
                item
            } else {
                Value::NIL
            }
        } else {
            Value::NIL
        };

        let body_value = if tail.is_nil() {
            Value::list(vec![Value::NIL])
        } else {
            tail
        };
        let closure_doc_value = if !doc_form_value.is_nil() {
            doc_form_value
        } else {
            docstring_value
        };

        self.push_specpdl_root(params_value);
        self.push_specpdl_root(body_value);
        self.push_specpdl_root(env_value);
        self.push_specpdl_root(closure_doc_value);
        self.push_specpdl_root(iform_value);

        let result = if is_lambda {
            self.make_interpreted_closure_with_value_runtime_hook(
                function,
                params_value,
                body_value,
                env_value,
                closure_doc_value,
                iform_value,
            )
        } else {
            builtins::symbols::make_interpreted_closure_from_parts(
                &params_value,
                &body_value,
                &env_value,
                Some(&closure_doc_value),
                Some(&iform_value),
            )
        };
        self.restore_specpdl_roots(specpdl_root_scope);
        result
    }

    /// GNU funcall_subr (eval.c:3266-3280) pre-checks arity and
    /// signals `(wrong-number-of-arguments #<subr NAME> NUMARGS)`
    /// with the SUBR value. Call this before dispatching to a
    /// builtin so the check matches GNU's `funcall_subr` exactly
    /// and we never depend on the builtin's expect_args helper
    /// (which would emit `Value::symbol(name)` instead of the
    /// subr value).
    ///
    /// Returns `Some(Flow::Signal)` on arity mismatch, `None` when
    /// the arity is acceptable or the subr has no explicit arity
    /// registered (opt-out).
    #[inline]
    #[doc(hidden)]
    pub fn check_funcall_subr_arity_value(&self, function: Value, nargs: usize) -> Option<Flow> {
        let (_, entry) = subr_entry_from_value(function)?;
        let min = entry.min_args as usize;
        let max = entry.max_args.map(|m| m as usize);
        // Opt-out: a subr registered with (0, None) has declared
        // "I do my own arity check". Keep the legacy behaviour for
        // those until each one is migrated explicitly.
        if min == 0 && max.is_none() {
            return None;
        }
        let arity_bad = nargs < min || max.is_some_and(|m| nargs > m);
        if arity_bad {
            Some(signal(
                LispCondition::WrongNumberOfArguments,
                vec![function, Value::fixnum(nargs as i64)],
            ))
        } else {
            None
        }
    }

    #[inline]
    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    #[doc(hidden)]
    pub fn check_funcall_subr_arity(&self, sym_id: SymId, nargs: usize) -> Option<Flow> {
        self.check_funcall_subr_arity_value(
            <Value as SubrValueExt>::subr_from_sym_id(sym_id),
            nargs,
        )
    }

    #[doc(hidden)]
    pub fn dispatch_subr_value_internal(
        &mut self,
        function: Value,
        args: &[Value],
        wrong_arity_callee: Value,
    ) -> Option<EvalResult> {
        let (_, entry) = subr_entry_from_value(function)?;
        self.dispatch_subr_entry_internal(entry, args, wrong_arity_callee)
    }

    #[doc(hidden)]
    pub fn dispatch_subr_entry_internal(
        &mut self,
        entry: SubrEntry,
        args: &[Value],
        wrong_arity_callee: Value,
    ) -> Option<EvalResult> {
        let func = entry.function?;
        let nargs = args.len();
        if (nargs as u16) < entry.min_args {
            return Some(Err(signal(
                LispCondition::WrongNumberOfArguments,
                vec![wrong_arity_callee, Value::fixnum(nargs as i64)],
            )));
        }
        if let Some(max) = entry.max_args
            && nargs as u16 > max
        {
            return Some(Err(signal(
                LispCondition::WrongNumberOfArguments,
                vec![wrong_arity_callee, Value::fixnum(nargs as i64)],
            )));
        }
        Some(self.dispatch_subr_func_unchecked(func, entry.max_args, args))
    }

    #[inline]
    #[doc(hidden)]
    pub fn dispatch_subr_entry_unchecked(
        &mut self,
        entry: SubrEntry,
        args: &[Value],
    ) -> Option<EvalResult> {
        let func = entry.function?;
        Some(self.dispatch_subr_func_unchecked(func, entry.max_args, args))
    }

    #[inline]
    #[doc(hidden)]
    pub fn subr_entry_uses_fixed_value_call(entry: SubrEntry) -> bool {
        entry.dispatch_kind == SubrDispatchKind::Builtin
            && matches!(
                entry.function,
                Some(
                    SubrFn::A0(_)
                        | SubrFn::A1(_)
                        | SubrFn::A2(_)
                        | SubrFn::A3(_)
                        | SubrFn::A4(_)
                        | SubrFn::A5(_)
                        | SubrFn::A6(_)
                        | SubrFn::A7(_)
                        | SubrFn::A8(_),
                )
            )
    }

    /// Call a builtin's native FUNCTION for a frame whose arguments lie on
    /// the VM operand stack at `args_start`: a fixed-arity function reads
    /// them there, missing optionals as nil (GNU `eval_sub` fills `argvals`
    /// with `Qnil` up to `maxargs`); a `&rest` one gets them as a slice or a
    /// vector.  Out of line: the interpreter's dispatcher calls it for every
    /// builtin shape.
    #[inline(never)]
    #[doc(hidden)]
    pub fn dispatch_subr_fn_from_bc_stack(
        &mut self,
        function: crate::emacs_core::eval::subr_abi::SubrFn,
        args_start: usize,
        nargs: usize,
    ) -> EvalResult {
        match function {
            SubrFn::ManySlice(func) => self.call_many_slice_from_bc_stack(func, args_start, nargs),
            SubrFn::Many(func) => {
                let args = self.bc_buf[args_start..args_start + nargs].to_vec();
                func(self, args)
            }
            SubrFn::ManyNoContext(func) => {
                func(self.bc_buf[args_start..args_start + nargs].to_vec())
            }
            fixed => self
                .dispatch_fixed_subr_fn_from_bc_stack(fixed, args_start, nargs)
                .expect("a fixed-arity subr function"),
        }
    }

    /// A `&rest` builtin's slice from the operand stack.  The callee takes
    /// `&mut Context` too, so the arguments are copied out first: into a
    /// local array for the common counts, a `LispArgVec` above them.  A
    /// private copy of the VM's `call_many_slice_subr_from_stack_args`, so
    /// the VM's Bcall path keeps its own inlining.
    #[doc(hidden)]
    pub fn call_many_slice_from_bc_stack(
        &mut self,
        func: crate::emacs_core::eval::subr_abi::SubrFnManySlice,
        args_start: usize,
        nargs: usize,
    ) -> EvalResult {
        macro_rules! fixed {
            ($($i:literal),*) => {{
                let args = [$(self.bc_buf[args_start + $i]),*];
                func(self, &args)
            }};
        }
        match nargs {
            0 => func(self, &[]),
            1 => fixed!(0),
            2 => fixed!(0, 1),
            3 => fixed!(0, 1, 2),
            4 => fixed!(0, 1, 2, 3),
            5 => fixed!(0, 1, 2, 3, 4),
            6 => fixed!(0, 1, 2, 3, 4, 5),
            7 => fixed!(0, 1, 2, 3, 4, 5, 6),
            8 => fixed!(0, 1, 2, 3, 4, 5, 6, 7),
            _ => {
                let args = LispArgVec::from_slice(&self.bc_buf[args_start..args_start + nargs]);
                func(self, &args)
            }
        }
    }

    #[inline]
    /// Dispatch a fixed-arity subr entry for a frame whose arguments lie on
    /// the VM operand stack at `args_start`: the call reads them there, and
    /// missing optionals are nil, as GNU `eval_sub` fills `argvals` with
    /// `Qnil` up to `maxargs`.
    #[doc(hidden)]
    pub fn dispatch_subr_entry_from_bc_stack(
        &mut self,
        entry: SubrEntry,
        args_start: usize,
        nargs: usize,
    ) -> Option<EvalResult> {
        self.dispatch_fixed_subr_fn_from_bc_stack(entry.function?, args_start, nargs)
    }

    /// The fixed-arity half of [`Self::dispatch_subr_fn_from_bc_stack`];
    /// `None` for a `&rest` function.
    #[inline]
    #[doc(hidden)]
    pub fn dispatch_fixed_subr_fn_from_bc_stack(
        &mut self,
        function: crate::emacs_core::eval::subr_abi::SubrFn,
        args_start: usize,
        nargs: usize,
    ) -> Option<EvalResult> {
        let arg = |ctx: &Self, i: usize| {
            if i < nargs {
                ctx.bc_buf[args_start + i]
            } else {
                Value::NIL
            }
        };
        match function {
            SubrFn::A0(func) => Some(func(self)),
            SubrFn::A1(func) => {
                let a0 = arg(self, 0);
                Some(func(self, a0))
            }
            SubrFn::A2(func) => {
                let (a0, a1) = (arg(self, 0), arg(self, 1));
                Some(func(self, a0, a1))
            }
            SubrFn::A3(func) => {
                let (a0, a1, a2) = (arg(self, 0), arg(self, 1), arg(self, 2));
                Some(func(self, a0, a1, a2))
            }
            SubrFn::A4(func) => {
                let (a0, a1, a2, a3) = (arg(self, 0), arg(self, 1), arg(self, 2), arg(self, 3));
                Some(func(self, a0, a1, a2, a3))
            }
            SubrFn::A5(func) => {
                let (a0, a1, a2, a3, a4) = (
                    arg(self, 0),
                    arg(self, 1),
                    arg(self, 2),
                    arg(self, 3),
                    arg(self, 4),
                );
                Some(func(self, a0, a1, a2, a3, a4))
            }
            SubrFn::A6(func) => {
                let (a0, a1, a2, a3, a4, a5) = (
                    arg(self, 0),
                    arg(self, 1),
                    arg(self, 2),
                    arg(self, 3),
                    arg(self, 4),
                    arg(self, 5),
                );
                Some(func(self, a0, a1, a2, a3, a4, a5))
            }
            SubrFn::A7(func) => {
                let (a0, a1, a2, a3, a4, a5, a6) = (
                    arg(self, 0),
                    arg(self, 1),
                    arg(self, 2),
                    arg(self, 3),
                    arg(self, 4),
                    arg(self, 5),
                    arg(self, 6),
                );
                Some(func(self, a0, a1, a2, a3, a4, a5, a6))
            }
            SubrFn::A8(func) => {
                let (a0, a1, a2, a3, a4, a5, a6, a7) = (
                    arg(self, 0),
                    arg(self, 1),
                    arg(self, 2),
                    arg(self, 3),
                    arg(self, 4),
                    arg(self, 5),
                    arg(self, 6),
                    arg(self, 7),
                );
                Some(func(self, a0, a1, a2, a3, a4, a5, a6, a7))
            }
            SubrFn::Many(_) | SubrFn::ManyNoContext(_) | SubrFn::ManySlice(_) => None,
        }
    }

    #[inline]
    #[doc(hidden)]
    pub fn dispatch_subr_func_unchecked(
        &mut self,
        func: crate::emacs_core::eval::subr_abi::SubrFn,
        max_args: Option<u16>,
        args: &[Value],
    ) -> EvalResult {
        match func {
            SubrFn::Many(func) => func(self, subr_abi::padded_fixed_subr_args(args, max_args)),
            SubrFn::ManyNoContext(func) => func(subr_abi::padded_fixed_subr_args(args, max_args)),
            SubrFn::ManySlice(func) => {
                if let Some(width) = subr_abi::fixed_subr_width(max_args)
                    && args.len() < width
                {
                    // Original operands remain rooted by the owning call.
                    // The extra physical slots contain only NIL.
                    let mut padded = [Value::NIL; 8];
                    padded[..args.len()].copy_from_slice(args);
                    func(self, &padded[..width])
                } else {
                    func(self, args)
                }
            }
            crate::emacs_core::eval::subr_abi::SubrFn::A0(func) => func(self),
            crate::emacs_core::eval::subr_abi::SubrFn::A1(func) => {
                func(self, args.first().copied().unwrap_or(Value::NIL))
            }
            crate::emacs_core::eval::subr_abi::SubrFn::A2(func) => func(
                self,
                args.first().copied().unwrap_or(Value::NIL),
                args.get(1).copied().unwrap_or(Value::NIL),
            ),
            crate::emacs_core::eval::subr_abi::SubrFn::A3(func) => func(
                self,
                args.first().copied().unwrap_or(Value::NIL),
                args.get(1).copied().unwrap_or(Value::NIL),
                args.get(2).copied().unwrap_or(Value::NIL),
            ),
            crate::emacs_core::eval::subr_abi::SubrFn::A4(func) => func(
                self,
                args.first().copied().unwrap_or(Value::NIL),
                args.get(1).copied().unwrap_or(Value::NIL),
                args.get(2).copied().unwrap_or(Value::NIL),
                args.get(3).copied().unwrap_or(Value::NIL),
            ),
            crate::emacs_core::eval::subr_abi::SubrFn::A5(func) => func(
                self,
                args.first().copied().unwrap_or(Value::NIL),
                args.get(1).copied().unwrap_or(Value::NIL),
                args.get(2).copied().unwrap_or(Value::NIL),
                args.get(3).copied().unwrap_or(Value::NIL),
                args.get(4).copied().unwrap_or(Value::NIL),
            ),
            crate::emacs_core::eval::subr_abi::SubrFn::A6(func) => func(
                self,
                args.first().copied().unwrap_or(Value::NIL),
                args.get(1).copied().unwrap_or(Value::NIL),
                args.get(2).copied().unwrap_or(Value::NIL),
                args.get(3).copied().unwrap_or(Value::NIL),
                args.get(4).copied().unwrap_or(Value::NIL),
                args.get(5).copied().unwrap_or(Value::NIL),
            ),
            crate::emacs_core::eval::subr_abi::SubrFn::A7(func) => func(
                self,
                args.first().copied().unwrap_or(Value::NIL),
                args.get(1).copied().unwrap_or(Value::NIL),
                args.get(2).copied().unwrap_or(Value::NIL),
                args.get(3).copied().unwrap_or(Value::NIL),
                args.get(4).copied().unwrap_or(Value::NIL),
                args.get(5).copied().unwrap_or(Value::NIL),
                args.get(6).copied().unwrap_or(Value::NIL),
            ),
            crate::emacs_core::eval::subr_abi::SubrFn::A8(func) => func(
                self,
                args.first().copied().unwrap_or(Value::NIL),
                args.get(1).copied().unwrap_or(Value::NIL),
                args.get(2).copied().unwrap_or(Value::NIL),
                args.get(3).copied().unwrap_or(Value::NIL),
                args.get(4).copied().unwrap_or(Value::NIL),
                args.get(5).copied().unwrap_or(Value::NIL),
                args.get(6).copied().unwrap_or(Value::NIL),
                args.get(7).copied().unwrap_or(Value::NIL),
            ),
        }
    }

    #[inline(never)]
    #[doc(hidden)]
    pub fn apply_subr_object(
        &mut self,
        function: Value,
        args: LispArgVec,
        _rewrite_builtin_wrong_arity: bool,
    ) -> EvalResult {
        let Some((sym_id, entry)) = subr_entry_from_value(function) else {
            return Err(signal(LispCondition::InvalidFunction, vec![function]));
        };
        self.apply_subr_object_with_entry(sym_id, function, &args, entry)
    }

    #[inline]
    #[doc(hidden)]
    pub fn apply_subr_object_with_entry(
        &mut self,
        sym_id: SymId,
        function: Value,
        args: &[Value],
        entry: SubrEntry,
    ) -> EvalResult {
        if entry.dispatch_kind == SubrDispatchKind::SpecialForm {
            return Err(signal(LispCondition::InvalidFunction, vec![function]));
        }
        if entry.dispatch_kind == SubrDispatchKind::ContextCallable {
            return self.apply_evaluator_callable_by_id(sym_id, args);
        }
        // Deliberately NOT value-first: destructuring here moved the result
        // copy into `call_sort_predicate`/`merge_at`/`<` instead of removing it
        // (a `(sort l #'<)` probe: store-forward blocks 10.8M -> 23.1M, cycles
        // +24%). The one-word Flow carrier gives `EvalResult` a register
        // return; keep this established lowering.
        if let Some(result) = self.dispatch_subr_entry_internal(entry, args, function) {
            result.map_err(|flow| self.validate_throw(flow))
        } else {
            Err(signal(
                LispCondition::VoidFunction,
                vec![Value::from_sym_id(sym_id)],
            ))
        }
    }

    /// Apply a dynamic module function.
    #[inline(never)]
    #[doc(hidden)]
    pub fn apply_module_function(&mut self, function: Value, args: LispArgVec) -> EvalResult {
        super::lifecycle::dynamic_module_apply_module_function(self, function, args.to_vec())
    }

    #[inline]
    #[doc(hidden)]
    pub fn resolve_named_call_target_by_id(&mut self, sym_id: SymId) -> NamedCallTarget {
        let compiler_overrides_active = self.compiler_function_overrides_active();
        let function_epoch = self.dispatch_projection().function_epoch();
        if !compiler_overrides_active {
            // Fast path: a HashMap lookup that returns the cached target
            // when the function epoch hasn't moved.  An epoch mismatch
            // signals that some `defalias`/`fset`/autoload installation
            // happened since the cached entry was recorded; in that case
            // fall through and replace the entry below.
            if let Some(entry) = self.named_call_cache.get(&sym_id)
                && entry.function_epoch == function_epoch
            {
                return entry.target.clone();
            }
        }

        let target = if let Some(func) =
            compiler_function_override_in_obarray(self.variables(), sym_id, self.symbol_mode())
        {
            NamedCallTarget::Obarray(func)
        } else if let Some(func) = self.obarray.symbol_function_id(sym_id) {
            match func.kind() {
                ValueKind::Nil => NamedCallTarget::Void,
                // `(fset 'foo (symbol-function 'foo))` writes `#<subr foo>` into
                // the function cell. Treat this as the canonical callable
                // object, not an obarray indirection cycle.
                ValueKind::Subr(sid) if sid == sym_id => {
                    NamedCallTarget::Subr(<Value as SubrValueExt>::subr_from_sym_id(sid))
                }
                ValueKind::Veclike(VecLikeType::Subr) if func.as_subr_id() == Some(sym_id) => {
                    NamedCallTarget::Subr(func)
                }
                _ => NamedCallTarget::Obarray(func),
            }
        } else if self.obarray.is_function_unbound_id(sym_id) {
            NamedCallTarget::Void
        } else if lookup_global_subr_entry(sym_id).is_some() {
            NamedCallTarget::Subr(<Value as SubrValueExt>::subr_from_sym_id(sym_id))
        } else {
            NamedCallTarget::Void
        };

        if !compiler_overrides_active {
            // Cap the cache to avoid unbounded growth on pathologic
            // workloads.  Past the cap we just stop caching new entries
            // — better to take an O(1) miss than to evict a hot entry.
            if self.named_call_cache.len() < NAMED_CALL_CACHE_CAPACITY {
                self.named_call_cache.insert(
                    sym_id,
                    NamedCallCacheEntry {
                        function_epoch,
                        target: target.clone(),
                    },
                );
            }
        }

        target
    }

    #[inline]
    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    #[doc(hidden)]
    pub fn resolve_named_call_target(&mut self, name: &str) -> NamedCallTarget {
        self.resolve_named_call_target_by_id(intern(name))
    }

    #[inline]
    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    #[doc(hidden)]
    pub fn store_named_call_cache(&mut self, symbol: SymId, target: NamedCallTarget) {
        let function_epoch = self.dispatch_projection().function_epoch();
        if self.named_call_cache.len() < NAMED_CALL_CACHE_CAPACITY {
            self.named_call_cache.insert(
                symbol,
                NamedCallCacheEntry {
                    function_epoch,
                    target,
                },
            );
        }
    }

    #[inline]
    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    #[doc(hidden)]
    pub fn apply_named_callable_by_id(
        &mut self,
        sym_id: SymId,
        args: LispArgVec,
        invalid_fn: Value,
        rewrite_builtin_wrong_arity: bool,
    ) -> EvalResult {
        let frame_function = Value::from_sym_id(sym_id);
        let bt_count = self.specpdl.len();
        self.push_backtrace_frame(frame_function, &args);
        let result = self.apply_named_callable_by_id_core(
            sym_id,
            args,
            invalid_fn,
            rewrite_builtin_wrong_arity,
        );
        self.unbind_to_with_result(bt_count, result)
    }

    #[inline]
    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    #[doc(hidden)]
    pub fn apply_named_callable(
        &mut self,
        name: &str,
        args: LispArgVec,
        invalid_fn: Value,
        rewrite_builtin_wrong_arity: bool,
    ) -> EvalResult {
        let frame_function = Value::from_sym_id(intern(name));
        let bt_count = self.specpdl.len();
        self.push_backtrace_frame(frame_function, &args);
        let result =
            self.apply_named_callable_core(name, args, invalid_fn, rewrite_builtin_wrong_arity);
        self.unbind_to_with_result(bt_count, result)
    }

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    #[doc(hidden)]
    pub fn apply_named_callable_by_id_core(
        &mut self,
        sym_id: SymId,
        args: LispArgVec,
        invalid_fn: Value,
        rewrite_builtin_wrong_arity: bool,
    ) -> EvalResult {
        match self.resolve_named_call_target_by_id(sym_id) {
            NamedCallTarget::Obarray(func) => {
                if super::super::autoload::is_autoload_value(&func, self.symbol_mode()) {
                    return self.apply_named_autoload_callable_by_id(
                        sym_id,
                        func,
                        args,
                        rewrite_builtin_wrong_arity,
                    );
                }
                let function_is_callable = self.function_value_is_callable(&func);

                match self.apply_untraced(func, args).kinded() {
                    Err(FlowKind::Signal(sig))
                        if !function_is_callable && sig.symbol == invalid_function_symbol() =>
                    {
                        Err(signal(
                            LispCondition::InvalidFunction,
                            vec![Value::from_sym_id(sym_id)],
                        ))
                    }
                    other => other.map_err(Flow::from_kind),
                }
            }
            NamedCallTarget::Subr(func) => {
                let Some((sym_id, entry)) = subr_entry_from_value(func) else {
                    return Err(signal(LispCondition::InvalidFunction, vec![invalid_fn]));
                };
                if entry.dispatch_kind == SubrDispatchKind::SpecialForm {
                    return Err(signal(LispCondition::InvalidFunction, vec![invalid_fn]));
                }
                self.apply_subr_object_with_entry(sym_id, func, &args, entry)
            }
            NamedCallTarget::Void => Err(signal(
                LispCondition::VoidFunction,
                vec![Value::from_sym_id(sym_id)],
            )),
        }
    }

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    #[doc(hidden)]
    pub fn apply_named_callable_core(
        &mut self,
        name: &str,
        args: LispArgVec,
        invalid_fn: Value,
        rewrite_builtin_wrong_arity: bool,
    ) -> EvalResult {
        match self.resolve_named_call_target(name) {
            NamedCallTarget::Obarray(func) => {
                if super::super::autoload::is_autoload_value(&func, self.symbol_mode()) {
                    return self.apply_named_autoload_callable(
                        name,
                        func,
                        args,
                        rewrite_builtin_wrong_arity,
                    );
                }
                let function_is_callable = self.function_value_is_callable(&func);

                match self.apply(func, args).kinded() {
                    Err(FlowKind::Signal(sig))
                        if !function_is_callable && sig.symbol == invalid_function_symbol() =>
                    {
                        Err(signal(
                            LispCondition::InvalidFunction,
                            vec![Value::from_sym_id(intern(name))],
                        ))
                    }
                    other => other.map_err(Flow::from_kind),
                }
            }
            NamedCallTarget::Subr(func) => {
                let _sym_id = intern(name);
                let result = self.apply_subr_object(func, args, rewrite_builtin_wrong_arity);
                // Do NOT poison the cache with Void when the subr was found.
                if func
                    .as_subr_id()
                    .and_then(lookup_global_subr_entry)
                    .is_some_and(|e| e.dispatch_kind == SubrDispatchKind::SpecialForm)
                {
                    Err(signal(LispCondition::InvalidFunction, vec![invalid_fn]))
                } else {
                    result
                }
            }
            NamedCallTarget::Void => Err(signal(
                LispCondition::VoidFunction,
                vec![Value::from_sym_id(intern(name))],
            )),
        }
    }

    #[doc(hidden)]
    pub fn apply_named_autoload_callable(
        &mut self,
        name: &str,
        autoload_form: Value,
        args: LispArgVec,
        rewrite_builtin_wrong_arity: bool,
    ) -> EvalResult {
        self.apply_named_autoload_callable_by_id(
            intern(name),
            autoload_form,
            args,
            rewrite_builtin_wrong_arity,
        )
    }

    #[doc(hidden)]
    pub fn apply_named_autoload_callable_by_id(
        &mut self,
        sym_id: SymId,
        autoload_form: Value,
        args: LispArgVec,
        _rewrite_builtin_wrong_arity: bool,
    ) -> EvalResult {
        // Startup wrappers often expose autoload-shaped function cells for names
        // backed by builtins. Keep the autoload shape while preserving callability.
        if lookup_global_subr_entry(sym_id).is_some() {
            let subr = <Value as SubrValueExt>::subr_from_sym_id(sym_id);
            // GNU-faithful pre-check via check_funcall_subr_arity.
            if let Some(flow) = self.check_funcall_subr_arity_value(subr, args.len()) {
                return Err(flow);
            }
            if let Some(result) = self.dispatch_subr_value_internal(
                subr,
                &args,
                <Value as SubrValueExt>::subr_from_sym_id(sym_id),
            ) {
                return result;
            }
        }

        let mut current_autoload = autoload_form;
        let function = loop {
            match self.load_named_autoload_call_step(sym_id, current_autoload)? {
                NamedAutoloadCallStep::RetrySymbol { autoload_form } => {
                    // GNU `funcall_general` sets `fun = original_fun` and
                    // jumps to `retry`, preserving the symbol identity across
                    // any number of chained autoload declarations.
                    current_autoload = autoload_form;
                }
                NamedAutoloadCallStep::DispatchFunction { function } => break function,
                NamedAutoloadCallStep::Void => {
                    return Err(signal(
                        LispCondition::VoidFunction,
                        vec![Value::from_sym_id(sym_id)],
                    ));
                }
            }
        };

        let function_is_callable = self.function_value_is_callable(&function);
        match self.apply_untraced(function, args).kinded() {
            Err(FlowKind::Signal(sig))
                if !function_is_callable && sig.symbol == invalid_function_symbol() =>
            {
                Err(signal(
                    LispCondition::InvalidFunction,
                    vec![Value::from_sym_id(sym_id)],
                ))
            }
            other => other.map_err(Flow::from_kind),
        }
    }

    #[doc(hidden)]
    pub fn load_named_autoload_call_step(
        &mut self,
        sym_id: SymId,
        autoload_form: Value,
    ) -> Result<NamedAutoloadCallStep, Flow> {
        let loaded = super::super::autoload::builtin_autoload_do_load(
            self,
            vec![autoload_form, Value::from_sym_id(sym_id)],
        )?;

        Ok(if loaded.is_nil() {
            NamedAutoloadCallStep::Void
        } else if super::super::autoload::is_autoload_value(&loaded, self.symbol_mode()) {
            NamedAutoloadCallStep::RetrySymbol {
                autoload_form: loaded,
            }
        } else {
            NamedAutoloadCallStep::DispatchFunction { function: loaded }
        })
    }

    #[doc(hidden)]
    pub fn apply_evaluator_callable_by_id(&mut self, sym_id: SymId, args: &[Value]) -> EvalResult {
        match evaluator_handler(sym_id) {
            Some(EvaluatorHandler::Callable(CallableHandler::Throw)) => {
                if args.len() != 2 {
                    return Err(signal(
                        LispCondition::WrongNumberOfArguments,
                        vec![
                            <Value as SubrValueExt>::subr_from_sym_id(sym_id),
                            Value::fixnum(args.len() as i64),
                        ],
                    ));
                }
                let tag = args[0];
                let value = args[1];
                if self.has_active_catch(&tag) {
                    Err(Flow::throw_with_symbols(tag, value, self.symbol_mode()))
                } else {
                    Err(signal(LispCondition::NoCatch, vec![tag, value]))
                }
            }
            Some(EvaluatorHandler::SpecialForm(_)) | None => Err(signal(
                LispCondition::VoidFunction,
                vec![Value::from_sym_id(sym_id)],
            )),
        }
    }

    /// Bind one DYNAMIC interpreted lambda's formals, GNU `funcall_lambda`'s
    /// arglist walk with `specbind` per formal. A lexical closure's formals
    /// are consed onto its environment instead ([`bind_lexical_formals`]).
    /// Lives beside lambda application rather than in the evaluator facade,
    /// whose line ceiling exists to keep domain work in its own module.
    #[doc(hidden)]
    pub fn bind_lambda_args_from_arglist(
        &mut self,
        fun: Value,
        arglist: Value,
        args: &[Value],
    ) -> Result<(), Flow> {
        walk_lambda_formals(fun, arglist, args, &mut DynamicFormalBindings(self))
    }

    /// Retire the call's specpdl root, if it has one. The witnessed root
    /// lives in a caller-owned traced carrier and is dropped by the caller;
    /// the body runners restore the specpdl to their entry length on every
    /// result, and for a witnessed callable that entry length is `count`
    /// (ROOT_COUNT), so the skip is a no-op.
    ///
    /// The skip's premise is checked here, at the decision point, in debug
    /// builds. Every result that is not a blocked simulated worker leaves
    /// the specpdl at `count`. That worker is the only exemption: its frames
    /// stay so they can be parked after `apply` returns. The assert compiles
    /// out of release code.
    #[inline(always)]
    #[doc(hidden)]
    pub fn unwind_call_root(
        &mut self,
        root: CallableRoot<'_>,
        count: usize,
        result: EvalResult,
    ) -> EvalResult {
        match root {
            CallableRoot::Specpdl => self.unbind_to_with_result(count, result),
            CallableRoot::Witnessed(_) => {
                // A simulated worker's `ThreadBlocked` keeps the Lisp stack
                // (`unbind_to_with_result_slow`). `preserve_blocked_sim_worker`
                // parks those frames after `apply` returns. Popping them here
                // would run a `with-mutex` cleanup before the wait relocks.
                let blocked = matches!(result.as_ref(), Err(flow) if flow.is_thread_blocked())
                    && self.threads.current_thread_id() != 0
                    && !self.green_threads_running();
                debug_assert!(
                    blocked || self.specpdl.len() == count,
                    "witnessed lexical call left specpdl entries above ROOT_COUNT"
                );
                result
            }
        }
    }

    /// Apply FUNC_VALUE to ARGS. `root` names the GC root that keeps the
    /// callable alive for the whole call: the specpdl `GcRoot` pushed here
    /// ([`CallableRoot::Specpdl`]), or a caller-witnessed traced carrier
    /// ([`CallableRoot::Witnessed`]), in which case none is pushed.
    #[inline(never)]
    #[doc(hidden)]
    pub fn apply_lambda(
        &mut self,
        root: CallableRoot<'_>,
        func_value: Value,
        args: LispArgVec,
    ) -> EvalResult {
        let raw_cons_lambda = func_value.is_cons();
        let (arglist, body, env) = if raw_cons_lambda {
            let tail = func_value.cons_cdr();
            if !tail.is_cons() {
                return Err(signal(LispCondition::InvalidFunction, vec![func_value]));
            }
            (tail.cons_car(), tail.cons_cdr(), None)
        } else {
            // One slot-vector dispatch for all three slots: each accessor
            // (`closure_slot`) re-validates the closure kind and re-derives
            // the slice, so this read the vector three times. GNU reads the
            // three AREFs once each.
            let Some(slots) = func_value.closure_slots() else {
                return Err(signal(LispCondition::InvalidFunction, vec![func_value]));
            };
            let (Some(arglist), Some(body)) = (
                slots.get(neovm_value::tagged::header::CLOSURE_ARGLIST),
                slots.get(neovm_value::tagged::header::CLOSURE_CODE),
            ) else {
                return Err(signal(LispCondition::InvalidFunction, vec![func_value]));
            };
            // A missing constants slot is "no captured environment", not an
            // invalid function (the accessor returned None there too).
            let env = slots
                .get(neovm_value::tagged::header::CLOSURE_CONSTANTS)
                .filter(|env| !env.is_nil());
            (arglist, body, env)
        };

        let root_count = self.specpdl.len();
        match root {
            CallableRoot::Specpdl => {
                // Root the function value on the specpdl so GC can trace it
                // (keeping body, env, and params alive through the call).
                self.push_specpdl_with(|| SpecBinding::GcRoot { value: func_value });
            }
            CallableRoot::Witnessed(_) => {}
        }
        if self.itu.engaged()
            && let Some(result) = self.itu_try_call_lambda(func_value, arglist, body, env, &args)
        {
            return self.unwind_call_root(root, root_count, result);
        }
        // A lexical closure, in GNU `funcall_lambda`'s shape: the formals
        // are consed onto the captured environment in a local, which is then
        // installed with one `LexicalEnv` entry (GNU's one `specbind` of
        // `internal-interpreter-environment`) and retired inline.
        if !raw_cons_lambda && let Some(env) = env {
            let new_env = match bind_lexical_formals(env, func_value, arglist, &args, self) {
                Ok(new_env) => new_env,
                Err(flow) => return self.unwind_call_root(root, root_count, Err(flow)),
            };
            let result = self.run_lexical_closure_body(new_env, body);
            // `run_lexical_closure_body` retires its LexicalEnv entry and
            // restores the specpdl to its entry length on every result. When
            // the callable was witnessed that length is ROOT_COUNT, so this
            // second truncate is a no-op; the specpdl variant still has its
            // own GcRoot entry to pop.
            return self.unwind_call_root(root, root_count, result);
        }
        if raw_cons_lambda {
            let old_lexenv = std::mem::replace(&mut self.lexenv, Value::NIL);
            self.push_specpdl_with(|| SpecBinding::LexicalEnv { old_lexenv });
        }

        let call_state = match self.begin_lambda_call(func_value, arglist, env, &args) {
            Ok(state) => state,
            Err(err) => {
                return self.unbind_to_with_result(root_count, Err(err));
            }
        };
        let result = self.eval_lambda_body_value(body);
        let result = self.rewrap_thread_blocked_in_lexenv(result);
        let result = self.finish_lambda_call(call_state, result);
        self.unbind_to_with_result(root_count, result)
    }

    /// [`Self::apply_lambda`] for the interpreter's own call of a closure cell:
    /// FUNC sits at `bc_buf[first_arg - 1]` under its evaluated arguments,
    /// inside the span the calling `eval_sub_cons` owns and truncates, so
    /// that slot roots it for the whole call and no GC root is pushed.  Not
    /// for VM or JIT callers, which truncate or overwrite the function slot.
    #[doc(hidden)]
    pub fn apply_closure_from_bc_stack(
        &mut self,
        func: Value,
        first_arg: usize,
        nargs: usize,
    ) -> EvalResult {
        debug_assert_eq!(self.bc_buf[first_arg - 1].bits(), func.bits());
        // The same slot reads as `apply_lambda`, copied out before anything
        // allocates (the slice must not be held across an allocation).
        let (arglist, body, env) = match func.closure_slots() {
            Some(slots) => (
                slots.get(CLOSURE_ARGLIST),
                slots.get(neovm_value::tagged::header::CLOSURE_CODE),
                slots
                    .get(neovm_value::tagged::header::CLOSURE_CONSTANTS)
                    .filter(|env| !env.is_nil()),
            ),
            None => (None, None, None),
        };
        let (Some(arglist), Some(body)) = (arglist, body) else {
            return Err(signal(LispCondition::InvalidFunction, vec![func]));
        };
        let Some(env) = env else {
            // A dynamic closure: `apply_lambda`'s whole dynamic path. The
            // function slot below its arguments stays in the caller's traced
            // span for the whole call, so no specpdl GcRoot is pushed.
            let args = LispArgVec::from_slice(&self.bc_buf[first_arg..first_arg + nargs]);
            let root =
                CallableRoot::Witnessed(RootedCallable::from_bc_span(self, first_arg - 1, func));
            return self.apply_lambda(root, func, args);
        };
        if self.itu.engaged()
            && let Some(result) =
                self.itu_try_call_from_bc_stack(func, arglist, body, env, first_arg, nargs)
        {
            return result;
        }
        let new_env = bind_lexical_formals(
            env,
            func,
            arglist,
            &self.bc_buf[first_arg..first_arg + nargs],
            self,
        )?;
        self.run_lexical_closure_body(new_env, body)
    }

    /// A lambda body that blocked a thread mid-way resumes as a closure over
    /// the forms it had left, in the current lexical environment. A remaining
    /// value that is already a closure keeps the env captured when its `let`
    /// frame popped; wrapping that closure as a body is `wrong-type-argument
    /// consp`.
    #[inline]
    #[doc(hidden)]
    pub fn rewrap_thread_blocked_in_lexenv(&mut self, result: EvalResult) -> EvalResult {
        match result.kinded() {
            Err(FlowKind::ThreadBlocked(blocked))
                if !blocked.remaining_forms.is_nil()
                    && crate::emacs_core::threads::thread_condition_case_continuation_parts(
                        blocked.remaining_forms,
                    )
                    .is_none()
                    && blocked
                        .remaining_forms
                        .closure_slot(neovm_value::tagged::header::CLOSURE_ARGLIST)
                        .is_none() =>
            {
                match builtins::symbols::make_interpreted_closure_from_parts(
                    &Value::NIL,
                    &blocked.remaining_forms,
                    &self.lexenv,
                    None,
                    None,
                ) {
                    Ok(resume_function) => {
                        Err(Flow::thread_blocked(blocked.blocker, resume_function))
                    }
                    Err(flow) => Err(flow),
                }
            }
            other => other.map_err(Flow::from_kind),
        }
    }

    /// Run a lexical closure's BODY in NEW_ENV (GNU `funcall_lambda`:
    /// `specbind (Qinternal_interpreter_environment, lexenv)`, then the body).
    #[inline]
    #[doc(hidden)]
    pub fn run_lexical_closure_body(&mut self, new_env: Value, body: Value) -> EvalResult {
        let count = self.specpdl.len();
        let old_lexenv = std::mem::replace(&mut self.lexenv, new_env);
        self.push_specpdl_with(|| SpecBinding::LexicalEnv { old_lexenv });
        let result = self.eval_lambda_body_value(body);
        let result = self.rewrap_thread_blocked_in_lexenv(result);
        self.unbind_lexenv_frame(count, result)
    }

    #[inline]
    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    #[doc(hidden)]
    pub fn bind_lexical_value_rooted(&mut self, sym: SymId, value: Value) {
        bind_lexical_value_rooted_in_specpdl(&mut self.lexenv, &mut self.specpdl, sym, value);
    }
}

/// Formal binding owns its policy source so dynamic binding and the next
/// formal's projection cannot borrow the same Context independently.
trait FormalBindings {
    fn symbol_mode(&self) -> neovm_value::tagged::SymbolMode;
    fn bind(&mut self, symbol: SymId, argument: Value) -> Result<(), Flow>;

    fn symbol_id(&self, value: Value) -> Option<SymId> {
        // Canonical formals need neither a flag read nor a policy enum.
        if let Some(symbol) = value.as_bare_symbol_id() {
            return Some(symbol);
        }
        // Read live policy only after the physical tag fails. A previous
        // dynamic binder or its watcher may have changed it.
        value.as_symbol_id(self.symbol_mode())
    }
}

struct DynamicFormalBindings<'a>(&'a mut Context);

impl std::fmt::Debug for DynamicFormalBindings<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DynamicFormalBindings")
            .finish_non_exhaustive()
    }
}

impl FormalBindings for DynamicFormalBindings<'_> {
    fn symbol_mode(&self) -> neovm_value::tagged::SymbolMode {
        self.0.symbol_mode()
    }

    fn bind(&mut self, symbol: SymId, argument: Value) -> Result<(), Flow> {
        self.0.try_specbind(symbol, argument)
    }
}

struct LexicalFormalBindings<'a> {
    context: &'a Context,
    lexenv: Value,
}

impl std::fmt::Debug for LexicalFormalBindings<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LexicalFormalBindings")
            .field("lexenv", &self.lexenv)
            .finish_non_exhaustive()
    }
}

impl FormalBindings for LexicalFormalBindings<'_> {
    fn symbol_mode(&self) -> neovm_value::tagged::SymbolMode {
        self.context.symbol_mode()
    }

    fn bind(&mut self, symbol: SymId, argument: Value) -> Result<(), Flow> {
        self.lexenv = Value::make_cons(
            Value::make_cons(Value::from_sym_id(symbol), argument),
            self.lexenv,
        );
        Ok(())
    }
}

/// GNU `funcall_lambda`'s arglist walk: validate FUN's ARGLIST against ARGS
/// and hand each formal its value -- the next argument, nil for a missing
/// `&optional` one, the list of the rest for `&rest`. `invalid-function`
/// and `wrong-number-of-arguments` carry FUN, as GNU's do.
#[inline(always)]
fn walk_lambda_formals(
    fun: Value,
    arglist: Value,
    args: &[Value],
    bindings: &mut impl FormalBindings,
) -> Result<(), Flow> {
    // Two string interns per interpreted lambda application: 423,456 of
    // them on one rust-lsp-typing capture, for two symbols whose ids are
    // fixed for the process. `cached_symbol_id!` is what the other hundred
    // well-known names on this path already use.
    let optional_sym = optional_arg_symbol();
    let rest_sym = rest_arg_symbol();
    let mut syms_left = arglist;
    let mut arg_index = 0;
    let mut optional = false;
    let mut rest = false;
    let mut previous_rest = false;

    while syms_left.is_cons() {
        let next = syms_left.cons_car();
        syms_left = syms_left.cons_cdr();
        let Some(next_id) = bindings.symbol_id(next) else {
            return Err(signal(LispCondition::InvalidFunction, vec![fun]));
        };

        if next_id == rest_sym {
            if rest || previous_rest {
                return Err(signal(LispCondition::InvalidFunction, vec![fun]));
            }
            rest = true;
            previous_rest = true;
        } else if next_id == optional_sym {
            if optional || rest || previous_rest {
                return Err(signal(LispCondition::InvalidFunction, vec![fun]));
            }
            optional = true;
        } else {
            let arg = if rest {
                let rest_value = Value::list_from_slice(&args[arg_index..]);
                arg_index = args.len();
                rest_value
            } else if arg_index < args.len() {
                let arg = args[arg_index];
                arg_index += 1;
                arg
            } else if !optional {
                return Err(signal(
                    LispCondition::WrongNumberOfArguments,
                    vec![fun, Value::fixnum(args.len() as i64)],
                ));
            } else {
                Value::NIL
            };
            bindings.bind(next_id, arg)?;
            previous_rest = false;
        }
    }

    if !syms_left.is_nil() || previous_rest {
        return Err(signal(LispCondition::InvalidFunction, vec![fun]));
    }
    if arg_index < args.len() {
        return Err(signal(
            LispCondition::WrongNumberOfArguments,
            vec![fun, Value::fixnum(args.len() as i64)],
        ));
    }
    Ok(())
}

/// A lexical closure's formals consed onto its environment ENV, GNU
/// `funcall_lambda`'s `lexenv = Fcons (Fcons (next, arg), lexenv)`, into a
/// Rust local like GNU's C local. That is sound only because nothing here can
/// collect or run Lisp: `alloc_cons` and `list_from_slice` never collect
/// (`tagged/gc/allocation.rs`) and `signal` only builds data. Do not add
/// `maybe_quit` or anything else that can run Lisp without rooting the
/// environment first.
#[inline(always)]
fn bind_lexical_formals(
    env: Value,
    fun: Value,
    arglist: Value,
    args: &[Value],
    context: &Context,
) -> Result<Value, Flow> {
    let mut bindings = LexicalFormalBindings {
        context,
        lexenv: env,
    };
    walk_lambda_formals(fun, arglist, args, &mut bindings)?;
    Ok(bindings.lexenv)
}

/// How many argument words a `BacktraceNative` entry records, as the shapes
/// that can hold them ([`Context::detach_native_frames_into`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NativeFrameArity {
    Zero,
    One,
    Two,
    Many,
}

impl NativeFrameArity {
    #[doc(hidden)]
    pub fn of(nargs: u32) -> Self {
        match nargs {
            0 => Self::Zero,
            1 => Self::One,
            2 => Self::Two,
            _ => Self::Many,
        }
    }
}
