use super::*;
use crate::emacs_core::bytecode::ByteCodeFunctionExt;
use crate::emacs_core::bytecode::function_slots::BytecodeSlotErrorExt as _;
use crate::emacs_core::bytecode::value_api::TaggedValueBytecodeExt;
use crate::emacs_core::bytecode::value_api::TaggedValueBytecodePolicyExt;
use crate::emacs_core::eval::{
    push_scratch_gc_root, restore_scratch_gc_roots, save_scratch_gc_roots,
};
use crate::emacs_core::jit::RuntimeStateTieringExt;
use malachite::integer::Integer;
use neovm_edit::buffer::{CharLen, CharRange, LispCharPos1};
#[doc(hidden)]
pub use neovm_value::error::{
    FlowKind, FlowResultExt, expect_args, expect_args_range, expect_fixnum, expect_max_args,
    expect_min_args,
};
use neovm_value::intern::WellKnown;
use neovm_value::intern::{NIL_SYM_ID, T_SYM_ID, intern, is_canonical_id};
use neovm_value::symbol::{FunctionCellSnapshot, Obarray, SymbolPlistSnapshot};
use neovm_value::tagged::SymbolMode;
use neovm_value::tagged::header::ByteCodeSlotObject;

/// GNU `init_obarray_once` creates the initial obarray with size_bits = 15.
pub(crate) const GNU_INITIAL_OBARRAY_SIZE: usize = 1 << 15;

// ===========================================================================
// Symbol operations (need evaluator for obarray access)
// ===========================================================================

#[doc(hidden)]
pub use neovm_value::value::symbol_id;

#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn symbol_id_checked(value: &Value, symbols_with_pos_enabled: bool) -> Option<SymId> {
    let mode = if symbols_with_pos_enabled {
        SymbolMode::Positioned
    } else {
        SymbolMode::Bare
    };
    let id = symbol_id(value, mode);
    if id.is_none() && mode == SymbolMode::Bare {
        // Preserve the old projection's capture dependency for wrong-type veclikes.
        let _ = value.as_veclike_ptr();
    }
    id
}

#[inline(never)]
pub(crate) fn expect_symbol_id_checked(
    value: &Value,
    symbols_with_pos_enabled: bool,
) -> Result<SymId, Flow> {
    symbol_id_checked(value, symbols_with_pos_enabled).ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("symbolp"), *value],
        )
    })
}

fn overriding_plist_environment_symbol() -> SymId {
    static SYM: std::sync::OnceLock<SymId> = std::sync::OnceLock::new();
    *SYM.get_or_init(|| intern("overriding-plist-environment"))
}

fn assq_cdr_swp(key: &Value, alist: Value, symbols_with_pos_enabled: bool) -> Option<Value> {
    let mut cursor = alist;
    while cursor.is_cons() {
        let entry = cursor.cons_car();
        if entry.is_cons() && eq_value_swp(key, &entry.cons_car(), symbols_with_pos_enabled) {
            return Some(entry.cons_cdr());
        }
        cursor = cursor.cons_cdr();
    }
    None
}

fn value_from_symbol_id(id: SymId) -> Value {
    if is_canonical_id(id) {
        if id == NIL_SYM_ID {
            return Value::NIL;
        }
        if id == T_SYM_ID {
            return Value::T;
        }
        let name = resolve_sym(id);
        if name.starts_with(':') {
            return Value::from_kw_id(id);
        }
    }
    Value::from_sym_id(id)
}

pub(crate) trait MacroexpandRuntime {
    fn symbol_mode(&self) -> SymbolMode;
    fn symbol_function_by_id(&self, symbol: SymId) -> Option<Value>;
    fn autoload_do_load_macro(&mut self, autoload: Value, head: Value) -> Result<(), Flow>;
    /// As autoload_do_load_macro, but keeps `rooted_form` GC-rooted for the
    /// load's duration: on macroexpand iterations >= 2 the in-flight
    /// expansion is a fresh unrooted cons structure that the load's GCs
    /// would otherwise free before the caller expands it further.
    fn autoload_do_load_macro_rooting(
        &mut self,
        autoload: Value,
        head: Value,
        rooted_form: Value,
    ) -> Result<(), Flow> {
        let _ = rooted_form;
        self.autoload_do_load_macro(autoload, head)
    }
    fn apply_macro_function(
        &mut self,
        form: Value,
        definition: Value,
        args: Vec<Value>,
        environment: Option<Value>,
    ) -> Result<Value, Flow>;
}

impl MacroexpandRuntime for super::eval::Context {
    fn symbol_mode(&self) -> SymbolMode {
        super::eval::Context::symbol_mode(self)
    }
    fn symbol_function_by_id(&self, symbol: SymId) -> Option<Value> {
        symbol_function_cell_in_obarray(self.obarray(), symbol)
    }

    fn autoload_do_load_macro(&mut self, autoload: Value, head: Value) -> Result<(), Flow> {
        let _ = super::autoload::builtin_autoload_do_load(
            self,
            vec![autoload, head, Value::symbol("macro")],
        )?;
        Ok(())
    }

    fn autoload_do_load_macro_rooting(
        &mut self,
        autoload: Value,
        head: Value,
        rooted_form: Value,
    ) -> Result<(), Flow> {
        let root_scope = self.save_specpdl_roots();
        self.push_specpdl_root(rooted_form);
        let result = self.autoload_do_load_macro(autoload, head);
        self.restore_specpdl_roots(root_scope);
        result
    }

    fn apply_macro_function(
        &mut self,
        form: Value,
        definition: Value,
        args: Vec<Value>,
        environment: Option<Value>,
    ) -> Result<Value, Flow> {
        self.expand_macro_for_macroexpand(form, definition, args, environment)
    }
}

pub(crate) fn constant_set_outcome_in_obarray(
    obarray: &Obarray,
    symbol: SymId,
    symbol_arg: Value,
    new_value: Value,
) -> Option<EvalResult> {
    use neovm_value::symbol::ConstantWrite;
    match obarray.classify_constant_write(symbol, new_value) {
        ConstantWrite::Writable => None,
        // GNU `set_internal` returns the new value without storing.
        ConstantWrite::KeywordSelfAssign => Some(Ok(new_value)),
        ConstantWrite::Refused => Some(Err(signal(
            LispCondition::SettingConstant,
            vec![symbol_arg],
        ))),
    }
}

pub(crate) fn expect_symbol_id(value: &Value, mode: SymbolMode) -> Result<SymId, Flow> {
    symbol_id(value, mode).ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("symbolp"), *value],
        )
    })
}

pub(crate) fn is_canonical_symbol_id(id: SymId) -> bool {
    is_canonical_id(id)
}

#[doc(hidden)]
pub fn resolve_variable_alias_id_in_obarray(
    obarray: &Obarray,
    symbol: SymId,
) -> Result<SymId, Flow> {
    // Phase 3 of the symbol-redirect refactor: walk via the new
    // `flags.redirect() == Varalias` + `val.alias` path through
    // `Obarray::indirect_variable_id`. Mirrors GNU's
    // `indirect_variable` (`src/data.c:1284-1301`) and the `goto
    // start` loop in `find_symbol_value` (`src/data.c:1593-1595`).
    //
    // Returns the chain terminus on success, or
    // `cyclic-variable-indirection` if a cycle is detected via Floyd's
    // tortoise/hare.
    obarray.indirect_variable_id(symbol).ok_or_else(|| {
        signal(
            LispCondition::CyclicVariableIndirection,
            vec![Value::from_sym_id(symbol)],
        )
    })
}

