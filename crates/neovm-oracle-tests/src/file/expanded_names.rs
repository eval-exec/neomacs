//! Oracle parity tests for how file primitives choose a handler and report a
//! file they cannot look at.
//!
//! The primitives in GNU `src/fileio.c` expand their argument first, which may
//! itself call a handler, and look up the handler for the operation on the
//! result.

use crate::common::assert_oracle_parity_expect;

/// Evaluate each of CALLS with a handler that records its calls, and return
/// the values and the calls.
fn with_recording_handler(calls: &str) -> String {
    format!(
        r#"
(require 'pcase)
(let ((log nil) (results nil) (answer nil))
  (fset 'neomacs-oracle-handler
        (lambda (operation &rest arguments)
          (push (cons operation arguments) log)
          (pcase operation
            ('expand-file-name
             (concat "/pb:expanded/"
                     (if (string-suffix-p "/" (car arguments)) "d/"
                       (substring (car arguments) -1))))
            ('directory-file-name "/pb:directory-file")
            (_ (or answer (list 'handled operation))))))
  (unwind-protect
      (let ((file-name-handler-alist '(("\\`/pb:" . neomacs-oracle-handler))))
        (dolist (directory '("/nonexistent-oracle/" "/pb:current/"))
          (dolist (call '({calls}))
            (with-temp-buffer
              (setq default-directory directory log nil answer nil)
              (when (eq (car call) 'answer)
                (setq answer (nth 1 call) call (nth 2 call)))
              (let ((value (condition-case err (apply (car call) (cdr call)) (error err))))
                (push (list call value (reverse log)) results)))))
        (nreverse results))
    (fmakunbound 'neomacs-oracle-handler)))"#
    )
}

#[test]
fn oracle_file_primitives_ask_the_handler_of_the_expanded_name() {
    let form = with_recording_handler(
        r#"(access-file "/pb:a" "Doing it") (access-file "/pb:a" 5)
 (file-exists-p "/pb:a") (file-directory-p "/pb:a/") (file-symlink-p "x")
 (file-newer-than-file-p "/pb:a/" "/pb:b") (file-newer-than-file-p "x" "/pb:b/")
 (file-newer-than-file-p "/pb:a" 5)
 (file-modes "/pb:a/" nofollow) (set-file-modes "/pb:a" 5) (set-file-modes "x" 5 nofollow)
 (set-file-times "/pb:a" 5 nofollow) (set-file-times 5 "x")
 (file-selinux-context "/pb:a/") (set-file-selinux-context "/pb:a" (1 2))
 (file-system-info "/pb:a") (answer (1) (file-system-info "/pb:a"))
 (answer 7 (file-system-info "/pb:a")) (insert-file-contents "/pb:a" nil 1 2)"#,
    );
    let expect = expect_test::expect![[
        r#""OK (((access-file \"/pb:a\" \"Doing it\") (handled access-file) ((expand-file-name \"/pb:a\" nil) (access-file \"/pb:expanded/a\" \"Doing it\"))) ((access-file \"/pb:a\" 5) (wrong-type-argument stringp 5) ((expand-file-name \"/pb:a\" nil))) ((file-exists-p \"/pb:a\") (handled file-exists-p) ((expand-file-name \"/pb:a\" nil) (file-exists-p \"/pb:expanded/a\"))) ((file-directory-p \"/pb:a/\") (handled file-directory-p) ((expand-file-name \"/pb:a/\" nil) (directory-file-name \"/pb:expanded/d/\") (file-directory-p \"/pb:directory-file\"))) ((file-symlink-p \"x\") nil nil) ((file-newer-than-file-p \"/pb:a/\" \"/pb:b\") (handled file-newer-than-file-p) ((expand-file-name \"/pb:a/\" nil) (directory-file-name \"/pb:expanded/d/\") (expand-file-name \"/pb:b\" nil) (file-newer-than-file-p \"/pb:directory-file\" \"/pb:expanded/b\"))) ((file-newer-than-file-p \"x\" \"/pb:b/\") (handled file-newer-than-file-p) ((expand-file-name \"/pb:b/\" nil) (directory-file-name \"/pb:expanded/d/\") (file-newer-than-file-p \"/nonexistent-oracle/x\" \"/pb:directory-file\"))) ((file-newer-than-file-p \"/pb:a\" 5) (wrong-type-argument stringp 5) nil) ((file-modes \"/pb:a/\" nofollow) (handled file-modes) ((expand-file-name \"/pb:a/\" nil) (directory-file-name \"/pb:expanded/d/\") (file-modes \"/pb:directory-file\" nofollow))) ((set-file-modes \"/pb:a\" 5) (handled set-file-modes) ((expand-file-name \"/pb:a\" \"/nonexistent-oracle/\") (set-file-modes \"/pb:expanded/a\" 5 nil))) ((set-file-modes \"x\" 5 nofollow) (file-missing \"Doing chmod\" \"No such file or directory\" \"/nonexistent-oracle/x\") nil) ((set-file-times \"/pb:a\" 5 nofollow) (handled set-file-times) ((expand-file-name \"/pb:a\" \"/nonexistent-oracle/\") (set-file-times \"/pb:expanded/a\" 5 nofollow))) ((set-file-times 5 \"x\") (error \"Invalid time specification\") nil) ((file-selinux-context \"/pb:a/\") (handled file-selinux-context) ((expand-file-name \"/pb:a/\" nil) (directory-file-name \"/pb:expanded/d/\") (file-selinux-context \"/pb:directory-file\"))) ((set-file-selinux-context \"/pb:a\" (1 2)) (handled set-file-selinux-context) ((expand-file-name \"/pb:a\" \"/nonexistent-oracle/\") (set-file-selinux-context \"/pb:expanded/a\" (1 2)))) ((file-system-info \"/pb:a\") (handled file-system-info) ((expand-file-name \"/pb:a\" nil) (file-system-info \"/pb:expanded/a\"))) ((file-system-info \"/pb:a\") (1) ((expand-file-name \"/pb:a\" nil) (file-system-info \"/pb:expanded/a\"))) ((file-system-info \"/pb:a\") (error \"Invalid handler in ‘file-name-handler-alist’\") ((expand-file-name \"/pb:a\" nil) (file-system-info \"/pb:expanded/a\"))) ((insert-file-contents \"/pb:a\" nil 1 2) (handled insert-file-contents) ((expand-file-name \"/pb:a\" nil) (insert-file-contents \"/pb:expanded/a\" nil 1 2 nil))) ((access-file \"/pb:a\" \"Doing it\") (handled access-file) ((expand-file-name \"/pb:a\" nil) (access-file \"/pb:expanded/a\" \"Doing it\"))) ((access-file \"/pb:a\" 5) (wrong-type-argument stringp 5) ((expand-file-name \"/pb:a\" nil))) ((file-exists-p \"/pb:a\") (handled file-exists-p) ((expand-file-name \"/pb:a\" nil) (file-exists-p \"/pb:expanded/a\"))) ((file-directory-p \"/pb:a/\") (handled file-directory-p) ((expand-file-name \"/pb:a/\" nil) (directory-file-name \"/pb:expanded/d/\") (file-directory-p \"/pb:directory-file\"))) ((file-symlink-p \"x\") (handled file-symlink-p) ((expand-file-name \"x\" \"/pb:current/\") (file-symlink-p \"/pb:expanded/x\"))) ((file-newer-than-file-p \"/pb:a/\" \"/pb:b\") (handled file-newer-than-file-p) ((expand-file-name \"/pb:a/\" nil) (directory-file-name \"/pb:expanded/d/\") (expand-file-name \"/pb:b\" nil) (file-newer-than-file-p \"/pb:directory-file\" \"/pb:expanded/b\"))) ((file-newer-than-file-p \"x\" \"/pb:b/\") (handled file-newer-than-file-p) ((expand-file-name \"x\" \"/pb:current/\") (expand-file-name \"/pb:b/\" nil) (directory-file-name \"/pb:expanded/d/\") (file-newer-than-file-p \"/pb:expanded/x\" \"/pb:directory-file\"))) ((file-newer-than-file-p \"/pb:a\" 5) (wrong-type-argument stringp 5) nil) ((file-modes \"/pb:a/\" nofollow) (handled file-modes) ((expand-file-name \"/pb:a/\" nil) (directory-file-name \"/pb:expanded/d/\") (file-modes \"/pb:directory-file\" nofollow))) ((set-file-modes \"/pb:a\" 5) (handled set-file-modes) ((expand-file-name \"/pb:a\" \"/pb:current/\") (set-file-modes \"/pb:expanded/a\" 5 nil))) ((set-file-modes \"x\" 5 nofollow) (handled set-file-modes) ((expand-file-name \"x\" \"/pb:current/\") (set-file-modes \"/pb:expanded/x\" 5 nofollow))) ((set-file-times \"/pb:a\" 5 nofollow) (handled set-file-times) ((expand-file-name \"/pb:a\" \"/pb:current/\") (set-file-times \"/pb:expanded/a\" 5 nofollow))) ((set-file-times 5 \"x\") (error \"Invalid time specification\") nil) ((file-selinux-context \"/pb:a/\") (handled file-selinux-context) ((expand-file-name \"/pb:a/\" nil) (directory-file-name \"/pb:expanded/d/\") (file-selinux-context \"/pb:directory-file\"))) ((set-file-selinux-context \"/pb:a\" (1 2)) (handled set-file-selinux-context) ((expand-file-name \"/pb:a\" \"/pb:current/\") (set-file-selinux-context \"/pb:expanded/a\" (1 2)))) ((file-system-info \"/pb:a\") (handled file-system-info) ((expand-file-name \"/pb:a\" nil) (file-system-info \"/pb:expanded/a\"))) ((file-system-info \"/pb:a\") (1) ((expand-file-name \"/pb:a\" nil) (file-system-info \"/pb:expanded/a\"))) ((file-system-info \"/pb:a\") (error \"Invalid handler in ‘file-name-handler-alist’\") ((expand-file-name \"/pb:a\" nil) (file-system-info \"/pb:expanded/a\"))) ((insert-file-contents \"/pb:a\" nil 1 2) (handled insert-file-contents) ((expand-file-name \"/pb:a\" nil) (insert-file-contents \"/pb:expanded/a\" nil 1 2 nil))))""#
    ]];
    assert_oracle_parity_expect(&form, expect);
}

/// These primitives do the work for Lisp commands that have already asked the
/// handler, so they call only the ones that expand the name.
#[test]
fn oracle_internal_file_primitives_do_not_ask_an_operation_handler() {
    let form = with_recording_handler(
        r#"(delete-file-internal "/pb:a") (delete-directory-internal "/pb:a/")
 (make-directory-internal "/pb:a") (delete-file-internal 5)"#,
    );
    let expect = expect_test::expect![[
        r#""OK (((delete-file-internal \"/pb:a\") nil ((expand-file-name \"/pb:a\" nil))) ((delete-directory-internal \"/pb:a/\") (file-missing \"Removing directory\" \"No such file or directory\" \"/pb:directory-file\") ((expand-file-name \"/pb:a/\" nil) (directory-file-name \"/pb:expanded/d/\"))) ((make-directory-internal \"/pb:a\") (file-missing \"Creating directory\" \"No such file or directory\" \"/pb:expanded/a\") ((expand-file-name \"/pb:a\" nil))) ((delete-file-internal 5) (wrong-type-argument stringp 5) nil) ((delete-file-internal \"/pb:a\") nil ((expand-file-name \"/pb:a\" nil))) ((delete-directory-internal \"/pb:a/\") (file-missing \"Removing directory\" \"No such file or directory\" \"/pb:directory-file\") ((expand-file-name \"/pb:a/\" nil) (directory-file-name \"/pb:expanded/d/\"))) ((make-directory-internal \"/pb:a\") (file-missing \"Creating directory\" \"No such file or directory\" \"/pb:expanded/a\") ((expand-file-name \"/pb:a\" nil))) ((delete-file-internal 5) (wrong-type-argument stringp 5) nil))""#
    ]];
    assert_oracle_parity_expect(&form, expect);
}

/// Neomacs has ACLs on macOS only.
#[cfg(target_os = "macos")]
#[test]
fn oracle_set_file_acl_gives_the_handler_the_acl() {
    let form = with_recording_handler(
        r#"(file-acl "/pb:a/") (set-file-acl "/pb:a" "acl") (set-file-acl "x" 5)"#,
    );
    let expect = expect_test::expect![[
        r#""OK (((file-acl \"/pb:a/\") (handled file-acl) ((expand-file-name \"/pb:a/\" nil) (directory-file-name \"/pb:expanded/d/\") (file-acl \"/pb:directory-file\"))) ((set-file-acl \"/pb:a\" \"acl\") (handled set-file-acl) ((expand-file-name \"/pb:a\" \"/nonexistent-oracle/\") (set-file-acl \"/pb:expanded/a\" \"acl\"))) ((set-file-acl \"x\" 5) nil nil) ((file-acl \"/pb:a/\") (handled file-acl) ((expand-file-name \"/pb:a/\" nil) (directory-file-name \"/pb:expanded/d/\") (file-acl \"/pb:directory-file\"))) ((set-file-acl \"/pb:a\" \"acl\") (handled set-file-acl) ((expand-file-name \"/pb:a\" \"/pb:current/\") (set-file-acl \"/pb:expanded/a\" \"acl\"))) ((set-file-acl \"x\" 5) (handled set-file-acl) ((expand-file-name \"x\" \"/pb:current/\") (set-file-acl \"/pb:expanded/x\" 5))))""#
    ]];
    assert_oracle_parity_expect(&form, expect);
}

/// Modes are compared only as present or absent, because those of a symbolic
/// link depend on the system.
#[cfg(unix)]
#[test]
fn oracle_file_primitives_signal_unless_the_file_is_missing() {
    let form = r#"
(let* ((dir (file-name-as-directory (file-truename (make-temp-file "neomacs-oracle-names-" t))))
       (long (make-string 300 ?x)) (results nil))
  (unwind-protect
      (progn
        (write-region "AAA" nil (concat dir "a") nil 'silent)
        (make-symbolic-link "nowhere" (concat dir "dangling"))
        (make-symbolic-link "loop" (concat dir "loop"))
        (dolist (name (list "a" "missing" "nodir/x" "a/x" "dangling" "loop" "loop/x" long))
          (let ((file (concat dir name)))
            (dolist (form `((file-modes ,file) (file-modes ,file nofollow)
                            (file-newer-than-file-p ,file ,(concat dir "a"))
                            (file-newer-than-file-p ,(concat dir "a") ,file)
                            (file-newer-than-file-p ,(concat dir "missing") ,file)
                            (length (file-system-info ,file))
                            (delete-file-internal ,(concat file "/y"))))
              (push (list (if (eq name long) 'long name) (car form)
                          (condition-case err
                              (funcall (if (eq (car form) 'file-modes) #'integerp #'identity)
                               (eval (if (eq (car form) 'length) form
                                      (cons (car form)
                                            (mapcar (lambda (x) (list 'quote x)) (cdr form))))))
                            (error (butlast err))))
                    results))))
        (nreverse results))
    (delete-directory dir t)))"#;
    let expect = expect_test::expect![[
        r#""OK ((\"a\" file-modes t) (\"a\" file-modes t) (\"a\" file-newer-than-file-p nil) (\"a\" file-newer-than-file-p nil) (\"a\" file-newer-than-file-p nil) (\"a\" length 3) (\"a\" delete-file-internal (file-error \"Removing old name\" \"Not a directory\")) (\"missing\" file-modes nil) (\"missing\" file-modes nil) (\"missing\" file-newer-than-file-p nil) (\"missing\" file-newer-than-file-p t) (\"missing\" file-newer-than-file-p nil) (\"missing\" length 0) (\"missing\" delete-file-internal nil) (\"nodir/x\" file-modes nil) (\"nodir/x\" file-modes nil) (\"nodir/x\" file-newer-than-file-p nil) (\"nodir/x\" file-newer-than-file-p t) (\"nodir/x\" file-newer-than-file-p nil) (\"nodir/x\" length 0) (\"nodir/x\" delete-file-internal nil) (\"a/x\" file-modes nil) (\"a/x\" file-modes nil) (\"a/x\" file-newer-than-file-p nil) (\"a/x\" file-newer-than-file-p t) (\"a/x\" file-newer-than-file-p nil) (\"a/x\" length 0) (\"a/x\" delete-file-internal (file-error \"Removing old name\" \"Not a directory\")) (\"dangling\" file-modes nil) (\"dangling\" file-modes t) (\"dangling\" file-newer-than-file-p nil) (\"dangling\" file-newer-than-file-p t) (\"dangling\" file-newer-than-file-p nil) (\"dangling\" length 0) (\"dangling\" delete-file-internal nil) (\"loop\" file-modes (file-error \"Getting attributes\" \"Too many levels of symbolic links\")) (\"loop\" file-modes t) (\"loop\" file-newer-than-file-p (file-error \"Getting attributes\" \"Too many levels of symbolic links\")) (\"loop\" file-newer-than-file-p (file-error \"Getting attributes\" \"Too many levels of symbolic links\")) (\"loop\" file-newer-than-file-p nil) (\"loop\" length (file-error \"Getting attributes\" \"Too many levels of symbolic links\")) (\"loop\" delete-file-internal (file-error \"Removing old name\" \"Too many levels of symbolic links\")) (\"loop/x\" file-modes (file-error \"Getting attributes\" \"Too many levels of symbolic links\")) (\"loop/x\" file-modes (file-error \"Getting attributes\" \"Too many levels of symbolic links\")) (\"loop/x\" file-newer-than-file-p (file-error \"Getting attributes\" \"Too many levels of symbolic links\")) (\"loop/x\" file-newer-than-file-p (file-error \"Getting attributes\" \"Too many levels of symbolic links\")) (\"loop/x\" file-newer-than-file-p nil) (\"loop/x\" length (file-error \"Getting attributes\" \"Too many levels of symbolic links\")) (\"loop/x\" delete-file-internal (file-error \"Removing old name\" \"Too many levels of symbolic links\")) (long file-modes (file-error \"Getting attributes\" \"File name too long\")) (long file-modes (file-error \"Getting attributes\" \"File name too long\")) (long file-newer-than-file-p (file-error \"Getting attributes\" \"File name too long\")) (long file-newer-than-file-p (file-error \"Getting attributes\" \"File name too long\")) (long file-newer-than-file-p nil) (long length (file-error \"Getting attributes\" \"File name too long\")) (long delete-file-internal (file-error \"Removing old name\" \"File name too long\")))""#
    ]];
    assert_oracle_parity_expect(form, expect);
}
