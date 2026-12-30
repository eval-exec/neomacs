use super::*;
use crate::emacs_core::bytecode::value_api::TaggedValueBytecodePolicyExt;
use crate::emacs_core::subr::{FixedMin1, SubrSpec};
#[doc(hidden)]
pub use neovm_value::error::{expect_args, expect_args_range};
use neovm_value::intern::{NIL_SYM_ID, T_SYM_ID, WellKnown};
use neovm_value::value::{ValueKind, VecLikeType};

/// Canonical production/unit descriptor (zero-allocation fixed 1-arg).
#[doc(hidden)]
pub static BUFFERP_SUBR: SubrSpec = crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
    "bufferp",
    |_ctx, value| Ok(Value::bool_val(value.is_buffer())),
    FixedMin1::One,
));

// Fixed spellings compared by the function probes, interned once per registry
// epoch. GNU holds these as the DEFSYM `Qlambda` and `Qmacro`; each probe
// compared against a freshly constructed symbol.
static LAMBDA_SYMBOL: WellKnown = WellKnown::Lambda;
static MACRO_SYMBOL: WellKnown = WellKnown::Macro;

#[doc(hidden)]
pub fn builtin_null_1(_eval: &mut super::eval::Context, arg: Value) -> EvalResult {
    Ok(Value::bool_val(arg.is_nil()))
}

#[doc(hidden)]
pub fn builtin_atom_1(_eval: &mut super::eval::Context, arg: Value) -> EvalResult {
    Ok(Value::bool_val(!arg.is_cons()))
}

#[doc(hidden)]
pub fn builtin_consp_1(_eval: &mut super::eval::Context, arg: Value) -> EvalResult {
    Ok(Value::bool_val(arg.is_cons()))
}

#[doc(hidden)]
pub fn builtin_listp_1(_eval: &mut super::eval::Context, arg: Value) -> EvalResult {
    Ok(Value::bool_val(arg.is_list()))
}

#[doc(hidden)]
pub fn builtin_nlistp_1(_eval: &mut super::eval::Context, arg: Value) -> EvalResult {
    Ok(Value::bool_val(!arg.is_list()))
}

#[doc(hidden)]
pub fn builtin_symbolp_1(eval: &mut super::eval::Context, arg: Value) -> EvalResult {
    Ok(Value::bool_val(arg.is_symbol(eval.symbol_mode())))
}

#[doc(hidden)]
pub fn builtin_numberp_1(_eval: &mut super::eval::Context, arg: Value) -> EvalResult {
    Ok(Value::bool_val(arg.is_number()))
}

#[doc(hidden)]
pub fn builtin_integerp_1(_eval: &mut super::eval::Context, arg: Value) -> EvalResult {
    Ok(Value::bool_val(arg.is_integer()))
}

#[doc(hidden)]
pub fn builtin_floatp_1(_eval: &mut super::eval::Context, arg: Value) -> EvalResult {
    Ok(Value::bool_val(arg.is_float()))
}

#[doc(hidden)]
pub fn builtin_stringp_1(_eval: &mut super::eval::Context, arg: Value) -> EvalResult {
    Ok(Value::bool_val(arg.is_string()))
}

#[doc(hidden)]
pub fn builtin_vectorp_1(_eval: &mut super::eval::Context, arg: Value) -> EvalResult {
    Ok(Value::bool_val(arg.is_vector()))
}

pub(crate) fn keywordp_swp(arg: Value, symbols_with_pos_enabled: bool) -> bool {
    arg.is_keyword(neovm_value::tagged::SymbolMode::from(
        symbols_with_pos_enabled,
    ))
}

#[doc(hidden)]
pub fn builtin_keywordp_1(eval: &mut super::eval::Context, arg: Value) -> EvalResult {
    Ok(Value::bool_val(keywordp_swp(
        arg,
        eval.symbols_with_pos_enabled,
    )))
}

#[doc(hidden)]
pub fn builtin_eq_2(eval: &mut super::eval::Context, left: Value, right: Value) -> EvalResult {
    Ok(Value::bool_val(eq_value_swp(
        &left,
        &right,
        eval.symbols_with_pos_enabled,
    )))
}

// ===========================================================================
// Type predicates
// ===========================================================================

