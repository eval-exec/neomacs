//! Process / subprocess divergence probes (calibration).
//!
//! Probes call-process (output capture, exit codes), shell-command-to-string,
//! make-process + accept-process-output, process-status/live-p/buffer/name/
//! mark, and process-list. Deterministic via simple echo/printf/true/false
//! subprocesses (both engines run them under --batch).

use crate::common::assert_oracle_parity;
use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

#[test]
fn div_proc_call_process_output() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let expect = expect_test::expect![[r#""OK \"hello\\n\"""#]];
    crate::common::assert_oracle_parity_expect(
        r##"
(with-temp-buffer
  (call-process "echo" nil t nil "hello")
  (buffer-string))
"##,
        expect,
    );
}

#[test]
fn div_proc_call_process_output_signals_one_buffer_change() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let expect = expect_test::expect![[r#""OK (0 \"abc\" ((:before 1 1) (:after 1 4 0)))""#]];
    crate::common::assert_oracle_parity_expect(
        r##"
(with-temp-buffer
  (let ((events nil))
    (setq before-change-functions
          (list (lambda (beg end)
                  (push (list :before beg end) events))))
    (setq after-change-functions
          (list (lambda (beg end old-len)
                  (push (list :after beg end old-len) events))))
    (let ((status (call-process "printf" nil t nil "abc")))
      (list status (buffer-string) (nreverse events)))))
"##,
        expect,
    );
}

#[test]
fn div_proc_call_process_printf() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let expect = expect_test::expect![[r#""ERR (wrong-type-argument stringp 42)""#]];
    crate::common::assert_oracle_parity_expect(
        r##"
(with-temp-buffer
  (call-process "printf" nil t nil "%s-%d" "abc" 42)
  (buffer-string))
"##,
        expect,
    );
}

#[test]
fn div_proc_call_process_exit_codes() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let expect = expect_test::expect![[r#""OK (0 1 7)""#]];
    crate::common::assert_oracle_parity_expect(
        r##"
(list (call-process "true")
      (call-process "false")
      (call-process "sh" nil nil nil "-c" "exit 7"))
"##,
        expect,
    );
}

#[test]
fn div_proc_shell_command_to_string() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let expect = expect_test::expect![[r#""OK (\"hi\\n\" \"world\")""#]];
    crate::common::assert_oracle_parity_expect(
        r##"
(list (shell-command-to-string "echo hi")
      (shell-command-to-string "printf %s world"))
"##,
        expect,
    );
}

#[test]
fn div_proc_make_process_accept_output() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let expect =
        expect_test::expect![[r#""OK \"output-line\\n\\nProcess neo-test finished\\n\"""#]];
    crate::common::assert_oracle_parity_expect(
        r##"
(with-temp-buffer
  (let ((p (make-process :name "neo-test" :buffer (current-buffer)
                         :command (list "echo" "output-line"))))
    (set-process-query-on-exit-flag p nil)
    (neovm--oracle-settle-process p)
    (buffer-string)))
"##,
        expect,
    );
}

#[test]
fn div_proc_process_predicates_and_status() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let expect = expect_test::expect![[r#""OK (t \"neo-stat\" (exit signal) nil)""#]];
    crate::common::assert_oracle_parity_expect(
        r##"
(let ((p (make-process :name "neo-stat" :command '("true"))))
  (neovm--oracle-settle-process p 600)
  (list (processp p)
        (process-name p)
        (memq (process-status p) '(run exit signal))
        (process-live-p p)))
"##,
        expect,
    );
}

#[test]
fn div_proc_process_buffer_and_mark() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let expect = expect_test::expect![[r#""OK (t t \" *temp*\")""#]];
    crate::common::assert_oracle_parity_expect(
        r##"
(with-temp-buffer
  (let ((p (make-process :name "neo-buf" :buffer (current-buffer) :command '("true"))))
    (neovm--oracle-settle-process p 600)
    (list (eq (process-buffer p) (current-buffer))
          (markerp (process-mark p))
          (buffer-name (process-buffer p)))))
"##,
        expect,
    );
}

#[test]
fn div_proc_process_command() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let expect = expect_test::expect![[r#""OK (\"echo\" \"a\" \"b\")""#]];
    crate::common::assert_oracle_parity_expect(
        r##"
(let ((p (make-process :name "neo-cmd" :command '("echo" "a" "b"))))
  (accept-process-output p 2)
  (process-command p))
"##,
        expect,
    );
}

#[test]
fn div_proc_process_list_membership() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let expect = expect_test::expect![[r#""OK t""#]];
    crate::common::assert_oracle_parity_expect(
        r##"
(let* ((p (make-process :name "neo-list" :command '("true")))
       (listed (memq p (process-list))))
  (accept-process-output p 2)
  (if listed t nil))
"##,
        expect,
    );
}

#[test]
fn div_proc_call_process_stderr_separate() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let expect =
        expect_test::expect![[r#""ERR (wrong-type-argument stringp #<buffer  *stderr*>)""#]];
    crate::common::assert_oracle_parity_expect(
        r##"
(with-temp-buffer
  (let ((stderr-buf (generate-new-buffer " *stderr*")))
    (call-process "sh" nil (list t stderr-buf) nil "-c" "echo out; echo err 1>&2")
    (let ((out (buffer-string)))
      (with-current-buffer stderr-buf
        (let ((err (buffer-string)))
          (kill-buffer stderr-buf)
          (list out err)))))
)"##,
        expect,
    );
}

#[test]
fn div_proc_set_process_filter_captures() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let expect = expect_test::expect![[r#""OK (\"captured\\n\")""#]];
    crate::common::assert_oracle_parity_expect(
        r##"
(let (collected)
  (let ((p (make-process :name "neo-filt" :command '("echo" "captured")
                         :connection-type 'pipe
                         :filter (lambda (proc str) (push str collected))
                         :buffer nil)))
    (neovm--oracle-settle-process p 600))
  collected)
"##,
        expect,
    );
}

#[test]
fn div_proc_process_mark_narrowed_and_guard() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let expect = expect_test::expect![[
        r#""OK ((4 t) (4 t) (2 t) (3 t) (3 t) (4 t) (5 t) (nil nil) (5 t) (4 t))""#
    ]];
    crate::common::assert_oracle_parity_expect(
        r##"
(let ((b1 (generate-new-buffer " *pm-b1*"))
      (b2 (generate-new-buffer " *pm-b2*"))
      (bmb (generate-new-buffer " *pm-mb*"))
      (bdead (generate-new-buffer " *pm-dead*")))
  (unwind-protect
      (progn
        (with-current-buffer b1
          (insert "PRE\n")
          (narrow-to-region 1 4))
        (with-current-buffer b2
          (insert "ABCDEF\n")
          (narrow-to-region 2 5))
        (with-current-buffer bmb
          (insert "αβγδε\n")
          (narrow-to-region 2 4))
        (kill-buffer bdead)
        (let* ((p (make-process :name "pm-sub"
                                :buffer b1
                                :command '("true")
                                :connection-type 'pipe))
               (m (process-mark p))
               (r-init (list (marker-position m) (eq (marker-buffer m) b1)))
               (r-nil (progn
                        (set-process-buffer p nil)
                        (list (marker-position m) (eq (marker-buffer m) b1))))
               (r-guard-after-nil
                (progn
                  (set-marker m 2 b1)
                  (set-process-buffer p b1)
                  (list (marker-position m) (eq (marker-buffer m) b1))))
               (r-same-buf-noop
                (progn
                  (set-marker m 3 b2)
                  (set-process-buffer p b1)
                  (list (marker-position m) (eq (marker-buffer m) b2))))
               (r-guard-in-target
                (progn
                  (set-process-buffer p b2)
                  (list (marker-position m) (eq (marker-buffer m) b2))))
               (r-rebind-mb
                (progn
                  (set-process-buffer p bmb)
                  (list (marker-position m) (eq (marker-buffer m) bmb))))
               (r-rebind-narrow
                (progn
                  (set-process-buffer p b2)
                  (list (marker-position m) (eq (marker-buffer m) b2))))
               (r-dead
                (progn
                  (set-process-buffer p bdead)
                  (list (marker-position m) (marker-buffer m))))
               (p-pipe (make-pipe-process :name "pm-pipe" :buffer b2))
               (r-pipe (list (marker-position (process-mark p-pipe))
                             (eq (marker-buffer (process-mark p-pipe)) b2)))
               (p-net (make-network-process :name "pm-net"
                                            :buffer bmb
                                            :server t
                                            :host "127.0.0.1"
                                            :service 0))
               (r-net (list (marker-position (process-mark p-net))
                            (eq (marker-buffer (process-mark p-net)) bmb))))
          (when (process-live-p p) (delete-process p))
          (when (process-live-p p-pipe) (delete-process p-pipe))
          (when (process-live-p p-net) (delete-process p-net))
          (list r-init r-nil r-guard-after-nil r-same-buf-noop
                r-guard-in-target r-rebind-mb r-rebind-narrow
                r-dead r-pipe r-net)))
    (when (buffer-live-p b1) (kill-buffer b1))
    (when (buffer-live-p b2) (kill-buffer b2))
    (when (buffer-live-p bmb) (kill-buffer bmb))))
"##,
        expect,
    );
}
