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

/// Same stopper as `neomacs_test_env::gated_sigstop::shell`.
fn gated_sigstop_shell() -> &'static str {
    neomacs_test_env::gated_sigstop::shell()
}

fn splice_gated_sigstop(form: &str) -> String {
    form.replace("GATED_SIGSTOP_SHELL", gated_sigstop_shell())
}

/// `go\n` writer for the first `PumpHandoff` physical block after arming.
struct M2OnEnter {
    hook: Box<dyn FnOnce() + Send>,
    /// `process-status` name sampled before `go` is written. `None` until the
    /// hook fires, and on hosts that have no `/proc` stat line.
    status_at_fire: std::sync::Arc<std::sync::Mutex<Option<String>>>,
}

/// Linux `/proc/<pid>/stat` state as the Emacs status name this row prints.
///
/// A child blocked in `read` is `S` and `process-status` is `run`. `T`/`t`
/// is stopped, which `process-status` reports as `stop`.
#[cfg(target_os = "linux")]
fn linux_child_status_name(pid: u32) -> String {
    let text = match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(text) => text,
        Err(_) => return "missing".to_string(),
    };
    // `comm` is wrapped in parentheses and may itself contain ')'.
    let Some(paren) = text.rfind(')') else {
        return "missing".to_string();
    };
    let state = text[paren + 1..].split_whitespace().next().unwrap_or("");
    match state {
        "R" | "S" | "D" => "run".to_string(),
        "T" | "t" => "stop".to_string(),
        "" => "missing".to_string(),
        other => other.to_string(),
    }
}

/// Dup `m2-p`'s stdin and write `go\n` when the delayed-selection wait blocks.
///
/// Lisp cannot send during that wait: Main is inside `MainNativePump::run`.
/// Sending earlier stops the child before `SIGNAL_KEY` is this wait's to drain.
/// The action is bound to that request, so an earlier pump wait does not
/// write `go`. The sample is taken before the write.
#[cfg(unix)]
fn m2_go_on_pump_enter(ev: &mut Context) -> M2OnEnter {
    use neovm_system::emacs_core::process::reap::ChildOwnershipIo;
    use std::os::fd::{AsFd, OwnedFd};
    let id = ev
        .eval_str("m2-p")
        .expect("m2-p bound")
        .as_process_id()
        .expect("m2-p is a process");
    let proc = ev.processes().get(id).expect("m2 process");
    let pid = proc.os_pid.expect("m2 os pid");
    let stdin = proc.live_io().child().stdin().expect("m2 child stdin");
    let fd: OwnedFd = stdin.as_fd().try_clone_to_owned().expect("dup m2 stdin");
    let status_at_fire = std::sync::Arc::new(std::sync::Mutex::new(None));
    let slot = std::sync::Arc::clone(&status_at_fire);
    let hook = Box::new(move || {
        #[cfg(target_os = "linux")]
        {
            *slot.lock().expect("m2 status") = Some(linux_child_status_name(pid));
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (&slot, pid);
        }
        use std::io::Write;
        let mut file = std::fs::File::from(fd);
        let _ = file.write_all(b"go\n");
    });
    M2OnEnter {
        hook,
        status_at_fire,
    }
}

#[cfg(not(unix))]
fn m2_go_on_pump_enter(_ev: &mut Context) -> M2OnEnter {
    M2OnEnter {
        hook: Box::new(|| {}),
        status_at_fire: std::sync::Arc::new(std::sync::Mutex::new(None)),
    }
}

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

/// Yield Main until COUNT parallel owners are parked in `Wait::ParallelSelect`:
/// each has registered its `accept-process-output` wait and, in the same step,
/// claimed its descriptors (`begin_parallel_select_wait`, claim-before-poll).
/// Fails the row after 10 s instead of hanging.
fn yield_until_parallel_selects_parked(ev: &mut Context, count: usize, what: &str) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let parked = ev.parked_parallel_select_count_for_test();
        if parked >= count {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "{what}: {count} parallel owner(s) not parked in Wait::ParallelSelect after 10 s \
             ({parked} parked)"
        );
        eval_lexical(ev, "(thread-yield)");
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

/// P2b Row 4(a) end-to-end OS pipe burst: a Main-locked `cat` subprocess burst
/// of 16 chunks causes `wake_count == 0` on a live parked parallel owner in
/// `(accept-process-output nil 30)` and runs every filter strictly on Main.
#[test]
fn p2b_e2e_row4a_main_locked_subprocess_burst_zero_wakes_on_parked_parallel_owner() {
    let mut ev = green_context();
    assert_eq!(
        eval_lexical(
            &mut ev,
            r#"(progn
                 (setq p2b-4a-main (current-thread)
                       p2b-4a-chunks 0
                       p2b-4a-non-main 0
                       p2b-4a-par-ready nil
                       p2b-4a-proc
                       (make-process
                        :name "p2b-4a-cat"
                        :command '("cat")
                        :connection-type 'pipe
                        :filter (lambda (_p s)
                                  (if (eq (current-thread) p2b-4a-main)
                                      (setq p2b-4a-chunks (+ p2b-4a-chunks (length s)))
                                    (setq p2b-4a-non-main (1+ p2b-4a-non-main))))))
                 (setq p2b-4a-par
                       (neomacs-make-parallel-thread
                        (lambda ()
                          (setq p2b-4a-par-ready t)
                          (accept-process-output nil 30))
                        "p2b-4a-par"))
                 (while (null p2b-4a-par-ready) (thread-yield))
                 (neomacs-thread-parallel-p p2b-4a-par))"#,
        ),
        "t",
    );

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while !ev.has_parked_parallel_select_for_test() {
        assert!(
            std::time::Instant::now() < deadline,
            "parallel owner never parked in Wait::ParallelSelect"
        );
        std::thread::yield_now();
    }
    let par_handle = ev.eval_str("p2b-4a-par").expect("read p2b-4a-par");
    let par_tid = ev
        .threads()
        .thread_id_from_handle(&par_handle)
        .expect("parallel thread id");
    ev.reset_green_parallel_select_wake_counts_for_test();

    // Send a 16-chunk burst to the Main-locked subprocess and drain on Main.
    let res = eval_lexical(
        &mut ev,
        r#"(progn
             (dotimes (_ 16)
               (process-send-string p2b-4a-proc "0123456789\n")
               (accept-process-output p2b-4a-proc 0.5))
             (let ((i 0))
               (while (and (< p2b-4a-chunks 176) (< i 50))
                 (accept-process-output p2b-4a-proc 0.1)
                 (setq i (1+ i))))
             (delete-process p2b-4a-proc)
             (list (= p2b-4a-chunks 176) p2b-4a-non-main))"#,
    );
    assert_eq!(res, "(t 0)");
    assert_eq!(
        ev.green_parallel_select_wake_count_for_test(par_tid),
        0,
        "16-chunk Main-locked subprocess burst must cause 0 wakes on parked Wait::ParallelSelect"
    );
}

/// P2b Row 4(d) end-to-end OS pipe (attested GNU Emacs 31.1 R1B1,
/// `src/process.c:1450-1484`): transferring a subprocess to an already-parked
/// parallel owner via `(set-process-thread p par)` does NOT wake `par`'s
/// active select (`p` was not in `par`'s select mask); `par`'s active wait
/// sleeps to its deadline and returns `nil`, then `par`'s next fresh
/// `accept-process-output` claims `p` and reads `"xfer\n"`.
#[test]
fn p2b_e2e_row4d_set_process_thread_does_not_wake_parked_parallel_owner() {
    let mut ev = green_context();
    let out = eval_lexical(
        &mut ev,
        r#"(let* ((main (current-thread)) (got nil) (par-ready nil)
                  (res1 nil) (elapsed1 nil) (got-after-1 nil) (res2 nil) p par)
             (unwind-protect
                 (progn
                   (setq p (make-process :name "p2b-4d" :command '("cat") :connection-type 'pipe
                                         :filter (lambda (_p s)
                                                   (push (list (plock-who main) s) got))))
                   (setq par
                         (neomacs-make-parallel-thread
                          (lambda ()
                            (setq par-ready t)
                            (let ((t0 (float-time)))
                              (setq res1 (accept-process-output nil 0.45))
                              (setq elapsed1 (- (float-time) t0))
                              (setq got-after-1 (copy-sequence got)))
                            (let ((i 0))
                              (while (and (null got) (< i 20))
                                (setq res2 (accept-process-output nil 0.1))
                                (setq i (1+ i))))
                            (copy-sequence got))
                          "p2b-4d-par"))
                   (while (null par-ready) (thread-yield))
                   (sleep-for 0.05)
                   (set-process-thread p par)
                   (process-send-string p "xfer\n")
                   (let ((res (thread-join par)))
                     (list (neomacs-thread-parallel-p par)
                           res1
                           (> elapsed1 0.30)
                           got-after-1
                           res2
                           (eq (process-thread p) nil)
                           res)))
               (when p (delete-process p))))"#,
    );
    assert_eq!(out, "(t nil t nil t t ((worker \"xfer\n\")))");
}

/// P2b Row 4(e) end-to-end OS pipe (attested GNU Emacs 31.1 R1C,
/// `src/process.c:969-989`): when a thread locking a subprocess exits
/// (`release_locks_of_dying_thread`), an already-parked parallel sibling is
/// NOT woken mid-select (`p` was excluded from its select mask); its active
/// wait sleeps to its deadline and returns `nil`, then its next fresh
/// `accept-process-output` claims the now-unlocked `p` and drains `"after-die\n"`.
#[test]
fn p2b_e2e_row4e_dying_thread_unlocks_without_waking_parked_parallel_owner() {
    let mut ev = green_context();
    let out = eval_lexical(
        &mut ev,
        r#"(let* ((got nil) (m (make-mutex)) (owner-ready nil) (reader-ready nil)
                  (res1 nil) (elapsed1 nil) (got-after-1 nil) (res2 nil) p owner reader)
             (unwind-protect
                 (progn
                   (mutex-lock m)
                   (setq p (make-process :name "p2b-4e" :command '("cat") :connection-type 'pipe
                                         :filter (lambda (_p s)
                                                   (push (list (eq (current-thread) reader) s) got))))
                   (setq owner (make-thread
                                (lambda ()
                                  (setq owner-ready t)
                                  (mutex-lock m)
                                  (mutex-unlock m))
                                "p2b-4e-owner"))
                   (while (null owner-ready) (thread-yield))
                   (set-process-thread p owner)
                   (setq reader
                         (neomacs-make-parallel-thread
                          (lambda ()
                            (setq reader-ready t)
                            (let ((t0 (float-time)))
                              (setq res1 (accept-process-output nil 0.45))
                              (setq elapsed1 (- (float-time) t0))
                              (setq got-after-1 (copy-sequence got)))
                            (let ((i 0))
                              (while (and (null got) (< i 20))
                                (setq res2 (accept-process-output nil 0.1))
                                (setq i (1+ i))))
                            (copy-sequence got))
                          "p2b-4e-reader"))
                   (while (null reader-ready) (thread-yield))
                   (sleep-for 0.05)
                   (process-send-string p "after-die\n")
                   (sleep-for 0.05)
                   (let ((before-death (copy-sequence got)))
                     (mutex-unlock m)
                     (thread-join owner)
                     (let ((res (thread-join reader)))
                       (list (neomacs-thread-parallel-p reader)
                             before-death
                             res1
                             (> elapsed1 0.30)
                             got-after-1
                             res2
                             (process-thread p)
                             res))))
               (when p (delete-process p))))"#,
    );
    assert_eq!(out, "(t nil nil t nil t nil ((t \"after-die\n\")))");
}

