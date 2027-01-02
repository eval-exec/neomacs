//! GNU Emacs 31.1 parity for Round 16 functional behavioral divergences.
//!
//! Round 16 records valid-input Elisp operations whose return values or
//! signaled errors still diverge from the attested linux-gtk3 oracle at
//! mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.  The
//! checked-in expectations are GNU's printed results from that oracle.
//! These tests currently fail on NEO Emacs `main` because the observed
//! results still diverge.

use crate::common::assert_oracle_parity_expect;

/// GNU `current-active-maps` falls back to the buffer's local map when a
/// click position names a mode-line string with no `local-map` property
/// (`src/keymap.c:1732-1764`).  A mode-line position whose string is
/// `"s"` therefore still includes the buffer local map.
#[test]
fn oracle_current_active_maps_keeps_local_map_for_mode_line_string() {
    let form = r#"(with-temp-buffer
  (pop-to-buffer (current-buffer))
  (use-local-map (make-sparse-keymap "buffer-local-map"))
  (let* ((posn `(,(selected-window) mode-line (1 . 1) 0 ("s" . 0)
                 nil (1 . 1) nil (1 . 1) (1 . 1)))
         (maps (current-active-maps nil posn)))
    (and (memq (current-local-map) maps) t)))"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `signal` reuses a cons error object when DATA is omitted
/// (`src/eval.c:1948-1952`).  Resignaling a caught
/// `wrong-type-argument` object therefore preserves `eq` identity.
#[test]
fn oracle_signal_resignal_preserves_error_object_identity() {
    let form = r#"(let ((err (condition-case e (car 5) (error e))))
  (eq err (condition-case e (signal err) (error e))))"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `kmacro-step-edit-macro` rebuilds `last-kbd-macro` from the
/// stepped commands and keeps the acted keys (`lisp/kmacro.el:1463-1468`).
/// Acting through `"he"` with two `y` events therefore leaves
/// `last-kbd-macro` as `[104 101]`.
#[test]
fn oracle_kmacro_step_edit_keeps_acted_macro() {
    let form = r#"(progn
  (require 'kmacro)
  (defvar r16-events nil)
  (defun r16-read-event-advice (orig &rest args)
    (if r16-events (pop r16-events) (apply orig args)))
  (with-temp-buffer
    (setq last-kbd-macro (string-to-vector "he"))
    (setq r16-events (list ?y ?y))
    (advice-add 'read-event :around #'r16-read-event-advice)
    (unwind-protect
        (progn
          (kmacro-step-edit-macro)
          last-kbd-macro)
      (advice-remove 'read-event #'r16-read-event-advice))))"#;
    let expect = expect_test::expect![[r#""OK [104 101]""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `message_dolog` deletes the oldest `*Messages*` lines once the
/// buffer exceeds `message-log-max` (`src/xdisp.c:12450-12458`).  After
/// logging `0`, `1`, and `2` with `message-log-max` 2, the buffer is
/// `"1\n2\n"`.
#[test]
fn oracle_message_log_max_truncates_messages_buffer() {
    let form = r#"(progn
  (with-current-buffer (get-buffer-create "*Messages*") (erase-buffer))
  (let ((message-log-max 2))
    (dotimes (i 3) (message "%s" i)))
  (with-current-buffer "*Messages*" (buffer-string)))"#;
    let expect = expect_test::expect![[r#""OK \"1\\n2\\n\"""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `syntax-propertize--shift-groups-and-backrefs` leaves a
/// back-reference unchanged when `subregexp-context-p` reports that the
/// backslash is inside a `\{...\}` repetition
/// (`lisp/emacs-lisp/syntax.el:194-204`, `lisp/subr.el:5947-5966`).
/// Shifting `"\\(a\\)\\{1,\\1\\}"` by 2 therefore keeps `\\1`.
#[test]
fn oracle_syntax_propertize_shift_skips_repetition_backrefs() {
    let form = r#"(syntax-propertize--shift-groups-and-backrefs "\\(a\\)\\{1,\\1\\}" 2)"#;
    let expect = expect_test::expect![[r#""OK \"\\\\(a\\\\)\\\\{1,\\\\1\\\\}\"""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU regexp compilation fetches the category character after `\\c`
/// with `PATFETCH`, which returns `REG_EEND` at the end of the pattern
/// (`src/regex-emacs.c:1187-1191`, `src/regex-emacs.c:2529-2532`).
/// `(string-match "\\c" "")` therefore signals
/// `invalid-regexp` `"Premature end of regular expression"`.
#[test]
fn oracle_regexp_category_escape_signals_premature_end() {
    let form = r#"(condition-case e (string-match "\\c" "") (invalid-regexp e))"#;
    let expect =
        expect_test::expect![[r#""OK (invalid-regexp \"Premature end of regular expression\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU Eshell external pipes honor a trailing `*>` redirection after
/// the external command (`lisp/eshell/em-extpipe.el:84-90`).  Running
/// `echo "bar" | rev *>FILE` therefore writes `"rab"` to FILE.
#[test]
fn oracle_eshell_external_pipe_writes_redirected_output() {
    let form = r#"(progn
  (require 'eshell)
  (require 'em-extpipe)
  (let ((f (make-temp-file "r16-ep")))
    (unwind-protect
        (progn
          (eshell-command (format "echo \"bar\" | rev *>%s" f))
          (with-temp-buffer
            (insert-file-contents f)
            (buffer-string)))
      (delete-file f))))"#;
    let expect = expect_test::expect![[r#""OK \"rab\"""#]];
    assert_oracle_parity_expect(form, expect);
}
