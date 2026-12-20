//! Subr/primitive introspection builtins.
//!
//! Provides type predicates and introspection for callable objects:
//! - `subrp`, `subr-name`, `subr-arity`
//! - `commandp`, `functionp`, `byte-code-function-p`, `closurep`
//! - `interpreted-function-p`, `special-form-p`, `macrop`
//! - `func-arity`, `indirect-function`

use crate::emacs_core::bytecode::function_slots::FormalMarkersExt as _;
use crate::emacs_core::bytecode::value_api::TaggedValueBytecodeExt;
use crate::emacs_core::eval::subr_abi::SubrObj;
use neovm_value::error::LispCondition;
use neovm_value::error::{EvalResult, signal};
use neovm_value::error::{expect_args, expect_max_args, expect_min_args};
use neovm_value::intern::WellKnown;
use neovm_value::intern::{SymId, intern, resolve_sym};
use neovm_value::tagged::SymbolMode;
use neovm_value::tagged::header::SubrDispatchKind;
use neovm_value::value::*;

// ---------------------------------------------------------------------------
// Argument helpers
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Context/public callable classification
// ---------------------------------------------------------------------------

/// Returns true if `name` is recognized by the evaluator's special-form
/// dispatch path.
///
/// This list mirrors `Context::try_special_form()` in `eval.rs`.
/// Only includes forms that are evaluator-owned by construction:
/// GNU C special forms, evaluator internals, and NeoVM-owned runtime forms.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn is_evaluator_special_form_name(name: &str) -> bool {
    super::eval::evaluator_dispatch_kind(name) == Some(SubrDispatchKind::SpecialForm)
        || matches!(name, "lambda" | "byte-code-literal")
}

/// Returns true for special forms exposed by `special-form-p`.
///
/// Emacs distinguishes evaluator internals from public special forms:
/// many evaluator-recognized constructs are macros/functions in user-visible
/// introspection.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn is_special_form(name: &str) -> bool {
    super::eval::evaluator_dispatch_kind(name) == Some(SubrDispatchKind::SpecialForm)
}

// ---------------------------------------------------------------------------
// Arity helpers
// ---------------------------------------------------------------------------

/// Build a cons cell `(MIN . MAX)` representing arity.
/// `max` of `None` means "many" (unbounded &rest), represented by the
/// symbol `many`.
// GNU's `Qmany` / `Qunevalled` / `Qmacro`: fixed spellings `subr-arity`
// probes on every arity query.
static MANY_SYMBOL: WellKnown = WellKnown::Many;
static UNEVALLED_SYMBOL: WellKnown = WellKnown::Unevalled;
static MACRO_SYMBOL: WellKnown = WellKnown::Macro;

fn arity_cons(min: usize, max: Option<usize>) -> Value {
    let min_val = Value::fixnum(min as i64);
    let max_val = match max {
        Some(n) => Value::fixnum(n as i64),
        None => Value::symbol(&MANY_SYMBOL),
    };
    Value::cons(min_val, max_val)
}

fn arity_unevalled(min: usize) -> Value {
    Value::cons(Value::fixnum(min as i64), Value::symbol(&UNEVALLED_SYMBOL))
}

fn macro_wrapper_payload(function: Value, symbol_mode: SymbolMode) -> Option<Value> {
    if function.is_cons()
        && function.cons_car().as_symbol_id(symbol_mode) == Some(MACRO_SYMBOL.id())
    {
        Some(function.cons_cdr())
    } else {
        None
    }
}

fn lambda_arity_from_arglist(
    function: Value,
    arglist: Value,
    symbol_mode: SymbolMode,
) -> EvalResult {
    use crate::emacs_core::bytecode::function_slots::{FormalMarkers, FormalRole};
    let markers = FormalMarkers::canonical();
    let mut syms_left = arglist;
    let mut minargs = 0;
    let mut maxargs = 0;
    let mut optional = false;

    while syms_left.is_cons() {
        let next = syms_left.cons_car();
        syms_left = syms_left.cons_cdr();
        let Some(symbol) = next.as_symbol_id(symbol_mode) else {
            return Err(signal(LispCondition::InvalidFunction, vec![function]));
        };

        match markers.classify(symbol) {
            FormalRole::RestMarker => return Ok(arity_cons(minargs, None)),
            FormalRole::OptionalMarker => optional = true,
            FormalRole::Variable => {
                if !optional {
                    minargs += 1;
                }
                maxargs += 1;
            }
        }
    }

    if !syms_left.is_nil() {
        return Err(signal(LispCondition::InvalidFunction, vec![function]));
    }

    Ok(arity_cons(minargs, Some(maxargs)))
}

fn lambda_arity_from_cons(function: Value, symbol_mode: SymbolMode) -> EvalResult {
    let syms_left = function.cons_cdr();
    if !syms_left.is_cons() {
        return Err(signal(LispCondition::InvalidFunction, vec![function]));
    }
    lambda_arity_from_arglist(function, syms_left.cons_car(), symbol_mode)
}