pub(crate) fn resolve_variable_alias_id(
    eval: &super::eval::Context,
    symbol: SymId,
) -> Result<SymId, Flow> {
    resolve_variable_alias_id_in_obarray(&eval.obarray, symbol)
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn resolve_variable_alias_name(
    eval: &super::eval::Context,
    name: &str,
) -> Result<String, Flow> {
    resolve_variable_alias_name_in_obarray(&eval.obarray, name)
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn resolve_variable_alias_name_in_obarray(
    obarray: &Obarray,
    name: &str,
) -> Result<String, Flow> {
    Ok(resolve_sym(resolve_variable_alias_id_in_obarray(obarray, intern(name))?).to_string())
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn would_create_variable_alias_cycle(eval: &super::eval::Context, new: &str, old: &str) -> bool {
    would_create_variable_alias_cycle_in_obarray(eval.obarray(), intern(new), intern(old))
}

pub(crate) fn would_create_variable_alias_cycle_in_obarray(
    obarray: &Obarray,
    new_symbol: SymId,
    old_symbol: SymId,
) -> bool {
    // Phase 3: walk via the new redirect tag instead of the legacy
    // SymbolValue enum. Mirrors GNU `Fdefvaralias`'s base-chain walk
    // (`src/eval.c:631-726`).
    let mut current = old_symbol;
    loop {
        if current == new_symbol {
            return true;
        }
        match obarray
            .get_by_id(current)
            .and_then(|sym| sym.alias_target())
        {
            Some(target) => current = target,
            None => return false,
        }
    }
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_boundp(eval: &mut super::eval::Context, args: Vec<Value>) -> EvalResult {
    expect_args("boundp", &args, 1)?;
    builtin_boundp_1(eval, args[0])
}

typed_subr! {
    #[doc(hidden)]
    pub fn builtin_boundp_1(eval, symbol: SymId) -> EvalResult {
        boundp_in(eval, symbol)
    }
}

/// `boundp`'s body: it only reads the obarray and the current buffer, so it
/// takes a shared borrow -- which is what lets it serve as the builtin's
/// leaf too (`builtins::leaves`).
pub(crate) fn boundp_in(eval: &super::eval::Context, symbol: SymId) -> EvalResult {
    let obarray = eval.obarray();
    let resolved = resolve_variable_alias_id_in_obarray(obarray, symbol)?;
    // `boundp` runs constantly (font-lock/redisplay); a global (non-Localized)
    // symbol is never in any local_var_alist, so skip the per-buffer scan.
    let localized = obarray.is_localized(resolved);
    // specbind writes directly to obarray, so no dynamic stack lookup needed.
    if let Some(buf) = eval.edit.buffers.current_buffer()
        && let Some(binding) = buf.get_buffer_local_binding_by_sym_id_gated(resolved, localized)
    {
        return Ok(Value::bool_val(binding.as_value().is_some()));
    }
    Ok(Value::bool_val(
        obarray.boundp_id_with(resolved, |fwd| host_projected_boundp(eval, resolved, fwd))
            || obarray.is_constant_id(resolved),
    ))
}

/// `boundp` of a host-projected forwarded cell. A thread projection is
/// bound as the variable it projects is in the current buffer; any other
/// forwarded cell always is.
#[cold]
#[inline(never)]
fn host_projected_boundp(
    eval: &super::eval::Context,
    resolved: SymId,
    fwd: neovm_value::forward::FwdRef,
) -> bool {
    fwd.thread_projection().is_none()
        || matches!(
            eval.find_symbol_value_by_id(resolved),
            Ok(crate::emacs_core::eval::SymbolValueLookup::Bound(_))
        )
}

#[doc(hidden)]
#[inline]
pub fn builtin_obarrayp(args: Vec<Value>) -> EvalResult {
    builtin_obarrayp_slice(&args)
}

#[doc(hidden)]
pub fn builtin_obarrayp_slice(args: &[Value]) -> EvalResult {
    expect_args("obarrayp", &args, 1)?;
    Ok(Value::bool_val(is_obarray_value(args[0])))
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_special_variable_p(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    expect_args("special-variable-p", &args, 1)?;
    builtin_special_variable_p_1(eval, args[0])
}

typed_subr! {
    #[doc(hidden)]
    pub fn builtin_special_variable_p_1(eval, symbol: SymId) -> EvalResult {
        // Match GNU eval.c Fspecial_variable_p: this is a direct declared-special
        // bit test on the symbol itself, not an alias walk and not a constant
        // check.  Canonical keywords become special when materialized in the
        // initial obarray, mirroring lread.c intern_sym.
        eval.obarray_mut().ensure_interned_global_id(symbol);
        Ok(Value::bool_val(eval.obarray().is_special_id(symbol)))
    }
}

#[doc(hidden)]
#[inline]
pub fn builtin_internal_define_uninitialized_variable(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_internal_define_uninitialized_variable_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_internal_define_uninitialized_variable_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args_range("internal--define-uninitialized-variable", &args, 1, 2)?;
    let symbol = SymId::from_value(eval, args[0])?;
    let documentation = args.get(1).copied().unwrap_or(Value::NIL);

    if !eval.obarray().is_special_id(symbol) && eval.lexbound_p_in_specpdl(symbol) {
        return Err(signal(
            "error",
            vec![
                Value::string("Defining as dynamic an already lexical var"),
                args[0],
            ],
        ));
    }

    eval.note_macro_expansion_mutation();
    eval.obarray_mut().make_special_id(symbol);

    if !documentation.is_nil() {
        eval.obarray_mut().put_property_id(
            symbol,
            intern("variable-documentation"),
            documentation,
        )?;
    }

    // GNU `Finternal__define_uninitialized_variable` (eval.c:913) calls
    // LOADHIST_ATTACH(symbol), recording the bare defvar/defconst symbol on
    // current-load-list so it appears in the file's `load-history` entry.
    // The typed recorder self-guards on file-load context, so this is a no-op
    // outside a load.
    eval.record_load_history_entry(crate::emacs_core::eval::LoadHistoryEntry::Variable(symbol));

    Ok(Value::NIL)
}

#[doc(hidden)]
#[inline]
pub fn builtin_defvaralias(eval: &mut super::eval::Context, args: Vec<Value>) -> EvalResult {
    builtin_defvaralias_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_defvaralias_slice(eval: &mut super::eval::Context, args: &[Value]) -> EvalResult {
    let state_change = defvaralias_impl(eval, args)?;
    // GNU order (`eval.c:Fdefvaralias`): after validation and possible value
    // migration, notify watchers while NEW-ALIAS is still in its old state;
    // only then install the alias edge and write variable-documentation.
    eval.run_variable_watchers_by_id(
        state_change.previous_target_id,
        &state_change.base_variable,
        &Value::NIL,
        "defvaralias",
    )?;
    install_defvaralias_state(eval, &state_change);
    eval.invalidate_display_var_fingerprint_memo();
    eval.watchers.clear_watchers(state_change.alias_id);
    eval.obarray
        .note_watchers_changed(state_change.alias_id, false);
    // GNU `Fdefvaralias` treats the alias as a variable definition in its own
    // right: `LOADHIST_ATTACH (new_alias)` records the bare alias symbol after
    // the alias edge is installed and before its documentation is written.
    // This provenance is deliberately independent of the base variable.
    eval.record_load_history_entry(crate::emacs_core::eval::LoadHistoryEntry::Variable(
        state_change.alias_id,
    ));
    builtin_put(
        eval,
        vec![
            args[0],
            Value::symbol("variable-documentation"),
            state_change.docstring,
        ],
    )?;
    Ok(state_change.result)
}

/// GNU's signal for each way `Fdefvaralias` can refuse (`src/eval.c:647-679`).
///
/// `Cycle` is the one arm whose data is the BASE variable rather than the new
/// alias's name, which is why this is a match rather than one format string.
fn make_alias_error_signal(
    error: neovm_value::symbol::MakeAliasError,
    new_name: &str,
    base_variable: Value,
) -> Flow {
    use neovm_value::symbol::MakeAliasError;
    match error {
        MakeAliasError::Constant => signal(
            "error",
            vec![Value::string(format!(
                "Cannot make a constant an alias: {new_name}"
            ))],
        ),
        MakeAliasError::Cycle => signal(
            LispCondition::CyclicVariableIndirection,
            vec![base_variable],
        ),
        MakeAliasError::Forwarded => signal(
            "error",
            vec![Value::string(format!(
                "Cannot make a built-in variable an alias: {new_name}"
            ))],
        ),
        MakeAliasError::Localized => signal(
            "error",
            vec![Value::string(format!(
                // GNU's `error' runs its format string through `doprnt',
                // which applies `text-quoting-style' -- so the apostrophe in
                // the C source at `src/eval.c:672' reaches Lisp as U+2019.
                // Measured under GNU 31.0.90 `-Q --batch':
                //   "Don\u{2019}t know how to make a buffer-local variable an alias: l170z"
                "Don\u{2019}t know how to make a buffer-local variable an alias: {new_name}"
            ))],
        ),
        MakeAliasError::LetBound => signal(
            "error",
            vec![Value::string(format!(
                // `src/eval.c:709-710`, through the same `doprnt`
                // `text-quoting-style` path as the LOCALIZED message above.
                // Measured under GNU 31.0.90 `-Q --batch` (`tmp/l183-p6.el`):
                //   "Don\u{2019}t know how to make a let-bound variable an alias: l183p"
                "Don\u{2019}t know how to make a let-bound variable an alias: {new_name}"
            ))],
        ),
    }
}

pub(crate) struct DefvaraliasStateChange {
    pub(crate) alias_id: SymId,
    pub(crate) base_id: SymId,
    pub(crate) previous_target_id: SymId,
    pub(crate) base_variable: Value,
    pub(crate) docstring: Value,
    pub(crate) result: Value,
}

pub(crate) fn defvaralias_impl(
    ctx: &mut crate::emacs_core::eval::Context,
    args: &[Value],
) -> Result<DefvaraliasStateChange, Flow> {
    expect_args_range("defvaralias", &args, 2, 3)?;
    let new_symbol = SymId::from_value(ctx, args[0])?;
    let old_symbol = SymId::from_value(ctx, args[1])?;
    let new_name = resolve_sym(new_symbol).to_string();
    // GNU's four refusals, from the one place that spells them
    // (`src/eval.c:647-679`).  Reaching them through the closed
    // [`MakeAliasError`] is what stops this subr from validating a subset
    // again: adding a fifth reason to the enum breaks this match.
    if let Err(error) = ctx.obarray.check_variable_alias(new_symbol, old_symbol) {
        return Err(make_alias_error_signal(error, &new_name, args[1]));
    }
    let previous_target_id = resolve_variable_alias_id_in_obarray(&ctx.obarray, new_symbol)?;
    // GNU's `if (NILP (Fboundp (base_variable)))` migration arm
    // (`src/eval.c:679-685`).  Its `else if` twin -- the "Overwriting value of
    // X by aliasing to Y" warning (`:686-701`) -- is measured missing and
    // recorded in ledger 183 rather than added: it calls `display-warning`,
    // which is Lisp, and 141 unit tests reach this primitive on a bare
    // `Context` where no Lisp is loaded.
    // GNU's `Fboundp (base_variable)` and `find_symbol_value (new_alias)`
    // (`src/eval.c:679-690`) are VISIBLE reads: Fboundp counts a
    // buffer-local binding even when the default is void, and
    // find_symbol_value sees the live dynamic binding. The buffer-blind
    // default read made a base with a buffer-local binding but a void
    // default look unbound, so the value was wrongly migrated into its
    // default (GNU leaves it void).
    if ctx.builtin_var_value(old_symbol).is_none()
        && let Some(alias_value) = ctx.builtin_var_value(new_symbol)
    {
        let target = resolve_variable_alias_id_in_obarray(&ctx.obarray, old_symbol)?;
        ctx.store_variable(target, alias_value);
        ctx.publish_runtime_binding_write_by_resolved_id(target, alias_value);
    }
    // GNU's fifth refusal, and it is deliberately down here: the specpdl scan
    // runs AFTER the value migration above and after the "Overwriting value"
    // warning (`src/eval.c:702-711`), so a refused `defvaralias` has already
    // moved a value into an unbound BASE.  Measured in both editors
    // (`tmp/l183-p7.el`).
    if ctx.symbol_is_let_bound(new_symbol) {
        return Err(make_alias_error_signal(
            neovm_value::symbol::MakeAliasError::LetBound,
            &new_name,
            args[1],
        ));
    }
    ctx.note_macro_expansion_mutation();
    let docstring = args.get(2).cloned().unwrap_or(Value::NIL);
    Ok(DefvaraliasStateChange {
        alias_id: new_symbol,
        base_id: old_symbol,
        previous_target_id,
        base_variable: args[1],
        docstring,
        result: args[1],
    })
}

pub(crate) fn install_defvaralias_state(
    ctx: &mut crate::emacs_core::eval::Context,
    state_change: &DefvaraliasStateChange,
) {
    ctx.obarray.make_special_id(state_change.alias_id);
    // `defvaralias` refused forwarded and buffer-local NEW-ALIAS cells
    // before this state change was built.
    let old_owner_value = ctx.owner_alias_redirect_value(state_change.alias_id);
    let installed = ctx
        .obarray
        .make_alias(state_change.alias_id, state_change.base_id);
    debug_assert!(installed.is_ok(), "defvaralias checked the redirect");
    if let Some(old_value) = old_owner_value {
        ctx.finish_owner_alias_redirect(state_change.alias_id, old_value);
    }
    ctx.obarray.make_special_id(state_change.base_id);
    ctx.mark_user_test_gc_settings_volatile_if_gc_symbol(state_change.alias_id);
    ctx.refresh_gc_runtime_settings_after_change_by_id(state_change.alias_id);
    if neovm_edit::buffer::buffer::variable_affects_display_by_sym_id(state_change.alias_id) {
        ctx.invalidate_display_var_fingerprint_memo();
    }
}

#[doc(hidden)]
#[inline]
pub fn builtin_indirect_variable(eval: &mut super::eval::Context, args: Vec<Value>) -> EvalResult {
    builtin_indirect_variable_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_indirect_variable_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("indirect-variable", &args, 1)?;
    let obarray = eval.obarray();
    let Some(symbol) = symbol_id(&args[0], eval.symbol_mode()) else {
        return Ok(args[0]);
    };
    let resolved = resolve_variable_alias_id_in_obarray(obarray, symbol)?;
    Ok(value_from_symbol_id(resolved))
}

#[doc(hidden)]
#[inline]
pub fn builtin_internal_delete_indirect_variable(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_internal_delete_indirect_variable_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_internal_delete_indirect_variable_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("internal-delete-indirect-variable", &args, 1)?;
    let symbol = SymId::from_value(eval, args[0])?;
    if !eval.obarray().is_alias_id(symbol) {
        return Err(signal(
            "error",
            vec![
                Value::string("Cannot undeclare a variable that is not an alias"),
                args[0],
            ],
        ));
    }

    eval.note_macro_expansion_mutation();
    eval.obarray_mut().delete_variable_alias_id(symbol);
    eval.obarray_mut()
        .put_property_id(symbol, intern("variable-documentation"), Value::NIL)?;
    eval.makunbound_runtime_binding_by_id(symbol);
    if neovm_edit::buffer::buffer::variable_affects_display_by_sym_id(symbol) {
        eval.invalidate_display_var_fingerprint_memo();
    }
    Ok(args[0])
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_fboundp(eval: &mut super::eval::Context, args: Vec<Value>) -> EvalResult {
    expect_args("fboundp", &args, 1)?;
    builtin_fboundp_1(eval, args[0])
}

typed_subr! {
    #[doc(hidden)]
    pub fn builtin_fboundp_1(eval, symbol: SymId) -> EvalResult {
        Ok(Value::bool_val(function_cell_is_bound(eval.obarray(), symbol)))
    }
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_symbol_value(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    expect_args("symbol-value", &args, 1)?;
    builtin_symbol_value_1(eval, args[0])
}

#[inline(never)]
#[doc(hidden)]
pub fn builtin_symbol_value_1(eval: &mut super::eval::Context, symbol_value: Value) -> EvalResult {
    // The void-variable error reports the argument as given (a
    // symbol-with-pos keeps its wrapper), so extraction keeps the raw arg.
    let symbol = SymId::from_value(eval, symbol_value)?;
    match eval.visible_runtime_variable_value_by_id(symbol)? {
        Some(value) => Ok(value),
        None => Err(signal(LispCondition::VoidVariable, vec![symbol_value])),
    }
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_symbol_function(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    expect_args("symbol-function", &args, 1)?;
    symbol_function_impl_1_checked(eval.obarray(), args[0], eval.symbols_with_pos_enabled)
}

typed_subr! {
    #[doc(hidden)]
    pub fn builtin_symbol_function_1(eval, symbol: SymId) -> EvalResult {
        symbol_function_by_id(eval.obarray(), symbol)
    }
}

/// Obarray-only implementation shared by `builtin_symbol_function` and doc.rs.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn symbol_function_impl(obarray: &Obarray, args: Vec<Value>) -> EvalResult {
    expect_args("symbol-function", &args, 1)?;
    symbol_function_impl_1(obarray, args[0])
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn symbol_function_impl_1(obarray: &Obarray, arg: Value) -> EvalResult {
    symbol_function_impl_1_checked(obarray, arg, false)
}

pub(crate) fn symbol_function_impl_1_checked(
    obarray: &Obarray,
    arg: Value,
    symbols_with_pos_enabled: bool,
) -> EvalResult {
    let symbol = expect_symbol_id_checked(&arg, symbols_with_pos_enabled)?;
    symbol_function_by_id(obarray, symbol)
}

/// `symbol-function` after symbol extraction: the function cell by identity.
#[inline(never)]
pub(crate) fn symbol_function_by_id(obarray: &Obarray, symbol: SymId) -> EvalResult {
    if obarray.is_function_unbound_id(symbol) {
        return Ok(Value::NIL);
    }

    if let Some(function) = obarray.symbol_function_id(symbol) {
        return Ok(function);
    }

    if !is_canonical_symbol_id(symbol) {
        return Ok(Value::NIL);
    }

    Ok(symbol_function_cell_in_obarray(obarray, symbol).unwrap_or(Value::NIL))
}

#[doc(hidden)]
pub fn builtin_func_arity(eval: &mut super::eval::Context, args: Vec<Value>) -> EvalResult {
    expect_args("func-arity", &args, 1)?;
    builtin_func_arity_1(eval, args[0])
}

#[doc(hidden)]
pub fn builtin_func_arity_1(eval: &mut super::eval::Context, arg0_raw: Value) -> EvalResult {
    let symbol_mode = eval.symbol_mode();
    let obarray = eval.obarray();

    // Unwrap symbol-with-pos transparently for symbol name extraction.
    let arg0 = eval.unwrap_symbol(arg0_raw);
    if let Some(name) = arg0.as_symbol_name(symbol_mode) {
        if let Some(function) =
            resolve_indirect_symbol_by_id_in_obarray(obarray, intern(name)).map(|(_, value)| value)
        {
            if function.is_nil() {
                return Err(signal(
                    LispCondition::VoidFunction,
                    vec![Value::symbol(name)],
                ));
            }
            if super::subr_info::subr_dispatch_kind_from_value(&function).is_some_and(|kind| {
                kind == neovm_value::tagged::header::SubrDispatchKind::SpecialForm
            }) {
                return super::subr_info::builtin_func_arity_ctx(eval, vec![function]);
            }
            if let Some(arity) = dispatch_symbol_func_arity_override_in_obarray(
                obarray,
                name,
                &function,
                eval.symbol_mode(),
            ) {
                return Ok(arity);
            }
            return super::subr_info::builtin_func_arity_ctx(eval, vec![function]);
        }
        return Err(signal(
            LispCondition::VoidFunction,
            vec![Value::symbol(name)],
        ));
    }

    super::subr_info::builtin_func_arity_ctx(eval, vec![arg0_raw])
}

fn dispatch_symbol_func_arity_override_in_obarray(
    obarray: &Obarray,
    name: &str,
    function: &Value,
    symbol_mode: SymbolMode,
) -> Option<Value> {
    // Only applies to builtin functions (those with Subr function cells).
    if !obarray.symbol_function(name).is_some_and(|v| v.is_subr()) {
        return None;
    }

    if super::autoload::is_autoload_value(function, symbol_mode) {
        return Some(super::subr_info::dispatch_subr_arity_value(name));
    }

    None
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_set(eval: &mut super::eval::Context, args: Vec<Value>) -> EvalResult {
    expect_args("set", &args, 2)?;
    builtin_set_2(eval, args[0], args[1])
}

#[inline(never)]
#[doc(hidden)]
pub fn builtin_set_2(
    eval: &mut super::eval::Context,
    symbol_value: Value,
    value: Value,
) -> EvalResult {
    let symbol = SymId::from_value(eval, symbol_value)?;
    let resolved = resolve_variable_alias_id(eval, symbol)?;
    if let Some(result) =
        constant_set_outcome_in_obarray(eval.obarray(), resolved, symbol_value, value)
    {
        return result;
    }
    let where_value = eval.variable_watcher_where_for_set_by_id(resolved);
    eval.run_variable_watchers_by_id_with_where(
        resolved,
        &value,
        &Value::NIL,
        "set",
        &where_value,
    )?;
    eval.try_set_runtime_binding_by_id(resolved, value)?;
    Ok(value)
}

#[doc(hidden)]
pub fn builtin_fset(eval: &mut super::eval::Context, args: Vec<Value>) -> EvalResult {
    expect_args("fset", &args, 2)?;
    builtin_fset_2(eval, args[0], args[1])
}

#[inline(never)]
pub(crate) fn builtin_fset_2(
    eval: &mut super::eval::Context,
    symbol_value: Value,
    def: Value,
) -> EvalResult {
    let mode = eval.symbol_mode();
    let symbol = SymId::from_value(eval, symbol_value)?;
    if symbol_value.is_nil() && !def.is_nil() {
        return Err(signal(
            LispCondition::SettingConstant,
            vec![Value::symbol("nil")],
        ));
    }
    let would_cycle =
        would_create_function_alias_cycle_in_obarray(eval.obarray(), symbol, &def, mode);
    if would_cycle {
        return Err(signal(
            LispCondition::CyclicFunctionIndirection,
            vec![symbol_value],
        ));
    }
    eval.note_macro_expansion_mutation();
    let prev_fn = eval.obarray().symbol_function_id(symbol);
    if let Some(prev_fn) = prev_fn
        && prev_fn != def
    {
        eval.retire_nmjit_for_fn(prev_fn);
    }
    eval.obarray_mut().set_symbol_function_id_for(
        symbol,
        def,
        neovm_value::symbol::FunctionEpochBump::Fset,
    );
    crate::emacs_core::eval::keymap_lookup::note_keymap_autoload_function_mutation(
        eval.obarray(),
        prev_fn,
        Some(def),
        mode,
    );
    crate::emacs_core::eval::interactive_registry::sync_interactive_registry_for_symbol_definition(
        &mut eval.interactive,
        symbol,
        def,
        mode,
    );
    Ok(def)
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn would_create_function_alias_cycle(
    eval: &super::eval::Context,
    target_symbol: SymId,
    def: &Value,
) -> bool {
    would_create_function_alias_cycle_in_obarray(
        eval.obarray(),
        target_symbol,
        def,
        eval.symbol_mode(),
    )
}

pub(crate) fn would_create_function_alias_cycle_in_obarray(
    obarray: &Obarray,
    target_symbol: SymId,
    def: &Value,
    mode: SymbolMode,
) -> bool {
    // GNU Ffset stops only at physical nil; an enabled positioned nil
    // remains a symbol link and can close a cycle through nil's cell.
    if def.is_nil() {
        return false;
    }
    let mut current = match symbol_id(def, mode) {
        Some(id) => id,
        None => return false,
    };
    let mut seen = HashSet::new();

    loop {
        if current == target_symbol {
            return true;
        }
        if !seen.insert(current) {
            return true;
        }

        let next = match obarray.symbol_function_id(current) {
            Some(function) => {
                if function.is_nil() {
                    return false;
                }
                match symbol_id(&function, mode) {
                    Some(id) => id,
                    None => return false,
                }
            }
            None => return false,
        };
        current = next;
    }
}

#[doc(hidden)]
pub fn builtin_makunbound(eval: &mut super::eval::Context, args: Vec<Value>) -> EvalResult {
    expect_args("makunbound", &args, 1)?;
    builtin_makunbound_1(eval, args[0])
}

#[doc(hidden)]
pub fn builtin_makunbound_1(eval: &mut super::eval::Context, sym_arg: Value) -> EvalResult {
    let symbol = SymId::from_value(eval, sym_arg)?;
    // GNU `Fmakunbound` (`src/data.c:776-789`). An alias inherits its
    // target's `trapped_write` (`Fdefvaralias`), so an alias of a constant
    // is a constant too.
    let resolved = resolve_variable_alias_id(eval, symbol)?;
    if eval.obarray().is_constant_id(resolved) {
        return Err(signal(LispCondition::SettingConstant, vec![sym_arg]));
    }
    eval.note_macro_expansion_mutation();
    if eval.obarray().is_alias_id(symbol) {
        // `redirect = SYMBOL_PLAINVAL; SET_SYMBOL_VAL (sym, Qunbound)`: the
        // alias becomes a void plain cell, its target keeps its value, and no
        // watcher hears of it.
        eval.obarray_mut().delete_variable_alias_id(symbol);
        eval.makunbound_runtime_binding_by_id(symbol);
        eval.invalidate_display_var_fingerprint_memo();
        return Ok(sym_arg);
    }
    // `Fset (symbol, Qunbound)`: the watchers first, then `set_internal`'s
    // store on the arm they left, which refuses to void a built-in.
    eval.run_variable_watchers_by_id(resolved, &Value::NIL, &Value::NIL, "makunbound")?;
    eval.set_internal_after_watchers(
        symbol,
        Value::UNBOUND,
        neovm_value::symbol::SetInternalBind::Set,
    )?;
    Ok(sym_arg)
}

#[doc(hidden)]
#[inline]
pub fn builtin_defvar_1(eval: &mut super::eval::Context, args: Vec<Value>) -> EvalResult {
    builtin_defvar_1_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_defvar_1_slice(eval: &mut super::eval::Context, args: &[Value]) -> EvalResult {
    expect_args_range("defvar-1", &args, 2, 3)?;
    let symbol = SymId::from_value(eval, args[0])?;
    let documentation = args.get(2).copied().unwrap_or(Value::NIL);
    let was_bound = super::super::data::default_boundp(eval, vec![args[0]])?.is_truthy();

    if documentation.is_nil() {
        builtin_internal_define_uninitialized_variable(eval, vec![args[0]])?;
    } else {
        builtin_internal_define_uninitialized_variable(eval, vec![args[0], documentation])?;
    }

    if !was_bound {
        crate::emacs_core::eval::set_default_toplevel_value(eval, vec![args[0], args[1]])?;
    }

    Ok(Value::from_sym_id(symbol))
}

#[doc(hidden)]
#[inline]
pub fn builtin_defconst_1(eval: &mut super::eval::Context, args: Vec<Value>) -> EvalResult {
    builtin_defconst_1_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_defconst_1_slice(eval: &mut super::eval::Context, args: &[Value]) -> EvalResult {
    expect_args_range("defconst-1", &args, 2, 3)?;
    let symbol = SymId::from_value(eval, args[0])?;
    let documentation = args.get(2).copied().unwrap_or(Value::NIL);

    if documentation.is_nil() {
        builtin_internal_define_uninitialized_variable(eval, vec![args[0]])?;
    } else {
        builtin_internal_define_uninitialized_variable(eval, vec![args[0], documentation])?;
    }

    super::super::data::set_default(eval, vec![args[0], args[1]])?;
    let resolved = resolve_variable_alias_id(eval, symbol)?;
    eval.obarray_mut()
        .put_property_id(resolved, intern("risky-local-variable"), Value::T)?;

    Ok(Value::from_sym_id(symbol))
}

#[doc(hidden)]
pub fn builtin_fmakunbound(eval: &mut super::eval::Context, args: Vec<Value>) -> EvalResult {
    expect_args("fmakunbound", &args, 1)?;
    builtin_fmakunbound_1(eval, args[0])
}

#[doc(hidden)]
pub fn builtin_fmakunbound_1(eval: &mut super::eval::Context, sym_arg: Value) -> EvalResult {
    let symbol = SymId::from_value(eval, sym_arg)?;
    if sym_arg.is_nil() || symbol == intern("t") {
        return Err(signal(LispCondition::SettingConstant, vec![sym_arg]));
    }
    eval.note_macro_expansion_mutation();
    let prev_fn = eval.obarray().symbol_function_id(symbol);
    if let Some(prev_fn) = prev_fn {
        eval.retire_nmjit_for_fn(prev_fn);
    }
    eval.obarray_mut().fmakunbound_id(symbol);
    crate::emacs_core::eval::keymap_lookup::note_keymap_autoload_function_mutation(
        eval.obarray(),
        prev_fn,
        None,
        eval.symbol_mode(),
    );
    Ok(sym_arg)
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_get(eval: &mut super::eval::Context, args: Vec<Value>) -> EvalResult {
    expect_args("get", &args, 2)?;
    builtin_get_2(eval, args[0], args[1])
}

#[doc(hidden)]
pub fn builtin_get_2(
    eval: &mut super::eval::Context,
    symbol_value: Value,
    prop: Value,
) -> EvalResult {
    Ok(symbol_property_get(eval, symbol_value, prop)?
        .1
        .unwrap_or(Value::NIL))
}

#[inline(never)]
#[doc(hidden)]
pub fn symbol_property_get(
    eval: &super::eval::Context,
    symbol_value: Value,
    prop: Value,
) -> Result<(SymId, Option<Value>), Flow> {
    let symbols_with_pos_enabled = eval.symbols_with_pos_enabled;
    let sym = expect_symbol_id_checked(&symbol_value, symbols_with_pos_enabled)?;

    // `overriding-plist-environment` is a special var (never lexically bound) and
    // is virtually always nil, so read its dynamic value directly and bail on the
    // common nil/non-cons case — matching GNU `Fget`'s single
    // `Voverriding_plist_environment` global load (fns.c). The old
    // `visible_variable_value_or_nil_by_id` ran a full lexenv-cache probe (which
    // thrashes during byte-compilation as the lexenv changes per closure/let) +
    // alias/redirect resolution on every `get`. `symbol_value_id_or_nil` still
    // follows defvaralias and reads the slot `specbind` writes, so a let-bound
    // override is honored.
    let obarray = eval.obarray();
    let overrides = eval.variable_value_or_nil_without_buffer(
        neovm_value::symbol::BufferlessAccess::ProcessOrFrameGlobal,
        overriding_plist_environment_symbol(),
    );
    if overrides.is_cons()
        && let Some(plist) = assq_cdr_swp(&symbol_value, overrides, symbols_with_pos_enabled)
        && let Some(propval) =
            neovm_value::plist::plist_get_swp(plist, &prop, symbols_with_pos_enabled)
        && !propval.is_nil()
    {
        return Ok((sym, Some(propval)));
    }

    let property = match obarray.symbol_plist_snapshot_id(sym) {
        SymbolPlistSnapshot::NoEntries => None,
        SymbolPlistSnapshot::Entries(plist) => {
            neovm_value::plist::plist_get_swp(plist, &prop, symbols_with_pos_enabled)
        }
    };
    Ok((sym, property))
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_put(
    ctx: &mut crate::emacs_core::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    ctx.note_macro_expansion_mutation();
    let symbols_with_pos_enabled = ctx.symbols_with_pos_enabled;
    // SAFETY: plist validation/update is noncalling and changes only property
    // Values. Neither canonical dispatch word nor storage identity can change.
    unsafe {
        ctx.obarray.with_legacy_value_write(|obarray| {
            put_in_obarray(obarray, args, symbols_with_pos_enabled)
        })
    }
}

#[inline(always)]
#[doc(hidden)]
pub fn builtin_put_3(
    ctx: &mut crate::emacs_core::eval::Context,
    symbol_value: Value,
    prop: Value,
    value: Value,
) -> EvalResult {
    ctx.note_macro_expansion_mutation();
    let symbols_with_pos_enabled = ctx.symbols_with_pos_enabled;
    // SAFETY: this storage-level property helper runs no Lisp and publishes
    // only plist Values; no canonical function/debugger metadata is modified.
    unsafe {
        ctx.obarray.with_legacy_value_write(|obarray| {
            put_in_obarray_values(obarray, symbol_value, prop, value, symbols_with_pos_enabled)
        })
    }
}

pub(crate) fn put_in_obarray(
    obarray: &mut Obarray,
    args: Vec<Value>,
    symbols_with_pos_enabled: bool,
) -> EvalResult {
    expect_args("put", &args, 3)?;
    put_in_obarray_values(obarray, args[0], args[1], args[2], symbols_with_pos_enabled)
}

#[inline(never)]
pub(crate) fn put_in_obarray_values(
    obarray: &mut Obarray,
    symbol_value: Value,
    prop: Value,
    value: Value,
    symbols_with_pos_enabled: bool,
) -> EvalResult {
    let sym = expect_symbol_id_checked(&symbol_value, symbols_with_pos_enabled)?;

    let saved = save_scratch_gc_roots();
    push_scratch_gc_root(symbol_value);
    push_scratch_gc_root(prop);
    push_scratch_gc_root(value);
    let plist = obarray.symbol_plist_id(sym);
    let result = neovm_value::plist::plist_put_swp(plist, prop, value, symbols_with_pos_enabled);
    if let Ok((new_plist, _changed)) = result {
        obarray.set_symbol_plist_id(sym, new_plist);
    }
    restore_scratch_gc_roots(saved);
    result?;
    Ok(value)
}

#[inline]
#[doc(hidden)]
pub fn builtin_symbol_plist_1(eval: &mut super::eval::Context, sym_arg: Value) -> EvalResult {
    let symbol = SymId::from_value(eval, sym_arg)?;
    Ok(eval.obarray().symbol_plist_id(symbol))
}

#[doc(hidden)]
pub fn builtin_symbol_plist_fn(eval: &mut super::eval::Context, args: Vec<Value>) -> EvalResult {
    expect_args("symbol-plist", &args, 1)?;
    builtin_symbol_plist_1(eval, args[0])
}

#[doc(hidden)]
#[inline]
pub fn builtin_register_code_conversion_map(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_register_code_conversion_map_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_register_code_conversion_map_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    let symbol_mode = eval.symbol_mode();
    let symbols_with_pos_enabled = eval.symbols_with_pos_enabled;
    // Pre-validate the target symbol's plist shape BEFORE allocating a
    // map ID. If the plist is malformed, the subsequent `put` would
    // signal `(wrong-type-argument plistp …)` AFTER `register_code_
    // conversion_map_impl` has already consumed an ID — leaving the
    // counter in a non-GNU state. Shape-check first so the error path
    // is side-effect-free.
    if let Some(sym_id) = args
        .first()
        .and_then(|arg| symbol_id_checked(arg, symbols_with_pos_enabled))
    {
        let plist = eval
            .obarray()
            .get_by_id(sym_id)
            .map(|s| s.plist())
            .unwrap_or(Value::NIL);
        neovm_value::plist::plist_check(plist)?;
    }

    let map_id = super::ccl::builtin_register_code_conversion_map_impl_with_symbols_slice(
        args,
        symbol_mode,
    )?;

    // SAFETY: registration is complete; this noncalling phase only publishes
    // its two property Values and leaves no raw manager/interior authority.
    unsafe {
        eval.obarray.with_legacy_value_write(|obarray| {
            let _ = put_in_obarray(
                obarray,
                vec![args[0], Value::symbol("code-conversion-map"), args[1]],
                symbols_with_pos_enabled,
            )?;
            put_in_obarray(
                obarray,
                vec![args[0], Value::symbol("code-conversion-map-id"), map_id],
                symbols_with_pos_enabled,
            )
        })
    }?;

    Ok(map_id)
}

fn symbol_has_valid_ccl_program_idx_in_obarray(
    obarray: &Obarray,
    symbol: &Value,
    mode: SymbolMode,
) -> Result<bool, Flow> {
    if !symbol.is_symbol(mode) {
        return Ok(false);
    }
    let symbol = expect_symbol_id(symbol, mode)?;
    let idx = obarray
        .get_property_id(symbol, intern("ccl-program-idx"))
        .unwrap_or(Value::NIL);
    Ok(idx.as_int().is_some_and(|n| n >= 0))
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn symbol_has_valid_ccl_program_idx(
    eval: &mut super::eval::Context,
    symbol: &Value,
) -> Result<bool, Flow> {
    symbol_has_valid_ccl_program_idx_in_obarray(eval.obarray(), symbol, eval.symbol_mode())
}

#[doc(hidden)]
#[inline]
pub fn builtin_ccl_program_p(eval: &mut super::eval::Context, args: Vec<Value>) -> EvalResult {
    builtin_ccl_program_p_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_ccl_program_p_slice(eval: &mut super::eval::Context, args: &[Value]) -> EvalResult {
    let symbol_mode = eval.symbol_mode();
    let obarray = eval.obarray();
    if args.len() == 1 && args[0].is_symbol(symbol_mode) {
        return Ok(Value::bool_val(
            symbol_has_valid_ccl_program_idx_in_obarray(obarray, &args[0], symbol_mode)?,
        ));
    }
    super::ccl::builtin_ccl_program_p_impl_with_symbols_slice(args, symbol_mode)
}

#[doc(hidden)]
#[inline]
pub fn builtin_ccl_execute(eval: &mut super::eval::Context, args: Vec<Value>) -> EvalResult {
    builtin_ccl_execute_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_ccl_execute_slice(eval: &mut super::eval::Context, args: &[Value]) -> EvalResult {
    let symbol_mode = eval.symbol_mode();
    let obarray = eval.obarray();
    if args.first().is_some_and(|v| v.is_symbol(symbol_mode))
        && !symbol_has_valid_ccl_program_idx_in_obarray(obarray, &args[0], symbol_mode)?
    {
        let mut forced = args.to_vec();
        forced[0] = Value::fixnum(0);
        return super::ccl::with_ccl_obarray(eval.variables(), || {
            super::ccl::builtin_ccl_execute_impl_with_symbols_slice(&forced, symbol_mode)
        });
    }
    super::ccl::with_ccl_obarray(eval.variables(), || {
        super::ccl::builtin_ccl_execute_impl_with_symbols_slice(args, symbol_mode)
    })
}

#[doc(hidden)]
#[inline]
pub fn builtin_ccl_execute_on_string(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_ccl_execute_on_string_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_ccl_execute_on_string_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    let symbol_mode = eval.symbol_mode();
    let obarray = eval.obarray();
    if args.first().is_some_and(|v| v.is_symbol(symbol_mode))
        && !symbol_has_valid_ccl_program_idx_in_obarray(obarray, &args[0], symbol_mode)?
    {
        let mut forced = args.to_vec();
        forced[0] = Value::fixnum(0);
        return super::ccl::with_ccl_obarray(eval.variables(), || {
            super::ccl::builtin_ccl_execute_on_string_impl_with_symbols_slice(&forced, symbol_mode)
        });
    }
    super::ccl::with_ccl_obarray(eval.variables(), || {
        super::ccl::builtin_ccl_execute_on_string_impl_with_symbols_slice(args, symbol_mode)
    })
}

#[doc(hidden)]
#[inline]
pub fn builtin_register_ccl_program(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_register_ccl_program_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_register_ccl_program_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    let symbol_mode = eval.symbol_mode();
    let symbols_with_pos_enabled = eval.symbols_with_pos_enabled;
    let was_registered = args
        .first()
        .and_then(|v| v.as_symbol_id(symbol_mode))
        .is_some_and(super::ccl::is_registered_ccl_program);
    let program_id =
        super::ccl::builtin_register_ccl_program_impl_with_symbols_slice(args, symbol_mode)?;

    if was_registered {
        return Ok(program_id);
    }

    // SAFETY: CCL registration/validation finished first; property publication
    // is noncalling and never changes canonical function/debugger metadata.
    let publish = unsafe {
        eval.obarray.with_legacy_value_write(|obarray| {
            put_in_obarray(
                obarray,
                vec![args[0], Value::symbol("ccl-program-idx"), program_id],
                symbols_with_pos_enabled,
            )
        })
    };
    if let Err(err) = publish {
        if let Some(name) = args[0].as_symbol_id(symbol_mode) {
            super::ccl::unregister_registered_ccl_program(name);
        }
        return Err(err);
    }

    Ok(program_id)
}

#[inline]
#[doc(hidden)]
pub fn builtin_setplist_2(
    eval: &mut super::eval::Context,
    sym_arg: Value,
    plist: Value,
) -> EvalResult {
    let symbol = SymId::from_value(eval, sym_arg)?;
    eval.obarray_mut().set_symbol_plist_id(symbol, plist);
    Ok(plist)
}

#[doc(hidden)]
pub fn builtin_setplist(eval: &mut super::eval::Context, args: Vec<Value>) -> EvalResult {
    expect_args("setplist", &args, 2)?;
    builtin_setplist_2(eval, args[0], args[1])
}

fn macroexpand_environment_binding_by_id(
    env: &Value,
    target: SymId,
    mode: SymbolMode,
) -> Option<Value> {
    let mut cursor = *env;
    loop {
        match cursor.kind() {
            ValueKind::Nil => return None,
            ValueKind::Cons => {
                let entry = cursor.cons_car();
                cursor = cursor.cons_cdr();
                if !entry.is_cons() {
                    continue;
                };
                let entry_car = entry.cons_car();
                let entry_cdr = entry.cons_cdr();
                if matches!(symbol_id(&entry_car, mode), Some(id) if id == target) {
                    return Some(entry_cdr);
                }
            }
            _ => return None,
        }
    }
}

fn macroexpand_environment_callable(binding: &Value) -> Result<Value, Flow> {
    Ok(*binding)
}

#[inline]
fn macroexpand_definition_is_macro(definition: &Value, mode: SymbolMode) -> bool {
    matches!(definition.kind(), ValueKind::Veclike(VecLikeType::Macro))
        || (definition.is_cons() && definition.cons_car().is_symbol_named("macro", mode))
}

/// Collect the elements of a list, signalling `(wrong-type-argument listp
/// BAD-CDR)` for an improper list — matching GNU's `list_length`
/// (`FOR_EACH_TAIL` + `CHECK_LIST_END (list, list)`), which reports only the
/// final non-nil cdr, not the whole improper tail.
fn collect_proper_list_args(list: Value) -> Result<Vec<Value>, Flow> {
    let mut items = Vec::new();
    let mut tail = list;
    while tail.is_cons() {
        items.push(tail.cons_car());
        tail = tail.cons_cdr();
    }
    if !tail.is_nil() {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("listp"), tail],
        ));
    }
    Ok(items)
}

#[tracing::instrument(level = "trace", skip(runtime, environment), fields(head))]
fn macroexpand_once_with_environment<R: MacroexpandRuntime>(
    runtime: &mut R,
    form: Value,
    environment: Option<&Value>,
) -> Result<(Value, bool), Flow> {
    if !form.is_cons() {
        return Ok((form, false));
    };
    let form_pair_car = form.cons_car();
    let form_pair_cdr = form.cons_cdr();
    let head = form_pair_car;
    let tail = form_pair_cdr;
    let Some(head_id) = symbol_id(&head, runtime.symbol_mode()) else {
        return Ok((form, false));
    };
    if let Some(env) = environment
        && !env.is_nil()
        && !env.is_cons()
    {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("listp"), *env],
        ));
    }

    // Match GNU `eval.c:Fmacroexpand`: walk symbol aliases one hop at a time,
    // consulting ENVIRONMENT at each hop before following the function cell.
    let mut current_definition = head;
    let mut current_symbol = head_id;
    let mut environment_binding = None;
    while let Some(definition_symbol) = symbol_id(&current_definition, runtime.symbol_mode()) {
        current_symbol = definition_symbol;
        if let Some(env) = environment
            && let Some(binding) =
                macroexpand_environment_binding_by_id(env, definition_symbol, runtime.symbol_mode())
        {
            environment_binding = Some(binding);
            break;
        }

        let Some(function) = runtime.symbol_function_by_id(definition_symbol) else {
            current_definition = Value::NIL;
            break;
        };
        current_definition = function;
        if !function.is_nil() {
            continue;
        }
        break;
    }

    let function = if let Some(binding) = environment_binding {
        if binding.is_nil() {
            None
        } else {
            Some(macroexpand_environment_callable(&binding)?)
        }
    } else {
        let mut global = current_definition;
        if super::autoload::is_autoload_value(&global, runtime.symbol_mode()) {
            // Root the in-flight expansion across the load (see the trait
            // method doc); autoload fires at most once per symbol, so the
            // single root is cheap.
            runtime.autoload_do_load_macro_rooting(
                global,
                value_from_symbol_id(current_symbol),
                form,
            )?;
            global = runtime
                .symbol_function_by_id(current_symbol)
                .unwrap_or(Value::NIL);
        }

        if macroexpand_definition_is_macro(&global, runtime.symbol_mode()) {
            Some(global)
        } else {
            None
        }
    };

    let Some(function) = function else {
        return Ok((form, false));
    };
    // GNU `apply1 (expander, XCDR (form))` calls `Fapply`, which runs
    // `list_length (spread_arg)`; that walks the list with `FOR_EACH_TAIL`
    // and ends with `CHECK_LIST_END (list, list)` — so an improper arglist
    // signals `(wrong-type-argument listp BAD-CDR)`, where BAD-CDR is the
    // final non-nil cdr, NOT the whole improper tail (fns.c:115/lisp.h:3332).
    let args = collect_proper_list_args(tail)?;
    let expanded = runtime.apply_macro_function(form, function, args, environment.copied())?;
    // Match real Emacs (eval.c line 1319): if the macro expander returned
    // the same form object (EQ), treat it as "no expansion occurred".
    let did_expand = !eq_value(&form, &expanded);
    Ok((expanded, did_expand))
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_macroexpand_with_runtime<R: MacroexpandRuntime>(
    runtime: &mut R,
    args: Vec<Value>,
) -> EvalResult {
    builtin_macroexpand_slice_with_runtime(runtime, &args)
}

pub(crate) fn builtin_macroexpand_slice_with_runtime<R: MacroexpandRuntime>(
    runtime: &mut R,
    args: &[Value],
) -> EvalResult {
    expect_args_range("macroexpand", args, 1, 2)?;
    let mut form = args[0];
    let environment = args.get(1);
    loop {
        let (expanded, did_expand) = macroexpand_once_with_environment(runtime, form, environment)?;
        if !did_expand {
            return Ok(expanded);
        }
        form = expanded;
    }
}

#[doc(hidden)]
pub fn builtin_macroexpand(eval: &mut super::eval::Context, args: Vec<Value>) -> EvalResult {
    builtin_macroexpand_slice(eval, &args)
}

pub(crate) fn builtin_macroexpand_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    builtin_macroexpand_slice_with_runtime(eval, args)
}

/// `Vec` entry point for the Rust-side tests; production dispatch enters
/// [`builtin_indirect_function_2`] directly.
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_indirect_function(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    neovm_value::error::expect_args_range("indirect-function", &args, 1, 2)?;
    let arg = |i: usize| args.get(i).copied().unwrap_or(Value::NIL);
    builtin_indirect_function_2(eval, arg(0), arg(1))
}
/// `indirect-function` as registered: fixed arity 2, called straight off the bytecode
/// stack like GNU `funcall_subr`'s `a2` case (absent optionals arrive as nil).
/// The `Vec` entry point above serves the Rust-side tests.
#[doc(hidden)]
pub fn builtin_indirect_function_2(
    eval: &mut super::eval::Context,
    object: Value,
    noerror: Value,
) -> EvalResult {
    let args: [Value; 2] = [object, noerror];
    indirect_function_impl_checked(eval.obarray(), &args, eval.symbols_with_pos_enabled)
}

/// Obarray-only implementation shared by `builtin_indirect_function` and doc.rs.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn indirect_function_impl(obarray: &Obarray, args: Vec<Value>) -> EvalResult {
    indirect_function_impl_checked(obarray, &args, false)
}

pub(crate) fn indirect_function_impl_checked(
    obarray: &Obarray,
    args: &[Value],
    symbols_with_pos_enabled: bool,
) -> EvalResult {
    expect_min_args("indirect-function", args, 1)?;
    expect_max_args("indirect-function", args, 2)?;

    // GNU indirect_function's !NILP tests the original Value, not XSYMBOL.
    if args[0].is_nil() {
        return Ok(args[0]);
    }
    if let Some(symbol) = symbol_id_checked(&args[0], symbols_with_pos_enabled) {
        if let Some(function) = resolve_indirect_symbol_by_id_in_obarray_checked(
            obarray,
            symbol,
            symbols_with_pos_enabled,
        )
        .map(|(_, value)| value)
        {
            return Ok(function);
        }
        return Ok(Value::NIL);
    }

    Ok(args[0])
}

#[doc(hidden)]
pub fn symbol_function_cell_in_obarray(obarray: &Obarray, symbol: SymId) -> Option<Value> {
    match obarray.function_cell_snapshot(symbol) {
        FunctionCellSnapshot::Bound(function) => Some(function),
        FunctionCellSnapshot::ExplicitlyUnbound | FunctionCellSnapshot::Empty => None,
    }
}

/// `fboundp`'s one answer for a symbol id: the function cell holds a non-NIL
/// function. A cell bound to NIL (an `(fset 'x nil)`) is not fboundp. The
/// builtin and the spec shims share this definition; none of them re-derives
/// the rule. The body is the existing accessor's exact composition so that
/// inlining it emits the callers' previous code (the spec shim is measured
/// per call).
#[inline(always)]
pub(crate) fn function_cell_is_bound(obarray: &Obarray, symbol: SymId) -> bool {
    symbol_function_cell_in_obarray(obarray, symbol).is_some_and(|function| !function.is_nil())
}

#[doc(hidden)]
pub fn resolve_indirect_symbol_by_id_in_obarray(
    obarray: &Obarray,
    symbol: SymId,
) -> Option<(SymId, Value)> {
    resolve_indirect_symbol_by_id_in_obarray_checked(obarray, symbol, false)
}

pub(crate) fn resolve_indirect_symbol_by_id_in_obarray_checked(
    obarray: &Obarray,
    symbol: SymId,
    symbols_with_pos_enabled: bool,
) -> Option<(SymId, Value)> {
    let mut current = symbol;
    loop {
        let function = symbol_function_cell_in_obarray(obarray, current)?;
        if function.is_nil() {
            return Some((NIL_SYM_ID, function));
        }
        if let Some(next) = symbol_id_checked(&function, symbols_with_pos_enabled) {
            current = next;
            continue;
        }
        return Some((current, function));
    }
}

pub(crate) fn resolve_indirect_symbol_by_id(
    eval: &super::eval::Context,
    symbol: SymId,
) -> Option<(SymId, Value)> {
    resolve_indirect_symbol_by_id_in_obarray_checked(
        eval.obarray(),
        symbol,
        eval.symbols_with_pos_enabled,
    )
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn resolve_indirect_symbol_with_name(
    eval: &super::eval::Context,
    name: &str,
) -> Option<(String, Value)> {
    resolve_indirect_symbol_by_id(eval, intern(name))
        .map(|(resolved, value)| (resolve_sym(resolved).to_string(), value))
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(super) fn resolve_indirect_symbol(eval: &super::eval::Context, name: &str) -> Option<Value> {
    resolve_indirect_symbol_with_name(eval, name).map(|(_, value)| value)
}

// `macrop' is not implemented here.  GNU has no DEFUN of that name: it is
// `(defun macrop (object) ...)' at lisp/subr.el:4793, built on
// `indirect-function' and `autoloadp'.  DIVERGENCES.md 148.

/// Hash a string for custom obarray bucket index.
#[doc(hidden)]
pub fn obarray_hash_lisp_string(s: &neovm_value::heap_types::LispString, len: usize) -> usize {
    obarray_hash_name_query(neovm_value::intern::SymbolNameQuery::from(s), len)
}

#[inline]
fn obarray_hash_name_query(query: neovm_value::intern::SymbolNameQuery<'_>, len: usize) -> usize {
    obarray_hash_bytes(query.as_bytes(), len)
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn obarray_hash(s: &str, len: usize) -> usize {
    obarray_hash_bytes(s.as_bytes(), len)
}

fn obarray_hash_bytes(bytes: &[u8], len: usize) -> usize {
    if len == 0 {
        return 0;
    }

    let hash = neovm_value::hashtab::reduce_emacs_uint_to_hash_hash(
        neovm_value::hashtab::emacs_hash_char_array(bytes),
    );

    if len.is_power_of_two() {
        neovm_value::hashtab::knuth_hash_index(hash, len.trailing_zeros())
    } else {
        (hash as usize) % len
    }
}

/// Immutable symbol-id snapshot in GNU obarray iteration order.
///
/// Completion consumes the ids directly, while Lisp APIs such as `mapatoms`
/// may materialize `Value`s from the same snapshot.  Keeping those two
/// ownership policies separate prevents the hot completion path from paying
/// for a parallel `Vec<Value>`.
#[doc(hidden)]
pub fn global_obarray_symbol_ids_in_bucket_order(
    obarray: &Obarray,
    lisp_obarray: Value,
) -> std::sync::Arc<[neovm_value::intern::SymId]> {
    let len = obarray_len(lisp_obarray)
        .filter(|len| *len > 1)
        .unwrap_or(GNU_INITIAL_OBARRAY_SIZE);
    // Avoid allocating `len` (~16K) bucket Vecs on every call -- that showed up
    // as ~28% of all-completions in `_int_malloc`.  Compute each symbol's
    // (bucket, insertion-order) key once and sort, reproducing the exact GNU
    // iteration order: bucket index ascending, then reverse insertion order
    // within a bucket (what `bucket.into_iter().rev()` produced). The order
    // is memoized per membership epoch: symbol names are immutable
    // (append-only interner) so it only changes on intern/unintern or an
    // obarray resize (the len cache key).
    obarray.completion_bucket_order_cached(len, || {
        // The order is a bucket index plus a position inside it, so it is a
        // counting sort, not a comparison sort: bucket every member once,
        // prefix-sum the counts, then scatter.  Scattering the members in
        // REVERSE membership order puts the newest first inside each bucket,
        // which is what the old `(bucket asc, order desc)` comparison
        // produced -- with ~18K symbols this replaced 6.2 M instructions of
        // `ipnsort` with two passes and two allocations.
        let members: Vec<(u32, neovm_value::intern::SymId)> = obarray
            .global_member_ids()
            .map(|id| {
                let name = neovm_value::intern::resolve_sym_lisp_string(id);
                (obarray_hash_lisp_string(name, len) as u32, id)
            })
            .collect();
        // `starts[b + 1]` counts bucket `b`, so the prefix sum leaves
        // `starts[b]` at bucket `b`'s first output index.
        let mut starts = vec![0u32; len + 1];
        for (bucket, _) in &members {
            starts[*bucket as usize + 1] += 1;
        }
        for index in 1..starts.len() {
            starts[index] += starts[index - 1];
        }
        let mut ordered = vec![neovm_value::intern::NIL_SYM_ID; members.len()];
        for (bucket, id) in members.iter().rev() {
            let cursor = &mut starts[*bucket as usize];
            ordered[*cursor as usize] = *id;
            *cursor += 1;
        }
        ordered
    })
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static GLOBAL_OBARRAY_SYMBOL_VALUE_MATERIALIZATIONS: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn reset_global_obarray_symbol_value_materializations() {
    GLOBAL_OBARRAY_SYMBOL_VALUE_MATERIALIZATIONS.set(0);
}

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn global_obarray_symbol_value_materializations() -> usize {
    GLOBAL_OBARRAY_SYMBOL_VALUE_MATERIALIZATIONS.get()
}

pub(crate) fn global_obarray_symbols_in_bucket_order(
    obarray: &Obarray,
    lisp_obarray: Value,
) -> Vec<Value> {
    #[cfg(any(test, feature = "test-support"))]
    GLOBAL_OBARRAY_SYMBOL_VALUE_MATERIALIZATIONS
        .set(GLOBAL_OBARRAY_SYMBOL_VALUE_MATERIALIZATIONS.get() + 1);
    let ids = global_obarray_symbol_ids_in_bucket_order(obarray, lisp_obarray);
    ids.iter().copied().map(Value::from_sym_id).collect()
}

/// The name string a symbol answers to in an obarray.
///
/// GNU compares against the symbol's NAME OBJECT, which Lisp can mutate in
/// place -- `(aset name 0 ?X)` after `(intern name ob)` makes the symbol answer
/// to the new spelling and not the old one.
fn obarray_lookup_name(sym: Value) -> Option<neovm_value::intern::LispVisibleSymbolName> {
    sym.as_bare_symbol_id()
        .map(neovm_value::intern::resolve_lisp_visible_symbol_name)
}

/// Search a bucket chain (cons list) for a symbol with the given name.
/// Returns the symbol Value if found.
#[doc(hidden)]
pub fn obarray_bucket_find(
    bucket: Value,
    name: &neovm_value::heap_types::LispString,
) -> Option<Value> {
    obarray_bucket_find_name_query(bucket, neovm_value::intern::SymbolNameQuery::from(name))
}

fn obarray_bucket_find_name_query(
    bucket: Value,
    query: neovm_value::intern::SymbolNameQuery<'_>,
) -> Option<Value> {
    // GNU lread.c:4945 compares characters and bytes, never the MB flag.
    // Supplied shorthand character counts need not equal a payload rescan.
    let mut current = bucket;
    loop {
        match current.kind() {
            ValueKind::Nil => return None,
            ValueKind::Cons => {
                let car = current.cons_car();
                let cdr = current.cons_cdr();
                if let Some(sym_name) = obarray_lookup_name(car)
                    && query.matches(sym_name.text())
                {
                    return Some(car);
                }
                current = cdr;
            }
            _ => return None,
        }
    }
}

fn obarray_bucket_symbols(mut bucket: Value) -> Vec<Value> {
    let mut symbols = Vec::new();
    while bucket.is_cons() {
        let sym = bucket.cons_car();
        if sym.as_bare_symbol_lisp_string().is_some() {
            symbols.push(sym);
        }
        bucket = bucket.cons_cdr();
    }
    symbols
}

/// Walk a bucket chain, counting members without materialising them.
#[cfg(test)]
fn obarray_bucket_len(mut bucket: Value) -> usize {
    let mut len = 0;
    while bucket.is_cons() {
        if bucket.cons_car().as_bare_symbol_lisp_string().is_some() {
            len += 1;
        }
        bucket = bucket.cons_cdr();
    }
    len
}

/// The membership count derived by WALKING, not the maintained one.
///
/// Only the tests use this, and they use it precisely because it is
/// independent of `ObarrayObj::count`: it is what proves the maintained count
/// has not drifted from the chains it claims to summarise.
#[cfg(test)]
pub(crate) fn obarray_symbol_count_for_test(value: Value) -> usize {
    obarray_buckets(value)
        .map(|buckets| buckets.iter().copied().map(obarray_bucket_len).sum())
        .unwrap_or(0)
}

/// GNU `intern_sym` (src/lread.c:4696):
///
/// ```c
/// o->count++;
/// if (o->count > obarray_size (o))
///   grow_obarray (o);
/// ```
///
/// The test is against the count the obarray already maintains, so it is O(1)
/// and every intern pays it happily. RECOMPUTING that count walks every bucket
/// chain instead -- and the walk used to allocate a `Vec` per chain just to
/// read its length -- which made filling an obarray quadratic: 32,000 names
/// took 5,427ms against GNU's 12.9ms.
///
/// `count` is maintained on every path that changes membership (intern here,
/// `obarray-put` in abbrev, unintern in hashtab, `obarray-clear`, and the
/// pdump restore), and the printer already reports it, so trusting it here
/// adds no new obligation.
fn grow_obarray_vector_if_needed(obarray_val: Value) {
    // Read both fields out before any mutation: the borrow must not span the
    // rehash below.
    let Some((count, old_len)) = obarray_val
        .as_obarray_obj()
        .map(|obj| (obj.count as usize, obj.buckets.len()))
    else {
        return;
    };
    if old_len == 0 || count <= old_len {
        return;
    }
    let Some(buckets) = obarray_buckets(obarray_val) else {
        return;
    };

    let mut new_buckets = vec![Value::NIL; old_len.saturating_mul(2).max(1)];
    for bucket in buckets.iter().copied() {
        for sym in obarray_bucket_symbols(bucket) {
            // Rehash on the same name a lookup will hash: the name object when
            // the symbol has one, so a grown obarray still finds its symbols.
            let Some(name) = obarray_lookup_name(sym) else {
                continue;
            };
            let idx = obarray_hash_lisp_string(name.text(), new_buckets.len());
            new_buckets[idx] = Value::cons(sym, new_buckets[idx]);
        }
    }
    let _ = replace_obarray_buckets(obarray_val, new_buckets);
}

pub(crate) fn is_global_obarray_proxy(eval: &super::eval::Context, value: &Value) -> bool {
    #[inline(always)]
    fn neovm_obarray_object_sym() -> neovm_value::intern::SymId {
        static SYMBOL: std::sync::OnceLock<neovm_value::intern::SymId> = std::sync::OnceLock::new();
        *SYMBOL.get_or_init(|| neovm_value::intern::intern("neovm--obarray-object"))
    }
    eval.builtin_var_value(neovm_obarray_object_sym())
        .is_some_and(|proxy| proxy.bits() == value.bits())
}

pub(crate) fn current_lisp_obarray_value(eval: &super::eval::Context) -> Value {
    // GNU's `Vobarray`; a Lisp `intern` call without an explicit obarray read
    // it by name. The internal fallback name belongs to this port.
    static OBARRAY: WellKnown = WellKnown::Obarray;
    static NEOVM_OBARRAY_OBJECT: WellKnown = WellKnown::NeovmObarrayObject;
    eval.builtin_var_value(OBARRAY.id()).unwrap_or_else(|| {
        eval.builtin_var_value(NEOVM_OBARRAY_OBJECT.id())
            .unwrap_or(Value::NIL)
    })
}

fn effective_obarray_arg(eval: &super::eval::Context, args: &[Value]) -> Value {
    args.get(1)
        .copied()
        .filter(|value| !value.is_nil())
        .unwrap_or_else(|| current_lisp_obarray_value(eval))
}

#[doc(hidden)]
pub fn builtin_intern_fn(eval: &mut super::eval::Context, args: Vec<Value>) -> EvalResult {
    builtin_intern_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_intern_slice(eval: &mut super::eval::Context, args: &[Value]) -> EvalResult {
    expect_min_args("intern", args, 1)?;
    expect_max_args("intern", args, 2)?;
    // Debug: validate string arg before access
    if args[0].is_string() {
        let ptr = args[0].as_string_ptr().unwrap();
        let header = unsafe { &(*ptr).header };
        if !matches!(
            header.kind,
            neovm_value::tagged::header::HeapObjectKind::String
        ) {
            // Dump bc_buf state for debugging
            let bc_buf_len = eval.bc_buf.len();
            let _bc_frames_len = eval.bc_frames.len();
            let bc_frames_info: Vec<String> = eval
                .bc_frames
                .iter()
                .map(|f| format!("base={} fun={:#x}", f.base, f.fun.bits()))
                .collect();
            panic!(
                "INTERN BUG: string arg {:#x} (ptr {:?}) has header.kind={:?}\n\
                 bc_buf.len()={}, bc_frames={:?}\n\
                 All args: {:?}",
                args[0].bits(),
                ptr,
                header.kind,
                bc_buf_len,
                bc_frames_info,
                args.iter()
                    .map(|a| format!("{:#x}", a.bits()))
                    .collect::<Vec<_>>(),
            );
        }
    }
    let name = eval.expect_lisp_string(args[0])?;
    let rewritten = intern_shorthand_name(eval, name).map_err(shorthand_character_count_error)?;
    let effective_obarray = effective_obarray_arg(eval, &args);
    intern_name_into_obarray(eval, args[0], rewritten, effective_obarray)
}

/// GNU C `intern (str)` (`lread.c:intern_1`): intern a name into the
/// *current* value of `obarray` (`Vobarray`), without the reader's
/// shorthands, which only `Fintern` applies.  Drivers such as the font
/// backends' `list_family` intern this way.
pub fn intern_in_current_obarray(eval: &mut super::eval::Context, name_value: Value) -> EvalResult {
    let obarray = current_lisp_obarray_value(eval);
    intern_name_into_obarray(eval, name_value, None, obarray)
}

/// Intern NAME_ARG (a Lisp string), or REWRITTEN when the reader's
/// shorthands renamed it, into EFFECTIVE_OBARRAY.
fn intern_name_into_obarray(
    eval: &mut super::eval::Context,
    name_arg: Value,
    rewritten: Option<RewrittenSymbolName>,
    effective_obarray: Value,
) -> EvalResult {
    let name = eval.expect_lisp_string(name_arg)?;
    let query = rewritten
        .as_ref()
        .map(RewrittenSymbolName::as_query)
        .unwrap_or_else(|| neovm_value::intern::SymbolNameQuery::from(name));

    // Custom obarray path
    if !is_global_obarray_proxy(eval, &effective_obarray) {
        let obarray_val = match check_obarray_reader(effective_obarray) {
            Ok(value) => value,
            Err(rejected) => {
                // `Fintern` routes through the same check_obarray_slow.
                reset_rejected_obarray(eval, rejected);
                return Err(signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("obarrayp"), rejected],
                ));
            }
        };
        let vec_len = obarray_len(obarray_val).unwrap_or(0);
        if vec_len == 0 {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("obarrayp"), effective_obarray],
            ));
        }
        let bucket_idx = obarray_hash_name_query(query, vec_len);
        let bucket = obarray_bucket(obarray_val, bucket_idx).unwrap_or(Value::NIL);

        // Check if already interned
        if let Some(sym) = obarray_bucket_find_name_query(bucket, query) {
            return Ok(sym);
        }

        // Not found: create the symbol from the string we were handed and
        // prepend it to the bucket chain. GNU has ONE creation path for both
        // obarrays -- `intern_driver (string, ...)` -> `Fmake_symbol (string)`
        // (lread.c:4705-4708) -- so the argument becomes the name object here
        // exactly as it does globally, keeping its text properties and its
        // multibyteness. Lookup already normalizes an ascii-only multibyte
        // spelling to its unibyte bytes (`obarray_hash_lisp_string`,
        // `obarray_bucket_find`), so identity does not depend on the name
        // object's representation.
        let name_value = rewritten
            .map(|name| Value::heap_string(name.into_lisp_string()))
            .unwrap_or(name_arg);
        // The obarray object's buckets hold the symbol, so it lives as long
        // as some Lisp value reaches it, like GNU's.
        let sym = Value::from_sym_id(
            neovm_value::intern::make_collectable_uninterned_symbol_with_name_value(name_value),
        );
        let new_bucket = Value::cons(sym, bucket);
        let _ = set_obarray_bucket(obarray_val, bucket_idx, new_bucket);
        note_obarray_symbol_added(obarray_val);
        grow_obarray_vector_if_needed(obarray_val);
        return Ok(sym);
    }

    // Global obarray path. Pass the string OBJECT, not just its bytes: when
    // this call creates the symbol that object becomes its name, so
    // `symbol-name` returns it with the text properties it was read from.
    if rewritten.is_some() {
        if let Some(id) = eval.obarray().intern_soft_name_query(query) {
            return Ok(Value::from_sym_id(id));
        }
    }
    // GNU lread.c:4798 constructs only after lookup. Empty construction can
    // normalize the supplied count; the inherited registry cannot represent
    // GNU duplicate canonical spellings arising at that boundary.
    let name_value = rewritten
        .map(|name| Value::heap_string(name.into_lisp_string()))
        .unwrap_or(name_arg);
    let sym = eval.obarray_mut().intern_member_lisp_value(name_value);
    Ok(Value::from_sym_id(sym))
}

/// `intern-soft` as registered: fixed arity 2, called straight off the bytecode
/// stack like GNU `funcall_subr`'s `a2` case (absent optionals arrive as nil).
/// Publish SYMBOL, a canonical symbol object, into the custom OBARRAY the
/// GNU reader would have interned it in (lread.c:4673-4706 interns into the
/// current value of the `obarray` variable). If the spelling is already
/// present, return that symbol and add nothing; otherwise prepend SYMBOL
/// itself, so a caller that reads under a custom obarray sees the object it
/// read, as GNU does.
pub(crate) fn intern_symbol_value_into_obarray(symbol: Value, obarray_value: Value) -> EvalResult {
    let name = symbol.as_bare_symbol_name().ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("symbolp"), symbol],
        )
    })?;
    let vec_len = obarray_len(obarray_value).unwrap_or(0);
    if vec_len == 0 {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("obarrayp"), obarray_value],
        ));
    }
    let idx = obarray_hash(name, vec_len);
    let bucket = obarray_bucket(obarray_value, idx).unwrap_or(Value::NIL);
    let mut cursor = bucket;
    while cursor.is_cons() {
        let entry = cursor.cons_car();
        if entry.as_bare_symbol_name() == Some(name) {
            return Ok(entry);
        }
        cursor = cursor.cons_cdr();
    }
    let new_bucket = Value::cons(symbol, bucket);
    let _ = set_obarray_bucket(obarray_value, idx, new_bucket);
    note_obarray_symbol_added(obarray_value);
    grow_obarray_vector_if_needed(obarray_value);
    Ok(symbol)
}

#[doc(hidden)]
pub fn builtin_intern_soft_2(
    eval: &mut super::eval::Context,
    name: Value,
    obarray: Value,
) -> EvalResult {
    let args: [Value; 2] = [name, obarray];
    intern_soft_impl(eval, &args)
}

/// A string requests spelling lookup and shorthand expansion; a symbol
/// requests that exact identity and never expands. Views stay local to the
/// evaluator's mutator and introduce no shared mutable Lisp state.
#[derive(Debug)]
enum InternSoftQuery<'a> {
    Spelling(&'a neovm_value::heap_types::LispString),
    Rewritten(RewrittenSymbolName),
    Exact {
        id: SymId,
        original: Value,
        name: neovm_value::intern::LispVisibleSymbolName,
        _mutator: std::marker::PhantomData<*const ()>,
    },
}

impl InternSoftQuery<'_> {
    #[inline]
    #[doc(hidden)]
    pub fn name_query(&self) -> neovm_value::intern::SymbolNameQuery<'_> {
        match self {
            Self::Spelling(name) => neovm_value::intern::SymbolNameQuery::from(*name),
            Self::Rewritten(name) => name.as_query(),
            Self::Exact { name, .. } => neovm_value::intern::SymbolNameQuery::from(name.text()),
        }
    }

    #[doc(hidden)]
    pub fn resolve(&self, found: Value) -> Value {
        match self {
            Self::Spelling(_) | Self::Rewritten(_) => found,
            Self::Exact { id, original, .. } => {
                if symbol_id(&found, SymbolMode::Bare) == Some(*id) {
                    *original
                } else {
                    Value::NIL
                }
            }
        }
    }
}

/// A custom obarray whose compatibility conversion has already completed.
/// This handle remains in the calling mutator; it does not retain a heap borrow.
#[derive(Debug)]
struct CheckedInternSoftObarray {
    value: Value,
    _mutator: std::marker::PhantomData<*const ()>,
}

impl TryFrom<Value> for CheckedInternSoftObarray {
    type Error = Flow;

    #[inline]
    fn try_from(value: Value) -> Result<Self, Self::Error> {
        Ok(Self {
            value: check_obarray_value(value)?,
            _mutator: std::marker::PhantomData,
        })
    }
}

/// One selected lookup domain. Custom conversion occurs before NAME coercion,
/// matching GNU Fintern_soft. The selection stays local to the calling mutator.
#[derive(Debug)]
enum SelectedInternSoftObarray {
    Global,
    Custom(CheckedInternSoftObarray),
}

/// Raw shorthand result before GNU name construction changes its metadata.
/// Threading: owns only Rust bytes and numeric metadata, no Lisp references.
#[derive(Debug)]
struct RewrittenSymbolName {
    bytes: smallvec::SmallVec<[u8; 64]>,
    chars: neovm_value::heap_types::GnuDeclaredCharacterCount,
}

impl RewrittenSymbolName {
    #[doc(hidden)]
    pub fn as_query(&self) -> neovm_value::intern::SymbolNameQuery<'_> {
        neovm_value::intern::SymbolNameQuery::new(&self.bytes, self.chars)
    }

    #[doc(hidden)]
    pub fn into_lisp_string(self) -> neovm_value::heap_types::LispString {
        let bytes = if self.bytes.spilled() {
            self.bytes.into_vec()
        } else {
            // Inline storage bounds len to 64. Reserve the trailing NUL once,
            // when a miss requires an owned Lisp name, without growing scratch
            // or changing the raw query used before name construction.
            let mut bytes = Vec::with_capacity(self.bytes.len() + 1);
            bytes.extend_from_slice(&self.bytes);
            bytes
        };
        neovm_value::heap_types::LispString::from_emacs_bytes_with_declared_chars(bytes, self.chars)
    }
}

static_assertions::assert_impl_all!(RewrittenSymbolName: Send, Sync);

/// GNU oblookup_considering_shorthand (lread.c:4966-5010) scans valid
/// pairs in source order. Nil, the overwhelmingly common binding, allocates
/// nothing. The rewritten builtin name is multibyte (Fintern, 4793-4796).
#[inline]
fn intern_shorthand_name(
    eval: &super::eval::Context,
    name: &neovm_value::heap_types::LispString,
) -> Result<Option<RewrittenSymbolName>, neovm_value::heap_types::GnuDeclaredCharacterCountError> {
    let value = read_symbol_shorthands_value(eval);
    if value.is_nil() {
        return Ok(None);
    }
    rewrite_intern_shorthand(value, name)
}

/// The visible value of `read-symbol-shorthands`, which GNU reads as the C
/// variable `Vread_symbol_shorthands` (lread.c:4970, a `DEFVAR_LISP` at
/// lread.c:5921). `intern`, `intern-soft` and every `read` consult it, so
/// read the cells that hold it directly: the forwarded C variable (or a
/// plain value cell), and the current buffer's binding cell once a file's
/// local variables made it buffer-local. Aliases and an unbound cell take
/// the general variable lookup. Mutator-local: reads only the calling
/// evaluator's obarray and buffers.
#[inline]
pub(crate) fn read_symbol_shorthands_value(eval: &super::eval::Context) -> Value {
    static SHORTHANDS: std::sync::OnceLock<SymId> = std::sync::OnceLock::new();
    let id = *SHORTHANDS.get_or_init(|| intern("read-symbol-shorthands"));
    use neovm_value::symbol::ValueCell;
    // Copy the tag and its payload from one symbol slot. Re-reading the slot
    // through `symbol_value_id_copied` repeats its publication check; neither
    // the live binding nor its redirect changes during this mutator read.
    let direct = match eval
        .obarray()
        .get_by_id(id)
        .map(|symbol| symbol.value_cell())
    {
        Some(ValueCell::Plain(value)) => (!value.is_unbound()).then_some(value),
        // A buffer-slot forward needs the general current-buffer lookup.
        Some(ValueCell::Forwarded(fwd)) => fwd.load(),
        Some(ValueCell::Localized(_)) => eval
            .edit
            .buffers
            .current_buffer()
            .and_then(|buffer| eval.obarray().read_localized_in_buffer(id, buffer))
            .filter(|value| !value.is_unbound()),
        Some(ValueCell::Alias(_)) | None => None,
    };
    direct
        .or_else(|| eval.visible_runtime_variable_value_by_id(id).ok().flatten())
        .unwrap_or(Value::NIL)
}

/// Match GNU's first valid byte prefix. Active pairs belong to this mutator;
/// no Lisp callback or source borrow survives this allocation-only path.
#[cold]
#[inline(never)]
fn rewrite_intern_shorthand(
    value: Value,
    name: &neovm_value::heap_types::LispString,
) -> Result<Option<RewrittenSymbolName>, neovm_value::heap_types::GnuDeclaredCharacterCountError> {
    neovm_value::value::list_iter(value)
        .find_map(|pair| {
            if !pair.is_cons() {
                return None;
            }
            let short = pair.cons_car();
            let long = pair.cons_cdr();
            let short = short.as_lisp_string()?;
            let long = long.as_lisp_string()?;
            let suffix = name.as_bytes().strip_prefix(short.as_bytes())?;
            let Some(capacity) = long
                .sbytes()
                .checked_add(suffix.len())
                .filter(|&capacity| capacity <= isize::MAX as usize)
            else {
                return Some(Err(
                    neovm_value::heap_types::GnuDeclaredCharacterCountError::TooLarge,
                ));
            };
            let mut rewritten = smallvec::SmallVec::<[u8; 64]>::with_capacity(capacity);
            rewritten.extend_from_slice(long.as_bytes());
            rewritten.extend_from_slice(suffix);
            // GNU lread.c:5004 uses signed character-count arithmetic; native
            // Fintern then preserves it in make_multibyte_string (4798).
            let declared = long.schars() as i128 - short.schars() as i128 + name.schars() as i128;
            Some(
                neovm_value::heap_types::GnuDeclaredCharacterCount::try_from(declared).map(
                    |chars| RewrittenSymbolName {
                        bytes: rewritten,
                        chars,
                    },
                ),
            )
        })
        .transpose()
}

/// GNU aborts on negative native creation counts (alloc.c:2330). Represent
/// that invalid allocation request safely as a Lisp error instead of a Rust
/// panic. Intern-soft does not allocate and handles negative queries as misses.
#[cold]
#[inline(never)]
fn shorthand_character_count_error(
    error: neovm_value::heap_types::GnuDeclaredCharacterCountError,
) -> Flow {
    signal(LispCondition::Error, vec![Value::string(error.to_string())])
}

pub(crate) fn intern_soft_impl(eval: &mut super::eval::Context, args: &[Value]) -> EvalResult {
    expect_min_args("intern-soft", args, 1)?;
    expect_max_args("intern-soft", args, 2)?;
    let effective_obarray = effective_obarray_arg(eval, args);
    // GNU validates the obarray before coercing NAME (lread.c:4819-4828).
    // Retain the returned compatibility object, instead of converting twice.
    let selected = if is_global_obarray_proxy(eval, &effective_obarray) {
        SelectedInternSoftObarray::Global
    } else {
        match check_obarray_reader(effective_obarray) {
            Ok(value) => SelectedInternSoftObarray::Custom(CheckedInternSoftObarray {
                value,
                _mutator: std::marker::PhantomData,
            }),
            Err(rejected) => {
                // Fintern_soft shares check_obarray_slow's reset.
                reset_rejected_obarray(eval, rejected);
                return Err(signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("obarrayp"), rejected],
                ));
            }
        }
    };
    let query = if let Some(id) = symbol_id(&args[0], eval.symbol_mode()) {
        InternSoftQuery::Exact {
            id,
            original: args[0],
            name: neovm_value::intern::resolve_lisp_visible_symbol_name(id),
            _mutator: std::marker::PhantomData,
        }
    } else {
        let name = eval.expect_lisp_string(args[0])?;
        let name = match intern_shorthand_name(eval, name) {
            Ok(Some(rewritten)) => InternSoftQuery::Rewritten(rewritten),
            Ok(None) => match &selected {
                SelectedInternSoftObarray::Global => {
                    return Ok(eval
                        .obarray()
                        .intern_soft_name_query(neovm_value::intern::SymbolNameQuery::from(name))
                        .map(Value::from_sym_id)
                        .unwrap_or(Value::NIL));
                }
                SelectedInternSoftObarray::Custom(_) => InternSoftQuery::Spelling(name),
            },
            Err(neovm_value::heap_types::GnuDeclaredCharacterCountError::Negative) => {
                // GNU only calls oblookup for intern-soft (lread.c:4830):
                // no allocated name has a negative count, so this misses.
                // Keep the custom zero-bucket validation before returning.
                match &selected {
                    SelectedInternSoftObarray::Global => {}
                    SelectedInternSoftObarray::Custom(checked) => {
                        if obarray_len(checked.value).unwrap_or(0) == 0 {
                            return Err(signal(
                                LispCondition::WrongTypeArgument,
                                vec![Value::symbol("obarrayp"), effective_obarray],
                            ));
                        }
                    }
                }
                return Ok(Value::NIL);
            }
            Err(error @ neovm_value::heap_types::GnuDeclaredCharacterCountError::TooLarge) => {
                return Err(shorthand_character_count_error(error));
            }
        };
        name
    };
    let found = match selected {
        SelectedInternSoftObarray::Global => eval
            .obarray()
            .intern_soft_name_query(query.name_query())
            .map(Value::from_sym_id)
            .unwrap_or(Value::NIL),
        SelectedInternSoftObarray::Custom(checked) => {
            let obarray_val = checked.value;
            let vec_len = obarray_len(obarray_val).unwrap_or(0);
            if vec_len == 0 {
                return Err(signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("obarrayp"), effective_obarray],
                ));
            }
            let bucket_idx = obarray_hash_name_query(query.name_query(), vec_len);
            let bucket = obarray_bucket(obarray_val, bucket_idx).unwrap_or(Value::NIL);
            obarray_bucket_find_name_query(bucket, query.name_query()).unwrap_or(Value::NIL)
        }
    };
    Ok(query.resolve(found))
}

