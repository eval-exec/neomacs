use super::*;
use crate::emacs_core::eval::{CheckedNativeCallback, LispArgVec, native_callback_cache_enabled};
#[doc(hidden)]
pub use neovm_value::error::{expect_args, expect_args_range, expect_min_args};
use neovm_value::tagged::SymbolMode;
use smallvec::SmallVec;

mod sort;
mod sort_buffered;
use sort::{SortStorage, VectorSortStorage, gnu_style_sort_items};
// TEST-SUPPORT-VIS (peer 12:57Z (a)): the owned-instance sort rooting
// types stay private in production; the cross-crate test-support build
// re-exports them for the re-homed root-domain oracle.
#[cfg(feature = "test-support")]
pub use sort::{SortRootGuard, ValueRooting};

type MapResultVec = SmallVec<[Value; 8]>;

#[cfg(test)]
#[path = "tests/higher_order_capture_test.rs"]
mod higher_order_capture;

pub(crate) fn gnu_mapconcat_unfilled_slot_value() -> Value {
    // GNU `Fmapconcat` allocates the concat argument vector before calling
    // `mapcar1`.  In non-checking builds, a callback that shortens a list
    // leaves the later slot observable when `concat` type-checks it.
    Value::fixnum(35_184_318_513_152)
}

#[inline(never)]
pub(crate) fn map_sequence_length(sequence: Value) -> Result<usize, Flow> {
    if super::chartable::is_char_table(&sequence) {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("listp"), sequence],
        ));
    }

    match sequence.kind() {
        ValueKind::Nil => Ok(0),
        ValueKind::Cons => super::cons_list::proper_list_length_or_signal(sequence),
        ValueKind::String => Ok(sequence.as_lisp_string().expect("string").schars()),
        ValueKind::Veclike(VecLikeType::Lambda) | ValueKind::Veclike(VecLikeType::ByteCode) => {
            super::cons_list::closure_vector_length(&sequence)
                .and_then(|len| usize::try_from(len).ok())
                .ok_or_else(|| {
                    signal(
                        LispCondition::WrongTypeArgument,
                        vec![Value::symbol("sequencep"), sequence],
                    )
                })
        }
        ValueKind::Veclike(VecLikeType::BoolVector) => {
            Ok(super::boolvec::bool_vector_length(&sequence).unwrap_or(0) as usize)
        }
        ValueKind::Veclike(VecLikeType::Vector) => {
            Ok(sequence.as_vector_data().expect("vector").len())
        }
        _ => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("sequencep"), sequence],
        )),
    }
}

#[inline(never)]
pub(crate) fn map_sequence_element(sequence: Value, index: usize) -> Result<Value, Flow> {
    match sequence.kind() {
        ValueKind::Veclike(VecLikeType::BoolVector) => {
            super::boolvec::bool_vector_ref_value(&sequence, index).ok_or_else(|| {
                signal(
                    LispCondition::ArgsOutOfRange,
                    vec![sequence, Value::fixnum(index as i64)],
                )
            })
        }
        ValueKind::Veclike(VecLikeType::Vector) => {
            Ok(sequence.as_vector_data().expect("vector").at(index))
        }
        ValueKind::Veclike(VecLikeType::Lambda) => {
            super::cons_list::lambda_to_closure_vector(&sequence)
                .get(index)
                .copied()
                .ok_or_else(|| {
                    signal(
                        LispCondition::WrongTypeArgument,
                        vec![Value::symbol("sequencep"), sequence],
                    )
                })
        }
        ValueKind::Veclike(VecLikeType::ByteCode) => {
            super::cons_list::bytecode_closure_slot(&sequence, index).ok_or_else(|| {
                signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("sequencep"), sequence],
                )
            })
        }
        ValueKind::String => super::lisp_string_value_char_at(sequence, index)
            .map(|code| Value::fixnum(code as i64))
            .ok_or_else(|| {
                signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("sequencep"), sequence],
                )
            }),
        _ => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("sequencep"), sequence],
        )),
    }
}

/// A mapping builtin's callback. A symbol naming its own builtin (`#'car`,
/// `#'symbol-name`: nearly every `mapcar` callback) is resolved once for the
/// whole map and re-validated per element by the function epoch, which any
/// `fset`, `defalias`, advice or `debug-on-entry` moves -- so a redefinition
/// made by a callback takes effect at the next element, and one made by the
/// debugger or `post-gc-hook` inside an element's funcall prologue takes
/// effect for that element, as in GNU.
///
/// Threading: one mapping activation owns this value and its mutator's
/// `Context`; it contains no cache shared with other mutators.
pub(crate) enum MapCallee {
    Generic(Value),
    /// A rooted bytecode identity, selected while this mutator is inactive.
    /// It stays within one synchronous map; callbacks/hooks cannot retain the
    /// private capture guard. No Lisp state is shared between mutators.
    #[cfg(feature = "jit")]
    UnobservedByteCode(Value),
    /// A canonical symbol whose function cell held byte-code when the map
    /// began. Every call reads the cell again after its prologue, where GNU
    /// `funcall_general` reads it, so a redefinition is seen as there.
    NamedByteCode(Value),
    Subr {
        designator: Value,
        subr: Value,
        epoch: u64,
    },
}

impl MapCallee {
    #[doc(hidden)]
    pub fn resolve(eval: &mut super::eval::Context, func: Value) -> Self {
        #[cfg(feature = "jit")]
        if !neovm_value::tagged::collection_reads::reads_need_observation() && func.is_bytecode() {
            return Self::UnobservedByteCode(func);
        }
        if eval.named_bytecode_cell(func).is_some() {
            return Self::NamedByteCode(func);
        }
        match eval.resolve_mapped_subr_callee(func) {
            Some((subr, epoch)) => MapCallee::Subr {
                designator: func,
                subr,
                epoch,
            },
            None => MapCallee::Generic(func),
        }
    }

    #[inline(never)]
    #[doc(hidden)]
    pub fn call(&self, eval: &mut super::eval::Context, item: Value) -> EvalResult {
        match *self {
            MapCallee::Generic(func) => apply1(eval, func, item),
            #[cfg(feature = "jit")]
            MapCallee::UnobservedByteCode(func) => eval.apply1_bytecode_unobserved(func, item),
            MapCallee::NamedByteCode(designator) => {
                eval.apply_named_bytecode(designator, LispArgVec::from_slice(&[item]))
            }
            MapCallee::Subr {
                designator,
                subr,
                epoch,
            } => eval.apply1_resolved_subr(designator, subr, epoch, item),
        }
    }
}