/// P2b Row 4(f) end-to-end OS pipe: `set_before_fd_wait_register_hook_for_test`
/// fires right before `FdWaitTable::claim_for_waiter` publishes `waiting_thread`
/// for a real parallel owner calling `(accept-process-output nil 5)`. Main
/// yields (without claiming `p2b-4f-proc` in a `sleep-for`) until the parallel
/// owner has observably claimed `p2b-4f-proc` and parked in `Wait::ParallelSelect`,
/// then writes `"raced\n"` into the real OS pipe — the claimer wakes promptly
/// with zero lost wakeup.
#[test]
fn p2b_e2e_row4f_before_fd_wait_register_hook_real_pipe_zero_lost_wakeup() {
    let mut ev = green_context();
    assert_eq!(
        eval_lexical(
            &mut ev,
            r#"(progn
                 (setq p2b-4f-got nil
                       p2b-4f-ready nil
                       p2b-4f-proc
                       (make-process :name "p2b-4f" :command '("cat") :connection-type 'pipe
                                     :filter (lambda (_p s) (push s p2b-4f-got))))
                 (set-process-thread p2b-4f-proc nil)
                 ;; Start Green runtime so `set_before_fd_wait_register_hook_for_test` attaches.
                 (thread-join (make-thread (lambda () t) "p2b-4f-boot")))"#,
        ),
        "t",
    );

    // Arm the forced-window hook: right before `claim_for_waiter` runs on the
    // parallel owner, record that the hook fired.
    let hook_fired = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let hook_fired_clone = std::sync::Arc::clone(&hook_fired);
    ev.set_before_fd_wait_register_hook_for_test(Some(Box::new(move || {
        hook_fired_clone.store(true, std::sync::atomic::Ordering::SeqCst);
    })));

    assert_eq!(
        eval_lexical(
            &mut ev,
            r#"(progn
                 (setq p2b-4f-par
                       (neomacs-make-parallel-thread
                        (lambda ()
                          (setq p2b-4f-ready t)
                          (let ((i 0))
                            (while (and (null p2b-4f-got) (< i 20))
                              (accept-process-output nil 5)
                              (setq i (1+ i))))
                          (copy-sequence p2b-4f-got))
                        "p2b-4f-par"))
                 (while (null p2b-4f-ready) (thread-yield))
                 t)"#,
        ),
        "t",
    );

    // Deterministically wait (without Main calling `sleep-for` and claiming
    // `p2b-4f-proc`) until `p2b-4f-par` has claimed `p2b-4f-proc` and parked in
    // `Wait::ParallelSelect`.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !ev.has_parked_parallel_select_for_test() && std::time::Instant::now() < deadline {
        let _ = eval_lexical(&mut ev, "(thread-yield)");
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert!(
        ev.has_parked_parallel_select_for_test(),
        "p2b-4f-par must observably park in Wait::ParallelSelect before sending bytes"
    );

    let out = eval_lexical(
        &mut ev,
        r#"(unwind-protect
               (let ((start (float-time)))
                 (process-send-string p2b-4f-proc "raced\n")
                 (let ((res (thread-join p2b-4f-par)))
                   (list (neomacs-thread-parallel-p p2b-4f-par)
                         res
                         (< (- (float-time) start) 2.5))))
             (when p2b-4f-proc (delete-process p2b-4f-proc)))"#,
    );
    assert!(
        hook_fired.load(std::sync::atomic::Ordering::SeqCst),
        "before_fd_wait_register hook must have fired on the parallel owner's select entry"
    );
    assert_eq!(out, "(t (\"raced\n\") t)");
}

/// Ruling 1 (`#21928`): spawning and reaping 1000 short-lived processes through
/// normal exit (`status_notify` -> `reap_exited_process`, WITHOUT `delete-process`)
/// must leave `FdWaitTable` entry count at baseline (zero entry leak).
#[test]
fn p2b_r1_e2e_spawn_and_reap_1000_processes_returns_fd_wait_table_to_baseline() {
    let mut ev = green_context();
    // Ensure Green runtime is started so `FdWaitTable` tracks live processes.
    assert_eq!(
        eval_lexical(
            &mut ev,
            r#"(thread-join (make-thread (lambda () t) "p2b-r1-boot"))"#,
        ),
        "t",
    );
    let baseline = ev.green_fd_wait_process_entry_count_for_test();

    // T2 (`#21990`): prove `FdWaitTable` actually tracks live processes while
    // they are running (`peak >= baseline + 20`), not vacuously staying at 0.
    assert_eq!(
        eval_lexical(
            &mut ev,
            r#"(progn
                 (setq r1-live-probe nil)
                 (dotimes (i 20)
                   (push (make-pipe-process :name (format "r1-probe-%d" i)
                                            :filter (lambda (_p _s) nil))
                         r1-live-probe))
                 (length r1-live-probe))"#,
        ),
        "20",
    );
    let peak = ev.green_fd_wait_process_entry_count_for_test();
    assert!(
        peak >= baseline + 20,
        "FdWaitTable must track live processes while active: baseline={baseline}, peak={peak}"
    );
    assert_eq!(
        eval_lexical(
            &mut ev,
            r#"(progn
                 (setq r1-deleted-sample (car r1-live-probe))
                 (dolist (p r1-live-probe) (delete-process p))
                 (setq r1-live-probe nil)
                 t)"#,
        ),
        "t",
    );

    // Spawn and reap 1000 short-lived processes:
    // - Batch 1: 500 real `true` subprocesses reaped purely via normal exit
    //   (`status_notify` -> `reap_exited_process`, ZERO `delete-process`).
    // - Batch 2: 500 `make-pipe-process` processes closed via `delete-process`.
    let out = eval_lexical(
        &mut ev,
        r#"(let ((reaped 0))
             ;; Batch 1: 500 real `true` subprocesses reaped via status_notify (no delete-process)
             (dotimes (_b 25)
               (let ((procs nil))
                 (dotimes (i 20)
                   (push (make-process :name (format "r1-sub-%d" i)
                                       :command '("true")
                                       :connection-type 'pipe)
                         procs))
                 (let ((spins 0))
                   (while (and (< spins 200)
                               (let ((alive nil))
                                 (dolist (p procs)
                                   (when (memq (process-status p) '(run open))
                                     (setq alive t)))
                                 alive))
                     (accept-process-output nil 0.02)
                     (setq spins (1+ spins))))
                 (accept-process-output nil 0.01)
                 (setq reaped (+ reaped (length procs)))))
             ;; Batch 2: 500 pipe processes deactivated via delete-process
             (dotimes (i 500)
               (let ((p (make-pipe-process :name (format "r1-pipe-%d" i)
                                           :filter (lambda (_p _s) nil))))
                 (delete-process p)
                 (setq reaped (1+ reaped))))
             reaped)"#,
    );
    assert_eq!(out, "1000");

    // Final sweep to reap any remaining terminal notifications.
    let _ = eval_lexical(&mut ev, "(accept-process-output nil 0.05)");
    let after = ev.green_fd_wait_process_entry_count_for_test();
    assert_eq!(
        after, baseline,
        "FdWaitTable leaked entries after spawning and reaping 1000 processes: before={baseline}, after={after}"
    );

    // R1 (`#21990`): calling `set-process-thread` on a deleted/deactivated
    // process must update the Lisp record's thread slot (matching GNU
    // `Fset_process_thread`, src/process.c:1462-1485) WITHOUT recreating a
    // leaked `FdWaitTable` entry.
    assert_eq!(
        eval_lexical(
            &mut ev,
            r#"(progn
                 (set-process-thread r1-deleted-sample (current-thread))
                 (let ((t1 (eq (process-thread r1-deleted-sample) (current-thread))))
                   (set-process-thread r1-deleted-sample nil)
                   (list t1 (process-thread r1-deleted-sample))))"#,
        ),
        "(t nil)",
    );
    let after_deleted_set_thread = ev.green_fd_wait_process_entry_count_for_test();
    assert_eq!(
        after_deleted_set_thread, baseline,
        "R1: set-process-thread on deleted process recreated a leaked FdWaitTable entry: baseline={baseline}, after={after_deleted_set_thread}"
    );
}

/// Ruling 2 & Ruling 11 T1/T5 (`#21928`/`#21990`): idle scheduler must NOT
/// busy-spin when a level-triggered ready process fd is locked to thread `X`
/// outside select while parallel owner `R` is ALREADY observably parked in
/// `Wait::ParallelSelect` (`accept-process-output nil 0.35`) BEFORE data
/// arrives (no Main pre-spawn `sleep-for`), and Main joins `R`.
#[test]
fn p2b_r2_e2e_locked_ready_fd_outside_select_bounds_idle_scheduler_polls() {
    let mut ev = green_context();
    assert_eq!(
        eval_lexical(
            &mut ev,
            r#"(progn
                 (setq r2-m (make-mutex "r2-m")
                       r2-x-parked nil
                       r2-r-started nil
                       r2-got nil)
                 (mutex-lock r2-m)
                 (setq r2-p (make-process :name "r2-locked"
                                          :command '("cat")
                                          :connection-type 'pipe
                                          :filter (lambda (_p s) (push s r2-got))))
                 (setq r2-x (make-thread
                             (lambda ()
                               (setq r2-x-parked t)
                               (mutex-lock r2-m)
                               (mutex-unlock r2-m))
                             "r2-owner-x"))
                 (while (null r2-x-parked) (thread-yield))
                 (set-process-thread r2-p r2-x)
                 ;; Spawn parallel waiter R BEFORE sending any data so R parks
                 ;; in `Wait::ParallelSelect` and ONLY the idle scheduler sees
                 ;; `r2-p`'s readiness (no Main `MainNative` pre-withhold!).
                 (let ((fn (byte-compile
                            (lambda ()
                              (setq r2-r-started t)
                              (accept-process-output nil 0.35)))))
                   (setq r2-r (neomacs-make-parallel-thread fn "r2-waiter-r")))
                 (while (null r2-r-started) (thread-yield))
                 t)"#,
        ),
        "t",
    );

    // Deterministically wait until R is observably parked in `Wait::ParallelSelect`.
    let parks_before = ev.green_parallel_select_parks_for_test();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !ev.has_parked_parallel_select_for_test() && std::time::Instant::now() < deadline {
        let _ = eval_lexical(&mut ev, "(thread-yield)");
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert!(
        ev.has_parked_parallel_select_for_test(),
        "R must observably park in Wait::ParallelSelect before data is sent"
    );
    let parks_after = ev.green_parallel_select_parks_for_test();
    assert!(
        parks_after >= 1 && parks_after >= parks_before,
        "ParkWait::Select must have parked R: before={parks_before}, after={parks_after}"
    );

    ev.reset_green_select_poll_iterations_for_test();
    let out = eval_lexical(
        &mut ev,
        r#"(unwind-protect
               (progn
                 ;; Write data to `r2-p` ONLY AFTER R is parked in ParallelSelect
                 ;; and while owner `r2-x` is blocked on `r2-m` (outside select).
                 (process-send-string r2-p "ready-locked-data\n")
                 (let ((res (thread-join r2-r)))
                   (list (neomacs-thread-parallel-p r2-r) res r2-got)))
             (mutex-unlock r2-m)
             (thread-join r2-x)
             (when r2-p (delete-process r2-p)))"#,
    );
    let polls = ev.green_select_poll_iterations_for_test();
    assert_eq!(out, "(t nil nil)");
    assert!(
        (1..30).contains(&polls),
        "idle scheduler poll iterations out of bounds on locked ready fd outside select: poll_iterations={polls} (expected 1..30)"
    );
}

