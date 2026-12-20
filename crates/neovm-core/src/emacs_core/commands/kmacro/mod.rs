//! Keyboard macro support -- macro metadata, counter state, and Lisp entry points.
//!
//! Provides Emacs-compatible keyboard macro functionality:
//! - `start-kbd-macro` / `end-kbd-macro` -- record key sequences
//! - `call-last-kbd-macro` -- replay the last recorded macro
//! - `execute-kbd-macro` -- execute a macro N times
//! - `name-last-kbd-macro` -- bind a macro to a symbol
//! - `insert-kbd-macro` -- insert macro definition as Lisp text
//! - `kbd-macro-query` -- interactive query during playback
//! - `store-kbd-macro-event` -- add event to the keyboard runtime's current recording
//! - `kmacro-set-counter` / `kmacro-add-counter` / `kmacro-set-format` -- counter ops
//! - `executing-kbd-macro-p` / `defining-kbd-macro-p` -- predicates
//! - `last-kbd-macro` -- retrieve last macro value
//! - `kmacro-p` -- predicate for macro values

use super::error::{EvalResult, Flow, signal};
use super::intern::resolve_sym;
use super::value::*;
// Split-era path restoration for the in-module test tree: the historical
// glob re-exported the value aliases; keep the public name crate-internal.
use crate::emacs_core::error::LispCondition;
use crate::emacs_core::error::{expect_args, expect_max_args, expect_min_args};
use crate::emacs_core::keyboard::CommandLoopHost;
#[allow(unused_imports)]
pub(crate) use neovm_value::heap_types::LispString;
use neovm_value::keyboard_pure::KEY_CHAR_META;
use neovm_value::strings_core::lisp_string_char_codes;
use std::collections::HashSet;

// ---------------------------------------------------------------------------
// Argument helpers (local copies, matching builtins.rs convention)
// ---------------------------------------------------------------------------

fn expect_int(value: &Value) -> Result<i64, Flow> {
    match value.kind() {
        ValueKind::Fixnum(n) => Ok(n),
        _other => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("integerp"), *value],
        )),
    }
}

fn prefix_numeric_value(value: &Value) -> i64 {
    crate::emacs_core::prefix::prefix_numeric_value(value)
}

// ---------------------------------------------------------------------------
// KmacroManager (plain data, defined in neovm-value)
// ---------------------------------------------------------------------------

pub use neovm_value::kmacro::KmacroManager;

// ===========================================================================
// Builtins (evaluator-dependent)
// ===========================================================================

/// `start-kbd-macro`'s copy of the macro it appends to: GNU checks the
/// current keyboard's `last-kbd-macro` is an array (`CHECK_VECTOR_OR_STRING`,
/// `src/macros.c:84-85`) and copies its events, a string's with the Meta
/// conversion (`src/macros.c:96-104`).
fn last_kbd_macro_or_array_error(eval: &super::eval::Context) -> Result<Vec<Value>, Flow> {
    let last = eval.last_kbd_macro();
    if !last.is_vector() && !last.is_string() {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("arrayp"), last],
        ));
    }
    resolve_macro_events(eval, &last)
}

fn execute_kbd_macro_iteration(eval: &mut super::eval::Context) -> EvalResult {
    eval.execute_kbd_macro_iteration_via_command_loop()
}

fn execute_kbd_macro_events_with_runtime_state(
    eval: &mut super::eval::Context,
    macro_events: &[Value],
    count: i64,
    loopfunc: Value,
) -> EvalResult {
    // GNU restores the invoking command's key sequence after running a macro,
    // so the executed macro events do not leak into `this-command-keys'
    // (`Fexecute_kbd_macro' saves/restores the command-loop key state). Snapshot
    // it here and restore afterwards.
    let saved_command_keys = eval.read_command_keys().to_vec();
    let result = eval.with_executing_kbd_macro_runtime(macro_events.to_vec(), |eval| {
        let mut repeat = count;
        let mut success_count = 0usize;
        loop {
            eval.reset_executing_kbd_macro_runtime_iteration();

            if !loopfunc.is_nil() {
                let cont = eval.apply(loopfunc, vec![])?;
                if !cont.is_truthy() {
                    break;
                }
            }

            execute_kbd_macro_iteration(eval)?;
            success_count += 1;
            eval.note_executing_kbd_macro_iteration(success_count);

            if repeat == 0 {
                continue;
            }
            repeat -= 1;
            if repeat == 0 {
                break;
            }
        }

        Ok(Value::NIL)
    });
    eval.set_read_command_keys(saved_command_keys);
    result
}

