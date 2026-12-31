//! Syntax scans and the reader over characters that are no Unicode scalar
//! values: raw bytes and the codes above Unicode.
//!
//! GNU reads them with `FETCH_CHAR_AS_MULTIBYTE` (buffer.h:1391): the code of
//! the character as it is, and a raw byte for a high byte of a unibyte buffer.

use crate::common::assert_oracle_parity_expect;

/// Shared by the rows: an expression's value, or its error.
const TRY: &str = "(try (lambda (f) (condition-case e (funcall f) (error e))))";

#[test]
fn forward_comment_crosses_raw_bytes() {
    let form = format!(
        r##"(let* ({TRY} (table (make-syntax-table)))
  (modify-syntax-entry ?/ ". 14" table)
  (modify-syntax-entry ?* ". 23" table)
  (modify-syntax-entry ?\; "<" table)
  (modify-syntax-entry ?\n ">" table)
  (mapcar
   (lambda (case)
     (with-temp-buffer
       (set-buffer-multibyte (car case))
       (set-syntax-table table)
       (let ((raw (if (car case) (string-to-multibyte (cdr case)) (cdr case))))
         (insert "/* a" raw "b */ (x " raw " y) ;" raw "\nz \"q" raw "\" "))
       (list
        (progn (goto-char 1) (list (forward-comment 1) (point)))
        (progn (search-forward ")") (list (forward-comment 1) (point)))
        (progn (goto-char 1) (search-forward "*/") (list (forward-comment -1) (point)))
        (progn (goto-char (point-max)) (scan-sexps (point) -1))
        (progn (goto-char (point-max)) (scan-sexps (point) -2))
        (progn (goto-char 1) (search-forward "a") (list (forward-word 1) (point)))
        (progn (goto-char 1) (list (skip-syntax-forward "^w") (point)))
        (progn (goto-char 5) (list (skip-syntax-forward "w") (point)))
        (parse-partial-sexp 1 (point-max)))))
   '((t . "\324") (t . "\324\335") (nil . "\324") (nil . "\301\251")
     (nil . "\200") (nil . "\253"))))"##
    );
    let expect = expect_test::expect![[
        r#""OK (((t 10) (t 22) (t 1) 24 22 (t 6) (3 4) (2 7) (0 nil 24 nil nil nil 0 nil nil nil nil)) ((t 11) (t 25) (t 1) 27 25 (t 7) (3 4) (3 8) (0 nil 27 nil nil nil 0 nil nil nil nil)) ((t 10) (t 22) (t 1) 24 22 (t 6) (3 4) (2 7) (0 nil 24 nil nil nil 0 nil nil nil nil)) ((t 11) (t 25) (t 1) 27 25 (t 7) (3 4) (1 6) (0 nil 27 nil nil nil 0 nil nil nil nil)) ((t 10) (t 22) (t 1) 24 22 (t 6) (3 4) (2 7) (0 nil 24 nil nil nil 0 nil nil nil nil)) ((t 10) (t 22) (t 1) 24 22 (t 6) (3 4) (0 5) (0 nil 24 nil nil nil 0 nil nil nil nil)))""#
    ]];
    assert_oracle_parity_expect(&form, expect);
}

