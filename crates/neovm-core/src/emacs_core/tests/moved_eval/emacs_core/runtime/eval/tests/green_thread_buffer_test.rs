//! Green thread-buffer disposition rows re-homed from neovm-eval's
//! `green_switch_test.rs`.
//!
//! `kill-buffer` is a core-owned subr, so a row that kills the buffer a
//! worker is seated in can only execute where the production hook set is
//! installed. The scheduler semantics under test (thread-buffer-killed
//! signaling, `silently`/`t` dispositions, per-thread buffer capture) are
//! eval's; the assertions are the ones the eval tests had.

use crate::emacs_core::eval::Context;
use crate::emacs_core::print::print_value;
use neovm_value::value::Value;

fn eval(ev: &mut Context, src: &str) -> String {
    match ev.eval_str(src) {
        Ok(value) => print_value(&value).into_lisp_text(),
        Err(neovm_value::error::EvalError::Signal { symbol, data, .. }) => format!(
            "ERR {} {}",
            neovm_value::intern::resolve_sym(symbol),
            print_value(&Value::list(data)).into_lisp_text()
        ),
        Err(error) => format!("ERR {error:?}"),
    }
}

fn green() -> Context {
    crate::test_utils::init_test_tracing();
    #[cfg(feature = "jit")]
    crate::emacs_core::jit::force_jit_off_for_test(true);
    crate::test_utils::new_green_context()
}

