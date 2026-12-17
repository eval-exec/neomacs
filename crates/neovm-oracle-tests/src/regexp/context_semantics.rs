//! Oracle parity tests for GNU regexp context helpers in `subr.el`.
//!
//! GNU implements `looking-back` with `re-search-backward` against an
//! end-anchored regexp, so it returns a boolean while leaving match data for
//! the suffix that matched.  `subregexp-context-p` reuses the GNU regexp parser
//! and interprets selected `invalid-regexp` messages as non-subregexp context.

use crate::common::{assert_oracle_parity, return_if_neovm_enable_oracle_proptest_not_set};

#[test]
fn oracle_prop_gnu_looking_back_match_data_and_limit() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"
(with-temp-buffer
  (insert "abc123abc")
  (goto-char 7)
  (list
   (looking-back "[a-z]+[0-9]+" nil)
   (match-string 0)
   (progn
     (goto-char 10)
     (looking-back "[a-z]+" 7))
   (match-string 0)
   (progn
     (goto-char 10)
     (looking-back "[a-z]+" 8))
   (match-string 0)))
"#;

    let expect = expect_test::expect![[r#""OK (t \"c123\" t \"c\" t \"c\")""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_prop_gnu_looking_back_greedy_extends_match_data() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"
(with-temp-buffer
  (insert "foofoo")
  (goto-char (point-max))
  (list
   (looking-back "foo" nil)
   (match-string 0)
   (match-beginning 0)
   (match-end 0)
   (progn
     (goto-char (point-max))
     (looking-back "foo" nil t))
   (match-string 0)
   (match-beginning 0)
   (match-end 0)))
"#;

    let expect = expect_test::expect![[r#""OK (t \"foo\" 4 7 t \"foo\" 4 7)""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_prop_gnu_subregexp_context_parser_contracts() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"
(list
 (subregexp-context-p "abc" 1)
 (subregexp-context-p "[abc]" 2)
 (subregexp-context-p "a\\{2\\}" 3)
 (subregexp-context-p "a\\" 2)
 (subregexp-context-p "\\(a\\|b\\)" 0)
 (subregexp-context-p "\\(a\\|b\\)" 2)
 (subregexp-context-p "[abc" 4)
 (subregexp-context-p "a\\{2" 4)
 (subregexp-context-p "a\\(b" 4)
 (subregexp-context-p "a\\|b" 3)
 (subregexp-context-p "[[:alpha:]]" 4))
"#;

    let expect = expect_test::expect![[r#""OK (t nil nil nil t t nil nil t t nil)""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_prop_regex_flat_ascii_syntax_and_word_boundary_parity() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    // Regression test for issue #1041:
    // - Shared flat ASCII syntax table across buffer/string regex searches
    //   under both Bare and Positioned symbol modes, with and without
    //   `parse-sexp-lookup-properties` and `syntax-table` text properties,
    //   plus invalidation after `modify-syntax-entry` on a child table.
    // - Non-ASCII / CJK word boundaries must still consult word-boundary
    //   tables in both buffers and strings.
    // - `looking-at` with `parse-sexp-lookup-properties = t` must still run
    //   `syntax-propertize-function` when `syntax-propertize--done` is stale
    //   and preserve identical results once covered.
    let form = r#"
(let ((out nil))
  (dolist (swp '(nil t))
    (dolist (pslp '(nil t))
      (let ((symbols-with-pos-enabled swp)
            (tbl (copy-syntax-table (standard-syntax-table)))
            (s (copy-sequence "foo-bar baz_qux")))
        (put-text-property 3 4 'syntax-table (string-to-syntax "w") s)
        (with-temp-buffer
          (insert s)
          (let ((parse-sexp-lookup-properties pslp))
            (with-syntax-table tbl
              (let ((before-mut
                     (list
                      (progn (goto-char 1) (re-search-forward "\\<foo\\>" nil t))
                      (progn (goto-char 1) (re-search-forward "\\_<baz_qux\\_>" nil t))
                      (progn (goto-char 1) (looking-at "\\sw+") (match-string-no-properties 0))
                      (progn (string-match "\\sw+" s) (match-string-no-properties 0 s))
                      (progn (string-match "\\sw+" "foo-bar baz_qux")
                             (match-string-no-properties 0 "foo-bar baz_qux"))
                      (string-match "\\<foo\\>" s)
                      (string-match "\\_<baz_qux\\_>" "foo-bar baz_qux"))))
                (modify-syntax-entry ?- "w" tbl)
                (let ((after-mut
                       (list
                        (progn (goto-char 1) (re-search-forward "\\<foo\\>" nil t))
                        (progn (goto-char 1) (looking-at "\\sw+") (match-string-no-properties 0))
                        (progn (string-match "\\sw+" "foo-bar baz_qux")
                               (match-string-no-properties 0 "foo-bar baz_qux")))))
                  (push (list swp pslp before-mut after-mut) out)))))))))
  (let ((cjk "abc漢字def 日本語abc"))
    (with-temp-buffer
      (insert cjk)
      (goto-char 1)
      (let (buf-words)
        (while (re-search-forward "\\<\\w+\\>" nil t)
          (push (match-string-no-properties 0) buf-words))
        (goto-char 4)
        (push (list 'cjk
                    (nreverse buf-words)
                    (looking-at "\\<漢")
                    (string-match "\\<漢字\\>" cjk)
                    (string-match "\\<def\\>" cjk))
              out))))
  (with-temp-buffer
    (insert "foo-bar")
    (setq-local parse-sexp-lookup-properties t)
    (setq-local syntax-propertize-function
                (lambda (_start _end)
                  (put-text-property 4 5 'syntax-table (string-to-syntax "w"))))
    (setq-local syntax-propertize--done -1)
    (goto-char 1)
    (let* ((first (and (looking-at "\\sw+") (match-string-no-properties 0)))
           (done-after syntax-propertize--done)
           (second (and (looking-at "\\sw+") (match-string-no-properties 0))))
      (push (list 'spf first (>= done-after (point-max)) second) out)))
  (nreverse out))
"#;

    let expect = expect_test::expect![[
        r#""OK ((nil nil (4 16 \"foo\" \"foo\" \"foo\" 0 8) (nil \"foo-bar\" \"foo-bar\")) (nil t (nil 16 \"foo-bar\" \"foo-bar\" \"foo\" nil 8) (nil \"foo-bar\" \"foo-bar\")) (t nil (4 16 \"foo\" \"foo\" \"foo\" 0 8) (nil \"foo-bar\" \"foo-bar\")) (t t (nil 16 \"foo-bar\" \"foo-bar\" \"foo\" nil 8) (nil \"foo-bar\" \"foo-bar\")) (cjk (\"abc漢字def\" \"日本語abc\") t 3 5) (spf \"foo-bar\" t \"foo-bar\"))""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_prop_regex_sees_in_place_syntax_entry_setcar() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    // Mutating a syntax entry cons cell in place via `setcar` without touching
    // the char-table slots must be immediately visible to plain/propertized
    // `string-match`, `re-search-forward`, and `looking-at` under both Bare
    // and Positioned symbol modes and both `parse-sexp-lookup-properties` values.
    let form = r#"
(let ((out nil))
  (dolist (swp '(nil t))
    (dolist (pslp '(nil t))
      (let ((symbols-with-pos-enabled swp)
            (tbl (copy-syntax-table (standard-syntax-table)))
            (prop-s (propertize "a" 'face 'bold)))
        (aset tbl ?a (cons 2 nil))
        (with-temp-buffer
          (insert "a")
          (let ((parse-sexp-lookup-properties pslp))
            (with-syntax-table tbl
              (let ((before
                     (list
                      (string-match "\\w" "a")
                      (string-match "\\w" prop-s)
                      (progn (goto-char 1) (re-search-forward "\\w" nil t))
                      (progn (goto-char 1) (looking-at "\\w")))))
                (setcar (aref (syntax-table) ?a) 1)
                (let ((after
                       (list
                        (string-match "\\w" "a")
                        (string-match "\\w" prop-s)
                        (progn (goto-char 1) (re-search-forward "\\w" nil t))
                        (progn (goto-char 1) (looking-at "\\w")))))
                  (push (list swp pslp before after) out)))))))))
  (nreverse out))
"#;

    let expect = expect_test::expect![[
        r#""OK ((nil nil (0 0 2 t) (nil nil nil nil)) (nil t (0 0 2 t) (nil nil nil nil)) (t nil (0 0 2 t) (nil nil nil nil)) (t t (0 0 2 t) (nil nil nil nil)))""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}
