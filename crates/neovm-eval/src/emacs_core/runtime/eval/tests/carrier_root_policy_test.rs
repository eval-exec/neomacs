//! Neo's documented temporary-root retention policy, independently of GNU's
//! unspecified conservative-stack weak-entry collection timing.

use super::*;
use crate::emacs_core::subr::SubrSpec;

fn lexical_tree_walker() -> Context {
    let mut context = Context::new(crate::test_utils::unit_runtime());
    context.set_itu_mode_for_test(Some(ItuMode::Off));
    context.lexenv = Value::cons(Value::T, Value::NIL);
    context
}

fn carrier_temp_root_count(context: &mut Context) -> EvalResult {
    Ok(Value::fixnum(context.eval_temp_roots.len() as i64))
}

fn peak_carrier_temporary_roots(condition: &str, iterations: usize) -> i64 {
    let mut context = lexical_tree_walker();
    context.register_subr(SubrSpec::fixed0(
        "carrier-temp-root-count",
        carrier_temp_root_count,
    ));
    let condition = condition.replace("LIMIT", &iterations.to_string());
    let result = context
        .eval_str(&format!(
            r#"(progn
  (setq gc-cons-threshold most-positive-fixnum gc-cons-percentage 1000)
  (let ((i 0) (peak 0))
    (while {condition})
    (list i peak)))"#
        ))
        .expect("carrier retention loop");
    assert_eq!(result.cons_car(), Value::fixnum(iterations as i64));
    result
        .cons_cdr()
        .cons_car()
        .as_fixnum()
        .expect("peak root count")
}

fn assert_carrier_temporary_roots_bounded(condition: &str) {
    let short = peak_carrier_temporary_roots(condition, 16);
    let long = peak_carrier_temporary_roots(condition, 512);
    eprintln!("carrier temporary roots: 16 iterations={short}; 512 iterations={long}");
    assert!(
        long <= short + 4,
        "carrier slots prevented sequence compaction: short={short}, long={long}"
    );
}

#[test]
fn source_carrier_and_temporary_roots_stay_bounded_in_loop() {
    assert_carrier_temporary_roots_bounded(
        "(and (< i LIMIT) (let ((c i)) (setq peak (max peak (carrier-temp-root-count))) (setq i (1+ i)) c))",
    );
}

#[test]
fn source_carrier_if_temporary_roots_stay_bounded_in_loop() {
    assert_carrier_temporary_roots_bounded(
        "(if (< i LIMIT) (let ((c i)) (setq peak (max peak (carrier-temp-root-count))) (setq i (1+ i)) c))",
    );
}

#[test]
fn source_carrier_cond_temporary_roots_stay_bounded_in_loop() {
    assert_carrier_temporary_roots_bounded(
        "(cond ((let ((c i)) (setq peak (max peak (carrier-temp-root-count))) (setq i (1+ i)) (< c (1- LIMIT)))))",
    );
}

#[test]
fn source_carrier_cond_body_temporary_roots_stay_bounded_in_loop() {
    assert_carrier_temporary_roots_bounded(
        "(cond ((< i LIMIT) (let ((c i)) (setq peak (max peak (carrier-temp-root-count))) (setq i (1+ i)) c)))",
    );
}

#[test]
fn source_carrier_roots_preserve_previous_let_temporary_run() {
    for fresh in ["(cons 1 2)", "(make-symbol \"retention-key\")"] {
        for following in [
            "nil",
            "(and t)",
            "(or nil)",
            "(cond (t nil))",
            "(if t nil nil)",
            "(prog1 t nil)",
            "(identity nil)",
        ] {
            let mut context = lexical_tree_walker();
            let form = format!(
                r#"(progn
  (setq gc-cons-threshold most-positive-fixnum gc-cons-percentage 1000)
  (setq carrier-retention-table (make-hash-table :test 'eq :weakness 'key))
  (let ((obj {fresh}))
    (puthash obj t carrier-retention-table)
    (setq obj nil))
  {following}
  (garbage-collect)
  (hash-table-count carrier-retention-table))"#
            );
            let result = context.eval_str(&form).expect("root retention program");
            assert_eq!(
                result,
                Value::fixnum(1),
                "a source carrier changed previous let temporary retention: {fresh}, {following}"
            );
        }
    }
}

#[test]
fn staged_let_environment_does_not_keep_body_assignment_after_scope() {
    for fresh in ["(cons 1 2)", "(make-symbol \"staged-env-key\")"] {
        let mut context = lexical_tree_walker();
        let form = format!(
            r#"(progn
  (setq gc-cons-threshold most-positive-fixnum gc-cons-percentage 1000)
  (setq carrier-staged-env-table (make-hash-table :test 'eq :weakness 'key))
  (let ((obj nil))
    (setq obj {fresh})
    (puthash obj t carrier-staged-env-table)
    nil)
  (identity nil)
  (garbage-collect)
  (hash-table-count carrier-staged-env-table))"#
        );
        let result = context.eval_str(&form).expect("staged environment program");
        assert_eq!(
            result,
            Value::fixnum(0),
            "a compiler temporary kept the lexical environment after scope: {fresh}"
        );
    }
}
