//! GNU Emacs 31.1 parity for Round 13 functional behavioral divergences.
//!
//! Round 13 records valid-input Elisp operations whose return values or
//! signaled errors still diverge from the attested linux-gtk3 oracle at
//! mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.  The
//! checked-in expectations are GNU's printed results from that oracle.
//! These tests currently fail on NEO Emacs `main` because the observed
//! results still diverge.

use crate::common::assert_oracle_parity_expect;

/// GNU `forward-comment` with a negative count scans backward across
/// comments and whitespace and returns t when the requested comments are
/// found (`src/syntax.c:2431-2457`).  From the end of the C-comment
/// fixture line `6*/6`, with `comment-end-can-be-escaped` non-nil, the
/// attested oracle returns t and leaves point at the matching opener.
#[test]
fn oracle_forward_comment_backward_across_escaped_c_comment_end() {
    let form = r#"(with-temp-buffer
  (insert "/* This file is a test file for tests of the comment handling in src/syntax.c.
   This includes the testing of comments which figure in parse-partial-sexp
   and scan-lists.  */

/* Straight C comments */
1/* comment */1
2/**/2
3// comment
3
4//
4
5/*/5
6*/6
")
  (setq parse-sexp-ignore-comments t)
  (setq comment-end-can-be-escaped t)
  (modify-syntax-entry ?/ ". 124b")
  (modify-syntax-entry ?* ". 23")
  (modify-syntax-entry ?\n "> b")
  (goto-char (point-min))
  (search-forward "6*/")
  (let ((start (point)))
    (list start (forward-comment -1) (point))))"#;
    let expect = expect_test::expect![[r#""OK (258 t 250)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `looking-at` matches `x*=*` against a long run of `x` followed by
/// `=` (`src/search.c:347-354`).  The attested oracle returns t for a
/// million leading `x` characters.
#[test]
fn oracle_looking_at_matches_long_repetition_before_equals() {
    let form = r#"(with-temp-buffer
  (insert (make-string 1000000 ?x) "=")
  (goto-char (point-min))
  (looking-at "x*=*"))"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU allows deletion of a region whose every character has a non-nil
/// `inhibit-read-only` property, even when the buffer is read-only
/// (`src/textprop.c:2359-2363`).  `delete-and-extract-region` therefore
/// returns the deleted text.
#[test]
fn oracle_delete_inhibit_read_only_region_in_read_only_buffer() {
    let form = r#"(let ((template (concat
                   (propertize "12345" 'inhibit-read-only t)
                   (propertize "67890" 'read-only 'abcdefg)
                   (propertize "ABCDE" 'inhibit-read-only t)))
        (inhibit-read-only nil))
  (with-temp-buffer
    (insert template)
    (setq buffer-read-only t)
    (delete-and-extract-region 1 6)))"#;
    let expect = expect_test::expect![[r#""OK #(\"12345\" 0 5 (inhibit-read-only t))""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `file-name-concat` converts a unibyte non-ASCII component with
/// `string-to-multibyte` when any argument is multibyte
/// (`src/fileio.c:893-915`).  Raw byte 255 therefore becomes the eight-bit
/// character 4194303.
#[test]
fn oracle_file_name_concat_converts_unibyte_raw_byte() {
    let form = r#"(let ((string (make-string 5 ?a)))
  (aset string 2 255)
  (append (file-name-concat "fóo" string) nil))"#;
    let expect = expect_test::expect![[r#""OK (102 243 111 47 97 97 4194303 97 97)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `handler-bind` calls the handler with the signaled error object
/// and, if the handler returns, continues the search with that same
/// object (`src/eval.c:1551-1581`).  The object seen by the handler is
/// `eq` to the object later caught by `condition-case`.
#[test]
fn oracle_handler_bind_preserves_error_object_identity() {
    let form = r#"(let* (inner-error
         (outer-error
          (condition-case err
              (handler-bind ((error (lambda (err) (setq inner-error err))))
                (car 1))
            (error err))))
  (eq inner-error outer-error))"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `kill-all-local-variables` runs a local variable's watchers before
/// removing the local binding (`src/buffer.c:1176-1179`,
/// `src/buffer.c:3039-3043`).  The watcher therefore still sees the old
/// local value.
#[test]
fn oracle_kill_all_local_variables_runs_watcher_before_unbinding() {
    let form = r#"(with-temp-buffer
  (setq-local r13-foo2 2)
  (let ((old nil))
    (add-variable-watcher 'r13-foo2
                          (lambda (&rest _) (setq old (bound-and-true-p r13-foo2))))
    (kill-all-local-variables)
    old))"#;
    let expect = expect_test::expect![[r#""OK 2""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `make-local-variable` on a forwarded variable such as
/// `last-coding-system-used` makes a later C assignment stay buffer-local
/// (`src/data.c:2245-2278`).  After `decode-coding-string`, the local
/// value is `no-conversion` and the default remains the previous value.
#[test]
fn oracle_make_local_forwarded_coding_variable_keeps_default() {
    let form = r#"(with-temp-buffer
  (setq last-coding-system-used 'bug34318)
  (make-local-variable 'last-coding-system-used)
  (decode-coding-string "hello" nil)
  (list last-coding-system-used (default-value 'last-coding-system-used)))"#;
    let expect = expect_test::expect![[r#""OK (no-conversion bug34318)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `ccl-execute-on-string` validates the CCL program before it checks
/// that STATUS is a vector (`src/ccl.c:2137-2142`).  An unregistered
/// program with a nil STATUS therefore signals `Invalid CCL program`.
#[test]
fn oracle_ccl_execute_on_string_rejects_invalid_program_before_status() {
    let form = r#"(condition-case err
    (ccl-execute-on-string 'no-such-ccl nil "a")
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (error \"Invalid CCL program\")""#]];
    assert_oracle_parity_expect(form, expect);
}