#[doc(hidden)]
#[inline]
pub fn builtin_obarray_make(args: Vec<Value>) -> EvalResult {
    builtin_obarray_make_slice(&args)
}

#[doc(hidden)]
pub fn builtin_obarray_make_slice(args: &[Value]) -> EvalResult {
    expect_args_range("obarray-make", &args, 0, 1)?;
    let size =
        neovm_value::alloc::ObarrayBits::try_from(args.first().copied().unwrap_or(Value::NIL))?;
    Value::try_obarray(size)
}

fn is_legacy_obarray_vector(value: Value) -> bool {
    value.is_vector()
        && value
            .as_vector_data()
            .is_some_and(|items| items.iter().all(|slot| slot.is_nil() || slot.is_cons()))
}

fn is_obarray_value(value: Value) -> bool {
    value.is_obarray() || is_legacy_obarray_vector(value)
}

fn make_compat_obarray() -> Value {
    // GNU lread.c:check_obarray_slow calls make_obarray(0), producing a
    // one-bucket obarray for the legacy vector slot-zero compatibility path.
    Value::obarray(1)
}

/// GNU `check_obarray` for callers that cannot build a Lisp `Flow` (the value
/// reader's symbol-token path). Returns the effective obarray object, or the
/// rejected value so the caller can signal `(wrong-type-argument obarrayp V)`
/// with GNU's payload (`lread.c:4644-4666`).
pub(crate) fn check_obarray_reader(value: Value) -> Result<Value, Value> {
    if is_obarray_value(value) {
        return Ok(value);
    }

    if value.is_vector() {
        let slots = value.as_vector_data().unwrap();
        if let Some(slot0) = slots.first() {
            if is_obarray_value(slot0) {
                return Ok(slot0);
            }
            if slot0 == Value::fixnum(0) {
                // GNU's legacy vector: store a real obarray object in slot 0
                // and use it for the rest of the read.
                let obarray = make_compat_obarray();
                let _ = value.set_vector_slot(0, obarray);
                return Ok(obarray);
            }
        }
    }

    Err(value)
}

#[doc(hidden)]
pub fn check_obarray_value(value: Value) -> Result<Value, Flow> {
    check_obarray_reader(value).map_err(|value| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("obarrayp"), value],
        )
    })
}

/// GNU `check_obarray_slow` resets `Vobarray` to the initial obarray before
/// signalling when the rejected value is the current obarray
/// (`lread.c:4662-4665`). Neomacs's dynamic binding is the `obarray` value
/// cell, so writing the global proxy reproduces that reset inside the
/// current `let`; the specpdl unwind restores the outer value as usual.
pub(crate) fn reset_rejected_obarray(eval: &mut super::eval::Context, rejected: Value) {
    // GNU compares `Vobarray` with `BASE_EQ`; a distinct but `equal` vector
    // is not the current obarray.
    if current_lisp_obarray_value(eval).bits() != rejected.bits() {
        return;
    }
    static OBARRAY: WellKnown = WellKnown::Obarray;
    static NEOVM_OBARRAY_OBJECT: WellKnown = WellKnown::NeovmObarrayObject;
    if let Some(global) = eval.builtin_var_value(NEOVM_OBARRAY_OBJECT.id()) {
        // The ordinary `setq` store, including projected bindings, so the
        // handler sees the reset exactly as GNU's `SET_SYMBOL_VAL` does.
        let _ = eval.assign_setq_dynamic_by_id(OBARRAY.id(), global);
    }
}

/// GNU's reader interns every symbol token into the current obarray while
/// reading: `oblookup` finds an existing symbol or `intern_driver` creates a
/// new one and prepends it to the bucket (`lread.c:4217-4249`). Interning a
/// spelling into a custom obarray therefore yields a fresh, non-canonical
/// symbol, not the global one, and a spelling already present yields the
/// object that obarray holds.
///
/// OBARRAY must have passed [`check_obarray_reader`]. Returns the rejected
/// value when the obarray has no buckets (GNU signals `wrong-type-argument
/// obarrayp` for that too, as `intern` does).
pub(crate) fn obarray_intern_reader_name(
    obarray: Value,
    name: neovm_value::heap_types::LispString,
) -> Result<Value, Value> {
    let len = obarray_len(obarray).unwrap_or(0);
    if len == 0 {
        return Err(obarray);
    }
    let query = neovm_value::intern::SymbolNameQuery::from(&name);
    let idx = obarray_hash_name_query(query, len);
    let bucket = obarray_bucket(obarray, idx).unwrap_or(Value::NIL);
    if let Some(sym) = obarray_bucket_find_name_query(bucket, query) {
        return Ok(sym);
    }
    // GNU's single creation path shares `Fmake_symbol` for both obarrays
    // (`intern_driver`, lread.c:4705-4708); the reader's token string becomes
    // the new symbol's name object.
    let sym = Value::from_sym_id(
        neovm_value::intern::make_collectable_uninterned_symbol_with_name_value(
            Value::heap_string(name),
        ),
    );
    let new_bucket = Value::cons(sym, bucket);
    let _ = set_obarray_bucket(obarray, idx, new_bucket);
    note_obarray_symbol_added(obarray);
    grow_obarray_vector_if_needed(obarray);
    Ok(sym)
}

pub(crate) fn expect_obarray_vector_id(value: &Value) -> Result<Value, Flow> {
    check_obarray_value(*value)
}

#[doc(hidden)]
pub fn obarray_buckets(value: Value) -> Option<Vec<Value>> {
    if value.is_obarray() {
        return value
            .as_obarray_obj()
            .map(|obj| obj.buckets.as_slice().to_vec());
    }
    value.as_vector_data().map(|items| items.to_vec())
}

#[doc(hidden)]
pub fn obarray_bucket(value: Value, idx: usize) -> Option<Value> {
    if value.is_obarray() {
        return value
            .as_obarray_obj()
            .and_then(|obj| obj.buckets.get(idx).copied());
    }
    value.as_vector_data().and_then(|items| items.get(idx))
}

#[doc(hidden)]
pub fn obarray_len(value: Value) -> Option<usize> {
    if value.is_obarray() {
        return value.as_obarray_obj().map(|obj| obj.buckets.len());
    }
    value.as_vector_data().map(|items| items.len())
}

#[doc(hidden)]
pub fn set_obarray_bucket(value: Value, idx: usize, bucket: Value) -> bool {
    if value.is_obarray() {
        return value
            .with_obarray_mut(|obj| {
                if let Some(slot) = obj.buckets.get_mut(idx) {
                    *slot = bucket;
                    true
                } else {
                    false
                }
            })
            .unwrap_or(false);
    }
    value.set_vector_slot(idx, bucket)
}

#[doc(hidden)]
pub fn replace_obarray_buckets(value: Value, buckets: Vec<Value>) -> bool {
    if value.is_obarray() {
        return value
            .with_obarray_mut(|obj| {
                obj.buckets = buckets.into();
                true
            })
            .unwrap_or(false);
    }
    value.replace_vector_data(buckets)
}

#[doc(hidden)]
pub fn note_obarray_symbol_added(value: Value) {
    let _ = value.with_obarray_mut(|obj| {
        obj.count = obj.count.saturating_add(1);
    });
}

pub(crate) fn note_obarray_symbol_removed(value: Value) {
    let _ = value.with_obarray_mut(|obj| {
        obj.count = obj.count.saturating_sub(1);
    });
}

#[doc(hidden)]
#[doc(hidden)]
pub fn builtin_obarray_clear_1(obarray_arg: Value) -> EvalResult {
    let obarray_val = expect_obarray_vector_id(&obarray_arg)?;
    let vec_len = obarray_len(obarray_val).unwrap_or(0);
    let _ = replace_obarray_buckets(obarray_val, vec![Value::NIL; vec_len]);
    let _ = obarray_val.with_obarray_mut(|obj| obj.count = 0);
    Ok(Value::NIL)
}

pub fn builtin_obarray_clear(args: Vec<Value>) -> EvalResult {
    expect_args("obarray-clear", &args, 1)?;
    builtin_obarray_clear_1(args[0])
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_minibuffer_innermost_command_loop_p(args: Vec<Value>) -> EvalResult {
    expect_args_range("minibuffer-innermost-command-loop-p", &args, 0, 1)?;
    Ok(Value::NIL)
}

#[doc(hidden)]
#[inline]
pub fn builtin_raise_frame(
    eval: &mut crate::emacs_core::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_raise_frame_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_raise_frame_slice(
    eval: &mut crate::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args_range("raise-frame", &args, 0, 1)?;
    if let Some(frame) = args.first()
        && !frame.is_nil()
    {
        let is_live = frame.as_frame_id().is_some_and(|id| {
            eval.frames
                .get(neovm_value::display_vocab::FrameId(id))
                .is_some()
        });
        if !is_live {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("frame-live-p"), *frame],
            ));
        }
    }
    Ok(Value::NIL)
}

