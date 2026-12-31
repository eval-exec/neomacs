//! The environment and the command line an editor starts with are bytes, and
//! they need not be UTF-8.
//!
//! GNU makes Lisp strings of them in `set_initial_environment` and
//! `init_callproc` (`src/callproc.c`), `init_cmdargs` and `decode_env_path`
//! (`src/emacs.c`), and `init_editfns` (`src/editfns.c`), and
//! `normal-top-level` and `command-line` (`lisp/startup.el`) decode some of
//! them once the locale is known.  Each editor here starts itself, with such
//! bytes, and reports what Lisp sees.

use super::common::assert_oracle_parity_expect;
use expect_test::{Expect, expect};

/// Start the editor under test again with LOCALE, a few variables and two
/// arguments, and compare the value of FORM there.  `(show X)` writes each
/// string in X as its characters and whether it is multibyte.
fn check(locale: &str, form: &str, expected: Expect) {
    let outer = format!(
        r##"(let* ((show '(defun show (x)
                (cond ((stringp x)
                       (concat (if (multibyte-string-p x) "m:" "u:")
                               (mapconcat (lambda (c) (if (< 32 c 127) (string c) (format "<%x>" c)))
                                          x "")))
                      ((consp x) (cons (show (car x)) (show (cdr x))))
                      (t x))))
       (inner '(princ (prin1-to-string (show {form}))))
       (process-environment
        (append (list "LC_ALL={locale}"
                      "AA=a\200\377b" "BB=\303\251\346\274\242" "CC=\351"
                      "HOME=/tmp/h\377\303\251" "PATH=/usr/bin:/bin:/p\377:/p\303\251::/q"
                      "USER=us\303\251r" "LOGNAME=log\377n" "NAME=N\303\251 \377"
                      "SHELL=/bin/s\377" "EMACSLOADPATH=/l\377:/l\303\251:")
                process-environment)))
  (with-temp-buffer
    (list (call-process (expand-file-name invocation-name invocation-directory)
                        nil '(t nil) nil "-Q" "--batch"
                        "--eval" (prin1-to-string (list 'progn show inner '(kill-emacs 0)))
                        "x\377" "\303\251")
          (car (read-from-string (buffer-string))))))"##
    );
    assert_oracle_parity_expect(&outer, expected);
}

const VARIABLES: &str = r#"(let ((ours "\\`\\(AA\\|BB\\|CC\\|HOME\\|USER\\|NAME\\)="))
  (list (mapcar #'getenv '("AA" "BB" "CC"))
        (seq-filter (lambda (entry) (string-match-p ours entry)) process-environment)
        (equal initial-environment process-environment)))"#;

const NAMES: &str = r#"(list (seq-take exec-path 6) (seq-take load-path 2) shell-file-name
      (expand-file-name "~/x") (user-login-name) user-full-name)"#;

#[test]
fn variables_that_are_not_utf_8_in_a_utf_8_locale() {
    check(
        "en_US.UTF-8",
        VARIABLES,
        expect![[
            r#""OK (0 ((\"m:a<3fff80><3fffff>b\" \"m:<e9><6f22>\" \"m:<3fffe9>\") (\"u:NAME=N<c3><a9><20><ff>\" \"m:USER=us<e9>r\" \"u:HOME=/tmp/h<ff><c3><a9>\" \"u:CC=<e9>\" \"m:BB=<e9><6f22>\" \"u:AA=a<80><ff>b\") t))""#
        ]],
    );
}

#[test]
fn variables_that_are_not_utf_8_in_the_c_locale() {
    check(
        "C",
        VARIABLES,
        expect![[
            r#""OK (0 ((\"u:a<80><ff>b\" \"m:<e9><6f22>\" \"u:<e9>\") (\"u:NAME=N<c3><a9><20><ff>\" \"m:USER=us<e9>r\" \"u:HOME=/tmp/h<ff><c3><a9>\" \"u:CC=<e9>\" \"m:BB=<e9><6f22>\" \"u:AA=a<80><ff>b\") t))""#
        ]],
    );
}

#[test]
fn path_lists_and_user_names_in_a_utf_8_locale() {
    check(
        "en_US.UTF-8",
        NAMES,
        expect![[
            r#""OK (0 ((\"u:/usr/bin\" \"u:/bin\" \"m:/p<3fffff>\" \"m:/p<e9>\" \"u:.\" \"u:/q\") (\"m:/l<3fffff>\" \"m:/l<e9>\") \"u:/bin/s<ff>\" \"u:/tmp/h<ff><c3><a9>/x\" \"u:log<ff>n\" \"u:N<c3><a9><20><ff>\"))""#
        ]],
    );
}

#[test]
fn path_lists_and_user_names_in_the_c_locale() {
    check(
        "C",
        NAMES,
        expect![[
            r#""OK (0 ((\"u:/usr/bin\" \"u:/bin\" \"u:/p<ff>\" \"u:/p<c3><a9>\" \"u:.\" \"u:/q\") (\"u:/l<ff>\" \"u:/l<c3><a9>\") \"u:/bin/s<ff>\" \"u:/tmp/h<ff><c3><a9>/x\" \"u:log<ff>n\" \"u:N<c3><a9><20><ff>\"))""#
        ]],
    );
}

#[test]
fn arguments_that_are_not_utf_8() {
    let form = "(last command-line-args 2)";
    check(
        "en_US.UTF-8",
        form,
        expect![[r#""OK (0 (\"m:x<3fffff>\" \"m:<e9>\"))""#]],
    );
    check(
        "C",
        form,
        expect![[r#""OK (0 (\"u:x<ff>\" \"u:<c3><a9>\"))""#]],
    );
}

/// A child gets the bytes the editor got, not a repaired copy.
#[test]
fn a_child_process_gets_the_same_bytes() {
    check(
        "en_US.UTF-8",
        r#"(mapcar (lambda (name)
           (with-temp-buffer
             (set-buffer-multibyte nil)
             (let ((coding-system-for-read 'binary))
               (call-process "/usr/bin/printenv" nil t nil name))
             (buffer-string)))
         '("AA" "BB" "CC" "HOME" "LOGNAME"))"#,
        expect![[
            r#""OK (0 (\"u:a<80><ff>b<a>\" \"u:<c3><a9><e6><bc><a2><a>\" \"u:<e9><a>\" \"u:/tmp/h<ff><c3><a9><a>\" \"u:log<ff>n<a>\"))""#
        ]],
    );
}
