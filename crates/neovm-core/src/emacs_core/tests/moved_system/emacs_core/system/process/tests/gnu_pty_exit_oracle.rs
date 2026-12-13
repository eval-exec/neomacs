#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]

//! GNU process.c:7896-7911 drains output before updating status at :7914-7915
//! and invoking the sentinel at :7937. Refresh expectations only from GNU.

const PTY_EXIT_FORM: &str = r#"(let ((payloads '("process-output\n" "café世界\n")) results)
  (while payloads
    (let* ((payload (car payloads))
           (buffer (get-buffer-create " *pty-eof-oracle*"))
           (process (make-process
                      :name "pty-eof-oracle"
                      :buffer buffer
                      :connection-type 'pty
                      :coding 'utf-8-unix
                      :command (list "/bin/sh" "-c" "printf '%s' \"$1\""
                                     "pty-eof-oracle" payload)))
           (attempts 0)
           complete)
      (unwind-protect
          (progn
            (set-process-query-on-exit-flag process nil)
            ;; A single accept-process-output can return before child exit.
            ;; Wait for the default sentinel itself, so the fixture has one
            ;; outcome regardless of child scheduling. The bound only guards
            ;; broken implementations; it does not synchronize child exit.
            (while (and (null complete) (< attempts 100))
              (accept-process-output process 0.1)
              (setq attempts (1+ attempts))
              (setq complete (null (memq process (process-list)))))
            (if (null complete) (error "PTY exit sentinel was not delivered"))
            (setq results (cons (list (process-status process)
                        (save-current-buffer
                          (set-buffer buffer)
                          (buffer-string)))
                  results)))
        (if (memq process (process-list)) (delete-process process))
        (kill-buffer buffer)))
    (setq payloads (cdr payloads)))
  (nreverse results))"#;

#[test]
fn accept_process_output_pty_immediate_exit_matches_gnu_oracle() {
    let test_spawn = crate::test_utils::CanonicalTestSpawn::new(
        "accept_process_output_pty_immediate_exit_matches_gnu_oracle",
    );
    assert_exit_oracle(
        &test_spawn,
        PTY_EXIT_FORM,
        "gnu_pty_exit.expected",
        include_str!("gnu_pty_exit.expected"),
    );
}

const PIPE_EXIT_FORM: &str = r#"(let ((shapes '((t utf-8-dos) (t utf-8-unix) (nil utf-8-dos) (t utf-8-dos filter))) results)
  (while shapes
    (let* ((shape (car shapes))
           (buffer (get-buffer-create " *pipe-exit-oracle*"))
           (unibyte (car shape))
           (coding (car (cdr shape)))
           (filtered (car (cdr (cdr shape))))
           (seen "")
           snapshot
           process)
      (unwind-protect
          (progn
            (save-current-buffer (set-buffer buffer) (set-buffer-multibyte (null unibyte)))
            (setq process (make-process :name "pipe-exit-oracle" :buffer buffer
              :connection-type 'pipe :coding coding
              :command '("/bin/sh" "-c" "printf 'caf\\303\\251\\r\\n'")
              :filter (if filtered (lambda (_p s) (setq seen (concat seen s))) #'internal-default-process-filter)
              :sentinel (lambda (p message)
                (setq snapshot (list (process-status p) message
                  (if (memq p (process-list)) t nil)
                  (append (if filtered seen (save-current-buffer (set-buffer buffer) (buffer-string))) nil))))))
            (set-process-query-on-exit-flag process nil)
            (let ((attempts 0))
              (while (and (null snapshot) (< attempts 100))
                (accept-process-output process 0.1)
                (setq attempts (1+ attempts))))
            (if (null snapshot) (error "Pipe sentinel did not run"))
            (setq results (cons snapshot results)))
        (if (and process (memq process (process-list))) (delete-process process))
        (kill-buffer buffer)))
    (setq shapes (cdr shapes)))
  (nreverse results))"#;

#[test]
fn accept_process_output_pipe_immediate_exit_matches_gnu_oracle() {
    let test_spawn = crate::test_utils::CanonicalTestSpawn::new(
        "accept_process_output_pipe_immediate_exit_matches_gnu_oracle",
    );
    assert_exit_oracle(
        &test_spawn,
        PIPE_EXIT_FORM,
        "gnu_pipe_exit.expected",
        include_str!("gnu_pipe_exit.expected"),
    );
}

