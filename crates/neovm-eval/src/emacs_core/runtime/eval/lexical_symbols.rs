//! GNU's positioned-symbol lexical-environment comparisons.
//!
//! `eval_sub` and `lexbound_p` use `Fassq` (eval.c:2593, 800), and
//! `let`/`let*` use `Fmemq` for local special declarations (1184, 1110).
//! These scans are selected only while positioned symbols are transparent;
//! the ordinary scans and their caches keep their existing representation.

use neovm_value::intern::SymId;
use neovm_value::tagged::SymbolMode;
use neovm_value::value::Value;

pub(super) fn assq(lexenv: Value, symbol: SymId) -> Option<Value> {
    assq_indexed(lexenv, symbol).0
}

/// [`assq`] with the walked cell count, for GNU's `FOR_EACH_TAIL` quit
/// cadence (see `neovm_value::value::gnu_assq_quit_polls`).
pub(super) fn assq_indexed(lexenv: Value, symbol: SymId) -> (Option<Value>, usize) {
    let mut tail = lexenv;
    let mut examined = 0usize;
    while tail.is_cons() {
        let entry = tail.cons_car();
        if entry.is_cons() && entry.cons_car().as_symbol_id(SymbolMode::Positioned) == Some(symbol)
        {
            return (Some(entry), examined + 1);
        }
        tail = tail.cons_cdr();
        examined += 1;
    }
    (None, examined)
}

pub(super) fn declares_special(lexenv: Value, symbol: SymId) -> bool {
    let mut tail = lexenv;
    while tail.is_cons() {
        if tail.cons_car().as_symbol_id(SymbolMode::Positioned) == Some(symbol) {
            return true;
        }
        tail = tail.cons_cdr();
    }
    false
}
