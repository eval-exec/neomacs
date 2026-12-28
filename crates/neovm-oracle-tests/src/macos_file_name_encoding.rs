//! File names are encoded on the way to macOS and decoded on the way back.
//!
//! GNU's NS build preloads `term/ns-win`, which makes `utf-8-hfs-unix` the
//! file name coding system (`lisp/term/ns-win.el`).  It writes decomposed
//! names and reads composed ones, through conversion functions written in
//! Lisp (`lisp/international/ucs-normalize.el`).

use super::common::assert_oracle_parity_expect;
use expect_test::{Expect, expect};

/// Run BODY in a new temporary directory bound to `default-directory` and
/// `base`.  `disk` lists the entries as the undecoded bytes on disk.
fn assert_in_directory(body: &str, expected: Expect) {
    assert_oracle_parity_expect(
        &format!(
            r#"(let* ((base (file-truename (make-temp-file "names" t)))
                      (default-directory (file-name-as-directory base))
                      (disk (lambda (&optional dir)
                              (let ((file-name-coding-system 'binary))
                                (directory-files (or dir ".") nil "[^.]")))))
                 (unwind-protect (progn {body})
                   (delete-directory base t)))"#
        ),
        expected,
    );
}

#[test]
fn oracle_macos_default_file_name_coding_system() {
    assert_oracle_parity_expect(
        "(list file-name-coding-system default-file-name-coding-system)",
        expect![[r#""OK (utf-8-hfs-unix utf-8-unix)""#]],
    );
}

/// Every primitive that creates a name writes the decomposed form.
#[test]
fn oracle_macos_new_names_are_decomposed_on_disk() {
    assert_in_directory(
        r#"(write-region "x" nil "w\u00e9" nil 0)
           (make-directory "m\u00e9")
           (copy-file "w\u00e9" "c\u00e9")
           (write-region "x" nil "old" nil 0)
           (rename-file "old" "r\u00e9")
           (add-name-to-file "w\u00e9" "a\u00e9")
           (make-symbolic-link "t\u00e9" "s\u00e9")
           (list (funcall disk)
                 (directory-files "." nil "[^.]")
                 (let ((file-name-coding-system 'binary))
                   (file-symlink-p "se\314\201"))
                 (file-symlink-p "s\u00e9"))"#,
        expect![[
            r#""OK ((\"ae\u{301}\" \"ce\u{301}\" \"me\u{301}\" \"re\u{301}\" \"se\u{301}\" \"we\u{301}\") (\"aé\" \"cé\" \"mé\" \"ré\" \"sé\" \"wé\") \"te\u{301}\" \"té\")""#
        ]],
    );
}

/// `make-temp-file` encodes the prefix and suffix and returns a decoded name.
#[test]
fn oracle_macos_temporary_file_names() {
    assert_in_directory(
        r#"(let* ((name (make-temp-file (expand-file-name "p\u00e9" base) nil "s\u00e9"))
                  (leaf (file-name-nondirectory name))
                  (raw (car (funcall disk))))
             (list (length leaf) (substring leaf 0 2) (substring leaf -2)
                   (length raw) (substring raw 0 4) (substring raw -4)
                   (file-exists-p name)))"#,
        expect![[r#""OK (10 \"pé\" \"sé\" 14 \"pe\u{301}\" \"se\u{301}\" t)""#]],
    );
}

/// The read-only primitives find a file through its composed name, and a
/// file that is there can be read, visited and removed.
#[test]
fn oracle_macos_primitives_find_an_accented_name() {
    assert_in_directory(
        r#"(write-region "text" nil "\u00e9" nil 0)
           (set-file-modes "\u00e9" #o640)
           (list (mapcar (lambda (f) (funcall f "\u00e9"))
                         '(file-exists-p file-readable-p file-writable-p
                           file-regular-p file-directory-p file-executable-p
                           file-symlink-p file-modes))
                 (file-attribute-size (file-attributes "\u00e9"))
                 (mapcar (lambda (e) (list (car e) (file-attribute-size (cdr e))))
                         (directory-files-and-attributes "." nil "[^.]"))
                 (with-temp-buffer
                   (insert-file-contents "\u00e9" t)
                   (list (buffer-string)
                         (length (file-name-nondirectory buffer-file-name))
                         (verify-visited-file-modtime)))
                 (progn (delete-file "\u00e9") (funcall disk)))"#,
        expect![[r#""OK ((t t t t nil nil nil 416) 4 ((\"é\" 4)) (\"text\" 1 t) nil)""#]],
    );
}

/// `src/dired.c:file_name_completion` compares the encoded prefix with the
/// raw entry, then checks the `decomposed-characters` property so that "a"
/// does not complete to a name that starts with a decomposed "å".
#[test]
fn oracle_macos_completion_of_decomposed_names() {
    assert_in_directory(
        r#"(write-region "x" nil "\u00e5ngstrom" nil 0)
           (write-region "x" nil "abc" nil 0)
           (mapcar (lambda (ignore)
                     (let ((completion-ignore-case ignore)) (mapcar (lambda (prefix)
                               (list (file-name-completion prefix base)
                                     (sort (file-name-all-completions prefix base)
                                           #'string<)))
                             '("a" "\u00e5" "\u00e5n" "\u00c5" "z"))))
                   '(nil t))"#,
        expect![[
            r#""OK (((\"abc\" (\"abc\")) (\"ångstrom\" (\"ångstrom\")) (\"ångstrom\" (\"ångstrom\")) (nil nil) (nil nil)) ((\"abc\" (\"abc\")) (\"ångstrom\" (\"ångstrom\")) (\"ångstrom\" (\"ångstrom\")) (\"ångstrom\" (\"ångstrom\")) (nil nil)))""#
        ]],
    );
}

/// A name another program stored composed is not matched by a composed
/// prefix unless case is ignored: GNU compares it with decomposed bytes.
#[test]
fn oracle_macos_completion_of_names_stored_composed() {
    assert_in_directory(
        r#"(let ((file-name-coding-system 'utf-8-unix))
             (write-region "x" nil "\u00e5ngstrom" nil 0))
           (list (funcall disk)
                 (directory-files "." nil "[^.]")
                 (mapcar (lambda (ignore)
                           (let ((completion-ignore-case ignore)) (mapcar (lambda (prefix)
                                     (file-name-all-completions prefix base))
                                   '("a" "\u00e5" "\u00e5n"))))
                         '(nil t)))"#,
        expect![[
            r#""OK ((\"ångstrom\") (\"ångstrom\") ((nil nil nil) (nil (\"ångstrom\") (\"ångstrom\"))))""#
        ]],
    );
}

/// `src/callproc.c` encodes the working directory, the input file and the
/// output files.
#[test]
fn oracle_macos_subprocess_file_names() {
    assert_in_directory(
        r#"(make-directory "d\u00e9")
           (write-region "input" nil "i\u00e9" nil 0)
           (list (let ((default-directory (expand-file-name "d\u00e9/" base)))
                   (with-temp-buffer
                     (let ((coding-system-for-read 'binary))
                       (call-process "/bin/pwd" nil t))
                     (substring (buffer-string) (1+ (length base)) -1)))
                 (with-temp-buffer
                   (call-process "/bin/cat" "i\u00e9" t)
                   (buffer-string))
                 (progn (call-process "/bin/cat" "i\u00e9" (list :file (expand-file-name "o\u00e9")))
                        (call-process "/bin/sh" nil (list nil (expand-file-name "e\u00e9")) nil
                                      "-c" "echo bad >&2")
                        (funcall disk)))"#,
        expect![[
            r#""OK (\"de\\314\\201\" \"input\" (\"de\u{301}\" \"ee\u{301}\" \"ie\u{301}\" \"oe\u{301}\"))""#
        ]],
    );
}

/// Another file name coding system is honored too, and nil writes the
/// internal bytes.
#[test]
fn oracle_macos_file_name_coding_system_is_used_when_bound() {
    assert_in_directory(
        r#"(list (let ((file-name-coding-system 'utf-7))
                   (write-region "x" nil "u\u00e9" nil 0)
                   (list (funcall disk) (directory-files "." nil "[^.]")
                         (file-exists-p "u\u00e9")
                         (progn (delete-file "u\u00e9") (funcall disk))))
                 (let ((file-name-coding-system nil)
                       (default-file-name-coding-system nil))
                   (write-region "x" nil "n\u00e9" nil 0)
                   (funcall disk)))"#,
        expect![[r#""OK (((\"u+AOk\") (\"ué\") t nil) (\"né\"))""#]],
    );
}

/// Plain UTF-8, the usual system elsewhere: a composed name is stored as it
/// is and read back as text, and an ASCII name stays unibyte.
#[test]
fn oracle_macos_file_names_in_plain_utf_8() {
    assert_in_directory(
        r#"(let ((file-name-coding-system 'utf-8-unix)
                 (describe (lambda (name)
                             (list (multibyte-string-p name) (string-to-list name)))))
             (write-region "x" nil "\u00e9" nil 0)
             (write-region "x" nil "z" nil 0)
             (make-symbolic-link "\u00e9" "l")
             (list (mapcar describe (funcall disk))
                   (mapcar describe (directory-files "." nil "[^.]"))
                   (funcall describe (file-symlink-p "l"))
                   (funcall describe (file-attribute-type (file-attributes "l")))
                   (mapcar describe (file-name-all-completions "\u00e9" base))
                   (multibyte-string-p (make-temp-name "\u00e8"))))"#,
        expect![[
            r#""OK (((nil (108)) (nil (122)) (nil (195 169))) ((nil (108)) (nil (122)) (t (233))) (t (233)) (t (233)) ((t (233))) t)""#
        ]],
    );
}
