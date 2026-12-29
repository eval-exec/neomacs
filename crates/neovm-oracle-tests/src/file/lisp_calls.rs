//! Oracle parity tests for the Lisp functions that reading and writing a file
//! calls, and for the values it takes from them.
//!
//! GNU `src/fileio.c` walks `after-insert-file-functions` and
//! `write-region-annotate-functions` itself, as live lists. It merges the
//! annotation lists destructively and reads an element only when it writes
//! the text there. `choose_write_coding_system` picks the coding system.

use crate::common::assert_oracle_parity_expect;

/// Evaluate BODY for each element `it` of CASES, and return the values or
/// errors and what `note` recorded.
///
/// `file` holds two lines of text and `out` can be written. `written` returns
/// the bytes of `out`.
fn for_each_case(definitions: &str, cases: &str, body: &str) -> String {
    format!(
        r#"
(require 'cl-lib)
(let* ((directory (make-temp-file "lisp-calls-" t))
       (file (expand-file-name "in.txt" directory))
       (out (expand-file-name "out.txt" directory))
       (log nil) (results nil))
  (cl-letf (((symbol-function 'note) (lambda (item) (push item log) nil))
            ((symbol-function 'written)
             (lambda ()
               (with-temp-buffer
                 (set-buffer-multibyte nil)
                 (insert-file-contents-literally out)
                 (buffer-string)))))
    (unwind-protect
        (progn
          (let ((coding-system-for-write 'utf-8-unix))
            (write-region "hello\nworld\n" nil file nil 'silent))
          {definitions}
          (dolist (it {cases})
            (setq log nil)
            (let ((value (condition-case err (progn {body}) (error err))))
              (push (list value (reverse log)) results)))
          (nreverse results))
      (delete-directory directory t))))"#
    )
}

#[test]
fn oracle_after_insert_file_functions_is_a_live_list_and_not_a_hook() {
    let form = for_each_case(
        r#"(fset 'lc-a (lambda (n) (note (list 'a n))))
           (fset 'lc-b (lambda (n) (note (list 'b n))))"#,
        r#"(let ((circular (list 'lc-a 'lc-b)) (cut (list nil 'lc-b)))
             (setcdr (cdr circular) circular)
             (setcar cut (lambda (_) (setcdr cut (list 'lc-a)) nil))
             (list '(t) '(lc-a t) 'lc-a '(lc-a . lc-b) 7 '(lc-a nil) cut circular))"#,
        r#"(with-temp-buffer
             (setq-local after-insert-file-functions it)
             (let ((print-circle t)
                   (value (condition-case err (cdr (insert-file-contents file))
                            (circular-list 'circular))))
               value))"#,
    );
    assert_oracle_parity_expect(
        &form,
        expect_test::expect![[
            r#""OK (((void-function t) nil) ((void-function t) ((a 12))) ((12) nil) ((12) ((a 12))) ((12) nil) ((void-function nil) ((a 12))) ((12) ((a 12))) (circular ((a 12) (b 12) (a 12) (b 12))))""#
        ]],
    );
}

#[test]
fn oracle_reading_a_file_checks_every_coding_system_value() {
    let form = for_each_case(
        "",
        r#"'(nosuch-coding "utf-8" 5 (utf-8) t latin-1-unix nil)"#,
        r#"(let ((read (lambda (text)
                          (with-temp-buffer
                            (insert text)
                            (condition-case err
                                (progn (insert-file-contents file) last-coding-system-used)
                              (error err))))))
             (list
              (let ((set-auto-coding-function (lambda (_ size) (note size) it)))
                (list (funcall read "") (funcall read "x")))
              (let ((coding-system-for-read it))
                (list (funcall read "") (funcall read "x")))))"#,
    );
    assert_oracle_parity_expect(
        &form,
        expect_test::expect![[
            r#""OK ((((utf-8-unix utf-8-unix) ((coding-system-error nosuch-coding) (coding-system-error nosuch-coding))) nil) (((utf-8-unix utf-8-unix) ((wrong-type-argument symbolp \"utf-8\") (wrong-type-argument symbolp \"utf-8\"))) nil) (((utf-8-unix utf-8-unix) ((wrong-type-argument symbolp 5) (wrong-type-argument symbolp 5))) nil) (((utf-8-unix utf-8-unix) ((wrong-type-argument symbolp (utf-8)) (wrong-type-argument symbolp (utf-8)))) nil) (((utf-8-unix utf-8-unix) ((coding-system-error t) (coding-system-error t))) nil) (((utf-8-unix utf-8-unix) (latin-1-unix latin-1-unix)) nil) (((utf-8-unix utf-8-unix) (undecided-unix undecided-unix)) nil))""#
        ]],
    );
}

#[test]
fn oracle_write_annotations_are_merged_and_read_as_a_list() {
    let form = for_each_case(
        "",
        r#"(list (list (cons 2 "X")) 5 "str" [1 2] 'sym (cons (cons 2 "X") 3) (list 3) (list nil)
                 (list (cons 'a "Q")) (list (cons 4 "D") (cons 2 "B")) (list (cons 2 'x))
                 (list (cons "s" "t")) (list (cons 3 "Q") (cons 3 "R")))"#,
        r#"(let ((write
                   (lambda (functions)
                     (with-temp-buffer
                       (insert "abcdef")
                       (condition-case err
                           (let ((write-region-annotate-functions functions)
                                 (coding-system-for-write 'utf-8-unix))
                             (write-region nil nil out nil 'silent)
                             (written))
                         (error err)))))
                 (previous (list (cons 3 "P"))))
             (list
              (funcall write (list (lambda (_ _) (copy-tree it))))
              (funcall write
                       (list (lambda (_ _) previous)
                             (lambda (_ _) it)
                             (lambda (_ _)
                               (note (copy-tree write-region-annotations-so-far)))))
              previous))"#,
    );
    assert_oracle_parity_expect(
        &form,
        expect_test::expect![[
            r#""OK (((\"aXbcdef\" \"aXbPcdef\" ((3 . \"P\"))) (((2 . \"X\") (3 . \"P\")))) (((wrong-type-argument sequencep 5) (wrong-type-argument sequencep 5) ((3 . \"P\"))) nil) ((\"\" (wrong-type-argument listp \"str\") ((3 . \"P\"))) nil) ((\"\" (wrong-type-argument listp [1 2]) ((3 . \"P\"))) nil) (((wrong-type-argument sequencep sym) (wrong-type-argument sequencep sym) ((3 . \"P\"))) nil) (((wrong-type-argument listp 3) (wrong-type-argument listp 3) ((3 . \"P\"))) nil) ((\"abcdef\" (wrong-type-argument listp 3) ((3 . \"P\"))) nil) ((\"abcdef\" (wrong-type-argument number-or-marker-p nil) ((3 . \"P\"))) nil) ((\"abcdef\" (wrong-type-argument number-or-marker-p a) ((3 . \"P\"))) nil) ((\"abcDdef\" \"abPcDdef\" ((3 . \"P\") (4 . \"D\") (2 . \"B\"))) (((3 . \"P\") (4 . \"D\") (2 . \"B\")))) ((\"abcdef\" \"abPcdef\" ((3 . \"P\"))) (((2 . x) (3 . \"P\")))) ((\"abcdef\" (wrong-type-argument number-or-marker-p \"s\") ((3 . \"P\"))) nil) ((\"abQRcdef\" \"abQRPcdef\" ((3 . \"P\"))) (((3 . \"Q\") (3 . \"R\") (3 . \"P\")))))""#
        ]],
    );
}

#[test]
fn oracle_write_annotate_functions_splice_the_default_value_once() {
    let form = for_each_case(
        r#"(fset 'lc-g (lambda (_ _) (note 'g)))
           (fset 'lc-h (lambda (_ _) (note 'h)))"#,
        "'((t) (lc-h t) (t lc-h) (t t) lc-h (lc-h . lc-g) 7 (nosuch) (nil))",
        r#"(let ((saved (default-value 'write-region-annotate-functions)))
             (unwind-protect
                 (with-temp-buffer
                   (insert "abc")
                   (setq-default write-region-annotate-functions '(lc-g))
                   (setq-local write-region-annotate-functions it)
                   (let ((coding-system-for-write 'utf-8-unix))
                     (write-region nil nil out nil 'silent))
                   (written))
               (setq-default write-region-annotate-functions saved)))"#,
    );
    assert_oracle_parity_expect(
        &form,
        expect_test::expect![[
            r#""OK ((\"abc\" (g)) (\"abc\" (h g)) (\"abc\" (g h)) ((void-function t) (g)) (\"abc\" nil) (\"abc\" (h)) (\"abc\" nil) ((void-function nosuch) nil) ((void-function nil) nil))""#
        ]],
    );
}

#[test]
fn oracle_write_region_uses_file_coding_system_alist() {
    let form = for_each_case(
        "(fset 'lc-select (lambda (&rest arguments) (note arguments) (nth 2 arguments)))",
        r#"'(latin-1-unix (utf-8 . latin-1-dos) (utf-8) nosuch-coding (utf-8 . nosuch-coding)
              (utf-8 . 5) (utf-8 . "x") (undecided . raw-text-unix) lc-function)"#,
        r#"(let ((file-coding-system-alist (list (cons "out\\.txt" it)))
                 (coding-system-for-write nil))
             (mapcar
              (lambda (case)
                (with-temp-buffer
                  (insert "abé\n")
                  (when (car case) (setq buffer-file-coding-system 'utf-8-unix))
                  (condition-case err
                      (let ((select-safe-coding-system-function (nth 1 case)))
                        (cl-letf (((symbol-function 'lc-function)
                                   (lambda (arguments)
                                     (note (list (car arguments) (nth 1 arguments)
                                                 (nth 2 arguments) (nth 4 arguments)
                                                 (nth 5 arguments)))
                                     'latin-1-unix))
                                  ((symbol-function 'lc-select)
                                   (lambda (start end default accept name)
                                     (note (list start end default accept
                                                 (file-name-nondirectory name)))
                                     default)))
                          (write-region nil nil out nil 'silent))
                        (list last-coding-system-used (written)))
                    (error err))))
              '((nil lc-select) (nil lc-undefined) (t lc-select))))"#,
    );
    assert_oracle_parity_expect(
        &form,
        expect_test::expect![[
            r#""OK ((((latin-1-unix \"ab�\\n\") (latin-1-unix \"ab�\\n\") (utf-8-unix \"abé\\n\")) ((1 5 latin-1-unix nil \"out.txt\") (1 5 utf-8-unix nil \"out.txt\"))) (((latin-1-dos \"ab�\\r\\n\") (latin-1-dos \"ab�\\r\\n\") (utf-8-unix \"abé\\n\")) ((1 5 latin-1-dos nil \"out.txt\") (1 5 utf-8-unix nil \"out.txt\"))) (((utf-8-unix \"abé\\n\") (utf-8-unix \"abé\\n\") (utf-8-unix \"abé\\n\")) ((1 5 utf-8-unix nil \"out.txt\") (1 5 utf-8-unix nil \"out.txt\"))) (((utf-8-unix \"abé\\n\") (utf-8-unix \"abé\\n\") (utf-8-unix \"abé\\n\")) ((1 5 utf-8-unix nil \"out.txt\") (1 5 utf-8-unix nil \"out.txt\"))) (((coding-system-error nosuch-coding) (coding-system-error nosuch-coding) (utf-8-unix \"abé\\n\")) ((1 5 utf-8-unix nil \"out.txt\"))) (((wrong-type-argument symbolp 5) (wrong-type-argument symbolp 5) (utf-8-unix \"abé\\n\")) ((1 5 utf-8-unix nil \"out.txt\"))) (((wrong-type-argument symbolp \"x\") (wrong-type-argument symbolp \"x\") (utf-8-unix \"abé\\n\")) ((1 5 utf-8-unix nil \"out.txt\"))) (((raw-text-unix \"abé\\n\") (raw-text-unix \"abé\\n\") (utf-8-unix \"abé\\n\")) ((1 5 utf-8-unix nil \"out.txt\"))) (((latin-1-unix \"ab�\\n\") (latin-1-unix \"ab�\\n\") (utf-8-unix \"abé\\n\")) ((write-region 1 5 nil silent) (1 5 latin-1-unix nil \"out.txt\") (write-region 1 5 nil silent) (1 5 utf-8-unix nil \"out.txt\"))))""#
        ]],
    );
}

#[test]
fn oracle_write_region_checks_what_the_coding_selector_returns() {
    let form = for_each_case(
        "",
        r#"'(nil "utf-8" 5 nosuch-coding (utf-8) latin-1-unix utf-8-dos t raw-text-unix)"#,
        r#"(mapcar
            (lambda (for-write)
              (with-temp-buffer
                (insert "abé\n")
                (setq buffer-file-coding-system 'utf-8-unix)
                (condition-case err
                    (cl-letf (((symbol-function 'lc-select)
                               (lambda (start end default &rest _)
                                 (note (list start end default))
                                 it)))
                      (let ((select-safe-coding-system-function 'lc-select)
                            (coding-system-require-warning t)
                            (coding-system-for-write for-write))
                        (write-region nil nil out nil 'silent))
                      (list last-coding-system-used (written)))
                  (error err))))
            '(nil utf-8-unix nosuch-coding "utf-8" 5))"#,
    );
    assert_oracle_parity_expect(
        &form,
        expect_test::expect![[
            r#""OK ((((raw-text-unix \"abé\\n\") (raw-text-unix \"abé\\n\") (raw-text-unix \"abé\\n\") (raw-text-unix \"abé\\n\") (raw-text-unix \"abé\\n\")) ((1 5 utf-8-unix) (1 5 (t utf-8-unix)) (1 5 (t nosuch-coding)) (1 5 (t \"utf-8\")) (1 5 (t 5)))) (((wrong-type-argument symbolp \"utf-8\") (wrong-type-argument symbolp \"utf-8\") (wrong-type-argument symbolp \"utf-8\") (wrong-type-argument symbolp \"utf-8\") (wrong-type-argument symbolp \"utf-8\")) ((1 5 utf-8-unix) (1 5 (t utf-8-unix)) (1 5 (t nosuch-coding)) (1 5 (t \"utf-8\")) (1 5 (t 5)))) (((wrong-type-argument symbolp 5) (wrong-type-argument symbolp 5) (wrong-type-argument symbolp 5) (wrong-type-argument symbolp 5) (wrong-type-argument symbolp 5)) ((1 5 utf-8-unix) (1 5 (t utf-8-unix)) (1 5 (t nosuch-coding)) (1 5 (t \"utf-8\")) (1 5 (t 5)))) (((coding-system-error nosuch-coding) (coding-system-error nosuch-coding) (coding-system-error nosuch-coding) (coding-system-error nosuch-coding) (coding-system-error nosuch-coding)) ((1 5 utf-8-unix) (1 5 (t utf-8-unix)) (1 5 (t nosuch-coding)) (1 5 (t \"utf-8\")) (1 5 (t 5)))) (((wrong-type-argument symbolp (utf-8)) (wrong-type-argument symbolp (utf-8)) (wrong-type-argument symbolp (utf-8)) (wrong-type-argument symbolp (utf-8)) (wrong-type-argument symbolp (utf-8))) ((1 5 utf-8-unix) (1 5 (t utf-8-unix)) (1 5 (t nosuch-coding)) (1 5 (t \"utf-8\")) (1 5 (t 5)))) (((latin-1-unix \"ab�\\n\") (latin-1-unix \"ab�\\n\") (latin-1-unix \"ab�\\n\") (latin-1-unix \"ab�\\n\") (latin-1-unix \"ab�\\n\")) ((1 5 utf-8-unix) (1 5 (t utf-8-unix)) (1 5 (t nosuch-coding)) (1 5 (t \"utf-8\")) (1 5 (t 5)))) (((utf-8-dos \"abé\\r\\n\") (utf-8-dos \"abé\\r\\n\") (utf-8-dos \"abé\\r\\n\") (utf-8-dos \"abé\\r\\n\") (utf-8-dos \"abé\\r\\n\")) ((1 5 utf-8-unix) (1 5 (t utf-8-unix)) (1 5 (t nosuch-coding)) (1 5 (t \"utf-8\")) (1 5 (t 5)))) (((coding-system-error t) (coding-system-error t) (coding-system-error t) (coding-system-error t) (coding-system-error t)) ((1 5 utf-8-unix) (1 5 (t utf-8-unix)) (1 5 (t nosuch-coding)) (1 5 (t \"utf-8\")) (1 5 (t 5)))) (((raw-text-unix \"abé\\n\") (raw-text-unix \"abé\\n\") (raw-text-unix \"abé\\n\") (raw-text-unix \"abé\\n\") (raw-text-unix \"abé\\n\")) ((1 5 utf-8-unix) (1 5 (t utf-8-unix)) (1 5 (t nosuch-coding)) (1 5 (t \"utf-8\")) (1 5 (t 5)))))""#
        ]],
    );
}

#[test]
fn oracle_write_region_checks_the_coding_variables() {
    let form = for_each_case(
        "",
        r#"'(nosuch-coding "utf-8" 5 (utf-8) t raw-text-unix latin-1-dos)"#,
        r#"(mapcar
            (lambda (case)
              (with-temp-buffer
                (insert "ab\n")
                (set-buffer-multibyte (car case))
                (condition-case err
                    (let ((select-safe-coding-system-function (nth 1 case)))
                      (setq buffer-file-coding-system (if (nth 2 case) 'utf-8-unix it))
                      (let ((coding-system-for-write (and (nth 2 case) it)))
                        (write-region nil nil out nil 'silent))
                      (list last-coding-system-used (written)))
                  (error err))))
            '((t lc-undefined nil) (nil lc-undefined nil) (t lc-undefined t)
              (t 7 nil) (t 7 t)))"#,
    );
    assert_oracle_parity_expect(
        &form,
        expect_test::expect![[
            r#""OK ((((coding-system-error nosuch-coding) (coding-system-error nosuch-coding) (coding-system-error nosuch-coding) (coding-system-error nosuch-coding) (coding-system-error nosuch-coding)) nil) (((wrong-type-argument symbolp \"utf-8\") (wrong-type-argument symbolp \"utf-8\") (wrong-type-argument symbolp \"utf-8\") (wrong-type-argument symbolp \"utf-8\") (wrong-type-argument symbolp \"utf-8\")) nil) (((wrong-type-argument symbolp 5) (wrong-type-argument symbolp 5) (wrong-type-argument symbolp 5) (wrong-type-argument symbolp 5) (wrong-type-argument symbolp 5)) nil) (((wrong-type-argument symbolp (utf-8)) (wrong-type-argument symbolp (utf-8)) (wrong-type-argument symbolp (utf-8)) (wrong-type-argument symbolp (utf-8)) (wrong-type-argument symbolp (utf-8))) nil) (((coding-system-error t) (coding-system-error t) (coding-system-error t) (coding-system-error t) (coding-system-error t)) nil) (((raw-text-unix \"ab\\n\") (raw-text-unix \"ab\\n\") (raw-text-unix \"ab\\n\") (raw-text-unix \"ab\\n\") (raw-text-unix \"ab\\n\")) nil) (((latin-1-dos \"ab\\r\\n\") (latin-1-dos \"ab\\r\\n\") (latin-1-dos \"ab\\r\\n\") (wrong-type-argument symbolp 7) (latin-1-dos \"ab\\r\\n\")) nil))""#
        ]],
    );
}