pub(crate) fn dispatch_subr_arity_value(name: &str) -> Value {
    let sym_id = intern(name);
    let Some(entry) = super::eval::lookup_global_subr_entry(sym_id) else {
        return arity_cons(0, None);
    };
    if entry.dispatch_kind == SubrDispatchKind::SpecialForm {
        arity_unevalled(entry.min_args as usize)
    } else {
        arity_cons(entry.min_args as usize, entry.max_args.map(usize::from))
    }
}

// ---------------------------------------------------------------------------
// Pure builtins (no evaluator access)
// ---------------------------------------------------------------------------

/// `(subr-name SUBR)` -- return the name of a subroutine as a string.
#[doc(hidden)]
#[inline]
pub fn builtin_subr_name(args: Vec<Value>) -> EvalResult {
    builtin_subr_name_slice(&args)
}

#[doc(hidden)]
pub fn builtin_subr_name_slice(args: &[Value]) -> EvalResult {
    expect_args("subr-name", &args, 1)?;
    match args[0].kind() {
        ValueKind::Subr(id) => Ok(Value::string(resolve_sym(id))),
        ValueKind::Veclike(VecLikeType::Subr) => {
            let id = args[0].as_subr_id().unwrap();
            Ok(Value::string(resolve_sym(id)))
        }
        _other => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("subrp"), args[0]],
        )),
    }
}

/// `(subr-arity SUBR)` -- return (MIN . MAX) cons cell for argument counts.
///
/// Reads arity from the canonical static subr registry (single source of truth).
#[cfg(test)]
pub(crate) fn builtin_subr_arity(ctx: &mut super::eval::Context, args: Vec<Value>) -> EvalResult {
    neovm_value::error::expect_args("subr-arity", &args, 1)?;
    let arg = |i: usize| args.get(i).copied().unwrap_or(Value::NIL);
    builtin_subr_arity_1(ctx, arg(0))
}
/// `subr-arity` as registered: fixed arity 1, called straight off the bytecode
/// stack like GNU `funcall_subr`'s `a1` case (absent optionals arrive as nil).
/// The `Vec` entry point above serves the unit tests.
#[doc(hidden)]
pub fn builtin_subr_arity_1(ctx: &mut super::eval::Context, subr: Value) -> EvalResult {
    let args: [Value; 1] = [subr];
    expect_args("subr-arity", &args, 1)?;
    match args[0].kind() {
        ValueKind::Subr(id) => Ok(subr_arity_from_registry(ctx, id)),
        ValueKind::Veclike(VecLikeType::Subr) => {
            let id = args[0].as_subr_id().unwrap();
            Ok(subr_arity_from_registry(ctx, id))
        }
        _other => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("subrp"), args[0]],
        )),
    }
}

/// Look up arity from the global subr table.
fn subr_arity_from_registry(_ctx: &super::eval::Context, sym_id: SymId) -> Value {
    let entry = super::eval::lookup_global_subr_entry(sym_id)
        .expect("a subr value must have a registered declaration");
    // GNU Emacs: special forms (UNEVALLED) return (MIN . unevalled).
    // The Elisp `special-form-p` checks `(eq (cdr (subr-arity x)) 'unevalled)`.
    if entry.dispatch_kind == SubrDispatchKind::SpecialForm {
        return arity_unevalled(entry.min_args as usize);
    }
    arity_cons(entry.min_args as usize, entry.max_args.map(usize::from))
}

/// `(native-comp-function-p OBJECT)` -- return t if OBJECT is a native-compiled
/// function object.
///
/// NeoVM does not currently model native-compiled function objects, so this
/// always returns nil.
#[doc(hidden)]
#[inline]
pub fn builtin_native_comp_function_p(args: Vec<Value>) -> EvalResult {
    builtin_native_comp_function_p_slice(&args)
}

#[doc(hidden)]
pub fn builtin_native_comp_function_p_slice(args: &[Value]) -> EvalResult {
    expect_args("native-comp-function-p", &args, 1)?;
    Ok(Value::NIL)
}

/// `(interpreted-function-p OBJECT)` -- return t if OBJECT is an interpreted
/// function (a Lambda that is NOT byte-compiled).
///
/// In our VM, any `Value::Lambda` is interpreted (as opposed to
/// `Value::ByteCode`).
#[doc(hidden)]
#[inline]
pub fn builtin_interpreted_function_p(args: Vec<Value>) -> EvalResult {
    builtin_interpreted_function_p_slice(&args)
}

#[doc(hidden)]
pub fn builtin_interpreted_function_p_slice(args: &[Value]) -> EvalResult {
    expect_args("interpreted-function-p", &args, 1)?;
    Ok(Value::bool_val(args[0].is_lambda()))
}

