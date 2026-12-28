//! `process-attributes` on macOS for processes of other users.
//!
//! GNU asks `sysctl` for `KERN_PROC_PID` (`src/sysdep.c:4284-4296`), which the
//! kernel answers whoever owns the process. Memory, CPU time and arguments come
//! from calls it refuses for another user, so those keys are absent.

use super::common::assert_oracle_parity_expect;
use expect_test::expect;

/// launchd is pid 1, runs as root on every Mac, and never exits. Its start
/// time and age differ between machines, so only their form is compared.
#[test]
fn process_attributes_describe_another_users_process() {
    assert_oracle_parity_expect(
        r#"(mapcar (lambda (attr)
                    (if (memq (car attr) '(start etime))
                        (list (car attr) (length (cdr attr))
                              (time-less-p 0 (cdr attr)))
                      attr))
                  (process-attributes 1))"#,
        expect![[
            r#""OK ((etime 4 t) (start 4 t) (nice . 0) (tpgid . 0) (pgrp . 1) (ppid . 0) (state . \"R\") (comm . \"launchd\") (group . \"wheel\") (egid . 0) (user . \"root\") (euid . 0))""#
        ]],
    );
}

/// macOS pids stop at 99998.
#[test]
fn process_attributes_of_a_missing_process_are_nil() {
    assert_oracle_parity_expect("(process-attributes 999999)", expect![[r#""OK nil""#]]);
}

/// Proced reads each process this way.
#[test]
fn proced_lists_processes_of_other_users() {
    assert_oracle_parity_expect(
        r#"(progn
             (require 'proced)
             (let ((launchd (assq 1 (proced-process-attributes))))
               (mapcar (lambda (key) (alist-get key (cdr launchd)))
                       '(pid user comm))))"#,
        expect![[r#""OK (1 \"root\" \"launchd\")""#]],
    );
}
