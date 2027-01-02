//! GNU Emacs 31.1 parity for Round 15 functional behavioral divergences.
//!
//! Round 15 records valid-input Elisp operations whose return values or
//! signaled errors still diverge from the attested linux-gtk3 oracle at
//! mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.  The
//! checked-in expectations are GNU's printed results from that oracle.
//! These tests currently fail on NEO Emacs `main` because the observed
//! results still diverge.

use crate::common::assert_oracle_parity_expect;

/// GNU `unintern` looks up a string NAME with
/// `oblookup_considering_shorthand` (`src/lread.c:4858-4884`).  After
/// interning `a·def` under the shorthand `a·` → `ZZ•`, uninterning the
/// short name therefore returns t.
#[test]
fn oracle_unintern_resolves_read_symbol_shorthand() {
    let form = r#"(let* ((oa (obarray-make))
      (read-symbol-shorthands '(("a·" . "ZZ•"))))
  (intern "a·def" oa)
  (unintern "a·def" oa))"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `expand-file-name` expands `~` through `get_homedir` and then
/// drops a trailing slash from the home directory unless it is `/`
/// (`src/fileio.c:1393-1407`, `src/fileio.c:1609-1614`).  With
/// `HOME=/tmp/`, `(expand-file-name "~")` therefore returns `/tmp`.
#[test]
fn oracle_expand_file_name_strips_trailing_slash_from_home() {
    let form = r#"(let ((process-environment (cons "HOME=/tmp/" process-environment)))
  (expand-file-name "~"))"#;
    let expect = expect_test::expect![[r#""OK \"/tmp\"""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU treats SIGINT as `quit` in a batch session when
/// `kill-emacs-on-sigint` is nil (`src/keyboard.c:12551-12560`,
/// `src/keyboard.c:13415-13419`).  A child Emacs that binds that
/// variable to nil therefore reports `Exit via Quit` after
/// `interrupt-process`.
#[test]
fn oracle_interrupt_process_honors_kill_emacs_on_sigint_nil() {
    let form = r#"(with-temp-buffer
  (let* ((exit-msg "Exit via Quit")
         (proc
          (make-process
           :name "keyboard-sigint-to-quit"
           :buffer (current-buffer)
           :command
           `(,(expand-file-name invocation-name invocation-directory)
             "-Q" "--batch" "--eval"
             ,(prin1-to-string
               `(condition-case nil
                    (progn (setq kill-emacs-on-sigint nil)
                           (message "Ready!")
                           (sleep-for 3))
                  (quit (message "%s" ,exit-msg))))))))
    (while (progn (accept-process-output proc 1.0)
                  (goto-char (point-min))
                  (not (re-search-forward "Ready!" nil t))))
    (interrupt-process proc)
    (while (prog1 (memq (process-status proc) '(run))
             (accept-process-output proc 1.0)))
    (goto-char (point-min))
    (and (re-search-forward exit-msg nil t) t)))"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `verify-visited-file-modtime` calls a file-name handler with the
/// original BUF argument (`src/fileio.c:6121-6143`).  When BUF is
/// omitted, that argument is nil.
#[test]
fn oracle_verify_visited_file_modtime_passes_nil_buffer_to_handler() {
    let form = r#"(let ((tmp (make-temp-file "r15-vh"))
      (seen 'unset)
      (orig (symbol-function 'file-name-non-special)))
  (unwind-protect
      (with-temp-buffer
        (insert-file-contents (file-name-quote tmp) :visit)
        (fset 'file-name-non-special
              (lambda (op &rest args)
                (when (eq op 'verify-visited-file-modtime)
                  (setq seen (car args)))
                (apply orig op args)))
        (verify-visited-file-modtime)
        (fset 'file-name-non-special orig)
        (null seen))
    (delete-file tmp)))"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `kill-all-local-variables` runs a local variable's watchers
/// before removing the binding (`src/buffer.c:1176-1179`,
/// `src/buffer.c:3039-3043`).  A `defvar-local` watcher therefore
/// observes operation `makunbound`.
#[test]
fn oracle_kill_all_local_variables_notifies_defvar_local_watcher() {
    let form = r#"(progn
  (defvar-local r15-dl 0)
  (with-temp-buffer
    (setq r15-dl 7)
    (let ((seen 'none))
      (add-variable-watcher 'r15-dl (lambda (&rest a) (setq seen (nth 2 a))))
      (kill-all-local-variables)
      seen)))"#;
    let expect = expect_test::expect![[r#""OK makunbound""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `error-message-string` walks the error data with `FOR_EACH_TAIL`,
/// which signals `circular-list` when the data contains a cycle
/// (`src/print.c:1154`, `src/lisp.h:5844-5845`).  A circular `(error)`
/// object therefore signals `circular-list`.
#[test]
fn oracle_error_message_string_signals_circular_list_on_circular_data() {
    let form = r#"(let ((err (list 'error)))
  (setcdr err err)
  (condition-case e (error-message-string err) (error (car e))))"#;
    let expect = expect_test::expect![[r#""OK circular-list""#]];
    assert_oracle_parity_expect(form, expect);
}