#[doc(hidden)]
#[inline]
pub fn builtin_redisplay(
    eval: &mut crate::emacs_core::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_redisplay_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_redisplay_slice(
    eval: &mut crate::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args_range("redisplay", &args, 0, 1)?;
    // GNU `Fredisplay` (`src/dispnew.c:7021-7034`):
    // 1. Call `swallow_events (true)` BEFORE checking `executing-kbd-macro`.
    //    Ungated across Main, Green, and `ParallelActive` owners (under
    //    `ParallelClass::World` serial `WorldTurn`), matching GNU and
    //    Neomacs's other timer-servicing wait paths (`sit-for`, `sleep-for`,
    //    `accept-process-output`, `input-pending-p`).
    // 2. If `executing-kbd-macro` is non-nil, return nil without running
    //    `redisplay_preserve_echo_area (2)`.
    // 3. Run `redisplay_preserve_echo_area (2)` and return t.
    //    GNU ignores FORCE; default `NEOMACS_REDISPLAY_IDLE_SKIP=on` ignores
    //    FORCE as well (explicit `off` is retained as a diagnostic knob).
    if eval.swallow_events_is_idle_noop() {
        #[cfg(any(test, feature = "test-support"))]
        eval.record_swallow_events_fast_path_hit();
    } else {
        crate::emacs_core::eval::hooks_proof::wait::swallow_events(eval, true)?;
    }
    if eval
        .builtin_var_value(neovm_value::intern::WellKnown::ExecutingKbdMacro.id())
        .is_some_and(|value| !value.is_nil())
    {
        return Ok(Value::NIL);
    }
    let force = args.first().is_some_and(|value| value.is_truthy());
    eval.redisplay_with_force(force)?;
    Ok(Value::T)
}

#[doc(hidden)]
#[inline]
pub fn builtin_suspend_emacs(eval: &mut super::eval::Context, args: Vec<Value>) -> EvalResult {
    builtin_suspend_emacs_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_suspend_emacs_slice(eval: &mut super::eval::Context, args: &[Value]) -> EvalResult {
    super::eval::lifecycle::suspend_emacs(eval, args)
}

#[doc(hidden)]
#[inline]
pub fn builtin_rename_buffer(eval: &mut super::eval::Context, args: Vec<Value>) -> EvalResult {
    builtin_rename_buffer_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_rename_buffer_slice(eval: &mut super::eval::Context, args: &[Value]) -> EvalResult {
    expect_args_range("rename-buffer", &args, 1, 2)?;
    let requested_name = args[0];
    let name = expect_string_lossy(&requested_name)?;

    if name.is_empty() {
        return Err(signal(
            "error",
            vec![Value::string("Empty string is invalid as a buffer name")],
        ));
    }

    let (current_id, old_name) = match eval.edit.buffers.current_buffer() {
        Some(buf) => (buf.id(), buf.name_value()),
        None => {
            return Err(signal("error", vec![Value::string("No current buffer")]));
        }
    };
    let old_name_text = expect_string_lossy(&old_name)?;
    let unique = args.get(1).copied().unwrap_or(Value::NIL);

    let new_name = match eval.edit.buffers.find_buffer_by_name(&name) {
        Some(existing_id) if existing_id == current_id && unique.is_nil() => {
            // GNU returns the buffer's stored name object, not an equal string
            // supplied by the caller, and performs no rename side effects.
            return Ok(old_name);
        }
        Some(_other_id) => {
            if unique.is_nil() {
                return Err(signal(
                    "error",
                    vec![Value::string(format!("Buffer name `{}' is in use", name))],
                ));
            }
            neovm_edit::emacs_core::buffer::generate_new_buffer_name_value_in_state(
                &eval.edit.buffers,
                requested_name,
                Some(&old_name_text),
            )?
        }
        None => requested_name,
    };

    let _ = eval.edit.buffers.rename_buffer(current_id, new_name);
    // GNU `Frename_buffer` calls `bset_update_mode_line` only after a real
    // rename (buffer.c:1690-1720).  That helper raises global
    // `update_mode_lines` even when CURRENT-BUFFER is offscreen, which makes
    // a subsequent file/Dired buffer switch rebuild the selected window's
    // menu as well as its chrome.
    // GNU bset_update_mode_line is SOME. The typed helper marks only
    // windows sharing this buffer's text and requests the menu rebuild.
    // Broad chrome cache dirtiness would evaluate unrelated :eval forms.
    eval.gnu_mark_buffer_mode_line(current_id);

    // GNU `Frename_buffer` (buffer.c:1726) runs `buffer-list-update-hook'
    // after updating the buffer's name in `Vbuffer_alist', unless the buffer
    // has hooks inhibited.  This also makes `set-visited-file-name' (which
    // renames the buffer via `rename-buffer') fire the hook like GNU.
    if !eval.edit.buffers.buffer_hooks_inhibited(current_id) {
        neovm_edit::emacs_core::buffer::run_buffer_list_update_hook(eval)?;
    }

    // Hooks may themselves rename the buffer. GNU refetches the slot after
    // running them rather than returning a stale local copy.
    Ok(eval
        .edit
        .buffers
        .get(current_id)
        .map(|buffer| buffer.name_value())
        .unwrap_or(Value::NIL))
}

#[doc(hidden)]
#[inline]
pub fn builtin_set_buffer_major_mode(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_set_buffer_major_mode_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_set_buffer_major_mode_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("set-buffer-major-mode", &args, 1)?;
    let buffer_id = expect_buffer_id(&args[0])?;
    let Some(target_buf) = eval.edit.buffers.get(buffer_id) else {
        return Err(signal(
            "error",
            vec![Value::string("Attempt to set major mode for a dead buffer")],
        ));
    };

    let mut function = if target_buf.name_value() == Value::string("*scratch*") {
        eval.visible_variable_value_or_nil("initial-major-mode")
    } else {
        neovm_edit::buffer::buffer::lookup_buffer_slot("major-mode")
            .map(|info| eval.edit.buffers.buffer_defaults[info.offset.index()])
            .unwrap_or(Value::NIL)
    };

    if function.is_nil() {
        let current_major_mode = eval.visible_variable_value_or_nil("major-mode");
        if !current_major_mode.is_nil() {
            let mode_class = eval.funcall_general(
                Value::symbol("get"),
                vec![current_major_mode, Value::symbol("mode-class")],
            )?;
            if mode_class.is_nil() {
                function = current_major_mode;
            }
        }
    }

    if function.is_nil() {
        return Ok(Value::NIL);
    }

    let saved_current = eval.edit.buffers.current_buffer_id();
    let mode_result = (|| -> EvalResult {
        eval.switch_current_buffer(buffer_id)?;
        let _ = eval.funcall_general(function, vec![])?;
        Ok(Value::NIL)
    })();

    if let Some(prev_id) = saved_current {
        eval.restore_current_buffer_if_live(prev_id);
    }

    mode_result
}

#[doc(hidden)]
#[inline]
pub fn builtin_set_buffer_redisplay(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_set_buffer_redisplay_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_set_buffer_redisplay_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("set-buffer-redisplay", &args, 4)?;
    // GNU xdisp.c:928 ignores watcher WHERE and marks current_buffer,
    // even when it is undisplayed. This is SOME, not global ALL.
    if let Some(buffer) = eval.edit.buffers.current_buffer_id() {
        eval.gnu_mark_buffer_mode_line(buffer);
        // GNU xdisp.c:929 also sets
        // `current_buffer->prevent_redisplay_optimizations_p`, which makes
        // `current_matrix_up_to_date_p` false for every window showing the
        // buffer (src/xdisp.c:20557-20586).  Raise it as the buffer's own
        // witness: the body-redisplay revision is reserved for an explicit
        // body invalidation and must not relayout text here.
        eval.gnu_mark_buffer_prevent_redisplay_optimizations(buffer);
    }
    eval.invalidate_redisplay();
    Ok(Value::NIL)
}

#[doc(hidden)]
#[inline]
pub fn builtin_re_describe_compiled(args: Vec<Value>) -> EvalResult {
    builtin_re_describe_compiled_slice(&args)
}

#[doc(hidden)]
pub fn builtin_re_describe_compiled_slice(args: &[Value]) -> EvalResult {
    expect_args_range("re--describe-compiled", &args, 1, 2)?;
    Ok(Value::NIL)
}

#[doc(hidden)]
#[inline]
pub fn builtin_map_charset_chars(eval: &mut super::eval::Context, args: Vec<Value>) -> EvalResult {
    builtin_map_charset_chars_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_map_charset_chars_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    let symbol_mode = eval.symbol_mode();
    expect_args_range("map-charset-chars", &args, 2, 5)?;
    let charset = args[1].as_symbol_name(symbol_mode).ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("charsetp"), args[1]],
        )
    })?;
    let from_code = match args.get(3).copied().filter(|v| !v.is_nil()) {
        Some(value) => Some(expect_wholenump(&value)?),
        None => None,
    };
    let to_code = match args.get(4).copied().filter(|v| !v.is_nil()) {
        Some(value) => Some(expect_wholenump(&value)?),
        None => None,
    };
    let ranges =
        neovm_text::emacs_core::charset::map_charset_char_ranges(charset, from_code, to_code)
            .ok_or_else(|| {
                signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("charsetp"), args[1]],
                )
            })?;
    let function = args[0];
    let arg = args.get(2).copied().unwrap_or(Value::NIL);
    for (from, to) in ranges {
        let range = Value::cons(Value::fixnum(i64::from(from)), Value::fixnum(i64::from(to)));
        eval.funcall_general(function, vec![range, arg])?;
    }
    Ok(Value::NIL)
}

// map-keymap and map-keymap-internal are now eval-backed in keymaps.rs

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
#[inline]
pub(crate) fn builtin_mapbacktrace(args: Vec<Value>) -> EvalResult {
    builtin_mapbacktrace_slice(&args)
}

pub(crate) fn builtin_mapbacktrace_slice(args: &[Value]) -> EvalResult {
    expect_args_range("mapbacktrace", &args, 1, 2)?;
    match args[0].kind() {
        ValueKind::Nil | ValueKind::T => {
            return Err(signal(LispCondition::VoidFunction, vec![args[0]]));
        }
        ValueKind::Symbol(_)
        | ValueKind::Subr(_)
        | ValueKind::Veclike(VecLikeType::Subr)
        | ValueKind::Veclike(VecLikeType::Lambda)
        | ValueKind::Veclike(VecLikeType::Macro)
        | ValueKind::Veclike(VecLikeType::ByteCode) => {}
        _ => {
            return Err(signal(LispCondition::InvalidFunction, vec![args[0]]));
        }
    }
    Ok(Value::NIL)
}

#[doc(hidden)]
#[doc(hidden)]
pub fn builtin_make_record_3(type_arg: Value, length_arg: Value, init: Value) -> EvalResult {
    use neovm_value::alloc::{AllocLen, RecordLen, reserved_values};
    let length = RecordLen::try_from(length_arg)?;
    let mut items = reserved_values(length)?;
    items.resize(length.capacity(), init);
    items[0] = type_arg;
    Ok(Value::make_record(items))
}

pub fn builtin_make_record(args: Vec<Value>) -> EvalResult {
    expect_args("make-record", &args, 3)?;
    builtin_make_record_3(args[0], args[1], args[2])
}

#[doc(hidden)]
#[inline]
pub fn builtin_marker_last_position(args: Vec<Value>) -> EvalResult {
    builtin_marker_last_position_slice(&args)
}

#[doc(hidden)]
pub fn builtin_marker_last_position_slice(args: &[Value]) -> EvalResult {
    expect_args("marker-last-position", &args, 1)?;
    if !super::marker::is_marker(&args[0]) {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("markerp"), args[0]],
        ));
    }
    match args[0].kind() {
        ValueKind::Veclike(VecLikeType::Marker) => {
            let marker = args[0].as_marker_data().unwrap();
            // GNU `Fmarker_last_position` (marker.c:458) returns the
            // marker's last known position even after detach.  Neomacs
            // tracks this with `last_position_valid`, set the first time
            // the marker is positioned and preserved across detach.
            let last = if marker.last_position_valid() {
                marker.charpos.to_lisp().as_i64()
            } else {
                0
            };
            Ok(Value::fixnum(last))
        }
        ValueKind::Veclike(VecLikeType::Vector) => {
            let items = args[0].as_vector_data().unwrap().clone();
            Ok(items
                .get(2)
                .and_then(|value| value.as_fixnum())
                .map(Value::fixnum)
                .unwrap_or_else(|| Value::fixnum(0)))
        }
        _ => unreachable!("markerp check above guarantees a tagged marker object"),
    }
}

#[doc(hidden)]
#[inline]
pub fn builtin_newline_cache_check(args: Vec<Value>) -> EvalResult {
    builtin_newline_cache_check_slice(&args)
}

#[doc(hidden)]
pub fn builtin_newline_cache_check_slice(args: &[Value]) -> EvalResult {
    expect_args_range("newline-cache-check", &args, 0, 1)?;
    if let Some(buffer) = args.first()
        && !buffer.is_nil()
        && !buffer.is_buffer()
    {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("bufferp"), *buffer],
        ));
    }
    Ok(Value::NIL)
}

#[doc(hidden)]
#[inline]
pub fn builtin_menu_or_popup_active_p(args: Vec<Value>) -> EvalResult {
    builtin_menu_or_popup_active_p_slice(&args)
}

#[doc(hidden)]
pub fn builtin_menu_or_popup_active_p_slice(args: &[Value]) -> EvalResult {
    expect_args("menu-or-popup-active-p", &args, 0)?;
    Ok(Value::NIL)
}

#[doc(hidden)]
pub fn builtin_native_comp_available_p(args: Vec<Value>) -> EvalResult {
    expect_args("native-comp-available-p", &args, 0)?;
    Ok(Value::NIL)
}

/// Look up one keyword property on a font entity/spec field vector. Entity
/// keys are keywords, so the `:` prefix is stripped before matching.
fn font_entity_field(fields: &[Value], name: &str, symbol_mode: SymbolMode) -> Option<Value> {
    let mut index = 1;
    while index + 1 < fields.len() {
        if fields[index]
            .as_symbol_name(symbol_mode)
            .is_some_and(|key| key.trim_start_matches(':') == name)
        {
            return Some(fields[index + 1]);
        }
        index += 2;
    }
    None
}

fn font_entity_set_field(
    fields: &mut Vec<Value>,
    name: &'static str,
    value: Value,
    symbol_mode: SymbolMode,
) {
    let mut index = 1;
    while index + 1 < fields.len() {
        if fields[index]
            .as_symbol_name(symbol_mode)
            .is_some_and(|key| key.trim_start_matches(':') == name)
        {
            fields[index + 1] = value;
            return;
        }
        index += 2;
    }
    fields.push(Value::keyword(name));
    fields.push(value);
}

/// `eq`-style comparison for the requested-size cache key. Nil, fixnum, and
/// float are the only shapes `open-font` accepts here.
fn opened_font_size_key_matches(candidate: Value, key: Value) -> bool {
    match (candidate.kind(), key.kind()) {
        (ValueKind::Nil, ValueKind::Nil) => true,
        (ValueKind::Fixnum(left), ValueKind::Fixnum(right)) => left == right,
        (ValueKind::Float, ValueKind::Float) => {
            candidate.xfloat().to_bits() == key.xfloat().to_bits()
        }
        _ => false,
    }
}

fn opened_font_cache_lookup(cache: Value, key: Value) -> Option<Value> {
    let mut cursor = cache;
    while cursor.is_cons() {
        let entry = cursor.cons_car();
        if entry.is_cons() && opened_font_size_key_matches(entry.cons_car(), key) {
            return Some(entry.cons_cdr());
        }
        cursor = cursor.cons_cdr();
    }
    None
}

#[doc(hidden)]
#[inline]
pub fn builtin_open_font(eval: &mut super::eval::Context, args: Vec<Value>) -> EvalResult {
    builtin_open_font_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_open_font_slice(eval: &mut super::eval::Context, args: &[Value]) -> EvalResult {
    use crate::emacs_core::eval::{FontOpenEntityRequest, FontOpeningSize, NonPositivePixelSize};
    use neovm_value::display_vocab::FontEntityHandle;

    expect_args_range("open-font", &args, 1, 3)?;
    let symbol_mode = eval.symbol_mode();
    // GNU decodes FRAME before CHECK_FONT_ENTITY and the size operand.
    let frame_id = match args.get(2) {
        None => eval
            .frame_manager()
            .selected_frame()
            .map(|frame| frame.id)
            .ok_or_else(|| signal("error", vec![Value::string("No selected frame")]))?,
        Some(value) if value.is_nil() => eval
            .frame_manager()
            .selected_frame()
            .map(|frame| frame.id)
            .ok_or_else(|| signal("error", vec![Value::string("No selected frame")]))?,
        Some(value) if value.is_frame() => {
            let frame_id =
                neovm_value::display_vocab::FrameId(value.as_frame_id().expect("frame value"));
            if eval.frame_manager().get(frame_id).is_none() {
                return Err(signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("frame-live-p"), *value],
                ));
            }
            frame_id
        }
        Some(value) => {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("frame-live-p"), *value],
            ));
        }
    };

    let entity = args[0];
    let entity_fields: Vec<Value> = entity
        .as_vector_data()
        .map(|fields| fields.to_vec())
        .unwrap_or_default();
    let is_font_entity = entity_fields
        .first()
        .is_some_and(|tag| tag.as_symbol_name(symbol_mode) == Some(":font-entity"));
    if !is_font_entity {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("font-entity"), entity],
        ));
    }

    // GNU `Fopen_font` (`src/font.c:5244-5266`) validates the size operand:
    // NIL forwards the entity's size, an integer is pixels, a float is
    // points converted through the frame resolution, and an explicit 0
    // becomes 120. `font_open_entity` (`src/font.c:2943-2944`) then opens a
    // fixed-size entity at its own size whatever the operand. That final
    // pixel size is what the object's `:size` reports and what the
    // per-entity cache is keyed by, so `(eq (open-font e 0) (open-font e 120))`
    // holds as in GNU. A size of zero or less reaches the native driver
    // unchanged (`FontOpeningSize::DriverChosen`).
    #[derive(Clone, Copy)]
    enum SizeRequest {
        EntityDefault,
        Integer(i64),
        Float(f64),
    }
    let size_argument = args.get(1).copied().filter(|value| !value.is_nil());
    let request = match size_argument {
        None => SizeRequest::EntityDefault,
        Some(value) if value.is_fixnum() => {
            let size = value.as_fixnum().expect("fixnum");
            if !(i64::from(i32::MIN)..=i64::from(i32::MAX)).contains(&size) {
                return Err(signal(LispCondition::ArgsOutOfRange, vec![entity, value]));
            }
            SizeRequest::Integer(size)
        }
        Some(value) if value.is_float() => SizeRequest::Float(value.xfloat()),
        Some(value) => {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("numberp"), value],
            ));
        }
    };
    let entity_size = font_entity_field(&entity_fields, "size", symbol_mode)
        .and_then(|value| value.as_fixnum())
        .unwrap_or(0);

    // The host opens (directly on main, over the font hop from a hosted
    // Green worker, S3b.1 class 1b-v); this thread builds the font object.
    if !eval.has_frame_host_route() {
        return Ok(Value::NIL);
    }
    let operand = match request {
        SizeRequest::EntityDefault => entity_size,
        SizeRequest::Integer(operand) => operand,
        SizeRequest::Float(points) => {
            let Some(operand) = eval
                .font_open_point_pixels_where_hosted(points)?
                .map_err(|error| signal("error", vec![Value::string(error)]))?
            else {
                return Ok(Value::NIL);
            };
            if !(i64::from(i32::MIN)..=i64::from(i32::MAX)).contains(&operand) {
                return Err(signal(LispCondition::ArgsOutOfRange, vec![entity, args[1]]));
            }
            operand
        }
    };
    let operand = match request {
        // NIL size does not take the explicit-argument 0 -> 120 rule.
        SizeRequest::EntityDefault => operand,
        SizeRequest::Integer(_) | SizeRequest::Float(_) if operand == 0 => 120,
        SizeRequest::Integer(_) | SizeRequest::Float(_) => operand,
    };
    let pixel_size = if entity_size != 0 {
        entity_size
    } else {
        operand
    };
    let opening_size = match NonPositivePixelSize::new(pixel_size) {
        Some(size) => FontOpeningSize::DriverChosen(size),
        None => FontOpeningSize::Pixels(
            u32::try_from(pixel_size)
                .ok()
                .and_then(std::num::NonZeroU32::new)
                .unwrap_or(std::num::NonZeroU32::MAX),
        ),
    };
    let size_key = Value::fixnum(pixel_size);
    let reported_size = pixel_size;

    // GNU reuses the opened font object cached on its entity for the same
    // pixel size. Keep the same per-entity cache in a hidden entity property,
    // which also roots the Value for the garbage collector exactly as long as
    // the entity lives.
    let cache = font_entity_field(&entity_fields, "neomacs-opened-fonts", symbol_mode)
        .unwrap_or(Value::NIL);
    if let Some(opened) = opened_font_cache_lookup(cache, size_key) {
        return Ok(opened);
    }

    let handle = font_entity_field(&entity_fields, "neomacs-entity-handle", symbol_mode)
        .and_then(|value| value.as_int())
        .and_then(|value| u32::try_from(value).ok())
        .and_then(FontEntityHandle::new);
    let opened = eval
        .open_font_entity_where_hosted(FontOpenEntityRequest {
            frame_id,
            handle,
            size: opening_size,
            reported_size: Some(reported_size),
        })?
        .map_err(|error| signal("error", vec![Value::string(error)]))?;
    let Some(opened) = opened else {
        return Ok(Value::NIL);
    };
    // On a worker the open hopped (S3b.1 hop-roots): another owner may have
    // changed ENTITY meanwhile, so read its fields and cache again rather
    // than writing back the copy taken before the hop. An entry another
    // owner cached for this size wins, keeping GNU's `eq` per entity.
    let mut entity_fields: Vec<Value> = entity
        .as_vector_data()
        .map(|fields| fields.to_vec())
        .unwrap_or_default();
    let cache = font_entity_field(&entity_fields, "neomacs-opened-fonts", symbol_mode)
        .unwrap_or(Value::NIL);
    if let Some(cached) = opened_font_cache_lookup(cache, size_key) {
        return Ok(cached);
    }
    let opened = crate::emacs_core::eval::display_query_hooks::font_object_from_opened(&opened);

    let cache_entry = Value::cons(size_key, opened);
    let cache = Value::cons(cache_entry, cache);
    font_entity_set_field(
        &mut entity_fields,
        "neomacs-opened-fonts",
        cache,
        symbol_mode,
    );
    let _ = entity.replace_vector_data(entity_fields);
    Ok(opened)
}

#[doc(hidden)]
#[inline]
pub fn builtin_object_intervals(eval: &mut super::eval::Context, args: Vec<Value>) -> EvalResult {
    builtin_object_intervals_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_object_intervals_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("object-intervals", &args, 1)?;
    let intervals = if args[0].is_string() {
        let len = args[0]
            .as_lisp_string()
            .expect("string value must carry LispString payload")
            .schars();
        let Some(table) =
            neovm_value::value::borrow_string_text_properties_table_for_value(args[0])
        else {
            return Ok(Value::NIL);
        };
        table.expose_object_interval_plist_runs_for_char_len(CharLen::new(len))
    } else if args[0].is_buffer() {
        let id = args[0].as_buffer_id().expect("buffer value has id");
        let Some(buf) = eval.edit.buffers.get_any(id) else {
            return Ok(Value::NIL);
        };
        buf.expose_text_props_object_interval_plist_runs()
    } else {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("buffer-or-string-p"), args[0]],
        ));
    };

    Ok(Value::list(
        intervals
            .into_iter()
            .map(|(start, end, plist)| {
                Value::list(vec![
                    Value::fixnum(start.get() as i64),
                    Value::fixnum(end.get() as i64),
                    plist,
                ])
            })
            .collect(),
    ))
}

#[doc(hidden)]
#[inline]
pub fn builtin_optimize_char_table(args: Vec<Value>, symbol_mode: SymbolMode) -> EvalResult {
    builtin_optimize_char_table_slice(&args, symbol_mode)
}

#[doc(hidden)]
pub fn builtin_optimize_char_table_slice(args: &[Value], symbol_mode: SymbolMode) -> EvalResult {
    expect_args_range("optimize-char-table", &args, 1, 2)?;
    let test = match args.get(1) {
        None => super::chartable::OptimizeCharTableTest::Equal,
        Some(value) if value.is_nil() || value.is_symbol_named("equal", symbol_mode) => {
            super::chartable::OptimizeCharTableTest::Equal
        }
        Some(value) if value.is_symbol_named("eq", symbol_mode) => {
            super::chartable::OptimizeCharTableTest::Eq
        }
        Some(_) => return Ok(Value::NIL),
    };
    super::chartable::optimize_char_table_with_symbols(&args[0], test, symbol_mode)?;
    Ok(Value::NIL)
}

#[doc(hidden)]
#[inline]
pub fn builtin_profiler_cpu_log(ctx: &mut super::eval::Context, args: Vec<Value>) -> EvalResult {
    builtin_profiler_cpu_log_slice(ctx, &args)
}

#[doc(hidden)]
pub fn builtin_profiler_cpu_log_slice(
    ctx: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("profiler-cpu-log", &args, 0)?;
    Ok(ctx.profiler_cpu_log().unwrap_or(Value::NIL))
}

#[doc(hidden)]
#[inline]
pub fn builtin_profiler_cpu_running_p(
    ctx: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_profiler_cpu_running_p_slice(ctx, &args)
}

#[doc(hidden)]
pub fn builtin_profiler_cpu_running_p_slice(
    ctx: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("profiler-cpu-running-p", &args, 0)?;
    Ok(Value::bool(ctx.profiler_cpu_running()))
}

#[doc(hidden)]
#[inline]
pub fn builtin_profiler_cpu_start(ctx: &mut super::eval::Context, args: Vec<Value>) -> EvalResult {
    builtin_profiler_cpu_start_slice(ctx, &args)
}

#[doc(hidden)]
pub fn builtin_profiler_cpu_start_slice(
    ctx: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("profiler-cpu-start", &args, 1)?;
    if ctx.profiler_cpu_running() {
        return Err(signal(
            "error",
            vec![Value::string("CPU profiler is already running")],
        ));
    }
    let Some(interval) = args[0].as_fixnum().filter(|interval| *interval > 0) else {
        return Err(signal(
            "error",
            vec![Value::string("Invalid sampling interval")],
        ));
    };
    // NOTE: the actual start MUST run in every build. Do not wrap it in
    // `debug_assert!`, which is stripped in release builds and would leave the
    // CPU profiler silently disabled in the shipped (release-only) runtime.
    let started = ctx.profiler_cpu_start(interval as u64);
    debug_assert!(
        started,
        "profiler-cpu-start must engage after the running/interval guards above"
    );
    Ok(Value::T)
}

#[doc(hidden)]
#[inline]
pub fn builtin_profiler_cpu_stop(ctx: &mut super::eval::Context, args: Vec<Value>) -> EvalResult {
    builtin_profiler_cpu_stop_slice(ctx, &args)
}

#[doc(hidden)]
pub fn builtin_profiler_cpu_stop_slice(
    ctx: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("profiler-cpu-stop", &args, 0)?;
    Ok(Value::bool(ctx.profiler_cpu_stop()))
}

#[doc(hidden)]
#[inline]
pub fn builtin_profiler_memory_log(ctx: &mut super::eval::Context, args: Vec<Value>) -> EvalResult {
    builtin_profiler_memory_log_slice(ctx, &args)
}

#[doc(hidden)]
pub fn builtin_profiler_memory_log_slice(
    ctx: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("profiler-memory-log", &args, 0)?;
    Ok(ctx.profiler_memory_log().unwrap_or(Value::NIL))
}

#[doc(hidden)]
#[inline]
pub fn builtin_profiler_memory_running_p(
    ctx: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_profiler_memory_running_p_slice(ctx, &args)
}

#[doc(hidden)]
pub fn builtin_profiler_memory_running_p_slice(
    ctx: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("profiler-memory-running-p", &args, 0)?;
    Ok(Value::bool(ctx.profiler_memory_running()))
}

#[doc(hidden)]
#[inline]
pub fn builtin_profiler_memory_start(
    ctx: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_profiler_memory_start_slice(ctx, &args)
}

#[doc(hidden)]
pub fn builtin_profiler_memory_start_slice(
    ctx: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("profiler-memory-start", &args, 0)?;
    if !ctx.profiler_memory_start() {
        Err(signal(
            "error",
            vec![Value::string("Memory profiler is already running")],
        ))
    } else {
        Ok(Value::T)
    }
}

#[doc(hidden)]
#[inline]
pub fn builtin_profiler_memory_stop(
    ctx: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_profiler_memory_stop_slice(ctx, &args)
}

#[doc(hidden)]
pub fn builtin_profiler_memory_stop_slice(
    ctx: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("profiler-memory-stop", &args, 0)?;
    Ok(Value::bool(ctx.profiler_memory_stop()))
}

#[doc(hidden)]
#[inline]
pub fn builtin_pdumper_stats(args: Vec<Value>) -> EvalResult {
    builtin_pdumper_stats_slice(&args)
}

#[doc(hidden)]
pub fn builtin_pdumper_stats_slice(args: &[Value]) -> EvalResult {
    expect_args("pdumper-stats", &args, 0)?;
    Ok(crate::emacs_core::pdump::runtime::pdumper_stats_value().unwrap_or(Value::NIL))
}

#[doc(hidden)]
#[inline]
pub fn builtin_position_symbol(ctx: &mut super::eval::Context, args: Vec<Value>) -> EvalResult {
    builtin_position_symbol_slice(ctx, &args)
}

#[doc(hidden)]
pub fn builtin_position_symbol_slice(ctx: &mut super::eval::Context, args: &[Value]) -> EvalResult {
    expect_args("position-symbol", &args, 2)?;
    let sym = if args[0].is_bare_symbol() {
        args[0]
    } else if args[0].is_symbol_with_pos() {
        args[0].as_symbol_with_pos_sym().unwrap()
    } else {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![
                Value::list(vec![
                    Value::symbol("symbolp"),
                    Value::symbol("symbol-with-pos-p"),
                ]),
                args[0],
            ],
        ));
    };
    let pos_val = if let Some(n) = args[1].as_fixnum() {
        Value::fixnum(n)
    } else if let Some(p) = args[1].as_symbol_with_pos_pos() {
        Value::fixnum(p)
    } else {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("fixnum-or-symbol-with-pos-p"), args[1]],
        ));
    };
    Ok(ctx.tagged_heap.alloc_symbol_with_pos(sym, pos_val))
}

#[doc(hidden)]
#[inline]
pub fn builtin_record(args: Vec<Value>) -> EvalResult {
    builtin_record_slice(&args)
}

#[doc(hidden)]
pub fn builtin_record_slice(args: &[Value]) -> EvalResult {
    if args.is_empty() {
        return Err(signal(
            LispCondition::WrongNumberOfArguments,
            vec![Value::symbol("record"), Value::fixnum(0)],
        ));
    }
    Ok(Value::make_record(args.to_vec()))
}

#[doc(hidden)]
pub fn builtin_recordp_1(_eval: &mut super::eval::Context, arg: Value) -> EvalResult {
    Ok(Value::bool_val(arg.is_record()))
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_redirect_frame_focus(args: Vec<Value>) -> EvalResult {
    expect_args_range("redirect-frame-focus", &args, 1, 2)?;
    if !args[0].is_nil() && !args[0].is_frame() {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("framep"), args[0]],
        ));
    }
    if let Some(focus_frame) = args.get(1)
        && !focus_frame.is_nil()
        && !focus_frame.is_frame()
    {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("frame-live-p"), *focus_frame],
        ));
    }
    Ok(Value::NIL)
}

#[doc(hidden)]
#[inline]
pub fn builtin_remove_pos_from_symbol(args: Vec<Value>) -> EvalResult {
    builtin_remove_pos_from_symbol_slice(&args)
}

#[doc(hidden)]
pub fn builtin_remove_pos_from_symbol_slice(args: &[Value]) -> EvalResult {
    expect_args("remove-pos-from-symbol", &args, 1)?;
    if args[0].is_symbol_with_pos() {
        Ok(args[0].as_symbol_with_pos_sym().unwrap())
    } else {
        Ok(args[0])
    }
}