// `list-of-strings-p', `integer-or-null-p' and `string-or-null-p' are NOT
// here: GNU has no DEFUN for them, only `defun's at lisp/subr.el:4768, :4809
// and :4762.  DIVERGENCES.md 148.

#[inline]
#[doc(hidden)]
pub fn builtin_integer_or_marker_p_1(val: Value) -> EvalResult {
    // Mirrors GNU `INTEGERP || MARKERP` (data.c). `INTEGERP`
    // covers both fixnums and bignums.
    let is_integer_or_marker = val.is_integer() || val.is_char() || super::marker::is_marker(&val);
    Ok(Value::bool_val(is_integer_or_marker))
}

#[doc(hidden)]
pub fn builtin_integer_or_marker_p(args: &[Value]) -> EvalResult {
    expect_args("integer-or-marker-p", &args, 1)?;
    builtin_integer_or_marker_p_1(args[0])
}

#[inline]
#[doc(hidden)]
pub fn builtin_number_or_marker_p_1(val: Value) -> EvalResult {
    // Mirrors GNU `NUMBERP || MARKERP` (data.c). `NUMBERP`
    // covers both fixnums, bignums, and floats.
    let is_number_or_marker =
        val.is_number() || val.as_char().is_some() || super::marker::is_marker(&val);
    Ok(Value::bool_val(is_number_or_marker))
}

#[doc(hidden)]
pub fn builtin_number_or_marker_p(args: &[Value]) -> EvalResult {
    expect_args("number-or-marker-p", &args, 1)?;
    builtin_number_or_marker_p_1(args[0])
}

#[inline]
#[doc(hidden)]
pub fn builtin_vector_or_char_table_p_1(val: Value) -> EvalResult {
    Ok(Value::bool_val(
        val.is_vector() || super::chartable::is_char_table(&val),
    ))
}

#[doc(hidden)]
pub fn builtin_vector_or_char_table_p(args: &[Value]) -> EvalResult {
    expect_args("vector-or-char-table-p", &args, 1)?;
    builtin_vector_or_char_table_p_1(args[0])
}

#[inline]
#[doc(hidden)]
pub fn builtin_characterp_1(val: Value) -> EvalResult {
    // Official Emacs: characterp accepts both Char values and integers
    // in the valid Unicode range (0..MAX_CHAR). Its obsolete second
    // argument is accepted for compatibility and ignored.
    let is_char = match val.kind() {
        ValueKind::Fixnum(n) => (0..=0x3F_FFFF).contains(&n), // MAX_CHAR in Emacs
        _ => false,
    };
    Ok(Value::bool_val(is_char))
}

#[doc(hidden)]
pub fn builtin_characterp(args: &[Value]) -> EvalResult {
    expect_args_range("characterp", &args, 1, 2)?;
    builtin_characterp_1(args[0])
}

// `char-uppercase-p' is NOT here either: it is `(defun char-uppercase-p
// (char) ...)' at lisp/simple.el:6683, and it asks the Unicode `lowercase'
// property rather than the case table's downcase mapping -- the two disagree
// for U+0130.  DIVERGENCES.md 148.

pub(super) fn is_lambda_form_list(value: &Value, symbols_with_pos_enabled: bool) -> bool {
    match value.kind() {
        ValueKind::Cons => {
            let pair_car = value.cons_car();
            neovm_value::value::eq_value_swp(
                &pair_car,
                &Value::symbol(&LAMBDA_SYMBOL),
                symbols_with_pos_enabled,
            )
        }
        _ => false,
    }
}

fn is_macro_marker_list(value: &Value, symbols_with_pos_enabled: bool) -> bool {
    match value.kind() {
        ValueKind::Cons => {
            let pair_car = value.cons_car();
            neovm_value::value::eq_value_swp(
                &pair_car,
                &Value::symbol(&MACRO_SYMBOL),
                symbols_with_pos_enabled,
            )
        }
        _ => false,
    }
}