/// Select the native body capability once for this mapping activation.
/// The caller's existing root scope retains its designator and sequence; the
/// immutable proof contains no Lisp references and stays with this mutator.
/// The epoch must be captured before resolving the callee, so publication
/// cannot pair an older body with a newer function-cell epoch.
#[inline(never)]
fn mapcar1_with_callee(
    eval: &mut super::eval::Context,
    len: usize,
    values: MapSink<'_>,
    sequence: Value,
    callee: &MapCallee,
    checked_epoch: u64,
) -> Result<usize, Flow> {
    // A copied bytecode callee has no per-element designator resolution.
    // Select its callback body once in both tiers. The existing apply entry
    // owns the JIT-disabled fallback, prologue, tier/retier and root protocol;
    // this activation needs neither an enum check per item nor a new knob read.
    #[cfg(feature = "jit")]
    if let MapCallee::UnobservedByteCode(function) = *callee {
        return mapcar1_eval(eval, len, values, sequence, |eval, item| {
            eval.apply1_bytecode_unobserved(function, item)
        });
    }
    if let MapCallee::Subr {
        designator, subr, ..
    } = *callee
        && native_callback_cache_enabled()
        && let Some(proof) = CheckedNativeCallback::resolve(subr, 1)
    {
        return mapcar1_eval(eval, len, values, sequence, |eval, item| {
            eval.apply1_checked_subr(designator, subr, checked_epoch, proof, item)
        });
    }
    mapcar1_eval(eval, len, values, sequence, |eval, item| {
        callee.call(eval, item)
    })
}

/// Where [`mapcar1_eval_from`] puts each callback's result.
///
/// Threading: a sink belongs to one mapping activation and one mutator's
/// `Context`. Root-slot indices refer to that context's active VM root frame;
/// neither the sink nor those indices may be transferred to another mutator.
pub(crate) enum MapSink<'a> {
    /// `mapc`: nowhere.
    Discard,
    /// Pushed onto a vector (and the root stack, to keep it alive).
    Collect(&'a mut MapResultVec),
    /// Written into root slot `base + index`, reserved by the caller.
    RootSlots(usize),
}

impl MapSink<'_> {
    #[inline(never)]
    #[doc(hidden)]
    pub fn store(&mut self, eval: &mut super::eval::Context, index: usize, value: Value) {
        match self {
            MapSink::Discard => {}
            MapSink::Collect(results) => {
                eval.push_vm_frame_root(value);
                results.push(value);
            }
            MapSink::RootSlots(base) => eval.set_vm_frame_root_slot(*base + index, value),
        }
    }
}

#[inline]
fn mapcar1_eval<F>(
    eval: &mut super::eval::Context,
    len: usize,
    values: MapSink<'_>,
    sequence: Value,
    call: F,
) -> Result<usize, Flow>
where
    F: FnMut(&mut super::eval::Context, Value) -> Result<Value, Flow>,
{
    mapcar1_eval_from(eval, len, values, sequence, sequence, 0, call)
}

/// Continue GNU `mapcar1` between callbacks, returning the total mapped count.
/// `len` is the original, validated length, never the remaining tail's length.
/// `start_index` callback results have already been stored in `values`; for a
/// list, `cursor` is the tail for the NEXT callback. `sequence` preserves the
/// original sequence kind even if a callback shortened the tail to nil or an
/// atom. For indexed sequences, `cursor` is unused.
///
/// A deopt inside callback `i` must first finish that callback, store its result
/// at slot `i`, and then read the callback's current tail's cdr, in that order,
/// before calling here with index `i + 1`. Reading the cdr before the callback
/// would miss its `setcdr` side effects. Do not re-run the length prewalk: a
/// callback may have introduced a dotted tail or a cycle after validation.
///
/// The caller owns a VM root scope rooting `sequence`, the callback designator
/// and all completed results (including any `Collect` prefix). This helper
/// roots the current list cursor in one reusable slot, so a callback that
/// disconnects it from `sequence` cannot collect it. The slot is released by
/// the caller's enclosing scope, as for the ordinary mapping path.
///
/// Threading: all state belongs to the calling mutator's exclusive `Context`;
/// no Lisp state is cached globally or shared between mutators.
pub(crate) fn mapcar1_eval_from<F>(
    eval: &mut super::eval::Context,
    len: usize,
    values: MapSink<'_>,
    sequence: Value,
    cursor: Value,
    start_index: usize,
    call: F,
) -> Result<usize, Flow>
where
    F: FnMut(&mut super::eval::Context, Value) -> Result<Value, Flow>,
{
    if !neovm_value::tagged::collection_reads::reads_need_observation() {
        mapcar1_eval_from_with_reads::<false, _>(
            eval,
            len,
            values,
            sequence,
            cursor,
            start_index,
            call,
        )
    } else {
        mapcar1_eval_from_with_reads::<true, _>(
            eval,
            len,
            values,
            sequence,
            cursor,
            start_index,
            call,
        )
    }
}

/// Capture scopes are synchronous and private to the calling mutator. Nested
/// callback captures end before traversal resumes, and callback reads retain
/// their ordinary observing accessors. Select the policy anew on each resumed
/// activation; saved mapping state contains no observation policy.
#[inline]
fn mapcar1_eval_from_with_reads<const OBSERVED: bool, F>(
    eval: &mut super::eval::Context,
    len: usize,
    mut values: MapSink<'_>,
    sequence: Value,
    mut cursor: Value,
    start_index: usize,
    mut call: F,
) -> Result<usize, Flow>
where
    F: FnMut(&mut super::eval::Context, Value) -> Result<Value, Flow>,
{
    match sequence.kind() {
        ValueKind::Nil => Ok(start_index),
        ValueKind::Cons => {
            let mut mapped = start_index;
            // GNU walks the list in a stack local that its conservative
            // collector scans for free (`mapcar1`, src/fns.c). Only the current
            // cursor needs a root, rewritten in place across callbacks.
            let cursor_root = eval.push_vm_frame_root_slot(cursor);
            for _ in start_index..len {
                if !cursor.is_cons() {
                    return Ok(mapped);
                }
                eval.set_vm_frame_root_slot(cursor_root, cursor);
                let item = if OBSERVED {
                    cursor.cons_car()
                } else {
                    cursor.cons_car_unobserved()
                };
                let value = call(eval, item)?;
                values.store(eval, mapped, value);
                mapped += 1;
                cursor = if OBSERVED {
                    cursor.cons_cdr()
                } else {
                    cursor.cons_cdr_unobserved()
                };
            }
            Ok(mapped)
        }
        _ => {
            for index in start_index..len {
                let item = map_sequence_element(sequence, index)?;
                let value = call(eval, item)?;
                values.store(eval, index, value);
            }
            Ok(len)
        }
    }
}

#[cfg(test)]
#[path = "tests/map_resume_test.rs"]
mod map_resume;