#[doc(hidden)]
#[inline]
pub fn builtin_set_this_command_keys(
    eval: &mut crate::emacs_core::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_set_this_command_keys_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_set_this_command_keys_slice(
    eval: &mut crate::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("set--this-command-keys", &args, 1)?;
    // Same shape as `getenv-internal`: the setter takes `&mut Context`, so the
    // borrow would span it. One key sequence per command at most — copy the
    // bytes out (DIVERGENCES.md 163).
    let keys = eval.expect_lisp_string(args[0])?.clone();
    eval.set_this_command_keys_from_string(&keys)?;
    Ok(Value::NIL)
}

#[doc(hidden)]
#[inline]
pub fn builtin_set_charset_plist(args: Vec<Value>, symbol_mode: SymbolMode) -> EvalResult {
    builtin_set_charset_plist_slice(&args, symbol_mode)
}

#[doc(hidden)]
pub fn builtin_set_charset_plist_slice(args: &[Value], symbol_mode: SymbolMode) -> EvalResult {
    expect_args("set-charset-plist", &args, 2)?;
    let name = match symbol_mode.unwrap(args[0]).kind() {
        ValueKind::Symbol(id) => id,
        _other => {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("charsetp"), args[0]],
            ));
        }
    };
    // Parse the plist argument into (key, value) pairs and store it.
    let mut plist_pairs = Vec::new();
    if let Some(items) = list_to_vec(&args[1]) {
        let mut i = 0;
        while i + 1 < items.len() {
            if let Some(key) = items[i].as_symbol_id(symbol_mode) {
                plist_pairs.push((key, items[i + 1]));
            }
            i += 2;
        }
    }
    super::charset::set_charset_plist_value(name, plist_pairs, args[1]);
    Ok(args[1])
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_set_frame_window_state_change(args: Vec<Value>) -> EvalResult {
    expect_args_range("set-frame-window-state-change", &args, 0, 2)?;
    if let Some(frame) = args.first()
        && !frame.is_nil()
        && !frame.is_frame()
    {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("frame-live-p"), *frame],
        ));
    }
    Ok(Value::NIL)
}

fn is_known_fringe_bitmap(name: &str) -> bool {
    matches!(
        name,
        "empty-line"
            | "horizontal-bar"
            | "vertical-bar"
            | "hollow-square"
            | "filled-square"
            | "hollow-rectangle"
            | "filled-rectangle"
            | "right-bracket"
            | "left-bracket"
            | "bottom-right-angle"
            | "bottom-left-angle"
            | "top-right-angle"
            | "top-left-angle"
            | "right-triangle"
            | "left-triangle"
            | "large-circle"
            | "right-curly-arrow"
            | "left-curly-arrow"
            | "down-arrow"
            | "up-arrow"
            | "right-arrow"
            | "left-arrow"
            | "exclamation-mark"
            | "question-mark"
    )
}

#[doc(hidden)]
#[inline]
pub fn builtin_set_fringe_bitmap_face(
    ctx: &mut crate::emacs_core::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_set_fringe_bitmap_face_slice(ctx, &args)
}

#[doc(hidden)]
pub fn builtin_set_fringe_bitmap_face_slice(
    ctx: &mut crate::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let symbol_mode = ctx.symbol_mode();
    expect_args_range("set-fringe-bitmap-face", &args, 1, 2)?;
    let bitmap = args[0].as_symbol_name(symbol_mode);
    let has_fringe_property = symbol_property_get(ctx, args[0], Value::symbol("fringe"))?
        .1
        .is_some_and(|v| !v.is_nil());
    if !bitmap.is_some_and(is_known_fringe_bitmap) && !has_fringe_property {
        return Err(signal(
            "error",
            vec![Value::string("Undefined fringe bitmap")],
        ));
    }
    // Store the face override (by name, GC-safe) on the user-bitmap registry so
    // the display pipeline applies it over the spec's FACE. GNU records the FACE
    // symbol in `fringe_faces[n]`; we keep just the resolvable name.
    let symbols_with_pos_enabled = ctx.symbols_with_pos_enabled;
    if let Some(sym) = symbol_id_checked(&args[0], symbols_with_pos_enabled) {
        let face_name = args
            .get(1)
            .filter(|face| !face.is_nil())
            .and_then(|face| face.as_symbol_name(symbol_mode))
            .map(|name| name.to_string());
        ctx.fringe_bitmaps.set_face(sym, face_name);
    }
    Ok(Value::NIL)
}

#[doc(hidden)]
#[inline]
pub fn builtin_set_minibuffer_window(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_set_minibuffer_window_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_set_minibuffer_window_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("set-minibuffer-window", &args, 1)?;
    match args[0].kind() {
        ValueKind::Veclike(VecLikeType::Window)
            if eval.frames.is_minibuffer_window_id(
                neovm_edit::emacs_core::display_metrics::WindowId(args[0].as_window_id().unwrap()),
            ) =>
        {
            // GNU ends `Fset_minibuffer_window' with `return window;'
            // (`src/minibuf.c'), not nil.
            //
            // NOTE: GNU's preceding `minibuf_window = window' is still NOT
            // performed -- there is no global minibuffer-window slot here,
            // only a per-frame one.  The guard above admits only a window that
            // already IS some frame's minibuffer window, so the omission is
            // unobservable in practice, but it is a real gap.
            Ok(args[0])
        }
        ValueKind::Veclike(VecLikeType::Window) => Err(signal(
            "error",
            vec![Value::string("Window is not a minibuffer window")],
        )),
        _ => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("windowp"), args[0]],
        )),
    }
}

#[doc(hidden)]
#[inline]
pub fn builtin_string_distance(args: Vec<Value>) -> EvalResult {
    builtin_string_distance_slice(&args)
}

#[doc(hidden)]
pub fn builtin_string_distance_slice(args: &[Value]) -> EvalResult {
    expect_args_range("string-distance", &args, 2, 3)?;
    let s1 = args[0].as_lisp_string().ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), args[0]],
        )
    })?;
    let s2 = args[1].as_lisp_string().ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), args[1]],
        )
    })?;
    let bytecomp = args.get(2).is_some_and(|v| v.is_truthy());
    let use_byte_compare = bytecomp || (!s1.is_multibyte() && !s2.is_multibyte());

    if use_byte_compare {
        // Byte-level Levenshtein distance
        let b1 = s1.as_bytes();
        let b2 = s2.as_bytes();
        let dist = levenshtein_distance_bytes(b1, b2);
        Ok(Value::fixnum(dist as i64))
    } else {
        // Character-level Levenshtein distance
        let c1 = super::lisp_string_char_codes(s1);
        let c2 = super::lisp_string_char_codes(s2);
        let dist = levenshtein_distance_codes(&c1, &c2);
        Ok(Value::fixnum(dist as i64))
    }
}