fn is_runtime_function_object(value: &Value) -> bool {
    match value.kind() {
        ValueKind::Veclike(VecLikeType::Lambda)
        | ValueKind::Veclike(VecLikeType::ByteCode)
        | ValueKind::Veclike(VecLikeType::ModuleFunction) => true,
        ValueKind::Subr(_) | ValueKind::Veclike(VecLikeType::Subr) => {
            super::subr_info::subr_is_callable_function_value(value)
        }
        _ => false,
    }
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_functionp(eval: &mut super::eval::Context, args: &[Value]) -> EvalResult {
    expect_args("functionp", &args, 1)?;
    builtin_functionp_1(eval, args[0])
}

#[doc(hidden)]
pub fn value_is_function(eval: &super::eval::Context, arg: Value) -> bool {
    // GNU FUNCTIONP delegates to indirect_function, whose initial NILP is
    // physical even when nil's function cell contains a callable.
    if arg.is_nil() {
        return false;
    }
    let object = eval.unwrap_symbol(arg);
    if let Some(symbol) = match object.kind() {
        ValueKind::Nil => Some(NIL_SYM_ID),
        ValueKind::T => Some(T_SYM_ID),
        ValueKind::Symbol(id) => Some(id),
        _ => None,
    } {
        if let Some(function) = super::symbols::resolve_indirect_symbol_by_id_in_obarray_checked(
            &eval.obarray,
            symbol,
            eval.symbols_with_pos_enabled,
        )
        .map(|(_, value)| value)
        {
            if super::autoload::is_autoload_value(&function, eval.symbol_mode()) {
                // GNU FUNCTIONP accepts autoloads only with a raw nil TYPE.
                // Non-nil types include positioned symbols even in bare mode.
                list_to_vec(&function)
                    .and_then(|items| items.get(4).copied())
                    .unwrap_or(Value::NIL)
                    .is_nil()
            } else {
                is_runtime_function_object(&function)
                    || is_lambda_form_list(&function, eval.symbols_with_pos_enabled)
            }
        } else {
            false
        }
    } else {
        match object.kind() {
            ValueKind::Veclike(VecLikeType::Lambda)
            | ValueKind::Subr(_)
            | ValueKind::Veclike(VecLikeType::Subr)
            | ValueKind::Veclike(VecLikeType::ByteCode)
            | ValueKind::Veclike(VecLikeType::ModuleFunction) => {
                is_runtime_function_object(&object)
            }
            ValueKind::Cons => {
                !is_macro_marker_list(&object, eval.symbols_with_pos_enabled)
                    && is_lambda_form_list(&object, eval.symbols_with_pos_enabled)
            }
            _ => false,
        }
    }
}

#[doc(hidden)]
pub fn builtin_functionp_1(eval: &mut super::eval::Context, arg: Value) -> EvalResult {
    Ok(Value::bool_val(value_is_function(eval, arg)))
}

/// `(hash-table-p OBJECT)` -- zero-allocation 1-arg entry point.
#[inline]
#[doc(hidden)]
pub fn builtin_hash_table_p_1(arg: Value) -> EvalResult {
    Ok(Value::bool_val(arg.is_hash_table()))
}

#[doc(hidden)]
pub fn builtin_hash_table_p(args: &[Value]) -> EvalResult {
    expect_args("hash-table-p", &args, 1)?;
    builtin_hash_table_p_1(args[0])
}

pub(crate) fn builtin_type_of(
    args: &[Value],
    symbols: neovm_value::tagged::SymbolMode,
) -> EvalResult {
    expect_args("type-of", args, 1)?;
    // GNU Emacs `type-of` handles symbol, integer, subr directly,
    // then delegates to `cl-type-of` for everything else.
    match args[0].kind() {
        ValueKind::Nil | ValueKind::T | ValueKind::Symbol(_) => Ok(Value::symbol("symbol")),
        // GNU data.c:196-199 uses SYMBOLP here; cl-type-of retains the
        // physical symbol-with-pos type (data.c:212-236). Classify once.
        ValueKind::Veclike(VecLikeType::SymbolWithPos)
            if symbols == neovm_value::tagged::SymbolMode::Positioned =>
        {
            Ok(Value::symbol("symbol"))
        }
        // GNU `type-of` returns `integer` for both fixnums and bignums; only
        // `cl-type-of` distinguishes `bignum`.
        ValueKind::Fixnum(_) | ValueKind::Veclike(VecLikeType::Bignum) => {
            Ok(Value::symbol("integer"))
        }
        ValueKind::Subr(_) | ValueKind::Veclike(VecLikeType::Subr) => Ok(Value::symbol("subr")),
        _ => builtin_cl_type_of(args),
    }
}

/// `type-of` as registered: fixed arity 1, called straight off the bytecode
/// stack like GNU `funcall_subr`'s `a1` case (absent optionals arrive as nil).
/// Rust callers pass an explicit symbol policy to [`builtin_type_of`].
#[doc(hidden)]
pub fn builtin_type_of_with_ctx_1(
    ctx: &mut super::super::eval::Context,
    object: Value,
) -> EvalResult {
    let args: [Value; 1] = [object];
    builtin_type_of(&args, ctx.symbol_mode())
}

/// `type-of` and `cl-type-of` of a record, `None` for any other value: the
/// type slot (slot 0), or — GNU data.c:269-277 — when slot 0 is itself a
/// record with more than one slot, that record's slot 1 (the class name:
/// an EIEIO object's slot 0 is its `eieio--class` record). Reads only; the
/// JIT's GC-free `type-of` intrinsic answers records with it directly.
#[inline]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn record_type_of(value: Value) -> Option<Value> {
    let tag = value.as_record_data()?.first();
    if let Some(tv) = tag.as_ref().and_then(Value::as_record_data)
        && tv.len() > 1
    {
        return Some(tv.at(1));
    }
    Some(tag.unwrap_or_else(|| Value::symbol("record")))
}

