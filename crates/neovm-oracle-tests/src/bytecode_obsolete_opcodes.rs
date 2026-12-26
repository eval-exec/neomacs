//! Oracle parity for the obsolete opcodes GNU's `exec_byte_code` still runs,
//! and for the bytes that have no opcode (src/bytecode.c).
//!
//! - `Bcatch` (0215, bytecode.c:960) is `internal_catch (TOP, eval_sub, v1)`.
//! - `Bcondition_case` (0217, bytecode.c:1022) is
//!   `internal_lisp_condition_case (TOP, body, handlers)`.
//! - `Btemp_output_buffer_setup` (0220, bytecode.c:1029) runs
//!   `temp_output_buffer_setup` (print.c:591) and leaves `standard-output`
//!   bound to the buffer; `Btemp_output_buffer_show` (0221, bytecode.c:1035)
//!   runs `temp_output_buffer_show` (window.c:4537), which calls
//!   `display-buffer`, then drops that binding.
//! - A byte with no `CASE` reaches `insn_default` (bytecode.c:1687-1693) and
//!   signals `Invalid byte opcode` when it RUNS; making the function, or
//!   running a function whose bad byte is never reached, succeeds.
//!
//! Each form also runs with every function compiled at its first call; the
//! JIT leaves these functions to the interpreter, which must still run them.

use crate::common::{assert_oracle_parity_expect, assert_oracle_parity_with_env_expect};

const JIT_ENV: &[(&str, &str)] = &[("NEOVM_JIT_THRESHOLD", "1")];

