//! Oracle parity tests for `get-file-buffer`.
//!
//! GNU implements `get-file-buffer` in `src/buffer.c` via `Fget_file_buffer`,
//! which expands the filename and scans live buffers for a matching `buffer-file-name`.

use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

use crate::common::{assert_err_kind, assert_ok_eq, eval_oracle_and_neovm};

#[test]
fn oracle_get_file_buffer_nil_for_nonexistent_file() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""OK nil""#]];
    let (oracle, neovm) = crate::common::eval_oracle_and_neovm_expect(
        "(get-file-buffer \"/nonexistent/path/to/nowhere.txt\")",
        expect,
    );
    assert_ok_eq("nil", &oracle, &neovm);
}

#[test]
fn oracle_get_file_buffer_requires_string_arg() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""ERR (wrong-type-argument stringp 42)""#]];
    let (oracle, neovm) =
        crate::common::eval_oracle_and_neovm_expect("(get-file-buffer 42)", expect);
    assert_err_kind(&oracle, &neovm, "wrong-type-argument");
}

#[test]
fn oracle_get_file_buffer_wrong_number_of_args() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""ERR (wrong-number-of-arguments get-file-buffer 0)""#]];
    let (oracle, neovm) = crate::common::eval_oracle_and_neovm_expect("(get-file-buffer)", expect);
    assert_err_kind(&oracle, &neovm, "wrong-number-of-arguments");

    let expect = expect_test::expect![[r#""ERR (wrong-number-of-arguments get-file-buffer 2)""#]];
    let (oracle2, neovm2) =
        crate::common::eval_oracle_and_neovm_expect("(get-file-buffer \"a\" \"b\")", expect);
    assert_err_kind(&oracle2, &neovm2, "wrong-number-of-arguments");
}

#[test]
fn oracle_get_file_buffer_gnu_exact_expansion_no_symlink_canon_and_handler() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(let* ((dir (make-temp-file "gfb-oracle-" t))
       (real (expand-file-name "real.txt" dir))
       (link (expand-file-name "link.txt" dir))
       (handler-seen nil))
  (unwind-protect
      (progn
        (write-region "x" nil real nil 'silent)
        (make-symbolic-link real link)
        (let ((b1 (generate-new-buffer " *gfb-b1*"))
              (b2 (generate-new-buffer " *gfb-b2*")))
          (unwind-protect
              (progn
                (with-current-buffer b1 (setq buffer-file-name real))
                (with-current-buffer b2 (setq buffer-file-name "relative.txt"))
                (fset 'gfb-oracle-handler
                      (lambda (op &rest args)
                        (if (eq op 'get-file-buffer)
                            (progn (setq handler-seen (cons op args)) b1)
                          (let ((inhibit-file-name-handlers
                                 (cons 'gfb-oracle-handler inhibit-file-name-handlers))
                                (inhibit-file-name-operation op))
                            (apply op args)))))
                (fset 'gfb-oracle-nonbuf-handler
                      (lambda (op &rest args)
                        (if (eq op 'get-file-buffer)
                            123
                          (let ((inhibit-file-name-handlers
                                 (cons 'gfb-oracle-nonbuf-handler inhibit-file-name-handlers))
                                (inhibit-file-name-operation op))
                            (apply op args)))))
                (list
                 (eq (get-file-buffer real) b1)
                 (get-file-buffer link)
                 (let ((default-directory dir)) (eq (get-file-buffer "real.txt") b1))
                 (let ((default-directory dir)) (get-file-buffer "relative.txt"))
                 (let ((file-name-handler-alist '(("\\`/fake:" . gfb-oracle-handler))))
                   (eq (get-file-buffer "/fake:abc") b1))
                 handler-seen
                 (let ((file-name-handler-alist '(("\\`/fake:" . gfb-oracle-nonbuf-handler))))
                   (get-file-buffer "/fake:abc"))))
            (when (buffer-live-p b1) (kill-buffer b1))
            (when (buffer-live-p b2) (kill-buffer b2)))))
    (ignore-errors (delete-directory dir t))))"#;
    let expect =
        expect_test::expect![[r#""OK (t nil t nil t (get-file-buffer \"/fake:abc\") nil)""#]];
    let (oracle, neovm) = crate::common::eval_oracle_and_neovm_expect(form, expect);
    assert_ok_eq(
        "(t nil t nil t (get-file-buffer \"/fake:abc\") nil)",
        &oracle,
        &neovm,
    );
}
