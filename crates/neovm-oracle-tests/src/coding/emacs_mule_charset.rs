//! GNU's Mule charset annotations expose the decoder's integer work buffer.
//!
//! Pinned GNU a360712c9d27, src/coding.c:1072-1101,2302-2543,7253-7418:
//! charset-close packets consume four work-buffer entries, the loop checks its
//! remaining space before the next character, and each refill starts in ASCII.

use crate::common::assert_oracle_parity_expect;
use expect_test::expect;

#[test]
fn emacs_mule_charset_packets_spend_short_source_charbuf_budget() {
    let form = r#"(let ((text (decode-coding-string
             (unibyte-string #x81 #xe9 #x91 #xa4 #xa2 #xff)
             'emacs-mule-unix))
      (index 0) runs)
  (while (< index (length text))
    (let ((next (next-single-property-change index 'charset text (length text))))
      (push (list index next (get-text-property index 'charset text)) runs)
      (setq index next)))
  (list (length text) (nreverse runs)))"#;
    assert_oracle_parity_expect(
        form,
        expect![[r#""OK (3 ((0 1 latin-iso8859-1) (1 2 chinese-gb2312) (2 3 nil)))""#]],
    );
}

#[test]
fn emacs_mule_charset_run_stops_at_gnu_charbuf_refill() {
    let form = r#"(let ((raw (make-string 40002 0)))
  (aset raw 0 #x81)
  (aset raw 1 #xe9)
  (dotimes (index 40000) (aset raw (+ index 2) #xff))
  (let ((text (decode-coding-string raw 'emacs-mule-unix))
        (index 0) runs)
    (while (< index (length text))
      (let ((next (next-single-property-change index 'charset text (length text))))
        (push (list index next (get-text-property index 'charset text)) runs)
        (setq index next)))
    (list (length text) (nreverse runs))))"#;
    assert_oracle_parity_expect(
        form,
        expect![[r#""OK (40001 ((0 16368 latin-iso8859-1) (16368 40001 nil)))""#]],
    );
}

#[test]
fn emacs_mule_selected_eight_bit_charset_differs_from_invalid_raw() {
    let form = r#"(progn
  (defun neomacs-mule-helper-observe (raw)
    (let* ((text (decode-coding-string raw 'emacs-mule-unix)) (index 0) runs)
      (while (< index (length text))
        (let ((next (next-single-property-change index 'charset text (length text))))
          (push (list index next (get-text-property index 'charset text)) runs)
          (setq index next)))
      (list (string-to-list raw) (string-to-list text) (nreverse runs))))
  (mapcar #'neomacs-mule-helper-observe
          (list (unibyte-string #x9e #x9f #xff)
                (unibyte-string #x81 #xe9 #x9e #x9f #xff)
                (unibyte-string #x81 #x41 #xff)
                (unibyte-string #x81 #xe9 #x81 #x41 #xff))))"#;
    assert_oracle_parity_expect(
        form,
        expect![[
            r#""OK (((158 159 255) (4194206 4194207 4194303) ((0 3 eight-bit))) ((129 233 158 159 255) (233 4194206 4194207 4194303) ((0 1 latin-iso8859-1) (1 4 eight-bit))) ((129 65 255) (4194177 65 4194303) ((0 3 nil))) ((129 233 129 65 255) (233 4194177 65 4194303) ((0 2 latin-iso8859-1) (2 4 nil))))""#
        ]],
    );
}

#[test]
fn emacs_mule_helper_dispatch_tracks_registered_header_widths() {
    let form = r##"(progn
;;; -*- lexical-binding: t; -*-
(defun dispfix-mule-header-facts (raw coding)
  (let* ((text (decode-coding-string raw coding))
         (position 0)
         runs)
    (while (< position (length text))
      (let ((next (next-single-property-change position 'charset text (length text))))
        (push (list position next (get-text-property position 'charset text)) runs)
        (setq position next)))
    (list (string-to-list text) (nreverse runs))))

 (list
  (list 'unassigned-direct-default-one
        (aref emacs-mule-charset-table #x8b)
        (dispfix-mule-header-facts (unibyte-string #x8b #xff) 'emacs-mule-unix))
  (list 'default-one-after-high-dos-peek
        (dispfix-mule-header-facts (unibyte-string 13 #xff #x80 65) 'emacs-mule-dos))
  (progn
    ;; Redefine the same physical table slot: no duplicate-id search ambiguity.
    (define-charset 'latin-iso8859-14 "2D direct header probe"
      :dimension 2 :code-space [33 126 33 126]
      :code-offset #x1f300 :emacs-mule-id #x8f)
    (list 'direct-dimension-two
          (aref emacs-mule-charset-table #x8f)
          (dispfix-mule-header-facts (unibyte-string #x8f #xa1 #xa1 #xff) 'emacs-mule-unix)))
  (progn
    (define-charset 'dispfix-mule-direct-9e "Assigned former default header"
      :dimension 1 :code-space [33 126]
      :code-offset #x1f300 :emacs-mule-id #x9e)
    (list 'assigned-direct-9e
          (dispfix-mule-header-facts (unibyte-string #x9e #xa1 #xff) 'emacs-mule-unix)))
  (progn
    (define-charset 'dispfix-mule-direct-9f "Assigned former default header"
      :dimension 1 :code-space [33 126]
      :code-offset #x1f300 :emacs-mule-id #x9f)
    (list 'assigned-direct-9f
          (dispfix-mule-header-facts (unibyte-string #x9f #xa1 #xff) 'emacs-mule-unix)))
  (progn
    (define-charset 'dispfix-mule-prefix-9a "Assigned former private prefix"
      :dimension 1 :code-space [33 126]
      :code-offset #x1f300 :emacs-mule-id #x9a)
    (list 'assigned-private-prefix-9a
          (dispfix-mule-header-facts (unibyte-string #x9a #xa1 #xff) 'emacs-mule-unix)))))"##;
    assert_oracle_parity_expect(
        form,
        expect![[
            r#""OK ((unassigned-direct-default-one nil ((4194187 4194303) ((0 2 eight-bit)))) (default-one-after-high-dos-peek ((13 4194176 65) ((0 1 nil) (1 2 eight-bit) (2 3 nil)))) (direct-dimension-two latin-iso8859-14 ((127744 4194303) ((0 2 latin-iso8859-14)))) (assigned-direct-9e ((127744 4194303) ((0 2 dispfix-mule-direct-9e)))) (assigned-direct-9f ((127744 4194303) ((0 2 dispfix-mule-direct-9f)))) (assigned-private-prefix-9a ((127744 4194303) ((0 2 dispfix-mule-prefix-9a)))))""#
        ]],
    );
}

// mule-conf.el assigns ID 251 to indian-1-column, then indian-2-column.
// GNU charset.c:1181 makes the final built-in definition own the decoder slot.
#[test]
fn emacs_mule_duplicate_id_stock_indian_charset_uses_last_definition() {
    let form = r#"(let ((text (decode-coding-string
             (unibyte-string #x9d #xfb #xa1 #xa1) 'emacs-mule))
      (position 0) runs)
  (while (< position (length text))
    (let ((next (next-single-property-change position 'charset text (length text))))
      (push (list position next (get-text-property position 'charset text)) runs)
      (setq position next)))
  (list (length text) (nreverse runs)))"#;
    assert_oracle_parity_expect(form, expect![[r#""OK (1 ((0 1 indian-2-column)))""#]]);
}

// GNU charset.c:1181-1185 writes the charset and width slots on every definition.
// An existing owner's redefinition follows definition order independently of
// registry iteration order.
#[test]
fn emacs_mule_duplicate_id_last_definition_and_redefinition_win() {
    let form = r##"(progn
  (defun dispfix-mule-duplicate-id-runs ()
    (let ((text (decode-coding-string
                 (unibyte-string #x9d #xfb #xa1 #xa1) 'emacs-mule))
          (position 0) runs)
      (while (< position (length text))
        (let ((next (next-single-property-change position 'charset text (length text))))
          (push (list position next (get-text-property position 'charset text)) runs)
          (setq position next)))
      (list (length text) (nreverse runs))))
  (list
   (progn
     (define-charset 'dispfix-mule-id-251-a "First owner of Mule id 251"
       :dimension 2 :code-space [33 126 33 126]
       :code-offset #x1f300 :emacs-mule-id 251)
     (define-charset 'dispfix-mule-id-251-b "Second owner of Mule id 251"
       :dimension 2 :code-space [33 126 33 126]
       :code-offset #x1f300 :emacs-mule-id 251)
     (list 'second-definition (dispfix-mule-duplicate-id-runs)))
   (progn
     (define-charset 'dispfix-mule-id-251-a "Redefined owner of Mule id 251"
       :dimension 2 :code-space [33 126 33 126]
       :code-offset #x1f300 :emacs-mule-id 251)
     (list 'redefinition (dispfix-mule-duplicate-id-runs)))))"##;
    assert_oracle_parity_expect(
        form,
        expect![[
            r#""OK ((second-definition (1 ((0 1 dispfix-mule-id-251-b)))) (redefinition (1 ((0 1 dispfix-mule-id-251-a)))))""#
        ]],
    );
}
