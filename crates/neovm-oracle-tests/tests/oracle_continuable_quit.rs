//! Continuable `quit()` against GNU Emacs 31.1 (`src/eval.c:1934`, `2055-2060`).
//!
//! The forms below were printed by the attested oracle binary before the
//! expectations were locked.
use crate::common;

/// `quit()` is continuable. The debugger returns nil and the call returns 2.
/// One debugger entry: `num_nonmacro_input_events` does not advance in batch,
/// and the watcher fires on the formal's `let`.
#[test]
fn debug_on_quit_continue_oracle() {
    common::return_if_neovm_enable_oracle_proptest_not_set!();
    let form = r#"(progn
  (defvar rv-dyn 'outer)
  (defvar rv-fdyn 'outer)
  (defvar rv-armed nil)
  (add-variable-watcher
   'rv-fdyn
   (lambda (_s _nv op _w)
     (when (and rv-armed (eq op 'let))
       (setq quit-flag t))))
  (let ((f (eval '(lambda (rv-fdyn b) b) nil)))
    (setq rv-armed t)
    (let ((saw nil))
      (let ((debug-on-quit t)
            (debugger (lambda (&rest a)
                        (setq saw (list (car a) rv-dyn rv-fdyn))
                        nil)))
        (let ((ret (condition-case e
                       (funcall f 'inner 2)
                     ((debug quit) (list 'quit (car e))))))
          (setq quit-flag nil rv-armed nil)
          (list ret saw))))))"#;
    let expected = expect_test::expect![[r#""OK (2 (error outer inner))""#]];
    common::assert_oracle_parity_expect(form, expected);
}

/// `inhibit-quit` defers the quit and leaves `quit-flag` set
/// (`src/eval.c:1886-1894`). The next poll after the binding drops signals.
#[test]
fn inhibit_quit_defers_until_the_next_poll_oracle() {
    common::return_if_neovm_enable_oracle_proptest_not_set!();
    let form = r#"(let ((during nil))
  (condition-case e
      (progn
        (let ((inhibit-quit t))
          (setq quit-flag t)
          (setq during
                (list inhibit-quit quit-flag
                      (progn (eval '(ignore nil) t) 'ran))))
        (eval '(ignore nil) t)
        'ran-after)
    (quit (list during 'quit-after (car e)))))"#;
    let expected = expect_test::expect![[r#""OK ((t t ran) quit-after quit)""#]];
    common::assert_oracle_parity_expect(form, expected);
}

/// `with-local-quit` (`lisp/subr.el:5525-5540`).
#[test]
fn with_local_quit_escapes_or_stays_held_oracle() {
    common::return_if_neovm_enable_oracle_proptest_not_set!();
    let form = r#"(progn
  (setq quit-flag nil)
  (let ((escaped
         (let ((ret
                (condition-case e
                    (list 'outer
                          (with-local-quit
                            (setq quit-flag t)
                            (eval '(ignore nil) t)
                            'body))
                  (quit (list 'escaped (car e))))))
           (setq quit-flag nil)
           (list ret quit-flag))))
    (let ((held
           (let ((inhibit-quit t))
             (let ((ret
                    (list
                     (with-local-quit
                       (setq quit-flag t)
                       (eval '(ignore nil) t)
                       'body)
                     quit-flag)))
               (setq quit-flag nil)
               ret))))
      (list escaped held))))"#;
    let expected = expect_test::expect![[r#""OK (((escaped quit) nil) (nil t))""#]];
    common::assert_oracle_parity_expect(form, expected);
}

/// A continued quit re-reads the dynamic symbol after the Fassq polls
/// (`src/eval.c:2591-2594`). A stale capture is `(1 9)`.
#[test]
fn continued_quit_rereads_dynamic_symbol_oracle() {
    common::return_if_neovm_enable_oracle_proptest_not_set!();
    let form = r#"(progn
  (defvar rv-reread 1)
  (setq rv-reread 1)
  (setq debug-on-quit t)
  (setq debugger (lambda (&rest _) (setq rv-reread 9) nil))
  (let ((inhibit-quit t))
    (setq quit-flag t)
    (let ((got (eval '(let ((a 0) (b 0))
                        (setq inhibit-quit nil)
                        rv-reread)
                     t)))
      (setq quit-flag nil)
      (list got rv-reread))))"#;
    let expected = expect_test::expect![[r#""OK (9 9)""#]];
    common::assert_oracle_parity_expect(form, expected);
}

/// A continued quit re-reads the lexical cell. The debugger closes over `c`.
/// `rv-lex-saw` distinguishes a skipped quit (`(1 nil)`) from a stale read
/// (`(1 t)`).
#[test]
fn continued_quit_rereads_lexical_symbol_oracle() {
    common::return_if_neovm_enable_oracle_proptest_not_set!();
    let form = r#"(progn
  (defvar rv-lex-saw nil)
  (setq rv-lex-saw nil)
  (setq debug-on-quit t)
  (let ((inhibit-quit t))
    (setq quit-flag t)
    (let ((got
           (eval '(let ((c 1) (a 0) (b 0))
                    (setq debugger
                          (lambda (&rest _)
                            (setq rv-lex-saw t)
                            (setq c 9)
                            nil))
                    (setq inhibit-quit nil)
                    c)
                 t)))
      (setq quit-flag nil)
      (list got rv-lex-saw))))"#;
    let expected = expect_test::expect![[r#""OK (9 t)""#]];
    common::assert_oracle_parity_expect(form, expected);
}

/// `probably_quit` inhibits collection (`src/eval.c:1886-1894`). Both the
/// debugger and `signal-hook-function` see `(garbage-collect)` return nil,
/// then the continued quit lets `(identity 1)` return 1.
#[test]
fn garbage_collect_during_continued_quit_oracle() {
    common::return_if_neovm_enable_oracle_proptest_not_set!();
    let form = r#"(progn
  (setq debug-on-quit t)
  (setq debugger (lambda (&rest _) (setq r1 (garbage-collect)) nil))
  (setq signal-hook-function (lambda (&rest _) (setq r2 (garbage-collect))))
  (setq r1 'unset r2 'unset)
  (setq quit-flag t)
  (let ((ret (condition-case e
                 (identity 1)
               (quit (list 'quit (car e))))))
    (list r1 r2 ret)))"#;
    let expected = expect_test::expect![[r#""OK (nil nil 1)""#]];
    common::assert_oracle_parity_expect(form, expected);
}