#[cfg(test)]
#[path = "tests/map_resume_capture_test.rs"]
mod map_resume_capture;

#[inline]
fn apply0(eval: &mut super::eval::Context, func: Value) -> EvalResult {
    eval.apply_no_reentry_guard(func, crate::emacs_core::eval::LispArgVec::new())
}

#[inline(always)]
fn apply1(eval: &mut super::eval::Context, func: Value, arg: Value) -> EvalResult {
    eval.apply1_no_reentry_guard(func, arg)
}
#[doc(hidden)]
pub fn builtin_apply_slice(eval: &mut super::eval::Context, args: &[Value]) -> EvalResult {
    // GNU eval.c Fapply: with one argument, the argument itself is the spread
    // list.  Its first element is the function and the remaining elements are
    // the arguments.
    if args.is_empty() {
        return Err(signal(
            LispCondition::WrongNumberOfArguments,
            vec![Value::symbol("apply"), Value::fixnum(args.len() as i64)],
        ));
    }

    let last = args[args.len() - 1];
    // GNU Fapply measures the spread list with `list_length` before copying
    // it (eval.c:2818-2828).  No Lisp runs between that pass and the copy, so
    // copying while taking the same FOR_EACH_TAIL steps signals the same
    // `circular-list` or `listp` condition, with the same data, before the
    // function is called -- in one walk instead of two.
    let mut cycle = super::cons_list::GnuTailCycle::new(last);
    let mut call_args = LispArgVec::new();
    let mut cursor = last;
    let func = if args.len() == 1 {
        match cursor.kind() {
            ValueKind::Nil => args[0],
            ValueKind::Cons => {
                let func = cursor.cons_car();
                cursor = cursor.cons_cdr();
                if cursor.is_cons() {
                    cycle.check(cursor)?;
                }
                func
            }
            _ => {
                return Err(signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("listp"), last],
                ));
            }
        }
    } else {
        call_args.extend_from_slice(&args[1..args.len() - 1]);
        args[0]
    };
    while cursor.is_cons() {
        call_args.push(cursor.cons_car());
        cursor = cursor.cons_cdr();
        if cursor.is_cons() {
            cycle.check(cursor)?;
        }
    }
    if !cursor.is_nil() {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("listp"), cursor],
        ));
    }
    eval.apply_from_lisp_funcall(func, call_args)
}

#[doc(hidden)]
pub fn builtin_funcall_slice(eval: &mut super::eval::Context, args: &[Value]) -> EvalResult {
    expect_min_args("funcall", args, 1)?;
    let func = args[0];
    // `call_many_slice_from_bc_stack` already copied these words off the
    // operand stack. An interpreted closure is staged from that copy onto
    // a rooted span and called through the closure-form path. Symbols,
    // subrs, and bytecode stay on `apply`.
    if func.is_lambda() {
        return eval.apply_interpreted_closure_funcall(func, &args[1..]);
    }
    let mut call_args = LispArgVec::new();
    call_args.extend_from_slice(&args[1..]);
    eval.apply_from_lisp_funcall(func, call_args)
}

#[doc(hidden)]
pub fn builtin_funcall_interactively_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_min_args("funcall-interactively", args, 1)?;
    let func = args[0];
    let mut call_args = LispArgVec::new();
    call_args.extend_from_slice(&args[1..]);
    // GNU `Ffuncall_interactively` (src/callint.c:246-254): the command reads
    // only from the keyboard that is current until it returns.
    let count = eval.specpdl().len();
    eval.lock_input_to_single_kboard(super::eval::SingleKboardScope::InteractiveCall)?;
    eval.interactive.push_interactive_call(true);
    let result = eval.apply(func, call_args);
    eval.interactive.pop_interactive_call();
    eval.unbind_to_with_result(count, result)
}

#[doc(hidden)]
#[inline]
pub fn builtin_funcall_with_delayed_message(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_funcall_with_delayed_message_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_funcall_with_delayed_message_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("funcall-with-delayed-message", &args, 3)?;
    let _delay = expect_number(&args[0])?;
    let _message = expect_lisp_string(&args[1])?;
    apply0(eval, args[2])
}

// ===========================================================================
// Higher-order
// ===========================================================================

#[inline(never)]
#[doc(hidden)]
pub fn builtin_mapcar_2(eval: &mut super::eval::Context, func: Value, seq: Value) -> EvalResult {
    let roots = eval.save_vm_roots();
    eval.push_vm_frame_root(func);
    eval.push_vm_frame_root(seq);
    let len = match map_sequence_length(seq) {
        Ok(len) => len,
        Err(flow) => {
            eval.restore_vm_roots(roots);
            return Err(flow);
        }
    };
    // GNU `Fmapcar` sizes one result array up front and `mapcar1` stores
    // each result into it. Here that array is `len` reserved root slots:
    // every result is rooted across the later callbacks by a slot write,
    // not a push onto the root stack and another onto a result vector, and
    // the list is built straight from the slots (cons allocation cannot
    // collect, so the slice needs no further rooting).
    let base = eval.reserve_vm_frame_root_slots(len);
    let checked_epoch = eval.obarray.function_epoch();
    let callee = MapCallee::resolve(eval, func);
    let map_result = mapcar1_with_callee(
        eval,
        len,
        MapSink::RootSlots(base),
        seq,
        &callee,
        checked_epoch,
    );
    let result_list =
        map_result.map(|mapped| Value::list_from_slice(eval.vm_frame_root_slots(base, mapped)));
    eval.restore_vm_roots(roots);
    #[cfg(feature = "jit")]
    if result_list.is_ok() {
        crate::emacs_core::jit::hof_credit::note_mapping(eval, len);
    }
    result_list
}

#[inline(never)]
#[doc(hidden)]
pub fn builtin_mapc_2(eval: &mut super::eval::Context, func: Value, seq: Value) -> EvalResult {
    let roots = eval.save_vm_roots();
    eval.push_vm_frame_root(func);
    eval.push_vm_frame_root(seq);
    let len = match map_sequence_length(seq) {
        Ok(len) => len,
        Err(flow) => {
            eval.restore_vm_roots(roots);
            return Err(flow);
        }
    };
    let checked_epoch = eval.obarray.function_epoch();
    let callee = MapCallee::resolve(eval, func);
    let result = mapcar1_with_callee(eval, len, MapSink::Discard, seq, &callee, checked_epoch);
    eval.restore_vm_roots(roots);
    result.map(|_| ())?;
    #[cfg(feature = "jit")]
    crate::emacs_core::jit::hof_credit::note_mapping(eval, len);
    Ok(seq)
}

/// The symbol `identity', interned once.
fn identity_symbol_id() -> neovm_value::intern::SymId {
    static ID: std::sync::OnceLock<neovm_value::intern::SymId> = std::sync::OnceLock::new();
    *ID.get_or_init(|| neovm_value::intern::intern("identity"))
}

