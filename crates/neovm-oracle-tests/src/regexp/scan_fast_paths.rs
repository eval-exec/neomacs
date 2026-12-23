//! GNU parity of three regexp scans that Neomacs runs without entering its
//! matcher for each step: the first-byte table scan, the backward `^` scan
//! and the `\(?:[...]\|ALT\)*` loop.
//!
//! Source contract (GNU Emacs 31.1, `src/regex-emacs.c`): `re_search_2` tries
//! candidates one at a time in either direction, and a backward search may
//! not match past where it began (`src/search.c`, `search_buffer_re`).
//! `re_match_2_internal` pushes two failure points per iteration of the loop,
//! so a long enough string literal overflows the failure stack.

use crate::common::{assert_oracle_parity_expect, return_if_neovm_enable_oracle_proptest_not_set};

const TEXT: &str = r#"
    (insert "\n(defun f (x) \"doc \\\"q\\\" é\" 1.5)\n\t\n  ;; ñandú 31.1 \"open\n"
            "tail\\\\\" more\n\né^x 7 .5 12.25é\nlast \"\"")"#;

#[test]
fn oracle_scan_fast_paths_find_every_match_in_both_directions() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    // GAP is where an edit leaves the buffer gap before each walk.
    let form = format!(
        r#"(with-temp-buffer
  {TEXT}
  (let (all)
    (dolist (gap (list (point-min) 20 40 (point-max)))
      (goto-char gap) (insert "x") (delete-char -1)
      (let (out)
        (dolist (re '("[0-9]+\\.[0-9]+" "[^a-z \n]+[a-z]" "^[ \t]*$" "^(\\(def\\)" "^é"
                      "\"\\(?:[^\"\\]\\|\\\\.\\)*\"" "\\(?:[a-z]\\|ab\\)*b"))
          (goto-char (point-min))
          (while (and (not (eobp)) (re-search-forward re nil t))
            (push (match-data t) out)
            (when (= (match-beginning 0) (match-end 0)) (ignore-errors (forward-char 1))))
          (push re out)
          (goto-char (point-max))
          (while (and (not (bobp)) (re-search-backward re nil t))
            (push (match-data t) out)
            (when (= (match-beginning 0) (match-end 0)) (ignore-errors (backward-char 1))))
          (goto-char (point-max))
          (push (re-search-backward re 45 t) out))
        (push (mapcar (lambda (m) (if (consp m) (seq-filter #'integerp m) m)) (nreverse out)) all)))
    (list (seq-every-p (lambda (one) (equal one (car all))) all) (car all))))"#
    );
    let expect = expect_test::expect![[
        r#""OK (t ((29 32) (47 51) (81 86) \"[0-9]+\\\\.[0-9]+\" (82 86) (48 51) (29 32) 82 (2 4) (11 13) (15 17) (20 23) (41 43) (52 54) (72 75) \"[^a-z \\n]+[a-z]\" (73 75) (52 54) (41 43) (21 23) (15 17) (11 13) (2 4) 73 (1 1) (34 35) (71 71) \"^[ \t]*$\" (71 71) (34 35) (1 1) 71 (2 6 3 6) \"^(\\\\(def\\\\)\" (2 6 3 6) nil (72 73) \"^é\" (72 73) 72 (15 28) (52 65) (93 95) \"\\\"\\\\(?:[^\\\"\\\\]\\\\|\\\\\\\\.\\\\)*\\\"\" (93 95) (52 65) (24 28) 93 \"\\\\(?:[a-z]\\\\|ab\\\\)*b\" nil))""#
    ]];
    assert_oracle_parity_expect(&form, expect);
}

#[test]
fn oracle_string_literal_loop_overflows_the_fail_stack_like_gnu() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let form = r#"(mapcar
  (lambda (length)
    (with-temp-buffer
      (insert "\"" (make-string length ?a) "\"")
      (goto-char (point-min))
      (condition-case err
          (re-search-forward "\"\\(?:[^\"\\]\\|\\\\.\\)*\"" nil t)
        (error err))))
  '(10 130000 140000))"#;
    let expect =
        expect_test::expect![[r#""OK (13 130003 (error \"Stack overflow in regexp matcher\"))""#]];
    assert_oracle_parity_expect(form, expect);
}

/// Enough text for Neomacs to switch the digit scan to its SIMD searcher,
/// which happens after 64 KiB, in both case modes and across the gap.
#[test]
fn oracle_number_search_over_a_large_buffer() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let form = r#"(with-temp-buffer
  (dotimes (i 400)
    (insert (make-string (+ 200 (% (* i 37) 301)) ?x) (format " é%d v%d.%dé 7. .8\n" i i (% i 7))))
  (goto-char (/ (point-max) 2)) (insert "y") (delete-char -1)
  (mapcar
   (lambda (case-fold-search)
     (goto-char (point-min))
     (let ((count 0) (sum 0) last)
       (while (re-search-forward "[0-9]+\\.[0-9]+" nil t)
         (setq count (1+ count) last (match-data t)
               sum (% (+ (* sum 31) (match-beginning 0) (* 7 (match-end 0))) 1000003)))
       (list count sum (seq-filter #'integerp last) (> (buffer-size) 100000))))
   '(nil t)))"#;
    let expect = expect_test::expect![[
        r#""OK ((400 716562 (147758 147763) t) (400 716562 (147758 147763) t))""#
    ]];
    assert_oracle_parity_expect(form, expect);
}
