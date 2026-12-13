//! Attested GNU Emacs 31.1 oracle parity rows for scope-exit unwinding:
//! `run_window_change_functions` (`src/window.c:4116-4120, 4326`),
//! echo-area message clear (`src/xdisp.c:13635-13661`), `redisplay_internal`
//! (`src/xdisp.c:17403-17415, 18211`), and `unbind_to` / `unwind_to_catch`
//! cleanup precedence (`src/eval.c:1423-1460, 3940-3964`).

use crate::common::assert_oracle_parity;

#[test]
fn oracle_scope_cleanup_window_change_throw_and_inhibit_redisplay_watcher_precedence() {
    let form = r#"
(let ((redisplay-skip-initial-frame nil))
  (defvar neovm--wc-log nil)
  (defvar neovm--wc-fail-unlet nil)
  (defvar neovm--wc-var 'outer)
  (setq neovm--wc-log nil neovm--wc-fail-unlet nil)
  (let ((var-watcher
         (lambda (_sym newval op _where)
           (when (eq op 'unlet)
             (push (list 'wc-var-unlet newval) neovm--wc-log))))
        (ir-watcher
         (lambda (_sym _newval op _where)
           (when (and (eq op 'unlet) neovm--wc-fail-unlet)
             (setq neovm--wc-fail-unlet nil)
             (push 'inhibit-redisplay-unlet-signal neovm--wc-log)
             (error "wc-unlet-wins")))))
    (add-variable-watcher 'neovm--wc-var var-watcher)
    (add-variable-watcher 'inhibit-redisplay ir-watcher)
    (unwind-protect
        (let ((res-throw
               (catch 'wc-tag
                 (let ((window-buffer-change-functions
                        (list (lambda (_frame)
                                (unwind-protect
                                    (let ((neovm--wc-var 'inner))
                                      (throw 'wc-tag 'from-wc))
                                  (push 'wc-cleanup neovm--wc-log))))))
                   (split-window)
                   (redisplay t)
                   'no-throw)))
              (res-cleanup-wins
               (condition-case err
                   (catch 'wc-tag2
                     (let ((window-state-change-functions
                            (list (lambda (_frame)
                                    (unwind-protect
                                        (let ((neovm--wc-var 'inner2))
                                          (setq neovm--wc-fail-unlet t)
                                          (throw 'wc-tag2 'from-wc2))
                                      (push 'wc-cleanup2 neovm--wc-log))))))
                       (split-window)
                       (redisplay t)
                       'no-throw))
                 (error (list 'caught (car err) (cadr err))))))
          (list res-throw res-cleanup-wins neovm--wc-var (nreverse neovm--wc-log)))
      (setq inhibit-redisplay nil)
      (remove-variable-watcher 'inhibit-redisplay ir-watcher)
      (remove-variable-watcher 'neovm--wc-var var-watcher)
      (makunbound 'neovm--wc-log)
      (makunbound 'neovm--wc-fail-unlet)
      (makunbound 'neovm--wc-var))))
"#;
    assert_oracle_parity(form);
}

#[test]
fn oracle_scope_cleanup_message_echo_throw_signal_and_watcher_precedence() {
    let form = r#"
(let ((message-log-max nil)
      (inhibit-message nil)
      (set-message-function nil))
  (defvar neovm--msg-log nil)
  (defvar neovm--msg-fail-unlet nil)
  (setq neovm--msg-log nil neovm--msg-fail-unlet nil)
  (let ((watcher
         (lambda (_sym newval op _where)
           (when (eq op 'unlet)
             (push (list 'inhibit-quit-unlet newval) neovm--msg-log)
             (when neovm--msg-fail-unlet
               (error "msg-unlet-wins"))))))
    (add-variable-watcher 'inhibit-quit watcher)
    (unwind-protect
        (let ((res-throw
               (catch 'msg-tag
                 (let ((clear-message-function
                        (lambda ()
                          (unwind-protect
                              (throw 'msg-tag 'from-msg)
                            (push 'msg-cleanup neovm--msg-log)))))
                   (message nil)
                   'no-throw)))
              (res-sig
               (condition-case err
                   (let ((clear-message-function
                          (lambda ()
                            (unwind-protect
                                (error "msg-body-sig")
                              (push 'msg-cleanup-sig neovm--msg-log)))))
                     (message nil)
                     'no-throw)
                 (error (list 'caught (car err) (cadr err)))))
              (res-cleanup-wins
               (condition-case err
                   (progn
                     (setq neovm--msg-fail-unlet t)
                     (catch 'msg-tag2
                       (let ((clear-message-function
                              (lambda ()
                                (unwind-protect
                                    (throw 'msg-tag2 'from-msg2)
                                  (push 'msg-cleanup2 neovm--msg-log)))))
                         (message nil)
                         'no-throw)))
                 (error (list 'caught (car err) (cadr err))))))
          (list res-throw res-sig res-cleanup-wins (nreverse neovm--msg-log)))
      (setq inhibit-quit nil)
      (remove-variable-watcher 'inhibit-quit watcher)
      (makunbound 'neovm--msg-log)
      (makunbound 'neovm--msg-fail-unlet))))
"#;
    assert_oracle_parity(form);
}

#[test]
fn oracle_scope_cleanup_redisplay_and_unwind_precedence() {
    let form = r#"
(let ((redisplay-skip-initial-frame nil))
  (defvar neovm--rd-log nil)
  (defvar neovm--rd-var 'outer)
  (defvar neovm--rd-fail-unlet nil)
  (setq neovm--rd-log nil neovm--rd-fail-unlet nil)
  (let ((watcher
         (lambda (_sym newval op _where)
           (when (eq op 'unlet)
             (push (list 'rd-var-unlet newval) neovm--rd-log)
             (when neovm--rd-fail-unlet
               (error "rd-unlet-wins"))))))
    (add-variable-watcher 'neovm--rd-var watcher)
    (unwind-protect
        (let ((res-throw
               (catch 'rd-tag
                 (let ((pre-redisplay-function
                        (lambda (_wins)
                          (unwind-protect
                              (let ((neovm--rd-var 'inner))
                                (throw 'rd-tag 'from-rd))
                            (push 'rd-cleanup neovm--rd-log)))))
                   (redisplay t)
                   'no-throw)))
              (res-cleanup-supersedes-throw
               (condition-case err
                   (catch 'direct-tag
                     (unwind-protect
                         (let ((neovm--rd-var 'inner-t))
                           (throw 'direct-tag 'from-direct))
                       (push 'direct-cleanup-throw neovm--rd-log)
                       (error "direct-cleanup-wins-throw")))
                 (error (list 'caught (car err) (cadr err)))))
              (res-cleanup-supersedes-signal
               (condition-case err
                   (unwind-protect
                       (let ((neovm--rd-var 'inner-s))
                         (error "direct-body-sig"))
                     (push 'direct-cleanup-sig neovm--rd-log)
                     (error "direct-cleanup-wins-sig"))
                 (error (list 'caught (car err) (cadr err))))))
          (list res-throw
                res-cleanup-supersedes-throw
                res-cleanup-supersedes-signal
                neovm--rd-var
                (nreverse neovm--rd-log)))
      (remove-variable-watcher 'neovm--rd-var watcher)
      (makunbound 'neovm--rd-log)
      (makunbound 'neovm--rd-var)
      (makunbound 'neovm--rd-fail-unlet))))
"#;
    assert_oracle_parity(form);
}