#[doc(hidden)]
pub fn builtin_cl_type_of(args: &[Value]) -> EvalResult {
    expect_args("cl-type-of", args, 1)?;
    // Stale tagged pointer detection is not applicable with tagged pointers.
    if let Some(type_symbol) = record_type_of(args[0]) {
        return Ok(type_symbol);
    }
    // GNU's PVEC_FONT reports font-spec/font-entity/font-object from type-of
    // and cl-type-of. Neomacs specs/entities are public vectors while opened
    // font objects carry the opaque PVEC_FONT tag.
    if let Some(name) = neovm_value::display_vocab::font_value_type_symbol(&args[0]) {
        return Ok(Value::symbol(name));
    }
    let name = match args[0].kind() {
        ValueKind::Nil => "null",
        ValueKind::T => "boolean",
        ValueKind::Fixnum(_) => "fixnum",
        ValueKind::Float => "float",
        ValueKind::String => "string",
        ValueKind::Symbol(_) => "symbol",
        ValueKind::Cons => "cons",
        ValueKind::Veclike(VecLikeType::Vector) => "vector",
        ValueKind::Veclike(VecLikeType::BoolVector) => "bool-vector",
        ValueKind::Veclike(VecLikeType::CharTable) => "char-table",
        ValueKind::Veclike(VecLikeType::SubCharTable) => "sub-char-table",
        ValueKind::Veclike(VecLikeType::Record) => unreachable!(),
        ValueKind::Veclike(VecLikeType::Font) => "font-object",
        ValueKind::Veclike(VecLikeType::FontSpec) => "font-spec",
        ValueKind::Veclike(VecLikeType::FontEntity) => "font-entity",
        ValueKind::Veclike(VecLikeType::WindowConfiguration) => "window-configuration",
        ValueKind::Veclike(VecLikeType::TsParser) => "treesit-parser",
        ValueKind::Veclike(VecLikeType::TsNode) => "treesit-node",
        ValueKind::Veclike(VecLikeType::TsCompiledQuery) => "treesit-compiled-query",
        ValueKind::Veclike(VecLikeType::HashTable) => "hash-table",
        ValueKind::Veclike(VecLikeType::Obarray) => "obarray",
        // GNU `Fcl_type_of` (`src/data.c:243-246`): unevalled special forms
        // report `special-form`, callable subrs report `primitive-function`.
        ValueKind::Subr(_) | ValueKind::Veclike(VecLikeType::Subr) => {
            if super::subr_info::subr_is_callable_function_value(&args[0]) {
                "primitive-function"
            } else {
                "special-form"
            }
        }
        ValueKind::Veclike(VecLikeType::Lambda) | ValueKind::Veclike(VecLikeType::Macro) => {
            "interpreted-function"
        }
        ValueKind::Veclike(VecLikeType::ByteCode) => "byte-code-function",
        ValueKind::Veclike(VecLikeType::Marker) => "marker",
        ValueKind::Veclike(VecLikeType::Buffer) => "buffer",
        ValueKind::Veclike(VecLikeType::Overlay) => "overlay",
        ValueKind::Veclike(VecLikeType::Window) => "window",
        ValueKind::Veclike(VecLikeType::Frame) => "frame",
        ValueKind::Veclike(VecLikeType::Timer) => "timer",
        ValueKind::Veclike(VecLikeType::Process) => "process",
        ValueKind::Veclike(VecLikeType::Terminal) => "terminal",
        ValueKind::Veclike(VecLikeType::Xwidget) => "xwidget",
        ValueKind::Veclike(VecLikeType::XwidgetView) => "xwidget-view",
        // NeoMacs-only GC-managed shader-surface handle.
        ValueKind::Veclike(VecLikeType::SurfaceHandle) => "neomacs-surface",
        // NeoMacs-only GC-managed video-session handle.
        ValueKind::Veclike(VecLikeType::VideoHandle) => "neomacs-video",
        // GNU `Fcl_type_of` reports bignums as `bignum`.
        ValueKind::Veclike(VecLikeType::Bignum) => "bignum",
        // GNU `Fcl_type_of` reports symbol-with-pos as `symbol-with-pos`.
        ValueKind::Veclike(VecLikeType::SymbolWithPos) => "symbol-with-pos",
        ValueKind::Veclike(VecLikeType::Finalizer) => "finalizer",
        ValueKind::Veclike(VecLikeType::Sqlite) => "sqlite",
        ValueKind::Veclike(VecLikeType::Thread) => "thread",
        ValueKind::Veclike(VecLikeType::Mutex) => "mutex",
        ValueKind::Veclike(VecLikeType::CondVar) => "condition-variable",
        ValueKind::Veclike(VecLikeType::UserPtr) => "user-ptr",
        ValueKind::Veclike(VecLikeType::ModuleFunction) => "module-function",
        // GNU backtrace--locals exposes the real Qunbound symbol for a
        // currently void binding. It retains its normal symbol identity.
        ValueKind::Unbound => "symbol",
        ValueKind::Unknown => "unknown",
    };
    Ok(Value::symbol(name))
}