/// Install the same one-shot callback in both runtimes. These rows exercise
/// the wait loop's timer ordering with a synthetic timer, not timer.el.
fn with_fixture_timer_handler(form: &str) -> String {
    format!(
        r#"(let ((saved-timer-handler (symbol-function 'timer-event-handler)))
  (unwind-protect
      (progn
        (fset 'timer-event-handler
              (lambda (timer)
                (setq timer-list (delq timer timer-list))
                (apply (aref timer 5) (aref timer 6))))
        {form})
    (if saved-timer-handler
        (fset 'timer-event-handler saved-timer-handler)
      (fmakunbound 'timer-event-handler))))"#
    )
}

fn exited_target_sibling_form(marker1: &str, marker2: &str, marker3: &str) -> String {
    let form = format!(
        r#"(let ((m1 {marker1:?})
      (m2 {marker2:?})
      (m3 {marker3:?})
      (sib-seen "")
      (out-seen "")
      (sib2-seen "")
      (events nil)
      (saved-timer-list timer-list)
      sib closed sib2 child case1 case2)
  (unwind-protect
      (progn
        (if (file-exists-p m1) (delete-file-internal m1))
        (if (file-exists-p m2) (delete-file-internal m2))
        (if (file-exists-p m3) (delete-file-internal m3))
        ;; Case 1 (guard row): waiting on a deleted/closed process returns nil
        ;; at the first non-running `wait_proc' break and must not drain a
        ;; ready sibling pipe.
        (setq sib (make-process
                   :name "sibling-pipe"
                   :buffer nil
                   :noquery t
                   :connection-type 'pipe
                   :command (list "/bin/sh" "-c" "printf err; : > \"$1\"; read _line" "s" m1)
                   :filter (lambda (_p s) (setq sib-seen (concat sib-seen s)))))
        (setq closed (make-pipe-process :name "closed-target" :buffer nil :noquery t))
        (delete-process closed)
        (let ((deadline (+ (float-time) 5.0)))
          (while (and (< (float-time) deadline) (null (file-exists-p m1)))))
        (let ((ret (accept-process-output closed 0.05))
              (before sib-seen)
              (attempts 0))
          (while (and (string-equal sib-seen "") (< attempts 50))
            (accept-process-output sib 0.05 nil t)
            (setq attempts (1+ attempts)))
          (setq case1 (list ret (process-status closed) before sib-seen)))

        ;; Case 2 (RED before fix): an exited child whose status has not yet
        ;; been observed enters `wait_reading_process_output'. Under GNU
        ;; `src/process.c:5487-5506, :5561-5601', a ripe timer fires first,
        ;; then only `child' is drained and the wait breaks immediately without
        ;; polling unrelated `sib2' or re-entering `timer_check' for a timer
        ;; armed inside `child''s filter (which instead fires on the next call).
        ;; GNU's zero-time select (process.c:5524-5556) sees `sib2'
        ;; readable on both calls, so it skips status notification and
        ;; `child' can remain in the process list. The loop-top timer check
        ;; on the second call still fires the filter's timer before the break.
        (setq sib2 (make-process
                    :name "unrelated-sibling"
                    :buffer nil
                    :noquery t
                    :connection-type 'pipe
                    :command (list "/bin/sh" "-c" "printf sib; : > \"$1\"; read _line" "s" m2)
                    :filter (lambda (_p s) (setq sib2-seen (concat sib2-seen s)))))
        (setq child (make-process
                     :name "exiting-child"
                     :buffer nil
                     :noquery t
                     :connection-type 'pipe
                     :sentinel nil
                     :filter (lambda (_p s)
                               (setq out-seen (concat out-seen s))
                               (setq events (cons (list 'filter s) events))
                               (setq timer-list
                                     (cons (vector nil 0 0 0 nil
                                                   (lambda () (setq events (cons 'filter-timer events)))
                                                   nil nil 0 nil)
                                           timer-list)))
                     :command (list "/bin/sh" "-c"
                                    "printf out; : > \"$1\"; exit 7"
                                    "c" m3)))
        ;; Deterministic settle: wait until both children wrote their output
        ;; markers and `child' has actually exited (reaped => nil in GNU's
        ;; SIGCHLD handler, or zombie "Z" before reaping).
        (let ((deadline (+ (float-time) 5.0)) settled)
          (while (and (null (setq settled
                                 (and (file-exists-p m2)
                                      (file-exists-p m3)
                                      (member (cdr (assq 'state (process-attributes (process-id child))))
                                              '(nil "Z")))))
                      (< (float-time) deadline)))
          (if (null settled) (error "Children did not settle before the wait")))
        (setq timer-list
              (cons (vector nil 0 0 0 nil
                            (lambda () (setq events (cons 'pre-timer events)))
                            nil nil 0 nil)
                    timer-list))
        (let* ((r1 (accept-process-output child))
               (s1 sib2-seen)
               (ev1 (nreverse (copy-sequence events)))
               (r2 (accept-process-output child))
               (s2 sib2-seen)
               (ev2 (nreverse (copy-sequence events)))
               (attempts 0))
          (while (and (string-equal sib2-seen "") (< attempts 50))
            (accept-process-output sib2 0.05 nil t)
            (setq attempts (1+ attempts)))
          (setq case2 (list r1 r2 (process-status child) (process-exit-status child)
                            out-seen s1 s2 sib2-seen ev1 ev2)))
        (list case1 case2))
    (setq timer-list saved-timer-list)
    (if (and sib (memq sib (process-list))) (delete-process sib))
    (if (and closed (memq closed (process-list))) (delete-process closed))
    (if (and child (memq child (process-list))) (delete-process child))
    (if (and sib2 (memq sib2 (process-list))) (delete-process sib2))
    (if (file-exists-p m1) (delete-file-internal m1))
    (if (file-exists-p m2) (delete-file-internal m2))
    (if (file-exists-p m3) (delete-file-internal m3))))"#
    );
    with_fixture_timer_handler(&form)
}

#[test]
fn accept_process_output_exited_target_does_not_drain_sibling_pipe_matches_gnu_oracle() {
    let test_spawn = crate::test_utils::CanonicalTestSpawn::new(
        "accept_process_output_exited_target_does_not_drain_sibling_pipe_matches_gnu_oracle",
    );
    let markers = neomacs_test_env::TestScratchDir::new("exited-target-oracle")
        .expect("create marker scratch directory");
    let form = exited_target_sibling_form(
        markers.join("m1").to_str().expect("UTF-8 marker1 path"),
        markers.join("m2").to_str().expect("UTF-8 marker2 path"),
        markers.join("m3").to_str().expect("UTF-8 marker3 path"),
    );
    assert_exit_oracle(
        &test_spawn,
        &form,
        "gnu_exited_target_sibling.expected",
        include_str!("gnu_exited_target_sibling.expected"),
    );
}

fn minimum_pass_timer_order_form(marker: &str) -> String {
    let form = format!(
        r#"(let ((marker {marker:?})
      (shapes '(delete-in-filter exit-in-filter))
      (saved-timer-list timer-list)
      results)
  (while shapes
    (let ((delete-in-filter (eq (car shapes) 'delete-in-filter))
          (events nil)
          child)
      (unwind-protect
          (progn
            (setq child
                  (make-process
                   :name "minimum-pass-child"
                   :buffer nil
                   :noquery t
                   :connection-type 'pipe
                   :command (list "/bin/sh" "-c"
                                  "printf first; : > \"$1\"; read _line; exit 7"
                                  "c" marker)
                   :sentinel (if delete-in-filter nil
                               (lambda (_p _status)
                                 (setq events (cons 'sentinel events))))
                   :filter
                   (lambda (p chunk)
                     (setq events (cons (list 'filter chunk) events))
                     (setq timer-list
                           (cons (vector nil 0 0 0 nil
                                         (lambda () (setq events (cons 'timer events)))
                                         nil nil 0 nil)
                                 timer-list))
                     (if delete-in-filter
                         (delete-process p)
                       (process-send-string p "go\n")
                       (let ((pid (process-id p)) (deadline (+ (float-time) 5.0)) settled)
                         (while (and (null (setq settled
                                                (member (cdr (assq 'state (process-attributes pid)))
                                                        '(nil "Z"))))
                                     (< (float-time) deadline)))
                         (if (null settled) (error "Child did not exit inside the filter")))))))
            (let ((deadline (+ (float-time) 5.0)))
              (while (and (null (file-exists-p marker)) (< (float-time) deadline)))
              (if (null (file-exists-p marker)) (error "Child did not announce its output")))
            ;; The child was live when the first read began. GNU enters MINIMUM
            ;; after that read (process.c:6016-6024), then runs the ripe timer
            ;; before status notification or the non-running target break.
            (let* ((first (accept-process-output child))
                   (during (reverse events))
                   (second (accept-process-output child))
                   (after (reverse events)))
              (setq results (cons (list first during second after) results))))
        (setq timer-list saved-timer-list)
        (if (and child (memq child (process-list))) (delete-process child))
        (if (file-exists-p marker) (delete-file-internal marker))))
    (setq shapes (cdr shapes)))
  (nreverse results))"#
    );
    with_fixture_timer_handler(&form)
}

#[test]
fn accept_process_output_minimum_pass_timer_order_matches_gnu_oracle() {
    let test_spawn = crate::test_utils::CanonicalTestSpawn::new(
        "accept_process_output_minimum_pass_timer_order_matches_gnu_oracle",
    );
    let markers = neomacs_test_env::TestScratchDir::new("minimum-pass-timer-oracle")
        .expect("create marker scratch directory");
    let marker = markers.join("ready");
    let form = minimum_pass_timer_order_form(marker.to_str().expect("UTF-8 marker path"));
    assert_exit_oracle(
        &test_spawn,
        &form,
        "gnu_minimum_pass_timer_order.expected",
        include_str!("gnu_minimum_pass_timer_order.expected"),
    );
}

fn assert_exit_oracle(
    test_spawn: &crate::test_utils::CanonicalTestSpawn,
    form: &str,
    fixture_name: &str,
    compiled_expectation: &str,
) {
    crate::test_utils::init_test_tracing();
    // Campaign runs wrap nextest itself in sandbox-run.sh and unset this
    // variable inside it; a standalone refresh can supply the wrapper here.
    // `gnu_probe_command` applies the canonical environment on every path.
    let mut command = test_spawn.gnu_probe_command();
    let gnu_form = format!(
        r#"(progn
          (unless (string= emacs-version "31.1")
            (error "process exit oracle requires GNU Emacs 31.1, got %s" emacs-version))
          (let ((print-escape-newlines t)) (prin1 {form}))
          (terpri))"#
    );
    let output = command
        .args(["-Q", "--batch", "--eval", &gnu_form])
        .output()
        .expect("run the explicitly configured GNU Emacs oracle in its sandbox");
    assert!(
        output.status.success(),
        "GNU process exit oracle failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let actual_gnu = String::from_utf8(output.stdout.clone()).expect("GNU oracle UTF-8 stdout");
    let expected = if std::env::var("UPDATE_EXPECT").as_deref() == Ok("1") {
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src/emacs_core/tests/moved_system/emacs_core/system/process/tests")
            .join(fixture_name);
        // Expectations come exclusively from GNU, including in refresh mode.
        std::fs::write(&fixture, &output.stdout).expect("refresh fixture exclusively from GNU");
        std::fs::read_to_string(fixture).expect("read freshly written GNU fixture")
    } else {
        compiled_expectation.to_owned()
    };
    assert!(
        !expected.trim().is_empty(),
        "refresh the blank process exit fixture from GNU Emacs 31.1 with UPDATE_EXPECT=1"
    );
    assert_eq!(
        actual_gnu.trim_end(),
        expected.trim_end(),
        "GNU oracle fixture"
    );

    let mut eval = crate::emacs_core::eval_hook_installers::new_context();
    let actual_neovm = eval
        .eval_str(form)
        .expect("read immediate-exit process output through accept-process-output");
    let mut options = neovm_eval::emacs_core::print::PrintOptions::default();
    options.print_escape_newlines = true;
    assert_eq!(
        neovm_eval::emacs_core::print::print_value_with_options(&actual_neovm, options),
        expected.trim_end(),
        "Neo process wait must match GNU"
    );
}
