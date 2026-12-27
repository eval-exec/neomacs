//! `invocation-directory` when the editor is started by a relative name.
//!
//! GNU resolves the name against the directory before `--chdir`
//! (`src/emacs.c:1555`, `:541-549`).

use super::common::assert_oracle_parity_expect;
use expect_test::expect;

#[test]
fn oracle_invocation_directory_ignores_chdir() {
    assert_oracle_parity_expect(
        r#"(let* ((dir (file-name-as-directory
                         (file-truename (make-temp-file "nvi" t))))
                  (default-directory dir)
                  (start (lambda (name &rest options)
                           (with-temp-buffer
                             (apply #'call-process "/bin/sh" nil '(t nil) nil
                                    "-c" "exec \"$0\" \"$@\"" name "-Q" "--batch"
                                    (append options
                                            '("--eval" "(prin1 (list default-directory invocation-directory))")))
                             (goto-char (point-min))
                             (mapcar (lambda (name) (file-relative-name name dir))
                                     (read (current-buffer)))))))
             (make-directory "sub")
             (make-symbolic-link (directory-file-name invocation-directory) "bin")
             (unwind-protect
                 (list (funcall start (concat "bin/" invocation-name))
                       (funcall start (concat "./bin/" invocation-name) "--chdir" "sub")
                       (funcall start (concat "sub/../bin/" invocation-name) "--chdir" "sub"))
               (delete-directory dir t)))"#,
        expect![[r#""OK ((\"./\" \"bin/\") (\"sub/\" \"bin/\") (\"sub/\" \"bin/\"))""#]],
    );
}

#[test]
fn oracle_invocation_directory_from_relative_path_is_absolute() {
    assert_oracle_parity_expect(
        r#"(let* ((dir (file-name-as-directory
                         (file-truename (make-temp-file "nvp" t))))
                  (default-directory dir))
             (make-symbolic-link (directory-file-name invocation-directory) "bin")
             (unwind-protect
                 (let ((process-environment (cons "PATH=bin" process-environment)))
                   (with-temp-buffer
                     (call-process "/bin/sh" nil '(t nil) nil
                                   "-c" "exec \"$0\" \"$@\"" invocation-name "-Q" "--batch"
                                   "--eval"
                                   "(prin1 (list (file-name-absolute-p invocation-directory)
                                                 (file-relative-name invocation-directory default-directory)))")
                     (goto-char (point-min))
                     (read (current-buffer))))
               (delete-directory dir t)))"#,
        expect![[r#""OK (t \"bin/\")""#]],
    );
}
