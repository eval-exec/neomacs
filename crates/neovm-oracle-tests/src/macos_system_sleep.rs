//! Sleep blocking on macOS (`src/nsfns.m:3907-3990`). It needs no window.

use super::common::{assert_oracle_parity_expect, assert_oracle_parity_with_env_expect};
use expect_test::expect;

/// An environment override makes the harness start a new process. Foundation
/// aborts in the harness's shared process, which forks without `exec`.
const FRESH_PROCESS: &[(&str, &str)] = &[("NEOVM_TEST_FRESH_PROCESS", "1")];

#[test]
fn functions_have_gnu_arities() {
    assert_oracle_parity_expect(
        r#"(mapcar (lambda (f) (list f (func-arity f) (commandp f)))
                   '(ns-block-system-sleep ns-unblock-system-sleep))"#,
        expect![[
            r#""OK ((ns-block-system-sleep (2 . 2) nil) (ns-unblock-system-sleep (1 . 1) nil))""#
        ]],
    );
}

/// Sleep blocks need no window, so they work in batch.
#[test]
fn system_sleep_blocks_are_numbered_and_end_once() {
    assert_oracle_parity_with_env_expect(
        r#"(let* ((first (ns-block-system-sleep nil nil))
                  (second (ns-block-system-sleep "reason" t)))
             (list first second
                   (ns-unblock-system-sleep first)
                   (ns-unblock-system-sleep first)
                   (ns-unblock-system-sleep second)
                   (ns-unblock-system-sleep 1000)
                   (condition-case e (ns-block-system-sleep 5 nil) (error e))
                   (condition-case e (ns-unblock-system-sleep -1) (error e))
                   (condition-case e (ns-unblock-system-sleep nil) (error e))))"#,
        FRESH_PROCESS,
        expect![[
            r#""OK (1 2 t nil t nil (wrong-type-argument stringp 5) (wrong-type-argument wholenump -1) (wrong-type-argument wholenump nil))""#
        ]],
    );
}

#[test]
fn system_sleep_library_blocks_and_unblocks() {
    assert_oracle_parity_with_env_expect(
        r#"(progn
             (require 'system-sleep)
             (let ((token (system-sleep-block-sleep "test")))
               (list system-sleep--back-end token
                     (and (system-sleep-sleep-blocked-p) t)
                     (system-sleep-unblock-sleep token)
                     (system-sleep-sleep-blocked-p)
                     (with-system-sleep-block "body" nil
                       (length system-sleep--sleep-block-tokens))
                     system-sleep--sleep-block-tokens)))"#,
        FRESH_PROCESS,
        expect![[
            r#""OK (ns (:system ns :why \"test\" :token (ns-sleep-block . 1)) t t nil 1 nil)""#
        ]],
    );
}
