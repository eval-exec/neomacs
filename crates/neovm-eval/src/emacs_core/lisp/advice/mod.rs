//! Variable watchers for the Elisp VM.
//!
//! Provides callbacks invoked when a watched variable changes
//! (like Emacs `add-variable-watcher` / `remove-variable-watcher`).

use neovm_value::error::{LispCondition, expect_args, signal};
use neovm_value::intern::intern;
use rustc_hash::FxHashMap;

use neovm_value::gc_trace::GcTrace;
use neovm_value::intern::SymId;
use neovm_value::tagged::SymbolMode;
use neovm_value::value::{Value, equal_value_swp};

// ---------------------------------------------------------------------------
// Variable watcher system
// ---------------------------------------------------------------------------

/// A single variable watcher callback.
#[derive(Clone, Debug)]
pub(crate) struct VariableWatcher {
    /// The callback function to invoke on variable change.
    pub callback: Value,
}

/// Registry of variable watchers.
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) struct VariableWatcherList {
    /// Map from resolved variable symbol → list of watcher callbacks.
    /// FxHashMap (not the default SipHash): `has_watchers` is queried on every
    /// variable set/bind/unbind, and SymId keys hash far cheaper under FxHash.
    watchers: FxHashMap<SymId, Vec<VariableWatcher>>,
}

impl VariableWatcherList {
    pub fn new() -> Self {
        Self {
            watchers: FxHashMap::default(),
        }
    }

    /// Add a watcher callback for a variable.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn add_watcher(&mut self, var_id: SymId, callback: Value, symbol_mode: SymbolMode) {
        let entry = self.watchers.entry(var_id).or_default();
        // Don't add duplicate watchers.
        let already_exists = entry.iter().any(|w| {
            equal_value_swp(
                &w.callback,
                &callback,
                0,
                symbol_mode == SymbolMode::Positioned,
            )
        });
        if !already_exists {
            entry.push(VariableWatcher { callback });
        }
    }

    /// Remove a watcher callback for a variable.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn remove_watcher(
        &mut self,
        var_id: SymId,
        callback: &Value,
        symbol_mode: SymbolMode,
    ) {
        if let Some(list) = self.watchers.get_mut(&var_id) {
            list.retain(|w| {
                !equal_value_swp(
                    &w.callback,
                    callback,
                    0,
                    symbol_mode == SymbolMode::Positioned,
                )
            });
            if list.is_empty() {
                self.watchers.remove(&var_id);
            }
        }
    }

    /// Remove all watcher callbacks for a variable.
    pub(crate) fn clear_watchers(&mut self, var_id: SymId) {
        self.watchers.remove(&var_id);
    }

    /// Check if a variable has any watchers.
    pub fn has_watchers(&self, var_id: SymId) -> bool {
        // Fast path: when nothing has called add-variable-watcher (the common
        // case, especially during loading) the map is empty, so skip hashing the
        // key entirely. `remove_watcher` deletes emptied entries, so an empty map
        // genuinely means "no watchers anywhere". This runs on every variable
        // write via run_variable_watchers_by_id_with_where.
        if self.watchers.is_empty() {
            return false;
        }
        self.watchers
            .get(&var_id)
            .is_some_and(|list| !list.is_empty())
    }

    /// Return registered watcher callbacks for a variable in insertion order.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn get_watchers(&self, var_id: SymId) -> Vec<Value> {
        self.watchers
            .get(&var_id)
            .map(|list| list.iter().map(|watcher| watcher.callback).collect())
            .unwrap_or_default()
    }

    /// Build a list of (callback, args) pairs to invoke for a variable change.
    ///
    /// Returns a Vec of (callback_value, argument_list) that the evaluator
    /// should call. The caller is responsible for actually invoking them
    /// (to avoid borrow issues with the evaluator).
    ///
    /// Each callback receives: (SYMBOL NEWVAL OPERATION WHERE)
    /// - SYMBOL: the variable name
    /// - NEWVAL: the new value
    /// - OPERATION: one of "set", "let", "unlet", "makunbound", "defvaralias"
    /// - WHERE: location designator (`nil` for global, buffer for buffer-local)
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn notify_watchers(
        &self,
        var_id: SymId,
        new_val: &Value,
        _old_val: &Value,
        operation: &str,
        where_val: &Value,
    ) -> Vec<(Value, Vec<Value>)> {
        let mut calls = Vec::new();
        if let Some(list) = self.watchers.get(&var_id) {
            for watcher in list {
                let args = vec![
                    Value::from_sym_id(var_id),
                    *new_val,
                    Value::from_sym_id(intern(operation)),
                    *where_val,
                ];
                calls.push((watcher.callback, args));
            }
        }
        calls
    }

    // pdump accessors
    #[doc(hidden)]
    pub(crate) fn dump_watchers(&self) -> &FxHashMap<SymId, Vec<VariableWatcher>> {
        &self.watchers
    }
    #[doc(hidden)]
    pub(crate) fn from_dump(watchers: FxHashMap<SymId, Vec<VariableWatcher>>) -> Self {
        Self { watchers }
    }
}

