//! `scan-lists` and `scan-sexps` for every kind of delimiter, in both
//! directions: GNU `scan_lists` (syntax.c:2654-3057).

use crate::common::assert_oracle_parity_expect;

/// `scan` gives the results of ten scans over TEXT, from both ends.
const SCAN: &str = r##"(try (lambda (f &rest args)
         (condition-case e (apply f args) (scan-error (cdr e)))))
  (scan (lambda (text)
          (erase-buffer)
          (insert text)
          (let ((z (point-max)))
            (list (funcall try #'scan-sexps 1 1) (funcall try #'scan-sexps 1 2)
                  (funcall try #'scan-sexps z -1) (funcall try #'scan-sexps z -2)
                  (funcall try #'scan-lists 1 1 0) (funcall try #'scan-lists 1 1 1)
                  (funcall try #'scan-lists 1 1 -1) (funcall try #'scan-lists z -1 0)
                  (funcall try #'scan-lists z -1 1) (funcall try #'scan-lists z -1 -1)))))"##;

/// A pair of `$` nests like a list, a doubled `$` is one delimiter, and the
/// halves alternate over the whole scan.
#[test]
fn paired_delimiters_nest_like_lists() {
    let form = format!(
        r##"(let* ({SCAN} (table (make-syntax-table)))
  (modify-syntax-entry ?$ "$" table)
  (with-temp-buffer
    (set-syntax-table table)
    (mapcar scan '("$a b$ c" "$$a b$$ c" "$a (b$ c) d$" "($a$)" "$(a) b$ $c$" "$a" "$$"
                   "$a\\$b$" "$ \"$\" $"))))"##
    );
    let expect = expect_test::expect![[
        r#""OK ((6 8 7 1 nil (\"Unbalanced parentheses\" 1 8) (\"Unbalanced parentheses\" 7 8) nil (\"Unbalanced parentheses\" 8 1) (\"Unbalanced parentheses\" 1 1)) (8 10 9 1 nil (\"Unbalanced parentheses\" 1 10) (\"Unbalanced parentheses\" 9 10) nil (\"Unbalanced parentheses\" 10 1) (\"Unbalanced parentheses\" 1 1)) (10 12 4 2 10 (\"Unbalanced parentheses\" 1 13) 5 4 (\"Unbalanced parentheses\" 13 1) 9) (6 nil 1 nil 6 (\"Unbalanced parentheses\" 1 6) 2 1 (\"Unbalanced parentheses\" 6 1) 5) (8 12 9 1 5 (\"Unbalanced parentheses\" 1 12) 3 2 (\"Unbalanced parentheses\" 12 1) 4) ((\"Unbalanced parentheses\" 1 3) (\"Unbalanced parentheses\" 1 3) 2 (\"Unbalanced parentheses\" 1 1) nil (\"Unbalanced parentheses\" 1 3) (\"Unbalanced parentheses\" 2 3) nil (\"Unbalanced parentheses\" 3 1) (\"Unbalanced parentheses\" 1 1)) ((\"Unbalanced parentheses\" 1 3) (\"Unbalanced parentheses\" 1 3) (\"Unbalanced parentheses\" 2 1) (\"Unbalanced parentheses\" 2 1) nil (\"Unbalanced parentheses\" 1 3) (\"Unbalanced parentheses\" 2 3) nil (\"Unbalanced parentheses\" 3 1) (\"Unbalanced parentheses\" 1 1)) (7 nil 1 nil nil (\"Unbalanced parentheses\" 1 7) (\"Unbalanced parentheses\" 6 7) nil (\"Unbalanced parentheses\" 7 1) (\"Unbalanced parentheses\" 1 1)) (8 nil 1 nil nil (\"Unbalanced parentheses\" 1 8) (\"Unbalanced parentheses\" 7 8) nil (\"Unbalanced parentheses\" 8 1) (\"Unbalanced parentheses\" 1 1)))""#
    ]];
    assert_oracle_parity_expect(&form, expect);
}

/// Going backward, a comment fence always takes the text up to the fence
/// before it, also when comments count as text.
#[test]
fn comment_fences_are_crossed_in_both_directions() {
    let form = format!(
        r##"(let* ({SCAN} (table (make-syntax-table)))
  (modify-syntax-entry ?! "!" table)
  (with-temp-buffer
    (set-syntax-table table)
    (mapcar (lambda (ignore)
              (setq-local parse-sexp-ignore-comments ignore)
              (mapcar scan '("a !b ) c! d" "(a !)! b)" "a !b" "a! b" "!\\!! a")))
            '(t nil))))"##
    );
    let expect = expect_test::expect![[
        r#""OK (((2 12 11 1 nil (\"Unbalanced parentheses\" 1 12) (\"Unbalanced parentheses\" 11 12) nil (\"Unbalanced parentheses\" 12 1) (\"Unbalanced parentheses\" 1 1)) (10 nil 1 nil 10 (\"Unbalanced parentheses\" 1 10) 2 1 (\"Unbalanced parentheses\" 10 1) 9) (2 5 4 (\"Unbalanced parentheses\" 3 1) 5 (\"Unbalanced parentheses\" 1 5) (\"Unbalanced parentheses\" 3 5) (\"Unbalanced parentheses\" 3 1) (\"Unbalanced parentheses\" 5 1) (\"Unbalanced parentheses\" 3 1)) (2 5 4 (\"Unbalanced parentheses\" 2 1) 5 (\"Unbalanced parentheses\" 1 5) (\"Unbalanced parentheses\" 2 5) (\"Unbalanced parentheses\" 2 1) (\"Unbalanced parentheses\" 5 1) (\"Unbalanced parentheses\" 2 1)) (7 nil 6 nil 7 (\"Unbalanced parentheses\" 1 7) (\"Unbalanced parentheses\" 4 7) nil (\"Unbalanced parentheses\" 7 1) (\"Unbalanced parentheses\" 4 1))) ((2 5 11 1 (\"Containing expression ends prematurely\" 6 7) 7 (\"Containing expression ends prematurely\" 6 7) nil (\"Unbalanced parentheses\" 12 1) (\"Unbalanced parentheses\" 1 1)) (6 9 1 nil 6 10 2 1 (\"Unbalanced parentheses\" 10 1) 9) (2 5 4 (\"Unbalanced parentheses\" 3 1) nil (\"Unbalanced parentheses\" 1 5) (\"Unbalanced parentheses\" 4 5) (\"Unbalanced parentheses\" 3 1) (\"Unbalanced parentheses\" 5 1) (\"Unbalanced parentheses\" 3 1)) (2 5 4 (\"Unbalanced parentheses\" 2 1) nil (\"Unbalanced parentheses\" 1 5) (\"Unbalanced parentheses\" 4 5) (\"Unbalanced parentheses\" 2 1) (\"Unbalanced parentheses\" 5 1) (\"Unbalanced parentheses\" 2 1)) (4 7 6 nil nil (\"Unbalanced parentheses\" 1 7) (\"Unbalanced parentheses\" 6 7) nil (\"Unbalanced parentheses\" 7 1) (\"Unbalanced parentheses\" 4 1))))""#
    ]];
    assert_oracle_parity_expect(&form, expect);
}

/// Every text of up to four characters, for several sets of delimiters. A
/// digest per set and per value of `parse-sexp-ignore-comments`.
#[test]
fn every_short_text_scans_the_same() {
    let form = format!(
        r##"(let* ({SCAN} texts)
  (setq texts (lambda (chars n)
                (if (= n 0) (list "")
                  (let ((rest (funcall texts chars (1- n))))
                    (apply #'append
                           (mapcar (lambda (c) (mapcar (lambda (s) (concat (string c) s)) rest))
                                   chars))))))
  (mapcar
   (lambda (set)
     (let ((table (make-syntax-table)))
       (dolist (entry (cdr set)) (modify-syntax-entry (car entry) (cadr entry) table))
       (with-temp-buffer
         (set-syntax-table table)
         (cons
          (car set)
          (mapcar
           (lambda (ignore)
             (setq-local parse-sexp-ignore-comments ignore)
             (let (results)
               (dolist (n '(1 2 3 4))
                 (dolist (text (funcall texts (append (car set) nil) n))
                   (push (funcall scan text) results)))
               (md5 (prin1-to-string results))))
           '(t nil))))))
   '(("a$() " (?$ "$")) ("$#(\\ " (?$ "$") (?# "$")) ("a!( " (?! "!"))
     ("!|\"\\a" (?! "!") (?| "|")) ("$!|)" (?$ "$") (?! "!") (?| "|"))
     ("a/*\n)" (?/ ". 124b") (?* ". 23") (?\n "> b"))
     ("$/*(" (?$ "$ 1") (?/ ". 14") (?* ". 23"))
     ("a'(;\n" (?' ". p") (?\; "< p") (?\n ">"))
     ("\"(;\n\\" (?\; "<") (?\n ">")))))"##
    );
    let expect = expect_test::expect![[
        r#""OK ((\"a$() \" \"b964bb39111d55feb8be4ac3b8c94ead\" \"b964bb39111d55feb8be4ac3b8c94ead\") (\"$#(\\\\ \" \"17de8bbffcb6f2bdd6e776d34df800c4\" \"17de8bbffcb6f2bdd6e776d34df800c4\") (\"a!( \" \"675ddc71a0c3c8486eae5bf3735d20e5\" \"7782b3e24b26caf05289e036f7b8c3c2\") (\"!|\\\"\\\\a\" \"97958dd678e0ae2b93b3c3fc189eaac0\" \"3cb0553d6187870e69d46acf3116efa4\") (\"$!|)\" \"980fc9d8fdc38cb96afd7b4b727a49dd\" \"cf6ba415b4d56fee923c556464607cbf\") (\"a/*\\n)\" \"4f9c79e01e8a93164860e5e90371dc23\" \"38e3a1fb2d375845148d252068aa6610\") (\"$/*(\" \"88ebb12ddb03e2ca14c9979d271575e8\" \"a007e952942df599735215bbae9c0b68\") (\"a'(;\\n\" \"c60c8bfed8c22dd7845701c9c97085c1\" \"2b152796a5a10465e63820c0fe38fd9a\") (\"\\\"(;\\n\\\\\" \"7619d79d2ce9af52b292f3c32fe8ad62\" \"515e02e4942880565309d2dc39551d6b\"))""#
    ]];
    assert_oracle_parity_expect(&form, expect);
}

/// The start is moved into the accessible text, also when nothing is counted.
#[test]
fn scans_start_inside_a_narrowed_buffer() {
    let form = format!(
        r##"(let* ({SCAN})
  (with-temp-buffer
    (insert "(a) b (c) d")
    (narrow-to-region 5 9)
    (list (scan-sexps 1 0) (scan-sexps 20 0) (scan-lists 1 0 3) (scan-lists 20 0 0)
          (funcall try #'scan-sexps 1 1) (funcall try #'scan-sexps 20 -1)
          (funcall try #'scan-lists 1 1 0) (funcall try #'scan-lists 20 -1 0))))"##
    );
    let expect = expect_test::expect![[
        r#""OK (5 9 5 9 6 8 (\"Unbalanced parentheses\" 7 9) (\"Containing expression ends prematurely\" 7 7))""#
    ]];
    assert_oracle_parity_expect(&form, expect);
}

/// `multibyte-syntax-as-symbol` holds for expressions, not for lists.
#[test]
fn multibyte_symbols_are_for_expressions_only() {
    let form = format!(
        r##"(let* ({SCAN} (table (make-syntax-table)))
  (modify-syntax-entry #x4e00 "\"" table)
  (modify-syntax-entry #x4e01 "(\u4e02" table)
  (modify-syntax-entry #x4e02 ")\u4e01" table)
  (with-temp-buffer
    (set-syntax-table table)
    (mapcar (lambda (as-symbol)
              (let ((multibyte-syntax-as-symbol as-symbol))
                (mapcar scan '("\u4e00a b\u4e00" "\u4e01a b\u4e02 c" "(\u4e00) a" "\"\u4e02\" a"))))
            '(nil t))))"##
    );
    let expect = expect_test::expect![[
        r#""OK (((6 nil 1 nil nil (\"Unbalanced parentheses\" 1 6) (\"Unbalanced parentheses\" 1 6) nil (\"Unbalanced parentheses\" 6 1) (\"Unbalanced parentheses\" 5 1)) (6 8 7 1 6 (\"Unbalanced parentheses\" 1 8) 2 1 (\"Unbalanced parentheses\" 8 1) 5) ((\"Unbalanced parentheses\" 1 6) (\"Unbalanced parentheses\" 1 6) 5 (\"Unbalanced parentheses\" 3 1) (\"Unbalanced parentheses\" 1 6) (\"Unbalanced parentheses\" 1 6) 2 (\"Unbalanced parentheses\" 3 1) (\"Unbalanced parentheses\" 6 1) 3) (4 6 5 1 nil (\"Unbalanced parentheses\" 1 6) (\"Unbalanced parentheses\" 5 6) nil (\"Unbalanced parentheses\" 6 1) (\"Unbalanced parentheses\" 3 1))) ((3 6 4 1 nil (\"Unbalanced parentheses\" 1 6) (\"Unbalanced parentheses\" 1 6) nil (\"Unbalanced parentheses\" 6 1) (\"Unbalanced parentheses\" 5 1)) (3 6 7 4 6 (\"Unbalanced parentheses\" 1 8) 2 1 (\"Unbalanced parentheses\" 8 1) 5) (4 6 5 1 (\"Unbalanced parentheses\" 1 6) (\"Unbalanced parentheses\" 1 6) 2 (\"Unbalanced parentheses\" 3 1) (\"Unbalanced parentheses\" 6 1) 3) (4 6 5 1 nil (\"Unbalanced parentheses\" 1 6) (\"Unbalanced parentheses\" 5 6) nil (\"Unbalanced parentheses\" 6 1) (\"Unbalanced parentheses\" 3 1))))""#
    ]];
    assert_oracle_parity_expect(&form, expect);
}
