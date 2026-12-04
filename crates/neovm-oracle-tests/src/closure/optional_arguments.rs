//! GNU optional defaults across source, funcall, apply and byte-code callers.
//! ITU is off; byte-code witnesses do not claim native JIT entry.
use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

fn check(form: &str, expected: expect_test::Expect) {
    crate::common::assert_oracle_parity_under_envs_expect(
        form,
        &[
            &[
                ("NEOVM_ITU", "off"),
                ("NEOVM_JIT", "off"),
                ("NEOVM_JIT_THRESHOLD", "1"),
            ],
            &[
                ("NEOVM_ITU", "off"),
                ("NEOVM_JIT", "on"),
                ("NEOVM_JIT_THRESHOLD", "1"),
            ],
        ],
        expected,
    );
}

// Pinned GNU lread.c:2513-2560; fns.c:1543-1569; bytecode.c:750-822
#[test]
fn optional_reader_nil_end_adapters() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let expected = expect_test::expect![[r#""OK (t (x . 1) (x . 1) (x . 1) (x . 1) (x . 1))""#]];
    check(
        r##"(progn
  (require 'bytecomp)
  (let ((text "x") (start nil) (end nil)
        (compiled (byte-compile '(lambda (text start end)
                                  (read-from-string text start end)))))
    (unless (byte-code-function-p compiled) (error "Expected byte-code reader caller"))
    (list (byte-code-function-p compiled)
          (read-from-string text)
          (condition-case err (read-from-string text start end) (error err))
          (condition-case err (funcall 'read-from-string text start end) (error err))
          (condition-case err (apply 'read-from-string (list text start end)) (error err))
          (condition-case err (funcall compiled text start end) (error err)))))"##,
        expected,
    );
}

// Pinned GNU floatfns.c:103-122; bytecode.c:750-822
#[test]
fn optional_atan_nil_adapters() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let expected = expect_test::expect![[r#""OK (t t t t t t)""#]];
    check(
        r##"(progn
  (require 'bytecomp)
  (let ((value 1) (option nil)
        (compiled (byte-compile '(lambda (value option) (atan value option)))))
    (unless (byte-code-function-p compiled) (error "Expected byte-code atan caller"))
    (list (byte-code-function-p compiled)
          (condition-case err (= (atan value) (atan value option)) (error err))
          (condition-case err (= (atan value) (funcall 'atan value option)) (error err))
          (condition-case err (= (atan value) (apply 'atan (list value option))) (error err))
          (condition-case err (= (atan value) (funcall compiled value option)) (error err))
          (> (atan value 0) (atan value)))))"##,
        expected,
    );
}

// Pinned GNU floatfns.c:234-256; bytecode.c:750-822
#[test]
fn optional_log_nil_adapters() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let expected = expect_test::expect![[r#""OK (t t t t t t)""#]];
    check(
        r##"(progn
  (require 'bytecomp)
  (let ((value 8) (option nil)
        (compiled (byte-compile '(lambda (value option) (log value option)))))
    (unless (byte-code-function-p compiled) (error "Expected byte-code log caller"))
    (list (byte-code-function-p compiled)
          (condition-case err (= (log value) (log value option)) (error err))
          (condition-case err (= (log value) (funcall 'log value option)) (error err))
          (condition-case err (= (log value) (apply 'log (list value option))) (error err))
          (condition-case err (= (log value) (funcall compiled value option)) (error err))
          (= (log value 2) 3))))"##,
        expected,
    );
}

// Pinned GNU floatfns.c:77-81,103-122,234-256
#[test]
fn optional_number_invalid_nonnil_preserves_errors() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let expected = expect_test::expect![[
        r#""OK ((wrong-type-argument numberp invalid-option) (wrong-type-argument numberp invalid-option) (wrong-type-argument numberp invalid-option) (wrong-type-argument numberp invalid-option) (wrong-type-argument numberp invalid-option) (wrong-type-argument numberp invalid-option))""#
    ]];
    check(
        r##"(progn
  (require 'bytecomp)
  (let ((bad 'invalid-option)
        (atan-caller (byte-compile '(lambda (value option) (atan value option))))
        (log-caller (byte-compile '(lambda (value option) (log value option)))))
    (unless (and (byte-code-function-p atan-caller) (byte-code-function-p log-caller))
      (error "Expected byte-code numeric callers"))
    (list (condition-case err (atan 1 bad) (error err))
          (condition-case err (funcall 'atan 1 bad) (error err))
          (condition-case err (apply 'log (list 8 bad)) (error err))
          (condition-case err (log 8 bad) (error err))
          (condition-case err (funcall atan-caller 1 bad) (error err))
          (condition-case err (funcall log-caller 8 bad) (error err)))))"##,
        expected,
    );
}

// Pinned GNU lread.c:2513-2560; fns.c:1543-1569
#[test]
fn optional_reader_unicode_negative_bounds() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let expected = expect_test::expect![[r#""OK ((42 . 5) (42 . 5) (éλ . 2) (42 . 5) (éλ . 2))""#]];
    check(
        r##"(let ((text "éλ 42 z"))
  (list (condition-case err (read-from-string text 3 nil) (error err))
        (condition-case err (read-from-string text -4 nil) (error err))
        (read-from-string text 0 -5)
        (read-from-string text -4 -1)
        (condition-case err (read-from-string text nil nil) (error err))))"##,
        expected,
    );
}

// Pinned GNU lread.c:2552-2560; fns.c:1543-1569
#[test]
fn optional_reader_invalid_bounds_types() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let expected = expect_test::expect![[
        r#""OK ((wrong-type-argument integerp bad) (wrong-type-argument integerp bad) (args-out-of-range \"abc\" -4 nil) (args-out-of-range \"abc\" nil 4) (args-out-of-range \"abc\" 2 1))""#
    ]];
    check(
        r##"(let ((text "abc"))
  (list (condition-case err (read-from-string text 'bad nil) (error err))
        (condition-case err (read-from-string text nil 'bad) (error err))
        (condition-case err (read-from-string text -4 nil) (error err))
        (condition-case err (read-from-string text nil 4) (error err))
        (condition-case err (read-from-string text 2 1) (error err))))"##,
        expected,
    );
}

// Pinned GNU fns.c:1543-1574 checks both index types before combined bounds.
#[test]
fn optional_reader_checks_end_type_before_start_bounds() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let expected = expect_test::expect![[
        r#""OK ((wrong-type-argument integerp bad-end) (wrong-type-argument integerp bad-end) (wrong-type-argument integerp bad-start) (args-out-of-range \"abc\" -4 nil))""#
    ]];
    check(
        r##"(list
 (condition-case err (read-from-string "abc" -4 'bad-end) (error err))
 (condition-case err (read-from-string "abc" 4 'bad-end) (error err))
 (condition-case err (read-from-string "abc" 'bad-start 'bad-end) (error err))
 (condition-case err (read-from-string "abc" -4 nil) (error err)))"##,
        expected,
    );
}

// Pinned GNU fns.c:1543-1635
#[test]
fn optional_substring_nil_bounds_vector_control() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let expected = expect_test::expect![[r#""OK (\"éλz\" \"λz\" \"λ\" [a b c] [b c] \"éλz\")""#]];
    check(
        r##"(list (substring "éλz" nil nil)
      (substring "éλz" 1 nil)
      (substring "éλz" -2 -1)
      (substring [a b c] nil nil)
      (substring [a b c] 1 nil)
      (substring-no-properties "éλz" nil nil))"##,
        expected,
    );
}

// Pinned GNU search.c:370-399,442-478
#[test]
fn optional_string_match_nil_start_control() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let expected = expect_test::expect![[r#""OK (1 1 1 1 2)""#]];
    check(
        r##"(list (string-match "b" "abc")
      (string-match "b" "abc" nil)
      (string-match "b" "abc" nil nil)
      (match-beginning 0) (match-end 0))"##,
        expected,
    );
}

// Pinned GNU subr.el:5843-5866; fns.c:1577-1615
#[test]
fn optional_match_string_nil_vector_error_control() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let expected =
        expect_test::expect![[r#""OK ((\"b\" \"b\" \"b\") [b] (wrong-type-argument arrayp 1))""#]];
    check(
        r##"(let ((buffer-results
       (with-temp-buffer
         (insert "abc") (goto-char 1) (search-forward "b")
         (list (match-string 0) (match-string 0 nil)
               (match-string-no-properties 0 nil)))))
  (string-match "b" "abc")
  (list buffer-results
        (match-string 0 [a b c])
        (condition-case err (match-string 0 1) (error err))))"##,
        expected,
    );
}

// Pinned GNU fns.c:2442-2506,2469-2476
#[test]
fn optional_sort_supplied_nil_distinction_control() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let expected = expect_test::expect![[r#""OK ((1 2) (2 1) (1 2) (1 2))""#]];
    check(
        r##"(let ((copy (list 2 1)) (in-place (list 2 1)))
  (list (sort copy) copy (sort in-place nil) in-place))"##,
        expected,
    );
}

// Pinned GNU floatfns.c:103-122,234-256 validates required number first.
// Preservation control: GNU and unchanged C0 both passed before 0b.
#[test]
fn optional_number_required_validation_precedes_optional() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check(
        r###"(list
 (condition-case err (atan 'bad-required 'bad-option) (error err))
 (condition-case err (log 'bad-required 'bad-option) (error err)))"###,
        expect_test::expect![[
            r###""OK ((wrong-type-argument numberp bad-required) (wrong-type-argument numberp bad-required))""###
        ]],
    );
}