fn levenshtein_distance_codes(a: &[u32], b: &[u32]) -> usize {
    let m = a.len();
    let n = b.len();
    let mut prev = vec![0usize; n + 1];
    let mut curr = vec![0usize; n + 1];
    for (j, value) in prev.iter_mut().enumerate() {
        *value = j;
    }
    for i in 1..=m {
        curr[0] = i;
        for j in 1..=n {
            let cost = if a[i - 1] == b[j - 1] { 0 } else { 1 };
            curr[j] = (prev[j] + 1).min(curr[j - 1] + 1).min(prev[j - 1] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[n]
}

fn levenshtein_distance_bytes(a: &[u8], b: &[u8]) -> usize {
    let m = a.len();
    let n = b.len();
    let mut prev = vec![0usize; n + 1];
    let mut curr = vec![0usize; n + 1];
    for (j, value) in prev.iter_mut().enumerate() {
        *value = j;
    }
    for i in 1..=m {
        curr[0] = i;
        for j in 1..=n {
            let cost = if a[i - 1] == b[j - 1] { 0 } else { 1 };
            curr[j] = (prev[j] + 1).min(curr[j - 1] + 1).min(prev[j - 1] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[n]
}

#[doc(hidden)]
#[inline]
pub fn builtin_subr_native_lambda_list(args: Vec<Value>) -> EvalResult {
    builtin_subr_native_lambda_list_slice(&args)
}

#[doc(hidden)]
pub fn builtin_subr_native_lambda_list_slice(args: &[Value]) -> EvalResult {
    expect_args("subr-native-lambda-list", &args, 1)?;
    Ok(Value::NIL)
}

#[doc(hidden)]
#[inline]
pub fn builtin_subr_type(args: Vec<Value>) -> EvalResult {
    builtin_subr_type_slice(&args)
}

#[doc(hidden)]
pub fn builtin_subr_type_slice(args: &[Value]) -> EvalResult {
    expect_args("subr-type", &args, 1)?;
    Ok(Value::NIL)
}

#[doc(hidden)]
#[inline]
pub fn builtin_tool_bar_get_system_style(args: Vec<Value>) -> EvalResult {
    builtin_tool_bar_get_system_style_slice(&args)
}

#[doc(hidden)]
pub fn builtin_tool_bar_get_system_style_slice(args: &[Value]) -> EvalResult {
    expect_args("tool-bar-get-system-style", &args, 0)?;
    Ok(Value::NIL)
}

#[doc(hidden)]
#[inline]
pub fn builtin_transpose_regions(
    eval: &mut crate::emacs_core::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_transpose_regions_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_transpose_regions_slice(
    eval: &mut crate::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args_range("transpose-regions", &args, 4, 5)?;
    let current_id = eval
        .edit
        .buffers
        .current_buffer_id()
        .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
    let (mut first, mut second) = {
        let buf = eval
            .edit
            .buffers
            .get(current_id)
            .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
        let point_min = buf.point_min_lisp_char_pos().as_i64();
        let point_max = buf.point_max_lisp_char_pos().as_i64();
        let raw_start1 = expect_integer_or_marker_in_buffers(&eval.edit.buffers, &args[0])?;
        let raw_end1 = expect_integer_or_marker_in_buffers(&eval.edit.buffers, &args[1])?;
        let raw_start2 = expect_integer_or_marker_in_buffers(&eval.edit.buffers, &args[2])?;
        let raw_end2 = expect_integer_or_marker_in_buffers(&eval.edit.buffers, &args[3])?;
        for (start, end, start_arg, end_arg) in [
            (raw_start1, raw_end1, args[0], args[1]),
            (raw_start2, raw_end2, args[2], args[3]),
        ] {
            if start < point_min || start > point_max || end < point_min || end > point_max {
                return Err(signal(
                    LispCondition::ArgsOutOfRange,
                    vec![Value::make_buffer(buf.id()), start_arg, end_arg],
                ));
            }
        }
        (
            CharRange::new(
                LispCharPos1::new(raw_start1.min(raw_end1)).to_char_pos(),
                LispCharPos1::new(raw_start1.max(raw_end1)).to_char_pos(),
            ),
            CharRange::new(
                LispCharPos1::new(raw_start2.min(raw_end2)).to_char_pos(),
                LispCharPos1::new(raw_start2.max(raw_end2)).to_char_pos(),
            ),
        )
    };

    if second.start().get() < first.end().get() {
        std::mem::swap(&mut first, &mut second);
    }
    if second.start().get() < first.end().get() {
        return Err(signal(
            "error",
            vec![Value::string("Transposed regions overlap")],
        ));
    }
    if (first.is_empty() || second.is_empty()) && first.end().get() == second.start().get() {
        return Ok(Value::NIL);
    }

    let transposition = {
        let buf = eval
            .edit
            .buffers
            .get(current_id)
            .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
        buf.text_transposition_for_char_ranges(first, second)
    };
    let changed_byte_span = transposition.byte_span();
    let changed_start_byte = changed_byte_span.start().get();
    let changed_end_byte = changed_byte_span.end().get();

    let read_only = eval.edit.buffers.get(current_id).is_some_and(|buf| {
        neovm_edit::emacs_core::editfns::buffer_read_only_active_in_state(
            eval.variables(),
            &[],
            buf,
        )
    });
    if read_only {
        return Err(signal(
            LispCondition::BufferReadOnly,
            vec![Value::make_buffer(current_id)],
        ));
    }
    neovm_edit::emacs_core::textprop::verify_text_read_only_in_state(
        eval.variables(),
        &eval.edit.buffers,
        current_id,
        changed_start_byte,
        changed_end_byte,
    )?;

    let change = neovm_edit::emacs_core::editfns::text_change_for_unchanged_extent_in_manager(
        &eval.edit.buffers,
        current_id,
        changed_byte_span,
    )?;
    let measured_at = neovm_edit::buffer::TextMeasurement::of(&eval.edit.buffers, current_id);
    let permit = neovm_edit::emacs_core::editfns::signal_before_text_change(eval, change)?;
    // The permit names the buffer current after before-change. GNU
    // `Ftranspose_regions` then transposes `current_buffer`. The positions
    // were computed before the hook (editfns.c) and are re-measured here
    // when that buffer's text changed.
    let target = permit.buffer_id();
    let (transposition, change) =
        if neovm_edit::buffer::TextMeasurement::of(&eval.edit.buffers, target) == measured_at {
            (transposition, change)
        } else {
            let Some(buf) = eval.edit.buffers.get(target) else {
                return Ok(Value::NIL);
            };
            if first.start() < buf.point_min_char_pos() || second.end() > buf.point_max_char_pos() {
                return Err(signal(
                    LispCondition::ArgsOutOfRange,
                    vec![
                        Value::fixnum(first.start().to_lisp().as_i64()),
                        Value::fixnum(second.end().to_lisp().as_i64()),
                    ],
                ));
            }
            let transposition = buf.text_transposition_for_char_ranges(first, second);
            let change = neovm_edit::buffer::TextChange::unchanged_extent(
                buf.edit_range_for_char_range(transposition.char_span()),
            );
            (transposition, change)
        };
    let leave_markers = args.get(4).is_some_and(|value| !value.is_nil());
    let _ =
        eval.edit
            .buffers
            .transpose_buffer_regions(&permit, transposition, leave_markers.into());
    neovm_edit::emacs_core::editfns::signal_after_text_change(eval, change)?;
    Ok(Value::NIL)
}

#[doc(hidden)]
#[inline]
pub fn builtin_tty_output_buffer_size(args: Vec<Value>) -> EvalResult {
    builtin_tty_output_buffer_size_slice(&args)
}

#[doc(hidden)]
pub fn builtin_tty_output_buffer_size_slice(args: &[Value]) -> EvalResult {
    expect_args_range("tty--output-buffer-size", &args, 0, 1)?;
    Ok(Value::fixnum(0))
}

#[doc(hidden)]
#[inline]
pub fn builtin_tty_set_output_buffer_size(args: Vec<Value>) -> EvalResult {
    builtin_tty_set_output_buffer_size_slice(&args)
}

#[doc(hidden)]
pub fn builtin_tty_set_output_buffer_size_slice(args: &[Value]) -> EvalResult {
    expect_args_range("tty--set-output-buffer-size", &args, 1, 2)?;
    Ok(Value::NIL)
}

#[doc(hidden)]
#[inline]
pub fn builtin_tty_suppress_bold_inverse_default_colors(args: Vec<Value>) -> EvalResult {
    builtin_tty_suppress_bold_inverse_default_colors_slice(&args)
}

#[doc(hidden)]
pub fn builtin_tty_suppress_bold_inverse_default_colors_slice(args: &[Value]) -> EvalResult {
    expect_args("tty-suppress-bold-inverse-default-colors", &args, 1)?;
    Ok(Value::NIL)
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
#[inline]
pub(crate) fn builtin_unicode_property_table_internal(args: Vec<Value>) -> EvalResult {
    builtin_unicode_property_table_internal_slice(&args)
}

pub(crate) fn builtin_unicode_property_table_internal_slice(args: &[Value]) -> EvalResult {
    expect_args("unicode-property-table-internal", &args, 1)?;
    Ok(Value::NIL)
}

#[doc(hidden)]
#[inline]
pub fn builtin_unix_sync(args: Vec<Value>) -> EvalResult {
    builtin_unix_sync_slice(&args)
}

#[doc(hidden)]
pub fn builtin_unix_sync_slice(args: &[Value]) -> EvalResult {
    expect_args("unix-sync", &args, 0)?;
    Ok(Value::NIL)
}

#[doc(hidden)]
#[inline]
pub fn builtin_value_lt(
    eval: &mut crate::emacs_core::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_value_lt_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_value_lt_slice(
    eval: &mut crate::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("value<", &args, 2)?;
    match compare_value_lt(eval, &args[0], &args[1])? {
        std::cmp::Ordering::Less => Ok(Value::T),
        _ => Ok(Value::NIL),
    }
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn compare_value_lt(
    eval: &crate::emacs_core::eval::Context,
    lhs: &Value,
    rhs: &Value,
) -> Result<std::cmp::Ordering, Flow> {
    compare_value_lt_inner(eval, lhs, rhs, 200)
}

fn compare_value_lt_inner(
    eval: &crate::emacs_core::eval::Context,
    lhs: &Value,
    rhs: &Value,
    maxdepth: i32,
) -> Result<std::cmp::Ordering, Flow> {
    use std::cmp::Ordering;

    if maxdepth < 0 {
        return Err(signal(
            "error",
            vec![Value::string("Maximum depth exceeded in comparison")],
        ));
    }

    if lhs.bits() == rhs.bits() {
        return Ok(Ordering::Equal);
    }

    if let Some(ordering) = compare_number_values_for_value_lt(lhs, rhs) {
        return Ok(ordering);
    }

    if lhs.is_nil() && rhs.is_cons() {
        return Ok(Ordering::Less);
    }

    if lhs.is_cons() && rhs.is_nil() {
        return Ok(Ordering::Greater);
    }

    // GNU `value_cmp` (src/fns.c): two symbols with position compare by name whether
    // `symbols-with-pos-enabled` is set or not. Against anything else, a symbol with
    // position counts as its bare symbol only while it is set (`SYMBOLP` and the
    // `Lisp_Vectorlike` fallback); otherwise the types mismatch.
    let symbols_with_pos_enabled = eval.symbols_with_pos_enabled;
    match (lhs.as_symbol_with_pos_sym(), rhs.as_symbol_with_pos_sym()) {
        (Some(left), Some(right)) => {
            return compare_value_lt_inner(eval, &left, &right, maxdepth);
        }
        (Some(left), None) if symbols_with_pos_enabled && !rhs.is_veclike() => {
            return compare_value_lt_inner(eval, &left, rhs, maxdepth);
        }
        (None, Some(right))
            if symbols_with_pos_enabled && symbol_name_for_value_lt(lhs).is_some() =>
        {
            return compare_value_lt_inner(eval, lhs, &right, maxdepth);
        }
        _ => {}
    }

    if let (Some(left), Some(right)) =
        (symbol_name_for_value_lt(lhs), symbol_name_for_value_lt(rhs))
    {
        return Ok(compare_lisp_strings(left.as_ref(), right.as_ref()));
    }

    match (lhs.kind(), rhs.kind()) {
        (ValueKind::String, ValueKind::String) => Ok(compare_lisp_strings(
            lhs.as_lisp_string().expect("string"),
            rhs.as_lisp_string().expect("string"),
        )),
        (ValueKind::Cons, ValueKind::Cons) => {
            let left_car = lhs.cons_car();
            let left_cdr = lhs.cons_cdr();
            let right_car = rhs.cons_car();
            let right_cdr = rhs.cons_cdr();

            let car_cmp = compare_value_lt_inner(eval, &left_car, &right_car, maxdepth - 1)?;
            if car_cmp != Ordering::Equal {
                return Ok(car_cmp);
            }

            match (left_cdr.kind(), right_cdr.kind()) {
                (ValueKind::Nil, ValueKind::Cons) => Ok(Ordering::Less),
                (ValueKind::Cons, ValueKind::Nil) => Ok(Ordering::Greater),
                _ => compare_value_lt_inner(eval, &left_cdr, &right_cdr, maxdepth - 1),
            }
        }
        (ValueKind::Veclike(left_ty), ValueKind::Veclike(right_ty)) => {
            if left_ty != right_ty {
                return Err(signal_value_lt_type_mismatch(lhs, rhs));
            }

            match left_ty {
                VecLikeType::Vector => compare_value_sequences(eval, lhs, rhs, maxdepth - 1),
                VecLikeType::Record => compare_value_sequences(eval, lhs, rhs, maxdepth - 1),
                VecLikeType::BoolVector => compare_bool_vectors_for_value_lt(lhs, rhs),
                VecLikeType::Marker => compare_markers_for_value_lt(eval, lhs, rhs),
                VecLikeType::Buffer => Ok(compare_buffers_for_value_lt(eval, lhs, rhs)),
                // GNU orders processes by `process-name`.
                VecLikeType::Process => match (
                    process_name_for_value_lt(eval, lhs),
                    process_name_for_value_lt(eval, rhs),
                ) {
                    (Some(left), Some(right)) => {
                        compare_value_lt_inner(eval, &left, &right, maxdepth)
                    }
                    _ => Ok(Ordering::Equal),
                },
                VecLikeType::Bignum => unreachable!("bignums are handled in compare_number_values"),
                _ => Ok(Ordering::Equal),
            }
        }
        (ValueKind::Unbound, ValueKind::Unbound) | (ValueKind::Unknown, ValueKind::Unknown) => {
            Ok(Ordering::Equal)
        }
        _ => Err(signal_value_lt_type_mismatch(lhs, rhs)),
    }
}

fn signal_value_lt_type_mismatch(lhs: &Value, rhs: &Value) -> Flow {
    signal(LispCondition::TypeMismatch, vec![*lhs, *rhs])
}

fn compare_value_sequences(
    eval: &crate::emacs_core::eval::Context,
    lhs: &Value,
    rhs: &Value,
    maxdepth: i32,
) -> Result<std::cmp::Ordering, Flow> {
    use std::cmp::Ordering;

    let left_values = if lhs.is_vector() {
        lhs.as_vector_data().expect("vector")
    } else {
        lhs.as_record_data().expect("record")
    };
    let right_values = if rhs.is_vector() {
        rhs.as_vector_data().expect("vector")
    } else {
        rhs.as_record_data().expect("record")
    };

    for (left, right) in left_values.iter().zip(right_values.iter()) {
        let cmp = compare_value_lt_inner(eval, &left, &right, maxdepth)?;
        if cmp != Ordering::Equal {
            return Ok(cmp);
        }
    }

    Ok(left_values.len().cmp(&right_values.len()))
}

/// GNU `value_cmp` on two bool-vectors (fns.c): the first differing bit
/// decides (a set bit is greater), then the length.
fn compare_bool_vectors_for_value_lt(lhs: &Value, rhs: &Value) -> Result<std::cmp::Ordering, Flow> {
    use neovm_value::boolvec::BoolVectorView;
    let left = BoolVectorView::of(lhs).ok_or_else(|| signal_value_lt_type_mismatch(lhs, rhs))?;
    let right = BoolVectorView::of(rhs).ok_or_else(|| signal_value_lt_type_mismatch(lhs, rhs))?;
    let min_len = left.len().min(right.len());
    for idx in 0..min_len {
        let (left_bit, right_bit) = (left.get(idx), right.get(idx));
        if left_bit != right_bit {
            return Ok(left_bit.cmp(&right_bit));
        }
    }
    Ok(left.len().cmp(&right.len()))
}

fn compare_markers_for_value_lt(
    eval: &crate::emacs_core::eval::Context,
    lhs: &Value,
    rhs: &Value,
) -> Result<std::cmp::Ordering, Flow> {
    use std::cmp::Ordering;

    let left_buffer = marker_live_buffer_for_value_lt(eval, lhs);
    let right_buffer = marker_live_buffer_for_value_lt(eval, rhs);
    match (left_buffer, right_buffer) {
        (None, Some(_)) => return Ok(Ordering::Less),
        (Some(_), None) => return Ok(Ordering::Greater),
        (Some(left), Some(right)) => {
            let buffer_cmp = compare_buffer_ids_for_value_lt(eval, left, right);
            if buffer_cmp != Ordering::Equal {
                return Ok(buffer_cmp);
            }
        }
        (None, None) => return Ok(Ordering::Equal),
    }

    let left_pos = neovm_edit::emacs_core::marker::marker_position_as_int_with_buffers(
        &eval.edit.buffers,
        lhs,
    )?;
    let right_pos = neovm_edit::emacs_core::marker::marker_position_as_int_with_buffers(
        &eval.edit.buffers,
        rhs,
    )?;
    Ok(left_pos.cmp(&right_pos))
}

fn marker_live_buffer_for_value_lt(
    eval: &crate::emacs_core::eval::Context,
    value: &Value,
) -> Option<neovm_edit::buffer::BufferId> {
    let buffer_id = value.as_marker_data()?.buffer_id()?;
    eval.edit.buffers.get(buffer_id)?;
    Some(buffer_id)
}

fn process_name_for_value_lt(
    eval: &crate::emacs_core::eval::Context,
    value: &Value,
) -> Option<Value> {
    let id = value.as_process_id()?;
    eval.processes().get_any(id).map(|process| process.name)
}

fn compare_buffers_for_value_lt(
    eval: &crate::emacs_core::eval::Context,
    lhs: &Value,
    rhs: &Value,
) -> std::cmp::Ordering {
    use std::cmp::Ordering;

    match (lhs.as_buffer_id(), rhs.as_buffer_id()) {
        (Some(left), Some(right)) => compare_buffer_ids_for_value_lt(eval, left, right),
        (None, Some(_)) => Ordering::Less,
        (Some(_), None) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

fn compare_buffer_ids_for_value_lt(
    eval: &crate::emacs_core::eval::Context,
    lhs: neovm_edit::buffer::BufferId,
    rhs: neovm_edit::buffer::BufferId,
) -> std::cmp::Ordering {
    use std::cmp::Ordering;

    let left_name = eval
        .edit
        .buffers
        .get(lhs)
        .map(|buffer| buffer.name_value().as_utf8_str());
    let right_name = eval
        .edit
        .buffers
        .get(rhs)
        .map(|buffer| buffer.name_value().as_utf8_str());
    match (left_name, right_name) {
        (Some(left), Some(right)) => left.cmp(&right),
        (None, Some(_)) => Ordering::Less,
        (Some(_), None) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

fn compare_lisp_strings(
    lhs: &neovm_value::heap_types::LispString,
    rhs: &neovm_value::heap_types::LispString,
) -> std::cmp::Ordering {
    // GNU's `value_cmp' and `Fstring_lessp' both end in `string_cmp', so
    // `value<' reads the same order as `string-lessp' -- including its
    // byte-slice compare for the two one-byte-per-character cases, which
    // decoding a character at a time here gave up: `value<' on two 20,000
    // character strings took 28.7us against GNU's 0.3us.
    super::strings::string_ordering(lhs, rhs)
}

/// An integer decoded from a fixnum tag, hence strictly inside i64 range
/// even after rounding to binary64. Only `ValueLtNumber::of` constructs it.
/// This scalar has no Lisp state and can be shared between mutators.
#[derive(Clone, Copy, Debug)]
struct ValueLtFixnum(i64);

static_assertions::assert_impl_all!(ValueLtFixnum: Send, Sync);

/// Numeric operands decoded once for GNU's `value_cmp` (fns.c:3123-3132,
/// 3263-3275). Borrowing ties bignums to their input values; comparing these
/// operands never runs Lisp or reaches a GC safe point.
/// Heap projections remain confined to the mutator owning the input values.
#[derive(Clone, Copy, Debug)]
enum ValueLtNumber<'value> {
    Fixnum(ValueLtFixnum),
    Float(f64),
    Bignum(&'value Integer, std::marker::PhantomData<*const ()>),
}

impl<'value> ValueLtNumber<'value> {
    #[inline]
    #[doc(hidden)]
    pub fn of(value: &'value Value) -> Option<Self> {
        if let Some(integer) = value.as_fixnum() {
            Some(Self::Fixnum(ValueLtFixnum(integer)))
        } else if let Some(float) = value.as_float() {
            Some(Self::Float(float))
        } else {
            value
                .as_bignum()
                .map(|integer| Self::Bignum(integer, std::marker::PhantomData))
        }
    }

    #[inline]
    #[doc(hidden)]
    pub fn compare(self, other: Self) -> std::cmp::Ordering {
        use std::cmp::Ordering;
        match (self, other) {
            (Self::Fixnum(left), Self::Fixnum(right)) => left.0.cmp(&right.0),
            (Self::Fixnum(integer), Self::Float(float)) => {
                compare_fixnum_float_for_value_lt(integer, float)
            }
            (Self::Float(float), Self::Fixnum(integer)) => {
                compare_fixnum_float_for_value_lt(integer, float).reverse()
            }
            (Self::Float(left), Self::Float(right)) => compare_floats_for_value_lt(left, right),
            (Self::Bignum(left, _), Self::Bignum(right, _)) => left.cmp(right),
            // A fixnum fits in Integer's inline single-limb representation;
            // these total comparisons allocate and clone no bignum limbs.
            (Self::Bignum(left, _), Self::Fixnum(right)) => left.cmp(&Integer::from(right.0)),
            (Self::Fixnum(left), Self::Bignum(right, _)) => {
                right.cmp(&Integer::from(left.0)).reverse()
            }
            (Self::Bignum(integer, _), Self::Float(float)) => {
                integer.partial_cmp(&float).unwrap_or(Ordering::Equal)
            }
            (Self::Float(float), Self::Bignum(integer, _)) => integer
                .partial_cmp(&float)
                .unwrap_or(Ordering::Equal)
                .reverse(),
        }
    }
}

/// GNU fns.c:3265-3267 makes NaN incomparable with every numeric operand.
#[inline]
fn compare_floats_for_value_lt(left: f64, right: f64) -> std::cmp::Ordering {
    if left < right {
        std::cmp::Ordering::Less
    } else if left > right {
        std::cmp::Ordering::Greater
    } else {
        std::cmp::Ordering::Equal
    }
}

/// GNU fns.c:3089-3105 compares in the integer domain when conversion
/// rounds a fixnum to the same double.
#[inline]
fn compare_fixnum_float_for_value_lt(integer: ValueLtFixnum, float: f64) -> std::cmp::Ordering {
    let rounded = integer.0 as f64;
    if rounded == float {
        // Convert our own finite rounded fixnum, whose magnitude is at most
        // 2^61 and therefore fits i64. Equality makes this the float's exact
        // integral value, including either spelling of zero.
        let exact = rounded as i64;
        integer.0.cmp(&exact)
    } else {
        compare_floats_for_value_lt(rounded, float)
    }
}

#[inline]
fn compare_number_values_for_value_lt(lhs: &Value, rhs: &Value) -> Option<std::cmp::Ordering> {
    Some(ValueLtNumber::of(lhs)?.compare(ValueLtNumber::of(rhs)?))
}

fn symbol_name_for_value_lt(
    value: &Value,
) -> Option<std::borrow::Cow<'static, neovm_value::heap_types::LispString>> {
    match value.kind() {
        ValueKind::Nil => Some(std::borrow::Cow::Borrowed(
            neovm_value::intern::resolve_sym_lisp_string(NIL_SYM_ID),
        )),
        ValueKind::T => Some(std::borrow::Cow::Borrowed(
            neovm_value::intern::resolve_sym_lisp_string(T_SYM_ID),
        )),
        ValueKind::Symbol(id) => Some(std::borrow::Cow::Borrowed(
            neovm_value::intern::resolve_sym_lisp_string(id),
        )),
        _ => None,
    }
}

/// `variable-binding-locus` of a thread-projected variable, on the variable
/// it projects: an owner's `let` binding of the default is not a buffer
/// binding, and a buffer-local one implies the local.
#[cold]
#[inline(never)]
fn projected_variable_binding_locus(
    ctx: &mut crate::emacs_core::eval::Context,
    resolved: SymId,
    args: &[Value],
) -> EvalResult {
    ctx.with_revealed_projection(resolved, |ctx| {
        builtin_variable_binding_locus_slice(ctx, args)
    })
}

#[doc(hidden)]
#[inline]
pub fn builtin_variable_binding_locus(
    ctx: &mut crate::emacs_core::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_variable_binding_locus_slice(ctx, &args)
}

#[doc(hidden)]
pub fn builtin_variable_binding_locus_slice(
    ctx: &mut crate::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("variable-binding-locus", &args, 1)?;
    let symbol = SymId::from_value(ctx, args[0])?;
    let resolved = resolve_variable_alias_id_in_obarray(&ctx.obarray, symbol)?;

    use neovm_value::symbol::ValueCell;
    if let Some(sym) = ctx.obarray.get_by_id(resolved) {
        match sym.value_cell() {
            ValueCell::Localized(_) => {
                if let Some(buf) = ctx.edit.buffers.current_buffer() {
                    let target_buf = Value::make_buffer(buf.id());
                    if buf.has_buffer_local_by_sym_id(resolved) {
                        return Ok(target_buf);
                    }
                }
                if let Some(blv) = ctx.obarray.blv(resolved)
                    && blv.found.get()
                    && !blv.where_buf().is_nil()
                {
                    return Ok(blv.where_buf());
                }
            }
            ValueCell::Forwarded(fwd) => {
                // GNU answers the TERMINAL, not a buffer, for a keyboard
                // variable: `Fmake_local_variable`'s SYMBOL_FORWARDED arm
                // returns `Fframe_terminal (selected_frame)`
                // (`src/data.c:2519-2521`).  It is never nil and never a
                // buffer, so it is checked before the per-buffer question.
                {
                    use neovm_value::forward::LispFwdType;
                    if matches!(fwd.ty(), LispFwdType::KboardObj) {
                        return crate::emacs_core::eval::lifecycle::frame_terminal_value(
                            ctx,
                            vec![],
                        );
                    }
                }
                if let Some(buf) = ctx.edit.buffers.current_buffer() {
                    let is_local = {
                        if let Some(buf_fwd) = fwd.as_buffer_obj_fwd() {
                            let Some(slot) = buf_fwd.buffer_slot() else {
                                // Only a thread projection's header has no
                                // slot: ask the variable it projects.
                                return projected_variable_binding_locus(ctx, resolved, args);
                            };
                            let flags_idx = buf_fwd.local_flags_idx;
                            flags_idx == -1 || buf.slot_local_flag(slot)
                        } else {
                            false
                        }
                    };
                    if is_local {
                        return Ok(Value::make_buffer(buf.id()));
                    }
                }
            }
            ValueCell::Plain(_) | ValueCell::Alias(_) => {}
        }
    }

    if is_canonical_symbol_id(resolved)
        && let Some(buf) = ctx.edit.buffers.current_buffer()
        && buf.has_buffer_local_by_sym_id(resolved)
    {
        return Ok(Value::make_buffer(buf.id()));
    }
    Ok(Value::NIL)
}

#[doc(hidden)]
#[inline]
pub fn builtin_x_begin_drag(args: Vec<Value>) -> EvalResult {
    builtin_x_begin_drag_slice(&args)
}

#[doc(hidden)]
pub fn builtin_x_begin_drag_slice(args: &[Value]) -> EvalResult {
    expect_args_range("x-begin-drag", &args, 1, 6)?;
    Ok(Value::NIL)
}

#[doc(hidden)]
#[inline]
pub fn builtin_x_double_buffered_p(args: Vec<Value>) -> EvalResult {
    builtin_x_double_buffered_p_slice(&args)
}

#[doc(hidden)]
pub fn builtin_x_double_buffered_p_slice(args: &[Value]) -> EvalResult {
    expect_args_range("x-double-buffered-p", &args, 0, 1)?;
    Ok(Value::NIL)
}

#[doc(hidden)]
#[inline]
pub fn builtin_x_menu_bar_open_internal(args: Vec<Value>) -> EvalResult {
    builtin_x_menu_bar_open_internal_slice(&args)
}

#[doc(hidden)]
pub fn builtin_x_menu_bar_open_internal_slice(args: &[Value]) -> EvalResult {
    expect_args_range("x-menu-bar-open-internal", &args, 0, 1)?;
    Ok(Value::NIL)
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_innermost_minibuffer_p(args: Vec<Value>) -> EvalResult {
    expect_args_range("innermost-minibuffer-p", &args, 0, 1)?;
    Ok(Value::NIL)
}

fn stored_interactive_spec_value(spec: Value) -> Value {
    if let Some(items) = spec.as_vector_data()
        && let Some(first) = items.first()
    {
        return first;
    }
    spec
}

fn interactive_form_from_stored_closure_spec(spec: Value) -> Value {
    let spec = stored_interactive_spec_value(spec);
    Value::list(vec![Value::symbol("interactive"), spec])
}

fn interactive_form_from_quoted_interactive_form(
    form: &Value,
    symbol_mode: SymbolMode,
) -> Result<Option<Value>, Flow> {
    if !form.is_cons() {
        return Ok(None);
    };
    let pair_car = form.cons_car();
    let pair_cdr = form.cons_cdr();
    if pair_car.as_symbol_name(symbol_mode) != Some("interactive") {
        return Ok(None);
    }

    match pair_cdr.kind() {
        ValueKind::Nil => Ok(Some(Value::list(vec![
            Value::symbol("interactive"),
            Value::NIL,
        ]))),
        ValueKind::Cons => {
            let arg_pair_car = pair_cdr.cons_car();
            let _arg_pair_cdr = pair_cdr.cons_cdr();
            Ok(Some(Value::list(vec![
                Value::symbol("interactive"),
                arg_pair_car,
            ])))
        }
        _tail => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("listp"), pair_cdr],
        )),
    }
}

fn interactive_form_from_quoted_lambda(
    value: &Value,
    symbol_mode: SymbolMode,
) -> Result<Option<Value>, Flow> {
    if !value.is_cons() {
        return Ok(None);
    };
    let lambda_pair_car = value.cons_car();
    let lambda_pair_cdr = value.cons_cdr();
    if lambda_pair_car.as_symbol_name(symbol_mode) != Some("lambda") {
        return Ok(None);
    }
    if !lambda_pair_cdr.is_cons() {
        return Ok(None);
    };
    let _params = lambda_pair_cdr.cons_car();
    let body = lambda_pair_cdr.cons_cdr();
    let mut cursor = body;
    let mut can_skip_doc = true;

    loop {
        match cursor.kind() {
            ValueKind::Nil => return Ok(None),
            ValueKind::Cons => {
                let pair_car = cursor.cons_car();
                let pair_cdr = cursor.cons_cdr();
                if can_skip_doc && pair_car.is_string() {
                    can_skip_doc = false;
                    cursor = pair_cdr;
                    continue;
                }
                can_skip_doc = false;
                if let Some(interactive) =
                    interactive_form_from_quoted_interactive_form(&pair_car, symbol_mode)?
                {
                    return Ok(Some(interactive));
                }
                cursor = pair_cdr;
            }
            _ => {
                return Err(signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("listp"), body],
                ));
            }
        }
    }
}

fn interactive_form_from_bytecode_value(function: Value) -> Option<Value> {
    // GNU reads CLOSURE_INTERACTIVE from the closure's slot array.  When the
    // reader stored slots back, that array is the installed GNU slot vector;
    // read it through the same source `aref` uses.
    static INTERACTIVE_FORM_SYMBOL: WellKnown = WellKnown::Interactive;
    if let Some(neovm_value::tagged::header::ClosureSlotSource::Materialized(slots)) =
        function.bytecode_slot_source()
        && let Some(items) = slots.as_vector_data()
    {
        if items.len() <= 5 {
            return None;
        }
        let spec_val = stored_interactive_spec_value(items.at(5));
        return Some(Value::list(vec![
            Value::symbol(&INTERACTIVE_FORM_SYMBOL),
            spec_val,
        ]));
    }
    let probe = function.bytecode_interactive_probe()?;
    if probe.slot_count() <= 5 {
        return None;
    }
    // GNU's `Qinteractive`; this form is reconstructed per command lookup.
    let spec_val = stored_interactive_spec_value(probe.interactive().unwrap_or(Value::NIL));
    Some(Value::list(vec![
        Value::symbol(&INTERACTIVE_FORM_SYMBOL),
        spec_val,
    ]))
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) enum InteractiveFormPlan {
    Return(Value),
    Autoload { fundef: Value, funname: Value },
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn plan_interactive_form_in_state(
    obarray: &Obarray,
    cmd: Value,
    symbol_mode: SymbolMode,
) -> Result<InteractiveFormPlan, Flow> {
    let mut function = cmd;

    if let Some(mut current) = cmd.as_symbol_id(symbol_mode) {
        let Some((_, indirect_function)) =
            resolve_indirect_symbol_by_id_in_obarray(obarray, current)
        else {
            return Ok(InteractiveFormPlan::Return(Value::NIL));
        };
        if indirect_function.is_nil() {
            return Ok(InteractiveFormPlan::Return(Value::NIL));
        }

        loop {
            if let Some(property) = obarray
                .get_property_id(
                    current,
                    crate::emacs_core::eval::interactive_registry::InteractiveFormSymbol::id(),
                )
                .filter(|value| !value.is_nil())
            {
                return Ok(InteractiveFormPlan::Return(property));
            }
            let Some(next_function) = symbol_function_cell_in_obarray(obarray, current) else {
                return Ok(InteractiveFormPlan::Return(Value::NIL));
            };
            function = next_function;
            let Some(next_symbol) = function.as_symbol_id(symbol_mode) else {
                break;
            };
            current = next_symbol;
        }
    }

    match function.kind() {
        ValueKind::Subr(id) => Ok(InteractiveFormPlan::Return(
            crate::emacs_core::eval::interactive_registry::registered_builtin_interactive_form(id)
                .unwrap_or(Value::NIL),
        )),
        ValueKind::Veclike(VecLikeType::Subr) => {
            let id = function.as_subr_id().unwrap();
            Ok(InteractiveFormPlan::Return(
                crate::emacs_core::eval::interactive_registry::registered_builtin_interactive_form(
                    id,
                )
                .unwrap_or(Value::NIL),
            ))
        }
        ValueKind::Veclike(VecLikeType::Lambda) | ValueKind::Veclike(VecLikeType::Macro) => {
            // GNU data.c:Finteractive_form uses the observable closure slot;
            // it does not reconstruct one by scanning a short closure's body.
            Ok(InteractiveFormPlan::Return(
                function
                    .closure_interactive()
                    .map(interactive_form_from_stored_closure_spec)
                    .unwrap_or(Value::NIL),
            ))
        }
        ValueKind::Veclike(VecLikeType::ByteCode) => Ok(InteractiveFormPlan::Return(
            interactive_form_from_bytecode_value(function).unwrap_or(Value::NIL),
        )),
        ValueKind::Cons if super::autoload::is_autoload_value(&function, symbol_mode) => {
            Ok(InteractiveFormPlan::Autoload {
                fundef: function,
                funname: if cmd.as_symbol_id(symbol_mode).is_some() {
                    cmd
                } else {
                    Value::NIL
                },
            })
        }
        ValueKind::Cons => Ok(InteractiveFormPlan::Return(
            interactive_form_from_quoted_lambda(&function, symbol_mode)?.unwrap_or(Value::NIL),
        )),
        _ => Ok(InteractiveFormPlan::Return(Value::NIL)),
    }
}

/// `(interactive-form CMD)` — matching GNU Emacs data.c:1127-1209 exactly.
///
/// Returns (interactive SPEC) or nil.
/// Handles: symbols (with `interactive-form` property), subrs, closures
/// (including oclosures via genfun dispatch), bytecode, autoloads, and
/// quoted lambda forms.
#[doc(hidden)]
#[inline]
pub fn builtin_interactive_form(eval: &mut super::eval::Context, args: Vec<Value>) -> EvalResult {
    builtin_interactive_form_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_interactive_form_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    let symbol_mode = eval.symbol_mode();
    expect_args("interactive-form", &args, 1)?;
    let cmd = args[0];

    // GNU (data.c:1133): Check indirect-function first for nil.
    if let Some(cmd_id) = cmd.as_symbol_id(symbol_mode) {
        match resolve_indirect_symbol_by_id(eval, cmd_id) {
            Some((_, indirect)) if !indirect.is_nil() => {}
            _ => return Ok(Value::NIL),
        }
    }

    // GNU (data.c:1141-1149): Walk the original symbol chain, by symbol
    // identity, checking `interactive-form` on each symbol in the chain.
    let mut fun = cmd;
    let mut genfun = false;
    while let Some(symbol) = fun.as_symbol_id(symbol_mode) {
        if let Some(prop) = eval
            .obarray
            .get_property_id(
                symbol,
                crate::emacs_core::eval::interactive_registry::InteractiveFormSymbol::id(),
            )
            .filter(|value| !value.is_nil())
        {
            return Ok(prop);
        }
        match symbol_function_cell_in_obarray(&eval.obarray, symbol) {
            Some(next) => {
                // An autoload's boolean INTERACTIVE flag is only a cheap
                // `commandp` hint.  GNU `interactive-form` always loads it to
                // obtain the real spec, so do not let registry metadata turn
                // that hint into a no-argument spec.
                if !super::autoload::is_autoload_value(&next, eval.symbol_mode())
                    && let Some(form) =
                        crate::emacs_core::eval::interactive_registry::registry_interactive_form(
                            &eval.interactive,
                            symbol,
                        )
                {
                    return Ok(form);
                }
                fun = next;
            }
            None => return Ok(Value::NIL),
        }
    }

    // Now `fun` is the resolved function value (not a symbol).
    match fun.kind() {
        // GNU (data.c:1151-1161): SUBRP
        ValueKind::Subr(id) => {
            let result =
                crate::emacs_core::eval::interactive_registry::registered_builtin_interactive_form(
                    id,
                )
                .unwrap_or(Value::NIL);
            Ok(result)
        }
        ValueKind::Veclike(VecLikeType::Subr) => {
            let id = fun.as_subr_id().unwrap();
            let result =
                crate::emacs_core::eval::interactive_registry::registered_builtin_interactive_form(
                    id,
                )
                .unwrap_or(Value::NIL);
            Ok(result)
        }

        // GNU (data.c:1162-1177): CLOSUREP — check slot 5, then genfun
        ValueKind::Veclike(VecLikeType::Lambda) | ValueKind::Veclike(VecLikeType::Macro) => {
            if let Some(iform_val) = fun.closure_interactive() {
                return Ok(interactive_form_from_stored_closure_spec(iform_val));
            }

            // GNU (data.c:1172-1177): Check for oclosure (non-docstring doc_form)
            if fun.closure_doc_form().flatten().is_some() {
                genfun = true;
            }

            // Fall through to genfun check below
            if genfun {
                // GNU (data.c:1203-1206): Call (oclosure-interactive-form fun)
                // if available (avoid burping during bootstrap).
                // GNU (data.c:1205): "Avoid burping during bootstrap"
                if !eval
                    .obarray
                    .is_function_unbound("oclosure-interactive-form")
                    && let Ok(result) =
                        eval.apply(Value::symbol("oclosure-interactive-form"), vec![fun])
                    && !result.is_nil()
                {
                    return Ok(result);
                }
            }
            Ok(Value::NIL)
        }

        // GNU (data.c:1162-1177 for COMPILED_FUNCTION_P): bytecode.
        // First check the COMPILED_INTERACTIVE slot. If absent, check
        // the COMPILED_DOC_STRING slot — if it isn't a valid docstring
        // (i.e. not nil and not a plain string), set `genfun = true`
        // and fall through to `oclosure-interactive-form`. nadvice's
        // `:around` / `:before` / `:after` wrappers go through this
        // path: they're bytecode objects whose doc_form holds the
        // `advice` oclosure tag, and `oclosure-interactive-form`
        // dispatches to the cl-defmethod in nadvice.el.
        ValueKind::Veclike(VecLikeType::ByteCode) => {
            if let Some(iform) = interactive_form_from_bytecode_value(fun) {
                return Ok(iform);
            }
            // Bytecode has no interactive slot. Check for an oclosure
            // tag in the doc slot.
            if let Some(probe) = fun.bytecode_interactive_probe()
                && probe.doc_form().is_some()
            {
                genfun = true;
            }
            if genfun
                && !eval
                    .obarray
                    .is_function_unbound("oclosure-interactive-form")
                && let Ok(result) =
                    eval.apply(Value::symbol("oclosure-interactive-form"), vec![fun])
                && !result.is_nil()
            {
                return Ok(result);
            }
            Ok(Value::NIL)
        }

        // GNU (data.c:1188-1189): autoload → load then retry
        ValueKind::Cons if super::autoload::is_autoload_value(&fun, eval.symbol_mode()) => {
            let funname = if cmd.as_symbol_id(symbol_mode).is_some() {
                cmd
            } else {
                Value::NIL
            };
            let loaded = super::autoload::builtin_autoload_do_load(eval, vec![fun, funname])?;
            // Retry with the loaded definition
            builtin_interactive_form(eval, vec![loaded])
        }

        // GNU (data.c:1190-1202): lambda list (cons starting with `lambda`)
        ValueKind::Cons => {
            Ok(interactive_form_from_quoted_lambda(&fun, symbol_mode)?.unwrap_or(Value::NIL))
        }

        _ => Ok(Value::NIL),
    }
}

/// `(local-variable-if-set-p VARIABLE &optional BUFFER)` — non-nil
/// if VARIABLE either already has a local binding in BUFFER (the
/// `local-variable-p` test) or is automatically buffer-local
/// (`local_if_set` flag set on its BLV).
///
/// Mirrors GNU `src/data.c:2429-2462`. The two non-trivial cases:
///
/// - SYMBOL_LOCALIZED: if `blv->local_if_set` is set, return `t`.
///   Otherwise fall through to `Flocal_variable_p(variable, buffer)`,
///   which checks for an actual binding in BUFFER. Buffer-local
///   audit Medium 5 in `drafts/buffer-local-variables-audit.md`
///   flagged that the BUFFER argument was previously dropped on
///   the floor here, so a per-buffer check always answered against
///   the current buffer.
///
/// - SYMBOL_FORWARDED with BUFFER_OBJFWD: always return `t` per
///   GNU `data.c:2459`, since BUFFER_OBJFWD slots become local
///   automatically when set.
/// `local-variable-if-set-p` of a thread-projected variable, on the variable
/// it projects.
#[cold]
#[inline(never)]
fn projected_local_variable_if_set_p(
    ctx: &mut crate::emacs_core::eval::Context,
    resolved: SymId,
    args: &[Value],
) -> EvalResult {
    ctx.with_revealed_projection(resolved, |ctx| {
        builtin_local_variable_if_set_p_slice(ctx, args)
    })
}

#[doc(hidden)]
#[inline]
pub fn builtin_local_variable_if_set_p(
    ctx: &mut crate::emacs_core::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_local_variable_if_set_p_slice(ctx, &args)
}

#[doc(hidden)]
pub fn builtin_local_variable_if_set_p_slice(
    ctx: &mut crate::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args_range("local-variable-if-set-p", &args, 1, 2)?;
    let symbol = SymId::from_value(ctx, args[0])?;
    let resolved_id = resolve_variable_alias_id_in_obarray(&ctx.obarray, symbol)?;
    // Mirror the GNU switch on `sym->u.s.redirect` at
    // src/data.c:2445-2461 exactly. PLAINVAL short-circuits to nil
    // *before* the BUFFER argument is validated, which is what
    // makes `(local-variable-if-set-p 'plain-var (some bad buffer))`
    // legitimately return nil rather than signaling
    // wrong-type-argument.
    use neovm_value::symbol::SymbolRedirect;
    let Some(sym) = ctx.obarray.get_by_id(resolved_id) else {
        return Ok(Value::NIL);
    };
    match sym.redirect() {
        SymbolRedirect::Plainval => Ok(Value::NIL),
        SymbolRedirect::Localized => {
            // GNU `if (blv->local_if_set) return Qt;` short circuit.
            // Read the BLV's own local_if_set flag — mirrors GNU
            // `local-variable-if-set-p` SYMBOL_LOCALIZED arm at
            // `data.c:2450-2454`.
            if ctx.obarray.blv(resolved_id).is_some_and(|b| b.local_if_set) {
                return Ok(Value::T);
            }
            // Otherwise defer to local-variable-p with BUFFER
            // forwarded so a per-buffer check answers against the
            // requested buffer rather than the current one.
            crate::emacs_core::custom::builtin_local_variable_p_slice(ctx, args)
        }
        SymbolRedirect::Forwarded => {
            // GNU `local-variable-if-set-p` returns t for BUFFER_OBJFWD
            // symbols because setting them auto-localizes the per-buffer slot
            // (`data.c:2458-2460`). Other forwarder kinds are not
            // buffer-local variables.
            let fwd = sym.forwarded_descriptor();
            let buf_fwd = fwd.and_then(|fwd| fwd.as_buffer_obj_fwd());
            if fwd.is_some_and(|fwd| fwd.thread_projection().is_some()) {
                return projected_local_variable_if_set_p(ctx, resolved_id, args);
            }
            Ok(Value::bool_val(buf_fwd.is_some()))
        }
        _ => Ok(Value::NIL),
    }
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_lock_buffer(args: Vec<Value>) -> EvalResult {
    expect_args_range("lock-buffer", &args, 0, 1)?;
    if let Some(filename) = args.first()
        && !filename.is_nil()
    {
        let _ = expect_lisp_string(filename)?;
    }
    Ok(Value::NIL)
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_lock_file(args: Vec<Value>) -> EvalResult {
    expect_args("lock-file", &args, 1)?;
    let _ = expect_lisp_string(&args[0])?;
    Ok(Value::NIL)
}

thread_local! {
    static LOSSAGE_SIZE: RefCell<i64> = const { RefCell::new(300) };
}

pub(crate) fn reset_symbols_thread_locals() {
    crate::emacs_core::eval::lifecycle::reset_fontset_registry();
    LOSSAGE_SIZE.with(|slot| *slot.borrow_mut() = 300);
}

#[doc(hidden)]
#[inline]
pub fn builtin_lossage_size(args: Vec<Value>) -> EvalResult {
    builtin_lossage_size_slice(&args)
}

#[doc(hidden)]
pub fn builtin_lossage_size_slice(args: &[Value]) -> EvalResult {
    expect_args_range("lossage-size", &args, 0, 1)?;

    if let Some(value) = args.first()
        && !value.is_nil()
    {
        let n = match value.kind() {
            ValueKind::Fixnum(n) => n,
            _ => {
                return Err(signal(
                    LispCondition::UserError,
                    vec![Value::string("Value must be a positive integer")],
                ));
            }
        };
        if n < 0 {
            return Err(signal(
                LispCondition::UserError,
                vec![Value::string("Value must be a positive integer")],
            ));
        }
        if n < 100 {
            return Err(signal(
                LispCondition::UserError,
                vec![Value::string("Value must be >= 100")],
            ));
        }
        LOSSAGE_SIZE.with(|slot| *slot.borrow_mut() = n);
    }

    Ok(Value::fixnum(LOSSAGE_SIZE.with(|slot| *slot.borrow())))
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_unlock_buffer(args: Vec<Value>) -> EvalResult {
    expect_args("unlock-buffer", &args, 0)?;
    Ok(Value::NIL)
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_unlock_file(args: Vec<Value>) -> EvalResult {
    expect_args("unlock-file", &args, 1)?;
    let _ = expect_lisp_string(&args[0])?;
    Ok(Value::NIL)
}

#[doc(hidden)]
#[inline]
pub fn builtin_internal_track_mouse(
    ctx: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_internal_track_mouse_slice(ctx, &args)
}

#[doc(hidden)]
pub fn builtin_internal_track_mouse_slice(
    ctx: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("internal--track-mouse", &args, 1)?;
    let specpdl_count = ctx.specpdl.len();
    ctx.try_specbind_or_unwind_to(specpdl_count, intern("track-mouse"), Value::T)?;
    let result = ctx.apply(args[0], vec![]);
    ctx.unbind_to_with_result(specpdl_count, result)
}

fn internal_complete_buffer_alist(ctx: &super::eval::Context) -> Value {
    let entries: Vec<Value> = ctx
        .edit
        .buffers
        .buffer_list()
        .into_iter()
        .filter_map(|id| {
            ctx.edit
                .buffers
                .get(id)
                .map(|buf| Value::cons(buf.name_value(), Value::make_buffer(id)))
        })
        .collect();
    Value::list(entries)
}

fn completion_string_starts_with_space(value: &Value) -> bool {
    value
        .as_lisp_string()
        .and_then(|string| string.as_bytes().first().copied())
        == Some(b' ')
}

fn strip_internal_buffer_completions(completions: Value, total_buffers: usize) -> Value {
    let Some(items) = super::value::list_to_vec(&completions) else {
        return completions;
    };

    let Some(first_non_internal) = items
        .iter()
        .position(|item| !completion_string_starts_with_space(item))
    else {
        return if items.len() == total_buffers {
            completions
        } else {
            Value::NIL
        };
    };

    Value::list(
        items
            .into_iter()
            .skip(first_non_internal)
            .filter(|item| !completion_string_starts_with_space(item))
            .collect(),
    )
}

#[doc(hidden)]
#[inline]
pub fn builtin_internal_complete_buffer(
    ctx: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_internal_complete_buffer_slice(ctx, &args)
}

#[doc(hidden)]
pub fn builtin_internal_complete_buffer_slice(
    ctx: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("internal-complete-buffer", &args, 3)?;
    let string = args[0].as_lisp_string().cloned().ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), args[0]],
        )
    })?;
    let predicate = args[1];
    let flag = args[2];
    let buffer_alist = internal_complete_buffer_alist(ctx);

    if flag.is_nil() {
        return crate::emacs_core::eval::lifecycle::try_completion(
            ctx,
            vec![args[0], buffer_alist, predicate],
        );
    }

    if eq_value_swp(&flag, &Value::T, ctx.symbols_with_pos_enabled) {
        let completions = crate::emacs_core::eval::lifecycle::all_completions(
            ctx,
            vec![args[0], buffer_alist, predicate],
        )?;
        if string.schars() > 0 {
            return Ok(completions);
        }
        return Ok(strip_internal_buffer_completions(
            completions,
            ctx.edit.buffers.buffer_list().len(),
        ));
    }

    if eq_value_swp(
        &flag,
        &Value::symbol("lambda"),
        ctx.symbols_with_pos_enabled,
    ) {
        return crate::emacs_core::eval::lifecycle::test_completion(
            ctx,
            vec![args[0], buffer_alist, predicate],
        );
    }

    if eq_value_swp(
        &flag,
        &Value::symbol("metadata"),
        ctx.symbols_with_pos_enabled,
    ) {
        return Ok(Value::list(vec![
            Value::symbol("metadata"),
            Value::cons(Value::symbol("category"), Value::symbol("buffer")),
            Value::cons(
                Value::symbol("cycle-sort-function"),
                Value::symbol("identity"),
            ),
        ]));
    }

    Ok(Value::NIL)
}

fn syntax_description_word(class: neovm_text::emacs_core::syntax::SyntaxClass) -> &'static str {
    match class {
        neovm_text::emacs_core::syntax::SyntaxClass::Whitespace => "whitespace",
        neovm_text::emacs_core::syntax::SyntaxClass::Punctuation => "punctuation",
        neovm_text::emacs_core::syntax::SyntaxClass::Word => "word",
        neovm_text::emacs_core::syntax::SyntaxClass::Symbol => "symbol",
        neovm_text::emacs_core::syntax::SyntaxClass::Open => "open",
        neovm_text::emacs_core::syntax::SyntaxClass::Close => "close",
        neovm_text::emacs_core::syntax::SyntaxClass::Quote => "prefix",
        neovm_text::emacs_core::syntax::SyntaxClass::StringDelim => "string",
        neovm_text::emacs_core::syntax::SyntaxClass::Math => "math",
        neovm_text::emacs_core::syntax::SyntaxClass::Escape => "escape",
        neovm_text::emacs_core::syntax::SyntaxClass::CharQuote => "charquote",
        neovm_text::emacs_core::syntax::SyntaxClass::Comment => "comment",
        neovm_text::emacs_core::syntax::SyntaxClass::EndComment => "endcomment",
        neovm_text::emacs_core::syntax::SyntaxClass::InheritStd => "inherit",
        neovm_text::emacs_core::syntax::SyntaxClass::CommentFence => "comment fence",
        neovm_text::emacs_core::syntax::SyntaxClass::StringFence => "string fence",
    }
}

fn syntax_descriptor_parts(value: Value) -> Option<(i64, Value)> {
    if !value.is_cons() {
        return None;
    }
    let first = value.cons_car();
    match first.kind() {
        ValueKind::Fixnum(code) => {
            let matching = value.cons_cdr();
            if matching.is_nil()
                || matching
                    .as_fixnum()
                    .and_then(super::character_code_to_rust_char)
                    .is_some()
            {
                Some((code, matching))
            } else {
                None
            }
        }
        _ => None,
    }
}

#[doc(hidden)]
#[inline]
pub fn builtin_internal_describe_syntax_value(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_internal_describe_syntax_value_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_internal_describe_syntax_value_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("internal-describe-syntax-value", &args, 1)?;
    let syntax = args[0];
    let text = if syntax.is_nil() {
        "default".to_string()
    } else if super::chartable::builtin_char_table_p(vec![syntax])?.is_truthy() {
        "deeper char-table ...".to_string()
    } else if let Some((syntax_code, matching)) = syntax_descriptor_parts(syntax) {
        let Some(class) = neovm_text::emacs_core::syntax::SyntaxClass::from_code(syntax_code)
        else {
            neovm_edit::emacs_core::buffer::builtin_insert(eval, vec![Value::string("invalid")])?;
            return Ok(syntax);
        };
        let flags =
            neovm_text::emacs_core::syntax::SyntaxFlags::new(((syntax_code >> 16) & 0xff) as u8);
        let mut out = String::new();
        out.push(class.to_char());
        if matching.is_nil() {
            out.push(' ');
        } else if let Some(ch) = matching.as_fixnum().and_then(|n| char::from_u32(n as u32)) {
            out.push(ch);
        } else {
            neovm_edit::emacs_core::buffer::builtin_insert(eval, vec![Value::string("invalid")])?;
            return Ok(syntax);
        }
        if flags.contains(neovm_text::emacs_core::syntax::SyntaxFlags::COMMENT_START_FIRST) {
            out.push('1');
        }
        if flags.contains(neovm_text::emacs_core::syntax::SyntaxFlags::COMMENT_START_SECOND) {
            out.push('2');
        }
        if flags.contains(neovm_text::emacs_core::syntax::SyntaxFlags::COMMENT_END_FIRST) {
            out.push('3');
        }
        if flags.contains(neovm_text::emacs_core::syntax::SyntaxFlags::COMMENT_END_SECOND) {
            out.push('4');
        }
        if flags.contains(neovm_text::emacs_core::syntax::SyntaxFlags::PREFIX) {
            out.push('p');
        }
        if flags.contains(neovm_text::emacs_core::syntax::SyntaxFlags::COMMENT_STYLE_B) {
            out.push('b');
        }
        if flags.contains(neovm_text::emacs_core::syntax::SyntaxFlags::COMMENT_STYLE_C) {
            out.push('c');
        }
        if flags.contains(neovm_text::emacs_core::syntax::SyntaxFlags::COMMENT_NESTABLE) {
            out.push('n');
        }
        out.push_str("\twhich means: ");
        out.push_str(syntax_description_word(class));
        if !matching.is_nil()
            && let Some(ch) = matching.as_fixnum().and_then(|n| char::from_u32(n as u32))
        {
            out.push_str(", matches ");
            out.push(ch);
        }
        if flags.contains(neovm_text::emacs_core::syntax::SyntaxFlags::COMMENT_START_FIRST) {
            out.push_str(",\n\t  is the first character of a comment-start sequence");
        }
        if flags.contains(neovm_text::emacs_core::syntax::SyntaxFlags::COMMENT_START_SECOND) {
            out.push_str(",\n\t  is the second character of a comment-start sequence");
        }
        if flags.contains(neovm_text::emacs_core::syntax::SyntaxFlags::COMMENT_END_FIRST) {
            out.push_str(",\n\t  is the first character of a comment-end sequence");
        }
        if flags.contains(neovm_text::emacs_core::syntax::SyntaxFlags::COMMENT_END_SECOND) {
            out.push_str(",\n\t  is the second character of a comment-end sequence");
        }
        if flags.contains(neovm_text::emacs_core::syntax::SyntaxFlags::COMMENT_STYLE_B) {
            out.push_str(" (comment style b)");
        }
        if flags.contains(neovm_text::emacs_core::syntax::SyntaxFlags::COMMENT_STYLE_C) {
            out.push_str(" (comment style c)");
        }
        if flags.contains(neovm_text::emacs_core::syntax::SyntaxFlags::COMMENT_NESTABLE) {
            out.push_str(" (nestable)");
        }
        if flags.contains(neovm_text::emacs_core::syntax::SyntaxFlags::PREFIX) {
            let prefix_doc =
                Value::string(",\n\t  is a prefix character for `backward-prefix-chars'");
            let quoted =
                eval.funcall_general(Value::symbol("substitute-command-keys"), vec![prefix_doc])?;
            out.push_str(quoted.as_utf8_str().ok_or_else(|| {
                signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("stringp"), quoted],
                )
            })?);
        }
        out
    } else {
        "invalid".to_string()
    };
    neovm_edit::emacs_core::buffer::builtin_insert(eval, vec![Value::string(text)])?;
    Ok(syntax)
}

#[doc(hidden)]
#[inline]
pub fn builtin_internal_event_symbol_parse_modifiers(
    eval: &mut crate::emacs_core::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_internal_event_symbol_parse_modifiers_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_internal_event_symbol_parse_modifiers_slice(
    eval: &mut crate::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("internal-event-symbol-parse-modifiers", &args, 1)?;
    let symbol = SymId::from_value(eval, args[0])?;
    // SAFETY: event parsing/cache population only writes properties and returns
    // a detached result; it never calls Lisp or a canonical dispatch writer.
    unsafe {
        eval.obarray.with_legacy_value_write(|obarray| {
            cache_event_symbol_properties_in_obarray(obarray, symbol)
        })
    }?;
    Ok(eval
        .obarray()
        .get_property_id(symbol, intern("event-symbol-elements"))
        .unwrap_or(Value::NIL))
}

#[doc(hidden)]
pub fn cache_event_symbol_value_properties_in_obarray(
    obarray: &mut Obarray,
    value: Value,
    symbol_mode: SymbolMode,
) -> EvalResult {
    if let Some(symbol) = symbol_id(&value, symbol_mode) {
        cache_event_symbol_properties_in_obarray(obarray, symbol)?;
    } else if value.is_cons()
        && let Some(symbol) = symbol_id(&value.cons_car(), symbol_mode)
    {
        cache_event_symbol_properties_in_obarray(obarray, symbol)?;
    }
    Ok(Value::NIL)
}

pub(crate) fn cache_event_symbol_properties_in_obarray(
    obarray: &mut Obarray,
    symbol: SymId,
) -> EvalResult {
    // GNU creates every derived event symbol in `modify_event_symbol` /
    // `apply_modifiers` with `intern` (src/keyboard.c:7800-7830), so the
    // event heads a keymap or a Lisp caller observes are obarray members.
    // The port builds the `C-M-S-kp-up`-style names from strings; publish
    // membership at this one cache boundary, which both event-symbol startup
    // seeding and `define-key` go through (PEER 5786 census).
    obarray.ensure_interned_global_id(symbol);
    let symbol_value = Value::from_sym_id(symbol);
    let name = symbol_value.as_bare_symbol_name().ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("symbolp"), symbol_value],
        )
    })?;

    let (modifiers_bits, base) = parse_event_modifiers_gnu(name);
    // GNU `parse_modifiers` (`src/keyboard.c:7582-7584`) creates `unmodified`
    // with `Fintern(..., Qnil)`, so the base event symbol (e.g. `kp-bar`
    // referenced only via `[s-kp-bar]` on NS) is always an obarray member.
    let base_id = intern(base);
    obarray.ensure_interned_global_id(base_id);
    let base = Value::from_sym_id(base_id);
    let elements = event_symbol_elements(base, modifiers_bits);
    let mask = Value::list(vec![base, Value::fixnum(modifiers_bits as i64)]);

    // GNU `parse_modifiers' caches both properties before returning
    // `event-symbol-elements' (`src/keyboard.c:7523-7578`).  Lisp
    // `event-basic-type' reads the latter directly.
    obarray.put_property_id(symbol, intern("event-symbol-element-mask"), mask)?;
    obarray.put_property_id(symbol, intern("event-symbol-elements"), elements)?;

    Ok(Value::NIL)
}

#[doc(hidden)]
pub fn init_event_symbol_properties(obarray: &mut Obarray) {
    // The canonical registration plan places this step between the upper
    // compatibility declarations and the public evaluator batch. Record it
    // here, at entry, so the trace witnesses the initialization actually
    // running; core's caller does not record a separate witness.
    #[cfg(any(test, feature = "test-support"))]
    crate::emacs_core::subr::record_event_symbol_properties_step();
    // GNU `syms_of_keyboard' initializes fixed event heads with
    // `(EVENT)' elements.  During loadup, `modify_event_symbol' also
    // fills properties for the preloaded keymap mouse/wheel/function-key
    // symbols.  These properties are what Lisp `event-basic-type' reads.
    for (symbol, kind) in [
        ("mouse-movement", "mouse-movement"),
        ("scroll-bar-movement", "mouse-movement"),
        ("switch-frame", "switch-frame"),
        ("focus-in", "focus-in"),
        ("focus-out", "focus-out"),
        ("move-frame", "move-frame"),
        ("delete-frame", "delete-frame"),
        ("iconify-frame", "iconify-frame"),
        ("make-frame-visible", "make-frame-visible"),
        ("select-window", "switch-frame"),
        ("touchscreen-begin", "touchscreen"),
        ("touchscreen-end", "touchscreen"),
    ] {
        let sym = intern(symbol);
        let value = Value::from_sym_id(sym);
        let _ = obarray.put_property_id(sym, intern("event-kind"), Value::symbol(kind));
        let _ = obarray.put_property_id(
            sym,
            intern("event-symbol-elements"),
            Value::list(vec![value]),
        );
    }

    for name in [
        "backspace",
        "tab",
        "linefeed",
        "clear",
        "return",
        "pause",
        "escape",
        "home",
        "left",
        "up",
        "right",
        "down",
        "prior",
        "next",
        "end",
        "begin",
        "select",
        "print",
        "execute",
        "insert",
        "undo",
        "redo",
        "menu",
        "find",
        "cancel",
        "help",
        "break",
        "backtab",
        "delete",
        "kp-space",
        "kp-tab",
        "kp-enter",
        "kp-f1",
        "kp-f2",
        "kp-f3",
        "kp-f4",
        "kp-home",
        "kp-left",
        "kp-up",
        "kp-right",
        "kp-down",
        "kp-prior",
        "kp-next",
        "kp-end",
        "kp-begin",
        "kp-insert",
        "kp-delete",
        "kp-multiply",
        "kp-add",
        "kp-separator",
        "kp-subtract",
        "kp-decimal",
        "kp-divide",
        "kp-0",
        "kp-1",
        "kp-2",
        "kp-3",
        "kp-4",
        "kp-5",
        "kp-6",
        "kp-7",
        "kp-8",
        "kp-9",
        "kp-equal",
    ] {
        init_standard_event_symbol(obarray, name, Some("function-key"));
    }

    for n in 1..=35 {
        init_standard_event_symbol(obarray, &format!("f{n}"), Some("function-key"));
    }

    for n in 1..=5 {
        init_standard_event_symbol(obarray, &format!("mouse-{n}"), None);
        init_standard_event_symbol(obarray, &format!("down-mouse-{n}"), None);
        init_standard_event_symbol(obarray, &format!("drag-mouse-{n}"), None);
    }

    for name in [
        "M-drag-mouse-1",
        "C-M-drag-mouse-1",
        "S-drag-mouse-1",
        "C-M-mouse-1",
        "C-M-down-mouse-1",
        "S-mouse-1",
        "wheel-up",
        "wheel-down",
        "wheel-left",
        "wheel-right",
        "S-wheel-up",
        "M-wheel-up",
    ] {
        init_standard_event_symbol(obarray, name, None);
    }

    // Modifier-prefixed *function-key* symbols that GNU's dump seeds with an
    // `event-symbol-elements' property because they appear in preloaded
    // keymaps/menus (e.g. `M-RET', `C-<left>', `S-<tab>').  `event-basic-type'
    // reads this property directly and returns nil for a symbol that lacks it,
    // so without these entries `(event-basic-type 'M-return)' wrongly yielded
    // nil instead of `return' (oracle test cx124).  The exact set mirrors the
    // non-keypad, non-dead-key modified function keys present in a fresh `-Q'
    // GNU build; element values are computed name-wise by
    // `cache_event_symbol_properties_in_obarray', matching GNU's
    // `apply_modifiers'.  Keypad (`kp-*') and dead-key variants are display
    // specific and intentionally omitted.
    for name in [
        "C-M-backspace",
        "C-M-delete",
        "C-M-down",
        "C-M-end",
        "C-M-home",
        "C-M-left",
        "C-M-right",
        "C-M-up",
        "C-S-backspace",
        "C-backspace",
        "C-delete",
        "C-down",
        "C-end",
        "C-f10",
        "C-home",
        "C-insert",
        "C-insertchar",
        "C-left",
        "C-next",
        "C-prior",
        "C-right",
        "C-tab",
        "C-up",
        "M-backspace",
        "M-begin",
        "M-clear",
        "M-delete",
        "M-down",
        "M-end",
        "M-escape",
        "M-f10",
        "M-home",
        "M-left",
        "M-linefeed",
        "M-next",
        "M-prior",
        "M-return",
        "M-right",
        "M-tab",
        "M-up",
        "S-delete",
        "S-f10",
        "S-insert",
        "S-insertchar",
        "S-iso-lefttab",
        "S-left",
        "S-right",
        "S-tab",
    ] {
        // GNU leaves `event-kind' nil on these modified function keys in a
        // fresh `-Q' session, so seed only `event-symbol-elements'.
        init_standard_event_symbol(obarray, name, None);
    }
}

fn init_standard_event_symbol(obarray: &mut Obarray, name: &str, kind: Option<&'static str>) {
    let sym = intern(name);
    let _ = cache_event_symbol_properties_in_obarray(obarray, sym);
    if let Some(kind) = kind {
        let _ = obarray.put_property_id(sym, intern("event-kind"), Value::symbol(kind));
    }
}

/// Parse event symbol modifiers matching GNU keyboard.c logic.
/// Returns (modifier_bitmask, base_event_name).
fn parse_event_modifiers_gnu(name: &str) -> (u32, &str) {
    const UP: u32 = 1 << 0;
    const DOWN: u32 = 1 << 1;
    const DRAG: u32 = 1 << 2;
    const CLICK: u32 = 1 << 3;
    const DOUBLE: u32 = 1 << 4;
    const TRIPLE: u32 = 1 << 5;
    const ALT: u32 = 1 << 22;
    const SUPER: u32 = 1 << 23;
    const HYPER: u32 = 1 << 24;
    const SHIFT: u32 = 1 << 25;
    const CONTROL: u32 = 1 << 26;
    const META: u32 = 1 << 27;

    let mut bits: u32 = 0;
    let mut rest = name;

    loop {
        if let Some(r) = rest.strip_prefix("M-") {
            bits |= META;
            rest = r;
        } else if let Some(r) = rest.strip_prefix("C-") {
            bits |= CONTROL;
            rest = r;
        } else if let Some(r) = rest.strip_prefix("S-") {
            bits |= SHIFT;
            rest = r;
        } else if let Some(r) = rest.strip_prefix("H-") {
            bits |= HYPER;
            rest = r;
        } else if let Some(r) = rest.strip_prefix("s-") {
            bits |= SUPER;
            rest = r;
        } else if let Some(r) = rest.strip_prefix("A-") {
            bits |= ALT;
            rest = r;
        } else if let Some(r) = rest.strip_prefix("down-") {
            bits |= DOWN;
            rest = r;
        } else if let Some(r) = rest.strip_prefix("drag-") {
            bits |= DRAG;
            rest = r;
        } else if let Some(r) = rest.strip_prefix("double-") {
            bits |= DOUBLE;
            rest = r;
        } else if let Some(r) = rest.strip_prefix("triple-") {
            bits |= TRIPLE;
            rest = r;
        } else if let Some(r) = rest.strip_prefix("up-") {
            bits |= UP;
            rest = r;
        } else {
            break;
        }
    }

    if bits & (DOWN | DRAG | DOUBLE | TRIPLE) == 0
        && rest.len() == 7
        && rest.starts_with("mouse-")
        && rest.as_bytes()[6].is_ascii_digit()
    {
        bits |= CLICK;
    }

    if bits & (DOUBLE | TRIPLE) == 0 && rest.len() > 6 && rest.starts_with("wheel-") {
        bits |= CLICK;
    }

    (bits, rest)
}

fn event_symbol_elements(base: Value, modifiers_bits: u32) -> Value {
    let mut out = vec![base];
    for (bit, sym) in [
        (1 << 27, "meta"),
        (1 << 26, "control"),
        (1 << 25, "shift"),
        (1 << 24, "hyper"),
        (1 << 23, "super"),
        (1 << 22, "alt"),
        (1 << 5, "triple"),
        (1 << 4, "double"),
        (1 << 3, "click"),
        (1 << 2, "drag"),
        (1 << 1, "down"),
        (1 << 0, "up"),
    ] {
        if modifiers_bits & bit != 0 {
            out.push(Value::symbol(sym));
        }
    }
    Value::list(out)
}

#[doc(hidden)]
#[inline]
pub fn builtin_internal_handle_focus_in(
    eval: &mut crate::emacs_core::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_internal_handle_focus_in_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_internal_handle_focus_in_slice(
    eval: &mut crate::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let symbol_mode = eval.symbol_mode();
    expect_args("internal-handle-focus-in", &args, 1)?;
    if !args[0].is_cons() {
        return Err(signal(
            "error",
            vec![Value::string("invalid focus-in event")],
        ));
    };
    let pair_car = args[0].cons_car();
    let pair_cdr = args[0].cons_cdr();
    if pair_car.as_symbol_name(symbol_mode) != Some("focus-in") {
        return Err(signal(
            "error",
            vec![Value::string("invalid focus-in event")],
        ));
    }
    if !pair_cdr.is_cons() {
        return Err(signal(
            "error",
            vec![Value::string("invalid focus-in event")],
        ));
    };
    let frame_value = pair_cdr.cons_car();
    if !frame_value.is_frame() {
        return Err(signal(
            "error",
            vec![Value::string("invalid focus-in event")],
        ));
    };

    let frame_id = neovm_value::display_vocab::FrameId(frame_value.as_frame_id().unwrap());
    // GNU `kbd_buffer_get_event` (`src/keyboard.c:4206-4210, 4364-4371`)
    // routes every framed keyboard event through the frame's kboard, records
    // Vlast_event_frame, and synthesizes `switch-frame' when necessary.
    eval.observe_keyboard_input_frame(frame_id);

    Ok(Value::NIL)
}

#[doc(hidden)]
#[inline]
pub fn builtin_internal_make_var_non_special(
    eval: &mut crate::emacs_core::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_internal_make_var_non_special_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_internal_make_var_non_special_slice(
    eval: &mut crate::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("internal-make-var-non-special", &args, 1)?;
    let symbol = expect_symbol_id(&args[0], eval.symbol_mode())?;
    let mut obarray = eval.obarray_mut();
    obarray.make_non_special_id(symbol);
    Ok(Value::NIL)
}

#[doc(hidden)]
#[inline]
pub fn builtin_internal_stack_stats(args: Vec<Value>) -> EvalResult {
    builtin_internal_stack_stats_slice(&args)
}

#[doc(hidden)]
pub fn builtin_internal_stack_stats_slice(args: &[Value]) -> EvalResult {
    expect_args("internal-stack-stats", &args, 0)?;
    Ok(Value::NIL)
}

#[doc(hidden)]
#[inline]
pub fn builtin_internal_subr_documentation(args: Vec<Value>) -> EvalResult {
    builtin_internal_subr_documentation_slice(&args)
}

#[doc(hidden)]
pub fn builtin_internal_subr_documentation_slice(args: &[Value]) -> EvalResult {
    expect_args("internal-subr-documentation", &args, 1)?;
    // Mirrors GNU `Fsubr_documentation' (`src/doc.c:383-400'). GNU
    // returns a fixnum byte offset into etc/DOC; neomacs stores docs
    // inline in `subr_docs::GNU_SUBR_DOCS' so we return the literal
    // string. Returns `t' (the GNU sentinel for "invalid function")
    // when the value isn't a subr at all -- the cl-defgeneric
    // `function-documentation' caller checks for `t' and signals
    // `invalid-function'.
    let func = args[0];
    if let Some(mf) = func.as_module_function() {
        return Ok(mf.documentation());
    }
    let Some(subr) = super::super::subr_docs::SnarfedSubr::of(func) else {
        return Ok(Value::T);
    };
    Ok(super::super::subr_docs::lookup(&subr)
        .map(Value::string)
        .unwrap_or(Value::NIL))
}

#[doc(hidden)]
#[inline]
pub fn builtin_malloc_info(args: Vec<Value>) -> EvalResult {
    builtin_malloc_info_slice(&args)
}

#[doc(hidden)]
pub fn builtin_malloc_info_slice(args: &[Value]) -> EvalResult {
    expect_args("malloc-info", &args, 0)?;
    Ok(Value::NIL)
}

#[doc(hidden)]
#[inline]
pub fn builtin_malloc_trim(args: Vec<Value>) -> EvalResult {
    builtin_malloc_trim_slice(&args)
}

#[doc(hidden)]
pub fn builtin_malloc_trim_slice(args: &[Value]) -> EvalResult {
    expect_args_range("malloc-trim", &args, 0, 1)?;
    if let Some(pad) = args.first()
        && !pad.is_nil()
    {
        let _ = expect_wholenump(pad)?;
    }
    Ok(Value::T)
}

#[doc(hidden)]
#[inline]
pub fn builtin_memory_info(args: Vec<Value>) -> EvalResult {
    builtin_memory_info_slice(&args)
}

#[doc(hidden)]
pub fn builtin_memory_info_slice(args: &[Value]) -> EvalResult {
    expect_args("memory-info", &args, 0)?;
    let counts = Value::memory_use_counts_snapshot();
    Ok(Value::list(vec![
        Value::fixnum(counts[0]),
        Value::fixnum(counts[1]),
        Value::fixnum(counts[2]),
        Value::fixnum(counts[3]),
    ]))
}

// `memory-limit' is not here.  GNU dropped the C `Fmemory_limit' after
// Emacs 27 (etc/NEWS.27:2965); it is now a `defun' at lisp/subr.el:3574 --
// `(or (cdr (assq 'vsize (process-attributes (emacs-pid)))) 0)', the VIRTUAL
// size reported by `process-attributes', which IS a subr here.  The Rust
// version returned VmHWM, the peak RESIDENT size, from a different file
// (DIVERGENCES.md 152).

#[doc(hidden)]
#[inline]
pub fn builtin_dump_emacs_portable_sort_predicate(args: Vec<Value>) -> EvalResult {
    builtin_dump_emacs_portable_sort_predicate_slice(&args)
}

#[doc(hidden)]
pub fn builtin_dump_emacs_portable_sort_predicate_slice(args: &[Value]) -> EvalResult {
    expect_args("dump-emacs-portable--sort-predicate", &args, 2)?;
    Ok(Value::NIL)
}

#[doc(hidden)]
#[inline]
pub fn builtin_dump_emacs_portable_sort_predicate_copied(args: Vec<Value>) -> EvalResult {
    builtin_dump_emacs_portable_sort_predicate_copied_slice(&args)
}

#[doc(hidden)]
pub fn builtin_dump_emacs_portable_sort_predicate_copied_slice(args: &[Value]) -> EvalResult {
    expect_args("dump-emacs-portable--sort-predicate-copied", &args, 2)?;
    Ok(Value::NIL)
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_decode_coding_region(args: Vec<Value>) -> EvalResult {
    expect_args_range("decode-coding-region", &args, 3, 4)?;
    Ok(Value::NIL)
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_encode_coding_region(args: Vec<Value>) -> EvalResult {
    expect_args_range("encode-coding-region", &args, 3, 4)?;
    Ok(Value::NIL)
}

#[doc(hidden)]
#[inline]
pub fn builtin_find_operation_coding_system(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_find_operation_coding_system_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_find_operation_coding_system_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    let symbol_mode = eval.symbol_mode();
    if args.is_empty() {
        return Err(signal(
            LispCondition::WrongNumberOfArguments,
            vec![
                Value::symbol("find-operation-coding-system"),
                Value::fixnum(args.len() as i64),
            ],
        ));
    }

    if args.len() < 2 {
        return Err(signal("error", vec![Value::string("Too few arguments")]));
    }

    let operation = args[0];
    let Some(operation_id) = symbol_id_checked(&operation, eval.symbols_with_pos_enabled) else {
        return Err(signal(
            "error",
            vec![Value::string("Invalid first argument")],
        ));
    };
    let Some(target_idx_value) = eval
        .obarray()
        .get_property_id(operation_id, intern("target-idx"))
    else {
        return Err(signal(
            "error",
            vec![Value::string("Invalid first argument")],
        ));
    };
    let target_idx = match expect_fixnum(&target_idx_value) {
        Ok(n) if n >= 0 => n as usize,
        _ => {
            return Err(signal(
                "error",
                vec![Value::string("Invalid first argument")],
            ));
        }
    };

    if args.len() <= target_idx + 1 {
        let op_name = operation.as_symbol_name(symbol_mode).unwrap_or("<unknown>");
        return Err(signal(
            "error",
            vec![Value::string(format!(
                "Too few arguments for operation ‘{op_name}’"
            ))],
        ));
    }

    let mut target = args[target_idx + 1];
    let valid_target = if target.is_string() {
        true
    } else if operation_id == intern("insert-file-contents")
        && target.is_cons()
        && target.cons_car().is_string()
        && target.cons_cdr().is_buffer()
    {
        target = target.cons_car();
        true
    } else {
        operation_id == intern("open-network-stream") && (target.is_fixnum() || target.is_t())
    };

    if !valid_target {
        let op_name = operation.as_symbol_name(symbol_mode).unwrap_or("<unknown>");
        return Err(signal(
            "error",
            vec![Value::string(format!(
                "Invalid argument {} of operation ‘{}’",
                target_idx + 1,
                op_name
            ))],
        ));
    }

    let chain_symbol = if operation_id == intern("insert-file-contents")
        || operation_id == intern("write-region")
    {
        "file-coding-system-alist"
    } else if operation_id == intern("open-network-stream") {
        "network-coding-system-alist"
    } else {
        "process-coding-system-alist"
    };

    let chain = eval.visible_variable_value_or_nil(chain_symbol);
    if chain.is_nil() {
        return Ok(Value::NIL);
    }

    let mut cursor = chain;
    while cursor.is_cons() {
        let elt = cursor.cons_car();
        if elt.is_cons() {
            let key = elt.cons_car();
            let matched = if target.is_string() && key.is_string() {
                let result =
                    super::search::builtin_string_match(eval, vec![key, target, Value::fixnum(0)])?;
                !result.is_nil()
            } else {
                target.is_fixnum() && neovm_value::value::eq_value(&target, &key)
            };

            if matched {
                let val = elt.cons_cdr();
                if val.is_cons() {
                    return Ok(val);
                }
                if !val.is_symbol(symbol_mode) {
                    return Ok(Value::NIL);
                }
                if !neovm_text::emacs_core::coding::builtin_coding_system_p_slice(
                    &eval.coding_systems,
                    &[val],
                    symbol_mode,
                )?
                .is_nil()
                {
                    return Ok(Value::cons(val, val));
                }
                if !builtin_fboundp_1(eval, val)?.is_nil() {
                    let callback_args = Value::list(args.to_vec());
                    let returned = eval.apply(val, vec![callback_args])?;
                    let symbol_mode = eval.symbol_mode();
                    if returned.is_cons() {
                        return Ok(returned);
                    }
                    if returned.is_symbol(symbol_mode)
                        && !neovm_text::emacs_core::coding::builtin_coding_system_p_slice(
                            &eval.coding_systems,
                            &[returned],
                            symbol_mode,
                        )?
                        .is_nil()
                    {
                        return Ok(Value::cons(returned, returned));
                    }
                }
                return Ok(Value::NIL);
            }
        }
        cursor = cursor.cons_cdr();
    }

    Ok(Value::NIL)
}

#[doc(hidden)]
#[inline]
pub fn builtin_handler_bind_1(eval: &mut super::eval::Context, args: Vec<Value>) -> EvalResult {
    builtin_handler_bind_1_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_handler_bind_1_slice(eval: &mut super::eval::Context, args: &[Value]) -> EvalResult {
    if args.is_empty() {
        return Err(signal(
            LispCondition::WrongNumberOfArguments,
            vec![
                Value::symbol("handler-bind-1"),
                Value::fixnum(args.len() as i64),
            ],
        ));
    }
    if args.len().is_multiple_of(2) {
        let message = super::strings::builtin_format_message_slice(
            eval,
            &[Value::string(
                "Trailing CONDITIONS without HANDLER in `handler-bind`",
            )],
        )?;
        return Err(signal("error", vec![message]));
    }

    let scope = eval.save_specpdl_roots();
    for value in args {
        eval.push_specpdl_root(*value);
    }

    let bodyfun = args[0];
    let handlers: Vec<(Value, Value)> = args[1..]
        .chunks_exact(2)
        .filter_map(|pair| (!pair[0].is_nil()).then_some((pair[0], pair[1])))
        .collect();

    let condition_stack_base = eval.condition_stack_len();
    for (mute_span, (conditions, handler)) in handlers.iter().rev().enumerate() {
        eval.push_condition_frame(super::eval::ConditionFrame::HandlerBind {
            conditions: *conditions,
            handler: *handler,
            mute_span,
        });
    }

    let body_result = match eval.apply(bodyfun, vec![]).kinded() {
        Ok(value) => Ok(value),
        Err(FlowKind::Signal(sig)) => match eval.dispatch_signal_if_needed(sig) {
            Ok(dispatched) => Err(Flow::signal_boxed(dispatched)),
            Err(flow) => Err(flow),
        },
        Err(flow) => Err(Flow::from_kind(flow)),
    };
    eval.truncate_condition_stack(condition_stack_base);
    eval.restore_specpdl_roots(scope);
    body_result
}

#[doc(hidden)]
#[inline]
pub fn builtin_keymap_prompt(eval: &mut super::eval::Context, args: Vec<Value>) -> EvalResult {
    builtin_keymap_prompt_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_keymap_prompt_slice(eval: &mut super::eval::Context, args: &[Value]) -> EvalResult {
    expect_args("keymap-prompt", &args, 1)?;
    let map = crate::emacs_core::eval::keymap_lookup::get_keymap_in_obarray(
        eval.obarray(),
        &args[0],
        false,
        eval.symbol_mode(),
    )?;
    Ok(keymap_prompt_scan(eval.obarray(), map, eval.symbol_mode()))
}

/// The first prompt string found in MAP's spine, descending into composed
/// submaps and inline cons parents while stopping at non-cons dotted symbol
/// tails, matching GNU `Fkeymap_prompt` (`src/keymap.c:148-168`).
fn keymap_prompt_scan(obarray: &Obarray, map: Value, symbol_mode: SymbolMode) -> Value {
    use crate::emacs_core::eval::keymap_lookup::KeymapElement;
    fn scan(
        obarray: &Obarray,
        map: Value,
        visited: &mut Vec<usize>,
        symbol_mode: SymbolMode,
    ) -> Value {
        let bits = map.bits();
        if visited.contains(&bits) {
            return Value::NIL;
        }
        visited.push(bits);
        let mut found = Value::NIL;
        crate::emacs_core::eval::keymap_lookup::for_each_keymap_element(
            &map,
            Some(obarray),
            |element| {
                if !found.is_nil() {
                    return; // the first prompt in spine order wins
                }
                match element {
                    KeymapElement::Prompt(prompt) => found = prompt,
                    KeymapElement::Submap(submap) => {
                        found = scan(obarray, submap, visited, symbol_mode);
                    }
                    KeymapElement::Binding { .. }
                    | KeymapElement::TailSubmap(_)
                    | KeymapElement::UnloadedAutoloadSubmap(_)
                    | KeymapElement::UnloadedAutoloadTail(_)
                    | KeymapElement::IndirectTail(_) => {}
                }
            },
            symbol_mode,
        );
        visited.pop();
        found
    }
    let mut visited = Vec::new();
    scan(obarray, map, &mut visited, symbol_mode)
}

pub(crate) fn plan_kill_emacs_request(
    args: &[Value],
) -> Result<super::eval::ShutdownRequest, Flow> {
    expect_args_range("kill-emacs", args, 0, 2)?;
    let exit_code = match args.first().copied().unwrap_or(Value::NIL).kind() {
        ValueKind::Fixnum(n) => n as i32,
        ValueKind::Nil | ValueKind::T => 0,
        _ => 0,
    };
    let restart = args.get(1).is_some_and(|v| v.is_truthy());
    Ok(super::eval::ShutdownRequest { exit_code, restart })
}

#[doc(hidden)]
#[inline]
pub fn builtin_kill_emacs(eval: &mut super::eval::Context, args: Vec<Value>) -> EvalResult {
    builtin_kill_emacs_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_kill_emacs_slice(eval: &mut super::eval::Context, args: &[Value]) -> EvalResult {
    let request = plan_kill_emacs_request(&args)?;
    eval.shutdown_with_hooks(request)
}

/// `(lread--substitute-object-in-subtree OBJECT PLACEHOLDER COMPLETED)`
///
/// GNU `Flread__substitute_object_in_subtree` (`src/lread.c`): put OBJECT
/// wherever PLACEHOLDER occurs inside it, in place, and return nil. edebug's
/// `#N=` reader (`edebug-read-special`) calls it. COMPLETED only names the
/// nodes GNU remembers against cycles; the shared reader walk remembers every
/// container instead (`value_reader::substitute_object_in_subtree`).
#[doc(hidden)]
#[inline]
pub fn builtin_lread_substitute_object_in_subtree(
    eval: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_lread_substitute_object_in_subtree_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_lread_substitute_object_in_subtree_slice(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("lread--substitute-object-in-subtree", &args, 3)?;
    crate::emacs_core::value_reader::substitute_object_in_subtree(
        args[0],
        args[1],
        eval.symbol_mode(),
    )?;
    Ok(Value::NIL)
}

#[doc(hidden)]
#[inline]
pub fn builtin_make_byte_code(args: Vec<Value>) -> EvalResult {
    builtin_make_byte_code_slice(&args)
}

#[doc(hidden)]
pub fn builtin_make_byte_code_slice(args: &[Value]) -> EvalResult {
    if args.len() < 4 {
        return Err(signal(
            LispCondition::WrongNumberOfArguments,
            vec![
                Value::symbol("make-byte-code"),
                Value::fixnum(args.len() as i64),
            ],
        ));
    }

    let function = make_byte_code_from_slots(&args)?;
    adopt_make_byte_code_slot_objects(function, args[1], args[2]);
    Ok(function)
}

/// GNU's `make-byte-code` result IS a vector of its arguments, so
/// `(aref f 1)` and `(aref f 2)` are the very string and vector passed in.
/// Keep them as the function's slot objects (`Value::bytecode_slot_object`):
/// the string always (its bytes are the function's), the vector only when
/// its elements are exactly the pool the function runs from (construction
/// converts nested compiled literals, which would make them differ). Neither
/// is read by code afterwards, so a later `aset` into them is still not seen
/// by the function (P3.2 L4b).
fn adopt_make_byte_code_slot_objects(function: Value, code: Value, constants: Value) {
    use neovm_value::tagged::mutate::install_bytecode_slot_object;
    let Some(bc) = function.get_bytecode_data() else {
        return;
    };
    if bc.gnu_bytecode_bytes().is_some() {
        install_bytecode_slot_object(function, ByteCodeSlotObject::Code, code);
    }
    let pool = bc.constants().as_slice();
    if bc.env().is_none()
        && constants.as_vector_data().is_some_and(|items| {
            items.len() == pool.len() && items.iter().zip(pool).all(|(a, b)| a.bits() == b.bits())
        })
    {
        install_bytecode_slot_object(function, ByteCodeSlotObject::Constants, constants);
    }
}

pub(crate) fn make_byte_code_from_slots(slots: &[Value]) -> EvalResult {
    if slots.len() < 4 {
        return Err(signal(
            LispCondition::WrongNumberOfArguments,
            vec![
                Value::symbol("make-byte-code"),
                Value::fixnum(slots.len() as i64),
            ],
        ));
    }

    make_byte_code_from_parts_with_slots(
        &slots[0],
        &slots[1],
        &slots[2],
        &slots[3],
        slots.get(4),
        slots.get(5),
        slots.len(),
        slots.get(6..).unwrap_or(&[]),
    )
}

fn valid_closure_arglist(value: Value) -> bool {
    value.is_fixnum() || value.is_cons() || value.is_nil()
}

fn valid_bytecode_stack_depth(value: Value) -> bool {
    value.as_fixnum().is_some_and(|n| n >= 0)
}

fn check_interpreted_closure_args(params_value: &Value) -> EvalResult {
    if !params_value.is_nil() && !params_value.is_cons() {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("listp"), *params_value],
        ));
    }
    Ok(Value::NIL)
}

fn check_interpreted_closure_body(body_value: &Value) -> EvalResult {
    if !body_value.is_cons() {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("consp"), *body_value],
        ));
    }
    Ok(Value::NIL)
}

fn make_interpreted_closure_from_gnu_slots(slots: &[Value]) -> EvalResult {
    check_interpreted_closure_args(&slots[0])?;
    check_interpreted_closure_body(&slots[1])?;
    Ok(Value::make_lambda_with_slots(slots.to_vec()))
}

pub(crate) fn closure_from_reader_literal_slots(slots: &[Value]) -> EvalResult {
    if !(3..=6).contains(&slots.len()) || !valid_closure_arglist(slots[0]) {
        return Err(signal(
            LispCondition::InvalidReadSyntax,
            vec![Value::string("Invalid byte-code object")],
        ));
    }

    if slots[1].is_string() {
        if slots.len() <= 3 || !slots[2].is_vector() || !valid_bytecode_stack_depth(slots[3]) {
            return Err(signal(
                LispCondition::InvalidReadSyntax,
                vec![Value::string("Invalid byte-code object")],
            ));
        }
        use crate::emacs_core::bytecode::{BytecodeSlotOrigin, BytecodeString};
        let code = BytecodeString::try_from(slots[1])
            .map_err(|error| error.into_flow(BytecodeSlotOrigin::Reader))?
            .into_unibyte(BytecodeSlotOrigin::Reader)?;
        let normalized;
        let slots = if code.value() != slots[1] {
            normalized = {
                let mut slots = slots.to_vec();
                slots[1] = code.value();
                slots
            };
            normalized.as_slice()
        } else {
            slots
        };
        return make_byte_code_from_slots(slots).map_err(|_| {
            signal(
                LispCondition::InvalidReadSyntax,
                vec![Value::string("Invalid byte-code object")],
            )
        });
    }

    if slots[1].is_cons() && (slots[2].is_cons() || slots[2].is_nil()) {
        return make_interpreted_closure_from_gnu_slots(slots).map_err(|_| {
            signal(
                LispCondition::InvalidReadSyntax,
                vec![Value::string("Invalid byte-code object")],
            )
        });
    }

    Err(signal(
        LispCondition::InvalidReadSyntax,
        vec![Value::string("Invalid byte-code object")],
    ))
}

/// Core logic for constructing a `Value::ByteCode` from GNU-style parts.
/// Used by both `make-byte-code` builtin and `sf_byte_code_literal`.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn make_byte_code_from_parts(
    arglist: &Value,
    bytecode_str: &Value,
    constants_vec: &Value,
    maxdepth: &Value,
    docstring: Option<&Value>,
    interactive: Option<&Value>,
) -> EvalResult {
    let mut closure_slot_count = 4;
    if docstring.is_some() {
        closure_slot_count = 5;
    }
    if interactive.is_some() {
        closure_slot_count = 6;
    }

    make_byte_code_from_parts_with_slots(
        arglist,
        bytecode_str,
        constants_vec,
        maxdepth,
        docstring,
        interactive,
        closure_slot_count,
        &[],
    )
}

/// When a constructed GNU byte-code object turns its byte string into
/// executable instructions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GnuDecodeTiming {
    /// `make-byte-code` and the reader: check the string now and let the
    /// process-wide eager/lazy policy decide when to decode it.
    Deferred,
    /// `byte-code` (GNU bytecode.c:298-320): the object runs once, at once.
    /// Decode a single time, keep the instructions resident, and run them
    /// on the checked driver instead of proving their stack effects first.
    Immediate,
}

/// The function object GNU `Fbyte_code` builds through `Fmake_byte_code`
/// with a nil arglist (bytecode.c:317), for immediate execution.
///
/// GNU hands that object straight to `exec_byte_code`; no Lisp frame or
/// opcode can name it afterwards. It therefore stays an owned value here: its
/// decoded instructions are released when the call returns, as GNU's only
/// cost is the small vector, instead of staying resident until a collection.
pub(crate) fn byte_code_for_immediate_call(
    bytecode_str: &Value,
    constants_vec: &Value,
    maxdepth: &Value,
) -> Result<crate::emacs_core::bytecode::ByteCodeFunction, Flow> {
    build_byte_code_function(
        &Value::NIL,
        bytecode_str,
        constants_vec,
        maxdepth,
        None,
        None,
        4,
        &[],
        GnuDecodeTiming::Immediate,
    )
}

#[allow(clippy::too_many_arguments)] // preserves the observable GNU closure-slot layout
fn make_byte_code_from_parts_with_slots(
    arglist: &Value,
    bytecode_str: &Value,
    constants_vec: &Value,
    maxdepth: &Value,
    docstring: Option<&Value>,
    interactive: Option<&Value>,
    closure_slot_count: usize,
    extra_slots: &[Value],
) -> EvalResult {
    build_byte_code_function(
        arglist,
        bytecode_str,
        constants_vec,
        maxdepth,
        docstring,
        interactive,
        closure_slot_count,
        extra_slots,
        GnuDecodeTiming::Deferred,
    )
    .map(Value::make_bytecode)
}

#[allow(clippy::too_many_arguments)] // preserves the observable GNU closure-slot layout
fn build_byte_code_function(
    arglist: &Value,
    bytecode_str: &Value,
    constants_vec: &Value,
    maxdepth: &Value,
    docstring: Option<&Value>,
    interactive: Option<&Value>,
    closure_slot_count: usize,
    extra_slots: &[Value],
    timing: GnuDecodeTiming,
) -> Result<crate::emacs_core::bytecode::ByteCodeFunction, Flow> {
    use crate::emacs_core::bytecode::ByteCodeFunction;
    use crate::emacs_core::bytecode::chunk::eager_gnu_bytecode;
    use crate::emacs_core::bytecode::decode::{
        decode_gnu_bytecode_with_offset_map, validate_gnu_bytecode,
    };

    use crate::emacs_core::bytecode::function_slots::{BytecodeSlotOrigin, CompiledSlots};
    let slots = CompiledSlots::try_from([*arglist, *bytecode_str, *constants_vec, *maxdepth])
        .map_err(|error| error.into_flow(BytecodeSlotOrigin::Constructor))?;
    let params = slots.params;

    // 2. Copy the raw bytes out of the bytecode string, once.
    // Bytecode strings are unibyte and may contain arbitrary byte values
    // (including non-UTF-8), so we must access the raw bytes directly
    // rather than going through as_str() which requires valid UTF-8.
    let raw_bytes =
        neovm_value::tagged::header::LispByteVec::copy_from_slice(slots.code.as_bytes());
    let _ = bytecode_str.pin_string_immovable();

    // 3. Extract constants from vector
    let mut constants: Vec<Value> = slots.constants.as_slice().to_vec();

    // Reader literals already carry their runtime types. Constants supplied
    // here are literal data; their list/vector shapes never authorize decoding.

    // 4. Check the GNU bytecode. GNU's `Fmake_byte_code` never inspects
    // it; Neomacs executes decoded instructions, so it rejects bytecode it
    // cannot decode here, at construction (a deliberate, memory-safe
    // divergence). Under the default lazy policy the instructions are
    // decoded at first execution (`defer_gnu_decode` below), so only
    // validate: the decoder's own walk and jump checks, the same errors,
    // no instructions built. The eager policy keeps them resident;
    // `NEOVM_MAKE_BYTE_CODE_VALIDATE_ONLY=off` decodes in full and lets
    // `defer_gnu_decode` drop the result, the former behavior (A/B).
    let decode_now = match timing {
        GnuDecodeTiming::Immediate => true,
        GnuDecodeTiming::Deferred => eager_gnu_bytecode() || !make_byte_code_validates_only(),
    };
    let (ops, gnu_byte_offset_map) = if decode_now {
        decode_gnu_bytecode_with_offset_map(&raw_bytes, &mut constants)
            .map(|(ops, offset_map)| (ops, Some(offset_map)))
    } else {
        validate_gnu_bytecode(&raw_bytes).map(|()| (Vec::new(), None))
    }
    .map_err(|e| {
        signal(
            "error",
            vec![Value::string(format!("bytecode decode error: {}", e))],
        )
    })?;

    // Preserve the full nonnegative fixnum depth in every runtime consumer.
    let max_stack = slots.depth;

    // 6. Extract closure slot 4.
    // GNU byte-code objects use this slot for either a docstring or an
    // arbitrary documentation form, notably the oclosure type symbol.
    let (doc, doc_form) = match docstring.copied() {
        Some(v) if v.is_string() => (
            Some(
                v.as_lisp_string()
                    .expect("ValueKind::String must carry LispString payload")
                    .clone(),
            ),
            None,
        ),
        Some(v) if !v.is_nil() => (None, Some(v)),
        _ => (None, None),
    };

    // 7. Build ByteCodeFunction
    let mut bc = unsafe {
        /* SAFETY: ops_sealed may be true only for seal_ops-normalized ops and stack_verified only after verify_stack_effects proved the ops against max_stack and the entry depth */
        ByteCodeFunction::from_parts(
            crate::emacs_core::bytecode::fresh_bytecode_source_id(),
            ops,
            true,
            false,
            constants.into(),
            max_stack,
            params,
            *arglist,
            matches!(arglist.kind(), ValueKind::Fixnum(_)),
            None,
            gnu_byte_offset_map,
            Some(raw_bytes),
            doc,
            doc_form,
            interactive.copied(),
            closure_slot_count,
            extra_slots.to_vec(),
        )
    };
    match timing {
        GnuDecodeTiming::Deferred => {
            bc.defer_gnu_decode();
            if !bc.ops().is_empty() {
                // Eager decode policy kept the instructions resident; prove
                // them now that every shape field is final. (The lazy path
                // proves at decode.)
                bc.refresh_stack_verification();
            }
        }
        // One run of straight-line GNU code costs less on the checked driver
        // than a separate stack-effect proof pass would.
        GnuDecodeTiming::Immediate => {}
    }

    Ok(bc)
}

#[cfg(any(test, feature = "test-support"))]
std::thread_local! {
    static MAKE_BYTE_CODE_VALIDATE_ONLY_TEST_OVERRIDE: std::cell::Cell<Option<bool>> =
        const { std::cell::Cell::new(None) };
}

/// Force `make-byte-code`'s validate-only check on/off on the current
/// thread (tests only).
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn force_make_byte_code_validate_only_for_test(on: bool) {
    MAKE_BYTE_CODE_VALIDATE_ONLY_TEST_OVERRIDE.with(|c| c.set(Some(on)));
}

/// Whether `make-byte-code` only validates GNU bytecode under the lazy
/// decode policy (the default). `NEOVM_MAKE_BYTE_CODE_VALIDATE_ONLY=off`
/// decodes in full and discards the instructions, as before — the
/// single-build A/B.
fn make_byte_code_validates_only() -> bool {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(on) = MAKE_BYTE_CODE_VALIDATE_ONLY_TEST_OVERRIDE.with(|c| c.get()) {
        return on;
    }
    use std::sync::OnceLock;
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        !matches!(
            std::env::var("NEOVM_MAKE_BYTE_CODE_VALIDATE_ONLY")
                .ok()
                .as_deref(),
            Some("0" | "off" | "false" | "no")
        )
    })
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn make_interpreted_closure_from_parts(
    params_value: &Value,
    body_value: &Value,
    env_value: &Value,
    docstring: Option<&Value>,
    interactive: Option<&Value>,
) -> EvalResult {
    let _docstring_value = docstring.copied().unwrap_or(Value::NIL);
    let iform = interactive.copied().unwrap_or(Value::NIL);

    check_interpreted_closure_args(params_value)?;
    check_interpreted_closure_body(body_value)?;
    if list_length(&iform).is_none() {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("listp"), iform],
        ));
    }

    Ok(make_interpreted_closure_from_parts_unchecked(
        params_value,
        body_value,
        env_value,
        docstring,
        interactive,
    ))
}

