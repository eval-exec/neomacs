//! Regression tests for pruning stripped transient features from `load-history`
//! during final-dump runtime surface normalization.

use std::collections::BTreeSet;

use super::{collect_runtime_referenced_symbol_names, prune_stripped_features_from_load_history};
use crate::emacs_core::eval::Context;
use neovm_value::value::Value;

#[test]
fn prune_stripped_features_removes_transient_load_history_entries_and_symbol_refs() {
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let rx_entry = Value::list(vec![
        Value::string("/lisp/emacs-lisp/rx.elc"),
        Value::cons(Value::symbol("defun"), Value::symbol("rx--private-helper")),
        Value::cons(Value::symbol("provide"), Value::symbol("rx")),
    ]);
    let consumer_entry = Value::list(vec![
        Value::string("/lisp/consumer.elc"),
        Value::cons(Value::symbol("require"), Value::symbol("rx")),
        Value::cons(
            Value::symbol("defun"),
            Value::symbol("consumer-kept-helper"),
        ),
    ]);
    let subr_entry = Value::list(vec![
        Value::string("/lisp/subr.elc"),
        Value::cons(Value::symbol("defun"), Value::symbol("subr-kept-helper")),
        Value::cons(Value::symbol("provide"), Value::symbol("subr")),
    ]);
    eval.set_variable(
        "load-history",
        Value::list(vec![consumer_entry, rx_entry, subr_entry]),
    );

    let before = collect_runtime_referenced_symbol_names(&eval);
    assert!(before.contains("rx--private-helper"));
    assert!(before.contains("consumer-kept-helper"));
    assert!(before.contains("subr-kept-helper"));

    let stripped = BTreeSet::from(["rx".to_string()]);
    prune_stripped_features_from_load_history(&mut eval, &stripped);

    let after = collect_runtime_referenced_symbol_names(&eval);
    assert!(
        !after.contains("rx--private-helper"),
        "stripped feature's load-history entry must not keep its internal symbols referenced"
    );
    assert!(
        after.contains("consumer-kept-helper"),
        "entries that merely require a stripped feature must stay intact"
    );
    assert!(
        after.contains("subr-kept-helper"),
        "unrelated preloaded load-history entries must stay intact"
    );
    let history = eval
        .builtin_var_value_by_name("load-history")
        .expect("load-history stays bound");
    assert!(history.is_cons());
    assert_eq!(
        history.cons_car().cons_car().as_utf8_str(),
        Some("/lisp/consumer.elc"),
        "relative order of kept entries must be preserved"
    );
    let second = history.cons_cdr();
    assert!(second.is_cons());
    assert_eq!(
        second.cons_car().cons_car().as_utf8_str(),
        Some("/lisp/subr.elc")
    );
    assert!(second.cons_cdr().is_nil());
}

#[test]
fn prune_stripped_features_handles_improper_and_non_cons_load_history() {
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let stripped = BTreeSet::from(["rx".to_string()]);

    eval.set_variable("load-history", Value::NIL);
    prune_stripped_features_from_load_history(&mut eval, &stripped);
    assert_eq!(
        eval.builtin_var_value_by_name("load-history"),
        Some(Value::NIL)
    );

    // Improper entry and improper outer list must not panic.
    let malformed_entry = Value::cons(
        Value::string("/lisp/malformed.elc"),
        Value::cons(
            Value::cons(Value::symbol("provide"), Value::fixnum(42)),
            Value::fixnum(99),
        ),
    );
    eval.set_variable(
        "load-history",
        Value::cons(malformed_entry, Value::fixnum(7)),
    );
    prune_stripped_features_from_load_history(&mut eval, &stripped);
    assert!(
        eval.builtin_var_value_by_name("load-history")
            .unwrap()
            .is_cons()
    );
}