/// Ruling 3 (`#21928`): `just-this-one` (`accept-process-output p 2 nil t`) on
/// an unlocked live process must wake promptly and return `t` even when sibling
/// thread `B` holds `waiting_thread` via `(accept-process-output nil 2)` and
/// reads the bytes (`GNU src/process.c:5605-5610, 5869, 6190`).
#[test]
fn p2b_r3_e2e_just_this_one_unlocked_proc_wakes_and_returns_t() {
    let mut ev = green_context();
    let parks_before = ev.green_parallel_select_parks_for_test();
    let out = eval_lexical(
        &mut ev,
        r#"(progn
             (setq r3-log nil
                   r3-b-res nil
                   r3-a-res nil
                   r3-b-started nil
                   r3-a-started nil
                   r3-p (make-process :name "r3-jto"
                                      :command '("cat")
                                      :connection-type 'pipe
                                      :filter (lambda (_proc out)
                                                (push (cons (thread-name (current-thread)) out) r3-log))))
             (unwind-protect
                 (progn
                   (set-process-thread r3-p nil)
                   (let* ((fb (byte-compile
                               (lambda ()
                                 (setq r3-b-started t)
                                 (setq r3-b-res (accept-process-output nil 3)))))
                          (fa (byte-compile
                               (lambda ()
                                 (setq r3-a-started t)
                                 (setq r3-a-res (accept-process-output r3-p 3 nil t)))))
                          (tb (neomacs-make-parallel-thread fb "r3-tb"))
                          (ta (neomacs-make-parallel-thread fa "r3-ta")))
                     (while (or (null r3-b-started) (null r3-a-started))
                       (thread-yield))
                     (sleep-for 0.05)
                     (let ((t0 (float-time)))
                       (process-send-string r3-p "hello\n")
                       (thread-join ta)
                       (let ((ta-dt (- (float-time) t0)))
                         ;; Send one more byte in case `ta` read the first so `tb` finishes promptly too.
                         (process-send-string r3-p "done\n")
                         (thread-join tb)
                         (list (neomacs-thread-parallel-p ta)
                               (neomacs-thread-parallel-p tb)
                               r3-a-res
                               (< ta-dt 1.5))))))
               (when r3-p (delete-process r3-p))))"#,
    );
    assert_eq!(out, "(t t t t)");
    assert!(
        ev.green_parallel_select_parks_for_test() > parks_before,
        "Ruling 11 T5: r3 must exercise ParkWait::Select"
    );
}

/// Ruling 4 & Ruling 11 T4/T5 (`#21928`/`#21990`): `waiting_thread` gates who
/// reads across ALL read paths (including `MainNative` / `Block`). When
/// byte-compiled parallel owner `P` observably parks first in
/// `(accept-process-output nil 3)` claiming unlocked `p` (synchronized via
/// `has_parked_parallel_select_for_test`, zero fixed sleep race), and Main then
/// runs `(sleep-for 0.35)`, `P` reads `p` and `p`'s filter runs with
/// `(eq (current-thread) P)` (NOT Main).
#[test]
fn p2b_r4_e2e_parallel_claimer_runs_filter_not_main_sleep_for() {
    let mut ev = green_context();
    let parks_before = ev.green_parallel_select_parks_for_test();
    assert_eq!(
        eval_lexical(
            &mut ev,
            r#"(progn
                 (setq r4-filter-threads nil
                       r4-p-started nil
                       r4-p-res nil
                       r4-p (make-process :name "r4-claim"
                                          :command '("/bin/sh" "-c" "IFS= read -r _go; sleep 0.08; printf hi; sleep 0.2")
                                          :connection-type 'pipe
                                          :filter (lambda (_proc out)
                                                    (push (cons (thread-name (current-thread)) out)
                                                          r4-filter-threads))))
                 (set-process-thread r4-p nil)
                 (let ((fp (byte-compile
                            (lambda ()
                              (setq r4-p-started t)
                              (setq r4-p-res (accept-process-output nil 10))))))
                   (setq r4-tp (neomacs-make-parallel-thread fp "r4-worker-P")))
                 (while (null r4-p-started) (thread-yield))
                 t)"#,
        ),
        "t",
    );

    // Deterministically wait until `r4-tp` has claimed `r4-p` and parked in
    // `Wait::ParallelSelect` before releasing `r4-p`'s stdin gate and having
    // Main enter `(sleep-for 0.35)`.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !ev.has_parked_parallel_select_for_test() && std::time::Instant::now() < deadline {
        let _ = eval_lexical(&mut ev, "(thread-yield)");
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert!(
        ev.has_parked_parallel_select_for_test(),
        "r4-worker-P must observably park in Wait::ParallelSelect before Main sleeps"
    );
    assert!(
        ev.green_parallel_select_parks_for_test() > parks_before,
        "Ruling 11 T5: r4 must exercise ParkWait::Select"
    );

    let out = eval_lexical(
        &mut ev,
        r#"(unwind-protect
               (progn
                 (process-send-string r4-p "go\n")
                 (sleep-for 0.35)
                 (thread-join r4-tp)
                 (list (neomacs-thread-parallel-p r4-tp) r4-p-res r4-filter-threads))
             (when r4-p (delete-process r4-p)))"#,
    );
    assert_eq!(out, "(t t ((\"r4-worker-P\" . \"hi\")))");
}

/// Ruling 11 (`#21928`/`#21990`): Byte-compiled parallel variants of Rows 4d &
/// 4e proving `(neomacs-thread-parallel-p w)` is `t` AND `ParkWait::Select`
/// actually parked (`green_parallel_select_parks_for_test() > before`).
#[test]
fn p2b_r11_byte_compiled_row4d_and_row4e_exercise_parallel_select() {
    let mut ev = green_context();
    let parks_before_4d = ev.green_parallel_select_parks_for_test();
    let out_4d = eval_lexical(
        &mut ev,
        r#"(progn
             (setq r11-4d-got nil
                   r11-4d-ready nil
                   r11-4d-p nil
                   r11-4d-w nil)
             (unwind-protect
                 (progn
                   (setq r11-4d-p (make-process :name "r11-4d" :command '("cat") :connection-type 'pipe
                                                :filter (lambda (_p s)
                                                          (push (cons (eq (current-thread) r11-4d-w) s)
                                                                r11-4d-got))))
                   (let ((fn (byte-compile
                              (lambda ()
                                (setq r11-4d-ready t)
                                (let ((i 0))
                                  (while (and (null r11-4d-got) (< i 20))
                                    (accept-process-output nil 0.15)
                                    (setq i (1+ i))))
                                (copy-sequence r11-4d-got)))))
                     (setq r11-4d-w (neomacs-make-parallel-thread fn "r11-4d-bc")))
                   (while (null r11-4d-ready) (thread-yield))
                   (sleep-for 0.05)
                   (let ((start (float-time)))
                     (set-process-thread r11-4d-p r11-4d-w)
                     (process-send-string r11-4d-p "bc-xfer\n")
                     (let ((res (thread-join r11-4d-w)))
                       (list (neomacs-thread-parallel-p r11-4d-w)
                             (process-thread r11-4d-p)
                             res
                             (< (- (float-time) start) 2.5)))))
               (when r11-4d-p (delete-process r11-4d-p))))"#,
    );
    assert_eq!(out_4d, "(t nil ((t . \"bc-xfer\n\")) t)");
    assert!(
        ev.green_parallel_select_parks_for_test() > parks_before_4d,
        "Ruling 11 T5: row 4d must exercise ParkWait::Select"
    );

    let parks_before_4e = ev.green_parallel_select_parks_for_test();
    let out_4e = eval_lexical(
        &mut ev,
        r#"(progn
             (setq r11-4e-got nil
                   r11-4e-m (make-mutex "r11-4e-m")
                   r11-4e-owner-ready nil
                   r11-4e-reader-ready nil
                   r11-4e-p nil
                   r11-4e-owner nil
                   r11-4e-reader nil)
             (unwind-protect
                 (progn
                   (mutex-lock r11-4e-m)
                   (setq r11-4e-p (make-process :name "r11-4e" :command '("cat") :connection-type 'pipe
                                                :filter (lambda (_p s)
                                                          (push (cons (eq (current-thread) r11-4e-reader) s)
                                                                r11-4e-got))))
                   (setq r11-4e-owner (make-thread
                                       (byte-compile
                                        (lambda ()
                                          (setq r11-4e-owner-ready t)
                                          (mutex-lock r11-4e-m)
                                          (mutex-unlock r11-4e-m)))
                                       "r11-4e-owner"))
                   (while (null r11-4e-owner-ready) (thread-yield))
                   (set-process-thread r11-4e-p r11-4e-owner)
                   (setq r11-4e-reader
                         (neomacs-make-parallel-thread
                          (byte-compile
                           (lambda ()
                             (setq r11-4e-reader-ready t)
                             (let ((i 0))
                               (while (and (null r11-4e-got) (< i 20))
                                 (accept-process-output nil 0.15)
                                 (setq i (1+ i))))
                             (copy-sequence r11-4e-got)))
                          "r11-4e-reader-bc"))
                   (while (null r11-4e-reader-ready) (thread-yield))
                   (sleep-for 0.05)
                   (let ((start (float-time)))
                     (process-send-string r11-4e-p "bc-after-die\n")
                     (sleep-for 0.05)
                     (let ((before-death (copy-sequence r11-4e-got)))
                       (mutex-unlock r11-4e-m)
                       (thread-join r11-4e-owner)
                       (let ((res (thread-join r11-4e-reader)))
                         (list (neomacs-thread-parallel-p r11-4e-reader)
                               before-death
                               (process-thread r11-4e-p)
                               res
                               (< (- (float-time) start) 2.5))))))
               (when r11-4e-p (delete-process r11-4e-p))))"#,
    );
    assert_eq!(out_4e, "(t nil nil ((t . \"bc-after-die\n\")) t)");
    assert!(
        ev.green_parallel_select_parks_for_test() > parks_before_4e,
        "Ruling 11 T5: row 4e must exercise ParkWait::Select"
    );
}