pub(crate) fn make_interpreted_closure_from_parts_unchecked(
    params_value: &Value,
    body_value: &Value,
    env_value: &Value,
    docstring: Option<&Value>,
    interactive: Option<&Value>,
) -> Value {
    let docstring_value = docstring.copied().unwrap_or(Value::NIL);
    let iform = interactive.copied().unwrap_or(Value::NIL);

    // GNU Emacs (eval.c:535-555): Fmake_interpreted_closure stores the
    // interactive spec in slot 5 of the closure vector.  The vector length is
    // observable: nil IFORM means slot 5 is absent; `(interactive)' and
    // `(interactive nil)' mean slot 5 is present with nil.
    //
    // GNU processes iform by CDR only.  When modes follow the spec,
    // eval.c constructs `(vector SPEC MODES)`, where MODES is the remaining
    // list as one value rather than a sequence of additional vector slots:
    //   nil                                  → no slot
    //   (interactive)                        → nil slot
    //   (interactive SPEC)                   → SPEC
    //   (interactive SPEC MODE1 MODE2 ...)   → [SPEC (MODE1 MODE2 ...)]
    let interactive_spec = if iform.is_nil() {
        None
    } else {
        let ifcdr = iform.cons_cdr();
        if ifcdr.is_nil() {
            Some(Value::NIL)
        } else if ifcdr.cons_cdr().is_nil() {
            Some(ifcdr.cons_car())
        } else {
            Some(Value::vector(vec![ifcdr.cons_car(), ifcdr.cons_cdr()]))
        }
    };

    let mut slots = vec![*params_value, *body_value, *env_value];
    if interactive_spec.is_some() || !docstring_value.is_nil() {
        slots.push(Value::NIL);
        slots.push(docstring_value);
        if let Some(spec) = interactive_spec {
            slots.push(spec);
        }
    }

    Value::make_lambda_with_slots(slots)
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_make_char(args: Vec<Value>, symbol_mode: SymbolMode) -> EvalResult {
    expect_args_range("make-char", &args, 1, 5)?;
    let Some(charset) = args[0].as_symbol_name(symbol_mode) else {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("charsetp"), args[0]],
        ));
    };
    let code1 = match args.get(1) {
        Some(value) => value.as_fixnum().ok_or_else(|| {
            signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("integerp"), *value],
            )
        })?,
        None => default_charset_code(charset).ok_or_else(invalid_make_char_code)?,
    };

    match make_char_code(charset, code1) {
        Some(code) => Ok(Value::fixnum(code as i64)),
        None => Err(invalid_make_char_code()),
    }
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn invalid_make_char_code() -> Flow {
    signal("error", vec![Value::string("Invalid code(s)")])
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn default_charset_code(charset: &str) -> Option<i64> {
    match charset {
        "ascii" => Some(0),
        "latin-iso8859-1" => Some(32),
        "latin-jisx0201" | "katakana-jisx0201" => Some(33),
        _ => None,
    }
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn make_char_code(charset: &str, code1: i64) -> Option<u32> {
    if code1 < 0 {
        return None;
    }
    let code = (code1 as u32) & 0x7f;
    match charset {
        "ascii" => Some(code),
        "latin-iso8859-1" if (32..=127).contains(&code) => Some(0x80 + code),
        "latin-jisx0201" if (33..=126).contains(&code) => Some(match code {
            0x5c => 0x00a5,
            0x7e => 0x203e,
            _ => code,
        }),
        "katakana-jisx0201" if (33..=95).contains(&code) => Some(0xff61 + (code - 33)),
        _ => None,
    }
}

/// `make-closure` (GNU `Fmake_closure`, alloc.c). Registered as a slice
/// builtin: the VM hands it the caller's operand stack without a copy.
#[doc(hidden)]
pub fn builtin_make_closure(args: &[Value]) -> EvalResult {
    // (make-closure PROTOTYPE &rest CLOSURE-VARS)
    if args.is_empty() {
        return Err(signal(
            LispCondition::WrongNumberOfArguments,
            vec![
                Value::symbol("make-closure"),
                Value::fixnum(args.len() as i64),
            ],
        ));
    }

    let prototype = &args[0];
    let closure_vars = &args[1..];

    let proto = prototype.get_bytecode_data().ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("byte-code-function-p"), args[0]],
        )
    })?;

    if let Some(env_val) = proto.env() {
        // NeoVM-compiled: replace first N values in env alist
        let mut new_bc = proto.clone();
        // Ops bytes are unchanged. set_env drops the certificate; restore
        // the seal and recompute the stack proof for the new alist.
        let keep_seal = new_bc.ops_sealed();
        new_bc.set_env(Some(replace_env_alist_values(env_val, closure_vars)));
        if keep_seal {
            /* SAFETY: ops bytes are unchanged. seal_ops already succeeded on this function, and clone copied those ops. set_env only cleared the flag. */
            unsafe { new_bc.mark_ops_sealed() };
            new_bc.refresh_stack_verification();
        }
        return Ok(share_prototype_code(
            *prototype,
            Value::make_bytecode(new_bc),
        ));
    }
    if !make_closure_in_place() {
        return make_closure_by_clone(*prototype, proto, closure_vars);
    }

    // GNU .elc: a fresh constant vector (GNU copies it per call too — the
    // captured prefix is per instance), built in one pass: the captured
    // values, then the prototype's tail.
    let proto_constants = proto.constants().as_slice();
    if closure_vars.len() > proto_constants.len() {
        return Err(signal(
            "error",
            vec![Value::string("Closure vars do not fit in constvec")],
        ));
    }
    let mut constants = Vec::with_capacity(proto_constants.len());
    constants.extend_from_slice(closure_vars);
    constants.extend_from_slice(&proto_constants[closure_vars.len()..]);
    // The instance shares the prototype's tiering state (jit::Runtime);
    // record how many leading constant slots are per-instance so a shared
    // native leaf reads them through the executing callee instead of baking
    // the prototype's `V0..Vn` placeholders — and drop any leaf compiled
    // under a narrower prefix.
    #[cfg(feature = "jit")]
    if let Some(id) = proto.jit_runtime().note_patched_prefix(closure_vars.len()) {
        crate::emacs_core::jit::cache::evict_compiled(id);
    }

    // GNU copies the prototype's slots into the instance, so the two share
    // one code string: create the prototype's now if nothing read it yet.
    let code = prototype
        .bytecode_slot_object(ByteCodeSlotObject::Code)
        .unwrap_or(Value::NIL);
    Ok(Value::make_bytecode_instance(proto, constants.into(), code))
}