/// Parentheses, quotes, escapes and comments made of raw bytes, of codes above
/// Unicode, and of ordinary characters.
#[test]
fn syntax_entries_work_for_every_character_code() {
    let form = format!(
        r##"(let* ({TRY})
  (mapcar
   (lambda (codes)
     (let ((open (car codes)) (close (cadr codes)))
       (mapcar
        (lambda (entries)
          (let ((table (make-syntax-table)))
            (modify-syntax-entry open (car entries) table)
            (modify-syntax-entry close (cadr entries) table)
            (mapcar
             (lambda (text)
               (with-temp-buffer
                 (set-syntax-table table)
                 (insert text)
                 (list (funcall try (lambda () (scan-sexps 1 1)))
                       (funcall try (lambda () (scan-sexps (point-max) -1)))
                       (funcall try (lambda () (scan-lists 1 1 0)))
                       (progn (goto-char 1) (list (forward-comment 1) (point)))
                       (progn (goto-char (point-max)) (list (forward-comment -1) (point)))
                       (parse-partial-sexp 1 (point-max))
                       (parse-partial-sexp 1 3)
                       (parse-partial-sexp 3 (point-max) nil nil (parse-partial-sexp 1 3))
                       (progn (goto-char 1) (mapcar #'looking-at '("\\s\"" "\\s(" "\\s)" "\\s.")))
                       (syntax-after 1)
                       (char-syntax (char-after 1))
                       (matching-paren (char-after 1)))))
             (list (string open ?a ?\s ?b close ?c)
                   (string open ?a ?\s ?b open ?c)
                   (string ?a open ?b close)
                   (string close ?a open)
                   (string ?\( open ?\) ?a close ?\))))))
        (list (list (string ?\( close) (string ?\) open))
              '("\"" "\"") '("\\" "'") '("<" ">") '("." "_")))))
   '((#x3fffd4 #x3fffd5) (#x110000 #x110001) (#x4e00 #x4e01))))"##
    );
    let expect = expect_test::expect![[
        r#""OK ((((6 6 6 (nil 1) (nil 7) (0 nil 6 nil nil nil 0 nil nil nil nil) (1 1 2 nil nil nil 0 nil nil (1) nil) (0 nil 6 nil nil nil 0 nil nil nil nil) (nil t nil nil) (4 . 4194261) 40 4194261) ((scan-error \"Unbalanced parentheses\" 1 7) 6 (scan-error \"Unbalanced parentheses\" 1 7) (nil 1) (nil 7) (2 5 6 nil nil nil 0 nil nil (1 5) nil) (1 1 2 nil nil nil 0 nil nil (1) nil) (2 5 6 nil nil nil 1 nil nil (1 5) nil) (nil t nil nil) (4 . 4194261) 40 4194261) (2 2 5 (nil 1) (nil 5) (0 nil 2 nil nil nil 0 nil nil nil nil) (1 2 nil nil nil nil 0 nil nil (2) nil) (0 nil 2 nil nil nil 0 nil nil nil nil) (nil nil nil nil) (2) 119 nil) ((scan-error \"Containing expression ends prematurely\" 1 2) (scan-error \"Containing expression ends prematurely\" 3 3) (scan-error \"Containing expression ends prematurely\" 1 2) (nil 1) (nil 4) (0 3 nil nil nil nil -1 nil nil (3) nil) (-1 nil 2 nil nil nil -1 nil nil nil nil) (0 3 nil nil nil nil -1 nil nil (3) nil) (nil nil t nil) (5 . 4194260) 41 4194260) (6 (scan-error \"Unbalanced parentheses\" 6 1) 6 (nil 1) (nil 7) (-1 nil 1 nil nil nil -1 nil nil nil nil) (2 2 nil nil nil nil 0 nil nil (1 2) nil) (-1 nil 1 nil nil nil -1 nil nil nil nil) (nil t nil nil) (4 . 41) 40 41)) (((scan-error \"Unbalanced parentheses\" 1 7) 6 (scan-error \"Unbalanced parentheses\" 1 7) (nil 1) (nil 7) (0 nil nil 4194260 nil nil 0 nil 1 nil nil) (0 nil nil 4194260 nil nil 0 nil 1 nil nil) (0 nil nil 4194260 nil nil 0 nil 1 nil nil) (t nil nil nil) (7) 34 nil) (6 6 nil (nil 1) (nil 7) (0 nil 6 nil nil nil 0 nil nil nil nil) (0 nil nil 4194260 nil nil 0 nil 1 nil nil) (0 nil 6 nil nil nil 0 nil nil nil nil) (t nil nil nil) (7) 34 nil) (2 (scan-error \"Unbalanced parentheses\" 4 1) (scan-error \"Unbalanced parentheses\" 2 5) (nil 1) (nil 5) (0 nil 1 4194260 nil nil 0 nil 2 nil nil) (0 nil 1 4194260 nil nil 0 nil 2 nil nil) (0 nil nil 4194260 nil nil 0 nil 2 nil nil) (nil nil nil nil) (2) 119 nil) ((scan-error \"Unbalanced parentheses\" 1 4) (scan-error \"Unbalanced parentheses\" 3 1) (scan-error \"Unbalanced parentheses\" 1 4) (nil 1) (nil 4) (0 nil nil 4194261 nil nil 0 nil 1 nil nil) (0 nil nil 4194261 nil nil 0 nil 1 nil nil) (0 nil nil 4194261 nil nil 0 nil 1 nil nil) (t nil nil nil) (7) 34 nil) ((scan-error \"Unbalanced parentheses\" 1 7) (scan-error \"Unbalanced parentheses\" 6 1) (scan-error \"Unbalanced parentheses\" 1 7) (nil 1) (nil 7) (1 1 nil 4194260 nil nil 0 nil 2 (1) nil) (1 1 nil 4194260 nil nil 0 nil 2 (1) nil) (1 1 nil 4194260 nil nil 1 nil 2 (1) nil) (nil t nil nil) (4 . 41) 40 41)) ((3 4 nil (nil 1) (nil 7) (0 nil 4 nil nil nil 0 nil nil nil nil) (0 nil 1 nil nil nil 0 nil nil nil nil) (0 nil 4 nil nil nil 0 nil nil nil nil) (nil nil nil nil) (9) 92 nil) (3 4 nil (nil 1) (nil 7) (0 nil 4 nil nil nil 0 nil nil nil nil) (0 nil 1 nil nil nil 0 nil nil nil nil) (0 nil 4 nil nil nil 0 nil nil nil nil) (nil nil nil nil) (9) 92 nil) (5 1 nil (nil 1) (nil 5) (0 nil 1 nil nil nil 0 nil nil nil nil) (0 nil nil nil nil t 0 nil nil nil 9) (0 nil nil nil nil nil 0 nil nil nil nil) (nil nil nil nil) (2) 119 nil) ((scan-error \"Unbalanced parentheses\" 2 4) 1 (scan-error \"Unbalanced parentheses\" 3 4) (nil 1) (nil 4) (0 nil nil nil nil t 0 nil nil nil 9) (0 nil 2 nil nil nil 0 nil nil nil nil) (0 nil nil nil nil t 0 nil nil nil 9) (nil nil nil nil) (6) 39 nil) (7 1 7 (nil 1) (nil 7) (0 nil 1 nil nil nil 0 nil nil nil nil) (1 1 nil nil nil t 0 nil nil (1) 9) (0 nil 1 nil nil nil 0 nil nil nil nil) (nil t nil nil) (4 . 41) 40 41)) ((3 6 nil (t 6) (nil 7) (0 nil 6 nil nil nil 0 nil nil nil nil) (0 nil nil nil t nil 0 nil 1 nil nil) (0 nil 6 nil nil nil 0 nil nil nil nil) (nil nil nil nil) (11) 60 nil) (3 6 nil (nil 7) (nil 7) (0 nil nil nil t nil 0 nil 1 nil nil) (0 nil nil nil t nil 0 nil 1 nil nil) (0 nil nil nil t nil 0 nil 1 nil nil) (nil nil nil nil) (11) 60 nil) (2 3 nil (nil 1) (t 2) (0 nil 1 nil nil nil 0 nil nil nil nil) (0 nil 1 nil t nil 0 nil 2 nil nil) (0 nil nil nil nil nil 0 nil nil nil nil) (nil nil nil nil) (2) 119 nil) (3 2 nil (nil 1) (nil 4) (0 nil 2 nil t nil 0 nil 3 nil nil) (0 nil 2 nil nil nil 0 nil nil nil nil) (0 nil nil nil t nil 0 nil 3 nil nil) (nil nil nil nil) (12) 62 nil) (4 (scan-error \"Unbalanced parentheses\" 6 1) 4 (nil 1) (nil 7) (0 nil 1 nil nil nil 0 nil nil nil nil) (1 1 nil nil t nil 0 nil 2 (1) nil) (0 nil 1 nil nil nil 0 nil nil nil nil) (nil t nil nil) (4 . 41) 40 41)) ((3 4 nil (nil 1) (nil 7) (0 nil 4 nil nil nil 0 nil nil nil nil) (0 nil 2 nil nil nil 0 nil nil nil nil) (0 nil 4 nil nil nil 0 nil nil nil nil) (nil nil nil t) (1) 46 nil) (3 6 nil (nil 1) (nil 7) (0 nil 6 nil nil nil 0 nil nil nil nil) (0 nil 2 nil nil nil 0 nil nil nil nil) (0 nil 6 nil nil nil 0 nil nil nil nil) (nil nil nil t) (1) 46 nil) (2 3 nil (nil 1) (nil 5) (0 nil 3 nil nil nil 0 nil nil nil nil) (0 nil 1 nil nil nil 0 nil nil nil nil) (0 nil 3 nil nil nil 0 nil nil nil nil) (nil nil nil nil) (2) 119 nil) (3 1 nil (nil 1) (nil 4) (0 nil 1 nil nil nil 0 nil nil nil nil) (0 nil 1 nil nil nil 0 nil nil nil nil) (0 nil nil nil nil nil 0 nil nil nil nil) (nil nil nil nil) (3) 95 nil) (4 (scan-error \"Unbalanced parentheses\" 6 1) 4 (nil 1) (nil 7) (-1 nil 4 nil nil nil -1 nil nil nil nil) (1 1 nil nil nil nil 0 nil nil (1) nil) (-1 nil 4 nil nil nil -1 nil nil nil nil) (nil t nil nil) (4 . 41) 40 41))) (((6 6 6 (nil 1) (nil 7) (0 nil 6 nil nil nil 0 nil nil nil nil) (1 1 2 nil nil nil 0 nil nil (1) nil) (0 nil 6 nil nil nil 0 nil nil nil nil) (nil t nil nil) (4 . 1114113) 40 1114113) ((scan-error \"Unbalanced parentheses\" 1 7) 6 (scan-error \"Unbalanced parentheses\" 1 7) (nil 1) (nil 7) (2 5 6 nil nil nil 0 nil nil (1 5) nil) (1 1 2 nil nil nil 0 nil nil (1) nil) (2 5 6 nil nil nil 1 nil nil (1 5) nil) (nil t nil nil) (4 . 1114113) 40 1114113) (2 2 5 (nil 1) (nil 5) (0 nil 2 nil nil nil 0 nil nil nil nil) (1 2 nil nil nil nil 0 nil nil (2) nil) (0 nil 2 nil nil nil 0 nil nil nil nil) (nil nil nil nil) (2) 119 nil) ((scan-error \"Containing expression ends prematurely\" 1 2) (scan-error \"Containing expression ends prematurely\" 3 3) (scan-error \"Containing expression ends prematurely\" 1 2) (nil 1) (nil 4) (0 3 nil nil nil nil -1 nil nil (3) nil) (-1 nil 2 nil nil nil -1 nil nil nil nil) (0 3 nil nil nil nil -1 nil nil (3) nil) (nil nil t nil) (5 . 1114112) 41 1114112) (6 (scan-error \"Unbalanced parentheses\" 6 1) 6 (nil 1) (nil 7) (-1 nil 1 nil nil nil -1 nil nil nil nil) (2 2 nil nil nil nil 0 nil nil (1 2) nil) (-1 nil 1 nil nil nil -1 nil nil nil nil) (nil t nil nil) (4 . 41) 40 41)) (((scan-error \"Unbalanced parentheses\" 1 7) 6 (scan-error \"Unbalanced parentheses\" 1 7) (nil 1) (nil 7) (0 nil nil 1114112 nil nil 0 nil 1 nil nil) (0 nil nil 1114112 nil nil 0 nil 1 nil nil) (0 nil nil 1114112 nil nil 0 nil 1 nil nil) (t nil nil nil) (7) 34 nil) (6 6 nil (nil 1) (nil 7) (0 nil 6 nil nil nil 0 nil nil nil nil) (0 nil nil 1114112 nil nil 0 nil 1 nil nil) (0 nil 6 nil nil nil 0 nil nil nil nil) (t nil nil nil) (7) 34 nil) (2 (scan-error \"Unbalanced parentheses\" 4 1) (scan-error \"Unbalanced parentheses\" 2 5) (nil 1) (nil 5) (0 nil 1 1114112 nil nil 0 nil 2 nil nil) (0 nil 1 1114112 nil nil 0 nil 2 nil nil) (0 nil nil 1114112 nil nil 0 nil 2 nil nil) (nil nil nil nil) (2) 119 nil) ((scan-error \"Unbalanced parentheses\" 1 4) (scan-error \"Unbalanced parentheses\" 3 1) (scan-error \"Unbalanced parentheses\" 1 4) (nil 1) (nil 4) (0 nil nil 1114113 nil nil 0 nil 1 nil nil) (0 nil nil 1114113 nil nil 0 nil 1 nil nil) (0 nil nil 1114113 nil nil 0 nil 1 nil nil) (t nil nil nil) (7) 34 nil) ((scan-error \"Unbalanced parentheses\" 1 7) (scan-error \"Unbalanced parentheses\" 6 1) (scan-error \"Unbalanced parentheses\" 1 7) (nil 1) (nil 7) (1 1 nil 1114112 nil nil 0 nil 2 (1) nil) (1 1 nil 1114112 nil nil 0 nil 2 (1) nil) (1 1 nil 1114112 nil nil 1 nil 2 (1) nil) (nil t nil nil) (4 . 41) 40 41)) ((3 4 nil (nil 1) (nil 7) (0 nil 4 nil nil nil 0 nil nil nil nil) (0 nil 1 nil nil nil 0 nil nil nil nil) (0 nil 4 nil nil nil 0 nil nil nil nil) (nil nil nil nil) (9) 92 nil) (3 4 nil (nil 1) (nil 7) (0 nil 4 nil nil nil 0 nil nil nil nil) (0 nil 1 nil nil nil 0 nil nil nil nil) (0 nil 4 nil nil nil 0 nil nil nil nil) (nil nil nil nil) (9) 92 nil) (5 1 nil (nil 1) (nil 5) (0 nil 1 nil nil nil 0 nil nil nil nil) (0 nil nil nil nil t 0 nil nil nil 9) (0 nil nil nil nil nil 0 nil nil nil nil) (nil nil nil nil) (2) 119 nil) ((scan-error \"Unbalanced parentheses\" 2 4) 1 (scan-error \"Unbalanced parentheses\" 3 4) (nil 1) (nil 4) (0 nil nil nil nil t 0 nil nil nil 9) (0 nil 2 nil nil nil 0 nil nil nil nil) (0 nil nil nil nil t 0 nil nil nil 9) (nil nil nil nil) (6) 39 nil) (7 1 7 (nil 1) (nil 7) (0 nil 1 nil nil nil 0 nil nil nil nil) (1 1 nil nil nil t 0 nil nil (1) 9) (0 nil 1 nil nil nil 0 nil nil nil nil) (nil t nil nil) (4 . 41) 40 41)) ((3 6 nil (t 6) (nil 7) (0 nil 6 nil nil nil 0 nil nil nil nil) (0 nil nil nil t nil 0 nil 1 nil nil) (0 nil 6 nil nil nil 0 nil nil nil nil) (nil nil nil nil) (11) 60 nil) (3 6 nil (nil 7) (nil 7) (0 nil nil nil t nil 0 nil 1 nil nil) (0 nil nil nil t nil 0 nil 1 nil nil) (0 nil nil nil t nil 0 nil 1 nil nil) (nil nil nil nil) (11) 60 nil) (2 3 nil (nil 1) (t 2) (0 nil 1 nil nil nil 0 nil nil nil nil) (0 nil 1 nil t nil 0 nil 2 nil nil) (0 nil nil nil nil nil 0 nil nil nil nil) (nil nil nil nil) (2) 119 nil) (3 2 nil (nil 1) (nil 4) (0 nil 2 nil t nil 0 nil 3 nil nil) (0 nil 2 nil nil nil 0 nil nil nil nil) (0 nil nil nil t nil 0 nil 3 nil nil) (nil nil nil nil) (12) 62 nil) (4 (scan-error \"Unbalanced parentheses\" 6 1) 4 (nil 1) (nil 7) (0 nil 1 nil nil nil 0 nil nil nil nil) (1 1 nil nil t nil 0 nil 2 (1) nil) (0 nil 1 nil nil nil 0 nil nil nil nil) (nil t nil nil) (4 . 41) 40 41)) ((3 4 nil (nil 1) (nil 7) (0 nil 4 nil nil nil 0 nil nil nil nil) (0 nil 2 nil nil nil 0 nil nil nil nil) (0 nil 4 nil nil nil 0 nil nil nil nil) (nil nil nil t) (1) 46 nil) (3 6 nil (nil 1) (nil 7) (0 nil 6 nil nil nil 0 nil nil nil nil) (0 nil 2 nil nil nil 0 nil nil nil nil) (0 nil 6 nil nil nil 0 nil nil nil nil) (nil nil nil t) (1) 46 nil) (2 3 nil (nil 1) (nil 5) (0 nil 3 nil nil nil 0 nil nil nil nil) (0 nil 1 nil nil nil 0 nil nil nil nil) (0 nil 3 nil nil nil 0 nil nil nil nil) (nil nil nil nil) (2) 119 nil) (3 1 nil (nil 1) (nil 4) (0 nil 1 nil nil nil 0 nil nil nil nil) (0 nil 1 nil nil nil 0 nil nil nil nil) (0 nil nil nil nil nil 0 nil nil nil nil) (nil nil nil nil) (3) 95 nil) (4 (scan-error \"Unbalanced parentheses\" 6 1) 4 (nil 1) (nil 7) (-1 nil 4 nil nil nil -1 nil nil nil nil) (1 1 nil nil nil nil 0 nil nil (1) nil) (-1 nil 4 nil nil nil -1 nil nil nil nil) (nil t nil nil) (4 . 41) 40 41))) (((6 6 6 (nil 1) (nil 7) (0 nil 6 nil nil nil 0 nil nil nil nil) (1 1 2 nil nil nil 0 nil nil (1) nil) (0 nil 6 nil nil nil 0 nil nil nil nil) (nil t nil nil) (4 . 19969) 40 19969) ((scan-error \"Unbalanced parentheses\" 1 7) 6 (scan-error \"Unbalanced parentheses\" 1 7) (nil 1) (nil 7) (2 5 6 nil nil nil 0 nil nil (1 5) nil) (1 1 2 nil nil nil 0 nil nil (1) nil) (2 5 6 nil nil nil 1 nil nil (1 5) nil) (nil t nil nil) (4 . 19969) 40 19969) (2 2 5 (nil 1) (nil 5) (0 nil 2 nil nil nil 0 nil nil nil nil) (1 2 nil nil nil nil 0 nil nil (2) nil) (0 nil 2 nil nil nil 0 nil nil nil nil) (nil nil nil nil) (2) 119 nil) ((scan-error \"Containing expression ends prematurely\" 1 2) (scan-error \"Containing expression ends prematurely\" 3 3) (scan-error \"Containing expression ends prematurely\" 1 2) (nil 1) (nil 4) (0 3 nil nil nil nil -1 nil nil (3) nil) (-1 nil 2 nil nil nil -1 nil nil nil nil) (0 3 nil nil nil nil -1 nil nil (3) nil) (nil nil t nil) (5 . 19968) 41 19968) (6 (scan-error \"Unbalanced parentheses\" 6 1) 6 (nil 1) (nil 7) (-1 nil 1 nil nil nil -1 nil nil nil nil) (2 2 nil nil nil nil 0 nil nil (1 2) nil) (-1 nil 1 nil nil nil -1 nil nil nil nil) (nil t nil nil) (4 . 41) 40 41)) (((scan-error \"Unbalanced parentheses\" 1 7) 6 (scan-error \"Unbalanced parentheses\" 1 7) (nil 1) (nil 7) (0 nil nil 19968 nil nil 0 nil 1 nil nil) (0 nil nil 19968 nil nil 0 nil 1 nil nil) (0 nil nil 19968 nil nil 0 nil 1 nil nil) (t nil nil nil) (7) 34 nil) (6 6 nil (nil 1) (nil 7) (0 nil 6 nil nil nil 0 nil nil nil nil) (0 nil nil 19968 nil nil 0 nil 1 nil nil) (0 nil 6 nil nil nil 0 nil nil nil nil) (t nil nil nil) (7) 34 nil) (2 (scan-error \"Unbalanced parentheses\" 4 1) (scan-error \"Unbalanced parentheses\" 2 5) (nil 1) (nil 5) (0 nil 1 19968 nil nil 0 nil 2 nil nil) (0 nil 1 19968 nil nil 0 nil 2 nil nil) (0 nil nil 19968 nil nil 0 nil 2 nil nil) (nil nil nil nil) (2) 119 nil) ((scan-error \"Unbalanced parentheses\" 1 4) (scan-error \"Unbalanced parentheses\" 3 1) (scan-error \"Unbalanced parentheses\" 1 4) (nil 1) (nil 4) (0 nil nil 19969 nil nil 0 nil 1 nil nil) (0 nil nil 19969 nil nil 0 nil 1 nil nil) (0 nil nil 19969 nil nil 0 nil 1 nil nil) (t nil nil nil) (7) 34 nil) ((scan-error \"Unbalanced parentheses\" 1 7) (scan-error \"Unbalanced parentheses\" 6 1) (scan-error \"Unbalanced parentheses\" 1 7) (nil 1) (nil 7) (1 1 nil 19968 nil nil 0 nil 2 (1) nil) (1 1 nil 19968 nil nil 0 nil 2 (1) nil) (1 1 nil 19968 nil nil 1 nil 2 (1) nil) (nil t nil nil) (4 . 41) 40 41)) ((3 4 nil (nil 1) (nil 7) (0 nil 4 nil nil nil 0 nil nil nil nil) (0 nil 1 nil nil nil 0 nil nil nil nil) (0 nil 4 nil nil nil 0 nil nil nil nil) (nil nil nil nil) (9) 92 nil) (3 4 nil (nil 1) (nil 7) (0 nil 4 nil nil nil 0 nil nil nil nil) (0 nil 1 nil nil nil 0 nil nil nil nil) (0 nil 4 nil nil nil 0 nil nil nil nil) (nil nil nil nil) (9) 92 nil) (5 1 nil (nil 1) (nil 5) (0 nil 1 nil nil nil 0 nil nil nil nil) (0 nil nil nil nil t 0 nil nil nil 9) (0 nil nil nil nil nil 0 nil nil nil nil) (nil nil nil nil) (2) 119 nil) ((scan-error \"Unbalanced parentheses\" 2 4) 1 (scan-error \"Unbalanced parentheses\" 3 4) (nil 1) (nil 4) (0 nil nil nil nil t 0 nil nil nil 9) (0 nil 2 nil nil nil 0 nil nil nil nil) (0 nil nil nil nil t 0 nil nil nil 9) (nil nil nil nil) (6) 39 nil) (7 1 7 (nil 1) (nil 7) (0 nil 1 nil nil nil 0 nil nil nil nil) (1 1 nil nil nil t 0 nil nil (1) 9) (0 nil 1 nil nil nil 0 nil nil nil nil) (nil t nil nil) (4 . 41) 40 41)) ((3 6 nil (t 6) (nil 7) (0 nil 6 nil nil nil 0 nil nil nil nil) (0 nil nil nil t nil 0 nil 1 nil nil) (0 nil 6 nil nil nil 0 nil nil nil nil) (nil nil nil nil) (11) 60 nil) (3 6 nil (nil 7) (nil 7) (0 nil nil nil t nil 0 nil 1 nil nil) (0 nil nil nil t nil 0 nil 1 nil nil) (0 nil nil nil t nil 0 nil 1 nil nil) (nil nil nil nil) (11) 60 nil) (2 3 nil (nil 1) (t 2) (0 nil 1 nil nil nil 0 nil nil nil nil) (0 nil 1 nil t nil 0 nil 2 nil nil) (0 nil nil nil nil nil 0 nil nil nil nil) (nil nil nil nil) (2) 119 nil) (3 2 nil (nil 1) (nil 4) (0 nil 2 nil t nil 0 nil 3 nil nil) (0 nil 2 nil nil nil 0 nil nil nil nil) (0 nil nil nil t nil 0 nil 3 nil nil) (nil nil nil nil) (12) 62 nil) (4 (scan-error \"Unbalanced parentheses\" 6 1) 4 (nil 1) (nil 7) (0 nil 1 nil nil nil 0 nil nil nil nil) (1 1 nil nil t nil 0 nil 2 (1) nil) (0 nil 1 nil nil nil 0 nil nil nil nil) (nil t nil nil) (4 . 41) 40 41)) ((3 4 nil (nil 1) (nil 7) (0 nil 4 nil nil nil 0 nil nil nil nil) (0 nil 2 nil nil nil 0 nil nil nil nil) (0 nil 4 nil nil nil 0 nil nil nil nil) (nil nil nil t) (1) 46 nil) (3 6 nil (nil 1) (nil 7) (0 nil 6 nil nil nil 0 nil nil nil nil) (0 nil 2 nil nil nil 0 nil nil nil nil) (0 nil 6 nil nil nil 0 nil nil nil nil) (nil nil nil t) (1) 46 nil) (2 3 nil (nil 1) (nil 5) (0 nil 3 nil nil nil 0 nil nil nil nil) (0 nil 1 nil nil nil 0 nil nil nil nil) (0 nil 3 nil nil nil 0 nil nil nil nil) (nil nil nil nil) (2) 119 nil) (3 1 nil (nil 1) (nil 4) (0 nil 1 nil nil nil 0 nil nil nil nil) (0 nil 1 nil nil nil 0 nil nil nil nil) (0 nil nil nil nil nil 0 nil nil nil nil) (nil nil nil nil) (3) 95 nil) (4 (scan-error \"Unbalanced parentheses\" 6 1) 4 (nil 1) (nil 7) (-1 nil 4 nil nil nil -1 nil nil nil nil) (1 1 nil nil nil nil 0 nil nil (1) nil) (-1 nil 4 nil nil nil -1 nil nil nil nil) (nil t nil nil) (4 . 41) 40 41))))""#
    ]];
    assert_oracle_parity_expect(&form, expect);
}

#[test]
fn syntax_descriptors_keep_the_matching_code() {
    let form = format!(
        r##"(let* ({TRY})
  (list (string-to-syntax (string ?\( #x3fffd5))
        (string-to-syntax (string ?\( #x110001))
        (string-to-syntax (string ?. #x3fffd5 ?1 #x3fffd5 ?2))
        (matching-paren #x3fffd4)
        (matching-paren #x110000)
        (funcall try (lambda () (matching-paren -1)))
        (funcall try (lambda () (matching-paren #x400000)))))"##
    );
    let expect = expect_test::expect![[
        r#""OK ((4 . 4194261) (4 . 1114113) (196609 . 4194261) nil nil (wrong-type-argument characterp -1) (wrong-type-argument characterp 4194304))""#
    ]];
    assert_oracle_parity_expect(&form, expect);
}

/// A raw byte in a comment, or as the first character of a form, is no end of
/// the buffer for `eval-buffer`.
#[test]
fn eval_buffer_reads_on_after_a_raw_byte() {
    let form = format!(
        r##"(let* ({TRY})
  (defvar neo-raw-a) (defvar neo-raw-b)
  (mapcar
   (lambda (case)
     (setq neo-raw-a nil neo-raw-b nil)
     (with-temp-buffer
       (set-buffer-multibyte (car case))
       (insert ";;; -*- lexical-binding: t -*-\n")
       (insert (if (car case) (string-to-multibyte (cdr case)) (cdr case)))
       (let ((value (funcall try (lambda () (eval-buffer)))))
         (list (car-safe value) neo-raw-a neo-raw-b))))
   '((t . "(setq neo-raw-a 1) ; x\324y\n(setq neo-raw-b 2)")
     (t . ";\324\335\n(setq neo-raw-b 2)")
     (t . "\324 (setq neo-raw-b 2)")
     (nil . "(setq neo-raw-a 1) ; x\324y\n(setq neo-raw-b 2)")
     (nil . "\324 (setq neo-raw-b 2)"))))"##
    );
    let expect = expect_test::expect![[
        r#""OK ((nil 1 2) (nil nil 2) (void-variable nil nil) (nil 1 2) (void-variable nil nil))""#
    ]];
    assert_oracle_parity_expect(&form, expect);
}