#[doc(hidden)]
#[inline]
pub fn builtin_mapconcat(eval: &mut super::eval::Context, args: Vec<Value>) -> EvalResult {
    builtin_mapconcat_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_mapconcat_slice(eval: &mut super::eval::Context, args: &[Value]) -> EvalResult {
    let symbol_mode = eval.symbol_mode();
    expect_args_range("mapconcat", &args, 2, 3)?;
    let func = args[0];
    let sequence = args[1];
    // Emacs 30: separator is optional, defaults to ""
    let separator = args.get(2).copied().unwrap_or_else(|| Value::string(""));

    let roots = eval.save_vm_roots();
    eval.push_vm_frame_root(func);
    eval.push_vm_frame_root(sequence);
    eval.push_vm_frame_root(separator);
    let len = match map_sequence_length(sequence) {
        Ok(len) => len,
        Err(flow) => {
            eval.restore_vm_roots(roots);
            return Err(flow);
        }
    };
    if len == 0 {
        eval.restore_vm_roots(roots);
        return Ok(Value::string(""));
    }
    let mut parts = MapResultVec::with_capacity(len);
    // GNU `Fmapconcat' (fns.c): when FUNCTION is the symbol `identity' and
    // SEQUENCE a list, the elements are concatenated without calling
    // anything -- `string-join' is exactly this call.
    let mapconcat_result =
        if func.as_symbol_id(symbol_mode) == Some(identity_symbol_id()) && sequence.is_cons() {
            mapconcat_identity_list_with_quit(eval, sequence, &mut parts)
        } else {
            if native_callback_cache_enabled() {
                let checked_epoch = eval.obarray.function_epoch();
                let callee = MapCallee::resolve(eval, func);
                mapcar1_with_callee(
                    eval,
                    len,
                    MapSink::Collect(&mut parts),
                    sequence,
                    &callee,
                    checked_epoch,
                )
            } else {
                mapcar1_eval(
                    eval,
                    len,
                    MapSink::Collect(&mut parts),
                    sequence,
                    |eval, item| apply1(eval, func, item),
                )
            }
        };
    let mapped = match mapconcat_result {
        Ok(mapped) => mapped,
        Err(flow) => {
            eval.restore_vm_roots(roots);
            return Err(flow);
        }
    };

    let mut concat_args = Vec::with_capacity(len * 2 - 1);
    for index in 0..len {
        if index > 0 {
            concat_args.push(separator);
        }
        concat_args.push(if index < mapped {
            parts[index]
        } else {
            gnu_mapconcat_unfilled_slot_value()
        });
    }

    let result = builtin_concat(concat_args);
    eval.restore_vm_roots(roots);
    result
}

#[cfg(test)]
#[inline]
fn mapconcat_identity_list(sequence: Value, parts: &mut MapResultVec) -> usize {
    if !neovm_value::tagged::collection_reads::reads_need_observation() {
        mapconcat_identity_list_scan_no_quit::<false>(sequence, parts)
    } else {
        mapconcat_identity_list_scan_no_quit::<true>(sequence, parts)
    }
}

#[cfg(test)]
#[inline]
fn mapconcat_identity_list_scan_no_quit<const OBSERVED: bool>(
    sequence: Value,
    parts: &mut MapResultVec,
) -> usize {
    let mut tail = sequence;
    while tail.is_cons() {
        parts.push(if OBSERVED {
            tail.cons_car()
        } else {
            tail.cons_car_unobserved()
        });
        tail = if OBSERVED {
            tail.cons_cdr()
        } else {
            tail.cons_cdr_unobserved()
        };
    }
    parts.len()
}

#[inline]
fn mapconcat_identity_list_with_quit(
    eval: &mut super::eval::Context,
    sequence: Value,
    parts: &mut MapResultVec,
) -> Result<usize, Flow> {
    if !neovm_value::tagged::collection_reads::reads_need_observation() {
        mapconcat_identity_list_scan::<false>(eval, sequence, parts)
    } else {
        mapconcat_identity_list_scan::<true>(eval, sequence, parts)
    }
}

#[inline]
fn mapconcat_identity_list_scan<const OBSERVED: bool>(
    eval: &mut super::eval::Context,
    sequence: Value,
    parts: &mut MapResultVec,
) -> Result<usize, Flow> {
    let mut tail = sequence;
    let mut count: usize = 0;
    while tail.is_cons() {
        // GNU's `Fmapconcat` identity-list fast path (`src/fns.c:3504-3518`)
        // does not call `rarely_quit`; this 65,536-element poll is a Neomacs
        // responsiveness safeguard so huge `string-join` calls remain
        // interruptible by `C-g` and `SIGTERM`.
        count = count.wrapping_add(1);
        if (count & 0xFFFF) == 0 {
            eval.maybe_quit()?;
        }
        parts.push(if OBSERVED {
            tail.cons_car()
        } else {
            tail.cons_car_unobserved()
        });
        tail = if OBSERVED {
            tail.cons_cdr()
        } else {
            tail.cons_cdr_unobserved()
        };
    }
    Ok(parts.len())
}

#[doc(hidden)]
#[inline]
pub fn builtin_mapcan(eval: &mut super::eval::Context, args: Vec<Value>) -> EvalResult {
    builtin_mapcan_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_mapcan_slice(eval: &mut super::eval::Context, args: &[Value]) -> EvalResult {
    if args.len() != 2 {
        return Err(signal(
            LispCondition::WrongNumberOfArguments,
            vec![Value::symbol("mapcan"), Value::fixnum(args.len() as i64)],
        ));
    }
    let func = args[0];
    let sequence = args[1];
    let roots = eval.save_vm_roots();
    eval.push_vm_frame_root(func);
    eval.push_vm_frame_root(sequence);
    let len = match map_sequence_length(sequence) {
        Ok(len) => len,
        Err(flow) => {
            eval.restore_vm_roots(roots);
            return Err(flow);
        }
    };
    let mut mapped = MapResultVec::with_capacity(len);
    let mapcan_result = mapcar1_eval(
        eval,
        len,
        MapSink::Collect(&mut mapped),
        sequence,
        |eval, item| apply1(eval, func, item),
    );
    if let Err(flow) = mapcan_result {
        eval.restore_vm_roots(roots);
        return Err(flow);
    }
    let mapped: Vec<Value> = mapped.into_iter().collect();
    eval.restore_vm_roots(roots);
    builtin_nconc(mapped)
}

/// Direction is a sort policy, distinct from whether the input is reused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SortDirection {
    Ascending,
    Descending,
}

impl SortDirection {
    #[doc(hidden)]
    pub fn is_descending(self) -> bool {
        match self {
            Self::Ascending => false,
            Self::Descending => true,
        }
    }
}

impl From<Value> for SortDirection {
    fn from(reverse: Value) -> Self {
        if reverse.is_truthy() {
            Self::Descending
        } else {
            Self::Ascending
        }
    }
}

/// GNU's legacy form reuses its input; the keyword form defaults to a copy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SortMutation {
    CopyInput,
    MutateInput,
}

