//! GNU Mule composition grammar and metadata at the coding boundary.
//!
//! Pinned GNU a360712c9d27, src/coding.c:1920-2550,7209-7253:
//! composition packets share the integer workspace with charset annotations.
//! These forms were executed against the checked GNU 31.1 oracle. Raw Form-A
//! properties avoid graphical registration identifiers. The bounded F3 forms
//! keep the producer's forced component scan inside initialized charbuf data;
//! they make no assertion about insufficient or oversized F3 payloads.

use crate::common::assert_oracle_parity_expect;
use expect_test::{Expect, expect};

const HELPERS: &str = r###"(defun dispfix-comp-grammar-facts (text)
 (let ((position 0) runs)
  (while (< position (length text))
   (let ((next (next-property-change position text (length text))))
    (push (list position next (get-text-property position 'charset text)
                (get-text-property position 'composition text)) runs)
    (setq position next)))
  (list (length text) (string-bytes text)
        (if (> (length text) 80)
            (list 'head (string-to-list (substring text 0 6))
                  'tail (string-to-list (substring text (- (length text) 16))))
          (string-to-list text))
        (nreverse runs))))
(defun dispfix-comp-meta (text)
  (let ((position 0) runs)
    (while (< position (length text))
      (let ((next (next-property-change position text (length text))))
        (push (list position next (get-text-property position 'charset text)
                    (get-text-property position 'composition text)) runs)
        (setq position next)))
    (list (length text) (string-bytes text) (multibyte-string-p text)
          (string-to-list text) (nreverse runs))))
(defun dispfix-comp-expanded (raw)
  (apply #'string (mapcar #'unibyte-char-to-multibyte (string-to-list raw))))"###;

fn assert_matrix(form: &str, expected: Expect) {
    let form = format!("(progn\n{HELPERS}\n{form}\n)");
    assert_oracle_parity_expect(&form, expected);
}

#[test]
fn emacs_mule_composition_modern_alternate_components() {
    assert_matrix(
        r###"(list
 (list 'f4-one-alt (let* ((source (concat (unibyte-string #x80 #xf4 #xa5 #xa2) "Xab---"))
       (text (decode-coding-string source 'emacs-mule-unix)))
  (list (list 'source (length source) (string-bytes source))
               (dispfix-comp-grammar-facts text))
  ))
 (list 'f4-two-alts (let* ((source (concat (unibyte-string #x80 #xf4 #xa6 #xa2) "XYab---"))
       (text (decode-coding-string source 'emacs-mule-unix)))
  (list (list 'source (length source) (string-bytes source))
               (dispfix-comp-grammar-facts text))
  ))
 (list 'f4-latin-alt (let* ((source (concat (unibyte-string #x80 #xf4 #xa7 #xa2 #x81 #xe9) "Zab---"))
       (text (decode-coding-string source 'emacs-mule-unix)))
  (list (list 'source (length source) (string-bytes source))
               (dispfix-comp-grammar-facts text))
  ))
)"###,
        expect![[
            r##""OK ((f4-one-alt ((source 10 10) (5 5 (97 98 45 45 45) ((0 2 nil ((2 . \"X\"))) (2 5 nil nil))))) (f4-two-alts ((source 11 11) (5 5 (97 98 45 45 45) ((0 2 nil ((2 . \"XY\"))) (2 5 nil nil))))) (f4-latin-alt ((source 12 12) (5 5 (97 98 45 45 45) ((0 2 nil ((2 . \"éZ\"))) (2 5 nil nil))))))""##
        ]],
    );
}

#[test]
fn emacs_mule_composition_modern_rule_alternate_components() {
    assert_matrix(
        r###"(list
 (list 'f5-rule-alt (let* ((source (concat (unibyte-string #x80 #xf5 #xa8 #xa2) "X  Yab---"))
       (text (decode-coding-string source 'emacs-mule-unix)))
  (list (list 'source (length source) (string-bytes source))
               (dispfix-comp-grammar-facts text))
  ))
 (list 'f5-rule-edge-80 (let* ((source (concat (unibyte-string #x80 #xf5 #xa8 #xa2) "Xp Yab---"))
       (text (decode-coding-string source 'emacs-mule-unix)))
  (list (list 'source (length source) (string-bytes source))
               (dispfix-comp-grammar-facts text))
  ))
 (list 'f5-rule-invalid-low (let* ((source (concat (unibyte-string #x80 #xf5 #xa8 #xa2) "X" (unibyte-string #x1f #x20) "Yab---"))
       (text (decode-coding-string source 'emacs-mule-unix)))
  (list (list 'source (length source) (string-bytes source))
               (dispfix-comp-grammar-facts text))
  ))
 (list 'f5-rule-invalid-high (let* ((source (concat (unibyte-string #x80 #xf5 #xa8 #xa2) "Xq Yab---"))
       (text (decode-coding-string source 'emacs-mule-unix)))
  (list (list 'source (length source) (string-bytes source))
               (dispfix-comp-grammar-facts text))
  ))
)"###,
        expect![[
            r##""OK ((f5-rule-alt ((source 13 13) (5 5 (97 98 45 45 45) ((0 2 nil ((2 . [88 0 89]))) (2 5 nil nil))))) (f5-rule-edge-80 ((source 13 13) (5 5 (97 98 45 45 45) ((0 2 nil ((2 . [88 192 89]))) (2 5 nil nil))))) (f5-rule-invalid-low ((source 13 13) (13 17 (4194176 4194293 4194216 4194210 88 31 32 89 97 98 45 45 45) ((0 13 nil nil))))) (f5-rule-invalid-high ((source 13 13) (13 17 (4194176 4194293 4194216 4194210 88 113 32 89 97 98 45 45 45) ((0 13 nil nil))))))""##
        ]],
    );
}

#[test]
fn emacs_mule_composition_bounded_with_rule_producer_lookahead() {
    assert_matrix(
        r###"(list
 (list 'f3-safe-one (let* ((source (concat (unibyte-string #x80 #xf3 #xa5 #xa1) "Xa---"))
       (text (decode-coding-string source 'emacs-mule-unix)))
  (list (list 'source (length source) (string-bytes source))
               (dispfix-comp-grammar-facts text))
  ))
 (list 'f3-safe-two (let* ((source (concat (unibyte-string #x80 #xf3 #xa8 #xa2) "WXYZab---"))
       (text (decode-coding-string source 'emacs-mule-unix)))
  (list (list 'source (length source) (string-bytes source))
               (dispfix-comp-grammar-facts text))
  ))
 (list 'f3-safe-future-lookahead (let* ((source (concat (unibyte-string #x80 #xf3 #xa5 #xa2) "XabZ---"))
       (text (decode-coding-string source 'emacs-mule-unix)))
  (list (list 'source (length source) (string-bytes source))
               (dispfix-comp-grammar-facts text))
  ))
 (list 'f3-safe-charset-packet (let* ((source (concat (unibyte-string #x81 #xe9 #x80 #xf3 #xa5 #xa4)
                               "XabcdZ" (make-string 20 ?-)))
       (text (decode-coding-string source 'emacs-mule-unix)))
  (list (list 'source (length source) (string-bytes source))
               (dispfix-comp-grammar-facts text))
  ))
)"###,
        expect![[
            r##""OK ((f3-safe-one ((source 9 9) (4 4 (97 45 45 45) ((0 1 nil ((1 . \"X\"))) (1 4 nil nil))))) (f3-safe-two ((source 13 13) (5 5 (97 98 45 45 45) ((0 2 nil ((2 . \"WXYZ\"))) (2 5 nil nil))))) (f3-safe-future-lookahead ((source 11 11) (6 6 (97 98 90 45 45 45) ((0 2 nil ((2 . \"XabZ\"))) (2 6 nil nil))))) (f3-safe-charset-packet ((source 32 32) (26 27 (233 97 98 99 100 90 45 45 45 45 45 45 45 45 45 45 45 45 45 45 45 45 45 45 45 45) ((0 1 nil nil) (1 4 nil ((4 . [88 97 98 99 100 3 1 5 90]))) (4 5 latin-iso8859-1 ((4 . [88 97 98 99 100 3 1 5 90]))) (5 26 nil nil))))))""##
        ]],
    );
}

#[test]
fn emacs_mule_composition_old_relative_components_and_limit() {
    assert_matrix(
        r###"(list
 (list 'old-relative-ascii (let* ((source (concat (unibyte-string #x80 #xa0 #xe1 #xa0 #xe2) "---"))
       (text (decode-coding-string source 'emacs-mule-unix)))
  (list (list 'source (length source) (string-bytes source))
               (dispfix-comp-grammar-facts text))
  ))
 (list 'old-relative-latin (let* ((source (concat (unibyte-string #x80 #xa1 #xe9) "-------"))
       (text (decode-coding-string source 'emacs-mule-unix)))
  (list (list 'source (length source) (string-bytes source))
               (dispfix-comp-grammar-facts text))
  ))
 (list 'old-relative-count-15 (let* ((source (concat (unibyte-string #x80) (apply #'concat (make-list 15 (unibyte-string #xa0 #xe1))) "---"))
       (text (decode-coding-string source 'emacs-mule-unix)))
  (list (list 'source (length source) (string-bytes source))
               (dispfix-comp-grammar-facts text))
  ))
 (list 'old-relative-count-16 (let* ((source (concat (unibyte-string #x80) (apply #'concat (make-list 16 (unibyte-string #xa0 #xe1))) "---"))
       (text (decode-coding-string source 'emacs-mule-unix)))
  (list (list 'source (length source) (string-bytes source))
               (dispfix-comp-grammar-facts text))
  ))
 (list 'old-relative-count-17 (let* ((source (concat (unibyte-string #x80) (apply #'concat (make-list 17 (unibyte-string #xa0 #xe1))) "---"))
       (text (decode-coding-string source 'emacs-mule-unix)))
  (list (list 'source (length source) (string-bytes source))
               (dispfix-comp-grammar-facts text))
  ))
)"###,
        expect![[
            r##""OK ((old-relative-ascii ((source 8 8) (5 5 (97 98 45 45 45) ((0 2 nil ((2))) (2 5 nil nil))))) (old-relative-latin ((source 10 10) (8 9 (233 45 45 45 45 45 45 45) ((0 1 nil ((1))) (1 8 nil nil))))) (old-relative-count-15 ((source 34 34) (18 18 (97 97 97 97 97 97 97 97 97 97 97 97 97 97 97 45 45 45) ((0 15 nil ((15))) (15 18 nil nil))))) (old-relative-count-16 ((source 36 36) (19 19 (97 97 97 97 97 97 97 97 97 97 97 97 97 97 97 97 45 45 45) ((0 16 nil ((16))) (16 19 nil nil))))) (old-relative-count-17 ((source 38 38) (21 23 (97 97 97 97 97 97 97 97 97 97 97 97 97 97 97 97 4194208 4194273 45 45 45) ((0 16 nil ((16))) (16 21 nil nil))))))""##
        ]],
    );
}

#[test]
fn emacs_mule_composition_old_rule_components_and_recovery() {
    assert_matrix(
        r###"(list
 (list 'old-rule-two (let* ((source (concat (unibyte-string #x80 #xff #xa0 #xe1 #xa0 #xa0 #xe2) "---"))
       (text (decode-coding-string source 'emacs-mule-unix)))
  (list (list 'source (length source) (string-bytes source))
               (dispfix-comp-grammar-facts text))
  ))
 (list 'old-rule-upper-edge (let* ((source (concat (unibyte-string #x80 #xff #xa0 #xe1 #xf0 #xa0 #xe2) "---"))
       (text (decode-coding-string source 'emacs-mule-unix)))
  (list (list 'source (length source) (string-bytes source))
               (dispfix-comp-grammar-facts text))
  ))
 (list 'old-rule-invalid-f1 (let* ((source (concat (unibyte-string #x80 #xff #xa0 #xe1 #xf1 #xa0 #xe2) "---"))
       (text (decode-coding-string source 'emacs-mule-unix)))
  (list (list 'source (length source) (string-bytes source))
               (dispfix-comp-grammar-facts text))
  ))
 (list 'old-rule-dangling-rule (let* ((source (concat (unibyte-string #x80 #xff #xa0 #xe1 #xa0) "-------"))
       (text (decode-coding-string source 'emacs-mule-unix)))
  (list (list 'source (length source) (string-bytes source))
               (dispfix-comp-grammar-facts text))
  ))
)"###,
        expect![[
            r##""OK ((old-rule-two ((source 10 10) (5 5 (97 98 45 45 45) ((0 2 nil ((2 . [97 0 98]))) (2 5 nil nil))))) (old-rule-upper-edge ((source 10 10) (5 5 (97 98 45 45 45) ((0 2 nil ((2 . [97 104 98]))) (2 5 nil nil))))) (old-rule-invalid-f1 ((source 10 10) (7 10 (97 4194289 4194208 4194274 45 45 45) ((0 1 nil ((1 . \"a\"))) (1 7 nil nil))))) (old-rule-dangling-rule ((source 12 12) (9 10 (97 4194208 45 45 45 45 45 45 45) ((0 1 nil ((1 . \"a\"))) (1 9 nil nil))))))""##
        ]],
    );
}

#[test]
fn emacs_mule_composition_incomplete_headers_and_visible_text() {
    assert_matrix(
        r###"(list
 (list 'incomplete-starter (let* ((source (concat "aaaaaaaa" (unibyte-string #x80)))
       (text (decode-coding-string source 'emacs-mule-unix)))
  (list (list 'source (length source) (string-bytes source))
               (dispfix-comp-grammar-facts text))
  ))
 (list 'incomplete-method (let* ((source (concat "aaaaaaaa" (unibyte-string #x80 #xf2)))
       (text (decode-coding-string source 'emacs-mule-unix)))
  (list (list 'source (length source) (string-bytes source))
               (dispfix-comp-grammar-facts text))
  ))
 (list 'incomplete-bytes (let* ((source (concat "aaaaaaaa" (unibyte-string #x80 #xf2 #xa4)))
       (text (decode-coding-string source 'emacs-mule-unix)))
  (list (list 'source (length source) (string-bytes source))
               (dispfix-comp-grammar-facts text))
  ))
 (list 'incomplete-visible (let* ((source (concat "aaaaaaaa" (unibyte-string #x80 #xf2 #xa4 #xa2 #x61)))
       (text (decode-coding-string source 'emacs-mule-unix)))
  (list (list 'source (length source) (string-bytes source))
               (dispfix-comp-grammar-facts text))
  ))
 (list 'old-rule-empty (let* ((source (concat "aaaaaaaa" (unibyte-string #x80 #xff)))
       (text (decode-coding-string source 'emacs-mule-unix)))
  (list (list 'source (length source) (string-bytes source))
               (dispfix-comp-grammar-facts text))
  ))
 (list 'old-relative-incomplete-mseq (let* ((source (concat "aaaaaaaa" (unibyte-string #x80 #xa0)))
       (text (decode-coding-string source 'emacs-mule-unix)))
  (list (list 'source (length source) (string-bytes source))
               (dispfix-comp-grammar-facts text))
  ))
)"###,
        expect![[
            r##""OK ((incomplete-starter ((source 9 9) (9 10 (97 97 97 97 97 97 97 97 4194176) ((0 9 nil nil))))) (incomplete-method ((source 10 10) (10 12 (97 97 97 97 97 97 97 97 4194176 4194290) ((0 10 nil nil))))) (incomplete-bytes ((source 11 11) (11 14 (97 97 97 97 97 97 97 97 4194176 4194290 4194212) ((0 11 nil nil))))) (incomplete-visible ((source 13 13) (13 17 (97 97 97 97 97 97 97 97 4194176 4194290 4194212 4194210 97) ((0 13 nil nil))))) (old-rule-empty ((source 10 10) (10 12 (97 97 97 97 97 97 97 97 4194176 4194303) ((0 10 nil nil))))) (old-relative-incomplete-mseq ((source 10 10) (13 18 (97 97 97 97 97 97 97 97 4194176 4194290 4194208 4194208 4194208) ((0 13 nil nil))))))""##
        ]],
    );
}

#[test]
fn emacs_mule_composition_header_count_and_byte_validation() {
    assert_matrix(
        r###"(list
 (list 'f2-count-0 (let* ((source (concat (unibyte-string #x80 #xf2 #xa4 #xa0) (make-string 16 ?b) "---"))
       (text (decode-coding-string source 'emacs-mule-unix)))
  (list (list 'source (length source) (string-bytes source))
               (dispfix-comp-grammar-facts text))
  ))
 (list 'f2-count-1 (let* ((source (concat (unibyte-string #x80 #xf2 #xa4 #xa1) (make-string 16 ?b) "---"))
       (text (decode-coding-string source 'emacs-mule-unix)))
  (list (list 'source (length source) (string-bytes source))
               (dispfix-comp-grammar-facts text))
  ))
 (list 'f2-count-15 (let* ((source (concat (unibyte-string #x80 #xf2 #xa4 #xaf) (make-string 16 ?b) "---"))
       (text (decode-coding-string source 'emacs-mule-unix)))
  (list (list 'source (length source) (string-bytes source))
               (dispfix-comp-grammar-facts text))
  ))
 (list 'f2-count-16 (let* ((source (concat (unibyte-string #x80 #xf2 #xa4 #xb0) (make-string 16 ?b) "---"))
       (text (decode-coding-string source 'emacs-mule-unix)))
  (list (list 'source (length source) (string-bytes source))
               (dispfix-comp-grammar-facts text))
  ))
 (list 'f2-invalid-bytes-3 (let* ((source (concat (unibyte-string #x80 #xf2 #xa3 #xa2) "ab---"))
       (text (decode-coding-string source 'emacs-mule-unix)))
  (list (list 'source (length source) (string-bytes source))
               (dispfix-comp-grammar-facts text))
  ))
 (list 'f2-invalid-bytes-5 (let* ((source (concat (unibyte-string #x80 #xf2 #xa5 #xa2) "ab---"))
       (text (decode-coding-string source 'emacs-mule-unix)))
  (list (list 'source (length source) (string-bytes source))
               (dispfix-comp-grammar-facts text))
  ))
 (list 'f4-count-15 (let* ((source (concat (unibyte-string #x80 #xf4 #xa5 #xaf) "X" (make-string 15 ?b) "---"))
       (text (decode-coding-string source 'emacs-mule-unix)))
  (list (list 'source (length source) (string-bytes source))
               (dispfix-comp-grammar-facts text))
  ))
 (list 'f4-count-16 (let* ((source (concat (unibyte-string #x80 #xf4 #xa5 #xb0) "X" (make-string 16 ?b) "---"))
       (text (decode-coding-string source 'emacs-mule-unix)))
  (list (list 'source (length source) (string-bytes source))
               (dispfix-comp-grammar-facts text))
  ))
 (list 'f5-count-15 (let* ((source (concat (unibyte-string #x80 #xf5 #xa8 #xaf) "X  Y" (make-string 15 ?b) "---"))
       (text (decode-coding-string source 'emacs-mule-unix)))
  (list (list 'source (length source) (string-bytes source))
               (dispfix-comp-grammar-facts text))
  ))
 (list 'f5-count-16 (let* ((source (concat (unibyte-string #x80 #xf5 #xa8 #xb0) "X  Y" (make-string 16 ?b) "---"))
       (text (decode-coding-string source 'emacs-mule-unix)))
  (list (list 'source (length source) (string-bytes source))
               (dispfix-comp-grammar-facts text))
  ))
)"###,
        expect![[
            r##""OK ((f2-count-0 ((source 23 23) (23 27 (4194176 4194290 4194212 4194208 98 98 98 98 98 98 98 98 98 98 98 98 98 98 98 98 45 45 45) ((0 23 nil nil))))) (f2-count-1 ((source 23 23) (19 19 (98 98 98 98 98 98 98 98 98 98 98 98 98 98 98 98 45 45 45) ((0 1 nil ((1))) (1 19 nil nil))))) (f2-count-15 ((source 23 23) (19 19 (98 98 98 98 98 98 98 98 98 98 98 98 98 98 98 98 45 45 45) ((0 15 nil ((15))) (15 19 nil nil))))) (f2-count-16 ((source 23 23) (23 27 (4194176 4194290 4194212 4194224 98 98 98 98 98 98 98 98 98 98 98 98 98 98 98 98 45 45 45) ((0 23 nil nil))))) (f2-invalid-bytes-3 ((source 9 9) (9 13 (4194176 4194290 4194211 4194210 97 98 45 45 45) ((0 9 nil nil))))) (f2-invalid-bytes-5 ((source 9 9) (9 13 (4194176 4194290 4194213 4194210 97 98 45 45 45) ((0 9 nil nil))))) (f4-count-15 ((source 23 23) (18 18 (98 98 98 98 98 98 98 98 98 98 98 98 98 98 98 45 45 45) ((0 15 nil ((15 . \"X\"))) (15 18 nil nil))))) (f4-count-16 ((source 24 24) (24 28 (4194176 4194292 4194213 4194224 88 98 98 98 98 98 98 98 98 98 98 98 98 98 98 98 98 45 45 45) ((0 24 nil nil))))) (f5-count-15 ((source 26 26) (18 18 (98 98 98 98 98 98 98 98 98 98 98 98 98 98 98 45 45 45) ((0 15 nil ((15 . [88 0 89]))) (15 18 nil nil))))) (f5-count-16 ((source 27 27) (27 31 (4194176 4194293 4194216 4194224 88 32 32 89 98 98 98 98 98 98 98 98 98 98 98 98 98 98 98 98 45 45 45) ((0 27 nil nil))))))""##
        ]],
    );
}

#[test]
fn emacs_mule_composition_component_budget_and_pending_recovery() {
    assert_matrix(
        r###"(list
 (list 'f4-zero-component-count (let* ((source (concat (unibyte-string #x80 #xf4 #xa4 #xa2) "Xab---"))
       (text (decode-coding-string source 'emacs-mule-unix)))
  (list (list 'source (length source) (string-bytes source))
               (dispfix-comp-grammar-facts text))
  ))
 (list 'f4-negative-component-count (let* ((source (concat (unibyte-string #x80 #xf4 #xa3 #xa2) "Xab---"))
       (text (decode-coding-string source 'emacs-mule-unix)))
  (list (list 'source (length source) (string-bytes source))
               (dispfix-comp-grammar-facts text))
  ))
 (list 'f4-component-count-overshoot-latin (let* ((source (concat (unibyte-string #x80 #xf4 #xa5 #xa2 #x81 #xe9) "ab---"))
       (text (decode-coding-string source 'emacs-mule-unix)))
  (list (list 'source (length source) (string-bytes source))
               (dispfix-comp-grammar-facts text))
  ))
 (list 'f5-expanded-incomplete-rule-first (let* ((source (apply #'string (mapcar #'unibyte-char-to-multibyte (string-to-list (concat (unibyte-string #x80 #xf5 #xa8 #xa2) "X")))))
       (text (decode-coding-string source 'emacs-mule-unix)))
  (list (list 'source (length source) (string-bytes source))
               (dispfix-comp-grammar-facts text))
  ))
 (list 'f5-expanded-incomplete-rule-second (let* ((source (apply #'string (mapcar #'unibyte-char-to-multibyte (string-to-list (concat (unibyte-string #x80 #xf5 #xa8 #xa2) "X ")))))
       (text (decode-coding-string source 'emacs-mule-unix)))
  (list (list 'source (length source) (string-bytes source))
               (dispfix-comp-grammar-facts text))
  ))
 (list 'f4-expanded-incomplete-visible (let* ((source (apply #'string (mapcar #'unibyte-char-to-multibyte (string-to-list (concat (unibyte-string #x80 #xf4 #xa5 #xa2) "Xa")))))
       (text (decode-coding-string source 'emacs-mule-unix)))
  (list (list 'source (length source) (string-bytes source))
               (dispfix-comp-grammar-facts text))
  ))
)"###,
        expect![[
            r##""OK ((f4-zero-component-count ((source 10 10) (10 14 (4194176 4194292 4194212 4194210 88 97 98 45 45 45) ((0 10 nil nil))))) (f4-negative-component-count ((source 10 10) (10 14 (4194176 4194292 4194211 4194210 88 97 98 45 45 45) ((0 10 nil nil))))) (f4-component-count-overshoot-latin ((source 11 11) (10 15 (4194176 4194292 4194213 4194210 233 97 98 45 45 45) ((0 10 nil nil))))) (f5-expanded-incomplete-rule-first ((source 5 9) (5 9 (4194176 4194293 4194216 4194210 88) ((0 5 nil nil))))) (f5-expanded-incomplete-rule-second ((source 6 10) (6 10 (4194176 4194293 4194216 4194210 88 32) ((0 6 nil nil))))) (f4-expanded-incomplete-visible ((source 6 10) (6 10 (4194176 4194292 4194213 4194210 88 97) ((0 6 nil nil))))))""##
        ]],
    );
}

#[test]
fn emacs_mule_composition_relative_workspace_adjacent_boundaries() {
    assert_matrix(
        r###"(list
 (list 'workspace-f2-16360 (let* ((source (concat (make-string 16360 ?a) (unibyte-string #x80 #xf2 #xa4 #xa2) "bc---"))
       (text (decode-coding-string source 'emacs-mule-unix)))
  (list (list 'source (length source) (string-bytes source))
               (dispfix-comp-grammar-facts text))
  ))
 (list 'workspace-f2-16361 (let* ((source (concat (make-string 16361 ?a) (unibyte-string #x80 #xf2 #xa4 #xa2) "bc---"))
       (text (decode-coding-string source 'emacs-mule-unix)))
  (list (list 'source (length source) (string-bytes source))
               (dispfix-comp-grammar-facts text))
  ))
 (list 'workspace-f2-16362 (let* ((source (concat (make-string 16362 ?a) (unibyte-string #x80 #xf2 #xa4 #xa2) "bc---"))
       (text (decode-coding-string source 'emacs-mule-unix)))
  (list (list 'source (length source) (string-bytes source))
               (dispfix-comp-grammar-facts text))
  ))
 (list 'workspace-f2-16363 (let* ((source (concat (make-string 16363 ?a) (unibyte-string #x80 #xf2 #xa4 #xa2) "bc---"))
       (text (decode-coding-string source 'emacs-mule-unix)))
  (list (list 'source (length source) (string-bytes source))
               (dispfix-comp-grammar-facts text))
  ))
 (list 'workspace-f2-16364 (let* ((source (concat (make-string 16364 ?a) (unibyte-string #x80 #xf2 #xa4 #xa2) "bc---"))
       (text (decode-coding-string source 'emacs-mule-unix)))
  (list (list 'source (length source) (string-bytes source))
               (dispfix-comp-grammar-facts text))
  ))
 (list 'workspace-f2-16367 (let* ((source (concat (make-string 16367 ?a) (unibyte-string #x80 #xf2 #xa4 #xa2) "bc---"))
       (text (decode-coding-string source 'emacs-mule-unix)))
  (list (list 'source (length source) (string-bytes source))
               (dispfix-comp-grammar-facts text))
  ))
 (list 'workspace-f2-16368 (let* ((source (concat (make-string 16368 ?a) (unibyte-string #x80 #xf2 #xa4 #xa2) "bc---"))
       (text (decode-coding-string source 'emacs-mule-unix)))
  (list (list 'source (length source) (string-bytes source))
               (dispfix-comp-grammar-facts text))
  ))
 (list 'workspace-f2-16369 (let* ((source (concat (make-string 16369 ?a) (unibyte-string #x80 #xf2 #xa4 #xa2) "bc---"))
       (text (decode-coding-string source 'emacs-mule-unix)))
  (list (list 'source (length source) (string-bytes source))
               (dispfix-comp-grammar-facts text))
  ))
)"###,
        expect![[
            r##""OK ((workspace-f2-16360 ((source 16369 16369) (16365 16365 (head (97 97 97 97 97 97) tail (97 97 97 97 97 97 97 97 97 97 97 98 99 45 45 45)) ((0 16360 nil nil) (16360 16362 nil ((2))) (16362 16365 nil nil))))) (workspace-f2-16361 ((source 16370 16370) (16366 16366 (head (97 97 97 97 97 97) tail (97 97 97 97 97 97 97 97 97 97 97 98 99 45 45 45)) ((0 16361 nil nil) (16361 16363 nil ((2))) (16363 16366 nil nil))))) (workspace-f2-16362 ((source 16371 16371) (16371 16375 (head (97 97 97 97 97 97) tail (97 97 97 97 97 97 97 4194176 4194290 4194212 4194210 98 99 45 45 45)) ((0 16371 nil nil))))) (workspace-f2-16363 ((source 16372 16372) (16372 16376 (head (97 97 97 97 97 97) tail (97 97 97 97 97 97 97 4194176 4194290 4194212 4194210 98 99 45 45 45)) ((0 16372 nil nil))))) (workspace-f2-16364 ((source 16373 16373) (16373 16377 (head (97 97 97 97 97 97) tail (97 97 97 97 97 97 97 4194176 4194290 4194212 4194210 98 99 45 45 45)) ((0 16373 nil nil))))) (workspace-f2-16367 ((source 16376 16376) (16376 16380 (head (97 97 97 97 97 97) tail (97 97 97 97 97 97 97 4194176 4194290 4194212 4194210 98 99 45 45 45)) ((0 16376 nil nil))))) (workspace-f2-16368 ((source 16377 16377) (16373 16373 (head (97 97 97 97 97 97) tail (97 97 97 97 97 97 97 97 97 97 97 98 99 45 45 45)) ((0 16368 nil nil) (16368 16370 nil ((2))) (16370 16373 nil nil))))) (workspace-f2-16369 ((source 16378 16378) (16374 16374 (head (97 97 97 97 97 97) tail (97 97 97 97 97 97 97 97 97 97 97 98 99 45 45 45)) ((0 16369 nil nil) (16369 16371 nil ((2))) (16371 16374 nil nil))))))""##
        ]],
    );
}

#[test]
fn emacs_mule_composition_alternate_workspace_adjacent_boundaries() {
    assert_matrix(
        r###"(list
 (list 'workspace-f4-16359 (let* ((source (concat (make-string 16359 ?a) (unibyte-string #x80 #xf4 #xa6 #xa2) "XYbc---"))
       (text (decode-coding-string source 'emacs-mule-unix)))
  (list (list 'source (length source) (string-bytes source))
               (dispfix-comp-grammar-facts text))
  ))
 (list 'workspace-f4-16360 (let* ((source (concat (make-string 16360 ?a) (unibyte-string #x80 #xf4 #xa6 #xa2) "XYbc---"))
       (text (decode-coding-string source 'emacs-mule-unix)))
  (list (list 'source (length source) (string-bytes source))
               (dispfix-comp-grammar-facts text))
  ))
 (list 'workspace-f4-16361 (let* ((source (concat (make-string 16361 ?a) (unibyte-string #x80 #xf4 #xa6 #xa2) "XYbc---"))
       (text (decode-coding-string source 'emacs-mule-unix)))
  (list (list 'source (length source) (string-bytes source))
               (dispfix-comp-grammar-facts text))
  ))
 (list 'workspace-f4-16363 (let* ((source (concat (make-string 16363 ?a) (unibyte-string #x80 #xf4 #xa6 #xa2) "XYbc---"))
       (text (decode-coding-string source 'emacs-mule-unix)))
  (list (list 'source (length source) (string-bytes source))
               (dispfix-comp-grammar-facts text))
  ))
 (list 'workspace-f4-16368 (let* ((source (concat (make-string 16368 ?a) (unibyte-string #x80 #xf4 #xa6 #xa2) "XYbc---"))
       (text (decode-coding-string source 'emacs-mule-unix)))
  (list (list 'source (length source) (string-bytes source))
               (dispfix-comp-grammar-facts text))
  ))
)"###,
        expect![[
            r##""OK ((workspace-f4-16359 ((source 16370 16370) (16364 16364 (head (97 97 97 97 97 97) tail (97 97 97 97 97 97 97 97 97 97 97 98 99 45 45 45)) ((0 16359 nil nil) (16359 16361 nil ((2 . \"XY\"))) (16361 16364 nil nil))))) (workspace-f4-16360 ((source 16371 16371) (16371 16375 (head (97 97 97 97 97 97) tail (97 97 97 97 97 4194176 4194292 4194214 4194210 88 89 98 99 45 45 45)) ((0 16371 nil nil))))) (workspace-f4-16361 ((source 16372 16372) (16372 16376 (head (97 97 97 97 97 97) tail (97 97 97 97 97 4194176 4194292 4194214 4194210 88 89 98 99 45 45 45)) ((0 16372 nil nil))))) (workspace-f4-16363 ((source 16374 16374) (16374 16378 (head (97 97 97 97 97 97) tail (97 97 97 97 97 4194176 4194292 4194214 4194210 88 89 98 99 45 45 45)) ((0 16374 nil nil))))) (workspace-f4-16368 ((source 16379 16379) (16373 16373 (head (97 97 97 97 97 97) tail (97 97 97 97 97 97 97 97 97 97 97 98 99 45 45 45)) ((0 16368 nil nil) (16368 16370 nil ((2 . \"XY\"))) (16370 16373 nil nil))))))""##
        ]],
    );
}

#[test]
fn emacs_mule_composition_deferred_charset_metadata_and_identity() {
    assert_matrix(
        r###"(list
 (list 'latin-before (let* ((source (concat (unibyte-string #x81 #xe9 #x80 #xf2 #xa4 #xa2) "ab---")) (text (decode-coding-string source 'emacs-mule-unix)))
  (list (list 'source (length source) (string-bytes source) (multibyte-string-p source))
               (dispfix-comp-meta text))
  ))
 (list 'latin-inside-first (let* ((source (concat (unibyte-string #x80 #xf2 #xa4 #xa2 #x81 #xe9) "b---")) (text (decode-coding-string source 'emacs-mule-unix)))
  (list (list 'source (length source) (string-bytes source) (multibyte-string-p source))
               (dispfix-comp-meta text))
  ))
 (list 'latin-inside-second (let* ((source (concat (unibyte-string #x80 #xf2 #xa4 #xa2) "a" (unibyte-string #x81 #xe9) "---")) (text (decode-coding-string source 'emacs-mule-unix)))
  (list (list 'source (length source) (string-bytes source) (multibyte-string-p source))
               (dispfix-comp-meta text))
  ))
 (list 'latin-after (let* ((source (concat (unibyte-string #x80 #xf2 #xa4 #xa2) "ab" (unibyte-string #x81 #xe9) "---")) (text (decode-coding-string source 'emacs-mule-unix)))
  (list (list 'source (length source) (string-bytes source) (multibyte-string-p source))
               (dispfix-comp-meta text))
  ))
 (list 'latin-before-inside-after (let* ((source (concat (unibyte-string #x81 #xe9 #x80 #xf2 #xa4 #xa2 #x81 #xe9) "b" (unibyte-string #x81 #xe9) "---")) (text (decode-coding-string source 'emacs-mule-unix)))
  (list (list 'source (length source) (string-bytes source) (multibyte-string-p source))
               (dispfix-comp-meta text))
  ))
 (list 'latin-prefix-chinese-inside (let* ((source (concat (unibyte-string #x81 #xe9 #x80 #xf2 #xa4 #xa2 #x91 #xa4 #xa2) "b---")) (text (decode-coding-string source 'emacs-mule-unix)))
  (list (list 'source (length source) (string-bytes source) (multibyte-string-p source))
               (dispfix-comp-meta text))
  ))
 (list 'overlap-plist-order (let* ((source (concat (unibyte-string #x81 #xe9 #x80 #xf2 #xa4 #xa2) "ab---"))
       (text (decode-coding-string source 'emacs-mule-unix)))
  (mapcar (lambda (position) (list position (text-properties-at position text)))
                '(0 1 2 3))
  ))
 (list 'overlap-eq (let* ((text (decode-coding-string
              (concat (unibyte-string #x81 #xe9 #x80 #xf2 #xa4 #xa2) "ab---")
              'emacs-mule-unix))
       (one (get-text-property 1 'composition text))
       (two (get-text-property 2 'composition text)))
  (list one two (eq one two)
               (text-properties-at 1 text) (text-properties-at 2 text))
  ))
)"###,
        expect![[
            r##""OK ((latin-before ((source 11 11 nil) (6 7 t (233 97 98 45 45 45) ((0 1 nil nil) (1 2 nil ((2))) (2 3 latin-iso8859-1 ((2))) (3 6 nil nil))))) (latin-inside-first ((source 10 10 nil) (5 6 t (233 98 45 45 45) ((0 2 nil ((2))) (2 5 nil nil))))) (latin-inside-second ((source 10 10 nil) (5 6 t (97 233 45 45 45) ((0 2 nil ((2))) (2 5 nil nil))))) (latin-after ((source 11 11 nil) (6 7 t (97 98 233 45 45 45) ((0 2 nil ((2))) (2 3 latin-iso8859-1 nil) (3 6 nil nil))))) (latin-before-inside-after ((source 14 14 nil) (7 10 t (233 233 98 233 45 45 45) ((0 1 nil nil) (1 2 nil ((2))) (2 3 latin-iso8859-1 ((2))) (3 4 latin-iso8859-1 nil) (4 7 nil nil))))) (latin-prefix-chinese-inside ((source 13 13 nil) (6 9 t (233 12354 98 45 45 45) ((0 1 nil nil) (1 2 nil ((2))) (2 3 latin-iso8859-1 ((2))) (3 6 nil nil))))) (overlap-plist-order ((0 nil) (1 (composition ((2)))) (2 (charset latin-iso8859-1 composition ((2)))) (3 nil))) (overlap-eq (((2)) ((2)) t (composition ((2))) (charset latin-iso8859-1 composition ((2))))))""##
        ]],
    );
}

#[test]
fn emacs_mule_composition_dos_invalid_length_and_mac_conversion() {
    assert_matrix(
        r###"(list
 (list 'find-dos-crlf (let* ((source (concat (unibyte-string #x80 #xf2 #xa4 #xa2) "\r\n---"))
       (text (decode-coding-string source 'emacs-mule-dos))
       (raw (copy-tree (get-text-property 0 'composition text))))
  (list (dispfix-comp-meta text) raw
               (find-composition 0 nil text nil)
               (find-composition 0 nil text t))
  ))
 (list 'find-dos-end-before-lf (let* ((source (concat (unibyte-string #x80 #xf2 #xa4 #xa2) "a\r\n---"))
       (text (decode-coding-string source 'emacs-mule-dos))
       (raw (copy-tree (get-text-property 0 'composition text))))
  (list (dispfix-comp-meta text) raw
               (find-composition 0 nil text nil)
               (find-composition 0 nil text t))
  ))
 (list 'find-dos-three-crlf (let* ((source (concat (unibyte-string #x80 #xf2 #xa4 #xa3) "a\r\n---"))
       (text (decode-coding-string source 'emacs-mule-dos))
       (raw (copy-tree (get-text-property 0 'composition text))))
  (list (dispfix-comp-meta text) raw
               (find-composition 0 nil text nil)
               (find-composition 0 nil text t))
  ))
 (list 'dos-composed-cr-a (let* ((source (concat (unibyte-string #x80 #xf2 #xa4 #xa2) "\ra---")) (text (decode-coding-string source 'emacs-mule-dos)))
  (list (list 'source (length source) (string-bytes source) (multibyte-string-p source))
               (dispfix-comp-meta text))
  ))
 (list 'mac-composed-cr (let* ((source (concat (unibyte-string #x80 #xf2 #xa4 #xa2) "a\r---")) (text (decode-coding-string source 'emacs-mule-mac)))
  (list (list 'source (length source) (string-bytes source) (multibyte-string-p source))
               (dispfix-comp-meta text))
  ))
 (list 'mac-composed-crlf (let* ((source (concat (unibyte-string #x80 #xf2 #xa4 #xa2) "\r\n---")) (text (decode-coding-string source 'emacs-mule-mac)))
  (list (list 'source (length source) (string-bytes source) (multibyte-string-p source))
               (dispfix-comp-meta text))
  ))
)"###,
        expect![[
            r##""OK ((find-dos-crlf ((4 4 t (10 45 45 45) ((0 1 nil ((2))) (1 4 nil nil))) ((2)) (0 1 nil) (0 1 nil))) (find-dos-end-before-lf ((5 5 t (97 10 45 45 45) ((0 1 nil ((2))) (1 5 nil nil))) ((2)) (0 1 nil) (0 1 nil))) (find-dos-three-crlf ((5 5 t (97 10 45 45 45) ((0 2 nil ((3))) (2 5 nil nil))) ((3)) (0 2 nil) (0 2 nil))) (dos-composed-cr-a ((source 9 9 nil) (5 5 t (13 97 45 45 45) ((0 2 nil ((2))) (2 5 nil nil))))) (mac-composed-cr ((source 9 9 nil) (5 5 t (97 10 45 45 45) ((0 2 nil ((2))) (2 5 nil nil))))) (mac-composed-crlf ((source 9 9 nil) (5 5 t (10 10 45 45 45) ((0 2 nil ((2))) (2 5 nil nil))))))""##
        ]],
    );
}

#[test]
fn emacs_mule_composition_expanded_byte8_and_literal_sources() {
    assert_matrix(
        r###"(list
 (list 'expanded-byte8 (let* ((source (dispfix-comp-expanded (concat (unibyte-string #x80 #xf2 #xa4 #xa2 #x81 #xe9) "b---"))) (text (decode-coding-string source 'emacs-mule-unix)))
  (list (list 'source (length source) (string-bytes source) (multibyte-string-p source))
               (dispfix-comp-meta text))
  ))
 (list 'expanded-latin-before-inside-after (let* ((source (dispfix-comp-expanded (concat (unibyte-string #x81 #xe9 #x80 #xf2 #xa4 #xa2 #x81 #xe9) "b" (unibyte-string #x81 #xe9) "---"))) (text (decode-coding-string source 'emacs-mule-unix)))
  (list (list 'source (length source) (string-bytes source) (multibyte-string-p source))
               (dispfix-comp-meta text))
  ))
 (list 'literal-interrupts (let* ((source (concat (dispfix-comp-expanded (unibyte-string #x80 #xf2 #xa4 #xa2)) (string #x2603) "b---")) (text (decode-coding-string source 'emacs-mule-unix)))
  (list (list 'source (length source) (string-bytes source) (multibyte-string-p source))
               (dispfix-comp-meta text))
  ))
 (list 'literal-after-first-composed-char (let* ((source (concat (dispfix-comp-expanded (unibyte-string #x80 #xf2 #xa4 #xa2))
                               "a" (string #x2603) "b---"))
       (text (decode-coding-string source 'emacs-mule-unix)))
  (list (list 'source (length source) (string-bytes source) (multibyte-string-p source))
               (dispfix-comp-meta text))
  ))
)"###,
        expect![[
            r##""OK ((expanded-byte8 ((source 10 16 t) (5 6 t (233 98 45 45 45) ((0 2 nil ((2))) (2 5 nil nil))))) (expanded-latin-before-inside-after ((source 14 24 t) (7 10 t (233 233 98 233 45 45 45) ((0 1 nil nil) (1 2 nil ((2))) (2 3 latin-iso8859-1 ((2))) (3 4 latin-iso8859-1 nil) (4 7 nil nil))))) (literal-interrupts ((source 9 15 t) (9 15 t (4194176 4194290 4194212 4194210 9731 98 45 45 45) ((0 9 nil nil))))) (literal-after-first-composed-char ((source 10 16 t) (10 16 t (4194176 4194290 4194212 4194210 97 9731 98 45 45 45) ((0 10 nil nil))))))""##
        ]],
    );
}

#[test]
fn emacs_mule_composition_buffer_destinations_and_unibyte_coordinates() {
    assert_matrix(
        r###"(list
 (list 'dest-ascii (let ((source (concat (unibyte-string #x80 #xf2 #xa4 #xa2) "ab---")))
 (mapcar (lambda (multibyte)
  (with-temp-buffer
   (set-buffer-multibyte multibyte) (insert "XY") (goto-char 2)
   (let ((count (decode-coding-string source 'emacs-mule-unix nil (current-buffer))))
    (list multibyte count (point) (dispfix-comp-meta (buffer-string)))))) '(t nil))
 ))
 (list 'dest-latin (let ((source (concat (unibyte-string #x81 #xe9 #x80 #xf2 #xa4 #xa2 #x81 #xe9) "b" (unibyte-string #x81 #xe9) "---")))
 (mapcar (lambda (multibyte)
  (with-temp-buffer
   (set-buffer-multibyte multibyte) (insert "XY") (goto-char 2)
   (let ((count (decode-coding-string source 'emacs-mule-unix nil (current-buffer))))
    (list multibyte count (point) (dispfix-comp-meta (buffer-string)))))) '(t nil))
 ))
 (list 'dest-dos (let ((source (concat (unibyte-string #x80 #xf2 #xa4 #xa3) "a\r\n---")))
 (mapcar (lambda (multibyte)
  (with-temp-buffer
   (set-buffer-multibyte multibyte) (insert "XY") (goto-char 2)
   (let ((count (decode-coding-string source 'emacs-mule-dos nil (current-buffer))))
    (list multibyte count (point) (dispfix-comp-meta (buffer-string)))))) '(t nil))
 ))
)"###,
        expect![[
            r##""OK ((dest-ascii ((t 5 2 (7 7 t (88 97 98 45 45 45 89) ((0 1 nil nil) (1 3 nil ((2))) (3 7 nil nil)))) (nil 5 2 (7 7 nil (88 97 98 45 45 45 89) ((0 1 nil nil) (1 3 nil ((2))) (3 7 nil nil)))))) (dest-latin ((t 7 2 (9 12 t (88 233 233 98 233 45 45 45 89) ((0 2 nil nil) (2 3 nil ((2))) (3 4 latin-iso8859-1 ((2))) (4 5 latin-iso8859-1 nil) (5 9 nil nil)))) (nil 7 2 (12 12 nil (88 195 169 195 169 98 195 169 45 45 45 89) ((0 2 nil nil) (2 3 nil ((2))) (3 4 latin-iso8859-1 ((2))) (4 5 latin-iso8859-1 nil) (5 12 nil nil)))))) (dest-dos ((t 5 2 (7 7 t (88 97 10 45 45 45 89) ((0 1 nil nil) (1 3 nil ((3))) (3 7 nil nil)))) (nil 5 2 (7 7 nil (88 97 10 45 45 45 89) ((0 1 nil nil) (1 3 nil ((3))) (3 7 nil nil)))))))""##
        ]],
    );
}

// Aggregate acknowledgement separates the pipe writes; callback framing is
// normalized by concatenation and is never asserted. Pending state crosses GC.
#[test]
fn emacs_mule_composition_process_pending_composition_survives_gc() {
    assert_matrix(
        r###"(progn
(defun neomacs-mule-state-filter (process text)
  (process-put process 'aggregate
               (concat (or (process-get process 'aggregate) "") text)))
(let ((read-process-output-max 4096)
      (process-adaptive-read-buffering nil)
      (first (concat (make-string 100 ?x) (unibyte-string #x80 #xf2 #xa4 #xa4) "a"))
      (second (concat "bcd" (make-string 200 ?-)))
      process first-length)
  (unwind-protect
      (progn
        (setq process
              (make-process :name "mule-composition-process-state"
                            :command (list (executable-find "cat"))
                            :buffer nil :connection-type 'pipe
                            :coding '(emacs-mule-unix . no-conversion)
                            :noquery t :sentinel #'ignore
                            :filter #'neomacs-mule-state-filter))
        (process-put process 'aggregate "")
        (process-send-string process first)
        (let ((attempt 0))
          (while (and (< (length (process-get process 'aggregate)) 100)
                      (process-live-p process) (< attempt 200))
            (accept-process-output process 0.02)
            (setq attempt (1+ attempt))))
        (setq first-length (length (process-get process 'aggregate)))
        (garbage-collect)
        (process-put process 'gc-done t)
        (process-send-string process second)
        (process-send-eof process)
        (let ((attempt 0))
          (while (and (process-live-p process) (< attempt 300))
            (accept-process-output process 0.02)
            (setq attempt (1+ attempt))))
        (let ((attempt 0) (more t))
          (while (and more (< attempt 100))
            (setq more (accept-process-output process 0)
                  attempt (1+ attempt))))
        (let* ((text (process-get process 'aggregate))
               (prop (and (> (length text) 100)
                          (get-text-property 100 'composition text)))
               (bounds (and prop
                            (list (previous-single-property-change 101 'composition text 0)
                                  (next-single-property-change 100 'composition text
                                                               (length text))))))
          (list (list 'first first-length)
                (list 'total (length text) (string-bytes text)
                      (equal (substring-no-properties text)
                             (concat (make-string 100 ?x) "abcd" (make-string 200 ?-))))
                (list 'composition prop bounds)
                (list 'gc-between-phases (process-get process 'gc-done))
                (list 'status (process-status process) (process-exit-status process)))))
    (when process
      (ignore-errors (delete-process process))))))"###,
        expect![[
            r##""OK ((first 100) (total 304 304 t) (composition ((4)) (100 104)) (gc-between-phases t) (status exit 0))""##
        ]],
    );
}

// GNU Fstring keeps ASCII components unibyte, while Latin and byte8 are
// multibyte. Every control also checks the property exists and its contents.
#[test]
fn emacs_mule_composition_component_types_match_string_and_vector_constructors() {
    assert_matrix(
        r###"(progn
(defun neomacs-mule-component-type-facts (source)
 (let* ((text (decode-coding-string source 'emacs-mule-unix))
        (property (get-text-property 0 'composition text))
        (components (and property (cdr (car property)))))
  (list (and property t) (and property (car (car property)))
        (cond ((stringp components) 'string) ((vectorp components) 'vector) (t 'other))
        (and (stringp components) (multibyte-string-p components))
        (cond ((stringp components)
               (list (length components) (string-bytes components) (string-to-list components)))
              ((vectorp components) (append components nil))
              (t components))
        (string-to-list text))))
(list
 (list 'f4-ascii-string (neomacs-mule-component-type-facts (concat (unibyte-string #x80 #xf4 #xa6 #xa2) "XYab---")))
 (list 'f4-latin-string (neomacs-mule-component-type-facts (concat (unibyte-string #x80 #xf4 #xa6 #xa1 #x81 #xe9) "a---")))
 (list 'f4-eight-bit-string (neomacs-mule-component-type-facts (concat (unibyte-string #x80 #xf4 #xa5 #xa1 #x9e) "a---")))
 (list 'old-one-rule-string (neomacs-mule-component-type-facts (concat (unibyte-string #x80 #xff #xa0 #xe1) "-------")))
 (list 'f3-one-string (neomacs-mule-component-type-facts (concat (unibyte-string #x80 #xf3 #xa5 #xa1) "Xa---")))
 (list 'f3-two-string (neomacs-mule-component-type-facts (concat (unibyte-string #x80 #xf3 #xa8 #xa2) "WXYZab---")))
 (list 'f5-rule-vector (neomacs-mule-component-type-facts (concat (unibyte-string #x80 #xf5 #xa8 #xa2) "X  Yab---")))
))"###,
        expect![[
            r##""OK ((f4-ascii-string (t 2 string nil (2 2 (88 89)) (97 98 45 45 45))) (f4-latin-string (t 1 string t (1 2 (233)) (97 45 45 45))) (f4-eight-bit-string (t 1 string t (1 2 (4194206)) (97 45 45 45))) (old-one-rule-string (t 1 string nil (1 1 (97)) (97 45 45 45 45 45 45 45))) (f3-one-string (t 1 string nil (1 1 (88)) (97 45 45 45))) (f3-two-string (t 2 string nil (4 4 (87 88 89 90)) (97 98 45 45 45))) (f5-rule-vector (t 2 vector nil (88 0 89) (97 98 45 45 45))))""##
        ]],
    );
}

// A later dangling old rule retains its full BYTE8_TO_CHAR integer in the
// packet. The earlier bounded F3 scan observes that word before text encoding.
#[test]
fn emacs_mule_composition_future_scan_keeps_full_recovered_byte8_word() {
    assert_matrix(
        r###"(let* ((source (concat (unibyte-string #x80 #xf3 #xa5 #xa5) "Xabcde" (unibyte-string #x80 #xff #xa0 #xe1 #xf0) "Z--------")) (text (decode-coding-string source 'emacs-mule-unix))) (list (string-to-list text) (get-text-property 0 'composition text)))"###,
        expect![[
            r##""OK ((97 98 99 100 101 97 8 90 45 45 45 45 45 45 45 45) ((5 . [88 97 98 99 100 101 1 1 0 1 97 4194312])))""##
        ]],
    );
}

// The same bounded aggregate/GC fixture exercises four pending parser states;
// callback framing is normalized solely by concatenation.
#[test]
fn emacs_mule_composition_pending_phases_survive_gc_like_gnu() {
    assert_matrix(
        r###"(progn
(defun neomacs-mule-state-filter (process text)
  (process-put process 'aggregate
               (concat (or (process-get process 'aggregate) "") text)))
(defun neomacs-mule-pending-phase (first second expected-text)
(let ((read-process-output-max 4096)
      (process-adaptive-read-buffering nil)


      process first-length)
  (unwind-protect
      (progn
        (setq process
              (make-process :name "mule-composition-process-state"
                            :command (list (executable-find "cat"))
                            :buffer nil :connection-type 'pipe
                            :coding '(emacs-mule-unix . no-conversion)
                            :noquery t :sentinel #'ignore
                            :filter #'neomacs-mule-state-filter))
        (process-put process 'aggregate "")
        (process-send-string process first)
        (let ((attempt 0))
          (while (and (< (length (process-get process 'aggregate)) 100)
                      (process-live-p process) (< attempt 200))
            (accept-process-output process 0.02)
            (setq attempt (1+ attempt))))
        (setq first-length (length (process-get process 'aggregate)))
        (garbage-collect)
        (process-put process 'gc-done t)
        (process-send-string process second)
        (process-send-eof process)
        (let ((attempt 0))
          (while (and (process-live-p process) (< attempt 300))
            (accept-process-output process 0.02)
            (setq attempt (1+ attempt))))
        (let ((attempt 0) (more t))
          (while (and more (< attempt 100))
            (setq more (accept-process-output process 0)
                  attempt (1+ attempt))))
        (let* ((text (process-get process 'aggregate))
               (prop (and (> (length text) 100)
                          (get-text-property 100 'composition text)))
               (bounds (and prop
                            (list (previous-single-property-change 101 'composition text 0)
                                  (next-single-property-change 100 'composition text
                                                               (length text))))))
          (list (list 'input (string-bytes first) (string-bytes second))
                (list 'first first-length)
                (list 'total (length text) (string-bytes text)
                      (equal (substring-no-properties text) expected-text))
                (list 'composition prop bounds)
                (list 'gc-between-phases (process-get process 'gc-done))
                (list 'status (process-status process) (process-exit-status process)))))
    (when process
      (ignore-errors (delete-process process)))))
)
(list
 (list 'f4-partial-alternate (neomacs-mule-pending-phase (concat (make-string 100 ?x) (unibyte-string #x80 #xf4 #xa6 #xa2) "X") (concat "Yab" (make-string 200 ?-)) (concat (make-string 100 ?x) "ab" (make-string 200 ?-))))
 (list 'old-relative-between-components (neomacs-mule-pending-phase (concat (make-string 100 ?x) (unibyte-string #x80 #xa0 #xe1)) (concat (unibyte-string #xa0 #xe2) (make-string 200 ?-)) (concat (make-string 100 ?x) "ab" (make-string 200 ?-))))
 (list 'old-rule-before-rule (neomacs-mule-pending-phase (concat (make-string 100 ?x) (unibyte-string #x80 #xff #xa0 #xe1)) (concat (unibyte-string #xa0 #xa0 #xe2) (make-string 200 ?-)) (concat (make-string 100 ?x) "ab" (make-string 200 ?-))))
 (list 'f5-partial-rule-reference (neomacs-mule-pending-phase (concat (make-string 100 ?x) (unibyte-string #x80 #xf5 #xa8 #xa2) "X ") (concat " Yab" (make-string 200 ?-)) (concat (make-string 100 ?x) (apply #'string (mapcar #'unibyte-char-to-multibyte '(#x80 #xf5 #xa8 #xa2))) "XYab" (make-string 200 ?-))))
))"###,
        expect![[
            r##""OK ((f4-partial-alternate ((input 105 203) (first 100) (total 302 302 t) (composition ((2 . \"XY\")) (100 102)) (gc-between-phases t) (status exit 0))) (old-relative-between-components ((input 103 202) (first 100) (total 302 302 t) (composition ((2)) (100 102)) (gc-between-phases t) (status exit 0))) (old-rule-before-rule ((input 104 203) (first 100) (total 302 302 t) (composition ((2 . [97 0 98])) (100 102)) (gc-between-phases t) (status exit 0))) (f5-partial-rule-reference ((input 106 204) (first 100) (total 308 312 t) (composition nil nil) (gc-between-phases t) (status exit 0))))""##
        ]],
    );
}

// Old MSEQ control codes 1 and 2 collide with the helper return sentinels;
// these are the checked recovery results, including the reconstructed header.
#[test]
fn emacs_mule_composition_old_helper_sentinel_collisions_restore_header() {
    assert_matrix(
        r###"(list
 (list 'old-control-1 (let ((text (decode-coding-string
             (concat (unibyte-string #x80 #xa0 #x81) "---")
             'emacs-mule-unix)))
  (list (length text) (string-bytes text) (string-to-list text)
        (get-text-property 0 'composition text)
        (next-single-property-change 0 'composition text (length text)))))
 (list 'old-control-2 (let ((text (decode-coding-string
             (concat (unibyte-string #x80 #xa0 #x82) "---")
             'emacs-mule-unix)))
  (list (length text) (string-bytes text) (string-to-list text)
        (get-text-property 0 'composition text)
        (next-single-property-change 0 'composition text (length text)))))
)"###,
        expect![[
            r##""OK ((old-control-1 (9 15 (4194176 4194290 4194208 4194208 4194208 4194177 45 45 45) nil 9)) (old-control-2 (9 15 (4194176 4194290 4194208 4194208 4194208 4194178 45 45 45) nil 9)))""##
        ]],
    );
}

// A complete old control-2 MSEQ collides with the helper's -2 sentinel.
// GNU coding.c:7400-7417 retries SUCCESS with remaining source, so the later
// complete Latin sequence must still decode and publish its charset property.
#[test]
fn emacs_mule_composition_old_incomplete_sentinel_retries_decoding() {
    assert_matrix(
        r###"(let* ((source (concat (unibyte-string #x80 #xa0 #xe1 #xa0 #x82 #x81 #xe9) "--")) (text (decode-coding-string source 'emacs-mule-unix))) (list (string-to-list text) (get-text-property 0 'composition text) (get-text-property 3 'charset text)))"###,
        expect![[r##""OK ((97 4194208 4194178 233 45 45) ((1)) latin-iso8859-1)""##]],
    );
}

// Preserve the decoding behavior around a header handoff: a saved DOS marker
// starts after the peek, while refill rewinds it. Literal continuation bytes
// and active-charset/workspace prefixes must retain their original meaning.
#[test]
fn emacs_mule_composition_headers_after_dos_lookahead_and_workspace_prefixes() {
    assert_matrix(
        r###"(progn
(defun dispfix-byte-fill (count byte)
  (let ((raw (make-string count 0)))
    (dotimes (i count) (aset raw i byte))
    raw))
(defun dispfix-onepass-facts (source coding)
  (let* ((text (decode-coding-string source coding))
         (len (length text)) (pos 0) runs)
    (while (< pos len)
      (let ((next (next-property-change pos text len)))
        (push (list pos next (text-properties-at pos text)) runs)
        (setq pos next)))
    (list len (string-bytes text)
          (string-to-list (substring text (max 0 (- len 14))))
          (nreverse runs))))
(let ((header (unibyte-string #x80 #xf2 #xa4 #xa2)))
  (list
    (list 'direct-valid (dispfix-onepass-facts (concat header "ab---") 'emacs-mule-dos))
    (list 'dos-peek-valid (dispfix-onepass-facts (concat (unibyte-string 13) header "ab---") 'emacs-mule-dos))
    (list 'dos-peek-invalid-method (dispfix-onepass-facts (unibyte-string 13 #x80 90 45 45 45) 'emacs-mule-dos))
    (list 'dos-peek-invalid-bytes (dispfix-onepass-facts (concat (unibyte-string 13 #x80 #xf2 #xa3 #xa2) "ab---") 'emacs-mule-dos))
    (list 'dos-peek-marker-eof (dispfix-onepass-facts (unibyte-string 13 #x80) 'emacs-mule-dos))
    (list 'dos-peek-method-eof (dispfix-onepass-facts (unibyte-string 13 #x80 #xf2) 'emacs-mule-dos))
    (list 'dos-peek-bytes-eof (dispfix-onepass-facts (unibyte-string 13 #x80 #xf2 #xa4) 'emacs-mule-dos))
    (list 'dos-peek-visible-eof (dispfix-onepass-facts (concat (unibyte-string 13) header "a") 'emacs-mule-dos))
    (list 'literal-u0400-only (dispfix-onepass-facts (concat (string #x400) "ab---") 'emacs-mule-unix))
    (list 'literal-u0400-before-marker
          (dispfix-onepass-facts
           (concat (string #x400)
                   (apply #'string (mapcar #'unibyte-char-to-multibyte '(128 242 164 162)))
                   "ab---") 'emacs-mule-unix))
    (list 'latin-prefix (dispfix-onepass-facts (concat (unibyte-string #x81 #xe9) header "ab---") 'emacs-mule-unix))
    (list 'latin-dos-prefix (dispfix-onepass-facts (concat (unibyte-string #x81 #xe9 13) header "ab---") 'emacs-mule-dos))
    (list 'workspace-marker-after-active-refill
          (dispfix-onepass-facts (concat (unibyte-string #x81 #xe9) (dispfix-byte-fill 16367 #xff) header "ab---") 'emacs-mule-unix))
    (list 'workspace-marker-header-straddles
          (dispfix-onepass-facts (concat (unibyte-string #x81 #xe9) (dispfix-byte-fill 16365 #xff) header "ab---") 'emacs-mule-unix))
    (list 'workspace-marker-with-seven-units
          (dispfix-onepass-facts (concat (dispfix-byte-fill 16361 97) header "ab---") 'emacs-mule-unix))
    (list 'workspace-dos-peek-refill-valid
          (dispfix-onepass-facts (concat (dispfix-byte-fill 16367 97) (unibyte-string 13) header "ab---") 'emacs-mule-dos))
    (list 'workspace-dos-peek-refill-invalid
          (dispfix-onepass-facts (concat (dispfix-byte-fill 16367 97) (unibyte-string 13 #x80 90 45 45 45)) 'emacs-mule-dos)))
  )
)"###,
        expect![[
            r##""OK ((direct-valid (5 5 (97 98 45 45 45) ((0 2 (composition ((2)))) (2 5 nil)))) (dos-peek-valid (6 6 (13 97 98 45 45 45) ((0 1 nil) (1 3 (composition ((2)))) (3 6 nil)))) (dos-peek-invalid-method (5 5 (13 90 45 45 45) ((0 5 nil)))) (dos-peek-invalid-bytes (9 12 (13 4194290 4194211 4194210 97 98 45 45 45) ((0 9 nil)))) (dos-peek-marker-eof (1 1 (13) ((0 1 nil)))) (dos-peek-method-eof (2 3 (13 4194290) ((0 2 nil)))) (dos-peek-bytes-eof (3 5 (13 4194290 4194212) ((0 3 nil)))) (dos-peek-visible-eof (6 10 (13 4194176 4194290 4194212 4194210 97) ((0 6 nil)))) (literal-u0400-only (6 7 (1024 97 98 45 45 45) ((0 6 nil)))) (literal-u0400-before-marker (6 7 (1024 97 98 45 45 45) ((0 1 nil) (1 3 (composition ((2)))) (3 6 nil)))) (latin-prefix (6 7 (233 97 98 45 45 45) ((0 1 nil) (1 2 (composition ((2)))) (2 3 (charset latin-iso8859-1 composition ((2)))) (3 6 nil)))) (latin-dos-prefix (11 16 (233 13 4194176 4194290 4194212 4194210 97 98 45 45 45) ((0 1 (charset latin-iso8859-1)) (1 11 nil)))) (workspace-marker-after-active-refill (16373 32741 (4194303 4194303 4194303 4194303 4194303 4194303 4194303 4194303 4194303 97 98 45 45 45) ((0 16368 (charset latin-iso8859-1)) (16368 16370 (composition ((2)))) (16370 16373 nil)))) (workspace-marker-header-straddles (16375 32745 (4194303 4194303 4194303 4194303 4194303 4194176 4194290 4194212 4194210 97 98 45 45 45) ((0 16370 (charset latin-iso8859-1)) (16370 16375 nil)))) (workspace-marker-with-seven-units (16366 16366 (97 97 97 97 97 97 97 97 97 97 98 45 45 45) ((0 16361 nil) (16361 16363 (composition ((2)))) (16363 16366 nil)))) (workspace-dos-peek-refill-valid (16373 16373 (97 97 97 97 97 97 97 97 13 97 98 45 45 45) ((0 16368 nil) (16368 16370 (composition ((2)))) (16370 16373 nil)))) (workspace-dos-peek-refill-invalid (16373 16374 (97 97 97 97 97 97 97 97 13 4194176 90 45 45 45) ((0 16373 nil)))))""##
        ]],
    );
}
