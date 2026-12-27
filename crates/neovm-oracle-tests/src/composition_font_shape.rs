//! Oracle parity tests for the ligature/composition flow (issue #447):
//! `composition-get-gstring` + a rule function filling the gstring must
//! behave identically on both editors.
//!
//! This environment's GNU oracles are TTY-only builds (`font-family-list` is
//! nil in batch), so the FONT-shaping path (`font-shape-gstring` with a real
//! font object) is covered by neovm-core unit tests plus the GUI suite; the
//! oracle here exercises the composition plumbing both editors support
//! without fonts: `compose-gstring-for-terminal`.

use crate::common::assert_oracle_parity;

#[test]
fn oracle_prop_terminal_composition_fills_glyph_slots() {
    let form = r#"(condition-case err
                      (let* ((gstring (composition-get-gstring 0 2 nil "->"))
                             (shaped (compose-gstring-for-terminal gstring 'L2R)))
                        (if (null shaped)
                            "OK (nil)"
                          (let ((first (aref shaped 2))
                                (glyph-count
                                 (let ((n 0))
                                   (while (aref shaped (+ 2 n))
                                     (setq n (+ n 1)))
                                   n)))
                            (format "OK (%S %S %S)"
                                    (aref first 0)
                                    (aref first 1)
                                    (>= glyph-count 1)))))
                    (error (format "ERR %S" (car err))))"#;
    assert_oracle_parity(form);
}

#[test]
fn oracle_prop_terminal_composition_covers_the_whole_run() {
    let form = r#"(condition-case err
                      (let* ((gstring (composition-get-gstring 0 3 nil "-->"))
                             (shaped (compose-gstring-for-terminal gstring 'L2R)))
                        (if (null shaped)
                            "OK (nil)"
                          (let ((n 0))
                            (while (aref shaped (+ 2 n))
                              (setq n (+ n 1)))
                            (format "OK (%S %S)"
                                    (>= n 1)
                                    (aref (aref shaped (+ 1 n)) 1)))))
                    (error (format "ERR %S" (car err))))"#;
    assert_oracle_parity(form);
}

#[test]
fn oracle_find_composition_reuses_gstring_work_and_matches_gnu() {
    let form = r#"(let* ((a (concat "e" (string #x0301)))
       (b (concat "a" (string #x0301))))
  (with-temp-buffer
    (set-window-buffer (selected-window) (current-buffer))
    (insert (make-string 3200 ?a))
    (let* ((ascii-res (find-composition 1))
           (r1 (find-composition 0 nil a))
           (g1 (nth 2 r1))
           (id1 (aref g1 1))
           (r2 (find-composition 0 nil a))
           (g2 (nth 2 r2))
           (r3 (find-composition 0 nil b))
           (g3 (nth 2 r3)))
      (list ascii-res
            (nth 0 r1) (nth 1 r1)
            id1
            (eq g1 g2)
            (eq g1 g3)
            (aref g1 0)))))"#;
    let expect = expect_test::expect![[r#""OK (nil 0 2 nil t t [utf-8-unix 97 769])""#]];
    let (oracle, neovm) = crate::common::eval_oracle_and_neovm_expect(form, expect);
    crate::common::assert_ok_eq("(nil 0 2 nil t t [utf-8-unix 97 769])", &oracle, &neovm);
}

/// GNU `autocmp_chars` (`src/composite.c:979`): any non-nil custom
/// `auto-composition-function` (such as a wrapper lambda) is invoked for
/// automatic composition in a displayed buffer, matching `auto-compose-chars`.
#[test]
fn oracle_custom_auto_composition_function_is_invoked() {
    let form = r#"(with-temp-buffer
  (insert "e\u0301 \u0928\u092e\u0938\u094d\u0924\u0947")
  (set-window-buffer (selected-window) (current-buffer))
  (let ((called 0)
        (orig auto-composition-function))
    (setq-local auto-composition-function
                (lambda (&rest args)
                  (setq called (1+ called))
                  (apply orig args)))
    (let ((c1 (find-composition 1 10))
          (c2 (find-composition 4 10)))
      (list (> called 0)
            (and c1 (list (nth 0 c1) (nth 1 c1)))
            (and c2 (list (nth 0 c2) (nth 1 c2)))))))"#;
    let expect = expect_test::expect![[r#""OK (t (1 3) (4 5))""#]];
    let (oracle, neovm) = crate::common::eval_oracle_and_neovm_expect(form, expect);
    crate::common::assert_ok_eq("(t (1 3) (4 5))", &oracle, &neovm);
}