impl SortMutation {
    #[doc(hidden)]
    pub fn mutates_input(self) -> bool {
        match self {
            Self::CopyInput => false,
            Self::MutateInput => true,
        }
    }
}

impl From<Value> for SortMutation {
    fn from(in_place: Value) -> Self {
        if in_place.is_truthy() {
            Self::MutateInput
        } else {
            Self::CopyInput
        }
    }
}

const _: () = assert!(size_of::<SortDirection>() == size_of::<bool>());
const _: () = assert!(size_of::<SortMutation>() == size_of::<bool>());

#[derive(Debug)]
pub(crate) struct SortOptions {
    pub(crate) key_fn: Value,
    pub(crate) lessp_fn: Value,
    pub(crate) reverse: SortDirection,
    pub(crate) in_place: SortMutation,
}

/// A sort's `lessp' predicate, resolved once for the whole sort.
///
/// GNU `sort.c:resolve_fun` captures the current
/// callable before computing keys. A captured subr is also its own designator:
/// an epoch change falls back to calling that object, rather than reading a
/// symbol that a key, predicate, debugger or GC hook may have redefined.
///
/// Predicates are local to one mutator's sort and their callable values are
/// rooted in that invocation's existing root scope. No shared Lisp-state cache
/// or single-mutator assumption is introduced.
#[derive(Clone, Copy)]
pub(crate) enum SortPredicate {
    /// No predicate: order by `value<'.
    ValueLt,
    Generic(Value),
    Subr {
        designator: Value,
        subr: Value,
        epoch: u64,
        proof: Option<CheckedNativeCallback>,
    },
    /// Identified from the captured implementation, never the symbol's name.
    NumericLessp {
        subr: Value,
        epoch: u64,
    },
    StringLessp {
        subr: Value,
        epoch: u64,
    },
}

impl SortPredicate {
    #[doc(hidden)]
    pub fn callable(self) -> Option<Value> {
        match self {
            Self::ValueLt => None,
            Self::Generic(function) => Some(function),
            Self::Subr { subr, .. }
            | Self::NumericLessp { subr, .. }
            | Self::StringLessp { subr, .. } => Some(subr),
        }
    }
}

/// GNU `sort.c:resolve_fun`: follow aliases, but keep the original symbol for
/// void and autoload cells. Resolution follows the function cells directly.
/// The caller roots the returned callable before any Lisp callback can run.
pub(super) fn capture_sort_predicate(
    eval: &mut super::eval::Context,
    predicate: Value,
) -> Option<SortPredicate> {
    use crate::emacs_core::eval::subr_abi::{SubrFn, SubrFn2};
    use crate::emacs_core::eval::subr_entry_from_value;
    use neovm_value::tagged::header::SubrDispatchKind;

    if predicate.is_nil() {
        return Some(SortPredicate::ValueLt);
    }
    let function = resolve_sort_function(eval, predicate);

    if let Some((_, entry)) = subr_entry_from_value(function)
        && entry.dispatch_kind == SubrDispatchKind::Builtin
    {
        let epoch = eval.obarray().function_epoch();
        if let Some(SubrFn::A2(body)) = entry.function
            && std::ptr::fn_addr_eq(body, super::strings::builtin_string_lessp_2 as SubrFn2)
        {
            return Some(SortPredicate::StringLessp {
                subr: function,
                epoch,
            });
        }
        if let Some(SubrFn::ManySlice(body)) = entry.function
            && std::ptr::fn_addr_eq(
                body,
                super::arithmetic::builtin_num_lt_slice
                    as crate::emacs_core::eval::subr_abi::SubrFnManySlice,
            )
        {
            return Some(SortPredicate::NumericLessp {
                subr: function,
                epoch,
            });
        }
        return Some(SortPredicate::Subr {
            designator: function,
            subr: function,
            epoch,
            proof: native_callback_cache_enabled()
                .then(|| CheckedNativeCallback::resolve(function, 2))
                .flatten(),
        });
    }
    Some(SortPredicate::Generic(function))
}

/// GNU sort.c:1061-1077 resolves symbols and aliases once, retaining void
/// and autoload symbols for the ordinary call path. Callers root this value.
fn resolve_sort_function(eval: &super::eval::Context, function: Value) -> Value {
    let symbol_mode = eval.symbol_mode();
    eval.unwrap_symbol(function)
        .as_symbol_id(symbol_mode)
        .and_then(|symbol| {
            super::symbols::resolve_indirect_symbol_by_id_in_obarray_checked(
                eval.obarray(),
                symbol,
                eval.symbols_with_pos_enabled,
            )
        })
        .map(|(_, function)| function)
        .filter(|function| {
            !function.is_nil()
                && !crate::emacs_core::autoload::is_autoload_value(function, eval.symbol_mode())
        })
        .unwrap_or(function)
}

/// A predicate frame remains live until the owning storage publishes its
/// permutation and roots before an error can enter Lisp. Activation-local;
/// no heap backing borrow or shared callback state is retained.
#[derive(Debug)]
#[must_use = "finish the native comparison to release its live predicate frame"]
pub(crate) struct NativeSortCall {
    pub(crate) frame_base: usize,
    pub(crate) result: EvalResult,
}

/// A saved specpdl boundary belonging to this mutator's sort. Restoration
/// consumes the handle; it cannot be copied or sent to another mutator.
///
/// TEST-SUPPORT-VIS: the trait's associated type must be as public as the
/// widened trait; the handle stays opaque (private fields, `!Send`/`!Sync`).
#[derive(Debug)]
#[must_use = "restore the sort's roots at the end of their scope"]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) struct SortRootScope {
    state: crate::emacs_core::eval::SpecpdlRootScopeState,
    _owner: std::marker::PhantomData<*const ()>,
}

/// A specpdl slot in the owning mutator, distinct from a buffered arena index.
///
/// TEST-SUPPORT-VIS: the trait's associated type must be as public as the
/// widened trait; the handle stays opaque (private fields, `!Send`/`!Sync`).
#[derive(Clone, Copy, Debug)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) struct SortRootSlot {
    slot: crate::emacs_core::eval::SpecpdlRootSlot,
    _owner: std::marker::PhantomData<*const ()>,
}

