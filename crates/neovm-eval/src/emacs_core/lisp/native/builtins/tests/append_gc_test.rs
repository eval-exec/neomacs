//! `append` roots only the head of the copy it builds. Every node, and every
//! element a node alone keeps alive, has to survive collections at each later
//! allocation point.
use crate::emacs_core::{Context, format_eval_result};

fn eval_under_gc_stress(form: &str) -> String {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    ev.gc_stress = true;
    let src = format!(
        "(let ((result {form}) (i 0))
           (garbage-collect)
           (while (< i 256) (list i i i) (setq i (1+ i)))
           result)"
    );
    let result = ev.eval_str(&src);
    ev.gc_stress = false;
    format_eval_result(&result)
}

#[test]
fn append_copy_survives_collection_for_every_sequence_type() {
    assert_eq!(
        eval_under_gc_stress(
            "(append (list (cons 1 2) (concat \"a\" \"b\"))
                     nil
                     (vector (cons 3 4) (concat \"c\" \"d\"))
                     \"xy\"
                     (bool-vector t nil)
                     (list (cons 5 6)))"
        ),
        "OK ((1 . 2) \"ab\" (3 . 4) \"cd\" 120 121 t nil (5 . 6))"
    );
}

/// A closure's fresh docstring string is reachable only through the copy.
#[test]
fn append_copy_keeps_bytecode_slots_alive() {
    assert_eq!(
        eval_under_gc_stress(
            "(append (make-byte-code 257 \"\\300\\207\" (vector (cons 7 8)) 2
                                     (concat \"do\" \"c\"))
                     (list 'end))"
        ),
        "OK (257 \"\\300\\207\" [(7 . 8)] 2 \"doc\" end)"
    );
}

#[test]
fn append_errors_leave_later_calls_working() {
    assert_eq!(
        eval_under_gc_stress(
            "(list (condition-case err (append (cons 1 2) nil) (error err))
                   (condition-case err (append (list 1) 5 nil) (error err))
                   (append (list 1 2) 'dotted))"
        ),
        "OK ((wrong-type-argument listp 2) (wrong-type-argument sequencep 5) (1 2 . dotted))"
    );
}
