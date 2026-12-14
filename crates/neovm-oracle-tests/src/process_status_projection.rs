//! GNU `Fprocess_status`'s projection for the connection kinds, attested on
//! the pinned oracle (`src/process.c:1187-1203`): a listen server stores
//! `Qlisten` and reports `listen`; `stop-process` sets `p->command = Qt` and
//! the projection then reports `stop`, overriding `listen`, `signal` and
//! every other non-`exit` status; `run` reports `open`; `exit` reports
//! `closed`.
//!
//! Serial connections cannot be created under test (no serial device), so
//! their rows stay UNATTESTED; the unit row covers every
//! (kind x status x stopped) triple.

use crate::common::assert_oracle_parity_expect;

#[test]
fn network_server_reports_listen() {
    let expect = expect_test::expect![[r#""OK listen""#]];
    assert_oracle_parity_expect(
        r#"
(let ((server nil))
  (unwind-protect
      (progn
        (setq server (make-network-process :name "neo-probe-server"
                                           :server t
                                           :host "127.0.0.1"
                                           :service t))
        (process-status server))
    (when (processp server) (delete-process server))))
"#,
        expect,
    );
}

#[test]
fn stopped_network_server_reports_stop() {
    let expect = expect_test::expect![[r#""OK stop""#]];
    assert_oracle_parity_expect(
        r#"
(let ((server nil))
  (unwind-protect
      (progn
        (setq server (make-network-process :name "neo-probe-server"
                                           :server t
                                           :host "127.0.0.1"
                                           :service t))
        (stop-process server)
        (process-status server))
    (when (processp server) (delete-process server))))
"#,
        expect,
    );
}

#[test]
fn stopped_pipe_connection_reports_stop() {
    let expect = expect_test::expect![[r#""OK stop""#]];
    assert_oracle_parity_expect(
        r#"
(let ((proc nil))
  (unwind-protect
      (progn
        ;; `make-pipe-process` is GNU's PIPE process (type `pipe`,
        ;; PIPECONN1_P); `make-process :connection-type \='pipe\=` is a REAL
        ;; child process (process-type real) and SIGTSTP timing is separate.
        (setq proc (make-pipe-process :name "neo-probe-pipe" :noquery t))
        (stop-process proc)
        (process-status proc))
    (when (processp proc) (delete-process proc))))
"#,
        expect,
    );
}