static_assertions::assert_not_impl_any!(SortRootScope: Send, Sync, Clone, Copy);
static_assertions::assert_not_impl_any!(SortRootSlot: Send, Sync);
const _: () = assert!(
    size_of::<SortRootScope>() == size_of::<crate::emacs_core::eval::SpecpdlRootScopeState>()
);
const _: () =
    assert!(size_of::<SortRootSlot>() == size_of::<crate::emacs_core::eval::SpecpdlRootSlot>());

/// One mutator's sorting-root domain. Root handles are backend-specific:
/// buffered arena indices cannot be passed to the specpdl backend, or vice
/// versa.
///
/// TEST-SUPPORT-VIS (peer HOLD 16:26Z r2, refinement of ruling (a)): ONLY the
/// rooting domain is published. The seal module stays private, so cross-crate
/// tests can call these methods on a test-owned Context but can never
/// implement the trait. Every method acts only on the receiver (its own root
/// storage); none writes TLS, a static or process-global state. The predicate
/// and callback methods stay on the crate-private [`SortRuntime`].
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) trait SortRoots: sort_runtime_sealed::Sealed {
    type RootScope: std::fmt::Debug;
    type RootSlot: std::fmt::Debug;
    type RootBatch: Default + std::fmt::Debug;
    fn root_sort_value(&mut self, value: Value);
    fn save_sort_roots(&self) -> Self::RootScope;
    fn restore_sort_roots(&mut self, scope: Self::RootScope);
    fn root_sort_slot(&mut self, value: Value) -> Self::RootSlot;
    fn clear_sort_slot(&mut self, slot: &Self::RootSlot);
    fn set_sort_slot(&mut self, slot: &Self::RootSlot, value: Value);
    /// Root the merge's temporary values before any comparison can collect.
    fn root_sort_batch(&mut self, values: impl Iterator<Item = Value>) -> Self::RootBatch;
    /// Clear only consumed temporaries, retaining GNU's remaining-value roots.
    fn clear_sort_batch(&mut self, batch: &Self::RootBatch, range: std::ops::Range<usize>);
}

/// One mutator's sorting runtime: the rooting domain plus the predicate and
/// callback methods. Stays crate-private in every build.
pub(crate) trait SortRuntime: SortRoots {
    fn resolve_sort_key(&mut self, key: Value) -> Value {
        key
    }
    fn call_sort_function1(&mut self, function: Value, arg: Value) -> Result<Value, Flow>;
    fn call_sort_function2(
        &mut self,
        function: Value,
        arg0: Value,
        arg1: Value,
    ) -> Result<Value, Flow>;
    /// Resolve the predicate once, before the first comparison.
    fn resolve_sort_predicate(&mut self, predicate: Value) -> SortPredicate {
        if predicate.is_nil() {
            SortPredicate::ValueLt
        } else {
            SortPredicate::Generic(predicate)
        }
    }
    fn call_sort_predicate(
        &mut self,
        predicate: SortPredicate,
        arg0: Value,
        arg1: Value,
    ) -> Result<Value, Flow> {
        match predicate {
            SortPredicate::ValueLt => unreachable!("`value<' ordering never calls a predicate"),
            SortPredicate::Generic(function) => self.call_sort_function2(function, arg0, arg1),
            SortPredicate::Subr { designator, .. } => {
                self.call_sort_function2(designator, arg0, arg1)
            }
            SortPredicate::NumericLessp { subr, .. } | SortPredicate::StringLessp { subr, .. } => {
                self.call_sort_function2(subr, arg0, arg1)
            }
        }
    }
    fn begin_native_sort_call(
        &mut self,
        _: SortPredicate,
        _: Value,
        _: Value,
    ) -> Option<NativeSortCall> {
        None
    }
    fn finish_native_sort_call(&mut self, call: NativeSortCall) -> EvalResult {
        call.result
    }
    fn compare_sort_keys(
        &mut self,
        left: &Value,
        right: &Value,
    ) -> Result<std::cmp::Ordering, Flow>;
}

mod sort_runtime_sealed {
    pub trait Sealed {}
}

impl sort_runtime_sealed::Sealed for super::eval::Context {}
impl sort_runtime_sealed::Sealed for crate::emacs_core::bytecode::Vm<'_> {}

impl SortRoots for super::eval::Context {
    type RootScope = SortRootScope;
    type RootSlot = SortRootSlot;
    type RootBatch = Vec<Self::RootSlot>;

    fn save_sort_roots(&self) -> Self::RootScope {
        SortRootScope {
            state: self.save_specpdl_roots(),
            _owner: std::marker::PhantomData,
        }
    }
    fn restore_sort_roots(&mut self, scope: Self::RootScope) {
        self.restore_specpdl_roots(scope.state);
    }
    fn root_sort_slot(&mut self, value: Value) -> Self::RootSlot {
        SortRootSlot {
            slot: self.push_specpdl_root_slot(value),
            _owner: std::marker::PhantomData,
        }
    }
    fn clear_sort_slot(&mut self, slot: &Self::RootSlot) {
        self.set_specpdl_root_slot(&slot.slot, Value::NIL);
    }
    fn set_sort_slot(&mut self, slot: &Self::RootSlot, value: Value) {
        self.set_specpdl_root_slot(&slot.slot, value);
    }
    #[inline]
    fn root_sort_batch(&mut self, values: impl Iterator<Item = Value>) -> Self::RootBatch {
        values.map(|value| self.root_sort_slot(value)).collect()
    }
    #[inline]
    fn clear_sort_batch(&mut self, batch: &Self::RootBatch, range: std::ops::Range<usize>) {
        for slot in &batch[range] {
            self.clear_sort_slot(slot);
        }
    }
    fn root_sort_value(&mut self, value: Value) {
        self.push_specpdl_root(value);
    }
}

impl SortRuntime for super::eval::Context {
    fn resolve_sort_key(&mut self, key: Value) -> Value {
        resolve_sort_function(self, key)
    }
    fn call_sort_function1(&mut self, function: Value, arg: Value) -> Result<Value, Flow> {
        let mut args = LispArgVec::new();
        args.push(arg);
        self.apply(function, args)
    }

    fn call_sort_function2(
        &mut self,
        function: Value,
        arg0: Value,
        arg1: Value,
    ) -> Result<Value, Flow> {
        let mut args = LispArgVec::new();
        args.push(arg0);
        args.push(arg1);
        self.apply(function, args)
    }

    fn resolve_sort_predicate(&mut self, predicate: Value) -> SortPredicate {
        if predicate.is_nil() {
            return SortPredicate::ValueLt;
        }
        if let Some(captured) = capture_sort_predicate(self, predicate) {
            return captured;
        }
        let callback_epoch = self.obarray().function_epoch();
        match self.resolve_mapped_subr_callee(predicate) {
            Some((subr, epoch)) => SortPredicate::Subr {
                designator: predicate,
                subr,
                epoch: if native_callback_cache_enabled() {
                    callback_epoch
                } else {
                    epoch
                },
                proof: native_callback_cache_enabled()
                    .then(|| CheckedNativeCallback::resolve(subr, 2))
                    .flatten(),
            },
            None => SortPredicate::Generic(predicate),
        }
    }

