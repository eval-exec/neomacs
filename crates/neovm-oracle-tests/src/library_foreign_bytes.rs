//! Bytes that libraries, other programs and other users hand to the editor:
//! the text of an XML document, the names in the account database, the
//! attributes of a process, the name of a signal, the owner in a lock file.
//!
//! GNU has three ways to make a Lisp string of a C string, and which one it
//! uses is observable: `build_string` looks at the contents, `DECODE_SYSTEM`
//! and its spelled-out form `code_convert_string_norecord (string,
//! Vlocale_coding_system, 0)` decode, and `build_unibyte_string` keeps the
//! bytes.

use super::common::assert_oracle_parity_expect;
use expect_test::{Expect, expect};

/// `(show X)` writes each string in X as its characters and whether it is
/// multibyte.
const SHOW: &str = r##"(defun show (x)
  (cond ((stringp x)
         (concat (if (multibyte-string-p x) "m:" "u:")
                 (mapconcat (lambda (c) (if (< 32 c 127) (string c) (format "<%x>" c)))
                            x "")))
        ((consp x) (cons (show (car x)) (show (cdr x))))
        (t x)))"##;

fn check(form: &str, expected: Expect) {
    assert_oracle_parity_expect(&format!("(progn {SHOW} (show {form}))"), expected);
}

/// Evaluate FORM in the editor under test, started again with LOCALE.
fn check_in_locale(locale: &str, form: &str, expected: Expect) {
    let outer = format!(
        r#"(let ((inner '(progn {SHOW} (princ (prin1-to-string (show {form}))) (kill-emacs 0)))
      (process-environment (cons "LC_ALL={locale}" process-environment)))
  (with-temp-buffer
    (list (call-process (expand-file-name invocation-name invocation-directory)
                        nil '(t nil) nil "-Q" "--batch" "--eval" (prin1-to-string inner))
          (car (read-from-string (buffer-string))))))"#
    );
    assert_oracle_parity_expect(&outer, expected);
}

/// Parse DOCUMENT from a buffer that is multibyte when MULTIBYTE is `t`.
fn xml(document: &str, multibyte: &str) -> String {
    format!(
        r#"(with-temp-buffer
  (set-buffer-multibyte {multibyte})
  (insert {document})
  (libxml-parse-xml-region (point-min) (point-max)))"#
    )
}

