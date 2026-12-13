//! `quit()` is continuable. `Fsignal` is not (`src/eval.c:1930-1939`,
//! `2055-2060`).

fn fresh() -> crate::emacs_core::eval::Context {
    crate::test_utils::init_test_tracing();
    let mut ctx = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    ctx.setup_thread_locals();
    ctx
}

/// Same form as `debug_on_quit_continue_oracle`, except the watcher's
/// `when` is written as `if`. `when` is a Lisp macro from `subr.el` and is
/// not fbound in the unit runtime (`void-function`). The oracle binary has it.
#[test]
fn debug_on_quit_continue_returns_to_the_caller() {
    let mut ctx = fresh();
    let got = ctx
        .eval_str(
            "(progn \
               (defvar rv-dyn 'outer) \
               (defvar rv-fdyn 'outer) \
               (defvar rv-armed nil) \
               (add-variable-watcher \
                'rv-fdyn \
                (lambda (_s _nv op _w) \
                  (if (and rv-armed (eq op 'let)) \
                      (setq quit-flag t)))) \
               (let ((f (eval '(lambda (rv-fdyn b) b) nil))) \
                 (setq rv-armed t) \
                 (let ((saw nil)) \
                   (let ((debug-on-quit t) \
                         (debugger (lambda (&rest a) \
                                     (setq saw (list (car a) rv-dyn rv-fdyn)) \
                                     nil))) \
                     (let ((ret (condition-case e \
                                    (funcall f 'inner 2) \
                                  ((debug quit) (list 'quit (car e)))))) \
                       (setq quit-flag nil rv-armed nil) \
                       (list ret saw))))))",
        )
        .expect("a continued quit returns to the caller");
    let expected = ctx
        .eval_str("'(2 (error outer inner))")
        .expect("oracle payload");
    assert_eq!(got, expected);
}

/// `(signal 'quit nil)` passes continuable false. The debugger runs because
/// the clause contains `debug`, and its return does not resume the body.
#[test]
fn lisp_signal_of_quit_is_not_continuable() {
    let mut ctx = fresh();
    let got = ctx
        .eval_str(
            "(let ((debug-on-quit t) \
                   (debugger (lambda (&rest _) 'continued))) \
               (condition-case e \
                   (progn (signal 'quit nil) 'after) \
                 ((debug quit) (list 'quit (car e)))))",
        )
        .expect("a non-continuable quit is handled");
    let expected = ctx.eval_str("'(quit quit)").expect("quit list");
    assert_eq!(got, expected);
}

/// Fassq polls, then the symbol is read (`src/eval.c:2592-2594`). The
/// debugger `setq`s during the poll. The value after continue is the new
/// one. A stale capture is `(1 9)`.
#[test]
fn continued_quit_rereads_a_dynamic_symbol() {
    let mut ctx = fresh();
    let got = ctx
        .eval_str(
            "(progn \
               (defvar rv-reread 1) \
               (setq rv-reread 1) \
               (setq debug-on-quit t) \
               (setq debugger (lambda (&rest _) (setq rv-reread 9) nil)) \
               (let ((inhibit-quit t)) \
                 (setq quit-flag t) \
                 (let ((got (eval '(let ((a 0) (b 0)) \
                                      (setq inhibit-quit nil) \
                                      rv-reread) \
                                   t))) \
                   (setq quit-flag nil) \
                   (list got rv-reread))))",
        )
        .expect("dynamic re-read");
    let expected = ctx.eval_str("'(9 9)").expect("nine");
    assert_eq!(got, expected);
}

/// Same re-read for a lexical cell. `rv-lex-saw` is set only by the
/// debugger, so a skipped quit is `(1 nil)` and a stale read is `(1 t)`.
#[test]
fn continued_quit_rereads_a_lexical_symbol() {
    let mut ctx = fresh();
    let got = ctx
        .eval_str(
            "(progn \
               (defvar rv-lex-saw nil) \
               (setq rv-lex-saw nil) \
               (setq debug-on-quit t) \
               (let ((inhibit-quit t)) \
                 (setq quit-flag t) \
                 (let ((got (eval '(let ((c 1) (a 0) (b 0)) \
                                      (setq debugger \
                                            (lambda (&rest _) \
                                              (setq rv-lex-saw t) \
                                              (setq c 9) \
                                              nil)) \
                                      (setq inhibit-quit nil) \
                                      c) \
                                   t))) \
                   (setq quit-flag nil) \
                   (list got rv-lex-saw))))",
        )
        .expect("lexical re-read");
    let expected = ctx.eval_str("'(9 t)").expect("nine");
    assert_eq!(got, expected);
}

/// Quit-flag is set inside the symbol observation, after any caller-side
/// hot check and before the one flag load. The debugger `setq`s `rv-gap`.
/// A continue that kept the pre-poll value would return 1.
#[test]
fn continued_quit_at_the_observation_cannot_keep_the_preread_value() {
    let mut ctx = fresh();
    ctx.eval_str(
        "(progn \
           (defvar rv-gap 1) \
           (setq rv-gap 1) \
           (setq debug-on-quit t) \
           (setq debugger (lambda (&rest _) (setq rv-gap 9) nil)))",
    )
    .expect("arm the debugger before the observation");
    let sym = neovm_value::intern::intern("rv-gap");
    super::poll_due::arm_quit_flag_at_symbol_observation(sym);
    // Lexical `t` makes the body symbol a pure-span poll (Fassq of `a` and
    // `b`). A dynamic `let` with `lexical-binding` nil is `Ready` and never
    // reaches the observation.
    let got = ctx
        .eval_str("(eval '(let ((a 0) (b 0)) rv-gap) t)")
        .expect("observation continue re-reads");
    let expected = ctx.eval_str("9").expect("nine");
    assert_eq!(got, expected);
}
