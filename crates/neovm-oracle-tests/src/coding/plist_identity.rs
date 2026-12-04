//! GNU 31.1 a360712c9d coding.c:11102-11104,11444-11451,11511-11577,
//! 11635-11646: one mutable plist per shared attrs, independent compiled slots.

use crate::common::assert_oracle_parity_expect;
use expect_test::expect;

#[test]
fn oracle_coding_plist_aliases_and_held_head_put() {
    let form = r##"(progn
  (define-coding-system 'pb-id-base "" :coding-type 'utf-8 :mnemonic ?p)
  (define-coding-system-alias 'pb-id-alias 'pb-id-base)
  (let* ((p (coding-system-plist 'pb-id-base))
         (eol (coding-system-eol-type 'pb-id-base))
         (before (list (eq p (coding-system-plist 'pb-id-base))
                       (eq p (coding-system-plist 'pb-id-alias))
                       (eq p (coding-system-plist (aref eol 1))))))
    (coding-system-put 'pb-id-alias :pb-key '(one))
    (let ((after (list (eq p (coding-system-plist 'pb-id-base))
                       (plist-get p :pb-key)
                       (coding-system-get 'pb-id-base :pb-key))))
      (coding-system-put 'pb-id-base :pb-key '(two))
      (list before after (plist-get p :pb-key)))))"##;
    assert_oracle_parity_expect(form, expect![[r##""OK ((t t t) (t (one) (one)) (two))""##]]);
}

#[test]
fn oracle_coding_plist_direct_mutation_head_key_and_truncation() {
    let form = r##"(progn
  (define-coding-system 'pb-mut "" :coding-type 'utf-8 :mnemonic ?p :eol-type 'unix)
  (let* ((p (coding-system-plist 'pb-mut))
         (puthead (plist-put p :pb-x 1)))
    (setcar (cdr (plist-member p :pb-x)) 2)
    (let ((v (coding-system-get 'pb-mut :pb-x)))
      (setcar p :pb-renamed-head)
      (setcdr (cdr p) nil)
      (list (eq p puthead) v
            (eq p (coding-system-plist 'pb-mut))
            (coding-system-get 'pb-mut :pb-renamed-head)
            (coding-system-get 'pb-mut :pb-x)
            (coding-system-get 'pb-mut :coding-type)
            (string-to-list (encode-coding-string (string 233) 'pb-mut))))))"##;
    assert_oracle_parity_expect(form, expect![[r##""OK (t 2 t t nil nil (195 169))""##]]);
}

#[test]
fn oracle_coding_plist_public_hooks_removed_typed_hooks_retained_until_put() {
    let form = r##"(progn
  (defvar pb-hook-trace nil)
  (fset 'pb-post-hook
        (lambda (n) (setq pb-hook-trace (cons 'post pb-hook-trace)) n))
  (fset 'pb-pre-hook
        (lambda (_a _b) (setq pb-hook-trace (cons 'pre pb-hook-trace)) nil))
  (define-coding-system 'pb-hooks "" :coding-type 'utf-8 :mnemonic ?p :eol-type 'unix
                        :post-read-conversion 'pb-post-hook
                        :pre-write-conversion 'pb-pre-hook)
  (let ((p (coding-system-plist 'pb-hooks)) (pb-hook-trace nil))
    (setcdr (cdr p) nil)
    (let ((phase1
           (list (coding-system-get 'pb-hooks :post-read-conversion)
                 (coding-system-get 'pb-hooks :pre-write-conversion)
                 (string-to-list (decode-coding-string (unibyte-string 195 169) 'pb-hooks))
                 (string-to-list (encode-coding-string (string 233) 'pb-hooks))
                 (nreverse pb-hook-trace))))
      (coding-system-put 'pb-hooks :post-read-conversion nil)
      (coding-system-put 'pb-hooks :pre-write-conversion nil)
      (setq pb-hook-trace nil)
      (let ((dec (string-to-list (decode-coding-string (unibyte-string 195 169) 'pb-hooks)))
            (enc (string-to-list (encode-coding-string (string 233) 'pb-hooks))))
        (list phase1 (list (eq p (coding-system-plist 'pb-hooks)) dec enc pb-hook-trace))))))"##;
    assert_oracle_parity_expect(
        form,
        expect![[r##""OK ((nil nil (233) (195 169) (post pre)) (t (233) (195 169) nil))""##]],
    );
}

#[test]
fn oracle_coding_plist_malformed_public_plist_put_error() {
    let form = r##"(progn
  (define-coding-system 'pb-bad "" :coding-type 'utf-8 :mnemonic ?p :eol-type 'unix)
  (let ((p (coding-system-plist 'pb-bad)))
    (setcdr p nil)
    (list (eq p (coding-system-plist 'pb-bad))
          (condition-case e
              (coding-system-put 'pb-bad :pb-x 1)
            (error (list (car e) (cadr e) (eq (caddr e) p)))))))"##;
    assert_oracle_parity_expect(
        form,
        expect![[r##""OK (t (wrong-type-argument plistp t))""##]],
    );
}

#[test]
fn oracle_coding_plist_redefinition_preserves_alias_old_spec_and_held_tail() {
    let form = r##"(progn
  (define-coding-system 'pb-redef "" :coding-type 'utf-8 :mnemonic ?p
                        :eol-type 'unix :pb-control 'old)
  (define-coding-system-alias 'pb-redef-alias 'pb-redef)
  (let* ((old (coding-system-plist 'pb-redef))
         (tail (plist-member old :pb-control)))
    (define-coding-system 'pb-redef "" :coding-type 'utf-8 :mnemonic ?q
                          :eol-type 'unix :pb-control 'new)
    (coding-system-put 'pb-redef-alias :pb-control 'alias-value)
    (list (eq old (coding-system-plist 'pb-redef-alias))
          (eq old (coding-system-plist 'pb-redef))
          (coding-system-get 'pb-redef-alias :pb-control)
          (coding-system-get 'pb-redef :pb-control)
          (eq tail (plist-member (coding-system-plist 'pb-redef-alias) :pb-control))
          (cadr tail))))"##;
    assert_oracle_parity_expect(
        form,
        expect![[r##""OK (t nil alias-value new t alias-value)""##]],
    );
}

#[test]
fn oracle_coding_plist_arbitrary_eq_property_keys() {
    let form = r##"(progn (define-coding-system 'pb-keys "" :coding-type 'utf-8 :mnemonic ?p :eol-type 'unix) (let ((fake (make-symbol ":pre-write-conversion")) (str (copy-sequence "ordinary")) (cell (list 'ordinary))) (coding-system-put 'pb-keys fake '(opaque)) (coding-system-put 'pb-keys str 17) (coding-system-put 'pb-keys cell 23) (let ((p (coding-system-plist 'pb-keys))) (list (plist-get p fake) (plist-get p str) (plist-get p cell) (plist-get p (copy-sequence str)) (coding-system-get 'pb-keys :pre-write-conversion) (string-to-list (encode-coding-string (string 233) 'pb-keys))))))"##;
    assert_oracle_parity_expect(
        form,
        expect![[r##""OK ((opaque) 17 23 nil nil (195 169))""##]],
    );
}

#[test]
fn oracle_coding_plist_ordinary_uninterned_property_does_not_intern_namesake() {
    let form = r##"(progn (define-coding-system 'pb-nointern "" :coding-type 'utf-8 :mnemonic ?p :eol-type 'unix) (let* ((name "pb-ordinary-property-never-interned-C-20261204") (key (make-symbol name)) (before (intern-soft name))) (coding-system-put 'pb-nointern key 37) (list before (intern-soft name) (plist-get (coding-system-plist 'pb-nointern) key))))"##;
    assert_oracle_parity_expect(form, expect![[r##""OK (nil nil 37)""##]]);
}

#[test]
fn oracle_coding_plist_fixed_keyword_identity_survives_unintern_and_reintern() {
    let form = r##"(progn (define-coding-system 'pb-fixed-key "" :coding-type 'utf-8 :mnemonic ?p :eol-type 'unix) (let ((old :pre-write-conversion)) (unintern ":pre-write-conversion" obarray) (let ((new (intern ":pre-write-conversion"))) (list (eq old new) (coding-system-put 'pb-fixed-key new '(ordinary)) (coding-system-get 'pb-fixed-key new) (condition-case e (coding-system-put 'pb-fixed-key old '(bad)) (error (car e))) (coding-system-put 'pb-fixed-key old nil) (coding-system-get 'pb-fixed-key old) (coding-system-get 'pb-fixed-key new)))))"##;
    assert_oracle_parity_expect(
        form,
        expect![[r##""OK (nil (ordinary) (ordinary) wrong-type-argument nil nil (ordinary))""##]],
    );
}

#[test]
fn oracle_coding_plist_definition_prefix_retains_fixed_keyword_objects() {
    let form = r##"(let ((old-ascii :ascii-compatible-p) (old-category :category)) (unintern ":ascii-compatible-p" obarray) (unintern ":category" obarray) (let ((new-ascii (intern ":ascii-compatible-p")) (new-category (intern ":category"))) (define-coding-system-internal 'pb-fixed-prefix ?p 'utf-8 nil nil nil nil nil nil nil nil nil 'unix nil) (let ((p (coding-system-plist 'pb-fixed-prefix))) (list (eq (car p) old-ascii) (eq (nth 2 p) old-category) (eq (car p) new-ascii) (eq (nth 2 p) new-category) (cadr p)))))"##;
    assert_oracle_parity_expect(form, expect![[r##""OK (t t nil nil t)""##]]);
}
