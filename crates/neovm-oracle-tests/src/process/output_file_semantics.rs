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
            (call-process-region "in" nil "cat" nil '(:file "out"))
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
           (list (call-process "cat" (concat "/:" base "/in")
                               (list :file (concat "/:" base "/out")))
                 (call-process "/bin/sh" nil (list nil (concat "/:" base "/err"))
                               nil "-c" "echo err >&2")
                 (mapcar read '("out" "err")))"#,
        expect![[r#""OK (0 0 (\"input\" \"err\\n\"))""#]],
    );
}

/// GNU `call_process` expands stderr with a `nil` base (`src/callproc.c:463`)
/// first, then stdout `(:file NAME)` with the current buffer's directory
/// (`src/callproc.c:476-478`).
#[test]
fn oracle_call_process_destination_expansion_base_matches_gnu() {
    assert_in_directory(
        r#"(let* ((seen nil)
                  (file-name-handler-alist
                   (cons (cons "\\`magic:"
                               (lambda (op &rest args)
                                 (when (eq op 'expand-file-name)
                                   (push (list (car args)
                                               (equal (cadr args) default-directory)
                                               (null (cadr args)))
                                         seen)
                                   (expand-file-name (substring (car args) 6) base))))
                         file-name-handler-alist)))
             (call-process "/bin/sh" nil '((:file "magic:out") "magic:err") nil
                           "-c" "echo a; echo b >&2")
             (list (nreverse seen) (mapcar read '("out" "err"))))"#,
        expect![[r#""OK (((\"magic:err\" nil t) (\"magic:out\" t nil)) (\"a\\n\" \"b\\n\"))""#]],
    );
}

/// GNU `call_process` validates and opens INFILE (`src/callproc.c:327-343`)
/// before parsing or expanding DESTINATION.
#[test]
fn oracle_call_process_opens_infile_before_expanding_destination() {
    assert_in_directory(
        r#"(let* ((handler-called nil)
                  (file-name-handler-alist
                   (cons (cons "\\`magic:"
                               (lambda (op &rest _args)
                                 (setq handler-called op)
                                 (expand-file-name "out" base)))
                         file-name-handler-alist)))
             (list
              (condition-case e
                  (call-process "/bin/sh" "missing-in" '(:file "magic:out") nil "-c" "true")
                (error (car e)))
              handler-called
              (condition-case e
                  (call-process "/bin/sh" "missing-in" '(:file 42) nil "-c" "true")
                (error (car e)))))"#,
        expect![[r#""OK (file-missing nil file-missing)""#]],
    );
}

/// Both `call-process` and `call-process-region` resolve DESTINATION before
/// capturing the child's working directory (`src/callproc.c:463-498`), so a
/// destination `expand-file-name` handler that changes `default-directory`
/// redirects the child's cwd.
#[test]
fn oracle_call_process_destination_handler_updates_child_directory() {
    assert_in_directory(
        r#"(let* ((dir-a (file-name-as-directory (expand-file-name "a" base)))
                  (dir-b (file-name-as-directory (expand-file-name "b" base)))
                  (expected (directory-file-name (file-truename dir-b)))
                  (file-name-handler-alist
                   (cons (cons "\\`magic:"
                               (lambda (op &rest _args)
                                 (when (eq op 'expand-file-name)
                                   (setq default-directory dir-b)
                                   (expand-file-name "err" base))))
                         file-name-handler-alist)))
             (make-directory dir-a)
             (make-directory dir-b)
             (list
              (let ((default-directory dir-a))
                (with-temp-buffer
                  (call-process "/bin/sh" nil '(t "magic:err") nil "-c" "pwd")
                  (equal (file-truename (string-trim (buffer-string))) expected)))
              (let ((default-directory dir-a))
                (with-temp-buffer
                  (call-process-region "x" nil "/bin/sh" nil '(t "magic:err") nil "-c" "pwd")
                  (equal (file-truename (string-trim (buffer-string))) expected)))))"#,
        expect![[r#""OK (t t)""#]],
    );
}

/// GNU `call_process` encodes trailing ARGUMENTS (`src/callproc.c:405-440`)
/// before expanding DESTINATION (`src/callproc.c:463-478`), so a destination
/// handler that mutates `coding-system-for-write` does not alter argv encoding
/// in either `call-process` or `call-process-region`.
#[test]
fn oracle_call_process_encodes_args_before_destination_handlers() {
    assert_in_directory(
        r#"(let ((file-name-handler-alist
                  (cons (cons "\\`magic:"
                              (lambda (op &rest _args)
                                (when (eq op 'expand-file-name)
                                  (setq coding-system-for-write 'utf-8-dos)
                                  (expand-file-name "err" base))))
                        file-name-handler-alist)))
             (list
              (let ((coding-system-for-write 'utf-8-unix))
                (with-temp-buffer
                  (call-process "/bin/sh" nil '(t "magic:err") nil
                                "-c" "printf '%s' \"$1\" | wc -c" "sh" "a\nb")
                  (string-trim (buffer-string))))
              (let ((coding-system-for-write 'utf-8-unix))
                (with-temp-buffer
                  (call-process-region "x" nil "/bin/sh" nil '(t "magic:err") nil
                                       "-c" "printf '%s' \"$1\" | wc -c" "sh" "a\nb")
                  (string-trim (buffer-string))))))"#,
        expect![[r#""OK (\"3\" \"3\")""#]],
    );
}
