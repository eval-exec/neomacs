//! GNU Emacs 31.1 parity for Round 14 functional behavioral divergences.
//!
//! Round 14 records valid-input Elisp operations whose return values or
//! signaled errors still diverge from the attested linux-gtk3 oracle at
//! mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.  The
//! checked-in expectations are GNU's printed results from that oracle.
//! These tests currently fail on NEO Emacs `main` because the observed
//! results still diverge.

use crate::common::assert_oracle_parity_expect;

/// GNU `funcall-with-delayed-message` starts a relative atimer and
/// displays MESSAGE when FUNCTION is still running after TIMEOUT
/// (`src/eval.c:1253-1280`, `src/eval.c:1230-1238`).  A 0.1s timeout
/// around 0.8s of work therefore writes `timed out` before `finished`.
#[test]
fn oracle_funcall_with_delayed_message_displays_timeout_message() {
    let form = r#"(let ((timeout 0.1) (work-time 0.8))
  (with-current-buffer "*Messages*"
    (let ((inhibit-read-only t)) (erase-buffer))
    (let ((stop (+ (float-time) work-time)))
      (funcall-with-delayed-message
       timeout "timed out"
       (lambda ()
         (while (< (float-time) stop))
         (message "finished"))))
    (string-trim (buffer-string))))"#;
    let expect = expect_test::expect![[r#""OK \"timed out\\nfinished\"""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `make-process` accepts a cons `:connection-type` `(INPUT . OUTPUT)`
/// and chooses PTY or pipe separately for each side (`src/process.c:1801-1804`,
/// `src/process.c:1910-1915`).  `(pipe . pty)` therefore starts the process.
#[test]
fn oracle_make_process_accepts_cons_connection_type() {
    let form = r#"(condition-case err
    (let ((p (make-process :name "r14" :command (list "true")
                           :connection-type '(pipe . pty))))
      (accept-process-output p 1)
      (process-status p))
  (error err))"#;
    let expect = expect_test::expect![[r#""OK exit""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `kill-buffer` deletes a recent auto-save file when
/// `kill-buffer-delete-auto-save-files` is non-nil and the user confirms
/// (`src/buffer.c:1963-1977`).  After a mocked yes answer, the auto-save
/// file is gone.
#[test]
fn oracle_kill_buffer_deletes_auto_save_file_when_requested() {
    let form = r#"(let ((kill-buffer-delete-auto-save-files t)
      (file (make-temp-file "r14-as"))
      (old-yes (symbol-function 'yes-or-no-p)))
  (unwind-protect
      (progn
        (fset 'yes-or-no-p (lambda (&rest _) t))
        (find-file file)
        (auto-save-mode t)
        (insert "foo\n")
        (let ((auto-save buffer-auto-save-file-name))
          (do-auto-save t)
          (let ((existed (file-exists-p auto-save)))
            (kill-buffer (current-buffer))
            (prog1 (list existed (file-exists-p auto-save))
              (ignore-errors (delete-file auto-save))))))
    (fset 'yes-or-no-p old-yes)
    (ignore-errors (delete-file file))))"#;
    let expect = expect_test::expect![[r#""OK (t nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `abbreviate-file-name` substitutes `~` for the home directory
/// after recomputing `abbreviated-home-dir` (`lisp/files.el:2298-2350`).
/// With `HOME` bound to `temporary-file-directory` and the cache cleared,
/// a path under that directory is abbreviated.
#[test]
fn oracle_abbreviate_file_name_honors_home_from_process_environment() {
    let form = r#"(let* ((homedir temporary-file-directory)
      (process-environment (cons (format "HOME=%s" homedir) process-environment))
      (abbreviated-home-dir nil))
  (abbreviate-file-name (concat homedir "foo/bar")))"#;
    let expect = expect_test::expect![[r#""OK \"~/foo/bar\"""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `read` records unescaped `?`, `)`, `[`, `]`, `"`, and `;`
/// character literals on `lread--unescaped-character-literals`
/// (`src/lread.c:3009-3016`).  Reading those literals therefore returns
/// the collected character codes.
#[test]
fn oracle_read_records_unescaped_character_literals() {
    let form = r#"(let ((lread--unescaped-character-literals nil))
  (read "(list ?) ?( ?; ?\" ?[ ?])")
  lread--unescaped-character-literals)"#;
    let expect = expect_test::expect![[r#""OK (93 91 34 59 40 41)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `read-key-sequence` applies `input-decode-map` before
/// `function-key-map` (`src/keyboard.c:11690-11743`,
/// `src/keyboard.c:14189-14204`).  After `C-c a` is decoded to `C-c b`,
/// a later `function-key-map` rewrite of `C-c b` is not applied.
#[test]
fn oracle_input_decode_map_runs_before_function_key_map() {
    let form = r#"(let ((map (make-sparse-keymap))
      (input-decode-map (make-sparse-keymap))
      (local-function-key-map (make-sparse-keymap)))
  (define-key map [3 99] 'ignore)
  (define-key input-decode-map [3 97] [3 98])
  (define-key local-function-key-map [3 98] [3 99])
  (setq unread-command-events (list 3 97))
  (let ((keys (read-key-sequence "x" nil nil nil map)))
    (list keys (lookup-key map keys))))"#;
    let expect = expect_test::expect![[r#""OK (\"\u{3}b\" nil)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `executable-find` quotes `default-directory` and then searches
/// `exec-path` (`lisp/files.el:1318-1334`).  A nil `exec-path` means
/// search `default-directory` (`src/lread.c:1797-1815`).  An executable
/// in that directory is therefore found.
#[test]
fn oracle_executable_find_searches_default_directory_when_exec_path_nil() {
    let form = r#"(let ((tmpfile (make-temp-file "r14-exe")))
  (unwind-protect
      (progn
        (set-file-modes tmpfile #o755)
        (let ((default-directory temporary-file-directory)
              (exec-path nil))
          (and (executable-find (file-name-nondirectory tmpfile)) t)))
    (delete-file tmpfile)))"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `terpri` with ENSURE non-nil prints a newline only when the
/// current output is not already at the beginning of a line
/// (`src/print.c:627-653`).  In batch mode the second `(terpri nil t)`
/// therefore returns nil.
#[test]
fn oracle_terpri_ensure_skips_newline_at_beginning_of_line() {
    let form = r#"(list (terpri nil t) (terpri nil t))"#;
    let expect = expect_test::expect![[r#""OK (t nil)""#]];
    assert_oracle_parity_expect(form, expect);
}