    fn call_sort_predicate(
        &mut self,
        predicate: SortPredicate,
        arg0: Value,
        arg1: Value,
    ) -> Result<Value, Flow> {
        match predicate {
            SortPredicate::ValueLt => unreachable!("`value<' ordering never calls a predicate"),
            SortPredicate::Generic(function) => self.call_sort_function2(function, arg0, arg1),
            // The legacy resolver retains the symbol designator; capture
            // retains the subr object, including when the epoch fallback runs.
            SortPredicate::Subr {
                designator,
                subr,
                epoch,
                proof,
            } => match proof {
                Some(proof) => self.apply2_checked_subr(designator, subr, epoch, proof, arg0, arg1),
                None => self.apply2_resolved_subr(designator, subr, epoch, arg0, arg1),
            },
            SortPredicate::NumericLessp { subr, epoch } => {
                // Ordinary list/keyed-vector callers already publish and root
                // their values. Keep the captured GNU funcall frame through
                // finish even when the proven body returns a signal.
                match self.begin_buffered_native_sort_call(predicate, arg0, arg1) {
                    Some(call) => self.finish_buffered_native_sort_call(call),
                    None => self.apply2_resolved_subr(subr, subr, epoch, arg0, arg1),
                }
            }
            SortPredicate::StringLessp { subr, epoch } => {
                match self.begin_buffered_native_sort_call(predicate, arg0, arg1) {
                    Some(call) => self.finish_buffered_native_sort_call(call),
                    None => self.apply2_sort_string_lessp(subr, epoch, arg0, arg1),
                }
            }
        }
    }

    // This adapter belongs only to the buffered sort comparison path.
    #[inline(always)]
    fn begin_native_sort_call(
        &mut self,
        predicate: SortPredicate,
        left: Value,
        right: Value,
    ) -> Option<NativeSortCall> {
        self.begin_buffered_native_sort_call(predicate, left, right)
    }
    fn finish_native_sort_call(&mut self, call: NativeSortCall) -> EvalResult {
        self.finish_buffered_native_sort_call(call)
    }

    fn compare_sort_keys(
        &mut self,
        left: &Value,
        right: &Value,
    ) -> Result<std::cmp::Ordering, Flow> {
        super::symbols::compare_value_lt(self, left, right)
    }
}

pub(crate) fn parse_sort_options(
    args: &[Value],
    symbol_mode: SymbolMode,
) -> Result<SortOptions, Flow> {
    if args.is_empty() {
        return Err(signal(
            LispCondition::WrongNumberOfArguments,
            vec![Value::symbol("sort"), Value::fixnum(0)],
        ));
    }

    // Emacs 30 sort: (sort SEQ &key :key :lessp :reverse :in-place)
    // Old form: (sort SEQ PRED) — still supported, always in-place.
    let mut key_fn = Value::NIL;
    let mut lessp_fn = Value::NIL;
    let mut reverse = SortDirection::Ascending;
    let mut in_place = SortMutation::CopyInput;

    if args.len() == 2 {
        lessp_fn = args[1];
        in_place = SortMutation::MutateInput;
    } else if args.len().is_multiple_of(2) {
        return Err(signal(
            LispCondition::Error,
            vec![Value::string("Invalid argument list")],
        ));
    } else if args.len() > 1 {
        let mut i = 1;
        while i < args.len() - 1 {
            match args[i].as_symbol_id(symbol_mode) {
                Some(id) if id == intern(":key") => key_fn = args[i + 1],
                Some(id) if id == intern(":lessp") => lessp_fn = args[i + 1],
                Some(id) if id == intern(":reverse") => reverse = args[i + 1].into(),
                Some(id) if id == intern(":in-place") => in_place = args[i + 1].into(),
                _ => {
                    return Err(signal(
                        LispCondition::Error,
                        vec![Value::string("Invalid keyword argument"), args[i]],
                    ));
                }
            }
            i += 2;
        }
    }

    if !key_fn.is_nil() && key_fn.as_symbol_id(symbol_mode) == Some(intern("identity")) {
        key_fn = Value::NIL;
    }
    if !lessp_fn.is_nil() && lessp_fn.as_symbol_id(symbol_mode) == Some(intern("value<")) {
        lessp_fn = Value::NIL;
    }

    Ok(SortOptions {
        key_fn,
        lessp_fn,
        reverse,
        in_place,
    })
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_sort(eval: &mut super::eval::Context, args: Vec<Value>) -> EvalResult {
    builtin_sort_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_sort_slice(eval: &mut super::eval::Context, args: &[Value]) -> EvalResult {
    let SortOptions {
        key_fn,
        lessp_fn,
        reverse,
        in_place,
    } = parse_sort_options(args, eval.symbol_mode())?;

    match args[0].kind() {
        ValueKind::Nil => Ok(Value::NIL),
        ValueKind::Cons => {
            let values = super::cons_list::collect_proper_list_items(args[0])?;

            let roots = eval.save_specpdl_roots();
            eval.push_specpdl_root(args[0]);
            eval.push_specpdl_root(lessp_fn);
            eval.push_specpdl_root(key_fn);
            for value in &values {
                eval.push_specpdl_root(*value);
            }
            let sorted_result = stable_sort_values_with(eval, &values, key_fn, lessp_fn, reverse);
            eval.restore_specpdl_roots(roots);
            let mut sorted_values = sorted_result?;
            if in_place.mutates_input() {
                // Re-walk the (rooted) chain at write-back time instead of
                // caching interior cells across the Lisp predicate calls: a
                // predicate that setcdr's the list would leave cached cells
                // unrooted, and a GC during a later comparison frees them —
                // making this write-back a store into swept memory.
                let mut cursor = args[0];
                for value in sorted_values.into_iter() {
                    if !cursor.is_cons() {
                        break;
                    }
                    cursor.set_car(value);
                    cursor = cursor.cons_cdr();
                }
                Ok(args[0])
            } else {
                Ok(Value::list(std::mem::take(&mut sorted_values)))
            }
        }
        ValueKind::Veclike(VecLikeType::Vector) => {
            // GNU fns.c:2432-2439 sorts the vector's actual contents.
            // Retain a handle, never a Rust borrow, across Lisp callbacks.
            let vector = if in_place.mutates_input() {
                args[0]
            } else {
                Value::vector(args[0].as_vector_data().unwrap().clone())
            };
            let roots = eval.save_specpdl_roots();
            eval.push_specpdl_root(vector);
            eval.push_specpdl_root(lessp_fn);
            eval.push_specpdl_root(key_fn);
            let result = sort_vector_values(eval, vector, key_fn, lessp_fn, reverse);
            eval.restore_specpdl_roots(roots);
            result.map(|()| vector)
        }
        _other => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("list-or-vector-p"), args[0]],
        )),
    }
}

