//! GNU NIL defaults in text primitives, through ordinary Lisp callers.
//! Byte-code construction is asserted; no native JIT entry is claimed.
use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

fn check(form: &str, expected: expect_test::Expect) {
    crate::common::assert_oracle_parity_under_envs_expect(
        form,
        &[
            &[("NEOVM_ITU", "off"), ("NEOVM_JIT", "off")],
            &[("NEOVM_ITU", "off"), ("NEOVM_JIT", "on")],
        ],
        expected,
    );
}

// GNU charset.c:2071-2085 delegates to editfns.c:1038-1070 Fchar_after:
// NIL uses point; numeric positions respect the accessible buffer bounds.
#[test]
fn optional_charset_after_nil_defaults_and_controls() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check(
        r##"(with-temp-buffer
  (insert "A")
  (goto-char 1)
  (list
   (list (condition-case err (charset-after) (error err))
         (condition-case err (charset-after nil) (error err))
         (charset-after 1))
   (progn (goto-char (point-max))
          (list (charset-after)
                (condition-case err (charset-after nil) (error err))))
   (list (charset-after 0) (charset-after 99)
         (condition-case err (charset-after 'bad) (error err)))))"##,
        expect_test::expect![[
            r#""OK ((ascii ascii ascii) (nil nil) (nil nil (wrong-type-argument integer-or-marker-p bad)))""#
        ]],
    );
}

// GNU eval.c:3254-3311 supplies NIL to a fixed optional slot on every route.
#[test]
fn optional_charset_after_nil_callers() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check(
        r##"(progn
  (require 'bytecomp)
  (let ((compiled (byte-compile '(lambda (pos) (charset-after pos)))))
    (unless (byte-code-function-p compiled) (error "Expected byte-code charset caller"))
    (with-temp-buffer
      (insert "A")
      (goto-char 1)
      (list (byte-code-function-p compiled)
            (charset-after)
            (charset-after nil)
            (funcall 'charset-after nil)
            (apply 'charset-after '(nil))
            (funcall compiled nil)
            (progn (goto-char (point-max)) (charset-after nil))
            (funcall 'charset-after nil)
            (apply 'charset-after '(nil))
            (funcall compiled nil)))))"##,
        expect_test::expect![[r#""OK (t ascii ascii ascii ascii ascii nil nil nil nil)""#]],
    );
}

// GNU syntax.c:1278-1284 selects the current buffer table for NIL and the
// explicit table otherwise; both mutate the table and return NIL.
#[test]
fn optional_modify_syntax_entry_nil_defaults_and_controls() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check(
        r##"(with-temp-buffer
  (set-syntax-table (copy-syntax-table))
  (list
   (progn (modify-syntax-entry 120 "." (syntax-table))
          (list (condition-case err (modify-syntax-entry 120 "w") (error err))
                (char-syntax 120)))
   (progn (modify-syntax-entry 120 "." (syntax-table))
          (list (condition-case err (modify-syntax-entry 120 "w" nil) (error err))
                (char-syntax 120)))
   (progn (modify-syntax-entry 120 "." (syntax-table))
          (list (condition-case err (modify-syntax-entry 120 "w" (syntax-table)) (error err))
                (char-syntax 120)))
   (condition-case err (modify-syntax-entry 120 "w" 'bad) (error err))))"##,
        expect_test::expect![[
            r#""OK ((nil 119) (nil 119) (nil 119) (wrong-type-argument syntax-table-p bad))""#
        ]],
    );
}

// The observable mutation must also use the current table for a NIL slot
// delivered by funcall, apply or a byte-code caller.
#[test]
fn optional_modify_syntax_entry_nil_callers() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check(
        r##"(progn
  (require 'bytecomp)
  (let ((compiled (byte-compile '(lambda (char entry table)
                                  (modify-syntax-entry char entry table)))))
    (unless (byte-code-function-p compiled) (error "Expected byte-code syntax caller"))
    (with-temp-buffer
      (set-syntax-table (copy-syntax-table))
      (list
       (byte-code-function-p compiled)
       (progn (modify-syntax-entry 120 ".")
              (list (funcall 'modify-syntax-entry 120 "w" nil) (char-syntax 120)))
       (progn (modify-syntax-entry 120 ".")
              (list (apply 'modify-syntax-entry '(120 "w" nil)) (char-syntax 120)))
       (progn (modify-syntax-entry 120 ".")
              (list (funcall compiled 120 "w" nil) (char-syntax 120)))))))"##,
        expect_test::expect![[r#""OK (t (nil 119) (nil 119) (nil 119))""#]],
    );
}
