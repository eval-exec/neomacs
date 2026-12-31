//! Oracle parity tests for GNU `scan_words` (src/syntax.c): `forward-word` and
//! the word-casing commands.

use crate::common::assert_oracle_parity_expect;

/// Evaluate BODY with `run-row` defined. `(run-row TEXT START FORM...)` returns
/// the value of the last FORM, or the error, and what `note` recorded.
fn with_rows(body: &str) -> String {
    format!(
        r#"
(progn
  (defvar word-motion-log)
  (defun word-motion-note (a b) (setq word-motion-log (cons (list a b) word-motion-log)))
  (let ((run-row
         (lambda (text start function)
           (let ((word-motion-log nil))
             (with-temp-buffer
               (insert text)
               (goto-char (if (eq start 'end) (point-max) start))
               (let ((value (condition-case err (funcall function) (error err))))
                 (list value (point) (reverse word-motion-log))))))))
    {body}))"#
    )
}

#[test]
fn oracle_words_include_escapes() {
    let form = with_rows(
        r#"(let (rows)
             (dolist (words-include-escapes '(nil t))
               (dolist (count '(1 2 -1 -2))
                 (push (funcall run-row "ab\\cd \\\\ ef" (if (> count 0) 1 'end)
                                (lambda ()
                                  (set-syntax-table (make-syntax-table))
                                  (modify-syntax-entry ?\\ "\\")
                                  (forward-word count)))
                       rows)))
             (reverse rows))"#,
    );
    assert_oracle_parity_expect(
        &form,
        expect_test::expect![[
            r#""OK ((t 3 nil) (t 6 nil) (t 10 nil) (t 4 nil) (t 6 nil) (t 9 nil) (t 10 nil) (t 7 nil))""#
        ]],
    );
}

#[test]
fn oracle_word_boundary_function_decides_where_the_word_ends() {
    let form = with_rows(
        r#"(progn
             (fset 'word-motion-nil (lambda (a b) (word-motion-note a b) nil))
             (fset 'word-motion-far (lambda (a b) (word-motion-note a b) 1000))
             (fset 'word-motion-same (lambda (a b) (word-motion-note a b) a))
             (fset 'word-motion-next (lambda (a b) (word-motion-note a b) (if (< a b) (+ a 2) (- a 1))))
             (fset 'word-motion-move (lambda (a b) (word-motion-note a b) (goto-char (point-min)) nil))
             (fset 'word-motion-kill (lambda (a b) (word-motion-note a b) (delete-region 1 (point-max)) nil))
             (let (rows)
               (dolist (function '(word-motion-nil word-motion-far word-motion-same word-motion-next
                                   word-motion-move word-motion-kill word-motion-unbound))
                 (let ((find-word-boundary-function-table (make-char-table nil)))
                   (dolist (character '(?h ?b ?x ?z))
                     (aset find-word-boundary-function-table character function))
                   ;; Where a second word would start in a buffer that the
                   ;; function emptied, GNU reads the memory of the old text.
                   (dolist (count (if (eq function 'word-motion-kill) '(1 -1) '(1 2 -1)))
                     (push (funcall run-row "hello bcd xyz" (if (> count 0) 1 'end)
                                    (lambda () (forward-word count)))
                           rows))))
               (reverse rows)))"#,
    );
    assert_oracle_parity_expect(
        &form,
        expect_test::expect![[
            r#""OK ((t 2 ((1 14))) (t 6 ((1 14))) (t 13 ((13 1))) (t 2 ((1 14))) (t 6 ((1 14))) (t 13 ((13 1))) (t 2 ((1 14))) (t 6 ((1 14))) (t 13 ((13 1))) (t 3 ((1 14))) (t 6 ((1 14))) (t 12 ((13 1))) (t 2 ((1 14))) (t 6 ((1 14))) (t 13 ((13 1))) ((args-out-of-range 2) 1 ((1 14))) ((args-out-of-range 13) 1 ((13 1))) (t 6 nil) (t 10 nil) (t 11 nil))""#
        ]],
    );
}

#[test]
fn oracle_word_boundary_function_errors_are_not_caught() {
    let form = with_rows(
        r#"(progn
             (fset 'word-motion-fail (lambda (a b) (word-motion-note a b) (error "Boom")))
             (let ((find-word-boundary-function-table (make-char-table nil)))
               (aset find-word-boundary-function-table ?h 'word-motion-fail)
               (aset find-word-boundary-function-table ?b (lambda (a b) 3))
               (list (funcall run-row "hello bcd" 1 (lambda () (forward-word 1)))
                     (funcall run-row "hello bcd" 1 (lambda () (upcase-word 1)))
                     (funcall run-row "bcd" 1
                              (lambda () (condition-case err (forward-word 1) (error (car err))))))))"#,
    );
    assert_oracle_parity_expect(
        &form,
        expect_test::expect![[
            r#""OK (((error \"Boom\") 1 ((1 10))) ((error \"Boom\") 1 ((1 10))) (wrong-type-argument 1 nil))""#
        ]],
    );
}

#[test]
fn oracle_word_casing_uses_the_word_scanner() {
    let form = with_rows(
        r#"(progn
             (fset 'word-motion-next (lambda (a b) (word-motion-note a b) (+ a 2)))
             (let ((find-word-boundary-function-table (make-char-table nil)) rows)
               (aset find-word-boundary-function-table ?H 'word-motion-next)
               (dolist (command '(upcase-word downcase-word capitalize-word kill-word))
                 (push (funcall run-row "HELLo bcd" 1
                                (lambda () (funcall command 1) (buffer-string)))
                       rows))
               (list rows
                     (funcall run-row "abc" 'end (lambda () (upcase-word 0) (buffer-string)))
                     (funcall run-row "abc" 1 (lambda () (upcase-word 'a)))
                     (funcall run-row "abc" 1 (lambda () (forward-word 1.0))))))"#,
    );
    assert_oracle_parity_expect(
        &form,
        expect_test::expect![[
            r#""OK (((\"LLo bcd\" 1 ((1 10))) (\"HeLLo bcd\" 3 ((1 10))) (\"heLLo bcd\" 3 ((1 10))) (\"HELLo bcd\" 3 ((1 10)))) (\"abc\" 4 nil) ((wrong-type-argument fixnump a) 1 nil) ((wrong-type-argument fixnump 1.0) 1 nil))""#
        ]],
    );
}

/// GNU applies `syntax-table` properties only as far as the scan goes.
#[test]
fn oracle_word_motion_propertizes_as_far_as_it_scans() {
    let form = with_rows(
        r#"(let ((original (symbol-function 'internal--syntax-propertize)) rows)
             (unwind-protect
                 (progn
                   (fset 'internal--syntax-propertize
                         (lambda (end)
                           (word-motion-note 'propertize end)
                           (setq syntax-propertize--done (min (point-max) (+ end 3)))))
                   (dolist (start '(1 5 end))
                     (dolist (count '(1 2 9 -1 -2 0))
                       (push (funcall run-row "aa.bb.cc.dd ee ff" start
                                      (lambda ()
                                        (setq-local parse-sexp-lookup-properties t
                                                    syntax-propertize--done 1)
                                        (put-text-property 3 4 'syntax-table '(2))
                                        (forward-word count)))
                             rows))))
               (fset 'internal--syntax-propertize original))
             (reverse rows))"#,
    );
    assert_oracle_parity_expect(
        &form,
        expect_test::expect![[
            r#""OK ((t 6 ((propertize 2) (propertize 6))) (t 9 ((propertize 2) (propertize 6) (propertize 10))) (nil 18 ((propertize 2) (propertize 6) (propertize 10) (propertize 14) (propertize 18))) (nil 1 nil) (nil 1 nil) (t 1 nil) (t 6 ((propertize 6))) (t 9 ((propertize 6) (propertize 10))) (nil 18 ((propertize 6) (propertize 10) (propertize 14) (propertize 18))) (t 1 ((propertize 5))) (nil 1 ((propertize 5))) (t 5 ((propertize 5))) (nil 18 ((propertize 18))) (nil 18 ((propertize 18))) (nil 18 ((propertize 18))) (t 16 ((propertize 18))) (t 13 ((propertize 18))) (t 18 ((propertize 18))))""#
        ]],
    );
}