/// D1 (`#21990`): `:nowait t` TCP connect locked to thread `X` outside select
/// must NOT busy-spin the idle scheduler on writable `EPOLLOUT` while parallel
/// waiter `R` parks in `(accept-process-output nil 0.35)`, and MUST complete
/// cleanly (`'open` + sentinel) once `X` enters select.
#[test]
fn p2b_d1_e2e_nowait_connect_locked_outside_select_bounds_polls_and_completes() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback listener");
    let port = listener.local_addr().expect("listener addr").port();

    let mut ev = green_context();
    assert_eq!(
        eval_lexical(
            &mut ev,
            &format!(
                r#"(progn
                     (setq d1-m (make-mutex "d1-m")
                           d1-x-parked nil
                           d1-r-started nil
                           d1-sentinel nil
                           d1-status-after-x nil)
                     (mutex-lock d1-m)
                     (setq d1-x (make-thread
                                 (lambda ()
                                   (setq d1-x-parked t)
                                   (mutex-lock d1-m)
                                   (mutex-unlock d1-m)
                                   (let ((i 0))
                                     (while (and (eq (process-status d1-net) 'connect) (< i 40))
                                       (accept-process-output d1-net 0.1)
                                       (setq i (1+ i))))
                                   (setq d1-status-after-x (process-status d1-net)))
                                 "d1-owner-x"))
                     (while (null d1-x-parked) (thread-yield))
                     (setq d1-net (make-network-process
                                   :name "d1-nowait"
                                   :host "127.0.0.1"
                                   :service {port}
                                   :nowait t
                                   :sentinel (lambda (_p ev)
                                               (push (cons (thread-name (current-thread)) ev)
                                                     d1-sentinel))))
                     (set-process-thread d1-net d1-x)
                     (let ((fn (byte-compile
                                (lambda ()
                                  (setq d1-r-started t)
                                  (accept-process-output nil 0.35)))))
                       (setq d1-r (neomacs-make-parallel-thread fn "d1-waiter-r")))
                     (while (null d1-r-started) (thread-yield))
                     (process-status d1-net))"#,
            ),
        ),
        "connect",
    );

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !ev.has_parked_parallel_select_for_test() && std::time::Instant::now() < deadline {
        let _ = eval_lexical(&mut ev, "(thread-yield)");
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert!(
        ev.has_parked_parallel_select_for_test(),
        "d1-waiter-r must observably park in Wait::ParallelSelect"
    );

    ev.reset_green_select_poll_iterations_for_test();
    let mid = eval_lexical(
        &mut ev,
        r#"(let ((res (thread-join d1-r)))
             (list (neomacs-thread-parallel-p d1-r) res (process-status d1-net) d1-sentinel))"#,
    );
    let polls = ev.green_select_poll_iterations_for_test();
    assert_eq!(mid, "(t nil connect nil)");
    assert!(
        (1..30).contains(&polls),
        "D1: idle scheduler poll iterations out of bounds on locked :nowait writable socket: poll_iterations={polls} (expected 1..30)"
    );

    // Unlock X so it enters select, re-arms `d1-net`, and completes the connect.
    let done = eval_lexical(
        &mut ev,
        r#"(unwind-protect
               (progn
                 (mutex-unlock d1-m)
                 (thread-join d1-x)
                 (list d1-status-after-x d1-sentinel))
             (when d1-net (delete-process d1-net)))"#,
    );
    drop(listener);
    assert_eq!(done, "(open ((\"d1-owner-x\" . \"open\n\")))");
}

/// D2 (`#21990` / `#22033`): Child-status `pidfd` must NEVER be withheld when a
/// locked process's stdout is withheld (`GNU status_notify`, `src/process.c:7873-7940`).
///
/// Proves BOTH:
/// 1. Poller-level (without any 100ms timer-slice fallback): after `d2-p`
///    (locked to out-of-select thread `X`) writes unread stdout and parallel
///    waiter `R` triggers `SchedulerWithholdTable::withhold_processes` on
///    `d2-p`, `d2-p`'s child-status `pidfd` remains unmasked on the OS poller
///    and delivers `events.child_status_processes` promptly on `d2-p` exit.
/// 2. Elisp E2E (GNU `status_notify` drain, `src/process.c:7896-7911`): Main
///    drains `"locked-stdout"` through `:filter` on `main-thread` AND runs
///    `:sentinel` (`"finished\n"`) on `main-thread` while `X` stays outside select.
#[test]
fn p2b_d2_e2e_locked_process_exit_status_visible_to_main_while_owner_outside_select() {
    let mut ev = green_context();
    let parks_before = ev.green_parallel_select_parks_for_test();
    assert_eq!(
        eval_lexical(
            &mut ev,
            r#"(progn
                 (setq d2-m (make-mutex "d2-m")
                       d2-x-parked nil
                       d2-r-started nil
                       d2-filter-got nil
                       d2-sentinel nil)
                 (mutex-lock d2-m)
                 (setq d2-x (make-thread
                             (lambda ()
                               (setq d2-x-parked t)
                               (mutex-lock d2-m)
                               (mutex-unlock d2-m))
                             "d2-owner-x"))
                 (while (null d2-x-parked) (thread-yield))
                 (setq d2-p (make-process
                             :name "d2-locked-exit"
                             :command '("/bin/sh" "-c" "printf locked-stdout; sleep 0.35; exit 0")
                             :connection-type 'pipe
                             :filter (lambda (_p s)
                                       (push (cons (eq (current-thread) main-thread) s)
                                             d2-filter-got))
                             :sentinel (lambda (_p ev)
                                         (push (cons (eq (current-thread) main-thread) ev)
                                               d2-sentinel))))
                 (set-process-thread d2-p d2-x)
                 ;; Park parallel waiter R so stdout arrival withholds `d2-p`'s
                 ;; stdout pipe while `d2-x` stays outside select and `d2-p` is
                 ;; still running (`sleep 0.35`).
                 (let ((fn (byte-compile
                            (lambda ()
                              (setq d2-r-started t)
                              (accept-process-output nil 0.12)))))
                   (setq d2-r (neomacs-make-parallel-thread fn "d2-waiter-r")))
                 (while (null d2-r-started) (thread-yield))
                 t)"#,
        ),
        "t",
    );

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while !ev.has_parked_parallel_select_for_test() && std::time::Instant::now() < deadline {
        let _ = eval_lexical(&mut ev, "(thread-yield)");
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert!(
        ev.green_parallel_select_parks_for_test() > parks_before,
        "D2: waiter R must park in Wait::ParallelSelect while d2-p is locked to X"
    );

    // Join R (after its 0.12s wait withheld `d2-p`'s stdout fd).
    assert_eq!(eval_lexical(&mut ev, "(progn (thread-join d2-r) t)"), "t");

    // On Linux, directly observe the OS poller (`ProcessesOnly`, no 100ms
    // timer-slice fallback) when `d2-p` exits ~230ms later: `pidfd`
    // (`child_status_processes`) MUST fire with `d2-p`'s pid even while
    // `d2-p`'s stdout fd is withheld. Other Unix platforms (e.g. macOS)
    // deliberately use the SIGCHLD self-pipe rather than a per-child
    // `ChildStatusSource` (`process/sys/mod.rs`), so they do not populate
    // `events.child_status_processes`; they verify the GNU-visible contract
    // directly in the Elisp E2E `accept-process-output` block below.
    #[cfg(target_os = "linux")]
    {
        let d2_pid = ev
            .eval_str("d2-p")
            .expect("d2-p bound")
            .as_process_id()
            .expect("d2-p is a process");
        let wait_start = std::time::Instant::now();
        let mut saw_child_status = false;
        while wait_start.elapsed() < std::time::Duration::from_millis(1200) {
            let rem = std::time::Duration::from_millis(1200).saturating_sub(wait_start.elapsed());
            if let Some(events) = ev.processes().wait_backend.wait_for_events(
                ev.processes().process_map(),
                rem,
                neovm_eval::emacs_core::eval::data::process_state::ProcessWaitBackendInterest::ProcessesOnly,
            ) {
                if events.child_status_processes.contains(&d2_pid) {
                    saw_child_status = true;
                    break;
                }
            }
        }
        assert!(
            saw_child_status,
            "D2: locked process's child-status pidfd must remain unmasked on the OS poller while stdout is withheld"
        );
    }

    let out = eval_lexical(
        &mut ev,
        r#"(unwind-protect
               (progn
                 ;; Main runs `status_notify` (`src/process.c:7896-7911`),
                 ;; draining remaining `"locked-stdout"` through `:filter` on
                 ;; Main and running `:sentinel` (`"finished\n"`) on Main!
                 (let ((t0 (float-time)))
                   (accept-process-output nil 2.5)
                   (list (process-status d2-p)
                         d2-filter-got
                         d2-sentinel
                         (< (- (float-time) t0) 1.2))))
             (mutex-unlock d2-m)
             (thread-join d2-x)
             (when d2-p (delete-process d2-p)))"#,
    );
    assert_eq!(
        out,
        "(exit ((t . \"locked-stdout\")) ((t . \"finished\n\")) t)"
    );
}