fn publish_kbd_macro_status(eval: &mut super::eval::Context, message: &str) -> EvalResult {
    super::builtins::dispatch_builtin(eval, "message", vec![Value::string(message)])
        .expect("`message` must remain a registered builtin")
}

fn start_kbd_macro_impl(
    eval: &mut super::eval::Context,
    append: bool,
    no_exec: bool,
) -> EvalResult {
    if eval.defining_kbd_macro() {
        return Err(signal(
            "error",
            vec![Value::string("Already defining kbd macro")],
        ));
    }
    let initial_events = if append {
        Some(last_kbd_macro_or_array_error(eval)?)
    } else {
        None
    };

    if let Some(ref initial_events) = initial_events
        && !no_exec
    {
        execute_kbd_macro_events_with_runtime_state(eval, initial_events, 1, Value::NIL)?;
    }

    publish_kbd_macro_status(
        eval,
        if append {
            "Appending to kbd macro..."
        } else {
            "Defining kbd macro..."
        },
    )?;
    eval.start_kbd_macro_runtime(initial_events.as_deref().unwrap_or_default())?;
    Ok(Value::NIL)
}

pub(crate) fn plan_execute_kbd_macro(
    eval: &super::eval::Context,
    args: &[Value],
) -> Result<(Vec<Value>, i64, Value), Flow> {
    expect_min_args("execute-kbd-macro", args, 1)?;
    expect_max_args("execute-kbd-macro", args, 3)?;
    let count = args.get(1).map_or(1, prefix_numeric_value);
    let loopfunc = args.get(2).copied().unwrap_or(Value::NIL);
    Ok((resolve_macro_events(eval, &args[0])?, count, loopfunc))
}

/// (start-kbd-macro &optional APPEND NO-EXEC) -> nil
///
/// Start recording a keyboard macro.  With non-nil APPEND, append to
/// the last macro instead of starting a new one.  Signals an error if
/// already recording.  With APPEND and nil NO-EXEC, replay the previous
/// macro before starting the new appended definition, matching GNU Emacs.
#[inline]
pub(crate) fn builtin_start_kbd_macro(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_start_kbd_macro_slice(eval, &args)
}

pub(crate) fn builtin_start_kbd_macro_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("start-kbd-macro", &args, 2)?;
    let append = args.first().is_some_and(|v| v.is_truthy());
    let no_exec = args.get(1).is_some_and(|v| v.is_truthy());
    start_kbd_macro_impl(eval, append, no_exec)?;
    Ok(Value::NIL)
}

/// (end-kbd-macro &optional REPEAT LOOPFUNC) -> nil
///
/// Stop recording a keyboard macro and optionally replay it.
#[inline]
pub(crate) fn builtin_end_kbd_macro(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_end_kbd_macro_slice(eval, &args)
}

pub(crate) fn builtin_end_kbd_macro_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("end-kbd-macro", &args, 2)?;
    let repeat = if let Some(value) = args.first() {
        expect_int(value).unwrap_or(1)
    } else {
        1
    };
    let loopfunc = args.get(1).copied().unwrap_or(Value::NIL);
    let recorded = eval.end_kbd_macro_runtime()?;
    publish_kbd_macro_status(eval, "Keyboard macro defined")?;
    if repeat == 0 {
        execute_kbd_macro_events_with_runtime_state(eval, &recorded, repeat, loopfunc)?;
    } else if repeat > 1 {
        execute_kbd_macro_events_with_runtime_state(eval, &recorded, repeat - 1, loopfunc)?;
    }
    Ok(Value::NIL)
}

/// (call-last-kbd-macro &optional REPEAT LOOPFUNC) -> nil
///
/// Execute the last keyboard macro.
#[inline]
pub(crate) fn builtin_call_last_kbd_macro(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_call_last_kbd_macro_slice(eval, &args)
}

