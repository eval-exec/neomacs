//! GNU Emacs 31.1 parity for Round 17 functional behavioral divergences.
//!
//! Round 17 records valid-input Elisp operations whose return values or
//! signaled errors still diverge from the attested linux-gtk3 oracle at
//! mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.  The
//! checked-in expectations are GNU's printed results from that oracle.
//! These tests currently fail on NEO Emacs `main` because the observed
//! results still diverge.

use crate::common::assert_oracle_parity_expect;

/// GNU regexp compilation rejects a non-numeric interval such as
/// `a\{x\}` with `REG_BADBR` (`src/regex-emacs.c:2380-2393`), whose
/// message is `"Invalid content of \\{\\}"` (`src/regex-emacs.c:850`).
#[test]
fn oracle_regexp_nonnumeric_interval_signals_invalid_content() {
    let form = r#"(condition-case e (string-match "a\\{x\\}" "") (invalid-regexp (cadr e)))"#;
    let expect = expect_test::expect![[r#""OK \"Invalid content of \\\\{\\\\}\"""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `mutex-name` returns the name object stored when the mutex was
/// created (`src/thread.c:397-407`).  The returned string is therefore
/// `eq` to the NAME argument.
#[test]
fn oracle_mutex_name_preserves_name_identity() {
    let form = r#"(let* ((name (copy-sequence "r17m"))
       (m (make-mutex name)))
  (eq name (mutex-name m)))"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `condition-name` returns the name object stored when the
/// condition variable was created (`src/thread.c:579-589`).  The
/// returned string is therefore `eq` to the NAME argument.
#[test]
fn oracle_condition_name_preserves_name_identity() {
    let form = r#"(let* ((name (copy-sequence "r17c"))
       (m (make-mutex))
       (c (make-condition-variable m name)))
  (eq name (condition-name c)))"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `process-name` returns the process's stored name object
/// (`src/process.c:1233-1240`).  Starting a process with a freshly
/// copied name therefore makes `(process-name PROCESS)` `eq` to that
/// string.
#[test]
fn oracle_process_name_preserves_name_identity() {
    let form = r#"(let* ((name (copy-sequence "r17p"))
       (p (start-process name nil "true")))
  (prog1 (eq name (process-name p))
    (delete-process p)))"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `process-command` returns the process's stored command list
/// (`src/process.c:1243-1252`).  The program string in that list is
/// therefore `eq` to the string passed to `make-process`.
#[test]
fn oracle_process_command_preserves_program_identity() {
    let form = r#"(let* ((prog (copy-sequence "true"))
       (p (make-process :name "r17pcc" :command (list prog))))
  (prog1 (eq prog (car (process-command p)))
    (while (process-live-p p) (accept-process-output p 0.1))
    (delete-process p)))"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `quit-window` restores the previous buffer through
/// `quit-restore-window` (`lisp/window.el:5565-5592`,
/// `lisp/window.el:5383-5439`).  After showing a todo file, a Dired
/// buffer, the todo file again, and calling `todo-quit`, `quit-window`
/// leaves the todo file no longer current.
#[test]
fn oracle_quit_window_restores_buffer_after_todo_quit() {
    let form = r#"(progn
  (require 'todo-mode)
  (require 'dired)
  (let* ((dir (make-temp-file "r17-todo" t))
         (file (expand-file-name "r17.todo" dir)))
    (unwind-protect
        (progn
          (write-region
           "((\"r17cat\" . [1 0 0 0]))\n--==-- r17cat\n[Jan 1, 2020] item\n\n==--== DONE \n"
           nil file)
          (setq todo-directory (file-name-as-directory dir)
                todo-files (list file)
                todo-default-todo-file "r17")
          (todo-show)
          (dired default-directory)
          (todo-show)
          (todo-quit)
          (quit-window)
          (and (buffer-file-name)
               (equal (file-truename (buffer-file-name))
                      (file-truename file))))
      (dolist (b (buffer-list))
        (when (and (buffer-file-name b)
                   (string-prefix-p dir (buffer-file-name b)))
          (kill-buffer b)))
      (ignore-errors (delete-directory dir t)))))"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}