/// D4 r9 (`#22312`, `#22368` B2 + N2, attested GNU Emacs 31.1
/// `src/process.c:5265-5268, 5372, 5605-5610, 682-692`):
/// 1. WHILE worker T is parked inside a nested JTO wait `(accept-process-output
///    d4-q 0.15 nil t)` inside `d4-p`'s filter, `d4-p` stays claimed by T (so
///    neither T nor parked sibling S reads `chunk2\n` during the nested wait,
///    and `d4-p` is withheld on the OS poller with zero busy-spin).
/// 2. ON EXIT of the nested wait, attested GNU 31.1 `clear_waiting_thread_info()`
///    only clears `waiting_thread = NULL` without waking already-parked sibling
///    S early: S sleeps out its full 0.9s while T's outer wait re-claims
///    `d4-p` and reads `chunk2\n` on T.
/// 3. Part 2 (N2): When nested exit leaves `d4-p2` unclaimed and readable with
///    NO sibling claimant and T executes a 0.2s busy Lisp window inside its
///    filter while Main is parked in `(thread-join d4-t2)` running the idle OS
///    poller, `d4-p2` MUST stay withheld (zero busy-spin: `polls < 100`,
///    `parks_delta < 25`) until T's outer wait re-claims and reads `chunk2\n`.
#[test]
fn p2b_d4_e2e_nested_jto_wait_withholds_during_wait_and_clears_on_exit() {
    let mut ev = green_context();
    let parks_before = ev.green_parallel_select_parks_for_test();
    assert_eq!(
        eval_lexical(
            &mut ev,
            r#"(progn
                 (setq d4-p (make-process
                             :name "d4-p"
                             :command '("cat")
                             :connection-type 'pipe
                             :filter (lambda (proc s)
                                       (push (cons (thread-name (current-thread)) s) d4-p-log)
                                       (when (and (null d4-nested-ran)
                                                  (string-match-p "chunk1" s))
                                         (setq d4-nested-ran t)
                                         (process-send-string proc "chunk2\n")
                                         (let ((before (length d4-p-log)))
                                           (accept-process-output d4-q 0.15 nil t)
                                           (setq d4-p-grew-during-nested
                                                 (> (length d4-p-log) before))))))
                       d4-q (make-process
                             :name "d4-q"
                             :command '("cat")
                             :connection-type 'pipe
                             :filter (lambda (_p _s) nil))
                       d4-p-log nil
                       d4-nested-ran nil
                       d4-p-grew-during-nested 'unset
                       d4-t-started nil
                       d4-t-done-at 0.0
                       d4-s-started nil
                       d4-s-woke-at 0.0)
                 (set-process-thread d4-p nil)
                 (set-process-thread d4-q nil)
                 (let ((fn-t (byte-compile
                              (lambda ()
                                (setq d4-t-started t)
                                (let ((i 0))
                                  (while (and (< (length d4-p-log) 2) (< i 40))
                                    (accept-process-output nil 0.1)
                                    (setq i (1+ i))))
                                (setq d4-t-done-at (float-time))
                                t))))
                   (setq d4-t (neomacs-make-parallel-thread fn-t "d4-worker-T")))
                 (while (null d4-t-started) (thread-yield))
                 t)"#,
        ),
        "t",
    );

    // Wait for T to park in `Wait::ParallelSelect` (owning `waiting_thread` on
    // `d4-p` and `d4-q`) before spawning sibling S.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while !ev.has_parked_parallel_select_for_test() && std::time::Instant::now() < deadline {
        let _ = eval_lexical(&mut ev, "(thread-yield)");
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert!(
        ev.green_parallel_select_parks_for_test() > parks_before,
        "D4: worker T must enter Wait::ParallelSelect before sibling S spawns"
    );

    let _ = eval_lexical(
        &mut ev,
        r#"(progn
             (let ((fn-s (byte-compile
                          (lambda ()
                            (setq d4-s-started t)
                            (accept-process-output nil 0.9)
                            (setq d4-s-woke-at (float-time))))))
               (setq d4-s (neomacs-make-parallel-thread fn-s "d4-sibling-S")))
             (while (null d4-s-started) (thread-yield))
             (sleep-for 0.05))"#,
    );

    ev.reset_green_select_poll_iterations_for_test();
    let parks_before_nested = ev.green_parallel_select_parks_for_test();

    let out = eval_lexical(
        &mut ev,
        r#"(unwind-protect
               (progn
                 ;; Trigger chunk 1 on `d4-p`; T handles it, sends chunk 2,
                 ;; runs nested JTO wait on `d4-q` (0.15s) keeping `d4-p`
                 ;; withheld WITHOUT spinning, then clears claims on nested
                 ;; wait exit (attested GNU 31.1 `clear_waiting_thread_info`):
                 ;; already-parked S stays asleep for its full 0.9s while T's
                 ;; outer wait re-claims `d4-p` and reads chunk 2 on T!
                 (process-send-string d4-p "chunk1\n")
                 (thread-join d4-t)
                 (thread-join d4-s)
                 (list d4-nested-ran
                       d4-p-grew-during-nested
                       (> d4-s-woke-at d4-t-done-at)
                       (nreverse d4-p-log)))
             (when d4-p (delete-process d4-p))
             (when d4-q (delete-process d4-q)))"#,
    );
    let polls_during = ev.green_select_poll_iterations_for_test();
    let parks_delta = ev.green_parallel_select_parks_for_test() - parks_before_nested;
    eprintln!(
        "[p2b_d4_part1] GREEN polls_during={polls_during} parks_delta={parks_delta} (bounds: polls<100, parks<25)"
    );
    assert_eq!(
        out,
        "(t nil t ((\"d4-worker-T\" . \"chunk1\n\") (\"d4-worker-T\" . \"chunk2\n\")))"
    );
    assert!(
        polls_during < 100 && parks_delta < 25,
        "N3/B2: nested JTO wait on d4-q must withhold readable d4-p instead of spinning T (polls={polls_during}, parks_delta={parks_delta})"
    );

    // Part 2 (N2 `#22368`): Without a sibling claimant, after the nested JTO
    // wait exits leaving `d4-p2` unclaimed with unread `chunk2\n`, run a 0.2s
    // busy Lisp window inside `d4-p2`'s filter while Main is parked in
    // `(thread-join d4-t2)` running the idle OS poller. Any regression that
    // re-arms an unclaimed withheld fd inside `release_waiter` will spin here!
    ev.reset_green_select_poll_iterations_for_test();
    let parks_before_p2 = ev.green_parallel_select_parks_for_test();
    let reclaim_out = eval_lexical(
        &mut ev,
        r#"(unwind-protect
               (progn
                 (setq d4-p2-log nil
                       d4-p2-nested-ran nil
                       d4-p2-post-iters 0
                       d4-p2 (make-process
                              :name "d4-p2"
                              :command '("cat")
                              :connection-type 'pipe
                              :filter (lambda (proc s)
                                        (push (cons (thread-name (current-thread)) s) d4-p2-log)
                                        (when (and (null d4-p2-nested-ran)
                                                   (string-match-p "chunk1" s))
                                          (setq d4-p2-nested-ran t)
                                          (process-send-string proc "chunk2\n")
                                          (accept-process-output d4-q2 0.05 nil t)
                                          ;; N2 0.2s busy window after nested exit
                                          ;; while `d4-p2` is unclaimed + readable.
                                          (let ((deadline (+ (float-time) 0.2))
                                                (n 0))
                                            (while (< (float-time) deadline)
                                              (setq n (1+ n)))
                                            (setq d4-p2-post-iters n)))))
                       d4-q2 (make-process
                              :name "d4-q2"
                              :command '("cat")
                              :connection-type 'pipe
                              :filter (lambda (_p _s) nil))
                       d4-t2-started nil)
                 (set-process-thread d4-p2 nil)
                 (set-process-thread d4-q2 nil)
                 (let ((fn-t2 (byte-compile
                               (lambda ()
                                 (setq d4-t2-started t)
                                 (let ((i 0))
                                   (while (and (< (length d4-p2-log) 2) (< i 40))
                                     (accept-process-output nil 0.1)
                                     (setq i (1+ i))))
                                 t))))
                   (setq d4-t2 (neomacs-make-parallel-thread fn-t2 "d4-reclaim-T")))
                 (while (null d4-t2-started) (thread-yield))
                 (sleep-for 0.05)
                 (process-send-string d4-p2 "chunk1\n")
                 (thread-join d4-t2)
                 (list (> d4-p2-post-iters 0) (nreverse d4-p2-log)))
             (when d4-p2 (delete-process d4-p2))
             (when d4-q2 (delete-process d4-q2)))"#,
    );
    let polls_during_p2 = ev.green_select_poll_iterations_for_test();
    let parks_delta_p2 = ev.green_parallel_select_parks_for_test() - parks_before_p2;
    eprintln!(
        "[p2b_d4_part2] GREEN polls_during={polls_during_p2} parks_delta={parks_delta_p2} (bounds: polls<100, parks<25)"
    );
    assert_eq!(
        reclaim_out,
        "(t ((\"d4-reclaim-T\" . \"chunk1\n\") (\"d4-reclaim-T\" . \"chunk2\n\")))"
    );
    assert!(
        polls_during_p2 < 100 && parks_delta_p2 < 25,
        "N2: unclaimed withheld d4-p2 after nested wait exit must not spin idle poller during 0.2s filter window (polls={polls_during_p2}, parks_delta={parks_delta_p2})"
    );
}

/// B1 parallel-S E2E (`#22368`): Main holds mutex `b1-m` and claims unlocked
/// `b1-p` first while byte-compiled parallel owner `S` parks in
/// `Wait::ParallelSelect` (`(accept-process-output nil 2)`), wakes on `"x\n"`
/// from `S`-locked `b1-r`, and blocks on `b1-m` (`Wait::Mutex`) inside `b1-r`'s
/// filter while still registered in `FdWaitTable`. When Main's 0.30s wait
/// exits, `release_waiter(Main)` MUST NOT transfer `b1-p` to unparked parallel
/// `S`, so Main sends `"y\n"` to `b1-p` and reads `"y\n"` cleanly without
/// starving or deadlocking.
#[cfg(unix)]
#[test]
fn p2b_r9_b1_e2e_release_never_hands_off_to_unparked_parallel_filter_waiter() {
    let mut ev = green_context();
    let parks_before = ev.green_parallel_select_parks_for_test();
    let out = eval_lexical(
        &mut ev,
        r#"(let ((main (current-thread)))
             (setq b1-m (make-mutex "b1-m")
                   b1-go (make-mutex "b1-go")
                   b1-p-log nil
                   b1-s-in-filter nil
                   b1-p nil
                   b1-r nil
                   b1-s nil)
             (mutex-lock b1-m)
             (mutex-lock b1-go)
             (unwind-protect
                 (progn
                   (setq b1-p
                         (make-process
                          :name "b1-p"
                          :command '("cat")
                          :connection-type 'pipe
                          :filter (lambda (_p s)
                                    (push (cons (if (eq (current-thread) main) 'main 'worker) s)
                                          b1-p-log))))
                   (setq b1-r
                         (make-process
                          :name "b1-r"
                          :command '("cat")
                          :connection-type 'pipe
                          :filter (lambda (_p _s)
                                    (setq b1-s-in-filter t)
                                    (mutex-lock b1-m)
                                    (mutex-unlock b1-m))))
                   (set-process-thread b1-p nil)
                   (let ((fn-s (byte-compile
                                (lambda ()
                                  (mutex-lock b1-go)
                                  (mutex-unlock b1-go)
                                  (accept-process-output nil 2)))))
                     (setq b1-s (neomacs-make-parallel-thread fn-s "b1-parallel-S")))
                   (set-process-thread b1-r b1-s)
                   (run-at-time 0.03 nil (lambda ()
                                           (mutex-unlock b1-go)
                                           (thread-yield)))
                   (run-at-time 0.12 nil (lambda ()
                                           (process-send-string b1-r "x\n")
                                           (thread-yield)))
                   (accept-process-output b1-p 0.30)
                   (process-send-string b1-p "y\n")
                   (let ((i 0))
                     (while (and (null b1-p-log) (< i 12))
                       (accept-process-output b1-p 0.05)
                       (setq i (1+ i))))
                   (list (neomacs-thread-parallel-p b1-s)
                         b1-s-in-filter
                         (nreverse b1-p-log)))
               (ignore-errors (mutex-unlock b1-go))
               (ignore-errors (mutex-unlock b1-m))
               (when b1-s (thread-join b1-s))
               (when b1-p (delete-process b1-p))
               (when b1-r (delete-process b1-r))))"#,
    );
    let parks_delta = ev.green_parallel_select_parks_for_test() - parks_before;
    eprintln!("[p2b_r9_b1] GREEN parks_delta={parks_delta} out={out}");
    assert_eq!(out, "(t t ((main . \"y\n\")))");
    assert!(
        parks_delta > 0,
        "B1 parallel-S E2E must actually park S in Wait::ParallelSelect (parks_delta={parks_delta})"
    );
}