#[test]
fn killing_a_threads_buffer_moves_it_and_signals_it() {
    let mut ev = green();
    assert_eq!(
        eval(
            &mut ev,
            "(progn
               (setq tgb-log nil)
               (let* ((b (setq tgb-b (get-buffer-create \"tgb-x\")))
                      (th (save-current-buffer
                            (set-buffer b)
                            (make-thread
                             (lambda ()
                               (condition-case e (progn (thread-yield) (setq tgb-log (cons 'resumed tgb-log)))
                                 (error (setq tgb-log (cons (list e (eq (current-buffer) tgb-b)
                                                                (buffer-live-p (current-buffer)))
                                                          tgb-log)))))))))
                 (thread-yield)
                 (setq tgb-log (cons (list 'kill (kill-buffer b) (buffer-live-p b)) tgb-log))
                 (setq tgb-log (cons (condition-case e (thread-join th) (error (list 'join e))) tgb-log))
                 (nreverse tgb-log)))"
        ),
        "((kill t nil) ((thread-buffer-killed) nil t) (join (thread-buffer-killed)))"
    );
}

#[test]
fn a_thread_buffer_disposition_of_silently_or_t() {
    let mut ev = green();
    assert_eq!(
        eval(
            &mut ev,
            "(progn
               (setq tgq-log nil)
               (let* ((s (setq tgq-s (get-buffer-create \"tgq-s\")))
                      (k (get-buffer-create \"tgq-k\"))
                      (quiet (save-current-buffer
                               (set-buffer s)
                               (make-thread (lambda ()
                                              (thread-yield)
                                              (setq tgq-log (cons (list 'quiet (eq (current-buffer) tgq-s) (buffer-live-p (current-buffer)))
                                                                tgq-log)))
                                            nil 'silently)))
                      (keeper (save-current-buffer
                                (set-buffer k)
                                (make-thread (lambda ()
                                               (thread-yield)
                                               (setq tgq-log (cons (list 'keeper (buffer-name)) tgq-log)))
                                             nil t))))
                 (thread-yield)
                 (setq tgq-log (cons (list (kill-buffer s) (kill-buffer k) (buffer-live-p k)) tgq-log))
                 (thread-join quiet)
                 (thread-join keeper)
                 (nreverse tgq-log)))"
        ),
        "((t nil t) (quiet nil t) (keeper \"tgq-k\"))"
    );
}

#[test]
fn a_thread_starting_leaves_the_previous_threads_buffer_alone() {
    let mut ev = green();
    assert_eq!(
        eval(
            &mut ev,
            "(progn
               (setq tgr-a (get-buffer-create \"tgr-a\") tgr-b (get-buffer-create \"tgr-b\"))
               (let* ((first (save-current-buffer
                               (set-buffer tgr-a)
                               (make-thread (lambda () (thread-yield) (buffer-name)) nil t)))
                      (second (save-current-buffer
                               (set-buffer tgr-b)
                               (make-thread (lambda () (thread-yield) (buffer-name))))))
                 (thread-yield)
                 (list (kill-buffer tgr-a) (buffer-live-p tgr-a)
                       (thread-join first) (thread-join second))))"
        ),
        "(nil t \"tgr-a\" \"tgr-b\")"
    );
}

/// Regression for GNU `post_acquire_global_lock` (`src/thread.c:129-132`) on
/// parallel owners: when Main kills a parked parallel owner's current buffer
/// (both `'silently` and default `nil` -> `thread-buffer-killed`), reattaching
/// the parallel owner must move it off the killed buffer onto the live
/// replacement buffer before `resume_owner`, while preserving dynamic bindings
/// and retiring dead buffer-local `let` bindings cleanly.
#[test]
fn parallel_owner_parked_in_killed_buffer_moves_to_live_buffer() {
    let mut ev = green();

    // Subcase A: `silently` disposition with dynamic + buffer-local bindings.
    assert_eq!(
        eval(
            &mut ev,
            r#"(eval
                '(progn
                   (defvar par-kill-dyn 'global-dyn)
                   (defvar par-kill-blv 'default-blv)
                   (let* ((b1 (get-buffer-create "*par-kill-b1*"))
                          (b2 (get-buffer-create "*par-kill-b2*"))
                          (m (make-mutex))
                          (c (make-condition-variable m))
                          (ready nil)
                          (go nil))
                     (save-current-buffer
                       (set-buffer b1)
                       (make-local-variable 'par-kill-blv)
                       (setq par-kill-blv 'b1-init))
                     (save-current-buffer
                       (set-buffer b2)
                       (make-local-variable 'par-kill-blv)
                       (setq par-kill-blv 'b2-init))
                     (let ((th (save-current-buffer
                                 (set-buffer b1)
                                 (neomacs-make-parallel-thread
                                  (lambda ()
                                    (let ((par-kill-dyn 'worker-dyn)
                                          (par-kill-blv 'worker-blv))
                                      (mutex-lock m)
                                      (unwind-protect
                                          (progn
                                            (setq ready t)
                                            (while (null go)
                                              (condition-wait c)))
                                        (mutex-unlock m))
                                      (list (eq (current-buffer) b1)
                                            (buffer-live-p (current-buffer))
                                            (stringp (buffer-name (current-buffer)))
                                            par-kill-dyn)))
                                  "par-kill-silent" 'silently))))
                       (while (null ready) (thread-yield))
                       (save-current-buffer
                         (set-buffer b2)
                         (let ((killed (kill-buffer b1)))
                           (mutex-lock m)
                           (unwind-protect
                               (progn
                                 (setq go t)
                                 (condition-notify c))
                             (mutex-unlock m))
                           (let ((res (thread-join th)))
                             (list (neomacs-thread-parallel-p th)
                                   killed
                                   (buffer-live-p b1)
                                   res
                                   (buffer-local-value 'par-kill-blv b2))))))))
                t)"#,
        ),
        "(t t nil (nil t t worker-dyn) b2-init)"
    );

    // Subcase B: default `nil` disposition -> `thread-buffer-killed` caught
    // on a live replacement buffer (matches GNU Emacs 31.1).
    assert_eq!(
        eval(
            &mut ev,
            r#"(eval
                '(let* ((buffer (get-buffer-create "*par-kill-default*"))
                        (mutex (make-mutex))
                        (condition (make-condition-variable mutex))
                        (waiting nil)
                        (go nil)
                        (worker
                         (save-current-buffer
                           (set-buffer buffer)
                           (neomacs-make-parallel-thread
                            (lambda ()
                              (mutex-lock mutex)
                              (unwind-protect
                                  (progn
                                    (setq waiting t)
                                    (condition-case err
                                        (progn
                                          (while (null go)
                                            (condition-wait condition))
                                          'not-signalled)
                                      (error (list 'signalled err
                                                   (eq (current-buffer) buffer)
                                                   (buffer-live-p (current-buffer))))))
                                (mutex-unlock mutex)))
                            "par-kill-default"))))
                   (while (null waiting) (thread-yield))
                   (let ((killed (kill-buffer buffer)))
                     (mutex-lock mutex)
                     (unwind-protect
                         (progn
                           (setq go t)
                           (condition-notify condition))
                       (mutex-unlock mutex))
                     (list (neomacs-thread-parallel-p worker)
                           killed
                           (buffer-live-p buffer)
                           (condition-case e (thread-join worker)
                             (error (list 'join-raised (car e))))
                           (thread-join worker))))
                t)"#,
        ),
        "(t t nil (join-raised thread-buffer-killed) (signalled (thread-buffer-killed) nil t))"
    );
}

/// Regression for Direction 2: an unseated parallel owner calling `kill-buffer`
/// must still honor `green_buffer_held` (`buffer-disposition = t`) and
/// `green_before_buffer_killed` (`silently` / `thread-buffer-killed` moving
/// parked peers onto a live replacement buffer), matching GNU Emacs 31.1.
#[test]
fn parallel_owner_kill_buffer_honors_peer_buffer_disposition() {
    let mut ev = green();
    assert_eq!(
        eval(
            &mut ev,
            r#"(eval
                '(let* ((kept (get-buffer-create "*par-d2-kept*"))
                        (quiet (get-buffer-create "*par-d2-quiet*"))
                        (m (make-mutex))
                        (c (make-condition-variable m))
                        (ready 0)
                        (go nil)
                        (keeper (save-current-buffer
                                  (set-buffer kept)
                                  (neomacs-make-parallel-thread
                                   (lambda ()
                                     (mutex-lock m)
                                     (unwind-protect
                                         (progn
                                           (setq ready (1+ ready))
                                           (while (null go) (condition-wait c)))
                                       (mutex-unlock m))
                                     (list (buffer-name)
                                           (buffer-live-p (current-buffer))))
                                   "par-d2-keeper" t)))
                        (hider (save-current-buffer
                                 (set-buffer quiet)
                                 (neomacs-make-parallel-thread
                                  (lambda ()
                                    (mutex-lock m)
                                    (unwind-protect
                                        (progn
                                          (setq ready (1+ ready))
                                          (while (null go) (condition-wait c)))
                                      (mutex-unlock m))
                                    (list (eq (current-buffer) quiet)
                                          (buffer-live-p (current-buffer))))
                                  "par-d2-hider" 'silently))))
                   (while (< ready 2) (thread-yield))
                   (let* ((killer (neomacs-make-parallel-thread
                                   (lambda ()
                                     (let ((r1 (kill-buffer kept))
                                           (r2 (kill-buffer quiet)))
                                       (mutex-lock m)
                                       (unwind-protect
                                           (progn
                                             (setq go t)
                                             (condition-notify c t))
                                         (mutex-unlock m))
                                       (list r1 (buffer-live-p kept)
                                             r2 (buffer-live-p quiet))))
                                   "par-d2-killer"))
                          (kr (thread-join killer)))
                     (list (neomacs-thread-parallel-p keeper)
                           (neomacs-thread-parallel-p hider)
                           (neomacs-thread-parallel-p killer)
                           kr
                           (thread-join keeper)
                           (thread-join hider))))
                t)"#,
        ),
        "(t t t (nil t t nil) (\"*par-d2-kept*\" t) (nil t))"
    );
}
