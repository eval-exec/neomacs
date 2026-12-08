//! Divergence tests: quit/error hierarchy.
//!
//! GNU Emacs: `quit` has error-conditions = (quit), NOT inheriting from `error`.
//! Neomacs bug: `quit` is registered as a child of `error`, so error handlers
//! incorrectly catch quit signals.

use crate::common::return_if_neovm_enable_oracle_proptest_not_set;
use crate::common::{assert_ok_eq, eval_oracle_and_neovm};

#[test]
fn oracle_quit_not_caught_by_error_handler() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(condition-case err
    (progn (signal 'quit nil) 'not-reached)
  (error 'error-caught)
  (quit 'quit-caught))"#;
    let expect = expect_test::expect![[r#""OK quit-caught""#]];
    let (oracle, neovm) = crate::common::eval_oracle_and_neovm_expect(form, expect);
    assert_ok_eq("quit-caught", &oracle, &neovm);
}

#[test]
fn oracle_quit_error_conditions_list_excludes_error() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(member 'error (get 'quit 'error-conditions))"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    let (oracle, neovm) = crate::common::eval_oracle_and_neovm_expect(form, expect);
    assert_ok_eq("nil", &oracle, &neovm);
}

#[test]
fn oracle_quit_error_conditions_includes_quit() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(member 'quit (get 'quit 'error-conditions))"#;
    let expect = expect_test::expect![[r#""OK (quit)""#]];
    let (oracle, neovm) = crate::common::eval_oracle_and_neovm_expect(form, expect);
    assert_ok_eq("(quit)", &oracle, &neovm);
}

#[test]
fn oracle_quit_not_matched_by_t_condition() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(condition-case err
    (signal 'quit nil)
  (t (list 'caught-by-t (car err))))"#;
    let expect = expect_test::expect![[r#""OK (caught-by-t quit)""#]];
    let (oracle, neovm) = crate::common::eval_oracle_and_neovm_expect(form, expect);
    assert_ok_eq("(caught-by-t quit)", &oracle, &neovm);
}

#[test]
fn oracle_quit_vs_error_different_handler_branches() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(list
  (condition-case err
      (signal 'error "test")
    (error 'got-error)
    (quit 'got-quit))
  (condition-case err
      (signal 'quit nil)
    (error 'got-error)
    (quit 'got-quit)))"#;
    let expect = expect_test::expect![[r#""OK (got-error got-quit)""#]];
    let (oracle, neovm) = crate::common::eval_oracle_and_neovm_expect(form, expect);
    assert_ok_eq("(got-error got-quit)", &oracle, &neovm);
}

#[test]
fn oracle_minibuffer_quit_hierarchy() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(get 'minibuffer-quit 'error-conditions)"#;
    let expect = expect_test::expect![[r#""OK (minibuffer-quit quit)""#]];
    let (oracle, neovm) = crate::common::eval_oracle_and_neovm_expect(form, expect);
    assert_ok_eq("(minibuffer-quit quit)", &oracle, &neovm);
}

#[test]
fn oracle_minibuffer_quit_not_inheriting_error() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(member 'error (get 'minibuffer-quit 'error-conditions))"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    let (oracle, neovm) = crate::common::eval_oracle_and_neovm_expect(form, expect);
    assert_ok_eq("nil", &oracle, &neovm);
}

/// Step 11 P2a (`#21845`/`#21846`): in GNU Emacs 31.1 (`src/eval.c:1890,4439`,
/// `src/thread.c:105-155`), `Vquit_flag` is global across threads. When a
/// worker sets `(setq quit-flag t)` under its own `(let ((inhibit-quit t)) ...)`
/// and deterministically synchronizes via mutex + condition-variable so Main
/// runs before the worker exits its `let`, Main claims the global `quit-flag`
/// and the worker finishes normally (`(main-quit no-quit)`).
#[test]
fn oracle_cross_thread_quit_flag_set_under_worker_inhibit_quit_claimed_by_main() {
    let form = r#"(progn
  (setq quit-flag nil)
  (let* ((mx (make-mutex))
         (cv (make-condition-variable mx))
         (a-ready nil)
         (m-done nil)
         (a (make-thread
             (lambda ()
               (let ((inhibit-quit t))
                 (with-mutex mx
                   (setq quit-flag t)
                   (setq a-ready t)
                   (condition-notify cv)
                   (while (null m-done) (condition-wait cv))))
               (condition-case nil (progn (dotimes (_ 5) (thread-yield)) 'no-quit)
                 (quit 'spurious-quit)))
             "gr-quit-cv"))
         (m (condition-case nil
                (progn
                  (with-mutex mx
                    (while (null a-ready) (condition-wait cv)))
                  (dotimes (_ 5) (thread-yield))
                  (with-mutex mx (setq m-done t) (condition-notify cv))
                  'main-no-quit)
              (quit
               (with-mutex mx (setq m-done t) (condition-notify cv))
               'main-quit))))
    (list m (thread-join a))))"#;
    let expect = expect_test::expect![[r#""OK (main-quit no-quit)""#]];
    let (oracle, neovm) = crate::common::eval_oracle_and_neovm_expect(form, expect);
    assert_ok_eq("(main-quit no-quit)", &oracle, &neovm);
}
