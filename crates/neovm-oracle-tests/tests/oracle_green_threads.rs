//! GNU-oracle locks for Green Lisp threads (Phase 0 step 2, round 3d): GNU's
//! thread primitives with `NEOVM_THREADS=green`, each Lisp thread on its own
//! OS thread. Ported from the F4 research cases (`oracle_facade_switch.rs`)
//! plus the 3d cases.
//!
//! GNU picks which thread runs after a `thread-yield` by OS scheduling, so
//! every form here reaches its answer through joins, mutexes, conditions or
//! waits for a flag, never through one particular interleaving.
//!
//! Refresh empty expectations from GNU 31.1 with
//! `NEOVM_ORACLE_MODE=refresh UPDATE_EXPECT=1`; never hand-write answers.
//! Run this generated Lisp only through the mandatory PID sandbox.

use crate::common;

use common::return_if_neovm_enable_oracle_proptest_not_set;

/// Green threads with the default JIT enabled (round 3d2).
const GREEN_THREADS: &[(&str, &str)] = &[("NEOVM_THREADS", "green")];

fn assert_green_oracle(form: &str, expected: expect_test::Expect) {
    common::assert_oracle_parity_under_envs_expect(form, &[GREEN_THREADS], expected);
}

#[test]
fn green_thread_identity_name_liveness_and_self_join() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        r##"
(let ((worker
       (make-thread
        (lambda ()
          (list (threadp (current-thread))
                (eq (current-thread) (current-thread))
                (thread-name (current-thread))
                (condition-case nil (thread-join (current-thread))
                  (error 'self-join-error))))
        "g3d-reflection")))
  (list (threadp worker) (thread-name worker)
        (thread-join worker) (thread-live-p worker)
        (length (all-threads)) (eq (car (all-threads)) main-thread)))
"##,
        expect_test::expect![[
            r#""OK (t \"g3d-reflection\" (t t \"g3d-reflection\" self-join-error) nil 1 t)""#
        ]],
    );
}

#[test]
fn green_ping_pong_dynamic_bindings() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        r##"
(progn
  (defvar neovm-g3d-special)
  (setq neovm-g3d-special 'canonical)
  (let* ((turn 'main)
         (trace nil)
         (worker
          (make-thread
           (lambda ()
             (let ((neovm-g3d-special 'worker))
               (dotimes (round 4)
                 (while (not (eq turn 'worker)) (thread-yield))
                 (push (list 'worker round neovm-g3d-special) trace)
                 (setq turn 'main)
                 (thread-yield))
               neovm-g3d-special))
           "g3d-ping-pong")))
    (let ((neovm-g3d-special 'main))
      (dotimes (round 4)
        (while (not (eq turn 'main)) (thread-yield))
        (push (list 'main round neovm-g3d-special) trace)
        (setq turn 'worker)
        (thread-yield))
      (while (not (eq turn 'main)) (thread-yield))
      (list (nreverse trace) (thread-join worker)
            neovm-g3d-special (default-value 'neovm-g3d-special)))))
"##,
        expect_test::expect![[
            r#""OK (((main 0 main) (worker 0 worker) (main 1 main) (worker 1 worker) (main 2 main) (worker 2 worker) (main 3 main) (worker 3 worker)) worker main main)""#
        ]],
    );
}

#[test]
fn green_new_thread_sees_global_values_not_its_creators_let() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        r##"
(progn
  (defvar neovm-g3d-global 0)
  (let ((neovm-g3d-global 1))
    (list neovm-g3d-global
          (thread-join (make-thread (lambda () neovm-g3d-global)))
          (thread-join (make-thread (lambda ()
                                      (let ((neovm-g3d-global 2))
                                        (thread-yield)
                                        neovm-g3d-global))))
          neovm-g3d-global
          (default-value 'neovm-g3d-global))))
"##,
        expect_test::expect![[r#""OK (1 0 2 1 1)""#]],
    );
}

#[test]
fn green_parked_binding_survives_worker_gc() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        r##"
(progn
  (defvar neovm-g3d-special)
  (setq neovm-g3d-special 'canonical)
  (let* ((collect-now nil)
         (collected nil)
         (worker
          (make-thread
           (lambda ()
             (while (not collect-now) (thread-yield))
             (dotimes (i 64) (make-list 256 i))
             (garbage-collect)
             (setq collected t)
             neovm-g3d-special)
           "g3d-collector")))
    (let ((neovm-g3d-special (list 'owner-a (make-string 48 ?a))))
      (setq collect-now t)
      (while (not collected) (thread-yield))
      (list (thread-join worker)
            (car neovm-g3d-special)
            (length (cadr neovm-g3d-special))
            (thread-live-p worker)))))
"##,
        expect_test::expect![[r#""OK (canonical owner-a 48 nil)""#]],
    );
}

#[test]
fn green_join_internal_error_is_last_error() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        r##"
(progn
  (thread-last-error t)
  (let* ((worker
          (make-thread (lambda () (signal 'error '(g3d-worker)))
                       "g3d-internal-error"))
         (joined (condition-case err (thread-join worker)
                   (error (list 'join-error err)))))
    (list joined (thread-live-p worker) (thread-last-error t)
          (thread-last-error))))
"##,
        expect_test::expect![[r#""OK (nil nil (error g3d-worker) nil)""#]],
    );
}

#[test]
fn green_recursive_mutex_across_yields() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        r##"
(let* ((mutex (make-mutex "g3d-recursive"))
       (ready nil)
       (entered nil)
       (worker nil))
  (mutex-lock mutex)
  (mutex-lock mutex)
  (setq worker
        (make-thread
         (lambda ()
           (setq ready t)
           (mutex-lock mutex)
           (unwind-protect
               (progn (setq entered t) 'acquired)
             (mutex-unlock mutex)))
         "g3d-contender"))
  (while (not ready) (thread-yield))
  (mutex-unlock mutex)
  (thread-yield)
  (let ((after-first-unlock entered))
    (mutex-unlock mutex)
    (list after-first-unlock (thread-join worker) entered
          (condition-case err (mutex-unlock mutex) (error err)))))
"##,
        expect_test::expect![[
            r#""OK (nil acquired t (error \"Cannot unlock mutex owned by another thread\"))""#
        ]],
    );
}

#[test]
fn green_mutex_unlock_by_another_thread_is_an_error() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        r##"
(let ((mutex (make-mutex)))
  (mutex-lock mutex)
  (list (thread-join
         (make-thread (lambda ()
                        (condition-case err (mutex-unlock mutex)
                          (error err)))))
        (mutex-unlock mutex)))
"##,
        expect_test::expect![[
            r#""OK ((error \"Cannot unlock mutex owned by another thread\") nil)""#
        ]],
    );
}

#[test]
fn green_condition_wait_notify() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        r##"
(let* ((mutex (make-mutex "g3d-condition-mutex"))
       (condition (make-condition-variable mutex "g3d-condition"))
       (ready nil)
       (go nil)
       (trace nil)
       (worker
        (make-thread
         (lambda ()
           (mutex-lock mutex)
           (unwind-protect
               (progn
                 (setq ready t)
                 (while (not go) (condition-wait condition))
                 (push 'worker-awake trace)
                 'notified)
             (mutex-unlock mutex)))
         "g3d-condition-worker")))
  (while (not ready) (thread-yield))
  (mutex-lock mutex)
  (unwind-protect
      (progn
        (push 'main-before-notify trace)
        (setq go t)
        (condition-notify condition)
        (push 'main-after-notify trace))
    (mutex-unlock mutex))
  (list (thread-join worker)
        (not (null (memq 'main-before-notify trace)))
        (not (null (memq 'main-after-notify trace)))
        (not (null (memq 'worker-awake trace)))
        (condition-name condition)
        (eq (condition-mutex condition) mutex)))
"##,
        expect_test::expect![[r#""OK (notified t t t \"g3d-condition\" t)""#]],
    );
}

#[test]
fn green_condition_wait_keeps_the_recursive_count_and_notify_all() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        r##"
(let* ((mutex (make-mutex))
       (condition (make-condition-variable mutex))
       (waiting 0)
       (go nil)
       (workers
        (mapcar
         (lambda (n)
           (make-thread
            (lambda ()
              (mutex-lock mutex)
              (mutex-lock mutex)
              (setq waiting (1+ waiting))
              (while (not go) (condition-wait condition))
              (list n (mutex-unlock mutex) (mutex-unlock mutex)
                    (condition-case nil (mutex-unlock mutex)
                      (error 'released))))))
         '(1 2 3))))
  (while (< waiting 3) (thread-yield))
  (mutex-lock mutex)
  (setq go t)
  (condition-notify condition t)
  (mutex-unlock mutex)
  (mapcar #'thread-join workers))
"##,
        expect_test::expect![[
            r#""OK ((1 nil nil released) (2 nil nil released) (3 nil nil released))""#
        ]],
    );
}

#[test]
fn green_signal_parked_thread() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        r##"
(let* ((ready nil)
       (cleanup nil)
       (caught nil)
       (worker
        (make-thread
         (lambda ()
           (unwind-protect
               (condition-case err
                   (progn
                     (setq ready t)
                     (while t (thread-yield)))
                 (error (setq caught err) 'handled))
             (setq cleanup t)))
         "g3d-signalled-worker")))
  (while (not ready) (thread-yield))
  (thread-signal worker 'error '(g3d-injected))
  (let ((first-join
         (condition-case err (thread-join worker)
           (error (list 'join-signal err)))))
    (while (thread-live-p worker) (thread-yield))
    (list first-join caught cleanup (thread-live-p worker))))
"##,
        expect_test::expect![[
            r#""OK ((join-signal (error g3d-injected)) (error g3d-injected) t nil)""#
        ]],
    );
}

#[test]
fn green_signal_ends_waits_for_a_mutex_and_a_condition() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        r##"
(let* ((held (make-mutex))
       (cmutex (make-mutex))
       (condition (make-condition-variable cmutex))
       (blocked 0)
       (locker nil)
       (waiter nil))
  (mutex-lock held)
  (setq locker (make-thread
                (lambda ()
                  (setq blocked (1+ blocked))
                  (condition-case err (progn (mutex-lock held) 'locked)
                    (error (list 'lock err))))))
  (setq waiter (make-thread
                (lambda ()
                  (mutex-lock cmutex)
                  (setq blocked (1+ blocked))
                  (condition-case err (progn (condition-wait condition) 'notified)
                    (error (list 'wait err (mutex-unlock cmutex)))))))
  (while (or (< blocked 2)
             (not (eq (thread--blocker locker) held))
             (not (eq (thread--blocker waiter) condition)))
    (thread-yield))
  (thread-signal locker 'error '("l"))
  (thread-signal waiter 'error '("w"))
  (while (or (thread-live-p locker) (thread-live-p waiter)) (thread-yield))
  (mutex-unlock held)
  (list (thread-join locker) (thread-join waiter)
        (thread--blocker locker) (thread--blocker waiter)))
"##,
        expect_test::expect![[r#""OK ((lock (error \"l\")) (wait (error \"w\") nil) nil nil)""#]],
    );
}

#[test]
fn green_signal_before_a_thread_runs_waits_for_its_first_switch() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        r##"
(let* ((log nil)
       (quiet (make-thread (lambda () (push 'quiet-ran log) 'quiet-result)))
       (yielder (make-thread
                 (lambda ()
                   (push 'yielder-ran log)
                   (condition-case err (progn (thread-yield) 'no-signal)
                     (error (list 'at-yield err)))))))
  (thread-signal quiet 'error '("q"))
  (thread-signal yielder 'error '("y"))
  ;; QUIET never switches, so its error is still pending when it ends: the
  ;; join re-raises it. YIELDER raises its error at its first switch; once
  ;; it has ended, a join finds nothing pending.
  (let ((quiet-join (condition-case err (thread-join quiet) (error (list 'join err)))))
    (while (thread-live-p yielder) (thread-yield))
    (list quiet-join
          (condition-case err (thread-join yielder) (error (list 'join err)))
          (sort (copy-sequence log) #'string<))))
"##,
        expect_test::expect![[
            r#""OK ((join (error \"q\")) (at-yield (error \"y\")) (quiet-ran yielder-ran))""#
        ]],
    );
}

#[test]
fn green_signal_to_the_main_thread_raises_nothing_in_batch() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        r##"
(list (thread-join (make-thread (lambda ()
                                  (thread-signal main-thread 'error '("to-main"))
                                  'sent)))
      (condition-case err (progn (thread-yield) (sleep-for 0.01) 'main-ok)
        (error (list 'main-error err))))
"##,
        expect_test::expect![[r#""OK (sent main-ok)""#]],
    );
}

#[test]
fn green_waits_let_other_threads_run() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        r##"
(let ((ran nil))
  (make-thread (lambda () (push 'during-sleep-for ran)))
  (sleep-for 0.2)
  (make-thread (lambda () (push 'during-accept ran)))
  (accept-process-output nil 0.2)
  (make-thread (lambda () (push 'during-sit-for ran)))
  (sit-for 0.2)
  (nreverse ran))
"##,
        expect_test::expect![[r#""OK (during-sleep-for during-accept during-sit-for)""#]],
    );
}

#[test]
fn green_killed_current_buffer_moves_and_signals_the_thread() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        r##"
(let* ((buffer (get-buffer-create "g3d-killed"))
       (mutex (make-mutex))
       (condition (make-condition-variable mutex))
       (waiting nil)
       (go nil)
       (worker
        (with-current-buffer buffer
          (make-thread
           (lambda ()
             (mutex-lock mutex)
             (setq waiting t)
             (condition-case err
                 (progn (while (not go) (condition-wait condition)) 'not-signalled)
               (error (list err (eq (current-buffer) buffer)
                            (buffer-live-p (current-buffer))
                            (prog1 (mutex-unlock mutex) nil)))))))))
  (while (not waiting) (thread-yield))
  (let ((killed (kill-buffer buffer)))
    (mutex-lock mutex)
    (setq go t)
    (condition-notify condition)
    (mutex-unlock mutex)
    (list killed (buffer-live-p buffer)
          (condition-case err (thread-join worker) (error (list 'join err)))
          (thread-join worker))))
"##,
        expect_test::expect![[
            r#""OK (t nil (join (thread-buffer-killed)) ((thread-buffer-killed) nil t nil))""#
        ]],
    );
}

#[test]
fn green_buffer_disposition_t_keeps_and_silently_hides() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        r##"
(let* ((kept (get-buffer-create "g3d-kept"))
       (quiet (get-buffer-create "g3d-quiet"))
       (release nil)
       (parked 0)
       (keeper (with-current-buffer kept
                 (make-thread (lambda ()
                                (setq parked (1+ parked))
                                (while (not release) (thread-yield))
                                (list (buffer-name) (thread-buffer-disposition (current-thread))))
                              "keeper" t)))
       (hider (with-current-buffer quiet
                (make-thread (lambda ()
                               (setq parked (1+ parked))
                               (condition-case err
                                   (progn (while (not release) (thread-yield))
                                          (list (eq (current-buffer) quiet)
                                                (buffer-live-p (current-buffer))))
                                 (error (list 'signalled err))))
                             "hider" 'silently))))
  (while (< parked 2) (thread-yield))
  (let ((results (list (kill-buffer kept) (buffer-live-p kept)
                       (kill-buffer quiet) (buffer-live-p quiet))))
    (setq release t)
    (append results (list (thread-join keeper) (thread-join hider)))))
"##,
        expect_test::expect![[r#""OK (nil t t nil (\"g3d-kept\" t) (nil t))""#]],
    );
}

#[test]
fn green_eight_threads_yield_gc() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        r##"
(progn
  (thread-last-error t)
  (defvar neovm-g3d-special)
  (setq neovm-g3d-special 'canonical)
  (let ((threads nil))
    (dotimes (index 8)
      (let ((owner index))
        (push
         (make-thread
          (lambda ()
            (let ((neovm-g3d-special owner)
                  (only-here (list owner (make-string 32 (+ ?a owner))))
                  (seed (+ owner 1)))
              (dotimes (round 24)
                (setq seed (% (+ (* seed 1103515245) 12345) 2147483647))
                (when (= (% seed 3) 0) (thread-yield))
                (make-list 32 round)
                (when (= (% round 8) 0) (garbage-collect))
                (unless (= neovm-g3d-special owner)
                  (error "dynamic binding leaked")))
              (list (car only-here) (length (cadr only-here))
                    neovm-g3d-special)))
          (format "g3d-owner-%d" owner))
         threads)))
    (list (mapcar #'thread-join (nreverse threads)) neovm-g3d-special
          (thread-last-error t))))
"##,
        expect_test::expect![[
            r#""OK (((0 32 0) (1 32 1) (2 32 2) (3 32 3) (4 32 4) (5 32 5) (6 32 6) (7 32 7)) canonical nil)""#
        ]],
    );
}

#[test]
fn green_byte_compiled_parked_frames_survive_other_threads_gc() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        r##"
(progn
  (defvar neovm-g3d-go nil)
  (defvar neovm-g3d-parked 0)
  (defalias 'neovm-g3d-deep
    (byte-compile
     (lambda (n)
       (if (= n 0)
           (progn (setq neovm-g3d-parked (1+ neovm-g3d-parked))
                  (while (not neovm-g3d-go) (thread-yield))
                  nil)
         (let ((mine (make-list 50 n)))
           (cons (apply #'+ mine) (neovm-g3d-deep (1- n))))))))
  (let ((workers (mapcar (lambda (_) (make-thread (lambda () (neovm-g3d-deep 12))))
                         '(1 2 3))))
    (while (< neovm-g3d-parked 3) (thread-yield))
    (dotimes (_ 3)
      (dotimes (i 2000) (make-list 20 i))
      (garbage-collect))
    (setq neovm-g3d-go t)
    (mapcar #'thread-join workers)))
"##,
        expect_test::expect![[
            r#""OK ((600 550 500 450 400 350 300 250 200 150 100 50) (600 550 500 450 400 350 300 250 200 150 100 50) (600 550 500 450 400 350 300 250 200 150 100 50))""#
        ]],
    );
}

// Round 3w: GNU-global state is one value for every Lisp thread.

#[test]
fn green_a_process_made_by_one_thread_is_every_threads() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        r##"
(let ((proc (thread-join
             (make-thread (lambda () (make-pipe-process :name "g3w-pipe" :noquery t))))))
  (prog1 (list (process-name proc)
               (eq (get-process "g3w-pipe") proc)
               (and (memq proc (process-list)) t)
               (format "%S" proc)
               (process-live-p proc))
    (delete-process proc)))
"##,
        expect_test::expect![[
            r##""OK (\"g3w-pipe\" t t \"#<process g3w-pipe>\" (open listen connect stop))""##
        ]],
    );
}

#[test]
fn green_registers_abbrevs_and_kmacros_set_by_a_thread_are_mains() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        r##"
(progn
  (thread-join
   (make-thread
    (lambda ()
      (set-register ?q "g3w-register")
      (define-abbrev-table 'g3w-abbrev-table '(("g3wab" "g3w-expansion")))
      (setq last-kbd-macro [?a ?b]))))
  (list (get-register ?q)
        (abbrev-expansion "g3wab" g3w-abbrev-table)
        last-kbd-macro))
"##,
        expect_test::expect![[r#""OK (\"g3w-register\" \"g3w-expansion\" [97 98])""#]],
    );
}

#[test]
fn green_a_minor_mode_and_a_face_defined_by_a_thread_are_mains() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        r##"
(progn
  (thread-join
   (make-thread
    (lambda ()
      (define-minor-mode g3w-minor-mode "A 3w test mode." :lighter " G3W")
      (defface g3w-face '((t :weight bold)) "A 3w test face." :group 'basic-faces)
      (g3w-minor-mode 1))))
  (list (fboundp 'g3w-minor-mode)
        (and (memq 'g3w-minor-mode minor-mode-list) t)
        g3w-minor-mode
        (facep 'g3w-face)
        (face-attribute 'g3w-face :weight)
        (and (memq 'g3w-face (face-list)) t)))
"##,
        expect_test::expect![[
            r#""OK (t t t [face unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified unspecified] bold t)""#
        ]],
    );
}

#[test]
fn green_the_echo_area_and_the_time_zone_are_one_for_every_thread() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        r##"
(progn
  (thread-join
   (make-thread
    (lambda ()
      (message "g3w-message")
      (set-time-zone-rule "XXX-5"))))
  (prog1 (list (current-message) (current-time-zone))
    (set-time-zone-rule nil)))
"##,
        expect_test::expect![[r#""OK (nil (18000 \"XXX\"))""#]],
    );
}

#[test]
fn green_memory_use_counts_include_every_threads_consing() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        r##"
(let ((before (car (memory-use-counts))))
  (thread-join (make-thread (lambda () (make-list 10000 'x) nil)))
  (>= (- (car (memory-use-counts)) before) 10000))
"##,
        expect_test::expect![[r#""OK t""#]],
    );
}

#[test]
fn green_a_profiler_started_by_a_thread_runs_for_every_thread() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        r##"
(progn
  (thread-join (make-thread (lambda () (profiler-memory-start))))
  (prog1 (list (profiler-memory-running-p)
               (thread-join (make-thread (lambda () (profiler-memory-running-p)))))
    (profiler-memory-stop)
    (thread-join (make-thread (lambda () (profiler-memory-running-p))))))
"##,
        expect_test::expect![[r#""OK (t t)""#]],
    );
}

#[test]
fn green_after_change_calls_a_thread_deferred_run_from_main() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        r##"
(let ((buffer (generate-new-buffer "g3w-combine"))
      (log nil))
  (unwind-protect
      (progn
        (with-current-buffer buffer
          (insert "0123456789")
          (setq-local after-change-functions
                      (list (lambda (beg end len) (push (list beg end len) log)))))
        (setq combine-after-change-calls t)
        (thread-join
         (make-thread
          (lambda ()
            (with-current-buffer buffer
              (goto-char 3)
              (insert "ab")
              (goto-char 9)
              (insert "cd")))))
        (setq combine-after-change-calls nil)
        (with-current-buffer buffer
          (let ((before (copy-sequence log)))
            (combine-after-change-execute)
            (list before log (buffer-string)))))
    (setq combine-after-change-calls nil)
    (kill-buffer buffer)))
"##,
        expect_test::expect![[r#""OK (nil ((3 11 4)) \"01ab2345cd6789\")""#]],
    );
}

#[test]
fn green_alias_of_another_owners_binding_follows_the_new_base() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        r##"
(progn
  (defvar g3e-source 'source-global)
  (defvar g3e-target 'target-global)
  (let* ((mutex (make-mutex))
         (condition (make-condition-variable mutex))
         (ready nil) (go nil) (worker nil))
    (mutex-lock mutex)
    (setq worker
          (make-thread
           (lambda ()
             (let ((g3e-source 'source-bound))
               (mutex-lock mutex)
               (setq ready t)
               (condition-notify condition)
               (while (not go) (condition-wait condition))
               (mutex-unlock mutex)
               (list g3e-source g3e-target (default-toplevel-value 'g3e-source) (default-toplevel-value 'g3e-target))))))
    (while (not ready) (condition-wait condition))
    (let ((aliased (defvaralias 'g3e-source 'g3e-target)))
      (setq go t)
      (condition-notify condition)
      (mutex-unlock mutex)
      (list aliased (thread-join worker) g3e-source g3e-target))))
"##,
        expect_test::expect![[
            r#""OK (g3e-target (source-bound source-bound target-global source-bound) target-global target-global)""#
        ]],
    );
}

#[test]
fn green_nested_alias_bindings_merge_with_the_targets_bindings() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        r##"
(progn
(defvar g3e-source 'source-global)
(defvar g3e-target 'target-global)
(defvaralias 'g3e-link 'g3e-target)
(let* ((mutex (make-mutex)) (cv (make-condition-variable mutex))
       (ready nil) (go nil)
       (worker nil))
  (mutex-lock mutex)
  (setq worker
        (make-thread
         (lambda ()
           (list
            (let ((g3e-target 'target-outer))
              (list
               (let ((g3e-source 'source-outer))
                 (list
                  (let ((g3e-target 'target-inner))
                    (list
                     (let ((g3e-source 'source-inner))
                       (mutex-lock mutex)
                       (setq ready t)
                       (condition-notify cv)
                       (while (not go) (condition-wait cv))
                       (mutex-unlock mutex)
                       (list g3e-source g3e-target))
                     (list g3e-source g3e-target)))
                  (list g3e-source g3e-target)))
               (list g3e-source g3e-target)))
            (list g3e-source g3e-target)))))
  (while (not ready) (condition-wait cv))
  (defvaralias 'g3e-source 'g3e-link)
  (setq go t)
  (condition-notify cv)
  (mutex-unlock mutex)
  (list (thread-join worker) g3e-source g3e-target (indirect-variable 'g3e-source)))
)
"##,
        expect_test::expect![[
            r#""OK ((((((source-inner source-inner) (target-inner target-inner)) (source-outer source-outer)) (target-outer target-outer)) (target-global target-global)) target-global target-global g3e-target)""#
        ]],
    );
}

#[test]
fn green_alias_to_a_void_base_materializes_its_owner_slot() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        r##"
(progn
  (defvar g3e-source)
  (defvar g3e-target)
  (let* ((mutex (make-mutex))
         (condition (make-condition-variable mutex))
         (ready nil) (go nil) (worker nil))
    (mutex-lock mutex)
    (setq worker
          (make-thread
           (lambda ()
             (let ((g3e-source 'source-bound))
               (mutex-lock mutex)
               (setq ready t)
               (condition-notify condition)
               (while (not go) (condition-wait condition))
               (mutex-unlock mutex)
               (list g3e-source g3e-target)))))
    (while (not ready) (condition-wait condition))
    (defvaralias 'g3e-source 'g3e-target)
    (let ((before (boundp 'g3e-target)))
      (setq go t)
      (condition-notify condition)
      (mutex-unlock mutex)
      (list before (thread-join worker) (boundp 'g3e-source) (boundp 'g3e-target)))))
"##,
        expect_test::expect![[r#""OK (nil (source-bound source-bound) nil nil)""#]],
    );
}

#[test]
fn green_alias_binding_follows_the_default_of_a_localized_target() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        r##"
(progn
  (defvar g3e-source 'source-global)
  (defvar g3e-target 'target-global)
  (with-temp-buffer
    (setq-local g3e-target 'target-local)
  (let* ((mutex (make-mutex))
         (condition (make-condition-variable mutex))
         (ready nil) (go nil) (worker nil))
    (mutex-lock mutex)
    (setq worker
          (make-thread
           (lambda ()
             (let ((g3e-source 'source-bound))
               (mutex-lock mutex)
               (setq ready t)
               (condition-notify condition)
               (while (not go) (condition-wait condition))
               (mutex-unlock mutex)
               (list g3e-source g3e-target (default-toplevel-value 'g3e-source) (default-toplevel-value 'g3e-target))))))
    (while (not ready) (condition-wait condition))
    (let ((aliased (defvaralias 'g3e-source 'g3e-target)))
      (setq go t)
      (condition-notify condition)
      (mutex-unlock mutex)
      (list aliased (thread-join worker) g3e-source g3e-target)))))
"##,
        expect_test::expect![[
            r#""OK (g3e-target (target-local target-local target-global source-bound) target-local target-local)""#
        ]],
    );
}

#[test]
fn green_kill_and_remake_local_during_backtrace_exchange() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        r##"
(progn
  (thread-join (make-thread (lambda () nil)))
  (defvar g3e-local 'default)
  (fset 'g3e-local-probe
        (lambda ()
          (let ((g3e-local 'bound))
            (list g3e-local
                  (backtrace-eval
                   '(list g3e-local
                          (progn (kill-local-variable 'g3e-local) g3e-local)
                          (progn (make-local-variable 'g3e-local)
                                 (setq g3e-local 'remade) g3e-local))
                   0 'g3e-local-probe)
                  g3e-local))))
  (with-temp-buffer
    (setq-local g3e-local 'local)
    (list (g3e-local-probe) g3e-local (local-variable-p 'g3e-local))))
"##,
        expect_test::expect![[r#""OK ((bound (local default remade) bound) remade t)""#]],
    );
}

/// An admitted worker joins a peer while its backtrace-eval is active.
/// GNU swaps its live specpdl even while backtrace-eval has exchanged it:
/// the joined peer therefore sees `bound`. Green suspends bindings inside
/// the owner and the peer sees `canonical`. This owner-local behaviour is
/// the documented parallel-Lisp deviation (design-r3 section 9).
#[test]
fn green_backtrace_exchange_keeps_the_suspended_binding_owner_local() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    common::assert_oracle_deviation_with_env_expect(
        r##"
(progn
  (defvar g3e-suspended 'canonical)
  (fset 'g3e-backtrace-yield
        (lambda ()
          (let ((g3e-suspended 'bound))
            (list g3e-suspended
                  (backtrace-eval
                   '(list g3e-suspended
                          (thread-join (make-thread (lambda () g3e-suspended)))
                          g3e-suspended)
                   0 'g3e-backtrace-yield)
                  g3e-suspended))))
  (thread-join
   (make-thread (lambda () (list (g3e-backtrace-yield) g3e-suspended)))))
"##,
        GREEN_THREADS,
        expect_test::expect![[r#""OK ((bound (canonical bound canonical) bound) canonical)""#]],
        r#""OK ((bound (canonical canonical canonical) bound) canonical)""#,
    );
}

#[test]
fn green_cleanup_switches_publish_every_carried_flow_to_peer_gc() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        r##"
(progn
(defun g3e-collect-peer ()
  (thread-join
   (make-thread (lambda ()
                  (dotimes (i 300) (make-list 20 i))
                  (garbage-collect)
                  'collected))))
(let ((cleaned nil))
  (list
    (unwind-protect (list 'normal (make-string 40 ?n))
      (push (g3e-collect-peer) cleaned))
    (catch 'tag
      (unwind-protect (throw 'tag (list 'thrown (make-string 40 ?t)))
        (push (g3e-collect-peer) cleaned)))
    (condition-case err
        (unwind-protect (signal 'error (list (make-string 40 ?e)))
          (push (g3e-collect-peer) cleaned))
      (error err))
    (let ((only-here (list 'closure (make-string 40 ?c))))
      (unwind-protect 'body
        (g3e-collect-peer)
        (push only-here cleaned)))
    (catch 'outer
      (unwind-protect
          (unwind-protect (throw 'outer 'original)
            (throw 'outer (list 'replacement (make-string 40 ?r))))
        (g3e-collect-peer)))
    (nreverse cleaned)))
)
"##,
        expect_test::expect![[
            r#""OK ((normal \"nnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnnn\") (thrown \"tttttttttttttttttttttttttttttttttttttttt\") (error \"eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee\") body (replacement \"rrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrr\") (collected collected collected (closure \"cccccccccccccccccccccccccccccccccccccccc\")))""#
        ]],
    );
}

#[test]
fn green_alias_to_a_constant_signals_in_the_resuming_owner() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        r##"
(progn
(progn
  (defvar g3e-source 'source-global)

  (let* ((mutex (make-mutex))
         (condition (make-condition-variable mutex))
         (ready nil) (go nil) (worker nil))
    (mutex-lock mutex)
    (setq worker
          (make-thread
           (lambda ()
             (let ((g3e-source 'source-bound))
               (mutex-lock mutex)
               (setq ready t)
               (condition-notify condition)
               (while (not go) (condition-wait condition))
               (mutex-unlock mutex)
               (list g3e-source t (default-toplevel-value 'g3e-source) (default-toplevel-value 't))))))
    (while (not ready) (condition-wait condition))
    (let ((aliased (defvaralias 'g3e-source 't)))
      (setq go t)
      (condition-notify condition)
      (mutex-unlock mutex)
      (list aliased (thread-join worker) (thread-last-error t) g3e-source t))))

)
"##,
        expect_test::expect![[r#""OK (t nil (setting-constant g3e-source) t t)""#]],
    );
}

#[test]
fn green_alias_to_a_constant_signals_again_when_its_binding_pops() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        r##"
(progn
(defvar g3e-source 'source-global)
(let* ((mutex (make-mutex)) (cv (make-condition-variable mutex))
       (ready nil) (go nil) (worker nil))
  (mutex-lock mutex)
  (setq worker
        (make-thread
         (lambda ()
           (let ((g3e-source 'source-bound))
             (mutex-lock mutex)
             (setq ready t)
             (condition-notify cv)
             (condition-case e
                 (progn
                   (while (not go) (condition-wait cv))
                   (list 'no-error (mutex-unlock mutex)))
               (error
                (list 'caught e
                      (condition-case e2 (mutex-unlock mutex) (error e2))
                      g3e-source)))))))
  (while (not ready) (condition-wait cv))
  (defvaralias 'g3e-source 't)
  (setq go t)
  (condition-notify cv)
  (mutex-unlock mutex)
  (list (thread-join worker) (thread-last-error t) g3e-source))
)
"##,
        expect_test::expect![[r#""OK (nil (setting-constant g3e-source) t)""#]],
    );
}

#[test]
fn green_alias_to_a_constant_retakes_the_condition_mutex_before_signalling() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        r##"
(progn
(defvar g3e-source 'source-global)
(let* ((mutex (make-mutex)) (cv (make-condition-variable mutex))
       (ready nil) (go nil) (caught nil) (worker nil))
  (mutex-lock mutex)
  (setq worker
        (make-thread
         (lambda ()
           (condition-case e
               (let ((g3e-source 'source-bound))
                 (mutex-lock mutex)
                 (setq ready t)
                 (condition-notify cv)
                 (while (not go) (condition-wait cv))
                 (mutex-unlock mutex)
                 'no-error)
             (error (setq caught e)
                    (list 'caught e (condition-case e2 (mutex-unlock mutex) (error e2))))))))
  (while (not ready) (condition-wait cv))
  (defvaralias 'g3e-source 't)
  (setq go t)
  (condition-notify cv)
  (mutex-unlock mutex)
  (list (thread-join worker) caught (thread-last-error t) g3e-source))
)
"##,
        expect_test::expect![[
            r#""OK ((caught (setting-constant g3e-source) nil) (setting-constant g3e-source) nil t)""#
        ]],
    );
}

/// A new local binding made while an older binding is exchanged saves the
/// original local value. Killing and remaking the local reattaches that
/// active binding's saved restore, preserving the older suspended binding.
#[test]
fn green_kill_and_remake_a_local_rebound_inside_backtrace_exchange() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        r##"
(progn
  (thread-join (make-thread (lambda () nil)))
  (defvar g3e-local 'default)
  (fset 'g3e-local-probe
        (lambda ()
          (let ((g3e-local 'bound))
            (list g3e-local
                  (backtrace-eval
                   '(let ((g3e-local 'exchange-bound))
                      (list g3e-local
                          (progn (kill-local-variable 'g3e-local) g3e-local)
                          (progn (make-local-variable 'g3e-local)
                                 (setq g3e-local 'remade) g3e-local)))
                   0 'g3e-local-probe)
                  g3e-local))))
  (with-temp-buffer
    (setq-local g3e-local 'local)
    (list (g3e-local-probe) g3e-local (local-variable-p 'g3e-local))))
"##,
        expect_test::expect![[r#""OK ((bound (exchange-bound default remade) bound) local t)""#]],
    );
}

/// Cut-4b: a worker's selection calls keep GNU's batch-visible values. In
/// `emacs -Q --batch` the default backend methods are no-ops, so this pins
/// the Lisp contract (no thread-affine error; `gui-get-selection` nil,
/// `gui-set-selection` returns DATA) rather than a host effect; the routed
/// boundary itself is covered by the selection unit rows.
#[test]
fn green_worker_selection_calls_keep_gnu_batch_values() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        r##"
(let* ((get (make-thread (lambda () (gui-get-selection 'PRIMARY))))
       (set (make-thread (lambda () (gui-set-selection 'PRIMARY "x")))))
  (list (thread-join get) (thread-join set)))
"##,
        expect_test::expect![[r#""OK (nil \"x\")""#]],
    );
}

// E4-P1 C4: Plain dynamic-binding histories across `make-thread`. GNU 31.1
// (attested) answers; the same four forms also print these values on the
// Neomacs release binary. `default-value` on a Plain variable follows the
// current dynamic binding while let-bound (data.c:1962-1975) and exposes the
// latest global after unlet; a local void binding is local to its thread
// (eval.c:2584-2592, data.c:1645-1657).
#[test]
fn green_thread_local_let_does_not_cross_threads() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        r##"
(progn
  (defvar neovm-c4-let)
  (setq neovm-c4-let 'global)
  (list (let ((neovm-c4-let 'main))
          (list (thread-join (make-thread (lambda () neovm-c4-let) "c4-let"))
                neovm-c4-let
                (default-value 'neovm-c4-let)))
        neovm-c4-let
        (default-value 'neovm-c4-let)))
"##,
        expect_test::expect![[r#""OK ((global main main) global global)""#]],
    );
}

#[test]
fn green_cross_thread_setq_exposes_the_latest_global_after_unlet() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        r##"
(progn
  (defvar neovm-c4-setq)
  (setq neovm-c4-setq 'global)
  (list (let ((neovm-c4-setq 'main))
          (list (thread-join
                 (make-thread (lambda ()
                                (setq neovm-c4-setq 'worker)
                                neovm-c4-setq)
                              "c4-setq"))
                neovm-c4-setq
                (default-value 'neovm-c4-setq)))
        neovm-c4-setq
        (default-value 'neovm-c4-setq)))
"##,
        expect_test::expect![[r#""OK ((worker main main) worker worker)""#]],
    );
}

#[test]
fn green_cross_thread_set_default_exposes_the_latest_global_after_unlet() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        r##"
(progn
  (defvar neovm-c4-def2)
  (setq neovm-c4-def2 'global)
  (list (let ((neovm-c4-def2 'main))
          (list (thread-join
                 (make-thread (lambda ()
                                (set-default 'neovm-c4-def2 'worker)
                                (list (default-value 'neovm-c4-def2)
                                      neovm-c4-def2))
                              "c4-def2"))
                neovm-c4-def2
                (default-value 'neovm-c4-def2)))
        neovm-c4-def2
        (default-value 'neovm-c4-def2)
        (default-boundp 'neovm-c4-def2)))
"##,
        expect_test::expect![[r#""OK (((worker worker) main main) worker worker t)""#]],
    );
}

#[test]
fn green_local_void_stays_local_and_the_worker_sees_global() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        r##"
(progn
  (defvar neovm-c4-void3)
  (setq neovm-c4-void3 'global)
  (list (let ((neovm-c4-void3 'main))
          (makunbound 'neovm-c4-void3)
          (list (condition-case e neovm-c4-void3
                  (void-variable (list 'void-variable (cdr e))))
                (thread-join (make-thread (lambda () neovm-c4-void3) "c4-void3"))
                (default-boundp 'neovm-c4-void3)
                (boundp 'neovm-c4-void3)))
        neovm-c4-void3
        (default-value 'neovm-c4-void3)))
"##,
        expect_test::expect![[
            r#""OK (((void-variable (neovm-c4-void3)) global nil nil) global global)""#
        ]],
    );
}

/// Green resume (lead #21709): a thread parked across another thread's
/// global write of a mirrored variable sees the write's EFFECT when it runs
/// again. `max-lisp-eval-depth` is read through a host mirror (the evaluator
/// depth limit), not through `symbol-value`, so a resume that kept a stale
/// mirror would let A recurse past the new limit.
#[test]
fn green_a_parked_thread_obeys_another_threads_max_lisp_eval_depth() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        r##"
(progn
  (defvar neovm-gr-done nil)
  (defun neovm-gr-deep (n) (if (= n 0) 0 (1+ (neovm-gr-deep (1- n)))))
  (setq neovm-gr-done nil)
  (let* ((old max-lisp-eval-depth)
         (a (make-thread
             (lambda ()
               (while (not neovm-gr-done) (thread-yield))
               (condition-case err (neovm-gr-deep 600) (error (car err))))
             "gr-a"))
         (b (make-thread
             (lambda () (setq max-lisp-eval-depth 300) (setq neovm-gr-done t))
             "gr-b")))
    (prog1 (list (thread-join b) (thread-join a))
      (setq max-lisp-eval-depth old))))
"##,
        expect_test::expect![[r#""OK (t excessive-lisp-nesting)""#]],
    );
}

/// `kill-local-variable` of a mirrored variable makes the current buffer see
/// its default (GNU `Fkill_local_variable` swaps in the global binding,
/// src/data.c:2349-2378): the evaluator's depth limit follows. Before the
/// fix the limit kept the killed local 200.
#[test]
fn green_kill_local_variable_restores_the_default_max_lisp_eval_depth() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        r##"
(progn
  (defun neovm-gr-d (n) (if (= n 0) 0 (1+ (neovm-gr-d (1- n)))))
  (with-temp-buffer
    (setq-local max-lisp-eval-depth 200)
    (kill-local-variable 'max-lisp-eval-depth)
    (condition-case e (neovm-gr-d 300) (error (car e)))))
"##,
        expect_test::expect![[r#""OK 300""#]],
    );
}

/// The same for `kill-all-local-variables` (GNU `reset_buffer_local_variables`,
/// src/buffer.c:1136-1245).
#[test]
fn green_kill_all_local_variables_restores_the_default_max_lisp_eval_depth() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        r##"
(progn
  (defun neovm-gr-d (n) (if (= n 0) 0 (1+ (neovm-gr-d (1- n)))))
  (with-temp-buffer
    (setq-local max-lisp-eval-depth 200)
    (kill-all-local-variables)
    (condition-case e (neovm-gr-d 300) (error (car e)))))
"##,
        expect_test::expect![[r#""OK 300""#]],
    );
}

/// Inside a thread (an owner that is not dormant), `kill-all-local-variables`
/// under the thread's own `let` of a mirrored variable leaves that `let` in
/// force: the buffer's local goes, and the limit is the let's 5000, not the
/// canonical default.
#[test]
fn green_kill_all_local_variables_in_a_thread_keeps_its_own_let() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        r##"
(progn
  (defun neovm-gr-d (n) (if (= n 0) 0 (1+ (neovm-gr-d (1- n)))))
  (thread-join
   (make-thread
    (lambda ()
      (let ((max-lisp-eval-depth 5000))
        (with-temp-buffer
          (setq-local max-lisp-eval-depth 200)
          (kill-all-local-variables)
          (condition-case e (neovm-gr-d 1000) (error (car e))))))
    "gr-kall")))
"##,
        expect_test::expect![[r#""OK 1000""#]],
    );
}

/// `set-default-toplevel-value` under another thread's `let` writes the
/// toplevel value every other thread sees (GNU eval.c:827-840 stores the
/// specpdl old value, which the thread switch swaps in): a thread that was
/// parked across it obeys the new limit.
#[test]
fn green_a_parked_thread_obeys_another_threads_toplevel_max_lisp_eval_depth() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        r##"
(progn
  (defvar neovm-gr-st nil)
  (defun neovm-gr-deep2 (n) (if (= n 0) 0 (1+ (neovm-gr-deep2 (1- n)))))
  (setq neovm-gr-st nil)
  (let* ((old (default-toplevel-value 'max-lisp-eval-depth))
         (b (make-thread
             (lambda ()
               (while (not (eq neovm-gr-st 'set)) (thread-yield))
               (condition-case err (neovm-gr-deep2 600) (error (car err))))
             "gr-tb"))
         (a (make-thread
             (lambda ()
               (let ((max-lisp-eval-depth 5000))
                 (thread-yield)
                 (set-default-toplevel-value 'max-lisp-eval-depth 300)
                 (setq neovm-gr-st 'set)
                 (thread-yield)))
             "gr-ta")))
    (prog1 (list (thread-join a) (thread-join b))
      (set-default-toplevel-value 'max-lisp-eval-depth old))))
"##,
        expect_test::expect![[r#""OK (nil excessive-lisp-nesting)""#]],
    );
}

/// `select-window` makes its window's buffer current (GNU `select_window`,
/// window.c:536, `Fset_buffer (w->contents)`, even for the selected window),
/// so the depth limit follows that buffer's local value and returns to the
/// default when the old buffer is shown again (Option S r2, lead #21940).
#[test]
fn green_select_window_makes_the_depth_limit_follow_the_window_buffer() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        r##"
(progn
  (defun neovm-gr-d (n) (if (= n 0) 0 (1+ (neovm-gr-d (1- n)))))
  (byte-compile 'neovm-gr-d)
  (let ((x (generate-new-buffer " gr-sw"))
        (old (window-buffer (selected-window))))
    (with-current-buffer x (setq-local max-lisp-eval-depth 200))
    (set-window-buffer (selected-window) x)
    (set-buffer old)
    (prog1
        (list (condition-case e (neovm-gr-d 300) (error (car e)))
              (progn (select-window (selected-window))
                     (condition-case e (neovm-gr-d 300) (error (car e))))
              (progn (set-window-buffer (selected-window) old)
                     (set-buffer x)
                     (select-window (selected-window))
                     (condition-case e (neovm-gr-d 300) (error (car e)))))
      (kill-buffer x))))
"##,
        expect_test::expect![[r#""OK (300 error 300)""#]],
    );
}

/// A buffer switch makes the mirrored variables follow the new current
/// buffer (GNU `set_buffer_internal_2`, src/buffer.c:2342-2392, swaps the
/// forwarded buffer-local bindings, so a C variable shows the new buffer's
/// value). Leaving a buffer whose local depth limit is 200 restores the
/// default limit.
#[test]
fn green_a_buffer_switch_makes_the_depth_limit_follow_the_buffer() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        r##"
(progn
  (defun neovm-gr-d (n) (if (= n 0) 0 (1+ (neovm-gr-d (1- n)))))
  (byte-compile 'neovm-gr-d)
  (let ((x (generate-new-buffer " gr-x")))
    (with-current-buffer x (setq-local max-lisp-eval-depth 200))
    (prog1
        (list (with-current-buffer x (condition-case e (neovm-gr-d 300) (error (car e))))
              (condition-case e (neovm-gr-d 300) (error (car e))))
      (kill-buffer x))))
"##,
        expect_test::expect![[r#""OK (error 300)""#]],
    );
}

/// A thread's `quit-flag`, set under its own `inhibit-quit`, is global: Main,
/// not inhibited, claims it while the setter still sits in its `let` (GNU
/// `Vquit_flag` is one variable, eval.c:4439, and `maybe_quit`, eval.c:1890,
/// reads it on whichever thread runs). Every cross-thread step waits on a
/// mutex/condition handshake, so the answer is the same in any interleaving
/// (cired2 #21851: GNU gives the same answer through mutex/condvar sync and
/// through busy-yield sync).
#[test]
fn green_main_claims_a_quit_flag_set_under_another_threads_inhibit_quit() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        r##"
(let* ((m (make-mutex))
       (cv (make-condition-variable m))
       (stage 0)
       (a (make-thread
           (lambda ()
             (let ((inhibit-quit t))
               (with-mutex m
                 (setq quit-flag t)
                 (setq stage 1)
                 (condition-notify cv)
                 (while (< stage 2) (condition-wait cv))))
             (if quit-flag 'quit-pending 'no-quit))))
       (main-result
        (condition-case nil
            (with-mutex m
              (while (< stage 1) (condition-wait cv))
              (let ((i 0)) (while (< i 1000) (setq i (1+ i))))
              'main-no-quit)
          (quit 'main-quit))))
  (with-mutex m (setq stage 2) (condition-notify cv))
  (list main-result (thread-join a)))
"##,
        expect_test::expect![[r#""OK (main-quit no-quit)""#]],
    );
}

/// A thread parked in `condition-wait` sees the `quit-flag` another thread
/// stored meanwhile, and its clear is what the storer sees after (cired2's
/// #21831 scenario: a store while a thread is parked must reach that thread
/// when it runs again). Both sides hold `inhibit-quit`, so nobody quits.
#[test]
fn green_a_parked_thread_sees_a_quit_flag_stored_while_it_waited() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        r##"
(let* ((m (make-mutex))
       (cv (make-condition-variable m))
       (stage 0)
       (seen 'unset)
       (a (make-thread
           (lambda ()
             (let ((inhibit-quit t))
               (with-mutex m
                 (setq stage 1)
                 (condition-notify cv)
                 (while (< stage 2) (condition-wait cv))
                 (setq seen quit-flag)
                 (setq quit-flag nil)
                 (setq stage 3)
                 (condition-notify cv)))))))
  (let ((inhibit-quit t))
    (with-mutex m
      (while (< stage 1) (condition-wait cv))
      (setq quit-flag t)
      (setq stage 2)
      (condition-notify cv)
      (while (< stage 3) (condition-wait cv))))
  (thread-join a)
  (list seen quit-flag))
"##,
        expect_test::expect![[r#""OK (t nil)""#]],
    );
}

/// The reverse: a thread parks holding a `quit-flag` it set, another thread
/// clears it, and the parked thread sees the clear when it runs again.
#[test]
fn green_a_parked_thread_sees_its_quit_flag_cleared_while_it_waited() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        r##"
(let* ((m (make-mutex))
       (cv (make-condition-variable m))
       (stage 0)
       (seen 'unset)
       (main-seen 'unset)
       (a (make-thread
           (lambda ()
             (let ((inhibit-quit t))
               (with-mutex m
                 (setq quit-flag t)
                 (setq stage 1)
                 (condition-notify cv)
                 (while (< stage 2) (condition-wait cv))
                 (setq seen quit-flag)
                 (setq stage 3)
                 (condition-notify cv)))))))
  (let ((inhibit-quit t))
    (with-mutex m
      (while (< stage 1) (condition-wait cv))
      (setq main-seen quit-flag)
      (setq quit-flag nil)
      (setq stage 2)
      (condition-notify cv)
      (while (< stage 3) (condition-wait cv))))
  (thread-join a)
  (list main-seen seen quit-flag))
"##,
        expect_test::expect![[r#""OK (t nil nil)""#]],
    );
}

/// `set-buffer-local-toplevel-value` in the current buffer, outside any
/// `let` of the variable, gives the buffer a local value at once (GNU
/// eval.c:875-876, `Fset (Fmake_local_variable (var), value)`), so the depth
/// limit is the new local right away (Option S r2, lead #21940 item 5).
#[test]
fn green_set_buffer_local_toplevel_value_sets_the_current_buffers_depth_limit() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        r##"
(progn
  (defun neovm-gr-d (n) (if (= n 0) 0 (1+ (neovm-gr-d (1- n)))))
  (byte-compile 'neovm-gr-d)
  (list (with-temp-buffer
          (set-buffer-local-toplevel-value 'max-lisp-eval-depth 200)
          (list max-lisp-eval-depth (local-variable-p 'max-lisp-eval-depth)
                (condition-case e (neovm-gr-d 300) (error (car e)))))
        (condition-case e (neovm-gr-d 300) (error (car e)))))
"##,
        expect_test::expect![[r#""OK ((200 t error) 300)""#]],
    );
}

/// A buffer-local max-lisp-eval-depth in a third buffer changes nothing for
/// switches between two other buffers: each sees the global limit, and the
/// third buffer sees its own (GNU `set_buffer_internal_2` swaps only the
/// bindings of the buffer left and the buffer entered, buffer.c:2374-2391).
/// The recursion is byte-compiled so the limit the bytecode VM reads, the
/// host mirror, decides; GNU's bytecode-to-bytecode call signals `error`
/// past the limit (bytecode.c:788). Option S r3 (lead #22094).
#[test]
fn green_a_local_in_a_third_buffer_leaves_other_switches_at_the_global_limit() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        r##"
(progn
  (defun neovm-gr-d (n) (if (= n 0) 0 (1+ (neovm-gr-d (1- n)))))
  (byte-compile 'neovm-gr-d)
  (let ((a (generate-new-buffer " gr-a"))
        (b (generate-new-buffer " gr-b"))
        (c (generate-new-buffer " gr-c"))
        (out nil))
    (with-current-buffer c (setq-local max-lisp-eval-depth 200))
    (dotimes (_ 2)
      (set-buffer a)
      (push (list max-lisp-eval-depth (condition-case e (neovm-gr-d 300) (error (car e)))) out)
      (set-buffer b)
      (push (list max-lisp-eval-depth (condition-case e (neovm-gr-d 300) (error (car e)))) out))
    (set-buffer c)
    (push (list max-lisp-eval-depth (condition-case e (neovm-gr-d 300) (error (car e)))) out)
    (set-buffer a)
    (push (list max-lisp-eval-depth (condition-case e (neovm-gr-d 300) (error (car e)))) out)
    (prog1 (nreverse out) (mapc #'kill-buffer (list a b c)))))
"##,
        expect_test::expect![[
            r#""OK ((1600 300) (1600 300) (1600 300) (1600 300) (200 error) (1600 300))""#
        ]],
    );
}

/// A buffer-local `inhibit-quit` follows the current buffer: inside the
/// buffer a set `quit-flag` waits; leaving the buffer, the next quit check
/// quits (GNU: `Vinhibit_quit` is swapped in with the buffer's bindings, and
/// `maybe_quit` reads it, eval.c:1890). Option S r3 (lead #22079 item 4).
#[test]
fn green_a_buffer_local_inhibit_quit_follows_the_current_buffer() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        r##"
(let ((x (generate-new-buffer " gr-q")))
  (with-current-buffer x (setq-local inhibit-quit t))
  (prog1
      (list (with-current-buffer x
              (setq quit-flag t)
              (let ((i 0)) (while (< i 1000) (setq i (1+ i))))
              (prog1 quit-flag (setq quit-flag nil)))
            (condition-case nil
                (progn (with-current-buffer x (setq quit-flag t))
                       (let ((i 0)) (while (< i 1000) (setq i (1+ i))))
                       'no-quit)
              (quit 'quit)))
    (kill-buffer x)))
"##,
        expect_test::expect![[r#""OK (t quit)""#]],
    );
}

/// `kill-local-variable` of an uninterned symbol named `max-lisp-eval-depth`
/// removes only that symbol's local (GNU `Fkill_local_variable` finds the
/// binding by `assq_no_quit` of the symbol itself, src/data.c:2396), so the
/// buffer keeps its real local limit and the other buffer the default.
/// Byte-compiled, so the host mirror decides (bytecode.c:788). Option S r4
/// (lead #22248 B1). RED at b367aaf453: `(error error)`.
#[test]
fn green_an_uninterned_namesakes_kill_local_keeps_the_depth_limit() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        r##"
(progn
  (defun neovm-gr-d (n) (if (= n 0) 0 (1+ (neovm-gr-d (1- n)))))
  (byte-compile 'neovm-gr-d)
  (let ((x (generate-new-buffer " gr-un"))
        (s (make-symbol "max-lisp-eval-depth")))
    (with-current-buffer x
      (setq-local max-lisp-eval-depth 200)
      (make-local-variable s)
      (kill-local-variable s))
    (prog1
        (list (with-current-buffer x (condition-case e (neovm-gr-d 300) (error (car e))))
              (condition-case e (neovm-gr-d 300) (error (car e))))
      (kill-buffer x))))
"##,
        expect_test::expect![[r#""OK (error 300)""#]],
    );
}

/// A `setq` of an automatic buffer-local `max-lisp-eval-depth` (GNU
/// `make-variable-buffer-local`, then `set_internal` conses the local onto
/// the buffer's `local_var_alist`, src/data.c:1766-1782) gives that buffer
/// its own limit;
/// the other buffer keeps the default. Option S r4 (lead #22248 M2).
#[test]
fn green_an_automatic_local_depth_limit_follows_the_buffer() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        r##"
(progn
  (defun neovm-gr-d (n) (if (= n 0) 0 (1+ (neovm-gr-d (1- n)))))
  (byte-compile 'neovm-gr-d)
  (make-variable-buffer-local 'max-lisp-eval-depth)
  (let ((x (generate-new-buffer " gr-al")))
    (with-current-buffer x (setq max-lisp-eval-depth 200))
    (prog1
        (list (local-variable-p 'max-lisp-eval-depth x)
              (condition-case e (neovm-gr-d 300) (error (car e)))
              (with-current-buffer x (condition-case e (neovm-gr-d 300) (error (car e))))
              (condition-case e (neovm-gr-d 300) (error (car e))))
      (kill-buffer x))))
"##,
        expect_test::expect![[r#""OK (t 300 error 300)""#]],
    );
}

/// `kill-all-local-variables` keeps a `permanent-local` `max-lisp-eval-depth`
/// (GNU `reset_buffer_local_variables` skips it, src/buffer.c:1136-1245):
/// the buffer still has its limit after a switch away and back. Option S r4
/// (lead #22248 M3).
#[test]
fn green_kill_all_keeps_a_permanent_local_depth_limit() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        r##"
(progn
  (defun neovm-gr-d (n) (if (= n 0) 0 (1+ (neovm-gr-d (1- n)))))
  (byte-compile 'neovm-gr-d)
  (put 'max-lisp-eval-depth 'permanent-local t)
  (let ((x (generate-new-buffer " gr-pl")))
    (with-current-buffer x
      (setq-local max-lisp-eval-depth 200)
      (kill-all-local-variables))
    (prog1
        (list (local-variable-p 'max-lisp-eval-depth x)
              (condition-case e (neovm-gr-d 300) (error (car e)))
              (with-current-buffer x (condition-case e (neovm-gr-d 300) (error (car e))))
              (condition-case e (neovm-gr-d 300) (error (car e))))
      (kill-buffer x))))
"##,
        expect_test::expect![[r#""OK (t 300 error 300)""#]],
    );
}

/// `make-indirect-buffer` with CLONE copies the base's locals (GNU
/// `clone_per_buffer_values`, src/buffer.c:727-758, called at :942), so the
/// clone has the
/// base's local limit. Option S r4 (lead #22248 M4).
#[test]
fn green_an_indirect_clone_has_its_bases_depth_limit() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        r##"
(progn
  (defun neovm-gr-d (n) (if (= n 0) 0 (1+ (neovm-gr-d (1- n)))))
  (byte-compile 'neovm-gr-d)
  (let* ((base (generate-new-buffer " gr-base"))
         (clone (progn (with-current-buffer base (setq-local max-lisp-eval-depth 200))
                       (make-indirect-buffer base " gr-clone" t))))
    (prog1
        (list (buffer-local-value 'max-lisp-eval-depth clone)
              (local-variable-p 'max-lisp-eval-depth clone)
              (condition-case e (neovm-gr-d 300) (error (car e)))
              (with-current-buffer clone (condition-case e (neovm-gr-d 300) (error (car e))))
              (condition-case e (neovm-gr-d 300) (error (car e))))
      (kill-buffer clone) (kill-buffer base))))
"##,
        expect_test::expect![[r#""OK (200 t 300 error 300)""#]],
    );
}

/// GNU `condition_wait_callback` (`src/thread.c:456-475`) always reacquires
/// the condition variable's mutex at `saved_count` before raising a signal or
/// quit. Attested against GNU Emacs 31.1 (`linux-gtk3`).
#[test]
fn green_condition_wait_quit_restores_mutex_and_lock_count() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        r##"
(let* ((m (make-mutex))
       (cv (make-condition-variable m))
       (res nil)
       (w (make-thread
           (lambda ()
             (mutex-lock m)
             (mutex-lock m)
             (let ((caught
                    (condition-case e
                        (progn (condition-wait cv) 'woke)
                      (quit (list 'quit e)))))
               ;; Must still hold m at recursive lock count 2 before unwinding.
               (let ((u1 (condition-case e (progn (mutex-unlock m) 'ok) (error (car e))))
                     (u2 (condition-case e (progn (mutex-unlock m) 'ok) (error (car e))))
                     (u3 (condition-case e (progn (mutex-unlock m) 'ok) (error (car e)))))
                 (setq res (list caught u1 u2 u3))))))))
  (while (not (eq (thread--blocker w) cv)) (thread-yield))
  (thread-signal w 'quit nil)
  (while (thread-live-p w) (thread-yield))
  (thread-join w)
  (let* ((m2 (make-mutex))
         (cv2 (make-condition-variable m2))
         (res2 nil)
         (w2 (make-thread
              (lambda ()
                (setq res2
                      (condition-case e
                          (with-mutex m2
                            (with-mutex m2
                              (condition-wait cv2)
                              'woke))
                        (quit (list 'quit e))
                        (error (list 'error e))))))))
    (while (not (eq (thread--blocker w2) cv2)) (thread-yield))
    (thread-signal w2 'quit nil)
    (while (thread-live-p w2) (thread-yield))
    (thread-join w2)
    (let* ((m3 (make-mutex))
           (cv3 (make-condition-variable m3))
           (res3 (condition-case e
                     (with-mutex m3
                       (with-mutex m3
                         (setq quit-flag t)
                         (condition-wait cv3)
                         'woke))
                   (quit (list 'quit e))
                   (error (list 'error e)))))
      (mutex-lock m2) (mutex-unlock m2)
      (mutex-lock m3) (mutex-unlock m3)
      (list res res2 res3 'all-unlocked))))
"##,
        expect_test::expect![[
            r#""OK (((quit (quit)) ok ok error) (quit (quit)) (quit (quit)) all-unlocked)""#
        ]],
    );
}

/// r7 B9 row (a): A requires X and parks inside X's body; B requires X while
/// X is still loading. X is not in `features` yet, so B loads it again: GNU
/// never makes a requirer wait for another thread's load (fns.c Frequire,
/// :3842-3858). The body counter reads 2.
#[test]
fn green_b9_a_concurrent_require_of_a_loading_feature_loads_it_again() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        r##"
(let* ((dir (make-temp-file "neovm-b9a" t)))
  (defvar neovm-b9a-m (make-mutex)) (defvar neovm-b9a-cv (make-condition-variable neovm-b9a-m))
  (defvar neovm-b9a-count 0) (defvar neovm-b9a-go nil)
  (setq neovm-b9a-count 0 neovm-b9a-go nil)
  (unwind-protect
      (progn
        (with-temp-file (expand-file-name "neovm-b9a.el" dir)
          (insert "(with-mutex neovm-b9a-m (setq neovm-b9a-count (1+ neovm-b9a-count)) (condition-notify neovm-b9a-cv t)
                     (when (= neovm-b9a-count 1) (while (not neovm-b9a-go) (condition-wait neovm-b9a-cv))))
                   (provide 'neovm-b9a)"))
        (setq load-path (cons dir load-path))
        (let ((a (make-thread (lambda () (require 'neovm-b9a) 'a-done))))
          (with-mutex neovm-b9a-m (while (< neovm-b9a-count 1) (condition-wait neovm-b9a-cv)))
          (let ((rb (thread-join (make-thread (lambda () (require 'neovm-b9a) 'b-done)))))
            (with-mutex neovm-b9a-m (setq neovm-b9a-go t) (condition-notify neovm-b9a-cv t))
            (list rb (thread-join a) neovm-b9a-count (featurep 'neovm-b9a)))))
    (setq load-path (delete dir load-path))
    (delete-directory dir t)))
"##,
        expect_test::expect![[r#""OK (b-done a-done 2 t)""#]],
    );
}

/// r7 B9 row (b): A requires X, whose body waits until B is inside Y and
/// then requires Y; B does the mirror image. Neither feature is provided
/// before its body's `require` returns, so the two loads reload each other
/// until the shared nesting list counts a feature more than 3 times, and
/// both threads get "Recursive `require'" (fns.c:3842-3851). Nothing
/// deadlocks. Only the error symbols are asserted: which feature the message
/// names depends on the interleaving, and its quoting is a separate
/// LOCAL-ISSUES entry.
#[test]
fn green_b9_b_cross_requires_reach_the_recursive_require_limit() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        r##"
(let* ((dir (make-temp-file "neovm-b9b" t)))
  (defvar neovm-b9b-m (make-mutex)) (defvar neovm-b9b-cv (make-condition-variable neovm-b9b-m))
  (defvar neovm-b9b-in nil)
  (setq neovm-b9b-in nil)
  (unwind-protect
      (progn
        (with-temp-file (expand-file-name "neovm-b9b-x.el" dir)
          (insert "(with-mutex neovm-b9b-m (push 'x neovm-b9b-in) (condition-notify neovm-b9b-cv t)
                     (while (not (memq 'y neovm-b9b-in)) (condition-wait neovm-b9b-cv)))
                   (require 'neovm-b9b-y) (provide 'neovm-b9b-x)"))
        (with-temp-file (expand-file-name "neovm-b9b-y.el" dir)
          (insert "(with-mutex neovm-b9b-m (push 'y neovm-b9b-in) (condition-notify neovm-b9b-cv t)
                     (while (not (memq 'x neovm-b9b-in)) (condition-wait neovm-b9b-cv)))
                   (require 'neovm-b9b-x) (provide 'neovm-b9b-y)"))
        (setq load-path (cons dir load-path))
        (let ((a (make-thread (lambda () (condition-case e (require 'neovm-b9b-x) (error (car e))))))
              (b (make-thread (lambda () (condition-case e (require 'neovm-b9b-y) (error (car e)))))))
          (list (thread-join a) (thread-join b) (featurep 'neovm-b9b-x) (featurep 'neovm-b9b-y))))
    (setq load-path (delete dir load-path))
    (delete-directory dir t)))
"##,
        expect_test::expect![[r#""OK (error error nil nil)""#]],
    );
}

/// r7 B9 row (c): A, inside X's load, joins T, which requires Z. The join
/// releases the global lock (and with it any load lock), so T loads Z and
/// finishes, then A finishes X.
#[test]
fn green_b9_c_a_load_that_joins_a_requiring_thread_finishes() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        r##"
(let* ((dir (make-temp-file "neovm-b9c" t)))
  (defvar neovm-b9c-log nil)
  (setq neovm-b9c-log nil)
  (unwind-protect
      (progn
        (with-temp-file (expand-file-name "neovm-b9c-z.el" dir)
          (insert "(push 'z-loaded neovm-b9c-log) (provide 'neovm-b9c-z)"))
        (with-temp-file (expand-file-name "neovm-b9c-x.el" dir)
          (insert "(push 'x-start neovm-b9c-log)
                   (push (thread-join (make-thread (lambda () (require 'neovm-b9c-z) 't-done))) neovm-b9c-log)
                   (push 'x-end neovm-b9c-log) (provide 'neovm-b9c-x)"))
        (setq load-path (cons dir load-path))
        (list (thread-join (make-thread (lambda () (require 'neovm-b9c-x) 'a-done)))
              (reverse neovm-b9c-log)))
    (setq load-path (delete dir load-path))
    (delete-directory dir t)))
"##,
        expect_test::expect![[r#""OK (a-done (x-start z-loaded t-done x-end))""#]],
    );
}

/// r7 B9 row (d): five threads load one file whose body parks. GNU's
/// `Vloads_in_progress` is one static list (lread.c:237), so the fifth load
/// finds the file there four times and signals "Recursive load"
/// (lread.c:1300-1316). RED on main 3cf5386bac: each thread kept its own
/// list and all five loaded.
#[test]
fn green_b9_d_recursive_load_counts_across_threads() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        r##"
(let* ((dir (make-temp-file "neovm-b9d" t)))
  (defvar neovm-b9-m (make-mutex)) (defvar neovm-b9-cv (make-condition-variable neovm-b9-m))
  (defvar neovm-b9-entered 0) (defvar neovm-b9-failed nil) (defvar neovm-b9-go nil)
  (defun neovm-b9-park-loads (file n)
  "Start N threads that each load FILE, whose body parks until released.
Return (ENTERED FAILED LOADED): bodies entered, error messages, and loads
that returned."
  (setq neovm-b9-entered 0 neovm-b9-failed nil neovm-b9-go nil)
  (let ((ts (mapcar (lambda (_)
                      (make-thread
                       (lambda ()
                         (condition-case e (progn (load file nil t) 'loaded)
                           (error (with-mutex neovm-b9-m
                                    ;; GNU's data: (error "Recursive load" FOUND . IN-PROGRESS).
                                    (push (list (car e) (cadr e) (length (cddr e))
                                                (seq-every-p (lambda (f) (string= f file)) (cddr e)))
                                          neovm-b9-failed)
                                              (condition-notify neovm-b9-cv t))
                                  'failed)))))
                    (number-sequence 1 n))))
    (with-mutex neovm-b9-m
      (while (< (+ neovm-b9-entered (length neovm-b9-failed)) n) (condition-wait neovm-b9-cv))
      (setq neovm-b9-go t) (condition-notify neovm-b9-cv t))
    (let ((results (mapcar #'thread-join ts)))
      (list neovm-b9-entered neovm-b9-failed (length (delq 'failed results))))))
  (unwind-protect
      (progn
        (with-temp-file (expand-file-name "neovm-b9-park.el" dir)
          (insert "(with-mutex neovm-b9-m (setq neovm-b9-entered (1+ neovm-b9-entered)) (condition-notify neovm-b9-cv t)
                     (while (not neovm-b9-go) (condition-wait neovm-b9-cv)))"))
        (neovm-b9-park-loads (expand-file-name "neovm-b9-park.el" dir) 5))
    (delete-directory dir t)))
"##,
        expect_test::expect![[r#""OK (4 ((error \"Recursive load\" 5 t)) 4)""#]],
    );
}

/// r7 B9 row (e): A loads X, which loads Y, whose body parks in
/// condition-wait. A's entry for Y stays on the shared list across the wait
/// (GNU releases only the global lock there), so of four more threads
/// loading Y, three fit and the fourth gets "Recursive load". RED on main
/// 3cf5386bac: the four other threads counted only their own loads.
#[test]
fn green_b9_e_a_nested_load_parked_in_condition_wait_keeps_its_entry() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        r##"
(let* ((dir (make-temp-file "neovm-b9e" t))
       (y (expand-file-name "neovm-b9-park.el" dir))
       (x (expand-file-name "neovm-b9e-x.el" dir)))
  (defvar neovm-b9-m (make-mutex)) (defvar neovm-b9-cv (make-condition-variable neovm-b9-m))
  (defvar neovm-b9-entered 0) (defvar neovm-b9-failed nil) (defvar neovm-b9-go nil)
  (defun neovm-b9-park-loads (file n)
  "Start N threads that each load FILE, whose body parks until released.
Return (ENTERED FAILED LOADED): bodies entered, error messages, and loads
that returned."
  (setq neovm-b9-entered 0 neovm-b9-failed nil neovm-b9-go nil)
  (let ((ts (mapcar (lambda (_)
                      (make-thread
                       (lambda ()
                         (condition-case e (progn (load file nil t) 'loaded)
                           (error (with-mutex neovm-b9-m (push (cadr e) neovm-b9-failed)
                                              (condition-notify neovm-b9-cv t))
                                  'failed)))))
                    (number-sequence 1 n))))
    (with-mutex neovm-b9-m
      (while (< (+ neovm-b9-entered (length neovm-b9-failed)) n) (condition-wait neovm-b9-cv))
      (setq neovm-b9-go t) (condition-notify neovm-b9-cv t))
    (let ((results (mapcar #'thread-join ts)))
      (list neovm-b9-entered neovm-b9-failed (length (delq 'failed results))))))
  (defvar neovm-b9e-y nil)
  (setq neovm-b9e-y y neovm-b9-entered 0 neovm-b9-failed nil neovm-b9-go nil)
  (unwind-protect
      (progn
        (with-temp-file (expand-file-name "neovm-b9-park.el" dir)
          (insert "(with-mutex neovm-b9-m (setq neovm-b9-entered (1+ neovm-b9-entered)) (condition-notify neovm-b9-cv t)
                     (while (not neovm-b9-go) (condition-wait neovm-b9-cv)))"))
        (with-temp-file x (insert "(load neovm-b9e-y nil t)"))
        (let ((a (make-thread (lambda () (load x nil t) 'loaded))))
          (with-mutex neovm-b9-m (while (< neovm-b9-entered 1) (condition-wait neovm-b9-cv)))
          (let ((bs (mapcar (lambda (_)
                              (make-thread
                               (lambda ()
                                 (condition-case e (progn (load y nil t) 'loaded)
                                   (error (with-mutex neovm-b9-m (push (cadr e) neovm-b9-failed)
                                                      (condition-notify neovm-b9-cv t))
                                          'failed)))))
                            '(1 2 3 4))))
            (with-mutex neovm-b9-m
              (while (< (+ neovm-b9-entered (length neovm-b9-failed)) 5) (condition-wait neovm-b9-cv))
              (setq neovm-b9-go t) (condition-notify neovm-b9-cv t))
            (let ((results (mapcar #'thread-join bs)))
              (list (thread-join a) neovm-b9-entered neovm-b9-failed
                    (length (delq 'failed results)))))))
    (delete-directory dir t)))
"##,
        expect_test::expect![[r#""OK (loaded 4 (\"Recursive load\") 3)""#]],
    );
}

/// r7 B9 row (f): five `throw`s and five `quit`s out of loads of one file
/// each restore the shared list on the way out (record_load_unwind,
/// lread.c:931), so five threads loading a parking file afterwards still
/// fit exactly four, as in row (d).
#[test]
fn green_b9_f_throw_and_quit_out_of_a_load_restore_the_list() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        r##"
(let* ((dir (make-temp-file "neovm-b9f" t))
       (thrower (expand-file-name "neovm-b9f-throw.el" dir))
       (quitter (expand-file-name "neovm-b9f-quit.el" dir)))
  (defvar neovm-b9-m (make-mutex)) (defvar neovm-b9-cv (make-condition-variable neovm-b9-m))
  (defvar neovm-b9-entered 0) (defvar neovm-b9-failed nil) (defvar neovm-b9-go nil)
  (defun neovm-b9-park-loads (file n)
  "Start N threads that each load FILE, whose body parks until released.
Return (ENTERED FAILED LOADED): bodies entered, error messages, and loads
that returned."
  (setq neovm-b9-entered 0 neovm-b9-failed nil neovm-b9-go nil)
  (let ((ts (mapcar (lambda (_)
                      (make-thread
                       (lambda ()
                         (condition-case e (progn (load file nil t) 'loaded)
                           (error (with-mutex neovm-b9-m (push (cadr e) neovm-b9-failed)
                                              (condition-notify neovm-b9-cv t))
                                  'failed)))))
                    (number-sequence 1 n))))
    (with-mutex neovm-b9-m
      (while (< (+ neovm-b9-entered (length neovm-b9-failed)) n) (condition-wait neovm-b9-cv))
      (setq neovm-b9-go t) (condition-notify neovm-b9-cv t))
    (let ((results (mapcar #'thread-join ts)))
      (list neovm-b9-entered neovm-b9-failed (length (delq 'failed results))))))
  (unwind-protect
      (progn
        (with-temp-file (expand-file-name "neovm-b9-park.el" dir)
          (insert "(with-mutex neovm-b9-m (setq neovm-b9-entered (1+ neovm-b9-entered)) (condition-notify neovm-b9-cv t)
                     (while (not neovm-b9-go) (condition-wait neovm-b9-cv)))"))
        (with-temp-file thrower (insert "(throw 'neovm-b9f-out 'thrown)"))
        (with-temp-file quitter (insert "(signal 'quit nil)"))
        (dotimes (_ 5) (catch 'neovm-b9f-out (load thrower nil t)))
        (dotimes (_ 5) (condition-case nil (load quitter nil t) (quit nil)))
        (neovm-b9-park-loads (expand-file-name "neovm-b9-park.el" dir) 5))
    (delete-directory dir t)))
"##,
        expect_test::expect![[r#""OK (4 (\"Recursive load\") 4)""#]],
    );
}

/// r7 B9 row (g): GNU's load unwind RESTORES the list it saw on entry
/// (record_load_unwind, lread.c:931). T1 enters, T2 enters, T1 exits (its
/// restore drops T2's live entry), T2 exits (its restore brings back T1's
/// finished one). The stale entry stays, so of six threads that then load
/// the file together only three fit. Truncating by length would leave no
/// entry and fit four. Every step is a mutex/condvar handshake.
#[test]
fn green_b9_g_an_interleaved_unwind_leaves_the_entry_gnu_leaves() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        r##"
(let* ((dir (make-temp-file "neovm-b9g" t))
       (file (expand-file-name "neovm-b9g.el" dir)))
  (defvar neovm-b9g-m (make-mutex)) (defvar neovm-b9g-cv (make-condition-variable neovm-b9g-m))
  (defvar neovm-b9g-entered nil) (defvar neovm-b9g-released nil) (defvar neovm-b9g-failed nil)
  (setq neovm-b9g-entered nil neovm-b9g-released nil neovm-b9g-failed nil)
  (unwind-protect
      (progn
        (with-temp-file file
          (insert "(with-mutex neovm-b9g-m (push (current-thread) neovm-b9g-entered) (condition-notify neovm-b9g-cv t)
                     (while (not (memq (current-thread) neovm-b9g-released)) (condition-wait neovm-b9g-cv)))"))
        (let* ((start (lambda ()
                        (make-thread (lambda ()
                                       (condition-case e (progn (load file nil t) 'loaded)
                                         (error (with-mutex neovm-b9g-m (push (cadr e) neovm-b9g-failed)
                                                            (condition-notify neovm-b9g-cv t))
                                                'failed))))))
               (wait-for (lambda (pred) (with-mutex neovm-b9g-m (while (not (funcall pred)) (condition-wait neovm-b9g-cv)))))
               (release (lambda (th) (with-mutex neovm-b9g-m (push th neovm-b9g-released) (condition-notify neovm-b9g-cv t)))))
          (let ((t1 (funcall start)))
            (funcall wait-for (lambda () (memq t1 neovm-b9g-entered)))
            (let ((t2 (funcall start)))
              (funcall wait-for (lambda () (memq t2 neovm-b9g-entered)))
              (funcall release t1) (thread-join t1)
              (funcall release t2) (thread-join t2)))
          (setq neovm-b9g-entered nil)
          (let ((ws (mapcar (lambda (_) (funcall start)) '(1 2 3 4 5 6))))
            (funcall wait-for (lambda () (= (+ (length neovm-b9g-entered) (length neovm-b9g-failed)) 6)))
            (let ((n (length neovm-b9g-entered)) (nf (length neovm-b9g-failed)))
              (dolist (w ws) (funcall release w))
              (mapc #'thread-join ws)
              (list n nf)))))
    (delete-directory dir t)))
"##,
        expect_test::expect![[r#""OK (3 3)""#]],
    );
}

/// PVM step 4 R1: debug-on-exit from a thread. (a) A callee frame flagged by
/// `backtrace-debug`; (b) the thread function's OWN frame, which GNU records
/// because `invoke_thread_function` calls it through `Ffuncall`
/// (`src/thread.c:743-749`, `src/eval.c:3204`, `:3214-3215`). The creator is
/// chosen with `fboundp`: GNU has no `neomacs-make-parallel-thread`, and only
/// a parallel owner reaches the owner path this row pins (a Green
/// `make-thread` already matched GNU). The stimulus and the compared answer
/// are the same in both editors; `owner_local_test`'s
/// `an_owner_thread_function_that_flags_its_own_frame_runs_the_exit_debugger`
/// asserts the owner was parallel and ran on the serial VM.
#[test]
fn green_debug_on_exit_from_a_thread_function_and_its_callee() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        DEBUG_ON_EXIT_FROM_A_THREAD_FORM,
        expect_test::expect![[r#""OK ((6.0 4) (1.5 1))""#]],
    );
}

/// PVM step 4 deleted the second owner engine and its control knob
/// (`NEOVM_OWNER_INTERPRETER=vmexec`). The knob is set here and ignored: the
/// parallel owner still runs on the serial VM's owner mode, so the row above
/// still matches GNU. While the knob existed it put the owner on the deleted
/// engine, which ran neither exit debugger: on ec6415fb46 this row gave
/// `((6.0 0) (1.5 0))` against GNU's `((6.0 4) (1.5 1))`.
#[test]
fn green_debug_on_exit_from_a_thread_ignores_the_deleted_owner_engine_knob() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    common::assert_oracle_parity_under_envs_expect(
        DEBUG_ON_EXIT_FROM_A_THREAD_FORM,
        &[&[
            ("NEOVM_THREADS", "green"),
            ("NEOVM_OWNER_INTERPRETER", "vmexec"),
        ]],
        expect_test::expect![[r#""OK ((6.0 4) (1.5 1))""#]],
    );
}

/// The stimulus of the two debug-on-exit rows above.
const DEBUG_ON_EXIT_FROM_A_THREAD_FORM: &str = r##"
(progn
  (require 'bytecomp)
  (defvar dx-n 0)
  (setq debugger (lambda (&rest a) (setq dx-n (1+ dx-n)) (car (cdr a))))
  (defun dx-dexit (x) (backtrace-debug 1 t) (+ x 0.5))
  (defun dx-loop (n) (let ((acc 0.0)) (while (> n 0) (setq acc (+ acc (dx-dexit 1.0)) n (1- n))) acc))
  (byte-compile 'dx-dexit) (byte-compile 'dx-loop) (dx-loop 1)
  (let ((spawn (if (fboundp 'neomacs-make-parallel-thread)
                   #'neomacs-make-parallel-thread #'make-thread)))
    (list (progn (setq dx-n 0)
                 (let ((th (funcall spawn (byte-compile (lambda () (dx-loop 4))) "dx-a")))
                   (list (thread-join th) dx-n)))
          (progn (setq dx-n 0)
                 (let ((th (funcall spawn (byte-compile (lambda () (backtrace-debug 1 t) 1.5)) "dx-b")))
                   (list (thread-join th) dx-n))))))
"##;

/// Bounded helper for oracle forms where GNU Emacs 31.1 deliberately hangs
/// forever (`src/thread.c:230-235, 456-475, 838-863, 1101-1116`), whereas
/// Neomacs intentionally diverges by raising `all_threads_blocked()` on Main
/// (established in `a9acf95e4b`).
///
/// MEDIUM 2: each form prints `marker` via `(message ...)` (unbuffered stderr
/// in `--batch`) immediately before entering the blocking call. When
/// `NEOVM_ORACLE_MODE` runs live GNU (`verify` / `live`), we bounded-wait up
/// to 5s for `marker` to arrive (ruling out slow startup), THEN require the
/// process to stay alive for 500ms after the marker (proving it genuinely
/// blocked), and then kill & reap it.
fn canonical_green_oracle_command(
    binary: impl AsRef<std::ffi::OsStr>,
) -> (tempfile::TempDir, neomacs_test_env::PinnedCommand) {
    use neomacs_test_env::{CanonicalEnvironment, CanonicalProfile};

    let dir = tempfile::tempdir().expect("green threads oracle tempdir");
    let home = dir.path().join("home");
    let tmpdir = dir.path().join("tmp");
    std::fs::create_dir_all(&home).expect("create green threads canonical home");
    std::fs::create_dir_all(&tmpdir).expect("create green threads canonical tmpdir");
    let environment = CanonicalEnvironment::new(
        CanonicalProfile::Oracle,
        home,
        tmpdir,
        common::oracle_sandbox::project_root(),
    )
    .expect("canonical environment for green threads oracle child");
    let command = environment.command(binary);
    (dir, command)
}

fn assert_gnu_hangs_bounded(label: &str, marker: &str, form: &str) {
    use std::io::{BufRead, BufReader};
    use std::process::Stdio;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    if !common::oracle_mode_runs_live_gnu() {
        return;
    }
    let emacs = common::oracle_emacs_path();
    let (_sandbox_dir, mut cmd) = canonical_green_oracle_command(&emacs);
    let mut child = cmd
        .args(["-Q", "--batch", "--eval", form])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|err| panic!("{label}: failed to spawn GNU oracle {emacs:?}: {err}"));

    let stderr = child.stderr.take().expect("piped stderr");
    let marker_owned = marker.to_string();
    let (marker_tx, marker_rx) = mpsc::channel::<Result<(), String>>();
    let stderr_thread = std::thread::spawn(move || {
        let mut reader = BufReader::new(stderr);
        let mut line = String::new();
        let mut captured = String::new();
        let mut sent = false;
        while reader.read_line(&mut line).unwrap_or(0) > 0 {
            captured.push_str(&line);
            if !sent && line.contains(&marker_owned) {
                let _ = marker_tx.send(Ok(()));
                sent = true;
            }
            line.clear();
        }
        if !sent {
            let _ = marker_tx.send(Err(captured));
        }
    });

    match marker_rx.recv_timeout(Duration::from_millis(5000)) {
        Ok(Ok(())) => {}
        Ok(Err(stderr_log)) => {
            let status = child.wait().ok();
            let _ = stderr_thread.join();
            panic!(
                "{label}: GNU Emacs 31.1 exited ({status:?}) before printing marker {marker:?}\nstderr:\n{stderr_log}"
            );
        }
        Err(_) => {
            let _ = child.kill();
            let _ = child.wait();
            let _ = stderr_thread.join();
            panic!(
                "{label}: timed out (5s) waiting for GNU Emacs 31.1 to reach marker {marker:?} before blocking call"
            );
        }
    }

    let hang_deadline = Instant::now() + Duration::from_millis(500);
    loop {
        if let Some(status) = child
            .try_wait()
            .unwrap_or_else(|err| panic!("{label}: wait failed: {err}"))
        {
            let out = child.wait_with_output().expect("collect output");
            let _ = stderr_thread.join();
            panic!(
                "{label}: GNU Emacs 31.1 exited early with {status} after reaching {marker:?} instead of hanging\nstdout: {}\nstderr: {}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr),
            );
        }
        if Instant::now() >= hang_deadline {
            let _ = child.kill();
            let _ = child.wait();
            let _ = stderr_thread.join();
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// GNU `src/thread.c:230-235, 456-475, 838-863, 1101-1116`: when the last
/// runnable worker exits while Main is blocked in `condition-wait`,
/// `thread-join` (of a blocked target), or `mutex-lock` (held by a blocked
/// owner), GNU hangs forever (marker-gated bounded hang check: no spurious
/// return, no global closing flag, sibling blocked threads stay alive).
///
/// Neomacs intentionally diverges on Main (`a9acf95e4b`, LOW 3): signals
/// `all_threads_blocked()` on Main (retaking `condition-wait`'s mutex at its
/// saved depth), leaves sibling blocked threads alive and waiting, and leaves
/// `closing == false` so subsequent `make-thread` bodies still execute.
#[test]
fn green_main_deadlock_verdict_when_last_runnable_worker_exits_diverges_from_gnu_hang() {
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    return_if_neovm_enable_oracle_proptest_not_set!();

    // 1. Live attested GNU Emacs 31.1 marker-gated bounded hang contract (3/3 cases).
    assert_gnu_hangs_bounded(
        "gnu-condwait-worker-exit",
        "GNU-MARKER-CONDWAIT",
        r#"(let* ((m (make-mutex)) (cv (make-condition-variable m)))
             (mutex-lock m)
             (make-thread (lambda () 'done))
             (message "GNU-MARKER-CONDWAIT")
             (condition-wait cv)
             (princ "SPURIOUS-CONDWAIT\n"))"#,
    );
    assert_gnu_hangs_bounded(
        "gnu-join-blocked-worker-exit",
        "GNU-MARKER-JOIN",
        r#"(let* ((m (make-mutex)) (cv (make-condition-variable m))
                  (w (make-thread (lambda ()
                                    (mutex-lock m)
                                    (condition-wait cv)
                                    (mutex-unlock m)
                                    'woke))))
             (make-thread (lambda () 'exit))
             (message "GNU-MARKER-JOIN")
             (princ (format "SPURIOUS-JOIN=%S\n" (thread-join w))))"#,
    );
    assert_gnu_hangs_bounded(
        "gnu-mutex-blocked-worker-exit",
        "GNU-MARKER-MUTEX",
        r#"(let* ((m (make-mutex)) (mw (make-mutex))
                  (cv (make-condition-variable mw))
                  (w (make-thread (lambda ()
                                    (mutex-lock m)
                                    (mutex-lock mw)
                                    (condition-wait cv)
                                    (mutex-unlock mw)
                                    (mutex-unlock m)))))
             (let ((n 0))
               (while (and (< n 1000) (not (eq (thread--blocker w) cv)))
                 (setq n (1+ n))
                 (thread-yield)))
             (make-thread (lambda () 'exit))
             (message "GNU-MARKER-MUTEX")
             (mutex-lock m)
             (princ "SPURIOUS-MUTEX\n"))"#,
    );

    // 2. Neomacs Green binary (`NEOVM_THREADS=green`, bounded process timeout):
    //    signals `all_threads_blocked()` on Main across all 3 cases, keeps
    //    mutex held at saved depth, leaves sibling blocked workers alive and
    //    waiting, and does not leak `closing` (subsequent `make-thread` runs).
    let neo_form = r#"(progn
  (let* ((m (make-mutex)) (cv (make-condition-variable m)))
    (mutex-lock m)
    (make-thread (lambda () 'done))
    (setq r1 (list (condition-case e
                       (progn (condition-wait cv) 'spurious)
                     (error (car (cdr e))))
                   (condition-case nil (progn (mutex-unlock m) 'unlocked)
                     (error 'not-held))
                   (thread-join (make-thread (lambda () 'after-cv))))))
  (let* ((m (make-mutex)) (cv (make-condition-variable m))
         (w (make-thread (lambda ()
                           (mutex-lock m)
                           (condition-wait cv)
                           (mutex-unlock m)
                           'woke))))
    (make-thread (lambda () 'unrelated))
    (setq r2 (list (condition-case e
                       (list 'spurious (thread-join w))
                     (error (car (cdr e))))
                   (thread-live-p w)
                   (eq (thread--blocker w) cv)
                   (progn (mutex-lock m) (condition-notify cv) (mutex-unlock m)
                          (thread-join w)))))
  (let* ((m (make-mutex)) (mw (make-mutex))
         (cv (make-condition-variable mw))
         (w (make-thread (lambda ()
                           (mutex-lock m)
                           (mutex-lock mw)
                           (condition-wait cv)
                           (mutex-unlock mw)
                           (mutex-unlock m)
                           'owner-done))))
    (let ((n 0))
      (while (and (< n 1000) (not (eq (thread--blocker w) cv)))
        (setq n (1+ n))
        (thread-yield)))
    (make-thread (lambda () 'exiting-peer))
    (setq r3 (list (condition-case e (mutex-lock m) (error (car (cdr e))))
                   (thread-live-p w)
                   (eq (thread--blocker w) cv)
                   (progn (mutex-lock mw) (condition-notify cv) (mutex-unlock mw)
                          (thread-join w))
                   (thread-join (make-thread (lambda () 'after-mx))))))
  (princ (format "%S" (list r1 r2 r3))))"#;

    let (_neo_sandbox_dir, mut neo_cmd) =
        canonical_green_oracle_command(common::neomacs_binary_path());
    let mut child = neo_cmd
        .env("NEOVM_THREADS", "green")
        .args(["-Q", "--batch", "--eval", neo_form])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn neomacs binary");
    // Drain stdout/stderr concurrently while polling so >64 KiB pipe output
    // cannot deadlock the child process before exit.
    let mut stdout_pipe = child.stdout.take().expect("piped stdout");
    let mut stderr_pipe = child.stderr.take().expect("piped stderr");
    let stdout_thread = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = std::io::Read::read_to_end(&mut stdout_pipe, &mut buf);
        buf
    });
    let stderr_thread = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = std::io::Read::read_to_end(&mut stderr_pipe, &mut buf);
        buf
    });
    let deadline = Instant::now() + Duration::from_secs(15);
    let status = loop {
        if let Some(status) = child.try_wait().expect("poll neomacs child") {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            let out_bytes = stdout_thread.join().unwrap_or_default();
            let err_bytes = stderr_thread.join().unwrap_or_default();
            panic!(
                "neomacs timed out (15s) on main deadlock divergence form\nstdout={}\nstderr={}",
                String::from_utf8_lossy(&out_bytes),
                String::from_utf8_lossy(&err_bytes),
            );
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let out_bytes = stdout_thread.join().expect("join stdout reader");
    let err_bytes = stderr_thread.join().expect("join stderr reader");
    assert!(
        status.success(),
        "neomacs failed: status={status:?}\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out_bytes),
        String::from_utf8_lossy(&err_bytes)
    );
    let stdout = String::from_utf8_lossy(&out_bytes);
    let all_blocked = "\"All threads are blocked: this one would wait forever (GNU Emacs hangs here; neomacs signals)\"";
    let expected = format!(
        "(({all_blocked} unlocked after-cv) ({all_blocked} t t woke) ({all_blocked} t t owner-done after-mx))"
    );
    assert_eq!(stdout.trim(), expected);
}

/// GNU `Fthread_signal` (`src/thread.c:1002-1021`): a signal aimed at the
/// main thread is queued as a `thread-event`, and the reader dispatches it
/// through `special-event-map`, which `keyboard.c:14581-14585` binds to
/// `thread-handle-event`. The handler runs (witnessed via `:before` advice,
/// LOW 7), prints the error, and `read-event` returns nil at its timeout
/// instead of handing the raw event to Lisp.
#[test]
fn green_thread_signal_to_main_runs_thread_handle_event() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        r##"
(let ((main (current-thread))
      (ran nil))
  (advice-add 'thread-handle-event :before (lambda (&rest _) (setq ran t)))
  (thread-join (make-thread (lambda () (thread-signal main 'error '("poke"))) "te-sender"))
  (list (lookup-key special-event-map [thread-event])
        (read-event nil nil 0.2)
        ran))
"##,
        expect_test::expect![[r#""OK (thread-handle-event nil t)""#]],
    );
}

/// PVM step 5a: a parallel owner reads plain specials between tickets
/// (`parallel_exec::plain_reads`). The creator is chosen with `fboundp`, as
/// in the debug-on-exit rows: GNU has no `neomacs-make-parallel-thread`, and
/// the stimulus and the compared answer are the same in both editors. Every
/// thread function and reader is byte-compiled, so on Neomacs the reads run
/// on the owner's serial VM owner mode (`plain_reads_test` pins the counts).
///
/// GNU contract: a thread does not see its creator's `let` of any variable
/// (`src/thread.c:87-127`: the thread switch runs `specpdl_unrewind`,
/// `src/eval.c:4134`, with `vars_only`, which exchanges `SPECPDL_LET`,
/// `SPECPDL_LET_DEFAULT` and `SPECPDL_LET_LOCAL` entries alike); the global
/// value is shared, so Main's `setq`/`set-default` between two thread runs is
/// what the next thread reads.
const P5A_PRELUDE: &str = r#"
  (require 'bytecomp)
  (setq byte-compile-warnings nil)
  (defvar p5a-g 41)
  (defun p5a-read-g () p5a-g)
  (byte-compile 'p5a-read-g)
  (defun p5a-spawn (fn)
    (funcall (if (fboundp 'neomacs-make-parallel-thread)
                 #'neomacs-make-parallel-thread #'make-thread)
             fn "p5a"))
"#;

#[test]
fn green_p5a_owner_reads_globals_not_its_creators_let() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        &format!(
            r##"
(progn
  {P5A_PRELUDE}
  (let ((reader (byte-compile (lambda () (p5a-read-g)))))
    (list (thread-join (p5a-spawn reader))
          (let ((p5a-g 7))
            (list p5a-g (thread-join (p5a-spawn reader)) p5a-g))
          (progn (setq p5a-g 1) (thread-join (p5a-spawn reader)))
          (progn (set-default 'p5a-g 2) (thread-join (p5a-spawn reader)))
          (progn (setq p5a-g 3)
                 (let ((a (p5a-spawn reader)) (b (p5a-spawn reader)))
                   (list (thread-join a) (thread-join b))))
          p5a-g)))
"##
        ),
        expect_test::expect![[r#""OK (41 (7 41 7) 1 2 (3 3) 3)""#]],
    );
}

/// PVM step 5a refused shapes: a buffer-local variable (read in the buffer
/// the thread was created in), a watched variable and a `defvaralias` read
/// from a thread give GNU's values; on Neomacs each reader runs whole under
/// one ticket per call (its body is refused owner-local admission).
#[test]
fn green_p5a_owner_reads_buffer_local_watched_and_aliased_variables() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        &format!(
            r##"
(progn
  {P5A_PRELUDE}
  (defvar-local p5a-bl 'bl-default)
  (defvar p5a-w 'w-before)
  (defvar p5a-watch-log nil)
  (add-variable-watcher 'p5a-w (lambda (sym new op _where)
                                 (push (list sym new op) p5a-watch-log)))
  (defvar p5a-base 'base-value)
  (defvaralias 'p5a-al 'p5a-base)
  (defun p5a-read-bl () p5a-bl)
  (defun p5a-read-w () p5a-w)
  (defun p5a-read-al () p5a-al)
  (byte-compile 'p5a-read-bl) (byte-compile 'p5a-read-w) (byte-compile 'p5a-read-al)
  (list (thread-join (p5a-spawn (byte-compile (lambda () (p5a-read-bl)))))
        (with-temp-buffer
          (setq p5a-bl 'bl-local)
          (thread-join (p5a-spawn (byte-compile (lambda () (p5a-read-bl))))))
        (thread-join (p5a-spawn (byte-compile (lambda () (p5a-read-w)))))
        (progn (setq p5a-w 'w-after)
               (thread-join (p5a-spawn (byte-compile (lambda () (p5a-read-w))))))
        (reverse p5a-watch-log)
        (thread-join (p5a-spawn (byte-compile (lambda () (p5a-read-al)))))
        (progn (setq p5a-al 'via-alias)
               (thread-join (p5a-spawn (byte-compile (lambda () (list (p5a-read-al) p5a-base))))))))
"##
        ),
        expect_test::expect![[
            r#""OK (bl-default bl-local w-before w-after ((p5a-w w-after set)) base-value (via-alias via-alias))""#
        ]],
    );
}

/// PVM step 5a r2 LOW-1 control: a thread calls a reader of `p5a-r1`,
/// waits, then calls it again and a reader of `p5a-r2`. While it waits, Main
/// makes `p5a-r2` buffer-local in the buffer the thread was created in and
/// sets the local. The thread then reads the local value; the default is
/// unchanged. On Neomacs the second reader's admission memo must not be
/// renewed at the new shape clock (`plain_reads_test`'s
/// `p5a_a_reader_whose_own_variable_became_buffer_local_is_not_renewed`).
#[test]
fn green_p5a_reader_of_a_variable_made_buffer_local_mid_thread_reads_the_local() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        &format!(
            r##"
(progn
  {P5A_PRELUDE}
  (defvar p5a-stage nil)
  (defvar p5a-r1 'one)
  (defvar p5a-r2 'two)
  (defun p5a-read-r1 () p5a-r1)
  (defun p5a-read-r2 () p5a-r2)
  (byte-compile 'p5a-read-r1) (byte-compile 'p5a-read-r2)
  (defun p5a-wait ()
    (setq p5a-stage 'waiting)
    (while (not (eq p5a-stage 'go)) (thread-yield))
    'waited)
  (let ((th (p5a-spawn (byte-compile
                        (lambda ()
                          (list (p5a-read-r1) (p5a-wait) (p5a-read-r1) (p5a-read-r2)))))))
    (while (not (eq p5a-stage 'waiting)) (thread-yield))
    (make-local-variable 'p5a-r2)
    (setq p5a-r2 'local)
    (setq p5a-stage 'go)
    (list (thread-join th) (default-value 'p5a-r2))))
"##
        ),
        expect_test::expect![[r#""OK ((one waited one local) two)""#]],
    );
}

/// PVM step 5a K2: a void variable read on a thread signals `void-variable`
/// in that thread. A `condition-case` in the thread catches it; uncaught, it
/// is the thread's last error (`record_thread_error`,
/// `src/thread.c:754-758`) and `thread-join` returns nil, since only
/// `thread-signal` sets the error a join re-signals (`src/thread.c:989`,
/// `:1134-1143`).
#[test]
fn green_p5a_void_variable_read_on_a_thread() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        &format!(
            r##"
(progn
  {P5A_PRELUDE}
  (defvar p5a-void)
  (makunbound 'p5a-void)
  (defun p5a-read-void () p5a-void)
  (byte-compile 'p5a-read-void)
  (thread-last-error t)
  (let ((caught (p5a-spawn (byte-compile
                            (lambda ()
                              (condition-case e (p5a-read-void)
                                (void-variable (list 'caught e)))))))
        (uncaught (p5a-spawn (byte-compile (lambda () (p5a-read-void))))))
    (list (thread-join caught)
          (condition-case e (thread-join uncaught) (error (list 'join-error e)))
          (thread-last-error t)
          (thread-live-p uncaught))))
"##
        ),
        expect_test::expect![[
            r#""OK ((caught (void-variable p5a-void)) nil (void-variable p5a-void) nil)""#
        ]],
    );
}

/// PVM step 5b: a parallel owner `let`-binds and unbinds plain specials
/// between tickets (`parallel_exec::plain_reads`,
/// `owner_bindings::DetachedOwnerBindings`). The creator is chosen with
/// `fboundp` as in the step 5a rows; every thread function and callee is
/// byte-compiled, so on Neomacs the `let`s are `varbind`/`unbind` opcodes
/// on the owner's serial VM owner mode (`plain_binds_test` pins the counts).
///
/// GNU contract: `specbind` of a `SYMBOL_PLAINVAL` variable records a
/// `SPECPDL_LET` and stores the value (`src/eval.c:3664-3671`,
/// `do_specbind` `:3618-3620`); `unbind_to` pops the entries in reverse
/// order (`:3940-3962`), `do_one_unbind` restoring the saved value
/// (`:3849-3858`), or through `set_default_internal` once the variable is no
/// longer `SYMBOL_PLAINVAL` (`:3859-3865`), or through `set_internal`, which
/// notifies `unlet` watchers, when it is trapped (`:3855`). A thread's `let`
/// is its own: the thread switch swaps it out and back
/// (`src/thread.c:87-127`, `specpdl_unrewind` `src/eval.c:4134`). Catch tags
/// and handlers are per thread, so a `throw` with no `catch` in the thread
/// signals `no-catch` there.
const P5B_PRELUDE: &str = r#"
  (require 'bytecomp)
  (setq byte-compile-warnings nil)
  (defvar p5b-x 'global)
  (defvar p5b-y 'gy)
  (defun p5b-read-x () p5b-x)
  (byte-compile 'p5b-read-x)
  (defun p5b-spawn (fn)
    (funcall (if (fboundp 'neomacs-make-parallel-thread)
                 #'neomacs-make-parallel-thread #'make-thread)
             fn "p5b"))
"#;

#[test]
fn green_p5b_owner_let_is_invisible_to_main_and_to_other_threads() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        &format!(
            r##"
(progn
  {P5B_PRELUDE}
  (let* ((binder (byte-compile (lambda ()
                                 (let ((p5b-x 'mine)) (list p5b-x (p5b-read-x))))))
         (reader (byte-compile (lambda () (p5b-read-x))))
         (a (p5b-spawn binder))
         (b (p5b-spawn reader)))
    (list (thread-join a) (thread-join b) p5b-x
          (let ((p5b-x 'main-let))
            (list (thread-join (p5b-spawn binder))
                  (thread-join (p5b-spawn reader))
                  p5b-x))
          (progn (set-default 'p5b-x 'd1)
                 (list (thread-join (p5b-spawn binder))
                       (thread-join (p5b-spawn reader))))
          p5b-x)))
"##
        ),
        expect_test::expect![[
            r#""OK ((mine mine) global global ((mine mine) global main-let) ((mine mine) d1) d1)""#
        ]],
    );
}

#[test]
fn green_p5b_nested_lets_unwind_in_order_on_a_thread() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        &format!(
            r##"
(progn
  {P5B_PRELUDE}
  (let ((th (p5b-spawn
             (byte-compile
              (lambda ()
                (let ((log nil))
                  (let ((p5b-x 1))
                    (push (p5b-read-x) log)
                    (let ((p5b-x 2) (p5b-y 'y2))
                      (push (list (p5b-read-x) p5b-y) log)
                      (let ((p5b-x 3))
                        (push (p5b-read-x) log)))
                    (push (list (p5b-read-x) p5b-y) log))
                  (push (list (p5b-read-x) p5b-y) log)
                  (nreverse log)))))))
    (list (thread-join th) p5b-x p5b-y)))
"##
        ),
        expect_test::expect![[r#""OK ((1 (2 y2) 3 (1 gy) (global gy)) global gy)""#]],
    );
}

#[test]
fn green_p5b_condition_case_on_a_thread_unwinds_the_bindings_it_catches() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        &format!(
            r##"
(progn
  {P5B_PRELUDE}
  (defun p5b-signal-under-let ()
    (let ((p5b-x 'inner)) (error "boom %S" (p5b-read-x))))
  (byte-compile 'p5b-signal-under-let)
  (let ((th (p5b-spawn
             (byte-compile
              (lambda ()
                (let ((p5b-x 'outer))
                  (list (condition-case e (p5b-signal-under-let)
                          (error (list 'caught (cadr e) (p5b-read-x))))
                        (p5b-read-x))))))))
    (list (thread-join th) p5b-x)))
"##
        ),
        expect_test::expect![[r#""OK (((caught \"boom inner\" outer) outer) global)""#]],
    );
}

#[test]
fn green_p5b_an_error_or_throw_escaping_a_thread_with_bindings() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        &format!(
            r##"
(progn
  {P5B_PRELUDE}
  (thread-last-error t)
  (list
   (let ((th (p5b-spawn
              (byte-compile
               (lambda ()
                 (let ((p5b-x 'a))
                   (let ((p5b-x 'b)) (error "escape %S" (p5b-read-x)))))))))
     (list (condition-case e (thread-join th) (error (list 'join-error e)))
           (thread-last-error t) p5b-x (thread-live-p th)))
   (catch 'p5b-tag
     (let ((th (p5b-spawn
                (byte-compile
                 (lambda ()
                   (let ((p5b-x 'thrown)) (throw 'p5b-tag (p5b-read-x))))))))
       (list (thread-join th) (thread-last-error t) p5b-x)))))
"##
        ),
        expect_test::expect![[
            r#""OK ((nil (error \"escape b\") global nil) (nil (no-catch p5b-tag thrown) global))""#
        ]],
    );
}

#[test]
fn green_p5b_make_local_variable_and_a_watcher_during_a_thread_let() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        &format!(
            r##"
(progn
  {P5B_PRELUDE}
  (defvar p5b-m 'global)
  (defvar p5b-buf (get-buffer-create " p5b-buf"))
  (defvar p5b-v 'global)
  (defvar p5b-v-log nil)
  (defun p5b-mlv ()
    (with-current-buffer p5b-buf (make-local-variable 'p5b-m) (setq p5b-m 'local)))
  (defun p5b-watch ()
    (add-variable-watcher 'p5b-v (lambda (s n op _w) (push (list s n op) p5b-v-log))))
  (list
   (thread-join (p5b-spawn (byte-compile
                            (lambda () (list (let ((p5b-m 'tlet)) (p5b-mlv) p5b-m) p5b-m)))))
   (default-value 'p5b-m)
   (buffer-local-value 'p5b-m p5b-buf)
   (thread-join (p5b-spawn (byte-compile
                            (lambda () (list (let ((p5b-v 'tlet)) (p5b-watch) p5b-v) p5b-v)))))
   p5b-v
   (reverse p5b-v-log)))
"##
        ),
        expect_test::expect![[
            r#""OK ((tlet global) global local (tlet global) global ((p5b-v global unlet)))""#
        ]],
    );
}

/// The bound variable's shape changes as the last call of a thread's `let`
/// body, with no read of it between the change and the unbind (5b review
/// MEDIUM-1): the unbind restores the default of a variable made
/// buffer-local meanwhile, and a watcher added meanwhile sees the `unlet`.
#[test]
fn green_p5b_a_shape_change_right_before_the_unbind_with_no_read_between() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_green_oracle(
        &format!(
            r##"
(progn
  {P5B_PRELUDE}
  (defvar p5b-n 'global)
  (defvar p5b-nbuf (get-buffer-create " p5b-nbuf"))
  (defvar p5b-w 'global)
  (defvar p5b-w-log nil)
  (defun p5b-mlv-n ()
    (with-current-buffer p5b-nbuf (make-local-variable 'p5b-n) (setq p5b-n 'local)))
  (defun p5b-watch-w ()
    (add-variable-watcher 'p5b-w (lambda (s n op _w) (push (list s n op) p5b-w-log))))
  (list
   (thread-join (p5b-spawn (byte-compile (lambda () (let ((p5b-n 'tlet)) (p5b-mlv-n)) p5b-n))))
   (default-value 'p5b-n)
   (buffer-local-value 'p5b-n p5b-nbuf)
   (thread-join (p5b-spawn (byte-compile (lambda () (let ((p5b-w 'tlet)) (p5b-watch-w)) p5b-w))))
   p5b-w
   (reverse p5b-w-log)))
"##
        ),
        expect_test::expect![[
            r#""OK (global global local global global ((p5b-w global unlet)))""#
        ]],
    );
}
