//! GNU Emacs 31.1 parity for Round 22 functional behavioral divergences.
//!
//! Round 22 records valid-input Elisp operations whose return values or
//! signaled errors still diverge from the attested linux-gtk3 oracle at
//! mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.  The
//! checked-in expectations are GNU's printed results from that oracle.
//! These tests currently fail on NEO Emacs `main` because the observed
//! results still diverge.

use crate::common::assert_oracle_parity_expect;

/// GNU `set-window-configuration` replaces each restored window whose
/// buffer was killed with `other_buffer_safely` (`src/window.c:7964-7971`).
/// When that call signals, GNU stops before repairing the remaining
/// windows and leaves one live window.
#[test]
fn oracle_set_window_configuration_stops_after_the_first_substitute_signals() {
    let form = r#"(progn
  (setq wk-keep (get-buffer-create "wk-keep2"))
  (setq wk-a (get-buffer-create "wk-a"))
  (setq wk-b (get-buffer-create "wk-b"))
  (set-window-buffer (selected-window) wk-keep)
  (set-buffer wk-keep)
  (dolist (x (buffer-list))
    (unless (or (memq x (list wk-keep wk-a wk-b)) (eq (aref (buffer-name x) 0) ?\s))
      (let ((message-log-max nil)) (kill-buffer x))))
  (setq wk-w2 (split-window))
  (setq wk-w3 (split-window wk-w2))
  (set-window-buffer wk-w2 wk-a)
  (set-window-buffer wk-w3 wk-b)
  (setq wk-cfg (current-window-configuration))
  (delete-window wk-w3)
  (delete-window wk-w2)
  (kill-buffer wk-a)
  (kill-buffer wk-b)
  (fset 'get-scratch-buffer-create (lambda () nil))
  (setq initial-major-mode (lambda () (signal 'error '("mode-boom"))))
  (list (condition-case e (set-window-configuration wk-cfg) (error e))
        (length (window-list))
        (mapcar (lambda (w) (list (buffer-live-p (window-buffer w))
                                  (buffer-name (window-buffer w))))
                (window-list))))"#;
    let expect = expect_test::expect![[r#""OK ((error \"mode-boom\") 1 ((t \"wk-keep2\")))""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `make-process` treats a cons `:connection-type` as
/// `(INPUT . OUTPUT)` (`src/process.c:1910-1915`).  A one-element list
/// `(pipe)` is a cons whose cdr is nil, so stdin uses a pipe and stdout
/// follows `process-connection-type`.
#[test]
fn oracle_make_process_accepts_a_one_element_connection_type_list() {
    let form = r#"(condition-case err
    (let ((p (make-process :name "r22lp" :command (list "true")
                           :connection-type '(pipe))))
      (accept-process-output p 1)
      (prog1 (process-status p)
        (when (process-live-p p) (delete-process p))))
  (error err))"#;
    let expect = expect_test::expect![[r#""OK exit""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `replace-match` leaves point at the end of the replacement text
/// (`src/search.c:2346`, `2758-2761`).  Replacing `%C3` with the unibyte
/// byte 195 therefore leaves point at 5.
#[test]
fn oracle_replace_match_leaves_point_after_an_eight_bit_unibyte_replacement() {
    let form = r#"(with-temp-buffer
  (set-buffer-multibyte nil)
  (insert "caf%C3%A9")
  (goto-char (point-min))
  (re-search-forward "%C3")
  (replace-match (string 195) t t)
  (list (point) (append (buffer-string) nil)))"#;
    let expect = expect_test::expect![[r#""OK (5 (99 97 102 195 37 65 57))""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `xml-syntax-table` gives digits symbol syntax, and `[:word:]`
/// follows that table (`lisp/xml.el:284-293`, `src/regex-emacs.c:153`).
/// `xml-parse-region` therefore rejects a name that starts with a digit
/// (`lisp/xml.el:513`, `577-579`).
#[test]
fn oracle_xml_parse_region_rejects_a_name_that_starts_with_a_digit() {
    let form = r#"(with-temp-buffer
  (insert "<0foo>abc</0foo>")
  (condition-case e (xml-parse-region) (error e)))"#;
    let expect =
        expect_test::expect![[r#""OK (error \"XML: (Well-Formed) Invalid character\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `libxml-parse-xml-region` returns nil when libxml2 cannot build a
/// document (`src/xml.c:224-227`, `258-264`).  An XML name that starts
/// with a digit is not well-formed, so the parse returns nil.
#[test]
fn oracle_libxml_parse_xml_region_returns_nil_for_a_digit_start_name() {
    let form = r#"(with-temp-buffer
  (insert "<0foo>abc</0foo>")
  (libxml-parse-xml-region (point-min) (point-max)))"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `libxml-parse-html-region` recovers from markup that is not HTML
/// (`src/xml.c:217-222`).  Parsing `<0foo>abc</0foo>` therefore returns
/// an `html` tree whose body contains a paragraph.
#[test]
fn oracle_libxml_parse_html_region_recovers_a_digit_start_tag() {
    let form = r#"(with-temp-buffer
  (insert "<0foo>abc</0foo>")
  (libxml-parse-html-region (point-min) (point-max)))"#;
    let expect = expect_test::expect![[
        r#""OK (html nil (body nil (p nil \"0foo>abc0foo>\")))""#
    ]];
    assert_oracle_parity_expect(form, expect);
}
