//! U2.8: the buffer-search front-end fast path answers exactly what the
//! general path answers -- value or signal, point, match data -- across
//! patterns that do and do not read syntax, bounds on both sides, counts,
//! NOERROR modes, `case-fold-search`, `inhibit-changing-match-data`, and
//! `syntax-propertize` states that force the general path.
use crate::test_utils::runtime_startup_context;
use neovm_eval::emacs_core::builtins::search::{
    frontend_fast_calls_for_test, frontend_general_fallbacks_for_test,
};
use neovm_value::builtin_frontend::set_builtin_frontend_for_test;
use neovm_value::value::Value;

/// Every search and its observable aftermath, as one list per call.
const SEARCH_MATRIX: &str = r#"
(let ((out nil))
  (dolist (mode '(fundamental-mode emacs-lisp-mode))
    (dolist (text '("foo bar baz\n(defun x () \"str\" ; c\n  (car y))\n"
                    "\u00c0\u00c9 \u6f22\u5b57 abc_def-ghi\n(a \"b\" c)"))
      (dolist (propertized '(stale covered))
        (with-temp-buffer
          (insert text)
          (funcall mode)
          (dolist (re '("" "a" "b\\w+" "\\_<[a-z]+\\_>" "\\s-+" "[[:space:]]"
                        "(\\(\\w+\\)" "\\bba" "z\\'" "^(" "\\(?:x\\)\\{2\\}" "[" "\\s\""))
            (dolist (spec '((1 nil nil nil) (5 20 t nil) (3 nil t 2) (25 nil t -1)
                            (20 5 t nil) (10 nil 1 nil) (1 nil t 0) (30 nil t 3)
                            (7 nil nil nil)))
              (dolist (fn '(re-search-forward re-search-backward
                            posix-search-forward posix-search-backward))
                (dolist (fold '(nil t))
                  (dolist (inhibit '(nil t))
                    (if (eq propertized 'stale)
                        (setq syntax-propertize--done -1)
                      (setq syntax-propertize--done (1+ (point-max))))
                    (goto-char (min (point-max) (car spec)))
                    (set-match-data (list 1 1))
                    (let ((case-fold-search fold)
                          (inhibit-changing-match-data inhibit))
                      (push (list fn re spec fold inhibit
                                  (condition-case err (apply fn re (cdr spec))
                                    (error (list 'signal err)))
                                  (point)
                                  (match-data t))
                            out)))))))))))
  (nreverse out))
"#;

/// `looking-at` at every position, with and without INHIBIT-MODIFY.
const LOOKING_AT_MATRIX: &str = r#"
(let ((out nil))
  (dolist (mode '(fundamental-mode emacs-lisp-mode))
    (dolist (text '("foo bar baz\n(defun x () \"str\" ; c\n  (car y))\n"
                    "\u00c0\u00c9 \u6f22\u5b57 abc_def-ghi\n(a \"b\" c)"))
      (dolist (propertized '(stale covered))
        (with-temp-buffer
          (insert text)
          (funcall mode)
          (dolist (re '("" "a" "b\\w+" "\\_<[a-z]+\\_>" "\\s-+" "[[:space:]]"
                        "(\\(\\w+\\)" "\\bba" "z\\'" "^(" "\\(a\\)?\\(b\\)?" "[" "\\s\""))
            (dolist (pos '(1 2 5 9 13 20 30 1000))
              (dolist (inhibit-arg '(nil t))
                (dolist (fold '(nil t))
                  (if (eq propertized 'stale)
                      (setq syntax-propertize--done -1)
                    (setq syntax-propertize--done (1+ (point-max))))
                  (goto-char (min (point-max) pos))
                  (set-match-data (list 1 1))
                  (let ((case-fold-search fold))
                    (push (list re pos inhibit-arg fold
                                (condition-case err (looking-at re inhibit-arg)
                                  (error (list 'signal err)))
                                (point)
                                (match-data t))
                          out))))))))))
  (nreverse out))
"#;

/// `string-match` over ASCII, multibyte, unibyte and propertized strings.
const STRING_MATCH_MATRIX: &str = r#"
(let ((out nil)
      (propertized (let ((s (copy-sequence "ab-cd ef")))
                     (put-text-property 2 3 'syntax-table (string-to-syntax "w") s)
                     s)))
  (dolist (mode '(fundamental-mode emacs-lisp-mode))
    (with-temp-buffer
      (funcall mode)
      (dolist (lookup '(nil t))
        (setq-local parse-sexp-lookup-properties lookup)
        (dolist (string (list "foo bar baz" "ÀÉ 漢字 abc_def"
                              (string-to-unibyte "ab\377cd") propertized ""))
          (dolist (re '("" "a" "b\\w+" "\\_<[a-z]+\\_>" "\\s-+" "[[:space:]]" "\\bcd"
                        "\\(a\\)?\\(b\\)?" "\\ca" "\\cC" "[" "z\\'" "\\w-\\w"))
            (dolist (start '(nil 0 1 -1 5 100))
              (dolist (inhibit-arg '(nil t))
                (dolist (fold '(nil t))
                  (dolist (inhibit '(nil t))
                    (set-match-data (list 1 1))
                    (let ((case-fold-search fold)
                          (inhibit-changing-match-data inhibit))
                      (push (list mode lookup re start inhibit-arg fold inhibit
                                  (condition-case err (string-match re string start inhibit-arg)
                                    (error (list 'signal err)))
                                  (match-data t))
                            out)))))))))))
  (nreverse out))
"#;

/// Literal searches over multibyte and unibyte buffers, with patterns of
/// either multibyteness.
const LITERAL_MATRIX: &str = r#"
(let ((out nil))
  (dolist (multibyte '(t nil))
    (with-temp-buffer
      (set-buffer-multibyte multibyte)
      (insert "abc été ABC \377 abc")
      (dolist (pattern (list "" "abc" "ABC" "ét" (string-to-unibyte "\377")
                             (string-to-multibyte "abc") "zzz"))
        (dolist (spec '((1 nil t nil) (1 nil t 2) (20 nil t -1) (5 12 t nil) (1 nil nil nil)))
          (dolist (fn '(search-forward search-backward))
            (dolist (fold '(nil t))
              (goto-char (min (point-max) (car spec)))
              (set-match-data (list 1 1))
              (let ((case-fold-search fold))
                (push (list multibyte pattern spec fn fold
                            (condition-case err (apply fn pattern (cdr spec))
                              (error (list 'signal err)))
                            (point)
                            (match-data t))
                      out))))))))
  (nreverse out))
"#;

fn run_matrix(frontend: bool) -> Vec<String> {
    run_form(SEARCH_MATRIX, frontend)
}

fn run_form(form: &str, frontend: bool) -> Vec<String> {
    set_builtin_frontend_for_test(Some(frontend));
    let mut eval = runtime_startup_context();
    let result = eval.eval_str(form).expect("the matrix evaluates");
    set_builtin_frontend_for_test(None);
    neovm_value::value::list_to_vec(&result)
        .expect("a list of rows")
        .iter()
        .map(|row: &Value| crate::emacs_core::print::print_value(row))
        .collect()
}

#[test]
fn fast_buffer_searches_answer_like_the_general_path() {
    crate::test_utils::init_test_tracing();
    let general = run_matrix(false);
    let before = frontend_fast_calls_for_test();
    let fast = run_matrix(true);
    let fast_calls = frontend_fast_calls_for_test() - before;
    assert_eq!(general.len(), fast.len());
    assert!(general.len() > 5_000, "{} rows", general.len());
    for (index, (general, fast)) in general.iter().zip(&fast).enumerate() {
        assert_eq!(fast, general, "row {index} differs");
    }
    // The matrix must actually exercise the fast path, and also leave some
    // calls to the general path (stale `syntax-propertize--done` under
    // `emacs-lisp-mode`, COUNT 0, a malformed pattern).
    assert!(
        fast_calls > general.len() / 2,
        "only {fast_calls} of {} calls took the fast path",
        general.len()
    );
    assert!(fast_calls < general.len(), "every call took the fast path");
}

#[test]
fn fast_looking_at_answers_like_the_general_path() {
    crate::test_utils::init_test_tracing();
    let general = run_form(LOOKING_AT_MATRIX, false);
    let before = frontend_fast_calls_for_test();
    let before_general = frontend_general_fallbacks_for_test();
    let fast = run_form(LOOKING_AT_MATRIX, true);
    let fast_calls = frontend_fast_calls_for_test() - before;
    let general_fallbacks = frontend_general_fallbacks_for_test() - before_general;
    assert_eq!(general.len(), fast.len());
    assert!(general.len() > 3_000, "{} rows", general.len());
    for (index, (general, fast)) in general.iter().zip(&fast).enumerate() {
        assert_eq!(fast, general, "row {index} differs");
    }
    assert!(
        fast_calls > general.len() / 2,
        "only {fast_calls} of {} calls took the fast path",
        general.len()
    );
    // `frontend_fast_calls_for_test` also counts internal fast searches
    // executed inside `emacs-lisp-mode` and `elisp-mode-syntax-propertize`,
    // so check general-path fallbacks directly to verify that stale
    // `syntax-propertize--done` cases still fall through to `AnchoredPropertize`.
    assert!(
        general_fallbacks > 0,
        "no `looking-at` call fell through to the general path"
    );
}

#[test]
fn fast_string_match_answers_like_the_general_path() {
    crate::test_utils::init_test_tracing();
    let general = run_form(STRING_MATCH_MATRIX, false);
    let before = frontend_fast_calls_for_test();
    let fast = run_form(STRING_MATCH_MATRIX, true);
    let fast_calls = frontend_fast_calls_for_test() - before;
    assert_eq!(general.len(), fast.len());
    assert!(general.len() > 10_000, "{} rows", general.len());
    for (index, (general, fast)) in general.iter().zip(&fast).enumerate() {
        assert_eq!(fast, general, "row {index} differs");
    }
    assert!(
        fast_calls > general.len() / 2,
        "only {fast_calls} of {} calls took the fast path",
        general.len()
    );
}

#[test]
fn failed_string_search_changes_source_in_both_frontends() {
    crate::test_utils::init_test_tracing();
    let form = r#"(let (out)
      (dolist (fn '(string-match posix-string-match))
        (dolist (global '(nil t))
          (dolist (arg '(nil t))
            (with-temp-buffer
              (insert "aébc")
              (goto-char 1)
              (re-search-forward "\\(éb\\)")
              (let ((inhibit-changing-match-data global))
                (funcall fn "zzz" "q" nil arg))
              (push (list (match-beginning 0) (match-end 0)
                          (match-beginning 1) (match-end 1)
                          (bufferp (car (last (match-data t))))) out)))))
      (nreverse out))"#;
    // GNU search.c:422-427: source changes without shifting registers.
    let expected = [
        "(2 4 2 4 nil)",
        "(2 4 2 4 t)",
        "(2 4 2 4 t)",
        "(2 4 2 4 t)",
        "(2 4 2 4 nil)",
        "(2 4 2 4 t)",
        "(2 4 2 4 t)",
        "(2 4 2 4 t)",
    ];
    for frontend in [false, true] {
        assert_eq!(run_form(form, frontend), expected, "frontend {frontend}");
    }
}

#[test]
fn failed_string_search_retains_indices_for_extraction_in_both_frontends() {
    crate::test_utils::init_test_tracing();
    // GNU search.c:422-427 keeps the numbers even when interpreted as string indices.
    let form = r#"(with-temp-buffer
      (insert "aébc") (goto-char 1) (re-search-forward "\\(éb\\)")
      (string-match "zzz" "q")
      (let ((before (list (match-data t) (match-string 1 "uvwxyz"))))
        (match-data--translate -2)
        (list before (match-data t) (match-string 1 "uvwxyz"))))"#;
    for frontend in [false, true] {
        assert_eq!(
            run_form(form, frontend),
            ["((2 4 2 4) \"wx\")", "(0 2 0 2)", "\"uv\""],
            "frontend {frontend}"
        );
    }
}

#[test]
fn literal_searches_answer_alike_with_the_knob_on_and_off() {
    crate::test_utils::init_test_tracing();
    let general = run_form(LITERAL_MATRIX, false);
    let fast = run_form(LITERAL_MATRIX, true);
    assert_eq!(general.len(), fast.len());
    assert!(general.len() > 200, "{} rows", general.len());
    for (index, (general, fast)) in general.iter().zip(&fast).enumerate() {
        assert_eq!(fast, general, "row {index} differs");
    }
}

#[test]
fn the_knob_turns_the_fast_path_off() {
    crate::test_utils::init_test_tracing();
    let mut eval = runtime_startup_context();
    let form = r#"(with-temp-buffer (insert "abc abc") (goto-char 1)
                    (list (re-search-forward "[b]" nil t) (re-search-backward "[a]" nil t)))"#;
    for (frontend, expected_calls) in [(false, 0), (true, 2)] {
        set_builtin_frontend_for_test(Some(frontend));
        let before = frontend_fast_calls_for_test();
        let result = eval.eval_str(form).expect("searches evaluate");
        let calls = frontend_fast_calls_for_test() - before;
        set_builtin_frontend_for_test(None);
        assert_eq!(crate::emacs_core::print::print_value(&result), "(3 1)");
        assert_eq!(calls, expected_calls, "frontend {frontend}");
    }
}
