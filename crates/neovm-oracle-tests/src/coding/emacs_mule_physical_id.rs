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

#[test]
fn emacs_mule_physical_ids_assign_sequential_slots_independent_of_wire_ids() {
    assert_oracle_parity_expect(
        r###"(progn
(defun neomacs-allocator-life-define (name &optional wire)
  (apply #'define-charset name "Allocator lifecycle fixture"
         (append '(:dimension 1 :code-space [33 126] :code-offset #x1f300)
                 (and wire (list :emacs-mule-id wire)))))

(let ((a 'neomacs-alloc20021-seq-a) (b 'neomacs-alloc20021-seq-b)
      (wire-a 'neomacs-alloc20021-wire-a) (wire-b 'neomacs-alloc20021-wire-b)
      (alias 'neomacs-alloc20021-seq-alias) (after 'neomacs-alloc20021-seq-after))
  (neomacs-allocator-life-define a)
  (let ((base (charset-id-internal a)))
    (neomacs-allocator-life-define b)
    (neomacs-allocator-life-define wire-a #x9e)
    (neomacs-allocator-life-define wire-b #x9e)
    (define-charset-alias alias wire-a)
    (neomacs-allocator-life-define after)
    (list (- (charset-id-internal b) base)
          (- (charset-id-internal wire-a) base)
          (- (charset-id-internal wire-b) base)
          (- (charset-id-internal alias) base)
          (- (charset-id-internal after) base)
          (/= (charset-id-internal wire-a) (charset-id-internal wire-b))
          (eq (aref emacs-mule-charset-table #x9e) wire-b)
          (= (charset-id-internal (aref emacs-mule-charset-table #x9e))
             (charset-id-internal wire-b)))))
)"###,
        expect![[r##""OK (1 2 3 2 4 t t t)""##]],
    );
}

#[test]
fn emacs_mule_physical_ids_preserve_captured_alias_on_redefinition() {
    assert_oracle_parity_expect(
        r###"(progn
(defun neomacs-allocator-life-define (name &optional wire)
  (apply #'define-charset name "Allocator lifecycle fixture"
         (append '(:dimension 1 :code-space [33 126] :code-offset #x1f300)
                 (and wire (list :emacs-mule-id wire)))))

(let ((a 'neomacs-alloc20021-capture-a) (b 'neomacs-alloc20021-capture-b)
      (captured 'neomacs-alloc20021-captured) (after-alias 'neomacs-alloc20021-after-alias)
      (next 'neomacs-alloc20021-after-redefinition))
  (neomacs-allocator-life-define a)
  (neomacs-allocator-life-define b)
  (let ((base (charset-id-internal a)))
    (define-charset-alias captured a)
    (define-charset-alias a b)
    (neomacs-allocator-life-define after-alias)
    (let ((before (list (- (charset-id-internal captured) base)
                        (- (charset-id-internal a) base)
                        (- (charset-id-internal b) base))))
      (neomacs-allocator-life-define captured)
      (neomacs-allocator-life-define next)
      (list before
            (list (- (charset-id-internal captured) base)
                  (- (charset-id-internal a) base)
                  (- (charset-id-internal b) base)
                  (- (charset-id-internal after-alias) base)
                  (- (charset-id-internal next) base))))))
)"###,
        expect![[r##""OK ((0 1 1) (0 1 1 2 3))""##]],
    );
}

#[test]
fn emacs_mule_physical_ids_grow_beyond_190_without_reusing_slots() {
    assert_oracle_parity_expect(
        r###"(progn
(defun neomacs-allocator-life-define (name &optional wire)
  (apply #'define-charset name "Allocator lifecycle fixture"
         (append '(:dimension 1 :code-space [33 126] :code-offset #x1f300)
                 (and wire (list :emacs-mule-id wire)))))

(let (ids)
  (dotimes (i 205)
    (let ((name (intern (format "neomacs-alloc20021-growth-%03d" i))))
      (neomacs-allocator-life-define name)
      (push (charset-id-internal name) ids)))
  (setq ids (nreverse ids))
  (let* ((base (car ids)) (deltas (mapcar (lambda (id) (- id base)) ids))
         (next 'neomacs-alloc20021-growth-next))
    (neomacs-allocator-life-define next)
    (list (length ids) (car deltas) (nth 1 deltas) (nth 189 deltas)
          (nth 190 deltas) (car (last deltas))
          (equal deltas (number-sequence 0 204))
          (- (charset-id-internal next) base))))
)"###,
        expect![[r##""OK (205 0 1 189 190 204 t 205)""##]],
    );
}

// Literal bytecode was compiled on the checked pinned GNU oracle; no runtime
// call to the Lisp CCL compiler is part of these regression forms.

#[test]
fn ccl_numeric_charset_id_write_uses_captured_physical_definition() {
    assert_oracle_parity_expect(
        r###"(progn
(defun neomacs-ccl20025-define-pair ()
  (define-charset 'neomacs-ccl20025-a "Physical CCL A"
    :dimension 1 :code-space [33 126] :code-offset #x2600)
  (define-charset 'neomacs-ccl20025-b "Physical CCL B"
    :dimension 1 :code-space [33 126] :code-offset #x2700)
  (define-charset-alias 'neomacs-ccl20025-captured-a 'neomacs-ccl20025-a)
  (let ((a (charset-id-internal 'neomacs-ccl20025-captured-a))
        (b (charset-id-internal 'neomacs-ccl20025-b)))
    (define-charset-alias 'neomacs-ccl20025-a 'neomacs-ccl20025-b)
    (list a b)))

(let* ((ids (neomacs-ccl20025-define-pair)) (a (car ids)) (b (cadr ids))
       (status (vector a 33 0 0 0 0 0 0 nil))
       (text (ccl-execute-on-string [1 3 16447 22] status "")))
  (list (list (/= a b)
              (= (charset-id-internal 'neomacs-ccl20025-captured-a) a)
              (= (charset-id-internal 'neomacs-ccl20025-a) b))
        (string-to-list text)
        (= (aref status 0) a) (= (aref status 1) 33))))"###,
        expect![[r##""OK ((t t t) (9728) t t)""##]],
    );
}

#[test]
fn ccl_zero_charset_id_writes_character_identity() {
    assert_oracle_parity_expect(
        r###"(mapcar
 (lambda (code)
   (let* ((status (vector 0 code 0 0 0 0 0 0 nil))
          (text (ccl-execute-on-string [1 3 16447 22] status "")))
     (list (string-to-list text) (= (aref status 0) 0) (= (aref status 1) code))))
 '(65 233 9731))"###,
        expect![[r##""OK (((65) t t) ((233) t t) ((9731) t t))""##]],
    );
}

#[test]
fn ccl_numeric_charset_id_translation_uses_captured_physical_definition() {
    assert_oracle_parity_expect(
        r###"(progn
(defun neomacs-ccl20025-define-pair ()
  (define-charset 'neomacs-ccl20025-a "Physical CCL A"
    :dimension 1 :code-space [33 126] :code-offset #x2600)
  (define-charset 'neomacs-ccl20025-b "Physical CCL B"
    :dimension 1 :code-space [33 126] :code-offset #x2700)
  (define-charset-alias 'neomacs-ccl20025-captured-a 'neomacs-ccl20025-a)
  (let ((a (charset-id-internal 'neomacs-ccl20025-captured-a))
        (b (charset-id-internal 'neomacs-ccl20025-b)))
    (define-charset-alias 'neomacs-ccl20025-a 'neomacs-ccl20025-b)
    (list a b)))

(let* ((ids (neomacs-ccl20025-define-pair)) (a (car ids))
       (table (make-char-table 'translation-table nil)))
  (aset table #x2600 #x2603)
  (aset table #x2700 #x2713)
  (let* ((table-id (define-translation-table 'neomacs-ccl20025-translation table))
         (status (vector a 33 table-id 0 0 0 0 0 nil))
         (text (ccl-execute-on-string [1 4 36927 16447 22] status "")))
    (list (string-to-list text) (= (aref status 2) table-id)))))"###,
        expect![[r##""OK ((9731) t)""##]],
    );
}
