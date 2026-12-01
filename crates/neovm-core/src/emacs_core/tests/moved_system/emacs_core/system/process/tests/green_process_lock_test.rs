//! GNU process thread locking under the Green runtime.
//!
//! GNU locks a subprocess's descriptors to the thread that created it, an
//! accepted client's to the server's thread, and any process's to the thread
//! named by `set-process-thread` (`set_proc_thread`, src/process.c:1482, :2272,
//! :5137-5151).  Each thread's select masks leave out descriptors locked to
//! another thread (:585-676), so that thread neither wakes for nor reads the
//! output.  Status changes are not locked (`status_notify`, :7873).  A dying
//! thread unlocks its processes (:969-989).
//!
//! Each expected value is the pinned GNU 31.1 oracle's output for the same
//! form (`emacs -Q --batch`, threads build); the oracle rows live in
//! neovm-oracle-tests `process/thread_lock_semantics.rs`.

use neovm_eval::emacs_core::eval::Context;
use neovm_eval::emacs_core::print::print_value;
use neovm_value::value::Value;

fn green_context() -> Context {
    crate::test_utils::init_test_tracing();
    #[cfg(feature = "jit")]
    neovm_eval::emacs_core::jit::force_jit_off_for_test(true);
    // The rows use subr.el (`dotimes`, `string-prefix-p`): the runtime-startup
    // image, with Green selected before any thread is admitted.
    let mut context = crate::test_utils::runtime_startup_context();
    context.set_green_threading_mode_at_construction_for_test();
    context
}

/// Evaluate FORM lexically (the rows' closures capture `let` variables) and
/// print its value, or the signal.
fn eval_lexical(context: &mut Context, form: &str) -> String {
    let source = format!(
        "(progn
           (defun plock-who (main) (if (eq (current-thread) main) 'main 'worker))
           (eval '{form} t))"
    );
    match context.eval_str(&source) {
        Ok(value) => print_value(&value),
        Err(neovm_value::error::EvalError::Signal { symbol, data, .. }) => format!(
            "ERR {} {}",
            neovm_value::intern::resolve_sym(symbol),
            print_value(&Value::list(data))
        ),
        Err(error) => format!("ERR {error:?}"),
    }
}

/// A main-locked subprocess: a waiting worker neither reads it nor runs its
/// filter; main reads it afterwards.
#[test]
fn main_locked_subprocess_output_waits_for_main() {
    let mut ev = green_context();
    assert_eq!(
        eval_lexical(
            &mut ev,
            r#" (let* ((main (current-thread)) (who nil) p)
   (unwind-protect
       (progn
         (setq p (make-process :name "plock-a" :command '("cat") :connection-type 'pipe
                               :filter (lambda (_p s) (push (list (plock-who main) s) who))))
         (let ((in-worker
                (thread-join
                 (make-thread
                  (lambda ()
                    (process-send-string p "hi\n")
                    (dotimes (_ 5) (accept-process-output nil 0.1))
                    (copy-sequence who))))))
           (let ((i 0)) (while (and (null who) (< i 100)) (accept-process-output p 0.1) (setq i (1+ i))))
           (list (eq (process-thread p) main) in-worker who)))
     (when p (delete-process p))))"#,
        ),
        "(t nil ((main \"hi\n\")))",
    );
}

