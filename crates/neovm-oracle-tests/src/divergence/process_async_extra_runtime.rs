//! Extra process/network parity: datagram (UDP) loopback, binary send/recv,
//! query-on-exit flag, filter/sentinel getters, set-process-buffer,
//! waiting-for-user-input-p, accept-process-output after exit, send-after-eof,
//! and binary-coding filter string shape.

use crate::common::assert_oracle_parity;
use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

#[test]
fn accept_output_just_exited() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""OK (nil exit)""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(let ((proc (start-process "neo-aje-xxx" nil "true")))
  (set-process-query-on-exit-flag proc nil)
  (while (process-live-p proc) (accept-process-output proc 1))
  (list (accept-process-output proc 0.1) (process-status proc)))"##,
        expect,
    );
}

#[test]
fn datagram_udp() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""OK \"ping-udp\"""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(let ((srv nil) (recv nil))
  (setq srv (make-network-process :name "neo-udp-xxx" :type 'datagram :server t
             :host 'local :service t :family 'ipv4 :noquery t
             :filter (lambda (_p s) (setq recv s))))
  (let* ((local (process-contact srv :local)) (port (aref local (1- (length local)))))
    (let ((cli (make-network-process :name "neo-udpc-xxx" :type 'datagram :host 'local
                :service port :family 'ipv4 :noquery t)))
      (process-send-string cli "ping-udp")
      (let ((k 0)) (while (and (null recv) (< k 100)) (accept-process-output nil 0.02) (setq k (1+ k))))
      (delete-process cli) (delete-process srv)
      recv)))"##,
        expect,
    );
}

crate::common::platform_twin_test!(TwinHost::Linux, local_seqpacket_roundtrip, {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""OK (listen open t \"ping-seqpacket\")""#]];
    crate::common::assert_oracle_parity_with_case_workdir_expect(
        r##"(let* ((dir (or (getenv "NEOVM_ORACLE_TEST_TMPDIR") temporary-file-directory))
       (default-directory (file-name-as-directory dir))
       (path "neo-seqpacket.sock")
       (srv nil)
       (cli nil)
       (accepted nil)
       (recv nil))
  (when (file-exists-p path)
    (delete-file path))
  (unwind-protect
      (progn
        (setq srv
              (make-network-process
               :name "neo-seqp-srv"
               :family 'local
               :service path
               :server t
               :type 'seqpacket
               :noquery t
               :log (lambda (_server client _message)
                      (setq accepted client)
                      (set-process-query-on-exit-flag client nil)
                      (set-process-filter client
                                          (lambda (_proc string)
                                            (setq recv string))))))
        (setq cli
              (make-network-process
               :name "neo-seqp-cli"
               :family 'local
               :service path
               :type 'seqpacket
               :noquery t))
        (let ((i 0))
          (while (and (null accepted) (< i 100))
            (accept-process-output nil 0.02)
            (setq i (1+ i))))
        (process-send-string cli "ping-seqpacket")
        (let ((i 0))
          (while (and (null recv) (< i 100))
            (accept-process-output nil 0.02)
            (setq i (1+ i))))
        (list (process-status srv)
              (process-status cli)
              (processp accepted)
              recv))
    (when (processp cli)
      (delete-process cli))
    (when (processp accepted)
      (delete-process accepted))
    (when (processp srv)
      (delete-process srv))
    (when (file-exists-p path)
      (delete-file path))))"##,
        expect,
    );
});

#[test]
fn proc_buffer_reassign() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""OK (t)""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(let ((b1 (generate-new-buffer " neo-pb1-xxx")) (b2 (generate-new-buffer " neo-pb2-xxx")))
  (let ((proc (start-process "neo-pbr-xxx" b1 "sleep" "5")))
    (set-process-query-on-exit-flag proc nil)
    (set-process-buffer proc b2)
    (prog1 (list (eq (process-buffer proc) b2))
      (delete-process proc) (kill-buffer b1) (kill-buffer b2))))"##,
        expect,
    );
}

#[test]
fn proc_filter_sentinel_get() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""OK (t t)""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(let ((proc (make-process :name "neo-fsg-xxx" :command '("cat") :connection-type 'pipe :noquery t)))
  (set-process-filter proc 'ignore)
  (set-process-sentinel proc 'ignore)
  (prog1 (list (eq (process-filter proc) 'ignore) (eq (process-sentinel proc) 'ignore))
    (delete-process proc)))"##,
        expect,
    );
}

