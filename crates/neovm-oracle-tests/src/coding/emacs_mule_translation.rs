//! GNU Mule translation over annotated integer workspaces.
//!
//! Pinned GNU a360712c9d27, src/coding.c:6862-7078,7253-7307,7398-7429:
//! sequence matching sees annotation words and retains incomplete integer
//! prefixes between workspace refills, then finalizes them per conversion.
//! Annotations retain original-workspace coordinates after text translation.
//! Exact embedded forms were run through the checked GNU 31.1 normalizer;
//! provenance is in tmp/mule-translation-prep/formal-20145/ (no refresh).

use crate::common::assert_oracle_parity_expect;
use expect_test::{Expect, expect};

const HELPERS: &str = r###"(defun dispfix--props (s)
  (let ((i 0) (len (length s)) (res nil))
    (while (< i len)
      (let* ((next (or (next-property-change i s) len))
             (plist (text-properties-at i s)))
        (when plist
          (push (list i next plist) res))
        (setq i next)))
    (nreverse res)))

(defun dispfix--make-tbl (entries)
  (let ((tbl (make-char-table 'translation-table)))
    (dolist (e entries)
      (aset tbl (car e) (cdr e)))
    tbl))"###;

fn assert_translation(form: &str, expected: Expect) {
    let form = format!("(progn\n{HELPERS}\n{form}\n)");
    assert_oracle_parity_expect(&form, expected);
}

#[test]
fn emacs_mule_translation_charset_annotation_blocks_sequence() {
    assert_translation(
        r###"(let* ((t1 (dispfix--make-tbl '((233 . (([233 97] . ?Z))))))
       (s1 (let ((standard-translation-table-for-decode t1)
                 (enable-character-translation t))
             (decode-coding-string (unibyte-string #x81 #xe9 ?a) 'emacs-mule)))
       (p1 (list (string-to-list s1) (dispfix--props s1))))
  (cons 'p1 p1))"###,
        expect![[r###""OK (p1 (233 97) ((0 1 (charset latin-iso8859-1))))""###]],
    );
}

#[test]
fn emacs_mule_translation_charset_barrier_at_workspace_edge() {
    assert_translation(
        r###"(let* ((t2 (dispfix--make-tbl `((233 . (([233 ,(unibyte-char-to-multibyte #xff)] . ?Q))))))
       (src2 (concat (make-string 16367 ?x) (unibyte-string #x81 #xe9 #xff)))
       (s2 (let ((standard-translation-table-for-decode t2)
                 (enable-character-translation t))
             (decode-coding-string src2 'emacs-mule)))
       (p2 (list (length s2) (string-to-list (substring s2 (- (length s2) 3)))
                 (dispfix--props (substring s2 16365)))))
  (cons 'p2 p2))"###,
        expect![[r###""OK (p2 16369 (120 233 4194303) ((2 3 (charset latin-iso8859-1))))""###]],
    );
}

#[test]
fn emacs_mule_translation_incomplete_prefix_retains_workspace_occupancy() {
    assert_translation(
        r###"(let* ((t3 (dispfix--make-tbl '((?a . (([?a ?b] . ?W))))))
       (p3 (mapcar
            (lambda (n)
              (let* ((src (concat (make-string n ?x) "ab" (unibyte-string #x81 #xe9)
                                  (make-string 16362 ?y) (unibyte-string #x81 #xe9)))
                     (res (let ((standard-translation-table-for-decode t3)
                                (enable-character-translation t))
                            (decode-coding-string src 'emacs-mule)))
                     (tail-start (- n 1)))
                (list n (length res)
                      (string-to-list (substring res tail-start (+ tail-start 6)))
                      (dispfix--props (substring res tail-start)))))
            '(16366 16367 16368))))
  (cons 'p3 p3))"###,
        expect![[
            r###""OK (p3 (16366 32731 (120 87 233 121 121 121) ((2 3 (charset latin-iso8859-1)) (16365 16366 (charset latin-iso8859-1)))) (16367 32732 (120 87 233 121 121 121) ((3 4 (charset latin-iso8859-1)) (16365 16366 (charset latin-iso8859-1)))) (16368 32733 (120 87 233 121 121 121) ((3 4 (charset latin-iso8859-1)) (16365 16366 (charset latin-iso8859-1)))))""###
        ]],
    );
}

#[test]
fn emacs_mule_translation_eof_keeps_incomplete_candidate_order() {
    assert_translation(
        r###"(let* ((t4 (dispfix--make-tbl '((?a . (([?a ?b ?c] . ?X) ([?a ?b] . ?Y))))))
       (p4 (let ((standard-translation-table-for-decode t4)
                 (enable-character-translation t))
             (list
              (string-to-list (decode-coding-string (concat (unibyte-string #xff) "ab") 'emacs-mule))
              (string-to-list (decode-coding-string (concat (unibyte-string #xff) "abc") 'emacs-mule))))))
  (cons 'p4 p4))"###,
        expect![[r###""OK (p4 (4194303 97 98) (4194303 88))""###]],
    );
}

#[test]
fn emacs_mule_translation_chained_tables_match_original_head() {
    assert_translation(
        r###"(let* ((t5a (dispfix--make-tbl '((?a . ?b))))
       (t5b (dispfix--make-tbl '((?b . (([?a ?c] . ?Z) ([?b ?c] . ?W))))))
       (p5 (let ((standard-translation-table-for-decode (list t5a t5b))
                 (enable-character-translation t))
             (list
              (string-to-list (decode-coding-string (concat (unibyte-string #xff) "ac") 'emacs-mule))
              (string-to-list (decode-coding-string (concat (unibyte-string #xff) "ax") 'emacs-mule))
              (string-to-list (decode-coding-string (concat (unibyte-string #xff) "bc") 'emacs-mule))))))
  (cons 'p5 p5))"###,
        expect![[r###""OK (p5 (4194303 90) (4194303 98 120) (4194303 87))""###]],
    );
}

#[test]
fn emacs_mule_translation_annotations_keep_original_coordinates_and_errors() {
    assert_translation(
        r###"(let* ((t6-exp (dispfix--make-tbl '((?a . [?P ?Q]))))
       (t6-con (dispfix--make-tbl '((?a . (([?a ?b] . ?Z))))))
       (src6-lat (concat "ab" (unibyte-string #x81 #xe9) "cd"))
       (src6-cmp (concat "ab" (unibyte-string #x80 #xf2 #xa4 #xa2) "ef" "----"))
       (p6 (let ((enable-character-translation t))
             (list
              (let* ((standard-translation-table-for-decode t6-exp)
                     (s (decode-coding-string src6-lat 'emacs-mule)))
                (list 'exp-lat (string-to-list s) (dispfix--props s)))
              (let* ((standard-translation-table-for-decode t6-con)
                     (s (decode-coding-string src6-lat 'emacs-mule)))
                (list 'con-lat (string-to-list s) (dispfix--props s)))
              (let* ((standard-translation-table-for-decode t6-exp)
                     (s (decode-coding-string src6-cmp 'emacs-mule)))
                (list 'exp-cmp (string-to-list s) (dispfix--props s)))
              (let* ((standard-translation-table-for-decode t6-con)
                     (s (decode-coding-string src6-cmp 'emacs-mule)))
                (list 'con-cmp (string-to-list s) (dispfix--props s)))
              ;; Contraction at end of Latin run where raw pos exceeds translated length
              (let ((standard-translation-table-for-decode t6-con))
                (condition-case err
                    (let ((s (decode-coding-string (concat "ab" (unibyte-string #x81 #xe9)) 'emacs-mule)))
                      (list 'con-end-ok (string-to-list s) (dispfix--props s)))
                  (error (list 'con-end-err err))))))))
  (cons 'p6 p6))"###,
        expect![[
            r###""OK (p6 (exp-lat (80 81 98 233 99 100) ((2 3 (charset latin-iso8859-1)))) (con-lat (90 233 99 100) ((2 3 (charset latin-iso8859-1)))) (exp-cmp (80 81 98 101 102 45 45 45 45) ((2 4 (composition ((2)))))) (con-cmp (90 101 102 45 45 45 45) ((2 4 (composition ((2)))))) (con-end-err (args-out-of-range 3 4)))""###
        ]],
    );
}

#[test]
fn utf8_decode_translation_chained_tables_match_original_head() {
    assert_translation(
        r###"(let* ((first (dispfix--make-tbl '((?a . ?b))))
       (second (dispfix--make-tbl '((?b . (([?a ?c] . ?Z) ([?b ?c] . ?W))))))
       (standard-translation-table-for-decode (list first second))
       (enable-character-translation t))
  (mapcar (lambda (suffix)
            (string-to-list
             (decode-coding-string (concat (unibyte-string #xc3 #xa9) suffix) 'utf-8-unix)))
          '("ac" "ax" "bc")))"###,
        expect![[r###""OK ((233 90) (233 98 120) (233 87))""###]],
    );
}