/// Naming a process locked to another thread signals GNU's error with the
/// thread's name; the locking thread's death unlocks the process.
#[test]
fn naming_a_process_locked_elsewhere_signals_and_thread_death_unlocks() {
    let mut ev = green_context();
    assert_eq!(
        eval_lexical(
            &mut ev,
            r#" (let* ((p nil) (done nil) owner)
   (unwind-protect
       (progn
         (setq p (make-process :name "plock-b" :command '("cat") :connection-type 'pipe))
         (let ((from-worker
                (thread-join
                 (make-thread (lambda ()
                                (condition-case e (progn (accept-process-output p 0) 'no-error)
                                  (error (list (car e)
                                               (string-prefix-p
                                                "Attempt to accept output from process plock-b locked to thread "
                                                (cadr e))))))))))
           (setq owner (make-thread (lambda () (while (not done) (sleep-for 0.01))) "plock-owner"))
           (let ((set-ret (eq (set-process-thread p owner) owner))
                 (from-main (condition-case e (progn (accept-process-output p 0) 'no-error)
                              (error e))))
             (setq done t)
             (thread-join owner)
             (list from-worker set-ret from-main (process-thread p)))))
     (when p (delete-process p))))"#,
        ),
        "((error t) t (error \"Attempt to accept output from process plock-b locked to thread plock-owner\") nil)",
    );
}

/// `set-process-thread` nil unlocks: a waiting worker runs the filter.
#[test]
fn set_process_thread_nil_unlocks_for_a_waiting_worker() {
    let mut ev = green_context();
    assert_eq!(
        eval_lexical(
            &mut ev,
            r#" (let* ((main (current-thread)) (who nil) p)
   (unwind-protect
       (progn
         (setq p (make-process :name "plock-c" :command '("cat") :connection-type 'pipe
                               :filter (lambda (_p _s) (push (plock-who main) who))))
         (let ((ret (set-process-thread p nil)))
           (list ret (process-thread p)
                 (thread-join
                  (make-thread
                   (lambda ()
                     (process-send-string p "hi\n")
                     (let ((i 0)) (while (and (null who) (< i 100))
                                    (accept-process-output nil 0.1) (setq i (1+ i))))
                     (copy-sequence who)))))))
     (when p (delete-process p))))"#,
        ),
        "(nil nil (worker))",
    );
}

