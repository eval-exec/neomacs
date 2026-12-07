//! GNU's macOS backend binds Cmd-Q to `save-buffers-kill-emacs'
//! (`lisp/term/ns-win.el:141') and leaves `s-q' unbound elsewhere.  The
//! AppKit Quit item produces the separate `ns-power-off' non-key event
//! (`ns-win.el:177,195'); rebinding one route must preserve the other.

use crate::common;
use common::return_if_neovm_enable_oracle_proptest_not_set;

#[test]
fn super_q_binding_matches_gnu_per_platform() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    common::assert_oracle_parity_expect(
        r#"(eq (key-binding [?\s-q])
               (when (eq system-type 'darwin) #'save-buffers-kill-emacs))"#,
        expect_test::expect![[r#""OK t""#]],
    );
}

#[test]
fn ns_power_off_binding_and_non_key_mark_match_gnu_per_platform() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    common::assert_oracle_parity_expect(
        r#"(let ((original-q (lookup-key global-map [?\s-q])))
             (unwind-protect
                 (progn
                   (global-set-key [?\s-q] #'ignore)
                   (list
                    (eq (key-binding [ns-power-off])
                        (when (eq system-type 'darwin) #'save-buffers-kill-emacs))
                    (eq (get 'ns-power-off 'non-key-event) (eq system-type 'darwin))
                    (eq (key-binding [?\s-q]) #'ignore)))
               (define-key global-map [?\s-q] original-q)))"#,
        expect_test::expect![[r#""OK (t t t)""#]],
    );
}

/// #18052 SF1: GNU `unbind_to` (`src/eval.c:3940-3962`) saves `quitf = Vquit_flag`
/// in a C local, clears `Vquit_flag = Qnil`, and restores `Vquit_flag = quitf`
/// only after the unbind loop returns normally; a cleanup that exits by signal
/// or `throw` longjmps past line 3960 and drops `quitf`.
#[test]
fn unwind_protect_nonlocal_cleanup_drops_quit_flag_like_gnu() {
    common::assert_oracle_parity_expect(
        r#"(list
             (let ((inhibit-quit t))
               (setq quit-flag t)
               (condition-case nil
                   (unwind-protect nil (error "x"))
                 (error nil))
               (prog1 quit-flag (setq quit-flag nil)))
             (let ((inhibit-quit t))
               (setq quit-flag t)
               (catch 'tag
                 (unwind-protect nil (throw 'tag 'escaped)))
               (prog1 quit-flag (setq quit-flag nil)))
             (let ((inhibit-quit t))
               (setq quit-flag t)
               (unwind-protect nil 123)
               (prog1 quit-flag (setq quit-flag nil)))
             (let ((inhibit-quit t))
               (setq quit-flag t)
               (condition-case nil
                   (unwind-protect (error "body") 123)
                 (error nil))
               (prog1 quit-flag (setq quit-flag nil))))"#,
        expect_test::expect![[r#""OK (nil nil t t)""#]],
    );
}

/// #18052 r9 Item 1: buffer-local `inhibit-quit` across non-current-buffer
/// `LetLocal` unbinds (`(let ((inhibit-quit ...)) (set-buffer b))`) must track
/// the current buffer's live `inhibit-quit` in both directions like GNU 31.1.
#[test]
fn buffer_local_inhibit_quit_and_non_current_buffer_letlocal_unbind_match_gnu() {
    common::assert_oracle_parity_expect(
        r#"(let* ((a (generate-new-buffer " *r9-ora-a*"))
                  (b (generate-new-buffer " *r9-ora-b*")))
             (unwind-protect
                 (progn
                   ;; Direction 1: A has local nil, B has local t; let-bind in A,
                   ;; switch to B, exit let -> B's local t stays active.
                   (with-current-buffer a
                     (make-local-variable 'inhibit-quit)
                     (setq inhibit-quit nil))
                   (with-current-buffer b
                     (make-local-variable 'inhibit-quit)
                     (setq inhibit-quit t)
                     (insert "ababc"))
                   (set-buffer a)
                   (let ((inhibit-quit t))
                     (set-buffer b))
                   (let* ((d1-buf (buffer-name))
                          (d1-b inhibit-quit)
                          (d1-a (with-current-buffer a inhibit-quit))
                          (d1-match (progn
                                      (goto-char (point-min))
                                      (setq quit-flag t)
                                      (prog1 (re-search-forward "\\(?:a\\|b\\)*c" nil t)
                                        (setq quit-flag nil)))))
                     ;; Direction 2 (mirror): A has local t, B has local nil;
                     ;; let-bind in A, switch to B, exit let -> B's local nil stays active.
                     (with-current-buffer a (setq inhibit-quit t))
                     (with-current-buffer b (setq inhibit-quit nil))
                     (set-buffer a)
                     (let ((inhibit-quit nil))
                       (set-buffer b))
                     (let ((d2-buf (buffer-name))
                           (d2-b inhibit-quit)
                           (d2-a (with-current-buffer a inhibit-quit)))
                       (list d1-buf d1-b d1-a d1-match d2-buf d2-b d2-a))))
               (when (buffer-live-p a) (kill-buffer a))
               (when (buffer-live-p b) (kill-buffer b))))"#,
        expect_test::expect![[r#""OK (\" *r9-ora-b*\" t nil 6 \" *r9-ora-b*\" nil t)""#]],
    );
}