pub(crate) fn builtin_call_last_kbd_macro_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("call-last-kbd-macro", &args, 2)?;
    if eval.defining_kbd_macro() {
        return Err(signal(
            "error",
            // GNU's `error' formats through `doprnt', which curves the
            // apostrophe of `src/macros.c:248' under the default
            // `text-quoting-style'.
            vec![Value::string(
                "Can\u{2019}t execute anonymous macro while defining one",
            )],
        ));
    }

    // GNU `Fcall_last_kbd_macro' (macros.c) executes the Lisp variable
    // `last-kbd-macro' (KVAR(current_kboard, Vlast_kbd_macro)), not an internal
    // field, so `(setq last-kbd-macro ...)' then call-last-kbd-macro works. A
    // nil value signals "No kbd macro has been defined".
    let kb = eval.current_kboard();
    let last = eval
        .kvar(
            kb,
            crate::emacs_core::forward::KeyboardVariable::LastKbdMacro,
        )
        .unwrap_or(Value::NIL);
    if last.is_nil() {
        return Err(signal(
            "error",
            vec![Value::string("No kbd macro has been defined")],
        ));
    }
    let macro_keys = resolve_macro_events(eval, &last)?;
    let repeat = args.first().map_or(1i64, prefix_numeric_value);
    let loopfunc = args.get(1).copied().unwrap_or(Value::NIL);
    // `Vthis_command = KVAR (current_kboard, Vlast_command)` (macros.c:242).
    let previous_last_command = eval
        .kvar(
            kb,
            crate::emacs_core::forward::KeyboardVariable::LastCommand,
        )
        .unwrap_or(Value::NIL);
    let macro_value = Value::vector(macro_keys.clone());
    eval.assign("this-command", previous_last_command);
    eval.assign("real-this-command", macro_value);
    let result = execute_kbd_macro_events_with_runtime_state(eval, &macro_keys, repeat, loopfunc);
    // macros.c:256 reads the keyboard current after the macro ran.
    if let Some(last_command) = eval.kvar(
        eval.current_kboard(),
        crate::emacs_core::forward::KeyboardVariable::LastCommand,
    ) {
        eval.assign("this-command", last_command);
    }
    result
}

/// (execute-kbd-macro MACRO &optional COUNT LOOPFUNC) -> nil
///
/// Execute MACRO (a vector, string, or symbol) COUNT times.
/// If MACRO is a symbol, its function definition is used.
#[inline]
pub(crate) fn builtin_execute_kbd_macro(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_execute_kbd_macro_slice(eval, &args)
}

pub(crate) fn builtin_execute_kbd_macro_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    let (macro_events, count, loopfunc) = plan_execute_kbd_macro(eval, &args)?;
    execute_kbd_macro_events_with_runtime_state(eval, &macro_events, count, loopfunc)
}

/// (name-last-kbd-macro SYMBOL) -> nil
///
/// Bind the last keyboard macro to SYMBOL as its function definition.
/// Signals an error if no macro has been recorded.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn name_last_kbd_macro_impl(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
    call_name: &'static str,
) -> EvalResult {
    expect_args(call_name, &args, 1)?;

    let name = match args[0].kind() {
        ValueKind::Symbol(id) => resolve_sym(id).to_owned(),
        ValueKind::String => args[0]
            .as_lisp_string()
            .map(|ls| crate::emacs_core::emacs_char::to_utf8_lossy(ls.as_bytes()))
            .expect("ValueKind::String must carry LispString payload"),
        _other => {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("symbolp"), args[0]],
            ));
        }
    };

    let macro_val = eval.last_kbd_macro();
    if macro_val.is_nil() {
        return Err(signal(
            "error",
            vec![Value::string("No keyboard macro has been defined")],
        ));
    }

    eval.obarray_view_mut()
        .set_symbol_function(&name, macro_val);
    Ok(Value::NIL)
}

/// (name-last-kbd-macro SYMBOL) -> nil
///
/// Bind the last keyboard macro to SYMBOL as its function definition.
/// Signals an error if no macro has been recorded.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_name_last_kbd_macro(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    name_last_kbd_macro_impl(eval, args, "name-last-kbd-macro")
}