fn sort_vector_values(
    runtime: &mut impl SortRuntime,
    vector: Value,
    key_fn: Value,
    lessp_fn: Value,
    reverse: SortDirection,
) -> Result<(), Flow> {
    let len = vector.as_vector_data().unwrap().len();
    if len < 2 {
        return Ok(());
    }
    // GNU sort.c:1089 resolves the predicate before reversing or calling keys.
    let predicate = runtime.resolve_sort_predicate(lessp_fn);
    if let Some(callable) = predicate.callable() {
        runtime.root_sort_value(callable);
    }
    if key_fn.is_nil() {
        match predicate {
            SortPredicate::ValueLt => return sort::sort_value_lt_vector(runtime, vector, reverse),
            SortPredicate::NumericLessp { .. } | SortPredicate::StringLessp { .. } => {
                return sort_buffered::sort_native_vector(runtime, vector, predicate, reverse);
            }
            SortPredicate::Generic(_) | SortPredicate::Subr { .. } => {}
        }
    }
    let mut storage = VectorSortStorage::new(vector);
    if reverse.is_descending() {
        storage.reverse(0..len);
    }
    // GNU sort.c:1109 resolves the key only after the initial reversal.
    let key_fn = if key_fn.is_nil() {
        key_fn
    } else {
        runtime.resolve_sort_key(key_fn)
    };
    if !key_fn.is_nil() {
        runtime.root_sort_value(key_fn);
        let mut keys = Vec::with_capacity(len);
        for index in 0..len {
            let value = vector.as_vector_data().unwrap().at(index);
            let key = runtime.call_sort_function1(key_fn, value)?;
            runtime.root_sort_value(key);
            keys.push(key);
        }
        storage.keys = Some(keys);
    }
    gnu_style_sort_items(runtime, &mut storage, predicate)?;
    if reverse.is_descending() {
        storage.reverse(0..len);
    }
    Ok(())
}

#[derive(Clone, Copy, Debug)]
struct SortItem {
    value: Value,
    key: Value,
}

pub(crate) fn stable_sort_values_with<R: SortRuntime>(
    runtime: &mut R,
    values: &[Value],
    key_fn: Value,
    lessp_fn: Value,
    reverse: SortDirection,
) -> Result<Vec<Value>, Flow> {
    if values.len() < 2 {
        return Ok(values.to_vec());
    }

    // GNU captures the predicate before key callbacks, which may redefine it
    // and collect the old callable after removing its function-cell root.
    let lessp_fn = runtime.resolve_sort_predicate(lessp_fn);
    if let Some(callable) = lessp_fn.callable() {
        runtime.root_sort_value(callable);
    }

    if key_fn.is_nil() {
        // GNU fns.c:2381-2424 keeps one private value array for list sorts.
        // Every value is rooted by the owning list invocation, including when
        // a predicate changes the original list and collects its old elements.
        let mut sorted = values.to_vec();
        let mut storage = sort::UnkeyedListStorage::<R::RootSlot>::new(&mut sorted);
        if reverse.is_descending() {
            storage.reverse(0..values.len());
        }
        gnu_style_sort_items(runtime, &mut storage, lessp_fn)?;
        if reverse.is_descending() {
            storage.reverse(0..values.len());
        }
        return Ok(sorted);
    }

    let mut items: Vec<SortItem> = values
        .iter()
        .copied()
        .map(|value| SortItem {
            value,
            key: Value::NIL,
        })
        .collect();

    if reverse.is_descending() {
        items.reverse();
    }

    let key_fn = if key_fn.is_nil() {
        key_fn
    } else {
        runtime.resolve_sort_key(key_fn)
    };
    if !key_fn.is_nil() {
        runtime.root_sort_value(key_fn);
    }

    if !key_fn.is_nil() {
        for item in &mut items {
            let key = runtime.call_sort_function1(key_fn, item.value)?;
            runtime.root_sort_value(key);
            item.key = key;
        }
    } else {
        for item in &mut items {
            item.key = item.value;
        }
    }

    gnu_style_sort_items(runtime, items.as_mut_slice(), lessp_fn)?;

    if reverse.is_descending() {
        items.reverse();
    }

    Ok(items.into_iter().map(|item| item.value).collect())
}

/// Copied classification of a resolved sort predicate for cross-crate tests.
/// Carries only rooted `Value`s; the private capture proof stays here.
#[cfg(any(test, feature = "test-support"))]
pub enum CapturedSortPredicate {
    /// No predicate: GNU `value<` ordering.
    ValueLt,
    /// Ordinary funcall dispatch on this callable.
    Generic { function: Value },
    /// A builtin subr that is not one of the recognized ordering primitives.
    Subr { designator: Value, subr: Value },
    /// A direct numeric `<` builtin.
    NumericLessp { subr: Value },
    /// A direct `string-lessp` builtin.
    StringLessp { subr: Value },
}

/// Test-support route for the re-homed published-sort and captured-predicate
/// fixtures: resolve the predicate through the product's own [`SortRuntime`]
/// implementation, then collapse the private predicate type to copied data.
#[cfg(any(test, feature = "test-support"))]
pub fn resolve_sort_predicate_for_test(
    eval: &mut super::eval::Context,
    predicate: Value,
) -> CapturedSortPredicate {
    match <super::eval::Context as SortRuntime>::resolve_sort_predicate(eval, predicate) {
        SortPredicate::ValueLt => CapturedSortPredicate::ValueLt,
        SortPredicate::Generic(function) => CapturedSortPredicate::Generic { function },
        SortPredicate::Subr {
            designator, subr, ..
        } => CapturedSortPredicate::Subr { designator, subr },
        SortPredicate::NumericLessp { subr, .. } => CapturedSortPredicate::NumericLessp { subr },
        SortPredicate::StringLessp { subr, .. } => CapturedSortPredicate::StringLessp { subr },
    }
}

#[cfg(test)]
#[cfg(feature = "jit")]
#[path = "tests/higher_order_callback_policy_test.rs"]
mod higher_order_callback_policy;

#[cfg(all(test, feature = "jit"))]
#[path = "tests/mapcar_activation_test.rs"]
mod mapcar_activation;

#[cfg(test)]
#[path = "tests/symbol_callee_test.rs"]
mod symbol_callee;

#[cfg(test)]
#[path = "tests/positioned_final_boundaries_test.rs"]
mod positioned_final_boundaries_tests;
