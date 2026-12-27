//! macOS startup surface and `system-move-file-to-trash`.
//!
//! GNU's NS build preloads `mule-util`, `ucs-normalize` and `term/ns-win`
//! (`lisp/loadup.el:347-356`).  Neomacs preloads the first two and
//! `term/neo-ns-preload`, which holds the parts of `ns-win` that do not need
//! the NS window system.

use super::common::{assert_oracle_parity_expect, assert_oracle_parity_with_env_expect};
use expect_test::expect;

/// The preloaded libraries, and the face whose creation shifts every later
/// face ID by one (`lisp/term/ns-win.el:297`).
#[test]
fn oracle_macos_preloads_the_ns_libraries_and_face() {
    assert_oracle_parity_expect(
        r#"(list (featurep 'mule-util) (featurep 'ucs-normalize)
                 (face-id 'ns-working-text-face)
                 (face-attribute 'ns-working-text-face :underline)
                 (coding-system-p 'utf-8-hfs)
                 (coding-system-base 'utf-8-nfd)
                 (string-to-list (decode-coding-string "e\314\201" 'utf-8-nfd)))"#,
        expect![[r#""OK (t t 127 t t utf-8-hfs (233))""#]],
    );
}

/// `lisp/term/ns-win.el:160-169, 195-203`.
#[test]
fn oracle_macos_ns_key_bindings() {
    assert_oracle_parity_expect(
        r#"(mapcar (lambda (key) (cons key (lookup-key global-map key)))
                   '([home] [end] [kp-home] [kp-end] [kp-prior] [kp-next]
                     [C-home] [s-left] [S-mouse-1] [S-down-mouse-1]
                     [ns-power-off] [ns-open-file] [ns-open-temp-file]
                     [ns-new-frame] [ns-show-prefs] [ns-toggle-toolbar]))"#,
        expect![[
            r#""OK (([home] . beginning-of-buffer) ([end] . end-of-buffer) ([kp-home] . beginning-of-buffer) ([kp-end] . end-of-buffer) ([kp-prior] . scroll-down-command) ([kp-next] . scroll-up-command) ([C-home] . beginning-of-buffer) ([s-left] . move-beginning-of-line) ([S-mouse-1] . mouse-save-then-kill) ([S-down-mouse-1]) ([ns-power-off] . save-buffers-kill-emacs) ([ns-open-file] . ns-find-file) ([ns-open-temp-file] . [ns-open-file]) ([ns-new-frame] . make-frame) ([ns-show-prefs] . customize) ([ns-toggle-toolbar] . ns-toggle-toolbar))""#
        ]],
    );
}

/// The Carbon-port aliases exist before the init file, so a value set through
/// one reaches the `ns-*` variable at once (`lisp/term/ns-win.el:208-215,
/// 560-568`).
#[test]
fn oracle_macos_modifier_aliases_exist_at_startup() {
    assert_oracle_parity_expect(
        r#"(list (mapcar #'indirect-variable
                         '(mac-allow-anti-aliasing
                           mac-command-modifier mac-right-command-modifier
                           mac-control-modifier mac-right-control-modifier
                           mac-option-modifier mac-right-option-modifier
                           mac-function-modifier
                           ns-option-modifier ns-right-option-modifier))
                 (let ((mac-option-modifier 'hyper)) ns-alternate-modifier)
                 (progn (setq mac-command-modifier 'meta) ns-command-modifier))"#,
        expect![[
            r#""OK ((ns-antialias-text ns-command-modifier ns-right-command-modifier ns-control-modifier ns-right-control-modifier ns-alternate-modifier ns-right-alternate-modifier ns-function-modifier ns-alternate-modifier ns-right-alternate-modifier) hyper meta)""#
        ]],
    );
}

/// `lisp/term/ns-win.el:727-745` turns wheel acceleration off, because macOS
/// accelerates scrolling itself.
#[test]
fn oracle_macos_wheel_does_not_accelerate() {
    assert_oracle_parity_expect(
        r#"(list mouse-wheel-progressive-speed
                 (get 'mouse-wheel-progressive-speed 'customized-value))"#,
        expect![[r#""OK (nil (nil))""#]],
    );
}

/// `src/nsfns.m:2574-2608`: argument checks, and the operation and file name
/// passed to a file name handler.  Nothing is trashed.
#[test]
fn oracle_macos_move_file_to_trash_dispatches_to_handlers() {
    assert_oracle_parity_expect(
        r#"(let* ((default-directory "/hh:/dir/")
                  (directory nil) (link nil)
                  (file-name-handler-alist
                   (list (cons "\\`/hh:"
                               (lambda (op &rest args)
                                 (pcase op
                                   ('file-directory-p directory)
                                   ('file-symlink-p link)
                                   ((or 'delete-file 'delete-directory) (cons op args))
                                   (_ (let ((inhibit-file-name-handlers
                                             (mapcar #'cdr file-name-handler-alist))
                                            (inhibit-file-name-operation op))
                                        (apply op args)))))))))
             (list (func-arity 'system-move-file-to-trash)
                   (condition-case e (system-move-file-to-trash 1) (error e))
                   (system-move-file-to-trash "/hh:/a")
                   (system-move-file-to-trash "b/../c")
                   (setq directory t)
                   (system-move-file-to-trash "/hh:/d/")
                   (setq link "target")
                   (system-move-file-to-trash "/hh:/l")))"#,
        expect![[
            r#""OK ((1 . 1) (wrong-type-argument stringp 1) (delete-file \"/hh:/a\") (delete-file \"/hh:/dir/c\") t (delete-directory \"/hh:/d\") \"target\" (delete-file \"/hh:/l\"))""#
        ]],
    );
}

/// Files, directories and links leave their place, and a link's target stays.
///
/// The test runs on a temporary disk image: the Trash of a volume is on that
/// volume, so the user's own Trash is untouched.  Only the first string of an
/// error is compared: GNU takes the reason from a stale `errno`, so it varies.
///
/// The environment variable has no reader.  A case with its own environment
/// does not run in a forked zygote child, where CoreServices crashes: Apple's
/// frameworks do not support a fork without an exec.
#[test]
fn oracle_macos_move_file_to_trash_on_a_temporary_volume() {
    assert_oracle_parity_with_env_expect(
        r#"(let* ((base (file-truename (make-temp-file "neo-trash" t)))
                  (image (expand-file-name "t.dmg" base))
                  (mount (expand-file-name "m" base)))
             (unwind-protect
                 (progn
                   (make-directory mount t)
                   (unless (and (eq 0 (call-process "hdiutil" nil nil nil "create" "-quiet"
                                                    "-size" "4m" "-fs" "HFS+"
                                                    "-volname" "neo-trash" image))
                                (eq 0 (call-process "hdiutil" nil nil nil "attach" "-quiet"
                                                    "-nobrowse" "-mountpoint" mount image)))
                     (error "Cannot mount the test volume"))
                   (let ((default-directory (file-name-as-directory mount))
                         (delete-by-moving-to-trash t))
                     (write-region "x" nil "a b \u00e9.txt" nil 0)
                     (write-region "x" nil "target" nil 0)
                     (make-directory "d/e" t)
                     (make-symbolic-link "target" "link")
                     (make-symbolic-link "gone" "dangling")
                     (make-directory "ro")
                     (write-region "x" nil "ro/f" nil 0)
                     (set-file-modes "ro" #o500)
                     (let ((trash (format ".Trashes/%d" (user-uid))))
                       (list
                        (system-move-file-to-trash "a b \u00e9.txt")
                        (system-move-file-to-trash "d/")
                        (system-move-file-to-trash "link")
                        (delete-file "dangling" t)
                        (condition-case e (system-move-file-to-trash "ro/f")
                          (file-error (cadr e)))
                        (condition-case e (system-move-file-to-trash "missing")
                          (file-error (cadr e)))
                        (directory-files "." nil "\\`[^.]")
                        (sort (mapcar #'ucs-normalize-NFC-string
                                      (directory-files trash nil "\\`[^.]"))
                              #'string<)
                        (file-directory-p (expand-file-name "d/e" trash))
                        (file-symlink-p (expand-file-name "link" trash))))))
               (call-process "hdiutil" nil nil nil "detach" "-quiet" "-force" mount)
               (delete-directory base t)))"#,
        &[("NEOVM_TRASH_TEST_OWN_PROCESS", "1")],
        expect![[
            r#""OK (nil nil nil nil \"Removing old name\" \"Removing old name\" (\"ro\" \"target\") (\"a b é.txt\" \"d\" \"dangling\" \"link\") t \"target\")""#
        ]],
    );
}
