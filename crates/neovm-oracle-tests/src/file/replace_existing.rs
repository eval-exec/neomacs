//! Oracle parity tests for GNU file commands whose target already exists or
//! whose names have a file name handler.
//!
//! `copy-file`, `rename-file`, `add-name-to-file` and `make-symbolic-link`
//! (`src/fileio.c`) share `expand_cp_target` and `barf_or_query_if_file_exists`.
//! Their interactive specs pass an integer for OK-IF-ALREADY-EXISTS, which must
//! ask before anything is replaced.

use crate::common::assert_oracle_parity_expect;

/// Evaluate BODY's `(probe LABEL FORM)` calls, each in a fresh directory with
/// two files, a directory, an empty directory and two symbolic links.
fn in_fixture(body: &str) -> String {
    format!(
        r#"
(require 'cl-lib)
(let* ((root (file-truename (make-temp-file "neomacs-oracle-replace-" t)))
       (dir nil) (questions nil) (answer nil) (results nil) (serial 0))
  (unwind-protect
      (cl-labels
          ((name (file) (concat dir file))
           (contents (file)
             (condition-case err
                 (with-temp-buffer (insert-file-contents (name file)) (buffer-string))
               (error (car err))))
           (probe (label function)
             (setq dir (format "%s/%d/" root (setq serial (1+ serial))) questions nil)
             (make-directory dir)
             (write-region "AAA" nil (name "a") nil 'silent)
             (write-region "BBB" nil (name "b") nil 'silent)
             (make-directory (name "dir"))
             (write-region "X" nil (name "dir/x") nil 'silent)
             (make-directory (name "empty"))
             (make-symbolic-link "nowhere" (name "dangling"))
             (make-symbolic-link "dir" (name "link"))
             (let* ((value (condition-case err (funcall function) (error err)))
                    (record (list label value (reverse questions) (contents "a") (contents "b")
                                  (directory-files dir nil "\\`[^.]"))))
               (push (read (string-replace dir "DIR/" (prin1-to-string record))) results))))
        (cl-letf (((symbol-function 'yes-or-no-p)
                   (lambda (question) (garbage-collect) (push question questions) answer)))
          {body})
        (nreverse results))
    (delete-directory root t)))"#
    )
}

#[test]
fn oracle_an_integer_asks_before_replacing_a_file() {
    let form = in_fixture(
        r#"
(dolist (command '(copy-file rename-file add-name-to-file make-symbolic-link))
  (dolist (reply '(nil t))
    (setq answer reply)
    (probe (list command reply 'exists)
           (lambda () (funcall command (name "a") (name "b") 1))))
  (probe (list command 'new) (lambda () (funcall command (name "a") (name "new") 1)))
  (probe (list command 'refused) (lambda () (funcall command (name "a") (name "b"))))
  (probe (list command 'agreed) (lambda () (funcall command (name "a") (name "b") 'yes))))"#,
    );
    let expect = expect_test::expect![[
        r#""OK (((copy-file nil exists) (file-already-exists \"File already exists\" \"DIR/b\") (\"File DIR/b already exists; copy to it anyway? \") \"AAA\" \"BBB\" (\"a\" \"b\" \"dangling\" \"dir\" \"empty\" \"link\")) ((copy-file t exists) nil (\"File DIR/b already exists; copy to it anyway? \") \"AAA\" \"AAA\" (\"a\" \"b\" \"dangling\" \"dir\" \"empty\" \"link\")) ((copy-file new) nil nil \"AAA\" \"BBB\" (\"a\" \"b\" \"dangling\" \"dir\" \"empty\" \"link\" \"new\")) ((copy-file refused) (file-already-exists \"File already exists\" \"DIR/b\") nil \"AAA\" \"BBB\" (\"a\" \"b\" \"dangling\" \"dir\" \"empty\" \"link\")) ((copy-file agreed) nil nil \"AAA\" \"AAA\" (\"a\" \"b\" \"dangling\" \"dir\" \"empty\" \"link\")) ((rename-file nil exists) (file-already-exists \"File already exists\" \"DIR/b\") (\"File DIR/b already exists; rename to it anyway? \") \"AAA\" \"BBB\" (\"a\" \"b\" \"dangling\" \"dir\" \"empty\" \"link\")) ((rename-file t exists) nil (\"File DIR/b already exists; rename to it anyway? \") file-missing \"AAA\" (\"b\" \"dangling\" \"dir\" \"empty\" \"link\")) ((rename-file new) nil nil file-missing \"BBB\" (\"b\" \"dangling\" \"dir\" \"empty\" \"link\" \"new\")) ((rename-file refused) (file-already-exists \"File already exists\" \"DIR/b\") nil \"AAA\" \"BBB\" (\"a\" \"b\" \"dangling\" \"dir\" \"empty\" \"link\")) ((rename-file agreed) nil nil file-missing \"AAA\" (\"b\" \"dangling\" \"dir\" \"empty\" \"link\")) ((add-name-to-file nil exists) (file-already-exists \"File already exists\" \"DIR/b\") (\"File DIR/b already exists; make it a new name anyway? \") \"AAA\" \"BBB\" (\"a\" \"b\" \"dangling\" \"dir\" \"empty\" \"link\")) ((add-name-to-file t exists) nil (\"File DIR/b already exists; make it a new name anyway? \") \"AAA\" \"AAA\" (\"a\" \"b\" \"dangling\" \"dir\" \"empty\" \"link\")) ((add-name-to-file new) nil nil \"AAA\" \"BBB\" (\"a\" \"b\" \"dangling\" \"dir\" \"empty\" \"link\" \"new\")) ((add-name-to-file refused) (file-already-exists \"File already exists\" \"DIR/b\") nil \"AAA\" \"BBB\" (\"a\" \"b\" \"dangling\" \"dir\" \"empty\" \"link\")) ((add-name-to-file agreed) nil nil \"AAA\" \"AAA\" (\"a\" \"b\" \"dangling\" \"dir\" \"empty\" \"link\")) ((make-symbolic-link nil exists) (file-already-exists \"File already exists\" \"DIR/b\") (\"File DIR/b already exists; make it a link anyway? \") \"AAA\" \"BBB\" (\"a\" \"b\" \"dangling\" \"dir\" \"empty\" \"link\")) ((make-symbolic-link t exists) nil (\"File DIR/b already exists; make it a link anyway? \") \"AAA\" \"AAA\" (\"a\" \"b\" \"dangling\" \"dir\" \"empty\" \"link\")) ((make-symbolic-link new) nil nil \"AAA\" \"BBB\" (\"a\" \"b\" \"dangling\" \"dir\" \"empty\" \"link\" \"new\")) ((make-symbolic-link refused) (file-already-exists \"File already exists\" \"DIR/b\") nil \"AAA\" \"BBB\" (\"a\" \"b\" \"dangling\" \"dir\" \"empty\" \"link\")) ((make-symbolic-link agreed) nil nil \"AAA\" \"AAA\" (\"a\" \"b\" \"dangling\" \"dir\" \"empty\" \"link\")))""#
    ]];
    assert_oracle_parity_expect(&form, expect);
}

#[test]
fn oracle_copy_and_rename_name_the_file_at_fault() {
    let form = in_fixture(
        r#"
(dolist (ok '(nil t))
  (dolist (names '(("dir" "b") ("link" "new") ("a" "dir") ("a" "nodir/x") ("a" "a/x")
                   ("a" "dangling") ("missing" "b") ("a" "dir/")))
    (probe (list 'copy-file names ok)
           (lambda () (copy-file (name (car names)) (name (cadr names)) ok))))
  (dolist (names '(("missing" "b") ("a" "dir") ("dir" "empty") ("a" "dangling")
                   ("a" "nodir/x") ("dir" "empty/")))
    (probe (list 'rename-file names ok)
           (lambda () (rename-file (name (car names)) (name (cadr names)) ok))))
  (dolist (names '(("missing" "b") ("a" "dir") ("a" "nodir/x") ("a" "dir/")))
    (probe (list 'add-name-to-file names ok)
           (lambda () (add-name-to-file (name (car names)) (name (cadr names)) ok)))))"#,
    );
    let expect = expect_test::expect![[
        r#""OK (((copy-file (\"dir\" \"b\") nil) (file-error \"Non-regular file\" \"Is a directory\" \"DIR/dir\") nil \"AAA\" \"BBB\" (\"a\" \"b\" \"dangling\" \"dir\" \"empty\" \"link\")) ((copy-file (\"link\" \"new\") nil) (file-error \"Non-regular file\" \"Is a directory\" \"DIR/link\") nil \"AAA\" \"BBB\" (\"a\" \"b\" \"dangling\" \"dir\" \"empty\" \"link\")) ((copy-file (\"a\" \"dir\") nil) (file-already-exists \"File already exists\" \"DIR/dir\") nil \"AAA\" \"BBB\" (\"a\" \"b\" \"dangling\" \"dir\" \"empty\" \"link\")) ((copy-file (\"a\" \"nodir/x\") nil) (file-missing \"Opening output file\" \"No such file or directory\" \"DIR/nodir/x\") nil \"AAA\" \"BBB\" (\"a\" \"b\" \"dangling\" \"dir\" \"empty\" \"link\")) ((copy-file (\"a\" \"a/x\") nil) (file-error \"Opening output file\" \"Not a directory\" \"DIR/a/x\") nil \"AAA\" \"BBB\" (\"a\" \"b\" \"dangling\" \"dir\" \"empty\" \"link\")) ((copy-file (\"a\" \"dangling\") nil) (file-already-exists \"File already exists\" \"DIR/dangling\") nil \"AAA\" \"BBB\" (\"a\" \"b\" \"dangling\" \"dir\" \"empty\" \"link\")) ((copy-file (\"missing\" \"b\") nil) (file-missing \"Opening input file\" \"No such file or directory\" \"DIR/missing\") nil \"AAA\" \"BBB\" (\"a\" \"b\" \"dangling\" \"dir\" \"empty\" \"link\")) ((copy-file (\"a\" \"dir/\") nil) nil nil \"AAA\" \"BBB\" (\"a\" \"b\" \"dangling\" \"dir\" \"empty\" \"link\")) ((rename-file (\"missing\" \"b\") nil) (file-missing \"Renaming\" \"No such file or directory\" \"DIR/missing\" \"DIR/b\") nil \"AAA\" \"BBB\" (\"a\" \"b\" \"dangling\" \"dir\" \"empty\" \"link\")) ((rename-file (\"a\" \"dir\") nil) (file-already-exists \"File already exists\" \"DIR/dir\") nil \"AAA\" \"BBB\" (\"a\" \"b\" \"dangling\" \"dir\" \"empty\" \"link\")) ((rename-file (\"dir\" \"empty\") nil) (file-already-exists \"File already exists\" \"DIR/empty\") nil \"AAA\" \"BBB\" (\"a\" \"b\" \"dangling\" \"dir\" \"empty\" \"link\")) ((rename-file (\"a\" \"dangling\") nil) (file-already-exists \"File already exists\" \"DIR/dangling\") nil \"AAA\" \"BBB\" (\"a\" \"b\" \"dangling\" \"dir\" \"empty\" \"link\")) ((rename-file (\"a\" \"nodir/x\") nil) (file-missing \"Renaming\" \"No such file or directory\" \"DIR/a\" \"DIR/nodir/x\") nil \"AAA\" \"BBB\" (\"a\" \"b\" \"dangling\" \"dir\" \"empty\" \"link\")) ((rename-file (\"dir\" \"empty/\") nil) nil nil \"AAA\" \"BBB\" (\"a\" \"b\" \"dangling\" \"empty\" \"link\")) ((add-name-to-file (\"missing\" \"b\") nil) (file-missing \"Adding new name\" \"No such file or directory\" \"DIR/missing\" \"DIR/b\") nil \"AAA\" \"BBB\" (\"a\" \"b\" \"dangling\" \"dir\" \"empty\" \"link\")) ((add-name-to-file (\"a\" \"dir\") nil) (file-already-exists \"File already exists\" \"DIR/dir\") nil \"AAA\" \"BBB\" (\"a\" \"b\" \"dangling\" \"dir\" \"empty\" \"link\")) ((add-name-to-file (\"a\" \"nodir/x\") nil) (file-missing \"Adding new name\" \"No such file or directory\" \"DIR/a\" \"DIR/nodir/x\") nil \"AAA\" \"BBB\" (\"a\" \"b\" \"dangling\" \"dir\" \"empty\" \"link\")) ((add-name-to-file (\"a\" \"dir/\") nil) nil nil \"AAA\" \"BBB\" (\"a\" \"b\" \"dangling\" \"dir\" \"empty\" \"link\")) ((copy-file (\"dir\" \"b\") t) (file-error \"Non-regular file\" \"Is a directory\" \"DIR/dir\") nil \"AAA\" \"BBB\" (\"a\" \"b\" \"dangling\" \"dir\" \"empty\" \"link\")) ((copy-file (\"link\" \"new\") t) (file-error \"Non-regular file\" \"Is a directory\" \"DIR/link\") nil \"AAA\" \"BBB\" (\"a\" \"b\" \"dangling\" \"dir\" \"empty\" \"link\")) ((copy-file (\"a\" \"dir\") t) (file-error \"Opening output file\" \"Is a directory\" \"DIR/dir\") nil \"AAA\" \"BBB\" (\"a\" \"b\" \"dangling\" \"dir\" \"empty\" \"link\")) ((copy-file (\"a\" \"nodir/x\") t) (file-missing \"Opening output file\" \"No such file or directory\" \"DIR/nodir/x\") nil \"AAA\" \"BBB\" (\"a\" \"b\" \"dangling\" \"dir\" \"empty\" \"link\")) ((copy-file (\"a\" \"a/x\") t) (file-error \"Opening output file\" \"Not a directory\" \"DIR/a/x\") nil \"AAA\" \"BBB\" (\"a\" \"b\" \"dangling\" \"dir\" \"empty\" \"link\")) ((copy-file (\"a\" \"dangling\") t) (file-missing \"Opening output file\" \"No such file or directory\" \"DIR/dangling\") nil \"AAA\" \"BBB\" (\"a\" \"b\" \"dangling\" \"dir\" \"empty\" \"link\")) ((copy-file (\"missing\" \"b\") t) (file-missing \"Opening input file\" \"No such file or directory\" \"DIR/missing\") nil \"AAA\" \"BBB\" (\"a\" \"b\" \"dangling\" \"dir\" \"empty\" \"link\")) ((copy-file (\"a\" \"dir/\") t) nil nil \"AAA\" \"BBB\" (\"a\" \"b\" \"dangling\" \"dir\" \"empty\" \"link\")) ((rename-file (\"missing\" \"b\") t) (file-missing \"Renaming\" \"No such file or directory\" \"DIR/missing\" \"DIR/b\") nil \"AAA\" \"BBB\" (\"a\" \"b\" \"dangling\" \"dir\" \"empty\" \"link\")) ((rename-file (\"a\" \"dir\") t) (file-error \"Renaming\" \"Is a directory\" \"DIR/a\" \"DIR/dir\") nil \"AAA\" \"BBB\" (\"a\" \"b\" \"dangling\" \"dir\" \"empty\" \"link\")) ((rename-file (\"dir\" \"empty\") t) nil nil \"AAA\" \"BBB\" (\"a\" \"b\" \"dangling\" \"empty\" \"link\")) ((rename-file (\"a\" \"dangling\") t) nil nil file-missing \"BBB\" (\"b\" \"dangling\" \"dir\" \"empty\" \"link\")) ((rename-file (\"a\" \"nodir/x\") t) (file-missing \"Renaming\" \"No such file or directory\" \"DIR/a\" \"DIR/nodir/x\") nil \"AAA\" \"BBB\" (\"a\" \"b\" \"dangling\" \"dir\" \"empty\" \"link\")) ((rename-file (\"dir\" \"empty/\") t) nil nil \"AAA\" \"BBB\" (\"a\" \"b\" \"dangling\" \"empty\" \"link\")) ((add-name-to-file (\"missing\" \"b\") t) (file-missing \"Adding new name\" \"No such file or directory\" \"DIR/missing\" \"DIR/b\") nil \"AAA\" \"BBB\" (\"a\" \"b\" \"dangling\" \"dir\" \"empty\" \"link\")) ((add-name-to-file (\"a\" \"dir\") t) (file-already-exists \"File exists\" \"DIR/a\" \"DIR/dir\") nil \"AAA\" \"BBB\" (\"a\" \"b\" \"dangling\" \"dir\" \"empty\" \"link\")) ((add-name-to-file (\"a\" \"nodir/x\") t) (file-missing \"Adding new name\" \"No such file or directory\" \"DIR/a\" \"DIR/nodir/x\") nil \"AAA\" \"BBB\" (\"a\" \"b\" \"dangling\" \"dir\" \"empty\" \"link\")) ((add-name-to-file (\"a\" \"dir/\") t) nil nil \"AAA\" \"BBB\" (\"a\" \"b\" \"dangling\" \"dir\" \"empty\" \"link\")))""#
    ]];
    assert_oracle_parity_expect(&form, expect);
}

#[cfg(unix)]
#[test]
fn oracle_copy_file_sets_modes_and_times() {
    let form = in_fixture(
        r#"
(cl-flet ((modes (&rest files)
            (mapcar (lambda (file) (format "%o" (file-modes (name file)))) files)))
  (probe 'new-file-follows-the-umask
         (lambda ()
           (set-file-modes (name "a") #o777)
           (with-file-modes #o750 (copy-file (name "a") (name "n1")))
           (with-file-modes #o750 (copy-file (name "a") (name "n2") nil nil t))
           (with-file-modes #o750 (copy-file (name "a") (name "n3") nil nil nil t))
           (modes "n1" "n2" "n3")))
  (probe 'existing-file-keeps-its-mode
         (lambda ()
           (set-file-modes (name "a") #o751)
           (set-file-modes (name "b") #o600)
           (copy-file (name "a") (name "b") t)
           (let ((before (modes "b")))
             (copy-file (name "a") (name "b") t nil nil t)
             (append before (modes "b")))))
  (probe 'existing-file-keeps-its-links
         (lambda ()
           (add-name-to-file (name "b") (name "b2"))
           (copy-file (name "a") (name "b") t)
           (list (file-nlinks (name "b")) (contents "b2"))))
  (probe 'times
         (lambda ()
           (set-file-times (name "a") 1000)
           (copy-file (name "a") (name "n1"))
           (copy-file (name "a") (name "n2") nil t)
           (mapcar (lambda (file)
                     (time-equal-p 1000 (file-attribute-modification-time
                                         (file-attributes (name file)))))
                   '("n1" "n2")))))"#,
    );
    let expect = expect_test::expect![[
        r#""OK ((new-file-follows-the-umask (\"750\" \"750\" \"777\") nil \"AAA\" \"BBB\" (\"a\" \"b\" \"dangling\" \"dir\" \"empty\" \"link\" \"n1\" \"n2\" \"n3\")) (existing-file-keeps-its-mode (\"600\" \"751\") nil \"AAA\" \"AAA\" (\"a\" \"b\" \"dangling\" \"dir\" \"empty\" \"link\")) (existing-file-keeps-its-links (2 \"AAA\") nil \"AAA\" \"AAA\" (\"a\" \"b\" \"b2\" \"dangling\" \"dir\" \"empty\" \"link\")) (times (nil t) nil \"AAA\" \"BBB\" (\"a\" \"b\" \"dangling\" \"dir\" \"empty\" \"link\" \"n1\" \"n2\")))""#
    ]];
    assert_oracle_parity_expect(&form, expect);
}

#[test]
fn oracle_copy_family_expands_names_through_handlers() {
    let form = r#"
(require 'pcase)
(let ((log nil) (results nil))
  (fset 'neomacs-oracle-handler
        (lambda (operation &rest arguments)
          (push (cons operation arguments) log)
          (pcase operation
            ('expand-file-name (concat "/pb:expanded/" (file-name-nondirectory (car arguments))))
            ('file-name-nondirectory "last")
            ('directory-file-name "/pb:directory-file")
            (_ (list 'handled operation)))))
  (unwind-protect
      (let ((file-name-handler-alist '(("\\`/pb:" . neomacs-oracle-handler)))
            (default-directory "/nonexistent-oracle/"))
        (dolist (call '((copy-file "/pb:a" "/elsewhere" 1 2 3 4)
                        (copy-file "from" "/pb:b" t)
                        (copy-file "from" "/pb:b/")
                        (copy-file "/pb:a" "to/")
                        (rename-file "/pb:a" "to" 1)
                        (rename-file "from/" "/pb:b/")
                        (add-name-to-file "/pb:a" "to" 1)
                        (add-name-to-file "from" "/pb:b/")
                        (make-symbolic-link "/pb:a" "/pb:b" 1)
                        (make-symbolic-link "/pb:a" "/pb:b/" t)
                        (make-symbolic-link "~/x" "/pb:b" t)
                        (make-symbolic-link "/:from" "/pb:b" 1)))
          (setq log nil)
          (let ((value (condition-case err (apply (car call) (cdr call)) (error err))))
            (push (list call value (reverse log)) results)))
        (nreverse results))
    (fmakunbound 'neomacs-oracle-handler)))"#;
    let expect = expect_test::expect![[
        r#""OK (((copy-file \"/pb:a\" \"/elsewhere\" 1 2 3 4) (handled copy-file) ((expand-file-name \"/pb:a\" nil) (file-name-nondirectory \"/pb:a\") (copy-file \"/pb:expanded/last\" \"/elsewhere\" 1 2 3 4))) ((copy-file \"from\" \"/pb:b\" t) (handled copy-file) ((expand-file-name \"/pb:b\" nil) (file-name-nondirectory \"/pb:b\") (copy-file \"/nonexistent-oracle/from\" \"/pb:expanded/last\" t nil nil nil))) ((copy-file \"from\" \"/pb:b/\") (handled copy-file) ((expand-file-name \"from\" \"/pb:b/\") (copy-file \"/nonexistent-oracle/from\" \"/pb:expanded/from\" nil nil nil nil))) ((copy-file \"/pb:a\" \"to/\") (handled copy-file) ((expand-file-name \"/pb:a\" nil) (file-name-nondirectory \"/pb:a\") (file-name-nondirectory \"/pb:expanded/last\") (copy-file \"/pb:expanded/last\" \"/nonexistent-oracle/to/last\" nil nil nil nil))) ((rename-file \"/pb:a\" \"to\" 1) (handled rename-file) ((expand-file-name \"/pb:a\" nil) (file-name-nondirectory \"/pb:a\") (directory-file-name \"/pb:expanded/last\") (rename-file \"/pb:expanded/last\" \"/nonexistent-oracle/to\" 1))) ((rename-file \"from/\" \"/pb:b/\") (handled rename-file) ((expand-file-name \"from\" \"/pb:b/\") (rename-file \"/nonexistent-oracle/from/\" \"/pb:expanded/from\" nil))) ((add-name-to-file \"/pb:a\" \"to\" 1) (handled add-name-to-file) ((expand-file-name \"/pb:a\" nil) (file-name-nondirectory \"/pb:a\") (add-name-to-file \"/pb:expanded/last\" \"/nonexistent-oracle/to\" 1))) ((add-name-to-file \"from\" \"/pb:b/\") (handled add-name-to-file) ((expand-file-name \"from\" \"/pb:b/\") (add-name-to-file \"/nonexistent-oracle/from\" \"/pb:expanded/from\" nil))) ((make-symbolic-link \"/pb:a\" \"/pb:b\" 1) (handled make-symbolic-link) ((expand-file-name \"/pb:b\" nil) (file-name-nondirectory \"/pb:b\") (make-symbolic-link \"/pb:a\" \"/pb:expanded/last\" 1))) ((make-symbolic-link \"/pb:a\" \"/pb:b/\" t) (handled make-symbolic-link) ((file-name-nondirectory \"/pb:a\") (expand-file-name \"last\" \"/pb:b/\") (make-symbolic-link \"/pb:a\" \"/pb:expanded/last\" t))) ((make-symbolic-link \"~/x\" \"/pb:b\" t) (handled make-symbolic-link) ((expand-file-name \"/pb:b\" nil) (file-name-nondirectory \"/pb:b\") (make-symbolic-link \"~/x\" \"/pb:expanded/last\" t))) ((make-symbolic-link \"/:from\" \"/pb:b\" 1) (handled make-symbolic-link) ((expand-file-name \"/pb:b\" nil) (file-name-nondirectory \"/pb:b\") (make-symbolic-link \"from\" \"/pb:expanded/last\" 1))))""#
    ]];
    assert_oracle_parity_expect(form, expect);
}
