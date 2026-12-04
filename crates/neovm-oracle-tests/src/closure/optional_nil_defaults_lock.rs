//! `lock-buffer` uses the visited file for both omission and an explicit NIL.
//!
//! GNU Emacs a360712c9d: filelock.c:725-741 defaults NIL before testing
//! modification state; Flock_file at filelock.c:676-698 forwards the same
//! filename object to the handler. These are public Lisp boundary tests.
use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

fn check(form: &str, expected: expect_test::Expect) {
    crate::common::assert_oracle_parity_under_envs_expect(
        form,
        &[
            &[("NEOVM_ITU", "off"), ("NEOVM_JIT", "off")],
            &[("NEOVM_ITU", "off"), ("NEOVM_JIT", "on")],
        ],
        expected,
    );
}

// The exact three-call form was first observed on the attested GNU oracle
// during the padding investigation; the synthetic handler creates no lock.
#[test]
fn optional_lock_buffer_nil_defaults_to_visited_file() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check(
        r##"(progn
  (defvar itu-lock-seen nil)
  (with-temp-buffer
    (insert "x")
    (setq buffer-file-truename "/itu-padding-lock/file")
    (let ((file-name-handler-alist
           (list (cons "^/itu-padding-lock/"
                       (lambda (operation &rest operands)
                         (setq itu-lock-seen
                               (cons (cons operation operands) itu-lock-seen))
                         nil))))
          itu-lock-seen)
      (list
       (let ((itu-lock-seen nil)) (lock-buffer) (reverse itu-lock-seen))
       (let ((itu-lock-seen nil)) (lock-buffer nil) (reverse itu-lock-seen))
       (let ((itu-lock-seen nil))
         (lock-buffer "/itu-padding-lock/file")
         (reverse itu-lock-seen))))))"##,
        expect_test::expect![[
            r#""OK (((lock-file \"/itu-padding-lock/file\")) ((lock-file \"/itu-padding-lock/file\")) ((lock-file \"/itu-padding-lock/file\")))""#
        ]],
    );
}

#[test]
fn optional_lock_buffer_nil_adapters_preserve_filename_identity() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check(
        r##"(progn
  (require 'bytecomp)
  (defvar optional-lock-seen nil)
  (defvar optional-lock-visited nil)
  (defvar optional-lock-explicit nil)
  (with-temp-buffer
    (insert "x")
    (let* ((optional-lock-visited (copy-sequence "/optional-nil-lock/visited"))
           (optional-lock-explicit (copy-sequence "/optional-nil-lock/explicit"))
           (optional-lock-seen nil)
           (caller (byte-compile '(lambda (file) (lock-buffer file))))
           (file-name-handler-alist
            (list (cons "^/optional-nil-lock/"
                        (lambda (operation &rest operands)
                          (push (list operation
                                      (eq (car operands) optional-lock-visited)
                                      (eq (car operands) optional-lock-explicit))
                                optional-lock-seen)
                          'handler-result)))))
      (unless (byte-code-function-p caller)
        (error "Expected byte-code lock-buffer caller"))
      (setq buffer-file-truename optional-lock-visited)
      (let ((results (list (lock-buffer)
                           (lock-buffer nil)
                           (funcall 'lock-buffer nil)
                           (apply 'lock-buffer (list nil))
                           (funcall caller nil)
                           (lock-buffer optional-lock-explicit))))
        (list (byte-code-function-p caller) results
              (nreverse optional-lock-seen))))))"##,
        expect_test::expect![[
            r#""OK (t (nil nil nil nil nil nil) ((lock-file t nil) (lock-file t nil) (lock-file t nil) (lock-file t nil) (lock-file t nil) (lock-file nil t)))""#
        ]],
    );
}

#[test]
fn optional_lock_buffer_no_file_unmodified_and_invalid_controls() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check(
        r##"(progn
  (defvar optional-lock-control-seen nil)
  (with-temp-buffer
    (insert "x")
    (let ((optional-lock-control-seen nil)
          (file-name-handler-alist
           (list (cons "^/optional-nil-lock/"
                       (lambda (operation &rest operands)
                         (push (cons operation operands)
                               optional-lock-control-seen)
                         nil)))))
      (let ((no-file (list (lock-buffer) (lock-buffer nil))))
        (setq buffer-file-truename "/optional-nil-lock/visited")
        (set-buffer-modified-p nil)
        (setq optional-lock-control-seen nil)
        (list no-file
              (list (lock-buffer) (lock-buffer nil)
                    (lock-buffer "/optional-nil-lock/explicit"))
              (condition-case err (lock-buffer 'bad-file) (error err))
              optional-lock-control-seen)))))"##,
        expect_test::expect![[
            r#""OK ((nil nil) (nil nil nil) (wrong-type-argument stringp bad-file) nil)""#
        ]],
    );
}
