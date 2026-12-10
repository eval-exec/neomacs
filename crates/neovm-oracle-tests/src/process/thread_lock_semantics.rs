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

/// One stopper for every SIGSTOP row in this file and in
/// `green_process_lock_test.rs`. The shell prints `READY`, blocks in `read`
/// until the test writes `go\n`, then runs `kill -STOP $$` only if `read`
/// succeeded.
fn gated_sigstop_shell() -> &'static str {
    neomacs_test_env::gated_sigstop::shell()
}

fn with_gated_sigstop(form: &str) -> String {
    with_plock_who(&form.replace("GATED_SIGSTOP_SHELL", gated_sigstop_shell()))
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

/// P2b Row 4(d) GNU VERIFY: transferring a live subprocess to a waiting worker
/// via `set-process-thread` lets that worker read the output and run the filter;
/// when the worker exits, `process-thread` becomes `nil`.
#[test]
fn process_lock_set_process_thread_transfers_to_waiting_worker() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""OK (t nil ((worker \"xfer\\n\")))""#]];
    crate::common::assert_oracle_parity_expect(
        &with_plock_who(
            r#"(let* ((main (current-thread)) (got nil) (ready nil) p w)
   (unwind-protect
       (progn
         (setq p (make-process :name "plock-4d" :command '("cat") :connection-type 'pipe
                               :filter (lambda (_p s) (push (list (plock-who main) s) got))))
         (setq w (make-thread
                  (lambda ()
                    (setq ready t)
                    (let ((i 0))
                      (while (and (null got) (< i 100))
                        (accept-process-output nil 0.05)
                        (setq i (1+ i))))
                    (copy-sequence got))
                  "plock-4d-worker"))
         (while (null ready) (thread-yield))
         (let ((ret (eq (set-process-thread p w) w)))
           (process-send-string p "xfer\n")
           (let ((res (thread-join w)))
             (list ret (process-thread p) res))))
     (when p (delete-process p))))"#,
        ),
        expect,
    );
}

/// P2b Row 4(e) GNU VERIFY: when the thread locking a subprocess dies, the
/// subprocess is unlocked and a waiting sibling thread receives its output and
/// runs the filter (strictly on `reader`, not `owner`).
#[test]
fn process_lock_dying_thread_unlocks_for_waiting_sibling() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""OK (nil nil ((t \"after-die\\n\")))""#]];
    crate::common::assert_oracle_parity_expect(
        &with_plock_who(
            r#"(let* ((got nil) (m (make-mutex)) (owner-ready nil) (ready nil) p owner reader)
   (unwind-protect
       (progn
         (mutex-lock m)
         (setq p (make-process :name "plock-4e" :command '("cat") :connection-type 'pipe
                               :filter (lambda (_p s)
                                         (push (list (eq (current-thread) reader) s) got))))
         (setq owner (make-thread
                      (lambda ()
                        (setq owner-ready t)
                        (mutex-lock m)
                        (mutex-unlock m))
                      "plock-4e-owner"))
         (while (null owner-ready) (thread-yield))
         (set-process-thread p owner)
         (setq reader (make-thread
                       (lambda ()
                         (setq ready t)
                         (let ((i 0))
                           (while (and (null got) (< i 100))
                             (accept-process-output nil 0.05)
                             (setq i (1+ i))))
                         (copy-sequence got))
                       "plock-4e-reader"))
         (while (null ready) (thread-yield))
         (process-send-string p "after-die\n")
         (sleep-for 0.05)
         (let ((before-death (copy-sequence got)))
           (mutex-unlock m)
           (thread-join owner)
           (let ((res (thread-join reader)))
             (list before-death (process-thread p) res))))
     (when p (delete-process p))))"#,
        ),
        expect,
    );
}

/// Ruling 3 (`#21928`, GNU `src/process.c:4896-4965, 5605-5612, 5868-5870`):
/// `(accept-process-output p 2 nil t)` with `just-this-one = t` on an unlocked
/// live process while a sibling thread is already parked in
/// `(accept-process-output nil 2)` MUST bypass the sibling's `waiting_thread`
/// claim and return `t` promptly (never timing out with `nil`), with the filter
/// running on one of the two waiting threads (`ta` or `tb`, never Main).
#[test]
fn process_lock_just_this_one_unlocked_with_sibling_waiter() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""OK (t t \"hello\\n\")""#]];
    crate::common::assert_oracle_parity_expect(
        &with_plock_who(
            r#"(let* ((log nil)
         (p (make-process
             :name "plock-r3" :command '("cat") :connection-type 'pipe
             :filter (lambda (_p s) (push (cons (thread-name (current-thread)) s) log))))
         (tb-ready nil)
         (ta-ready nil)
         tb ta)
   (unwind-protect
       (progn
         (set-process-thread p nil)
         (setq tb (make-thread
                   (lambda ()
                     (setq tb-ready t)
                     (accept-process-output nil 2))
                   "tb"))
         (while (null tb-ready) (thread-yield))
         (sleep-for 0.05)
         (setq ta (make-thread
                   (lambda ()
                     (setq ta-ready t)
                     (accept-process-output p 2 nil t))
                   "ta"))
         (while (null ta-ready) (thread-yield))
         (sleep-for 0.05)
         (process-send-string p "hello\n")
         (let ((a (thread-join ta)))
           (delete-process p)
           (setq p nil)
           (thread-join tb)
           (list a
                 (not (null (member (caar log) '("ta" "tb"))))
                 (cdar log))))
     (when p (delete-process p))))"#,
        ),
        expect,
    );
}

/// Ruling 4 (`#21928`, GNU `src/process.c:588-608, 6173`):
/// When a worker parks first in `(accept-process-output nil 3)` on an unlocked
/// process and Main subsequently runs `(sleep-for 0.35)`, `compute_input_wait_mask`
/// excludes `p` from Main's wait because `p->waiting_thread == worker`; the
/// filter MUST run on the claiming worker and return `t`, NOT on Main.
#[test]
fn process_lock_waiting_thread_gates_filter_thread_over_main_sleep() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""OK (t ((\"worker-P\" . \"hi\\n\")))""#]];
    crate::common::assert_oracle_parity_expect(
        &with_plock_who(
            r#"(let* ((filter-threads nil)
         (p (make-process
             :name "plock-r4" :command '("cat") :connection-type 'pipe
             :filter (lambda (_p s)
                       (push (cons (thread-name (current-thread)) s)
                             filter-threads))))
         (p-ready nil)
         (p-res nil)
         worker)
   (unwind-protect
       (progn
         (set-process-thread p nil)
         (setq worker (make-thread
                       (lambda ()
                         (setq p-ready t)
                         (setq p-res (accept-process-output nil 3)))
                       "worker-P"))
         (while (null p-ready) (thread-yield))
         (sleep-for 0.05)
         (process-send-string p "hi\n")
         (sleep-for 0.25)
         (thread-join worker)
         (list p-res filter-threads))
     (when p (delete-process p))))"#,
        ),
        expect,
    );
}

/// Ruling 11 (`#21928`): Byte-compiled equivalent of 4d (`set-process-thread`
/// transfer wakes waiting worker and runs filter on target).
#[test]
fn process_lock_set_process_thread_transfers_to_waiting_worker_byte_compiled() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""OK (t nil ((t \"handoff-bc\\n\")))""#]];
    crate::common::assert_oracle_parity_expect(
        &with_plock_who(
            r#"(progn
   (setq plock-4dbc-got nil plock-4dbc-ready nil plock-4dbc-p nil plock-4dbc-worker nil)
   (unwind-protect
       (progn
         (setq plock-4dbc-p (make-process :name "plock-4d-bc" :command '("cat") :connection-type 'pipe
                                          :filter (lambda (_p s)
                                                    (push (list (eq (current-thread) plock-4dbc-worker) s)
                                                          plock-4dbc-got))))
         (setq plock-4dbc-worker
               (make-thread
                (byte-compile
                 (lambda ()
                   (setq plock-4dbc-ready t)
                   (let ((i 0))
                     (while (and (null plock-4dbc-got) (< i 100))
                       (accept-process-output nil 0.05)
                       (setq i (1+ i))))
                   (copy-sequence plock-4dbc-got)))
                "plock-4d-bc-worker"))
         (while (null plock-4dbc-ready) (thread-yield))
         (let ((ret (eq (set-process-thread plock-4dbc-p plock-4dbc-worker) plock-4dbc-worker)))
           (process-send-string plock-4dbc-p "handoff-bc\n")
           (let ((res (thread-join plock-4dbc-worker)))
             (list ret (process-thread plock-4dbc-p) res))))
     (when plock-4dbc-p (delete-process plock-4dbc-p))))"#,
        ),
        expect,
    );
}

/// Ruling 11 (`#21928`): Byte-compiled equivalent of 4e (dying thread unlocks
/// locked process for waiting sibling).
#[test]
fn process_lock_dying_thread_unlocks_for_waiting_sibling_byte_compiled() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""OK (nil nil ((t \"after-die-bc\\n\")))""#]];
    crate::common::assert_oracle_parity_expect(
        &with_plock_who(
            r#"(progn
   (setq plock-4ebc-got nil plock-4ebc-m (make-mutex)
         plock-4ebc-owner-ready nil plock-4ebc-ready nil
         plock-4ebc-p nil plock-4ebc-owner nil plock-4ebc-reader nil)
   (unwind-protect
       (progn
         (mutex-lock plock-4ebc-m)
         (setq plock-4ebc-p (make-process :name "plock-4e-bc" :command '("cat") :connection-type 'pipe
                                          :filter (lambda (_p s)
                                                    (push (list (eq (current-thread) plock-4ebc-reader) s)
                                                          plock-4ebc-got))))
         (setq plock-4ebc-owner
               (make-thread
                (byte-compile
                 (lambda ()
                   (setq plock-4ebc-owner-ready t)
                   (mutex-lock plock-4ebc-m)
                   (mutex-unlock plock-4ebc-m)))
                "plock-4e-bc-owner"))
         (while (null plock-4ebc-owner-ready) (thread-yield))
         (set-process-thread plock-4ebc-p plock-4ebc-owner)
         (setq plock-4ebc-reader
               (make-thread
                (byte-compile
                 (lambda ()
                   (setq plock-4ebc-ready t)
                   (let ((i 0))
                     (while (and (null plock-4ebc-got) (< i 100))
                       (accept-process-output nil 0.05)
                       (setq i (1+ i))))
                   (copy-sequence plock-4ebc-got)))
                "plock-4e-bc-reader"))
         (while (null plock-4ebc-ready) (thread-yield))
         (process-send-string plock-4ebc-p "after-die-bc\n")
         (sleep-for 0.05)
         (let ((before-death (copy-sequence plock-4ebc-got)))
           (mutex-unlock plock-4ebc-m)
           (thread-join plock-4ebc-owner)
           (let ((res (thread-join plock-4ebc-reader)))
             (list before-death (process-thread plock-4ebc-p) res))))
     (when plock-4ebc-p (delete-process plock-4ebc-p))))"#,
        ),
        expect,
    );
}

/// D2 (`#21990` / `#22033`, GNU `src/process.c:7873-7940`):
/// When a process locked to a thread X that stays outside select writes stdout
/// and exits, GNU `status_notify` runs unmasked on Main: it drains the
/// remaining stdout through the filter on Main AND runs the sentinel on Main.
#[test]
fn process_lock_exiting_locked_process_drains_output_on_main_status_notify() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect =
        expect_test::expect![[r#""OK (exit ((t . \"locked-stdout\")) ((t . \"finished\\n\")))""#]];
    crate::common::assert_oracle_parity_expect(
        &with_plock_who(
            r#"(progn
   (setq plock-d2-m (make-mutex "plock-d2-m")
         plock-d2-x-parked nil
         plock-d2-filter nil
         plock-d2-sentinel nil
         plock-d2-p nil
         plock-d2-x nil)
   (mutex-lock plock-d2-m)
   (unwind-protect
       (progn
         (setq plock-d2-x
               (make-thread
                (lambda ()
                  (setq plock-d2-x-parked t)
                  (mutex-lock plock-d2-m)
                  (mutex-unlock plock-d2-m))
                "plock-d2-x"))
         (while (null plock-d2-x-parked) (thread-yield))
         (setq plock-d2-p
               (make-process
                :name "plock-d2-exit"
                :command '("/bin/sh" "-c" "printf locked-stdout; sleep 0.08; exit 0")
                :connection-type 'pipe
                :filter (lambda (_p s)
                          (push (cons (eq (current-thread) main-thread) s)
                                plock-d2-filter))
                :sentinel (lambda (_p ev)
                            (push (cons (eq (current-thread) main-thread) ev)
                                  plock-d2-sentinel))))
         (set-process-thread plock-d2-p plock-d2-x)
         (let ((t0 (float-time)))
           (while (and (eq (process-status plock-d2-p) 'run)
                       (< (- (float-time) t0) 2.5))
             (accept-process-output nil 0.2)))
         (list (process-status plock-d2-p) plock-d2-filter plock-d2-sentinel))
     (mutex-unlock plock-d2-m)
     (when plock-d2-x (thread-join plock-d2-x))
     (when plock-d2-p (delete-process plock-d2-p))))"#,
        ),
        expect,
    );
}

/// D4 / MEDIUM-P (`#22312`, GNU `src/process.c:5265-5267, 5372, 682-692`):
/// Every `wait_reading_process_output` unwind — including a nested wait inside
/// a process filter — calls `clear_waiting_thread_info()`, clearing ALL of the
/// thread's `waiting_thread` claims (including claims from an enclosing outer
/// wait). Therefore, if thread `T`'s filter exits a nested JTO wait on `q` and
/// then blocks in `(mutex-lock mx)` held by sibling `S`, `S`'s non-JTO
/// `(accept-process-output p ...)` MUST be able to read `"chunk2\n"`, unlock
/// `mx`, and let both threads finish without deadlock.
#[test]
fn process_lock_nested_wait_exit_clears_outer_claims_for_sibling() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[
        r#""OK ((s-done 2) t-done ((\"T\" . \"chunk1\\n\") (\"S\" . \"chunk2\\n\")))""#
    ]];
    crate::common::assert_oracle_parity_expect(
        &with_plock_who(
            r#"(progn
   (setq plock-d4-mx (make-mutex "plock-d4-mx")
         plock-d4-p-log nil
         plock-d4-s-locked nil
         plock-d4-t-ready nil
         plock-d4-t-post-nested nil
         plock-d4-nested-ran nil
         plock-d4-s-res nil
         plock-d4-t-res nil
         plock-d4-p nil
         plock-d4-q nil
         plock-d4-s nil
         plock-d4-t nil)
   (unwind-protect
       (progn
         (setq plock-d4-q (make-process
                           :name "plock-d4-q"
                           :command '("cat")
                           :connection-type 'pipe
                           :filter (lambda (_p _s) nil)))
         (setq plock-d4-p (make-process
                           :name "plock-d4-p"
                           :command '("cat")
                           :connection-type 'pipe
                           :filter (lambda (proc s)
                                     (push (cons (thread-name (current-thread)) s) plock-d4-p-log)
                                     (when (and (null plock-d4-nested-ran)
                                                (string-match-p "chunk1" s))
                                       (setq plock-d4-nested-ran t)
                                       (process-send-string proc "chunk2\n")
                                       ;; Nested JTO wait: on unwind GNU runs
                                       ;; `clear_waiting_thread_info()`, dropping
                                       ;; T's outer claim on `plock-d4-p`.
                                       (accept-process-output plock-d4-q 0.1 nil t)
                                       (setq plock-d4-t-post-nested t)
                                       (mutex-lock plock-d4-mx)
                                       (mutex-unlock plock-d4-mx)))))
         (set-process-thread plock-d4-p nil)
         (set-process-thread plock-d4-q nil)
         (setq plock-d4-s
               (make-thread
                (lambda ()
                  (mutex-lock plock-d4-mx)
                  (unwind-protect
                      (progn
                        (setq plock-d4-s-locked t)
                        (while (null plock-d4-t-post-nested) (thread-yield))
                        (let ((i 0))
                          (while (and (< (length plock-d4-p-log) 2) (< i 20))
                            (accept-process-output plock-d4-p 0.05)
                            (setq i (1+ i))))
                        (setq plock-d4-s-res
                              (list (if (= (length plock-d4-p-log) 2) 's-done 's-timeout)
                                    (length plock-d4-p-log))))
                    (mutex-unlock plock-d4-mx)))
                "S"))
         (while (null plock-d4-s-locked) (thread-yield))
         (setq plock-d4-t
               (make-thread
                (lambda ()
                  (setq plock-d4-t-ready t)
                  (let ((i 0))
                    (while (and (< (length plock-d4-p-log) 2) (< i 40))
                      (accept-process-output nil 0.1)
                      (setq i (1+ i))))
                  (setq plock-d4-t-res 't-done))
                "T"))
         (while (null plock-d4-t-ready) (thread-yield))
         (sleep-for 0.05)
         (process-send-string plock-d4-p "chunk1\n")
         (thread-join plock-d4-s)
         (thread-join plock-d4-t)
         (list plock-d4-s-res plock-d4-t-res (nreverse plock-d4-p-log)))
     (when plock-d4-p (delete-process plock-d4-p))
     (when plock-d4-q (delete-process plock-d4-q))))"#,
        ),
        expect,
    );
}

/// B1 (`#22368`, GNU `src/process.c:682-692`):
/// Exiting `wait_reading_process_output` only clears `waiting_thread`; it MUST
/// NOT transfer `waiting_thread` to another waiter that is currently blocked
/// on a mutex inside a process filter (not parked in select).
///
/// Setup: Main holds mutex `b1-m` and claims unlocked `b1-p` first via
/// `(accept-process-output b1-p 0.30)`. Sibling `S` enters
/// `(accept-process-output nil 2)` claiming only `S`-locked `b1-r`, wakes on
/// `"x\n"` from `b1-r`, and blocks on `b1-m` inside `b1-r`'s filter while still
/// registered. When Main's 0.30s wait exits, Main sends `"y\n"` to `b1-p` and
/// polls `(accept-process-output b1-p 0.05)`. GNU Emacs 31.1 leaves `b1-p`
/// unclaimed on exit so Main re-claims and reads `"y\n"`; handing `b1-p` to
/// unparked `S` deadlocks/starves Main.
#[test]
fn process_lock_release_never_hands_off_to_unparked_filter_waiter() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""OK (t ((main . \"y\\n\")))""#]];
    crate::common::assert_oracle_parity_expect(
        &with_plock_who(
            r#"(let ((main (current-thread)))
   (setq plock-b1-m (make-mutex "plock-b1-m")
         plock-b1-go (make-mutex "plock-b1-go")
         plock-b1-p-log nil
         plock-b1-s-in-filter nil
         plock-b1-p nil
         plock-b1-r nil
         plock-b1-s nil)
   (mutex-lock plock-b1-m)
   (mutex-lock plock-b1-go)
   (unwind-protect
       (progn
         (setq plock-b1-p
               (make-process
                :name "plock-b1-p"
                :command '("cat")
                :connection-type 'pipe
                :filter (lambda (_p s)
                          (push (cons (plock-who main) s) plock-b1-p-log))))
         (setq plock-b1-r
               (make-process
                :name "plock-b1-r"
                :command '("cat")
                :connection-type 'pipe
                :filter (lambda (_p _s)
                          (setq plock-b1-s-in-filter t)
                          (mutex-lock plock-b1-m)
                          (mutex-unlock plock-b1-m))))
         (set-process-thread plock-b1-p nil)
         (setq plock-b1-s
               (make-thread
                (lambda ()
                  (mutex-lock plock-b1-go)
                  (mutex-unlock plock-b1-go)
                  (accept-process-output nil 2))
                "plock-b1-s"))
         (set-process-thread plock-b1-r plock-b1-s)
         (run-at-time 0.03 nil (lambda ()
                                 (mutex-unlock plock-b1-go)
                                 (thread-yield)))
         (run-at-time 0.12 nil (lambda ()
                                 (process-send-string plock-b1-r "x\n")
                                 (thread-yield)))
         (accept-process-output plock-b1-p 0.30)
         (process-send-string plock-b1-p "y\n")
         (let ((i 0))
           (while (and (null plock-b1-p-log) (< i 12))
             (accept-process-output plock-b1-p 0.05)
             (setq i (1+ i))))
         (list plock-b1-s-in-filter (nreverse plock-b1-p-log)))
     (ignore-errors (mutex-unlock plock-b1-go))
     (ignore-errors (mutex-unlock plock-b1-m))
     (when plock-b1-s (thread-join plock-b1-s))
     (when plock-b1-p (delete-process plock-b1-p))
     (when plock-b1-r (delete-process plock-b1-r))))"#,
        ),
        expect,
    );
}

/// B2 (`#22368`, GNU `src/process.c:682-692`):
/// `clear_waiting_thread_info()` only clears `waiting_thread = NULL` on wait
/// exit; it does NOT hand off an unlocked fd to a sibling already parked in
/// `pselect` and does NOT wake that sibling early.
///
/// Setup: worker `T` claims unlocked `plock-b2-p` and `plock-b2-q`; sibling `S`
/// parks in `(accept-process-output nil 0.8)` BEFORE `"chunk1\n"` arrives.
/// Inside `plock-b2-p`'s filter on `"chunk1\n"`, `T` sends `"chunk2\n"` and
/// runs a nested JTO `(accept-process-output plock-b2-q 0.15 nil t)`. On nested
/// exit, `S` remains asleep for its full 0.8s while `T`'s outer wait re-claims
/// `plock-b2-p` and reads `"chunk2\n"` on `T`.
#[test]
fn process_lock_nested_wait_exit_keeps_parked_sibling_asleep_and_outer_rescan_reads() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[
        r#""OK (t nil t ((\"plock-b2-T\" . \"chunk1\\n\") (\"plock-b2-T\" . \"chunk2\\n\")))""#
    ]];
    crate::common::assert_oracle_parity_expect(
        &with_plock_who(
            r#"(progn
   (setq plock-b2-p-log nil
         plock-b2-nested-ran nil
         plock-b2-p-grew-during-nested nil
         plock-b2-t-ready nil
         plock-b2-t-done-at nil
         plock-b2-s-ready nil
         plock-b2-s-woke-at nil
         plock-b2-p nil
         plock-b2-q nil
         plock-b2-t nil
         plock-b2-s nil)
   (unwind-protect
       (progn
         (setq plock-b2-q (make-process
                           :name "plock-b2-q"
                           :command '("cat")
                           :connection-type 'pipe
                           :filter (lambda (_p _s) nil)))
         (setq plock-b2-p (make-process
                           :name "plock-b2-p"
                           :command '("cat")
                           :connection-type 'pipe
                           :filter (lambda (proc s)
                                     (push (cons (thread-name (current-thread)) s) plock-b2-p-log)
                                     (when (and (null plock-b2-nested-ran)
                                                (string-match-p "chunk1" s))
                                       (setq plock-b2-nested-ran t)
                                       (let ((before (length plock-b2-p-log)))
                                         (process-send-string proc "chunk2\n")
                                         (accept-process-output plock-b2-q 0.15 nil t)
                                         (when (> (length plock-b2-p-log) before)
                                           (setq plock-b2-p-grew-during-nested t)))))))
         (set-process-thread plock-b2-p nil)
         (set-process-thread plock-b2-q nil)
         (setq plock-b2-t
               (make-thread
                (lambda ()
                  (setq plock-b2-t-ready t)
                  (let ((i 0))
                    (while (and (< (length plock-b2-p-log) 2) (< i 40))
                      (accept-process-output nil 0.1)
                      (setq i (1+ i))))
                  (setq plock-b2-t-done-at (float-time)))
                "plock-b2-T"))
         (while (null plock-b2-t-ready) (thread-yield))
         (sleep-for 0.05)
         (setq plock-b2-s
               (make-thread
                (lambda ()
                  (setq plock-b2-s-ready t)
                  (accept-process-output nil 0.8)
                  (setq plock-b2-s-woke-at (float-time)))
                "plock-b2-S"))
         (while (null plock-b2-s-ready) (thread-yield))
         (sleep-for 0.05)
         (process-send-string plock-b2-p "chunk1\n")
         (thread-join plock-b2-t)
         (thread-join plock-b2-s)
         (list plock-b2-nested-ran
               plock-b2-p-grew-during-nested
               (> plock-b2-s-woke-at plock-b2-t-done-at)
               (nreverse plock-b2-p-log)))
     (when plock-b2-p (delete-process plock-b2-p))
     (when plock-b2-q (delete-process plock-b2-q))))"#,
        ),
        expect,
    );
}

/// R1A (`#22418`, attested GNU Emacs 31.1 `src/process.c:597-606, 635-657,
/// 682-692, 5605-5610`):
/// When `T`'s filter exits nested JTO wait #1 (clearing `waiting_thread = NULL`
/// on `p`), THEN sends `"chunk2\n"` (making `p` readable AFTER the clear),
/// THEN enters nested JTO wait #2 on `q`, readiness on unclaimed `p` MUST NOT
/// hand `p` off to or wake sibling `S` already parked in
/// `(accept-process-output nil 0.8)` (whose GNU `pselect` mask excluded `p`).
/// `S` sleeps out its full 0.8s while `T`'s outer wait re-claims and reads
/// `"chunk2\n"`.
#[test]
fn process_lock_nested_exit_then_ready_keeps_parked_sibling_asleep_and_outer_reads() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[
        r#""OK (t nil t ((\"plock-r1a-T\" . \"chunk1\\n\") (\"plock-r1a-T\" . \"chunk2\\n\")))""#
    ]];
    crate::common::assert_oracle_parity_expect(
        &with_plock_who(
            r#"(progn
   (setq plock-r1a-p-log nil
         plock-r1a-nested-ran nil
         plock-r1a-p-grew-during-nested nil
         plock-r1a-t-ready nil
         plock-r1a-t-done-at nil
         plock-r1a-s-ready nil
         plock-r1a-s-woke-at nil
         plock-r1a-p nil
         plock-r1a-q nil
         plock-r1a-t nil
         plock-r1a-s nil)
   (unwind-protect
       (progn
         (setq plock-r1a-q (make-process
                            :name "plock-r1a-q"
                            :command '("cat")
                            :connection-type 'pipe
                            :filter (lambda (_p _s) nil)))
         (setq plock-r1a-p (make-process
                            :name "plock-r1a-p"
                            :command '("cat")
                            :connection-type 'pipe
                            :filter (lambda (proc s)
                                      (push (cons (thread-name (current-thread)) s) plock-r1a-p-log)
                                      (when (and (null plock-r1a-nested-ran)
                                                 (string-match-p "chunk1" s))
                                        (setq plock-r1a-nested-ran t)
                                        (let ((before (length plock-r1a-p-log)))
                                          (accept-process-output plock-r1a-q 0.05 nil t)
                                          (process-send-string proc "chunk2\n")
                                          (accept-process-output plock-r1a-q 0.15 nil t)
                                          (when (> (length plock-r1a-p-log) before)
                                            (setq plock-r1a-p-grew-during-nested t)))))))
         (set-process-thread plock-r1a-p nil)
         (set-process-thread plock-r1a-q nil)
         (setq plock-r1a-t
               (make-thread
                (lambda ()
                  (setq plock-r1a-t-ready t)
                  (let ((i 0))
                    (while (and (< (length plock-r1a-p-log) 2) (< i 40))
                      (accept-process-output nil 0.1)
                      (setq i (1+ i))))
                  (setq plock-r1a-t-done-at (float-time)))
                "plock-r1a-T"))
         (while (null plock-r1a-t-ready) (thread-yield))
         (sleep-for 0.05)
         (setq plock-r1a-s
               (make-thread
                (lambda ()
                  (setq plock-r1a-s-ready t)
                  (accept-process-output nil 0.8)
                  (setq plock-r1a-s-woke-at (float-time)))
                "plock-r1a-S"))
         (while (null plock-r1a-s-ready) (thread-yield))
         (sleep-for 0.05)
         (process-send-string plock-r1a-p "chunk1\n")
         (thread-join plock-r1a-t)
         (thread-join plock-r1a-s)
         (list plock-r1a-nested-ran
               plock-r1a-p-grew-during-nested
               (> plock-r1a-s-woke-at plock-r1a-t-done-at)
               (nreverse plock-r1a-p-log)))
     (when plock-r1a-p (delete-process plock-r1a-p))
     (when plock-r1a-q (delete-process plock-r1a-q))))"#,
        ),
        expect,
    );
}

/// R1B1 (`#22418`, attested GNU Emacs 31.1 `set_proc_thread`, `src/process.c:
/// 1450-1484`):
/// `(set-process-thread p S)` while `S` is already parked in
/// `(accept-process-output nil 0.6)` with pending output on `p` does NOT add
/// `p` to `S`'s parked mask and does NOT wake `S` early; `S` sleeps out its
/// 0.6s returning `nil` and then claims and reads `"xfer-pending\n"` on its
/// next wait.
#[test]
fn process_lock_set_process_thread_does_not_wake_already_parked_target() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect =
        expect_test::expect![[r#""OK (nil t nil t ((\"r1b1-S\" . \"xfer-pending\\n\")))""#]];
    crate::common::assert_oracle_parity_expect(
        &with_plock_who(
            r#"(progn
   (setq r1b1-got nil
         r1b1-m (make-mutex "r1b1-m")
         r1b1-o-ready nil
         r1b1-s-ready nil
         r1b1-s-res1 nil
         r1b1-s-elapsed1 nil
         r1b1-got-after-1 nil
         r1b1-s-res2 nil
         r1b1-p nil
         r1b1-o nil
         r1b1-s nil)
   (mutex-lock r1b1-m)
   (unwind-protect
       (progn
         (setq r1b1-o (make-thread
                       (lambda ()
                         (setq r1b1-o-ready t)
                         (mutex-lock r1b1-m)
                         (mutex-unlock r1b1-m))
                       "r1b1-o"))
         (while (null r1b1-o-ready) (thread-yield))
         (setq r1b1-p (make-process
                       :name "r1b1-p"
                       :command '("cat")
                       :connection-type 'pipe
                       :filter (lambda (_p s)
                                 (push (cons (thread-name (current-thread)) s) r1b1-got))))
         (set-process-thread r1b1-p r1b1-o)
         (setq r1b1-s (make-thread
                       (lambda ()
                         (setq r1b1-s-ready t)
                         (let ((t0 (float-time)))
                           (setq r1b1-s-res1 (accept-process-output nil 0.6))
                           (setq r1b1-s-elapsed1 (- (float-time) t0))
                           (setq r1b1-got-after-1 (copy-sequence r1b1-got)))
                         (let ((i 0))
                           (while (and (null r1b1-got) (< i 20))
                             (setq r1b1-s-res2 (accept-process-output nil 0.05))
                             (setq i (1+ i)))))
                       "r1b1-S"))
         (while (null r1b1-s-ready) (thread-yield))
         (sleep-for 0.05)
         (process-send-string r1b1-p "xfer-pending\n")
         (sleep-for 0.05)
         (set-process-thread r1b1-p r1b1-s)
         (thread-join r1b1-s)
         (list r1b1-s-res1 (> r1b1-s-elapsed1 0.45) r1b1-got-after-1 r1b1-s-res2 r1b1-got))
     (ignore-errors (mutex-unlock r1b1-m))
     (when r1b1-o (thread-join r1b1-o))
     (when r1b1-p (delete-process r1b1-p))))"#,
        ),
        expect,
    );
}

/// R1B2 (`#22418`, attested GNU Emacs 31.1 `set_proc_thread` +
/// `wait_reading_process_output` read loop, `src/process.c:1450-1484,
/// 5966-5974`):
/// Moving `process-thread` away from an already-parked holder `T` via
/// `(set-process-thread p (current-thread))` does NOT evict `T`'s existing
/// `waiting_thread` claim; `T` still wakes on `"evict-test\n"` and reads it.
#[test]
fn process_lock_set_process_thread_does_not_evict_already_parked_holder() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""OK (t t ((\"r1b2-T\" . \"evict-test\\n\")))""#]];
    crate::common::assert_oracle_parity_expect(
        &with_plock_who(
            r#"(progn
   (setq r1b2-got nil
         r1b2-t-ready nil
         r1b2-t-res nil
         r1b2-t-elapsed nil
         r1b2-p nil
         r1b2-t nil)
   (unwind-protect
       (progn
         (setq r1b2-p (make-process
                       :name "r1b2-p"
                       :command '("cat")
                       :connection-type 'pipe
                       :filter (lambda (_p s)
                                 (push (cons (thread-name (current-thread)) s) r1b2-got))))
         (set-process-thread r1b2-p nil)
         (setq r1b2-t (make-thread
                       (lambda ()
                         (setq r1b2-t-ready t)
                         (let ((t0 (float-time)))
                           (setq r1b2-t-res (accept-process-output nil 0.6))
                           (setq r1b2-t-elapsed (- (float-time) t0))))
                       "r1b2-T"))
         (while (null r1b2-t-ready) (thread-yield))
         (sleep-for 0.05)
         (set-process-thread r1b2-p (current-thread))
         (process-send-string r1b2-p "evict-test\n")
         (thread-join r1b2-t)
         (list r1b2-t-res (< r1b2-t-elapsed 0.4) r1b2-got))
     (when r1b2-p (delete-process r1b2-p))))"#,
        ),
        expect,
    );
}

/// R1C (`#22418`, attested GNU Emacs 31.1 `update_processes_for_thread_death`,
/// `src/process.c:969-989`):
/// When a process's locking thread dies while sibling `S` is already parked in
/// `(accept-process-output nil 0.6)`, GNU only clears `proc->thread = nil` and
/// does NOT hand off or wake `S` early; `S` sleeps out its 0.6s returning
/// `nil` and then claims and reads `"after-die\n"` on its next wait.
#[test]
fn process_lock_thread_death_does_not_wake_already_parked_sibling() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""OK (nil t nil t ((\"r1c-S\" . \"after-die\\n\")))""#]];
    crate::common::assert_oracle_parity_expect(
        &with_plock_who(
            r#"(progn
   (setq r1c-got nil
         r1c-m (make-mutex "r1c-m")
         r1c-owner-ready nil
         r1c-s-ready nil
         r1c-s-res1 nil
         r1c-s-elapsed1 nil
         r1c-got-after-1 nil
         r1c-s-res2 nil
         r1c-p nil
         r1c-owner nil
         r1c-s nil)
   (mutex-lock r1c-m)
   (unwind-protect
       (progn
         (setq r1c-p (make-process
                      :name "r1c-p"
                      :command '("cat")
                      :connection-type 'pipe
                      :filter (lambda (_p s)
                                (push (cons (thread-name (current-thread)) s) r1c-got))))
         (setq r1c-owner (make-thread
                          (lambda ()
                            (setq r1c-owner-ready t)
                            (mutex-lock r1c-m)
                            (mutex-unlock r1c-m))
                          "r1c-owner"))
         (while (null r1c-owner-ready) (thread-yield))
         (set-process-thread r1c-p r1c-owner)
         (setq r1c-s (make-thread
                      (lambda ()
                        (setq r1c-s-ready t)
                        (let ((t0 (float-time)))
                          (setq r1c-s-res1 (accept-process-output nil 0.6))
                          (setq r1c-s-elapsed1 (- (float-time) t0))
                          (setq r1c-got-after-1 (copy-sequence r1c-got)))
                        (let ((i 0))
                          (while (and (null r1c-got) (< i 20))
                            (setq r1c-s-res2 (accept-process-output nil 0.05))
                            (setq i (1+ i)))))
                      "r1c-S"))
         (while (null r1c-s-ready) (thread-yield))
         (sleep-for 0.05)
         (process-send-string r1c-p "after-die\n")
         (sleep-for 0.05)
         (mutex-unlock r1c-m)
         (thread-join r1c-owner)
         (thread-join r1c-s)
         (list r1c-s-res1 (> r1c-s-elapsed1 0.45) r1c-got-after-1 r1c-s-res2 r1c-got))
     (ignore-errors (mutex-unlock r1c-m))
     (when r1c-p (delete-process r1c-p))))"#,
        ),
        expect,
    );
}

/// P2b r11 B1 (`#22524`, attested GNU Emacs 31.1 `a360712c9d272d950d8d8255ef74570f7e90b7d9`,
/// `src/process.c:5629-5636, 7592, 7603-7610, 7647, 7740-7767`):
/// A child `SIGSTOP` while `(accept-process-output p)` is blocked updates
/// `(process-status p)` to `stop` by the time the wait returns. Prompt wake is
/// not part of that guarantee: every waiter selects on the one
/// `child_signal_read_fd` (`process.c:7592`), `child_signal_notify` writes one
/// byte (`process.c:7647`), and the first `child_signal_read` drains it
/// (`process.c:7603-7610`), so a second waiter can sleep until its timeout.
/// This row asserts only `stop`.
#[test]
fn process_lock_b1_child_stop_during_blocking_wait_reports_stop() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""OK stop""#]];
    crate::common::assert_oracle_parity_expect(
        &with_gated_sigstop(
            r#"(let (p ready timer)
                 (unwind-protect
                     (progn
                       (setq p (make-process
                                :name "b1-stp"
                                :connection-type 'pipe
                                :command '("sh" "-c" "GATED_SIGSTOP_SHELL")
                                :filter (lambda (_proc chunk)
                                          (when (string-match-p "READY" chunk)
                                            (setq ready t)))))
                       (let ((deadline (+ (float-time) 5.0)))
                         (while (and (null ready) (< (float-time) deadline))
                           (accept-process-output p 0.1)))
                       (unless ready
                         (error "b1 child shell did not signal READY"))
                       (set-process-filter p nil)
                       (setq timer
                             (run-at-time 0.05 nil
                                          (lambda ()
                                            (process-send-string p "go\n"))))
                       (accept-process-output p 5)
                       (process-status p))
                   (when timer (cancel-timer timer))
                   (when p (delete-process p))))"#,
        ),
        expect,
    );
}

/// P2b r11 B2 (`#22524`, attested GNU Emacs 31.1 `a360712c9d272d950d8d8255ef74570f7e90b7d9`,
/// `src/process.c:594-605, 5966-5974`):
/// When thread `T` runs `(accept-process-output q 1.0)` (non-JTO) and claims
/// unlocked `p` and `q`, and Main moves `p` to Main via
/// `(set-process-thread p (current-thread))`:
/// - `T`'s in-flight iteration 1 ALREADY had `p` in its select mask, so `T`
///   reads `"c1\n"` (attested R1B2).
/// - On iteration 2, GNU recomputes `compute_input_wait_mask` checking
///   `p->thread` first, dropping `p` from `T`'s select mask while keeping
///   `p->waiting_thread = T` until `T`'s wait exits. Thus `"c2\n"` is NOT read
///   by `T`; Main reads `"c2\n"` after `T` exits.
#[test]
fn process_lock_b2_lock_change_drops_process_from_later_wait_iterations() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""OK ((\"b2-T\" . \"c1\\n\") (\"main\" . \"c2\\n\"))""#]];
    crate::common::assert_oracle_parity_expect(
        &with_plock_who(
            r#"(progn
   (setq b2-log nil
         b2-t-ready nil
         b2-p nil
         b2-q nil
         b2-th nil)
   (unwind-protect
       (progn
         (setq b2-p (make-process
                     :name "b2-p"
                     :command '("cat")
                     :connection-type 'pipe
                     :filter (lambda (_p s)
                               (push (cons (or (thread-name (current-thread)) "main") s)
                                     b2-log))))
         (setq b2-q (make-process
                     :name "b2-q"
                     :command '("cat")
                     :connection-type 'pipe
                     :filter (lambda (_p _s) nil)))
         (set-process-thread b2-p nil)
         (set-process-thread b2-q nil)
         (setq b2-th (make-thread
                      (lambda ()
                        (setq b2-t-ready t)
                        (accept-process-output b2-q 1.0))
                      "b2-T"))
         (while (null b2-t-ready) (thread-yield))
         (sleep-for 0.05)
         (set-process-thread b2-p (current-thread))
         (process-send-string b2-p "c1\n")
         (sleep-for 0.3)
         (process-send-string b2-p "c2\n")
         (thread-join b2-th)
         (accept-process-output b2-p 0.3)
         (nreverse b2-log))
     (when b2-p (delete-process b2-p))
     (when b2-q (delete-process b2-q))))"#,
        ),
        expect,
    );
}

/// P2b r12 M1 (`#22572`, attested GNU Emacs 31.1 `a360712c9d272d950d8d8255ef74570f7e90b7d9`,
/// `src/process.c:5629-5636, 7592, 7603-7610, 7647, 7740-7767`):
/// While Main is in `(sit-for 2)` and a worker is in `(accept-process-output p 5)`,
/// stopping `p` leaves `(process-status p)` as `stop` once the worker returns.
/// Prompt wake is one outcome of a GNU scheduler race, not a contract: both
/// threads select on the single `child_signal_read_fd` (`process.c:7592`),
/// `child_signal_notify` writes one byte (`process.c:7647`), and the first
/// `child_signal_read` drains that byte (`process.c:7603-7610`).
/// When Main drains it, the worker sleeps until its timeout and still observes
/// `stop`. The Neomacs-only twin
/// `p2b_r12_m1_parallel_worker_observes_child_stop_while_main_sits_for` checks
/// that the worker woke before Main left `sit-for`.
///
/// The child prints `READY` once `sh` is exec'd and blocks on `read -r _go`.
/// A timer firing inside `(sit-for 2)` sends `"go\n"` so `kill -STOP $$` (a
/// shell builtin) runs. Fork/exec latency and the shared-fd race are separate
/// causes; this row no longer folds either into a latency bound.
#[test]
fn process_lock_m1_worker_observes_child_stop_while_main_sits_for() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""OK stop""#]];
    crate::common::assert_oracle_parity_expect(
        &with_gated_sigstop(
            r#"(progn
   (setq m1-sh-ready nil
         m1-ready nil
         m1-p nil
         m1-w nil
         m1-timer nil)
   (unwind-protect
       (progn
         (setq m1-p (make-process
                     :name "m1-stp"
                     :connection-type 'pipe
                     :command '("sh" "-c" "GATED_SIGSTOP_SHELL")
                     :filter (lambda (_proc chunk)
                               (when (string-match-p "READY" chunk)
                                 (setq m1-sh-ready t)))))
         (let ((deadline (+ (float-time) 5.0)))
           (while (and (null m1-sh-ready) (< (float-time) deadline))
             (accept-process-output m1-p 0.1)))
         (unless m1-sh-ready
           (error "m1 child shell did not signal READY"))
         (set-process-filter m1-p nil)
         (set-process-thread m1-p nil)
         (setq m1-w (make-thread
                     (lambda ()
                       (setq m1-ready t)
                       (accept-process-output m1-p 5))
                     "m1-W"))
         (let ((deadline (+ (float-time) 5.0)))
           (while (and (null m1-ready) (< (float-time) deadline))
             (thread-yield)))
         (unless m1-ready
           (error "m1 worker did not park"))
         (setq m1-timer
               (run-at-time 0.05 nil
                            (lambda ()
                              (process-send-string m1-p "go\n"))))
         (sit-for 2)
         (thread-join m1-w)
         (process-status m1-p))
     (when m1-timer (cancel-timer m1-timer))
     (when m1-p (delete-process m1-p))))"#,
        ),
        expect,
    );
}
