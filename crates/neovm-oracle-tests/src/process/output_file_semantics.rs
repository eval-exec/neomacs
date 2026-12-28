//! `call-process` resolves the files in DESTINATION against
//! `default-directory` (`src/callproc.c:463, 476`), which is usually not the
//! directory the editor was started in.

use super::super::common::assert_oracle_parity_expect;
use expect_test::{Expect, expect};

/// Run BODY in a new directory with a subdirectory `sub`. `read` returns a
/// file's contents, or nil when it is missing.
fn assert_in_directory(body: &str, expected: Expect) {
    assert_oracle_parity_expect(
        &format!(
            r#"(let* ((base (file-truename (make-temp-file "output" t)))
                      (default-directory (file-name-as-directory base))
                      (read (lambda (name)
                              (let ((file (expand-file-name name base)))
                                (and (file-exists-p file)
                                     (with-temp-buffer
                                       (insert-file-contents file)
                                       (buffer-string)))))))
                 (make-directory "sub")
                 (unwind-protect (progn {body})
                   (delete-directory base t)))"#
        ),
        expected,
    );
}

#[test]
fn oracle_call_process_output_files_are_relative_to_default_directory() {
    assert_in_directory(
        r#"(list
            (call-process "/bin/sh" nil '(:file "out") nil "-c" "echo out")
            (call-process "/bin/sh" nil '(nil "err") nil "-c" "echo err >&2")
            (with-temp-buffer
              (list (call-process "/bin/sh" nil '(t "sub/err") nil
                                  "-c" "echo text; echo err2 >&2")
                    (buffer-string)))
            (let ((default-directory (expand-file-name "sub/" base)))
              (call-process "/bin/sh" nil '(:file "../up") nil "-c" "pwd | wc -l"))
            (mapcar read '("out" "err" "sub/err"))
            (string-trim (funcall read "up")))"#,
        expect![[r#""OK (0 0 (0 \"text\\n\") 0 (\"out\\n\" \"err\\n\" \"err2\\n\") \"1\")""#]],
    );
}

#[test]
fn oracle_call_process_region_output_files_are_relative_to_default_directory() {
    assert_in_directory(
        r#"(list
            (call-process-region "in" nil "/bin/cat" nil '(:file "out"))
            (call-process-region "in" nil "/bin/sh" nil '(nil "err") nil
                                 "-c" "cat >&2")
            (mapcar read '("out" "err")))"#,
        expect![[r#""OK (0 0 (\"in\" \"in\"))""#]],
    );
}

/// The process is not waited for, so poll for its output.
#[test]
fn oracle_call_process_without_waiting_uses_default_directory() {
    assert_in_directory(
        r#"(let ((wait (lambda (name)
                         (let ((tries 200))
                           (while (and (> (setq tries (1- tries)) 0)
                                       (member (funcall read name) '(nil "")))
                             (sleep-for 0.02))
                           (funcall read name)))))
             (list (call-process "/bin/sh" nil '(0 "err") nil "-c" "echo err >&2")
                   (funcall wait "err")
                   (call-process-region "in" nil "/bin/sh" nil '(0 "err2") nil
                                        "-c" "cat >&2")
                   (funcall wait "err2")))"#,
        expect![[r#""OK (nil \"err\\n\" nil \"in\")""#]],
    );
}

/// `remove_slash_colon` drops the "/:" that quotes a name.
#[test]
fn oracle_call_process_accepts_quoted_file_names() {
    assert_in_directory(
        r#"(write-region "input" nil "in" nil 0)
           (list (call-process "/bin/cat" (concat "/:" base "/in")
                               (list :file (concat "/:" base "/out")))
                 (call-process "/bin/sh" nil (list nil (concat "/:" base "/err"))
                               nil "-c" "echo err >&2")
                 (mapcar read '("out" "err")))"#,
        expect![[r#""OK (0 0 (\"input\" \"err\\n\"))""#]],
    );
}