#[test]
fn proc_query_flag() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""OK (t nil)""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(let ((proc (start-process "neo-qf-xxx" nil "sleep" "5")))
  (set-process-query-on-exit-flag proc t)
  (prog1 (list (process-query-on-exit-flag proc)
               (progn (set-process-query-on-exit-flag proc nil)
                      (process-query-on-exit-flag proc)))
    (delete-process proc)))"##,
        expect,
    );
}

/// GNU `Fprocess_send_eof` (`src/process.c:7473-7494`) closes a pipe
/// subprocess's stdin and installs `/dev/null` as `p->outfd`. While the child
/// stays alive (`p->status == Qrun`), `send_process` (`src/process.c:6725-6730`)
/// writes to `/dev/null` and succeeds without signaling. Keep the child alive
/// past EOF (`exec sleep 30` after `cat` sees EOF and prints `"eof-seen"`) so
/// the test does not race against child exit.
#[test]
fn proc_send_after_eof() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""OK (\"eof-seen\" run nil sent)""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(condition-case e
  (let* ((seen "")
         (proc (make-process
                :name "neo-sae-xxx"
                :command '("sh" "-c" "cat >/dev/null; printf eof-seen; exec sleep 30")
                :connection-type 'pipe
                :noquery t
                :filter (lambda (_p s) (setq seen (concat seen s))))))
    (unwind-protect
        (progn
          (process-send-eof proc)
          (let ((i 0))
            (while (and (not (string= seen "eof-seen")) (< i 200))
              (accept-process-output proc 0.05)
              (setq i (1+ i))))
          (let ((st (process-status proc))
                (res (process-send-string proc "after-eof")))
            (list seen st res 'sent)))
      (when (process-live-p proc)
        (delete-process proc))))
  (error (cons 'ERR e)))"##,
        expect,
    );
}

/// Companion to `proc_send_after_eof`: once a pipe child (`cat`) has
/// deterministically exited after `process-send-eof`, GNU `send_process`
/// (`src/process.c:6725-6728`) observes `p->status != Qrun` and signals
/// `(error "Process <name> not running: finished\n")`.
#[test]
fn proc_send_after_eof_exited_child() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[
        r#""OK (ERR exit error (\"Process neo-sae-exit not running: finished\\n\"))""#
    ]];
    crate::common::assert_oracle_parity_expect(
        r##"(let ((proc (make-process :name "neo-sae-exit" :command '("cat") :connection-type 'pipe :noquery t)))
  (unwind-protect
      (progn
        (process-send-eof proc)
        (let ((i 0))
          (while (and (process-live-p proc) (< i 200))
            (accept-process-output proc 0.05)
            (setq i (1+ i))))
        (condition-case e
            (progn
              (process-send-string proc "after-eof")
              (list 'sent (process-status proc)))
          (error (list 'ERR (process-status proc) (car e) (cdr e)))))
    (when (process-live-p proc)
      (delete-process proc))))"##,
        expect,
    );
}

#[test]
fn divergence_proc_binary_filter_multibyte() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""OK (6 nil (0 1 2 255 254 10))""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(let ((acc ""))
  (let ((proc (make-process :name "neo-bin-xxx" :command '("cat")
               :connection-type 'pipe :coding 'binary
               :filter (lambda (_p s) (setq acc (concat acc s))))))
    (set-process-query-on-exit-flag proc nil)
    (process-send-string proc (unibyte-string 0 1 2 255 254 10))
    (process-send-eof proc)
    ;; A terminal status does not imply the final filter bytes arrived;
    ;; the post-terminal observation drains them (GNU proc.c).
    (neovm--oracle-settle-process proc 600)
    (list (length acc) (multibyte-string-p acc) (append (string-to-unibyte acc) nil))))"##,
        expect,
    );
}

#[test]
fn proc_waiting_input() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""OK (t nil)""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(list (booleanp (waiting-for-user-input-p))
        (processp (get-buffer-process (current-buffer))))"##,
        expect,
    );
}

// Darwin does not support AF_UNIX SOCK_SEQPACKET: GNU's make-network-process
// fails with (file-error "make server process failed" "Protocol not
// supported").  Neo matches (measured live).  The Linux roundtrip test is
// cfg(linux).
crate::common::platform_twin_test!(TwinHost::Macos, local_seqpacket_unsupported_on_macos, {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r##"
(let* ((dir (or (getenv "NEOVM_ORACLE_TEST_TMPDIR") temporary-file-directory))
       (default-directory (file-name-as-directory dir))
       (path "neo-b3-seqpacket.sock"))
  (when (file-exists-p path)
    (delete-file path))
  (condition-case err
      (progn
        (make-network-process
         :name "neo-b3-seqp"
         :family 'local
         :service path
         :server t
         :type 'seqpacket
         :noquery t)
        'unexpected-success)
    (error (list (car err) (cadr err) (caddr err)))))
"##;
    let expect = expect_test::expect![[
        r#""OK (file-error \"make server process failed\" \"Protocol not supported\")""#
    ]];
    crate::common::assert_oracle_parity_with_case_workdir_expect(form, expect);
});

#[test]
fn proc_filter_t_suspend_resume_and_exit_parity() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    // GNU Emacs 31.1 (`src/process.c:1391-1397, 7897-7930`):
    // - While `filter == t` on a live pipe child, output stays unread in the
    //   kernel pipe until `(set-process-filter p nil)` re-adds the read fd.
    // - If the child exits and `status_notify` runs while `filter == t`, GNU
    //   skips `read_process_output` and closes `p->infd`, so a later
    //   `set-process-filter` delivers no held bytes.
    // `process-status` can report exit before notification (process.c:1187-1202).
    // Keep the exited child's filter at t until its default sentinel writes
    // to the buffer, so the snapshot does not depend on which event ran first.
    let form = r##"
(let* ((dir (or (getenv "NEOVM_ORACLE_TEST_TMPDIR") temporary-file-directory))
       (flag (expand-file-name "neo-pft-ready" dir)))
  (when (file-exists-p flag) (delete-file flag))
  (let ((live-res
         (let* ((buf (generate-new-buffer " neo-pft-live"))
                (p (make-process
                    :name "neo-pft-live"
                    :buffer buf
                    :connection-type 'pipe
                    :noquery t
                    :filter t
                    :command (list "sh" "-c"
                                   "printf held; : > \"$1\"; IFS= read -r _go; printf later"
                                   "sh" flag))))
           (unwind-protect
               (progn
                 (let ((deadline (+ (float-time) 10.0)))
                   (while (and (not (file-exists-p flag)) (< (float-time) deadline))
                     (sleep-for 0.01)))
                 (accept-process-output p 0.05)
                 (let ((st-before (process-status p))
                       (buf-before (with-current-buffer buf (buffer-string))))
                   (set-process-filter p nil)
                   (process-send-string p "\n")
                   (let ((deadline (+ (float-time) 10.0)))
                     (while (and (eq (process-status p) 'run) (< (float-time) deadline))
                       (accept-process-output p 0.1)))
                   (accept-process-output p 0.05)
                   (list st-before buf-before (process-status p)
                         (with-current-buffer buf (buffer-string)))))
             (when (process-live-p p) (delete-process p))
             (when (file-exists-p flag) (delete-file flag))
             (kill-buffer buf))))
        (exited-res
         (let* ((buf (generate-new-buffer " neo-pft-exited"))
                (p (make-process
                    :name "neo-pft-exited"
                    :buffer buf
                    :connection-type 'pipe
                    :noquery t
                    :filter t
                    :command (list "sh" "-c" "printf held; printf later"))))
           (unwind-protect
               (progn
                 (let ((deadline (+ (float-time) 10.0)))
                   (while (and (with-current-buffer buf (zerop (buffer-size)))
                               (< (float-time) deadline))
                     (accept-process-output nil 0.1)))
                 (let ((st-before (process-status p))
                       (buf-before (with-current-buffer buf (buffer-string))))
                   (set-process-filter p nil)
                   (accept-process-output p 0.05)
                   (list st-before buf-before (process-status p)
                         (with-current-buffer buf (buffer-string)))))
             (when (process-live-p p) (delete-process p))
             (kill-buffer buf)))))
    (list live-res exited-res)))
"##;
    let expect = expect_test::expect![[
        r#""OK ((run \"\" exit \"heldlater\\nProcess neo-pft-live finished\\n\") (exit \"\\nProcess neo-pft-exited finished\\n\" exit \"\\nProcess neo-pft-exited finished\\n\"))""#
    ]];
    crate::common::assert_oracle_parity_with_case_workdir_expect(form, expect);
}