/// 0215 evaluates its body form in the caller's lexical environment: a
/// throw to its tag returns the thrown value, a throw to an outer tag
/// passes through it, and a normal body returns its value.
const CATCH_FORM: &str = r#"(list
  (funcall (make-byte-code 0 "\300\301\215\207" [tag (throw 'tag 5)] 2))
  (funcall (make-byte-code 0 "\300\301\215\207" [tag (+ 1 2)] 2))
  (let ((x 5)) (funcall (make-byte-code 0 "\300\301\215\207" [tag (throw 'tag x)] 2)))
  (catch 'outer (funcall (make-byte-code 0 "\300\301\215\207" [tag (throw 'outer 9)] 2))))"#;

#[test]
fn oracle_bytecode_obsolete_catch_opcode() {
    let expect = expect_test::expect![[r#""OK (5 3 5 9)""#]];
    assert_oracle_parity_expect(CATCH_FORM, expect);
}

#[test]
fn oracle_bytecode_obsolete_catch_opcode_under_jit() {
    let expect = expect_test::expect![[r#""OK (5 3 5 9)""#]];
    assert_oracle_parity_with_env_expect(CATCH_FORM, JIT_ENV, expect);
}

/// 0217 binds VAR around the handler, returns a normal body's value, and
/// checks VAR and the handler list as `condition-case` does; an improper
/// tail of the handler list is ignored.
const CONDITION_CASE_FORM: &str = r#"(list
  (funcall (make-byte-code 0 "\300\301\302\217\207" [err (error "x") ((error (list 'caught err)))] 3))
  (funcall (make-byte-code 0 "\300\301\302\217\207" [nil 7 nil] 3))
  (condition-case e (funcall (make-byte-code 0 "\300\301\302\217\207" [1 7 nil] 3)) (error e))
  (condition-case e (funcall (make-byte-code 0 "\300\301\302\217\207" [nil 7 (5)] 3)) (error e))
  (funcall (make-byte-code 0 "\300\301\302\217\207" [nil 7 ((error 1) . 5)] 3)))"#;

#[test]
fn oracle_bytecode_obsolete_condition_case_opcode() {
    let expect = expect_test::expect![[
        r#""OK ((caught (error \"x\")) 7 (wrong-type-argument symbolp 1) (error \"Invalid condition handler: 5\") 7)""#
    ]];
    assert_oracle_parity_expect(CONDITION_CASE_FORM, expect);
}

#[test]
fn oracle_bytecode_obsolete_condition_case_opcode_under_jit() {
    let expect = expect_test::expect![[
        r#""OK ((caught (error \"x\")) 7 (wrong-type-argument symbolp 1) (error \"Invalid condition handler: 5\") 7)""#
    ]];
    assert_oracle_parity_with_env_expect(CONDITION_CASE_FORM, JIT_ENV, expect);
}

/// 0220 prepares the buffer and binds `standard-output` to it, so `princ`
/// writes there; 0221 shows it through `display-buffer` with
/// `temp-buffer-show-hook` run in its window, returns the body's value and
/// restores `standard-output` and the current buffer.  The row records the
/// `display-buffer` calls, both hooks, and the buffer's final state.
const TEMP_OUTPUT_BUFFER_FORM: &str = r#"(let* ((before standard-output)
       (before-buffer (current-buffer))
       calls log temp-buffer-show-function
       (temp-buffer-setup-hook
        (list (lambda () (push (list 'setup (buffer-name) (eq standard-output before)) log))))
       (temp-buffer-show-hook
        (list (lambda ()
                (push (list 'show (buffer-name)
                            (eq (selected-window) (get-buffer-window "*neovm-tob*")))
                      log)))))
  (advice-add 'display-buffer :before (lambda (b &rest _) (push (buffer-name b) calls))
              '((name . neovm-tob)))
  (unwind-protect
      (let ((value (funcall (make-byte-code 0 "\300\220\301\302\041\210\303\221\207"
                                            ["*neovm-tob*" princ "hi" 42] 3))))
        (list value calls (reverse log)
              (eq standard-output before) (eq (current-buffer) before-buffer)
              (with-current-buffer "*neovm-tob*"
                (list (buffer-string) buffer-read-only buffer-undo-list
                      (buffer-modified-p) (point)))))
    (advice-remove 'display-buffer 'neovm-tob)))"#;

#[test]
fn oracle_bytecode_obsolete_temp_output_buffer_opcodes() {
    let expect = expect_test::expect![[
        r#""OK (42 (\"*neovm-tob*\" \"*neovm-tob*\") ((setup \"*neovm-tob*\" t) (show \"*neovm-tob*\" t)) t t (\"hi\" nil t nil 1))""#
    ]];
    assert_oracle_parity_expect(TEMP_OUTPUT_BUFFER_FORM, expect);
}

#[test]
fn oracle_bytecode_obsolete_temp_output_buffer_opcodes_under_jit() {
    let expect = expect_test::expect![[
        r#""OK (42 (\"*neovm-tob*\" \"*neovm-tob*\") ((setup \"*neovm-tob*\" t) (show \"*neovm-tob*\" t)) t t (\"hi\" nil t nil 1))""#
    ]];
    assert_oracle_parity_with_env_expect(TEMP_OUTPUT_BUFFER_FORM, JIT_ENV, expect);
}

/// A non-nil `temp-buffer-show-function` replaces `display-buffer`; 0220
/// checks for a string name; 0221 unbinds the frame's last binding, here a
/// `varbind` of `standard-output`, and shows a buffer 0220 never prepared.
const TEMP_OUTPUT_BUFFER_EDGE_FORM: &str = r#"(let ((before standard-output))
  (list
   (let* (calls (temp-buffer-show-function (lambda (b) (push (buffer-name b) calls))))
     (list (funcall (make-byte-code 0 "\300\220\301\221\207" ["*neovm-tob3*" 42] 2))
           calls (eq standard-output before)))
   (condition-case e (funcall (make-byte-code 0 "\300\220\207" [5] 1)) (error e))
   (let ((buf (get-buffer-create "*neovm-tob2*")) calls temp-buffer-show-function)
     (advice-add 'display-buffer :before (lambda (b &rest _) (push (buffer-name b) calls))
                 '((name . neovm-tob2)))
     (unwind-protect
         (list (funcall (make-byte-code 0 "\301\030\301\302\221\207"
                                        (vector 'standard-output buf 42) 2))
               calls (eq standard-output before))
       (advice-remove 'display-buffer 'neovm-tob2)))))"#;

#[test]
fn oracle_bytecode_obsolete_temp_output_buffer_edges() {
    let expect = expect_test::expect![[
        r#""OK ((42 (\"*neovm-tob3*\") t) (wrong-type-argument stringp 5) (42 (\"*neovm-tob2*\" \"*neovm-tob2*\") t))""#
    ]];
    assert_oracle_parity_expect(TEMP_OUTPUT_BUFFER_EDGE_FORM, expect);
}

#[test]
fn oracle_bytecode_obsolete_temp_output_buffer_edges_under_jit() {
    let expect = expect_test::expect![[
        r#""OK ((42 (\"*neovm-tob3*\") t) (wrong-type-argument stringp 5) (42 (\"*neovm-tob2*\" \"*neovm-tob2*\") t))""#
    ]];
    assert_oracle_parity_with_env_expect(TEMP_OUTPUT_BUFFER_EDGE_FORM, JIT_ENV, expect);
}

/// A hook that signals or throws out of 0220 or 0221 still leaves
/// `standard-output`, the current buffer and the selected window as they
/// were: setup's `record_unwind_current_buffer`, and show's
/// `restore_buffer` and `select_window_norecord` unwinds
/// (window.c:4578-4579), run on the way out.  Each hook first moves the
/// state it should not keep: it switches buffer, or selects a new window.
const TEMP_OUTPUT_BUFFER_HOOK_EXIT_FORM: &str = r#"(let* ((before-output standard-output)
       (before-buffer (current-buffer))
       (before-window (selected-window))
       temp-buffer-show-function
       (state (lambda () (list (eq standard-output before-output)
                               (eq (current-buffer) before-buffer)
                               (eq (selected-window) before-window)))))
  (list
   (let ((temp-buffer-setup-hook (list (lambda () (set-buffer (get-buffer-create "*neovm-tobx*")) (error "setup-boom")))))
     (cons (condition-case e (funcall (make-byte-code 0 "\300\220\301\221\207" ["*neovm-tobf1*" 42] 2)) (error e))
           (funcall state)))
   (let ((temp-buffer-show-hook (list (lambda () (set-buffer (get-buffer-create "*neovm-tobx*")) (throw 'neovm-out 'thrown)))))
     (cons (catch 'neovm-out (funcall (make-byte-code 0 "\300\220\301\221\207" ["*neovm-tobf2*" 42] 2)))
           (funcall state)))
   (let ((temp-buffer-show-hook (list (lambda () (select-window (split-window)) (error "show-boom")))))
     (cons (condition-case e (funcall (make-byte-code 0 "\300\220\301\221\207" ["*neovm-tobf3*" 42] 2)) (error e))
           (funcall state)))))"#;

#[test]
fn oracle_bytecode_obsolete_temp_output_buffer_hook_exits_restore_state() {
    let expect = expect_test::expect![[
        r#""OK (((error \"setup-boom\") t t t) (thrown t t t) ((error \"show-boom\") t t t))""#
    ]];
    assert_oracle_parity_expect(TEMP_OUTPUT_BUFFER_HOOK_EXIT_FORM, expect);
}

#[test]
fn oracle_bytecode_obsolete_temp_output_buffer_hook_exits_restore_state_under_jit() {
    let expect = expect_test::expect![[
        r#""OK (((error \"setup-boom\") t t t) (thrown t t t) ((error \"show-boom\") t t t))""#
    ]];
    assert_oracle_parity_with_env_expect(TEMP_OUTPUT_BUFFER_HOOK_EXIT_FORM, JIT_ENV, expect);
}

/// `change-major-mode-hook`, which `kill-all-local-variables` runs during
/// 0220's setup, makes another buffer current.  GNU's
/// `temp_output_buffer_setup` then erases, prepares and binds
/// `standard-output` to that buffer, not the one it created: every step
/// after `Fkill_all_local_variables` works on `current_buffer`, and `buf` is
/// taken after `Ferase_buffer` (print.c:601-613).  0221 shows that buffer.
const TEMP_OUTPUT_BUFFER_MAJOR_MODE_HOOK_SWITCH_FORM: &str = r#"(let* ((other (get-buffer-create "*neovm-tob-other*"))
       temp-buffer-show-function temp-buffer-setup-hook temp-buffer-show-hook
       (change-major-mode-hook
        (list (lambda ()
                (when (equal (buffer-name) "*neovm-tob-switch*")
                  (set-buffer other))))))
  (with-current-buffer other (erase-buffer) (insert "other-old"))
  (with-current-buffer (get-buffer-create "*neovm-tob-switch*")
    (erase-buffer)
    (insert "switch-old"))
  (list (funcall (make-byte-code 0 "\300\220\301\302\041\210\303\221\207"
                                 ["*neovm-tob-switch*" princ "hi" 42] 3))
        (with-current-buffer other
          (list (buffer-string) buffer-read-only buffer-undo-list (buffer-modified-p)
                (and (get-buffer-window other) t)))
        (with-current-buffer "*neovm-tob-switch*"
          (list (buffer-string) (and (get-buffer-window (current-buffer)) t)))))"#;

#[test]
fn oracle_bytecode_obsolete_temp_output_buffer_follows_hook_buffer_switch() {
    let expect = expect_test::expect![[r#""OK (42 (\"hi\" nil t nil t) (\"switch-old\" nil))""#]];
    assert_oracle_parity_expect(TEMP_OUTPUT_BUFFER_MAJOR_MODE_HOOK_SWITCH_FORM, expect);
}

#[test]
fn oracle_bytecode_obsolete_temp_output_buffer_follows_hook_buffer_switch_under_jit() {
    let expect = expect_test::expect![[r#""OK (42 (\"hi\" nil t nil t) (\"switch-old\" nil))""#]];
    assert_oracle_parity_with_env_expect(
        TEMP_OUTPUT_BUFFER_MAJOR_MODE_HOOK_SWITCH_FORM,
        JIT_ENV,
        expect,
    );
}

/// `condition-case` and 0217 dispatch to the clauses they captured at entry
/// (GNU's alloca'd `clauses`, eval.c:1624-1631): a body that unlinks its
/// clause from the handler list, collects garbage and allocates, then
/// signals, still reaches that clause.
const CONDITION_CASE_UNLINKED_CLAUSE_FORM: &str = r#"(progn
  (defvar neovm--cc-cell nil)
  (defvar neovm--cc-form nil)
  (defun neovm--cc-churn ()
    (garbage-collect)
    (let (junk) (dotimes (i 200000) (push (cons i (number-to-string i)) junk)) (length junk)))
  (list
   ;; Interpreted condition-case: unlink the clause from the form, then collect.
   (progn
     (setq neovm--cc-form
           (list 'condition-case 'err
                 '(progn (setcar (cdr (cdr (cdr neovm--cc-form))) nil)
                         (neovm--cc-churn)
                         (signal 'error (list "x")))
                 (list 'error (list 'list ''caught (list 'quote (copy-sequence "survived")) 'err))))
     (condition-case e (eval neovm--cc-form nil) (error (list 'escaped e))))
   ;; Opcode 0217: unlink the clause from the handler list in the constants.
   (let ((handlers (list (list 'error (list 'list ''caught (list 'quote (copy-sequence "survived")))))))
     (setq neovm--cc-cell handlers)
     (condition-case e
         (funcall (make-byte-code 0 "\300\301\302\217\207"
                                  (vector nil '(progn (setcar neovm--cc-cell nil)
                                                      (neovm--cc-churn)
                                                      (signal 'error (list "y")))
                                          handlers)
                                  3))
       (error (list 'escaped e))))))"#;

#[test]
fn oracle_bytecode_condition_case_dispatches_an_unlinked_clause() {
    let expect = expect_test::expect![[
        r#""OK ((caught \"survived\" (error \"x\")) (caught \"survived\"))""#
    ]];
    assert_oracle_parity_expect(CONDITION_CASE_UNLINKED_CLAUSE_FORM, expect);
}

#[test]
fn oracle_bytecode_condition_case_dispatches_an_unlinked_clause_under_jit() {
    let expect = expect_test::expect![[
        r#""OK ((caught \"survived\" (error \"x\")) (caught \"survived\"))""#
    ]];
    assert_oracle_parity_with_env_expect(CONDITION_CASE_UNLINKED_CLAUSE_FORM, JIT_ENV, expect);
}

/// Bytes with no opcode: 0153 (a retired buffer opcode), 0 (GNU dispatches
/// `Bstack_ref` to `insn_default`) and 0200 signal with their byte offset
/// when they run; one after the `return` never runs; making a function of
/// one succeeds.
const INVALID_OPCODE_FORM: &str = r#"(list
  (condition-case e (funcall (make-byte-code 0 "\153\207" [] 1)) (error e))
  (condition-case e (funcall (make-byte-code 0 "\300\0\207" [1] 2)) (error e))
  (condition-case e (funcall (make-byte-code 0 "\300\301\200\207" [1 2] 2)) (error e))
  (funcall (make-byte-code 0 "\300\207\200" [7] 1))
  (functionp (make-byte-code 0 "\200" [] 0)))"#;

#[test]
fn oracle_bytecode_invalid_opcode_signals_when_run() {
    let expect = expect_test::expect![[
        r#""OK ((error \"Invalid byte opcode: op=107, ptr=0\") (error \"Invalid byte opcode: op=0, ptr=1\") (error \"Invalid byte opcode: op=128, ptr=2\") 7 t)""#
    ]];
    assert_oracle_parity_expect(INVALID_OPCODE_FORM, expect);
}

#[test]
fn oracle_bytecode_invalid_opcode_signals_when_run_under_jit() {
    let expect = expect_test::expect![[
        r#""OK ((error \"Invalid byte opcode: op=107, ptr=0\") (error \"Invalid byte opcode: op=0, ptr=1\") (error \"Invalid byte opcode: op=128, ptr=2\") 7 t)""#
    ]];
    assert_oracle_parity_with_env_expect(INVALID_OPCODE_FORM, JIT_ENV, expect);
}
