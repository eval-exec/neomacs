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

/// Source contract (GNU Emacs 31.1, `src/regex-emacs.c:3501-3513, 3553-3559`):
/// in multibyte mode under `case-fold-search`, `re_search_2` decodes the full
/// character at the candidate position, applies `TRANSLATE`, and indexes the
/// fastmap by `CHAR_LEADING_CODE` of the translated character. Both
/// non-ASCII->ASCII (`K` -> `k`) and ASCII->non-ASCII (`Z` -> `ž`) custom case
/// pairs must be found by `^`-anchored forward and backward searches across any
/// buffer gap placement.
#[test]
fn oracle_bol_anchored_multibyte_custom_case_table() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let form = r#"(with-temp-buffer
  (let ((ct (copy-case-table (standard-case-table))))
    (set-case-syntax-pair ?\u212A ?k ct)
    (set-case-syntax-pair ?Z ?\u017E ct)
    (set-case-table ct))
  (setq-local case-fold-search t)
  (insert "intro\n\u212Aelvin\nKilo\nZebra\n\u017Eirafa\nÉclair\nélan\n")
  (let (all)
    (dolist (gap (list (point-min) 8 15 24 (point-max)))
      (goto-char gap) (insert "!") (delete-char -1)
      (let (out)
        (dolist (re '("^k" "^\u017E" "^é" "^É"))
          (let (fwd bwd)
            (goto-char (point-min))
            (while (re-search-forward re nil t)
              (push (list (match-beginning 0) (match-end 0)) fwd))
            (goto-char (point-max))
            (while (re-search-backward re nil t)
              (push (list (match-beginning 0) (match-end 0)) bwd))
            (push (list re (nreverse fwd) (nreverse bwd)) out)))
        (push (nreverse out) all)))
    (list (seq-every-p (lambda (x) (equal x (car all))) all) (car all))))"#;
    let expect = expect_test::expect![[
        r#""OK (t ((\"^k\" ((7 8) (14 15)) ((14 15) (7 8))) (\"^ž\" ((19 20) (25 26)) ((25 26) (19 20))) (\"^é\" ((32 33) (39 40)) ((39 40) (32 33))) (\"^É\" ((32 33) (39 40)) ((39 40) (32 33)))))""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// Narrowing resets `BEGV`/`ZV`: backward `^`-anchored searches must treat
/// `point-min` as a line start even when it falls mid-line in the full buffer.
#[test]
fn oracle_backward_bol_anchored_with_narrowing() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let form = r#"(with-temp-buffer
  (insert "alpha\n  beta\ngamma\n\t\ndelta")
  (save-restriction
    (narrow-to-region 4 22)
    (let (res)
      (dolist (re '("^ha" "^[ \t]*$" "^beta" "^"))
        (goto-char (point-max))
        (let (bwd)
          (while (and (not (bobp)) (re-search-backward re nil t))
            (push (list (match-beginning 0) (match-end 0)) bwd)
            (when (= (match-beginning 0) (match-end 0))
              (ignore-errors (backward-char 1))))
          (push (list re (nreverse bwd)) res)))
      (nreverse res))))"#;
    let expect = expect_test::expect![[
        r#""OK ((\"^ha\" ((4 6))) (\"^[ \t]*$\" ((22 22) (20 21))) (\"^beta\" nil) (\"^\" ((22 22) (20 20) (14 14) (7 7) (4 4))))""#
    ]];
    assert_oracle_parity_expect(form, expect);
}