/// One byte that is not UTF-8 makes the whole document unreadable.
#[test]
fn xml_with_bytes_that_are_not_utf_8_is_refused() {
    let documents = [
        r#""<a>x\377</a>""#,
        r#""<a b=\"x\351\"/>""#,
        r#""<a><!--\351--></a>""#,
        r#""<a><![CDATA[\351]]></a>""#,
        r#""<a\351/>""#,
        r#""<a/><!--\351-->""#,
        r#""<a>x\303\251</a>""#,
    ];
    let forms: Vec<String> = documents.iter().map(|text| xml(text, "nil")).collect();
    check(
        &format!(
            "(list {} {})",
            forms.join(" "),
            xml(r#""<a>\377</a>""#, "t")
        ),
        expect![[r#""OK (nil nil nil nil nil nil (a nil \"m:x<e9>\") nil)""#]],
    );
}

/// XML has no control characters but tab, newline and return, and neither
/// U+FFFE nor U+FFFF, wherever they stand and however they are written.
#[test]
fn xml_with_characters_xml_does_not_have_is_refused() {
    check(
        r##"(mapcar
  (lambda (c)
    (with-temp-buffer
      (mapcar (lambda (document)
                (erase-buffer)
                (insert (format document c))
                (libxml-parse-xml-region (point-min) (point-max)))
              '("<a>x%c</a>" "<a b=\"x%c\"/>" "<a><!--%c--></a>" "<a>&#%d;</a>"
                "<a b=\"&#%d;\"/>"))))
  '(1 8 9 11 12 31 127 128 #xd7ff #xe000 #xfdd0 #xfffd #xfffe #xffff #x1fffe #x10ffff))"##,
        expect![[
            r#""OK ((nil nil nil nil nil) (nil nil nil nil nil) ((a nil \"u:x<9>\") (a ((b . \"u:x<20>\"))) (a nil (comment nil \"u:<9>\")) (a nil \"u:<9>\") (a ((b . \"u:<9>\")))) (nil nil nil nil nil) (nil nil nil nil nil) (nil nil nil nil nil) ((a nil \"u:x<7f>\") (a ((b . \"u:x<7f>\"))) (a nil (comment nil \"u:<7f>\")) (a nil \"u:<7f>\") (a ((b . \"u:<7f>\")))) ((a nil \"m:x<80>\") (a ((b . \"m:x<80>\"))) (a nil (comment nil \"m:<80>\")) (a nil \"m:<80>\") (a ((b . \"m:<80>\")))) ((a nil \"m:x<d7ff>\") (a ((b . \"m:x<d7ff>\"))) (a nil (comment nil \"m:<d7ff>\")) (a nil \"m:<d7ff>\") (a ((b . \"m:<d7ff>\")))) ((a nil \"m:x<e000>\") (a ((b . \"m:x<e000>\"))) (a nil (comment nil \"m:<e000>\")) (a nil \"m:<e000>\") (a ((b . \"m:<e000>\")))) ((a nil \"m:x<fdd0>\") (a ((b . \"m:x<fdd0>\"))) (a nil (comment nil \"m:<fdd0>\")) (a nil \"m:<fdd0>\") (a ((b . \"m:<fdd0>\")))) ((a nil \"m:x<fffd>\") (a ((b . \"m:x<fffd>\"))) (a nil (comment nil \"m:<fffd>\")) (a nil \"m:<fffd>\") (a ((b . \"m:<fffd>\")))) (nil nil nil nil nil) (nil nil nil nil nil) ((a nil \"m:x<1fffe>\") (a ((b . \"m:x<1fffe>\"))) (a nil (comment nil \"m:<1fffe>\")) (a nil \"m:<1fffe>\") (a ((b . \"m:<1fffe>\")))) ((a nil \"m:x<10ffff>\") (a ((b . \"m:x<10ffff>\"))) (a nil (comment nil \"m:<10ffff>\")) (a nil \"m:<10ffff>\") (a ((b . \"m:<10ffff>\")))))""#
        ]],
    );
}

/// A reference must name a character or an entity, also in an attribute.
#[test]
fn xml_with_references_to_nothing_is_refused() {
    check(
        r##"(mapcar
  (lambda (reference)
    (mapcar (lambda (document)
              (with-temp-buffer
                (insert (format document reference))
                (libxml-parse-xml-region (point-min) (point-max))))
            '("<a>%s</a>" "<a b=\"%s\"/>")))
  '("&#0;" "&#xD800;" "&#x110000;" "&#99999999999;" "&#;" "&foo;" "x & y" "&"
    "&#65;&#x42;&amp;&lt;&quot;"))"##,
        expect![[
            r#""OK ((nil nil) (nil nil) (nil nil) (nil nil) (nil nil) (nil nil) (nil nil) (nil nil) ((a nil \"u:AB&<\\\"\") (a ((b . \"u:AB&<\\\"\")))))""#
        ]],
    );
}

/// GNU walks the whole account database, which can have more than
/// `/etc/passwd` and `/etc/group`: this user is always in it.
#[test]
fn system_users_and_groups_come_from_the_account_database() {
    // Other names depend on the machine.
    let form = r#"(let ((users (system-users)) (groups (system-groups)))
  (defun ascii-names (names)
    (delq nil (mapcar (lambda (name) (and (not (string-match-p "[^[:ascii:]]" name)) name))
                      names)))
  (list (and (member (user-real-login-name) users) t)
        (and (member "root" users) t)
        (and (member (group-name (group-real-gid)) groups) t)
        (delete-dups (mapcar #'multibyte-string-p (ascii-names users)))
        (delete-dups (mapcar #'multibyte-string-p (ascii-names groups)))))"#;
    check_in_locale(
        "en_US.UTF-8",
        form,
        expect![[r#""OK (0 (t t t (t) (t)))""#]],
    );
    check_in_locale("C", form, expect![[r#""OK (0 (t t t (nil) (nil)))""#]]);
}

#[test]
fn file_attributes_decode_the_names_of_the_owner() {
    let form = r#"(let ((attributes (file-attributes "/" 'string)))
  (list (nth 2 attributes) (multibyte-string-p (nth 3 attributes))))"#;
    check_in_locale("en_US.UTF-8", form, expect![[r#""OK (0 (\"m:root\" t))""#]]);
    check_in_locale("C", form, expect![[r#""OK (0 (\"u:root\" nil))""#]]);
}

/// The name and the arguments of a process are decoded, the names of its owner
/// are not.
#[test]
fn process_attributes_decode_the_command_line() {
    let form = r#"(let* ((process (let ((coding-system-for-write 'binary)
                               (process-connection-type nil))
                           (start-process "p" nil "/bin/sh" "-c" "read x" (unibyte-string ?c 255 195 169))))
        (pid (process-id process))
        (tries 0)
        args)
  (while (and (< (setq tries (1+ tries)) 100)
              (not (string-match " \\([^ ]*\\)\\'"
                                 (setq args (or (alist-get 'args (process-attributes pid))
                                                "")))))
    (sleep-for 0.05))
  (let ((attributes (process-attributes pid)))
    (prog1 (list (match-string 1 args)
                 (multibyte-string-p (alist-get 'comm attributes))
                 (mapcar (lambda (key) (multibyte-string-p (alist-get key attributes)))
                         '(user group state)))
      (delete-process process))))"#;
    check_in_locale(
        "en_US.UTF-8",
        form,
        expect![[r#""OK (0 (\"m:c<3fffff><e9>\" t (nil nil nil)))""#]],
    );
    check_in_locale(
        "C",
        form,
        expect![[r#""OK (0 (\"u:c<ff><c3><a9>\" t (nil nil nil)))""#]],
    );
}

/// The sentinel is told the name of the signal in small letters, decoded with
/// `locale-coding-system` unless that is nil; `call-process` returns the name
/// decoded in any case.
#[test]
fn the_name_of_a_signal_is_decoded() {
    let form = r#"(let ((process (start-process "p" nil "/bin/sh" "-c" "kill -9 $$"))
      message)
  (set-process-sentinel process (lambda (_ event) (setq message event)))
  (while (not message) (accept-process-output process 0.1))
  (let ((name (call-process "/bin/sh" nil nil nil "-c" "kill -9 $$")))
    (list (multibyte-string-p message) (substring message 0 6) (substring message -1)
          (multibyte-string-p name) (substring name 0 6))))"#;
    check_in_locale(
        "en_US.UTF-8",
        form,
        expect![[r#""OK (0 (t \"m:killed\" \"m:<a>\" t \"m:Killed\"))""#]],
    );
    check_in_locale(
        "C",
        form,
        expect![[r#""OK (0 (nil \"u:killed\" \"u:<a>\" t \"m:Killed\"))""#]],
    );
}

/// Another user's lock file holds that user's bytes, as a symbolic link or as
/// a regular file.  `file-locked-p` gives the user and `ask-user-about-lock`
/// is told all of it.
#[test]
fn lock_files_keep_the_bytes_of_the_other_user() {
    check(
        r##"(let* ((_ (require 'cl-lib))
       (directory (file-name-as-directory (make-temp-file "lock" t)))
       (file (concat directory "f"))
       (lock (concat directory ".#f"))
       (create-lockfiles t)
       (asked nil))
  (unwind-protect
      (mapcar
       (lambda (contents)
         (mapcar
          (lambda (kind)
            (if (eq kind 'link)
                (make-symbolic-link contents lock)
              (let ((coding-system-for-write 'binary) (create-lockfiles nil))
                (write-region contents nil lock nil 'silent)))
            (unwind-protect
                (list (condition-case err (file-locked-p file)
                        (error (list (car err) (nth 1 err) (nth 2 err))))
                      (progn (setq asked nil)
                             (cl-letf (((symbol-function 'ask-user-about-lock)
                                        (lambda (_file opponent) (setq asked opponent) nil)))
                               (lock-file file))
                             asked))
              (delete-file lock)))
          '(link file)))
       '("j\377n@other.host.17:12" "\303\251@w@other.17" "me@other.-5"
         "me@other.99999999999999999999" "me@other.17\357\200\24212"
         "me@other.17:12\n" "me@other.17x" "other.17" "me@other"))
    (delete-directory directory t)))"##,
        expect![[
            r#""OK (((\"u:j<ff>n\" \"u:j<ff>n@other.host<20>(pid<20>17)\") (\"u:j<ff>n\" \"u:j<ff>n@other.host<20>(pid<20>17)\")) ((\"m:<e9>@w\" \"m:<e9>@w@other<20>(pid<20>17)\") (\"m:<e9>@w\" \"m:<e9>@w@other<20>(pid<20>17)\")) ((\"u:me\" \"u:me@other<20>(pid<20>-5)\") (\"u:me\" \"u:me@other<20>(pid<20>-5)\")) ((\"u:me\" \"u:me@other<20>(pid<20>99999999999999999999)\") (\"u:me\" \"u:me@other<20>(pid<20>99999999999999999999)\")) ((\"u:me\" \"u:me@other<20>(pid<20>17)\") (\"u:me\" \"u:me@other<20>(pid<20>17)\")) (((file-error \"u:Testing<20>file<20>lock\" \"m:Invalid<20>argument\") nil) ((file-error \"u:Testing<20>file<20>lock\" \"m:Invalid<20>argument\") nil)) (((file-error \"u:Testing<20>file<20>lock\" \"m:Invalid<20>argument\") nil) ((file-error \"u:Testing<20>file<20>lock\" \"m:Invalid<20>argument\") nil)) (((file-error \"u:Testing<20>file<20>lock\" \"m:Invalid<20>argument\") nil) ((file-error \"u:Testing<20>file<20>lock\" \"m:Invalid<20>argument\") nil)) (((file-error \"u:Testing<20>file<20>lock\" \"m:Invalid<20>argument\") nil) ((file-error \"u:Testing<20>file<20>lock\" \"m:Invalid<20>argument\") nil)))""#
        ]],
    );
}

/// A coding system for `locale-coding-system` that calls `(hook TEXT)` for each
/// text it decodes, ASCII too.
const HOOKED_LOCALE: &str = r#"(progn
  (defun lfb-post-read (length)
    (hook (buffer-substring (point) (+ (point) length)))
    length)
  (define-coding-system 'lfb-hooked "Calls a hook." :coding-type 'utf-8 :mnemonic ?h
    :charset-list '(unicode) :bom t :post-read-conversion 'lfb-post-read))"#;

/// The names are decoded in the order of the database, and then the last one
/// is first in the list.
#[test]
fn account_names_are_decoded_in_the_order_of_the_database() {
    check(
        &format!(
            r#"(let ((seen nil) names)
  {HOOKED_LOCALE}
  (fset 'hook (lambda (text) (push text seen)))
  (let ((locale-coding-system 'lfb-hooked))
    (setq names (system-groups)))
  (list (> (length names) 1) (equal names seen)))"#
        ),
        expect![[r#""OK (t t)""#]],
    );
}

/// The name of the group is not decoded when decoding the user has failed.
#[test]
fn a_throw_while_the_owner_is_decoded_ends_file_attributes() {
    check(
        &format!(
            r#"(let ((calls 0))
  {HOOKED_LOCALE}
  (fset 'hook (lambda (_) (setq calls (1+ calls)) (throw 'lfb 'thrown)))
  (list (catch 'lfb
          (let ((locale-coding-system 'lfb-hooked))
            (file-attributes "/" 'string)))
        calls))"#
        ),
        expect![[r#""OK (thrown 1)""#]],
    );
}

/// A sentinel can look at its process although decoding the message collected
/// garbage when nothing else referred to the process.
#[test]
fn a_process_survives_the_decoding_of_its_last_message() {
    check(
        &format!(
            r#"(let ((delete-exited-processes t) (hooked 0) seen)
  {HOOKED_LOCALE}
  (fset 'hook (lambda (_) (setq hooked (1+ hooked)) (garbage-collect)))
  (let ((locale-coding-system 'lfb-hooked))
    (set-process-sentinel
     (start-process "lfb" nil "/bin/sh" "-c" "kill -9 $$")
     (lambda (process _)
       (push (list (process-name process) (process-status process)
                   (process-exit-status process) (process-live-p process))
             seen)))
    (let ((tries 0))
      (while (and (not seen) (< (setq tries (1+ tries)) 100))
        (accept-process-output nil 0.1))))
  (list (> hooked 0) seen))"#
        ),
        expect![[r#""OK (t ((\"u:lfb\" signal 9 nil)))""#]],
    );
}

/// The message is made while the process is still in the list, and what the hook
/// does to the sentinel and to `delete-exited-processes` counts.
#[test]
fn a_hook_that_decodes_the_last_message_runs_before_the_process_is_removed() {
    check(
        &format!(
            r#"(let ((delete-exited-processes t) listed seen)
  {HOOKED_LOCALE}
  (fset 'hook
        (lambda (_)
          (let ((process (get-process "lfb-order")))
            (setq listed (list (and process t) (and (memq process (process-list)) t)))
            (when process
              (setq delete-exited-processes nil)
              (set-process-sentinel
               process (lambda (process _)
                         (push (list 'second (and (get-process "lfb-order") t)) seen)))))))
  (let ((locale-coding-system 'lfb-hooked))
    (set-process-sentinel (start-process "lfb-order" nil "/bin/sh" "-c" "kill -9 $$")
                          (lambda (_ _) (push 'first seen)))
    (let ((tries 0))
      (while (and (not seen) (< (setq tries (1+ tries)) 100))
        (accept-process-output nil 0.1))))
  (list listed seen))"#
        ),
        expect![[r#""OK ((t t) ((second t)))""#]],
    );
}

/// When the hook throws, the process stays in the list, its sentinel does not
/// run, and the same change is not notified again.
#[test]
fn a_throw_while_the_last_message_is_decoded_keeps_the_process() {
    for (kill, expected) in [
        (
            "(signal-process process 'KILL)",
            expect![[r#""OK (thrown 1 0 signal)""#]],
        ),
        (
            "(delete-process process)",
            expect![[r#""OK (thrown 1 0 signal)""#]],
        ),
    ] {
        check(
            &format!(
                r#"(let ((delete-exited-processes t) (calls 0) (notified 0) (tries 0) result
      (process (start-process "lfb-throw" nil "/bin/sh" "-c" "sleep 60")))
  {HOOKED_LOCALE}
  (fset 'hook (lambda (_) (setq calls (1+ calls)) (throw 'lfb 'thrown)))
  (set-process-sentinel process (lambda (_ _) (setq notified (1+ notified))))
  (let ((locale-coding-system 'lfb-hooked))
    (setq result (catch 'lfb
                   {kill}
                   (while (< (setq tries (1+ tries)) 50)
                     (accept-process-output nil 0.1))))
    (accept-process-output nil 0.1)
    (accept-process-output nil 0.1))
  (list result calls notified
        (let ((process (get-process "lfb-throw")))
          (and process (process-status process)))))"#
            ),
            expected,
        );
    }
}