#[inline]
#[doc(hidden)]
pub fn builtin_sequencep_1(val: Value) -> EvalResult {
    // GNU: sequences are lists, vectors, strings, bool-vectors, char-tables.
    // Lambdas and records are NOT sequences.
    let is_seq = val.is_list()
        || val.is_vector()
        || val.is_string()
        || chartable::is_char_table(&val)
        || chartable::is_bool_vector(&val);
    Ok(Value::bool_val(is_seq))
}

#[doc(hidden)]
pub fn builtin_sequencep(args: &[Value]) -> EvalResult {
    expect_args("sequencep", &args, 1)?;
    builtin_sequencep_1(args[0])
}

#[doc(hidden)]
pub fn builtin_arrayp(args: &[Value]) -> EvalResult {
    expect_args("arrayp", &args, 1)?;
    // GNU: arrays are vectors, strings, char-tables, bool-vectors.
    // Records are NOT arrays.
    let is_arr = args[0].is_vector()
        || args[0].is_string()
        || chartable::is_char_table(&args[0])
        || chartable::is_bool_vector(&args[0]);
    Ok(Value::bool_val(is_arr))
}

// ===========================================================================
// Equality
// ===========================================================================

#[doc(hidden)]
pub fn builtin_eql_2(eval: &mut super::eval::Context, a: Value, b: Value) -> EvalResult {
    Ok(Value::bool_val(eql_value_swp(
        &a,
        &b,
        eval.symbols_with_pos_enabled,
    )))
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_equal(args: &[Value]) -> EvalResult {
    expect_args("equal", &args, 2)?;
    Ok(Value::bool_val(try_equal_value_swp(
        &args[0], &args[1], 0, false,
    )?))
}

#[inline(never)]
#[doc(hidden)]
pub fn builtin_equal_2(eval: &mut super::eval::Context, a: Value, b: Value) -> EvalResult {
    Ok(Value::bool_val(try_equal_value_swp(
        &a,
        &b,
        0,
        eval.symbols_with_pos_enabled,
    )?))
}

#[inline]
#[doc(hidden)]
pub fn builtin_function_equal_2(a: Value, b: Value) -> EvalResult {
    Ok(Value::bool_val(a.function_equal(b)))
}

#[doc(hidden)]
pub fn builtin_function_equal(args: &[Value]) -> EvalResult {
    expect_args("function-equal", &args, 2)?;
    builtin_function_equal_2(args[0], args[1])
}

#[inline]
#[doc(hidden)]
pub fn builtin_module_function_p_1(val: Value) -> EvalResult {
    Ok(Value::bool_val(val.is_module_function()))
}

#[doc(hidden)]
pub fn builtin_module_function_p(args: &[Value]) -> EvalResult {
    expect_args("module-function-p", &args, 1)?;
    builtin_module_function_p_1(args[0])
}

#[inline]
#[doc(hidden)]
pub fn builtin_user_ptrp_1(val: Value) -> EvalResult {
    Ok(Value::bool_val(val.is_user_ptr()))
}

#[doc(hidden)]
pub fn builtin_user_ptrp(args: &[Value]) -> EvalResult {
    expect_args("user-ptrp", &args, 1)?;
    builtin_user_ptrp_1(args[0])
}

#[doc(hidden)]
pub fn builtin_symbol_with_pos_p_1(_eval: &mut super::eval::Context, arg: Value) -> EvalResult {
    Ok(Value::bool_val(arg.is_symbol_with_pos()))
}

#[doc(hidden)]
pub fn builtin_symbol_with_pos_pos_1(_eval: &mut super::eval::Context, arg: Value) -> EvalResult {
    builtin_symbol_with_pos_pos_1_value(arg)
}

fn builtin_symbol_with_pos_pos_1_value(arg: Value) -> EvalResult {
    if let Some(pos) = arg.as_symbol_with_pos_pos() {
        Ok(Value::fixnum(pos))
    } else {
        Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("symbol-with-pos-p"), arg],
        ))
    }
}

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_char_equal(eval: &mut super::eval::Context, args: &[Value]) -> EvalResult {
    neovm_value::error::expect_args("char-equal", &args, 2)?;
    let arg = |i: usize| args.get(i).copied().unwrap_or(Value::NIL);
    builtin_char_equal_2(eval, arg(0), arg(1))
}
/// `char-equal` as registered: fixed arity 2, called straight off the bytecode
/// stack like GNU `funcall_subr`'s `a2` case (absent optionals arrive as nil).
/// The `Vec` entry point above serves Rust callers.
#[doc(hidden)]
pub fn builtin_char_equal_2(eval: &mut super::eval::Context, c1: Value, c2: Value) -> EvalResult {
    let args: [Value; 2] = [c1, c2];
    expect_args("char-equal", &args, 2)?;
    let left = expect_char_equal_code(&args[0])?;
    let right = expect_char_equal_code(&args[1])?;
    // GNU `Fchar_equal` (`editfns.c:4406`): equal characters always match; with
    // `case-fold-search` nil, only exact equality counts.
    if left == right {
        return Ok(Value::bool_val(true));
    }
    static CASE_FOLD_SEARCH: std::sync::OnceLock<neovm_value::intern::SymId> =
        std::sync::OnceLock::new();
    let case_fold_sym =
        *CASE_FOLD_SEARCH.get_or_init(|| neovm_value::intern::intern("case-fold-search"));
    let case_fold = eval
        .variables()
        .value_in_buffer(eval.edit.buffers.current_buffer(), case_fold_sym)
        .is_none_or(|v| !v.is_nil());
    if !case_fold {
        return Ok(Value::bool_val(false));
    }
    // GNU compares `downcase (i1) == downcase (i2)` using the current buffer's
    // downcase table (`editfns.c:4440`). Consult a custom case table first, then
    // fall through to the hardwired Unicode case-fold mapping.
    let casetab =
        crate::emacs_core::eval::case_tables::case_table_override_for_current_buffer(eval)?;
    if casetab.has_table() {
        let down_left = casetab
            .map(neovm_text::emacs_core::casetab::CaseMap::Down, left)
            .unwrap_or_else(|| downcase_char_code_emacs_compat(left));
        let down_right = casetab
            .map(neovm_text::emacs_core::casetab::CaseMap::Down, right)
            .unwrap_or_else(|| downcase_char_code_emacs_compat(right));
        return Ok(Value::bool_val(down_left == down_right));
    }
    match (char_equal_folded(left), char_equal_folded(right)) {
        (Some(a), Some(b)) => Ok(Value::bool_val(a == b)),
        _ => Ok(Value::bool_val(left == right)),
    }
}