/// A `make-closure` instance built outside the in-place writer, given its
/// prototype's code-string object (GNU copies the slot, so the two are `eq`).
fn share_prototype_code(prototype: Value, instance: Value) -> Value {
    if let Some(code) = prototype.bytecode_slot_object(ByteCodeSlotObject::Code)
        && !code.is_nil()
    {
        neovm_value::tagged::mutate::install_bytecode_slot_object(
            instance,
            ByteCodeSlotObject::Code,
            code,
        );
    }
    instance
}

#[cfg(test)]
std::thread_local! {
    static MAKE_CLOSURE_IN_PLACE_TEST_OVERRIDE: std::cell::Cell<Option<bool>> =
        const { std::cell::Cell::new(None) };
}

/// Force `make-closure`'s in-place construction on/off on the current
/// thread (tests only).
#[cfg(test)]
pub(crate) fn force_make_closure_in_place_for_test(on: bool) {
    MAKE_CLOSURE_IN_PLACE_TEST_OVERRIDE.with(|c| c.set(Some(on)));
}

/// Whether `make-closure` builds a GNU instance in place with a one-pass
/// constant pool (the default). `NEOVM_MAKE_CLOSURE_IN_PLACE=off` takes
/// the former path instead ([`make_closure_by_clone`]) — the single-build
/// A/B. Read once; a relaxed byte load per call afterwards.
#[inline(always)]
fn make_closure_in_place() -> bool {
    use std::sync::atomic::{AtomicU8, Ordering};
    // The knob's cached state, in one byte.
    const UNREAD: u8 = 0;
    const OFF: u8 = 1;
    const ON: u8 = 2;
    static STATE: AtomicU8 = AtomicU8::new(UNREAD);
    #[cold]
    #[inline(never)]
    fn read_knob() -> bool {
        let on = !matches!(
            std::env::var("NEOVM_MAKE_CLOSURE_IN_PLACE").ok().as_deref(),
            Some("0" | "off" | "false" | "no")
        );
        STATE.store(if on { ON } else { OFF }, Ordering::Relaxed);
        on
    }
    #[cfg(test)]
    if let Some(on) = MAKE_CLOSURE_IN_PLACE_TEST_OVERRIDE.with(|c| c.get()) {
        return on;
    }
    match STATE.load(Ordering::Relaxed) {
        OFF => false,
        ON => true,
        _ => read_knob(),
    }
}

/// `make-closure` of a GNU prototype the former way, kept for the
/// `NEOVM_MAKE_CLOSURE_IN_PLACE=off` A/B: clone the whole prototype (its
/// constant pool included), patch the captured prefix in the copy, and
/// move the copy into the heap. The patch writes values only.
/// `constants_mut` would drop the seal and replace the shared lazy cell.
#[inline(never)]
fn make_closure_by_clone(
    prototype: Value,
    proto: &crate::emacs_core::bytecode::ByteCodeFunction,
    closure_vars: &[Value],
) -> EvalResult {
    let mut new_bc = proto.clone();
    if closure_vars.len() > new_bc.constants().len() {
        return Err(signal(
            "error",
            vec![Value::string("Closure vars do not fit in constvec")],
        ));
    }
    new_bc.overwrite_constant_prefix(closure_vars);
    #[cfg(feature = "jit")]
    if let Some(id) = new_bc.jit_runtime().note_patched_prefix(closure_vars.len()) {
        crate::emacs_core::jit::cache::evict_compiled(id);
    }
    Ok(share_prototype_code(
        prototype,
        Value::make_bytecode(new_bc),
    ))
}

/// Replace the first N values in a cons alist with closure_vars.
/// Walk env alist and closure_vars in parallel. For the first N entries,
/// create new (sym . new_val) cons pairs. Share the remaining tail unchanged.
fn replace_env_alist_values(env: Value, closure_vars: &[Value]) -> Value {
    if closure_vars.is_empty() {
        return env;
    }

    // Collect alist entries
    let entries = match list_to_vec(&env) {
        Some(v) => v,
        None => return env,
    };

    let mut result_entries = Vec::with_capacity(entries.len());
    for (i, entry) in entries.iter().enumerate() {
        if i < closure_vars.len() {
            // Replace value: get the key from (key . old_val), make (key . new_val)
            let key = match entry.kind() {
                ValueKind::Cons => entry.cons_car(),
                _ => *entry, // shouldn't happen in well-formed alist
            };
            result_entries.push(Value::cons(key, closure_vars[i]));
        } else {
            // Share remaining entries unchanged
            result_entries.push(*entry);
        }
    }

    Value::list(result_entries)
}

#[doc(hidden)]
#[inline]
pub fn builtin_make_finalizer(
    ctx: &mut super::super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    builtin_make_finalizer_slice(ctx, &args)
}

#[doc(hidden)]
pub fn builtin_make_finalizer_slice(
    ctx: &mut super::super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("make-finalizer", &args, 1)?;
    // GNU `Fmake_finalizer` (src/alloc.c) starts with
    // CHECK_TYPE (FUNCTIONP (function), Qfunctionp, function): the argument is
    // checked at CREATION, before the object is allocated.  The later call is
    // `internal_condition_case_1 (call0, ...)`, so a non-function never
    // reaches it.  FUNCTIONP is GNU's full predicate (symbols with function
    // definitions, subrs, closures, raw-nil-type autoloads).
    if !super::types::value_is_function(ctx, args[0]) {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("functionp"), args[0]],
        ));
    }
    Ok(ctx.tagged_heap.alloc_finalizer(args[0]))
}

#[doc(hidden)]
#[inline]
pub fn builtin_make_interpreted_closure(args: Vec<Value>) -> EvalResult {
    builtin_make_interpreted_closure_slice(&args)
}

#[doc(hidden)]
pub fn builtin_make_interpreted_closure_slice(args: &[Value]) -> EvalResult {
    expect_args_range("make-interpreted-closure", &args, 3, 5)?;
    make_interpreted_closure_from_parts(&args[0], &args[1], &args[2], args.get(3), args.get(4))
}

/// Round 3w (plan-3w.md section 7, C1): this World state lives in a
/// thread-local while its World's Baton holder runs, and in the World while
/// it is parked; the Green runtime moves it at each park and resume, so
/// every Lisp thread sees one value, as in GNU. (N-mutator mode needs shared
/// storage instead: a recorded obligation.)
#[cold]
pub(crate) fn world_state_placeholder() -> Box<dyn std::any::Any> {
    Box::new(300_i64)
}

#[cold]
pub(crate) fn swap_world_state(slot: &mut dyn std::any::Any) {
    let slot = slot.downcast_mut::<i64>().expect("carried World state");
    LOSSAGE_SIZE.with(|size| std::mem::swap(&mut *size.borrow_mut(), slot));
}

/// Hold the lossage slot borrowed so a source-carrier swap refuses.
#[cfg(test)]
pub(crate) fn with_source_lossage_reader_for_test<R>(body: impl FnOnce() -> R) -> R {
    LOSSAGE_SIZE.with(|slot| {
        let _reader = slot.borrow();
        body()
    })
}

// ---------------------------------------------------------------------------
// Argument helpers
// ---------------------------------------------------------------------------

fn validate_optional_obarray_arg(args: &[Value]) -> Result<(), Flow> {
    if let Some(obarray) = args.get(1)
        && !obarray.is_nil()
    {
        check_obarray_value(*obarray)?;
    }
    Ok(())
}

fn is_global_obarray_proxy_in_state(
    vars: crate::emacs_core::eval::VariableView<'_>,
    value: &Value,
) -> bool {
    vars.value_by_name_without_buffer(
        neovm_value::symbol::BufferlessAccess::ProcessOrFrameGlobal,
        "obarray",
    )
    .is_some_and(|proxy| proxy.bits() == value.bits())
}

/// (mapatoms FUNCTION &optional OBARRAY) — call FUNCTION with each interned symbol.
#[doc(hidden)]
#[inline]
pub fn builtin_mapatoms(eval: &mut super::eval::Context, args: Vec<Value>) -> EvalResult {
    builtin_mapatoms_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_mapatoms_slice(eval: &mut super::eval::Context, args: &[Value]) -> EvalResult {
    let roots = eval.save_specpdl_roots();
    for arg in args {
        eval.push_specpdl_root(*arg);
    }
    let result = (|| -> EvalResult {
        // Validation can signal before the first callback. Keep it inside
        // the cleanup boundary even when the native call has no trace frame.
        let (func, symbols) = collect_mapatoms_symbols(eval, args)?;
        eval.push_specpdl_root(func);
        // The snapshot contains only immediate `SymId` values. Symbols live in
        // the process-global append-only registry, so they cannot be reclaimed
        // by callback-triggered GC and need no managed-object root slots.
        for sym in symbols {
            eval.apply1(func, sym)?;
        }
        Ok(Value::NIL)
    })();
    eval.restore_specpdl_roots(roots);
    result
}

fn effective_mapatoms_obarray_arg(eval: &super::eval::Context, args: &[Value]) -> Value {
    args.get(1)
        .copied()
        .filter(|value| !value.is_nil())
        .unwrap_or_else(|| current_lisp_obarray_value(eval))
}

pub(crate) fn collect_mapatoms_symbols(
    eval: &super::eval::Context,
    args: &[Value],
) -> Result<(Value, Vec<Value>), Flow> {
    expect_min_args("mapatoms", &args, 1)?;
    expect_max_args("mapatoms", &args, 2)?;
    let func = args[0];
    let effective_obarray = effective_mapatoms_obarray_arg(eval, &args);

    if !is_global_obarray_proxy(eval, &effective_obarray) {
        let custom_obarray = check_obarray_value(effective_obarray)?;
        let all_slots = obarray_buckets(custom_obarray).unwrap_or_default();
        let mut symbols = Vec::new();
        for slot in &all_slots {
            let mut current = *slot;
            loop {
                match current.kind() {
                    ValueKind::Nil => break,
                    ValueKind::Cons => {
                        let car = current.cons_car();
                        let cdr = current.cons_cdr();
                        symbols.push(car);
                        current = cdr;
                    }
                    _ => break,
                }
            }
        }
        return Ok((func, symbols));
    }

    let symbols = global_obarray_symbols_in_bucket_order(eval.obarray(), effective_obarray);
    Ok((func, symbols))
}

/// (unintern NAME OBARRAY) — remove symbol from obarray.
#[doc(hidden)]
#[inline]
pub fn builtin_unintern(eval: &mut super::eval::Context, args: Vec<Value>) -> EvalResult {
    builtin_unintern_slice(eval, &args)
}

#[doc(hidden)]
pub fn builtin_unintern_slice(eval: &mut super::eval::Context, args: &[Value]) -> EvalResult {
    let symbol_mode = eval.symbol_mode();
    // GNU `Sunintern` is `2, 2`: OBARRAY is mandatory (may be nil).
    expect_min_args("unintern", &args, 2)?;
    expect_max_args("unintern", &args, 2)?;
    validate_optional_obarray_arg(&args)?;

    // GNU tests SYMBOLP, which includes nil and t. Keep exact-symbol
    // deletion distinct from name lookup; a namesake in another obarray
    // must never be removed by a symbol argument.
    enum UninternTarget<'a> {
        Symbol(SymId),
        Name(&'a neovm_value::heap_types::LispString),
    }

    let target = if let Some(symbol) = args[0].as_symbol_id(eval.symbol_mode()) {
        UninternTarget::Symbol(symbol)
    } else if let Some(name) = args[0].as_lisp_string() {
        UninternTarget::Name(name)
    } else {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), args[0]],
        ));
    };

    let target_name = match &target {
        UninternTarget::Symbol(id) => neovm_value::intern::resolve_sym_lisp_string(*id),
        UninternTarget::Name(name) => *name,
    };

    // Custom obarray path
    if let Some(custom_obarray) = args
        .get(1)
        .filter(|v| !v.is_nil() && !is_global_obarray_proxy_in_state(eval.variables(), v))
    {
        let custom_obarray = check_obarray_value(*custom_obarray)?;
        let vec_len = obarray_len(custom_obarray).unwrap_or(0);
        if vec_len == 0 {
            return Ok(Value::NIL);
        }
        let bucket_idx = obarray_hash_lisp_string(target_name, vec_len);
        let bucket = obarray_bucket(custom_obarray, bucket_idx).unwrap_or(Value::NIL);

        // GNU oblookup compares a name's character count and bytes and never
        // its multibyte flag (lread.c:4945). The canonical name atom of an
        // ASCII-only spelling is stored unibyte while the query can be
        // multibyte, so LispString equality (which compares the flag) misses a
        // symbol that `intern-soft` -- and GNU -- resolve. Compare the way
        // lookup does.
        let name_query = match &target {
            UninternTarget::Name(name) => Some(neovm_value::intern::SymbolNameQuery::from(*name)),
            UninternTarget::Symbol(_) => None,
        };

        // Walk the bucket chain and rebuild without the matching symbol
        let mut items = Vec::new();
        let mut found = false;
        let mut current = bucket;
        loop {
            match current.kind() {
                ValueKind::Nil => break,
                ValueKind::Cons => {
                    let car = current.cons_car();
                    let cdr = current.cons_cdr();
                    if !found {
                        let should_remove = match &target {
                            UninternTarget::Symbol(target_id) => {
                                car.as_symbol_id(symbol_mode) == Some(*target_id)
                            }
                            UninternTarget::Name(_) => name_query.is_some_and(|query| {
                                car.as_symbol_id(symbol_mode)
                                    .map(neovm_value::intern::resolve_lisp_visible_symbol_name)
                                    .is_some_and(|sym_name| query.matches(sym_name.text()))
                            }),
                        };
                        if should_remove {
                            found = true;
                            current = cdr;
                            continue;
                        }
                    }
                    items.push(car);
                    current = cdr;
                }
                _ => break,
            }
        }

        if found {
            // Rebuild the bucket chain
            let new_bucket = items
                .into_iter()
                .rev()
                .fold(Value::NIL, |acc, sym| Value::cons(sym, acc));
            let _ = set_obarray_bucket(custom_obarray, bucket_idx, new_bucket);
            note_obarray_symbol_removed(custom_obarray);
            return Ok(Value::T);
        }
        return Ok(Value::NIL);
    }

    // Global obarray path
    let removed = match target {
        UninternTarget::Symbol(id) => eval.obarray.unintern_id(id),
        UninternTarget::Name(name) => eval.obarray.unintern_lisp_string(name),
    };
    Ok(if removed { Value::T } else { Value::NIL })
}