/// emacsclient shape: a server on main, a client that connects and sends
/// while a worker waits.  The worker accepts, but the client's filter runs on
/// main; the client's `process-thread` names the accepting worker until that
/// worker dies.
#[test]
fn emacsclient_shape_server_client_filter_runs_on_main() {
    let mut ev = green_context();
    assert_eq!(
        eval_lexical(
            &mut ev,
            r#" (let* ((main (current-thread)) (who nil) (clients nil) srv cli)
   (unwind-protect
       (progn
         (setq srv (make-network-process
                    :name "plock-srv" :server t :service t :host 'local :family 'ipv4
                    :log (lambda (_s c _m) (push c clients))
                    :filter (lambda (_p s) (push (list (plock-who main) s) who))))
         (setq cli (make-network-process :name "plock-cli" :host 'local :family 'ipv4
                                         :service (process-contact srv :service)))
         (process-send-string cli "x\n")
         (let ((in-worker
                (thread-join
                 (make-thread
                  (lambda ()
                    (let ((i 0)) (while (< i 10) (accept-process-output nil 0.05) (setq i (1+ i))))
                    (list (copy-sequence who)
                          (mapcar (lambda (c) (eq (process-thread c) (current-thread))) clients)))))))
           (let ((i 0)) (while (and (null who) (< i 100)) (accept-process-output nil 0.1) (setq i (1+ i))))
           (list in-worker who (mapcar #'process-thread clients))))
     (when cli (delete-process cli))
     (when srv (delete-process srv))))"#,
        ),
        "((nil (t)) ((main \"x\n\")) (nil))",
    );
}

/// Exit status, the sentinel, and the output left in the pipe of a
/// main-locked subprocess reach a waiting worker (`status_notify` is not
/// locked).
#[test]
fn sentinel_and_exit_status_reach_a_waiting_worker() {
    let mut ev = green_context();
    assert_eq!(
        eval_lexical(
            &mut ev,
            r#" (let* ((main (current-thread)) (ev nil) p)
   (setq p (make-process :name "plock-e" :command '("sh" "-c" "printf out; exit 3")
                         :connection-type 'pipe
                         :filter (lambda (_p s) (push (list 'filter (plock-who main) s) ev))
                         :sentinel (lambda (_p m) (push (list 'sentinel (plock-who main) m) ev))))
   (let ((in-worker
          (thread-join
           (make-thread
            (lambda ()
              (let ((i 0)) (while (and (not (assq 'sentinel ev)) (< i 100))
                             (accept-process-output nil 0.1) (setq i (1+ i))))
              (reverse ev))))))
     (list in-worker (process-status p) (process-exit-status p))))"#,
        ),
        "(((filter worker \"out\") (sentinel worker \"exited abnormally with code 3\n\")) exit 3)",
    );
}

/// A network connection made on main is not read-locked: a waiting worker runs
/// its filter although `process-thread` names main.
#[test]
fn network_connection_from_main_is_not_read_locked() {
    let mut ev = green_context();
    assert_eq!(
        eval_lexical(
            &mut ev,
            r#" (let* ((main (current-thread)) (who nil) srv cli)
   (unwind-protect
       (progn
         (setq srv (make-network-process :name "plock-srv6" :server t :service t :host 'local
                                         :family 'ipv4
                                         :filter (lambda (p _s) (process-send-string p "pong\n"))))
         (set-process-thread srv nil)
         (setq cli (make-network-process :name "plock-cli6" :host 'local :family 'ipv4
                                         :service (process-contact srv :service)
                                         :filter (lambda (_p _s) (push (plock-who main) who))))
         (list (eq (process-thread cli) main)
               (thread-join
                (make-thread
                 (lambda ()
                   (process-send-string cli "ping\n")
                   (let ((i 0)) (while (and (null who) (< i 100))
                                  (accept-process-output nil 0.1) (setq i (1+ i))))
                   (copy-sequence who))))))
     (when cli (delete-process cli))
     (when srv (delete-process srv))))"#,
        ),
        "(t (worker))",
    );
}

/// Ready output of a main-locked subprocess must not spin a worker's wait.
/// One level-triggered poller serves every Green owner, so the readiness can
/// reach the worker; the wait withholds the descriptor from the poller until
/// a wait the lock admits begins.  Without that, each of the worker's waits
/// returns from the poller at once for the second it lasts: the CPU time of
/// that second approaches the wall time.  GNU's worker select mask leaves the
/// descriptor out, so the worker sleeps.
#[test]
fn unread_locked_output_does_not_spin_a_waiting_worker() {
    let mut ev = green_context();
    assert_eq!(
        eval_lexical(
            &mut ev,
            r#"(let* ((who nil) p)
  (unwind-protect
      (progn
        (setq p (make-process :name "plock-spin" :command '("cat") :connection-type 'pipe
                              :filter (lambda (_p _s) (push 'read who))))
        (let ((cpu
               (thread-join
                (make-thread
                 (lambda ()
                   (process-send-string p "unread\n")
                   ;; Let cat echo before the measured second starts.
                   (accept-process-output nil 0.2)
                   (let ((start (float-time (get-internal-run-time))))
                     (dotimes (_ 4) (accept-process-output nil 0.25))
                     (- (float-time (get-internal-run-time)) start)))))))
          (list (< cpu 0.5) who
                (progn (let ((i 0)) (while (and (null who) (< i 100))
                                      (accept-process-output p 0.1) (setq i (1+ i))))
                       who))))
    (when p (delete-process p))))"#,
        ),
        "(t nil (read))",
    );
}

/// A read withheld by a worker's wait goes back into the poller when the
/// locking thread waits again: main's blocking wait then wakes for output
/// that arrives after it blocked, rather than at its deadline.
#[test]
fn withheld_read_is_rearmed_when_the_locking_thread_waits() {
    let mut ev = green_context();
    assert_eq!(
        eval_lexical(
            &mut ev,
            r#"(let* ((got nil) p)
  (unwind-protect
      (progn
        (setq p (make-process :name "plock-rearm"
                              :command '("sh" "-c" "while read l; do sleep 0.3; echo $l; done")
                              :connection-type 'pipe
                              :filter (lambda (_p s) (setq got (concat got s)))))
        ;; The worker sees the first line ready and leaves it unread.
        (thread-join
         (make-thread
          (lambda ()
            (process-send-string p "one\n")
            (dotimes (_ 8) (accept-process-output nil 0.1)))))
        (let ((i 0)) (while (and (null got) (< i 100)) (accept-process-output p 0.1) (setq i (1+ i))))
        (let ((first got) (start (float-time)))
          (setq got nil)
          (process-send-string p "two\n")
          ;; JUST-THIS-ONE an integer: no timers, so no 100 ms wait cap
          ;; hides a descriptor that stayed out of the poller.
          (accept-process-output p 5 nil 1)
          (list first got (< (- (float-time) start) 2))))
    (when p (delete-process p))))"#,
        ),
        "(\"one\n\" \"two\n\" t)",
    );
}
