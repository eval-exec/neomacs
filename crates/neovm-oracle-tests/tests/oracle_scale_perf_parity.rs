//! GNU Emacs 31.1 parity tests for the VM, JIT, plist, point-motion,
//! skip-chars, and column-scan fast paths.
//!
//! Run against the attested GNU Emacs 31.1 oracle binary with:
//! `NEOVM_ORACLE_MODE=verify NEOVM_ENABLE_ORACLE_PROPTEST=1 cargo nextest run -p neovm-oracle-tests -E 'test(scale_perf_)'`
#![allow(dead_code)]
use crate::common;

#[test]
fn scale_perf_plist_get_fast_path_oracle() {
    common::return_if_neovm_enable_oracle_proptest_not_set!();
    let form = r#"(let ((long nil))
  (let ((i 79))
    (while (>= i 0)
      (setq long (cons (intern (format "sp-k-%d" i)) (cons i long)))
      (setq i (1- i))))
  (let* ((cyc (list 'a 1 'b 2))
         (odd (list 'x 10 'y))
         (imp (cons 'k 7))
         (swp-sym (position-symbol 'sp-swp 12))
         (swp-pl (list swp-sym 99)))
    (setcdr (nthcdr 3 cyc) cyc)
    (list
     (plist-get long 'sp-k-0)
     (plist-get long 'sp-k-75)
     (plist-get long 'sp-missing)
     (plist-get cyc 'b)
     (plist-get cyc 'missing)
     (plist-get odd 'x)
     (plist-get odd 'y)
     (plist-get imp 'k)
     (let ((symbols-with-pos-enabled nil)) (plist-get swp-pl 'sp-swp))
     (let ((symbols-with-pos-enabled t)) (plist-get swp-pl 'sp-swp)))))"#;
    let expected = expect_test::expect![[r#""OK (0 75 nil 2 nil 10 nil nil nil 99)""#]];
    common::assert_oracle_parity_expect(form, expected);
}

#[test]
fn scale_perf_point_motion_hooks_skip_oracle() {
    common::return_if_neovm_enable_oracle_proptest_not_set!();
    let form = r#"(list
  ;; Plain buffer: goto-char / forward-char / backward-char with no hooks.
  (with-temp-buffer
    (insert "abcdefghij")
    (goto-char 1)
    (forward-char 4)
    (let ((p1 (point)))
      (goto-char 8)
      (backward-char 2)
      (list p1 (point))))
  ;; Intangible text property vs inhibit-point-motion-hooks.
  (with-temp-buffer
    (insert "abXYZcd")
    (put-text-property 3 6 'intangible t)
    (goto-char 1)
    (let ((log nil))
      (let ((inhibit-point-motion-hooks nil))
        (goto-char 4)
        (push (point) log))
      (let ((inhibit-point-motion-hooks t))
        (goto-char 4)
        (push (point) log))
      (nreverse log)))
  ;; point-entered / point-left text properties must still fire.
  (with-temp-buffer
    (insert "abcdef")
    (let ((events nil))
      (put-text-property 3 5 'point-entered
                         (lambda (old new) (push (list 'enter old new) events)))
      (put-text-property 3 5 'point-left
                         (lambda (old new) (push (list 'leave old new) events)))
      (let ((inhibit-point-motion-hooks nil))
        (goto-char 1)
        (goto-char 4)
        (goto-char 6))
      (nreverse events)))
  ;; Intangible via overlay and via char-property-alias-alist.
  (with-temp-buffer
    (insert "abXYZcd")
    (let ((ov (make-overlay 3 6)))
      (overlay-put ov 'intangible t)
      (let ((inhibit-point-motion-hooks nil))
        (goto-char 1)
        (goto-char 4)
        (point))))
  (with-temp-buffer
    (insert "abXYZcd")
    (put-text-property 3 6 'my-intang t)
    (let ((char-property-alias-alist '((intangible my-intang)))
          (inhibit-point-motion-hooks nil))
      (goto-char 1)
      (goto-char 4)
      (point))))"#;
    let expected = expect_test::expect![[
        r#""OK ((5 6) (6 4) ((enter 1 4) (enter 1 4) (leave 4 6) (leave 4 6)) 6 6)""#
    ]];
    common::assert_oracle_parity_expect(form, expected);
}

#[test]
fn scale_perf_skip_chars_and_columns_oracle() {
    common::return_if_neovm_enable_oracle_proptest_not_set!();
    let form = r#"(list
  (with-temp-buffer
    (insert "   \t\t\nabc\r\n\r\naaaabbba-a-xyz")
    (goto-char (point-min))
    (let* ((a (skip-chars-forward " \t"))
           (b (skip-chars-forward " \t\n"))
           (c (skip-chars-forward "abc"))
           (d (skip-chars-forward "\r\n"))
           (e (skip-chars-backward "\r\n"))
           (_ (skip-chars-forward "\r\n"))
           (f (skip-chars-forward "aa"))
           (g (skip-chars-forward "aba"))
           (h (skip-chars-forward "a\\-")))
      (list a b c d e f g h (point))))
  (with-temp-buffer
    (insert "abcde")
    (put-text-property 3 5 'invisible t)
    (narrow-to-region 1 4)
    (list (invisible-p (point-min))
          (invisible-p 3)
          (invisible-p (point-max))))
  (with-temp-buffer
    (setq-local truncate-lines t)
    (setq-local long-line-threshold 100)
    (insert (make-string 250 ?a))
    (goto-char (point-min))
    (let* ((c1 (move-to-column 40))
           (p1 (point))
           (c2 (current-column))
           (c3 (move-to-column 220))
           (p3 (point))
           (c4 (current-column)))
      (list c1 p1 c2 c3 p3 c4))))"#;
    let expected =
        expect_test::expect![[r#""OK ((5 1 3 4 -4 4 4 3 25) (nil t t) (40 41 40 220 221 220))""#]];
    common::assert_oracle_parity_expect(form, expected);
}

#[test]
fn scale_perf_bytecode_varref_and_jit_pure_inline_oracle() {
    common::return_if_neovm_enable_oracle_proptest_not_set!();
    let form = r#"(progn
  (defvar sp-plain-nonnil 42)
  (defvar sp-plain-nil nil)
  (defvar-local sp-buf-local 'default-val)
  (defvaralias 'sp-plain-alias 'sp-plain-nonnil)
  (let ((reader (byte-compile
                 (lambda ()
                   (list sp-plain-nonnil
                         sp-plain-nil
                         sp-buf-local
                         sp-plain-alias
                         (listp buffer-undo-list)
                         (condition-case err sp-definitely-void
                           (void-variable (car err)))))))
        (r-default nil)
        (r-local nil))
    (with-temp-buffer
      (setq r-default (funcall reader))
      (setq sp-buf-local 'custom-local)
      (setq r-local (funcall reader)))
    (fset 'sp-pure-callee
          (byte-compile
           (lambda (x &optional flag)
             (if flag (list 'flagged x) (if (consp x) (car x) (if (symbolp x) 'sym 'other))))))
    (fset 'sp-pure-caller
          (byte-compile
           (lambda (xs)
             (let ((out nil))
               (while xs
                 (setq out (cons (sp-pure-callee (car xs)) out))
                 (setq xs (cdr xs)))
               (nreverse out)))))
    (dotimes (_ 1200) (sp-pure-caller '((a . 1) b 3)))
    (let ((j1 (sp-pure-caller '((a . 1) b 3)))
          (j2 (sp-pure-callee '(z . 9) t)))
      (fset 'sp-pure-eq-callee
            (byte-compile (lambda (x y) (eq x y))))
      (fset 'sp-pure-eq-caller
            (byte-compile (lambda (x y) (sp-pure-eq-callee x y))))
      (fset 'sp-pure-car-callee
            (byte-compile (lambda (x) (car x))))
      (fset 'sp-pure-car-caller
            (byte-compile (lambda (x) (sp-pure-car-callee x))))
      (dotimes (_ 1200)
        (sp-pure-eq-caller 'a 'a)
        (sp-pure-car-caller '(1 . 2)))
      (let* ((swp (position-symbol 'sp-swp-arg 7))
             (eq-off (let ((symbols-with-pos-enabled nil)) (sp-pure-eq-caller swp 'sp-swp-arg)))
             (eq-on (let ((symbols-with-pos-enabled t)) (sp-pure-eq-caller swp 'sp-swp-arg)))
             (car-err (condition-case err (sp-pure-car-caller 42)
                        (wrong-type-argument (car err)))))
        (fset 'sp-pure-callee (byte-compile (lambda (x &optional _flag) (cons 'redef x))))
        (let ((j3 (sp-pure-caller '((a . 1) b))))
          (list r-default r-local j1 j2 j3 eq-off eq-on car-err))))))"#;
    let expected = expect_test::expect![[
        r#""OK ((42 nil default-val 42 nil void-variable) (42 nil custom-local 42 nil void-variable) (a sym other) (flagged (z . 9)) ((redef a . 1) (redef . b)) nil t wrong-type-argument)""#
    ]];
    common::assert_oracle_parity_expect(form, expected);
}
