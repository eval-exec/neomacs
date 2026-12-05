//! Physical charset identity in public metadata and Mule annotation packets.
//!
//! Pinned GNU a360712c9d27, src/charset.c:1094-1185 and
//! src/coding.c:1072-1101,7209-7243. The two F3 forms deliberately provide
//! ten initialized first-charbuf entries for the producer's forced scan,
//! including a charset packet; no insufficient or oversized F3 is exercised.

use crate::common::assert_oracle_parity_expect;
use expect_test::{Expect, expect};

const HELPERS: &str = r###"(defun neomacs-mule-allocator-facts (text)
 (let ((position 0) runs)
  (while (< position (length text))
   (let ((next (next-property-change position text (length text))))
    (push (list position next (get-text-property position 'charset text)
                (get-text-property position 'composition text)) runs)
    (setq position next)))
  (list (length text) (string-bytes text) (string-to-list text) (nreverse runs))))"###;

fn assert_packet(form: &str, expected: Expect) {
    let form = format!("(progn\n{HELPERS}\n{form}\n)");
    assert_oracle_parity_expect(&form, expected);
}

#[test]
fn emacs_mule_physical_ids_match_builtin_definition_order() {
    assert_oracle_parity_expect(
        r###"(mapcar #'charset-id-internal '(ascii latin-iso8859-1 chinese-gb2312 indian-2-column))"###,
        expect![[r##""OK (0 5 42 138)""##]],
    );
}

#[test]
fn emacs_mule_physical_id_chinese_survives_composition_packet_lookahead() {
    assert_packet(
        r###"(let* ((source (concat (unibyte-string #x91 #xa4 #xa2 #x80 #xf3 #xa5 #xa4)
                               "XabcdZ" (make-string 20 ?-)))
       (text (decode-coding-string source 'emacs-mule-unix)))
  (list (list 'source (length source) (string-bytes source))
        (neomacs-mule-allocator-facts text)))"###,
        expect![[
            r##""OK ((source 33 33) (26 28 (12354 97 98 99 100 90 45 45 45 45 45 45 45 45 45 45 45 45 45 45 45 45 45 45 45 45) ((0 1 nil nil) (1 4 nil ((4 . [88 97 98 99 100 3 1 42 90]))) (4 5 chinese-gb2312 ((4 . [88 97 98 99 100 3 1 42 90]))) (5 26 nil nil))))""##
        ]],
    );
}

#[test]
fn emacs_mule_physical_id_indian_survives_composition_packet_lookahead() {
    assert_packet(
        r###"(let* ((source (concat (unibyte-string #x9d #xfb #xa1 #xa1 #x80 #xf3 #xa5 #xa4)
                               "XabcdZ" (make-string 20 ?-)))
       (text (decode-coding-string source 'emacs-mule-unix)))
  (list (list 'source (length source) (string-bytes source))
        (neomacs-mule-allocator-facts text)))"###,
        expect![[
            r##""OK ((source 34 34) (26 29 (1589248 97 98 99 100 90 45 45 45 45 45 45 45 45 45 45 45 45 45 45 45 45 45 45 45 45) ((0 1 nil nil) (1 4 nil ((4 . [88 97 98 99 100 3 1 138 90]))) (4 5 indian-2-column ((4 . [88 97 98 99 100 3 1 138 90]))) (5 26 nil nil))))""##
        ]],
    );
}