impl Default for VariableWatcherList {
    fn default() -> Self {
        Self::new()
    }
}

impl GcTrace for VariableWatcherList {
    fn trace_roots(&self, roots: &mut Vec<Value>) {
        for watcher_list in self.watchers.values() {
            for watcher in watcher_list {
                roots.push(watcher.callback);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Builtin functions (eval-dependent)
// ---------------------------------------------------------------------------

use neovm_value::error::EvalResult;

/// `(add-variable-watcher SYMBOL WATCH-FUNCTION)`
///
/// Arrange to call WATCH-FUNCTION when SYMBOL is set.
#[doc(hidden)]
pub fn builtin_add_variable_watcher(eval: &mut super::eval::Context, args: &[Value]) -> EvalResult {
    expect_args("add-variable-watcher", &args, 2)?;

    let symbol = super::builtins::symbols::expect_symbol_id(&args[0], eval.symbol_mode())?;
    let resolved =
        super::builtins::symbols::resolve_variable_alias_id_in_obarray(&eval.obarray, symbol)?;
    // GNU `set_symbol_trapped_write` (`src/data.c:1837-1838`): trapping writes
    // to a constant symbol (`nil`, `t`, keywords) signals `trapping-constant`.
    if eval.obarray.is_constant_id(resolved) {
        return Err(signal(
            LispCondition::TrappingConstant,
            vec![Value::from_sym_id(resolved)],
        ));
    }
    let callback = args[1];

    let symbol_mode = eval.symbol_mode();
    eval.watchers.add_watcher(resolved, callback, symbol_mode);
    // GNU `Fadd_variable_watcher` (`src/data.c:1878-1881`) stores the watcher
    // list on the resolved symbol's `watchers` property.
    let watchers_val = Value::list(eval.watchers.get_watchers(resolved));
    let _ = eval
        .obarray
        .put_property_id(resolved, intern("watchers"), watchers_val);
    eval.obarray.note_watchers_changed(resolved, true);
    Ok(Value::NIL)
}

/// `(remove-variable-watcher SYMBOL WATCH-FUNCTION)`
///
/// Remove WATCH-FUNCTION from the watchers of SYMBOL.
#[doc(hidden)]
pub fn builtin_remove_variable_watcher(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("remove-variable-watcher", &args, 2)?;

    let symbol = super::builtins::symbols::expect_symbol_id(&args[0], eval.symbol_mode())?;
    let resolved =
        super::builtins::symbols::resolve_variable_alias_id_in_obarray(&eval.obarray, symbol)?;
    let callback = args[1];

    let symbol_mode = eval.symbol_mode();
    eval.watchers
        .remove_watcher(resolved, &callback, symbol_mode);
    let still_watched = eval.watchers.has_watchers(resolved);
    // GNU `Fremove_variable_watcher` (`src/data.c:1895-1899`): when no watchers
    // remain, calls `set_symbol_trapped_write (symbol, SYMBOL_UNTRAPPED_WRITE)`,
    // which signals `trapping-constant` for constant symbols.
    if !still_watched && eval.obarray.is_constant_id(resolved) {
        return Err(signal(
            LispCondition::TrappingConstant,
            vec![Value::from_sym_id(resolved)],
        ));
    }
    let watchers_val = Value::list(eval.watchers.get_watchers(resolved));
    let _ = eval
        .obarray
        .put_property_id(resolved, intern("watchers"), watchers_val);
    eval.obarray.note_watchers_changed(resolved, still_watched);
    Ok(Value::NIL)
}

/// `(get-variable-watchers SYMBOL)`
///
/// Return a list of watcher callbacks registered for SYMBOL.
#[doc(hidden)]
pub fn builtin_get_variable_watchers(
    eval: &mut super::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("get-variable-watchers", &args, 1)?;

    // GNU `Fget_variable_watchers` (`src/data.c:1909-1911`) checks
    // `SYMBOL_TRAPPED_WRITE_P (symbol)` first, so non-symbols return nil.
    let Some(symbol) = args[0].as_symbol_id(eval.symbol_mode()) else {
        return Ok(Value::NIL);
    };
    let resolved =
        super::builtins::symbols::resolve_variable_alias_id_in_obarray(&eval.obarray, symbol)?;
    Ok(Value::list(eval.watchers.get_watchers(resolved)))
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------
