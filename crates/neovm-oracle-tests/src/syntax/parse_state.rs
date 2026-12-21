//! Oracle parity tests for GNU Lisp syntax parse state APIs.
//!
//! GNU Emacs implements `parse-partial-sexp` and `scan-sexps` in
//! `src/syntax.c`, with `syntax-ppss` in `lisp/emacs-lisp/syntax.el`
//! adding cache and syntax-propertize behavior on top.  These tests compare
//! full parser state values against GNU rather than asserting simplified
//! expectations locally.

use crate::common::assert_oracle_parity;
use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

#[test]
fn oracle_prop_parse_partial_sexp_lisp_string_comment_state() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"
(progn
  (require 'lisp-mode)
  (with-temp-buffer
    (emacs-lisp-mode)
    (insert "(alpha \"str ; not comment\" ; real comment\n  (beta gamma))")
    (let ((inside-string (save-excursion
                           (goto-char (point-min))
                           (search-forward "not")
                           (point)))
          (inside-comment (save-excursion
                            (goto-char (point-min))
                            (search-forward "real")
                            (point)))
          (inside-inner-list (save-excursion
                               (goto-char (point-min))
                               (search-forward "beta")
                               (point))))
      (list
       (parse-partial-sexp (point-min) (point-max))
       (syntax-ppss inside-string)
       (syntax-ppss inside-comment)
       (syntax-ppss inside-inner-list)
       (point)))))
"#;

    let expect = expect_test::expect![[
        r#""OK ((0 nil 1 nil nil nil 0 nil nil nil nil) (1 1 2 34 nil nil 0 nil 8 (1) nil) (1 1 nil nil t nil 1 nil 28 (1) nil) (2 45 46 nil nil nil 1 nil nil (1 45) nil) 50)""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_prop_parse_partial_sexp_targetdepth_stopbefore_commentstop() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"
(progn
  (require 'lisp-mode)
  (with-temp-buffer
    (emacs-lisp-mode)
    (insert "(outer (inner one) ; comment here\n  \"string\" tail)")
    (let ((end (point-max)))
      (list
       (save-excursion
         (parse-partial-sexp (point-min) end 1))
       (point)
       (save-excursion
         (parse-partial-sexp (point-min) end nil t))
       (point)
       (save-excursion
         (parse-partial-sexp (point-min) end nil nil nil t))
       (point)
       (save-excursion
         (parse-partial-sexp (point-min) end nil nil nil 'syntax-table))
       (point)))))
"#;

    let expect = expect_test::expect![[
        r#""OK ((1 1 nil nil nil nil 0 nil nil (1) nil) 51 (0 nil nil nil nil nil 0 nil nil nil nil) 51 (1 1 8 nil t nil 0 nil 20 (1) nil) 51 (1 1 8 nil t nil 0 nil 20 (1) nil) 51)""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_prop_syntax_ppss_cache_flush_after_buffer_mutation() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"
(progn
  (require 'lisp-mode)
  (with-temp-buffer
    (emacs-lisp-mode)
    (insert "(message \"hello\")\n")
    (let ((initial (syntax-ppss (point-max))))
      (goto-char (point-min))
      (insert ";; leading comment\n")
      (let ((after-insert (syntax-ppss (point-max))))
        (delete-region (point-min) (line-beginning-position 2))
        (list initial
              after-insert
              (syntax-ppss (point-max)))))))
"#;

    let expect = expect_test::expect![[
        r#""OK ((0 nil 1 nil nil nil 0 nil nil nil nil) (0 nil 20 nil nil nil 0 nil nil nil nil) (0 nil nil nil nil nil 0 nil nil nil nil))""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_prop_scan_sexps_comments_and_unbalanced_errors() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"
(progn
  (require 'lisp-mode)
  (with-temp-buffer
    (emacs-lisp-mode)
    (insert "(a (b c) ; ignored\n   \"d e\") tail (unterminated")
    (let ((parse-sexp-ignore-comments t)
          (from (point-min)))
      (list
       (scan-sexps from 1)
       (scan-sexps from 2)
       (scan-sexps (point-max) -1)
       (condition-case err
           (scan-sexps (save-excursion
                         (goto-char (point-min))
                         (search-forward "unterminated")
                         (match-beginning 0))
                       1)
         (error (list (car err) (cadr err))))))))
"#;

    let expect = expect_test::expect![[r#""OK (29 34 36 48)""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

/// Regression parity guard (formerly a pinned divergence found by the
/// `pps_propertize` sweep): after a STOPBEFORE stop GNU's `scan_sexps_forward`
/// restores `prev_prev_from_syntax` (`stop:` label, `src/syntax.c:3464-3467`),
/// so element 10 describes the character BEFORE the stop rather than the stop
/// character itself.
#[test]
fn oracle_prop_stopbefore_prev_syntax_divergence() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let form = r#"
(with-temp-buffer
  (let ((st (make-syntax-table)))
    (modify-syntax-entry ?\( "()1n" st)
    (modify-syntax-entry ?\) ")(4n" st)
    (modify-syntax-entry ?* ". 23n" st)
    (set-syntax-table st))
  (insert ". (d) /x")
  (list (parse-partial-sexp 1 5 nil t) (point)))
"#;
    let expect = expect_test::expect![[r#""OK ((0 nil nil nil nil nil 0 nil nil nil nil) 3)""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

/// Strict parity for the same STOPBEFORE case.  GNU's `stop:` label
/// (`src/syntax.c:3464-3467`) restores `prev_prev_from_syntax` before `done`
/// publishes element 10 (`syntax.c:3484-3485`), so the stop character's own
/// syntax does not leak.  Neomacs records that syntax and then breaks
/// (`crates/neovm-text/src/emacs_core/text/syntax/parse_loop.rs:499-504` and
/// `:756-768`); element 10 is published from that value
/// (`mod.rs:7837-7853`).  On `". (d) /x"` with `?(` = `"()1n"`, GNU yields
/// nil in element 10 and Neomacs yields `4259844`.
#[test]
fn oracle_parse_partial_sexp_stopbefore_prev_syntax_parity() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let form = r#"
(with-temp-buffer
  (let ((st (make-syntax-table)))
    (modify-syntax-entry ?\( "()1n" st)
    (modify-syntax-entry ?\) ")(4n" st)
    (modify-syntax-entry ?* ". 23n" st)
    (set-syntax-table st))
  (insert ". (d) /x")
  (list (parse-partial-sexp 1 5 nil t) (point)))
"#;
    let expect = expect_test::expect![[r#""OK ((0 nil nil nil nil nil 0 nil nil nil nil) 3)""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}
