//! Oracle parity for the places GNU's reader calls a Lisp function by name
//! (src/lread.c at emacs-31.1, a360712c9d272d950d8d8255ef74570f7e90b7d9).
//!
//! - `Fread` and `Fread_positioning_symbols` (lread.c:2474-2481, 2503-2508)
//!   turn a `t` stream into the symbol `read-char`, and for that stream
//!   return `(read-minibuffer "Lisp expression: ")` through the function
//!   cell.  `read-minibuffer` is Lisp (simple.el:1984).
//! - `character_name_to_code` (lread.c:2578-2595) parses `\N{U+XXXX}` as
//!   hex, and passes any other name to `char-from-name` with IGNORE-CASE `t`
//!   as a unibyte string.  A result that is not a fixnum in 0..=#x10FFFF, or
//!   is a surrogate, is `(invalid-read-syntax "\\N{NAME}")`.  The call runs
//!   in the middle of the form, so it sees a buffer or marker stream at the
//!   parse position, and the read resumes wherever it leaves the stream.
//!
//! Each form rebinds the function and restores it with `unwind-protect`.

use crate::common::assert_oracle_parity_expect;

/// `(let ((orig ...)) (unwind-protect (progn (fset NAME FUNCTION) BODY)
/// (fset NAME orig)))`.
fn with_function(name: &str, function: &str, body: &str) -> String {
    format!(
        "(let ((orig (symbol-function '{name}))) \
           (unwind-protect (progn (fset '{name} {function}) {body}) \
             (fset '{name} orig)))"
    )
}

/// `(read t)`, `(read-positioning-symbols t)`, `(read)` with
/// `standard-input` t, and `(read 'read-char)` each call the cell once with
/// the prompt.
#[test]
fn oracle_read_t_stream_calls_read_minibuffer_cell() {
    let form = format!(
        "(let (log) {})",
        with_function(
            "read-minibuffer",
            "(lambda (&rest a) (push a log) 'cell)",
            "(list (read t) (read-positioning-symbols t) \
               (let ((standard-input t)) (read)) (read 'read-char) (nreverse log))",
        )
    );
    let expect = expect_test::expect![[
        r#""OK (cell cell cell cell ((\"Lisp expression: \") (\"Lisp expression: \") (\"Lisp expression: \") (\"Lisp expression: \")))""#
    ]];
    assert_oracle_parity_expect(&form, expect);
}

