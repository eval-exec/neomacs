//! Backtrace frames of speculated calls, re-homed whole (jitcall BOOT-FULL
//! batch 4); the origin module doc is retained below.
use crate::emacs_core::eval::Context;
use crate::emacs_core::print::print_value;

/// A chain of compiled callers over every frame shape the speculated path
/// pushes (one, two and three arguments), warmed until every caller runs
/// natively, with a callee that walks the backtrace.
const CHAIN: &str = r#"(progn
  (defvar neovm--fr-seen nil)
  (defun neovm--fr-show ()
    (let (fs)
      (mapbacktrace
       (lambda (_evald f args _flags)
         (unless (eq f 'mapbacktrace)
           (push (list (if (symbolp f) f (type-of f)) args) fs))))
      (setq neovm--fr-seen (nreverse fs))
      (list (backtrace-frame 0 'neovm--fr-show) (backtrace-frame 1 'neovm--fr-show))))
  (defun neovm--fr-inner (x) (if (eq x 'show) (neovm--fr-show) (+ x 1)))
  (defun neovm--fr-outer (x y) (if y (neovm--fr-inner x) 0))
  (defun neovm--fr-mid3 (a b c) (list (neovm--fr-inner a) b c))
  (defun neovm--fr-top (x) (neovm--fr-mid3 x 1 2))
  (dolist (f '(neovm--fr-show neovm--fr-inner neovm--fr-outer neovm--fr-mid3 neovm--fr-top))
    (byte-compile f))
  (dotimes (i 6000) (neovm--fr-outer i 1) (neovm--fr-top i)))"#;

/// The innermost frames `neovm--fr-show` saw, and what `backtrace-frame`
/// answered from inside it.
fn observe(ev: &mut Context, call: &str) -> (String, String) {
    let spec_calls = neovm_eval::test_support::spec_call_count_for_test();
    let frames = ev.eval_str(call).expect("runs");
    assert!(
        neovm_eval::test_support::spec_call_count_for_test() > spec_calls,
        "the chain ran through speculated calls"
    );
    let seen = ev
        .eval_str("(seq-take neovm--fr-seen 3)")
        .expect("frames recorded");
    (
        print_value(&seen).into_lisp_text(),
        print_value(&frames).into_lisp_text(),
    )
}

#[test]
fn speculated_calls_record_the_called_symbol_in_their_frames() {
    crate::test_utils::init_test_tracing();
    // Native frame engagement, not the profitability threshold, is observed.
    neovm_eval::test_support::authority::force_profit_gate_for_test(false);
    let mut ev = crate::test_utils::runtime_startup_context();
    neovm_eval::test_support::authority::eval_fixture_program(&mut ev, CHAIN)
        .expect("chain defined and warmed");
    let (seen, frames) = observe(&mut ev, "(neovm--fr-outer 'show 7)");
    assert_eq!(
        seen, "((neovm--fr-show nil) (neovm--fr-inner (show)) (neovm--fr-outer (show 7)))",
        "one- and two-argument frames name their symbols"
    );
    assert_eq!(
        frames, "((t neovm--fr-show) (t neovm--fr-inner show))",
        "backtrace-frame finds the callee by symbol and shows the caller's symbol"
    );
    let (seen, _) = observe(&mut ev, "(neovm--fr-top 'show)");
    assert_eq!(
        seen, "((neovm--fr-show nil) (neovm--fr-inner (show)) (neovm--fr-mid3 (show 1 2)))",
        "a three-argument frame names its symbol"
    );
}

/// A compiled activation whose symbol is redefined under it keeps its
/// object: the frames record only the symbol, so the redefinition pins what
/// the cell held while a frame records the symbol, and a collection inside
/// the activation must not free it. Observed through a weak table, as GNU
/// would show it (its bytecode frames hold `fp->fun`); once the activations
/// are gone, the next collection lets it go.
#[test]
fn a_running_function_outlives_its_redefinition_and_a_collection() {
    crate::test_utils::init_test_tracing();
    neovm_eval::test_support::authority::force_profit_gate_for_test(false);
    let mut ev = crate::test_utils::runtime_startup_context();
    neovm_eval::test_support::authority::eval_fixture_program(
        &mut ev,
        r#"(progn
  (defvar neovm--pin-tab (make-hash-table :test 'eq :weakness 'key))
  (defvar neovm--pin-armed nil)
  (defvar neovm--pin-during nil)
  (fset 'neovm--pin-f
        (byte-compile
         (lambda (n)
           (if (= n 0)
               (if neovm--pin-armed
                   (progn
                     (fset 'neovm--pin-f #'ignore)
                     (garbage-collect)
                     (setq neovm--pin-during (hash-table-count neovm--pin-tab))
                     0)
                 0)
             (1+ (neovm--pin-f (1- n)))))))
  (fset 'neovm--pin-g (byte-compile (lambda (n) (neovm--pin-f n))))
  (dotimes (_ 6000) (neovm--pin-g 3)))"#,
    )
    .expect("defined and warmed");
    ev.eval_str("(puthash (symbol-function 'neovm--pin-f) t neovm--pin-tab)")
        .expect("weakly held");
    let spec_calls = neovm_eval::test_support::spec_call_count_for_test();
    let result = ev
        .eval_str("(let ((neovm--pin-armed t)) (neovm--pin-g 3))")
        .expect("runs");
    assert!(
        neovm_eval::test_support::spec_call_count_for_test() > spec_calls,
        "the recursion ran through speculated calls"
    );
    assert_eq!(
        print_value(&result).into_lisp_text(),
        "3",
        "the old definition finished"
    );
    let during = ev.eval_str("neovm--pin-during").expect("recorded");
    assert_eq!(
        print_value(&during).into_lisp_text(),
        "1",
        "the running definition survived the collection under it"
    );
    assert!(
        neovm_eval::test_support::redefined_pins_present_for_test(),
        "the redefinition pinned the old definition"
    );
    let after = ev
        .eval_str("(progn (garbage-collect) (hash-table-count neovm--pin-tab))")
        .expect("collects");
    assert_eq!(
        print_value(&after).into_lisp_text(),
        "0",
        "with no frame left, the old definition is collectable"
    );
    assert!(
        !neovm_eval::test_support::redefined_pins_present_for_test(),
        "and its pin is gone"
    );
}

/// An armed site whose callee's leaf declines the call -- here an arity the
/// callee rejects -- runs the armed callee through the strict path without
/// resolving the symbol again, and the frame it signals from records the
/// called symbol with the call's arguments: GNU's `Bcall` records it before
/// `setup_frame` checks the arity (src/bytecode.c:795, :539).
#[test]
fn an_armed_call_the_leaf_declines_records_the_symbol_in_its_frame() {
    crate::test_utils::init_test_tracing();
    neovm_eval::test_support::authority::force_profit_gate_for_test(false);
    let mut ev = crate::test_utils::runtime_startup_context();
    neovm_eval::test_support::authority::eval_fixture_program(
        &mut ev,
        r#"(progn
  (defvar neovm--decl-seen nil)
  (defun neovm--decl-one (x) (if x x 0))
  (defun neovm--decl-caller (x y)
    (if y (with-no-warnings (neovm--decl-one x y)) (neovm--decl-one x)))
  (byte-compile 'neovm--decl-one)
  (byte-compile 'neovm--decl-caller)
  (dotimes (i 6000) (neovm--decl-caller i nil)))"#,
    )
    .expect("defined and warmed");
    let spec_calls = neovm_eval::test_support::spec_call_count_for_test();
    let result = ev
        .eval_str(
            r#"(condition-case err
       (handler-bind
           ((wrong-number-of-arguments
             (lambda (_err)
               (let (fs)
                 (mapbacktrace
                  (lambda (_evald f args _flags)
                    (when (and (symbolp f)
                               (string-prefix-p "neovm--decl-" (symbol-name f)))
                      (push (list f args) fs))))
                 (setq neovm--decl-seen (nreverse fs))))))
         (neovm--decl-caller 1 2))
     (error (car err)))"#,
        )
        .expect("runs");
    assert!(
        neovm_eval::test_support::spec_call_count_for_test() > spec_calls,
        "the call ran through the speculated site"
    );
    assert_eq!(
        print_value(&result).into_lisp_text(),
        "wrong-number-of-arguments"
    );
    let seen = ev.eval_str("neovm--decl-seen").expect("recorded");
    assert_eq!(
        print_value(&seen).into_lisp_text(),
        "((neovm--decl-one (1 2)) (neovm--decl-caller (1 2)))"
    );
}