/// P2b r6/r8 (`#22127` LOW-1, `#22312`): while a process filter runs active
/// Lisp computation (`Wait::ParallelActive`, before exiting its enclosing
/// `wait_reading_process_output`) with claimed `low1-p` level-readable and
/// sibling `S` parked in `ParallelSelect`, `low1-p` MUST stay withheld (zero
/// level-triggered idle-scheduler busy-spin) and `T` MUST still deliver chunk 2
/// once the filter returns to its outer wait (matching GNU 31.1).
#[cfg(unix)]
#[test]
fn p2b_r6_low1_active_filter_lisp_withholds_ready_fd_without_spin() {
    let mut ev = green_context();
    let parks_before = ev.green_parallel_select_parks_for_test();

    assert_eq!(
        eval_lexical(
            &mut ev,
            r#"(progn
                 (setq low1-p (make-process
                               :name "low1-p"
                               :command '("cat")
                               :connection-type 'pipe
                               :filter (lambda (proc chunk)
                                         (push (cons (thread-name (current-thread)) chunk) low1-p-log)
                                         (when (string= chunk "chunk1\n")
                                           (process-send-string proc "chunk2\n")
                                           ;; Active filter Lisp (`Wait::ParallelActive`,
                                           ;; enclosing wait has NOT exited) while low1-p
                                           ;; stays level-readable and sibling S stays
                                           ;; parked in ParallelSelect.
                                           (let ((deadline (+ (float-time) 0.2))
                                                 (n 0))
                                             (while (< (float-time) deadline)
                                               (setq n (1+ n)))
                                             (setq low1-post-iters n
                                                   low1-window-end (float-time))))))
                       low1-p-log nil
                       low1-post-iters 0
                       low1-window-end 0.0
                       low1-s-woke-at 0.0
                       low1-t-started nil
                       low1-s-started nil)
                 (set-process-thread low1-p nil)
                 (let ((fn-t (byte-compile
                              (lambda ()
                                (setq low1-t-started t)
                                (let ((i 0))
                                  (while (and (< (length low1-p-log) 2) (< i 40))
                                    (accept-process-output nil 0.1)
                                    (setq i (1+ i))))
                                t))))
                   (setq low1-t (neomacs-make-parallel-thread fn-t "low1-worker-T")))
                 (while (null low1-t-started) (thread-yield))
                 t)"#,
        ),
        "t",
    );

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while !ev.has_parked_parallel_select_for_test() && std::time::Instant::now() < deadline {
        let _ = eval_lexical(&mut ev, "(thread-yield)");
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert!(ev.green_parallel_select_parks_for_test() > parks_before);

    let _ = eval_lexical(
        &mut ev,
        r#"(progn
             (let ((fn-s (byte-compile
                          (lambda ()
                            (setq low1-s-started t)
                            (accept-process-output nil 0.9)
                            (setq low1-s-woke-at (float-time))))))
               (setq low1-s (neomacs-make-parallel-thread fn-s "low1-sibling-S")))
             (while (null low1-s-started) (thread-yield)))"#,
    );
    assert!(
        ev.has_parked_parallel_select_for_test(),
        "NIT-C: parallel select waiter must be parked before measured window"
    );

    ev.reset_green_select_poll_iterations_for_test();
    let parks_before_window = ev.green_parallel_select_parks_for_test();

    let out = eval_lexical(
        &mut ev,
        r#"(unwind-protect
               (progn
                 (process-send-string low1-p "chunk1\n")
                 (thread-join low1-t)
                 (thread-join low1-s)
                 (list (> low1-post-iters 0)
                       (> low1-s-woke-at low1-window-end)
                       (nreverse low1-p-log)))
             (when low1-p (delete-process low1-p)))"#,
    );
    let polls_during = ev.green_select_poll_iterations_for_test();
    let parks_delta = ev.green_parallel_select_parks_for_test() - parks_before_window;
    eprintln!(
        "[p2b_r6_low1] GREEN polls_during={polls_during} parks_delta={parks_delta} (bounds: polls<100, parks<25)"
    );
    assert_eq!(
        out,
        "(t t ((\"low1-worker-T\" . \"chunk1\n\") (\"low1-worker-T\" . \"chunk2\n\")))"
    );
    assert!(
        polls_during < 100 && parks_delta < 25,
        "LOW-1: post-nested filter Lisp must keep ready outer fd withheld instead of spinning (polls={polls_during}, parks_delta={parks_delta})"
    );
}

/// P2b r6 (`#22127` LOW-2): when a process filter holding outer `Any` claim on
/// `low2-p` blocks in contended `(mutex-lock low2-mx)` (`Wait::Mutex`, not
/// parked in select) while `low2-p` becomes readable and sibling `S` is parked
/// in `ParallelSelect`, the idle scheduler MUST withhold `low2-p` (zero spin)
/// and `T` MUST still receive chunk 2 once the mutex unlocks.
#[cfg(unix)]
#[test]
fn p2b_r6_low2_filter_contended_mutex_lock_withholds_ready_fd_without_spin() {
    let mut ev = green_context();
    let parks_before = ev.green_parallel_select_parks_for_test();

    assert_eq!(
        eval_lexical(
            &mut ev,
            r#"(progn
                 (setq low2-mx (make-mutex "low2-mx")
                       low2-go-mx (make-mutex "low2-go-mx")
                       low2-p (make-process
                               :name "low2-p"
                               :command '("cat")
                               :connection-type 'pipe
                               :filter (lambda (proc chunk)
                                         (push (cons (thread-name (current-thread)) chunk) low2-p-log)
                                         (when (string= chunk "chunk1\n")
                                           ;; Make low2-p immediately readable, then block in
                                           ;; Wait::Mutex while still holding outer Any claim.
                                           (process-send-string proc "chunk2\n")
                                           (setq low2-entering-mx t)
                                           (mutex-lock low2-mx)
                                           (mutex-unlock low2-mx))))
                       low2-p-log nil
                       low2-entering-mx nil
                       low2-holder-locked nil
                       low2-window-end 0.0
                       low2-s-woke-at 0.0
                       low2-t-started nil
                       low2-s-started nil)
                 (set-process-thread low2-p nil)
                 ;; Main holds low2-go-mx while H locks low2-mx and parks cleanly
                 ;; on low2-go-mx (Wait::Mutex, zero CPU/serial-turn contention).
                 ;; Once T enters low2-p's filter and blocks on low2-mx, Main
                 ;; unlocks low2-go-mx and parks in `(thread-join low2-h)` so
                 ;; Main runs the idle OS poller (NOT `sieve_admitted_readiness`)
                 ;; for the full 0.2s while T is in `Wait::Mutex`, low2-p is
                 ;; level-readable, and S is parked in `Wait::ParallelSelect`.
                 (mutex-lock low2-go-mx)
                 (let ((fn-h (byte-compile
                              (lambda ()
                                (mutex-lock low2-mx)
                                (setq low2-holder-locked t)
                                (mutex-lock low2-go-mx)
                                (mutex-unlock low2-go-mx)
                                (let ((deadline (+ (float-time) 0.2)))
                                  (while (< (float-time) deadline)))
                                (setq low2-window-end (float-time))
                                (mutex-unlock low2-mx)
                                t))))
                   (setq low2-h (neomacs-make-parallel-thread fn-h "low2-holder-H")))
                 (while (null low2-holder-locked) (thread-yield))
                 (let ((fn-t (byte-compile
                              (lambda ()
                                (setq low2-t-started t)
                                (let ((i 0))
                                  (while (and (< (length low2-p-log) 2) (< i 40))
                                    (accept-process-output nil 0.1)
                                    (setq i (1+ i))))
                                t))))
                   (setq low2-t (neomacs-make-parallel-thread fn-t "low2-worker-T")))
                 (while (null low2-t-started) (thread-yield))
                 t)"#,
        ),
        "t",
    );

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while !ev.has_parked_parallel_select_for_test() && std::time::Instant::now() < deadline {
        let _ = eval_lexical(&mut ev, "(thread-yield)");
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert!(ev.green_parallel_select_parks_for_test() > parks_before);

    let _ = eval_lexical(
        &mut ev,
        r#"(progn
             (let ((fn-s (byte-compile
                          (lambda ()
                            (setq low2-s-started t)
                            (accept-process-output nil 0.9)
                            (setq low2-s-woke-at (float-time))))))
               (setq low2-s (neomacs-make-parallel-thread fn-s "low2-sibling-S")))
             (while (null low2-s-started) (thread-yield)))"#,
    );
    assert!(
        ev.has_parked_parallel_select_for_test(),
        "NIT-C: parallel select waiter must be parked before measured window"
    );

    ev.reset_green_select_poll_iterations_for_test();
    let parks_before_window = ev.green_parallel_select_parks_for_test();

    let out = eval_lexical(
        &mut ev,
        r#"(unwind-protect
               (progn
                 (process-send-string low2-p "chunk1\n")
                 (let ((i 0))
                   (while (and (null low2-entering-mx) (< i 20000))
                     (thread-yield)
                     (setq i (1+ i))))
                 (mutex-unlock low2-go-mx)
                 (thread-join low2-h)
                 (thread-join low2-t)
                 (thread-join low2-s)
                 (list low2-entering-mx
                       (> low2-s-woke-at low2-window-end)
                       (nreverse low2-p-log)))
             (when low2-p (delete-process low2-p)))"#,
    );
    let polls_during = ev.green_select_poll_iterations_for_test();
    let parks_delta = ev.green_parallel_select_parks_for_test() - parks_before_window;
    eprintln!(
        "[p2b_r6_low2] GREEN polls_during={polls_during} parks_delta={parks_delta} (bounds: polls<100, parks<25)"
    );
    assert_eq!(
        out,
        "(t t ((\"low2-worker-T\" . \"chunk1\n\") (\"low2-worker-T\" . \"chunk2\n\")))"
    );
    assert!(
        polls_during < 100 && parks_delta < 25,
        "LOW-2: contended mutex-lock inside filter must withhold readable outer fd instead of spinning (polls={polls_during}, parks_delta={parks_delta})"
    );
}