/// The real `read-minibuffer` in batch prints the prompt and reads stdin,
/// which the harness closes, and records nothing in `minibuffer-history`.
#[test]
fn oracle_read_t_stream_reads_closed_stdin() {
    let form = r#"(list (condition-case e (read t) (error e))
      (condition-case e (read-positioning-symbols t) (error e))
      minibuffer-history)"#;
    let expect = expect_test::expect![[
        r#""Lisp expression: Lisp expression: OK ((end-of-file \"Error reading from stdin\") (end-of-file \"Error reading from stdin\") nil)""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// `\N{NAME}` in a character and in a string calls the cell with the
/// name (runs of whitespace folded to one space) as a unibyte string and
/// IGNORE-CASE t.  `\N{U+XXXX}` does not call it.
#[test]
fn oracle_read_char_name_calls_char_from_name_cell() {
    let form = format!(
        "(let (log) {})",
        with_function(
            "char-from-name",
            "(lambda (&rest a) (push (list a (multibyte-string-p (car a))) log) ?Z)",
            r#"(list (read "?\\N{NOT A REAL NAME}") (read "\"a\\N{x  \n y}b\"")
                 (read "?\\N{U+41}") (read-from-string "(?\\N{A} b) c")
                 (nreverse log))"#,
        )
    );
    let expect = expect_test::expect![[
        r#""OK (90 \"aZb\" 65 ((90 b) . 10) (((\"NOT A REAL NAME\" t) nil) ((\"x y\" t) nil) ((\"A\" t) nil)))""#
    ]];
    assert_oracle_parity_expect(&form, expect);
}

/// Only a fixnum Unicode scalar value is accepted; any other result is
/// invalid read syntax, and a signal from the cell propagates.
#[test]
fn oracle_read_char_name_checks_the_cell_result() {
    let form = r#"(let ((orig (symbol-function 'char-from-name)))
  (unwind-protect
      (mapcar (lambda (r)
                (fset 'char-from-name
                      (lambda (&rest _) (if (eq r 'boom) (error "boom") r)))
                (condition-case e (read "?\\N{SOME NAME}") (error e)))
              (list #xD800 -1 #x110000 nil "x" 1.0 #x10FFFF 'boom))
    (fset 'char-from-name orig)))"#;
    let expect = expect_test::expect![[
        r#""OK ((invalid-read-syntax \"\\\\N{SOME NAME}\") (invalid-read-syntax \"\\\\N{SOME NAME}\") (invalid-read-syntax \"\\\\N{SOME NAME}\") (invalid-read-syntax \"\\\\N{SOME NAME}\") (invalid-read-syntax \"\\\\N{SOME NAME}\") (invalid-read-syntax \"\\\\N{SOME NAME}\") 1114111 (error \"boom\"))""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// Reading a buffer, the cell sees point just after the closing brace.  It
/// reads `x` from the same buffer, and the outer read resumes after it.
#[test]
fn oracle_read_char_name_cell_shares_the_buffer_stream() {
    let form = format!(
        "(with-temp-buffer (insert \"(?\\\\N{{A}} x) 5 6\") (goto-char 1) (let (log) {}))",
        with_function(
            "char-from-name",
            "(lambda (&rest _) (push (point) log) (push (read (current-buffer)) log) ?B)",
            "(list (read (current-buffer)) (point) (nreverse log))",
        )
    );
    let expect = expect_test::expect![[r#""OK ((66) 11 (8 x))""#]];
    assert_oracle_parity_expect(&form, expect);
}

/// A marker stream has advanced to the brace when the cell runs, and a
/// READCHARFUN stream reaches the cell too.
#[test]
fn oracle_read_char_name_cell_on_marker_and_function_streams() {
    let form = format!(
        "(with-temp-buffer (insert \"?\\\\N{{A}} 7\") (let ((m (copy-marker 1)) log) {}))",
        with_function(
            "char-from-name",
            "(lambda (&rest _) (push (marker-position m) log) ?C)",
            r#"(list (read m) (marker-position m)
                 (let* ((chars (string-to-list "?\\N{Q}"))
                        (fn (lambda (&optional ch) (if ch (push ch chars) (pop chars)))))
                   (read fn))
                 (nreverse log))"#,
        )
    );
    let expect = expect_test::expect![[r#""OK (67 7 67 (7 7))""#]];
    assert_oracle_parity_expect(&form, expect);
}

/// Symbol positions after a `\N{}` stay buffer positions.
#[test]
fn oracle_read_char_name_cell_keeps_symbol_positions() {
    let form = format!(
        "(with-temp-buffer (insert \"(a ?\\\\N{{A}} b)\") (goto-char 1) {})",
        with_function(
            "char-from-name",
            "(lambda (&rest _) ?Z)",
            "(mapcar (lambda (x) (if (symbol-with-pos-p x) \
                                    (list (bare-symbol x) (symbol-with-pos-pos x)) x)) \
                     (read-positioning-symbols (current-buffer)))",
        )
    );
    let expect = expect_test::expect![[r#""OK ((a 2) 90 (b 11))""#]];
    assert_oracle_parity_expect(&form, expect);
}

/// `load` reads `\N{}` in a source file through the cell.
#[test]
fn oracle_read_char_name_cell_during_load() {
    let form = format!(
        "(let ((f (make-temp-file \"rdn\" nil \".el\" \
                   \"(setq rdn-v (list ?\\\\N{{SNOWMAN}} \\\"\\\\N{{BELL}}\\\"))\\n\")) log) \
           (defvar rdn-v) {})",
        with_function(
            "char-from-name",
            "(lambda (n &rest _) (push n log) 65)",
            "(unwind-protect (load f nil t t) (delete-file f)) (list rdn-v (nreverse log))",
        )
    );
    let expect = expect_test::expect![[r#""OK ((65 \"A\") (\"SNOWMAN\" \"BELL\"))""#]];
    assert_oracle_parity_expect(&form, expect);
}

/// With the real `char-from-name`, names still decode, case-insensitively,
/// and an unknown name or a surrogate is invalid read syntax.
#[test]
fn oracle_read_char_name_with_the_real_char_from_name() {
    let form = r#"(list (read "?\\N{GREEK SMALL LETTER ALPHA}") (read "?\\N{latin small letter a}")
      (read "\"\\N{SNOWMAN}\"") (condition-case e (read "?\\N{NOT A NAME}") (error e))
      (read "?\\N{U+1F600}") (condition-case e (read "?\\N{U+D800}") (error e)))"#;
    let expect = expect_test::expect![[
        r#""OK (945 97 \"☃\" (invalid-read-syntax \"\\\\N{NOT A NAME}\") 128512 (invalid-read-syntax \"\\\\N{U+D800}\"))""#
    ]];
    assert_oracle_parity_expect(form, expect);
}