/// `(special-form-p OBJECT)` -- return t if OBJECT is a special form.
///
/// GNU Emacs (eval.c): checks if OBJECT is a symbol whose function cell
/// contains a subr with max_args == UNEVALLED.  NeoVM checks the symbol
/// name against the evaluator's special-form table.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_special_form_p(args: Vec<Value>, symbol_mode: SymbolMode) -> EvalResult {
    expect_args("special-form-p", &args, 1)?;
    let result = match symbol_mode.unwrap(args[0]).kind() {
        ValueKind::Symbol(id) => {
            super::eval::evaluator_dispatch_kind(resolve_sym(id))
                == Some(SubrDispatchKind::SpecialForm)
        }
        ValueKind::Subr(_) | ValueKind::Veclike(VecLikeType::Subr) => {
            subr_dispatch_kind_from_value(&args[0])
                .is_some_and(|kind| kind == SubrDispatchKind::SpecialForm)
        }
        _ => false,
    };
    Ok(Value::bool_val(result))
}

pub(crate) fn subr_dispatch_kind_from_value(value: &Value) -> Option<SubrDispatchKind> {
    // New path: look up from global table
    if let Some(sym_id) = value.as_subr_id()
        && let Some(entry) = super::eval::lookup_global_subr_entry(sym_id)
    {
        return Some(entry.dispatch_kind);
    }
    // Old heap path fallback
    if !matches!(value.kind(), ValueKind::Veclike(VecLikeType::Subr)) {
        return None;
    }
    let ptr = value.as_veclike_ptr()? as *const SubrObj;
    Some(unsafe { (*ptr).metadata().dispatch_kind() })
}

pub(crate) fn subr_is_callable_function_value(value: &Value) -> bool {
    subr_dispatch_kind_from_value(value).is_some_and(|kind| kind != SubrDispatchKind::SpecialForm)
}

// `macrop_check' is gone with the `macrop' subr it existed for: GNU has no
// C `macrop', only `(defun macrop (object) ...)' at lisp/subr.el:4793.
// DIVERGENCES.md 148.

/// `(commandp FUNCTION &optional FOR-CALL-INTERACTIVELY)` -- return t if
/// FUNCTION is an interactive command.
///
/// In our simplified VM, any callable value (lambda, subr, bytecode) is
/// treated as a potential command.  A more complete implementation would
/// check for an `interactive` declaration.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_commandp(args: Vec<Value>) -> EvalResult {
    expect_min_args("commandp", &args, 1)?;
    expect_max_args("commandp", &args, 2)?;
    Ok(Value::bool_val(args[0].is_function()))
}

/// `(func-arity FUNCTION)` -- return (MIN . MAX) for any callable.
///
/// Works for lambdas (reads `LambdaParams`), byte-code (reads `params`),
/// and subrs (reads from the canonical static `SymId` registry entry).
pub(crate) fn builtin_func_arity_ctx(
    ctx: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    let symbol_mode = ctx.symbol_mode();
    expect_args("func-arity", &args, 1)?;
    let original = args[0];
    let function = macro_wrapper_payload(original, symbol_mode).unwrap_or(original);
    if super::autoload::is_autoload_value(&function, symbol_mode) {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("symbolp"), function],
        ));
    }
    match function.kind() {
        ValueKind::Veclike(VecLikeType::Lambda) => {
            // GNU lambda_arity reads the live formal list under SYMBOLP/EQ.
            // The cached LambdaParams projection is independent of that policy.
            let arglist = function
                .closure_slot(neovm_value::tagged::header::CLOSURE_ARGLIST)
                .unwrap_or(Value::NIL);
            lambda_arity_from_arglist(function, arglist, symbol_mode)
        }
        ValueKind::Veclike(VecLikeType::ByteCode) => {
            let bc = function.get_bytecode_data().unwrap();
            use crate::emacs_core::bytecode::function_slots::FunctionParams;
            match bc.params() {
                FunctionParams::Stack(template) => Ok(Value::cons(
                    Value::fixnum(template.mandatory() as i64),
                    if template.rest().is_present() {
                        Value::symbol("many")
                    } else {
                        Value::fixnum(template.nonrest())
                    },
                )),
                FunctionParams::Dynamic(arglist) => {
                    lambda_arity_from_arglist(function, arglist.value(), symbol_mode)
                }
                FunctionParams::Named(params) => {
                    Ok(arity_cons(params.min_arity(), params.max_arity()))
                }
            }
        }
        ValueKind::Subr(id) => Ok(subr_arity_from_registry(ctx, id)),
        ValueKind::Veclike(VecLikeType::Subr) => {
            let id = function.as_subr_id().unwrap();
            Ok(subr_arity_from_registry(ctx, id))
        }
        ValueKind::Veclike(VecLikeType::Macro) => {
            // GNU lambda_arity reads the live formal list under SYMBOLP/EQ.
            // The cached LambdaParams projection is independent of that policy.
            let arglist = function
                .closure_slot(neovm_value::tagged::header::CLOSURE_ARGLIST)
                .unwrap_or(Value::NIL);
            lambda_arity_from_arglist(function, arglist, symbol_mode)
        }
        ValueKind::Cons
            if function.cons_car().as_symbol_id(symbol_mode) == Some(intern("lambda")) =>
        {
            lambda_arity_from_cons(function, symbol_mode)
        }
        _other => Err(signal(LispCondition::InvalidFunction, vec![original])),
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------
#[cfg(test)]
#[path = "tests/info_test.rs"]
mod tests;