/// P2b r11 N7 (`#22524`): Exercise R1A, R1B2, B1 (stop during blocking wait),
/// and B2 (multi-iteration lock-excluded claim after `set-process-thread`)
/// directly on byte-compiled `neomacs-make-parallel-thread` owners
/// (`Wait::ParallelSelect`), complementing the Baton `NEOVM_THREADS=green`
/// live GNU Emacs 31.1 oracle suite (R1B1 & R1C parallel owners are already
/// covered in `p2b_e2e_row4d`, `p2b_e2e_row4e`, and `p2b_r11`).
///
/// Main acts only once each owner is parked in its `accept-process-output`
/// wait: [`yield_until_parallel_selects_parked`] yields until the owner has
/// registered `Wait::ParallelSelect`, which claims its descriptors in the same
/// step (claim-before-poll), with a deadline that fails the row. A GNU thread
/// runs `(setq ready t)` and enters `accept-process-output` with no switch
/// point between them, so a flag seen set meant a thread already waiting.
/// A parallel owner is not atomic between switch points (PARALLEL-DEFAULT
/// §2): since PVM step 5a these thread functions run on the owner, the `setq`
/// and the call as two tickets, so the flag no longer says the owner waits.
#[test]
fn p2b_r11_e2e_parallel_owners_cover_r1a_r1b2_b1_and_b2() {
    let mut ev = green_context();
    let parks_before = ev.green_parallel_select_parks_for_test();

    // 1. R1A on parallel owner S: nested JTO #1 clears T's claim on p,
    //    "chunk2\n" arrives while S is parked in Wait::ParallelSelect -> S
    //    stays asleep, T re-claims and reads "chunk2\n".
    eval_lexical(
        &mut ev,
        r#"(progn
             (setq pr1a-log nil pr1a-s-ready nil pr1a-t-ready nil
                   pr1a-s-res nil pr1a-t-res nil pr1a-in-filter nil
                   pr1a-p nil pr1a-q nil pr1a-s nil pr1a-t nil)
             (setq pr1a-p (make-process :name "pr1a-p" :command '("cat") :connection-type 'pipe
                                              :filter (lambda (_p s)
                                                        (push (cons (thread-name (current-thread)) s) pr1a-log)
                                                        (when (and (equal s "chunk1\n") (not pr1a-in-filter))
                                                          (setq pr1a-in-filter t)
                                                          (accept-process-output pr1a-p 0.02 nil t)
                                                          (process-send-string pr1a-p "chunk2\n")
                                                          (accept-process-output pr1a-q 0.15 nil t)))))
                   (setq pr1a-q (make-process :name "pr1a-q" :command '("cat") :connection-type 'pipe
                                              :filter (lambda (_p _s) nil)))
                   (set-process-thread pr1a-p nil)
                   (set-process-thread pr1a-q nil)
                   (setq pr1a-t (neomacs-make-parallel-thread
                                 (byte-compile
                                  (lambda ()
                                    (setq pr1a-t-ready t)
                                    (setq pr1a-t-res (accept-process-output nil 0.8))
                                    (accept-process-output nil 0.3)))
                                 "pr1a-T"))
             t)"#,
    );
    yield_until_parallel_selects_parked(&mut ev, 1, "R1A: pr1a-T");
    eval_lexical(
        &mut ev,
        r#"(progn
                   (setq pr1a-s (neomacs-make-parallel-thread
                                 (byte-compile
                                  (lambda ()
                                    (setq pr1a-s-ready t)
                                    (setq pr1a-s-res (accept-process-output nil 0.5))))
                                 "pr1a-S"))
             t)"#,
    );
    yield_until_parallel_selects_parked(&mut ev, 2, "R1A: pr1a-T and pr1a-S");
    let out_r1a = eval_lexical(
        &mut ev,
        r#"(unwind-protect
                 (progn
                   (process-send-string pr1a-p "chunk1\n")
                   (thread-join pr1a-t)
                   (thread-join pr1a-s)
                   (list (neomacs-thread-parallel-p pr1a-t)
                         (neomacs-thread-parallel-p pr1a-s)
                         pr1a-t-res
                         pr1a-s-res
                         (nreverse pr1a-log)))
               (when pr1a-p (delete-process pr1a-p))
               (when pr1a-q (delete-process pr1a-q)))"#,
    );
    assert_eq!(
        out_r1a,
        "(t t t nil ((\"pr1a-T\" . \"chunk1\n\") (\"pr1a-T\" . \"chunk2\n\")))"
    );

    // 2. R1B2 on parallel owner T: T claims unlocked p and parks in
    //    Wait::ParallelSelect; Main moves lock to Main and sends "evict-test\n"
    //    -> T is NOT evicted mid-select and reads "evict-test\n".
    eval_lexical(
        &mut ev,
        r#"(progn
             (setq pr1b2-got nil pr1b2-ready nil pr1b2-res nil pr1b2-elapsed nil
                   pr1b2-p nil pr1b2-t nil)
                   (setq pr1b2-p (make-process :name "pr1b2-p" :command '("cat") :connection-type 'pipe
                                               :filter (lambda (_p s)
                                                         (push (cons (thread-name (current-thread)) s) pr1b2-got))))
                   (set-process-thread pr1b2-p nil)
                   (setq pr1b2-t (neomacs-make-parallel-thread
                                  (byte-compile
                                   (lambda ()
                                     (setq pr1b2-ready t)
                                     (let ((t0 (float-time)))
                                       (setq pr1b2-res (accept-process-output nil 0.6))
                                       (setq pr1b2-elapsed (- (float-time) t0)))))
                                  "pr1b2-T"))
             t)"#,
    );
    yield_until_parallel_selects_parked(&mut ev, 1, "R1B2: pr1b2-T");
    let out_r1b2 = eval_lexical(
        &mut ev,
        r#"(unwind-protect
                 (progn
                   (set-process-thread pr1b2-p (current-thread))
                   (process-send-string pr1b2-p "evict-test\n")
                   (thread-join pr1b2-t)
                   (list (neomacs-thread-parallel-p pr1b2-t)
                         pr1b2-res
                         (< pr1b2-elapsed 0.4)
                         pr1b2-got))
               (when pr1b2-p (delete-process pr1b2-p)))"#,
    );
    assert_eq!(out_r1b2, "(t t t ((\"pr1b2-T\" . \"evict-test\n\")))");

    // 3. B1 on parallel owner: child stops (SIGSTOP) while the parallel owner
    //    is blocked in `(accept-process-output p 5)`. Neomacs fans that signal
    //    out, so this row still requires a wake inside 1.0s and status `stop`.
    //    GNU does not: one byte on `child_signal_read_fd` (`process.c:7647`)
    //    is drained by whichever waiter runs `child_signal_read` first
    //    (`process.c:7603-7610`).
    let parks_before_b1 = ev.green_parallel_select_parks_for_test();
    assert_eq!(
        eval_lexical(
            &mut ev,
            &splice_gated_sigstop(
                r#"(progn
                     (setq pb1-p nil pb1-t nil pb1-res nil pb1-sh-ready nil pb1-armed nil)
                     (setq pb1-p (make-process
                                  :name "pb1-stp"
                                  :connection-type 'pipe
                                  :command '("sh" "-c" "GATED_SIGSTOP_SHELL")
                                  :filter (lambda (_p s)
                                            (when (string-match-p "READY" s)
                                              (setq pb1-sh-ready t)))))
                     (let ((deadline (+ (float-time) 5.0)))
                       (while (and (null pb1-sh-ready) (< (float-time) deadline))
                         (accept-process-output pb1-p 0.1)))
                     (unless pb1-sh-ready
                       (error "pb1 child shell did not signal READY"))
                     (set-process-filter pb1-p nil)
                     (set-process-thread pb1-p nil)
                     (setq pb1-t (neomacs-make-parallel-thread
                                  (byte-compile
                                   (lambda ()
                                     (setq pb1-armed t)
                                     (let ((t0 (float-time)))
                                       (accept-process-output pb1-p 5)
                                       (setq pb1-res (list (process-status pb1-p)
                                                           (< (- (float-time) t0) 1.0))))))
                                  "pb1-par"))
                     (while (null pb1-armed) (thread-yield))
                     t)"#,
            ),
        ),
        "t",
    );
    let b1_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while ev.green_parallel_select_parks_for_test() <= parks_before_b1
        && std::time::Instant::now() < b1_deadline
    {
        let _ = eval_lexical(&mut ev, "(thread-yield)");
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert!(
        ev.green_parallel_select_parks_for_test() > parks_before_b1,
        "B1: parallel owner must park before the gated SIGSTOP"
    );
    let out_b1 = eval_lexical(
        &mut ev,
        r#"(unwind-protect
               (progn
                 (process-send-string pb1-p "go\n")
                 (thread-join pb1-t)
                 (cons (neomacs-thread-parallel-p pb1-t) pb1-res))
             (when pb1-p (delete-process pb1-p)))"#,
    );
    assert_eq!(out_b1, "(t stop t)");

    // 4. B2 on parallel owner: T runs `(accept-process-output q 0.8)` claiming
    //    unlocked p and q -> Main moves p to Main and sends "c1\n" (read by T
    //    on in-flight iter 1), waits 0.25s and sends "c2\n" (dropped from T's
    //    iter 2 mask, read by Main after T exits).
    eval_lexical(
        &mut ev,
        r#"(progn
             (setq pb2-log nil pb2-ready nil pb2-p nil pb2-q nil pb2-t nil)
                   (setq pb2-p (make-process :name "pb2-p" :command '("cat") :connection-type 'pipe
                                             :filter (lambda (_p s)
                                                       (push (cons (or (thread-name (current-thread)) "main") s)
                                                             pb2-log))))
                   (setq pb2-q (make-process :name "pb2-q" :command '("cat") :connection-type 'pipe
                                             :filter (lambda (_p _s) nil)))
                   (set-process-thread pb2-p nil)
                   (set-process-thread pb2-q nil)
                   (setq pb2-t (neomacs-make-parallel-thread
                                (byte-compile
                                 (lambda ()
                                   (setq pb2-ready t)
                                   (accept-process-output pb2-q 0.8)))
                                "pb2-T"))
             t)"#,
    );
    yield_until_parallel_selects_parked(&mut ev, 1, "B2: pb2-T");
    let out_b2 = eval_lexical(
        &mut ev,
        r#"(unwind-protect
                 (progn
                   (set-process-thread pb2-p (current-thread))
                   (process-send-string pb2-p "c1\n")
                   (sleep-for 0.25)
                   (process-send-string pb2-p "c2\n")
                   (thread-join pb2-t)
                   (accept-process-output pb2-p 0.3)
                   (list (neomacs-thread-parallel-p pb2-t) (nreverse pb2-log)))
               (when pb2-p (delete-process pb2-p))
               (when pb2-q (delete-process pb2-q)))"#,
    );
    assert_eq!(out_b2, "(t ((\"pb2-T\" . \"c1\n\") (\"main\" . \"c2\n\")))");

    assert!(
        ev.green_parallel_select_parks_for_test() > parks_before,
        "N7: parallel-owner R1A/R1B2/B1/B2 test must exercise Wait::ParallelSelect"
    );
}