/// (last-kbd-macro) -> last recorded macro vector or nil.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_last_kbd_macro(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    expect_args("last-kbd-macro", &args, 0)?;
    Ok(eval.last_kbd_macro())
}

/// (kmacro-p OBJECT) -> non-nil when OBJECT is a keyboard macro value.
///
/// Compatibility subset: accepts vector and string macro encodings.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_kmacro_p(args: Vec<Value>) -> EvalResult {
    expect_args("kmacro-p", &args, 1)?;
    Ok(Value::bool_val(args[0].is_vector() || args[0].is_string()))
}

/// (store-kbd-macro-event EVENT) -> nil
///
/// Add EVENT to the keyboard macro currently being recorded.
/// If not currently recording, this is a no-op.
#[inline]
pub(crate) fn builtin_store_kbd_macro_event(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_store_kbd_macro_event_slice(eval, &args)
}

pub(crate) fn builtin_store_kbd_macro_event_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("store-kbd-macro-event", &args, 1)?;
    eval.store_kbd_macro_runtime_event(args[0]);
    Ok(Value::NIL)
}

// ===========================================================================
// Internal helpers
// ===========================================================================

fn indirect_macro_function(eval: &super::eval::Context, value: &Value) -> Value {
    let mut current = *value;
    let mut seen = HashSet::new();

    loop {
        let Some(symbol_id) = (match current.kind() {
            ValueKind::Symbol(id) => Some(id),
            _ if current.bits() == Value::T.bits() => Some(super::intern::intern("t")),
            _ => None,
        }) else {
            return current;
        };

        if !seen.insert(symbol_id) {
            return current;
        }

        current = eval
            .obarray()
            .symbol_function_id(symbol_id)
            .unwrap_or(Value::NIL);
    }
}

/// Resolve a macro value the GNU `execute-kbd-macro` way:
/// follow symbol function indirections, then require a final string or vector.
fn resolve_macro_events(eval: &super::eval::Context, value: &Value) -> Result<Vec<Value>, Flow> {
    let resolved = indirect_macro_function(eval, value);
    if let Some(events) = resolved.as_vector_data() {
        return Ok(events.to_vec());
    }
    if let Some(string) = resolved.as_lisp_string() {
        let events = lisp_string_char_codes(string).into_iter().map(|code| {
            // GNU keyboard.c applies the historical Meta bit to Latin-1
            // string events. Emacs raw-byte characters retain their code.
            let event = match code {
                0x80..=0xff => KEY_CHAR_META | i64::from(code & 0x7f),
                _ => i64::from(code),
            };
            Value::fixnum(event)
        });
        return Ok(events.collect());
    }
    Err(signal(
        "error",
        vec![Value::string("Keyboard macros must be strings or vectors")],
    ))
}

// ===========================================================================
// Tests
// ===========================================================================
#[cfg(test)]
#[path = "tests/kmacro_test.rs"]
mod tests;

// ---------------------------------------------------------------------------
// Cold entry table (stage-4 K2 batch K7)
// ---------------------------------------------------------------------------
//
// The evaluator's VM byte-code dispatch enters these five bodies through one
// eval-declared PC2 table installed at `Context::new_inner`/`from_dump`; the
// bodies stay here because they drive the command loop and the core builtin
// dispatcher.
static CANONICAL_KMACRO_HOOKS: crate::emacs_core::eval::kmacro_hooks::KmacroHooks =
    crate::emacs_core::eval::kmacro_hooks::KmacroHooks::new(
        builtin_start_kbd_macro,
        builtin_end_kbd_macro,
        builtin_call_last_kbd_macro,
        builtin_execute_kbd_macro,
        builtin_store_kbd_macro_event,
    );

/// The one canonical keyboard-macro entry descriptor (published only by the
/// one core boot entry, peer follow-up F2).
pub(crate) fn canonical_kmacro_hooks() -> &'static crate::emacs_core::eval::kmacro_hooks::KmacroHooks
{
    &CANONICAL_KMACRO_HOOKS
}
