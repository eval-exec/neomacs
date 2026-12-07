//! Mule charset metadata follows GNU's physical source and integer work buffer.
//!
//! Pinned GNU a360712c9d27, src/coding.c:633-657,2302-2543,7253-7418:
//! `ONE_MORE_BYTE` distinguishes raw octets and literal multibyte characters;
//! charbuf occupancy includes charset packets and is checked at loop entry.
//! EOL conversion and destination byte expansion happen after annotation.
//! These rows cover ordinary character decoding, not composition or translation
//! carryover. DOS lookahead rows preserve the observed physical-cursor behavior.

use crate::common::assert_oracle_parity_expect;
use expect_test::{Expect, expect};

const SOURCE_SETUP: &str = r##"(defun neomacs-mule-matrix-runs (text)
  (let ((index 0) runs)
    (while (< index (length text))
      (let ((next (next-single-property-change index 'charset text (length text))))
        (push (list index next (get-text-property index 'charset text)) runs)
        (setq index next)))
    (list (length text) (nreverse runs))))
(defun neomacs-mule-matrix-raw (count)
  (let ((raw (make-string (1+ count) 0)))
    (aset raw 0 #x81) (aset raw 1 #xe9)
    (dotimes (index (1- count)) (aset raw (+ index 2) #xff))
    raw))
(defun neomacs-mule-matrix-expanded (raw)
  (apply #'string (mapcar #'unibyte-char-to-multibyte (string-to-list raw))))
(defun neomacs-mule-matrix-observe (source coding)
  (let ((decoded (decode-coding-string source coding)))
    (list (multibyte-string-p source) (length source) (string-bytes source)
          (string-to-list decoded) (neomacs-mule-matrix-runs decoded))))"##;

fn assert_matrix(probe: &str, expected: Expect) {
    let form = format!("(progn\n{SOURCE_SETUP}\n{probe})");
    assert_oracle_parity_expect(&form, expected);
}

#[test]
fn emacs_mule_adjacent_refill_boundaries_match_workspace_units() {
    assert_matrix(
        r##"(mapcar
 (lambda (count)
   (let ((source (neomacs-mule-matrix-raw count)))
     (list count (string-bytes source)
           (neomacs-mule-matrix-runs (decode-coding-string source 'emacs-mule-unix)))))
 '(16367 16368 16369))"##,
        expect![[
            r#""OK ((16367 16368 (16367 ((0 16367 latin-iso8859-1)))) (16368 16369 (16368 ((0 16368 latin-iso8859-1)))) (16369 16370 (16369 ((0 16368 latin-iso8859-1) (16368 16369 nil)))))""#
        ]],
    );
}

#[test]
fn emacs_mule_annotation_transition_can_cross_workspace_limit() {
    assert_matrix(
        r##"(mapcar
 (lambda (prefix)
   (let ((source (concat (make-string prefix ?a)
                         (unibyte-string #x81 #xe9 #x91 #xa4 #xa2 #xff #xff))))
     (list prefix (string-bytes source)
           (neomacs-mule-matrix-runs (decode-coding-string source 'emacs-mule-unix)))))
 '(16361 16362 16363 16366 16367))"##,
        expect![[
            r#""OK ((16361 16368 (16365 ((0 16361 nil) (16361 16362 latin-iso8859-1) (16362 16364 chinese-gb2312) (16364 16365 nil)))) (16362 16369 (16366 ((0 16362 nil) (16362 16363 latin-iso8859-1) (16363 16364 chinese-gb2312) (16364 16366 nil)))) (16363 16370 (16367 ((0 16363 nil) (16363 16364 latin-iso8859-1) (16364 16365 chinese-gb2312) (16365 16367 nil)))) (16366 16373 (16370 ((0 16366 nil) (16366 16367 latin-iso8859-1) (16367 16368 chinese-gb2312) (16368 16370 nil)))) (16367 16374 (16371 ((0 16367 nil) (16367 16368 latin-iso8859-1) (16368 16371 chinese-gb2312)))))""#
        ]],
    );
}

#[test]
fn emacs_mule_physical_source_extent_spans_byte8_and_literal_segments() {
    assert_matrix(
        r##"(let* ((raw (unibyte-string #x81 #xe9 #x91 #xa4 #xa2 #xff))
       (expanded (neomacs-mule-matrix-expanded raw))
       (mixed (concat (neomacs-mule-matrix-expanded (unibyte-string #x81 #xe9))
                      (string #x3042)
                      (neomacs-mule-matrix-expanded (unibyte-string #x91 #xa4 #xa2 #xff))))
       (interrupted (concat (neomacs-mule-matrix-expanded (unibyte-string #x81))
                            (string #x3042)
                            (neomacs-mule-matrix-expanded (unibyte-string #xe9 #xff)))))
  (mapcar (lambda (source) (neomacs-mule-matrix-observe source 'emacs-mule-unix))
          (list raw expanded mixed interrupted)))"##,
        expect![[
            r#""OK ((nil 6 6 (233 12354 4194303) (3 ((0 1 latin-iso8859-1) (1 2 chinese-gb2312) (2 3 nil)))) (t 6 12 (233 12354 4194303) (3 ((0 1 latin-iso8859-1) (1 3 chinese-gb2312)))) (t 7 15 (233 12354 12354 4194303) (4 ((0 2 latin-iso8859-1) (2 4 chinese-gb2312)))) (t 4 9 (4194177 12354 4194281 4194303) (4 ((0 4 nil)))))""#
        ]],
    );
}

#[test]
fn emacs_mule_ascii_raw_and_incomplete_input_have_distinct_charset_effects() {
    assert_matrix(
        r##"(mapcar
 (lambda (source)
   (let ((decoded (decode-coding-string source 'emacs-mule-unix)))
     (list (string-to-list decoded) (neomacs-mule-matrix-runs decoded))))
 (list (unibyte-string #x81 #xe9 ?A #xff)
       (unibyte-string #x81 #xe9 #xff)
       (unibyte-string #x81 #xe9 #xff ?A #xff)
       (unibyte-string #x81 #xe9 #x9a)
       (unibyte-string #x81 #xe9 #x9a #xdf)))"##,
        expect![[
            r#""OK (((233 65 4194303) (3 ((0 1 latin-iso8859-1) (1 3 nil)))) ((233 4194303) (2 ((0 2 latin-iso8859-1)))) ((233 4194303 65 4194303) (4 ((0 2 latin-iso8859-1) (2 4 nil)))) ((233 4194202) (2 ((0 1 latin-iso8859-1) (1 2 nil)))) ((233 4194202 4194271) (3 ((0 3 latin-iso8859-1)))))""#
        ]],
    );
}

#[test]
fn emacs_mule_dos_eol_conversion_follows_workspace_accounting() {
    assert_matrix(
        r##"(mapcar
 (lambda (pairs)
   (let ((source (make-string (+ (* pairs 2) 4) 0)))
     (dotimes (index pairs)
       (aset source (* index 2) ?\r)
       (aset source (1+ (* index 2)) ?\n))
     (aset source (* pairs 2) #x81)
     (aset source (1+ (* pairs 2)) #xe9)
     (aset source (+ 2 (* pairs 2)) #xff)
     (aset source (+ 3 (* pairs 2)) #xff)
     (list pairs (string-bytes source)
           (neomacs-mule-matrix-runs (decode-coding-string source 'emacs-mule-dos)))))
 '(8182 8183 8184))"##,
        expect![[
            r#""OK ((8182 16368 (8185 ((0 8182 nil) (8182 8185 latin-iso8859-1)))) (8183 16370 (8186 ((0 8183 nil) (8183 8185 latin-iso8859-1) (8185 8186 nil)))) (8184 16372 (8187 ((0 8184 nil) (8184 8187 latin-iso8859-1)))))""#
        ]],
    );
}

#[test]
fn emacs_mule_eol_subsidiaries_and_trailing_cr_preserve_charset_positions() {
    assert_matrix(
        r##"(let ((raw (unibyte-string #x81 #xe9 ?\r ?\n #xff ?\r)))
  (list
   (mapcar (lambda (coding)
             (list coding (neomacs-mule-matrix-runs (decode-coding-string raw coding))))
           '(emacs-mule-unix emacs-mule-dos emacs-mule-mac))
   (let ((inhibit-eol-conversion t))
     (neomacs-mule-matrix-runs (decode-coding-string raw 'emacs-mule-dos)))
   (neomacs-mule-matrix-observe (neomacs-mule-matrix-expanded raw) 'emacs-mule-dos)))"##,
        expect![[
            r#""OK (((emacs-mule-unix (5 ((0 1 latin-iso8859-1) (1 5 nil)))) (emacs-mule-dos (4 ((0 1 latin-iso8859-1) (1 4 nil)))) (emacs-mule-mac (5 ((0 1 latin-iso8859-1) (1 5 nil))))) (5 ((0 1 latin-iso8859-1) (1 5 nil))) (t 6 9 (233 10 4194303 13) (4 ((0 1 latin-iso8859-1) (1 4 nil)))))""#
        ]],
    );
}

#[test]
fn emacs_mule_string_and_buffer_destinations_keep_source_budget() {
    assert_matrix(
        r##"(let ((source (unibyte-string #x81 #xe9 #x91 #xa4 #xa2 #xff)))
  (list
   (let ((text (decode-coding-string source 'emacs-mule-unix)))
     (list 'string (string-to-list text) (neomacs-mule-matrix-runs text)))
   (mapcar
    (lambda (multibyte)
      (with-temp-buffer
        (set-buffer-multibyte multibyte)
        (insert "XY") (goto-char 2)
        (let ((count (decode-coding-string source 'emacs-mule-unix nil (current-buffer))))
          (list multibyte count (point) (string-to-list (buffer-string))
                (neomacs-mule-matrix-runs (buffer-string))))))
    '(t nil))
   (with-temp-buffer
     (insert "X" (neomacs-mule-matrix-expanded source) "Y")
     (goto-char (point-max))
     (let ((count (decode-coding-region 2 (1- (point-max)) 'emacs-mule-unix)))
       (list 'region count (point) (string-to-list (buffer-string))
             (neomacs-mule-matrix-runs (buffer-string)))))))"##,
        expect![[
            r#""OK ((string (233 12354 4194303) (3 ((0 1 latin-iso8859-1) (1 2 chinese-gb2312) (2 3 nil)))) ((t 3 2 (88 233 12354 4194303 89) (5 ((0 1 nil) (1 2 latin-iso8859-1) (2 3 chinese-gb2312) (3 5 nil)))) (nil 3 2 (88 195 169 227 129 130 255 89) (8 ((0 1 nil) (1 2 latin-iso8859-1) (2 3 chinese-gb2312) (3 8 nil))))) (region 3 6 (88 233 12354 4194303 89) (5 ((0 1 nil) (1 2 latin-iso8859-1) (2 4 chinese-gb2312) (4 5 nil)))))""#
        ]],
    );
}

#[test]
fn emacs_mule_file_input_unibyte_destination_remains_raw_text() {
    assert_matrix(
        r##"(let ((file (make-temp-file "mule-matrix-")))
  (unwind-protect
      (progn
        (with-temp-buffer
          (set-buffer-multibyte nil)
          (insert (unibyte-string #x81 #xe9 #x91 #xa4 #xa2 #xff))
          (let ((coding-system-for-write 'no-conversion))
            (write-region (point-min) (point-max) file nil 'silent)))
        (mapcar
         (lambda (multibyte)
           (with-temp-buffer
             (set-buffer-multibyte multibyte)
             (let* ((coding-system-for-read 'emacs-mule-unix)
                    (result (insert-file-contents file)))
               (list multibyte (cadr result) last-coding-system-used
                     (string-to-list (buffer-string))
                     (neomacs-mule-matrix-runs (buffer-string))))))
         '(t nil)))
    (delete-file file)))"##,
        expect![[
            r#""OK ((t 3 emacs-mule-unix (233 12354 4194303) (3 ((0 1 latin-iso8859-1) (1 2 chinese-gb2312) (2 3 nil)))) (nil 6 raw-text-unix (129 233 145 164 162 255) (6 ((0 6 nil)))))""#
        ]],
    );
}

#[test]
fn emacs_mule_dos_lookahead_at_refill_keeps_gnu_physical_cursor_behavior() {
    // These tails leave GNU's refill cursor on a character boundary. The
    // expanded-byte8 rewind is a GNU-UB diagnostic, outside this oracle.
    assert_matrix(
        r##"(mapcar
 (lambda (tail)
   (let* ((source (concat (make-string 16367 ?a) (string ?\r) tail))
          (decoded (decode-coding-string source 'emacs-mule-dos)))
     (list (string-bytes source) (length decoded)
           (string-to-list (substring decoded 16367))
           (neomacs-mule-matrix-runs decoded))))
 (list (unibyte-string #xff)
       (string #x3042)))"##,
        expect![[
            r#""OK ((16369 16369 (13 4194303) (16369 ((0 16369 nil)))) (16371 16368 (13) (16368 ((0 16368 nil)))))""#
        ]],
    );
}

#[test]
fn emacs_mule_dos_buffered_high_byte_reparses_from_following_source() {
    assert_matrix(
        r##"(mapcar
 (lambda (source)
   (let ((decoded (decode-coding-string source 'emacs-mule-dos)))
     (list (multibyte-string-p source) (string-bytes source)
           (string-to-list decoded) (neomacs-mule-matrix-runs decoded))))
 (list (unibyte-string ?\r #x81 #xe9 ?Z)
       (neomacs-mule-matrix-expanded (unibyte-string ?\r #x81 #xe9 ?Z))
       (unibyte-string ?\r #xff)
       (unibyte-string ?\r #xff ?Z)))"##,
        expect![[
            r#""OK ((nil 4 (13 4194281 90) (3 ((0 3 nil)))) (t 6 (13 4194281 90) (3 ((0 3 nil)))) (nil 2 (13) (1 ((0 1 nil)))) (nil 3 (13 90) (2 ((0 2 nil)))))""#
        ]],
    );
}

#[test]
fn emacs_mule_dos_literal_lookahead_is_not_a_buffered_raw_byte() {
    assert_matrix(
        r##"(mapcar
 (lambda (source)
   (let ((decoded (decode-coding-string source 'emacs-mule-dos)))
     (list (string-bytes source) (string-to-list decoded)
           (neomacs-mule-matrix-runs decoded))))
 (list (string ?\r #x3042 ?Z)
       (concat (neomacs-mule-matrix-expanded (unibyte-string #x81 #xe9))
               (string ?\r #x3042)
               (neomacs-mule-matrix-expanded (unibyte-string #xff)))
       (concat (neomacs-mule-matrix-expanded (unibyte-string #x81 #xe9))
               (string ?\r)
               (neomacs-mule-matrix-expanded (unibyte-string #xff))
               (string ?Z))))"##,
        expect![[
            r#""OK ((5 (13 90) (2 ((0 2 nil)))) (10 (233 13 4194303) (3 ((0 1 latin-iso8859-1) (1 3 nil)))) (8 (233 13 90) (3 ((0 1 latin-iso8859-1) (1 3 nil)))))""#
        ]],
    );
}
