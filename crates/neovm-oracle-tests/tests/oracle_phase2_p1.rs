//! Attested GNU Emacs 31.1 (`a360712c9d272d950d8d8255ef74570f7e90b7d9`) oracle
//! parity rows for Phase 2 P1 (`PARALLEL-IN-HOSTED-r6.md` §5 P1):
//! - Row 1: `(display-images-p)` (`lisp/frame.el:2761`, GNU `:2745`) and
//!   `(display-graphic-p)` on Main and off-Main worker.
//! - Row 3(c): mutex-synchronized counter == 200000 across 2 worker threads.
//! - Row 3(d): dynamic binding, buffer, `kill-buffer`, and `defconst` across
//!   thread yield/join; `thread-signal` to Main enqueuing `THREAD_EVENT`
//!   (`src/thread.c:1010-1021`, `src/keyboard.c:7269`); uncaught thread error
//!   with `thread-join` returning `nil` and `(thread-last-error t)` returning
//!   the error then clearing it (`src/thread.c:754-758, 818, 1118-1143`).
//!
//! Run against attested GNU Emacs 31.1 with:
//! `NEOVM_ORACLE_MODE=verify NEOVM_FORCE_ORACLE_PATH=<prefix>/bin/emacs \
//!   cargo nextest run -p neovm-oracle-tests --test oracle -E 'test(oracle_phase2_p1)'`

use crate::common;
use common::return_if_neovm_enable_oracle_proptest_not_set;

const PARALLEL_HOSTED_ENVS: &[&[(&str, &str)]] = &[
    &[("NEOVM_THREADS", "green")],
    &[("NEOVM_THREADS", "green"), ("NEOVM_PARALLEL_HOSTED", "1")],
];

fn assert_p1_oracle(form: &str, expected: expect_test::Expect) {
    common::assert_oracle_parity_under_envs_expect(form, PARALLEL_HOSTED_ENVS, expected);
}

#[test]
fn p1_display_images_p_and_display_graphic_p_parity() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_p1_oracle(
        r##"
(list (display-images-p)
      (display-graphic-p)
      (thread-join
       (make-thread
        (lambda ()
          (list (display-images-p) (display-graphic-p))))))
"##,
        expect_test::expect![[r#""OK (nil nil (nil nil))""#]],
    );
}

#[test]
fn p1_mutex_synchronized_counter_200000_parity() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_p1_oracle(
        r##"
(progn
  (setq p1-ora-m (make-mutex "p1-ctr")
        p1-ora-ctr 0)
  (let* ((worker
          (byte-compile
           (lambda ()
             (let ((i 0))
               (while (< i 100000)
                 (mutex-lock p1-ora-m)
                 (setq p1-ora-ctr (1+ p1-ora-ctr))
                 (mutex-unlock p1-ora-m)
                 (setq i (1+ i)))))))
         (t1 (make-thread worker "p1-c1"))
         (t2 (make-thread worker "p1-c2")))
    (thread-join t1)
    (thread-join t2)
    p1-ora-ctr))
"##,
        expect_test::expect![[r#""OK 200000""#]],
    );
}

#[test]
fn p1_dynamic_buffer_kill_buffer_defconst_parity() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_p1_oracle(
        r##"
(progn
  (defvar p1-ora-dyn 'outer)
  (let* ((buf (get-buffer-create " *p1-ora-buf*"))
         (th (make-thread
              (lambda ()
                (let ((p1-ora-dyn 'inner))
                  (save-current-buffer
                    (set-buffer buf)
                    (insert "a")
                    (thread-yield)
                    (insert "b")
                    (defconst p1-ora-const 'cval)
                    (let ((txt (buffer-string)))
                      (kill-buffer buf)
                      (list p1-ora-dyn txt (buffer-live-p buf) p1-ora-const))))))))
    (list (thread-join th) p1-ora-dyn p1-ora-const (buffer-live-p buf))))
"##,
        expect_test::expect![[r#""OK ((inner \"ab\" nil cval) outer cval nil)""#]],
    );
}

#[test]
fn p1_uncaught_thread_error_and_thread_join_parity() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_p1_oracle(
        r##"
(progn
  (thread-last-error t)
  (let* ((th (make-thread (lambda () (signal 'error '("p1-boom")))))
         (joined (thread-join th))
         (last-err (thread-last-error t))
         (after-clear (thread-last-error t)))
    (list joined last-err after-clear)))
"##,
        expect_test::expect![[r#""OK (nil (error \"p1-boom\") nil)""#]],
    );
}

#[test]
fn p1_thread_signal_to_main_enqueues_thread_event_parity() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    assert_p1_oracle(
        r##"
(let ((special-event-map (make-sparse-keymap)))
  (setq p1-ora-main (current-thread))
  (let* ((th (make-thread
              (lambda ()
                (thread-signal p1-ora-main 'error '("from-worker-to-main")))))
         (_ (thread-join th))
         (ev (read-event nil nil 0.05)))
    (list (car ev) (eq (nth 1 ev) th) (nth 2 ev) (nth 3 ev))))
"##,
        expect_test::expect![[r#""OK (thread-event t error (\"from-worker-to-main\"))""#]],
    );
}
