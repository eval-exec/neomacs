//! What text SQLite and Lisp hand to each other: GNU src/sqlite.c.

use crate::common::assert_oracle_parity_expect;

/// `(show V)` is V with every string as its multibyteness and its characters.
const SHOW: &str = r##"(show (lambda (v)
          (cond ((stringp v) (list (multibyte-string-p v) (append v nil)))
                ((consp v) (cons (funcall show (car v)) (funcall show (cdr v))))
                (t v))))
  (try (lambda (f &rest args)
         (funcall show (condition-case e (apply f args) (sqlite-error e)))))
  (db (sqlite-open))"##;

/// Text comes back decoded as `utf-8`, for `sqlite-select`, `sqlite-next` and
/// a `sqlite-execute` that returns rows; what was stored are the bytes.
fn round_trips(strings: &str) -> String {
    format!(
        r##"(letrec ({SHOW})
  (sqlite-execute db "CREATE TABLE t (v TEXT)")
  (mapcar (lambda (string)
            (sqlite-execute db "DELETE FROM t")
            (sqlite-execute db "INSERT INTO t VALUES (?)" (list string))
            (let ((text (sqlite-select db "SELECT v FROM t")))
              (list (funcall show (caar text))
                    (append (caar (sqlite-select db "SELECT CAST(v AS BLOB) FROM t")) nil)
                    (equal text (sqlite-execute db "SELECT v FROM t"))
                    (equal (car text)
                           (sqlite-next (sqlite-select db "SELECT v FROM t" nil 'set))))))
          (list {strings})))"##
    )
}

#[test]
fn bytes_that_are_not_utf8_come_back_as_raw_bytes() {
    let form = round_trips(
        r##"(unibyte-string #x61 #x80 #xff) (unibyte-string #xc3) (unibyte-string #xe2 #x82 #x41)
                (unibyte-string #xc0 #x80) (unibyte-string #xed #xa0 #x80)
                (string #x3fffff ?a) (string #x110000 ?a) (propertize "é" 'coding-system 'latin-1)
                "abc" "" "é漢" "é\0b""##,
    );
    assert_oracle_parity_expect(
        &form,
        expect_test::expect![[
            r#""OK (((t (97 4194176 4194303)) (97 128 255) t t) ((t (4194243)) (195) t t) ((t (4194274 4194178 65)) (226 130 65) t t) ((t (4194240 4194176)) (192 128) t t) ((t (4194285 4194208 4194176)) (237 160 128) t t) ((t (4194303 97)) (255 97) t t) ((t (1114112 97)) (244 144 128 128 97) t t) ((t (4194281)) (233) t t) ((t (97 98 99)) (97 98 99) t t) ((t nil) nil t t) ((t (233 28450)) (195 169 230 188 162) t t) ((t (233 0 98)) (195 169 0 98) t t))""#
        ]],
    );
}

/// `utf-8` finds out how the text ends its lines, as in a file.
#[test]
fn line_ends_of_text_are_detected() {
    let form = round_trips(r##""a\r\nb\r\n" "é\r\nb\r\n" "a\rb\r" "é\r\nb\n" "a\nb" "a\r""##);
    assert_oracle_parity_expect(
        &form,
        expect_test::expect![[
            r#""OK (((t (97 10 98 10)) (97 13 10 98 13 10) t t) ((t (233 10 98 10)) (195 169 13 10 98 13 10) t t) ((t (97 10 98 10)) (97 13 98 13) t t) ((t (233 13 10 98 10)) (195 169 13 10 98 10) t t) ((t (97 10 98)) (97 10 98) t t) ((t (97 10)) (97 13) t t))""#
        ]],
    );
}

#[test]
fn line_ends_of_text_stay_when_their_conversion_is_inhibited() {
    let form = format!(
        "(let ((inhibit-eol-conversion t)) {})",
        round_trips(r##""a\r\nb\r\n" "é\rb\r""##)
    );
    assert_oracle_parity_expect(
        &form,
        expect_test::expect![[
            r#""OK (((t (97 13 10 98 13 10)) (97 13 10 98 13 10) t t) ((t (233 13 98 13)) (195 169 13 98 13) t t))""#
        ]],
    );
}

/// Column names and messages are C strings to Lisp: text when they are valid,
/// the bytes themselves otherwise.
#[test]
fn column_names_and_messages_keep_their_bytes() {
    let form = format!(
        r##"(letrec ({SHOW})
  (mapcar (lambda (sql)
            (list (funcall try #'sqlite-select db sql nil 'full)
                  (funcall try (lambda () (sqlite-columns (sqlite-select db sql nil 'set))))
                  (funcall try #'sqlite-execute db sql)))
          (list (concat (string-to-unibyte "SELECT 1 AS \"") (unibyte-string #x80 ?a) "\"")
                "SELECT 1 AS \"é\"" "SELECT 1 AS abc" "SELECT * FROM é"
                (concat (string-to-unibyte "SELECT * FROM ") (unibyte-string #x80)))))"##
    );
    assert_oracle_parity_expect(
        &form,
        expect_test::expect![[
            r#""OK (((((nil (128 97))) (1)) ((nil (128 97))) ((1))) ((((t (233))) (1)) ((t (233))) ((1))) ((((nil (97 98 99))) (1)) ((nil (97 98 99))) ((1))) ((sqlite-error ((nil (83 81 76 32 108 111 103 105 99 32 101 114 114 111 114)) (t (110 111 32 115 117 99 104 32 116 97 98 108 101 58 32 233)) 1 1)) (sqlite-error ((nil (83 81 76 32 108 111 103 105 99 32 101 114 114 111 114)) (t (110 111 32 115 117 99 104 32 116 97 98 108 101 58 32 233)) 1 1)) (sqlite-error ((nil (83 81 76 32 108 111 103 105 99 32 101 114 114 111 114)) (t (110 111 32 115 117 99 104 32 116 97 98 108 101 58 32 233)) 1 1))) ((sqlite-error ((nil (83 81 76 32 108 111 103 105 99 32 101 114 114 111 114)) (nil (110 111 32 115 117 99 104 32 116 97 98 108 101 58 32 128)) 1 1)) (sqlite-error ((nil (83 81 76 32 108 111 103 105 99 32 101 114 114 111 114)) (nil (110 111 32 115 117 99 104 32 116 97 98 108 101 58 32 128)) 1 1)) (sqlite-error ((nil (83 81 76 32 108 111 103 105 99 32 101 114 114 111 114)) (nil (110 111 32 115 117 99 104 32 116 97 98 108 101 58 32 128)) 1 1))))""#
        ]],
    );
}

/// SQLite reads SQL from C, up to the first NUL.
#[test]
fn sql_ends_at_its_first_nul() {
    let form = format!(
        r##"(letrec ({SHOW})
  (list (funcall try #'sqlite-select db "SELECT 2\0 garbage" nil 'full)
        (funcall try #'sqlite-execute db "SELECT 2\0 garbage")
        (sqlite-execute-batch db "CREATE TABLE t (v); INSERT INTO t VALUES (3)\0 garbage")
        (sqlite-select db "SELECT * FROM t")
        (sqlite-pragma db "user_version = 5\0 garbage")
        (sqlite-select db "PRAGMA user_version")))"##
    );
    assert_oracle_parity_expect(
        &form,
        expect_test::expect![[r#""OK ((((nil (50))) (2)) ((2)) t ((3)) t ((5)))""#]],
    );
}

/// Rows and columns keep their order, and every type its value.
#[test]
fn rows_keep_their_order_and_types() {
    let form = format!(
        r##"(letrec ({SHOW})
  (list (funcall try #'sqlite-select db
                 "SELECT 1 AS a, 2.5 AS b, NULL AS c, x'00ff' AS d, 'é' AS e
                  UNION ALL SELECT 2, 3.5, 'x', x'', '' UNION ALL SELECT 3, 1, 2, 3, 4"
                 nil 'full)
        (sqlite-select db "SELECT 1 WHERE 0")
        (funcall try #'sqlite-select db "SELECT 1 AS a WHERE 0" nil 'full)))"##
    );
    assert_oracle_parity_expect(
        &form,
        expect_test::expect![[
            r#""OK ((((nil (97)) (nil (98)) (nil (99)) (nil (100)) (nil (101))) (1 2.5 nil (nil (0 255)) (t (233))) (2 3.5 (t (120)) (nil nil) (t nil)) (3 1 2 3 4)) nil (((nil (97)))))""#
        ]],
    );
}

/// Decoding a row can run Lisp, and that Lisp can collect garbage and use the
/// same database.
#[test]
fn lisp_that_runs_while_rows_are_decoded_can_use_the_database() {
    let form = r##"(let ((db (sqlite-open)) (calls 0)
        (old (coding-system-get 'utf-8 :post-read-conversion)))
  (fset 'neovm-sqlite-text-read
        (lambda (length)
          (setq calls (1+ calls))
          (garbage-collect)
          (sqlite-execute db "SELECT 7")
          length))
  (coding-system-put 'utf-8 :post-read-conversion 'neovm-sqlite-text-read)
  (unwind-protect
      (let ((set (sqlite-select db "SELECT 'é', 'ü'" nil 'set)))
        (list (sqlite-select db "SELECT 'é', 'ü' UNION ALL SELECT 'ö', 'ä'" nil 'full)
              (sqlite-execute db "SELECT 'é', 'ü'")
              (sqlite-next set)
              (sqlite-next set)
              calls))
    (coding-system-put 'utf-8 :post-read-conversion old)
    (fmakunbound 'neovm-sqlite-text-read)))"##;
    assert_oracle_parity_expect(
        form,
        expect_test::expect![[
            r#""OK (((\"'é'\" \"'ü'\") (\"é\" \"ü\") (\"ö\" \"ä\")) ((\"é\" \"ü\")) (\"é\" \"ü\") nil 8)""#
        ]],
    );
}