/// P2b r12 H1 (`#22572`): Main holding a Green seat (`MainNative` lease) in
/// `(sit-for 0.6)` while a child stops (`SIGSTOP`, delivering `SIGCHLD` to the
/// self-pipe with NO `pidfd` exit event) must drain `SIGNAL_KEY` cleanly and
/// MUST NOT busy-spin on an undrained oneshot signal pipe.
#[test]
fn p2b_r12_h1_main_native_sit_for_after_sigchld_does_not_spin() {
    let mut ev = green_context();
    // Start Green seat on Main.
    assert_eq!(
        eval_lexical(
            &mut ev,
            r#"(thread-join (make-thread (lambda () t) "h1-boot"))"#
        ),
        "t",
    );
    let blocks_before = ev.green_main_native_block_entries_for_test();
    let out = eval_lexical(
        &mut ev,
        &splice_gated_sigstop(
            r#"(let (p ready timer t0)
                 (unwind-protect
                     (progn
                       (setq p (make-process
                                :name "h1-stop"
                                :connection-type 'pipe
                                :command '("sh" "-c" "GATED_SIGSTOP_SHELL")
                                :filter (lambda (_proc chunk)
                                          (when (string-match-p "READY" chunk)
                                            (setq ready t)))))
                       (let ((deadline (+ (float-time) 5.0)))
                         (while (and (null ready) (< (float-time) deadline))
                           (accept-process-output p 0.1)))
                       (unless ready
                         (error "h1 child shell did not signal READY"))
                       (set-process-filter p nil)
                       (setq timer
                             (run-at-time 0.05 nil
                                          (lambda ()
                                            (process-send-string p "go\n"))))
                       (setq t0 (float-time))
                       (sit-for 0.6)
                       (list (process-status p) (>= (- (float-time) t0) 0.45)))
                   (when timer (cancel-timer timer))
                   (when p (delete-process p))))"#,
        ),
    );
    let blocks_delta = ev.green_main_native_block_entries_for_test() - blocks_before;
    eprintln!("[p2b_r12_h1] GREEN main_native_blocks_delta={blocks_delta} (bound: <= 16)");
    assert_eq!(out, "(stop t)");
    assert!(
        blocks_delta > 0 && blocks_delta <= 16,
        "H1: MainNative sit-for after SIGCHLD must enter native block cleanly without spinning (main_native_blocks_delta={blocks_delta}, expected 1..=16)"
    );
}

/// P2b r12 M1 (`#22572`): While Main is blocked in `(sit-for 2)` holding the
/// `MainNative` poll lease, a parallel owner parked in `(accept-process-output)`
/// must wake before Main leaves `sit-for` when `p` receives `SIGSTOP`, because
/// Main forwards `SIGNAL_KEY` through `wake_selects_for_os_signal`.
///
/// GNU does not guarantee that prompt wake. Both threads select on one
/// `child_signal_read_fd` (`src/process.c:7592`), `child_signal_notify` writes
/// one byte (`src/process.c:7647`), and the first `child_signal_read` drains
/// it (`src/process.c:7603-7610`). The worker sometimes waits out its timeout.
/// The r12 note "GNU: (stop t)" described
/// one outcome of that race. This Neomacs row records `(null m1-sit-done)` at
/// wake; Main sets `m1-sit-done` only after `(sit-for 2)`. There is no latency
/// threshold.
#[test]
fn p2b_r12_m1_parallel_worker_observes_child_stop_while_main_sits_for() {
    let mut ev = green_context();
    let parks_before = ev.green_parallel_select_parks_for_test();
    assert_eq!(
        eval_lexical(
            &mut ev,
            &splice_gated_sigstop(
                r#"(progn
                     (setq m1-par-ready nil
                           m1-par-res nil
                           m1-sit-done nil
                           m1-sh-ready nil
                           m1-par-p nil
                           m1-par-w nil)
                     (setq m1-par-p (make-process
                                     :name "m1-par-stp"
                                     :connection-type 'pipe
                                     :command '("sh" "-c" "GATED_SIGSTOP_SHELL")
                                     :filter (lambda (_proc chunk)
                                               (when (string-match-p "READY" chunk)
                                                 (setq m1-sh-ready t)))))
                     (let ((deadline (+ (float-time) 5.0)))
                       (while (and (null m1-sh-ready) (< (float-time) deadline))
                         (accept-process-output m1-par-p 0.1)))
                     (unless m1-sh-ready
                       (error "m1 child shell did not signal READY"))
                     (set-process-filter m1-par-p nil)
                     (set-process-thread m1-par-p nil)
                     (setq m1-par-w (neomacs-make-parallel-thread
                                     (byte-compile
                                      (lambda ()
                                        (setq m1-par-ready t)
                                        (accept-process-output m1-par-p 10)
                                        (setq m1-par-res
                                              (list (process-status m1-par-p)
                                                    (null m1-sit-done)))))
                                     "m1-par-W"))
                     (while (null m1-par-ready) (thread-yield))
                     t)"#,
            ),
        ),
        "t",
    );

    // Deterministically wait until `m1-par-w` has parked in `Wait::ParallelSelect`
    // before releasing the child's `kill -STOP $$` and entering Main's `(sit-for 2)`.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !ev.has_parked_parallel_select_for_test() && std::time::Instant::now() < deadline {
        let _ = eval_lexical(&mut ev, "(thread-yield)");
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    let parked = ev.has_parked_parallel_select_for_test();
    let parks_after = ev.green_parallel_select_parks_for_test();
    if !parked || parks_after <= parks_before {
        let _ = eval_lexical(&mut ev, "(when m1-par-p (delete-process m1-par-p))");
    }
    assert!(
        parked,
        "M1: parallel worker must observably park in Wait::ParallelSelect before SIGSTOP"
    );
    assert!(
        parks_after > parks_before,
        "M1: parallel worker must have parked in Wait::ParallelSelect"
    );

    let out = eval_lexical(
        &mut ev,
        r#"(unwind-protect
               (progn
                 (process-send-string m1-par-p "go\n")
                 (sit-for 2)
                 (setq m1-sit-done t)
                 (thread-join m1-par-w)
                 (cons (neomacs-thread-parallel-p m1-par-w) m1-par-res))
             (when m1-par-p (delete-process m1-par-p)))"#,
    );
    assert_eq!(out, "(t stop t)");
}

/// P2b r12 M2 (`#22630`): While Main is blocked inside the host-service
/// `MainNativePump::run` native wait serving a worker's pending selection
/// request (`(neomacs-clipboard-get)`), a child stop (`SIGSTOP` delivering
/// `SIGCHLD` to `SIGNAL_KEY`, permanently `PollMode::Level`, with no stdout
/// EOF or `pidfd` exit event) must be drained and fanned out by the pump so:
/// 1. `MainNativePump` does NOT busy-spin for the remainder of the pump wait,
/// 2. a parked worker waiting in `(accept-process-output p 3)` wakes promptly
///    instead of sleeping the full 3s.
///
/// `go\n` is not sent from Lisp. Main cannot run Lisp while it is inside the
/// pump, and a send before `neomacs-clipboard-get` stops the child before
/// this wait. The dup'd stdin is written from the physical block of the
/// wait that still has the delayed-selection request pending. An earlier
/// pump wait does not take that action. The hook records the child as
/// `run` before the write, so a wait that finds the child already stopped
/// cannot keep this coverage. The setup form's `unwind-protect` deletes
/// `m2-p` when setup exits early.
#[test]
fn p2b_r12_m2_host_service_pump_after_sigchld_does_not_spin() {
    let mut ev = green_context();
    // Start Green seat on Main before installing the delayed selection pump.
    assert_eq!(
        eval_lexical(
            &mut ev,
            r#"(thread-join (make-thread (lambda () t) "m2-boot"))"#
        ),
        "t",
    );
    let setup = eval_lexical(
        &mut ev,
        &splice_gated_sigstop(
            r#"(progn
             (setq m2-ready nil
                   m2-sh-ready nil
                   m2-wait-res nil
                   m2-p nil
                   m2-wait nil
                   m2-setup-ok nil)
             (unwind-protect
                 (progn
                   (setq m2-p (make-process
                               :name "m2-stop"
                               :connection-type 'pipe
                               :command '("sh" "-c" "GATED_SIGSTOP_SHELL")
                               :filter (lambda (_proc chunk)
                                         (when (string-match-p "READY" chunk)
                                           (setq m2-sh-ready t)))))
                   (let ((deadline (+ (float-time) 5.0)))
                     (while (and (null m2-sh-ready) (< (float-time) deadline))
                       (accept-process-output m2-p 0.1)))
                   (unless m2-sh-ready
                     (error "m2 child shell did not signal READY"))
                   (set-process-filter m2-p nil)
                   (set-process-thread m2-p nil)
                   (setq m2-wait (make-thread
                                  (lambda ()
                                    (setq m2-ready t)
                                    (let ((t0 (float-time)))
                                      (accept-process-output m2-p 3)
                                      (setq m2-wait-res
                                            (list (process-status m2-p)
                                                  (< (- (float-time) t0) 1.2)))))
                                  "m2-wait-W"))
                   (while (null m2-ready) (thread-yield))
                   (setq m2-setup-ok t))
               (unless m2-setup-ok
                 (when m2-p (delete-process m2-p))))
             m2-setup-ok)"#,
        ),
    );
    assert_eq!(setup, "t", "m2 setup failed: {setup}");
    let on_enter = m2_go_on_pump_enter(&mut ev);
    ev.green_install_delayed_selection_pump_for_test(
        std::time::Duration::from_millis(500),
        Some(on_enter.hook),
    );
    let blocks_before = ev.green_main_native_block_entries_for_test();
    let out = eval_lexical(
        &mut ev,
        r#"(unwind-protect
               (let* ((w (make-thread (lambda () (neomacs-clipboard-get)) "m2-sel"))
                      (val (thread-join w)))
                 (thread-join m2-wait)
                 (list val m2-wait-res))
             (when m2-p (delete-process m2-p)))"#,
    );
    let blocks_delta = ev.green_main_native_block_entries_for_test() - blocks_before;
    eprintln!("[p2b_r12_m2] GREEN main_native_blocks_delta={blocks_delta} (bound: <= 16)");
    let status_at_fire = on_enter.status_at_fire.lock().expect("m2 status").clone();
    #[cfg(target_os = "linux")]
    assert_eq!(
        status_at_fire.as_deref(),
        Some("run"),
        "M2: the delayed-selection wait fires the hook while the child is still run (saw {status_at_fire:?})"
    );
    #[cfg(not(target_os = "linux"))]
    let _ = status_at_fire;
    assert_eq!(out, r#"("m2-pump-ok" (stop t))"#);
    assert!(
        blocks_delta > 0 && blocks_delta <= 16,
        "M2: MainNativePump wait after SIGCHLD must drain SIGNAL_KEY without spinning (main_native_blocks_delta={blocks_delta}, expected 1..=16)"
    );
}
