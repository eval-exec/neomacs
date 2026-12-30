//! GNU Emacs 31.1 parity for tree-sitter grammar load errors.
//!
//! Source contract (`src/treesit.c:825-837`, mirror
//! `a360712c9d272d950d8d8255ef74570f7e90b7d9`):
//! a failed `dynlib_open` records `dynlib_error ()`, which names the library
//! and the loader diagnostic.

use crate::common::assert_oracle_parity_expect;

#[test]
fn oracle_treesit_missing_grammar_names_the_library() {
    // The library path depends on `user-emacs-directory`, so the form checks
    // that the first diagnostic names the grammar library rather than pinning
    // an absolute path.
    let form = r#"(condition-case e
    (treesit-parser-create 'r4-no-such-lang)
  (treesit-load-language-error
   (list (nth 0 e)
         (nth 1 e)
         (and (stringp (nth 2 e))
              (not (null (string-match-p
                          "libtree-sitter-r4-no-such-lang"
                          (nth 2 e))))))))"#;

    let expect = expect_test::expect![[r#""OK (treesit-load-language-error not-found t)""#]];
    assert_oracle_parity_expect(form, expect);
}

#[cfg(unix)]
#[test]
fn oracle_treesit_missing_grammar_probe_order_matches_gnu() {
    // GNU `treesit_load_language_push_for_each_suffix` (`src/treesit.c:706-744`)
    // prepends with `Fcons`, so within each directory `dynamic-library-suffixes`
    // is probed in reverse (`""` before `.so` when bound to `'(".so" "")`) and
    // POSIX ABI variants (`#ifndef WINDOWSNT`) probe unversioned, `15.0..=13.0`,
    // `.0`, then `.0.0`.
    let form = r#"(let* ((dynamic-library-suffixes '(".so" ""))
       (detail (treesit-language-available-p 'r4-probe-order-missing t)))
  (list (nth 0 detail)
        (nth 1 detail)
        (file-name-nondirectory (car (split-string (nth 2 detail) ":")))
        (file-name-nondirectory (car (split-string (nth 3 detail) ":")))
        (file-name-nondirectory (car (split-string (nth 8 detail) ":")))
        (file-name-nondirectory (car (split-string (nth 14 detail) ":")))
        (file-name-nondirectory (car (split-string (car (last detail)) ":")))))"#;

    let expect = expect_test::expect![[
        r#""OK (nil not-found \"libtree-sitter-r4-probe-order-missing\" \"libtree-sitter-r4-probe-order-missing.15.0\" \"libtree-sitter-r4-probe-order-missing.so\" \"libtree-sitter-r4-probe-order-missing\" \"libtree-sitter-r4-probe-order-missing.so.0.0\")""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_treesit_compiled_query_and_query_expand_parity() {
    // GNU `Ftreesit_query_expand` (`src/treesit.c:3544-3571`) delegates to
    // `(mapconcat #'treesit-pattern-expand query " ")`, and compiled queries are
    // opaque `PVEC_TS_COMPILED_QUERY` pseudovectors printed as
    // `#<treesit-compiled-query>` (`src/print.c:2103-2108`).
    let form = r#"(let ((q1 (treesit-query-compile 'json "x"))
      (q2 (treesit-query-compile 'json "x")))
  (list
   (prin1-to-string q1)
   (with-output-to-string (princ q1))
   (type-of q1)
   (cl-type-of q1)
   (recordp q1)
   (vectorp q1)
   (sequencep q1)
   (treesit-compiled-query-p q1)
   (treesit-compiled-query-p (record 'treesit-compiled-query 1 'json "x"))
   (equal q1 q1)
   (equal q1 q2)
   (condition-case err (treesit-query-expand q1) (error err))
   (treesit-query-expand "()")
   (treesit-query-expand [])
   (treesit-query-expand [x])
   (treesit-query-expand [:anchor :? :* :+ :equal :eq? :match :match? :pred :pred?])
   (treesit-query-expand ["x"])
   (condition-case err (treesit-query-expand ?x) (error err))
   (condition-case err (treesit-query-expand 'x) (error err))
   (condition-case err (treesit-query-expand 1) (error err))
   (condition-case err (treesit-query-expand '(a . b)) (error err))
   (condition-case err (treesit-pattern-expand '(a . b)) (error err))
   (let ((p (list 'identifier)))
     (setcdr p p)
     (list
      (car (condition-case err (treesit-pattern-expand p) (error err)))
      (car (condition-case err (treesit-query-expand p) (error err)))
      (car (condition-case err (treesit-query-expand (list p)) (error err)))))))"#;

    let expect = expect_test::expect![[
        r##""OK (\"#<treesit-compiled-query>\" \"#<treesit-compiled-query>\" treesit-compiled-query treesit-compiled-query nil nil nil t nil t nil (wrong-type-argument sequencep #<treesit-compiled-query>) \"40 41\" \"\" \"x\" \". ? * + #eq? #eq? #match? #match? #pred? #pred?\" \"\\\"x\\\"\" (wrong-type-argument sequencep 120) (wrong-type-argument sequencep x) (wrong-type-argument sequencep 1) (wrong-type-argument listp b) (wrong-type-argument listp b) (circular-list circular-list circular-list))""##
    ]];
    assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_treesit_parser_rejects_forged_record() {
    let form = r#"(let ((fake (record 'treesit-parser 1 'json (current-buffer) nil nil nil nil)))
  (list
   (treesit-parser-p fake)
   (recordp fake)
   (condition-case err (treesit-parser-language fake) (error (list (car err) (cadr err))))
   (condition-case err (treesit-parser-buffer fake) (error (list (car err) (cadr err))))
   (condition-case err (treesit-parser-notifiers fake) (error (list (car err) (cadr err))))
   (condition-case err (treesit-parser-embed-level fake) (error (list (car err) (cadr err))))))"#;

    let expect = expect_test::expect![[
        r#""OK (nil t (wrong-type-argument treesit-parser-p) (wrong-type-argument treesit-parser-p) (wrong-type-argument treesit-parser-p) (wrong-type-argument treesit-parser-p))""#
    ]];
    assert_oracle_parity_expect(form, expect);
}
