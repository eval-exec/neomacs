//! Oracle parity tests for process thread locking.
//!
//! GNU locks a subprocess's descriptors to the thread that created it, an
//! accepted client's to the server's thread, and any process's to the thread
//! named by `set-process-thread` (`set_proc_thread`, src/process.c:1482,
//! :2272, :5137-5151).  A thread's select masks leave out descriptors locked
//! to another thread (:585-676), so that thread neither wakes for nor reads
//! the output.  `accept-process-output` naming a process locked elsewhere
//! signals (:4895-4911).  Status changes are not locked (`status_notify`,
//! :7873).  A dying thread unlocks its processes (:969-989).

use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

const PLOCK_WHO: &str = "(defun plock-who (main) (if (eq (current-thread) main) 'main 'worker))";

fn with_plock_who(form: &str) -> String {
    format!("(progn {PLOCK_WHO} {form})")
}

/// A main-locked subprocess: a waiting worker neither reads it nor runs its
/// filter; main reads it afterwards.
#[test]
fn process_lock_main_locked_subprocess_output_waits_for_main() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""OK (t nil ((main \"hi\\n\")))""#]];
    crate::common::assert_oracle_parity_expect(
        &with_plock_who(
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
        expect,
    );
}

/// Naming a process locked to another thread signals with the thread's name
/// (or its printed form); the locking thread's death unlocks the process.
#[test]
fn process_lock_naming_a_process_locked_elsewhere_signals_and_thread_death_unlocks() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[
        r#""OK ((error t) t (error \"Attempt to accept output from process plock-b locked to thread plock-owner\") nil)""#
    ]];
    crate::common::assert_oracle_parity_expect(
        &with_plock_who(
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
        expect,
    );
}

/// `set-process-thread` nil unlocks: a waiting worker runs the filter.
#[test]
fn process_lock_set_process_thread_nil_unlocks_for_a_waiting_worker() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""OK (nil nil (worker))""#]];
    crate::common::assert_oracle_parity_expect(
        &with_plock_who(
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
        expect,
    );
}

/// emacsclient shape: a server on main, a client that connects and sends
/// while a worker waits.  The worker accepts, but the client's filter runs on
/// main; the client's `process-thread` names the accepting worker until that
/// worker dies.
#[test]
fn process_lock_emacsclient_shape_server_client_filter_runs_on_main() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""OK ((nil (t)) ((main \"x\\n\")) (nil))""#]];
    crate::common::assert_oracle_parity_expect(
        &with_plock_who(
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
        expect,
    );
}

/// Exit status, the sentinel, and the output left in the pipe of a
/// main-locked subprocess reach a waiting worker (`status_notify` is not
/// locked).
#[test]
fn process_lock_sentinel_and_exit_status_reach_a_waiting_worker() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[
        r#""OK (((filter worker \"out\") (sentinel worker \"exited abnormally with code 3\\n\")) exit 3)""#
    ]];
    crate::common::assert_oracle_parity_expect(
        &with_plock_who(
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
        expect,
    );
}

/// A network connection made on main is not read-locked: a waiting worker runs
/// its filter although `process-thread` names main.
#[test]
fn process_lock_network_connection_from_main_is_not_read_locked() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""OK (t (worker))""#]];
    crate::common::assert_oracle_parity_expect(
        &with_plock_who(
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
        expect,
    );
}
